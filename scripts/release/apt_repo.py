"""Build, sign and verify one APT index generation from local files only."""

from collections import namedtuple
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from email.utils import format_datetime
import gzip
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


PACKAGES = ("trawl-cli", "trawl-runtime", "trawl-server")
ARCHITECTURES = ("amd64", "arm64")
EXPECTED = {(package, arch) for package in PACKAGES for arch in ARCHITECTURES}
PRODUCTION_FINGERPRINT = "B0A59AF73CB2A1880E9974FA8D808761AF51151E"
INDEX_PATHS = tuple(
    f"main/binary-{arch}/{name}" for arch in ARCHITECTURES for name in ("Packages", "Packages.gz")
)
DEB_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9+._~-]*\.deb")
DAYS = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
MONTHS = ("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")
RELEASE_DATE = re.compile(
    rf"({'|'.join(DAYS)}), (\d{{2}}) ({'|'.join(MONTHS)}) (\d{{4}}) (\d{{2}}):(\d{{2}}):(\d{{2}}) (?:\+0000|UTC)")

Deb = namedtuple("Deb", "path package arch version")
Release = namedtuple("Release", "by_hash sha256 date")


class RepoError(ValueError):
    pass


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def fields(paragraph):
    return dict(line.split(": ", 1) for line in paragraph.splitlines()
                if line and not line[0].isspace() and ": " in line)


def paragraphs(packages):
    return [paragraph for paragraph in packages.decode().split("\n\n") if paragraph.strip()]


def run(arguments, **options):
    result = subprocess.run(arguments, capture_output=True, **options)
    if result.returncode != 0:
        detail = result.stderr.decode(errors="replace").strip().splitlines()[-1:]
        raise RepoError(f"{Path(arguments[0]).name} failed: {' '.join(detail)}")
    return result.stdout


def version_is_greater(candidate, published):
    result = subprocess.run(["dpkg", "--compare-versions", candidate, "gt", published],
                            capture_output=True)
    if result.returncode not in (0, 1):
        raise RepoError(f"cannot compare versions {candidate!r} and {published!r}")
    return result.returncode == 0


def inspect_incoming(directory):
    debs = []
    seen = set()
    names = set()
    for path in sorted(Path(directory).resolve().rglob("*.deb")):
        if not DEB_NAME.fullmatch(path.name):
            raise RepoError(f"unsupported incoming package filename: {path.name}")
        control = fields(run(["dpkg-deb", "--field", str(path)]).decode())
        key = (control.get("Package"), control.get("Architecture"))
        if key not in EXPECTED:
            raise RepoError(f"unexpected incoming package/architecture: {key}")
        if key in seen:
            raise RepoError(f"duplicate incoming package/architecture: {key}")
        if path.name in names:
            raise RepoError(f"incoming packages share filename: {path.name}")
        seen.add(key)
        names.add(path.name)
        debs.append(Deb(path, key[0], key[1], control.get("Version", "")))
    if seen != EXPECTED:
        raise RepoError(f"missing incoming supported packages: {sorted(EXPECTED - seen)}")
    return debs


def scan(debs):
    with tempfile.TemporaryDirectory(prefix="trawl-apt-scan-") as staging:
        pool = Path(staging) / "pool"
        pool.mkdir()
        for deb in debs:
            shutil.copyfile(deb.path, pool / deb.path.name)
        output = run(["dpkg-scanpackages", "--multiversion", "pool", "/dev/null"], cwd=staging)
    stanzas = {}
    for paragraph in paragraphs(output):
        control = fields(paragraph)
        stanzas[(control.get("Package"), control.get("Architecture"))] = (control["Version"], paragraph)
    if stanzas.keys() != EXPECTED or len(stanzas) != len(debs):
        raise RepoError("dpkg-scanpackages did not index the six incoming packages")
    return stanzas


def merge_packages(published, incoming):
    """Merge one architecture's stanzas; `incoming` maps a package to (version, stanza)."""
    kept = paragraphs(published)
    changed = False
    for package, (version, stanza) in incoming.items():
        current = [p for p in kept if fields(p).get("Package") == package]
        if not all(version_is_greater(version, fields(p).get("Version", "")) for p in current):
            continue
        kept = [p for p in kept if p not in current] + [stanza]
        changed = True
    if not changed:
        return published
    kept.sort(key=lambda paragraph: fields(paragraph).get("Package", ""))
    return "".join(paragraph + "\n\n" for paragraph in kept).encode()


def compress(packages):
    return gzip.compress(packages, compresslevel=9, mtime=0)


def parse_date(value):
    match = RELEASE_DATE.fullmatch(value)
    try:
        day, month, year, hour, minute, second = match.groups()[1:]
        date = datetime(int(year), MONTHS.index(month) + 1, int(day), int(hour), int(minute),
                        int(second), tzinfo=timezone.utc)
    except (AttributeError, ValueError):
        raise RepoError(f"malformed Date in Release: {value!r}") from None
    if DAYS[date.weekday()] != match.group(1):
        raise RepoError(f"malformed Date in Release: {value!r}")
    return date


def generation_date(previous, now=None):
    """The Date for a generation replacing one dated `previous`: always strictly later.

    apt treats an InRelease older than the one it holds as a rollback and rejects it, so a
    runner whose clock is behind must not sign an earlier Date.
    """
    now = (now or datetime.now(timezone.utc)).astimezone(timezone.utc).replace(microsecond=0)
    return max(now, previous + timedelta(seconds=1))


def build_release(indexes, date):
    """Render Release for `indexes`, a map of the four INDEX_PATHS to their bytes."""
    if set(indexes) != set(INDEX_PATHS):
        raise RepoError("Release must describe exactly the four index files")
    date = format_datetime(date.astimezone(timezone.utc))
    lines = [
        "Origin: Trawl",
        "Label: Trawl",
        "Suite: stable",
        "Codename: stable",
        f"Architectures: {' '.join(ARCHITECTURES)}",
        "Components: main",
        f"Date: {date}",
        "Acquire-By-Hash: yes",
        "SHA256:",
    ]
    lines += [f" {sha256(indexes[path])} {len(indexes[path]):>16} {path}" for path in INDEX_PATHS]
    return ("\n".join(lines) + "\n").encode()


def parse_release(data):
    """Read the SHA256 section, Acquire-By-Hash and the latest Date.

    A legacy Release adds other digest sections, a self entry and a second Date line.
    """
    by_hash = False
    dates = []
    entries = {}
    section = None
    for line in data.decode().splitlines():
        if line[:1].isspace():
            if section != "SHA256":
                continue
            parts = line.split()
            if len(parts) != 3 or not re.fullmatch(r"[0-9a-f]{64}", parts[0]) or not parts[1].isdigit():
                raise RepoError("malformed SHA256 entry in Release")
            entry = (parts[0], int(parts[1]))
            if entries.setdefault(parts[2], entry) != entry:
                raise RepoError(f"Release names two digests for {parts[2]}")
            continue
        name, _, value = line.partition(":")
        section = name
        if name == "Acquire-By-Hash":
            by_hash = value.strip() == "yes"
        elif name == "Date":
            dates.append(parse_date(value.strip()))
    missing = [path for path in INDEX_PATHS if path not in entries]
    if missing:
        raise RepoError(f"Release has no SHA256 entry for {missing}")
    if not dates:
        raise RepoError("Release has no Date")
    return Release(by_hash, entries, max(dates))


def check_index(release, path, data):
    digest, size = release.sha256[path]
    if len(data) != size or sha256(data) != digest:
        raise RepoError(f"{path} does not match the digest the signed Release names")
    return data


def same_signed_text(plaintext, release):
    # A cleartext signature does not cover the last line ending, and the live
    # InRelease shows gpgv returning the text without it.
    return plaintext.rstrip(b"\n") == release.rstrip(b"\n")


def primary_fingerprints(colons):
    records = [line.split(":") for line in colons.decode().splitlines()]
    return [following[9] for record, following in zip(records, records[1:])
            if record[0] in ("pub", "sec") and following[0] == "fpr"]


def check_public_key(public_key, pin):
    with tempfile.TemporaryDirectory(prefix="trawl-gpg-") as home:
        listing = run(["gpg", "--homedir", home, "--batch", "--with-colons", "--show-keys"],
                      input=public_key)
    if primary_fingerprints(listing) != [pin]:
        raise RepoError("the public key file is not exactly the pinned signing key")


def gpgv(public_key, pin, arguments, files):
    check_public_key(public_key, pin)
    with tempfile.TemporaryDirectory(prefix="trawl-gpgv-") as work:
        work = Path(work)
        keyring = work / "pinned.gpg"
        keyring.write_bytes(run(["gpg", "--homedir", str(work), "--batch", "--dearmor"],
                                input=public_key))
        paths = []
        for index, content in enumerate(files):
            paths.append(str(work / f"input-{index}"))
            Path(paths[-1]).write_bytes(content)
        output = work / "plaintext"
        result = subprocess.run(
            ["gpgv", "--homedir", str(work), "--keyring", str(keyring), "--status-fd", "1",
             *(["--output", str(output)] if arguments == "inline" else []), *paths],
            capture_output=True,
        )
        valid = [line.split() for line in result.stdout.decode(errors="replace").splitlines()
                 if line.startswith("[GNUPG:] VALIDSIG ")]
        if result.returncode != 0 or len(valid) != 1 or valid[0][-1] != pin:
            raise RepoError("signature does not verify against the pinned signing key")
        return output.read_bytes() if arguments == "inline" else None


def check_clearsign_framing(inrelease):
    """Refuse a clearsigned file that apt's own splitter would refuse.

    gpgv extracts the signed text from a file with unsigned text around it, but apt rejects
    that file, so a verified InRelease is not yet one a client can use. This follows
    SplitClearSignedFile in apt 3.0.3 (apt-pkg/contrib/gpgv.cc) rule for rule.
    """
    lines = inrelease.split(b"\n")
    if lines[-1] == b"":
        lines.pop()
    lines = iter([line.rstrip(b"\r\n").rstrip(b" \t") for line in lines])
    problem = None
    if next(lines, None) != b"-----BEGIN PGP SIGNED MESSAGE-----":
        problem = "it does not start with a signed message block"
    for part, end in (("armor", b""), ("message", b"-----BEGIN PGP SIGNATURE-----")):
        while problem is None:
            line = next(lines, None)
            if line is None:
                problem = "it does not contain all expected parts"
            elif line == end:
                break
            elif line.startswith(b"-") and not (part == "message" and line.startswith(b"- ")):
                problem = f"unexpected line starting with a dash in the {part}"
    open_signature = True
    for line in lines:
        if problem is not None:
            break
        if open_signature:
            if line == b"-----END PGP SIGNATURE-----":
                open_signature = False
            elif line.startswith(b"-"):
                problem = "unexpected line starting with a dash in the signature"
        elif line == b"-----BEGIN PGP SIGNATURE-----":
            open_signature = True
        else:
            problem = "it contains unsigned lines"
    if problem is None and open_signature:
        problem = "its signature is not closed"
    if problem is not None:
        raise RepoError(f"apt would reject this InRelease: {problem}")


def verify_inline(inrelease, public_key, pin=PRODUCTION_FINGERPRINT):
    """Return the signed plaintext of an InRelease that apt can also read."""
    check_clearsign_framing(inrelease)
    return gpgv(public_key, pin, "inline", [inrelease])


def verify_detached(release, signature, public_key, pin=PRODUCTION_FINGERPRINT):
    gpgv(public_key, pin, "detached", [signature, release])


@contextmanager
def signer(private_key, pin=PRODUCTION_FINGERPRINT):
    """Yield sign(release) -> (Release.gpg, InRelease), refusing any key but the pinned one."""
    home = tempfile.mkdtemp(prefix="trawl-gpg-")
    gpg = ["gpg", "--homedir", home, "--batch", "--pinentry-mode", "loopback"]
    try:
        run([*gpg, "--import"], input=private_key)
        if primary_fingerprints(run([*gpg, "--with-colons", "--list-secret-keys"])) != [pin]:
            raise RepoError("the signing key is not exactly the pinned signing key")

        def sign(release):
            common = [*gpg, "--local-user", pin, "--digest-algo", "SHA512", "--armor", "--output", "-"]
            return (run([*common, "--detach-sign"], input=release),
                    run([*common, "--clearsign"], input=release))

        yield sign
    finally:
        subprocess.run(["gpgconf", "--homedir", home, "--kill", "gpg-agent"], capture_output=True)
        shutil.rmtree(home, ignore_errors=True)
