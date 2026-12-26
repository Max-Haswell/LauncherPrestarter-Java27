#!/usr/bin/env python3
"""Regression tests for the player-facing release notes format."""
import importlib.util
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("release_notes", Path(__file__).with_name("release-notes.py"))
release_notes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release_notes)


class ReleaseNotesTests(unittest.TestCase):
    def test_version_commit_prefix_is_not_player_facing(self):
        sha = "0" * 40
        subject = "Подготовить v19: Исправить fallback Java"
        with patch.object(release_notes, "release_commits", return_value=[(sha, subject)]):
            notes = release_notes.render_notes("target", "v18", "")

        self.assertIn("| 1 | Исправить fallback Java | `0000000` |", notes)
        self.assertNotIn("Подготовить v19:", notes)

    def test_java_server_address_is_not_an_installation_step(self):
        with patch.object(release_notes, "release_commits", return_value=[]):
            notes = release_notes.render_notes("target", "v18", "")

        self.assertIn("3. Выполните `modules load Prestarter` и `build`.", notes)
        self.assertNotIn("Java 27 должна быть доступна", notes)
        self.assertNotIn("https://", notes)

    def test_conventional_commit_prefix_is_preserved(self):
        description = release_notes.russian_description("0" * 40, "fix: Исправить запуск Java")
        self.assertEqual(description, "Исправление: Исправить запуск Java")


if __name__ == "__main__":
    unittest.main()
