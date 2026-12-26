#!/usr/bin/env python3
"""Regression tests for keeping the signing key out of published files."""
import importlib.util
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("sign_java", Path(__file__).with_name("sign-java.py"))
sign_java = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sign_java)


class SignJavaTests(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
