/*
 * mcp_search_code.c — MCP tool: search_code.
 */
#include "mcp/mcp_private.h"

#define MCP_SEARCH_OUTPUT_MAX ((size_t)64U * 1024U * 1024U)
#define MCP_SEARCH_SCAN_TIMEOUT_MS ((uint64_t)30000U)

/* ── search_code v2: graph-augmented code search ─────────────── */

static bool set_search_result_identity(search_result_t *result, const cbm_node_t *node);
static bool append_search_match_line(search_result_t *result, int line);

static void free_grep_matches(grep_match_t *matches, int count) {
    if (!matches) {
        return;
    }
    for (int i = 0; i < count; i++) {
        free(matches[i].file);
    }
    free(matches);
}

static void free_search_results(search_result_t *results, int count) {
    if (!results) {
        return;
    }
    for (int i = 0; i < count; i++) {
        free(results[i].qualified_name);
        free(results[i].file);
        free(results[i].match_lines);
    }
    free(results);
}

enum { MAX_LINE_SPAN = 999999 };

static const cbm_mcp_search_code_attribution_t *search_code_attribution;

void cbm_mcp_set_search_code_attribution(const cbm_mcp_search_code_attribution_t *reader) {
    search_code_attribution = reader;
}

static cbm_mcp_search_code_degrees_fn search_code_degrees_reader;

void cbm_mcp_set_search_code_degrees_reader(cbm_mcp_search_code_degrees_fn reader) {
    search_code_degrees_reader = reader;
}

static bool search_code_read_degrees(cbm_store_t *store, const int64_t *ids, int count,
                                     int *in_degrees, int *out_degrees) {
    /* The C degree query fits at most 2047 bindings in its placeholder
     * buffer. Keep larger requests on the same implementation during parity. */
    const int native_batch_limit = CBM_SZ_4K / 2 - 1;
    if (search_code_degrees_reader && count <= native_batch_limit &&
        search_code_degrees_reader(cbm_store_get_db(store), ids, count, in_degrees, out_degrees)) {
        cbm_log_debug("search_code.degrees", "backend", "rust");
        return true;
    }
    return cbm_store_batch_count_degrees(store, ids, count, "CALLS", in_degrees, out_degrees) ==
           CBM_STORE_OK;
}

/* A file_pattern containing '/' is matched against the whole repo-relative path, like
 * search_graph's file_pattern: '*' and '**' match any run of characters including '/', a
 * '**' followed by '/' also matches zero directories, '?' matches one character, and a
 * pattern without wildcards is a substring match. Portable (no fnmatch on Windows) and
 * linear: every '*' is equivalent, so one backtrack point suffices. */
static bool search_code_path_glob_match(const char *pat, const char *path) {
    if (!strpbrk(pat, "*?")) {
        return strstr(path, pat) != NULL;
    }
    const char *star_pat = NULL;
    const char *star_path = NULL;
    for (;;) {
        if (*pat == '*') {
            const char *run = pat;
            while (*pat == '*') {
                pat++;
            }
            if (pat - run > SKIP_ONE && *pat == '/') {
                pat++;
            }
            star_pat = pat;
            star_path = path;
        } else if (*path && (*pat == '?' || *pat == *path)) {
            pat++;
            path++;
        } else if (!*pat && !*path) {
            return true;
        } else if (star_pat && *star_path) {
            pat = star_pat;
            path = ++star_path;
        } else {
            return false;
        }
    }
}

/* Moving an arbitrary file_pattern ahead of Select-String is not generally results-preserving:
 * the current Windows path applies PowerShell -like to the full MatchInfo.Path, while POSIX
 * delegates glob semantics to grep --include. Restrict the Windows optimization to plain suffix
 * globs whose meaning cannot depend on path separator normalization or directory components. The
 * original post-scan filter remains in place as a second guard. */
bool cbm_search_code_file_pattern_can_prefilter(const char *file_pattern) {
    if (!file_pattern || file_pattern[0] != '*' || file_pattern[1] != '.' ||
        file_pattern[2] == '\0') {
        return false;
    }
    for (const unsigned char *p = (const unsigned char *)file_pattern + 2; *p; p++) {
        if (!((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') || (*p >= '0' && *p <= '9') ||
              *p == '.' || *p == '_' || *p == '-')) {
            return false;
        }
    }
    return true;
}

bool cbm_search_code_windows_path_matches_prefilter(const char *path, const char *file_pattern) {
    if (!path || !cbm_search_code_file_pattern_can_prefilter(file_pattern)) {
        return false;
    }

    const char *suffix = file_pattern + 1;
    size_t path_len = strlen(path);
    size_t suffix_len = strlen(suffix);
    if (path_len < suffix_len) {
        return false;
    }

    const unsigned char *candidate = (const unsigned char *)path + path_len - suffix_len;
    const unsigned char *expected = (const unsigned char *)suffix;
    for (size_t i = 0; i < suffix_len; i++) {
        unsigned char left = candidate[i];
        unsigned char right = expected[i];
        if (left >= 'A' && left <= 'Z') {
            left = (unsigned char)(left - 'A' + 'a');
        }
        if (right >= 'A' && right <= 'Z') {
            right = (unsigned char)(right - 'A' + 'a');
        }
        if (left != right) {
            return false;
        }
    }
    return true;
}

/* Build the grep/search command string based on scoped vs recursive mode.
 * On Windows, uses PowerShell Select-String with tab-delimited output.
 * On POSIX, uses grep with colon-delimited output. */
/* Windows PowerShell 5.1 encodes stdout for a native-process pipe in the
 * console OEM codepage, so any character the inherited CP cannot carry
 * (Cyrillic under CP437/850, etc.) degrades to '?' before it ever reaches
 * collect_grep_matches — and WHETHER it degrades depends on the console the
 * server happened to inherit. Pin the pipe to UTF-8 inside every generated
 * command so raw search content is codepage-independent. (The read side is
 * already safe: Select-String decodes BOM-less UTF-8 via .NET StreamReader
 * defaults.) */
#define CBM_PS_UTF8_PRELUDE "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; "

void cbm_search_code_build_grep_cmd(char *cmd, size_t cmd_sz, bool use_regex, bool scoped,
                                    const char *file_pattern, const char *tmpfile,
                                    const char *filelist, const char *root_path) {
#ifdef _WIN32
    const char *sm = use_regex ? "" : " -SimpleMatch";
    if (scoped) {
        if (file_pattern) {
            snprintf(
                cmd, cmd_sz,
                "powershell -Command \"" CBM_PS_UTF8_PRELUDE
                "$pat = Get-Content -Encoding UTF8 -LiteralPath '%s'; "
                "Get-Content -Encoding UTF8 -LiteralPath '%s' | ForEach-Object { Select-String "
                "-LiteralPath $_ -Pattern $pat%s "
                "-ErrorAction Stop }"
                " | Where-Object { $_.Path -like '*%s' }"
                " | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }\"",
                tmpfile, filelist, sm, file_pattern);
        } else {
            snprintf(
                cmd, cmd_sz,
                "powershell -Command \"" CBM_PS_UTF8_PRELUDE
                "$pat = Get-Content -Encoding UTF8 -LiteralPath '%s'; "
                "Get-Content -Encoding UTF8 -LiteralPath '%s' | ForEach-Object { Select-String "
                "-LiteralPath $_ -Pattern $pat%s "
                "-ErrorAction Stop }"
                " | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }\"",
                tmpfile, filelist, sm);
        }
    } else {
        if (file_pattern) {
            snprintf(
                cmd, cmd_sz,
                "powershell -Command \"" CBM_PS_UTF8_PRELUDE
                "Get-ChildItem -Recurse -Path '%s\\*' -Include '%s' -File "
                "-ErrorAction SilentlyContinue"
                " | Select-String -Pattern (Get-Content -Encoding UTF8 -LiteralPath '%s')%s "
                "-ErrorAction Stop"
                " | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }\"",
                root_path, file_pattern, tmpfile, sm);
        } else {
            snprintf(
                cmd, cmd_sz,
                "powershell -Command \"" CBM_PS_UTF8_PRELUDE
                "Get-ChildItem -Recurse -Path '%s\\*' -File -ErrorAction "
                "SilentlyContinue"
                " | Select-String -Pattern (Get-Content -Encoding UTF8 -LiteralPath '%s')%s "
                "-ErrorAction Stop"
                " | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }\"",
                root_path, tmpfile, sm);
        }
    }
#else
    const char *flag = use_regex ? "-E" : "-F";
    if (scoped) {
        /* file_pattern was already applied to the canonical file list in C.
         * Keep this scan compatible with BusyBox grep, which has no GNU
         * --include option (the shipped Alpine/static runtime). */
        snprintf(cmd, cmd_sz,
                 "xargs -0 sh -c 'pat=$1; shift; if [ \"$#\" -eq 0 ]; then exit 0; fi; "
                 "grep -Hn %s -f \"$pat\" -- \"$@\"; rc=$?; if [ \"$rc\" -eq 1 ]; then "
                 "exit 0; fi; if [ \"$rc\" -ne 0 ]; then exit 255; fi; exit 0' sh '%s' "
                 "< '%s' 2>/dev/null",
                 flag, tmpfile, filelist);
    } else {
        /* Do not pipe discovery directly into sort/xargs: POSIX sh reports only
         * the final pipeline command, which can hide a partial find or failed
         * sort behind a successful grep. Materialize the NUL list in the
         * request-private scratch file and check each producer before scanning.
         * The xargs wrapper's zero-argument guard also makes empty discovery
         * succeed on both GNU (runs once) and BSD (runs zero times) xargs. */
        if (file_pattern) {
            snprintf(cmd, cmd_sz,
                     "fl='%s'; find '%s' -type f -name '%s' -print0 > \"$fl\" 2>/dev/null; "
                     "rc=$?; if [ \"$rc\" -ne 0 ]; then exit \"$rc\"; fi; "
                     "LC_ALL=C sort -z -o \"$fl\" \"$fl\" 2>/dev/null; rc=$?; "
                     "if [ \"$rc\" -ne 0 ]; then exit \"$rc\"; fi; "
                     "xargs -0 sh -c 'pat=$1; shift; if [ \"$#\" -eq 0 ]; then exit 0; fi; "
                     "grep -Hn %s -f \"$pat\" -- \"$@\"; rc=$?; if [ \"$rc\" -eq 1 ]; then "
                     "exit 0; fi; if [ \"$rc\" -ne 0 ]; then exit 255; fi; exit 0' sh '%s' "
                     "< \"$fl\" 2>/dev/null",
                     filelist, root_path, file_pattern, flag, tmpfile);
        } else {
            snprintf(cmd, cmd_sz,
                     "fl='%s'; find '%s' -type f -print0 > \"$fl\" 2>/dev/null; rc=$?; "
                     "if [ \"$rc\" -ne 0 ]; then exit \"$rc\"; fi; "
                     "LC_ALL=C sort -z -o \"$fl\" \"$fl\" 2>/dev/null; rc=$?; "
                     "if [ \"$rc\" -ne 0 ]; then exit \"$rc\"; fi; "
                     "xargs -0 sh -c 'pat=$1; shift; if [ \"$#\" -eq 0 ]; then exit 0; fi; "
                     "grep -Hn %s -f \"$pat\" -- \"$@\"; rc=$?; if [ \"$rc\" -eq 1 ]; then "
                     "exit 0; fi; if [ \"$rc\" -ne 0 ]; then exit 255; fi; exit 0' sh '%s' "
                     "< \"$fl\" 2>/dev/null",
                     filelist, root_path, flag, tmpfile);
        }
    }
#endif
}

/* Strip root path prefix from a file path. */
static const char *strip_root_prefix(const char *path, const char *root, size_t root_len) {
    if (strncmp(path, root, root_len) != 0) {
        return path;
    }
    const char *p = path + root_len;
    if (*p == '/') {
        p++;
    }
    return p;
}

static bool search_match_bounds(const char *content, const char *pattern, bool use_regex,
                                const cbm_regex_t *compiled_regex, size_t *start_out,
                                size_t *end_out) {
    if (!content || !pattern || !start_out || !end_out) {
        return false;
    }
    if (!use_regex) {
        const char *match = strstr(content, pattern);
        if (!match) {
            return false;
        }
        *start_out = (size_t)(match - content);
        *end_out = *start_out + strlen(pattern);
        return true;
    }
    if (!compiled_regex) {
        return false;
    }
    cbm_regmatch_t match = {.rm_so = -1, .rm_eo = -1};
    if (cbm_regexec(compiled_regex, content, 1, &match, 0) != CBM_REG_OK || match.rm_so < 0 ||
        match.rm_eo < match.rm_so) {
        return false;
    }
    *start_out = (size_t)match.rm_so;
    *end_out = (size_t)match.rm_eo;
    return true;
}

static bool search_utf8_continuation_byte(unsigned char byte) {
    return (byte & 0xC0U) == 0x80U;
}

/* A continuation-shaped byte is not necessarily part of valid UTF-8. Adjust
 * paging only when a complete sequence actually spans the requested boundary;
 * malformed bytes remain independently addressable original source bytes. */
static size_t search_utf8_page_start(const char *content, size_t total, size_t start) {
    if (start >= total || !search_utf8_continuation_byte((unsigned char)content[start])) {
        return start;
    }
    size_t earliest = start > 3U ? start - 3U : 0U;
    for (size_t candidate = start; candidate > earliest;) {
        candidate--;
        if (search_utf8_continuation_byte((unsigned char)content[candidate])) {
            continue;
        }
        size_t sequence = cbm_mcp_utf8_sequence_len((const unsigned char *)content + candidate,
                                                    (const unsigned char *)content + total);
        if (sequence > 1U && candidate + sequence > start) {
            return candidate + sequence;
        }
        break;
    }
    return start;
}

static size_t search_utf8_page_end(const char *content, size_t total, size_t end) {
    if (end >= total || !search_utf8_continuation_byte((unsigned char)content[end])) {
        return end;
    }
    size_t earliest = end > 3U ? end - 3U : 0U;
    for (size_t candidate = end; candidate > earliest;) {
        candidate--;
        if (search_utf8_continuation_byte((unsigned char)content[candidate])) {
            continue;
        }
        size_t sequence = cbm_mcp_utf8_sequence_len((const unsigned char *)content + candidate,
                                                    (const unsigned char *)content + total);
        if (sequence > 1U && candidate + sequence > end) {
            return candidate;
        }
        break;
    }
    return end;
}

/* Select one bounded raw-line preview. By default it contains the complete
 * match whenever the match itself fits. An explicit content offset pages the
 * original line independently of the raw-row cursor. Boundaries inside valid
 * UTF-8 code points are adjusted and reported; malformed bytes remain exactly
 * addressable and are reversibly encoded by the shared output boundary. */
static void search_raw_preview(grep_match_t *match, const char *content,
                               bool raw_content_offset_set, size_t raw_content_offset,
                               bool match_known, size_t match_start, size_t match_end) {
    const size_t preview_capacity = sizeof(match->content) - SKIP_ONE;
    size_t total = strlen(content);
    size_t start = 0;
    if (raw_content_offset_set) {
        start = raw_content_offset < total ? raw_content_offset : total;
    } else if (match_known && total > preview_capacity) {
        size_t match_length = match_end - match_start;
        if (match_length >= preview_capacity) {
            start = match_start;
        } else {
            size_t lead = (preview_capacity - match_length) / 2U;
            start = match_start > lead ? match_start - lead : 0;
            if (start + preview_capacity > total) {
                start = total - preview_capacity;
            }
        }
    }
    start = search_utf8_page_start(content, total, start);

    size_t remaining = total - start;
    size_t returned = remaining < preview_capacity ? remaining : preview_capacity;
    size_t end = start + returned;
    if (end < total) {
        end = search_utf8_page_end(content, total, end);
    }
    returned = end - start;
    memcpy(match->content, content + start, returned);
    match->content[returned] = '\0';
    match->content_start_byte = start;
    match->content_returned_bytes = returned;
    match->content_total_bytes = total;
    match->match_start_byte = match_start;
    match->match_end_byte = match_end;
    match->match_known = match_known;
    match->content_truncated = start > 0 || end < total;
}

/* Find the tightest node containing a line in a file. Returns index or -1. */
static int find_tightest_node(cbm_node_t *nodes, int count, int line) {
    int best = CBM_NOT_FOUND;
    int best_span = MAX_LINE_SPAN;
    for (int j = 0; j < count; j++) {
        if (nodes[j].start_line <= line && nodes[j].end_line >= line) {
            int span = nodes[j].end_line - nodes[j].start_line;
            const char *candidate_qn = nodes[j].qualified_name ? nodes[j].qualified_name : "";
            const char *best_qn =
                best >= 0 && nodes[best].qualified_name ? nodes[best].qualified_name : "";
            bool stable_tie_winner =
                span == best_span &&
                (best < 0 || strcmp(candidate_qn, best_qn) < 0 ||
                 (strcmp(candidate_qn, best_qn) == 0 && nodes[j].id < nodes[best].id));
            if (span < best_span || stable_tie_winner) {
                best = j;
                best_span = span;
            }
        }
    }
    return best;
}

static bool set_search_result_identity(search_result_t *result, const cbm_node_t *node) {
    result->qualified_name = cbm_mcp_heap_strdup(node->qualified_name ? node->qualified_name : "");
    result->file = cbm_mcp_heap_strdup(node->file_path ? node->file_path : "");
    if (!result->qualified_name || !result->file) {
        free(result->qualified_name);
        free(result->file);
        result->qualified_name = NULL;
        result->file = NULL;
        return false;
    }
    result->node_id = node->id;
    snprintf(result->label, sizeof(result->label), "%s", node->label ? node->label : "");
    result->start_line = node->start_line;
    result->end_line = node->end_line;
    return true;
}

static bool append_search_match_line(search_result_t *result, int line) {
    enum { SEARCH_MATCH_LINES_RETAINED = 500 };
    if (result->match_count == INT_MAX) {
        return false;
    }
    result->match_count++;
    result->last_match_line = line;
    if (result->match_stored_count >= SEARCH_MATCH_LINES_RETAINED) {
        return true;
    }
    if (result->match_stored_count >= result->match_capacity) {
        int next_capacity = result->match_capacity > 0 ? result->match_capacity * PAIR_LEN : 8;
        if (next_capacity > SEARCH_MATCH_LINES_RETAINED) {
            next_capacity = SEARCH_MATCH_LINES_RETAINED;
        }
        if (next_capacity < result->match_capacity ||
            (size_t)next_capacity > SIZE_MAX / sizeof(*result->match_lines)) {
            return false;
        }
        int *grown = realloc(result->match_lines, (size_t)next_capacity * sizeof(*grown));
        if (!grown) {
            return false;
        }
        result->match_lines = grown;
        result->match_capacity = next_capacity;
    }
    result->match_lines[result->match_stored_count++] = line;
    return true;
}

/* Node id -> index into the search result array, so merging a hit into its
 * node's result is O(1). Finding it by scanning every result so far made a
 * common pattern quadratic: `def ` on django is 33,672 hits against a result
 * list that grows to tens of thousands. Open addressing over a power-of-two
 * table; a slot stores index + 1, so 0 is free and no node id is reserved. */
typedef struct {
    int64_t *ids;
    int *slots;
    int capacity;
    int count;
} search_result_index_t;

enum { SEARCH_RESULT_INDEX_MIN_CAPACITY = 64 };

static uint32_t search_result_index_hash(int64_t id, int capacity) {
    uint64_t mixed = (uint64_t)id * UINT64_C(0x9E3779B97F4A7C15);
    return (uint32_t)(mixed >> 32) & (uint32_t)(capacity - 1);
}

static void search_result_index_free(search_result_index_t *index) {
    cbm_free(CBM_MEM_CLASS_OTHER, index->ids);
    cbm_free(CBM_MEM_CLASS_OTHER, index->slots);
    memset(index, 0, sizeof(*index));
}

static int search_result_index_find(const search_result_index_t *index, int64_t id) {
    if (index->capacity == 0) {
        return CBM_NOT_FOUND;
    }
    uint32_t at = search_result_index_hash(id, index->capacity);
    while (index->slots[at] != 0) {
        if (index->ids[at] == id) {
            return index->slots[at] - SKIP_ONE;
        }
        at = (at + SKIP_ONE) & (uint32_t)(index->capacity - 1);
    }
    return CBM_NOT_FOUND;
}

/* Insert into a table with room (search_result_index_reserve succeeded). */
static void search_result_index_insert(search_result_index_t *index, int64_t id, int value) {
    uint32_t at = search_result_index_hash(id, index->capacity);
    while (index->slots[at] != 0) {
        at = (at + SKIP_ONE) & (uint32_t)(index->capacity - 1);
    }
    index->ids[at] = id;
    index->slots[at] = value + SKIP_ONE;
    index->count++;
}

/* Make room for one more entry (at most half full), growing the table. */
static bool search_result_index_reserve(search_result_index_t *index) {
    if ((index->count + SKIP_ONE) * PAIR_LEN <= index->capacity) {
        return true;
    }
    int capacity = index->capacity ? index->capacity * PAIR_LEN : SEARCH_RESULT_INDEX_MIN_CAPACITY;
    search_result_index_t grown = {
        .ids = cbm_calloc(CBM_MEM_CLASS_OTHER, (size_t)capacity * sizeof(int64_t)),
        .slots = cbm_calloc(CBM_MEM_CLASS_OTHER, (size_t)capacity * sizeof(int)),
        .capacity = capacity,
    };
    if (!grown.ids || !grown.slots) {
        search_result_index_free(&grown);
        return false;
    }
    for (int i = 0; i < index->capacity; i++) {
        if (index->slots[i] != 0) {
            search_result_index_insert(&grown, index->ids[i], index->slots[i] - SKIP_ONE);
        }
    }
    search_result_index_free(index);
    *index = grown;
    return true;
}

/* Add a grep hit to the search result set (merge into existing or create new). */
static bool add_to_search_results(search_result_t **sr, int *sr_count, int *sr_cap,
                                  search_result_index_t *index, const cbm_node_t *n, int line) {
    int existing = search_result_index_find(index, n->id);
    if (existing >= 0) {
        return append_search_match_line(&(*sr)[existing], line);
    }
    if (*sr_count >= *sr_cap) {
        int next_capacity = *sr_cap * PAIR_LEN;
        search_result_t *grown = realloc(*sr, (size_t)next_capacity * sizeof(**sr));
        if (!grown) {
            return false;
        }
        memset(grown + *sr_cap, 0, (size_t)(next_capacity - *sr_cap) * sizeof(*grown));
        *sr = grown;
        *sr_cap = next_capacity;
    }
    /* Room in the index first, so nothing below can fail after the result's
     * strings exist. */
    if (!search_result_index_reserve(index)) {
        return false;
    }
    search_result_t *r = &(*sr)[*sr_count];
    if (!set_search_result_identity(r, n)) {
        return false;
    }
    if (!append_search_match_line(r, line)) {
        free(r->qualified_name);
        free(r->file);
        r->qualified_name = NULL;
        r->file = NULL;
        return false;
    }
    search_result_index_insert(index, n->id, *sr_count);
    (*sr_count)++;
    return true;
}

/* Add a hit to its containing node or retain it as a raw match. */
static bool classify_grep_hit(grep_match_t *hit, const cbm_node_t *node,
                              search_result_t **sr, int *sr_count, int *sr_cap,
                              search_result_index_t *sr_index, grep_match_t **raw, int raw_offset,
                              int raw_limit, int *raw_count, int *raw_stored_count, int *raw_cap,
                              int *raw_content_truncated) {
    if (node) {
        return add_to_search_results(sr, sr_count, sr_cap, sr_index, node, hit->line);
    } else {
        if (*raw_count == INT_MAX) {
            return false;
        }
        int raw_index = (*raw_count)++;
        if (hit->content_truncated) {
            if (*raw_content_truncated == INT_MAX) {
                return false;
            }
            (*raw_content_truncated)++;
        }
        bool retain =
            raw_limit > 0 && raw_index >= raw_offset && raw_index - raw_offset < raw_limit;
        if (!retain) {
            return true;
        }
        if (*raw_stored_count >= *raw_cap) {
            int next_capacity = (*raw_cap == 0) ? 8 : *raw_cap * PAIR_LEN;
            if (next_capacity > raw_limit) {
                next_capacity = raw_limit;
            }
            grep_match_t *grown = realloc(*raw, (size_t)next_capacity * sizeof(**raw));
            if (!grown) {
                return false;
            }
            *raw = grown;
            *raw_cap = next_capacity;
        }
        (*raw)[*raw_stored_count] = *hit;
        hit->file = NULL;
        (*raw_stored_count)++;
    }
    return true;
}

/* Free a file_nodes array returned from cbm_store_find_nodes_by_file. */
static void free_file_nodes(cbm_node_t *nodes, int count) {
    for (int j = 0; j < count; j++) {
        safe_str_free(&nodes[j].project);
        safe_str_free(&nodes[j].label);
        safe_str_free(&nodes[j].name);
        safe_str_free(&nodes[j].qualified_name);
        safe_str_free(&nodes[j].file_path);
        safe_str_free(&nodes[j].properties_json);
    }
    free(nodes);
}

/* True when "<root_path>/<file>" resolves inside root_path. The scan stream
 * carries whatever its walker opened: the scoped list is the index's paths,
 * and an indexed path that passes through a directory link is a regular file
 * to lstat, so grep reads the link's target; the recursive walker is the
 * platform's own. This is the containment check attach_result_source already
 * applies before it reads a result's source, applied to the match itself,
 * once per distinct file (grep groups a file's hits). A path too long for
 * the canonical-path buffers is one that check cannot resolve either. */
static bool search_hit_file_within_root(root_containment_t *containment, const char *root_path,
                                        const char *file) {
    char abs_path[CBM_SZ_4K];
    int length = snprintf(abs_path, sizeof(abs_path), "%s/%s", root_path, file);
    if (length < 0 || (size_t)length >= sizeof(abs_path)) {
        return false;
    }
    return cbm_mcp_root_containment_check(containment, abs_path);
}

/* Parse and classify the complete grep stream without retaining one object per
 * hit. Graph results retain one identity per distinct node plus at most 500
 * line numbers each; raw matches retain only the caller's requested page.
 * Exact totals are counted while the stream is consumed to EOF. */
static bool scan_and_classify_grep_matches(
    FILE *fp, const char *root_path, size_t root_len, bool has_path_filter, cbm_regex_t *path_regex,
    const char *pattern, bool use_regex, bool raw_content_offset_set, size_t raw_content_offset,
    cbm_store_t *store, const char *project, search_result_t **sr, int *sr_count, int *sr_cap,
    grep_match_t **raw, int raw_offset, int raw_limit, int *raw_count, int *raw_stored_count,
    int *raw_cap, int *raw_content_truncated, int *grep_count) {
    char *line = NULL;
    size_t line_capacity = 0;
    char *current_file = NULL;
    bool current_file_inside = false;
    cbm_node_t *file_nodes = NULL;
    int file_node_count = 0;
    root_containment_t containment;
    cbm_mcp_root_containment_init(&containment, root_path);
    search_result_index_t sr_index = {0};
    for (int i = 0; i < *sr_count; i++) {
        if (!search_result_index_reserve(&sr_index)) {
            search_result_index_free(&sr_index);
            cbm_mcp_root_containment_free(&containment);
            return false;
        }
        search_result_index_insert(&sr_index, (*sr)[i].node_id, i);
    }
    cbm_regex_t content_regex;
    bool content_regex_ready = use_regex && pattern &&
                               cbm_regcomp(&content_regex, pattern, CBM_REG_EXTENDED) == CBM_REG_OK;
    void *attribution =
        store && search_code_attribution ? search_code_attribution->open(cbm_store_get_db(store))
                                         : NULL;
    bool rust_file = false;
    bool used_rust = false;
    bool ok = true;

    for (;;) {
        ssize_t line_length = cbm_getline(&line, &line_capacity, fp);
        if (line_length < 0) {
            if (!feof(fp)) {
                ok = false;
            }
            break;
        }
        size_t len = (size_t)line_length;
        while (len > 0 && (line[len - SKIP_ONE] == '\n' || line[len - SKIP_ONE] == '\r')) {
            line[--len] = '\0';
        }
        if (len == 0) {
            continue;
        }

#ifdef _WIN32
        char sep = '\t';
#else
        char sep = ':';
#endif
        char *sep1 = strchr(line, (unsigned char)sep);
        if (!sep1) {
            continue;
        }
        char *sep2 = strchr(sep1 + SKIP_ONE, (unsigned char)sep);
        if (!sep2) {
            continue;
        }
        *sep1 = '\0';
        *sep2 = '\0';
#ifdef _WIN32
        cbm_normalize_path_sep(line);
#endif
        const char *file = strip_root_prefix(line, root_path, root_len);
        if (has_path_filter && cbm_regexec(path_regex, file, 0, NULL, 0) != CBM_REG_OK) {
            continue;
        }
        if (!current_file || strcmp(current_file, file) != 0) {
            free_file_nodes(file_nodes, file_node_count);
            file_nodes = NULL;
            file_node_count = 0;
            free(current_file);
            current_file = cbm_mcp_heap_strdup(file);
            if (!current_file) {
                ok = false;
                break;
            }
            current_file_inside = search_hit_file_within_root(&containment, root_path, file);
            rust_file = false;
            if (store && current_file_inside) {
                rust_file = attribution && search_code_attribution->load(attribution, project, file);
                used_rust = used_rust || rust_file;
                if (!rust_file) {
                    (void)cbm_store_find_nodes_by_file(store, project, file, &file_nodes,
                                                       &file_node_count);
                }
            }
        }
        if (!current_file_inside) {
            /* Every hit of a file that resolves outside the root is dropped
             * and, like a path_filter miss, not counted. */
            continue;
        }
        if (*grep_count == INT_MAX) {
            ok = false;
            break;
        }
        (*grep_count)++;

        grep_match_t hit = {0};
        hit.file = cbm_mcp_heap_strdup(file);
        if (!hit.file) {
            ok = false;
            break;
        }
        hit.line = (int)strtol(sep1 + SKIP_ONE, NULL, CBM_DECIMAL_BASE);
        const char *content = sep2 + SKIP_ONE;
        size_t match_start = 0;
        size_t match_end = 0;
        bool match_known = search_match_bounds(content, pattern, use_regex,
                                               content_regex_ready ? &content_regex : NULL,
                                               &match_start, &match_end);
        search_raw_preview(&hit, content, raw_content_offset_set, raw_content_offset, match_known,
                           match_start, match_end);
        const cbm_node_t *node = NULL;
        cbm_node_t rust_node;
        if (rust_file) {
            cbm_mcp_search_code_node_t identity;
            if (search_code_attribution->find(attribution, hit.line, &identity)) {
                rust_node = (cbm_node_t){.id = identity.id,
                                        .label = identity.label,
                                        .name = identity.name,
                                        .qualified_name = identity.qualified_name,
                                        .file_path = identity.file_path,
                                        .start_line = identity.start_line,
                                        .end_line = identity.end_line};
                node = &rust_node;
            }
        } else {
            int best = find_tightest_node(file_nodes, file_node_count, hit.line);
            if (best >= 0) {
                node = &file_nodes[best];
            }
        }
        if (!classify_grep_hit(&hit, node, sr, sr_count, sr_cap, &sr_index,
                               raw, raw_offset, raw_limit, raw_count, raw_stored_count, raw_cap,
                               raw_content_truncated)) {
            free(hit.file);
            ok = false;
            break;
        }
        free(hit.file);
    }

    if (attribution) {
        search_code_attribution->close(attribution);
    }
    if (used_rust) {
        cbm_log_debug("search_code.attribution", "backend", "rust");
    }
    search_result_index_free(&sr_index);
    cbm_mcp_root_containment_free(&containment);
    if (content_regex_ready) {
        cbm_regfree(&content_regex);
    }
    free_file_nodes(file_nodes, file_node_count);
    free(current_file);
    free(line);
    return ok;
}

/* Write indexed file list for scoped grep. Returns true if scoped.
 * When a path_filter is provided, apply it here — before grep — so large
 * indexed projects do not scan files only for the stream classifier to discard
 * them later. The predicate is IDENTICAL to the post-grep filter: the same
 * compiled regex run against the same root-relative path (separators
 * normalized on Windows first), so prefiltering can only skip files whose
 * hits would be dropped anyway — results-preserving by construction.
 * *out_written receives the number of records written (0 = the filter
 * excluded every indexed file).
 *
 * `fl` is the caller's already-open binary stream on the descriptor cbm_mkstemp
 * created inside the private scratch directory; this function never opens or
 * closes it, so the list is never reachable through a predictable pathname. */
static bool write_scoped_filelist(cbm_mcp_server_t *srv, const char *project, const char *root_path,
                                  FILE *fl, const char *file_pattern, bool has_path_filter,
                                  cbm_regex_t *path_regex, int *out_written) {
    *out_written = 0;
    cbm_store_t *pre_store = cbm_mcp_resolve_store(srv, project);
    if (!pre_store) {
        return false;
    }
    char **indexed_files = NULL;
    int indexed_count = 0;
    int list_rc = cbm_store_list_files(pre_store, project, &indexed_files, &indexed_count);
    if (list_rc != CBM_STORE_OK) {
        for (int fi = 0; fi < indexed_count; fi++) {
            free(indexed_files[fi]);
        }
        free(indexed_files);
        return false;
    }
    if (indexed_count == 0) {
        /* cbm_store_list_files owns an allocation even for an empty successful
         * result; no element loop below can release that outer array. */
        free(indexed_files);
        return false;
    }
    bool ok = false;
    int written = 0;
    if (fl) {
        ok = true;
        for (int fi = 0; fi < indexed_count; fi++) {
            /* A source path never legitimately contains a newline or carriage
             * return. Those bytes are exactly the record separator on the
             * Windows filelist (and would split naive line readers elsewhere),
             * so a crafted indexed path with an embedded newline could inject
             * an extra entry into the scan set. Skip such paths entirely. */
            if (strpbrk(indexed_files[fi], "\r\n") != NULL) {
                continue;
            }
            if (has_path_filter && path_regex) {
#ifdef _WIN32
                cbm_normalize_path_sep(indexed_files[fi]);
#endif
                if (cbm_regexec(path_regex, indexed_files[fi], 0, NULL, 0) != CBM_REG_OK) {
                    continue;
                }
            }
            /* A file_pattern with '/' is matched here on every platform; the basename
             * filters below (and the Windows prefilter, which rejects '/') skip it. */
            bool path_glob = file_pattern && strchr(file_pattern, '/');
            if (path_glob) {
#ifdef _WIN32
                cbm_normalize_path_sep(indexed_files[fi]);
#endif
                if (!search_code_path_glob_match(file_pattern, indexed_files[fi])) {
                    continue;
                }
            }
#ifndef _WIN32
            /* GNU grep's --include is unavailable in BusyBox grep. Filter the
             * canonical list before xargs instead, preserving grep's basename
             * glob semantics without making the shipped static binary depend
             * on GNU userland. Windows keeps its PowerShell -like filter. */
            const char *basename = strrchr(indexed_files[fi], '/');
            basename = basename ? basename + SKIP_ONE : indexed_files[fi];
            if (file_pattern && !path_glob && fnmatch(file_pattern, basename, 0) != 0) {
                continue;
            }
#endif
#ifdef _WIN32
            if (cbm_search_code_file_pattern_can_prefilter(file_pattern) &&
                !cbm_search_code_windows_path_matches_prefilter(indexed_files[fi], file_pattern)) {
                continue;
            }
#endif
            size_t root_len = strlen(root_path);
            size_t file_len = strlen(indexed_files[fi]);
            if (root_len > SIZE_MAX - file_len - 2) {
                continue;
            }
            size_t scan_path_len = root_len + 1 + file_len;
            char *scan_path = malloc(scan_path_len + 1);
            if (!scan_path) {
                ok = false;
                break;
            }
            memcpy(scan_path, root_path, root_len);
            scan_path[root_len] = '/';
            memcpy(scan_path + root_len + 1, indexed_files[fi], file_len + 1);

            /* Incremental stores can retain structural directory nodes and
             * briefly stale deleted-file paths. Neither is a content-scan
             * operand. Filter them before spawning so an expected stale entry
             * cannot turn otherwise valid matches into grep status 2. This
             * deliberately does not follow symlinks/reparse points. */
            cbm_path_info_t path_info;
            if (cbm_path_info_utf8(scan_path, &path_info) != 0 || !path_info.is_regular) {
                free(scan_path);
                continue;
            }
            /* Write "<root>/<file>" piece-by-piece (no fixed-size buffer, so an
             * arbitrarily long absolute path cannot overflow). Forward slash join
             * so xargs doesn't treat Windows backslashes as escapes; binary mode
             * (wb) prevents CRLF translation. Record separator differs by platform:
             *   - Unix: NUL, consumed by `xargs -0` — handles spaces in paths (a
             *     newline separator would split plain xargs on the space).
             *   - Windows: newline, consumed by PowerShell `Get-Content |
             *     Select-String -LiteralPath` (NUL bytes break Get-Content). */
            (void)fwrite(scan_path, 1, scan_path_len, fl);
            free(scan_path);
#ifdef _WIN32
            (void)fputc('\n', fl);
#else
            (void)fputc('\0', fl);
#endif
            written++;
        }
        /* The stream stays open — the caller owns it and closes it (flushing
         * these records to disk) before the grep subprocess reads the list. */
    }
    for (int fi = 0; fi < indexed_count; fi++) {
        free(indexed_files[fi]);
    }
    free(indexed_files);
    *out_written = written;
    return ok;
}

/* Private scratch for one search_code scan: the grep -f pattern file and the
 * scoped file list.
 *
 * Both used to be fixed, guessable paths derived from the pid —
 * "<tmp>/cbm_search_<pid>.pat" and its ".files" companion — opened with a plain
 * fopen. Another local user could pre-plant a symlink at either name and
 * redirect the write; two searches in the same process could also collide on
 * them. Now both live inside a directory created by cbm_mkdtemp (0700 on POSIX,
 * an explicit owner-only DACL on Windows) under an unguessable XXXXXX suffix,
 * and each file is created by cbm_mkstemp — O_CREAT|O_EXCL at mode 0600, so the
 * create fails rather than following anything already at the name. Every write
 * goes through the descriptor cbm_mkstemp returned; neither path is ever
 * reopened by name.
 *
 * Sizing: cbm_mkdtemp copies its expanded result back into `dir`, and its own
 * internal buffer is CBM_SZ_512, so `dir` must be at least that big to receive
 * it. The two file paths are `dir` plus a short basename. */
typedef struct {
    char dir[CBM_SZ_512];
    char pattern_path[CBM_SZ_1K];
    char filelist_path[CBM_SZ_1K];
    FILE *filelist; /* held open for write_scoped_filelist; closed by the caller */
} search_scratch_t;

/* Create <scratch>/<basename>-XXXXXX exclusively and return a stream on the
 * descriptor. On failure `path_out` is emptied so cleanup skips it. */
static FILE *search_scratch_file(const char *dir, const char *basename, char *path_out,
                                 size_t path_sz) {
    path_out[0] = '\0';
    int written = snprintf(path_out, path_sz, "%s/%s-XXXXXX", dir, basename);
    if (written <= 0 || (size_t)written >= path_sz) {
        path_out[0] = '\0';
        return NULL;
    }
    int descriptor = cbm_mkstemp(path_out);
    if (descriptor < 0) {
        path_out[0] = '\0';
        return NULL;
    }
    /* Binary mode: the file list uses an explicit per-platform record separator
     * (NUL for xargs -0, newline for PowerShell) that CRLF translation would
     * corrupt — the same reason the previous code opened it "wb". */
    FILE *stream = mcp_fdopen(descriptor, "wb");
    if (!stream) {
        (void)mcp_close(descriptor);
        (void)cbm_unlink(path_out);
        path_out[0] = '\0';
    }
    return stream;
}

/* Anchored cleanup: removes both scratch files and the private directory. Safe
 * to call more than once and on any partially-initialised scratch, so every
 * exit from cbm_mcp_handle_search_code can call it unconditionally. rmdir succeeding is
 * itself the proof nothing was left inside. */
static void search_scratch_close(search_scratch_t *scratch) {
    if (scratch->filelist) {
        (void)fclose(scratch->filelist);
        scratch->filelist = NULL;
    }
    if (scratch->pattern_path[0] != '\0') {
        (void)cbm_unlink(scratch->pattern_path);
        scratch->pattern_path[0] = '\0';
    }
    if (scratch->filelist_path[0] != '\0') {
        (void)cbm_unlink(scratch->filelist_path);
        scratch->filelist_path[0] = '\0';
    }
    if (scratch->dir[0] != '\0') {
        (void)cbm_rmdir(scratch->dir);
        scratch->dir[0] = '\0';
    }
}

/* ── In-process content scan ────────────────────────────────────────
 * search_code used to hand the scoped file list to `xargs sh grep` on POSIX and
 * to a PowerShell Select-String pipeline on Windows: a process spawn per call,
 * BSD grep's ~130 MB/s on macOS, and one cmdlet invocation per file on Windows
 * (23-31 s per call on GitHub's windows-11-arm image, against the 30 s scan
 * deadline). This scanner reads the same list and writes the records
 * `grep -Hn` printed, so the classifier and everything after it are unchanged:
 *   - patterns: the pattern split on '\n', as `grep -f` reads its file; an
 *     empty pattern matches every line (grep special-cases it in -E mode too);
 *   - literal mode is a substring match (grep -F); regex mode runs each line
 *     through cbm_regex, the platform's POSIX ERE engine (grep -E);
 *   - a NUL byte in the first 32 KiB marks the file binary and yields no
 *     record, as grep prints no lines for it; after a later NUL nothing more
 *     is reported, as GNU grep stops line output there;
 *   - a record is `<listed path><sep><line number><sep><line bytes>\n` with
 *     ':' (POSIX) or TAB (Windows), the separators the classifier reads; the
 *     line keeps a CR, which the classifier strips as before.
 * Deadline, cancellation and the output limit end the scan with the causes the
 * subprocess runner reported; an unreadable listed file fails the scan closed,
 * as grep's error exit did. */
enum {
    SEARCH_SCAN_BINARY_PROBE = 32768,
    SEARCH_SCAN_CHECK_EVERY = 4096, /* lines between deadline/cancel checks */
};

typedef struct {
    char **items;
    size_t *lengths;
    int count;
    cbm_regex_t *regexes; /* regex mode: one per non-empty pattern */
    int compiled;
    bool any_empty; /* an empty pattern: every line matches */
} search_scan_patterns_t;

static void search_scan_patterns_free(search_scan_patterns_t *patterns) {
    for (int i = 0; i < patterns->count; i++) {
        cbm_free(CBM_MEM_CLASS_OTHER, patterns->items[i]);
    }
    for (int i = 0; patterns->regexes && i < patterns->count; i++) {
        if (i < patterns->compiled && patterns->lengths[i] > 0) {
            cbm_regfree(&patterns->regexes[i]);
        }
    }
    cbm_free(CBM_MEM_CLASS_OTHER, patterns->items);
    cbm_free(CBM_MEM_CLASS_OTHER, patterns->lengths);
    cbm_free(CBM_MEM_CLASS_OTHER, patterns->regexes);
    memset(patterns, 0, sizeof(*patterns));
}

static bool search_scan_patterns_parse(search_scan_patterns_t *patterns, const char *pattern,
                                       bool use_regex) {
    memset(patterns, 0, sizeof(*patterns));
    int count = 1;
    for (const char *p = pattern; *p; p++) {
        count += *p == '\n' ? SKIP_ONE : 0;
    }
    patterns->items = cbm_calloc(CBM_MEM_CLASS_OTHER, (size_t)count * sizeof(char *));
    patterns->lengths = cbm_calloc(CBM_MEM_CLASS_OTHER, (size_t)count * sizeof(size_t));
    patterns->regexes =
        use_regex ? cbm_calloc(CBM_MEM_CLASS_OTHER, (size_t)count * sizeof(cbm_regex_t)) : NULL;
    if (!patterns->items || !patterns->lengths || (use_regex && !patterns->regexes)) {
        search_scan_patterns_free(patterns);
        return false;
    }
    const char *start = pattern;
    for (int i = 0; i < count; i++) {
        const char *end = strchr(start, '\n');
        size_t length = end ? (size_t)(end - start) : strlen(start);
        patterns->items[i] = cbm_alloc(CBM_MEM_CLASS_OTHER, length + SKIP_ONE);
        if (!patterns->items[i]) {
            patterns->count = i;
            search_scan_patterns_free(patterns);
            return false;
        }
        memcpy(patterns->items[i], start, length);
        patterns->items[i][length] = '\0';
        patterns->lengths[i] = length;
        patterns->any_empty = patterns->any_empty || length == 0;
        start = end ? end + SKIP_ONE : start + length;
    }
    patterns->count = count;
    for (int i = 0; use_regex && i < count; i++) {
        if (patterns->lengths[i] > 0 &&
            cbm_regcomp(&patterns->regexes[i], patterns->items[i],
                        CBM_REG_EXTENDED | CBM_REG_NOSUB) != CBM_REG_OK) {
            patterns->compiled = i;
            search_scan_patterns_free(patterns);
            return false;
        }
        patterns->compiled = i + SKIP_ONE;
    }
    return true;
}

/* First occurrence of needle in hay; memmem where the C library has it. */
static const char *search_scan_find(const char *hay, size_t hay_length, const char *needle,
                                    size_t needle_length) {
    if (needle_length == 0) {
        return hay;
    }
    if (needle_length > hay_length) {
        return NULL;
    }
#ifdef _WIN32
    const char *last = hay + (hay_length - needle_length);
    for (const char *p = hay; p <= last;) {
        p = memchr(p, (unsigned char)needle[0], (size_t)(last - p) + SKIP_ONE);
        if (!p) {
            return NULL;
        }
        if (memcmp(p, needle, needle_length) == 0) {
            return p;
        }
        p++;
    }
    return NULL;
#else
    return memmem(hay, hay_length, needle, needle_length);
#endif
}

static size_t search_scan_count_newlines(const char *from, const char *to) {
    size_t count = 0;
    while (from < to) {
        const char *newline = memchr(from, '\n', (size_t)(to - from));
        if (!newline) {
            break;
        }
        count++;
        from = newline + SKIP_ONE;
    }
    return count;
}

typedef struct {
    FILE *out;
    size_t written;
    size_t output_limit;
    char separator;
} search_scan_sink_t;

/* One `grep -Hn` record. False on a write error or once past the output limit. */
static bool search_scan_emit(search_scan_sink_t *sink, const char *path, size_t path_length,
                             size_t line_number, const char *line, size_t line_length,
                             bool *over_limit) {
    char number[CBM_SZ_32];
    int number_length =
        snprintf(number, sizeof(number), "%c%zu%c", sink->separator, line_number, sink->separator);
    if (number_length <= 0 || (size_t)number_length >= sizeof(number) ||
        fwrite(path, 1, path_length, sink->out) != path_length ||
        fwrite(number, 1, (size_t)number_length, sink->out) != (size_t)number_length ||
        fwrite(line, 1, line_length, sink->out) != line_length || fputc('\n', sink->out) == EOF) {
        return false;
    }
    sink->written += path_length + (size_t)number_length + line_length + SKIP_ONE;
    if (sink->output_limit > 0 && sink->written > sink->output_limit) {
        *over_limit = true;
        return false;
    }
    return true;
}

static bool search_scan_line_matches(const search_scan_patterns_t *patterns, bool use_regex,
                                     const char *line) {
    if (patterns->any_empty) {
        return true;
    }
    for (int i = 0; i < patterns->count; i++) {
        if (use_regex ? cbm_regexec(&patterns->regexes[i], line, 0, NULL, 0) == CBM_REG_OK
                      : strstr(line, patterns->items[i]) != NULL) {
            return true;
        }
    }
    return false;
}

/* Scan one file. `buffer` holds its bytes plus one spare byte. */
static mcp_scan_cause_t search_scan_buffer(cbm_mcp_server_t *srv, search_scan_sink_t *sink,
                                           const search_scan_patterns_t *patterns, bool use_regex,
                                           const char *path, size_t path_length, char *buffer,
                                           size_t length, uint64_t deadline_ms) {
    size_t probe = length < SEARCH_SCAN_BINARY_PROBE ? length : SEARCH_SCAN_BINARY_PROBE;
    if (memchr(buffer, '\0', probe)) {
        return MCP_SCAN_SUCCESS;
    }
    const char *nul = memchr(buffer, '\0', length);
    if (nul) {
        /* Lines up to the last complete line before the NUL. */
        size_t keep = 0;
        for (size_t i = (size_t)(nul - buffer); i > 0; i--) {
            if (buffer[i - SKIP_ONE] == '\n') {
                keep = i;
                break;
            }
        }
        length = keep;
    }
    buffer[length] = '\0';
    bool over_limit = false;
    size_t line_number = 1;
    size_t since_check = 0;
    bool single_literal = !use_regex && !patterns->any_empty && patterns->count == 1;
    size_t pos = 0;
    while (pos < length) {
        if (++since_check >= SEARCH_SCAN_CHECK_EVERY) {
            since_check = 0;
            if (cbm_mcp_request_cancelled(srv)) {
                return MCP_SCAN_CANCELLED;
            }
            if (cbm_now_ms() >= deadline_ms) {
                return MCP_SCAN_DEADLINE;
            }
        }
        size_t line_start = pos;
        if (single_literal) {
            /* Jump to the next occurrence instead of visiting every line. */
            const char *hit = search_scan_find(buffer + pos, length - pos, patterns->items[0],
                                               patterns->lengths[0]);
            if (!hit) {
                break;
            }
            line_start = (size_t)(hit - buffer);
            while (line_start > pos && buffer[line_start - SKIP_ONE] != '\n') {
                line_start--;
            }
            line_number += search_scan_count_newlines(buffer + pos, buffer + line_start);
        }
        char *newline = memchr(buffer + line_start, '\n', length - line_start);
        size_t line_end = newline ? (size_t)(newline - buffer) : length;
        /* Windows matched Select-String's Line, which has no trailing CR, so
         * `foo$` matched a CRLF line there; POSIX grep matches with the CR. */
        size_t match_end = line_end;
#ifdef _WIN32
        if (match_end > line_start && buffer[match_end - SKIP_ONE] == '\r') {
            match_end--;
        }
#endif
        char saved = buffer[match_end];
        buffer[match_end] = '\0';
        bool matched =
            single_literal || search_scan_line_matches(patterns, use_regex, buffer + line_start);
        buffer[match_end] = saved;
        if (newline) {
            *newline = '\n';
        }
        if (matched && !search_scan_emit(sink, path, path_length, line_number, buffer + line_start,
                                         line_end - line_start, &over_limit)) {
            return over_limit ? MCP_SCAN_OUTPUT_LIMIT : MCP_SCAN_COMMAND_FAILURE;
        }
        pos = line_end + SKIP_ONE;
        line_number++;
    }
    return MCP_SCAN_SUCCESS;
}

/* Read a whole file into *buffer (grown as needed, CBM_MEM_CLASS_EXTRACT),
 * leaving one spare byte. */
static bool search_scan_read_file(const char *path, char **buffer, size_t *capacity,
                                  size_t *length) {
    FILE *fp = cbm_fopen(path, "rb");
    if (!fp) {
        return false;
    }
    size_t used = 0;
    bool ok = true;
    for (;;) {
        if (*capacity - used < CBM_SZ_64K + SKIP_ONE) {
            size_t grown = *capacity ? *capacity * PAIR_LEN : (size_t)CBM_SZ_64K * PAIR_LEN;
            if (grown <= *capacity || grown > (size_t)INT_MAX) {
                ok = false;
                break;
            }
            char *next = cbm_realloc(CBM_MEM_CLASS_EXTRACT, *buffer, grown);
            if (!next) {
                ok = false;
                break;
            }
            *buffer = next;
            *capacity = grown;
        }
        size_t want = *capacity - used - SKIP_ONE;
        size_t got = fread(*buffer + used, 1, want, fp);
        used += got;
        if (got < want) {
            ok = !ferror(fp);
            break;
        }
    }
    (void)fclose(fp);
    *length = used;
    return ok;
}

mcp_scan_cause_t cbm_mcp_search_scan_in_process(cbm_mcp_server_t *srv, const char *filelist_path,
                                                const char *pattern, bool use_regex, FILE *out,
                                                size_t output_limit, uint64_t deadline_ms) {
#ifdef _WIN32
    const char record_separator = '\n';
    const char field_separator = '\t';
#else
    const char record_separator = '\0';
    const char field_separator = ':';
#endif
    search_scan_patterns_t patterns;
    if (!search_scan_patterns_parse(&patterns, pattern, use_regex)) {
        return MCP_SCAN_COMMAND_FAILURE;
    }
    char *list = NULL;
    size_t list_capacity = 0;
    size_t list_length = 0;
    if (!search_scan_read_file(filelist_path, &list, &list_capacity, &list_length)) {
        cbm_free(CBM_MEM_CLASS_EXTRACT, list);
        search_scan_patterns_free(&patterns);
        return MCP_SCAN_COMMAND_FAILURE;
    }
    search_scan_sink_t sink = {
        .out = out, .output_limit = output_limit, .separator = field_separator};
    char *buffer = NULL;
    size_t capacity = 0;
    mcp_scan_cause_t cause = MCP_SCAN_SUCCESS;
    size_t pos = 0;
    while (cause == MCP_SCAN_SUCCESS && pos < list_length) {
        const char *end = memchr(list + pos, record_separator, list_length - pos);
        size_t record_end = end ? (size_t)(end - list) : list_length;
        list[record_end] = '\0';
        const char *path = list + pos;
        size_t path_length = record_end - pos;
        pos = record_end + SKIP_ONE;
        if (path_length == 0) {
            continue;
        }
        if (cbm_mcp_request_cancelled(srv)) {
            cause = MCP_SCAN_CANCELLED;
            break;
        }
        if (cbm_now_ms() >= deadline_ms) {
            cause = MCP_SCAN_DEADLINE;
            break;
        }
        size_t length = 0;
        if (!search_scan_read_file(path, &buffer, &capacity, &length)) {
            cause = MCP_SCAN_COMMAND_FAILURE;
            break;
        }
        cause = search_scan_buffer(srv, &sink, &patterns, use_regex, path, path_length, buffer,
                                   length, deadline_ms);
    }
    cbm_free(CBM_MEM_CLASS_EXTRACT, buffer);
    cbm_free(CBM_MEM_CLASS_EXTRACT, list);
    search_scan_patterns_free(&patterns);
    return cause;
}

int cbm_mcp_search_scan_for_test(cbm_mcp_server_t *srv, const char *filelist_path,
                                 const char *pattern, bool use_regex, const char *out_path,
                                 size_t output_limit, uint64_t deadline_ms) {
    FILE *out = cbm_fopen(out_path, "wb");
    if (!out) {
        return MCP_SCAN_COMMAND_FAILURE;
    }
    mcp_scan_cause_t cause = cbm_mcp_search_scan_in_process(srv, filelist_path, pattern, use_regex,
                                                            out, output_limit, deadline_ms);
    if (fclose(out) != 0 && cause == MCP_SCAN_SUCCESS) {
        cause = MCP_SCAN_COMMAND_FAILURE;
    }
    return (int)cause;
}

/* Open the scratch directory, write `pattern` to the grep -f file, and leave the
 * file list open for write_scoped_filelist. Returns true on success; on failure
 * everything already created is removed before returning. */
static bool search_scratch_open(search_scratch_t *scratch, const char *parent,
                                const char *pattern) {
    scratch->dir[0] = '\0';
    scratch->pattern_path[0] = '\0';
    scratch->filelist_path[0] = '\0';
    scratch->filelist = NULL;

    int written = snprintf(scratch->dir, sizeof(scratch->dir), "%s/cbm-search-XXXXXX", parent);
    if (written <= 0 || (size_t)written >= sizeof(scratch->dir) || !cbm_mkdtemp(scratch->dir)) {
        scratch->dir[0] = '\0';
        return false;
    }

    FILE *pattern_file = search_scratch_file(scratch->dir, "pat", scratch->pattern_path,
                                             sizeof(scratch->pattern_path));
    if (!pattern_file) {
        search_scratch_close(scratch);
        return false;
    }
    bool ok = fprintf(pattern_file, "%s\n", pattern) >= 0;
    ok = fclose(pattern_file) == 0 && ok;
    if (!ok) {
        search_scratch_close(scratch);
        return false;
    }

    scratch->filelist = search_scratch_file(scratch->dir, "files", scratch->filelist_path,
                                            sizeof(scratch->filelist_path));
    if (!scratch->filelist) {
        search_scratch_close(scratch);
        return false;
    }
    return true;
}

typedef struct {
    cbm_mcp_server_t *server;
    root_containment_t containment;
    bool containment_initialized;
} search_native_context_t;

static void search_gather(void *context, const search_gather_args_t *args, search_gathered_t *out) {
    cbm_mcp_server_t *srv = ((search_native_context_t *)context)->server;
    const char *project = args->project;
    const char *root_path = args->root;
    const char *pattern = args->pattern;
    const char *file_pattern = args->file_pattern;
    bool use_regex = args->use_regex;
    cbm_regex_t *path_regex = args->path_regex;
    bool has_path_filter = path_regex != NULL;
    *out = (search_gathered_t){0};
    /* ── Phase 1: Grep scan ──────────────────────────────────── */
    uint64_t scan_budget_ms = srv->search_scan_timeout_override_set
                                  ? srv->search_scan_timeout_override_ms
                                  : MCP_SEARCH_SCAN_TIMEOUT_MS;
    uint64_t scan_started_ms = cbm_now_ms();
    uint64_t scan_deadline_ms = UINT64_MAX - scan_started_ms < scan_budget_ms
                                    ? UINT64_MAX
                                    : scan_started_ms + scan_budget_ms;
    bool scan_deadline_latched = false;
    search_scratch_t scratch;
    const char *scratch_parent =
        srv->search_scratch_dir_override ? srv->search_scratch_dir_override : cbm_tmpdir();
    if (!search_scratch_open(&scratch, scratch_parent, pattern)) {
        bool scan_cancelled = cbm_mcp_request_cancelled(srv);
        bool scan_timed_out = cbm_now_ms() >= scan_deadline_ms;
        char errmsg[CBM_SZ_256];
        snprintf(errmsg, sizeof(errmsg), "search failed: cannot create temp file (%s)",
                 strerror(errno));
        out->timed_out = !scan_cancelled && scan_timed_out;
        snprintf(out->error, sizeof(out->error), "%s",
                 scan_cancelled ? "search_code cancelled for this request" : errmsg);
        return;
    }
    scan_deadline_latched = cbm_now_ms() >= scan_deadline_ms;
    bool scan_cancellation_latched = cbm_mcp_request_cancelled(srv);
    const char *tmpfile = scratch.pattern_path;
    const char *filelist = scratch.filelist_path;

    /* Scope grep to indexed files only — avoids scanning vendored/generated code.
     * Query the graph for distinct file paths, write them to a temp file,
     * then use xargs to pass them to grep. Falls back to recursive grep if
     * no indexed files found (project not fully indexed). */
    bool scoped = false;
    int scoped_written = 0;

    uint64_t scope_t0 = args->debug ? cbm_now_ms() : 0;
    if (!scan_cancellation_latched && !scan_deadline_latched) {
        scoped = write_scoped_filelist(srv, project, root_path, scratch.filelist, file_pattern,
                                       has_path_filter, path_regex, &scoped_written);
    }
    /* Close before grep runs: this is what flushes the records the helper wrote
     * through the descriptor. Clearing the field hands ownership to
     * search_scratch_close, which still unlinks the file itself. */
    (void)fclose(scratch.filelist);
    scratch.filelist = NULL;
    scan_cancellation_latched = scan_cancellation_latched || cbm_mcp_request_cancelled(srv);
    scan_deadline_latched = scan_deadline_latched || cbm_now_ms() >= scan_deadline_ms;
    if (args->debug) {
        out->scope_ms = cbm_now_ms() - scope_t0;
    }

    /* Consume and classify the complete stream. Only graph identities, bounded
     * per-result line evidence, and the requested raw page are retained. */
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    int sr_cap = CBM_SZ_32;
    int sr_count = 0;
    search_result_t *sr = calloc((size_t)sr_cap, sizeof(*sr));
    int raw_cap = 0;
    int raw_count = 0;
    int raw_stored_count = 0;
    int raw_content_truncated = 0;
    grep_match_t *raw = NULL;
    int gm_count = 0;
    bool scan_ok = sr != NULL;
    uint64_t scan_t0 = args->debug ? cbm_now_ms() : 0;
    if (scoped && scoped_written == 0 && !scan_cancellation_latched && !scan_deadline_latched) {
        /* The path_filter (or POSIX file_pattern) excluded every indexed file — nothing to scan.
         * Skip the grep subprocess: xargs on an empty filelist is
         * platform-dependent (GNU execs grep once with no operands, BSD
         * skips), and the post-grep filter would drop every hit anyway. */
        search_scratch_close(&scratch);
    } else if (scan_ok) {
        char cmd[CBM_SZ_4K];
        cbm_search_code_build_grep_cmd(cmd, sizeof(cmd), use_regex, scoped, file_pattern, tmpfile,
                                       filelist, root_path);

        /* The scan runs under the supervised, deadline- and output-bounded
         * runner. Every cause other than success fails closed here, so a page
         * is only ever classified from a COMPLETE stream. */
        char output_path[CBM_SZ_2K] = {0};
        cbm_proc_result_t scan_result = {0};
        size_t scan_output_limit = srv->search_output_limit_override
                                       ? srv->search_output_limit_override
                                       : MCP_SEARCH_OUTPUT_MAX;
        const char *scan_command =
            srv->search_scan_command_override ? srv->search_scan_command_override : cmd;
        /* An indexed project is scanned in process (see cbm_mcp_search_scan_in_process).
         * The recursive fallback for an unindexed root, a Windows file_pattern
         * whose -like post-filter cannot be applied ahead of the scan, and the
         * test command override keep the subprocess runner. */
        bool scan_in_process = scoped && !srv->search_scan_command_override;
#ifdef _WIN32
        scan_in_process =
            scan_in_process && (!file_pattern || strchr(file_pattern, '/') ||
                                cbm_search_code_file_pattern_can_prefilter(file_pattern));
#endif
        mcp_scan_cause_t scan_cause;
        if (scan_in_process) {
            FILE *scan_out = NULL;
            if (scan_cancellation_latched || cbm_mcp_request_cancelled(srv)) {
                scan_cause = MCP_SCAN_CANCELLED;
            } else if (scan_deadline_latched || cbm_now_ms() >= scan_deadline_ms) {
                scan_cause = MCP_SCAN_DEADLINE;
            } else if (!(scan_out = search_scratch_file(scratch.dir, "scan", output_path,
                                                        sizeof(output_path)))) {
                scan_cause = MCP_SCAN_COMMAND_FAILURE;
            } else {
                scan_cause =
                    cbm_mcp_search_scan_in_process(srv, filelist, pattern, use_regex, scan_out,
                                                   scan_output_limit, scan_deadline_ms);
            }
            if (scan_out && fclose(scan_out) != 0 && scan_cause == MCP_SCAN_SUCCESS) {
                scan_cause = MCP_SCAN_COMMAND_FAILURE;
            }
        } else {
#ifndef _WIN32
            if (!srv->search_scan_command_override) {
                /* POSIX unscoped scans run as find/sort/grep argv stages: no
                 * shell parses search scopes or file patterns anymore (#2634).
                 * The command override keeps the shell runner for tests. */
                scan_cause = cbm_mcp_run_search_scan_argv(
                    srv, use_regex, file_pattern, pattern, filelist, root_path, output_path,
                    scan_output_limit, scan_deadline_ms, scan_deadline_latched, &scan_result);
            } else
#endif
            {
                scan_cause = cbm_mcp_run_shell_command_cancellable_bounded(
                    srv, scan_command, output_path, scan_output_limit, scan_deadline_ms, true,
                    scan_deadline_latched, /*exit_one_is_no_match=*/false, /*git_child=*/false,
                    &scan_result);
            }
        }
        /* Both POSIX commands wrap grep and map its no-match status to 0, so any
         * non-zero exit (a failed find/sort, an unreadable operand, a broken
         * grep) is an incomplete scan and fails closed. */
        FILE *fp = NULL;
        const char *scan_message = NULL; /* MCP_SCAN_DEADLINE renders its own text */
        char limit_message[CBM_SZ_128];
        if (scan_cause == MCP_SCAN_SUPERVISION_FAILURE) {
            scan_message = "search failed: process supervision could not quiesce";
        } else if (scan_cause == MCP_SCAN_CANCELLED) {
            scan_message = "search_code cancelled for this request";
        } else if (scan_cause == MCP_SCAN_OUTPUT_LIMIT) {
            snprintf(limit_message, sizeof(limit_message),
                     "search failed: output exceeded the %zu-byte safety limit", scan_output_limit);
            scan_message = limit_message;
        } else if (scan_cause == MCP_SCAN_COMMAND_FAILURE ||
                   scan_cause == MCP_SCAN_CONTAINED_COMMAND_FAILURE) {
            scan_message = "search failed before the complete result set was scanned: the "
                           "contained command could not complete";
        } else if (scan_cause == MCP_SCAN_SUCCESS) {
            fp = cbm_fopen(output_path, "rb");
            if (!fp) {
                scan_cause = MCP_SCAN_COMMAND_FAILURE;
                scan_message = "search failed: contained output could not be read";
            }
        }
        if (scan_cause != MCP_SCAN_SUCCESS) {
            free_search_results(sr, sr_count);
            if (output_path[0]) {
                (void)cbm_unlink(output_path);
            }
            search_scratch_close(&scratch);
            out->timed_out = scan_cause == MCP_SCAN_DEADLINE;
            if (scan_message) {
                snprintf(out->error, sizeof(out->error), "%s", scan_message);
            }
            return;
        }
        scan_ok = scan_and_classify_grep_matches(
            fp, root_path, strlen(root_path), has_path_filter, path_regex, pattern, use_regex,
            args->raw_content_offset_set, args->raw_content_offset, store, project, &sr, &sr_count,
            &sr_cap, &raw, args->raw_offset, args->raw_limit, &raw_count, &raw_stored_count,
            &raw_cap, &raw_content_truncated, &gm_count);
        (void)fclose(fp);
        (void)cbm_unlink(output_path);
        /* Both scratch files and the private directory go here — unlike the old
         * code, the file list is removed even when the scan was not scoped. */
        search_scratch_close(&scratch);
    }
    if (args->debug) {
        out->scan_ms = cbm_now_ms() - scan_t0;
    }

    if (!scan_ok) {
        search_scratch_close(&scratch);
        free_search_results(sr, sr_count);
        free_grep_matches(raw, raw_stored_count);
        snprintf(out->error, sizeof(out->error),
                 "search failed before the complete result set was scanned");
        return;
    }

    /* Collect call degrees before handing the result identities to Rust. */
    uint64_t enrich_t0 = args->debug ? cbm_now_ms() : 0;
    /* Phase 3: batch degree query — ONE query for all results instead of 2×N */
    if (store && sr_count > 0) {
        int64_t *ids = malloc(sr_count * sizeof(int64_t));
        int *in_degs = malloc(sr_count * sizeof(int));
        int *out_degs = malloc(sr_count * sizeof(int));
        if (!ids || !in_degs || !out_degs) {
            free(ids);
            free(in_degs);
            free(out_degs);
            free_search_results(sr, sr_count);
            free_grep_matches(raw, raw_stored_count);
            snprintf(out->error, sizeof(out->error), "out of memory");
            return;
        }
        for (int j = 0; j < sr_count; j++) {
            ids[j] = sr[j].node_id;
        }
        if (search_code_read_degrees(store, ids, sr_count, in_degs, out_degs)) {
            for (int j = 0; j < sr_count; j++) {
                sr[j].in_degree = in_degs[j];
                sr[j].out_degree = out_degs[j];
            }
        }
        free(ids);
        free(in_degs);
        free(out_degs);
    }

    if (args->debug) {
        out->enrich_ms = cbm_now_ms() - enrich_t0;
    }
    out->results = sr;
    out->result_count = sr_count;
    out->raw = raw;
    out->raw_count = raw_count;
    out->raw_stored_count = raw_stored_count;
    out->raw_content_truncated = raw_content_truncated;
    out->grep_count = gm_count;
}

static void search_gather_release(search_gathered_t *data) {
    free_search_results(data->results, data->result_count);
    free_grep_matches(data->raw, data->raw_stored_count);
}

static char *search_native_project(const char *selector) {
    return cbm_mcp_resolve_project_tail(
        cbm_mcp_normalize_project_arg(cbm_mcp_heap_strdup(selector)));
}

static char *search_native_root(void *context, const char *project) {
    return cbm_mcp_get_project_root(((search_native_context_t *)context)->server, project);
}

static char *search_native_project_error(void *context, const char *message) {
    char *detail =
        cbm_mcp_build_project_list_error(((search_native_context_t *)context)->server, message);
    char *result = cbm_mcp_text_result(detail, true);
    free(detail);
    return result;
}

static void *search_regex_open(const char *pattern, int *status) {
    cbm_regex_t *regex = malloc(sizeof(*regex));
    if (!regex) {
        *status = -1;
        return NULL;
    }
    *status = cbm_regcomp(regex, pattern, CBM_REG_EXTENDED | CBM_REG_NOSUB);
    if (*status != CBM_REG_OK) {
        free(regex);
        return NULL;
    }
    return regex;
}

static void search_regex_close(void *regex) {
    cbm_regfree(regex);
    free(regex);
}

static char *search_native_source(void *context, const char *root, const char *file, int start,
                                  int end) {
    search_native_context_t *native = context;
    if (!native->containment_initialized) {
        cbm_mcp_root_containment_init(&native->containment, root);
        native->containment_initialized = true;
    }
    size_t root_len = strlen(root);
    size_t file_len = strlen(file);
    if (root_len > SIZE_MAX - file_len - 2U) {
        return NULL;
    }
    char *path = malloc(root_len + file_len + 2U);
    if (!path) {
        return NULL;
    }
    memcpy(path, root, root_len);
    path[root_len] = '/';
    memcpy(path + root_len + 1U, file, file_len + 1U);
    char *source = NULL;
    if (cbm_mcp_root_containment_check(&native->containment, path)) {
        source = start == 0 ? cbm_mcp_heap_strdup("") : cbm_mcp_read_file_lines(path, start, end);
    }
    free(path);
    if (!source) {
        return NULL;
    }
    char *clean = cbm_mcp_sanitize_utf8_lossy(source);
    free(source);
    return clean;
}

static char *search_tree_table(const char *key, int rows, const char *const *cols, int width,
                               const char *const *cells, const bool *strings,
                               const bool *prefixes) {
    cbm_sb_t output;
    cbm_sb_init(&output);
    if (rows > 0) {
        cbm_tree_table_rows_profiled(&output, key, rows, cols, width, cells, strings, prefixes);
    } else {
        cbm_tree_table_header(&output, key, 0, cols, width);
    }
    return cbm_sb_finish(&output);
}

static void search_native_free(char *str) {
    free(str);
}

static void search_log_slow(uint64_t elapsed_ms) {
    char elapsed[CBM_SZ_32];
    snprintf(elapsed, sizeof(elapsed), "%d", (int)elapsed_ms);
    cbm_log_warn("search.slow", "elapsed_ms", elapsed);
}

static const search_native_ops_t search_native_ops = {
    .project = search_native_project,
    .root = search_native_root,
    .project_error = search_native_project_error,
    .regex_open = search_regex_open,
    .regex_close = search_regex_close,
    .gather = search_gather,
    .release = search_gather_release,
    .source = search_native_source,
    .text_result = cbm_mcp_text_result,
    .copy = cbm_mcp_heap_strdup,
    .free_string = search_native_free,
    .json_tree = cbm_json_to_tree,
    .tree_table = search_tree_table,
    .now_ms = cbm_now_ms,
    .log_slow = search_log_slow,
};

char *cbm_mcp_handle_search_code(cbm_mcp_server_t *srv, const char *args) {
    search_native_context_t context = {.server = srv};
    char *result = mori_search_code(&context, args, &search_native_ops);
    if (context.containment_initialized) {
        cbm_mcp_root_containment_free(&context.containment);
    }
    return result;
}

#ifdef CBM_SEARCH_CODE_TEST_FIXTURES
char *cbm_mcp_render_search_rows_for_testing(const char *const *qualified_names,
                                             const char *const *file_paths, int row_count,
                                             bool json_format) {
    if (!qualified_names || !file_paths || row_count < 0) {
        return NULL;
    }
    search_result_t *results = row_count > 0 ? calloc((size_t)row_count, sizeof(*results)) : NULL;
    if (row_count > 0 && !results) {
        return NULL;
    }
    int line = 1;
    for (int i = 0; i < row_count; i++) {
        results[i] = (search_result_t){.qualified_name =
                                           (char *)(qualified_names[i] ? qualified_names[i] : ""),
                                       .file = (char *)(file_paths[i] ? file_paths[i] : ""),
                                       .label = "Function",
                                       .start_line = 1,
                                       .end_line = 1,
                                       .match_lines = &line,
                                       .match_count = 1,
                                       .match_stored_count = 1};
    }
    search_gathered_t data = {
        .results = results, .result_count = row_count, .grep_count = row_count};
    char *payload = mori_search_code_render_fixture(&data, json_format, &search_native_ops);
    free(results);
    return payload;
}

char *cbm_mcp_render_raw_preview_for_testing(const char *content, bool content_offset_set,
                                             size_t content_offset, bool json_format) {
    if (!content) {
        return NULL;
    }
    grep_match_t raw = {.file = "fixture.raw", .line = 7};
    search_raw_preview(&raw, content, content_offset_set, content_offset, false, 0, 0);
    search_gathered_t data = {.raw = &raw,
                              .raw_count = 1,
                              .raw_stored_count = 1,
                              .raw_content_truncated = raw.content_truncated ? 1 : 0,
                              .grep_count = 1};
    return mori_search_code_render_fixture(&data, json_format, &search_native_ops);
}
#endif
