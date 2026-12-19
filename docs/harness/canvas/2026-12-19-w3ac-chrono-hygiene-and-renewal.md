# Review Canvas: w3ac-chrono-hygiene-and-renewal

Date: 2026-12-19
Owner: owner-selected Wave 3 (`W3A+W3C`) (`fix/w3ac-chrono-hygiene-and-renewal` over `origin/main` `2cda17b1`)
Scope: Execute the `v0.24.1`-compatible portion of Wave 3 from `docs/harness/plans/2026-11-19-rustsec-2026-12-31-remediation-plan.md`: trim `chrono` default features (`oldtime`, `wasmbind`/`wasm-bindgen`/`js-sys`) in `Cargo.toml` and `crates/engram-types/Cargo.toml`, drop the unused `chrono` feature from optional `duckdb`, sync `fuzz/Cargo.lock`, and renew the governed `RUSTSEC-2026-0543` exception within the 90-day policy window (`as_of = 2026-12-19`, `expires = 2027-03-19`).

## Trigger

| Trigger | Evidence |
|---|---|
| `RUSTSEC-2026-0543` (`chrono 0.4.43` unmaintained, `patched = []` through `0.4.46`) was scheduled to expire `2026-12-31`, which would block `Security exception policy` and `Security Gate` (transitively `Test (ubuntu-latest)`) on `2027-01-01` | `docs/security/advisory-exceptions.toml`, `deny.toml`, `.github/workflows/ci.yml` |
| `chrono` default features pulled `oldtime` and `wasmbind` (`wasm-bindgen`/`js-sys`), and optional `duckdb` enabled its `chrono` feature despite `src/graph/duckdb_graph/` using only `String`/`&str` timestamps | `Cargo.toml`, `crates/engram-types/Cargo.toml`, `cargo tree --workspace --all-features --locked -e features -i chrono` |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| `W3A+W3C` feature trimming + governed 90-day renewal (`as_of = 2026-12-19`, `expires = 2027-03-19`), deferring `jiff` addition and `W3B` migration to `v0.25.0` | Accepted | Zero public Rust API break (`19908` baseline lines unchanged), keeps `v0.24.1` lean with no unused new dependency, removes dead feature edges from both lockfiles, and satisfies `GATES.md` because `RUSTSEC-2026-0543` has `patched = []` |
| Add `jiff` + timestamp oracle module now (`W3A` full) | Deferred to `W3B` (`v0.25.0`) | Adding a new dependency before its callers migrate expands audit surface without reducing `RUSTSEC-2026-0543` exposure |
| Execute `W3B` (`chrono -> jiff` across 196 `.rs` files) now | Deferred to `v0.25.0` | Breaking semver-minor Rust API change; even after removing direct `chrono`, `duckdb` (`1.20001.0` on crates.io; `1.10506.1` locked) -> `arrow-array` (`60.2.0` / `58.4.1`) still holds a mandatory (`optional = false`) dependency on `chrono ^0.4.40` |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| Timestamp parsing/formatting (`chrono` `std`, `clock`, `serde`) | Unchanged (`O(1)`) | Unchanged | Only `oldtime` and `wasmbind` default features were removed; runtime UTC/local clock and RFC3339 serde paths remain enabled |
| Optional `duckdb-graph` queries (`src/graph/duckdb_graph/`) | Unchanged | Unchanged | `duckdb-graph` reads only `TEXT`-declared columns (`VARCHAR`) as `&str`/`String` and never imports `chrono` types; note that `duckdb/chrono` also gates `DATE`/`TIME`/`TIMESTAMP` arms in `impl FromSql for String`, so future non-`TEXT` temporal columns would need explicit handling |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Hidden reliance on `chrono`'s `oldtime` or `wasmbind` features anywhere in workspace, `engram-wasm`, or `fuzz` | `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo check --manifest-path fuzz/Cargo.toml`, `cargo tree --workspace --all-features --locked -e features -i chrono`, and full `sensors.sh` (including WASM checks) |
| Hidden reliance on `duckdb`'s `chrono` feature in `duckdb-graph` integration tests | `cargo test --locked --no-default-features --features duckdb-graph --test duckdb_graph_tests` |
| Governance expiry horizon boundary (`<= 90` days from `as_of`) and `Cargo.lock` / `fuzz/Cargo.lock` parity | `scripts/check-security-exceptions.py` (plus `--self-test-expired` and `--self-test-missing-owner`), `scripts/test_check_security_exceptions.py` (`13/13 OK`), `cargo audit` (root + `fuzz/Cargo.lock`), and `cargo deny check advisories bans licenses sources` |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Public Rust API drift (`19908`-line baseline) | High | Keep all `chrono::DateTime<Utc>` types and serde derives intact | `scripts/check-advertised-contracts.py --inventory docs/contracts/advertised-surfaces.toml` (`PASS`, `19908` lines) |
| Unintended lockfile churn or new advisory waivers | Medium | Verify `git diff Cargo.lock` and `git diff fuzz/Cargo.lock` drop only `chrono -> js-sys`, `chrono -> wasm-bindgen`, and `duckdb -> chrono` edges; keep `.cargo/audit.toml` `ignore = []` and `deny.toml` `ignore = ["RUSTSEC-2026-0543"]` | `cargo audit --no-fetch` (root + fuzz), `cargo deny check --disable-fetch advisories bans licenses sources`, `git diff Cargo.lock fuzz/Cargo.lock` |
| Governance record out of sync with live `advisory-db` | Low | Pin observed `2026-12-19` commit `5b2b7853b76ff541d8c5af72de0f8b919abed179` (`1662` advisories) and verified `dependency_path` entries | `check-security-exceptions.py` (`PASS (1 governed records)`) |

## Decision

Proceed / split / block: **Proceed** (run full `sensors.sh`, `duckdb-graph` tests, `--all-features` clippy, and independent read-only post-review; open PR against `main` and stop before merge per owner instruction).
