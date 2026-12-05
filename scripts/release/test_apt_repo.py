"""Check the index builder, Release format and signature pinning with real dpkg and gpg."""

from datetime import datetime, timedelta, timezone
import gzip
import inspect
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

import apt_repo
from apt_repo import ARCHITECTURES, INDEX_PATHS, PACKAGES, RepoError
import r2_publish


def build_deb(directory, name, arch, version, payload=""):
    directory.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as staging:
        staging = Path(staging)
        (staging / "DEBIAN").mkdir()
        depends = f"Depends: trawl-runtime (= {version})\n" if name != "trawl-runtime" else ""
        (staging / "DEBIAN/control").write_text(
            f"Package: {name}\nVersion: {version}\nArchitecture: {arch}\n{depends}"
            "Maintainer: Release test <release@example.invalid>\n"
            "Description: Disposable release fixture\n metadata continuation\n"
        )
        (staging / "payload").write_text(f"{name} {arch} {version} {payload}\n")
        target = directory / f"{name}_{version}_{arch}.deb"
        subprocess.run(["dpkg-deb", "--build", "--root-owner-group", str(staging), str(target)],
                       check=True, capture_output=True)
    return target


def build_release_set(directory, version, payload=""):
    return [build_deb(directory, name, arch, version, payload)
            for arch in ARCHITECTURES for name in PACKAGES]


class TestKey:
    """A throwaway signing key; no test reads the production key."""

    def __init__(self):
        home = tempfile.mkdtemp(prefix="trawl-test-key-")
        gpg = ["gpg", "--homedir", home, "--batch", "--pinentry-mode", "loopback", "--passphrase", ""]
        try:
            subprocess.run([*gpg, "--quick-gen-key", "Trawl test <release@example.invalid>",
                            "ed25519", "sign", "never"], check=True, capture_output=True)
            self.public = subprocess.check_output([*gpg, "--armor", "--export"])
            self.private = subprocess.check_output([*gpg, "--armor", "--export-secret-keys"])
            listing = subprocess.check_output([*gpg, "--with-colons", "--list-keys"],
                                              stderr=subprocess.DEVNULL)
            self.fingerprint = apt_repo.primary_fingerprints(listing)[0]
        finally:
            subprocess.run(["gpgconf", "--homedir", home, "--kill", "gpg-agent"], capture_output=True)
            shutil.rmtree(home, ignore_errors=True)

    def sign(self, release):
        with apt_repo.signer(self.private, self.fingerprint) as sign:
            return sign(release)


def setUpModule():
    global KEY, OTHER
    KEY = TestKey()
    OTHER = TestKey()


def indexes_for(stanzas):
    indexes = {}
    for arch in ARCHITECTURES:
        packages = apt_repo.merge_packages(b"", {
            package: stanza for (package, stanza_arch), stanza in stanzas.items() if stanza_arch == arch
        })
        indexes[f"main/binary-{arch}/Packages"] = packages
        indexes[f"main/binary-{arch}/Packages.gz"] = apt_repo.compress(packages)
    return indexes


class IndexTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def scan(self, version, payload=""):
        directory = self.root / f"incoming-{version}-{payload}"
        build_release_set(directory, version, payload)
        return apt_repo.scan(apt_repo.inspect_incoming(directory))

    def test_release_has_one_date_by_hash_and_only_sha256_index_entries(self):
        indexes = indexes_for(self.scan("1.0.0-1"))
        now = datetime(2026, 12, 4, 9, 5, 7, tzinfo=timezone(timedelta(hours=-5)))
        release = apt_repo.build_release(indexes, now).decode()
        lines = release.splitlines()

        with self.subTest("exactly one Date, in UTC"):
            self.assertEqual([line for line in lines if line.startswith("Date:")],
                             ["Date: Fri, 04 Dec 2026 14:05:07 +0000"])
        with self.subTest("Acquire-By-Hash: yes"):
            self.assertIn("Acquire-By-Hash: yes", lines)
        with self.subTest("SHA256 section only"):
            sections = [line for line in lines if line.endswith(":")]
            self.assertEqual(sections, ["SHA256:"])
            for digest in ("MD5Sum", "SHA1", "SHA512"):
                self.assertNotIn(digest, release)
        with self.subTest("no Valid-Until"):
            self.assertNotIn("Valid-Until", release)
        with self.subTest("no Release entry"):
            entries = [line.split() for line in lines if line.startswith(" ")]
            self.assertEqual([entry[2] for entry in entries], list(INDEX_PATHS))
            self.assertEqual({entry[2]: (entry[0], int(entry[1])) for entry in entries},
                             {path: (apt_repo.sha256(data), len(data)) for path, data in indexes.items()})
        with self.subTest("identity fields"):
            self.assertEqual(lines[:6], [
                "Origin: Trawl", "Label: Trawl", "Suite: stable", "Codename: stable",
                "Architectures: amd64 arm64", "Components: main",
            ])
        parsed = apt_repo.parse_release(release.encode())
        self.assertTrue(parsed.by_hash)
        for path, data in indexes.items():
            apt_repo.check_index(parsed, path, data)

    def test_release_refuses_an_incomplete_index_set(self):
        indexes = indexes_for(self.scan("1.0.0-1"))
        del indexes["main/binary-arm64/Packages.gz"]
        with self.assertRaises(RepoError):
            apt_repo.build_release(indexes, datetime.now(timezone.utc))

    def test_packages_gz_is_deterministic(self):
        packages = indexes_for(self.scan("1.0.0-1"))["main/binary-amd64/Packages"]
        compressed = apt_repo.compress(packages)
        self.assertEqual(compressed, apt_repo.compress(packages))
        self.assertEqual(gzip.decompress(compressed), packages)
        self.assertEqual(compressed[3], 0, "no file name flag")
        self.assertEqual(compressed[4:8], b"\0\0\0\0", "no mtime")

    def test_legacy_release_with_two_dates_and_a_self_entry_parses(self):
        indexes = indexes_for(self.scan("1.0.0-1"))
        parsed = apt_repo.parse_release(legacy_release(indexes))
        self.assertFalse(parsed.by_hash)
        self.assertEqual(parsed.date, datetime(2026, 11, 13, 16, 34, 57, tzinfo=timezone.utc))
        self.assertEqual(set(parsed.sha256), {"Release", *INDEX_PATHS})
        with self.assertRaisesRegex(RepoError, "does not match the digest"):
            apt_repo.check_index(parsed, INDEX_PATHS[0], indexes[INDEX_PATHS[0]] + b"\n")

    def test_release_date_is_the_latest_date_line_and_is_parsed_strictly(self):
        release = apt_repo.build_release(indexes_for(self.scan("1.0.0-1")),
                                         datetime(2026, 12, 4, 14, 5, 7, tzinfo=timezone.utc))
        first = b"Date: Fri, 04 Dec 2026 14:05:07 +0000\n"
        self.assertIn(first, release)
        for second, expected in [(b"Date: Fri, 04 Dec 2026 14:05:09 +0000\n", 9),
                                 (b"Date: Fri, 04 Dec 2026 14:05:03 UTC\n", 7)]:
            parsed = apt_repo.parse_release(release.replace(first, first + second))
            self.assertEqual(parsed.date, datetime(2026, 12, 4, 14, 5, expected, tzinfo=timezone.utc))
        malformed = [b"", b"Date: 2026-12-04T14:05:07Z\n", b"Date: Fri, 04 Dec 2026 14:05:07 -0000\n",
                     b"Date: Fri, 04 Dec 2026 14:05:07 +0100\n", b"Date: Thu, 04 Dec 2026 14:05:07 +0000\n",
                     b"Date: Fri, 31 Feb 2026 14:05:07 +0000\n", b"Date: Fri, 4 Dec 2026 14:05:07 +0000\n",
                     b"Date: Fri, 04 Dec 2026 14:05:07 +0000 trailing\n"]
        for line in malformed:
            with self.subTest(line=line), self.assertRaisesRegex(RepoError, "Date"):
                apt_repo.parse_release(release.replace(first, line))
        with self.assertRaisesRegex(RepoError, "malformed Date"):
            apt_repo.parse_release(release.replace(first, first + malformed[1]))

    def test_generation_date_is_strictly_after_the_previous_one(self):
        previous = datetime(2026, 11, 13, 16, 34, 57, tzinfo=timezone.utc)
        second = timedelta(seconds=1)
        for now, expected in [
            (previous - timedelta(days=30), previous + second),
            (previous, previous + second),
            (previous + timedelta(microseconds=999999), previous + second),
            (previous + timedelta(seconds=1, microseconds=5), previous + second),
            (datetime(2026, 12, 4, 9, 5, 7, 250, tzinfo=timezone(timedelta(hours=-5))),
             datetime(2026, 12, 4, 14, 5, 7, tzinfo=timezone.utc)),
        ]:
            with self.subTest(now=now):
                self.assertEqual(apt_repo.generation_date(previous, now), expected)
        self.assertGreater(apt_repo.generation_date(previous), previous)

    def test_higher_version_replaces_its_stanza_and_keeps_the_rest_byte_for_byte(self):
        old = self.scan("1.0.0-1")
        new = self.scan("1.10.0-1")
        published = indexes_for(old)["main/binary-amd64/Packages"]
        merged = apt_repo.merge_packages(published, {"trawl-cli": new[("trawl-cli", "amd64")]})
        self.assertEqual(apt_repo.paragraphs(merged), [
            new[("trawl-cli", "amd64")][1],
            old[("trawl-runtime", "amd64")][1],
            old[("trawl-server", "amd64")][1],
        ])

    def test_equal_or_lower_version_returns_the_published_bytes(self):
        published = indexes_for(self.scan("1.10.0-1"))["main/binary-arm64/Packages"]
        for version, payload in [("1.10.0-1", "rebuilt"), ("1.9.0-1", "")]:
            with self.subTest(version=version):
                incoming = {package: stanza for (package, arch), stanza
                            in self.scan(version, payload).items() if arch == "arm64"}
                self.assertEqual(apt_repo.merge_packages(published, incoming), published)

    def test_incoming_set_must_be_the_six_supported_packages(self):
        cases = {
            "missing incoming supported packages": lambda d: (d / "trawl-cli_1.0.0-1_arm64.deb").unlink(),
            "unexpected incoming package/architecture": lambda d: build_deb(d, "trawld", "amd64", "1.0.0-1"),
            "duplicate incoming package/architecture": lambda d: build_deb(d, "trawl-cli", "amd64", "1.0.1-1"),
            "dpkg-deb failed": lambda d: (d / "broken.deb").write_bytes(b"not a Debian package"),
        }
        for message, damage in cases.items():
            with self.subTest(message):
                directory = self.root / message.replace("/", "-")
                build_release_set(directory, "1.0.0-1")
                damage(directory)
                with self.assertRaisesRegex(RepoError, message):
                    apt_repo.inspect_incoming(directory)


def legacy_release(indexes):
    """Release as release.yml writes it today: two Date lines and a self entry in every section."""
    header = (b"Origin: Trawl\nLabel: Trawl\nSuite: stable\nCodename: stable\n"
              b"Architectures: amd64 arm64\nComponents: main\n"
              b"Date: Fri, 13 Nov 2026 16:34:57 +0000\n")
    files = {"Release": header, **indexes}
    text = header.decode() + "Date: Fri, 13 Nov 2026 16:34:57 +0000\n"
    for section, algorithm in [("MD5Sum", "md5"), ("SHA1", "sha1"), ("SHA256", "sha256"), ("SHA512", "sha512")]:
        text += f"{section}:\n" + "".join(
            f" {hashlib.new(algorithm, data).hexdigest()} {len(data):>16} {path}\n"
            for path, data in files.items()
        )
    return text.encode()


class SignatureTests(unittest.TestCase):
    RELEASE = b"Origin: Trawl\nSuite: stable\n"

    def test_production_fingerprint_is_the_default_pin(self):
        self.assertEqual(apt_repo.PRODUCTION_FINGERPRINT, "B0A59AF73CB2A1880E9974FA8D808761AF51151E")
        with self.assertRaisesRegex(RepoError, "public key file is not exactly the pinned"):
            apt_repo.verify_inline(KEY.sign(self.RELEASE)[1], KEY.public)

    def test_every_entry_point_defaults_to_the_production_pin(self):
        with mock.patch.object(apt_repo, "gpgv") as gpgv:
            apt_repo.verify_inline(KEY.sign(self.RELEASE)[1], b"key")
            apt_repo.verify_detached(b"release", b"signature", b"key")
        self.assertEqual([call.args[1] for call in gpgv.call_args_list],
                         [apt_repo.PRODUCTION_FINGERPRINT] * 2)
        with mock.patch.object(apt_repo, "primary_fingerprints",
                               return_value=[apt_repo.PRODUCTION_FINGERPRINT]):
            with apt_repo.signer(KEY.private):
                pass
        for function in (r2_publish.publish, r2_publish.bootstrap, r2_publish.seed):
            self.assertEqual(inspect.signature(function).parameters["pin"].default,
                             apt_repo.PRODUCTION_FINGERPRINT, function.__name__)
        with mock.patch.object(r2_publish, "seed") as seed, mock.patch.dict(os.environ, {
                "TRAWL_S3_ENDPOINT": "http://127.0.0.1:9", "TRAWL_S3_BUCKET": "bucket",
                "AWS_ACCESS_KEY_ID": "fixture", "AWS_SECRET_ACCESS_KEY": "fixture"}), \
                tempfile.NamedTemporaryFile() as key_file:
            self.assertEqual(r2_publish.main(["--public-key", key_file.name, "seed", "--git-dir", ".",
                                              "--commit", "0" * 40]), 0)
        self.assertEqual(seed.call_args.args[-1], apt_repo.PRODUCTION_FINGERPRINT)

    def test_signed_files_verify_and_inrelease_yields_only_the_signed_text(self):
        signature, inrelease = KEY.sign(self.RELEASE)
        apt_repo.verify_detached(self.RELEASE, signature, KEY.public, KEY.fingerprint)
        signed = self.RELEASE.rstrip(b"\n")
        self.assertEqual(apt_repo.verify_inline(inrelease, KEY.public, KEY.fingerprint).rstrip(b"\n"), signed)
        self.assertEqual(
            apt_repo.verify_inline(inrelease.rstrip(b"\n"), KEY.public, KEY.fingerprint).rstrip(b"\n"), signed)

    def test_inrelease_framing_apt_would_reject_is_refused(self):
        inrelease = KEY.sign(self.RELEASE)[1]
        begin, end = b"-----BEGIN PGP SIGNATURE-----\n", b"-----END PGP SIGNATURE-----\n"
        self.assertTrue(inrelease.startswith(b"-----BEGIN PGP SIGNED MESSAGE-----\nHash: "))
        self.assertTrue(inrelease.endswith(end))
        cases = {
            "leading text": (b"Suite: unsigned\n\n" + inrelease, "does not start with a signed message block"),
            "leading blank line": (b"\n" + inrelease, "does not start with a signed message block"),
            "trailing text": (inrelease + b"Suite: unsigned\n", "contains unsigned lines"),
            "trailing blank line": (inrelease + b"\n", "contains unsigned lines"),
            "two signed messages": (inrelease + inrelease, "contains unsigned lines"),
            "unsigned file": (self.RELEASE, None),
            "no signature": (inrelease.partition(begin)[0], "does not contain all expected parts"),
            "open signature": (inrelease.replace(end, b""), "signature is not closed"),
            "dash line in the message": (inrelease.replace(b"Suite: stable\n", b"Suite: stable\n-----x\n"),
                                         "dash in the message"),
            "dash line in the armor": (inrelease.replace(b"Hash: ", b"-Hash: "), "dash in the armor"),
            "dash line in the signature": (inrelease.replace(end, b"-x\n" + end), "dash in the signature"),
        }
        for name, (data, problem) in cases.items():
            with self.subTest(name), self.assertRaisesRegex(
                    RepoError, f"apt would reject this InRelease: .*{problem or ''}"):
                apt_repo.verify_inline(data, KEY.public, KEY.fingerprint)
        with self.subTest("gpgv alone accepts the first three"):
            for name in ("leading text", "trailing text"):
                plaintext = apt_repo.gpgv(KEY.public, KEY.fingerprint, "inline", [cases[name][0]])
                self.assertTrue(apt_repo.same_signed_text(plaintext, self.RELEASE), name)

    def test_inrelease_framing_apt_accepts_is_accepted(self):
        inrelease = KEY.sign(self.RELEASE)[1]
        for name, data in {
            "as signed": inrelease,
            "no final newline": inrelease.rstrip(b"\n"),
            "CRLF and trailing blanks": inrelease.replace(b"\n", b" \t\r\n"),
            "two signature blocks": inrelease + inrelease[inrelease.index(b"-----BEGIN PGP SIGNATURE-----"):],
            "dash-escaped line": b"-----BEGIN PGP SIGNED MESSAGE-----\n\n- -x\n-----BEGIN PGP SIGNATURE-----\n"
                                 b"\nAAAA\n-----END PGP SIGNATURE-----\n",
        }.items():
            with self.subTest(name):
                apt_repo.check_clearsign_framing(data)

    def test_tampered_or_foreign_signatures_are_refused(self):
        signature, inrelease = KEY.sign(self.RELEASE)
        foreign_signature, foreign_inrelease = OTHER.sign(self.RELEASE)
        message = "does not verify against the pinned signing key"
        with self.assertRaisesRegex(RepoError, message):
            apt_repo.verify_inline(inrelease.replace(b"stable", b"stabel"), KEY.public, KEY.fingerprint)
        with self.assertRaisesRegex(RepoError, message):
            apt_repo.verify_inline(foreign_inrelease, KEY.public, KEY.fingerprint)
        with self.assertRaisesRegex(RepoError, message):
            apt_repo.verify_detached(self.RELEASE + b"x", signature, KEY.public, KEY.fingerprint)
        with self.assertRaisesRegex(RepoError, message):
            apt_repo.verify_detached(self.RELEASE, foreign_signature, KEY.public, KEY.fingerprint)

    def test_public_key_file_must_hold_only_the_pinned_key(self):
        for public in (OTHER.public, KEY.public + OTHER.public):
            with self.assertRaisesRegex(RepoError, "public key file is not exactly the pinned"):
                apt_repo.verify_inline(KEY.sign(self.RELEASE)[1], public, KEY.fingerprint)

    def test_signer_refuses_a_key_other_than_the_pin(self):
        with self.assertRaisesRegex(RepoError, "signing key is not exactly the pinned"):
            with apt_repo.signer(OTHER.private, KEY.fingerprint):
                self.fail("a foreign key was accepted")
        with self.assertRaisesRegex(RepoError, "signing key is not exactly the pinned"):
            with apt_repo.signer(KEY.private + OTHER.private, KEY.fingerprint):
                self.fail("a keyring with a second key was accepted")


if __name__ == "__main__":
    unittest.main()
