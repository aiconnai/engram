# Engram Harness Spec

| Field | Value |
|-------|-------|
| Project | `engram` |
| Active sprint | `Remediação pós-levantamento 2026-10-26` |
| Active task | `remediation-2026-10-26` |
| Started | `2026-10-26` |
| Owner | `Ronaldo + agents (Claude Code + Claude Code Sonnet reviewer)` |
| Active spec | `docs/harness/SPEC.md` |
| Active plan | `docs/harness/progress/2026-10-26-remediation.md` |
| Tracker | Owner (chat, 2026-10-26): "resolva tudo o mais paralelo possível" → 6 branches locais paralelas a partir de `08cb17a4`; push, PR, merge, tag, release, publicação e remoção de branches/worktrees **não** autorizados (aguardam decisão explícita do owner) |

## Escopo da sprint ativa

> **Este SPEC é o escopo da sprint/tarefa ativa do harness. Não é o blueprint completo do produto.**
> - Blueprint de Harness Memory (produto): [`docs/rfcs/0001-harness-memory-product-boundary.md`](../rfcs/0001-harness-memory-product-boundary.md)
> - Regras de dados (sistema): [`../INVARIANTS.md`](../../INVARIANTS.md)
> - Standards gerais: [`../../STANDARDS.md`](../../STANDARDS.md)
> - Erros & lições: [`../../ERRORS_AND_LESSONS.md`](../../ERRORS_AND_LESSONS.md)

## Tarefa ativa: Remediação pós-levantamento 2026-10-26

- **Mandato**: o levantamento read-only de 2026-10-26 achou o estado vivo defasado e regressões; o owner
  pediu "resolva tudo o mais paralelo possível" (chat, 2026-10-26).
- **Plano**: [`plans/2026-10-26-remediation-plan.md`](./plans/2026-10-26-remediation-plan.md). **Log ativo e evidência**
  (alvo do campo `Active plan`): [`progress/2026-10-26-remediation.md`](./progress/2026-10-26-remediation.md).
- **Base**: `08cb17a4` (= `main` local `b29cd16c` + `refactor(storage): complete turso-sunset`).
- **Execução**: 6 branches **locais** paralelas (WT1 `fix/workspace-batch-auth`, WT2 `fix/supply-chain-2026-10`,
  WT3 `fix/release-pipeline`, WT4 `fix/mcp-surface-honesty`, WT5 `chore/harness-live-state`,
  WT6 `docs/product-status`). O integrador mescla numa branch de integração, roda o CI completo e só então
  finaliza os SHAs em `progress.md`.
- **Em escopo (WT5, estado vivo e governança)**: transição de sprint; campos vivos e log retroativo de
  `d922a60e`, `e04d3307`, `c9de7136`, `b29cd16c`; proveniência do veredito de 2026-10-14; `CLAUDE.md`,
  `AGENTS.md`, `CONTRIBUTING.md` e docs do harness (caminhos e comandos obsoletos); fechamento do plano
  antigo e de D1/D7/D9; triagem dos minors adiados (`known-issues/`, `risk-register.yaml`).
- **Exceção explícita para scripts do harness** (`docs/harness/bin/*` é process-critical): somente as
  correções do canvas [`2026-10-26-harness-script-fixes`](./canvas/2026-10-26-harness-script-fixes.md) em
  `check-live-state.sh` (autoridade de review derivada de `progress.md`), `test-check-live-state.sh`,
  `bootstrap.sh` (contador MCP, `CLAUDE.md`), `quarterly-audit.sh` (`CLAUDE.md`) e os pisos do tripwire
  (`live_state` 40 para 44, `context_budget` 49 para 50) em `run-offline-lane.sh`/`test_offline_lane.py`, mais um
  teste do contador MCP em `test_context_budget.py`. Essas mudanças **não são
  autoritativas** até haver review independente ou sign-off do owner (WHAT_WE_DONT_DO).
- **Fora de escopo**: push, PR, merge, tag, release, publicação, remoção de branches/worktrees, settings do
  GitHub, produção, dados reais, chamadas pagas, código de produto e CI/dependências (outras frentes),
  weakening de gate, receipt ou PASS fabricado.
- **Gates**: `bootstrap.sh`, `doctor.sh`, `check-live-state.sh` estrito, lane offline e `git diff --check`.
  O gate completo (`sensors.sh`) e o post-gate com receipt humano ficam com o integrador/owner.

## Follow-up autorizado — 2026-10-27

A pilha #244–#262 está mesclada no main `2e84a594`. O GO antigo encerrou às 09:35Z.
Novo GO do owner (chat): diagnosticar Nightly, corrigir defeitos confirmados e lacunas
relevantes de testes, resolver a proposta de verify-tag e preparar release/aviso de migração;
entregar evidências e recomendação antes de publicar ou executar mudanças operacionais.
O [plano do follow-up](plans/2026-10-27-nightly-release-readiness.md) detalha paths e aceite.
Permite alterações e verificações locais; não autoriza push/PR/merge, tags de release,
publicação, envio de avisos, deleções ou settings. Os limites históricos acima referem-se
à frente WT5 original; este follow-up inclui os testes, o fix de scoping e os defeitos confirmados do gerador
de metadados de SDK ali delimitados.

## Follow-up autorizado — 2026-11-01, P0 export Markdown

Owner autorizou seguir no P0 independente após o plano v3. Correção local sobre main revalidada,
testes RED/GREEN, paths/permissões/expiração/integridade/atomicidade e catálogo/reference, com
verificação no candidato. [Log](progress/2026-11-01-markdown-export-safety.md),
[canvas](canvas/2026-11-01-markdown-export-safety.md). Tag 0.24.0 aguarda resultado; sem autorização
de push/PR/merge/tag/publicação, configs reais, RFC0004a ou programa inteiro de evolução.

Follow-up da revisão: corrigir compatibilidade das tags e custo de sincronização na branch export,
revalidar em Linux/macOS e registrar RISK-0011 para import em candidato separado. Sem ampliar para
projeção Git. [Log retomável](progress/2026-11-01-markdown-portability-followup.md).

RISK-0011: branch local separada `fix/markdown-import-safety`, baseada no export `9bca4efa`.
Leitura ancorada limitada, modo conforme raiz e autorização/classificação/aplicação transacionais;
fixtures temporárias com principals reais antes da correção. [Canvas](canvas/2026-11-01-markdown-import-safety.md)
e [log](progress/2026-11-01-markdown-import-safety.md). Mesmos limites operacionais do P0.

## Follow-up autorizado — release closeout, 2026-11-07

Owner pediu executar a sequência revisada após a avaliação de07/11: candidato isolado baseado
no fix SDK2c7544db sobre main7ca7a9b8, reconciliação documental/risco e evidência local para
decisão final. [Plano](plans/2026-11-07-release-closeout.md),
[canvas](canvas/2026-11-07-release-closeout.md). Inclui o defeito CDPATH reproduzido no verificador,
seus testes e a documentação útil do passo6. Sem Rust/API/schema/versões ou novos gates.
H1 humano continua necessário antes de upstream; merge/tag/publicação/notices/settings/cleanup
mantêm decisão própria. A [evolução v4](plans/2026-11-07-engram-evolution-plan-v4.md) atualiza
base/dependências; não aceita RFC0004a nem inicia experimentos ou execução operacional.

## Tarefa anterior: Turso/libSQL sunset v0.24.0

- **Status**: implementação concluída e commitada em `08cb17a4` (2026-10-23); sensores completos PASS
  registrados em `.sensors-last` (310 s). **Post-gate `PENDING`**: não há receipt humano; o parecer Sonnet
  `v2` é opinião, não aprovação. Release, tag e publicação **não** foram feitos.
- **Decisão existente**: [ADR-STORAGE-20260816-1](../adr/2026-08-16-turso-backend-deprecation-and-sunset.md), aceito.
- **Plano e evidência**: [turso-sunset](./progress/2026-10-23-turso-sunset.md).

## Tarefa anterior: Engram comprehensive improvement — ondas 0-6 (concluída em 2026-10-14)

- **Plano histórico**: [`plans/2026-10-02-engram-comprehensive-improvement-plan.md`](./plans/2026-10-02-engram-comprehensive-improvement-plan.md) (encerrado; sem as ondas 5-6).
- **Progress log (Lane P — harness/governança/CI docs)**: [`progress/2026-10-05-improvement-lane-p.md`](./progress/2026-10-05-improvement-lane-p.md)
- **Progress log (Lane R — Rust/produto)**: [`progress/2026-10-05-improvement-lane-r.md`](./progress/2026-10-05-improvement-lane-r.md)
- **Baseline de execução**: `1952f3b461fe7a8f8a6b5c106ac8c4f5929bae91`. Inventário: [`audits/2026-10-02-improvement-baseline.md`](./audits/2026-10-02-improvement-baseline.md)
- **Decisões do owner (2026-10-05, chat, históricas)**: ADR `agent-harness-hardening-v1` **aceito**; runners da Onda 4 só com *fake writer*, offline; budget WAL 64 GiB configurável; `defer_embedding=true` enfileira em background. A autorização de execução daquele programa (commits locais, ondas 0-4) **expirou com o programa** e não vale para outras sprints.
- **Status**: completed (2026-10-14) — as 25 tarefas do plano e as tarefas G1, P1 e Q2F concluídas com revisão SDD independente; lanes integradas (INT); revisão final do branch (Opus): *Ready with fixes*, 0 Critical, corrigida na onda FINALFIX. Ondas 5 e 6 pós-merge (`661b140`..`b1fd869`): `quinn-proto` e deadlock Bash 5.3 em `doctor.sh`, `LazyLock`, `CloudStorage::upload` Invariante #27, `v49` `media_assets` (`#235`), leituras de mídia limitadas (`#236`), wiring `SessionStart`/`PostToolUse`/`SyncWorker` (`#237`), retry `-shm` macOS (`#238`), `aws-sdk-s3` + `rustls 0.23.46` (`#239`), SDKs `161 -> 0` (`G-2`, `G-4`, `G-5`), normalizador de erros MCP (`G-6`, `G-7`, `G-10`), `P1`/`G1`, RFCs 0009–0011, `O2` (73 `.raw`), preparação `v0.24.0` Core / `v0.7.0` SDKs. Registro: [`reviews/2026-10-05-comprehensive-improvement/README.md`](./reviews/2026-10-05-comprehensive-improvement/README.md).
- **Proveniência**: o veredito [`2026-10-14`](./reviews/2026-10-14-engram-comprehensive-improvement-post.md) não registra reviewer, intervalo nem receipt; ver a [nota de proveniência](./reviews/2026-10-14-engram-comprehensive-improvement-post-provenance.md). Review Canvas do programa: **ausente** (desvio registrado em [`audits/2026-10-02-improvement-baseline.md` §9](./audits/2026-10-02-improvement-baseline.md)).

## Tarefa anterior: Agent harness hardening v1 — Wave 0 governance

- **Branch**: `feat/harness-hardening-v1`
- **Progress log**: [`progress/2026-07-21-agent-harness-hardening-v1.md`](./progress/2026-07-21-agent-harness-hardening-v1.md)
- **Status**: superseded 2026-10-05 — governance proposal landed; the ADR was
  **accepted by the owner on 2026-10-05** (see the ADR acceptance record). The
  executable waves now run as part of the comprehensive improvement program above.

### Em escopo

- Proposed trust-boundary ADR, active plan, Review Canvas, and external-reference intake.
- Synchronized `SPEC.md` and `progress.md` live-state routing.
- Independent review under the existing pre-change gates.

### Fora de escopo

- Executable runner, schemas, validators, sandbox adapter, review-parser
  migration, merge gate, CI/workflow changes, model routing, deployment, and
  production access.
- Rust, MCP, storage, SDK, dependency, or product behavior changes.

### Gates esperados

- `bash docs/harness/bin/bootstrap.sh`
- `bash docs/harness/bin/doctor.sh`
- `bash docs/harness/bin/sensors.sh`
- `git diff --check`
- `bash docs/harness/bin/review-gate.sh post agent-harness-hardening-v1`
- Human acceptance of the ADR

## Tarefa anterior: Harness maintenance — live-state closeout

- **Branch**: `chore/harness-live-state`
- **Progress log**: [`progress/2026-06-27-harness-live-state-closeout.md`](./progress/2026-06-27-harness-live-state-closeout.md)
- **Status**: completed (2026-07-10) — fechamento do estado vivo; review PASS em
  [`reviews/2026-07-10-engram-10-of-10-live-state-v4-post.md`](./reviews/2026-07-10-engram-10-of-10-live-state-v4-post.md).

### Em escopo

- Atualizar `docs/harness/progress.md` para deixar de apresentar
  `harness-bootstrap` como tarefa ativa.
- Atualizar este `SPEC.md` para manter o contrato `SPEC.md` ↔ `progress.md`
  exigido pelo `doctor.sh`.
- Registrar um novo log de progresso curto para esta tarefa de housekeeping.
- Atualizar o metadata de último commit/review/sensores com evidência atual.
- Adicionar `docs/harness/bin/check-live-state.sh` e `docs/harness/bin/test-check-live-state.sh` como exceção escopada para tornar o live state self-checking.
- Registrar `docs/harness/canvas/2026-07-09-engram-10-of-10-live-state.md` para a mudança de script do harness.

### Fora de escopo

- Mudanças em scripts do harness além da exceção explícita `check-live-state.sh`/`test-check-live-state.sh`; gates, invariants, policy, workflows, MCP,
  storage, SDKs ou código Rust.
- Escolher ou iniciar um follow-up de produto; este closeout só deixa o estado
  canônico pronto para a próxima branch real.

### Gates esperados

- `bash docs/harness/bin/bootstrap.sh`
- `bash docs/harness/bin/doctor.sh`
- `bash docs/harness/bin/sensors.sh quick`
- `bash docs/harness/bin/review-gate.sh post engram-10-of-10-live-state`

## Sprint encerrada: Harness Engineering v0 — bootstrap & core gates

- **Branch**: (branch atual do trabalho)
- **Progress log**: [`progress/2026-05-30-harness-bootstrap.md`](./progress/2026-05-30-harness-bootstrap.md)
- **Status**: completed — implementação inicial do harness operacional
  inspirado no modelo mbras-backend, adaptado para Rust + MCP + multi-SDK +
  dual CLI (Claude Code + Claude Code Sonnet), já integrada em `main`.

### Em escopo (v0)

- Criar estrutura `docs/harness/` completa (README, SPEC, INVARIANTS, GATES, CODE_REVIEW_POLICY, progress.md, bin/ scripts, reviews/, known-issues/, progress/).
- Implementar `bootstrap.sh` — orientação rápida, read-only, <50 linhas, imprime estado + ordem de leitura.
- Implementar `doctor.sh` — validação de consistência do harness (drift SPEC/progress, executáveis, referências à policy, bootstrap size, etc.).
- Implementar `sensors.sh` — wrapper determinístico com as etapas de `scripts/ci.sh` (alvo de `make ci`; fmt + clippy -D + testes paridade Linux + docs + MCP ref) + harness doctor + checks específicos de engram.
- Implementar `review-gate.sh` — generalizado para múltiplos reviewers (claude-sonnet, codex, local). Suporte a pre/post, range, continuity em FAILs, versionamento de artefatos, exclusão de paths do harness, timeout, prompt rico com fake-success patterns de Rust/MCP.
- Implementar `check-commit-msg.sh` — validador de Conventional Commits com scopes engram/harness.
- Criar `CODE_REVIEW_POLICY.md` adaptada para Rust, engram (MCP tools, hooks, embeddings, storage invariants, cross-SDK), e o cenário dual-CLI atual.
- Criar `GATES.md` com thresholds, fake-success patterns específicos (ex.: tests passando só com features locais mas falhando em CI Linux, schema version drift, MCP protocol breakage, embedding cache bounds violados, etc.).
- Criar `WHAT_WE_DONT_DO.md` como política explícita de escopo negativo para evitar expansão silenciosa de mudanças de harness.
- Criar `docs/harness/canvas/` com template de Review Canvas para mudanças complexas.
- Adicionar `baseline.sh`, `quarterly-audit.sh`, lanes opcionais em `sensors.sh` e guard de review para `docs/harness/bin/*`.
- Atualizar `AGENTS.md` e `Claude.md` para exigir `bootstrap.sh` no início de toda sessão.
- Atualizar pre-commit hook e/ou justfile para reforçar (sem quebrar fluxo atual).
- Seed de progresso para esta sprint + registro de decisões.
- Rodar o loop completo (bootstrap → pre → sensors → post) nesta própria implementação.
- Documentar como o harness se relaciona com o RFC 0001 (Harness Memory product boundary) e dogfooding futuro.

### Gates esperados para v0

- `bash docs/harness/bin/bootstrap.sh`
- `bash docs/harness/bin/doctor.sh`
- `bash docs/harness/bin/sensors.sh`
- `bash docs/harness/bin/review-gate.sh pre harness-bootstrap`
- `bash docs/harness/bin/review-gate.sh post harness-bootstrap`
- `make ci` (`scripts/ci.sh`; paridade mantida; `just ci` é alias opcional quando `just` está instalado)

### Fora de escopo (v0)

- Implementação completa de ingestão automática de eventos de harness no próprio engram (deixa para ENGRA-22+ seguindo RFC 0001).
- Mudanças em storage schema, MCP tools novos, ou intelligence/consolidation.
- Suporte nativo non-interactive exec para todos os CLIs (foco em prompt files + paste workflow para o cenário atual Claude Code + Claude Code Sonnet).
- Substituição total de `.githooks` ou CI GitHub workflows (o harness complementa, não substitui).
- Reabrir ou alterar RFC 0001 neste escopo.
- Mudanças em `INVARIANTS.md` (raiz) ou `STANDARDS.md` — apenas docs de processo do harness.

## Próximas iterações (v1+)

- Dogfooding: usar engram MCP + hooks para registrar sessões de harness, reviews, gate results como memórias com provenance forte.
- `memory_harness_*` tools ou seção dedicada.
- Agentes especializados em harness (planner, verifier, context-engine) como MCP tools ou personas em `docs/harness/agents/`.
- Integração mais profunda com Claude Code Sonnet como reviewer externo non-interactive.
- Suporte a Linear/GitHub sync de tasks no harness (se aplicável ao fluxo de engram).

## Emenda 2026-06-05 — cross-harness improvements

O plano `docs/harness/plans/2026-06-05-engram-harness-improvement-execution-plan.md` adiciona melhorias inspiradas no harness mbras sem importar comportamento de domínio externo:

- Escopo negativo explícito em `WHAT_WE_DONT_DO.md`.
- Review Canvas para evidência em mudanças complexas.
- Guard para mudanças em `docs/harness/bin/*`.
- Baseline snapshot barato.
- Lanes opcionais em `sensors.sh` que não substituem o gate completo.
- Auditoria periódica evidence-only.

## Critérios de Saída da Sprint v0

- Estrutura completa + scripts executáveis + doctor.sh verde.
- Esta própria task passou pelo loop completo (pre + sensors all-green + post PASS).
- AGENTS.md e Claude.md atualizados e bootstrap rodado com sucesso.
- README do harness explica o posicionamento de engram como Memory Manager ideal para harnesses de outros projetos.
- Nenhum drift entre SPEC.md e progress.md; doctor.sh passa limpo.

---

**Nota**: Este SPEC é mutável durante a sprint. Atualizações de escopo vão para o log de progresso e (quando relevante) para um novo version do SPEC com nota de data. Invariants do harness não mudam sem ADR + gates anteriores.

## Follow-up local — candidato integrado Markdown, 2026-11-01

Combinar remediação646636f6 com import1faa5c6f em worktree/branch nova; reter79889460 e hardening,
validar CLI/SDKs/MCP review default, omitir entradas ocultas do vault, rodar gates no candidato.
[Log](progress/2026-11-01-markdown-release-integration.md), [canvas](canvas/2026-11-01-markdown-release-integration.md).
Sem publicar, alterar branch principal ou renovar mandato remoto da branch anterior.

## Follow-up autorizado — Markdown architecture (2026-11-02)

Owner approved local deepening of Markdown export/import together, preserving
public behavior and extracting only shared auth policy. Separate worktree based
on 60ed4eec; [plan](plans/2026-11-02-markdown-portability-core.md) and
[evidence](progress/2026-11-02-markdown-portability-core.md). No remote authority added.

## Release execution follow-up — missing artifact signer, 2026-11-07

Owner requested publication after PR265 merge. Preflight on85502ad8 found the Core
workflow calls a helper removed in3128d444. Bounded local restoration, real bundle
regressions in the existing packaging suite, cleanup/strict envelope checks, docs
and verification are authorized necessary remediation. [Canvas](canvas/2026-11-07-release-attestation-helper.md).
No Rust/API/schema/versions or governance implementation changes. Tag/upload waits
for a fixed reviewed candidate and protected-publication configuration.

## Follow-up local — RUSTSEC-2026-0459 (2026-11-10)

Delegated by the read-only main review of 2026-11-09 (`85502ad8`): update `rusqlite` so both
lockfiles carry `libsqlite3-sys >= 0.39.0`. Scope: `Cargo.toml`, `Cargo.lock`, `fuzz/Cargo.lock`
and mechanical compile/test fallout; no schema, MCP, SDK, other dependency or advisory exception.
[Log](progress/2026-10-26-remediation.md#rustsec-2026-0459-rusqlite-update--2026-11-10).
Local commits only: push, PR, merge, tag, publication and GitHub settings await the owner.

## Follow-up autorizado — remediação pré-v0.24.0 (Opção A + fechamento PR #277, 2026-11-12 / 2026-11-13)

Após os merges autorizados pelo owner dos PRs `#266`–`#276` em `main` até `37ef480a` (`#266` helper de
assinatura, `#267` `rusqlite` `0.41.1`, `#268` A-1..A-4, `#270` B-1/B-2, `#274` `vitest` `5.1.0` /
`@types/node` `22`, `#275` `SECURITY.md`/`CLAUDE.md`, `#276` `CHANGELOG.md`) e habilitação de
controles GitHub (private vulnerability reporting, secret scanning + push protection, Dependabot e
rascunhos privados `GHSA-8xxr-p5q8-c7cg` / `GHSA-6q7w-w273-gq6p`), a revisão de prontidão
`85502ad8..37ef480a` identificou 13 achados e guardas pendentes pré-tag. O owner escolheu a **Opção A**
(`Node >= 22.12`, worktree isolado sobre `origin/main` `37ef480a`, abertura do PR `#277`) e, após a
publicação de 4 advisories RustSec em 2026-11-13, autorizou explicitamente (`A1` + `A2`, chat):
- **Escopo autorizado**: corrigir os 13 achados de `85502ad8..37ef480a`, o bloqueio de overwrite
  cross-workspace no import Markdown (`GHSA-6q7w-w273-gq6p`), `A-5`/`A-6`/`A-7`/`Q-A`, compressão em
  `ID_SCOPED_TOOLS`, `decay` single-ID, modo `read_only` nos hooks, `refs/remotes/origin/main`
  canônico em `verify-release-tag.sh`/`sdk-release.yml`, paridade SDKs Python/TypeScript, atualização do
  `Cargo.lock` para `rustix 1.1.6` (`RUSTSEC-2026-0486`), `quinn-proto 0.11.19` (`RUSTSEC-2026-0523`/`0524`)
  e `quinn-udp 0.5.16` (`RUSTSEC-2026-0538`), reconciliação documental/live-state
  ([Canvas](canvas/2026-11-12-pre-v0.24.0-remediation.md);
  [Log](progress/2026-10-26-remediation.md#pre-v0240-review-remediation-option-a--2026-11-13)),
  `git push` da branch `fix/pre-v0.24.0-remediation`, merge do PR `#277` em `main` após todos os checks
  obrigatórios verdes no `HEAD` exato (registrando `H1` como pendente, sem fabricar receipt humano) e
  execução do dry-run de `release.yml` (`dry_run=true`) sobre o `main` mesclado.
- **Fora de escopo / fronteira remota**: `B-3`/`B-4` (`fu-archival`), refatoração `SAVEPOINT`
  `is_autocommit()` e mutante sobrevivente ficam adiados para `v0.24.1`. Receipts humanos `H1`,
  assinatura/push da tag `v0.24.0`, publicação dos advisories `GHSA-*` e publicação em crates.io, PyPI,
  npm ou Homebrew permanecem **excluídos** até execução/decisão humana separada.

## Closeout pós-release v0.24.0 (2026-11-14)

Após o merge do PR `#277` (`f4be2c401789917c0bb1d27469ac0d992d8d712d`) em `main` com todos os
checks obrigatórios verdes e dry-runs de `release.yml` (`43531227625`) e `sdk-release.yml`
(`43547337840`) aprovados em `f4be2c40`, o owner assinou e enviou a tag `v0.24.0` e autorizou
explicitamente (`A1` + `A2`, chat, 2026-11-14):
- **Escopo autorizado**: aprovar o deployment `release-github` (`26634632310`) na execução
  `43611154035` do workflow `Release`, validar o GitHub Release `v0.24.0` publicado (`2026-11-14T17:05:28Z`)
  com `scripts/verify-github-release.sh` nos 4 alvos, publicar como estão os advisories
  `GHSA-8xxr-p5q8-c7cg` e `GHSA-6q7w-w273-gq6p` (sem solicitar CVEs) e abrir/validar/mesclar este PR
  de reconciliação (`docs/releases/channel-matrix.toml`, `SECURITY.md`, `CLAUDE.md`, `CHANGELOG.md`,
  `docs/releases/v0.24.0-readiness.md`, canvas e documentos do harness).
- **Fora de escopo / pendências preservadas**: publicação em `crates.io`, PyPI, npm ou Homebrew e
  solicitação de CVEs permanecem **excluídas**; receipts humanos `H1` permanecem **pendentes** (nunca
  fabricados).

## Manutenção pós-v0.24.0 (Opção A2, 2026-11-16)

Após o merge do PR `#278` (`e5767618cd50fa1b71ef886b0f94b37b0694734e`), o owner selecionou a
**Opção A2** (`2026-11-16`, chat) e autorizou abrir, validar no CI e mesclar este pacote de
manutenção pós-`v0.24.0`:
- **Escopo autorizado**: adicionar teste unitário para `ExtractedEntityType::default_confidence` em
  `src/intelligence/entity_extraction.rs` (fechando o mutante sobrevivente do `Nightly` `43702773481`),
  encaminhar os caminhos de arquivamento em lote (`B-3`/`B-4`: `retention.rs`,
  `consolidation_offline.rs` e `conflicts.rs`) por `pub(crate) fn archive_memory_if_active` em
  `src/storage/queries/lifecycle.rs` com bookkeeping completo (`version`, `memory_versions`,
  `memory_events`, `sync_state.pending_changes`) sem alterar a API pública Rust, usar `BEGIN IMMEDIATE`
  quando `conn.is_autocommit()` for verdadeiro em `SavepointGuard` e `reset_interrupted_sync`
  preservando `SAVEPOINT` aninhado, fechar os 2 achados `[LOW]` de
  [`2026-11-14-remediation-2026-10-26-post.md`](reviews/2026-11-14-remediation-2026-10-26-post.md)
  (`v0.24.0-readiness.md`, `CLAUDE.md` e escopo `release` em `check-commit-msg.sh`), documentar o
  [Canvas](canvas/2026-11-16-post-v0.24.0-maintenance.md) e mesclar na `main` com CI verde.
- **Fora de escopo / pendências preservadas**: publicação externa em `crates.io`, PyPI, npm ou
  Homebrew permanece **excluída**, e os receipts humanos `H1` permanecem **pendentes** (nunca
  fabricados).

## Hotfix `context_quality`, `[LOW]` `worker.rs` e reconciliação de harness/riscos (Frente 1, 2026-11-19)

Após os merges dos PRs `#279` (`3b1cdb15`), `#281` (`33992508`, exceção governada `RUSTSEC-2026-0543`
para `chrono 0.4.43` até `2026-12-31`) e `#280` (`597b71d3`, diretórios canônicos em `pyproject.toml`
e `package.json`), a revisão integral do repositório em `2026-11-19` identificou queries SQL quebradas
contra colunas inexistentes (`deleted_at` e `tags`) em `src/intelligence/context_quality/` e drift de
estado vivo/riscos pós-`#280`/`#281`. O owner autorizou atacar a **Frente 1** em um PR enxuto sobre
`origin/main` (`597b71d3`):
- **Escopo autorizado**: alinhar `conflicts.rs`, `duplicates.rs` e `report.rs` com `SCHEMA_VERSION = 49`
  (`valid_to`, `expires_at`, `lifecycle_state`, `memory_tags` e isolamento por `workspace`), rotear
  `ResolutionType::DeleteBoth` por `pub(crate) fn delete_memory_if_active` (preservando eventos,
  invalidação de `crossrefs`, `sync_state` e API pública Rust), propagar erros reais de banco em
  `auto_consolidate::run_consolidation`, fechar o achado `[LOW]` de rollback em falha de `COMMIT` em
  `src/sync/worker.rs` (`ResetTxGuard`), sincronizar `docs/harness/risk-register.yaml` (`RISK-0008`,
  `RISK-0010`, `RISK-0011`), `CLAUDE.md` e documentos do harness
  ([Canvas](canvas/2026-11-19-context-quality-and-harness-sync.md)), e abrir o PR contra `main`.
- **Fora de escopo / pendências preservadas**: merge em `main` aguarda decisão/validação após CI verde;
  publicação externa em `crates.io`, PyPI, npm ou Homebrew, push de novas tags e remoção de
  branches/worktrees permanecem **excluídos**; receipts humanos `H1` permanecem **pendentes** (nunca
  fabricados).

## Preparação do candidato de patch `v0.24.1` (Frente 2, 2026-11-19)

Após o merge do PR `#282` (`1c8dd209e4291c0e55c5add0935f62dea5baf18e`, CI push `44457161667` verde),
o owner selecionou a **Frente 2** (`2026-11-19`, chat) para preparar o candidato de patch `v0.24.1`
consolidando `#278`–`#282` sobre `v0.24.0` (`f4be2c40`):
- **Escopo autorizado**: atualizar `Cargo.toml`, `Cargo.lock` e `fuzz/Cargo.lock` para `engram-core = 0.24.1`
  (mantendo `engram-types = 0.24.0` e SDKs Python/TypeScript em `0.7.0`), atualizar os caminhos
  informativos em `docs/security/advisory-exceptions.toml`, adicionar a seção `## [0.24.1]` em
  `CHANGELOG.md`, reobservar registries read-only e preparar `docs/releases/channel-matrix.toml`
  (`core_version = "0.24.1"`, `expected_present = false`, `latest_released_tag = "v0.24.0"`),
  documentar a prontidão e o runbook em `docs/releases/v0.24.1-readiness.md` e
  [`2026-11-19-prepare-v0.24.1.md`](canvas/2026-11-19-prepare-v0.24.1.md), e abrir o PR de preparação.
- **Fora de escopo / pendências preservadas**: merge em `main`, execução de dry-runs remotos pós-merge,
  assinatura/push da tag `v0.24.1`, criação do GitHub Release `v0.24.1` e publicação em `crates.io`,
  PyPI, npm ou Homebrew permanecem sujeitos a decisões/aprovações humanas separadas; receipts humanos
  `H1` permanecem **pendentes** (nunca fabricados).

## Plano `2026-12-31` de exceções RustSec, âncora `metadata.as_of` e `url 2.5.9` (Frente 3 + Opção A, 2026-11-19 / 2026-11-29)

Após o merge do PR `#283` (`531a8012`) e aprovação dos dry-runs de `release.yml` (`44535566914`) e
`sdk-release.yml` (`44535572381`) em `531a8012`, o owner selecionou a **Frente 3** (`2026-11-19`, chat) e,
em `2026-11-29`, autorizou a **Opção A** após a publicação do advisory `RUSTSEC-2026-0592` (`url <= 2.5.8`):
- **Escopo autorizado**: substituir o `TODAY = date(2026, 10, 5)` fixo em
  `scripts/test_check_security_exceptions.py` pela âncora determinística `[metadata].as_of` validada por
  `scripts/check-security-exceptions.py` (`as_of = 2026-11-29` em `docs/security/advisory-exceptions.toml`,
  sem estender os vencimentos `2026-12-31`), atualizar `url` `2.5.8` → `2.5.9` (`form_urlencoded`
  `1.2.2` → `1.2.3`) em `Cargo.lock` para fechar `RUSTSEC-2026-0592`, registrar o plano empírico por ondas
  (`W1-PDF`, `W2-ONNX`, `W3A`/`W3B`/`W3C`) em
  [`2026-11-19-rustsec-2026-12-31-remediation-plan.md`](plans/2026-11-19-rustsec-2026-12-31-remediation-plan.md)
  e [`2026-11-19-security-exceptions-plan.md`](canvas/2026-11-19-security-exceptions-plan.md), sincronizar
  `CHANGELOG.md`, `docs/releases/v0.24.1-readiness.md`, `CLAUDE.md` e `RISK-0008` em
  `docs/harness/risk-register.yaml`, enviar a branch ao PR `#284`, mesclar na `main` com todos os checks de
  `2026-11-29` verdes e reexecutar os dry-runs de `release.yml` (`v0.24.1`, `dry_run=true`) e
  `sdk-release.yml` (`channel=all`, `dry_run=true`) no novo SHA da `main`.
- **Fora de escopo / pendências preservadas**: assinatura/push da tag `v0.24.1`, criação do GitHub Release
  `v0.24.1`, publicação externa em `crates.io`, PyPI, npm ou Homebrew, remoção de branches/worktrees e
  receipts humanos `H1` permanecem **pendentes** (nunca fabricados).

## Execução da Wave 1 (`W1-PDF`: `lopdf 0.47` sem `ttf-parser`) e `ed25519-dalek 3.0` (`RUSTSEC-2026-0620`) (2026-11-29)

Após o merge do PR `#284` (`8ddc788a`, CI push `46280593398` e dry-runs `46280644893`/`46280647522` verdes),
o owner selecionou atacar a **Wave 1 (`W1-PDF`)** (`2`, chat, `2026-11-29`) e, após a publicação em tempo
real do advisory criptográfico `RUSTSEC-2026-0620` (`curve25519-dalek < 5.1.0`), autorizou a **Opção 1**
(`1`, chat, `2026-11-29`):
- **Escopo autorizado**: atualizar `lopdf` `0.42.0` → `0.47.0` (`default-features = false`) e remover
  `pdf-extract` e `ttf-parser` (`0.25.1`, `RUSTSEC-2026-0192`) em `Cargo.toml`/`Cargo.lock` e
  `src/intelligence/document_ingest.rs` (com teto de descompressão de stream em `64 MiB` e validação
  limitada de `/MediaBox` direto, indireto e herdado via `/Parent`), aposentar `RUSTSEC-2026-0192` em
  `docs/security/advisory-exceptions.toml` (`3` → `2` registros) com guarda fail-closed `locked_crates` em
  `scripts/check-security-exceptions.py`, atualizar `ed25519-dalek` `2.1` → `3.0.0` (`curve25519-dalek`
  `4.1.3` → `5.1.0`, fechando `RUSTSEC-2026-0620` sem alterar assinaturas RFC 8032 nem `ZeroizeOnDrop`),
  documentar em [`2026-11-29-w1-pdf-and-ed25519-remediation.md`](canvas/2026-11-29-w1-pdf-and-ed25519-remediation.md),
  abrir o PR contra `main`, validar todos os checks obrigatórios verdes e fazer merge na `main`.
- **Fora de escopo / pendências preservadas**: assinatura/push de tags de release, criação de GitHub Release,
  publicação externa em `crates.io`, PyPI, npm ou Homebrew, remoção de branches/worktrees e receipts humanos
  `H1` permanecem **pendentes** (nunca fabricados).

## Execução da Wave 2 (`W2-ONNX`: `tokenizers 1.0.0-rc.5` sem `paste` e `.cargo/audit.toml` vazio) (2026-11-29)

Após o merge do PR `#285` (`5f9d2d53`, `9/9` workflows push na `main` verdes), o owner autorizou atacar a
**Wave 2 (`W2-ONNX`)** (`1`, chat, `2026-11-29`):
- **Escopo autorizado**: atualizar `tokenizers` opcional `0.23.1` → `1.0.0-rc.5` (features pure-Rust em
  `onnx-embed` / `local-embeddings`, removendo `paste 1.0.15` `RUSTSEC-2024-0436`, `macro_rules_attribute` e
  `onig`/`onig_sys` de `Cargo.lock`), adaptar `src/embedding/onnx.rs` (`canonicalize_file` + `from_json` +
  `EncodeOptions::default()`), esvaziar `.cargo/audit.toml` (`ignore = []`), aposentar `RUSTSEC-2024-0436`
  em `docs/security/advisory-exceptions.toml` (`2` → `1` registro restante: `RUSTSEC-2026-0543` `chrono`) com
  guarda fail-closed `locked_crates` para `paste` em `scripts/check-security-exceptions.py`, documentar em
  [`2026-11-29-w2-onnx-tokenizers-remediation.md`](canvas/2026-11-29-w2-onnx-tokenizers-remediation.md), abrir
  o PR `#286` contra `main`, validar todos os checks obrigatórios verdes e fazer merge na `main`.
- **Fora de escopo / pendências preservadas**: Wave 3 (`W3A`/`W3B`/`W3C` `chrono -> jiff`), assinatura/push de
  tags de release, criação de GitHub Release, publicação externa em `crates.io`, PyPI, npm ou Homebrew,
  remoção de branches/worktrees e receipts humanos `H1` permanecem **pendentes** (nunca fabricados).

## Execução da Etapa A — Contratos Observáveis (`engram-watcher` MCP + `ADR-06` `Bidirectional`) (`2026-12-03`)

Após o merge do PR `#286` (`d3f5a6be`, `9/9` workflows push na `main` verdes) e a revisão arquitetural `v1.0`, o owner
autorizou (`1`, chat, `2026-12-03`, decisões `A3` e `A4`) executar **Etapa A + Etapa B** pela via nativa AGY antes do
`v0.24.1` e abrir PRs pequenas com gates completos (com autorização posterior de merge `1` em `2026-12-04` após `27/27` checks verdes):
- **Escopo autorizado (Etapa A, mesclado no PR `#287` em `7ca53b8b`)**: corrigir `engram-watcher` (`src/bin/watcher.rs`) para enviar o envelope canônico MCP
  `"method": "tools/call"` (`memory_create`) a `/v1/mcp` com fallback `ENGRAM_HTTP_API_KEY`, validar correlação de `id`,
  ausência de erro JSON-RPC/`ToolCallResult.isError` e `id > 0` antes de registrar sucesso (`V-01`..`V-03`), substituir
  `unbounded_channel` por fila limitada não-bloqueante (`1.024` itens / `16 MiB` UTF-8 com guard RAII `Drop` e drenagem
  limitada no shutdown, `V-04`..`V-05`), formalizar e implementar `ADR-06` em `src/sync/worker.rs` + `src/sync/cloud*.rs`
  (`SyncDirection::Bidirectional` recusando DB live conforme `INVARIANTS.md` #27, propagando erros remotos sem cair em
  push, convergindo snapshots offline via `SHA-256` + `ETag` condicional contra sidecar atômico `0600` e exigindo
  `force=true` em divergência, `V-13`..`V-14`), documentar em
  [`2026-12-03-adr-06-bidirectional-sync-and-mcp-contracts.md`](../adr/2026-12-03-adr-06-bidirectional-sync-and-mcp-contracts.md)
  e [`2026-12-03-etapa-a-observable-contracts.md`](canvas/2026-12-03-etapa-a-observable-contracts.md), e mesclar na `main` (`#287`).

## Execução da Etapa B (`V-06`..`V-10`: `StorageLock` pré-abertura, supervisor de ciclo de vida, garantias de HNSW e isolamento do `engram-pdf-worker`) (`2026-12-03`..`2026-12-04`)

Após o merge do PR `#287` (`7ca53b8b`) na `main` e autorização do owner (`1`, chat, `2026-12-04`) para mesclar os PRs `#287` e `#288` com todos os checks obrigatórios verdes:
- **Escopo autorizado da Etapa B (`#288`)**:
  - `V-06` (`I-01` / `I-08`): adquirir `StorageLock` sobre o diretório pai canônico (`0700` para diretórios criados, `0600` + `O_NOFOLLOW | O_CLOEXEC` para `.lock`) **antes** de `Storage::open` em `engram-server` e nos fluxos mutantes/contínuos do `engram-cli`, preservando comandos read-only livres de contenção;
  - `V-07`: supervisionar threads/runtimes de background e coordenar o encerramento gracioso do listener HTTP (`serve_http_with_shutdown`) quando `stdio` encerra por `EOF` em `TransportMode::Both` (incluindo execução supervisionada de `dream-phase` sem `tokio::spawn` fora de runtime e retenção de `StorageLock` caso algum writer local exceda o deadline de drain);
  - `V-08`, `V-09`, `V-10`: fechar a janela `persist -> observer -> checkpoint` com barreira de quiescência e backfill leve de IDs vivos em `warmup_hnsw_for_model`, tornar observáveis falhas de leitura/escrita de checkpoints (`checkpoint_hnsw_logged`), e isolar índices HNSW por `(model, dimensions, metric)`;
  - endurecer `engram-pdf-worker` com `env_clear()` (`LLVM_PROFILE_FILE=/dev/null`) e semáforo de concorrência (`MAX_CONCURRENT_PDF_WORKERS = 4`), mantendo `SCHEMA_VERSION = 49` inalterado, documentar em [`2026-12-03-etapa-b-runtime-lifecycle.md`](canvas/2026-12-03-etapa-b-runtime-lifecycle.md) e mesclar `#288` na `main` após CI verde.
- **Fora de escopo / pendências preservadas**: assinatura/push da tag `v0.24.1`, criação de GitHub Release, publicação externa em `crates.io`, PyPI, npm ou Homebrew, remoção de branches/worktrees e receipts humanos `H1` permanecem **pendentes** (nunca fabricados).

## Remediação de Supply Chain (`serde_json 1.0.157` — `RUSTSEC-2026-0649` e `RUSTSEC-2026-0650`) + Dry-Runs `v0.24.1` (`2026-12-08`)

Após o merge do PR `#288` (`b5c66d83`) e a publicação em `2026-12-07` dos advisories `RUSTSEC-2026-0649` e `RUSTSEC-2026-0650` contra `serde_json < 1.0.157`, o owner autorizou (`1`, chat, `2026-12-08`):
- **Escopo autorizado**: atualizar `serde_json` `1.0.149` → `1.0.157` em `Cargo.lock` e `fuzz/Cargo.lock` sem adicionar exceções em `.cargo/audit.toml`, `deny.toml` ou `docs/security/advisory-exceptions.toml`, validar `sensors.sh` completo e review independente read-only `PASS`, abrir e mesclar o PR na `main` com todos os checks obrigatórios verdes (sem `--admin`), e executar `release.yml` (`v0.24.1`, `dry_run=true`) + `sdk-release.yml` (`channel=all`, `dry_run=true`) sobre o SHA mesclado na `main`.
- **Fora de escopo / pendências preservadas**: Wave 3 (`RUSTSEC-2026-0543` `chrono`), assinatura/push de tags de release (`v0.24.1`), criação de GitHub Release, publicação externa em `crates.io`, PyPI, npm ou Homebrew, remoção de branches/worktrees e receipts humanos `H1` permanecem **pendentes** (nunca fabricados).

## Execução da Wave 3A+3C — higiene de features chrono/duckdb e renovação governada RUSTSEC-2026-0543 (2026-12-19)

Após o merge da PR `#290` (`2cda17b1`) em `main` e dry-runs verdes de `v0.24.1` (`49192275583`, `49192278151`, `49192281054`), o owner autorizou executar **Wave 3A+3C** em worktree isolado sobre `origin/main` (`2cda17b1`), validar com sensores + review independente read-only, abrir PR contra `main` e parar antes do merge:
- **Escopo autorizado**: trimar `chrono` para `default-features = false, features = ["std", "clock", "serde"]` em `Cargo.toml` e `crates/engram-types/Cargo.toml` (desabilitando a feature no-op `oldtime` e `wasmbind`, removendo as arestas de dependência `js-sys`/`wasm-bindgen` de `chrono` em `Cargo.lock` e `fuzz/Cargo.lock`), remover a feature `"chrono"` não usada de `duckdb` opcional em `Cargo.toml`, atualizar `docs/security/advisory-exceptions.toml` (`as_of = 2026-12-19`, `advisory_db_commit = "5b2b7853b76ff541d8c5af72de0f8b919abed179"`, `expires = 2027-03-19`), registrar o [Canvas](canvas/2026-12-19-w3ac-chrono-hygiene-and-renewal.md), reconciliar plano/risco/`CLAUDE.md`/`CHANGELOG.md`/`v0.24.1-readiness.md`, rodar gates + review independente e abrir PR contra `main`.
- **Fora de escopo / pendências preservadas**: adição de `jiff` e migração `W3B` (`v0.25.0`), quebra de API pública Rust, merge em `main`, assinatura/push da tag `v0.24.1`, criação de GitHub Release, publicação externa em `crates.io`, PyPI, npm ou Homebrew, remoção de branches/worktrees e receipts humanos `H1` permanecem **excluídos/pendentes** (nunca fabricados).

## Preparação pré-tag `v0.24.1` — consolidação de `CHANGELOG` e refresh do `channel-matrix` (`2026-12-19`)

Após o merge da PR `#291` (`e97b6551`) em `main` e dry-runs verdes de `v0.24.1` (`50526643444`, `50526645972`), o owner autorizou (`1`, chat, `2026-12-19`) abrir PR rápida pré-tag sobre `origin/main` (`e97b6551`), validando e parando antes do merge:
- **Escopo autorizado**: mover as entregas de `#290` e `#291` de `## [Unreleased]` para `## [0.24.1] - 2026-12-19` em `CHANGELOG.md` (incluindo entrada em `Version History`), atualizar `observed_utc` em `docs/releases/channel-matrix.toml` via `bump-version.py --refresh-matrix` (após re-observação read-only dos canais), reconciliar `docs/releases/v0.24.1-readiness.md` e manter `crates/engram-types/Cargo.toml` em `0.24.0`.
- **Fora de escopo / pendências preservadas**: código Rust, manifests, lockfiles, SDKs, workflows, `docs/harness/bin/*`, merge em `main`, assinatura/push da tag `v0.24.1`, criação de GitHub Release, publicação externa em `crates.io`/PyPI/npm/Homebrew e receipts humanos `H1` permanecem **excluídos/pendentes** (nunca fabricados).

## Busca e SDKs (2026-12-21)

O owner solicitou correções no ranking, paginação, cache, seleção vetorial e contratos MCP e SDK, incluindo a simulação de manutenção. O [canvas de busca](./canvas/2026-12-21-search-sdk-fixes.md) registra os limites de paginação e o custo da busca filtrada. Commit, push da branch e abertura de PR dependem de revisão independente Sonnet 5.6 medium e CI verde. Merge, tag e release ficam fora do escopo.

A paginação até 200 resultados deve manter a ordem para a mesma consulta, filtros e limite enquanto a listagem estiver no cache. Somente a primeira página pode adotar a ordem de uma consulta semelhante. Validar também deslocamentos que não sejam múltiplos do limite.

Na revisão de b87f0ffe, limitar o volume de resultados em cache e preservar a validade original de listagens adotadas. Um feedback negativo deve descartar a adoção. Considerar a seletividade na escolha de HNSW, reconhecer nomes após ponto inicial e preservar a proximidade entre dois scores positivos. Registrar e testar a correção de travessia no DuckDB.

Após feedback negativo, uma listagem rejeitada não deve voltar por similaridade alta durante sua validade. O ranking deve distinguir .NET de net nas duas direções e reconhecer nomes em .github/workflows e .env. Comparar a normalização atual com min-max nos dois conjuntos rotulados de recuperação, mantendo as demais condições fixas.

Uma escrita entre a adoção e o feedback negativo deve preservar a associação com a consulta. A limpeza automática de memórias deve invalidar resultados e preservar rejeições até a expiração original, dentro dos limites do histórico. Testar nomes e aliases compostos com .NET e manter a normalização de scores.

Ao atingir a capacidade do histórico de adoções ou rejeições, incluir o registro recebido na escolha do primeiro a expirar. Testar a preservação do feedback no ciclo periódico do servidor e forçar a invalidação entre adoção e feedback no teste concorrente.

Em cada histórico cheio, descartar primeiro o registro mais antigo entre os que expiram juntos, sem renovar a validade original. Verificar o agendamento da limpeza, o caminho sem HNSW e a preservação do cache em caso de erro. Testar a disputa pela mesma consulta após invalidação e limitar as tentativas nos testes concorrentes.

Exigir participação de cada thread na fase posterior à invalidação e confirmar que a espera da limpeza termina normalmente no encerramento. Vincular o ID da memória como parâmetro nas duas preparações de expiração.

## Varredura vetorial (2026-12-25)

Reduzir o custo do cenário híbrido com 10 mil memórias preservando a consulta de ranking de `6ec3d717`, os filtros, as pontuações e a ordem de desempate sob as mesmas estatísticas do SQLite. Verificar a ordem e a pontuação final de cada página antes e depois de `ANALYZE`. Limitar o trabalho da varredura e das duas consultas de elegibilidade do HNSW quando as estatísticas estiverem defasadas, inclusive na amostragem com o filtro `tags.exists`. Medir o efeito da reutilização do buffer mantendo a consulta e a leitura dos bytes constantes. O [plano de verificação](./canvas/2026-12-21-search-sdk-fixes.md#vector-scan-equivalence) distingue a meta de 10 ms das medições de cada máquina.

## Busca híbrida com 10 mil memórias (2026-12-26)

Comparar com `a0213dac` em pares no mesmo host, controlar a variação com o mesmo binário e distinguir a mudança relativa da meta de mediana inferior a 10 ms. Manter a ordem e as pontuações de cada página ao calcular a norma uma vez por varredura e carregar o conteúdo dos finalistas BM25 no mesmo snapshot. Uma consulta pode exigir mais de uma varredura se o HNSW ampliar o conjunto de candidatos ou recorrer à busca exata. A hidratação após a fusão fica restrita ao experimento externo.

O [Review Canvas](canvas/2026-12-26-hybrid-search-10k.md) cobre os riscos e a reversão do PR #297. Medir diferenças relativas em blocos intercalados com controle A/A de no máximo 10% por par e estratégia. Distinguir um A/B sem controle de um A/A aprovado. Exercitar o corte entre candidatos empatados antes da fusão e repetir após `ANALYZE`.
