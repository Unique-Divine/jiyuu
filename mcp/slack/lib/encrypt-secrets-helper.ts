// Packaged with Slack and Discord. Keep copies in sync with sync-encrypt-secrets.py.
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import {
  accessSync,
  constants,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs"
import { createRequire } from "node:module"
import { homedir } from "node:os"
import { delimiter, dirname, isAbsolute, join, resolve } from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"

type Asset = { size: number; sha256: string }
const release: { version: string; assets: Record<string, Asset | undefined> } =
  JSON.parse(
    readFileSync(
      new URL("./encrypt-secrets-version.json", import.meta.url),
      "utf8",
    ),
  )
const target = `${process.platform}-${process.arch}`
const wrapper = "@uniquedivine/encrypt-secrets"

function missing(error: unknown): boolean {
  return (
    error instanceof Error &&
    "code" in error &&
    (error.code === "MODULE_NOT_FOUND" || error.code === "ENOENT")
  )
}

function npmHelper(): string | undefined {
  const require = createRequire(import.meta.url)
  let packagePath: string
  try {
    const entry = require.resolve(wrapper)
    packagePath = createRequire(entry).resolve(
      `${wrapper}-${target}/package.json`,
    )
  } catch (error) {
    if (missing(error)) return
    throw error
  }

  const binary = join(dirname(packagePath), "bin/encrypt-secrets")
  try {
    const info = lstatSync(binary)
    if (info.isFile() && info.mode & 0o111) return binary
    throw new Error(
      "The npm encrypt-secrets executable has invalid file permissions",
    )
  } catch (error) {
    if (missing(error)) return
    throw error
  }
}

function pathHelper(): string | undefined {
  for (const directory of (
    process.env.PATH ?? "/usr/local/bin:/usr/bin:/bin"
  ).split(delimiter)) {
    const binary = resolve(directory, "encrypt-secrets")
    try {
      if (!statSync(binary).isFile()) continue
      accessSync(binary, constants.X_OK)
      return binary
    } catch (error) {
      if (
        !missing(error) &&
        !(
          error instanceof Error &&
          "code" in error &&
          (error.code === "EACCES" || error.code === "ENOTDIR")
        )
      )
        throw error
    }
  }
}

function privateDirectory(
  path: string,
  mode: number,
  forbidden: number,
): string {
  try {
    mkdirSync(path, { mode })
  } catch (error) {
    if (!(error instanceof Error && "code" in error && error.code === "EEXIST"))
      throw error
  }
  const info = lstatSync(path)
  if (
    !info.isDirectory() ||
    info.uid !== process.getuid?.() ||
    info.mode & forbidden
  ) {
    throw new Error(
      "The encrypt-secrets cache directory must be owned and writable only by this user",
    )
  }
  return path
}

function cachePath(): string {
  const base = process.env.BOKU_HOME || join(homedir(), ".boku")
  if (!isAbsolute(base)) throw new Error("BOKU_HOME must be an absolute path")
  privateDirectory(base, 0o700, 0o022)
  const cache = privateDirectory(
    join(base, "encrypt-secrets-cache"),
    0o700,
    0o077,
  )
  return join(cache, `encrypt-secrets-v${release.version}-${target}`)
}

function hash(data: Uint8Array): string {
  return createHash("sha256").update(data).digest("hex")
}

function cached(path: string, asset: Asset): boolean {
  try {
    const info = lstatSync(path)
    return (
      info.isFile() &&
      info.uid === process.getuid?.() &&
      (info.mode & 0o777) === 0o700 &&
      info.size === asset.size &&
      hash(readFileSync(path)) === asset.sha256
    )
  } catch (error) {
    if (missing(error)) return false
    throw error
  }
}

async function download(path: string, asset: Asset): Promise<void> {
  const url = `https://github.com/Unique-Divine/jiyuu/releases/download/encrypt-secrets/v${release.version}/encrypt-secrets-${target}.bin`
  const response = await fetch(url, { signal: AbortSignal.timeout(15000) })
  if (!response.ok || !response.body)
    throw new Error(`GitHub returned HTTP ${response.status}`)
  if (new URL(response.url).protocol !== "https:")
    throw new Error("GitHub redirected the helper download outside HTTPS")
  const body = response.body.getReader()
  const data = Buffer.alloc(asset.size)
  let length = 0
  try {
    for (;;) {
      const { done, value } = await body.read()
      if (done) break
      if (length + value.length > asset.size)
        throw new Error("Helper size does not match the release")
      data.set(value, length)
      length += value.length
    }
  } finally {
    await body.cancel()
  }
  if (length !== asset.size || hash(data) !== asset.sha256) {
    throw new Error("Helper checksum does not match the release")
  }
  const temporary = mkdtempSync(join(dirname(path), ".download-"))
  try {
    const candidate = join(temporary, "encrypt-secrets")
    writeFileSync(candidate, data, { mode: 0o700, flag: "wx" })
    renameSync(candidate, path)
  } finally {
    rmSync(temporary, { recursive: true, force: true })
  }
}

export class HelperUnavailableError extends Error {}

function supportsCreate(path: string): boolean {
  const result = spawnSync(path, ["put", "--help"], { timeout: 3000, env: {} })
  return result.status === 0 && Boolean(result.stdout?.includes("--if-absent"))
}

export function resolveHelper(create = false): string {
  for (const find of [npmHelper, pathHelper]) {
    const path = find()
    if (path && (!create || supportsCreate(path))) return path
  }
  const asset = release.assets[target]
  if (!asset)
    throw new HelperUnavailableError(
      `encrypt-secrets is unavailable for ${target}`,
    )
  const path = cachePath()
  if (cached(path, asset) && (!create || supportsCreate(path))) return path

  const result = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    stdio: ["ignore", "ignore", "pipe"],
    timeout: 20000,
  })
  if (
    result.status !== 0 ||
    !cached(path, asset) ||
    (create && !supportsCreate(path))
  ) {
    const reason =
      result.stderr?.toString().trim() ||
      "Download timed out or could not start"
    throw new HelperUnavailableError(
      `Could not install encrypt-secrets for ${target}: ${reason}`,
    )
  }
  return path
}

if (
  process.argv[1] &&
  pathToFileURL(process.argv[1]).href === import.meta.url
) {
  const asset = release.assets[target]
  try {
    if (!asset) throw new Error(`Unsupported platform ${target}`)
    await download(cachePath(), asset)
  } catch (error) {
    console.error(
      error instanceof Error ? error.message : "Helper download failed",
    )
    process.exitCode = 1
  }
}
