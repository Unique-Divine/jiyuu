import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { adminDeleteEnabled, handleAdminDeleteMessage } from "../lib/admin-delete.js";
import { createHttpToolHandlers } from "../lib/http-tools.js";
import { callTool } from "../src/server.js";
import { stubSlackApi } from "./helpers/slack-api-stub.js";

const envKey = "SLACK_MCP_ENABLE_ADMIN_DELETE";
const savedOptIn = process.env[envKey];
const self = "U0SELF0001";
const workspace = "T0123456789";
const text = "Covered source text";
const preview = {
  workspace_id: workspace,
  channel_id: "C0123456789",
  timestamp: "1796146493.514739",
  expected_author: "U0OTHER002",
};
const sha256 = createHash("sha256").update(JSON.stringify({
  attachments: [], blocks: [], files: [], text,
})).digest("hex");
const apply = { ...preview, expected_sha256: sha256, apply: true };
let stub;

afterEach(() => {
  stub?.restore();
  stub = undefined;
  if (savedOptIn === undefined) delete process.env[envKey];
  else process.env[envKey] = savedOptIn;
});

function mock(overrides = {}, message = {}) {
  process.env[envKey] = "true";
  let deleted = false;
  stub = stubSlackApi({
    "auth.test": { ok: true, team_id: workspace, user_id: self },
    "users.info": { ok: true, user: { id: self, is_bot: false, is_admin: true } },
    "conversations.history": () => ({
      ok: true,
      messages: deleted ? [] : [{ ts: preview.timestamp, user: preview.expected_author, text, ...message }]
    }),
    "chat.delete": () => {
      deleted = true;
      return { ok: true };
    },
    ...overrides,
  });
}

function deletes() {
  return stub.calls.filter((call) => call.method === "chat.delete");
}

async function payload(args) {
  return JSON.parse((await handleAdminDeleteMessage(args)).content[0].text);
}

test("admin deletion is off by default and never exposed over HTTP", async () => {
  delete process.env[envKey];
  expect(adminDeleteEnabled()).toBe(false);
  expect((await payload(apply)).code).toBe("admin_delete_disabled");
  const request = { params: { name: "slack_admin_delete_message", arguments: apply } };
  const notifier = { getCurrentNotice: () => null };
  expect(JSON.parse((await callTool(request, { notifier })).content[0].text).code).toBe("unknown_tool");
  process.env[envKey] = "true";
  const http = createHttpToolHandlers({ ...process.env, SLACK_MCP_ENABLE_UNSAFE_TOOLS: "true" });
  expect((await http.listTools()).tools.some((tool) => tool.name === request.params.name)).toBe(false);
  expect(JSON.parse((await http.callTool(request)).content[0].text).code).toBe("unknown_tool");
});

test("admin previews the fingerprint, then deletes and verifies exact absence", async () => {
  mock();
  const request = { params: { name: "slack_admin_delete_message", arguments: preview } };
  const notifier = { getCurrentNotice: () => null, takeNotice: () => null };
  const reply = await callTool(request, { notifier });
  expect(JSON.parse(reply.content[0].text)).toMatchObject({ status: "preview", content: { text }, sha256 });
  expect(deletes()).toHaveLength(0);
  expect((await payload({ ...preview, apply: true })).code).toBe("invalid_argument");
  expect(deletes()).toHaveLength(0);
  expect(await payload(apply)).toEqual({
    status: "deleted", channel: preview.channel_id, timestamp: preview.timestamp
  });
  expect(deletes().map((call) => call.params)).toEqual([{ channel: preview.channel_id, ts: preview.timestamp }]);
});

test.each([
  ["non-admin", { "users.info": { ok: true, user: { id: self, is_bot: false } } }, {}, "admin_required"],
  ["different workspace", { "auth.test": { ok: true, team_id: "T9999999999", user_id: self } }, {}, "workspace_mismatch"],
  ["different author", {}, { user: self }, "author_mismatch"],
  ["changed text", {}, { text: text + " updated" }, "content_mismatch"],
  ["parent with replies", {}, { reply_count: 1 }, "thread_has_replies"],
  ["reply", {}, { thread_ts: "1796146430.000001" }, "thread_has_replies"],
])("refuses %s before sending chat.delete", async (_scenario, overrides, message, code) => {
  mock(overrides, message);
  expect((await payload(apply)).code).toBe(code);
  expect(deletes()).toHaveLength(0);
});

test.each(["blocks", "attachments", "files"])("refuses changed %s after preview", async (field) => {
  const message = { [field]: [{ id: "before" }] };
  mock({}, message);
  const reviewed = await payload(preview);
  expect(reviewed.content[field]).toEqual([{ id: "before" }]);
  message[field] = [{ id: "after" }];
  expect((await payload({ ...apply, expected_sha256: reviewed.sha256 })).code).toBe("content_mismatch");
  expect(deletes()).toHaveLength(0);
});

test("a session swap after target read cannot reach chat.delete", async () => {
  mock({ "conversations.history": () => {
    process.env.SLACK_TOKEN = "xoxc-test-replacement";
    return { ok: true, messages: [{ ts: preview.timestamp, user: preview.expected_author, text }] };
  } });
  expect((await payload(apply)).code).toBe("session_changed");
  expect(deletes()).toHaveLength(0);
});

test("preserves Slack's permission refusal", async () => {
  mock({ "chat.delete": { ok: false, error: "cant_delete_message" } });
  expect((await payload(apply)).code).toBe("cant_delete_message");
  expect(deletes()).toHaveLength(1);
});

test.each([true, false])("timeout is reconciled without a retry (landed=%s)", async (landed) => {
  let attempted = false;
  mock({
    "chat.delete": () => {
      attempted = true;
      throw new Error("ETIMEDOUT");
    },
    "conversations.history": () => ({
      ok: true,
      messages: attempted && landed ? [] : [{ ts: preview.timestamp, user: preview.expected_author, text }]
    })
  });
  expect((await payload(apply)).status).toBe(landed ? "probably_deleted" : "outcome_unknown");
  expect(deletes()).toHaveLength(1);
});
