/*
 * mcp_index_repository.c — MCP tool: index_repository.
 */
#include "mcp/mcp_private.h"

/* ── index_repository ─────────────────────────────────────────── */

static int cross_repo_project_key_compare(const void *left, const void *right) {
    const char *const *left_key = left;
    const char *const *right_key = right;
    return strcmp(*left_key, *right_key);
}

static unsigned char cross_repo_project_lock_fold(unsigned char ch) {
    return ch >= 'A' && ch <= 'Z' ? (unsigned char)(ch + ('a' - 'A')) : ch;
}

/* Match daemon/project_lock.rs: project lock keys fold only ASCII A-Z.
 * The raw strcmp tie-break gives qsort a total, input-order-independent order
 * while keeping the caller's original project spelling as the lease value. */
static int cross_repo_project_lock_key_compare_values(const char *left, const char *right) {
    const unsigned char *left_cursor = (const unsigned char *)left;
    const unsigned char *right_cursor = (const unsigned char *)right;
    while (*left_cursor && *right_cursor) {
        unsigned char left_folded = cross_repo_project_lock_fold(*left_cursor);
        unsigned char right_folded = cross_repo_project_lock_fold(*right_cursor);
        if (left_folded != right_folded) {
            return left_folded < right_folded ? -1 : 1;
        }
        left_cursor++;
        right_cursor++;
    }
    if (*left_cursor != *right_cursor) {
        return *left_cursor ? 1 : -1;
    }
    return strcmp(left, right);
}

static int cross_repo_project_lock_key_compare(const void *left, const void *right) {
    const char *const *left_key = left;
    const char *const *right_key = right;
    return cross_repo_project_lock_key_compare_values(*left_key, *right_key);
}

static bool cross_repo_project_lock_keys_equivalent(const char *left, const char *right) {
    const unsigned char *left_cursor = (const unsigned char *)left;
    const unsigned char *right_cursor = (const unsigned char *)right;
    while (*left_cursor && *right_cursor) {
        if (cross_repo_project_lock_fold(*left_cursor) !=
            cross_repo_project_lock_fold(*right_cursor)) {
            return false;
        }
        left_cursor++;
        right_cursor++;
    }
    return *left_cursor == *right_cursor;
}

/* Handle mode="cross-repo-intelligence" — extract to reduce complexity. */
static char *handle_cross_repo_mode(cbm_mcp_server_t *srv, const char *repo_path,
                                    const char *name_override, const char *args) {
    if (name_override && name_override[0] && !cbm_validate_project_name(name_override)) {
        return cbm_mcp_text_result("invalid project name", true);
    }
    char *project = name_override && name_override[0] ? cbm_mcp_heap_strdup(name_override)
                                                      : cbm_project_name_from_path(repo_path);
    if (!project) {
        return cbm_mcp_text_result("cannot derive project name", true);
    }

    yyjson_doc *jdoc = yyjson_read(args, strlen(args), 0);
    yyjson_val *jroot = jdoc ? yyjson_doc_get_root(jdoc) : NULL;
    yyjson_val *tp_arr = jroot ? yyjson_obj_get(jroot, "target_projects") : NULL;

    if (!tp_arr || !yyjson_is_arr(tp_arr) || yyjson_arr_size(tp_arr) == 0) {
        yyjson_doc_free(jdoc);
        free(project);
        return cbm_mcp_text_result(
            "{\"error\":\"target_projects is required for cross-repo-intelligence mode. "
            "Use [\\\"*\\\"] for all projects. Run list_projects to see available.\"}",
            true);
    }

    size_t target_count = yyjson_arr_size(tp_arr);
    if (target_count > MCP_MAX_CROSS_REPO_TARGETS) {
        yyjson_doc_free(jdoc);
        free(project);
        return cbm_mcp_text_result("too many cross-repo target projects", true);
    }
    int tp_count = (int)target_count;
    const char **targets = malloc((size_t)tp_count * sizeof(*targets));
    const char **lease_keys = malloc(((size_t)tp_count + 1U) * sizeof(*lease_keys));
    if (!targets || !lease_keys) {
        free(targets);
        free(lease_keys);
        yyjson_doc_free(jdoc);
        free(project);
        return cbm_mcp_text_result("failed to allocate cross-repo project leases", true);
    }
    size_t idx;
    size_t max;
    yyjson_val *val;
    int ti = 0;
    bool all_projects = false;
    bool invalid_target = false;
    yyjson_arr_foreach(tp_arr, idx, max, val) {
        const char *target = yyjson_is_str(val) ? yyjson_get_str(val) : NULL;
        if (!target || !target[0] || strlen(target) >= CBM_SZ_256 ||
            (strcmp(target, "*") != 0 && !cbm_validate_project_name(target))) {
            invalid_target = true;
            break;
        }
        targets[ti++] = target;
        all_projects = all_projects || strcmp(target, "*") == 0;
    }
    if (invalid_target || ti != tp_count) {
        free(targets);
        free(lease_keys);
        yyjson_doc_free(jdoc);
        free(project);
        return cbm_mcp_text_result("target_projects must contain valid project names or '*'", true);
    }
    if (all_projects && tp_count != 1) {
        free(targets);
        free(lease_keys);
        yyjson_doc_free(jdoc);
        free(project);
        return cbm_mcp_text_result("target_projects wildcard '*' must be the only entry", true);
    }
    if (!all_projects) {
        qsort(targets, (size_t)tp_count, sizeof(*targets), cross_repo_project_key_compare);
        int unique_count = 0;
        for (int i = 0; i < tp_count; i++) {
            if (unique_count == 0 || strcmp(targets[i], targets[unique_count - 1]) != 0) {
                targets[unique_count++] = targets[i];
            }
        }
        tp_count = unique_count;
    }

    int lease_count = 0;
    if (all_projects) {
        lease_keys[lease_count++] = "*";
    } else {
        lease_keys[lease_count++] = project;
        for (int i = 0; i < tp_count; i++) {
            lease_keys[lease_count++] = targets[i];
        }
        qsort(lease_keys, (size_t)lease_count, sizeof(*lease_keys),
              cross_repo_project_lock_key_compare);
        int unique_count = 0;
        for (int i = 0; i < lease_count; i++) {
            if (unique_count == 0 || !cross_repo_project_lock_keys_equivalent(
                                         lease_keys[i], lease_keys[unique_count - 1])) {
                lease_keys[unique_count++] = lease_keys[i];
            }
        }
        lease_count = unique_count;
    }

    int held_count = 0;
    while (held_count < lease_count &&
           cbm_mcp_project_mutation_begin(srv, lease_keys[held_count])) {
        held_count++;
    }
    bool cancelled =
        atomic_load_explicit(&srv->pipeline_cancel_requested, memory_order_acquire) != 0;
    if (held_count != lease_count || cancelled) {
        while (held_count > 0) {
            held_count--;
            cbm_mcp_project_mutation_end(srv, lease_keys[held_count]);
        }
        free(targets);
        free(lease_keys);
        yyjson_doc_free(jdoc);
        free(project);
        return cbm_mcp_text_result("cross-repo operation cancelled or blocked by active indexing",
                                   true);
    }

    cbm_cross_repo_result_t result = cbm_cross_repo_match_cancellable(
        project, targets, tp_count, &srv->pipeline_cancel_requested);
    while (held_count > 0) {
        held_count--;
        cbm_mcp_project_mutation_end(srv, lease_keys[held_count]);
    }
    free(targets);
    free(lease_keys);
    yyjson_doc_free(jdoc);

    if (result.no_targets || result.failed) {
        cbm_cross_repo_result_free(&result);
        free(project);
        return cbm_mcp_text_result(
            result.no_targets
                ? "cross-repo-intelligence resolved zero target projects: no indexed project "
                  "other than the source matched target_projects. Index the other service first "
                  "(run list_projects to see what is indexed); existing cross-repo edges were "
                  "left unchanged."
                : "cross-repo source or target project is missing, invalid, or not indexed",
            true);
    }

    int total = result.http_edges + result.async_edges + result.channel_edges + result.grpc_edges +
                result.graphql_edges + result.trpc_edges;
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "status", result.cancelled ? "cancelled" : "success");
    yyjson_mut_obj_add_str(doc, root, "mode", "cross-repo-intelligence");
    yyjson_mut_obj_add_strcpy(doc, root, "project", project);
    if (result.cancelled) {
        yyjson_mut_obj_add_bool(doc, root, "partial_results", result.partial_results);
        yyjson_mut_obj_add_str(
            doc, root, "message",
            result.partial_results
                ? "cross-repo operation cancelled with partial results; completed database "
                  "writes were retained"
                : "cross-repo operation cancelled before database writes");
    }
    yyjson_mut_obj_add_int(doc, root, "projects_scanned", result.projects_scanned);
    yyjson_mut_obj_add_int(doc, root, "cross_http_calls", result.http_edges);
    yyjson_mut_obj_add_int(doc, root, "cross_async_calls", result.async_edges);
    yyjson_mut_obj_add_int(doc, root, "cross_channel", result.channel_edges);
    yyjson_mut_obj_add_int(doc, root, "cross_grpc_calls", result.grpc_edges);
    yyjson_mut_obj_add_int(doc, root, "cross_graphql_calls", result.graphql_edges);
    yyjson_mut_obj_add_int(doc, root, "cross_trpc_calls", result.trpc_edges);
    yyjson_mut_obj_add_int(doc, root, "total_cross_edges", total);
    yyjson_mut_obj_add_real(doc, root, "elapsed_ms", result.elapsed_ms);
    /* ["*"] skips stores it cannot link (#2133); name them so a partial fleet
     * is visible instead of silently smaller. Only emitted when non-empty. */
    if (result.skipped_count > 0) {
        yyjson_mut_val *skipped = yyjson_mut_arr(doc);
        for (int i = 0; i < result.skipped_count; i++) {
            yyjson_mut_val *item = yyjson_mut_obj(doc);
            yyjson_mut_obj_add_strcpy(doc, item, "name", result.skipped_projects[i].project);
            yyjson_mut_obj_add_str(doc, item, "reason", result.skipped_projects[i].reason);
            yyjson_mut_obj_add_str(doc, item, "hint",
                                   strcmp(result.skipped_projects[i].reason, "root_missing") == 0
                                       ? "its folder is gone; remove the index with delete_project"
                                       : "reindex this project");
            yyjson_mut_arr_append(skipped, item);
        }
        yyjson_mut_obj_add_val(doc, root, "skipped_projects", skipped);
    }

    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    cbm_cross_repo_result_free(&result);
    free(project);
    char *out = cbm_mcp_text_result(json, result.cancelled);
    free(json);
    return out;
}

/* Bootstrap from artifact if no local DB exists for this project. */
static void try_artifact_bootstrap(const char *project_name, const char *repo_path) {
    char db_buf[CBM_SZ_1K];
    cbm_mcp_project_db_path(project_name, db_buf, sizeof(db_buf));
    if (cbm_file_size(db_buf) < 0 && cbm_artifact_exists(repo_path)) {
        cbm_log_info("index.artifact_bootstrap", "project", project_name);
        /* An imported artifact is trusted for graph CONTENT as-is — nothing
         * verifies that its nodes/edges describe the code they claim to. What
         * has been limiting the blast radius is mechanical, not a check: every
         * imported row carries the EXPORTER's mtime, so the first incremental
         * run re-parses ~everything and auto-scrubs a poisoned artifact at a
         * clone time the producer cannot predict. That exposure is transient
         * and self-healing.
         *
         * cbm_artifact_reconcile_hashes deliberately trades part of that away
         * for the speed the artifact is supposed to deliver (#885): rows it
         * restamps are no longer re-parsed, so poisoned nodes for those files
         * persist until the file changes — a DURABLE exposure gated on a
         * producer-written marker. It stays acceptable only because the marker
         * alone never suffices: each restamped row must additionally be proven
         * unchanged by the LOCAL git against a commit present in this clone.
         * Read the trade-off note in artifact.h before widening it.
         *
         * Best-effort: a -1 return leaves every row foreign and falls back to
         * today's behavior, so a failure here can never fail the import. */
        if (cbm_artifact_import(repo_path, db_buf) == 0) {
            (void)cbm_artifact_reconcile_hashes(repo_path, db_buf, project_name);
        }
    }
}

/* Cap on excluded dir paths listed in the response — keep it compact on large
 * repos (node_modules / vendor / etc. can produce many skip points). The full
 * count is still reported via "count" + "truncated". */
enum { INDEX_EXCLUDED_DIR_CAP = 5 }; /* examples only — see INDEX_SKIPPED_FILE_CAP note */

/* Attach a compact summary of directory subtrees skipped during discovery (#411).
 * Shape: "excluded": {"dirs": [up to 25 rel-paths], "count": <total>, "truncated": <bool>}.
 * No-op when nothing was excluded. excluded_dirs[] is borrowed (copied into doc). */
static void add_excluded_summary(yyjson_mut_doc *doc, yyjson_mut_val *root, char **excluded_dirs,
                                 int excluded_count) {
    if (!excluded_dirs || excluded_count <= 0) {
        return;
    }
    yyjson_mut_val *excluded = yyjson_mut_obj(doc);
    yyjson_mut_val *dirs = yyjson_mut_arr(doc);
    int shown = excluded_count < INDEX_EXCLUDED_DIR_CAP ? excluded_count : INDEX_EXCLUDED_DIR_CAP;
    for (int i = 0; i < shown; i++) {
        if (excluded_dirs[i]) {
            yyjson_mut_arr_add_strcpy(doc, dirs, excluded_dirs[i]);
        }
    }
    yyjson_mut_obj_add_val(doc, excluded, "dirs", dirs);
    yyjson_mut_obj_add_int(doc, excluded, "count", excluded_count);
    yyjson_mut_obj_add_bool(doc, excluded, "truncated", excluded_count > INDEX_EXCLUDED_DIR_CAP);
    yyjson_mut_obj_add_val(doc, root, "excluded", excluded);
}

/* Cap on per-file skips embedded in the JSON response — keep it compact on
 * large repos. The FULL, uncapped list always goes to the per-run logfile;
 * the JSON carries "count" + "truncated" so nothing is silently hidden. */
/* In-response coverage lists are EXAMPLES, not the record: the full uncapped
 * lists live in the per-run logfile (path in the same response) and are
 * queryable via index_status (scope_limit) / query_graph(graph="missed").
 * Five examples orient the agent; anything more duplicates the logfile into
 * every index response (53 KB observed on a large repo). */
enum { INDEX_SKIPPED_FILE_CAP = 5 };

/* Attach the by-design ignored-FILES summary (#963 "purposely not indexed").
 * Individual files dropped by ignore rules — deliberate, not failures; whole
 * excluded subtrees are reported separately via "excluded". Always emits
 * "not_indexed_files_count" (the uncapped total); the list itself is capped
 * like skipped[] and marked truncated when discovery hit its storage cap. */
static void add_not_indexed_files_summary(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                          cbm_pipeline_t *p) {
    cbm_ignored_file_t *ignored = NULL;
    int stored = 0;
    int total = 0;
    cbm_pipeline_get_ignored(p, &ignored, &stored, &total);
    yyjson_mut_obj_add_int(doc, root, "not_indexed_files_count", total);
    if (!ignored || stored <= 0) {
        return;
    }
    yyjson_mut_val *ni = yyjson_mut_obj(doc);
    yyjson_mut_val *files = yyjson_mut_arr(doc);
    int shown = stored < INDEX_SKIPPED_FILE_CAP ? stored : INDEX_SKIPPED_FILE_CAP;
    for (int i = 0; i < shown; i++) {
        yyjson_mut_val *fe = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_strcpy(doc, fe, "path", ignored[i].rel_path ? ignored[i].rel_path : "");
        yyjson_mut_obj_add_strcpy(doc, fe, "reason", ignored[i].reason ? ignored[i].reason : "");
        yyjson_mut_arr_add_val(files, fe);
    }
    yyjson_mut_obj_add_val(doc, ni, "files", files);
    yyjson_mut_obj_add_int(doc, ni, "count", total);
    yyjson_mut_obj_add_bool(doc, ni, "truncated", total > shown);
    yyjson_mut_obj_add_str(doc, ni, "note",
                           "Excluded by design (gitignore/.cbmignore/skip-lists); examples only — "
                           "full list in 'logfile'.");
    yyjson_mut_obj_add_val(doc, root, "not_indexed_files", ni);
}

/* True when a recorded per-file entry is the parse-partial coverage signal
 * (#963) rather than a genuine skip. Kept out of skipped[]/skipped_count so
 * the "skipped" contract (file NOT indexed) stays exact. */
static bool is_parse_partial(const cbm_file_error_t *e) {
    return e->phase && strcmp(e->phase, "parse_partial") == 0;
}

/* The same, for the whole-file variant: one range covers 80% or more of the
 * file, so listing the lines is useless advice. Also indexed, also not a skip. */
static bool is_parse_unusable(const cbm_file_error_t *e) {
    return e->phase && strcmp(e->phase, "parse_unusable") == 0;
}

/* All coverage phases mean the file WAS indexed, so they must stay out
 * of skipped[] — a reader who sees a file there believes it is absent from the
 * graph entirely. */
static bool is_indexed_coverage(const cbm_file_error_t *e) {
    return is_parse_partial(e) || is_parse_unusable(e) ||
           (e->phase && strcmp(e->phase, "unresolved_calls") == 0);
}

/* Attach a summary of per-file skips (Stage 2 / Track B). Always emits a
 * top-level "skipped_count" (0 on clean runs) so consumers can rely on it.
 * When there are skips, also emits:
 *   "skipped": {"files":[{path,reason,phase}..(<=50)], "count":N, "truncated":bool}
 * and, if a per-run logfile was written, "logfile": "<path>".
 * The run status stays "indexed" — a skipped file is the expected handled
 * outcome, not a failure. errs[] is borrowed (copied into doc) and may contain
 * parse_partial, parse_unusable, and unresolved_calls entries. These describe
 * indexed files and are counted separately from skips. */
static void add_skipped_summary(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                const cbm_file_error_t *errs, int count, const char *logfile) {
    int skips = 0;
    int unresolved = 0;
    for (int i = 0; i < count; i++) {
        unresolved += errs[i].phase && strcmp(errs[i].phase, "unresolved_calls") == 0;
        if (!is_indexed_coverage(&errs[i])) {
            skips++;
        }
    }
    yyjson_mut_obj_add_int(doc, root, "skipped_count", skips);
    yyjson_mut_obj_add_int(doc, root, "unresolved_calls_count", unresolved);
    if (logfile && logfile[0]) {
        yyjson_mut_obj_add_strcpy(doc, root, "logfile", logfile);
    }
    if (!errs || skips <= 0) {
        return;
    }
    yyjson_mut_val *skipped = yyjson_mut_obj(doc);
    yyjson_mut_val *files = yyjson_mut_arr(doc);
    int shown = 0;
    for (int i = 0; i < count && shown < INDEX_SKIPPED_FILE_CAP; i++) {
        if (is_indexed_coverage(&errs[i])) {
            continue;
        }
        yyjson_mut_val *fe = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_strcpy(doc, fe, "path", errs[i].path ? errs[i].path : "");
        yyjson_mut_obj_add_strcpy(doc, fe, "reason", errs[i].reason ? errs[i].reason : "");
        yyjson_mut_obj_add_strcpy(doc, fe, "phase", errs[i].phase ? errs[i].phase : "");
        yyjson_mut_arr_add_val(files, fe);
        shown++;
    }
    yyjson_mut_obj_add_val(doc, skipped, "files", files);
    yyjson_mut_obj_add_int(doc, skipped, "count", skips);
    yyjson_mut_obj_add_bool(doc, skipped, "truncated", skips > INDEX_SKIPPED_FILE_CAP);
    yyjson_mut_obj_add_val(doc, root, "skipped", skipped);
}

/* Attach the best-effort parse-coverage summary (#963). Always emits a
 * top-level "parse_partial_count" (0 on clean runs). When files were flagged:
 *   "parse_partial": {"files":[{path,error_ranges}..(<=50)], "count":N,
 *                     "truncated":bool, "note":"..."}
 * These files WERE indexed — constructs inside the listed 1-based line ranges
 * are missing from the graph because tree-sitter could not parse them. The
 * note spells out the best-effort framing: absence from this list is NOT a
 * completeness guarantee. */
static void add_parse_partial_summary(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                      const cbm_file_error_t *errs, int count) {
    int partials = 0;
    for (int i = 0; i < count; i++) {
        if (is_parse_partial(&errs[i])) {
            partials++;
        }
    }
    yyjson_mut_obj_add_int(doc, root, "parse_partial_count", partials);
    if (!errs || partials <= 0) {
        return;
    }
    yyjson_mut_val *pp = yyjson_mut_obj(doc);
    yyjson_mut_val *files = yyjson_mut_arr(doc);
    int shown = 0;
    for (int i = 0; i < count && shown < INDEX_SKIPPED_FILE_CAP; i++) {
        if (!is_parse_partial(&errs[i])) {
            continue;
        }
        yyjson_mut_val *fe = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_strcpy(doc, fe, "path", errs[i].path ? errs[i].path : "");
        yyjson_mut_obj_add_strcpy(doc, fe, "error_ranges", errs[i].reason ? errs[i].reason : "");
        yyjson_mut_arr_add_val(files, fe);
        shown++;
    }
    yyjson_mut_obj_add_val(doc, pp, "files", files);
    yyjson_mut_obj_add_int(doc, pp, "count", partials);
    yyjson_mut_obj_add_bool(doc, pp, "truncated", partials > INDEX_SKIPPED_FILE_CAP);
    yyjson_mut_obj_add_str(doc, pp, "note",
                           "Indexed, but constructs in these line ranges may be missing (best-"
                           "effort signal); examples only — full list via index_status or "
                           "'logfile'.");
    yyjson_mut_obj_add_val(doc, root, "parse_partial", pp);
}

/* Attach the whole-file half of the coverage summary. Always emits a top-level
 * "parse_unusable_count" (0 on clean runs) so the CI coverage gate can read it
 * without parsing anything else. When files were flagged:
 *   "parse_unusable": {"files":[{path,range_end,whole_file}..(<=50)], "count":N,
 *                      "truncated":bool, "note":"..."}
 *
 * These files WERE indexed, exactly like parse_partial ones. The difference is
 * that their range covers 80% or more of the file, so the range is not worth
 * printing — "range_end" gives the last line the range names and "whole_file"
 * says plainly that reading the ranges is the same as reading the file. */
static void add_parse_unusable_summary(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                       const cbm_file_error_t *errs, int count) {
    int unusable = 0;
    for (int i = 0; i < count; i++) {
        if (is_parse_unusable(&errs[i])) {
            unusable++;
        }
    }
    yyjson_mut_obj_add_int(doc, root, "parse_unusable_count", unusable);
    if (!errs || unusable <= 0) {
        return;
    }
    yyjson_mut_val *pu = yyjson_mut_obj(doc);
    yyjson_mut_val *files = yyjson_mut_arr(doc);
    int shown = 0;
    for (int i = 0; i < count && shown < INDEX_SKIPPED_FILE_CAP; i++) {
        if (!is_parse_unusable(&errs[i])) {
            continue;
        }
        yyjson_mut_val *fe = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_strcpy(doc, fe, "path", errs[i].path ? errs[i].path : "");
        yyjson_mut_obj_add_bool(doc, fe, "whole_file", true);
        /* The end of the range, not the length of the file. A grammar can end
         * an error node past the last line, so this number can be larger than
         * the file. See range_end_is_not_file_length. */
        const char *dash = errs[i].reason ? strchr(errs[i].reason, '-') : NULL;
        yyjson_mut_obj_add_int(doc, fe, "range_end", dash ? atoi(dash + 1) : 0);
        yyjson_mut_arr_add_val(files, fe);
        shown++;
    }
    yyjson_mut_obj_add_val(doc, pu, "files", files);
    yyjson_mut_obj_add_int(doc, pu, "count", unusable);
    yyjson_mut_obj_add_bool(doc, pu, "truncated", unusable > INDEX_SKIPPED_FILE_CAP);
    yyjson_mut_obj_add_str(doc, pu, "note",
                           "Indexed, but the parse failed across nearly the whole file, so line "
                           "ranges are not useful here — read the source directly.");
    yyjson_mut_obj_add_val(doc, root, "parse_unusable", pu);
}

/* The pipeline persists the complete current coverage set before this
 * response is built. Prefer that set over the per-run errors so incremental
 * runs that do not revisit a flagged file, and artifact bootstraps, do not
 * make existing gaps appear to have vanished. By-design exclusions have
 * their own response surface and are not failures. */
static bool add_persisted_failure_summaries(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                            cbm_store_t *store, const char *project,
                                            const char *logfile) {
    cbm_coverage_row_t *rows = NULL;
    int row_count = 0;
    if (cbm_store_coverage_get(store, project, &rows, &row_count) != CBM_STORE_OK) {
        return false;
    }

    int failure_count = 0;
    for (int i = 0; i < row_count; i++) {
        const char *kind = rows[i].kind ? rows[i].kind : "";
        if (strcmp(kind, "not_indexed_dir") != 0 && strcmp(kind, "not_indexed_file") != 0) {
            failure_count++;
        }
    }

    cbm_file_error_t *failures =
        failure_count > 0 ? calloc((size_t)failure_count, sizeof(*failures)) : NULL;
    if (failure_count > 0 && !failures) {
        cbm_store_free_coverage(rows, row_count);
        return false;
    }

    int n = 0;
    for (int i = 0; i < row_count; i++) {
        const char *kind = rows[i].kind ? rows[i].kind : "";
        if (strcmp(kind, "not_indexed_dir") == 0 || strcmp(kind, "not_indexed_file") == 0) {
            continue;
        }
        failures[n].path = (char *)rows[i].rel_path;
        failures[n].reason = (char *)rows[i].detail;
        failures[n].phase = (char *)rows[i].kind;
        n++;
    }

    add_skipped_summary(doc, root, failures, failure_count, logfile);
    add_parse_partial_summary(doc, root, failures, failure_count);
    add_parse_unusable_summary(doc, root, failures, failure_count);
    free(failures);
    cbm_store_free_coverage(rows, row_count);
    return true;
}

/* Write the FULL (uncapped) skip list to a per-run logfile — ONLY when >=1 file
 * was skipped (no logfile on a clean run). Location:
 *   $CBM_INDEX_LOG (override) else <cache_dir>/logs/<project>-<epoch>.log
 * Returns true and fills out_path on success. */
static bool write_skip_logfile(const char *project, const cbm_file_error_t *errs, int count,
                               char *out_path, size_t out_sz) {
    if (!errs || count <= 0) {
        return false;
    }
    char path[CBM_SZ_1K];
    const char *override = getenv("CBM_INDEX_LOG");
    if (override && override[0]) {
        /* An override that does not fit is cut off into another file's name,
         * and "wb" would create or truncate that file: no logfile then. */
        int written = snprintf(path, sizeof(path), "%s", override);
        if (written <= 0 || (size_t)written >= sizeof(path)) {
            cbm_log_warn("index.logfile_path_too_long", "source", "CBM_INDEX_LOG");
            return false;
        }
    } else {
        const char *cdir = cbm_resolve_cache_dir();
        if (!cdir) {
            return false;
        }
        char logdir[CBM_SZ_1K];
        snprintf(logdir, sizeof(logdir), "%s/logs", cdir);
        cbm_mkdir_p_ex(logdir, 0755, CBM_MKDIR_FOLLOW_OWNED);
        snprintf(path, sizeof(path), "%s/%s-%lld.log", logdir, project ? project : "index",
                 (long long)time(NULL));
    }
    FILE *f = cbm_fopen(path, "wb");
    if (!f) {
        cbm_log_warn("index.logfile_open_fail", "path", path);
        return false;
    }
    int partials = 0;
    for (int i = 0; i < count; i++) {
        if (is_parse_partial(&errs[i])) {
            partials++;
        }
    }
    (void)fprintf(f, "# Mori index coverage report\n");
    (void)fprintf(f, "# project=%s skipped=%d parse_partial=%d\n", project ? project : "",
                  count - partials, partials);
    (void)fprintf(f, "# columns: phase\treason\tpath\n");
    for (int i = 0; i < count; i++) {
        (void)fprintf(f, "%s\t%s\t%s\n", errs[i].phase ? errs[i].phase : "",
                      errs[i].reason ? errs[i].reason : "", errs[i].path ? errs[i].path : "");
    }
    (void)fclose(f);
    if (out_path && out_sz) {
        snprintf(out_path, out_sz, "%s", path);
    }
    return true;
}

/* Build the success portion of the index_repository response.
 * Returns true when status should be "degraded" (#334 plausibility gate). */
static bool build_index_success_response(cbm_mcp_server_t *srv, yyjson_mut_doc *doc,
                                         yyjson_mut_val *root, const char *project_name,
                                         const char *repo_path, bool persistence, cbm_pipeline_t *p,
                                         char **excluded_dirs, int excluded_count,
                                         const cbm_file_error_t *file_errors, int file_error_count,
                                         const char *logfile) {
    add_excluded_summary(doc, root, excluded_dirs, excluded_count);
    add_not_indexed_files_summary(doc, root, p);

    int exp_nodes = -1;
    int exp_edges = -1;
    cbm_pipeline_get_committed_counts(p, &exp_nodes, &exp_edges);

    const double ratio = cbm_dump_verify_min_ratio();
    const int min_floor = CBM_DUMP_VERIFY_MIN_FLOOR;

    cbm_store_t *store = cbm_mcp_resolve_store(srv, project_name);
    if (!store || !add_persisted_failure_summaries(doc, root, store, project_name, logfile)) {
        add_skipped_summary(doc, root, file_errors, file_error_count, logfile);
        add_parse_partial_summary(doc, root, file_errors, file_error_count);
        add_parse_unusable_summary(doc, root, file_errors, file_error_count);
    }
    /* Denominator for quality gates. parse_partial_count on its own cannot
     * say whether sixty flagged files are a rounding error or half the
     * repository; file_hashes holds exactly one row per indexed file. */
    if (store) {
        cbm_file_hash_t *hashes = NULL;
        int hash_count = 0;
        if (cbm_store_get_file_hashes(store, project_name, &hashes, &hash_count) == CBM_STORE_OK) {
            yyjson_mut_obj_add_int(doc, root, "files_indexed", hash_count);
            /* The share, stated outright. A gate that only passes or fails
             * cannot tell anyone HOW partial the parse was, and "the graph is
             * fresh, but 6.2% of files parsed partially" is a usable hint
             * where a bare verdict is not. Tenths of a percent are derived by
             * integer division so the number never depends on rounding. */
            yyjson_mut_val *partial_val = yyjson_mut_obj_get(root, "parse_partial_count");
            if (partial_val && hash_count > 0) {
                int partial = yyjson_mut_get_int(partial_val);
                long tenths = (long)partial * 1000 / hash_count;
                yyjson_mut_obj_add_real(doc, root, "parse_partial_pct", (double)tenths / 10.0);
            }
            cbm_store_free_file_hashes(hashes, hash_count);
        }
        if (cbm_store_inputs_moved(store, project_name)) {
            yyjson_mut_obj_add_str(doc, root, "changed_during_run",
                                   "Files or commits changed while this run was reading. A watched "
                                   "project is indexed again soon; otherwise run "
                                   "index_repository again.");
        }
    }
    int nodes = 0;
    int edges = 0;
    bool degraded = false;

    if (!store) {
        degraded = true;
    } else {
        nodes = cbm_store_count_nodes(store, project_name);
        edges = cbm_store_count_edges(store, project_name);
        if (nodes < 0) {
            degraded = true;
            nodes = 0;
            edges = edges >= 0 ? edges : 0;
        } else if (cbm_dump_verify_is_degraded(exp_nodes, nodes, ratio, min_floor)) {
            (void)cbm_store_checkpoint(store);
            int nodes2 = cbm_store_count_nodes(store, project_name);
            int edges2 = cbm_store_count_edges(store, project_name);
            if (nodes2 >= 0) {
                nodes = nodes2;
            }
            if (edges2 >= 0) {
                edges = edges2;
            }
            degraded = cbm_dump_verify_is_degraded(exp_nodes, nodes, ratio, min_floor);
        }
    }

    yyjson_mut_obj_add_int(doc, root, "nodes", nodes);
    yyjson_mut_obj_add_int(doc, root, "edges", edges);
    if (exp_nodes >= 0) {
        yyjson_mut_obj_add_int(doc, root, "expected_nodes", exp_nodes);
        yyjson_mut_obj_add_int(doc, root, "expected_edges", exp_edges);
    }

    if (degraded) {
        if (!store) {
            yyjson_mut_obj_add_str(doc, root, "hint",
                                   "Index database failed integrity check and was removed. "
                                   "Re-run index_repository(repo_path=...) to rebuild.");
            cbm_log_warn("dump.verify", "reason", "store_missing", "expected_nodes",
                         exp_nodes >= 0 ? "set" : "unknown");
        } else {
            char exp_buf[MCP_FIELD_SIZE];
            char got_buf[MCP_FIELD_SIZE];
            snprintf(exp_buf, sizeof(exp_buf), "%d", exp_nodes);
            snprintf(got_buf, sizeof(got_buf), "%d", nodes);
            yyjson_mut_obj_add_str(
                doc, root, "hint",
                "Persisted far fewer nodes than indexed — likely durability loss from a "
                "hard-killed sibling process. Re-run index_repository(repo_path=...) to rebuild.");
            cbm_log_warn("dump.verify", "expected_nodes", exp_buf, "persisted_nodes", got_buf);
        }
    }

    bool adr_exists = cbm_mcp_project_has_adr(store, project_name, repo_path);
    yyjson_mut_obj_add_bool(doc, root, "adr_present", adr_exists);
    if (!adr_exists && !degraded) {
        yyjson_mut_obj_add_str(
            doc, root, "adr_hint",
            "Project indexed. Consider creating an Architecture Decision Record: "
            "explore the codebase with get_architecture(aspects=['all']), then use "
            "manage_adr(mode='update') to persist architectural insights across sessions.");
    }

    bool has_artifact = cbm_artifact_exists(repo_path);
    yyjson_mut_obj_add_bool(doc, root, "artifact_present", has_artifact);
    if (persistence && has_artifact) {
        yyjson_mut_obj_add_str(doc, root, "artifact_hint",
                               "Persistent artifact written to .codebase-memory/graph.db.zst. "
                               "Commit this file to share the index with teammates.");
    }

    return degraded;
}

static bool project_db_is_servable(const char *project, const char *db_path);

/* The heap strings that name the project of an internal worker request
 * (repo_path and name from cbm_mcp_get_string_arg, the project name derived from
 * them). One release point for every helper that reads them; free(NULL) is a
 * no-op, so any of them may be NULL. */
static void index_request_names_free(char *repo_path, char *name_override, char *project_name) {
    free(repo_path);
    free(name_override);
    free(project_name);
}

/* Serialize a worker JSON document and release the heap strings it borrowed.
 * Extra arguments may be NULL. */
static char *index_worker_json_result(yyjson_mut_doc *doc, char *repo_path, char *name_override,
                                      char *project_name) {
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    index_request_names_free(repo_path, name_override, project_name);
    char *result = cbm_mcp_text_result(json, true);
    free(json);
    return result;
}

/* Build the response for a worker that crashed/hung/failed without producing a
 * result. The crash is already contained (this process survived); we report it
 * rather than dying. Precise skip-and-continue (quarantine the culprit, index the
 * rest) is layered on in the probe stage. */
static char *build_worker_failure_response(const char *args, cbm_proc_outcome_t outcome) {
    char *repo_path = cbm_mcp_get_string_arg(args, "repo_path");
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "status", "error");
    yyjson_mut_obj_add_str(doc, root, "outcome", cbm_proc_outcome_str(outcome));
    const char *hint = NULL;
    if (outcome == CBM_PROC_SPAWN_FAILED) {
        hint = "Indexing worker could not be started. Supervision is mandatory in a CBM "
               "host, so no in-process fallback was attempted.";
    } else if (outcome == CBM_PROC_HANG) {
        hint = "Indexing worker timed out (a file made no progress). The worker was "
               "terminated and the server survived. Re-run to retry.";
    } else if (outcome == CBM_PROC_CRASH) {
        hint = "Indexing worker crashed on a file. The crash was contained (the server "
               "survived). Re-run to retry; a future release isolates the culprit file.";
    } else if (outcome == CBM_PROC_CLEAN) {
        hint = "Indexing worker exited without a valid response. No in-process fallback "
               "was attempted.";
    } else {
        hint = "Indexing worker did not complete successfully. The failure was contained "
               "and no in-process fallback was attempted.";
    }
    yyjson_mut_obj_add_str(doc, root, "hint", hint);
    if (repo_path) {
        yyjson_mut_obj_add_strcpy(doc, root, "repo_path", repo_path);
    }
    return index_worker_json_result(doc, repo_path, NULL, NULL);
}

static char *build_worker_unsafe_terminal_response(const char *args, cbm_proc_outcome_t outcome,
                                                   bool cancellation_requested) {
    char *repo_path = cbm_mcp_get_string_arg(args, "repo_path");
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "status", "error");
    yyjson_mut_obj_add_str(doc, root, "outcome", cbm_proc_outcome_str(outcome));
    yyjson_mut_obj_add_str(
        doc, root, "hint",
        cancellation_requested
            ? "Indexing worker was cancelled. No in-process retry was "
              "started. " CBM_MCP_INDEX_ASYNC_HINT
            : "Indexing worker process-tree containment failed. No in-process retry was "
              "started; inspect daemon logs.");
    if (repo_path) {
        yyjson_mut_obj_add_strcpy(doc, root, "repo_path", repo_path);
    }
    return index_worker_json_result(doc, repo_path, NULL, NULL);
}

/* Whether the project named by internal worker args has a servable index now. */
static bool index_args_serving_index_servable(const char *args) {
    char *repo_path = cbm_mcp_get_string_arg(args, "repo_path");
    char *name_override = cbm_mcp_get_string_arg(args, "name");
    char *project_name = cbm_project_name_with_override(repo_path, name_override);
    bool servable = false;
    if (project_name) {
        char db_path[CBM_SZ_1K] = {0};
        cbm_mcp_project_db_path(project_name, db_path, sizeof(db_path));
        servable = project_db_is_servable(project_name, db_path);
    }
    index_request_names_free(repo_path, name_override, project_name);
    return servable;
}

void cbm_mcp_index_request_facts_begin(const char *args, cbm_mcp_index_request_facts_t *facts) {
    if (!facts) {
        return;
    }
    facts->serving_index_existed = index_args_serving_index_servable(args);
    facts->publication_committed = false;
}

void cbm_mcp_index_request_facts_record(cbm_mcp_index_request_facts_t *facts,
                                        const cbm_index_worker_result_t *worker_result) {
    if (facts && worker_result && worker_result->publication_committed) {
        facts->publication_committed = true;
    }
}

char *cbm_mcp_index_worker_resource_response(const char *args,
                                             const cbm_index_worker_result_t *worker_result,
                                             const cbm_mcp_index_request_facts_t *facts) {
    char *repo_path = cbm_mcp_get_string_arg(args, "repo_path");
    /* The publication fence makes a limit-stopped attempt and a publication by
     * that attempt mutually exclusive; an EARLIER attempt of the request may
     * still have published (it crashed after committing), and an index that
     * appeared during the request (artifact bootstrap) was not preserved. */
    bool serving_index_preserved =
        facts && facts->serving_index_existed && !facts->publication_committed &&
        !worker_result->publication_committed && index_args_serving_index_servable(args);

    const cbm_index_resource_violation_t *violation = &worker_result->resource_violation;
    const char *config_key = cbm_index_resource_config_key(violation->resource);
    char message[CBM_SZ_256];
    (void)snprintf(message, sizeof(message),
                   worker_result->resource_probe_failed
                       ? "Worker resource measurement failed for %s"
                       : "Index worker exceeded %s",
                   config_key);
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "status", "error");
    yyjson_mut_obj_add_str(doc, root, "code",
                           worker_result->resource_probe_failed ? "resource_probe_failed"
                                                                : "resource_limit_exceeded");
    yyjson_mut_obj_add_str(doc, root, "stage", "worker");
    yyjson_mut_obj_add_str(doc, root, "resource", cbm_index_resource_name(violation->resource));
    if (!worker_result->resource_probe_failed) {
        yyjson_mut_obj_add_uint(doc, root, "observed", violation->observed);
        yyjson_mut_obj_add_uint(doc, root, "limit", violation->limit);
        yyjson_mut_obj_add_str(doc, root, "unit", cbm_index_resource_unit(violation->resource));
    }
    yyjson_mut_obj_add_bool(doc, root, "retryable", true);
    yyjson_mut_obj_add_bool(doc, root, "serving_index_preserved", serving_index_preserved);
    yyjson_mut_obj_add_strcpy(doc, root, "message", message);
    if (repo_path) {
        yyjson_mut_obj_add_strcpy(doc, root, "repo_path", repo_path);
    }
    return index_worker_json_result(doc, repo_path, NULL, NULL);
}

/* Resolve a per-supervisor-run temp path <cache_dir>/logs/.supervisor-<pid><suffix>
 * (falls back to the CWD if the cache dir is unresolvable). Used for the crash-
 * attribution marker and the quarantine list during the recovery re-run. */
static void supervisor_tmp_path(char *out, size_t out_sz, const char *suffix) {
    const char *cdir = cbm_resolve_cache_dir();
    if (cdir && cdir[0]) {
        char logdir[CBM_SZ_1K];
        snprintf(logdir, sizeof(logdir), "%s/logs", cdir);
        cbm_mkdir_p_ex(logdir, 0755, CBM_MKDIR_FOLLOW_OWNED);
        snprintf(out, out_sz, "%s/.supervisor-%d%s", logdir, (int)getpid(), suffix);
    } else {
        snprintf(out, out_sz, ".supervisor-%d%s", (int)getpid(), suffix);
    }
}

/* Parse the worker's marker JOURNAL ("S <rel>" / "D <rel>" lines, one event
 * per line — see cbm_index_mark_start/done) into the crash/hang SUSPECT set:
 * files whose last event is an S with no closing D, i.e. the in-flight set
 * at kill time. Recovery runs are PARALLEL, so there are up to worker_count
 * suspects; a torn final line (no trailing newline) is discarded by design.
 * Returns a malloc'd array of malloc'd rel paths, OLDEST OPEN S FIRST (for a
 * hang, the oldest still-open file IS the stuck one). Caller frees via
 * supervisor_free_suspects. */
static char **supervisor_read_suspects(const char *path, int *out_n) {
    *out_n = 0;
    FILE *f = cbm_fopen(path, "rb");
    if (!f) {
        return NULL;
    }
    char **open_paths = NULL; /* open (S-without-D) files in first-S order */
    int open_n = 0;
    int open_cap = 0;
    char line[CBM_SZ_1K];
    while (fgets(line, sizeof(line), f)) {
        size_t len = strlen(line);
        if (len == 0 || line[len - 1] != '\n') {
            break; /* torn final line — discard and stop */
        }
        line[--len] = '\0';
        if (len > 0 && line[len - 1] == '\r') {
            line[--len] = '\0';
        }
        if (len < 3 || (line[0] != 'S' && line[0] != 'D') || line[1] != ' ') {
            continue;
        }
        const char *rel = line + 2;
        if (line[0] == 'S') {
            bool already = false;
            for (int i = 0; i < open_n && !already; i++) {
                already = strcmp(open_paths[i], rel) == 0;
            }
            if (already) {
                continue;
            }
            if (open_n == open_cap) {
                int ncap = open_cap ? open_cap * 2 : 16;
                char **np = (char **)realloc(open_paths, (size_t)ncap * sizeof(char *));
                if (!np) {
                    break;
                }
                open_paths = np;
                open_cap = ncap;
            }
            open_paths[open_n++] = cbm_strdup(rel);
        } else {
            for (int i = 0; i < open_n; i++) {
                if (strcmp(open_paths[i], rel) == 0) {
                    free(open_paths[i]);
                    memmove(&open_paths[i], &open_paths[i + 1],
                            (size_t)(open_n - i - 1) * sizeof(char *));
                    open_n--;
                    break;
                }
            }
        }
    }
    (void)fclose(f);
    if (open_n == 0) {
        free(open_paths);
        return NULL;
    }
    *out_n = open_n;
    return open_paths;
}

static void supervisor_free_suspects(char **s, int n) {
    if (!s) {
        return;
    }
    for (int i = 0; i < n; i++) {
        free(s[i]);
    }
    free(s);
}

static bool supervisor_suspect_contains(char **s, int n, const char *rel) {
    for (int i = 0; i < n; i++) {
        if (s[i] && strcmp(s[i], rel) == 0) {
            return true;
        }
    }
    return false;
}

/* Append one quarantine entry "rel\tphase\n" (phase = "crash"|"hang"|"error") to the
 * quarantine list. The worker's loader parses this back and reports the skip's
 * phase in skipped[]; a bare "rel" line is still tolerated there (defaults crash). */
static bool supervisor_append_quarantine(const char *path, const char *rel, const char *phase) {
    FILE *f = cbm_fopen(path, "ab");
    if (!f) {
        return false;
    }
    (void)fprintf(f, "%s\t%s\n", rel, phase);
    (void)fclose(f);
    return true;
}

cbm_mcp_supervised_result_disposition_t cbm_mcp_supervised_result_disposition(
    int spawn_result, const cbm_index_worker_result_t *worker_result) {
    if (spawn_result != 0 || !worker_result || worker_result->outcome == CBM_PROC_SPAWN_FAILED) {
        return CBM_MCP_SUPERVISED_RESULT_FALLBACK;
    }
    if (worker_result->cancellation_requested || !worker_result->tree_quiesced ||
        worker_result->supervision_failed) {
        return CBM_MCP_SUPERVISED_RESULT_UNSAFE_TERMINAL;
    }
    if (worker_result->resource_violation.resource != CBM_INDEX_RESOURCE_NONE) {
        return CBM_MCP_SUPERVISED_RESULT_RESOURCE_FAILURE;
    }
    if (worker_result->outcome == CBM_PROC_CLEAN) {
        return worker_result->response ? CBM_MCP_SUPERVISED_RESULT_SUCCESS
                                       : CBM_MCP_SUPERVISED_RESULT_FALLBACK;
    }
    return CBM_MCP_SUPERVISED_RESULT_CONTAINED_FAILURE;
}

bool cbm_mcp_index_policy_from_internal_args(const char *args, cbm_index_resource_policy_t *policy,
                                             char *error, size_t error_size) {
    yyjson_doc *doc = args ? yyjson_read(args, strlen(args), 0) : NULL;
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *encoded =
        root && yyjson_is_obj(root) ? yyjson_obj_get(root, "_cbm_index_policy") : NULL;
    if (!encoded || !yyjson_is_obj(encoded) ||
        yyjson_obj_size(encoded) != cbm_index_policy_key_count()) {
        yyjson_doc_free(doc);
        (void)snprintf(error, error_size, "missing or incomplete trusted worker policy");
        return false;
    }

    cbm_index_policy_init(policy);
    bool valid = true;
    for (size_t index = 0; valid && index < cbm_index_policy_key_count(); index++) {
        const char *key = cbm_index_policy_key_at(index);
        yyjson_val *value = yyjson_obj_get(encoded, key);
        valid = value && yyjson_is_str(value) &&
                cbm_index_policy_set(policy, key, yyjson_get_str(value), error, error_size);
    }
    yyjson_doc_free(doc);
    if (!valid && error && error_size > 0 && error[0] == '\0') {
        (void)snprintf(error, error_size, "invalid trusted worker policy");
    }
    return valid;
}

static bool load_index_policy(cbm_mcp_server_t *srv, const char *args,
                              cbm_index_resource_policy_t *policy, char *error, size_t error_size) {
    if (cbm_index_worker_active()) {
        return cbm_mcp_index_policy_from_internal_args(args, policy, error, error_size);
    }
    cbm_config_t *owned_config = NULL;
    cbm_config_t *config = srv ? srv->config : NULL;
    if (!config) {
        owned_config = cbm_config_open(cbm_resolve_cache_dir());
        config = owned_config;
    }
    bool loaded = cbm_config_load_index_policy(config, policy, error, error_size);
    cbm_config_close(owned_config);
    return loaded;
}

bool cbm_mcp_index_policy_add_to_args(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                      const cbm_index_resource_policy_t *policy) {
    yyjson_mut_val *encoded = yyjson_mut_obj(doc);
    bool valid = encoded != NULL;
    for (size_t index = 0; valid && index < cbm_index_policy_key_count(); index++) {
        const char *key = cbm_index_policy_key_at(index);
        char value[CBM_SZ_64];
        valid = cbm_index_policy_format(policy, key, value, sizeof(value)) &&
                yyjson_mut_obj_add_strcpy(doc, encoded, key, value);
    }
    return valid && yyjson_mut_obj_add_val(doc, root, "_cbm_index_policy", encoded);
}

bool cbm_mcp_index_doc_candidates_add_to_args(yyjson_mut_doc *doc, yyjson_mut_val *root,
                                              cbm_config_t *config) {
    bool enabled = false;
    return !cbm_config_get_bool_set(config, CBM_CONFIG_DOC_CANDIDATES, &enabled) ||
           yyjson_mut_obj_add_bool(doc, root, "doc_candidates", enabled);
}

/* Run index_repository in a supervised worker subprocess with skip-and-continue
 * (Stage 3c). Returns the response string (caller frees):
 *   - the worker's own response on a clean first run (the common path);
 *   - after a crash/hang, the response from a clean single-threaded RECOVERY run
 *     that quarantines the culprit file(s) — status="indexed" with them listed in
 *     skipped[] as phase="crash"/"hang"/"error", and the good files indexed;
 *   - a best-effort PARTIAL index (one final quarantine-only run) if the recovery
 *     loop cannot converge but at least one file was quarantined;
 *   - a contained-failure response only if even that cannot produce a clean run.
 * A physical CBM host never falls back to its in-process pipeline: an initial
 * start/protocol failure is returned as an explicit error response. */
/* How many times a failed index worker may be re-run before the server gives
 * up, as CBM_INDEX_MAX_RESTARTS sets it. Default 100. */
static int index_restart_cap(void) {
    enum { INDEX_RESTART_CAP_DEFAULT = 100 };
    long v = 0;
    if (!cbm_env_long("CBM_INDEX_MAX_RESTARTS", &v)) {
        /* Unset is the ordinary case and says nothing. A value that is set but
         * unreadable is a person's intent being dropped, so name it. */
        char raw[CBM_SZ_64] = {0};
        if (cbm_safe_getenv("CBM_INDEX_MAX_RESTARTS", raw, sizeof(raw), NULL) && raw[0]) {
            cbm_log_warn("index.restart_cap.ignored", "value", raw, "action", "using_default");
        }
        return INDEX_RESTART_CAP_DEFAULT;
    }
    /* Zero is a real answer meaning no restarts. The old reader kept the
     * default unless the number was above zero, so the one value somebody sets
     * to leave the worker alone did the opposite. */
    if (v < 0 || v > INT_MAX) {
        cbm_log_warn("index.restart_cap.out_of_range", "action", "using_default");
        return INDEX_RESTART_CAP_DEFAULT;
    }
    return (int)v;
}

int cbm_index_restart_cap_for_testing(void) {
    return index_restart_cap();
}

char *cbm_mcp_index_worker_no_response_failure(const char *args,
                                               const cbm_index_worker_result_t *worker_result) {
    const char *phase =
        worker_result && worker_result->last_phase[0] ? worker_result->last_phase : "unknown";
    const char *log =
        worker_result && worker_result->worker_log[0] ? worker_result->worker_log : "unavailable";
    /* Borrow repo_path from a parsed view and write into a stack buffer: no
     * raw heap strings to hand back (memory-core ratchet). */
    yyjson_doc *args_doc = args ? yyjson_read(args, strlen(args), 0) : NULL;
    const char *repo_path =
        yyjson_get_str(yyjson_obj_get(yyjson_doc_get_root(args_doc), "repo_path"));
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "status", "error");
    yyjson_mut_obj_add_str(doc, root, "outcome", cbm_proc_outcome_str(CBM_PROC_CLEAN));
    yyjson_mut_obj_add_str(doc, root, "reason", "no_response");
    yyjson_mut_obj_add_strcpy(doc, root, "last_phase", phase);
    yyjson_mut_obj_add_strcpy(doc, root, "worker_log", log);
    char hint[CBM_SZ_1K];
    (void)snprintf(hint, sizeof(hint),
                   "Indexing worker exited cleanly (exit 0) without writing a response; the "
                   "index was not published. Last phase reached: %s. Inspect the worker log: %s",
                   phase, log);
    yyjson_mut_obj_add_strcpy(doc, root, "hint", hint);
    if (repo_path) {
        yyjson_mut_obj_add_strcpy(doc, root, "repo_path", repo_path);
    }
    yyjson_doc_free(args_doc);
    char json[CBM_SZ_16K];
    bool written = cbm_mcp_yy_mut_normalize_output_text(doc, root, true) &&
                   yyjson_mut_write_buf(json, sizeof(json), doc, 0, NULL) > 0;
    yyjson_mut_doc_free(doc);
    /* The fields are bounded (hint 1 KiB, log 4 KiB, phase 128 B), so the
     * plain hint is only the fallback for a pathological repo_path. */
    return cbm_mcp_text_result(written ? json : hint, true);
}

static char *index_run_supervised(cbm_mcp_server_t *srv, const char *args,
                                  const cbm_index_resource_policy_t *resource_policy) {
    cbm_mcp_invalidate_cached_store(srv);
    uint64_t request_started_ms = cbm_index_worker_now_ms();
    /* Only an enabled worker limit can produce a worker resource failure, the
     * one response these facts are reported in. */
    cbm_mcp_index_request_facts_t facts = {0};
    if (cbm_index_policy_worker_enabled(resource_policy)) {
        cbm_mcp_index_request_facts_begin(args, &facts);
    }

    /* First attempt: normal parallel run. */
    cbm_index_worker_result_t wr;
    int rc = cbm_index_spawn_worker_with_policy_log_cancel(
        args, resource_policy, false, NULL, NULL, srv ? srv->index_log_callback : NULL,
        srv ? srv->index_log_context : NULL, srv ? &srv->pipeline_cancel_requested : NULL,
        request_started_ms, &wr);
    cbm_mcp_supervised_result_disposition_t disposition =
        cbm_mcp_supervised_result_disposition(rc, &wr);
    cbm_mcp_index_request_facts_record(&facts, &wr);

    if (wr.response_missing) {
        /* #1300: a clean exit without a response is a named failure. */
        char *failure = cbm_mcp_index_worker_no_response_failure(args, &wr);
        cbm_index_worker_result_free(&wr);
        cbm_mcp_invalidate_cached_store(srv);
        return failure;
    }
    if (disposition == CBM_MCP_SUPERVISED_RESULT_FALLBACK) {
        cbm_proc_outcome_t outcome = wr.outcome;
        cbm_index_worker_result_free(&wr);
        cbm_mcp_invalidate_cached_store(srv);
        return build_worker_failure_response(args, outcome);
    }
    if (disposition == CBM_MCP_SUPERVISED_RESULT_UNSAFE_TERMINAL) {
        char *failure =
            build_worker_unsafe_terminal_response(args, wr.outcome, wr.cancellation_requested);
        cbm_index_worker_result_free(&wr);
        cbm_mcp_invalidate_cached_store(srv);
        return failure;
    }
    if (disposition == CBM_MCP_SUPERVISED_RESULT_RESOURCE_FAILURE) {
        char *failure = cbm_mcp_index_worker_resource_response(args, &wr, &facts);
        cbm_index_worker_result_free(&wr);
        cbm_mcp_invalidate_cached_store(srv);
        return failure;
    }
    if (disposition == CBM_MCP_SUPERVISED_RESULT_SUCCESS) {
        /* Clean exit → transfer the worker's response (the common path). */
        char *resp = wr.response; /* transfer ownership to caller (may be NULL) */
        wr.response = NULL;
        cbm_index_worker_result_free(&wr);
        cbm_mcp_invalidate_cached_store(srv);
        return resp;
    }

    /* Crash / hang / nonzero exit → skip-and-continue recovery. Re-run the
     * worker PARALLEL (there are no sequential production runs) with the
     * per-file marker JOURNAL armed; after each failed run the journal's
     * open-S set is the in-flight SUSPECT set. A file is quarantined only
     * when it appears in the suspect sets of TWO CONSECUTIVE failed runs
     * (intersection — a stale or merely unlucky in-flight file rotates out),
     * and only ONE file per round: the OLDEST open S in the intersection
     * (for a hang the oldest still-open file IS the stuck one; for a crash
     * it is the longest-running suspect — the best single deterministic
     * pick). A clean run then indexes the good files and reports the
     * quarantined ones as phase="crash"/"hang"/"error" skips via the ordinary
     * Stage-2 skip plumbing. The old design re-ran SINGLE-THREADED to keep
     * one exact marker; at scale that fell into the sequential crawl, went
     * quiet, was killed as a hang mid-pass, and the stale marker got FOUR
     * innocent ms-typescript fixtures quarantined one 15-minute retry at a
     * time. */
    cbm_proc_outcome_t last_outcome = wr.outcome;
    cbm_index_worker_result_free(&wr);

    char marker_path[CBM_SZ_1K];
    char quarantine_path[CBM_SZ_1K];
    supervisor_tmp_path(marker_path, sizeof(marker_path), ".marker");
    supervisor_tmp_path(quarantine_path, sizeof(quarantine_path), ".quarantine");
    (void)remove(marker_path);
    /* Start the quarantine list empty (truncate any stale file). */
    FILE *qinit = cbm_fopen(quarantine_path, "wb");
    if (qinit) {
        (void)fclose(qinit);
    }

    int cap = index_restart_cap();

    char *resp = NULL;
    int quarantined = 0;         /* files pinned + added to the quarantine list so far */
    char **prev_suspects = NULL; /* previous failed round's in-flight set */
    int prev_n = 0;
    bool unsafe_terminal = false;
    bool terminal_cancelled = false;
    for (int i = 0; i < cap; i++) {
        cbm_index_worker_result_t wr2;
        int rc2 = cbm_index_spawn_worker_with_policy_log_cancel(
            args, resource_policy, /*single_thread=*/false, marker_path, quarantine_path,
            srv ? srv->index_log_callback : NULL, srv ? srv->index_log_context : NULL,
            srv ? &srv->pipeline_cancel_requested : NULL, request_started_ms, &wr2);
        cbm_mcp_supervised_result_disposition_t recovery_disposition =
            cbm_mcp_supervised_result_disposition(rc2, &wr2);
        cbm_mcp_index_request_facts_record(&facts, &wr2);
        if (wr2.response_missing) {
            /* #1300: a recovery run that exits cleanly without a response is
             * reported as such, not as a failed recovery start. */
            resp = cbm_mcp_index_worker_no_response_failure(args, &wr2);
            cbm_index_worker_result_free(&wr2);
            break;
        }
        if (recovery_disposition == CBM_MCP_SUPERVISED_RESULT_FALLBACK) {
            /* Keep the original worker failure if recovery setup fails. */
            cbm_log_error("index.supervisor.recovery_start_failed", "original_outcome",
                          cbm_proc_outcome_str(last_outcome), "recovery_outcome",
                          cbm_proc_outcome_str(wr2.outcome));
            cbm_index_worker_result_free(&wr2);
            break; /* spawn failed mid-recovery — give up */
        }
        if (recovery_disposition == CBM_MCP_SUPERVISED_RESULT_UNSAFE_TERMINAL) {
            last_outcome = wr2.outcome;
            unsafe_terminal = true;
            terminal_cancelled = wr2.cancellation_requested;
            cbm_index_worker_result_free(&wr2);
            break;
        }
        if (recovery_disposition == CBM_MCP_SUPERVISED_RESULT_RESOURCE_FAILURE) {
            resp = cbm_mcp_index_worker_resource_response(args, &wr2, &facts);
            cbm_index_worker_result_free(&wr2);
            break;
        }
        if (recovery_disposition == CBM_MCP_SUPERVISED_RESULT_SUCCESS) {
            resp = wr2.response; /* transfer ownership to caller */
            wr2.response = NULL;
            cbm_index_worker_result_free(&wr2);
            break; /* good files indexed; quarantined files reported as crash/hang */
        }
        if (wr2.outcome == CBM_PROC_CRASH || wr2.outcome == CBM_PROC_HANG ||
            wr2.outcome == CBM_PROC_EXIT_NONZERO) {
            last_outcome = wr2.outcome;
            cbm_index_worker_result_free(&wr2);
            /* crash vs hang vs nonzero-exit: the phase this file is quarantined
             * under and reported as in skipped[]. A fault signal → "crash"; a
             * no-progress kill → "hang"; a graceful nonzero exit (e.g. an
             * internal parse-limit/abort on a pathological file) → "error".
             * EXIT_NONZERO is attributed via the SAME marker-journal suspect
             * mechanism as a crash: the two-consecutive-strikes intersection
             * below still guards against quarantining an innocent file, and a
             * SYSTEMIC nonzero exit (e.g. a bad arg) produces no recurring
             * suspect → the intersection is empty → give_up (correct). This
             * makes a single pathological file skip-and-continue instead of
             * aborting the whole chunk.
             *
             * Note: A deterministic first-file failure (e.g. worker crashing/exiting
             * on the very first file every run) will progressively quarantine in-flight
             * files until reaching the culprit. This is an existing property accepted
             * by the crash/hang path, accepted here as a considered tradeoff. */
            const char *phase;
            if (last_outcome == CBM_PROC_HANG) {
                phase = "hang";
            } else if (last_outcome == CBM_PROC_EXIT_NONZERO) {
                phase = "error";
            } else {
                phase = "crash";
            }
            int sus_n = 0;
            char **suspects = supervisor_read_suspects(marker_path, &sus_n);
            (void)remove(marker_path); /* fresh journal for the next re-run */
            if (!suspects || sus_n == 0) {
                supervisor_free_suspects(suspects, sus_n);
                cbm_log_warn("index.supervisor.unattributable", "action", "give_up");
                break;
            }
            if (prev_suspects) {
                /* Two-consecutive-strikes: quarantine the OLDEST open S that
                 * was also in flight in the previous failed round. */
                const char *pick = NULL;
                for (int k = 0; k < sus_n && !pick; k++) {
                    if (supervisor_suspect_contains(prev_suspects, prev_n, suspects[k])) {
                        pick = suspects[k];
                    }
                }
                if (!pick) {
                    /* Disjoint consecutive in-flight sets: the failure is not
                     * attributable to a recurring file (systemic) — stop
                     * rather than quarantine an innocent. */
                    supervisor_free_suspects(suspects, sus_n);
                    cbm_log_warn("index.supervisor.unattributable", "action", "give_up");
                    break;
                }
                if (!supervisor_append_quarantine(quarantine_path, pick, phase)) {
                    cbm_log_warn("index.supervisor.quarantine_write_fail", "path", pick);
                    supervisor_free_suspects(suspects, sus_n);
                    break;
                }
                quarantined++;
                char attempt_buf[MCP_FIELD_SIZE];
                snprintf(attempt_buf, sizeof(attempt_buf), "%d", i + 1);
                cbm_log_warn("index.file_quarantined", "path", pick, "outcome", phase, "attempt",
                             attempt_buf);
            }
            supervisor_free_suspects(prev_suspects, prev_n);
            prev_suspects = suspects;
            prev_n = sus_n;
            continue;
        }
        /* SPAWN_FAILED / nonzero exit / non-fault kill → not a crash we can
         * attribute; stop and report a contained failure. */
        last_outcome = wr2.outcome;
        cbm_index_worker_result_free(&wr2);
        break;
    }
    supervisor_free_suspects(prev_suspects, prev_n);

    (void)remove(marker_path); /* marker no longer needed */

    /* Terminal best-effort-partial: the loop exited WITHOUT a clean run (cap
     * exhausted, or an unattributable failure) but at least one file was already
     * quarantined. Try ONE final PARALLEL spawn with the accumulated quarantine
     * and NO marker — every known-bad file short-circuits, so a clean run yields
     * a PARTIAL index (all good files indexed, all known crashers/hangs reported
     * as skips) rather than a hard failure. Bounded by the same quiet-timeout,
     * so it cannot itself hang. Rare given monotonic progress. */
    if (!resp && !unsafe_terminal && quarantined > 0) {
        cbm_index_worker_result_t wrp;
        int rcp = cbm_index_spawn_worker_with_policy_log_cancel(
            args, resource_policy, /*single_thread=*/false, NULL, quarantine_path,
            srv ? srv->index_log_callback : NULL, srv ? srv->index_log_context : NULL,
            srv ? &srv->pipeline_cancel_requested : NULL, request_started_ms, &wrp);
        cbm_mcp_supervised_result_disposition_t partial_disposition =
            cbm_mcp_supervised_result_disposition(rcp, &wrp);
        cbm_mcp_index_request_facts_record(&facts, &wrp);
        if (partial_disposition == CBM_MCP_SUPERVISED_RESULT_SUCCESS) {
            resp = wrp.response; /* transfer ownership to caller */
            wrp.response = NULL;
            char qn[MCP_FIELD_SIZE];
            snprintf(qn, sizeof(qn), "%d", quarantined);
            cbm_log_error("index.supervisor.partial", "quarantined", qn, "outcome",
                          cbm_proc_outcome_str(last_outcome));
        } else if (partial_disposition == CBM_MCP_SUPERVISED_RESULT_UNSAFE_TERMINAL) {
            last_outcome = wrp.outcome;
            unsafe_terminal = true;
            terminal_cancelled = wrp.cancellation_requested;
        } else if (partial_disposition == CBM_MCP_SUPERVISED_RESULT_RESOURCE_FAILURE) {
            resp = cbm_mcp_index_worker_resource_response(args, &wrp, &facts);
        }
        cbm_index_worker_result_free(&wrp);
    }

    (void)remove(quarantine_path);
    cbm_mcp_invalidate_cached_store(srv);

    if (resp) {
        return resp;
    }
    if (unsafe_terminal) {
        return build_worker_unsafe_terminal_response(args, last_outcome, terminal_cancelled);
    }
    return build_worker_failure_response(args, last_outcome);
}

/* Build a minimal {"repo_path": "<root>"} args object (path safely escaped) and
 * run it through index_run_supervised. Shared by the session auto-index (srv
 * present → its cached store is invalidated) and the watcher re-index (srv NULL).
 * Returns the worker's response string (caller frees) or NULL to degrade. */
char *cbm_mcp_index_run_supervised_path_for_server(cbm_mcp_server_t *srv, const char *root_path) {
    if (!root_path || !root_path[0]) {
        return NULL;
    }
    cbm_index_resource_policy_t policy;
    char policy_error[CBM_SZ_256] = {0};
    if (!load_index_policy(srv, NULL, &policy, policy_error, sizeof(policy_error))) {
        cbm_log_error("index.policy", "error", policy_error);
        return NULL;
    }
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    /* A doc_candidates setting the user set travels with the request (the
     * worker reads no config); unset, the worker's index mode decides. */
    if (!yyjson_mut_obj_add_strcpy(doc, root, "repo_path", root_path) ||
        !cbm_mcp_index_policy_add_to_args(doc, root, &policy) ||
        !cbm_mcp_index_doc_candidates_add_to_args(doc, root, srv ? srv->config : NULL) ||
        !yyjson_mut_obj_add_bool(doc, root, "_cbm_background", true)) {
        yyjson_mut_doc_free(doc);
        return NULL;
    }
    char *args = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    if (!args) {
        return NULL;
    }
    char *resp = index_run_supervised(srv, args, &policy);
    free(args);
    return resp;
}

/* Public entry (see mcp.h): the watcher re-index in main.c has no MCP server, so
 * it reaches the supervised runner through this srv-less wrapper. */
char *cbm_mcp_index_run_supervised_path(const char *root_path) {
    return cbm_mcp_index_run_supervised_path_for_server(NULL, root_path);
}

/* Resolve relative index requests against an explicitly supplied MCP session
 * root, never against the long-lived daemon process cwd. */
static bool resolve_session_repo_path(cbm_mcp_server_t *srv, char **repo_path) {
    if (!srv || !repo_path || !*repo_path || !srv->allowed_root_policy_set ||
        srv->session_root[0] == '\0' || cbm_mcp_repo_path_is_absolute(*repo_path)) {
        return true;
    }

    size_t root_len = strlen(srv->session_root);
    size_t path_len = strlen(*repo_path);
    bool needs_separator = root_len > 0 && srv->session_root[root_len - 1] != '/';
    if (root_len > SIZE_MAX - path_len - (needs_separator ? 2U : 1U)) {
        return false;
    }

    size_t joined_size = root_len + (needs_separator ? 1U : 0U) + path_len + 1U;
    char *joined = malloc(joined_size);
    if (!joined) {
        return false;
    }
    (void)snprintf(joined, joined_size, "%s%s%s", srv->session_root, needs_separator ? "/" : "",
                   *repo_path);
    cbm_normalize_path_sep(joined);
    free(*repo_path);
    *repo_path = joined;
    return true;
}

index_doc_candidates_t cbm_mcp_index_doc_candidates_choice(cbm_mcp_server_t *srv,
                                                           const char *args) {
    yyjson_doc *doc = args ? yyjson_read(args, strlen(args), 0) : NULL;
    yyjson_val *val = doc ? yyjson_obj_get(yyjson_doc_get_root(doc), "doc_candidates") : NULL;
    bool explicit_value = val && yyjson_is_bool(val);
    bool enabled = explicit_value && yyjson_get_bool(val);
    yyjson_doc_free(doc);
    if (!explicit_value) {
        explicit_value =
            cbm_config_get_bool_set(srv ? srv->config : NULL, CBM_CONFIG_DOC_CANDIDATES, &enabled);
    }
    if (!explicit_value) {
        return INDEX_DOC_CANDIDATES_BY_MODE;
    }
    return enabled ? INDEX_DOC_CANDIDATES_ON : INDEX_DOC_CANDIDATES_OFF;
}

/* An explicit choice is set on the pipeline; unset leaves the mode default. */
void cbm_mcp_index_doc_candidates_apply(cbm_pipeline_t *p, index_doc_candidates_t choice) {
    if (choice != INDEX_DOC_CANDIDATES_BY_MODE) {
        cbm_pipeline_set_doc_candidates_enabled(p, choice == INDEX_DOC_CANDIDATES_ON);
    }
}

/* Preserve every index option while replacing all caller-supplied repo_path
 * keys with the one canonical path that was actually authorized. A non-empty
 * project_name likewise replaces any caller "name" (#2134: the project key the
 * parent resolved for this root travels to the daemon job / worker verbatim,
 * so lease key and written index cannot diverge). Every caller doc_candidates
 * is replaced by the explicit value the parent resolved, or dropped when it
 * is unset, so the worker's index mode decides. */
static char *index_args_with_repo_path(const char *args, const char *canonical_repo_path,
                                       const char *project_name,
                                       const cbm_index_resource_policy_t *policy,
                                       index_doc_candidates_t doc_candidates) {
    if (!args || !canonical_repo_path || !policy) {
        return NULL;
    }
    yyjson_doc *source = yyjson_read(args, strlen(args), 0);
    yyjson_val *source_root = source ? yyjson_doc_get_root(source) : NULL;
    if (!source_root || !yyjson_is_obj(source_root)) {
        yyjson_doc_free(source);
        return NULL;
    }

    yyjson_mut_doc *copy = yyjson_doc_mut_copy(source, NULL);
    yyjson_doc_free(source);
    yyjson_mut_val *copy_root = copy ? yyjson_mut_doc_get_root(copy) : NULL;
    if (!copy_root || !yyjson_mut_is_obj(copy_root)) {
        yyjson_mut_doc_free(copy);
        return NULL;
    }
    while (yyjson_mut_obj_get(copy_root, "repo_path")) {
        (void)yyjson_mut_obj_remove_key(copy_root, "repo_path");
    }
    while (yyjson_mut_obj_get(copy_root, "_cbm_index_policy")) {
        (void)yyjson_mut_obj_remove_key(copy_root, "_cbm_index_policy");
    }
    /* #2144: async/status choose how the caller waits, not what is indexed.
     * They never reach the worker, and an async request coalesces with an
     * identical synchronous one instead of being refused as an options
     * conflict. */
    static const char *const call_mode_keys[] = {"async", "status"};
    for (size_t i = 0; i < sizeof(call_mode_keys) / sizeof(call_mode_keys[0]); i++) {
        while (yyjson_mut_obj_get(copy_root, call_mode_keys[i])) {
            (void)yyjson_mut_obj_remove_key(copy_root, call_mode_keys[i]);
        }
    }
    bool has_name = project_name && project_name[0];
    while (has_name && yyjson_mut_obj_get(copy_root, "name")) {
        (void)yyjson_mut_obj_remove_key(copy_root, "name");
    }
    while (yyjson_mut_obj_get(copy_root, "doc_candidates")) {
        (void)yyjson_mut_obj_remove_key(copy_root, "doc_candidates");
    }
    if ((has_name && !yyjson_mut_obj_add_strcpy(copy, copy_root, "name", project_name)) ||
        !yyjson_mut_obj_add_strcpy(copy, copy_root, "repo_path", canonical_repo_path) ||
        !cbm_mcp_index_policy_add_to_args(copy, copy_root, policy) ||
        (doc_candidates != INDEX_DOC_CANDIDATES_BY_MODE &&
         !yyjson_mut_obj_add_bool(copy, copy_root, "doc_candidates",
                                  doc_candidates == INDEX_DOC_CANDIDATES_ON))) {
        yyjson_mut_doc_free(copy);
        return NULL;
    }
    char *rewritten = cbm_mcp_yy_doc_to_str(copy);
    yyjson_mut_doc_free(copy);
    return rewritten;
}

/* #1211: index_repository requires repo_path, but list_projects only ever
 * advertises the project NAME, and every read tool accepts that name back via
 * cbm_mcp_get_project_arg's "project"/"project_name"/"project_id"/"projectName"
 * aliases (mcp.c:1385). Re-indexing an already-indexed project by that same
 * name had no resolution path and fell straight to "repo_path is required".
 * Look up the project's own stored root_path (list_projects proves it's on
 * file) before giving up. Query-only open, always closed here: this never
 * creates a store or touches srv->store/srv->current_project, so it cannot
 * disturb whatever project the server has cached. */
static char *resolved_repo_path_from_project_arg(const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    if (!project) {
        return NULL;
    }
    char db_path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project, db_path, sizeof(db_path));
    cbm_store_t *store = db_path[0] ? cbm_store_open_path_query(db_path) : NULL;
    char *root_path = NULL;
    if (store) {
        cbm_project_t proj = {0};
        if (cbm_store_get_project(store, project, &proj) == CBM_STORE_OK) {
            root_path = proj.root_path ? cbm_mcp_heap_strdup(proj.root_path) : NULL;
            cbm_project_free_fields(&proj);
        }
        cbm_store_close(store);
    }
    free(project);
    return root_path;
}

static bool project_db_is_servable(const char *project, const char *db_path) {
    cbm_store_t *store = db_path && db_path[0] ? cbm_store_open_path_query(db_path) : NULL;
    if (!store) {
        return false;
    }
    cbm_project_t stored_project = {0};
    bool servable = cbm_store_get_project(store, project, &stored_project) == CBM_STORE_OK &&
                    stored_project.root_path && stored_project.root_path[0];
    cbm_project_free_fields(&stored_project);
    cbm_store_close(store);
    return servable;
}

/* #2134: an index_repository call without `name` derived the project key from
 * the path alone, so re-indexing a root that was first indexed under an
 * explicit name silently forked a second index (same root_path, path-derived
 * name) and left the original stale while it kept being served. Resolve the
 * key from the indexes already on disk instead:
 *   - the path-derived project exists            -> keep it (unchanged path);
 *   - exactly one other project owns this root   -> adopt its name (update it);
 *   - several other projects own this root       -> ambiguous: fail loudly,
 *                                                   naming them, never guess;
 *   - none                                       -> first index, derived name.
 * Roots compare as stored: both sides are the canonical repo path. Returns
 * false only for the ambiguous / allocation-failure case, with *error_out set
 * to a heap message; *owner_out is a heap name or NULL. */
static bool index_root_owner_append(char **list, size_t *len, size_t *cap, const char *name) {
    size_t need = *len + strlen(name) + 3;
    if (need > *cap) {
        size_t grown_cap = need * 2;
        char *grown = cbm_realloc(CBM_MEM_CLASS_OTHER, *list, grown_cap);
        if (!grown) {
            return false;
        }
        *list = grown;
        *cap = grown_cap;
    }
    *len += (size_t)snprintf(*list + *len, *cap - *len, "%s%s", *len ? ", " : "", name);
    return true;
}

static bool index_root_named_owner(cbm_mcp_server_t *srv, const char *repo_path,
                                   const char *derived, char **owner_out, char **error_out) {
    if (!srv->index_named_owner ||
        srv->index_named_owner(srv->index_named_owner_context, repo_path, owner_out)) {
        /* A watch using the path-derived name sends no name to the worker. */
        if (*owner_out && strcmp(*owner_out, derived) == 0) {
            safe_free(*owner_out);
        }
        return true;
    }
    *error_out = cbm_mcp_heap_strdup("could not copy the named watch project");
    return false;
}

static bool index_root_owner_resolve(cbm_mcp_server_t *srv, const char *repo_path, char **owner_out,
                                     char **error_out) {
    *owner_out = NULL;
    *error_out = NULL;
    char *derived = cbm_project_name_from_path(repo_path);
    if (!derived) {
        return true; /* the caller reports the derivation failure itself */
    }
    char derived_db[CBM_SZ_1K];
    cbm_mcp_project_db_path(derived, derived_db, sizeof(derived_db));
    if (derived_db[0] && cbm_file_exists(derived_db)) {
        safe_free(derived);
        return true; /* fast path: the path-derived project is already on disk */
    }
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));
    cbm_dir_t *d = cbm_opendir(dir_path);
    if (!d) {
        bool resolved = index_root_named_owner(srv, repo_path, derived, owner_out, error_out);
        safe_free(derived);
        return resolved;
    }
    char *owner = NULL;
    char *owners = NULL;
    size_t owners_len = 0;
    size_t owners_cap = 0;
    int owner_count = 0;
    bool derived_exists = false;
    bool ok = true;
    cbm_dirent_t *entry;
    while (ok && !derived_exists && (entry = cbm_readdir(d)) != NULL) {
        if (!cbm_is_project_index_db(entry->name)) {
            continue;
        }
        mcp_project_record_t record = {0};
        project_record_status_t status =
            cbm_mcp_read_project_record_identity(dir_path, entry->name, 0, &record);
        if (status == PROJECT_RECORD_OOM) {
            ok = false;
            break;
        }
        if (status != PROJECT_RECORD_OK) {
            continue;
        }
        if (strcmp(record.name, derived) == 0) {
            derived_exists = true;
        } else if (strcmp(record.root_path, repo_path) == 0) {
            owner_count++;
            ok = index_root_owner_append(&owners, &owners_len, &owners_cap, record.name);
            if (owner_count == 1 && ok) {
                owner = cbm_mcp_heap_strdup(record.name);
                ok = owner != NULL;
            }
        }
        cbm_mcp_project_record_clear(&record);
    }
    cbm_closedir(d);
    if (ok && (derived_exists || owner_count == 0)) {
        bool resolved =
            derived_exists || index_root_named_owner(srv, repo_path, derived, owner_out, error_out);
        safe_free(derived);
        safe_free(owner);
        cbm_free(CBM_MEM_CLASS_OTHER, owners);
        return resolved;
    }
    safe_free(derived);
    if (ok && owner_count == 1) {
        cbm_free(CBM_MEM_CLASS_OTHER, owners);
        *owner_out = owner;
        return true;
    }
    safe_free(owner);
    char msg[CBM_SZ_4K];
    if (ok) {
        snprintf(msg, sizeof(msg),
                 "several indexed projects share root_path %s: %s. Pass name=<project> to "
                 "choose which one to re-index (or delete_project the stale ones).",
                 repo_path, owners);
    } else {
        snprintf(msg, sizeof(msg), "out of memory while resolving the project for root_path %s",
                 repo_path);
    }
    cbm_free(CBM_MEM_CLASS_OTHER, owners);
    *error_out = cbm_mcp_heap_strdup(msg);
    return false;
}

/* Background CPU headroom is for a refresh of a graph that already serves.
 * A project's first index keeps every core, even when it was started
 * automatically: the caller is waiting on a graph that does not exist yet.
 * An empty or unreadable file is not a committed index. Both sites that
 * honour automatic indexing — cbm_mcp_handle_index_repository's _cbm_background
 * flag and the in-process autoindex_thread — go through this so they
 * cannot drift. */
bool cbm_mcp_project_has_committed_index(const char *project) {
    if (!project || !project[0]) {
        return false;
    }
    char db_path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project, db_path, sizeof(db_path));
    return db_path[0] && project_db_is_servable(project, db_path);
}

/* The three heap strings cbm_mcp_handle_index_repository owns from
 * cbm_mcp_get_string_arg / resolved_repo_path_from_project_arg. One release
 * point keeps the dozen early-return paths in step; free(NULL) is a no-op, so
 * a path may pass NULL for an argument it never obtained. */
static void index_args_free(char *repo_path, char *mode_str, char *name_override) {
    free(repo_path);
    free(mode_str);
    free(name_override);
}

/* #2144: async and status are strict booleans. A present non-boolean value is
 * refused rather than read as false, so "async":"true" never silently blocks
 * for the whole index. */
static bool index_call_mode_arg(const char *args, const char *key, bool *value_out) {
    *value_out = false;
    yyjson_doc *doc = args ? yyjson_read(args, strlen(args), 0) : NULL;
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *value = root && yyjson_is_obj(root) ? yyjson_obj_get(root, key) : NULL;
    bool valid = !value || yyjson_is_bool(value);
    *value_out = valid && value && yyjson_get_bool(value);
    yyjson_doc_free(doc);
    return valid;
}

/* The project key a status query names: an explicit name override wins (the
 * key the index call used), then repo_path resolved exactly as for indexing
 * (session root, canonical form, workspace boundary, and the #2134 root owner
 * an unnamed start adopts), then a known project alias. NULL with *error_out
 * set when none identifies a project. */
static char *index_status_project_key(cbm_mcp_server_t *srv, const char *args, char *error_out,
                                      size_t error_size) {
    char *name = cbm_mcp_get_string_arg(args, "name");
    if (name && name[0]) {
        char *key = cbm_project_name_with_override(NULL, name);
        safe_free(name);
        return key;
    }
    safe_free(name);
    char *repo_path = cbm_mcp_get_string_arg(args, "repo_path");
    if (!repo_path) {
        char *project = cbm_mcp_get_project_arg(args);
        if (!project) {
            (void)snprintf(error_out, error_size,
                           "status needs the repo_path (or name) the index call used");
        }
        return project;
    }
    cbm_normalize_path_sep(repo_path);
    if (!resolve_session_repo_path(srv, &repo_path)) {
        safe_free(repo_path);
        (void)snprintf(error_out, error_size, "failed to resolve repo_path");
        return NULL;
    }
    repo_path = cbm_mcp_canonicalize_repo_path_if_exists(repo_path);
    const char *allowed_root =
        srv->allowed_root_policy_set ? srv->allowed_root : getenv("CBM_ALLOWED_ROOT");
    if (repo_path && repo_path[0] &&
        !cbm_workspace_root_allowed(repo_path, cbm_workspace_home_dir(), cbm_workspace_cache_dir(),
                                    allowed_root, error_out, error_size)) {
        safe_free(repo_path);
        return NULL;
    }
    /* An unnamed start of a root another project owns keys its job by that
     * owner (#2134), so the poll naming the same repo_path must resolve the
     * same owner, and fail on the same ambiguity, or it never finds the job. */
    char *owner = NULL;
    char *owner_error = NULL;
    if (repo_path && repo_path[0] &&
        !index_root_owner_resolve(srv, repo_path, &owner, &owner_error)) {
        (void)snprintf(error_out, error_size, "%s",
                       owner_error ? owner_error : "could not resolve index project name");
        safe_free(owner_error);
        safe_free(repo_path);
        return NULL;
    }
    char *key = owner || repo_path ? cbm_project_name_with_override(repo_path, owner) : NULL;
    safe_free(owner);
    safe_free(repo_path);
    if (!key) {
        (void)snprintf(error_out, error_size, "could not resolve index project name");
    }
    return key;
}

/* index_repository(status: true): report the project's running or most recent
 * index job without starting one. Job state lives in the daemon's job
 * registry; a server without one (CLI index worker, embedder) has no job that
 * could outlive a call, so it refuses instead of guessing. */
static char *handle_index_repository_status(cbm_mcp_server_t *srv, const char *args) {
    if (!srv->index_status_provider) {
        return cbm_mcp_text_result("index_repository status needs the daemon-backed MCP server; "
                                   "this in-process server tracks no index jobs",
                                   true);
    }
    char error[CBM_SZ_4K] = {0}; /* the #2134 ambiguity error lists every owner */
    char *project = index_status_project_key(srv, args, error, sizeof(error));
    if (!project) {
        return cbm_mcp_text_result(error[0] ? error : "could not resolve index project name", true);
    }
    char *result = srv->index_status_provider(srv->index_status_context, project);
    safe_free(project);
    return result ? result : cbm_mcp_text_result("index job status is unavailable", true);
}

static bool index_worker_publish_gate(void *context) {
    (void)context;
    return cbm_index_worker_claim_publication();
}

char *cbm_mcp_handle_index_repository(cbm_mcp_server_t *srv, const char *args) {
    bool async_mode = false;
    bool status_mode = false;
    if (!index_call_mode_arg(args, "async", &async_mode) ||
        !index_call_mode_arg(args, "status", &status_mode)) {
        return cbm_mcp_text_result("async and status must be booleans", true);
    }
    if (async_mode && status_mode) {
        return cbm_mcp_text_result(
            "async and status are exclusive: start with async: true, then poll with status: true",
            true);
    }
    if (status_mode) {
        return handle_index_repository_status(srv, args);
    }
    if (async_mode && !srv->index_executor) {
        return cbm_mcp_text_result("index_repository async needs the daemon-backed MCP server: "
                                   "this in-process server has no process that outlives the call; "
                                   "call without async",
                                   true);
    }

    char *repo_path = cbm_mcp_get_string_arg(args, "repo_path");
    char *mode_str = cbm_mcp_get_string_arg(args, "mode");
    char *name_override = cbm_mcp_get_string_arg(args, "name");
    bool background = cbm_mcp_get_bool_arg(args, "_cbm_background");
    cbm_normalize_path_sep(repo_path);

    if (!repo_path) {
        repo_path = resolved_repo_path_from_project_arg(args);
        cbm_normalize_path_sep(repo_path);
    }

    if (!repo_path) {
        index_args_free(NULL, mode_str, name_override);
        return cbm_mcp_text_result("repo_path is required", true);
    }

    if (!resolve_session_repo_path(srv, &repo_path)) {
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result("failed to resolve repo_path", true);
    }

    repo_path = cbm_mcp_canonicalize_repo_path_if_exists(repo_path);

    /* Workspace boundary. Embedded/daemon sessions supply their explicit policy,
     * including an explicit NULL meaning unrestricted; a standalone server falls
     * back to the process-wide CBM_ALLOWED_ROOT. The decision itself lives in one
     * shared function so this handler and the HTTP UI indexing route cannot drift
     * apart — they had, and the divergence was the defect. */
    const char *allowed_root =
        srv->allowed_root_policy_set ? srv->allowed_root : getenv("CBM_ALLOWED_ROOT");
    /* repo_path is legitimately absent when the caller names an already-known
     * project instead; the root is resolved downstream. Only a path supplied here
     * is classified here — the previous check had the same tolerance. */
    char boundary_err[CBM_SZ_1K];
    if (repo_path && repo_path[0] &&
        !cbm_workspace_root_allowed(repo_path, cbm_workspace_home_dir(), cbm_workspace_cache_dir(),
                                    allowed_root, boundary_err, sizeof(boundary_err))) {
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result(boundary_err, true);
    }

    /* ignore_worktrees: an EXPLICIT index_repository call on a linked worktree
     * is refused with the two ways forward (per-call override, or turn the
     * setting off) rather than silently skipped — a silent success would be
     * indistinguishable from a real index to the caller. */
    if (cbm_mcp_ignore_worktrees_enabled(srv) && !cbm_mcp_get_bool_arg(args, "index_worktree") &&
        cbm_git_is_linked_worktree(repo_path)) {
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result(
            "repo_path is a linked git worktree and ignore_worktrees is enabled. Pass "
            "index_worktree=true to index it anyway, or run: mori config set "
            "ignore_worktrees false",
            true);
    }

    if (mode_str && strcmp(mode_str, "cross-repo-intelligence") == 0) {
        if (async_mode) {
            index_args_free(repo_path, mode_str, name_override);
            return cbm_mcp_text_result(
                "async is not supported for mode cross-repo-intelligence (it runs no index job)",
                true);
        }
        char *result = handle_cross_repo_mode(srv, repo_path, name_override, args);
        index_args_free(repo_path, mode_str, name_override);
        return result;
    }

    /* #2134 applies to re-indexing only. Cross-repo mode reads an existing
     * source index and never writes one; adopting a root owner there could
     * turn one of its own named targets into the source. */
    if ((!name_override || !name_override[0]) && repo_path && repo_path[0]) {
        char *owner = NULL;
        char *owner_error = NULL;
        if (!index_root_owner_resolve(srv, repo_path, &owner, &owner_error)) {
            index_args_free(repo_path, mode_str, name_override);
            char *result = cbm_mcp_text_result(
                owner_error ? owner_error : "could not resolve index project name", true);
            safe_free(owner_error);
            return result;
        }
        if (owner) {
            cbm_log_info("index.root_owner_reused", "root", repo_path, "project", owner);
            safe_free(name_override);
            name_override = owner;
        }
    }

    cbm_index_resource_policy_t resource_policy;
    char policy_error[CBM_SZ_256] = {0};
    if (!load_index_policy(srv, args, &resource_policy, policy_error, sizeof(policy_error))) {
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result(policy_error, true);
    }
    index_doc_candidates_t doc_candidates = cbm_mcp_index_doc_candidates_choice(srv, args);

    /* A daemon session delegates the one physical write to its shared job
     * registry only after path canonicalization and workspace authorization. */
    if (srv->index_executor) {
        char *worker_args = index_args_with_repo_path(args, repo_path, name_override,
                                                      &resource_policy, doc_candidates);
        char *coordinated = worker_args ? srv->index_executor(srv->index_executor_context,
                                                              repo_path, worker_args, async_mode)
                                        : NULL;
        free(worker_args);
        index_args_free(repo_path, mode_str, name_override);
        return coordinated ? coordinated
                           : cbm_mcp_text_result(
                                 "daemon index coordinator could not start the operation", true);
    }

    /* Resolve the exact project key before choosing supervised or in-process
     * execution. A supervised worker owns the OS mutation lease itself: if the
     * CLI parent is killed, the worker must keep project exclusion until its
     * parent-death watchdog reaps the complete worker tree. */
    char *mutation_project = cbm_project_name_with_override(repo_path, name_override);
    if (!mutation_project) {
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result("could not resolve index project name", true);
    }

    /* Supervisor gate: validate the canonical path and the host session's
     * workspace policy before handing work to a crash/hang-isolating worker.
     * The parent deliberately owns no project lease on this path; the worker
     * installs the same guard before running the in-process pipeline. A marked
     * host fails closed if preparation or worker startup cannot complete. */
    if (cbm_index_supervisor_should_wrap()) {
        char *worker_args = index_args_with_repo_path(args, repo_path, name_override,
                                                      &resource_policy, doc_candidates);
        if (!worker_args) {
            free(mutation_project);
            index_args_free(repo_path, mode_str, name_override);
            return cbm_mcp_text_result("failed to prepare supervised index request", true);
        }
        char *supervised = index_run_supervised(srv, worker_args, &resource_policy);
        free(worker_args);
        if (supervised) {
            free(mutation_project);
            index_args_free(repo_path, mode_str, name_override);
            return supervised;
        }
        free(mutation_project);
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result(
            "index supervision failed before a contained worker could start; no "
            "in-process fallback was attempted",
            true);
    }

    if (!cbm_mcp_project_mutation_begin(srv, mutation_project)) {
        free(mutation_project);
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result("index operation blocked by another mutation for this project",
                                   true);
    }
    if (cbm_mcp_request_cancelled(srv)) {
        cbm_mcp_project_mutation_end(srv, mutation_project);
        free(mutation_project);
        index_args_free(repo_path, mode_str, name_override);
        return cbm_mcp_text_result(
            "index operation cancelled for this request. " CBM_MCP_INDEX_ASYNC_HINT, true);
    }

    cbm_index_mode_t mode = CBM_MODE_FULL;
    if (mode_str && strcmp(mode_str, "fast") == 0) {
        mode = CBM_MODE_FAST;
    } else if (mode_str && strcmp(mode_str, "moderate") == 0) {
        mode = CBM_MODE_MODERATE;
    }
    free(mode_str);

    bool persistence = cbm_mcp_get_bool_arg(args, "persistence");

    cbm_pipeline_t *p = cbm_pipeline_new(repo_path, NULL, mode);
    if (!p) {
        cbm_mcp_project_mutation_end(srv, mutation_project);
        free(mutation_project);
        free(name_override);
        free(repo_path);
        return cbm_mcp_text_result("failed to create pipeline", true);
    }
    if (name_override && name_override[0] && !cbm_pipeline_set_project_name(p, name_override)) {
        cbm_pipeline_free(p);
        cbm_mcp_project_mutation_end(srv, mutation_project);
        free(mutation_project);
        free(name_override);
        free(repo_path);
        return cbm_mcp_text_result("invalid project name", true);
    }
    free(name_override);
    /* Headroom follows the final project name, decided before artifact
     * bootstrap can create the first local copy of this index. */
    cbm_pipeline_set_background(
        p, background && cbm_mcp_project_has_committed_index(cbm_pipeline_project_name(p)));
    cbm_pipeline_set_persistence(p, persistence);
    cbm_pipeline_set_resource_policy(p, &resource_policy);
    if (cbm_index_worker_publish_fence()) {
        /* Supervised worker with a worker limit: claim publication from the
         * supervisor before the serving database is replaced. */
        cbm_pipeline_set_publish_gate(p, index_worker_publish_gate, NULL);
    }
    cbm_mcp_index_doc_candidates_apply(p, doc_candidates);

    char *project_name = cbm_mcp_heap_strdup(cbm_pipeline_project_name(p));

    /* Bootstrap from artifact if no local DB exists */
    try_artifact_bootstrap(project_name, repo_path);
    char serving_db_path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project_name, serving_db_path, sizeof(serving_db_path));
    bool serving_index_was_servable = project_db_is_servable(project_name, serving_db_path);

    /* Close cached store — pipeline will delete + recreate the .db file */
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }
    free(srv->current_project);
    srv->current_project = NULL;

    /* Serialize pipeline runs to prevent concurrent writes.
     * Track active pipeline so signal handler and notifications/cancelled
     * can cancel it mid-run. */
    cbm_pipeline_lock();
    cbm_pipeline_bind_cancel_flag(p, &srv->pipeline_cancel_requested);
    srv->active_pipeline = p;
    int rc = cbm_pipeline_run(p);
    srv->active_pipeline = NULL;
    cbm_pipeline_unlock();

    /* Capture the excluded-subtree list (#411) while the pipeline (which owns
     * the strings) is still alive — the response builder copies them into the
     * JSON doc, so they need only outlive that call, not cbm_pipeline_free. */
    char **excluded_dirs = NULL;
    int excluded_count = 0;
    cbm_pipeline_get_excluded(p, &excluded_dirs, &excluded_count);

    /* Capture the per-file skip list (Stage 2 / Track B) while the pipeline
     * still owns the strings; the response builder copies them into the doc. */
    cbm_file_error_t *file_errors = NULL;
    int file_error_count = 0;
    cbm_pipeline_get_file_errors(p, &file_errors, &file_error_count);
    cbm_index_resource_violation_t resource_violation = {0};
    cbm_pipeline_get_resource_violation(p, &resource_violation);

    cbm_mem_collect(); /* return mimalloc pages to OS after large indexing */

    /* Invalidate cached store so next query reopens the fresh database */
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }
    free(srv->current_project);
    srv->current_project = NULL;

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);

    yyjson_mut_obj_add_str(doc, root, "project", project_name);

    if (rc == 0) {
        /* Write the per-run logfile ONLY when there were skips (no logfile on a
         * clean run). The FULL list goes to the file; the JSON caps at 50. */
        char logfile_path[CBM_SZ_1K];
        logfile_path[0] = '\0';
        bool has_logfile = write_skip_logfile(project_name, file_errors, file_error_count,
                                              logfile_path, sizeof(logfile_path));
        bool degraded = build_index_success_response(
            srv, doc, root, project_name, repo_path, persistence, p, excluded_dirs, excluded_count,
            file_errors, file_error_count, has_logfile ? logfile_path : NULL);
        yyjson_mut_obj_add_str(doc, root, "status", degraded ? "degraded" : "indexed");
        const char *route_reason = NULL;
        const char *route = cbm_pipeline_route(p, &route_reason);
        if (route) {
            yyjson_mut_obj_add_str(doc, root, "route", route);
        }
        if (route_reason) {
            yyjson_mut_obj_add_str(doc, root, "route_reason", route_reason);
        }
        if (cbm_pipeline_had_format_migration(p)) {
            yyjson_mut_obj_add_bool(doc, root, "format_migration", true);
        }
    } else if (rc == CBM_PIPELINE_ABORT_OVER_BUDGET) {
        /* Decision A (#1997 #832): resident memory stayed above the budget
         * after back-pressure and one confirmation cycle, so the run stopped
         * before publication. Name the cause, the numbers and the fact that
         * the previous index still serves — the generic "check repo_path"
         * hint below sent people debugging a path that was fine. */
        int budget_mb = (int)(cbm_mem_budget() / (1024 * 1024));
        int peak_rss_mb = (int)(cbm_mem_peak_rss() / (1024 * 1024));
        char budget_text[CBM_SZ_32];
        char peak_text[CBM_SZ_32];
        (void)snprintf(budget_text, sizeof(budget_text), "%d", budget_mb);
        (void)snprintf(peak_text, sizeof(peak_text), "%d", peak_rss_mb);
        cbm_log_error("index.abort", "reason", "over_memory_budget", "project", project_name,
                      "budget_mb", budget_text, "peak_rss_mb", peak_text);
        yyjson_mut_obj_add_str(doc, root, "status", "error");
        yyjson_mut_obj_add_str(doc, root, "reason", "over_memory_budget");
        yyjson_mut_obj_add_str(doc, root, "previous_index", "preserved");
        yyjson_mut_obj_add_int(doc, root, "budget_mb", budget_mb);
        yyjson_mut_obj_add_int(doc, root, "peak_rss_mb", peak_rss_mb);
        /* A CONCRETE retry value, because "raise CBM_MEM_BUDGET_MB" alone makes
         * the caller guess — and the obvious guess is wrong. peak_rss_mb is
         * where the run was STOPPED (it is pinned just above the budget by
         * construction), not what the repo needs, so retrying at peak+10% fails
         * again. Measured 2026-09-13 on the linux kernel: aborted at 25622 MB
         * against a 24576 MB budget, but completing it actually took 31.75 GB —
         * 1.32x the budget, 1.24x the reported peak. Suggest 1.5x the budget so
         * the first retry has a real chance, and say plainly that the peak is a
         * floor rather than a requirement. */
        /* (3*b+1)/2 rather than b + b/2: integer division makes the latter
         * degenerate to b for b == 1, so the "suggestion" would repeat the
         * budget that just failed. Rounding up keeps it strictly larger for
         * every positive budget. */
        int suggested_budget_mb = budget_mb > 0 ? (budget_mb * 3 + 1) / 2 : 0;
        char hint_text[CBM_SZ_512];
        (void)snprintf(hint_text, sizeof(hint_text),
                       "Indexing stopped: resident memory stayed above the budget after "
                       "backpressure; no partial graph was published and the previous index "
                       "still serves. peak_rss_mb is where indexing was STOPPED, not what this "
                       "repo needs — the real requirement is higher, so retrying just above the "
                       "peak will fail again. Retry with CBM_MEM_BUDGET_MB=%d (1.5x the current "
                       "budget) if the machine has the RAM, or lower CBM_WORKERS, or exclude "
                       "large subtrees.",
                       suggested_budget_mb);
        if (suggested_budget_mb > 0) {
            yyjson_mut_obj_add_int(doc, root, "suggested_budget_mb", suggested_budget_mb);
        }
        yyjson_mut_obj_add_strcpy(doc, root, "hint", hint_text);
    } else if (rc == CBM_PIPELINE_ABORT_PRESERVE_DB) {
        /* The truthful abort message (#2020): the old generic "check repo_path"
         * hint sent people debugging a path that was fine, when the run
         * aborted pre-publication (semantic inputs changed mid-run, or a
         * discovery/manifest phase failed transiently) and the previous index
         * is intact. A 99-test cascade on the Windows leg traced back to
         * exactly this — the response said error, but not which kind. */
        yyjson_mut_obj_add_str(doc, root, "status", "aborted_previous_preserved");
        yyjson_mut_obj_add_str(doc, root, "hint",
                               "Indexing aborted before publication; the previous index is "
                               "intact and still serving. Causes: files changed while the run "
                               "was in flight, or a discovery/manifest phase failed "
                               "transiently. Retry; if it repeats, check the run log.");
    } else if (rc == CBM_PIPELINE_PERSIST_FAILED) {
        yyjson_mut_obj_add_str(doc, root, "status", "persist_failed");
        yyjson_mut_obj_add_str(doc, root, "hint",
                               "The validated staging database could not be published. Check "
                               "free disk space and permissions on the cache directory; the "
                               "previous index may have been rolled back.");
    } else if (rc == CBM_PIPELINE_RESOURCE_LIMIT &&
               resource_violation.resource != CBM_INDEX_RESOURCE_NONE) {
        const char *config_key = cbm_index_resource_config_key(resource_violation.resource);
        char message[CBM_SZ_256];
        (void)snprintf(message, sizeof(message), "Index discovery exceeded %s", config_key);
        yyjson_mut_obj_add_str(doc, root, "status", "error");
        yyjson_mut_obj_add_str(doc, root, "code", "resource_limit_exceeded");
        yyjson_mut_obj_add_str(doc, root, "stage", "discovery");
        yyjson_mut_obj_add_str(doc, root, "resource",
                               cbm_index_resource_name(resource_violation.resource));
        yyjson_mut_obj_add_uint(doc, root, "observed", resource_violation.observed);
        yyjson_mut_obj_add_uint(doc, root, "limit", resource_violation.limit);
        yyjson_mut_obj_add_str(doc, root, "unit",
                               cbm_index_resource_unit(resource_violation.resource));
        yyjson_mut_obj_add_bool(doc, root, "retryable", true);
        yyjson_mut_obj_add_bool(doc, root, "serving_index_preserved",
                                serving_index_was_servable &&
                                    project_db_is_servable(project_name, serving_db_path));
        yyjson_mut_obj_add_strcpy(doc, root, "message", message);
    } else {
        yyjson_mut_obj_add_str(doc, root, "status", "error");
        /* A repository that is not there at all is a different failure from a
         * pipeline that fell over inside one that is — the hint below reads
         * identically for both, so callers could not tell them apart. The
         * split is deliberately about the ROOT: an unreadable subtree is a
         * pipeline failure, not a missing target. */
        cbm_path_info_t target = {0};
        bool target_reachable =
            cbm_path_info_utf8(repo_path, &target) == CBM_PATH_INFO_OK && target.is_directory;
        yyjson_mut_obj_add_str(doc, root, "reason",
                               target_reachable ? "pipeline_failed" : "target_unavailable");
        /* #1665: a post-publish artifact export failure (read-only repo, etc.)
         * must not be blamed on the repository path. The pipeline snapshots the
         * export error of THIS run, so its presence names the phase exactly —
         * the graph database was already published when the export ran. */
        const char *export_error = cbm_pipeline_export_error(p);
        if (export_error && export_error[0]) {
            char hint[CBM_SZ_1K];
            (void)snprintf(
                hint, sizeof(hint),
                "Index database was published, but the persistence artifact export failed for "
                "repo_path/.codebase-memory (%s). Use a writable checkout, or re-run with "
                "--persistence false if the shared artifact is not needed.",
                export_error);
            yyjson_mut_obj_add_strcpy(doc, root, "hint", hint);
        } else {
            yyjson_mut_obj_add_str(doc, root, "hint",
                                   "Pipeline failed. Check repo_path exists and contains source "
                                   "files. Try mode='fast' for a quicker diagnostic run.");
        }
    }

    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    /* Free the pipeline only after the response doc copied the excluded list.
     * Supervised worker: skip the deep free — the process exits right after
     * handing over the response (main.c fast-exits), and piecemeal-freeing a
     * multi-GB graph before process death costs minutes on kernel-scale repos;
     * the OS reclaims it wholesale at exit. In-process paths (tests, kill
     * switch, degrade) still free normally. */
    if (cbm_index_worker_active()) {
        cbm_log_info("index.worker.fast_exit", "skip", "pipeline_free");
    } else {
        cbm_pipeline_free(p);
    }
    free(project_name);
    free(repo_path);

    cbm_mcp_project_mutation_end(srv, mutation_project);
    free(mutation_project);

    char *result = cbm_mcp_text_result(json, rc != 0);
    free(json);
    return result;
}
