/* http_handlers_atlas.c: Graph views for the UI: tree, symbol, trace, flows, impact. */
#include "ui/http_server_internal.h"
#include "ui/atlas.h"
#include "ui/http_query.h"
#include "foundation/json_writer.h"
#include "foundation/mem_core.h"

#include <sqlite3/sqlite3.h>
#include <yyjson/yyjson.h>

#include <stdlib.h>
#include <string.h>

/* GET /api/tree?project=X&path=src/foo — Modules aggregates. */
void handle_atlas_tree(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char path[512] = {0};
    cbm_ui_http_query_param(req->query, "path", path, (int)sizeof(path));
    char *json = cbm_atlas_tree_json(store, project, path);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"tree computation failed\"}");
}

/* GET /api/symbol?project=X&id=N (or &qn=...) — the symbol bundle. */
void handle_atlas_symbol(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char id_str[32] = {0};
    char qn[1024] = {0};
    char limit_str[16] = {0};
    char offset_str[16] = {0};
    int64_t id = -1;
    if (cbm_ui_http_query_param(req->query, "id", id_str, (int)sizeof(id_str)) && id_str[0])
        id = strtoll(id_str, NULL, 10);
    cbm_ui_http_query_param(req->query, "qn", qn, (int)sizeof(qn));
    int limit = 0, offset = 0;
    if (cbm_ui_http_query_param(req->query, "limit", limit_str, (int)sizeof(limit_str)))
        limit = atoi(limit_str);
    if (cbm_ui_http_query_param(req->query, "offset", offset_str, (int)sizeof(offset_str)))
        offset = atoi(offset_str);
    if (id < 0 && qn[0] == '\0') {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing id or qn parameter\"}");
        return;
    }
    char *json = cbm_atlas_symbol_json(store, project, id, qn[0] ? qn : NULL, limit, offset);
    cbm_store_close(store);
    atlas_reply_json(c, json, 404, "{\"error\":\"symbol not found\"}");
}

void handle_atlas_repository(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char *json = cbm_atlas_repository_json(store, project);
    cbm_store_close(store);
    if (!json) {
        atlas_reply_json(c, NULL, 500, "{\"error\":\"repository map unavailable\"}");
        return;
    }
    size_t length = strlen(json);
    /* A full 20k-node map can exceed 10 MiB. Busy browsers need more than the
     * ordinary one-second budget to consume it; retain a strict five-second
     * bound and the transport's immediate daemon-shutdown interrupt. */
    if (length > 1024 * 1024)
        c->send_deadline_ms = 5000;
    reply_buf(c, 200, c->cors_json, json, length);
    cbm_free(CBM_MEM_CLASS_OTHER, json);
}

/* Attach per-hop guard chains to a trace JSON (guards=1): for each
 * consecutive path pair, find the CALLS edge's call-site line and run the
 * on-demand guard extraction in the caller's file. Best-effort — hops
 * without a resolvable site simply get no guards array. */
static char *atlas_trace_attach_guards(cbm_store_t *store, const char *project, char *json) {
    yyjson_doc *doc = yyjson_read(json, strlen(json), 0);
    if (!doc)
        return json;
    yyjson_val *path = yyjson_obj_get(yyjson_doc_get_root(doc), "path");
    size_t hops = path ? yyjson_arr_size(path) : 0;
    if (hops < 2) {
        yyjson_doc_free(doc);
        return json;
    }
    yyjson_mut_doc *mut = yyjson_doc_mut_copy(doc, cbm_json_writer_allocator());
    yyjson_doc_free(doc);
    if (!mut)
        return json;
    yyjson_mut_val *mpath = yyjson_mut_obj_get(yyjson_mut_doc_get_root(mut), "path");
    struct sqlite3 *db = cbm_store_get_db(store);
    for (size_t i = 0; i + 1 < hops && db; i++) {
        yyjson_mut_val *from = yyjson_mut_arr_get(mpath, i);
        yyjson_mut_val *to = yyjson_mut_arr_get(mpath, i + 1);
        int64_t from_id = yyjson_mut_get_int(yyjson_mut_obj_get(from, "id"));
        int64_t to_id = yyjson_mut_get_int(yyjson_mut_obj_get(to, "id"));
        const char *from_file = yyjson_mut_get_str(yyjson_mut_obj_get(from, "file_path"));
        if (!from_file)
            continue;
        sqlite3_stmt *st = NULL;
        int line = -1;
        if (sqlite3_prepare_v2(db,
                               "SELECT properties FROM edges WHERE project=?1 AND "
                               "source_id=?2 AND target_id=?3 AND type='CALLS' LIMIT 1",
                               -1, &st, NULL) == SQLITE_OK) {
            sqlite3_bind_text(st, 1, project, -1, SQLITE_STATIC);
            sqlite3_bind_int64(st, 2, from_id);
            sqlite3_bind_int64(st, 3, to_id);
            if (sqlite3_step(st) == SQLITE_ROW) {
                const char *props = (const char *)sqlite3_column_text(st, 0);
                if (props) {
                    yyjson_doc *pd = yyjson_read(props, strlen(props), 0);
                    if (pd) {
                        line = (int)yyjson_get_int(yyjson_obj_get(yyjson_doc_get_root(pd), "line"));
                        yyjson_doc_free(pd);
                    }
                }
            }
            sqlite3_finalize(st);
        }
        if (line <= 0)
            continue;
        char *gj = cbm_atlas_callsite_guards_json(store, project, from_file, line);
        if (!gj)
            continue;
        yyjson_doc *gd = yyjson_read(gj, strlen(gj), 0);
        cbm_free(CBM_MEM_CLASS_OTHER, gj);
        if (!gd)
            continue;
        yyjson_val *garr = yyjson_obj_get(yyjson_doc_get_root(gd), "guards");
        if (garr) {
            yyjson_mut_val *copy = yyjson_val_mut_copy(mut, garr);
            if (copy)
                yyjson_mut_obj_add_val(mut, to, "guards", copy);
        }
        yyjson_doc_free(gd);
    }
    char *out = yyjson_mut_write_opts(mut, 0, cbm_json_writer_allocator(), NULL, NULL);
    yyjson_mut_doc_free(mut);
    if (!out)
        return json;
    cbm_free(CBM_MEM_CLASS_OTHER, json);
    return out;
}

/* GET /api/trace?project=X&from=QN|#id&to=QN|#id&mode=calls|data — A→B. */
void handle_atlas_trace(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char from_str[1024] = {0};
    char to_str[1024] = {0};
    char mode[16] = {0};
    cbm_ui_http_query_param(req->query, "from", from_str, (int)sizeof(from_str));
    cbm_ui_http_query_param(req->query, "to", to_str, (int)sizeof(to_str));
    cbm_ui_http_query_param(req->query, "mode", mode, (int)sizeof(mode));
    if (!from_str[0] || !to_str[0]) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing from/to parameter\"}");
        return;
    }
    int64_t from_id = from_str[0] == '#' ? strtoll(from_str + 1, NULL, 10) : -1;
    int64_t to_id = to_str[0] == '#' ? strtoll(to_str + 1, NULL, 10) : -1;
    char *json = cbm_atlas_trace_json(store, project, from_id, from_id < 0 ? from_str : NULL, to_id,
                                      to_id < 0 ? to_str : NULL, mode[0] ? mode : "calls");
    char wantg[8] = {0};
    cbm_ui_http_query_param(req->query, "guards", wantg, (int)sizeof(wantg));
    if (json && wantg[0] == '1')
        json = atlas_trace_attach_guards(store, project, json);
    json = cbm_atlas_attach_observed(store, project, json);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"trace failed\"}");
}

/* Attach runtime observation to a trace ("path") or flow-detail ("steps")
 * JSON: every hop whose (caller, callee) pair appears in observed_calls
 * gains "observed": {count, label, last_seen}. Observation is qn-keyed
 * (reindex-proof), so hop ids resolve to qualified names first. Absence
 * adds nothing — an unobserved hop stays merely possible, never "dead". */
char *cbm_atlas_attach_observed(cbm_store_t *store, const char *project, char *json) {
    if (!json)
        return json;
    yyjson_doc *doc = yyjson_read(json, strlen(json), 0);
    if (!doc)
        return json;
    yyjson_val *root = yyjson_doc_get_root(doc);
    bool is_trace = yyjson_obj_get(root, "path") != NULL;
    bool is_flow = yyjson_obj_get(root, "steps") != NULL;
    if (!is_trace && !is_flow) {
        yyjson_doc_free(doc);
        return json;
    }
    yyjson_mut_doc *mut = yyjson_doc_mut_copy(doc, cbm_json_writer_allocator());
    yyjson_doc_free(doc);
    if (!mut)
        return json;
    yyjson_mut_val *mroot = yyjson_mut_doc_get_root(mut);
    yyjson_mut_val *arr = yyjson_mut_obj_get(mroot, is_trace ? "path" : "steps");
    size_t count = arr ? yyjson_mut_arr_size(arr) : 0;
    struct sqlite3 *db = cbm_store_get_db(store);
    sqlite3_stmt *qn_stmt = NULL;
    if (count >= 2 && db)
        (void)sqlite3_prepare_v2(db, "SELECT qualified_name FROM nodes WHERE id=?1 LIMIT 1", -1,
                                 &qn_stmt, NULL);
    if (qn_stmt) {
        /* Per-request id→qn memo: flows revisit parents for every child. */
        enum { OBS_MEMO_MAX = 64 };
        int64_t memo_id[OBS_MEMO_MAX];
        char memo_qn[OBS_MEMO_MAX][512];
        int memo_count = 0;
        for (size_t i = is_trace ? 1 : 0; i < count; i++) {
            yyjson_mut_val *step = yyjson_mut_arr_get(arr, i);
            yyjson_mut_val *parent = NULL;
            if (is_trace) {
                parent = yyjson_mut_arr_get(arr, i - 1);
            } else {
                int64_t pidx = yyjson_mut_get_int(yyjson_mut_obj_get(step, "parent"));
                if (pidx < 0 || (size_t)pidx >= count)
                    continue;
                parent = yyjson_mut_arr_get(arr, (size_t)pidx);
            }
            const int64_t ids[2] = {yyjson_mut_get_int(yyjson_mut_obj_get(parent, "id")),
                                    yyjson_mut_get_int(yyjson_mut_obj_get(step, "id"))};
            const char *qns[2] = {NULL, NULL};
            for (int side = 0; side < 2; side++) {
                for (int m = 0; m < memo_count; m++)
                    if (memo_id[m] == ids[side]) {
                        qns[side] = memo_qn[m];
                        break;
                    }
                if (qns[side])
                    continue;
                sqlite3_reset(qn_stmt);
                sqlite3_bind_int64(qn_stmt, 1, ids[side]);
                if (sqlite3_step(qn_stmt) == SQLITE_ROW && memo_count < OBS_MEMO_MAX) {
                    const char *qn = (const char *)sqlite3_column_text(qn_stmt, 0);
                    if (qn) {
                        memo_id[memo_count] = ids[side];
                        snprintf(memo_qn[memo_count], sizeof(memo_qn[0]), "%s", qn);
                        qns[side] = memo_qn[memo_count];
                        memo_count++;
                    }
                }
            }
            if (!qns[0] || !qns[1])
                continue;
            long long observed_count = 0;
            char label[256], last_seen[64];
            if (cbm_store_observed_lookup(store, project, qns[0], qns[1], &observed_count, label,
                                          sizeof(label), last_seen,
                                          sizeof(last_seen)) != CBM_STORE_OK ||
                observed_count <= 0)
                continue;
            yyjson_mut_val *obs = yyjson_mut_obj(mut);
            yyjson_mut_obj_add_int(mut, obs, "count", observed_count);
            yyjson_mut_obj_add_strcpy(mut, obs, "label", label);
            yyjson_mut_obj_add_strcpy(mut, obs, "last_seen", last_seen);
            yyjson_mut_obj_add_val(mut, step, "observed", obs);
        }
        sqlite3_finalize(qn_stmt);
    }
    char *out = yyjson_mut_write_opts(mut, 0, cbm_json_writer_allocator(), NULL, NULL);
    yyjson_mut_doc_free(mut);
    if (!out)
        return json;
    cbm_free(CBM_MEM_CLASS_OTHER, json);
    return out;
}

/* GET /api/impact?project=X&node=QN|#id — reverse reachability: who could
 * notice a change to this symbol, at what distance, in which regions, and
 * which test functions reach it. */
void handle_atlas_impact(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char node_str[1024] = {0};
    cbm_ui_http_query_param(req->query, "node", node_str, (int)sizeof(node_str));
    if (!node_str[0]) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing node parameter\"}");
        return;
    }
    int64_t node_id = node_str[0] == '#' ? strtoll(node_str + 1, NULL, 10) : -1;
    char *json = cbm_atlas_impact_json(store, project, node_id, node_id < 0 ? node_str : NULL);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"impact failed\"}");
}

/* Attach guard chains to a flow-detail JSON (guards=1): each step's call
 * site is (steps[step.parent] → step); the guard chain is extracted in the
 * parent's file. Best-effort, same contract as the trace variant. */
static char *atlas_flow_attach_guards(cbm_store_t *store, const char *project, char *json) {
    yyjson_doc *doc = yyjson_read(json, strlen(json), 0);
    if (!doc)
        return json;
    yyjson_val *steps = yyjson_obj_get(yyjson_doc_get_root(doc), "steps");
    size_t count = steps ? yyjson_arr_size(steps) : 0;
    if (count < 2) {
        yyjson_doc_free(doc);
        return json;
    }
    yyjson_mut_doc *mut = yyjson_doc_mut_copy(doc, cbm_json_writer_allocator());
    yyjson_doc_free(doc);
    if (!mut)
        return json;
    yyjson_mut_val *msteps = yyjson_mut_obj_get(yyjson_mut_doc_get_root(mut), "steps");
    struct sqlite3 *db = cbm_store_get_db(store);
    for (size_t i = 1; i < count && db; i++) {
        yyjson_mut_val *step = yyjson_mut_arr_get(msteps, i);
        int64_t parent_index = yyjson_mut_get_int(yyjson_mut_obj_get(step, "parent"));
        if (parent_index < 0 || (size_t)parent_index >= count)
            continue;
        yyjson_mut_val *parent = yyjson_mut_arr_get(msteps, (size_t)parent_index);
        int64_t from_id = yyjson_mut_get_int(yyjson_mut_obj_get(parent, "id"));
        int64_t to_id = yyjson_mut_get_int(yyjson_mut_obj_get(step, "id"));
        const char *from_file = yyjson_mut_get_str(yyjson_mut_obj_get(parent, "file_path"));
        if (!from_file)
            continue;
        sqlite3_stmt *st = NULL;
        int line = -1;
        if (sqlite3_prepare_v2(db,
                               "SELECT properties FROM edges WHERE project=?1 AND "
                               "source_id=?2 AND target_id=?3 AND type='CALLS' LIMIT 1",
                               -1, &st, NULL) == SQLITE_OK) {
            sqlite3_bind_text(st, 1, project, -1, SQLITE_STATIC);
            sqlite3_bind_int64(st, 2, from_id);
            sqlite3_bind_int64(st, 3, to_id);
            if (sqlite3_step(st) == SQLITE_ROW) {
                const char *props = (const char *)sqlite3_column_text(st, 0);
                if (props) {
                    yyjson_doc *pd = yyjson_read(props, strlen(props), 0);
                    if (pd) {
                        line = (int)yyjson_get_int(yyjson_obj_get(yyjson_doc_get_root(pd), "line"));
                        yyjson_doc_free(pd);
                    }
                }
            }
            sqlite3_finalize(st);
        }
        if (line <= 0)
            continue;
        char *gj = cbm_atlas_callsite_guards_json(store, project, from_file, line);
        if (!gj)
            continue;
        yyjson_doc *gd = yyjson_read(gj, strlen(gj), 0);
        cbm_free(CBM_MEM_CLASS_OTHER, gj);
        if (!gd)
            continue;
        yyjson_val *garr = yyjson_obj_get(yyjson_doc_get_root(gd), "guards");
        if (garr && yyjson_arr_size(garr) > 0) {
            yyjson_mut_val *copy = yyjson_val_mut_copy(mut, garr);
            if (copy)
                yyjson_mut_obj_add_val(mut, step, "guards", copy);
        }
        yyjson_doc_free(gd);
    }
    char *out = yyjson_mut_write_opts(mut, 0, cbm_json_writer_allocator(), NULL, NULL);
    yyjson_mut_doc_free(mut);
    if (!out)
        return json;
    cbm_free(CBM_MEM_CLASS_OTHER, json);
    return out;
}

/* GET /api/blast?project=X&files=a,b,c — bucket a file list by region. */
void handle_atlas_blast(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char files[8192] = {0};
    cbm_ui_http_query_param(req->query, "files", files, (int)sizeof(files));
    if (!files[0]) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing files parameter\"}");
        return;
    }
    char *json = cbm_atlas_blast_json(store, project, files);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"blast failed\"}");
}

/* GET /api/bridges?project=X — boundary spanners by distinct-region reach. */
void handle_atlas_bridges(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char *json = cbm_atlas_bridges_json(store, project);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"bridges failed\"}");
}

/* GET /api/scent?project=X&q=pattern — per-region search hit counts. */
void handle_atlas_scent(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char q[256] = {0};
    cbm_ui_http_query_param(req->query, "q", q, (int)sizeof(q));
    if (strlen(q) < 2) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"q must be at least 2 characters\"}");
        return;
    }
    char *json = cbm_atlas_scent_json(store, project, q);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"scent failed\"}");
}

/* GET /api/flows?project=X — ranked entry→terminal flows. */
void handle_atlas_flows(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char *json = cbm_atlas_flows_json(store, project);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"flow computation failed\"}");
}

/* GET /api/flow?project=X&id=N — one flow's steps. */
void handle_atlas_flow(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char id_str[16] = {0};
    int id = -1;
    if (cbm_ui_http_query_param(req->query, "id", id_str, (int)sizeof(id_str)))
        id = atoi(id_str);
    char *json = cbm_atlas_flow_json(store, project, id);
    char wantg[8] = {0};
    cbm_ui_http_query_param(req->query, "guards", wantg, (int)sizeof(wantg));
    if (json && wantg[0] == '1')
        json = atlas_flow_attach_guards(store, project, json);
    json = cbm_atlas_attach_observed(store, project, json);
    cbm_store_close(store);
    atlas_reply_json(c, json, 404, "{\"error\":\"unknown flow\"}");
}
