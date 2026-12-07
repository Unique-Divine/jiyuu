import { resultText } from "./tool-result-fixture.ts";
import { afterEach, beforeEach, expect, test } from "bun:test"
import {
  buildLifeboatPayload,
  resetLifeboatThrottle,
} from "../lib/lifeboat.ts"
import { clearSelfUserIdCache } from "../lib/message-ownership.ts"
import { setWriteLogSink } from "../lib/write-log.ts"
import { callTool } from "../src/server.ts"
import { stubSlackApi } from "./slack-api-stub-fixture.ts"

let stub: ReturnType<typeof stubSlackApi> | undefined
let previousSink: ReturnType<typeof setWriteLogSink> | undefined
beforeEach(() => {
  resetLifeboatThrottle()
  previousSink = setWriteLogSink(() => {})
})
afterEach(() => {
  stub?.restore()
  stub = undefined
  clearSelfUserIdCache()
  if (previousSink) setWriteLogSink(previousSink)
  resetLifeboatThrottle()
})

const authError = new Error("invalid_auth")

test("macOS with encrypted credentials keeps the original wording", () => {
  const payload = buildLifeboatPayload(authError, {
    platformName: "darwin",
  })
  expect(payload.self_fix).toContain("slack_refresh_tokens")
  expect(payload.next_action).toContain("--setup")
})

test("Linux with encrypted credentials gets manual-refresh advice", () => {
  const payload = buildLifeboatPayload(authError, {
    platformName: "linux",
  })
  expect(payload.self_fix).toContain("Auto-refresh only runs on macOS, not linux")
  expect(payload.self_fix).not.toContain("slack_refresh_tokens")
  expect(payload.next_action).toContain("Sign in to Slack in your browser")
})

test("the throttled short form keeps the setup advice", () => {
  const options = { platformName: "linux", now: 1_000 }
  buildLifeboatPayload(authError, options)
  const short = buildLifeboatPayload(authError, { ...options, now: 2_000 })
  expect(short.throttled).toBe(true)
  expect(short.next_action).toContain("--setup")
})

for (const [label, name, args] of [
  ["a read tool", "slack_users_info", { user_id: "U0123456789" }],
  ["a write tool", "slack_delete_message", {
    channel_id: "D0123456789",
    timestamp: `${Math.floor(Date.now() / 1000) - 60}.000100`,
    expected_text: "x",
  }],
] as const) {
  test.skipIf(process.platform === "darwin")(
    `stdio dispatch on Linux: ${label} returns setup advice`,
    async () => {
      stub = stubSlackApi({
        "users.info": { ok: false, error: "invalid_auth" },
        "auth.test": { ok: false, error: "invalid_auth" },
        "conversations.history": { ok: false, error: "invalid_auth" },
      })

      const result = await callTool({ params: { name, arguments: args } })

      expect(result.isError).toBe(true)
      const payload = JSON.parse(resultText(result) ?? "{}")
      expect(payload.code).toBe("slack_auth_expired")
      expect(payload.self_fix).toContain("Auto-refresh only runs on macOS")
      expect(payload.next_action).toContain("--setup")
      expect(JSON.stringify(payload)).not.toContain("Apple Events")
      expect(JSON.stringify(payload)).not.toContain("xoxc-test-placeholder")
    },
  )
}
