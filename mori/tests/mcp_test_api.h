#ifndef MORI_MCP_TEST_API_H
#define MORI_MCP_TEST_API_H

/* C tests exercise these native entry points in the Rust library. */
#include "daemon/mcp_types.h"
#include "mcp/mcp.h"
#include "pipeline/pipeline.h"
#include "store/store.h"
#include <stdatomic.h>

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
