#!/usr/bin/env python3
"""Regression tests for Java publishing helpers."""
import hashlib
import importlib.util
import io
import json
import os
import tarfile
import tempfile
import zipfile
import unittest
import sys
from pathlib import Path
from unittest.mock import patch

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

    def test_windows_release_os_names_are_recognized(self):
        for os_name in ("Windows", "Windows 10", "Windows 11", "windows server 2022"):
            with self.subTest(os_name=os_name):
                self.assertEqual(
                    publish_java.folder_platform({"OS_NAME": os_name, "OS_ARCH": "amd64"}),
                    "windows-amd64",
                )
        self.assertEqual(
            publish_java.folder_platform({"OS_NAME": "Windows 11", "OS_ARCH": "arm64"}),
            "windows-aarch64",
        )

    def test_control_responses_and_metadata_have_hard_size_limits(self):
        self.assertEqual(
            publish_java.read_bounded(io.BytesIO(b"1234"), 4, "control"),
            b"1234",
        )
        with self.assertRaises(ValueError):
            publish_java.read_bounded(io.BytesIO(b"12345"), 4, "control")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            source.mkdir()
            (source / "release").write_bytes(b"x" * 33)
            with patch.object(publish_java, "MAX_METADATA_BYTES", 32):
                with self.assertRaises(ValueError):
                    publish_java.read_release_file(str(source))

    def test_github_release_response_has_a_hard_size_limit(self):
        with (
            patch.object(publish_java, "MAX_API_JSON_BYTES", 16),
            patch.object(publish_java, "open_url", return_value=io.BytesIO(b"x" * 17)),
        ):
            with self.assertRaises(ValueError):
                publish_java.find_release("27.0.1.1")

    def test_release_list_bound_allows_github_asset_payloads(self):
        releases = [{"tag_name": "27.0.1.1+5", "draft": False, "prerelease": False}]
        # More than the old 4 MiB limit, with leading whitespace so this remains valid JSON.
        payload = b" " * (4 * 1024 * 1024) + json.dumps(releases).encode()
        with patch.object(publish_java, "open_url", return_value=io.BytesIO(payload)) as request:
            self.assertEqual(publish_java.find_release(None)["tag_name"], "27.0.1.1+5")
        self.assertIn("per_page=100", request.call_args.args[0])

    def test_automatic_release_compares_base_before_build(self):
        releases = [
            {"tag_name": tag, "draft": False, "prerelease": False}
            for tag in ("27+36", "27.0.1+11", "27.0.1.1+5")
        ]
        with patch.object(publish_java, "open_url", return_value=io.BytesIO(json.dumps(releases).encode())):
            self.assertEqual(publish_java.find_release(None)["tag_name"], "27.0.1.1+5")

    def test_automatic_release_skips_invalid_and_qualified_tags(self):
        releases = [
            {"tag_name": "27.999..", "draft": False, "prerelease": False},
            {"tag_name": "27.0.1.1-beta+99", "draft": False, "prerelease": False},
            {"tag_name": "27.0.1.1+5", "draft": False, "prerelease": False},
        ]
        with patch.object(publish_java, "open_url", return_value=io.BytesIO(json.dumps(releases).encode())):
            self.assertEqual(publish_java.find_release(None)["tag_name"], "27.0.1.1+5")

    def test_folder_publish_rejects_a_symlinked_source_root(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            actual = root / "actual"
            (actual / "bin").mkdir(parents=True)
            (actual / "bin" / "java").write_bytes(b"java")
            (actual / "release").write_text(
                'JAVA_VERSION="27.0.1.1"\nOS_NAME="Linux"\nOS_ARCH="x86_64"\n',
                encoding="utf-8",
            )
            source = root / "linked"
            try:
                source.symlink_to(actual, target_is_directory=True)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")
            output = root / "published"

            with self.assertRaises(SystemExit):
                publish_java.publish_folder(str(source), str(output), "linux-amd64")
            self.assertFalse(output.exists())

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

    def test_archives_reject_hard_links_outside_the_java_folder(self):
        for extension in ("zip", "tar.gz"):
            with self.subTest(extension=extension), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                source = root / "jre"
                (source / "bin").mkdir(parents=True)
                (source / "bin" / "java").write_bytes(b"java")
                outside = root / "outside.txt"
                outside.write_text("must not be published", encoding="utf-8")
                try:
                    os.link(outside, source / "leak.txt")
                except OSError as error:
                    self.skipTest(f"hard links are unavailable: {error}")
                archive = root / f"archive.{extension}"

                with self.assertRaises(ValueError):
                    publish_java.make_archive(str(source), str(archive), extension)
                self.assertFalse(archive.exists())
                self.assertEqual(outside.read_text(encoding="utf-8"), "must not be published")

    def test_archive_output_hard_link_is_not_truncated(self):
        for extension in ("zip", "tar.gz"):
            with self.subTest(extension=extension), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                source = root / "jre"
                (source / "bin").mkdir(parents=True)
                (source / "bin" / "java").write_bytes(b"java")
                outside = root / "outside.txt"
                outside.write_bytes(b"keep")
                archive = root / f"archive.{extension}"
                try:
                    os.link(outside, archive)
                except OSError as error:
                    self.skipTest(f"hard links are unavailable: {error}")

                with self.assertRaises(ValueError):
                    publish_java.make_archive(str(source), str(archive), extension)
                self.assertEqual(outside.read_bytes(), b"keep")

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

    def test_archives_are_reproducible_when_only_mtimes_change(self):
        for extension in ("zip", "tar.gz"):
            with self.subTest(extension=extension), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                source = root / "jre"
                (source / "bin").mkdir(parents=True)
                (source / "bin" / "java").write_bytes(b"java")
                (source / "empty").mkdir()
                archive = root / f"archive.{extension}"

                publish_java.make_archive(str(source), str(archive), extension)
                first = archive.read_bytes()
                os.utime(source / "bin" / "java", (1, 1))
                os.utime(source / "bin", (1, 1))
                os.utime(source / "empty", (1, 1))
                publish_java.make_archive(str(source), str(archive), extension)

                self.assertEqual(archive.read_bytes(), first, "mtime-only changes must not change an archive")

    def test_archives_drop_special_permission_bits(self):
        if os.name == "nt":
            self.skipTest("Unix permission bits are not meaningful on Windows")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            executable = source / "bin" / "java"
            executable.write_bytes(b"java")
            executable.chmod(0o4755)
            for extension in ("zip", "tar.gz"):
                with self.subTest(extension=extension):
                    archive = root / f"archive.{extension}"
                    publish_java.make_archive(str(source), str(archive), extension)
                    if extension == "zip":
                        with zipfile.ZipFile(archive) as packed:
                            mode = (packed.getinfo("jre/bin/java").external_attr >> 16) & 0o7777
                    else:
                        with tarfile.open(archive, "r:gz") as packed:
                            mode = packed.getmember("jre/bin/java").mode & 0o7777
                    self.assertEqual(mode, 0o755)

    def test_archives_reject_special_files(self):
        if os.name == "nt" or not hasattr(os, "mkfifo"):
            self.skipTest("FIFOs are not available on this platform")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            os.mkfifo(source / "fifo")
            archive = root / "archive.tar.gz"

            with self.assertRaises(ValueError):
                publish_java.make_archive(str(source), str(archive), "tar.gz")
            self.assertFalse(archive.exists())

    def test_zip_keeps_empty_directories(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            (source / "empty" / "nested").mkdir(parents=True)
            archive = root / "archive.zip"

            publish_java.make_archive(str(source), str(archive), "zip")

            with zipfile.ZipFile(archive) as packed:
                self.assertIn("jre/empty/", packed.namelist())
                self.assertIn("jre/empty/nested/", packed.namelist())

            first = archive.read_bytes()
            os.utime(source / "empty", (1, 1))
            publish_java.make_archive(str(source), str(archive), "zip")
            self.assertEqual(archive.read_bytes(), first, "directory mtimes must not change the archive")

    def test_folder_publish_rejects_an_output_inside_the_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            (source / "release").write_text(
                'JAVA_VERSION="27.0.1.1"\nOS_NAME="Linux"\nOS_ARCH="x86_64"\n',
                encoding="utf-8",
            )

            with self.assertRaises(SystemExit):
                publish_java.publish_folder(str(source), str(source / "published"), "linux-amd64")
            self.assertFalse((source / "published").exists())

    def test_from_folder_allows_different_windows_drives(self):
        argv = ["publish-java.py", "D:/published", "--from-folder", "C:/jre"]
        with (
            patch.object(publish_java.os.path, "commonpath", side_effect=ValueError("different drives")),
            patch.object(publish_java, "publish_folder") as publish,
            patch.object(sys, "argv", argv),
        ):
            publish_java.main()
        publish.assert_called_once()

    def test_folder_archive_filename_contains_the_full_checksum(self):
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
            archive = output / manifest["filename"]
            self.assertTrue(archive.is_file())
            # The name must identify the complete archive, not just an eight-character prefix.
            self.assertEqual(
                manifest["filename"],
                f"jre-27.0.1.1_5-linux-amd64-{hashlib.sha256(archive.read_bytes()).hexdigest()}.tar.gz",
            )

    def test_version_grammar_matches_the_rust_manifest_validator(self):
        for valid in ("27", "27+36", "27.0.1.1+5", "27.0.1.1_5", "27.0.1.1-5"):
            with self.subTest(valid=valid):
                self.assertTrue(publish_java.valid_java_version(valid))
        for invalid in ("27.0.1.1+", "27.0.1.1-", "27..0", "27.", "27/../../escaped"):
            with self.subTest(invalid=invalid):
                self.assertFalse(publish_java.valid_java_version(invalid))

    def test_invalid_version_is_rejected_before_the_api_request(self):
        with patch.object(publish_java, "open_url") as request:
            with self.assertRaises(SystemExit):
                publish_java.find_release("27.0.1/../27.0.2")

        request.assert_not_called()

    def test_https_download_rejects_plaintext_and_downgrade_redirects(self):
        with patch.object(publish_java.urllib.request, "build_opener") as opener:
            with self.assertRaises(ValueError):
                publish_java.open_url("http://example.test/java.tar.gz")
            opener.assert_not_called()

        handler = publish_java.HTTPSRedirectHandler()
        with self.assertRaises(publish_java.urllib.error.URLError):
            handler.redirect_request(
                None, None, 302, "Found", {}, "http://example.test/java.tar.gz"
            )

    def test_java_version_cannot_escape_the_output_folder(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "source"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            (source / "release").write_text(
                'JAVA_VERSION="27/../../escaped"\n'
                'OS_NAME="Linux"\n'
                'OS_ARCH="x86_64"\n'
                'MODULES="javafx.controls"\n',
                encoding="utf-8",
            )
            output = root / "published"
            # This directory makes the old path resolution reach the parent of output.
            (output / "jre-27").mkdir(parents=True)

            with self.assertRaises(SystemExit):
                publish_java.publish_folder(str(source), str(output), "linux-amd64")
            with self.assertRaises(SystemExit):
                publish_java.release_asset({"tag_name": "27/../../escaped", "assets": []}, "linux-amd64")

            self.assertEqual(list(root.glob("escaped*")), [])
            self.assertFalse((output / "linux-amd64.json").exists())

    def test_atomic_write_does_not_follow_a_stale_part_symlink(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / "published"
            output.mkdir()
            outside = root / "outside.txt"
            outside.write_text("must not change", encoding="utf-8")
            part = output / "windows-amd64.json.part"
            try:
                part.symlink_to(outside)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")

            publish_java.write_atomically(str(output / "windows-amd64.json"), b'{"published":true}')

            manifest = output / "windows-amd64.json"
            self.assertFalse(manifest.is_symlink())
            self.assertEqual(manifest.read_bytes(), b'{"published":true}')
            self.assertEqual(outside.read_text(encoding="utf-8"), "must not change")

    def test_download_stops_when_asset_exceeds_its_declared_size(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "published"
            output.mkdir()
            body = b"archive body"
            tag = "27.0.1.1"
            platform = "linux-amd64"
            release = {
                "tag_name": tag,
                "assets": [{
                    "name": f"bellsoft-jre{tag}-{platform}-full.tar.gz",
                    "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                    "size": len(body) - 1,
                    "browser_download_url": "https://example.test/java",
                }],
            }

            with patch.object(publish_java, "open_url", return_value=io.BytesIO(body)):
                with self.assertRaises(SystemExit):
                    publish_java.publish(release, platform, str(output))

            self.assertEqual(list(output.iterdir()), [], "an oversized response must not be published")

    def test_downloaded_asset_does_not_follow_its_legacy_part_symlink(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / "published"
            output.mkdir()
            body = b"archive"
            tag = "27.0.1.1+5"
            platform = "linux-amd64"
            filename = f"jre-{tag.replace('+', '_')}-{platform}-{hashlib.sha256(body).hexdigest()}.tar.gz"
            outside = root / "outside.txt"
            outside.write_text("must not change", encoding="utf-8")
            part = output / f"{filename}.part"
            try:
                part.symlink_to(outside)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")
            asset_name = f"bellsoft-jre{tag}-{platform}-full.tar.gz"
            release = {
                "tag_name": tag,
                "assets": [{
                    "name": asset_name,
                    "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                    "size": len(body),
                    "browser_download_url": "https://example.test/java",
                }],
            }

            with patch.object(publish_java, "open_url", return_value=io.BytesIO(body)):
                publish_java.publish(release, platform, str(output))

            archive = output / filename
            self.assertFalse(archive.is_symlink())
            self.assertEqual(archive.read_bytes(), body)
            self.assertEqual(outside.read_text(encoding="utf-8"), "must not change")
            self.assertFalse(part.is_symlink())
            self.assertFalse(part.exists())

    def test_failed_manifest_update_preserves_the_previous_archive(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            tag = "27.0.1.1"
            platform = "linux-amd64"
            old_body = b"old archive"
            new_body = b"new archive"
            old_name = f"jre-{tag}-{platform}.tar.gz"
            old_archive = output / old_name
            old_archive.write_bytes(old_body)
            old_manifest = {
                "version": tag,
                "filename": old_name,
                "size": len(old_body),
                "sha256": hashlib.sha256(old_body).hexdigest(),
            }
            manifest_path = output / f"{platform}.json"
            manifest_path.write_text(json.dumps(old_manifest), encoding="utf-8")
            new_sha = hashlib.sha256(new_body).hexdigest()
            release = {
                "tag_name": tag,
                "assets": [{
                    "name": f"bellsoft-jre{tag}-{platform}-full.tar.gz",
                    "digest": "sha256:" + new_sha,
                    "size": len(new_body),
                    "browser_download_url": "https://example.test/java",
                }],
            }

            with (
                patch.object(publish_java, "open_url", return_value=io.BytesIO(new_body)),
                patch.object(publish_java, "write_atomically", side_effect=OSError("disk full")),
            ):
                with self.assertRaises(OSError):
                    publish_java.publish(release, platform, str(output))

            self.assertEqual(old_archive.read_bytes(), old_body)
            self.assertEqual(json.loads(manifest_path.read_text(encoding="utf-8")), old_manifest)
            self.assertEqual(hashlib.sha256(old_archive.read_bytes()).hexdigest(), old_manifest["sha256"])

    def test_download_open_failure_closes_the_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            body = b"archive"
            tag = "27.0.1.1"
            platform = "linux-amd64"
            asset_name = f"bellsoft-jre{tag}-{platform}-full.tar.gz"
            release = {
                "tag_name": tag,
                "assets": [{
                    "name": asset_name,
                    "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                    "size": len(body),
                    "browser_download_url": "https://example.test/java",
                }],
            }

            class Output:
                closed = False

                def __enter__(self):
                    return self

                def __exit__(self, *args):
                    self.closed = True

            output_file = Output()
            with (
                patch.object(publish_java.os, "fdopen", return_value=output_file),
                patch.object(publish_java, "open_url", side_effect=RuntimeError("network down")),
            ):
                with self.assertRaises(RuntimeError):
                    publish_java.publish(release, platform, str(output))
            self.assertTrue(output_file.closed)

    def test_fdopen_failure_closes_the_atomic_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with (
                patch.object(publish_java.os, "fdopen", side_effect=RuntimeError("fdopen failed")),
                patch.object(publish_java.os, "close", wraps=publish_java.os.close) as close,
            ):
                with self.assertRaises(RuntimeError):
                    publish_java.write_atomically(root / "out.json", b"data")
            close.assert_called_once()
            self.assertEqual(list(root.iterdir()), [])

    def test_fchmod_failure_closes_and_removes_the_temporary_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with (
                patch.object(publish_java.os, "fchmod", side_effect=RuntimeError("fchmod failed"), create=True),
                patch.object(publish_java.os, "close", wraps=publish_java.os.close) as close,
            ):
                with self.assertRaises(RuntimeError):
                    publish_java.temporary_output(root / "out.archive")
            close.assert_called_once()
            self.assertEqual(list(root.iterdir()), [])

    def test_publish_fdopen_failure_closes_the_download_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            body = b"archive"
            tag = "27.0.1.1"
            platform = "linux-amd64"
            release = {
                "tag_name": tag,
                "assets": [{
                    "name": f"bellsoft-jre{tag}-{platform}-full.tar.gz",
                    "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                    "size": len(body),
                    "browser_download_url": "https://example.test/java",
                }],
            }
            with (
                patch.object(publish_java.os, "fdopen", side_effect=RuntimeError("fdopen failed")),
                patch.object(publish_java.os, "close", wraps=publish_java.os.close) as close,
            ):
                with self.assertRaises(RuntimeError):
                    publish_java.publish(release, platform, str(root))
            close.assert_called_once()
            self.assertEqual(list(root.iterdir()), [])

    def test_missing_later_asset_does_not_publish_an_earlier_platform(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "published"
            body = b"archive"
            tag = "27.0.1.1"
            linux = "linux-amd64"
            release = {
                "tag_name": tag,
                "assets": [{
                    "name": f"bellsoft-jre{tag}-{linux}-full.tar.gz",
                    "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                    "size": len(body),
                    "browser_download_url": "https://example.test/java",
                }],
            }
            argv = [
                "publish-java.py", str(output),
                "--platform", linux, "--platform", "windows-amd64",
            ]
            with (
                patch.object(publish_java, "find_release", return_value=release),
                patch.object(publish_java, "open_url", return_value=io.BytesIO(body)),
                patch.object(sys, "argv", argv),
            ):
                with self.assertRaises(SystemExit):
                    publish_java.main()

            self.assertEqual(list(output.iterdir()), [])

    def test_invalid_later_asset_metadata_does_not_publish_an_earlier_platform(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "published"
            body = b"archive"
            tag = "27.0.1.1"
            linux = "linux-amd64"
            windows = "windows-amd64"
            release = {
                "tag_name": tag,
                "assets": [
                    {
                        "name": f"bellsoft-jre{tag}-{linux}-full.tar.gz",
                        "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                        "size": len(body),
                        "browser_download_url": "https://example.test/linux",
                    },
                    {
                        "name": f"bellsoft-jre{tag}-{windows}-full.zip",
                        "digest": "sha256:not-a-digest",
                        "size": len(body),
                        "browser_download_url": "https://example.test/windows",
                    },
                ],
            }
            argv = [
                "publish-java.py", str(output),
                "--platform", linux, "--platform", windows,
            ]
            with (
                patch.object(publish_java, "find_release", return_value=release),
                patch.object(publish_java, "open_url", side_effect=lambda _: io.BytesIO(body)) as download,
                patch.object(sys, "argv", argv),
            ):
                with self.assertRaises(SystemExit):
                    publish_java.main()

            download.assert_not_called()
            self.assertEqual(list(output.iterdir()), [])

    def test_folder_publish_does_not_follow_an_archive_part_symlink(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "jre"
            (source / "bin").mkdir(parents=True)
            (source / "bin" / "java").write_bytes(b"java")
            (source / "release").write_text(
                'JAVA_VERSION="27.0.1.1"\n'
                'OS_NAME="Linux"\n'
                'OS_ARCH="x86_64"\n',
                encoding="utf-8",
            )
            output = root / "published"
            output.mkdir()
            outside = root / "outside.txt"
            outside.write_text("must not change", encoding="utf-8")
            part = output / "linux-amd64.tar.gz.part"
            try:
                part.symlink_to(outside)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")

            publish_java.publish_folder(str(source), str(output), "linux-amd64")

            manifest = json.loads((output / "linux-amd64.json").read_text(encoding="utf-8"))
            archive = output / manifest["filename"]
            self.assertFalse(archive.is_symlink())
            self.assertTrue(archive.is_file())
            self.assertEqual(outside.read_text(encoding="utf-8"), "must not change")


if __name__ == "__main__":
    unittest.main()
