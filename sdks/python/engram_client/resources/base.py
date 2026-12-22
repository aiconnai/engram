"""Base resource mixin."""

from __future__ import annotations

import warnings
from typing import Any


def warn_deprecated(message: str) -> None:
    """Emit a ``DeprecationWarning`` attributed to whoever called the SDK method.

    Call it directly from the body of the public method: ``stacklevel=3`` skips
    this helper and the method itself, so the warning points at the ``await``.
    """
    warnings.warn(message, DeprecationWarning, stacklevel=3)


def warn_ignored(method: str, option: str, reason: str) -> None:
    """Warn that an accepted option has no effect.

    Only names go into the message, never the value, which may be a secret.
    """
    warnings.warn(
        f"{method}(): '{option}' is deprecated and has no effect: {reason}",
        DeprecationWarning,
        stacklevel=3,
    )


class ResourceMixin:
    """Base mixin providing protocol signature for MCP tool invocation."""

    async def _mcp_call(
        self, method: str, params: dict[str, Any] | None = None
    ) -> Any:
        raise NotImplementedError

    async def _rpc_call(
        self, method: str, params: dict[str, Any] | None = None
    ) -> Any:
        raise NotImplementedError
