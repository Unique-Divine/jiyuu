/*
 * mcp.c — MCP server: JSON-RPC 2.0 over stdio with graph tools.
 *
 * Uses yyjson for fast JSON parsing/building.
 * Single-threaded event loop: read line → parse → dispatch → respond.
 */

// operations

#include "mcp/mcp_private.h"
#include "mcp/trace_abi.h"

/* ── Constants ────────────────────────────────────────────────── */

/* Idle store eviction: close cached project store after this many seconds
 * of inactivity to free SQLite memory during idle periods. */
#define STORE_IDLE_TIMEOUT_S 60

/* Directory permissions: rwxr-xr-x */
#define ADR_DIR_PERMS 0755

/* JSON-RPC 2.0 standard error codes */
#define JSONRPC_INVALID_PARAMS (-32602)
#define JSONRPC_INTERNAL_ERROR (-32603)

/* MCP stdio framing limits. The body limit is also the upper bound used by the
 * daemon IPC transport; headers stay deliberately small to prevent a peer from
 * growing getline buffers without bound through ignored extension headers. */
#define MCP_MAX_MESSAGE_SIZE ((size_t)10U * 1024U * 1024U)
#define MCP_MAX_HEADER_SIZE ((size_t)8U * 1024U)

/* ── Helpers ────────────────────────────────────────────────────── */

char *cbm_mcp_heap_strdup(const char *s) {
    if (!s) {
        return NULL;
    }
    size_t len = strlen(s);
    char *d = malloc(len + SKIP_ONE);
    if (d) {
        memcpy(d, s, len + SKIP_ONE);
    }
    return d;
}

/* Replace non-UTF-8 strings inside a mutable document before standard JSON
 * serialization. Payload documents also escape literal reserved prefixes;
 * final JSON-RPC envelopes preserve already-normalized payload strings so
 * structuredContent does not acquire a second @utf8: layer. */
bool cbm_mcp_yy_mut_normalize_output_text(yyjson_mut_doc *doc, yyjson_mut_val *value,
                                          bool escape_reserved) {
    if (yyjson_mut_is_str(value)) {
        char *encoded = NULL;
        size_t encoded_len = 0;
        if (!cbm_output_encode_text(yyjson_mut_get_str(value), yyjson_mut_get_len(value), &encoded,
                                    &encoded_len)) {
            return false;
        }
        if (!encoded) {
            return true;
        }
        if (!escape_reserved && strncmp(encoded, "@utf8:", 6) == 0) {
            free(encoded);
            return true;
        }
        yyjson_mut_val *owned = yyjson_mut_strncpy(doc, encoded, encoded_len);
        free(encoded);
        return owned && yyjson_mut_set_strn(value, yyjson_mut_get_str(owned), encoded_len);
    }
    if (yyjson_mut_is_arr(value)) {
        size_t index;
        size_t maximum;
        yyjson_mut_val *item;
        yyjson_mut_arr_foreach(value, index, maximum, item) {
            if (!cbm_mcp_yy_mut_normalize_output_text(doc, item, escape_reserved)) {
                return false;
            }
        }
    } else if (yyjson_mut_is_obj(value)) {
        size_t index;
        size_t maximum;
        yyjson_mut_val *key;
        yyjson_mut_val *item;
        yyjson_mut_obj_foreach(value, index, maximum, key, item) {
            if (!cbm_mcp_yy_mut_normalize_output_text(doc, key, escape_reserved) ||
                !cbm_mcp_yy_mut_normalize_output_text(doc, item, escape_reserved)) {
                return false;
            }
        }
    }
    return true;
}

static char *yy_doc_write_output(yyjson_mut_doc *doc, bool escape_reserved) {
    yyjson_mut_val *root = doc ? yyjson_mut_doc_get_root(doc) : NULL;
    if (!root || !cbm_mcp_yy_mut_normalize_output_text(doc, root, escape_reserved)) {
        return NULL;
    }
    return yyjson_mut_write(doc, 0, NULL);
}

/* Tool payloads are the first encoding boundary. */
char *cbm_mcp_yy_doc_to_str(yyjson_mut_doc *doc) {
    return yy_doc_write_output(doc, true);
}

/* Payloads embedded in a JSON-RPC envelope have already crossed that boundary. */
static char *yy_final_doc_to_str(yyjson_mut_doc *doc) {
    return yy_doc_write_output(doc, false);
}

/* ══════════════════════════════════════════════════════════════════
 *  JSON-RPC PARSING
 * ══════════════════════════════════════════════════════════════════ */

int cbm_jsonrpc_parse(const char *line, cbm_jsonrpc_request_t *out) {
    memset(out, 0, sizeof(*out));
    out->id = CBM_NOT_FOUND;

    yyjson_doc *doc = yyjson_read(line, strlen(line), 0);
    if (!doc) {
        return CBM_NOT_FOUND;
    }

    yyjson_val *root = yyjson_doc_get_root(doc);
    if (!yyjson_is_obj(root)) {
        yyjson_doc_free(doc);
        return CBM_NOT_FOUND;
    }

    yyjson_val *v_jsonrpc = yyjson_obj_get(root, "jsonrpc");
    yyjson_val *v_method = yyjson_obj_get(root, "method");
    yyjson_val *v_id = yyjson_obj_get(root, "id");
    yyjson_val *v_params = yyjson_obj_get(root, "params");

    if (!v_method || !yyjson_is_str(v_method)) {
        yyjson_doc_free(doc);
        return CBM_NOT_FOUND;
    }

    out->jsonrpc = cbm_mcp_heap_strdup(
        v_jsonrpc && yyjson_is_str(v_jsonrpc) ? yyjson_get_str(v_jsonrpc) : "2.0");
    out->method = cbm_mcp_heap_strdup(yyjson_get_str(v_method));

    if (v_id) {
        out->has_id = true;
        if (yyjson_is_int(v_id)) {
            out->id = yyjson_get_int(v_id);
        } else if (yyjson_is_str(v_id)) {
            /* JSON-RPC 2.0 §4 permits string ids (Claude Desktop uses them).
             * Preserve verbatim instead of coercing via strtol (issue #253). */
            out->id_str = cbm_mcp_heap_strdup(yyjson_get_str(v_id));
        }
    }

    if (v_params) {
        out->params_raw = yyjson_val_write(v_params, 0, NULL);
    }

    yyjson_doc_free(doc);
    return 0;
}

void cbm_jsonrpc_request_free(cbm_jsonrpc_request_t *r) {
    if (!r) {
        return;
    }
    safe_str_free(&r->jsonrpc);
    safe_str_free(&r->method);
    safe_str_free(&r->id_str);
    safe_str_free(&r->params_raw);
    memset(r, 0, sizeof(*r));
}

/* ══════════════════════════════════════════════════════════════════
 *  JSON-RPC FORMATTING
 * ══════════════════════════════════════════════════════════════════ */

char *cbm_jsonrpc_format_response(const cbm_jsonrpc_response_t *resp) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);

    yyjson_mut_obj_add_str(doc, root, "jsonrpc", "2.0");
    if (resp->id_str) {
        yyjson_mut_obj_add_str(doc, root, "id", resp->id_str);
    } else {
        yyjson_mut_obj_add_int(doc, root, "id", resp->id);
    }

    if (resp->error_json) {
        /* Parse the error JSON and embed */
        yyjson_doc *err_doc = yyjson_read(resp->error_json, strlen(resp->error_json), 0);
        if (err_doc) {
            yyjson_mut_val *err_val = yyjson_val_mut_copy(doc, yyjson_doc_get_root(err_doc));
            yyjson_mut_obj_add_val(doc, root, "error", err_val);
            yyjson_doc_free(err_doc);
        }
    } else if (resp->result_json) {
        /* Parse the result JSON and embed */
        yyjson_doc *res_doc = yyjson_read(resp->result_json, strlen(resp->result_json), 0);
        if (res_doc) {
            yyjson_mut_val *res_val = yyjson_val_mut_copy(doc, yyjson_doc_get_root(res_doc));
            yyjson_mut_obj_add_val(doc, root, "result", res_val);
            yyjson_doc_free(res_doc);
        }
    } else {
        /* JSON-RPC 2.0 spec: response MUST contain "result" or "error" */
        yyjson_mut_obj_add_null(doc, root, "result");
    }

    char *out = yy_final_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return out;
}

char *cbm_jsonrpc_format_error(int64_t id, int code, const char *message) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);

    yyjson_mut_obj_add_str(doc, root, "jsonrpc", "2.0");
    yyjson_mut_obj_add_int(doc, root, "id", id);

    char *encoded_message = NULL;
    size_t encoded_message_len = 0;
    const char *raw_message = message ? message : "";
    if (!cbm_output_encode_text(raw_message, strlen(raw_message), &encoded_message,
                                &encoded_message_len)) {
        yyjson_mut_doc_free(doc);
        return NULL;
    }

    yyjson_mut_val *err = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_int(doc, err, "code", code);
    yyjson_mut_obj_add_str(doc, err, "message", encoded_message ? encoded_message : raw_message);
    yyjson_mut_obj_add_val(doc, root, "error", err);

    char *out = yy_final_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    free(encoded_message);
    return out;
}

/* ══════════════════════════════════════════════════════════════════
 *  MCP PROTOCOL HELPERS
 * ══════════════════════════════════════════════════════════════════ */

char *cbm_mcp_text_result(const char *text, bool is_error) {
    yyjson_doc *structured_doc = text ? yyjson_read(text, strlen(text), 0) : NULL;
    yyjson_val *structured_root = structured_doc ? yyjson_doc_get_root(structured_doc) : NULL;
    bool structured_object = structured_root && yyjson_is_obj(structured_root);
    char *encoded_text = NULL;
    size_t encoded_text_len = 0;
    const char *raw_text = text ? text : "";
    if (!structured_object &&
        !cbm_output_encode_text(raw_text, strlen(raw_text), &encoded_text, &encoded_text_len)) {
        yyjson_doc_free(structured_doc);
        return NULL;
    }
    const char *wire_text = encoded_text ? encoded_text : raw_text;

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);

    yyjson_mut_val *content = yyjson_mut_arr(doc);
    yyjson_mut_val *item = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, item, "type", "text");
    yyjson_mut_obj_add_str(doc, item, "text", wire_text);
    yyjson_mut_arr_add_val(content, item);
    yyjson_mut_obj_add_val(doc, root, "content", content);

    bool has_structured_content = false;
    if (structured_object) {
        yyjson_mut_val *structured = yyjson_val_mut_copy(doc, structured_root);
        if (structured) {
            yyjson_mut_obj_add_val(doc, root, "structuredContent", structured);
            has_structured_content = true;
        }
    }
    if (!has_structured_content && is_error) {
        /* structuredContent has now been wrong in both directions, so the rule
         * is spelled out here in full:
         *
         *   - JSON-object payload  -> structuredContent = the PARSED object
         *     (the branch above; the spec's structured+serialized pattern).
         *   - error                -> structuredContent = {"error": <text>} —
         *     bounded, small, and the only machine-readable failure form.
         *   - anything else       -> NO structuredContent key at all.
         *
         * Pre-#1488 the "anything else" case duplicated the payload verbatim
         * ({"text": <payload>} beside an identical content[0].text — 2.05x the
         * bytes on a 20k-node query_graph, #1375). #1488 replaced that with an
         * EMPTY object on the theory that it "still satisfies outputSchema" —
         * but clients that honor a declared outputSchema treat structuredContent
         * as THE authoritative result, so every tree-format reply rendered as
         * literally "{}" in Claude Code and friends (#1522). An empty object
         * beside a non-empty payload is not conservative; it is a wrong answer.
         *
         * The key is therefore OMITTED for text-shaped payloads, and no tool
         * declares an outputSchema anymore (see mcp_add_tool_def): output is
         * format-parameter-polymorphic, so a static schema was never truthful.
         * tests/test_mcp.c binds all three branches; scripts/smoke-test.sh
         * asserts the same contract on the shipped binary. */
        yyjson_mut_val *structured = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_str(doc, structured, "error", wire_text);
        yyjson_mut_obj_add_val(doc, root, "structuredContent", structured);
    }
    yyjson_mut_obj_add_bool(doc, root, "isError", is_error);

    char *out = yy_final_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    yyjson_doc_free(structured_doc);
    free(encoded_text);
    return out;
}

/* Rebuild the payload text with the notice attached; NULL when the payload
 * cannot be rewritten. The result is a memory-core block (class other) on
 * both branches, so the caller has one release path. */
static char *tool_result_payload_with_notice(const char *payload, const char *notice) {
    yyjson_doc *payload_doc = yyjson_read(payload, strlen(payload), 0);
    yyjson_val *payload_root = payload_doc ? yyjson_doc_get_root(payload_doc) : NULL;
    char *rewritten = NULL;
    if (payload_root && yyjson_is_obj(payload_root)) {
        yyjson_mut_doc *copy = yyjson_doc_mut_copy(payload_doc, NULL);
        yyjson_mut_val *copy_root = copy ? yyjson_mut_doc_get_root(copy) : NULL;
        char *written = copy_root && yyjson_mut_obj_add_strcpy(copy, copy_root, "notice", notice)
                            ? cbm_mcp_yy_doc_to_str(copy)
                            : NULL;
        rewritten = written ? cbm_mem_strdup(CBM_MEM_CLASS_OTHER, written) : NULL;
        safe_free(written); /* yyjson's writer block, not a core block */
        yyjson_mut_doc_free(copy);
    } else {
        size_t payload_len = strlen(payload);
        size_t notice_len = strlen(notice);
        rewritten = cbm_alloc(CBM_MEM_CLASS_OTHER, payload_len + notice_len + 3U);
        if (rewritten) {
            memcpy(rewritten, payload, payload_len);
            memcpy(rewritten + payload_len, "\n\n", 2U);
            memcpy(rewritten + payload_len + 2U, notice, notice_len + 1U);
        }
    }
    yyjson_doc_free(payload_doc);
    return rewritten;
}

char *cbm_mcp_tool_result_add_notice(char *result, const char *notice) {
    if (!result || !notice || !notice[0]) {
        return result;
    }
    yyjson_doc *doc = yyjson_read(result, strlen(result), 0);
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *content = root && yyjson_is_obj(root) ? yyjson_obj_get(root, "content") : NULL;
    yyjson_val *first = content && yyjson_is_arr(content) ? yyjson_arr_get_first(content) : NULL;
    yyjson_val *text = first && yyjson_is_obj(first) ? yyjson_obj_get(first, "text") : NULL;
    yyjson_val *is_error = root && yyjson_is_obj(root) ? yyjson_obj_get(root, "isError") : NULL;
    char *payload = text && yyjson_is_str(text)
                        ? tool_result_payload_with_notice(yyjson_get_str(text), notice)
                        : NULL;
    char *rebuilt =
        payload ? cbm_mcp_text_result(payload, is_error && yyjson_get_bool(is_error)) : NULL;
    cbm_free(CBM_MEM_CLASS_OTHER, payload);
    yyjson_doc_free(doc);
    if (!rebuilt) {
        return result;
    }
    safe_free(result); /* the caller's tool result, not a core block */
    return rebuilt;
}

bool cbm_mcp_cancel_request_matches(const char *params_json, int64_t active_id,
                                    const char *active_id_str) {
    if (!params_json) {
        return false;
    }

    yyjson_doc *doc = yyjson_read(params_json, strlen(params_json), 0);
    if (!doc) {
        return false;
    }

    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *request_id = yyjson_obj_get(root, "requestId");
    bool matches = false;
    if (request_id) {
        if (active_id_str) {
            matches =
                yyjson_is_str(request_id) && strcmp(yyjson_get_str(request_id), active_id_str) == 0;
        } else {
            matches = yyjson_is_int(request_id) && yyjson_get_int(request_id) == active_id;
        }
    }

    yyjson_doc_free(doc);
    return matches;
}

/* ── Tool definitions ─────────────────────────────────────────── */

typedef struct {
    const char *name;
    const char *description;
    const char *input_schema; /* JSON string */
} tool_def_t;

static const tool_def_t TOOLS[] = {
    {"index_repository",
     "Index a repository. full/moderate add semantics; fast omits them; cross-repo-intelligence "
     "links services. Reports coverage gaps. Waits for the whole index by default; a large repo "
     "can exceed a client's per-call deadline. async:true starts (or joins) the index in the "
     "daemon and returns at once; poll with status:true (same repo_path) until state is "
     "succeeded, failed or cancelled. async needs a daemon that outlives the call: an MCP session "
     "or `daemon start`.",
     "{\"type\":\"object\",\"properties\":{\"repo_path\":{\"type\":\"string\",\"description\":"
     "\"Repository path\"},"
     "\"mode\":{\"type\":\"string\","
     "\"enum\":[\"full\",\"moderate\",\"fast\",\"cross-repo-intelligence\"],"
     "\"default\":\"full\",\"description\":\"full: all+semantic; moderate: "
     "filtered+semantic; fast: filtered only; cross-repo-intelligence: link services.\"},"
     "\"target_projects\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},"
     "\"description\":\"Cross-repo targets; [\\\"*\\\"] means all.\"},"
     "\"name\":{\"type\":\"string\",\"description\":"
     "\"Name override; Non-ASCII bytes are encoded; unsafe characters normalized.\"},"
     "\"persistence\":{\"type\":\"boolean\",\"default\":false,\"description\":"
     "\"Write .codebase-memory/graph.db.zst.\"},"
     "\"index_worktree\":{\"type\":\"boolean\",\"default\":false,\"description\":"
     "\"Index repo_path even when it is a linked git worktree and the "
     "ignore_worktrees config key is enabled. No effect otherwise.\"},"
     "\"doc_candidates\":{\"type\":\"boolean\",\"description\":"
     "\"Doc-code candidates; default: the doc_candidates setting, else on for full, off for "
     "moderate/fast.\"},"
     "\"async\":{\"type\":\"boolean\",\"default\":false,\"description\":"
     "\"Start the index in the background and return immediately; it keeps running if this "
     "call is cancelled or times out. Not with status or cross-repo-intelligence. Refused for a "
     "one-shot cli call that is the only client of a temporary daemon (run daemon start).\"},"
     "\"status\":{\"type\":\"boolean\",\"default\":false,\"description\":"
     "\"Report the running or last index job (queued/running/succeeded/failed/cancelled) "
     "instead of indexing. Pass the same repo_path (and name, if any) as the index call.\"}"
     "},\"required\":[\"repo_path\"]}"},

    {"search_graph",
     "Find symbols via BM25 query, regex name/qn filters, or semantic_query. Rows keep "
     "qn/file/lines and in/out over CALLS/USAGE/CALL_REFERENCE/INHERITS/IMPLEMENTS.",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},"
     "\"query\":{\"type\":\"string\"},"
     "\"label\":{\"type\":\"string\"},\"name_pattern\":{\"type\":\"string\"},\"qn_pattern\":{"
     "\"type\":\"string\"},\"file_pattern\":{\"type\":\"string\"},"
     "\"kind\":{\"type\":\"string\",\"description\":\"Resource kind, e.g. Deployment.\"},"
     "\"namespace\":{\"type\":\"string\",\"description\":\"Resource namespace.\"},"
     "\"relationship\":{\"type\":\"string\"},\"min_degree\":{\"type\":\"integer\"},"
     "\"max_degree\":{\"type\":\"integer\"},\"exclude_entry_points\":{\"type\":\"boolean\"},"
     "\"include_connected\":{\"type\":\"boolean\"},\"semantic_query\":{"
     "\"type\":\"array\",\"items\":{\"type\":\"string\"},\"description\":\"Not with query.\"},"
     "\"semantic_limit\":{\"type\":\"integer\",\"default\":50,\"minimum\":0,"
     "\"maximum\":500},"
     "\"semantic_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0,"
     "\"maximum\":99998},"
     "\"limit\":{\"type\":"
     "\"integer\",\"default\":50,\"minimum\":1,\"maximum\":500},"
     "\"offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"max_output_tokens\":{\"type\":\"integer\",\"default\":3200,\"minimum\":128,"
     "\"maximum\":1000000},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"},"
     "\"fields\":{\"type\":\"array\",\"items\":{\"type\":\"string\"}},"
     "\"detail\":{\"type\":\"string\",\"enum\":[\"ids\",\"default\"],\"default\":\"default\"}},"
     "\"required\":[\"project\"]}"},

    {"query_graph",
     "Read-only Cypher for multi-hop, aggregation, complexity, or cross-service analysis. "
     "Default: 200 visible rows with "
     "exact/lower-bound totals and truncation; continue safely with next_cursor. "
     "graph=missed is a file tree of flagged coverage gaps; absence is not proof of completeness. "
     "Use get_graph_schema(diagnostics=full) for properties.",
     "{\"type\":\"object\",\"properties\":{\"query\":{\"type\":\"string\",\"description\":\"Cypher "
     "query\"},\"project\":{\"type\":\"string\"},"
     "\"graph\":{\"type\":\"string\",\"enum\":[\"code\",\"missed\"],\"default\":\"code\","
     "\"description\":\"code graph (default) or missed coverage-gap file tree.\"},"
     "\"max_rows\":{\"type\":\"integer\","
     "\"description\":"
     "\"Visible rows (default 200; max 99998); 0 uses the legacy maximum. Evaluation is "
     "unchanged.\",\"minimum\":0,\"default\":200},"
     "\"offset\":{\"type\":\"integer\",\"minimum\":0,\"default\":0,"
     "\"description\":\"Live compatibility paging; cannot be combined with cursor.\"},"
     "\"cursor\":{\"type\":\"string\",\"description\":\"Snapshot continuation; keep "
     "query/project/graph. Format, budget, and max_rows may change.\"},"
     "\"max_output_tokens\":{\"type\":\"integer\",\"minimum\":128,\"maximum\":1000000,"
     "\"description\":\"Sizing hint; hard ceiling is 4 UTF-8 bytes/token. Rows stay whole.\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\","
     "\"description\":\"tree may use local @N+suffix prefix refs; json uses direct strings.\"}},"
     "\"required\":[\"query\",\"project\"]}"},

    {"trace_path",
     "Trace callers/callees, data flow, or cross-service paths. Defaults exclude tests and "
     "resolver evidence. Rows keep qn/hop with explicit totals, relations, and continuations.",
     "{\"type\":\"object\",\"properties\":{\"function_name\":{\"type\":\"string\"},\"project\":{"
     "\"type\":\"string\"},\"direction\":{\"type\":\"string\",\"enum\":[\"inbound\",\"outbound\","
     "\"both\"],\"default\":\"both\"},\"depth\":{\"type\":\"integer\",\"default\":3,"
     "\"minimum\":1,\"maximum\":15},"
     "\"limit\":{\"type\":\"integer\",\"default\":100,\"minimum\":1,\"maximum\":5000,"
     "\"description\":\"Rows/page; gte flags the 5000-node engine ceiling.\"},"
     "\"max_output_tokens\":{\"type\":\"integer\",\"default\":3200,\"minimum\":128,"
     "\"maximum\":1000000,\"description\":\"Sizing hint; hard ceiling is 4 UTF-8 bytes/token. "
     "Evidence/args yield before nearest graph rows.\"},"
     "\"cursor\":{\"type\":\"string\",\"description\":\"Pass next/next_cursor with traversal "
     "args unchanged; budget may increase.\"},"
     "\"mode\":{"
     "\"type\":\"string\",\"enum\":[\"calls\",\"data_flow\",\"cross_service\",\"topology\","
     "\"deploy\",\"run\"],"
     "\"default\":\"calls\",\"description\":\"calls; argument-aware data_flow; service edges; "
     "topology: infra objects, routes, controllers (from a Resource/Route); deploy: what CI "
     "jobs and scripts run and deploy; run: what a Service runs (image, Dockerfile, program, "
     "env).\"},"
     "\"include_overrides\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"For outbound calls, list OVERRIDE implementations separately as possible "
     "callees. Declared CALLS edges remain unchanged.\"},"
     "\"parameter_name\":{\"type\":\"string\",\"description\":\"data_flow parameter filter.\"},"
     "\"edge_types\":{\"type\":\"array\",\"items\":{"
     "\"type\":\"string\"}},\"risk_labels\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"Add hop-risk labels.\"},\"include_tests\":{\"type\":\"boolean\","
     "\"default\":false},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\","
     "\"description\":\"tree chooses smaller complete direct/grouped output; json uses stable "
     "grouped tables.\"},"
     "\"include_evidence\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"Add resolver class and confidence.\"}},"
     "\"required\":[\"function_name\",\"project\"]}"},

    {"get_code_snippet",
     "Read a search_graph symbol. auto bounds source and outlines large containers; full "
     "restores up to 500 lines. Source/outline pages continue; coverage_note marks gaps.",
     "{\"type\":\"object\",\"properties\":{\"qualified_name\":{\"type\":\"string\",\"description\":"
     "\"search_graph qn, or short name.\"},\"project\":{"
     "\"type\":\"string\"},\"include_neighbors\":{"
     "\"type\":\"boolean\",\"default\":false},"
     "\"source_mode\":{\"type\":\"string\",\"enum\":[\"auto\",\"full\",\"outline\"],"
     "\"default\":\"auto\",\"description\":\"auto outlines 200+ line containers; full returns "
     "source; "
     "outline lists members.\"},"
     "\"member_limit\":{\"type\":\"integer\",\"default\":50,\"minimum\":1,\"maximum\":500},"
     "\"member_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"start_line\":{\"type\":\"integer\",\"minimum\":1},"
     "\"max_lines\":{\"type\":\"integer\",\"minimum\":1,\"maximum\":500},"
     "\"max_output_tokens\":{\"type\":\"integer\",\"minimum\":128,"
     "\"maximum\":1000000,\"description\":\"auto/outline sizing hint (default 2500), hard "
     "ceiling 4 UTF-8 bytes/token. Lines stay whole; explicit full is uncapped unless set.\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"required\":[\"qualified_name\",\"project\"]}"},

    {"get_file_outline",
     "Declaration outline of one exact repository-relative file: optional exact label filter, "
     "source order, exact total/offset/limit paging; file/folder/container nodes excluded.",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},"
     "\"file_path\":{\"type\":\"string\",\"description\":\"Exact repository-relative "
     "file path\"},\"labels\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},"
     "\"maxItems\":16,\"description\":\"Optional exact node-label filter\"},"
     "\"limit\":{\"type\":\"integer\",\"minimum\":1,\"maximum\":200,\"default\":100},"
     "\"offset\":{\"type\":\"integer\",\"minimum\":0,\"default\":0},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],"
     "\"default\":\"tree\"}},\"additionalProperties\":false,"
     "\"required\":[\"project\",\"file_path\"]}"},

    {"get_graph_schema",
     "Get node-label and edge-type counts. diagnostics=full also lists queryable properties.",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"},"
     "\"diagnostics\":{\"type\":\"string\",\"enum\":[\"none\",\"full\"],\"default\":\"none\"},"
     "\"limit\":{\"type\":\"integer\",\"default\":50,\"minimum\":1,\"maximum\":500},"
     "\"offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0}},\"required\":["
     "\"project\"]}"},

    {"compare_graphs",
     "Compare two indexed snapshots: deterministic target-only additions and base-only "
     "removals of stable node/edge identities; each set capped by limit and a 512 KiB budget "
     "with exact totals and truncation reasons.",
     "{\"type\":\"object\",\"properties\":{"
     "\"base_project\":{\"type\":\"string\",\"minLength\":1},"
     "\"target_project\":{\"type\":\"string\",\"minLength\":1},"
     "\"limit\":{\"type\":\"integer\",\"minimum\":1,\"maximum\":1000,\"default\":200},"
     "\"scan_limit\":{\"type\":\"integer\",\"minimum\":1,\"maximum\":10000000,"
     "\"default\":2000000}},\"required\":[\"base_project\",\"target_project\"],"
     "\"additionalProperties\":false}"},

    {"get_architecture",
     "Bounded static architecture; poll pending jobs. include_behavior_evidence=true adds "
     "indexed call arguments, parameter declarations and return types; not full dataflow or "
     "runtime traces.",
     /* The aspects enum mirrors VALID_ASPECTS in architecture/mod.rs — update both together. */
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},\"path\":{\"type\":"
     "\"string\",\"description\":\"Directory prefix.\"},"
     "\"aspects\":{\"type\":\"array\",\"items\":{\"type\":\"string\",\"enum\":[\"all\","
     "\"overview\",\"structure\",\"dependencies\",\"routes\",\"languages\",\"packages\","
     "\"entry_points\",\"hotspots\",\"boundaries\",\"layers\",\"file_tree\",\"clusters\","
     "\"cycles\",\"system_structure\"]},"
     "\"description\":\"Default: languages/packages/entry_points. overview omits file_tree. "
     "cycles/system_structure opt-in; system_structure alone, no path.\"},"
     "\"entry_node_id\":{\"type\":\"integer\",\"minimum\":1,"
     "\"description\":\"Start symbol.\"},"
     "\"target_node_id\":{\"type\":\"integer\",\"minimum\":1,"
     "\"description\":\"Requires entry_node_id.\"},"
     "\"expected_generation\":{\"type\":\"string\",\"minLength\":1,"
     "\"description\":\"Required generation.\"},"
     "\"include_behavior_evidence\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"system_structure only.\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"required\":[\"project\"]}"},

    {"search_code",
     "Graph-ranked text search: compact symbols, full bounded source, or file paths.",
     "{\"type\":\"object\",\"properties\":{\"pattern\":{\"type\":\"string\"},\"project\":{\"type\":"
     "\"string\"},\"file_pattern\":{\"type\":\"string\",\"description\":\"Glob on file name; "
     "with '/', on repo-relative path (** = any dirs).\"},"
     "\"path_filter\":{\"type\":\"string\",\"description\":\"Regex on repo-relative path.\"},"
     "\"mode\":{\"type\":\"string\","
     "\"enum\":[\"compact\",\"full\",\"files\"],\"default\":\"compact\"},"
     "\"context\":{\"type\":\"integer\",\"default\":0,\"minimum\":0,\"maximum\":200},"
     "\"regex\":{\"type\":\"boolean\",\"default\":false},"
     "\"debug\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"Add scope_ms/scan_ms/enrich_ms phase timings.\"},"
     "\"limit\":{\"type\":\"integer\","
     "\"default\":10,\"minimum\":1,\"maximum\":500},"
     "\"result_limit\":{\"type\":\"integer\",\"default\":10,\"minimum\":1,\"maximum\":500},"
     "\"result_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"raw_limit\":{\"type\":\"integer\",\"default\":5,\"minimum\":0,\"maximum\":100},"
     "\"raw_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"raw_content_offset\":{\"type\":\"integer\",\"minimum\":0,"
     "\"description\":\"Raw-line byte offset; omit for match-centered preview.\"},"
     "\"directory_limit\":{\"type\":\"integer\",\"default\":20,\"minimum\":0,"
     "\"maximum\":64},"
     "\"directory_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"match_limit\":{\"type\":\"integer\",\"default\":8,\"minimum\":1,"
     "\"maximum\":500},"
     "\"source_max_lines\":{\"type\":\"integer\",\"default\":20,\"minimum\":1,"
     "\"maximum\":200},"
     "\"max_output_tokens\":{\"type\":\"integer\",\"minimum\":128,\"maximum\":1000000},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"required\":[\"pattern\",\"project\"]}"},

    {"list_projects", "List projects with stable paging. Identity is lean; stats adds graph sizes.",
     "{\"type\":\"object\",\"properties\":{"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"},"
     "\"detail\":{\"type\":\"string\",\"enum\":[\"identity\",\"stats\"],"
     "\"default\":\"identity\",\"description\":\"stats adds node/edge/database-size counts.\"},"
     "\"include_details\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"Alias for detail=stats: include branch, node/edge counts and database "
     "size. Slower.\"},"
     "\"limit\":{\"type\":\"integer\",\"default\":50,\"minimum\":1,\"maximum\":500},"
     "\"offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"metadata_only\":{\"type\":\"boolean\",\"default\":false,"
     "\"description\":\"Compatibility: omit counts, size, and branch.\"}}}"},
    {"delete_project", "Delete a project from the index, including its ADR store",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"}},\"required\":["
     "\"project\"]}"},

    {"index_status",
     "Project readiness, counts, root, watch state, coverage gaps, and doc_links (doc-comment "
     "references: MENTIONS edges, unresolved by reason). diagnostics adds coverage rows; verbose "
     "adds Git paths. Best-effort only; verify cited paths with check_index_coverage.",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},"
     "\"verbose\":{\"type\":\"boolean\",\"default\":false,\"description\":\"Add worktree/"
     "shadow Git paths for index-location debugging.\"},"
     "\"diagnostics\":{\"type\":\"string\",\"enum\":[\"none\",\"summary\",\"full\"],"
     "\"default\":\"none\",\"description\":\"Coverage rows: counts, five samples, or up to "
     "500.\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"required\":["
     "\"project\"]}"},

    {"check_index_coverage",
     "Best-effort exact-path/scope coverage and freshness, paged separately. full diagnostics "
     "adds raw detail. Clean is not proof of completeness.",
     "{\"type\":\"object\",\"properties\":{"
     "\"project\":{\"type\":\"string\"},"
     "\"paths\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},\"maxItems\":128},"
     "\"path_limit\":{\"type\":\"integer\",\"default\":20,\"minimum\":1,\"maximum\":128},"
     "\"path_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"scopes\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},\"maxItems\":32},"
     "\"scope_limit\":{\"type\":\"integer\",\"default\":20,\"minimum\":1,\"maximum\":1000},"
     "\"scope_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"diagnostics\":{\"type\":\"string\",\"enum\":[\"none\",\"full\"],\"default\":\"none\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"required\":[\"project\"]"
     "}"},

    {"detect_changes", "Map a Git diff to files and impact. Page with snapshot cursors.",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},\"scope\":{\"type\":"
     "\"string\",\"enum\":[\"files\",\"symbols\",\"impact\",\"tests\"],\"default\":\"impact\"},"
     "\"direction\":{\"type\":\"string\",\"enum\":[\"inbound\",\"outbound\",\"both\"],\"default\":"
     "\"inbound\",\"description\":\"inbound=callers; outbound=dependencies; both=union.\"},"
     "\"depth\":{\"type\":\"integer\",\"default\":2},"
     "\"edge_types\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},"
     "\"description\":\"Inbound walk; default CALLS.\"},"
     "\"fixpoint\":{\"type\":\"boolean\",\"description\":\"Walk to closure; no depth.\"},"
     "\"via\":{\"type\":\"boolean\",\"description\":\"Add via_qn, via_edge.\"},"
     "\"seeds\":{\"type\":\"string\",\"enum\":[\"none\",\"list\"],\"default\":\"none\","
     "\"description\":\"List changed-symbol seeds with independent pagination.\"},"
     "\"seed_filter\":{\"type\":\"string\",\"enum\":[\"all\",\"product\"],\"default\":\"all\","
     "\"description\":\"Product excludes indexed test metadata and configured test globs.\"},"
     "\"config_path\":{\"type\":\"string\",\"description\":\"Project config override; absolute or "
     "project-relative.\"},"
     "\"seed_limit\":{\"type\":\"integer\",\"default\":50,\"minimum\":0,\"maximum\":1000},"
     "\"seed_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"seed_cursor\":{\"type\":\"string\",\"description\":\"Continue seeds:list; excludes nonzero "
     "seed_offset.\"},"
     "\"limit\":{\"type\":\"integer\",\"default\":200,\"maximum\":5000},"
     "\"impact_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"impact_cursor\":{\"type\":\"string\"},"
     "\"changed_limit\":{\"type\":\"integer\",\"default\":20,\"minimum\":0,\"maximum\":5000},"
     "\"changed_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"changed_cursor\":{\"type\":\"string\"},"
     "\"module_limit\":{\"type\":\"integer\",\"default\":20,\"minimum\":0,\"maximum\":256},"
     "\"module_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"module_cursor\":{\"type\":\"string\"},"
     "\"max_output_tokens\":{\"type\":\"integer\",\"default\":3200,\"minimum\":128,"
     "\"maximum\":1000000,\"description\":\"Sizing hint; hard ceiling is 4 UTF-8 bytes/token.\"},"
     "\"base_branch\":{\"type\":\"string\",\"description\":\"Default: origin/HEAD, else "
     "main, else master, else the upstream.\"},\"since\":{\"type\":\"string\"},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"required\":"
     "[\"project\"]}"},

    {"manage_adr", "Outline an ADR by default; get reads it; update replaces it",
     "{\"type\":\"object\",\"properties\":{\"project\":{\"type\":\"string\"},\"mode\":{\"type\":"
     "\"string\",\"enum\":[\"outline\",\"get\",\"update\",\"store\",\"set_sections\",\"sections\"],"
     "\"default\":\"outline\",\"description\":\"outline pages headings; get reads; update replaces "
     "the whole document; set_sections rewrites only the named sections and leaves every other "
     "byte untouched (an identical repeated write is byte-identical, so retrying is safe); "
     "sections is legacy.\"},"
     "\"content\":{\"type\":\"string\",\"description\":\"Whole document for update\"},"
     "\"section_updates\":{\"type\":\"object\",\"description\":\"set_sections: section name -> "
     "new body. Any heading name works; names match exactly, including case.\","
     "\"additionalProperties\":{\"type\":\"string\"}},"
     "\"section_limit\":{\"type\":\"integer\",\"default\":50,\"minimum\":1,\"maximum\":500},"
     "\"section_offset\":{\"type\":\"integer\",\"default\":0,\"minimum\":0},"
     "\"format\":{\"type\":\"string\",\"enum\":[\"tree\",\"json\"],\"default\":\"tree\"}},"
     "\"additionalProperties\":false,"
     "\"required\":[\"project\"]}"},

    {"ingest_traces",
     "Record observed runtime calls so the graph can distinguish observed from merely possible "
     "paths. Each trace is a call path (qualified names, adjacent = caller\xe2\x86\x92"
     "callee) or a bare caller/callee pair. Stored per run label, keyed by qualified name "
     "(reindex-proof). Only pairs whose both endpoints are indexed symbols are stored; the "
     "response reports unresolved names (up to 10) so the producer can fix its naming.",
     "{\"type\":\"object\",\"properties\":{\"traces\":{\"type\":\"array\",\"items\":{\"type\":"
     "\"object\",\"properties\":{\"path\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},"
     "\"description\":\"Call path of qualified names, caller before callee; 2..256 entries\"},"
     "\"caller\":{\"type\":\"string\"},\"callee\":{\"type\":\"string\"},"
     "\"count\":{\"type\":\"integer\",\"description\":\"How often this trace was observed "
     "(default 1)\"}},\"additionalProperties\":false}},\"label\":{\"type\":\"string\","
     "\"description\":\"Run identity, e.g. 'pytest 2026-08-27' (default 'unlabeled'); counts "
     "accumulate per label and whole runs age out together\"},\"project\":{\"type\":"
     "\"string\"}},\"required\":[\"traces\",\"project\"]}"},
};

static const int TOOL_COUNT = sizeof(TOOLS) / sizeof(TOOLS[0]);

typedef struct {
    const char *name;
    bool read_only;
    bool destructive;
    bool idempotent;
    bool open_world;
    bool load_upfront;
} tool_annotation_def_t;

/* Tool annotations are deliberately explicit. All tools operate on the local
 * repository/index domain, so none cross an open-world trust boundary.
 *
 * The ten pure query tools resolve their store through cbm_mcp_resolve_store(), whose
 * query-only path is strictly non-mutating: a corrupt database is reported and
 * left in place, never quarantined or rebuilt — quarantine/rebuild is reserved
 * for write-side opens (index_repository, manage_adr writes). That is what
 * makes readOnlyHint=true honest for them and lets plan-mode clients expose
 * them (the "read-only analysis tools" surface described in #1100).
 * get_file_outline reads through the same cbm_mcp_resolve_store() path (#2118).
 * Only handlers that write user-visible state -- index_repository, manage_adr,
 * delete_project, ingest_traces -- may clear readOnlyHint. Trace ingestion
 * accumulates observation counts on retries and can evict old runs, so it is
 * neither read-only nor idempotent and must advertise destructive effects.
 *
 * load_upfront marks the structural discovery path (search_graph ->
 * trace_path -> get_code_snippet). Claude Code defers every MCP tool behind
 * ToolSearch by default, so an agent deciding how to answer sees Grep and Read
 * but not the graph; `_meta["anthropic/alwaysLoad"]` asks it to load these
 * three schemas upfront (about 4.6K characters) while the rest stay deferred.
 * Clients that do not know the key ignore it, as MCP reserves `_meta`. */
static const tool_annotation_def_t TOOL_ANNOTATIONS[] = {
    {"index_repository", false, false, true, false, false},
    {"search_graph", true, false, true, false, true},
    {"query_graph", true, false, true, false, false},
    {"trace_path", true, false, true, false, true},
    {"get_code_snippet", true, false, true, false, true},
    {"get_file_outline", true, false, true, false, false},
    {"get_graph_schema", true, false, true, false, false},
    {"compare_graphs", true, false, true, false, false},
    {"get_architecture", true, false, true, false, false},
    {"search_code", true, false, true, false, false},
    {"list_projects", true, false, true, false, false},
    {"delete_project", false, true, true, false, false},
    {"index_status", true, false, true, false, false},
    {"check_index_coverage", true, false, true, false, false},
    {"detect_changes", true, false, true, false, false},
    {"manage_adr", false, true, false, false, false},
    {"ingest_traces", false, true, false, false, false},
};

static const tool_annotation_def_t *mcp_tool_annotations(const char *name) {
    size_t count = sizeof(TOOL_ANNOTATIONS) / sizeof(TOOL_ANNOTATIONS[0]);
    for (size_t i = 0; i < count; i++) {
        if (strcmp(TOOL_ANNOTATIONS[i].name, name) == 0) {
            return &TOOL_ANNOTATIONS[i];
        }
    }
    return NULL;
}

static void mcp_add_json_schema(yyjson_mut_doc *doc, yyjson_mut_val *obj, const char *key,
                                const char *schema_json) {
    yyjson_doc *schema_doc = yyjson_read(schema_json, strlen(schema_json), 0);
    if (schema_doc) {
        yyjson_mut_val *schema = yyjson_val_mut_copy(doc, yyjson_doc_get_root(schema_doc));
        if (schema) {
            yyjson_mut_obj_add_val(doc, obj, key, schema);
        }
        yyjson_doc_free(schema_doc);
    }
}

typedef struct {
    const char *name;
    const char *description;
    const char *input_schema;
    bool read_only;
    bool destructive;
    bool idempotent;
    bool open_world;
    bool load_upfront;
} mcp_tool_page_entry_t;

static mcp_tool_page_entry_t mcp_tool_page_entry(int i) {
    const tool_annotation_def_t *def = mcp_tool_annotations(TOOLS[i].name);
    return (mcp_tool_page_entry_t){
        .name = TOOLS[i].name,
        .description = TOOLS[i].description,
        .input_schema = TOOLS[i].input_schema,
        .read_only = def ? def->read_only : false,
        .destructive = def ? def->destructive : true,
        .idempotent = def ? def->idempotent : false,
        .open_world = def ? def->open_world : true,
        .load_upfront = def ? def->load_upfront : false,
    };
}

static void mcp_add_tool_def(yyjson_mut_doc *doc, yyjson_mut_val *tools,
                             const mcp_tool_page_entry_t *entry) {
    yyjson_mut_val *tool = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, tool, "name", entry->name);
    /* MCP title is optional and clients fall back to name. These titles only
     * repeated the snake_case name with spaces, so omit their recurring
     * discovery cost and retain the behavioral description instead. */
    yyjson_mut_obj_add_str(doc, tool, "description", entry->description);

    mcp_add_json_schema(doc, tool, "inputSchema", entry->input_schema);
    /* Deliberately NO outputSchema. Tool output is format-parameter-polymorphic
     * (tree text by default, a JSON object under format:"json"), so no static
     * schema is truthful — and a declared schema makes spec-honoring clients
     * read structuredContent as the authoritative result, which is exactly how
     * the empty-object regression rendered every tree reply as "{}" (#1522).
     * The blanket {"type":"object","additionalProperties":true} it replaced
     * validated anything and informed nobody. */

    yyjson_mut_val *annotations = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_bool(doc, annotations, "readOnlyHint", entry->read_only);
    yyjson_mut_obj_add_bool(doc, annotations, "destructiveHint", entry->destructive);
    yyjson_mut_obj_add_bool(doc, annotations, "idempotentHint", entry->idempotent);
    yyjson_mut_obj_add_bool(doc, annotations, "openWorldHint", entry->open_world);
    yyjson_mut_obj_add_val(doc, tool, "annotations", annotations);

    if (entry->load_upfront) {
        yyjson_mut_val *meta = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_bool(doc, meta, "anthropic/alwaysLoad", true);
        yyjson_mut_obj_add_val(doc, tool, "_meta", meta);
    }

    yyjson_mut_arr_add_val(tools, tool);
}

static bool mcp_tool_allowed(cbm_mcp_tool_profile_t profile, const char *name) {
    static const char *const analysis_tools[] = {
        "search_graph",     "query_graph",      "trace_path",     "get_code_snippet",
        "get_file_outline", "get_graph_schema", "compare_graphs", "get_architecture",
        "search_code",      "list_projects",    "index_status",   "check_index_coverage",
        "detect_changes",
    };
    static const char *const scout_tools[] = {
        "search_graph",     "trace_path",    "get_code_snippet", "get_file_outline",
        "get_architecture", "list_projects", "index_status",     "check_index_coverage",
    };
    if (!name) {
        return false;
    }
    if (profile == CBM_MCP_TOOL_PROFILE_ALL) {
        return true;
    }
    const char *const *allowed = NULL;
    size_t allowed_count = 0U;
    if (profile == CBM_MCP_TOOL_PROFILE_ANALYSIS) {
        allowed = analysis_tools;
        allowed_count = sizeof(analysis_tools) / sizeof(analysis_tools[0]);
    } else if (profile == CBM_MCP_TOOL_PROFILE_SCOUT) {
        allowed = scout_tools;
        allowed_count = sizeof(scout_tools) / sizeof(scout_tools[0]);
    }
    for (size_t i = 0U; i < allowed_count; i++) {
        if (strcmp(name, allowed[i]) == 0) {
            return true;
        }
    }
    return false;
}

static const char *mcp_tool_profile_name(cbm_mcp_tool_profile_t profile) {
    return profile == CBM_MCP_TOOL_PROFILE_SCOUT ? "scout" : "analysis";
}

int cbm_mcp_parse_tool_profile_args(int argc, const char *const argv[const],
                                    cbm_mcp_tool_profile_t *profile_out) {
    if (argc < 0 || !argv || !profile_out) {
        return -1;
    }
    *profile_out = CBM_MCP_TOOL_PROFILE_ALL;
    for (int i = 1; i < argc; i++) {
        const char *arg = argv[i];
        if (!arg) {
            return -1;
        }
        if (strcmp(arg, "--tool-profile=analysis") == 0) {
            *profile_out = CBM_MCP_TOOL_PROFILE_ANALYSIS;
            continue;
        }
        if (strcmp(arg, "--tool-profile=scout") == 0) {
            *profile_out = CBM_MCP_TOOL_PROFILE_SCOUT;
            continue;
        }
        if (strcmp(arg, "--tool-profile") == 0) {
            if (i + 1 >= argc || !argv[i + 1]) {
                return -1;
            }
            if (strcmp(argv[i + 1], "analysis") == 0) {
                *profile_out = CBM_MCP_TOOL_PROFILE_ANALYSIS;
            } else if (strcmp(argv[i + 1], "scout") == 0) {
                *profile_out = CBM_MCP_TOOL_PROFILE_SCOUT;
            } else {
                return -1;
            }
            i++;
            continue;
        }
        if (strncmp(arg, "--tool-profile=", strlen("--tool-profile=")) == 0) {
            return -1;
        }
    }
    return 0;
}

bool cbm_mcp_tool_profile_allows_http(cbm_mcp_tool_profile_t profile) {
    return profile == CBM_MCP_TOOL_PROFILE_ALL;
}

static int mcp_allowed_tool_count(cbm_mcp_tool_profile_t profile) {
    int count = 0;
    for (int i = 0; i < TOOL_COUNT; i++) {
        if (mcp_tool_allowed(profile, TOOLS[i].name)) {
            count++;
        }
    }
    return count;
}

typedef char *(*mcp_tool_list_builder_fn)(const mcp_tool_page_entry_t *entries, size_t count,
                                          int next_cursor);
static mcp_tool_list_builder_fn mcp_tool_list_builder;

/* Before startup, the linked binary can register an encoder for the
 * profile-filtered page. It returns a free-compatible buffer or NULL. */
void cbm_mcp_set_tool_list_builder(mcp_tool_list_builder_fn builder);
void cbm_mcp_set_tool_list_builder(mcp_tool_list_builder_fn builder) {
    mcp_tool_list_builder = builder;
}

static char *cbm_mcp_tools_list_range(cbm_mcp_tool_profile_t profile, int offset, int limit,
                                      bool include_next_cursor) {
    if (offset < 0) {
        offset = 0;
    }
    int allowed_count = mcp_allowed_tool_count(profile);
    if (offset > allowed_count) {
        offset = allowed_count;
    }
    if (limit < 0 || limit > allowed_count) {
        limit = allowed_count;
    }

    int end = offset + limit;
    if (end > allowed_count) {
        end = allowed_count;
    }

    mcp_tool_page_entry_t entries[sizeof(TOOLS) / sizeof(TOOLS[0])];
    size_t count = 0;
    int visible = 0;
    for (int i = 0; i < TOOL_COUNT && visible < end; i++) {
        if (!mcp_tool_allowed(profile, TOOLS[i].name)) {
            continue;
        }
        if (visible >= offset) {
            entries[count++] = mcp_tool_page_entry(i);
        }
        visible++;
    }

    int next_cursor = include_next_cursor && end < allowed_count ? end : CBM_NOT_FOUND;
    if (mcp_tool_list_builder) {
        char *result = mcp_tool_list_builder(entries, count, next_cursor);
        if (result) {
            return result;
        }
    }

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_val *tools = yyjson_mut_arr(doc);
    for (size_t i = 0; i < count; i++) {
        mcp_add_tool_def(doc, tools, &entries[i]);
    }
    yyjson_mut_obj_add_val(doc, root, "tools", tools);
    if (next_cursor != CBM_NOT_FOUND) {
        char cursor[32];
        snprintf(cursor, sizeof(cursor), "%d", next_cursor);
        yyjson_mut_obj_add_strcpy(doc, root, "nextCursor", cursor);
    }

    char *out = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return out;
}

char *cbm_mcp_tools_list(void) {
    return cbm_mcp_tools_list_range(CBM_MCP_TOOL_PROFILE_ALL, 0, TOOL_COUNT, false);
}

/* Return the JSON input_schema string for a tool by name, or NULL if unknown.
 * Used by the CLI to build --flag arguments and per-tool --help from the same
 * source of truth the MCP tools/list advertises. Static lifetime; do not free. */
const char *cbm_mcp_tool_input_schema(const char *tool_name) {
    if (!tool_name) {
        return NULL;
    }
    for (int i = 0; i < TOOL_COUNT; i++) {
        if (strcmp(TOOLS[i].name, tool_name) == 0) {
            return TOOLS[i].input_schema;
        }
    }
    return NULL;
}

int cbm_mcp_tool_count(void) {
    return TOOL_COUNT;
}

const char *cbm_mcp_tool_name(int index) {
    if (index < 0 || index >= TOOL_COUNT) {
        return NULL;
    }
    return TOOLS[index].name;
}

const char *cbm_mcp_tool_description(const char *tool_name) {
    if (!tool_name) {
        return NULL;
    }
    for (int i = 0; i < TOOL_COUNT; i++) {
        if (strcmp(TOOLS[i].name, tool_name) == 0) {
            return TOOLS[i].description;
        }
    }
    return NULL;
}

/* Render the top-level --help "Tools:" block from the registry tools/list
 * serves. The list used to be hand-maintained in the help text and drifted
 * when check_index_coverage was added (#1361); deriving it here makes that
 * divergence impossible. Heap-allocated; caller frees. */
/* Append at out[len] and return the bytes ACTUALLY written.
 *
 * snprintf returns the length it WOULD have written, so accumulating that value
 * lets len run past cap; the next `cap - len` then underflows to a huge size_t
 * and the following write lands outside the buffer. CodeQL flagged exactly that
 * shape here, and it is the same class #1173 just fixed in the Cypher list
 * builder. The capacity computed below does happen to be sufficient today —
 * which makes this the more dangerous version, not the safer one: the code is
 * correct only by an argument made ten lines away, so renaming a tool or
 * changing the wrap rule would turn it into an overflow with nothing to notice.
 * Clamping makes `len <= cap - 1` a local invariant no later edit can void. */
static size_t help_append(char *out, size_t cap, size_t len, const char *fmt, ...) {
    if (len + 1 >= cap) {
        return 0;
    }
    va_list args;
    va_start(args, fmt);
    int written = vsnprintf(out + len, cap - len, fmt, args);
    va_end(args);
    if (written <= 0) {
        return 0;
    }
    size_t room = cap - len - 1;
    return (size_t)written > room ? room : (size_t)written;
}

char *cbm_mcp_tools_help_list(void) {
    size_t cap = SLEN("Tools:") + 2; /* trailing newline + NUL */
    for (int i = 0; i < TOOL_COUNT; i++) {
        cap += strlen(TOOLS[i].name) + SLEN(" ,\n "); /* per-tool worst case incl. a wrap */
    }
    char *out = malloc(cap);
    if (!out) {
        return NULL;
    }
    size_t len = help_append(out, cap, 0, "Tools:");
    size_t col = len;
    for (int i = 0; i < TOOL_COUNT; i++) {
        const char *sep = (i + 1 < TOOL_COUNT) ? "," : "";
        size_t item = SLEN(" ") + strlen(TOOLS[i].name) + strlen(sep);
        if (i > 0 && col + item > MCP_HELP_TOOLS_WRAP_COL) {
            len += help_append(out, cap, len, "\n ");
            col = 1;
        }
        size_t wrote = help_append(out, cap, len, " %s%s", TOOLS[i].name, sep);
        len += wrote;
        col += wrote;
    }
    len += help_append(out, cap, len, "\n");
    (void)len; /* final length is not needed; the buffer is NUL-terminated */
    return out;
}

static int mcp_tools_cursor_offset(const char *params_json, bool *has_cursor_out) {
    if (has_cursor_out) {
        *has_cursor_out = false;
    }
    if (!params_json) {
        return 0;
    }

    yyjson_doc *doc = yyjson_read(params_json, strlen(params_json), 0);
    if (!doc) {
        return 0;
    }

    int offset = 0;
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *cursor = root ? yyjson_obj_get(root, "cursor") : NULL;
    if (cursor) {
        if (has_cursor_out) {
            *has_cursor_out = true;
        }
        offset = TOOL_COUNT;
        if (yyjson_is_str(cursor)) {
            const char *cursor_str = yyjson_get_str(cursor);
            if (cursor_str && *cursor_str != '\0') {
                char *endptr = NULL;
                errno = 0;
                long parsed = strtol(cursor_str, &endptr, 10);
                if (endptr && *endptr == '\0' && errno == 0 && parsed >= 0) {
                    offset = parsed > TOOL_COUNT ? TOOL_COUNT : (int)parsed;
                }
            }
        }
    }

    yyjson_doc_free(doc);
    return offset;
}

static char *cbm_mcp_tools_list_page(cbm_mcp_tool_profile_t profile, const char *params_json) {
    bool has_cursor = false;
    int offset = mcp_tools_cursor_offset(params_json, &has_cursor);
    if (!has_cursor) {
        return cbm_mcp_tools_list_range(profile, 0, TOOL_COUNT, false);
    }
    return cbm_mcp_tools_list_range(profile, offset, MCP_TOOLS_PAGE_SIZE, true);
}

/* ── Prompt definitions ───────────────────────────────────────── */

static void mcp_add_prompt_argument(yyjson_mut_doc *doc, yyjson_mut_val *arguments,
                                    const char *name, const char *title, const char *description,
                                    bool required) {
    yyjson_mut_val *argument = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, argument, "name", name);
    yyjson_mut_obj_add_str(doc, argument, "title", title);
    yyjson_mut_obj_add_str(doc, argument, "description", description);
    yyjson_mut_obj_add_bool(doc, argument, "required", required);
    yyjson_mut_arr_add_val(arguments, argument);
}

static char *cbm_mcp_prompts_list(void) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_val *prompts = yyjson_mut_arr(doc);

    yyjson_mut_val *explore = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, explore, "name", "explore_codebase");
    yyjson_mut_obj_add_str(doc, explore, "title", "Explore codebase");
    yyjson_mut_obj_add_str(doc, explore, "description",
                           "Explore a codebase with graph-first structural discovery.");
    yyjson_mut_val *explore_arguments = yyjson_mut_arr(doc);
    mcp_add_prompt_argument(doc, explore_arguments, "project", "Project",
                            "Indexed project name from list_projects.", true);
    mcp_add_prompt_argument(doc, explore_arguments, "question", "Question",
                            "Architecture or implementation question to investigate.", true);
    yyjson_mut_obj_add_val(doc, explore, "arguments", explore_arguments);
    yyjson_mut_arr_add_val(prompts, explore);

    yyjson_mut_val *review = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, review, "name", "review_change_impact");
    yyjson_mut_obj_add_str(doc, review, "title", "Review change impact");
    yyjson_mut_obj_add_str(doc, review, "description",
                           "Review affected callers, tests, boundaries, and risks.");
    yyjson_mut_val *review_arguments = yyjson_mut_arr(doc);
    mcp_add_prompt_argument(doc, review_arguments, "project", "Project",
                            "Indexed project name from list_projects.", true);
    mcp_add_prompt_argument(doc, review_arguments, "change", "Change",
                            "Change, symbol, or area whose impact should be reviewed.", true);
    mcp_add_prompt_argument(doc, review_arguments, "base_branch", "Base branch",
                            "Git branch or ref for detect_changes; defaults to main.", false);
    yyjson_mut_obj_add_val(doc, review, "arguments", review_arguments);
    yyjson_mut_arr_add_val(prompts, review);

    yyjson_mut_obj_add_val(doc, root, "prompts", prompts);
    char *out = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return out;
}

static const char *mcp_prompt_string_argument(yyjson_val *arguments, const char *name) {
    if (!arguments || !yyjson_is_obj(arguments)) {
        return NULL;
    }
    yyjson_val *value = yyjson_obj_get(arguments, name);
    if (!value || !yyjson_is_str(value)) {
        return NULL;
    }
    const char *text = yyjson_get_str(value);
    return text && text[0] ? text : NULL;
}

static char *mcp_prompt_result(const char *description, const char *text) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "description", description);

    yyjson_mut_val *messages = yyjson_mut_arr(doc);
    yyjson_mut_val *message = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, message, "role", "user");
    yyjson_mut_val *content = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, content, "type", "text");
    yyjson_mut_obj_add_str(doc, content, "text", text);
    yyjson_mut_obj_add_val(doc, message, "content", content);
    yyjson_mut_arr_add_val(messages, message);
    yyjson_mut_obj_add_val(doc, root, "messages", messages);

    char *out = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return out;
}

static char *mcp_prompt_error_json(int code, const char *message) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_int(doc, root, "code", code);
    yyjson_mut_obj_add_str(doc, root, "message", message);
    char *out = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return out;
}

static char *cbm_mcp_prompt_get(const char *params_json, char **error_json) {
    *error_json = NULL;
    yyjson_doc *params_doc = params_json ? yyjson_read(params_json, strlen(params_json), 0) : NULL;
    yyjson_val *params = params_doc ? yyjson_doc_get_root(params_doc) : NULL;
    yyjson_val *name_value =
        params && yyjson_is_obj(params) ? yyjson_obj_get(params, "name") : NULL;
    if (!name_value || !yyjson_is_str(name_value)) {
        *error_json = mcp_prompt_error_json(JSONRPC_INVALID_PARAMS, "Invalid prompt name");
        if (params_doc) {
            yyjson_doc_free(params_doc);
        }
        return NULL;
    }

    const char *name = yyjson_get_str(name_value);
    bool is_explore = strcmp(name, "explore_codebase") == 0;
    bool is_review = strcmp(name, "review_change_impact") == 0;
    if (!is_explore && !is_review) {
        *error_json = mcp_prompt_error_json(JSONRPC_INVALID_PARAMS, "Invalid prompt name");
        yyjson_doc_free(params_doc);
        return NULL;
    }

    yyjson_val *arguments = yyjson_obj_get(params, "arguments");
    const char *project = mcp_prompt_string_argument(arguments, "project");
    const char *request = mcp_prompt_string_argument(arguments, is_explore ? "question" : "change");
    if (!project || !request) {
        *error_json =
            mcp_prompt_error_json(JSONRPC_INVALID_PARAMS, "Missing required prompt arguments");
        yyjson_doc_free(params_doc);
        return NULL;
    }

    const char *base_branch = "main";
    yyjson_val *base_branch_value = is_review && arguments && yyjson_is_obj(arguments)
                                        ? yyjson_obj_get(arguments, "base_branch")
                                        : NULL;
    if (base_branch_value) {
        if (!yyjson_is_str(base_branch_value) || !yyjson_get_str(base_branch_value)[0]) {
            *error_json = mcp_prompt_error_json(JSONRPC_INVALID_PARAMS, "Invalid prompt arguments");
            yyjson_doc_free(params_doc);
            return NULL;
        }
        base_branch = yyjson_get_str(base_branch_value);
    }

    static const char EXPLORE_TEMPLATE[] =
        "Explore project \"%s\" to answer: %s\n\n"
        "Use graph tools first: search_graph to find relevant symbols, get_code_snippet for "
        "exact source, and trace_path(direction=\"both\") for callers and callees. Use "
        "get_architecture for broad orientation and query_graph only for multi-hop patterns. "
        "Check has_more and paginate. Fall back to search_code or grep only for literal or "
        "non-code text, or where graph coverage is incomplete.";
    static const char REVIEW_TEMPLATE[] =
        "Review change impact in project \"%s\" for: %s\n\n"
        "Use detect_changes with base_branch \"%s\", then trace_path(direction=\"both\", "
        "include_tests=true) for affected callers, callees, and tests. Read exact definitions "
        "with get_code_snippet and use query_graph for cross-boundary patterns. Report affected "
        "callers, tests, boundaries, and risks; do not modify files.";

    size_t text_size = strlen(project) + strlen(request) + strlen(base_branch) +
                       (is_explore ? sizeof(EXPLORE_TEMPLATE) : sizeof(REVIEW_TEMPLATE));
    char *text = malloc(text_size);
    if (!text) {
        *error_json = mcp_prompt_error_json(JSONRPC_INTERNAL_ERROR, "Internal error");
        yyjson_doc_free(params_doc);
        return NULL;
    }
    if (is_explore) {
        snprintf(text, text_size, EXPLORE_TEMPLATE, project, request);
    } else {
        snprintf(text, text_size, REVIEW_TEMPLATE, project, request, base_branch);
    }

    char *result = mcp_prompt_result(
        is_explore ? "Graph-first codebase exploration" : "Graph-first change-impact review", text);
    free(text);
    yyjson_doc_free(params_doc);
    return result;
}

/* Supported protocol versions, newest first. The server picks the newest
 * version that it shares with the client (per MCP spec version negotiation). */
static const char *SUPPORTED_PROTOCOL_VERSIONS[] = {
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
};
static const int SUPPORTED_VERSION_COUNT =
    (int)(sizeof(SUPPORTED_PROTOCOL_VERSIONS) / sizeof(SUPPORTED_PROTOCOL_VERSIONS[0]));

/* With tool search (Claude Code's default, Codex's too) the model sees only tool
 * names plus these instructions until it searches, and Codex shows them as the
 * server's namespace description. So they state, keywords first, which
 * questions the graph answers; facts, not commands. Claude Code cuts them at
 * 4,096 characters. */
static const char MCP_SERVER_INSTRUCTIONS[] =
    "Mori is a code knowledge graph of the indexed repository: functions, "
    "classes, methods, routes, calls, imports, inheritance and cross-service links. It answers "
    "structural code questions: where a symbol is defined, who calls a function, what a function "
    "calls, call chains and data flow, which code a change affects, which handler serves a route, "
    "and how modules fit together. search_graph finds symbols by name or pattern; trace_path "
    "follows callers, callees and data flow; get_code_snippet returns a symbol's exact source; "
    "query_graph runs multi-hop Cypher queries; get_architecture summarizes structure; "
    "detect_changes maps the current diff to affected symbols. Grep and file reads fit literal "
    "text, config values, comments and non-code files better; search_code combines text search "
    "with graph context. With auto_watch enabled, an index registered by an active MCP session "
    "refreshes automatically; sessions register their root and successful explicit "
    "index_repository targets. CLI calls do not add watches. check_index_coverage tells whether "
    "a cited file was fully indexed. "
    "Results are paginated.";

static const char MCP_ANALYSIS_SERVER_INSTRUCTIONS[] =
    "analysis tool profile (read-only): a code knowledge graph of the indexed repository for "
    "structural questions: where a symbol is defined, who calls a function, what it calls, call "
    "chains and data flow, which code a change affects, how modules fit together. search_graph "
    "finds symbols; trace_path follows callers, callees and data flow; get_code_snippet returns "
    "exact source; query_graph runs multi-hop Cypher; get_architecture summarizes structure; "
    "search_code combines text search with graph context; detect_changes maps the current diff "
    "to affected symbols. check_index_coverage tells whether a cited file was fully indexed. "
    "Results are paginated.";

static const char MCP_SCOUT_SERVER_INSTRUCTIONS[] =
    "scout tool profile (fast, provisional): quick structural lookups in the indexed "
    "repository: where a symbol is defined, who calls a function, what it calls. search_graph "
    "finds symbols; trace_path follows callers and callees; get_code_snippet returns exact "
    "source; get_architecture summarizes structure; narrow limits keep answers fast. "
    "check_index_coverage tells whether a cited file was fully indexed. Findings are "
    "provisional.";

typedef char *(*mcp_initialize_builder_fn)(const char *requested, const char *const *supported,
                                           size_t count, const char *name, const char *version,
                                           const char *instructions);
static mcp_initialize_builder_fn mcp_initialize_builder;

/* Register before the linked process starts the C daemon. The callback
 * returns a buffer compatible with free, or NULL for the C fallback. */
void cbm_mcp_set_initialize_builder(mcp_initialize_builder_fn builder);
void cbm_mcp_set_initialize_builder(mcp_initialize_builder_fn builder) {
    mcp_initialize_builder = builder;
}

static char *cbm_mcp_initialize_response_for_profile(const char *params_json,
                                                     cbm_mcp_tool_profile_t profile) {
    const char *instructions = MCP_SERVER_INSTRUCTIONS;
    if (profile == CBM_MCP_TOOL_PROFILE_ANALYSIS) {
        instructions = MCP_ANALYSIS_SERVER_INSTRUCTIONS;
    } else if (profile == CBM_MCP_TOOL_PROFILE_SCOUT) {
        instructions = MCP_SCOUT_SERVER_INSTRUCTIONS;
    }
    const char *server_name = "mori-graph";
    const char *server_version = cbm_cli_get_version();
    yyjson_doc *pdoc = params_json ? yyjson_read(params_json, strlen(params_json), 0) : NULL;
    yyjson_val *pv = pdoc ? yyjson_obj_get(yyjson_doc_get_root(pdoc), "protocolVersion") : NULL;
    const char *requested = pv && yyjson_is_str(pv) ? yyjson_get_str(pv) : NULL;
    if (mcp_initialize_builder) {
        char *result = mcp_initialize_builder(requested, SUPPORTED_PROTOCOL_VERSIONS,
                                              (size_t)SUPPORTED_VERSION_COUNT, server_name,
                                              server_version, instructions);
        if (result) {
            yyjson_doc_free(pdoc);
            return result;
        }
    }

    /* Echo a supported request, otherwise advertise the newest version. */
    const char *version = SUPPORTED_PROTOCOL_VERSIONS[0]; /* default: latest */
    if (requested) {
        for (int i = 0; i < SUPPORTED_VERSION_COUNT; i++) {
            if (strcmp(requested, SUPPORTED_PROTOCOL_VERSIONS[i]) == 0) {
                version = SUPPORTED_PROTOCOL_VERSIONS[i];
                break;
            }
        }
    }
    yyjson_doc_free(pdoc);

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);

    yyjson_mut_obj_add_str(doc, root, "protocolVersion", version);

    yyjson_mut_val *impl = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, impl, "name", server_name);
    yyjson_mut_obj_add_str(doc, impl, "version", server_version);
    yyjson_mut_obj_add_val(doc, root, "serverInfo", impl);

    yyjson_mut_val *caps = yyjson_mut_obj(doc);
    yyjson_mut_val *tools_cap = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_bool(doc, tools_cap, "listChanged", false);
    yyjson_mut_obj_add_val(doc, caps, "tools", tools_cap);
    yyjson_mut_val *prompts_cap = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_bool(doc, prompts_cap, "listChanged", false);
    yyjson_mut_obj_add_val(doc, caps, "prompts", prompts_cap);
    yyjson_mut_obj_add_val(doc, root, "capabilities", caps);
    yyjson_mut_obj_add_str(doc, root, "instructions", instructions);

    char *out = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return out;
}

char *cbm_mcp_initialize_response(const char *params_json) {
    return cbm_mcp_initialize_response_for_profile(params_json, CBM_MCP_TOOL_PROFILE_ALL);
}

/* ══════════════════════════════════════════════════════════════════
 *  ARGUMENT EXTRACTION
 * ══════════════════════════════════════════════════════════════════ */

char *cbm_mcp_get_tool_name(const char *params_json) {
    yyjson_doc *doc = yyjson_read(params_json, strlen(params_json), 0);
    if (!doc) {
        return NULL;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *name = yyjson_obj_get(root, "name");
    char *result = NULL;
    if (name && yyjson_is_str(name)) {
        result = cbm_mcp_heap_strdup(yyjson_get_str(name));
    }
    yyjson_doc_free(doc);
    return result;
}

char *cbm_mcp_get_arguments(const char *params_json) {
    yyjson_doc *doc = yyjson_read(params_json, strlen(params_json), 0);
    if (!doc) {
        return NULL;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *args = yyjson_obj_get(root, "arguments");
    char *result = NULL;
    if (args) {
        result = yyjson_val_write(args, 0, NULL);
    }
    yyjson_doc_free(doc);
    return result ? result : cbm_mcp_heap_strdup("{}");
}

static cbm_mcp_tool_call_decoder_fn mcp_tool_call_decoder;

void cbm_mcp_set_tool_call_decoder(cbm_mcp_tool_call_decoder_fn decode) {
    mcp_tool_call_decoder = decode;
}

static void mcp_decode_tool_call(const char *params, char **name, char **args) {
    if (mcp_tool_call_decoder && mcp_tool_call_decoder(params, name, args)) {
        cbm_log_debug("mcp.tools_call.decode", "backend", "rust");
        return;
    }
    *name = params ? cbm_mcp_get_tool_name(params) : NULL;
    *args = params ? cbm_mcp_get_arguments(params) : cbm_mcp_heap_strdup("{}");
}

char *cbm_mcp_get_string_arg(const char *args_json, const char *key) {
    yyjson_doc *doc = yyjson_read(args_json, strlen(args_json), 0);
    if (!doc) {
        return NULL;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *val = yyjson_obj_get(root, key);
    char *result = NULL;
    if (val && yyjson_is_str(val)) {
        result = cbm_mcp_heap_strdup(yyjson_get_str(val));
    }
    yyjson_doc_free(doc);
    return result;
}

/* String argument `key` copied into `buf` (truncated to fit): buf, or NULL
 * when absent or empty. Nothing to free. */
const char *cbm_mcp_string_arg_buf(const char *args_json, const char *key, char *buf,
                                   size_t buf_sz) {
    buf[0] = '\0';
    yyjson_doc *doc = yyjson_read(args_json, strlen(args_json), 0);
    if (!doc) {
        return NULL;
    }
    yyjson_val *val = yyjson_obj_get(yyjson_doc_get_root(doc), key);
    if (val && yyjson_is_str(val)) {
        snprintf(buf, buf_sz, "%s", yyjson_get_str(val));
    }
    yyjson_doc_free(doc);
    return buf[0] ? buf : NULL;
}

char *cbm_mcp_canonicalize_repo_path_if_exists(char *repo_path) {
    if (!repo_path) {
        return NULL;
    }
    bool root_syntax = true;
    for (const char *p = repo_path; *p; p++) {
        if (*p != '/' && *p != '\\' && *p != ':') {
            root_syntax = false;
            break;
        }
    }
    if (root_syntax) {
        return repo_path;
    }

    char real[CBM_SZ_4K];
    /* Wide-path canonicalization: the old _access/_fullpath pair decoded the
     * UTF-8 repo_path through the ANSI codepage and corrupted CJK paths on
     * CJK-locale systems (#973). */
    if (cbm_canonical_path(repo_path, real, sizeof(real))) {
        cbm_normalize_path_sep(real);
        char *canonical = cbm_mcp_heap_strdup(real);
        if (canonical) {
            free(repo_path);
            return canonical;
        }
    }

    return repo_path;
}

bool cbm_mcp_repo_path_is_absolute(const char *path) {
    if (!path || path[0] == '\0') {
        return false;
    }
#ifdef _WIN32
    /* Path separators are normalized before this helper is called. A drive-
     * relative path such as "C:repo" is deliberately not considered absolute. */
    return (path[0] == '/' && path[1] == '/') ||
           (isalpha((unsigned char)path[0]) && path[1] == ':' && path[2] == '/');
#else
    return path[0] == '/';
#endif
}

static bool has_non_ascii_byte(const char *s) {
    for (; *s; s++) {
        if ((unsigned char)*s >= 0x80) {
            return true;
        }
    }
    return false;
}

/* #1827: a bare non-ASCII selector, typically the real folder name of a repo
 * under a CJK path, is encoded exactly like the path segment it came from
 * (non-ASCII bytes -> hex, #571), so the exact/tail lookup matches the stored
 * identity. Stored names never change; ASCII selectors keep their existing
 * validation; a selector that collapses to the "root" fallback is left alone
 * so it never selects the root project. */
static bool bare_project_encoding_usable(const char *encoded) {
    return strcmp(encoded, "root") != 0 && cbm_validate_project_name(encoded);
}

static char *resolve_path_owner(const char *path, char *derived); /* #1690, defined below */

char *cbm_mcp_normalize_project_arg(char *project) {
    if (!project) {
        return project;
    }
    char *normalized = NULL;
    bool bare = !strchr(project, '/') && !strchr(project, '\\');
    if (bare) {
        if (has_non_ascii_byte(project)) {
            normalized = cbm_project_name_sanitize(project);
        }
    } else {
        project = cbm_mcp_canonicalize_repo_path_if_exists(project);
        normalized = cbm_project_name_from_path(project);
        if (normalized) {
            normalized = resolve_path_owner(project, normalized);
        }
    }
    /* Keep exactly one of the two strings and release the other. */
    bool use_normalized = normalized && (!bare || bare_project_encoding_usable(normalized));
    free(use_normalized ? project : normalized);
    return use_normalized ? normalized : project;
}

/* #1025: agents naturally pass the repo FOLDER name ("codebase-memory-mcp"),
 * but indexed project names derive from the full path
 * (E:\project\graph\x -> "E-project-graph-x"), so the exact lookup fails
 * while list_projects clearly shows the project. When no <project>.db exists,
 * scan cache-dir FILENAMES for a segment-aligned tail match ("-<project>.db"):
 * exactly one match adopts the full name; zero or several keep the original so
 * the existing not-found error (which lists all candidates) fires. Filename-
 * level only — internal-name drift stays #704's fallback in cbm_mcp_resolve_store. */
char *cbm_mcp_resolve_project_tail(char *project) {
    if (!project || !cbm_validate_project_name(project)) {
        return project;
    }
    char dir[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir, sizeof(dir));
    char exact[CBM_SZ_2K];
    snprintf(exact, sizeof(exact), "%s/%s.db", dir, project);
    if (cbm_file_exists(exact)) {
        return project; /* exact name — untouched fast path */
    }
    size_t plen = strlen(project);
    char match[CBM_SZ_1K] = "";
    int matches = 0;
    cbm_dir_t *d = cbm_opendir(dir);
    if (!d) {
        return project;
    }
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        const char *n = entry->name;
        size_t len = strlen(n);
        if (!cbm_is_project_index_db(n)) {
            continue;
        }
        size_t stem_len = len - MCP_DB_EXT; /* strip ".db" */
        if (stem_len <= plen + 1 || stem_len >= sizeof(match)) {
            continue;
        }
        if (n[stem_len - plen - 1] != '-' || strncmp(n + stem_len - plen, project, plen) != 0) {
            continue;
        }
        matches++;
        if (matches > 1) {
            break; /* ambiguous — keep the original name */
        }
        memcpy(match, n, stem_len);
        match[stem_len] = '\0';
    }
    cbm_closedir(d);
    if (matches == 1) {
        cbm_log_info("mcp.project_tail_resolved", "passed", project, "resolved", match);
        free(project);
        return cbm_mcp_heap_strdup(match);
    }
    return project;
}

/* Resolve the project argument, accepting the canonical "project" key plus the
 * aliases a caller naturally reaches for (#640): list_projects surfaces the
 * field as "name" and the not-found hint says "pass the project name", so
 * "project_name" is the usual guess; "project_id" / "projectName" are accepted
 * too. NOT bare "name" — index_repository uses "name" for an explicit
 * project-name override. Caller must free() the result. */
char *cbm_mcp_get_project_arg(const char *args_json) {
    char *p = cbm_mcp_get_string_arg(args_json, "project");
    if (!p) {
        p = cbm_mcp_get_string_arg(args_json, "project_name");
    }
    if (!p) {
        p = cbm_mcp_get_string_arg(args_json, "project_id");
    }
    if (!p) {
        p = cbm_mcp_get_string_arg(args_json, "projectName");
    }
    return cbm_mcp_resolve_project_tail(cbm_mcp_normalize_project_arg(p));
}

int cbm_mcp_get_int_arg(const char *args_json, const char *key, int default_val) {
    yyjson_doc *doc = yyjson_read(args_json, strlen(args_json), 0);
    if (!doc) {
        return default_val;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *val = yyjson_obj_get(root, key);
    int result = default_val;
    /* yyjson_get_int truncates 64-bit integers to int (2^32 + 1 became 1);
     * read the full width and treat anything outside int range like a
     * non-integer, i.e. fall back to the caller's default. */
    if (val && yyjson_is_sint(val)) {
        int64_t parsed = yyjson_get_sint(val);
        if (parsed >= INT_MIN && parsed <= INT_MAX) {
            result = (int)parsed;
        }
    } else if (val && yyjson_is_uint(val)) {
        uint64_t parsed = yyjson_get_uint(val);
        if (parsed <= (uint64_t)INT_MAX) {
            result = (int)parsed;
        }
    }
    yyjson_doc_free(doc);
    return result;
}

bool cbm_mcp_get_bool_arg(const char *args_json, const char *key) {
    yyjson_doc *doc = yyjson_read(args_json, strlen(args_json), 0);
    if (!doc) {
        return false;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *val = yyjson_obj_get(root, key);
    bool result = false;
    if (val && yyjson_is_bool(val)) {
        result = yyjson_get_bool(val);
    }
    yyjson_doc_free(doc);
    return result;
}

/* Read tools use a compact tree for the model-facing default. Machine callers
 * can request format:"json", which preserves the structuredContent fallback
 * in cbm_mcp_text_result. Keeping this conversion at the final transport edge
 * avoids maintaining a second semantic response model in each handler. */
bool cbm_mcp_wants_json(const char *args_json) {
    char *format = cbm_mcp_get_string_arg(args_json ? args_json : "{}", "format");
    bool wants_json = format && strcmp(format, "json") == 0;
    free(format);
    return wants_json;
}

char *cbm_mcp_result_from_json(const char *args_json, const char *json) {
    if (!json) {
        return cbm_mcp_text_result("out of memory", true);
    }
    if (cbm_mcp_wants_json(args_json)) {
        return cbm_mcp_text_result(json, false);
    }
    char *tree = cbm_json_to_tree(json);
    if (!tree) {
        return cbm_mcp_text_result("failed to render compact output", true);
    }
    char *result = cbm_mcp_text_result(tree, false);
    free(tree);
    return result;
}

static cbm_mcp_read_override_fn read_override;
static cbm_mcp_read_override_free_fn read_override_free;

void cbm_mcp_set_read_override(cbm_mcp_read_override_fn handle,
                               cbm_mcp_read_override_free_fn release) {
    read_override = release ? handle : NULL;
    read_override_free = release;
}

char *cbm_mcp_try_read_override(const char *tool, const char *args, const void *options,
                                cbm_store_t *store, const char *project) {
    if (!read_override) {
        return NULL;
    }
    char *payload = read_override(tool, options, store, project);
    if (!payload) {
        return NULL;
    }
    char *result = cbm_mcp_result_from_json(args, payload);
    read_override_free(payload);
    return result;
}

cbm_mcp_server_t *cbm_mcp_server_new(const char *store_path) {
    cbm_mcp_server_t *srv = calloc(CBM_ALLOC_ONE, sizeof(*srv));
    if (!srv) {
        return NULL;
    }
    cbm_mutex_init(&srv->request_scope_mutex);
    atomic_init(&srv->pipeline_cancel_requested, 0);

    /* If a store_path is given, open that project directly.
     * Otherwise, create an in-memory store for test/embedded use. */
    if (store_path) {
        srv->store = cbm_store_open(store_path);
        srv->current_project = cbm_mcp_heap_strdup(store_path);
    } else {
        srv->store = cbm_store_open_memory();
    }
    srv->owns_store = true;
    srv->tool_profile = CBM_MCP_TOOL_PROFILE_ALL;
    srv->background_tasks = true;
    srv->architecture_jobs = cbm_architecture_jobs_new();

    return srv;
}

void cbm_mcp_server_set_tool_profile(cbm_mcp_server_t *srv, cbm_mcp_tool_profile_t profile) {
    if (srv) {
        srv->tool_profile = profile;
    }
}

cbm_store_t *cbm_mcp_server_store(cbm_mcp_server_t *srv) {
    return srv ? srv->store : NULL;
}

void cbm_mcp_server_set_project(cbm_mcp_server_t *srv, const char *project) {
    if (!srv) {
        return;
    }
    free(srv->current_project);
    srv->current_project = project ? cbm_mcp_heap_strdup(project) : NULL;
}

void cbm_mcp_server_set_watcher(cbm_mcp_server_t *srv, struct cbm_watcher *w) {
    if (srv) {
        srv->watcher = w;
    }
}

void cbm_mcp_server_set_watch_status_provider(cbm_mcp_server_t *srv, cbm_mcp_watch_status_fn fn,
                                              void *context) {
    if (srv) {
        srv->watch_status_fn = fn;
        srv->watch_status_context = context;
    }
}

void cbm_mcp_server_set_config(cbm_mcp_server_t *srv, struct cbm_config *cfg) {
    if (srv) {
        srv->config = cfg;
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_mcp_server_set_auto_index_count_test_hook(cbm_mcp_server_t *srv,
                                                   cbm_mcp_auto_index_count_test_hook_fn hook,
                                                   void *context) {
    if (srv) {
        srv->auto_index_count_test_hook = hook;
        srv->auto_index_count_test_context = context;
    }
}
#endif

bool cbm_mcp_server_set_session_context(cbm_mcp_server_t *srv, const char *session_root,
                                        const char *allowed_root) {
    if (!srv || !session_root || session_root[0] == '\0' ||
        strlen(session_root) >= sizeof(srv->session_root)) {
        return false;
    }

    char *project = cbm_project_name_from_path(session_root);
    if (!project || project[0] == '\0' || strlen(project) >= sizeof(srv->session_project)) {
        free(project);
        return false;
    }

    char *allowed_copy = allowed_root ? cbm_mcp_heap_strdup(allowed_root) : NULL;
    if (allowed_root && !allowed_copy) {
        free(project);
        return false;
    }

    snprintf(srv->session_root, sizeof(srv->session_root), "%s", session_root);
    snprintf(srv->session_project, sizeof(srv->session_project), "%s", project);
    free(project);

    free(srv->allowed_root);
    srv->allowed_root = allowed_copy;
    srv->allowed_root_policy_set = true;
    srv->session_detected = true;
    return true;
}

const char *cbm_mcp_server_session_root(const cbm_mcp_server_t *srv) {
    return srv ? srv->session_root : NULL;
}

const char *cbm_mcp_server_session_project(const cbm_mcp_server_t *srv) {
    return srv ? srv->session_project : NULL;
}

const char *cbm_mcp_server_allowed_root(const cbm_mcp_server_t *srv) {
    return srv ? srv->allowed_root : NULL;
}

void cbm_mcp_server_set_background_tasks(cbm_mcp_server_t *srv, bool enabled) {
    if (srv) {
        srv->background_tasks = enabled;
    }
}

void cbm_mcp_server_set_index_executor(cbm_mcp_server_t *srv, cbm_mcp_index_executor_fn executor,
                                       void *context) {
    if (srv) {
        srv->index_executor = executor;
        srv->index_executor_context = context;
    }
}

void cbm_mcp_server_set_index_status_provider(cbm_mcp_server_t *srv,
                                              cbm_mcp_index_status_fn provider, void *context) {
    if (srv) {
        srv->index_status_provider = provider;
        srv->index_status_context = context;
    }
}

void cbm_mcp_server_set_index_named_owner(cbm_mcp_server_t *srv,
                                          cbm_mcp_index_named_owner_fn resolve, void *context) {
    if (srv) {
        srv->index_named_owner = resolve;
        srv->index_named_owner_context = context;
    }
}

void cbm_mcp_server_set_index_log_callback(cbm_mcp_server_t *srv, cbm_proc_log_cb callback,
                                           void *context) {
    if (srv) {
        srv->index_log_callback = callback;
        srv->index_log_context = callback ? context : NULL;
    }
}

void cbm_mcp_server_set_project_mutation_guard(cbm_mcp_server_t *srv,
                                               cbm_mcp_project_mutation_begin_fn begin,
                                               cbm_mcp_project_mutation_end_fn end, void *context) {
    if (!srv) {
        return;
    }
    /* A half-configured guard could acquire without releasing (or mutate
     * without acquiring), so accept only complete callback pairs. */
    if ((begin == NULL) != (end == NULL)) {
        return;
    }
    srv->mutation_begin = begin;
    srv->mutation_try_begin = NULL;
    srv->mutation_end = end;
    srv->mutation_context = begin ? context : NULL;
}

void cbm_mcp_server_set_project_mutation_try_guard(
    cbm_mcp_server_t *srv, cbm_mcp_project_mutation_try_begin_fn try_begin) {
    if (srv && srv->mutation_begin) {
        srv->mutation_try_begin = try_begin;
    }
}

bool cbm_mcp_project_mutation_begin(cbm_mcp_server_t *srv, const char *project) {
    return !srv->mutation_begin || srv->mutation_begin(srv->mutation_context, project);
}

bool cbm_mcp_project_mutation_try_begin(cbm_mcp_server_t *srv, const char *project) {
    return !srv->mutation_begin ||
           (srv->mutation_try_begin && srv->mutation_try_begin(srv->mutation_context, project));
}

void cbm_mcp_project_mutation_end(cbm_mcp_server_t *srv, const char *project) {
    if (srv->mutation_end) {
        srv->mutation_end(srv->mutation_context, project);
    }
}

void cbm_mcp_server_free(cbm_mcp_server_t *srv) {
    if (!srv) {
        return;
    }
    cbm_architecture_jobs_free(srv->architecture_jobs);
    if (srv->autoindex_active) {
        cbm_thread_join(&srv->autoindex_tid);
    }
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
    }
    free(srv->current_project);
    free(srv->allowed_root);
    free(srv->active_request_id_str);
    cbm_mutex_destroy(&srv->request_scope_mutex);
    free(srv);
}

/* ── Idle store eviction ──────────────────────────────────────── */

void cbm_mcp_server_evict_idle(cbm_mcp_server_t *srv, int timeout_s) {
    if (!srv || !srv->store) {
        return;
    }
    /* Protect initial in-memory stores that were never accessed via a named project.
     * store_last_used stays 0 until cbm_mcp_resolve_store is called with a non-NULL project. */
    if (srv->store_last_used == 0) {
        return;
    }

    time_t now = time(NULL);
    if ((now - srv->store_last_used) < timeout_s) {
        return;
    }

    if (srv->owns_store) {
        cbm_store_close(srv->store);
    }
    srv->store = NULL;
    free(srv->current_project);
    srv->current_project = NULL;
    srv->store_last_used = 0;
}

bool cbm_mcp_server_has_cached_store(cbm_mcp_server_t *srv) {
    return (srv && srv->store != NULL) != 0;
}

bool cbm_mcp_server_release_pristine_memory_store(cbm_mcp_server_t *srv) {
    const char *db_path = srv && srv->store ? cbm_store_db_path(srv->store) : NULL;
    if (!srv || !srv->owns_store || !srv->store || srv->current_project ||
        srv->store_last_used != 0 || db_path != NULL) {
        return false;
    }
    cbm_store_close(srv->store);
    srv->store = NULL;
    return true;
}

cbm_pipeline_t *cbm_mcp_server_active_pipeline(cbm_mcp_server_t *srv) {
    return srv ? srv->active_pipeline : NULL;
}

bool cbm_mcp_server_cancel_active(cbm_mcp_server_t *srv) {
    if (!srv) {
        return false;
    }
    cbm_mutex_lock(&srv->request_scope_mutex);
    bool active = srv->request_scope_depth != 0;
    if (active) {
        atomic_store_explicit(&srv->pipeline_cancel_requested, 1, memory_order_release);
    }
    cbm_mutex_unlock(&srv->request_scope_mutex);
    return active;
}

bool cbm_mcp_server_request_scope_begin(cbm_mcp_server_t *srv) {
    if (!srv) {
        return false;
    }
    cbm_mutex_lock(&srv->request_scope_mutex);
    bool available = srv->request_scope_depth < UINT_MAX;
    if (available) {
        if (srv->request_scope_depth == 0) {
            atomic_store_explicit(&srv->pipeline_cancel_requested, 0, memory_order_release);
        }
        srv->request_scope_depth++;
    }
    cbm_mutex_unlock(&srv->request_scope_mutex);
    return available;
}

void cbm_mcp_server_request_scope_end(cbm_mcp_server_t *srv) {
    if (!srv) {
        return;
    }
    cbm_mutex_lock(&srv->request_scope_mutex);
    if (srv->request_scope_depth > 0) {
        srv->request_scope_depth--;
        if (srv->request_scope_depth == 0) {
            atomic_store_explicit(&srv->pipeline_cancel_requested, 0, memory_order_release);
        }
    }
    cbm_mutex_unlock(&srv->request_scope_mutex);
}

bool cbm_mcp_request_cancelled(const cbm_mcp_server_t *srv) {
    return srv && atomic_load_explicit(&srv->pipeline_cancel_requested, memory_order_acquire) != 0;
}

void cbm_mcp_server_set_quarantine_test_hook(cbm_mcp_server_t *srv,
                                             cbm_mcp_quarantine_test_hook_fn hook, void *context) {
    if (!srv) {
        return;
    }
    srv->quarantine_test_hook = hook;
    srv->quarantine_test_context = context;
}

void cbm_mcp_server_set_command_test_hook(cbm_mcp_server_t *srv, cbm_mcp_command_test_hook_fn hook,
                                          void *context) {
    if (!srv) {
        return;
    }
    srv->command_test_hook = hook;
    srv->command_test_context = context;
}

void cbm_mcp_server_set_search_output_limit_for_test(cbm_mcp_server_t *srv, size_t limit) {
    if (srv) {
        srv->search_output_limit_override = limit;
    }
}

void cbm_mcp_server_set_search_scan_command_for_test(cbm_mcp_server_t *srv, const char *command) {
    if (srv) {
        srv->search_scan_command_override = command;
    }
}

void cbm_mcp_server_set_search_scan_timeout_for_test(cbm_mcp_server_t *srv, uint64_t timeout_ms,
                                                     bool override_set) {
    if (srv) {
        srv->search_scan_timeout_override_ms = timeout_ms;
        srv->search_scan_timeout_override_set = override_set;
    }
}

void cbm_mcp_server_set_search_scratch_dir_for_test(cbm_mcp_server_t *srv, const char *dir) {
    if (srv) {
        srv->search_scratch_dir_override = dir;
    }
}

void cbm_mcp_read_search_overrides(const cbm_mcp_server_t *srv, cbm_mcp_search_overrides_t *out) {
    *out = (cbm_mcp_search_overrides_t){
        .output_limit = srv->search_output_limit_override,
        .timeout_ms = srv->search_scan_timeout_override_ms,
        .scan_command = srv->search_scan_command_override,
        .scratch_parent =
            srv->search_scratch_dir_override ? srv->search_scratch_dir_override : cbm_tmpdir(),
        .timeout_set = srv->search_scan_timeout_override_set,
    };
}
#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_mcp_server_set_snapshot_read_test_hook(cbm_mcp_server_t *srv,
                                                cbm_mcp_snapshot_read_test_hook_fn hook,
                                                void *context) {
    if (!srv) {
        return;
    }
    srv->snapshot_read_test_hook = hook;
    srv->snapshot_read_test_context = context;
}

bool cbm_mcp_run_snapshot_read_test_hook(cbm_mcp_server_t *srv, const char *absolute_path) {
    return !srv->snapshot_read_test_hook ||
           srv->snapshot_read_test_hook(srv->snapshot_read_test_context, absolute_path);
}

void cbm_mcp_server_set_snippet_capture_test_hook(cbm_mcp_server_t *srv,
                                                  cbm_mcp_snippet_capture_test_hook_fn hook,
                                                  void *context) {
    if (!srv) {
        return;
    }
    srv->snippet_capture_test_hook = hook;
    srv->snippet_capture_test_context = context;
}

void cbm_mcp_run_snippet_capture_test_hook(cbm_mcp_server_t *srv, const char *rel_path) {
    if (srv->snippet_capture_test_hook) {
        srv->snippet_capture_test_hook(srv->snippet_capture_test_context, rel_path);
    }
}

void cbm_mcp_server_set_project_scan_test_hook(cbm_mcp_server_t *srv,
                                               cbm_mcp_project_scan_test_hook_fn hook,
                                               void *context) {
    if (!srv) {
        return;
    }
    srv->project_scan_test_hook = hook;
    srv->project_scan_test_context = context;
}
#endif

/* ── Cache dir + project DB path helpers ───────────────────────── */

/* Returns the cache directory. Writes to buf, returns buf for convenience. */
const char *cbm_mcp_cache_dir(char *buf, size_t bufsz) {
    const char *dir = cbm_resolve_cache_dir();
    if (!dir) {
        dir = cbm_tmpdir();
    }
    snprintf(buf, bufsz, "%s", dir);
    return buf;
}

/* Returns full .db path for a project: <cache_dir>/<project>.db */
const char *cbm_mcp_project_db_path(const char *project, char *buf, size_t bufsz) {
    if (!cbm_validate_project_name(project)) {
        buf[0] = '\0';
        return buf;
    }
    char dir[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir, sizeof(dir));
    snprintf(buf, bufsz, "%s/%s.db", dir, project);
    return buf;
}

/* ── Store resolution ──────────────────────────────────────────── */

/* Read the sole INTERNAL project name from a .db file at full_path.
 * Opens the file query-mode (no create) and succeeds ONLY when the db holds
 * exactly one project row with a non-empty name — this filters ghost/empty
 * /corrupt dbs (0-byte file, missing `projects` table, or >1 row). On success
 * the internal name is copied into name_out; if out_store is non-NULL the open
 * handle is transferred to the caller (who must cbm_store_close it). On failure
 * the store is always closed. Defined below. */
static bool db_internal_project_name(const char *full_path, char *name_out, size_t name_sz,
                                     cbm_store_t **out_store);

/* #704 fallback: scan the cache dir for the db whose sole internal project name
 * equals `project`, returning an open store handle (caller owns it) or NULL.
 * Used only when <project>.db is absent or its internal name differs from the
 * passed name (drifted filename). Defined below. */
static cbm_store_t *resolve_store_fallback_scan(cbm_mcp_server_t *srv, const char *project);

static bool reserve_unique_corrupt_pending(const char *path, char *pending, size_t pending_size,
                                           char *backup, size_t backup_size) {
    static atomic_uint_fast64_t sequence = 0;
    for (unsigned int attempt = 0; attempt < 128; attempt++) {
        uint64_t token = cbm_now_ns() ^ ((uint64_t)(unsigned int)getpid() << 32) ^
                         atomic_fetch_add_explicit(&sequence, 1, memory_order_relaxed);
        int backup_written =
            snprintf(backup, backup_size, "%s.corrupt.%016llx", path, (unsigned long long)token);
        int pending_written = snprintf(pending, pending_size, "%s.corrupt.pending.%016llx", path,
                                       (unsigned long long)token);
        if (backup_written <= 0 || (size_t)backup_written >= backup_size || pending_written <= 0 ||
            (size_t)pending_written >= pending_size) {
            return false;
        }
        if (cbm_file_exists(backup)) {
            continue;
        }
#ifdef _WIN32
        wchar_t *wide = cbm_path_to_wide(pending);
        HANDLE file = wide ? CreateFileW(wide, GENERIC_READ | GENERIC_WRITE, 0, NULL, CREATE_NEW,
                                         FILE_ATTRIBUTE_NORMAL, NULL)
                           : INVALID_HANDLE_VALUE;
        DWORD create_error = file == INVALID_HANDLE_VALUE ? GetLastError() : ERROR_SUCCESS;
        free(wide);
        if (file != INVALID_HANDLE_VALUE) {
            CloseHandle(file);
            return true;
        }
        if (create_error != ERROR_FILE_EXISTS && create_error != ERROR_ALREADY_EXISTS) {
            return false;
        }
#else
        int fd = open(pending, O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd >= 0) {
            (void)close(fd);
            return true;
        }
        if (errno != EEXIST) {
            return false;
        }
#endif
    }
    return false;
}

static void discard_corrupt_pending(const char *pending) {
    if (!pending) {
        return;
    }
    (void)cbm_remove_db_sidecars(pending);
    (void)cbm_unlink(pending);
}

#ifndef _WIN32
static bool sync_parent_directory(const char *path) {
    char directory[CBM_SZ_2K];
    int written = snprintf(directory, sizeof(directory), "%s", path ? path : "");
    if (written <= 0 || (size_t)written >= sizeof(directory)) {
        return false;
    }
    char *slash = strrchr(directory, '/');
    if (!slash) {
        snprintf(directory, sizeof(directory), ".");
    } else if (slash == directory) {
        slash[1] = '\0';
    } else {
        *slash = '\0';
    }
    int fd = open(directory, O_RDONLY | O_DIRECTORY);
    if (fd < 0) {
        return false;
    }
    int rc;
    do {
        rc = fsync(fd);
    } while (rc != 0 && errno == EINTR);
    (void)close(fd);
    return rc == 0;
}
#endif

/* Publish only a fully closed SQLite snapshot, without ever replacing a prior
 * recovery file. POSIX link() and Windows MoveFileExW without REPLACE are
 * atomic no-clobber operations within the cache directory. */
static bool publish_corrupt_backup(const char *pending, const char *backup) {
#ifdef _WIN32
    wchar_t *wide_pending = cbm_path_to_wide(pending);
    wchar_t *wide_backup = cbm_path_to_wide(backup);
    bool published = wide_pending && wide_backup &&
                     MoveFileExW(wide_pending, wide_backup, MOVEFILE_WRITE_THROUGH) != 0;
    free(wide_pending);
    free(wide_backup);
    return published;
#else
    if (link(pending, backup) != 0) {
        return false;
    }
    if (!sync_parent_directory(backup)) {
        (void)cbm_unlink(backup);
        return false;
    }
    /* A crash before this cleanup merely leaves a second link to the same
     * complete snapshot; the published recovery generation is already safe. */
    (void)cbm_unlink(pending);
    (void)sync_parent_directory(backup);
    return true;
#endif
}

static bool quarantine_step_allowed(cbm_mcp_server_t *srv, const char *step) {
    return !srv || !srv->quarantine_test_hook ||
           srv->quarantine_test_hook(srv->quarantine_test_context, step);
}

/* Create one transactionally consistent, self-contained recovery snapshot
 * (SQLite backup incorporates committed WAL frames), publish it atomically,
 * and only then remove the corrupt live generation. A crash can therefore
 * leave the live DB, the completed backup, or both, but never destroys the
 * only recoverable generation. */
static bool quarantine_corrupt_store(cbm_mcp_server_t *srv, const char *project, const char *path,
                                     char *backup_out, size_t backup_out_size) {
    char backup[CBM_SZ_2K];
    char pending[CBM_SZ_2K];
    /* #1425 belt-and-braces: an empty store path would render the backup as a
     * bare relative ".corrupt.<hex>" in the process cwd. There is nothing at
     * such a path worth quarantining. */
    if (!path || !path[0]) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", "", "reason",
                      "empty store path");
        return false;
    }
    if (!reserve_unique_corrupt_pending(path, pending, sizeof(pending), backup, sizeof(backup))) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "cannot reserve unique backup");
        return false;
    }

    if (cbm_store_backup_path(path, pending) != CBM_STORE_OK ||
        cbm_store_prepare_path_for_replace(pending) != CBM_STORE_OK) {
        discard_corrupt_pending(pending);
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "cannot create self-contained recovery snapshot");
        return false;
    }

    cbm_store_t *snapshot = cbm_store_open_path_query(pending);
    if (!snapshot) {
        discard_corrupt_pending(pending);
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "recovery snapshot cannot be reopened");
        return false;
    }
    cbm_store_close(snapshot);

    if (!quarantine_step_allowed(srv, "before_snapshot_publish") ||
        !publish_corrupt_backup(pending, backup)) {
        discard_corrupt_pending(pending);
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "cannot atomically publish recovery snapshot");
        return false;
    }
    discard_corrupt_pending(pending);

    if (!quarantine_step_allowed(srv, "after_snapshot_publish")) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "backup complete; live generation retained", "backup", backup);
        return false;
    }

    if (cbm_unlink(path) != 0 && errno != ENOENT) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "backup complete; live database removal failed", "backup", backup);
        return false;
    }
    if (cbm_remove_db_sidecars(path) != 0) {
        cbm_log_error("store.auto_clean_sidecars", "project", project, "path", path, "reason",
                      "backup complete; stale sidecar cleanup deferred");
    }

    if (backup_out && backup_out_size > 0) {
        snprintf(backup_out, backup_out_size, "%s", backup);
    }
    return true;
}

cbm_store_t *cbm_mcp_resolve_store_internal(cbm_mcp_server_t *srv, const char *project,
                                            bool mutation_already_held, bool nonblocking_recovery,
                                            store_recovery_status_t *recovery_status,
                                            bool allow_autorecovery) {
    if (recovery_status) {
        *recovery_status = STORE_RECOVERY_NONE;
    }
    srv->readonly_resolve_hit_corrupt = false;
    srv->readonly_corrupt_project[0] = '\0';
    if (!project) {
        return NULL; /* project is required — no implicit fallback */
    }

    srv->store_last_used = time(NULL);

    /* Already open for this project? */
    if (srv->current_project && strcmp(srv->current_project, project) == 0 && srv->store) {
        return srv->store;
    }

    /* Close old store */
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }

    /* Open project's .db file — query-only open (no SQLITE_OPEN_CREATE) to
     * prevent ghost .db file creation for unknown/unindexed projects.
     * #1425: an invalid project name yields an empty path. SQLite opens ""
     * as an anonymous temp db, which then fails the integrity check and
     * quarantines a db that never existed — as a RELATIVE .corrupt.<hex>
     * file in the daemon's cwd. Skip the direct open entirely; the fallback
     * scan below still resolves legacy dbs whose internal name predates
     * validation. */
    char path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project, path, sizeof(path));
    srv->store = path[0] ? cbm_store_open_path_query(path) : NULL;
    if (srv->store) {
        /* Query-only resolve: classify a failed integrity check without any
         * mutation — no lease, no quarantine. A corrupt database is reported
         * and left in place for a write-side open (index_repository) to
         * quarantine and rebuild; that is what keeps the ten read-only
         * tools' readOnlyHint=true honest. A transient failure (lock, IO, or
         * the shallow check's own prepare-error-as-corrupt blind spot) is
         * answered as busy and retried by the next resolve. */
        if (!allow_autorecovery && !cbm_store_check_integrity(srv->store)) {
            cbm_store_close(srv->store);
            srv->store = NULL;
            srv->store = cbm_store_open_path_query(path);
            cbm_integrity_verdict_t verdict = srv->store
                                                  ? cbm_store_check_integrity_verdict(srv->store)
                                                  : CBM_INTEGRITY_TRANSIENT;
            if (srv->store) {
                cbm_store_close(srv->store);
                srv->store = NULL;
            }
            if (verdict == CBM_INTEGRITY_CORRUPT) {
                srv->readonly_resolve_hit_corrupt = true;
                snprintf(srv->readonly_corrupt_project, sizeof(srv->readonly_corrupt_project), "%s",
                         project);
                cbm_log_warn("store.corrupt_readonly", "project", project, "path", path, "action",
                             "left in place for a write-side rebuild");
                if (recovery_status) {
                    *recovery_status = STORE_RECOVERY_CORRUPT;
                }
            } else if (recovery_status) {
                *recovery_status = STORE_RECOVERY_BUSY;
            }
            return NULL;
        }
        /* Check DB integrity — back up (never silently delete) a corrupt DB */
        if (!cbm_store_check_integrity(srv->store)) {
            cbm_store_close(srv->store);
            srv->store = NULL;
            bool mutation_acquired = mutation_already_held;
            if (!mutation_acquired) {
                mutation_acquired = nonblocking_recovery
                                        ? cbm_mcp_project_mutation_try_begin(srv, project)
                                        : cbm_mcp_project_mutation_begin(srv, project);
            }
            if (!mutation_acquired) {
                if (nonblocking_recovery && recovery_status) {
                    *recovery_status = srv->mutation_try_begin
                                           ? STORE_RECOVERY_BUSY
                                           : STORE_RECOVERY_TRY_GUARD_UNAVAILABLE;
                }
                return NULL;
            }

            /* The lease may have waited behind a publisher. Re-open and trust
             * only the current generation, never the stale pre-wait verdict.
             * Use the verdict API here — this is the point that decides whether
             * a healthy DB gets quarantined. The plain bool check cannot tell
             * corruption from a transient SQLITE_BUSY race (#1206: concurrent
             * instances quarantining each other's DBs) and does not run
             * quick_check, so page-torn DBs with an intact projects table sail
             * through (#1037). Only a confirmed CORRUPT verdict is quarantined;
             * TRANSIENT (lock/IO) falls through and retries on next access. */
            srv->store = cbm_store_open_path_query(path);
            cbm_integrity_verdict_t verdict = srv->store
                                                  ? cbm_store_check_integrity_verdict(srv->store)
                                                  : CBM_INTEGRITY_TRANSIENT;
            bool current_valid = (verdict == CBM_INTEGRITY_OK);
            if (verdict == CBM_INTEGRITY_TRANSIENT) {
                /* The DB could not be conclusively evaluated (lock contention,
                 * busy writer, IO hiccup). Do NOT quarantine — close and let
                 * the next resolve retry. A spurious quarantine here is exactly
                 * what destroys healthy DBs under concurrent access. */
                cbm_store_close(srv->store);
                srv->store = NULL;
                if (recovery_status) {
                    *recovery_status = STORE_RECOVERY_BUSY;
                }
                if (!mutation_already_held) {
                    cbm_mcp_project_mutation_end(srv, project);
                }
                return NULL;
            }
            if (!current_valid) {
                cbm_store_close(srv->store);
                srv->store = NULL;
                char backup[CBM_SZ_2K] = {0};
                bool quarantined =
                    quarantine_corrupt_store(srv, project, path, backup, sizeof(backup));
                cbm_log_error("store.auto_clean", "project", project, "path", path, "action",
                              quarantined ? "corrupt generation quarantined"
                                          : "corrupt generation preserved",
                              "backup", quarantined ? backup : "none");
            }
            if (!mutation_already_held) {
                cbm_mcp_project_mutation_end(srv, project);
            }
            if (!srv->store) {
                return NULL;
            }
        }

        /* Verify the project actually exists in this database.
         * A .db file may exist but be empty (e.g., after delete_project on
         * Linux where unlink defers actual removal). Opening an empty/deleted
         * store without closing it leaks the SQLite connection. */
        cbm_project_t proj_verify = {0};
        if (cbm_store_get_project(srv->store, project, &proj_verify) == CBM_STORE_OK) {
            cbm_project_free_fields(&proj_verify);
            srv->owns_store = true;
            free(srv->current_project);
            srv->current_project = cbm_mcp_heap_strdup(project);
            return srv->store; /* fast path: filename == internal name */
        }
        /* #704: <project>.db exists but its INTERNAL project name differs from
         * the passed name (a copied/renamed db, or a legacy '.'-vs-'-' username
         * twin). Close it and fall through to the cache-dir scan below. */
        cbm_store_close(srv->store);
        srv->store = NULL;
    }

    /* #704 fallback: either <project>.db is absent or its internal name drifted
     * from its filename. Node rows are keyed on the INTERNAL name (== the passed
     * name, since list_projects now advertises internal names), so scan the
     * cache dir for the db whose sole internal project name equals `project` and
     * adopt it. Runs ONLY on the fallback — the common fast path is unchanged.
     * No match → NULL (a genuine typo stays not-found). */
    cbm_store_t *scanned = resolve_store_fallback_scan(srv, project);
    if (scanned) {
        srv->store = scanned;
        srv->owns_store = true;
        free(srv->current_project);
        srv->current_project = cbm_mcp_heap_strdup(project);
    }

    return srv->store;
}

cbm_store_t *cbm_mcp_resolve_store(cbm_mcp_server_t *srv, const char *project) {
    /* Query-only callers (every read tool): strictly non-mutating resolve. */
    cbm_store_t *store = cbm_mcp_resolve_store_internal(srv, project, false, false, NULL, false);
    if (store && srv->read_batch_tool) {
        (void)cbm_store_read_batch_begin(store);
    }
    return store;
}

/* Forward decl: defined below with the other cache-directory scans. */
static bool project_scan_should_stop(cbm_mcp_server_t *srv, const char *db_file);

/* Scan cache dir for .db files, writing comma-separated quoted names into out.
 * Returns the number of projects found. It opens every project database, so
 * it stops like the other cache scans once the request is cancelled and sets
 * *cancelled (#2796). srv may be NULL (no request scope). */
static int collect_db_project_names(cbm_mcp_server_t *srv, const char *dir_path, char *out,
                                    size_t out_sz, bool *cancelled) {
    int count = 0;
    int offset = 0;
    cbm_dir_t *d = cbm_opendir(dir_path);
    if (!d) {
        return 0;
    }
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        const char *n = entry->name;
        if (!cbm_is_project_index_db(n)) {
            continue;
        }
        if (project_scan_should_stop(srv, n)) {
            *cancelled = true;
            break;
        }
        /* #704: advertise the db's INTERNAL project name, not its filename, and
         * skip ghost/empty/corrupt dbs — so the hint lists names the user can
         * actually pass to resolve a store. */
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, n);
        char iname[CBM_SZ_1K];
        if (!db_internal_project_name(full_path, iname, sizeof(iname), NULL)) {
            continue;
        }
        /* Element-boundary write: only emit this name if the WHOLE element —
         * optional leading comma + "iname" — plus the NUL fits in what remains.
         * Never truncate mid-token; a partial name would corrupt the JSON array
         * (issue #235). Stop cleanly at the last name that fits: the array then
         * always holds complete names and `count` == its length. */
        size_t off = (size_t)offset;
        size_t need = strlen(iname) + 2 /* quotes */ + (count > 0 ? 1u : 0u) /* comma */;
        if (off + need + 1 > out_sz) {
            break; /* would not fit entirely — stop at this element boundary */
        }
        if (count > 0) {
            out[offset++] = ',';
        }
        int wrote = snprintf(out + offset, out_sz - (size_t)offset, "\"%s\"", iname);
        if (wrote > 0) {
            offset += wrote; /* guaranteed to fit (checked above) — no truncation */
        }
        count++;
    }
    cbm_closedir(d);
    return count;
}

/* Build a helpful error listing available projects. Caller must free() result.
 * srv may be NULL (no request scope). A cancelled request gets the bare reason:
 * a partial list would mislead, and nobody is waiting for it (#2796). */
char *cbm_mcp_build_project_list_error(cbm_mcp_server_t *srv, const char *reason) {
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));

    char projects[CBM_SZ_4K] = "";
    bool cancelled = false;
    int count = collect_db_project_names(srv, dir_path, projects, sizeof(projects), &cancelled);

    enum { ERR_BUF_SZ = 5120 };
    char buf[ERR_BUF_SZ];
    if (cancelled) {
        snprintf(buf, sizeof(buf), "{\"error\":\"%s\"}", reason);
    } else if (count > 0) {
        /* #1690: say how to pick the project, so an agent that guessed a repo
         * or folder name can recover instead of dropping the graph. */
        snprintf(buf, sizeof(buf),
                 "{\"error\":\"%s\",\"hint\":\"Use list_projects and pass the name whose "
                 "root_path contains your working directory (or that absolute directory) as "
                 "the \\\"project\\\" argument; never a repo or folder "
                 "name.\",\"available_projects\":[%s],\"count\":%d}",
                 reason, projects, count);
    } else {
        snprintf(buf, sizeof(buf),
                 "{\"error\":\"%s\",\"hint\":\"No projects indexed yet. "
                 "Call index_repository first.\"}",
                 reason);
    }
    return cbm_mcp_heap_strdup(buf);
}

/* Distinct from "unknown project": the caller omitted the project argument
 * entirely (no recognized key). Name the literal "project" key so the fix is
 * obvious (#640). Caller must free() result. */
static char *build_missing_project_error(void) {
    return cbm_mcp_heap_strdup("{\"error\":\"missing required argument: project\",\"hint\":\"Pass "
                               "the project as the \\\"project\\\" argument, e.g. "
                               "{\\\"project\\\":\\\"<name from list_projects>\\\"}. Run "
                               "list_projects to see indexed projects.\"}");
}

/* Pick the right no-store error: a NULL project means the argument was missing
 * (clearer message); a non-NULL project that didn't resolve means it's
 * unknown/unindexed (list the available ones). */
static char *build_no_store_error(cbm_mcp_server_t *srv, const char *project) {
    return project ? cbm_mcp_build_project_list_error(srv, "project not found or not indexed")
                   : build_missing_project_error();
}

/* Same contract as build_no_store_error, but when the query-only resolve
 * confirmed a corrupt database and left it in place, name that instead of a
 * misleading "project not found". */
char *cbm_mcp_build_no_store_error_checked(cbm_mcp_server_t *srv, const char *project) {
    if (srv->readonly_resolve_hit_corrupt && project &&
        strcmp(project, srv->readonly_corrupt_project) == 0) {
        return cbm_mcp_build_project_list_error(
            srv, "project store is corrupt (left untouched); run index_repository to rebuild it");
    }
    return build_no_store_error(srv, project);
}

bool cbm_mcp_project_has_adr(cbm_store_t *store, const char *project, const char *root_path) {
    if (store && project) {
        cbm_adr_t adr;
        memset(&adr, 0, sizeof(adr));
        if (cbm_store_adr_get(store, project, &adr) == CBM_STORE_OK) {
            cbm_store_adr_free(&adr);
            return true;
        }
    }

    if (!root_path) {
        return false;
    }

    char adr_path[CBM_SZ_4K];
    snprintf(adr_path, sizeof(adr_path), "%s/.codebase-memory/adr.md", root_path);
    struct stat adr_st;
    return stat(adr_path, &adr_st) == 0;
}

int cbm_mcp_project_adr_presence(cbm_store_t *store, const char *project) {
    cbm_project_t info = {0};
    if (cbm_store_get_project(store, project, &info) != CBM_STORE_OK) {
        return -1;
    }
    int presence =
        info.root_path ? (int)cbm_mcp_project_has_adr(store, project, info.root_path) : -1;
    cbm_project_free_fields(&info);
    return presence;
}

/* ── Tool handler implementations ─────────────────────────────── */

/* db_internal_project_name — see forward declaration above cbm_mcp_resolve_store. */
static bool db_internal_project_name(const char *full_path, char *name_out, size_t name_sz,
                                     cbm_store_t **out_store) {
    if (out_store) {
        *out_store = NULL;
    }
    cbm_store_t *st = cbm_store_open_path_query(full_path);
    if (!st) {
        return false; /* nonexistent / unreadable */
    }
    cbm_project_t *projs = NULL;
    int n = 0;
    bool ok = false;
    if (cbm_store_list_projects(st, &projs, &n) == CBM_STORE_OK) {
        /* Ignore internal shadow projects ("<name>::missed" miss-graph rows):
         * they share the db with the primary project and must not make it
         * unresolvable — requiring n == 1 over ALL rows made every project
         * with a miss graph vanish from list_projects and the UI (#1044). */
        int primary = -1;
        int primary_count = 0;
        for (int i = 0; i < n; i++) {
            if (projs[i].name && projs[i].name[0] && !strstr(projs[i].name, "::")) {
                primary = i;
                primary_count++;
            }
        }
        if (primary_count == 1) {
            snprintf(name_out, name_sz, "%s", projs[primary].name);
            ok = true;
        }
    }
    cbm_store_free_projects(projs, n);
    if (ok && out_store) {
        *out_store = st; /* transfer ownership to caller */
    } else {
        cbm_store_close(st);
    }
    return ok;
}

/* A cache-directory scan opens and queries every project database, so its
 * cost grows with the cache, not with the request. It is the longest
 * uninterruptible stretch of a hook request: one hook from a directory with no
 * index walks up to HA_MAX_WALKUP ancestors, each a name miss that lands in
 * resolve_store_fallback_scan, then lists the registry. Poll before each
 * database so an abandoned request returns inside the daemon's join ceiling
 * instead of forcing the fail-stop that drops every other session (#2796).
 * Returns true when the scan must stop. srv may be NULL (no request scope). */
static bool project_scan_should_stop(cbm_mcp_server_t *srv, const char *db_file) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (srv && srv->project_scan_test_hook) {
        srv->project_scan_test_hook(srv->project_scan_test_context, db_file);
    }
#else
    (void)db_file;
#endif
    return cbm_mcp_request_cancelled(srv);
}

/* resolve_store_fallback_scan — see forward declaration above cbm_mcp_resolve_store. */
static cbm_store_t *resolve_store_fallback_scan(cbm_mcp_server_t *srv, const char *project) {
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));
    cbm_dir_t *d = cbm_opendir(dir_path);
    if (!d) {
        return NULL;
    }
    cbm_store_t *found = NULL;
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        const char *n = entry->name;
        if (!cbm_is_project_index_db(n)) {
            continue;
        }
        if (project_scan_should_stop(srv, n)) {
            break; /* cancelled: not-found is the answer the caller discards */
        }
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, n);
        char iname[CBM_SZ_1K];
        cbm_store_t *st = NULL;
        if (db_internal_project_name(full_path, iname, sizeof(iname), &st)) {
            if (strcmp(iname, project) == 0) {
                found = st; /* adopt — caller takes ownership */
                break;
            }
            cbm_store_close(st);
        }
    }
    cbm_closedir(d);
    return found;
}

void cbm_mcp_project_record_clear(mcp_project_record_t *record) {
    if (!record) {
        return;
    }
    free(record->name);
    free(record->root_path);
    free(record->db_file);
    free(record->branch);
    memset(record, 0, sizeof(*record));
}

static cbm_mcp_project_identity_reader_fn project_identity_reader;
static cbm_mcp_project_stats_reader_fn project_stats_reader;
static cbm_mcp_project_metadata_reader_fn project_metadata_reader;

void cbm_mcp_set_project_readers(cbm_mcp_project_identity_reader_fn identity,
                                 cbm_mcp_project_stats_reader_fn stats,
                                 cbm_mcp_project_metadata_reader_fn metadata) {
    project_identity_reader = identity;
    project_stats_reader = stats;
    project_metadata_reader = metadata;
}

void cbm_mcp_read_project_stats(cbm_store_t *store, const char *project, int *nodes, int *edges) {
    if (project_stats_reader) {
        project_stats_reader(store, project, nodes, edges);
    } else {
        *nodes = cbm_store_count_nodes(store, project);
        *edges = cbm_store_count_edges(store, project);
    }
}

static void copy_project_metadata(void *context, const char *root_path, const char *indexed_at) {
    cbm_project_t *project = context;
    project->root_path = cbm_mcp_heap_strdup(root_path);
    project->indexed_at = cbm_mcp_heap_strdup(indexed_at);
}

bool cbm_mcp_read_project_metadata(cbm_store_t *store, const char *project, cbm_project_t *out) {
    if (project_metadata_reader) {
        return project_metadata_reader(store, project, copy_project_metadata, out);
    }
    return cbm_store_get_project(store, project, out) == CBM_STORE_OK;
}

static int copy_project_identity(void *context, const char *name, const char *root_path) {
    mcp_project_record_t *record = context;
    record->name = cbm_mcp_heap_strdup(name);
    record->root_path = cbm_mcp_heap_strdup(root_path);
    return record->name && record->root_path ? PROJECT_RECORD_OK : PROJECT_RECORD_OOM;
}

static project_record_status_t read_project_identity(const char *full_path,
                                                     mcp_project_record_t *record) {
    if (project_identity_reader) {
        cbm_store_t *store = cbm_store_open_path_query(full_path);
        if (!store) {
            return PROJECT_RECORD_SKIP;
        }
        int status = project_identity_reader(store, CBM_SZ_1K, copy_project_identity, record);
        cbm_store_close(store);
        return (project_record_status_t)status;
    }

    char project_name[CBM_SZ_1K];
    cbm_store_t *pstore = NULL;
    if (!db_internal_project_name(full_path, project_name, sizeof(project_name), &pstore)) {
        return PROJECT_RECORD_SKIP;
    }
    record->name = cbm_mcp_heap_strdup(project_name);
    cbm_project_t proj = {0};
    if (cbm_store_get_project(pstore, project_name, &proj) == CBM_STORE_OK) {
        /* Transfer the entire root path. It is used for sorting, output, and
         * branch lookup, where a fixed-size buffer could truncate it. */
        record->root_path = (char *)proj.root_path;
        proj.root_path = NULL;
        cbm_project_free_fields(&proj);
    } else {
        record->root_path = cbm_mcp_heap_strdup("");
    }
    cbm_store_close(pstore);
    return record->name && record->root_path ? PROJECT_RECORD_OK : PROJECT_RECORD_OOM;
}

/* Open a .db file briefly and collect sortable identity only. Counts and Git
 * context are populated after paging so a 50-row response does not repeat
 * heavyweight work for every database in the cache. */
project_record_status_t cbm_mcp_read_project_record_identity(const char *dir_path, const char *name,
                                                             int64_t size_bytes,
                                                             mcp_project_record_t *record) {
    memset(record, 0, sizeof(*record));

    char full_path[CBM_SZ_2K];
    snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, name);

    /* #704: key on the db's INTERNAL project name, not its filename. Node/edge
     * rows are tagged with the internal name, so a drifted filename (copied or
     * renamed db, legacy '.'-vs-'-' username twin) would otherwise report 0
     * nodes/edges and be unresolvable. Skip ghost/empty/corrupt dbs entirely so
     * they don't appear as resolvable projects. */
    project_record_status_t status = read_project_identity(full_path, record);
    if (status != PROJECT_RECORD_OK) {
        cbm_mcp_project_record_clear(record);
        return status;
    }
    record->db_file = cbm_mcp_heap_strdup(name);
    record->size_bytes = size_bytes;
    if (!record->db_file) {
        cbm_mcp_project_record_clear(record);
        return PROJECT_RECORD_OOM;
    }
    return PROJECT_RECORD_OK;
}

static bool populate_project_record(const char *dir_path, bool include_stats,
                                    mcp_project_record_t *record) {
    if (record->populated) {
        record->populated = true;
        return true;
    }
    if (include_stats) {
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, record->db_file);
        cbm_store_t *pstore = cbm_store_open_path_query(full_path);
        if (!pstore) {
            return false;
        }
        cbm_mcp_read_project_stats(pstore, record->name, &record->nodes, &record->edges);
        cbm_store_close(pstore);
    }
    /* Listing stays lean: only the branch (the one git fact that
     * disambiguates same-repo projects). The 12-field git block — mostly
     * null for non-git roots — cost ~10KB across a full cache and is one
     * index_status call away for the project you actually care about. */
    if (record->root_path[0]) {
        bool is_git = false;
        char branch[CBM_GIT_BRANCH_MAX];
        (void)cbm_git_branch_resolve(record->root_path, &is_git, branch, sizeof(branch));
        if (is_git && branch[0]) {
            record->branch = cbm_mcp_heap_strdup(branch);
            if (!record->branch) {
                return false;
            }
        }
    }
    record->populated = true;
    return true;
}

void cbm_mcp_render_project_table(cbm_sb_t *sb, const cbm_mcp_project_record_t *records,
                                   int page_count, bool metadata_only, bool include_stats) {
    /* Stable union schema: branch is an explicit empty marker instead of
     * changing each object's shape and forcing the generic tree emitter
     * to repeat every key. Values and row order remain direct/copyable. */
    const char *metadata_cols[] = {"name", "root_path"};
    const char *identity_cols[] = {"name", "root_path", "branch"};
    const char *stats_cols[] = {"name", "root_path", "branch", "nodes", "edges", "size_bytes"};
    const char *const *cols = metadata_only   ? metadata_cols
                              : include_stats ? stats_cols
                                              : identity_cols;
    int column_count = metadata_only ? 2 : include_stats ? 6 : 3;
    size_t cell_count = (size_t)page_count * (size_t)column_count;
    const char **cells = cell_count > 0 && cell_count <= SIZE_MAX / sizeof(*cells)
                             ? malloc(cell_count * sizeof(*cells))
                             : NULL;
    char (*numbers)[32] = include_stats && page_count > 0
                              ? malloc((size_t)page_count * 3U * sizeof(*numbers))
                              : NULL;
    if (cells && (!include_stats || numbers)) {
        for (int row = 0; row < page_count; row++) {
            const mcp_project_record_t *record = &records[row];
            size_t base = (size_t)row * (size_t)column_count;
            cells[base] = record->name;
            cells[base + 1U] = record->root_path;
            if (!metadata_only) {
                cells[base + 2U] = record->branch ? record->branch : "";
            }
            if (include_stats) {
                size_t number_base = (size_t)row * 3U;
                snprintf(numbers[number_base], sizeof(numbers[number_base]), "%d",
                         record->nodes);
                snprintf(numbers[number_base + 1U], sizeof(numbers[number_base + 1U]), "%d",
                         record->edges);
                snprintf(numbers[number_base + 2U], sizeof(numbers[number_base + 2U]), "%lld",
                         (long long)record->size_bytes);
                cells[base + 3U] = numbers[number_base];
                cells[base + 4U] = numbers[number_base + 1U];
                cells[base + 5U] = numbers[number_base + 2U];
            }
        }
        const bool string_cols[] = {true, true, true, false, false, false};
        const bool prefix_cols[] = {false, true, false, false, false, false};
        cbm_tree_table_rows_profiled(sb, "projects", page_count, cols, column_count, cells,
                                     string_cols, prefix_cols);
    } else {
        cbm_tree_table_header(sb, "projects", page_count, cols, column_count);
        for (int i = 0; i < page_count; i++) {
            cbm_tree_row_begin(sb);
            cbm_tree_cell_str(sb, records[i].name, true);
            cbm_tree_cell_str(sb, records[i].root_path, false);
            if (!metadata_only) {
                cbm_tree_cell_str(sb, records[i].branch ? records[i].branch : "", false);
            }
            if (include_stats) {
                cbm_tree_cell_int(sb, records[i].nodes, false);
                cbm_tree_cell_int(sb, records[i].edges, false);
                cbm_tree_cell_int(sb, (long long)records[i].size_bytes, false);
            }
            cbm_tree_row_end(sb);
        }
    }
    free(numbers);
    free(cells);
}

/* Rust owns the list request and its page. This handle keeps native directory,
 * path, and database operations behind the platform abstraction. */
struct cbm_mcp_project_catalog {
    char path[CBM_SZ_1K];
    cbm_dir_t *dir;
    cbm_mcp_server_t *server;
};

cbm_mcp_project_catalog_t *cbm_mcp_project_catalog_open(cbm_mcp_server_t *server,
                                                        char **error) {
    cbm_mcp_project_catalog_t *catalog = malloc(sizeof(*catalog));
    if (!catalog) {
        *error = cbm_mcp_text_result("out of memory while listing projects", true);
        return NULL;
    }

    cbm_mcp_cache_dir(catalog->path, sizeof(catalog->path));
    catalog->dir = cbm_opendir(catalog->path);
    if (!catalog->dir) {
        char msg[CBM_SZ_1K];
        snprintf(msg, sizeof(msg),
                 "{\"error\":\"cannot read cache directory: %s\",\"hint\":"
                 "\"Check directory permissions or run index_repository first.\"}",
                 catalog->path);
        *error = cbm_mcp_text_result(msg, true);
        free(catalog);
        return NULL;
    }
    catalog->server = server;
    *error = NULL;
    return catalog;
}

cbm_mcp_project_catalog_result_t cbm_mcp_project_catalog_next(
    cbm_mcp_project_catalog_t *catalog, cbm_mcp_project_record_t *record) {
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(catalog->dir)) != NULL) {
        const char *name = entry->name;
        if (!cbm_is_project_index_db(name)) {
            continue;
        }
        if (project_scan_should_stop(catalog->server, name)) {
            return CBM_MCP_CATALOG_CANCELLED;
        }
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", catalog->path, name);
        int64_t size = cbm_file_size(full_path);
        if (size < 0) {
            continue;
        }
        project_record_status_t status =
            cbm_mcp_read_project_record_identity(catalog->path, name, size, record);
        if (status == PROJECT_RECORD_OOM) {
            return CBM_MCP_CATALOG_FAILED;
        }
        if (status == PROJECT_RECORD_OK) {
            return CBM_MCP_CATALOG_RECORD;
        }
    }
    cbm_closedir(catalog->dir);
    catalog->dir = NULL;
    return CBM_MCP_CATALOG_END;
}

cbm_mcp_project_catalog_result_t cbm_mcp_project_catalog_hydrate(
    cbm_mcp_project_catalog_t *catalog, cbm_mcp_project_record_t *record, bool include_stats) {
    if (cbm_mcp_request_cancelled(catalog->server)) {
        return CBM_MCP_CATALOG_CANCELLED;
    }
    return populate_project_record(catalog->path, include_stats, record)
               ? CBM_MCP_CATALOG_RECORD
               : CBM_MCP_CATALOG_FAILED;
}

void cbm_mcp_project_catalog_release_record(cbm_mcp_project_record_t *record) {
    cbm_mcp_project_record_clear(record);
}

void cbm_mcp_project_catalog_close(cbm_mcp_project_catalog_t *catalog) {
    if (catalog->dir) {
        cbm_closedir(catalog->dir);
    }
    free(catalog);
}

/* cbm_mcp_verify_project_indexed — returns a heap-allocated error JSON string when the
 * named project has not been indexed yet, or NULL when the project exists.
 * cbm_mcp_resolve_store uses cbm_store_open_path_query (no SQLITE_OPEN_CREATE), so
 * store is NULL for missing .db files (REQUIRE_STORE fires first). This
 * function catches the remaining case: a .db file exists but has no indexed
 * nodes (e.g., an empty or half-initialised project).
 * Callers that receive a non-NULL return value must free(project) themselves
 * before returning the error string. */
char *cbm_mcp_verify_project_indexed(cbm_store_t *store, const char *project) {
    cbm_project_t proj_check = {0};
    if (cbm_store_get_project(store, project, &proj_check) != CBM_STORE_OK) {
        char *err = cbm_mcp_build_project_list_error(
            NULL, "project not indexed — run index_repository first");
        char *res = cbm_mcp_text_result(err, true);
        free(err);
        return res;
    }
    cbm_project_free_fields(&proj_check);
    return NULL;
}

char *cbm_mcp_resolve_project_arg(const char *args_json) {
    return cbm_mcp_get_project_arg(args_json);
}

cbm_store_t *cbm_mcp_resolve_read_store(cbm_mcp_server_t *srv, const char *project, char **error) {
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    if (!store) {
        char *detail = cbm_mcp_build_project_list_error(srv, "project not found or not indexed");
        *error = cbm_mcp_text_result(detail, true);
        free(detail);
        return NULL;
    }
    *error = cbm_mcp_verify_project_indexed(store, project);
    return *error ? NULL : store;
}

cbm_store_t *cbm_mcp_resolve_tool_store(cbm_mcp_server_t *srv, const char *project, char **error) {
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    if (!store) {
        char *detail = cbm_mcp_build_no_store_error_checked(srv, project);
        *error = cbm_mcp_text_result(detail, true);
        free(detail);
        return NULL;
    }
    *error = cbm_mcp_verify_project_indexed(store, project);
    return *error ? NULL : store;
}

cbm_architecture_jobs_t *cbm_mcp_architecture_jobs(cbm_mcp_server_t *srv) {
    return srv->architecture_jobs;
}

bool cbm_mcp_read_request_cancelled(void *context) {
    return cbm_mcp_request_cancelled(context);
}

/* compare_graphs deliberately bypasses cbm_mcp_resolve_store(): it needs two
 * independently-owned request-scoped read handles, while cbm_mcp_resolve_store caches
 * one handle on the server. Direct-name lookup stays the fast path; the
 * existing internal-name fallback preserves legacy renamed databases. */
cbm_store_t *cbm_mcp_open_project_store(cbm_mcp_server_t *srv, const char *project) {
    char path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project, path, sizeof(path));
    cbm_store_t *store = path[0] ? cbm_store_open_path_query(path) : NULL;
    if (store) {
        cbm_project_t row = {0};
        if (cbm_store_get_project(store, project, &row) == CBM_STORE_OK) {
            cbm_project_free_fields(&row);
            return store;
        }
        cbm_store_close(store);
    }
    return resolve_store_fallback_scan(srv, project);
}

/* ── Helper: read lines [start, end] from a file ─────────────── */

char *cbm_mcp_read_file_lines(const char *path, int start, int end) {
    FILE *fp = cbm_fopen(path, "r");
    if (!fp) {
        return NULL;
    }

    /* Whole line spans per memchr instead of one locked fgetc and one append
     * per byte: search_code's full mode reads the source of every result, and
     * the byte loop was half of a 500-result page. Same text-mode stream, so
     * Windows CRLF translation is unchanged. */
    enum { READ_FILE_LINES_CHUNK = 16384 };
    cbm_sb_t selected;
    cbm_sb_init(&selected);
    int lineno = 1;
    char chunk[READ_FILE_LINES_CHUNK];
    bool done = false;
    size_t got;
    while (!done && (got = fread(chunk, 1, sizeof(chunk), fp)) > 0) {
        size_t pos = 0;
        while (pos < got) {
            const char *newline = memchr(chunk + pos, '\n', got - pos);
            size_t span_end = newline ? (size_t)(newline - chunk) + SKIP_ONE : got;
            if (lineno >= start && lineno <= end) {
                cbm_sb_append_n(&selected, chunk + pos, span_end - pos);
            }
            pos = span_end;
            if (newline) {
                if (lineno >= end) {
                    done = true;
                    break;
                }
                lineno++;
            }
        }
    }

    (void)fclose(fp);
    char *result = cbm_sb_finish(&selected);
    if (result && result[0] == '\0') {
        free(result);
        return NULL;
    }
    return result;
}

/* ── Helper: get project root_path from store ─────────────────── */

char *cbm_mcp_project_root_from_store(cbm_store_t *store, const char *project) {
    if (!store || !project) {
        return NULL;
    }
    cbm_project_t proj = {0};
    if (cbm_store_get_project(store, project, &proj) != CBM_STORE_OK) {
        return NULL;
    }
    char *root = cbm_mcp_heap_strdup(proj.root_path);
    safe_str_free(&proj.name);
    safe_str_free(&proj.indexed_at);
    safe_str_free(&proj.root_path);
    return root;
}

char *cbm_mcp_get_project_root(cbm_mcp_server_t *srv, const char *project) {
    return cbm_mcp_project_root_from_store(cbm_mcp_resolve_store(srv, project), project);
}

/* Drop the cached store so the next query reopens whatever the worker wrote (each
 * worker is a fresh process that deletes + recreates the .db). NULL-safe: the
 * background watcher path (main.c) has no MCP server / cached store — the child
 * writes the DB and the parent only needs the return code, so there is nothing
 * to invalidate. */
void cbm_mcp_invalidate_cached_store(cbm_mcp_server_t *srv) {
    if (!srv) {
        return;
    }
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }
    free(srv->current_project);
    srv->current_project = NULL;
}

/* Resolve an absolute path from root_path + file_path, verify containment,
 * and read source lines. Sets *out_abs_path (caller frees). Returns source
 * string (caller frees) or NULL if path is invalid/unreadable. */
/* True only when abs_path, after realpath/_fullpath resolution (which collapses
 * `..` and resolves symlinks/junctions), stays within root_path. This is the
 * single containment guard every MCP file-read sink must pass before reading a
 * file into a tool response: both the snippet path (resolve_snippet_source) and
 * the search path (attach_result_source) route through it, so a result whose
 * indexed path escapes the project root — via a `..` segment, or a symlink /
 * Windows junction picked up during discovery — is never read back out. */
/* Canonicalize `path` (resolve symlinks/junctions and `..`) into `out`
 * (>= CBM_SZ_4K bytes); returns true on success. Isolating the per-OS resolver
 * keeps cbm_path_within_root's control flow unconditional: the previous `#ifdef`
 * opened the `if (...) {` brace in one branch and a different one in the other,
 * sharing a single close brace — legal C, but it splits the function's braces
 * across preprocessor branches, which defeats source-level tooling that parses
 * without the preprocessor (and left this function unindexed in the graph). */
static bool resolve_canonical_path(const char *path, char *out, size_t out_sz) {
    /* cbm_canonical_path: realpath on POSIX; an opened handle plus
     * GetFinalPathNameByHandleW on Windows.  The old bare _fullpath was ANSI
     * (CJK-locale corruption, #973), accepted nonexistent paths, and lexical
     * expansion alone did not resolve junctions for containment checks. */
    if (!cbm_canonical_path(path, out, out_sz)) {
        return false;
    }
#ifdef _WIN32
    cbm_normalize_path_sep(out);
#endif
    return true;
}

static bool canonical_path_has_root(const char *root_path, const char *candidate_path) {
#ifdef _WIN32
    wchar_t *wide_root = cbm_utf8_to_wide(root_path);
    wchar_t *wide_candidate = cbm_utf8_to_wide(candidate_path);
    bool contained = false;
    if (wide_root && wide_candidate) {
        size_t root_len = wcslen(wide_root);
        size_t candidate_len = wcslen(wide_candidate);
        bool prefix_equal = root_len <= candidate_len && root_len <= INT_MAX &&
                            CompareStringOrdinal(wide_candidate, (int)root_len, wide_root,
                                                 (int)root_len, TRUE) == CSTR_EQUAL;
        bool root_ends_separator =
            root_len > 0 && (wide_root[root_len - 1] == L'/' || wide_root[root_len - 1] == L'\\');
        bool boundary = root_ends_separator || root_len == candidate_len ||
                        (root_len < candidate_len &&
                         (wide_candidate[root_len] == L'/' || wide_candidate[root_len] == L'\\'));
        contained = prefix_equal && boundary;
    }
    free(wide_root);
    free(wide_candidate);
    return contained;
#else
    size_t root_len = strlen(root_path);
    size_t candidate_len = strlen(candidate_path);
    bool prefix_equal =
        root_len <= candidate_len && strncmp(candidate_path, root_path, root_len) == 0;
    bool root_ends_separator = root_len > 0 && root_path[root_len - 1] == '/';
    bool boundary = root_ends_separator || root_len == candidate_len ||
                    (root_len < candidate_len && candidate_path[root_len] == '/');
    return prefix_equal && boundary;
#endif
}

bool cbm_path_within_root(const char *root_path, const char *abs_path) {
    if (!root_path || !abs_path) {
        return false;
    }
    char real_root[CBM_SZ_4K];
    char real_file[CBM_SZ_4K];
    if (resolve_canonical_path(root_path, real_root, sizeof(real_root)) &&
        resolve_canonical_path(abs_path, real_file, sizeof(real_file))) {
        if (canonical_path_has_root(real_root, real_file)) {
            return true;
        }
    }
    return false;
}

enum { ROOT_CONTAINMENT_INSIDE = 1, ROOT_CONTAINMENT_OUTSIDE = 2 };

void cbm_mcp_root_containment_init(root_containment_t *containment, const char *root_path) {
    containment->verdicts = NULL;
    containment->resolved = root_path && resolve_canonical_path(root_path, containment->canonical,
                                                                sizeof(containment->canonical));
}

static void root_containment_free_key(const char *key, void *value, void *userdata) {
    (void)value;
    (void)userdata;
    cbm_free(CBM_MEM_CLASS_OTHER, (void *)key);
}

void cbm_mcp_root_containment_free(root_containment_t *containment) {
    if (containment->verdicts) {
        cbm_ht_foreach(containment->verdicts, root_containment_free_key, NULL);
        cbm_ht_free(containment->verdicts);
        containment->verdicts = NULL;
    }
}

bool cbm_mcp_root_containment_check(root_containment_t *containment, const char *abs_path) {
    if (!containment->resolved || !abs_path) {
        return false;
    }
    void *cached = containment->verdicts ? cbm_ht_get(containment->verdicts, abs_path) : NULL;
    if (cached) {
        return (uintptr_t)cached == ROOT_CONTAINMENT_INSIDE;
    }
    char real_file[CBM_SZ_4K];
    bool inside = resolve_canonical_path(abs_path, real_file, sizeof(real_file)) &&
                  canonical_path_has_root(containment->canonical, real_file);
    if (!containment->verdicts) {
        containment->verdicts = cbm_ht_create(0);
    }
    char *key = containment->verdicts ? cbm_mem_strdup(CBM_MEM_CLASS_OTHER, abs_path) : NULL;
    if (key) {
        (void)cbm_ht_set(
            containment->verdicts, key,
            (void *)(uintptr_t)(inside ? ROOT_CONTAINMENT_INSIDE : ROOT_CONTAINMENT_OUTSIDE));
    }
    return inside;
}

/* #1690: a path-shaped `project` names a directory; the installed guidance tells
 * agents to pass their working directory. Turning it into the path-DERIVED name
 * alone missed a checkout indexed under an explicit name and every directory
 * below an indexed root, so the agent got "project not found" and dropped the
 * graph. Keep the derived name when an index exists under it (the unchanged
 * fast path); otherwise adopt the indexed project whose stored root_path owns
 * the directory. The deepest owning root wins. Two projects owning that root
 * are ambiguous and keep the derived name, so the not-found error lists every
 * project instead of a guess. Takes ownership of `derived`; returns a heap name. */
static char *resolve_path_owner(const char *path, char *derived) {
    char db_path[CBM_SZ_1K];
    cbm_mcp_project_db_path(derived, db_path, sizeof(db_path));
    if (db_path[0] && cbm_file_exists(db_path)) {
        return derived;
    }
    char real_path[CBM_SZ_4K];
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));
    cbm_dir_t *d =
        resolve_canonical_path(path, real_path, sizeof(real_path)) ? cbm_opendir(dir_path) : NULL;
    if (!d) {
        return derived;
    }
    char *owner = NULL;
    size_t owner_depth = 0;
    bool ambiguous = false;
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        mcp_project_record_t record = {0};
        if (!cbm_is_project_index_db(entry->name) ||
            cbm_mcp_read_project_record_identity(dir_path, entry->name, 0, &record) !=
                PROJECT_RECORD_OK) {
            continue;
        }
        char real_root[CBM_SZ_4K];
        if (record.root_path[0] &&
            resolve_canonical_path(record.root_path, real_root, sizeof(real_root)) &&
            canonical_path_has_root(real_root, real_path)) {
            size_t depth = strlen(real_root);
            if (depth > owner_depth) {
                safe_free(owner);
                owner = record.name;
                record.name = NULL;
                owner_depth = depth;
                ambiguous = false;
            } else if (depth == owner_depth) {
                ambiguous = true;
            }
        }
        cbm_mcp_project_record_clear(&record);
    }
    cbm_closedir(d);
    if (!owner || ambiguous) {
        safe_free(owner);
        return derived;
    }
    cbm_log_info("mcp.project_path_resolved", "path", real_path, "resolved", owner);
    safe_free(derived);
    return owner;
}

/* Keep in sync with TreeBuffer in file_outline/request.rs and Node and Candidate
 * in snippet_window/response/native.rs. */
#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_sb_t) == 32 && _Alignof(cbm_sb_t) == 8 &&
                   offsetof(cbm_sb_t, buf) == 0 && offsetof(cbm_sb_t, len) == 8 &&
                   offsetof(cbm_sb_t, cap) == 16 && offsetof(cbm_sb_t, oom) == 24,
               "Rust file-outline buffer layout");
_Static_assert(sizeof(cbm_node_t) == 64 && _Alignof(cbm_node_t) == 8 &&
                   offsetof(cbm_node_t, id) == 0 && offsetof(cbm_node_t, project) == 8 &&
                   offsetof(cbm_node_t, label) == 16 && offsetof(cbm_node_t, name) == 24 &&
                   offsetof(cbm_node_t, qualified_name) == 32 &&
                   offsetof(cbm_node_t, file_path) == 40 &&
                   offsetof(cbm_node_t, start_line) == 48 && offsetof(cbm_node_t, end_line) == 52 &&
                   offsetof(cbm_node_t, properties_json) == 56,
               "Rust file-outline node layout");
_Static_assert(sizeof(cbm_mcp_snippet_candidate_t) == 48 &&
                   _Alignof(cbm_mcp_snippet_candidate_t) == 8 &&
                   offsetof(cbm_mcp_snippet_candidate_t, node) == 0 &&
                   offsetof(cbm_mcp_snippet_candidate_t, probability) == 8 &&
                   offsetof(cbm_mcp_snippet_candidate_t, kind) == 16 &&
                   offsetof(cbm_mcp_snippet_candidate_t, position) == 24 &&
                   offsetof(cbm_mcp_snippet_candidate_t, shared_terms) == 32 &&
                   offsetof(cbm_mcp_snippet_candidate_t, name_tokens) == 36 &&
                   offsetof(cbm_mcp_snippet_candidate_t, has_shared_terms) == 40 &&
                   offsetof(cbm_mcp_snippet_candidate_t, has_name_tokens) == 41,
               "Rust file-outline candidate layout");
/* Keep in sync with compare_graphs.rs and architecture/native.rs. */
_Static_assert(sizeof(cbm_graph_node_identity_t) == 24 &&
                   sizeof(cbm_graph_edge_identity_t) == 64 &&
                   offsetof(cbm_graph_edge_identity_t, type) == 48 &&
                   sizeof(cbm_graph_compare_project_t) == 176 &&
                   offsetof(cbm_graph_compare_project_t, node_count) == 160 &&
                   sizeof(cbm_graph_compare_result_t) == 384 &&
                   offsetof(cbm_graph_compare_result_t, nodes_added_total) == 352,
               "Rust compare_graphs layout");
_Static_assert(sizeof(cbm_label_count_t) == 32 && sizeof(cbm_type_count_t) == 32 &&
                   sizeof(cbm_schema_info_t) == 96 &&
                   offsetof(cbm_schema_info_t, rel_patterns) == 32,
               "Rust get_architecture schema layout");
_Static_assert(sizeof(cbm_language_count_t) == 16 && sizeof(cbm_package_summary_t) == 24 &&
                   sizeof(cbm_entry_point_t) == 24 && sizeof(cbm_route_info_t) == 24 &&
                   sizeof(cbm_hotspot_t) == 24 && sizeof(cbm_cross_pkg_boundary_t) == 24 &&
                   sizeof(cbm_package_layer_t) == 24 && sizeof(cbm_cluster_info_t) == 80 &&
                   offsetof(cbm_cluster_info_t, cohesion) == 24 &&
                   sizeof(cbm_file_tree_entry_t) == 24 &&
                   sizeof(cbm_architecture_info_t) == 120 &&
                   offsetof(cbm_architecture_info_t, language_count) == 80 &&
                   offsetof(cbm_architecture_info_t, file_tree_count) == 116,
               "Rust get_architecture layout");
/* Keep in sync with graph_queries/{native,query,schema}.rs. */
_Static_assert(sizeof(cbm_search_params_t) == 120 &&
                   offsetof(cbm_search_params_t, min_degree) == 56 &&
                   offsetof(cbm_search_params_t, exclude_entry_points) == 72 &&
                   offsetof(cbm_search_params_t, kind) == 104 &&
                   sizeof(cbm_search_result_t) == 88 &&
                   offsetof(cbm_search_result_t, in_degree) == 64 &&
                   sizeof(cbm_search_output_t) == 16 &&
                   offsetof(cbm_search_output_t, total) == 12 && sizeof(cbm_node_hop_t) == 72 &&
                   sizeof(cbm_traverse_result_t) == 96 &&
                   offsetof(cbm_traverse_result_t, visited) == 64 &&
                   sizeof(cbm_vector_result_t) == 48 && offsetof(cbm_vector_result_t, score) == 40,
               "Rust search_graph layout");
_Static_assert(sizeof(cbm_cypher_result_t) == 48 && offsetof(cbm_cypher_result_t, truncated) == 28 &&
                   offsetof(cbm_cypher_result_t, error) == 32 && sizeof(cbm_cypher_budget_t) == 24 &&
                   sizeof(cbm_mcp_cypher_cell_t) == 16 && sizeof(cbm_mcp_cypher_sink_t) == 32 &&
                   sizeof(cbm_mcp_graph_schema_options_t) == 12,
               "Rust query_graph layout");
#endif

/* ── Tool dispatch ────────────────────────────────────────────── */

static char *dispatch_tool(cbm_mcp_server_t *srv, const char *tool_name, const char *args_json) {
    if (!tool_name) {
        return cbm_mcp_text_result("missing tool name", true);
    }
    if (srv && !mcp_tool_allowed(srv->tool_profile, tool_name)) {
        char message[CBM_SZ_256];
        snprintf(message, sizeof(message), "tool '%s' is not available in the %s tool profile",
                 tool_name, mcp_tool_profile_name(srv->tool_profile));
        return cbm_mcp_text_result(message, true);
    }

    if (strcmp(tool_name, "list_projects") == 0) {
        cbm_log_debug("list_projects.dispatch", "implementation", "rust");
        return cbm_rust_mcp_list_projects(srv, args_json);
    }
    if (strcmp(tool_name, "get_graph_schema") == 0) {
        return cbm_rust_mcp_get_graph_schema(srv, args_json);
    }
    if (strcmp(tool_name, "compare_graphs") == 0) {
        return cbm_rust_mcp_compare_graphs(srv, args_json);
    }
    if (strcmp(tool_name, "search_graph") == 0) {
        return cbm_rust_mcp_search_graph(srv, args_json);
    }
    if (strcmp(tool_name, "query_graph") == 0) {
        return cbm_rust_mcp_query_graph(srv, args_json);
    }
    if (strcmp(tool_name, "index_status") == 0) {
        return cbm_rust_mcp_index_status(srv, args_json);
    }
    if (strcmp(tool_name, "check_index_coverage") == 0) {
        return cbm_rust_mcp_check_index_coverage(srv, args_json);
    }
    if (strcmp(tool_name, "delete_project") == 0) {
        return cbm_rust_mcp_delete_project(srv, args_json);
    }
    if (strcmp(tool_name, "trace_path") == 0 || strcmp(tool_name, "trace_call_path") == 0) {
        return cbm_rust_mcp_trace_path(srv, args_json);
    }
    if (strcmp(tool_name, "get_architecture") == 0) {
        return cbm_rust_mcp_get_architecture(srv, args_json);
    }

    /* Pipeline-dependent tools */
    if (strcmp(tool_name, "index_repository") == 0) {
        return cbm_rust_mcp_index_repository(srv, args_json);
    }
    if (strcmp(tool_name, "get_code_snippet") == 0) {
        return cbm_rust_mcp_get_code_snippet(srv, args_json);
    }
    if (strcmp(tool_name, "get_file_outline") == 0) {
        return cbm_rust_mcp_get_file_outline(srv, args_json);
    }
    if (strcmp(tool_name, "search_code") == 0) {
        return cbm_rust_mcp_search_code(srv, args_json);
    }
    if (strcmp(tool_name, "detect_changes") == 0) {
        return cbm_rust_mcp_detect_changes(srv, args_json);
    }
    if (strcmp(tool_name, "manage_adr") == 0) {
        return cbm_rust_mcp_manage_adr(srv, args_json);
    }
    if (strcmp(tool_name, "ingest_traces") == 0) {
        return cbm_rust_mcp_ingest_traces(srv, args_json);
    }
    char msg[CBM_SZ_256];
    snprintf(msg, sizeof(msg), "unknown tool: %s", tool_name);
    return cbm_mcp_text_result(msg, true);
}

/* Read tools whose work is store reads from start to end run them in one store
 * read batch (cbm_store_read_batch_begin). Left out: tools that write, open
 * their own transaction or read scope (detect_changes), or hold the store
 * across a long scan or a git subprocess (search_code, index_status). */
static bool mcp_tool_reads_in_batch(const char *tool_name) {
    static const char *const batched[] = {
        "query_graph",      "trace_path",           "trace_call_path",  "search_graph",
        "get_architecture", "get_graph_schema",     "get_code_snippet", "get_file_outline",
        "compare_graphs",   "check_index_coverage",
    };
    for (size_t i = 0; tool_name && i < sizeof(batched) / sizeof(batched[0]); i++) {
        if (strcmp(tool_name, batched[i]) == 0) {
            return true;
        }
    }
    return false;
}

/* File-backed query stores are request-scoped. Keeping one open between MCP
 * calls pins an old database generation after another process atomically
 * replaces the project DB. On Windows it can also prevent that replacement
 * entirely. Embedded/in-memory stores have no path and retain their existing
 * process lifetime. */
static void release_request_store(cbm_mcp_server_t *srv) {
    if (!srv || !srv->owns_store || !srv->store || !cbm_store_db_path(srv->store)) {
        return;
    }
    cbm_store_close(srv->store);
    srv->store = NULL;
    free(srv->current_project);
    srv->current_project = NULL;
    /* The close above frees a connection's worth of page cache. Ask the
     * allocator to hand those pages back now, which keeps a long-lived daemon
     * flat across thousands of request-scoped stores (#581). This only became
     * meaningful once the Windows interposer made the pages mimalloc's: an
     * earlier attempt aimed at the CRT heap instead and could not release
     * them. POSIX already purges on free, so this is a no-op there. */
    cbm_mem_collect();
}

char *cbm_mcp_handle_tool(cbm_mcp_server_t *srv, const char *tool_name, const char *args_json) {
    /* Phase marks bracket the WHOLE request with no unlabelled gap, so growth
     * cannot hide between them (CBM_MEM_PHASES=1; see foundation/mem.h). The
     * "idle" label owns everything outside a request, which is what makes a
     * request-path retainer distinguishable from background growth. */
    cbm_mem_phase_mark("request.scope_begin");
    bool request_scope = !srv || cbm_mcp_server_request_scope_begin(srv);
    if (!request_scope) {
        release_request_store(srv);
        cbm_mem_phase_mark("idle");
        return cbm_mcp_text_result("request cancellation scope unavailable", true);
    }
    cbm_mem_phase_mark("request.dispatch_tool");
    if (srv) {
        srv->read_batch_tool = mcp_tool_reads_in_batch(tool_name);
    }
    char *result = dispatch_tool(srv, tool_name, args_json);
    if (srv) {
        /* An embedded store outlives the request: end its batch here. */
        srv->read_batch_tool = false;
        cbm_store_read_batch_end(srv->store);
    }
    cbm_mem_phase_mark("request.scope_end");
    if (srv) {
        cbm_mcp_server_request_scope_end(srv);
    }
    cbm_mem_phase_mark("request.release_store");
    release_request_store(srv);
    /* Adjacency layers nobody used for a while go now: the next request is
     * the daemon's clock, so no timer thread is needed (store/graph_mem.h). */
    cbm_graph_mem_evict_expired();
    cbm_mem_phase_mark("idle");
    /* One census per completed request, so growth can be attributed to a POOL
     * rather than inferred from a process total (#581). Emitted after the
     * request store is released, which is the point where a well-behaved
     * request has given everything back. */
    cbm_mem_census_log("mcp.request");
    return result;
}

/* ── Session detection + auto-index ────────────────────────────── */

/* Detect session root from CWD (fallback: single indexed project from DB). */
static void detect_session(cbm_mcp_server_t *srv) {
    if (srv->session_detected) {
        return;
    }
    srv->session_detected = true;

    /* 1. Try CWD */
    char cwd[CBM_SZ_1K];
    if (getcwd(cwd, sizeof(cwd)) != NULL) {
        const char *home = cbm_get_home_dir();
        /* Skip useless roots: / and $HOME */
        if (strcmp(cwd, "/") != 0 && (home == NULL || strcmp(cwd, home) != 0)) {
            snprintf(srv->session_root, sizeof(srv->session_root), "%s", cwd);
            cbm_log_info("session.root.cwd", "path", cwd);
        }
    }

    /* Derive project name from path — must match cbm_project_name_from_path
     * used by the pipeline, otherwise session queries look for a .db file
     * that doesn't match the indexed project name. */
    if (srv->session_root[0]) {
        char *pname = cbm_project_name_from_path(srv->session_root);
        if (pname) {
            snprintf(srv->session_project, sizeof(srv->session_project), "%s", pname);
            free(pname);
        }
    }
}

/* auto_watch config: gates background watcher registration (default on).
 * Multi-project users can contain a session to its own project with
 * `config set auto_watch false`. */
static bool auto_watch_enabled(cbm_mcp_server_t *srv) {
    if (!srv->config) {
        return true; /* default on */
    }
    return cbm_config_get_bool(srv->config, CBM_CONFIG_AUTO_WATCH, true);
}

/* ignore_worktrees config: gates automatic indexing of LINKED git worktrees
 * (default off, so existing setups keep indexing them). Users who create many
 * short-lived worktrees can stop each throwaway checkout from registering a
 * new permanent project with `config set ignore_worktrees true`. */
bool cbm_mcp_ignore_worktrees_enabled(const cbm_mcp_server_t *srv) {
    if (!srv || !srv->config) {
        return false; /* default off */
    }
    return cbm_config_get_bool(srv->config, CBM_CONFIG_IGNORE_WORKTREES, false);
}

/* The same key for a caller whose server may have no store: the stand-alone
 * lifecycle hook builds one with cbm_mcp_server_new(NULL), and the daemon lends
 * its session server, which this must not modify. A server with a store answers
 * from it. Otherwise the runtime store is opened only to read this key, and only
 * when it exists: a missing store leaves every key at its default, so this read
 * never creates one. */
bool cbm_mcp_ignore_worktrees_runtime_enabled(const cbm_mcp_server_t *srv) {
    if (srv && srv->config) {
        return cbm_mcp_ignore_worktrees_enabled(srv);
    }
    const char *store_dir = cbm_resolve_cache_dir();
    if (!store_dir) {
        return false;
    }
    char store_path[CBM_SZ_4K];
    int written = snprintf(store_path, sizeof(store_path), "%s/" CBM_CONFIG_DB_FILENAME, store_dir);
    cbm_path_info_t info;
    if (written < 0 || (size_t)written >= sizeof(store_path) ||
        cbm_path_info_utf8(store_path, &info) != CBM_PATH_INFO_OK || !info.is_regular) {
        return false;
    }
    cbm_config_t *config = cbm_config_open(store_dir);
    bool enabled = config && cbm_config_get_bool(config, CBM_CONFIG_IGNORE_WORKTREES, false);
    cbm_config_close(config);
    return enabled;
}

/* Register the session project with the background watcher for ongoing
 * change detection — unless auto_watch is disabled. */
static void register_watcher_if_enabled(cbm_mcp_server_t *srv) {
    if (!srv->watcher || srv->session_project[0] == '\0' || srv->session_root[0] == '\0') {
        return;
    }
    if (!auto_watch_enabled(srv)) {
        cbm_log_info("watcher.register.skipped", "reason", "auto_watch_off", "project",
                     srv->session_project);
        return;
    }
    cbm_watcher_watch(srv->watcher, srv->session_project, srv->session_root);
}

/* Background auto-index thread function */
/* Extraction builds a THREAD-LOCAL node-type bitset cache (cbm_kind_in_set).
 * Every worker thread that runs extraction must free that cache before it exits,
 * or the calloc'd bitsets are orphaned when the thread's TLS is torn down and
 * LeakSanitizer reports them at process exit. Parallel workers do this in
 * pass_parallel.c; the in-process (sequential) auto-index runs extraction on
 * THIS short-lived thread, so it must free its own cache too. Declared extern
 * (not via internal/cbm/helpers.h) to avoid pulling the extraction layer's
 * header into the MCP TU — the same pattern test_main.c uses for teardown. */
extern void cbm_kind_in_set_free_cache(void);

static void *autoindex_thread(void *arg) {
    cbm_mcp_server_t *srv = (cbm_mcp_server_t *)arg;

    cbm_log_info("autoindex.start", "project", srv->session_project, "path", srv->session_root);

    /* #832: use the supervised worker subprocess. Indexing the whole session in
     * this long-lived server thread ratchets RSS (mimalloc v3 does not reclaim the
     * pages worker threads abandon at exit); running it in a child that exits hands
     * 100% of that memory back to the OS every cycle. In a marked host this is a
     * safety boundary: preparation/start failure stops the operation. */
    if (cbm_index_supervisor_should_wrap()) {
        char *resp = cbm_mcp_index_run_supervised_path_for_server(srv, srv->session_root);
        if (resp) {
            free(resp);
            cbm_log_info("autoindex.done", "project", srv->session_project, "mode", "supervised");
            /* Register with watcher for ongoing change detection — gated on
             * auto_watch (#849), same as the in-process branch below. A bare
             * `if (srv->watcher)` would register even when the user set
             * `config set auto_watch false`, since srv->watcher is always set. */
            register_watcher_if_enabled(srv);
            return NULL;
        }
        cbm_log_error("autoindex.supervision_failed", "project", srv->session_project, "action",
                      "fail_closed");
        return NULL;
    }

    cbm_pipeline_t *p = cbm_pipeline_new(srv->session_root, NULL, CBM_MODE_FULL);
    if (!p) {
        cbm_log_warn("autoindex.err", "msg", "pipeline_create_failed");
        return NULL;
    }
    cbm_mcp_index_doc_candidates_apply(p, cbm_mcp_index_doc_candidates_choice(srv, NULL));
    cbm_pipeline_set_background(p,
                                cbm_mcp_project_has_committed_index(cbm_pipeline_project_name(p)));

    /* Block until any concurrent pipeline finishes */
    cbm_pipeline_lock();
    int rc = cbm_pipeline_run(p);
    cbm_pipeline_unlock();

    cbm_pipeline_free(p);
    cbm_kind_in_set_free_cache(); /* free THIS thread's extraction bitset cache (see above) */
    cbm_mem_collect();            /* return mimalloc pages to OS after indexing (in-process only) */

    if (rc == 0) {
        cbm_log_info("autoindex.done", "project", srv->session_project);
        register_watcher_if_enabled(srv);
    } else {
        cbm_log_warn("autoindex.err", "msg", "pipeline_run_failed");
    }
    return NULL;
}

bool cbm_mcp_auto_index_within_file_limit(const char *root_path, int file_limit,
                                          int *file_count_out) {
    if (file_count_out) {
        *file_count_out = -1;
    }
    if (!root_path || !root_path[0] || file_limit < 0) {
        return false;
    }
    enum { AUTO_INDEX_COUNT_TIMEOUT_MS = 5000 };
    cbm_discover_opts_t options = {
        .mode = CBM_MODE_FULL,
        .ignore_file = NULL,
        .max_file_size = 0,
    };
    int count = -1;
    cbm_discover_status_t status = cbm_discover_count_bounded(
        root_path, &options, file_limit, cbm_now_ms() + AUTO_INDEX_COUNT_TIMEOUT_MS, &count);
    if (file_count_out) {
        *file_count_out = status == CBM_DISCOVER_LIMIT_EXCEEDED
                              ? (file_limit < INT_MAX ? file_limit + 1 : INT_MAX)
                              : count;
    }
    return status == CBM_DISCOVER_OK;
}

/* Start auto-indexing if configured and project not yet indexed. */
static void maybe_auto_index(cbm_mcp_server_t *srv) {
    if (srv->session_root[0] == '\0') {
        return; /* no session root detected */
    }

    /* Automatic work must honor the same shared workspace boundary as the
     * explicit index_repository worker. Do this before the existing-DB watcher
     * branch and before bounded discovery, so a refused session root begins no
     * automatic observation or indexing. An exact sensitive-root grant remains
     * the shared policy's authenticated override. */
    const char *allowed_root =
        srv->allowed_root_policy_set ? srv->allowed_root : getenv("CBM_ALLOWED_ROOT");
    char boundary_err[CBM_SZ_1K];
    if (!cbm_workspace_root_allowed(srv->session_root, cbm_workspace_home_dir(),
                                    cbm_workspace_cache_dir(), allowed_root, boundary_err,
                                    sizeof(boundary_err))) {
        cbm_log_warn("autoindex.skip", "reason", "workspace_boundary", "detail", boundary_err);
        return;
    }

    /* Check if project already has a DB */
    const char *home = cbm_get_home_dir();
    if (home) {
        char db_check[CBM_SZ_1K];
        snprintf(db_check, sizeof(db_check), "%s/%s.db", cbm_resolve_cache_dir(),
                 srv->session_project);
        if (cbm_file_size(db_check) >= 0) {
            /* Already indexed → register watcher for change detection */
            cbm_log_info("autoindex.skip", "reason", "already_indexed", "project",
                         srv->session_project);
            register_watcher_if_enabled(srv);
            return;
        }
    }

    /* Check auto_index config */
    bool auto_index = false;
    int file_limit = CBM_MCP_DEFAULT_AUTO_INDEX_LIMIT;
    if (srv->config) {
        auto_index = cbm_config_get_bool(srv->config, CBM_CONFIG_AUTO_INDEX, false);
        file_limit = cbm_config_get_int(srv->config, CBM_CONFIG_AUTO_INDEX_LIMIT,
                                        CBM_MCP_DEFAULT_AUTO_INDEX_LIMIT);
    }

    if (!auto_index) {
        cbm_log_info("autoindex.skip", "reason", "disabled", "hint",
                     "run: mori config set auto_index true");
        return;
    }

    if (cbm_mcp_ignore_worktrees_enabled(srv) && cbm_git_is_linked_worktree(srv->session_root)) {
        cbm_log_info("autoindex.skip", "reason", "linked_worktree", "project",
                     srv->session_project);
        return;
    }

    /* Quick tracked-file count check to avoid OOM on massive repos. */
    int file_count = -1;
#ifdef CBM_ENABLE_TEST_SEAMS
    if (srv->auto_index_count_test_hook) {
        srv->auto_index_count_test_hook(srv->auto_index_count_test_context);
    }
#endif
    if (!cbm_mcp_auto_index_within_file_limit(srv->session_root, file_limit, &file_count)) {
        char files[32];
        char limit[32];
        (void)snprintf(files, sizeof(files), "%d", file_count);
        (void)snprintf(limit, sizeof(limit), "%d", file_limit);
        char root_disp[CBM_SZ_1K];
        (void)snprintf(root_disp, sizeof(root_disp), "%s", srv->session_root);
        cbm_normalize_path_sep(
            root_disp); /* forward-slash paths in diagnostics (Windows \\ -> /) */
        cbm_log_warn("autoindex.skip", "reason",
                     file_count >= 0 ? "too_many_files" : "unsafe_or_unavailable_path", "files",
                     files, "limit", limit, "root", root_disp);
        return;
    }

    /* Launch auto-index in background */
    if (cbm_thread_create(&srv->autoindex_tid, 0, autoindex_thread, srv) == 0) {
        srv->autoindex_active = true;
    }
}

/* ── Server request handler ───────────────────────────────────── */

bool cbm_mcp_jsonrpc_response_prepend_notice(char **response_io, const char *notice) {
    if (!response_io || !*response_io || !notice || !notice[0]) {
        return false;
    }
    yyjson_doc *document = yyjson_read(*response_io, strlen(*response_io), 0);
    if (!document) {
        return false;
    }
    yyjson_mut_doc *mutable_document = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root =
        mutable_document ? yyjson_val_mut_copy(mutable_document, yyjson_doc_get_root(document))
                         : NULL;
    yyjson_doc_free(document);
    if (!mutable_document || !root) {
        yyjson_mut_doc_free(mutable_document);
        return false;
    }
    yyjson_mut_doc_set_root(mutable_document, root);
    yyjson_mut_val *result = yyjson_mut_is_obj(root) ? yyjson_mut_obj_get(root, "result") : NULL;
    yyjson_mut_val *content =
        result && yyjson_mut_is_obj(result) ? yyjson_mut_obj_get(result, "content") : NULL;
    yyjson_mut_val *item =
        content && yyjson_mut_is_arr(content) ? yyjson_mut_obj(mutable_document) : NULL;
    bool added = item && yyjson_mut_obj_add_str(mutable_document, item, "type", "text") &&
                 yyjson_mut_obj_add_str(mutable_document, item, "text", notice) &&
                 yyjson_mut_arr_prepend(content, item);
    if (!added) {
        yyjson_mut_doc_free(mutable_document);
        return false;
    }
    /* The response was already normalized at its JSON-RPC boundary; preserve
     * those strings while adding the valid UTF-8 notice. */
    char *replacement = yyjson_mut_write(mutable_document, 0, NULL);
    yyjson_mut_doc_free(mutable_document);
    if (!replacement) {
        return false;
    }
    free(*response_io);
    *response_io = replacement;
    return true;
}

static long long mcp_elapsed_us(struct timespec start, struct timespec end) {
    return ((long long)(end.tv_sec - start.tv_sec) * MCP_S_TO_US) +
           ((long long)(end.tv_nsec - start.tv_nsec) / MCP_MS_TO_US);
}

typedef struct {
    cbm_mcp_server_t *srv;
    cbm_jsonrpc_request_t req;
    struct timespec started_at;
    char *result_json;
    char *error_json;
    char *tool_name;
    long long tool_handler_us;
    bool is_error;
    bool cancelled;
    bool timed_out;
} mcp_request_context_t;

static void mcp_request_initialize(mcp_request_context_t *ctx) {
    cbm_mcp_server_t *srv = ctx->srv;
    ctx->result_json = cbm_mcp_initialize_response_for_profile(ctx->req.params_raw, srv->tool_profile);
    detect_session(srv);
    if (srv->background_tasks && srv->tool_profile == CBM_MCP_TOOL_PROFILE_ALL) {
        maybe_auto_index(srv);
    }
}

static void mcp_request_ping(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_heap_strdup("{}");
}

static void mcp_request_resources_list(mcp_request_context_t *ctx) {
    /* Clients probe even when capabilities omit resources. An empty list
     * avoids treating -32601 as a failed connection (#958). */
    ctx->result_json = cbm_mcp_heap_strdup("{\"resources\":[]}");
}

static void mcp_request_resource_templates_list(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_heap_strdup("{\"resourceTemplates\":[]}");
}

static void mcp_request_prompts_list(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_prompts_list();
}

static void mcp_request_prompts_get(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_prompt_get(ctx->req.params_raw, &ctx->error_json);
}

static void mcp_request_tools_list(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_tools_list_page(ctx->srv->tool_profile, ctx->req.params_raw);
}

static void mcp_request_tools_call(mcp_request_context_t *ctx) {
    cbm_mcp_server_t *srv = ctx->srv;
    char *tool_args;
    mcp_decode_tool_call(ctx->req.params_raw, &ctx->tool_name, &tool_args);
    srv->active_request_id = ctx->req.id;
    free(srv->active_request_id_str);
    srv->active_request_id_str = ctx->req.id_str ? cbm_mcp_heap_strdup(ctx->req.id_str) : NULL;

    struct timespec t0;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t0);
    ctx->result_json = cbm_mcp_handle_tool(srv, ctx->tool_name, tool_args);
    srv->active_request_id = CBM_NOT_FOUND;
    free(srv->active_request_id_str);
    srv->active_request_id_str = NULL;
    struct timespec t1;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t1);
    ctx->is_error = ctx->result_json && strstr(ctx->result_json, "\"isError\":true") != NULL;
    cbm_diag_record_query(mcp_elapsed_us(t0, t1), ctx->is_error);
    ctx->tool_handler_us = mcp_elapsed_us(ctx->started_at, t1);
    ctx->cancelled = cbm_mcp_request_cancelled(srv);
    ctx->timed_out = ctx->result_json &&
                     strstr(ctx->result_json, "\"code\":\"request_timeout\"") != NULL;
    free(tool_args);
}

static void mcp_request_cancel_notification(mcp_request_context_t *ctx) {
    cbm_mcp_server_t *srv = ctx->srv;
    if (cbm_mcp_cancel_request_matches(ctx->req.params_raw, srv->active_request_id,
                                       srv->active_request_id_str) &&
        cbm_mcp_server_cancel_active(srv)) {
        cbm_log_info("mcp.cancelled", "match", "true");
    }
}

static void mcp_request_start_timer(mcp_request_context_t *ctx) {
    cbm_clock_gettime(CLOCK_MONOTONIC, &ctx->started_at);
}

static void mcp_request_trace_dispatch(mcp_request_context_t *ctx) {
    cbm_log_debug("mcp.dispatch", "backend", "rust", "method", ctx->req.method ? ctx->req.method : "",
                  "has_id", ctx->req.has_id ? "true" : "false");
}

static char *mcp_request_finish(mcp_request_context_t *ctx, const char *protocol_error_json,
                                bool unexpected_method) {
    cbm_jsonrpc_response_t resp = {
        .id = ctx->req.id,
        .id_str = ctx->req.id_str,
        .result_json = ctx->result_json,
        .error_json = protocol_error_json ? protocol_error_json : ctx->error_json,
    };
    struct timespec serialize_t0;
    cbm_clock_gettime(CLOCK_MONOTONIC, &serialize_t0);
    char *out = cbm_jsonrpc_format_response(&resp);
    struct timespec serialize_t1;
    cbm_clock_gettime(CLOCK_MONOTONIC, &serialize_t1);
    long long serialization_us = mcp_elapsed_us(serialize_t0, serialize_t1);
    long long duration_us = mcp_elapsed_us(ctx->started_at, serialize_t1);
    long long handler_us = ctx->tool_name ? ctx->tool_handler_us
                                         : mcp_elapsed_us(ctx->started_at, serialize_t0);
    bool is_error = ctx->is_error || ctx->error_json || unexpected_method ||
                    (!protocol_error_json && !out);
    cbm_log_mcp_request(ctx->req.method, ctx->tool_name, is_error, duration_us, handler_us,
                        serialization_us, ctx->cancelled, ctx->timed_out);
    free(ctx->tool_name);
    free(ctx->result_json);
    free(ctx->error_json);
    return out;
}

/* Mirrors RequestOps in mcp_dispatch/methods.rs. Rust controls when the
 * request is admitted, dispatched, serialized, and released. These callbacks
 * retain C ownership of the codec and the native allocator. */
typedef struct {
    int (*parse)(const char *, cbm_jsonrpc_request_t *);
    bool (*begin_scope)(cbm_mcp_server_t *);
    void (*start_timer)(mcp_request_context_t *);
    void (*trace_dispatch)(mcp_request_context_t *);
    char *(*finish)(mcp_request_context_t *, const char *, bool);
    void (*end_scope)(cbm_mcp_server_t *);
    void (*free_parsed)(cbm_jsonrpc_request_t *);
    char *(*format_error)(int64_t, int, const char *);
    void (*initialize)(mcp_request_context_t *);
    void (*ping)(mcp_request_context_t *);
    void (*resources_list)(mcp_request_context_t *);
    void (*resource_templates_list)(mcp_request_context_t *);
    void (*prompts_list)(mcp_request_context_t *);
    void (*prompts_get)(mcp_request_context_t *);
    void (*tools_list)(mcp_request_context_t *);
    void (*tools_call)(mcp_request_context_t *);
    void (*cancel_notification)(mcp_request_context_t *);
} mcp_request_ops_t;

extern void cbm_rust_mcp_handle_request(const char *line, cbm_mcp_server_t *srv,
                                        cbm_jsonrpc_request_t *request, mcp_request_context_t *ctx,
                                        const mcp_request_ops_t *ops, char **out);

char *cbm_mcp_server_handle(cbm_mcp_server_t *srv, const char *line) {
    static const mcp_request_ops_t ops = {
        .parse = cbm_jsonrpc_parse,
        .begin_scope = cbm_mcp_server_request_scope_begin,
        .start_timer = mcp_request_start_timer,
        .trace_dispatch = mcp_request_trace_dispatch,
        .finish = mcp_request_finish,
        .end_scope = cbm_mcp_server_request_scope_end,
        .free_parsed = cbm_jsonrpc_request_free,
        .format_error = cbm_jsonrpc_format_error,
        .initialize = mcp_request_initialize,
        .ping = mcp_request_ping,
        .resources_list = mcp_request_resources_list,
        .resource_templates_list = mcp_request_resource_templates_list,
        .prompts_list = mcp_request_prompts_list,
        .prompts_get = mcp_request_prompts_get,
        .tools_list = mcp_request_tools_list,
        .tools_call = mcp_request_tools_call,
        .cancel_notification = mcp_request_cancel_notification,
    };
    mcp_request_context_t ctx = {.srv = srv};
    char *out = NULL;
    cbm_rust_mcp_handle_request(line, srv, &ctx.req, &ctx, &ops, &out);
    return out;
}

/* Read through one newline without ever growing the buffer beyond max_bytes.
 * Returns 1 for a line (including a final unterminated line), 0 for clean EOF,
 * and -1 for I/O, allocation, or size failure. */
static int read_bounded_line(FILE *in, char **line, size_t *cap, size_t max_bytes,
                             size_t *out_len) {
    if (!in || !line || !cap || !out_len || max_bytes == 0) {
        return CBM_NOT_FOUND;
    }

    size_t len = 0;
    for (;;) {
        int ch = fgetc(in);
        if (ch == EOF) {
            if (ferror(in)) {
                return CBM_NOT_FOUND;
            }
            if (len == 0) {
                return 0;
            }
            break;
        }
        if (len >= max_bytes) {
            return CBM_NOT_FOUND;
        }

        size_t needed = len + 2; /* byte plus trailing NUL */
        if (*cap < needed) {
            size_t limit_cap = max_bytes + 1;
            size_t new_cap = *cap ? *cap : (limit_cap < 256 ? limit_cap : 256);
            while (new_cap < needed && new_cap < max_bytes + 1) {
                size_t doubled = new_cap * 2;
                new_cap = doubled > limit_cap ? limit_cap : doubled;
            }
            if (new_cap < needed) {
                return CBM_NOT_FOUND;
            }
            char *grown = realloc(*line, new_cap);
            if (!grown) {
                return CBM_NOT_FOUND;
            }
            /* Zero the tail: every byte of the buffer is then defined in any
             * caller's model (parse_content_length reads up to one byte past
             * the matched prefix), and a future over-read degrades to reading
             * NULs instead of undefined memory. One memset per growth step. */
            memset(grown + len, 0, new_cap - len);
            *line = grown;
            *cap = new_cap;
        }

        (*line)[len++] = (char)ch;
        if (ch == '\n') {
            break;
        }
    }

    (*line)[len] = '\0';
    *out_len = len;
    return SKIP_ONE;
}

static bool parse_content_length(const char *line, size_t *out) {
    if (!line || !out || strncmp(line, "Content-Length:", SLEN("Content-Length:")) != 0) {
        return false;
    }

    const char *cursor = line + MCP_CONTENT_PREFIX;
    while (*cursor == ' ' || *cursor == '\t') {
        cursor++;
    }
    if (!isdigit((unsigned char)*cursor)) {
        return false;
    }

    errno = 0;
    char *end = NULL;
    unsigned long long parsed = strtoull(cursor, &end, CBM_DECIMAL_BASE);
    if (errno == ERANGE || end == cursor) {
        return false;
    }
    while (*end == ' ' || *end == '\t') {
        end++;
    }
    if (*end != '\0' || parsed == 0 || parsed > MCP_MAX_MESSAGE_SIZE) {
        return false;
    }
    *out = (size_t)parsed;
    return true;
}

int cbm_mcp_read_message(FILE *in, char **message, bool *content_length_framed) {
    if (!in || !message || !content_length_framed) {
        return CBM_NOT_FOUND;
    }
    *message = NULL;
    *content_length_framed = false;

    char *line = NULL;
    size_t cap = 0;
    for (;;) {
        size_t line_read = 0;
        int line_status = read_bounded_line(in, &line, &cap, MCP_MAX_MESSAGE_SIZE, &line_read);
        if (line_status <= 0) {
            free(line);
            return line_status;
        }
        if (memchr(line, '\0', line_read) != NULL) {
            free(line);
            return CBM_NOT_FOUND;
        }

        size_t len = line_read;
        while (len > 0 && (line[len - SKIP_ONE] == '\n' || line[len - SKIP_ONE] == '\r')) {
            line[--len] = '\0';
        }
        if (len == 0) {
            continue;
        }

        if (strncmp(line, "Content-Length:", SLEN("Content-Length:")) != 0) {
            *message = line;
            return SKIP_ONE;
        }

        size_t content_len = 0;
        if (line_read > MCP_MAX_HEADER_SIZE || !parse_content_length(line, &content_len)) {
            free(line);
            return CBM_NOT_FOUND;
        }

        bool found_separator = false;
        size_t header_bytes = line_read;
        for (;;) {
            if (header_bytes >= MCP_MAX_HEADER_SIZE) {
                free(line);
                return CBM_NOT_FOUND;
            }
            size_t header_read = 0;
            int header_status = read_bounded_line(in, &line, &cap,
                                                  MCP_MAX_HEADER_SIZE - header_bytes, &header_read);
            if (header_status <= 0) {
                break;
            }
            if (memchr(line, '\0', header_read) != NULL) {
                free(line);
                return CBM_NOT_FOUND;
            }
            header_bytes += header_read;
            size_t header_len = header_read;
            while (header_len > 0 &&
                   (line[header_len - SKIP_ONE] == '\n' || line[header_len - SKIP_ONE] == '\r')) {
                line[--header_len] = '\0';
            }
            if (header_len == 0) {
                found_separator = true;
                break;
            }
        }
        if (!found_separator) {
            free(line);
            return CBM_NOT_FOUND;
        }
        free(line);

        char *body = malloc(content_len + SKIP_ONE);
        if (!body) {
            return CBM_NOT_FOUND;
        }
        size_t total = 0;
        while (total < content_len) {
            size_t nread = fread(body + total, SKIP_ONE, content_len - total, in);
            if (nread == 0) {
                free(body);
                return CBM_NOT_FOUND;
            }
            total += nread;
        }
        if (memchr(body, '\0', content_len) != NULL) {
            free(body);
            return CBM_NOT_FOUND;
        }
        body[content_len] = '\0';
        *message = body;
        *content_length_framed = true;
        return SKIP_ONE;
    }
}

#ifndef _WIN32
/* Unix 3-phase poll: non-blocking fd check, FILE* buffer peek, blocking poll.
 * Returns: 1 = data ready, 0 = timeout (evicted idle stores), -1 = error/EOF. */
static int poll_for_input_unix(cbm_mcp_server_t *srv, int fd, FILE *in) {
    struct pollfd pfd = {.fd = fd, .events = POLLIN};
    int pr = poll(&pfd, SKIP_ONE, 0); /* Phase 1: non-blocking */

    if (pr < 0) {
        return CBM_NOT_FOUND;
    }
    if (pr > 0) {
        return SKIP_ONE;
    }

    /* Phase 2: peek FILE* buffer */
    int saved_flags = fcntl(fd, F_GETFL);
    if (saved_flags < 0) {
        /* fcntl failed — fall through to a short blocking poll (see the Phase-3
         * note below on why the interval is bounded, not the full idle timeout) */
        pr = poll(&pfd, SKIP_ONE, MCP_TIMEOUT_MS);
        if (pr < 0) {
            return CBM_NOT_FOUND;
        }
        if (pr == 0) {
            cbm_mcp_server_evict_idle(srv, STORE_IDLE_TIMEOUT_S);
            return 0;
        }
        return SKIP_ONE;
    }

    (void)fcntl(fd, F_SETFL, saved_flags | O_NONBLOCK);
    int c = fgetc(in);
    (void)fcntl(fd, F_SETFL, saved_flags);

    if (c == EOF) {
        if (feof(in)) {
            return CBM_NOT_FOUND; /* true EOF */
        }
        clearerr(in);
        /* Phase 3: blocking poll, bounded to a SHORT interval (not the full idle
         * timeout). macOS poll()/select() do NOT report POLLIN/POLLHUP when a
         * FIFO's last writer closes — only read() returns 0 there (verified). A
         * 60s poll would therefore leave the server blocked up to a full idle
         * timeout after stdin EOF (a client that closes the pipe would appear to
         * hang). Waking every MCP_TIMEOUT_MS lets the Phase-2 read() above detect
         * the EOF within ~1s. Idle-store eviction (threshold STORE_IDLE_TIMEOUT_S)
         * is idempotent, so checking it on each short tick is harmless. */
        pr = poll(&pfd, SKIP_ONE, MCP_TIMEOUT_MS);
        if (pr < 0) {
            return CBM_NOT_FOUND;
        }
        if (pr == 0) {
            cbm_mcp_server_evict_idle(srv, STORE_IDLE_TIMEOUT_S);
            return 0;
        }
        return SKIP_ONE;
    }

    (void)ungetc(c, in);
    return SKIP_ONE;
}
#endif

/* ── Event loop ───────────────────────────────────────────────── */

int cbm_mcp_server_run(cbm_mcp_server_t *srv, FILE *in, FILE *out) {
    int fd = cbm_fileno(in);

#ifdef _WIN32
    /* Ensure stdio is in binary mode to prevent CRLF translation from corrupting
     * Content-Length byte counts and causing fread() to hang. */
    _setmode(cbm_fileno(in), _O_BINARY);
    _setmode(cbm_fileno(out), _O_BINARY);
#endif

    for (;;) {
        /* Poll with idle timeout so we can evict unused stores between requests.
         *
         * IMPORTANT: poll() operates on the raw fd, but getline() reads from a
         * buffered FILE*. When a client sends multiple messages in rapid
         * succession, the first getline() call may drain ALL kernel data into
         * libc's internal FILE* buffer. Subsequent poll() calls then see an
         * empty kernel fd and block for STORE_IDLE_TIMEOUT_S seconds even
         * though the next messages are already in the FILE* buffer.
         *
         * Fix (Unix): use a three-phase approach —
         *   Phase 1: non-blocking poll (timeout=0) to check the kernel fd.
         *   Phase 2: if Phase 1 returns 0, peek the FILE* buffer via fgetc/
         *            ungetc to detect data buffered by a prior getline() call.
         *            The fd is temporarily set O_NONBLOCK so fgetc() returns
         *            immediately (EAGAIN → EOF + ferror) instead of blocking
         *            when the FILE* buffer is empty, which would otherwise
         *            bypass the Phase 3 idle eviction timeout.
         *   Phase 3: only if both phases confirm no data, do blocking poll. */
#ifdef _WIN32
        /* Windows: WaitForSingleObject on stdin handle */
        HANDLE hStdin = (HANDLE)_get_osfhandle(fd);
        DWORD wr = WaitForSingleObject(hStdin, STORE_IDLE_TIMEOUT_S * MCP_TIMEOUT_MS);
        if (wr == WAIT_FAILED) {
            break;
        }
        if (wr == WAIT_TIMEOUT) {
            cbm_mcp_server_evict_idle(srv, STORE_IDLE_TIMEOUT_S);
            continue;
        }
#else
        int pr = poll_for_input_unix(srv, fd, in);
        if (pr < 0) {
            break;
        }
        if (pr == 0) {
            continue; /* timeout — idle stores evicted */
        }
#endif

        char *message = NULL;
        bool content_length_framed = false;
        if (cbm_mcp_read_message(in, &message, &content_length_framed) <= 0) {
            break;
        }

        char *resp = cbm_mcp_server_handle(srv, message);
        free(message);
        if (resp) {
            if (content_length_framed) {
                size_t response_len = strlen(resp);
                (void)fprintf(out, "Content-Length: %zu\r\n\r\n%s", response_len, resp);
            } else {
                (void)fprintf(out, "%s\n", resp);
            }
            (void)fflush(out);
            free(resp);
        }
    }

    return 0;
}

/* ── cbm_parse_file_uri ──────────────────────────────────────── */

bool cbm_parse_file_uri(const char *uri, char *out_path, int out_size) {
    if (!uri || !out_path || out_size <= 0) {
        if (out_path && out_size > 0) {
            out_path[0] = '\0';
        }
        return false;
    }

    /* Must start with file:// */
    if (strncmp(uri, "file://", SLEN("file://")) != 0) {
        out_path[0] = '\0';
        return false;
    }

    const char *path = uri + MCP_URI_PREFIX;

    /* On Windows, file:///C:/path → /C:/path. Strip leading / before drive letter. */
    if (path[0] == '/' && path[SKIP_ONE] &&
        ((path[SKIP_ONE] >= 'A' && path[SKIP_ONE] <= 'Z') ||
         (path[SKIP_ONE] >= 'a' && path[SKIP_ONE] <= 'z')) &&
        path[PAIR_LEN] == ':') {
        path++; /* skip the leading / */
    }

    snprintf(out_path, out_size, "%s", path);
    return true;
}
