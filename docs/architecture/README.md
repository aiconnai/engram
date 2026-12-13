# Engram • mapa operacional

**Leia primeiro [M00 — interação HTTP](as-is/M00.bpmn)** e escolha uma operação na tabela.
A aplicação não executa oito processos em série. Uma chamada pode terminar no controle
de acesso, executar **uma** ferramenta ou falhar. O envio para a nuvem é independente.
CI e verificação do checkout pertencem à engenharia, não ao ciclo de uma memória.

Esta leitura descreve os processos desta revisão, após as mudanças sobre a base `f37722d9`. A [matriz de rastreabilidade](rastreabilidade.md) associa
cada decisão selecionada a código, teste e limite da prova. A nota qualitativa do parecer
original não serve como métrica: o parecer teve acesso apenas a parte do XML.

- **Referência preservada:** [catálogo original](engram-processos.bpmn) e [PDF](engram-processos.pdf).
  O arquivo completo tem oito participantes e respectivos processos, mas não mostra troca
  de mensagens entre eles. Não o interprete como oito serviços independentes.
- **AS-IS:** leitura do código e de testes selecionados. Inclui erros e retomada, não
  todas as ferramentas MCP, configurações, interrupções nem todos os erros de sistema.
- **TO-BE:** propostas originais. Os recortes incorporados na árvore local estão descritos abaixo. O diagrama proposto não comprova implementação.
  O objetivo é reduzir duplicação sem remover verificações ou mudar respostas por acidente.

| Atual | Contrato que importa | Proposta e critério de aceitação |
|---|---|---|
| [P01 · Acesso](as-is/P01.bpmn) | Transporte, política da ferramenta e workspace do recurso são decisões distintas. | [T01](to-be/T01.bpmn) · O dispatcher nega se não puder consultar uma concessão necessária; não exige concessões extras no modo local. |
| [P02 · Criação](as-is/P02.bpmn) | Similaridade antes da transação; hash dentro dela. Fila e índice não são a mesma coisa. | [T02](to-be/T02.bpmn) · Efeitos por resultado e regressão com dois escritores; sem unicidade semântica. |
| [P03 · Busca](as-is/P03.bpmn) | Escopo antes do cache. Um acerto exato evita o provedor. Sem vetor, ainda pode haver busca. | [T03](to-be/T03.bpmn) · Formatador comum para os dois acertos; sem unificar a seleção nem o ranking. |
| [P04 · Retenção](as-is/P04.bpmn) | A prévia já usa as etapas reais com rollback. Omitir `dry_run` **aplica**. Totais contam ações. | [T04](to-be/T04.bpmn) · Prévia e execução comparadas com corte fixo; o arquivamento agora aparece no delta. |
| [P05 · Delta](as-is/P05.bpmn) | Uma página consome até 10.000 eventos, lê um extra e avança pelo último consumido, mesmo sem linhas vivas. | [T05](to-be/T05.bpmn) · Cursor não é confirmação. Teste com réplica SQLite repete a página após falha, sem duplicar efeitos. |
| [P06 · Nuvem](as-is/P06.bpmn) | Pedido explícito aceito não é cópia concluída. `sync` aceita reconciliação offline; tickets são exclusivos de Push e Pull. | [T06](to-be/T06.bpmn) · Consultar a observação local por UUID após reinício. Se ausente, reconciliar antes de repetir. |
| [P07 · CI local](as-is/P07.bpmn) | `make ci` não é a execução completa de sensores nem o CI remoto. | [T07](to-be/T07.bpmn) · Executar os alvos Core juntos, sem repetir binários. Manter sensores separados. |
| [P08 · Checkout](as-is/P08.bpmn) | `verify-current` compara o último recibo completo e estável com HEAD e conteúdo local. | [T08](to-be/T08.bpmn) · O fechamento estrito usa o recibo atual sem reescrever o resumo. A autorização de entrega é separada. |

## Fronteiras e dependências

As setas contínuas abaixo representam chamadas ou operações; as pontilhadas, dependências
de dados ou verificações. Não há chamada implícita de P02 para P05, P06 ou P08.

```mermaid
flowchart LR
    C[Cliente MCP] --> A[P01 · HTTP e autorização]
    A -->|memory_create| B[P02 · Criação]
    A -->|memory_search| S[P03 · Busca]
    A -->|retention_policy_apply| R[P04 · Retenção]
    A -->|sync_delta| D[P05 · Delta]
    B --> DB[(SQLite: memórias, histórico e fila)]
    R --> DB
    DB -. snapshot e eventos .-> D
    DB -. registros .-> S
    DB -. tarefas pendentes .-> E[Worker de embeddings]
    E -->|vetores persistidos| DB
    E -. após commit .-> I[Índice local]
    I -. candidatos .-> S
    DB -. snapshot de push .-> W[P06 · Worker de nuvem]
    W -->|push| O[Armazenamento remoto]
    O -->|pull para destino permitido| W
    subgraph Engenharia
        G[Checkout] --> CI[P07 · make ci]
        G --> H[sensors.sh full]
        H --> L[Último recibo]
        L -. leitura .-> V[P08 · verify-current]
        G -. HEAD e conteúdo .-> V
    end
```

M00 representa o recorte HTTP com ID: cliente e Engram são participantes; transporte e
domínio são raias do Engram. SQLite é armazenamento passivo. As referências aos processos
são documentais, não chamadas de um motor BPMN. P02 e P06 têm um segundo início para
trabalho assíncrono: a resposta ao cliente não espera esse caminho.

### P01 · quem pode executar

[HTTP](../../src/mcp/http_transport/mcp_handler.rs#L76) → `handle_request_as` →
[tools/call](../../src/bin/server.rs#L411) → [dispatch](../../src/mcp/handlers/mod.rs#L144)
→ política → [workspace persistido](../../src/mcp/workspace_guard.rs#L297) → handler.
Corpo inválido, credencial inválida, proibição e limite de taxa têm saídas distintas.
Uma notificação aceita sem ID recebe 202 sem despacho. Uma negativa da ferramenta não
precisa ser HTTP 403. Métricas também existem nos caminhos de erro; não são um diário
durável de todas as decisões.

Sem chave configurada há identidade anônima de loopback; stdio representa o dono local.
O filtro HTTP pode recusar antecipadamente, mas não concede a execução. O dispatcher
avalia primeiro as regras estáticas. Se o agente e os escopos exigirem verificar
concessões, a indisponibilidade da conexão ou o erro na consulta **negam** a chamada.
Isso não dispensa a verificação por ID nem transforma acesso local em acesso remoto.

### P02 · o que realmente fica gravado

O provedor e a seleção semântica ficam fora do bloqueio de escrita. Se o provedor
estiver indisponível, a operação ainda pode usar o hash. Erros de leitura do SQLite
interrompem a decisão: [ausência de linha](../../src/storage/queries/core/dedup.rs#L12)
não significa falha de decodificação. `Allow` dispensa ambas as buscas.
Por similaridade ou hash, [a autorização do alvo](../../src/mcp/handlers/memory_crud/create.rs#L150)
precede qualquer exposição de ID, devolução do registro ou mescla. A concessão
vale para o escopo persistido, não para um escopo irmão informado no pedido.

| Resultado do `memory_create` | Operação | Efeitos |
|---|---|---|
| `Reject` | Conflito semântico ou erro de duplicata exata. | Sem mutação. |
| `Skip` | Devolve a memória do snapshot semântico ou da consulta por hash. | Sem evento ou trabalho novo. No hash diferido, só invalida cache se reparar o índice local. |
| `Merge` | Mescla sobre a linha atual, mantendo conteúdo e vetor. | Auditoria de atualização; depois do commit invalida cache do workspace e notifica atualização se habilitada. |
| Inserção | Persiste memória, versão, evento e trabalho de embedding. | Auditoria de criação; depois do commit atualiza vocabulário, trata vetor, invalida cache e notifica criação se habilitada. |

O [caminho de escrita](../../src/mcp/handlers/memory_crud/create.rs#L196) usa
`BEGIN IMMEDIATE`. Para o hash, a decisão já ocorre ali. Para o `Merge` semântico,
[revalida o alvo](../../src/storage/queries/core/dedup.rs#L122), inclusive escopo,
workspace, vigência, versão, conteúdo, hash e similaridade do vetor atual. Relê tags
e metadados: preserva alterações concorrentes em chaves distintas; nas chaves repetidas
prevalece a entrada. A notificação e a auditoria distinguem os campos efetivamente alterados de uma simples
regravação de versão. Alvo inelegível gera conflito, não inserção. Dois escritores que
não encontram candidato ainda podem inserir memórias semelhantes.

Quando outro processo já gravou o vetor, uma deduplicação exata com
`defer_embedding=true` pode reparar o HNSW local se estiver habilitado. Essa leitura
pós-commit verifica se a memória ainda é elegível e o vetor está pronto; não chama
o provedor nem escreve na fila. Não sincroniza continuamente os índices de processos
distintos.

```mermaid
sequenceDiagram
    participant H as Handler de criação
    participant P as Provedor
    participant DB as SQLite
    participant I as Índice local
    opt Similaridade habilitada
        H->>P: Gerar vetor fora do bloqueio
        H->>DB: Se houver vetor, selecionar candidato em snapshot
    end
    alt Similar + Skip ou Reject
        H-->>H: Devolver memória ou conflito sem escrita
    else Decisão transacional
        H->>DB: BEGIN IMMEDIATE
        H->>DB: Revalidar alvo semântico ou decidir por hash, exceto Allow
        alt Duplicata rejeitada, alvo inválido ou erro de leitura
            DB-->>H: Sem confirmação de mutação
        else Criação, reutilização ou mescla
            H->>DB: Persistir efeitos do resultado e confirmar
            DB-->>H: Commit local e verificação de permissões
            opt Nova memória com vetor imediato
                H->>P: Gerar vetor fora da transação
                H->>DB: Persistir se o trabalho ainda for atual
                DB-->>H: Confirmar vetor e conclusão do job
                H->>I: Espelhar se habilitado
            end
            opt Reutilização ou mescla exata diferida com HNSW
                H->>DB: Conferir vigência e ler vetor já persistido
                H->>I: Reparar só se ausente ou diferente
            end
        end
    end
```

No lote, `created` e `total_created` mantêm o contrato de itens aceitos, inclusive
reutilizações e mesclas. Só inserções disparam trabalho de embedding e só workspaces
com mutação têm o cache invalidado. Não se adicionaram notificações de lote.

Auditoria é uma tentativa, não condição de êxito. Confira o estado persistido antes de
repetir uma operação com erro de [permissões pós-commit](../../src/storage/connection.rs#L316).

**Retomada:** na criação nova o trabalho de embedding acompanha a inserção. Uma falha do
provedor imediato pode deixar o trabalho pendente. O [worker](../../src/embedding/queue/drain.rs#L246)
recupera reservas vencidas respeitando o limite de tentativas. Pode haver êxito parcial
por lote. `failed` exige ação explícita, não repetição infinita. Isso não comprova entrega
exatamente uma vez de notificações. Só avaliar uma fila transacional adicional se um
consumidor exigir entrega durável além do histórico já persistido.

### P03–P06 · visibilidade, expiração e sincronização

- **Busca:** `skip_cache`, explicação e opções de política afetam elegibilidade. Os acertos
  exatos e semânticos compartilham o [formatador](../../src/mcp/handlers/search.rs#L501),
  preservando a distinção entre resposta global e local. O exato não pede vetor.
  BM25, varredura vetorial e hidratação HNSW preservam a origem do resumo (`summary_of_id`).
- **Retenção:** expirar por idade → comprimir arquivadas elegíveis → arquivar excedentes
  → expirar arquivadas. Políticas antigas inválidas podem ser ignoradas com aviso.
  O mesmo instante orienta as decisões de cada execução; a prévia não reserva dados
  para uma aplicação posterior. Arquivar por excesso publica atualização. A limpeza de
  TTL, separada da política, também registra uma exclusão por ID e encerra referências
  na transação. Cache e HNSW locais são atualizados depois do commit. Não equivale
  a apagar toda cópia remota.
- **Delta:** topo, sequência e linhas compartilham um snapshot. Uma linha ilegível
  interrompe a página. Lacuna, cursor adiantado ou exclusão legada sem ID exigem
  reconstrução a partir de um snapshot consistente e da versão desse mesmo snapshot.
  Isso também vale para réplicas que já pularam exclusões ou cujo topo recuou até
  o cursor: não há como detectar todas as perdas retrospectivamente.
  Na poda ou mescla de `memory_garden`, a remoção física apaga a referência da
  chave estrangeira. O evento de exclusão guarda o ID no conteúdo tipado. Resumos
  sobreviventes cuja origem ficou nula também precisam de atualização, mesmo em outro
  workspace. Arquivar muda o ciclo de vida, não o tipo da memória. O mecanismo de
  desfazer não restaura linhas podadas nem infere o tipo perdido antes da correção.
  Atualizar os leitores do delta antes de consumir eventos de poda novos: leitores antigos podem
  ignorar esse formato. Para podas já realizadas sem evento, reconstruir a réplica.
  O consumidor deve aplicar cada página de forma idempotente e gravar o cursor na
  **mesma transação da réplica**, inclusive em página vazia que avançou. Depois pode
  informar `sync_state(update_version)`: é uma anotação explícita de 0 até o topo,
  aceita recuo e não prova o commit. A leitura de `sync_delta` nunca a atualiza.
  No MCP, consultar não requer permissão de escrita; alterar, sim. Tokens armazenados
  sem administração global só podem usar o próprio ID e precisam de acesso global.
  O teste de retomada usa uma réplica de teste, não um consumidor externo em produção.
- **Nuvem:** o backend S3 usa a configuração do SDK e a criptografia de conteúdo depende
  da configuração. O pull recusa sobrescrever a base viva. A feature `cloud` inclui `http-client`.
  O retorno de `sync()` confirma apenas o enfileiramento. Em modo bidirecional offline,
  a linha de base orienta a reconciliação. Sem avanço unilateral comprovado, cópias
  divergentes geram conflito salvo autorização explícita com `force`. O worker
  mantém a validação remota e a escrita condicional; a parada espera o worker
  e só envia alterações pendentes. [`sync_tracked()`](../../src/sync/worker.rs#L313) devolve
  um ticket com UUID e direção. `wait()` separa transferência e registro em SQLite.
  O worker tenta gravar uma observação terminal por UUID em `sync_tasks`. Após reabrir
  a mesma base, [`get_sync_outcome`](../../src/sync/cloud_outcome.rs) distingue sucesso
  informado da transferência e atualização do estado agregado. Não registra bytes,
  destino ou erro bruto. Uma cópia pode conter observações passadas; não é prova remota.
  Canal interrompido, erro de leitura ou observação ausente não permitem concluir que o
  envio falhou. Reconciliar antes de repetir. O push automático não cria esses tickets.
  Os testes com backend simulado não validam um provedor real.

**Validação de P06:** ao mudar a nuvem ou as dependências de features, anexar também
o log de `cargo test --profile ci --no-default-features --features cloud --lib sync::`
e conferir que os testes de `sync::cloud::tests::tracked` rodaram. O Core não ativa
`cloud` e a compilação com todas as features pode mascarar uma dependência ausente.
Esse perfil é verificado separadamente, não pelo CI Core.

### P07–P08 · a identidade da prova

O [CI local](../../scripts/ci.sh) e `make test` usam uma chamada Core com biblioteca,
integrações e os binários server e watcher. O fallback para Cargo ocorre se o Nextest
estiver ausente, não em caso de falha. Os sensores conservam sua execução e seu recibo.

O [verificador de recibos](../harness/bin/sensors_provenance.py)
recalcula a identidade do checkout, inclui arquivos novos não ignorados e exclui registros
específicos do harness. Não recupera um sucesso antigo se o último registro não serve.
O fechamento estrito exige que o `progress.md` rastreado aponte ao recibo e chama
`sensors.sh verify-current`. Não copiar a data do recibo para o resumo: o resumo também
entra no hash. A verificação estrutural do doctor não substitui o fechamento estrito.
Não é assinatura, autorização de merge nem linhagem dos dados. Para investigar a origem de
uma memória é necessário um recorte próprio de versões, eventos e origem da entrada.

## Migração dos IDs do catálogo

| Original | Elementos para revisão |
|---|---|
| P01_2 | P01_parse, P01_identity, P01_scope |
| P01_3 | P01_auth, P01_scopeok, P01_policy, P01_policyok, P01_resource, P01_allow |
| P01_7 | P01_auth_stop, P01_scopeok_stop, P01_policyok_act, P01_allow_act |
| P02_2 | P02_semantic, P02_hash |
| P02_4 | P02_hash, P02_job, P02_join, P02_commit |
| P02_5 | P02_perm, P02_post, P02_cache, P02_recover, P02_drain |
| P02_7 | P02_reject, P02_skip, P02_merge, P02_conflict, P02_reuse, P02_update |

## Como manter e verificar

Os XMLs editáveis usam [BPMN 2.0.2](https://www.omg.org/spec/BPMN/2.0.2/) descritivo
com DI. Os caminhos padrão de negativa expressam a leitura do modelo, não implementam uma
política. As transações SQLite não foram convertidas em transações de negócio BPMN.

Após alterar um handler, teste ou processo, confira o contrato, atualize a matriz
(inclusive linhas deslocadas) e execute, na raiz:

```sh
python3 scripts/test_check_bpmn.py
python3 scripts/check_bpmn.py
```

Esses validadores rodam apenas no `make ci` local, não no job remoto `Documentation`. Sem rede, checam
inventário, IDs, fluxo, alcançabilidade, destinos padrão selecionados, erros de borda,
mensagens e associação em M00, cobertura gráfica e referências aos símbolos. Não executam
os testes da matriz, não validam a aparência nem provam equivalência semântica com Rust.
A referência histórica fica fora desse perfil de manutenção.

Para verificar também o esquema XML, use uma cópia local aprovada do conjunto de XSDs
(BPMN20, Semantic, BPMNDI, DC e DI), com `BPMN_XSD_DIR` apontando para o diretório:

```sh
xmllint --nonet --noout --schema "$BPMN_XSD_DIR/BPMN20.xsd" \
  docs/architecture/engram-processos.bpmn docs/architecture/as-is/*.bpmn docs/architecture/to-be/*.bpmn
```
