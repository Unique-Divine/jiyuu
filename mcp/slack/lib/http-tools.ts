import { SlackCredentialsMissing } from "./slack-client.ts";
/**
 * Tool Surface for the HTTP Transport
 *
 * The stdio server runs inside a local client such as Claude Code, which asks
 * the user before each call to a tool it hasn't been told to allow. HTTP
 * clients of src/server-http.ts may never prompt. So over HTTP the _unsafe
 * tools, which skip the edit and delete age window, are neither listed nor
 * dispatched unless the operator sets SLACK_MCP_ENABLE_UNSAFE_TOOLS=true.
 */

import { TOOLS } from "./tools.ts";
import type { CallToolRequest, CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { lookupTool, SlackToolInputError } from "./handlers.ts";
import { invalidArgument, missingCredentialsResult } from "./message-ownership.ts";
import { isAuthDeath, lifeboatResponse } from "./lifeboat.ts";

export const UNSAFE_TOOLS_ENV = "SLACK_MCP_ENABLE_UNSAFE_TOOLS";

export function isUnsafeTool(name: unknown) {
  return typeof name === "string" && name.endsWith("_unsafe");
}

export function unsafeToolsEnabled(env = process.env) {
  return env[UNSAFE_TOOLS_ENV] === "true";
}

function errorResult(code: string, message: string, nextAction: string): CallToolResult {
  return {
    content: [{
      type: "text",
      text: JSON.stringify({
        status: "error",
        code,
        message,
        next_action: nextAction
      }, null, 2)
    }],
    isError: true
  };
}

/**
 * List and call handlers for the HTTP transport. `env` is read once, when the
 * handlers are built.
 */
export function createHttpToolHandlers(env = process.env) {
  const allowUnsafe = unsafeToolsEnabled(env);
  const available = (name: string) => name !== "slack_upload_file" && (allowUnsafe || !isUnsafeTool(name));
  const tools = TOOLS.filter(t => available(t.name));

  async function listTools() {
    return { tools };
  }

  async function callTool(request: Pick<CallToolRequest, "params">): Promise<CallToolResult> {
    const { name, arguments: args } = request.params;

    try {
      // Shared dispatch map keeps this transport in lockstep with the stdio
      // server and the advertised TOOLS list.
      const handler = lookupTool(name);
      if (!handler || !available(name)) {
        return errorResult(
          "unknown_tool",
          `Unknown tool: ${name}`,
          "Call tools/list to inspect available tool names."
        );
      }
      return await handler(args);
    } catch (error) {
      // OAuth Lifeboat: dead session token → recovery guidance, not a raw error.
      if (error instanceof SlackCredentialsMissing) return missingCredentialsResult();
    if (error instanceof SlackToolInputError) {
      return invalidArgument(error.field, error.message);
    }
    if (isAuthDeath(error)) {
        return lifeboatResponse(error);
      }
      return errorResult(
        "tool_call_failed",
        error instanceof Error ? error.message : String(error),
        "Retry with validated input payload."
      );
    }
  }

  return { listTools, callTool };
}
