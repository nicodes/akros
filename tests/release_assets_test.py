from datetime import date
import hashlib
from pathlib import Path
import tarfile
import tempfile
import unittest
import zipfile

from scripts.release_assets import TARGETS, archive_name, candidate_tag, checksums, package


TAG = "v2026.12.5-rc.1"


class ReleaseAssets(unittest.TestCase):
    def test_r_release_version_candidates_ignore_other_dates_and_increment(self):
        day = date(2026, 12, 5)
        self.assertEqual(candidate_tag(day, ["v2026.12.4-rc.2"]), TAG)
        self.assertEqual(candidate_tag(day, [TAG, "v2026.12.5-rc.5"]), "v2026.12.5-rc.6")
        self.assertEqual(candidate_tag(day, ["v2026.12.5", "v2026.12.5.2", "v2026.12.5.3-rc.7"]), "v2026.12.5.3-rc.8")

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
