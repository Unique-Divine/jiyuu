//! Typed entry points shared with the native ABI. Callers must honor each
//! entry point's borrowing and result ownership requirements.
pub(crate) use crate::architecture_projection::cbm_store_architecture_projection as architecture_projection;
pub(crate) use crate::doc_links_preview::cbm_store_free_doc_link_previews as free_doc_link_previews;
pub(crate) use crate::store_adr_ffi::{
    cbm_store_adr_delete as adr_delete, cbm_store_adr_free as adr_free,
    cbm_store_adr_get as adr_get, cbm_store_adr_store as adr_store,
    cbm_store_adr_update_sections as adr_update_sections,
};
pub(crate) use crate::store_architecture_ffi::{
    cbm_store_architecture_free as architecture_free,
    cbm_store_get_architecture as get_architecture,
};
pub(crate) use crate::store_bfs_ffi::{
    cbm_store_bfs as bfs, cbm_store_bfs_multi as bfs_multi,
    cbm_store_bfs_with_edge_limit as bfs_with_edge_limit,
    cbm_store_traverse_free as traverse_free,
};
pub(crate) use crate::store_compare_ffi::cbm_store_compare_graphs as compare_graphs;
pub(crate) use crate::store_coverage_ffi::{
    cbm_store_coverage_get as coverage_get,
    cbm_store_coverage_get_path as coverage_get_path,
    cbm_store_coverage_get_scope as coverage_get_scope,
    cbm_store_coverage_get_unresolved_path as coverage_get_unresolved_path,
    cbm_store_coverage_has_unresolved_candidate as coverage_has_unresolved_candidate,
    cbm_store_coverage_meta_clear as coverage_meta_clear,
    cbm_store_coverage_meta_get as coverage_meta_get,
    cbm_store_coverage_shadow_project as coverage_shadow_project,
    cbm_store_free_coverage as free_coverage,
};
pub(crate) use crate::store_doc_candidates_ffi::{
    cbm_store_doc_candidates_for_path as doc_candidates_for_path,
    cbm_store_doc_candidates_free as doc_candidates_free,
    cbm_store_doc_candidates_get as doc_candidates_get,
};
pub(crate) use crate::store_doc_links_ffi::{
    cbm_store_doc_links_preview as doc_links_preview,
    cbm_store_doc_links_summary as doc_links_summary,
    cbm_store_free_doc_link_reasons as free_doc_link_reasons,
    cbm_store_free_doc_links as free_doc_links,
};
pub(crate) use crate::store_edges_ffi::{
    cbm_store_count_edges as count_edges,
    cbm_store_count_edges_by_type as count_edges_by_type,
    cbm_store_fetch_call_edges as fetch_call_edges,
    cbm_store_find_edges_by_source_type as find_edges_by_source_type,
    cbm_store_find_edges_by_target_type as find_edges_by_target_type,
    cbm_store_free_call_edges as free_call_edges,
    cbm_store_free_edges as free_edges, cbm_store_node_degree as node_degree,
};
pub(crate) use crate::store_file_records_ffi::{
    cbm_store_clear_file_hash as clear_file_hash,
    cbm_store_free_file_hashes as free_file_hashes,
    cbm_store_get_file_hash as get_file_hash,
    cbm_store_get_file_hashes as get_file_hashes,
    cbm_store_inputs_moved as inputs_moved,
};
pub(crate) use crate::store_generation_ffi::cbm_store_generation as generation;
pub(crate) use crate::store_handle_ffi::{
    cbm_store_close as close, cbm_store_db_path as db_path,
    cbm_store_error as error, cbm_store_get_db as get_db,
    cbm_store_open as open, cbm_store_open_memory as open_memory,
    cbm_store_open_path as open_path,
    cbm_store_open_path_query as open_path_query,
    cbm_store_read_batch_begin as read_batch_begin,
    cbm_store_read_batch_end as read_batch_end,
};
pub(crate) use crate::store_node_reads_ffi::{
    cbm_store_find_nodes_by_qn_base as find_nodes_by_qn_base,
    cbm_store_find_nodes_by_qn_suffix as find_nodes_by_qn_suffix,
    cbm_store_free_nodes as free_nodes,
};
pub(crate) use crate::store_nodes_ffi::{
    cbm_store_count_nodes as count_nodes,
    cbm_store_find_node_by_id as find_node_by_id,
    cbm_store_find_node_by_qn as find_node_by_qn,
    cbm_store_find_nodes_by_file as find_nodes_by_file,
    cbm_store_find_nodes_by_name as find_nodes_by_name,
};
pub(crate) use crate::store_outline_ffi::{
    cbm_store_free_file_outline as free_file_outline,
    cbm_store_get_file_outline as get_file_outline,
};
pub(crate) use crate::store_paths_ffi::{
    cbm_store_list_files as list_files,
    cbm_store_node_neighbor_names as node_neighbor_names,
};
#[cfg(all(feature = "c-backend", not(test)))]
pub(crate) use crate::store_pattern_ffi::cbm_store_set_pattern_search_reader as set_pattern_search_reader;
pub(crate) use crate::store_pattern_ffi::{
    cbm_store_search as search, cbm_store_search_free as search_free,
    cbm_store_search_pattern as search_pattern,
};
pub(crate) use crate::store_projects_ffi::cbm_project_free_fields as project_free_fields;
pub(crate) use crate::store_projects_ffi::{
    cbm_store_free_projects as free_projects,
    cbm_store_get_project as get_project,
    cbm_store_list_projects as list_projects,
};
pub(crate) use crate::store_publication_ffi::{
    cbm_store_backup_path as backup_path,
    cbm_store_check_integrity as check_integrity,
    cbm_store_check_integrity_verdict as check_integrity_verdict,
    cbm_store_checkpoint as checkpoint,
    cbm_store_prepare_path_for_replace as prepare_path_for_replace,
};
pub(crate) use crate::store_schema_ffi::{
    cbm_store_count_edges_scoped as count_edges_scoped,
    cbm_store_count_nodes_scoped as count_nodes_scoped,
    cbm_store_get_schema as get_schema,
    cbm_store_get_schema_counts_scoped as get_schema_counts_scoped,
    cbm_store_normalize_arch_path as normalize_arch_path,
    cbm_store_schema_free as schema_free,
};
pub(crate) use crate::store_vector_ffi::{
    cbm_store_free_vector_results as free_vector_results,
    cbm_store_vector_search as vector_search,
};
