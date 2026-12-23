/*
 * mcp_project_tools.c — MCP tools: check_index_coverage, index_status, delete_project,
 * manage_adr and ingest_traces.
 */
#include "mcp/mcp_private.h"

static void add_git_context_string(yyjson_mut_doc *doc, yyjson_mut_val *obj, const char *key,
                                   const char *value) {
    if (value) {
        yyjson_mut_obj_add_strcpy(doc, obj, key, value);
    } else {
        yyjson_mut_obj_add_null(doc, obj, key);
    }
}

static void add_git_context_json(yyjson_mut_doc *doc, yyjson_mut_val *obj, const char *root_path) {
    cbm_git_context_t ctx = {0};
    (void)cbm_git_context_resolve(root_path, &ctx);

    yyjson_mut_val *git = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_bool(doc, git, "is_git", ctx.is_git);
    yyjson_mut_obj_add_bool(doc, git, "is_worktree", ctx.is_worktree);
    yyjson_mut_obj_add_bool(doc, git, "is_detached", ctx.is_detached);
    yyjson_mut_obj_add_bool(doc, git, "root_exists", ctx.root_exists);
    add_git_context_string(doc, git, "worktree_root", ctx.worktree_root);
    add_git_context_string(doc, git, "git_dir", ctx.git_dir);
    add_git_context_string(doc, git, "git_common_dir", ctx.git_common_dir);
    add_git_context_string(doc, git, "canonical_root", ctx.canonical_root);
    add_git_context_string(doc, git, "branch", ctx.branch);
    add_git_context_string(doc, git, "branch_slug", ctx.branch_slug);
    add_git_context_string(doc, git, "head_sha", ctx.head_sha);
    add_git_context_string(doc, git, "base_sha", ctx.base_sha);
    yyjson_mut_obj_add_val(doc, obj, "git", git);

    cbm_git_context_free(&ctx);
}

/* Doc-comment references (index_status.doc_links): MENTIONS edges, the
 * unresolved rows per reason, and the layer's status. "error" when the
 * generation recorded a failed doc-link layer, when the doc_link_unresolved
 * table is missing (an index from before the layer: reindex), or when it
 * cannot be read. Samples (diagnostics=full) are rows ordered by reason,
 * path and line. */
#ifdef CBM_ENABLE_TEST_SEAMS
static atomic_int mcp_doc_links_sample_alloc_countdown = ATOMIC_VAR_INIT(CBM_NOT_FOUND);
static atomic_bool mcp_doc_links_sample_alloc_failed = ATOMIC_VAR_INIT(false);

void cbm_mcp_doc_links_test_fail_sample_alloc_after(int successful_copies) {
    atomic_store_explicit(&mcp_doc_links_sample_alloc_failed, false, memory_order_relaxed);
    atomic_store_explicit(&mcp_doc_links_sample_alloc_countdown,
                          successful_copies < 0 ? CBM_NOT_FOUND : successful_copies,
                          memory_order_relaxed);
}

bool cbm_mcp_doc_links_test_sample_alloc_failed(void) {
    return atomic_load_explicit(&mcp_doc_links_sample_alloc_failed, memory_order_relaxed);
}
#endif

/* The seam rejects an actual sample string allocation in yyjson's pool,
 * independently of when that pool needs another backing allocation. */
static yyjson_mut_val *doc_links_sample_string(yyjson_mut_doc *doc, const char *source,
                                               size_t length) {
    if (!doc || !source) {
        return NULL;
    }
#ifdef CBM_ENABLE_TEST_SEAMS
    int remaining =
        atomic_load_explicit(&mcp_doc_links_sample_alloc_countdown, memory_order_relaxed);
    while (remaining >= 0) {
        int next = remaining == 0 ? CBM_NOT_FOUND : remaining - 1;
        if (atomic_compare_exchange_weak_explicit(&mcp_doc_links_sample_alloc_countdown, &remaining,
                                                  next, memory_order_relaxed,
                                                  memory_order_relaxed)) {
            if (remaining == 0) {
                atomic_store_explicit(&mcp_doc_links_sample_alloc_failed, true,
                                      memory_order_relaxed);
                return NULL;
            }
            break;
        }
    }
#endif
    return yyjson_mut_strncpy(doc, source, length);
}

typedef struct {
    char text[CBM_DOC_LINK_PREVIEW_LONG_BYTES + 1];
    size_t length;
    size_t included;
    bool truncated;
    bool escaped;
} doc_link_preview_t;

/* A strict scalar decoder. Invalid input is represented one byte at a time
 * by the caller, including incomplete sequences at the end of the source. */
static size_t doc_link_scalar(const unsigned char *text, size_t length, uint32_t *scalar) {
    if (!length) {
        return 0;
    }
    unsigned char first = text[0];
    if (first < 0x80) {
        *scalar = first;
        return 1;
    }
    size_t width;
    uint32_t value;
    if (first >= 0xC2 && first <= 0xDF) {
        width = 2;
        value = first & 0x1F;
    } else if (first >= 0xE0 && first <= 0xEF) {
        width = 3;
        value = first & 0x0F;
    } else if (first >= 0xF0 && first <= 0xF4) {
        width = 4;
        value = first & 0x07;
    } else {
        return 0;
    }
    if (length < width || (first == 0xE0 && text[1] < 0xA0) || (first == 0xED && text[1] > 0x9F) ||
        (first == 0xF0 && text[1] < 0x90) || (first == 0xF4 && text[1] > 0x8F)) {
        return 0;
    }
    for (size_t i = 1; i < width; i++) {
        if ((text[i] & 0xC0) != 0x80) {
            return 0;
        }
        value = (value << 6) | (text[i] & 0x3F);
    }
    *scalar = value;
    return width;
}

/* `unsigned long` (at least 32 bits by the standard), not uint32_t: the
 * vendored yyjson.h has a fallback typedef chain for uint32_t, and an
 * analysis that cannot evaluate it takes uint32_t for a 16-bit type and the
 * tag block's bounds for out of range. */
static bool doc_link_visible_escape(unsigned long scalar) {
    return scalar < 0x20 || scalar == 0x7F || (scalar >= 0x200B && scalar <= 0x200F) ||
           (scalar >= 0x202A && scalar <= 0x202E) || (scalar >= 0x2066 && scalar <= 0x2069) ||
           (scalar >= 0xE0000 && scalar <= 0xE007F);
}

/* Output tokens are complete scalars or visible escapes. Lookahead bytes do
 * not count as included source, and the shared transport encoder is not used. */
static bool doc_link_format_preview(const cbm_doc_link_preview_text_t *source, size_t budget,
                                    doc_link_preview_t *out) {
    memset(out, 0, sizeof(*out));
    if (!source->text || budget >= sizeof(out->text) ||
        source->length > budget + CBM_DOC_LINK_PREVIEW_LOOKAHEAD ||
        source->original_bytes < source->length) {
        return false;
    }
    const unsigned char *text = (const unsigned char *)source->text;
    bool reserved = (source->length >= 7 && memcmp(text, "@bytes:", 7) == 0) ||
                    (source->length >= 6 && memcmp(text, "@utf8:", 6) == 0);
    while (out->included < source->length && out->length < budget) {
        const unsigned char *at = text + out->included;
        uint32_t scalar = 0;
        size_t consumed = doc_link_scalar(at, source->length - out->included, &scalar);
        char escape[16];
        const char *token = (const char *)at;
        size_t bytes = consumed;
        bool escaped = false;
        if (!consumed) {
            int written = snprintf(escape, sizeof(escape), "\\x%02X", (unsigned int)at[0]);
            if (written < 0 || (size_t)written >= sizeof(escape)) {
                return false;
            }
            consumed = 1;
            bytes = (size_t)written;
            token = escape;
            escaped = true;
        } else if (scalar == '\\') {
            token = "\\\\";
            bytes = 2;
            escaped = true;
        } else if (doc_link_visible_escape(scalar) || (out->included == 0 && reserved)) {
            int written = snprintf(escape, sizeof(escape), "\\u{%04X}", (unsigned int)scalar);
            if (written < 0 || (size_t)written >= sizeof(escape)) {
                return false;
            }
            bytes = (size_t)written;
            token = escape;
            escaped = true;
        }
        if (bytes > budget - out->length) {
            break;
        }
        memcpy(out->text + out->length, token, bytes);
        out->length += bytes;
        out->included += consumed;
        out->escaped = out->escaped || escaped;
    }
    out->text[out->length] = '\0';
    out->truncated = out->included < source->original_bytes;
    return true;
}

/* Neither array is attached to the report until every row and metadata entry
 * has been constructed. The JSON document owns all intermediate allocations. */
static bool doc_link_preview_samples(yyjson_mut_doc *doc, const cbm_doc_link_preview_row_t *rows,
                                     int count, yyjson_mut_val **samples_out,
                                     yyjson_mut_val **metadata_out) {
    yyjson_mut_val *samples = yyjson_mut_arr(doc);
    yyjson_mut_val *metadata = yyjson_mut_arr(doc);
    if (!samples || !metadata) {
        return false;
    }
    static const char *const names[] = {"rel_path", "syntax", "raw", "reason"};
    int emitted = 0;
    for (int i = 0; i < count; i++) {
        if (!rows[i].rel_path.original_bytes) {
            continue;
        }
        const cbm_doc_link_preview_text_t *fields[] = {&rows[i].rel_path, &rows[i].syntax,
                                                       &rows[i].raw, &rows[i].reason};
        yyjson_mut_val *sample = yyjson_mut_obj(doc);
        if (!sample) {
            return false;
        }
        for (int field = 0; field < 4; field++) {
            size_t budget = field == 0 || field == 2 ? CBM_DOC_LINK_PREVIEW_LONG_BYTES
                                                     : CBM_DOC_LINK_PREVIEW_SHORT_BYTES;
            doc_link_preview_t preview;
            if (!doc_link_format_preview(fields[field], budget, &preview)) {
                return false;
            }
            yyjson_mut_val *value = doc_links_sample_string(doc, preview.text, preview.length);
            if (!value || !yyjson_mut_obj_add_val(doc, sample, names[field], value) ||
                (field == 0 && !yyjson_mut_obj_add_int(doc, sample, "line", rows[i].line))) {
                return false;
            }
            if (preview.truncated || preview.escaped) {
                yyjson_mut_val *entry = yyjson_mut_obj(doc);
                if (!entry || !yyjson_mut_obj_add_int(doc, entry, "sample_index", emitted) ||
                    !yyjson_mut_obj_add_str(doc, entry, "field", names[field]) ||
                    !yyjson_mut_obj_add_uint(doc, entry, "original_bytes",
                                             fields[field]->original_bytes) ||
                    !yyjson_mut_obj_add_uint(doc, entry, "included_source_bytes",
                                             preview.included) ||
                    !yyjson_mut_obj_add_bool(doc, entry, "truncated", preview.truncated) ||
                    !yyjson_mut_obj_add_bool(doc, entry, "escaped", preview.escaped) ||
                    !yyjson_mut_arr_append(metadata, entry)) {
                    return false;
                }
            }
        }
        if (!yyjson_mut_arr_append(samples, sample)) {
            return false;
        }
        emitted++;
    }
    *samples_out = samples;
    *metadata_out = yyjson_mut_arr_size(metadata) ? metadata : NULL;
    return true;
}

/* True for a reason the doc-link layer writes. The table is read back from
 * the database: any other text in it was not written by this layer, and
 * never becomes a key of the report. */
static bool doc_link_reason_known(const char *reason) {
    for (int r = 0; r < CBM_DOCLINK_REASON_COUNT; r++) {
        if (strcmp(reason, cbm_doclink_reason_name(r)) == 0) {
            return true;
        }
    }
    return false;
}

static bool add_doc_links_report(yyjson_mut_doc *doc, yyjson_mut_val *root, cbm_store_t *store,
                                 const char *project, bool with_samples) {
    int mentions = cbm_store_count_edges_by_type(store, project, "MENTIONS");
    cbm_doc_link_reason_count_t *reasons = NULL;
    int nreasons = 0;
    cbm_doc_link_row_t *unused_samples = NULL;
    int unused_count = 0;
    bool present = false;
    int rc = cbm_store_doc_links_summary(store, project, &reasons, &nreasons, &unused_samples,
                                         &unused_count, 0, &present);
    cbm_doc_link_preview_row_t *rows = NULL;
    int count = 0;
    yyjson_mut_val *samples = NULL;
    yyjson_mut_val *metadata = NULL;
    bool sample_failed = with_samples && rc != CBM_STORE_OK;
    if (with_samples && rc == CBM_STORE_OK) {
        bool preview_present = false;
        int preview_rc =
            cbm_store_doc_links_preview(store, project, &rows, &count, &preview_present);
        sample_failed = preview_rc != CBM_STORE_OK || preview_present != present;
        if (!sample_failed) {
            sample_failed = !doc_link_preview_samples(doc, rows, count, &samples, &metadata);
        }
    }
    bool error = rc != CBM_STORE_OK || mentions < 0 || !present || sample_failed;
    bool built = false;
    int64_t unrecognized = 0;
    yyjson_mut_val *dl = yyjson_mut_obj(doc);
    yyjson_mut_val *unresolved = yyjson_mut_obj(doc);
    if (!dl || !unresolved) {
        goto cleanup;
    }
    for (int i = 0; i < nreasons; i++) {
        if (strcmp(reasons[i].reason, "error") == 0) {
            error = true;
            continue;
        }
        if (!doc_link_reason_known(reasons[i].reason)) {
            /* rows this layer did not write: counted under one fixed key */
            unrecognized += reasons[i].count;
            error = true;
            continue;
        }
        yyjson_mut_val *key = yyjson_mut_strcpy(doc, reasons[i].reason);
        yyjson_mut_val *number = yyjson_mut_int(doc, reasons[i].count);
        if (!key || !number || !yyjson_mut_obj_add(unresolved, key, number)) {
            goto cleanup;
        }
    }
    if (unrecognized > 0 &&
        !yyjson_mut_obj_add_int(doc, unresolved, "unrecognized_reason", unrecognized)) {
        goto cleanup;
    }
    if (!yyjson_mut_obj_add_int(doc, dl, "mentions", mentions < 0 ? 0 : mentions) ||
        !yyjson_mut_obj_add_val(doc, dl, "unresolved", unresolved) ||
        !yyjson_mut_obj_add_str(doc, dl, "status", error ? "error" : "ok")) {
        goto cleanup;
    }
    if (error) {
        const char *hint =
            sample_failed && rc == CBM_STORE_OK
                ? "Doc-link samples could not be prepared; retry index_status."
                : (!present && rc == CBM_STORE_OK
                       ? "This index predates doc-comment links; re-run "
                         "index_repository(repo_path=...)."
                       : "The doc-link layer failed or its table could not be read; re-run "
                         "index_repository(repo_path=...).");
        if (!yyjson_mut_obj_add_str(doc, dl, "hint", hint)) {
            goto cleanup;
        }
    }
    if (with_samples && !sample_failed) {
        if (!yyjson_mut_obj_add_val(doc, dl, "samples", samples)) {
            goto cleanup;
        }
        if (metadata &&
            (!yyjson_mut_obj_add_val(doc, dl, "samples_preview", metadata) ||
             !yyjson_mut_obj_add_str(doc, dl, "samples_preview_note",
                                     "Sample text is shown as previews; complete values remain "
                                     "in doc_link_unresolved."))) {
            goto cleanup;
        }
    }
    /* A failed append leaves this whole report unattached. The caller discards
     * the document and uses its existing MCP allocation-error response. */
    built = yyjson_mut_obj_add_val(doc, root, "doc_links", dl);
cleanup:
    if (error && (rc != CBM_STORE_OK || sample_failed)) {
        cbm_log_warn("index_status.doc_links", "project", project, "reason", "read_failed");
    }
    cbm_store_free_doc_link_reasons(reasons, nreasons);
    cbm_store_free_doc_links(unused_samples, unused_count);
    cbm_store_free_doc_link_previews(rows, count);
    return built;
}

/* Indexing-coverage report (#963), attached to index_status: the best-effort
 * signal from the separate index_coverage table (coverage is metadata ABOUT
 * the graph, stored outside it). Full per-project list, capped generously. */
enum { COVERAGE_FILE_CAP = 500 };

static void add_coverage_report(yyjson_mut_doc *doc, yyjson_mut_val *root, cbm_store_t *store,
                                const char *project, const char *indexed_at, int sample_limit) {
    cbm_coverage_row_t *rows = NULL;
    int count = 0;
    (void)cbm_store_coverage_get(store, project, &rows, &count);
    cbm_coverage_meta_t meta = {0};
    bool have_meta = cbm_store_coverage_meta_get(store, project, &meta) == CBM_STORE_OK;

    yyjson_mut_val *pp_files = yyjson_mut_arr(doc);
    yyjson_mut_val *pu_files = yyjson_mut_arr(doc);
    yyjson_mut_val *unresolved_files = yyjson_mut_arr(doc);
    yyjson_mut_val *sk_files = yyjson_mut_arr(doc);
    yyjson_mut_val *ni_dirs = yyjson_mut_arr(doc);
    yyjson_mut_val *ni_files = yyjson_mut_arr(doc);
    int pp_n = 0;
    int pu_n = 0;
    int unresolved_n = 0;
    int sk_n = 0;
    int ni_dir_n = 0;
    int ni_file_n = 0;
    for (int i = 0; i < count; i++) {
        const char *kind = rows[i].kind ? rows[i].kind : "";
        if (strcmp(kind, "parse_partial") == 0) {
            if (pp_n < sample_limit) {
                yyjson_mut_val *fe = yyjson_mut_obj(doc);
                yyjson_mut_obj_add_strcpy(doc, fe, "path", rows[i].rel_path);
                yyjson_mut_obj_add_strcpy(doc, fe, "error_ranges",
                                          rows[i].detail ? rows[i].detail : "");
                yyjson_mut_arr_add_val(pp_files, fe);
            }
            pp_n++;
        } else if (strcmp(kind, "parse_unusable") == 0) {
            /* Needs its own branch. The catch-all below builds skipped[], and
             * a reader who finds a file there believes it was never indexed. */
            if (pu_n < COVERAGE_FILE_CAP) {
                yyjson_mut_val *fe = yyjson_mut_obj(doc);
                yyjson_mut_obj_add_strcpy(doc, fe, "path", rows[i].rel_path);
                yyjson_mut_obj_add_bool(doc, fe, "whole_file", true);
                /* The end of the range, not the length of the file. A grammar
                 * can end an error node past the last line, so this number can
                 * be larger than the file. See range_end_is_not_file_length. */
                const char *dash = rows[i].detail ? strchr(rows[i].detail, '-') : NULL;
                yyjson_mut_obj_add_int(doc, fe, "range_end", dash ? atoi(dash + 1) : 0);
                yyjson_mut_arr_add_val(pu_files, fe);
            }
            pu_n++;
        } else if (strcmp(kind, "unresolved_calls") == 0) {
            if (unresolved_n < sample_limit) {
                yyjson_mut_arr_add_strcpy(doc, unresolved_files, rows[i].rel_path);
            }
            unresolved_n++;
        } else if (strcmp(kind, "not_indexed_dir") == 0) {
            if (ni_dir_n < sample_limit) {
                yyjson_mut_arr_add_strcpy(doc, ni_dirs, rows[i].rel_path);
            }
            ni_dir_n++;
        } else if (strcmp(kind, "not_indexed_file") == 0) {
            if (ni_file_n < sample_limit) {
                yyjson_mut_val *fe = yyjson_mut_obj(doc);
                yyjson_mut_obj_add_strcpy(doc, fe, "path", rows[i].rel_path);
                yyjson_mut_obj_add_strcpy(doc, fe, "reason", rows[i].detail ? rows[i].detail : "");
                yyjson_mut_arr_add_val(ni_files, fe);
            }
            ni_file_n++;
        } else {
            if (sk_n < sample_limit) {
                yyjson_mut_val *fe = yyjson_mut_obj(doc);
                yyjson_mut_obj_add_strcpy(doc, fe, "path", rows[i].rel_path);
                yyjson_mut_obj_add_strcpy(doc, fe, "reason", rows[i].detail ? rows[i].detail : "");
                yyjson_mut_obj_add_strcpy(doc, fe, "phase", rows[i].kind ? rows[i].kind : "");
                yyjson_mut_arr_add_val(sk_files, fe);
            }
            sk_n++;
        }
    }
    cbm_store_free_coverage(rows, count);

    /* Discovery retains a bounded sample of ignored files but records the
     * exact uncapped total atomically beside it. Counts-only status must use
     * that authoritative total: reporting only the stored rows makes a lean
     * response look complete precisely when the discovery cap was hit. */
    bool generation_matches =
        have_meta && indexed_at && meta.generation && strcmp(indexed_at, meta.generation) == 0;
    bool ignored_total_authoritative = generation_matches && meta.ignored_files_total >= ni_file_n;
    int ni_file_total = ni_file_n;
    if (ignored_total_authoritative) {
        ni_file_total = meta.ignored_files_total;
    }
    cbm_store_coverage_meta_clear(&meta);
    int ni_files_shown = ni_file_n < sample_limit ? ni_file_n : sample_limit;

    yyjson_mut_val *pp = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_val(doc, pp, "files", pp_files);
    yyjson_mut_obj_add_int(doc, pp, "count", pp_n);
    yyjson_mut_obj_add_bool(doc, pp, "truncated", pp_n > sample_limit);
    if (pp_n > sample_limit) {
        yyjson_mut_obj_add_int(doc, pp, "omitted", pp_n - sample_limit);
    }
    yyjson_mut_obj_add_val(doc, root, "parse_partial", pp);

    /* Indexed, but the parse failed across nearly the whole file, so naming
     * line ranges helps nobody — read the source instead. */
    yyjson_mut_val *pu = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_val(doc, pu, "files", pu_files);
    yyjson_mut_obj_add_int(doc, pu, "count", pu_n);
    yyjson_mut_obj_add_bool(doc, pu, "truncated", pu_n > COVERAGE_FILE_CAP);
    yyjson_mut_obj_add_val(doc, root, "parse_unusable", pu);

    yyjson_mut_val *unresolved = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_val(doc, unresolved, "files", unresolved_files);
    yyjson_mut_obj_add_int(doc, unresolved, "count", unresolved_n);
    yyjson_mut_obj_add_bool(doc, unresolved, "truncated", unresolved_n > sample_limit);
    yyjson_mut_obj_add_val(doc, root, "unresolved_calls", unresolved);

    yyjson_mut_val *sk = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_val(doc, sk, "files", sk_files);
    yyjson_mut_obj_add_int(doc, sk, "count", sk_n);
    yyjson_mut_obj_add_bool(doc, sk, "truncated", sk_n > sample_limit);
    if (sk_n > sample_limit) {
        yyjson_mut_obj_add_int(doc, sk, "omitted", sk_n - sample_limit);
    }
    yyjson_mut_obj_add_val(doc, root, "skipped", sk);

    /* By-design exclusions (#963 "purposely not indexed"): a deliberate,
     * deterministic class — NOT a failure and NOT best-effort. Dirs are
     * exhaustive; per-file entries are capped in discovery (2000) with the
     * truncation explicit. */
    yyjson_mut_val *ni = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_val(doc, ni, "dirs", ni_dirs);
    yyjson_mut_obj_add_int(doc, ni, "dirs_count", ni_dir_n);
    yyjson_mut_obj_add_val(doc, ni, "files", ni_files);
    yyjson_mut_obj_add_int(doc, ni, "files_count", ni_file_total);
    if (!ignored_total_authoritative) {
        yyjson_mut_obj_add_str(doc, ni, "files_count_relation", "gte");
    }
    yyjson_mut_obj_add_bool(doc, ni, "truncated",
                            ni_dir_n > sample_limit || ni_file_total > ni_files_shown);
    if (ni_dir_n > sample_limit) {
        yyjson_mut_obj_add_int(doc, ni, "dirs_omitted", ni_dir_n - sample_limit);
    }
    if (ni_file_total > ni_files_shown) {
        yyjson_mut_obj_add_int(doc, ni, "files_omitted", ni_file_total - ni_files_shown);
    }
    if (sample_limit > 0 && (ni_dir_n > 0 || ni_file_total > 0)) {
        yyjson_mut_obj_add_str(doc, ni, "note",
                               "Purposely not indexed — excluded BY DESIGN via "
                               "gitignore/.cbmignore/skip-lists (see each file's reason). Not an "
                               "error: change the ignore rules and re-index to include them.");
    }
    yyjson_mut_obj_add_val(doc, root, "not_indexed", ni);

    if (sample_limit > 0 && (pp_n > 0 || sk_n > 0 || unresolved_n > 0)) {
        yyjson_mut_obj_add_str(
            doc, root, "coverage_note",
            "Best-effort signal, not a completeness guarantee: parse_partial files WERE indexed, "
            "but constructs inside the listed line ranges (1-based) MAY be missing from the graph "
            "(tree-sitter error recovery still salvages some). skipped files were not indexed at "
            "all. Prefer text search (grep) for flagged files/ranges. Files absent from this list "
            "are NOT guaranteed to be fully indexed. (not_indexed entries are a separate, "
            "BY-DESIGN class — deliberate ignore rules, not failures.) "
            "Unresolved callsites need source verification because CALLS totals may be "
            "incomplete.");
    }
}

enum {
    COVERAGE_PATH_MAX = 128,
    COVERAGE_SCOPE_MAX = 32,
    COVERAGE_SCOPE_DEFAULT_LIMIT = 200,
    COVERAGE_SCOPE_MAX_LIMIT = 1000,
    COVERAGE_RANGE_MAX = 256, /* matches CBM_MAX_ERROR_REGIONS — a lower value here
                                 would just move the silent clip downstream */
};

/* Normalize an untrusted repository-relative path without touching the
 * filesystem. Absolute paths, drive/UNC paths, control bytes, and any `..`
 * component are rejected. A root scope (`.`) normalizes to the empty prefix. */
static coverage_path_result_t coverage_normalize_rel(const char *input, bool allow_root, char *out,
                                                     size_t out_size) {
    if (!input || !out || out_size == 0U) {
        return COVERAGE_PATH_INVALID;
    }
    out[0] = '\0';
    size_t len = strlen(input);
    if (len == 0U || len >= out_size || input[0] == '/' || input[0] == '\\' ||
        (len >= 2U && isalpha((unsigned char)input[0]) && input[1] == ':')) {
        return COVERAGE_PATH_OUTSIDE;
    }

    size_t in = 0U;
    size_t written = 0U;
    while (in < len) {
        while (in < len && (input[in] == '/' || input[in] == '\\')) {
            in++;
        }
        if (in >= len) {
            break;
        }
        size_t start = in;
        while (in < len && input[in] != '/' && input[in] != '\\') {
            unsigned char c = (unsigned char)input[in];
            if (c < 0x20U) {
                return COVERAGE_PATH_INVALID;
            }
            in++;
        }
        size_t part_len = in - start;
        if (part_len == 1U && input[start] == '.') {
            continue;
        }
        if (part_len == 2U && input[start] == '.' && input[start + 1U] == '.') {
            return COVERAGE_PATH_OUTSIDE;
        }
        if (written > 0U) {
            if (written + 1U >= out_size) {
                return COVERAGE_PATH_INVALID;
            }
            out[written++] = '/';
        }
        if (written + part_len >= out_size) {
            return COVERAGE_PATH_INVALID;
        }
        memcpy(out + written, input + start, part_len);
        written += part_len;
    }
    out[written] = '\0';
    return written > 0U || allow_root ? COVERAGE_PATH_OK : COVERAGE_PATH_INVALID;
}

bool cbm_mcp_normalize_read_path(const char *path, char *normalized, size_t capacity) {
    return coverage_normalize_rel(path, false, normalized, capacity) == COVERAGE_PATH_OK;
}

static cbm_mcp_coverage_path_normalizer_fn coverage_path_normalizer;

void cbm_mcp_set_coverage_path_normalizer(cbm_mcp_coverage_path_normalizer_fn normalizer) {
    coverage_path_normalizer = normalizer;
}

static coverage_path_result_t coverage_normalize_request_path(const char *input, bool allow_root,
                                                              char *out, size_t out_size) {
    if (coverage_path_normalizer) {
        cbm_log_debug("check_index_coverage.normalize", "backend", "rust");
        return coverage_path_normalizer(input, allow_root, out, out_size);
    }
    return coverage_normalize_rel(input, allow_root, out, out_size);
}

/* #2585: the store generation ("u<db_uid>g<mutation_gen>") advances on every
 * index run, incremental ones included, and on every publication. It is read
 * when the response is built and names the publication current then; it does
 * not make the response one atomic read of that publication.
 * metadata.generation names the coverage-recording run and stays fixed across
 * incremental re-indexes. Empty when unreadable. */
static void mcp_add_store_generation(yyjson_mut_doc *doc, yyjson_mut_val *obj, cbm_store_t *store) {
    char generation[QUERY_GRAPH_GENERATION_CAP] = "";
    if (!store || cbm_store_generation(store, generation, sizeof(generation)) != CBM_STORE_OK) {
        generation[0] = '\0';
    }
    yyjson_mut_obj_add_strcpy(doc, obj, "store_generation", generation);
}

/* #2585: file_hashes.sha256 is the SHA-256 of the raw bytes the indexer read
 * (pipeline_incremental.c semantic_manifest_hash_file). Recomputing it is the
 * only way to say the bytes on disk are the bytes that were indexed: mtime and
 * size miss a same-size edit whose timestamp was preserved (cp -p, rsync -t,
 * archive extraction), and go stale when identical bytes are rewritten. */
static bool mcp_file_sha256_hex(const char *abs_path, char out[CBM_SHA256_HEX_LEN + 1]) {
    FILE *file = cbm_fopen(abs_path, "rb");
    if (!file) {
        return false;
    }
    cbm_sha256_ctx sha;
    cbm_sha256_init(&sha);
    unsigned char buf[CBM_SZ_4K];
    size_t len;
    while ((len = fread(buf, 1, sizeof(buf), file)) > 0) {
        cbm_sha256_update(&sha, buf, len);
    }
    bool valid = !ferror(file);
    if (fclose(file) != 0) {
        valid = false;
    }
    if (!valid) {
        return false;
    }
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(&sha, digest);
    static const char hex[] = "0123456789abcdef";
    for (int i = 0; i < CBM_SHA256_DIGEST_LEN; i++) {
        out[i * 2] = hex[digest[i] >> 4];
        out[i * 2 + 1] = hex[digest[i] & 0x0f];
    }
    out[CBM_SHA256_HEX_LEN] = '\0';
    return true;
}

/* True when the recorded content hash is a well-formed SHA-256 the current
 * bytes can be compared against. */
static bool mcp_recorded_sha256(const char *sha) {
    if (!sha || strlen(sha) != CBM_SHA256_HEX_LEN) {
        return false;
    }
    for (int i = 0; i < CBM_SHA256_HEX_LEN; i++) {
        if (!((sha[i] >= '0' && sha[i] <= '9') || (sha[i] >= 'a' && sha[i] <= 'f'))) {
            return false;
        }
    }
    return true;
}

/* #2585: read a whole file into *bytes (released with cbm_sb_free), so that
 * the bytes a response serves are the bytes whose hash was checked. */
static bool mcp_read_file_bytes(const char *abs_path, cbm_sb_t *bytes) {
    cbm_sb_init(bytes);
    FILE *file = cbm_fopen(abs_path, "rb");
    if (!file) {
        return false;
    }
    char buf[CBM_SZ_4K];
    size_t len;
    while ((len = fread(buf, 1, sizeof(buf), file)) > 0) {
        cbm_sb_append_n(bytes, buf, len);
    }
    bool valid = !ferror(file) && !bytes->oom;
    if (fclose(file) != 0) {
        valid = false;
    }
    if (!valid) {
        cbm_sb_free(bytes);
    }
    return valid;
}

/* A path is current when its bytes were verified to be the indexed bytes,
 * whatever its recorded metadata says. A metadata match whose content could not
 * be verified is not: it is the verdict the hash check exists to replace. */
bool cbm_mcp_coverage_freshness_current(const char *freshness, bool content_verified) {
    return content_verified && freshness &&
           (strcmp(freshness, "metadata_match") == 0 || strcmp(freshness, "content_match") == 0);
}

/* Freshness of one tracked path. With a recorded content hash the verdict is
 * by content: "metadata_match" (metadata and bytes agree), "content_changed"
 * (metadata agrees, bytes differ), "content_match" (metadata is stale, bytes
 * are identical) or "metadata_changed" (both differ). Without one it falls
 * back to metadata alone and *content_verified stays false.
 *
 * When captured is non-NULL, the file is read once into it (released with
 * cbm_sb_free) and the verdict is about exactly those bytes, so a caller
 * serving them cannot race a concurrent write. *captured_ok stays false when
 * the path never reached the file (missing, outside, not tracked,
 * unreadable). */
const char *cbm_mcp_coverage_path_freshness_capture(cbm_store_t *store, const char *project,
                                                    const char *root_path, const char *rel_path,
                                                    bool *outside, bool *content_verified,
                                                    cbm_sb_t *captured, bool *captured_ok) {
    *outside = false;
    *content_verified = false;
    if (captured) {
        cbm_sb_init(captured);
        *captured_ok = false;
    }
    if (!root_path || !root_path[0]) {
        return "unavailable";
    }
    char abs_path[CBM_SZ_4K];
    int n = snprintf(abs_path, sizeof(abs_path), "%s%s%s", root_path,
                     root_path[strlen(root_path) - 1U] == '/' ? "" : "/", rel_path);
    if (n < 0 || (size_t)n >= sizeof(abs_path)) {
        return "unavailable";
    }
    /* #1714: mtime_ns must come from the SAME source the indexer recorded it
     * with — cbm_path_info_utf8. Recomputing from struct stat truncates to
     * seconds on Windows (st_mtime), while the file_hashes record carries
     * FILETIME-resolution nanoseconds, so a byte-identical file never matched
     * and every path was reported metadata_changed. */
    cbm_path_info_t info;
    if (cbm_path_info_utf8(abs_path, &info) != 0) {
        return "missing";
    }
    if (!cbm_path_within_root(root_path, abs_path)) {
        *outside = true;
        return "outside_project";
    }

    cbm_file_hash_t hash = {0};
    int rc = cbm_store_get_file_hash(store, project, rel_path, &hash);
    if (rc == CBM_STORE_NOT_FOUND) {
        return "not_tracked";
    }
    if (rc != CBM_STORE_OK) {
        return "unavailable";
    }
    bool matches = hash.mtime_ns == info.mtime_ns && hash.size == info.size;
    char current[CBM_SHA256_HEX_LEN + 1] = "";
    bool hashed = false;
    if (captured) {
        *captured_ok = mcp_read_file_bytes(abs_path, captured);
        if (*captured_ok) {
            cbm_sha256_hex(captured->buf ? captured->buf : "", captured->len, current);
            hashed = true;
        }
    } else {
        hashed = mcp_recorded_sha256(hash.sha256) && mcp_file_sha256_hex(abs_path, current);
    }
    bool verifiable = mcp_recorded_sha256(hash.sha256) && hashed;
    bool same_bytes = verifiable && strcmp(current, hash.sha256) == 0;
    cbm_store_clear_file_hash(&hash);
    if (!verifiable) {
        return matches ? "metadata_match" : "metadata_changed";
    }
    *content_verified = true;
    if (matches) {
        return same_bytes ? "metadata_match" : "content_changed";
    }
    return same_bytes ? "content_match" : "metadata_changed";
}

static const char *coverage_path_freshness(cbm_store_t *store, const char *project,
                                           const char *root_path, const char *rel_path,
                                           bool *outside, bool *content_verified) {
    return cbm_mcp_coverage_path_freshness_capture(store, project, root_path, rel_path, outside,
                                                   content_verified, NULL, NULL);
}

/* Read an "start-end,start-end,...[,+<N>]" string into a JSON ranges array.
 *
 * The optional trailing "+<N>" says the producer's own cap threw N ranges away.
 * Without reading it, a clipped list arrives here looking complete: the loop
 * below stops at the '+' with no error and no leftover, so the row would claim
 * a short, tidy set of ranges that is in fact missing entries. Set
 * "ranges_truncated": true whenever ranges were lost — either by that marker,
 * or by COVERAGE_RANGE_MAX stopping this loop. */
static bool coverage_add_ranges(yyjson_mut_doc *doc, yyjson_mut_val *row, const char *detail) {
    if (!detail || !detail[0]) {
        return false;
    }
    yyjson_mut_val *ranges = yyjson_mut_arr(doc);
    const char *p = detail;
    int emitted = 0;
    bool truncated = false;
    while (*p && emitted < COVERAGE_RANGE_MAX) {
        while (*p == ' ' || *p == ',') {
            p++;
        }
        if (*p == '+') {
            truncated = true; /* the producer's cap dropped ranges we never saw */
            break;
        }
        if (!isdigit((unsigned char)*p)) {
            break;
        }
        char *endptr = NULL;
        long start = strtol(p, &endptr, 10);
        if (endptr == p || start <= 0 || start > INT32_MAX) {
            break;
        }
        p = endptr;
        long end = start;
        if (*p == '-') {
            p++;
            long parsed = strtol(p, &endptr, 10);
            if (endptr == p || parsed < start || parsed > INT32_MAX) {
                break;
            }
            end = parsed;
            p = endptr;
        }
        yyjson_mut_val *range = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_int(doc, range, "start", start);
        yyjson_mut_obj_add_int(doc, range, "end", end);
        yyjson_mut_arr_add_val(ranges, range);
        emitted++;
        while (*p == ' ') {
            p++;
        }
        if (*p && *p != ',') {
            break;
        }
    }
    if (emitted >= COVERAGE_RANGE_MAX && *p) {
        truncated = true; /* our own limit stopped the loop with input left over */
    }
    if (emitted > 0) {
        yyjson_mut_obj_add_val(doc, row, "ranges", ranges);
    }
    /* Losing ranges to the producer's cap and losing them to this reader's cap
     * are the same fact for a caller: the list is short and what is missing is
     * unknown. One flag says so, whether or not any range survived. */
    if (truncated) {
        yyjson_mut_obj_add_bool(doc, row, "ranges_truncated", true);
    }
    return emitted > 0;
}

static void coverage_add_row_json(yyjson_mut_doc *doc, yyjson_mut_val *array,
                                  const cbm_coverage_row_t *row, const char *requested_path,
                                  bool diagnostics_full) {
    yyjson_mut_val *item = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_strcpy(doc, item, "path", row->rel_path ? row->rel_path : "");
    yyjson_mut_obj_add_strcpy(doc, item, "kind", row->kind ? row->kind : "");
    if (requested_path) {
        yyjson_mut_obj_add_str(
            doc, item, "match",
            row->rel_path && strcmp(row->rel_path, requested_path) == 0 ? "exact" : "ancestor");
    }
    bool ranges_added = false;
    if (row->kind &&
        (strcmp(row->kind, "parse_partial") == 0 || strcmp(row->kind, "parse_unusable") == 0)) {
        ranges_added = coverage_add_ranges(doc, item, row->detail);
    }
    /* A parse_partial detail such as "3-4,9" is byte-for-byte redundant once
     * represented as typed ranges. Preserve raw storage diagnostics on request,
     * and preserve every non-range detail by default because it may explain why
     * a file was skipped or excluded. */
    if (diagnostics_full || !ranges_added) {
        yyjson_mut_obj_add_strcpy(doc, item, "detail", row->detail ? row->detail : "");
    }
    yyjson_mut_arr_add_val(array, item);
}

enum { COVERAGE_EXCLUDED_PREFIX_LENGTH = 11 };

enum {
    COVERAGE_STATUS_PARSE,
    COVERAGE_STATUS_EXCLUDED,
    COVERAGE_STATUS_SKIPPED,
    COVERAGE_STATUS_UNRESOLVED,
    COVERAGE_STATUS_PASSES
};

static const char *coverage_row_status(const char *kind, int pass) {
    kind = kind ? kind : "";
    if (pass == COVERAGE_STATUS_PARSE) {
        if (strcmp(kind, "parse_unusable") == 0) {
            return "unusable";
        }
        if (strcmp(kind, "parse_partial") == 0) {
            return "partial";
        }
    }
    if (pass == COVERAGE_STATUS_EXCLUDED &&
        strncmp(kind, "not_indexed", COVERAGE_EXCLUDED_PREFIX_LENGTH) == 0) {
        return "excluded";
    }
    if (pass == COVERAGE_STATUS_SKIPPED && kind[0] && strcmp(kind, "unresolved_calls") != 0) {
        return "skipped";
    }
    if (pass == COVERAGE_STATUS_UNRESOLVED && strcmp(kind, "unresolved_calls") == 0) {
        return "unresolved_calls";
    }
    return NULL;
}

static bool coverage_unresolved_complete(bool have_meta, const cbm_coverage_meta_t *meta) {
    return have_meta && meta->unresolved_calls_complete;
}

static const char *coverage_status(const cbm_coverage_row_t *rows, int count,
                                   const char *requested_path, const char *recording_status,
                                   bool generation_matches, bool lookup_ok,
                                   bool exact_path_verified) {
    if (!lookup_ok) {
        return "coverage_unavailable";
    }
    bool exact = false;
    for (int i = 0; i < count; i++) {
        if (rows[i].rel_path && strcmp(rows[i].rel_path, requested_path) == 0) {
            exact = true;
            break;
        }
    }
    for (int pass = 0; pass < COVERAGE_STATUS_PASSES; pass++) {
        for (int i = 0; i < count; i++) {
            if (exact && (!rows[i].rel_path || strcmp(rows[i].rel_path, requested_path) != 0)) {
                continue;
            }
            const char *status = coverage_row_status(rows[i].kind, pass);
            if (status) {
                return status;
            }
        }
    }
    bool recording_complete = recording_status && strcmp(recording_status, "complete") == 0;
    bool truncated_exact_path_verified =
        exact_path_verified && recording_status && strcmp(recording_status, "truncated") == 0;
    if (!generation_matches || (!recording_complete && !truncated_exact_path_verified)) {
        return "coverage_unavailable";
    }
    return "no_recorded_issue";
}

static const char *coverage_recommended_action(const char *status, bool content_current) {
    if (!content_current) {
        return "read_source_and_reindex";
    }
    if (strcmp(status, "partial") == 0) {
        return "read_ranges_and_verify_scope";
    }
    if (strcmp(status, "unresolved_calls") == 0) {
        return "read_source_and_verify_calls";
    }
    if (strcmp(status, "unusable") == 0) {
        /* The ranges cover nearly the whole file, so sending a reader to them
         * is the same as sending them to the file. Say the useful thing. */
        return "read_source_directly";
    }
    if (strcmp(status, "skipped") == 0) {
        return "read_source_directly";
    }
    if (strcmp(status, "excluded") == 0) {
        return "read_source_or_change_ignore_rules";
    }
    if (strcmp(status, "no_recorded_issue") == 0) {
        return "use_graph_with_best_effort_caveat";
    }
    return "read_source_and_reindex";
}

static cbm_mcp_coverage_verdict_reader_fn coverage_verdict_reader;

void cbm_mcp_set_coverage_verdict_reader(cbm_mcp_coverage_verdict_reader_fn reader) {
    coverage_verdict_reader = reader;
}

static cbm_mcp_coverage_verdict_t coverage_path_verdict(
    const cbm_mcp_coverage_path_request_t *request) {
    if (coverage_verdict_reader) {
        return coverage_verdict_reader(request);
    }
    const char *status =
        request->outside
            ? "outside_project"
            : coverage_status(request->rows, (int)request->row_count, request->requested_path,
                              request->recording_status, request->generation_matches,
                              request->lookup_ok, request->exact_path_verified);
    return (cbm_mcp_coverage_verdict_t){
        .status = status,
        .recommended_action = coverage_recommended_action(status, request->content_current),
    };
}

char *cbm_mcp_handle_check_index_coverage(cbm_mcp_server_t *srv, const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    REQUIRE_STORE(store, project);

    yyjson_doc *adoc = yyjson_read(args, strlen(args), 0);
    yyjson_val *aroot = adoc ? yyjson_doc_get_root(adoc) : NULL;
    yyjson_val *paths = aroot ? yyjson_obj_get(aroot, "paths") : NULL;
    yyjson_val *scopes = aroot ? yyjson_obj_get(aroot, "scopes") : NULL;
    size_t path_count = paths && yyjson_is_arr(paths) ? yyjson_arr_size(paths) : 0U;
    size_t scope_count = scopes && yyjson_is_arr(scopes) ? yyjson_arr_size(scopes) : 0U;
    if (!aroot || (paths && !yyjson_is_arr(paths)) || (scopes && !yyjson_is_arr(scopes)) ||
        (path_count == 0U && scope_count == 0U) || path_count > COVERAGE_PATH_MAX ||
        scope_count > COVERAGE_SCOPE_MAX) {
        if (adoc) {
            yyjson_doc_free(adoc);
        }
        free(project);
        return cbm_mcp_text_result(
            "paths or scopes is required (arrays; max 128 paths and 32 scopes)", true);
    }

    int path_limit = cbm_mcp_get_int_arg(args, "path_limit", 20);
    int path_offset = cbm_mcp_get_int_arg(args, "path_offset", 0);
    if (path_limit < 1) {
        path_limit = 1;
    } else if (path_limit > COVERAGE_PATH_MAX) {
        path_limit = COVERAGE_PATH_MAX;
    }
    if (path_offset < 0) {
        path_offset = 0;
    }
    char *diagnostics = cbm_mcp_get_string_arg(args, "diagnostics");
    bool diagnostics_full = diagnostics && strcmp(diagnostics, "full") == 0;

    cbm_project_t proj = {0};
    bool have_project = cbm_store_get_project(store, project, &proj) == CBM_STORE_OK;
    cbm_coverage_meta_t meta = {0};
    bool have_meta = cbm_store_coverage_meta_get(store, project, &meta) == CBM_STORE_OK;
    bool generation_matches = have_project && have_meta && proj.indexed_at && meta.generation &&
                              strcmp(proj.indexed_at, meta.generation) == 0;
    const char *recording_status =
        have_meta && meta.recording_status ? meta.recording_status : "unknown";

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_strcpy(doc, root, "project", project);
    yyjson_mut_obj_add_str(doc, root, "signal", "best_effort");
    yyjson_mut_obj_add_strcpy(doc, root, "indexed_at",
                              have_project && proj.indexed_at ? proj.indexed_at : "");

    yyjson_mut_val *meta_obj = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_strcpy(doc, meta_obj, "generation",
                              have_meta && meta.generation ? meta.generation : "");
    yyjson_mut_obj_add_strcpy(doc, meta_obj, "index_mode",
                              have_meta && meta.index_mode ? meta.index_mode : "unknown");
    yyjson_mut_obj_add_strcpy(doc, meta_obj, "recorded_at",
                              have_meta && meta.recorded_at ? meta.recorded_at : "");
    yyjson_mut_obj_add_strcpy(doc, meta_obj, "recording_status", recording_status);
    yyjson_mut_obj_add_int(doc, meta_obj, "ignored_files_stored",
                           have_meta ? meta.ignored_files_stored : 0);
    yyjson_mut_obj_add_int(doc, meta_obj, "ignored_files_total",
                           have_meta ? meta.ignored_files_total : 0);
    yyjson_mut_obj_add_bool(doc, meta_obj, "hash_records_complete",
                            have_meta && meta.hash_records_complete);
    yyjson_mut_obj_add_bool(doc, meta_obj, "unresolved_calls_complete",
                            coverage_unresolved_complete(have_meta, &meta));
    yyjson_mut_obj_add_int(doc, meta_obj, "coverage_version",
                           have_meta ? meta.coverage_version : 0);
    yyjson_mut_obj_add_bool(doc, meta_obj, "generation_matches", generation_matches);
    mcp_add_store_generation(doc, meta_obj, store);
    yyjson_mut_obj_add_val(doc, root, "metadata", meta_obj);

    yyjson_mut_val *path_results = yyjson_mut_arr(doc);
    int path_returned = 0;
    size_t idx;
    size_t max;
    yyjson_val *value;
    if (paths) {
        yyjson_arr_foreach(paths, idx, max, value) {
            if (idx < (size_t)path_offset || idx >= (size_t)path_offset + (size_t)path_limit) {
                continue;
            }
            yyjson_mut_val *item = yyjson_mut_obj(doc);
            const char *input = yyjson_is_str(value) ? yyjson_get_str(value) : NULL;
            yyjson_mut_obj_add_strcpy(doc, item, "requested_path", input ? input : "");
            char rel[CBM_SZ_4K];
            coverage_path_result_t normalized =
                coverage_normalize_request_path(input, false, rel, sizeof(rel));
            if (normalized != COVERAGE_PATH_OK) {
                yyjson_mut_obj_add_str(doc, item, "status",
                                       normalized == COVERAGE_PATH_OUTSIDE ? "outside_project"
                                                                           : "invalid_path");
                yyjson_mut_obj_add_str(doc, item, "freshness", "unavailable");
                yyjson_mut_obj_add_str(doc, item, "recommended_action",
                                       "use_project_relative_path");
                yyjson_mut_arr_add_val(path_results, item);
                path_returned++;
                continue;
            }
            yyjson_mut_obj_add_strcpy(doc, item, "path", rel);
            cbm_coverage_row_t *rows = NULL;
            int row_count = 0;
            int cov_rc = cbm_store_coverage_get_path(store, project, rel, &rows, &row_count);
            bool lookup_ok = cov_rc == CBM_STORE_OK || cov_rc == CBM_STORE_NOT_FOUND;
            if (!lookup_ok) {
                row_count = 0;
                yyjson_mut_obj_add_str(doc, item, "coverage_lookup", "error");
            }
            bool outside = false;
            bool content_verified = false;
            const char *freshness =
                coverage_path_freshness(store, project, have_project ? proj.root_path : NULL, rel,
                                        &outside, &content_verified);
            bool content_current = cbm_mcp_coverage_freshness_current(freshness, content_verified);
            const cbm_mcp_coverage_path_request_t request = {
                .rows = rows,
                .row_count = (size_t)row_count,
                .requested_path = rel,
                .recording_status = recording_status,
                .outside = outside,
                .lookup_ok = lookup_ok,
                .generation_matches = generation_matches,
                .exact_path_verified = have_meta && meta.hash_records_complete && content_current,
                .content_current = content_current,
            };
            cbm_mcp_coverage_verdict_t verdict = coverage_path_verdict(&request);
            yyjson_mut_obj_add_strcpy(doc, item, "status", verdict.status);
            yyjson_mut_obj_add_strcpy(doc, item, "freshness", freshness);
            yyjson_mut_obj_add_bool(doc, item, "content_verified", content_verified);
            yyjson_mut_obj_add_strcpy(doc, item, "recommended_action", verdict.recommended_action);
            yyjson_mut_val *coverage = yyjson_mut_arr(doc);
            for (int i = 0; i < row_count; i++) {
                coverage_add_row_json(doc, coverage, &rows[i], rel, diagnostics_full);
            }
            yyjson_mut_obj_add_val(doc, item, "coverage", coverage);
            cbm_store_free_coverage(rows, row_count);
            yyjson_mut_arr_add_val(path_results, item);
            path_returned++;
        }
    }
    yyjson_mut_obj_add_val(doc, root, "paths", path_results);
    yyjson_mut_obj_add_int(doc, root, "path_total", (int64_t)path_count);
    yyjson_mut_obj_add_int(doc, root, "path_returned", path_returned);
    bool path_has_more = (size_t)path_offset + (size_t)path_returned < path_count;
    yyjson_mut_obj_add_bool(doc, root, "path_has_more", path_has_more);
    if (path_has_more) {
        yyjson_mut_obj_add_int(doc, root, "path_next_offset", path_offset + path_returned);
    }

    int scope_limit = cbm_mcp_get_int_arg(args, "scope_limit", 20);
    int scope_offset = cbm_mcp_get_int_arg(args, "scope_offset", 0);
    if (scope_limit < 1) {
        scope_limit = 1;
    } else if (scope_limit > COVERAGE_SCOPE_MAX_LIMIT) {
        scope_limit = COVERAGE_SCOPE_MAX_LIMIT;
    }
    if (scope_offset < 0) {
        scope_offset = 0;
    }
    yyjson_mut_val *scope_results = yyjson_mut_arr(doc);
    int scope_total = 0;
    int scope_returned = 0;
    if (scopes) {
        yyjson_arr_foreach(scopes, idx, max, value) {
            yyjson_mut_val *item = yyjson_mut_obj(doc);
            const char *input = yyjson_is_str(value) ? yyjson_get_str(value) : NULL;
            yyjson_mut_obj_add_strcpy(doc, item, "requested_scope", input ? input : "");
            char scope[CBM_SZ_4K];
            coverage_path_result_t normalized =
                coverage_normalize_request_path(input, true, scope, sizeof(scope));
            if (normalized != COVERAGE_PATH_OK) {
                yyjson_mut_obj_add_str(doc, item, "status",
                                       normalized == COVERAGE_PATH_OUTSIDE ? "outside_project"
                                                                           : "invalid_path");
                yyjson_mut_arr_add_val(scope_results, item);
                continue;
            }
            yyjson_mut_obj_add_strcpy(doc, item, "scope", scope[0] ? scope : ".");
            cbm_coverage_row_t *rows = NULL;
            int row_count = 0;
            int cov_rc = cbm_store_coverage_get_scope(store, project, scope, &rows, &row_count);
            bool lookup_ok = cov_rc == CBM_STORE_OK || cov_rc == CBM_STORE_NOT_FOUND;
            if (!lookup_ok) {
                row_count = 0;
                yyjson_mut_obj_add_str(doc, item, "coverage_lookup", "error");
            }
            yyjson_mut_obj_add_int(doc, item, "total", row_count);
            int flat_start = scope_total;
            int flat_end = flat_start + row_count;
            int page_start = scope_offset;
            int page_end = scope_offset + scope_limit;
            int start = page_start > flat_start ? page_start - flat_start : 0;
            int end = page_end < flat_end ? page_end - flat_start : row_count;
            if (start < 0) {
                start = 0;
            } else if (start > row_count) {
                start = row_count;
            }
            if (end < start) {
                end = start;
            } else if (end > row_count) {
                end = row_count;
            }
            int returned = end - start;
            yyjson_mut_obj_add_int(doc, item, "returned", returned);
            yyjson_mut_obj_add_bool(doc, item, "truncated", returned < row_count);
            yyjson_mut_val *entries = yyjson_mut_arr(doc);
            for (int i = start; i < end; i++) {
                coverage_add_row_json(doc, entries, &rows[i], NULL, diagnostics_full);
            }
            yyjson_mut_obj_add_val(doc, item, "entries", entries);
            const char *scope_status = !lookup_ok || !generation_matches ? "coverage_unavailable"
                                       : row_count > 0                   ? "known_gaps"
                                       : strcmp(recording_status, "complete") == 0
                                           ? "no_recorded_issue"
                                           : "coverage_unavailable";
            yyjson_mut_obj_add_str(doc, item, "status", scope_status);
            cbm_store_free_coverage(rows, row_count);
            yyjson_mut_arr_add_val(scope_results, item);
            scope_total += row_count;
            scope_returned += returned;
        }
    }
    yyjson_mut_obj_add_val(doc, root, "scopes", scope_results);
    yyjson_mut_obj_add_int(doc, root, "scope_total", scope_total);
    yyjson_mut_obj_add_int(doc, root, "scope_returned", scope_returned);
    yyjson_mut_obj_add_bool(doc, root, "scope_truncated", scope_returned < scope_total);
    yyjson_mut_obj_add_bool(doc, root, "has_more", scope_offset + scope_returned < scope_total);
    if (scope_offset + scope_returned < scope_total) {
        yyjson_mut_obj_add_int(doc, root, "next_offset", scope_offset + scope_returned);
    }
    yyjson_mut_obj_add_str(
        doc, root, "caveat",
        "Best-effort signal only. No recorded issue does not prove graph or source completeness; "
        "read flagged source and qualify claims when metadata is changed or unavailable.");

    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    yyjson_doc_free(adoc);
    free(diagnostics);
    if (have_meta) {
        cbm_store_coverage_meta_clear(&meta);
    }
    if (have_project) {
        safe_str_free(&proj.name);
        safe_str_free(&proj.indexed_at);
        safe_str_free(&proj.root_path);
    }
    free(project);
    char *result = cbm_mcp_result_from_json(args, json);
    free(json);
    return result;
}

/* index_status "watch" object (#2167): is this project kept fresh by the
 * background watcher right now, and if not, why. Active MCP sessions register
 * their root on connect and successful explicit index_repository targets. */
static void add_watch_status_json(cbm_mcp_server_t *srv, yyjson_mut_doc *doc, yyjson_mut_val *root,
                                  const char *project) {
    cbm_mcp_watch_status_t status = {0};
    if (srv->watch_status_fn) {
        srv->watch_status_fn(srv->watch_status_context, project, &status);
    } else {
        status.reason = "no_watcher";
    }
    yyjson_mut_val *watch = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_bool(doc, watch, "watched", status.watched);
    if (status.watched) {
        yyjson_mut_obj_add_str(doc, watch, "strategy", status.strategy ? status.strategy : "");
        yyjson_mut_obj_add_int(doc, watch, "poll_interval_ms", status.poll_interval_ms);
        if (status.last_scan_unix_s > 0) {
            char when[CBM_SZ_32];
            time_t t = (time_t)status.last_scan_unix_s;
            struct tm tm;
            cbm_gmtime_r(&t, &tm);
            if (strftime(when, sizeof(when), "%Y-%m-%dT%H:%M:%SZ", &tm) > 0) {
                yyjson_mut_obj_add_strcpy(doc, watch, "last_scan_at", when);
            }
        }
        if (status.index_failures > 0) {
            yyjson_mut_obj_add_int(doc, watch, "index_failures", status.index_failures);
            yyjson_mut_obj_add_str(doc, watch, "hint",
                                   "The last automatic index runs failed, so this index is older "
                                   "than the files. Run index_repository to see the error.");
        }
    } else {
        yyjson_mut_obj_add_str(doc, watch, "reason", status.reason ? status.reason : "unknown");
        yyjson_mut_obj_add_str(doc, watch, "hint",
                               "To register this project for auto-sync, successfully "
                               "re-index it from an active MCP session with auto_watch enabled.");
    }
    yyjson_mut_obj_add_val(doc, root, "watch", watch);
}

/* Emit the bounded worktree-status snapshot inside the freshness block.
 * Fail-closed: status_available is false whenever git status could not run
 * clean, in which case the API guarantees zero counts and no samples — a
 * non-git root or missing git is NEVER presented as a clean worktree. Ignored
 * paths are deliberately absent (no --ignored in the underlying query) and
 * must not be confused with tracked/untracked sources. */
static void add_worktree_status_json(yyjson_mut_doc *doc, yyjson_mut_val *freshness,
                                     const cbm_worktree_status_t *st) {
    yyjson_mut_obj_add_bool(doc, freshness, "status_available", st->available);

    yyjson_mut_val *tracked = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_int(doc, tracked, "count", st->tracked_count);
    yyjson_mut_val *tpaths = yyjson_mut_arr(doc);
    for (int i = 0; i < st->tracked_sample_count; i++) {
        yyjson_mut_arr_add_strcpy(doc, tpaths, st->tracked_paths[i]);
    }
    yyjson_mut_obj_add_val(doc, tracked, "paths", tpaths);
    yyjson_mut_obj_add_bool(doc, tracked, "truncated", st->tracked_truncated);
    yyjson_mut_obj_add_val(doc, freshness, "tracked_changes", tracked);

    yyjson_mut_val *untracked = yyjson_mut_obj(doc);
    yyjson_mut_obj_add_int(doc, untracked, "count", st->untracked_count);
    yyjson_mut_val *upaths = yyjson_mut_arr(doc);
    for (int i = 0; i < st->untracked_sample_count; i++) {
        yyjson_mut_arr_add_strcpy(doc, upaths, st->untracked_paths[i]);
    }
    yyjson_mut_obj_add_val(doc, untracked, "paths", upaths);
    yyjson_mut_obj_add_bool(doc, untracked, "truncated", st->untracked_truncated);
    yyjson_mut_obj_add_val(doc, freshness, "untracked_source", untracked);
}

/* BT-240: fail-closed freshness verdict against the indexed-checkout identity
 * recorded with the DB at the successful staged-generation boundary. A live
 * checkout SHA is not proof of the generation that produced graph content, so
 * the verdict comes from that recorded identity, the live git HEAD and the
 * bounded worktree status (tracked/untracked deltas):
 *   - no indexed SHA                                  → unknown / unavailable
 *   - indexed SHA differs from the live git HEAD      → stale / mismatch
 *   - tracked changes present                         → stale / tracked
 *   - untracked sources present                       → prevents current
 *   - equal SHA + status available + no changes       → current
 * Report-only: it never triggers indexing. Verbose-only and read-only; the
 * live checkout is resolved fresh from the project root (never mutated). */
static void add_index_freshness_json(yyjson_mut_doc *doc, yyjson_mut_val *root, cbm_store_t *store,
                                     const char *project, const char *root_path,
                                     const char *indexed_generation) {
    yyjson_mut_val *freshness = yyjson_mut_obj(doc);
    if (indexed_generation && indexed_generation[0]) {
        yyjson_mut_obj_add_strcpy(doc, freshness, "indexed_generation", indexed_generation);
    } else {
        yyjson_mut_obj_add_str(doc, freshness, "indexed_generation", "");
    }

    cbm_coverage_meta_t meta = {0};
    bool have_meta = store && cbm_store_coverage_meta_get(store, project, &meta) == CBM_STORE_OK;
    const char *indexed_sha = NULL;
    if (have_meta && meta.indexed_checkout_sha && meta.indexed_checkout_sha[0]) {
        indexed_sha = meta.indexed_checkout_sha;
    }

    cbm_git_context_t ctx = {0};
    (void)cbm_git_context_resolve(root_path, &ctx);
    const char *checkout_sha = ctx.head_sha && ctx.head_sha[0] ? ctx.head_sha : NULL;

    cbm_worktree_status_t st = {0};
    int status_rc = cbm_git_worktree_status(root_path, MCP_STATUS_SAMPLE_MAX, &st);
    bool status_available = status_rc == 0 && st.available;
    add_worktree_status_json(doc, freshness, &st);

    if (indexed_sha) {
        yyjson_mut_obj_add_strcpy(doc, freshness, "indexed_checkout_sha", indexed_sha);
    } else {
        yyjson_mut_obj_add_null(doc, freshness, "indexed_checkout_sha");
    }
    if (checkout_sha) {
        yyjson_mut_obj_add_strcpy(doc, freshness, "checkout_sha", checkout_sha);
    } else {
        yyjson_mut_obj_add_null(doc, freshness, "checkout_sha");
    }

    /* Verdict/reasons composition. Stale reasons (identity mismatch, tracked
     * changes) win over everything; a missing indexed identity is unknown
     * regardless of live state; status unavailability and untracked sources
     * both prevent "current" but only yield stale when a stale reason is
     * already present. The reasons array keeps every applicable code in a
     * stable order; the singular reason stays as the first (dominant) one for
     * compatibility with consumers that read it directly. */
    bool sha_present = indexed_sha != NULL;
    bool live_present = checkout_sha != NULL;
    bool sha_mismatch = sha_present && live_present && strcmp(indexed_sha, checkout_sha) != 0;
    bool has_tracked = st.tracked_count > 0;
    bool has_untracked = st.untracked_count > 0;
    bool has_stale = sha_mismatch || has_tracked;

    const char *verdict;
    if (!sha_present) {
        verdict = "unknown";
    } else if (has_stale) {
        verdict = "stale";
    } else if (!live_present) {
        verdict = "unknown";
    } else if (!status_available) {
        verdict = "unknown";
    } else if (has_untracked) {
        verdict = "unknown";
    } else {
        verdict = "current";
    }

    const char *reasons[MCP_REASONS_MAX];
    int n_reasons = 0;
    if (!sha_present) {
        reasons[n_reasons++] = "indexed_checkout_unavailable";
    }
    if (sha_mismatch) {
        reasons[n_reasons++] = "indexed_checkout_mismatch";
    }
    if (has_tracked) {
        reasons[n_reasons++] = "tracked_changes_present";
    }
    if (!status_available) {
        reasons[n_reasons++] = "status_unavailable";
    }
    if (has_untracked) {
        reasons[n_reasons++] = "untracked_not_indexed";
    }
    if (n_reasons == 0) {
        reasons[n_reasons++] = "indexed_checkout_current";
    }
    const char *reason = reasons[0];

    const char *recommended_action;
    if (strcmp(verdict, "current") == 0) {
        recommended_action = "use_graph";
    } else if (strcmp(verdict, "stale") == 0) {
        recommended_action = "reindex_to_match_checkout";
    } else {
        recommended_action = "reindex_to_record_indexed_checkout";
    }
    yyjson_mut_obj_add_str(doc, freshness, "verdict", verdict);
    yyjson_mut_obj_add_str(doc, freshness, "reason", reason);
    yyjson_mut_val *reasons_val = yyjson_mut_arr(doc);
    for (int i = 0; i < n_reasons; i++) {
        yyjson_mut_arr_add_str(doc, reasons_val, reasons[i]);
    }
    yyjson_mut_obj_add_val(doc, freshness, "reasons", reasons_val);
    yyjson_mut_obj_add_str(doc, freshness, "recommended_action", recommended_action);
    yyjson_mut_obj_add_val(doc, root, "freshness", freshness);

    if (have_meta) {
        cbm_store_coverage_meta_clear(&meta);
    }
    cbm_git_worktree_status_free(&st);
    cbm_git_context_free(&ctx);
}

static cbm_mcp_index_status_renderer_fn index_status_renderer;
static cbm_mcp_read_override_free_fn index_status_payload_free;

void cbm_mcp_set_index_status_renderer(cbm_mcp_index_status_renderer_fn renderer,
                                        cbm_mcp_read_override_free_fn release) {
    index_status_renderer = release ? renderer : NULL;
    index_status_payload_free = release;
}

static const char *index_status_hint(int nodes, int edges) {
    if (nodes < 0 && edges < 0) {
        return "The nodes and edges tables could not be read; the database may be "
               "corrupt. Re-run index_repository(repo_path=...) or remove the project "
               "cache and re-index.";
    }
    if (nodes < 0) {
        return "The nodes table could not be read; the database may be corrupt. Re-run "
               "index_repository(repo_path=...) or remove the project cache and re-index.";
    }
    if (edges < 0) {
        return "The edges table could not be read; the database may be corrupt. Re-run "
               "index_repository(repo_path=...) or remove the project cache and re-index.";
    }
    return nodes == 0
               ? "Project is empty. Re-run index_repository(repo_path=...) to populate."
               : NULL;
}

static char *render_index_status_json(cbm_mcp_server_t *srv, cbm_store_t *store,
                                      const char *project, bool verbose, int coverage_samples) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = doc ? yyjson_mut_obj(doc) : NULL;
    if (!root) {
        yyjson_mut_doc_free(doc);
        return NULL;
    }
    yyjson_mut_doc_set_root(doc, root);

    cbm_project_t metadata = {0};
    cbm_mcp_index_status_report_t report = {.project = project};
    bool built = true;
    if (project) {
        cbm_mcp_read_project_stats(store, project, &report.nodes, &report.edges);
        report.has_metadata = cbm_mcp_read_project_metadata(store, project, &metadata);
        report.root_path = metadata.root_path;
        report.indexed_at = metadata.indexed_at;
        if (!index_status_renderer) {
            /* A failed count read must be reported as error, even if the
             * other count is readable or the database appears empty. */
            bool unreadable = report.nodes < 0 || report.edges < 0;
            yyjson_mut_obj_add_str(doc, root, "project", project);
            yyjson_mut_obj_add_int(doc, root, "nodes", unreadable ? 0 : report.nodes);
            yyjson_mut_obj_add_int(doc, root, "edges", unreadable ? 0 : report.edges);
            yyjson_mut_obj_add_str(doc, root, "status",
                                   unreadable ? "error" : (report.nodes > 0 ? "ready" : "empty"));
            if (report.has_metadata) {
                yyjson_mut_obj_add_strcpy(doc, root, "root_path",
                                          report.root_path ? report.root_path : "");
                yyjson_mut_obj_add_strcpy(doc, root, "indexed_at",
                                          report.indexed_at ? report.indexed_at : "");
            }
        }
        if (report.has_metadata && verbose) {
            add_git_context_json(doc, root, report.root_path);
            add_index_freshness_json(doc, root, store, project, report.root_path, report.indexed_at);
        }
        add_coverage_report(doc, root, store, project,
                            report.has_metadata ? report.indexed_at : NULL, coverage_samples);
        (void)cbm_cross_repo_add_status_json(doc, root, store, project);
        built = add_doc_links_report(doc, root, store, project,
                                     coverage_samples == COVERAGE_FILE_CAP);
        if (built && !index_status_renderer) {
            const char *hint = index_status_hint(report.nodes, report.edges);
            if (hint) {
                yyjson_mut_obj_add_str(doc, root, "hint", hint);
            }
        }
        add_watch_status_json(srv, doc, root, project);
    } else if (!index_status_renderer) {
        yyjson_mut_obj_add_str(doc, root, "status", "no_project");
    }

    char *json = built ? cbm_mcp_yy_doc_to_str(doc) : NULL;
    yyjson_mut_doc_free(doc);
    if (json && index_status_renderer) {
        report.diagnostics = json;
        char *assembled = index_status_renderer(&report);
        free(json);
        json = assembled;
    }
    cbm_project_free_fields(&metadata);
    return json;
}

char *cbm_mcp_handle_index_status(cbm_mcp_server_t *srv, const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    REQUIRE_STORE(store, project);
    /* Verbose Git context and freshness are used for index-location debugging. */
    bool verbose = cbm_mcp_get_bool_arg(args, "verbose");
    char *diagnostics = cbm_mcp_get_string_arg(args, "diagnostics");
    int coverage_samples = 0;
    if (diagnostics && strcmp(diagnostics, "summary") == 0) {
        coverage_samples = 5;
    } else if (diagnostics && strcmp(diagnostics, "full") == 0) {
        coverage_samples = COVERAGE_FILE_CAP;
    }
    free(diagnostics);

    char *json = render_index_status_json(srv, store, project, verbose, coverage_samples);
    free(project);
    char *result = cbm_mcp_result_from_json(args, json);
    if (json && index_status_renderer) {
        index_status_payload_free(json);
    } else {
        free(json);
    }
    return result;
}

/* delete_project: erase the .db file (and WAL/SHM) plus the ADR sidecar
 * "<db>.adr.db" (and its WAL/SHM/journal), so deleting a project removes its
 * ADR store with it. */
char *cbm_mcp_handle_delete_project(cbm_mcp_server_t *srv, const char *args) {
    char *name = cbm_mcp_get_project_arg(args);
    if (!name) {
        return cbm_mcp_text_result("project is required", true);
    }
    if (!cbm_mcp_project_mutation_begin(srv, name)) {
        free(name);
        return cbm_mcp_text_result("project operation cancelled or blocked by an active index",
                                   true);
    }

    /* Close store if it's the project being deleted */
    if (srv->current_project && strcmp(srv->current_project, name) == 0) {
        if (srv->owns_store && srv->store) {
            cbm_store_close(srv->store);
            srv->store = NULL;
        }
        free(srv->current_project);
        srv->current_project = NULL;
    }

    /* Wait for any in-progress pipeline to finish before deleting */
    cbm_pipeline_lock();

    /* Delete the .db file + WAL/SHM */
    char path[CBM_SZ_1K];
    cbm_mcp_project_db_path(name, path, sizeof(path));

    char wal[CBM_SZ_1K];
    char shm[CBM_SZ_1K];
    snprintf(wal, sizeof(wal), "%s-wal", path);
    snprintf(shm, sizeof(shm), "%s-shm", path);

    bool exists = (access(path, F_OK) == 0);
    const char *status = "not_found";
    const char *error_detail = NULL;
    bool is_error = false;

    /* ADR sidecar lives beside the graph DB as "<db>.adr.db" — remove it (and
     * its own WAL/SHM/journal) whenever the project is deleted. Sized as the
     * graph path plus the ".adr.db" suffix. */
    char adr_path[CBM_SZ_1K + sizeof(".adr.db")];
    int adr_n = snprintf(adr_path, sizeof(adr_path), "%s.adr.db", path);
    bool have_adr_path = adr_n > 0 && (size_t)adr_n < sizeof(adr_path);

    if (exists) {
        int rc = cbm_unlink(path);
        (void)cbm_unlink(wal);
        (void)cbm_unlink(shm);
        if (rc == 0) {
            status = "deleted";
            /* Only drop the ADR store once the graph DB is actually gone, so a
             * failed graph delete leaves the project (and its ADR) intact. */
            if (have_adr_path) {
                (void)cbm_unlink(adr_path);
                (void)cbm_remove_db_sidecars(adr_path);
            }
        } else {
            status = "delete_failed";
            error_detail = strerror(errno);
            is_error = true;
        }
    } else {
        /* No graph DB, but a sidecar could still linger (e.g. ADR written then
         * the index deleted out of band) — best-effort clean it up. */
        if (have_adr_path) {
            (void)cbm_unlink(adr_path);
            (void)cbm_remove_db_sidecars(adr_path);
        }
        is_error = true;
    }

    cbm_pipeline_unlock();

    if (srv->watcher) {
        cbm_watcher_unwatch(srv->watcher, name);
    }

    cbm_mem_collect(); /* return freed pages to OS after closing database */
    cbm_mcp_project_mutation_end(srv, name);

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "project", name);
    yyjson_mut_obj_add_str(doc, root, "status", status);
    if (error_detail) {
        yyjson_mut_obj_add_str(doc, root, "error", error_detail);
    }

    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    free(name);

    char *result = cbm_mcp_text_result(json, is_error);
    free(json);
    return result;
}

/* ── manage_adr ───────────────────────────────────────────────── */

typedef struct {
    yyjson_mut_doc *doc;
    yyjson_mut_val *arr;
} adr_sections_ctx_t;

static void adr_sections_cb(void *ctx, const cbm_adr_heading_t *h) {
    adr_sections_ctx_t *c = (adr_sections_ctx_t *)ctx;
    char hdr[CBM_SZ_1K];
    snprintf(hdr, sizeof(hdr), "## %.*s", h->name_len, h->name);
    yyjson_mut_arr_add_strcpy(c->doc, c->arr, hdr);
}

/* ADR "sections" mode: list the section headings of the ADR.
 *
 * This uses cbm_adr_scan_headings(), the SAME classifier the section-write
 * path splices with. It used to list any '#'-prefixed line, so a '## Foo' in
 * prose — or inside a fenced code block — was reported as a section that no
 * write could target. Two components disagreeing about what a section is was
 * how a section write came to be able to destroy one. */
static void adr_list_sections_from_content(yyjson_mut_doc *doc, yyjson_mut_val *root_obj,
                                           const char *content) {
    yyjson_mut_val *sections = yyjson_mut_arr(doc);
    adr_sections_ctx_t ctx = {doc, sections};
    if (content && cbm_adr_scan_headings(content, adr_sections_cb, &ctx) != CBM_STORE_OK) {
        /* The ambiguity that refuses a section write is reported here too,
         * rather than answering with a heading list that is quietly partial. */
        yyjson_mut_obj_add_str(doc, root_obj, "sections_status", "unterminated_code_fence");
    }
    yyjson_mut_obj_add_val(doc, root_obj, "sections", sections);
}

static int adr_line_count(const char *content) {
    if (!content || !content[0]) {
        return 0;
    }
    int lines = 1;
    for (const char *p = content; *p; p++) {
        if (*p == '\n' && p[1]) {
            lines++;
        }
    }
    return lines;
}

typedef struct {
    const char *text;
    size_t text_len;
    int level;
    int start_line;
    int end_line;
} adr_heading_row_t;

static int adr_collect_headings(const char *content, adr_heading_row_t **out_rows,
                                int *out_total_lines) {
    *out_rows = NULL;
    *out_total_lines = adr_line_count(content);
    if (!content || !content[0]) {
        return 0;
    }
    int capacity = 16;
    int count = 0;
    adr_heading_row_t *rows = malloc((size_t)capacity * sizeof(*rows));
    if (!rows) {
        return 0;
    }
    const char *p = content;
    int line = 1;
    while (*p) {
        const char *eol = strchr(p, '\n');
        const char *line_end = eol ? eol : p + strlen(p);
        const char *trimmed_end = line_end;
        if (trimmed_end > p && trimmed_end[-1] == '\r') {
            trimmed_end--;
        }
        int level = 0;
        while (p + level < trimmed_end && p[level] == '#') {
            level++;
        }
        if (level > 0 && level <= 6 && p + level < trimmed_end && p[level] == ' ') {
            if (count == capacity) {
                capacity *= 2;
                rows = safe_realloc(rows, (size_t)capacity * sizeof(*rows));
            }
            if (count > 0) {
                rows[count - 1].end_line = line - 1;
            }
            rows[count++] = (adr_heading_row_t){.text = p,
                                                .text_len = (size_t)(trimmed_end - p),
                                                .level = level,
                                                .start_line = line,
                                                .end_line = *out_total_lines};
        }
        if (!eol) {
            break;
        }
        p = eol + 1;
        line++;
    }
    *out_rows = rows;
    return count;
}

static void adr_add_outline(yyjson_mut_doc *doc, yyjson_mut_val *root_obj, const char *content,
                            int offset, int limit) {
    int total_lines = 0;
    adr_heading_row_t *rows = NULL;
    int total = adr_collect_headings(content, &rows, &total_lines);
    if (offset < 0) {
        offset = 0;
    }
    if (offset > total) {
        offset = total;
    }
    int returned = total - offset;
    if (returned > limit) {
        returned = limit;
    }
    yyjson_mut_obj_add_str(doc, root_obj, "mode", "outline");
    yyjson_mut_val *headings = yyjson_mut_arr(doc);
    for (int i = 0; i < returned; i++) {
        const adr_heading_row_t *row = &rows[offset + i];
        yyjson_mut_val *item = yyjson_mut_obj(doc);
        yyjson_mut_obj_add_int(doc, item, "index", offset + i);
        yyjson_mut_obj_add_strncpy(doc, item, "heading", row->text, row->text_len);
        yyjson_mut_obj_add_int(doc, item, "level", row->level);
        yyjson_mut_obj_add_int(doc, item, "start_line", row->start_line);
        yyjson_mut_obj_add_int(doc, item, "end_line", row->end_line);
        yyjson_mut_arr_add_val(headings, item);
    }
    yyjson_mut_obj_add_val(doc, root_obj, "headings", headings);
    yyjson_mut_obj_add_int(doc, root_obj, "total_lines", total_lines);
    yyjson_mut_obj_add_int(doc, root_obj, "sections_total", total);
    yyjson_mut_obj_add_int(doc, root_obj, "sections_returned", returned);
    bool has_more = offset + returned < total;
    yyjson_mut_obj_add_bool(doc, root_obj, "sections_has_more", has_more);
    if (has_more) {
        yyjson_mut_obj_add_int(doc, root_obj, "next_section_offset", offset + returned);
    }
    yyjson_mut_obj_add_bool(doc, root_obj, "full_content_available", content != NULL);
    free(rows);
}

/* Read the legacy file-based ADR (<root>/.codebase-memory/adr.md), used by
 * older versions. Returns a heap buffer (caller frees) or NULL if missing/
 * empty. Kept only to migrate old ADRs into the store (#256). */
static char *adr_read_legacy_file(const char *root_path) {
    if (!root_path) {
        return NULL;
    }
    char adr_path[CBM_SZ_4K];
    snprintf(adr_path, sizeof(adr_path), "%s/.codebase-memory/adr.md", root_path);
    FILE *fp = cbm_fopen(adr_path, "r");
    if (!fp) {
        return NULL;
    }
    (void)fseek(fp, 0, SEEK_END);
    long sz = ftell(fp);
    if (sz <= 0) {
        (void)fclose(fp);
        return NULL;
    }
    (void)fseek(fp, 0, SEEK_SET);
    char *buf = malloc((size_t)sz + SKIP_ONE);
    if (!buf) {
        (void)fclose(fp);
        return NULL;
    }
    size_t n = fread(buf, SKIP_ONE, (size_t)sz, fp);
    buf[n] = '\0';
    (void)fclose(fp);
    if (buf[0] == '\0') {
        free(buf);
        return NULL;
    }
    return buf;
}

#define ADR_EMPTY_HINT                                                             \
    "No ADR yet. Create one with manage_adr(mode='update', "                       \
    "content='## PURPOSE\\n...\\n\\n## STACK\\n...\\n\\n## ARCHITECTURE\\n..."     \
    "\\n\\n## PATTERNS\\n...\\n\\n## TRADEOFFS\\n...\\n\\n## PHILOSOPHY\\n...'). " \
    "For guided creation: explore the codebase with get_architecture, "            \
    "then draft and store. Sections: PURPOSE, STACK, ARCHITECTURE, "               \
    "PATTERNS, TRADEOFFS, PHILOSOPHY."

/* cbm_mcp_resolve_store opens file-backed projects query-only. A mutation must release
 * that reader before opening a dedicated writer because atomic publication uses
 * a self-contained DELETE-mode database that switches back to WAL on write. */
static cbm_store_t *open_store_for_write(cbm_mcp_server_t *srv, cbm_store_t *resolved,
                                         cbm_store_t **owned_rw) {
    if (!srv || !resolved || !owned_rw) {
        return NULL;
    }
    const char *resolved_db_path = cbm_store_db_path(resolved);
    if (!resolved_db_path) {
        return resolved;
    }
    char *rw_path = cbm_mcp_heap_strdup(resolved_db_path);
    if (!rw_path) {
        return NULL;
    }
    cbm_mcp_invalidate_cached_store(srv);
    *owned_rw = cbm_store_open_path(rw_path);
    free(rw_path);
    return *owned_rw;
}

/* Parsed `section_updates` for mode='set_sections'.
 *
 * mode='update' replaces the whole document, so adding one entry costs a full
 * re-send and the stored ADR is only ever as good as that round-trip. Writing
 * named sections instead leaves the rest of the document as the authority for
 * itself — and, unlike a whole-document append, applying the same request
 * twice yields the same document, so a client that retries after a lost
 * response cannot silently duplicate content. */
typedef struct {
    char *keys[PROPS_MAX];
    char *values[PROPS_MAX];
    int count;
    /* Rejection reason, or NULL when the request parsed cleanly. Set means no
     * store was opened and nothing was written. */
    const char *status;
    const char *error;
} adr_section_updates_t;

static void adr_section_updates_free(adr_section_updates_t *u) {
    for (int i = 0; i < u->count; i++) {
        free(u->keys[i]);
        free(u->values[i]);
    }
    u->count = 0;
}

static bool adr_collect_section_update(adr_section_updates_t *u, yyjson_val *key, yyjson_val *val) {
    const char *name = yyjson_get_str(key);
    if (!name || !name[0]) {
        u->status = "invalid_section_updates";
        u->error = "'section_updates' keys must be non-empty section names. "
                   "No ADR write was performed.";
        return false;
    }
    if (!yyjson_is_str(val)) {
        u->status = "invalid_section_updates";
        u->error = "'section_updates' values must be strings (the new body for that section). "
                   "No ADR write was performed.";
        return false;
    }
    const char *body = yyjson_get_str(val);
    /* An empty body would render a heading with nothing under it — a silent
     * content deletion wearing the response shape of an update. Clearing a
     * section is whole-document surgery; that is what mode='update' is for. */
    if (!body || !body[0]) {
        u->status = "empty_section_content";
        u->error = "'section_updates' values must be non-empty; use mode='update' to remove a "
                   "section. No ADR write was performed.";
        return false;
    }
    if (u->count >= PROPS_MAX) {
        u->status = "too_many_sections";
        u->error = "'section_updates' carries more entries than an ADR can hold. "
                   "No ADR write was performed.";
        return false;
    }
    u->keys[u->count] = cbm_mcp_heap_strdup(name);
    u->values[u->count] = cbm_mcp_heap_strdup(body);
    if (!u->keys[u->count] || !u->values[u->count]) {
        free(u->keys[u->count]);
        free(u->values[u->count]);
        u->status = "write_error";
        u->error = "out of memory parsing 'section_updates'. No ADR write was performed.";
        return false;
    }
    u->count++;
    return true;
}

static adr_section_updates_t adr_parse_section_updates(const char *args) {
    adr_section_updates_t u;
    memset(&u, 0, sizeof(u));

    yyjson_doc *doc = yyjson_read(args, strlen(args), 0);
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    yyjson_val *updates =
        (root && yyjson_is_obj(root)) ? yyjson_obj_get(root, "section_updates") : NULL;

    if (!updates) {
        /* Never fall through to 'get': a caller that meant to write must not
         * receive a success-shaped read. */
        u.status = "missing_section_updates";
        u.error = "mode='set_sections' requires 'section_updates', an object mapping section "
                  "name to its new body. No ADR write was performed.";
    } else if (!yyjson_is_obj(updates) || yyjson_obj_size(updates) == 0) {
        u.status = "invalid_section_updates";
        u.error = "'section_updates' must be a non-empty object mapping section name to its new "
                  "body. No ADR write was performed.";
    } else {
        size_t idx = 0;
        size_t max = 0;
        yyjson_val *key = NULL;
        yyjson_val *val = NULL;
        yyjson_obj_foreach(updates, idx, max, key, val) {
            if (!adr_collect_section_update(&u, key, val)) {
                adr_section_updates_free(&u);
                break;
            }
        }
    }
    yyjson_doc_free(doc);
    return u;
}

/* Build the rejection payload for a set_sections request that never reached a
 * store. Caller frees. */
static char *adr_section_updates_error(const adr_section_updates_t *u) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root_obj = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root_obj);
    yyjson_mut_obj_add_str(doc, root_obj, "status", u->status);
    yyjson_mut_obj_add_strcpy(doc, root_obj, "error", u->error);
    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    return json;
}

char *cbm_mcp_handle_manage_adr(cbm_mcp_server_t *srv, const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    char *mode_str = cbm_mcp_get_string_arg(args, "mode");
    char *content = cbm_mcp_get_string_arg(args, "content");

    if (!mode_str) {
        mode_str = cbm_mcp_heap_strdup("outline");
    }

    bool valid_mode = strcmp(mode_str, "outline") == 0 || strcmp(mode_str, "get") == 0 ||
                      strcmp(mode_str, "sections") == 0 || strcmp(mode_str, "update") == 0 ||
                      strcmp(mode_str, "set_sections") == 0 || strcmp(mode_str, "store") == 0;
    if (!valid_mode) {
        free(project);
        free(mode_str);
        free(content);
        return cbm_mcp_text_result(
            "invalid mode: use outline, get, sections, set_sections, or update", true);
    }
    if ((strcmp(mode_str, "update") == 0 || strcmp(mode_str, "store") == 0) && !content) {
        free(project);
        free(mode_str);
        return cbm_mcp_text_result("content is required for update", true);
    }

    /* `sections` used to be advertised as an input argument, but it was never
     * consumed: mode=update still replaced the whole document. Reject the old
     * shape explicitly before opening a store so a stale client cannot mistake
     * a whole-document replacement for a section-scoped update. */
    bool has_sections_arg = false;
    yyjson_doc *args_doc = yyjson_read(args, strlen(args), 0);
    if (args_doc) {
        yyjson_val *args_root = yyjson_doc_get_root(args_doc);
        has_sections_arg =
            args_root && yyjson_is_obj(args_root) && yyjson_obj_get(args_root, "sections") != NULL;
        yyjson_doc_free(args_doc);
    }
    if (has_sections_arg) {
        free(project);
        free(mode_str);
        free(content);
        return cbm_mcp_text_result(
            "{\"status\":\"invalid_arguments\",\"error\":\"The sections argument is not an "
            "update primitive and has been removed. No ADR write was performed.\"}",
            true);
    }

    bool set_sections_mode = (strcmp(mode_str, "set_sections") == 0);
    adr_section_updates_t updates;
    memset(&updates, 0, sizeof(updates));
    char section_key_err[CBM_SZ_256] = "";
    if (set_sections_mode) {
        updates = adr_parse_section_updates(args);
        /* Any heading name is writable — the canonical six are a convention,
         * not a privilege. What is still refused is a name that could not
         * round-trip through a "## NAME" line (empty, '#'-leading, newline- or
         * edge-whitespace-bearing, over-long): such a name would scan back as
         * a different heading or as none, so a second identical write would
         * append a duplicate instead of being a no-op. */
        if (!updates.status && cbm_adr_validate_section_keys(
                                   (const char **)updates.keys, updates.count, section_key_err,
                                   (int)sizeof(section_key_err)) != CBM_STORE_OK) {
            adr_section_updates_free(&updates);
            updates.status = "invalid_section_name";
            updates.error = section_key_err;
        }
        if (updates.status) {
            /* Reject before taking the project lease or opening a store: a
             * malformed write must not block an index, and must not read. */
            char *err = adr_section_updates_error(&updates);
            adr_section_updates_free(&updates);
            free(project);
            free(mode_str);
            free(content);
            char *res = cbm_mcp_text_result(err, true);
            free(err);
            return res;
        }
    }

    /* This classification is load-bearing. A mode missing from it takes no
     * per-project mutation lease, resolves the store query-only, and never
     * reaches open_adr_store_for_write — so its write would be attempted
     * through a read-only handle, concurrently with an active index. */
    bool write_request =
        (content && (strcmp(mode_str, "update") == 0 || strcmp(mode_str, "store") == 0)) ||
        set_sections_mode;
    bool mutation_held = false;
    if (write_request && project) {
        mutation_held = cbm_mcp_project_mutation_begin(srv, project);
        if (!mutation_held) {
            adr_section_updates_free(&updates);
            free(project);
            free(mode_str);
            free(content);
            return cbm_mcp_text_result("project operation cancelled or blocked by an active index",
                                       true);
        }
        if (cbm_mcp_request_cancelled(srv)) {
            cbm_mcp_project_mutation_end(srv, project);
            adr_section_updates_free(&updates);
            free(project);
            free(mode_str);
            free(content);
            return cbm_mcp_text_result("project operation cancelled for this request", true);
        }
    }

    /* ADRs are stored in the per-project ADR sidecar DB ("<db>.adr.db"), the
     * SAME backend the UI /api/adr endpoints use (via cbm_store_adr_*) — so
     * writes via the MCP tool and the UI are visible to each other (#256), and
     * a reindex of the graph DB never disturbs them. */
    store_recovery_status_t recovery_status = STORE_RECOVERY_NONE;
    cbm_store_t *resolved = cbm_mcp_resolve_store_internal(srv, project, mutation_held,
                                                           !write_request, &recovery_status, true);
    if (!resolved) {
        char *res = NULL;
        if (recovery_status == STORE_RECOVERY_BUSY) {
            res = cbm_mcp_text_result("project is busy; retry after indexing", true);
        } else if (recovery_status == STORE_RECOVERY_TRY_GUARD_UNAVAILABLE) {
            res =
                cbm_mcp_text_result("project recovery requires a nonblocking mutation guard", true);
        } else {
            char *err = cbm_mcp_build_no_store_error_checked(srv, project);
            res = cbm_mcp_text_result(err, true);
            free(err);
        }
        if (mutation_held) {
            cbm_mcp_project_mutation_end(srv, project);
        }
        adr_section_updates_free(&updates);
        free(project);
        free(mode_str);
        free(content);
        return res;
    }

    cbm_store_t *store = resolved;
    cbm_store_t *owned_rw = NULL;
    if (write_request) {
        store = open_store_for_write(srv, resolved, &owned_rw);
        if (!store) {
            if (mutation_held) {
                cbm_mcp_project_mutation_end(srv, project);
            }
            adr_section_updates_free(&updates);
            free(project);
            free(mode_str);
            free(content);
            return cbm_mcp_text_result("failed to open writable ADR store", true);
        }
    }

    /* One-time migration: older versions wrote ADRs to a file at
     * <root>/.codebase-memory/adr.md. A read never waits for the project lease:
     * it returns the legacy content immediately and attempts migration only if
     * a nonblocking acquire succeeds. */
    cbm_adr_t adr;
    memset(&adr, 0, sizeof(adr));
    bool have_adr = (cbm_store_adr_get(store, project, &adr) == CBM_STORE_OK);
    char *legacy = NULL;
    if (!have_adr && !write_request) {
        char *root_path = cbm_mcp_project_root_from_store(store, project);
        legacy = adr_read_legacy_file(root_path);
        free(root_path);
        if (legacy && cbm_mcp_project_mutation_try_begin(srv, project)) {
            if (!cbm_mcp_request_cancelled(srv)) {
                /* A publisher may have completed before the lease was granted.
                 * File-backed stores must reopen after acquisition and trust
                 * only that generation. Embedded stores have no publication
                 * boundary, so retain their live handle. */
                if (cbm_store_db_path(resolved)) {
                    cbm_mcp_invalidate_cached_store(srv);
                    resolved = NULL;
                    store = NULL;
                    resolved =
                        cbm_mcp_resolve_store_internal(srv, project, true, false, NULL, true);
                }
                if (resolved) {
                    store = open_store_for_write(srv, resolved, &owned_rw);
                    if (store) {
                        have_adr = (cbm_store_adr_get(store, project, &adr) == CBM_STORE_OK);
                        if (!have_adr &&
                            cbm_store_adr_store(store, project, legacy) == CBM_STORE_OK) {
                            have_adr = (cbm_store_adr_get(store, project, &adr) == CBM_STORE_OK);
                        }
                    }
                }
            }
            cbm_mcp_project_mutation_end(srv, project);
        }
    }

    /* A set_sections write must see a legacy file-backed ADR too. The
     * migration above deliberately runs on the read path only — it must never
     * block on the lease — so the write path reads the file here, where the
     * exclusive project lease and a writable store are already held. Merging
     * onto an empty document instead would silently discard an ADR the user
     * still has on disk. */
    char *legacy_seed = NULL;
    if (set_sections_mode && !have_adr) {
        char *root_path = cbm_mcp_project_root_from_store(store, project);
        legacy_seed = adr_read_legacy_file(root_path);
        free(root_path);
    }

    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root_obj = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root_obj);

    bool is_error = false;
    const char *adr_content = have_adr ? adr.content : legacy;
    if (set_sections_mode) {
        /* cbm_store_adr_update_sections requires an existing row — its
         * contract, pinned by TEST(adr_update_no_existing). Seed one when the
         * project has none, so the mode degrades to a plain create: the legacy
         * document when there is one, an empty document otherwise. */
        bool base_present = have_adr;
        bool seeded_empty = false;
        if (!base_present) {
            const char *seed = legacy_seed ? legacy_seed : "";
            if (cbm_store_adr_store(store, project, seed) == CBM_STORE_OK) {
                base_present = true;
                seeded_empty = (legacy_seed == NULL);
            }
        }
        cbm_adr_t updated;
        memset(&updated, 0, sizeof(updated));
        int section_rc = base_present ? cbm_store_adr_update_sections(
                                            store, project, (const char **)updates.keys,
                                            (const char **)updates.values, updates.count, &updated)
                                      : CBM_STORE_ERR;
        if (section_rc == CBM_STORE_OK) {
            yyjson_mut_obj_add_str(doc, root_obj, "status", "sections_updated");
            yyjson_mut_obj_add_str(doc, root_obj, "semantics",
                                   "named_sections_replaced_rest_preserved");
            yyjson_mut_obj_add_uint(doc, root_obj, "sections_written", (uint64_t)updates.count);
            /* Callers confirm the write landed without re-fetching the ADR. */
            yyjson_mut_obj_add_uint(doc, root_obj, "content_length",
                                    (uint64_t)strlen(updated.content));
            cbm_store_adr_free(&updated);
        } else {
            /* Undo an empty seed. A rejected write must not leave the project
             * holding a blank ADR where `get` used to answer no_adr. A legacy
             * seed is a real migration and is kept. */
            if (seeded_empty) {
                (void)cbm_store_adr_delete(store, project);
            }
            yyjson_mut_obj_add_str(doc, root_obj, "status", "write_error");
            const char *store_err = cbm_store_error(store);
            if (store_err && store_err[0]) {
                yyjson_mut_obj_add_strcpy(doc, root_obj, "error", store_err);
            }
            is_error = true;
        }
    } else if (write_request) {
        if (cbm_store_adr_store(store, project, content) == CBM_STORE_OK) {
            yyjson_mut_obj_add_str(doc, root_obj, "status", "updated");
            yyjson_mut_obj_add_str(doc, root_obj, "semantics", "whole_document_replaced");
        } else {
            yyjson_mut_obj_add_str(doc, root_obj, "status", "write_error");
            is_error = true;
        }
    } else if (strcmp(mode_str, "sections") == 0) {
        adr_list_sections_from_content(doc, root_obj, adr_content);
    } else if (strcmp(mode_str, "outline") == 0) {
        int section_limit = cbm_mcp_get_int_arg(args, "section_limit", 50);
        int section_offset = cbm_mcp_get_int_arg(args, "section_offset", 0);
        if (section_limit < 1) {
            section_limit = 1;
        } else if (section_limit > 500) {
            section_limit = 500;
        }
        adr_add_outline(doc, root_obj, adr_content, section_offset, section_limit);
    } else { /* get */
        if (adr_content) {
            yyjson_mut_obj_add_strcpy(doc, root_obj, "content", adr_content);
            yyjson_mut_obj_add_int(doc, root_obj, "total_lines", adr_line_count(adr_content));
            yyjson_mut_obj_add_bool(doc, root_obj, "content_complete", true);
        } else {
            yyjson_mut_obj_add_str(doc, root_obj, "content", "");
            yyjson_mut_obj_add_str(doc, root_obj, "status", "no_adr");
            yyjson_mut_obj_add_str(doc, root_obj, "adr_hint", ADR_EMPTY_HINT);
        }
    }

    char *json = cbm_mcp_yy_doc_to_str(doc);
    yyjson_mut_doc_free(doc);
    bool legacy_json_result = write_request || strcmp(mode_str, "sections") == 0;
    if (have_adr) {
        cbm_store_adr_free(&adr);
    }
    if (owned_rw) {
        cbm_store_close(owned_rw);
    }
    if (mutation_held) {
        cbm_mcp_project_mutation_end(srv, project);
    }
    adr_section_updates_free(&updates);
    free(legacy_seed);
    free(legacy);
    free(project);
    free(mode_str);
    free(content);

    char *result = legacy_json_result ? cbm_mcp_text_result(json, is_error)
                                      : cbm_mcp_result_from_json(args, json);
    free(json);
    return result;
}

/* ── ingest_traces ────────────────────────────────────────────── */

enum {
    INGEST_TRACES_MAX = 10000,    /* trace entries per call */
    INGEST_PATH_MAX = 256,        /* hops per path */
    INGEST_PAIR_CAP = 200000,     /* observed pairs per project */
    INGEST_UNMATCHED_SAMPLE = 10, /* distinct unresolved names reported */
    INGEST_EVICT_MAX_ROUNDS = 32, /* runaway guard for the eviction loop */
};

static cbm_mcp_ingest_trace_normalizer_fn ingest_trace_normalizer;

void cbm_mcp_set_ingest_trace_normalizer(cbm_mcp_ingest_trace_normalizer_fn normalize) {
    ingest_trace_normalizer = normalize;
}

static bool normalize_ingest_trace(const char *const *hops, size_t hop_count, int64_t *count) {
    if (ingest_trace_normalizer) {
        return ingest_trace_normalizer(hops, hop_count, count);
    }
    if (hop_count < 2 || hop_count > INGEST_PATH_MAX) {
        return false;
    }
    for (size_t h = 0; h < hop_count; h++) {
        if (!hops[h] || !hops[h][0]) {
            return false;
        }
    }
    if (*count <= 0) {
        *count = 1;
    }
    return true;
}

/* Observed runtime calls: paths of qualified names (adjacent elements are
 * caller→callee) or bare {caller, callee} pairs — stored qn-keyed in
 * observed_calls/observed_paths (reindex-proof), per run label. The
 * response is honest about resolution: only pairs whose BOTH endpoints
 * exist as indexed symbols are stored, and up to 10 unresolved names come
 * back so the producer can fix its naming instead of silently losing data. */
char *cbm_mcp_handle_ingest_traces(cbm_mcp_server_t *srv, const char *args) {
    char *project = cbm_mcp_get_project_arg(args);
    bool mutation_held = false;
    yyjson_doc *adoc = NULL;
    cbm_store_t *owned_rw = NULL;
    char *result = NULL;
    if (project) {
        mutation_held = cbm_mcp_project_mutation_begin(srv, project);
        if (!mutation_held) {
            result = cbm_mcp_text_result(
                "project operation cancelled or blocked by an active index", true);
            goto release_request;
        }
        if (cbm_mcp_request_cancelled(srv)) {
            result = cbm_mcp_text_result("project operation cancelled for this request", true);
            goto release_request;
        }
    }

    /* Hold the lease before resolving a cached generation or opening the
     * writer, and through both observation updates and retention eviction. */
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    if (!store) {
        char *error = cbm_mcp_build_no_store_error_checked(srv, project);
        result = cbm_mcp_text_result(error, true);
        free(error);
        goto release_request;
    }

    adoc = yyjson_read_opts((char *)args, strlen(args), 0, cbm_json_writer_allocator(), NULL);
    yyjson_val *aroot = adoc ? yyjson_doc_get_root(adoc) : NULL;
    yyjson_val *traces = aroot ? yyjson_obj_get(aroot, "traces") : NULL;
    size_t trace_count = traces && yyjson_is_arr(traces) ? yyjson_arr_size(traces) : 0U;
    if (trace_count == 0U || trace_count > INGEST_TRACES_MAX) {
        result = cbm_mcp_text_result(
            "traces is required: a non-empty array (max 10000) of {path: [qualified_name, ...]} "
            "or {caller, callee} entries",
            true);
        goto release_request;
    }
    const char *label = yyjson_get_str(yyjson_obj_get(aroot, "label"));
    if (!label || !label[0])
        label = "unlabeled";

    /* cbm_mcp_resolve_store opens file-backed projects query-only (and skips schema
     * DDL); observation writes need the dedicated read-write connection —
     * whose open also creates the observed_* tables in pre-existing DBs. */
    store = open_store_for_write(srv, store, &owned_rw);
    if (!store) {
        result = cbm_mcp_text_result("could not open the project store for writing", true);
        goto release_request;
    }

    struct sqlite3 *db = cbm_store_get_db(store);
    sqlite3_stmt *exists = NULL;
    if (!db || sqlite3_prepare_v2(db,
                                  "SELECT 1 FROM nodes WHERE project=?1 AND qualified_name=?2 "
                                  "LIMIT 1",
                                  -1, &exists, NULL) != SQLITE_OK) {
        result = cbm_mcp_text_result("store is not queryable", true);
        goto release_request;
    }

    long long pairs_stored = 0, pairs_unmatched = 0, paths_stored = 0, malformed = 0;
    const char *unmatched_sample[INGEST_UNMATCHED_SAMPLE];
    int unmatched_sample_count = 0;
    (void)sqlite3_exec(db, "BEGIN IMMEDIATE", NULL, NULL, NULL);

    bool normalized_in_rust = false;
    size_t ti, tmax;
    yyjson_val *trace;
    yyjson_arr_foreach(traces, ti, tmax, trace) {
        const char *hops[INGEST_PATH_MAX];
        size_t hop_count = 2;
        yyjson_val *count_val = yyjson_obj_get(trace, "count");
        int64_t count = yyjson_is_int(count_val) ? yyjson_get_int(count_val) : 0;

        yyjson_val *path = yyjson_obj_get(trace, "path");
        if (path && yyjson_is_arr(path)) {
            hop_count = yyjson_arr_size(path);
            if (hop_count > INGEST_PATH_MAX) {
                malformed++;
                continue;
            }
            size_t hi, hmax;
            yyjson_val *hop;
            yyjson_arr_foreach(path, hi, hmax, hop) {
                hops[hi] = yyjson_get_str(hop);
            }
        } else {
            hops[0] = yyjson_get_str(yyjson_obj_get(trace, "caller"));
            hops[1] = yyjson_get_str(yyjson_obj_get(trace, "callee"));
        }
        bool valid = normalize_ingest_trace(hops, hop_count, &count);
        normalized_in_rust = normalized_in_rust || ingest_trace_normalizer != NULL;
        if (!valid) {
            malformed++;
            continue;
        }

        /* Resolve every hop before storing anything from this trace: a
         * partially-resolved path is not a real journey. */
        bool all_resolved = true;
        for (size_t h = 0; h < hop_count; h++) {
            sqlite3_reset(exists);
            sqlite3_bind_text(exists, 1, project, -1, SQLITE_TRANSIENT);
            sqlite3_bind_text(exists, 2, hops[h], -1, SQLITE_TRANSIENT);
            if (sqlite3_step(exists) != SQLITE_ROW) {
                all_resolved = false;
                bool seen = false;
                for (int u = 0; u < unmatched_sample_count; u++)
                    if (strcmp(unmatched_sample[u], hops[h]) == 0) {
                        seen = true;
                        break;
                    }
                if (!seen && unmatched_sample_count < INGEST_UNMATCHED_SAMPLE)
                    unmatched_sample[unmatched_sample_count++] = hops[h];
            }
        }
        if (!all_resolved) {
            pairs_unmatched += (long long)(hop_count - 1);
            continue;
        }

        for (size_t h = 0; h + 1 < hop_count; h++) {
            if (cbm_store_observed_upsert_pair(store, project, hops[h], hops[h + 1], label,
                                               count) == CBM_STORE_OK)
                pairs_stored++;
        }
        if (path) {
            char *path_json =
                yyjson_val_write_opts(path, 0, cbm_json_writer_allocator(), NULL, NULL);
            if (path_json) {
                if (cbm_store_observed_upsert_path(store, project, path_json, label, count) ==
                    CBM_STORE_OK)
                    paths_stored++;
                cbm_free(CBM_MEM_CLASS_OTHER, path_json);
            }
        }
    }
    if (normalized_in_rust) {
        cbm_log_debug("ingest_traces.normalize", "backend", "rust");
    }
    sqlite3_finalize(exists);
    (void)sqlite3_exec(db, "COMMIT", NULL, NULL, NULL);

    /* Cap: evict whole oldest runs until under budget — a partially-evicted
     * run could masquerade as a complete recording. */
    long long evicted_runs = 0;
    long long pair_total = cbm_store_observed_pair_total(store, project);
    for (int round = 0; round < INGEST_EVICT_MAX_ROUNDS && pair_total > INGEST_PAIR_CAP; round++) {
        char *evicted_label = NULL;
        if (cbm_store_observed_evict_oldest_label(store, project, &evicted_label) != CBM_STORE_OK)
            break;
        evicted_runs++;
        bool evicted_self = evicted_label && strcmp(evicted_label, label) == 0;
        free(evicted_label);
        pair_total = cbm_store_observed_pair_total(store, project);
        if (evicted_self)
            break; /* the current run alone exceeds the cap; stop here */
    }

    yyjson_mut_doc *doc = yyjson_mut_doc_new(cbm_json_writer_allocator());
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_str(doc, root, "status", "stored");
    yyjson_mut_obj_add_strcpy(doc, root, "label", label);
    yyjson_mut_obj_add_int(doc, root, "pairs_stored", pairs_stored);
    yyjson_mut_obj_add_int(doc, root, "paths_stored", paths_stored);
    yyjson_mut_obj_add_int(doc, root, "pairs_unmatched", pairs_unmatched);
    yyjson_mut_val *sample = yyjson_mut_arr(doc);
    for (int u = 0; u < unmatched_sample_count; u++)
        yyjson_mut_arr_add_strcpy(doc, sample, unmatched_sample[u]);
    yyjson_mut_obj_add_val(doc, root, "unmatched_sample", sample);
    if (malformed > 0)
        yyjson_mut_obj_add_int(doc, root, "malformed", malformed);
    yyjson_mut_obj_add_int(doc, root, "pair_total", pair_total);
    if (evicted_runs > 0)
        yyjson_mut_obj_add_int(doc, root, "evicted_runs", evicted_runs);

    char *json = root && cbm_mcp_yy_mut_normalize_output_text(doc, root, true)
                     ? yyjson_mut_write_opts(doc, 0, cbm_json_writer_allocator(), NULL, NULL)
                     : NULL;
    yyjson_mut_doc_free(doc);
    result = cbm_mcp_text_result(json, false);
    cbm_free(CBM_MEM_CLASS_OTHER, json);
release_request:
    yyjson_doc_free(adoc);
    if (owned_rw)
        cbm_store_close(owned_rw);
    if (mutation_held) {
        cbm_mcp_project_mutation_end(srv, project);
    }
    free(project);

    return result;
}
