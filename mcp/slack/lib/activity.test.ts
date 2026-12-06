import { afterEach, expect, test } from "bun:test"
import { activityHandlers } from "../lib/activity.ts"
import { stubSlackApi } from "./slack-api-stub-fixture.ts"

const entry = {
  type: "at_user",
  key: "notification-key",
  feed_ts: "1796400001.000001",
}
const channel = "C0123456789"
const messageTs = "1796400000.000001"
let stub: ReturnType<typeof stubSlackApi> | undefined

afterEach(() => stub?.restore())

test("reads a filtered page, preserves the notification reference and resolves the preview", async () => {
  stub = stubSlackApi({
    "activity.feed": {
      ok: true,
      items: [
        {
          key: entry.key,
          feed_ts: entry.feed_ts,
          is_unread: true,
          is_archived: false,
          item: { type: entry.type, message: { channel, ts: messageTs } },
        },
      ],
      response_metadata: { next_cursor: "next" },
    },
    "messages.list": {
      ok: true,
      messages_data: {
        [channel]: { messages: [{ ts: messageTs, text: "Mention preview" }] },
      },
    },
  })

  const response = await activityHandlers.slack_activity_feed({
    view: "mentions",
    state: "unread",
    cursor: "previous",
  })
  const first = response.content[0]
  if (first?.type !== "text") throw new Error("Expected text tool content")
  expect(JSON.parse(first.text)).toEqual({
    items: [
      {
        entry,
        is_unread: true,
        is_cleared: false,
        channel_id: channel,
        message_ts: messageTs,
        preview: "Mention preview",
      },
    ],
    next_cursor: "next",
  })
  expect(stub!.calls[0]).toMatchObject({
    method: "activity.feed",
    params: { unread_only: "true", archive_only: "false", cursor: "previous" },
  })
  expect(JSON.parse(String(stub!.calls[1].params.message_ids))).toEqual([
    { channel, timestamps: [messageTs] },
  ])
})

test.each([
  ["markRead", "activity.markRead", entry],
  [
    "markUnread",
    "activity.markUnread",
    { entries: JSON.stringify([{ ...entry, ts: entry.feed_ts }]) },
  ],
  [
    "markDone",
    "activity.archive",
    { type: entry.type, key: entry.key, ts: entry.feed_ts },
  ],
])(
  "%s only updates the selected Activity entry",
  async (action, method, params) => {
    stub = stubSlackApi({ [method]: { ok: true } })
    await activityHandlers.slack_activity_action({ action, entry })
    expect(stub!.calls).toEqual([{ method, params }])
  },
)

test("rejects an incomplete notification ref before making a request", async () => {
  stub = stubSlackApi({})
  const response = await activityHandlers.slack_activity_action({
    action: "markDone",
    entry: { ...entry, feed_ts: "" },
  })
  expect(response).toMatchObject({ isError: true })
  expect(stub!.calls).toEqual([])
})
