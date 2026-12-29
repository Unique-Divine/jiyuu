import { chmodSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { WebStandardStreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/webStandardStreamableHttp.js";
import { isInitializeRequest, isJSONRPCRequest, JSONRPCMessageSchema, SUPPORTED_PROTOCOL_VERSIONS } from "@modelcontextprotocol/sdk/types.js";
import { EDIT_AGE_HEADER, parseEditAge } from "../lib/edit-age.ts";
import { ServiceSession } from "../lib/service-session.ts";
import { isNewer, parseVersion } from "../lib/jiyuuMcpInfo.ts";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";
import { createSlackServer } from "../lib/server-factory.ts";
import { startSlackRuntime } from "../lib/server-runtime.ts";
import {
  acquireLock, CLIENT_NO_UPSELL_HEADER, CLIENT_UPDATE_OPT_OUT_HEADER, CLIENT_VERSION_HEADER, recordedServiceVersion, serviceDirectory, servicePaths, socketListening, socketMetadata,
} from "../lib/service-paths.ts";

const DRAIN_TIMEOUT_MS = 30_000;
const SESSION_IDLE_MS = 30 * 60_000;
const signals = ["SIGTERM", "SIGINT", "SIGHUP"] as const;

function rememberVersion(path: string) {
  const previous = recordedServiceVersion(path);
  if (previous && isNewer(previous, RELEASE_VERSION)) return previous;
  if (previous === RELEASE_VERSION) return;
  const temporary = `${path}.${crypto.randomUUID()}`;
  try {
    writeFileSync(temporary, RELEASE_VERSION + "\n", { flag: "wx", mode: 0o600 });
    renameSync(temporary, path);
  } catch {
    console.error("Slack MCP could not record the service version.");
  } finally {
    try { rmSync(temporary, { force: true }); } catch {}
  }
}

export async function runService({ drainTimeoutMs = DRAIN_TIMEOUT_MS, sessionIdleMs = SESSION_IDLE_MS } = {}) {
  const paths = servicePaths();
  const invocationId = process.env.INVOCATION_ID;
  serviceDirectory(paths.run);
  const conflict = "Slack MCP service is already running or starting";
  const release = await acquireLock(join(paths.run, "serve.lock"), performance.now(), conflict);
  let stopRuntime: (() => void) | undefined;
  let newerServiceVersion: string | undefined;
  let listener: Bun.Server<undefined> | undefined;
  let socket: ReturnType<typeof socketMetadata>;
  let drainTimer: ReturnType<typeof setTimeout> | undefined;
  let draining = false;
  let drainTimedOut = false;
  let shuttingDown = false;
  let forceClose = false;
  let active = 0;
  const sessions = new Map<string, ServiceSession>();
  const stopped = Promise.withResolvers<void>();
  const idle = setInterval(() => {
    for (const session of sessions.values()) {
      if (session.active === 0 && performance.now() - session.touched >= sessionIdleMs) {
        void session.transport.close();
      }
    }
  }, sessionIdleMs).unref();

  function finishDrain() {
    if (active === 0) {
      drainTimedOut = false;
      if (draining) stopped.resolve();
    }
  }

  function track(completion: Promise<Response>) {
    active++;
    function finished() {
      active--;
      finishDrain();
    }
    void completion.then(finished, finished);
  }

  function drain() {
    if (draining) return;
    draining = true;
    finishDrain();
    drainTimer = setTimeout(() => {
      if (shuttingDown) {
        forceClose = true;
        stopped.resolve();
      } else {
        // Leave the service available if the upgrade would interrupt a write.
        drainTimedOut = true;
        draining = false;
      }
    }, drainTimeoutMs).unref();
  }

  function shutdown() {
    shuttingDown = true;
    drain();
  }

  for (const signal of signals) process.on(signal, shutdown);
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
            return Response.json({ version: RELEASE_VERSION, pid: process.pid, draining, drainTimedOut, invocationId });
          }
          if (path === "/drain" && request.method === "POST") {
            const version = request.headers.get(CLIENT_VERSION_HEADER);
            if (!version || !isNewer(version, RELEASE_VERSION) || drainTimedOut) {
              return new Response(null, { status: 409 });
            }
            drain();
            return new Response(null, { status: 202 });
          }
          if (path !== "/mcp") return new Response(null, { status: 404 });
          // Slack uses request/response tools and has no server-initiated messages.
          if (request.method === "GET") return new Response(null, { status: 405 });
          const id = request.headers.get("mcp-session-id");
          const session = id === null ? undefined : sessions.get(id);
          if (id !== null && !session) return new Response(null, { status: 404 });
          const received = request.method === "POST" ? session?.receive() : undefined;
          try {
            let message;
            if (request.method === "POST") {
              const parsed = JSONRPCMessageSchema.safeParse(await request.json().catch(() => undefined));
              if (!parsed.success) return new Response(null, { status: 400 });
              message = parsed.data;
              const protocol = request.headers.get("mcp-protocol-version");
              if (protocol !== null && !SUPPORTED_PROTOCOL_VERSIONS.includes(protocol)) {
                return new Response(null, { status: 400 });
              }
              if (id !== null && sessions.get(id) !== session) return new Response(null, { status: 404 });
              const canceled = session?.cancel(message);
              if (canceled) return canceled;
            }
            if (draining && request.method !== "DELETE") return new Response(null, { status: 503 });

            // Slack can back off after rate limits, so let accepted calls finish.
            http.timeout(request, 0);
            if (session) return await session.handle(request, track, message);
            if (!isJSONRPCRequest(message) || !isInitializeRequest(message)) return new Response(null, { status: 400 });

            const version = request.headers.get(CLIENT_VERSION_HEADER);
            const transport = new WebStandardStreamableHTTPServerTransport({
              sessionIdGenerator: () => crypto.randomUUID(),
              onsessioninitialized: (id) => { sessions.set(id, newSession); },
            });
            const newSession = new ServiceSession(transport);
            const server = createSlackServer({
              socketPath: paths.socket,
              clientVersion: version && parseVersion(version) ? version : null,
              clientEditAge: parseEditAge(request.headers.get(EDIT_AGE_HEADER)),
              clientUpdateOptOut: request.headers.get(CLIENT_UPDATE_OPT_OUT_HEADER) === "1",
              clientNoUpsell: request.headers.get(CLIENT_NO_UPSELL_HEADER) === "1",
              newerServiceVersion,
              requestSignal: (id) => newSession.signalFor(id),
            });
            const ready = server.connect(transport).then(async () => {
              const sdkClose = transport.onclose;
              transport.onclose = () => {
                if (transport.sessionId) sessions.delete(transport.sessionId);
                newSession.closedByTransport();
                sdkClose?.();
              };
              const response = await newSession.handle(request, () => {}, message);
              if (!response.ok || !transport.sessionId) await transport.close();
              return response;
            });
            track(ready);
            return ready;
          } finally {
            received?.();
          }
        },
      });
    } finally {
      process.umask(mode);
    }
    socket = socketMetadata(paths.socket);
    chmodSync(paths.socket, 0o600);
    newerServiceVersion = rememberVersion(paths.newestVersion);
    console.error(`Slack MCP service v${RELEASE_VERSION} listening at ${paths.socket}`);
    await stopped.promise;
  } finally {
    clearTimeout(drainTimer);
    clearInterval(idle);
    stopRuntime?.();
    await Promise.all([...sessions.values()].map(({ transport }) => transport.close()));
    await listener?.stop(forceClose);
    try {
      const current = socket && socketMetadata(paths.socket);
      if (socket && current?.ino === socket.ino && current.dev === socket.dev) unlinkSync(paths.socket);
    } finally {
      for (const signal of signals) process.off(signal, shutdown);
      release();
    }
  }
  if (forceClose) process.exit(0);
}
