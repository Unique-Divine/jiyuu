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

const parentTs = "1796146430.000001";
const replyPreview = { ...preview, thread_ts: parentTs };
const replyApply = { ...apply, thread_ts: parentTs };
const parent = { ts: parentTs, user: self, text: "Parent", reply_count: 2 };
const sibling = { ts: "1796146499.000001", thread_ts: parentTs, user: self, text: "Sibling" };
const targetReply = { ts: preview.timestamp, thread_ts: parentTs, user: preview.expected_author, text };

// Live exact-range conversations.replies responses with synthetic IDs and content.
// Slack keeps returning the parent even when the requested reply is absent.
const capturedParent = {
  ...parent, type: "message", thread_ts: parentTs, latest_reply: sibling.ts, blocks: [],
};
const capturedPage = { ok: true, has_more: false, response_metadata: { next_cursor: "" } };
const capturedExisting = {
  ...capturedPage, messages: [capturedParent, { ...targetReply, type: "message", blocks: [] }],
};
const capturedDeleted = { ...capturedPage, messages: [capturedParent] };

test("replays live-shaped exact reply preview and parent-only readback", async () => {
  let removed = false;
  mock({
    "conversations.replies": () => removed ? capturedDeleted : capturedExisting,
    "chat.delete": () => {
      removed = true;
      return { ok: true };
    },
  });
  const reviewed = await payload(replyPreview);
  expect(reviewed).toMatchObject({ status: "preview", timestamp: targetReply.ts, sha256 });
  expect(await payload({ ...replyApply, expected_sha256: reviewed.sha256 })).toMatchObject({ status: "deleted" });
  expect(stub!.wireCalls.filter((call) => call.method === "conversations.replies")).toHaveLength(3);
  expect(deletes()).toHaveLength(1);
});

test("previews and deletes another author's exact reply across pages", async () => {
  const messages = [parent, targetReply, sibling];
  mock({
    "conversations.replies": (params: Record<string, unknown>) => ({
      ok: true,
      messages: params.cursor ? messages.slice(1) : [messages[0]],
      response_metadata: { next_cursor: params.cursor ? "" : "next-page" },
    }),
    "chat.delete": (params: Record<string, unknown>) => {
      messages.splice(messages.findIndex((message) => message.ts === params.ts), 1);
      return { ok: true };
    },
  });
  expect(await payload(replyPreview)).toMatchObject({
    status: "preview", thread_ts: parentTs, author: preview.expected_author, sha256,
  });
  expect(deletes()).toHaveLength(0);
  expect(await payload(replyApply)).toMatchObject({ status: "deleted", thread_ts: parentTs });
  expect(deletes().map((call) => call.params)).toStrictEqual([{ channel: preview.channel_id, ts: preview.timestamp }]);
  expect(messages).toStrictEqual([parent, sibling]);
  const reads = stub!.calls.filter((call) => call.method === "conversations.replies");
  expect(reads).toHaveLength(6);
  expect(reads.every((call) => call.params.ts === parentTs)).toBe(true);
  expect(stub!.calls.some((call) => call.method === "conversations.history")).toBe(false);
});

test.each([
  ["wrong thread", { thread_ts: "1796146420.000001" }, "thread_mismatch"],
  ["wrong author", { user: self }, "author_mismatch"],
  ["changed text", { text: "Edited" }, "content_mismatch"],
])("refuses a reply with %s", async (_scenario, overrides, code) => {
  mock({ "conversations.replies": { ok: true, messages: [parent, { ...targetReply, ...overrides }] } });
  expect((await payload(replyApply)).code).toBe(code);
  expect(deletes()).toHaveLength(0);
});

test("rejects the parent timestamp as the delete target in reply mode", async () => {
  mock();
  expect((await payload({ ...replyApply, timestamp: parentTs })).code).toBe("invalid_argument");
  expect(stub!.calls).toHaveLength(0);
});

test("preserves a Slack refusal when deleting a reply", async () => {
  mock({
    "conversations.replies": { ok: true, messages: [parent, targetReply] },
    "chat.delete": { ok: false, error: "cant_delete_message" },
  });
  expect((await payload(replyApply)).code).toBe("cant_delete_message");
  expect(deletes()).toHaveLength(1);
});

test.each([
  ["more pages without a cursor", { has_more: true }],
  ["a malformed cursor", { response_metadata: { next_cursor: 7 } }],
  ["a malformed pagination flag", { has_more: "false" }],
])("reports uncertain deletion when reply readback has %s", async (_scenario, pagination) => {
  let attempted = false;
  mock({
    "conversations.replies": () => ({
      ...(attempted ? { ...capturedDeleted, ...pagination } : capturedExisting),
    }),
    "chat.delete": () => {
      attempted = true;
      return { ok: true };
    },
  });
  expect((await payload(replyApply)).code).toBe("outcome_unknown");
  expect(deletes()).toHaveLength(1);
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
