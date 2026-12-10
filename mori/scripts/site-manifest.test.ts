import { afterEach, expect, test } from "bun:test"
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

const roots: string[] = []
const tag = "mori/v1.2.3"
const revision = "a".repeat(40)
const fixtureFiles = ["gh", "mori", "release.tar.gz"]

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
  const archive = join(root, "release.tar.gz")
  const pack = Bun.spawnSync(["tar", "-czf", archive, "-C", root, "mori"])
  if (pack.exitCode !== 0) throw new Error(pack.stderr.toString())
  writeFileSync(
    join(root, "gh"),
    `#!${process.execPath}
import { realpathSync, unlinkSync } from "node:fs"
const [command, action, archive, ...args] = process.argv.slice(2)
if (command !== "attestation" || action !== "verify" || !archive.endsWith("/release.tar.gz") ||
    JSON.stringify(args) !== JSON.stringify([
      "--repo", "Unique-Divine/jiyuu", "--signer-workflow",
      "Unique-Divine/jiyuu/.github/workflows/mori-release.yml",
      "--source-ref", "refs/tags/${tag}", "--format", "json",
    ])) process.exit(2)
if (process.env.ATTESTATION_SCENARIO === "digest") {
  console.error("digest mismatch")
  process.exit(1)
}
if (process.env.ATTESTATION_SCENARIO === "remove-original") {
  if (realpathSync(archive) === realpathSync(process.env.ORIGINAL_ARCHIVE)) process.exit(3)
  unlinkSync(process.env.ORIGINAL_ARCHIVE)
}
console.log(JSON.stringify([{
  verificationResult: { statement: { predicate: { buildDefinition: {
    resolvedDependencies: [{
      uri: "git+https://github.com/Unique-Divine/jiyuu@refs/tags/${tag}",
      digest: { gitCommit: process.env.ATTESTATION_SCENARIO === "source" ? "" : "${revision}" },
    }],
  } } } },
}]))
`,
    { mode: 0o700 },
  )
  return { root, archive, witness: join(root, "calls") }
}

afterEach(() => {
  for (const root of roots.splice(0))
    rmSync(root, { recursive: true, force: true })
})

function run(
  archive: string,
  temp: string,
  witness: string,
  attestationScenario = "",
) {
  const root = join(witness, "..")
  return Bun.spawnSync(
    [process.execPath, join(import.meta.dir, "site-manifest.ts"), archive, tag],
    {
      env: {
        ...process.env,
        PATH: `${root}:${process.env.PATH}`,
        TMPDIR: temp,
        TMP: temp,
        TEMP: temp,
        WITNESS: witness,
        NO_COLOR: "1",
        FORCE_COLOR: "0",
        ATTESTATION_SCENARIO: attestationScenario,
        ORIGINAL_ARCHIVE: archive,
      },
      stdout: "pipe",
      stderr: "pipe",
      timeout: 4_000,
    },
  )
}

test("rejects a missing archive and removes the isolated directory", () => {
  const { root, witness } = fixture("")
  const result = run(join(root, "missing"), root, witness)
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toContain("ENOENT")
  expect(readdirSync(root).sort()).toEqual(fixtureFiles)
})

test("rejects an unattested archive before starting Mori", () => {
  const { root, archive, witness } = fixture("")
  const result = run(archive, root, witness, "digest")
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toContain(
    "Mori release attestation verification failed: digest mismatch",
  )
  expect(existsSync(witness)).toBe(false)
  expect(readdirSync(root).sort()).toEqual(fixtureFiles)
})

test("rejects a verified response without the release source commit", () => {
  const { root, archive, witness } = fixture("")
  const result = run(archive, root, witness, "source")
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toContain(
    "Mori release attestation did not identify one source commit",
  )
  expect(existsSync(witness)).toBe(false)
  expect(readdirSync(root).sort()).toEqual(fixtureFiles)
})

test("reports a closed child stream and stops its daemon before cleanup", async () => {
  const { root, archive, witness } = fixture("process.exit(0)")
  const result = run(archive, root, witness)
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toMatch(
    /Mori (closed the stream|write failed) during initialize/,
  )
  expect(await Bun.file(witness).text()).toBe("start\nstop\n")
  expect(readdirSync(root).sort()).toEqual(["calls", ...fixtureFiles])
})

test("rejects an overlong socket path before spawning Mori", () => {
  if (!process.geteuid) return
  const { root, archive, witness } = fixture("")
  const temp = join(root, "x".repeat(100))
  mkdirSync(temp)
  const result = run(archive, temp, witness)
  expect(result.exitCode).toBe(1)
  expect(result.stderr.toString()).toContain(
    "isolated Unix socket path is too long",
  )
  expect(existsSync(witness)).toBe(false)
  expect(readdirSync(temp)).toEqual([])
})

test("reads the tool inventory from the verified copy after the original disappears", async () => {
  const { root, archive, witness } = fixture(`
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
  const result = run(archive, root, witness, "remove-original")
  expect(result.stderr.toString()).toBe("")
  expect(result.exitCode).toBe(0)
  expect(JSON.parse(result.stdout.toString())).toMatchObject({
    version: "1.2.3",
    toolCount: 1,
    readOnlyCount: 1,
    generatedFrom: { revision },
  })
  expect(await Bun.file(witness).text()).toBe("start\nstop\n")
  expect(readdirSync(root).sort()).toEqual(["calls", "gh", "mori"])
})
