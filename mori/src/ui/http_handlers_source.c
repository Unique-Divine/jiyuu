/* http_handlers_source.c: Views that also read source files or git: metrics, history, why. */
#include "ui/http_server_internal.h"
#include "ui/atlas.h"
#include "ui/http_query.h"
#include "foundation/mem_core.h"

#include <stdlib.h>
#include <string.h>

/* GET /api/metrics?project=X — the Dashboard payload. */
void handle_atlas_metrics(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char *json = cbm_atlas_metrics_json(store, project);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"metrics computation failed\"}");
}

/* GET /api/who?project=X&file=PATH — who can help with this file:
 * authorship as evidence from the cached churn scan. */
void handle_atlas_who(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char file[1024] = {0};
    cbm_ui_http_query_param(req->query, "file", file, (int)sizeof(file));
    if (!file[0]) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing file parameter\"}");
        return;
    }
    char *json = cbm_atlas_who_json(store, project, file);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"who failed\"}");
}

/* GET /api/symbol-history?project=X&file=PATH&start=N&end=N — per-symbol
 * git history (log -L over the symbol's line range), on demand. */
void handle_atlas_symbol_history(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char file[1024] = {0};
    char start_str[32] = {0};
    char end_str[32] = {0};
    cbm_ui_http_query_param(req->query, "file", file, (int)sizeof(file));
    cbm_ui_http_query_param(req->query, "start", start_str, (int)sizeof(start_str));
    cbm_ui_http_query_param(req->query, "end", end_str, (int)sizeof(end_str));
    long long start_line = strtoll(start_str, NULL, 10);
    long long end_line = strtoll(end_str, NULL, 10);
    if (!file[0] || start_line < 1 || end_line < start_line) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing or invalid file/start/end\"}");
        return;
    }
    char *json = cbm_atlas_symbol_history_json(store, project, file, start_line, end_line);
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"symbol history failed\"}");
}

void handle_atlas_impact_analysis(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0}, file[CBM_SZ_2K] = {0}, node[CBM_SZ_2K] = {0}, refresh[8] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    cbm_ui_http_query_param(req->query, "file", file, sizeof(file));
    cbm_ui_http_query_param(req->query, "node", node, sizeof(node));
    cbm_ui_http_query_param(req->query, "refresh", refresh, sizeof(refresh));
    int64_t id = node[0] == '#' ? strtoll(node + 1, NULL, 10) : -1;
    char *json = cbm_atlas_impact_analysis_request(
        store, project, file, id, node[0] && node[0] != '#' ? node : NULL, !strcmp(refresh, "1"));
    cbm_store_close(store);
    atlas_reply_json(c, json, 500, "{\"error\":\"impact analysis unavailable\"}");
}

/* GET /api/why?project=X&id=N|qn=Q&dir=up|down — the trigger tree. */
void handle_atlas_why(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char idbuf[32] = {0};
    char qn[1024] = {0};
    char dir[8] = {0};
    cbm_ui_http_query_param(req->query, "id", idbuf, (int)sizeof(idbuf));
    cbm_ui_http_query_param(req->query, "qn", qn, (int)sizeof(qn));
    cbm_ui_http_query_param(req->query, "dir", dir, (int)sizeof(dir));
    if (!idbuf[0] && !qn[0]) {
        cbm_store_close(store);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing id or qn parameter\"}");
        return;
    }
    int64_t id = idbuf[0] ? strtoll(idbuf, NULL, 10) : -1;
    bool upward = strcmp(dir, "down") != 0;
    char *json = cbm_atlas_why_json(store, project, id, qn[0] ? qn : NULL, upward);
    cbm_store_close(store);
    atlas_reply_json(c, json, 404, "{\"error\":\"symbol not found\"}");
}

/* GET /api/handout?project=X — the self-contained newcomer document. */
void handle_atlas_handout(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    cbm_store_t *store = atlas_open_project(c, req, project, sizeof(project));
    if (!store)
        return;
    char *html = cbm_atlas_handout_html(store, project);
    cbm_store_close(store);
    if (!html) {
        replyf(c, 500, c->cors_json, "{\"error\":\"handout generation failed\"}");
        return;
    }
    replyf(c, 200, c->cors_html, "%s", html);
    cbm_free(CBM_MEM_CLASS_OTHER, html);
}
