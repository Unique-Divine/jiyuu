/*
 * mcp_detect_changes.c — MCP tool: detect_changes.
 */
#include "mcp/mcp_private.h"

/* ── detect_changes ───────────────────────────────────────────── */

/* Validate shell-safe arguments for search. */
/* Search/grep paths and globs are ALWAYS single-quoted (POSIX sh) or
 * double-/single-quoted (Windows cmd/PowerShell) on the command line, which
 * neutralises '&' — a very common character in real paths (R&D, "Foo & Bar",
 * OneDrive). Accept '&' here while still rejecting every metacharacter that
 * could break out of the quoting (#272). */
static bool validate_search_path_arg(const char *s) {
    if (!s) {
        return false;
    }
    for (const char *p = s; *p; p++) {
        switch (*p) {
        case '\'':
        case '"':
        case ';':
        case '|':
        case '$':
        case '`':
        case '<':
        case '>':
        case '\n':
        case '\r':
#ifndef _WIN32
        case '\\':
#endif
            return false;
        default:
            break;
        }
    }
    return true;
}

/* These characters retain command-language meaning inside quoted cmd.exe
 * arguments: percent expands environment variables, exclamation can expand
 * delayed variables, and caret changes parsing. Never interpolate them from a
 * stored project root or request branch into the Windows detect_changes payload.
 * /V:OFF is defense in depth for exclamation; validation remains the boundary. */
static bool validate_windows_cmd_interpolation_arg(const char *s) {
#ifdef _WIN32
    return s && strpbrk(s, "%!^") == NULL;
#else
    return s != NULL;
#endif
}

/* Seed presentation is optional. The default request retains its traversal,
 * ordering, output bytes and cursor identity. */
typedef struct {
    bool list;
    bool product;
    int limit;
    int offset;
    char cursor[80];
    char config_path[CBM_SZ_4K];
} detect_seed_request_t;

static bool detect_seed_string(yyjson_val *value, const char **out) {
    *out = yyjson_get_str(value);
    return *out && strlen(*out) == yyjson_get_len(value);
}

static void detect_seed_parse(const char *args, detect_seed_request_t *out, char *err, size_t len) {
    *out = (detect_seed_request_t){.limit = 50};
    yyjson_doc *doc = yyjson_read(args, strlen(args), 0);
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    const char *keys[] = {"seeds",       "seed_filter", "seed_limit",
                          "seed_offset", "seed_cursor", "config_path"};
    for (int i = 0; i < 6 && !err[0]; i++) {
        yyjson_val *value = yyjson_obj_get(root, keys[i]);
        if (!value || yyjson_is_null(value))
            continue;
        const char *text = NULL;
        if (i < 2) {
            const char *off = i == 0 ? "none" : "all";
            const char *on = i == 0 ? "list" : "product";
            if (!detect_seed_string(value, &text) || (strcmp(text, off) && strcmp(text, on))) {
                snprintf(err, len, "%s must be \"%s\" or \"%s\"", keys[i], off, on);
            } else if (i == 0)
                out->list = strcmp(text, on) == 0;
            else
                out->product = strcmp(text, on) == 0;
        } else if (i < 4) {
            uint64_t maximum = i == 2 ? 1000 : INT_MAX;
            if (!yyjson_is_uint(value) || yyjson_get_uint(value) > maximum) {
                snprintf(err, len, "%s must be an integer from 0 to %llu", keys[i],
                         (unsigned long long)maximum);
            } else if (i == 2)
                out->limit = (int)yyjson_get_uint(value);
            else
                out->offset = (int)yyjson_get_uint(value);
        } else {
            char *destination = i == 4 ? out->cursor : out->config_path;
            size_t capacity = i == 4 ? sizeof(out->cursor) : sizeof(out->config_path);
            if (!detect_seed_string(value, &text) || strlen(text) >= capacity ||
                (i == 5 && !*text)) {
                snprintf(err, len, "%s must be a nonempty string within the path/cursor size limit",
                         keys[i]);
            } else {
                memcpy(destination, text, strlen(text) + 1);
#ifdef _WIN32
                if (i == 5)
                    for (char *p = destination; *p; p++)
                        if (*p == '\\')
                            *p = '/';
#endif
            }
        }
    }
    if (!err[0] && out->cursor[0] && !out->list) {
        snprintf(err, len, "seed_cursor requires seeds:\"list\"");
    }
    yyjson_doc_free(doc);
}

bool cbm_detect_seed_is_test(const cbm_node_t *node) {
    if (!node->properties_json)
        return false;
    yyjson_doc *doc = yyjson_read(node->properties_json, strlen(node->properties_json), 0);
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *test = yyjson_obj_get(root, "is_test");
    yyjson_val *role = yyjson_obj_get(root, "test_role");
    const char *role_name = yyjson_get_str(role);
    bool is_test = yyjson_get_bool(test) || (yyjson_is_int(test) && yyjson_get_sint(test) == 1) ||
                   (role_name && strlen(role_name) == yyjson_get_len(role) &&
                    (strcmp(role_name, "case") == 0 || strcmp(role_name, "suite") == 0 ||
                     strcmp(role_name, "helper") == 0));
    yyjson_doc_free(doc);
    return is_test;
}

/* Emit one losslessly pageable window of the impacted set. The visited array
 * is hop-ordered, so page zero preserves the closest, highest-signal rows.
 * Engine saturation is reported as a lower-bound total, never as an exact
 * count. */
/* How the walk reached a row: the parent one hop closer and the edge type that
 * led there. Empty strings for a row the walk does not know. */
static void detect_walk_via(const cbm_impact_walk_t *walk, int64_t id, const char **via_qn,
                            const char **via_edge) {
    const cbm_impact_hit_t *hit = cbm_impact_walk_hit(walk, id);
    const cbm_impact_hit_t *parent = hit ? cbm_impact_walk_hit(walk, hit->via_id) : NULL;
    *via_qn = (parent && parent->qualified_name) ? parent->qualified_name : "";
    *via_edge = (hit && hit->via_edge) ? hit->via_edge : "";
}

/* `via_walk` is the open impact walk when the request asked for `via`, and adds
 * the via_qn and via_edge columns; NULL keeps the four default columns. */
static void detect_emit_impacted_tree(cbm_sb_t *sb, const cbm_node_hop_t *impacted, int total,
                                      int start, int count, bool engine_saturated,
                                      const cbm_impact_walk_t *via_walk) {
    cbm_tree_scalar_int(sb, "impacted_total", total);
    cbm_tree_scalar_str(sb, "impacted_total_relation", engine_saturated ? "gte" : "eq");
    int shown = count;
    /* qn order for stable grouping, but keep hop-closeness: sort by (hop) is
     * lost under qn sort, so group AFTER selecting the nearest `shown` rows —
     * the visited array is already (hop,id)-ordered from the BFS, and
     * (hop,qn)-ordered from the impact walk. */
    cbm_tree_scalar_int(sb, "impacted_shown", shown);
    cbm_node_hop_t *selected = NULL;
    const cbm_node_hop_t *rows = impacted;
    if (shown > 0) {
        selected = malloc((size_t)shown * sizeof(*selected));
        if (selected) {
            memcpy(selected, impacted + start, (size_t)shown * sizeof(*selected));
            rows = selected;
        } else {
            rows = impacted + start;
        }
    }
    if (shown > 1 && selected) {
        qsort(selected, (size_t)shown, sizeof(*selected), cbm_mcp_tree_hop_cmp_qn);
    }
    static const char *const columns[] = {"qn", "label", "file", "hop", "via_qn", "via_edge"};
    size_t ncols = via_walk ? 6U : 4U;
    const char **cells = shown > 0 ? calloc((size_t)shown * ncols, sizeof(*cells)) : NULL;
    char (*hop_text)[32] = shown > 0 ? calloc((size_t)shown, sizeof(*hop_text)) : NULL;
    if (shown == 0 || (cells && hop_text)) {
        for (int i = 0; i < shown; i++) {
            size_t base = (size_t)i * ncols;
            cells[base] = rows[i].node.qualified_name ? rows[i].node.qualified_name : "";
            cells[base + 1U] = rows[i].node.label ? rows[i].node.label : "";
            cells[base + 2U] = rows[i].node.file_path ? rows[i].node.file_path : "";
            snprintf(hop_text[i], sizeof(hop_text[i]), "%d", rows[i].hop);
            cells[base + 3U] = hop_text[i];
            if (via_walk) {
                detect_walk_via(via_walk, rows[i].node.id, &cells[base + 4U], &cells[base + 5U]);
            }
        }
        static const bool string_cols[] = {true, true, true, false, true, true};
        static const bool prefix_cols[] = {true, false, true, false, true, false};
        cbm_tree_table_rows_profiled(sb, "impacted", shown, columns, (int)ncols, cells, string_cols,
                                     prefix_cols);
    } else {
        cbm_tree_table_header(sb, "impacted", 0, columns, (int)ncols);
        cbm_tree_scalar_str(sb, "impacted_render_error", "out_of_memory");
    }
    free(hop_text);
    free(cells);
    free(selected);
    bool has_more = start + shown < total;
    cbm_tree_scalar_bool(sb, "impacted_has_more", has_more);
    if (has_more && shown > 0) {
        cbm_tree_scalar_int(sb, "impacted_next_offset", start + shown);
    } else if (has_more) {
        cbm_tree_scalar_bool(sb, "impacted_continuation_requires_higher_budget", true);
    }
}

/* Portable, allocation-backed record reader. Git's -z formats preserve UTF-8
 * and allow every path byte except NUL, including newlines. A fixed or
 * line-based buffer would either quote or split valid paths. */
static char *detect_read_record(FILE *stream, int delimiter, bool *oom, bool *terminated) {
    cbm_sb_t record;
    cbm_sb_init(&record);
    bool saw_input = false;
    if (terminated) {
        *terminated = false;
    }
    for (;;) {
        int ch = fgetc(stream);
        if (ch == EOF) {
            break;
        }
        saw_input = true;
        if (ch == delimiter) {
            if (terminated) {
                *terminated = true;
            }
            break;
        }
        char byte = (char)ch;
        cbm_sb_append_n(&record, &byte, 1);
        if (record.oom) {
            break;
        }
    }
    if (record.oom) {
        if (oom) {
            *oom = true;
        }
        cbm_sb_free(&record);
        return NULL;
    }
    if (!saw_input) {
        cbm_sb_free(&record);
        return NULL;
    }
    return cbm_sb_finish(&record);
}

static bool detect_add_changed_path(char ***files, int *file_count, int *file_cap,
                                    const char *path) {
    if (!path || !path[0]) {
        return true;
    }
    for (int i = 0; i < *file_count; i++) {
        if (strcmp((*files)[i], path) == 0) {
            return true;
        }
    }
    if (*file_count >= *file_cap) {
        int next_cap = *file_cap ? *file_cap * 2 : 16;
        char **grown = realloc(*files, (size_t)next_cap * sizeof(*grown));
        if (!grown) {
            return false;
        }
        *files = grown;
        *file_cap = next_cap;
    }
    char *copy = cbm_mcp_heap_strdup(path);
    if (!copy) {
        return false;
    }
    (*files)[(*file_count)++] = copy;
    return true;
}

/* Git status porcelain always reports paths relative to the Git ROOT, while
 * graph file_paths are relative to the indexed project root, which may be a
 * subdirectory of the repository (#1951). `prefix` is that subdirectory as
 * `git rev-parse --show-prefix` prints it ("" at the root, else "dir/").
 * Returns the project-relative tail, or NULL for a path outside the project. */
static const char *detect_project_relative_path(const char *git_path, const char *prefix) {
    size_t prefix_length = strlen(prefix);
    if (strncmp(git_path, prefix, prefix_length) != 0) {
        return NULL;
    }
    return git_path + prefix_length;
}

/* A `--show-prefix` answer: empty at the repository root, otherwise a
 * '/'-terminated relative directory. */
static bool detect_valid_git_prefix(const char *value) {
    size_t length = strlen(value);
    return length == 0 || value[length - 1] == '/';
}

/* Read one '\n'-terminated `git rev-parse` record (a trailing '\r' dropped)
 * into out when it is terminated, fits, and passes `valid`. Anything else is
 * a malformed answer and fails the request closed. */
static bool detect_read_rev_parse_line(FILE *stream, bool *oom, char *out, size_t out_size,
                                       bool (*valid)(const char *)) {
    bool terminated = false;
    char *record = detect_read_record(stream, '\n', oom, &terminated);
    if (!record) {
        return false;
    }
    size_t length = strlen(record);
    if (length > 0 && record[length - 1] == '\r') {
        record[--length] = '\0';
    }
    bool ok = terminated && length < out_size && valid(record);
    if (ok) {
        memcpy(out, record, length + 1U);
    }
    free(record);
    return ok;
}

static int detect_changed_path_compare(const void *left, const void *right) {
    const char *const *left_path = left;
    const char *const *right_path = right;
    return strcmp(*left_path, *right_path);
}

static bool detect_valid_object_id(const char *value) {
    size_t length = value ? strlen(value) : 0;
    if (length != 40 && length != 64) {
        return false;
    }
    for (size_t i = 0; i < length; i++) {
        if (!isxdigit((unsigned char)value[i])) {
            return false;
        }
    }
    return true;
}

/* Run one contained git query and return its first output line. False when
 * the command fails, is cancelled, prints nothing, or prints a value that
 * cannot be spliced back into the later git commands safely. */
static bool detect_git_first_line(cbm_mcp_server_t *srv, const char *command, char *out,
                                  size_t out_size) {
    out[0] = '\0';
    char output_path[CBM_SZ_2K] = {0};
    cbm_proc_result_t result = {0};
    int run = cbm_mcp_run_shell_command_cancellable(srv, command, output_path, &result);
    bool ok = run == 0 && result.exit_code == 0 && !result.cancellation_requested &&
              !cbm_mcp_request_cancelled(srv);
    FILE *fp = ok ? cbm_fopen(output_path, "rb") : NULL;
    bool read = fp && fgets(out, (int)out_size, fp) != NULL;
    if (fp) {
        (void)fclose(fp);
    }
    if (output_path[0]) {
        (void)cbm_unlink(output_path);
    }
    size_t length = read ? strlen(out) : 0;
    /* A line that filled the buffer without its newline was truncated. */
    bool complete = length > 0 && out[length - 1] == '\n';
    while (length > 0 && (out[length - 1] == '\n' || out[length - 1] == '\r')) {
        out[--length] = '\0';
    }
    ok = ok && complete && length > 0 && out[0] != '-' && cbm_validate_shell_arg(out) &&
         validate_windows_cmd_interpolation_arg(out);
    if (!ok) {
        out[0] = '\0';
    }
    return ok;
}

/* #1357: without base_branch, diff against the repository's default branch
 * rather than a literal "main" that trunk/master/develop repositories do not
 * have. Order: origin/HEAD (what the clone calls the default), a local main,
 * a local master, then the current branch's upstream. main and master come
 * before the upstream on purpose: a pushed feature branch tracks its own
 * remote twin, and diffing against that would silently shrink the impact
 * analysis to unpushed commits. Nothing resolves -> false, out = "main", and
 * the caller reports that ref as the one it tried. */
static bool detect_default_base(cbm_mcp_server_t *srv, const char *root_path, char *out,
                                size_t out_size) {
#ifdef _WIN32
#define DETECT_GIT_Q "\""
#define DETECT_GIT_NULL "2>NUL"
#else
#define DETECT_GIT_Q "'"
#define DETECT_GIT_NULL "2>/dev/null"
#endif
    char command[CBM_SZ_2K];
    char line[CBM_SZ_1K];
    snprintf(command, sizeof(command),
             "git -C " DETECT_GIT_Q "%s" DETECT_GIT_Q
             " symbolic-ref -q --short refs/remotes/origin/HEAD " DETECT_GIT_NULL,
             root_path);
    if (detect_git_first_line(srv, command, line, sizeof(line))) {
        snprintf(out, out_size, "%s", line);
        return true;
    }
    static const char *const local_defaults[] = {"main", "master"};
    for (size_t i = 0; i < sizeof(local_defaults) / sizeof(local_defaults[0]); i++) {
        snprintf(command, sizeof(command),
                 "git -C " DETECT_GIT_Q "%s" DETECT_GIT_Q " rev-parse -q --verify " DETECT_GIT_Q
                 "refs/heads/%s^{commit}" DETECT_GIT_Q " " DETECT_GIT_NULL,
                 root_path, local_defaults[i]);
        if (detect_git_first_line(srv, command, line, sizeof(line))) {
            snprintf(out, out_size, "%s", local_defaults[i]);
            return true;
        }
    }
    snprintf(command, sizeof(command),
             "git -C " DETECT_GIT_Q "%s" DETECT_GIT_Q
             " rev-parse -q --abbrev-ref --symbolic-full-name " DETECT_GIT_Q
             "@{upstream}" DETECT_GIT_Q " " DETECT_GIT_NULL,
             root_path);
    if (detect_git_first_line(srv, command, line, sizeof(line))) {
        snprintf(out, out_size, "%s", line);
        return true;
    }
#undef DETECT_GIT_Q
#undef DETECT_GIT_NULL
    snprintf(out, out_size, "%s", "main");
    return false;
}

typedef struct {
    char stream;       /* c=changed files, i=impacted symbols, m=module rollup */
    char snapshot[33]; /* first 128 bits of the SHA-256 live-state fingerprint */
    uint64_t qhash;    /* semantic query identity; page sizing is deliberately excluded */
    int offset;        /* next row in this independently pageable stream */
} detect_cursor_t;

static uint64_t cursor_fnv1a64(const char *s, uint64_t h) {
    while (s && *s) {
        h ^= (uint64_t)(unsigned char)*s++;
        h *= 0x100000001b3ULL;
    }
    return h;
}

static uint64_t detect_params_hash(const char *project, const char *base_branch, const char *scope,
                                   const char *direction, int depth) {
    uint64_t hash = 0xcbf29ce484222325ULL;
    hash = cursor_fnv1a64(project ? project : "", hash);
    hash = cursor_fnv1a64("|", hash);
    hash = cursor_fnv1a64(base_branch ? base_branch : "", hash);
    hash = cursor_fnv1a64("|", hash);
    hash = cursor_fnv1a64(scope ? scope : "impact", hash);
    hash = cursor_fnv1a64("|", hash);
    hash = cursor_fnv1a64(direction ? direction : "inbound", hash);
    char depth_text[32];
    snprintf(depth_text, sizeof(depth_text), "|%d", depth);
    return cursor_fnv1a64(depth_text, hash);
}

/* ── detect_changes: opt-in impact walk ───────────────────────────
 * `edge_types`, `fixpoint` and `via` switch the impact step from the
 * depth-bounded CALLS traversal to cbm_impact_walk (store/store_impact.h). A
 * request that names none of them keeps the old traversal and its bytes. */
enum { DETECT_WALK_TYPE_MAX = 16, DETECT_WALK_TYPE_LEN = 64 };

typedef struct {
    bool active;   /* edge_types, fixpoint or via was requested */
    bool fixpoint; /* walk until nothing new is reached; `depth` is ignored */
    bool via;      /* rows also say which parent and edge type reached them */
    int type_count;
    char types[DETECT_WALK_TYPE_MAX][DETECT_WALK_TYPE_LEN];
} detect_walk_request_t;

/* An argument that is absent or JSON null was not given. */
static yyjson_val *detect_walk_arg(yyjson_val *root, const char *key) {
    yyjson_val *val = root ? yyjson_obj_get(root, key) : NULL;
    return (val && !yyjson_is_null(val)) ? val : NULL;
}

/* "unknown edge type" plus the types this index does hold: a walk over a
 * mistyped edge type would come back empty and read as "nothing depends on
 * this". */
static void detect_walk_unknown_type(const cbm_schema_info_t *schema, const char *name, char *err,
                                     size_t err_sz) {
    int used = snprintf(err, err_sz, "unknown edge type \"%.60s\" — this index has: ", name);
    for (int i = 0; i < schema->edge_type_count && used > 0 && (size_t)used < err_sz; i++) {
        used += snprintf(err + used, err_sz - (size_t)used, "%s%s", i > 0 ? ", " : "",
                         schema->edge_types[i].type ? schema->edge_types[i].type : "");
    }
}

static void detect_walk_parse_types(cbm_store_t *store, const char *project, yyjson_val *types,
                                    detect_walk_request_t *out, char *err, size_t err_sz) {
    static const char *const shape = "edge_types must be a non-empty array of at most 16 edge "
                                     "type names, e.g. [\"CALLS\",\"USAGE\"]";
    if (!yyjson_is_arr(types) || yyjson_arr_size(types) == 0 ||
        yyjson_arr_size(types) > DETECT_WALK_TYPE_MAX) {
        snprintf(err, err_sz, "%s", shape);
        return;
    }
    cbm_schema_info_t schema = {0};
    if (cbm_store_get_schema_counts(store, project, &schema) != CBM_STORE_OK) {
        snprintf(err, err_sz,
                 "index_metadata_error: the edge types of this index are unreadable; reindex "
                 "before detecting changes");
        return;
    }
    size_t idx;
    size_t max;
    yyjson_val *val;
    yyjson_arr_foreach(types, idx, max, val) {
        const char *name = yyjson_is_str(val) ? yyjson_get_str(val) : NULL;
        if (!name) {
            snprintf(err, err_sz, "%s", shape);
            break;
        }
        bool known = false;
        for (int i = 0; i < schema.edge_type_count && !known; i++) {
            known = schema.edge_types[i].type && strcmp(schema.edge_types[i].type, name) == 0;
        }
        if (!known || strlen(name) >= DETECT_WALK_TYPE_LEN) {
            detect_walk_unknown_type(&schema, name, err, err_sz);
            break;
        }
        bool twice = false;
        for (int i = 0; i < out->type_count && !twice; i++) {
            twice = strcmp(out->types[i], name) == 0;
        }
        if (twice) {
            /* The order is the rank that picks a row's `via` parent, so a
             * repeated name has no single meaning. */
            snprintf(err, err_sz, "edge type \"%s\" is listed twice in edge_types", name);
            break;
        }
        snprintf(out->types[out->type_count++], DETECT_WALK_TYPE_LEN, "%s", name);
    }
    cbm_store_schema_free(&schema);
}

/* Read and validate the walk parameters. `err` stays empty when the request is
 * usable; otherwise it holds the teaching error and nothing was corrected. */
static void detect_walk_parse(cbm_store_t *store, const char *project, const char *args,
                              const char *direction, detect_walk_request_t *out, char *err,
                              size_t err_sz) {
    memset(out, 0, sizeof(*out));
    yyjson_doc *doc = yyjson_read(args, strlen(args), 0);
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *types = detect_walk_arg(root, "edge_types");
    yyjson_val *fixpoint = detect_walk_arg(root, "fixpoint");
    yyjson_val *via = detect_walk_arg(root, "via");
    if (fixpoint && !yyjson_is_bool(fixpoint)) {
        snprintf(err, err_sz, "fixpoint must be true or false");
    } else if (via && !yyjson_is_bool(via)) {
        snprintf(err, err_sz, "via must be true or false");
    } else if (types) {
        detect_walk_parse_types(store, project, types, out, err, err_sz);
    }
    if (!err[0]) {
        out->fixpoint = fixpoint && yyjson_get_bool(fixpoint);
        out->via = via && yyjson_get_bool(via);
        out->active = types || out->fixpoint || out->via;
    }
    if (!err[0] && out->active && strcmp(direction, "inbound") != 0) {
        snprintf(err, err_sz,
                 "edge_types, fixpoint and via walk the blast radius only — use direction "
                 "\"inbound\" (the default)");
    }
    if (!err[0] && out->active && out->type_count == 0) {
        snprintf(out->types[out->type_count++], DETECT_WALK_TYPE_LEN, "CALLS");
    }
    yyjson_doc_free(doc);
}

/* The walk parameters are part of the question a cursor continues. A request
 * without them hashes exactly as before, so its cursors are unchanged. */
static uint64_t detect_walk_hash(uint64_t hash, const detect_walk_request_t *walk) {
    if (!walk->active) {
        return hash;
    }
    hash = cursor_fnv1a64(walk->fixpoint ? "|walk:fixpoint" : "|walk:bounded", hash);
    hash = cursor_fnv1a64(walk->via ? "|via" : "|novia", hash);
    for (int i = 0; i < walk->type_count; i++) {
        hash = cursor_fnv1a64("|", hash);
        hash = cursor_fnv1a64(walk->types[i], hash);
    }
    return hash;
}

/* "CALLS,USAGE": the edge types of the walk, in rank order, for the answer. */
static void detect_walk_types_text(const detect_walk_request_t *walk, char *out, size_t out_sz) {
    size_t used = 0;
    out[0] = '\0';
    for (int i = 0; i < walk->type_count && used < out_sz; i++) {
        int n = snprintf(out + used, out_sz - used, "%s%s", i > 0 ? "," : "", walk->types[i]);
        used += n > 0 ? (size_t)n : 0;
    }
}

static void detect_cursor_encode(char stream, const char snapshot[33], uint64_t qhash, int offset,
                                 char out[80]) {
    snprintf(out, 80, "d1.%c.%s.%016llx.%d", stream, snapshot, (unsigned long long)qhash, offset);
}

static const char *detect_cursor_decode(const char *token, char expected_stream,
                                        const char current_snapshot[33], uint64_t expected_qhash,
                                        detect_cursor_t *out) {
    memset(out, 0, sizeof(*out));
    if (!token || strncmp(token, "d1.", 3) != 0 || token[3] != expected_stream || token[4] != '.') {
        return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
    }
    out->stream = token[3];
    const char *snapshot_start = token + 5;
    const char *snapshot_end = strchr(snapshot_start, '.');
    if (!snapshot_end || snapshot_end - snapshot_start != 32) {
        return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
    }
    for (const char *digit = snapshot_start; digit < snapshot_end; digit++) {
        if (!isxdigit((unsigned char)*digit)) {
            return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
        }
    }
    memcpy(out->snapshot, snapshot_start, 32);
    out->snapshot[32] = '\0';

    const char *hash_start = snapshot_end + 1;
    const char *hash_end = strchr(hash_start, '.');
    if (!hash_end || hash_end - hash_start != 16) {
        return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
    }
    for (const char *digit = hash_start; digit < hash_end; digit++) {
        if (!isxdigit((unsigned char)*digit)) {
            return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
        }
    }
    errno = 0;
    char *parsed_end = NULL;
    unsigned long long parsed_hash = strtoull(hash_start, &parsed_end, 16);
    if (errno == ERANGE || parsed_end != hash_end) {
        return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
    }
    errno = 0;
    long parsed_offset = strtol(hash_end + 1, &parsed_end, 10);
    if (errno == ERANGE || parsed_end == hash_end + 1 || *parsed_end != '\0' || parsed_offset < 1 ||
        parsed_offset > INT_MAX) {
        return "invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
    }
    out->qhash = (uint64_t)parsed_hash;
    out->offset = (int)parsed_offset;
    if (out->qhash != expected_qhash) {
        return "cursor_params_mismatch: detect_changes cursor belongs to different semantic "
               "arguments — rerun without the cursor";
    }
    if (strcmp(out->snapshot, current_snapshot) != 0) {
        return "snapshot_changed: commits, worktree, or graph changed since this cursor was issued "
               "— rerun detect_changes without the cursor";
    }
    return NULL;
}

static void detect_snapshot_add_field(cbm_sha256_ctx *hash, const char *value) {
    size_t length = value ? strlen(value) : 0;
    char length_text[32];
    int count = snprintf(length_text, sizeof(length_text), "%zu:", length);
    cbm_sha256_update(hash, length_text, (size_t)count);
    if (length > 0) {
        cbm_sha256_update(hash, value, length);
    }
    cbm_sha256_update(hash, "|", 1);
}

static bool detect_snapshot_add_changed_file(cbm_mcp_server_t *srv, cbm_sha256_ctx *hash,
                                             const char *root_path, const char *relative_path) {
    detect_snapshot_add_field(hash, relative_path);
    size_t root_len = strlen(root_path);
    size_t relative_len = strlen(relative_path);
    if (root_len > (size_t)-1 - relative_len - 2U) {
        detect_snapshot_add_field(hash, "path_overflow");
        return false;
    }
    char *absolute = malloc(root_len + relative_len + 2U);
    if (!absolute) {
        detect_snapshot_add_field(hash, "path_oom");
        return false;
    }
    memcpy(absolute, root_path, root_len);
    absolute[root_len] = '/';
    memcpy(absolute + root_len + 1U, relative_path, relative_len + 1U);

    cbm_path_info_t info = {0};
    int info_status = cbm_path_info_utf8(absolute, &info);
    if (info_status == CBM_PATH_INFO_ABSENT) {
        detect_snapshot_add_field(hash, "absent");
        free(absolute);
        return true;
    }
    if (info_status != CBM_PATH_INFO_OK) {
        /* Hash the observed failure state for diagnostics, but do not issue a
         * cursor from incomplete evidence. Offset paging remains available. */
        detect_snapshot_add_field(hash, "metadata_unavailable");
        free(absolute);
        return false;
    }
    char metadata[160];
    snprintf(metadata, sizeof(metadata), "r%d:d%d:l%d:s%lld:m%lld", info.is_regular ? 1 : 0,
             info.is_directory ? 1 : 0, info.is_symlink ? 1 : 0, (long long)info.size,
             (long long)info.mtime_ns);
    detect_snapshot_add_field(hash, metadata);
    bool complete = true;
    if (info.is_regular) {
        FILE *file = NULL;
#ifdef CBM_ENABLE_TEST_SEAMS
        bool allow_open = !srv || !srv->snapshot_read_test_hook ||
                          srv->snapshot_read_test_hook(srv->snapshot_read_test_context, absolute);
        if (allow_open) {
            file = cbm_fopen(absolute, "rb");
        }
#else
        (void)srv;
        file = cbm_fopen(absolute, "rb");
#endif
        if (file) {
            unsigned char buffer[64 * 1024];
            size_t count;
            while ((count = fread(buffer, 1, sizeof(buffer), file)) > 0) {
                cbm_sha256_update(hash, buffer, count);
            }
            bool read_error = ferror(file) != 0;
            detect_snapshot_add_field(hash, read_error ? "read_error" : "read_complete");
            complete = !read_error;
            (void)fclose(file);
        } else {
            detect_snapshot_add_field(hash, "open_error");
            complete = false;
        }
    } else if (info.is_symlink) {
        /* lstat-style metadata identifies the link object but not its target
         * bytes. The cross-platform metadata API intentionally does not expose
         * a readlink/reparse payload, so fail closed instead of pretending the
         * cursor is bound to the changed link identity. */
        detect_snapshot_add_field(hash, "link_identity_unavailable");
        complete = false;
    }
    free(absolute);
    return complete;
}

static bool detect_snapshot_fingerprint(cbm_mcp_server_t *srv, const char *root_path,
                                        const char *head_oid, const char *base_oid,
                                        const char *merge_base, const char *generation,
                                        char **files, int file_count,
                                        const cbm_node_hop_t *impacted, int impacted_count,
                                        const detect_module_row_t *modules, int module_count,
                                        int module_overflow, char out[33]) {
    cbm_sha256_ctx hash;
    cbm_sha256_init(&hash);
    detect_snapshot_add_field(&hash, "detect_changes_snapshot_v1");
    detect_snapshot_add_field(&hash, head_oid);
    detect_snapshot_add_field(&hash, base_oid);
    detect_snapshot_add_field(&hash, merge_base);
    detect_snapshot_add_field(&hash, generation);
    bool complete = true;
    for (int i = 0; i < file_count; i++) {
        if (!detect_snapshot_add_changed_file(srv, &hash, root_path, files[i])) {
            complete = false;
        }
    }
    for (int i = 0; i < impacted_count; i++) {
        detect_snapshot_add_field(&hash, impacted[i].node.qualified_name);
        detect_snapshot_add_field(&hash, impacted[i].node.label);
        detect_snapshot_add_field(&hash, impacted[i].node.file_path);
        char row_metadata[64];
        snprintf(row_metadata, sizeof(row_metadata), "%d:%lld", impacted[i].hop,
                 (long long)impacted[i].node.id);
        detect_snapshot_add_field(&hash, row_metadata);
    }
    for (int i = 0; i < module_count; i++) {
        detect_snapshot_add_field(&hash, modules[i].name);
        char count_text[32];
        snprintf(count_text, sizeof(count_text), "%d", modules[i].count);
        detect_snapshot_add_field(&hash, count_text);
    }
    char overflow_text[32];
    snprintf(overflow_text, sizeof(overflow_text), "%d", module_overflow);
    detect_snapshot_add_field(&hash, overflow_text);

    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    static const char hex[] = "0123456789abcdef";
    cbm_sha256_final(&hash, digest);
    for (int i = 0; i < 16; i++) {
        out[i * 2] = hex[digest[i] >> 4];
        out[i * 2 + 1] = hex[digest[i] & 0x0f];
    }
    out[32] = '\0';
    return complete;
}

/* scope:"tests": which tests the change needs (mcp/test_impact_engine.h). The
 * answer is computed from a graph of exactly the pinned HEAD commit, built
 * for this request; the live index is not consulted. Missing evidence is a
 * run-all answer that names why; only a failed request is an error. */
static char *detect_test_impact(const char *args, const char *root_path, const char *base_branch) {
    detect_seed_request_t seed_req = {0};
    char err[CBM_SZ_1K] = "";
    detect_seed_parse(args, &seed_req, err, sizeof(err));
    if (err[0]) {
        return cbm_mcp_text_result(err, true);
    }
    char config_file[CBM_SZ_4K] = "";
    if (seed_req.config_path[0]) {
        if (cbm_mcp_repo_path_is_absolute(seed_req.config_path)) {
            snprintf(config_file, sizeof(config_file), "%s", seed_req.config_path);
        } else {
            snprintf(config_file, sizeof(config_file), "%s/%s", root_path, seed_req.config_path);
        }
    }
    char work[CBM_SZ_4K];
    snprintf(work, sizeof(work), "%s/test-impact", cbm_resolve_cache_dir());
    if (!cbm_mkdir_p(work, 0700)) {
        return cbm_mcp_text_result("test_impact_failed: no private work directory", true);
    }
    cbm_test_impact_request_t request = {.repo_root = root_path,
                                         .base_ref = base_branch,
                                         .work_parent = work,
                                         .config_path = config_file[0] ? config_file : NULL,
                                         .deadline_ms = cbm_now_ms() + 30ULL * 60ULL * 1000ULL};
    cbm_test_result_t *result = NULL;
    char diagnostic[CBM_SZ_512] = "";
    cbm_test_impact_status_t status =
        cbm_test_impact_run(&request, &result, diagnostic, sizeof(diagnostic));
    if (status != CBM_TEST_IMPACT_OK) {
        char text[CBM_SZ_1K];
        snprintf(text, sizeof(text), "test_impact_failed: status %d%s%s", (int)status,
                 diagnostic[0] ? ": " : "", diagnostic);
        return cbm_mcp_text_result(text, true);
    }
    size_t length = 0;
    const char *json = cbm_test_result_json(result, &length);
    char *res = NULL;
    size_t total = length + sizeof("{\"test_impact\":}");
    char *text = json ? cbm_alloc(CBM_MEM_CLASS_OTHER, total) : NULL;
    if (text) {
        snprintf(text, total, "{\"test_impact\":%s}", json);
        res = cbm_mcp_text_result(text, false);
        cbm_free(CBM_MEM_CLASS_OTHER, text);
    }
    cbm_test_result_free(result);
    return res ? res : cbm_mcp_text_result("test_impact_failed: out of memory", true);
}

/* The request strings cbm_mcp_handle_detect_changes owns, released on every early
 * return (NULL is fine). */
static void detect_release(char *root_path, char *project, char *base_branch, char *scope) {
    free(root_path);
    free(project);
    free(base_branch);
    free(scope);
}

char *cbm_mcp_handle_detect_changes(cbm_mcp_server_t *srv, const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    char *base_branch = cbm_mcp_get_string_arg(args, "base_branch");
    char *since = cbm_mcp_get_string_arg(args, "since");
    char *scope = cbm_mcp_get_string_arg(args, "scope");
    int depth = cbm_mcp_get_int_arg(args, "depth", MCP_DEFAULT_BFS_DEPTH);
    depth = cbm_mcp_clamp_depth(depth, "detect_changes");

    /* scope: "files" = changed files only; "impact" = files + symbols (default).
     * Keep accepting the legacy "symbols" spelling for compatibility. */
    bool want_symbols = !scope || strcmp(scope, "symbols") == 0 || strcmp(scope, "impact") == 0;

    /* `since` (e.g. "HEAD~10", "v0.5.0") is the documented diff base but was
     * previously parsed and never used: it takes precedence over base_branch.
     * Route it through base_branch so the shared shell-arg validation and the
     * existing `<base>...HEAD` (three-dot) diff apply unchanged — `since` thus
     * adopts the same merge-base semantics base_branch already uses. */
    if (since && since[0]) {
        free(base_branch);
        base_branch = since; /* transfer ownership */
        since = NULL;
    }
    free(since); /* no-op after the swap (since is NULL); frees it otherwise */

    /* No base given: resolved from the repository after the project root is
     * known (#1357). An explicit base_branch/since is used as given. */
    bool base_defaulted = base_branch == NULL;

    /* Reject shell metacharacters, and a leading '-', in the user-supplied
     * branch name. base_branch is spliced into `git diff --name-only
     * "<base>"...HEAD`; a value starting with '-' would be read by git as an
     * option rather than a ref (e.g. `--output=<path>` writes the diff to an
     * arbitrary file). A real git ref never begins with '-'. */
    if (base_branch && (!cbm_validate_shell_arg(base_branch) || base_branch[0] == '-' ||
                        !validate_windows_cmd_interpolation_arg(base_branch))) {
        free(project);
        free(base_branch);
        free(scope);
        return cbm_mcp_text_result("base_branch contains invalid characters", true);
    }

    char *root_path = cbm_mcp_get_project_root(srv, project);
    if (!root_path) {
        char *err = cbm_mcp_build_no_store_error_checked(srv, project);
        char *res = cbm_mcp_text_result(err, true);
        free(err);
        free(project);
        free(base_branch);
        free(scope);
        return res;
    }

    /* The default base is looked up only once root_path is known to be safe
     * to splice into the git command line. */
    bool root_ok =
        validate_search_path_arg(root_path) && validate_windows_cmd_interpolation_arg(root_path);
    bool default_base_found = true;
    if (root_ok && base_defaulted) {
        char default_base[CBM_SZ_1K];
        default_base_found =
            detect_default_base(srv, root_path, default_base, sizeof(default_base));
        base_branch = cbm_mcp_heap_strdup(default_base);
    }
    if (!root_ok || !base_branch) {
        detect_release(root_path, project, base_branch, scope);
        return cbm_mcp_text_result(
            root_ok ? "out of memory" : "project path contains invalid characters", true);
    }

    if (scope && strcmp(scope, "tests") == 0) {
        char *res = detect_test_impact(args, root_path, base_branch);
        detect_release(root_path, project, base_branch, scope);
        return res;
    }

    /* Every detect snapshot and cursor is generation-bound. Validate the
     * metadata immediately after store resolution so fresh requests and
     * cursor replays fail identically before Git work or cursor minting. */
    cbm_store_t *store = srv->store;
    char generation[96] = "";
    if (cbm_store_generation(store, generation, sizeof(generation)) != CBM_STORE_OK) {
        detect_release(root_path, project, base_branch, scope);
        return cbm_mcp_text_result(
            "index_metadata_error: generation metadata is unreadable; reindex before detecting "
            "changes",
            true);
    }

    /* Direction of impact. Default inbound = the BLAST RADIUS: the transitive
     * CALLERS of the changed symbols, which may need review. outbound = what
     * the changed code depends on; both = union. */
    char *direction = cbm_mcp_get_string_arg(args, "direction");
    if (!direction) {
        direction = cbm_mcp_heap_strdup("inbound");
    }
    /* Teaching error, same contract as trace_path: never silently correct an
     * unknown direction — the caller would misread the result's semantics. */
    char errbuf[CBM_SZ_1K] = "";
    detect_walk_request_t walk_req = {0};
    detect_seed_request_t seed_req = {0};
    if (strcmp(direction, "inbound") != 0 && strcmp(direction, "outbound") != 0 &&
        strcmp(direction, "both") != 0) {
        snprintf(errbuf, sizeof(errbuf),
                 "invalid direction \"%s\" — use \"inbound\" (blast radius: transitive callers), "
                 "\"outbound\" (dependencies), or \"both\"",
                 direction);
    } else {
        /* Same contract for the opt-in walk parameters. */
        detect_walk_parse(store, project, args, direction, &walk_req, errbuf, sizeof(errbuf));
        if (!errbuf[0])
            detect_seed_parse(args, &seed_req, errbuf, sizeof(errbuf));
    }
    if (errbuf[0]) {
        free(direction);
        free(root_path);
        free(project);
        free(base_branch);
        free(scope);
        return cbm_mcp_text_result(errbuf, true);
    }
    char *fmt = cbm_mcp_get_string_arg(args, "format");
    bool legacy_json = fmt && strcmp(fmt, "json") == 0;
    free(fmt);

    /* Freeze both endpoints before collecting paths. A failed or unknown base
     * is a request error, never an exact-looking empty diff, and a concurrent
     * HEAD advance cannot mix revisions within one answer. */
    char head_oid[65] = "";
    char base_oid[65] = "";
    /* The project root may be a subdirectory of the Git worktree (#1951);
     * --show-prefix names it so every changed path can be translated from the
     * Git-root coordinate system into the graph's project-relative one. */
    char git_prefix[CBM_SZ_4K] = "";
    bool git_prefix_valid = false;
    char resolve_cmd[CBM_SZ_2K];
#ifdef _WIN32
    snprintf(resolve_cmd, sizeof(resolve_cmd),
             "git -C \"%s\" rev-parse \"HEAD^{commit}\" \"%s^{commit}\" --show-prefix 2>NUL",
             root_path, base_branch);
#else
    snprintf(resolve_cmd, sizeof(resolve_cmd),
             "git -C '%s' rev-parse 'HEAD^{commit}' '%s^{commit}' --show-prefix 2>/dev/null",
             root_path, base_branch);
#endif
    char resolve_output_path[CBM_SZ_2K] = {0};
    cbm_proc_result_t resolve_result = {0};
    int resolve_run = cbm_mcp_run_shell_command_cancellable(srv, resolve_cmd, resolve_output_path,
                                                            &resolve_result);
    bool resolve_cancelled =
        resolve_result.cancellation_requested || cbm_mcp_request_cancelled(srv);
    bool resolve_oom = false;
    FILE *resolve_fp = resolve_run == 0 && resolve_result.exit_code == 0 && !resolve_cancelled
                           ? cbm_fopen(resolve_output_path, "rb")
                           : NULL;
    if (resolve_fp) {
        /* Records in argument order: HEAD, base, then the --show-prefix line. */
        (void)detect_read_rev_parse_line(resolve_fp, &resolve_oom, head_oid, sizeof(head_oid),
                                         detect_valid_object_id);
        (void)detect_read_rev_parse_line(resolve_fp, &resolve_oom, base_oid, sizeof(base_oid),
                                         detect_valid_object_id);
        git_prefix_valid = detect_read_rev_parse_line(resolve_fp, &resolve_oom, git_prefix,
                                                      sizeof(git_prefix), detect_valid_git_prefix);
        (void)fclose(resolve_fp);
    }
    if (resolve_output_path[0]) {
        (void)cbm_unlink(resolve_output_path);
    }
    if (resolve_cancelled || resolve_run != 0 || resolve_result.exit_code != 0 || resolve_oom ||
        !head_oid[0] || !base_oid[0] || !git_prefix_valid) {
        /* Name the ref that was tried: a bare "not a commit" left callers of
         * the implicit default guessing which base was meant (#1357). */
        char resolve_error[CBM_SZ_2K];
        if (!base_defaulted) {
            snprintf(resolve_error, sizeof(resolve_error),
                     "git revision resolution failed: base_branch \"%s\" or HEAD is not a commit",
                     base_branch);
        } else if (!default_base_found) {
            snprintf(resolve_error, sizeof(resolve_error),
                     "git revision resolution failed: no default base found (tried origin/HEAD, "
                     "main, master and the upstream; fell back to \"%s\"), or HEAD is not a "
                     "commit; pass base_branch",
                     base_branch);
        } else {
            snprintf(resolve_error, sizeof(resolve_error),
                     "git revision resolution failed: default base \"%s\" or HEAD is not a "
                     "commit; pass base_branch",
                     base_branch);
        }
        free(direction);
        free(root_path);
        free(project);
        free(base_branch);
        free(scope);
        if (resolve_cancelled) {
            return cbm_mcp_text_result("detect_changes cancelled for this request", true);
        }
        if (resolve_run != 0) {
            return cbm_mcp_text_result(
                "git revision resolution failed: the contained command could not complete", true);
        }
        if (head_oid[0] && base_oid[0] && !resolve_oom) {
            return cbm_mcp_text_result(
                "git revision resolution failed: the project root's path inside the Git "
                "worktree could not be determined",
                true);
        }
        return cbm_mcp_text_result(resolve_error, true);
    }

    char merge_base[65] = "";
    char mbcmd[CBM_SZ_2K];
#ifdef _WIN32
    snprintf(mbcmd, sizeof(mbcmd), "git -C \"%s\" merge-base \"%s\" \"%s\" 2>NUL", root_path,
             base_oid, head_oid);
#else
    snprintf(mbcmd, sizeof(mbcmd), "git -C '%s' merge-base '%s' '%s' 2>/dev/null", root_path,
             base_oid, head_oid);
#endif
    char mb_output_path[CBM_SZ_2K] = {0};
    cbm_proc_result_t mb_result = {0};
    int mb_run = cbm_mcp_run_shell_command_cancellable(srv, mbcmd, mb_output_path, &mb_result);
    bool mb_cancelled = mb_result.cancellation_requested || cbm_mcp_request_cancelled(srv);
    bool mb_oom = false;
    bool mb_terminated = false;
    char *mb_record = NULL;
    FILE *mbfp = mb_run == 0 && mb_result.exit_code == 0 && !mb_cancelled
                     ? cbm_fopen(mb_output_path, "rb")
                     : NULL;
    if (mbfp) {
        mb_record = detect_read_record(mbfp, '\n', &mb_oom, &mb_terminated);
        (void)fclose(mbfp);
    }
    if (mb_record) {
        size_t length = strlen(mb_record);
        if (length > 0 && mb_record[length - 1] == '\r') {
            mb_record[--length] = '\0';
        }
        if (detect_valid_object_id(mb_record)) {
            memcpy(merge_base, mb_record, length + 1U);
        }
    }
    free(mb_record);
    if (mb_output_path[0]) {
        (void)cbm_unlink(mb_output_path);
    }
    if (mb_cancelled || mb_run != 0 || mb_result.exit_code != 0 || mb_oom || !merge_base[0]) {
        free(direction);
        free(root_path);
        free(project);
        free(base_branch);
        free(scope);
        if (mb_cancelled) {
            return cbm_mcp_text_result("detect_changes cancelled for this request", true);
        }
        if (mb_run != 0) {
            return cbm_mcp_text_result(
                "git merge-base failed: the contained command could not complete", true);
        }
        return cbm_mcp_text_result(
            "git merge-base failed: base_branch has no common ancestor with HEAD", true);
    }

    /* Collect exact Git path records. `-z` disables C-style path quoting and
     * keeps embedded newlines intact. Diff and porcelain status stay separate:
     * diff emits bare paths, while status emits typed `XY destination` records
     * and an extra source record for renames/copies. */
    char **files = NULL;
    int file_count = 0;
    int file_cap = 0;
    bool changed_path_oom = false;
    bool changed_path_malformed = false;

    char diff_cmd[CBM_SZ_2K];
#ifdef _WIN32
    snprintf(diff_cmd, sizeof(diff_cmd),
             "git -c core.quotePath=false -C \"%s\" diff --name-only -z \"%s\" \"%s\" -- 2>NUL "
             "&& git -c core.quotePath=false -C \"%s\" diff --name-only -z -- 2>NUL",
             root_path, merge_base, head_oid, root_path);
#else
    snprintf(diff_cmd, sizeof(diff_cmd),
             "git -c core.quotePath=false -C '%s' diff --name-only -z '%s' '%s' -- 2>/dev/null "
             "&& git -c core.quotePath=false -C '%s' diff --name-only -z -- 2>/dev/null",
             root_path, merge_base, head_oid, root_path);
#endif
    char diff_output_path[CBM_SZ_2K] = {0};
    cbm_proc_result_t diff_result = {0};
    int diff_run =
        cbm_mcp_run_shell_command_cancellable(srv, diff_cmd, diff_output_path, &diff_result);
    bool diff_cancelled = diff_result.cancellation_requested || cbm_mcp_request_cancelled(srv);
    FILE *diff_fp = diff_run == 0 && diff_result.exit_code == 0 && !diff_cancelled
                        ? cbm_fopen(diff_output_path, "rb")
                        : NULL;
    bool diff_output_opened = diff_fp != NULL;
    if (diff_fp) {
        for (;;) {
            bool terminated = false;
            char *record = detect_read_record(diff_fp, '\0', &changed_path_oom, &terminated);
            if (!record) {
                break;
            }
            if (!terminated) {
                changed_path_malformed = true;
                free(record);
                break;
            }
            const char *project_path = detect_project_relative_path(record, git_prefix);
            if (project_path &&
                !detect_add_changed_path(&files, &file_count, &file_cap, project_path)) {
                changed_path_oom = true;
                free(record);
                break;
            }
            free(record);
        }
        (void)fclose(diff_fp);
    }
    if (diff_output_path[0]) {
        (void)cbm_unlink(diff_output_path);
    }
    if (diff_cancelled || diff_run != 0 || diff_result.exit_code != 0 || !diff_output_opened ||
        changed_path_oom || changed_path_malformed) {
        for (int i = 0; i < file_count; i++) {
            free(files[i]);
        }
        free(files);
        free(direction);
        free(root_path);
        free(project);
        free(base_branch);
        free(scope);
        if (diff_cancelled) {
            return cbm_mcp_text_result("detect_changes cancelled for this request", true);
        }
        if (changed_path_oom) {
            return cbm_mcp_text_result("out of memory while reading changed paths", true);
        }
        if (changed_path_malformed) {
            return cbm_mcp_text_result("git diff returned a malformed path record", true);
        }
        return cbm_mcp_text_result(diff_run != 0
                                       ? "git diff failed: the contained command could not complete"
                                       : "git diff failed while collecting changed paths",
                                   true);
    }

    char status_cmd[CBM_SZ_2K];
#ifdef _WIN32
    snprintf(status_cmd, sizeof(status_cmd),
             "git --no-optional-locks -c core.quotePath=false -C \"%s\" status "
             "--porcelain=v1 -z --untracked-files=all -- 2>NUL",
             root_path);
#else
    snprintf(status_cmd, sizeof(status_cmd),
             "git --no-optional-locks -c core.quotePath=false -C '%s' status "
             "--porcelain=v1 -z --untracked-files=all -- 2>/dev/null",
             root_path);
#endif
    char status_output_path[CBM_SZ_2K] = {0};
    cbm_proc_result_t status_result = {0};
    int status_run =
        cbm_mcp_run_shell_command_cancellable(srv, status_cmd, status_output_path, &status_result);
    bool status_cancelled = status_result.cancellation_requested || cbm_mcp_request_cancelled(srv);
    FILE *status_fp = status_run == 0 && status_result.exit_code == 0 && !status_cancelled
                          ? cbm_fopen(status_output_path, "rb")
                          : NULL;
    bool status_output_opened = status_fp != NULL;
    if (status_fp) {
        for (;;) {
            bool terminated = false;
            char *record = detect_read_record(status_fp, '\0', &changed_path_oom, &terminated);
            if (!record) {
                break;
            }
            size_t length = strlen(record);
            bool typed = terminated && length > PAIR_LEN + 1U && record[PAIR_LEN] == ' ';
            bool rename_or_copy = typed && (record[0] == 'R' || record[0] == 'C' ||
                                            record[1] == 'R' || record[1] == 'C');
            if (!typed) {
                changed_path_malformed = true;
                free(record);
                break;
            }
            const char *project_path =
                detect_project_relative_path(record + PAIR_LEN + 1U, git_prefix);
            if (project_path &&
                !detect_add_changed_path(&files, &file_count, &file_cap, project_path)) {
                changed_path_oom = true;
                free(record);
                break;
            }
            free(record);
            if (rename_or_copy) {
                bool source_terminated = false;
                char *source =
                    detect_read_record(status_fp, '\0', &changed_path_oom, &source_terminated);
                if (!source || !source_terminated || !source[0]) {
                    free(source);
                    changed_path_malformed = !changed_path_oom;
                    break;
                }
                free(source);
            }
        }
        (void)fclose(status_fp);
    }
    if (status_output_path[0]) {
        (void)cbm_unlink(status_output_path);
    }
    if (status_cancelled || status_run != 0 || status_result.exit_code != 0 ||
        !status_output_opened || changed_path_oom || changed_path_malformed) {
        for (int i = 0; i < file_count; i++) {
            free(files[i]);
        }
        free(files);
        free(direction);
        free(root_path);
        free(project);
        free(base_branch);
        free(scope);
        if (status_cancelled) {
            return cbm_mcp_text_result("detect_changes cancelled for this request", true);
        }
        if (changed_path_oom) {
            return cbm_mcp_text_result("out of memory while reading changed paths", true);
        }
        if (changed_path_malformed) {
            return cbm_mcp_text_result("git status returned a malformed path record", true);
        }
        return cbm_mcp_text_result(
            status_run != 0 ? "git status failed: the contained command could not complete"
                            : "git status failed while collecting changed paths",
            true);
    }
    if (file_count > 1) {
        qsort(files, (size_t)file_count, sizeof(*files), detect_changed_path_compare);
    }

    /* Per-symbol impact page size. Engine saturation makes the reported total
     * an explicit lower bound, while impact_offset continues every materialized
     * row without identifier truncation. */
    int imp_limit = cbm_mcp_get_int_arg(args, "limit", MCP_DEFAULT_IMPACT_LIMIT);
    if (imp_limit < 1) {
        imp_limit = 1;
    }
    if (imp_limit > MCP_BFS_LIMIT_MAX) {
        imp_limit = MCP_BFS_LIMIT_MAX;
    }
    int impact_offset = cbm_mcp_get_int_arg(args, "impact_offset", 0);
    if (impact_offset < 0) {
        impact_offset = 0;
    }
    int changed_limit = cbm_mcp_get_int_arg(args, "changed_limit", 20);
    int changed_offset = cbm_mcp_get_int_arg(args, "changed_offset", 0);
    if (changed_limit < 0) {
        changed_limit = 0;
    } else if (changed_limit > MCP_BFS_LIMIT_MAX) {
        changed_limit = MCP_BFS_LIMIT_MAX;
    }
    if (changed_offset < 0) {
        changed_offset = 0;
    }
    int module_limit = cbm_mcp_get_int_arg(args, "module_limit", 20);
    int module_offset = cbm_mcp_get_int_arg(args, "module_offset", 0);
    if (module_limit < 0) {
        module_limit = 0;
    } else if (module_limit > DETECT_MODCAP) {
        module_limit = DETECT_MODCAP;
    }
    if (module_offset < 0) {
        module_offset = 0;
    }
    int max_output_tokens = cbm_mcp_get_int_arg(args, "max_output_tokens", 3200);
    if (max_output_tokens < 128) {
        max_output_tokens = 128;
    } else if (max_output_tokens > 1000000) {
        max_output_tokens = 1000000;
    }
    char *impact_cursor_arg = cbm_mcp_get_string_arg(args, "impact_cursor");
    char *changed_cursor_arg = cbm_mcp_get_string_arg(args, "changed_cursor");
    char *module_cursor_arg = cbm_mcp_get_string_arg(args, "module_cursor");
    uint64_t detect_qhash =
        detect_walk_hash(detect_params_hash(project, base_branch, want_symbols ? "impact" : "files",
                                            direction, depth),
                         &walk_req);

    if (seed_req.list)
        detect_qhash = cursor_fnv1a64("|seeds:list", detect_qhash);
    if (seed_req.product)
        detect_qhash = cursor_fnv1a64("|seed_filter:product", detect_qhash);
    cbm_test_config_t *config = NULL;
    bool config_failed = false;
    if (seed_req.product) {
        CBMArena arena;
        cbm_arena_init_lazy(&arena, 4096);
        const char *name = seed_req.config_path[0] ? seed_req.config_path : ".codebase-memory.json";
        char *config_file = NULL;
        if (cbm_mcp_repo_path_is_absolute(name))
            config_file = cbm_arena_strdup(&arena, name);
        else {
            size_t a = strlen(root_path), b = strlen(name);
            if (a <= SIZE_MAX - b - 2) {
                config_file = cbm_arena_alloc(&arena, a + b + 2);
                if (config_file)
                    snprintf(config_file, a + b + 2, "%s/%s", root_path, name);
            }
        }
        config = config_file ? cbm_test_config_load(config_file, !seed_req.config_path[0]) : NULL;
        config_failed = !config;
        cbm_arena_destroy(&arena);
        detect_qhash = cursor_fnv1a64("|test-config:", detect_qhash);
        detect_qhash = cursor_fnv1a64(cbm_test_config_digest(config), detect_qhash);
    }

    /* Hunk line ranges (unified=0 diff), used to scope seed detection to the
     * actually-changed lines instead of every definition in a changed file.
     * If the hunk fetch fails, the graph stage seeds the whole file.
     *
     * Coordinate systems: `base...HEAD` hunks carry HEAD-side line numbers,
     * the worktree diff carries worktree-side ones, and node line ranges come
     * from the indexed snapshot. These agree while the index is fresh — the
     * watcher reindexes on HEAD movement and on a dirty tree — but a stale
     * index combined with insertions earlier in the file shifts the node lines
     * relative to the hunks and can mis-scope. The failure is bounded by
     * the whole-file fallback when every definition misses the hunks.
     * --relative keeps hunk paths in the same project-relative coordinates as
     * `files` when the project root is a repository subdirectory (#1951). */
    cbm_changed_hunk_t *hunks = NULL;
    int hunk_count = 0;
    if (!config_failed && (want_symbols || seed_req.list)) {
        char hunk_cmd[CBM_SZ_2K];
#ifdef _WIN32
        snprintf(hunk_cmd, sizeof(hunk_cmd),
                 "git -C \"%s\" diff --relative --unified=0 \"%s\" \"%s\" -- 2>NUL && "
                 "git -C \"%s\" diff --relative --unified=0 -- 2>NUL",
                 root_path, merge_base, head_oid, root_path);
#else
        snprintf(hunk_cmd, sizeof(hunk_cmd),
                 "git -C '%s' diff --relative --unified=0 '%s' '%s' -- 2>/dev/null && "
                 "git -C '%s' diff --relative --unified=0 -- 2>/dev/null",
                 root_path, merge_base, head_oid, root_path);
#endif
        char hunk_output_path[CBM_SZ_2K] = {0};
        cbm_proc_result_t hunk_result = {0};
        int hunk_run =
            cbm_mcp_run_shell_command_cancellable(srv, hunk_cmd, hunk_output_path, &hunk_result);
        bool hunk_cancelled = hunk_result.cancellation_requested || cbm_mcp_request_cancelled(srv);
        FILE *hfp = (!hunk_cancelled && hunk_run == 0 && hunk_result.exit_code == 0)
                        ? cbm_fopen(hunk_output_path, "rb")
                        : NULL;
        if (hfp) {
            (void)fseek(hfp, 0, SEEK_END);
            long hsz = ftell(hfp);
            if (hsz > 0) {
                (void)fseek(hfp, 0, SEEK_SET);
                char *hbuf = malloc((size_t)hsz + SKIP_ONE);
                if (hbuf) {
                    size_t hread = fread(hbuf, SKIP_ONE, (size_t)hsz, hfp);
                    hbuf[hread] = '\0';
                    enum { HUNK_CAP = 4096 };
                    hunks = safe_realloc(NULL, (size_t)HUNK_CAP * sizeof(cbm_changed_hunk_t));
                    hunk_count = cbm_parse_hunks(hbuf, hunks, HUNK_CAP);
                    /* A filled buffer means the diff was truncated: the hunks
                     * past the cap are gone, so files captured only partially
                     * would still look scoped and silently under-seed. Drop
                     * scoping for the whole request rather than under-report a
                     * large refactor — whole-file seeding is the safe side. */
                    if (hunk_count >= HUNK_CAP) {
                        cbm_log_info("detect_changes.hunks", "action", "scoping_disabled", "reason",
                                     "hunk_cap_reached");
                        free(hunks);
                        hunks = NULL;
                        hunk_count = 0;
                    }
                    free(hbuf);
                }
            }
            (void)fclose(hfp);
        }
        if (hunk_output_path[0]) {
            (void)cbm_unlink(hunk_output_path);
        }
    }

    const char *types[DETECT_WALK_TYPE_MAX];
    for (int i = 0; i < walk_req.type_count; i++) {
        types[i] = walk_req.types[i];
    }
    cbm_impact_policy_t policy = {.project = project,
                                  .edge_types = types,
                                  .edge_type_count = walk_req.type_count,
                                  .max_hops = walk_req.fixpoint ? 0 : depth};
    detect_graph_view_t graph = {0};
    detect_graph_t *graph_owner = NULL;
    if (config_failed) {
        graph.error = "config_invalid: could not read a valid project test configuration";
    } else if (want_symbols || seed_req.list) {
        detect_graph_request_t request = {
            .store = store,
            .project = project,
            .files = (const char *const *)files,
            .file_count = file_count,
            .hunks = hunks,
            .hunk_count = hunk_count,
            .product_config = config,
            .list_seeds = seed_req.list,
            .want_symbols = want_symbols,
            .direction = direction,
            .depth = depth,
            .bfs_limit = MCP_BFS_LIMIT_MAX,
            .policy = walk_req.active ? &policy : NULL,
            .via = walk_req.via,
        };
        graph_owner = cbm_rust_detect_graph(&request, &graph);
    }
    cbm_test_config_free(config);
    free(hunks);
    char walk_types_text[DETECT_WALK_TYPE_MAX * DETECT_WALK_TYPE_LEN] = "";
    detect_walk_types_text(&walk_req, walk_types_text, sizeof(walk_types_text));

    const bool engine_saturated = graph.saturated;
    const cbm_impact_walk_t *via_walk = graph.via_walk;
    const detect_module_row_t *modules = graph.modules;
    const int nmods = graph.module_count;
    const int module_overflow = graph.module_overflow;
    /* Overflow is represented as one explicit aggregate row. This is the exact
     * number of pageable rollup rows for the materialized impact set; its
     * relation becomes `gte` if traversal hit the engine ceiling. */
    int module_total = nmods + (module_overflow > 0 ? 1 : 0);
    const char *cursor_error = graph.error;
    char detect_snapshot[33] = "";
    bool detect_snapshot_complete = detect_snapshot_fingerprint(
        srv, root_path, head_oid, base_oid, merge_base, generation, files, file_count, graph.impacted,
        graph.impacted_count, modules, nmods, module_overflow, detect_snapshot);

    if (seed_req.list && graph_owner) {
        cbm_sha256_ctx hash;
        cbm_sha256_init(&hash);
        detect_snapshot_add_field(&hash, detect_snapshot);
        for (int i = 0; i < graph.seed_total; i++) {
            const detect_seed_row_t *row = &graph.seeds[i];
            detect_snapshot_add_field(&hash, row->qn);
            detect_snapshot_add_field(&hash, row->label);
            detect_snapshot_add_field(&hash, row->file);
            detect_snapshot_add_field(&hash, row->reason);
            char location[64];
            snprintf(location, sizeof(location), "%d:%d", row->start, row->end);
            detect_snapshot_add_field(&hash, location);
        }
        uint8_t digest[CBM_SHA256_DIGEST_LEN];
        static const char hex[] = "0123456789abcdef";
        cbm_sha256_final(&hash, digest);
        for (int i = 0; i < 16; i++) {
            detect_snapshot[i * 2] = hex[digest[i] >> 4];
            detect_snapshot[i * 2 + 1] = hex[digest[i] & 15];
        }
    }
    detect_cursor_t decoded_cursor = {0};
    bool cursor_supplied = seed_req.cursor[0] || (changed_cursor_arg && changed_cursor_arg[0]) ||
                           (impact_cursor_arg && impact_cursor_arg[0]) ||
                           (module_cursor_arg && module_cursor_arg[0]);
    if (!cursor_error && cursor_supplied && !detect_snapshot_complete) {
        cursor_error = "snapshot_unavailable: changed file bytes could not be fingerprinted — "
                       "rerun without the cursor after the files are readable";
    }
    if (!cursor_error && changed_cursor_arg && changed_cursor_arg[0]) {
        if (changed_offset != 0) {
            cursor_error = "cursor_params_mismatch: changed_cursor cannot be combined with a "
                           "nonzero changed_offset";
        } else {
            cursor_error = detect_cursor_decode(changed_cursor_arg, 'c', detect_snapshot,
                                                detect_qhash, &decoded_cursor);
            if (!cursor_error) {
                changed_offset = decoded_cursor.offset;
            }
        }
    }
    if (!cursor_error && impact_cursor_arg && impact_cursor_arg[0]) {
        if (impact_offset != 0) {
            cursor_error = "cursor_params_mismatch: impact_cursor cannot be combined with a "
                           "nonzero impact_offset";
        } else {
            cursor_error = detect_cursor_decode(impact_cursor_arg, 'i', detect_snapshot,
                                                detect_qhash, &decoded_cursor);
            if (!cursor_error) {
                impact_offset = decoded_cursor.offset;
            }
        }
    }
    if (!cursor_error && module_cursor_arg && module_cursor_arg[0]) {
        if (module_offset != 0) {
            cursor_error = "cursor_params_mismatch: module_cursor cannot be combined with a "
                           "nonzero module_offset";
        } else {
            cursor_error = detect_cursor_decode(module_cursor_arg, 'm', detect_snapshot,
                                                detect_qhash, &decoded_cursor);
            if (!cursor_error) {
                module_offset = decoded_cursor.offset;
            }
        }
    }
    if (!cursor_error && seed_req.cursor[0]) {
        if (seed_req.offset != 0)
            cursor_error =
                "cursor_params_mismatch: seed_cursor cannot be combined with a nonzero seed_offset";
        else {
            cursor_error = detect_cursor_decode(seed_req.cursor, 's', detect_snapshot, detect_qhash,
                                                &decoded_cursor);
            if (!cursor_error)
                seed_req.offset = decoded_cursor.offset;
        }
    }
    if (cursor_error) {
        cbm_rust_detect_graph_free(graph_owner);
        for (int i = 0; i < file_count; i++) {
            free(files[i]);
        }
        free(files);
        free(impact_cursor_arg);
        free(changed_cursor_arg);
        free(module_cursor_arg);
        free(direction);
        free(root_path);
        free(project);
        free(base_branch);
        free(scope);
        return cbm_mcp_text_result(cursor_error, true);
    }

    int seed_start = seed_req.offset < graph.seed_total ? seed_req.offset : graph.seed_total;
    int seed_returned = graph.seed_total - seed_start;
    if (seed_returned > seed_req.limit)
        seed_returned = seed_req.limit;
    int changed_start = changed_offset < file_count ? changed_offset : file_count;
    int changed_returned = file_count - changed_start;
    if (changed_returned > changed_limit) {
        changed_returned = changed_limit;
    }
    int module_start = module_offset < module_total ? module_offset : module_total;
    int module_returned = module_total - module_start;
    if (module_returned > module_limit) {
        module_returned = module_limit;
    }
    int imp_start = impact_offset < graph.impacted_count ? impact_offset : graph.impacted_count;
    int imp_returned = graph.impacted_count - imp_start;
    if (imp_returned > imp_limit) {
        imp_returned = imp_limit;
    }
    size_t output_budget_bytes =
        (size_t)max_output_tokens * (size_t)MCP_OUTPUT_BYTES_PER_TOKEN_ESTIMATE;
    bool output_budget_hit = false;
    bool output_budget_floor_exceeded = false;
    char *out_str = NULL;

render_detect_output:;
    bool seed_has_more = seed_req.list && seed_start + seed_returned < graph.seed_total;
    char seed_next_cursor[80] = "";
    if (seed_has_more && seed_returned > 0 && detect_snapshot_complete)
        detect_cursor_encode('s', detect_snapshot, detect_qhash, seed_start + seed_returned,
                             seed_next_cursor);
    const char *seed_continuation = seed_req.limit == 0
                                        ? "seed_continuation_requires_positive_limit"
                                        : "seed_continuation_requires_higher_budget";
    bool changed_has_more = changed_start + changed_returned < file_count;
    bool impacted_has_more = want_symbols && imp_start + imp_returned < graph.impacted_count;
    bool module_has_more = want_symbols && module_start + module_returned < module_total;
    bool response_truncated = engine_saturated || output_budget_hit || changed_has_more ||
                              impacted_has_more || module_has_more || seed_has_more;
    if (!legacy_json) {
        cbm_sb_t sb;
        cbm_sb_init(&sb);
        cbm_tree_scalar_str(&sb, "base", base_branch);
        if (merge_base[0]) {
            cbm_tree_scalar_str(&sb, "merge_base", merge_base);
        }
        cbm_tree_scalar_str(&sb, "direction", direction);
        if (walk_req.active) {
            cbm_tree_scalar_str(&sb, "edge_types", walk_types_text);
            cbm_tree_scalar_bool(&sb, "fixpoint", walk_req.fixpoint);
        }
        if (output_budget_hit) {
            cbm_tree_scalar_str(&sb, "truncation_reason", "output_budget");
            cbm_tree_scalar_int(&sb, "max_output_bytes", (long long)output_budget_bytes);
        }
        if (output_budget_floor_exceeded) {
            cbm_tree_scalar_bool(&sb, "output_budget_floor_exceeded", true);
        }
        if (engine_saturated) {
            cbm_tree_scalar_bool(&sb, "engine_saturated", true);
        }
        if (!detect_snapshot_complete) {
            cbm_tree_scalar_bool(&sb, "snapshot_cursor_unavailable", true);
        }
        /* Changed files are independently pageable: traversal still used every
         * file, so paging affects presentation only, never the graph answer. */
        cbm_tree_scalar_int(&sb, "changed_total", file_count);
        cbm_tree_scalar_int(&sb, "changed_returned", changed_returned);
        cbm_tree_scalar_bool(&sb, "changed_has_more", changed_has_more);
        if (changed_has_more && changed_returned > 0) {
            cbm_tree_scalar_int(&sb, "changed_next_offset", changed_start + changed_returned);
            if (detect_snapshot_complete) {
                char cursor[80];
                detect_cursor_encode('c', detect_snapshot, detect_qhash,
                                     changed_start + changed_returned, cursor);
                cbm_tree_scalar_str(&sb, "changed_next_cursor", cursor);
            }
        } else if (changed_has_more) {
            cbm_tree_scalar_bool(&sb,
                                 changed_limit == 0 ? "changed_continuation_requires_positive_limit"
                                                    : "changed_continuation_requires_higher_budget",
                                 true);
        }
        static const char *const changed_columns[] = {"path"};
        const char **changed_cells =
            changed_returned > 0 ? calloc((size_t)changed_returned, sizeof(*changed_cells)) : NULL;
        if (changed_returned == 0 || changed_cells) {
            for (int row = 0; row < changed_returned; row++) {
                changed_cells[row] = files[changed_start + row];
            }
            static const bool changed_string_columns[] = {true};
            static const bool changed_prefix_columns[] = {true};
            cbm_tree_table_rows_profiled(&sb, "changed_files", changed_returned, changed_columns, 1,
                                         changed_cells, changed_string_columns,
                                         changed_prefix_columns);
        } else {
            cbm_tree_table_header(&sb, "changed_files", 0, changed_columns, 1);
            cbm_tree_scalar_str(&sb, "changed_files_render_error", "out_of_memory");
        }
        free(changed_cells);
        cbm_tree_scalar_int(&sb, "seed_symbols", graph.seed_count);
        if (seed_req.list) {
            cbm_tree_scalar_int(&sb, "seed_total", graph.seed_total);
            cbm_tree_scalar_int(&sb, "seed_returned", seed_returned);
            cbm_tree_scalar_bool(&sb, "seed_has_more", seed_has_more);
            if (seed_has_more && seed_returned > 0) {
                cbm_tree_scalar_int(&sb, "seed_next_offset", seed_start + seed_returned);
                if (seed_next_cursor[0])
                    cbm_tree_scalar_str(&sb, "seed_next_cursor", seed_next_cursor);
            } else if (seed_has_more)
                cbm_tree_scalar_bool(&sb, seed_continuation, true);
            static const char *const columns[] = {"qn",    "label", "file",
                                                  "start", "end",   "seed_reason"};
            cbm_tree_table_header(&sb, "seeds", seed_returned, columns, 6);
            for (int i = seed_start; i < seed_start + seed_returned; i++) {
                const detect_seed_row_t *row = &graph.seeds[i];
                cbm_tree_row_begin(&sb);
                cbm_tree_cell_str(&sb, row->qn, true);
                cbm_tree_cell_str(&sb, row->label, false);
                cbm_tree_cell_str(&sb, row->file, false);
                cbm_tree_cell_int(&sb, row->start, false);
                cbm_tree_cell_int(&sb, row->end, false);
                cbm_tree_cell_str(&sb, row->reason, false);
                cbm_tree_row_end(&sb);
            }
        }
        if (want_symbols) {
            detect_emit_impacted_tree(&sb, graph.impacted, graph.impacted_count, imp_start,
                                      imp_returned, engine_saturated, via_walk);
            if (detect_snapshot_complete && imp_start + imp_returned < graph.impacted_count &&
                imp_returned > 0) {
                char cursor[80];
                detect_cursor_encode('i', detect_snapshot, detect_qhash, imp_start + imp_returned,
                                     cursor);
                cbm_tree_scalar_str(&sb, "impacted_next_cursor", cursor);
            }
            /* module rollup: independently pageable, while counts are still
             * computed from the complete impact set. */
            cbm_tree_scalar_int(&sb, "module_total", module_total);
            cbm_tree_scalar_str(&sb, "module_total_relation", engine_saturated ? "gte" : "eq");
            cbm_tree_scalar_int(&sb, "module_returned", module_returned);
            cbm_tree_scalar_bool(&sb, "module_has_more", module_has_more);
            if (module_has_more && module_returned > 0) {
                cbm_tree_scalar_int(&sb, "module_next_offset", module_start + module_returned);
                if (detect_snapshot_complete) {
                    char cursor[80];
                    detect_cursor_encode('m', detect_snapshot, detect_qhash,
                                         module_start + module_returned, cursor);
                    cbm_tree_scalar_str(&sb, "module_next_cursor", cursor);
                }
            } else if (module_has_more) {
                cbm_tree_scalar_bool(&sb,
                                     module_limit == 0
                                         ? "module_continuation_requires_positive_limit"
                                         : "module_continuation_requires_higher_budget",
                                     true);
            }
            static const char *const columns[] = {"module", "count"};
            const char **cells =
                module_returned > 0 ? calloc((size_t)module_returned * 2U, sizeof(*cells)) : NULL;
            char (*count_text)[32] =
                module_returned > 0 ? calloc((size_t)module_returned, sizeof(*count_text)) : NULL;
            if (module_returned == 0 || (cells && count_text)) {
                for (int row = 0; row < module_returned; row++) {
                    int j = module_start + row;
                    cells[(size_t)row * 2U] = j < nmods ? modules[j].name : "(other)";
                    snprintf(count_text[row], sizeof(count_text[row]), "%d",
                             j < nmods ? modules[j].count : module_overflow);
                    cells[(size_t)row * 2U + 1U] = count_text[row];
                }
                static const bool string_cols[] = {true, false};
                static const bool prefix_cols[] = {true, false};
                cbm_tree_table_rows_profiled(&sb, "impacted_modules", module_returned, columns, 2,
                                             cells, string_cols, prefix_cols);
            } else {
                cbm_tree_table_header(&sb, "impacted_modules", 0, columns, 2);
                cbm_tree_scalar_str(&sb, "module_render_error", "out_of_memory");
            }
            free(count_text);
            free(cells);
            if (engine_saturated) {
                cbm_tree_scalar_str(&sb, "hint",
                                    "impact hit the safety ceiling — narrow with a lower "
                                    "'depth' or a smaller diff");
            }
        }
        if (response_truncated) {
            cbm_tree_scalar_bool(&sb, "truncated", true);
        }
        out_str = cbm_sb_finish(&sb);
    } else {
        /* format:"json" = json-stringified tree: same model, structured. */
        yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
        yyjson_mut_val *root_obj = yyjson_mut_obj(doc);
        yyjson_mut_doc_set_root(doc, root_obj);
        yyjson_mut_obj_add_strcpy(doc, root_obj, "base", base_branch);
        if (merge_base[0]) {
            yyjson_mut_obj_add_strcpy(doc, root_obj, "merge_base", merge_base);
        }
        yyjson_mut_obj_add_strcpy(doc, root_obj, "direction", direction);
        if (walk_req.active) {
            yyjson_mut_val *walk_types = yyjson_mut_arr(doc);
            for (int i = 0; i < walk_req.type_count; i++) {
                yyjson_mut_arr_add_strcpy(doc, walk_types, walk_req.types[i]);
            }
            yyjson_mut_obj_add_val(doc, root_obj, "edge_types", walk_types);
            yyjson_mut_obj_add_bool(doc, root_obj, "fixpoint", walk_req.fixpoint);
        }
        if (output_budget_hit) {
            yyjson_mut_obj_add_str(doc, root_obj, "truncation_reason", "output_budget");
            yyjson_mut_obj_add_uint(doc, root_obj, "max_output_bytes", output_budget_bytes);
        }
        if (output_budget_floor_exceeded) {
            yyjson_mut_obj_add_bool(doc, root_obj, "output_budget_floor_exceeded", true);
        }
        if (engine_saturated) {
            yyjson_mut_obj_add_bool(doc, root_obj, "engine_saturated", true);
        }
        if (!detect_snapshot_complete) {
            yyjson_mut_obj_add_bool(doc, root_obj, "snapshot_cursor_unavailable", true);
        }
        yyjson_mut_obj_add_int(doc, root_obj, "changed_total", file_count);
        yyjson_mut_obj_add_int(doc, root_obj, "changed_returned", changed_returned);
        yyjson_mut_obj_add_bool(doc, root_obj, "changed_has_more", changed_has_more);
        if (changed_has_more && changed_returned > 0) {
            yyjson_mut_obj_add_int(doc, root_obj, "changed_next_offset",
                                   changed_start + changed_returned);
            if (detect_snapshot_complete) {
                char cursor[80];
                detect_cursor_encode('c', detect_snapshot, detect_qhash,
                                     changed_start + changed_returned, cursor);
                yyjson_mut_obj_add_strcpy(doc, root_obj, "changed_next_cursor", cursor);
            }
        } else if (changed_has_more) {
            yyjson_mut_obj_add_bool(doc, root_obj,
                                    changed_limit == 0
                                        ? "changed_continuation_requires_positive_limit"
                                        : "changed_continuation_requires_higher_budget",
                                    true);
        }
        yyjson_mut_val *cf = yyjson_mut_arr(doc);
        for (int i = changed_start; i < changed_start + changed_returned; i++) {
            yyjson_mut_arr_add_strcpy(doc, cf, files[i]);
        }
        yyjson_mut_obj_add_val(doc, root_obj, "changed_files", cf);
        yyjson_mut_obj_add_int(doc, root_obj, "seed_symbols", graph.seed_count);
        if (seed_req.list) {
            yyjson_mut_obj_add_int(doc, root_obj, "seed_total", graph.seed_total);
            yyjson_mut_obj_add_int(doc, root_obj, "seed_returned", seed_returned);
            yyjson_mut_obj_add_bool(doc, root_obj, "seed_has_more", seed_has_more);
            if (seed_has_more && seed_returned > 0) {
                yyjson_mut_obj_add_int(doc, root_obj, "seed_next_offset",
                                       seed_start + seed_returned);
                if (seed_next_cursor[0])
                    yyjson_mut_obj_add_strcpy(doc, root_obj, "seed_next_cursor", seed_next_cursor);
            } else if (seed_has_more)
                yyjson_mut_obj_add_bool(doc, root_obj, seed_continuation, true);
            yyjson_mut_val *seed_array = yyjson_mut_arr(doc);
            for (int i = seed_start; i < seed_start + seed_returned; i++) {
                const detect_seed_row_t *row = &graph.seeds[i];
                yyjson_mut_val *item = yyjson_mut_obj(doc);
                yyjson_mut_obj_add_strcpy(doc, item, "qn", row->qn);
                yyjson_mut_obj_add_strcpy(doc, item, "label", row->label);
                yyjson_mut_obj_add_strcpy(doc, item, "file", row->file);
                yyjson_mut_obj_add_int(doc, item, "start", row->start);
                yyjson_mut_obj_add_int(doc, item, "end", row->end);
                yyjson_mut_obj_add_strcpy(doc, item, "seed_reason", row->reason);
                yyjson_mut_arr_add_val(seed_array, item);
            }
            yyjson_mut_obj_add_val(doc, root_obj, "seeds", seed_array);
        }
        yyjson_mut_obj_add_int(doc, root_obj, "impacted_total", graph.impacted_count);
        yyjson_mut_obj_add_str(doc, root_obj, "impacted_total_relation",
                               engine_saturated ? "gte" : "eq");
        yyjson_mut_obj_add_int(doc, root_obj, "impacted_shown", imp_returned);
        yyjson_mut_val *imp = yyjson_mut_arr(doc);
        for (int i = imp_start; i < imp_start + imp_returned; i++) {
            const cbm_node_hop_t *row = &graph.impacted[i];
            yyjson_mut_val *o = yyjson_mut_obj(doc);
            yyjson_mut_obj_add_strcpy(
                doc, o, "qn",
                row->node.qualified_name ? row->node.qualified_name : "");
            yyjson_mut_obj_add_strcpy(
                doc, o, "label", row->node.label ? row->node.label : "");
            yyjson_mut_obj_add_strcpy(
                doc, o, "file",
                row->node.file_path ? row->node.file_path : "");
            yyjson_mut_obj_add_int(doc, o, "hop", row->hop);
            if (via_walk) {
                const char *via_qn = "";
                const char *via_edge = "";
                detect_walk_via(via_walk, row->node.id, &via_qn, &via_edge);
                yyjson_mut_obj_add_strcpy(doc, o, "via_qn", via_qn);
                yyjson_mut_obj_add_strcpy(doc, o, "via_edge", via_edge);
            }
            yyjson_mut_arr_add_val(imp, o);
        }
        yyjson_mut_obj_add_val(doc, root_obj, "impacted", imp);
        yyjson_mut_obj_add_bool(doc, root_obj, "impacted_has_more", impacted_has_more);
        if (impacted_has_more && imp_returned > 0) {
            yyjson_mut_obj_add_int(doc, root_obj, "impacted_next_offset", imp_start + imp_returned);
            if (detect_snapshot_complete) {
                char cursor[80];
                detect_cursor_encode('i', detect_snapshot, detect_qhash, imp_start + imp_returned,
                                     cursor);
                yyjson_mut_obj_add_strcpy(doc, root_obj, "impacted_next_cursor", cursor);
            }
        } else if (impacted_has_more) {
            yyjson_mut_obj_add_bool(doc, root_obj, "impacted_continuation_requires_higher_budget",
                                    true);
        }
        /* Model parity with the tree encoding: complete totals, paged rows. */
        if (want_symbols) {
            yyjson_mut_obj_add_int(doc, root_obj, "module_total", module_total);
            yyjson_mut_obj_add_str(doc, root_obj, "module_total_relation",
                                   engine_saturated ? "gte" : "eq");
            yyjson_mut_obj_add_int(doc, root_obj, "module_returned", module_returned);
            yyjson_mut_obj_add_bool(doc, root_obj, "module_has_more", module_has_more);
            if (module_has_more && module_returned > 0) {
                yyjson_mut_obj_add_int(doc, root_obj, "module_next_offset",
                                       module_start + module_returned);
                if (detect_snapshot_complete) {
                    char cursor[80];
                    detect_cursor_encode('m', detect_snapshot, detect_qhash,
                                         module_start + module_returned, cursor);
                    yyjson_mut_obj_add_strcpy(doc, root_obj, "module_next_cursor", cursor);
                }
            } else if (module_has_more) {
                yyjson_mut_obj_add_bool(doc, root_obj,
                                        module_limit == 0
                                            ? "module_continuation_requires_positive_limit"
                                            : "module_continuation_requires_higher_budget",
                                        true);
            }
            yyjson_mut_val *rollup = yyjson_mut_arr(doc);
            for (int j = module_start; j < module_start + module_returned; j++) {
                yyjson_mut_val *o = yyjson_mut_obj(doc);
                if (j < nmods) {
                    yyjson_mut_obj_add_strcpy(doc, o, "module", modules[j].name);
                    yyjson_mut_obj_add_int(doc, o, "count", modules[j].count);
                } else {
                    yyjson_mut_obj_add_str(doc, o, "module", "(other)");
                    yyjson_mut_obj_add_int(doc, o, "count", module_overflow);
                }
                yyjson_mut_arr_add_val(rollup, o);
            }
            yyjson_mut_obj_add_val(doc, root_obj, "impacted_modules", rollup);
        }
        yyjson_mut_obj_add_bool(doc, root_obj, "truncated", response_truncated);
        out_str = cbm_mcp_yy_doc_to_str(doc);
        yyjson_mut_doc_free(doc);
    }

    /* Exact serialized-size check with semantic reductions only. Low-value
     * rollups and file names yield as whole sections before graph rows. The
     * continuations above remain valid even when a requested page is omitted
     * by this soft budget. */
    if (out_str && strlen(out_str) > output_budget_bytes) {
        output_budget_hit = true;
        if (module_returned > 0) {
            module_returned = 0;
        } else if (changed_returned > 0) {
            changed_returned = 0;
        } else if (seed_returned > 0) {
            seed_returned--;
        } else if (imp_returned > 0) {
            /* Prefix-directory activation can make N compact rows smaller
             * than N-1 direct rows. Probe every smaller whole-row prefix so
             * the response retains the largest page that actually fits. */
            imp_returned--;
        } else if (!output_budget_floor_exceeded) {
            output_budget_floor_exceeded = true;
        } else {
            free(out_str);
            out_str = NULL;
            if (!legacy_json) {
                cbm_sb_t floor;
                cbm_sb_init(&floor);
                cbm_tree_scalar_str(&floor, "truncation_reason", "output_budget");
                cbm_tree_scalar_bool(&floor, "truncated", true);
                cbm_tree_scalar_bool(&floor, "output_budget_floor_exceeded", true);
                if (engine_saturated) {
                    cbm_tree_scalar_bool(&floor, "engine_saturated", true);
                }
                cbm_tree_scalar_int(&floor, "max_output_bytes", (long long)output_budget_bytes);
                cbm_tree_scalar_str(&floor, "hint",
                                    "mandatory detect_changes metadata exceeds the budget; raise "
                                    "max_output_tokens (no path or identifier was sliced)");
                out_str = cbm_sb_finish(&floor);
            } else {
                yyjson_mut_doc *floor_doc = yyjson_mut_doc_new(NULL);
                yyjson_mut_val *floor = yyjson_mut_obj(floor_doc);
                yyjson_mut_doc_set_root(floor_doc, floor);
                yyjson_mut_obj_add_str(floor_doc, floor, "truncation_reason", "output_budget");
                yyjson_mut_obj_add_bool(floor_doc, floor, "truncated", true);
                yyjson_mut_obj_add_bool(floor_doc, floor, "output_budget_floor_exceeded", true);
                if (engine_saturated) {
                    yyjson_mut_obj_add_bool(floor_doc, floor, "engine_saturated", true);
                }
                yyjson_mut_obj_add_uint(floor_doc, floor, "max_output_bytes", output_budget_bytes);
                yyjson_mut_obj_add_str(
                    floor_doc, floor, "hint",
                    "mandatory detect_changes metadata exceeds the budget; raise "
                    "max_output_tokens (no path or identifier was sliced)");
                out_str = cbm_mcp_yy_doc_to_str(floor_doc);
                yyjson_mut_doc_free(floor_doc);
            }
            goto detect_output_done;
        }
        free(out_str);
        out_str = NULL;
        goto render_detect_output;
    }

detect_output_done:

    cbm_rust_detect_graph_free(graph_owner);
    for (int i = 0; i < file_count; i++) {
        free(files[i]);
    }
    free(files);
    free(impact_cursor_arg);
    free(changed_cursor_arg);
    free(module_cursor_arg);
    free(direction);
    free(root_path);
    free(project);
    free(base_branch);
    free(scope);

    char *result = cbm_mcp_text_result(out_str, false);
    free(out_str);
    return result;
}
