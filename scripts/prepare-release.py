#!/usr/bin/env python3
"""Prepare the next integer release version in the repository files.

The version in package.json can be ahead of the last published tag while a release is
being prepared. In that case keep that version instead of moving it backwards.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
JSON_FILES = (ROOT / "package.json", ROOT / "src-tauri/tauri.conf.json")
CARGO_FILES = (ROOT / "src-tauri/Cargo.toml", ROOT / "src-tauri/Cargo.lock")


def latest_release_major() -> int:
    output = subprocess.check_output(["git", "tag", "--list", "v*"], cwd=ROOT, text=True)
    majors = [
        int(match.group(1))
        for tag in output.splitlines()
        if (match := re.fullmatch(r"v(\d+)", tag))
    ]
    return max(majors, default=0)


def current_major() -> int:
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    return int(str(package["version"]).split(".", 1)[0])


def release_major(tag: str) -> int:
    match = re.fullmatch(r"v(\d+)", tag)
    if not match:
        raise RuntimeError(f"Release tag must have the form vN, got {tag!r}")
    return int(match.group(1))


def json_version(path: Path) -> str:
    return str(json.loads(path.read_text(encoding="utf-8"))["version"])


def cargo_manifest_version(path: Path) -> str:
    in_package = False
    for line in path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if in_package:
            match = re.match(r'^version\s*=\s*"([^"]+)"', line)
            if match:
                return match.group(1)
    raise RuntimeError(f"No package version in {path}")


def cargo_lock_version(path: Path) -> str:
    in_package = False
    is_prestarter = False
    for line in path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[[package]]"
            is_prestarter = False
            continue
        if in_package and stripped == 'name = "Prestarter"':
            is_prestarter = True
            continue
        if in_package and is_prestarter:
            match = re.match(r'^version\s*=\s*"([^"]+)"', line)
            if match:
                return match.group(1)
    raise RuntimeError(f"No Prestarter package version in {path}")


def check_release_tag(tag: str) -> None:
    """Refuse to build a release whose embedded versions do not match its tag."""
    expected = f"{release_major(tag)}.0.0"
    versions = {
        "package.json": json_version(ROOT / "package.json"),
        "src-tauri/tauri.conf.json": json_version(ROOT / "src-tauri/tauri.conf.json"),
        "src-tauri/Cargo.toml": cargo_manifest_version(ROOT / "src-tauri/Cargo.toml"),
        "src-tauri/Cargo.lock": cargo_lock_version(ROOT / "src-tauri/Cargo.lock"),
    }
    wrong = [f"{path}={version}" for path, version in versions.items() if version != expected]
    if wrong:
        raise RuntimeError(
            f"Release {tag} requires version {expected}, but {', '.join(wrong)}. "
            "Run python3 scripts/prepare-release.py and commit the version update first."
        )


def replace_json_version(path: Path, version: str) -> None:
    text = path.read_text(encoding="utf-8")
    updated, count = re.subn(
        r'("version"\s*:\s*")[^"]*(")',
        lambda match: match.group(1) + version + match.group(2),
        text,
        count=1,
    )
    if count != 1:
        raise RuntimeError(f"No version field in {path}")
    json.loads(updated)
    path.write_text(updated, encoding="utf-8")


def replace_cargo_manifest(path: Path, version: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    in_package = False
    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if in_package and re.match(r"^version\s*=", line):
            ending = "\n" if line.endswith("\n") else ""
            lines[index] = f'version = "{version}"{ending}'
            break
    else:
        raise RuntimeError(f"No package version in {path}")
    path.write_text("".join(lines), encoding="utf-8")


def replace_cargo_lock(path: Path, version: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    in_package = False
    is_prestarter = False
    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[[package]]"
            is_prestarter = False
            continue
        if in_package and stripped == 'name = "Prestarter"':
            is_prestarter = True
            continue
        if is_prestarter and re.match(r"^version\s*=", line):
            ending = "\n" if line.endswith("\n") else ""
            lines[index] = f'version = "{version}"{ending}'
            break
    else:
        raise RuntimeError(f"No Prestarter package version in {path}")
    path.write_text("".join(lines), encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="print the next tag and version without editing files")
    parser.add_argument("--check-tag", metavar="TAG", help="verify that all embedded versions match this release tag")
    args = parser.parse_args()

    if args.check_tag:
        if args.dry_run:
            parser.error("--dry-run and --check-tag cannot be used together")
        check_release_tag(args.check_tag)
        print(args.check_tag)
        return

    # package.json may already contain the version of the release being prepared.
    next_major = max(current_major(), latest_release_major() + 1)
    tag = f"v{next_major}"
    version = f"{next_major}.0.0"
    if args.dry_run:
        print(f"{tag} {version}")
        return

    for path in JSON_FILES:
        replace_json_version(path, version)
    replace_cargo_manifest(CARGO_FILES[0], version)
    replace_cargo_lock(CARGO_FILES[1], version)
    print(tag)


if __name__ == "__main__":
    main()
