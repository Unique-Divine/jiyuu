/**
 * Write Log
 *
 * One structured stderr line per upload, edit, or delete attempt, so changes to Slack
 * messages leave a local record beyond the agent's chat. The line carries
 * only identifiers and outcome codes: never tokens, cookies, or message text.
 *
 * channel_id and timestamp come from the agent, so their shape proves
 * nothing: "C0NF1DENT1AL" looks like a channel ID. The log writes the channel
 * only after Slack answered conversations.history for it, and the timestamp
 * only after Slack returned that message. Otherwise both are null, and so is
 * age_hours, since it comes from the timestamp.
 *
 * Format:
 *   slack-mcp write {"tool":"slack_delete_message","channel":"D0123","timestamp":"1794916496.123799","status":"deleted","code":null,"age_hours":0.2}
 */

import { SLACK_CONVERSATION_ID_PATTERN } from "./message-ownership.ts";

import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { isSlackObject, SLACK_FILE_ID_PATTERN } from "./slack-api-types.ts";

export type VerifiedTarget = { channel: boolean; timestamp: boolean };
export interface WriteRecorder {
  verify(verified?: VerifiedTarget): void;
  recordUpload(bytes: number, fileId?: string): void;
}

type UploadLog = { bytes: number | null; file_id: string | null };
type LogEntry = {
  tool: string;
  args?: Record<string, unknown>;
  status?: unknown;
  code?: unknown;
  verified?: VerifiedTarget | null;
  upload?: UploadLog;
  now?: number;
};

const LOG_PREFIX = "slack-mcp write";
const TS_PATTERN = /^\d{1,12}\.\d{1,9}$/;
const CODE_PATTERN = /^[a-z][a-z0-9_]{0,63}$/;

let sink = (line: string) => console.error(line);

/**
 * Replace where log lines go. Returns the previous sink so tests can restore
 * it.
 */
export function setWriteLogSink(next: typeof sink) {
  const previous = sink;
  sink = next;
  return previous;
}

// The shape checks are a second guard; Slack verification is the main one.
function safeChannel(value: unknown) {
  return typeof value === "string" && SLACK_CONVERSATION_ID_PATTERN.test(value) ? value : null;
}

function safeTimestamp(value: unknown) {
  return typeof value === "string" && TS_PATTERN.test(value) ? value : null;
}

function safeCode(value: unknown) {
  return typeof value === "string" && CODE_PATTERN.test(value) ? value : null;
}

/**
 * Message age in hours, to one decimal, or null for an invalid timestamp.
 */
export function ageHours(timestamp: unknown, now = Date.now()) {
  const ts = safeTimestamp(timestamp);
  if (!ts) return null;
  return Math.round(((now - Number(ts) * 1000) / 3_600_000) * 10) / 10;
}

/**
 * Status and error code from a tool result. The result's text is JSON that
 * may include message text, so only the status and code fields are read.
 */
function outcomeOf(result: CallToolResult) {
  try {
    const first = result.content[0];
    const parsed: unknown = JSON.parse(first?.type === "text" ? first.text : "{}");
    const payload = isSlackObject(parsed) ? parsed : {};
    return {
      status: safeCode(payload.status) ?? (result?.isError ? "error" : null),
      code: safeCode(payload.code)
    };
  } catch {
    return { status: result?.isError ? "error" : null, code: null };
  }
}

/**
 * Build the log line for one attempt. Pure, for tests.
 */
export function formatWriteLogLine({ tool, args, status, code, verified, upload, now = Date.now() }: LogEntry) {
  const entry = {
    tool: safeCode(tool),
    channel: verified?.channel ? safeChannel(args?.channel_id) : null,
    timestamp: verified?.timestamp ? safeTimestamp(args?.timestamp) : null,
    status: safeCode(status),
    code: safeCode(code),
    age_hours: verified?.timestamp ? ageHours(args?.timestamp, now) : null,
    ...upload
  };
  return `${LOG_PREFIX} ${JSON.stringify(entry)}`;
}

/**
 * Run a write handler and log one line for the attempt, whether it returns a
 * result or throws. The handler receives a recorder and calls
 * `recorder.verify(ownership.verified)` with what Slack confirmed.
 */
export async function withWriteLog<T extends CallToolResult>(tool: string, args: Record<string, unknown> | undefined, run: (recorder: WriteRecorder) => Promise<T>) {
  let upload: UploadLog | undefined = tool === "slack_upload_file" ? { bytes: null, file_id: null } : undefined;
  const recorder = {
    verified: null as VerifiedTarget | null,
    verify(verified?: VerifiedTarget) {
      if (verified) recorder.verified = verified;
    },
    recordUpload(bytes: number, fileId?: string) {
      upload = { bytes, file_id: fileId && SLACK_FILE_ID_PATTERN.test(fileId) ? fileId : null };
    }
  };
  let result;
  try {
    result = await run(recorder);
  } catch (error) {
    // A thrown Slack error's message is its code, such as invalid_auth.
    logSafely({ tool, args, status: "thrown", code: error instanceof Error ? error.message : undefined, verified: recorder.verified, upload });
    throw error;
  }
  logSafely({ tool, args, ...outcomeOf(result), verified: recorder.verified, upload });
  return result;
}

function logSafely(entry: LogEntry) {
  try {
    sink(formatWriteLogLine(entry));
  } catch {
    // Logging must never change the tool's outcome.
  }
}
