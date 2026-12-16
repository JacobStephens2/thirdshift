"""Run the Rust CI sandbox dependency step against a faked APT."""
import os
from pathlib import Path
import re
import subprocess
import tempfile
import textwrap
import unittest

from test_workflow_timeouts import ROOT, step_script


# Each fake appends its argv to $LOG. `sudo apt-get ... update` fails until
# $UPDATE_FAILURES attempts have been made, as an archive mirror mid-sync does.
FAKES = {
    "sudo": """\
        printf 'sudo %s\\n' "$*" >> "$LOG"
        case " $* " in
          *" apt-get "*" update "*)
            count=$(($(cat "$STATE" 2>/dev/null || echo 0) + 1))
            echo "$count" > "$STATE"
            if [ "$count" -le "$UPDATE_FAILURES" ]; then
              echo 'E: File has unexpected size. Mirror sync in progress?' >&2
              exit 100
            fi;;
        esac
        cat > /dev/null
        """,
    "dpkg": "echo arm64\n",
    "sleep": 'printf \'sleep %s\\n\' "$*" >> "$LOG"\n',
    "bwrap": 'printf \'bwrap\\n\' >> "$LOG"\n',
}


WORKFLOW = ROOT / ".github/workflows/rust-tests.yml"
STEP = step_script(WORKFLOW, "run", "Install sandbox dependencies")
# The bound the step passes to `scripts/ci-retry ATTEMPTS DELAY`.
ATTEMPTS = int(re.search(r"^scripts/ci-retry (\d+) \d+ sudo apt-get ", STEP, re.M)[1])


class SandboxDependencies(unittest.TestCase):
    def run_step(self, update_failures):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            for name, body in FAKES.items():
                fake = bin_dir / name
                fake.write_text("#!/bin/bash\n" + textwrap.dedent(body))
                fake.chmod(0o755)
            log = root / "log"
            log.touch()
            result = subprocess.run(
                ["bash", "-e", "-c", STEP], cwd=ROOT,
                env=dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}", LOG=str(log),
                         STATE=str(root / "state"), UPDATE_FAILURES=str(update_failures)),
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10)
            return result, log.read_text().splitlines()

    @staticmethod
    def updates(log):
        return [line for line in log if line.startswith("sudo apt-get") and line.endswith(" update")]

    @staticmethod
    def installs(log):
        return [line for line in log if line.startswith("sudo apt-get") and " install " in line]

    def test_index_refresh_retries_through_a_mirror_sync(self):
        result, log = self.run_step(update_failures=2)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.updates(log)), 3, log)
        self.assertEqual(len([line for line in log if line.startswith("sleep ")]), 2, log)
        self.assertEqual(len(self.installs(log)), 1, log)
        self.assertEqual(log[-1], "bwrap", "the namespace smoke check still runs")

    def test_index_refresh_gives_up_after_bounded_attempts(self):
        result, log = self.run_step(update_failures=99)
        self.assertNotEqual(result.returncode, 0, "an incomplete refresh must still fail")
        self.assertGreater(ATTEMPTS, 1)
        self.assertEqual(len(self.updates(log)), ATTEMPTS, log)
        self.assertEqual(self.installs(log), [], "install must not run on stale indexes")

    def test_clean_refresh_does_not_wait(self):
        result, log = self.run_step(update_failures=0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.updates(log)), 1, log)
        self.assertFalse([line for line in log if line.startswith("sleep ")], log)


if __name__ == "__main__":
    unittest.main()
