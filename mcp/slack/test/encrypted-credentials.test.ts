import { afterEach, beforeEach, expect, test } from "bun:test"
import { mkdirSync, writeFileSync } from "node:fs"
import { join } from "node:path"
import {
  clearTokens,
  credentialStatus,
  loadTokensReadOnly,
  saveAutoHealTelemetry,
  saveTokens,
  saveVerifiedTokens,
  tokenStoreDirectory,
} from "../lib/encrypted-credentials.ts"
import { fixtureCredentialStore } from "./helpers/credential-store.ts"

let restoreStore: () => void
beforeEach(() => {
  restoreStore = fixtureCredentialStore()
})
afterEach(() => {
  restoreStore()
})

test("legacy credential variables and file cannot satisfy a missing profile", () => {
  const prior = {
    HOME: process.env.HOME,
    SLACK_TOKEN: process.env.SLACK_TOKEN,
    SLACK_COOKIE: process.env.SLACK_COOKIE,
  }
  const fixtureHome = tokenStoreDirectory().replace(/\/slack-mcp\/secrets$/, "")
  process.env.HOME = fixtureHome
  process.env.SLACK_TOKEN = "xoxc-unused"
  process.env.SLACK_COOKIE = "xoxd-unused"
  try {
    writeFileSync(
      join(fixtureHome, ".slack-mcp-tokens.json"),
      JSON.stringify({ SLACK_TOKEN: "xoxc-raw", SLACK_COOKIE: "xoxd-raw" }),
    )
    expect(loadTokensReadOnly()).toBeNull()
    expect(credentialStatus()).toEqual({
      source: "encrypted",
      available: false,
    })
    mkdirSync(tokenStoreDirectory(), { recursive: true })
    writeFileSync(join(tokenStoreDirectory(), "default"), "{ broken")
    expect(() => loadTokensReadOnly()).toThrow(
      "Invalid encrypted Slack profile",
    )
  } finally {
    for (const [key, val] of Object.entries(prior)) {
      if (val === undefined) delete process.env[key]
      else process.env[key] = val
    }
  }
})

test("a verified pair replaces the profile and removes both entries on clear", async () => {
  const request = async (url: string, init: RequestInit) => {
    expect(url).toBe("https://slack.com/api/auth.test")
    const headers = new Headers(init.headers)
    if (
      headers.get("Authorization") !== "Bearer xoxc-new" ||
      headers.get("Cookie") !== "d=xoxd-new"
    ) {
      return Response.json({ ok: false, error: "invalid_auth" })
    }
    return Response.json({ ok: true, user: "synthetic" })
  }
  const prior = process.env.SLACK_MCP_AUTH_TEST_URL
  process.env.SLACK_MCP_AUTH_TEST_URL = "http://127.0.0.1:9/auth.test"
  try {
    saveTokens("xoxc-old", "xoxd-old")
    await expect(
      saveVerifiedTokens("xoxc-bad", "xoxd-bad", request),
    ).rejects.toThrow("invalid_auth")
    expect(loadTokensReadOnly()?.token).toBe("xoxc-old")

    await expect(
      saveVerifiedTokens("xoxc-new", "xoxd-new", request),
    ).resolves.toMatchObject({ user: "synthetic" })
    expect(loadTokensReadOnly()).toMatchObject({
      source: "encrypted",
      token: "xoxc-new",
      cookie: "xoxd-new",
    })
    expect(credentialStatus()).toEqual({ source: "encrypted", available: true })

    const attemptAt = "2026-12-06T01:00:00.000Z"
    saveAutoHealTelemetry({ attemptAt, error: "invalid_auth" })
    expect(loadTokensReadOnly({ telemetry: true })?.stuckSince).toBe(attemptAt)
    clearTokens()
    clearTokens()
    expect(loadTokensReadOnly()).toBeNull()
  } finally {
    if (prior === undefined) delete process.env.SLACK_MCP_AUTH_TEST_URL
    else process.env.SLACK_MCP_AUTH_TEST_URL = prior
  }
})
