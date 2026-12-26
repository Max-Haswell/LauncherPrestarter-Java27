#!/usr/bin/env python3
"""Regression tests for release version preparation and validation."""
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("prepare_release", Path(__file__).with_name("prepare-release.py"))
prepare_release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prepare_release)


class PrepareReleaseTests(unittest.TestCase):
    def write_versions(self, root: Path, version: str):
        (root / "src-tauri").mkdir(parents=True, exist_ok=True)
        (root / "package.json").write_text(json.dumps({"version": version}), encoding="utf-8")
        (root / "src-tauri/tauri.conf.json").write_text(json.dumps({"version": version}), encoding="utf-8")
        (root / "src-tauri/Cargo.toml").write_text(f'[package]\nversion = "{version}"\n', encoding="utf-8")
        (root / "src-tauri/Cargo.lock").write_text(
            f'[[package]]\nname = "Prestarter"\nversion = "{version}"\n', encoding="utf-8"
        )

    def test_manual_tag_requires_every_embedded_version_to_match(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.write_versions(root, "21.0.0")
            with patch.object(prepare_release, "ROOT", root):
                prepare_release.check_release_tag("v21")
                with self.assertRaises(RuntimeError):
                    prepare_release.check_release_tag("v22")
                with self.assertRaises(RuntimeError):
                    prepare_release.check_release_tag("21")

        for relative in (
            "package.json",
            "src-tauri/tauri.conf.json",
            "src-tauri/Cargo.toml",
            "src-tauri/Cargo.lock",
        ):
            with self.subTest(version_file=relative), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                self.write_versions(root, "21.0.0")
                path = root / relative
                if path.suffix == ".json":
                    data = json.loads(path.read_text(encoding="utf-8"))
                    data["version"] = "20.0.0"
                    path.write_text(json.dumps(data), encoding="utf-8")
                else:
                    path.write_text(
                        path.read_text(encoding="utf-8").replace('version = "21.0.0"', 'version = "20.0.0"', 1),
                        encoding="utf-8",
                    )
                with patch.object(prepare_release, "ROOT", root):
                    with self.assertRaises(RuntimeError):
                        prepare_release.check_release_tag("v21")


if __name__ == "__main__":
    unittest.main()
