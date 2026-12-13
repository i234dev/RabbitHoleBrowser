#!/usr/bin/env python3
"""Verify the native browser before CI uploads it and record its SHA-256."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


def verify(browser, version):
    with tempfile.TemporaryDirectory() as profile:
        env = dict(os.environ, RABBITHOLE_PROFILE=profile)

        def check(expected, *args):
            output = subprocess.check_output(
                [str(browser), *args], env=env, encoding="utf-8", timeout=30
            ).strip()
            if output != expected:
                raise SystemExit(f"{args[0]} returned {output!r}, expected {expected!r}")

        check(f"rabbithole {version}", "--version")
        # Compare the complete token, including the patch number. The rest
        # of the badge may include a revision and a description.
        check(f"'v{version}'", "js", "about:home",
              "document.getElementById('build-version').textContent.split(' ')[0]",
              "--wait", "0")


def main():
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1"
    ]))
    version, = (p["version"] for p in metadata["packages"] if p["name"] == "rabbithole")
    name = "rabbithole.exe" if os.name == "nt" else "rabbithole"
    browser = Path(metadata["target_directory"]) / "release" / name
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if os.environ.get("GITHUB_SHA", revision) != revision:
        raise SystemExit("CI revision differs from the checked-out source")
    verify(browser, version)
    record = {
        "revision": revision,
        "version": version,
        "executable": name,
        "sha256": hashlib.sha256(browser.read_bytes()).hexdigest(),
    }
    print(json.dumps(record, indent=2))


if __name__ == "__main__":
    main()
