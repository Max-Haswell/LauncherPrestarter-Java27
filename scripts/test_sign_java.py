#!/usr/bin/env python3
"""Regression tests for keeping the signing key out of published files."""
import importlib.util
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("sign_java", Path(__file__).with_name("sign-java.py"))
sign_java = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sign_java)


class FakePrivateKey:
    @classmethod
    def generate(cls):
        return cls()

    def private_bytes(self, *args):
        return b"private"

    def public_key(self):
        return FakePublicKey()

    def sign(self, message):
        return b"signature"


class FakePublicKey:
    def public_bytes(self, *args):
        return b"public"


class FakeSerialization:
    class Encoding:
        PEM = "PEM"
        Raw = "Raw"

    class PrivateFormat:
        PKCS8 = "PKCS8"

    class PublicFormat:
        Raw = "Raw"

    @staticmethod
    def NoEncryption():
        return None

    @staticmethod
    def load_pem_private_key(data, password=None):
        return FakePrivateKey()


def fake_crypto():
    return FakeSerialization, FakePrivateKey


class SignJavaTests(unittest.TestCase):
    def test_control_files_have_a_hard_size_limit(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "control"
            path.write_bytes(b"1234")
            self.assertEqual(sign_java.read_bounded(path, 4, "control"), b"1234")
            path.write_bytes(b"12345")
            with self.assertRaises(OSError):
                sign_java.read_bounded(path, 4, "control")

    def test_oversized_manifest_does_not_leave_a_signature(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            (published / "windows.json").write_bytes(b"x" * (sign_java.MAX_MANIFEST_BYTES + 1))
            key = root / "private.key"
            key.write_bytes(b"key")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                with self.assertRaises(SystemExit):
                    sign_java.sign(key, published)
            self.assertFalse((published / "windows.json.sig").exists())

    def test_key_inside_published_folder_is_rejected_through_symlink(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            private = root / "private.key"
            private.write_text("not read by this path check", encoding="utf-8")
            published_key = published / "key"
            try:
                published_key.symlink_to(private)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")
            self.assertTrue(sign_java.key_is_inside_folder(published_key, published))
            self.assertFalse(sign_java.key_is_inside_folder(private, published))
            with self.assertRaises(SystemExit) as error:
                sign_java.sign(published_key, published)
            self.assertIn("inside the published folder", str(error.exception))

    def test_hard_linked_private_key_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            (published / "windows.json").write_bytes(b"{}")
            private = root / "private.key"
            private.write_bytes(b"private")
            try:
                os.link(private, published / "key")
            except OSError as error:
                self.skipTest(f"hard links are unavailable: {error}")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                with self.assertRaises(SystemExit):
                    sign_java.sign(private, published)
            self.assertFalse((published / "windows.json.sig").exists())

    def test_hard_linked_manifest_is_rejected_before_any_signature_is_written(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            (published / "a.json").write_bytes(b"{}")
            key = root / "private.key"
            key.write_bytes(b"key")
            outside = root / "outside.json"
            outside.write_bytes(b"{}")
            try:
                os.link(outside, published / "b.json")
            except OSError as error:
                self.skipTest(f"hard links are unavailable: {error}")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                with self.assertRaises(SystemExit):
                    sign_java.sign(key, published)
            self.assertFalse((published / "a.json.sig").exists())
            self.assertFalse((published / "b.json.sig").exists())

    def test_signature_symlink_is_replaced_without_overwriting_its_target(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            key = root / "private.key"
            key.write_bytes(b"key")
            (published / "windows.json").write_bytes(b"{}")
            outside = root / "outside.txt"
            outside.write_text("must not change", encoding="utf-8")
            signature = published / "windows.json.sig"
            try:
                signature.symlink_to(outside)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                sign_java.sign(key, published)

            self.assertFalse(signature.is_symlink())
            self.assertEqual(signature.read_text(encoding="ascii"), b"signature".hex())
            self.assertEqual(outside.read_text(encoding="utf-8"), "must not change")

    def test_manifest_symlink_is_rejected_before_any_signature_is_written(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            key = root / "private.key"
            key.write_bytes(b"key")
            outside = root / "outside.json"
            outside.write_bytes(b"{}")
            manifest = published / "windows.json"
            try:
                manifest.symlink_to(outside)
            except OSError as error:
                self.skipTest(f"symbolic links are unavailable: {error}")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                with self.assertRaises(SystemExit):
                    sign_java.sign(key, published)

            self.assertFalse((published / "windows.json.sig").exists())
            self.assertEqual(outside.read_bytes(), b"{}")

    def test_invalid_later_manifest_does_not_leave_a_partial_signature_set(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            (published / "a.json").write_bytes(b"{}")
            (published / "b.json").mkdir()
            key = root / "private.key"
            key.write_bytes(b"key")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                with self.assertRaises(SystemExit):
                    sign_java.sign(key, published)

            self.assertFalse((published / "a.json.sig").exists())
            self.assertFalse((published / "b.json.sig").exists())

    def test_invalid_later_signature_destination_does_not_leave_a_partial_set(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            (published / "a.json").write_bytes(b"{}")
            (published / "b.json").write_bytes(b"{}")
            (published / "b.json.sig").mkdir()
            key = root / "private.key"
            key.write_bytes(b"key")

            with patch.object(sign_java, "crypto", side_effect=fake_crypto):
                with self.assertRaises(SystemExit):
                    sign_java.sign(key, published)

            self.assertFalse((published / "a.json.sig").exists())
            self.assertTrue((published / "b.json.sig").is_dir())

    def test_late_replace_failure_restores_the_whole_signature_set(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            published = root / "published"
            published.mkdir()
            (published / "a.json").write_bytes(b"a")
            (published / "b.json").write_bytes(b"b")
            (published / "a.json.sig").write_bytes(b"old-a")
            (published / "b.json.sig").write_bytes(b"old-b")
            key = root / "private.key"
            key.write_bytes(b"key")
            real_replace = os.replace
            calls = 0

            def fail_second_replace(source, destination):
                nonlocal calls
                calls += 1
                if calls == 2:
                    raise OSError("injected late replace failure")
                return real_replace(source, destination)

            with (
                patch.object(sign_java, "crypto", side_effect=fake_crypto),
                patch.object(sign_java.os, "replace", side_effect=fail_second_replace),
            ):
                with self.assertRaises(OSError):
                    sign_java.sign(key, published)

            self.assertEqual((published / "a.json.sig").read_bytes(), b"old-a")
            self.assertEqual((published / "b.json.sig").read_bytes(), b"old-b")
            self.assertEqual(
                sorted(path.name for path in published.iterdir() if path.name.endswith(".tmp")),
                [],
            )

    def test_fdopen_failure_closes_the_signature_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with (
                patch.object(sign_java.os, "fdopen", side_effect=RuntimeError("fdopen failed")),
                patch.object(sign_java.os, "close", wraps=sign_java.os.close) as close,
            ):
                with self.assertRaises(RuntimeError):
                    sign_java.write_atomically(root / "windows.json.sig", b"signature")
            close.assert_called_once()
            self.assertEqual(list(root.iterdir()), [])

    def test_keygen_fdopen_failure_closes_the_key_descriptor(self):
        with tempfile.TemporaryDirectory() as temporary:
            key = Path(temporary) / "private.key"
            with (
                patch.object(sign_java, "crypto", side_effect=fake_crypto),
                patch.object(sign_java.os, "fdopen", side_effect=RuntimeError("fdopen failed")),
                patch.object(sign_java.os, "close", wraps=sign_java.os.close) as close,
            ):
                with self.assertRaises(RuntimeError):
                    sign_java.keygen(key)
            close.assert_called_once()
            self.assertFalse(key.exists(), "an incomplete key must not block the next keygen")

    def test_keygen_sets_owner_only_permissions_at_creation(self):
        if os.name == "nt":
            self.skipTest("Unix permission bits are not meaningful on Windows")
        with tempfile.TemporaryDirectory() as temporary:
            key = Path(temporary) / "private.key"
            with (
                patch.object(sign_java, "crypto", side_effect=fake_crypto),
                # Simulate a chmod failure/ignored chmod: creation must already be safe.
                patch.object(Path, "chmod", lambda self, mode: None),
            ):
                sign_java.keygen(key)
            self.assertEqual(stat.S_IMODE(key.stat().st_mode), 0o600)


if __name__ == "__main__":
    unittest.main()
