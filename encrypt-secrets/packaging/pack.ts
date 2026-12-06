import { createHash } from "node:crypto"
import {
  chmod,
  copyFile,
  mkdir,
  mkdtemp,
  readFile,
  writeFile,
} from "node:fs/promises"
import { join, resolve } from "node:path"

const targets = [
  "linux-x64",
  "linux-arm64",
  "darwin-x64",
  "darwin-arm64",
] as const
const [version, binaries, output] = Bun.argv.slice(2)
if (!/^\d+\.\d+\.\d+$/.test(version ?? "") || !binaries || !output) {
  throw new Error("Usage: bun pack.ts VERSION VERIFIED_BINARY_DIR OUTPUT_DIR")
}

const assets = resolve(binaries)
const dist = resolve(output)
await mkdir(dist, { recursive: true })
const stage = await mkdtemp(join(dist, "package-stage-"))
const scope = "@uniquedivine/encrypt-secrets"
const expected = new Map<string, string>()
for (const line of (await readFile(join(assets, "SHA256SUMS"), "utf8"))
  .trim()
  .split("\n")) {
  const match =
    /^([a-f\d]{64})  (encrypt-secrets-(?:linux|darwin)-(?:x64|arm64))$/.exec(
      line,
    )
  if (!match || expected.has(match[2]))
    throw new Error("Invalid native checksum manifest")
  expected.set(match[2], match[1])
}

async function run(command: string[], cwd = import.meta.dir): Promise<void> {
  const result = Bun.spawnSync(command, {
    cwd,
    stdout: "inherit",
    stderr: "inherit",
  })
  if (result.exitCode !== 0)
    throw new Error(`${command[0]} failed while packaging`)
}

async function writeManifest(path: string, data: object): Promise<void> {
  await copyFile(join(import.meta.dir, "../../LICENSE"), join(path, "LICENSE"))
  await writeFile(
    join(path, "package.json"),
    JSON.stringify(
      {
        ...data,
        version,
        license: "MIT",
        repository: {
          type: "git",
          url: "git+https://github.com/Unique-Divine/jiyuu.git",
        },
        publishConfig: { access: "public" },
      },
      null,
      2,
    ) + "\n",
  )
}

for (const target of targets) {
  const source = join(assets, `encrypt-secrets-${target}`)
  const actual = createHash("sha256")
    .update(await readFile(source))
    .digest("hex")
  if (actual !== expected.get(`encrypt-secrets-${target}`)) {
    throw new Error(`Native checksum mismatch for ${target}`)
  }
  const path = join(stage, target)
  await mkdir(join(path, "bin"), { recursive: true })
  await copyFile(source, join(path, "bin/encrypt-secrets"))
  await chmod(join(path, "bin/encrypt-secrets"), 0o755)
  const [os, cpu] = target.split("-")
  await writeManifest(path, {
    name: `${scope}-${target}`,
    os: [os],
    cpu: [cpu],
    files: ["bin/"],
  })
}

const cli = join(stage, "cli")
await mkdir(join(cli, "bin"), { recursive: true })
await run([
  "bun",
  "build",
  "--target=node",
  "--outfile",
  join(cli, "bin/encrypt-secrets.mjs"),
  "cli.ts",
])
await run([
  "bun",
  "build",
  "--target=node",
  "--outfile",
  join(cli, "resolve.mjs"),
  "resolve.ts",
])
await chmod(join(cli, "bin/encrypt-secrets.mjs"), 0o755)
await writeFile(
  join(cli, "resolve.d.mts"),
  "export declare function resolveBinary(): string;\n",
)
await copyFile(join(import.meta.dir, "../README.md"), join(cli, "README.md"))
await writeManifest(cli, {
  name: scope,
  description: "Pipe-based encrypted local credential storage",
  type: "module",
  bin: { "encrypt-secrets": "bin/encrypt-secrets.mjs" },
  exports: { ".": { types: "./resolve.d.mts", default: "./resolve.mjs" } },
  files: ["bin/", "resolve.mjs", "resolve.d.mts", "README.md"],
  optionalDependencies: Object.fromEntries(
    targets.map((target) => [`${scope}-${target}`, version]),
  ),
})
for (const target of [...targets, "cli"]) {
  await run(["bun", "pm", "pack", "--destination", dist], join(stage, target))
}
