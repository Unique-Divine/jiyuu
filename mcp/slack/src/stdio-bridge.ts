import { StreamableHTTPClientTransport, StreamableHTTPError } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import {
  type InitializeRequest, type InitializedNotification, type JSONRPCMessage, type RequestId,
  InitializeResultSchema, isInitializeRequest, isInitializedNotification, isJSONRPCRequest, isJSONRPCResultResponse,
} from "@modelcontextprotocol/sdk/types.js";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";
import { connectOrStart, socketDisappeared } from "../lib/service-launch.ts";
import { CLIENT_VERSION_HEADER, errorCode, SERVICE_URL, servicePaths, socketMetadata } from "../lib/service-paths.ts";

const MCP_URL = new URL("/mcp", SERVICE_URL);

function safeToResend(error: unknown) {
  return error instanceof StreamableHTTPError
    ? error.code === 404 || error.code === 503
    : errorCode(error) === "ECONNREFUSED" || errorCode(error) === "ENOENT";
}

export async function runBridge() {
  const paths = servicePaths();
  const stdio = new StdioServerTransport();
  let initialize: (InitializeRequest & { jsonrpc: "2.0"; id: RequestId }) | undefined;
  let initialized: (InitializedNotification & { jsonrpc: "2.0" }) | undefined;
  let connection: ReturnType<typeof connect> | undefined;
  let handshake = Promise.resolve();
  let stopping = false;

  async function connect() {
    if (!initialize) throw new Error("Slack MCP requires an initialize request");
    await connectOrStart(paths);
    const transport = new StreamableHTTPClientTransport(MCP_URL, {
      requestInit: { headers: { [CLIENT_VERSION_HEADER]: RELEASE_VERSION } },
      fetch: async (input, init) => {
        const info = socketMetadata(paths.socket);
        if (!info) throw Object.assign(new Error("Slack MCP socket disappeared"), { code: "ENOENT" });
        if ((info.mode & 0o777) !== 0o600) throw new Error("Slack MCP socket must have mode 0600");
        const signal = init?.method === "DELETE" ? AbortSignal.timeout(500) : init?.signal;
        return fetch(input, { ...init, unix: paths.socket, redirect: "error", signal });
      },
    });

    let response: JSONRPCMessage | undefined;
    transport.onmessage = (message) => { response = message; };
    try {
      await transport.start();
      await transport.send(initialize);
      if (!response || !isJSONRPCResultResponse(response)) {
        throw new Error("Slack MCP service rejected initialization");
      }
      const result = InitializeResultSchema.parse(response.result);
      transport.setProtocolVersion(result.protocolVersion);
      if (initialized) await transport.send(initialized);
      transport.onmessage = (message) => { void stdio.send(message); };
      return { transport, response };
    } catch (error) {
      await transport.close();
      if (safeToResend(error) || socketDisappeared(error)) {
        throw new Error(`Slack MCP connection lost during initialization. See ${paths.log} or journalctl --user -u slack-mcp.service`);
      }
      throw error;
    }
  }

  function getConnection() {
    if (!connection) {
      const pending = connect();
      connection = pending;
      void pending.catch(() => {
        if (connection === pending) connection = undefined;
      });
    }
    return connection;
  }

  async function relay(message: JSONRPCMessage) {
    const pending = getConnection();
    const { transport } = await pending;
    try {
      await transport.send(message);
    } catch (error) {
      const retry = safeToResend(error);
      if (retry || socketDisappeared(error)) {
        if (connection === pending) connection = undefined;
      }
      // A reset after dispatch can hide a successful Slack write.
      if (!retry) {
        throw new Error("Slack MCP lost the response. Check the outcome before retrying.");
      }
      const replacement = await getConnection();
      if (!isInitializedNotification(message)) {
        try {
          await replacement.transport.send(message);
        } catch {
          throw new Error("Slack MCP could not relay the request after reconnecting. Check the outcome before retrying.");
        }
      }
    }
  }

  async function report(message: JSONRPCMessage, error: unknown) {
    if (!isJSONRPCRequest(message)) return;
    const text = error instanceof Error && error.message.startsWith("Slack MCP")
      ? error.message
      : "Slack MCP could not connect or relay the request. Check the service log.";
    await stdio.send({ jsonrpc: "2.0", id: message.id, error: { code: -32000, message: text } });
  }

  async function shutdown(code: number) {
    if (stopping) return;
    stopping = true;
    await stdio.close();
    if (!code && connection) {
      await Promise.race([
        connection.then(async ({ transport }) => {
          await transport.terminateSession().catch(() => {});
          await transport.close();
        }).catch(() => {}),
        Bun.sleep(600),
      ]);
    }
    process.exit(code);
  }

  stdio.onmessage = (message) => {
    if (!initialize && isJSONRPCRequest(message) && isInitializeRequest(message)) {
      initialize = message;
      handshake = getConnection().then(({ response }) => stdio.send(response)).catch(async (error) => {
        const detail = error instanceof Error && error.message.startsWith("Slack MCP")
          ? error.message
          : `Slack MCP initialization failed. See ${paths.log} or journalctl --user -u slack-mcp.service`;
        console.error(detail);
        await report(message, new Error(detail));
        await shutdown(1);
      });
    } else if (isInitializedNotification(message) && initialize) {
      initialized = message;
      handshake = handshake.then(() => relay(message)).catch(() => {});
    } else {
      void handshake.then(() => relay(message)).catch(error => report(message, error));
    }
  };

  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"] as const) {
    process.on(signal, () => { void shutdown(0); });
  }
  process.stdin.on("end", () => { void shutdown(0); });
  process.stdin.on("error", () => { void shutdown(1); });
  process.stdout.on("error", () => { void shutdown(1); });
  await stdio.start();
}
