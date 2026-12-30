# Engram • mapa operacional BPMN 2.0.2

**Leia primeiro o [mapa mestre completo do repositório (`engram-repo-completo.bpmn`)](engram-repo-completo.bpmn)** (5 participantes, 17 raias, 8 fluxos de mensagem de runtime e 6 repositórios de dados cobrindo `P01..P22`) ou o recorte HTTP **[M00 — interação HTTP](as-is/M00.bpmn)**, e escolha uma operação nas tabelas abaixo.
A aplicação não executa vinte e dois processos em série. Uma chamada pode terminar no controle
de acesso, executar **uma** ferramenta ou falhar. Workers assíncronos (embeddings, nuvem, Dream,
watcher) rodam de forma independente; CI, harness e releases pertencem à engenharia, não ao ciclo
de uma memória.

Esta leitura descreve os processos desta revisão (`v0.24.1`), preservando o recorte original `M00` + `P01..P08`/`T01..T08` da base `f37722d9` e expandindo a cobertura AS-IS para todos os 22 domínios inventariados do repositório (`P09..P22` + `engram-repo-completo.bpmn`). A [matriz de rastreabilidade](rastreabilidade.md) associa
cada decisão selecionada a código, teste e limite da prova. A nota qualitativa do parecer
original não serve como métrica: o parecer teve acesso apenas a parte do XML.

- **Mapa mestre completo:** [`engram-repo-completo.bpmn`](engram-repo-completo.bpmn) — colaboração BPMN 2.0.2 unificada com clientes/SDKs/watcher, runtime/transportes/auth, núcleo de memória/busca/grafo/ingestão/inteligência, sincronização/portabilidade e engenharia/harness/CI/releases, referenciando todos os processos `P01..P22`.
- **Referência preservada:** [catálogo original](engram-processos.bpmn) e [PDF](engram-processos.pdf).
  O arquivo histórico tem oito participantes e respectivos processos, mas não mostra troca
  de mensagens entre eles. Não o interprete como oito serviços independentes.
- **AS-IS (`P01..P22` + `M00`):** leitura do código e de testes selecionados nos 22 domínios inventariados (módulos Rust, 6 binários, 3 crates incl. WASM, 2 SDKs Python/TS, harness e 16 workflows GitHub Actions). Inclui erros, guardas fail-closed e exceções reais do código, mas não modela cada uma das 254/301 ferramentas MCP isoladamente (por exemplo, o compartilhamento entre agentes `memory_share`/`memory_shared_poll`/`memory_share_ack` — handlers em `src/mcp/handlers/sync.rs` chamando os helpers `share_memory`/`poll_shared_memories`/`acknowledge_share` em `src/storage/queries/sync.rs` — aparece resumido no mapa mestre em `Lane_Delta`, sem detalhamento individual em `P05.bpmn`).
- **TO-BE (`T01..T08`):** propostas originais do recorte inicial. Os recortes incorporados na árvore local estão descritos abaixo. O diagrama proposto não comprova implementação.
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

### Cobertura AS-IS completa do repositório (`P09..P22`)

| Atual | Domínio e superfícies cobertas | Contrato AS-IS que importa |
|---|---|---|
| [P09 · Runtime e Transportes](as-is/P09.bpmn) | `engram-server`, `engram-cli`, `engram-bench` (4 suítes), `StorageLock`, SQLite WAL `v1..v49`, stdio/HTTP/Both/WS/gRPC, `counters`/`alerts`/`GET /health`/redação | `StorageLock` pré-abertura no servidor e em 4 subcomandos da CLI (`maintenance --apply`, `import markdown --confirm`, `snapshot load` não dry-run, `mine --watch`); demais mutantes da CLI e `engram-agent` não adquirem lock. `0600`/`O_NOFOLLOW`, migração `BEGIN IMMEDIATE` por passo, recusa de bind público sem chave e dreno supervisionado de 5 s (incluindo dreno cooperativo do scheduler sob demanda de `auto_consolidate.rs`). |
| [P10 · Auth, Identidades e Escopos](as-is/P10.bpmn) | `src/auth/`, `scoping`, `scope_grants`, `identity_links`, `agent_registry`, workspaces, `resources/*`, `prompts/*`, `notifications/progress` e catálogo MCP (`254/301` tools) | Argon2id/`eng_` SHA-256 em tempo constante, herança de ancestrais em 5 níveis sem vazar irmãos, `not_found` anti-IDOR (inclusive em `resources/read` e `resources/subscribe`), recusa de conflito de alias e `normalize_tool_output` ainda opt-in fora do `EngramHandler`. |
| [P11 · CRUD, Tiers, Blocos e Contexto](as-is/P11.bpmn) | `memory_get/list/update/delete(_batch)`, tiers/TTL, `memory_blocks`, `src/context/` (redutores e artefatos) | Revalidação de workspace em cadeias `supersedes`, savepoint por item no lote, invariantes `Daily`/`Permanent`, truncamento UTF-8 e redação fail-closed sem vazar bruto em bundles. |
| [P12 · Embeddings, HNSW, Meilisearch e WASM](as-is/P12.bpmn) | `src/embedding/`, fila SQL/hygiene, `hnsw`/`hnsw_sync`, RRF/MMR/`neural_rerank`, `meilisearch`, `engram-wasm` | Provedor sempre fora do lock SQLite (`EmbeddingCache` LRU existe apenas como API avulsa de stats/clear, sem integração ao hot path), HNSW isolado por `(model, dimensions, metric)` com checkpoint Adler-32 e backfill V-08, reranker neural fail-closed (`NEURAL_SCORING_IMPLEMENTED=false`) e `engram-wasm` puro sem I/O. |
| [P13 · Grafo, Temporal, DuckDB e Palácio](as-is/P13.bpmn) | `src/graph/` (`triplets`, `coactivation`, `communities`, `temporal`, `conflicts`, `duckdb_graph`), `auto_linker`, `src/spatial/` | `auto_apply` exige `scoped_write`, DuckDB lê apenas cópia `VACUUM INTO READ_ONLY` (Invariante #27), e Palácio grava em disco apenas sob permissão de escrita e rename atômico `0600`. |
| [P14 · Ingestão, PDF Worker e Multimodal](as-is/P14.bpmn) | `document_ingest`, `engram-pdf-worker`, `session_indexing`, `src/multimodal/` (visão/CLIP/Whisper/vídeo/screenshot), `media_assets` | Chunking em caracteres UTF-8 (Decisão #152), PDF limitado a 10 MiB no worker isolado (`env_clear()`, semáforo `4`, `rlimit`/`cap` 512 MiB e 64 MiB/stream; Markdown aceita `max_file_size` configurável). Em mídia, `ENGRAM_MEDIA_BASE_DIR` só confina quando definido (`memory_search_by_image` eleva a `maintenance` sem a variável); o teto de 50 MiB vale para `describe_image`, `search_by_image` e `ingest_media` (imagem/áudio/vídeo), enquanto Whisper/ffmpeg não têm teto de 50 MiB, `memory_upload_image` só recusa SQLite ativo (`fs::read`, sem `validate_media_path`) e captura recebe `app_name` direto. |
| [P15 · Hooks, Fila FIFO e Handoff](as-is/P15.bpmn) | `src/hooks/` (`SessionStart`/`PostToolUse`/`SessionEnd`/`Stop`), `pending_injections`, `session_handoff`, `project_context`, `handlers/harness/*`, `wake_up` | Eventos separados: `SessionStart` (`initialize`, drena até 50 FIFO) e `PostToolUse` (`tools/call` OK, reforça até 50 IDs) sob `resolve_hook_workspace`; `Stop` (`StopHandler`) retorna `Continue` sem guarda de escrita; no servidor padrão `SessionEnd` usa `policy_summary_only` (`auto_inject_next_session=false`, sem enfileirar), enquanto `SessionEndHandler::new` enfileira em `pending_injections`. Contexto, `scan_project` (`scan_parents=false`), handoff sem `<private>` e `harness_*` ficam separados. |
| [P16 · Dream, Consolidação, Jardinagem e Qualidade](as-is/P16.bpmn) | `src/dream/`, `consolidation_offline`, `auto_consolidate`, `gardening`, `context_quality`, `agent_writeback` | Nove fluxos independentes: `run_once_all` (`dream_locks` + `SavepointGuard`, enquanto `dry_run=true` sem workspace usa `run_once_all_dry_run` somente leitura sem lock), `DreamPipeline` (autorização de workspace efetivo, sem `dream_locks`, poda de `coactivation_edges` isolada por workspace via `weaken_unused_in_workspace`), `memory_consolidate_batch` report-only (B-1) + scheduler `auto_consolidate` sob máquina de estados serializada com dreno cooperativo, qualidade, jardinagem (`Conflict`), `dream_create`/`dream_eval_run`, `memory_agent_writeback` (dry-run ou `pending`), `dream_candidate_review` (`pending`/`accepted`/`edited` → `accepted`/`edited`/`rejected`/`archived`, sem `confirm=true`) e `dream_candidate_apply` (`confirm=true`/`dry_run` primeiro → `already_applied` idempotente → `accepted`/`edited` + planejamento de alvos → `dry_run` sem checar atividade ou execução transacional com checagem de alvo ativo em `expire`). |
| [P17 · Evolução, Política, Compressão e Roteamento](as-is/P17.bpmn) | `engram-agent` (`run`/`garden`), `agent_loop`, `memory_policy`, `memory_update`, `compression`/`aaak`, `src/routing/`, `council`/`digest` | `MemoryAgent::tick` (`engram-agent run`) não grava diretamente (já `engram-agent garden` sem `--preview` muta SQLite sem `StorageLock`); `memory_decay` recusa apply `> 1000` sem mudar `lifecycle_state`, AAAK Unicode-safe (Invariante #28), roteamento offline sem fallback silencioso (Invariante #34) e digest retendo bundle para restritos. |
| [P18 · Replicação WAL, Portabilidade e Atestação](as-is/P18.bpmn) | `wal_replication`/`wal_chain`/`wal_replay_guard`/`wal_recovery_staging`, `portability/markdown`, `snapshot`, `attestation` | Sete fluxos independentes: PITR WAL em cópia fechada (`preflight_replay` 64 GiB + staging `0600` + `verify_integrity` configurável) vs banco ativo via `VACUUM INTO`; Markdown com `O_NOFOLLOW` e bloqueio cross-workspace (`GHSA-6q7w-w273-gq6p`); criação `.egm` relativa a descritor (`fs_safe.rs`, publicação atômica `renameat`, guarda SQLite ativo na CLI/MCP, v1.1 `manifest.sig` + `payload.sig`, chaves opcionais sem `null`, `crossrefs` em lotes), `inspect` (descritor `O_NOFOLLOW|O_NONBLOCK`, orçamentos ZIP e `validate_header_consistency`, sem sig/hash) vs `load` (`<= 512 MiB` arquivo/agregado, `<= 32` externas / `<= 16` internas, `<= 256 MiB` por entrada, CLI `--decrypt-key-stdin` com `Zeroizing` per R-5.1.1 + `--verify-key`, `payload.sig` obrigatório em v1.1+ com exceção v1.0 testada, unicidade/integridade referencial pré-transação, `Isolate` atômico na transação, `Replace` via `delete_memory`, `Merge` com hash canônico recalculado e reativação de arestas retiradas em transação única, MCP+`attestation` apenas fora de `DryRun` via descritor regular `<= 100 MiB`) e cadeia Merkle/Ed25519 v2. |
| [P19 · Watcher, Realtime e Langfuse](as-is/P19.bpmn) | `engram-watcher`, `src/watcher/`, `src/realtime/` (`/ws`), SSE `/v1/events`, gRPC `Subscribe`, `src/integrations/langfuse.rs` (server-side) | Seis fluxos distintos: `engram-watcher` (fila `1.024`/`16 MiB` `Drop`, `id > 0`, dreno 500 ms); SSE `/v1/events` (Host/Origin/CORS + replay `Last-Event-Id` 500) e WS `/ws` (Bearer ou `anonymous_loopback()` em loopback keyless, allowlist `Origin` quando presente, live `1008`/`1009`); gRPC `Subscribe` (Bearer/anônimo + `authorize_subscription`, sem Origin/CORS/replay); Langfuse `try_from_env`/`try_new` (saída direta `.no_proxy()`, validação URL + `ValidatedDnsResolver` em tempo de conexão, `Policy::none()`, corpos `<= 16 MiB`, `validate_trace_id`, sem pânico), `langfuse_sync_status` local e `langfuse_connect` via `try_new` + prefixo UTF-8 char-safe. |
| [P20 · SDKs Python/TS e Contratos Cross-SDK](as-is/P20.bpmn) | `crates/engram-types`, `sdks/python/`, `sdks/typescript/`, `generate_mcp_reference.py`, `check-sdk-contract-alignment.py`, `check-advertised-contracts.py`, `check-public-claims.py` | JSON-RPC `tools/call` em `snake_case` (Python decodifica `CallToolResult`; TS valida erros e retorna envelope MCP bruto no sucesso), catraca zero-drift, inventário anunciado com SHA-256 de `types-baseline.txt` e validação de alegações públicas. |
| [P21 · Governança do Harness de Agentes](as-is/P21.bpmn) | `docs/harness/bin/*` (`bootstrap`, `doctor`, `run-offline-lane`, `sandbox-adapter`, `run-task`, `check-scope`, `record-evidence`, `review-gate`, `merge-gate`, `run-standing-checks`, `retention-manifest`) | Ciclo H1–H6 e O2/O4: lane offline de 13 suítes com pisos exatos, Docker endurecido sem fallback para o host, runner exclusivamente `fake`, recibo/script H1 fora da worktree e `merge-gate.py` read-only (nunca aprova nem faz merge). |
| [P22 · CI Remoto, Security Gate e Releases](as-is/P22.bpmn) | Todos os 16 workflows em `.github/workflows/*` (`ci`, `codeql`, `semgrep`, `gitleaks`, `agentshield`, `agentshield-loop`, `harness-contract`, `agent-evidence`, `standing-checks`, `nightly`, `quality-candidate`, `python-sdk-live`, `typescript-sdk-live`, `pages`, `release`, `sdk-release`) e checkers em `scripts/` | Seis fluxos por gatilho: em `ci.yml`, os 7 constituintes sempre convergem para `security-gate` (`if: always()`), e apenas `Test (ubuntu-latest)` declara `needs: [fmt, clippy, security-gate]` (sem `if: always()`, podendo ficar `skipped`); `Format`, `Clippy`, `Documentation`, PR auxiliares e `pages.yml` rodam em paralelo; `nightly.yml`/`quality-candidate.yml`/`standing-checks.yml` correm em gatilhos separados; `release.yml` (Core normal vs `homebrew_only=true`) e `sdk-release.yml` (PyPI/npm próprio) ficam isolados. |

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

### P09–P22 · cobertura dos domínios inventariados do repositório

- **Runtime, Auth e CRUD (`P09`–`P11`):** o arranque protege o SQLite com `StorageLock` (`flock`) antes de abrir/migrar até `v49`, mantém permissões por caminho sem soltar locks POSIX (Invariante #27) e drena escritores supervisionados em 5 s no encerramento (incluindo o scheduler cooperativo de `auto_consolidate.rs`) (`P09`). Identidades, aliases, escopos hierárquicos de 5 níveis e anti-IDOR complementam `P01` (`P10`). Leitura, atualização versionada, exclusão em lote com savepoints, promoção `Daily -> Permanent`, blocos e redação fail-closed de contexto operacional complementam `P02` (`P11`).
- **Indexação, Grafo e Ingestão (`P12`–`P14`):** a drenagem da fila de embeddings ocorre fora do lock SQLite e alimenta o HNSW isolado por `(model, dimensions, metric)` com checkpoint/backfill V-08 (`EmbeddingCache` LRU existe apenas como API avulsa de stats/clear; `meili-indexer` roda em worker independente), fusão RRF/MMR, reranker neural fail-closed e primitivas puras `engram-wasm` (`P12`). O grafo reúne triplas, auto-linker Hebbiano, temporal/conflitos, DuckDB sobre cópia `VACUUM INTO` e Palácio Espacial com escrita atômica (`P13`). Documentos usam chunking em caracteres (Decisão #152) e worker PDF isolado (`env_clear()`, semáforo `4`, `rlimit`/64 MiB; PDF limitado a 10 MiB, Markdown configurável via `max_file_size`); em mídia, `ENGRAM_MEDIA_BASE_DIR` confina apenas quando definido, o teto de 50 MiB aplica-se a `describe_image`/`search_by_image`/`ingest_media` (imagem/áudio/vídeo), enquanto Whisper/ffmpeg não têm teto de 50 MiB, `memory_upload_image` não passa por `validate_media_path` e captura recebe `app_name` direto (`P14`).
- **Hooks, Manutenção e Evolução (`P15`–`P17`):** hooks têm fluxos distintos (`SessionStart` no `initialize` e `PostToolUse` pós-`tools/call` OK sob `resolve_hook_workspace`; `Stop` sem guarda de escrita; `SessionEnd` padrão no servidor em `policy_summary_only` sem enfileirar vs `SessionEndHandler::new` enfileirando), separados de contexto, `scan_project` (`scan_parents=false`), handoff sem `<private>` e `harness_*` (`P15`). Em `P16`, `run_once_all` (`dream_locks`, com `run_once_all_dry_run` somente leitura quando `dry_run=true`), `DreamPipeline` (sem `dream_locks`, poda isolada por workspace), `memory_consolidate_batch` (report-only B-1) + scheduler cooperativo, qualidade, jardinagem, `dream_create`/`dream_eval_run`, `memory_agent_writeback`, `dream_candidate_review` (`accepted`/`edited`/`rejected`/`archived`) e `dream_candidate_apply` (`confirm=true`/`dry_run` → `already_applied` → `accepted`/`edited` + planejamento → `dry_run` ou aplicação transacional com `expire` validando alvo ativo) são independentes. Evolução agêntica (`MemoryAgent::tick`/`engram-agent run` sem escrita direta; `engram-agent garden` gravando direto sem `StorageLock`), política `heuristic-v1`, AAAK Unicode-safe (#28) e roteamento offline sem fallback silencioso (#34) completam a camada cognitiva (`P17`).
- **Portabilidade, Watcher e Clientes (`P18`–`P20`):** replicação WAL em cópia fechada (`preflight_replay` 64 GiB + staging `0600` + `verify_integrity` configurável) separa-se da recuperação do banco ativo via `VACUUM INTO`; Markdown usa `O_NOFOLLOW` e bloqueia sobrescrita cross-workspace (`GHSA-6q7w-w273-gq6p`); snapshots `.egm` separam criação relativa a descritor (`fs_safe.rs`, publicação atômica `renameat`, guarda SQLite ativo na CLI/MCP, v1.1 `manifest.sig` + `payload.sig`, chaves opcionais estritas sem `null`, `crossrefs` em lotes), `inspect` (descritor `O_NOFOLLOW|O_NONBLOCK`, orçamentos ZIP e `validate_header_consistency`) e `load` (`<= 512 MiB` arquivo/agregado, `<= 32` externas / `<= 16` internas, `<= 256 MiB` por entrada, CLI `--decrypt-key-stdin` com `Zeroizing` per R-5.1.1 + `--verify-key`, `payload.sig` obrigatório em v1.1+ com exceção v1.0 testada, integridade referencial pré-transação, `Isolate` atômico na transação, `Replace` via `delete_memory` e `Merge` com hash canônico e reativação de arestas retiradas em transação única, MCP+`attestation` apenas fora de `DryRun` via descritor regular `<= 100 MiB`) e cadeia Merkle/Ed25519 v2 (`P18`). `engram-watcher`, SSE (Host/Origin/CORS + replay 500), WS (Bearer ou `anonymous_loopback()` em loopback keyless; allowlist `Origin` se presente), gRPC `Subscribe` (Bearer/anônimo + `authorize_subscription`, sem Origin/CORS/replay) e Langfuse (`try_from_env`/`try_new` com saída direta `.no_proxy()`, `ValidatedDnsResolver`, `Policy::none()`, corpos limitados e `langfuse_connect` validado, mais `langfuse_sync_status` local) cobrem entradas e saídas contínuas (`P19`), enquanto `engram-types`, SDKs Python/TS e gates de contrato travam a superfície pública (`P20`).
- **Harness, CI Remoto e Releases (`P21`–`P22`):** além de `P07`/`P08`, o harness governa contexto H6, lane offline H2, sandbox Docker H3 sem fallback para o host, runner `fake` H4, revisão externa com recibo H1, `merge-gate.py` read-only H5 e rotinas O2/O4 (`P21`). Nos 16 workflows do GitHub Actions, os 7 constituintes de segurança sempre convergem para `security-gate` (`if: always()`), `Format`/`Clippy`/`Documentation`/PR auxiliares/`pages.yml` rodam em paralelo sem depender de `Security Gate`, apenas `Test (ubuntu-latest)` depende de `[fmt, clippy, security-gate]`, lanes noturnas/report-only rodam separadamente, e `release.yml` (Core normal vs `homebrew_only=true`) e `sdk-release.yml` (PyPI/npm) operam em fluxos distintos (`P22`).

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
inventário completo (`M00`, `P01..P22`, `T01..T08` e `engram-repo-completo.bpmn`), whitelist estrita de elementos BPMN permitidos (rejeitando gateways/elementos fora do perfil, como `parallelGateway`/`inclusiveGateway`), IDs, fluxo, alcançabilidade, tipo `exclusiveGateway` e saídas binárias fail-closed (`Não`/`Sim`) com isolamento/dominância das guardas críticas (`P01`, `P02`, `M00`, `ME_allow`, `P09..P22` e ordem/rótulos obrigatórios `P16_confirm_gate → P16_idem → P16_apply_gate → P16_dryrun_gate`), erros de borda,
mensagens interpool direcionais válidas (nunca gateways, `startEvent` como origem, `endEvent` como destino ou saída de nó de negativa), contrato fixo do mapa mestre (`5` participantes mapeados 1:1 a seus processos, `17` raias, `6` data stores com mapeamento exato de `dataStoreRef` e associações, 8 mensagens de runtime aprovadas, gateways e inventário exato de arestas `Counter` dos 5 processos sem atalhos, duplicações ou ciclos — incluindo `ME_authz → ME_allow → ME_dispatch/ME_deny → ME_join → ME_respond` e `MK_route → MK_domain_pick → 5 domínios → MK_domain_join → MK_result` isolados de boot, realtime e worker assíncrono), geometria DI positiva com contenção de raia e ancoragem de arestas, e matriz de rastreabilidade usando AST Python e scanners léxicos leves em stdlib para `.rs`/`.sh`/`.ts` (sem compilador completo; verificam atributos externos top-level em Rust, strings/regexes/template literals aninhados em TS, comentários e filas de heredocs em Shell) exigindo declaração de fonte distinta de declaração de teste diretamente anotada/nomeada (`CRITICAL_TRACES`). Não executam
os testes da matriz, não validam a aparência nem provam equivalência semântica com Rust.
A referência histórica `engram-processos.bpmn` fica fora desse perfil de manutenção.

Para verificar também o esquema XML, use uma cópia local aprovada do conjunto de XSDs
(BPMN20, Semantic, BPMNDI, DC e DI), com `BPMN_XSD_DIR` apontando para o diretório:

```sh
xmllint --nonet --noout --schema "$BPMN_XSD_DIR/BPMN20.xsd" \
  docs/architecture/engram-repo-completo.bpmn docs/architecture/engram-processos.bpmn \
  docs/architecture/as-is/*.bpmn docs/architecture/to-be/*.bpmn
```
