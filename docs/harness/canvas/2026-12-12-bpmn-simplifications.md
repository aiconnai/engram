# Review Canvas: bpmn-simplifications

Date: 2026-12-12
Owner: Codex (integração local)
Scope: P02, P03, P06 e P07 do [mapa operacional](../../architecture/README.md), base 646636f6 com alterações anteriores.

## Trigger

| Trigger | Evidence |
|---|---|
| Criação MCP, concorrência SQLite e embeddings | Duas conexões em WAL reproduziram perda de tags; Skip e Merge por hash repetiam auditoria de criação. |
| Busca, sync e CI | Formatação duplicada, cloud mínima sem cliente HTTP e binários repetidos no fallback Core. |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Bloquear a escrita durante a geração/busca do vetor | Rejected | Provedor e varredura não devem ocupar a transação de escrita. |
| Reler só o alvo e combinar os campos atuais | Accepted | Mantém alterações compatíveis; alvo inválido gera conflito sem inserção. |
| Alterar o formato MCP ou tornar sync bloqueante | Rejected | Resultado tipado interno e ticket opcional preservam os consumidores atuais. |
| Substituir sensores por make ci | Rejected | Etapas e identidade do recibo são distintas. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| Merge semântico | Uma releitura por ID, tags e comparação O(d) para d dimensões dentro da transação | Um vetor e a linha com tags | Varredura original fora do bloqueio; não garante unicidade semântica. |
| Hash diferido com HNSW | Releitura por ID, comparação O(d) e reinserção só se necessário | Um vetor | Reparo local pós-commit sem enfileirar ou recalcular. |
| Lote | O(n) para registrar efeitos de n entradas | O(n) índices e workspaces | Só inserir gera trabalho para o provedor. |
| Busca em cache | Mesma serialização linear no tamanho da resposta | Uma resposta | Acerto exato não pede vetor. |
| Transferência rastreada | Um canal e UUID por pedido | O(1) por ticket | Sem persistência ou repetição automática do pedido. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Escrita concorrente de metadados ou de conteúdo | Duas conexões sincronizadas por busy handler e confirmação por uma terceira: preservar dados ou recusar o alvo. |
| Índice de um processo não contém o vetor concluído pelo outro | Dois contextos WAL, busca aquecida, Skip ou Merge exato diferido e nova busca. |
| Mesmo ID aceito mais de uma vez em lote | Conferir contagens compatíveis, fila, vetor e invalidação seletiva. |
| Mescla sem alterações de negócio | Conferir lista de campos vazia na auditoria e na notificação; preservar versão. |
| Transferência sem atualização de sync_state ou canal interrompido | Distinguir falha local, falha de envio e desfecho desconhecido em backend simulado. |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Consumidor dependente de falsa criação | Eventos alterados | Documentar Skip sem emissão e Merge como atualização | Testes MCP de contrato e cache quente |
| Divergência entre respostas de busca | Clientes incompatíveis | Não alterar seleção ou filtros | Teste local/global nos dois acertos |
| Repetir transferência incerta | Sobrescrita | Reconciliar antes de repetir; recusar tickets bidirecionais e preservar a reconciliação offline de sync (ADR-06) | Testes cloud com e sem defaults; exigir log do perfil mínimo separado do Core |
| Cobertura reduzida no Cargo | Falso sucesso | Seletores explícitos em uma chamada | Inventários de testes, falha do runner e gates completos |

## Decision

Proceed / split / block: seguir para revisão local dos quatro recortes; nenhuma aprovação de merge.

Reason: [matriz de testes](../../architecture/rastreabilidade.md) por decisão. Sem migração.
Para desfazer, reverter apenas o delta de cada recorte, preservando alterações anteriores;
não repetir transferências externas como forma de rollback. O recibo de operador continua separado.
