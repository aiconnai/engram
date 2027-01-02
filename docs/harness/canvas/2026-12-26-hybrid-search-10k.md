# Review Canvas do PR #297 · Busca híbrida com 10 mil memórias

26 de dezembro de 2026 · Engram · [Requisito](../SPEC.md#busca-híbrida-com-10-mil-memórias-2026-12-26) · [Medições e limites](../progress/2026-10-26-remediation.md#hybrid-search-10k)

## Trigger

A primeira revisão do [PR #297](https://github.com/aiconnai/engram/pull/297), de
`a0213dac` até `0fbd0e55`, tinha 973 adições e 123 exclusões. Ultrapassa o
[limite de 200 linhas](../GATES.md#review-canvas-requirement). Este registro
cobre a busca, o protocolo de medição e a ampliação dos testes do PR.

## Approaches Considered

| Alternativa | Decisão e motivo |
|---|---|
| P0 · Medir processos Criterion consecutivos | Manter para latência absoluta. A variação no mesmo binário pode superar o ganho esperado. |
| P0 · Alternar blocos de trabalho fixo | Incluir como opção para medir variação relativa. Intercalar controle e comparação aproxima os instantes de medição. Manter o limite A/A em 10%. |
| P1 · Ordenar todas as colunas junto com o BM25 | Substituir por classificação de IDs e escores. Preservar junção, filtros, ordem e limite. Ler o conteúdo e as tags dos finalistas no mesmo snapshot da classificação. |
| P2 · Normalizar cada componente da consulta | Evitar a divisão antecipada porque muda os arredondamentos. Calcular a norma uma vez por varredura, mantendo a redução em oito acumuladores e a cauda escalar. |
| P3 · Ler o conteúdo só após a fusão | Manter no experimento externo. Também muda a consistência entre leituras, as alocações e a ordenação. Ainda exige análise de HNSW, boost de projeto e precedência sob escrita concorrente. |

## Hot Path Complexity

Considere uma janela de até `k = 2 × (limite + deslocamento)` candidatos por
lado, `m` vetores elegíveis de dimensão `d` e `t` tags dos finalistas.

| Caminho | Custo de tempo e memória |
|---|---|
| BM25 | O SQLite continua filtrando e ordenando com o plano escolhido para FTS. A aplicação conserva até `k` pares de ID e escore. Duas consultas por lote de até 500 IDs leem as 20 colunas anteriores e as tags. O mapa e a reconstrução da ordem custam O(k + t) em média, além dos bytes de conteúdo. |
| Cosseno | O(d) para a norma da consulta e O(m × d) para as comparações. A norma ocupa um escalar extra. A seleção dos finalistas continua com uma fila de prioridade limitada a k entradas. |
| Fusão RRF | Até 2k IDs distintos, ordenação O(k log k) e memória O(k) além do conteúdo. Mantêm-se as duas leituras anteriores à fusão. |
| Medição | O modo de blocos só roda no executável de benchmark. Cada processo prepara o corpus uma vez por sessão. O arquivo de amostras cresce com o número de sessões, pares, blocos e casos. |

## Edge Cases

- Empates na fronteira de uma página. Truncar as listas de referência antes da fusão e comparar IDs, ordem e bits das duas contribuições antes e depois de `ANALYZE`.
- Escrita entre a classificação e a hidratação. Reusar a transação do chamador ou abrir leitura diferida. Conferir conteúdo e tags com escritor concorrente e verificar o encerramento após erro. As fases lexical e vetorial ainda podem usar snapshots distintos.
- Vetores vazios, nulos e não finitos. Preservar a multiplicação das normas antes do teste de zero, inclusive para zero vezes infinito.
- Um único caso instável. Verificar o maior desvio por par em todas as estratégias medidas, inclusive nas fases solicitadas. Distinguir controle reprovado de controle ausente.

## Breakage Risk

| Risco | Impacto | Mitigação | Verificação |
|---|---|---|---|
| Ordem ou pontuação divergente | Alto | Reordenar pela lista classificada e preservar a sequência das operações | Testes de paginação e igualdade por bits |
| Campos ou tags trocados entre resultados | Alto | Compartilhar a projeção anterior e agrupar as tags por ID | Comparar a memória serializada e testar lotes de 500 e 501 IDs |
| Leitura inconsistente durante escrita | Alto | Usar o mesmo snapshot dentro do BM25 | Teste com escritor concorrente e transação externa |
| Ganho aparente causado pelo host | Médio | Usar processos persistentes, ordem alternada e A/A por estratégia | Examinar as séries brutas, repetir com processos novos e separar a meta absoluta |
| Falha silenciosa do medidor | Médio | Recusar respostas inválidas e distinguir A/B de A/A | Testes Python offline na CI local e no job obrigatório de Linux |

## Decision

Manter P0–P2 e o [protocolo opcional](../../../benches/README.md#interleaved-fixed-work-blocks).
A meta absoluta requer medição no Linux x86-64 da CI. Este registro não concede
aprovação de merge. Se houver regressão, reverter o squash inteiro do PR #297
ou todos os commits do PR em ordem inversa caso sejam integrados individualmente.
A reversão não exige migração de dados.
