# Review Canvas: w2-onnx-tokenizers-remediation

Date: 2026-11-29
Owner: owner-selected Wave 2 (`W2-ONNX`) (`fix/remove-paste-tokenizers` over `origin/main` `5f9d2d53`)
Scope: Execute Wave 2 (`W2-ONNX`) of `docs/harness/plans/2026-11-19-rustsec-2026-12-31-remediation-plan.md` by upgrading optional `tokenizers` `0.23.1` -> `1.0.0-rc.5` (pure-Rust features, dropping C `onig`/`onig_sys`, `paste`, and `macro_rules_attribute`) in `src/embedding/onnx.rs`, emptying `.cargo/audit.toml` (`ignore = []`), retiring `RUSTSEC-2024-0436` from `docs/security/advisory-exceptions.toml` (`2 -> 1` governed record), and adding a fail-closed `Cargo.lock` guard for `paste` in `scripts/check-security-exceptions.py`.

## Trigger

| Trigger | Evidence |
|---|---|
| `RUSTSEC-2024-0436` (`paste 1.0.15` unmaintained proc-macro) was the last global ignore in `.cargo/audit.toml`, carried in `Cargo.lock` solely via optional `tokenizers 0.23.1` and `macro_rules_attribute 0.2.2`, expiring `2026-12-31` | `Cargo.toml`, `Cargo.lock`, `.cargo/audit.toml`, `docs/security/advisory-exceptions.toml` |
| `tokenizers 0.23.1` with `features = ["onig"]` also compiled the native C Oniguruma regex library (`onig_sys`) in `local-embeddings` builds | `Cargo.toml`, `Cargo.lock` |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Renew `RUSTSEC-2024-0436` vs upgrade optional `tokenizers` `0.23 -> 1.0.0-rc.5` (`default-features = false`, pure-Rust `normalizers`, `bpe`, `unigram`, `wordpiece`, `wordlevel`, `unicode-scripts`, `regex`) | Accepted (`tokenizers 1.0.0-rc.5`) | `GATES.md` forbids renewing an advisory when an upstream upgrade eliminates it; `tokenizers 1.0.0-rc.5` matches our pinned RC policy on `ort = "2.0.0-rc.12"` in the same optional `onnx-embed` feature, drops `paste`, `macro_rules_attribute`, and C `onig_sys`, and empties `.cargo/audit.toml` |
| Call `tokenizers::from_json_file` directly vs run `tokenizers::canonicalize_file` -> `tokenizers::from_json` in `load_tokenizer` | Accepted (`canonicalize_file` -> `from_json`) | `tk-serialize::from_json_file` only reads canonical `"version": "2.0"` configs, whereas existing HuggingFace Hub models (including `sentence-transformers/all-MiniLM-L6-v2` in `REGISTRY[0]`) ship `"version": "1.0"` `tokenizer.json` files; `canonicalize_file` upgrades `"1.0"` configs in memory and passes `"2.0"` configs through |
| Enable `parallelism` feature on `tokenizers` vs keep `default-features = false` serial encoding | Accepted (serial encoding, no `parallelism` feature) | `OnnxEmbedder::encode` tokenizes single strings sequentially; avoiding `parallelism` prevents spawning an implicit Rayon pool inside tokenization calls |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| Tokenizer load (`load_tokenizer`, once at `OnnxEmbedder::new`) | `O(|tokenizer.json|)` | `O(|vocab|)` | Runs once per `OnnxEmbedder` construction; `canonicalize_file` + `from_json` parses `tokenizer.json` from local model cache |
| Text tokenization (`encode_with_tokenizer`, per `embed` call) | `O(|text|)` | `O(min(tokens, max_length))` | `EncodeOptions::default()` preserves `[CLS]`/`[SEP]` post-processing and configured padding/truncation; lazy `None` `attention_mask`/`type_ids` expand deterministically to `1`s and `0`s before `max_length` truncation |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Legacy `"version": "1.0"` BERT WordPiece `tokenizer.json` (same pipeline shape as `all-MiniLM-L6-v2`: `BertNormalizer`, `BertPreTokenizer`, `WordPiece`, `TemplateProcessing` `[CLS]`/`[SEP]`) | `test_encode_with_bert_wordpiece_tokenizer_json` verifies exact `ids`, `attention_mask` (`1`s), and `token_type_ids` (`0`s) |
| Configured fixed padding in `tokenizer.json` (`"padding": {"strategy": {"Fixed": 7}, ...}`, matching `all-MiniLM-L6-v2`'s `Fixed(128)` config) | `test_encode_with_padded_bert_tokenizer_preserves_zero_attention_mask` verifies padded tokens receive `attention_mask = 0` so `mean_pool` ignores them |
| Over-length input exceeding `OnnxConfig.max_length` | `test_encode_with_tokenizer_truncates_to_max_length` verifies `ids`, `attention_mask`, and `token_type_ids` truncate in lockstep |
| Regex `Split` pre-tokenizer (`{"Regex": "\\s+"}`) + legacy `"a b"` BPE merges without C `onig` | `test_encode_with_regex_split_bpe_tokenizer_json` verifies pure-Rust `fancy-regex` + `canonicalize_file` merge upgrade |
| Malformed `tokenizer.json` on disk | `test_load_tokenizer_rejects_malformed_json` verifies `EngramError::Config("Failed to load tokenizer from ...")` |
| `paste` accidentally re-entering `Cargo.lock` after retiring `RUSTSEC-2024-0436` | `PASTE_ADVISORY` check in `scripts/check-security-exceptions.py` + `test_reintroduced_paste_without_governed_record_is_rejected` fail closed |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Public Rust API drift (`19908`-line baseline) | High | Keep `Tokenizer` private inside `OnnxEmbedder` (`src/embedding/onnx.rs`) | `python3 scripts/check-advertised-contracts.py --inventory docs/contracts/advertised-surfaces.toml` (`PASS`, `19908` lines) |
| Transitive crate advisories, license violations, or banned crates from `tokenizers 1.0.0-rc.5` | Medium | Verify full workspace lockfile with empty `.cargo/audit.toml` (`ignore = []`) and `cargo deny` (`advisories`, `bans`, `licenses`, `sources`); note transitive informational `fxhash 0.2.1` (`RUSTSEC-2025-0057`) in `advisory-exceptions.toml` | `cargo audit`, `cargo deny check advisories bans licenses sources`, `check-security-exceptions.py` (`PASS`, `1` governed record) |

## Decision

Proceed / split / block: **Proceed** (run full `sensors.sh`, `--all-features` clippy, `local-embeddings` tests, and independent read-only post-review, open PR `#286`, verify 27/27 CI checks green, and merge into `main` per owner selection `1`).
