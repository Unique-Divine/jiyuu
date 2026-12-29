import { expect, it } from "bun:test"
import { mkdtempSync, rmSync, readFileSync, statSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { Client } from "@modelcontextprotocol/sdk/client/index.js"
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js"
import { credentialFixture } from "./test-support/encryptedCredentials.js"

it("cold concurrent relays and a warm relay share one daemon", async () => {
  const root = mkdtempSync(join(tmpdir(), "discord-daemon-"))
  const entry = join(import.meta.dir, "index.ts")
  const socket = join(root, "discord-mcp/run/mcp.sock")
  const env = {
    ...credentialFixture(root, "fixture-token"),
    HOME: root,
    BUN_OPTIONS: "--preload=" + join(import.meta.dir, "test-support/discordLogin.ts"),
    FIXTURE_AUTO_READY: "1",
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  }
  const clients = [0, 1, 2].map(i => new Client({ name: String(i), version: "1" }))
  async function connect(i: number) {
    await clients[i].connect(new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", entry, ...(i === 1 ? ["--transport", "stdio"] : [])],
      cwd: root, env, stderr: "inherit",
    }))
    const tools = await clients[i].listTools()
    expect(tools.tools.some(tool => tool.name === "discord_login")).toBe(false)
  }
  let pid: number | undefined
  try {
    await Promise.all([connect(0), connect(1)])
    await connect(2)
    const health = await fetch("http://localhost/health", { unix: socket })
    const status = await health.json() as { pid: number; ready: boolean }
    pid = status.pid
    expect(status.ready).toBe(true)
    expect(statSync(socket).mode & 0o777).toBe(0o600)
    const results = await Promise.all(clients.map(client => client.callTool({ name: "mcp_info" })))
    for (const result of results) {
      expect(JSON.stringify(result)).toContain(`"daemonPid": ${pid}`.replaceAll('"', '\\"'))
    }
    expect(readFileSync(join(root, "discord-mcp/run/service.log"), "utf8").match(/fixture login started/g)).toHaveLength(1)
    process.kill(pid, "SIGTERM")
    for (let i = 0; i < 100; i++) {
      try { await fetch("http://localhost/health", { unix: socket }) } catch { break }
      await Bun.sleep(20)
    }
    // The previous session may be gone; any uncertain response is surfaced.
    await clients[0].listTools().catch(() => {})
    expect((await clients[0].listTools()).tools.length).toBeGreaterThan(0)
    const restarted = await fetch("http://localhost/health", { unix: socket })
    const newPid = (await restarted.json() as { pid: number }).pid
    expect(newPid).not.toBe(pid)
    pid = newPid
  } finally {
    await Promise.all(clients.map(client => client.close()))
    if (!pid) {
      try {
        const response = await fetch("http://localhost/health", { unix: socket })
        pid = (await response.json() as { pid: number }).pid
      } catch {}
    }
    if (pid) process.kill(pid, "SIGTERM")
    rmSync(root, { recursive: true, force: true })
  }
}, 20_000)

it("rejects conflicting legacy credentials and unrelated socket files", async () => {
  const root = mkdtempSync(join(tmpdir(), "discord-unsafe-"))
  const { mkdirSync, writeFileSync } = await import("node:fs")
  const entry = join(import.meta.dir, "index.ts")
  const env = { ...credentialFixture(root, "fixture-token"), HOME: root, JIYUU_MCP_NO_UPDATE_CHECK: "1" }
  try {
    const conflict = Bun.spawn([process.execPath, "--no-env-file", entry, "--transport", "stdio"], {
      env: { ...env, DISCORD_TOKEN: "different-fixture-token" }, stdin: "ignore", stderr: "pipe", stdout: "ignore",
    })
    expect(await conflict.exited).toBe(1)
    expect(await new Response(conflict.stderr).text()).toContain("profile differs")
    const run = join(root, "discord-mcp/run")
    mkdirSync(run, { recursive: true, mode: 0o700 })
    const socket = join(run, "mcp.sock")
    writeFileSync(socket, "unrelated", { mode: 0o600 })
    const daemon = Bun.spawn([process.execPath, "--no-env-file", entry, "serve"], {
      env, stdin: "ignore", stderr: "pipe", stdout: "ignore",
    })
    expect(await daemon.exited).toBe(1)
    expect(readFileSync(socket, "utf8")).toBe("unrelated")
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

it("replaces an older daemon and prevents an older relay from downgrading it", async () => {
  const { cpSync, mkdirSync, symlinkSync, writeFileSync } = await import("node:fs")
  const root = mkdtempSync(join(tmpdir(), "discord-upgrade-"))
  const older = join(root, "older")
  const packageRoot = join(import.meta.dir, "..")
  mkdirSync(older)
  cpSync(import.meta.dir, join(older, "src"), { recursive: true })
  const pkg = JSON.parse(readFileSync(join(packageRoot, "package.json"), "utf8"))
  writeFileSync(join(older, "package.json"), JSON.stringify({ ...pkg, version: "2.0.9" }))
  symlinkSync(join(packageRoot, "node_modules"), join(older, "node_modules"))
  const env = {
    ...credentialFixture(root, "fixture-token"),
    HOME: root,
    BUN_OPTIONS: "--preload=" + join(import.meta.dir, "test-support/discordLogin.ts"),
    FIXTURE_AUTO_READY: "1",
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  }
  const socket = join(root, "discord-mcp/run/mcp.sock")
  const clients: Client[] = []
  async function connect(entry: string) {
    const client = new Client({ name: "upgrade fixture", version: "1" })
    clients.push(client)
    await client.connect(new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", entry], env, cwd: root, stderr: "inherit",
    }))
    return client
  }
  async function health() {
    return await (await fetch("http://localhost/health", { unix: socket })).json() as { pid: number; version: string }
  }
  try {
    const old = await connect(join(older, "src/index.ts"))
    const previous = await health()
    expect(previous.version).toBe("2.0.9")
    await connect(join(import.meta.dir, "index.ts"))
    const current = await health()
    expect(current.version).toBe(pkg.version)
    expect(current.pid).not.toBe(previous.pid)
    await old.listTools().catch(() => {})
    expect((await old.listTools()).tools.length).toBeGreaterThan(0)
    await connect(join(older, "src/index.ts"))
    expect((await health()).pid).toBe(current.pid)
  } finally {
    await Promise.all(clients.map(client => client.close()))
    try { process.kill((await health()).pid, "SIGTERM") } catch {}
    rmSync(root, { recursive: true, force: true })
  }
}, 20_000)

it("shared HTTP and stdio clients use the same daemon", async () => {
  const { StreamableHTTPClientTransport } = await import("@modelcontextprotocol/sdk/client/streamableHttp.js")
  const { freePort } = await import("./test-support/httpEntrypoint.js")
  const root = mkdtempSync(join(tmpdir(), "discord-dual-"))
  const entry = join(import.meta.dir, "index.ts")
  const port = freePort()
  const env = {
    ...credentialFixture(root, "fixture-token"),
    HOME: root,
    FIXTURE_AUTO_READY: "1",
    BUN_OPTIONS: "--preload=" + join(import.meta.dir, "test-support/discordLogin.ts"),
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  }
  const daemon = Bun.spawn([process.execPath, "--no-env-file", entry, "--transport", "http", "--shared", "--port", String(port)], {
    env, cwd: root, stdin: "ignore", stderr: "pipe", stdout: "ignore",
  })
  const http = new Client({ name: "http", version: "1" })
  const relay = new Client({ name: "relay", version: "1" })
  try {
    const endpoint = "http://127.0.0.1:" + port
    let ready = false
    for (let i = 0; i < 100; i++) {
      try {
        const response = await fetch(endpoint + "/healthz")
        ready = response.ok
        await response.body?.cancel()
        if (ready) break
      } catch {}
      await Bun.sleep(25)
    }
    expect(ready).toBe(true)
    await Promise.all([
      http.connect(new StreamableHTTPClientTransport(new URL(endpoint + "/mcp"))),
      relay.connect(new StdioClientTransport({ command: process.execPath, args: ["--no-env-file", entry], env, cwd: root, stderr: "inherit" })),
    ])
    for (const client of [http, relay]) {
      const result = await client.callTool({ name: "mcp_info" })
      expect(JSON.stringify(result)).toContain(`"daemonPid": ${daemon.pid}`.replaceAll('"', '\\"'))
    }
  } finally {
    await Promise.all([http.close(), relay.close()])
    daemon.kill("SIGTERM")
    await daemon.exited
    expect((await new Response(daemon.stderr).text()).match(/fixture login started/g)).toHaveLength(1)
    rmSync(root, { recursive: true, force: true })
  }
}, 15_000)

it("reports a lost write response as uncertain without replaying it", async () => {
  const root = mkdtempSync(join(tmpdir(), "discord-write-"))
  const socket = join(root, "discord-mcp/run/mcp.sock")
  const log = join(root, "discord-mcp/run/service.log")
  const entry = join(import.meta.dir, "index.ts")
  const env = {
    ...credentialFixture(root, "fixture-token"),
    HOME: root,
    BUN_OPTIONS: "--preload=" + join(import.meta.dir, "test-support/discordLogin.ts"),
    FIXTURE_AUTO_READY: "1",
    FIXTURE_BLOCK_SEND: "1",
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  }
  const client = new Client({ name: "write fixture", version: "1" })
  async function health() {
    return await (await fetch("http://localhost/health", { unix: socket })).json() as { pid: number }
  }
  try {
    await client.connect(new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", entry], cwd: root, env, stderr: "inherit",
    }))
    const write = client.callTool({
      name: "discord_send", arguments: { channelId: "123456789012345678", message: "synthetic" },
    }).then(() => "", error => String(error))
    for (let i = 0; i < 100; i++) {
      if (readFileSync(log, "utf8").includes("fixture send dispatched")) break
      await Bun.sleep(20)
    }
    expect(readFileSync(log, "utf8")).toContain("fixture send dispatched")
    process.kill((await health()).pid, "SIGKILL")
    expect(await write).toContain("lost the response")
    expect((await client.listTools()).tools.length).toBeGreaterThan(0)
    expect(readFileSync(log, "utf8").match(/fixture send dispatched/g)).toHaveLength(1)
  } finally {
    await client.close()
    try { process.kill((await health()).pid, "SIGTERM") } catch {}
    rmSync(root, { recursive: true, force: true })
  }
}, 15_000)

it("an expired drain preserves canceled but executing calls", async () => {
  const root = mkdtempSync(join(tmpdir(), "discord-drain-"))
  const socket = join(root, "discord-mcp/run/mcp.sock")
  const log = join(root, "discord-mcp/run/service.log")
  const entry = join(import.meta.dir, "index.ts")
  const env = {
    ...credentialFixture(root, "fixture-token"),
    HOME: root,
    BUN_OPTIONS: "--preload=" + join(import.meta.dir, "test-support/discordLogin.ts"),
    FIXTURE_AUTO_READY: "1",
    FIXTURE_BLOCK_SEND: "1",
    FIXTURE_DRAIN_CLOCK: "1",
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  }
  const client = new Client({ name: "drain fixture", version: "1" })
  const controller = new AbortController()
  async function health() {
    return await (await fetch("http://localhost/health", { unix: socket })).json() as {
      pid: number; ready: boolean; draining: boolean; drainTimedOut: boolean
    }
  }
  try {
    await client.connect(new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", entry], cwd: root, env, stderr: "inherit",
    }))
    const write = client.callTool({
      name: "discord_send", arguments: { channelId: "123456789012345678", message: "synthetic" },
    }, undefined, { signal: controller.signal }).catch(() => {})
    for (let i = 0; i < 100; i++) {
      if (readFileSync(log, "utf8").includes("fixture send dispatched")) break
      await Bun.sleep(20)
    }
    expect(readFileSync(log, "utf8")).toContain("fixture send dispatched")
    controller.abort()
    await write
    const previous = await health()
    const drain = await fetch("http://localhost/drain", {
      unix: socket, method: "POST", headers: { "x-discord-mcp-client-version": "99.0.0" },
    })
    expect(drain.status).toBe(202)
    process.kill(previous.pid, "SIGWINCH")
    for (let i = 0; i < 100; i++) {
      if ((await health()).drainTimedOut) break
      await Bun.sleep(20)
    }
    expect(await health()).toMatchObject({ pid: previous.pid, ready: true, draining: false, drainTimedOut: true })
    expect(readFileSync(log, "utf8")).not.toContain("fixture send settled")
    process.kill(previous.pid, "SIGUSR1")
    for (let i = 0; i < 100; i++) {
      if (!(await health()).drainTimedOut) break
      await Bun.sleep(20)
    }
    expect(await health()).toMatchObject({ pid: previous.pid, ready: true, drainTimedOut: false })
    expect(readFileSync(log, "utf8")).toContain("fixture send settled")
  } finally {
    await client.close()
    try { process.kill((await health()).pid, "SIGTERM") } catch {}
    rmSync(root, { recursive: true, force: true })
  }
}, 15_000)

it("imports a legacy credential with closed stdin and diagnoses missing profiles", async () => {
  const root = mkdtempSync(join(tmpdir(), "discord-migration-"))
  const entry = join(import.meta.dir, "index.ts")
  const env = {
    ...credentialFixture(root),
    HOME: root,
    BUN_OPTIONS: "--preload=" + join(import.meta.dir, "test-support/discordLogin.ts"),
    FIXTURE_VERIFY_TOKEN: "1",
    JIYUU_MCP_NO_UPDATE_CHECK: "1",
  }
  try {
    const missing = Bun.spawn([process.execPath, "--no-env-file", entry, "serve"], {
      env, cwd: root, stdin: "ignore", stderr: "pipe", stdout: "ignore",
    })
    expect(await missing.exited).toBe(1)
    expect(await new Response(missing.stderr).text()).toContain("--setup")
    const migration = Bun.spawn([process.execPath, "--no-env-file", entry, "--transport", "stdio"], {
      env: { ...env, DISCORD_TOKEN: "fixture-token" }, cwd: root, stdin: "ignore", stderr: "pipe", stdout: "ignore",
    })
    expect(await migration.exited).toBe(0)
    expect(readFileSync(join(root, "discord-mcp/secrets/discord-token"), "utf8")).toBe("fixture-token")
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
}, 15_000)

it("finds an enabled user service without inherited systemd bus variables", async () => {
  if (process.platform !== "linux") return
  const { mkdirSync, writeFileSync } = await import("node:fs")
  const root = mkdtempSync(join(tmpdir(), "discord-managed-"))
  const profile = join(root, ".boku")
  mkdirSync(profile, { mode: 0o700 })
  const env = { ...credentialFixture(profile), HOME: root, JIYUU_MCP_NO_UPDATE_CHECK: "1" }
  // The fake manager only recognizes clients that supply the missing runtime path.
  writeFileSync(join(profile, "systemctl"), `#!/bin/sh
test "$XDG_RUNTIME_DIR" = "/run/user/$(id -u)" || exit 1
test "$DBUS_SESSION_BUS_ADDRESS" = "unix:path=$XDG_RUNTIME_DIR/bus" || exit 1
test "$2" = "is-enabled"
`, { mode: 0o700 })
  const client = new Client({ name: "managed fixture", version: "1" })
  try {
    const transport = new StdioClientTransport({
      command: process.execPath, args: ["--no-env-file", join(import.meta.dir, "index.ts")],
      env, cwd: root, stderr: "pipe",
    })
    const stderr = new Promise<string>(resolve => {
      let text = ""
      transport.stderr?.on("data", chunk => { text += String(chunk) })
      transport.stderr?.on("end", () => resolve(text))
    })
    await expect(client.connect(transport)).rejects.toThrow()
    expect(await stderr).toContain("managed service could not start")
  } finally {
    await client.close()
    rmSync(root, { recursive: true, force: true })
  }
}, 10_000)
