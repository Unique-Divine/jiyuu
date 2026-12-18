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
