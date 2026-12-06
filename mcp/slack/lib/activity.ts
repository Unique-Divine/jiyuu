import type { Tool } from "@modelcontextprotocol/sdk/types.js"
import { invalidArgument } from "./message-ownership.ts"
import { slackAPI } from "./slack-client.ts"
import { isSlackObject, isSlackTimestamp } from "./slack-api-types.ts"

const mentions =
  "at_user,at_user_group,at_channel,at_everyone,keyword,unjoined_channel_mention,list_user_mentioned"
const dms = "dm,bot_dm_bundle"
const feedTypes = {
  all: `${mentions},${dms},thread_v2,message_reaction,channel,saved_reminder,internal_channel_invite,external_channel_invite,external_dm_invite`,
  mentions,
  dms,
  threads: "thread_v2",
  reactions: "message_reaction",
  reminders: "saved_reminder",
}

const statusActions = {
  markRead: "activity.markRead",
  markUnread: "activity.markUnread",
  markDone: "activity.archive",
}

const markReadWithTimestamp = new Set([
  "dm",
  "calendar_upcoming_event",
  "external_channel_invite",
  "external_dm_invite",
  "list_record_assigned",
  "list_record_edited",
  "list_todo_notification",
  "list_approval_reviewed",
  "list_user_mentioned",
  "list_approval_request",
  "saved_reminder",
  "shared_workspace_invite",
  "team_joiner_invite",
  "generic_system_alert",
  "prejoin_dm_welcome_party_alert",
])

type ActivityMessage = {
  channel?: string
  ts?: string
  thread_ts?: string
  author_user_id?: string
}

type ActivityEntry = {
  key: string
  feed_ts: string
  is_unread: boolean
  is_archived: boolean
  item: {
    type: string
    message?: ActivityMessage
    reaction?: { user: string; name: string }
    bundle_info?: {
      unread_count?: number
      payload?: {
        message?: ActivityMessage
        thread_entry?: {
          channel_id: string
          latest_ts: string
          thread_ts: string
        }
        dm_entry?: { latest_message?: ActivityMessage }
        channel_entry?: { latest_message?: ActivityMessage }
      }
    }
  }
}

function isActivityEntry(value: unknown): value is ActivityEntry {
  return isSlackObject(value) && typeof value.key === "string" &&
    isSlackTimestamp(value.feed_ts) && isSlackObject(value.item) &&
    typeof value.item.type === "string";
}

export const activityTools: (Tool & { name: keyof typeof activityHandlers })[] = [
  {
    name: "slack_activity_feed" as const,
    description:
      "Read your Slack Activity inbox with notification state, message previews and cursors. Use its entry reference for read, unread or done actions.",
    inputSchema: {
      type: "object",
      properties: {
        view: { type: "string", enum: Object.keys(feedTypes), default: "all" },
        state: {
          type: "string",
          enum: ["inbox", "unread", "cleared"],
          default: "inbox",
        },
        limit: { type: "integer", minimum: 1, maximum: 50, default: 20 },
        cursor: {
          type: "string",
          description: "next_cursor from the same view and state",
        },
      },
    },
    annotations: {
      title: "Slack Activity Feed",
      readOnlyHint: true,
      openWorldHint: true,
    },
  },
  {
    name: "slack_activity_action" as const,
    description:
      "Update one Slack Activity notification: markRead leaves it in the inbox, markUnread makes it unread, and markDone clears it. Use the entry reference returned by slack_activity_feed.",
    inputSchema: {
      type: "object",
      properties: {
        action: { type: "string", enum: Object.keys(statusActions) },
        entry: {
          type: "object",
          properties: {
            type: { type: "string" },
            key: { type: "string" },
            feed_ts: { type: "string" },
          },
          required: ["type", "key", "feed_ts"],
        },
      },
      required: ["action", "entry"],
    },
    annotations: {
      title: "Update Slack Activity",
      readOnlyHint: false,
      destructiveHint: false,
      openWorldHint: true,
    },
  },
]

function result(payload: object) {
  return { content: [{ type: "text" as const, text: JSON.stringify(payload) }] }
}

function toActivityItem(raw: ActivityEntry) {
  const item = raw.item
  const payload = item.bundle_info?.payload
  const thread = payload?.thread_entry
  const message =
    item.message ??
    payload?.message ??
    payload?.dm_entry?.latest_message ??
    payload?.channel_entry?.latest_message
  return {
    entry: { type: item.type, key: raw.key, feed_ts: raw.feed_ts },
    is_unread: raw.is_unread,
    is_cleared: raw.is_archived,
    unread_count: item.bundle_info?.unread_count,
    channel_id: message?.channel ?? thread?.channel_id,
    message_ts: message?.ts ?? thread?.latest_ts,
    thread_ts: message?.thread_ts ?? thread?.thread_ts,
    actor_id: item.reaction?.user ?? message?.author_user_id,
    reaction: item.reaction?.name,
  }
}

async function readFeed(args: Record<string, unknown> = {}) {
  const { view = "all", state = "inbox", limit = 20, cursor } = args
  if (typeof view !== "string" || !Object.hasOwn(feedTypes, view)) {
    return invalidArgument("view", "Choose a view listed in the tool schema.")
  }
  if (state !== "inbox" && state !== "unread" && state !== "cleared") {
    return invalidArgument("state", "Choose inbox, unread or cleared.")
  }
  if (
    typeof limit !== "number" ||
    !Number.isInteger(limit) ||
    limit < 1 ||
    limit > 50
  ) {
    return invalidArgument("limit", "Use an integer from 1 to 50.")
  }
  if (cursor !== undefined && typeof cursor !== "string") {
    return invalidArgument(
      "cursor",
      "Use the next_cursor string from the feed.",
    )
  }

  const page = await slackAPI("activity.feed", {
    limit,
    types: feedTypes[view as keyof typeof feedTypes],
    mode: "chrono_v1",
    is_activity_inbox: true,
    archive_only: state === "cleared",
    unread_only: state === "unread",
    cursor,
  })
  if (!Array.isArray(page.items))
    throw new Error("Slack returned an invalid Activity page")
  const items = page.items
    .filter(isActivityEntry)
    .map(toActivityItem)
  const refs = new Map<string, Set<string>>()
  for (const item of items) {
    if (!item.channel_id || !item.message_ts) continue
    if (!refs.has(item.channel_id)) refs.set(item.channel_id, new Set())
    refs.get(item.channel_id)?.add(item.message_ts)
  }
  const groups = Array.from(refs, ([channel, timestamps]) => ({
    channel,
    timestamps: [...timestamps],
  }))
  const previews = new Map<string, string>()
  let preview_batches_failed = 0
  // Slack limits messages.list by channel count.
  for (let start = 0; start < groups.length; start += 8) {
    try {
      const data = await slackAPI("messages.list", {
        message_ids: groups.slice(start, start + 8),
        org_wide_aware: true,
        cached_latest_updates: {},
      })
      for (const [channel, group] of Object.entries(data.messages_data ?? {})) {
        for (const message of group.messages ?? []) {
          if (typeof message.text === "string")
            previews.set(`${channel}:${message.ts}`, message.text.slice(0, 450))
        }
      }
    } catch {
      preview_batches_failed++
    }
  }
  return result({
    items: items.map((item) => ({
      ...item,
      preview: previews.get(`${item.channel_id}:${item.message_ts}`),
    })),
    next_cursor: page.response_metadata?.next_cursor || null,
    ...(preview_batches_failed && { preview_batches_failed }),
  })
}

async function updateEntry(args: Record<string, unknown> = {}) {
  const { action, entry } = args
  if (typeof action !== "string" || !Object.hasOwn(statusActions, action)) {
    return invalidArgument("action", "Choose markRead, markUnread or markDone.")
  }
  if (
    !entry ||
    typeof entry !== "object" ||
    !("type" in entry && "key" in entry && "feed_ts" in entry) ||
    typeof entry.type !== "string" ||
    !/^[a-z0-9_]+$/.test(entry.type) ||
    typeof entry.key !== "string" ||
    !entry.key.trim() ||
    !isSlackTimestamp(entry.feed_ts)
  ) {
    return invalidArgument(
      "entry",
      "Pass the exact entry reference returned by the feed.",
    )
  }
  const { type, key, feed_ts } = entry
  const method = statusActions[action as keyof typeof statusActions]
  const ref = { type, key, feed_ts }
  const ts = feed_ts
  // Slack's one-item controls use different request shapes for each action.
  switch (method) {
    case "activity.markRead":
      await slackAPI(
        method,
        markReadWithTimestamp.has(type) ? { ...ref, ts } : ref,
        { maxRetries: 0 },
      )
      break
    case "activity.markUnread":
      await slackAPI(method, { entries: [{ ...ref, ts }] }, { maxRetries: 0 })
      break
    case "activity.archive":
      await slackAPI(method, { type, key, ts }, { maxRetries: 0 })
      break
  }
  return result({ action, entry: { type, key, feed_ts } })
}

export const activityHandlers = {
  slack_activity_feed: readFeed,
  slack_activity_action: updateEntry,
}
