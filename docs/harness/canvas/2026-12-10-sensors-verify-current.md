# Review Canvas: verify the current sensor result

Scope: the opt-in local verification in the [2026-12-10 delivery plan](../plans/2026-12-10-engram-proximas-entregas.md).
Lifecycle area: measurement and verification. An operator checking active
checkout evidence needs to distinguish a past green run from a green run on
the files currently present. Default full and historical status remain unchanged.

| Approach | Decision |
|---|---|
| Make historical `status` hash the checkout | Rejected: changes semantics and cost for existing readers. |
| Match only HEAD or search history for a green row | Rejected: HEAD misses dirty inputs; an older row can hide a later failure or partial run. |
| Validate the latest receipt and reuse its existing checkout identity function | Selected: missing/ambiguous evidence blocks; no new hash format or gate execution. |

The opt-in path has one linear content scan plus pathname sorting and bounded
receipt reads. It rechecks HEAD and the receipt around the scan, but does not
lock the worktree, observe transient file edits, cover ignored/external inputs,
or authenticate a locally writable receipt. It is not CI, independent review,
human receipt, release authority, or a claim of standard conformance.

| Risk or edge case | Evidence / threshold |
|---|---|
| A one-byte dirty edit or an empty commit invalidates the candidate | Hermetic Git tests: `verify-current` exits 1; `status --json` stays historical. |
| Partial, excluded, legacy, missing, malformed or ambiguous receipt | Every case exits 1; no history fallback, including when a previous pass exists. |
| The file is not a regular receipt, or HEAD/the receipt changes during verification | Symlink/FIFO and deterministic in-scan mutation fixtures must block. |
| Optional verification accidentally executes or mutates the gate | Stub gate and file/index snapshots prove human/JSON read-only match; incompatible CLI flags are rejected. |

Regression suite: `test_sensors_provenance.py` in the mandatory offline lane.
Local verification is distinct from validation and authorization of the final
integrated candidate. Process-critical script changes still require independent
review or human sign-off; this canvas records the local design only.
