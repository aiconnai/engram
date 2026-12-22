# Review Canvas: search-sdk-fixes

Date: 2026-12-21
Owner: Codex
Scope: Align search ranking, paging, embedding fallback, vector selection and SDK calls.

## Trigger

| Trigger | Evidence |
|---|---|
| Cross-layer behavior | MCP search, vector scans, public SDK arguments and results change together. |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Rank a bounded head and preserve remaining hits | Accepted | Retain deep results while bounding heuristic work. |
| Load all matching memories and tags before ranking | Rejected | Reads content and tags for discarded vectors. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| Exact vector selection | O(n d + n log k) for n vectors of dimension d | O(k) ranked entries plus hydrated hits | Batch final reads in one snapshot. |
| First search pages | Larger candidate set for small requests | At least 200 candidates requested for positive limits | Latency impact needs measurement. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Embedding outage and recovery | Check retry and degraded explanation in MCP tests. |
| Concurrent vector rewrite and filtered index | Exercise snapshot consistency and exact fallback. |
| Scope limit zero and garden preview | Assert payloads and result counts in SDK and protocol tests. |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Score scale changes | Fixed client thresholds may need tuning | Retain original score in explanations | Compare quality with and without reranking. |
| Deep pages | Ordering can shift past hit 200 | Document the window | Exercise offsets beyond the rerank cap. |

## Decision

Proceed to review. Require a passing independent review and CI before publication.

## Selective HNSW fallback

The regression fixture has 4,109 vectors and five eligible IDs. Only one is among the first 4,096 candidates. SQL tracing with cosine and Euclidean distance showed three content reads and three tag reads at depth 400 (the hybrid candidate depth for a small page), and six of each at depth five. Deferring hydration until the final round reduced both counts to one at either depth, with the same hits as exact scoring. The extra candidate scoring and exact scan still cost time. This measures SQL statements, not end-to-end latency.

A separate local debug run timed the vector stage of the same in-memory fixture at depth 400 using cosine distance, two-dimensional vectors, two warmups and 31 measured searches per path. Each search returned the same five IDs. Exact search alone took 130 µs median and 215 µs p95. HNSW followed by exact fallback took 30,998 µs median and 39,479 µs p95. The machine was also running CI. These timings compare paths on the candidate, not historical releases or production workloads. The index is opt-in. Evaluate routing highly selective filters directly to exact search before enabling it for this workload.
