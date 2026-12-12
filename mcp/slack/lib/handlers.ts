/**
 * Tool Handlers
 *
 * Implementation of all MCP tool handlers.
 */

import { writeFileSync, readFileSync, existsSync, renameSync, unlinkSync, mkdirSync, chmodSync, constants } from "fs";
import { open } from "node:fs/promises";
import { homedir, platform } from "os";
import { basename, isAbsolute, join } from "path";
import {
  loadTokensReadOnly,
  saveVerifiedTokens,
  extractFromChrome,
  isAutoRefreshAvailable,
  getLastExtractionError
} from "./token-store.ts";
import { slackAPI, uploadFile, FileCompletionOutcomeUnknown, resolveUser, formatTimestamp, sleep, checkTokenHealth, getUserCacheStats, manualRefreshAdvice, SlackCredentialsMissing } from "./slack-client.ts";
import {
  saveProfile as workflowSaveProfile,
  listProfiles as workflowListProfiles,
  ALLOWED_WORKFLOW_KINDS_LIST,
} from "./workflow-store.ts";
import { withRichMessageFields } from "./rich-message-fields.ts";
import { isAuthDeath, lifeboatResponse } from "./lifeboat.ts";
import { withWriteLog } from "./write-log.ts";
import { activityHandlers } from "./activity.ts";
import {
  checkOwnMessage,
  createRetryTracker,
  findMessage,
  invalidArgument,
  isGoneForSelf,
  messageWriteError,
  sessionChangedResult,
  validateTargetArgs,
  writeFailureResult,
  type OwnershipCache,
} from "./message-ownership.ts";

import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { isSlackConversationId, isSlackObject, isSlackTimestamp, MAX_MESSAGE_FILES, MAX_UPLOAD_MIB, SLACK_FILE_ID_PATTERN, type HistoryParams, type SlackMessage, type SlackSuccess } from "./slack-api-types.ts";
import type { SlackToolName } from "./tools.ts";
import type { WriteRecorder } from "./write-log.ts";

type ToolArguments = Record<string, unknown>;
export type WriteGuardContext = {
  ownershipCache?: OwnershipCache;
  clientEditAge?: number;
};
type GuardedWriteOptions = WriteGuardContext & {
  ignoreAge: boolean;
  recorder: WriteRecorder;
};
type Conversation = {
  id: string;
  name?: string;
  type: "dm" | "group_dm" | "private_channel" | "public_channel";
  user_id?: string;
};

export class SlackToolInputError extends Error {
  constructor(readonly field: string) {
    super(`${field} must be a non-empty string.`);
  }
}

function requiredString(value: unknown, field: string): string {
  if (typeof value !== "string" || !value.trim()) throw new SlackToolInputError(field);
  return value;
}

function optionalString(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function numericLimit(value: unknown, fallback: number): number {
  const limit = Number(value);
  return Number.isSafeInteger(limit) && limit > 0 ? limit : fallback;
}

// ============ Utilities ============

/**
 * Robust boolean parser for LLM input unpredictability
 * Handles: true, "true", "True", "1", 1, "yes", etc.
 */
function parseBool(val: unknown) {
  if (typeof val === 'boolean') return val;
  if (typeof val === 'number') return val !== 0;
  if (typeof val === 'string') {
    return ['true', '1', 'yes', 'on'].includes(val.toLowerCase());
  }
  return false;
}

function asMcpJson(payload: unknown, isError = false) {
  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify(payload, null, 2)
    }],
    ...(isError ? { isError: true } : {})
  };
}

/**
 * Atomic write to prevent file corruption from concurrent writes
 */
function atomicWriteSync(filePath: string, content: string) {
  const tempPath = `${filePath}.${process.pid}.tmp`;
  try {
    writeFileSync(tempPath, content);
    if (platform() === 'darwin' || platform() === 'linux') {
      try { chmodSync(tempPath, 0o600); } catch {}
    }
    renameSync(tempPath, filePath);
  } catch (e) {
    try { unlinkSync(tempPath); } catch {}
    throw e;
  }
}

// ============ DM Cache ============
const DM_CACHE_FILE = join(homedir(), ".slack-mcp-dm-cache.json");
const DM_CACHE_TTL = 24 * 60 * 60 * 1000; // 24 hours

function loadDMCache(): { dms: Record<string, Conversation>; updated?: number } {
  if (!existsSync(DM_CACHE_FILE)) return { dms: {}, updated: 0 };
  try {
    const data = JSON.parse(readFileSync(DM_CACHE_FILE, "utf-8"));
    // Check if cache is stale
    if (Date.now() - (data.updated || 0) > DM_CACHE_TTL) {
      return { dms: {}, updated: 0 };
    }
    return data;
  } catch {
    return { dms: {}, updated: 0 };
  }
}

function saveDMCache(dms: Record<string, Conversation>) {
  try {
    const data = { dms, updated: Date.now() };
    atomicWriteSync(DM_CACHE_FILE, JSON.stringify(data, null, 2));
  } catch {
    // Ignore write errors - cache is optional
  }
}

/**
 * Token status handler - detailed token health info
 */
export async function handleTokenStatus() {
  const health = await checkTokenHealth({ error: () => {} });
  const cacheStats = getUserCacheStats();
  const dmCache = loadDMCache();
  const tokenStatus = health.reason === 'no_tokens'
    ? "missing"
    : health.age_state === "unknown"
      ? "unknown_age"
      : health.critical
        ? "critical"
        : health.warning
          ? "warning"
          : "healthy";

  return asMcpJson({
    status: tokenStatus,
    code: health.reason
      || (health.age_state === "unknown" ? "unknown_age" : null)
      || (health.critical ? "token_critical" : health.warning ? "token_warning" : "ok"),
    message: health.message,
    next_action: health.reason === 'no_tokens' ? "Run bunx @uniquedivine/mcp-slack --setup" : null,
    details: {
      age_known: health.age_known,
      age_state: health.age_state
    },
    token: {
      status: tokenStatus,
      age_hours: health.age_hours,
      source: health.source,
      updated_at: health.updated_at
    },
    auto_refresh: {
      enabled: isAutoRefreshAvailable(),
      interval: "4 hours",
      last_attempt: health.refreshed ? "just_now" : null,
      requires: isAutoRefreshAvailable() ? "Slack tab open in Chrome" : "Not supported on this platform",
      manual_refresh: isAutoRefreshAvailable() ? null : manualRefreshAdvice()
    },
    cache: {
      users: cacheStats,
      dms: {
        count: Object.keys(dmCache.dms || {}).length,
        age_hours: dmCache.updated ? Math.round((Date.now() - dmCache.updated) / (60 * 60 * 1000) * 10) / 10 : null
      }
    }
  });
}

/**
 * Health check handler
 */
export async function handleHealthCheck() {
  const creds = loadTokensReadOnly();
  if (!creds) {
    return asMcpJson({
      status: "error",
      code: "missing_credentials",
      message: "No credentials found",
      next_action: "Run bunx @uniquedivine/mcp-slack --setup"
    }, true);
  }

  try {
    const result = await slackAPI("auth.test", {}, { retryOnAuthFail: false });
    return asMcpJson({
      status: "ok",
      code: "ok",
      message: "Slack auth valid",
      user: result.user,
      user_id: result.user_id,
      team: result.team,
      team_id: result.team_id,
      token_source: creds.source,
      token_updated: creds.updatedAt || null
    });
  } catch (e) {
    // OAuth Lifeboat: a dead session token here is the most common first
    // signal of token death — hand back recovery guidance, not a bare error.
    // lifeboatResponse keeps the shape identical across all three call sites.
    if (isAuthDeath(e)) {
      return lifeboatResponse(e);
    }
    return asMcpJson({
      status: "error",
      code: "auth_failed",
      message: (e instanceof Error ? e.message : String(e)),
      next_action: "Run bunx @uniquedivine/mcp-slack --setup"
    }, true);
  }
}

/**
 * Refresh tokens handler
 */
export async function handleRefreshTokens() {
  // Check platform support
  if (!isAutoRefreshAvailable()) {
    return asMcpJson({
      status: "error",
      code: "unsupported_platform",
      message: "Auto-refresh is only available on macOS.",
      next_action: "Run bunx @uniquedivine/mcp-slack --setup to save a fresh encrypted profile."
    }, true);
  }

  const chromeTokens = extractFromChrome();
  if (chromeTokens) {
    try {
      const result = await saveVerifiedTokens(chromeTokens.token, chromeTokens.cookie);
      return asMcpJson({
        status: "ok",
        code: "refreshed",
        message: "Tokens refreshed from Chrome.",
        user: result.user,
        team: result.team
      });
    } catch (e) {
      return asMcpJson({
        status: "error",
        code: "auth_failed_after_refresh",
        message: (e instanceof Error ? e.message : String(e)),
        next_action: "Refresh Slack in Chrome and rerun slack_refresh_tokens."
      }, true);
    }
  }

  const extractionError = getLastExtractionError();
  if (extractionError?.code === "apple_events_javascript_disabled") {
    return asMcpJson({
      status: "error",
      code: extractionError.code,
      message: extractionError.message,
      detail: extractionError.detail,
      next_action: "In Chrome: View > Developer > Allow JavaScript from Apple Events, then retry. (Only needed for token — cookie is extracted from Chrome's database automatically.)"
    }, true);
  }

  return asMcpJson({
    status: "error",
    code: extractionError?.code || "chrome_extraction_failed",
    message: extractionError?.message || "Could not extract tokens from Chrome.",
    detail: extractionError?.detail || "Ensure Chrome is running with a logged-in Slack tab at app.slack.com.",
    next_action: "Open Slack in Chrome and run slack_refresh_tokens again."
  }, true);
}

/**
 * List conversations handler (with lazy DM discovery)
 */
export async function handleListConversations(args: ToolArguments = {}) {
  const types = optionalString(args.types) || "im,mpim";
  const wantsDMs = types.includes("im") || types.includes("mpim");
  const discoverDMs = parseBool(args.discover_dms); // Robust boolean parsing

  const result = await slackAPI("conversations.list", {
    types: types,
    limit: numericLimit(args.limit, 100),
    exclude_archived: true
  });

  const conversations = await Promise.all((result.channels || []).map(async (c): Promise<Conversation> => {
    let displayName = c.name;
    if (c.is_im && c.user) {
      displayName = await resolveUser(c.user);
    }
    return {
      id: c.id,
      name: displayName,
      type: c.is_im ? "dm" : c.is_mpim ? "group_dm" : c.is_private ? "private_channel" : "public_channel",
      user_id: c.user
    };
  }));

  // Load cached DMs first (fast path)
  const dmCache = loadDMCache();
  for (const [channelId, data] of Object.entries(dmCache.dms || {})) {
    if (!conversations.find(c => c.id === channelId)) {
      conversations.push(data);
    }
  }

  // Only do expensive full DM discovery if explicitly requested
  // This avoids hitting rate limits on large workspaces
  if (wantsDMs && discoverDMs) {
    const newDMs = { ...dmCache.dms };
    let discoveredCount = 0;

    try {
      const usersResult = await slackAPI("users.list", { limit: 200 });
      for (const user of (usersResult.members || [])) {
        if (user.is_bot || user.id === "USLACKBOT" || user.deleted) continue;

        // Skip if we already have this user's DM
        const existingDM = conversations.find(c => c.user_id === user.id && c.type === "dm");
        if (existingDM) continue;

        // Try to open DM with this user
        try {
          const dmResult = await slackAPI("conversations.open", { users: user.id });
          if (dmResult.channel?.id) {
            const channelId = dmResult.channel.id;
            if (!conversations.find(c => c.id === channelId)) {
              const dmData: Conversation = {
                id: channelId,
                name: user.real_name || user.name,
                type: "dm",
                user_id: user.id
              };
              conversations.push(dmData);
              newDMs[channelId] = dmData;
              discoveredCount++;
            }
          }
          // Rate limit protection
          await sleep(50);
        } catch (e) {
          // Skip users we can't DM
        }
      }
    } catch (e) {
      // If users.list fails, continue with what we have
    }

    // Save updated cache
    if (discoveredCount > 0) {
      saveDMCache(newDMs);
    }
  }

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        count: conversations.length,
        conversations,
        cached_dms: Object.keys(dmCache.dms || {}).length,
        hint: !discoverDMs && wantsDMs ? "Use discover_dms:true for full DM discovery (slower)" : undefined
      }, null, 2)
    }]
  };
}

/**
 * Conversations history handler
 */
export async function handleConversationsHistory(args: ToolArguments = {}) {
  const resolveUsers = args.resolve_users !== false;
  const includeRichMessageFields = parseBool(args.include_rich_message_fields);
  const historyParams: HistoryParams = {
    channel: requiredString(args.channel_id, "channel_id"),
    limit: numericLimit(args.limit, 50),
    cursor: optionalString(args.cursor),
    oldest: optionalString(args.oldest),
    latest: optionalString(args.latest),
    include_all_metadata: parseBool(args.include_all_metadata)
  };
  // Only opt into boundary-inclusive reads when a boundary was actually
  // provided — otherwise leave Slack's default behavior untouched.
  if (historyParams.oldest || historyParams.latest) historyParams.inclusive = true;
  const result = await slackAPI("conversations.history", historyParams);

  const messages = await Promise.all((result.messages || []).map(async (msg) => {
    const userName = resolveUsers ? await resolveUser(msg.user) : msg.user;
    return withRichMessageFields({
      ts: msg.ts,
      user: userName,
      user_id: msg.user,
      text: msg.text || "",
      datetime: formatTimestamp(msg.ts),
      has_thread: !!msg.thread_ts && (msg.reply_count ?? 0) > 0,
      reply_count: msg.reply_count
    }, msg, includeRichMessageFields);
  }));

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        channel: requiredString(args.channel_id, "channel_id"),
        message_count: messages.length,
        has_more: result.has_more,
        next_cursor: result.response_metadata?.next_cursor || undefined,
        messages
      }, null, 2)
    }]
  };
}

/**
 * Full conversation export handler
 */
export async function handleGetFullConversation(args: ToolArguments = {}) {
  const maxMessages = Math.min(numericLimit(args.max_messages, 2000), 10000);
  const incompleteThreads: string[] = [];
  const includeThreads = args.include_threads !== false;
  const includeRichMessageFields = parseBool(args.include_rich_message_fields);
  const allMessages = [];
  let cursor: string | undefined;
  let hasMore = true;
  let incompleteHistory = false;
  const historyCursors = new Set<string>();

  // Fetch all messages with pagination
  while (hasMore && allMessages.length < maxMessages) {
    const historyParams: HistoryParams = {
      channel: requiredString(args.channel_id, "channel_id"),
      limit: Math.min(100, maxMessages - allMessages.length),
      oldest: optionalString(args.oldest),
      latest: optionalString(args.latest),
      cursor,
      include_all_metadata: parseBool(args.include_all_metadata)
    };
    // Boundary-inclusive only when a boundary was actually provided —
    // otherwise leave Slack's default behavior untouched.
    if (historyParams.oldest || historyParams.latest) historyParams.inclusive = true;
    const result = await slackAPI("conversations.history", historyParams);

    for (const msg of result.messages || []) {
      const userName = await resolveUser(msg.user);
      const message = withRichMessageFields({
        ts: msg.ts,
        user: userName,
        user_id: msg.user,
        text: msg.text || "",
        datetime: formatTimestamp(msg.ts),
        replies: [] as { ts: string; user: string; text: string; datetime: string | null }[]
      }, msg, includeRichMessageFields);

      // Fetch thread replies if present
      if (includeThreads && (msg.reply_count ?? 0) > 0) {
        try {
          const thread = await readThread(
            historyParams.channel, msg.ts, Boolean(historyParams.include_all_metadata),
          );
          for (const reply of thread) {
            if (reply.ts === msg.ts) continue;
            const replyUserName = await resolveUser(reply.user);
            message.replies.push(withRichMessageFields({
              ts: reply.ts,
              user: replyUserName,
              text: reply.text || "",
              datetime: formatTimestamp(reply.ts)
            }, reply, includeRichMessageFields));
          }
          await sleep(50); // Rate limit
        } catch (e) {
          incompleteThreads.push(msg.ts);
        }
      }

      allMessages.push(message);
    }

    cursor = result.response_metadata?.next_cursor || undefined;
    if (cursor && historyCursors.has(cursor) || !cursor && result.has_more) {
      incompleteHistory = true;
      break;
    }
    if (cursor) historyCursors.add(cursor);
    hasMore = Boolean(cursor);
    if (hasMore && allMessages.length < maxMessages) await sleep(100);
  }

  // Sort chronologically
  allMessages.sort((a, b) => parseFloat(a.ts) - parseFloat(b.ts));

  const output = {
    saved_to: undefined as string | undefined,
    channel: requiredString(args.channel_id, "channel_id"),
    exported_at: new Date().toISOString(),
    total_messages: allMessages.length,
    date_range: {
      oldest: optionalString(args.oldest) ? formatTimestamp(optionalString(args.oldest)) : "beginning",
      latest: optionalString(args.latest) ? formatTimestamp(optionalString(args.latest)) : "now"
    },
    messages: allMessages,
    ...(incompleteThreads.length ? { incomplete_threads: incompleteThreads } : {}),
    ...(incompleteHistory ? { incomplete_history: true } : {})
  };

  // Save to file if requested (restricted to ~/.slack-mcp-exports/ for security)
  if (typeof args.output_file === "string" && args.output_file) {
    const exportDir = join(homedir(), '.slack-mcp-exports');
    // Ensure export directory exists
    try { mkdirSync(exportDir, { recursive: true }); } catch {}

    // Sanitize filename - remove any path traversal attempts
    const sanitizedName = args.output_file
      .replace(/^.*[\\\/]/, '')  // Remove any path components
      .replace(/\.\./g, '')       // Remove .. sequences
      .replace(/[<>:"|?*]/g, '') // Remove invalid chars
      || 'export.json';

    const outputPath = join(exportDir, sanitizedName);
    writeFileSync(outputPath, JSON.stringify(output, null, 2));
    output.saved_to = outputPath;
  }

  return { content: [{ type: "text" as const, text: JSON.stringify(output, null, 2) }] };
}

/**
 * Search messages handler
 */
export async function handleSearchMessages(args: ToolArguments = {}) {
  const includeRichMessageFields = parseBool(args.include_rich_message_fields);
  const result = await slackAPI("search.messages", {
    query: requiredString(args.query, "query"),
    count: numericLimit(args.count, 20),
    sort: "timestamp",
    sort_dir: "desc"
  });

  const matches = await Promise.all((result.messages?.matches || []).map(async (m) => withRichMessageFields({
    ts: m.ts,
    channel: m.channel?.name || m.channel?.id,
    channel_id: m.channel?.id,
    user: await resolveUser(m.user),
    text: m.text,
    datetime: formatTimestamp(m.ts),
    permalink: m.permalink
  }, m, includeRichMessageFields)));

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        query: requiredString(args.query, "query"),
        total: result.messages?.total || 0,
        matches
      }, null, 2)
    }]
  };
}

/**
 * User info handler
 */
export async function handleUsersInfo(args: ToolArguments = {}) {
  const result = await slackAPI("users.info", { user: requiredString(args.user_id, "user_id") });
  const user = result.user;
  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        id: user.id,
        name: user.name,
        real_name: user.real_name,
        display_name: user.profile?.display_name,
        email: user.profile?.email,
        title: user.profile?.title,
        status_text: user.profile?.status_text,
        status_emoji: user.profile?.status_emoji,
        timezone: user.tz,
        is_bot: user.is_bot,
        is_admin: user.is_admin
      }, null, 2)
    }]
  };
}

export async function handleUploadFile(args: ToolArguments = {}) {
  return withWriteLog("slack_upload_file", args, async recorder => {
    const { path, filename, title, alt_text, channel_id, thread_ts, initial_comment } = args;
    if (typeof path !== "string" || !isAbsolute(path)) {
      return invalidArgument("path", "path must be an absolute file path.");
    }
    for (const field of ["filename", "title", "initial_comment"]) {
      const value = args[field];
      if (value !== undefined && (typeof value !== "string" || !value.trim())) {
        return invalidArgument(field, `${field} must be a non-empty string.`);
      }
    }
    if (alt_text !== undefined && (typeof alt_text !== "string" || [...alt_text].length > 1000)) {
      return invalidArgument("alt_text", "alt_text must be a string of at most 1,000 characters.");
    }
    if (channel_id !== undefined && !isSlackConversationId(channel_id)) {
      return invalidArgument("channel_id", "channel_id must be a Slack channel or DM ID.");
    }
    if (thread_ts !== undefined && (!channel_id || !isSlackTimestamp(thread_ts))) {
      return invalidArgument("thread_ts", "thread_ts must be a Slack timestamp and requires channel_id.");
    }
    if (initial_comment !== undefined && !channel_id) {
      return invalidArgument("initial_comment", "initial_comment requires channel_id.");
    }

    let bytes: Buffer<ArrayBuffer>;
    try {
      // Open without waiting on pipes, then inspect the same file we read.
      const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK);
      try {
        const stat = await file.stat();
        if (!stat.isFile() || stat.size === 0) {
          return invalidArgument("path", "path must point to a nonempty regular file.");
        }
        if (stat.size > MAX_UPLOAD_MIB * 1024 * 1024) {
          return invalidArgument("path", `The local file must be at most ${MAX_UPLOAD_MIB} MiB.`);
        }
        // Limit reads to the inspected size plus one byte to detect growth.
        const buffer = Buffer.allocUnsafe(stat.size + 1);
        let length = 0;
        while (length < buffer.byteLength) {
          const { bytesRead } = await file.read(buffer, length, buffer.byteLength - length, length);
          if (bytesRead === 0) break;
          length += bytesRead;
        }
        if (length !== stat.size) return invalidArgument("path", "The file size changed while reading it.");
        bytes = buffer.subarray(0, length);
      } finally {
        await file.close();
      }
    } catch {
      return invalidArgument("path", "Could not read the local file.");
    }
    recorder.recordUpload(bytes.byteLength);
    const name = optionalString(filename) ?? basename(path);
    let file;
    try {
      file = await uploadFile(bytes, {
        filename: name,
        title: optionalString(title),
        alt_txt: alt_text,
        channel_id,
        thread_ts: optionalString(thread_ts),
        initial_comment: optionalString(initial_comment),
      });
    } catch (error) {
      if (!(error instanceof FileCompletionOutcomeUnknown)) throw error;
      recorder.recordUpload(bytes.byteLength, error.fileId);
      return messageWriteError(error.message, {
        status: "outcome_unknown", file_id: error.fileId,
      }, {
        message: "Slack may have completed this upload.",
        next_action: "Check the reserved file ID with Slack's files.info and look for the original share in the destination conversation, if one was requested, before retrying."
      });
    }
    recorder.recordUpload(bytes.byteLength, file.id);
    recorder.verify({ channel: channel_id !== undefined, timestamp: false });
    return asMcpJson({
      status: "uploaded",
      file_id: file.id,
      filename: name,
      title: file.title ?? title ?? name,
      bytes: bytes.byteLength,
      shared: channel_id !== undefined,
    });
  });
}

const FILE_IDS_ERROR = `file_ids must be an array of 1 to ${MAX_MESSAGE_FILES} Slack file IDs starting with F.`;

function validFileIds(value: unknown): value is string[] | undefined {
  return value === undefined || Array.isArray(value) && value.length > 0 &&
    value.length <= MAX_MESSAGE_FILES &&
    value.every(id => typeof id === "string" && SLACK_FILE_ID_PATTERN.test(id));
}

function hasMessageFiles(message: SlackMessage | null | undefined, fileIds: string[]) {
  const files = Array.isArray(message?.files) ? message.files : [];
  return fileIds.every(id => files.some(file => isSlackObject(file) && file.id === id));
}

export async function handleSendMessage(args: ToolArguments = {}) {
  const fileIds = args.file_ids;
  if (!validFileIds(fileIds)) return invalidArgument("file_ids", FILE_IDS_ERROR);
  const threadTs = optionalString(args.thread_ts);
  const channel = requiredString(args.channel_id, "channel_id");
  const text = requiredString(args.text, "text");
  const session = fileIds ? loadTokensReadOnly() : undefined;
  if (fileIds && !session) throw new SlackCredentialsMissing();
  const options = session ? { expectedToken: session.token, allowAutoRefresh: false } : undefined;
  const result = await slackAPI("chat.postMessage", {
    channel,
    text,
    thread_ts: threadTs,
    file_ids: fileIds
  }, options);

  const sent = {
    status: "sent",
    channel: result.channel,
    ts: result.ts,
    thread_ts: threadTs,
    message: result.message?.text,
  };
  if (!fileIds) return asMcpJson(sent);
  if (hasMessageFiles(result.message, fileIds)) return asMcpJson({ ...sent, file_ids: fileIds });

  // Slack can accept chat.postMessage and ignore file_ids. Edit only the new
  // message returned by that post, using the same pinned session.
  let attachmentError = "files_not_confirmed";
  if (isSlackConversationId(result.channel) && isSlackTimestamp(result.ts)) {
    try {
      const updated = await slackAPI("chat.update", {
        channel: result.channel,
        ts: result.ts,
        text: result.message?.text ?? text,
        file_ids: fileIds,
        parse: "none",
      }, { ...options, maxRetries: 0 });
      if (hasMessageFiles(updated.message, fileIds) ||
          hasMessageFiles(await findMessage(result.channel, result.ts), fileIds)) {
        return asMcpJson({ ...sent, file_ids: fileIds });
      }
    } catch (error) {
      if (error instanceof Error && /^[a-z][a-z0-9_]{0,63}$/.test(error.message)) {
        attachmentError = error.message;
      }
    }
  }
  return asMcpJson({
    ...sent,
    status: "sent_without_confirmed_files",
    code: attachmentError,
    next_action: "Read back the sent message before retrying. If files are missing, edit that message with slack_update_message.",
  }, true);
}

/**
 * Re-read a message after chat.delete reported message_not_found. A lookup
 * that runs out of pages can't prove the message is gone, so it returns
 * false and the original error is reported.
 */
async function isGoneOnReread(channel: string, timestamp: string, selfId: string) {
  try {
    return isGoneForSelf(await findMessage(channel, timestamp), selfId);
  } catch (error) {
    if ((error instanceof Error ? error.message : undefined) === "lookup_incomplete") return false;
    throw error;
  }
}

/**
 * Delete message handler. Refuses messages the signed-in user didn't send
 * before calling chat.delete, and maps known Slack errors to clear results.
 */
export async function handleDeleteMessage(args: ToolArguments = {}, guard?: WriteGuardContext) {
  return withWriteLog("slack_delete_message", args, (recorder) => deleteMessage(args, { ignoreAge: false, recorder, ...guard }));
}

/**
 * slack_delete_message_unsafe: the same delete with every guard except the
 * age window, for deliberate cleanup of older messages.
 */
export async function handleDeleteMessageUnsafe(args: ToolArguments = {}, guard?: WriteGuardContext) {
  return withWriteLog("slack_delete_message_unsafe", args, (recorder) => deleteMessage(args, { ignoreAge: true, recorder, ...guard }));
}

async function deleteMessage(args: ToolArguments, { ignoreAge, recorder, ownershipCache, clientEditAge }: GuardedWriteOptions) {
  const invalid = validateTargetArgs(args);
  if (invalid) return invalid;

  const channel = requiredString(args.channel_id, "channel_id");
  const timestamp = requiredString(args.timestamp, "timestamp");
  const details = { channel, timestamp };

  const ownership = await checkOwnMessage(channel, timestamp, {
    expectedText: args.expected_text,
    ownershipCache,
    clientEditAge,
    ignoreAge,
    unsafeTool: "slack_delete_message_unsafe"
  });
  recorder?.verify(ownership.verified);
  if (!ownership.ok) return ownership.result;
  const oldText = ownership.message.text ?? "";

  const sessionChanged = sessionChangedResult(ownership, details);
  if (sessionChanged) return sessionChanged;

  const tracker = createRetryTracker();
  try {
    // No auth retry: a retry could swap in another Chrome session and run
    // the delete as a user the guard never checked.
    // expectedToken also stops a network or rate-limit retry from running
    // under a session another call swapped in during the backoff.
    await slackAPI("chat.delete", { channel, ts: timestamp }, {
      logger: tracker.logger,
      retryOnAuthFail: false,
      expectedToken: ownership.sessionToken
    });
  } catch (error) {
    // The guard just found the message, so message_not_found here means it
    // vanished in between. After a network retry, the first attempt most
    // likely landed; re-check before reporting either way. A thread parent
    // leaves a tombstone at the same ts, which also counts as gone.
    if (
      (error instanceof Error ? error.message : undefined) === "message_not_found" &&
      await isGoneOnReread(channel, timestamp, ownership.selfId)
    ) {
      return asMcpJson({
        status: "probably_deleted",
        ...details,
        old_text: oldText,
        note: tracker.retried
          ? "Probably deleted: a network retry got message_not_found, so the first attempt likely landed. A re-check no longer finds the message."
          : "Probably deleted: Slack reported message_not_found and a re-check no longer finds the message."
      });
    }
    const mapped = writeFailureResult(error, details, tracker);
    if (mapped) return mapped;
    throw error;
  }

  return asMcpJson({
    status: "deleted",
    ...details,
    old_text: oldText
  });
}

/**
 * Update message handler. Sends replacement text with parse=none so Slack markup
 * such as <url|label> survives the edit. Runs the shared target checks
 * before calling chat.update, and maps known Slack errors to clear results.
 */
export const UPDATE_TEXT_MAX_CHARS = 4000;

export async function handleUpdateMessage(args: ToolArguments = {}, guard?: WriteGuardContext) {
  return withWriteLog("slack_update_message", args, (recorder) => updateMessage(args, { ignoreAge: false, recorder, ...guard }));
}

/**
 * slack_update_message_unsafe: the same edit with every guard except the
 * age window, for deliberate cleanup of older messages.
 */
export async function handleUpdateMessageUnsafe(args: ToolArguments = {}, guard?: WriteGuardContext) {
  return withWriteLog("slack_update_message_unsafe", args, (recorder) => updateMessage(args, { ignoreAge: true, recorder, ...guard }));
}

async function updateMessage(args: ToolArguments, { ignoreAge, recorder, ownershipCache, clientEditAge }: GuardedWriteOptions) {
  const invalid = validateTargetArgs(args);
  if (invalid) return invalid;
  const { text, file_ids: fileIds } = args;
  if (!validFileIds(fileIds)) return invalidArgument("file_ids", FILE_IDS_ERROR);
  if (text !== undefined || fileIds === undefined) {
    if (typeof text !== "string" || text.trim() === "") {
      return invalidArgument("text", "text must be a non-empty string or omitted when passing file_ids.");
    }
    if ([...text].length > UPDATE_TEXT_MAX_CHARS) {
      return invalidArgument("text", `text must be at most ${UPDATE_TEXT_MAX_CHARS} characters.`);
    }
  }

  const channel = requiredString(args.channel_id, "channel_id");
  const timestamp = requiredString(args.timestamp, "timestamp");
  const details = { channel, timestamp };

  const ownership = await checkOwnMessage(channel, timestamp, {
    expectedText: args.expected_text,
    ownershipCache,
    clientEditAge,
    ignoreAge,
    unsafeTool: "slack_update_message_unsafe"
  });
  recorder?.verify(ownership.verified);
  if (!ownership.ok) return ownership.result;

  const sessionChanged = sessionChangedResult(ownership, details);
  if (sessionChanged) return sessionChanged;

  const blocks = text === undefined ? ownership.message.blocks : undefined;
  if (blocks !== undefined && !Array.isArray(blocks)) {
    return messageWriteError("message_blocks_unavailable", details, {
      message: "Slack returned message blocks in an unexpected format.",
      next_action: "Read the message in Slack and confirm any replacement text with the user before editing it."
    });
  }
  const tracker = createRetryTracker();
  // Slack clears the text on a file-only update and drops blocks if sent text alone.
  const updateText = text ?? (ownership.message.text ?? "");
  let result;
  try {
    // No auth retry: a retry could swap in another Chrome session and run
    // the edit as a user the guard never checked.
    // expectedToken also stops a network or rate-limit retry from running
    // under a session another call swapped in during the backoff.
    // parse: "none" keeps <url|label> links. chat.update defaults to
    // parse=client, which stores them as literal &lt;…&gt; text; see
    // test/fixtures/message-markup-live.json.
    result = await slackAPI("chat.update", {
      channel,
      ts: timestamp,
      text: updateText,
      blocks,
      file_ids: fileIds,
      parse: "none"
    }, {
      logger: tracker.logger,
      retryOnAuthFail: false,
      expectedToken: ownership.sessionToken,
      // Retrying the file edit would reuse a snapshot the user may have changed.
      maxRetries: fileIds ? 0 : undefined
    });
  } catch (error) {
    const mapped = writeFailureResult(error, details, tracker);
    if (mapped) return mapped;
    throw error;
  }

  return asMcpJson({
    status: "updated",
    ...details,
    old_text: ownership.message.text ?? "",
    text: result.text ?? result.message?.text ?? updateText
  });
}

/**
 * Get thread handler
 */
async function readThread(channel: string, ts: string, includeMetadata: boolean): Promise<SlackMessage[]> {
  const messages = new Map<string, SlackMessage>();
  const seen = new Set<string>();
  let cursor: string | undefined;
  do {
    const page: SlackSuccess<"conversations.replies"> = await slackAPI("conversations.replies", {
      channel, ts, include_all_metadata: includeMetadata, cursor,
    });
    for (const message of page.messages ?? []) messages.set(message.ts, message);
    cursor = page.response_metadata?.next_cursor || undefined;
    if (cursor) {
      if (seen.has(cursor) || seen.size === 49) throw new Error("thread_pagination_incomplete");
      seen.add(cursor);
    } else if (page.has_more) {
      throw new Error("thread_pagination_incomplete");
    }
  } while (cursor);
  return [...messages.values()];
}

export async function handleGetThread(args: ToolArguments = {}) {
  const includeRichMessageFields = parseBool(args.include_rich_message_fields);
  const messagesFromSlack = await readThread(
    requiredString(args.channel_id, "channel_id"),
    requiredString(args.thread_ts, "thread_ts"),
    parseBool(args.include_all_metadata),
  );
  const messages = await Promise.all(messagesFromSlack.map(async (msg) => withRichMessageFields({
    ts: msg.ts,
    user: await resolveUser(msg.user),
    user_id: msg.user,
    text: msg.text || "",
    datetime: formatTimestamp(msg.ts),
    is_parent: msg.ts === args.thread_ts
  }, msg, includeRichMessageFields)));

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        channel: requiredString(args.channel_id, "channel_id"),
        thread_ts: requiredString(args.thread_ts, "thread_ts"),
        message_count: messages.length,
        messages
      }, null, 2)
    }]
  };
}

/**
 * List users handler (with pagination support)
 */
export async function handleListUsers(args: ToolArguments = {}) {
  const maxUsers = numericLimit(args.limit, 500);
  const allUsers = [];
  let cursor: string | undefined;

  do {
    const result: SlackSuccess<"users.list"> = await slackAPI("users.list", {
      limit: Math.min(200, maxUsers - allUsers.length),
      cursor
    });

    const users = (result.members || [])
      .filter(u => !u.deleted && !u.is_bot)
      .map(u => ({
        id: u.id,
        name: u.name,
        real_name: u.real_name,
        display_name: u.profile?.display_name,
        email: u.profile?.email,
        is_admin: u.is_admin
      }));

    allUsers.push(...users);
    cursor = result.response_metadata?.next_cursor;

    // Small delay between pagination requests
    if (cursor && allUsers.length < maxUsers) {
      await sleep(100);
    }
  } while (cursor && allUsers.length < maxUsers);

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({ count: allUsers.length, users: allUsers }, null, 2)
    }]
  };
}

/**
 * Add reaction handler
 */
export async function handleAddReaction(args: ToolArguments = {}) {
  await slackAPI("reactions.add", {
    channel: requiredString(args.channel_id, "channel_id"),
    timestamp: requiredString(args.timestamp, "timestamp"),
    name: requiredString(args.reaction, "reaction")
  });

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        status: "added",
        channel: requiredString(args.channel_id, "channel_id"),
        timestamp: requiredString(args.timestamp, "timestamp"),
        reaction: args.reaction
      }, null, 2)
    }]
  };
}

/**
 * Remove reaction handler
 */
export async function handleRemoveReaction(args: ToolArguments = {}) {
  await slackAPI("reactions.remove", {
    channel: requiredString(args.channel_id, "channel_id"),
    timestamp: requiredString(args.timestamp, "timestamp"),
    name: requiredString(args.reaction, "reaction")
  });

  return {
    content: [{
      type: "text" as const,
      text: JSON.stringify({
        status: "removed",
        channel: requiredString(args.channel_id, "channel_id"),
        timestamp: requiredString(args.timestamp, "timestamp"),
        reaction: args.reaction
      }, null, 2)
    }]
  };
}

/**
 * Mark conversation as read handler
 */
export async function handleConversationsMark(args: ToolArguments = {}) {
  await slackAPI("conversations.mark", {
    channel: requiredString(args.channel_id, "channel_id"),
    ts: requiredString(args.timestamp, "timestamp")
  });

  return asMcpJson({
    status: "marked",
    channel: requiredString(args.channel_id, "channel_id"),
    read_up_to: args.timestamp
  });
}

/**
 * Unread conversations handler - returns channels/DMs with unread messages
 */
export async function handleConversationsUnreads(args: ToolArguments = {}) {
  const types = optionalString(args.types) || "im,mpim,public_channel,private_channel";
  const limit = numericLimit(args.limit, 50);

  const result = await slackAPI("conversations.list", {
    types,
    limit: 200,
    exclude_archived: true
  });

  // Filter to conversations with unreads and resolve names
  const unreads = [];
  for (const c of (result.channels || [])) {
    const unreadCount = c.unread_count_display || c.unread_count || 0;
    if (unreadCount === 0) continue;

    let displayName = c.name;
    if (c.is_im && c.user) {
      displayName = await resolveUser(c.user);
    }

    unreads.push({
      id: c.id,
      name: displayName,
      type: c.is_im ? "dm" : c.is_mpim ? "group_dm" : c.is_private ? "private_channel" : "public_channel",
      unread_count: unreadCount,
      latest_ts: c.latest?.ts || null
    });
  }

  // Sort by unread count descending
  unreads.sort((a, b) => b.unread_count - a.unread_count);

  return asMcpJson({
    total_unread_conversations: unreads.length,
    conversations: unreads.slice(0, limit)
  });
}

/**
 * Search users handler - client-side filter on users.list
 */
// Explicit scan cap for client-side user search: stop paginating after
// scanning this many workspace users (or when the cursor is exhausted) and
// flag the result as truncated so total_matches is never misreported as
// complete.
const USERS_SEARCH_MAX_SCANNED = 1000;

export async function handleUsersSearch(args: ToolArguments = {}) {
  const rawQuery = typeof args.query === "string" ? args.query : "";
  const query = rawQuery.trim().toLowerCase();
  const limit = numericLimit(args.limit, 20);

  // An empty/whitespace query would match every user in the workspace.
  if (!query) {
    return asMcpJson({
      status: "error",
      code: "invalid_arguments",
      message: "query must be a non-empty string (an empty query would match all users).",
      next_action: "Provide a name, display name, real name, or email fragment to search for."
    }, true);
  }

  // Fetch users (paginated) and filter client-side
  const allUsers = [];
  let cursor: string | undefined;
  let scannedUsers = 0;
  let truncated = false;

  do {
    const result: SlackSuccess<"users.list"> = await slackAPI("users.list", {
      limit: 200,
      cursor
    });

    for (const u of (result.members || [])) {
      scannedUsers++;
      if (u.deleted || u.is_bot || u.id === "USLACKBOT") continue;

      const searchFields = [
        u.name,
        u.real_name,
        u.profile?.display_name,
        u.profile?.email
      ].filter((field): field is string => typeof field === "string" && field.length > 0).map(s => s.toLowerCase());

      if (searchFields.some(f => f.includes(query))) {
        allUsers.push({
          id: u.id,
          name: u.name,
          real_name: u.real_name,
          display_name: u.profile?.display_name,
          email: u.profile?.email,
          title: u.profile?.title,
          is_admin: u.is_admin
        });
      }
    }

    cursor = result.response_metadata?.next_cursor;
    if (cursor && scannedUsers >= USERS_SEARCH_MAX_SCANNED) {
      truncated = true;
      break;
    }
    if (cursor) await sleep(100);
  } while (cursor);

  return asMcpJson({
    query: rawQuery,
    count: Math.min(allUsers.length, limit),
    total_matches: allUsers.length,
    truncated,
    users: allUsers.slice(0, limit)
  });
}

// ============ Workflow Profile Primitives (OSS) ============

/**
 * Save (or update) a workflow profile to ~/.slack-mcp-workflows.json
 * Profile binds a workflow_kind to channels + priority_people + retention + cadence.
 */
export async function handleWorkflowSave(args: ToolArguments = {}) {
  const safeArgs = args || {};
  const result = workflowSaveProfile({
    profile_name: safeArgs.profile_name,
    workflow_kind: safeArgs.workflow_kind,
    channels: safeArgs.channels,
    priority_people: safeArgs.priority_people,
    retention_mode: safeArgs.retention_mode,
    summary_cadence: safeArgs.summary_cadence,
  });
  if (!result.ok) {
    return asMcpJson({ error: "invalid_workflow_profile", errors: result.errors }, true);
  }
  return asMcpJson({
    ok: true,
    profile_name: result.profile_name,
    profile: result.profile,
    note: "Profile saved locally. Hosted free tier syncs profiles automatically when you connect your account; OSS-only mode keeps them on your machine.",
  });
}

/**
 * List saved workflow profiles, optionally filtered by workflow_kind.
 */
export async function handleWorkflows(args: ToolArguments = {}) {
  const result = workflowListProfiles({ workflow_kind: args && args.workflow_kind });
  if (!result.ok) {
    return asMcpJson({ error: "invalid_workflow_filter", errors: result.errors }, true);
  }
  return asMcpJson({
    ok: true,
    count: result.profiles.length,
    workflow_kinds: ALLOWED_WORKFLOW_KINDS_LIST,
    profiles: result.profiles,
  });
}

// ============ Hosted-Only AI Tool Stubs ============
// These three tools appear in the OSS package's MCP tool list so users
// discover them. The handlers return a structured upgrade message —
// actual execution happens on the hosted worker (mcp.revasserlabs.com).

const HOSTED_UPGRADE_PAYLOAD = {
  error: "tool_requires_hosted",
  message: "This tool needs hosted mode (Vectorize + Workers AI). Get free monthly credits at mcp.revasserlabs.com — no card required.",
  signup_url: "https://mcp.revasserlabs.com/signup",
  upgrade_url: "https://mcp.revasserlabs.com/pricing",
  free_tier_quota: "2,000 requests/mo + 25 AI tool calls/mo (no card)",
  pro_value_prop: "Pro $19/mo unlocks unlimited requests and AI tool calls, permanent OAuth (no token rotation).",
};

export async function handleSmartSearch(args: ToolArguments = {}) {
  return asMcpJson(
    {
      ...HOSTED_UPGRADE_PAYLOAD,
      requested: { tool: "slack_smart_search", args: args || {} },
    },
    true
  );
}

export async function handleCatchMeUp(args: ToolArguments = {}) {
  return asMcpJson(
    {
      ...HOSTED_UPGRADE_PAYLOAD,
      requested: { tool: "slack_catch_me_up", args: args || {} },
    },
    true
  );
}

export async function handleTriage(args: ToolArguments = {}) {
  return asMcpJson(
    {
      ...HOSTED_UPGRADE_PAYLOAD,
      requested: { tool: "slack_triage", args: args || {} },
    },
    true
  );
}

// ============ Shared Tool Dispatch Map ============
// Single source of truth mapping every advertised tool name (lib/tools.ts)
// to its handler. Local sessions and hosted HTTP both use this registry.

export const TOOL_HANDLERS = Object.freeze({
  ...activityHandlers,
  slack_token_status: handleTokenStatus,
  slack_health_check: handleHealthCheck,
  slack_refresh_tokens: handleRefreshTokens,
  slack_list_conversations: handleListConversations,
  slack_conversations_history: handleConversationsHistory,
  slack_get_full_conversation: handleGetFullConversation,
  slack_search_messages: handleSearchMessages,
  slack_users_info: handleUsersInfo,
  slack_upload_file: handleUploadFile,
  slack_send_message: handleSendMessage,
  slack_delete_message: handleDeleteMessage,
  slack_delete_message_unsafe: handleDeleteMessageUnsafe,
  slack_update_message: handleUpdateMessage,
  slack_update_message_unsafe: handleUpdateMessageUnsafe,
  slack_get_thread: handleGetThread,
  slack_list_users: handleListUsers,
  slack_add_reaction: handleAddReaction,
  slack_remove_reaction: handleRemoveReaction,
  slack_conversations_mark: handleConversationsMark,
  slack_conversations_unreads: handleConversationsUnreads,
  slack_users_search: handleUsersSearch,
  // Workflow profile primitives (OSS local JSON store)
  slack_workflow_save: handleWorkflowSave,
  slack_workflows: handleWorkflows,
  // Hosted-only AI tools (OSS = upgrade stubs)
  slack_smart_search: handleSmartSearch,
  slack_catch_me_up: handleCatchMeUp,
  slack_triage: handleTriage,
} satisfies Record<SlackToolName, (args: ToolArguments) => Promise<CallToolResult>>);

// Dynamic names come from MCP clients, so only own registry entries are tools.
export function lookupTool(name: string):
  ((args?: ToolArguments, guard?: WriteGuardContext) => Promise<CallToolResult>) | undefined {
  return Object.hasOwn(TOOL_HANDLERS, name) ? TOOL_HANDLERS[name as SlackToolName] : undefined;
}
