/*
 * mcp_project_tools.c: the server state that the Rust project tools change.
 *
 * check_index_coverage, index_status, delete_project, manage_adr and
 * ingest_traces are in Rust. The server struct is private to C.
 */
#include "mcp/mcp_private.h"

void cbm_mcp_read_watch_status(cbm_mcp_server_t *srv, const char *project,
                               cbm_mcp_watch_status_t *out) {
    *out = (cbm_mcp_watch_status_t){0};
    if (srv->watch_status_fn) {
        srv->watch_status_fn(srv->watch_status_context, project, out);
    } else {
        out->reason = "no_watcher";
    }
}

void cbm_mcp_unwatch_project(cbm_mcp_server_t *srv, const char *project) {
    if (srv->watcher) {
        cbm_watcher_unwatch(srv->watcher, project);
    }
}

/* Close the cached store if it is the project's. */
void cbm_mcp_release_project_store(cbm_mcp_server_t *srv, const char *project) {
    if (!srv->current_project || strcmp(srv->current_project, project) != 0) {
        return;
    }
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }
    free(srv->current_project);
    srv->current_project = NULL;
}

/* Rust reads these structs. Keep the sizes in sync with
 * mcp/index_coverage.rs and mcp/project_response. */
#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_project_t) == 24, "cbm_project_t layout");
_Static_assert(sizeof(cbm_coverage_meta_t) == 64, "cbm_coverage_meta_t layout");
_Static_assert(offsetof(cbm_coverage_meta_t, indexed_checkout_sha) == 56,
               "cbm_coverage_meta_t layout");
_Static_assert(sizeof(cbm_coverage_row_t) == 24, "cbm_coverage_row_t layout");
_Static_assert(sizeof(cbm_path_info_t) == 24, "cbm_path_info_t layout");
_Static_assert(sizeof(cbm_file_hash_t) == 40, "cbm_file_hash_t layout");
_Static_assert(sizeof(cbm_sb_t) == 32, "cbm_sb_t layout");
_Static_assert(sizeof(cbm_git_context_t) == 80, "cbm_git_context_t layout");
_Static_assert(sizeof(cbm_worktree_status_t) == 48, "cbm_worktree_status_t layout");
_Static_assert(sizeof(cbm_mcp_watch_status_t) == 40, "cbm_mcp_watch_status_t layout");
_Static_assert(sizeof(cbm_doc_link_reason_count_t) == 16, "cbm_doc_link_reason_count_t layout");
_Static_assert(sizeof(cbm_doc_link_preview_row_t) == 104, "cbm_doc_link_preview_row_t layout");
_Static_assert(sizeof(cbm_adr_heading_t) == 40, "cbm_adr_heading_t layout");
#endif
