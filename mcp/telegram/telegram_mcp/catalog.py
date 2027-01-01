"""List the public tools, for docs and site manifests.

Listing tools needs no login and never connects to Telegram.
"""

from mcp.types import Tool


async def list_tools() -> list[Tool]:
    """Return the public tools."""
    from telegram_mcp import tools  # noqa: F401  (registers the tools)
    from telegram_mcp.runtime import mcp

    return await mcp.list_tools()


__all__ = ["list_tools"]
