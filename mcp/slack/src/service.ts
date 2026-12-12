import { chmodSync, unlinkSync } from "node:fs";
import { join } from "node:path";
import { WebStandardStreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/webStandardStreamableHttp.js";
import { isInitializeRequest } from "@modelcontextprotocol/sdk/types.js";
import { isNewer, parseVersion } from "../lib/jiyuuMcpInfo.ts";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";
import { createSlackServer } from "../lib/server-factory.ts";
import { startSlackRuntime } from "../lib/server-runtime.ts";
import {
  acquireLock, CLIENT_VERSION_HEADER, serviceDirectory, servicePaths, socketListening, socketMetadata,
} from "../lib/service-paths.ts";

const SESSION_IDLE_MS = 30 * 60_000;
const signals = ["SIGTERM", "SIGINT", "SIGHUP"] as const;

type Session = {
  transport: WebStandardStreamableHTTPServerTransport;
  active: number;
  touched: number;
};

export async function runService() {
  const paths = servicePaths();
  serviceDirectory(paths.run);
  const conflict = "Slack MCP service is already running or starting";
  const release = await acquireLock(join(paths.run, "serve.lock"), performance.now(), conflict);
  let stopRuntime: (() => void) | undefined;
  let listener: Bun.Server<undefined> | undefined;
  let socket: ReturnType<typeof socketMetadata>;
  let draining = false;
  let active = 0;
  const sessions = new Map<string, Session>();
  const stopped = Promise.withResolvers<void>();
  const idle = setInterval(() => {
    for (const session of sessions.values()) {
      if (session.active === 0 && performance.now() - session.touched >= SESSION_IDLE_MS) {
        void session.transport.close();
      }
    }
  }, SESSION_IDLE_MS).unref();

  function finishDrain() {
    if (draining && active === 0) stopped.resolve();
  }

  function drain() {
    draining = true;
    finishDrain();
  }

  for (const signal of signals) process.on(signal, drain);
  try {
    if (await socketListening(paths.socket)) throw new Error(conflict);
    if (socketMetadata(paths.socket)) unlinkSync(paths.socket);
    stopRuntime = await startSlackRuntime();
    if (draining) return;
    // Apply the private mode at bind time, before another client can see the socket.
    const mode = process.umask(0o177);
    try {
      listener = Bun.serve({
        unix: paths.socket,
        async fetch(request, http) {
          if (request.headers.get("host") !== "localhost" || request.headers.has("origin")) {
            return new Response(null, { status: 403 });
          }
          const path = new URL(request.url).pathname;
          if (path === "/health" && request.method === "GET") {
            return Response.json({ version: RELEASE_VERSION, pid: process.pid, draining });
          }
          if (path === "/drain" && request.method === "POST") {
            const version = request.headers.get(CLIENT_VERSION_HEADER);
            if (!version || !isNewer(version, RELEASE_VERSION)) {
              return new Response(null, { status: 409 });
            }
            drain();
            return new Response(null, { status: 202 });
          }
          if (path !== "/mcp") return new Response(null, { status: 404 });
          // Slack uses request/response tools and has no server-initiated messages.
          if (request.method === "GET") return new Response(null, { status: 405 });
          if (draining) return new Response(null, { status: 503 });

          // Slack can back off after rate limits, so let the HTTP request finish.
          http.timeout(request, 0);
          active++;
          let session: Session | undefined;
          try {
            const id = request.headers.get("mcp-session-id");
            if (id !== null) {
              session = sessions.get(id);
              if (!session) return new Response(null, { status: 404 });
              session.active++;
              if (request.method === "DELETE" && session.active > 1) {
                return new Response(null, { status: 409 });
              }
              return await session.transport.handleRequest(request);
            }

            if (request.method !== "POST") return new Response(null, { status: 405 });
            const message: unknown = await request.json().catch(() => undefined);
            if (!isInitializeRequest(message)) return new Response(null, { status: 400 });

            const version = request.headers.get(CLIENT_VERSION_HEADER);
            const server = createSlackServer({
              socketPath: paths.socket,
              clientVersion: version && parseVersion(version) ? version : null,
            });
            const transport = new WebStandardStreamableHTTPServerTransport({
              sessionIdGenerator: () => crypto.randomUUID(),
              enableJsonResponse: true,
              onsessioninitialized: (id) => {
                sessions.set(id, { transport, active: 0, touched: performance.now() });
              },
            });
            await server.connect(transport);
            const sdkClose = transport.onclose;
            transport.onclose = () => {
              if (transport.sessionId) sessions.delete(transport.sessionId);
              sdkClose?.();
            };
            const response = await transport.handleRequest(request, { parsedBody: message });
            if (!response.ok || !transport.sessionId) await transport.close();
            return response;
          } finally {
            if (session) {
              session.active--;
              session.touched = performance.now();
            }
            active--;
            finishDrain();
          }
        },
      });
    } finally {
      process.umask(mode);
    }
    socket = socketMetadata(paths.socket);
    chmodSync(paths.socket, 0o600);
    console.error(`Slack MCP service v${RELEASE_VERSION} listening at ${paths.socket}`);
    await stopped.promise;
  } finally {
    clearInterval(idle);
    stopRuntime?.();
    await Promise.all([...sessions.values()].map(({ transport }) => transport.close()));
    await listener?.stop();
    try {
      const current = socket && socketMetadata(paths.socket);
      if (socket && current?.ino === socket.ino && current.dev === socket.dev) unlinkSync(paths.socket);
    } finally {
      for (const signal of signals) process.off(signal, drain);
      release();
    }
  }
}
