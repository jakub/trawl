import subprocess
import tempfile
import unittest
from pathlib import Path

KEY = Path(__file__).resolve().parent.parent / "public" / "gpg.key"
PINNED_FINGERPRINT = "B0A59AF73CB2A1880E9974FA8D808761AF51151E"


class GpgKeyTest(unittest.TestCase):
    def test_committed_key_is_the_pinned_signing_key(self):
        with tempfile.TemporaryDirectory() as home:
            listing = subprocess.run(
                ["gpg", "--homedir", home, "--batch", "--with-colons", "--show-keys", str(KEY)],
                check=True,
                capture_output=True,
                text=True,
            ).stdout
        records = [line.split(":") for line in listing.splitlines()]
        primaries = [index for index, fields in enumerate(records) if fields[0] == "pub"]
        self.assertEqual(len(primaries), 1, "gpg.key must hold exactly one primary key")
        self.assertEqual(records[primaries[0] + 1][0], "fpr")
        self.assertEqual(records[primaries[0] + 1][9], PINNED_FINGERPRINT)
        self.assertNotIn("sec", [fields[0] for fields in records])


if __name__ == "__main__":
    unittest.main()
