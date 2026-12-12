import { createHash } from "node:crypto";
import { expect, test } from "bun:test";
import { mkdtemp, rm, truncate, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { CallToolRequest, CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { callTool as stdioCall } from "../src/server.ts";
import { createHttpToolHandlers } from "../lib/http-tools.ts";
import { MAX_UPLOAD_MIB } from "./slack-api-types.ts";
import { clearUserCache, resolveUser, slackAPI } from "../lib/slack-client.ts";
import fixtures from "./slack-wire.fixture.json";
import { stubSlackApi } from "./slack-api-stub-fixture.ts";
import { fixtureCredentialStore } from "./credential-store-fixture.ts";
import { setWriteLogSink } from "./write-log.ts";

const transports = [
  ["stdio", stdioCall],
  ["http", createHttpToolHandlers({}).callTool],
] as const;

function request(name: string, args: Record<string, unknown>): CallToolRequest {
  return { method: "tools/call", params: { name, arguments: args } };
}

function payload(result: CallToolResult): unknown {
  const first = result.content[0];
  if (first?.type !== "text") throw new Error("Expected a text response");
  return JSON.parse(first.text);
}

const upload = fixtures.upload;
const uploadMethod = "files.getUploadURLExternal";
const completeMethod = "files.completeUploadExternal";
const uploadUrl = upload.providers[uploadMethod].upload_url;
const fileBytes = new Uint8Array([0, 255, 1, 128]);

const badUploadUrls = {
  "bad host": "https://files.slack.com.example.org/upload",
  "insecure protocol": "http://files.slack.com/upload",
  "blob URL": "blob:https://files.slack.com/upload",
};

for (const scenario of [
  "shared", "unshared", "reservation failed", "bad host", "insecure protocol", "blob URL",
  "redirect", "byte POST failed", "completion failed", "completion disconnected", "completion malformed",
  "completion missing ID", "completion internal error",
] as const) {
  test(`stdio replays file upload wire requests when ${scenario}`, async () => {
    const dir = await mkdtemp(join(tmpdir(), "slack-upload-"));
    const path = join(dir, "source.png");
    const requests: { path: string; bytes: number[]; type: string | null; auth: string | null; cookie: string | null }[] = [];
    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        const path = new URL(req.url).pathname;
        requests.push({
          path,
          bytes: [...new Uint8Array(await req.arrayBuffer())],
          type: req.headers.get("content-type"),
          auth: req.headers.get("authorization"),
          cookie: req.headers.get("cookie"),
        });
        if (scenario === "redirect") return new Response(null, { status: 307, headers: { Location: "/unexpected" } });
        return new Response("upload fixture response", { status: scenario === "byte POST failed" ? 503 : 200 });
      }
    });
    const badUrl = Object.hasOwn(badUploadUrls, scenario) ? badUploadUrls[scenario as keyof typeof badUploadUrls] : undefined;
    const api = stubSlackApi({
      [uploadMethod]: scenario === "reservation failed" ? { ok: false, error: "invalid_arguments" } : {
        ...upload.providers[uploadMethod],
        upload_url: badUrl ?? uploadUrl,
      },
      [completeMethod]: () => {
        switch (scenario) {
          case "completion failed": return { ok: false, error: "invalid_channel" };
          case "completion disconnected": throw Object.assign(new Error("socket hang up"), { code: "ECONNRESET" });
          case "completion malformed": return new Response("Bad Gateway", { status: 502 });
          case "completion missing ID": return { ok: true, files: [] };
          case "completion internal error": return { ok: false, error: "internal_error" };
          default: return upload.providers[completeMethod];
        }
      },
    }, { url: uploadUrl, target: server.url });
    const logs: string[] = [];
    const restoreSink = setWriteLogSink(line => logs.push(line));
    try {
      await writeFile(path, fileBytes);
      const result = await stdioCall(request("slack_upload_file",
        scenario === "unshared" ? { path } : { ...upload.arguments, path }));
      const sentBytes = scenario !== "reservation failed" && !badUrl;
      expect(requests).toEqual(sentBytes ? [{
        path: "/", bytes: [...fileBytes], type: "image/png", auth: null, cookie: null,
      }] : []);
      expect(api.wireCalls[0].contentType).toStartWith("application/x-www-form-urlencoded");
      if (scenario === "shared" || scenario === "unshared") {
        expect(result.isError).toBeUndefined();
        expect(api.wireCalls[1].contentType).toStartWith("application/json");
        if (scenario === "shared") {
          expect(api.calls).toEqual(upload.requests);
          expect(payload(result)).toEqual(upload.response);
        } else {
          expect(api.calls).toEqual([
            { method: uploadMethod, params: { filename: "source.png", length: "4" } },
            { method: completeMethod, params: { files: [{ id: upload.response.file_id }] } },
          ]);
          expect(payload(result)).toEqual({ ...upload.response, filename: "source.png", shared: false });
        }
        expect(logs).toHaveLength(1);
        expect(JSON.parse(logs[0].slice("slack-mcp write ".length))).toMatchObject({
          tool: "slack_upload_file", status: "uploaded", file_id: upload.response.file_id, bytes: 4,
          channel: scenario === "shared" ? upload.arguments.channel_id : null,
        });
      } else if (scenario.startsWith("completion ") && scenario !== "completion failed") {
        expect(result.isError).toBe(true);
        expect(payload(result)).toMatchObject({
          status: "outcome_unknown", code: "file_completion_outcome_unknown", file_id: upload.response.file_id,
          next_action: expect.stringContaining("original share"),
        });
        expect(api.calls).toEqual(upload.requests);
        expect(logs).toHaveLength(1);
        expect(JSON.parse(logs[0].slice("slack-mcp write ".length))).toMatchObject({
          tool: "slack_upload_file", status: "outcome_unknown", file_id: upload.response.file_id, bytes: 4, channel: null,
        });
      } else {
        const messages = {
          "reservation failed": "invalid_arguments",
          "bad host": "invalid_upload_url",
          "insecure protocol": "invalid_upload_url",
          "blob URL": "invalid_upload_url",
          "redirect": "Slack file upload failed (HTTP 307)",
          "byte POST failed": "Slack file upload failed (HTTP 503)",
          "completion failed": "invalid_channel",
        };
        expect(result.isError).toBe(true);
        expect(payload(result)).toMatchObject({ code: "tool_call_failed", message: messages[scenario as keyof typeof messages] });
        expect(api.calls).toEqual(scenario === "completion failed" ? upload.requests : upload.requests.slice(0, 1));
        expect(logs).toHaveLength(1);
        expect(JSON.parse(logs[0].slice("slack-mcp write ".length))).toMatchObject({
          tool: "slack_upload_file", status: "thrown", file_id: null, bytes: 4, channel: null,
        });
      }
      expect(logs[0]).not.toContain(uploadUrl);
      expect(logs[0]).not.toContain(path);
    } finally {
      setWriteLogSink(restoreSink);
      api.restore();
      await server.stop(true);
      await rm(dir, { recursive: true, force: true });
    }
  });
}

test("upload rejects invalid local inputs before contacting Slack", async () => {
  const dir = await mkdtemp(join(tmpdir(), "slack-upload-"));
  const file = join(dir, "empty.png");
  const api = stubSlackApi({});
  try {
    await writeFile(file, "");
    for (const path of ["relative.png", dir, file, join(dir, "missing")]) {
      const result = await stdioCall(request("slack_upload_file", { path }));
      expect(result.isError).toBe(true);
      expect(payload(result)).toMatchObject({ code: "invalid_argument", field: "path" });
    }
    for (const [field, value] of [
      ["alt_text", "🦉".repeat(1001)],
      ["thread_ts", "1700000000.000001"],
      ["initial_comment", "A share needs a channel."],
    ]) {
      const result = await stdioCall(request("slack_upload_file", { path: file, [field]: value }));
      expect(result.isError).toBe(true);
      expect(payload(result)).toMatchObject({ code: "invalid_argument", field });
    }
    await truncate(file, MAX_UPLOAD_MIB * 1024 * 1024 + 1);
    const oversized = await stdioCall(request("slack_upload_file", { path: file }));
    expect(oversized.isError).toBe(true);
    expect(payload(oversized)).toMatchObject({
      code: "invalid_argument", field: "path", message: `The local file must be at most ${MAX_UPLOAD_MIB} MiB.`,
    });
    expect(api.calls).toEqual([]);
  } finally {
    api.restore();
    await rm(dir, { recursive: true, force: true });
  }
});

for (const [transport, call] of transports) {
  test(`${transport} matches the golden history request and rich response`, async () => {
    const example = fixtures.history;
    const api = stubSlackApi({ "conversations.history": example.provider });
    try {
      const result = await call(request("slack_conversations_history", example.arguments));
      expect(result.isError).toBeUndefined();
      expect(payload(result)).toEqual(example.response);
      expect(api.calls).toEqual(example.requests);
      expect(api.wireCalls[0].contentType).toStartWith("application/json");
    } finally { api.restore(); }
  });

  test(`${transport} follows the golden thread cursor as form data`, async () => {
    const example = fixtures.thread;
    const api = stubSlackApi({
      "conversations.replies": (params: Record<string, unknown>) => params.cursor ? example.nextPage : example.firstPage,
    });
    try {
      const result = await call(request("slack_get_thread", example.arguments));
      expect(result.isError).toBeUndefined();
      expect(payload(result)).toEqual(example.response);
      expect(api.calls).toEqual(example.requests);
      expect(api.wireCalls[1].contentType).toStartWith("application/x-www-form-urlencoded");
    } finally { api.restore(); }
  });

  for (const [tool, example] of [
    ["slack_search_messages", fixtures.search],
    ["slack_activity_feed", fixtures.activity],
  ] as const) {
    test(`${transport} replays the golden ${tool} request and response`, async () => {
      clearUserCache();
      const api = stubSlackApi(example.providers);
      try {
        const result = await call(request(tool, example.arguments));
        expect(result.isError).toBeUndefined();
        expect(payload(result)).toEqual(example.response);
        expect(api.calls).toEqual(example.requests);
        expect(api.wireCalls.map(call => call.contentType)).toEqual(
          example.requests.map(() => "application/x-www-form-urlencoded; charset=utf-8"),
        );
      } finally {
        api.restore();
        clearUserCache();
      }
    });
  }

  test(`${transport} points a missing profile to doctor`, async () => {
    const restore = fixtureCredentialStore();
    try {
      const result = await call(request("slack_search_messages", { query: "synthetic" }));
      expect(result.isError).toBe(true);
      expect(payload(result)).toEqual({
        status: "error", code: "missing_credentials",
        message: "No encrypted Slack profile is available.",
        next_action: "Run bunx @uniquedivine/mcp-slack --doctor to find the existing login or start setup.",
      });
    } finally { restore(); }
  });
}

test("Slack HTTP 429 with a plain-text body obeys the existing retry budget", async () => {
  let remaining = 2;
  const api = stubSlackApi({ "conversations.history": () => {
    if (--remaining) return new Response("Too many requests", { status: 429, headers: { "Retry-After": "0" } });
    return fixtures.history.provider;
  } });
  try {
    const options = { allowAutoRefresh: false, maxRetries: 1, logger: {} };
    const result = await slackAPI("conversations.history", { channel: "C000000001" }, options);
    expect(result.ok).toBe(true);
    expect(api.calls.length).toBe(2);
    remaining = 2;
    await expect(slackAPI("conversations.history", { channel: "C000000001" }, { ...options, maxRetries: 0 }))
      .rejects.toThrow("ratelimited");
    expect(api.calls.length).toBe(3);
  } finally { api.restore(); }
});

test("a 429 delays the next caller of the same method after the first exhausts its retries", async () => {
  const received: number[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch() {
      received.push(performance.now());
      if (received.length === 1) return new Response(null, { status: 429, headers: { "Retry-After": "1" } });
      return Response.json(fixtures.history.provider);
    },
  });
  const api = stubSlackApi({ "auth.test": { ok: true, user_id: "U000000001" } }, {
    url: "https://slack.com/api/conversations.history", target: server.url,
  });
  const options = { allowAutoRefresh: false, maxRetries: 0, logger: {} };
  const history = () => slackAPI("conversations.history", { channel: "C000000001" }, options);
  try {
    await expect(history()).rejects.toThrow("ratelimited");
    const waiting = history();
    expect((await slackAPI("auth.test", {}, options)).user_id).toBe("U000000001");
    expect(received).toHaveLength(1);
    expect((await waiting).ok).toBe(true);
    expect(received).toHaveLength(2);
    expect(received[1] - received[0]).toBeGreaterThanOrEqual(1_000);
  } finally {
    api.restore();
    await server.stop(true);
  }
});

for (const [name, method, extra] of [
  ["slack_admin_delete_message", "chat.delete", { apply: true }],
  ["slack_delete_message", "chat.delete", {}],
  ["slack_update_message", "chat.update", { text: "replacement" }],
  ["slack_update_message", "chat.update", { file_ids: ["F000000001"] }],
] as const) {
  test(`${name} checks the target after the shared cooldown (${JSON.stringify(extra)})`, async () => {
    const text = "Approved text";
    const channel = "C000000001";
    const user = "U000000001";
    const workspace = "T000000001";
    const ts = (Date.now() / 1000).toFixed(6);
    const sha256 = createHash("sha256").update(JSON.stringify({
      attachments: [], blocks: [], files: [], text,
    })).digest("hex");
    let attempts = 0;
    let limitedAt = 0;
    const provider = Bun.serve({
      hostname: "127.0.0.1", port: 0,
      fetch() {
        if (++attempts === 1) {
          limitedAt = performance.now();
          return new Response(null, { status: 429, headers: { "Retry-After": "0.6" } });
        }
        return Response.json({ ok: true, ts, channel, text });
      },
    });
    let readAt = 0;
    const api = stubSlackApi({
      "auth.test": { ok: true, user_id: user, team_id: workspace },
      "users.info": { ok: true, user: { id: user, is_bot: false, is_admin: true } },
      "conversations.history": () => {
        readAt = performance.now();
        const current = readAt - limitedAt >= 300 ? "A newer message" : text;
        return { ok: true, messages: [{ ts, user, text: current }] };
      },
    }, { url: `https://slack.com/api/${method}`, target: provider.url });
    try {
      await expect(slackAPI(method, { channel, ts, text }, { maxRetries: 0, allowAutoRefresh: false }))
        .rejects.toThrow("ratelimited");
      const result = await stdioCall(request(name, {
        channel_id: channel, timestamp: ts, expected_text: text, workspace_id: workspace,
        expected_author: user, expected_sha256: sha256, ...extra,
      }));
      expect(payload(result)).toMatchObject({ code: "apply" in extra ? "content_mismatch" : "text_mismatch" });
      expect(readAt - limitedAt).toBeGreaterThanOrEqual(600);
      expect(attempts).toBe(1);
    } finally {
      api.restore();
      await provider.stop(true);
    }
  });
}

test("a write refuses expired verification and a cooldown that started after verification", async () => {
  const api = stubSlackApi({
    "chat.update": new Response(null, { status: 429, headers: { "Retry-After": "0.4" } }),
  });
  const params = { channel: "C000000001", ts: "1000.000001", text: "replacement" };
  try {
    await expect(slackAPI("chat.update", params, { verifiedAt: performance.now() - 301 }))
      .rejects.toThrow("verification_expired");
    const verifiedAt = performance.now();
    await expect(slackAPI("chat.update", params, { maxRetries: 0, allowAutoRefresh: false })).rejects.toThrow("ratelimited");
    await expect(slackAPI("chat.update", params, { verifiedAt })).rejects.toThrow("verification_expired");
    expect(api.calls).toHaveLength(1);
  } finally {
    api.restore();
    await Bun.sleep(400);
  }
});

test("full export reports threads that fail instead of implying completeness", async () => {
  const channel = fixtures.thread.arguments.channel_id;
  const ts = fixtures.thread.arguments.thread_ts;
  const api = stubSlackApi({
    "conversations.history": { ok: true, messages: [{ ts, text: "Synthetic parent", reply_count: 1 }] },
    "conversations.replies": { ok: false, error: "thread_not_found" },
  });
  try {
    const result = await stdioCall(request("slack_get_full_conversation", { channel_id: channel }));
    expect(result.isError).toBeUndefined();
    expect(payload(result)).toMatchObject({ incomplete_threads: [ts], messages: [{ ts, replies: [] }] });
  } finally { api.restore(); }
});

test("a transient user lookup cannot poison the display-name cache", async () => {
  clearUserCache();
  let attempts = 0;
  const api = stubSlackApi({
    "users.info": () => (++attempts === 1
      ? { ok: false, error: "temporarily_unavailable" }
      : { ok: true, user: { id: "U000000001", real_name: "Fixture User" } }),
  });
  try {
    expect(await resolveUser("U000000001", { allowAutoRefresh: false })).toBe("U000000001");
    expect(await resolveUser("U000000001", { allowAutoRefresh: false })).toBe("Fixture User");
    expect(await resolveUser("U000000001", { allowAutoRefresh: false })).toBe("Fixture User");
    expect(api.calls.length).toBe(2);
  } finally {
    api.restore();
    clearUserCache();
  }
});

test("a top-level send returns the result of its single Slack write", async () => {
  const channel = fixtures.history.arguments.channel_id;
  const ts = fixtures.thread.arguments.thread_ts;
  const api = stubSlackApi({ "chat.postMessage": { ok: true, channel, ts, message: { ts, text: "Synthetic message" } } });
  try {
    const result = await stdioCall(request("slack_send_message", { channel_id: channel, text: "Synthetic message" }));
    expect(result.isError).toBeUndefined();
    expect(payload(result)).toEqual({ status: "sent", channel, ts, message: "Synthetic message" });
    expect(api.calls).toEqual([{ method: "chat.postMessage", params: { channel, text: "Synthetic message" } }]);
  } finally { api.restore(); }
});

for (const scenario of ["attached", "ignored", "edit rejected", "edit rate limited", "session changed"] as const) {
  test(`send with file IDs reports the actual attachment result when ${scenario}`, async () => {
    const channel = fixtures.history.arguments.channel_id;
    const thread_ts = fixtures.thread.arguments.thread_ts;
    const ts = "1700000001.000002";
    const text = "Open <https://example.org|the report>";
    const file_ids = ["F000000001"];
    const files = file_ids.map(id => ({ id }));
    let currentText = text;
    const api = stubSlackApi({
      "chat.postMessage": () => {
        if (scenario === "session changed") api.setToken("xoxc-test-other-session");
        return { ok: true, channel, ts, message: { ts, text, files: scenario === "attached" ? files : [] } };
      },
      "chat.update": params => {
        if (scenario === "edit rejected") return { ok: false, error: "file_not_found" };
        if (scenario === "edit rate limited" && currentText === text) {
          currentText = "Corrected after posting";
          return new Response(null, { status: 429, headers: { "Retry-After": "0" } });
        }
        currentText = String(params.text);
        return { ok: true, channel, ts, message: { ts, text: currentText, files } };
      },
    });
    try {
      const result = await stdioCall(request("slack_send_message", {
        channel_id: channel, text, thread_ts, file_ids,
      }));
      const posted = { method: "chat.postMessage", params: { channel, text, thread_ts, file_ids } };
      const edited = { method: "chat.update", params: { channel, ts, text, file_ids, parse: "none" } };
      expect(api.calls).toEqual(scenario === "attached" || scenario === "session changed" ? [posted] : [posted, edited]);
      if (scenario === "attached" || scenario === "ignored") {
        expect(result.isError).toBeUndefined();
        expect(payload(result)).toEqual({ status: "sent", channel, ts, thread_ts, message: text, file_ids });
      } else {
        expect(result.isError).toBe(true);
        expect(payload(result)).toMatchObject({
          status: "sent_without_confirmed_files", channel, ts,
          code: scenario === "edit rejected" ? "file_not_found"
            : scenario === "edit rate limited" ? "ratelimited" : "session_changed",
        });
        if (scenario === "edit rate limited") expect(currentText).toBe("Corrected after posting");
      }
    } finally { api.restore(); }
  });
}

test("full export follows a cursor without has_more and reports a repeated cursor", async () => {
  const channel = fixtures.history.arguments.channel_id;
  const api = stubSlackApi({
    "conversations.history": params => ({
      ok: true,
      messages: params.cursor ? [] : [fixtures.thread.firstPage.messages[0]],
      response_metadata: { next_cursor: "fixture-cursor" },
    }),
  });
  try {
    const result = await stdioCall(request("slack_get_full_conversation", {
      channel_id: channel, include_threads: false,
    }));
    expect(payload(result)).toMatchObject({ incomplete_history: true, total_messages: 1 });
    expect(api.calls.map(call => call.params.cursor)).toEqual([undefined, "fixture-cursor"]);
  } finally { api.restore(); }
});
