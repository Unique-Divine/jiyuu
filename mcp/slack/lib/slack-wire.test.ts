import { expect, test } from "bun:test";
import type { CallToolRequest, CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { callTool as stdioCall } from "../src/server.ts";
import { createHttpToolHandlers } from "../lib/http-tools.ts";
import { clearUserCache, resolveUser, slackAPI } from "../lib/slack-client.ts";
import fixtures from "./slack-wire.fixture.json";
import { stubSlackApi } from "./slack-api-stub-fixture.ts";
import { fixtureCredentialStore } from "./credential-store-fixture.ts";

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
