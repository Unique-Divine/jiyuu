import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { fileURLToPath } from "node:url";
import {
  type CallToolRequest,
  type CallToolResult,
  CallToolRequestSchema,
  ListToolsRequestSchema,
  ListPromptsRequestSchema,
  GetPromptRequestSchema,
  ListResourcesRequestSchema,
  ReadResourceRequestSchema,
} from "@modelcontextprotocol/sdk/types.js";

import { credentialStatus, SlackCredentialReadError } from "./encrypted-credentials.ts";
import { SlackCredentialsMissing } from "./slack-client.ts";
import { slackRequestSignal } from "./slack-request.ts";
import { PUBLIC_METADATA, RELEASE_VERSION } from "./public-metadata.ts";
import { TOOLS } from "./tools.ts";
import { ADMIN_DELETE_TOOL, handleAdminDeleteMessage } from "./admin-delete.ts";
import {
  lookupTool,
  type ToolContext,
  SlackToolInputError,
  handleHealthCheck,
  handleListConversations,
} from "./handlers.ts";
import { invalidArgument, messageWriteError, missingCredentialsResult } from "./message-ownership.ts";
import { isAuthDeath, lifeboatResponse } from "./lifeboat.ts";
import {
  checkForUpdate,
  JiyuuMcpInfo,
  MCP_INFO_INSTRUCTIONS,
  MCP_INFO_TOOL,
  OPT_OUT_ENV,
  withUpdateNotice,
} from "./jiyuuMcpInfo.ts";

// Package info
export const SERVER_NAME = "slack-mcp-server";
const SERVER_VERSION = RELEASE_VERSION;

// MCP Prompts - predefined prompt templates for common Slack operations
const PROMPTS = [
  {
    name: "search-recent",
    description: "Search workspace for messages from the past week",
    arguments: [
      {
        name: "query",
        description: "Search terms to look for",
        required: true
      }
    ]
  },
  {
    name: "summarize-channel",
    description: "Get recent activity from a channel for summarization",
    arguments: [
      {
        name: "channel_id",
        description: "Channel ID to summarize",
        required: true
      },
      {
        name: "days",
        description: "Number of days to look back (default 7)",
        required: false
      }
    ]
  },
  {
    name: "find-messages-from",
    description: "Find all messages from a specific user",
    arguments: [
      {
        name: "username",
        description: "Username or display name to search for",
        required: true
      }
    ]
  }
];

// MCP Resources - data sources the server provides
const RESOURCES = [
  {
    uri: "slack://workspace/info",
    name: "Workspace Info",
    description: "Current workspace name, team, and authenticated user",
    mimeType: "application/json"
  },
  {
    uri: "slack://conversations/list",
    name: "Conversations",
    description: "List of available channels and DMs",
    mimeType: "application/json"
  }
];

type LocalSession = {
  mode: "service" | "standalone";
  socketPath: string | null;
  servicePid: number | null;
  serviceVersion: string | null;
  clientVersion: string | null;
};

const packageRoot = fileURLToPath(new URL("..", import.meta.url));
let updateCheck: ReturnType<typeof checkForUpdate> | undefined;

type ServiceSessionInfo = {
  socketPath: string;
  clientVersion: string | null;
  clientEditAge?: number;
  clientUpdateOptOut?: boolean;
  clientNoUpsell?: boolean;
  newerServiceVersion?: string;
  requestSignal?: (id: string | number) => AbortSignal | undefined;
};

async function probeCredentialStatus(): Promise<ReturnType<typeof credentialStatus>> {
  try {
    const script = fileURLToPath(new URL("./credential-status-probe.ts", import.meta.url));
    const child = Bun.spawn([process.execPath, "--no-env-file", script], {
      stdout: "pipe", stderr: "ignore", timeout: 30_000,
    });
    const [code, report] = await Promise.all([child.exited, new Response(child.stdout).json()]);
    if (code === 0) return report as ReturnType<typeof credentialStatus>;
  } catch {
    // The helper and its diagnostics stay off the service event loop.
  }
  return { source: "encrypted", available: false, error: "Could not check the encrypted Slack profile." };
}

class SlackMcpInfo extends JiyuuMcpInfo {
  constructor(private readonly session?: ServiceSessionInfo) {
    const connection: LocalSession = {
      mode: session ? "service" : "standalone",
      socketPath: session?.socketPath ?? null,
      servicePid: session ? process.pid : null,
      serviceVersion: session ? SERVER_VERSION : null,
      clientVersion: session ? session.clientVersion : SERVER_VERSION,
    };
    super("slack", packageRoot, ["SLACK_"], {
      details: () => ({ ...connection, newerServiceVersion: session?.newerServiceVersion }),
      startup: () => session?.clientUpdateOptOut
        ? Promise.resolve(null)
        : updateCheck ??= checkForUpdate(PUBLIC_METADATA.packageName, SERVER_VERSION),
    });
  }

  override async callTool(env = process.env) {
    const [report, credentials] = await Promise.all([
      super.callTool(this.session?.clientUpdateOptOut ? { ...env, [OPT_OUT_ENV]: "1" } : env),
      this.session ? probeCredentialStatus() : credentialStatus(),
    ]);
    const text = JSON.stringify({
      ...JSON.parse(report.content[0].text),
      credentials: credentials.available ? credentials : {
        ...credentials,
        status: credentials.error ? "unreadable" : "missing",
        next_action: credentials.error ? SlackCredentialReadError.nextAction :
          "Run slack-mcp --setup or slack-mcp --migrate from the launcher with the existing Slack credentials.",
      },
    }, null, 2);
    return { content: [{ type: "text" as const, text }] };
  }
}

export const mcpInfo = new SlackMcpInfo();

/**
 * Run one tool call. The first successful result after the background update
 * check finds a newer release carries a one-line notice.
 */
export async function callTool(request: Pick<CallToolRequest, "params">, info: JiyuuMcpInfo = mcpInfo, context?: ToolContext): Promise<CallToolResult> {
  const result = request.params.name === MCP_INFO_TOOL.name
    ? await info.callTool()
    : await dispatchTool(request, context);
  return withUpdateNotice(result, info.notifier);
}

async function dispatchTool(request: Pick<CallToolRequest, "params">, context?: ToolContext): Promise<CallToolResult> {
  const { name, arguments: args } = request.params;

  try {
    // Shared dispatch map (lib/handlers.ts) keeps this transport in lockstep
    // with the HTTP server and the advertised TOOLS list.
    const handler = name === ADMIN_DELETE_TOOL.name
      ? handleAdminDeleteMessage
      : lookupTool(name);
    if (!handler) {
      return {
        content: [{
          type: "text",
          text: JSON.stringify({
            status: "error",
            code: "unknown_tool",
            message: `Unknown tool: ${name}`,
            next_action: "Use tools/list to discover available tools."
          }, null, 2)
        }],
        isError: true
      };
    }
    return await handler(args, context);
  } catch (error) {
    // OAuth Lifeboat: dead session token → recovery guidance, not a raw error.
    if (error instanceof SlackCredentialsMissing) return missingCredentialsResult();
    if (error instanceof SlackCredentialReadError) {
      return messageWriteError("credentials_unreadable", {}, {
        message: error.message, next_action: SlackCredentialReadError.nextAction,
      });
    }
    if (error instanceof SlackToolInputError) {
      return invalidArgument(error.field, error.message);
    }
    if (isAuthDeath(error)) {
      return lifeboatResponse(error, context?.lifeboat);
    }
    return {
      content: [{
        type: "text",
        text: JSON.stringify({
          status: "error",
          code: "tool_call_failed",
          message: error instanceof Error ? error.message : String(error),
          next_action: "Retry the call and include full arguments."
        }, null, 2)
      }],
      isError: true
    };
  }
}

export function createSlackServer(session?: ServiceSessionInfo) {
  const info = new SlackMcpInfo(session);
  const context: ToolContext = {
    ownershipCache: new Map(),
    clientEditAge: session?.clientEditAge,
    lifeboat: session && { lastLongFormAt: 0, noUpsell: session.clientNoUpsell },
  };
  const server = new Server(
    { name: SERVER_NAME, version: SERVER_VERSION },
    {
      capabilities: { tools: session ? { listChanged: true } : {}, prompts: {}, resources: {} },
      instructions: MCP_INFO_INSTRUCTIONS,
    }
  );

  // Register tool list handler
  server.setRequestHandler(ListToolsRequestSchema, async () => ({
    tools: [...TOOLS, ADMIN_DELETE_TOOL, MCP_INFO_TOOL]
  }));

  // Register prompts handlers
  server.setRequestHandler(ListPromptsRequestSchema, async () => ({
    prompts: PROMPTS
  }));

  server.setRequestHandler(GetPromptRequestSchema, async (request) => {
    const { name, arguments: args } = request.params;

    switch (name) {
      case "search-recent": {
        const query = args?.query || "";
        const oneWeekAgo = Math.floor(Date.now() / 1000) - (7 * 24 * 60 * 60);
        return {
          messages: [
            {
              role: "user",
              content: {
                type: "text",
                text: `Search Slack for "${query}" from the past week. Use the slack_search_messages tool with query: "${query} after:${new Date(oneWeekAgo * 1000).toISOString().split('T')[0]}"`
              }
            }
          ]
        };
      }
      case "summarize-channel": {
        const channelId = args?.channel_id || "";
        const days = parseInt(args?.days ?? "", 10) || 7;
        const since = Math.floor(Date.now() / 1000) - (days * 24 * 60 * 60);
        return {
          messages: [
            {
              role: "user",
              content: {
                type: "text",
                text: `Get the last ${days} days of messages from channel ${channelId} and provide a summary. Use slack_conversations_history with channel_id: "${channelId}" and oldest: "${since}"`
              }
            }
          ]
        };
      }
      case "find-messages-from": {
        const username = args?.username || "";
        return {
          messages: [
            {
              role: "user",
              content: {
                type: "text",
                text: `Find messages from ${username}. Use slack_search_messages with query: "from:@${username}"`
              }
            }
          ]
        };
      }
      default:
        throw new Error(`Unknown prompt: ${name}`);
    }
  });

  // Register resources handlers
  server.setRequestHandler(ListResourcesRequestSchema, async () => ({
    resources: RESOURCES
  }));

  server.setRequestHandler(ReadResourceRequestSchema, async (request) => {
    const { uri } = request.params;

    switch (uri) {
      case "slack://workspace/info": {
        const result = await handleHealthCheck(undefined, context);
        return {
          contents: [
            {
              uri,
              mimeType: "application/json",
              text: result.content[0]?.type === "text" ? result.content[0].text : "{}"
            }
          ]
        };
      }
      case "slack://conversations/list": {
        const result = await handleListConversations({ types: "im,mpim,public_channel,private_channel", limit: 50 });
        return {
          contents: [
            {
              uri,
              mimeType: "application/json",
              text: result.content[0]?.type === "text" ? result.content[0].text : "{}"
            }
          ]
        };
      }
      default:
        throw new Error(`Unknown resource: ${uri}`);
    }
  });

  server.setRequestHandler(CallToolRequestSchema, (request, { requestId, signal }) => {
    info.notifier.start();
    return slackRequestSignal.run(session?.requestSignal?.(requestId) ?? signal, () => callTool(request, info, context));
  });
  return server;
}
