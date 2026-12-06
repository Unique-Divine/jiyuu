import { JiyuuMcpInfo } from "../lib/jiyuuMcpInfo.ts";
import { resultText } from "./tool-result-fixture.ts";
import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { handleAdminDeleteMessage } from "../lib/admin-delete.ts";
import { createHttpToolHandlers } from "../lib/http-tools.ts";
import { callTool } from "../src/server.ts";
import { stubSlackApi } from "./slack-api-stub-fixture.ts";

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
let stub: ReturnType<typeof stubSlackApi> | undefined;

afterEach(() => {
  stub?.restore();
  stub = undefined;
});

function mock(overrides = {}, message = {}) {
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
  return stub!.calls.filter((call) => call.method === "chat.delete");
}

async function payload(args: Record<string, unknown>) {
  return JSON.parse(resultText(await handleAdminDeleteMessage(args)));
}

test("HTTP does not expose admin deletion", async () => {
  const request = { params: { name: "slack_admin_delete_message", arguments: apply } };
  const http = createHttpToolHandlers({ ...process.env, SLACK_MCP_ENABLE_UNSAFE_TOOLS: "true" });
  expect((await http.listTools()).tools.some((tool) => tool.name === request.params.name)).toBe(false);
  expect(JSON.parse(resultText(await http.callTool(request))).code).toBe("unknown_tool");
});

const targetRead = {
  method: "conversations.history",
  params: {
    channel: preview.channel_id,
    oldest: preview.timestamp,
    latest: preview.timestamp,
    inclusive: true,
    limit: 1,
  },
};
const verifyTarget = [
  { method: "auth.test", params: {} },
  { method: "users.info", params: { user: self } },
  targetRead,
];
const offlineInfo = new JiyuuMcpInfo("slack", ".", [], { startup: async () => null, live: async () => null });

function callAdminDelete(args: Record<string, unknown>) {
  return callTool({ params: { name: "slack_admin_delete_message", arguments: args } }, offlineInfo);
}

test("replays admin preview, fingerprint validation, delete, and readback", async () => {
  mock();
  const reply = await callAdminDelete(preview);
  expect(reply.isError).toBeUndefined();
  expect(JSON.parse(resultText(reply))).toStrictEqual({
    status: "preview",
    channel: preview.channel_id,
    timestamp: preview.timestamp,
    author: preview.expected_author,
    content: { text, blocks: [], attachments: [], files: [] },
    sha256,
  });
  expect(stub!.calls).toStrictEqual(verifyTarget);

  const invalid = await callAdminDelete({ ...preview, apply: true });
  expect(invalid.isError).toBe(true);
  expect(JSON.parse(resultText(invalid))).toStrictEqual({
    status: "error", code: "invalid_argument", message: "invalid_argument",
  });
  expect(stub!.calls).toStrictEqual(verifyTarget);

  const removed = await callAdminDelete(apply);
  expect(removed.isError).toBeUndefined();
  expect(JSON.parse(resultText(removed))).toStrictEqual({
    status: "deleted", channel: preview.channel_id, timestamp: preview.timestamp,
  });
  expect(stub!.calls).toStrictEqual([
    ...verifyTarget,
    ...verifyTarget,
    { method: "chat.delete", params: { channel: preview.channel_id, ts: preview.timestamp } },
    targetRead,
  ]);
  expect(stub!.wireCalls.at(-2)?.contentType).toStartWith("application/json");
});

test("replays the admin refusal when the target changes after preview", async () => {
  const message = { text };
  mock({}, message);
  const reviewed = await callAdminDelete(preview);
  expect(JSON.parse(resultText(reviewed)).sha256).toBe(sha256);
  message.text = "Synthetic text changed after review";

  const refused = await callAdminDelete(apply);
  expect(refused.isError).toBe(true);
  expect(JSON.parse(resultText(refused))).toStrictEqual({
    status: "error",
    code: "content_mismatch",
    message: "content_mismatch",
    channel: preview.channel_id,
    timestamp: preview.timestamp,
  });
  expect(stub!.calls).toStrictEqual([...verifyTarget, ...verifyTarget]);
});

test.each([
  ["non-admin", { "users.info": { ok: true, user: { id: self, is_bot: false } } }, {}, "admin_required"],
  ["different workspace", { "auth.test": { ok: true, team_id: "T9999999999", user_id: self } }, {}, "workspace_mismatch"],
  ["different author", {}, { user: self }, "author_mismatch"],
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
    stub!.setToken("xoxc-test-replacement");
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
