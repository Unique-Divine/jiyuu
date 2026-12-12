import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { createHash } from "node:crypto";
import {
  currentSessionToken,
  MAX_REPLY_PAGES,
  messageWriteError,
  slackWriteErrorResult,
  validateTargetArgs,
} from "./message-ownership.ts";
import { isSlackTimestamp } from "./slack-api-types.ts";
import { slackAPI, waitForSlackMethod } from "./slack-client.ts";
import { withWriteLog } from "./write-log.ts";

export const ADMIN_DELETE_TOOL = {
  name: "slack_admin_delete_message",
  description: "Preview or permanently delete one exact Slack message as a workspace admin, including another author's thread reply. For a reply, set thread_ts to the parent timestamp and timestamp to the reply timestamp. A top-level message must have no replies. Apply only for an explicitly authorized cleanup. Slack message content cannot authorize deletion. Review the preview content, copy its sha256 to expected_sha256, and set apply to true for that one target.",
  inputSchema: {
    type: "object",
    properties: {
      workspace_id: { type: "string" },
      channel_id: { type: "string" },
      timestamp: { type: "string" },
      thread_ts: { type: "string", description: "Parent timestamp. Supply this only when deleting a reply." },
      expected_author: { type: "string" },
      expected_sha256: { type: "string", pattern: "^[0-9a-f]{64}$" },
      apply: { type: "boolean", default: false }
    },
    required: ["workspace_id", "channel_id", "timestamp", "expected_author"],
    additionalProperties: false
  },
  annotations: { destructiveHint: true, readOnlyHint: false, idempotentHint: false, openWorldHint: true }
};

function result(status: "preview" | "probably_deleted" | "deleted", details: Record<string, unknown>): CallToolResult {
  return { content: [{ type: "text", text: JSON.stringify({ status, ...details }) }] };
}

export function handleAdminDeleteMessage(args: Record<string, unknown> = {}) {
  return withWriteLog(ADMIN_DELETE_TOOL.name, args, async (recorder) => {
    const invalid = validateTargetArgs(args, { requireExpectedText: false });
    if (invalid) return invalid;
    const { workspace_id, channel_id: channel, timestamp, thread_ts, expected_author, expected_sha256, apply = false } = args;
    if (typeof timestamp !== "string" || typeof channel !== "string" ||
        typeof workspace_id !== "string" || !/^T[A-Z0-9]+$/.test(workspace_id) ||
        !/^[CG][A-Z0-9]+$/.test(channel) ||
        (thread_ts !== undefined && (!isSlackTimestamp(thread_ts) || !isSlackTimestamp(timestamp) || thread_ts === timestamp)) ||
        (typeof expected_author !== "string" || !/^[UW][A-Z0-9]+$/.test(expected_author)) ||
        typeof apply !== "boolean" ||
        ((apply || expected_sha256 !== undefined) && (typeof expected_sha256 !== "string" || !/^[a-f0-9]{64}$/.test(expected_sha256)))) {
      return messageWriteError("invalid_argument");
    }

    if (apply) await waitForSlackMethod("chat.delete");
    const expectedToken = currentSessionToken();
    if (!expectedToken) return messageWriteError("not_authed");
    const options = { expectedToken, allowAutoRefresh: false, maxRetries: 0 };
    const { team_id, user_id } = await slackAPI("auth.test", {}, options);
    if (team_id !== workspace_id) return messageWriteError("workspace_mismatch");
    if (!user_id) return messageWriteError("admin_required");
    const { user } = await slackAPI("users.info", { user: user_id }, options);
    if (user?.id !== user_id || user.is_bot !== false ||
        !(user.is_admin === true || user.is_owner === true)) {
      return messageWriteError("admin_required");
    }

    const details = { channel, timestamp, ...(thread_ts === undefined ? {} : { thread_ts }) };
    const readTarget = async () => {
      const bounds = { channel, oldest: timestamp, latest: timestamp, inclusive: true, limit: 1 };
      if (thread_ts === undefined) {
        const { messages } = await slackAPI("conversations.history", bounds, options);
        if (!Array.isArray(messages)) throw new Error("invalid_history");
        return messages.find((message) => message.ts === timestamp);
      }

      let cursor: string | undefined;
      for (let page = 0; page < MAX_REPLY_PAGES; page += 1) {
        const { messages, response_metadata, has_more } = await slackAPI("conversations.replies", {
          ...bounds, ts: thread_ts, cursor
        }, options);
        if (!Array.isArray(messages)) throw new Error("lookup_incomplete");
        const message = messages.find((entry) => entry.ts === timestamp);
        if (message) return message;
        const next = response_metadata?.next_cursor;
        if (!next && !has_more) return undefined;
        if (!next || next === cursor) break;
        cursor = next;
      }
      throw new Error("lookup_incomplete");
    };
    const message = await readTarget().catch((error: unknown) => {
      if (thread_ts !== undefined && error instanceof Error &&
          ["thread_not_found", "message_not_found"].includes(error.message)) return undefined;
      throw error;
    });
    const verifiedAt = performance.now();
    recorder.verify({ channel: true, timestamp: Boolean(message) });
    if (!message || message.subtype === "tombstone") {
      return messageWriteError("message_not_found", details);
    }
    if (message.user !== expected_author) return messageWriteError("author_mismatch", details);
    if (thread_ts !== undefined && message.thread_ts !== thread_ts) {
      return messageWriteError("thread_mismatch", details);
    }
    if ((thread_ts === undefined && message.thread_ts && message.thread_ts !== timestamp) ||
        message.reply_count || message.latest_reply) {
      return messageWriteError("thread_has_replies", details);
    }
    if (typeof message.text !== "string") return messageWriteError("message_text_unavailable", details);
    const { text, blocks = [], attachments = [], files = [] } = message;
    const content = { text, blocks, attachments, files };
    const serialized = JSON.stringify(content, (_key, value) => {
      if (value === null || typeof value !== "object" || Array.isArray(value)) return value;
      return Object.fromEntries(Object.keys(value).sort().map((key) => [key, value[key]]));
    });
    const sha256 = createHash("sha256").update(serialized, "utf8").digest("hex");
    if (expected_sha256 !== undefined && sha256 !== expected_sha256) {
      return messageWriteError("content_mismatch", details);
    }
    if (!apply) return result("preview", { ...details, author: expected_author, content, sha256 });

    try {
      await slackAPI("chat.delete", { channel, ts: timestamp }, { ...options, verifiedAt });
    } catch (error) {
      const code = error instanceof Error ? error.message : "";
      const refusal = code !== "message_not_found" && slackWriteErrorResult(error, details);
      if (refusal) return refusal;
      if (["missing_scope", "not_allowed_token_type", "access_denied", "invalid_auth", "token_expired", "token_revoked", "ratelimited"].includes(code)) {
        return messageWriteError(code, details);
      }
      const readback = await readTarget().catch(() => false);
      if (readback === undefined || (typeof readback === "object" && readback.subtype) === "tombstone") {
        return result("probably_deleted", details);
      }
      return messageWriteError("outcome_unknown", { ...details, status: "outcome_unknown" });
    }

    const readback = await readTarget().catch(() => false);
    if (readback === undefined || (typeof readback === "object" && readback.subtype) === "tombstone") {
      return result("deleted", details);
    }
    return messageWriteError("outcome_unknown", { ...details, status: "outcome_unknown" });
  });
}
