import { afterEach, expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import {
  chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync,
  realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { RELEASE_VERSION } from "../lib/public-metadata.ts";

const cli = join(import.meta.dir, "cli.ts");
const tool = { name: "mcp_info" };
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
  const env = {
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
  async function connect(args: string[] = [], entry = cli) {
    const client = new Client({ name: "slack-service-test", version: "1.0.0" });
    clients.push(client);
    await client.connect(new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", entry, ...args], env, stderr: "inherit",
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
    if (response.ok) return await response.json() as { pid: number; version: string; draining: boolean };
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

test("a newer client drains the older service after its active request completes", async () => {
  const f = fixture();
  const old = join(f.root, "old");
  mkdirSync(old);
  cpSync(join(import.meta.dir, "../lib"), join(old, "lib"), { recursive: true });
  cpSync(import.meta.dir, join(old, "src"), { recursive: true });
  symlinkSync(join(import.meta.dir, "../node_modules"), join(old, "node_modules"));
  const pkg = await Bun.file(join(import.meta.dir, "../package.json")).json();
  writeFileSync(join(old, "package.json"), JSON.stringify({ ...pkg, version: "5.1.0" }));
  const oldCli = join(old, "src", "cli.ts");
  const started = Promise.withResolvers<void>();
  const finish = Promise.withResolvers<void>();
  const registry = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch() {
      started.resolve();
      await finish.promise;
      return Response.json({ version: "5.1.0" });
    },
  });
  // Redirect only the external registry to a loopback server that can hold the real tool call open.
  const preload = join(old, "registry.ts");
  writeFileSync(preload, `
    const request = fetch;
    globalThis.fetch = (input, options) => request(
      String(input).startsWith("https://registry.npmjs.org/") ? ${JSON.stringify(registry.url.href)} : input,
      options,
    );
  `);
  f.env.JIYUU_MCP_NO_UPDATE_CHECK = "0";
  const service = Bun.spawn([process.execPath, "--no-env-file", "--preload", preload, oldCli, "serve"], {
    env: f.env, stdout: "ignore", stderr: "ignore",
  });
  f.children.push(service);
  try {
    await until(() => health(f.socket));
    f.env.JIYUU_MCP_NO_UPDATE_CHECK = "1";
    const first = await f.connect([], oldCli);
    const active = info(first);
    const replied = active.then(() => true);
    await Promise.race([started.promise, Bun.sleep(3_000).then(() => { throw new Error("Registry call did not start"); })]);
    const upgraded = f.connect();
    await until(async () => (await health(f.socket))?.draining);
    expect(service.exitCode).toBeNull();
    expect(await Promise.race([replied, Bun.sleep(50).then(() => false)])).toBe(false);
    finish.resolve();
    expect((await active).serviceVersion).toBe("5.1.0");
    expect(await service.exited).toBe(0);
    const client = await upgraded;
    const replacement = await info(client);
    expect(replacement.serviceVersion).toBe(RELEASE_VERSION);
    expect(replacement.servicePid).not.toBe(service.pid);
    expect(await info(first)).toMatchObject({ servicePid: replacement.servicePid, clientVersion: "5.1.0" });
  } finally {
    finish.resolve();
    await registry.stop(true);
  }
});

test("each connection has its own protocol session", async () => {
  const f = fixture();
  const service = f.command(["serve"]);
  await until(() => health(f.socket));
  const headers = { "content-type": "application/json", accept: "application/json, text/event-stream" };
  async function request(method: string, id?: string, body?: unknown) {
    return fetch("http://localhost/mcp", {
      unix: f.socket,
      method,
      headers: { ...headers, ...id && { "mcp-session-id": id } },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }
  const initialize = {
    jsonrpc: "2.0", id: 0, method: "initialize",
    params: { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "test", version: "1.0.0" } },
  };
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
  expect(await reply.json()).toMatchObject({ id: 1, result: { tools: expect.any(Array) } });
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

test.skipIf(process.platform !== "linux")("installs a valid user unit and starts it through systemctl", async () => {
  const f = fixture();
  const ctl = join(f.root, "systemctl");
  const calls = join(f.root, "systemctl.calls");
  const entry = join(f.run, "systemd-entry.ts");
  const unit = join(f.env.XDG_CONFIG_HOME, "systemd/user/slack-mcp.service");
  writeFileSync(ctl, `#!/bin/sh
printf '%s\\n' "$*" >> ${JSON.stringify(calls)}
if [ "$2" = start ]; then
  ${JSON.stringify(process.execPath)} --no-env-file ${JSON.stringify(entry)} serve </dev/null >/dev/null 2>&1 &
fi
`, { mode: 0o700 });
  f.env.PATH = `${f.root}:${f.env.PATH}`;
  expect(await f.command(["service", "install"]).exited).toBe(0);
  expect(realpathSync(entry)).toBe(cli);
  expect(readFileSync(unit, "utf8")).toContain("UMask=0077\nRestart=on-failure");
  expect(existsSync(f.socket)).toBe(false);
  const verify = Bun.spawnSync(["systemd-analyze", "verify", unit], { env: f.env });
  expect(verify.exitCode, verify.stderr.toString()).toBe(0);
  expect(verify.stderr.toString()).not.toContain("slack-mcp.service");
  const client = await f.connect();
  expect((await info(client)).mode).toBe("service");
  expect(existsSync(join(f.run, "service.log"))).toBe(false);
  expect(readFileSync(calls, "utf8").trim().split("\n")).toEqual([
    "--user daemon-reload", "--user enable slack-mcp.service", "--user start slack-mcp.service",
  ]);
});
