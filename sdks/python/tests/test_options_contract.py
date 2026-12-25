"""Every public option either reaches the payload or warns that it has no effect.

The schema checks read the MCP tool catalog from the repository with the same
parser that generates ``docs/MCP_TOOLS.md``; they skip when the SDK is used
outside the Engram repository.
"""

from __future__ import annotations

import inspect
import sys
import warnings
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock

import pytest

from engram_client import EngramClient

SECRET = "ek_super_secret_value"
PEER_URL = "https://user:hunter2@peer.invalid"

# Python name -> wire name, where they differ.
RENAMED = {"filter_": "filter", "global_": "global"}
# Schema keys the SDK deliberately does not expose: deprecated alias of memory_type.
NOT_EXPOSED = {"type"}
SEARCH_OPTIONS: dict[str, Any] = {
    "limit": 5,
    "offset": 10,
    "workspace": "ws",
    "filter_": {"importance": {"gte": 0.5}},
    "include_archived": False,
    "min_score": 0.0,
    "tags": ["a"],
    "memory_type": "note",
    "workspaces": ["a", "b"],
    "tier": "daily",
    "include_transcripts": False,
    "strategy": "hybrid",
    "explain": True,
    "skip_cache": True,
    "rerank": False,
    "rerank_strategy": "none",
    "policy_rerank": True,
    "policy_explain": True,
    "global_": False,
}
FEDERATION: list[tuple[str, tuple[Any, ...], dict[str, Any], str, dict[str, Any]]] = [
    ("federation_add_peer", (), {"agent_id": "p"}, "agent_register", {"agent_id": "p"}),
    ("federation_remove_peer", ("p",), {}, "agent_deregister", {"agent_id": "p"}),
    ("federation_list_peers", (), {}, "agent_list", {}),
    (
        "federation_search",
        ("q",),
        {},
        "scope_search",
        {"query": "q", "scope_path": "global"},
    ),
    (
        "federation_share",
        (3, "p"),
        {},
        "memory_share",
        {"memory_id": 3, "from_agent": "default", "to_agent": "p"},
    ),
    ("federation_sync_status", (), {}, "memory_sync_status", {}),
]


@pytest.fixture
def client() -> EngramClient:
    instance = EngramClient("https://test.invalid", "test-key", "tenant")
    instance._mcp_call = AsyncMock(return_value={})
    return instance


async def call_recording(
    client: EngramClient, method: str, args: tuple[Any, ...], options: dict[str, Any]
) -> list[warnings.WarningMessage]:
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        await getattr(client, method)(*args, **options)
    return [w for w in caught if issubclass(w.category, DeprecationWarning)]


@pytest.mark.parametrize("option", sorted(SEARCH_OPTIONS))
async def test_each_search_option_reaches_the_payload(
    client: EngramClient, option: str
) -> None:
    value = SEARCH_OPTIONS[option]
    caught = await call_recording(client, "search", ("q",), {option: value})

    expected = {"query": "q", "limit": 20, RENAMED.get(option, option): value}
    client._mcp_call.assert_awaited_once_with("memory_search", expected)
    assert not caught


async def test_search_without_new_options_keeps_the_payload(client: EngramClient) -> None:
    assert not await call_recording(client, "search", ("q",), {})
    client._mcp_call.assert_awaited_once_with("memory_search", {"query": "q", "limit": 20})


@pytest.mark.parametrize("response", [[{"score": 1.0}], {"results": [], "reranked": True}])
async def test_search_returns_the_server_value_untouched(
    client: EngramClient, response: Any
) -> None:
    client._mcp_call = AsyncMock(return_value=response)
    assert await client.search("q") is response


def test_every_search_parameter_is_covered() -> None:
    parameters = set(inspect.signature(EngramClient.search).parameters) - {"self", "query"}
    assert parameters == set(SEARCH_OPTIONS)


@pytest.mark.parametrize(
    ("method", "args", "options", "tool", "payload"),
    FEDERATION,
    ids=[c[0] for c in FEDERATION],
)
async def test_federation_methods_warn_at_the_caller(
    client: EngramClient,
    method: str,
    args: tuple[Any, ...],
    options: dict[str, Any],
    tool: str,
    payload: dict[str, Any],
) -> None:
    caught = await call_recording(client, method, args, options)

    client._mcp_call.assert_awaited_once_with(tool, payload)
    assert len(caught) == 1
    assert f"{method}() is deprecated" in str(caught[0].message)
    assert caught[0].filename == __file__


@pytest.mark.parametrize("limit", [10, 3, 0])
async def test_federation_search_forwards_limit(
    client: EngramClient, limit: int
) -> None:
    caught = await call_recording(client, "federation_search", ("q",), {"limit": limit})

    client._mcp_call.assert_awaited_once_with(
        "scope_search", {"query": "q", "scope_path": "global", "limit": limit}
    )
    assert not any("'limit'" in str(w.message) for w in caught)


@pytest.mark.parametrize("positional", [True, False])
async def test_federation_add_peer_warnings_never_leak_values(
    client: EngramClient, positional: bool
) -> None:
    args = (PEER_URL, SECRET) if positional else ()
    options: dict[str, Any] = {"agent_id": "p"}
    if not positional:
        options |= {"url": PEER_URL, "api_key": SECRET}

    caught = await call_recording(client, "federation_add_peer", args, options)

    client._mcp_call.assert_awaited_once_with("agent_register", {"agent_id": "p"})
    text = " ".join(str(w.message) for w in caught)
    assert "'url'" in text and "'api_key'" in text
    assert SECRET not in text and PEER_URL not in text and "hunter2" not in text
    assert {w.filename for w in caught} == {__file__}


@pytest.fixture(scope="module")
def schemas() -> dict[str, set[str]]:
    parents = Path(__file__).resolve().parents
    scripts = parents[3] / "scripts" if len(parents) > 3 else None
    if scripts is None or not (scripts / "generate_mcp_reference.py").is_file():
        pytest.skip("MCP catalog unavailable: the SDK is outside the Engram repository")
    sys.path.insert(0, str(scripts))
    try:
        import generate_mcp_reference as reference
    finally:
        sys.path.remove(str(scripts))
    return {
        tool.name: set(tool.schema.get("properties", {}))
        for tool in reference.parse_tools(reference.DEFAULT_SOURCE)
    }


def test_search_parameters_match_the_memory_search_schema(
    schemas: dict[str, set[str]],
) -> None:
    parameters = set(inspect.signature(EngramClient.search).parameters) - {"self", "query"}
    exposed = {RENAMED.get(name, name) for name in parameters} | {"query"}

    assert exposed == schemas["memory_search"] - NOT_EXPOSED
