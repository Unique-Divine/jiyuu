//! Rust implementations and registration for the C graph engine.

// Link the native archive prepared by its build script, including hooks in tests.
#[cfg(any(feature = "c-backend", test))]
use mori_native_sys as _;

#[cfg(unix)]
#[path = "daemon/ipc/mod.rs"]
pub mod ipc;

#[cfg(feature = "native-engine-abi")]
#[doc(hidden)]
#[path = "cypher/cypher_scalar.rs"]
pub mod cypher_scalar;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "mcp/stdio/mod.rs"]
mod stdio;

#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/adoc_doc_links.rs"]
mod adoc_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/ansible/mod.rs"]
mod ansible;
#[cfg(feature = "native-engine-abi")]
#[path = "store/architecture_projection.rs"]
mod architecture_projection;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_basis.rs"]
mod artifact_basis;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_export.rs"]
mod artifact_export;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_file.rs"]
mod artifact_file;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_import.rs"]
mod artifact_import;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_mark.rs"]
mod artifact_mark;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_metadata.rs"]
mod artifact_metadata;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_rename.rs"]
mod artifact_rename;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_reuse.rs"]
mod artifact_reuse;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/artifact_snapshot.rs"]
mod artifact_snapshot;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/closed_files.rs"]
mod closed_files;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/closure_kotlin_types.rs"]
mod closure_kotlin_types;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/closure_names.rs"]
mod closure_names;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/closure_plan.rs"]
mod closure_plan;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/compile_commands.rs"]
mod compile_commands;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/complexity/mod.rs"]
mod complexity;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/config_graph.rs"]
mod config_graph;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/configlink.rs"]
mod configlink;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/configures.rs"]
mod configures;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/csharp_doc_links/mod.rs"]
mod csharp_doc_links;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/decorator_tags/mod.rs"]
mod decorator_tags;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/definition_props.rs"]
mod definition_props;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/detect_changes/mod.rs"]
mod detect_changes;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/diagrams.rs"]
mod diagrams;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/doc_file_links.rs"]
mod doc_file_links;
#[cfg(feature = "native-engine-abi")]
#[path = "store/doc_links_preview.rs"]
mod doc_links_preview;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/docker_image.rs"]
mod docker_image;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/envjoin.rs"]
mod envjoin;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/explicit_override/mod.rs"]
mod explicit_override;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/extract_channels.rs"]
mod extract_channels;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/extract_k8s.rs"]
mod extract_k8s;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/extraction_schedule.rs"]
mod extraction_schedule;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "foundation/ffi_output.rs"]
mod ffi_output;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/git_diff.rs"]
mod git_diff;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/git_history.rs"]
mod git_history;
#[cfg(feature = "native-engine-abi")]
#[path = "graph_buffer/mod.rs"]
mod graph_buffer;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/import_path.rs"]
mod import_path;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/importance.rs"]
mod importance;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/jvm_doc_links/mod.rs"]
mod jvm_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/kubernetes.rs"]
mod kubernetes;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lang_specs.rs"]
mod lang_specs;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/markdown_doc_links.rs"]
mod markdown_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/impact_graph.rs"]
mod mcp_impact_graph;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/msbuild_condition.rs"]
mod msbuild_condition;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/msbuild_expand.rs"]
mod msbuild_expand;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/msbuild_import.rs"]
mod msbuild_import;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/native_doc_links.rs"]
mod native_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "graph_buffer/native_graph_buffer.rs"]
mod native_graph_buffer;
#[cfg(feature = "native-engine-abi")]
#[path = "foundation/native_hash_table.rs"]
mod native_hash_table;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/native_parser.rs"]
mod native_parser;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/operator_helm.rs"]
mod operator_helm;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/pdf_doc_links.rs"]
mod pdf_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/pkgmap/mod.rs"]
mod pkgmap;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rst_doc_links.rs"]
mod rst_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_bindings.rs"]
mod rust_doc_bindings;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_cargo.rs"]
mod rust_doc_cargo;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_index.rs"]
mod rust_doc_index;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_lines.rs"]
mod rust_doc_lines;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_lookup.rs"]
mod rust_doc_lookup;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_path.rs"]
mod rust_doc_path;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_reference.rs"]
mod rust_doc_reference;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/rust_doc_scope.rs"]
mod rust_doc_scope;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/search/mod.rs"]
mod search;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/search_code_request/mod.rs"]
mod search_code_request;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/semantic_admission.rs"]
mod semantic_admission;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/semantic_candidates.rs"]
mod semantic_candidates;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/semantic_edges/mod.rs"]
mod semantic_edges;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/service_patterns.rs"]
mod service_patterns;
#[cfg(feature = "native-engine-abi")]
#[path = "foundation/sha256.rs"]
mod sha256;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/shell_pass.rs"]
mod shell_pass;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/similarity/mod.rs"]
mod similarity;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "mcp/snippet_window/mod.rs"]
mod snippet_window;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "foundation/source_text.rs"]
mod source_text;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/spawn_patterns.rs"]
mod spawn_patterns;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/swift_owner_index.rs"]
mod swift_owner_index;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/swift_package_map.rs"]
mod swift_package_map;
#[path = "pipeline/swift_signature_index.rs"]
mod swift_signature_index;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/terraform.rs"]
mod terraform;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/test_edges.rs"]
mod test_edges;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "mcp/trace_page.rs"]
mod trace_page;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "mcp/trace_predecessor.rs"]
mod trace_predecessor;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/trace_tools/mod.rs"]
mod trace_tools;
#[cfg(all(feature = "c-backend", test))]
#[path = "mcp/trace_tools_recorded_test.rs"]
mod trace_tools_recorded_test;

#[cfg(all(feature = "c-backend", not(test)))]
pub use search::register_search_readers;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/config_cli/mod.rs"]
mod config_cli;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/tiered_profiles/mod.rs"]
mod tiered_profiles;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "mcp/mcp_dispatch/methods.rs"]
mod mcp_methods;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "mcp/project_listing/mod.rs"]
mod project_listing;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/project_response/mod.rs"]
mod project_response;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/delete_project.rs"]
mod delete_project;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/index_coverage.rs"]
mod index_coverage;
#[cfg(feature = "native-engine-abi")]
#[path = "traces/ingest_trace.rs"]
mod ingest_trace;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/manage_adr.rs"]
mod manage_adr;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "discover/path_verdict.rs"]
mod path_verdict;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/args/mod.rs"]
pub mod args;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/startup.rs"]
pub mod startup;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/activity.rs"]
mod ui_activity;
#[cfg(feature = "native-engine-abi")]
#[path = "ui/activity_ffi.rs"]
mod ui_activity_ffi;
#[cfg(all(feature = "c-backend", test, target_os = "linux"))]
#[path = "ui/activity_replies_test.rs"]
mod ui_activity_replies_test;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/config.rs"]
mod ui_config;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/atlas/mod.rs"]
mod ui_atlas_graph;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/atlas.rs"]
mod ui_atlas;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/atlas_handout.rs"]
mod ui_atlas_handout;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/atlas_impact.rs"]
mod ui_atlas_impact;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/atlas_metrics.rs"]
mod ui_atlas_metrics;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/atlas_why.rs"]
mod ui_atlas_why;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/handler.rs"]
mod ui_handler;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/http_host.rs"]
mod ui_http_host;

#[cfg(all(feature = "c-backend", test, target_os = "linux"))]
#[path = "ui/http_server_test.rs"]
mod ui_http_server_test;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/http_transport.rs"]
mod ui_http_transport;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/layout.rs"]
mod ui_layout;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/layout_ffi.rs"]
mod ui_layout_ffi;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/layout_handler.rs"]
mod ui_layout_handler;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/layout_regions.rs"]
mod ui_layout_regions;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/logs.rs"]
mod ui_logs;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/source_routes.rs"]
mod ui_source_routes;

#[cfg(all(feature = "c-backend", test, unix))]
#[path = "ui/source_routes_test.rs"]
mod ui_source_routes_test;

#[cfg(feature = "native-engine-abi")]
#[path = "ui/xrepo.rs"]
mod ui_xrepo;

#[cfg(any(feature = "graphql-callbacks", test))]
#[path = "pipeline/gqlgen.rs"]
mod gqlgen;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/gqlgen_config.rs"]
mod gqlgen_config;
#[cfg(any(all(feature = "graphql-callbacks", not(test)), test))]
#[path = "../internal/cbm/graphql_document.rs"]
mod graphql_document;
#[cfg(any(feature = "graphql-callbacks", test))]
#[path = "pipeline/graphql_link.rs"]
mod graphql_link;
#[cfg(any(feature = "graphql-callbacks", test))]
#[path = "pipeline/link.rs"]
mod link;
#[cfg(any(feature = "graphql-callbacks", test))]
#[path = "pipeline/route_writer.rs"]
mod route_writer;

#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "daemon/coordinator.rs"]
mod coordinator;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "daemon/application/mod.rs"]
mod daemon_application;
#[cfg(all(unix, feature = "native-engine-abi"))]
#[path = "daemon/bootstrap/mod.rs"]
mod daemon_bootstrap;
#[cfg(all(unix, feature = "native-engine-abi"))]
#[path = "daemon/host/mod.rs"]
mod daemon_host;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "daemon/host/named_watch.rs"]
mod daemon_host_named_watch;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "daemon/service/mod.rs"]
mod daemon_service;
#[cfg(any(feature = "native-engine-abi", all(unix, test)))]
#[path = "daemon/index_supervision/mod.rs"]
mod index_supervision;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "daemon/job_recovery/mod.rs"]
mod job_recovery;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "watcher/named_watch.rs"]
mod named_watch;
#[cfg(all(unix, feature = "native-engine-abi"))]
#[path = "daemon/native_thread.rs"]
mod native_thread;
#[cfg(all(unix, feature = "native-engine-abi"))]
#[path = "daemon/project_lock.rs"]
mod project_lock;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "watcher/repair_recovery.rs"]
mod repair_recovery;
#[cfg(any(feature = "native-engine-abi", test))]
mod watcher;

#[cfg(all(feature = "graphql-callbacks", not(test)))]
#[path = "pipeline/graphql_ffi.rs"]
mod graphql_ffi;

#[cfg(all(feature = "graphql-callbacks", not(test)))]
pub use graphql_ffi::mori_register_graphql_callbacks;

#[cfg(all(feature = "c-backend", test))]
#[test]
fn rusqlite_uses_the_c_backend_sqlite() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let omit_load_extension: bool = db
        .query_row(
            "SELECT sqlite_compileoption_used('OMIT_LOAD_EXTENSION')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    // The Mori amalgamation omits extension loading. The separately bundled
    // rusqlite archive includes it, so this checks which SQLite was linked.
    assert!(omit_load_extension);
}

#[cfg(all(feature = "c-backend", test, unix))]
#[path = "discover/discovery_spike/mod.rs"]
mod discovery_spike;

#[cfg(feature = "native-engine-abi")]
#[path = "foundation/abi_rows.rs"]
mod abi_rows;

#[cfg(feature = "native-engine-abi")]
#[path = "discover/discovery_spike/results.rs"]
mod discover_results;

#[cfg(feature = "native-engine-abi")]
#[path = "discover/discovery_spike/native.rs"]
mod discover_walk;

#[cfg(all(feature = "c-backend", unix))]
#[path = "store/staged_graph/mod.rs"]
mod staged_graph;

#[cfg(all(feature = "c-backend", not(test), unix))]
pub use staged_graph::native::register as mori_register_staged_graph_writer;

#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/index_manifest.rs"]
mod index_manifest;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/dbt.rs"]
mod dbt;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/graphql_extract.rs"]
mod graphql_extract;

#[cfg(feature = "c-backend")]
pub use graphql_extract::register as mori_register_graphql_extractor;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/env_accesses.rs"]
mod env_accesses;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/nextjs.rs"]
mod nextjs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/type_assigns.rs"]
mod type_assigns;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/swift_names.rs"]
mod swift_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/url_fold.rs"]
mod url_fold;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/route_path.rs"]
mod route_path;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/go_cross.rs"]
mod go_cross;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/go_results.rs"]
mod go_results;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/resolver.rs"]
mod resolver;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_resolver_bridge.rs"]
mod go_resolver_bridge;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_eval.rs"]
mod go_eval;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/type_compare.rs"]
mod type_compare;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_identity.rs"]
mod go_identity;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/go_build_constraint.rs"]
mod go_build_constraint;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/go_imports.rs"]
mod go_imports;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_registry_ast.rs"]
mod go_registry_ast;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_registry_defs.rs"]
mod go_registry_defs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_registry_generics.rs"]
mod go_registry_generics;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_types.rs"]
mod go_types;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/go_types_native.rs"]
mod go_types_native;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/native_import.rs"]
mod native_import;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/native_tree.rs"]
mod native_tree;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_type_names.rs"]
mod csharp_type_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_member_lookup.rs"]
mod csharp_member_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_expression_types.rs"]
mod csharp_expression_types;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_call_dispatch.rs"]
mod csharp_call_dispatch;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_body_bindings.rs"]
mod csharp_body_bindings;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_file_bodies.rs"]
mod csharp_file_bodies;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_registry_definitions.rs"]
mod csharp_registry_definitions;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/csharp_ast_refinement.rs"]
mod csharp_ast_refinement;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_builtins.rs"]
mod kotlin_builtins;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_expression_nodes.rs"]
mod kotlin_expression_nodes;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_expression.rs"]
mod kotlin_expression;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_delegate_access.rs"]
mod kotlin_delegate_access;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_import_binding.rs"]
mod kotlin_import_binding;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_member_lookup.rs"]
mod kotlin_member_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_method_returns.rs"]
mod kotlin_method_returns;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_names.rs"]
mod kotlin_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_cast_end.rs"]
mod kotlin_cast_end;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_type_tests.rs"]
mod kotlin_type_tests;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_ast_signature.rs"]
mod kotlin_ast_signature;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_declarations.rs"]
mod kotlin_declarations;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_inheritance.rs"]
mod kotlin_inheritance;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_class_fields.rs"]
mod kotlin_class_fields;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_class_registration.rs"]
mod kotlin_class_registration;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_companion.rs"]
mod kotlin_companion;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_type_declaration.rs"]
mod kotlin_type_declaration;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_dsl_receiver.rs"]
mod kotlin_dsl_receiver;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_function_declaration.rs"]
mod kotlin_function_declaration;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_top_level_property.rs"]
mod kotlin_top_level_property;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_function_parameters.rs"]
mod kotlin_function_parameters;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_assignments.rs"]
mod kotlin_assignments;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_if_smart_cast.rs"]
mod kotlin_if_smart_cast;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_when_smart_cast.rs"]
mod kotlin_when_smart_cast;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_statement.rs"]
mod kotlin_statement;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_call_walk.rs"]
mod kotlin_call_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_call_dispatch.rs"]
mod kotlin_call_dispatch;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_navigation.rs"]
mod kotlin_navigation;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_bare_call.rs"]
mod kotlin_bare_call;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_function_body.rs"]
mod kotlin_function_body;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_top_level_walk.rs"]
mod kotlin_top_level_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_process_file.rs"]
mod kotlin_process_file;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_run_file.rs"]
mod kotlin_run_file;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_run_cross.rs"]
mod kotlin_run_cross;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_cross_def.rs"]
mod kotlin_cross_def;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_type_names.rs"]
mod kotlin_type_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_for_statement.rs"]
mod kotlin_for_statement;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_lambda.rs"]
mod kotlin_lambda;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_constructors.rs"]
mod kotlin_constructors;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_trailing_lambda.rs"]
mod kotlin_trailing_lambda;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_property_delegate.rs"]
mod kotlin_property_delegate;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_destructuring.rs"]
mod kotlin_destructuring;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_single_property.rs"]
mod kotlin_single_property;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_signature_types.rs"]
mod kotlin_signature_types;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_source_repair.rs"]
mod kotlin_source_repair;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/kotlin_type_node.rs"]
mod kotlin_type_node;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_cargo.rs"]
mod rust_cargo;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_rustdoc.rs"]
mod rust_rustdoc;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/native_scope.rs"]
mod native_scope;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/native_calls.rs"]
mod native_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/native_type_registry.rs"]
mod native_type_registry;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/registry_overloads.rs"]
mod registry_overloads;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/registry_names.rs"]
mod registry_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/registry_prefix.rs"]
mod registry_prefix;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/registry_chain.rs"]
mod registry_chain;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_access.rs"]
mod java_access;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_call.rs"]
mod java_call;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_call_walk.rs"]
mod java_call_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_cross_defs.rs"]
mod java_cross_defs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_cross_file.rs"]
mod java_cross_file;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_cross_registry.rs"]
mod java_cross_registry;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_expression.rs"]
mod java_expression;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_fields.rs"]
mod java_fields;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_file_defs.rs"]
mod java_file_defs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_lsp_imports.rs"]
mod java_lsp_imports;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_lambda.rs"]
mod java_lambda;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_member_lookup.rs"]
mod java_member_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_method.rs"]
mod java_method;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_reference.rs"]
mod java_reference;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_signature_patch.rs"]
mod java_signature_patch;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_signature_text.rs"]
mod java_signature_text;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_single_file.rs"]
mod java_single_file;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_statement.rs"]
mod java_statement;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_type_name.rs"]
mod java_type_name;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_type_node.rs"]
mod java_type_node;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/java_walk.rs"]
mod java_walk;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/php_resolver/mod.rs"]
mod php_resolver;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_type_node.rs"]
mod php_type_node;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_declarations.rs"]
mod php_declarations;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_doc_type.rs"]
mod php_doc_type;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_doc_comments.rs"]
mod php_doc_comments;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_names.rs"]
mod php_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_signature.rs"]
mod php_signature;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_import_bindings.rs"]
mod php_import_bindings;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_file_walk.rs"]
mod php_file_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_scopes.rs"]
mod php_scopes;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_calls.rs"]
mod php_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_callable_sites.rs"]
mod php_callable_sites;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_body_walk.rs"]
mod php_body_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_expr.rs"]
mod php_expr;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_statement_bindings.rs"]
mod php_statement_bindings;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_narrowing.rs"]
mod php_narrowing;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_property_types.rs"]
mod php_property_types;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_doc_class.rs"]
mod php_doc_class;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_doc_aliases.rs"]
mod php_doc_aliases;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_trait_uses.rs"]
mod php_trait_uses;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_trait_flatten.rs"]
mod php_trait_flatten;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_method_returns.rs"]
mod php_method_returns;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_class_refinement.rs"]
mod php_class_refinement;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_field_storage.rs"]
mod php_field_storage;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_registry_seed.rs"]
mod php_registry_seed;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/native_resolved_calls.rs"]
mod native_resolved_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_call_rows.rs"]
mod php_call_rows;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_run.rs"]
mod php_run;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/php_use_table.rs"]
mod php_use_table;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/ruby_lookup.rs"]
mod ruby_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ruby_lsp.rs"]
mod ruby_lsp;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/node_helpers.rs"]
mod node_helpers;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/type_refs.rs"]
mod type_refs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_path.rs"]
mod rust_path;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_builtins.rs"]
mod rust_builtins;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_imports.rs"]
mod rust_imports;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_type_parse.rs"]
mod rust_type_parse;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_dispatch.rs"]
mod rust_dispatch;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_macro_text.rs"]
mod rust_macro_text;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_macro_rules.rs"]
mod rust_macro_rules;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_macro_expand.rs"]
mod rust_macro_expand;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_operator.rs"]
mod rust_operator;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_substitute.rs"]
mod rust_substitute;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_registry_traits.rs"]
mod rust_registry_traits;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_expr_calls.rs"]
mod rust_expr_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_template_methods.rs"]
mod rust_template_methods;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_body_walk.rs"]
mod rust_body_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_file_walk.rs"]
mod rust_file_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_resolve_calls.rs"]
mod rust_resolve_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_local_defs.rs"]
mod rust_local_defs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_derive_methods.rs"]
mod rust_derive_methods;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_local_refine.rs"]
mod rust_local_refine;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_cross_defs.rs"]
mod rust_cross_defs;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_run.rs"]
mod rust_run;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_batch.rs"]
mod rust_batch;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_call_output.rs"]
mod rust_call_output;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_statement.rs"]
mod rust_statement;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_bounds.rs"]
mod rust_bounds;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/rust_value.rs"]
mod rust_value;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/c_field_lookup/mod.rs"]
mod c_field_lookup;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/perl_packages/mod.rs"]
mod perl_packages;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/perl_resolver.rs"]
mod perl_resolver;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/ts_type_text.rs"]
mod ts_type_text;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_import_aliases.rs"]
mod ts_import_aliases;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_signature_updates.rs"]
mod ts_signature_updates;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_registry_population.rs"]
mod ts_registry_population;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_relater.rs"]
mod ts_relater;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_eval_memo.rs"]
mod ts_eval_memo;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_work_budget.rs"]
mod ts_work_budget;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_conditional.rs"]
mod ts_conditional;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_stdlib.rs"]
mod ts_stdlib;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_emit.rs"]
mod ts_emit;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_signature_index.rs"]
mod ts_signature_index;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_import_storage.rs"]
mod ts_import_storage;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_bindings.rs"]
mod ts_bindings;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_narrowing.rs"]
mod ts_narrowing;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_process_node.rs"]
mod ts_process_node;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_process_file.rs"]
mod ts_process_file;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_run.rs"]
mod ts_run;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_symbols.rs"]
mod ts_symbols;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_walk.rs"]
mod ts_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_member_lookup.rs"]
mod ts_member_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_expression.rs"]
mod ts_expression;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_resolve_call.rs"]
mod ts_resolve_call;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/ts_overload.rs"]
mod ts_overload;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/rust_use_imports.rs"]
mod rust_use_imports;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/markdown_extract/mod.rs"]
mod markdown_extract;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/ts_static_imports.rs"]
mod ts_static_imports;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/c_include_imports.rs"]
mod c_include_imports;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_qualified_name.rs"]
mod c_qualified_name;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_builtin_names.rs"]
mod c_builtin_names;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_eval_memo.rs"]
mod c_eval_memo;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_type_text.rs"]
mod c_type_text;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_dynamic_resolver.rs"]
mod c_dynamic_resolver;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_dedup_set.rs"]
mod c_dedup_set;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_first_type_index.rs"]
mod c_first_type_index;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_adl.rs"]
mod c_adl;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_chain_operand.rs"]
mod c_chain_operand;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_chain_stack.rs"]
mod c_chain_stack;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_chain_walk.rs"]
mod c_chain_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_eval_control.rs"]
mod c_eval_control;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_member_lookup.rs"]
mod c_member_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_operator_lookup.rs"]
mod c_operator_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_template_calls.rs"]
mod c_template_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_value_expr.rs"]
mod c_value_expr;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_lookup_expr.rs"]
mod c_lookup_expr;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_initializers.rs"]
mod c_initializers;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_configured_owner.rs"]
mod c_configured_owner;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_call_carriers.rs"]
mod c_call_carriers;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_file_bodies.rs"]
mod c_file_bodies;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_entry_driver.rs"]
mod c_entry_driver;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_class_functions.rs"]
mod c_class_functions;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_call_targets.rs"]
mod c_call_targets;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_synthetic_calls.rs"]
mod c_synthetic_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_declaration_bindings.rs"]
mod c_declaration_bindings;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_scope_bindings.rs"]
mod c_scope_bindings;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_cross_definitions.rs"]
mod c_cross_definitions;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_local_definitions.rs"]
mod c_local_definitions;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_declarator_type.rs"]
mod c_declarator_type;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_call_output.rs"]
mod c_call_output;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_fp_binding.rs"]
mod c_fp_binding;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_name_lookup.rs"]
mod c_name_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_template_type.rs"]
mod c_template_type;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/c_type_ast.rs"]
mod c_type_ast;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/csharp_imports.rs"]
mod csharp_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/es_imports.rs"]
mod es_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/java_imports.rs"]
mod java_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/kotlin_imports.rs"]
mod kotlin_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/kotlin_primary_constructor.rs"]
mod kotlin_primary_constructor;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/kotlin_type_imports.rs"]
mod kotlin_type_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lua_imports.rs"]
mod lua_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/native_imports.rs"]
mod native_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/php_imports.rs"]
mod php_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/python_namespace_facts.rs"]
mod python_namespace_facts;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/r_imports.rs"]
mod r_imports;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/require_names.rs"]
mod require_names;
#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/ruby_imports.rs"]
mod ruby_imports;
#[cfg(any(feature = "native-engine-abi", test))]
#[cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]
#[path = "pipeline/rust_module_tree.rs"]
mod rust_module_tree;

// Its callers need the C program. The pure test build runs its tests alone.
#[cfg(any(feature = "native-engine-abi", test))]
#[cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]
#[path = "cli/activation_transaction/mod.rs"]
mod activation_transaction;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/client_config/mod.rs"]
mod client_config;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/clients/mod.rs"]
pub mod clients;
#[cfg(feature = "native-engine-test-seams")]
#[path = "cli/config_fuzz_abi.rs"]
mod config_fuzz_abi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/config_json_like/mod.rs"]
mod config_json_like;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/config_text_edit/mod.rs"]
mod config_text_edit;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/config_toml_edit/mod.rs"]
mod config_toml_edit;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/config_yaml_edit/mod.rs"]
mod config_yaml_edit;
// The standalone C test runner links the test-seam archive without main.c,
// which the entry modules call.
#[cfg(any(
    test,
    all(
        feature = "native-engine-abi",
        any(feature = "c-backend", not(feature = "native-engine-test-seams"))
    )
))]
#[path = "entry/mod.rs"]
mod entry;
#[cfg(feature = "c-backend")]
pub use entry::process::invocation;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/architecture/mod.rs"]
mod architecture;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/compare_graphs.rs"]
mod compare_graphs;
#[cfg(all(unix, any(feature = "native-engine-abi", test)))]
#[path = "daemon/runtime/mod.rs"]
mod daemon_runtime;
#[cfg(all(feature = "c-backend", target_os = "linux", test))]
#[path = "mcp/detect_changes_recorded_test.rs"]
mod detect_changes_recorded_test;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/file_outline/mod.rs"]
mod file_outline;
#[cfg(feature = "native-engine-abi")]
#[path = "store/fts_writer.rs"]
mod fts_writer;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/graph_queries/mod.rs"]
mod graph_queries;
#[cfg(all(feature = "c-backend", test))]
#[path = "mcp/graph_queries_recorded_test.rs"]
mod graph_queries_recorded_test;
#[cfg(all(feature = "c-backend", test))]
#[path = "mcp/graph_tools_recorded_test.rs"]
mod graph_tools_recorded_test;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/hooks/mod.rs"]
mod hooks;
#[cfg(all(feature = "c-backend", target_os = "linux", test))]
#[path = "mcp/index_repository_recorded_test.rs"]
mod index_repository_recorded_test;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/install/mod.rs"]
mod install;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "store/leiden.rs"]
mod leiden;
#[cfg(all(feature = "c-backend", test, unix))]
#[path = "mcp/project_tools_recorded_test.rs"]
mod project_tools_recorded_test;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/request.rs"]
mod request;
#[cfg(all(feature = "c-backend", unix, test))]
#[path = "mcp/search_code_recorded_test.rs"]
mod search_code_recorded_test;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/settings/mod.rs"]
mod settings;
// After the modules that declare the same C functions with opaque types.
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/index_repository/mod.rs"]
mod index_repository;
#[cfg(all(feature = "c-backend", test))]
#[path = "store/rows_recorded_test.rs"]
mod rows_recorded_test;
#[cfg(feature = "native-engine-abi")]
#[path = "store/adr.rs"]
mod store_adr;
#[cfg(feature = "native-engine-abi")]
#[path = "store/adr_ffi.rs"]
mod store_adr_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/adr_store.rs"]
mod store_adr_store;
#[cfg(feature = "native-engine-abi")]
#[path = "store/api.rs"]
mod store_api;
#[cfg(feature = "native-engine-abi")]
#[path = "store/architecture.rs"]
mod store_architecture;
#[cfg(feature = "native-engine-abi")]
#[path = "store/architecture_ffi.rs"]
mod store_architecture_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/bfs.rs"]
mod store_bfs;
#[cfg(feature = "native-engine-abi")]
#[path = "store/bfs_ffi.rs"]
mod store_bfs_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/compare.rs"]
mod store_compare;
#[cfg(feature = "native-engine-abi")]
#[path = "store/compare_ffi.rs"]
mod store_compare_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/coverage.rs"]
mod store_coverage;
#[cfg(feature = "native-engine-abi")]
#[path = "store/coverage_ffi.rs"]
mod store_coverage_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/store_digest/mod.rs"]
mod store_digest;
#[cfg(feature = "native-engine-abi")]
#[path = "store/doc_candidates.rs"]
mod store_doc_candidates;
#[cfg(feature = "native-engine-abi")]
#[path = "store/doc_candidates_ffi.rs"]
mod store_doc_candidates_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/doc_links.rs"]
mod store_doc_links;
#[cfg(feature = "native-engine-abi")]
#[path = "store/doc_links_ffi.rs"]
mod store_doc_links_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/edges.rs"]
mod store_edges;
#[cfg(feature = "native-engine-abi")]
#[path = "store/edges_ffi.rs"]
mod store_edges_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/file_records.rs"]
mod store_file_records;
#[cfg(feature = "native-engine-abi")]
#[path = "store/file_records_ffi.rs"]
mod store_file_records_ffi;
#[cfg(all(feature = "c-backend", test))]
#[path = "store/test_fixture.rs"]
mod store_fixture;
#[cfg(feature = "native-engine-abi")]
#[path = "store/generation.rs"]
mod store_generation;
#[cfg(feature = "native-engine-abi")]
#[path = "store/generation_ffi.rs"]
mod store_generation_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/graph_cache.rs"]
mod store_graph_cache;
#[cfg(feature = "native-engine-abi")]
#[path = "store/graph_mem.rs"]
mod store_graph_mem;
#[cfg(feature = "native-engine-abi")]
#[path = "store/graph_mem_ffi.rs"]
mod store_graph_mem_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/handle.rs"]
mod store_handle;
#[cfg(feature = "native-engine-abi")]
#[path = "store/handle_ffi.rs"]
mod store_handle_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/impact.rs"]
mod store_impact;
#[cfg(feature = "native-engine-abi")]
#[path = "store/impact_ffi.rs"]
mod store_impact_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/node_reads.rs"]
mod store_node_reads;
#[cfg(feature = "native-engine-abi")]
#[path = "store/node_reads_ffi.rs"]
mod store_node_reads_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/nodes.rs"]
mod store_nodes;
#[cfg(feature = "native-engine-abi")]
#[path = "store/nodes_ffi.rs"]
mod store_nodes_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/observed.rs"]
mod store_observed;
#[cfg(feature = "native-engine-abi")]
#[path = "store/observed_ffi.rs"]
mod store_observed_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/outline_ffi.rs"]
mod store_outline_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/param.rs"]
mod store_param;
#[cfg(feature = "native-engine-abi")]
#[path = "store/paths.rs"]
mod store_paths;
#[cfg(feature = "native-engine-abi")]
#[path = "store/paths_ffi.rs"]
mod store_paths_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/pattern.rs"]
mod store_pattern;
#[cfg(feature = "native-engine-abi")]
#[path = "store/pattern_ffi.rs"]
mod store_pattern_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/projects.rs"]
mod store_projects;
#[cfg(feature = "native-engine-abi")]
#[path = "store/projects_ffi.rs"]
mod store_projects_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/publication.rs"]
mod store_publication;
#[cfg(feature = "native-engine-abi")]
#[path = "store/publication_ffi.rs"]
mod store_publication_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/rows.rs"]
mod store_rows;
#[cfg(feature = "native-engine-abi")]
#[path = "store/scalar_ffi.rs"]
mod store_scalar_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/schema.rs"]
mod store_schema;
#[cfg(feature = "native-engine-abi")]
#[path = "store/schema_ffi.rs"]
mod store_schema_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/scope.rs"]
mod store_scope;
#[cfg(feature = "native-engine-abi")]
#[path = "store/scope_ffi.rs"]
mod store_scope_ffi;
#[cfg(feature = "native-engine-abi")]
#[path = "store/statement_cache.rs"]
mod store_statement_cache;
#[cfg(feature = "native-engine-abi")]
#[path = "store/vector.rs"]
mod store_vector;
#[cfg(feature = "native-engine-abi")]
#[path = "store/vector_ffi.rs"]
mod store_vector_ffi;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/changed_definitions.rs"]
mod changed_definitions;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/changed_names.rs"]
mod changed_names;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/closure_coverage.rs"]
mod closure_coverage;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/closure_execute.rs"]
mod closure_execute;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/closure_publish.rs"]
mod closure_publish;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/definition_order.rs"]
mod definition_order;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/delta_derived.rs"]
mod delta_derived;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/delta_derived_ffi.rs"]
mod delta_derived_ffi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/delta_load.rs"]
mod delta_load;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/delta_load_ffi.rs"]
mod delta_load_ffi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/delta_patch.rs"]
mod delta_patch;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/delta_patch_ffi.rs"]
mod delta_patch_ffi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/delta_proxy.rs"]
mod delta_proxy;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/delta_proxy_ffi.rs"]
mod delta_proxy_ffi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/delta_reads.rs"]
mod delta_reads;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/delta_reads_ffi.rs"]
mod delta_reads_ffi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/delta_rows.rs"]
mod delta_rows;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/delta_rows_ffi.rs"]
mod delta_rows_ffi;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/edge_writers.rs"]
mod edge_writers;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/existing_generation.rs"]
mod existing_generation;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/file_access.rs"]
mod file_access;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/file_kinds.rs"]
mod file_kinds;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/file_structure.rs"]
mod file_structure;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/frozen_destination.rs"]
mod frozen_destination;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/frozen_driver.rs"]
mod frozen_driver;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/frozen_inputs.rs"]
mod frozen_inputs;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/full_build_driver.rs"]
mod full_build_driver;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/full_coverage.rs"]
mod full_coverage;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/generation_dump.rs"]
mod generation_dump;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/githistory_driver.rs"]
mod githistory_driver;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/go_value_files.rs"]
mod go_value_files;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/incremental_absence.rs"]
mod incremental_absence;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/incremental_execute.rs"]
mod incremental_execute;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/index_route.rs"]
mod index_route;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/infra_routes.rs"]
mod infra_routes;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/input_digest.rs"]
mod input_digest;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/name_users.rs"]
mod name_users;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/parallel_driver.rs"]
mod parallel_driver;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/path_alias.rs"]
mod path_alias;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/path_names.rs"]
mod path_names;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/project_disk.rs"]
mod project_disk;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/purge_folders.rs"]
mod purge_folders;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/relatedness.rs"]
mod relatedness;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/repair_refusals.rs"]
mod repair_refusals;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/replace_generation.rs"]
mod replace_generation;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/resolver_driver.rs"]
mod resolver_driver;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/sequential_driver.rs"]
mod sequential_driver;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/settings_walk.rs"]
mod settings_walk;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/settled_manifest.rs"]
mod settled_manifest;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/source_publish.rs"]
mod source_publish;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/stage_files.rs"]
mod stage_files;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/stage_publish.rs"]
mod stage_publish;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/stored_defs.rs"]
mod stored_defs;
#[cfg(feature = "native-engine-abi")]
#[path = "pipeline/surface_partition.rs"]
mod surface_partition;
#[cfg(any(feature = "native-engine-abi", test))]
#[path = "pipeline/unresolved_calls.rs"]
mod unresolved_calls;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/python_annotation.rs"]
mod python_annotation;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_builtins.rs"]
mod python_builtins;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_call_output.rs"]
mod python_call_output;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_calls.rs"]
mod python_calls;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_definitions.rs"]
mod python_definitions;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_dispatch.rs"]
mod python_dispatch;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_eval_cache.rs"]
mod python_eval_cache;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_expression.rs"]
mod python_expression;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_fields.rs"]
mod python_fields;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_import_binding.rs"]
mod python_import_binding;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_module_globals.rs"]
mod python_module_globals;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_module_lookup.rs"]
mod python_module_lookup;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_module_scope.rs"]
mod python_module_scope;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/python_mro.rs"]
mod python_mro;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "../internal/cbm/lsp/python_namespace.rs"]
mod python_namespace;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_registry_text.rs"]
mod python_registry_text;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_statements.rs"]
mod python_statements;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/lsp/python_walk.rs"]
mod python_walk;

#[cfg(feature = "native-engine-abi")]
#[path = "../internal/cbm/python_imports.rs"]
mod python_imports;

#[cfg(all(
    feature = "native-engine-abi",
    any(not(test), feature = "c-backend")
))]
#[path = "cli/hook_augment/mod.rs"]
mod hook_augment;

// After the modules with their own types for the MCP server, because rustc
// reports the later of two differing declarations.
#[cfg(feature = "native-engine-abi")]
#[path = "ui/http_server.rs"]
mod ui_http_server;

#[cfg(any(feature = "native-engine-abi", test))]
#[path = "cli/tool_cli/mod.rs"]
mod tool_cli;

#[cfg(feature = "native-engine-abi")]
#[path = "discover/find_git.rs"]
mod find_git;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/compact/mod.rs"]
mod compact;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/architecture_jobs/mod.rs"]
mod architecture_jobs;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/child_process/mod.rs"]
mod child_process;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/server/mod.rs"]
mod mcp_server;

#[cfg(all(test, feature = "c-backend"))]
#[path = "mcp/mcp_test.rs"]
mod mcp_test;
#[cfg(feature = "native-engine-abi")]
#[path = "mcp/protocol/mod.rs"]
mod protocol;

#[cfg(feature = "native-engine-abi")]
#[path = "mcp/projects/mod.rs"]
mod projects;

#[cfg(all(unix, test, feature = "c-backend"))]
#[path = "daemon/daemon_test.rs"]
mod daemon_test;
