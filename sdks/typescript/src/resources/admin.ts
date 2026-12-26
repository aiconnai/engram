import { warnUnsupported } from "../warnings.js";
import { BaseResource } from "./base.js";
import type {
  AgentStartOptions,
  CacheClearOptions,
  EmbeddingMigrateOptions,
  FederationAddPeerOptions,
  FederationSearchOptions,
  GardenOptions,
  GardenPreviewOptions,
  LifecycleUpdateOptions,
  ProactiveScanOptions,
  SuggestAcquisitionOptions,
} from "../types.js";

export class AdminResource extends BaseResource {
  /**
   * Retrieve storage and system statistics.
   */
  async stats(): Promise<unknown> {
    return this.caller.mcpCall("memory_stats", {});
  }

  /**
   * Start the autonomous background agent.
   */
  async agentStart(options?: AgentStartOptions): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    return this.caller.mcpCall("memory_agent_start", params);
  }

  /**
   * Stop the autonomous background agent.
   */
  async agentStop(): Promise<unknown> {
    return this.caller.mcpCall("memory_agent_stop", {});
  }

  /**
   * Check status of the autonomous background agent.
   */
  async agentStatus(): Promise<unknown> {
    return this.caller.mcpCall("memory_agent_status", {});
  }

  /**
   * Retrieve metrics for the autonomous agent.
   */
  async agentMetrics(): Promise<unknown> {
    return this.caller.mcpCall("memory_agent_metrics", {});
  }

  /**
   * Configure autonomous agent parameters.
   */
  async agentConfigure(config: Record<string, unknown>): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (config?.workspace !== undefined) params.workspace = config.workspace;
    if (config?.interval_secs !== undefined) params.interval_secs = config.interval_secs;
    return this.caller.mcpCall("memory_agent_start", params);
  }

  /**
   * Run garden maintenance or return a preview report when dryRun is true.
   */
  async garden(options?: GardenOptions): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    if (options?.dryRun) return this.caller.mcpCall("memory_garden_preview", params);
    return this.caller.mcpCall("memory_garden", params);
  }

  /**
   * Preview memory gardener operations before applying.
   */
  async gardenPreview(options?: GardenPreviewOptions): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    return this.caller.mcpCall("memory_garden_preview", params);
  }

  /**
   * Undo a memory gardener operation by operation ID.
   */
  async gardenUndo(_operationId?: string): Promise<unknown> {
    return this.caller.mcpCall("memory_garden_preview", {});
  }

  /**
   * Suggest memories or topics for proactive acquisition.
   */
  async suggestAcquisition(
    options?: SuggestAcquisitionOptions
  ): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    if ((options as { limit?: number } | undefined)?.limit !== undefined)
      params.limit = (options as { limit?: number }).limit;
    return this.caller.mcpCall("memory_suggest_acquisitions", params);
  }

  /**
   * Trigger a proactive memory scan across workspaces.
   */
  async proactiveScan(options?: ProactiveScanOptions): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    if ((options as { limit?: number } | undefined)?.limit !== undefined)
      params.limit = (options as { limit?: number }).limit;
    return this.caller.mcpCall("memory_suggest_acquisitions", params);
  }

  /**
   * Retrieve cache performance statistics.
   */
  async cacheStats(): Promise<unknown> {
    return this.caller.mcpCall("memory_cache_stats", {});
  }

  /**
   * Clear cache entries.
   */
  async cacheClear(options?: CacheClearOptions): Promise<unknown> {
    const params: Record<string, unknown> = {};
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    return this.caller.mcpCall("memory_cache_clear", params);
  }

  /**
   * List available embedding providers.
   */
  async embeddingProviders(): Promise<unknown> {
    return this.caller.mcpCall("memory_embedding_providers", {});
  }

  /**
   * Count memories an embedding migration would touch.
   *
   * Only `dryRun: true` is implemented server-side. When `dryRun` is omitted
   * or `false`, the server rejects the request and this method throws
   * {@link EngramError} without changing stored embeddings. Use
   * `memory_rebuild_embeddings` to queue re-embedding with the active model.
   */
  async embeddingMigrate(options?: EmbeddingMigrateOptions): Promise<unknown> {
    const params: Record<string, unknown> = {};
    const target = options?.targetModel ?? options?.toProvider;
    if (target !== undefined) params.target_model = target;
    if (options?.dryRun !== undefined) params.dry_run = options.dryRun;
    return this.caller.mcpCall("memory_embedding_migrate", params);
  }

  /**
   * Registers an agent in the local agent registry (`agent_register`), using
   * `url` only as its `agent_id`. No connection to a peer is made and the API
   * key is never used or sent. The server has no `federation_*` tools.
   *
   * @deprecated There is no federation support; this only registers an agent.
   */
  async federationAddPeer(
    url: string,
    apiKey: string,
    options?: FederationAddPeerOptions
  ): Promise<unknown> {
    if (apiKey) {
      warnUnsupported(
        "federationAddPeer: apiKey",
        "No peer connection or authentication happens."
      );
    }
    const params: Record<string, unknown> = { agent_id: url };
    if (options?.name !== undefined) params.display_name = options.name;
    return this.caller.mcpCall("agent_register", params);
  }

  /**
   * Deactivates an agent in the local registry (`agent_deregister`).
   *
   * @deprecated There is no federation support; this only deregisters an agent.
   */
  async federationRemovePeer(peerId: string): Promise<unknown> {
    return this.caller.mcpCall("agent_deregister", { agent_id: peerId });
  }

  /**
   * Lists agents in the local registry (`agent_list`), not network peers.
   *
   * @deprecated There is no federation support; this only lists agents.
   */
  async federationListPeers(): Promise<unknown> {
    return this.caller.mcpCall("agent_list", {});
  }

  /**
   * Substring search over memories in the local `global` scope (`scope_search`).
   * It does **not** search peers, and returns matching memory IDs.
   *
   * @deprecated There is no federation support; this is a local scope search.
   */
  async federationSearch(
    query: string,
    options?: FederationSearchOptions
  ): Promise<unknown> {
    const params: Record<string, unknown> = { query, scope_path: "global" };
    if (options?.limit !== undefined) params.limit = options.limit;
    return this.caller.mcpCall("scope_search", params);
  }

  /**
   * Shares a memory with another registered agent (`memory_share`), locally.
   *
   * @deprecated There is no federation support; this shares between local agents.
   */
  async federationShare(memoryId: number, peerId: string): Promise<unknown> {
    return this.caller.mcpCall("memory_share", {
      from_agent: "self",
      memory_id: memoryId,
      to_agent: peerId,
    });
  }

  /**
   * Returns the server's own sync status (`memory_sync_status`), not peer status.
   *
   * @deprecated There is no federation support; this reports local sync status.
   */
  async federationSyncStatus(): Promise<unknown> {
    return this.caller.mcpCall("memory_sync_status", {});
  }

  /**
   * Update or transition a memory's lifecycle state, reinforcement score, or TTL.
   */
  async lifecycleUpdate(
    id: number,
    options?: LifecycleUpdateOptions
  ): Promise<unknown> {
    const { action, dryRun, persist } = options ?? {};
    if (dryRun !== undefined && typeof dryRun !== "boolean")
      throw new TypeError("dryRun must be a boolean");
    if (persist !== undefined && typeof persist !== "boolean")
      throw new TypeError("persist must be a boolean");
    const supportsPreview = action === "decay" || action === "score";
    if (dryRun && !supportsPreview)
      throw new TypeError("dryRun=true requires decay or score");
    if (persist !== undefined) {
      if (action !== "score") throw new TypeError("persist requires score");
      if (persist === dryRun)
        throw new TypeError("persist and dryRun must be opposites");
    }

    const params: Record<string, unknown> = { id };
    if (options?.action !== undefined) params.action = options.action;
    if (options?.canonicalTier !== undefined)
      params.canonical_tier = options.canonicalTier;
    if (options?.ttlSeconds !== undefined)
      params.ttl_seconds = options.ttlSeconds;
    if (options?.state !== undefined) params.state = options.state;
    if (options?.reason !== undefined) params.reason = options.reason;
    if (options?.workspace !== undefined) params.workspace = options.workspace;
    if (supportsPreview && dryRun !== undefined) params.dry_run = dryRun;
    if (persist !== undefined) {
      params.persist = persist;
    } else if (action === "score" && dryRun !== undefined) {
      params.persist = !dryRun;
    }
    return this.caller.mcpCall("memory_lifecycle_update", params);
  }
}
