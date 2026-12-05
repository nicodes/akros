"""Prepare Akros release candidate archives and verify their complete checksum set."""

import argparse
from datetime import datetime, timezone
import gzip
import hashlib
from io import BytesIO
from pathlib import Path
import re
import subprocess
import tarfile
import zipfile


TARGETS = (
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)
TAG = re.compile(r"v[0-9]{4}\.[0-9]{1,2}\.[0-9]{1,2}(?:\.[1-9][0-9]*)?-rc\.[1-9][0-9]*")


def candidate_tag(date, tags):
    prefix = f"v{date.year}.{date.month}.{date.day}"
    stable = re.compile(re.escape(prefix) + r"(?:\.([1-9][0-9]*))?")
    revisions = [int(match[1] or 0) for tag in tags if (match := stable.fullmatch(tag))]
    if revisions:
        prefix += f".{max(revisions) + 1}"
    release = re.compile(re.escape(prefix) + r"-rc\.([1-9][0-9]*)")
    candidates = [int(match[1]) for tag in tags if (match := release.fullmatch(tag))]
    return f"{prefix}-rc.{max(candidates, default=0) + 1}"


def archive_name(tag, target):
    if not TAG.fullmatch(tag):
        raise ValueError(f"Invalid candidate tag {tag!r}")
    extension = ".zip" if "-windows-" in target else ".tar.gz"
    return f"akros-{tag}-{target}{extension}"


def package(tag, target, binary, output):
    name = archive_name(tag, target)
    executable = "akros.exe" if "-windows-" in target else "akros"
    entries = [(executable, binary.read_bytes(), 0o755), ("LICENSE", Path("LICENSE").read_bytes(), 0o644)]
    if not entries[0][1]:
        raise ValueError("The Akros executable is empty")
    output.mkdir(parents=True, exist_ok=True)
    path = output / name
    if name.endswith(".zip"):
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for entry, content, mode in entries:
                item = zipfile.ZipInfo(entry)
                item.create_system = 3
                item.external_attr = (0o100000 | mode) << 16
                archive.writestr(item, content, compress_type=zipfile.ZIP_DEFLATED)
    else:
        with (
            path.open("wb") as handle,
            gzip.GzipFile(filename="", fileobj=handle, mode="wb", mtime=0) as compressed,
            tarfile.open(fileobj=compressed, mode="w") as archive,
        ):
            for entry, content, mode in entries:
                item = tarfile.TarInfo(entry)
                item.mode = mode
                item.size = len(content)
                archive.addfile(item, BytesIO(content))
    return path


def checksums(tag, directory):
    expected = {archive_name(tag, target) for target in TARGETS}
    actual = {entry.name for entry in directory.iterdir() if entry.name != "SHA256SUMS"}
    if actual != expected:
        raise ValueError(f"Release assets differ from the expected set. Missing {sorted(expected - actual)}. Unexpected {sorted(actual - expected)}.")
    lines = []
    for name in sorted(expected):
        with (directory / name).open("rb") as asset:
            digest = hashlib.file_digest(asset, "sha256").hexdigest()
        lines.append(f"{digest}  {name}\n")
    return "".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("tag")
    build = commands.add_parser("package")
    build.add_argument("--tag", required=True)
    build.add_argument("--target", required=True, choices=TARGETS)
    build.add_argument("--binary", required=True, type=Path)
    build.add_argument("--output", required=True, type=Path)
    for name in ("checksums", "verify"):
        command = commands.add_parser(name)
        command.add_argument("--tag", required=True)
        command.add_argument("--directory", required=True, type=Path)
    options = parser.parse_args()
    if options.command == "tag":
        tags = subprocess.check_output(["git", "tag", "--list"], text=True).splitlines()
        print(candidate_tag(datetime.now(timezone.utc).date(), tags))
    elif options.command == "package":
        print(package(options.tag, options.target, options.binary, options.output))
    else:
        manifest = options.directory / "SHA256SUMS"
        expected = checksums(options.tag, options.directory)
        if options.command == "checksums":
            manifest.write_bytes(expected.encode("ascii"))
        elif manifest.read_bytes() != expected.encode("ascii"):
            raise ValueError("The release checksums do not match the archives")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as error:
        raise SystemExit(str(error))
