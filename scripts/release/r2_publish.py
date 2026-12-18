#!/usr/bin/env python3
"""Publish the APT repository and crash symbols into an S3 bucket, or seed it from gh-pages."""

import argparse
from collections import namedtuple
from datetime import datetime, timezone
import hashlib
import hmac
import http.client
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import quote, urlsplit
from xml.etree import ElementTree

import apt_repo
from apt_repo import ARCHITECTURES, INDEX_PATHS, PRODUCTION_FINGERPRINT, RepoError, sha256


DISTS = "apt/dists/stable/"
SEED_SYMBOL_MODULES = ("trawld", "libduckdb.so")
SYMBOL_PATH = re.compile(r"(?P<module>[A-Za-z0-9._+-]+)/[0-9A-Fa-f]+/(?P=module)\.sym")
CONTENT_TYPES = {
    ".deb": "application/vnd.debian.binary-package",
    ".gz": "application/gzip",
    ".gpg": "application/pgp-signature",
    ".sym": "text/plain; charset=utf-8",
}

Entry = namedtuple("Entry", "key size etag modified")


class S3Error(Exception):
    pass


class Bucket:
    """Path-style SigV4 client for the few S3 calls the publisher makes."""

    def __init__(self, endpoint, bucket, access_key, secret_key, region="us-east-1"):
        url = urlsplit(endpoint)
        if url.scheme not in ("http", "https") or not url.netloc or url.path not in ("", "/"):
            raise S3Error("the S3 endpoint must be an http(s) origin with no path")
        self._connection = (http.client.HTTPSConnection if url.scheme == "https"
                            else http.client.HTTPConnection)
        self._host = url.netloc
        self._bucket = bucket
        self._access_key = access_key
        self._secret_key = secret_key
        self._region = region

    def _request(self, method, key="", query=None, body=None, headers=None):
        path = f"/{self._bucket}" + (f"/{quote(key, safe='/-_.~')}" if key else "")
        canonical_query = "&".join(
            f"{quote(name, safe='-_.~')}={quote(value, safe='-_.~')}"
            for name, value in sorted((query or {}).items())
        )
        now = datetime.now(timezone.utc)
        stamp = now.strftime("%Y%m%dT%H%M%SZ")
        day = now.strftime("%Y%m%d")
        signed = {"host": self._host, "x-amz-content-sha256": sha256(body or b""), "x-amz-date": stamp}
        names = ";".join(sorted(signed))
        canonical = "\n".join([
            method, path, canonical_query,
            "".join(f"{name}:{signed[name]}\n" for name in sorted(signed)),
            names, signed["x-amz-content-sha256"],
        ])
        scope = f"{day}/{self._region}/s3/aws4_request"
        to_sign = "\n".join(["AWS4-HMAC-SHA256", stamp, scope, sha256(canonical.encode())])
        signing_key = f"AWS4{self._secret_key}".encode()
        for part in (day, self._region, "s3", "aws4_request"):
            signing_key = hmac.new(signing_key, part.encode(), hashlib.sha256).digest()
        signature = hmac.new(signing_key, to_sign.encode(), hashlib.sha256).hexdigest()
        authorization = (f"AWS4-HMAC-SHA256 Credential={self._access_key}/{scope}, "
                         f"SignedHeaders={names}, Signature={signature}")
        connection = self._connection(self._host, timeout=120)
        try:
            connection.request(
                method, path + (f"?{canonical_query}" if canonical_query else ""), body=body,
                headers={**signed, **(headers or {}), "Authorization": authorization},
            )
            response = connection.getresponse()
            return response.status, response.read()
        except (OSError, http.client.HTTPException) as error:
            raise S3Error(f"{method} {key or 'bucket'}: {type(error).__name__}") from None
        finally:
            connection.close()

    @staticmethod
    def _error_code(data):
        match = re.search(rb"<Code>([A-Za-z0-9]+)</Code>", data)
        return match.group(1).decode() if match else None

    @classmethod
    def _failure(cls, method, key, status, data):
        code = cls._error_code(data)
        detail = f" {code}" if code else ""
        return S3Error(f"{method} {key or 'bucket'}: HTTP {status}{detail}")

    def get(self, key):
        status, data = self._request("GET", key)
        if status == 404:
            return None
        if status != 200:
            raise self._failure("GET", key, status, data)
        return data

    def put(self, key, data, create_only=False):
        """Write an object; a create-only write returns False when the key already exists."""
        headers = {"Content-Type": content_type(key)}
        if create_only:
            headers["If-None-Match"] = "*"
        status, body = self._request("PUT", key, body=data, headers=headers)
        # R2 evaluates bucket locks before If-None-Match: *, so retrying an
        # already-created locked object returns 409 ObjectLockedByBucketPolicy
        # rather than 412. Return False so Writer.create() compares bytes.
        if create_only and (
            status == 412
            or (status == 409 and self._error_code(body) == "ObjectLockedByBucketPolicy")
        ):
            return False
        if status != 200:
            raise self._failure("PUT", key, status, body)
        return True

    def list(self, prefix=""):
        entries = []
        token = None
        while True:
            query = {"list-type": "2", "prefix": prefix}
            if token:
                query["continuation-token"] = token
            status, data = self._request("GET", query=query)
            if status != 200:
                raise self._failure("LIST", prefix, status, data)
            page = {}
            for element in ElementTree.fromstring(data).iter():
                name = element.tag.rpartition("}")[2]
                if name == "Contents":
                    item = {child.tag.rpartition("}")[2]: child.text for child in element}
                    entries.append(Entry(item["Key"], int(item["Size"]), item.get("ETag"),
                                         item.get("LastModified")))
                elif name in ("IsTruncated", "NextContinuationToken"):
                    page[name] = element.text
            if page.get("IsTruncated") != "true":
                return entries
            token = page["NextContinuationToken"]

    def create(self):
        status, data = self._request("PUT", body=b"")
        if status != 200:
            raise self._failure("CREATE", "", status, data)


def content_type(key):
    if Path(key).name in ("InRelease", "Release", "Packages"):
        return "text/plain; charset=utf-8"
    return CONTENT_TYPES.get(Path(key).suffix, "application/octet-stream")


def by_hash_key(path, data):
    return f"{DISTS}{path.rpartition('/')[0]}/by-hash/SHA256/{sha256(data)}"


class Writer:
    def __init__(self, bucket, on_put):
        self.bucket = bucket
        self.on_put = on_put or (lambda key: None)
        self.created = []
        self.present = []
        self.replaced = []

    def create(self, key, data):
        self.on_put(key)
        if self.bucket.put(key, data, create_only=True):
            self.created.append(key)
            return
        existing = self.bucket.get(key)
        if existing is None or sha256(existing) != sha256(data):
            raise RepoError(f"refusing to replace {key}: the bucket holds different bytes")
        self.present.append(key)

    def replace(self, key, data):
        self.on_put(key)
        self.bucket.put(key, data)
        self.replaced.append(key)


def fetch_published(bucket, public_key, pin):
    inrelease = bucket.get(DISTS + "InRelease")
    if inrelease is None:
        raise RepoError("the bucket has no InRelease; only seed mode starts a repository")
    release = apt_repo.parse_release(apt_repo.verify_inline(inrelease, public_key, pin))
    indexes = {}
    for path in INDEX_PATHS:
        digest = release.sha256[path][0]
        data = bucket.get(f"{DISTS}{path.rpartition('/')[0]}/by-hash/SHA256/{digest}"
                          if release.by_hash else DISTS + path)
        if data is None:
            raise RepoError(f"the bucket has no {path} for the signed Release")
        indexes[path] = apt_repo.check_index(release, path, data)
    return release, indexes


def collect_symbols(directory):
    directory = Path(directory)
    if not directory.is_dir():
        raise RepoError(f"the symbols path is not a directory: {directory}")
    symbols = {}
    for path in sorted(directory.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(directory).as_posix()
        if not SYMBOL_PATH.fullmatch(relative):
            raise RepoError(f"unexpected symbol file: {relative}")
        symbols[f"symbols/{relative}"] = path
    if not symbols:
        raise RepoError(f"the symbols directory holds no .sym file: {directory}")
    return symbols


def signed_generation(sign, indexes, date, public_key, pin):
    release = apt_repo.build_release(indexes, date)
    release_gpg, inrelease = sign(release)
    apt_repo.verify_detached(release, release_gpg, public_key, pin)
    if not apt_repo.same_signed_text(apt_repo.verify_inline(inrelease, public_key, pin), release):
        raise RepoError("the new InRelease does not carry the generated Release")
    return {"Release": release, "Release.gpg": release_gpg, "InRelease": inrelease}


def bootstrap(bucket, public_key, private_key, pin=PRODUCTION_FINGERPRINT, on_put=None, now=None):
    """Re-sign a seeded repository with Acquire-By-Hash over the indexes it already has.

    Clients of the seeded InRelease read the canonical indexes, so a publish may replace
    those only once every client has had time to pick up a by-hash InRelease. This writes
    no canonical index and no pool object, and does nothing to a by-hash repository.
    """
    apt_repo.check_public_key(public_key, pin)
    with apt_repo.signer(private_key, pin) as sign:
        release, indexes = fetch_published(bucket, public_key, pin)
        writer = Writer(bucket, on_put)
        if release.by_hash:
            return writer
        signed = signed_generation(sign, indexes, apt_repo.generation_date(release.date, now),
                                   public_key, pin)
    for path in INDEX_PATHS:
        writer.create(by_hash_key(path, indexes[path]), indexes[path])
    for name in ("Release", "Release.gpg", "InRelease"):
        writer.replace(DISTS + name, signed[name])
    return writer


def publish(bucket, incoming, symbols, public_key, private_key, pin=PRODUCTION_FINGERPRINT,
            on_put=None, now=None):
    """Add one release to a by-hash repository; `on_put(key)` sees each write before it is sent."""
    apt_repo.check_public_key(public_key, pin)
    with apt_repo.signer(private_key, pin) as sign:
        published, previous = fetch_published(bucket, public_key, pin)
        if not published.by_hash:
            raise RepoError("the bucket's InRelease does not advertise Acquire-By-Hash; "
                            "run the bootstrap subcommand before the first publish")
        debs = apt_repo.inspect_incoming(incoming)
        stanzas = apt_repo.scan(debs)
        symbol_files = collect_symbols(symbols)

        indexes = {}
        for arch in ARCHITECTURES:
            path = f"main/binary-{arch}/Packages"
            indexes[path] = apt_repo.merge_packages(previous[path], {
                package: stanza for (package, stanza_arch), stanza in stanzas.items()
                if stanza_arch == arch
            })
            # An unchanged index keeps the published gzip bytes: recompressing
            # them can differ across zlib builds and would fork the generation.
            indexes[path + ".gz"] = (previous[path + ".gz"] if indexes[path] == previous[path]
                                     else apt_repo.compress(indexes[path]))
        signed = signed_generation(sign, indexes, apt_repo.generation_date(published.date, now),
                                   public_key, pin)

    writer = Writer(bucket, on_put)
    for deb in debs:
        writer.create(f"apt/pool/{deb.path.name}", deb.path.read_bytes())
    for key, path in symbol_files.items():
        writer.create(key, path.read_bytes())
    for path in INDEX_PATHS:
        writer.create(by_hash_key(path, indexes[path]), indexes[path])
    for path in INDEX_PATHS:
        writer.replace(DISTS + path, indexes[path])
    for name in ("Release", "Release.gpg", "InRelease"):
        writer.replace(DISTS + name, signed[name])
    return writer


class GitTree:
    def __init__(self, git_dir, commit):
        if not re.fullmatch(r"[0-9a-f]{40}", commit):
            raise RepoError("the seed commit must be a full 40-character SHA")
        self._git = ["git", "--git-dir", str(git_dir)]
        self._commit = commit

    def files(self, *prefixes):
        output = apt_repo.run([*self._git, "ls-tree", "-r", "-z", "--name-only", self._commit,
                               "--", *prefixes])
        return [name for name in output.decode().split("\0") if name]

    def read(self, path):
        return apt_repo.run([*self._git, "cat-file", "blob", f"{self._commit}:{path}"])


def seed(bucket, git_dir, commit, public_key, pin=PRODUCTION_FINGERPRINT, on_put=None):
    """Copy the live repository out of a gh-pages commit into an empty bucket, unsigned by us."""
    existing = bucket.list()
    if any(entry.key == DISTS + "InRelease" for entry in existing):
        raise RepoError("the bucket already has an InRelease; seed mode only starts a repository")
    if existing:
        raise RepoError(f"the bucket is not empty: it holds {len(existing)} objects")

    tree = GitTree(git_dir, commit)
    dists = {path: tree.read(path) for path in tree.files(DISTS)}
    for name in ("InRelease", "Release", "Release.gpg"):
        if DISTS + name not in dists:
            raise RepoError(f"the commit has no {DISTS}{name}")
    signed = apt_repo.verify_inline(dists[DISTS + "InRelease"], public_key, pin)
    apt_repo.verify_detached(dists[DISTS + "Release"], dists[DISTS + "Release.gpg"], public_key, pin)
    if not apt_repo.same_signed_text(signed, dists[DISTS + "Release"]):
        raise RepoError("the commit's InRelease and Release are not the same generation")
    release = apt_repo.parse_release(signed)
    source = {}
    for path in INDEX_PATHS:
        if DISTS + path not in dists:
            raise RepoError(f"the commit has no {DISTS}{path}")
        apt_repo.check_index(release, path, dists[DISTS + path])
        if path.endswith("/Packages"):
            for paragraph in apt_repo.paragraphs(dists[DISTS + path]):
                control = apt_repo.fields(paragraph)
                filename = control.get("Filename", "")
                if not re.fullmatch(r"pool/" + apt_repo.DEB_NAME.pattern, filename):
                    raise RepoError(f"unsupported Filename in {path}: {filename!r}")
                deb = tree.read(f"apt/{filename}")
                if str(len(deb)) != control.get("Size") or sha256(deb) != control.get("SHA256"):
                    raise RepoError(f"{filename} does not match its stanza in {path}")
                source[f"apt/{filename}"] = deb
    for path in tree.files(*(f"symbols/{module}/" for module in SEED_SYMBOL_MODULES)):
        source[path] = tree.read(path)
    inrelease = dists.pop(DISTS + "InRelease")
    source.update(dists)
    source[DISTS + "InRelease"] = inrelease

    writer = Writer(bucket, on_put)
    for key, data in source.items():
        writer.create(key, data)

    listed = {entry.key: entry.size for entry in bucket.list()}
    if listed.keys() != source.keys():
        raise RepoError(f"the bucket inventory differs from the source: "
                        f"{sorted(listed.keys() ^ source.keys())}")
    inventory = []
    for key in sorted(source):
        stored = bucket.get(key)
        if stored is None or listed[key] != len(source[key]) or stored != source[key]:
            raise RepoError(f"{key} in the bucket differs from the source")
        inventory.append((key, len(stored), sha256(stored)))
        print(f"{inventory[-1][2]} {inventory[-1][1]:>12} {key}")
    print(f"seeded {len(inventory)} objects from {commit}")
    return inventory


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--public-key", type=Path, required=True,
                        help="the committed armored public key, docs/public/gpg.key")
    parser.add_argument("--fingerprint", default=PRODUCTION_FINGERPRINT)
    commands = parser.add_subparsers(dest="command", required=True)
    publishing = commands.add_parser(
        "publish", help="add one release; reads the armored secret key from GPG_PRIVATE_KEY")
    publishing.add_argument("--incoming", type=Path, required=True)
    publishing.add_argument("--symbols", type=Path, required=True)
    seeding = commands.add_parser("seed", help="copy the live repository out of a gh-pages commit")
    seeding.add_argument("--git-dir", type=Path, required=True)
    seeding.add_argument("--commit", required=True)
    commands.add_parser(
        "bootstrap",
        help="re-sign the seeded indexes with Acquire-By-Hash; run once after the cutover smoke, "
             "days before the first index-changing publish; reads GPG_PRIVATE_KEY")
    options = parser.parse_args(arguments)
    try:
        environment = {}
        for name in ("TRAWL_S3_ENDPOINT", "TRAWL_S3_BUCKET", "AWS_ACCESS_KEY_ID",
                     "AWS_SECRET_ACCESS_KEY", *(["GPG_PRIVATE_KEY"] if options.command != "seed" else [])):
            if not os.environ.get(name):
                raise RepoError(f"{name} is not set")
            environment[name] = os.environ[name]
        bucket = Bucket(environment["TRAWL_S3_ENDPOINT"], environment["TRAWL_S3_BUCKET"],
                        environment["AWS_ACCESS_KEY_ID"], environment["AWS_SECRET_ACCESS_KEY"],
                        os.environ.get("TRAWL_S3_REGION") or "us-east-1")
        public_key = options.public_key.read_bytes()
        if options.command == "seed":
            seed(bucket, options.git_dir, options.commit, public_key, options.fingerprint)
            return 0
        signing = (public_key, environment["GPG_PRIVATE_KEY"].encode(), options.fingerprint)

        def report(key):
            print(f"put {key}")

        if options.command == "bootstrap":
            writer = bootstrap(bucket, *signing, on_put=report)
            if not writer.replaced:
                print("the repository already advertises Acquire-By-Hash; nothing written")
        else:
            writer = publish(bucket, options.incoming, options.symbols, *signing, on_put=report)
        print(f"{options.command}: {len(writer.created)} created, {len(writer.present)} already present, "
              f"{len(writer.replaced)} replaced")
    except (RepoError, S3Error, OSError, subprocess.SubprocessError) as error:
        print(f"APT publish failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
