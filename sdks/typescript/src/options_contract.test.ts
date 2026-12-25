import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EngramClient, type SearchOptions } from "./index.js";
import type { McpCaller } from "./resources/index.js";
import { SearchResource } from "./resources/index.js";
import { resetUnsupportedWarnings } from "./warnings.js";

type Call = [tool: string, args: Record<string, unknown>];

let calls: Call[];
let warn: ReturnType<typeof vi.spyOn>;
let client: EngramClient;

const caller: McpCaller = {
  mcpCall: async (tool, args = {}) => {
    calls.push([tool, args]);
    return {};
  },
};

beforeEach(() => {
  calls = [];
  resetUnsupportedWarnings();
  warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  client = new EngramClient({
    baseUrl: "http://127.0.0.1:1",
    apiKey: "k",
    tenant: "t",
  });
  vi.spyOn(client, "mcpCall").mockImplementation(caller.mcpCall);
});

afterEach(() => {
  vi.restoreAllMocks();
});



/**
 * Every `SearchOptions` key. `Required<>` flags a missing one in the editor only:
 * test files are excluded from `tsc` and vitest does not type-check.
 */
const allSearchOptions: Required<SearchOptions> = {
  limit: 5,
  offset: 1,
  workspace: "w",
  workspaces: ["w"],
  tags: ["t"],
  memoryType: "note",
  tier: "daily",
  includeArchived: false,
  filter: { AND: [] },
  global: false,
  minScore: 0,
  includeTranscripts: false,
  strategy: "hybrid",
  explain: false,
  skipCache: false,
  rerank: false,
  rerankStrategy: "none",
  policyRerank: false,
  policyExplain: false,
};

const allSearchPayload = {
  query: "q",
  limit: 5,
  offset: 1,
  workspace: "w",
  workspaces: ["w"],
  tags: ["t"],
  memory_type: "note",
  tier: "daily",
  include_archived: false,
  filter: { AND: [] },
  global: false,
  min_score: 0,
  include_transcripts: false,
  strategy: "hybrid",
  explain: false,
  skip_cache: false,
  rerank: false,
  rerank_strategy: "none",
  policy_rerank: false,
  policy_explain: false,
};

describe("search options", () => {
  it("sends every option, including falsy values, without warnings", async () => {
    await new SearchResource(caller).search("q", allSearchOptions);

    expect(calls).toEqual([["memory_search", allSearchPayload]]);
    expect(warn).not.toHaveBeenCalled();
  });

  it("keeps the default payload unchanged", async () => {
    await client.search("q");
    await client.search("q", {});

    const expected = ["memory_search", { query: "q", limit: 20 }];
    expect(calls).toEqual([expected, expected]);
  });
});

it.each([0, 3])("forwards a scope search limit of %i", async (limit) => {
  await client.federationSearch("q", { limit });
  expect(calls).toEqual([["scope_search", { query: "q", scope_path: "global", limit }]]);
});

it("never sends or logs a peer API key", async () => {
  await client.federationAddPeer("local-agent", "test-key-not-for-output");
  expect(warn).toHaveBeenCalled();
  expect(JSON.stringify([calls, warn.mock.calls])).not.toContain("test-key-not-for-output");
});

it("routes only dry runs to garden preview and preserves the workspace", async () => {
  await client.garden({ workspace: "w", dryRun: true });
  await client.garden({ workspace: "w", dryRun: false });
  expect(calls).toEqual([
    ["memory_garden_preview", { workspace: "w" }],
    ["memory_garden", { workspace: "w" }],
  ]);
});
