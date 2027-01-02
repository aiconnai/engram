import { EngramError } from "./errors.js";
import {
  AdminResource,
  AuthResource,
  ContextResource,
  DreamResource,
  EventsResource,
  GraphResource,
  McpResourcesResource,
  MemoriesResource,
  MultimodalResource,
  SearchResource,
  SpatialResource,
  VaultResource,
  ModelRoutingResource,
  createDreamCallable,
  createSearchCallable,
  type DreamCallableResource,
  type McpCaller,
  type SearchCallableResource,
} from "./resources/index.js";
import type {
  AddKnowledgeOptions,
  AgentStartOptions,
  AutoLinkOptions,
  BlockCreateOptions,
  BlockEditOptions,
  BlockGetOptions,
  BlockListOptions,
  BuildContextOptions,
  CacheClearOptions,
  CaptureScreenshotOptions,
  CheckAccessOptions,
  ClusterConceptsOptions,
  ClusterOptions,
  CoactivationReportOptions,
  ConceptCluster,
  CompressForContextOptions,
  ConsolidateOptions,
  CouncilSkillAskOptions,
  DescribeImageOptions,
  IngestMediaOptions,
  ListMediaOptions,
  ProcessVideoOptions,
  SearchByImageOptions,
  SyncMediaOptions,
  CouncilSkillOptions,
  CreateDailyOptions,
  CreateIdentityOptions,
  CreateOptions,
  DreamApplyOptions,
  DreamCandidatesListOptions,
  DreamCreateOptions,
  DreamEvalOptions,
  DreamListOptions,
  DreamReviewOptions,
  DreamRunNowOptions,
  EmbeddingMigrateOptions,
  EngramConfig,
  FactGraphOptions,
  FeedbackStatsOptions,
  FederationAddPeerOptions,
  FederationSearchOptions,
  GardenOptions,
  GardenPreviewOptions,
  GrantAccessOptions,
  GraphMutateOptions,
  GraphQueryOptions,
  LifecycleUpdateOptions,
  ListFactsOptions,
  ListOptions,
  MemoryCouncilOptions,
  MemoryDigestOptions,
  MemoryReplayAtTimeOptions,
  ProgressEvent,
  PromptTemplateOptions,
  ProactiveScanOptions,
  PredictLinksOptions,
  PredictLinksResult,
  QueryTripletsOptions,
  RealtimeEvent,
  ScopeListOptions,
  SearchOptions,
  SentimentTimelineOptions,
  StreamEventsOptions,
  SuggestAcquisitionOptions,
  TemporalContradictionsOptions,
  TemporalCreateOptions,
  TemporalInvalidateOptions,
  TemporalSnapshotOptions,
  UpdateOptions,
  UtilityScoreOptions,
  VaultExportOptions,
  VaultExportReport,
  VaultImportOptions,
  VaultImportReport,
  PermissionModeStatusResult,
} from "./types.js";

export class EngramClient implements McpCaller {
  private readonly baseUrl: string;
  private readonly headers: Record<string, string>;
  private readonly timeout: number;
  private requestId: number;

  public readonly memories: MemoriesResource;
  public readonly search: SearchCallableResource;
  public readonly graph: GraphResource;
  public readonly context: ContextResource;
  public readonly dream: DreamCallableResource;
  public readonly auth: AuthResource;
  public readonly admin: AdminResource;
  public readonly events: EventsResource;
  public readonly resources: McpResourcesResource;
  public readonly multimodal: MultimodalResource;
  public readonly spatial: SpatialResource;
  public readonly vault: VaultResource;
  public readonly modelRouting: ModelRoutingResource;

  constructor(config: EngramConfig) {
    this.baseUrl = config.baseUrl.replace(/\/$/, "");
    this.timeout = config.timeout ?? 30000;
    this.headers = {
      Authorization: `Bearer ${config.apiKey}`,
      "X-Tenant-Slug": config.tenant,
      "Content-Type": "application/json",
    };
    this.requestId = 1;

    this.memories = new MemoriesResource(this);
    this.search = createSearchCallable(new SearchResource(this));
    this.graph = new GraphResource(this);
    this.context = new ContextResource(this);
    this.dream = createDreamCallable(new DreamResource(this));
    this.auth = new AuthResource(this);
    this.admin = new AdminResource(this);
    this.events = new EventsResource(this);
    this.resources = new McpResourcesResource(this);
    this.multimodal = new MultimodalResource(this);
    this.spatial = new SpatialResource(this);
    this.vault = new VaultResource(this);
    this.modelRouting = new ModelRoutingResource(this);
  }

  async rpcCall(
    method: string,
    params: Record<string, unknown> = {}
  ): Promise<unknown> {
    const id = this.requestId;
    this.requestId += 1;
    const payload = {
      jsonrpc: "2.0",
      id,
      method,
      params,
    };

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeout);

    try {
      let resp: Response;
      try {
        resp = await fetch(`${this.baseUrl}/v1/mcp`, {
          method: "POST",
          headers: this.headers,
          body: JSON.stringify(payload),
          signal: controller.signal,
        });
      } catch (err: unknown) {
        if (err instanceof EngramError) {
          throw err;
        }
        if (err instanceof Error) {
          throw new EngramError(
            `Engram request failed: ${err.message}`,
            err.name === "AbortError" ? "timeout" : "connection_error"
          );
        }
        throw new EngramError(
          `Engram request failed: ${String(err)}`,
          "connection_error"
        );
      }

      if (!resp.ok) {
        const rawText = await resp.text().catch(() => "");
        let parsedBody: unknown = null;
        if (rawText) {
          try {
            parsedBody = JSON.parse(rawText);
          } catch {
            parsedBody = null;
          }
        }

        if (parsedBody !== null && typeof parsedBody === "object") {
          const bodyObj = parsedBody as Record<string, unknown>;
          const errField = bodyObj.error;
          if (errField !== null && typeof errField === "object") {
            const errObj = errField as Record<string, unknown>;
            // Check for JSON-RPC error carrying a JSON-encoded #33 payload in `message`.
            if (typeof errObj.message === "string") {
              try {
                const nested = JSON.parse(errObj.message) as unknown;
                if (
                  nested !== null &&
                  typeof nested === "object" &&
                  (nested as Record<string, unknown>).error !== null &&
                  typeof (nested as Record<string, unknown>).error === "object"
                ) {
                  const inner = (nested as { error: Record<string, unknown> })
                    .error;
                  const innerMsg =
                    typeof inner.message === "string"
                      ? inner.message
                      : resp.statusText;
                  const innerCode =
                    typeof inner.code === "string" ? inner.code : undefined;
                  throw new EngramError(
                    `HTTP ${resp.status}: ${innerMsg}`,
                    innerCode,
                    inner.details ?? inner
                  );
                }
              } catch (nestedErr: unknown) {
                if (nestedErr instanceof EngramError) {
                  throw nestedErr;
                }
              }
            }

            const msg =
              typeof errObj.message === "string"
                ? errObj.message
                : resp.statusText;
            const code =
              errObj.code !== undefined ? String(errObj.code) : undefined;
            const details =
              errObj.data ??
              errObj.details ??
              (typeof errObj.code === "string" ? errObj : undefined);
            throw new EngramError(`HTTP ${resp.status}: ${msg}`, code, details);
          }
        }

        throw new EngramError(`HTTP ${resp.status}: ${resp.statusText}`);
      }

      let rawResult: unknown;
      try {
        rawResult = await resp.json();
      } catch {
        throw new EngramError("Engram returned invalid JSON", "invalid_json");
      }

      if (
        rawResult === null ||
        typeof rawResult !== "object" ||
        Array.isArray(rawResult)
      ) {
        throw new EngramError(
          "Engram returned an invalid JSON-RPC response",
          "invalid_response"
        );
      }

      const result = rawResult as Record<string, unknown>;
      if (result.jsonrpc !== "2.0") {
        throw new EngramError(
          "Engram returned an invalid JSON-RPC response: invalid jsonrpc version",
          "invalid_response"
        );
      }
      if (!Object.prototype.hasOwnProperty.call(result, "id")) {
        throw new EngramError(
          "Engram returned an invalid JSON-RPC response: missing id",
          "invalid_response"
        );
      }
      if (result.id !== id) {
        throw new EngramError(
          `Engram returned an invalid JSON-RPC response: mismatched id ${String(result.id)}`,
          "invalid_response"
        );
      }

      const hasResult = Object.prototype.hasOwnProperty.call(result, "result");
      const hasError = Object.prototype.hasOwnProperty.call(result, "error");
      if (hasResult && hasError) {
        throw new EngramError(
          "Engram returned an invalid JSON-RPC response: contains both result and error",
          "invalid_response"
        );
      }
      if (hasError) {
        const errValue = result.error;
        if (errValue !== null && typeof errValue === "object") {
          const errObj = errValue as {
            message?: unknown;
            code?: string | number;
            data?: unknown;
          };
          throw new EngramError(
            typeof errObj.message === "string"
              ? errObj.message
              : "Unknown error",
            errObj.code !== undefined ? String(errObj.code) : undefined,
            errObj.data
          );
        }
        throw new EngramError(String(errValue));
      }
      if (!hasResult) {
        throw new EngramError(
          "Engram returned an invalid JSON-RPC response: missing result",
          "invalid_response"
        );
      }

      const res = result.result;
      if (
        res !== null &&
        typeof res === "object" &&
        (res as { isError?: boolean }).isError === true &&
        Array.isArray((res as { content?: unknown[] }).content)
      ) {
        const blocks = (res as { content: unknown[] }).content;
        const textBlock = blocks.find(
          (b): b is { type: string; text: string } =>
            b !== null &&
            typeof b === "object" &&
            (b as { type?: unknown }).type === "text" &&
            typeof (b as { text?: unknown }).text === "string"
        );
        const rawText = textBlock?.text ?? "";
        let parsed: unknown = null;
        try {
          parsed = JSON.parse(rawText);
        } catch {
          parsed = null;
        }

        let message = rawText || "Tool execution failed";
        let code: string | undefined;
        let details: unknown;

        if (parsed !== null && typeof parsed === "object") {
          const p = parsed as Record<string, unknown>;
          if (p.error !== null && typeof p.error === "object") {
            const errObj = p.error as Record<string, unknown>;
            message =
              typeof errObj.message === "string" ? errObj.message : message;
            code = typeof errObj.code === "string" ? errObj.code : undefined;
            details = errObj.details ?? errObj;
          } else if (typeof p.error === "string") {
            message = p.error;
            code = typeof p.code === "string" ? p.code : undefined;
            details = p.details;
          } else if (typeof p.message === "string") {
            message = p.message;
            code = typeof p.code === "string" ? p.code : undefined;
            details = p.details;
          }
        }

        throw new EngramError(message, code, details);
      }

      return result.result;
    } finally {
      clearTimeout(timer);
    }
  }

  async mcpCall(
    method: string,
    params: Record<string, unknown> = {}
  ): Promise<unknown> {
    return this.rpcCall("tools/call", { name: method, arguments: params });
  }

  // ==========================================
  // Direct & Backward-Compatible Memory Methods
  // ==========================================

  create(content: string, options?: CreateOptions): Promise<unknown> {
    return this.memories.create(content, options);
  }

  memoryCreate(content: string, options?: CreateOptions): Promise<unknown> {
    return this.memories.create(content, options);
  }

  get(memoryId: number): Promise<unknown> {
    return this.memories.get(memoryId);
  }

  memoryGet(memoryId: number): Promise<unknown> {
    return this.memories.get(memoryId);
  }

  update(memoryId: number, options: UpdateOptions): Promise<unknown> {
    return this.memories.update(memoryId, options);
  }

  memoryUpdate(memoryId: number, options: UpdateOptions): Promise<unknown> {
    return this.memories.update(memoryId, options);
  }

  delete(memoryId: number): Promise<unknown> {
    return this.memories.delete(memoryId);
  }

  memoryDelete(memoryId: number): Promise<unknown> {
    return this.memories.delete(memoryId);
  }

  list(options?: ListOptions): Promise<unknown> {
    return this.memories.list(options);
  }

  memoryList(options?: ListOptions): Promise<unknown> {
    return this.memories.list(options);
  }

  createDaily(content: string, options?: CreateDailyOptions): Promise<unknown> {
    return this.memories.createDaily(content, options);
  }

  memoryCreateDaily(
    content: string,
    options?: CreateDailyOptions
  ): Promise<unknown> {
    return this.memories.createDaily(content, options);
  }

  compress(memoryId: number): Promise<unknown> {
    return this.memories.compress(memoryId);
  }

  memoryCompress(memoryId: number): Promise<unknown> {
    return this.memories.compress(memoryId);
  }

  decompress(memoryId: number): Promise<unknown> {
    return this.memories.decompress(memoryId);
  }

  memoryDecompress(memoryId: number): Promise<unknown> {
    return this.memories.decompress(memoryId);
  }

  compressForContext(
    memoryIds: number[],
    tokenBudget: number
  ): Promise<unknown> {
    return this.memories.compressForContext(memoryIds, tokenBudget);
  }

  memoryCompressForContext(
    memoryIds: number[],
    tokenBudget: number
  ): Promise<unknown> {
    return this.memories.compressForContext(memoryIds, tokenBudget);
  }

  consolidate(workspace: string, options?: ConsolidateOptions): Promise<unknown> {
    return this.memories.consolidate(workspace, options);
  }

  memoryConsolidate(
    workspace: string,
    options?: ConsolidateOptions
  ): Promise<unknown> {
    return this.memories.consolidate(workspace, options);
  }

  synthesis(memoryIds: number[]): Promise<unknown> {
    return this.memories.synthesis(memoryIds);
  }

  memorySynthesis(memoryIds: number[]): Promise<unknown> {
    return this.memories.synthesis(memoryIds);
  }

  detectUpdates(memoryId: number): Promise<unknown> {
    return this.memories.detectUpdates(memoryId);
  }

  memoryDetectUpdates(memoryId: number): Promise<unknown> {
    return this.memories.detectUpdates(memoryId);
  }

  utilityScore(
    memoryId: number,
    options?: UtilityScoreOptions
  ): Promise<unknown> {
    return this.memories.utilityScore(memoryId, options);
  }

  memoryUtilityScore(
    memoryId: number,
    options?: UtilityScoreOptions
  ): Promise<unknown> {
    return this.memories.utilityScore(memoryId, options);
  }

  sentimentAnalyze(memoryId: number): Promise<unknown> {
    return this.memories.sentimentAnalyze(memoryId);
  }

  memorySentimentAnalyze(memoryId: number): Promise<unknown> {
    return this.memories.sentimentAnalyze(memoryId);
  }

  sentimentTimeline(options?: SentimentTimelineOptions): Promise<unknown> {
    return this.memories.sentimentTimeline(options);
  }

  memorySentimentTimeline(
    options?: SentimentTimelineOptions
  ): Promise<unknown> {
    return this.memories.sentimentTimeline(options);
  }

  reflect(memoryId: number): Promise<unknown> {
    return this.memories.reflect(memoryId);
  }

  memoryReflect(memoryId: number): Promise<unknown> {
    return this.memories.reflect(memoryId);
  }

  memoryReplayAtTime(
    memoryId: number,
    timestamp: string,
    options?: MemoryReplayAtTimeOptions
  ): Promise<unknown> {
    return this.memories.replayAtTime(memoryId, timestamp, options);
  }

  replayAtTime(
    memoryId: number,
    timestamp: string,
    options?: MemoryReplayAtTimeOptions
  ): Promise<unknown> {
    return this.memories.replayAtTime(memoryId, timestamp, options);
  }

  // ==========================================
  // Direct & Backward-Compatible Search Methods
  // ==========================================

  memorySearch(query: string, options?: SearchOptions): Promise<unknown> {
    return this.search(query, options);
  }

  memoryCouncil(
    prompt: string,
    options?: MemoryCouncilOptions
  ): Promise<unknown> {
    return this.search.council(prompt, options);
  }

  council(
    prompt: string,
    options?: MemoryCouncilOptions
  ): Promise<unknown> {
    return this.search.council(prompt, options);
  }

  explainSearch(results: unknown[]): Promise<unknown> {
    return this.search.explain(results);
  }

  feedback(
    query: string,
    memoryId: number,
    signal: string
  ): Promise<unknown> {
    return this.search.feedback(query, memoryId, signal);
  }

  feedbackStats(options?: FeedbackStatsOptions): Promise<unknown> {
    return this.search.feedbackStats(options);
  }

  // ==========================================
  // Direct & Backward-Compatible Graph Methods
  // ==========================================

  related(memoryId: number): Promise<unknown> {
    return this.graph.related(memoryId);
  }

  memoryRelated(memoryId: number): Promise<unknown> {
    return this.graph.related(memoryId);
  }

  link(
    fromId: number,
    toId: number,
    edgeType: string = "related_to"
  ): Promise<unknown> {
    return this.graph.link(fromId, toId, edgeType);
  }

  memoryLink(
    fromId: number,
    toId: number,
    edgeType: string = "related_to"
  ): Promise<unknown> {
    return this.graph.link(fromId, toId, edgeType);
  }

  detectConflicts(workspace?: string): Promise<unknown> {
    return this.graph.detectConflicts(workspace);
  }

  resolveConflict(conflictId: string, resolution: string): Promise<unknown> {
    return this.graph.resolveConflict(conflictId, resolution);
  }

  coactivationReport(options?: CoactivationReportOptions): Promise<unknown> {
    return this.graph.coactivationReport(options);
  }

  queryTriplets(options?: QueryTripletsOptions): Promise<unknown> {
    return this.graph.queryTriplets(options);
  }

  addKnowledge(
    subject: string,
    predicate: string,
    object: string,
    options?: AddKnowledgeOptions
  ): Promise<unknown> {
    return this.graph.addKnowledge(subject, predicate, object, options);
  }

  temporalCreate(
    fromEntity: string,
    toEntity: string,
    relation: string,
    options?: TemporalCreateOptions
  ): Promise<unknown> {
    return this.graph.temporalCreate(fromEntity, toEntity, relation, options);
  }

  temporalInvalidate(
    edgeId: string,
    options?: TemporalInvalidateOptions
  ): Promise<unknown> {
    return this.graph.temporalInvalidate(edgeId, options);
  }

  temporalSnapshot(options?: TemporalSnapshotOptions): Promise<unknown> {
    return this.graph.temporalSnapshot(options);
  }

  temporalContradictions(
    options?: TemporalContradictionsOptions
  ): Promise<{ contradictions: Array<{ memoryId: number; conflictingId: number; reason: string }> }> {
    return this.graph.temporalContradictions(options);
  }

  temporalEvolve(entity: string): Promise<void> {
    return this.graph.temporalEvolve(entity);
  }

  graphQuery(options?: GraphQueryOptions): Promise<unknown> {
    return this.graph.query(options);
  }

  graphMutate(options?: GraphMutateOptions): Promise<unknown> {
    return this.graph.mutate(options);
  }

  predictLinks(options?: PredictLinksOptions): Promise<PredictLinksResult> {
    return this.graph.predictLinks(options);
  }

  clusterConcepts(
    options?: ClusterConceptsOptions
  ): Promise<{ count: number; concepts: ConceptCluster[] }> {
    return this.graph.clusterConcepts(options);
  }

  autoLink(options?: AutoLinkOptions): Promise<unknown> {
    return this.graph.autoLink(options);
  }

  cluster(options?: ClusterOptions): Promise<unknown> {
    return this.graph.cluster(options);
  }

  getCluster(memoryId: number): Promise<unknown> {
    return this.graph.getCluster(memoryId);
  }

  listClusters(algorithm?: string): Promise<unknown> {
    return this.graph.listClusters(algorithm);
  }


  // ==========================================
  // Direct & Backward-Compatible Context Methods
  // ==========================================

  extractFacts(memoryId: number): Promise<unknown> {
    return this.context.extractFacts(memoryId);
  }

  listFacts(options?: ListFactsOptions): Promise<unknown> {
    return this.context.listFacts(options);
  }

  factGraph(options?: FactGraphOptions): Promise<unknown> {
    return this.context.factGraph(options);
  }

  buildContext(
    query: string,
    options?: BuildContextOptions
  ): Promise<unknown> {
    return this.context.build(query, options);
  }

  promptTemplate(
    templateName: string,
    options?: PromptTemplateOptions
  ): Promise<unknown> {
    return this.context.promptTemplate(templateName, options);
  }

  tokenEstimate(content: string): Promise<unknown> {
    return this.context.tokenEstimate(content);
  }

  blockGet(
    blockType: string,
    label: string,
    options?: BlockGetOptions
  ): Promise<unknown> {
    return this.context.blockGet(blockType, label, options);
  }

  blockEdit(
    blockType: string,
    label: string,
    content: string,
    options?: BlockEditOptions
  ): Promise<unknown> {
    return this.context.blockEdit(blockType, label, content, options);
  }

  blockList(options?: BlockListOptions): Promise<unknown> {
    return this.context.blockList(options);
  }

  blockCreate(
    blockType: string,
    label: string,
    content: string,
    options?: BlockCreateOptions
  ): Promise<unknown> {
    return this.context.blockCreate(blockType, label, content, options);
  }

  // ==========================================
  // Direct & Backward-Compatible Auth Methods
  // ==========================================

  createIdentity(
    canonicalId: string,
    displayName: string,
    options?: CreateIdentityOptions
  ): Promise<unknown> {
    return this.auth.createIdentity(canonicalId, displayName, options);
  }

  resolveIdentity(alias: string): Promise<unknown> {
    return this.auth.resolveIdentity(alias);
  }

  scopeSet(memoryId: number, scopePath: string): Promise<void> {
    return this.auth.scopeSet(memoryId, scopePath);
  }

  scopeGet(memoryId: number): Promise<unknown> {
    return this.auth.scopeGet(memoryId);
  }

  scopeList(
    scopePath: string,
    options?: ScopeListOptions
  ): Promise<unknown> {
    return this.auth.scopeList(scopePath, options);
  }

  scopeInherit(scopePath: string, parentPath: string): Promise<unknown> {
    return this.auth.scopeInherit(scopePath, parentPath);
  }

  scopeIsolate(scopePath: string): Promise<unknown> {
    return this.auth.scopeIsolate(scopePath);
  }

  grantAccess(
    agentId: string,
    scopePath: string,
    options?: GrantAccessOptions
  ): Promise<unknown> {
    return this.auth.grantAccess(agentId, scopePath, options);
  }

  revokeAccess(agentId: string, scopePath: string): Promise<unknown> {
    return this.auth.revokeAccess(agentId, scopePath);
  }

  listGrants(agentId: string): Promise<unknown> {
    return this.auth.listGrants(agentId);
  }

  checkAccess(
    agentId: string,
    scopePath: string,
    options?: CheckAccessOptions
  ): Promise<unknown> {
    return this.auth.checkAccess(agentId, scopePath, options);
  }

  // ==========================================
  // Direct & Backward-Compatible Admin Methods
  // ==========================================

  stats(): Promise<unknown> {
    return this.admin.stats();
  }

  agentStart(options?: AgentStartOptions): Promise<unknown> {
    return this.admin.agentStart(options);
  }

  agentStop(): Promise<unknown> {
    return this.admin.agentStop();
  }

  agentStatus(): Promise<unknown> {
    return this.admin.agentStatus();
  }

  agentMetrics(): Promise<unknown> {
    return this.admin.agentMetrics();
  }

  agentConfigure(config: Record<string, unknown>): Promise<unknown> {
    return this.admin.agentConfigure(config);
  }

  garden(options?: GardenOptions): Promise<unknown> {
    return this.admin.garden(options);
  }

  gardenPreview(options?: GardenPreviewOptions): Promise<unknown> {
    return this.admin.gardenPreview(options);
  }

  gardenUndo(operationId: string): Promise<unknown> {
    return this.admin.gardenUndo(operationId);
  }

  suggestAcquisition(
    options?: SuggestAcquisitionOptions
  ): Promise<unknown> {
    return this.admin.suggestAcquisition(options);
  }

  proactiveScan(options?: ProactiveScanOptions): Promise<unknown> {
    return this.admin.proactiveScan(options);
  }

  cacheStats(): Promise<unknown> {
    return this.admin.cacheStats();
  }

  cacheClear(options?: CacheClearOptions): Promise<unknown> {
    return this.admin.cacheClear(options);
  }

  embeddingProviders(): Promise<unknown> {
    return this.admin.embeddingProviders();
  }

  embeddingMigrate(options?: EmbeddingMigrateOptions): Promise<unknown> {
    return this.admin.embeddingMigrate(options);
  }

  /** @deprecated Only registers a local agent; the API key is not used. */
  federationAddPeer(
    url: string,
    apiKey: string,
    options?: FederationAddPeerOptions
  ): Promise<unknown> {
    return this.admin.federationAddPeer(url, apiKey, options);
  }

  /** @deprecated Only deregisters a local agent. */
  federationRemovePeer(peerId: string): Promise<unknown> {
    return this.admin.federationRemovePeer(peerId);
  }

  /** @deprecated Only lists local agents. */
  federationListPeers(): Promise<unknown> {
    return this.admin.federationListPeers();
  }

  /** @deprecated Substring search of the local `global` scope, not of peers. */
  federationSearch(
    query: string,
    options?: FederationSearchOptions
  ): Promise<unknown> {
    return this.admin.federationSearch(query, options);
  }

  /** @deprecated Shares between local agents only. */
  federationShare(memoryId: number, peerId: string): Promise<unknown> {
    return this.admin.federationShare(memoryId, peerId);
  }

  /** @deprecated Reports local sync status, not peer status. */
  federationSyncStatus(): Promise<unknown> {
    return this.admin.federationSyncStatus();
  }

  lifecycleUpdate(
    id: number,
    options?: LifecycleUpdateOptions
  ): Promise<unknown> {
    return this.admin.lifecycleUpdate(id, options);
  }

  digest(topic: string, options?: MemoryDigestOptions): Promise<unknown> {
    return this.search.digest(topic, options);
  }

  memoryDigest(topic: string, options?: MemoryDigestOptions): Promise<unknown> {
    return this.search.digest(topic, options);
  }

  dreamRunNow(options?: DreamRunNowOptions): Promise<unknown> {
    return this.dream.runNow(options);
  }

  dreamStatus(options?: { workspace?: string }): Promise<unknown> {
    return this.dream.status(options);
  }

  dreamInsights(options?: { workspace?: string }): Promise<unknown> {
    return this.dream.insights(options);
  }

  /**
   * Stream real-time and SSE progress events.
   */
  async *streamEvents(
    options?: StreamEventsOptions
  ): AsyncIterable<RealtimeEvent> {
    yield* this.events.stream(this.baseUrl, this.headers, options);
  }

  /**
   * Watch progress events for a specific progress token.
   */
  async watchProgress(
    token: string | number,
    onProgress: (event: ProgressEvent) => void,
    signal?: AbortSignal
  ): Promise<() => void> {
    return this.events.watchProgress(
      this.baseUrl,
      this.headers,
      token,
      onProgress,
      signal
    );
  }

  /**
   * List all resource templates exposed by the MCP server.
   */
  resourceList(): Promise<unknown> {
    return this.resources.list();
  }

  /**
   * Read an MCP resource by URI.
   */
  resourceRead(uri: string): Promise<unknown> {
    return this.resources.read(uri);
  }

  /**
   * Subscribe to live updates for an MCP resource URI.
   */
  resourceSubscribe(uri: string): Promise<unknown> {
    return this.resources.subscribe(uri);
  }

  /**
   * Unsubscribe from updates for an MCP resource URI.
   */
  resourceUnsubscribe(uri: string): Promise<unknown> {
    return this.resources.unsubscribe(uri);
  }

  /**
   * Describe an image using the vision model.
   */
  describeImage(
    imagePath: string,
    options?: DescribeImageOptions
  ): Promise<unknown> {
    return this.multimodal.describeImage(imagePath, options);
  }

  /**
   * Transcribe an audio file.
   */
  transcribeAudio(audioPath: string): Promise<unknown> {
    return this.multimodal.transcribeAudio(audioPath);
  }

  /**
   * Capture a desktop screenshot.
   */
  captureScreenshot(options?: CaptureScreenshotOptions): Promise<unknown> {
    return this.multimodal.captureScreenshot(options);
  }

  /**
   * Process a video file and extract key frames.
   */
  processVideo(
    videoPath: string,
    options?: ProcessVideoOptions
  ): Promise<unknown> {
    return this.multimodal.processVideo(videoPath, options);
  }

  /**
   * List indexed media assets.
   */
  listMedia(options?: ListMediaOptions): Promise<unknown> {
    return this.multimodal.listMedia(options);
  }

  /**
   * Search memories by image semantic similarity.
   */
  searchByImage(
    imagePath: string,
    options?: SearchByImageOptions
  ): Promise<unknown> {
    return this.multimodal.searchByImage(imagePath, options);
  }

  /**
   * Ingest and index a media asset into a durable memory.
   */
  ingestMedia(options: IngestMediaOptions): Promise<unknown> {
    return this.multimodal.ingestMedia(options);
  }

  /**
   * Sync local media assets to cloud storage.
   */
  syncMedia(options?: SyncMediaOptions): Promise<unknown> {
    return this.multimodal.syncMedia(options);
  }

  /**
   * Export memories to Markdown files (Obsidian vault compatible).
   */
  vaultExport(options?: VaultExportOptions): Promise<VaultExportReport> {
    return this.vault.export(options);
  }

  /**
   * Import memories from Markdown files into Engram with drift detection.
   */
  vaultImport(options: VaultImportOptions): Promise<VaultImportReport> {
    return this.vault.import(options);
  }

  /**
   * Preview Markdown import without mutating the database (dry-run review mode).
   */
  vaultPreview(
    options: Omit<VaultImportOptions, "confirm" | "dryRun">
  ): Promise<VaultImportReport> {
    return this.vault.preview(options);
  }

  /**
   * Inspect the active MCP permission mode (RFC 0010) and required modes for tools.
   */
  permissionModeStatus(tool?: string): Promise<PermissionModeStatusResult> {
    return this.mcpCall(
      "permission_mode_status",
      tool ? { tool } : {}
    ) as Promise<PermissionModeStatusResult>;
  }
}


