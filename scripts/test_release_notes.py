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

    def test_skip_ci_fix_keeps_its_description_in_release_notes(self):
        sha = "1" * 40
        subject = "Исправить аудит Java [skip ci]"
        with patch.object(release_notes, "release_commits", return_value=[(sha, subject)]):
            notes = release_notes.render_notes("target", "v19", "")

        self.assertIn("| 1 | Исправить аудит Java | `1111111` |", notes)
        self.assertNotIn("[skip ci]", notes)

    def test_skip_ci_version_commit_is_not_duplicated(self):
        for subject in (
            "chore: release v20 [skip ci]",
            "Подготовить v20: 20.0.0 [skip ci]",
        ):
            with self.subTest(subject=subject):
                sha = "2" * 40
                with patch.object(
                    release_notes, "git_output", return_value=f"{sha}\x1f{subject}"
                ):
                    commits = release_notes.release_commits("target", "v19")
                    notes = release_notes.render_notes("target", "v19", "")

                self.assertEqual(commits, [])
                self.assertIn("Нет изменений с предыдущего релиза", notes)

    def test_java_server_address_is_not_an_installation_step(self):
        with patch.object(release_notes, "release_commits", return_value=[]):
            notes = release_notes.render_notes("target", "v18", "")

        self.assertIn("3. Выполните `modules load Prestarter` и `build`.", notes)
        self.assertNotIn("Java 27 должна быть доступна", notes)
        self.assertNotIn("https://", notes)

    def test_conventional_commit_prefix_is_not_player_facing(self):
        description = release_notes.russian_description("0" * 40, "fix: Исправить запуск Java")
        self.assertEqual(description, "Исправить запуск Java")
        self.assertNotIn("Исправление:", description)


if __name__ == "__main__":
    unittest.main()
