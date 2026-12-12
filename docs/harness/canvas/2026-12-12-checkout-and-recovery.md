# Review Canvas: checkout-and-recovery

Date: 2026-12-12
Owner: Codex (integração local, base 646636f6 com alterações anteriores)
Scope: [P08, P01, P04, P05 e P06](../../architecture/README.md). Verificação local, não publicação.

## Trigger

O fechamento exigia copiar uma data para um arquivo incluído no próprio digest.
Um erro ao adquirir a conexão de autorização podia pular uma concessão obrigatória.
Arquivamento por excesso, limpeza por TTL e poda podiam deixar a réplica divergente.
A busca podia perder o ID de origem do resumo. A leitura de uma página não demonstra a aplicação no destino; o aceite pela fila não
demonstra transferência. A coluna física do checkpoint é `last_sync_at`, não o nome JSON.

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Excluir o resumo do hash ou aceitar um resultado anterior | Rejected | Permite alterar informações de fechamento sem invalidar a prova. |
| Referência estável no resumo e leitura estrita do recibo atual | Accepted | A coleta termina antes da verificação; a segunda não escreve. |
| Bloquear toda chamada na indisponibilidade dos dados de escopo | Rejected | Uma chamada local sem concessão exigida não depende desses dados. |
| Publicar alterações na transação e confirmar cursor junto dos dados na réplica | Accepted | Evita perder alterações ou confirmar uma página que falhou. |
| Inferir sucesso do upload pelo estado agregado ou repetir no reinício | Rejected | Outra operação pode ter alterado o estado; repetir pode sobrescrever dados. |
| Observação local opcional por UUID | Accepted | Mantém a API do ticket e não exige migração, credenciais ou acesso à nuvem. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| Fechamento estrito | Uma leitura do conteúdo do checkout e duas do recibo | Lista de caminhos e conteúdo de um arquivo por vez | Fora do dispatcher e do doctor estrutural. |
| Autorização | Proporcional aos escopos verificados | Lista dos escopos | Sem conexão adicional para concessões dispensadas. |
| Atualização e exclusão individuais | Savepoint e liberação por operação | Journal da operação | Um lote pode continuar após erro apenas se a alteração e o evento do item forem desfeitos. |
| Arquivamento e TTL | Escritas e histórico por memória afetada | Lista de IDs afetados | Transação mais longa em lotes grandes; derivados locais só após commit. |
| Jardinagem | Organização das alterações de k IDs em O(k log k) | O(k) | O ID da exclusão física fica no evento; não reescrever eventos antigos. |
| Delta | Até 10.001 eventos lidos e buscas pelos IDs vivos consumidos | Conjuntos por página e linhas devolvidas | O cursor é de leitura, não de confirmação. |
| Ticket rastreado | Uma tentativa de INSERT por resultado terminal | Uma linha por observação | Crescimento da base local; não é um log externo inviolável. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Dois recibos sucessivos e mudança de um byte no mesmo HEAD | Aceitar os dois sem editar o resumo; recusar após alteração, exclusão ou recibo parcial. |
| Concessão obrigatória indisponível e pré-verificação HTTP permitida | Não despachar a escrita; manter stdio e modos de leitura compatíveis. |
| Prévia, aplicação, busca aquecida e índice anterior ao commit | Clones com corte fixo, rollback, delta e reabertura com checkpoint anterior. |
| Linha ilegível, exclusão sem ID ou falha no destino | Não confirmar página inválida. Repetir pelo cursor durável da réplica e comparar os dados. |
| Jardim arquiva decisão e remove origem de resumo de outro workspace | Conferir tipo e ciclo no delta de ida e volta; conferir origem nula em SQLite, busca aquecida e delta. |
| Canal fechado ou escrita de resultado indisponível | Conservar o desconhecido, reabrir SQLite e não repetir automaticamente o pedido. |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Falso verde do harness | Aceite de revisão obsoleta | Manter resumo no digest e autoridade da revisão separada | Suítes Bash e Python, full e verificação estrita real |
| Escopo omitido após erro | Escrita indevida | Erro fechado somente se a concessão é necessária | Regressões no dispatcher e HTTP |
| Consumidor legado perdeu mudanças | Réplica incompleta | Reconstruir de snapshot consistente quando afetado; nunca usar o topo vivo para esse snapshot | Testes de lacuna, limpeza e replay |
| Estado de agente alheio ou versão futura | Checkpoint incorreto | Validar principal, permissão, limite e gravação | Testes do MCP, inclusive leitura sem mutação |
| Indicador local confundido com recibo remoto | Repetição de transferência | Não gravar destino nem erros brutos; distinguir transferência de atualização agregada | Perfil cloud mínimo e backend simulado |

## Decision

Proceed / split / block: revisão local por recorte. Sem assinatura, merge ou operação remota.

Reason: reduzir falsos positivos na verificação e na recuperação, preservando o contrato
de uso local. O critério de bloqueio é qualquer aceite de prova inválida, acesso sem
concessão obrigatória ou avanço silencioso sobre evento irrecuperável. A [matriz](../../architecture/rastreabilidade.md)
liga decisões e regressões. Medir gates, falhas e avisos em separado. Os testes
verificam mecanismos; a validação operacional compara o estado reaberto com a resposta
observada. Não prova execução de clientes externos nem conformidade com uma norma.

Rollback: separar os recortes preservando o trabalho anterior. Restaurar juntos o
verificador e seu contrato, não reaproveitar recibos. Se a versão antiga não decodificar
alguma exclusão, interromper a réplica e reconstruir com snapshot da mesma revisão.
Não desfazer dados por reenvio automático. A aprovação do operador permanece pendente.
