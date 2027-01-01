"""The public tool catalog lists grouped tools with its hints."""

import asyncio

from telegram_mcp import catalog, runtime


def test_catalog_hides_legacy_names():
    listed = asyncio.run(catalog.list_tools())
    registered = runtime.mcp._tool_manager.list_tools()
    assert len(listed) == 20
    assert "get_history" in {tool.name for tool in registered}
    assert {tool.name for tool in registered} & {tool.name for tool in listed} == {"mcp_info"}
    assert "mcp_info" in {tool.name for tool in listed}


def test_catalog_tools_carry_titles_and_schemas():
    for tool in asyncio.run(catalog.list_tools()):
        assert tool.annotations is not None, tool.name
        assert tool.annotations.title, tool.name
        assert tool.inputSchema.get("type") == "object", tool.name


def test_legacy_cache_survives_listing_and_cold_calls():
    from mcp.types import ListToolsRequest, ListToolsResult

    async def check():
        server = runtime.mcp._mcp_server
        server._tool_cache.clear()
        definition = await server._get_cached_tool_definition("get_history")
        assert definition and definition.name == "get_history"
        result = await server.request_handlers[ListToolsRequest](
            ListToolsRequest(method="tools/list")
        )
        assert isinstance(result.root, ListToolsResult) and len(result.root.tools) == 20
        cached = server._tool_cache["get_history"]
        assert await server._get_cached_tool_definition("get_history") is cached

    asyncio.run(check())


def test_repeated_discovery_reuses_both_catalogs_after_broker_setup(monkeypatch):
    from mcp.types import ListToolsRequest, ListToolsResult
    from telegram_mcp import runner, routes

    async def check():
        app = runtime.TelegramMCP("fixture")
        server = app._mcp_server
        server.list_tools()(app._catalog)

        def example() -> None:
            pass

        app.add_tool(example, name="create_group")
        app.add_tool(example, name="get_history")
        runner._configure_broker_tools(app)
        await app.prepare_catalog()
        assert "create_group" not in server._tool_cache
        legacy = server._tool_cache["get_history"]
        public = server._tool_cache["message_read"]

        def unexpected(*args):
            raise AssertionError("Discovery rebuilt the catalog")

        monkeypatch.setattr(routes.Group, "definition", unexpected)
        monkeypatch.setattr(app._tool_manager, "list_tools", unexpected)
        for _ in range(3):
            result = await server.request_handlers[ListToolsRequest](
                ListToolsRequest(method="tools/list")
            )
            assert isinstance(result.root, ListToolsResult)
            assert len(result.root.tools) == 20
            assert server._tool_cache["get_history"] is legacy
            assert server._tool_cache["message_read"] is public
            assert "create_group" not in server._tool_cache

    asyncio.run(check())
