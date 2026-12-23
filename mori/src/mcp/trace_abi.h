/*
 * trace_abi.h: struct layouts that trace_tools/graph.rs mirrors. mcp.c includes
 * it once. Change both sides together.
 */
#ifndef CBM_MCP_TRACE_ABI_H
#define CBM_MCP_TRACE_ABI_H

#include "store/store.h"
#include <stddef.h>
#include <stdint.h>

#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_coverage_row_t) == 24 && sizeof(cbm_edge_t) == 48 &&
                   offsetof(cbm_edge_t, source_id) == 16 &&
                   offsetof(cbm_edge_t, properties_json) == 40 &&
                   sizeof(cbm_doc_candidate_t) == 48 && offsetof(cbm_doc_candidate_t, p) == 32 &&
                   offsetof(cbm_doc_candidate_t, evidence) == 40,
               "Rust trace row layout");
_Static_assert(sizeof(cbm_node_hop_t) == 72 && offsetof(cbm_node_hop_t, hop) == 64 &&
                   sizeof(cbm_edge_info_t) == 56 && offsetof(cbm_edge_info_t, type) == 16 &&
                   offsetof(cbm_edge_info_t, source_id) == 32 &&
                   offsetof(cbm_edge_info_t, properties_json) == 48 &&
                   sizeof(cbm_traverse_result_t) == 96 &&
                   offsetof(cbm_traverse_result_t, visited) == 64 &&
                   offsetof(cbm_traverse_result_t, edges) == 80 &&
                   offsetof(cbm_traverse_result_t, truncated) == 92 &&
                   offsetof(cbm_traverse_result_t, edges_truncated) == 93,
               "Rust trace walk layout");
_Static_assert(sizeof(cbm_coverage_meta_t) == 64 &&
                   offsetof(cbm_coverage_meta_t, coverage_version) == 48 &&
                   offsetof(cbm_coverage_meta_t, unresolved_calls_complete) == 53,
               "Rust trace coverage layout");
#endif

#endif /* CBM_MCP_TRACE_ABI_H */
