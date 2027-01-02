import { describe, it, expect, vi, beforeEach } from "vitest";
import {
  CouncilSkill,
  EngramClient,
  EngramError,
  MemoriesResource,
  GraphResource,
  ContextResource,
  AuthResource,
  AdminResource,
  SpatialResource,
  VaultResource,
  ModelRoutingResource,
} from "./index.js";

const mockFetch = vi.fn();
vi.stubGlobal("fetch", mockFetch);

const config = {
  baseUrl: "https://test.engram.dev",
  apiKey: "test-key",
  tenant: "test-tenant",
  timeout: 5000,
};

function okResponse(result: unknown = {}) {
  return {
    ok: true,
    status: 200,
    statusText: "OK",
    json: () => {
      const lastCall = mockFetch.mock.calls[mockFetch.mock.calls.length - 1];
      const parsedId =
        lastCall && typeof lastCall[1]?.body === "string"
          ? JSON.parse(lastCall[1].body).id
          : 1;
      return Promise.resolve({
        jsonrpc: "2.0",
        id: parsedId,
        result,
      });
    },
  };
}

function requestBody(index = 0) {
  return JSON.parse(mockFetch.mock.calls[index][1].body);
}

function requestArguments(index = 0) {
  return requestBody(index).params.arguments;
}

function requestMethod(index = 0) {
  return requestBody(index).params.name;
}

describe("EngramClient", () => {
  let client: EngramClient;

  beforeEach(() => {
    client = new EngramClient(config);
    mockFetch.mockReset();
  });

  describe("constructor & sub-resources", () => {
    it("should instantiate all modular sub-resources", () => {
      expect(client).toBeDefined();
      expect(client.memories).toBeInstanceOf(MemoriesResource);
      expect(typeof client.search).toBe("function");
      expect(typeof client.search.search).toBe("function");
      expect(client.graph).toBeInstanceOf(GraphResource);
      expect(client.context).toBeInstanceOf(ContextResource);
      expect(client.auth).toBeInstanceOf(AuthResource);
      expect(client.admin).toBeInstanceOf(AdminResource);
      expect(client.spatial).toBeInstanceOf(SpatialResource);
      expect(client.vault).toBeInstanceOf(VaultResource);
      expect(client.modelRouting).toBeInstanceOf(ModelRoutingResource);
    });

    it("should strip trailing slash from baseUrl", async () => {
      const slashClient = new EngramClient({
        ...config,
        baseUrl: "https://test.engram.dev/",
      });
      mockFetch.mockResolvedValueOnce(okResponse());

      await slashClient.get(123);

      expect(mockFetch).toHaveBeenCalledWith(
        "https://test.engram.dev/v1/mcp",
        expect.objectContaining({ method: "POST" })
      );
    });
  });

  describe("mcpCall", () => {
    it("should make POST request with correct headers", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({ id: 123, content: "Test" })
      );

      const result = await client.create("test");

      expect(mockFetch).toHaveBeenCalledWith(
        "https://test.engram.dev/v1/mcp",
        expect.objectContaining({
          method: "POST",
          headers: expect.objectContaining({
            Authorization: "Bearer test-key",
            "X-Tenant-Slug": "test-tenant",
            "Content-Type": "application/json",
          }),
        })
      );
      expect(result).toEqual({ id: 123, content: "Test" });
    });

    it("should handle HTTP errors", async () => {
      mockFetch.mockResolvedValueOnce({
        ok: false,
        status: 404,
        statusText: "Not Found",
        text: () => Promise.resolve("Not Found"),
      });

      await expect(client.get(999)).rejects.toThrow("HTTP 404");
    });

    it("should handle JSON-RPC errors", async () => {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: () =>
          Promise.resolve({
            jsonrpc: "2.0",
            id: 1,
            error: { message: "Invalid params", code: -32602 },
          }),
      });

      await expect(client.get(999)).rejects.toThrow("Invalid params");
    });

    it("should handle tool error envelopes with isError (G-4)", async () => {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        status: 200,
        statusText: "OK",
        json: () =>
          Promise.resolve({
            jsonrpc: "2.0",
            id: 1,
            result: {
              isError: true,
              content: [
                {
                  type: "text",
                  text: JSON.stringify({
                    error: {
                      code: "permission_denied",
                      message: "memory_delete requires admin mode",
                    },
                  }),
                },
              ],
            },
          }),
      });

      try {
        await client.delete(42);
        expect.unreachable("should have thrown EngramError");
      } catch (err) {
        expect(err).toBeInstanceOf(EngramError);
        const e = err as EngramError;
        expect(e.message).toBe("memory_delete requires admin mode");
        expect(e.code).toBe("permission_denied");
      }
    });

    it("should handle tool error envelopes with raw text (G-4)", async () => {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        status: 200,
        statusText: "OK",
        json: () =>
          Promise.resolve({
            jsonrpc: "2.0",
            id: 1,
            result: {
              isError: true,
              content: [
                {
                  type: "text",
                  text: "Plain error string",
                },
              ],
            },
          }),
      });

      await expect(client.delete(42)).rejects.toThrow("Plain error string");
    });

    it("should handle network errors and timeouts with EngramError (G-5)", async () => {
      const abortError = new Error("The operation was aborted");
      abortError.name = "AbortError";
      mockFetch.mockRejectedValueOnce(abortError);

      try {
        await client.get(1);
        expect.unreachable("should have thrown timeout EngramError");
      } catch (err) {
        expect(err).toBeInstanceOf(EngramError);
        expect((err as EngramError).code).toBe("timeout");
      }

      mockFetch.mockRejectedValueOnce(new TypeError("fetch failed"));

      try {
        await client.get(1);
        expect.unreachable("should have thrown connection_error EngramError");
      } catch (err) {
        expect(err).toBeInstanceOf(EngramError);
        expect((err as EngramError).code).toBe("connection_error");
      }
    });

    it("should increment request IDs", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.stats();
      await client.stats();
      await client.stats();

      expect([requestBody(0).id, requestBody(1).id, requestBody(2).id]).toEqual([
        1, 2, 3,
      ]);
    });
  });

  describe("memories resource", () => {
    it("should support modular memories.create() and direct create() / memoryCreate()", async () => {
      mockFetch.mockResolvedValue(okResponse({ id: 101 }));

      await client.memories.create("Modular memory", { workspace: "ws1" });
      expect(requestMethod(0)).toBe("memory_create");
      expect(requestArguments(0).content).toBe("Modular memory");
      expect(requestArguments(0).workspace).toBe("ws1");

      await client.memoryCreate("Direct alias memory");
      expect(requestMethod(1)).toBe("memory_create");
      expect(requestArguments(1).content).toBe("Direct alias memory");
    });

    it("should support get, update, delete, and list on memories resource", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.memories.get(42);
      expect(requestMethod(0)).toBe("memory_get");
      expect(requestArguments(0).id).toBe(42);

      await client.memories.update(42, { content: "new content" });
      expect(requestMethod(1)).toBe("memory_update");
      expect(requestArguments(1).content).toBe("new content");

      await client.memories.delete(42);
      expect(requestMethod(2)).toBe("memory_delete");
      expect(requestArguments(2).id).toBe(42);

      await client.memories.list({ limit: 10 });
      expect(requestMethod(3)).toBe("memory_list");
      expect(requestArguments(3).limit).toBe(10);
    });

    it("should support compression, synthesis, utility, sentiment, and replay", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.memories.createDaily("Daily note", { ttlSeconds: 3600 });
      expect(requestMethod(0)).toBe("memory_create_daily");
      expect(requestArguments(0).ttl_seconds).toBe(3600);

      await client.memories.compress(10);
      expect(requestMethod(1)).toBe("memory_compress");

      await client.memories.decompress(10);
      expect(requestMethod(2)).toBe("memory_decompress");

      await client.memories.compressForContext([1, 2], 500);
      expect(requestMethod(3)).toBe("memory_compress_for_context");
      expect(requestArguments(3).token_budget).toBe(500);

      await client.memories.consolidate("ws");
      expect(requestMethod(4)).toBe("memory_consolidate");
      expect(requestArguments(4).workspace).toBe("ws");

      await client.memories.synthesis([1, 2]);
      expect(requestMethod(5)).toBe("memory_synthesis");

      await client.memories.detectUpdates(10);
      expect(requestMethod(6)).toBe("memory_detect_updates");

      await client.memories.utilityScore(10, { signal: "upvote" });
      expect(requestMethod(7)).toBe("memory_utility_score");
      expect(requestArguments(7).id).toBe(10);

      await client.memories.sentimentAnalyze(10);
      expect(requestMethod(8)).toBe("memory_sentiment_analyze");

      await client.memories.sentimentTimeline({ workspace: "ws" });
      expect(requestMethod(9)).toBe("memory_sentiment_timeline");

      await client.memories.reflect(10);
      expect(requestMethod(10)).toBe("memory_reflect");

      await client.memories.replayAtTime(10, "2026-01-01T00:00:00Z");
      expect(requestMethod(11)).toBe("memory_replay_at_time");
    });
  });

  describe("search resource", () => {
    it("should support client.search() direct and client.search.search() modular and client.memorySearch()", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.search("query 1");
      expect(requestMethod(0)).toBe("memory_search");
      expect(requestArguments(0).query).toBe("query 1");

      await client.search.search("query 2");
      expect(requestMethod(1)).toBe("memory_search");
      expect(requestArguments(1).query).toBe("query 2");

      await client.memorySearch("query 3");
      expect(requestMethod(2)).toBe("memory_search");
      expect(requestArguments(2).query).toBe("query 3");
    });

    it("should default to the catalog limit and omit optional keys", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.search("query");
      expect(requestArguments(0)).toEqual({ query: "query", limit: 20 });
    });

    it("should forward offset and includeArchived, including falsy values", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.search.search("query", {
        limit: 5,
        offset: 10,
        includeArchived: true,
      });
      expect(requestArguments(0)).toEqual({
        query: "query",
        limit: 5,
        offset: 10,
        include_archived: true,
      });

      await client.memorySearch("query", { offset: 0, includeArchived: false });
      expect(requestArguments(1)).toEqual({
        query: "query",
        limit: 20,
        offset: 0,
        include_archived: false,
      });
    });

    it("should support council, explain, feedback, feedbackStats", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.search.council("Question?", { timeoutSeconds: 30 });
      expect(requestMethod(0)).toBe("memory_council");
      expect(requestArguments(0).timeout_seconds).toBe(30);

      await client.search.explain([{ id: 1 }]);
      expect(requestMethod(1)).toBe("memory_explain_search");

      await client.search.feedback("query", 1, "relevant");
      expect(requestMethod(2)).toBe("memory_feedback");

      await client.search.feedbackStats({ workspace: "ws" });
      expect(requestMethod(3)).toBe("memory_feedback_stats");
    });
  });

  describe("graph resource", () => {
    it("should support related, link, query, mutate, conflicts, triplets, temporal", async () => {
      mockFetch.mockResolvedValue(okResponse({ contradictions: [] }));

      await client.graph.related(5);
      expect(requestMethod(0)).toBe("memory_related");

      await client.graph.link(5, 6, "references");
      expect(requestMethod(1)).toBe("memory_link");
      expect(requestArguments(1).edge_type).toBe("references");

      await client.graph.query({ action: "traverse", depth: 2 });
      expect(requestMethod(2)).toBe("graph_query");
      expect(requestArguments(2).depth).toBe(2);

      await client.graph.mutate({ action: "link", fromId: 1, toId: 2 });
      expect(requestMethod(3)).toBe("graph_mutate");

      await client.graph.detectConflicts("ws");
      expect(requestMethod(4)).toBe("memory_detect_conflicts");

      await client.graph.resolveConflict("c1", "keep_first");
      expect(requestMethod(5)).toBe("memory_resolve_conflict");
      expect(requestArguments(5).strategy).toBe("keep_first");

      await client.graph.coactivationReport({ limit: 10 });
      expect(requestMethod(6)).toBe("memory_coactivation_report");

      await client.graph.queryTriplets({ subject: "Alice" });
      expect(requestMethod(7)).toBe("memory_query_triplets");

      await client.graph.addKnowledge("Alice", "knows", "Bob");
      expect(requestMethod(8)).toBe("memory_ingest_fact");
      expect(requestArguments(8).fact).toBe("Alice");

      await client.graph.temporalCreate("Alice", "Bob", "collaborates");
      expect(requestMethod(9)).toBe("temporal_add_edge");

      await client.graph.temporalInvalidate("e1", { reason: "outdated" });
      expect(requestMethod(10)).toBe("temporal_diff");

      await client.graph.temporalSnapshot({ workspace: "ws" });
      expect(requestMethod(11)).toBe("memory_temporal_snapshot");

      await client.graph.temporalContradictions({ workspace: "ws" });
      expect(requestMethod(12)).toBe("temporal_contradictions");

      await client.graph.temporalEvolve("Alice");
      expect(requestMethod(13)).toBe("temporal_add_edge");

      await client.graph.predictLinks({ memoryId: 5, autoApply: true });
      expect(requestMethod(14)).toBe("memory_predict_links");
      expect(requestArguments(14).memory_id).toBe(5);
      expect(requestArguments(14).auto_apply).toBe(true);

      await client.graph.clusterConcepts({ minClusterSize: 3 });
      expect(requestMethod(15)).toBe("memory_cluster_concepts");
      expect(requestArguments(15).min_cluster_size).toBe(3);

      await client.graph.autoLink({ similarityThreshold: 0.8 });
      expect(requestMethod(16)).toBe("memory_auto_link");
      expect(requestArguments(16).similarity_threshold).toBe(0.8);

      await client.graph.cluster({ minClusterSize: 2 });
      expect(requestMethod(17)).toBe("memory_cluster");

      await client.graph.getCluster(5);
      expect(requestMethod(18)).toBe("memory_get_cluster");

      await client.graph.listClusters("louvain");
      expect(requestMethod(19)).toBe("memory_list_clusters");
    });
  });

  describe("context resource", () => {
    it("should support facts, context building, prompt templates, and blocks", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.context.extractFacts(10);
      expect(requestMethod(0)).toBe("memory_extract_facts");

      await client.context.listFacts({ limit: 5 });
      expect(requestMethod(1)).toBe("memory_list_facts");

      await client.context.factGraph({ workspace: "ws" });
      expect(requestMethod(2)).toBe("memory_fact_graph");

      await client.context.build("summary query", { tokenBudget: 2000 });
      expect(requestMethod(3)).toBe("memory_build_context");
      expect(requestArguments(3).total_budget).toBe(2000);

      await client.context.promptTemplate("standard", { memories: [] });
      expect(requestMethod(4)).toBe("memory_get_injection_prompt");

      await client.context.tokenEstimate("sample text");
      expect(requestMethod(5)).toBe("memory_compress_for_context");

      await client.context.blockCreate("system", "main", "System prompt text");
      expect(requestMethod(6)).toBe("memory_block_create");

      await client.context.blockGet("system", "main");
      expect(requestMethod(7)).toBe("memory_block_get");

      await client.context.blockEdit("system", "main", "Updated text");
      expect(requestMethod(8)).toBe("memory_block_edit");

      await client.context.blockList({ blockType: "system" });
      expect(requestMethod(9)).toBe("memory_block_list");
    });
  });

  describe("auth resource", () => {
    it("should support identities, scopes, grants, and access checks", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.auth.createIdentity("id-1", "Agent One", { aliases: ["one"] });
      expect(requestMethod(0)).toBe("identity_create");
      expect(requestArguments(0).display_name).toBe("Agent One");

      await client.auth.resolveIdentity("one");
      expect(requestMethod(1)).toBe("identity_resolve");

      await client.auth.scopeSet(10, "/workspaces/proj1");
      expect(requestMethod(2)).toBe("scope_set");

      await client.auth.scopeGet(10);
      expect(requestMethod(3)).toBe("scope_get");

      await client.auth.scopeList("/workspaces", { recursive: true });
      expect(requestMethod(4)).toBe("scope_list");

      await client.auth.scopeInherit("/workspaces/sub", "/workspaces");
      expect(requestMethod(5)).toBe("scope_set");

      await client.auth.scopeIsolate("/workspaces/sub");
      expect(requestMethod(6)).toBe("scope_set");

      await client.auth.grantAccess("agent-x", "/workspaces/proj1", { permissions: "write" });
      expect(requestMethod(7)).toBe("memory_grant_access");

      await client.auth.revokeAccess("agent-x", "/workspaces/proj1");
      expect(requestMethod(8)).toBe("memory_revoke_access");

      await client.auth.listGrants("agent-x");
      expect(requestMethod(9)).toBe("memory_list_grants");

      await client.auth.checkAccess("agent-x", "/workspaces/proj1");
      expect(requestMethod(10)).toBe("memory_check_access");
      expect(requestArguments(10).permissions).toEqual(["read"]);
    });
  });

  describe("admin resource", () => {
    it("should support stats, agent, gardener, cache, embeddings, federation, lifecycle", async () => {
      mockFetch.mockResolvedValue(okResponse());

      await client.admin.stats();
      expect(requestMethod(0)).toBe("memory_stats");

      await client.admin.agentStart({ workspace: "ws" });
      expect(requestMethod(1)).toBe("memory_agent_start");

      await client.admin.agentStop();
      expect(requestMethod(2)).toBe("memory_agent_stop");

      await client.admin.agentStatus();
      expect(requestMethod(3)).toBe("memory_agent_status");

      await client.admin.agentMetrics();
      expect(requestMethod(4)).toBe("memory_agent_metrics");

      await client.admin.agentConfigure({ max_concurrent: 4 });
      expect(requestMethod(5)).toBe("memory_agent_start");

      await client.admin.garden({ dryRun: true });
      expect(requestMethod(6)).toBe("memory_garden_preview");

      await client.admin.gardenPreview({ workspace: "ws" });
      expect(requestMethod(7)).toBe("memory_garden_preview");

      await client.admin.gardenUndo("op-123");
      expect(requestMethod(8)).toBe("memory_garden_preview");

      await client.admin.suggestAcquisition();
      expect(requestMethod(9)).toBe("memory_suggest_acquisitions");

      await client.admin.proactiveScan();
      expect(requestMethod(10)).toBe("memory_suggest_acquisitions");

      await client.admin.cacheStats();
      expect(requestMethod(11)).toBe("memory_cache_stats");

      await client.admin.cacheClear();
      expect(requestMethod(12)).toBe("memory_cache_clear");

      await client.admin.embeddingProviders();
      expect(requestMethod(13)).toBe("memory_embedding_providers");

      await client.admin.embeddingMigrate({ fromProvider: "openai", toProvider: "voyage" });
      expect(requestMethod(14)).toBe("memory_embedding_migrate");
      expect(requestArguments(14).target_model).toBe("voyage");

      await client.admin.federationAddPeer("https://peer.com", "pk_123", { name: "peer-1" });
      expect(requestMethod(15)).toBe("agent_register");
      expect(requestArguments(15).agent_id).toBe("https://peer.com");
      expect(requestArguments(15).display_name).toBe("peer-1");

      await client.admin.federationRemovePeer("peer-1");
      expect(requestMethod(16)).toBe("agent_deregister");
      expect(requestArguments(16).agent_id).toBe("peer-1");

      await client.admin.federationListPeers();
      expect(requestMethod(17)).toBe("agent_list");

      await client.admin.federationSearch("peer query");
      expect(requestMethod(18)).toBe("scope_search");
      expect(requestArguments(18).query).toBe("peer query");

      await client.admin.federationShare(10, "peer-1");
      expect(requestMethod(19)).toBe("memory_share");
      expect(requestArguments(19).from_agent).toBe("self");
      expect(requestArguments(19).to_agent).toBe("peer-1");

      await client.admin.federationSyncStatus();
      expect(requestMethod(20)).toBe("memory_sync_status");

      await client.admin.lifecycleUpdate(10, { action: "promote" });
      expect(requestMethod(21)).toBe("memory_lifecycle_update");

      await client.admin.lifecycleUpdate(10, {
        action: "decay",
        workspace: "ws-a",
        dryRun: true,
      });
      expect(requestMethod(22)).toBe("memory_lifecycle_update");
      expect(requestArguments(22)).toEqual({
        id: 10,
        action: "decay",
        workspace: "ws-a",
        dry_run: true,
      });

      await client.admin.embeddingMigrate({
        targetModel: "voyage-3",
        dryRun: true,
      });
      expect(requestMethod(23)).toBe("memory_embedding_migrate");
      expect(requestArguments(23)).toEqual({
        target_model: "voyage-3",
        dry_run: true,
      });

      await client.admin.lifecycleUpdate(10, {
        action: "score",
        dryRun: false,
      });
      expect(requestMethod(24)).toBe("memory_lifecycle_update");
      expect(requestArguments(24)).toEqual({
        id: 10,
        action: "score",
        dry_run: false,
        persist: true,
      });
    });
  });

  it("omits legacy lifecycle apply defaults and rejects unsafe flags before transport", async () => {
    mockFetch.mockResolvedValue(okResponse({ updated: true }));
    await client.lifecycleUpdate(42, {
      action: "transition",
      state: "archived",
      dryRun: false,
    });
    expect(requestArguments()).toEqual({ id: 42, action: "transition", state: "archived" });
    for (const flags of [
      { action: "transition", dryRun: true },
      { action: "decay", persist: false },
      { action: "score", dryRun: false, persist: false },
      { action: "score", dryRun: true, persist: true },
    ] as const) {
      await expect(client.admin.lifecycleUpdate(42, flags)).rejects.toThrow();
    }
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  describe("DreamResource", () => {
    it("should route all dream operations to MCP endpoints", async () => {
      mockFetch.mockResolvedValue(okResponse({ status: "success" }));

      await client.dream.create({ workspace: "ws", instructions: "Review memories" });
      expect(requestMethod(0)).toBe("dream_create");
      expect(requestArguments(0).workspace).toBe("ws");
      expect(requestArguments(0).instructions).toBe("Review memories");

      await client.dream.get("job-123");
      expect(requestMethod(1)).toBe("dream_get");
      expect(requestArguments(1).id).toBe("job-123");

      await client.dream.list({ status: "pending", limit: 5 });
      expect(requestMethod(2)).toBe("dream_list");
      expect(requestArguments(2).status).toBe("pending");

      await client.dream.cancel("job-123");
      expect(requestMethod(3)).toBe("dream_cancel");

      await client.dream.archive("job-123");
      expect(requestMethod(4)).toBe("dream_archive");

      await client.dream.candidatesList({ reviewState: "pending" });
      expect(requestMethod(5)).toBe("dream_candidates_list");

      await client.dream.candidateGet("cand-1");
      expect(requestMethod(6)).toBe("dream_candidate_get");

      await client.dream.candidateReview("cand-1", "accepted", { notes: "Looks good" });
      expect(requestMethod(7)).toBe("dream_candidate_review");
      expect(requestArguments(7).review_state).toBe("accepted");

      await client.dream.candidateApply("cand-1", { confirm: true });
      expect(requestMethod(8)).toBe("dream_candidate_apply");
      expect(requestArguments(8).confirm).toBe(true);

      await client.dream.evalRun({ lane: "carry_forward_context" });
      expect(requestMethod(9)).toBe("dream_eval_run");

      await client.dream.runNow({ workspace: "default" });
      expect(requestMethod(10)).toBe("dream_run_now");

      await client.dream.status({ workspace: "default" });
      expect(requestMethod(11)).toBe("dream_consolidation_status");

      await client.dream.insights({ workspace: "default" });
      expect(requestMethod(12)).toBe("dream_insights");
    });
  });

  describe("SearchResource digest", () => {
    it("should route digest call to memory_digest", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ topic: "auth", digest: {} }));

      const res = await client.search.digest("auth", {
        workspace: "prod",
        mode: "brief",
        relatedDepth: 1,
      });

      expect(requestMethod(0)).toBe("memory_digest");
      expect(requestArguments(0).topic).toBe("auth");
      expect(requestArguments(0).workspace).toBe("prod");
      expect(requestArguments(0).mode).toBe("brief");
      expect(requestArguments(0).related_depth).toBe(1);
      expect(res).toEqual({ topic: "auth", digest: {} });
    });
  });

  describe("CouncilSkill", () => {
    it("should delegate to client.memoryCouncil", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ decision: "redis" }));
      const skill = new CouncilSkill(client, { defaultWorkspace: "arch" });

      const res = await skill.ask("Redis vs PG?");
      expect(requestMethod(0)).toBe("memory_council");
      expect(requestArguments(0).prompt).toBe("Redis vs PG?");
      expect(requestArguments(0).workspace).toBe("arch");
      expect(res).toEqual({ decision: "redis" });
    });

    it("should handle askWithPersistence", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ decision: "pg" }));
      const skill = new CouncilSkill(client);

      await skill.askWithPersistence("Query");
      expect(requestArguments(0).persist).toBe(true);
    });

    it("should return error on empty prompt", async () => {
      const skill = new CouncilSkill(client);
      const res = await skill.ask("   ");
      expect(res).toEqual({ error: "prompt must be a non-empty string" });
    });
  });

  describe("EventsResource & Streaming", () => {
    it("should parse SSE chunk into structured RealtimeEvent", () => {
      const rawChunk =
        'id: 42\nevent: progress\ndata: {"progress_token":"pt-1","progress":2,"total":4,"message":"Step 2 of 4"}\n';
      const event = client.events.parseEvent(rawChunk);

      expect(event).toBeDefined();
      expect(event?.seqId).toBe(42);
      expect(event?.type).toBe("progress");
      expect(event?.data?.progress_token).toBe("pt-1");
      expect(event?.data?.progress).toBe(2);
      expect(event?.data?.total).toBe(4);
    });

    it("should parse realtime event without id", () => {
      const rawChunk =
        'event: memory_created\ndata: {"seq_id":10,"preview":"hello memory","workspace":"prod"}\n';
      const event = client.events.parseEvent(rawChunk);

      expect(event).toBeDefined();
      expect(event?.type).toBe("memory_created");
      expect(event?.seqId).toBe(10);
      expect(event?.preview).toBe("hello memory");
    });

    it("should return null on invalid SSE chunk", () => {
      expect(client.events.parseEvent("")).toBeNull();
      expect(client.events.parseEvent("data: not-a-json")).toBeNull();
    });

    it("should expose watchProgress and streamEvents on client", () => {
      expect(typeof client.streamEvents).toBe("function");
      expect(typeof client.watchProgress).toBe("function");
    });
  });

  describe("McpResourcesResource", () => {
    it("should call resources/list", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ resources: [] }));
      const res = await client.resources.list();
      expect(requestBody(0).method).toBe("resources/list");
      expect(res).toEqual({ resources: [] });
    });

    it("should call resources/read with uri", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ contents: [] }));
      const res = await client.resources.read("engram://stats");
      expect(requestBody(0).method).toBe("resources/read");
      expect(requestBody(0).params).toEqual({ uri: "engram://stats" });
      expect(res).toEqual({ contents: [] });
    });

    it("should call resources/subscribe with uri", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({}));
      await client.resources.subscribe("engram://workspace/dev/memories");
      expect(requestBody(0).method).toBe("resources/subscribe");
      expect(requestBody(0).params).toEqual({
        uri: "engram://workspace/dev/memories",
      });
    });

    it("should call resources/unsubscribe with uri", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({}));
      await client.resources.unsubscribe("engram://workspace/dev/memories");
      expect(requestBody(0).method).toBe("resources/unsubscribe");
      expect(requestBody(0).params).toEqual({
        uri: "engram://workspace/dev/memories",
      });
    });

    it("should expose direct resource methods on client", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({}));
      await client.resourceSubscribe("engram://stats");
      expect(requestBody(0).method).toBe("resources/subscribe");
    });
  });

  describe("MultimodalResource", () => {
    it("should call memory_describe_image", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ text: "A diagram" }));
      const res = await client.multimodal.describeImage(
        "/path/to/diagram.png",
        { prompt: "Describe the components" }
      );
      expect(requestMethod(0)).toBe("memory_describe_image");
      expect(requestArguments(0)).toEqual({
        image_path: "/path/to/diagram.png",
        prompt: "Describe the components",
      });
      expect(res).toEqual({ text: "A diagram" });
    });

    it("should call memory_transcribe_audio", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ text: "Hello voice note" }));
      await client.multimodal.transcribeAudio("/path/to/audio.mp3");
      expect(requestMethod(0)).toBe("memory_transcribe_audio");
      expect(requestArguments(0)).toEqual({
        audio_path: "/path/to/audio.mp3",
      });
    });

    it("should call memory_capture_screenshot", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ path: "/tmp/screen.png" }));
      await client.multimodal.captureScreenshot({ appName: "Terminal" });
      expect(requestMethod(0)).toBe("memory_capture_screenshot");
      expect(requestArguments(0)).toEqual({ app_name: "Terminal" });
    });

    it("should call memory_process_video", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ frames: [] }));
      await client.multimodal.processVideo("/path/to/video.mp4");
      expect(requestMethod(0)).toBe("memory_process_video");
      expect(requestArguments(0)).toEqual({
        video_path: "/path/to/video.mp4",
      });
    });

    it("should call memory_list_media", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ assets: [], count: 0 }));
      await client.multimodal.listMedia({ mediaType: "image", limit: 20 });
      expect(requestMethod(0)).toBe("memory_list_media");
      expect(requestArguments(0)).toEqual({
        media_type: "image",
        limit: 20,
      });
    });

    it("should call memory_search_by_image", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ results: [] }));
      await client.multimodal.searchByImage("/path/to/img.png", { limit: 5 });
      expect(requestMethod(0)).toBe("memory_search_by_image");
      expect(requestArguments(0)).toEqual({
        image_path: "/path/to/img.png",
        limit: 5,
      });
    });

    it("should call memory_ingest_media", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({ memory_id: 101, asset_id: 1 })
      );
      await client.multimodal.ingestMedia({
        mediaPath: "/path/to/chart.png",
        mediaType: "image",
        workspace: "analytics",
      });
      expect(requestMethod(0)).toBe("memory_ingest_media");
      expect(requestArguments(0)).toEqual({
        media_path: "/path/to/chart.png",
        media_type: "image",
        workspace: "analytics",
      });
    });

    it("should call memory_sync_media", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ assets_uploaded: 2 }));
      await client.multimodal.syncMedia({ dryRun: true });
      expect(requestMethod(0)).toBe("memory_sync_media");
      expect(requestArguments(0)).toEqual({ dry_run: true });
    });

    it("should expose direct multimodal methods on client", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ results: [] }));
      await client.searchByImage("/path/to/img.png");
      expect(requestMethod(0)).toBe("memory_search_by_image");
    });
  });

  describe("SpatialResource", () => {
    it("should call palace_navigate", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({ palace: "default", wings_count: 1, total_drawers: 10, wings: [] })
      );
      const res = await client.spatial.palaceNavigate({ workspace: "default" });
      expect(requestMethod(0)).toBe("palace_navigate");
      expect(requestArguments(0)).toEqual({ workspace: "default" });
      expect(res).toEqual({ palace: "default", wings_count: 1, total_drawers: 10, wings: [] });
    });

    it("should call room_search", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ count: 1, drawers: [] }));
      await client.spatial.roomSearch({
        wing: "backend",
        room: "auth",
        query: "JWT token expiration",
        limit: 5,
      });
      expect(requestMethod(0)).toBe("room_search");
      expect(requestArguments(0)).toEqual({
        wing: "backend",
        room: "auth",
        query: "JWT token expiration",
        limit: 5,
      });
    });

    it("should call drawer_open", async () => {
      mockFetch.mockResolvedValueOnce(okResponse({ id: 42, content: "test" }));
      const res = await client.spatial.drawerOpen(42);
      expect(requestMethod(0)).toBe("drawer_open");
      expect(requestArguments(0)).toEqual({ id: 42 });
      expect(res).toEqual({ id: 42, content: "test" });
    });

    it("should call memory_compress_aaak", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({ compressed: "[AAAK:v1:dense]\ndb cfg", compression_ratio: "2.5x" })
      );
      const res = await client.spatial.compressAaak({
        text: "The database configuration",
        mode: "ultradense",
      });
      expect(requestMethod(0)).toBe("memory_compress_aaak");
      expect(requestArguments(0)).toEqual({
        text: "The database configuration",
        mode: "ultradense",
      });
      expect(res.compressed).toBe("[AAAK:v1:dense]\ndb cfg");
    });

    it("should call memory_decompress_aaak", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({ decompressed: "The database configuration" })
      );
      const res = await client.spatial.decompressAaak("[AAAK:v1:dense]\ndb cfg");
      expect(requestMethod(0)).toBe("memory_decompress_aaak");
      expect(requestArguments(0)).toEqual({ text: "[AAAK:v1:dense]\ndb cfg" });
      expect(res.decompressed).toBe("The database configuration");
    });
  });

  describe("VaultResource", () => {
    it("should export memories to vault markdown", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({ files_written: 10, output_dir: "./vault", workspace: "default" })
      );
      const res = await client.vault.export({
        outputDir: "./vault",
        workspace: "default",
        group: "workspace",
        includeLinks: true,
      });
      expect(requestMethod(0)).toBe("memory_export_markdown");
      expect(requestArguments(0)).toEqual({
        workspace: "default",
        output_dir: "./vault",
        group: "workspace",
        include_links: true,
      });
      expect(res.files_written).toBe(10);
    });

    it("should import memories from vault markdown", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          scanned: 5,
          in_sync: 3,
          new: 1,
          pending: 1,
          conflict: 0,
          applied: 2,
          dry_run: false,
        })
      );
      const res = await client.vault.import({
        inputDir: "./vault",
        workspace: "default",
        confirm: true,
      });
      expect(requestMethod(0)).toBe("memory_import_markdown");
      expect(requestArguments(0)).toEqual({
        input_dir: "./vault",
        workspace: "default",
        confirm: true,
      });
      expect(res.applied).toBe(2);
    });

    it("should default vault import to confirm=false (RFC 0004 review mode) and reject conflicting flags", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          scanned: 3,
          in_sync: 2,
          new: 1,
          pending: 0,
          conflict: 0,
          applied: 0,
          dry_run: true,
        })
      );
      const res = await client.vaultImport({
        inputDir: "./vault",
      });
      expect(requestMethod(0)).toBe("memory_import_markdown");
      expect(requestArguments(0)).toEqual({
        input_dir: "./vault",
        confirm: false,
      });
      expect(res.dry_run).toBe(true);

      await expect(
        client.vaultImport({
          inputDir: "./vault",
          confirm: true,
          dryRun: true,
        })
      ).rejects.toThrow(/cannot both be true/);

      await expect(
        client.vaultImport({
          inputDir: "./vault",
          confirm: false,
          dryRun: false,
        })
      ).rejects.toThrow(/cannot both be false/);

      mockFetch.mockResolvedValueOnce(
        okResponse({
          scanned: 2,
          in_sync: 1,
          new: 0,
          pending: 1,
          conflict: 0,
          applied: 1,
          dry_run: false,
        })
      );
      await client.vaultImport({
        inputDir: "./vault",
        dryRun: false,
      });
      expect(requestArguments(1)).toEqual({
        input_dir: "./vault",
        confirm: true,
      });
    });

    it("should preview vault import with dryRun", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          scanned: 5,
          in_sync: 3,
          new: 1,
          pending: 1,
          conflict: 0,
          applied: 0,
          dry_run: true,
        })
      );
      const res = await client.vaultPreview({
        inputDir: "./vault",
      });
      expect(requestMethod(0)).toBe("memory_import_markdown");
      expect(requestArguments(0)).toEqual({
        input_dir: "./vault",
        confirm: false,
      });
      expect(res.dry_run).toBe(true);
    });
  });

  describe("Spatial Visualizer (RFC 0005)", () => {
    it("should call palace_visualize with default and custom options", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          workspace: "default",
          format: "html",
          wings_count: 2,
          rooms_count: 4,
          total_drawers: 12,
          rendered: "<html>...</html>",
        })
      );

      const res = await client.spatial.visualize({
        workspace: "default",
        wing: "backend",
        format: "html",
        outputPath: "/tmp/palace.html",
      });

      expect(requestMethod(0)).toBe("palace_visualize");
      expect(requestArguments(0)).toEqual({
        workspace: "default",
        wing: "backend",
        format: "html",
        output_path: "/tmp/palace.html",
      });
      expect(res.wings_count).toBe(2);
      expect(res.total_drawers).toBe(12);
    });
  });

  describe("Model Routing Contract (RFC 0011)", () => {
    it("should resolve active route for purpose", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          purpose: "embedding_text",
          status: "ok",
          provider_id: "tfidf",
          model_id: "tfidf-128",
          offline_policy: "works_offline",
          fallback_used: false,
          warnings: [],
        })
      );

      const res = await client.modelRouting.resolve("embedding_text");
      expect(requestMethod(0)).toBe("model_route_resolve");
      expect(requestArguments(0)).toEqual({
        purpose: "embedding_text",
      });
      expect(res.status).toBe("ok");
      expect(res.provider_id).toBe("tfidf");
    });

    it("should resolve route with preferred provider", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          purpose: "embedding_text",
          status: "ok",
          provider_id: "openai",
          model_id: "text-embedding-3-small",
          offline_policy: "requires_network",
          fallback_used: false,
        })
      );

      const res = await client.modelRouting.resolve({
        purpose: "embedding_text",
        preferredProvider: "openai",
      });
      expect(requestMethod(0)).toBe("model_route_resolve");
      expect(requestArguments(0)).toEqual({
        purpose: "embedding_text",
        preferred_provider: "openai",
      });
      expect(res.provider_id).toBe("openai");
    });

    it("should list registered model routes", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          routes_count: 8,
          routes: [
            {
              purpose: "embedding_text",
              provider_id: "tfidf",
              model_id: "tfidf-128",
              capability: "local_rule_based",
              cost_class: "free_local",
              latency_class: "inline",
              offline_policy: "works_offline",
              fallback_policy: "none",
              requires_secret: false,
            },
          ],
        })
      );

      const res = await client.modelRouting.list({ purpose: "embedding_text" });
      expect(requestMethod(0)).toBe("model_routes_list");
      expect(requestArguments(0)).toEqual({
        purpose: "embedding_text",
      });
      expect(res.routes_count).toBe(8);
      expect(res.routes[0].provider_id).toBe("tfidf");
    });
  });

  describe("Permission Modes (RFC 0010)", () => {
    it("should query permission_mode_status without arguments", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          active_mode: "scoped_write",
          configured_via: "env",
          modes_hierarchy: ["read_only", "scoped_write", "maintenance", "admin"],
          total_tools_count: 100,
          allowed_tools_count: 85,
        })
      );

      const res = await client.permissionModeStatus();
      expect(requestMethod(0)).toBe("permission_mode_status");
      expect(requestArguments(0)).toEqual({});
      expect(res.active_mode).toBe("scoped_write");
      expect(res.allowed_tools_count).toBe(85);
    });

    it("should query permission_mode_status for a specific tool", async () => {
      mockFetch.mockResolvedValueOnce(
        okResponse({
          active_mode: "scoped_write",
          configured_via: "env",
          tool: "memory_delete",
          required_mode: "admin",
          allowed: false,
        })
      );

      const res = await client.permissionModeStatus("memory_delete");
      expect(requestMethod(0)).toBe("permission_mode_status");
      expect(requestArguments(0)).toEqual({ tool: "memory_delete" });
      expect(res.tool).toBe("memory_delete");
      expect(res.allowed).toBe(false);
    });
  });
});


