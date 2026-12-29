#ifndef MORI_MCP_TEST_API_H
#define MORI_MCP_TEST_API_H

/* C tests exercise these native entry points in the Rust library. */
#include "daemon/mcp_types.h"
#include "mcp/mcp.h"
#include "pipeline/pipeline.h"
#include "store/store.h"
#include "cypher/cypher.h"
#include "foundation/compat_fs.h"
#include "git/git_context.h"
#include "pipeline/pass_cross_repo.h"
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>

/* Match the Rust layout checks against the live C declarations. */
#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_cypher_result_t) == 48 && offsetof(cbm_cypher_result_t, truncated) == 28 &&
                   offsetof(cbm_cypher_result_t, error) == 32 && sizeof(cbm_cypher_budget_t) == 24,
               "Rust query_graph layout");
_Static_assert(sizeof(cbm_path_info_t) == 24, "cbm_path_info_t layout");
_Static_assert(sizeof(cbm_git_context_t) == 80, "cbm_git_context_t layout");
_Static_assert(sizeof(cbm_worktree_status_t) == 48, "cbm_worktree_status_t layout");
_Static_assert(sizeof(cbm_adr_heading_t) == 40, "cbm_adr_heading_t layout");

_Static_assert(sizeof(cbm_index_resource_policy_t) == 64, "cbm_index_resource_policy_t layout");
_Static_assert(sizeof(cbm_index_worker_result_t) == 4288 &&
                   offsetof(cbm_index_worker_result_t, resource_violation) == 4248 &&
                   offsetof(cbm_index_worker_result_t, response) == 4280,
               "cbm_index_worker_result_t layout");
_Static_assert(sizeof(cbm_cross_repo_result_t) == 64 &&
                   offsetof(cbm_cross_repo_result_t, skipped_projects) == 48,
               "cbm_cross_repo_result_t layout");
_Static_assert(sizeof(cbm_cross_repo_skip_t) == 16, "cbm_cross_repo_skip_t layout");
_Static_assert(sizeof(cbm_ignored_file_t) == 16, "cbm_ignored_file_t layout");
_Static_assert(sizeof(cbm_file_error_t) == 24, "cbm_file_error_t layout");
#endif

void cbm_index_set_worker_role(bool is_worker, const char *response_out);
typedef struct cbm_architecture_jobs cbm_architecture_jobs_t;
cbm_architecture_jobs_t *cbm_architecture_jobs_new(void);
void cbm_architecture_jobs_free(cbm_architecture_jobs_t *jobs);
char *cbm_architecture_jobs_request(cbm_architecture_jobs_t *jobs, cbm_store_t *store,
                                    const char *project, int64_t entry_node_id);
struct cbm_config;
void cbm_mcp_server_set_config(cbm_mcp_server_t *srv, struct cbm_config *cfg);
void cbm_mcp_doc_links_test_fail_sample_alloc_after(int successful_copies);
bool cbm_mcp_doc_links_test_sample_alloc_failed(void);

#endif
