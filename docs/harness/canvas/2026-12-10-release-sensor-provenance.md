# Review Canvas: release and local sensor provenance

- Date: 2026-12-10
- Scope: SDK publish gates, truthful SDK dry-run, and identity of local sensor results.

## Trigger

| Trigger | Evidence |
|---|---|
| SDK publication claimed an immutable release | The three `gh release view` predicates checked only tag, draft and prerelease status. |
| SDK dry-run claimed no registry request | Its preflight queried package names on PyPI/npm; builds also install dependencies. |
| A sensor timestamp and SHA of HEAD cannot identify a dirty candidate | The previous snapshot and history rows had neither revision nor worktree identity. |

## Approaches considered

| Approach | Decision | Reason |
|---|---|---|
| Treat a signed tag or a published release as immutable | Rejected | Neither signals GitHub's lock on that release's tag and assets. Require `isImmutable: true` explicitly before and after approval. |
| Promise a network-free SDK build | Rejected | Dependency installs may contact package registries; skip direct checks of the target packages, prohibit publication, and describe this boundary. |
| Use only HEAD or `git diff` for sensors | Rejected | Neither captures the full dirty worktree, including untracked inputs; `git diff` may transform bytes or omit binary contents. |
| Hash actual tracked/nonignored worktree inputs at both endpoints | Accepted | Ties local evidence to observed content without modifying the index; a permanent drift or failed final capture invalidates the result. |

## Complexity and limits

Two linear reads of the tracked/nonignored bytes plus filename sorting. Space is linear in
the number of paths, plus a bounded chunk for a file. Ignored data, external dependencies,
and intermediate changes reverted before the final capture are outside this evidence.
This is local diagnostics, not a trusted receipt or authorization to publish.

## Edge cases and breakage risk

| Edge case | Verification |
|---|---|
| Mutable, missing or wrongly typed immutability; draft, prerelease, wrong tag | Fake GitHub responses through the real `jq` predicates in all three SDK gates. |
| Dry-run would reach direct registry verification | Workflow test asserts publish-only condition; dependencies may still be downloaded. |
| HEAD or worktree changes while gate commands pass | Hermetic Git + stub gate commands: total result becomes fail with before/after metadata. |
| Receipt, history rotation, and baseline outputs change | Ensure a stable run keeps the same worktree digest before and after. |
| Old or uncomputable provenance | Old snapshots report a warning without fabricating metadata; unavailable final identity fails the run. |

## Decision

Proceed with a local candidate. Independent review and human receipt remain separate.
No GitHub setting, release, registry package or signer authorization is changed by
these checks. Core release workflow behavior is not in scope here.
