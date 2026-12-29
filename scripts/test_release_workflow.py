#!/usr/bin/env python3
"""Regression checks for the immutable-commit release pipeline."""
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]


class ReleaseWorkflowTests(unittest.TestCase):
    def test_automatic_release_skips_an_already_tagged_tip(self):
        workflow = (ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8")

        guard = "git tag --list 'v*' --points-at HEAD"
        self.assertIn(guard, workflow)
        self.assertLess(
            workflow.index(guard),
            workflow.index('TAG="$(python3 scripts/prepare-release.py)"'),
            "the duplicate-release guard must run before choosing a new version",
        )
        self.assertIn(
            "github.event_name != 'push' || needs.prepare.outputs.tag != ''",
            workflow,
            "an already tagged automatic tip must not start another build",
        )

    def test_manual_release_uses_the_prepared_commit_everywhere(self):
        workflow = (ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8")

        self.assertIn(
            "sha: ${{ steps.automatic.outputs.sha || steps.manual.outputs.sha }}",
            workflow,
            "manual prepare must export the same SHA output as automatic prepare",
        )
        self.assertIn('echo "sha=$(git rev-parse HEAD)" >> "$GITHUB_OUTPUT"', workflow)
        self.assertEqual(
            workflow.count("ref: ${{ needs.prepare.outputs.sha || inputs.ref }}"),
            2,
            "both build and release must check out the prepared commit",
        )
        self.assertNotIn(
            "ref: ${{ github.event_name == 'push' && needs.prepare.outputs.sha || inputs.ref }}",
            workflow,
            "a moving branch must not be used for a manual release build",
        )


if __name__ == "__main__":
    unittest.main()
