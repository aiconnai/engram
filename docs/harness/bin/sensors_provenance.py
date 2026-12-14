#!/usr/bin/env python3
"""Content identity for local sensor results; not an operator attestation."""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
import sys
from datetime import datetime, timezone
from pathlib import Path

from harness_git import GitError, git


RECEIPT_PATH = "docs/harness/.sensors-last"
RECEIPT_LIMIT = 4096
REQUIRED_FIELDS = {
    "status", "ci_status", "doctor_status", "mode", "timestamp", "duration_sec", "ci", "ci_features",
    "provenance_status", "head_before", "head_after", "worktree_sha256_before", "worktree_sha256_after",
}
EXCLUSION_FIELDS = {"excluded", "excluded_sensor", "excluded_known_issue", "excluded_reason"}


def snapshot(root: Path) -> tuple[str, str]:
    head = git(root, ["rev-parse", "--verify", "HEAD^{commit}"]).strip().decode("ascii")
    paths = git(root, ["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
    digest = hashlib.sha256(b"engram-sensors-worktree-v1\0")
    for name in sorted(set(paths.split(b"\0")) - {b""}):
        if re.fullmatch(rb"docs/harness/\.(?:sensors-last|sensors-log(?:\.[0-9]+)?|baseline-last)", name):
            continue
        path = os.path.join(os.fsencode(root), name)
        content = hashlib.sha256()
        try:
            mode = os.lstat(path).st_mode
        except FileNotFoundError:
            kind = b"absent"
        else:
            if stat.S_ISLNK(mode):
                kind = b"symlink"
                content.update(os.readlink(path))
            elif stat.S_ISREG(mode):
                kind = b"executable" if mode & stat.S_IXUSR else b"file"
                with open(path, "rb") as source:
                    while chunk := source.read(1024 * 1024):
                        content.update(chunk)
            else:
                raise ValueError(f"unsupported worktree entry: {name!r}")
        digest.update(name + b"\0" + kind + b"\0" + content.digest())
    return head, digest.hexdigest()


def read_receipt(root: Path) -> bytes:
    # A receipt is a small regular file, not an indirection or a stream.
    fd = os.open(root / RECEIPT_PATH, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        if not stat.S_ISREG(os.fstat(file.fileno()).st_mode):
            raise ValueError("receipt must be a regular file")
        result = file.read(RECEIPT_LIMIT + 1)
    if len(result) > RECEIPT_LIMIT:
        raise ValueError("receipt exceeds its size limit")
    return result


def canonical_features(root: Path) -> str:
    policy = root / "scripts/ci-required-features.env"
    if policy.is_symlink() or not policy.is_file():
        raise ValueError("missing canonical CI_REQUIRED_FEATURES policy")
    match = re.fullmatch(rb"CI_REQUIRED_FEATURES=([A-Za-z0-9_-]+(?:,[A-Za-z0-9_-]+)*)\n?", policy.read_bytes())
    if not match:
        raise ValueError("invalid canonical CI_REQUIRED_FEATURES policy")
    return match[1].decode("ascii")


def receipt_identity(raw: bytes, root: Path) -> tuple[str, str]:
    fields: dict[str, str] = {}
    if not raw.endswith(b"\n"):
        raise ValueError("receipt does not end with a complete line")
    for line in raw[:-1].split(b"\n"):
        if not re.fullmatch(rb"[a-z][a-z0-9_]*=[ -~]*", line):
            raise ValueError("receipt has a malformed field")
        key, value = line.decode("ascii").split("=", 1)
        if key in fields:
            raise ValueError("receipt has duplicate fields")
        fields[key] = value
    if EXCLUSION_FIELDS.intersection(fields) or "pass_with_exclusion" in (fields.get("status"), fields.get("ci_status")):
        raise ValueError("receipt records an exclusion")
    if fields.keys() != REQUIRED_FIELDS:
        raise ValueError("receipt is incomplete, legacy, or has unexpected fields")
    if fields["mode"] != "full" or any(fields[key] != "pass" for key in ("status", "ci_status", "doctor_status")):
        raise ValueError("receipt is not a clean full pass")
    if fields["ci_features"] != canonical_features(root):
        raise ValueError("receipt does not match canonical CI_REQUIRED_FEATURES")
    if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z", fields["timestamp"]):
        raise ValueError("receipt has an invalid UTC timestamp")
    try:
        datetime.strptime(fields["timestamp"], "%Y-%m-%dT%H:%M:%SZ")
    except ValueError:
        raise ValueError("receipt has an invalid UTC timestamp") from None
    if not re.fullmatch(r"[0-9]+", fields["duration_sec"]) or not fields["ci"].strip():
        raise ValueError("receipt has an invalid duration or missing command label")

    before = (fields["head_before"], fields["worktree_sha256_before"])
    after = (fields["head_after"], fields["worktree_sha256_after"])
    if (
        fields["provenance_status"] != "stable"
        or before != after
        or not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", before[0])
        or not re.fullmatch(r"[0-9a-f]{64}", before[1])
    ):
        raise ValueError("receipt does not have stable, valid start and end provenance")
    return after


def verification_checks(root: Path) -> list[dict[str, str]]:
    checks = []

    def record(name: str, status: str, message: str) -> list[dict[str, str]]:
        checks.append({"id": f"sensors_last:{name}", "status": status, "message": message, "path": RECEIPT_PATH})
        return checks

    try:
        raw = read_receipt(root)
        expected = receipt_identity(raw, root)
    except OSError:
        return record("receipt", "fail", "latest sensor receipt is missing or unreadable")
    except ValueError as error:
        return record("receipt", "fail", str(error))
    record("receipt", "pass", "latest receipt records a clean full run with stable provenance")

    try:
        current = snapshot(root)
        # Reject a revision change during the content scan, even with identical worktree bytes.
        final_head = git(root, ["rev-parse", "--verify", "HEAD^{commit}"]).strip().decode("ascii")
    except (GitError, OSError, ValueError):
        return record("current_checkout", "fail", "cannot capture current checkout provenance")
    if current != expected or current[0] != final_head:
        return record("current_checkout", "fail", "current HEAD or worktree digest does not match the receipt")
    try:
        if read_receipt(root) == raw:
            return record("current_checkout", "pass", "current HEAD and worktree digest match the receipt")
    except (OSError, ValueError):
        pass
    return record("receipt_consistency", "fail", "latest sensor receipt changed or became unreadable during verification")


def verify_current(root: Path, *, json_mode: bool) -> int:
    checks = verification_checks(root)
    failures = [item["message"] for item in checks if item["status"] == "fail"]
    exit_code = 1 if failures else 0
    status = "fail" if failures else "pass"
    summary = checks[-1]["message"]
    if json_mode:
        print(json.dumps({
            "schema_version": "harness-json-v1",
            "tool": "sensors",
            "mode": "verify-current",
            "status": status,
            "exit_code": exit_code,
            "timestamp": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "summary": summary,
            "warnings": [],
            "failures": failures,
            "checks": checks,
            "artifacts": [],
        }, separators=(",", ":")))
    else:
        print(f"{status.upper()}: {summary}")
    return exit_code


if __name__ == "__main__":
    if sys.argv[2:] in (["verify-current"], ["verify-current", "--json"]):
        sys.exit(verify_current(Path(sys.argv[1]), json_mode=sys.argv[-1] == "--json"))
    try:
        if sys.argv[2:] == ["features"]:
            print(canonical_features(Path(sys.argv[1])))
        else:
            print(*snapshot(Path(sys.argv[1])))
    except (GitError, OSError, ValueError) as error:
        sys.exit(f"ERROR: unable to capture sensors provenance: {error}")
