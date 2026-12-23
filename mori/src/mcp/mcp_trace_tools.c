/*
 * mcp_trace_tools.c — MCP tools: trace_path (trace_call_path) and get_code_snippet.
 */
#include "mcp/mcp_private.h"

/* Forward decl — definition lives below in cbm_mcp_handle_trace_call_path's helpers. */
static void free_node_contents(cbm_node_t *n);

/* Resolve edge types from args: explicit array > mode-based > default ("CALLS").
 * Writes types into out_types (max 16). Returns the parsed yyjson_doc if explicit
 * edge_types were found (caller must keep alive until types are consumed), or NULL. */
static yyjson_doc *resolve_trace_edge_types(const char *args, const char *mode,
                                            const char **out_types, int *out_count) {
    static const char *mode_calls[] = {"CALLS"};
    static const char *mode_data_flow[] = {"CALLS", "DATA_FLOWS"};
    static const char *mode_cross_svc[] = {
        "HTTP_CALLS",          "ASYNC_CALLS",       "DATA_FLOWS",    "CALLS",
        "CROSS_HTTP_CALLS",    "CROSS_ASYNC_CALLS", "CROSS_CHANNEL", "CROSS_GRPC_CALLS",
        "CROSS_GRAPHQL_CALLS", "CROSS_TRPC_CALLS"};
    /* topology: traffic (INFRA_MAPS), object references (USAGE), ordering
     * (DEPENDS_ON), controllers (HANDLES), what an object declares
     * (DEFINES: an Ingress's routes), what it deploys (DEPLOYS: a Flux
     * Kustomization's path, a HelmRelease's chart) and the services its
     * containers' environment addresses (CONNECTS_TO) */
    static const char *mode_topology[] = {"INFRA_MAPS", "USAGE",   "DEPENDS_ON", "HANDLES",
                                          "DEFINES",    "DEPLOYS", "CONNECTS_TO"};
    /* deploy: what a CI job, script or Make rule starts (SPAWNS: scripts,
     * make targets, programs), calls (CALLS: shell functions) and puts on a
     * cluster (DEPLOYS) -- outbound from the job, inbound from a chart */
    static const char *mode_deploy[] = {"DEPLOYS", "SPAWNS", "CALLS"};
    /* run: what a Service or workload runs -- traffic to the workload
     * (INFRA_MAPS), the Image its container runs (USAGE), the Dockerfile
     * that builds it and what that builds on (DEPENDS_ON), the program the
     * ENTRYPOINT starts (SPAWNS) and the environment each container is
     * given (CONFIGURES) */
    static const char *mode_run[] = {"INFRA_MAPS", "USAGE", "DEPENDS_ON", "SPAWNS", "CONFIGURES"};

    *out_count = 0;

    yyjson_doc *et_doc = yyjson_read(args, strlen(args), 0);
    if (et_doc) {
        yyjson_val *et_arr = yyjson_obj_get(yyjson_doc_get_root(et_doc), "edge_types");
        if (et_arr && yyjson_is_arr(et_arr)) {
            size_t idx2;
            size_t max2;
            yyjson_val *val2;
            yyjson_arr_foreach(et_arr, idx2, max2, val2) {
                if (yyjson_is_str(val2) && *out_count < MCP_COL_16) {
                    out_types[(*out_count)++] = yyjson_get_str(val2);
                }
            }
        }
    }

    if (*out_count > 0) {
        return et_doc; /* caller must keep alive — pointers reference doc memory */
    }

    yyjson_doc_free(et_doc); /* no explicit types found, free */

    const char **defaults = mode_calls;
    int n_defaults = SKIP_ONE;
    if (mode && strcmp(mode, "data_flow") == 0) {
        defaults = mode_data_flow;
        n_defaults = MCP_N_DEFAULTS_2;
    } else if (mode && strcmp(mode, "cross_service") == 0) {
        defaults = mode_cross_svc;
        n_defaults = (int)(sizeof(mode_cross_svc) / sizeof(mode_cross_svc[0]));
    } else if (mode && strcmp(mode, "topology") == 0) {
        defaults = mode_topology;
        n_defaults = (int)(sizeof(mode_topology) / sizeof(mode_topology[0]));
    } else if (mode && strcmp(mode, "deploy") == 0) {
        defaults = mode_deploy;
        n_defaults = (int)(sizeof(mode_deploy) / sizeof(mode_deploy[0]));
    } else if (mode && strcmp(mode, "run") == 0) {
        defaults = mode_run;
        n_defaults = (int)(sizeof(mode_run) / sizeof(mode_run[0]));
    }
    for (int i = 0; i < n_defaults; i++) {
        out_types[i] = defaults[i];
    }
    *out_count = n_defaults;
    return NULL;
}

/* Check if a file path looks like a test file. The substring checks below
 * only catch a tests/ directory nested under another path component
 * (".../tests/foo"); a project-root-relative path like "tests/repro/foo.c"
 * has no leading slash before "tests" and fell through undetected, leaking
 * whole test subtrees into query_graph/trace_path results with the default
 * include_tests=false (#1294). */
static bool is_test_file(const char *path) {
    if (!path) {
        return false;
    }
    return strstr(path, "/test") != NULL || strstr(path, "test_") != NULL ||
           strstr(path, "_test.") != NULL || strstr(path, "/tests/") != NULL ||
           strstr(path, "/spec/") != NULL || strstr(path, ".test.") != NULL ||
           strncmp(path, "tests/", SLEN("tests/")) == 0 ||
           strncmp(path, "test/", SLEN("test/")) == 0 ||
           strncmp(path, "spec/", SLEN("spec/")) == 0 ||
           strncmp(path, "__tests__/", SLEN("__tests__/")) == 0;
}

/* Filtering belongs before page-window calculation: hidden test rows must not
 * consume the caller's visible limit or become cursor watermarks. Compact the
 * owned traversal array in place while preserving canonical (hop,id) order. */
static void trace_filter_test_rows(cbm_traverse_result_t *tr) {
    int write_index = 0;
    for (int read_index = 0; read_index < tr->visited_count; read_index++) {
        if (is_test_file(tr->visited[read_index].node.file_path)) {
            cbm_node_free_fields(&tr->visited[read_index].node);
            continue;
        }
        if (write_index != read_index) {
            tr->visited[write_index] = tr->visited[read_index];
            memset(&tr->visited[read_index], 0, sizeof(tr->visited[read_index]));
        }
        write_index++;
    }
    tr->visited_count = write_index;
}

typedef struct {
    const cbm_traverse_result_t *full;
    const cbm_node_t *roots;
    int root_count;
    bool inbound;
    cbm_mcp_trace_hop_t *projection;
} trace_edge_context_t;

static cbm_mcp_trace_predecessor_planner_fn trace_predecessor_planner;

void cbm_mcp_set_trace_predecessor_planner(cbm_mcp_trace_predecessor_planner_fn planner) {
    trace_predecessor_planner = planner;
}

static void trace_prepare_predecessors(cbm_mcp_server_t *srv, trace_edge_context_t *ctx) {
    const cbm_traverse_result_t *full = ctx->full;
    if (full->visited_count == 0 || full->edge_count == 0) {
        return;
    }
    if (trace_predecessor_planner && ctx->root_count > 0 && ctx->root_count <= MCP_BFS_LIMIT_MAX &&
        !cbm_mcp_request_cancelled(srv)) {
        size_t root_count = (size_t)ctx->root_count;
        size_t hop_count = (size_t)full->visited_count;
        size_t edge_count = (size_t)full->edge_count;
        int64_t *roots = malloc(root_count * sizeof(*roots));
        cbm_mcp_trace_hop_t *hops = malloc(hop_count * sizeof(*hops));
        cbm_mcp_trace_edge_t *edges = malloc(edge_count * sizeof(*edges));
        if (roots && hops && edges) {
            for (size_t i = 0; i < root_count; i++) {
                roots[i] = ctx->roots[i].id;
            }
            for (size_t i = 0; i < hop_count; i++) {
                hops[i] = (cbm_mcp_trace_hop_t){.id = full->visited[i].node.id,
                                              .hop = full->visited[i].hop,
                                              .edge_index = CBM_NOT_FOUND};
            }
            for (size_t i = 0; i < edge_count; i++) {
                edges[i] = (cbm_mcp_trace_edge_t){.source_id = full->edges[i].source_id,
                                                .target_id = full->edges[i].target_id,
                                                .type = full->edges[i].type};
            }
            if (trace_predecessor_planner(ctx->inbound, roots, root_count, hops, hop_count, edges,
                                          edge_count) &&
                !cbm_mcp_request_cancelled(srv)) {
                ctx->projection = hops;
                hops = NULL;
            }
        }
        free(roots);
        free(hops);
        free(edges);
    }
    cbm_log_debug("trace_path.predecessor", "backend", ctx->projection ? "rust" : "native",
                  "direction", ctx->inbound ? "inbound" : "outbound");
}

static int trace_projection_id_cmp(const void *left, const void *right) {
    const cbm_mcp_trace_hop_t *a = left;
    const cbm_mcp_trace_hop_t *b = right;
    return (a->id > b->id) - (a->id < b->id);
}

static bool trace_root_contains(const trace_edge_context_t *ctx, int64_t node_id) {
    for (int i = 0; ctx && i < ctx->root_count; i++) {
        if (ctx->roots[i].id == node_id) {
            return true;
        }
    }
    return false;
}

static int trace_hop_for_node(const trace_edge_context_t *ctx, int64_t node_id) {
    if (!ctx || !ctx->full) {
        return CBM_NOT_FOUND;
    }
    for (int i = 0; i < ctx->full->visited_count; i++) {
        if (ctx->full->visited[i].node.id == node_id) {
            return ctx->full->visited[i].hop;
        }
    }
    return CBM_NOT_FOUND;
}

/* Edge collection returns the whole induced subgraph, not a predecessor tree.
 * An arbitrary incident edge can therefore point sideways or away from the
 * root. Select a deterministic edge that can actually precede this shortest-
 * path row: it must have the traversal direction and connect hop h to h-1 (or
 * one of the resolved roots for hop 1). */
static const cbm_edge_info_t *trace_predecessor_edge(const trace_edge_context_t *ctx,
                                                     const cbm_node_hop_t *hop_node) {
    if (!ctx || !ctx->full || !hop_node || hop_node->hop <= 0) {
        return NULL;
    }
    if (ctx->projection) {
        cbm_mcp_trace_hop_t key = {.id = hop_node->node.id};
        const cbm_mcp_trace_hop_t *row =
            bsearch(&key, ctx->projection, (size_t)ctx->full->visited_count,
                    sizeof(*ctx->projection), trace_projection_id_cmp);
        if (row && row->hop == hop_node->hop) {
            return row->edge_index < 0 ? NULL : &ctx->full->edges[row->edge_index];
        }
    }
    const cbm_edge_info_t *best = NULL;
    int64_t best_predecessor = INT64_MAX;
    for (int e = 0; e < ctx->full->edge_count; e++) {
        const cbm_edge_info_t *edge = &ctx->full->edges[e];
        if ((ctx->inbound && edge->source_id != hop_node->node.id) ||
            (!ctx->inbound && edge->target_id != hop_node->node.id)) {
            continue;
        }
        int64_t predecessor = ctx->inbound ? edge->target_id : edge->source_id;
        bool previous_hop = hop_node->hop == 1
                                ? trace_root_contains(ctx, predecessor)
                                : trace_hop_for_node(ctx, predecessor) == hop_node->hop - 1;
        if (!previous_hop) {
            continue;
        }
        const char *edge_type = edge->type ? edge->type : "";
        const char *best_type = best && best->type ? best->type : "";
        if (!best || predecessor < best_predecessor ||
            (predecessor == best_predecessor && strcmp(edge_type, best_type) < 0)) {
            best = edge;
            best_predecessor = predecessor;
        }
    }
    return best;
}

/* Return the serialized argument-expression array from the selected canonical
 * predecessor edge. The returned slice is borrowed from properties_json. */
static const char *trace_edge_args(const cbm_edge_info_t *edge, size_t *out_len) {
    const char *pj = edge ? edge->properties_json : NULL;
    const char *args = pj ? strstr(pj, "\"args\"") : NULL;
    const char *open = args ? strchr(args, '[') : NULL;
    if (!open) {
        return NULL;
    }
    int depth = 0;
    const char *p = open;
    for (; *p; p++) {
        if (*p == '[') {
            depth++;
        } else if (*p == ']') {
            depth--;
            if (depth == 0) {
                p++;
                break;
            }
        }
    }
    *out_len = (size_t)(p - open);
    return open;
}

/* Classify a resolver strategy into the CLOSED public vocabulary.
 *
 * The indexer records ~20 internal strategy names on CALLS edges
 * (lsp_trait_dispatch, php_self_static, callee_suffix, ...) and the set grows
 * with every language. Publishing those verbatim would make each internal
 * resolver name public API by accident, so a rename would silently change a
 * user-visible field. We publish the CLASS instead: adding lsp_foo_dispatch
 * maps automatically, while a genuinely new KIND of resolution fails the
 * pinning test in tests/test_mcp.c and forces a deliberate decision.
 *
 * Returns NULL only for a NULL/empty strategy — every non-empty value lands in
 * a class, so an unmapped strategy can never silently vanish from output. */
const char *cbm_mcp_edge_strategy_class(const char *strategy) {
    if (!strategy || !strategy[0]) {
        return NULL;
    }
    /* Order matters: lsp_unresolved is an LSP strategy that failed, and the
     * caller cares that it did NOT resolve — so it classifies as unresolved. */
    if (strcmp(strategy, "lsp_unresolved") == 0 || strcmp(strategy, "unknown") == 0) {
        return "unresolved";
    }
    if (strncmp(strategy, "lsp_", 4) == 0) {
        return "lsp";
    }
    if (strncmp(strategy, "php_", 4) == 0 || strncmp(strategy, "perl_", 5) == 0) {
        return "language_rule";
    }
    /* Everything else is a name/shape heuristic: callee_suffix,
     * field_type_hint, service_pattern, fastapi_depends, unique_name, ... */
    return "heuristic";
}

/* Read resolution evidence from the already-selected predecessor edge. Returns
 * false when that edge carries no strategy (non-CALLS edges generally do not). */
static bool trace_edge_evidence(const cbm_edge_info_t *edge, const char **class_out,
                                double *confidence_out) {
    const char *pj = edge ? edge->properties_json : NULL;
    if (pj) {
        const char *key = strstr(pj, "\"strategy\"");
        if (!key) {
            return false;
        }
        const char *open = strchr(key + 10, '"');
        if (!open) {
            return false;
        }
        open++;
        const char *close = strchr(open, '"');
        if (!close || close == open) {
            return false;
        }
        char raw[CBM_SZ_64];
        size_t len = (size_t)(close - open);
        if (len >= sizeof(raw)) {
            len = sizeof(raw) - 1;
        }
        memcpy(raw, open, len);
        raw[len] = '\0';
        const char *cls = cbm_mcp_edge_strategy_class(raw);
        if (!cls) {
            return false;
        }
        *class_out = cls;
        /* Confidence rides on the same edge; absent is reported as -1 so a
         * genuine 0.0 stays distinguishable from "not recorded". */
        *confidence_out = -1.0;
        const char *conf = strstr(pj, "\"confidence\"");
        if (conf) {
            const char *colon = strchr(conf, ':');
            if (colon) {
                /* strtod answers 0.0 for text it cannot read, and the caller
                 * publishes any value >= 0 as a recorded confidence. So a
                 * malformed value used to print as 0.00 — the one number the
                 * surrounding code works to keep meaningful. Keep the -1 when
                 * the end pointer never moved: nothing was read. */
                char *end = NULL;
                double parsed = strtod(colon + 1, &end);
                if (end != colon + 1) {
                    *confidence_out = parsed;
                }
            }
        }
        return true;
    }
    return false;
}

/* TOON table for one trace direction: callees[N]{qn,hop,...} with optional
 * risk / test / args / evidence columns. `name` is omitted (it is the qn's last
 * segment); the per-item JSON key envelope was 84% of the legacy payload. */
static void bfs_to_toon_table(cbm_sb_t *sb, const char *key, cbm_traverse_result_t *tr,
                              bool risk_labels, bool include_tests, bool data_flow,
                              bool include_evidence, const trace_edge_context_t *edge_ctx) {
    int visible = 0;
    for (int i = 0; i < tr->visited_count; i++) {
        if (!include_tests && is_test_file(tr->visited[i].node.file_path)) {
            continue;
        }
        visible++;
    }
    const char *cols[7] = {"qn", "hop"};
    int ncols = 2;
    if (risk_labels) {
        cols[ncols++] = "risk";
    }
    if (include_tests) {
        cols[ncols++] = "test";
    }
    /* Header order is the row order: strategy, confidence, then args (#1542). */
    if (include_evidence) {
        cols[ncols++] = "strategy";
        cols[ncols++] = "confidence";
    }
    if (data_flow) {
        cols[ncols++] = "args";
    }
    cbm_tree_table_header(sb, key, visible, cols, ncols);
    for (int i = 0; i < tr->visited_count; i++) {
        const char *fp = tr->visited[i].node.file_path;
        bool test = is_test_file(fp);
        if (!include_tests && test) {
            continue;
        }
        cbm_tree_row_begin(sb);
        cbm_tree_cell_str(sb, tr->visited[i].node.qualified_name, true);
        cbm_tree_cell_int(sb, tr->visited[i].hop, false);
        if (risk_labels) {
            cbm_tree_cell_str(sb, cbm_risk_label(cbm_hop_to_risk(tr->visited[i].hop)), false);
        }
        if (include_tests) {
            cbm_tree_cell_bool(sb, test, false);
        }
        const cbm_edge_info_t *predecessor = (data_flow || include_evidence)
                                                 ? trace_predecessor_edge(edge_ctx, &tr->visited[i])
                                                 : NULL;
        if (include_evidence) {
            const char *ev_class = NULL;
            double ev_conf = -1.0;
            if (trace_edge_evidence(predecessor, &ev_class, &ev_conf)) {
                cbm_tree_cell_str(sb, ev_class, false);
                if (ev_conf >= 0.0) {
                    cbm_tree_cell_real(sb, ev_conf, false);
                } else {
                    cbm_tree_cell_str(sb, "-", false);
                }
            } else {
                cbm_tree_cell_str(sb, "-", false);
                cbm_tree_cell_str(sb, "-", false);
            }
        }
        if (data_flow) {
            size_t alen = 0;
            const char *ea = trace_edge_args(predecessor, &alen);
            if (ea && alen > 0) {
                char *args = cbm_strndup(ea, alen);
                cbm_tree_cell_str(sb, args ? args : "", false);
                free(args);
            } else {
                cbm_tree_cell_str(sb, "", false);
            }
        }
        cbm_tree_row_end(sb);
    }
}

/* Rank a candidate for name resolution. The label tier (callable > class-like >
 * module/file) is the primary key; WITHIN a tier the larger definition by line
 * span wins. In practice the .c-over-.h and C-main-over-shell-main preferences
 * come primarily from span (the real definition has the larger body), since the
 * competing matches usually share a tier — no file extension is hardcoded.
 * Consequence: two same-tier candidates with equal span tie and are reported
 * ambiguous (see pick_resolved_node) rather than guessed. */
enum {
    RES_RANK_CALLABLE = 2,     /* Function / Method */
    RES_RANK_OTHER = 1,        /* Class / Struct / etc. */
    RES_RANK_MODULE = 0,       /* Module / File */
    RES_LABEL_WEIGHT = 1000000 /* label tier dominates span */
};
static long node_resolution_score(const cbm_node_t *n) {
    long label_rank = RES_RANK_MODULE;
    if (n->label) {
        if (strcmp(n->label, "Function") == 0 || strcmp(n->label, "Method") == 0) {
            label_rank = RES_RANK_CALLABLE;
        } else if (strcmp(n->label, "Module") != 0 && strcmp(n->label, "File") != 0) {
            label_rank = RES_RANK_OTHER;
        }
    }
    /* Tie rule (CBM_MACRO_QN_SUFFIX): a name that is both a definition and a C
     * macro -- a typedef or enumerator next to its rename macro -- resolves to
     * the definition. The macro scores just under every other definition, and
     * still above Module/File; without this a one-line typedef and its macro
     * tie on span and the name reads as ambiguous. */
    size_t qn_len = n->qualified_name ? strlen(n->qualified_name) : 0;
    size_t fence_len = sizeof(CBM_MACRO_QN_SUFFIX) - SKIP_ONE;
    if (label_rank == RES_RANK_OTHER && qn_len > fence_len &&
        strcmp(n->qualified_name + qn_len - fence_len, CBM_MACRO_QN_SUFFIX) == 0) {
        return RES_RANK_OTHER * (long)RES_LABEL_WEIGHT - SKIP_ONE;
    }
    long span = (long)n->end_line - (long)n->start_line;
    if (span < 0) {
        span = 0;
    }
    return label_rank * (long)RES_LABEL_WEIGHT + span;
}

/* A "real" callable definition: a Function/Method node with a non-empty body
 * span (end_line > start_line). A body-less node (start_line == end_line) is an
 * ambient declaration / signature stub — e.g. a TypeScript `.d.ts` declaration
 * — which is a *fragment* of one logical symbol, not a distinct definition. The
 * distinction lets pick_resolved_node union a stub with its real implementation
 * (#546) while still treating two genuinely-different same-named functions as
 * ambiguous rather than conflating their caller sets. */
static bool node_is_real_callable_def(const cbm_node_t *n) {
    if (!n->label) {
        return false;
    }
    if (strcmp(n->label, "Function") != 0 && strcmp(n->label, "Method") != 0) {
        return false;
    }
    return (long)n->end_line - (long)n->start_line > 0;
}

/* Pick the best-resolving node among name matches. Sets *ambiguous when the
 * matches can't be reduced to one logical symbol, so resolution never silently
 * traces (or conflates) the wrong same-named node:
 *   1. the top score is shared by >1 candidate (a genuine rank/span tie), or
 *   2. two or more *real* callable definitions share the name — distinct
 *      implementations, not a definition plus its body-less stub(s).
 * Rule 2 completes rule 1: without it, two same-named functions whose bodies
 * differ in length score differently, dodge the tie, and get their caller sets
 * unioned by bfs_union_same_name (#546) into one confidently-conflated answer.
 * Body-less .d.ts stubs still union with their implementation (#650). */
static int pick_resolved_node(const cbm_node_t *nodes, int count, bool *ambiguous) {
    *ambiguous = false;
    if (count <= 1) {
        return 0;
    }
    int best = 0;
    long best_score = node_resolution_score(&nodes[0]);
    for (int i = 1; i < count; i++) {
        long s = node_resolution_score(&nodes[i]);
        if (s > best_score) {
            best_score = s;
            best = i;
        }
    }
    int top_count = 0;
    int real_def_count = 0;
    for (int i = 0; i < count; i++) {
        if (node_resolution_score(&nodes[i]) == best_score) {
            top_count++;
        }
        if (node_is_real_callable_def(&nodes[i])) {
            real_def_count++;
        }
    }
    if (real_def_count > 1) {
        *ambiguous = true;
    }
    if (top_count > 1) {
        *ambiguous = true;
    }
    return best;
}

static int node_hop_cmp_hop_id(const void *pa, const void *pb) {
    const cbm_node_hop_t *a = (const cbm_node_hop_t *)pa;
    const cbm_node_hop_t *b = (const cbm_node_hop_t *)pb;
    if (a->hop != b->hop) {
        return a->hop < b->hop ? -1 : 1;
    }
    if (a->node.id != b->node.id) {
        return a->node.id < b->node.id ? -1 : 1;
    }
    return 0;
}

/* BFS from EVERY node sharing the resolved name and merge the results, so the
 * caller/callee set is complete even when one logical symbol is represented by
 * more than one graph node — e.g. a real .ts implementation plus an ambient
 * .d.ts stub, whose inbound CALLS edges are otherwise split across the two
 * nodes and silently truncated by tracing only one (#546). visited hops are
 * deduped by node id. Edge properties are skipped for lean traces or merged
 * under an explicit edge_limit for data-flow/evidence output. Ownership of all
 * heap fields transfers into *out, freed by cbm_store_traverse_free. */
static int bfs_union_same_name(cbm_store_t *store, const cbm_node_t *nodes, int node_count,
                               const char *direction, const char **edge_types, int edge_type_count,
                               int depth, int limit, int edge_limit, cbm_traverse_result_t *out) {
    memset(out, 0, sizeof(*out));
    int vcap = 0, ecap = 0;
    for (int k = 0; k < node_count; k++) {
        cbm_traverse_result_t tr = {0};
        int bfs_rc = cbm_store_bfs_with_edge_limit(store, nodes[k].id, direction, edge_types,
                                                   edge_type_count, depth, limit, edge_limit, &tr);
        if (bfs_rc != CBM_STORE_OK) {
            cbm_store_traverse_free(&tr);
            cbm_store_traverse_free(out);
            return bfs_rc;
        }
        out->truncated = out->truncated || tr.truncated;
        out->edges_truncated = out->edges_truncated || tr.edges_truncated;
        for (int i = 0; i < tr.visited_count; i++) {
            bool dup = false;
            for (int j = 0; j < out->visited_count; j++) {
                if (out->visited[j].node.id == tr.visited[i].node.id) {
                    /* Min-hop across seeds: keep-first recorded the EARLIER
                     * seed's (possibly longer) distance; hop feeds risk_labels
                     * and pagination watermarks, so it must match the
                     * single-BFS MIN(hop) semantics (#797). */
                    if (tr.visited[i].hop < out->visited[j].hop) {
                        out->visited[j].hop = tr.visited[i].hop;
                    }
                    dup = true;
                    break;
                }
            }
            if (dup) {
                continue;
            }
            if (out->visited_count >= limit) {
                out->truncated = true;
                continue;
            }
            if (out->visited_count >= vcap) {
                vcap = vcap ? vcap * 2 : 8;
                out->visited = safe_realloc(out->visited, vcap * sizeof(cbm_node_hop_t));
            }
            out->visited[out->visited_count++] = tr.visited[i];
            memset(&tr.visited[i], 0, sizeof(tr.visited[i])); /* ownership moved */
        }
        for (int i = 0; i < tr.edge_count; i++) {
            /* Overlapping seed neighborhoods yield the same edge from more
             * than one BFS — dedup by (source, target, type). */
            bool edup = false;
            for (int j = 0; j < out->edge_count; j++) {
                if (out->edges[j].source_id == tr.edges[i].source_id &&
                    out->edges[j].target_id == tr.edges[i].target_id && out->edges[j].type &&
                    tr.edges[i].type && strcmp(out->edges[j].type, tr.edges[i].type) == 0) {
                    edup = true;
                    break;
                }
            }
            if (edup) {
                continue;
            }
            if (edge_limit > 0 && out->edge_count >= edge_limit) {
                out->edges_truncated = true;
                continue;
            }
            if (out->edge_count >= ecap) {
                ecap = ecap ? ecap * 2 : 8;
                out->edges = safe_realloc(out->edges, ecap * sizeof(cbm_edge_info_t));
            }
            out->edges[out->edge_count++] = tr.edges[i];
            memset(&tr.edges[i], 0, sizeof(tr.edges[i])); /* ownership moved */
        }
        cbm_store_traverse_free(&tr); /* frees only the un-moved (root + dup) fields */
    }
    /* Canonical (hop, id) order — a pure function of the graph, independent of
     * seed iteration order; required for deterministic output and watermarks. */
    if (out->visited_count > 1) {
        qsort(out->visited, (size_t)out->visited_count, sizeof(cbm_node_hop_t),
              node_hop_cmp_hop_id);
    }
    return CBM_STORE_OK;
}

/* include_overrides (#1271): the possible runtime callees of the outbound rows
 * a page emits. A callee row is a contract when an implementation overrides
 * it. The indexer links each override to its nearest declaring ancestor only
 * (pass_semantic), so the walk follows inbound OVERRIDE edges transitively --
 * one store query per node reached, with a visited set -- and lists C.m for a
 * call to A.m when C : B : A. Only callables are contracts or implementations:
 * an OVERRIDE edge between infra objects (tfvars values, kustomize overlays)
 * is not a call. Nothing is written; the declared CALLS rows stay what they
 * are. TRACE_OVERRIDE_WALK_CAP bounds the nodes one response may reach, and
 * hitting it is reported, never silent. */
enum { TRACE_OVERRIDE_WALK_CAP = MCP_BFS_LIMIT_MAX };

typedef struct {
    int contract;    /* index of the contract row in the outbound traversal */
    cbm_node_t impl; /* owned strings, released by trace_possibles_free */
} trace_possible_t;

typedef CBM_DYN_ARRAY(int64_t) trace_id_array_t;

typedef struct {
    CBM_DYN_ARRAY(trace_possible_t) items;
    bool truncated; /* TRACE_OVERRIDE_WALK_CAP stopped the walk */
    bool failed;    /* a store lookup failed; the list may be incomplete */
} trace_possibles_t;

static bool trace_label_is_callable(const char *label) {
    return label && (strcmp(label, "Function") == 0 || strcmp(label, "Method") == 0);
}

static bool trace_id_seen(const trace_id_array_t *ids, int64_t id) {
    for (int i = 0; i < ids->count; i++) {
        if (ids->items[i] == id) {
            return true;
        }
    }
    return false;
}

static const char *trace_node_qn(const cbm_node_t *n) {
    return n->qualified_name ? n->qualified_name : (n->name ? n->name : "");
}

/* Contract row order (the page's own order), then implementation QN. */
static int trace_possible_cmp(const void *pa, const void *pb) {
    const trace_possible_t *a = pa;
    const trace_possible_t *b = pb;
    if (a->contract != b->contract) {
        return a->contract < b->contract ? -1 : 1;
    }
    int c = strcmp(trace_node_qn(&a->impl), trace_node_qn(&b->impl));
    if (c != 0) {
        return c;
    }
    return (a->impl.id > b->impl.id) - (a->impl.id < b->impl.id);
}

static void trace_possibles_free(trace_possibles_t *p) {
    for (int i = 0; i < p->items.count; i++) {
        free_node_contents(&p->items.items[i].impl);
    }
    cbm_da_free(&p->items);
}

/* One reached node: recorded in `seen`; a callable is walked further and,
 * unless it lives in a test file the trace hides, listed. */
static void trace_possibles_visit(cbm_store_t *store, int contract, int64_t id, bool include_tests,
                                  trace_id_array_t *seen, trace_id_array_t *frontier,
                                  trace_possibles_t *out) {
    cbm_da_push(seen, id);
    cbm_node_t impl = {0};
    if (cbm_store_find_node_by_id(store, id, &impl) != CBM_STORE_OK) {
        free_node_contents(&impl);
        out->failed = true;
        return;
    }
    if (!trace_label_is_callable(impl.label)) {
        free_node_contents(&impl);
        return;
    }
    cbm_da_push(frontier, id);
    if (include_tests || !is_test_file(impl.file_path)) {
        trace_possible_t item = {.contract = contract, .impl = impl};
        int before = out->items.count;
        cbm_da_push(&out->items, item);
        if (out->items.count == before) { /* allocation failed: not listed */
            free_node_contents(&impl);
            out->failed = true;
        }
    } else {
        free_node_contents(&impl);
    }
}

/* Whether a traced call can run an override of its declared target: it
 * goes through an instance receiver (`self.m`, `obj.m`, `$this->m`). A bare
 * call (a function, or a constructor that runs its own class), a `::` path, a
 * type or constructed-object root (`Cls.m`, `Factory().m`, `new X().m`), and a
 * super/base call (bound to the parent) run the declared target itself.
 * Callee text the edge does not carry counts as dispatching: the list says
 * "possible". */
static bool trace_call_dispatches(const char *props_json) {
    yyjson_doc *doc = props_json ? yyjson_read(props_json, strlen(props_json), 0) : NULL;
    const char *callee =
        doc ? yyjson_get_str(yyjson_obj_get(yyjson_doc_get_root(doc), "callee")) : NULL;
    bool dispatches = true;
    if (callee && callee[0]) {
        const char *dot = NULL;
        int depth = 0;
        for (const char *c = callee; *c && !dot; c++) {
            if (*c == '(' || *c == '[' || *c == '<') {
                depth++;
            } else if ((*c == ')' || *c == ']' || *c == '>') && depth > 0) {
                depth--;
            } else if (*c == '.' && depth == 0) {
                dot = c;
            }
        }
        const char *colons = strstr(callee, "::");
        const char *root = callee;
        while (*root == '$') {
            root++;
        }
        size_t root_len = 0;
        while (root[root_len] && root[root_len] != '.' && root[root_len] != '(' &&
               root[root_len] != '[' && root[root_len] != '<') {
            root_len++;
        }
        bool super_root = (root_len == strlen("super") && strncmp(root, "super", root_len) == 0) ||
                          (root_len == strlen("base") && strncmp(root, "base", root_len) == 0);
        dispatches = dot && !(colons && colons < dot) &&
                     strncmp(root, "new ", strlen("new ")) != 0 && !super_root &&
                     !(root[0] >= 'A' && root[0] <= 'Z');
    }
    if (doc) {
        yyjson_doc_free(doc);
    }
    return dispatches;
}

static int trace_id_cmp(const void *pa, const void *pb) {
    int64_t a = *(const int64_t *)pa;
    int64_t b = *(const int64_t *)pb;
    return (a > b) - (a < b);
}

static bool trace_ids_contain(const trace_id_array_t *sorted, int64_t id) {
    return sorted->count > 0 && bsearch(&id, sorted->items, (size_t)sorted->count,
                                        sizeof(sorted->items[0]), trace_id_cmp) != NULL;
}

/* A contract's implementations are listed only when some call that reaches it
 * from the traced graph (`traced`: the roots and the outbound rows, sorted)
 * dispatches. */
static bool trace_contract_dispatched(cbm_store_t *store, int64_t contract_id,
                                      const trace_id_array_t *traced, trace_possibles_t *out) {
    cbm_edge_t *edges = NULL;
    int edge_count = 0;
    if (cbm_store_find_edges_by_target_type(store, contract_id, "CALLS", &edges, &edge_count) !=
        CBM_STORE_OK) {
        cbm_store_free_edges(edges, edge_count);
        out->failed = true;
        return false;
    }
    bool dispatched = false;
    for (int i = 0; i < edge_count && !dispatched; i++) {
        dispatched = trace_ids_contain(traced, edges[i].source_id) &&
                     trace_call_dispatches(edges[i].properties_json);
    }
    cbm_store_free_edges(edges, edge_count);
    return dispatched;
}

/* Every implementation below one contract, through inbound OVERRIDE edges. */
static void trace_possibles_walk(cbm_store_t *store, int contract, int64_t contract_id,
                                 const trace_id_array_t *traced, bool include_tests,
                                 int *walk_budget, trace_possibles_t *out) {
    trace_id_array_t seen = {0};
    trace_id_array_t frontier = {0};
    cbm_da_push(&seen, contract_id);
    cbm_da_push(&frontier, contract_id);
    for (int head = 0; head < frontier.count && !out->truncated; head++) {
        cbm_edge_t *edges = NULL;
        int edge_count = 0;
        if (cbm_store_find_edges_by_target_type(store, frontier.items[head], "OVERRIDE", &edges,
                                                &edge_count) != CBM_STORE_OK) {
            cbm_store_free_edges(edges, edge_count);
            out->failed = true;
            break;
        }
        if (head == 0 && edge_count > 0 &&
            !trace_contract_dispatched(store, contract_id, traced, out)) {
            cbm_store_free_edges(edges, edge_count);
            break;
        }
        for (int e = 0; e < edge_count; e++) {
            if (trace_id_seen(&seen, edges[e].source_id)) {
                continue;
            }
            if (*walk_budget <= 0) {
                out->truncated = true;
                break;
            }
            (*walk_budget)--;
            trace_possibles_visit(store, contract, edges[e].source_id, include_tests, &seen,
                                  &frontier, out);
        }
        cbm_store_free_edges(edges, edge_count);
    }
    cbm_da_free(&seen);
    cbm_da_free(&frontier);
}

/* The possible callees of rows [start, start + len) of the outbound leg. */
static void trace_possibles_for_page(cbm_store_t *store, const cbm_node_t *roots, int root_count,
                                     const cbm_traverse_result_t *tr, int start, int len,
                                     bool include_tests, trace_possibles_t *out) {
    int walk_budget = TRACE_OVERRIDE_WALK_CAP;
    trace_id_array_t traced = {0};
    for (int i = 0; i < root_count; i++) {
        cbm_da_push(&traced, roots[i].id);
    }
    for (int i = 0; i < tr->visited_count; i++) {
        cbm_da_push(&traced, tr->visited[i].node.id);
    }
    if (traced.count > 1) {
        qsort(traced.items, (size_t)traced.count, sizeof(traced.items[0]), trace_id_cmp);
    }
    for (int i = start; i < start + len && i < tr->visited_count && !out->truncated; i++) {
        const cbm_node_t *contract = &tr->visited[i].node;
        if (trace_label_is_callable(contract->label)) {
            trace_possibles_walk(store, i, contract->id, &traced, include_tests, &walk_budget, out);
        }
    }
    cbm_da_free(&traced);
    if (out->items.count > 1) {
        qsort(out->items.items, (size_t)out->items.count, sizeof(out->items.items[0]),
              trace_possible_cmp);
    }
}

/* JSON: [{contract, implementations: [qn, ...]}], one entry per contract. The
 * strings are borrowed: the traversal and the list outlive serialization. */
static yyjson_mut_val *trace_possibles_json(yyjson_mut_doc *doc, const cbm_traverse_result_t *tr,
                                            const trace_possibles_t *p) {
    yyjson_mut_val *arr = yyjson_mut_arr(doc);
    yyjson_mut_val *implementations = NULL;
    int current = CBM_NOT_FOUND;
    for (int i = 0; i < p->items.count; i++) {
        const trace_possible_t *item = &p->items.items[i];
        if (item->contract != current) {
            current = item->contract;
            yyjson_mut_val *entry = yyjson_mut_obj(doc);
            yyjson_mut_obj_add_str(doc, entry, "contract",
                                   trace_node_qn(&tr->visited[current].node));
            implementations = yyjson_mut_arr(doc);
            yyjson_mut_obj_add_val(doc, entry, "implementations", implementations);
            yyjson_mut_arr_add_val(arr, entry);
        }
        yyjson_mut_arr_add_str(doc, implementations, trace_node_qn(&item->impl));
    }
    return arr;
}

/* Tree: one table row per (contract, implementation), like every section. */
static void trace_possibles_tree(cbm_sb_t *sb, const cbm_traverse_result_t *tr,
                                 const trace_possibles_t *p) {
    static const char *const cols[] = {"contract", "implementation"};
    cbm_tree_table_header(sb, "possible_callees", p->items.count, cols,
                          (int)(sizeof(cols) / sizeof(cols[0])));
    for (int i = 0; i < p->items.count; i++) {
        const trace_possible_t *item = &p->items.items[i];
        cbm_tree_row_begin(sb);
        cbm_tree_cell_str(sb, trace_node_qn(&tr->visited[item->contract].node), true);
        cbm_tree_cell_str(sb, trace_node_qn(&item->impl), false);
        cbm_tree_row_end(sb);
    }
}

static const char *trace_next_cursor_edge(void *context) {
    yyjson_val *value = yyjson_arr_iter_next(context);
    return !value ? NULL : yyjson_is_str(value) ? yyjson_get_str(value) : "<non-string>";
}

static const char *trace_read_cursor(const char *args, const cbm_trace_params_t *params,
                                     const char *generation, const char *token,
                                     cbm_trace_pagination_t *state) {
    yyjson_doc *doc = args ? yyjson_read(args, strlen(args), 0) : NULL;
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *types = root && yyjson_is_obj(root) ? yyjson_obj_get(root, "edge_types") : NULL;
    yyjson_arr_iter edges = yyjson_arr_iter_with(types);
    const char *error =
        mori_trace_cursor(params, generation, token, trace_next_cursor_edge, &edges, state);
    CBM_MSAN_WRITTEN(&state->hash, sizeof(state->hash));
    CBM_MSAN_WRITTEN(&state->node_id, sizeof(state->node_id));
    CBM_MSAN_WRITTEN(&state->hop, sizeof(state->hop));
    CBM_MSAN_WRITTEN(&state->leg, sizeof(state->leg));
    if (doc) {
        yyjson_doc_free(doc);
    }
    return error;
}

static cbm_trace_watermark_t trace_read_watermark(const void *rows, int index) {
    const cbm_traverse_result_t *leg = rows;
    return (cbm_trace_watermark_t){.node_id = leg->visited[index].node.id,
                                    .hop = leg->visited[index].hop};
}

/* json-stringified tree for one trace leg: same grouped model as the text
 * output — {cols, groups:[{qn_prefix, rows:[[name,hop,...]]}]}. Optional
 * risk/args columns mirror the flags. */
static yyjson_mut_val *bfs_to_tree_json(yyjson_mut_doc *doc, cbm_traverse_result_t *tr,
                                        bool risk_labels, bool include_tests, bool data_flow,
                                        bool include_evidence,
                                        const trace_edge_context_t *edge_ctx) {
    yyjson_mut_val *leg = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_str(doc, leg, "qn_rule",
                           "qn = qn_prefix == \"\" ? name : qn_prefix + \".\" + name");
    yyjson_mut_val *cols = yyjson_mut_arr(doc);
    yyjson_mut_arr_add_str(doc, cols, "name");
    yyjson_mut_arr_add_str(doc, cols, "hop");
    if (risk_labels) {
        yyjson_mut_arr_add_str(doc, cols, "risk");
    }
    if (include_tests) {
        yyjson_mut_arr_add_str(doc, cols, "test");
    }
    /* Keep declaration order identical to row emission below: strategy,
     * confidence, then args (#1542) — enabling data_flow must never put args
     * under a strategy column. */
    if (include_evidence) {
        yyjson_mut_arr_add_str(doc, cols, "strategy");
        yyjson_mut_arr_add_str(doc, cols, "confidence");
    }
    if (data_flow) {
        yyjson_mut_arr_add_str(doc, cols, "args");
    }
    yyjson_mut_obj_add_val(doc, leg, "cols", cols);
    yyjson_mut_val *groups = yyjson_mut_arr(doc);
    yyjson_mut_val *cur_rows = NULL;
    char *cur_group = NULL;
    bool have_group = false;
    for (int i = 0; i < tr->visited_count; i++) {
        if (!include_tests && is_test_file(tr->visited[i].node.file_path)) {
            continue;
        }
        const char *qn =
            tr->visited[i].node.qualified_name ? tr->visited[i].node.qualified_name : "";
        size_t plen = cbm_mcp_sg_qn_prefix_len(qn, tr->visited[i].node.name);
        if (!have_group || strlen(cur_group) != plen || memcmp(cur_group, qn, plen) != 0) {
            char *next_group = cbm_strndup(qn, plen);
            if (!next_group) {
                continue;
            }
            free(cur_group);
            cur_group = next_group;
            have_group = true;
            yyjson_mut_val *g = yyjson_mut_obj(doc);
            yyjson_mut_obj_add_strcpy(doc, g, "qn_prefix", cur_group);
            cur_rows = yyjson_mut_arr(doc);
            yyjson_mut_obj_add_val(doc, g, "rows", cur_rows);
            yyjson_mut_arr_add_val(groups, g);
        }
        yyjson_mut_val *row = yyjson_mut_arr(doc);
        yyjson_mut_arr_add_strcpy(doc, row, plen ? qn + plen + 1 : qn);
        yyjson_mut_arr_add_int(doc, row, tr->visited[i].hop);
        if (risk_labels) {
            yyjson_mut_arr_add_str(doc, row, cbm_risk_label(cbm_hop_to_risk(tr->visited[i].hop)));
        }
        if (include_tests) {
            yyjson_mut_arr_add_bool(doc, row, is_test_file(tr->visited[i].node.file_path));
        }
        const cbm_edge_info_t *predecessor = (data_flow || include_evidence)
                                                 ? trace_predecessor_edge(edge_ctx, &tr->visited[i])
                                                 : NULL;
        if (include_evidence) {
            const char *ev_class = NULL;
            double ev_conf = -1.0;
            if (trace_edge_evidence(predecessor, &ev_class, &ev_conf)) {
                yyjson_mut_arr_add_strcpy(doc, row, ev_class ? ev_class : "");
                if (ev_conf >= 0.0) {
                    yyjson_mut_arr_add_real(doc, row, ev_conf);
                } else {
                    yyjson_mut_arr_add_null(doc, row);
                }
            } else {
                /* The root hop has no inbound edge and non-CALLS edges record
                 * no strategy. The tree path emits "-" placeholders to keep the
                 * column count fixed; json says null, which is the same promise
                 * in a form a structured caller can test. */
                yyjson_mut_arr_add_null(doc, row);
                yyjson_mut_arr_add_null(doc, row);
            }
        }
        if (data_flow) {
            size_t alen = 0;
            const char *ea = trace_edge_args(predecessor, &alen);
            if (ea && alen > 0) {
                yyjson_mut_val *av = yyjson_mut_rawn(doc, ea, alen);
                if (av) {
                    yyjson_mut_arr_add_val(row, av);
                } else {
                    yyjson_mut_arr_add_str(doc, row, "");
                }
            } else {
                yyjson_mut_arr_add_str(doc, row, "");
            }
        }
        yyjson_mut_arr_add_val(cur_rows, row);
    }
    free(cur_group);
    yyjson_mut_obj_add_val(doc, leg, "groups", groups);
    return leg;
}

/* Tree-format trace leg: rows grouped by qn-prefix (printed once), each row
 * `name hop` — same data as the TOON table, prefix-factored. Test-file rows
 * honor include_tests exactly like bfs_to_toon_table. Rows arrive in
 * canonical (hop,id) order; grouping re-sorts by (prefix, hop, id) so
 * same-module rows are adjacent (Lost-in-Distance) while hop stays visible. */
int cbm_mcp_tree_hop_cmp_qn(const void *pa, const void *pb) {
    const cbm_node_hop_t *a = (const cbm_node_hop_t *)pa;
    const cbm_node_hop_t *b = (const cbm_node_hop_t *)pb;
    const char *qa = a->node.qualified_name ? a->node.qualified_name : "";
    const char *qb = b->node.qualified_name ? b->node.qualified_name : "";
    int c = strcmp(qa, qb);
    if (c != 0) {
        return c;
    }
    return a->hop - b->hop;
}

static void bfs_to_tree_table(cbm_sb_t *sb, const char *key, cbm_traverse_result_t *tr,
                              bool include_tests, bool include_evidence,
                              const trace_edge_context_t *edge_ctx) {
    int visible = 0;
    for (int i = 0; i < tr->visited_count; i++) {
        if (!include_tests && is_test_file(tr->visited[i].node.file_path)) {
            continue;
        }
        visible++;
    }
    char buf[CBM_SZ_256];
    snprintf(buf, sizeof(buf),
             "%s: %d  (rows: name hop%s%s; qn = group prefix empty ? "
             "name : prefix + \".\" + name; \"\" marks empty prefix)\n",
             key, visible, include_tests ? " test" : "",
             include_evidence ? " strategy confidence" : "");
    cbm_sb_append(sb, buf);
    cbm_node_hop_t *ordered = visible > 0 ? malloc((size_t)visible * sizeof(*ordered)) : NULL;
    bool ordered_owned = ordered != NULL;
    int ordered_count = 0;
    for (int i = 0; i < tr->visited_count; i++) {
        if (!include_tests && is_test_file(tr->visited[i].node.file_path)) {
            continue;
        }
        if (ordered) {
            ordered[ordered_count++] = tr->visited[i];
        }
    }
    if (!ordered && tr->visited_count > 0) {
        /* The caller already applied the test filter; in the allocation
         * failure path retain lossless rows in canonical order. */
        ordered = tr->visited;
        ordered_count = tr->visited_count;
    }
    if (ordered_count > 1) {
        qsort(ordered, (size_t)ordered_count, sizeof(*ordered), cbm_mcp_tree_hop_cmp_qn);
    }
    char *cur_group = NULL;
    for (int i = 0; i < ordered_count; i++) {
        const char *qn = ordered[i].node.qualified_name ? ordered[i].node.qualified_name : "";
        size_t plen = cbm_mcp_sg_qn_prefix_len(qn, ordered[i].node.name);
        if (!cur_group || strlen(cur_group) != plen || memcmp(cur_group, qn, plen) != 0) {
            char *next_group = cbm_strndup(qn, plen);
            if (!next_group) {
                continue;
            }
            free(cur_group);
            cur_group = next_group;
            cbm_sb_append(sb, cur_group[0] ? cur_group : "\"\"");
            cbm_sb_append(sb, ":\n");
        }
        cbm_tree_row_begin(sb);
        cbm_tree_cell_str(sb, plen ? qn + plen + 1 : qn, true);
        cbm_tree_cell_int(sb, ordered[i].hop, false);
        if (include_tests) {
            cbm_tree_cell_bool(sb, is_test_file(ordered[i].node.file_path), false);
        }
        const char *ev_class = NULL;
        double ev_conf = -1.0;
        const cbm_edge_info_t *predecessor =
            include_evidence ? trace_predecessor_edge(edge_ctx, &ordered[i]) : NULL;
        if (include_evidence && trace_edge_evidence(predecessor, &ev_class, &ev_conf)) {
            cbm_tree_cell_str(sb, ev_class, false);
            if (ev_conf >= 0.0) {
                cbm_tree_cell_real(sb, ev_conf, false);
            } else {
                cbm_tree_cell_str(sb, "-", false);
            }
        } else if (include_evidence) {
            /* The root hop has no inbound edge, and non-CALLS edges record no
             * strategy. Emit placeholders so the column count stays fixed —
             * a ragged table is worse to parse than an explicit "-". */
            cbm_tree_cell_str(sb, "-", false);
            cbm_tree_cell_str(sb, "-", false);
        }
        cbm_tree_row_end(sb);
    }
    free(cur_group);
    if (ordered_owned) {
        free(ordered);
    }
}

/* Grouping removes repeated QN prefixes, but for singleton/scattered legs its
 * rule and group headers cost more than a direct qn column. Both encodings are
 * lossless, so choose the smaller serialized response instead of assuming a
 * directory always wins. */
static void bfs_to_adaptive_tree_table(cbm_sb_t *sb, const char *key, cbm_traverse_result_t *tr,
                                       bool include_tests, bool include_evidence,
                                       const trace_edge_context_t *edge_ctx) {
    cbm_sb_t grouped;
    cbm_sb_init(&grouped);
    bfs_to_tree_table(&grouped, key, tr, include_tests, include_evidence, edge_ctx);
    char *grouped_text = cbm_sb_finish(&grouped);

    cbm_sb_t flat;
    cbm_sb_init(&flat);
    bfs_to_toon_table(&flat, key, tr, false, include_tests, false, include_evidence, edge_ctx);
    char *flat_text = cbm_sb_finish(&flat);
    if (flat_text && (!grouped_text || strlen(flat_text) < strlen(grouped_text))) {
        cbm_sb_append(sb, flat_text);
    } else if (grouped_text) {
        cbm_sb_append(sb, grouped_text);
    }
    free(flat_text);
    free(grouped_text);
}

static void trace_emit_omitted_optional_fields_tree(cbm_sb_t *sb, bool risk_labels, bool data_flow,
                                                    bool include_evidence) {
    char names[CBM_SZ_64] = "";
    size_t used = 0;
    if (risk_labels) {
        used += (size_t)snprintf(names + used, sizeof(names) - used, "risk");
    }
    if (data_flow) {
        used += (size_t)snprintf(names + used, sizeof(names) - used, "%sargs", used ? "," : "");
    }
    if (include_evidence) {
        (void)snprintf(names + used, sizeof(names) - used, "%sstrategy,confidence",
                       used ? "," : "");
    }
    cbm_tree_scalar_str(sb, "omitted_optional_fields", names);
}

static void trace_emit_omitted_optional_fields_json(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                                    bool risk_labels, bool data_flow,
                                                    bool include_evidence) {
    yyjson_mut_val *names = yyjson_mut_arr(doc);
    if (risk_labels) {
        yyjson_mut_arr_add_str(doc, names, "risk");
    }
    if (data_flow) {
        yyjson_mut_arr_add_str(doc, names, "args");
    }
    if (include_evidence) {
        yyjson_mut_arr_add_str(doc, names, "strategy");
        yyjson_mut_arr_add_str(doc, names, "confidence");
    }
    yyjson_mut_obj_add_val(doc, root, "omitted_optional_fields", names);
}

/* Clamp a client-supplied traversal depth to the MCP ceiling (cbm_mcp_max_depth),
 * WARN-logging when it does so — never a silent truncation (#887). An unclamped
 * `depth` would drive the shared cbm_store_bfs to an arbitrary hop count. */
int cbm_mcp_clamp_depth(int depth, const char *tool) {
    int cap = cbm_mcp_max_depth();
    if (depth > cap) {
        char req_buf[16];
        char cap_buf[16];
        snprintf(req_buf, sizeof(req_buf), "%d", depth);
        snprintf(cap_buf, sizeof(cap_buf), "%d", cap);
        cbm_log_warn("mcp.depth_capped", "tool", tool, "requested", req_buf, "cap", cap_buf);
        return cap;
    }
    return depth;
}

typedef struct {
    const cbm_node_t *roots;
    int root_count;
    const cbm_traverse_result_t *outbound;
    const cbm_traverse_result_t *inbound;
    bool include_tests;
    bool do_outbound;
    bool do_inbound;
} trace_coverage_scope_t;

typedef struct {
    cbm_store_t *store;
    const char *project;
    CBMHashTable *callers;
    CBMHashTable *targets;
    bool unresolved_out;
    bool unresolved_in;
} trace_coverage_match_t;

static bool trace_coverage_add_node(CBMHashTable *table, const cbm_node_t *node) {
    if (!table || !node->qualified_name) {
        return true;
    }
    cbm_ht_set(table, node->qualified_name, (void *)node);
    return cbm_ht_has(table, node->qualified_name);
}

static bool trace_coverage_add_visited(CBMHashTable *table, const cbm_traverse_result_t *tr,
                                       bool include_tests) {
    if (!table) {
        return true;
    }
    for (int i = 0; i < tr->visited_count; i++) {
        const cbm_node_t *node = &tr->visited[i].node;
        if ((include_tests || !is_test_file(node->file_path)) &&
            !trace_coverage_add_node(table, node)) {
            return false;
        }
    }
    return true;
}

static bool trace_coverage_build_sets(trace_coverage_match_t *match,
                                      const trace_coverage_scope_t *scope) {
    for (int i = 0; i < scope->root_count; i++) {
        if (!trace_coverage_add_node(match->callers, &scope->roots[i]) ||
            !trace_coverage_add_node(match->targets, &scope->roots[i])) {
            return false;
        }
    }
    return trace_coverage_add_visited(match->callers, scope->outbound, scope->include_tests) &&
           trace_coverage_add_visited(match->targets, scope->inbound, scope->include_tests);
}

static bool trace_coverage_may_target_project(const trace_coverage_match_t *match,
                                              const char *name) {
    if (!name || !name[0]) {
        return true;
    }
    cbm_node_t *nodes = NULL;
    int count = 0;
    int rc = cbm_store_find_nodes_by_name(match->store, match->project, name, &nodes, &count);
    /* An unsuccessful lookup cannot prove that the callee is outside the
     * project. Free the allocated result even when it contains zero rows. */
    bool possible = rc != CBM_STORE_OK;
    for (int i = 0; i < count && !possible; i++) {
        const char *label = nodes[i].label;
        possible = label && strcmp(label, "File") != 0 && strcmp(label, "Folder") != 0 &&
                   strcmp(label, "Project") != 0 && strcmp(label, "Module") != 0 &&
                   strcmp(label, "Package") != 0 && strcmp(label, "Section") != 0;
    }
    cbm_store_free_nodes(nodes, count);
    return possible;
}

static void trace_coverage_match_site(trace_coverage_match_t *match, const char *rel_path,
                                      yyjson_val *site) {
    const char *caller = yyjson_get_str(yyjson_obj_get(site, "caller"));
    const char *leaf = yyjson_get_str(yyjson_obj_get(site, "leaf"));
    const cbm_node_t *caller_node =
        match->callers && caller ? cbm_ht_get(match->callers, caller) : NULL;
    int line = yyjson_get_int(yyjson_obj_get(site, "line"));
    /* The producer joins the exact byte span to the extractor's innermost
     * caller. Check its file and source range too; never match a containing
     * factory merely because its range overlaps. */
    if (caller_node && caller_node->file_path && strcmp(caller_node->file_path, rel_path) == 0 &&
        (line <= 0 || (line >= caller_node->start_line && line <= caller_node->end_line)) &&
        trace_coverage_may_target_project(match, leaf)) {
        match->unresolved_out = true;
    }
}

static void trace_coverage_match_row(trace_coverage_match_t *match, const cbm_coverage_row_t *row) {
    yyjson_doc *detail = yyjson_read(row->detail, strlen(row->detail), 0);
    yyjson_val *sites = detail ? yyjson_doc_get_root(detail) : NULL;
    if (!yyjson_is_arr(sites)) {
        match->unresolved_out = true;
    } else {
        size_t idx;
        size_t max;
        yyjson_val *site;
        yyjson_arr_foreach(sites, idx, max, site) {
            if (!yyjson_is_obj(site) || yyjson_get_bool(yyjson_obj_get(site, "truncated"))) {
                match->unresolved_out = true;
                break;
            }
            trace_coverage_match_site(match, row->rel_path, site);
        }
    }
    if (detail) {
        yyjson_doc_free(detail);
    }
}

typedef struct {
    trace_coverage_match_t *match;
    CBMHashTable *files;
    bool ok;
} trace_coverage_query_t;

static void trace_coverage_query_file(const char *key, void *value, void *userdata) {
    (void)key;
    const cbm_node_t *caller = value;
    trace_coverage_query_t *query = userdata;
    const char *path = caller->file_path;
    if (!query->ok || query->match->unresolved_out || !path || cbm_ht_has(query->files, path)) {
        return;
    }
    cbm_ht_set(query->files, path, value);
    if (!cbm_ht_has(query->files, path)) {
        query->ok = false;
        return;
    }
    cbm_coverage_row_t *rows = NULL;
    int count = 0;
    query->ok = cbm_store_coverage_get_unresolved_path(query->match->store, query->match->project,
                                                       path, &rows, &count) == CBM_STORE_OK;
    for (int i = 0; query->ok && i < count; i++) {
        trace_coverage_match_row(query->match, &rows[i]);
    }
    cbm_store_free_coverage(rows, count);
}

static void trace_coverage_query_candidate(const char *key, void *value, void *userdata) {
    (void)value;
    trace_coverage_query_t *query = userdata;
    if (!query->ok || query->match->unresolved_in) {
        return;
    }
    query->ok =
        cbm_store_coverage_has_unresolved_candidate(query->match->store, query->match->project, key,
                                                    &query->match->unresolved_in) == CBM_STORE_OK;
}

static bool trace_coverage_query_evidence(trace_coverage_match_t *match,
                                          const trace_coverage_scope_t *scope) {
    trace_coverage_query_t query = {.match = match, .ok = true};
    if (scope->do_outbound) {
        query.files = cbm_ht_create(0);
        if (!query.files) {
            return false;
        }
        cbm_ht_foreach(match->callers, trace_coverage_query_file, &query);
        cbm_ht_free(query.files);
    }
    if (scope->do_inbound) {
        cbm_ht_foreach(match->targets, trace_coverage_query_candidate, &query);
    }
    return query.ok;
}

static bool trace_coverage_meta_available(cbm_store_t *store, const char *project) {
    cbm_coverage_meta_t meta = {0};
    int rc = cbm_store_coverage_meta_get(store, project, &meta);
    bool available = rc == CBM_STORE_OK &&
                     meta.coverage_version >= CBM_UNRESOLVED_CALL_COVERAGE_VERSION &&
                     meta.unresolved_calls_complete;
    cbm_store_coverage_meta_clear(&meta);
    return available;
}

static void trace_call_coverage(cbm_store_t *store, const char *project,
                                const trace_coverage_scope_t *scope, bool includes_calls,
                                bool *unresolved_out, bool *unresolved_in) {
    if (!includes_calls) {
        return;
    }
    trace_coverage_match_t match = {.store = store,
                                    .project = project,
                                    .callers = scope->do_outbound ? cbm_ht_create(0) : NULL,
                                    .targets = scope->do_inbound ? cbm_ht_create(0) : NULL};
    bool ok = trace_coverage_meta_available(store, project) &&
              (!scope->do_outbound || match.callers) && (!scope->do_inbound || match.targets) &&
              trace_coverage_build_sets(&match, scope) &&
              trace_coverage_query_evidence(&match, scope);
    *unresolved_out = ok ? match.unresolved_out : scope->do_outbound;
    *unresolved_in = ok ? match.unresolved_in : scope->do_inbound;
    cbm_ht_free(match.callers);
    cbm_ht_free(match.targets);
}

enum { TRACE_RECURSION_FLAG_COUNT = 2 };
typedef enum {
    TRACE_RECURSION_UNKNOWN = -1,
    TRACE_RECURSION_FALSE,
    TRACE_RECURSION_TRUE,
} trace_recursion_flag_t;
static const char *const trace_recursion_keys[TRACE_RECURSION_FLAG_COUNT] = {"self_recursive",
                                                                             "recursive"};
typedef struct {
    /* -1: unknown, 0: all roots record false, 1: at least one records true. */
    trace_recursion_flag_t flags[TRACE_RECURSION_FLAG_COUNT];
} trace_recursion_t;

static trace_recursion_t trace_recursion_metadata(const cbm_node_t *nodes, int node_count) {
    trace_recursion_t metadata = {0};
    /* Use the same roots as bfs_union_same_name, rather than borrowing a
     * callee's flag or selecting just one definition/stub. These are stored
     * analysis signals, not evidence that a resolved self-call was dropped. */
    for (int i = 0; i < node_count; i++) {
        const char *properties = nodes[i].properties_json;
        yyjson_doc *doc = properties ? yyjson_read(properties, strlen(properties), 0) : NULL;
        yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
        for (int j = 0; j < TRACE_RECURSION_FLAG_COUNT; j++) {
            yyjson_val *value = yyjson_obj_get(root, trace_recursion_keys[j]);
            if (yyjson_is_bool(value) && yyjson_get_bool(value)) {
                metadata.flags[j] = TRACE_RECURSION_TRUE;
            } else if (!yyjson_is_bool(value) && metadata.flags[j] != TRACE_RECURSION_TRUE) {
                metadata.flags[j] = TRACE_RECURSION_UNKNOWN;
            }
        }
        yyjson_doc_free(doc);
    }
    return metadata;
}

static void trace_recursion_tree(cbm_sb_t *sb, const trace_recursion_t *metadata,
                                 bool includes_calls) {
    for (int i = 0; i < TRACE_RECURSION_FLAG_COUNT; i++) {
        if (metadata->flags[i] == TRACE_RECURSION_UNKNOWN) {
            cbm_sb_append(sb, trace_recursion_keys[i]);
            cbm_sb_append(sb, ": null\n");
        } else {
            cbm_tree_scalar_bool(sb, trace_recursion_keys[i],
                                 metadata->flags[i] == TRACE_RECURSION_TRUE);
        }
    }
    if (includes_calls) {
        cbm_tree_scalar_str(sb, "self_call_policy", "omitted");
    }
}

static void trace_recursion_json(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                 const trace_recursion_t *metadata, bool includes_calls) {
    for (int i = 0; i < TRACE_RECURSION_FLAG_COUNT; i++) {
        if (metadata->flags[i] == TRACE_RECURSION_UNKNOWN) {
            yyjson_mut_obj_add_null(doc, root, trace_recursion_keys[i]);
        } else {
            yyjson_mut_obj_add_bool(doc, root, trace_recursion_keys[i],
                                    metadata->flags[i] == TRACE_RECURSION_TRUE);
        }
    }
    if (includes_calls) {
        yyjson_mut_obj_add_str(doc, root, "self_call_policy", "omitted");
    }
}

char *cbm_mcp_handle_trace_call_path(cbm_mcp_server_t *srv, const char *args) {
    char *func_name = cbm_mcp_get_string_arg(args, "function_name");
    char *project = cbm_mcp_get_project_arg(args);
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    char *direction = cbm_mcp_get_string_arg(args, "direction");
    char *mode = cbm_mcp_get_string_arg(args, "mode");
    char *param_name = cbm_mcp_get_string_arg(args, "parameter_name");
    int depth = cbm_mcp_get_int_arg(args, "depth", MCP_DEFAULT_DEPTH);
    depth = cbm_mcp_clamp_depth(depth, "trace_call_path");
    /* Per-direction node budget for the BFS working set. The old fixed
     * MCP_BFS_LIMIT silently truncated hub traces at 100 nodes with no
     * signal; now the limit is a documented parameter and hitting it emits
     * `truncated: true` (never a silent truncation — same policy as the
     * depth clamp, #887). */
    int trace_limit = cbm_mcp_get_int_arg(args, "limit", MCP_BFS_LIMIT);
    if (trace_limit < 1) {
        trace_limit = 1;
    }
    if (trace_limit > MCP_BFS_LIMIT_MAX) {
        trace_limit = MCP_BFS_LIMIT_MAX;
    }
    int max_output_tokens = cbm_mcp_get_int_arg(args, "max_output_tokens", 3200);
    if (max_output_tokens < 128) {
        max_output_tokens = 128;
    } else if (max_output_tokens > 1000000) {
        max_output_tokens = 1000000;
    }
    size_t output_budget_bytes =
        (size_t)max_output_tokens * (size_t)MCP_OUTPUT_BYTES_PER_TOKEN_ESTIMATE;
    bool risk_labels = cbm_mcp_get_bool_arg(args, "risk_labels");
    bool include_tests = cbm_mcp_get_bool_arg(args, "include_tests");
    bool include_overrides = cbm_mcp_get_bool_arg(args, "include_overrides");
    /* Off by default: two extra columns on every row is exactly the kind of
     * inflation the tree format exists to avoid. Opt in when you need to judge
     * whether an edge is trustworthy. */
    bool include_evidence = cbm_mcp_get_bool_arg(args, "include_evidence");

    if (!func_name) {
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        return cbm_mcp_text_result("function_name is required", true);
    }
    if (!store) {
        char *_err = cbm_mcp_build_project_list_error(srv, "project not found or not indexed");
        char *_res = cbm_mcp_text_result(_err, true);
        free(_err);
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        return _res;
    }

    char *not_indexed = cbm_mcp_verify_project_indexed(store, project);
    if (not_indexed) {
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        return not_indexed;
    }

    /* Pagination: decode + validate the resume cursor (if any) against the
     * current store generation and the canonical params. Errors teach the
     * recovery action instead of silently restarting from page 1. */
    char generation[96];
    (void)cbm_store_generation(store, generation, sizeof(generation));
    char *cursor_arg = cbm_mcp_get_string_arg(args, "cursor");
    const cbm_trace_params_t cursor_params = {
        .project = project,
        .function_name = func_name,
        .direction = direction ? direction : "both",
        .mode = mode,
        .parameter_name = param_name,
        .depth = depth,
        .limit = trace_limit,
        .include_tests = include_tests,
        .risk_labels = risk_labels,
        .include_evidence = include_evidence,
        .include_overrides = include_overrides,
    };
    cbm_trace_pagination_t pagination = {0};
    const char *cursor_error =
        trace_read_cursor(args, &cursor_params, generation, cursor_arg, &pagination);
    free(cursor_arg);
    if (cursor_error) {
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        return cbm_mcp_text_result(cursor_error, true);
    }
    if (!direction) {
        direction = cbm_mcp_heap_strdup("both");
    }
    /* Teaching error: an unknown direction used to silently produce an empty
     * trace (both leg flags false) — a field-eval agent burned four calls on
     * "callers"/"callees" before falling back to Cypher. */
    if (strcmp(direction, "inbound") != 0 && strcmp(direction, "outbound") != 0 &&
        strcmp(direction, "both") != 0) {
        char errbuf[CBM_SZ_256];
        snprintf(errbuf, sizeof(errbuf),
                 "invalid direction \"%s\" — use \"inbound\" (callers), \"outbound\" (callees), "
                 "or \"both\"",
                 direction);
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        return cbm_mcp_text_result(errbuf, true);
    }
    if ((pagination.leg == 'o' && strcmp(direction, "inbound") == 0) ||
        (pagination.leg == 'i' && strcmp(direction, "outbound") == 0)) {
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        return cbm_mcp_text_result(
            "invalid_cursor: cursor leg is incompatible with the requested direction — "
            "re-run the original query without 'cursor'",
            true);
    }

    /* Find the node by name. If the bare-name lookup misses, fall back to
     * qualified_name so callers passing a fully-qualified identifier (which
     * the not-found hint actually recommends) hit the same path. The QN
     * lookup uses the same scan_node helper as the bare lookup, so the
     * shallow struct copy below transfers ownership of the strdup'd string
     * fields cleanly and cbm_store_free_nodes will free them. */
    cbm_node_t *nodes = NULL;
    int node_count = 0;
    cbm_store_find_nodes_by_name(store, project, func_name, &nodes, &node_count);

    if (node_count == 0) {
        cbm_node_t qn_node = {0};
        if (cbm_store_find_node_by_qn(store, project, func_name, &qn_node) == CBM_STORE_OK) {
            /* A zero-row name lookup still returns its allocated (empty)
             * array; release it before the fallback replaces the pointer. */
            cbm_store_free_nodes(nodes, 0);
            nodes = malloc(sizeof(cbm_node_t));
            if (nodes) {
                nodes[0] = qn_node;
                node_count = 1;
            } else {
                free_node_contents(&qn_node);
            }
        }
    }
    if (node_count == 0) {
        /* A bare base QN names every signature-qualified overload (#2061);
         * several overloads report ambiguity below like same-named nodes. */
        cbm_store_free_nodes(nodes, 0);
        nodes = NULL;
        cbm_store_find_nodes_by_qn_base(store, project, func_name, false, &nodes, &node_count);
    }

    if (node_count == 0) {
        yyjson_mut_doc *error_doc = yyjson_mut_doc_new(NULL);
        yyjson_mut_val *error_obj = yyjson_mut_obj(error_doc);
        yyjson_mut_doc_set_root(error_doc, error_obj);
        yyjson_mut_obj_add_str(error_doc, error_obj, "error", "function not found");
        yyjson_mut_obj_add_strcpy(error_doc, error_obj, "function_name", func_name);
        yyjson_mut_obj_add_str(error_doc, error_obj, "hint",
                               "Use search_graph(name_pattern=...) to find the exact qualified "
                               "name, then pass it to trace_path.");
        char *error_json = cbm_mcp_yy_doc_to_str(error_doc);
        yyjson_mut_doc_free(error_doc);
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        cbm_store_free_nodes(nodes, 0);
        char *result = cbm_mcp_text_result(error_json ? error_json : "function not found", true);
        free(error_json);
        return result;
    }

    /* Disambiguate same-named matches: prefer the real definition, and report
     * ambiguity (rather than silently tracing nodes[0]) on a genuine tie — e.g.
     * a C main() vs a same-named shell-script main(). */
    bool trace_ambiguous = false;
    int sel = pick_resolved_node(nodes, node_count, &trace_ambiguous);
    if (trace_ambiguous) {
        char *result = mori_snippet_suggestions(func_name, nodes, node_count);
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        cbm_store_free_nodes(nodes, node_count);
        return result;
    }

    /* Response encoding: tree tables by default; format:"json" emits the
     * same grouped model as structured JSON. */
    char *trace_format = cbm_mcp_get_string_arg(args, "format");
    bool trace_legacy_json = trace_format && strcmp(trace_format, "json") == 0;
    free(trace_format);

    /* Edge types: explicit > mode-based > default */
    const char *edge_types[MCP_COL_16];
    int edge_type_count = 0;
    yyjson_doc *et_doc_keep = resolve_trace_edge_types(args, mode, edge_types, &edge_type_count);

    /* Run BFS for each requested direction.
     * IMPORTANT: emitters borrow node-string pointers — traversal results
     * must stay alive until after serialization. */
    bool do_outbound = strcmp(direction, "outbound") == 0 || strcmp(direction, "both") == 0;
    bool do_inbound = strcmp(direction, "inbound") == 0 || strcmp(direction, "both") == 0;

    cbm_traverse_result_t tr_out = {0};
    cbm_traverse_result_t tr_in = {0};

    bool data_flow = mode && strcmp(mode, "data_flow") == 0;
    bool need_edge_data = data_flow || include_evidence;
    int edge_data_limit = need_edge_data ? MCP_BFS_LIMIT_MAX : 0;

    (void)sel; /* union across all same-name nodes — see bfs_union_same_name (#546) */

    /* Traverse with the SAFETY ceiling (not the page size): the recursive CTE
     * enumerates the full depth-bounded reachable set regardless of LIMIT, so
     * materializing up to MCP_BFS_LIMIT_MAX rows costs the same traversal —
     * and gives exact totals plus the rows every later page needs. The page
     * size (trace_limit) only bounds what THIS response emits. */
    int traversal_rc = CBM_STORE_OK;
    if (do_outbound) {
        traversal_rc =
            bfs_union_same_name(store, nodes, node_count, "outbound", edge_types, edge_type_count,
                                depth, MCP_BFS_LIMIT_MAX, edge_data_limit, &tr_out);
    }
    if (traversal_rc == CBM_STORE_OK && do_inbound) {
        traversal_rc =
            bfs_union_same_name(store, nodes, node_count, "inbound", edge_types, edge_type_count,
                                depth, MCP_BFS_LIMIT_MAX, edge_data_limit, &tr_in);
    }
    if (traversal_rc != CBM_STORE_OK) {
        cbm_store_traverse_free(&tr_out);
        cbm_store_traverse_free(&tr_in);
        cbm_store_free_nodes(nodes, node_count);
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        if (et_doc_keep) {
            yyjson_doc_free(et_doc_keep);
        }
        return cbm_mcp_text_result("trace traversal failed; inspect index_status and retry", true);
    }
    if (!include_tests) {
        trace_filter_test_rows(&tr_out);
        trace_filter_test_rows(&tr_in);
    }

    const cbm_trace_leg_t outbound = {.rows = &tr_out, .count = tr_out.visited_count};
    const cbm_trace_leg_t inbound = {.rows = &tr_in, .count = tr_in.visited_count};
    cbm_trace_page_start_t start = {0};
    cursor_error = mori_trace_page_start(&pagination, &outbound, &inbound, trace_read_watermark,
                                        &start);
    CBM_MSAN_WRITTEN(&start, sizeof(start));
    if (cursor_error) {
        cbm_store_traverse_free(&tr_out);
        cbm_store_traverse_free(&tr_in);
        cbm_store_free_nodes(nodes, node_count);
        free(func_name);
        free(project);
        free(direction);
        free(mode);
        free(param_name);
        if (et_doc_keep) {
            yyjson_doc_free(et_doc_keep);
        }
        return cbm_mcp_text_result(cursor_error, true);
    }
    cbm_trace_page_t page = {0};
    mori_trace_page(&pagination, generation, &outbound, &inbound, trace_read_watermark, &start,
                    trace_limit, &page);
    CBM_MSAN_WRITTEN(&page, sizeof(page));
    const int requested_out_len = page.outbound;
    const int requested_in_len = page.inbound;
    const int requested_page_rows = requested_out_len + requested_in_len;
    int row_target = requested_page_rows;
    int budget_search_low = 0;
    int budget_search_high = requested_page_rows;
    int budget_search_best = 0;
    bool budget_search_active = false;
    bool output_budget_hit = false;
    bool emit_optional_fields = risk_labels || data_flow || include_evidence;
    bool optional_fields_omitted = false;
    char *json = NULL;

    bool trace_includes_calls = false;
    for (int i = 0; i < edge_type_count; i++) {
        if (strcmp(edge_types[i], "CALLS") == 0) {
            trace_includes_calls = true;
            break;
        }
    }
    /* include_overrides: the possible callees of the outbound rows this page
     * requests, computed once. They are optional output: under the byte
     * ceiling they yield before every other field and every graph row. */
    trace_possibles_t possibles = {0};
    bool emit_possibles = include_overrides && do_outbound && trace_includes_calls;
    bool possibles_omitted = false;
    if (emit_possibles) {
        trace_possibles_for_page(store, nodes, node_count, &tr_out, start.outbound, requested_out_len,
                                 include_tests, &possibles);
    }
    bool unresolved_out = false;
    bool unresolved_in = false;
    trace_coverage_scope_t coverage_scope = {.roots = nodes,
                                             .root_count = node_count,
                                             .outbound = &tr_out,
                                             .inbound = &tr_in,
                                             .include_tests = include_tests,
                                             .do_outbound = do_outbound,
                                             .do_inbound = do_inbound};
    trace_call_coverage(store, project, &coverage_scope, trace_includes_calls, &unresolved_out,
                        &unresolved_in);
    trace_recursion_t recursion = trace_recursion_metadata(nodes, node_count);
    const char *out_relation = unresolved_out ? "unknown" : (tr_out.truncated ? "gte" : "eq");
    const char *in_relation = unresolved_in ? "unknown" : (tr_in.truncated ? "gte" : "eq");

    trace_edge_context_t out_edge_ctx = {
        .full = &tr_out, .roots = nodes, .root_count = node_count, .inbound = false};
    trace_edge_context_t in_edge_ctx = {
        .full = &tr_in, .roots = nodes, .root_count = node_count, .inbound = true};
    if (need_edge_data && requested_out_len > 0) {
        trace_prepare_predecessors(srv, &out_edge_ctx);
    }
    if (need_edge_data && requested_in_len > 0) {
        trace_prepare_predecessors(srv, &in_edge_ctx);
    }

render_trace_output:;
    if (row_target != page.outbound + page.inbound) {
        mori_trace_page(&pagination, generation, &outbound, &inbound, trace_read_watermark, &start,
                        row_target, &page);
        CBM_MSAN_WRITTEN(&page, sizeof(page));
    }
    bool more_rows = page.has_more;
    bool engine_saturated = tr_out.truncated || tr_in.truncated;
    bool edge_data_saturated = tr_out.edges_truncated || tr_in.edges_truncated;
    bool trace_truncated =
        more_rows || engine_saturated || edge_data_saturated || output_budget_hit;
    const char *next_tok = page.next;

    /* Window views: visited offset + count; the full edges array stays
     * attached so data_flow args resolve for boundary nodes whose incoming
     * edge originated on an earlier page. */
    cbm_traverse_result_t view_out = tr_out;
    view_out.visited = tr_out.visited ? tr_out.visited + start.outbound : NULL;
    view_out.visited_count = page.outbound;
    cbm_traverse_result_t view_in = tr_in;
    view_in.visited = tr_in.visited ? tr_in.visited + start.inbound : NULL;
    view_in.visited_count = page.inbound;

    int out_total = outbound.count;
    int in_total = inbound.count;

    free(json);
    json = NULL;
    if (!trace_legacy_json) {
        cbm_sb_t sb;
        cbm_sb_init(&sb);
        cbm_tree_scalar_str(&sb, "function", func_name);
        cbm_tree_scalar_str(&sb, "direction", direction);
        if (mode) {
            cbm_tree_scalar_str(&sb, "mode", mode);
        }
        trace_recursion_tree(&sb, &recursion, trace_includes_calls);
        /* Grouped tree is THE default; risk_labels/data_flow keep the flat
         * table (extra columns) in the same tree syntax. */
        bool render_risk = risk_labels && emit_optional_fields;
        bool render_data_flow = data_flow && emit_optional_fields;
        bool render_evidence = include_evidence && emit_optional_fields;
        bool flat_trace = render_risk || render_data_flow;
        if (do_outbound) {
            cbm_tree_scalar_int(&sb, "callees_total", out_total);
            cbm_tree_scalar_str(&sb, "callees_total_relation", out_relation);
            if (flat_trace) {
                bfs_to_toon_table(&sb, "callees", &view_out, render_risk, include_tests,
                                  render_data_flow, render_evidence, &out_edge_ctx);
            } else {
                bfs_to_adaptive_tree_table(&sb, "callees", &view_out, include_tests,
                                           render_evidence, &out_edge_ctx);
            }
        }
        if (emit_possibles) {
            trace_possibles_tree(&sb, &tr_out, &possibles);
            if (possibles.truncated) {
                cbm_tree_scalar_bool(&sb, "possible_callees_truncated", true);
            }
            if (possibles.failed) {
                cbm_tree_scalar_bool(&sb, "possible_callees_incomplete", true);
            }
        }
        if (do_inbound) {
            cbm_tree_scalar_int(&sb, "callers_total", in_total);
            cbm_tree_scalar_str(&sb, "callers_total_relation", in_relation);
            if (flat_trace) {
                bfs_to_toon_table(&sb, "callers", &view_in, render_risk, include_tests,
                                  render_data_flow, render_evidence, &in_edge_ctx);
            } else {
                bfs_to_adaptive_tree_table(&sb, "callers", &view_in, include_tests, render_evidence,
                                           &in_edge_ctx);
            }
        }
        if (trace_truncated) {
            cbm_tree_scalar_bool(&sb, "truncated", true);
            cbm_tree_scalar_bool(&sb, "has_more", more_rows);
            cbm_tree_scalar_str(
                &sb, "truncation_reason",
                output_budget_hit
                    ? "output_budget"
                    : (more_rows ? "page_limit"
                                 : (engine_saturated ? "engine_limit" : "edge_data_limit")));
            if (output_budget_hit) {
                cbm_tree_scalar_int(&sb, "max_output_bytes", (long long)output_budget_bytes);
            }
            if (optional_fields_omitted) {
                cbm_tree_scalar_bool(&sb, "optional_fields_omitted", true);
                trace_emit_omitted_optional_fields_tree(&sb, risk_labels, data_flow,
                                                        include_evidence);
            }
            if (possibles_omitted) {
                cbm_tree_scalar_bool(&sb, "possible_callees_omitted", true);
            }
            if (engine_saturated) {
                cbm_tree_scalar_bool(&sb, "engine_saturated", true);
            }
            if (edge_data_saturated) {
                cbm_tree_scalar_bool(&sb, "edge_data_saturated", true);
            }
            if (next_tok[0]) {
                cbm_tree_scalar_str(&sb, "next", next_tok);
                cbm_tree_scalar_str(&sb, "hint",
                                    "more rows exist — re-call with cursor set to 'next' and ALL "
                                    "other arguments identical (no duplicates), or narrow with "
                                    "depth/edge_types");
            } else if (more_rows) {
                cbm_tree_scalar_str(&sb, "hint",
                                    "more rows exist — re-call with a higher 'limit' (cursors "
                                    "unavailable: index predates generation tracking)");
            } else if (engine_saturated) {
                cbm_tree_scalar_str(
                    &sb, "hint",
                    "Traversal reached the 5000-node safety ceiling; narrow depth/edge_types "
                    "or use query_graph for a differently bounded traversal.");
            } else {
                cbm_tree_scalar_str(&sb, "hint",
                                    "Optional edge evidence reached its 5000-edge ceiling; narrow "
                                    "depth/edge_types or disable data_flow/include_evidence.");
            }
        }
        json = cbm_sb_finish(&sb);
    } else {
        yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
        yyjson_mut_val *root = yyjson_mut_obj(doc);
        yyjson_mut_doc_set_root(doc, root);

        yyjson_mut_obj_add_str(doc, root, "function", func_name);
        yyjson_mut_obj_add_str(doc, root, "direction", direction);
        if (mode) {
            yyjson_mut_obj_add_str(doc, root, "mode", mode);
        }
        trace_recursion_json(doc, root, &recursion, trace_includes_calls);
        if (do_outbound) {
            yyjson_mut_obj_add_int(doc, root, "callees_total", out_total);
            yyjson_mut_obj_add_str(doc, root, "callees_total_relation", out_relation);
            yyjson_mut_obj_add_val(
                doc, root, "callees",
                bfs_to_tree_json(doc, &view_out, risk_labels && emit_optional_fields, include_tests,
                                 data_flow && emit_optional_fields,
                                 include_evidence && emit_optional_fields, &out_edge_ctx));
        }
        if (emit_possibles) {
            yyjson_mut_obj_add_val(doc, root, "possible_callees",
                                   trace_possibles_json(doc, &tr_out, &possibles));
            if (possibles.truncated) {
                yyjson_mut_obj_add_bool(doc, root, "possible_callees_truncated", true);
            }
            if (possibles.failed) {
                yyjson_mut_obj_add_bool(doc, root, "possible_callees_incomplete", true);
            }
        }
        if (do_inbound) {
            yyjson_mut_obj_add_int(doc, root, "callers_total", in_total);
            yyjson_mut_obj_add_str(doc, root, "callers_total_relation", in_relation);
            yyjson_mut_obj_add_val(
                doc, root, "callers",
                bfs_to_tree_json(doc, &view_in, risk_labels && emit_optional_fields, include_tests,
                                 data_flow && emit_optional_fields,
                                 include_evidence && emit_optional_fields, &in_edge_ctx));
        }
        if (trace_truncated) {
            yyjson_mut_obj_add_bool(doc, root, "truncated", true);
            yyjson_mut_obj_add_bool(doc, root, "has_more", more_rows);
            yyjson_mut_obj_add_str(
                doc, root, "truncation_reason",
                output_budget_hit
                    ? "output_budget"
                    : (more_rows ? "page_limit"
                                 : (engine_saturated ? "engine_limit" : "edge_data_limit")));
            if (output_budget_hit) {
                yyjson_mut_obj_add_uint(doc, root, "max_output_bytes", output_budget_bytes);
            }
            if (optional_fields_omitted) {
                yyjson_mut_obj_add_bool(doc, root, "optional_fields_omitted", true);
                trace_emit_omitted_optional_fields_json(doc, root, risk_labels, data_flow,
                                                        include_evidence);
            }
            if (possibles_omitted) {
                yyjson_mut_obj_add_bool(doc, root, "possible_callees_omitted", true);
            }
            if (engine_saturated) {
                yyjson_mut_obj_add_bool(doc, root, "engine_saturated", true);
            }
            if (edge_data_saturated) {
                yyjson_mut_obj_add_bool(doc, root, "edge_data_saturated", true);
            }
            if (next_tok[0]) {
                yyjson_mut_obj_add_strcpy(doc, root, "next_cursor", next_tok);
            }
        }
        /* Serialize BEFORE freeing traversal results (yyjson borrows strings) */
        json = cbm_mcp_yy_doc_to_str(doc);
        yyjson_mut_doc_free(doc);
    }

    /* Apply the deterministic byte ceiling after serialization. Optional
     * diagnostics yield first; if primary graph rows still do not fit, find
     * the largest whole-row prefix. Cursor watermarks are recomputed on every
     * render, so `next` always follows the last row actually emitted. */
    if (json && strlen(json) > output_budget_bytes) {
        output_budget_hit = true;
        if (emit_possibles && possibles.items.count > 0) {
            emit_possibles = false;
            possibles_omitted = true;
            goto render_trace_output;
        }
        if (emit_optional_fields) {
            emit_optional_fields = false;
            optional_fields_omitted = true;
            goto render_trace_output;
        }
        if (row_target <= 1 || requested_page_rows == 0) {
            free(json);
            bool floor_has_more = requested_page_rows > 0;
            if (!trace_legacy_json) {
                cbm_sb_t floor;
                cbm_sb_init(&floor);
                trace_recursion_tree(&floor, &recursion, trace_includes_calls);
                if (do_outbound) {
                    cbm_tree_scalar_int(&floor, "callees_total", out_total);
                    cbm_tree_scalar_str(&floor, "callees_total_relation", out_relation);
                }
                if (do_inbound) {
                    cbm_tree_scalar_int(&floor, "callers_total", in_total);
                    cbm_tree_scalar_str(&floor, "callers_total_relation", in_relation);
                }
                cbm_tree_scalar_bool(&floor, "has_more", floor_has_more);
                if (floor_has_more) {
                    cbm_tree_scalar_bool(&floor, "continuation_requires_higher_budget", true);
                }
                cbm_tree_scalar_bool(&floor, "truncated", true);
                cbm_tree_scalar_str(&floor, "truncation_reason", "output_budget");
                cbm_tree_scalar_bool(&floor, "output_budget_floor_exceeded", true);
                cbm_tree_scalar_int(&floor, "max_output_bytes", (long long)output_budget_bytes);
                if (optional_fields_omitted) {
                    cbm_tree_scalar_bool(&floor, "optional_fields_omitted", true);
                    trace_emit_omitted_optional_fields_tree(&floor, risk_labels, data_flow,
                                                            include_evidence);
                }
                if (possibles_omitted) {
                    cbm_tree_scalar_bool(&floor, "possible_callees_omitted", true);
                }
                cbm_tree_scalar_str(&floor, "hint",
                                    "raise max_output_tokens; no identifier was sliced");
                json = cbm_sb_finish(&floor);
            } else {
                yyjson_mut_doc *floor_doc = yyjson_mut_doc_new(NULL);
                yyjson_mut_val *floor = yyjson_mut_obj(floor_doc);
                yyjson_mut_doc_set_root(floor_doc, floor);
                trace_recursion_json(floor_doc, floor, &recursion, trace_includes_calls);
                if (do_outbound) {
                    yyjson_mut_obj_add_int(floor_doc, floor, "callees_total", out_total);
                    yyjson_mut_obj_add_str(floor_doc, floor, "callees_total_relation",
                                           out_relation);
                }
                if (do_inbound) {
                    yyjson_mut_obj_add_int(floor_doc, floor, "callers_total", in_total);
                    yyjson_mut_obj_add_str(floor_doc, floor, "callers_total_relation", in_relation);
                }
                yyjson_mut_obj_add_bool(floor_doc, floor, "has_more", floor_has_more);
                if (floor_has_more) {
                    yyjson_mut_obj_add_bool(floor_doc, floor, "continuation_requires_higher_budget",
                                            true);
                }
                yyjson_mut_obj_add_bool(floor_doc, floor, "truncated", true);
                yyjson_mut_obj_add_str(floor_doc, floor, "truncation_reason", "output_budget");
                yyjson_mut_obj_add_bool(floor_doc, floor, "output_budget_floor_exceeded", true);
                yyjson_mut_obj_add_uint(floor_doc, floor, "max_output_bytes", output_budget_bytes);
                if (optional_fields_omitted) {
                    yyjson_mut_obj_add_bool(floor_doc, floor, "optional_fields_omitted", true);
                    trace_emit_omitted_optional_fields_json(floor_doc, floor, risk_labels,
                                                            data_flow, include_evidence);
                }
                if (possibles_omitted) {
                    yyjson_mut_obj_add_bool(floor_doc, floor, "possible_callees_omitted", true);
                }
                yyjson_mut_obj_add_str(floor_doc, floor, "hint",
                                       "raise max_output_tokens; no identifier was sliced");
                json = cbm_mcp_yy_doc_to_str(floor_doc);
                yyjson_mut_doc_free(floor_doc);
            }
            goto trace_output_ready;
        }
        if (!budget_search_active) {
            budget_search_active = true;
            budget_search_low = 1;
            budget_search_high = row_target - 1;
        } else {
            budget_search_high = row_target - 1;
        }
        if (budget_search_low > budget_search_high) {
            if (budget_search_best < 1) {
                row_target = 1;
            } else {
                row_target = budget_search_best;
            }
            budget_search_active = false;
            goto render_trace_output;
        }
        row_target = budget_search_low + (budget_search_high - budget_search_low) / 2;
        goto render_trace_output;
    }
    if (budget_search_active) {
        budget_search_best = row_target;
        budget_search_low = row_target + 1;
        if (budget_search_low <= budget_search_high) {
            row_target = budget_search_low + (budget_search_high - budget_search_low + 1) / 2;
            goto render_trace_output;
        }
    }

trace_output_ready:

    /* Now safe to free traversal data */
    free(out_edge_ctx.projection);
    free(in_edge_ctx.projection);
    if (do_outbound) {
        cbm_store_traverse_free(&tr_out);
    }
    if (do_inbound) {
        cbm_store_traverse_free(&tr_in);
    }

    cbm_store_free_nodes(nodes, node_count);
    free(func_name);
    free(project);
    free(direction);
    free(mode);
    free(param_name);
    trace_possibles_free(&possibles);
    if (et_doc_keep) {
        yyjson_doc_free(et_doc_keep);
    }

    char *result = cbm_mcp_text_result(json, false);
    free(json);
    return result;
}

/* ── Helper: free heap fields of a stack-allocated node ────────── */

static void free_node_contents(cbm_node_t *n) {
    safe_str_free(&n->project);
    safe_str_free(&n->label);
    safe_str_free(&n->name);
    safe_str_free(&n->qualified_name);
    safe_str_free(&n->file_path);
    safe_str_free(&n->properties_json);
    memset(n, 0, sizeof(*n));
}

/* ── get_code_snippet ─────────────────────────────────────────── */

/* Copy a node from an array into a heap-allocated standalone node. */
static void copy_node(const cbm_node_t *src, cbm_node_t *dst) {
    dst->id = src->id;
    dst->project = cbm_mcp_heap_strdup(src->project);
    dst->label = cbm_mcp_heap_strdup(src->label);
    dst->name = cbm_mcp_heap_strdup(src->name);
    dst->qualified_name = cbm_mcp_heap_strdup(src->qualified_name);
    dst->file_path = cbm_mcp_heap_strdup(src->file_path);
    dst->start_line = src->start_line;
    dst->end_line = src->end_line;
    dst->properties_json = src->properties_json ? cbm_mcp_heap_strdup(src->properties_json) : NULL;
}

/* A PDF is read as its text layer at index time (doc_pdf.c); its bytes are no
 * source text. Its page Sections carry the page's text as their docstring. */
static bool snippet_is_pdf(const char *file_path) {
    size_t n = file_path ? strlen(file_path) : 0;
    return n >= 4 && file_path[n - 4] == '.' && (file_path[n - 3] | 0x20) == 'p' &&
           (file_path[n - 2] | 0x20) == 'd' && (file_path[n - 1] | 0x20) == 'f';
}

static char *snippet_pdf_text(const cbm_node_t *node) {
    if (!node->properties_json) {
        return NULL;
    }
    yyjson_doc *pd = yyjson_read(node->properties_json, strlen(node->properties_json), 0);
    if (!pd) {
        return NULL;
    }
    yyjson_val *ds = yyjson_obj_get(yyjson_doc_get_root(pd), "docstring");
    const char *text = yyjson_is_str(ds) ? yyjson_get_str(ds) : NULL;
    char *out = text && text[0] ? mori_snippet_source_text(text) : NULL;
    yyjson_doc_free(pd);
    return out;
}

/* The same captured bytes supply both the freshness verdict and the snippet.
 * Only an uncaptured, contained path may be reopened. */
static char *resolve_snippet_source(const char *root_path, const char *file_path,
                                    const cbm_mcp_snippet_window_t *window, bool source_drift,
                                    const cbm_sb_t *captured, char **out_abs_path) {
    *out_abs_path = NULL;
    if (!root_path || !file_path) {
        return NULL;
    }
    if (!source_drift) {
        size_t apsz = strlen(root_path) + strlen(file_path) + MCP_SEPARATOR;
        char *abs_path = malloc(apsz);
        if (!abs_path) {
            return NULL;
        }
        snprintf(abs_path, apsz, "%s/%s", root_path, file_path);
        *out_abs_path = abs_path;
        if (!cbm_path_within_root(root_path, abs_path)) {
            return NULL;
        }
    }
    if (captured) {
        return mori_snippet_captured_source(window, source_drift,
                                           (const uint8_t *)captured->buf, captured->len);
    }
    if (source_drift) {
        return NULL;
    }
    char *raw = cbm_mcp_read_file_lines(*out_abs_path, window->start, window->end);
    char *text = mori_snippet_source_text(raw);
    free(raw);
    return text;
}

static bool utf8_is_cont(unsigned char c) {
    return (c & 0xC0) == 0x80;
}

size_t cbm_mcp_utf8_sequence_len(const unsigned char *p, const unsigned char *end) {
    size_t remaining = (size_t)(end - p);
    unsigned char c = *p;
    if (c < 0x80) {
        return 1;
    }
    if (c >= 0xC2 && c <= 0xDF && remaining >= 2 && utf8_is_cont(p[1])) {
        return 2;
    }
    if (c == 0xE0 && remaining >= 3 && p[1] >= 0xA0 && p[1] <= 0xBF && utf8_is_cont(p[2])) {
        return 3;
    }
    if (c >= 0xE1 && c <= 0xEC && remaining >= 3 && utf8_is_cont(p[1]) && utf8_is_cont(p[2])) {
        return 3;
    }
    if (c == 0xED && remaining >= 3 && p[1] >= 0x80 && p[1] <= 0x9F && utf8_is_cont(p[2])) {
        return 3;
    }
    if (c >= 0xEE && c <= 0xEF && remaining >= 3 && utf8_is_cont(p[1]) && utf8_is_cont(p[2])) {
        return 3;
    }
    if (c == 0xF0 && remaining >= 4 && p[1] >= 0x90 && p[1] <= 0xBF && utf8_is_cont(p[2]) &&
        utf8_is_cont(p[3])) {
        return 4;
    }
    if (c >= 0xF1 && c <= 0xF3 && remaining >= 4 && utf8_is_cont(p[1]) && utf8_is_cont(p[2]) &&
        utf8_is_cont(p[3])) {
        return 4;
    }
    if (c == 0xF4 && remaining >= 4 && p[1] >= 0x80 && p[1] <= 0x8F && utf8_is_cont(p[2]) &&
        utf8_is_cont(p[3])) {
        return 4;
    }
    return 0;
}

char *cbm_mcp_sanitize_utf8_lossy(const char *s) {
    enum { UTF8_REPLACEMENT_LEN = 3 };
    if (!s) {
        return NULL;
    }
    size_t len = strlen(s);
    if (len > (((size_t)-1) - SKIP_ONE) / UTF8_REPLACEMENT_LEN) {
        return NULL;
    }
    char *out = malloc(len * UTF8_REPLACEMENT_LEN + SKIP_ONE);
    if (!out) {
        return NULL;
    }

    const unsigned char *p = (const unsigned char *)s;
    const unsigned char *end = p + len;
    unsigned char *dst = (unsigned char *)out;
    while (p < end) {
        size_t n = cbm_mcp_utf8_sequence_len(p, end);

        if (n > 0) {
            memcpy(dst, p, n);
            dst += n;
            p += n;
        } else {
            *dst++ = 0xEF;
            *dst++ = 0xBF;
            *dst++ = 0xBD;
            p++;
        }
    }
    *dst = '\0';
    return out;
}

/* Doc -> code candidates (doc_link_candidates): on a Section, the functions,
 * whole files and the home folder it is possibly about; on a function or
 * method, the sections that possibly describe it; on a file (get_file_outline),
 * the sections that possibly describe the file or a folder holding it --
 * highest p first. Candidates with a judged probability for the agent to
 * verify, never links. A row whose other end no longer resolves (a delta
 * update renamed or removed it) is skipped. */
enum { MCP_DOC_CANDIDATES_MAX = 5, MCP_DOC_CANDIDATES_SECTION_MAX = 10 };
/* The strings are borrowed from the returned document. */
static yyjson_doc *read_doc_candidate_evidence(const char *evidence,
                                               cbm_mcp_snippet_candidate_t *candidate) {
    yyjson_doc *doc = evidence ? yyjson_read(evidence, strlen(evidence), 0) : NULL;
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *kind = yyjson_obj_get(root, "kind");
    yyjson_val *position = yyjson_obj_get(root, "position");
    yyjson_val *shared_terms = yyjson_obj_get(root, "shared_terms");
    yyjson_val *name_tokens = yyjson_obj_get(root, "name_tokens");
    candidate->kind = yyjson_is_str(kind) ? yyjson_get_str(kind) : NULL;
    candidate->position = yyjson_is_str(position) ? yyjson_get_str(position) : NULL;
    candidate->has_shared_terms = yyjson_is_int(shared_terms);
    candidate->has_name_tokens = yyjson_is_int(name_tokens);
    candidate->shared_terms = (int)yyjson_get_int(shared_terms);
    candidate->name_tokens = (int)yyjson_get_int(name_tokens);
    return doc;
}

static void visit_doc_candidates(cbm_store_t *store, const char *project,
                                 cbm_doc_candidate_t *rows, int count, bool by_section,
                                 cbm_mcp_snippet_candidate_sink_fn emit, void *context) {
    for (int i = 0; i < count; i++) {
        cbm_node_t other = {0};
        const char *qn = by_section ? rows[i].target_qn : rows[i].section_qn;
        if (cbm_store_find_node_by_qn(store, project, qn, &other) != CBM_STORE_OK) {
            continue;
        }
        cbm_mcp_snippet_candidate_t candidate = {.node = &other, .probability = rows[i].p};
        yyjson_doc *evidence_doc = read_doc_candidate_evidence(rows[i].evidence, &candidate);
        emit(context, &candidate);
        yyjson_doc_free(evidence_doc);
        free_node_contents(&other);
    }
    cbm_store_doc_candidates_free(rows, count);
}

void cbm_mcp_snippet_visit_candidates(cbm_store_t *store, const cbm_node_t *node, bool by_section,
                                      cbm_mcp_snippet_candidate_sink_fn emit, void *context) {
    cbm_doc_candidate_t *rows = NULL;
    int count = 0;
    if (cbm_store_doc_candidates_get(store, node->project, by_section ? node->qualified_name : NULL,
                                     by_section ? NULL : node->qualified_name,
                                     by_section ? MCP_DOC_CANDIDATES_SECTION_MAX
                                                : MCP_DOC_CANDIDATES_MAX,
                                     &rows, &count) == CBM_STORE_OK) {
        visit_doc_candidates(store, node->project, rows, count, by_section, emit, context);
    }
}

void cbm_mcp_visit_path_candidates(cbm_store_t *store, const char *project, const char *path,
                                   cbm_mcp_snippet_candidate_sink_fn emit, void *context) {
    cbm_doc_candidate_t *rows = NULL;
    int count = 0;
    if (cbm_store_doc_candidates_for_path(store, project, path, MCP_DOC_CANDIDATES_MAX, &rows,
                                          &count) == CBM_STORE_OK) {
        visit_doc_candidates(store, project, rows, count, false, emit, context);
    }
}

void cbm_mcp_snippet_free_tree(char *tree) {
    free(tree);
}

static char *snippet_response_for_node(cbm_mcp_server_t *srv, const cbm_node_t *node,
                                       const char *match_method, bool include_neighbors,
                                       const char *args) {
    char *root_path = cbm_mcp_get_project_root(srv, node->project);

    char *source_mode = cbm_mcp_get_string_arg(args, "source_mode");
    bool explicit_full = source_mode && strcmp(source_mode, "full") == 0;
    cbm_mcp_snippet_window_request_t request = {
        .node_start = node->start_line,
        .node_end = node->end_line,
        .requested_start = cbm_mcp_get_int_arg(args, "start_line", 0),
        .max_lines = cbm_mcp_get_int_arg(args, "max_lines", 0),
        .max_output_tokens = cbm_mcp_get_int_arg(args, "max_output_tokens", explicit_full ? 0 : 2500),
        .explicit_full = explicit_full,
        .explicit_outline = source_mode && strcmp(source_mode, "outline") == 0,
        .container = node->label &&
                     (strcmp(node->label, "File") == 0 || strcmp(node->label, "Module") == 0 ||
                      strcmp(node->label, "Class") == 0 || strcmp(node->label, "Interface") == 0),
    };
    free(source_mode);
    cbm_mcp_snippet_window_t window = mori_snippet_plan(&request);
    CBM_MSAN_WRITTEN(&window, sizeof(window));
    cbm_log_debug("get_code_snippet.window", "backend", "rust");
    /* #2585: start/end are indexed line numbers. Slice the file only when its
     * bytes are the indexed bytes; otherwise the same range can hold another
     * symbol's code. The file is read once: the slice comes from the same
     * bytes whose hash was checked, so a concurrent write cannot slip in
     * between. Unverifiable files keep the previous behavior and say so
     * through content_verified. */
    const char *source_freshness = NULL;
    bool source_content_verified = false;
    bool source_drift = false;
    cbm_sb_t captured;
    cbm_sb_init(&captured);
    bool captured_ok = false;
    if (!window.outline && !snippet_is_pdf(node->file_path) && root_path && node->file_path) {
        bool outside = false;
        source_freshness = cbm_mcp_coverage_path_freshness_capture(
            srv->store, node->project, root_path, node->file_path, &outside,
            &source_content_verified, &captured, &captured_ok);
        source_drift = source_content_verified && !cbm_mcp_coverage_freshness_current(
                                                      source_freshness, source_content_verified);
#ifdef CBM_ENABLE_TEST_SEAMS
        if (srv->snippet_capture_test_hook) {
            srv->snippet_capture_test_hook(srv->snippet_capture_test_context, node->file_path);
        }
#endif
    }
    char *abs_path = NULL;
    char *source = NULL;
    if (!window.outline) {
        source = snippet_is_pdf(node->file_path)
                     ? snippet_pdf_text(node)
                     : resolve_snippet_source(root_path, node->file_path, &window, source_drift,
                                               captured_ok ? &captured : NULL, &abs_path);
    }
    cbm_sb_free(&captured);

    char generation[QUERY_GRAPH_GENERATION_CAP] = "";
    cbm_store_t *store = srv->store;
    if (cbm_store_generation(store, generation, sizeof(generation)) != CBM_STORE_OK) {
        generation[0] = '\0';
    }

    cbm_node_t *members = NULL;
    int member_count = 0;
    if (window.outline) {
        (void)cbm_store_find_nodes_by_file(store, node->project, node->file_path, &members,
                                           &member_count);
    }
    cbm_mcp_snippet_input_t input = {
        .node = node,
        .window = &window,
        .store = store,
        .display_path = abs_path ? abs_path : node->file_path,
        .generation = generation,
        .source = source,
        .freshness = source_freshness,
        .match_method = match_method,
        .members = members,
        .member_count = member_count,
        .member_offset = window.outline ? cbm_mcp_get_int_arg(args, "member_offset", 0) : 0,
        .member_limit = window.outline ? cbm_mcp_get_int_arg(args, "member_limit", 50) : 0,
        .content_verified = source_content_verified,
        .source_drift = source_drift,
        .json_format = cbm_mcp_wants_json(args),
    };
    cbm_store_node_degree(store, node->id, &input.callers, &input.callees);

    cbm_coverage_row_t *coverage = NULL;
    int coverage_count = 0;
    if (node->file_path && node->file_path[0] && node->project &&
        cbm_store_coverage_get_path(store, node->project, node->file_path, &coverage,
                                    &coverage_count) == CBM_STORE_OK) {
        input.coverage = coverage;
        input.coverage_count = coverage_count;
    }
    if (include_neighbors) {
        cbm_store_node_neighbor_names(store, node->id, MCP_DEFAULT_LIMIT, &input.caller_names,
                                      &input.caller_count, &input.callee_names,
                                      &input.callee_count);
    }

    char *result = mori_snippet_response(&input);
    cbm_log_debug("get_code_snippet.response", "backend", "rust");
    cbm_store_free_nodes(members, member_count);
    cbm_store_free_coverage(coverage, coverage_count);
    for (int i = 0; i < input.caller_count; i++) {
        free(input.caller_names[i]);
    }
    for (int i = 0; i < input.callee_count; i++) {
        free(input.callee_names[i]);
    }
    free(input.caller_names);
    free(input.callee_names);
    free(root_path);
    free(abs_path);
    mori_snippet_free_source(source);
    return result;
}

/* Respond from one lookup tier's candidates (always consumed), or NULL when
 * the tier found nothing. One match answers directly; several prefer the real
 * definition (a .c body over a .h declaration, a Function over a Module) so
 * an unambiguous-by-preference match resolves without a disambiguation round
 * trip; only a genuine tie returns suggestions. */
static char *snippet_from_tier(cbm_mcp_server_t *srv, cbm_node_t *nodes, int count,
                               const char *input, const char *match_method, bool include_neighbors,
                               const char *args) {
    if (count <= 0) {
        cbm_store_free_nodes(nodes, count);
        return NULL;
    }
    bool ambiguous = false;
    int sel = count == SKIP_ONE ? 0 : pick_resolved_node(nodes, count, &ambiguous);
    if (ambiguous) {
        char *result = mori_snippet_suggestions(input, nodes, count);
        cbm_store_free_nodes(nodes, count);
        return result;
    }
    cbm_node_t node = {0};
    copy_node(&nodes[sel], &node);
    cbm_store_free_nodes(nodes, count);
    char *result = snippet_response_for_node(srv, &node, match_method, include_neighbors, args);
    free_node_contents(&node);
    return result;
}

char *cbm_mcp_handle_get_code_snippet(cbm_mcp_server_t *srv, const char *args) {
    char *qn = cbm_mcp_get_string_arg(args, "qualified_name");
    char *project = cbm_mcp_get_project_arg(args);
    bool include_neighbors = cbm_mcp_get_bool_arg(args, "include_neighbors");

    if (!qn) {
        free(project);
        return cbm_mcp_text_result("qualified_name is required", true);
    }

    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    if (!store) {
        char *_err = cbm_mcp_build_project_list_error(srv, "project not found or not indexed");
        char *_res = cbm_mcp_text_result(_err, true);
        free(_err);
        free(qn);
        free(project);
        return _res;
    }

    char *not_indexed = cbm_mcp_verify_project_indexed(store, project);
    if (not_indexed) {
        free(qn);
        free(project);
        return not_indexed;
    }

    /* Default to current project (same as all other tools) */
    const char *effective_project = project ? project : srv->current_project;

    /* Tier 1: Exact QN match */
    cbm_node_t node = {0};
    int rc = cbm_store_find_node_by_qn(store, effective_project, qn, &node);
    if (rc == CBM_STORE_OK) {
        char *result = snippet_response_for_node(srv, &node, NULL, include_neighbors, args);
        free_node_contents(&node);
        free(qn);
        free(project);
        return result;
    }

    /* Tier 1b: a bare base QN names every signature-qualified overload of it
     * (#2061). Finds nothing for QNs without a callable identity suffix. */
    cbm_node_t *tier_nodes = NULL;
    int tier_count = 0;
    cbm_store_find_nodes_by_qn_base(store, effective_project, qn, false, &tier_nodes, &tier_count);
    char *result =
        snippet_from_tier(srv, tier_nodes, tier_count, qn, "base", include_neighbors, args);

    /* Tier 2: Suffix match — handles partial QNs ("main.HandleRequest")
     * and short names ("ProcessOrder") via LIKE '%.X'. */
    if (!result) {
        tier_nodes = NULL;
        tier_count = 0;
        cbm_store_find_nodes_by_qn_suffix(store, effective_project, qn, &tier_nodes, &tier_count);
        result =
            snippet_from_tier(srv, tier_nodes, tier_count, qn, "suffix", include_neighbors, args);
    }

    /* Tier 2b: the partial/short form of Tier 1b ("Session.upload"). */
    if (!result) {
        tier_nodes = NULL;
        tier_count = 0;
        cbm_store_find_nodes_by_qn_base(store, effective_project, qn, true, &tier_nodes,
                                        &tier_count);
        result =
            snippet_from_tier(srv, tier_nodes, tier_count, qn, "suffix", include_neighbors, args);
    }

    /* Tier 3: the C-macro namespace. A macro's QN is `<module>.<NAME>#macro`
     * (CBM_MACRO_QN_SUFFIX), out of reach of '%.X'. Tried only when no
     * definition answered to the name above (tie rule), for a short name, a
     * partial QN, or the macro's plain QN. */
    if (!result) {
        char macro_qn[CBM_SZ_512];
        int macro_len = snprintf(macro_qn, sizeof(macro_qn), "%s" CBM_MACRO_QN_SUFFIX, qn);
        if (macro_len > 0 && (size_t)macro_len < sizeof(macro_qn)) {
            tier_nodes = NULL;
            tier_count = 0;
            cbm_store_find_nodes_by_qn_suffix(store, effective_project, macro_qn, &tier_nodes,
                                              &tier_count);
            result = snippet_from_tier(srv, tier_nodes, tier_count, qn, "suffix", include_neighbors,
                                       args);
        }
    }
    free(qn);
    free(project);
    if (result) {
        return result;
    }

    /* Nothing found — guide the caller toward search_graph */
    return cbm_mcp_text_result(
        "symbol not found. Use search_graph(name_pattern=\"...\") first to discover "
        "the exact qualified_name, then pass it to get_code_snippet.",
        true);
}
