import { mkdirSync, mkdtempSync, realpathSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { createInterface } from "node:readline"
import { Readable } from "node:stream"

interface Tool {
  name: string
  description: string
  title?: string
  annotations: { title?: string; readOnlyHint: boolean; destructiveHint: boolean }
  inputSchema: {
    properties?: Record<string, { type?: string | string[] }>
    required?: string[]
  }
}

const [binary, revision] = process.argv.slice(2)
if (!binary || !/^[a-f0-9]{40}$/.test(revision ?? ""))
  throw new Error("Usage: bun mori/scripts/site-manifest.ts /path/to/verified/mori RELEASE_COMMIT")

const directory = mkdtempSync(join(tmpdir(), "mori-manifest."))
let stop: (() => Promise<void>) | undefined
try {
  const cache = join(directory, "cache")
  const runtime = join(realpathSync(directory), "rt")
  if (process.geteuid) {
    // Mori adds a per-user directory and a socket name containing the instance key.
    const socket = join(runtime, `cbm-daemon-${process.geteuid()}`, "cbm-0000000000000000.sock")
    const capacity = process.platform === "darwin" ? 104 : 108
    if (Buffer.byteLength(socket) >= capacity)
      throw new Error(
        "Mori's isolated Unix socket path is too long. Set TMPDIR to a shorter private directory.",
      )
  }
  for (const path of [cache, runtime]) mkdirSync(path, { mode: 0o700 })
  const env = { ...process.env, CBM_CACHE_DIR: cache, CBM_RUNTIME_DIR: runtime }

  const child = (() => {
    try {
      return Bun.spawn([binary], {
        env,
        stdin: "pipe",
        stdout: "pipe",
        stderr: "inherit",
        timeout: 20_000,
        killSignal: "SIGKILL",
      })
    } catch (error) {
      throw new Error(`Could not start Mori for initialize: ${error}`, { cause: error })
    }
  })()
  const reader = createInterface({ input: Readable.from(child.stdout) })
  stop = async () => {
    reader.close()
    child.kill("SIGKILL")
    await child.exited
    try {
      Bun.spawnSync([binary, "daemon", "stop"], {
        env,
        stdout: "ignore",
        stderr: "ignore",
        timeout: 5_000,
      })
    } catch {
      // The isolated daemon may already have stopped when its client disconnected.
    }
  }

  const lines = reader[Symbol.asyncIterator]()
  let id = 0

  async function send(method: string, params: object, requestId?: number) {
    try {
      const message = JSON.stringify({ jsonrpc: "2.0", method, params, id: requestId })
      await child.stdin.write(message + "\n")
      await child.stdin.flush()
    } catch (error) {
      throw new Error(`Mori write failed during ${method}: ${error}`, { cause: error })
    }
  }

  async function request<T>(method: string, params: object): Promise<T> {
    await send(method, params, ++id)
    const line = await lines.next().catch((error: unknown) => {
      throw new Error(`Mori read failed during ${method}: ${error}`, { cause: error })
    })
    if (line.done) throw new Error(`Mori closed the stream during ${method}`)
    const response = JSON.parse(line.value)
    if (response.id !== id || response.error || !response.result)
      throw new Error(`Invalid ${method} reply: ${line.value}`)
    return response.result
  }

  const { serverInfo } = await request<{ serverInfo: { name: string; version: string } }>("initialize", {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "jiyuu-site-manifest", version: "1" },
  })
  if (serverInfo.name !== "mori-graph" || !/^\d+\.\d+\.\d+$/.test(serverInfo.version))
    throw new Error("Expected the Mori MCP server from a stable release")
  await send("notifications/initialized", {})

  const cursors = new Set<string>()
  const inventory: Tool[] = []
  let cursor: string | undefined
  do {
    const page: { tools: Tool[]; nextCursor?: string } = await request("tools/list", cursor ? { cursor } : {})
    inventory.push(...page.tools)
    cursor = page.nextCursor
    if (cursor && cursors.has(cursor)) throw new Error("Mori repeated a tools/list cursor")
    if (cursor) cursors.add(cursor)
  } while (cursor)

  const tools = inventory.map((tool) => {
    const { readOnlyHint, destructiveHint } = tool.annotations
    if (typeof readOnlyHint !== "boolean" || typeof destructiveHint !== "boolean")
      throw new Error(`Missing access annotations for ${tool.name}`)
    return {
      name: tool.name,
      title: tool.title ?? tool.annotations.title ?? tool.name.replaceAll("_", " "),
      description: tool.description,
      readOnly: readOnlyHint,
      destructive: destructiveHint,
      params: Object.entries(tool.inputSchema.properties ?? {}).map(([name, schema]) => ({
        name,
        type: Array.isArray(schema.type) ? schema.type.join(" | ") : schema.type ?? "any",
        required: tool.inputSchema.required?.includes(name) ?? false,
      })),
    }
  })
  if (tools.length === 0 || new Set(tools.map((tool) => tool.name)).size !== tools.length)
    throw new Error("Mori returned an empty tool list or duplicate tool names")
  const readOnlyCount = tools.filter((tool) => tool.readOnly).length
  console.log(JSON.stringify({
    schemaVersion: 1,
    folder: "mori",
    slug: "mori-mcp",
    title: "Mori",
    description: "Query a local code graph for callers, dependencies, and links between repositories.",
    registry: "github",
    package: "mori",
    version: serverInfo.version,
    installCommand: "/absolute/path/to/mori",
    runtime: "Linux or macOS · native binary",
    license: "MIT",
    sourceUrl: "https://github.com/Unique-Divine/jiyuu/tree/main/mori",
    registryUrl: `https://github.com/Unique-Divine/jiyuu/releases/tag/mori/v${serverInfo.version}`,
    envVars: [],
    toolCount: tools.length,
    readOnlyCount,
    writeCount: tools.length - readOnlyCount,
    tools,
    installMarkdown: "Download the release for your platform and register the installed binary as mori-graph.",
    generatedFrom: { revision },
  }, null, 2))
} finally {
  try {
    await stop?.()
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}
