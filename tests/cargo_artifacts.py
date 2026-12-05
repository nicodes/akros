"""Build test executables explicitly and run those same executables in the test task."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


TARGET = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve()
INDEX = TARGET / "akros-test-artifacts.json"


def build():
    INDEX.unlink(missing_ok=True)
    binary = TARGET / "release" / ("akros.exe" if os.name == "nt" else "akros")
    subprocess.run([binary, "version"], check=True)
    result = subprocess.run(
        ["cargo", "test", "--workspace", "--locked", "--release", "--no-run", "--message-format=json"],
        check=True,
        capture_output=True,
        text=True,
    )
    artifacts = []
    for line in result.stdout.splitlines():
        message = json.loads(line)
        if message.get("reason") == "compiler-artifact" and message["profile"]["test"]:
            artifacts.append(str(Path(message["executable"]).resolve().relative_to(TARGET)))
    if not artifacts:
        raise ValueError("Cargo produced no test executables")
    with tempfile.NamedTemporaryFile(dir=TARGET, mode="w", delete=False) as staged:
        json.dump(sorted(artifacts), staged)
    Path(staged.name).replace(INDEX)


def test():
    if not INDEX.is_file():
        raise ValueError("Missing compiled tests. Run mise run build first.")
    artifacts = json.loads(INDEX.read_text())
    if not artifacts:
        raise ValueError("No compiled tests recorded. Run mise run build first.")
    for artifact in artifacts:
        executable = (TARGET / artifact).resolve()
        if not executable.is_relative_to(TARGET) or not executable.is_file():
            raise ValueError(f"Missing test executable {artifact}. Run mise run build first.")
        subprocess.run([executable], check=True)


if __name__ == "__main__":
    try:
        {"build": build, "test": test}[sys.argv[1]]()
    except subprocess.CalledProcessError as error:
        if error.stderr:
            print(error.stderr, file=sys.stderr, end="")
        if error.stdout:
            print(error.stdout, file=sys.stderr, end="")
        raise SystemExit(error.returncode)
    except (OSError, ValueError) as error:
        raise SystemExit(str(error))
