import { expect, test } from "bun:test"
import { existsSync, writeFileSync } from "node:fs"
import { join } from "node:path"
import { loadTokensReadOnly } from "../lib/encrypted-credentials.ts"
import { migrateLegacySlack } from "../lib/legacy-credentials.ts"
import { fixtureCredentialStore } from "./helpers/credential-store.ts"

test("legacy Slack file is removed only after authenticated encrypted readback", async () => {
  const restore = fixtureCredentialStore()
  const originalHome = process.env.HOME
  const originalToken = process.env.SLACK_TOKEN
  const originalCookie = process.env.SLACK_COOKIE
  process.env.HOME = process.env.BOKU_HOME
  delete process.env.SLACK_TOKEN
  delete process.env.SLACK_COOKIE
  const file = join(process.env.HOME!, ".slack-mcp-tokens.json")
  const pair = { SLACK_TOKEN: "xoxc-test", SLACK_COOKIE: "xoxd-test" }
  writeFileSync(file, JSON.stringify(pair), { mode: 0o600 })
  let verified = false
  async function request() {
    return new Response(
      JSON.stringify(
        verified ? { ok: true } : { ok: false, error: "invalid_auth" },
      ),
    )
  }
  try {
    await expect(migrateLegacySlack(undefined, request)).rejects.toThrow(
      "invalid_auth",
    )
    expect(existsSync(file)).toBe(true)
    expect(loadTokensReadOnly()).toBeNull()
    process.env.SLACK_TOKEN = "different"
    process.env.SLACK_COOKIE = "different"
    await expect(migrateLegacySlack(undefined, request)).rejects.toThrow(
      "sources disagree",
    )
    verified = true
    expect(await migrateLegacySlack("file", request)).toBe(true)
    expect(existsSync(file)).toBe(false)
    expect(loadTokensReadOnly()?.token).toBe("xoxc-test")
    expect(await migrateLegacySlack(undefined, request)).toBe(false)
  } finally {
    for (const [name, value] of Object.entries({
      HOME: originalHome,
      SLACK_TOKEN: originalToken,
      SLACK_COOKIE: originalCookie,
    })) {
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
    restore()
  }
})
