"""Search resource mixin."""

from __future__ import annotations

from typing import Any

from .base import ResourceMixin, warn_deprecated, warn_ignored


class SearchMixin(ResourceMixin):
    """Hybrid search, council orchestration, cache, feedback, and agent sharing.

    The ``federation_*`` methods are deprecated: the server has no federation.
    """

    # -- Search & Digest --

    async def digest(
        self,
        topic: str,
        *,
        workspace: str | None = None,
        mode: str | None = None,
        limit: int | None = None,
        related_depth: int | None = None,
        total_budget: int | None = None,
        include_types: list[str] | None = None,
        timeframe: str | None = None,
        include_graph: bool | None = None,
        include_operational_context: bool | None = None,
        include_next_actions: bool | None = None,
        current_git_branch: str | None = None,
        current_commit_hash: str | None = None,
    ) -> dict[str, Any]:
        """Build an actionable, source-linked retrieval digest for a topic.

        Args:
            topic: Natural language topic or question.
            workspace: Optional workspace filter.
            mode: Digest detail mode ('brief', 'standard', 'deep').
            limit: Maximum source memories to inspect (1..50).
            related_depth: Graph expansion depth (0..2).
            total_budget: Approximate token budget (512..12000).
            include_types: Optional list of memory types to filter.
            timeframe: Time window filter ('1h', '24h', '7d', '30d', 'all').
            include_graph: Whether to include graph relationships.
            include_operational_context: Whether to attach operational context.
            include_next_actions: Whether to extract recommended next actions.
            current_git_branch: Active git branch name for staleness checks.
            current_commit_hash: Active git commit hash for staleness checks.
        """
        params: dict[str, Any] = {"topic": topic}
        if workspace is not None:
            params["workspace"] = workspace
        if mode is not None:
            params["mode"] = mode
        if limit is not None:
            params["limit"] = limit
        if related_depth is not None:
            params["related_depth"] = related_depth
        if total_budget is not None:
            params["total_budget"] = total_budget
        if include_types is not None:
            params["include_types"] = include_types
        if timeframe is not None:
            params["timeframe"] = timeframe
        if include_graph is not None:
            params["include_graph"] = include_graph
        if include_operational_context is not None:
            params["include_operational_context"] = include_operational_context
        if include_next_actions is not None:
            params["include_next_actions"] = include_next_actions
        if current_git_branch is not None:
            params["current_git_branch"] = current_git_branch
        if current_commit_hash is not None:
            params["current_commit_hash"] = current_commit_hash
        return await self._mcp_call("memory_digest", params)

    async def search(
        self,
        query: str,
        *,
        limit: int = 20,
        offset: int | None = None,
        workspace: str | None = None,
        filter_: dict[str, Any] | None = None,
        include_archived: bool | None = None,
        min_score: float | None = None,
        tags: list[str] | None = None,
        memory_type: str | None = None,
        workspaces: list[str] | None = None,
        tier: str | None = None,
        include_transcripts: bool | None = None,
        strategy: str | None = None,
        explain: bool | None = None,
        skip_cache: bool | None = None,
        rerank: bool | None = None,
        rerank_strategy: str | None = None,
        policy_rerank: bool | None = None,
        policy_explain: bool | None = None,
        global_: bool | None = None,
    ) -> list[dict[str, Any]] | dict[str, Any]:
        """Hybrid search (BM25 + vector + fuzzy).

        Accepts the same ``filter_`` syntax as :meth:`list` for advanced
        metadata filtering on search results.

        Args:
            query: Search query.
            limit: Maximum results. Defaults to 20, the ``memory_search`` default.
            offset: Number of results to skip (pagination). Omitted when ``None``.
            workspace: Optional workspace filter.
            filter_: Advanced metadata filter.
            include_archived: Include archived memories. Omitted when ``None``, so the
                server default (excluded) applies.
            min_score: Minimum score (server default 0.1).
            tags: Filter by tags.
            memory_type: Filter by memory type.
            workspaces: Filter by several workspaces.
            tier: ``"permanent"`` or ``"daily"``.
            include_transcripts: Include transcript chunks (server default: excluded).
            strategy: ``"auto"``, ``"keyword"``, ``"keyword_only"``, ``"semantic"``,
                ``"semantic_only"`` or ``"hybrid"``.
            explain: Include match explanations. Changes the response shape (see
                Returns) and bypasses the result cache.
            skip_cache: Bypass the result cache for this request. Read by the
                server handler; servers whose ``memory_search`` schema does not
                list it honor it all the same.
            rerank: Rerank results (server default: true).
            rerank_strategy: ``"none"``, ``"heuristic"`` or ``"multi_signal"``.
            policy_rerank: Add the memory-policy rerank layer.
            policy_explain: Include policy score and reason; needs ``policy_rerank``.
            global_: Search all workspaces (sent as ``global``).

        All options from ``min_score`` on are omitted when ``None``.

        Returns:
            A list of hits (``memory``, ``score``, ``match_info``). With
            ``explain=True``, a dict ``{"results": [...], "reranked": bool,
            "strategy": str}`` instead.
        """
        params: dict[str, Any] = {"query": query, "limit": limit}
        if offset is not None:
            params["offset"] = offset
        if workspace is not None:
            params["workspace"] = workspace
        if filter_ is not None:
            params["filter"] = filter_
        optional: dict[str, Any] = {
            "include_archived": include_archived,
            "min_score": min_score,
            "tags": tags,
            "memory_type": memory_type,
            "workspaces": workspaces,
            "tier": tier,
            "include_transcripts": include_transcripts,
            "strategy": strategy,
            "explain": explain,
            "skip_cache": skip_cache,
            "rerank": rerank,
            "rerank_strategy": rerank_strategy,
            "policy_rerank": policy_rerank,
            "policy_explain": policy_explain,
            "global": global_,
        }
        params.update({key: value for key, value in optional.items() if value is not None})
        return await self._mcp_call("memory_search", params)

    async def memory_council(
        self,
        prompt: str,
        *,
        conversation_id: str | None = None,
        council_url: str | None = None,
        timeout_seconds: int | None = None,
        include_raw_stages: bool = True,
        persist: bool = False,
        workspace: str | None = None,
        memory_tags: list[str] | None = None,
    ) -> dict[str, Any]:
        """Run a prompt through llm-council and return the consolidated response.

        Useful when you want multi-agent consensus while keeping the result in Engram
        via ``persist=True``.
        """
        params: dict[str, Any] = {
            "prompt": prompt,
            "include_raw_stages": include_raw_stages,
            "persist": persist,
        }
        if conversation_id is not None:
            params["conversation_id"] = conversation_id
        if council_url is not None:
            params["council_url"] = council_url
        if timeout_seconds is not None:
            params["timeout_seconds"] = timeout_seconds
        if workspace is not None:
            params["workspace"] = workspace
        if memory_tags is not None:
            params["memory_tags"] = memory_tags
        return await self._mcp_call("memory_council", params)

    # -- Retrieval Excellence --

    async def cache_stats(self) -> dict[str, Any]:
        """Get embedding and search cache statistics."""
        return await self._mcp_call("memory_cache_stats", {})

    async def cache_clear(self, *, workspace: str | None = None) -> dict[str, Any]:
        """Clear the embedding and search cache."""
        params: dict[str, Any] = {}
        if workspace is not None:
            params["workspace"] = workspace
        return await self._mcp_call("memory_cache_clear", params)

    async def embedding_providers(self) -> dict[str, Any]:
        """List available embedding providers and their status."""
        return await self._mcp_call("memory_embedding_providers", {})

    async def embedding_migrate(
        self,
        *,
        from_provider: str | None = None,
        to_provider: str | None = None,
        target_model: str | None = None,
        dry_run: bool | None = None,
    ) -> dict[str, Any]:
        """Count memories an embedding migration would touch.

        Only ``dry_run=True`` is implemented server-side. When ``dry_run`` is
        omitted or ``False``, the server rejects the request and this method
        raises :class:`EngramError` without changing stored embeddings;
        re-embedding with the active model is available through
        ``memory_rebuild_embeddings``.
        """
        params: dict[str, Any] = {}
        resolved_target = target_model or to_provider
        if resolved_target is not None:
            params["target_model"] = resolved_target
        if dry_run is not None:
            params["dry_run"] = dry_run
        return await self._mcp_call("memory_embedding_migrate", params)

    async def explain_search(self, results: list[Any]) -> dict[str, Any]:
        """Explain why specific search results were returned."""
        return await self._mcp_call("memory_explain_search", {"results": results})

    async def feedback(
        self,
        query: str,
        memory_id: int,
        signal: str,
    ) -> dict[str, Any]:
        """Record relevance feedback for a search result to improve future retrieval."""
        return await self._mcp_call(
            "memory_feedback",
            {"query": query, "memory_id": memory_id, "signal": signal},
        )

    async def feedback_stats(self, *, workspace: str | None = None) -> dict[str, Any]:
        """Get aggregated feedback statistics."""
        params: dict[str, Any] = {}
        if workspace is not None:
            params["workspace"] = workspace
        return await self._mcp_call("memory_feedback_stats", params)

    # -- Federation --

    async def federation_add_peer(
        self,
        url: str = "",
        api_key: str = "",
        *,
        name: str | None = None,
        agent_id: str | None = None,
        capabilities: list[str] | None = None,
        display_name: str | None = None,
        metadata: dict[str, Any] | None = None,
        namespaces: list[str] | None = None,
    ) -> dict[str, Any]:
        """Deprecated: register an agent in the local agent registry.

        The server has no federation. This calls ``agent_register``, which
        creates or updates an agent record; it does not contact a remote
        instance. ``api_key`` is never sent. ``url`` is only used as the
        ``agent_id`` when ``agent_id`` and ``name`` are omitted.
        """
        warn_deprecated(
            "federation_add_peer() is deprecated: there is no federation; it only "
            "registers a local agent (agent_register)"
        )
        if url:
            warn_ignored(
                "federation_add_peer",
                "url",
                "no connection is made; it only stands in for a missing agent_id/name",
            )
        if api_key:
            warn_ignored("federation_add_peer", "api_key", "it is never sent to the server")
        resolved_id = agent_id or name or url or "default"
        params: dict[str, Any] = {"agent_id": resolved_id}
        resolved_name = display_name or name
        if resolved_name is not None:
            params["display_name"] = resolved_name
        if capabilities is not None:
            params["capabilities"] = capabilities
        if metadata is not None:
            params["metadata"] = metadata
        if namespaces is not None:
            params["namespaces"] = namespaces
        return await self._mcp_call("agent_register", params)

    async def federation_remove_peer(
        self,
        peer_id: str = "default",
        *,
        agent_id: str | None = None,
    ) -> dict[str, Any]:
        """Deprecated: deactivate an agent in the local agent registry.

        Calls ``agent_deregister`` (soft delete: status becomes ``inactive``).
        """
        warn_deprecated(
            "federation_remove_peer() is deprecated: there is no federation; it only "
            "deactivates a local agent (agent_deregister)"
        )
        return await self._mcp_call(
            "agent_deregister",
            {"agent_id": agent_id or peer_id or "default"},
        )

    async def federation_list_peers(self) -> dict[str, Any]:
        """Deprecated: list the agents in the local agent registry (``agent_list``)."""
        warn_deprecated(
            "federation_list_peers() is deprecated: there is no federation; it only "
            "lists local agents (agent_list)"
        )
        return await self._mcp_call("agent_list", {})

    async def federation_search(
        self,
        query: str = "default",
        *,
        limit: int | None = None,
        scope_path: str | None = None,
    ) -> dict[str, Any]:
        """Deprecated: substring search within a local scope (``scope_search``).

        No peer is queried. Matches memories in ``scope_path`` (default
        ``"global"``) and its ancestor scopes, and returns ``scope_path``,
        ``query``, ``memory_ids`` and ``count``. ``limit`` bounds the number of returned IDs.
        """
        warn_deprecated(
            "federation_search() is deprecated: no peer is queried; it only runs a "
            "local substring search by scope (scope_search)"
        )
        params: dict[str, Any] = {"query": query or "default", "scope_path": scope_path or "global"}
        if limit is not None:
            params["limit"] = limit
        return await self._mcp_call("scope_search", params)

    async def federation_share(
        self,
        memory_id: int = 1,
        peer_id: str = "default",
        *,
        from_agent: str = "default",
        to_agent: str | None = None,
        message: str | None = None,
    ) -> dict[str, Any]:
        """Deprecated: share a memory with another local agent (``memory_share``).

        Records a share that the recipient can poll; nothing leaves the server.
        """
        warn_deprecated(
            "federation_share() is deprecated: there is no federation; it only shares "
            "a memory between local agents (memory_share)"
        )
        params: dict[str, Any] = {
            "memory_id": memory_id,
            "from_agent": from_agent,
            "to_agent": to_agent or peer_id or "default",
        }
        if message is not None:
            params["message"] = message
        return await self._mcp_call("memory_share", params)

    async def federation_sync_status(self) -> dict[str, Any]:
        """Deprecated: get the cloud sync status (``memory_sync_status``).

        Reports nothing about peers.
        """
        warn_deprecated(
            "federation_sync_status() is deprecated: there is no federation; it only "
            "reports cloud sync status (memory_sync_status)"
        )
        return await self._mcp_call("memory_sync_status", {})
