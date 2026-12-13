#!/usr/bin/env python3
"""Hermetic receipt tests: real sensors/Git, stubbed gate commands, no builds/network."""

from __future__ import annotations

import json
import os
import shlex
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


BIN = Path(__file__).resolve().parents[1] / "bin"


class SensorProvenance(unittest.TestCase):
    LIVE_SENSOR_REFERENCE = "docs/harness/.sensors-last (verified by sensors.sh verify-current)"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="sensors-provenance-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.harness = self.root / "docs/harness"
        (self.harness / "bin").mkdir(parents=True)
        for path in ("sensors.sh", "sensors_provenance.py", "lib.sh", "harness_git.py", "check-live-state.sh"):
            shutil.copyfile(BIN / path, self.harness / "bin" / path)
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        self.git("init", "-q")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "user.name", "Fixture")
        for name in ("doctor.sh", "run-offline-lane.sh"):
            (self.harness / "bin" / name).write_text("exit 0\n")
        (self.harness / "bin/pr-title-policy.sh").write_text(
            'case "$2" in "fix: clean title") exit 0 ;; *) exit 4 ;; esac\n'
        )
        scripts = self.root / "scripts"
        scripts.mkdir()
        self.env.pop("CI_REQUIRED_FEATURES", None)
        (scripts / "ci-required-features.env").write_text("CI_REQUIRED_FEATURES=watcher,pdf\n")
        ref_check = scripts / "generate-mcp-reference.sh"
        ref_check.write_text("#!/bin/bash\nexit 0\n")
        ref_check.chmod(0o755)
        self.source = self.root / "source.rs"
        self.source.write_text("original\n")
        (self.root / ".gitignore").write_text(".stubs/\n__pycache__/\n")
        self.git("add", ".")
        self.git("commit", "-m", "fixture")
        self.head = self.git("rev-parse", "HEAD").strip()
        stubs = self.root / ".stubs"
        stubs.mkdir()
        cargo = stubs / "cargo"
        cargo.write_text(
            '#!/bin/bash\n'
            'if [ "$1" = "check" ]; then\n'
            '  case "${ALTER:-}" in\n'
            '    source) printf changed >source.rs ;;\n'
            '    head) git commit --allow-empty -m moved ;;\n'
            '    unavailable) mkdir source.rs.temp; rm source.rs; mv source.rs.temp source.rs ;;\n'
            '    output) printf generated >docs/harness/.baseline-last ;;\n'
            '  esac\n'
            'fi\n'
        )
        cargo.chmod(0o755)
        rustup = stubs / "rustup"
        rustup.write_text("#!/bin/bash\nprintf 'wasm32-unknown-unknown\\n'\n")
        rustup.chmod(0o755)
        self.env["PATH"] = str(stubs) + os.pathsep + self.env["PATH"]

    def git(self, *args: str) -> str:
        return subprocess.run(["git", *args], cwd=self.root, env=self.env, capture_output=True,
                              text=True, check=True, timeout=10).stdout

    def cli(self, *args: str, alter: str = "") -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(self.harness / "bin/sensors.sh"), *args], cwd=self.root,
                              env={**self.env, "ALTER": alter}, capture_output=True, text=True, timeout=30)

    def assert_receipt(self, result, status: str, provenance_status: str) -> dict:
        self.assertEqual(result.returncode, 0 if status == "pass" else 1, result.stdout + result.stderr)
        row = json.loads((self.harness / ".sensors-log").read_text().splitlines()[-1])
        self.assertEqual(row["status"], status, row)
        payload = json.loads(self.cli("status", "--json").stdout)
        self.assertEqual(payload["status"], status, payload)
        self.assertEqual(payload["provenance"], row["provenance"])
        self.assertEqual(row["provenance"]["status"], provenance_status)
        self.assertEqual(row["provenance"]["head_before"], self.head)
        return row["provenance"]

    def test_stable_with_receipts_rotations_and_baseline_outputs(self):
        first = self.assert_receipt(self.cli("quick"), "pass", "stable")
        self.assertRegex(first["worktree_sha256_before"], r"^[0-9a-f]{64}$")
        self.assertEqual(first["worktree_sha256_before"], first["worktree_sha256_after"])
        (self.harness / ".sensors-log.7").write_text("archived history")
        second = self.assert_receipt(self.cli("quick", alter="output"), "pass", "stable")
        self.assertEqual(first, second)

    def test_real_content_changes_with_same_head_change_provenance(self):
        first = self.assert_receipt(self.cli("quick"), "pass", "stable")
        for path, content in ((self.source, "edited\n"), (self.root / "untracked\nfile.rs", "new\n")):
            path.write_text(content)
            second = self.assert_receipt(self.cli("quick"), "pass", "stable")
            self.assertNotEqual(first["worktree_sha256_before"], second["worktree_sha256_before"])
            first = second

    def test_worktree_drift_during_green_checks_fails(self):
        provenance = self.assert_receipt(self.cli("quick", alter="source"), "fail", "changed")
        self.assertEqual(provenance["head_before"], provenance["head_after"])
        self.assertNotEqual(provenance["worktree_sha256_before"], provenance["worktree_sha256_after"])

    def test_head_drift_during_green_checks_fails(self):
        provenance = self.assert_receipt(self.cli("quick", alter="head"), "fail", "changed")
        self.assertNotEqual(provenance["head_before"], provenance["head_after"])
        self.assertEqual(provenance["worktree_sha256_before"], provenance["worktree_sha256_after"])

    def test_unavailable_final_snapshot_fails(self):
        provenance = self.assert_receipt(self.cli("quick", alter="unavailable"), "fail", "unavailable")
        self.assertEqual(provenance["head_after"], "")

    def test_legacy_receipt_is_a_historical_warning_not_an_attestation(self):
        (self.harness / ".sensors-last").write_text(
            "status=pass\nmode=full\ntimestamp=2026-01-01T01:00:00Z\nci_status=pass\ndoctor_status=pass\n"
        )
        status = self.cli("status", "--json")
        self.assertEqual(status.returncode, 0, status.stderr)
        self.assertEqual(json.loads(status.stdout)["status"], "warn")
        self.assert_verification("fail", "sensors_last:receipt")

    def full_receipt(self) -> Path:
        self.assert_receipt(self.cli(), "pass", "stable")
        return self.harness / ".sensors-last"

    def assert_verification(self, status: str, check_id: str) -> dict:
        result = self.cli("verify-current", "--json")
        expected_exit = 0 if status == "pass" else 1
        self.assertEqual(result.returncode, expected_exit, result.stdout + result.stderr)
        self.assertEqual(result.stderr, "")
        payload = json.loads(result.stdout)
        self.assertEqual(payload["schema_version"], "harness-json-v1")
        self.assertEqual(payload["tool"], "sensors")
        self.assertEqual(payload["mode"], "verify-current")
        self.assertEqual(payload["exit_code"], expected_exit)
        self.assertEqual(payload["status"], status, payload)
        self.assertIn((check_id, status), {(item["id"], item["status"]) for item in payload["checks"]})
        return payload

    def test_full_rejects_reduced_feature_override_and_supersedes_pass(self):
        self.full_receipt()
        self.env["CI_REQUIRED_FEATURES"] = "watcher"
        result = self.cli()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CI_REQUIRED_FEATURES", result.stdout + result.stderr)
        self.assert_verification("fail", "sensors_last:receipt")

    def test_full_binds_canonical_features_and_rejects_missing_or_forged_value(self):
        receipt = self.full_receipt()
        original = receipt.read_text()
        field = "ci_features=watcher,pdf\n"
        self.assertIn(field, original)
        for value in ("", "ci_features=watcher\n", "ci_features=watcher,pdf,other\n"):
            receipt.write_text(original.replace(field, value))
            self.assert_verification("fail", "sensors_last:receipt")
        receipt.write_text(original)
        (self.root / "scripts/ci-required-features.env").unlink()
        self.assertNotEqual(self.cli().returncode, 0)
        self.assert_verification("fail", "sensors_last:receipt")

    def prepare_live_state(self) -> Path:
        review = "docs/harness/reviews/2026-01-01-fixture-post.md"
        (self.root / review).parent.mkdir()
        (self.root / review).write_text("REVIEW_VERDICT: PASS fixture\n")
        plan = "docs/harness/progress/fixture.md"
        (self.root / plan).parent.mkdir()
        (self.root / plan).write_text("fixture plan\n")
        progress = self.harness / "progress.md"
        rows = [
            ("Last commit", f"`{self.head}`"),
            ("Last sensors", f"`{self.LIVE_SENSOR_REFERENCE}`"),
            ("Last review", f"`{review}`"),
            ("Last live-state check", "`check-live-state.sh --progress docs/harness/progress.md`"),
            ("Active task", "`fixture`"),
            ("Active plan", f"`{plan}`"),
        ]
        workflows = self.root / ".github/workflows"
        workflows.mkdir(parents=True)
        for filename, entries in (
            ("ci.yml", dict.fromkeys(("Format", "Clippy", "Test (ubuntu-latest)", "Documentation",
                                      "Security Audit", "Cargo Deny"), "branch-required")),
            ("harness-contract.yml", {"Harness Contract": "not in `required_status_checks.contexts`",
                                      "Harness Doctor Advisory": "advisory workflow job"}),
        ):
            (workflows / filename).write_text("".join(f"name: {job}\n" for job in entries))
            rows.extend((f"`{job}`", f"{state} | `.github/workflows/{filename}`")
                        for job, state in entries.items())
        progress.write_text("# fixture progress\n\n" + "".join(f"| {key} | {value} |\n" for key, value in rows))
        self.git("add", "docs/harness/progress.md")
        return progress

    def assert_live_state(self, code: int, message: str, *args: str,
                          path: str = "docs/harness/progress.md") -> None:
        result = subprocess.run(["bash", str(self.harness / "bin/check-live-state.sh"),
                                 "--progress", path, *args], cwd=self.root, env=self.env,
                                capture_output=True, text=True, timeout=30)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, code, output)
        self.assertIn(message, output)
        if code:
            self.assertNotIn("PASS live state matches current repository facts", output)

    def test_live_state_closes_on_current_full_receipts_without_editing_progress(self):
        progress = self.prepare_live_state()
        before = progress.read_bytes()
        clock = self.root / ".stubs/date"
        for timestamp in ("2026-01-01T00:01:00Z", "2026-01-01T00:02:00Z"):
            with self.subTest(timestamp=timestamp):
                clock.write_text(f"#!/bin/bash\nprintf '%s\\n' {timestamp}\n")
                clock.chmod(0o755)
                receipt = self.full_receipt()
                self.assertIn(f"timestamp={timestamp}\n", receipt.read_text())
                self.assert_live_state(0, "PASS live state matches current repository facts")
                self.assertEqual(progress.read_bytes(), before)

    def test_live_state_rejects_one_changed_byte_in_same_head_progress(self):
        progress = self.prepare_live_state()
        self.full_receipt()
        before = progress.read_bytes()
        progress.write_bytes(before.replace(b"# fixture progress", b"# Fixture progress", 1))
        self.assertEqual(self.git("rev-parse", "HEAD").strip(), self.head)
        self.assert_live_state(1, "current HEAD or worktree digest does not match the receipt")
        progress.write_bytes(before)
        self.assert_live_state(0, "PASS live state matches current repository facts")

    def test_live_state_rejects_missing_failed_excluded_and_quick_receipt(self):
        self.prepare_live_state()
        receipt = self.full_receipt()
        full = receipt.read_text()
        for bad, message in (
            (None, "latest sensor receipt is missing or unreadable"),
            (full.replace("status=pass\n", "status=fail\n", 1), "receipt is not a clean full pass"),
            (full + "excluded_sensor=watcher-gui\n", "receipt records an exclusion"),
        ):
            with self.subTest(message=message):
                if bad is None:
                    receipt.unlink()
                else:
                    receipt.write_text(bad)
                self.assert_live_state(1, message)
                self.assert_live_state(0, "PASS live state structure is consistent", "--structural")
        self.assert_receipt(self.cli("quick"), "pass", "stable")
        self.assert_live_state(1, "receipt is not a clean full pass")

    def test_live_state_legacy_progress_is_structural_only(self):
        progress = self.prepare_live_state()
        timestamp = "2026-01-01T00:00:00Z"
        progress.write_text(progress.read_text().replace(self.LIVE_SENSOR_REFERENCE,
                                                          f"status=pass mode=full timestamp={timestamp}"))
        (self.harness / ".sensors-last").write_text(f"status=pass\nmode=full\ntimestamp={timestamp}\n")
        self.assert_live_state(0, "PASS live state structure is consistent", "--structural")
        self.assert_live_state(1, "Last sensors must be the stable reference")

    def test_live_state_rejects_progress_not_bound_to_the_receipt(self):
        progress = self.prepare_live_state()
        self.full_receipt()
        copy = self.harness / ".sensors-log.7"
        copy.write_bytes(progress.read_bytes())
        self.assert_live_state(1, "strict mode requires the tracked docs/harness/progress.md", path=str(copy))
        progress.unlink()
        progress.symlink_to(copy)
        self.full_receipt()
        self.assert_live_state(1, "strict mode requires the tracked docs/harness/progress.md")
        # Even a fresh receipt cannot bind an ignored canonical file.
        progress.unlink()
        progress.write_bytes(copy.read_bytes())
        self.git("rm", "--cached", "docs/harness/progress.md")
        (self.root / ".gitignore").write_text(".stubs/\n__pycache__/\n/docs/harness/progress.md\n")
        self.full_receipt()
        self.assert_live_state(1, "strict mode requires the tracked docs/harness/progress.md")

    def test_live_state_full_receipt_does_not_override_review_or_reconciliation(self):
        progress = self.prepare_live_state()
        newer_review = self.harness / "reviews/2026-01-01-fixture-v2-post.md"
        newer_review.write_text("REVIEW_VERDICT: PASS newer fixture\n")
        self.full_receipt()
        self.assert_verification("pass", "sensors_last:current_checkout")
        self.assert_live_state(1, "Last review is not authoritative current review")
        newer_review.unlink()
        progress.write_text(progress.read_text().replace("`Cargo Deny`", "`Other job`"))
        self.full_receipt()
        self.assert_verification("pass", "sensors_last:current_checkout")
        self.assert_live_state(1, "missing progress reconciliation: Cargo Deny branch-required row")

    def test_verify_current_match_is_read_only_in_both_modes(self):
        receipt = self.full_receipt()
        artifacts = (receipt, self.harness / ".sensors-log", self.root / ".git/index")
        before = [(path.read_bytes(), path.stat().st_mtime_ns) for path in artifacts]
        workspace = set(self.root.rglob("*"))
        self.assert_verification("pass", "sensors_last:current_checkout")
        result = self.cli("verify-current", alter="source")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS", result.stdout)
        self.assertEqual(self.source.read_text(), "original\n")
        self.assertEqual([(path.read_bytes(), path.stat().st_mtime_ns) for path in artifacts], before)
        self.assertEqual(set(self.root.rglob("*")), workspace)

    def test_verify_current_rejects_one_changed_byte_while_status_stays_historical(self):
        self.full_receipt()
        previous = json.loads(self.cli("status", "--json").stdout)
        self.source.write_text("Original\n")
        self.assertEqual(self.git("rev-parse", "HEAD").strip(), self.head)
        self.assert_verification("fail", "sensors_last:current_checkout")
        self.assertEqual(self.cli("verify-current").returncode, 1)
        historical = json.loads(self.cli("status", "--json").stdout)
        self.assertEqual(historical["status"], "pass")
        self.assertEqual(historical["provenance"], previous["provenance"])

    def test_verify_current_rejects_a_different_head_with_unchanged_file_bytes(self):
        self.full_receipt()
        self.git("commit", "--allow-empty", "-m", "same bytes on a new head")
        self.assert_verification("fail", "sensors_last:current_checkout")

    def test_verify_current_rejects_any_partial_lane(self):
        self.assert_receipt(self.cli("quick"), "pass", "stable")
        receipt = self.harness / ".sensors-last"
        quick = receipt.read_text()
        for mode in ("quick", "docs", "mcp", "baseline"):
            with self.subTest(mode=mode):
                receipt.write_text(quick.replace("mode=quick\n", f"mode={mode}\n"))
                self.assert_verification("fail", "sensors_last:receipt")

    def test_verify_current_rejects_all_exclusion_markers_even_with_green_statuses(self):
        receipt = self.full_receipt()
        full = receipt.read_text()
        for key in ("excluded", "excluded_sensor", "excluded_known_issue", "excluded_reason"):
            with self.subTest(key=key):
                receipt.write_text(f"{full}{key}=\n")
                self.assert_verification("fail", "sensors_last:receipt")

    def test_verify_current_rejects_malformed_receipt_structure(self):
        receipt = self.full_receipt()
        full = receipt.read_bytes()
        malformed = (
            b"", full.rstrip(b"\n"), full + b"\n", full + b"not-key-value\n",
            full + b"status=pass\n", full + b"unexpected=\xff\n", full + b"unknown_field=value\n",
            full + b"x" * 4096 + b"\n",
        )
        for contents in (*malformed, *(full.replace(line + b"\n", b"") for line in full.splitlines())):
            with self.subTest(contents=contents[-60:]):
                receipt.write_bytes(contents)
                self.assert_verification("fail", "sensors_last:receipt")

    def test_verify_current_rejects_unusable_receipt_values(self):
        receipt = self.full_receipt()
        full = receipt.read_text().splitlines()
        for key, value in (
            ("status", "pass_with_exclusion"), ("status", "fail"),
            ("ci_status", "pass_with_exclusion"), ("doctor_status", "warn"),
            ("timestamp", "2026-02-30T00:00:00Z"), ("duration_sec", "-1"), ("ci", " "),
            ("provenance_status", "changed"), ("provenance_status", "unavailable"),
            ("head_after", "0" * 40), ("head_before", "invalid"),
            ("worktree_sha256_before", "1" * 64), ("worktree_sha256_after", "2" * 63),
        ):
            with self.subTest(field=key, value=value):
                receipt.write_text("\n".join(f"{key}={value}" if line.startswith(f"{key}=") else line for line in full) + "\n")
                self.assert_verification("fail", "sensors_last:receipt")

    def test_verify_current_rejects_a_missing_receipt_without_searching_history(self):
        self.full_receipt().unlink()
        self.assertTrue((self.harness / ".sensors-log").exists())
        self.assert_verification("fail", "sensors_last:receipt")

    def test_verify_current_rejects_non_regular_receipt_files_without_following_them(self):
        receipt = self.full_receipt()
        history = self.harness / ".sensors-log.7"
        receipt.rename(history)
        receipt.symlink_to(history)
        self.assert_verification("fail", "sensors_last:receipt")
        receipt.unlink()
        os.mkfifo(receipt)
        self.assert_verification("fail", "sensors_last:receipt")

    def test_verify_current_fails_closed_when_checkout_cannot_be_hashed(self):
        self.full_receipt()
        self.source.unlink()
        self.source.mkdir()
        self.assert_verification("fail", "sensors_last:current_checkout")

    def intercept_git_listing(self, command: str) -> None:
        git = shutil.which("git", path=self.env["PATH"])
        self.assertIsNotNone(git)
        shim = self.root / ".stubs/git"
        shim.write_text(
            '#!/bin/bash\n'
            f'for argument do [[ "$argument" != ls-files ]] || {{ {command}; break; }}; done\n'
            f'exec {shlex.quote(git)} "$@"\n'
        )
        shim.chmod(0o755)

    def test_verify_current_detects_receipt_change_during_content_scan(self):
        self.full_receipt()
        self.intercept_git_listing("printf 'changed\\n' >docs/harness/.sensors-last")
        self.assert_verification("fail", "sensors_last:receipt_consistency")

    def test_verify_current_detects_head_change_during_content_scan(self):
        self.full_receipt()
        git = shlex.quote(shutil.which("git", path=self.env["PATH"]))
        self.intercept_git_listing(f'{git} -c core.hooksPath=/dev/null -c commit.gpgSign=false commit --allow-empty -m "new head" >/dev/null')
        self.assert_verification("fail", "sensors_last:current_checkout")

    def test_verify_current_does_not_compose_with_run_modes_or_exclusions(self):
        receipt = self.full_receipt()
        full = receipt.read_bytes()
        for args in (
            ("verify-current", "full"), ("verify-current", "--json", "--json"),
            ("status", "verify-current"), ("verify-current", "--exclude-sensor", "watcher-gui"),
        ):
            with self.subTest(args=args):
                result = self.cli(*args)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertEqual(receipt.read_bytes(), full)
