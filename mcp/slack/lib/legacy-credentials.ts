import { execFileSync } from "node:child_process"
import {
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  openSync,
  readSync,
  unlinkSync,
  type BigIntStats,
} from "node:fs"
import { homedir } from "node:os"
import { join } from "node:path"
import {
  importVerifiedTokens,
  loadTokensReadOnly,
  type AuthFetch,
} from "./encrypted-credentials.ts"

type Pair = { token: string; cookie: string }
const knownFields = new Set([
  "SLACK_TOKEN",
  "SLACK_COOKIE",
  "updated_at",
  "UPDATED_AT",
  "last_auto_heal_attempt",
  "last_auto_heal_error",
  "stuck_since",
])
const maxSize = 16 * 1024
const same = (a: Pair, b: Pair) => a.token === b.token && a.cookie === b.cookie
const filePath = () =>
  join(process.env.HOME || homedir(), ".slack-mcp-tokens.json")
const absent = (error: unknown) =>
  error instanceof Error && "code" in error && error.code === "ENOENT"

export function legacySlackSources(): string[] {
  const sources: string[] = []
  if (process.env.SLACK_TOKEN || process.env.SLACK_COOKIE)
    sources.push("launch environment")
  try {
    lstatSync(filePath())
    sources.push("legacy token file")
  } catch (error) {
    if (!absent(error)) sources.push("legacy token file (unreadable)")
  }
  return sources
}

function filePair(
  path: string,
): { pair: Pair; removeIfUnchanged: () => void } | undefined {
  let fd: number
  try {
    fd = openSync(
      path,
      constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK,
    )
  } catch (error) {
    if (absent(error)) return
    throw new Error("Legacy Slack token file could not be opened safely")
  }
  try {
    const snapshot = fstatSync(fd, { bigint: true })
    if (
      !snapshot.isFile() ||
      snapshot.uid !== BigInt(process.getuid!()) ||
      snapshot.nlink !== 1n ||
      snapshot.size > BigInt(maxSize)
    ) {
      throw new Error(
        "Legacy Slack token file has unexpected ownership, type, or size",
      )
    }
    const bytes = Buffer.alloc(maxSize + 1)
    let offset = 0
    while (offset < bytes.length) {
      const count = readSync(fd, bytes, offset, bytes.length - offset, null)
      if (count === 0) break
      offset += count
    }
    const unchanged = (info: BigIntStats) =>
      snapshot.dev === info.dev &&
      snapshot.ino === info.ino &&
      snapshot.uid === info.uid &&
      snapshot.nlink === info.nlink &&
      snapshot.size === info.size &&
      snapshot.mtimeNs === info.mtimeNs &&
      snapshot.ctimeNs === info.ctimeNs
    const final = fstatSync(fd, { bigint: true })
    if (!unchanged(final) || offset > maxSize) {
      bytes.fill(0)
      throw new Error("Legacy Slack token file changed during the read")
    }
    let value: unknown
    try {
      value = JSON.parse(bytes.subarray(0, offset).toString("utf8"))
    } catch {
      throw new Error("Legacy Slack token file is not valid JSON")
    } finally {
      bytes.fill(0)
    }
    if (
      !value ||
      typeof value !== "object" ||
      Array.isArray(value) ||
      !("SLACK_TOKEN" in value) ||
      typeof value.SLACK_TOKEN !== "string" ||
      !value.SLACK_TOKEN ||
      !("SLACK_COOKIE" in value) ||
      typeof value.SLACK_COOKIE !== "string" ||
      !value.SLACK_COOKIE
    ) {
      throw new Error(
        "Legacy Slack token file does not contain a complete credential pair",
      )
    }
    const dedicated = Object.keys(value).every((key) => knownFields.has(key))
    return {
      pair: { token: value.SLACK_TOKEN, cookie: value.SLACK_COOKIE },
      removeIfUnchanged: () => {
        if (!dedicated) {
          console.error(
            "Slack migrated. The legacy token file contains other settings and was kept.",
          )
          return
        }
        try {
          const current = lstatSync(path, { bigint: true })
          if (unchanged(current)) unlinkSync(path)
          else
            console.error(
              "Slack migrated. The legacy token file changed and was kept.",
            )
        } catch (error) {
          if (!absent(error))
            console.error(
              "Slack migrated. Remove the legacy token file manually.",
            )
        }
      },
    }
  } finally {
    closeSync(fd)
  }
}

function keychainPair(): Pair {
  if (process.platform !== "darwin")
    throw new Error("Slack Keychain import requires macOS")
  try {
    const read = (entry: string) =>
      execFileSync(
        "/usr/bin/security",
        ["find-generic-password", "-s", "slack-mcp-server", "-a", entry, "-w"],
        { timeout: 15000, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
      ).trim()
    const token = read("token")
    const cookie = read("cookie")
    if (token && cookie) return { token, cookie }
  } catch {
    // Never echo security(1) output or credential contents.
  }
  throw new Error("Legacy Slack Keychain entries are missing or unavailable")
}

export async function migrateLegacySlack(
  source?: string,
  request?: AuthFetch,
): Promise<boolean> {
  if (loadTokensReadOnly()) return false
  const token = process.env.SLACK_TOKEN
  const cookie = process.env.SLACK_COOKIE
  const inherited = token && cookie ? { token, cookie } : undefined
  const file =
    source === "environment" || source === "keychain"
      ? undefined
      : filePair(filePath())
  if (
    source === undefined &&
    inherited &&
    file &&
    !same(inherited, file.pair)
  ) {
    throw new Error(
      "Legacy Slack sources disagree. Run --migrate --from file or --migrate --from environment.",
    )
  }
  const pair =
    source === "keychain"
      ? keychainPair()
      : source === "environment"
        ? inherited
        : source === "file"
          ? file?.pair
          : (inherited ?? file?.pair)
  if (!pair) {
    if (source || token || cookie)
      throw new Error(
        "No complete Slack credential pair was found in the selected source",
      )
    return false
  }
  await importVerifiedTokens(pair.token, pair.cookie, request)
  if (file && same(file.pair, pair)) file.removeIfUnchanged()
  console.error("Migrated the existing Slack login into the encrypted profile.")
  return true
}

export async function migrateSlackAtStartup(): Promise<void> {
  try {
    await migrateLegacySlack()
  } catch (error) {
    console.error(
      error instanceof Error
        ? error.message
        : "Slack credential migration failed",
    )
  }
}
