"""Run the publisher and seed mode against a real S3-compatible server, then a stock apt client.

Skipped unless TRAWL_TEST_S3_ENDPOINT names a disposable server; the apt test also needs
TRAWL_TEST_APT_IMAGE and Docker.
"""

import contextlib
from datetime import datetime, timedelta, timezone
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


FRAMINGS = {
    "leading text": lambda inrelease: b"Suite: unsigned\n\n" + inrelease,
    "trailing text": lambda inrelease: inrelease + b"Suite: unsigned\n",
    "two signed messages": lambda inrelease: inrelease + inrelease,
}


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

    def __init__(self, root, key, stale_release=False, frame=None):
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
        if frame:
            inrelease = frame(inrelease)
        if stale_release:
            release = release.replace(b"16:34:57", b"16:34:50")
            release_gpg = key.sign(release)[0]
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

    def bootstrap(self, private=None, on_put=None, now=None):
        return r2_publish.bootstrap(self.bucket, KEY.public, private or KEY.private, KEY.fingerprint,
                                    on_put=on_put, now=now)

    def repository(self):
        """A seeded and bootstrapped repository, the state every publish starts from."""
        self.seed()
        self.bootstrap()

    def publish(self, version, payload="", private=None, on_put=None, symbols=None, now=None):
        incoming, built_symbols = self.release(version, payload)
        return r2_publish.publish(self.bucket, incoming, symbols or built_symbols, KEY.public,
                                  private or KEY.private, KEY.fingerprint, on_put=on_put, now=now)

    def indexes(self):
        return {path: self.bucket.get(DISTS + path) for path in INDEX_PATHS}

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

    def assert_refused_before_any_write(self, message, **arguments):
        for name, operation in {"publish": lambda **options: self.publish("1.1.0-1", **options),
                                "bootstrap": self.bootstrap}.items():
            if name == "bootstrap" and "symbols" in arguments:
                continue
            with self.subTest(name):
                before = self.snapshot()
                recorder = Recorder()
                with self.assertRaisesRegex(RepoError, message):
                    operation(on_put=recorder, **arguments)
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

    def test_seed_refuses_a_release_from_another_generation_than_inrelease(self):
        pages = GhPages(self.work / "stale-pages", KEY, stale_release=True)
        apt_repo.verify_detached(pages.expected[DISTS + "Release"], pages.expected[DISTS + "Release.gpg"],
                                 KEY.public, KEY.fingerprint)
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "InRelease and Release are not the same generation"):
            self.seed(pages=pages, on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), {})

    def test_seed_refuses_an_inrelease_framing_apt_would_reject(self):
        for name, frame in FRAMINGS.items():
            with self.subTest(name):
                pages = GhPages(self.work / name.replace(" ", "-"), KEY, frame=frame)
                recorder = Recorder()
                with self.assertRaisesRegex(RepoError, "apt would reject this InRelease"):
                    self.seed(pages=pages, on_put=recorder)
                self.assertEqual(recorder.keys, [])
                self.assertEqual(self.snapshot(), {})

    def test_seed_inventory_check_fails_on_an_object_the_source_does_not_have(self):
        def plant(key):
            if key == INRELEASE:
                self.bucket.put("apt/pool/planted.deb", b"not from gh-pages")

        with self.assertRaisesRegex(RepoError, "inventory differs.*planted.deb"):
            self.seed(on_put=plant)


class BootstrapTests(BucketCase):
    def test_bootstrap_resigns_the_unchanged_indexes_with_by_hash(self):
        self.seed()
        before = self.snapshot()
        seeded = self.indexes()
        recorder = Recorder()
        writer = self.bootstrap(on_put=recorder)

        self.assertEqual([stage(key) for key in recorder.keys], BOOTSTRAP)
        self.assertEqual(recorder.keys[:4], [r2_publish.by_hash_key(path, seeded[path]) for path in INDEX_PATHS])
        self.assertEqual(writer.created, recorder.keys[:4])
        after = self.snapshot()
        self.assertEqual(set(after), set(PAGES.expected) | set(recorder.keys))
        untouched = [key for key in before if key not in recorder.keys]
        self.assertEqual(len(untouched), len(before) - 3)
        self.assertEqual({key: after[key] for key in untouched}, {key: before[key] for key in untouched})
        release = self.signed_release()
        self.assertTrue(release.by_hash)
        for path in INDEX_PATHS:
            apt_repo.check_index(release, path, seeded[path])
        self.assert_indexes_fetchable_by_hash(release)
        self.assertTrue(apt_repo.same_signed_text(
            apt_repo.verify_inline(self.bucket.get(INRELEASE), KEY.public, KEY.fingerprint),
            self.bucket.get(DISTS + "Release")))
        apt_repo.verify_detached(self.bucket.get(DISTS + "Release"), self.bucket.get(DISTS + "Release.gpg"),
                                 KEY.public, KEY.fingerprint)

    def test_bootstrap_of_a_by_hash_repository_writes_nothing(self):
        self.repository()
        before = self.snapshot()
        recorder = Recorder()
        writer = self.bootstrap(on_put=recorder)
        self.assertEqual((recorder.keys, writer.created, writer.present, writer.replaced), ([], [], [], []))
        self.assertEqual(self.snapshot(), before)

    def test_interrupted_bootstrap_leaves_the_seeded_inrelease_resolvable_and_reruns(self):
        for stop_at in (r2_publish.by_hash_key(INDEX_PATHS[2], PAGES.expected[DISTS + INDEX_PATHS[2]]),
                        DISTS + "Release", DISTS + "Release.gpg", INRELEASE):
            with self.subTest(stop_at=stop_at):
                self.bucket = new_bucket()
                self.seed()
                with self.assertRaises(Interrupted):
                    self.bootstrap(on_put=Recorder(stop_at))
                self.assertEqual(self.bucket.get(INRELEASE), PAGES.expected[INRELEASE])
                self.assertFalse(self.assert_live_inrelease_resolves().by_hash)

                self.bootstrap()
                self.assertTrue(self.assert_live_inrelease_resolves().by_hash)
                self.assertEqual(self.indexes(), {path: PAGES.expected[DISTS + path] for path in INDEX_PATHS})

    def test_bootstrap_date_is_after_the_seeded_date_when_the_clock_is_behind(self):
        self.seed()
        seeded = self.signed_release().date
        self.assertEqual(seeded, datetime(2026, 11, 13, 16, 34, 57, tzinfo=timezone.utc))
        self.bootstrap(now=datetime(2020, 1, 1, tzinfo=timezone.utc))
        self.assertEqual(self.signed_release().date, seeded + timedelta(seconds=1))
        self.assertIn(b"Date: Fri, 13 Nov 2026 16:34:58 +0000\n", self.bucket.get(DISTS + "Release"))


class PublishTests(BucketCase):
    def test_publish_writes_in_order_and_ends_with_inrelease(self):
        self.repository()
        before = set(self.snapshot())
        bootstrapped = self.signed_release()
        recorder = Recorder()
        self.publish("1.1.0-1", on_put=recorder)

        self.assertEqual([stage(key) for key in recorder.keys], UPLOADS + GENERATION)
        self.assertEqual(recorder.keys[-1], INRELEASE)
        published = self.indexes()
        self.assertEqual([key for key in recorder.keys if stage(key) == "by-hash"],
                         [r2_publish.by_hash_key(path, published[path]) for path in INDEX_PATHS])
        self.assertEqual(set(self.snapshot()), before | set(recorder.keys))
        self.assertEqual(len(before | set(recorder.keys)), len(before) + 12)
        release = self.signed_release()
        self.assertTrue(release.by_hash)
        self.assert_indexes_fetchable_by_hash(release)
        self.assert_indexes_fetchable_by_hash(bootstrapped)
        apt_repo.verify_detached(self.bucket.get(DISTS + "Release"), self.bucket.get(DISTS + "Release.gpg"),
                                 KEY.public, KEY.fingerprint)
        self.assertEqual(set(self.versions().values()), {"1.1.0-1"})

    def test_publish_refuses_a_seeded_repository_that_was_not_bootstrapped(self):
        self.seed()
        before = self.snapshot()
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "run the bootstrap subcommand before the first publish"):
            self.publish("1.1.0-1", on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), before)

    def test_interrupted_publish_leaves_the_previous_inrelease_resolvable(self):
        for first, second in [(None, "1.1.0-1"), ("1.1.0-1", "1.2.0-1")]:
            with self.subTest(previous=first or "bootstrap"):
                self.bucket = new_bucket()
                self.repository()
                if first:
                    self.publish(first)
                inrelease = self.bucket.get(INRELEASE)
                canonical = self.indexes()
                recorder = Recorder(stop_at=DISTS + "Release")
                with self.assertRaises(Interrupted):
                    self.publish(second, on_put=recorder)

                self.assertEqual(stage(recorder.keys[-1]), "index")
                for path in INDEX_PATHS:
                    self.assertNotEqual(self.bucket.get(DISTS + path), canonical[path])
                self.assertEqual(self.bucket.get(INRELEASE), inrelease)
                release = self.signed_release()
                self.assert_indexes_fetchable_by_hash(release)
                for path in INDEX_PATHS:
                    apt_repo.check_index(release, path, canonical[path])

                self.publish(second)
                release = self.signed_release()
                self.assert_indexes_fetchable_by_hash(release)
                for path in INDEX_PATHS:
                    apt_repo.check_index(release, path, self.bucket.get(DISTS + path))
                self.assertEqual(set(self.versions().values()), {second})

    def test_release_date_never_goes_back_when_the_clock_is_behind(self):
        self.repository()
        behind = datetime(2020, 1, 1, tzinfo=timezone.utc)
        dates = [self.signed_release().date]
        for version in ("1.1.0-1", "1.2.0-1", "1.2.0-1"):
            self.publish(version, now=behind)
            dates.append(self.signed_release().date)
        self.assertEqual(dates, [dates[0] + timedelta(seconds=step) for step in range(4)])
        ahead = dates[-1] + timedelta(days=2, microseconds=7)
        self.publish("1.3.0-1", now=ahead)
        self.assertEqual(self.signed_release().date, ahead.replace(microsecond=0))

    def test_identical_rerun_succeeds_and_changes_no_pool_object(self):
        # `+` and `~` in a pool key exercise the signed path encoding.
        version = "1.1.0~rc2+b1-1"
        self.repository()
        self.publish(version)
        pool = self.snapshot("apt/pool/")
        symbols = self.snapshot("symbols/")
        indexes = self.indexes()
        self.assertIn(f"apt/pool/trawl-cli_{version}_amd64.deb", pool)
        # A rewritten object would get a later LastModified than this.
        time.sleep(1.1)

        writer = self.publish(version)

        self.assertEqual(writer.created, [])
        self.assertEqual(len([key for key in writer.present if key.startswith("apt/pool/")]), 6)
        self.assertEqual(self.snapshot("apt/pool/"), pool)
        self.assertEqual(self.snapshot("symbols/"), symbols)
        self.assertEqual(self.indexes(), indexes)
        self.assert_indexes_fetchable_by_hash(self.signed_release())

    def test_colliding_deb_with_different_bytes_stops_before_any_index_write(self):
        self.repository()
        self.publish("1.1.0-1")
        before = self.snapshot()
        recorder = Recorder()

        with self.assertRaisesRegex(RepoError, r"refusing to replace apt/pool/trawl-cli_1\.1\.0-1_amd64\.deb"):
            self.publish("1.1.0-1", payload="rebuilt", on_put=recorder)

        self.assertEqual(recorder.keys, ["apt/pool/trawl-cli_1.1.0-1_amd64.deb"])
        self.assertEqual(self.snapshot(), before)

    def test_older_version_rerun_leaves_newer_stanzas_unchanged(self):
        self.repository()
        self.publish("1.10.0-1")
        indexes = self.indexes()

        writer = self.publish("1.9.0-1")

        self.assertEqual(self.indexes(), indexes)
        for arch in ARCHITECTURES:
            self.assertEqual(set(self.versions(arch).values()), {"1.10.0-1"})
        self.assertEqual(len([key for key in writer.created if key.startswith("apt/pool/")]), 6)
        self.assert_indexes_fetchable_by_hash(self.signed_release())

    def test_unchanged_index_keeps_the_published_packages_gz_bytes(self):
        self.repository()
        seeded = self.indexes()
        self.assertEqual(seeded, {path: PAGES.expected[DISTS + path] for path in INDEX_PATHS})
        self.assertNotEqual(seeded[INDEX_PATHS[1]], apt_repo.compress(seeded[INDEX_PATHS[0]]))

        self.publish("0.5.0-1")

        self.assertEqual(self.indexes(), seeded)
        self.assert_indexes_fetchable_by_hash(self.signed_release())

    def test_refuses_a_bucket_whose_inrelease_is_not_signed_by_the_pinned_key(self):
        pages = GhPages(self.work / "foreign-pages", OTHER)
        self.seed(pages=pages, key=OTHER)
        self.assert_refused_before_any_write("does not verify against the pinned signing key")

    def test_refuses_a_bucket_inrelease_framing_apt_would_reject(self):
        for state, prepare in {"seeded": self.seed, "by-hash": self.repository}.items():
            for name, frame in FRAMINGS.items():
                with self.subTest(state=state, framing=name):
                    self.bucket = new_bucket()
                    prepare()
                    self.bucket.put(INRELEASE, frame(self.bucket.get(INRELEASE)))
                    self.assert_refused_before_any_write("apt would reject this InRelease")

    def test_refuses_seeded_packages_that_do_not_match_the_inrelease_digest(self):
        self.seed()
        key = DISTS + "main/binary-arm64/Packages"
        self.bucket.put(key, self.bucket.get(key).replace(b"1.0.0-1", b"9.0.0-1"))
        before = self.snapshot()
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "main/binary-arm64/Packages does not match the digest"):
            self.bootstrap(on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), before)

    def test_refuses_by_hash_packages_that_do_not_match_the_inrelease_digest(self):
        self.repository()
        path = "main/binary-arm64/Packages"
        key = r2_publish.by_hash_key(path, self.bucket.get(DISTS + path))
        self.bucket.put(key, self.bucket.get(key).replace(b"1.0.0-1", b"9.0.0-1"))
        before = self.snapshot()
        recorder = Recorder()
        with self.assertRaisesRegex(RepoError, "main/binary-arm64/Packages does not match the digest"):
            self.publish("1.1.0-1", on_put=recorder)
        self.assertEqual(recorder.keys, [])
        self.assertEqual(self.snapshot(), before)

    def test_refuses_a_signing_key_other_than_the_pinned_one(self):
        for prepare in (self.seed, self.bootstrap):
            prepare()
            self.assert_refused_before_any_write("signing key is not exactly the pinned signing key",
                                                 private=OTHER.private)

    def test_refuses_a_bucket_without_an_inrelease(self):
        self.assert_refused_before_any_write("no InRelease; only seed mode starts a repository")

    def test_refuses_an_unexpected_symbol_path_before_any_write(self):
        self.repository()
        _, symbols = self.release("1.1.0-1")
        (symbols / "trawld" / "notes.txt").write_text("not a symbol file\n")
        self.assert_refused_before_any_write("unexpected symbol file: trawld/notes.txt", symbols=symbols)

    def test_refuses_a_missing_symbols_path(self):
        self.repository()
        self.assert_refused_before_any_write("symbols path is not a directory",
                                             symbols=self.work / "no-such-artifact")

    def test_refuses_a_symbols_path_that_is_a_file(self):
        self.repository()
        (self.work / "trawld.sym").write_text("MODULE Linux x86_64 A0 trawld\n")
        self.assert_refused_before_any_write("symbols path is not a directory",
                                             symbols=self.work / "trawld.sym")

    def test_refuses_a_symbols_directory_without_a_sym_file(self):
        self.repository()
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

    def test_locked_create_only_409_routes_to_byte_comparison_while_other_409_fails(self):
        locked_xml = (
            b'<?xml version="1.0" encoding="UTF-8"?>'
            b"<Error><Code>ObjectLockedByBucketPolicy</Code>"
            b"<Message>The object is locked by the bucket policy.</Message></Error>"
        )
        other_xml = b"<Error><Code>OperationAborted</Code></Error>"
        stored = b"same-deb-bytes"

        class LockedHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_PUT(self):
                length = int(self.headers.get("Content-Length", "0"))
                self.rfile.read(length)
                body = self.server.put_body
                self.send_response(409)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", str(len(stored)))
                self.end_headers()
                self.wfile.write(stored)

            def log_message(self, *arguments):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), LockedHandler)
        server.put_body = locked_xml
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        endpoint = f"http://127.0.0.1:{server.server_address[1]}"
        bucket = r2_publish.Bucket(endpoint, "bucket", "access", self.SECRET)

        # Matching bytes under a locked prefix count as an idempotent retry.
        writer = r2_publish.Writer(bucket, None)
        writer.create("apt/pool/trawl-cli_1.0.0-1_amd64.deb", stored)
        self.assertEqual(writer.present, ["apt/pool/trawl-cli_1.0.0-1_amd64.deb"])
        self.assertEqual(writer.created, [])

        # Differing bytes under a locked prefix remain fatal.
        with self.assertRaisesRegex(RepoError, "refusing to replace .* different bytes"):
            r2_publish.Writer(bucket, None).create("apt/pool/trawl-cli_1.0.0-1_amd64.deb", b"other-bytes")

        # Non-create-only replace still fails with S3Error on 409 ObjectLockedByBucketPolicy.
        with self.assertRaisesRegex(r2_publish.S3Error, "HTTP 409 ObjectLockedByBucketPolicy"):
            bucket.put("apt/pool/trawl-cli_1.0.0-1_amd64.deb", stored, create_only=False)

        # Unrelated 409 error codes still fail even on create_only.
        server.put_body = other_xml
        with self.assertRaisesRegex(r2_publish.S3Error, "HTTP 409 OperationAborted"):
            bucket.put("apt/pool/trawl-cli_1.0.0-1_amd64.deb", stored, create_only=True)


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


APT_UPDATE = """
set -eu
rm -f /etc/apt/sources.list /etc/apt/sources.list.d/*
install -D -m 644 /fixture/trawl.asc /etc/apt/keyrings/trawl.asc
echo "deb [signed-by=/etc/apt/keyrings/trawl.asc] http://127.0.0.1:$PORT/apt stable main" \
  > /etc/apt/sources.list.d/trawl.list
apt-get -o Debug::Acquire::http=true -o APT::Update::Error-Mode=any update
"""
APT_INSTALL = """
set -eu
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

    def client(self):
        """Start a stock Debian container that lives until the test ends."""
        name = f"trawl-apt-{uuid.uuid4().hex[:12]}"
        subprocess.run(
            ["docker", "run", "--detach", "--rm", "--name", name, "--network", "host",
             "-e", f"PORT={self.server.server_address[1]}",
             "-v", f"{self.key_file}:/fixture/trawl.asc:ro", APT_IMAGE, "sleep", "600"],
            check=True, capture_output=True, timeout=300)
        self.addCleanup(subprocess.run, ["docker", "rm", "--force", name], capture_output=True)
        return name

    def run_in(self, client, phase, script):
        self.server.requests.clear()
        result = subprocess.run(["docker", "exec", client, "sh", "-c", script],
                                capture_output=True, text=True, timeout=300)
        output = result.stdout + result.stderr
        with self.log.open("a") as log:
            log.write(f"===== {self._testMethodName}: {phase}: exit {result.returncode} =====\n{output}\n")
        self.assertEqual(result.returncode, 0, output)
        return output

    def update(self, client, phase, by_hash):
        """`apt-get update` must read every index one way only: by hash, or canonical."""
        output = self.run_in(client, phase, APT_UPDATE)
        indexes = [(path, status) for path, status in self.server.requests if "/main/binary-" in path]
        self.assertTrue(indexes)
        for path, status in indexes:
            self.assertEqual(status, 200, path)
            self.assertEqual(bool(re.search(r"/by-hash/SHA256/[0-9a-f]{64}$", path)), by_hash, path)
        if by_hash:
            self.assertRegex(output, r"GET /apt/dists/stable/main/binary-\w+/by-hash/SHA256/[0-9a-f]{64}")

    def install(self, client, phase, version):
        output = self.run_in(client, phase, APT_INSTALL)
        for package in ("trawl-cli", "trawl-runtime"):
            self.assertRegex(output, rf"archives/{package}_{re.escape(version)}_a(md|rm)64\.deb")
        self.assertEqual([status for _, status in self.server.requests], [200, 200])

    def apt(self, phase, version, by_hash):
        """A fresh stock client updates and downloads `version`."""
        client = self.client()
        self.update(client, f"{phase}: update", by_hash)
        self.install(client, f"{phase}: install", version)

    def test_stock_apt_client_across_a_seed_a_bootstrap_and_two_publishes(self):
        self.seed()
        self.apt("seed", SEEDED, by_hash=False)
        self.bootstrap()
        self.apt("bootstrap", SEEDED, by_hash=True)
        self.publish("1.1.0-1")
        self.apt("first publish", "1.1.0-1", by_hash=True)
        self.publish("1.2.0-1")
        self.apt("second publish", "1.2.0-1", by_hash=True)

    def test_stock_apt_reads_the_seeded_repository_when_the_bootstrap_stops_at_any_write(self):
        by_hash = r2_publish.by_hash_key(INDEX_PATHS[1], PAGES.expected[DISTS + INDEX_PATHS[1]])
        for stop_at in (by_hash, DISTS + "Release", DISTS + "Release.gpg", INRELEASE):
            with self.subTest(stop_at=stop_at):
                self.bucket = self.server.bucket = new_bucket()
                self.seed()
                with self.assertRaises(Interrupted):
                    self.bootstrap(on_put=Recorder(stop_at))
                self.apt(f"bootstrap stopped before {stage(stop_at)}", SEEDED, by_hash=False)
                self.bootstrap()
                self.apt(f"bootstrap rerun after a stop before {stage(stop_at)}", SEEDED, by_hash=True)

    def test_stock_apt_reads_the_old_version_when_a_publish_stops_before_inrelease(self):
        self.repository()
        with self.assertRaises(Interrupted):
            self.publish("1.1.0-1", on_put=Recorder(DISTS + "Release"))
        self.assertEqual(set(self.versions().values()), {"1.1.0-1"})
        self.apt("publish stopped after the canonical indexes", SEEDED, by_hash=True)
        self.publish("1.1.0-1")
        self.apt("publish rerun to completion", "1.1.0-1", by_hash=True)

    def test_client_that_updated_before_a_publish_still_downloads_its_listed_version(self):
        self.repository()
        client = self.client()
        self.update(client, "update after bootstrap", by_hash=True)
        self.publish("1.1.0-1")
        self.install(client, "install after a completed publish", SEEDED)
        self.update(client, "update again", by_hash=True)
        self.install(client, "install the new version", "1.1.0-1")


if __name__ == "__main__":
    unittest.main()
