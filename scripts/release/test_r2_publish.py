"""Run the publisher and seed mode against a real S3-compatible server, then a stock apt client.

Skipped unless TRAWL_TEST_S3_ENDPOINT names a disposable server; the apt test also needs
TRAWL_TEST_APT_IMAGE and Docker.
"""

import contextlib
import gzip
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest
import uuid

import apt_repo
from apt_repo import ARCHITECTURES, INDEX_PATHS, RepoError, sha256
import r2_publish
from r2_publish import DISTS
from test_apt_repo import TestKey, build_release_set, legacy_release

ENDPOINT = os.environ.get("TRAWL_TEST_S3_ENDPOINT")
APT_IMAGE = os.environ.get("TRAWL_TEST_APT_IMAGE")
SEEDED = "1.0.0-1"
INRELEASE = DISTS + "InRelease"
SIGNED = ["Release", "Release.gpg", "InRelease"]
BOOTSTRAP = ["by-hash"] * 4 + SIGNED
GENERATION = ["by-hash"] * 4 + ["index"] * 4 + SIGNED
UPLOADS = ["pool"] * 6 + ["symbols"] * 2


class Interrupted(Exception):
    pass


class Recorder:
    def __init__(self, stop_at=None, occurrence=1):
        self.keys = []
        self.stop_at = stop_at
        self.remaining = occurrence

    def __call__(self, key):
        if key == self.stop_at:
            self.remaining -= 1
            if self.remaining == 0:
                raise Interrupted(key)
        self.keys.append(key)


def stage(key):
    if key.startswith("apt/pool/"):
        return "pool"
    if key.startswith("symbols/"):
        return "symbols"
    if "/by-hash/SHA256/" in key:
        return "by-hash"
    return "index" if key.startswith(DISTS + "main/") else key.removeprefix(DISTS)


def new_bucket():
    bucket = r2_publish.Bucket(ENDPOINT, f"trawl-test-{uuid.uuid4().hex[:16]}",
                               os.environ["TRAWL_TEST_S3_ACCESS_KEY"],
                               os.environ["TRAWL_TEST_S3_SECRET_KEY"])
    deadline = time.monotonic() + 60
    while True:
        try:
            bucket.create()
            return bucket
        except r2_publish.S3Error:
            if time.monotonic() > deadline:
                raise
            time.sleep(1)


def symbol_store(directory, tag):
    for module, debug_id in [("trawld", f"A{tag}0"), ("libduckdb.so", f"B{tag}0")]:
        path = directory / module / debug_id / f"{module}.sym"
        path.parent.mkdir(parents=True)
        path.write_text(f"MODULE Linux x86_64 {debug_id} {module}\n")
    return directory


class GhPages:
    """A gh-pages commit shaped like the live branch, signed in today's legacy Release format."""

    def __init__(self, root, key):
        self.files = {}
        tree = root / "tree"
        build_release_set(tree / "apt/pool", "0.9.0-1")
        build_release_set(root / "indexed", SEEDED)
        stanzas = apt_repo.scan(apt_repo.inspect_incoming(root / "indexed"))
        debs = [Path(shutil.copy(deb, tree / "apt/pool")) for deb in sorted((root / "indexed").iterdir())]
        indexes = {}
        for arch in ARCHITECTURES:
            packages = apt_repo.merge_packages(b"", {
                package: stanza for (package, stanza_arch), stanza in stanzas.items()
                if stanza_arch == arch})
            indexes[f"main/binary-{arch}/Packages"] = packages
            # Not what compress() emits, as the live gzip came from another zlib.
            indexes[f"main/binary-{arch}/Packages.gz"] = gzip.compress(packages, compresslevel=1, mtime=0)
        release = legacy_release(indexes)
        release_gpg, inrelease = key.sign(release)
        dists = {**indexes, "Release": release, "Release.gpg": release_gpg, "InRelease": inrelease}
        for path, data in dists.items():
            (tree / DISTS / path).parent.mkdir(parents=True, exist_ok=True)
            (tree / DISTS / path).write_bytes(data)
        self.expected = {DISTS + path: data for path, data in dists.items()}
        self.expected.update({f"apt/pool/{deb.name}": deb.read_bytes() for deb in debs})
        for module in ("trawld", "libduckdb.so", "trawl", "trawl-web", "fleet-admin"):
            for debug_id in ("0DFA3A9F4E8950A64EC89E47E9A56B930", "1B68DB795BD05C7E005C654AF39C1AAC0"):
                key_path = f"symbols/{module}/{debug_id}/{module}.sym"
                (tree / key_path).parent.mkdir(parents=True)
                (tree / key_path).write_text(f"MODULE Linux x86_64 {debug_id} {module}\n")
                if module in ("trawld", "libduckdb.so"):
                    self.expected[key_path] = (tree / key_path).read_bytes()
        (tree / "gpg.key").write_bytes(key.public)
        (tree / "index.html").write_text("<!doctype html>\n")
        (tree / "CNAME").write_text("trawl.sh\n")
        (tree / "apt/dists/unrelated").write_text("not part of stable\n")

        environment = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}
        git = ["git", "-C", str(tree), "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid"]
        for arguments in (["init", "--quiet"], ["add", "--all"], ["commit", "--quiet", "-m", "fixture"]):
            subprocess.run([*git, *arguments], check=True, capture_output=True, env=environment)
        self.git_dir = tree / ".git"
        self.commit = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()


def setUpModule():
    global KEY, OTHER, ROOT, PAGES
    if not ENDPOINT:
        raise unittest.SkipTest("TRAWL_TEST_S3_ENDPOINT is not set")
    ROOT = Path(tempfile.mkdtemp(prefix="trawl-r2-test-"))
    unittest.addModuleCleanup(shutil.rmtree, ROOT, ignore_errors=True)
    KEY = TestKey()
    OTHER = TestKey()
    PAGES = GhPages(ROOT / "pages", KEY)


class BucketCase(unittest.TestCase):
    def setUp(self):
        self.bucket = new_bucket()
        temp = tempfile.TemporaryDirectory(dir=ROOT)
        self.addCleanup(temp.cleanup)
        self.work = Path(temp.name)

    def seed(self, pages=None, key=None, on_put=None):
        pages = pages or PAGES
        key = key or KEY
        with contextlib.redirect_stdout(io.StringIO()) as self.seed_output:
            return r2_publish.seed(self.bucket, pages.git_dir, pages.commit, key.public,
                                   key.fingerprint, on_put=on_put)

    def release(self, version, payload=""):
        incoming = self.work / f"incoming-{version}-{payload}"
        if not incoming.exists():
            build_release_set(incoming, version, payload)
            symbol_store(self.work / f"symbols-{version}-{payload}", version.replace(".", "")[:3])
        return incoming, self.work / f"symbols-{version}-{payload}"

    def publish(self, version, payload="", private=None, on_put=None, symbols=None):
        incoming, built_symbols = self.release(version, payload)
        return r2_publish.publish(self.bucket, incoming, symbols or built_symbols, KEY.public,
                                  private or KEY.private, KEY.fingerprint, on_put=on_put)

    def snapshot(self, prefix=""):
        return {entry.key: entry for entry in self.bucket.list(prefix)}

    def signed_release(self):
        plaintext = apt_repo.verify_inline(self.bucket.get(INRELEASE), KEY.public, KEY.fingerprint)
        return apt_repo.parse_release(plaintext)

    def assert_indexes_fetchable_by_hash(self, release):
        for path in INDEX_PATHS:
            digest = release.sha256[path][0]
            data = self.bucket.get(f"{DISTS}{path.rpartition('/')[0]}/by-hash/SHA256/{digest}")
            self.assertIsNotNone(data, f"no by-hash object for {path}")
            apt_repo.check_index(release, path, data)

    def assert_live_inrelease_resolves(self):
        """Every index the live InRelease names is where its clients will ask for it."""
        release = self.signed_release()
        if release.by_hash:
            self.assert_indexes_fetchable_by_hash(release)
        else:
            for path in INDEX_PATHS:
                apt_repo.check_index(release, path, self.bucket.get(DISTS + path))
        return release

    def versions(self, arch="amd64"):
        packages = self.bucket.get(f"{DISTS}main/binary-{arch}/Packages")
        return {apt_repo.fields(p)["Package"]: apt_repo.fields(p)["Version"]
                for p in apt_repo.paragraphs(packages)}

    def assert_refused_before_any_write(self, message, **publish_arguments):
        before = self.snapshot()
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, message):
            self.publish("1.1.0-1", on_put=recorder, **publish_arguments)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), before)


class SeedTests(BucketCase):
    def test_seed_copies_exactly_the_indexed_debs_dists_and_two_symbol_modules(self):
        recorder = Recorder()
        inventory = self.seed(on_put=recorder)

        stored = {key: self.bucket.get(key) for key in self.snapshot()}
        self.assertEqual(stored, PAGES.expected)
        self.assertEqual(len([key for key in stored if key.startswith("apt/pool/")]), 6)
        self.assertEqual(len([key for key in stored if key.startswith(DISTS)]), 7)
        self.assertEqual({key.split("/")[1] for key in stored if key.startswith("symbols/")},
                         {"trawld", "libduckdb.so"})
        self.assertEqual(inventory, [(key, len(data), sha256(data))
                                     for key, data in sorted(PAGES.expected.items())])
        self.assertEqual(self.seed_output.getvalue().splitlines()[:-1],
                         [f"{digest} {size:>12} {key}" for key, size, digest in inventory])
        self.assertEqual(recorder.keys[-1], INRELEASE)
        self.assertFalse(self.signed_release().by_hash)

    def test_seed_refuses_a_bucket_that_already_has_an_inrelease(self):
        self.seed()
        before = self.snapshot()
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "already has an InRelease"):
            self.seed(on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), before)

    def test_seed_refuses_a_bucket_that_holds_any_object(self):
        self.bucket.put("symbols/stray", b"left behind")
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "bucket is not empty"):
            self.seed(on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(list(self.snapshot()), ["symbols/stray"])

    def test_seed_refuses_a_source_not_signed_by_the_pinned_key(self):
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "does not verify against the pinned"):
            self.seed(key=OTHER, on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), {})

    def test_seed_inventory_check_fails_on_an_object_the_source_does_not_have(self):
        def plant(key):
            if key == INRELEASE:
                self.bucket.put("apt/pool/planted.deb", b"not from gh-pages")

        with self.assertRaisesRegex(RepoError, "inventory differs.*planted.deb"):
            self.seed(on_put=plant)


class PublishTests(BucketCase):
    def test_publish_writes_in_order_and_ends_with_inrelease(self):
        self.seed()
        seeded = {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}
        first = Recorder()
        self.publish("1.1.0-1", on_put=first)

        self.assertEqual([stage(key) for key in first.keys], UPLOADS + BOOTSTRAP + GENERATION)
        self.assertEqual(first.keys[-1], INRELEASE)
        published = {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}
        self.assertEqual([key for key in first.keys if stage(key) == "by-hash"],
                         [r2_publish.by_hash_key(path, generation[path])
                          for generation in (seeded, published) for path in INDEX_PATHS])
        release = self.signed_release()
        self.assertTrue(release.by_hash)
        self.assert_indexes_fetchable_by_hash(release)
        apt_repo.verify_detached(self.bucket.get(DISTS + "Release"), self.bucket.get(DISTS + "Release.gpg"),
                                 KEY.public, KEY.fingerprint)
        self.assertEqual(set(self.versions().values()), {"1.1.0-1"})
        self.assertEqual(self.snapshot().keys() - set(first.keys), PAGES.expected.keys() - set(first.keys))

        second = Recorder()
        self.publish("1.2.0-1", on_put=second)
        self.assertEqual([stage(key) for key in second.keys], UPLOADS + GENERATION)
        self.assertEqual(second.keys[-1], INRELEASE)

    def test_bootstrap_resigns_the_seeded_indexes_with_by_hash_before_any_index_changes(self):
        self.seed()
        seeded = {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}
        seeded_inrelease = self.bucket.get(INRELEASE)
        recorder = Recorder(stop_at=DISTS + INDEX_PATHS[0])
        with self.assertRaises(Interrupted):
            self.publish("1.1.0-1", on_put=recorder)

        self.assertEqual([stage(key) for key in recorder.keys], UPLOADS + BOOTSTRAP + ["by-hash"] * 4)
        self.assertNotEqual(self.bucket.get(INRELEASE), seeded_inrelease)
        self.assertEqual({path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}, seeded)
        release = self.signed_release()
        self.assertTrue(release.by_hash)
        for path in INDEX_PATHS:
            apt_repo.check_index(release, path, seeded[path])
        self.assert_indexes_fetchable_by_hash(release)
        apt_repo.verify_detached(self.bucket.get(DISTS + "Release"), self.bucket.get(DISTS + "Release.gpg"),
                                 KEY.public, KEY.fingerprint)

    def test_interrupted_publish_leaves_the_live_inrelease_resolvable(self):
        cases = {
            "bootstrap, before its Release": (None, "1.1.0-1", DISTS + "Release", 1),
            "bootstrap, before its InRelease": (None, "1.1.0-1", INRELEASE, 1),
            "first publish, after the canonical indexes": (None, "1.1.0-1", DISTS + "Release", 2),
            "later publish, after the canonical indexes": ("1.1.0-1", "1.2.0-1", DISTS + "Release", 1),
        }
        for name, (first, second, stop_at, occurrence) in cases.items():
            with self.subTest(name):
                self.bucket = new_bucket()
                self.seed()
                if first:
                    self.publish(first)
                inrelease = self.bucket.get(INRELEASE)
                canonical = self.bucket.get(DISTS + INDEX_PATHS[0])
                recorder = Recorder(stop_at, occurrence)
                with self.assertRaises(Interrupted):
                    self.publish(second, on_put=recorder)

                changed = self.bucket.get(DISTS + INDEX_PATHS[0]) != canonical
                self.assertEqual(changed, "after the canonical indexes" in name)
                if "bootstrap" in name or first:
                    self.assertEqual(self.bucket.get(INRELEASE), inrelease)
                release = self.assert_live_inrelease_resolves()
                self.assertEqual(release.by_hash, "bootstrap" not in name)

                self.publish(second)
                release = self.assert_live_inrelease_resolves()
                self.assertTrue(release.by_hash)
                apt_repo.check_index(release, INDEX_PATHS[0], self.bucket.get(DISTS + INDEX_PATHS[0]))
                self.assertEqual(set(self.versions().values()), {second})

    def test_identical_rerun_succeeds_and_changes_no_pool_object(self):
        # `+` and `~` in a pool key exercise the signed path encoding.
        version = "1.1.0~rc2+b1-1"
        self.seed()
        self.publish(version)
        pool = self.snapshot("apt/pool/")
        symbols = self.snapshot("symbols/")
        indexes = {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}
        self.assertIn(f"apt/pool/trawl-cli_{version}_amd64.deb", pool)
        # A rewritten object would get a later LastModified than this.
        time.sleep(1.1)

        writer = self.publish(version)

        self.assertEqual(writer.created, [])
        self.assertEqual(len([key for key in writer.present if key.startswith("apt/pool/")]), 6)
        self.assertEqual(self.snapshot("apt/pool/"), pool)
        self.assertEqual(self.snapshot("symbols/"), symbols)
        self.assertEqual({path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}, indexes)
        self.assert_indexes_fetchable_by_hash(self.signed_release())

    def test_colliding_deb_with_different_bytes_stops_before_any_index_write(self):
        self.seed()
        self.publish("1.1.0-1")
        before = self.snapshot()
        recorder = Recorder()

        with self.assertRaisesRegex(RepoError, r"refusing to replace apt/pool/trawl-cli_1\.1\.0-1_amd64\.deb"):
            self.publish("1.1.0-1", payload="rebuilt", on_put=recorder)

        self.assertEqual(recorder.keys, ["apt/pool/trawl-cli_1.1.0-1_amd64.deb"])
        self.assertEqual(self.snapshot(), before)

    def test_older_version_rerun_leaves_newer_stanzas_unchanged(self):
        self.seed()
        self.publish("1.10.0-1")
        indexes = {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}

        writer = self.publish("1.9.0-1")

        self.assertEqual({path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}, indexes)
        for arch in ARCHITECTURES:
            self.assertEqual(set(self.versions(arch).values()), {"1.10.0-1"})
        self.assertEqual(len([key for key in writer.created if key.startswith("apt/pool/")]), 6)
        self.assert_indexes_fetchable_by_hash(self.signed_release())

    def test_unchanged_index_keeps_the_published_packages_gz_bytes(self):
        self.seed()
        seeded = {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}
        self.assertNotEqual(seeded[INDEX_PATHS[1]], apt_repo.compress(seeded[INDEX_PATHS[0]]))

        self.publish("0.5.0-1")

        self.assertEqual({path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}, seeded)
        release = self.signed_release()
        self.assertTrue(release.by_hash)
        self.assert_indexes_fetchable_by_hash(release)

    def test_refuses_a_bucket_whose_inrelease_is_not_signed_by_the_pinned_key(self):
        pages = GhPages(self.work / "foreign-pages", OTHER)
        self.seed(pages=pages, key=OTHER)
        self.assert_refused_before_any_write("does not verify against the pinned signing key")

    def test_refuses_packages_that_do_not_match_the_inrelease_digest(self):
        self.seed()
        key = DISTS + "main/binary-arm64/Packages"
        self.bucket.put(key, self.bucket.get(key).replace(b"1.0.0-1", b"9.0.0-1"))
        self.assert_refused_before_any_write("main/binary-arm64/Packages does not match the digest")

    def test_refuses_a_signing_key_other_than_the_pinned_one(self):
        self.seed()
        self.assert_refused_before_any_write("signing key is not exactly the pinned signing key",
                                             private=OTHER.private)

    def test_refuses_a_bucket_without_an_inrelease(self):
        self.assert_refused_before_any_write("no InRelease; only seed mode starts a repository")

    def test_refuses_an_unexpected_symbol_path_before_any_write(self):
        self.seed()
        _, symbols = self.release("1.1.0-1")
        (symbols / "trawld" / "notes.txt").write_text("not a symbol file\n")
        self.assert_refused_before_any_write("unexpected symbol file: trawld/notes.txt")

    def test_refuses_a_missing_symbols_path(self):
        self.seed()
        self.assert_refused_before_any_write("symbols path is not a directory",
                                             symbols=self.work / "no-such-artifact")

    def test_refuses_a_symbols_path_that_is_a_file(self):
        self.seed()
        (self.work / "trawld.sym").write_text("MODULE Linux x86_64 A0 trawld\n")
        self.assert_refused_before_any_write("symbols path is not a directory",
                                             symbols=self.work / "trawld.sym")

    def test_refuses_a_symbols_directory_without_a_sym_file(self):
        self.seed()
        (self.work / "empty-symbols/trawld/A0").mkdir(parents=True)
        self.assert_refused_before_any_write("symbols directory holds no .sym file",
                                             symbols=self.work / "empty-symbols")


class RawServer:
    """One-shot TCP server that records a request and answers with fixed bytes."""

    def __init__(self, answer):
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.endpoint = f"http://127.0.0.1:{self.listener.getsockname()[1]}"
        self.answer = answer
        self.request = b""
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def serve(self):
        connection, _ = self.listener.accept()
        with connection:
            while b"\r\n\r\n" not in self.request:
                self.request += connection.recv(65536)
            connection.sendall(self.answer)

    def close(self):
        self.thread.join(5)
        self.listener.close()


class TransportTests(unittest.TestCase):
    SECRET = "transport-test-secret"

    def bucket(self, answer):
        server = RawServer(answer)
        self.addCleanup(server.close)
        return server, r2_publish.Bucket(server.endpoint, "bucket", "transport-test-access", self.SECRET)

    def test_get_and_list_send_no_body_and_sign_the_empty_payload(self):
        listing = b"<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"
        answers = {
            "get": (b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", lambda bucket: bucket.get("apt/x")),
            "list": (b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(listing), listing),
                     lambda bucket: bucket.list()),
        }
        for name, (answer, call) in answers.items():
            with self.subTest(name):
                server, bucket = self.bucket(answer)
                call(bucket)
                server.thread.join(5)
                head = server.request.decode().lower()
                self.assertNotIn("content-length", head)
                self.assertNotIn("transfer-encoding", head)
                self.assertIn(f"x-amz-content-sha256: {sha256(b'')}", head)

    def test_a_broken_response_is_an_s3_error_that_names_no_request_detail(self):
        answers = {
            "IncompleteRead": b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort",
            "BadStatusLine": b"not http at all\r\n\r\n",
        }
        for name, answer in answers.items():
            with self.subTest(name):
                _, bucket = self.bucket(answer)
                with self.assertRaises(r2_publish.S3Error) as raised:
                    bucket.get("apt/pool/x.deb")
                self.assertEqual(str(raised.exception), f"GET apt/pool/x.deb: {name}")
                self.assertIsNone(raised.exception.__cause__)


class BucketHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        data = self.server.bucket.get(self.path.lstrip("/"))
        self.server.requests.append((self.path, 200 if data is not None else 404))
        self.send_response(200 if data is not None else 404)
        self.send_header("Content-Length", str(len(data or b"")))
        self.end_headers()
        self.wfile.write(data or b"")

    def log_message(self, *arguments):
        pass


APT_SCRIPT = """
set -eu
rm -f /etc/apt/sources.list /etc/apt/sources.list.d/*
install -D -m 644 /fixture/trawl.asc /etc/apt/keyrings/trawl.asc
echo "deb [signed-by=/etc/apt/keyrings/trawl.asc] http://127.0.0.1:$PORT/apt stable main" \
  > /etc/apt/sources.list.d/trawl.list
apt-get -o Debug::Acquire::http=true -o APT::Update::Error-Mode=any update
apt-get -o Debug::Acquire::http=true install --yes --download-only trawl-cli
ls /var/cache/apt/archives/*.deb
"""


@unittest.skipUnless(APT_IMAGE, "TRAWL_TEST_APT_IMAGE is not set")
class AptClientTests(BucketCase):
    @classmethod
    def setUpClass(cls):
        cls.log = Path(os.environ.get("TRAWL_TEST_APT_LOG") or ROOT / "apt.log")
        cls.log.parent.mkdir(parents=True, exist_ok=True)
        cls.log.write_text("")

    def setUp(self):
        super().setUp()
        self.key_file = self.work / "trawl.asc"
        self.key_file.write_bytes(KEY.public)
        self.key_file.chmod(0o644)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), BucketHandler)
        self.server.bucket = self.bucket
        self.server.requests = []
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def apt(self, phase, version, by_hash):
        """Run a fresh stock client; it must download `version`, reading indexes one way only."""
        self.server.requests.clear()
        result = subprocess.run(
            ["docker", "run", "--rm", "--network", "host",
             "-e", f"PORT={self.server.server_address[1]}",
             "-v", f"{self.key_file}:/fixture/trawl.asc:ro", APT_IMAGE, "sh", "-c", APT_SCRIPT],
            capture_output=True, text=True, timeout=300)
        output = result.stdout + result.stderr
        with self.log.open("a") as log:
            log.write(f"===== {self._testMethodName}: {phase}: exit {result.returncode} =====\n{output}\n")
        self.assertEqual(result.returncode, 0, output)
        for package in ("trawl-cli", "trawl-runtime"):
            self.assertRegex(output, rf"archives/{package}_{re.escape(version)}_a(md|rm)64\.deb")
        indexes = [(path, status) for path, status in self.server.requests if "/main/binary-" in path]
        self.assertTrue(indexes)
        for path, status in indexes:
            self.assertEqual(status, 200, path)
            self.assertEqual(bool(re.search(r"/by-hash/SHA256/[0-9a-f]{64}$", path)), by_hash, path)
        if by_hash:
            self.assertRegex(output, r"GET /apt/dists/stable/main/binary-\w+/by-hash/SHA256/[0-9a-f]{64}")

    def interrupt(self, version, stop_at, occurrence):
        with self.assertRaises(Interrupted):
            self.publish(version, on_put=Recorder(stop_at, occurrence))

    def test_stock_apt_client_across_a_seed_and_two_publishes(self):
        self.seed()
        self.apt("seed", SEEDED, by_hash=False)
        self.publish("1.1.0-1")
        self.apt("first publish", "1.1.0-1", by_hash=True)
        self.publish("1.2.0-1")
        self.apt("second publish", "1.2.0-1", by_hash=True)

    def test_stock_apt_reads_the_old_version_when_the_first_publish_stops_before_inrelease(self):
        self.seed()
        self.interrupt("1.1.0-1", DISTS + "Release", occurrence=2)
        self.assertEqual(set(self.versions().values()), {"1.1.0-1"})
        self.apt("stopped after the canonical indexes", SEEDED, by_hash=True)
        self.publish("1.1.0-1")
        self.apt("rerun to completion", "1.1.0-1", by_hash=True)

    def test_stock_apt_reads_the_old_version_when_the_bootstrap_stops_midway(self):
        for stop_at in (DISTS + "Release", DISTS + "Release.gpg", INRELEASE):
            with self.subTest(stop_at=stop_at):
                self.bucket = self.server.bucket = new_bucket()
                self.seed()
                self.interrupt("1.1.0-1", stop_at, occurrence=1)
                self.apt(f"bootstrap stopped before {stop_at}", SEEDED, by_hash=False)
                self.publish("1.1.0-1")
                self.apt(f"rerun after a stop before {stop_at}", "1.1.0-1", by_hash=True)


if __name__ == "__main__":
    unittest.main()
