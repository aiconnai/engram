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

## Revisão de 2026-12-22 no PR #294

A janela compartilhada evita que a fusão altere a ordem entre páginas. Manter a janela custa até 200 resultados por entrada de cache. A reutilização semântica fica restrita à primeira página e as demais usam a consulta exata, inclusive em deslocamentos sobrepostos. Expiração ou invalidação pode iniciar outra ordenação.

Para reduzir o custo da janela, carregar tags e políticas em lotes, reutilizar candidatos na fusão e evitar rodadas de HNSW quando faltam registros elegíveis. A contagem limitada ainda tem custo em filtros sem índice. Comparar com a709ded5 usando Criterion search e chamadas MCP sem cache em duas partições de 300 e 4.700 registros. Validar ranking curto, cauda, nomes com pontuação, CJK, contratos dos SDKs e limites de escopo.

## Segunda revisão do PR #294

O parecer sobre b87f0ffe apontou o tamanho das listagens em cache, a seletividade dos filtros vetoriais, a renovação do TTL, o efeito do feedback negativo, nomes em caminhos como .github/workflows, a escala de dois scores próximos e a falta de registro da correção do DuckDB.

### Travessia recursiva no DuckDB

Na validação anterior com todos os recursos, a consulta recursiva sobre a tabela SQLite anexada falhou em quatro testes unitários de conexão e vizinhança e no teste de integração test_path_finding_end_to_end. O DuckDB 1.5.6 retornou erro 1 sem informação adicional. Uma reprodução com as bibliotecas do Engram isolou o otimizador common_subplan ao desativar uma otimização por vez. A mesma consulta passou com common_subplan desativado.

O commit b87f0ffe restringiu o ajuste à conexão privada criada em src/graph/duckdb_graph/lifecycle.rs. Os 14 testes unitários e seis de integração do grafo passaram com as consultas originais. Ao atualizar o DuckDB, reavaliar o ajuste executando cargo test --profile ci --all-features --lib graph::duckdb_graph e cargo test --profile ci --all-features --test duckdb_graph_tests com e sem a configuração. Verificar em especial escopo e validade temporal nos saltos intermediários.
