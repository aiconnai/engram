# Remediação pós-levantamento 2026-10-26 — log de progresso

Plano: [`plans/2026-10-26-remediation-plan.md`](../plans/2026-10-26-remediation-plan.md). Escopo:
[`SPEC.md`](../SPEC.md). Este é o log da sprint e o alvo do campo `Active plan`; ele registra o que a
frente WT5 (`chore/harness-live-state`) verificou. O estado das frentes WT1-WT4 e WT6 é do integrador.

## Autoridade e limites

- Owner, chat, 2026-10-26: "resolva tudo o mais paralelo possível" → 6 branches locais paralelas a
  partir de `08cb17a4`; o integrador mescla, roda o CI completo e finaliza SHAs em `progress.md`.
- Push, PR, merge, tag, release, publicação e remoção de branches/worktrees **não** estavam
  autorizados em 2026-10-26. Push, PRs e merges foram autorizados em 2026-10-27 (seção Publicação). [Negativo do harness](../WHAT_WE_DONT_DO.md).

## Registro retroativo de commits sem entrada de progresso

Esses commits não tocaram `progress.md` nem um log de sprint (INVARIANTS #7). A entrada abaixo é
posterior e só descreve o que o Git e os artefatos do repositório mostram.

| Commit | Data | Assunto | Evidência no repositório |
|---|---|---|---|
| `d922a60e` | 2026-10-21 | `fix(bench): resolve search benchmark review findings and align RFC 0003 report` | `benches/README.md`, `benches/search.rs` (+76/−27); sem código de produto. Sem artefato de review, sem receipt de sensores. |
| `e04d3307` | 2026-10-21 | `fix(mcp,search): harden search handlers, workspace auth, and SDK contracts` | 23 arquivos (+1132/−270): `src/mcp/handlers/search.rs`, `src/mcp/permission.rs`, `src/mcp/workspace_guard.rs`, busca/BM25/cache, SDKs Python/TS, `docs/MCP_TOOLS.md`, `tests/workspace_auth_enforcement_tests.rs` (+269). Mexe em superfície MCP e autorização: exigiria Review Canvas (GATES); não há canvas, review nem receipt. **Regressão de autorização** (ver abaixo). |
| `c9de7136` | 2026-10-23 | `docs(integrations): add shared decision-triage config and usage guide` | `decision-triage.json`, `docs/integrations/decision-triage.md`, `docs/integrations/README.md`, `AGENTS.md` (+1 linha). O corpo do commit afirma que nenhuma inferência paga foi feita e que o registro não autoriza gasto. Só local; publicar é decisão do owner. |
| `b29cd16c` | 2026-10-23 | `docs(integrations): document muse route for shared decision triage` | só `docs/integrations/decision-triage.md` (+15/−1). Só local. |

**Regressão de autorização em `e04d3307`** (achada pelo levantamento read-only de 2026-10-26;
diagnóstico e correção são da frente WT1, branch `fix/workspace-batch-auth`, **em andamento, não
corrigida nesta branch**): um principal restrito consegue escrever em workspace alheio via
`memory_create_batch` e `memory_ingest_fact_batch`. Hipótese de mecanismo a confirmar por WT1: o
commit trocou a coleta recursiva de `workspace` por leitura só do nível superior
(`requested_workspaces` em `src/mcp/permission.rs`), então workspaces por item de payloads em lote
deixam de ser verificados. Até o merge da correção, vale como risco ativo (`CLAUDE.md`,
`risk-register.yaml`).

Confirmações: `bd3cee13` (release `v0.24.0`, post-gate de outubro) tem entrada na lane P
(`progress/2026-10-05-improvement-lane-p.md`, "RELEASE & CLOSEOUT"). `08cb17a4` (sunset Turso) tem
log [`progress/2026-10-23-turso-sunset.md`](./2026-10-23-turso-sunset.md), canvas, pre-gate e dois
pareceres Sonnet (`v1` com marcador duplicado, inválido para o post-gate; `v2` com um marcador);
SPEC e `progress.md` foram atualizados no mesmo commit. O post-gate do sunset segue `PENDING`: não
há receipt humano.

## Evidência de sensores

- `.sensors-last` commitado em `08cb17a4`: `status=pass mode=full timestamp=2026-10-23T20:10:00Z
  duration_sec=310`, sem exclusões. `.sensors-log` termina com `2026-10-23T20:03:16Z full fail 395 s`
  (`offline_lane`: três testes de links de retomada, corrigidos) e `20:10:00Z full pass 310 s`.
  O receipt não carrega SHA de commit: foi gerado no candidato do sunset, antes das edições finais de
  metadados de progresso (o log do sunset registra o doctor e o teste de contexto repetidos depois).
- O parecer Sonnet `v2` não confirmou o término do segundo gate (log truncado em `offline_lane`);
  o integrador do sunset confirmou o exit 0 terminal. O leitor deve tratar o PASS como declaração do
  integrador, sustentada pelas linhas append-only de `.sensors-log`.
- `.sensors-log` não tem nenhuma linha entre `2026-09-03T13:11:41Z` (quick) e `2026-10-23`: os
  gates completos do programa de outubro (por exemplo `2026-10-05T19:07:34Z`, 328 s) existem só como
  prosa em `progress.md` na época ("receipts not committed").
- Nenhum sensor completo foi rodado para `d922a60e`, `e04d3307`, `c9de7136`, `b29cd16c` isolados, nem
  nesta sprint. A frente WT5 **não** rodou `sensors.sh` (ele reescreve receipts rastreados); o
  integrador roda o gate completo depois do merge.

## Entradas da frente WT5

Commits em `chore/harness-live-state` (SHAs finais: `git log chore/harness-live-state`; o
integrador os reescreve ao mesclar):

1. Canvas `2026-10-26-harness-script-fixes` (evidência, não aprovação).
2. `check-live-state.sh`: autoridade de review derivada do campo `Last review`; suíte
   `test-check-live-state.sh` com casos herméticos (v10 depois de v2, tarefa ativa com review própria,
   marcador FAIL, artefato `-pre`). A suíte nova falha contra o checker antigo (mutação conferida).
3. `bootstrap.sh`: o contador MCP passa a reconhecer arms `=> { cfg!(...) }` (256 ativas / 301, antes
   259); `CLAUDE.md` no lugar de `Claude.md` em bootstrap e `quarterly-audit.sh`.
4. Transição de sprint e campos vivos (este log, plano, `SPEC.md`, `progress.md`).
5. Demais itens: ver o plano, seção "Entregas da frente WT5".

Os scripts de `docs/harness/bin/*` alterados (itens 2 e 3) são process-critical e **não são
autoritativos** até haver review independente ou sign-off do owner (WHAT_WE_DONT_DO; GATES "Harness
Script Guard"). Nenhum reviewer, receipt ou PASS foi produzido por esta frente.

## Verificação final da frente WT5

Executado em `chore/harness-live-state` (2026-10-26), sem rede e sem `sensors.sh`:

| Verificação | Resultado |
|---|---|
| `bash docs/harness/bin/doctor.sh` | exit 0, `OK harness doctor`, 1 WARN esperado (`no review artifact found for active task`: a sprint ainda não tem review) |
| `bash docs/harness/bin/run-offline-lane.sh` | `OFFLINE_LANE: PASS components=12 checks=534`, todos os pisos exatos (`live_state` 44, `context_budget` 50) |
| `check-live-state.sh --progress docs/harness/progress.md` (estrito) | PASS com `Last commit` = HEAD antes do commit de refresh; repetido depois dele com `Last commit` = pai |
| `test-check-live-state.sh` | 44 asserções PASS com bash 3.2.57 e 5.3.15; a suíte nova **falha** contra o checker antigo |
| `test_context_budget.py` / `test_offline_lane.py` | 50 e 19 testes OK; o teste novo do contador **falha** contra o bootstrap antigo (`5 active / 8 total`) |
| `shellcheck -x` nos scripts alterados, `check-doc-links.py` nos docs alterados, `git diff --check` | PASS |
| `bootstrap.sh` | 42 linhas, `MCP tools (source): 256 active / 301 total` (conferido à mão: 301 − 45 tools sob `cfg!(feature)`) |
| `check-security-exceptions.py` com a config do CI | PASS (2 governed records) |

Não executado: `sensors.sh` completo (reescreve receipts rastreados; é do integrador), `cargo test`, smokes
com Docker real, qualquer escrita remota. O hook de pre-commit (`cargo fmt` + `clippy --all-features`) rodou em
cada commit; esta frente não altera código Rust.

## Achados fora do escopo (não corrigidos)

- `harness-risk-register.sh add` calcula mal o próximo id a partir de `RISK-0008` (aritmética octal com
  `0008`; de `0010` repetiria `RISK-0009`): `RISK-0009` foi criado com `--id` explícito. Lição em
  `ERRORS_AND_LESSONS.md`.
- `harness-risk-register.sh validate` falha até no arquivo de base com Ruby/Psych 4 (`updated_at` vira `Time`).
  A conferência foi feita com `YAML.safe_load(..., permitted_classes: [Time, Date])`: 9 entradas, scores consistentes.
- As duas correções são mudanças em `docs/harness/bin/*` (process-critical) e precisam de review independente.

## Integração (integrador, 2026-10-26)

Branch `remediation/integration` (worktree `.worktrees/rem-int`), base `08cb17a4`. Somente local: push, PR,
merge, tag, release, publicação e remoção de branches/worktrees seguem sem autorização do owner.

- **Onda 1** (merges sem conflito textual): `fix/supply-chain-2026-10` (WT2), `fix/workspace-batch-auth` (WT1),
  `fix/mcp-surface-honesty` (WT4), `fix/release-pipeline` (WT3), `docs/product-status` (WT6),
  `chore/harness-live-state` (WT5), `docs/claims-and-triage-trim` (WT8), `fix/hnsw-default-propagation` (WT7).
- **Correções pós-merge do integrador** (teste primeiro): fiação de `subscribe_as`/`unsubscribe_as` no servidor
  (`f53b75a0`); contador MCP do bootstrap a partir de `catalog::required_features` (`d76bceee`, 254/301);
  checks novos no job Documentation (`c8e1884d`); link intra-doc qualificado (`4134d28b`).
- **Gate que segurou** (`93fc8566`): o drift guard do merge-gate recusou `docs/contracts/advertised-surfaces.toml`
  num job obrigatório (política de CI fixada em `harness-hardening-v1`). A política não foi alterada; o check foi
  para o job não obrigatório `Advertised Contracts`. Proteger o baseline exige versionar a política (decisão do owner).
- **Revisão independente** (Sonnet, só leitura, não é receipt): WT1 revisado pelo integrador; R3 revisou WT2/WT4/WT7
  e `bin/*` sem achado crítico/alto. Achado médio (autoridade de review sem post da tarefa ativa) corrigido em
  `383b70a8`; achados baixos de HNSW encaminhados a WT9. R2: nada a portar de
  `claude/engram-improvement-plan-edb43d`; `wave4-todo24` (75a1e16e) descartável.
- **Onda 2**: `fix/security-followups` (WT10), `fix/log-redaction-sweep` (WT12),
  `docs/followups-and-harness-tools` (WT11), `fix/live-state-review-authority` (integrador),
  `fix/hnsw-followups` (WT9: `ENGRAM_HNSW_ENABLED`, reconcile com SQLite, compactação viva); docs/CHANGELOG em `7c2fc79c`.
- **Evidência**: `make ci` em `4134d28b` exit 0 (offline lane 12/534, 2319/2319 testes, docs/WASM ok);
  `cargo audit` 0 vulnerabilidades (aviso governado `ttf-parser`) e `cargo deny` ok em `c8e1884d` (lockfile igual
  depois); `make ci` em `932e9c8d` falhou só no `cargo doc` (link intra-doc), corrigido em `4134d28b`.
  `sensors.sh` não foi executado (receipt versionado; `Last sensors` segue 2026-10-23).
- **Padrões aplicados por decisão do owner (revisáveis)**: HNSW opt-in; federação marcada como não implementada;
  guia de decision-triage enxugado; remoção de SigV4a; DuckDB 1.5.6; reranker placeholder retorna erro;
  contagens de concorrentes sem fonte removidas.
- **Regressão pega pelo CI final** (`make ci` em `08ca8288`, 1 falha): o pré-check HTTP de `06666ae8` passou a aplicar o
  `_permission_mode` por chamada e devolvia HTTP 403 em vez de 200 + recusa no resultado (contrato
  `tests/canonical_journey`). Corrigido com teste primeiro: o pré-check de transporte deixa a auto-restrição para o
  dispatcher, que continua recusando. Links quebrados de `docs/GETTING_STARTED.md` (pré-existentes) corrigidos.

## Publicação (2026-10-27)

Owner, chat, 2026-10-27: autorizou o push e "um PR por frente"; escolheu a opção A (um merge por PR) e
autorizou o Claude a executar os merges, como exceção explícita à regra de merge humano só para esta
pilha: merge commit, só com os checks obrigatórios verdes no head exato, parar na primeira falha, sem
bypass de admin. GO de 5 h, até 09:35Z; tag, release, registries, deleções e settings ficaram de fora.

- **Pilha**: 19 PRs contra `main`, na ordem de merge. Simulação local antes do push (merge-tree com
  merge commits) limpa em todos os passos e árvore final idêntica à de `remediation/integration`.
  gitleaks no intervalo publicado: sem achados.
- **Cherry-picks para cada PR passar sozinho**: `cdcb093c` (= `4134d28b`, link intra-doc que quebrava o
  `Documentation`) no #247; `7a4357f3` (= `14a65a54`, recusa por `_permission_mode` volta ao resultado)
  no #255. Os commits originais mesclam como no-op no #262.
- **Ordem**: #246 primeiro (contém #244 e #245 e conserta Security Audit e Cargo Deny); depois cada PR foi
  atualizado com `main`, passou no CI e recebeu merge commit.
- **Atualização dos branches**: até o #253 pelo "Update branch" do GitHub. No #254 o GitHub acusou conflito
  falso (6 bases de merge, histórico cruzado); `git merge-tree` (ort) resolvia limpo e dava a árvore prevista
  na simulação. Do #254 em diante, cada branch foi atualizado localmente com merge-ort (primeiro pai = branch,
  segundo = `main`, a mesma forma do "Update branch") e enviado como fast-forward.

| PR | Branch | Merge no `main` |
|---|---|---|
| #244 | `fix/search-hardening-and-decision-triage` | marcado como mesclado junto com #246, 04:55Z |
| #245 | `codex/turso-sunset` | marcado como mesclado junto com #246, 04:55Z |
| #246 | `fix/supply-chain-2026-10` | merge commit `f383c837`, 04:55Z |
| #247 | `fix/workspace-batch-auth` | merge commit `f304bf51`, 05:17Z |
| #248 | `fix/mcp-surface-honesty` | merge commit `347324e8`, 05:34Z |
| #249 | `fix/release-pipeline` | merge commit `9203d8a1`, 05:53Z |
| #250 | `docs/product-status` | merge commit `489271ce`, 06:09Z |
| #251 | `chore/harness-live-state` | merge commit `8bfb79e4`, 06:24Z |
| #252 | `docs/claims-and-triage-trim` | merge commit `958bf5f5`, 06:42Z |
| #253 | `fix/hnsw-default-propagation` | merge commit `a197fcf8`, 07:00Z |
| #254 | `remediation/integrator-round-1` | merge commit `3e6687b7`, 07:18Z |
| #255 | `fix/security-followups` | merge commit `8b1eb9ab`, 07:33Z |
| #256 | `fix/log-redaction-sweep` | merge commit `2dca9f00`, 07:49Z |
| #257 | `docs/followups-and-harness-tools` | merge commit `d68f37ce`, 08:08Z |
| #258 | `fix/live-state-review-authority` | merge commit `88980be0`, 08:26Z |
| #259 | `fix/hnsw-followups` | merge commit `468e76a2`, 08:42Z |
| #260 | `remediation/integrator-round-2` | merge commit `976fbe8b`, 09:01Z |
| #261 | `docs/fix-getting-started-links` | contido no #262 (head `8ee32e87`); sem merge próprio para caber no prazo |
| #262 | `remediation/integration` | este commit entra por aqui (último da pilha) |

- **CI**: Security Audit e Cargo Deny voltaram a verde no `main` no push CI de `f304bf51` (após #247).
  Checks não obrigatórios que falharam durante a cadeia:
  - Python SDK installed-wheel live contract no #262 (1ª rodada, 04:32Z): conflito do `rustup` ao instalar `clippy` no runner; o re-run passou.
  - `Advertised Contracts` no #257, #258 e #259: o baseline das 9 variáveis documentadas pelo #257 só é regenerado em `127e3e89` (#260), como na integração. Exceção explícita, registrada em comentário no #257; voltou a passar no #260.
  - Runs de CI no `main` (push e agendados, incluindo um Nightly atrasado) foram cancelados durante a cadeia para liberar runners: cada árvore intermediária já tinha sido testada no PR. O CI do merge do #262 roda completo.
- **Live state**: `Last commit` = `976fbe8b` (merge do #260), primeiro pai do merge do #262.

## Follow-up Nightly e release (2026-10-27)

Novo GO do owner, chat: diagnosticar Nightly, corrigir defeitos confirmados e lacunas relevantes
de testes, resolver a proposta de verify-tag e preparar release e aviso de migração. Entregar
evidências e recomendação antes de publicar ou executar mudanças operacionais. Não renova
o GO histórico de push/PR/merge; sem tags de release, publicações, avisos enviados, deleções,
settings ou recibos humanos fabricados.

- Base: `2e84a59422b3659aaaf25c69dbe01b01ab321332`, checkout limpo; bootstrap e doctor executados.
- [Plano](../plans/2026-10-27-nightly-release-readiness.md),
  [canvas](../canvas/2026-10-27-nightly-release-readiness.md),
  [evidência](../audits/2026-10-27-nightly-release-readiness.md),
  [readiness](../../releases/v0.24.0-readiness.md).
- Bug confirmado: árvore de escopos achatada por ordenar reverso e depois consumir com pop;
  dois testes novos falharam antes do fix. Corrigida ordem; preservar órfãos e irmãos.
- Lacunas: Bearer vazio, diagnósticos, flags/caps/contadores de extração, filtros e persistência
  de auto-link. Miri mantém 20.000 casos nativos e interpreta prefixo de 256 do mesmo seed.
- `CHANGELOG.md`: remediação incorporada à seção 0.24.0 para entrar nas notas extraídas pelo
  workflow. Data é de preparação do candidato; publicação ainda pendente.
- Pre-gate manual gerou só prompt advisory (sem inferência paga). Review independente e
  receipt humano do candidato final pendentes; não há post-gate PASS desta sessão.

- Fechamento técnico local: make ci PASS (2351 testes, 2 skips preexistentes, offline 12/536);
  Miri PASS (5 filtros, 16 testes, texto 80 s); reexecução focada 18 caught / 0 missed /
  4 timeouts (um ramo redundante removido). O Nightly ainda exige disposição dos timeouts.
- Matriz reobservada integralmente em 2026-10-27T18:14:43Z (todas as verificações PASS).
  SDKs empacotados localmente; proposta de confiança de assinatura e aviso preparados.
  Recomendação: segurar publicação; integrar/revisar o candidato, resolver timeouts e
  provisionamento de assinatura, obter receipts humanos e dry-runs no SHA final.

- Preparação de artefatos encontrou defeitos adicionais confirmados: `--write-metadata npm`
  procurava SDK `npm` onde a matriz declara `typescript`; retries incluíam o próprio metadata
  no hash. Teste primeiro reproduziu ambos, helper corrigido, 12 testes + shellcheck PASS.
  CI repetido para incluir o fix; geração dos metadados reais passa nos dois canais.
- Instalação limpa dos SDKs PASS após corrigir o helper; artefatos vinculados ao SHA
  de origem dos SDKs `2e84a594` (árvore SDK inalterada). Republicação exige artefatos
  refeitos no SHA integrado final. Crates conjuntos empacotam; verificação de staging
  encontra erro interno do Cargo 1.96; fontes extraídos compilam com patch local de types.

## Resolução consolidada local (2026-10-29)

Execução local em `fix/resolve-all-2026-10-29` (sobre `21cf80e9`, `origin/main` `2e84a594`) do
[plano consolidado](../plans/2026-10-27-repository-execution-plan.md) e dos 5 lotes da auditoria
`/code-review-rm`, mantendo todos os limites estritamente locais (sem push, PR, merge, tag,
release, publicação em registries, remoção de branches/worktrees ou inferência paga):

- **R1 (`src/text_util.rs`)**: `floor_char_boundary` / `ceil_char_boundary` delegados à stdlib e
  `LowercaseIndex::find_window` reescrito com `split_first()`. `cargo-mutants --no-config --file src/text_util.rs`
  passou com **42/42 mutantes detectados, 0 missed, 0 timeouts**.
- **R3 (release tag verification fail-closed)**: adicionados [`allowed-signers`](../../releases/allowed-signers),
  `scripts/verify-release-tag.sh`, materialização de `origin/main:scripts/verify-release-tag.sh` em
  `.github/workflows/sdk-release.yml` e 14 testes herméticos em `scripts/test_sdk_release_workflow.py`
  (recusa allowlist vazia/placeholder, substituição do verificador na tag e auto-autorização pelo commit da tag).
- **R4 / R5 / R7**: empacotamento local conjunto `cargo package -p engram-types -p engram-core --registry crates-io --offline`
  PASS; artefatos SDK `0.7.0` + contrato `--live` revalidados no SHA final; claims `"100% offline"`
  qualificados em `README.md` e `docs/index.html`; documentos de levantamento/plano de `2026-10-27`
  incorporados e reconciliados com [`v0.24.0-readiness.md`](../../releases/v0.24.0-readiness.md) e
  [`2026-10-27-nightly-release-readiness.md`](../audits/2026-10-27-nightly-release-readiness.md).
- **C1 (portabilidade Markdown RFC 0004)**: CLI `engram-cli import markdown`, `ImportOptions::default()`,
  resposta MCP (`"dry_run"`), SDK Python (`vault_import(..., confirm=False)`) e SDK TypeScript (`confirm?: boolean`)
  alinhados ao modo seguro de review/dry-run por default.
- **H1 / Q1 / H2**: reconciliados `docs/harness/risk-register.yaml`,
  [`2026-10-26-deferred-review-minors.md`](../known-issues/2026-10-26-deferred-review-minors.md) e
  [`retrieval-performance-policy.md`](../../quality/retrieval-performance-policy.md); `merge_gate_ci.py` e
  `merge-gate.py` endurecidos para falhar fechado (`CiRefusal`) quando `git show` da base falha
  (`FLOOR_MERGE_GATE=50`), documentados no [canvas](../canvas/2026-10-29-resolve-all.md).
- **S1 + Unidades 1–5 (runtime, pool SQLite, sync, lifecycle/retenção, consolidação e ingestão)**:
  - `src/bin/server.rs` (timeouts HTTP sem leak, hook budget/truncation UTF-8, `workspace` scoping),
    `src/storage/connection.rs` (`available_connections`, recovery de pool, cleanup de sidecars WAL/SHM),
    `src/storage/active_artifacts.rs` + `src/sync/worker.rs` + `src/sync/cloud.rs` (dedup/cap de
    `last_error` em crash-loop, guarda contra overwrite de DB ativo e `TempDownloadGuard` RAII) e
    `src/multimodal/process.rs` (retry em `EINTR`).
  - Anti-IDOR em 9 tools MCP by-id (`src/mcp/workspace_guard.rs` + handlers de lifecycle/policy +
    [`workspace-operation-matrix.md`](../../security/workspace-operation-matrix.md)), validação estrita e
    escopo por workspace em `src/storage/queries/retention.rs`, e alinhamento 4-way MCP/SDKs
    (`check-sdk-contract-alignment.py` com 0 drift).
  - `src/intelligence/consolidation_offline.rs` + `src/mcp/handlers/compression.rs` (timestamps
    RFC3339 ms válidos, `preview_with_strategy` puro em `dry_run`, savepoint por grupo, filtro de
    `word_sets` vazios/`transcript_chunk`/expiradas) e `src/intelligence/document_ingest.rs`
    (chunking por índice de `char`, Markdown multi-bloco/tabelas, dedup intra-documento e buffer UTF-8
    por página em `BoundedPdfText`).
- **Revisão independente `R2` + Harness Script Guard**: subagente read-only independente revisou todo o
  intervalo `origin/main` (`2e84a594`) até os commits `6aed4f28..56458055` em 3 rodadas e concluiu com
  veredito **`PASS`** (0 achados abertos; **`PASS`** em `docs/harness/bin/*`). Parecer de agente não
  substitui sign-off/receipt humano antes de merge.
- **Pendências exclusivas do owner (em 2026-10-29)**: provisionar chave SSH pública real em
  `docs/releases/allowed-signers`, autorizar push/PR/merge para `main`, emitir receipts humanos de
  post-gate e criar tag assinada `v0.24.0` para disparo de publicação nos registries.

## Provisionamento de signer SSH e abertura de PR (2026-10-30)

Novo GO explícito do owner no chat (`2026-10-30`):
1. Provisionar a chave pública SSH ativa do owner (`ron@ldinho.com.br`,
   `SHA256:iinTT0HVuDeNCuJab1vXYI8fvRc/IPvR2Xx3LYhJLXA`) em
   [`docs/releases/allowed-signers`](../../releases/allowed-signers) — commitada em `82f79bed` e
   validada por `scripts/test_sdk_release_workflow.py` (**14/14 PASS**, cobrindo recusa fail-closed
   para arquivo só com comentários e `ssh-keygen -Y match-principals` no trust store commitado).
2. Executar `git push -u origin fix/resolve-all-2026-10-29` e abrir PR contra `main` para validação
   do CI remoto e revisão humana.
3. **Limites mantidos**: merge do PR, criação de tag/GitHub Release (`v0.24.0`), publicação em
   crates.io/PyPI/npm, remoção de branches/worktrees e inferência paga seguem **não** autorizados.

## P0 export Markdown autorizado — 2026-11-01

Owner autorizou seguir no hotfix separado, sobre origin/main revalidada `2e84a594`, branch local
`fix/markdown-export-safety`. Tag 0.24.0 aguarda resultado; sem push/PR/merge/tag/publicação ou dados
reais autorizados. [Log](2026-11-01-markdown-export-safety.md),
[canvas](../canvas/2026-11-01-markdown-export-safety.md), RISK-0010 open. Checkout principal e
documentos do programa de evolução não foram incorporados ao hotfix. Regressores RED e candidato
local corrigido em verificação; revisão nova/post-gate pendentes, sem aprovação retroativa.


P0: full final PASS em `2026-11-01T09:02:00Z`, 515 s, sem exclusões, depois de dois achados
de revisão (ACL macOS e timestamps) reproduzidos/corrigidos. 78 testes Markdown e 23 integrações
passam. Parecer estático v2 sem novo defeito concreto não é aprovação formal ou receipt humano.
RISK-0010 open até integração/fechamento; sem tag/push/PR/merge. Commit local em preparação.


Código P0 commitado localmente em `0cd2d2d562bb514ac9870a1e2e8e3f657d9feaa4`; hook passou habilitado.
Quinze blobs do commit correspondem ao snapshot estático v2; live-state estrito PASS e worktree
limpa antes do fechamento documental. Sem push/PR/merge/tag; formal post-gate/receipt e integração
no candidato de release continuam pendentes, RISK-0010 open.


### Follow-up Markdown, 2026-11-01

Export local `9bca4efa`: tags codificadas, sincronização por lote, decoder público, testes RED/GREEN,
review estático com um achado corrigido e 11 hashes reconciliados; Linux nativo 81+22 PASS (1 probe
manual ignorado), sensores full PASS/459 s sem exclusões. Log próprio markdown-portability-followup.
Import RISK-0011 em branch própria; tag aguarda bloqueantes, sem push/PR/merge/publicação.


### Candidato separado import, 2026-11-01

RISK-0011: guard de raiz/mode, reader ancorado/limitado sem links, autorização por workspace persistido
com classificação/aplicação no mesmo TX. RED2PASS/12FAIL antes da correção; review detectou parser/tab
e resultado pós-commit, ambos corrigidos com reprodução e GREEN. 100 testes Markdown + integrações
G1/vault/routing verdes; Linux arm64 100+25 PASS (probe/helper declarados). Full PASS/422s sem exclusões,
CI complementar13PASS; baseline documental de ENGRAM_EXPORT_BASE_DIR atualizado sem supressões.
Log próprio 2026-11-01-markdown-import-safety, outputs crus e hashes. Candidato local sobre9bca4efa;
formal post-gate/receipt humano e integração pendentes. Nenhum merge/tag/publicação nesta retomada.


## Candidato integrado local, 2026-11-01

Integração646636f6 +1faa5c6f mantém79889460, todos os fixes da remediação e o hardening Markdown.
Raiz/IDOR/unknown preservados; reader omite metadados e lixeira ocultos, MCP responde dry_run.
Testes focais103+CLI3/G1/vault e SDKs verdes, gates do combinado ainda pendentes.
[Log próprio](2026-11-01-markdown-release-integration.md); formal post-gate/receipt humano pendentes,
sem publicação/merge de main/tag. Planejamento sujo no checkout principal permanece preservado.


### Verificação do combinado9040153b

Full novo PASS em2026-11-02T00:19:12Z (01/11 local),422s, sem exclusões; executou sobre o merge
commitado9040153b, não sobre uma branch isolada. CLI real3PASS/7invocações (semconfirm não altera
estado lógico; confirm aplica2; flagsconflitantes recusam antes doDB). ComplementoCI14comandosPASS.
Linux arm64/Rust1.97.1:103Markdown+29integraçõesPASS (probe/helper explícitos), SDKPython2 eTS4+types.
Review estático corrigiu perda de história documental; formal post-gate/receipt humano permanecem
pendentes. Handoff altera só metadados, sem fonte executável nova depois dos gates.


## Markdown portability architecture — 2026-11-02

Owner approved local implementation after Q1–Q3/design confirmation. Isolated
branch refactor/markdown-portability-core based on integrated60ed4eec. Preserve
contracts and safety; [task evidence](2026-11-02-markdown-portability-core.md).

Markdown architecture: implementação0da56ffc em branch própria, full PASS410s
(2026-11-02T16:51:50Z),112+20 testes focais PASS, duas opiniões estáticas sem
achados. [Evidência](2026-11-02-markdown-portability-core.md). Post-gate formal
PENDING por revisão/receipt ausentes; publicação não ampliada.


Markdown handoff (owner: "fix all",2026-11-02): persistido o parecer Terra6.1/high
PASS e override do Sonnet. Produto igual a0da56ffc; nenhum defeito novo identificado.
Pendência do gate agora é receipt humano; procedimento guiado externo preparado.
[Estado atual](2026-11-02-markdown-portability-core.md#current-handoff-status).

## Cloud download cancellation — 2026-11-04

Task: cloud-download-cancellation; base d9915e992c375751c3b88c5f5577f113b188a4bb.
PR #264 is published; all six required checks and ten PR workflows passed on that
base. Ronaldo's renewed H1 receipt covers60ed4eec..d9915e99, verified on2026-11-03;
it does not authorize a later HEAD or merge. Historical handoff entries above retain
their original dates and pending states.

The requested xhigh two-axis review of main2e84a594..d9915e99 found Standards0 and
Spec1MED: cancelling a queued Tokio file open can outlive the future-owned cleanup
guard and create an orphan temporary afterward. Owner requested this fix in chat.
[Plan](../plans/2026-11-04-cloud-download-cancellation.md) and
[canvas](../canvas/2026-11-04-cloud-download-cancellation.md) define the bounded change.

The regression exercises the real offline CloudStorage download with one blocking
worker and channel barriers, including completion of create_dir_all before queuing
file preparation. No sleeps, real credentials or remote object store are used.
RED: the new queued-open regression ran exactly one test and failed on the orphan
`.download-*.tmp` (0.01s). GREEN: the same test passed after the ownership fix;
all37 cloud tests then passed (0.65s), including queued preparation, an undelivered
prepared result and a commit already queued at cancellation. The last case may
finish a complete replacement; the first two preserve the original destination.

Preparation and commit now own the guard inside blocking work or its result;
file handles close before cleanup, and ownership starts only after exclusive
creation. The existing downloaded Vec is moved, not copied. Public signatures,
mode preservation, encryption and SQLite guards remain unchanged.

An initial unsupported `--no-default-features --features cloud` compilation failed
on the existing reqwest import; no behavior result is claimed for it. Focused
verification uses defaults plus cloud. Cloud all-targets Clippy and formatting
passed. Full sensors PASS on2026-11-04T19:04:50Z in389s, without exclusions:
required-feature Clippy/tests, server/watcher, WASM, rustdoc, MCP reference,
offline harness lane, PR-title fixtures and doctor. The existing warning about
the broader remediation review remains; negative title fixtures intentionally
print FAIL while the aggregate result is PASS. The tracked-tree secret scan passed.

Independent xhigh static review returned PASS on the working patch. Source hashes
still match that snapshot: cloud.rs fc2588322f14a97f8ce4e10bfeea722f51af4d6e1e2d4f00c7040710f910288d;
cloud_tests_failure.rs 7126d98a2f6d19f13b4196b0b66076a8e961daa079da412a61dd81850b05bdcb.
These are static-review/test observations, not a final-commit approval or receipt.
After freezing, rebind the review to the actual HEAD and preserve the opinion plus
the human-only completion procedure in ignored local artifacts. The new receipt
and remote CI are pending at this committed handoff; merge/release remain separate.

## Release validation and SDK dry-run — 2026-11-05

Task:sdk-release-dry-run. Owner authorized the three post-merge validation steps.
Main7ca7a9b8 contains PR264, merge explicitly approved despite disclosed H5 refusal;
the cloud H1 receipt was separately verified for d9915e99..3bffe826. No H5 eligible
verdict or broader receipt is inferred. Historical pending entries remain snapshots.

Main CI and both live SDK workflows passed. Manual Nightly41966511833 and SDK
dry-run41966515107 bind to7ca7a9b8. Both Rust crates passed verified offline packaging
from a clean target; registry/channel observations match the matrix at04:16:20Z.
The SDK dry-run failed on two confirmed release-only paths. The bounded candidate
fixes parser compatibility and artifact-path resolution; real RED/GREEN reproductions
and15 passing workflow tests are recorded in the
[audit](../audits/2026-11-05-release-validation.md). Full fix sensors passed at2026-11-05T04:42:56Z in409s without exclusions,
after repairing the required negative-scope link and retaining the initial failure.
Real local package installs/live checks and104 TypeScript tests also passed.
Nightly mutation outcome, frozen review/H1 and corrected remote dry-run remain
pending. No release operation.

## Release closeout — 2026-11-07

Owner requested execution of the updated assessment. New isolated branch
fix/release-closeout-2026-11-07 starts at SDK fix2c7544db over main7ca7a9b8;
old worktrees/planning files are preserved. [Plan](../plans/2026-11-07-release-closeout.md),
[canvas](../canvas/2026-11-07-release-closeout.md),
[evidence](../audits/2026-11-07-release-closeout.md),
[evolution v4](../plans/2026-11-07-engram-evolution-plan-v4.md).

The07/11 assessment confirmed full manual Nightly41966511833 terminal PASS with
seven successful jobs including mutations, plus current CI/Standing and live SDKs
on main. Scheduled Nightly skipped mutations; scopes are preserved separately.
The SDK remote dry-run remains failed and its local correction is not upstream.

Independent static Terra/xhigh inspection found CDPATH contamination in the new
artifact-dir canonicalization. Existing test reproduced failure with CDPATH=.;
the extended real-npm regression failed for dot and a competing search directory.
Clear CDPATH for that cd; full15 workflow tests then passed. Packaging floor and
publication guards unchanged. The new bytes need new review/H1, not the old bundle.

Step6 architecture/template cleanup integrated selectively; evidence/plan/risk
states reconciled without replacing historical reviews. Main Markdown fixes are
integrated; publication and formal risk closure remain separate. Release notice
preparation includes cache-clear plus Markdown import/export changes. No notices,
tag, registry upload, GitHub setting or deletion performed. Final local checks
and human-only completion are recorded in the evidence report as they finish.

Closeout checks: Python wheel/sdist+Twine PASS; TypeScript type/build/104tests PASS;
artifact-backed installed verifier PASS (Python happy1PASS/2unselected, npm CRUD,
wrong-auth and cross-workspace negatives). Initial sandbox socket/cache/Git-link
limitations were rerun with the required permissions, not exclusions or code fixes.
The first full sensor failed545s at15:34:14Z only because Last evidence lacked its
required active-log link. Link restored; focused50 context tests PASS. Keep the
first fail in sensor history and execute the full retry. Fresh registry checks PASS.

Full retry finished PASS at2026-11-07T15:46:02Z,417s, without exclusions, after the
evidence pointer fix; all deterministic stages/doctor passed. The existing review
warning and negative-title fixture failures are expected outputs, not skipped gates.
Final metadata/review/commit binding follows; no human receipt or remote success
is inferred from this local PASS.

## Release execution — missing artifact signer, 2026-11-07

PR265 merged as85502ad8 after owner instruction; tree matches reviewed69777156.
Owner then requested release. SDK dry-run42430284800 PASS on that exact merge.
Core dry-run42430325179 reached bundle creation and failed: missing
scripts/sign-candidate-manifest.sh, removed in3128d444 but later called by64d515fc.
No tag/publication. Isolated fix branch restores the interface and adds actual bundle
CLI regressions to the existing PDF packaging tests. Canvas records limits.

Protected release-github/release-pypi/release-npm environments were absent on read-only
inspection; proposed settings await their separate owner decision. Signing probe
matched the allowed owner SSH fingerprint without creating a tag. Cargo1.96 multi-crate
packaging fails offline even in a tiny independent workspace; the same probe passes
with index access. Full real archives are being verified online, without upload.

Regression RED: the real bundle CLI failed4/4 target subcases on the missing helper.
GREEN: restored RSA envelope v1 helper, fail-closed schema/digest/signature checks,
private ephemeral keys and EXIT cleanup; all17 packaging tests PASS in2.328s.
Tests cover actual create/verify for four target layouts, tampering/malformed envelopes,
no key-temp leaks and rejection without GitHub identity attestation in trusted mode.
Existing GitHub provenance verification is unchanged. ShellCheck and syntax PASS.
Cargo verified both real archives online with --locked on85502ad8 (exit0); both
offline attempts retained as failures, and a separate minimal workspace reproduces
the Cargo offline-only issue. No --no-verify, publication or source workaround used.

Full da correção: PASS em2026-11-08T00:57:42Z,406s, sem exclusões. Negative-title
fixtures imprimem FAIL esperado; agregado PASS. Doctor conserva WARN histórico da
tarefa ativa. Static peer review dos sete paths congelados não encontrou defeito;
nenhuma atestação de modelo/custo ou max é inferida. Leitura posterior da readiness
corrige a recomendação offline à luz do repro mínimo e da verificação online real.
O snapshot inicial era apenas de leitura (modo físico644); nova captura preserva os
modos declarados, incluindo755 do helper, antes do bind final. Fontes executáveis
permanecem iguais aos testes17 e ao full; somente evidências/docs atualizadas depois.
Core dry-run42430325179 terminou FAILURE nos quatro alvos pelo helper ausente;
nenhuma release foi criada. O candidato corrigido requer novo H1 e nova matriz.

Post-full metadata check initially failed because Last live-state check used generic
wording instead of the required checker invocation. Restored the literal CLI path;
reran doctor/strict and the focused context-budget checks without changing tests
or executable source. This was a post-full metadata failure, not a suppressed sensor.

The first focused context-budget run after those metadata edits returned49PASS/1FAIL:
Limites omitted the literal push/merge boundary required by the unchanged fixture.
Restored that boundary wording and reran the same50 tests; no test weakening.

Final context-budget rerun:50/50PASS in14.469s. Doctor and strict live-state PASS
after restoring the required literal CLI and push/merge boundaries. Full sensor
receipt remains406s with source/test hashes unchanged; no sensor exclusion.

## RUSTSEC-2026-0459 rusqlite update — 2026-11-10

Task: rusqlite-rustsec-2026-0459, branch claude/friendly-goldberg-b9b1cd from main 85502ad8.
Delegated by the 2026-11-09 read-only review; the owner has not authorized push, PR, merge,
tag or publication. Before the change `cargo audit` reported 1 vulnerability and
`cargo deny check advisories` FAILED on libsqlite3-sys 0.28.0 in both lockfiles.

Primary source read first: rusqlite GitHub release notes v0.32.0 to v0.41.1. Relevant breaks:
0.35 rejects multi-statement SQL in `execute`/`prepare`; 0.38 makes `u64`/`usize`
`ToSql`/`FromSql` (`fallible_uint`) and the statement cache (`cache`) opt-in; 0.41 turns
`column_names` into an iterator (unused here) and declares Rust 1.89 (toolchain is 1.96.0).

Change: `rusqlite = 0.41` with `default-features = false` and features `bundled`, `vtab`,
`functions`, `trace`, `cache`, `fallible_uint`. Lock: rusqlite 0.41.1, libsqlite3-sys 0.39.1
(SQLite 3.45.0 to 3.54.1), hashlink 0.12.2. With default features the wasm-only
`sqlite-wasm-rs`/`rsqlite-vfs` stack would enter the lock and force thiserror 2.0.21; turning
them off (0.31 had none) avoids that. Cargo's re-resolution also moved three `socket2` edges
(hyper-util, quinn, quinn-udp) from 0.5.10 to the already-locked 0.6.5; those edges were
restored by hand and `cargo metadata --locked` accepts the result, so no unrelated package
changes. `fuzz/Cargo.lock` additionally resynced with the root manifest (rustix,
linux-raw-sys, foldhash, hashbrown 0.17.1; ahash dropped). Bundled compile flags differ only by
the removed `SQLITE_ENABLE_MEMORY_MANAGEMENT` and the obsolete `SQLITE_ENABLE_STAT2`.

No `src/` production change. The first full sensors run FAILED at 2026-11-10T05:13:59Z (175s):
4 `storage::feedback` unit tests passed a three-statement DDL constant to `conn.execute`
(1845 passed). Older rusqlite silently ran only the first statement; the test setup now uses
`execute_batch`, as production does in `search/utility.rs`. A scan of literal and constant SQL
passed to `execute`/`prepare`/`query_row` in `src/`, `tests/` and `benches/` found no other site.

Evidence after the fix: full sensors PASS at 2026-11-10T05:22:27Z, 484s, no exclusions.
`cargo audit` (root and `--file fuzz/Cargo.lock`): 0 vulnerabilities, only the governed
allowed warnings. `cargo deny check advisories bans licenses sources` on the root: all ok.
`tests/storage_posix_lock_regression_tests.rs` 8 passed/1 ignored and
`tests/storage_concurrency_regression_tests.rs` 7 passed; `cargo check --locked` in `fuzz/` ok.

Not run: `duckdb-graph`/`full` feature builds (duckdb links libduckdb-sys, not libsqlite3-sys;
`cargo tree -i libsqlite3-sys` shows rusqlite as the only dependent), the `benches/search.rs`
sqlite-vec benchmark at runtime (it compiles under clippy `--all-targets`), Linux and remote CI.
Pre-existing and unrelated: `cargo deny --manifest-path fuzz/Cargo.toml check licenses` fails on
the unlicensed `engram-fuzz` and libfuzzer-sys NCSA; CI only audits that lockfile.
No Review Canvas; independent review and human H1 receipt are pending, as is every remote step.

## Keyless HTTP and read-only authorization — 2026-11-10

Task: keyless-http-authz-2026-11-10, branch claude/revise-e-avalie-62b8e4 from main 85502ad8.
Origin: findings A-1 to A-4 of the 2026-11-10 read-only review. The owner authorized the fix
commit, then push and PR of this branch (chat, 2026-11-10); merge stays a separate decision.
[Canvas](../canvas/2026-11-10-keyless-http-authz.md).

`7a572e15` closes: `palace_visualize` with `output_path` now needs the Markdown export mode and
refuses paths outside `ENGRAM_EXPORT_BASE_DIR` before creating directories (A-1); an unnamed
`/v1/events` stream is confined to `default` for a restricted principal (A-2);
`memory_build_context` depth expansion stays in the searched and readable workspace (A-3); a
keyless HTTP server refuses `Host`/`Origin` that do not name this machine, with
`ENGRAM_HTTP_ALLOWED_HOSTS` and `ENGRAM_CORS_ORIGINS` as allowlists (A-4). `1b92dc93` adds the
duplicate/malformed header and `Origin: null` test. The tests were written with the fix, not
before it; no RED step was observed.

Verification on the candidate tree: clippy `-D warnings` and nextest with
`CI_REQUIRED_FEATURES` (2437 passed, 3 skipped); full sensors PASS at 2026-11-10T05:58:38Z,
587s, without exclusions. Not done: a browser DNS-rebinding exercise. Known limits are in the
canvas (stdio without a permission mode still writes anywhere; check-then-write race;
`include_graph` neighbour IDs). Independent post-review and the human H1 receipt are pending;
no remote success is inferred from this local PASS.

After merging main `984ced80` (PR #266 and #267, rusqlite 0.41.1) into the branch as
`09afe27f`, the full sensors rerun PASSED at 2026-11-10T07:10:28Z, 940s, without exclusions.

## Honest consolidation and embedding migrate — 2026-11-10

Task: honest-consolidation-and-migration-2026-11-10, branch
fix/honest-consolidation-and-migration from main 85502ad8. Origin: findings B-1 and B-2 of the
2026-11-10 read-only review. Owner decision (chat, 2026-11-10): downgrade both to honest
reporting now; implement the real operations after the release.
[Canvas](../canvas/2026-11-10-honest-consolidation-and-migration.md).

`4e8bb283`: `memory_consolidate_batch` and the scheduler tick are report-only. Every report is
a dry run, the response adds `applied: false` and a `note`, and no `consolidation` enrichment
events are emitted. A failure to persist the report is logged (redacted) instead of dropped.
`memory_embedding_migrate` without `dry_run` returns an error and writes nothing; its dry-run
count surfaces storage errors. Tool descriptions, `docs/MCP_TOOLS.md`, the SDK doc comments and
the `CHANGELOG.md` `Fixed` section are updated; no tool name, schema key or SDK signature
changed. Tests were written first, and RED was observed on all three behaviour tests before
the fix.

Full sensors PASS at 2026-11-10T06:31:13Z, 984s, without exclusions; advertised-contracts and
public-claims PASS. Independent post-review and the human H1 receipt are pending.

## Pre-v0.24.0 review remediation (Option A) — 2026-11-13

Task: `remediation-2026-10-26` (`pre-v0.24.0-remediation`), branch `fix/pre-v0.24.0-remediation`
from `origin/main` `37ef480a334f82e0867c4446365834ed5bb472ea` (after PRs `#266`–`#276` merged on
`main`). Owner selected Option A (`Node >= 22.12`, isolated worktree, full local gates, branch push
and single PR creation, stopping before `H1` merge and `v0.24.0` tag/advisory/registry publication).
[Canvas](../canvas/2026-11-12-pre-v0.24.0-remediation.md); independent post-review:
[`2026-11-13-remediation-2026-10-26-post.md`](../reviews/2026-11-13-remediation-2026-10-26-post.md).

`fdfd41ce` closes all 13 findings from the `85502ad8..37ef480a` release-readiness review plus
remaining pre-`v0.24.0` security/scope blockers (`deep-001`..`003`, `deep-005`, `deep-006`,
`contracts-001`..`003`, `shallow-003`, `shallow-007`, `shallow-009`, `GHSA-6q7w-w273-gq6p` Markdown
import cross-workspace ID overwrite guard, `A-5` `memory_search_by_image` `ENGRAM_MEDIA_BASE_DIR`
confinement + pre-canonicalize active SQLite artifact refusal, `A-6`/`A-7`/`Q-A` handler scope
guards, compression tools in `ID_SCOPED_TOOLS`, single-ID `memory_decay_single`, `read_only` server
hook suppression, and canonical `refs/remotes/origin/main` + `--end-of-options` tag verification).
`B-3`/`B-4` (`fu-archival`), `SAVEPOINT` `is_autocommit()` refactors, and the surviving mutant test
are explicitly deferred to `v0.24.1`.

Verification on `fdfd41ce`: full `sensors.sh` PASS at `2026-11-13T17:28:16Z` (`duration_sec=836`,
`mode=full`, zero exclusions); TypeScript SDK `npm ci && npm run type-check && npm test` (`104/104`
PASS); Python SDK `pytest tests/` (`216` passed, `3` skipped); `test_sdk_release_workflow.py`
(`15/15` PASS); `test_check_pdf_worker_packaging.py` (`18/18` PASS); `check-sdk-contract-alignment`,
`check-advertised-contracts`, `check-public-claims`, `bump-version.py --check`, and
`extract-release-notes.sh` all PASS.

Follow-up on PR `#277` (`b7959bbb`, 2026-11-13): GitHub CI run `43474684895` surfaced four newly
published RustSec advisories (`RUSTSEC-2026-0486` `rustix 1.1.3`, `RUSTSEC-2026-0523`/`0524`
`quinn-proto 0.11.18`, `RUSTSEC-2026-0538` `quinn-udp 0.5.14`). Owner explicitly authorized (`A1` +
`A2`, chat, 2026-11-13) updating `Cargo.lock`, merging PR `#277` into `main` once all required CI
checks are green (with human `H1` receipts remaining pending and never fabricated), and running the
`release.yml` dry-run on merged `main`, while keeping tag `v0.24.0`, `GHSA-*` publication, and
external registries (`crates.io`, `PyPI`, `npm`, `Homebrew`) out of scope. `b7959bbb` updates
`rustix 1.1.3 -> 1.1.6` (`linux-raw-sys 0.11.0 -> 0.12.1`), `quinn-proto 0.11.18 -> 0.11.19`, and
`quinn-udp 0.5.14 -> 0.5.16` without adding advisory waivers; `cargo audit`, `cargo audit --file
fuzz/Cargo.lock`, `cargo deny check advisories bans licenses sources`, and full `sensors.sh` at
`2026-11-13T23:35:03Z` (`duration_sec=1185`, `mode=full`, zero exclusions) all PASSED, and
independent post-review `v2`
([`2026-11-13-remediation-2026-10-26-v2-post.md`](../reviews/2026-11-13-remediation-2026-10-26-v2-post.md))
recorded `REVIEW_VERDICT: PASS`. Human `H1` post-gate receipts (for `#266`–`#277`) and the
owner-signed `v0.24.0` tag remain pending.

### Post-v0.24.0 GitHub Release & Advisory Reconciliation (`2026-11-14`)

PR `#277` (`c9d47061`) merged into `main` at `f4be2c401789917c0bb1d27469ac0d992d8d712d` on
`2026-11-14T00:00:10Z` with 27/27 PR checks green and push workflows green (`43531158703`),
followed by passing dry-runs `43531227625` (`release.yml`), `43547337840` (`sdk-release.yml`),
`43581239677` (`Nightly`), `43590523739` (`Standing Checks`), and `43596881579` (`CI`). After the
owner signed and pushed tag `v0.24.0` (`f4be2c40`), the owner authorized (`A1` + `A2`, chat,
`2026-11-14`) approving `release-github` (`26634632310`) on Release run `43611154035`, verifying
all 4 target asset bundles with `scripts/verify-github-release.sh` (`PASS`, release published
`2026-11-14T17:05:28Z`), publishing advisories `GHSA-8xxr-p5q8-c7cg` (`2026-11-14T17:08:08Z`) and
`GHSA-6q7w-w273-gq6p` (`2026-11-14T17:08:09Z`) as-is without requesting CVEs, and reconciling docs
and `docs/releases/channel-matrix.toml` on `main`.

Commit `D1` (`d8db705a`) synced `docs/releases/channel-matrix.toml`, `SECURITY.md`, `CLAUDE.md`,
`CHANGELOG.md`, `docs/releases/v0.24.0-readiness.md`, and
`docs/harness/canvas/2026-11-12-pre-v0.24.0-remediation.md`. Full `sensors.sh` at
`2026-11-14T17:38:35Z` (`duration_sec=1648`, `mode=full`, zero exclusions) PASSED, and independent
post-review ([`2026-11-14-remediation-2026-10-26-post.md`](../reviews/2026-11-14-remediation-2026-10-26-post.md))
recorded `REVIEW_VERDICT: PASS`. Human `H1` post-gate receipts (`#266`–`#277` and post-release sync)
remain pending and never fabricated, and external registries (`crates.io` `0.21.1`, PyPI `0.4.0`,
npm `0.3.0`, Homebrew `0.21.2`) remain untouched.

### Post-v0.24.0 Maintenance Package (`2026-11-16`)

Following PR `#278` merge into `main` (`e5767618cd50fa1b71ef886b0f94b37b0694734e`), Sunday
`Nightly` (`43702773481`) reported 1 missed mutant in `src/intelligence/entity_extraction.rs:93:9`
(`ExtractedEntityType::default_confidence -> f32` replaced with `1.0`). Owner selected **Option A2**
(`2026-11-16`, chat) and authorized landing the maintenance package and merging into `main` once CI
is green:
- `M1` (`c1d1d3b7`): added `test_extracted_entity_default_confidences` in
  `src/intelligence/entity_extraction.rs`; added `pub(crate) fn archive_memory_if_active` and
  `#[cfg(test)] pub(crate) fn update_footprint` in `src/storage/queries/lifecycle.rs` and routed
  `retention.rs`, `consolidation_offline.rs`, and `conflicts.rs` bulk archival through normal update
  bookkeeping (`version`, `memory_versions`, `memory_events`, `sync_state.pending_changes`) without
  changing `engram-core` public Rust API (`check-advertised-contracts.py` `PASS`, `19908` lines);
  replaced `MINIMAL_SCHEMA` in `consolidation_offline.rs` tests with `run_migrations(&conn)`; and
  updated `SavepointGuard` (`consolidation_offline.rs`) and `reset_interrupted_sync` (`src/sync/worker.rs`)
  to use `BEGIN IMMEDIATE` when `conn.is_autocommit()` is true while preserving nested `SAVEPOINT`
  transactions. Verified `cargo clippy -- -D warnings` (both CI features and `--features cloud`),
  targeted `--lib` tests including `cargo test --locked --features cloud --lib sync::worker` (`6/6`),
  and unchanged `Cargo.lock`.
- `M2` (`ce011e91`): closed both `[LOW]` findings from `2026-11-14-remediation-2026-10-26-post.md`
  (added `release` to `SCOPES` in `docs/harness/bin/check-commit-msg.sh`, updated
  `docs/releases/v0.24.0-readiness.md` and `CLAUDE.md` at `297` lines `< 300`) and added
  [`2026-11-16-post-v0.24.0-maintenance.md`](../canvas/2026-11-16-post-v0.24.0-maintenance.md).
- Full `sensors.sh` at `2026-11-16T15:32:30Z` (`duration_sec=380`, `mode=full`, zero exclusions)
  `PASS`, and independent post-review
  ([`2026-11-16-remediation-2026-10-26-post.md`](../reviews/2026-11-16-remediation-2026-10-26-post.md))
  recorded `REVIEW_VERDICT: PASS` (1 non-blocking `[LOW]` note on `reset_interrupted_sync` commit
  error cleanup). Human `H1` post-gate receipts remain pending (never fabricated) and external
  registries remain untouched.

### Context-Quality Schema/Workspace Hotfix & Post-`#280`/`#281` Harness Sync (`2026-11-19`)

Following PR `#279` (`3b1cdb15`) and the owner's merges of PR `#281` (`33992508`, time-limiting
`RUSTSEC-2026-0543` `chrono 0.4.43` through `2026-12-31`) and PR `#280` (`597b71d3`, canonical SDK
source directory metadata), a full read-only repository review on `2026-11-19` found runtime SQL
schema mismatches (`deleted_at` and `tags` columns) in `src/intelligence/context_quality/` masked by
`.unwrap_or_default()` in `auto_consolidate::run_consolidation`, plus live-state and `risk-register.yaml`
drift after `#280`/`#281`. Owner authorized **Frente 1** (`2026-11-19`, chat) in a lean PR over
`origin/main` (`597b71d3`):
- `F1` (`95520a99`): aligned `conflicts.rs`, `duplicates.rs`, and `report.rs` with `SCHEMA_VERSION = 49`
  (`valid_to IS NULL`, `expires_at`, `lifecycle_state`, normalized `memory_tags`, `get_memory_readonly`,
  and strict same-workspace confinement); routed `ResolutionType::DeleteBoth` through
  `pub(crate) fn delete_memory_if_active` in `src/storage/queries/core/memory_delete.rs` (`19908` public
  Rust API baseline lines unchanged); propagated storage errors from `find_near_duplicates` and
  `detect_conflicts` in `src/intelligence/auto_consolidate.rs` (skipping `EngramError::NotFound`);
  closed the `2026-11-16` `[LOW]` commit-failure rollback gap in `src/sync/worker.rs` via `ResetTxGuard`
  (tested with a deferred-FK `COMMIT` failure under `--features cloud`); and added RED→GREEN regression
  tests in `context_quality/tests.rs`, `auto_consolidate.rs`, and `sync/worker.rs`.
- `F2` (`3cf50bb0`): reconciled `docs/harness/risk-register.yaml` (`RISK-0008` for the 3 active
  `2026-12-31` exceptions, `RISK-0010`/`RISK-0011` `monitoring` post-`v0.24.0`), `CLAUDE.md` (`297 < 300`
  lines), and [`2026-11-19-context-quality-and-harness-sync.md`](../canvas/2026-11-19-context-quality-and-harness-sync.md).
- Full `sensors.sh` at `2026-11-19T03:52:12Z` (`duration_sec=515`, `mode=full`, zero exclusions) `PASS`,
  and independent post-review
  ([`2026-11-19-remediation-2026-10-26-post.md`](../reviews/2026-11-19-remediation-2026-10-26-post.md))
  recorded `REVIEW_VERDICT: PASS` (2 non-blocking `[LOW]` notes). Human `H1` post-gate receipts remain
  pending (never fabricated) and external registries remain untouched.

### Patch Candidate `v0.24.1` Preparation (`2026-11-19`)

Following PR `#282` merge into `main` (`1c8dd209e4291c0e55c5add0935f62dea5baf18e`, push `CI`
`44457161667` `success`), owner selected **Frente 2** (`2026-11-19`, chat) to prepare patch candidate
`v0.24.1` consolidating PRs `#278`–`#282` over `v0.24.0` (`f4be2c40`):
- `R1` (`a7f594b0`): bumped `engram-core` to `0.24.1` in `Cargo.toml`, `Cargo.lock`, and `fuzz/Cargo.lock`
  (keeping `engram-types` `0.24.0` and Python/TS SDKs `0.7.0`); updated informational dependency paths
  in `docs/security/advisory-exceptions.toml`; added `## [0.24.1]` and compare link in `CHANGELOG.md`;
  re-observed channels live via `check-release-channels.py --read-only` (`2026-11-19T05:50:13Z`) and
  staged `docs/releases/channel-matrix.toml` (`expected_present = false` for `v0.24.1` while keeping
  `latest_released_tag = "v0.24.0"` and `docs.observed_version = "v0.24.0"`); and added
  `docs/releases/v0.24.1-readiness.md` and
  [`2026-11-19-prepare-v0.24.1.md`](../canvas/2026-11-19-prepare-v0.24.1.md).
- Verified `bump-version.py --check`, `bump-version.py --release-plan --release-tag v0.24.1`,
  `check-release-channels.py --read-only` (`20/20 OK`), `extract-release-notes.sh v0.24.1`,
  `cargo package -p engram-types -p engram-core --no-verify --locked`, full `sensors.sh` at
  `2026-11-19T06:01:13Z` (`duration_sec=385`, `mode=full`, zero exclusions) `PASS`, and independent
  post-review ([`2026-11-19-remediation-2026-10-26-v2-post.md`](../reviews/2026-11-19-remediation-2026-10-26-v2-post.md))
  with `REVIEW_VERDICT: PASS` (zero issues). Tag signing, GitHub Release, external registries, and
  human `H1` post-gate receipts remain pending.

### RustSec `2026-12-31` Remediation Plan & `metadata.as_of` Horizon Anchor (`2026-11-19`)

Following PR `#283` merge into `main` (`531a80121d13621dff44a7899b1af6360e60b4eb`) and passing remote
dry-runs `44535566914` (`release.yml`, `v0.24.1`) and `44535572381` (`sdk-release.yml`, `channel=all`),
owner selected **Frente 3** (`2026-11-19`, chat):
- `S1` (`6141e15e`): added `parse_as_of` and `as_of` horizon checks (`as_of <= today` and
  `as_of <= expires <= as_of + 90 days`) in `scripts/check-security-exceptions.py`, anchored
  `scripts/test_check_security_exceptions.py` on `parse_as_of(CONFIG)` (`8/8 OK`, removing the hardcoded
  `TODAY = date(2026, 10, 5)` constant), updated `[metadata].as_of = 2026-11-19` in
  `docs/security/advisory-exceptions.toml` while keeping all three `expires = 2026-12-31` dates unchanged,
  documented the empirically verified wave plan (`W1-PDF` `lopdf 0.47` dropping `ttf-parser`, `W2-ONNX`
  `tokenizers 1.0` dropping `paste`, and `W3A`/`W3B`/`W3C` `chrono -> jiff` + upstream `arrow-array`
  constraint) in [`2026-11-19-rustsec-2026-12-31-remediation-plan.md`](../plans/2026-11-19-rustsec-2026-12-31-remediation-plan.md)
  and [`2026-11-19-security-exceptions-plan.md`](../canvas/2026-11-19-security-exceptions-plan.md), and
  linked `RISK-0008` in `docs/harness/risk-register.yaml`.
- Full `sensors.sh` at `2026-11-19T15:58:23Z` (`duration_sec=314`, `mode=full`, zero exclusions) `PASS`,
  and independent post-review
  ([`2026-11-19-remediation-2026-10-26-v3-post.md`](../reviews/2026-11-19-remediation-2026-10-26-v3-post.md))
  recorded `REVIEW_VERDICT: PASS` (1 `[LOW]` prose attribution/whitespace note resolved in `S2`).
- On `2026-11-29`, after RustSec `advisory-db` (`3eebb90`, `2026-11-28`, `1571` advisories) published
  `RUSTSEC-2026-0592` (`url <= 2.5.8` stack overflow in `Url::origin()` on nested `blob:` URLs) while
  Sunday `Nightly` (`45012845418`, `46256278516`) stayed green, owner authorized **Option A** (chat):
  `S3` (`5a993bdf`) updated `url` `2.5.8` → `2.5.9` (`form_urlencoded` `1.2.2` → `1.2.3`) in
  `Cargo.lock` (`0` vulnerabilities in `cargo audit` and `cargo deny check advisories`), updated
  `[metadata]` (`as_of = 2026-11-29`, `advisory_db_commit = "3eebb903ba6c43f60c57dc0e15fa61eef06231d1"`,
  `advisory_db_date = 2026-11-28`) in `docs/security/advisory-exceptions.toml` (all three `2026-12-31`
  expiries unchanged), synced `CHANGELOG.md`, `docs/releases/v0.24.1-readiness.md`, `CLAUDE.md`,
  `docs/harness/risk-register.yaml`, and [`2026-11-19-security-exceptions-plan.md`](../canvas/2026-11-19-security-exceptions-plan.md),
  verified full `sensors.sh` at `2026-11-29T15:23:38Z` (`duration_sec=639`, `mode=full`, zero exclusions)
  `PASS` plus `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` `PASS`, and
  recorded independent post-review
  ([`2026-11-29-remediation-2026-10-26-post.md`](../reviews/2026-11-29-remediation-2026-10-26-post.md),
  `REVIEW_VERDICT: PASS`). Authorized next: push PR `#284`, merge into `main` once `2026-11-29` CI is green,
  and re-run `release.yml` (`v0.24.1`, `dry_run=true`) + `sdk-release.yml` (`channel=all`, `dry_run=true`)
  on the merged `main` SHA; tag signing, GitHub Release, external registries, and human `H1` receipts stay pending.
- PR `#284` (`843bb404`) merged into `main` as `8ddc788a2552d542ec9f9464da0d2223e5ea4565` with 27/27 PR checks
  PASS, push `CI` `46280593398` (`21m42s`) PASS, `Release` dry-run `46280644893` (`v0.24.1`) PASS, and `SDK Release`
  dry-run `46280647522` (`channel=all`) PASS.

### Wave 1 (`W1-PDF`) `lopdf 0.47` & `ed25519-dalek 3.0.0` Remediation (`2026-11-29`)

Following PR `#284` merge (`8ddc788a`), owner selected **Wave 1 (`W1-PDF`)** (`2`, chat) and **Option 1** (`1`, chat,
authorizing `ed25519-dalek 2.1 -> 3.0.0` for `RUSTSEC-2026-0620` + PR + merge into `main` once CI is green):
- `W1` (`cf57b643`): upgraded `lopdf` `0.42.0` → `0.47.0` (`default-features = false`) and removed `pdf-extract` and
  `ttf-parser` (`0.25.1`, plus 6 transitive font/PostScript crates) from `Cargo.toml`/`Cargo.lock`; added bounded
  `validate_pdf_page_media_box` (direct, indirect, and `/Parent`-inherited `/MediaBox` with `64`-hop depth and cycle
  guards) in `src/intelligence/document_ingest.rs`; retired `RUSTSEC-2026-0192` from
  `docs/security/advisory-exceptions.toml` (`3` → `2` governed records) and added `locked_crates` fail-closed
  enforcement in `scripts/check-security-exceptions.py` (`11/11` `test_check_security_exceptions.py` `OK`); upgraded
  optional `ed25519-dalek` `2.1` → `3.0.0` (`features = ["zeroize"]`, `curve25519-dalek` `4.1.3` → `5.1.0`, closing
  `RUSTSEC-2026-0620`, verified against RFC 8032 §7.1 TEST 1 and `ZeroizeOnDrop` across `snapshot` and `attestation`
  `55/55` + `13/13`); and added [`2026-11-29-w1-pdf-and-ed25519-remediation.md`](../canvas/2026-11-29-w1-pdf-and-ed25519-remediation.md).
- `W2` (`056b79b4`): after independent review `v2`
  ([`2026-11-29-remediation-2026-10-26-v2-post.md`](../reviews/2026-11-29-remediation-2026-10-26-v2-post.md)) caught
  that `lopdf 0.47.0` rejects `compression-bomb.pdf` via structured `WorkerResponse.error` (exit `0`) before `512 MiB`
  OOM on Linux, enforced `DEFAULT_MAX_PDF_STREAM_BYTES = 64 MiB` on `LoadOptions` and `extract_text_with_limit`, added
  cross-platform `pdf_compression_bomb_fixture_is_rejected_before_unbounded_inflation` (`27/27` `document_ingest`), and
  aligned `tests/pdf_worker.rs`. Independent re-review `v3`
  ([`2026-11-29-remediation-2026-10-26-v3-post.md`](../reviews/2026-11-29-remediation-2026-10-26-v3-post.md)) recorded
  `REVIEW_VERDICT: PASS` with zero issues, and full `sensors.sh` at `2026-11-29T17:40:48Z` (`duration_sec=382`,
  `mode=full`, zero exclusions, on `bd1753aa`) PASSED. Human `H1` receipts, tag signing, and external registries remain pending.
- PR `#285` (`ba637da8`) merged into `main` as `5f9d2d5316bdb87f809660bc607ffb6aa2be08eb` with 27/27 PR checks PASS and
  all `9/9` `push` workflows on `main` PASS (including `CI` `46292135150` `21m47s`: `Coverage`, 4-target `Release Build`
  with `engram-pdf-worker`, `Full Feature Tests`, `Test (ubuntu-latest)`, and `Test (macos-latest)`).

### Wave 2 (`W2-ONNX`) `tokenizers 1.0.0-rc.5` & `paste` Retirement (`2026-11-29`)

Following PR `#285` merge (`5f9d2d53`), owner selected **Wave 2 (`W2-ONNX`)** (`1`, chat, authorizing upgrade to
`tokenizers 1.0`, removal of `RUSTSEC-2024-0436` `paste`, opening PR `#286`, and merging into `main` once CI is green):
- `O1` (`70cb3c16`): upgraded optional `tokenizers` `0.23.1` → `1.0.0-rc.5` (`default-features = false`, pure-Rust
  `normalizers`, `bpe`, `unigram`, `wordpiece`, `wordlevel`, `unicode-scripts`, and `regex`) in `onnx-embed` /
  `local-embeddings`, removing `paste` (`1.0.15`), `macro_rules_attribute`, and C `onig`/`onig_sys` from `Cargo.lock`;
  routed `src/embedding/onnx.rs` through `tokenizers::canonicalize_file` + `tokenizers::from_json` and
  `EncodeOptions::default()` (`14/14` `embedding::onnx` unit tests PASS on `--locked --profile ci`, covering legacy `"1.0"`
  WordPiece + `[CLS]`/`[SEP]`, fixed-padding `attention_mask`, `max_length` truncation, pure-Rust regex `Split` BPE, and
  malformed JSON rejection); emptied `.cargo/audit.toml` (`ignore = []`), retired `RUSTSEC-2024-0436` from
  `docs/security/advisory-exceptions.toml` (`2` → `1` governed record: `RUSTSEC-2026-0543` `chrono`), and added
  fail-closed `locked_crates` enforcement for `paste` in `scripts/check-security-exceptions.py` (`13/13`
  `test_check_security_exceptions.py` `OK`); and documented the design in
  [`2026-11-29-w2-onnx-tokenizers-remediation.md`](../canvas/2026-11-29-w2-onnx-tokenizers-remediation.md).
- Full `sensors.sh` at `2026-11-29T18:59:50Z` (`duration_sec=539`, `mode=full`, zero exclusions, on `70cb3c16`) PASSED,
  `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo audit` (empty `.cargo/audit.toml`),
  and `cargo deny check advisories bans licenses sources` PASSED, and independent post-review `v4`
  ([`2026-11-29-remediation-2026-10-26-v4-post.md`](../reviews/2026-11-29-remediation-2026-10-26-v4-post.md)) recorded
  `REVIEW_VERDICT: PASS` with zero findings. Authorized next: push PR `#286` and merge into `main` once CI is green;
  Wave 3 (`chrono -> jiff`), tag signing, GitHub Release, external registries, and human `H1` receipts remain pending.
- PR `#286` merged into `main` as `d3f5a6be51094249a0c48278931d849172b2abb0` with 27/27 PR checks PASS and all `9/9`
  `push` workflows on `main` PASS.

### Etapa A — Observable Watcher MCP & Offline `Bidirectional` Sync Contracts (`2026-12-03`..`2026-12-04`)

Following PR `#286` (`d3f5a6be`) and architectural review `v1.0`, owner selected Option `1` (`2026-12-03`, decisions `A3`
and `A4`, native AGY execution after post-restart proxy overrides blocked `p-claude-api` launchers with `exit 78` at zero
spend) to deliver Etapa A and Etapa B in focused PRs before cutting `v0.24.1`:
- **Etapa A implementation (`fix/etapa-a-observable-contracts`, PR `#287`)**:
  - `src/bin/watcher.rs` + `tests/watcher_mcp_contract_tests.rs`: switched `MemorySender` from `"method": "memory_create"`
    to canonical `"method": "tools/call"` (`params.name = "memory_create"`), added `ENGRAM_HTTP_API_KEY` fallback, bounded
    response reads (`<= 1 MiB`), and strict verification of HTTP `200`, JSON-RPC `"2.0"`, exact `id`, `error.is_none()`,
    `ToolCallResult.isError != Some(true)`, and positive created memory `id` (`V-01`..`V-03`); replaced `unbounded_channel`
    with non-blocking `bounded_watcher_queue(1024, 16 MiB)` using RAII `QueuedEvent` `Drop` byte accounting and bounded
    shutdown drain (`V-04`, `V-05`). Verified RED → GREEN (`14/14` `engram-watcher` bin tests + `2/2` end-to-end
    `watcher_mcp_contract_tests` against real `engram-server`).
  - `src/sync/worker.rs`, `src/sync/cloud.rs`, `src/sync/cloud_backend.rs`, `src/sync/cloud_tests_failure.rs`: implemented
    `ADR-06` for `SyncDirection::Bidirectional` + `force` (refusing live databases per `INVARIANTS.md` #27, propagating
    remote read/decryption failures without falling through to push, converging offline snapshots via `SHA-256` +
    conditional `ETag` against an owner-only `0600` `.{db}.engram-sync-baseline` sidecar with `O_NOFOLLOW | O_CLOEXEC`, and
    rejecting unlinked or two-way divergence unless `force=true`, plus gating `SyncWorker::stop()` final `Push` on
    `dirty.has_pending()`, `V-13`, `V-14`). Verified RED → GREEN (`101/101` `sync::` tests PASS).
  - Documented in [`2026-12-03-adr-06-bidirectional-sync-and-mcp-contracts.md`](../../adr/2026-12-03-adr-06-bidirectional-sync-and-mcp-contracts.md),
    [`2026-12-03-etapa-a-observable-contracts.md`](../canvas/2026-12-03-etapa-a-observable-contracts.md), `docs/AI_GUIDE.md`,
    and `CHANGELOG.md`.
  - Full `sensors.sh` at `2026-12-03T22:27:47Z` (`duration_sec=417`, `mode=full`, zero exclusions, on `36a1cacc`) PASSED,
    independent post-review ([`2026-12-03-remediation-2026-10-26-post.md`](../reviews/2026-12-03-remediation-2026-10-26-post.md))
    recorded `REVIEW_VERDICT: PASS`, and PR `#287` (`02da72b0`) merged into `main` as `7ca53b8b80a29e7cdbe16e57de9f7fbb94bf1bf1`
    with `27/27` PR checks PASS (`2026-12-04`, owner `1`).

### Etapa B Runtime Lifecycle, `StorageLock`, HNSW Recovery & PDF Worker Hardening (`2026-12-03`)

Following the code-grounded `v1.0` architectural review of `d3f5a6be` and merge of `#287` (`7ca53b8b`), owner authorized
merging PR `#288` (`1`, chat, `2026-12-04`) once all required checks are green:
- Implemented `V-06` (`StorageLock` on canonicalized parent path with `0700` missing dirs and `0600` `O_NOFOLLOW | O_CLOEXEC`
  acquired **before** `Storage::open` in `engram-server` and mutating/watch `engram-cli` commands while keeping read-only CLI
  commands unlocked), `V-07` (`BackgroundSupervisor` + `serve_http_with_shutdown` coordinating `TransportMode::Both` `stdio`
  EOF and daemon shutdown, supervised `dream-phase` without bare `tokio::spawn` panics, and `StorageLock` retention via
  `std::mem::forget` if a local writer exceeds the `5s` drain deadline), `V-08`..`V-10` (`HnswMutationGate`, `warmup_hnsw_for_model`
  with `(model, dimensions, metric)` identity and lightweight missing-live-ID backfill, and `checkpoint_hnsw_logged`), and
  `engram-pdf-worker` `env_clear()` (`LLVM_PROFILE_FILE=/dev/null`) + `MAX_CONCURRENT_PDF_WORKERS = 4`
  ([`2026-12-03-etapa-b-runtime-lifecycle.md`](../canvas/2026-12-03-etapa-b-runtime-lifecycle.md)).
- Post-review hardening (`ce99c41b` → `3a69c8bc`): aligned shutdown tracing target (`engram::server`) and reader-thread joins in
  `runtime_lifecycle_tests` (`3/3` PASS), updated `server::tests::storage_with_one_embedded_memory` to `embedder.model_name()`
  with foreign-model exclusion verification (`9/9` PASS), delegated `SnapshotAction::Load` CLI lock classification to
  `LoadStrategy::from_str` (`20/20` PASS), and shared `src/http_client.rs` + `MEDIA_ENV_LOCK`.
- Full `sensors.sh` at `2026-12-03T22:29:42Z` (`duration_sec=452`, `mode=full`, zero exclusions, on `3a69c8bc`) PASSED, and
  independent post-review ([`2026-12-03-remediation-2026-10-26-v2-post.md`](../reviews/2026-12-03-remediation-2026-10-26-v2-post.md))
  recorded `REVIEW_VERDICT: PASS` across `d3f5a6be..3a69c8bc` (`27/27` PR checks PASS on `3a0a54d`; updated onto `#287` as
  `4f516276` with `27/27` PR checks PASS and merged into `main` as `b5c66d837395c1854bb3cf717276e7b6b8ba2479`).
- Tag signing (`v0.24.1`), GitHub Release, external registries, branch/worktree deletion, and human `H1` receipts remain pending
  separate human decisions.

### `serde_json 1.0.157` Supply-Chain Remediation (`RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`) (`2026-12-08`)

Following scheduled `CI` (`47888073597`) and `Nightly` (`48073483349`) advisory detections on `2026-12-07`..`2026-12-08`
(`RUSTSEC-2026-0649` and `RUSTSEC-2026-0650` on `serde_json 1.0.149`), owner authorized Option `1` (`1`, chat, `2026-12-08`:
update `serde_json >= 1.0.157`, run `sensors.sh` + independent review, open/merge PR once CI is green, and dispatch `v0.24.1`
`release.yml` + `sdk-release.yml` dry-runs):
- Updated `serde_json` `1.0.149` → `1.0.157` in both `Cargo.lock` and `fuzz/Cargo.lock` (4-line lockfile-only bump per
  lockfile, zero transitive dependency churn, zero new advisory exceptions in `.cargo/audit.toml`, `deny.toml`, or
  `docs/security/advisory-exceptions.toml`). Verified `cargo audit` (`Cargo.lock` and `fuzz/Cargo.lock`, `1629` advisories),
  `cargo deny check --disable-fetch advisories bans licenses sources`, and `scripts/check-security-exceptions.py` (`PASS`,
  `1` governed record).
- Hardened `tests/watcher_integration.rs` (`test_fs_watcher_detects_file_creation` and `test_fs_watcher_ignore_patterns`) to
  poll for the target file event predicates (`hello.txt` / `main.rs`) rather than `!received.is_empty()`, preventing macOS
  `FSEvents` root tempdir `Created` notifications from exiting the loop before child file events arrive.
- Full `sensors.sh` at `2026-12-08T17:07:14Z` (`duration_sec=448`, `mode=full`, zero exclusions, on `25a47a62`) PASSED, and
  independent post-review ([`2026-12-08-remediation-2026-10-26-post.md`](../reviews/2026-12-08-remediation-2026-10-26-post.md))
  recorded `REVIEW_VERDICT: PASS` across `b5c66d83..25a47a62`.
- Tag signing (`v0.24.1`), GitHub Release, external registries (`crates.io`, `PyPI`, `npm`, `Homebrew`), branch/worktree
  deletion, and human `H1` receipts remain pending separate human decisions.

### 2026-12-12 · lote local 1/6 sobre `646636f6`

P08: conferir HEAD e conteúdo sem copiar datas para o resumo. O parecer de novembro cobre somente a base, não estes lotes.

### 2026-12-12 · lote local 2/6 sobre `659ee463`

P06: separar aceite, conclusão e erro do worker, recusar reconciliação bidirecional insegura e incluir o cliente HTTP na feature cloud.

### 2026-12-12 · lote local 3/6 sobre `50f69dc8`

P01: exigir concessões no dispatch e impedir efeitos implícitos em leituras restritas, inclusive no transporte e nos hooks.

### 2026-12-12 · lote local 4/6 sobre `8766f949`

P02/P03: distinguir criação, merge e skip sob concorrência e manter o contrato de busca com e sem cache.

### 2026-12-12 · lote local 5/6 sobre `8ec8d11b`

P04/P05: preservar eventos, cursores, proveniência de resumos e rollback por item. Réplicas com lacunas exigem reconstrução consistente, não avanço manual do cursor.

### 2026-12-12 · lote local 6/6 sobre `9794a835`

P07 e mapa P01–P08: selecionar os alvos Core uma vez e validar diagramas e vínculos com código e testes. A redação de H1 evita o falso positivo de Gitleaks na base, sem exceções de scanner.

### 2026-12-12 · reconciliação da PR #290 com main f37722d9

Manter o decay da fachada limitado ao ID e a expansão de contexto sem efeitos.
O decay por workspace continua limitado na aplicação. Preservar a convergência
offline ADR-06, a precondição por ETag e a espera na parada do worker; os tickets
continuam exclusivos a Push/Pull. Reter a verificação de workspace e o caminho
versionado no arquivamento. Validar Core, cloud simulada, BPMN e sensores no novo
HEAD. Pareceres anteriores não aprovam a integração; PR em rascunho.

### 2026-12-12 · revisão da PR #290 sobre 0e2d9e1c

Três regressões reproduzidas antes da correção: garden e garden_undo avulsos
ignoravam o busy handler sob contenção WAL; a deduplicação diferida aceitava
vetor de outro modelo. Reservar escrita antes da leitura nas operações mutáveis
sem transação externa e conferir modelo e dimensão no snapshot de recuperação.
Documentar Bidirectional em sync, não em sync_tracked. Manter o rascunho;
validar novamente os gates e obter recibo humano antes da aprovação.

### 2026-12-13 · PR #290 · nova rodada após parecer em d4239c88

Cinco testes reproduziram o desvio de hash no delta (mescla, compressão e
compressão com arquivo), o vetor HNSW obsoleto e a promoção de snapshot WAL.
Publicar uma só versão por ID, com histórico e nova fila de embedding;
invalidar o índice somente após commit. Preservar o savepoint aninhado e
reservar a escrita no modo avulso. Revalidar o diff completo contra main;
o parecer anterior e seu template não autorizam o novo candidato.

### 2026-12-13 · PR #290 · terceira rodada autorizada sobre 0e2538fb

Após os dois FAILs, o operador autorizou esta rodada sem merge. Reproduzidas
as duas ordens de notificação HNSW, a perda de undo após limpeza de eventos
e a disputa de escrita mesmo sem trabalho. Reler o vetor elegível sob o lock
do storage; vincular undo à versão arquivada; planejar sem reservar o writer
e rejeitar planos obsoletos antes de aplicar. Quatro falhas antes, 62 testes
focados verdes depois. Revalidar gates e revisão integral no novo SHA; H1
continua dependendo das atestações do operador.

A suíte completa em dc96b7b1 revelou que o schema mínimo de teste do agent
loop não modelava a coluna version usada na revalidação. Alinhar a fixture
ao default da migração e repetir o gate sem alterar as asserções.

Em e73e1b11 o teste de integração do sync detectou que uma instância com
HNSW desabilitado ainda pode ter nós antigos. Preservar a remoção desses IDs
sem iniciar a indexação quando desabilitada. Repetir o Core completo.

### 2026-12-13 · PR #290 · quarta rodada autorizada sobre 200e42c3

Reproduzidas leitura com score antigo e ausência em cache após o drain.
Usar HNSW para os IDs e recalcular a similaridade com o vetor lido junto
com o conteúdo. Após publicação, invalidar o cache do workspace inclusive
sem HNSW. SDKs omitem false onde não há preview e recusam flags incompatíveis;
o servidor aceita o false explícito legado sem transformar preview em escrita.
A sondagem de contrato usa flags opostas no score, sem mudar a baseline.
Testes focados: 59 Rust, 217 Python e 105 TypeScript passaram. Validar o novo
HEAD completo, com nova revisão e template H1; sem autorização de merge.

### 2026-12-13 · PR #290 · integração 324eccef sobre fcc8d81d

Documentar o escopo persistido na deduplicação, a falha parcial em lote e o
checkpoint global. Testar permissões, precedência do agente e invalidação do
plano de jardinagem por leitura rastreada. Reutilizar três instruções SQLite
na exclusão, sem dividir transações nem alterar os eventos por ID. No ensaio
local com 10 mil IDs (perfil ci, três execuções por variante), a mediana da
retenção caiu de 513,4 para 238,7 ms; não é um limite de latência em produção.
Revalidar Core, cloud simulada, sensores e CI no novo SHA. Dois pareceres
independentes e novos templates H1; nenhuma autorização de merge.

### Wave 3A+3C — `chrono`/`duckdb` Feature Hygiene & `RUSTSEC-2026-0543` Renewal (`2026-12-19`)

Following PR `#290` merge into `main` (`2cda17b1111c57faab708729c8370d265c875182`) and passing `v0.24.1` dry-runs (`Release` `49192275583`, `SDK Release` `49192278151`, `CI` `49192281054`), owner selected executing **Wave 3A+3C** (`v0.24.1`-compatible, zero public Rust API break) in an isolated worktree (`fix/w3ac-chrono-hygiene-and-renewal`), opening a PR against `main`, and stopping before merge:
- **Feature hygiene (`W3A`):** trimmed `chrono` in `Cargo.toml` and `crates/engram-types/Cargo.toml` from default features to `default-features = false, features = ["std", "clock", "serde"]` (removing `oldtime`, `wasmbind`/`wasm-bindgen`, and `js-sys` from `chrono`'s dependency edges in both `Cargo.lock` and `fuzz/Cargo.lock`; other crates retain `wasm-bindgen`/`js-sys` package entries), and dropped the unused `"chrono"` feature from optional `duckdb` in `Cargo.toml` (`src/graph/duckdb_graph/` uses `String`/`&str` timestamps only). Confirmed via `cargo tree --workspace --all-features --locked -e features -i chrono`.
- **Governed renewal (`W3C`):** re-checked `rustsec/advisory-db` (`5b2b7853b76ff541d8c5af72de0f8b919abed179`, `2026-12-19`, `1662` advisories) and `crates.io`: `RUSTSEC-2026-0543` remains `patched = []` across all `chrono` versions (including `0.4.46`), and `duckdb 1.20001.0` -> `arrow-array 60.2.0` (`58.4.1` locked) still holds a mandatory (`optional = false`) dependency on `chrono ^0.4.40`. Renewed `docs/security/advisory-exceptions.toml` within the 90-day policy window (`as_of = 2026-12-19`, `expires = 2027-03-19`), dropped the removed `duckdb -> chrono` edge from `dependency_path`, and kept `.cargo/audit.toml` (`ignore = []`) and `deny.toml` (`ignore = ["RUSTSEC-2026-0543"]`, no `bans` skips) unchanged.
- **Verification:** `check-security-exceptions.py` (`PASS (1 governed records)`), `--self-test-expired` (`PASS`), `--self-test-missing-owner` (`PASS`), `test_check_security_exceptions.py` (`13/13 OK`), `cargo audit --no-fetch` (root + `fuzz/Cargo.lock`, `0` vulnerabilities), `cargo deny check --disable-fetch advisories bans licenses sources` (`ok`), `check-advertised-contracts.py` (`PASS`, `19908` public Rust API lines unchanged), `check-public-claims.py` (`PASS`), `duckdb_graph_tests` (`6/6 PASS`, `0.50s`), and `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` (`PASS`).
- **Artifacts:** [`2026-12-19-w3ac-chrono-hygiene-and-renewal.md`](../canvas/2026-12-19-w3ac-chrono-hygiene-and-renewal.md); independent post-review [`2026-12-19-remediation-2026-10-26-post.md`](../reviews/2026-12-19-remediation-2026-10-26-post.md) (`REVIEW_VERDICT: PASS` over `2cda17b1..d03252c2`, opinion only). `W3B` (`jiff` + `196`-file migration for `v0.25.0`), merge, tag signing (`v0.24.1`), GitHub Release, external registries, and human `H1` receipts remain separate decisions/pending.
- **Cross-CLI Opus 5.5 post-review (`v2`) & doc fixes (`2026-12-19`):** independent `claude-opus-5-5` (`--effort xhigh`, via `claude-consultores` after zero-inference `403`/`429` auto-switch from `claude-ronaldo`/`claude-mbras@mbras`) returned [`2026-12-19-remediation-2026-10-26-v2-post.md`](../reviews/2026-12-19-remediation-2026-10-26-v2-post.md) (`REVIEW_VERDICT: PASS` over `2cda17b1..2cb07798`, SHA-256 `4d0864d805e212000dffc4ca95cec1fd41abfd1ce8a576a3f7833739e68a0b80`, `2` `[LOW]` doc findings). Docs-only follow-up commit `720208a` resolved both `[LOW]` findings (`docs/releases/v0.24.1-readiness.md`, `docs/harness/SPEC.md`, remediation plan), refined the `duckdb/chrono` canvas nuance and `CHANGELOG.md` wording; human `H1` receipts remain pending.

### Pre-tag `v0.24.1` Release Hygiene (`2026-12-19`)

Following PR `#291` merge into `main` (`e97b6551ebd58fccad023f622c707546bac9a462`) and green `v0.24.1` dry-runs (`Release` `50526643444`, `SDK Release` `50526645972`), owner selected preparing a pre-tag release-hygiene PR (`chore/prepare-v0241-notes-and-matrix`) over `e97b6551` and stopping before merge:
- **Changes (`62fd519`):** moved all `6` entries (`#291` Wave 3A+3C, `#290` Deduplication/Global checkpoints/Delta sync/Decay/Maintenance) from `## [Unreleased]` into `## [0.24.1] - 2026-12-19` in `CHANGELOG.md` (with `Version History` entry), refreshed `observed_utc` in `docs/releases/channel-matrix.toml` (`2026-11-19T05:50:13Z` → `2026-12-19T19:42:27Z`) after read-only channel re-observation, updated `docs/releases/v0.24.1-readiness.md` (recording `#290`/`#291` and dry-runs), and appended pre-tag scope to `docs/harness/SPEC.md`. Zero Rust, manifest (`engram-types` remains `0.24.0`), lockfile, SDK, workflow, or harness-script changes.
- **Verification & review:** `extract-release-notes.sh v0.24.1` (`_Release date: 2026-12-19_`, includes `#290`/`#291`), `bump-version.py --check` (`OK`), `test_bump_version.py` (`34/34 OK`), `test_sdk_release_workflow.py` (`15/15 OK`), `check-public-claims.py` (`PASS`), `check-advertised-contracts.py` (`PASS`, `19908` lines), `check-security-exceptions.py` (`PASS (1 governed records)`), and independent read-only post-review [`2026-12-19-remediation-2026-10-26-v3-post.md`](../reviews/2026-12-19-remediation-2026-10-26-v3-post.md) (`REVIEW_VERDICT: PASS` over `e97b6551..62fd5192`, opinion only). Merge, tag signing/push (`v0.24.1`), GitHub Release, external registry publication, and human `H1` receipts remain separate/pending.

## Pós-merge #293 — retomada e validação de 2026-12-25

A #292 (`e7c2a50f`) integrou a preparação pré-tag; a #293 (`c365c07c` → `c87ebf2b`) atualizou a referência do estado vivo. O [parecer retrospectivo do Sonnet](../reviews/2026-12-25-remediation-2026-10-26-post.md) cobre apenas `e7c2a50f..c365c07c`. A ressalva LOW motivou a correção do resumo e a distinção entre a release de Core 0.24.0 e o candidato 0.24.1.

- **Base validada:** `c87ebf2b`. Sensores completos, `verify-current`, live-state estrito e `make ci` passaram localmente. O clone começou limpo. Na verificação estrita, `worktree_status=dirty` correspondia apenas a `docs/harness/.sensors-last` e `docs/harness/.sensors-log` gerados pelo próprio gate. HEAD e digest de fontes permaneceram estáveis. Dry-runs Core `51782576857` e SDKs `51782581095` passaram nesse mesmo commit, sem publicação.
- **Mandato desta rodada** (Ronaldo, chat, 2026-12-25): validar a main, corrigir a documentação local, rodar os gates, pedir revisão independente ao Claude Code Sonnet em modo somente leitura, preparar o H1 e repetir os dry-runs da v0.24.1. Não estender esta autorização a rodadas futuras. O H1 requer atestação pessoal. Sem push, merge, tag ou publicação. Não transferir evidência da base para o candidato.

## search-sdk-fixes

Em 2026-12-21, sobre `e7c2a50f`, o owner solicitou revisão independente Sonnet 5.6 medium e CI antes de commit, push e PR. O [canvas](../canvas/2026-12-21-search-sdk-fixes.md) cobre ranking, paginação, cache, varredura vetorial, contratos dos SDKs e simulação de garden. O primeiro parecer estático aprovou a árvore `551392df` com observações. A revisão motivou registro no changelog, compatibilidade de limite nulo e eliminação de leituras de conteúdo e tags descartadas durante a ampliação de candidatos HNSW. Revalidar a árvore final antes de publicar. Sem merge ou release.

Em 2026-12-22 o responsável pediu correções no PR #294 após a revisão comercial, com benchmarks e CI completa antes de commit e push na mesma branch. A revisão abrange também as advertências do SDK Python e os limites inválidos de scope_search. Sem merge ou release.

O parecer sobre b87f0ffe apontou sete itens. O responsável solicitou a correção de todos no PR #294 e nova execução dos benchmarks e da CI completa. O canvas registra o motivo da exceção local do DuckDB e os cenários de regressão.

O parecer sobre 3f4f3b58 motivou a correção da readopção após feedback negativo (D) e de nomes pontuados (E). Para F, o responsável solicitou uma comparação quantitativa de qualidade e nova execução dos benchmarks e da CI completa antes de commit e push no PR #294. Sem merge ou release.

Na revisão de be0805ad, uma escrita antes do feedback (D1) e a limpeza automática após o feedback (D2) permitiram reutilizar resultados rejeitados. O responsável solicitou corrigir ambos, ampliar os testes de nomes compostos em E e manter F. Commit e push no PR #294 dependem dos benchmarks e da CI completa.

A revisão de 2a8a1513 pediu cobertura do ciclo periódico do servidor (G1), retenção por validade restante nos dois históricos (G2) e uma invalidação garantida no teste concorrente (G3). Validar benchmarks e CI completa antes de commit e push no PR #294.

A revisão de a16943ec motivou os testes do agendamento e das falhas de limpeza (H1), o desempate por ordem de registro (H2), a disputa pela mesma chave após invalidação (H3) e o limite de tentativas (H4). O responsável pediu benchmarks e CI completa antes do commit e push no PR #294.

A revisão de H1–H4 demonstrou dois falsos positivos. O teste de concorrência podia esgotar as tentativas antes da invalidação e o teste de encerramento aceitava uma thread em pânico. O responsável pediu corrigir ambos e parametrizar o SQL de preparação. Validar H1–H4 e I1–I3 juntos antes de commit e push no PR #294.

## vector-scan-equivalence

O PR #294 foi integrado em `6ec3d717`. Na [CI da main](https://github.com/aiconnai/engram/actions/runs/51810240929/job/160173320615), a busca híbrida com 10 mil memórias registrou mediana de 10,205 ms. A revisão de `844b2628` no [PR #296](https://github.com/aiconnai/engram/pull/296) identificou mudanças na ordem dos empates após `ANALYZE` (J1) e varreduras repetidas com estatísticas desatualizadas (J2). A correção em `0e8d229d` restaurou a subconsulta de ranking da base e passou a buscar os vetores por chave primária nas duas consultas de elegibilidade do HNSW. A leitura emprestada dos bytes, os índices de coluna e o buffer reutilizável foram mantidos. O [registro de riscos](../canvas/2026-12-21-search-sdk-fixes.md#vector-scan-equivalence) relaciona cada risco à mitigação e aos testes (J3). Nessa revisão, reutilizar o buffer poupou 9.999 alocações em 10 mil vetores válidos. A contribuição isolada para a latência ficou inconclusiva.

A revisão de `0e8d229d` mostrou que `tags.exists` ainda podia levar a amostragem a varrer `memories` repetidamente. As correções K1–K4 foram concluídas e publicadas no PR #296, em [`b0c06a0c`](https://github.com/aiconnai/engram/commit/b0c06a0c910896d2aac292c8e15dcaac690c0bd7).

- **K1.** A amostragem passou a buscar as memórias por chave primária. No ensaio com estatísticas antigas e 1.024 IDs, os passos de varredura completa caíram de 5.121.861 em `0e8d229d` para zero, com a mesma contagem. Filtros por nome de tag ainda podem varrer as tabelas de tags quando as estatísticas estão defasadas.
- **K2.** O título e a descrição do PR refletem a implementação e as medições de cada revisão.
- **K3.** Os testes das páginas de empates comparam também os bits da pontuação final com uma referência independente.
- **K4.** A análise de custo separa a seleção das memórias da classificação dos vetores.

O benchmark sintético busca dez resultados em 10 mil memórias em RAM, com 64 dimensões. A tabela traz as medianas do Criterion no Linux da CI.

| Revisão | Híbrida (ms) | Semântica (ms) |
|---|---:|---:|
| [`6ec3d717`, main](https://github.com/aiconnai/engram/actions/runs/51810240929/job/160173320615) | 10,205 | 8,360 |
| [`0e8d229d`, antes de K1–K4](https://github.com/aiconnai/engram/actions/runs/51848699858/job/160296204149) | 5,720 | 4,349 |
| [`b0c06a0c`, com K1–K4](https://github.com/aiconnai/engram/actions/runs/51855656868/job/160318563816) | 4,479 | 3,311 |

Cada linha mede uma revisão no runner que a executou. As execuções não foram pareadas no mesmo host, e operações sem mudança de código também ficaram mais rápidas. A diferença entre as linhas não mede o ganho isolado do código. O benchmark não usa HNSW nem filtro de tags e, por isso, não exercita K1. A meta de 10 ms já era atendida em `0e8d229d`.

Em `b0c06a0c`, os seis checks obrigatórios passaram. O GitHub registrou 27 verificações bem-sucedidas e 14 puladas pelas condições do fluxo. A CI local também passou, com 2.717 testes na configuração obrigatória e 2.855 com todos os recursos habilitados. A comparação com a base manteve ordem, conteúdo e pontuações em 336 casos.

A revisão independente de `b0c06a0c` identificou dois ajustes de documentação. A [orientação de reversão](../canvas/2026-12-21-search-sdk-fixes.md#vector-scan-equivalence) agora cobre todo o PR (L1). Este registro e o [resumo de retomada](../progress.md) documentam as correções e as medições concluídas (L2). O PR permanece aberto. Merge, release e recibos humanos `H1` continuam pendentes.

## post-296-handoff-reconciliation-2026-12-26

Após `#293` (`c87ebf2b`), foram integrados em `main` os PRs `#294` (`6ec3d717`, busca/ranking/paginação/SDKs) e `#296` (`a0213dac`, equivalência e reúso de buffer vetorial; a seção anterior preserva o snapshot de quando `#296` ainda estava em revisão em `b0c06a0c`).

- **Reconciliação da PR `#295`:** branch `codex/engram-post293-handoff` (`d3bb8bb6`) reconciliada por merge normal (sem rebase nem force-push) sobre `origin/main` `a0213dac116c4b7fec5691c93bf8788e44aece28`, preservando o [parecer retrospectivo `#293`](../reviews/2026-12-25-remediation-2026-10-26-post.md) e todo o histórico de `#292`, `#293`, `#294` e `#296`. Somente documentação de harness foi ajustada; nenhum código Rust, manifesto, SDK, workflow ou `CHANGELOG.md` foi alterado pela reconciliação.
- **Estado de release (`v0.24.0` vs `v0.24.1`):** a release publicada continua sendo Core `v0.24.0` (`f4be2c40`). O commit `e7c2a50f` (`#292`) corresponde 1:1 a `## [0.24.1] - 2026-12-19` no `CHANGELOG.md`, enquanto `a0213dac` (`main`) também inclui `#294` e `#296` em `## [Unreleased]`. A tag/release `v0.24.1` e o alvo exato (`e7c2a50f` vs `a0213dac`) aguardam decisão separada do owner.
- **Limites mantidos:** parar antes do merge da PR `#295`; sem tag, GitHub Release, publicação em registries ou remoção de branches/worktrees. Recibos humanos `H1` seguem pendentes e nunca são fabricados.
- **Revisão independente (`2026-12-26`):** parecer read-only [`2026-12-26-remediation-2026-10-26-post.md`](../reviews/2026-12-26-remediation-2026-10-26-post.md) registrou `REVIEW_VERDICT: PASS` (0 issues) sobre `a0213dac..3dfaf277`; parecer de agente, não substitui recibo humano `H1`.

<a id="hybrid-search-10k"></a>

## Busca híbrida com 10 mil memórias — 2026-12-26

O [PR #297](https://github.com/aiconnai/engram/pull/297) parte de `a0213dac`, squash do #296.
O BM25 preserva filtros e ordem, carrega os finalistas e as tags no mesmo snapshot e
compartilha a projeção anterior com a busca vetorial. A varredura calcula a norma da
consulta uma vez. Ver [Review Canvas e reversão](../canvas/2026-12-26-hybrid-search-10k.md).

### Evidência da revisão inicial em `0fbd0e55`

- A comparação externa contra a base cobriu 1.296 combinações e 14.228 resultados. Coincidiram os IDs ordenados, os bits das pontuações, os campos selecionados de conteúdo, workspace, tags, metadados e explicações. O teste BM25 compara separadamente a memória serializada.
- No macOS ARM64, o Criterion completou 78 casos em sete suítes. Com 10 mil memórias, a mediana híbrida foi 6,503 ms (intervalo de 95% de 6,381 a 6,652 ms) e a semântica foi 4,757 ms.
- O controle entre processos Criterion separados falhou nas sete séries iniciais de quatro pares. Em 19 de 28 pares, a dispersão passou de 10% em pelo menos um caso. O máximo híbrido foi 69,34% no Linux ARM64 e 40,07% no Mac. Na reprodução independente no Mac, uma série passou e outra falhou. O agendamento influenciou a latência no Mac. A causa física na VM Linux segue incerta.

Um experimento externo em Linux ARM64 intercalou blocos em processos persistentes na
mesma CPU lógica. A série longa usou dez pares de 31 blocos, com uma busca de
aquecimento e 11 cronometradas em cada bloco. As medianas de cada lado e as
variações calculadas dentro dos pares são estatísticas distintas.

| Busca híbrida top 10 | Mediana A | Mediana B | Variação pareada | B mais rápido |
|---|---:|---:|---:|---:|
| Controle do candidato contra si mesmo | 6,364 ms | 6,369 ms | +0,32% | 4/10 |
| Base → P0–P2 | 6,516 ms | 6,229 ms | −2,53% | 10/10 |
| P0–P2 → protótipo externo P3 | 6,468 ms | 6,023 ms | −5,13% | 9/10 |

A dispersão máxima A/A foi 4,30% na híbrida e 6,59% entre as três estratégias.
Uma das duas séries curtas de nove blocos falhou (13,58% no pior caso) e serve
apenas para diagnóstico. Os dez pares da série longa compartilham processos.
P3 foi ensaiado apenas na busca exata sem boost (`−5,134579%`, arredondado para `−5,13%`).
O ganho inclui a mudança de snapshot e de fusão junto com a hidratação posterior.
P3 permanece fora do PR.

<details>
<summary>Proveniência da série externa de −2,53%</summary>

Conferi os arquivos de `src/`, `crates/` e `.cargo/` e os arquivos de build
da raiz (`Cargo.toml`, `Cargo.lock`, `build.rs` e `rust-toolchain.toml`, quando
presentes). A base corresponde a `a0213dac116c4b7fec5691c93bf8788e44aece28`
(553 arquivos) e P0–P2 a `0fbd0e55f7860297c167e643d4ec37a3e372e1df`
(554 arquivos). P3 tem fonte própria no pacote externo `diag-proto.tar`,
sem revisão Git publicada.

O script `blockbuild.sh` trocou a entrada Criterion de `benches/search.rs` por
`blocks.rs` nas três árvores. Usou `compile.sh` para executar
`cargo bench --locked --bench search --no-run --message-format=json` (perfil
`bench`). Os três logs de `rustc -Vv` registram Debian 12 ARM64, alvo
`aarch64-unknown-linux-gnu`, Rust 1.96.0
(`ac68faa20c58cbccd01ee7208bf3b6e93a7d7f96`) e LLVM 22.1.2.
O executor `long.py` alternou a base, duas instâncias de P0–P2 e P3 na CPU
lógica 2. A saída `long.json` foi arquivada como `extended.json`. O kernel
`7.2.12-orbstack-00394-gbecdd6130068` consta da preparação da base.
O JSON da rodada omite a versão do kernel. A reprodução depende dos arquivos
externos e o registro de opções efetivas de `rustc` e `RUSTFLAGS` é incompleto.

| Artefato externo | SHA-256 |
|---|---|
| Base (`a0213dac` + `blocks.rs`) | `123514ab442a7713182b730eb5856dfcc7873788d58a4a335261153239cc2a61` |
| P0–P2 e controle (`0fbd0e55` + `blocks.rs`) | `ae64709d67893da1b145a239939e25c63e3f682e4bda9fff2e9175b23c5f9f95` |
| Protótipo P3 (fonte externa) | `1213c16ddf00acb77d9adb0d8c4ab646feb8cb44c1d30a417d20525f928cafc2` |
| Fontes `diag-baseline-diagnostic.tar` | `86854caf2b2d4b698b860b40a1e4e86a2c4324c0b9c9106271db7b386c6b69ce` |
| Fontes `diag-repo.tar` | `e0e8919ecb6e97f2712de795ea8ea9d52b1ea698e9347da9a6ef98c30e9a0801` |
| Fontes `diag-proto.tar` | `91e207f309e10a28ba1289449473195271b9d2f4be19415236e59ad2dcb656e5` |
| Instrumentação `blocks.rs` | `fd8271fb6e7e581e44912f3ed2df9df41e6be45df784369f0edcd03dc3cc0ff7` |
| Executor `long.py` | `c6f7b7553e334058ebb69f0a8f1cff8e7c1b230f0e49540f7ebf38e41bf77caa` |
| Preparação `blockbuild.sh` | `9b3f03fb44bb32c8e58970fa98ffaed6eaa9761443da1adc7112b027b48da9c7` |
| Compilação `compile.sh` | `84eb00e433ee3910f74ab130613e9ad67759e8198e7522b67eef27969866dff3` |
| Amostras `extended.json` | `ded7749ce151a4d59cf83c507710354ca3f8282749a48d92cad76b9eca3e7824` |

</details>

O [job da main após #296](https://github.com/aiconnai/engram/actions/runs/51970218236/job/160683168327)
mediu 11,293 ms. O [job inicial do PR](https://github.com/aiconnai/engram/actions/runs/52000232098/job/160778500876)
mediu apenas extração de entidades. A meta de mediana abaixo de 10 ms continua
pendente em Linux x86-64.

### Correções e validação de [`0d0de185`](https://github.com/aiconnai/engram/commit/0d0de185aa23202348d626d122bab0055764731a)

O [canvas](../canvas/2026-12-26-hybrid-search-10k.md) descreve o risco e a reversão.
O teste de paginação corta empates antes e depois de `ANALYZE`. A comparação com
`a0213dac` preservou a ordem e os bits dos escores em 1.296 cenários e 14.228 resultados.

- A CI local estrita e os sensores completos passaram. A conferência do recibo
  dos sensores (`sensors.sh verify-current`) passou. O fechamento estrito ainda
  sinalizava uma referência de commit desatualizada nessa revisão.
  O [Ubuntu](https://github.com/aiconnai/engram/actions/runs/52020000684/job/160843261883)
  registrou 2.722 testes Rust e 12 + 7 testes dos medidores. Passaram as seis
  verificações obrigatórias e o Security Gate.
- O [job de benchmarks](https://github.com/aiconnai/engram/actions/runs/52020000684/job/160841906945)
  mediu apenas extração de entidades. A meta da busca em Linux x86-64 segue pendente.
  O [gate de merge](https://github.com/aiconnai/engram/actions/runs/52020000746/job/160841906526)
  retornou `REFUSED`. A mudança na CI exige decisão humana.
- No macOS ARM64, as 78 medições do Criterion incluíram medianas de 3,280 ms
  na híbrida e 2,551 ms na semântica com 10 mil memórias. A repetição independente
  desses dois casos registrou 4,252 ms e 3,440 ms, respectivamente.

O [protocolo versionado](../../../benches/README.md#interleaved-fixed-work-blocks)
(3 processos em `scripts/bench-interleaved.py`) usou 10 pares de 31 blocos em duas
sessões na CPU lógica 2, com a mesma instrumentação na base e no candidato. Cada
rodada produziu 1.860 registros. Os pares de cada sessão compartilham processos e a
dispersão A/A às vezes supera o ganho medido.

| Rodada de `0d0de185` (protocolo versionado, 3 processos, Linux ARM64, busca híbrida top 10) | Base A (ms) | Candidato B (ms) | Variação pareada | B mais rápido | A/A máx. híbrida | A/A máx. geral |
|---|---:|---:|---:|---:|---:|---:|
| Protocolo versionado original | 3,260 | 3,175 | −2,72% | 10/10 | 1,91% | 2,26% |
| Repetição independente 1 | 4,177 | 4,087 | −2,34% | 10/10 | 5,41% | 5,41% |
| Repetição independente 2 | 4,201 | 4,066 | −2,15% | 9/10 | 3,47% | 3,47% |

No ensaio externo de quatro processos da revisão de `0d0de185`, o script
`sensitivity.py` separou os dois processos de B do controle A/A dos processos
do A/B. Com os mesmos binários do protocolo versionado, na CPU lógica 2 em Linux
ARM64, a busca híbrida passou de 4,286 para 4,169 ms. A variação pareada foi de
**−3,43%** em 10 pares de 31 blocos. B venceu os 10 pares e o A/A máximo foi
3,22% na híbrida e 3,28% no conjunto. A tabela de proveniência abaixo identifica
essa rodada (`balanced.json`) e as duas repetições da revisão de `3b59fcbe`.

### Rodada publicada em [`3b59fcbe`](https://github.com/aiconnai/engram/commit/3b59fcbee7907cce90c47307d49a5745aac96bd4) e revisão independente

O terceiro commit ([`3b59fcbe`](https://github.com/aiconnai/engram/commit/3b59fcbee7907cce90c47307d49a5745aac96bd4))
alterou os medidores Python, testes, documentação e dois comentários Rust (limite
inclusivo de 10% no A/A para 9 vs. 9,9 ms, códigos de saída 1/2, `not_run` em A/B,
preservação do erro original ao encerrar workers no macOS e orientação de afinidade de
CPU), mantendo **inalterado** o código executável de busca de `0d0de185`.

#### CI remota e validação local de `3b59fcbe`

- **CI remota:** [run `52030236210`](https://github.com/aiconnai/engram/actions/runs/52030236210)
  com 10 workflows aprovados, 27 verificações aprovadas, 14 dispensadas, 6/6
  verificações obrigatórias aprovadas e Security Gate aprovado, sem conversas de
  revisão pendentes.
- **Job Ubuntu:** [`160885817881`](https://github.com/aiconnai/engram/actions/runs/52030236210/job/160885817881)
  executou 2.722 testes Rust aprovados (3 pulados) e 15 testes pareados + 10
  intercalados dos medidores aprovados.
- **Job de benchmarks:** [`160874668048`](https://github.com/aiconnai/engram/actions/runs/52030236210/job/160874668048)
  mediu apenas 2 casos de extração de entidades. A meta absoluta `< 10 ms` para busca
  híbrida no Linux x86-64 continua pendente.
- **Job de governança:** [`160874667921`](https://github.com/aiconnai/engram/actions/runs/52030236217/job/160874667921)
  retornou `REFUSED` por política para alterações em `.github/**` e `scripts/**`
  (executado com a CI ainda em curso). O verificador de pós-revisão sobre o parecer
  independente registrou `PENDING` por ausência de recibo humano `H1`.
- **Validação local em `3b59fcbe`:** CI estrita aprovada (formatação, Clippy, 2.722
  testes com recursos obrigatórios, 2.860 testes com todos os recursos, smokes de
  backend, WASM, documentação e contratos públicos). Sensores completos, `verify-current`,
  `doctor.sh` e fechamento estrito aprovados no candidato preparado. Passaram 15 testes pareados
  e 10 intercalados dos medidores em macOS e Linux ARM64, com 12/12
  reproduções no macOS preservando o erro original. Passaram 65 testes Rust focados,
  com todos os 1.296 cenários / 14.228 resultados (IDs ordenados, bits dos escores e
  campos selecionados) e 4 registros de qualidade idênticos à base. Também passaram 2.131 testes de
  compatibilidade macOS, 2 testes manuais de vídeo, 252 testes do SDK Python e 111
  testes do SDK TypeScript (com sobreposição de contagens entre suítes).

#### Medições de `3b59fcbe` versus repetições e contraprovas independentes

As execuções em Linux ARM64 abaixo reutilizaram os binários verificados de `0d0de185`
na CPU lógica 2 (10 pares de 31 blocos, 1 aquecimento + 11 buscas cronometradas por
bloco, 1.860 registros em cada série de 3 processos). As contraprovas independentes
rodaram em ambiente isolado com 1 núcleo, 2 GB e rede desligada.

| Rodada de `3b59fcbe` (Linux ARM64, busca híbrida top 10) | Desenho | Base A (ms) | Candidato B (ms) | Variação pareada | B mais rápido | A/A máx. híbrida | A/A máx. geral |
|---|---|---:|---:|---:|---:|---:|---:|
| Antes do ajuste de encerramento (`3b59fcbe` em preparação) | Versionado (3 processos) | 3,196 | 3,123 | −2,17% | 10/10 | 1,36% | 2,85% |
| Publicado em `3b59fcbe` | Versionado (3 processos) | 3,422 | 3,323 | −2,30% | 10/10 | 3,71% | 5,04% |
| Nova repetição independente 1 | Versionado (3 processos) | 3,118 | 3,009 | −3,35% | 10/10 | 2,56% | 2,56% |
| Nova repetição independente 2 | Versionado (3 processos) | 3,107 | 3,032 | −2,40% | 10/10 | 1,41% | 1,48% |
| Controle independente 1 (`sensitivity.py`) | Externo (4 processos) | 3,119 | 3,012 | −3,34% | 10/10 | 0,52% | 1,62% |
| Controle independente 2 (`sensitivity.py`, pós-parecer) | Externo (4 processos) | 2,927 | 2,872 | −1,99% | 10/10 | 1,61% | 1,66% |

- **Criterion no macOS ARM64 (10 mil memórias):** na rodada publicada de `3b59fcbe`
  (78 casos em 7 suítes), a mediana híbrida foi **3,116 ms** (intervalo de 95%:
  3,111–3,129 ms) e a semântica foi **2,486 ms** (2,482–2,501 ms). Na repetição
  independente, a híbrida marcou **3,101 ms** (3,090–3,109 ms) e a semântica
  **2,491 ms** (2,474–2,516 ms).
- **Substituição indireta pela segunda instância (contraprova do integrador):** ao
  substituir `B` pelas medições da segunda instância do candidato no mesmo conjunto de
  blocos nas 7 séries de 3 processos (comparação indireta em instantes distintos), a
  mediana das 7 variações da híbrida passou de −2,34% para **−2,29%**, com vitória da
  segunda instância em **61/70 pares** e mediana favorável nas 7 séries.
- **Questão metodológica V08 (processo candidato compartilhado):** nas 7 séries de 3
  processos, a mesma instância `B` atende tanto a comparação A/B quanto o controle A/A,
  recebendo o dobro das solicitações da outra instância do mesmo binário. No controle
  lexical, `B` foi favorecida em todas as 7 séries (medianas de 0,26% a 1,25%),
  enquanto na híbrida e na semântica o sinal variou. Nos dois controles de 4 processos dessa revisão,
  o sinal do controle lexical se inverteu. Não é possível atribuir a diferença a uma
  causa única. O sinal do ganho híbrido persistiu nas contraprovas, mas a magnitude
  exata depende das condições de medição, e o limite de 10% sinaliza instabilidade do
  controle. Ele não mede significância estatística.

<details>
<summary>Proveniência das séries do protocolo versionado (`0d0de185` / `3b59fcbe`) e controles de 4 processos</summary>

A base `a0213dac116c4b7fec5691c93bf8788e44aece28` recebeu apenas os arquivos
`benches/search.rs`, `benches/search/blocks.rs` e `benches/search/diagnostics.rs`
do candidato `0d0de185aa23202348d626d122bab0055764731a`. A lógica de busca
permaneceu idêntica em `3b59fcbee7907cce90c47307d49a5745aac96bd4`.

Ambos os logs de build registram Debian 12 ARM64, `aarch64-unknown-linux-gnu`,
Rust 1.96.0 (`ac68faa20c58cbccd01ee7208bf3b6e93a7d7f96`) e LLVM 22.1.2.
O script `build.sh` usou o perfil `bench` com
`cargo bench --locked --offline --bench search --no-run --message-format=json`.
O registro das opções efetivas de `rustc` e `RUSTFLAGS` é incompleto. Os scripts
de compilação e de quatro processos, os pacotes de fontes e os dados brutos
ficam fora do repositório.

| Artefato (protocolo versionado e controles de 4 processos) | SHA-256 |
|---|---|
| Binário base `A` (`linuxbin/base`, `a0213dac` + instrumentação `0d0de185`) | `a50e9b48c803177f5186a59690cd7276992b95c2f1cd8a51d5b598d7c774d6af` |
| Binário candidato `B` (`linuxbin/candidate`, `0d0de185` / reusado em `3b59fcbe`) | `efd24f7d7fc8f32f31fb63bc7b0eadf7f4ba4dc8d08406d910b5f7412f2a89ba` |
| Fontes `base.tar` | `d8e13fdb8100870fd84357c45e8cda010f8091be461a3c1579a6a2ca150a9969` |
| Fontes `candidate.tar` | `ab2255d97b081e5ca7087d3ed61894740d0792fb84a98ac932d21881a1004ce7` |
| Script externo de build do protocolo versionado (`build.sh`) | `563ce722fd9eef6379fa52392b4a51ae880145fa91c44c1c95829ebd935cea64` |
| Patch de instrumentação (`instrument.tar`) | `85249b48849ce70484aab102e42d8e6ddc878d081b171d84e67e9bbd8a1e4a18` |
| Amostras `0d0de185` — protocolo original (`blocks/raw.json`) | `f626ca782157b15fa35dc74eba3165a111827528ae6cd68d42af04389376f89a` |
| Amostras `0d0de185` — repetição independente 1 (`novo1/raw.json`) | `1b57126ee30fc34f6c24ab9283836fc4d186458650674f3d7081735cf5d3293e` |
| Amostras `0d0de185` — repetição independente 2 (`novo2/raw.json`) | `9bf4821a02e4e7cefbbb6470104939efb8a6cdafe94112d52f80f97a8c40af60` |
| Script externo de 4 processos (`sensitivity.py`, revisões `0d0de185` e `3b59fcbe`) | `f23ed940ba0934e0837ccc891b799e9c1a99dea66902570ada1404fc60a4bcdd` |
| Amostras `0d0de185` — ensaio histórico de 4 processos −3,43% (`balanced.json`) | `1c5b05e09436dc7d2e7573c147dd91b13dcce6065ca2c821bfb684f11b83a4e6` |
| Amostras `3b59fcbe` — antes do ajuste de encerramento (`first-linux/linux/blocks/raw.json`) | `b13ccc8b55a90b0dae8ea15e42ac4d83a663962f5df1c5a65d189420efd34823` |
| Amostras `3b59fcbe` — publicado (`linux/blocks/raw.json`) | `68b80a29a80fc84270acdb6c3fb4398220b91dca7208fa9978af5bc18ce7bfa4` |
| Amostras `3b59fcbe` — nova repetição independente 1 (`novo1/raw.json`) | `05af0ed882cb85b774a45c1d644551764e33f76fac9bb053a357c3e63a3e1bd8` |
| Amostras `3b59fcbe` — nova repetição independente 2 (`novo2/raw.json`) | `90d4eade939576069d79f8e13b7e1f65280b1953985564e9920b695bfbda761a` |
| Amostras `3b59fcbe` — controle independente 1 de 4 processos −3,34% (`balanced.json`) | `9f164beac697b42e19b2868cca0eff9ff11fe2c89b5f4c88dfbafed6b2c40f7e` |
| Amostras `3b59fcbe` — controle independente 2 de 4 processos −1,99% (`balanced2.json`) | `b5edb0baa1f96598fa3c8e078be29556c73e5ddc668be1ef3f046fd8ac6d4f34` |

</details>

### Parecer local de `3b59fcbe` e revisão V01–V08

O parecer independente `COMMENT` apontou sete itens de baixa gravidade.
O responsável autorizou as correções V01–V07, o registro de V08 e a atualização
do PR #297. Condicionou commit e push à aprovação dos benchmarks e da CI completa.

- **V01** — o medidor pareado usa as razões exatas de tempo por iteração e os
  decimais originais das fases até decidir se a diferença supera 10%. Nos dois
  formatos, o valor exato e o inferior passaram e o superior falhou. A repetição
  dos 28 pares históricos preservou as 140 decisões. Os 210 indicadores
  corresponderam ao recálculo independente a partir das amostras brutas.
- **V02** — os três timeouts aceitam até 2.147.483 segundos, limite em segundos
  inteiros para o temporizador de 32 bits em milissegundos no Linux.
  As sondas com 3.000.000 e 10¹⁰ segundos passaram a retornar 2 antes de iniciar os
  processos. O medidor mantém o diagnóstico e o relatório incompleto se houver
  estouro durante a execução. Passaram 19 testes pareados e 12 intercalados em
  cada plataforma (macOS e Linux ARM64).
- **V03–V07** — a instrução de atualização no primeiro commit após o squash
  referencia o próprio squash. As seções anteriores registram as validações e
  a origem dos ensaios. A descrição do PR reúne tipo, vínculo com issues e
  checklist. A especificação esclarece que o cálculo da norma ocorre por varredura.

O Criterion no macOS ARM64 completou 78 casos em sete suítes. Com 10 mil
memórias, a mediana e o intervalo de 95% foram **3,303 ms (3,258–3,355 ms)**
na híbrida e **2,575 ms (2,504–2,609 ms)** na semântica. A execução usou
`3b59fcbe` com os mesmos arquivos de compilação, benchmarks Rust e código de
busca desta revisão.

As três séries a seguir reutilizaram os binários A e B identificados acima, em
Linux ARM64, CPU lógica 2, 2 sessões e 10 pares de 31 blocos. A coluna lexical
mostra a variação pareada da segunda instância em relação à primeira no A/A.

| Série | A híbrida (ms) | B híbrida (ms) | Variação pareada | B mais rápido | A/A máx. híbrida | A/A máx. geral | A/A lexical |
|---|---:|---:|---:|---:|---:|---:|---:|
| 3 processos, primeira | 3,130 | 3,006 | −3,71% | 10/10 | 4,48% | 5,67% | +0,79% |
| 3 processos, repetição | 3,126 | 3,043 | −2,58% | 10/10 | 1,01% | 1,61% | +0,12% |
| 4 processos, controle externo | 3,142 | 3,080 | −1,95% | 10/10 | 1,67% | 1,67% | −0,33% |

**V08** — os controles avaliam a estabilidade de cada série. A comparação
com quatro processos separa as cargas de A/A e A/B. A possível influência
da carga desigual no resultado lexical continua em aberto. Os percentuais
comparam P0–P2 à base e não estimam ganho de desempenho das correções V01–V07.

| Evidência desta rodada | SHA-256 |
|---|---|
| Medidor intercalado | `ef714955b1ac9aa9e4117c83474867dcda68612edaaa8cca02e0d386fd2d317c` |
| Amostras da primeira série | `86f38d230902355c65fb95db576c99a542de868f2c90b4571cfbe284d7a7d838` |
| Amostras da repetição | `4025dcde5b4e9091350d88e6fef802eaf7cc5b7fd0a20ac10ff22741aa4e014c` |
| Amostras de quatro processos com o mesmo `sensitivity.py` | `2d57e5c6b232342cf702850850022bbc2846f2b6833e737a49151c0f8c3816ba` |

O PR registra os resultados da CI vinculados ao commit publicado. Continuam
pendentes a medição absoluta da busca híbrida no Linux x86-64, a revisão
independente do novo commit, o recibo humano `H1` e a decisão de merge.

## post-297-handoff-reconciliation-2027-01-02

Reconciliação da branch `codex/engram-post293-handoff` (PR `#295`) sobre `origin/main` `e8121cfdb159a279cd6d0fd10d127acf3602d815` (após merges de `#298` em `b89bf2fc` e `#297` em `e8121cfd`), preservando ambas as seções históricas e os pareceres de 2026-12-25 e 2026-12-26 sem tocar código Rust, SDKs ou workflows.
