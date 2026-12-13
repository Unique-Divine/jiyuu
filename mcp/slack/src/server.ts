#!/usr/bin/env bun
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";
import { createSlackServer, SERVER_NAME } from "../lib/server-factory.ts";
import { startSlackRuntime } from "../lib/server-runtime.ts";

export { callTool, mcpInfo } from "../lib/server-factory.ts";

export async function runStandalone() {
  const stopRuntime = await startSlackRuntime();
  // Explicit shutdown path prevents the zombie-process pileup we were seeing
  // when Claude Code or another MCP client disconnected without signalling.
  // StdioServerTransport doesn't exit the event loop on its own when stdin EOFs.
  let shuttingDown = false;
  const shutdown = (reason: string) => {
    if (shuttingDown) return;
    shuttingDown = true;
    stopRuntime();
    console.error(`slack-mcp-server exiting: ${reason}`);
    process.exit(0);
  };
  process.on("SIGTERM", () => shutdown("SIGTERM"));
  process.on("SIGINT", () => shutdown("SIGINT"));
  process.on("SIGHUP", () => shutdown("SIGHUP"));
  process.stdin.on("end", () => shutdown("stdin end (MCP client disconnected)"));
  process.stdin.on("error", (err) => shutdown(`stdin error: ${err?.message || err}`));

  // Start server
  const transport = new StdioServerTransport();
  await createSlackServer().connect(transport);
  console.error(`${SERVER_NAME} v${RELEASE_VERSION} running`);
}

if (import.meta.main) {
  await runStandalone().catch(() => {
    console.error("Slack MCP standalone startup failed");
    process.exitCode = 1;
  });
}

// Smithery uses this entry point to scan capabilities.
export function createSandboxServer() {
  return createSlackServer();
}
