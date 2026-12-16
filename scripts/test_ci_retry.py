"""Retry a CI setup command whose failure is transient, such as an APT mirror sync."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from test_workflow_timeouts import ROOT, job_blocks


SCRIPT = Path(__file__).with_name("ci-retry")


def flaky(directory, failures, status=100):
    """A command that exits `status` for its first `failures` calls, then succeeds."""
    command = Path(directory) / "flaky"
    command.write_text(
        "#!/usr/bin/env bash\n"
        f'count=$(( $(cat "{directory}/calls" 2>/dev/null || echo 0) + 1 ))\n'
        f'echo "$count" > "{directory}/calls"\n'
        f'echo "args: $*"\n'
        f'[ "$count" -gt {failures} ] || exit {status}\n'
    )
    command.chmod(0o755)
    return command


def calls(directory):
    return int((Path(directory) / "calls").read_text())


class CiRetry(unittest.TestCase):
    def run_retry(self, *arguments):
        return subprocess.run([str(SCRIPT), *map(str, arguments)],
                              capture_output=True, text=True, timeout=10)

    def test_a_transient_failure_is_retried_until_the_command_succeeds(self):
        with tempfile.TemporaryDirectory() as directory:
            result = self.run_retry(3, 0, flaky(directory, failures=2), "update", "--yes")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(calls(directory), 3)
            self.assertEqual(result.stdout, "args: update --yes\n" * 3)
            self.assertEqual(result.stderr.count("retrying"), 2, result.stderr)

    def test_a_first_success_runs_the_command_once(self):
        with tempfile.TemporaryDirectory() as directory:
            result = self.run_retry(3, 0, flaky(directory, failures=0))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(calls(directory), 1)
            self.assertEqual(result.stderr, "")

    def test_a_persistent_failure_keeps_the_last_exit_status_after_every_attempt(self):
        with tempfile.TemporaryDirectory() as directory:
            command = flaky(directory, failures=99, status=100)
            result = self.run_retry(3, 0, command, "update")
            self.assertEqual(result.returncode, 100)
            self.assertEqual(calls(directory), 3)
            # The log names the whole command, not just a `sudo` prefix.
            self.assertIn(f"ci-retry: {command} update failed after 3 attempts", result.stderr)
            self.assertIn(f"ci-retry: {command} update exited 100 on attempt 1", result.stderr)

    def test_invalid_bounds_are_rejected_before_running_the_command(self):
        with tempfile.TemporaryDirectory() as directory:
            for attempts, delay in [(0, 0), ("x", 0), (2, "soon")]:
                with self.subTest(attempts=attempts, delay=delay):
                    result = self.run_retry(attempts, delay, flaky(directory, failures=0))
                    self.assertEqual(result.returncode, 2)
                    self.assertIn("usage:", result.stderr)
            self.assertFalse((Path(directory) / "calls").exists())

    def test_rust_ci_refreshes_ubuntu_indexes_through_the_retry(self):
        # The comment above the `update` line in rust-tests.yml explains why (#2559).
        job = job_blocks(ROOT / ".github/workflows/rust-tests.yml")["run"]
        step = re.search(r"      - name: Install sandbox dependencies\n(.*?)(?=\n      - )",
                         job, re.S)[1]
        commands = re.sub(r"\\\n\s*", "", step).splitlines()
        update = [line.strip() for line in commands if line.strip().endswith(" update")]
        self.assertEqual(len(update), 1, step)
        self.assertRegex(update[0], r"^scripts/ci-retry \d+ \d+ sudo apt-get ")
        attempts, delay = map(int, update[0].split()[1:3])
        self.assertGreater(attempts, 1)
        self.assertGreater(delay, 0)


if __name__ == "__main__":
    unittest.main()
