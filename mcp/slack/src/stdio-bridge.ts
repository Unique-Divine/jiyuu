import { lstatSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";
import { DEFAULT_MAX_AGE_HOURS, EDIT_AGE_ENV, EDIT_AGE_HEADER, parseEditAge } from "../lib/edit-age.ts";
import {
  CLIENT_NO_UPSELL_HEADER, CLIENT_UPDATE_OPT_OUT_HEADER, CLIENT_VERSION_HEADER, errorCode, READY_TIMEOUT_MS, recordedServiceVersion, SERVICE_URL, serviceDirectory, servicePaths, serviceStatus,
  socketDisappeared, socketMetadata,
} from "../lib/service-paths.ts";

const MCP_URL = `${SERVICE_URL}/mcp`;
type Id = string | number;
type Message = {
  jsonrpc: "2.0";
  id?: Id | null;
  method?: string;
  params?: Record<string, unknown>;
  result?: Record<string, unknown>;
  error?: unknown;
};
type Session = { id: string; protocol?: string };
type Pending = { canceled: boolean; sending?: Session };

function isId(value: unknown): value is Id {
  return typeof value === "string" || typeof value === "number";
}

function parseMessage(value: unknown): Message {
  if (typeof value === "object" && value !== null && "jsonrpc" in value && value.jsonrpc === "2.0") {
    return value as Message;
  }
  throw new Error("Slack MCP received an invalid JSON-RPC message");
}

async function* lines(body: ReadableStream<Uint8Array>) {
  const decoder = new TextDecoder();
  let buffered = "";
  for await (const chunk of body) {
    buffered += decoder.decode(chunk, { stream: true });
    let newline: RegExpMatchArray | null;
    while ((newline = buffered.match(/\r\n|\n|\r(?!$)/))) {
      const end = newline.index!;
      yield buffered.slice(0, end);
      buffered = buffered.slice(end + newline[0].length);
    }
  }
  buffered += decoder.decode();
  if (buffered) yield buffered.replace(/\r$/, "");
}

async function* messages(response: Response): AsyncGenerator<Message> {
  if (response.status === 202 || response.status === 204) return;
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim();
  if (type === "application/json") {
    const payload = await response.json();
    for (const value of Array.isArray(payload) ? payload : [payload]) yield parseMessage(value);
    return;
  }
  if (type === "text/event-stream" && response.body) {
    let data: string[] = [];
    for await (const line of lines(response.body)) {
      if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
      else if (line === "" && data.length) {
        yield parseMessage(JSON.parse(data.join("\n")));
        data = [];
      }
    }
    return;
  }
  await response.body?.cancel();
  throw new Error("Slack MCP received an unexpected response format");
}

class Refused extends Error {}

async function migrateLauncherCredentials() {
  let legacyFile = false;
  try {
    legacyFile = !!lstatSync(join(process.env.HOME || homedir(), ".slack-mcp-tokens.json"), { throwIfNoEntry: false });
  } catch {
    legacyFile = true;
  }
  if (legacyFile || process.env.SLACK_TOKEN || process.env.SLACK_COOKIE) {
    const { migrateSlackAtStartup } = await import("../lib/legacy-credentials.ts");
    await migrateSlackAtStartup();
  }
}

export async function runBridge() {
  const paths = servicePaths();
  const output = Bun.stdout.writer();
  const pending = new Map<Id, Pending>();
  const sessions = new Map<string, Session>();
  const editAge = parseEditAge(process.env[EDIT_AGE_ENV]) ?? DEFAULT_MAX_AGE_HOURS;
  const updatePreference = (process.env.JIYUU_MCP_NO_UPDATE_CHECK ?? "").trim().toLowerCase();
  const updateOptOut = !["", "0", "false", "no"].includes(updatePreference);
  const noUpsell = process.env.SLACK_MCP_NO_UPSELL === "1";
  let initialize: Message | undefined;
  let initialized: Message | undefined;
  let serviceVersion: string | undefined;
  let connection: ReturnType<typeof connect> | undefined;
  let handshake = Promise.resolve();
  let migration: Promise<void> | undefined;
  let stopping = false;

  function send(message: Message) {
    if (stopping) return;
    output.write(JSON.stringify(message) + "\n");
    output.flush();
  }

  async function exchange(message?: Message, session?: Session, signal?: AbortSignal) {
    const info = socketMetadata(paths.socket);
    if (!info) throw new Refused();
    if ((info.mode & 0o777) !== 0o600) throw new Error("Slack MCP socket must have mode 0600");

    const headers = new Headers({
      accept: "application/json, text/event-stream",
      "content-type": "application/json",
      [CLIENT_VERSION_HEADER]: RELEASE_VERSION,
    });
    if (session) {
      headers.set("mcp-session-id", session.id);
      if (session.protocol) headers.set("mcp-protocol-version", session.protocol);
    } else {
      headers.set(EDIT_AGE_HEADER, String(editAge));
      if (updateOptOut) headers.set(CLIENT_UPDATE_OPT_OUT_HEADER, "1");
      if (noUpsell) headers.set(CLIENT_NO_UPSELL_HEADER, "1");
    }

    let response: Response;
    try {
      response = await fetch(MCP_URL, {
        method: message ? "POST" : "DELETE",
        unix: paths.socket,
        keepalive: false,
        redirect: "error",
        headers,
        body: message && JSON.stringify(message),
        signal: message ? signal : AbortSignal.timeout(500),
      });
    } catch (error) {
      if (errorCode(error) === "ECONNREFUSED" || errorCode(error) === "ENOENT") throw new Refused();
      throw error;
    }
    if (!response.ok) {
      await response.body?.cancel().catch(() => {});
      if (response.status === 404 || response.status === 503) throw new Refused();
      throw new Error("Slack MCP service rejected the request");
    }
    return response;
  }

  async function closeSession(session: Session) {
    try {
      const response = await exchange(undefined, session);
      await response.body?.cancel();
    } catch {
      // The service may already have discarded the session.
    }
  }

  async function connect() {
    const request = initialize;
    if (!request) throw new Error("Slack MCP requires an initialize request");
    serviceDirectory(paths.run);
    await (migration ??= migrateLauncherCredentials());
    const deadline = performance.now() + READY_TIMEOUT_MS;
    const signal = AbortSignal.timeout(READY_TIMEOUT_MS);
    while (!stopping && !signal.aborted) {
      const status = await serviceStatus(paths, deadline);
      if (stopping) break;
      if (!status || status.draining || status.version !== RELEASE_VERSION) {
        await (await import("../lib/service-launch.ts")).connectOrStart(paths, deadline);
      }
      if (stopping) break;
      try {
        const response = await exchange(request, undefined, signal);
        const id = response.headers.get("mcp-session-id");
        const session: Session | undefined = id ? { id } : undefined;
        if (session) {
          sessions.set(session.id, session);
          if (stopping) {
            // These headers arrived after shutdown took its session snapshot.
            await closeSession(session);
            break;
          }
        }
        let reply: Message | undefined;
        for await (const message of messages(response)) {
          if (message.id === request.id) reply = message;
        }
        const protocol = reply?.result?.protocolVersion;
        const version = (reply?.result?.serverInfo as { version?: unknown } | undefined)?.version;
        if (stopping) break;
        if (!session || !reply || typeof protocol !== "string" || typeof version !== "string") {
          throw new Error("Slack MCP service rejected initialization");
        }
        session.protocol = protocol;
        if (initialized) {
          void exchange(initialized, session, signal)
            .then(response => response.body?.cancel()).catch(() => {});
          if (serviceVersion !== version) {
            send({ jsonrpc: "2.0", method: "notifications/tools/list_changed" });
          }
        }
        if (serviceVersion !== version) {
          const newest = recordedServiceVersion(paths.newestVersion);
          if (newest && newest !== version && (await import("../lib/jiyuuMcpInfo.ts")).isNewer(newest, version)) {
            console.error(`Slack MCP is running ${version}. This run directory previously served newer version ${newest}.`);
          }
        }
        serviceVersion = version;
        return { session, reply };
      } catch (error) {
        if (signal.aborted) break;
        if (!(error instanceof Refused) && !socketDisappeared(error)) throw error;
        await Bun.sleep(40);
      }
    }
    throw new Error(`Slack MCP timed out initializing the service. See ${paths.log} or journalctl --user -u slack-mcp.service`);
  }

  function getConnection() {
    if (!connection) {
      const attempt = connect();
      connection = attempt;
      void attempt.catch(() => {
        if (connection === attempt) connection = undefined;
      });
    }
    return connection;
  }

  async function relay(message: Message, request?: Pending) {
    for (let attempt = 0; attempt < 2; attempt++) {
      if (request?.canceled || stopping) return;
      const current = getConnection();
      const { session } = await current;
      if (request?.canceled || stopping) return;
      if (attempt > 0 && message === initialized) return; // connect already replayed it.
      if (request) request.sending = session;
      try {
        const signal = message === initialized ? AbortSignal.timeout(READY_TIMEOUT_MS) : undefined;
        const response = await exchange(message, session, signal);
        for await (const reply of messages(response)) {
          if (!request?.canceled) send(reply);
        }
        return;
      } catch (error) {
        if (connection === current && (error instanceof Refused || socketDisappeared(error))) {
          connection = undefined;
        }
        // After dispatch, a lost reply can hide a successful write.
        if (!(error instanceof Refused)) throw new Error("Slack MCP lost the response. Check the outcome before retrying.");
      } finally {
        if (request) request.sending = undefined;
      }
    }
    throw new Error("Slack MCP could not relay the request after reconnecting");
  }

  function report(message: Message, error: unknown) {
    if (!isId(message.id)) return;
    const detail = error instanceof Error && error.message.startsWith("Slack MCP")
      ? error.message
      : `Slack MCP could not relay the request. See ${paths.log} or journalctl --user -u slack-mcp.service`;
    send({ jsonrpc: "2.0", id: message.id, error: { code: -32000, message: detail } });
  }

  async function shutdown(code: number) {
    if (stopping) return;
    stopping = true;
    await Promise.race([
      Promise.allSettled([...Array.from(sessions.values(), closeSession), connection]),
      Bun.sleep(600),
    ]);
    process.exit(code);
  }

  function route(message: Message) {
    if (message.method === "notifications/cancelled") {
      const id = message.params?.requestId;
      const request = isId(id) ? pending.get(id) : undefined;
      if (request) {
        request.canceled = true;
        // A cancellation belongs to the original session, even during reconnect.
        if (request.sending) void exchange(message, request.sending)
          .then(response => response.body?.cancel()).catch(() => {});
      }
      return;
    }
    if (!initialize && isId(message.id) && message.method === "initialize") {
      initialize = message;
      handshake = getConnection().then(({ reply }) => {
        const capabilities = reply.result?.capabilities as { tools?: Record<string, unknown> } | undefined;
        send({
          ...reply,
          result: { ...reply.result, capabilities: { ...capabilities, tools: { ...capabilities?.tools, listChanged: true } } },
        });
      }).catch(error => {
        if (stopping) return;
        const detail = error instanceof Error && error.message.startsWith("Slack MCP")
          ? error.message
          : `Slack MCP initialization failed. See ${paths.log} or journalctl --user -u slack-mcp.service`;
        console.error(detail);
        report(message, new Error(detail));
        void shutdown(1);
      });
      return;
    }
    if (message.method === "notifications/initialized" && initialize) {
      // If readiness is still pending, connect() must not replay this first notification.
      handshake = handshake.then(() => {
        initialized = message;
        void relay(message).catch(() => {});
      });
      return;
    }
    const id = message.method !== undefined && isId(message.id) ? message.id : undefined;
    const request = id === undefined ? undefined : { canceled: false };
    if (id !== undefined && request) {
      if (pending.has(id)) return report(message, new Error("Slack MCP request ID is already active"));
      pending.set(id, request);
    }
    void handshake.then(() => relay(message, request))
      .catch(error => { if (!request?.canceled) report(message, error); })
      .finally(() => { if (id !== undefined) pending.delete(id); });
  }

  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"] as const) {
    process.on(signal, () => { void shutdown(0); });
  }
  for await (const line of lines(Bun.stdin.stream())) {
    if (stopping) break;
    if (!line.trim()) continue;
    try {
      route(parseMessage(JSON.parse(line)));
    } catch {
      send({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Invalid JSON-RPC input" } });
    }
  }
  await shutdown(0);
}
