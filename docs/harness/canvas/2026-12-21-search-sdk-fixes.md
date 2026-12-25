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

The exact scan ranks eligible vectors from one SQLite snapshot. Keep `memories` as the outer loop when joining the embedding by its unique memory ID. The existing tie-breaker uses scan order. Borrow each blob only while its row is valid and reuse one decoding buffer per scan. Selection still needs O(n d + n log k) time for n vectors of dimension d and O(d + k) working space for decoding and ranking.

Compare against the previous scalar subquery and a separate decoder. Exercise ties, workspace and visibility filters, candidate IDs, model and dimension checks, malformed blobs and project boosts. Verify result order and scores before comparing latency. An approximate index would change recall and would leave the exact fallback untouched.

Use the unchanged Criterion search suite and compare the same 10,000-memory query against `6ec3d717` on one machine. Report the host and latency separately from the GitHub measurement. The 10 ms target applies to the synthetic benchmark. Revert the query and decoder together if equivalence fails. No storage migration is needed.
