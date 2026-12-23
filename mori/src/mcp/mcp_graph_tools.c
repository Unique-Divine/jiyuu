/*
 * mcp_graph_tools.c — MCP tools: get_graph_schema, search_graph and query_graph.
 */
#include "mcp/mcp_private.h"

static bool sg_field_blocked(const char *f); /* internal-only fields, defined with search_graph */

typedef struct {
    bool node;
    int index;
    int count;
    const char *name;
} mcp_schema_record_t;

static int schema_record_compare(const void *left, const void *right) {
    const mcp_schema_record_t *a = left;
    const mcp_schema_record_t *b = right;
    if (a->node != b->node) {
        return a->node ? -1 : 1;
    }
    if (a->count != b->count) {
        return a->count > b->count ? -1 : 1;
    }
    return strcmp(a->name ? a->name : "", b->name ? b->name : "");
}

char *cbm_mcp_handle_get_graph_schema(cbm_mcp_server_t *srv, const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    REQUIRE_STORE(store, project);

    char *not_indexed = cbm_mcp_verify_project_indexed(store, project);
    if (not_indexed) {
        free(project);
        return not_indexed;
    }

    char *diagnostics = cbm_mcp_get_string_arg(args, "diagnostics");
    bool include_properties = diagnostics && strcmp(diagnostics, "full") == 0;
    free(diagnostics);

    int limit = cbm_mcp_get_int_arg(args, "limit", 50);
    int offset = cbm_mcp_get_int_arg(args, "offset", 0);
    if (limit < 1) {
        limit = 1;
    } else if (limit > 500) {
        limit = 500;
    }
    if (offset < 0) {
        offset = 0;
    }

    cbm_mcp_graph_schema_options_t options = {.limit = limit, .offset = offset,
                                             .include_properties = include_properties};
    char *overridden =
        cbm_mcp_try_read_override("get_graph_schema", args, &options, store, project);
    if (overridden) {
        free(project);
        return overridden;
    }

    cbm_schema_info_t schema = {0};
    if (include_properties) {
        cbm_store_get_schema(store, project, &schema);
    } else {
        cbm_store_get_schema_counts(store, project, &schema);
    }

    int total = schema.node_label_count + schema.edge_type_count;
    size_t record_capacity = total > 0 ? (size_t)total : 1U;
    mcp_schema_record_t *records = calloc(record_capacity, sizeof(*records));
    if (!records) {
        cbm_store_schema_free(&schema);
        free(project);
        return cbm_mcp_text_result("out of memory while rendering schema", true);
    }
    int record_count = 0;
    for (int i = 0; i < schema.node_label_count; i++) {
        records[record_count++] = (mcp_schema_record_t){true, i, schema.node_labels[i].count,
                                                        schema.node_labels[i].label};
    }
    for (int i = 0; i < schema.edge_type_count; i++) {
        records[record_count++] =
            (mcp_schema_record_t){false, i, schema.edge_types[i].count, schema.edge_types[i].type};
    }
    qsort(records, (size_t)record_count, sizeof(*records), schema_record_compare);
    int start = offset < total ? offset : total;
    int end = start + limit < total ? start + limit : total;

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);

    yyjson_mut_val *labels = yyjson_mut_arr(doc);
    for (int page = start; page < end; page++) {
        if (!records[page].node) {
            continue;
        }
        int i = records[page].index;
        yyjson_mut_val *lbl = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_str(doc, lbl, "label", schema.node_labels[i].label);
        yyjson_mut_obj_add_int(doc, lbl, "count", schema.node_labels[i].count);
        if (include_properties) {
            yyjson_mut_val *props = yyjson_mut_arr(doc);
            for (int j = 0; j < schema.node_labels[i].property_count; j++) {
                /* Internal similarity intermediates are never public. */
                if (sg_field_blocked(schema.node_labels[i].properties[j])) {
                    continue;
                }
                yyjson_mut_arr_add_str(doc, props, schema.node_labels[i].properties[j]);
            }
            yyjson_mut_obj_add_val(doc, lbl, "properties", props);
        }
        yyjson_mut_arr_add_val(labels, lbl);
    }
    yyjson_mut_obj_add_val(doc, root, "node_labels", labels);

    yyjson_mut_val *types = yyjson_mut_arr(doc);
    for (int page = start; page < end; page++) {
        if (records[page].node) {
            continue;
        }
        int i = records[page].index;
        yyjson_mut_val *typ = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_str(doc, typ, "type", schema.edge_types[i].type);
        yyjson_mut_obj_add_int(doc, typ, "count", schema.edge_types[i].count);
        if (include_properties) {
            yyjson_mut_val *eprops = yyjson_mut_arr(doc);
            for (int j = 0; j < schema.edge_types[i].property_count; j++) {
                yyjson_mut_arr_add_str(doc, eprops, schema.edge_types[i].properties[j]);
            }
            yyjson_mut_obj_add_val(doc, typ, "properties", eprops);
        }
        yyjson_mut_arr_add_val(types, typ);
    }
    yyjson_mut_obj_add_val(doc, root, "edge_types", types);
    yyjson_mut_obj_add_int(doc, root, "total", total);
    yyjson_mut_obj_add_int(doc, root, "returned", end - start);
    yyjson_mut_obj_add_bool(doc, root, "has_more", end < total);
    if (end < total) {
        yyjson_mut_obj_add_int(doc, root, "next_offset", end);
    }

    /* Check ADR presence */
    int adr_presence = cbm_mcp_project_adr_presence(store, project);
    if (adr_presence >= 0) {
        bool adr_exists = adr_presence != 0;
        yyjson_mut_obj_add_bool(doc, root, "adr_present", adr_exists);
        if (!adr_exists && include_properties) {
            yyjson_mut_obj_add_str(
                doc, root, "adr_hint",
                "No ADR found. Use manage_adr(mode='update') to persist architectural "
                "decisions across sessions. Run get_architecture(aspects=['all']) first.");
        }
    }

    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    free(records);
    cbm_store_schema_free(&schema);
    free(project);

    char *result = cbm_mcp_result_from_json(args, json);
    free(json);
    return result;
}

/* Validate edge type: uppercase letters + underscore only, max 64 chars. */
static bool validate_edge_type(const char *s) {
    if (!s || strlen(s) > CBM_SZ_64) {
        return false;
    }
    for (const char *c = s; *c; c++) {
        if (!(*c >= 'A' && *c <= 'Z') && *c != '_') {
            return false;
        }
    }
    return true;
}

/* Enrich search result with 1-hop connected node names. */
/* Add BFS results to a yyjson array (deduped by name). */
static void enrich_add_bfs(yyjson_mut_doc *doc, yyjson_mut_val *arr, cbm_traverse_result_t *tr) {
    for (int j = 0; j < tr->visited_count; j++) {
        if (tr->visited[j].node.name) {
            yyjson_mut_arr_add_strcpy(doc, arr, tr->visited[j].node.name);
        }
    }
}

/* Enrich search result with 1-hop connected node names (inbound + outbound). */
/* Build the connected-names array (1-hop callers + callees) for a node.
 * Returns a (possibly empty) yyjson array owned by doc. */
static yyjson_mut_val *enrich_connected(yyjson_mut_doc *doc, cbm_store_t *store, int64_t node_id,
                                        const char *relationship) {
    const char *et[] = {relationship ? relationship : "CALLS"};
    yyjson_mut_val *conn = yyjson_mut_arr(doc);

    /* BFS doesn't support "both" — run inbound + outbound separately. */
    cbm_traverse_result_t tr_in = {0};
    cbm_store_bfs(store, node_id, "inbound", et, SKIP_ONE, SKIP_ONE, MCP_DEFAULT_LIMIT, &tr_in);
    enrich_add_bfs(doc, conn, &tr_in);
    cbm_store_traverse_free(&tr_in);

    cbm_traverse_result_t tr_out = {0};
    cbm_store_bfs(store, node_id, "outbound", et, SKIP_ONE, SKIP_ONE, MCP_DEFAULT_LIMIT, &tr_out);
    enrich_add_bfs(doc, conn, &tr_out);
    cbm_store_traverse_free(&tr_out);

    return conn;
}

/* Text-tree variant: the same 1-hop neighbor names joined without a fixed
 * staging buffer. Identifiers are semantic atoms: emit each in full or omit
 * the entire connected column at the response-budget layer. */
static char *enrich_connected_joined(cbm_store_t *store, int64_t node_id,
                                     const char *relationship) {
    const char *et[] = {relationship ? relationship : "CALLS"};
    cbm_sb_t sb;
    cbm_sb_init(&sb);
    bool any = false;
    const char *dirs[2] = {"inbound", "outbound"};
    for (int d = 0; d < 2; d++) {
        cbm_traverse_result_t tr = {0};
        cbm_store_bfs(store, node_id, dirs[d], et, SKIP_ONE, SKIP_ONE, MCP_DEFAULT_LIMIT, &tr);
        for (int j = 0; j < tr.visited_count; j++) {
            if (!tr.visited[j].node.name) {
                continue;
            }
            if (any) {
                cbm_sb_append(&sb, ";");
            }
            cbm_sb_append(&sb, tr.visited[j].node.name);
            any = true;
        }
        cbm_store_traverse_free(&tr);
    }
    return cbm_sb_finish(&sb);
}

/* Build an FTS5 MATCH expression from a free-form query string by splitting
 * on whitespace and joining the terms with OR.  Each token is also sanitized:
 * anything that isn't alnum or underscore is dropped, so the caller can't
 * inject FTS5 operators or double-quoted phrases.  Returns the number of
 * tokens emitted (0 if the query contained no usable terms). */
enum {
    BM25_MIN_BUF = 2, /* minimum buffer size: at least NUL + one char */
    BM25_SEP_RESERVE = 1,
    BM25_QUERY_BUF = 1024,
    BM25_DEFAULT_LIMIT = 50,
    BM25_COL_ID = 0,
    BM25_COL_LABEL = 1,
    BM25_COL_NAME = 2,
    BM25_COL_QN = 3,
    BM25_COL_FILE = 4,
    BM25_COL_START = 5,
    BM25_COL_END = 6,
    BM25_COL_RANK = 7,
    BM25_SQL_AUTO_LEN = -1,
    /* Cap the stable FTS window before applying the extra boosts and paging. */
    BM25_INNER_LIMIT = 2000,
    /* Longest label spliced into the MATCH pre-filter; real labels are short
     * identifiers, so anything longer simply skips the pre-filter. */
    BM25_LABEL_MAX = 64,
    /* Room for "(<tokens>) AND label : \"<label>\"" around the token list. */
    BM25_MATCH_BUF = BM25_QUERY_BUF + BM25_LABEL_MAX + 32,
};

static const double BM25_LABEL_WEIGHT = 1.0;
static const double BM25_LABEL_WEIGHT_SCOPED = 0.0;

/* Module-local SQLITE_TRANSIENT wrapper to dodge performance-no-int-to-ptr.
 * See the matching helper in src/store/store.c for the same pattern. */
static sqlite3_destructor_type mcp_sqlite_transient(void) {
    static const volatile intptr_t raw = -1;
    sqlite3_destructor_type dtor = NULL;
    memcpy(&dtor, (const void *)&raw, sizeof(dtor));
    return dtor;
}
#define MCP_SQLITE_TRANSIENT (mcp_sqlite_transient())

static int bm25_build_match(const char *query, char *out, size_t out_size) {
    if (!query || !out || out_size < BM25_MIN_BUF) {
        return 0;
    }
    size_t pos = 0;
    int tokens = 0;
    const char *p = query;
    while (*p) {
        while (*p && !((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
                       (*p >= '0' && *p <= '9') || *p == '_')) {
            p++;
        }
        if (!*p) {
            break;
        }
        const char *tok_start = p;
        while (*p && ((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
                      (*p >= '0' && *p <= '9') || *p == '_')) {
            p++;
        }
        size_t tok_len = (size_t)(p - tok_start);
        if (tok_len == 0) {
            continue;
        }
        const char *sep = (tokens > 0) ? " OR " : "";
        size_t sep_len = strlen(sep);
        if (pos + sep_len + tok_len + BM25_SEP_RESERVE >= out_size) {
            break; /* out of room — stop cleanly, keep what we have */
        }
        memcpy(out + pos, sep, sep_len);
        pos += sep_len;
        memcpy(out + pos, tok_start, tok_len);
        pos += tok_len;
        tokens++;
    }
    out[pos] = '\0';
    return tokens;
}

/* Scope an FTS5 MATCH expression to one node label (#2386). The label filter
 * must choose the BM25_INNER_LIMIT candidate window, not trim it afterwards:
 * otherwise a label that is rare among a common token's matches falls outside
 * the window and the search returns 0 rows although matching nodes exist.
 * FTS5 matching is case-insensitive, so this is a superset pre-filter; the
 * caller keeps the exact `n.label = ?` check. Only a plain identifier is
 * spliced in, as a quoted FTS5 string; any other label leaves `tokens`
 * unscoped, which is the pre-#2386 behaviour. Returns the label-column weight
 * to bind for the resulting MATCH. */
static double bm25_scope_match_to_label(const char *tokens, const char *label, char *out,
                                        size_t out_size) {
    snprintf(out, out_size, "%s", tokens);
    if (!label || !label[0]) {
        return BM25_LABEL_WEIGHT;
    }
    size_t len = 0;
    for (; label[len]; len++) {
        char ch = label[len];
        bool ident = (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') ||
                     (ch >= '0' && ch <= '9') || ch == '_';
        if (!ident || len >= BM25_LABEL_MAX) {
            return BM25_LABEL_WEIGHT;
        }
    }
    char scoped[BM25_MATCH_BUF];
    int n = snprintf(scoped, sizeof(scoped), "(%s) AND label : \"%s\"", tokens, label);
    if (n <= 0 || (size_t)n >= sizeof(scoped) || (size_t)n >= out_size) {
        return BM25_LABEL_WEIGHT;
    }
    memcpy(out, scoped, (size_t)n + 1);
    return BM25_LABEL_WEIGHT_SCOPED;
}

/* A BM25 result is empty although nodes match when the label is spelled in a
 * case no node carries: labels are case-sensitive, so `label=class` finds
 * nothing while Class nodes match the query. Returns a hint (memory core,
 * CBM_MEM_CLASS_OTHER) naming the label this project actually holds, or NULL
 * when the label exists exactly (a true zero). The exact probe is an index
 * seek on (project, label); the case-insensitive scan runs only when it
 * misses. The caller's label is never echoed back, only the stored spelling. */
static char *bm25_label_zero_hint(sqlite3 *db, const char *project, const char *label) {
    enum { HINT_BIND_PROJECT = 1, HINT_BIND_LABEL = 2, HINT_COL_LABEL = 0, HINT_PROBE_EXACT = 0 };
    if (!db || !label || !label[0]) {
        return NULL;
    }
    static const char *const probes[] = {
        "SELECT label FROM nodes WHERE project = ?1 AND label = ?2 LIMIT 1",
        "SELECT label FROM nodes WHERE project = ?1 AND label = ?2 COLLATE NOCASE LIMIT 1",
    };
    char found[CBM_SZ_256] = "";
    for (size_t i = 0; i < sizeof(probes) / sizeof(probes[0]) && !found[0]; i++) {
        sqlite3_stmt *st = NULL;
        if (sqlite3_prepare_v2(db, probes[i], BM25_SQL_AUTO_LEN, &st, NULL) != SQLITE_OK) {
            return NULL;
        }
        sqlite3_bind_text(st, HINT_BIND_PROJECT, project, BM25_SQL_AUTO_LEN, MCP_SQLITE_TRANSIENT);
        sqlite3_bind_text(st, HINT_BIND_LABEL, label, BM25_SQL_AUTO_LEN, MCP_SQLITE_TRANSIENT);
        if (sqlite3_step(st) == SQLITE_ROW) {
            const char *stored = (const char *)sqlite3_column_text(st, HINT_COL_LABEL);
            snprintf(found, sizeof(found), "%s", stored ? stored : "");
        }
        sqlite3_finalize(st);
        if (found[0] && i == HINT_PROBE_EXACT) {
            return NULL;
        }
    }
    if (!found[0]) {
        return cbm_mem_strdup(CBM_MEM_CLASS_OTHER,
                              "no node in this project carries this label; get_graph_schema "
                              "lists the labels this index holds");
    }
    char hint[CBM_SZ_512];
    snprintf(hint, sizeof(hint),
             "no node carries this label as spelled; labels are case-sensitive -- retry with "
             "label=\"%s\"",
             found);
    return cbm_mem_strdup(CBM_MEM_CLASS_OTHER, hint);
}

static char *bm25_file_pattern_like(const char *file_pattern) {
    if (!file_pattern) {
        return NULL;
    }
    char *like = cbm_glob_to_like(file_pattern);
    if (like && !strchr(file_pattern, '*') && !strchr(file_pattern, '?')) {
        size_t len = strlen(like);
        char *contains = malloc(len + MCP_SEPARATOR + SKIP_ONE);
        if (contains) {
            contains[0] = '%';
            memcpy(contains + SKIP_ONE, like, len);
            contains[len + SKIP_ONE] = '%';
            contains[len + MCP_SEPARATOR] = '\0';
            free(like);
            like = contains;
        }
    }
    return like;
}

typedef struct {
    char *qualified_name;
    char *label;
    char *file_path;
    int start_line;
    int end_line;
    double rank;
} bm25_output_row_t;

static void bm25_output_rows_free(bm25_output_row_t *rows, int count) {
    if (!rows) {
        return;
    }
    for (int i = 0; i < count; i++) {
        free(rows[i].qualified_name);
        free(rows[i].label);
        free(rows[i].file_path);
    }
    cbm_free(CBM_MEM_CLASS_OTHER, rows);
}

static void bm25_lines_str(char *out, size_t size, int start, int end) {
    if (start > 0) {
        snprintf(out, size, "%d-%d", start, end > start ? end : start);
    } else {
        out[0] = '\0';
    }
}

static void bm25_emit_metadata_tree(cbm_sb_t *sb, int total, int offset, int returned,
                                    bool candidate_window_saturated, bool budget_hit,
                                    bool floor_exceeded, size_t max_output_bytes,
                                    const char *zero_hint) {
    bool has_more = total > offset + returned;
    cbm_tree_scalar_int(sb, "total", total);
    cbm_tree_scalar_str(sb, "total_relation", candidate_window_saturated ? "gte" : "eq");
    if (candidate_window_saturated) {
        cbm_tree_scalar_bool(sb, "candidate_window_saturated", true);
    }
    cbm_tree_scalar_str(sb, "search_mode", "bm25");
    cbm_tree_scalar_int(sb, "returned", returned);
    cbm_tree_scalar_bool(sb, "has_more", has_more);
    if (has_more && returned > 0) {
        cbm_tree_scalar_int(sb, "next_offset", offset + returned);
    } else if (has_more) {
        cbm_tree_scalar_bool(sb, "continuation_requires_higher_budget", true);
    }
    bool truncated = has_more || candidate_window_saturated || budget_hit;
    cbm_tree_scalar_bool(sb, "truncated", truncated);
    if (truncated) {
        const char *reason = budget_hit ? "output_budget"
                             : has_more ? "page_limit"
                                        : "candidate_window";
        cbm_tree_scalar_str(sb, "truncation_reason", reason);
    }
    if (budget_hit) {
        cbm_tree_scalar_int(sb, "max_output_bytes", (long long)max_output_bytes);
    }
    if (floor_exceeded) {
        cbm_tree_scalar_bool(sb, "output_budget_floor_exceeded", true);
        cbm_tree_scalar_str(sb, "hint",
                            "first identity row exceeds max_output_bytes; raise "
                            "max_output_tokens");
    } else if (zero_hint) {
        cbm_tree_scalar_str(sb, "hint", zero_hint);
    }
}

static void bm25_emit_metadata_json(yyjson_mut_doc *doc, yyjson_mut_val *root, int total,
                                    int offset, int returned, bool candidate_window_saturated,
                                    bool budget_hit, bool floor_exceeded, size_t max_output_bytes,
                                    const char *zero_hint) {
    bool has_more = total > offset + returned;
    yyjson_mut_obj_add_int(doc, root, "total", total);
    yyjson_mut_obj_add_str(doc, root, "total_relation", candidate_window_saturated ? "gte" : "eq");
    if (candidate_window_saturated) {
        yyjson_mut_obj_add_bool(doc, root, "candidate_window_saturated", true);
    }
    yyjson_mut_obj_add_str(doc, root, "search_mode", "bm25");
    yyjson_mut_obj_add_int(doc, root, "returned", returned);
    yyjson_mut_obj_add_int(doc, root, "count", returned);
    yyjson_mut_obj_add_bool(doc, root, "has_more", has_more);
    if (has_more && returned > 0) {
        yyjson_mut_obj_add_int(doc, root, "next_offset", offset + returned);
    } else if (has_more) {
        yyjson_mut_obj_add_bool(doc, root, "continuation_requires_higher_budget", true);
    }
    bool truncated = has_more || candidate_window_saturated || budget_hit;
    yyjson_mut_obj_add_bool(doc, root, "truncated", truncated);
    if (truncated) {
        const char *reason = budget_hit ? "output_budget"
                             : has_more ? "page_limit"
                                        : "candidate_window";
        yyjson_mut_obj_add_str(doc, root, "truncation_reason", reason);
    }
    if (budget_hit) {
        yyjson_mut_obj_add_uint(doc, root, "max_output_bytes", max_output_bytes);
    }
    if (floor_exceeded) {
        yyjson_mut_obj_add_bool(doc, root, "output_budget_floor_exceeded", true);
        yyjson_mut_obj_add_str(doc, root, "hint",
                               "first identity row exceeds max_output_bytes; raise "
                               "max_output_tokens");
    } else if (zero_hint) {
        yyjson_mut_obj_add_strcpy(doc, root, "hint", zero_hint);
    }
}

static char *bm25_render(const bm25_output_row_t *rows, int returned, int total, int offset,
                         bool candidate_window_saturated, bool tree_format, bool budget_hit,
                         bool floor_exceeded, size_t max_output_bytes, const char *zero_hint) {
    if (tree_format) {
        cbm_sb_t sb;
        cbm_sb_init(&sb);
        static const char *const cols[] = {"qn", "label", "file", "lines", "rank"};
        cbm_tree_table_header(&sb, "results", returned, cols, 5);
        for (int i = 0; i < returned; i++) {
            char lines[CBM_SZ_32];
            bm25_lines_str(lines, sizeof(lines), rows[i].start_line, rows[i].end_line);
            cbm_tree_row_begin(&sb);
            cbm_tree_cell_str(&sb, rows[i].qualified_name, true);
            cbm_tree_cell_str(&sb, rows[i].label, false);
            cbm_tree_cell_str(&sb, rows[i].file_path, false);
            cbm_tree_cell_str(&sb, lines, false);
            cbm_tree_cell_real(&sb, rows[i].rank, false);
            cbm_tree_row_end(&sb);
        }
        bm25_emit_metadata_tree(&sb, total, offset, returned, candidate_window_saturated,
                                budget_hit, floor_exceeded, max_output_bytes, zero_hint);
        return cbm_sb_finish(&sb);
    }

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_val *cols = yyjson_mut_arr(doc);
    static const char *const col_names[] = {"qn", "label", "file", "lines", "rank"};
    for (size_t i = 0; i < sizeof(col_names) / sizeof(col_names[0]); i++) {
        yyjson_mut_arr_add_str(doc, cols, col_names[i]);
    }
    yyjson_mut_obj_add_val(doc, root, "cols", cols);
    yyjson_mut_val *result_rows = yyjson_mut_arr(doc);
    for (int i = 0; i < returned; i++) {
        char lines[CBM_SZ_32];
        bm25_lines_str(lines, sizeof(lines), rows[i].start_line, rows[i].end_line);
        yyjson_mut_val *row = yyjson_mut_arr(doc);
        yyjson_mut_arr_add_strcpy(doc, row, rows[i].qualified_name);
        yyjson_mut_arr_add_strcpy(doc, row, rows[i].label);
        yyjson_mut_arr_add_strcpy(doc, row, rows[i].file_path);
        yyjson_mut_arr_add_strcpy(doc, row, lines);
        yyjson_mut_arr_add_real(doc, row, rows[i].rank);
        yyjson_mut_arr_add_val(result_rows, row);
    }
    yyjson_mut_obj_add_val(doc, root, "rows", result_rows);
    bm25_emit_metadata_json(doc, root, total, offset, returned, candidate_window_saturated,
                            budget_hit, floor_exceeded, max_output_bytes, zero_hint);
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return json;
}

typedef struct {
    bm25_output_row_t *rows;
    int count;
} bm25_scan_t;

static void bm25_scan_append(void *context, sqlite3_stmt *stmt) {
    bm25_scan_t *scan = context;
    bm25_output_row_t *row = &scan->rows[scan->count++];
    const char *qn = (const char *)sqlite3_column_text(stmt, BM25_COL_QN);
    const char *label = (const char *)sqlite3_column_text(stmt, BM25_COL_LABEL);
    const char *file = (const char *)sqlite3_column_text(stmt, BM25_COL_FILE);
    row->qualified_name = cbm_mcp_heap_strdup(qn ? qn : "");
    row->label = cbm_mcp_heap_strdup(label ? label : "");
    row->file_path = cbm_mcp_heap_strdup(file ? file : "");
    row->start_line = sqlite3_column_int(stmt, BM25_COL_START);
    row->end_line = sqlite3_column_int(stmt, BM25_COL_END);
    row->rank = sqlite3_column_double(stmt, BM25_COL_RANK);
}

/* Run the BM25 full-text search path and return the JSON result string.
 * Returns NULL if FTS5 is unavailable or the query produced no usable tokens,
 * in which case the caller falls back to the regex-based search path. */
static char *bm25_search(cbm_store_t *store, const char *project, const char *query,
                         const char *file_pattern, const char *label, const char *kind,
                         const char *ns, int limit, int offset, bool tree_format,
                         size_t max_output_bytes) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return NULL;
    }
    char fts_tokens[BM25_QUERY_BUF];
    int tok_count = bm25_build_match(query, fts_tokens, sizeof(fts_tokens));
    if (tok_count == 0) {
        return NULL;
    }
    /* One MATCH string for the ranked query, the count and the saturation
     * probe, so all three describe the same label-scoped window. */
    char fts_query[BM25_MATCH_BUF];
    double label_weight =
        bm25_scope_match_to_label(fts_tokens, label, fts_query, sizeof(fts_query));
    char *file_like = bm25_file_pattern_like(file_pattern);

    const cbm_rank_search_filters_t filters = {
        .fts_query = fts_query,
        .project = project,
        .file_like = file_like,
        .label = label,
        .kind = kind,
        .ns = ns,
        .label_weight = label_weight,
    };
    int row_cap = limit > 0 ? limit : BM25_DEFAULT_LIMIT;
    int row_offset = offset > 0 ? offset : 0;
    int total = 0;
    bool candidate_window_saturated = false;
    bm25_output_row_t *rows =
        (bm25_output_row_t *)cbm_calloc(CBM_MEM_CLASS_OTHER, (size_t)row_cap * sizeof(*rows));
    if (!rows) {
        free(file_like);
        return cbm_mcp_heap_strdup("out of memory");
    }
    bm25_scan_t scan = {.rows = rows};
    const cbm_rank_search_request_t request = {
        .filters = &filters,
        .exact_query = query,
        .limit = row_cap,
        .offset = row_offset,
        .candidate_limit = BM25_INNER_LIMIT,
    };
    bool ranked = mori_rank_search(db, &request, &total, &candidate_window_saturated, &scan,
                                   bm25_scan_append);
    free(file_like);
    if (!ranked) {
        bm25_output_rows_free(rows, scan.count);
        return NULL;
    }
    CBM_MSAN_WRITTEN(&total, sizeof(total));
    CBM_MSAN_WRITTEN(&candidate_window_saturated, sizeof(candidate_window_saturated));
    cbm_log_debug("search_graph.reader", "mode", "bm25", "backend", "rust");
    int row_count = scan.count;

    /* Never a silent zero for a label the index spells differently. */
    char *zero_hint = total == 0 ? bm25_label_zero_hint(db, project, label) : NULL;

    int returned = row_count;
    bool budget_hit = false;
    char *payload = NULL;
    for (;;) {
        payload = bm25_render(rows, returned, total, offset, candidate_window_saturated,
                              tree_format, budget_hit, false, max_output_bytes, zero_hint);
        if (!payload || strlen(payload) <= max_output_bytes || returned == 0) {
            break;
        }
        free(payload);
        payload = NULL;
        budget_hit = true;
        returned--;
    }

    if (!payload || strlen(payload) > max_output_bytes || (row_count > 0 && returned == 0)) {
        free(payload);
        payload = bm25_render(rows, 0, total, offset, candidate_window_saturated, tree_format, true,
                              row_count > 0, max_output_bytes, zero_hint);
    }
    cbm_free(CBM_MEM_CLASS_OTHER, zero_hint);
    bm25_output_rows_free(rows, row_count);
    return payload;
}

/* Extract keyword strings from a yyjson array into `keywords`.  Returns the
 * number of strings copied (capped at `max_out`), or -1 when any element is
 * not a string: a mixed-type array is a caller error and is never silently
 * narrowed to its string members. */
static int extract_semantic_keywords(yyjson_val *sq_val, const char **keywords, int max_out) {
    size_t kw_idx = 0;
    size_t kw_max = 0;
    yyjson_val *kw_val;
    int ki = 0;
    yyjson_arr_foreach(sq_val, kw_idx, kw_max, kw_val) {
        if (!yyjson_is_str(kw_val)) {
            return -1;
        }
        if (ki < max_out) {
            keywords[ki++] = yyjson_get_str(kw_val);
        }
    }
    return ki;
}

/* Emit vector-search hits in the json-tree model: "semantic": {cols, rows}
 * — score order preserved (ranked output is never regrouped). */
static void emit_semantic_results(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                  const cbm_vector_result_t *vresults, int returned) {
    yyjson_mut_val *sem = yyjson_mut_obj(doc);
    yyjson_mut_val *scols = yyjson_mut_arr(doc);
    static const char *const sem_cols[] = {"qn", "label", "file", "score"};
    for (size_t ci = 0; ci < sizeof(sem_cols) / sizeof(sem_cols[0]); ci++) {
        yyjson_mut_arr_add_str(doc, scols, sem_cols[ci]);
    }
    yyjson_mut_obj_add_val(doc, sem, "cols", scols);
    yyjson_mut_val *sem_results = yyjson_mut_arr(doc);
    for (int v = 0; v < returned; v++) {
        yyjson_mut_val *vitem = yyjson_mut_arr(doc);
        yyjson_mut_arr_add_strcpy(doc, vitem, vresults[v].qualified_name);
        yyjson_mut_arr_add_strcpy(doc, vitem, vresults[v].label);
        yyjson_mut_arr_add_strcpy(doc, vitem, vresults[v].file_path);
        yyjson_mut_arr_add_real(doc, vitem, vresults[v].score);
        yyjson_mut_arr_add_val(sem_results, vitem);
    }
    yyjson_mut_obj_add_val(doc, sem, "rows", sem_results);
    yyjson_mut_obj_add_val(doc, root, "semantic", sem);
}

typedef enum {
    SQ_RUN_OK = 0,
    SQ_RUN_TYPE_ERROR,  /* semantic_query is not an array of strings */
    SQ_RUN_STORE_ERROR, /* the vector scan itself failed */
} sq_run_status_t;

/* Run the semantic_query vector search from raw args. Sets *out_vresults /
 * *out_vcount (caller frees via cbm_store_free_vector_results when vcount>0).
 * A store without a vector table (lean index) is an empty result; a failed
 * scan is SQ_RUN_STORE_ERROR and must never be rendered as zero matches. */
static sq_run_status_t run_semantic_query_core(const char *args, cbm_store_t *store,
                                               const char *project, int materialize_limit,
                                               cbm_vector_result_t **out_vresults, int *out_vcount,
                                               bool *out_present) {
    enum { MAX_KW_SEARCH = 32 };
    *out_vresults = NULL;
    *out_vcount = 0;
    if (out_present) {
        *out_present = false;
    }
    yyjson_doc *args_doc = yyjson_read(args, strlen(args), 0);
    yyjson_val *args_root = args_doc ? yyjson_doc_get_root(args_doc) : NULL;
    yyjson_val *sq_val = args_root ? yyjson_obj_get(args_root, "semantic_query") : NULL;
    if (out_present && sq_val) {
        *out_present = true;
    }
    sq_run_status_t status = SQ_RUN_OK;
    if (sq_val && !yyjson_is_arr(sq_val)) {
        status = SQ_RUN_TYPE_ERROR;
    } else if (sq_val && yyjson_arr_size(sq_val) > 0) {
        const char *keywords[MAX_KW_SEARCH];
        int ki = extract_semantic_keywords(sq_val, keywords, MAX_KW_SEARCH);
        if (ki < 0) {
            status = SQ_RUN_TYPE_ERROR;
        } else {
            cbm_vector_result_t *vresults = NULL;
            int vcount = 0;
            int rc = cbm_store_vector_search(store, project, keywords, ki, materialize_limit,
                                             &vresults, &vcount);
            if (rc == CBM_STORE_ERR) {
                status = SQ_RUN_STORE_ERROR;
            } else if (rc == CBM_STORE_OK && vcount > 0) {
                *out_vresults = vresults;
                *out_vcount = vcount;
            }
        }
    }
    if (args_doc) {
        yyjson_doc_free(args_doc);
    }
    return status;
}

static bool search_graph_arg_present(const char *args, const char *name) {
    yyjson_doc *doc = yyjson_read(args, strlen(args), 0);
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    bool present = root && yyjson_is_obj(root) && yyjson_obj_get(root, name) != NULL;
    if (doc) {
        yyjson_doc_free(doc);
    }
    return present;
}

/* ── Tree output for search_graph ───────────────────────────────────
 * Default response encoding chooses the smaller complete direct/grouped tree
 * (compact_out.h). format:"json" keeps a stable grouped model;
 * include_connected adds a `connected` column in both encodings. */

enum { SG_MAX_EXTRA_FIELDS = 12 };

/* Internal-only node properties never emitted to agents: similarity /
 * semantic pipeline intermediates (minhash fingerprint, structural profile,
 * body-token bag). They dominate payload size and carry zero agent value. */
static bool sg_field_blocked(const char *f) {
    return strcmp(f, "fp") == 0 || strcmp(f, "sp") == 0 || strcmp(f, "bt") == 0;
}

/* Core row columns every search result already carries. Requesting one as an
 * extra `fields` entry used to emit a silent empty column (core values are
 * node columns, never in the properties JSON) — field-eval agents burned a
 * round-trip on exactly that. Drop them and teach instead. */
static bool sg_field_is_core(const char *f) {
    return strcmp(f, "qn") == 0 || strcmp(f, "qualified_name") == 0 || strcmp(f, "name") == 0 ||
           strcmp(f, "label") == 0 || strcmp(f, "file") == 0 || strcmp(f, "file_path") == 0 ||
           strcmp(f, "path") == 0 || strcmp(f, "lines") == 0 || strcmp(f, "in") == 0 ||
           strcmp(f, "out") == 0;
}

/* Parse the `fields` argument (array of property names) into out[] as
 * pointers owned by the returned doc (caller frees the doc after emission).
 * Blocked internal fields are silently dropped; core-column requests are
 * dropped too and reported via *core_requested so the emitter can hint. */
static int sg_parse_fields(const char *args, const char *out[], int max_out, yyjson_doc **out_owner,
                           bool *core_requested) {
    *out_owner = NULL;
    if (core_requested) {
        *core_requested = false;
    }
    yyjson_doc *args_doc = yyjson_read(args, strlen(args), 0);
    yyjson_val *args_root = args_doc ? yyjson_doc_get_root(args_doc) : NULL;
    yyjson_val *fv = args_root ? yyjson_obj_get(args_root, "fields") : NULL;
    if (!fv || !yyjson_is_arr(fv)) {
        if (args_doc) {
            yyjson_doc_free(args_doc);
        }
        return 0;
    }
    int n = 0;
    size_t idx = 0;
    size_t max = 0;
    yyjson_val *item;
    yyjson_arr_foreach(fv, idx, max, item) {
        const char *s = yyjson_get_str(item);
        if (!s || !s[0] || sg_field_blocked(s)) {
            continue;
        }
        if (sg_field_is_core(s)) {
            if (core_requested) {
                *core_requested = true;
            }
            continue;
        }
        if (n < max_out) {
            out[n++] = s;
        }
    }
    if (n == 0) {
        yyjson_doc_free(args_doc);
        return 0;
    }
    *out_owner = args_doc;
    return n;
}

/* Append a property as one compact-output cell. Compound values stay one
 * column by using their compact JSON representation; the cell emitter quotes
 * and escapes that representation as needed. */
static void sg_toon_property_cell(cbm_sb_t *sb, yyjson_val *v) {
    if (v && yyjson_is_str(v)) {
        cbm_tree_cell_str(sb, yyjson_get_str(v), false);
    } else if (v && yyjson_is_bool(v)) {
        cbm_tree_cell_bool(sb, yyjson_get_bool(v), false);
    } else if (v && yyjson_is_int(v)) {
        cbm_tree_cell_int(sb, yyjson_get_int(v), false);
    } else if (v && yyjson_is_real(v)) {
        cbm_tree_cell_real(sb, yyjson_get_real(v), false);
    } else if (v && !yyjson_is_null(v)) {
        char *json = yyjson_val_write(v, 0, NULL);
        cbm_tree_cell_str(sb, json ? json : "", false);
        free(json);
    } else {
        cbm_tree_cell_str(sb, "", false);
    }
}

/* "start-end" line range, or empty when the node carries no line info. */
static void sg_lines_str(char *out, size_t sz, int start, int end) {
    if (start > 0) {
        snprintf(out, sz, "%d-%d", start, end > start ? end : start);
    } else {
        out[0] = '\0';
    }
}

/* ── Tree format (Phase-2 A/B candidate) ────────────────────────────
 * Prefix-factored, file-grouped output: the shared (qn-prefix, file) pair is
 * printed ONCE per group, rows beneath carry only the short name + data
 * cells. The reconstruction rule accounts for dotless qualified names and is
 * stated once in the header so agents can copy exact join keys into follow-up
 * calls. Research basis: HDT front-coding (prefix factoring), LocAgent tree
 * ablation (tree > flat/DOT for LLM comprehension), Lost-in-Distance
 * (related rows adjacent — grouping by module does exactly that). */

/* qn-prefix = qualified_name minus its last '.'-segment. Returns length.
 * The segment is found in the base QN: a callable identity suffix (#2061)
 * stays on the row's short name, so prefix + "." + name still rebuilds it. */
size_t cbm_mcp_sg_qn_prefix_len(const char *qn, const char *name) {
    size_t last = 0;
    size_t base_len = cbm_qn_callable_base_len_named(qn, name);
    for (size_t i = 0; i < base_len; i++) {
        if (qn[i] == '.') {
            last = i;
        }
    }
    return last;
}

typedef struct {
    int returned;
    int fields_returned;
    int semantic_returned;
    bool connected_returned;
    bool core_hint_returned;
    bool budget_hit;
    bool floor_exceeded;
} sg_render_plan_t;

typedef struct {
    const cbm_vector_result_t *results;
    int total;
    int offset;
    int limit;
    bool total_exact;
    bool present;
} sg_semantic_page_t;

static bool sg_page_has_more(int total, int offset, int returned) {
    return (long long)total > (long long)offset + returned;
}

static void sg_emit_paging_tree(cbm_sb_t *sb, int total, int offset, const sg_render_plan_t *plan,
                                int requested_fields, bool connected_requested,
                                size_t max_output_bytes, bool continuation_supported,
                                bool continuation_requires_positive_limit) {
    bool rows_remain = sg_page_has_more(total, offset, plan->returned);
    bool has_more = continuation_supported && rows_remain;
    bool engine_saturated = !continuation_supported && rows_remain;
    cbm_tree_scalar_int(sb, "total", total);
    cbm_tree_scalar_int(sb, "returned", plan->returned);
    cbm_tree_scalar_bool(sb, "has_more", has_more);
    if (has_more && plan->returned > 0) {
        cbm_tree_scalar_int(sb, "next_offset", offset + plan->returned);
    } else if (has_more) {
        cbm_tree_scalar_bool(sb,
                             continuation_requires_positive_limit
                                 ? "continuation_requires_positive_limit"
                                 : "continuation_requires_higher_budget",
                             true);
    }
    bool truncated = rows_remain || plan->budget_hit;
    cbm_tree_scalar_bool(sb, "truncated", truncated);
    if (truncated) {
        cbm_tree_scalar_str(sb, "truncation_reason",
                            plan->budget_hit   ? "output_budget"
                            : engine_saturated ? "engine_limit"
                                               : "page_limit");
    }
    if (plan->budget_hit) {
        cbm_tree_scalar_int(sb, "max_output_bytes", (long long)max_output_bytes);
    }
    if (requested_fields > plan->fields_returned) {
        cbm_tree_scalar_int(sb, "fields_omitted", requested_fields - plan->fields_returned);
    }
    if (connected_requested && !plan->connected_returned) {
        cbm_tree_scalar_bool(sb, "connected_omitted", true);
    }
    if (plan->floor_exceeded) {
        cbm_tree_scalar_bool(sb, "output_budget_floor_exceeded", true);
        cbm_tree_scalar_str(sb, "hint",
                            "first identity row exceeds max_output_bytes; raise "
                            "max_output_tokens");
    }
}

static void sg_emit_paging_json(yyjson_mut_doc *doc, yyjson_mut_val *root, int total, int offset,
                                const sg_render_plan_t *plan, int requested_fields,
                                bool connected_requested, size_t max_output_bytes,
                                bool continuation_supported,
                                bool continuation_requires_positive_limit) {
    bool rows_remain = sg_page_has_more(total, offset, plan->returned);
    bool has_more = continuation_supported && rows_remain;
    bool engine_saturated = !continuation_supported && rows_remain;
    yyjson_mut_obj_add_int(doc, root, "total", total);
    yyjson_mut_obj_add_int(doc, root, "returned", plan->returned);
    yyjson_mut_obj_add_int(doc, root, "count", plan->returned);
    yyjson_mut_obj_add_bool(doc, root, "has_more", has_more);
    if (has_more && plan->returned > 0) {
        yyjson_mut_obj_add_int(doc, root, "next_offset", offset + plan->returned);
    } else if (has_more) {
        yyjson_mut_obj_add_bool(doc, root,
                                continuation_requires_positive_limit
                                    ? "continuation_requires_positive_limit"
                                    : "continuation_requires_higher_budget",
                                true);
    }
    bool truncated = rows_remain || plan->budget_hit;
    yyjson_mut_obj_add_bool(doc, root, "truncated", truncated);
    if (truncated) {
        yyjson_mut_obj_add_str(doc, root, "truncation_reason",
                               plan->budget_hit   ? "output_budget"
                               : engine_saturated ? "engine_limit"
                                                  : "page_limit");
    }
    if (plan->budget_hit) {
        yyjson_mut_obj_add_uint(doc, root, "max_output_bytes", max_output_bytes);
    }
    if (requested_fields > plan->fields_returned) {
        yyjson_mut_obj_add_int(doc, root, "fields_omitted",
                               requested_fields - plan->fields_returned);
    }
    if (connected_requested && !plan->connected_returned) {
        yyjson_mut_obj_add_bool(doc, root, "connected_omitted", true);
    }
    if (plan->floor_exceeded) {
        yyjson_mut_obj_add_bool(doc, root, "output_budget_floor_exceeded", true);
        yyjson_mut_obj_add_str(doc, root, "hint",
                               "first identity row exceeds max_output_bytes; raise "
                               "max_output_tokens");
    }
}

static bool sg_semantic_has_remaining_rows(const sg_semantic_page_t *semantic, int returned) {
    return semantic && sg_page_has_more(semantic->total, semantic->offset, returned);
}

/* semantic_offset is deliberately bounded: vector ranking certifies an
 * ordered prefix, so an unbounded offset would turn one tiny MCP request into
 * unbounded materialization. A continuation is usable only when the next
 * offset is accepted by the public schema/runtime. */
static bool sg_semantic_engine_saturated(const sg_semantic_page_t *semantic, int returned) {
    return sg_semantic_has_remaining_rows(semantic, returned) && returned > 0 &&
           (long long)semantic->offset + returned > MCP_QUERY_MAX_VISIBLE_ROWS;
}

static bool sg_semantic_has_more(const sg_semantic_page_t *semantic, int returned) {
    return sg_semantic_has_remaining_rows(semantic, returned) &&
           !sg_semantic_engine_saturated(semantic, returned);
}

static void sg_emit_semantic_paging_tree(cbm_sb_t *sb, const sg_semantic_page_t *semantic,
                                         int returned) {
    bool saturated = sg_semantic_engine_saturated(semantic, returned);
    bool has_more = sg_semantic_has_more(semantic, returned);
    cbm_tree_scalar_int(sb, "semantic_total", semantic->total);
    cbm_tree_scalar_str(sb, "semantic_total_relation",
                        semantic->total_exact && !saturated ? "eq" : "gte");
    cbm_tree_scalar_int(sb, "semantic_returned", returned);
    cbm_tree_scalar_bool(sb, "semantic_has_more", has_more);
    if (has_more && returned > 0) {
        cbm_tree_scalar_int(sb, "semantic_next_offset", semantic->offset + returned);
    } else if (has_more) {
        cbm_tree_scalar_bool(sb,
                             semantic->limit == 0 ? "semantic_continuation_requires_positive_limit"
                                                  : "semantic_continuation_requires_higher_budget",
                             true);
    }
    if (saturated) {
        cbm_tree_scalar_bool(sb, "semantic_engine_saturated", true);
        cbm_tree_scalar_bool(sb, "semantic_continuation_unavailable", true);
    }
}

static void sg_emit_semantic_paging_json(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                         const sg_semantic_page_t *semantic, int returned) {
    bool saturated = sg_semantic_engine_saturated(semantic, returned);
    bool has_more = sg_semantic_has_more(semantic, returned);
    yyjson_mut_obj_add_int(doc, root, "semantic_total", semantic->total);
    yyjson_mut_obj_add_str(doc, root, "semantic_total_relation",
                           semantic->total_exact && !saturated ? "eq" : "gte");
    yyjson_mut_obj_add_int(doc, root, "semantic_returned", returned);
    yyjson_mut_obj_add_bool(doc, root, "semantic_has_more", has_more);
    if (has_more && returned > 0) {
        yyjson_mut_obj_add_int(doc, root, "semantic_next_offset", semantic->offset + returned);
    } else if (has_more) {
        yyjson_mut_obj_add_bool(doc, root,
                                semantic->limit == 0
                                    ? "semantic_continuation_requires_positive_limit"
                                    : "semantic_continuation_requires_higher_budget",
                                true);
    }
    if (saturated) {
        yyjson_mut_obj_add_bool(doc, root, "semantic_engine_saturated", true);
        yyjson_mut_obj_add_bool(doc, root, "semantic_continuation_unavailable", true);
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
char *cbm_mcp_render_semantic_paging_for_testing(int total, int offset, int returned, int limit,
                                                 bool total_exact, bool json_format) {
    sg_semantic_page_t semantic = {
        .total = total,
        .offset = offset,
        .limit = limit,
        .total_exact = total_exact,
        .present = true,
    };
    if (!json_format) {
        cbm_sb_t sb;
        cbm_sb_init(&sb);
        sg_emit_semantic_paging_tree(&sb, &semantic, returned);
        sg_render_plan_t plan = {.returned = returned, .semantic_returned = returned};
        sg_emit_paging_tree(&sb, total, offset, &plan, 0, false, SIZE_MAX,
                            !sg_semantic_engine_saturated(&semantic, returned), false);
        return cbm_sb_finish(&sb);
    }

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    sg_emit_semantic_paging_json(doc, root, &semantic, returned);
    sg_render_plan_t plan = {.returned = returned, .semantic_returned = returned};
    sg_emit_paging_json(doc, root, total, offset, &plan, 0, false, SIZE_MAX,
                        !sg_semantic_engine_saturated(&semantic, returned), false);
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return json;
}
#endif

static void emit_search_results_ids_tree(cbm_sb_t *sb, const cbm_search_output_t *out,
                                         int returned) {
    static const char *const id_cols[] = {"qn"};
    cbm_tree_table_header(sb, "results", returned, id_cols, 1);
    for (int i = 0; i < returned; i++) {
        cbm_tree_row_begin(sb);
        cbm_tree_cell_str(sb, out->results[i].node.qualified_name, true);
        cbm_tree_row_end(sb);
    }
}

static void emit_search_results_ids_json(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                         const cbm_search_output_t *out, int returned) {
    yyjson_mut_val *cols = yyjson_mut_arr(doc);
    yyjson_mut_arr_add_str(doc, cols, "qn");
    yyjson_mut_obj_add_val(doc, root, "cols", cols);
    yyjson_mut_val *rows = yyjson_mut_arr(doc);
    for (int i = 0; i < returned; i++) {
        yyjson_mut_val *row = yyjson_mut_arr(doc);
        yyjson_mut_arr_add_strcpy(
            doc, row,
            out->results[i].node.qualified_name ? out->results[i].node.qualified_name : "");
        yyjson_mut_arr_add_val(rows, row);
    }
    yyjson_mut_obj_add_val(doc, root, "rows", rows);
}

static void emit_search_results_grouped_tree(cbm_sb_t *sb, const cbm_search_output_t *out,
                                             const char *const *fields, int nfields,
                                             cbm_store_t *store, const char *relationship,
                                             bool include_connected, int returned) {
    cbm_sb_append(sb, "results: ");
    char count_buf[CBM_SZ_32];
    snprintf(count_buf, sizeof(count_buf), "%d", returned);
    cbm_sb_append(sb, count_buf);
    cbm_sb_append(sb, "  (rows: name label lines in out");
    for (int f = 0; f < nfields; f++) {
        cbm_sb_append(sb, " ");
        cbm_sb_append(sb, fields[f]);
    }
    if (include_connected) {
        cbm_sb_append(sb, " connected");
    }
    cbm_sb_append(sb, "; group prefix \"-\" means empty; "
                      "qn = prefix empty ? name : prefix + \".\" + name)\n");

    char *previous_prefix = NULL;
    char *previous_file = NULL;
    for (int i = 0; i < returned; i++) {
        const cbm_search_result_t *sr = &out->results[i];
        const char *qn = sr->node.qualified_name ? sr->node.qualified_name : "";
        const char *file = sr->node.file_path ? sr->node.file_path : "";
        size_t plen = cbm_mcp_sg_qn_prefix_len(qn, sr->node.name);
        bool same_group = previous_prefix && strlen(previous_prefix) == plen &&
                          memcmp(previous_prefix, qn, plen) == 0 && previous_file &&
                          strcmp(previous_file, file) == 0;
        if (!same_group) {
            free(previous_prefix);
            free(previous_file);
            previous_prefix = cbm_strndup(qn, plen);
            previous_file = cbm_mcp_heap_strdup(file);
            cbm_tree_cell_str(sb, previous_prefix ? previous_prefix : "", true);
            cbm_sb_append(sb, " (");
            cbm_tree_cell_str(sb, previous_file ? previous_file : "", true);
            cbm_sb_append(sb, "):\n");
        }
        const char *shortname = plen ? qn + plen + 1 : qn;
        char lines[CBM_SZ_32];
        sg_lines_str(lines, sizeof(lines), sr->node.start_line, sr->node.end_line);
        cbm_sb_append(sb, "  ");
        cbm_tree_cell_str(sb, shortname, true);
        cbm_tree_cell_str(sb, sr->node.label ? sr->node.label : "", false);
        cbm_tree_cell_str(sb, lines, false);
        cbm_tree_cell_int(sb, sr->in_degree, false);
        cbm_tree_cell_int(sb, sr->out_degree, false);
        /* Extra property columns (fields param). Routed through the shared
         * cell emitters so values with spaces (signatures, docstrings) are
         * QUOTED — a raw append would shift every following column. Missing
         * values emit as "-" (the emitter's empty-cell placeholder). */
        if (nfields > 0) {
            yyjson_doc *pd =
                (sr->node.properties_json && sr->node.properties_json[0])
                    ? yyjson_read(sr->node.properties_json, strlen(sr->node.properties_json), 0)
                    : NULL;
            yyjson_val *pr = pd ? yyjson_doc_get_root(pd) : NULL;
            for (int f = 0; f < nfields; f++) {
                yyjson_val *v = (pr && yyjson_is_obj(pr)) ? yyjson_obj_get(pr, fields[f]) : NULL;
                sg_toon_property_cell(sb, v);
            }
            if (pd) {
                yyjson_doc_free(pd);
            }
        }
        if (include_connected && sr->node.id > 0) {
            char *joined = enrich_connected_joined(store, sr->node.id, relationship);
            cbm_tree_cell_str(sb, joined ? joined : "", false); /* empty emits "-" */
            free(joined);
        }
        cbm_sb_append(sb, "\n");
    }
    free(previous_prefix);
    free(previous_file);
}

/* The grouped search shape is excellent when rows share a module/file, but its
 * reconstruction rule and group headers are pure overhead for a singleton or
 * a scatter of unrelated rows. The common, no-extra-fields path can be
 * represented as a regular table, so render both byte-for-byte and keep the
 * smaller lossless form. Extra property/connected columns retain the grouped
 * emitter because their cells are dynamically typed. */
static char *render_search_results_flat_tree(const cbm_search_output_t *out, int returned) {
    static const char *const cols[] = {"qn", "label", "file", "lines", "in", "out"};
    static const bool string_cols[] = {true, true, true, true, false, false};
    static const bool prefix_cols[] = {true, false, true, false, false, false};
    enum { COLS = 6, CELL_TEXTS = 3 };
    if (returned == 0) {
        cbm_sb_t empty;
        cbm_sb_init(&empty);
        cbm_tree_table_header(&empty, "results", 0, cols, COLS);
        return cbm_sb_finish(&empty);
    }
    if (returned < 0 || (size_t)returned > (size_t)-1 / (COLS * sizeof(char *)) ||
        (size_t)returned > (size_t)-1 / (CELL_TEXTS * CBM_SZ_32)) {
        return NULL;
    }
    const char **cells = calloc((size_t)returned * COLS, sizeof(*cells));
    char *text = calloc((size_t)returned * CELL_TEXTS, CBM_SZ_32);
    if (!cells || !text) {
        free(cells);
        free(text);
        return NULL;
    }
    for (int i = 0; i < returned; i++) {
        const cbm_search_result_t *sr = &out->results[i];
        char *lines = text + (size_t)(i * CELL_TEXTS) * CBM_SZ_32;
        char *in_degree = lines + CBM_SZ_32;
        char *out_degree = in_degree + CBM_SZ_32;
        sg_lines_str(lines, CBM_SZ_32, sr->node.start_line, sr->node.end_line);
        snprintf(in_degree, CBM_SZ_32, "%d", sr->in_degree);
        snprintf(out_degree, CBM_SZ_32, "%d", sr->out_degree);
        cells[(size_t)i * COLS] = sr->node.qualified_name ? sr->node.qualified_name : "";
        cells[(size_t)i * COLS + 1U] = sr->node.label ? sr->node.label : "";
        cells[(size_t)i * COLS + 2U] = sr->node.file_path ? sr->node.file_path : "";
        cells[(size_t)i * COLS + 3U] = lines;
        cells[(size_t)i * COLS + 4U] = in_degree;
        cells[(size_t)i * COLS + 5U] = out_degree;
    }
    cbm_sb_t flat;
    cbm_sb_init(&flat);
    cbm_tree_table_rows_profiled(&flat, "results", returned, cols, COLS, cells, string_cols,
                                 prefix_cols);
    char *rendered = cbm_sb_finish(&flat);
    free(cells);
    free(text);
    return rendered;
}

static void emit_search_results_tree(cbm_sb_t *sb, const cbm_search_output_t *out,
                                     const char *const *fields, int nfields, cbm_store_t *store,
                                     const char *relationship, bool include_connected,
                                     int returned) {
    cbm_sb_t grouped;
    cbm_sb_init(&grouped);
    emit_search_results_grouped_tree(&grouped, out, fields, nfields, store, relationship,
                                     include_connected, returned);
    char *grouped_text = cbm_sb_finish(&grouped);
    char *flat_text =
        nfields == 0 && !include_connected ? render_search_results_flat_tree(out, returned) : NULL;
    if (flat_text && (!grouped_text || strlen(flat_text) < strlen(grouped_text))) {
        cbm_sb_append(sb, flat_text);
    } else if (grouped_text) {
        cbm_sb_append(sb, grouped_text);
    }
    free(flat_text);
    free(grouped_text);
}

/* json-stringified tree: the SAME grouped model as the text tree, serialized
 * as JSON for agents that need structured parsing — groups with a shared
 * (qn_prefix, file) and column-ordered row ARRAYS (never per-row key
 * envelopes; that legacy shape was 84% key overhead). */
static void emit_search_results_tree_json(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                          const cbm_search_output_t *out, const char *const *fields,
                                          int nfields, cbm_store_t *store, const char *relationship,
                                          bool include_connected, int returned) {
    yyjson_mut_obj_add_str(doc, root, "qn_rule",
                           "qn = qn_prefix == \"\" ? name : qn_prefix + \".\" + name");
    yyjson_mut_val *cols = yyjson_mut_arr(doc);
    static const char *const col_names[] = {"name", "label", "lines", "in", "out"};
    for (size_t i = 0; i < sizeof(col_names) / sizeof(col_names[0]); i++) {
        yyjson_mut_arr_add_str(doc, cols, col_names[i]);
    }
    for (int f = 0; f < nfields; f++) {
        yyjson_mut_arr_add_strcpy(doc, cols, fields[f]);
    }
    if (include_connected) {
        yyjson_mut_arr_add_str(doc, cols, "connected");
    }
    yyjson_mut_obj_add_val(doc, root, "cols", cols);
    yyjson_mut_val *groups = yyjson_mut_arr(doc);
    yyjson_mut_val *cur = NULL;
    yyjson_mut_val *cur_rows = NULL;
    char *previous_prefix = NULL;
    char *previous_file = NULL;
    for (int i = 0; i < returned; i++) {
        const cbm_search_result_t *sr = &out->results[i];
        const char *qn = sr->node.qualified_name ? sr->node.qualified_name : "";
        const char *file = sr->node.file_path ? sr->node.file_path : "";
        size_t plen = cbm_mcp_sg_qn_prefix_len(qn, sr->node.name);
        bool same_group = previous_prefix && strlen(previous_prefix) == plen &&
                          memcmp(previous_prefix, qn, plen) == 0 && previous_file &&
                          strcmp(previous_file, file) == 0;
        if (!same_group) {
            free(previous_prefix);
            free(previous_file);
            previous_prefix = cbm_strndup(qn, plen);
            previous_file = cbm_mcp_heap_strdup(file);
            cur = yyjson_mut_obj(doc);
            yyjson_mut_obj_add_strncpy(doc, cur, "qn_prefix", qn, plen);
            yyjson_mut_obj_add_strcpy(doc, cur, "file", file);
            cur_rows = yyjson_mut_arr(doc);
            yyjson_mut_obj_add_val(doc, cur, "rows", cur_rows);
            yyjson_mut_arr_add_val(groups, cur);
        }
        char lines[CBM_SZ_32];
        sg_lines_str(lines, sizeof(lines), sr->node.start_line, sr->node.end_line);
        yyjson_mut_val *row = yyjson_mut_arr(doc);
        yyjson_mut_arr_add_strcpy(doc, row, plen ? qn + plen + 1 : qn);
        yyjson_mut_arr_add_strcpy(doc, row, sr->node.label ? sr->node.label : "");
        yyjson_mut_arr_add_strcpy(doc, row, lines);
        yyjson_mut_arr_add_int(doc, row, sr->in_degree);
        yyjson_mut_arr_add_int(doc, row, sr->out_degree);
        if (nfields > 0) {
            yyjson_doc *pd =
                (sr->node.properties_json && sr->node.properties_json[0])
                    ? yyjson_read(sr->node.properties_json, strlen(sr->node.properties_json), 0)
                    : NULL;
            yyjson_val *pr = pd ? yyjson_doc_get_root(pd) : NULL;
            for (int f = 0; f < nfields; f++) {
                yyjson_val *v = (pr && yyjson_is_obj(pr)) ? yyjson_obj_get(pr, fields[f]) : NULL;
                yyjson_mut_val *copy =
                    (v && !yyjson_is_null(v)) ? yyjson_val_mut_copy(doc, v) : NULL;
                if (copy) {
                    yyjson_mut_arr_add_val(row, copy);
                } else {
                    yyjson_mut_arr_add_null(doc, row);
                }
            }
            if (pd) {
                yyjson_doc_free(pd);
            }
        }
        if (include_connected && sr->node.id > 0) {
            yyjson_mut_arr_add_val(row, enrich_connected(doc, store, sr->node.id, relationship));
        }
        yyjson_mut_arr_add_val(cur_rows, row);
    }
    free(previous_prefix);
    free(previous_file);
    yyjson_mut_obj_add_val(doc, root, "groups", groups);
}

/* Emit semantic vector-search results as a TOON table. */
static void emit_semantic_results_toon(cbm_sb_t *sb, const cbm_vector_result_t *vresults,
                                       int returned) {
    static const char *const cols[] = {"qn", "label", "file", "score"};
    cbm_tree_table_header(sb, "semantic", returned, cols, 4);
    for (int v = 0; v < returned; v++) {
        cbm_tree_row_begin(sb);
        cbm_tree_cell_str(sb, vresults[v].qualified_name, true);
        cbm_tree_cell_str(sb, vresults[v].label, false);
        cbm_tree_cell_str(sb, vresults[v].file_path, false);
        cbm_tree_cell_real(sb, vresults[v].score, false);
        cbm_tree_row_end(sb);
    }
}

static char *sg_render_payload(bool json_format, const cbm_search_output_t *out, int offset,
                               const char *const *fields, int requested_fields, cbm_store_t *store,
                               const char *relationship, bool connected_requested, bool detail_ids,
                               const sg_semantic_page_t *semantic, bool semantic_only,
                               const char *diagnostic_hint, const sg_render_plan_t *plan,
                               size_t max_output_bytes) {
    sg_render_plan_t meta_plan = *plan;
    int page_total = semantic_only ? semantic->total : out->total;
    int page_offset = semantic_only ? semantic->offset : offset;
    if (semantic_only) {
        meta_plan.returned = plan->semantic_returned;
    }
    bool continuation_supported =
        !semantic_only || !sg_semantic_engine_saturated(semantic, plan->semantic_returned);

    if (!json_format) {
        cbm_sb_t sb;
        cbm_sb_init(&sb);
        if (!semantic_only) {
            if (detail_ids) {
                emit_search_results_ids_tree(&sb, out, plan->returned);
            } else {
                emit_search_results_tree(&sb, out, fields, plan->fields_returned, store,
                                         relationship, plan->connected_returned, plan->returned);
            }
        }
        if (semantic->present) {
            sg_emit_semantic_paging_tree(&sb, semantic, plan->semantic_returned);
            emit_semantic_results_toon(&sb, semantic->results, plan->semantic_returned);
        }
        if (plan->core_hint_returned && diagnostic_hint) {
            cbm_tree_scalar_str(&sb, "hint", diagnostic_hint);
        }
        sg_emit_paging_tree(&sb, page_total, page_offset, &meta_plan, requested_fields,
                            connected_requested, max_output_bytes, continuation_supported,
                            semantic_only && semantic->limit == 0);
        return cbm_sb_finish(&sb);
    }

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    if (!semantic_only) {
        if (detail_ids) {
            emit_search_results_ids_json(doc, root, out, plan->returned);
        } else {
            emit_search_results_tree_json(doc, root, out, fields, plan->fields_returned, store,
                                          relationship, plan->connected_returned, plan->returned);
        }
    } else {
        /* The structured shape stays stable for semantic-only calls: an empty
         * groups array rather than an absent structural section. */
        yyjson_mut_obj_add_val(doc, root, "groups", yyjson_mut_arr(doc));
    }
    if (semantic->present) {
        sg_emit_semantic_paging_json(doc, root, semantic, plan->semantic_returned);
        emit_semantic_results(doc, root, semantic->results, plan->semantic_returned);
    }
    if (plan->core_hint_returned && diagnostic_hint) {
        yyjson_mut_obj_add_strcpy(doc, root, "hint", diagnostic_hint);
    }
    sg_emit_paging_json(doc, root, page_total, page_offset, &meta_plan, requested_fields,
                        connected_requested, max_output_bytes, continuation_supported,
                        semantic_only && semantic->limit == 0);
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return json;
}

static char *sg_budget_floor(bool json_format, int total, int offset,
                             const sg_semantic_page_t *semantic, size_t max_output_bytes,
                             bool semantic_only) {
    sg_render_plan_t floor = {
        .returned = 0,
        .fields_returned = 0,
        .semantic_returned = 0,
        .connected_returned = false,
        .core_hint_returned = false,
        .budget_hit = true,
        .floor_exceeded = true,
    };
    int page_total = semantic_only ? semantic->total : total;
    int page_offset = semantic_only ? semantic->offset : offset;
    if (!json_format) {
        cbm_sb_t sb;
        cbm_sb_init(&sb);
        if (semantic->present) {
            sg_emit_semantic_paging_tree(&sb, semantic, 0);
        }
        sg_emit_paging_tree(&sb, page_total, page_offset, &floor, 0, false, max_output_bytes, true,
                            semantic_only && semantic->limit == 0);
        return cbm_sb_finish(&sb);
    }
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    if (semantic->present) {
        sg_emit_semantic_paging_json(doc, root, semantic, 0);
    }
    sg_emit_paging_json(doc, root, page_total, page_offset, &floor, 0, false, max_output_bytes,
                        true, semantic_only && semantic->limit == 0);
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return json;
}

char *cbm_mcp_handle_search_graph(cbm_mcp_server_t *srv, const char *args) {
    /* Inner phase split: every tool leaks the same ~4 MB per request, so the
     * retainer is in what the handlers share -- store resolution or the query
     * itself. These marks separate the two. */
    cbm_mem_phase_mark("handler.args");
    char *project = cbm_mcp_get_project_arg(args);
    cbm_mem_phase_mark("handler.resolve_store");
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    cbm_mem_phase_mark("handler.body");
    REQUIRE_STORE(store, project);

    char *not_indexed = cbm_mcp_verify_project_indexed(store, project);
    if (not_indexed) {
        free(project);
        return not_indexed;
    }

    /* Response encoding: the default tree chooses direct/grouped by serialized
     * size; format:"json" keeps the stable grouped model. The token argument
     * becomes a deterministic byte ceiling: tokenizers differ, bytes do not. */
    char *format_arg = cbm_mcp_get_string_arg(args, "format");
    bool json_format = format_arg && strcmp(format_arg, "json") == 0;
    free(format_arg);
    int limit = cbm_mcp_get_int_arg(args, "limit", CBM_DEFAULT_SEARCH_LIMIT);
    if (limit < 1) {
        limit = 1;
    } else if (limit > 500) {
        limit = 500;
    }
    int offset = cbm_mcp_get_int_arg(args, "offset", 0);
    if (offset < 0) {
        offset = 0;
    }
    int semantic_limit = cbm_mcp_get_int_arg(args, "semantic_limit", CBM_DEFAULT_SEARCH_LIMIT);
    if (semantic_limit < 0) {
        semantic_limit = 0;
    } else if (semantic_limit > 500) {
        semantic_limit = 500;
    }
    int semantic_offset = cbm_mcp_get_int_arg(args, "semantic_offset", 0);
    if (semantic_offset < 0) {
        semantic_offset = 0;
    } else if (semantic_offset > MCP_QUERY_MAX_VISIBLE_ROWS) {
        free(project);
        return cbm_mcp_text_result(
            "semantic_offset maximum is 99998 — semantic ranking is resource-bounded; "
            "continue only with a semantic_next_offset emitted by search_graph.",
            true);
    }
    /* One ranked hit beyond the requested semantic page makes has_more
     * deterministic. Keeping the prefix through that lookahead also lets a
     * budget-trimmed page resume at offset + rows actually emitted. */
    int semantic_materialize_limit = semantic_offset + semantic_limit + 1;
    int max_output_tokens = cbm_mcp_get_int_arg(args, "max_output_tokens", 3200);
    if (max_output_tokens < 128) {
        max_output_tokens = 128;
    } else if (max_output_tokens > 1000000) {
        max_output_tokens = 1000000;
    }
    size_t max_output_bytes =
        (size_t)max_output_tokens * (size_t)MCP_OUTPUT_BYTES_PER_TOKEN_ESTIMATE;

    /* BM25 path: if `query` is set, run FTS5 full-text search with ranking
     * and return early. If FTS5 is unavailable or the query is empty after
     * tokenization, fall through to the regex path. */
    char *query = cbm_mcp_get_string_arg(args, "query");
    if (query && search_graph_arg_present(args, "semantic_query")) {
        free(query);
        free(project);
        return cbm_mcp_text_result(
            "query and semantic_query are mutually exclusive — use query for BM25 full-text "
            "ranking or semantic_query for vector ranking, then issue a separate request for "
            "the other mode.",
            true);
    }
    if (query && query[0]) {
        char *q_file_pattern = cbm_mcp_get_string_arg(args, "file_pattern");
        char *q_label = cbm_mcp_get_string_arg(args, "label");
        char q_kind_buf[CBM_SZ_256];
        char q_ns_buf[CBM_SZ_256];
        const char *q_kind = cbm_mcp_string_arg_buf(args, "kind", q_kind_buf, sizeof(q_kind_buf));
        const char *q_ns = cbm_mcp_string_arg_buf(args, "namespace", q_ns_buf, sizeof(q_ns_buf));
        char *bm25_json = bm25_search(store, project, query, q_file_pattern, q_label, q_kind, q_ns,
                                      limit, offset, !json_format, max_output_bytes);
        free(q_file_pattern);
        free(q_label);
        if (bm25_json) {
            free(query);
            free(project);
            char *result = cbm_mcp_text_result(bm25_json, false);
            free(bm25_json);
            return result;
        }
    }
    free(query);

    char *label = cbm_mcp_get_string_arg(args, "label");
    char kind_buf[CBM_SZ_256];
    char ns_buf[CBM_SZ_256];
    const char *kind_arg = cbm_mcp_string_arg_buf(args, "kind", kind_buf, sizeof(kind_buf));
    const char *ns_arg = cbm_mcp_string_arg_buf(args, "namespace", ns_buf, sizeof(ns_buf));
    char *name_pattern = cbm_mcp_get_string_arg(args, "name_pattern");
    char *qn_pattern = cbm_mcp_get_string_arg(args, "qn_pattern");
    char *file_pattern = cbm_mcp_get_string_arg(args, "file_pattern");
    char *relationship = cbm_mcp_get_string_arg(args, "relationship");
    bool exclude_entry_points = cbm_mcp_get_bool_arg(args, "exclude_entry_points");
    bool include_connected = cbm_mcp_get_bool_arg(args, "include_connected");
    int min_degree = cbm_mcp_get_int_arg(args, "min_degree", CBM_NOT_FOUND);
    int max_degree = cbm_mcp_get_int_arg(args, "max_degree", CBM_NOT_FOUND);

    if (relationship && !validate_edge_type(relationship)) {
        free(project);
        free(label);
        free(name_pattern);
        free(qn_pattern);
        free(file_pattern);
        free(relationship);
        return cbm_mcp_text_result("relationship must be uppercase letters and underscores", true);
    }

    cbm_search_params_t params = {
        .project = project,
        .label = label,
        .name_pattern = name_pattern,
        .qn_pattern = qn_pattern,
        .file_pattern = file_pattern,
        .relationship = relationship,
        .exclude_entry_points = exclude_entry_points,
        .include_connected = include_connected,
        .limit = limit,
        .offset = offset,
        .min_degree = min_degree,
        .max_degree = max_degree,
        .kind = kind_arg,
        .namespace_name = ns_arg,
    };
    const char *fields[SG_MAX_EXTRA_FIELDS];
    yyjson_doc *fields_owner = NULL;
    bool core_fields_requested = false;
    int nfields =
        sg_parse_fields(args, fields, SG_MAX_EXTRA_FIELDS, &fields_owner, &core_fields_requested);
    char *detail_arg = cbm_mcp_get_string_arg(args, "detail");
    bool detail_ids = detail_arg && strcmp(detail_arg, "ids") == 0;
    free(detail_arg);

    cbm_vector_result_t *vresults = NULL;
    int vcount = 0;
    bool sq_present = false;
    sq_run_status_t sq_status = run_semantic_query_core(
        args, store, project, semantic_materialize_limit, &vresults, &vcount, &sq_present);
    if (sq_status != SQ_RUN_OK) {
        if (fields_owner) {
            yyjson_doc_free(fields_owner);
        }
        free(project);
        free(label);
        free(name_pattern);
        free(qn_pattern);
        free(file_pattern);
        free(relationship);
        if (sq_status == SQ_RUN_STORE_ERROR) {
            return cbm_mcp_text_result(
                "semantic search failed: the vector index could not be scanned — see the "
                "server log for the SQLite error; reindex the project if it persists.",
                true);
        }
        return cbm_mcp_text_result(
            "semantic_query must be an array of keyword strings, e.g. "
            "[\"send\",\"pubsub\",\"publish\"] — not a single string, and every element "
            "must be a string. Split your query into individual keywords; each is scored "
            "independently via per-keyword min-cosine.",
            true);
    }

    int semantic_available = vcount > semantic_offset ? vcount - semantic_offset : 0;
    int semantic_page_count =
        semantic_available < semantic_limit ? semantic_available : semantic_limit;
    sg_semantic_page_t semantic = {
        .results = semantic_page_count > 0 ? vresults + semantic_offset : NULL,
        .total = vcount,
        .offset = semantic_offset,
        .limit = semantic_limit,
        .total_exact = vcount < semantic_materialize_limit,
        .present = sq_present,
    };

    /* Semantic-only calls must not prepend an unrelated, unfiltered symbol
     * page. Combined calls retain both independently ranked result sets. */
    bool has_filters = label || name_pattern || qn_pattern || file_pattern || relationship ||
                       exclude_entry_points || min_degree != CBM_NOT_FOUND ||
                       max_degree != CBM_NOT_FOUND;
    bool semantic_only = sq_present && !has_filters;
    cbm_search_output_t out = {0};
    char search_error[CBM_SZ_512] = "";
    bool basic_pattern = !sq_present && !include_connected && !relationship &&
                         !exclude_entry_points && min_degree < 0 && max_degree < 0 &&
                         !(kind_arg && kind_arg[0]) && !(ns_arg && ns_arg[0]);
    int search_status = CBM_STORE_OK;
    if (!semantic_only) {
        search_status = basic_pattern ? cbm_store_search_pattern(store, &params, &out)
                                      : cbm_store_search(store, &params, &out);
    }
    if (search_status != CBM_STORE_OK) {
        /* A refused or invalid regex aborts the row scan inside SQLite; the
         * store's reason is the caller's only hint about the pattern. */
        snprintf(search_error, sizeof(search_error), "search_graph: %s", cbm_store_error(store));
    }

    const char *diagnostic_hint = NULL;
    if (semantic_only && vcount == 0) {
        diagnostic_hint = "No semantic matches; use a moderate/full index or broader keywords.";
    } else if (!semantic_only && out.total == 0) {
        if (has_filters) {
            diagnostic_hint =
                "No results match the current filters; broaden or remove filters and retry.";
        }
    } else if (core_fields_requested) {
        diagnostic_hint = "Core qn/name/label/file/lines fields are already present.";
    }

    int requested_fields = detail_ids ? 0 : nfields;
    sg_render_plan_t plan = {
        .returned = out.count,
        .fields_returned = requested_fields,
        .semantic_returned = semantic_page_count,
        .connected_returned = !detail_ids && include_connected,
        .core_hint_returned = diagnostic_hint != NULL,
        .budget_hit = false,
        .floor_exceeded = false,
    };

    char *payload = NULL;
    for (;;) {
        payload =
            sg_render_payload(json_format, &out, offset, fields, requested_fields, store,
                              relationship, !detail_ids && include_connected, detail_ids, &semantic,
                              semantic_only, diagnostic_hint, &plan, max_output_bytes);
        if (!payload || strlen(payload) <= max_output_bytes) {
            break;
        }
        free(payload);
        payload = NULL;
        plan.budget_hit = true;

        /* Preserve core graph answers in their stable ranked/name order.
         * Diagnostics and opt-in enrichment yield first, then whole lower-
         * ranked rows. No identifier, path, or field value is byte-sliced. */
        if (plan.core_hint_returned) {
            plan.core_hint_returned = false;
        } else if (plan.connected_returned) {
            plan.connected_returned = false;
        } else if (plan.fields_returned > 0) {
            plan.fields_returned--;
        } else if (plan.semantic_returned > 0) {
            plan.semantic_returned--;
        } else if (plan.returned > 0) {
            plan.returned--;
        } else {
            break;
        }
    }

    bool identity_available = out.count > 0 || semantic_page_count > 0;
    bool identity_returned = plan.returned > 0 || plan.semantic_returned > 0;
    if (!payload || strlen(payload) > max_output_bytes ||
        (identity_available && plan.budget_hit && !identity_returned)) {
        free(payload);
        payload = sg_budget_floor(json_format, out.total, offset, &semantic, max_output_bytes,
                                  semantic_only);
    }

    if (vcount > 0) {
        cbm_store_free_vector_results(vresults, vcount);
    }
    if (fields_owner) {
        yyjson_doc_free(fields_owner);
    }
    cbm_store_search_free(&out);
    free(project);
    free(label);
    free(name_pattern);
    free(qn_pattern);
    free(file_pattern);
    free(relationship);

    char *result = search_error[0]
                       ? cbm_mcp_text_result(search_error, true)
                       : cbm_mcp_text_result(payload ? payload : "out of memory", payload == NULL);
    free(payload);
    return result;
}

typedef struct {
    char generation[QUERY_GRAPH_GENERATION_CAP];
    uint64_t params_hash;
    char result_digest[QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN + 1];
    int offset;
} query_graph_cursor_t;

typedef struct {
    const char *generation;
    uint64_t params_hash;
    const char *result_digest;
    bool can_mint;
} query_graph_cursor_context_t;

static void query_graph_sha_u64(cbm_sha256_ctx *sha, uint64_t value) {
    uint8_t bytes[8];
    for (int index = 7; index >= 0; index--) {
        bytes[index] = (uint8_t)(value & 0xffU);
        value >>= 8U;
    }
    cbm_sha256_update(sha, bytes, sizeof(bytes));
}

static void query_graph_sha_field(cbm_sha256_ctx *sha, const char *value) {
    const uint8_t present = value ? 1U : 0U;
    cbm_sha256_update(sha, &present, sizeof(present));
    if (!value) {
        return;
    }
    size_t length = strlen(value);
    query_graph_sha_u64(sha, (uint64_t)length);
    cbm_sha256_update(sha, value, length);
}

static void query_graph_digest_hex(const uint8_t digest[CBM_SHA256_DIGEST_LEN],
                                   char out[CBM_SHA256_HEX_LEN + 1]) {
    static const char hex[] = "0123456789abcdef";
    for (int index = 0; index < CBM_SHA256_DIGEST_LEN; index++) {
        out[index * 2] = hex[digest[index] >> 4U];
        out[index * 2 + 1] = hex[digest[index] & 0x0fU];
    }
    out[CBM_SHA256_HEX_LEN] = '\0';
}

static uint64_t query_graph_params_hash(const char *project, const char *query, const char *graph) {
    static const char domain[] = "cbm.query_graph.params.v1";
    cbm_sha256_ctx sha;
    cbm_sha256_init(&sha);
    cbm_sha256_update(&sha, domain, sizeof(domain));
    query_graph_sha_field(&sha, project);
    query_graph_sha_field(&sha, query);
    query_graph_sha_field(&sha, graph);
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(&sha, digest);
    uint64_t hash = 0;
    for (int index = 0; index < 8; index++) {
        hash = (hash << 8U) | digest[index];
    }
    return hash;
}

static void query_graph_result_digest(const cbm_cypher_result_t *result,
                                      char out[CBM_SHA256_HEX_LEN + 1]) {
    static const char domain[] = "cbm.query_graph.materialization.v1";
    cbm_sha256_ctx sha;
    cbm_sha256_init(&sha);
    cbm_sha256_update(&sha, domain, sizeof(domain));
    query_graph_sha_u64(&sha, (uint64_t)result->col_count);
    query_graph_sha_u64(&sha, (uint64_t)result->row_count);
    const uint8_t truncated = result->truncated ? 1U : 0U;
    cbm_sha256_update(&sha, &truncated, sizeof(truncated));
    query_graph_sha_field(&sha, result->warning);
    for (int column = 0; column < result->col_count; column++) {
        query_graph_sha_field(&sha, result->columns ? result->columns[column] : NULL);
    }
    for (int row = 0; row < result->row_count; row++) {
        const char **cells = result->rows ? result->rows[row] : NULL;
        for (int column = 0; column < result->col_count; column++) {
            query_graph_sha_field(&sha, cells ? cells[column] : NULL);
        }
    }
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(&sha, digest);
    query_graph_digest_hex(digest, out);
}

static void query_graph_cursor_seal(const query_graph_cursor_t *cursor, char out[17]) {
    static const char domain[] = "cbm.query_graph.cursor.v1";
    cbm_sha256_ctx sha;
    cbm_sha256_init(&sha);
    cbm_sha256_update(&sha, domain, sizeof(domain));
    query_graph_sha_field(&sha, cursor->generation);
    query_graph_sha_u64(&sha, cursor->params_hash);
    query_graph_sha_field(&sha, cursor->result_digest);
    query_graph_sha_u64(&sha, (uint64_t)cursor->offset);
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(&sha, digest);
    char full_hex[CBM_SHA256_HEX_LEN + 1];
    query_graph_digest_hex(digest, full_hex);
    memcpy(out, full_hex, 16);
    out[16] = '\0';
}

static bool query_graph_cursor_encode(const query_graph_cursor_context_t *context, int offset,
                                      char out[QUERY_GRAPH_CURSOR_TOKEN_CAP]) {
    if (!context || !context->can_mint || !context->generation || !context->result_digest ||
        offset <= 0) {
        return false;
    }
    query_graph_cursor_t cursor = {.params_hash = context->params_hash, .offset = offset};
    snprintf(cursor.generation, sizeof(cursor.generation), "%s", context->generation);
    snprintf(cursor.result_digest, sizeof(cursor.result_digest), "%.*s",
             QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN, context->result_digest);
    char seal[17];
    query_graph_cursor_seal(&cursor, seal);
    int written =
        snprintf(out, QUERY_GRAPH_CURSOR_TOKEN_CAP, "q1.%s.%016llx.%s.%d.%s", cursor.generation,
                 (unsigned long long)cursor.params_hash, cursor.result_digest, cursor.offset, seal);
    return written > 0 && written < QUERY_GRAPH_CURSOR_TOKEN_CAP;
}

static bool query_graph_hex_span(const char *begin, const char *end, size_t expected) {
    if (!begin || !end || end < begin || (size_t)(end - begin) != expected) {
        return false;
    }
    for (const char *digit = begin; digit < end; digit++) {
        if (!isxdigit((unsigned char)*digit)) {
            return false;
        }
    }
    return true;
}

/* Decode and validate every token field that does not require executing the
 * query. The materialization digest itself is checked immediately after the
 * full query has been re-executed. */
static const char *query_graph_cursor_decode(const char *token, const char *current_generation,
                                             uint64_t expected_params_hash,
                                             query_graph_cursor_t *out) {
    static const char invalid[] =
        "invalid_cursor: unrecognized or modified token — re-run the original query without "
        "'cursor'";
    memset(out, 0, sizeof(*out));
    if (!token || strncmp(token, "q1.", 3) != 0) {
        return invalid;
    }
    const char *generation_start = token + 3;
    const char *generation_end = strchr(generation_start, '.');
    if (!generation_end || generation_end == generation_start ||
        (size_t)(generation_end - generation_start) >= sizeof(out->generation)) {
        return invalid;
    }
    memcpy(out->generation, generation_start, (size_t)(generation_end - generation_start));
    out->generation[generation_end - generation_start] = '\0';

    const char *hash_start = generation_end + 1;
    const char *hash_end = strchr(hash_start, '.');
    if (!query_graph_hex_span(hash_start, hash_end, 16)) {
        return invalid;
    }
    errno = 0;
    char *parsed_end = NULL;
    unsigned long long parsed_hash = strtoull(hash_start, &parsed_end, 16);
    if (errno == ERANGE || parsed_end != hash_end) {
        return invalid;
    }
    out->params_hash = (uint64_t)parsed_hash;

    const char *digest_start = hash_end + 1;
    const char *digest_end = strchr(digest_start, '.');
    if (!query_graph_hex_span(digest_start, digest_end, QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN)) {
        return invalid;
    }
    memcpy(out->result_digest, digest_start, QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN);
    out->result_digest[QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN] = '\0';

    const char *offset_start = digest_end + 1;
    const char *offset_end = strchr(offset_start, '.');
    errno = 0;
    long parsed_offset = offset_end ? strtol(offset_start, &parsed_end, 10) : -1;
    if (!offset_end || offset_end == offset_start || errno == ERANGE || parsed_end != offset_end ||
        parsed_offset <= 0 || parsed_offset > INT_MAX) {
        return invalid;
    }
    out->offset = (int)parsed_offset;

    const char *seal_start = offset_end + 1;
    const char *seal_end = token + strlen(token);
    if (!query_graph_hex_span(seal_start, seal_end, 16)) {
        return invalid;
    }
    char expected_seal[17];
    query_graph_cursor_seal(out, expected_seal);
    if (memcmp(seal_start, expected_seal, 16) != 0) {
        return invalid;
    }
    if (out->params_hash != expected_params_hash) {
        return "cursor_params_mismatch: this cursor was issued for a different "
               "query/project/graph — pass those arguments unchanged";
    }
    if (strcmp(out->generation, current_generation) != 0) {
        return "stale_cursor: the project was reindexed since this cursor was issued — re-run "
               "the original query without 'cursor'";
    }
    return NULL;
}

static bool query_graph_semantic_prefix_column(const char *column) {
    if (!column) {
        return false;
    }
    const char *leaf = strrchr(column, '.');
    leaf = leaf ? leaf + 1 : column;
    return strcmp(leaf, "qualified_name") == 0 || strcmp(leaf, "qn") == 0 ||
           strcmp(leaf, "file") == 0 || strcmp(leaf, "file_path") == 0 ||
           strcmp(leaf, "path") == 0 || strcmp(leaf, "root_path") == 0 ||
           strcmp(leaf, "source_file") == 0;
}

static char *query_graph_tree_rows_text(const cbm_cypher_result_t *result, int row_offset,
                                        int row_count, bool allow_directory) {
    cbm_sb_t sb;
    cbm_sb_init(&sb);
    bool cell_count_safe = row_count > 0 && result->col_count > 0 &&
                           (size_t)row_count <= SIZE_MAX / (size_t)result->col_count;
    size_t cell_count = cell_count_safe ? (size_t)row_count * (size_t)result->col_count : 0;
    cell_count_safe = cell_count_safe && cell_count <= SIZE_MAX / sizeof(const char *);
    const char **cells =
        cell_count_safe ? (const char **)malloc(cell_count * sizeof(*cells)) : NULL;
    if (cells) {
        for (int row = 0; row < row_count; row++) {
            for (int col = 0; col < result->col_count; col++) {
                cells[(size_t)row * (size_t)result->col_count + (size_t)col] =
                    result->rows[row_offset + row][col];
            }
        }
        if (allow_directory) {
            bool *prefix_cols = calloc((size_t)result->col_count, sizeof(*prefix_cols));
            if (prefix_cols) {
                for (int col = 0; col < result->col_count; col++) {
                    prefix_cols[col] = query_graph_semantic_prefix_column(result->columns[col]);
                }
                cbm_tree_table_rows_profiled(&sb, "rows", row_count,
                                             (const char *const *)result->columns,
                                             result->col_count, cells, NULL, prefix_cols);
                free(prefix_cols);
            } else {
                cbm_tree_table_rows(&sb, "rows", row_count, (const char *const *)result->columns,
                                    result->col_count, cells);
            }
        } else {
            cbm_tree_table_header(&sb, "rows", row_count, (const char *const *)result->columns,
                                  result->col_count);
            for (int row = 0; row < row_count; row++) {
                cbm_tree_row_begin(&sb);
                for (int col = 0; col < result->col_count; col++) {
                    cbm_tree_cell_str(&sb,
                                      cells[(size_t)row * (size_t)result->col_count + (size_t)col],
                                      col == 0);
                }
                cbm_tree_row_end(&sb);
            }
        }
        free(cells);
    } else {
        cbm_tree_table_header(&sb, "rows", row_count, (const char *const *)result->columns,
                              result->col_count);
        for (int row = 0; row < row_count; row++) {
            cbm_tree_row_begin(&sb);
            for (int col = 0; col < result->col_count; col++) {
                cbm_tree_cell_str(&sb, result->rows[row_offset + row][col], col == 0);
            }
            cbm_tree_row_end(&sb);
        }
    }
    return cbm_sb_finish(&sb);
}

static const char *query_graph_truncation_reason(const cbm_cypher_result_t *result, bool budget_hit,
                                                 bool page_limit_hit) {
    if (budget_hit) {
        return "output_budget";
    }
    if (page_limit_hit) {
        return "page_limit";
    }
    if (result->truncated) {
        return "engine_limit";
    }
    return NULL;
}

static char *query_graph_tree_response_text(const cbm_cypher_result_t *result, int row_offset,
                                            int row_count, int visible_count, bool exact_total,
                                            bool allow_directory,
                                            const query_graph_cursor_context_t *cursor_context) {
    bool budget_hit = row_count < visible_count;
    bool materialized_more = row_offset + row_count < result->row_count;
    bool page_limit_hit = !budget_hit && materialized_more;
    bool truncated = budget_hit || materialized_more || result->truncated;

    char *rows_text = query_graph_tree_rows_text(result, row_offset, row_count, allow_directory);
    if (!rows_text) {
        return NULL;
    }
    cbm_sb_t sb;
    cbm_sb_init(&sb);
    cbm_sb_append(&sb, rows_text);
    free(rows_text);
    cbm_tree_scalar_int(&sb, "returned", row_count);
    cbm_tree_scalar_int(&sb, "total", result->row_count);
    cbm_tree_scalar_str(&sb, "total_relation", exact_total ? "eq" : "gte");
    if (row_offset > 0) {
        cbm_tree_scalar_int(&sb, "offset", row_offset);
    }
    cbm_tree_scalar_bool(&sb, "has_more", truncated);
    cbm_tree_scalar_bool(&sb, "truncated", truncated);
    const char *reason = query_graph_truncation_reason(result, budget_hit, page_limit_hit);
    if (reason) {
        cbm_tree_scalar_str(&sb, "truncation_reason", reason);
    }
    if (row_count > 0 && materialized_more) {
        char next_cursor[QUERY_GRAPH_CURSOR_TOKEN_CAP];
        if (query_graph_cursor_encode(cursor_context, row_offset + row_count, next_cursor)) {
            cbm_tree_scalar_str(&sb, "next_cursor", next_cursor);
        }
        cbm_tree_scalar_int(&sb, "next_offset", row_offset + row_count);
    } else if (budget_hit && row_count == 0) {
        cbm_tree_scalar_str(&sb, "hint",
                            "First row exceeds output budget; raise max_output_tokens.");
    }
    if (result->warning) {
        cbm_tree_scalar_str(&sb, "warning", result->warning);
    }
    if (result->row_count == 0 && !result->truncated) {
        cbm_tree_scalar_str(&sb, "hint",
                            "Query returned no results. Use get_graph_schema() to see "
                            "available labels and edge types.");
    }
    return cbm_sb_finish(&sb);
}

static char *query_graph_json_response_text(const cbm_cypher_result_t *result, int row_offset,
                                            int row_count, int visible_count, bool exact_total,
                                            const query_graph_cursor_context_t *cursor_context) {
    bool budget_hit = row_count < visible_count;
    bool materialized_more = row_offset + row_count < result->row_count;
    bool page_limit_hit = !budget_hit && materialized_more;
    bool truncated = budget_hit || materialized_more || result->truncated;

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_val *cols = yyjson_mut_arr(doc);
    for (int i = 0; i < result->col_count; i++) {
        yyjson_mut_arr_add_str(doc, cols, result->columns[i]);
    }
    yyjson_mut_obj_add_val(doc, root, "columns", cols);
    yyjson_mut_val *rows = yyjson_mut_arr(doc);
    for (int row_index = 0; row_index < row_count; row_index++) {
        yyjson_mut_val *row = yyjson_mut_arr(doc);
        for (int col = 0; col < result->col_count; col++) {
            yyjson_mut_arr_add_str(doc, row, result->rows[row_offset + row_index][col]);
        }
        yyjson_mut_arr_add_val(rows, row);
    }
    yyjson_mut_obj_add_val(doc, root, "rows", rows);
    yyjson_mut_obj_add_int(doc, root, "returned", row_count);
    yyjson_mut_obj_add_int(doc, root, "total", result->row_count);
    yyjson_mut_obj_add_str(doc, root, "total_relation", exact_total ? "eq" : "gte");
    if (row_offset > 0) {
        yyjson_mut_obj_add_int(doc, root, "offset", row_offset);
    }
    yyjson_mut_obj_add_bool(doc, root, "has_more", truncated);
    yyjson_mut_obj_add_bool(doc, root, "truncated", truncated);
    const char *reason = query_graph_truncation_reason(result, budget_hit, page_limit_hit);
    if (reason) {
        yyjson_mut_obj_add_str(doc, root, "truncation_reason", reason);
    }
    if (row_count > 0 && materialized_more) {
        char next_cursor[QUERY_GRAPH_CURSOR_TOKEN_CAP];
        if (query_graph_cursor_encode(cursor_context, row_offset + row_count, next_cursor)) {
            yyjson_mut_obj_add_strcpy(doc, root, "next_cursor", next_cursor);
        }
        yyjson_mut_obj_add_int(doc, root, "next_offset", row_offset + row_count);
    } else if (budget_hit && row_count == 0) {
        yyjson_mut_obj_add_str(doc, root, "hint",
                               "First row exceeds output budget; raise max_output_tokens.");
    }
    if (result->warning) {
        yyjson_mut_obj_add_str(doc, root, "warning", result->warning);
    }
    if (result->row_count == 0 && !result->truncated) {
        yyjson_mut_obj_add_str(
            doc, root, "hint",
            "Query returned no results. Use get_graph_schema() to see available labels and "
            "edge types.");
    }
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return json;
}

/* A pathological query can make the column expression itself larger than the
 * requested response budget. Do not byte-slice that semantic key. Return a
 * small, explicit recovery envelope and let the caller raise the budget to
 * retrieve the exact columns and first row. */
static char *query_graph_budget_floor_text(const cbm_cypher_result_t *result, int row_offset,
                                           bool exact_total, bool json_format) {
    if (json_format) {
        yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
        yyjson_mut_val *root = yyjson_mut_obj(doc);
        yyjson_mut_doc_set_root(doc, root);
        yyjson_mut_obj_add_val(doc, root, "columns", yyjson_mut_arr(doc));
        yyjson_mut_obj_add_val(doc, root, "rows", yyjson_mut_arr(doc));
        yyjson_mut_obj_add_bool(doc, root, "columns_omitted", true);
        yyjson_mut_obj_add_int(doc, root, "returned", 0);
        yyjson_mut_obj_add_int(doc, root, "total", result->row_count);
        yyjson_mut_obj_add_str(doc, root, "total_relation", exact_total ? "eq" : "gte");
        if (row_offset > 0) {
            yyjson_mut_obj_add_int(doc, root, "offset", row_offset);
        }
        yyjson_mut_obj_add_bool(doc, root, "has_more", true);
        yyjson_mut_obj_add_bool(doc, root, "truncated", true);
        yyjson_mut_obj_add_str(doc, root, "truncation_reason", "output_budget");
        yyjson_mut_obj_add_str(doc, root, "hint",
                               "Column metadata or first row exceeds output budget; raise "
                               "max_output_tokens.");
        char *json = cbm_mcp_yy_doc_to_str(doc);
        yyjson_mut_doc_free(doc);
        return json;
    }

    cbm_sb_t sb;
    cbm_sb_init(&sb);
    cbm_tree_scalar_int(&sb, "rows", 0);
    cbm_tree_scalar_bool(&sb, "columns_omitted", true);
    cbm_tree_scalar_int(&sb, "returned", 0);
    cbm_tree_scalar_int(&sb, "total", result->row_count);
    cbm_tree_scalar_str(&sb, "total_relation", exact_total ? "eq" : "gte");
    if (row_offset > 0) {
        cbm_tree_scalar_int(&sb, "offset", row_offset);
    }
    cbm_tree_scalar_bool(&sb, "has_more", true);
    cbm_tree_scalar_bool(&sb, "truncated", true);
    cbm_tree_scalar_str(&sb, "truncation_reason", "output_budget");
    cbm_tree_scalar_str(&sb, "hint",
                        "Column metadata or first row exceeds output budget; raise "
                        "max_output_tokens.");
    return cbm_sb_finish(&sb);
}

static cbm_mcp_cypher_evaluator_fn rust_cypher_evaluator;

void cbm_mcp_set_cypher_evaluator(cbm_mcp_cypher_evaluator_fn evaluate) {
    rust_cypher_evaluator = evaluate;
}

static char *copy_cypher_cell(cbm_mcp_cypher_cell_t cell) {
    char *copy = malloc(cell.len + 1);
    if (copy) {
        memcpy(copy, cell.data, cell.len);
        copy[cell.len] = '\0';
    }
    return copy;
}

static const char **copy_cypher_cells(const cbm_mcp_cypher_cell_t *cells, size_t count) {
    const char **copy = calloc(count, sizeof(*copy));
    if (!copy) {
        return NULL;
    }
    for (size_t index = 0; index < count; index++) {
        copy[index] = copy_cypher_cell(cells[index]);
        if (!copy[index]) {
            for (size_t prior = 0; prior < index; prior++) {
                free((void *)copy[prior]);
            }
            free(copy);
            return NULL;
        }
    }
    return copy;
}

static bool cypher_sink_begin(void *context, const cbm_mcp_cypher_cell_t *columns,
                              size_t column_count, size_t row_capacity, bool truncated,
                              cbm_mcp_cypher_cell_t warning) {
    cbm_cypher_result_t *result = context;
    result->columns = copy_cypher_cells(columns, column_count);
    if (!result->columns) {
        return false;
    }
    result->col_count = (int)column_count;
    result->truncated = truncated;
    if (warning.len) {
        result->warning = copy_cypher_cell(warning);
        if (!result->warning) {
            return false;
        }
    }
    if (row_capacity) {
        result->rows = calloc(row_capacity, sizeof(*result->rows));
        if (!result->rows) {
            return false;
        }
    }
    return true;
}

static bool cypher_sink_row(void *context, const cbm_mcp_cypher_cell_t *cells) {
    cbm_cypher_result_t *result = context;
    const char **row = copy_cypher_cells(cells, (size_t)result->col_count);
    if (!row) {
        return false;
    }
    result->rows[result->row_count++] = row;
    return true;
}

static void cypher_sink_storage_error(void *context, cbm_mcp_cypher_cell_t detail) {
    cbm_cypher_result_t *result = context;
    result->error = copy_cypher_cell(detail);
}

static bool cypher_request_cancelled(void *context) {
    return cbm_mcp_request_cancelled(context);
}

/* Map the shared native budget to status codes understood by the Rust adapter. */
static int cypher_request_budget_status(void *context) {
    switch (cbm_cypher_budget_status(context)) {
    case CBM_CYPHER_BUDGET_DEADLINE:
        return CBM_MCP_CYPHER_DEADLINE;
    case CBM_CYPHER_BUDGET_CANCELLED:
        return CBM_MCP_CYPHER_CANCELLED;
    default:
        return CBM_MCP_CYPHER_OK;
    }
}

/* The Rust evaluator receives the same read-batched connection from which
 * the query handler obtained the generation. The C handler owns pagination
 * and rendering for both evaluators. Linked builds try Rust by default;
 * MORI_IMPL_QUERY=c keeps the native path available for comparisons. */
static int evaluate_mcp_cypher(cbm_mcp_server_t *srv, cbm_store_t *store, const char *query,
                               const char *project, cbm_cypher_result_t *result) {
    cbm_cypher_budget_t budget = cbm_cypher_budget_start(cypher_request_cancelled, srv);
    const char *backend = cbm_runtime_getenv("MORI_IMPL_QUERY");
    if (rust_cypher_evaluator && project && (!backend || strcmp(backend, "c") != 0)) {
        const cbm_mcp_cypher_sink_t sink = {
            .context = result,
            .begin = cypher_sink_begin,
            .row = cypher_sink_row,
            .storage_error = cypher_sink_storage_error,
        };
        int status = rust_cypher_evaluator(cbm_store_get_db(store), query, project,
                                           cypher_request_budget_status, &budget, &sink);
        if (status != CBM_MCP_CYPHER_UNSUPPORTED) {
            cbm_log_debug("query_graph.evaluator", "backend", "rust");
            switch (status) {
            case CBM_MCP_CYPHER_OK:
                return 0;
            case CBM_MCP_CYPHER_DEADLINE:
                result->error = cbm_mcp_heap_strdup(CBM_CYPHER_DEADLINE_ERROR);
                break;
            case CBM_MCP_CYPHER_CANCELLED:
                result->error = cbm_mcp_heap_strdup(CBM_CYPHER_CANCELLED_ERROR);
                break;
            case CBM_MCP_CYPHER_ROW_CEILING:
                result->truncated = true;
                result->error = cbm_mcp_heap_strdup(CBM_CYPHER_ROW_CEILING_ERROR);
                break;
            }
            return CBM_NOT_FOUND;
        }
    }
    return cbm_cypher_execute_with_budget(store, query, project, 0, result, &budget);
}

char *cbm_mcp_handle_query_graph(cbm_mcp_server_t *srv, const char *args) {
    char *query = cbm_mcp_get_string_arg(args, "query");
    char *project = cbm_mcp_get_project_arg(args);
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    int visible_limit = cbm_mcp_get_int_arg(args, "max_rows", 200);
    if (visible_limit == 0 || visible_limit > MCP_QUERY_MAX_VISIBLE_ROWS) {
        /* compatibility: max_rows=0 used to mean engine default */
        visible_limit = MCP_QUERY_MAX_VISIBLE_ROWS;
    } else if (visible_limit < 0) {
        visible_limit = 1;
    }
    int requested_offset = cbm_mcp_get_int_arg(args, "offset", 0);
    int row_offset = requested_offset;
    if (row_offset < 0) {
        row_offset = 0;
    }
    char *cursor_arg = cbm_mcp_get_string_arg(args, "cursor");

    /* graph="missed" (#963): run the SAME cypher against the derived
     * miss-graph view (shadow project "<project>::missed") instead of the
     * code graph — file structure of not-fully-indexed files only. */
    char *graph_arg = cbm_mcp_get_string_arg(args, "graph");
    bool missed_graph = graph_arg && strcmp(graph_arg, "missed") == 0;
    free(graph_arg);

    if (!query) {
        free(cursor_arg);
        free(project);
        return cbm_mcp_text_result("query is required", true);
    }
    if (missed_graph && !project) {
        free(cursor_arg);
        free(query);
        return cbm_mcp_text_result("project is required when graph=\"missed\"", true);
    }
    if (!store) {
        char *_err = cbm_mcp_build_project_list_error(srv, "project not found or not indexed");
        char *_res = cbm_mcp_text_result(_err, true);
        free(_err);
        free(cursor_arg);
        free(project);
        free(query);
        return _res;
    }

    char *not_indexed = cbm_mcp_verify_project_indexed(store, project);
    if (not_indexed) {
        free(cursor_arg);
        free(project);
        free(query);
        return not_indexed;
    }

    char covproj[CBM_SZ_512];
    const char *cypher_project = project;
    if (missed_graph) {
        cbm_store_coverage_shadow_project(covproj, sizeof(covproj), project);
        cypher_project = covproj;
    }

    char generation[QUERY_GRAPH_GENERATION_CAP] = "";
    int generation_rc = cbm_store_generation(store, generation, sizeof(generation));
    if (generation_rc != CBM_STORE_OK) {
        free(cursor_arg);
        free(project);
        free(query);
        return cbm_mcp_text_result(
            "index_metadata_error: generation metadata is unreadable; reindex before querying",
            true);
    }
    bool generation_available = generation[0] != '\0';
    const char *effective_project = project ? project : srv->current_project;
    uint64_t params_hash =
        query_graph_params_hash(effective_project, query, missed_graph ? "missed" : "code");
    query_graph_cursor_t cursor = {0};
    if (cursor_arg) {
        if (requested_offset != 0) {
            free(cursor_arg);
            free(project);
            free(query);
            return cbm_mcp_text_result(
                "invalid_params: cursor cannot be combined with a nonzero offset", true);
        }
        if (!generation_available || strcmp(generation, "legacy") == 0) {
            free(cursor_arg);
            free(project);
            free(query);
            return cbm_mcp_text_result(
                "cursor_unsupported: this index predates generation tracking; reindex before "
                "using snapshot pagination",
                true);
        }
        const char *cursor_error =
            query_graph_cursor_decode(cursor_arg, generation, params_hash, &cursor);
        if (cursor_error) {
            free(cursor_arg);
            free(project);
            free(query);
            return cbm_mcp_text_result(cursor_error, true);
        }
        row_offset = cursor.offset;
    }

    cbm_cypher_result_t result = {0};
    /* `max_rows` is a presentation budget, never an evaluation budget.
     * Executing at visible_limit+1 corrupts ORDER BY, DISTINCT, aggregation,
     * and SKIP semantics before serialization gets a chance to trim rows.
     * Zero preserves the engine's established 100k safety ceiling. */
    int rc = evaluate_mcp_cypher(srv, store, query, cypher_project, &result);

    if (rc < 0) {
        char *err_msg = result.error ? result.error : "query execution failed";
        char *resp = cbm_mcp_text_result(err_msg, true);
        cbm_cypher_result_free(&result);
        free(cursor_arg);
        free(query);
        free(project);
        return resp;
    }

    char result_digest[CBM_SHA256_HEX_LEN + 1];
    query_graph_result_digest(&result, result_digest);
    if (cursor_arg &&
        strncmp(cursor.result_digest, result_digest, QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN) != 0) {
        char *resp = cbm_mcp_text_result(
            "stale_cursor: the complete query materialization changed since this cursor was "
            "issued; re-run the original query without 'cursor'",
            true);
        cbm_cypher_result_free(&result);
        free(cursor_arg);
        free(query);
        free(project);
        return resp;
    }
    query_graph_cursor_context_t cursor_context = {
        .generation = generation,
        .params_hash = params_hash,
        .result_digest = result_digest,
        .can_mint = generation_available && strcmp(generation, "legacy") != 0,
    };

    /* Response encoding: TOON table by default (the columns double as the
     * table header); format:"json" restores the legacy columns/rows arrays. */
    char *qg_format = cbm_mcp_get_string_arg(args, "format");
    bool qg_legacy_json = qg_format && strcmp(qg_format, "json") == 0;
    free(qg_format);

    int materialized_rows = row_offset < result.row_count ? result.row_count - row_offset : 0;
    int available_rows = materialized_rows < visible_limit ? materialized_rows : visible_limit;
    int max_output_tokens = cbm_mcp_get_int_arg(args, "max_output_tokens", 3200);
    if (max_output_tokens < 128) {
        max_output_tokens = 128;
    } else if (max_output_tokens > 1000000) {
        max_output_tokens = 1000000;
    }
    size_t byte_budget = (size_t)max_output_tokens * (size_t)MCP_OUTPUT_BYTES_PER_TOKEN_ESTIMATE;
    size_t estimated = 256U;
    for (int c = 0; c < result.col_count; c++) {
        estimated += strlen(result.columns[c]) + 1U;
    }
    int raw_fit_rows = 0;
    for (int r = 0; r < available_rows; r++) {
        size_t row_bytes = 4U;
        for (int c = 0; c < result.col_count; c++) {
            size_t cell_bytes =
                strlen(result.rows[row_offset + r][c] ? result.rows[row_offset + r][c] : "") + 1U;
            row_bytes = row_bytes > SIZE_MAX - cell_bytes ? SIZE_MAX : row_bytes + cell_bytes;
        }
        if (estimated <= byte_budget && row_bytes <= byte_budget - estimated) {
            raw_fit_rows = r + 1;
        }
        estimated = estimated > SIZE_MAX - row_bytes ? SIZE_MAX : estimated + row_bytes;
    }

    /* Exact sizing is bounded near the conservative raw estimate. This avoids
     * constructing a 100k-row candidate merely to learn that the default
     * 3,200-token response can hold a few hundred rows. */
    int exact_upper = raw_fit_rows;
    if (exact_upper < available_rows) {
        int headroom = available_rows - exact_upper < 32 ? available_rows - exact_upper : 32;
        exact_upper += headroom;
    }
    bool exact_total = !result.truncated;

    int output_rows = 0;
    char *json = NULL;
    if (qg_legacy_json) {
        /* JSON size is monotone in the row prefix, so exact serialized probes
         * safely account for escaping and syntax overhead. */
        int low = 0;
        int high = exact_upper;
        while (low <= high) {
            int middle = low + (high - low) / 2;
            char *candidate = query_graph_json_response_text(
                &result, row_offset, middle, available_rows, exact_total, &cursor_context);
            bool fits = candidate && strlen(candidate) <= byte_budget;
            free(candidate);
            if (fits) {
                output_rows = middle;
                low = middle + 1;
            } else {
                high = middle - 1;
            }
        }
        json = query_graph_json_response_text(&result, row_offset, output_rows, available_rows,
                                              exact_total, &cursor_context);
    } else {
        /* A repeated multi-KiB path/QN prefix can make the complete compact
         * page tiny even when the raw estimate is enormous. Probe that common
         * directory-shaped case once, under a hard construction guard, before
         * using the conservative raw estimate. */
        enum { QUERY_COMPACT_FULL_PROBE_MAX_BYTES = 16 * 1024 * 1024 };
        if (available_rows <= 512 && estimated <= QUERY_COMPACT_FULL_PROBE_MAX_BYTES) {
            char *candidate =
                query_graph_tree_response_text(&result, row_offset, available_rows, available_rows,
                                               exact_total, true, &cursor_context);
            if (candidate && strlen(candidate) <= byte_budget) {
                output_rows = available_rows;
                json = candidate;
            } else {
                free(candidate);
            }
        }

        if (!json) {
            /* Establish a monotone direct-table baseline first. */
            int low = 0;
            int high = exact_upper;
            while (low <= high) {
                int middle = low + (high - low) / 2;
                char *candidate =
                    query_graph_tree_response_text(&result, row_offset, middle, available_rows,
                                                   exact_total, false, &cursor_context);
                bool fits = candidate && strlen(candidate) <= byte_budget;
                free(candidate);
                if (fits) {
                    output_rows = middle;
                    low = middle + 1;
                } else {
                    high = middle - 1;
                }
            }

            /* Directory activation can make N+1 rows smaller than N. For the lean
             * default-sized answer, inspect every bounded candidate in descending
             * order instead of making an invalid binary-search assumption. Skip
             * this expansion for enormous raw payloads; the direct fit remains a
             * truthful, bounded answer and can still be encoded more compactly. */
            int compact_upper = exact_upper;
            size_t expanded_budget = byte_budget <= SIZE_MAX / 4U ? byte_budget * 4U : SIZE_MAX;
            if (available_rows <= 512 && estimated <= expanded_budget) {
                compact_upper = available_rows;
            }
            for (int candidate_rows = compact_upper; candidate_rows > output_rows;
                 candidate_rows--) {
                char *candidate = query_graph_tree_response_text(
                    &result, row_offset, candidate_rows, available_rows, exact_total, true,
                    &cursor_context);
                bool fits = candidate && strlen(candidate) <= byte_budget;
                if (fits) {
                    output_rows = candidate_rows;
                    json = candidate;
                    break;
                }
                free(candidate);
            }
            if (!json) {
                json =
                    query_graph_tree_response_text(&result, row_offset, output_rows, available_rows,
                                                   exact_total, true, &cursor_context);
            }
        }
    }
    if (json && output_rows == 0 && strlen(json) > byte_budget) {
        free(json);
        json = query_graph_budget_floor_text(&result, row_offset, exact_total, qg_legacy_json);
    }
    cbm_cypher_result_free(&result);
    free(cursor_arg);
    free(query);
    free(project);

    char *res = cbm_mcp_text_result(json ? json : "out of memory", json == NULL);
    free(json);
    return res;
}
