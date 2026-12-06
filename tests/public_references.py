"""Check GitHub references in source and new commit messages against public names."""

import os
from pathlib import Path
import re
import subprocess
import sys


REPOSITORY = rb"([a-z0-9][a-z0-9-]*/[a-z0-9_.-]+)"
REFERENCES = (
    re.compile(rb"(?:api\.github\.com/repos/|github\.com[/:]|\b(?:github|aqua):)" + REPOSITORY, re.I),
    re.compile(rb"^\s*(?:-\s*)?uses:\s*['\"]?" + REPOSITORY + rb"(?:/[^@\s]+)?@", re.I | re.M),
    re.compile(rb"\b((?:nicodes|aviorstudio|anser-web|astrylogical|kiwidating)/[a-z0-9_.-]+)", re.I),
)
PUBLIC = {
    b"actions/attest",
    b"actions/cache",
    b"actions/checkout",
    b"actions/download-artifact",
    b"actions/setup-python",
    b"actions/upload-artifact",
    b"aviorstudio/gdam-actions",
    b"embarkstudios/cargo-deny",
    b"gitleaks/gitleaks",
    b"godotengine/godot",
    b"godotengine/godot-builds",
    b"jdx/mise-action",
    b"koalaman/shellcheck",
    b"nicodes/akros",
    b"nicodes/cookbook",
    b"nicodes/komizo",
    b"nicodes/komizo-actions",
    b"nicodes/tools",
    b"rhysd/actionlint",
    b"rust-lang/crates.io-index",
    b"rustsec/rustsec",
}


def git(*arguments):
    return subprocess.check_output(("git", *arguments))


def check(source, content):
    if b"\x00" in content:
        return True
    found = {
        match.group(1).lower().removesuffix(b".git").rstrip(b".")
        for pattern in REFERENCES
        for match in pattern.finditer(content)
    }
    unknown = found - PUBLIC
    for reference in sorted(unknown):
        print(f"{source}: public repository reference needs review: {reference.decode()}", file=sys.stderr)
    return not unknown


def commits():
    base = os.environ.get("AKROS_PUBLIC_BASE", "")
    if base and re.fullmatch(r"[0-9a-f]{40}", base) is None:
        raise ValueError("AKROS_PUBLIC_BASE must be a Git commit SHA")
    revision = f"{base}..HEAD" if base and base != "0" * 40 else "HEAD"
    return git("rev-list", revision).decode().splitlines()


def main():
    passed = True
    for filename in set(git("ls-files", "-z", "--cached", "--others", "--exclude-standard").split(b"\x00")):
        if not filename:
            continue
        path = Path(os.fsdecode(filename))
        if not path.is_symlink() and path.is_file():
            passed = check(path, path.read_bytes()) and passed

    for revision in commits():
        message = git("show", "-s", "--format=%B", revision)
        passed = check(f"{revision} message", message) and passed
        diff = git("show", "--format=", "--no-ext-diff", "--no-renames", "--diff-merges=first-parent", "-U0", revision)
        added = b"\n".join(line[1:] for line in diff.splitlines() if line.startswith(b"+") and not line.startswith(b"+++"))
        passed = check(f"{revision} additions", added) and passed

    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
