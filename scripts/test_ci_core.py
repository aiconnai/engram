"""Exercise runner selection without relying on a globally installed Nextest."""

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class CoreTests(unittest.TestCase):
    def run_lane(self, nextest, failure=0):
        with tempfile.TemporaryDirectory() as tmp:
            tools = Path(tmp)
            (tools / "dirname").symlink_to(shutil.which("dirname"))
            cargo = tools / "cargo"
            cargo.write_text(
                '#!/bin/sh\n'
                'echo "$*" >> "$HOME/calls"\n'
                'case "$*" in *--version) exit 0;; esac\n'
                'exit "$FAILURE"\n',
                encoding="utf-8",
            )
            cargo.chmod(0o755)
            if nextest:
                (tools / "cargo-nextest").symlink_to(cargo)
            run = subprocess.run(
                [shutil.which("bash"), "scripts/ci.sh", "core-tests"],
                cwd=ROOT,
                env={"PATH": tmp, "HOME": tmp, "FAILURE": str(failure),
                     "CI_REQUIRED_FEATURES": "watcher,pdf"},
                capture_output=True, text=True, timeout=15,
            )
            self.assertEqual(run.returncode, failure, run.stdout + run.stderr)
            return (tools / "calls").read_text(encoding="utf-8").splitlines()

    def test_same_targets_once_with_either_runner(self):
        targets = (" --no-default-features --features watcher,pdf"
                   " --lib --tests --bin engram-server --bin engram-watcher")
        self.assertEqual(self.run_lane(False), ["--version", "test --profile ci" + targets])
        self.assertEqual(self.run_lane(True),
                         ["nextest --version", "nextest run --cargo-profile ci" + targets])

    def test_failure_is_not_retried_or_masked(self):
        for nextest in (False, True):
            with self.subTest(nextest=nextest):
                self.assertEqual(self.run_lane(nextest, failure=19), self.run_lane(nextest))


if __name__ == "__main__":
    unittest.main()
