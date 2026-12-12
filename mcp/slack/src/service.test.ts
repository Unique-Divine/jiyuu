import { createHash } from "node:crypto";
import { afterEach, expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { WebStandardStreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/webStandardStreamableHttp.js";
import { PingRequestSchema, ToolListChangedNotificationSchema, type JSONRPCMessage } from "@modelcontextprotocol/sdk/types.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import {
  chmodSync, constants, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync,
  realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync,
} from "node:fs";
import { createConnection, createServer } from "node:net";
import { join } from "node:path";
import { EDIT_AGE_ENV } from "../lib/edit-age.ts";
import { CLIENT_VERSION_HEADER, tryLock } from "../lib/service-paths.ts";
import { ServiceSession } from "../lib/service-session.ts";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";

const cli = join(import.meta.dir, "cli.ts");
const tool = { name: "mcp_info" };
const encryptSecrets = Bun.which("encrypt-secrets");
const roots: ReturnType<typeof createFixture>[] = [];

function fixture() {
  const f = createFixture();
  roots.push(f);
  return f;
}

function createFixture() {
  const root = mkdtempSync("/tmp/slack-service-");
  const run = join(root, "slack-mcp", "run");
  const socket = join(run, "mcp.sock");
  const clients: Client[] = [];
  const children: Bun.Subprocess[] = [];
  const env: Record<string, string> = {
    HOME: root,
    PATH: "/usr/bin:/bin",
    BOKU_HOME: root,
    XDG_CONFIG_HOME: join(root, "config"),
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  };
  function command(args: string[], entry = cli) {
    const child = Bun.spawn([process.execPath, "--no-env-file", entry, ...args], {
      env, stdout: "ignore", stderr: "ignore",
    });
    children.push(child);
    return child;
  }
  async function connect(args: string[] = [], entry = cli, preload?: string) {
    const client = new Client({ name: "slack-service-test", version: "1.0.0" });
    clients.push(client);
    await client.connect(new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", ...preload ? ["--preload", preload] : [], entry, ...args], env, stderr: "inherit",
    }));
    return client;
  }
  return { root, run, socket, env, clients, children, command, connect };
}

async function info(client: Client) {
  const result = await client.callTool(tool);
  const content = (result.content as { text: string }[])[0];
  return JSON.parse(content.text);
}

async function health(socket: string) {
  try {
    const response = await fetch("http://localhost/health", { unix: socket, signal: AbortSignal.timeout(250) });
    if (response.ok) return await response.json() as { pid: number; version: string; draining: boolean; drainTimedOut: boolean };
  } catch {}
}

async function until<T>(read: () => T | Promise<T | undefined>): Promise<T> {
  for (let attempt = 0; attempt < 150; attempt++) {
    const value = await read();
    if (value) return value;
    await Bun.sleep(20);
  }
  throw new Error("Timed out waiting for Slack MCP test service");
}

afterEach(async () => {
  for (const f of roots.splice(0)) {
    await Promise.all(f.clients.map(client => client.close()));
    const state = await health(f.socket);
    if (state) {
      process.kill(state.pid, "SIGTERM");
      await until(() => !existsSync(f.socket));
    }
    for (const child of f.children) {
      if (child.exitCode === null) child.kill();
      await child.exited;
    }
    rmSync(f.root, { recursive: true, force: true });
  }
});

test("relays prompts, resources, and the full local tool list to a running service", async () => {
  const f = fixture();
  const service = f.command(["serve"]);
  await until(() => health(f.socket));
  const client = await f.connect();
  expect(await info(client)).toMatchObject({
    mode: "service", socketPath: f.socket, servicePid: service.pid,
    serviceVersion: RELEASE_VERSION, clientVersion: RELEASE_VERSION,
  });
  const { tools } = await client.listTools();
  expect(tools.map(entry => entry.name)).toContain("slack_upload_file");
  expect(tools.map(entry => entry.name)).toContain("slack_update_message_unsafe");
  expect((await client.listPrompts()).prompts).toHaveLength(3);
  expect((await client.listResources()).resources).toHaveLength(2);
  expect((await client.getPrompt({
    name: "find-messages-from", arguments: { username: "fixture" },
  })).messages[0].content).toMatchObject({ text: expect.stringContaining("from:@fixture") });
  expect(await f.command(["serve"]).exited).toBe(1);
  expect((await health(f.socket))?.pid).toBe(service.pid);
});

test("mcp_info honors client update-check opt-out and the daemon-wide opt-out", async () => {
  let checks = 0;
  const registry = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch() {
      checks++;
      return Response.json({ version: "99.0.0" });
    },
  });
  try {
    for (const daemonOptOut of [false, true]) {
      const f = fixture();
      const entry = join(f.root, "registry.ts");
      writeFileSync(entry, `
        const request = fetch;
        globalThis.fetch = (input, options) => request(
          String(input).startsWith("https://registry.npmjs.org/") ? ${JSON.stringify(registry.url.href)} : input,
          options,
        );
        const { runService } = await import(${JSON.stringify(join(import.meta.dir, "service.ts"))});
        await runService();
      `);
      f.env.JIYUU_MCP_NO_UPDATE_CHECK = daemonOptOut ? "1" : "0";
      f.command([], entry);
      await until(() => health(f.socket));

      const before = checks;
      const disabled = { notChecked: "disabled by JIYUU_MCP_NO_UPDATE_CHECK", updateAvailable: false };
      f.env.JIYUU_MCP_NO_UPDATE_CHECK = " yes ";
      const optedOut = await f.connect();
      expect((await info(optedOut)).update).toMatchObject(disabled);
      expect(checks).toBe(before);

      f.env.JIYUU_MCP_NO_UPDATE_CHECK = "false";
      const other = await f.connect();
      expect((await info(other)).update).toMatchObject(daemonOptOut
        ? disabled
        : { latestVersion: "99.0.0", updateAvailable: true, notChecked: null });
      expect(checks > before).toBe(!daemonOptOut);
      expect((await optedOut.callTool(tool)).content).toHaveLength(1);
    }
  } finally {
    await registry.stop(true);
  }
});

test("two cold clients start one service with a private socket", async () => {
  const f = fixture();
  const [a, b] = await Promise.all([f.connect(), f.connect()]);
  const [first, second] = await Promise.all([info(a), info(b)]);
  expect(first.servicePid).toBeGreaterThan(0);
  expect(second.servicePid).toBe(first.servicePid);
  expect(statSync(f.run).mode & 0o777).toBe(0o700);
  expect(statSync(f.socket).mode & 0o777).toBe(0o600);
  expect(statSync(join(f.run, "service.log")).mode & 0o777).toBe(0o600);
  await a.close();
  expect((await info(b)).servicePid).toBe(first.servicePid);
});

test("private service locks contend and can be acquired again after release", async () => {
  const f = fixture();
  const path = join(f.root, "service.lock");
  const release = (await tryLock(path))!;
  try {
    expect(typeof release).toBe("function");
    expect(await tryLock(path)).toBeUndefined();
    if (process.platform === "linux") {
      const fd = readdirSync("/proc/self/fd").find(number => {
        try {
          return readlinkSync(`/proc/self/fd/${number}`) === path;
        } catch {
          return false;
        }
      });
      expect(fd).toBeDefined();
      const info = readFileSync(`/proc/self/fdinfo/${fd}`, "utf8");
      const flags = parseInt(info.match(/^flags:\s+([0-7]+)$/m)![1], 8);
      expect(flags & (constants.O_WRONLY | constants.O_RDWR)).toBe(constants.O_RDWR);
    }
  } finally {
    release();
  }
  const reacquired = await tryLock(path);
  expect(typeof reacquired).toBe("function");
  reacquired?.();
});

test("starts over a stale owned socket", async () => {
  const f = fixture();
  mkdirSync(f.run, { recursive: true, mode: 0o700 });
  const server = createServer();
  await new Promise<void>(resolve => server.listen(f.socket, resolve));
  const stale = join(f.run, "stale.sock");
  // Node removes its original pathname on close.
  renameSync(f.socket, stale);
  await new Promise<void>(resolve => server.close(() => resolve()));
  renameSync(stale, f.socket);
  const client = await f.connect();
  expect((await info(client)).mode).toBe("service");
});

test("refuses regular files, symlinks, and live sockets with broad permissions", async () => {
  const f = fixture();
  mkdirSync(f.run, { recursive: true, mode: 0o700 });
  const target = join(f.root, "target");
  writeFileSync(f.socket, "keep me");
  expect(await f.command(["serve"]).exited).toBe(1);
  expect(readFileSync(f.socket, "utf8")).toBe("keep me");
  rmSync(f.socket);
  writeFileSync(target, "keep me too");
  symlinkSync(target, f.socket);
  expect(await f.command(["serve"]).exited).toBe(1);
  expect(readFileSync(target, "utf8")).toBe("keep me too");
  rmSync(f.socket);

  const service = f.command(["serve"]);
  await until(() => health(f.socket));
  try {
    chmodSync(f.socket, 0o666);
    await expect(f.connect()).rejects.toThrow("mode 0600");
  } finally {
    chmodSync(f.socket, 0o600);
  }
  expect((await health(f.socket))?.pid).toBe(service.pid);
});

for (const valid of [false, true]) {
  test.skipIf(valid && !encryptSecrets)(`a launcher with ${valid ? "valid" : "invalid"} credentials migrates on a warm join`, async () => {
    const f = fixture();
    if (encryptSecrets) symlinkSync(encryptSecrets, join(f.root, "encrypt-secrets"));
    f.env.PATH = `${f.root}:${f.env.PATH}`;
    const service = f.command(["serve"]);
    await until(() => health(f.socket));
    const unconfigured = await f.connect();
    expect((await info(unconfigured)).credentials.available).toBe(false);

    let checks = 0;
    const auth = Bun.serve({
      hostname: "127.0.0.1", port: 0,
      fetch() {
        checks++;
        return Response.json(valid ? { ok: true } : { ok: false, error: "invalid_auth" });
      },
    });
    const preload = join(f.root, "auth.ts");
    writeFileSync(preload, `
      const request = fetch;
      globalThis.fetch = (input, options) => request(
        String(input) === "https://slack.com/api/auth.test" ? ${JSON.stringify(auth.url.href)} : input,
        options,
      );
    `);
    try {
      f.env.SLACK_TOKEN = "synthetic-token";
      f.env.SLACK_COOKIE = "synthetic-cookie";
      const configured = await f.connect([], cli, preload);
      expect(checks).toBe(1);
      expect(await info(configured)).toMatchObject({
        servicePid: service.pid, credentials: { available: valid },
      });
      expect((await info(unconfigured)).credentials.available).toBe(valid);
    } finally {
      await auth.stop(true);
    }
  });
}

for (const corrupt of [false, true]) {
  test.skipIf(corrupt && !encryptSecrets)(`the service binds with ${corrupt ? "a corrupt profile" : "no usable credential helper"}`, async () => {
    const f = fixture();
    const store = join(f.root, "slack-mcp", "secrets");
    mkdirSync(store, { recursive: true, mode: 0o700 });
    if (corrupt) {
      const setup = Bun.spawnSync([process.execPath, "--no-env-file", "-e", `
        import { storeCommand } from ${JSON.stringify(join(import.meta.dir, "../lib/encrypt-secrets.ts"))};
        storeCommand("put", ${JSON.stringify(store)}, "default", Buffer.from("invalid profile JSON"));
      `], { env: { ...f.env, PATH: `${join(encryptSecrets!, "..")}:${f.env.PATH}` }, stderr: "ignore" });
      expect(setup.exitCode).toBe(0);
      symlinkSync(encryptSecrets!, join(f.root, "encrypt-secrets"));
      f.env.PATH = `${f.root}:${f.env.PATH}`;
    } else {
      // The launcher cannot resolve a helper from PATH or populate this cache.
      f.env.PATH = f.root;
      writeFileSync(join(f.root, "encrypt-secrets-cache"), "");
    }

    const client = await f.connect();
    const report = await info(client);
    expect(report.credentials).toMatchObject({
      available: false, status: "unreadable", next_action: expect.stringContaining("--doctor"),
    });
    const result = await client.callTool({ name: "slack_health_check" });
    expect(result.isError).toBe(true);
    expect(JSON.parse((result.content as { text: string }[])[0].text)).toMatchObject({
      code: "credentials_unreadable", next_action: expect.stringContaining("--doctor"),
    });
  });
}

test("initialize retries an expired health probe on the same socket", async () => {
  const backend = fixture();
  const service = backend.command(["serve"]);
  await until(() => health(backend.socket));

  const f = fixture();
  mkdirSync(f.run, { recursive: true, mode: 0o700 });
  let probes = 0;
  const peer = Bun.serve({
    unix: f.socket,
    async fetch(request) {
      const path = new URL(request.url).pathname;
      if (path === "/health" && ++probes === 1) await Bun.sleep(1_500);
      return fetch(`http://localhost${path}`, {
        unix: backend.socket,
        method: request.method,
        headers: request.headers,
        body: request.method === "POST" ? await request.arrayBuffer() : undefined,
      });
    },
  });
  chmodSync(f.socket, 0o600);
  try {
    const client = await f.connect();
    expect(probes).toBe(2);
    expect((await info(client)).servicePid).toBe(service.pid);
    await client.close();
  } finally {
    await peer.stop(true);
    rmSync(f.socket, { force: true });
  }
});

test("initial and replayed initialized acknowledgements do not block tools/list", async () => {
  const backend = fixture();
  backend.command(["serve"]);
  await until(() => health(backend.socket));

  const f = fixture();
  mkdirSync(f.run, { recursive: true, mode: 0o700 });
  const acknowledge = Promise.withResolvers<void>();
  let initialized = 0;
  let forgetSession = false;
  const peer = Bun.serve({
    unix: f.socket,
    async fetch(request) {
      const path = new URL(request.url).pathname;
      const body = request.method === "POST" ? await request.text() : undefined;
      const method = path === "/mcp" && body ? JSON.parse(body).method : undefined;
      if (method === "tools/list" && forgetSession) {
        forgetSession = false;
        return new Response(null, { status: 404 });
      }
      const response = await fetch(`http://localhost${path}`, {
        unix: backend.socket, method: request.method, headers: request.headers, body,
      });
      if (method === "notifications/initialized") {
        initialized++;
        await acknowledge.promise;
      }
      return response;
    },
  });
  chmodSync(f.socket, 0o600);
  try {
    const client = await f.connect();
    await until(() => initialized === 1);
    expect((await client.listTools(undefined, { timeout: 1_000 })).tools.length).toBeGreaterThan(0);
    forgetSession = true;
    expect((await client.listTools(undefined, { timeout: 1_000 })).tools.length).toBeGreaterThan(0);
    await until(() => initialized === 2);
    await client.close();
  } finally {
    acknowledge.resolve();
    await peer.stop(true);
    rmSync(f.socket, { force: true });
  }
});

for (const holdReplay of [true, false]) {
  test(`bridge EOF closes every session ${holdReplay ? "during" : "after"} reconnect`, async () => {
    const backend = fixture();
    backend.command(["serve"]);
    await until(() => health(backend.socket));

    const f = fixture();
    mkdirSync(f.run, { recursive: true, mode: 0o700 });
    const firstAccepted = Promise.withResolvers<void>();
    const releaseFirst = Promise.withResolvers<void>();
    const replayStarted = Promise.withResolvers<void>();
    const releaseReplay = Promise.withResolvers<void>();
    const opened: string[] = [];
    const closed: string[] = [];
    let refused = false;
    const peer = Bun.serve({
      unix: f.socket,
      async fetch(request) {
        const path = new URL(request.url).pathname;
        const body = request.method === "POST" ? await request.text() : undefined;
        const method = path === "/mcp" && body ? JSON.parse(body).method : undefined;
        if (method === "tools/list" && !refused) {
          refused = true;
          return new Response(null, { status: 503 });
        }
        if (method === "initialize" && refused && holdReplay) {
          replayStarted.resolve();
          await releaseReplay.promise;
          return new Response(null, { status: 503 });
        }
        const response = await fetch(`http://localhost${path}`, {
          unix: backend.socket, method: request.method, headers: request.headers, body,
        });
        if (method === "initialize") opened.push(response.headers.get("mcp-session-id")!);
        if (request.method === "DELETE") closed.push(request.headers.get("mcp-session-id")!);
        if (method === "ping") {
          firstAccepted.resolve();
          await releaseFirst.promise;
        }
        return response;
      },
    });
    chmodSync(f.socket, 0o600);
    try {
      const client = await f.connect();
      const pending = client.ping().catch(() => "disconnected");
      await firstAccepted.promise;
      const discovery = client.listTools().catch(() => undefined);
      if (holdReplay) await replayStarted.promise;
      else expect((await discovery)?.tools.length).toBeGreaterThan(0);
      await client.close();
      expect(await pending).toBe("disconnected");
      expect(opened).toHaveLength(holdReplay ? 1 : 2);
      expect(closed.sort()).toEqual(opened.sort());
    } finally {
      releaseFirst.resolve();
      releaseReplay.resolve();
      await peer.stop(true);
      rmSync(f.socket, { force: true });
    }
  });
}

test("a slow credential status probe leaves health and initialize responsive", async () => {
  const f = fixture();
  const started = join(f.root, "probe-started");
  const release = join(f.root, "release-probe");
  writeFileSync(join(f.root, "encrypt-secrets"), `#!/bin/sh
: > ${JSON.stringify(started)}
tries=0
while [ ! -f ${JSON.stringify(release)} ] && [ "$tries" -lt 100 ]; do
  /bin/sleep 0.04
  tries=$((tries+1))
done
exit 127
`, { mode: 0o700 });
  f.env.PATH = `${f.root}:${f.env.PATH}`;
  const service = f.command(["serve"]);
  await until(() => health(f.socket));
  const first = await f.connect();
  mkdirSync(join(f.root, "slack-mcp", "secrets"), { mode: 0o700 });
  let completed = false;
  const diagnostic = info(first).finally(() => { completed = true; });
  try {
    await until(() => existsSync(started));
    expect((await health(f.socket))?.pid).toBe(service.pid);
    const joined = await f.connect();
    expect((await joined.listTools()).tools.length).toBeGreaterThan(0);
    expect(completed).toBe(false);
  } finally {
    writeFileSync(release, "");
    expect((await diagnostic).credentials).toMatchObject({ available: false, status: "unreadable" });
  }
});

function fixtureWithCredentials() {
  const f = fixture();
  symlinkSync(encryptSecrets!, join(f.root, "encrypt-secrets"));
  f.env.PATH = `${f.root}:${f.env.PATH}`;
  const seed = Bun.spawnSync([process.execPath, "--no-env-file", "-e", `
    import { saveTokens } from ${JSON.stringify(join(import.meta.dir, "../lib/encrypted-credentials.ts"))};
    saveTokens("synthetic-token", "synthetic-cookie");
  `], { env: f.env, stdout: "ignore", stderr: "ignore" });
  expect(seed.exitCode).toBe(0);
  return f;
}

test.skipIf(!encryptSecrets)("Slack auth recovery honors the client opt-out and throttles each session", async () => {
  const f = fixtureWithCredentials();
  const provider = Bun.serve({
    hostname: "127.0.0.1", port: 0,
    fetch: () => Response.json({ ok: false, error: "token_revoked" }),
  });
  const entry = join(f.root, "auth-service.ts");
  writeFileSync(entry, `
    import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
    const request = fetch;
    globalThis.fetch = (input, options) => request(
      String(input).startsWith("https://slack.com/api/") ? ${JSON.stringify(provider.url.href)} : input, options,
    );
    await runService();
  `);
  f.command([], entry);
  try {
    await until(() => health(f.socket));
    f.env.SLACK_MCP_NO_UPSELL = "1";
    const optedOut = await f.connect();
    delete f.env.SLACK_MCP_NO_UPSELL;
    const other = await f.connect();
    const recovery = async (client: Client, healthCheck = false) => {
      const reply = await client.callTool(healthCheck
        ? { name: "slack_health_check" }
        : { name: "slack_conversations_history", arguments: { channel_id: "C000000001" } });
      expect(reply.isError).toBe(true);
      return JSON.parse((reply.content as { text: string }[])[0].text);
    };

    const first = await recovery(optedOut, true);
    expect(first).toMatchObject({ code: "slack_auth_expired", throttled: false, self_fix: expect.any(String) });
    expect(first.hosted_option).toBeUndefined();
    const repeated = await recovery(optedOut);
    expect(repeated).toMatchObject({ code: "slack_auth_expired", throttled: true });
    expect(JSON.stringify(repeated)).not.toContain("mcp.revasserlabs.com");
    expect(await recovery(other)).toMatchObject({
      code: "slack_auth_expired", throttled: false, self_fix: expect.any(String), hosted_option: expect.any(String),
    });
  } finally {
    await provider.stop(true);
  }
});

test.skipIf(!encryptSecrets)("a canceled send has no late first dispatch after another chat receives a 429", async () => {
  const f = fixtureWithCredentials();
  const rateLimited = Promise.withResolvers<void>();
  const secondStarted = Promise.withResolvers<void>();
  const finishSecond = Promise.withResolvers<void>();
  const sends: string[] = [];
  const channel = "C000000001";
  const provider = Bun.serve({
    hostname: "127.0.0.1", port: 0,
    async fetch(req) {
      const { text } = await req.json() as { text: string };
      sends.push(text);
      if (sends.length === 1) {
        rateLimited.resolve();
        return new Response(null, { status: 429, headers: { "Retry-After": "1.5" } });
      }
      if (text === "second") {
        secondStarted.resolve();
        await finishSecond.promise;
      }
      return Response.json({ ok: true, channel, ts: "1700000001.000002", message: { text } });
    },
  });
  const entry = join(f.root, "serve.ts");
  writeFileSync(entry, `
    import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
    const request = fetch;
    globalThis.fetch = (input, options) => request(
      String(input) === "https://slack.com/api/chat.postMessage" ? ${JSON.stringify(provider.url.href)} : input,
      options,
    );
    await runService();
  `);
  f.command([], entry);

  try {
    await until(() => health(f.socket));
    const [first, second] = await Promise.all([f.connect(), f.connect()]);
    const send = (client: Client, text: string, signal?: AbortSignal) => client.callTool(
      { name: "slack_send_message", arguments: { channel_id: channel, text } }, undefined, { signal },
    );
    const firstCall = send(first, "first");
    await rateLimited.promise;
    await Bun.sleep(50);
    const cancel = new AbortController();
    const secondCall = send(second, "second", cancel.signal).catch(() => "canceled");
    const dispatched = await Promise.race([secondStarted.promise.then(() => true), Bun.sleep(600).then(() => false)]);
    cancel.abort();
    expect(await secondCall).toBe("canceled");
    finishSecond.resolve();
    expect((await firstCall).isError).toBeUndefined();
    expect(dispatched).toBe(true);
    expect(sends).toEqual(["first", "second", "first"]);
  } finally {
    finishSecond.resolve();
    await provider.stop(true);
  }
});

test.skipIf(!encryptSecrets)("closing a bridge cancels its send during a 429 wait", async () => {
  const f = fixtureWithCredentials();
  const rateLimited = Promise.withResolvers<void>();
  let sends = 0;
  const provider = Bun.serve({
    hostname: "127.0.0.1", port: 0,
    fetch() {
      sends++;
      rateLimited.resolve();
      return new Response(null, { status: 429, headers: { "Retry-After": "30" } });
    },
  });
  const entry = join(f.root, "send-service.ts");
  writeFileSync(entry, `
    import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
    const request = fetch;
    globalThis.fetch = (input, options) => request(
      String(input) === "https://slack.com/api/chat.postMessage" ? ${JSON.stringify(provider.url.href)} : input,
      options,
    );
    await runService();
  `);
  const service = f.command([], entry);
  try {
    await until(() => health(f.socket));
    const client = await f.connect();
    const send = client.callTool({
      name: "slack_send_message", arguments: { channel_id: "C000000001", text: "test" },
    }).catch(() => {});
    await rateLimited.promise;
    await client.close();
    await send;
    expect((await fetch("http://localhost/drain", {
      unix: f.socket, method: "POST", headers: { [CLIENT_VERSION_HEADER]: "9999.0.0" },
    })).status).toBe(202);
    expect(await Promise.race([service.exited, Bun.sleep(2_000).then(() => "still waiting")])).toBe(0);
    expect(sends).toBe(1);
  } finally {
    await provider.stop(true);
  }
});

for (const stopAfter of ["/api/files.getUploadURLExternal", "/upload", "/api/chat.postMessage"]) {
  test.skipIf(!encryptSecrets)(`cancellation after ${stopAfter} prevents the next attachment request`, async () => {
    const f = fixtureWithCredentials();
    const started = Promise.withResolvers<void>();
    const finish = Promise.withResolvers<void>();
    const calls: string[] = [];
    const channel = "C000000001";
    const fileId = "F000000001";
    const provider = Bun.serve({
      hostname: "127.0.0.1", port: 0,
      async fetch(req) {
        const { pathname } = new URL(req.url);
        calls.push(pathname);
        if (pathname === stopAfter) {
          started.resolve();
          await finish.promise;
        }
        switch (pathname) {
          case "/api/files.getUploadURLExternal":
            return Response.json({ ok: true, upload_url: "https://files.slack.com/upload", file_id: fileId });
          case "/upload": return new Response("staged");
          case "/api/chat.postMessage":
            return Response.json({ ok: true, channel, ts: "1700000001.000002", message: { text: "test" } });
          default: return Response.json({ ok: false, error: "unexpected_call" });
        }
      },
    });
    const entry = join(f.root, "attachment-service.ts");
    writeFileSync(entry, `
      import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
      const request = fetch;
      globalThis.fetch = (input, options) => {
        const url = new URL(String(input));
        return request(["slack.com", "files.slack.com"].includes(url.hostname)
          ? new URL(url.pathname, ${JSON.stringify(provider.url.href)}) : input, options);
      };
      await runService();
    `);
    const path = join(f.root, "fixture.txt");
    writeFileSync(path, "file contents");
    const service = f.command([], entry);
    const post = (session: string | undefined, message: unknown) =>
      fetch(mcpRequest(session, message), { unix: f.socket });
    try {
      await until(() => health(f.socket));
      const first = await post(undefined, initialize);
      const session = first.headers.get("mcp-session-id")!;
      await first.text();
      const send = stopAfter === "/api/chat.postMessage";
      const active = post(session, {
        jsonrpc: "2.0", id: 1, method: "tools/call",
        params: send
          ? { name: "slack_send_message", arguments: { channel_id: channel, text: "test", file_ids: [fileId] } }
          : { name: "slack_upload_file", arguments: { path, channel_id: channel } },
      });
      await started.promise;
      expect((await post(session, {
        jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: 1 },
      })).status).toBe(202);
      expect((await active).status).toBe(202);
      expect((await fetch("http://localhost/drain", {
        unix: f.socket, method: "POST", headers: { [CLIENT_VERSION_HEADER]: "9999.0.0" },
      })).status).toBe(202);
      expect(service.exitCode).toBeNull();
      finish.resolve();
      expect(await service.exited).toBe(0);
      expect(calls).toEqual(stopAfter === "/upload" ? ["/api/files.getUploadURLExternal", "/upload"] : [stopAfter]);
    } finally {
      finish.resolve();
      await provider.stop(true);
    }
  });
}

test("both clients reconnect after a killed service and replay their handshakes", async () => {
  const f = fixture();
  const [a, b] = await Promise.all([f.connect(), f.connect()]);
  const old = (await info(a)).servicePid;
  process.kill(old, "SIGKILL");
  await until(async () => !await health(f.socket));
  const [first, second] = await Promise.all([info(a), info(b)]);
  expect(first.servicePid).not.toBe(old);
  expect(second.servicePid).toBe(first.servicePid);
  expect((await a.listPrompts()).prompts).toHaveLength(3);
});

async function copyOlderRelease(root: string) {
  const old = join(root, "old");
  mkdirSync(old);
  cpSync(join(import.meta.dir, "../lib"), join(old, "lib"), { recursive: true });
  cpSync(import.meta.dir, join(old, "src"), { recursive: true });
  symlinkSync(join(import.meta.dir, "../node_modules"), join(old, "node_modules"));
  const pkg = await Bun.file(join(import.meta.dir, "../package.json")).json();
  writeFileSync(join(old, "package.json"), JSON.stringify({ ...pkg, version: "5.1.0" }));
  return { old, oldCli: join(old, "src", "cli.ts") };
}

test("an older bridge recovering from a crash reports the newest service version", async () => {
  const f = fixture();
  const { oldCli } = await copyOlderRelease(f.root);
  const newer = f.command(["serve"]);
  await until(() => health(f.socket));
  const client = new Client({ name: "older-bridge-test", version: "1.0.0" });
  f.clients.push(client);
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: ["--no-env-file", oldCli],
    env: f.env,
    stderr: "pipe",
  });
  let stderr = "";
  transport.stderr!.on("data", chunk => { stderr += String(chunk); });
  await client.connect(transport);
  expect((await info(client)).servicePid).toBe(newer.pid);

  newer.kill("SIGKILL");
  await newer.exited;
  expect(await info(client)).toMatchObject({
    mode: "service", serviceVersion: "5.1.0", newerServiceVersion: RELEASE_VERSION,
  });
  await until(() => stderr.includes(`previously served newer version ${RELEASE_VERSION}`));
  expect(readFileSync(join(f.run, "newest-version"), "utf8").trim()).toBe(RELEASE_VERSION);
});

test("an upgrade retries a racing initialize, drops a canceled write, and refreshes tools", async () => {
  const f = fixture();
  const { old, oldCli } = await copyOlderRelease(f.root);
  const started = Promise.withResolvers<void>();
  const probed = Promise.withResolvers<void>();
  const allowInitialize = Promise.withResolvers<void>();
  const attempts = join(old, "write-attempts");
  const rejectedInitialize = join(old, "initialize-refused");
  const finish = Promise.withResolvers<void>();
  const registry = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      if (new URL(request.url).pathname === "/probe") {
        probed.resolve();
        await allowInitialize.promise;
        return new Response();
      }
      started.resolve();
      await finish.promise;
      return Response.json({ version: "5.1.0" });
    },
  });
  // Redirect only the external registry to a loopback server that can hold the real tool call open.
  const preload = join(old, "registry.ts");
  writeFileSync(preload, `
    import { appendFileSync } from "node:fs";
    const request = fetch;
    globalThis.fetch = async (input, options) => {
      const response = await request(
        String(input).startsWith("https://registry.npmjs.org/") ? ${JSON.stringify(registry.url.href)} : input,
        options,
      );
      if (String(input) === "http://localhost/mcp" && options?.body?.includes("slack_update_message")) {
        appendFileSync(${JSON.stringify(attempts)}, String(response.status) + "\\n");
      }
      return response;
    };
  `);
  const latePreload = join(old, "late-client.ts");
  writeFileSync(latePreload, `
    import { writeFileSync } from "node:fs";
    const request = fetch;
    let probed = false;
    globalThis.fetch = async (input, options) => {
      const response = await request(input, options);
      if (!probed && String(input) === "http://localhost/health") {
        probed = true;
        await request(${JSON.stringify(new URL("/probe", registry.url).href)});
      }
      if (String(input) === "http://localhost/mcp" && response.status === 503) {
        writeFileSync(${JSON.stringify(rejectedInitialize)}, "503");
      }
      return response;
    };
  `);
  f.env.JIYUU_MCP_NO_UPDATE_CHECK = "0";
  const service = Bun.spawn([process.execPath, "--no-env-file", "--preload", preload, oldCli, "serve"], {
    env: f.env, stdout: "ignore", stderr: "ignore",
  });
  f.children.push(service);
  try {
    await until(() => health(f.socket));
    const first = await f.connect([], oldCli, preload);
    f.env.JIYUU_MCP_NO_UPDATE_CHECK = "1";
    expect(first.getServerCapabilities()?.tools?.listChanged).toBe(true);
    let toolChanges = 0;
    first.setNotificationHandler(ToolListChangedNotificationSchema, () => { toolChanges++; });
    const active = info(first);
    const replied = active.then(() => true);
    await Promise.race([started.promise, Bun.sleep(3_000).then(() => { throw new Error("Registry call did not start"); })]);
    const late = f.connect([], oldCli, latePreload);
    await probed.promise;
    const upgraded = f.connect();
    await until(async () => (await health(f.socket))?.draining);
    allowInitialize.resolve();
    await until(() => existsSync(rejectedInitialize));
    expect(service.exitCode).toBeNull();
    expect(await Promise.race([replied, Bun.sleep(50).then(() => false)])).toBe(false);
    const cancel = new AbortController();
    const queued = first.callTool({
      name: "slack_update_message",
      arguments: { channel_id: "C0123456789", timestamp: "1000.000001", text: "test" },
    }, undefined, { signal: cancel.signal }).catch(() => "canceled");
    await until(() => existsSync(attempts) && readFileSync(attempts, "utf8").endsWith("\n"));
    expect(readFileSync(attempts, "utf8")).toBe("503\n");
    cancel.abort();
    expect(await queued).toBe("canceled");

    finish.resolve();
    expect((await active).serviceVersion).toBe("5.1.0");
    expect(await service.exited).toBe(0);
    const client = await upgraded;
    const replacement = await info(client);
    expect(replacement.serviceVersion).toBe(RELEASE_VERSION);
    expect(replacement.servicePid).not.toBe(service.pid);
    expect((await first.listTools()).tools.map(entry => entry.name)).toContain("mcp_info");
    expect((await info(await late)).servicePid).toBe(replacement.servicePid);
    expect(toolChanges).toBe(1);
    await first.listTools();
    expect(toolChanges).toBe(1);
    expect(readFileSync(attempts, "utf8")).toBe("503\n");
  } finally {
    allowInitialize.resolve();
    finish.resolve();
    await registry.stop(true);
  }
});

const initialize = {
  jsonrpc: "2.0", id: 0, method: "initialize",
  params: { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "test", version: "1.0.0" } },
} as const;

function mcpRequest(session?: string, body?: unknown, method = "POST") {
  return new Request("http://localhost/mcp", {
    method,
    headers: {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      ...session && { "mcp-session-id": session },
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
}

async function sseResult(response: Response) {
  const data = (await response.text()).split("\n").find(line => line.startsWith("data: "));
  if (!data) throw new Error(`Expected SSE data, received HTTP ${response.status}`);
  return JSON.parse(data.slice(6));
}

for (const [name, cancelAt] of [
  ["slack_delete_message", "guard"],
  ["slack_delete_message", "partial body"],
  ["slack_delete_message", "relay disconnect"],
  ["slack_update_message", "session close"],
  ["slack_admin_delete_message", "guard"],
] as const) {
  test.skipIf(!encryptSecrets)(`${name} canceled at ${cancelAt} never dispatches a write`, async () => {
    const f = fixtureWithCredentials();
    const guardRead = Promise.withResolvers<void>();
    const finishRead = Promise.withResolvers<void>();
    const user = "U000000001";
    const workspace = "T000000001";
    const text = "fixture";
    const timestamp = (Date.now() / 1_000).toFixed(6);
    let writes = 0;
    const provider = Bun.serve({
      hostname: "127.0.0.1", port: 0,
      async fetch(req) {
        switch (new URL(req.url).pathname) {
          case "/api/auth.test": return Response.json({ ok: true, user_id: user, team_id: workspace });
          case "/api/users.info": return Response.json({ ok: true, user: { id: user, is_bot: false, is_admin: true } });
          case "/api/conversations.history":
            guardRead.resolve();
            await finishRead.promise;
            return Response.json({ ok: true, messages: [{ ts: timestamp, user, text }] });
          case "/api/chat.delete":
          case "/api/chat.update":
            writes++;
            return Response.json({ ok: true });
          default: return new Response(null, { status: 400 });
        }
      },
    });
    const entry = join(f.root, "guard-service.ts");
    writeFileSync(entry, `
      import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
      const request = fetch;
      globalThis.fetch = (input, options) => request(
        String(input).startsWith("https://slack.com/api/") ?
          new URL(new URL(String(input)).pathname, ${JSON.stringify(provider.url.href)}) : input, options,
      );
      await runService();
    `);
    const service = f.command([], entry);
    const post = (session?: string, message?: unknown, method = "POST") =>
      fetch(mcpRequest(session, message, method), { unix: f.socket });
    const drain = () => fetch("http://localhost/drain", {
      unix: f.socket, method: "POST", headers: { [CLIENT_VERSION_HEADER]: "9999.0.0" },
    });
    try {
      await until(() => health(f.socket));
      const expected_sha256 = createHash("sha256").update(JSON.stringify({
        attachments: [], blocks: [], files: [], text,
      })).digest("hex");
      const message = {
        jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: {
          channel_id: "C000000001", timestamp, expected_text: text, file_ids: ["F000000001"],
          workspace_id: workspace, expected_author: user, expected_sha256, apply: true,
        } },
      };
      if (cancelAt === "relay disconnect") {
        const client = new Client({ name: "disconnect-test", version: "1.0.0" });
        f.clients.push(client);
        const transport = new StdioClientTransport({
          command: process.execPath, args: ["--no-env-file", cli], env: f.env, stderr: "ignore",
        });
        await client.connect(transport);
        const active = client.callTool(message.params).catch(() => "disconnected");
        await guardRead.promise;
        process.kill(transport.pid!, "SIGKILL");
        expect(await active).toBe("disconnected");
        expect((await drain()).status).toBe(202);
        expect(service.exitCode).toBeNull();
        finishRead.resolve();
        expect(await service.exited).toBe(0);
        expect(writes).toBe(0);
        return;
      }
      const first = await post(undefined, initialize);
      const session = first.headers.get("mcp-session-id")!;
      await first.text();
      const cancel = () => post(session, {
        jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: 1 },
      });
      if (cancelAt === "partial body") {
        const socket = createConnection(f.socket);
        try {
          const body = JSON.stringify(message);
          const reply = new Promise<string>((resolve, reject) => {
            let raw = "";
            socket.setEncoding("utf8");
            socket.on("data", chunk => { raw += chunk; });
            socket.on("end", () => resolve(raw));
            socket.on("error", reject);
          });
          const headers = [
            "POST /mcp HTTP/1.1", "Host: localhost", "Connection: close",
            "Content-Type: application/json", "Accept: application/json, text/event-stream",
            `Mcp-Session-Id: ${session}`, `Content-Length: ${Buffer.byteLength(body)}`, "", body[0],
          ].join("\r\n");
          await new Promise<void>((resolve, reject) => {
            socket.write(headers, error => error ? reject(error) : resolve());
          });
          expect((await cancel()).status).toBe(202);
          finishRead.resolve();
          socket.write(body.slice(1));
          expect(await reply).toContain("HTTP/1.1 202");
        } finally {
          socket.destroy();
        }
      } else {
        const active = post(session, message);
        await guardRead.promise;
        const disconnect = cancelAt === "session close";
        const canceled = disconnect ? await post(session, undefined, "DELETE") : await cancel();
        expect(canceled.status).toBe(disconnect ? 409 : 202);
        expect((await active).status).toBe(202);
        finishRead.resolve();
      }
      expect((await drain()).status).toBe(202);
      expect(await service.exited).toBe(0);
      expect(writes).toBe(0);
    } finally {
      finishRead.resolve();
      await provider.stop(true);
    }
  });
}

test("a canceled HTTP call settles while drain waits for its handler, then times out and reopens", async () => {
  const f = fixture();
  const started = Promise.withResolvers<void>();
  const finish = Promise.withResolvers<void>();
  const registry = Bun.serve({
    hostname: "127.0.0.1", port: 0, async fetch() {
      started.resolve();
      await finish.promise;
      return Response.json({ version: RELEASE_VERSION });
    },
  });
  const entry = join(f.root, "serve.ts");
  writeFileSync(entry, `
    import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
    const request = fetch;
    globalThis.fetch = (input, options) => request(
      String(input).startsWith("https://registry.npmjs.org/") ? ${JSON.stringify(registry.url.href)} : input,
      options,
    );
    await runService({ drainTimeoutMs: 600 });
  `);
  f.env.JIYUU_MCP_NO_UPDATE_CHECK = "0";
  const service = f.command([], entry);
  async function post(session?: string, message?: unknown) {
    return fetch(mcpRequest(session, message), { unix: f.socket });
  }
  const reply = { jsonrpc: "2.0", id: 2, method: "ping" };
  try {
    await until(() => health(f.socket));
    const first = await post(undefined, initialize);
    const session = first.headers.get("mcp-session-id")!;
    await first.body!.cancel();
    const active = post(session, { jsonrpc: "2.0", id: 1, method: "tools/call", params: tool });
    await started.promise;
    const drain = () => fetch("http://localhost/drain", {
      unix: f.socket, method: "POST", headers: { [CLIENT_VERSION_HEADER]: "9999.0.0" },
    });
    expect((await drain()).status).toBe(202);
    expect((await post(session, {
      jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: 1 },
    })).status).toBe(202);
    expect((await active).status).toBe(202);
    expect(service.exitCode).toBeNull();
    expect((await post(session, reply)).status).toBe(503);
    await until(async () => (await health(f.socket))?.drainTimedOut);
    expect((await drain()).status).toBe(409);
    expect(await sseResult(await post(session, reply))).toMatchObject({ id: 2, result: {} });
    finish.resolve();
    await until(async () => (await health(f.socket))?.drainTimedOut === false);
    expect((await drain()).status).toBe(202);
    expect(await service.exited).toBe(0);
  } finally {
    finish.resolve();
    await registry.stop(true);
  }
});

test("an idle session stays open while its next request is still arriving", async () => {
  const f = fixture();
  const script = join(f.root, "short-idle.ts");
  writeFileSync(script, `
    import { runService } from ${JSON.stringify(join(import.meta.dir, "service.ts"))};
    await runService({ sessionIdleMs: 250 });
  `);
  f.command([], script);
  await until(() => health(f.socket));
  const first = await fetch(mcpRequest(undefined, initialize), { unix: f.socket });
  const id = first.headers.get("mcp-session-id")!;
  await first.text();

  const client = createConnection(f.socket);
  const ping = { jsonrpc: "2.0", id: 1, method: "ping" };
  const body = JSON.stringify(ping);
  try {
    const reply = new Promise<string>((resolve, reject) => {
      let raw = "";
      client.setEncoding("utf8");
      client.on("data", chunk => { raw += chunk; });
      client.on("end", () => resolve(raw));
      client.on("error", reject);
      client.on("connect", () => client.write([
        "POST /mcp HTTP/1.1", "Host: localhost", "Connection: close",
        "Content-Type: application/json", "Accept: application/json, text/event-stream",
        `Mcp-Session-Id: ${id}`, `Content-Length: ${body.length}`, "", body[0],
      ].join("\r\n")));
    });
    await Bun.sleep(650);
    client.write(body.slice(1));
    expect(await Promise.race([reply, Bun.sleep(1_000).then(() => "")])).toContain('data: {"result":{},"jsonrpc":"2.0","id":1}');
  } finally {
    client.destroy();
  }
  await Bun.sleep(650);
  const expired = await fetch(mcpRequest(id, ping), { unix: f.socket });
  expect(expired.status).toBe(404);
});

test("closing the transport settles its tracked HTTP request", async () => {
  const transport = new WebStandardStreamableHTTPServerTransport({ sessionIdGenerator: () => "test-session" });
  const session = new ServiceSession(transport);
  const server = new Server({ name: "close-test", version: "1.0.0" });
  const started = Promise.withResolvers<void>();
  const finish = Promise.withResolvers<void>();
  server.setRequestHandler(PingRequestSchema, async () => {
    started.resolve();
    await finish.promise;
    return {};
  });
  await server.connect(transport);
  const sdkClose = transport.onclose;
  transport.onclose = () => { session.closedByTransport(); sdkClose?.(); };
  const first = await session.handle(mcpRequest(undefined, initialize), () => {}, initialize);
  await first.text();
  const ping = { jsonrpc: "2.0", id: 1, method: "ping" } as const;
  try {
    const active = session.handle(mcpRequest("test-session", ping), () => {}, ping);
    await started.promise;
    const signal = session.signalFor(ping.id)!;
    expect(signal.aborted).toBe(false);
    expect(session.active).toBe(1);
    await transport.close();
    expect((await active).status).toBe(500);
    expect(session.active).toBe(0);
    expect(signal.aborted).toBe(true);
  } finally {
    finish.resolve();
  }
});

test("a busy session releases completed SDK stream entries", async () => {
  const f = fixture();
  mkdirSync(f.run, { recursive: true, mode: 0o700 });
  const transport = new WebStandardStreamableHTTPServerTransport({
    sessionIdGenerator: () => "test-session",
  });
  const session = new ServiceSession(transport);
  await new Server({ name: "stream-test", version: "1.0.0" }).connect(transport);
  const listener = Bun.serve({
    unix: f.socket,
    async fetch(request) {
      const message = await request.json() as JSONRPCMessage;
      return session.handle(request, () => {}, message);
    },
  });
  try {
    const run = (id?: string, message: unknown = initialize) =>
      fetch(mcpRequest(id, message), { unix: f.socket });
    const response = await run();
    expect((await sseResult(response)).id).toBe(0);
    for (let id = 1; id <= 300; id++) {
      expect((await sseResult(await run("test-session", { jsonrpc: "2.0", id, method: "ping" }))).id).toBe(id);
    }
    expect(session.active).toBe(0);
    // Verify the SDK's bookkeeping too, since JSON mode leaked this map.
    expect(Reflect.get(transport, "_streamMapping").size).toBe(0);
    expect(Reflect.get(transport, "_requestToStreamMapping").size).toBe(0);
  } finally {
    await transport.close();
    await listener.stop(true);
  }
});

test("the bridge module graph excludes the MCP SDK and zod", async () => {
  const build = await Bun.build({ entrypoints: [join(import.meta.dir, "stdio-bridge.ts")], target: "bun", metafile: true });
  expect(build.success).toBe(true);
  const imports = Object.values(build.metafile!.inputs).flatMap(input => input.imports.map(item => item.path));
  for (const path of [...Object.keys(build.metafile!.inputs), ...imports]) {
    expect(path).not.toMatch(/(?:@modelcontextprotocol[/\\]sdk|(?:^|[/\\])zod)(?:$|[/\\])/);
  }
});

test("the client age limit can tighten the service guard without widening it", async () => {
  const f = fixture();
  f.env[EDIT_AGE_ENV] = "4";
  f.command(["serve"]);
  await until(() => health(f.socket));
  f.env[EDIT_AGE_ENV] = "1";
  const tight = await f.connect();
  f.env[EDIT_AGE_ENV] = "336";
  const wide = await f.connect();
  for (const name of ["slack_update_message", "slack_delete_message"]) {
    const check = async (client: Client, age: number) => {
      const result = await client.callTool({
        name,
        arguments: {
          channel_id: "C0123456789", timestamp: ((Date.now() - age * 3_600_000) / 1000).toFixed(6),
          text: "fixture", expected_text: "fixture",
        },
      });
      return JSON.parse((result.content as { text: string }[])[0].text);
    };
    expect(await check(tight, 2)).toMatchObject({ code: "message_too_old", max_age_hours: 1 });
    expect(await check(wide, 5)).toMatchObject({ code: "message_too_old", max_age_hours: 4 });
  }
});

test("an unconfigured bridge keeps its 168-hour age limit against a wider service", async () => {
  const f = fixture();
  f.env[EDIT_AGE_ENV] = "720";
  f.command(["serve"]);
  await until(() => health(f.socket));
  delete f.env[EDIT_AGE_ENV];
  const client = await f.connect();
  const result = await client.callTool({
    name: "slack_delete_message",
    arguments: {
      channel_id: "C0123456789", expected_text: "fixture",
      timestamp: ((Date.now() - 8 * 24 * 3_600_000) / 1_000).toFixed(6),
    },
  });
  expect(JSON.parse((result.content as { text: string }[])[0].text)).toMatchObject({
    code: "message_too_old", max_age_hours: 168,
  });
});

test("each connection has its own protocol session", async () => {
  const f = fixture();
  const service = f.command(["serve"]);
  await until(() => health(f.socket));
  const request = (method: string, id?: string, body?: unknown) =>
    fetch(mcpRequest(id, body, method), { unix: f.socket });
  const [a, b] = await Promise.all([request("POST", undefined, initialize), request("POST", undefined, initialize)]);
  const aId = a.headers.get("mcp-session-id")!;
  const bId = b.headers.get("mcp-session-id")!;
  expect(aId).toBeTruthy();
  expect(bId).toBeTruthy();
  expect(aId).not.toBe(bId);
  await Promise.all([a.body!.cancel(), b.body!.cancel()]);
  expect((await request("DELETE", aId)).status).toBe(200);
  const list = { jsonrpc: "2.0", method: "tools/list", id: 1 };
  expect((await request("POST", aId, list)).status).toBe(404);
  const reply = await request("POST", bId, list);
  expect(await sseResult(reply)).toMatchObject({ id: 1, result: { tools: expect.any(Array) } });
  expect((await health(f.socket))?.pid).toBe(service.pid);
});

test("--standalone keeps stdio local", async () => {
  const f = fixture();
  const client = await f.connect(["--standalone"]);
  expect(await info(client)).toMatchObject({
    mode: "standalone", socketPath: null, servicePid: null,
    serviceVersion: null, clientVersion: RELEASE_VERSION,
  });
  expect(existsSync(f.socket)).toBe(false);
});

function systemdFixture(f: ReturnType<typeof fixture>, script: string, linger = "yes") {
  const ctl = join(f.root, "systemctl");
  const calls = join(f.root, "systemctl.calls");
  const entry = join(f.run, "systemd-entry.ts");
  const unit = join(f.env.XDG_CONFIG_HOME, "systemd/user/slack-mcp.service");
  writeFileSync(ctl, `#!/bin/sh
printf '%s\\n' "$*" >> ${JSON.stringify(calls)}
${script}
`, { mode: 0o700 });
  writeFileSync(join(f.root, "loginctl"), `#!/bin/sh
test "$*" = "show-user ${process.getuid!()} --property=Linger --value" || exit 1
printf '%s\\n' "${linger}"
`, { mode: 0o700 });
  f.env.PATH = `${f.root}:${f.env.PATH}`;
  return { entry, unit, calls: () => readFileSync(calls, "utf8").trim().split("\n") };
}

test.skipIf(process.platform !== "linux")("enables a valid user unit, checks lingering, and starts it on demand", async () => {
  const f = fixture();
  const entryPath = join(f.run, "systemd-entry.ts");
  const { entry, unit, calls } = systemdFixture(f, `
case "$2" in
  is-enabled) echo enabled ;;
  start) ${JSON.stringify(process.execPath)} --no-env-file ${JSON.stringify(entryPath)} serve </dev/null >/dev/null 2>&1 & ;;
esac
`, "no");
  f.env.SLACK_TOKEN = "fixture";
  expect(await f.command(["service", "install"]).exited).toBe(1);
  expect(existsSync(unit)).toBe(false);
  delete f.env.SLACK_TOKEN;
  const install = Bun.spawn([process.execPath, "--no-env-file", cli, "service", "install"], {
    env: f.env, stdout: "pipe", stderr: "ignore",
  });
  expect(await new Response(install.stdout).text()).toContain("stops after logout unless user lingering is enabled");
  expect(await install.exited).toBe(0);
  expect(realpathSync(entry)).toBe(cli);
  expect(readFileSync(unit, "utf8")).toContain("UMask=0077\nRestart=on-failure");
  expect(existsSync(f.socket)).toBe(false);
  const verify = Bun.spawnSync(["systemd-analyze", "verify", unit], { env: f.env });
  expect(verify.exitCode, verify.stderr.toString()).toBe(0);
  expect(verify.stderr.toString()).not.toContain("slack-mcp.service");
  const client = await f.connect();
  expect(await info(client)).toMatchObject({
    mode: "service",
    credentials: { available: false, status: "missing", next_action: expect.stringContaining("--setup") },
  });
  expect(existsSync(join(f.run, "service.log"))).toBe(false);
  expect(calls()).toEqual([
    "--user daemon-reload", "--user enable slack-mcp.service",
    "--user is-enabled slack-mcp.service", "--user start slack-mcp.service",
  ]);
});

test.skipIf(process.platform !== "linux")("a failed unit installation leaves detached startup available", async () => {
  const f = fixture();
  const { unit, calls } = systemdFixture(f, `
case "$2" in
  daemon-reload) exit 1 ;;
  is-enabled) echo disabled; exit 1 ;;
  *) exit 2 ;;
esac
`);
  expect(await f.command(["service", "install"]).exited).toBe(1);
  expect(existsSync(unit)).toBe(true);
  expect((await info(await f.connect())).mode).toBe("service");
  expect(existsSync(join(f.run, "service.log"))).toBe(true);
  expect(calls()).toEqual(["--user daemon-reload", "--user is-enabled slack-mcp.service"]);
});

test.skipIf(process.platform !== "linux")("a failed systemd start falls back to a detached service", async () => {
  const f = fixture();
  const { calls } = systemdFixture(f, `
case "$2" in
  is-enabled) echo enabled ;;
  start) exit 1 ;;
esac
`);
  expect(await f.command(["service", "install"]).exited).toBe(0);
  expect((await info(await f.connect())).mode).toBe("service");
  expect(existsSync(join(f.run, "service.log"))).toBe(true);
  expect(calls()).toEqual([
    "--user daemon-reload", "--user enable slack-mcp.service",
    "--user is-enabled slack-mcp.service", "--user start slack-mcp.service",
  ]);
});

test.skipIf(process.platform !== "linux")("a successful systemctl start falls back if the unit never binds", async () => {
  const f = fixture();
  const { calls } = systemdFixture(f, 'if [ "$2" = is-enabled ]; then echo enabled; fi');
  expect(await f.command(["service", "install"]).exited).toBe(0);
  expect((await info(await f.connect())).mode).toBe("service");
  expect(existsSync(join(f.run, "service.log"))).toBe(true);
  expect(calls().at(-1)).toBe("--user start slack-mcp.service");
});

test.skipIf(process.platform !== "linux")("a managed upgrade waits for the old invocation and leaves a live replacement running", async () => {
  const f = fixture();
  const previous = "123456789abcdef0123456789abcdef0";
  const { oldCli } = await copyOlderRelease(f.root);
  f.env.INVOCATION_ID = previous;
  const old = f.command(["serve"], oldCli);
  delete f.env.INVOCATION_ID;
  await until(() => health(f.socket));

  const shown = join(f.root, "first-show");
  const replacementPid = join(f.root, "replacement-pid");
  const { calls } = systemdFixture(f, `
case "$2" in
  is-enabled) echo enabled ;;
  show)
    if [ ! -f ${JSON.stringify(shown)} ]; then
      touch ${JSON.stringify(shown)}
      printf '%s\\n' ActiveState=deactivating MainPID=1 InvocationID=${previous}
    else
      ${JSON.stringify(process.execPath)} --no-env-file ${JSON.stringify(cli)} serve </dev/null >/dev/null 2>&1 &
      echo "$!" > ${JSON.stringify(replacementPid)}
      i=0
      while [ ! -S ${JSON.stringify(f.socket)} ] && [ "$i" -lt 100 ]; do
        i=$((i + 1))
        sleep 0.02
      done
      printf '%s\\n' ActiveState=active MainPID="$!" InvocationID=replacement
    fi
    ;;
  start|restart) exit 2 ;;
esac
`);
  expect(await f.command(["service", "install"]).exited).toBe(0);
  const state = await info(await f.connect());
  expect(await old.exited).toBe(0);
  expect(state.servicePid).toBe(Number(readFileSync(replacementPid, "utf8")));
  expect(existsSync(join(f.run, "service.log"))).toBe(false);
  expect(calls()).toEqual([
    "--user daemon-reload", "--user enable slack-mcp.service", "--user is-enabled slack-mcp.service",
    "--user show slack-mcp.service --property=MainPID,InvocationID,ActiveState",
    "--user show slack-mcp.service --property=MainPID,InvocationID,ActiveState",
  ]);
});
