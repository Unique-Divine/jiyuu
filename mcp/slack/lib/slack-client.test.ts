import { PLACEHOLDER_TOKEN } from "./slack-api-stub-fixture.ts"
import { afterEach, expect, test } from "bun:test"
import { slackAPI } from "../lib/slack-client.ts"
import { stubSlackApi } from "./slack-api-stub-fixture.ts"

let stub: ReturnType<typeof stubSlackApi> | undefined
afterEach(() => {
  stub?.restore()
  stub = undefined
})

test("expectedToken refuses to send under a different session", async () => {
  stub = stubSlackApi({ "chat.delete": { ok: true } })

  await expect(
    slackAPI("chat.delete", { channel: "C1", ts: "1.2" }, {
      expectedToken: "xoxc-some-other-session",
    }),
  ).rejects.toThrow("session_changed")
  expect(stub!.calls).toStrictEqual([])
})

test("expectedToken matching the loaded session sends normally", async () => {
  stub = stubSlackApi({ "chat.delete": { ok: true } })

  const result = await slackAPI("chat.delete", { channel: "C1", ts: "1.2" }, {
    expectedToken: PLACEHOLDER_TOKEN,
  })

  expect(result.ok).toBe(true)
  expect(stub!.calls.map((c) => c.method)).toStrictEqual(["chat.delete"])
})
