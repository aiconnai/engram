export interface EngramConfig {
  baseUrl: string;
  apiKey: string;
  tenant: string;
  timeout?: number;
}

export interface CreateOptions {
  memoryType?: string;
  tags?: string[];
  workspace?: string;
  metadata?: Record<string, unknown>;
  importance?: number;
  mediaUrl?: string;
}

export interface CreateDailyOptions {
  tags?: string[];
  workspace?: string;
  ttlSeconds?: number;
  metadata?: Record<string, unknown>;
}

export interface CreateIdentityOptions {
  aliases?: string[];
  metadata?: Record<string, unknown>;
}

export interface ListOptions {
  limit?: number;
  offset?: number;
  workspace?: string;
  workspaces?: string[];
  memoryType?: string;
  tags?: string[];
  tier?: string;
  sortBy?: string;
  sortOrder?: string;
  filter?: Record<string, unknown>;
}

export interface SearchOptions {
  /** Maximum results. Defaults to 20, the `memory_search` catalog default. */
  limit?: number;
  /** Number of results to skip (pagination). */
  offset?: number;
  workspace?: string;
  workspaces?: string[];
  tags?: string[];
  memoryType?: string;
  tier?: string;
  includeArchived?: boolean;
  filter?: Record<string, unknown>;
  global?: boolean;
  /** Minimum relevance score. Server default: 0.1. */
  minScore?: number;
  /** Include transcript chunk memories (excluded by default). */
  includeTranscripts?: boolean;
  /** Force a search strategy. `keyword`/`semantic` alias the `_only` forms. */
  strategy?:
    | "auto"
    | "keyword"
    | "keyword_only"
    | "semantic"
    | "semantic_only"
    | "hybrid";
  /** Changes the decoded result from `SearchResult[]` to {@link SearchResponse}. */
  explain?: boolean;
  /**
   * Bypass search cache reads and writes. Read by the server handler; older
   * servers may not list `skip_cache` in the `memory_search` catalog schema.
   */
  skipCache?: boolean;
  /** Apply reranking. Server default: true. */
  rerank?: boolean;
  rerankStrategy?: "none" | "heuristic" | "multi_signal";
  /** Rerank by memory policy retrieval priority. */
  policyRerank?: boolean;
  /** Include policy score and reason; needs `policyRerank`. */
  policyExplain?: boolean;
}

/** A memory as serialized inside a search hit. */
export interface SearchMemory {
  id: number;
  content: string;
  type: string;
  tags: string[];
  metadata: Record<string, unknown>;
  importance: number;
  workspace: string;
  tier: string;
  created_at: string;
  updated_at: string;
  [field: string]: unknown;
}

export interface SearchMatchInfo {
  strategy: "keyword_only" | "semantic_only" | "hybrid";
  matched_terms: string[];
  highlights: string[];
  semantic_score: number | null;
  keyword_score: number | null;
}

/** One `memory_search` hit (wire field names). */
export interface SearchResult {
  memory: SearchMemory;
  score: number;
  match_info: SearchMatchInfo;
  /** Present for `global` searches. */
  workspace?: string;
  /** Present with `explain` when results were reranked. */
  rerank_info?: Record<string, unknown>;
  /** Present with `policyRerank` and `policyExplain`. */
  policy?: {
    score: number;
    blended_score: number;
    reason: string;
    version: string;
    source: string;
  };
}

/** Decoded `memory_search` result when `explain` is true. */
export interface SearchResponse {
  degraded?: {
    reason: "query_embedding_failed";
    fallback_strategy: "keyword_only";
  };
  results: SearchResult[];
  reranked: boolean;
  strategy: string;
}

/** Decoded `memory_search` result (JSON inside the MCP envelope). */
export type SearchPayload = SearchResult[] | SearchResponse;

export interface PalaceNavigateOptions {
  workspace?: string;
  wing?: string;
}

export type PalaceFormat = "html" | "ascii" | "svg" | "mermaid" | "json";

export interface PalaceVisualizeOptions {
  workspace?: string;
  wing?: string;
  format?: PalaceFormat;
  outputPath?: string;
}

export interface PalaceVisualizeResult {
  workspace: string;
  format: string;
  wings_count: number;
  rooms_count: number;
  total_drawers: number;
  rendered: string;
  output_path?: string;
}

export interface CompressAaakOptions {
  text?: string;
  memoryId?: number;
  mode?: "lossless" | "ultradense" | "transcript";
}

export interface CompressAaakResult {
  compressed: string;
  original_bytes: number;
  compressed_bytes: number;
  original_tokens: number;
  compressed_tokens: number;
  compression_ratio: string;
  token_savings_pct: string;
  mode: string;
}

export interface DecompressAaakResult {
  decompressed: string;
  original_length: number;
  expanded_length: number;
}

export interface RoomSearchOptions {
  wing: string;
  query: string;
  room?: string;
  limit?: number;
  workspace?: string;
}

export interface MemoryCouncilOptions {
  conversationId?: string;
  councilUrl?: string;
  timeoutSeconds?: number;
  includeRawStages?: boolean;
  persist?: boolean;
  workspace?: string;
  memoryTags?: string[];
}

export interface MemoryReplayAtTimeOptions {
  eventType?: string;
  includeEvents?: boolean;
  includeFailed?: boolean;
  includeDryRuns?: boolean;
  eventLimit?: number;
}

export interface CouncilSkillOptions {
  defaultWorkspace?: string;
  defaultTimeoutSeconds?: number;
  defaultIncludeRawStages?: boolean;
}

export interface CouncilSkillAskOptions {
  persist?: boolean;
  workspace?: string;
  timeoutSeconds?: number;
  includeRawStages?: boolean;
  conversationId?: string;
  councilUrl?: string;
  memoryTags?: string[];
}

export interface UpdateOptions {
  content?: string;
  tags?: string[];
  metadata?: Record<string, unknown>;
  importance?: number;
  mediaUrl?: string | null;
}

// -- Compression --

export interface CompressForContextOptions {
  memoryIds: number[];
  tokenBudget: number;
}

export interface ConsolidateOptions {
  threshold?: number;
}

// -- Agentic Evolution --

export interface UtilityScoreOptions {
  signal?: string;
}

export interface SentimentTimelineOptions {
  workspace?: string;
  limit?: number;
}

// -- Advanced Graph --

export interface CoactivationReportOptions {
  workspace?: string;
  limit?: number;
}

export interface QueryTripletsOptions {
  subject?: string;
  predicate?: string;
  object?: string;
}

export interface AddKnowledgeOptions {
  confidence?: number;
}

// -- Autonomous Agent --

export interface AgentStartOptions {
  workspace?: string;
}

export interface GardenOptions {
  workspace?: string;
  dryRun?: boolean;
}

export interface GardenPreviewOptions {
  workspace?: string;
}

export interface SuggestAcquisitionOptions {
  workspace?: string;
}

export interface ProactiveScanOptions {
  workspace?: string;
}

// -- Retrieval Excellence --

export interface CacheClearOptions {
  workspace?: string;
}

export interface EmbeddingMigrateOptions {
  fromProvider?: string;
  toProvider?: string;
  targetModel?: string;
  dryRun?: boolean;
}

export interface FeedbackStatsOptions {
  workspace?: string;
}

// -- Context Engineering --

export interface ListFactsOptions {
  memoryId?: number;
  workspace?: string;
  limit?: number;
}

export interface FactGraphOptions {
  workspace?: string;
}

export interface BuildContextOptions {
  strategy?: string;
  tokenBudget?: number;
  workspace?: string;
}

export interface PromptTemplateOptions {
  memories?: unknown[];
}

export interface BlockGetOptions {
  workspace?: string;
}

export interface BlockEditOptions {
  workspace?: string;
  reason?: string;
}

export interface BlockListOptions {
  blockType?: string;
  workspace?: string;
}

export interface BlockCreateOptions {
  workspace?: string;
  maxTokens?: number;
}

// -- Consolidated Facades (Phase 3c) --

export interface LifecycleUpdateOptions {
  action?:
    | "promote"
    | "promote_permanent"
    | "decay"
    | "expire"
    | "score"
    | "explain"
    | "transition"
    | "restore";
  canonicalTier?: boolean;
  ttlSeconds?: number;
  state?: "active" | "stale" | "archived";
  reason?: string;
  /** Score only. Must be the opposite of dryRun if both are set. */
  persist?: boolean;
  workspace?: string;
  /** Preview decay or score. Other actions omit false and reject true. */
  dryRun?: boolean;
}

export interface GraphQueryOptions {
  action?:
    | "relations"
    | "traverse"
    | "path"
    | "entities"
    | "search_entities"
    | "stats"
    | "export";
  id?: number;
  fromId?: number;
  toId?: number;
  depth?: number;
  maxDepth?: number;
  edgeType?: string;
  edgeTypes?: string[];
  direction?: "both" | "outgoing" | "incoming";
  includeEntities?: boolean;
  query?: string;
  format?: "html" | "json";
}

export interface GraphMutateOptions {
  action?: "link" | "unlink" | "extract_entities";
  fromId?: number;
  toId?: number;
  id?: number;
  edgeType?: string;
  strength?: number;
  sourceContext?: string;
  pinned?: boolean;
}

// -- Temporal Graph --

export interface TemporalCreateOptions {
  validFrom?: string;
  confidence?: number;
}

export interface TemporalInvalidateOptions {
  reason?: string;
}

export interface TemporalSnapshotOptions {
  timestamp?: string;
  workspace?: string;
}

export interface TemporalContradictionsOptions {
  workspace?: string;
}

export interface ScopeListOptions {
  recursive?: boolean;
}

// -- Scope Grants --

export interface GrantAccessOptions {
  permissions?: string;
  grantedBy?: string;
}

export interface CheckAccessOptions {
  permission?: string;
}

// -- Federation --

export interface FederationAddPeerOptions {
  name?: string;
}

export interface FederationSearchOptions {
  limit?: number;
}

// -- Retrieval Digest --

export interface MemoryDigestOptions {
  workspace?: string;
  mode?: "brief" | "standard" | "deep";
  limit?: number;
  relatedDepth?: number;
  totalBudget?: number;
  includeTypes?: string[];
  timeframe?: "1h" | "24h" | "7d" | "30d" | "all";
  includeGraph?: boolean;
  includeOperationalContext?: boolean;
  includeNextActions?: boolean;
  currentGitBranch?: string;
  currentCommitHash?: string;
}

// -- Dream Phase & Candidates --

export interface DreamCreateOptions {
  workspace?: string;
  run?: boolean;
  jobId?: string;
  instructions?: string;
  maxMemories?: number;
  maxCandidates?: number;
  summaryMinMemories?: number;
}

export interface DreamListOptions {
  workspace?: string;
  status?: "pending" | "running" | "completed" | "failed" | "canceled" | "archived";
  limit?: number;
}

export interface DreamCandidatesListOptions {
  workspace?: string;
  jobId?: string;
  reviewState?: "pending" | "accepted" | "edited" | "rejected" | "applied" | "archived";
  kind?: string;
  proposedAction?: string;
  limit?: number;
}

export interface DreamReviewOptions {
  editedContent?: string;
  notes?: string;
}

export interface DreamApplyOptions {
  confirm?: boolean;
  reviewerNotes?: string;
}

export interface DreamEvalOptions {
  workspace?: string;
  lane?: string;
}

export interface DreamRunNowOptions {
  workspace?: string;
  semanticDedupThreshold?: number;
  dryRun?: boolean;
}

export interface DreamConsolidationStatusOptions {
  workspace?: string;
}

export interface DreamInsightsOptions {
  workspace?: string;
}

// -- Realtime & SSE Events --

export type RealtimeEventType =
  | "memory_created"
  | "memory_updated"
  | "memory_deleted"
  | "crossref_created"
  | "crossref_deleted"
  | "sync_started"
  | "sync_completed"
  | "sync_failed"
  | "progress";

export interface RealtimeEvent {
  seqId?: number;
  type: RealtimeEventType;
  timestamp: string;
  memoryId?: number;
  preview?: string;
  changes?: string[];
  data?: Record<string, unknown>;
}

export interface ProgressEventData {
  progressToken: string | number;
  progress: number;
  total?: number;
  message?: string;
  workspace?: string;
}

export interface ProgressEvent {
  seqId?: number;
  type: "progress";
  timestamp: string;
  preview?: string;
  data: ProgressEventData;
}

export interface StreamEventsOptions {
  eventTypes?: RealtimeEventType[] | string;
  workspace?: string;
  lastEventId?: number | string;
  signal?: AbortSignal;
}

// -- Multimodal Interfaces (RFC 0009) --

export interface DescribeImageOptions {
  prompt?: string;
  maxTokens?: number;
}

export interface CaptureScreenshotOptions {
  displayIndex?: number;
  delaySeconds?: number;
}

export interface ProcessVideoOptions {
  extractFrames?: boolean;
  maxFrames?: number;
}

export interface ListMediaOptions {
  mediaType?: "image" | "audio" | "video" | string;
  limit?: number;
}

export interface SearchByImageOptions {
  limit?: number;
  minScore?: number;
  workspace?: string;
  strategy?: "clip" | "description" | "auto" | string;
}

export interface IngestMediaOptions {
  mediaPath: string;
  mediaType?: "image" | "audio" | "video" | string;
  content?: string;
  workspace?: string;
  tags?: string[];
  importance?: number;
}

export interface SyncMediaOptions {
  dryRun?: boolean;
}

export interface MediaAsset {
  id: number;
  memoryId: number;
  mediaType: string;
  fileHash: string;
  perceptualHash?: string;
  filePath?: string;
  fileSize?: number;
  mimeType?: string;
  durationSecs?: number;
  width?: number;
  height?: number;
  transcription?: string;
  description?: string;
  provider?: string;
  model?: string;
  createdAt: string;
}

// -- Graph Intelligence & Link Prediction --

export interface PredictLinksOptions {
  memoryId?: number;
  workspace?: string;
  minConfidence?: number;
  topK?: number;
  algorithm?: "hybrid" | "topological" | "semantic" | "transitive" | string;
  autoApply?: boolean;
}

export interface PredictedLink {
  from_id: number;
  to_id: number;
  from_preview: string;
  to_preview: string;
  predicted_relation: string;
  confidence: number;
  reasons: string[];
}

export interface PredictLinksResult {
  predictions: PredictedLink[];
  count: number;
  applied_count: number;
}

export interface ClusterConceptsOptions {
  workspace?: string;
  minClusterSize?: number;
  maxClusters?: number;
}

export interface ConceptCluster {
  concept_id: number;
  label: string;
  description: string;
  size: number;
  member_ids: number[];
  representative_memory_id: number;
  key_tags: string[];
  cohesion: number;
}

export interface AutoLinkOptions {
  workspace?: string;
  similarityThreshold?: number;
  timeWindowMinutes?: number;
}

export interface ClusterOptions {
  minClusterSize?: number;
  resolution?: number;
  linkTypes?: string[];
}

export type VaultGrouping = 'flat' | 'day' | 'workspace' | 'type' | 'entity';

export interface VaultExportOptions {
  outputDir?: string;
  workspace?: string;
  group?: VaultGrouping;
  includeLinks?: boolean;
}

export interface VaultExportReport {
  files_written: number;
  output_dir: string;
  workspace: string;
  error?: string;
}

export interface VaultImportOptions {
  inputDir: string;
  workspace?: string;
  /** Apply writes to SQLite when true; defaults to false (RFC 0004 review mode). */
  confirm?: boolean;
  /** Explicit dry-run review flag (defaults to true unless `confirm: true` is passed). */
  dryRun?: boolean;
  forceVersion?: boolean;
}

export interface VaultFileDetail {
  file: string;
  engram_id?: number | null;
  status: string;
  applied?: boolean;
  reason?: string;
}

export interface VaultImportReport {
  scanned: number;
  in_sync: number;
  new: number;
  pending: number;
  conflict: number;
  applied: number;
  dry_run: boolean;
  files?: VaultFileDetail[];
  error?: string;
}

export type ModelPurpose =
  | 'embedding_text'
  | 'embedding_image'
  | 'rerank'
  | 'vision_describe_image'
  | 'audio_transcribe'
  | 'llm_council'
  | 'token_count'
  | 'deterministic_eval';

export type RouteStatus =
  | 'ok'
  | 'missing_secret'
  | 'feature_disabled'
  | 'model_missing'
  | 'provider_unavailable'
  | 'fallback_used'
  | 'unavailable';

export interface ModelRouteResolveOptions {
  purpose: ModelPurpose;
  preferredProvider?: string;
}

export interface ModelRouteResolution {
  purpose: ModelPurpose;
  status: RouteStatus;
  provider_id: string;
  model_id: string;
  offline_policy: string;
  fallback_used: boolean;
  fallback_available?: string | null;
  reason?: string | null;
  required_secret?: string | null;
  warnings?: string[];
}

export interface ModelRouteDescriptor {
  purpose: ModelPurpose;
  provider_id: string;
  model_id: string;
  capability: string;
  cost_class: string;
  latency_class: string;
  offline_policy: string;
  fallback_policy: string;
  feature_flag?: string | null;
  requires_secret: boolean;
  required_secret_name?: string | null;
  fallback_route_provider?: string | null;
}

export interface ModelRoutesListOptions {
  purpose?: ModelPurpose;
}

export interface ModelRoutesListResult {
  routes_count: number;
  routes: ModelRouteDescriptor[];
}

export type PermissionMode = 'read_only' | 'scoped_write' | 'maintenance' | 'admin';

export interface PermissionModeStatusResult {
  active_mode: string;
  configured_via: string;
  tool?: string;
  required_mode?: string;
  allowed?: boolean;
  modes_hierarchy?: string[];
  total_tools_count?: number;
  allowed_tools_count?: number;
}

