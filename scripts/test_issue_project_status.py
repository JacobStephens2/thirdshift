"""Check the Projects workflow's pull request event handoff."""
import json
import os
import re
import subprocess
import textwrap
import unittest

from test_workflow_timeouts import ROOT, job_blocks


WORKFLOWS = ROOT / ".github/workflows"
SYNC = WORKFLOWS / "issue-project-status.yml"
RELAY = WORKFLOWS / "issue-project-status-pr.yml"

FAKE_GH = """
gh() {
  printf '%s\\n' "$1 $2" >&2
  case "$1 $2" in
    'api repos/owner/repo/pulls') printf '%s\\n' "$PULLS" ;;
    'api repos/owner/repo/issues/'*) printf '%s\\n' '{"state":"closed"}' ;;
    'pr view') printf '%s\\n' 17 ;;
    *) return 1 ;;
  esac
}
"""


class IssueProjectStatus(unittest.TestCase):
    def test_public_pr_events_use_a_secretless_relay(self):
        sync = SYNC.read_text()
        self.assertNotRegex(sync, r"(?m)^  pull_request_target:")
        self.assertRegex(sync, r"(?m)^  workflow_run:")
        relay = RELAY.read_text()
        self.assertIn(f"workflows: [{relay.splitlines()[0].removeprefix('name: ')}]", sync)
        self.assertRegex(relay, r"(?m)^  pull_request:\n"
                                r"    types: \[opened, reopened, edited, labeled, unlabeled\]$")
        self.assertRegex(relay, r"(?m)^permissions: \{\}$")
        self.assertNotIn("secrets.", relay)

    def run_sync(self, title, pulls, *, event="workflow_run", item_number=""):
        job = job_blocks(SYNC)["sync-status"]
        script = textwrap.dedent(re.search(r"(?ms)^        run: \|\n(.*)", job)[1])
        result = subprocess.run(
            ["bash", "-c", FAKE_GH + script],
            env=dict(os.environ, GH_TOKEN="fake-project-token", GH_REPO="owner/repo",
                     EVENT_NAME=event, ITEM_NUMBER=item_number, PR_ACTION="", RELAY_TITLE=title,
                     HEAD_OWNER="fork-owner", HEAD_REPO_ID="42", HEAD_REF="topic",
                     PULLS=json.dumps([pulls])),
            capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result.stderr.splitlines()

    def test_matches_current_pr_by_fork_and_branch(self):
        pulls = [{"number": 25, "head": {"repo": {"id": 42}, "ref": "topic"}}]
        lookup = "api repos/owner/repo/pulls"
        card = "api repos/owner/repo/issues/25"
        for action in ("opened", "reopened", "edited", "labeled", "unlabeled"):
            with self.subTest(action=action):
                calls = [lookup, card]
                if action in ("opened", "reopened", "edited"):
                    calls += ["pr view", "api repos/owner/repo/issues/17"]
                self.assertEqual(self.run_sync(f"Sync project status for #25 ({action})", pulls), calls)

    def test_rejects_invalid_or_unrelated_pr_hints(self):
        for title, number, repo_id, ref, calls in (
            ("Sync project status for #25 (closed)", 25, 42, "topic", []),
            ("Sync project status for #25 (edited) extra", 25, 42, "topic", []),
            ("Sync project status for #25 (edited)", 26, 42, "topic", ["api repos/owner/repo/pulls"]),
            ("Sync project status for #25 (edited)", 25, 99, "topic", ["api repos/owner/repo/pulls"]),
            ("Sync project status for #25 (edited)", 25, 42, "other", ["api repos/owner/repo/pulls"]),
        ):
            with self.subTest(title=title, number=number, repo_id=repo_id, ref=ref):
                pulls = [{"number": number, "head": {"repo": {"id": repo_id}, "ref": ref}}]
                self.assertEqual(self.run_sync(title, pulls), calls)

    def test_issue_and_manual_events_sync_the_number_directly(self):
        for event in ("issues", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertEqual(self.run_sync("", [], event=event, item_number="17"),
                                 ["api repos/owner/repo/issues/17"])
