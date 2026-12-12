export type SlackTimestamp = `${bigint}.${string}`;
export type SlackConversationId = `${"C" | "D" | "G"}${string}`;

export function isSlackTimestamp(value: unknown): value is SlackTimestamp {
  return typeof value === "string" && /^\d+\.\d{6}$/.test(value);
}

export const SLACK_CONVERSATION_ID_PATTERN = /^[CDG][A-Z0-9]{8,}$/;
export const SLACK_FILE_ID_PATTERN = /^F[A-Z0-9]+$/;
export const MAX_MESSAGE_FILES = 10;
export const MAX_UPLOAD_MIB = 32;

export function isSlackConversationId(value: unknown): value is SlackConversationId {
  return typeof value === "string" && SLACK_CONVERSATION_ID_PATTERN.test(value);
}

export type SlackObject = Record<string, unknown>;
export function isSlackObject(value: unknown): value is SlackObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export interface SlackMessage extends SlackObject {
  ts: string;
  user?: string;
  text?: string;
  thread_ts?: string;
  reply_count?: number;
  latest_reply?: string;
  subtype?: string;
  permalink?: string;
  channel?: { id?: string; name?: string };
}

interface SlackConversation {
  id: string;
  name?: string;
  user?: string;
  is_im?: boolean;
  is_mpim?: boolean;
  is_private?: boolean;
  unread_count_display?: number;
  unread_count?: number;
  latest?: { ts?: string };
}

interface SlackUser {
  id: string;
  name?: string;
  real_name?: string;
  is_admin?: boolean;
  is_owner?: boolean;
  is_bot?: boolean;
  deleted?: boolean;
  tz?: string;
  profile?: {
    display_name?: string;
    email?: string;
    title?: string;
    status_text?: string;
    status_emoji?: string;
  };
}

interface CursorPage {
  response_metadata?: { next_cursor?: string };
  has_more?: boolean;
}

export interface HistoryParams {
  channel: string;
  limit?: number;
  oldest?: string;
  latest?: string;
  inclusive?: boolean;
  include_all_metadata?: boolean;
  cursor?: string;
}

type MessagePage = CursorPage & { messages?: SlackMessage[] };
type Empty = Record<never, never>;
type ActivityRef = { type: string; key: string; feed_ts: string; ts?: string };
type ChatTarget = { channel: string; ts: string };
type UpdateMessage = ChatTarget & {
  text?: string;
  file_ids?: string[];
  parse?: "none" | "full" | "client";
  link_names?: boolean;
  blocks?: unknown[];
  attachments?: unknown[];
};

interface SlackMethods {
  "auth.test": [Empty, { user_id?: string; team_id?: string; user?: string; team?: string; url?: string }];
  "users.conversations": [{ types?: string; limit?: number; exclude_archived?: boolean; cursor?: string }, CursorPage & { channels?: SlackConversation[] }];
  "conversations.list": [{ types?: string; limit?: number; exclude_archived?: boolean; cursor?: string }, CursorPage & { channels?: SlackConversation[] }];
  "conversations.open": [{ users: string }, { channel?: SlackConversation }];
  "conversations.history": [HistoryParams, MessagePage];
  "conversations.replies": [HistoryParams & { ts: string }, MessagePage];
  "conversations.mark": [ChatTarget, Empty];
  "search.messages": [{ query: string; count?: number; sort?: "score" | "timestamp"; sort_dir?: "asc" | "desc"; page?: number }, { messages?: { matches?: SlackMessage[]; total?: number } }];
  "users.info": [{ user: string }, { user: SlackUser }];
  "users.list": [{ limit?: number; cursor?: string }, CursorPage & { members?: SlackUser[] }];
  "chat.postMessage": [{ channel: string; text: string; thread_ts?: string; file_ids?: string[]; parse?: "none" | "full" | "client"; unfurl_links?: boolean; unfurl_media?: boolean }, { channel?: string; ts?: string; message?: SlackMessage }];
  "chat.delete": [ChatTarget, Empty];
  "chat.update": [UpdateMessage, { channel?: string; ts?: string; text?: string; message?: SlackMessage }];
  "files.getUploadURLExternal": [{ filename: string; length: number; alt_txt?: string }, { upload_url: string; file_id: string }];
  "files.completeUploadExternal": [{
    files: { id: string; title?: string }[];
    channel_id?: string;
    thread_ts?: string;
    initial_comment?: string;
  }, { files: { id: string; title?: string }[] }];
  "reactions.add": [{ channel: string; name: string; timestamp: string }, Empty];
  "reactions.remove": [{ channel: string; name: string; timestamp: string }, Empty];
  "activity.feed": [{ limit: number; types: string; mode: "chrono_v1"; is_activity_inbox: true; archive_only: boolean; unread_only: boolean; cursor?: string }, CursorPage & { items?: unknown[] }];
  "activity.markRead": [ActivityRef, Empty];
  "activity.markUnread": [{ entries: ActivityRef[] }, Empty];
  "activity.archive": [{ type: string; key: string; ts: string }, Empty];
  "messages.list": [{ message_ids: { channel: string; timestamps: string[] }[]; org_wide_aware: boolean; cached_latest_updates: SlackObject }, { messages_data?: Record<string, { messages?: { ts: string; text?: string }[] }> }];
}

export type SlackMethod = keyof SlackMethods;
export type SlackParams<M extends SlackMethod> = SlackMethods[M][0];
export type SlackSuccess<M extends SlackMethod> = { ok: true } & SlackMethods[M][1];
export type SlackEnvelope = { ok: true } & SlackObject | { ok: false; error: string };

export function decodeSlackEnvelope(value: unknown): SlackEnvelope | undefined {
  if (!isSlackObject(value)) return;
  if (value.ok === true) return { ...value, ok: true };
  if (value.ok === false) return { ok: false, error: typeof value.error === "string" ? value.error : "Slack API error" };
}

// Slack rich fields are left intact for opt-in forwarding. Check the parts
// handlers interpret so a malformed provider result fails at the API boundary.
export function isSlackMessage(value: unknown): value is SlackMessage {
  return isSlackObject(value) && typeof value.ts === "string" &&
    optionalType(value, "user", "string") && optionalType(value, "text", "string") &&
    optionalType(value, "thread_ts", "string") && optionalType(value, "reply_count", "number") &&
    optionalType(value, "latest_reply", "string") && optionalType(value, "subtype", "string");
}

function optionalType(value: SlackObject, key: string, type: "string" | "number" | "boolean"): boolean {
  return value[key] === undefined || typeof value[key] === type;
}

function hasId(value: unknown): boolean {
  return isSlackObject(value) && typeof value.id === "string";
}

function optionalArray(value: unknown, item: (value: unknown) => boolean): boolean {
  return value === undefined || Array.isArray(value) && value.every(item);
}

export function decodeSlackSuccess<M extends SlackMethod>(
  method: M, value: { ok: true } & SlackObject,
): SlackSuccess<M> {
  let valid = true;
  switch (method) {
    case "files.getUploadURLExternal":
      valid = typeof value.upload_url === "string" &&
        typeof value.file_id === "string" && SLACK_FILE_ID_PATTERN.test(value.file_id);
      break;
    case "files.completeUploadExternal":
      valid = Array.isArray(value.files) && value.files.every(file => isSlackObject(file) &&
        typeof file.id === "string" && SLACK_FILE_ID_PATTERN.test(file.id) && optionalType(file, "title", "string"));
      break;
    case "conversations.history":
    case "conversations.replies":
      valid = optionalArray(value.messages, isSlackMessage) &&
        optionalType(value, "has_more", "boolean") &&
        (value.response_metadata === undefined ||
          isSlackObject(value.response_metadata) && optionalType(value.response_metadata, "next_cursor", "string"));
      break;
    case "users.conversations":
    case "conversations.list":
      valid = optionalArray(value.channels, hasId);
      break;
    case "conversations.open":
      valid = value.channel === undefined || hasId(value.channel);
      break;
    case "users.info":
      valid = hasId(value.user);
      break;
    case "users.list":
      valid = optionalArray(value.members, hasId);
      break;
    case "search.messages":
      valid = value.messages === undefined || isSlackObject(value.messages) &&
        optionalType(value.messages, "total", "number") && optionalArray(value.messages.matches, isSlackMessage);
      break;
    case "activity.feed":
      valid = Array.isArray(value.items);
      break;
    case "messages.list":
      valid = value.messages_data === undefined || isSlackObject(value.messages_data) &&
        Object.values(value.messages_data).every(group => isSlackObject(group) &&
          optionalArray(group.messages, isSlackMessage));
      break;
  }
  if (!valid) throw new Error(`Slack API ${method} returned an invalid response`);
  return value as SlackSuccess<M>;
}
