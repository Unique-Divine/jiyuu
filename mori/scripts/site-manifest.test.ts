import { afterEach, expect, test } from "bun:test"
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

const roots: string[] = []

function fixture(server: string) {
  const root = mkdtempSync(join(tmpdir(), "sm."))
  roots.push(root)
  const binary = join(root, "mori")
  writeFileSync(
    binary,
    `#!${process.execPath}
import { appendFileSync } from "node:fs"
appendFileSync(process.env.WITNESS, (process.argv[2] === "daemon" ? "stop" : "start") + "\\n")
if (process.argv[2] === "daemon") process.exit(0)
${server}
`,
    { mode: 0o700 },
  )
  return { root, binary, witness: join(root, "calls") }
}

afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})

function run(binary: string, temp: string, witness: string) {
  return Bun.spawnSync(
    [process.execPath, join(import.meta.dir, "site-manifest.ts"), binary, "a".repeat(40)],
    {
      env: { ...process.env, TMPDIR: temp, TMP: temp, TEMP: temp, WITNESS: witness },
      stdout: "pipe",
      stderr: "pipe",
      timeout: 4_000,
    },
  )
}

test("reports a missing executable and removes the isolated directory", () => {
  const { root, witness } = fixture("")
  const result = run(join(root, "missing"), root, witness)
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toContain("Could not start Mori for initialize")
  expect(readdirSync(root)).toEqual(["mori"])
})

test("reports a closed child stream and stops its daemon before cleanup", async () => {
  const { root, binary, witness } = fixture("process.exit(0)")
  const result = run(binary, root, witness)
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toMatch(/Mori (closed the stream|write failed) during initialize/)
  expect(await Bun.file(witness).text()).toBe("start\nstop\n")
  expect(readdirSync(root).sort()).toEqual(["calls", "mori"])
})

test("rejects an overlong socket path before spawning Mori", () => {
  if (!process.geteuid) return
  const { root, binary, witness } = fixture("")
  const temp = join(root, "x".repeat(100))
  mkdirSync(temp)
  const result = run(binary, temp, witness)
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toContain("isolated Unix socket path is too long")
  expect(existsSync(witness)).toBe(false)
  expect(readdirSync(temp)).toEqual([])
})

test("reads the tool inventory and cleans up on success", async () => {
  const { root, binary, witness } = fixture(`
import { createInterface } from "node:readline"
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method } = JSON.parse(line)
  if (method === "initialize") {
    console.log(JSON.stringify({ id, result: { serverInfo: { name: "mori-graph", version: "1.2.3" } } }))
  }
  if (method === "tools/list") {
    const tools = [{ name: "read_item", annotations: { readOnlyHint: true, destructiveHint: false }, inputSchema: {} }]
    console.log(JSON.stringify({ id, result: { tools } }))
  }
}
`)
  const result = run(binary, root, witness)
  expect(result.stderr.toString()).toBe("")
  expect(result.exitCode).toBe(0)
  expect(JSON.parse(result.stdout.toString())).toMatchObject({
    version: "1.2.3",
    toolCount: 1,
    readOnlyCount: 1,
    generatedFrom: { revision: "a".repeat(40) },
  })
  expect(await Bun.file(witness).text()).toBe("start\nstop\n")
  expect(readdirSync(root).sort()).toEqual(["calls", "mori"])
})
