# Review Canvas: w1-pdf-and-ed25519-remediation

Date: 2026-11-29
Owner: owner-selected Wave 1 (`W1-PDF`) + Option 1 crypto remediation (`fix/remove-ttf-parser-pdf` over `origin/main` `8ddc788a`)
Scope: Execute Wave 1 (`W1-PDF`) of `docs/harness/plans/2026-11-19-rustsec-2026-12-31-remediation-plan.md` by upgrading `lopdf` `0.42.0` -> `0.47.0` (`default-features = false`), removing `pdf-extract` and `ttf-parser` (`0.25.1`), retiring `RUSTSEC-2026-0192` from `docs/security/advisory-exceptions.toml` (`3 -> 2` governed records) with a fail-closed `Cargo.lock` check in `scripts/check-security-exceptions.py`, and upgrading optional `ed25519-dalek` `2.1` -> `3.0.0` (`curve25519-dalek` `4.1.3` -> `5.1.0`) to close the newly published `RUSTSEC-2026-0620` advisory.

## Trigger

| Trigger | Evidence |
|---|---|
| `RUSTSEC-2026-0192` (`ttf-parser 0.25.1` unmaintained) was carried in `Cargo.lock` via `pdf-extract 0.12.0` / `lopdf 0.42.0` and expired `2026-12-31` | `Cargo.toml`, `Cargo.lock`, `docs/security/advisory-exceptions.toml` |
| `RUSTSEC-2026-0620` (`curve25519-dalek < 5.1.0` AVX-512 scalar multiplication bug) entered `RustSec/advisory-db` (`ab9242e`, `2026-11-29`), blocking `cargo audit` and `cargo deny` via `ed25519-dalek 2.2.0` | `Cargo.lock`, `src/snapshot/crypto.rs`, `src/attestation/chain.rs` |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Renew `RUSTSEC-2026-0192` vs upgrade `lopdf` `0.42 -> 0.47`, drop `pdf-extract`, and call `Document::extract_text(&[*page_number])` with explicit `/MediaBox` validation | Accepted (`lopdf 0.47` + drop `pdf-extract`) | `GATES.md` forbids renewing an advisory when an upstream upgrade eliminates it; `lopdf 0.47` dropped `ttf-parser` completely and removes 8 font/PostScript parser crates while preserving `BoundedPdfText`, `catch_unwind`, and `engram-pdf-worker` |
| Suppress `RUSTSEC-2026-0620` with an exception vs upgrade `ed25519-dalek` `2.1 -> 3.0.0` (`features = ["zeroize"]`, `curve25519-dalek 5.1.0`) | Accepted (`ed25519-dalek 3.0.0`) | `ed25519-dalek` is internal to `snapshot` and `attestation` (zero public Rust API change), preserves RFC 8032 32-byte keys / 64-byte signatures and `ZeroizeOnDrop` on `SigningKey`, and resolves `RUSTSEC-2026-0620` cleanly |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| PDF page extraction (`extract_pdf_sections_inner`) | `O(P * (D + B_p))` where `P <= 200` pages, `D <= 64` `/Parent` hops, `B_p` page stream size | `O(T)` bounded by `max_text_bytes = 2 MiB` and `engram-pdf-worker` `512 MiB` hard ceiling | Replaces `pdf_extract::output_doc_page` with `lopdf::Document::extract_text(&[page_number])` + bounded `validate_pdf_page_media_box` |
| Ed25519 sign/verify (`snapshot::crypto`, `attestation::chain`) | `O(|msg|)` unchanged | `O(1)` stack key material zeroized on drop | Same deterministic Ed25519 operations via `ed25519-dalek 3.0.0` |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Malformed PDF page missing `/MediaBox` (`missing-mediabox.pdf` with `/XediaBox`) | `pdf_malformed_page_data_returns_error_without_unwinding` returns `EngramError::InvalidInput("...malformed page data")` without unwinding |
| Valid multi-page PDF inheriting `/MediaBox` from parent `/Pages` node and containing a blank page | `pdf_inherited_mediabox_and_blank_page_preserve_page_numbers` verifies `Page 2` metadata (`page == Some(2)`) and content extraction |
| Adversarial cyclic `/Parent` chain (`3 -> 7 -> 3`) or indirect `/MediaBox` reference loop | `validate_pdf_page_media_box` bounds `/Parent` depth (`<= 64`) with `visited: HashSet<ObjectId>` and reference hops (`<= 8`); verified by `pdf_cyclic_parent_without_mediabox_returns_error_without_hanging` |
| PDF `/FlateDecode` decompression bomb (`compression-bomb.pdf`, `300 MiB` inflated) across Linux worker and macOS unit suites | `DEFAULT_MAX_PDF_STREAM_BYTES = 64 MiB` via `LoadOptions::with_max_decompressed_size` and `extract_text_with_limit` aborts stream inflation deterministically; verified on macOS/Linux by `pdf_compression_bomb_fixture_is_rejected_before_unbounded_inflation` and `tests/pdf_worker.rs` (`WorkerResponse.error` or hard-limit exit) |
| `ttf-parser` accidentally re-introduced into `Cargo.lock` in a future dependency bump after `RUSTSEC-2026-0192` record removal | `locked_crates` in `scripts/check-security-exceptions.py` fails closed; verified by `test_reintroduced_ttf_parser_without_governed_record_is_rejected` |
| Ed25519 signature compatibility and secret-key zeroization across `ed25519-dalek` `2.x -> 3.0` | `test_ed25519_rfc8032_test_vector_1_and_zeroize_contract` verifies RFC 8032 §7.1 TEST 1 byte-for-byte + compile-time `zeroize::ZeroizeOnDrop` bound on `ed25519_dalek::SigningKey` |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Public Rust API drift (`19908`-line baseline) | High | Keep all new PDF helpers private in `document_ingest.rs` and `ed25519_dalek` internal to `snapshot`/`attestation` functions | `python3 scripts/check-advertised-contracts.py --inventory docs/contracts/advertised-surfaces.toml` (`PASS`, `19908` lines) |
| Existing signed snapshots or attestation records failing verification after `ed25519-dalek 3.0` upgrade | High | Ed25519 (RFC 8032) deterministic signatures over raw `[u8; 32]` seeds and `[u8; 64]` signatures are bit-identical | RFC 8032 §7.1 golden test + `snapshot`, `attestation`, and `tests/snapshot_attestation.rs` suites |
| `engram-pdf-worker` packaging or resource-limit regression | High | Leave `src/bin/pdf_worker.rs`, `src/intelligence/pdf_worker/`, and release packaging contracts untouched | `test_check_pdf_worker_packaging.py` (`18/18 OK`), `pdf_worker` unit & integration tests, CI Linux worker tests |

## Decision

Proceed / split / block: **Proceed** (run full `sensors.sh`, `--all-features` clippy/tests, and independent read-only post-review, open PR `#285`, verify 27/27 CI checks green, and merge into `main` per owner selection `1`).
