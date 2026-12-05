import hashlib
from pathlib import Path
import tarfile
import tempfile
import unittest
import zipfile

from scripts.release_assets import TARGETS, archive_name, checksums, next_tag, package


TAG = "v0.0.1"


class ReleaseAssets(unittest.TestCase):
    def test_r_release_version_starts_at_0_0_1_and_bumps_in_numeric_order(self):
        invalid = ["v0.01.8", "v0.1.2-rc.1", "v1.0.0", "0.99.0"]
        self.assertEqual(next_tag(invalid, "patch"), TAG)
        self.assertEqual(next_tag(invalid, "minor"), TAG)
        self.assertEqual(next_tag([TAG], "patch"), "v0.0.2")
        existing = [TAG, "v0.9.9", "v0.10.2", *invalid]
        self.assertEqual(next_tag(existing, "patch"), "v0.10.3")
        self.assertEqual(next_tag(existing, "minor"), "v0.11.0")
        with self.assertRaisesRegex(ValueError, "v0.y.z"):
            archive_name("v1.0.0", TARGETS[0])

    def test_r_package_deterministic_archives_and_complete_checksum_set(self):
        with tempfile.TemporaryDirectory() as work:
            directory = Path(work)
            binary = directory / "example-binary"
            binary.write_bytes(b"authored fixture bytes")
            output = directory / "archives"
            for target in TARGETS:
                path = package(TAG, target, binary, output)
                before = path.read_bytes()
                self.assertEqual(package(TAG, target, binary, output).read_bytes(), before)
                if path.suffix == ".zip":
                    with zipfile.ZipFile(path) as archive:
                        self.assertEqual(archive.namelist(), ["akros.exe", "LICENSE"])
                        self.assertEqual(archive.read("akros.exe"), binary.read_bytes())
                else:
                    with tarfile.open(path) as archive:
                        self.assertEqual(archive.getnames(), ["akros", "LICENSE"])
                        self.assertEqual(archive.getmember("akros").mode, 0o755)
                        self.assertEqual(archive.extractfile("akros").read(), binary.read_bytes())
            manifest = checksums(TAG, output)
            self.assertEqual(len(manifest.splitlines()), len(TARGETS))
            asset = output / archive_name(TAG, TARGETS[0])
            self.assertIn(f"{hashlib.sha256(asset.read_bytes()).hexdigest()}  {asset.name}\n", manifest)
            asset.unlink()
            with self.assertRaisesRegex(ValueError, "Missing"):
                checksums(TAG, output)
