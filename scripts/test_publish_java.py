#!/usr/bin/env python3
"""Regression tests for Java publishing helpers."""
import importlib.util
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("publish_java", Path(__file__).with_name("publish-java.py"))
publish_java = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publish_java)


class PublishJavaTests(unittest.TestCase):
    def test_macos_release_os_names_are_recognized(self):
        for os_name in ("Darwin", "Mac OS X", "macOS"):
            with self.subTest(os_name=os_name):
                self.assertEqual(
                    publish_java.folder_platform({"OS_NAME": os_name, "OS_ARCH": "aarch64"}),
                    "macos-aarch64",
                )

    def test_archives_reject_links_outside_the_java_folder(self):
        for extension in ("zip", "tar.gz"):
            with self.subTest(extension=extension), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                source = root / "jre"
                (source / "bin").mkdir(parents=True)
                (source / "bin" / "java").write_bytes(b"java")
                outside = root / "outside.txt"
                outside.write_text("must not be published", encoding="utf-8")
                try:
                    (source / "link").symlink_to(outside)
                except OSError as error:
                    self.skipTest(f"symbolic links are unavailable: {error}")
                archive = root / f"archive.{extension}"

                with self.assertRaises(ValueError):
                    publish_java.make_archive(str(source), str(archive), extension)
                self.assertFalse(archive.exists())

    def test_tar_keeps_a_relative_link_inside_the_java_folder(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            try:
                (source / "link").symlink_to("bin/java")
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")
            archive = root / "archive.tar.gz"

            publish_java.make_archive(str(source), str(archive), "tar.gz")

            with tarfile.open(archive, "r:gz") as packed:
                link = packed.getmember("jre/link")
                self.assertTrue(link.issym())
                self.assertEqual(link.linkname, "bin/java")

    def test_folder_archive_filename_does_not_contain_plus(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            (source / "release").write_text(
                'JAVA_VERSION="27.0.1.1+5"\n'
                'OS_NAME="Linux"\n'
                'OS_ARCH="x86_64"\n'
                'MODULES="java.base javafx.controls"\n',
                encoding="utf-8",
            )
            output = root / "published"

            publish_java.publish_folder(str(source), str(output), "linux-amd64")

            manifest = json.loads((output / "linux-amd64.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["version"], "27.0.1.1+5")
            self.assertIn("27.0.1.1_5", manifest["filename"])
            self.assertNotIn("+", manifest["filename"])
            self.assertTrue((output / manifest["filename"]).is_file())


if __name__ == "__main__":
    unittest.main()
