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

The first row covers ranking only. Selecting rows also has a cost, described under [Complexity](#complexity).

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

## Revisão de 3f4f3b58

**D. Feedback negativo.** A remoção e o registro da rejeição ocorrem sob o mesmo lock da adoção. O bloqueio acompanha a validade da listagem rejeitada para aquela consulta e aqueles filtros, inclusive se o tamanho da página mudar. Uma busca calculada para a própria consulta continua válida. Limpar o cache inteiro apaga os bloqueios. O registro mantém até 1.024 chaves separadas do orçamento dos resultados e, quando lotado, substitui a que venceria primeiro.

**E. Nomes pontuados.** A busca distingue o token .NET de net nos dois sentidos. A exceção se restringe ao nome isolado. .github/workflows e .env ainda reconhecem GitHub e env. O ponto dentro de ASP.NET continua separando palavras.

**F. Comparação quantitativa.** Rodar o teste def_ranking_quality de tests/retrieval_quality.rs com --nocapture em duas cópias idênticas. Na cópia de controle, substituir apenas normalize_scores de src/search/rerank.rs pela função de b87f0ffe. Cada conjunto é medido duas vezes por modo com o reranqueamento heurístico ativo, sem cache e com extração de entidades. Conferir os hashes dos conjuntos e os IDs brutos por consulta. As métricas abaixo são médias por consulta em dados sintéticos e não estimam a qualidade em produção.

| Conjunto e modo | Consultas | MRR@10 antes → depois | nDCG@10 antes → depois | Recall@10 antes → depois |
|---|---:|---:|---:|---:|
| Representativo, lexical e híbrido separadamente | 6 por modo | 1 → 1 | 1 → 1 | 1 → 1 |
| Candidato, lexical | 49 | 0,87755 → 0,87755 | 0,87152 → 0,87152 | 0,85714 → 0,85714 |
| Candidato, híbrido TF-IDF | 49 | 0,93367 → 0,95190 | 0,93495 → 0,95338 | 0,94898 → 0,96939 |

Na busca híbrida do conjunto candidato, 44 consultas tinham pelo menos três resultados. A lista dos dez primeiros mudou em 13 consultas. Só q-pt-para-backup mudou o primeiro colocado, de cl-senha para cl-backup. Todo o ganho de recall veio de q-en-typo-backup. Excluindo esse caso, o único com mudança no conjunto de IDs com bônus de entidade entre os dez primeiros, o nDCG@10 nas outras 48 consultas passou de 0,95443 para 0,96629.

O peso efetivo do bônus de entidade pode mudar a ordem. Com scores de 0,80, 0,70 e 0,40 e bônus de 0,08 só para o segundo, a diferença final entre primeiro e segundo passa de +0,070 para −0,005. A razão preserva diferenças pequenas e permite essa inversão. Manter a normalização atual, acompanhando a relevância em conjuntos maiores com rótulos humanos.

### Feedback após invalidação em be0805ad

Uma escrita pode remover a cópia exibida antes de o usuário avaliá-la. Guardar apenas os identificadores derivados da consulta, do workspace e dos filtros e o instante de criação da origem. O feedback não identifica uma exibição específica, então a rejeição cobre as variantes adotadas ainda válidas mesmo se já houver uma resposta própria. A limpeza de expiradas e a poda descartam resultados. Apenas a limpeza global explícita reinicia os dois históricos.

Cada histórico comporta 1.024 registros compartilhados entre workspaces. Ao atingir o limite, percorrer os registros para remover o primeiro a expirar. Sob pressão, o usuário pode perder a proteção antes do prazo. Nenhum desses registros armazena o texto, o vetor ou a lista de resultados.

Repetir a escrita antes do feedback e a limpeza em outro workspace depois dele com similaridades 0,97 e 1,0. Recarregar a origem para verificar a rejeição. Em E, verificar nomes e aliases de .NET Core, .NET Foundation e ASP.NET. Em F, comparar as listas ordenadas e as métricas das mesmas consultas sintéticas sem alterar o cálculo.

### Validade restante e limpeza periódica

Com 1.024 chaves, comparar a origem da nova chave com a origem mais antiga já armazenada. Feedback tardio sobre uma listagem que expira antes das demais não deve remover uma proteção mais duradoura. Manter o maior prazo entre variantes de uma mesma chave, sem renovar a validade a partir do feedback. A seleção no limite continua linear no tamanho do histórico.

Exercitar um ciclo de limpeza sem esperar pelo temporizador. Se houver exclusões, verificar que a listagem sai e a rejeição permanece. No teste concorrente, garantir que a cópia adotada desapareça antes do feedback e verificar que a rejeição ainda impede a readopção.

### Desempate e concorrência após a16943ec

Adoções da mesma origem têm o mesmo vencimento. Ao atingir o limite, comparar primeiro a validade e depois a ordem de registro. O valor da chave não deve decidir a expulsão. Verificar inserções consecutivas com chaves em ordem inversa e medir os dois históricos cheios com vencimentos distintos e empatados.

A limpeza periódica deve continuar funcionando com o índice vetorial desativado. Uma falha na transação não deve invalidar as listagens. Exercitar o agendamento e o encerramento da tarefa. Separar o teste em que a invalidação precede obrigatoriamente o feedback daquele em que novas adoções da mesma consulta disputam o acesso ao cache. Verificar a rejeição com uma origem disponível ao final.

### Verificação de I1–I3

Depois da primeira adoção, invalidar o cache, repor a origem e liberar os participantes da disputa com o feedback. Exigir uma tentativa de cada participante na nova fase. Verificar que a espera longa recebe o sinal de encerramento e retorna normalmente. A ausência de escritor ativo, isoladamente, também ocorre quando a thread falha.

Na cópia de teste, suprimir a participação após a invalidação e injetar pânico na thread de limpeza durante o cenário de espera longa. Cada alteração deve fazer falhar o teste correspondente. Na preparação dos testes de expiração, usar o mesmo comando parametrizado e conferir que apenas uma linha foi alterada.

## vector-scan-equivalence

The exact scan ranks eligible vectors from one SQLite snapshot and uses scan order to break score ties. PR #296 first replaced the scalar subquery of `6ec3d717` with a join. Review found that the join could change the order of ties (J1) and scan the whole vector table for each memory (J2). The scan goes back to the `6ec3d717` query. The PR keeps four changes in how rows are read. Each blob is borrowed while its row is valid, the vector and ID column positions are resolved once per scan, one `Vec<f32>` is reused for decoding, and the decoder fills it with `extend` instead of one `push` per value.

### Risks

| Risk | Trigger | Effect | Mitigation | Test |
|---|---|---|---|---|
| J1. Tie order changes | After `ANALYZE` on 1,500 memories with equal vectors, the join read `idx_memories_workspace_created` while the subquery read `idx_memories_workspace_scope`. | The same 60 memories were eligible, but the first ID changed from 154 to 189 in semantic and hybrid search. | Restore the scalar subquery and its filters. | `ties_follow_the_scalar_scan_before_and_after_analyze` compares both strategies and several pages with the `6ec3d717` query. It also checks the exact bits of each final score against the global rank, including on later pages (K3). |
| J2. Quadratic vector scan | Statistics were collected when `embeddings` had one row, and the table then grew. The join planned `SCAN m` followed by `SCAN e`. | With 10,000 memories, full-scan steps rose from 9,999 to 99,999,999. | Restore the scalar subquery, which used the primary key in the same run. | `vector_growth_after_analyze_keeps_the_scan_linear` grows the table without refreshing statistics and bounds full-scan steps by the number of memories. `vectors_are_read_by_key_and_ties_keep_the_original_order` requires the primary-key lookup, including after `ANALYZE` with four vectors. |
| J2. Repeated scans while choosing between HNSW and exact search | With stale statistics, SQLite can turn the eligibility checks in `6ec3d717` into joins and rescan the vectors for each memory or sampled ID. | Choosing a search path can cost more than scanning all vectors once. | Check for a vector with a scalar subquery that returns 1 or `NULL`, so that both checks find each vector by primary key. | `vector_growth_after_analyze_keeps_the_scan_linear` checks counts and bounds full-scan and VM steps for both probes. |
| K1. Repeated memory scans in the sample check | Statistics were collected with one memory, one vector and one tag link, and the tables then grew to 10,000 memories. The search used the `tags.exists` filter without a workspace. | At `0e8d229d`, checking 1,024 sampled IDs took 5,121,861 full-scan steps, compared with 10,243,722 in `6ec3d717`. The count was correct. With fresh statistics, neither version needed a full-scan step. | Keep the primary key as the only `WHERE` term of the sample lookup and test the filters in a `CASE`. This keeps the tag check out of the `WHERE` clause that SQLite rewrote as a join. The exact scan and the capped count keep their queries. | `tag_presence_filter_after_growth_keeps_the_probes_linear` runs the exact scan and both checks with `tags.exists` true and false, and with a model that has no vectors. It checks results and bounds full-scan and VM steps before and after statistics are refreshed. |
| Scans with other filters | A filter has no useful index or adds its own subquery, or SQLite picks another plan when statistics change. | Selection can visit many memories or tag links to find few results. The capped count and the exact scan can visit every memory even when none qualifies. | Claim key lookups only for the tested queries. Add a growth case when a filter gains a subquery. | Filters outside the growth tests have no bound on scan steps. |
| Buffer exposes an earlier vector | A malformed or non-finite vector sits between valid rows. | A memory could receive the score of another row. | Clear the buffer before each decode and skip rejected blobs. The borrow checker keeps a borrowed blob from outliving its row. | `reused_decode_buffer_never_exposes_the_previous_vector` and `each_score_comes_from_the_vector_of_its_own_row` |
| Borrowed read treats a non-BLOB value differently | SQLite stores text or a number whose `length()` matches the expected size. | A typed error could become a skipped row. | Skip only `NULL` and return `InvalidColumnType` for other types. | `non_blob_vectors_fail_only_when_their_length_matches_the_dimension` |

J1, J2 and K1 were reproduced only with planner statistics present. J2 and K1 also needed statistics older than the data. Existing databases may already have these statistics, for example after maintenance with an external tool. Restoring the query matches the tie order of `6ec3d717` under the same statistics. It does not fix one order for every plan, because SQLite can still choose another index when statistics change.

### Complexity

Selecting rows and ranking vectors have separate costs. A search pays for every memory it visits, even if the filters reject all of them and nothing is ranked. With no eligible vectors, the exact scan still took 999 full-scan steps for 1,000 memories and 9,999 for 10,000.

| Stage | Rows | Time |
|---|---|---|
| Filter memories | r visited, including rejected ones | O(r f), where f is the average filter cost per visited memory |
| Look up vectors | n memories that pass the filters, among v stored vectors | O(n log v) |
| Decode and score | m vectors with the right model, dimension d and length | O(m d) |
| Rank | q finite scores that reach `min_score`, for k finalists | O(q log(k + 1)) |

Here q ≤ m ≤ n ≤ r. The values of r and f depend on the filters, the indexes and the plan SQLite chooses, and f can include subqueries such as tag checks. With the J2 plan, the join visited O(n v) vector rows instead of doing one key lookup per memory. Loading the finalists is a separate step.

With HNSW enabled, eligibility checks can add selection work before ranking. The capped count stops after at most 4,096 eligible memories, but it can visit every memory when fewer qualify. If the count reaches that cap and the search needs more to decide, a second check looks at up to 1,024 indexed IDs. Neither check decodes vectors. In K1, the second check scanned `memories` again for each sampled ID, so its cost grew with both the sample and the table.

Decoding and ranking need O(d + k) working space. The borrowed read removes the `Vec<u8>` allocation for each vector, and reusing the buffer removes the `Vec<f32>` allocation after the first. With 10,000 valid vectors, reuse alone saved 9,999 Rust allocations per vector search. The saving depends on m, not on r. These changes do not alter the time complexity of ranking.

### Alternatives

| Approach | Decision | Reason |
|---|---|---|
| `CROSS JOIN` with `memories` on the left | Rejected | It fixes the loop order but leaves the index choice to SQLite, which allowed J1 and J2. |
| Break ties by memory ID | Rejected | The order would be stable but different from `6ec3d717`. |
| Approximate index | Rejected | It would change recall and leave the exact fallback untouched. |
| Previous query with borrowed reads and a reused buffer | Accepted | It keeps the `6ec3d717` query and avoids two allocations per vector after the first. |

### Measurement and reversal

Verify result order and scores before comparing latency. Latency figures measured at `844b2628` include the join and do not describe this version. Use the same query on every side. Comparing with `6ec3d717` measures the four row-reading changes together, including the move from `push` to `extend`. To isolate buffer reuse, compare with a disposable copy of this version that only moves `let mut buffer = Vec::new()` inside the row loop. Both sides of that comparison use `extend`, so it says nothing about the decoder change.

The allocation saving is exact and repeatable, but the latency effect of buffer reuse alone is uncertain. Two paired comparisons at `0e8d229d`, with 64 and 384 dimensions, did not meet the precision criteria for showing a gain above run-to-run noise. Do not attribute the full difference from `6ec3d717` to the buffer. Use the unchanged Criterion search suite with 10,000 memories on one machine. Report the host and latency separately from the GitHub measurement. The 10 ms target applies to the synthetic benchmark.

If equivalence fails, revert the squash commit for PR #296. If the PR was merged without squashing, revert the entire PR. Rolling back to `844b2628` would restore the join and both regressions in J1 and J2. No storage migration is needed.

Switching `rank_current_vectors` back to `decode_embedding_blob` still calls the new decoder. Even restoring the old decoder would leave the column lookups and both eligibility probes in place. A wrong count in either probe could change the choice between HNSW and exact search.
