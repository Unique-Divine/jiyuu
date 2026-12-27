use super::*;
use crate::store_handle_ffi::cbm_store_get_db;
use crate::{
    store_coverage_ffi::cbm_store_coverage_shadow_project,
    store_fixture::*,
    store_handle_ffi::{cbm_store_close, cbm_store_open_memory},
    store_pattern_ffi::{
        Output, Params, cbm_store_search, cbm_store_search_free,
    },
    store_rows::{Node, Text},
};
use rusqlite::ffi::{SQLITE_OK, sqlite3_exec};
use serde_json::Value;
use std::{mem::size_of_val, ptr::null_mut};
type Store = *mut c_void;
const CBM_STORE_OK: i32 = 0;
const CBM_LAYOUT_OVERVIEW: i32 = 0;
struct Def {
    name: Text,
    file: Text,
}
struct Pin {
    count: i32,
    layout: Text,
    regions: Text,
    scoped: Text,
}
struct Wanted {
    qn: Text,
    out: *mut i64,
}
#[repr(C)]
#[derive(Default)]
struct StoreEdge {
    id: i64,
    project: Text,
    source_id: i64,
    target_id: i64,
    kind: Text,
    properties: Text,
}
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_insert_edge(s: Store, edge: *const StoreEdge) -> i64;
    fn cbm_store_observed_upsert_pair(
        s: Store,
        project: Text,
        caller: Text,
        callee: Text,
        label: Text,
        count: i64,
    ) -> i32;
    fn cbm_mem_class_live_blocks(class: i32) -> usize;
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
    fn cbm_mem_strdup(class: i32, p: Text) -> *mut c_char;
    fn cbm_sha256_hex(data: *const c_void, size: usize, out: *mut c_char);
    fn cbm_atlas_repository_json(store: Store, project: Text) -> *mut c_char;
    fn cbm_atlas_tree_json(
        store: Store,
        project: Text,
        path: Text,
    ) -> *mut c_char;
    fn cbm_atlas_symbol_json(
        store: Store,
        project: Text,
        node_id: i64,
        qualified_name: Text,
        limit: i32,
        offset: i32,
    ) -> *mut c_char;
    fn cbm_atlas_flows_json(store: Store, project: Text) -> *mut c_char;
    fn cbm_atlas_flow_json(
        store: Store,
        project: Text,
        flow_id: i32,
    ) -> *mut c_char;
    fn cbm_atlas_flows_cache_clear();
    fn cbm_atlas_metrics_json(store: Store, project: Text) -> *mut c_char;
    fn cbm_atlas_metrics_cache_clear();
    fn cbm_atlas_file_history_json(
        store: Store,
        project: Text,
        file_path: Text,
    ) -> *mut c_char;
    fn cbm_atlas_who_json(
        store: Store,
        project: Text,
        file_path: Text,
    ) -> *mut c_char;
    fn cbm_atlas_symbol_history_json(
        store: Store,
        project: Text,
        file_path: Text,
        start_line: i64,
        end_line: i64,
    ) -> *mut c_char;
    fn cbm_atlas_why_json(
        store: Store,
        project: Text,
        node_id: i64,
        qualified_name: Text,
        upward: bool,
    ) -> *mut c_char;
    fn cbm_atlas_callsite_guards_json(
        store: Store,
        project: Text,
        file_path: Text,
        line: i32,
    ) -> *mut c_char;
    fn cbm_atlas_handout_html(store: Store, project: Text) -> *mut c_char;
    fn cbm_atlas_blast_json(
        store: Store,
        project: Text,
        files_csv: Text,
    ) -> *mut c_char;
    fn cbm_atlas_bridges_json(store: Store, project: Text) -> *mut c_char;
    fn cbm_atlas_scent_json(
        store: Store,
        project: Text,
        query: Text,
    ) -> *mut c_char;
    fn cbm_atlas_trace_json(
        store: Store,
        project: Text,
        from_id: i64,
        from_qn: Text,
        to_id: i64,
        to_qn: Text,
        mode: Text,
    ) -> *mut c_char;
    fn cbm_atlas_impact_json(
        store: Store,
        project: Text,
        node_id: i64,
        node_qn: Text,
    ) -> *mut c_char;
    fn cbm_atlas_impact_analysis_json(
        store: Store,
        project: Text,
        file: Text,
        node_id: i64,
        node_qn: Text,
    ) -> *mut c_char;
    fn cbm_atlas_impact_analysis_request(
        store: Store,
        project: Text,
        file: Text,
        node_id: i64,
        node_qn: Text,
        refresh: bool,
    ) -> *mut c_char;
    fn cbm_atlas_impact_analysis_shutdown();
    fn cbm_atlas_attach_observed(
        store: Store,
        project: Text,
        json: *mut c_char,
    ) -> *mut c_char;
}
unsafe fn text<'a>(p: Text) -> &'a CStr {
    assert!(!p.is_null());
    // SAFETY: The caller retains the terminated field through comparison.
    unsafe { CStr::from_ptr(p) }
}
unsafe fn document(p: Text) -> Value {
    // SAFETY: The caller keeps this terminated response live during parsing.
    serde_json::from_slice(unsafe { text(p) }.to_bytes()).unwrap()
}
unsafe fn layout_pin_matches(
    what: Text,
    count: i32,
    json: Text,
    expected: Text,
) {
    let mut hex = [0; 65];
    // SAFETY: A SHA-256 hex string and terminator fit in the output buffer.
    unsafe {
        cbm_sha256_hex(
            json.cast(),
            text(json).to_bytes().len(),
            hex.as_mut_ptr(),
        );
        assert_eq!(
            text(hex.as_ptr()),
            text(expected),
            "{:?} of {count} nodes",
            text(what)
        );
    }
}

#[test]
fn layout_empty_graph() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        let r = cbm_layout_compute(
            store,
            c"test-project".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r.is_null());
        assert_eq!((*r).node_count, 0);
        assert_eq!((*r).edge_count, 0);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_single_node() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let node = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"main".as_ptr(),
            qualified_name: c"test::main".as_ptr(),
            file_path: c"main.c".as_ptr(),
            start_line: 1,
            end_line: 10,
            ..Default::default()
        };
        let id = cbm_store_upsert_node(store, &node);
        assert!(id > 0);
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r.is_null());
        assert_eq!((*r).node_count, 1);
        assert_eq!(text((*(*r).nodes.add(0)).name), c"main");
        assert_eq!((*r).total_nodes, 1);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_two_connected() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"foo".as_ptr(),
            qualified_name: c"test::foo".as_ptr(),
            file_path: c"a.c".as_ptr(),
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"bar".as_ptr(),
            qualified_name: c"test::bar".as_ptr(),
            file_path: c"b.c".as_ptr(),
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        let id1 = cbm_store_upsert_node(store, &n1);
        let id2 = cbm_store_upsert_node(store, &n2);
        let edge = StoreEdge {
            project: c"test".as_ptr(),
            source_id: id1,
            target_id: id2,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        cbm_store_insert_edge(store, &edge);
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r.is_null());
        assert_eq!((*r).node_count, 2);
        let dx = (*(*r).nodes.add(0)).x - (*(*r).nodes.add(1)).x;
        let dy = (*(*r).nodes.add(0)).y - (*(*r).nodes.add(1)).y;
        let dz = (*(*r).nodes.add(0)).z - (*(*r).nodes.add(1)).z;
        let dist = (((dx * dx) + (dy * dy)) + (dz * dz)).sqrt();
        assert!(((dist * 100.0) as i64) > 0);
        assert_eq!((*r).edge_count, 1);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_respects_max_nodes() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        for i in 0..20 {
            let mut name = [0; 32];
            let mut qn = [0; 64];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"fn%d".as_ptr(),
                i,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"test::fn%d".as_ptr(),
                i,
            );
            let n = Node {
                project: c"test".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_mut_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: c"a.c".as_ptr(),
                start_line: i,
                end_line: (i + 1),
                ..Default::default()
            };
            cbm_store_upsert_node(store, &n);
        }
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            5,
        );
        assert!(!r.is_null());
        assert!((*r).node_count <= 5);
        assert_eq!((*r).total_nodes, 20);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_clamps_render_cap_from_env() {
    if !layout_child(Some("25")) {
        return;
    }
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());

        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        for i in 0..40 {
            let mut name = [0; 32];
            let mut qn = [0; 64];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"fn%d".as_ptr(),
                i,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"test::fn%d".as_ptr(),
                i,
            );
            let n = Node {
                project: c"test".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_mut_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: c"a.c".as_ptr(),
                start_line: i,
                end_line: (i + 1),
                ..Default::default()
            };
            cbm_store_upsert_node(store, &n);
        }
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            50000,
        );
        assert!(!r.is_null());
        assert!((*r).node_count <= 25);
        assert_eq!((*r).total_nodes, 40);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_honors_budget_above_default() {
    if !layout_child(None) {
        return;
    }
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());

        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let budget_nodes = 5100;
        for i in 0..budget_nodes {
            let mut name = [0; 32];
            let mut qn = [0; 64];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"fn%d".as_ptr(),
                i,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"test::fn%d".as_ptr(),
                i,
            );
            let n = Node {
                project: c"test".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_mut_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: c"a.c".as_ptr(),
                start_line: i,
                end_line: (i + 1),
                ..Default::default()
            };
            cbm_store_upsert_node(store, &n);
        }
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            budget_nodes,
        );
        assert!(!r.is_null());
        assert_eq!((*r).node_count, budget_nodes);
        assert_eq!((*r).total_nodes, budget_nodes);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_deterministic() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"alpha".as_ptr(),
            qualified_name: c"test::alpha".as_ptr(),
            file_path: c"a.c".as_ptr(),
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"beta".as_ptr(),
            qualified_name: c"test::beta".as_ptr(),
            file_path: c"b.c".as_ptr(),
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        cbm_store_upsert_node(store, &n1);
        cbm_store_upsert_node(store, &n2);
        let r1 = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        let r2 = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r1.is_null());
        assert!(!r2.is_null());
        assert_eq!((*r1).node_count, (*r2).node_count);
        for i in 0..(*r1).node_count {
            assert!(
                ((*(*r1).nodes.add(i as usize)).x
                    - ((*(*r2).nodes.add(i as usize)).x))
                    .abs()
                    <= 0.001
            );
            assert!(
                ((*(*r1).nodes.add(i as usize)).y
                    - ((*(*r2).nodes.add(i as usize)).y))
                    .abs()
                    <= 0.001
            );
            assert!(
                ((*(*r1).nodes.add(i as usize)).z
                    - ((*(*r2).nodes.add(i as usize)).z))
                    .abs()
                    <= 0.001
            );
        }
        cbm_layout_free(r1);
        cbm_layout_free(r2);
        cbm_store_close(store);
    }
}
#[test]
fn layout_to_json() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"hello".as_ptr(),
            qualified_name: c"test::hello".as_ptr(),
            file_path: c"a.c".as_ptr(),
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        cbm_store_upsert_node(store, &n);
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r.is_null());
        let json = cbm_layout_to_json(r);
        assert!(!json.is_null());
        assert!(!libc::strstr(json, c"\"nodes\"".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\"edges\"".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\"total_nodes\"".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\"hello\"".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\"Function\"".as_ptr()).is_null());
        cbm_layout_free_json(json);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_json_memory_core_ownership() {
    if !layout_child(None) {
        return;
    }
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        cbm_store_upsert_project(store, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"hello".as_ptr(),
            qualified_name: c"test::hello".as_ptr(),
            file_path: c"a.c".as_ptr(),
            start_line: 1,
            end_line: 5,
            ..Default::default()
        };
        cbm_store_upsert_node(store, &n);
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r.is_null());
        let bytes = cbm_mem_class_live_bytes(CBM_MEM_CLASS_OTHER);
        let blocks = cbm_mem_class_live_blocks(CBM_MEM_CLASS_OTHER);
        let json = cbm_layout_to_json(r);
        assert!(!json.is_null());
        assert!(!libc::strstr(json, c"\"hello\"".as_ptr()).is_null());
        assert_eq!(cbm_mem_class_live_blocks(CBM_MEM_CLASS_OTHER), (blocks + 1));
        assert!(
            (cbm_mem_class_live_bytes(CBM_MEM_CLASS_OTHER)
                >= ((bytes + text(json).to_bytes().len()) + 1))
        );
        cbm_layout_free_json(json);
        assert_eq!(cbm_mem_class_live_bytes(CBM_MEM_CLASS_OTHER), bytes);
        assert_eq!(cbm_mem_class_live_blocks(CBM_MEM_CLASS_OTHER), blocks);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_json_invalid_utf8_roundtrip() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        assert!(cbm_layout_to_json(null_mut()).is_null());
        let empty = std::mem::zeroed::<ResultAbi>();
        let mut json = cbm_layout_to_json(&empty);
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["nodes"].as_array().unwrap().len(), 0);
        assert_eq!(root["edges"].as_array().unwrap().len(), 0);
        assert_eq!(root["total_nodes"].as_i64().unwrap(), 0);
        cbm_layout_free_json(json);
        let nodes = [
            NodeAbi {
                id: 11,
                x: 1.5,
                y: -2.0,
                z: 3.25,
                label: c"Section\x80".as_ptr(),
                name: c"Head\xC3".as_ptr(),
                qualified_name: c"doc.md::H\xE4\xB8".as_ptr(),
                file_path: c"docs/\xFFreadme.md".as_ptr(),
                start_line: 4,
                end_line: 9,
                size: 2.5,
                color: 0x336699,
                in_calls: 1,
                out_calls: 2,
                status: c"structural".as_ptr(),
            },
            NodeAbi {
                id: 12,
                label: c"Section".as_ptr(),
                name: c"q\"\x80".as_ptr(),
                qualified_name: c"bs\\\xFF".as_ptr(),
                file_path: c"nl\n\xC2".as_ptr(),
                size: 1.0,
                ..std::mem::zeroed()
            },
            NodeAbi {
                id: 13,
                label: c"Section".as_ptr(),
                name: c"caf\xC3\xA9".as_ptr(),
                qualified_name: c"\xE7\xAB\xA0\xE8\x8A\x82".as_ptr(),
                file_path: c"docs/\xF0\x9F\x98\x80.md".as_ptr(),
                size: 1.0,
                status: c"structural".as_ptr(),
                ..std::mem::zeroed()
            },
            NodeAbi {
                id: 14,
                x: f32::NAN,
                y: f32::INFINITY,
                z: -f32::INFINITY,
                size: f32::NAN,
                ..std::mem::zeroed()
            },
        ];
        let edges = [
            EdgeAbi {
                source: 11,
                target: 12,
                kind: c"MENTIONS\x80".as_ptr(),
            },
            EdgeAbi {
                source: 12,
                target: 13,
                kind: null_mut(),
            },
        ];
        let layout = ResultAbi {
            nodes: nodes.as_ptr(),
            node_count: 4,
            edges: edges.as_ptr(),
            edge_count: 2,
            total_nodes: 4,
        };
        json = cbm_layout_to_json(&layout);
        assert!(!json.is_null());
        let doc = document(json);
        assert!(text(json).to_bytes().is_ascii());
        assert!(!libc::strstr(json, c"\"Section\"".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\\u00E9".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\\u7AE0\\u8282".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\\uD83D\\uDE00".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\\uFFFD".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"q\\\"\\uFFFD".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"bs\\\\\\uFFFD".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"nl\\n\\uFFFD".as_ptr()).is_null());
        let root = &doc;
        let nodes_json = &root["nodes"];
        let edges_json = &root["edges"];
        assert_eq!(nodes_json.as_array().unwrap().len(), 4);
        assert_eq!(edges_json.as_array().unwrap().len(), 2);
        assert_eq!(root["total_nodes"].as_i64().unwrap(), 4);
        let n0 = &nodes_json[0];
        assert_eq!(n0["id"].as_i64().unwrap(), 11);
        assert_eq!(n0["label"].as_str().unwrap(), "Section�");
        assert_eq!(n0["name"].as_str().unwrap(), "Head�");
        assert_eq!(n0["qualified_name"].as_str().unwrap(), "doc.md::H��");
        assert_eq!(n0["file_path"].as_str().unwrap(), "docs/�readme.md");
        assert_eq!(n0["status"].as_str().unwrap(), "structural");
        assert_eq!(n0["start_line"].as_i64().unwrap(), 4);
        assert_eq!(n0["end_line"].as_i64().unwrap(), 9);
        assert_eq!(n0["in_calls"].as_i64().unwrap(), 1);
        assert_eq!(n0["out_calls"].as_i64().unwrap(), 2);
        assert!((n0["x"].as_f64().unwrap() - (1.5)).abs() <= 1e-6);
        assert!((n0["y"].as_f64().unwrap() - (-2.0)).abs() <= 1e-6);
        assert!((n0["z"].as_f64().unwrap() - (3.25)).abs() <= 1e-6);
        assert!((n0["size"].as_f64().unwrap() - (2.5)).abs() <= 1e-6);
        let n1 = &nodes_json[1];
        assert_eq!(n1["id"].as_i64().unwrap(), 12);
        assert_eq!(n1["label"].as_str().unwrap(), "Section");
        assert_eq!(n1["name"].as_str().unwrap(), "q\"�");
        assert_eq!(n1["qualified_name"].as_str().unwrap(), "bs\\�");
        assert_eq!(n1["file_path"].as_str().unwrap(), "nl\n�");
        assert!(n1.get("status").is_none());
        let n2 = &nodes_json[2];
        assert_eq!(n2["id"].as_i64().unwrap(), 13);
        assert_eq!(n2["label"].as_str().unwrap(), "Section");
        assert_eq!(n2["name"].as_str().unwrap(), "café");
        assert_eq!(n2["qualified_name"].as_str().unwrap(), "章节");
        assert_eq!(n2["file_path"].as_str().unwrap(), "docs/😀.md");
        let n3 = &nodes_json[3];
        assert_eq!(n3["id"].as_i64().unwrap(), 14);
        assert!(n3.get("label").is_none());
        assert!(n3.get("name").is_none());
        assert!(n3.get("qualified_name").is_none());
        assert!(n3.get("file_path").is_none());
        assert!(n3.get("status").is_none());
        assert!(n3.get("start_line").is_none());
        assert!((n3["x"].as_f64().unwrap() - (0.0)).abs() <= 1e-6);
        assert!((n3["y"].as_f64().unwrap() - (0.0)).abs() <= 1e-6);
        assert!((n3["z"].as_f64().unwrap() - (0.0)).abs() <= 1e-6);
        assert!((n3["size"].as_f64().unwrap() - (1.0)).abs() <= 1e-6);
        let e0 = &edges_json[0];
        assert_eq!(e0["source"].as_i64().unwrap(), 11);
        assert_eq!(e0["target"].as_i64().unwrap(), 12);
        assert_eq!(e0["type"].as_str().unwrap(), "MENTIONS�");
        let e1 = &edges_json[1];
        assert_eq!(e1["source"].as_i64().unwrap(), 12);
        assert_eq!(e1["target"].as_i64().unwrap(), 13);
        assert!(e1.get("type").is_none());
        cbm_layout_free_json(json);
    }
}
#[test]
fn layout_null_inputs() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let mut r = cbm_layout_compute(
            null_mut(),
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(r.is_null());
        let store = cbm_store_open_memory();
        r = cbm_layout_compute(
            store,
            null_mut(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(r.is_null());
        cbm_layout_free(null_mut());
        let json = cbm_layout_to_json(null_mut());
        assert!(json.is_null());
        cbm_store_close(store);
    }
}
unsafe fn find_layout_node(
    r: *const ResultAbi,
    name: *const c_char,
) -> *const NodeAbi {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        for i in 0..(*r).node_count {
            if !(*(*r).nodes.add(i as usize)).name.is_null()
                && (libc::strcmp((*(*r).nodes.add(i as usize)).name, name) == 0)
            {
                return (*r).nodes.add(i as usize);
            }
        }
        null_mut()
    }
}
#[test]
fn layout_dead_code_classification() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        assert!(!store.is_null());
        assert_eq!(
            cbm_store_upsert_project(store, c"dc".as_ptr(), c"/tmp/dc".as_ptr()),
            CBM_STORE_OK
        );
        let dead = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"deadfn".as_ptr(),
            qualified_name: c"dc::deadfn".as_ptr(),
            file_path: c"src/a.c".as_ptr(),
            properties: c"{\"is_entry_point\":false,\"is_test\":false,\"is_exported\":false}".as_ptr(),
            ..Default::default()
        };
        let entry = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"entryfn".as_ptr(),
            qualified_name: c"dc::entryfn".as_ptr(),
            file_path: c"src/b.c".as_ptr(),
            properties: c"{\"is_entry_point\":true}".as_ptr(),
            ..Default::default()
        };
        let tst = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"testfn".as_ptr(),
            qualified_name: c"dc::testfn".as_ptr(),
            file_path: c"src/c.c".as_ptr(),
            properties: c"{\"is_test\":true}".as_ptr(),
            ..Default::default()
        };
        let tstpath = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"bypathfn".as_ptr(),
            qualified_name: c"dc::bypathfn".as_ptr(),
            file_path: c"tests/mod_helpers.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let exp = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"exportedfn".as_ptr(),
            qualified_name: c"dc::exportedfn".as_ptr(),
            file_path: c"src/d.c".as_ptr(),
            properties: c"{\"is_exported\":true}".as_ptr(),
            ..Default::default()
        };
        let framework = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"frameworkfn".as_ptr(),
            qualified_name: c"dc::frameworkfn".as_ptr(),
            file_path: c"src/routes.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let route = Node {
            project: c"dc".as_ptr(),
            label: c"Route".as_ptr(),
            name: c"GET /framework".as_ptr(),
            qualified_name: c"dc::route".as_ptr(),
            file_path: c"src/routes.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let unrelated = Node {
            project: c"dc".as_ptr(),
            label: c"Class".as_ptr(),
            name: c"UnrelatedTarget".as_ptr(),
            qualified_name: c"dc::unrelated".as_ptr(),
            file_path: c"src/routes.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let nonroute = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"nonroutefn".as_ptr(),
            qualified_name: c"dc::nonroutefn".as_ptr(),
            file_path: c"src/routes.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let single = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"calledonce".as_ptr(),
            qualified_name: c"dc::calledonce".as_ptr(),
            file_path: c"src/e.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let norm = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"callednormal".as_ptr(),
            qualified_name: c"dc::callednormal".as_ptr(),
            file_path: c"src/f.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let caller = Node {
            project: c"dc".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"caller".as_ptr(),
            qualified_name: c"dc::caller".as_ptr(),
            file_path: c"src/g.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let cls = Node {
            project: c"dc".as_ptr(),
            label: c"Class".as_ptr(),
            name: c"SomeClass".as_ptr(),
            qualified_name: c"dc::SomeClass".as_ptr(),
            file_path: c"src/h.c".as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let id_dead = cbm_store_upsert_node(store, &dead);
        cbm_store_upsert_node(store, &entry);
        cbm_store_upsert_node(store, &tst);
        cbm_store_upsert_node(store, &tstpath);
        cbm_store_upsert_node(store, &exp);
        let id_framework = cbm_store_upsert_node(store, &framework);
        let id_route = cbm_store_upsert_node(store, &route);
        let id_unrelated = cbm_store_upsert_node(store, &unrelated);
        let id_nonroute = cbm_store_upsert_node(store, &nonroute);
        assert!(id_framework > 0);
        assert!(id_route > 0);
        assert!(id_unrelated > 0);
        assert!(id_nonroute > 0);
        let id_single = cbm_store_upsert_node(store, &single);
        let id_norm = cbm_store_upsert_node(store, &norm);
        let id_caller = cbm_store_upsert_node(store, &caller);
        cbm_store_upsert_node(store, &cls);
        assert!(id_dead > 0);
        let e1 = StoreEdge {
            project: c"dc".as_ptr(),
            source_id: id_caller,
            target_id: id_single,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        let e2 = StoreEdge {
            project: c"dc".as_ptr(),
            source_id: id_caller,
            target_id: id_norm,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        let e3 = StoreEdge {
            project: c"dc".as_ptr(),
            source_id: id_dead,
            target_id: id_norm,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        let framework_route = StoreEdge {
            project: c"dc".as_ptr(),
            source_id: id_framework,
            target_id: id_route,
            kind: c"HANDLES".as_ptr(),
            ..Default::default()
        };
        let framework_unrelated = StoreEdge {
            project: c"dc".as_ptr(),
            source_id: id_nonroute,
            target_id: id_unrelated,
            kind: c"HANDLES".as_ptr(),
            ..Default::default()
        };
        cbm_store_insert_edge(store, &e1);
        cbm_store_insert_edge(store, &e2);
        cbm_store_insert_edge(store, &e3);
        assert!(cbm_store_insert_edge(store, &framework_route) > 0);
        assert!(cbm_store_insert_edge(store, &framework_unrelated) > 0);
        let r = cbm_layout_compute(
            store,
            c"dc".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        assert!(!r.is_null());
        let mut ln;
        ln = find_layout_node(r, c"deadfn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"dead");
        assert_eq!((*ln).in_calls, 0);
        ln = find_layout_node(r, c"entryfn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"entry");
        ln = find_layout_node(r, c"testfn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"test");
        ln = find_layout_node(r, c"bypathfn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"test");
        ln = find_layout_node(r, c"exportedfn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"exported");
        ln = find_layout_node(r, c"frameworkfn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"entry");
        ln = find_layout_node(r, c"nonroutefn".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"dead");
        ln = find_layout_node(r, c"GET /framework".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"structural");
        ln = find_layout_node(r, c"calledonce".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"single");
        assert_eq!((*ln).in_calls, 1);
        ln = find_layout_node(r, c"callednormal".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"normal");
        assert_eq!((*ln).in_calls, 2);
        ln = find_layout_node(r, c"SomeClass".as_ptr());
        assert!(!ln.is_null());
        assert_eq!(text((*ln).status), c"structural");
        let json = cbm_layout_to_json(r);
        assert!(!json.is_null());
        assert!(!libc::strstr(json, c"\"status\":\"dead\"".as_ptr()).is_null());
        assert!(!libc::strstr(json, c"\"in_calls\":2".as_ptr()).is_null());
        cbm_layout_free_json(json);
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
#[test]
fn layout_coincident_nodes_bounded() {
    if !layout_child(None) {
        return;
    }
    #[cfg(unix)]
    // SAFETY: This child runs only this test and its five-second watchdog.
    unsafe {
        libc::alarm(5);
    }
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        if store.is_null() {
            panic!("octree guard failed at step 2");
        }
        if cbm_store_upsert_project(
            store,
            c"test".as_ptr(),
            c"/tmp/test".as_ptr(),
        ) != CBM_STORE_OK
        {
            panic!("octree guard failed at step 2");
        }
        let cqn = [
            c"test::octree_c5988474".as_ptr(),
            c"test::octree_c11394919".as_ptr(),
            c"test::octree_c33141700".as_ptr(),
        ];
        for i in 0..3 {
            let mut name = [0; 32];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"co%d".as_ptr(),
                i,
            );
            let n = Node {
                project: c"test".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_mut_ptr(),
                qualified_name: cqn[i as usize],
                file_path: c"pkg/sub/mod/a.c".as_ptr(),
                start_line: (i + 1),
                end_line: (i + 2),
                ..Default::default()
            };
            if cbm_store_upsert_node(store, &n) <= 0 {
                panic!("octree guard failed at step 2");
            }
        }
        for i in 0..3 {
            let mut name = [0; 32];
            let mut qn = [0; 64];
            let mut fp = [0; 32];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"fn%d".as_ptr(),
                i,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"test::spread_fn%d".as_ptr(),
                i,
            );
            libc::snprintf(
                fp.as_mut_ptr(),
                size_of_val(&fp),
                c"dir%d/f%d.c".as_ptr(),
                i,
                i,
            );
            let n = Node {
                project: c"test".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_mut_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: fp.as_mut_ptr(),
                start_line: 1,
                end_line: 2,
                ..Default::default()
            };
            if cbm_store_upsert_node(store, &n) <= 0 {
                panic!("octree guard failed at step 2");
            }
        }
        let r = cbm_layout_compute(
            store,
            c"test".as_ptr(),
            CBM_LAYOUT_OVERVIEW,
            null_mut(),
            0,
            100,
        );
        if r.is_null() {
            panic!("octree guard failed at step 3");
        }
        if (*r).node_count != 6 {
            panic!("octree guard failed at step 4");
        }
        let mut ci = [0; 3];
        let mut nc = 0;
        for i in 0..(*r).node_count {
            if !(*(*r).nodes.add(i as usize)).qualified_name.is_null()
                && (libc::strncmp(
                    (*(*r).nodes.add(i as usize)).qualified_name,
                    c"test::octree_c".as_ptr(),
                    14,
                ) == 0)
                && nc < 3
            {
                ci[nc as usize] = i;
                nc += 1;
            }
        }
        if nc != 3 {
            panic!("octree guard failed at step 4");
        }
        for k in 1..3 {
            if (((*(*r).nodes.add((ci[k as usize]) as usize)).x
                != (*(*r).nodes.add((ci[0]) as usize)).x)
                || ((*(*r).nodes.add((ci[k as usize]) as usize)).y
                    != (*(*r).nodes.add((ci[0]) as usize)).y))
                || ((*(*r).nodes.add((ci[k as usize]) as usize)).z
                    != (*(*r).nodes.add((ci[0]) as usize)).z)
            {
                panic!("octree guard failed at step 5");
            }
        }
        for i in 0..(*r).node_count {
            if (!(*(*r).nodes.add(i as usize)).x.is_finite()
                || !(*(*r).nodes.add(i as usize)).y.is_finite())
                || !(*(*r).nodes.add(i as usize)).z.is_finite()
            {
                panic!("octree guard failed at step 6");
            }
        }
        cbm_layout_free(r);
        cbm_store_close(store);
    }
}
unsafe fn layout_pin_fixture(count: i32) -> *mut c_void {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let labels = [
            c"Function".as_ptr(),
            c"Method".as_ptr(),
            c"Function".as_ptr(),
            c"Class".as_ptr(),
            c"File".as_ptr(),
            c"Function".as_ptr(),
            c"Module".as_ptr(),
            c"Route".as_ptr(),
            c"Struct".as_ptr(),
            c"Folder".as_ptr(),
            c"Function".as_ptr(),
            c"Package".as_ptr(),
            c"Method".as_ptr(),
            c"Interface".as_ptr(),
            c"Section".as_ptr(),
            c"Project".as_ptr(),
        ];
        let types = [
            c"CALLS".as_ptr(),
            c"CALLS".as_ptr(),
            c"CALLS".as_ptr(),
            c"IMPORTS".as_ptr(),
            c"USAGE".as_ptr(),
            c"CALLS".as_ptr(),
            c"CALL_REFERENCE".as_ptr(),
            c"DEFINES".as_ptr(),
        ];
        let props = [
            c"{}".as_ptr(),
            c"{\"is_entry_point\":true}".as_ptr(),
            c"{\"is_exported\":1}".as_ptr(),
            c"{\"is_test\":\"true\"}".as_ptr(),
            c"{\"route_path\":\"/x\"}".as_ptr(),
            c"{\"is_exported\":\"0\",\"is_test\":0.0}".as_ptr(),
            c"{\"is_entry_point\":\"false\"}".as_ptr(),
        ];
        let store = cbm_store_open_memory();
        let mut ids = vec![0i64; count as usize];
        if (store.is_null())
            || (cbm_store_upsert_project(
                store,
                c"pin".as_ptr(),
                c"/tmp/pin".as_ptr(),
            ) != CBM_STORE_OK)
        {
            return null_mut();
        }
        let mut seed = 7u32;
        for i in 0..count {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let group = i / 24;
            let mut name = [0; 64];
            let mut qn = [0; 96];
            let mut path = [0; 128];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                if (i % 11) != 0 {
                    c"sym_%d".as_ptr()
                } else {
                    c"caf\xC3\xA9\t\"%d\"".as_ptr()
                },
                i,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"pin.g%d.sym_%d".as_ptr(),
                group,
                i,
            );
            match (seed >> 16) % 6 {
                0 => {
                    libc::snprintf(
                        path.as_mut_ptr(),
                        size_of_val(&path),
                        c"top%d.c".as_ptr(),
                        i % 5,
                    );
                }
                1 => {
                    libc::snprintf(
                        path.as_mut_ptr(),
                        size_of_val(&path),
                        c"tests/g%d/case%d.c".as_ptr(),
                        group,
                        i % 4,
                    );
                }
                _ => {
                    libc::snprintf(
                        path.as_mut_ptr(),
                        size_of_val(&path),
                        c"src/g%d/deep/er/f%d.c".as_ptr(),
                        group,
                        i % 7,
                    );
                }
            }
            let node = Node {
                project: c"pin".as_ptr(),
                label: labels[((seed >> 18) % 16) as usize],
                name: name.as_mut_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: path.as_mut_ptr(),
                start_line: (i % 9),
                end_line: if (i % 9) != 0 { (i % 9) + 12 } else { 0 },
                properties: props[((seed >> 21) % 7) as usize],
                ..Default::default()
            };
            ids[i as usize] = cbm_store_upsert_node(store, &node);
            if ids[i as usize] <= 0 {
                return null_mut();
            }
        }
        for i in 0..(count * 3) {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let from = ((seed >> 8) % (count as u32)) as i32;
            let to = if (seed >> 28) != 0 {
                ((from / 24) * 24) + (((seed >> 4) % 24) as i32)
            } else {
                ((seed >> 12) % (count as u32)) as i32
            };
            let edge = StoreEdge {
                project: c"pin".as_ptr(),
                source_id: ids[from as usize],
                target_id: ids[(if to < count { to } else { from }) as usize],
                kind: if (i % 17) != 0 {
                    types[((seed >> 25) % 8) as usize]
                } else {
                    c"HANDLES".as_ptr()
                },
                ..Default::default()
            };
            if cbm_store_insert_edge(store, &edge) <= 0 {
                return null_mut();
            }
        }
        store
    }
}
#[test]
fn layout_output_bytes_are_pinned() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let pins = [
            Pin {
                count: 12,
                layout: c"b0f0b07103dcd5b4036d2339c072c212a6f902dde44f6f9fb2810b4c2af3ba4f".as_ptr(),
                regions: c"3b09270a2c97fb0a85eb76128dd9d957c5beb5f34700d52eb6d7971cd8f1f25a".as_ptr(),
                scoped: c"de27b342af66d2fa13ef3e42d897e986ae4f21af41746702bd12d1e12ebb7aa8".as_ptr(),
            },
            Pin {
                count: 300,
                layout: c"43f0e0f267168cbe11a575ddddc4ef68f25b6079e1e4e2fb1b3bdbedb14f4f04".as_ptr(),
                regions: c"a395eeee25c45dc6ba0ebe3adde18188346809a398c7b5c8ea3f606debdd4aec".as_ptr(),
                scoped: c"fdcedb01212a35305f3867b7911b34d061780ae9361f1d52c21b38655d6a7a1c".as_ptr(),
            },
            Pin {
                count: 2500,
                layout: c"6e7bd1d1bef5be81b296e5b1cc6d376e6d8873b1012a1eb00892b80d2e77755c".as_ptr(),
                regions: c"abee3647d1b2ba3bcb18bf7a2d03c5141b656253fbe8b3d56acaa8fe7c092f02".as_ptr(),
                scoped: c"df3559c2de7c59aa7d11da4de63e0097fc0b55280d97cc24dcb54538e41d21c0".as_ptr(),
            },
        ];
        for pin in pins {
            let count = pin.count;
            let store = layout_pin_fixture(count);
            assert!(!store.is_null());
            let mut layout = cbm_layout_compute(
                store,
                c"pin".as_ptr(),
                CBM_LAYOUT_OVERVIEW,
                null_mut(),
                0,
                count - 2,
            );
            assert!(!layout.is_null());
            let mut json = cbm_layout_to_json(layout);
            layout_pin_matches(c"layout".as_ptr(), count, json, pin.layout);
            cbm_layout_free_json(json);
            cbm_layout_free(layout);
            cbm_layout_regions_cache_clear();
            json = cbm_layout_regions_json(store, c"pin".as_ptr());
            layout_pin_matches(c"regions".as_ptr(), count, json, pin.regions);
            cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
            layout = cbm_layout_compute_region(store, c"pin".as_ptr(), 0, 40);
            assert!(!layout.is_null());
            json = cbm_layout_to_json(layout);
            layout_pin_matches(c"region 0".as_ptr(), count, json, pin.scoped);
            cbm_layout_free_json(json);
            cbm_layout_free(layout);
            cbm_store_close(store);
        }
        cbm_layout_regions_cache_clear();
    }
}
unsafe fn regions_fixture() -> *mut c_void {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = cbm_store_open_memory();
        if store.is_null() {
            return null_mut();
        }
        cbm_store_upsert_project(
            store,
            c"regions-test".as_ptr(),
            c"/tmp/regions-test".as_ptr(),
        );
        let defs = [
            Def {
                name: c"alpha_one".as_ptr(),
                file: c"src/alpha/a1.c".as_ptr(),
            },
            Def {
                name: c"alpha_two".as_ptr(),
                file: c"src/alpha/a1.c".as_ptr(),
            },
            Def {
                name: c"alpha_three".as_ptr(),
                file: c"src/alpha/a2.c".as_ptr(),
            },
            Def {
                name: c"beta_one".as_ptr(),
                file: c"src/beta/b1.c".as_ptr(),
            },
            Def {
                name: c"beta_two".as_ptr(),
                file: c"src/beta/b1.c".as_ptr(),
            },
            Def {
                name: c"beta_three".as_ptr(),
                file: c"src/beta/b2.c".as_ptr(),
            },
        ];
        let mut ids = [0i64; 6];
        for i in 0..6 {
            let mut node = Node {
                project: c"regions-test".as_ptr(),
                label: c"Function".as_ptr(),
                ..Default::default()
            };
            node.name = defs[i as usize].name;
            let mut qn = [0; 128];
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"regions-test::%s".as_ptr(),
                defs[i as usize].name,
            );
            node.qualified_name = qn.as_mut_ptr();
            node.file_path = defs[i as usize].file;
            node.start_line = 1;
            node.end_line = 5;
            ids[i as usize] = cbm_store_upsert_node(store, &node);
        }
        let pairs = [
            [0, 1],
            [1, 2],
            [2, 0],
            [0, 2],
            [3, 4],
            [4, 5],
            [5, 3],
            [3, 5],
            [0, 3],
        ];
        for e in 0..pairs.len() {
            let mut edge: StoreEdge = std::mem::zeroed();
            edge.project = c"regions-test".as_ptr();
            edge.source_id = ids[(pairs[e][0]) as usize];
            edge.target_id = ids[(pairs[e][1]) as usize];
            edge.kind = c"CALLS".as_ptr();
            cbm_store_insert_edge(store, &edge);
        }
        store
    }
}
#[test]
fn layout_regions_two_communities() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let store = regions_fixture();
        assert!(!store.is_null());
        let json = cbm_layout_regions_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["level"].as_str().unwrap(), "regions");
        assert_eq!(root["method"].as_str().unwrap(), "leiden+folders");
        assert_eq!(root["total_nodes"].as_i64().unwrap(), 6);
        let regions = &root["regions"];
        assert_eq!(regions.as_array().unwrap().len(), 2);
        let mut saw_alpha = false;
        let mut saw_beta = false;
        for rv in regions.as_array().unwrap() {
            let name = rv["name"].as_str().unwrap();
            assert_eq!(rv["files"].as_i64().unwrap(), 2);
            assert_eq!(rv["members"].as_i64().unwrap(), 3);
            assert!(!rv["why"].is_null());
            assert!(!rv["x"].is_null());
            let tops = &rv["top_nodes"];
            assert!(!tops.as_array().unwrap().is_empty());
            if name == "src/alpha" {
                saw_alpha = true;
            }
            if name == "src/beta" {
                saw_beta = true;
            }
        }
        assert!(saw_alpha);
        assert!(saw_beta);
        let edges = &root["edges"];
        assert_eq!(edges.as_array().unwrap().len(), 1);
        let edge = &edges[0];
        assert_eq!(edge["weight"].as_i64().unwrap(), 1);
        cbm_layout_regions_cache_clear();
        let json2 = cbm_layout_regions_json(store, c"regions-test".as_ptr());
        assert!(!json2.is_null());
        assert_eq!(text(json), text(json2));
        cbm_free(CBM_MEM_CLASS_OTHER, json2.cast());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn layout_regions_scope_restricts_nodes() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let store = regions_fixture();
        assert!(!store.is_null());
        let json = cbm_layout_regions_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let mut alpha_id = -1;
        let regions = &doc["regions"];
        for rv in regions.as_array().unwrap() {
            let name = rv["name"].as_str().unwrap();
            if name == "src/alpha" {
                alpha_id = rv["id"].as_i64().unwrap();
            }
        }
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        assert!(alpha_id > -1);
        let r = cbm_layout_compute_region(
            store,
            c"regions-test".as_ptr(),
            i32::try_from(alpha_id).unwrap(),
            100,
        );
        assert!(!r.is_null());
        assert_eq!((*r).node_count, 3);
        assert_eq!((*r).total_nodes, 3);
        for i in 0..(*r).node_count {
            assert!(
                !libc::strstr(
                    (*(*r).nodes.add(i as usize)).file_path,
                    c"src/alpha/".as_ptr()
                )
                .is_null()
            );
        }
        for e in 0..(*r).edge_count {
            for i in 0..(*r).node_count {
                if (*(*r).edges.add(e as usize)).target
                    == (*(*r).nodes.add(i as usize)).id
                {
                    assert!(
                        !libc::strstr(
                            (*(*r).nodes.add(i as usize)).file_path,
                            c"src/alpha/".as_ptr()
                        )
                        .is_null()
                    );
                }
            }
        }
        cbm_layout_free(r);
        assert!(
            cbm_layout_compute_region(store, c"regions-test".as_ptr(), 99, 100)
                .is_null()
        );
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
unsafe fn atlas_fixture(alpha_one_id_out: *mut i64) -> *mut c_void {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = regions_fixture();
        if store.is_null() {
            return null_mut();
        }
        let mut ids = [-1, -1, -1];
        let qns = [
            c"regions-test::alpha_one".as_ptr(),
            c"regions-test::alpha_two".as_ptr(),
            c"regions-test::beta_two".as_ptr(),
        ];
        for i in 0..3 {
            let mut params: Params = std::mem::zeroed();
            params.project = c"regions-test".as_ptr();
            params.qn = qns[i as usize];
            params.limit = 1;
            params.min = -1;
            params.max = -1;
            let mut out: Output = std::mem::zeroed();
            if (cbm_store_search(store, &params, &mut out) == CBM_STORE_OK)
                && (out.count == 1)
            {
                ids[i as usize] = {
                    assert!(!out.rows.is_null());
                    (*out.rows).node.id
                };
            }
            cbm_store_search_free(&mut out);
        }
        if ((ids[0] < 0) || (ids[1] < 0)) || (ids[2] < 0) {
            cbm_store_close(store);
            return null_mut();
        }
        let mut node = Node {
            project: c"regions-test".as_ptr(),
            label: c"Function".as_ptr(),
            ..Default::default()
        };
        node.name = c"alpha_one".as_ptr();
        node.qualified_name = c"regions-test::alpha_one".as_ptr();
        node.file_path = c"src/alpha/a1.c".as_ptr();
        node.start_line = 1;
        node.end_line = 5;
        node.properties =
            c"{\"docstring\":\"Entry of alpha.\",\"is_entry_point\":true}"
                .as_ptr();
        let alpha_one_new = cbm_store_upsert_node(store, &node);
        if alpha_one_new > 0 {
            ids[0] = alpha_one_new;
        }
        if !alpha_one_id_out.is_null() {
            *alpha_one_id_out = ids[0];
        }
        node = std::mem::zeroed();
        node.project = c"regions-test".as_ptr();
        node.label = c"Function".as_ptr();
        node.name = c"test_alpha_one".as_ptr();
        node.qualified_name = c"regions-test::test_alpha_one".as_ptr();
        node.file_path = c"tests/test_alpha.c".as_ptr();
        node.start_line = 1;
        node.end_line = 9;
        let test_id = cbm_store_upsert_node(store, &node);
        let mut file_ids = [0; 2];
        let files = [c"src/alpha/a1.c".as_ptr(), c"src/beta/b1.c".as_ptr()];
        for i in 0..2 {
            node = std::mem::zeroed();
            node.project = c"regions-test".as_ptr();
            node.label = c"File".as_ptr();
            node.name = files[i as usize];
            let mut qn = [0; 128];
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"regions-test::file::%d".as_ptr(),
                i,
            );
            node.qualified_name = qn.as_mut_ptr();
            node.file_path = files[i as usize];
            file_ids[i as usize] = cbm_store_upsert_node(store, &node);
        }
        let mut edge: StoreEdge = std::mem::zeroed();
        edge.project = c"regions-test".as_ptr();
        edge.source_id = test_id;
        edge.target_id = ids[0];
        edge.kind = c"TESTS".as_ptr();
        cbm_store_insert_edge(store, &edge);
        edge = std::mem::zeroed();
        edge.project = c"regions-test".as_ptr();
        edge.source_id = ids[1];
        edge.target_id = ids[2];
        edge.kind = c"SIMILAR_TO".as_ptr();
        edge.properties = c"{\"score\":0.91}".as_ptr();
        cbm_store_insert_edge(store, &edge);
        edge = std::mem::zeroed();
        edge.project = c"regions-test".as_ptr();
        edge.source_id = ids[1];
        edge.target_id = ids[2];
        edge.kind = c"DATA_FLOWS".as_ptr();
        edge.properties = c"{\"args\":\"payload->config\"}".as_ptr();
        cbm_store_insert_edge(store, &edge);
        edge = std::mem::zeroed();
        edge.project = c"regions-test".as_ptr();
        edge.source_id = file_ids[0];
        edge.target_id = file_ids[1];
        edge.kind = c"FILE_CHANGES_WITH".as_ptr();
        edge.properties = c"{\"coupling_score\":0.66}".as_ptr();
        cbm_store_insert_edge(store, &edge);
        let mut shadow = [0; 512];
        cbm_store_coverage_shadow_project(
            shadow.as_mut_ptr(),
            size_of_val(&shadow),
            c"regions-test".as_ptr(),
        );
        cbm_store_upsert_project(
            store,
            shadow.as_mut_ptr(),
            c"/tmp/regions-test".as_ptr(),
        );
        node = std::mem::zeroed();
        node.project = shadow.as_mut_ptr();
        node.label = c"File".as_ptr();
        node.name = c"gen.sql".as_ptr();
        node.qualified_name = c"regions-test::missed::gen.sql".as_ptr();
        node.file_path = c"src/alpha/gen.sql".as_ptr();
        cbm_store_upsert_node(store, &node);
        store
    }
}
#[test]
fn atlas_tree_aggregates_children() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let json = cbm_atlas_tree_json(
            store,
            c"regions-test".as_ptr(),
            c"src".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let children = &root["children"];
        let mut saw_alpha = false;
        let mut saw_beta = false;
        for child in children.as_array().unwrap() {
            let name = child["name"].as_str().unwrap();
            let kind = child["kind"].as_str().unwrap();
            if name == "alpha" {
                saw_alpha = true;
                assert_eq!(kind, "dir");
                assert_eq!(child["files"].as_i64().unwrap(), 2);
                assert!(child["symbols"].as_i64().unwrap() > 3);
                assert_eq!(child["missed"].as_i64().unwrap(), 1);
            }
            if name == "beta" {
                saw_beta = true;
            }
        }
        assert!(saw_alpha);
        assert!(saw_beta);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_symbol_bundle_totals_and_sections() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let mut alpha_one = -1;
        let store = atlas_fixture(&mut alpha_one);
        assert!(!store.is_null());
        assert!(alpha_one > 0);
        let json = cbm_atlas_symbol_json(
            store,
            c"regions-test".as_ptr(),
            alpha_one,
            null_mut(),
            2,
            0,
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let node = &root["node"];
        assert_eq!(node["name"].as_str().unwrap(), "alpha_one");
        assert_eq!(node["docstring"].as_str().unwrap(), "Entry of alpha.");
        assert!(node["is_entry"].as_bool().unwrap());
        let region = &root["region"];
        assert!(!region.is_null());
        assert_eq!(region["name"].as_str().unwrap(), "src/alpha");
        let callees = &root["callees"];
        assert_eq!(callees["total"].as_i64().unwrap(), 3);
        assert_eq!(callees["items"].as_array().unwrap().len(), 2);
        assert_eq!(callees["by_type"]["CALLS"].as_i64().unwrap(), 3);
        let callers = &root["callers"];
        assert_eq!(callers["total"].as_i64().unwrap(), 1);
        assert_eq!(root["tests"].as_array().unwrap().len(), 1);
        let cochange = &root["co_change"];
        assert_eq!(cochange.as_array().unwrap().len(), 1);
        assert_eq!(cochange[0]["file_path"].as_str().unwrap(), "src/beta/b1.c");
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        let by_qn = cbm_atlas_symbol_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::alpha_one".as_ptr(),
            10,
            0,
        );
        assert!(!by_qn.is_null());
        cbm_free(CBM_MEM_CLASS_OTHER, by_qn.cast());
        assert!(
            cbm_atlas_symbol_json(
                store,
                c"regions-test".as_ptr(),
                999999,
                null_mut(),
                10,
                0
            )
            .is_null()
        );
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_flows_walk_and_rank() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_flows_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let json = cbm_atlas_flows_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let flows = &root["flows"];
        assert!(!flows.as_array().unwrap().is_empty());
        let mut alpha_flow = false;
        let mut alpha_flow_id = -1;
        for flow in flows.as_array().unwrap() {
            let entry = &flow["entry"];
            let entry_name = entry["name"].as_str().unwrap();
            if entry_name == "alpha_one" {
                alpha_flow = true;
                alpha_flow_id = flow["id"].as_i64().unwrap();
                assert!(flow["steps"].as_i64().unwrap() > 2);
                assert!(flow["cross_region"].as_bool().unwrap());
            }
        }
        assert!(alpha_flow);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        let detail = cbm_atlas_flow_json(
            store,
            c"regions-test".as_ptr(),
            i32::try_from(alpha_flow_id).unwrap(),
        );
        assert!(!detail.is_null());
        let ddoc = document(detail);
        let steps = &ddoc["steps"];
        let nsteps = steps.as_array().unwrap().len();
        assert!(nsteps > 2);
        for i in 0..nsteps {
            let step = &steps[i];
            let parent = step["parent"].as_i64().unwrap();
            let depth = step["depth"].as_i64().unwrap();
            if i == 0 {
                assert_eq!(parent, -1);
                assert_eq!(depth, 0);
            } else {
                assert!(parent > -1);
                assert!((parent < i as i64));
                let pstep = &steps[parent as usize];
                assert_eq!(depth, (pstep["depth"].as_i64().unwrap() + 1));
            }
        }
        cbm_free(CBM_MEM_CLASS_OTHER, detail.cast());

        cbm_atlas_flows_cache_clear();
        let again = cbm_atlas_flows_json(store, c"regions-test".as_ptr());
        assert!(!again.is_null());
        let first = cbm_atlas_flows_json(store, c"regions-test".as_ptr());
        assert_eq!(text(again), text(first));
        cbm_free(CBM_MEM_CLASS_OTHER, again.cast());
        cbm_free(CBM_MEM_CLASS_OTHER, first.cast());
        assert!(
            cbm_atlas_flow_json(store, c"regions-test".as_ptr(), 9999).is_null()
        );
        cbm_store_close(store);
        cbm_atlas_flows_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_metrics_totals_and_certainty() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_metrics_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let json = cbm_atlas_metrics_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let totals = &root["totals"];
        assert_eq!(totals["callables"].as_i64().unwrap(), 7);
        assert_eq!(totals["dead"].as_i64().unwrap(), 1);
        assert_eq!(totals["tested_symbols"].as_i64().unwrap(), 1);
        assert_eq!(totals["similar_edges"].as_i64().unwrap(), 1);
        assert_eq!(totals["missed_files"].as_i64().unwrap(), 1);
        let certainty = &root["certainty"];
        assert_eq!(certainty["calls"].as_i64().unwrap(), 9);
        let hist = &root["complexity_hist"];
        let mut sum = 0;
        for bucket in hist.as_array().unwrap() {
            sum += bucket.as_i64().unwrap();
        }
        assert_eq!((sum as i32), 7);
        assert!(!root["history"].is_null());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_atlas_metrics_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_trace_reachability_calls_and_data() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_flows_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let mut json = cbm_atlas_trace_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::alpha_one".as_ptr(),
            -1,
            c"regions-test::beta_three".as_ptr(),
            c"calls".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert!(root["reachable"].as_bool().unwrap());
        let path = &root["path"];
        assert!(path.as_array().unwrap().len() > 1);
        assert_eq!(path[0]["name"].as_str().unwrap(), "alpha_one");
        let hops = root["hops"].as_i64().unwrap();
        assert_eq!(path.as_array().unwrap().len() as i64, (hops + 1));
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_trace_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::beta_three".as_ptr(),
            -1,
            c"regions-test::alpha_one".as_ptr(),
            c"calls".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        assert!(!doc["reachable"].as_bool().unwrap());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_trace_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::alpha_two".as_ptr(),
            -1,
            c"regions-test::beta_two".as_ptr(),
            c"data".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["mode"].as_str().unwrap(), "data");
        assert!(root["reachable"].as_bool().unwrap());
        assert_eq!(root["hops"].as_i64().unwrap(), 1);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_trace_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::alpha_one".as_ptr(),
            -1,
            c"regions-test::beta_two".as_ptr(),
            c"data".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        assert!(!doc["reachable"].as_bool().unwrap());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_trace_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::nope".as_ptr(),
            -1,
            c"regions-test::beta_two".as_ptr(),
            c"calls".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        assert!(!doc["error"].is_null());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_atlas_flows_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_impact_reverse_reachability_and_tests() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_flows_cache_clear();
        let store = regions_fixture();
        assert!(!store.is_null());
        let mut json = cbm_atlas_impact_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::beta_one".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["reachable"].as_i64().unwrap(), 5);
        assert_eq!(root["max_distance"].as_i64().unwrap(), 3);
        assert!(!root["truncated"].as_bool().unwrap());
        let by_d = &root["by_distance"];
        assert_eq!(by_d.as_array().unwrap().len(), 3);
        assert_eq!(by_d[0].as_i64().unwrap(), 2);
        assert_eq!(by_d[1].as_i64().unwrap(), 2);
        assert_eq!(by_d[2].as_i64().unwrap(), 1);
        let regions = &root["regions"];
        let mut region_sum = 0;
        for rv in regions.as_array().unwrap() {
            assert!(rv["name"].is_string());
            region_sum += rv["count"].as_i64().unwrap();
        }
        assert_eq!((region_sum + root["unregioned"].as_i64().unwrap()), 5);
        if regions.as_array().unwrap().len() == 2 {
            assert_eq!(regions[0]["count"].as_i64().unwrap(), 3);
        }
        let tests = &root["tests"];
        assert_eq!(tests["count"].as_i64().unwrap(), 0);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        let mut tnode: Node = std::mem::zeroed();
        tnode.project = c"regions-test".as_ptr();
        tnode.label = c"Function".as_ptr();
        tnode.name = c"test_beta".as_ptr();
        tnode.qualified_name = c"regions-test::test_beta".as_ptr();
        tnode.file_path = c"tests/test_beta.c".as_ptr();
        tnode.start_line = 1;
        tnode.end_line = 5;
        let test_id = cbm_store_upsert_node(store, &tnode);
        assert!(test_id > 0);
        let mut beta_two_id = -1;
        {
            let mut params: Params = std::mem::zeroed();
            params.project = c"regions-test".as_ptr();
            params.qn = c"regions-test::beta_two".as_ptr();
            params.limit = 1;
            params.min = -1;
            params.max = -1;
            let mut out: Output = std::mem::zeroed();
            if (cbm_store_search(store, &params, &mut out) == CBM_STORE_OK)
                && (out.count == 1)
            {
                beta_two_id = {
                    assert!(!out.rows.is_null());
                    (*out.rows).node.id
                };
            }
            cbm_store_search_free(&mut out);
        }
        assert!(beta_two_id > 0);
        let mut tedge: StoreEdge = std::mem::zeroed();
        tedge.project = c"regions-test".as_ptr();
        tedge.source_id = test_id;
        tedge.target_id = beta_two_id;
        tedge.kind = c"CALLS".as_ptr();
        assert!(cbm_store_insert_edge(store, &tedge) > 0);
        cbm_atlas_flows_cache_clear();
        json = cbm_atlas_impact_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::beta_one".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["reachable"].as_i64().unwrap(), 6);
        let tests = &root["tests"];
        assert_eq!(tests["count"].as_i64().unwrap(), 1);
        let tnear = &tests["nearest"];
        assert_eq!(tnear.as_array().unwrap().len(), 1);
        assert_eq!(tnear[0]["name"].as_str().unwrap(), "test_beta");
        assert_eq!(tnear[0]["distance"].as_i64().unwrap(), 3);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_impact_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::nope".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        assert!(!doc["error"].is_null());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_atlas_flows_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_symbol_data_flows_and_history_shape() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_metrics_cache_clear();
        let mut alpha_one = -1;
        let store = atlas_fixture(&mut alpha_one);
        assert!(!store.is_null());
        let json = cbm_atlas_symbol_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::alpha_two".as_ptr(),
            10,
            0,
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let data_out = &root["data_out"];
        assert_eq!(data_out.as_array().unwrap().len(), 1);
        let flow = &data_out[0];
        assert_eq!(flow["name"].as_str().unwrap(), "beta_two");
        let detail = &flow["detail"];
        assert!(!detail.is_null());
        assert_eq!(detail["args"].as_str().unwrap(), "payload->config");
        let history = &root["file_history"];
        assert!(!history.is_null());
        assert!(!history["available"].as_bool().unwrap());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_atlas_metrics_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_scent_buckets_matches_by_region() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let mut json = cbm_atlas_scent_json(
            store,
            c"regions-test".as_ptr(),
            c"alpha".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["total"].as_i64().unwrap(), 4);
        let regions = &root["regions"];
        let mut max_count = 0;
        let mut bucketed = 0;
        for i in 0..regions.as_array().unwrap().len() {
            let c = regions[i]["count"].as_i64().unwrap();
            bucketed += c;
            if c > max_count {
                max_count = c;
            }
        }
        assert_eq!(max_count, 3);
        assert_eq!(((bucketed + root["unmapped"].as_i64().unwrap()) as i32), 4);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_scent_json(
            store,
            c"regions-test".as_ptr(),
            c"_two".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["total"].as_i64().unwrap(), 2);
        assert_eq!(root["regions"].as_array().unwrap().len(), 2);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        assert!(
            cbm_atlas_scent_json(store, c"regions-test".as_ptr(), c"a".as_ptr())
                .is_null()
        );
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_bridges_rank_by_region_reach() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let mut json = cbm_atlas_bridges_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let bridges = &root["bridges"];
        assert!(!bridges.is_null());
        assert_eq!(bridges.as_array().unwrap().len(), 0);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        let mut gamma_ids = [0, 0, 0];
        for i in 0..3 {
            let mut node = Node {
                project: c"regions-test".as_ptr(),
                label: c"Function".as_ptr(),
                ..Default::default()
            };
            let mut name = [0; 32];
            let mut qn = [0; 64];
            let mut fp = [0; 32];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"gamma_%d".as_ptr(),
                i + 1,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"regions-test::gamma_%d".as_ptr(),
                i + 1,
            );
            libc::snprintf(
                fp.as_mut_ptr(),
                size_of_val(&fp),
                c"src/gamma/g%d.c".as_ptr(),
                i + 1,
            );
            node.name = name.as_mut_ptr();
            node.qualified_name = qn.as_mut_ptr();
            node.file_path = fp.as_mut_ptr();
            node.start_line = 1;
            node.end_line = 3;
            gamma_ids[i as usize] = cbm_store_upsert_node(store, &node);
            assert!(gamma_ids[i as usize] > 0);
        }
        for i in 0..3 {
            let mut gedge: StoreEdge = std::mem::zeroed();
            gedge.project = c"regions-test".as_ptr();
            gedge.source_id = gamma_ids[i as usize];
            gedge.target_id = gamma_ids[((i + 1) % 3) as usize];
            gedge.kind = c"CALLS".as_ptr();
            assert!(cbm_store_insert_edge(store, &gedge) > 0);
        }
        let gamma_id = gamma_ids[0];
        let alpha_id;
        {
            let mut params: Params = std::mem::zeroed();
            params.project = c"regions-test".as_ptr();
            params.qn = c"regions-test::alpha_one".as_ptr();
            params.limit = 1;
            params.min = -1;
            params.max = -1;
            let mut out: Output = std::mem::zeroed();
            assert_eq!(cbm_store_search(store, &params, &mut out), CBM_STORE_OK);
            assert_eq!(out.count, 1);
            alpha_id = {
                assert!(!out.rows.is_null());
                (*out.rows).node.id
            };
            cbm_store_search_free(&mut out);
        }
        let mut edge: StoreEdge = std::mem::zeroed();
        edge.project = c"regions-test".as_ptr();
        edge.source_id = alpha_id;
        edge.target_id = gamma_id;
        edge.kind = c"CALLS".as_ptr();
        assert!(cbm_store_insert_edge(store, &edge) > 0);
        cbm_layout_regions_cache_clear();
        json = cbm_atlas_bridges_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let bridges = &root["bridges"];
        assert!(!bridges.as_array().unwrap().is_empty());
        let top = &bridges[0];
        assert_eq!(top["name"].as_str().unwrap(), "alpha_one");
        assert_eq!(top["regions"].as_i64().unwrap(), 2);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_symbol_overflow_tail_and_dataflow_presence() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_metrics_cache_clear();
        let mut alpha_one = -1;
        let store = atlas_fixture(&mut alpha_one);
        assert!(!store.is_null());
        let beta_one;
        {
            let mut params: Params = std::mem::zeroed();
            params.project = c"regions-test".as_ptr();
            params.qn = c"regions-test::beta_one".as_ptr();
            params.limit = 1;
            params.min = -1;
            params.max = -1;
            let mut out: Output = std::mem::zeroed();
            assert_eq!(cbm_store_search(store, &params, &mut out), CBM_STORE_OK);
            assert_eq!(out.count, 1);
            beta_one = {
                assert!(!out.rows.is_null());
                (*out.rows).node.id
            };
            cbm_store_search_free(&mut out);
        }
        let json = cbm_atlas_symbol_json(
            store,
            c"regions-test".as_ptr(),
            beta_one,
            null_mut(),
            1,
            0,
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let callers = &root["callers"];
        let total = callers["total"].as_i64().unwrap();
        assert!((total as i32) > 1);
        assert_eq!(callers["items"].as_array().unwrap().len(), 1);
        let tail = &callers["overflow_by_file"];
        assert!(!tail.is_null());
        let mut tail_total = 0;
        for i in 0..tail.as_array().unwrap().len() {
            let row = &tail[i];
            assert!(row["file"].is_string());
            tail_total += row["count"].as_i64().unwrap();
        }
        assert_eq!((tail_total as i32), ((total - 1) as i32));
        let first = &callers["items"][0];
        assert!(!first["region"].is_null());
        assert!(root["project_has_data_flows"].as_bool().unwrap());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
        cbm_atlas_metrics_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_blast_buckets_files_by_region() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let json = cbm_atlas_blast_json(
            store,
            c"regions-test".as_ptr(),
            c"src/alpha/a1.c,src/beta/b1.c,src/alpha/a2.c,unknown.c".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["files"].as_i64().unwrap(), 4);
        let regions = &root["regions"];
        let mut bucketed = 0;
        let mut max_count = 0;
        for i in 0..regions.as_array().unwrap().len() {
            let row = &regions[i];
            assert!(row["name"].is_string());
            let c = row["count"].as_i64().unwrap();
            bucketed += c;
            if c > max_count {
                max_count = c;
            }
        }
        let unmapped = root["unmapped"].as_i64().unwrap();
        assert_eq!(((bucketed + unmapped) as i32), 4);
        assert_eq!(max_count, 2);
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        assert!(
            cbm_atlas_blast_json(store, c"regions-test".as_ptr(), c"".as_ptr())
                .is_null()
        );
        cbm_store_close(store);
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_handout_is_selfcontained_and_escaped() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_flows_cache_clear();
        cbm_atlas_metrics_cache_clear();
        let store = atlas_fixture(null_mut());
        assert!(!store.is_null());
        let html = cbm_atlas_handout_html(store, c"regions-test".as_ptr());
        assert!(!html.is_null());
        assert!(!libc::strstr(html, c"<!doctype html>".as_ptr()).is_null());
        assert!(!libc::strstr(html, c"regions-test".as_ptr()).is_null());
        assert!(!libc::strstr(html, c"src/alpha".as_ptr()).is_null());
        assert!(libc::strstr(html, c"/tmp/".as_ptr()).is_null());
        assert!(libc::strstr(html, c"/Users/".as_ptr()).is_null());
        assert!(
            !libc::strstr(html, c"No readable git history".as_ptr()).is_null()
        );
        cbm_free(CBM_MEM_CLASS_OTHER, html.cast());
        cbm_store_close(store);
        cbm_atlas_metrics_cache_clear();
        cbm_atlas_flows_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_attach_observed_marks_hops() {
    if !layout_child(None) {
        return;
    }
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        cbm_layout_regions_cache_clear();
        cbm_atlas_flows_cache_clear();
        let store = regions_fixture();
        assert!(!store.is_null());
        assert_eq!(
            cbm_store_observed_upsert_pair(
                store,
                c"regions-test".as_ptr(),
                c"regions-test::alpha_one".as_ptr(),
                c"regions-test::beta_one".as_ptr(),
                c"pytest".as_ptr(),
                2
            ),
            CBM_STORE_OK
        );
        let mut json = cbm_atlas_trace_json(
            store,
            c"regions-test".as_ptr(),
            -1,
            c"regions-test::alpha_one".as_ptr(),
            -1,
            c"regions-test::beta_three".as_ptr(),
            c"calls".as_ptr(),
        );
        assert!(!json.is_null());
        json = cbm_atlas_attach_observed(store, c"regions-test".as_ptr(), json);
        assert!(!json.is_null());
        let doc = document(json);
        let path = &doc["path"];
        assert!(path.as_array().unwrap().len() > 2);
        let hop1 = &path[1];
        assert_eq!(hop1["name"].as_str().unwrap(), "beta_one");
        let obs = &hop1["observed"];
        assert!(!obs.is_null());
        assert_eq!(obs["count"].as_i64().unwrap(), 2);
        assert_eq!(obs["label"].as_str().unwrap(), "pytest");
        assert!(obs["last_seen"].is_string());
        let hop2 = &path[2];
        assert!(hop2.get("observed").is_none());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        let mut alpha_one_id = -1;
        let mut beta_one_id = -1;
        let wanted = [
            Wanted {
                qn: c"regions-test::alpha_one".as_ptr(),
                out: &mut alpha_one_id,
            },
            Wanted {
                qn: c"regions-test::beta_one".as_ptr(),
                out: &mut beta_one_id,
            },
        ];
        for i in 0..2 {
            let mut params: Params = std::mem::zeroed();
            params.project = c"regions-test".as_ptr();
            params.qn = wanted[i as usize].qn;
            params.limit = 1;
            params.min = -1;
            params.max = -1;
            let mut out: Output = std::mem::zeroed();
            if (cbm_store_search(store, &params, &mut out) == CBM_STORE_OK)
                && (out.count == 1)
            {
                *wanted[i as usize].out = {
                    assert!(!out.rows.is_null());
                    (*out.rows).node.id
                };
            }
            cbm_store_search_free(&mut out);
        }
        assert!(alpha_one_id > 0);
        assert!(beta_one_id > 0);
        let mut flow_json = [0; 256];
        libc::snprintf(flow_json.as_mut_ptr(),size_of_val(&flow_json),c"{\"steps\":[{\"id\":%lld,\"parent\":-1},{\"id\":%lld,\"parent\":0}]}".as_ptr(),alpha_one_id,beta_one_id);
        let before_owned = cbm_mem_class_live_blocks(CBM_MEM_CLASS_OTHER);
        let mut owned =
            cbm_mem_strdup(CBM_MEM_CLASS_OTHER, flow_json.as_mut_ptr());
        assert!(!owned.is_null());
        owned =
            cbm_atlas_attach_observed(store, c"regions-test".as_ptr(), owned);
        assert!(!owned.is_null());
        assert_eq!(
            cbm_mem_class_live_blocks(CBM_MEM_CLASS_OTHER),
            (before_owned + 1)
        );
        let doc = document(owned);
        let steps = &doc["steps"];
        let step1 = &steps[1];
        let obs = &step1["observed"];
        assert!(!obs.is_null());
        assert_eq!(obs["count"].as_i64().unwrap(), 2);
        cbm_free(CBM_MEM_CLASS_OTHER, owned.cast());
        assert_eq!(cbm_mem_class_live_blocks(CBM_MEM_CLASS_OTHER), before_owned);
        cbm_store_close(store);
        cbm_atlas_flows_cache_clear();
        cbm_layout_regions_cache_clear();
    }
}
#[test]
fn atlas_repository_map_snapshot_evidence() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = regions_fixture();
        assert!(!store.is_null());
        assert_eq!(sqlite3_exec(cbm_store_get_db(store),c"UPDATE edges SET properties='{\"line\":6989,\"strategy\":\"unique_name\",\"confidence\":0.75}' WHERE id=(SELECT min(id) FROM edges);UPDATE edges SET properties='{\"strategy\":42,\"confidence\":\"0.8\"}' WHERE id=(SELECT id FROM edges ORDER BY id LIMIT 1 OFFSET 1)".as_ptr(),None,null_mut(),null_mut()),SQLITE_OK);
        let json = cbm_atlas_repository_json(store, c"regions-test".as_ptr());
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        assert_eq!(root["total_nodes"].as_i64().unwrap(), 6);
        assert_eq!(root["total_edges"].as_i64().unwrap(), 9);
        assert!(!root["nodes_truncated"].as_bool().unwrap());
        assert!(!root["edges_truncated"].as_bool().unwrap());
        assert_eq!(root["nodes"].as_array().unwrap().len(), 6);
        assert_eq!(root["edges"].as_array().unwrap().len(), 9);
        assert!(root["generation"].is_string());
        let edge = &root["edges"][0];
        assert!(edge["id"].as_i64().unwrap() > 0);
        assert_eq!(edge["line"].as_i64().unwrap(), 6989);
        assert_eq!(edge["strategy"].as_str().unwrap(), "unique_name");
        assert!((edge["confidence"].as_f64().unwrap() == 0.75));
        let invalid = &root["edges"][1];
        assert!(invalid.get("strategy").is_none());
        assert!(invalid.get("confidence").is_none());
        let missing = &root["edges"][2];
        assert!(missing.get("strategy").is_none());
        assert!(missing.get("confidence").is_none());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        cbm_store_close(store);
    }
}
#[test]
fn atlas_selection_impact_evidence_and_missing_history() {
    // SAFETY: The store and input strings outlive the call. Release each response after its assertions.
    unsafe {
        let store = regions_fixture();
        assert!(!store.is_null());
        let mut json = cbm_atlas_impact_analysis_json(
            store,
            c"regions-test".as_ptr(),
            c"src/beta/b1.c".as_ptr(),
            -1,
            c"regions-test::beta_one".as_ptr(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        let root = &doc;
        let graph = &root["structural"];
        assert!(graph["available"].as_bool().unwrap());
        assert_eq!(graph["seed_count"].as_i64().unwrap(), 1);
        assert_eq!(graph["reachable"].as_i64().unwrap(), 5);
        let findings = &graph["findings"];
        assert_eq!(findings.as_array().unwrap().len(), 5);
        for i in 0..findings.as_array().unwrap().len() {
            let finding = &findings[i];
            let path = &finding["path"];
            assert_eq!(
                path.as_array().unwrap().len() as i64,
                finding["distance"].as_i64().unwrap()
            );
            let mut current = finding["id"].as_i64().unwrap();
            for j in 0..path.as_array().unwrap().len() {
                let edge = &path[j];
                assert!(edge["edge_id"].as_i64().unwrap() > 0);
                assert_eq!(edge["type"].as_str().unwrap(), "CALLS");
                assert_eq!(current, edge["from"]["id"].as_i64().unwrap());
                current = edge["to"]["id"].as_i64().unwrap();
            }
            let last = &path[path.as_array().unwrap().len() - 1];
            assert_eq!(
                last["to"]["qualified_name"].as_str().unwrap(),
                "regions-test::beta_one"
            );
        }
        assert!(!root["history"]["available"].as_bool().unwrap());
        assert_eq!(
            root["snapshot"]["index_revision"].as_str().unwrap(),
            "unknown"
        );
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        json = cbm_atlas_impact_analysis_json(
            store,
            c"regions-test".as_ptr(),
            c"src/new.c".as_ptr(),
            -1,
            null_mut(),
        );
        assert!(!json.is_null());
        let doc = document(json);
        assert!(!doc["structural"]["available"].as_bool().unwrap());
        cbm_free(CBM_MEM_CLASS_OTHER, json.cast());
        assert!(
            cbm_atlas_impact_analysis_json(
                store,
                c"regions-test".as_ptr(),
                c"../private.c".as_ptr(),
                -1,
                null_mut()
            )
            .is_null()
        );
        cbm_store_close(store);
    }
}

fn layout_child(cap: Option<&str>) -> bool {
    const CHILD: &str = "MORI_LAYOUT_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        std::thread::current().name().unwrap(),
        "--nocapture",
    ])
    .env(CHILD, "1")
    .env_remove("CBM_UI_MAX_RENDER_NODES");
    if let Some(value) = cap {
        cmd.env("CBM_UI_MAX_RENDER_NODES", value);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success()
            && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{out:?}"
    );
    false
}
use crate::settings::test_dir::TestDir;
use std::{fs, path::Path, process::Command};
fn project(name: &CStr, root: &Path) -> TestStore {
    let s = TestStore::memory();
    register(&s, name, root);
    s
}
fn register(s: &TestStore, name: &CStr, root: &Path) {
    let path = CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: The store copies both names before returning.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, name.as_ptr(), path.as_ptr()) },
        0
    );
}
unsafe fn response(p: *mut c_char) -> Value {
    // SAFETY: The caller transfers an Atlas response allocated in OTHER.
    unsafe {
        let data = document(p);
        cbm_free(CBM_MEM_CLASS_OTHER, p.cast());
        data
    }
}
fn clean_git_env(mut command: Command) -> Command {
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
}
fn git(dir: &Path, args: &[&str]) {
    let out = clean_git_env(Command::new("git"))
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@t.io",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
}
fn repo(dir: &Path, subject: &str, url: &str) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    fs::write(
        dir.join("sample.c"),
        "int sample(void) {\n    return 1;\n}\n",
    )
    .unwrap();
    git(dir, &["add", "sample.c"]);
    git(dir, &["commit", "-qm", subject]);
    git(dir, &["remote", "add", "origin", url]);
}
#[test]
fn atlas_who_reports_authorship_evidence() {
    let dir = TestDir::new("who");
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/b.c"), "int x;\n").unwrap();
    git(root, &["init", "-q"]);
    for (contents, user, email, subject) in [
        ("int x;\n", "Alice", "a@t.io", "seed"),
        ("int x;\nint y;\n", "Bob", "b@t.io", "bob"),
        ("int x;\nint y;\nint z;\n", "Alice", "a@t.io", "alice2"),
    ] {
        fs::write(root.join("src/a.c"), contents).unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                &format!("user.name={user}"),
                "-c",
                &format!("user.email={email}"),
                "commit",
                "-qm",
                subject,
            ],
        );
    }
    // SAFETY: The project and repository live through both history calls.
    unsafe {
        cbm_atlas_metrics_cache_clear();
        let s = project(c"who-test", root);
        let who = |p: &CStr| {
            response(cbm_atlas_who_json(s.0, c"who-test".as_ptr(), p.as_ptr()))
        };
        let data = who(c"src/a.c");
        assert_eq!(data["available"], true);
        assert_eq!(data["commits_1y"], 3);
        assert_eq!(data["people_total"], 2);
        let people = data["people"].as_array().unwrap();
        assert_eq!(people.len(), 2);
        for (row, name, n) in [(&people[0], "Alice", 2), (&people[1], "Bob", 1)]
        {
            assert_eq!(row["name"], name);
            assert_eq!(row["commits_here"], n);
            assert_eq!(row["files_repo_wide"], n);
        }
        assert!(people[0]["last_seen"].as_i64().unwrap() > 0);
        let missing = who(c"src/never.c");
        assert_eq!(missing["available"], true);
        assert_eq!(missing["commits_1y"], 0);
        assert_eq!(missing["people"], serde_json::json!([]));
        cbm_atlas_metrics_cache_clear();
    }
}
#[test]
fn atlas_symbol_history_log_l_and_remote() {
    // SAFETY: The store is live and file paths are terminated for each request.
    unsafe {
        let missing = TestDir::new("missing-history");
        let probe = project(c"hist-test", &missing.path().join("absent"));
        let p = c"hist-test".as_ptr();
        for start in [0, 5] {
            assert!(
                cbm_atlas_symbol_history_json(
                    probe.0,
                    p,
                    c"src/w1.c".as_ptr(),
                    start,
                    3
                )
                .is_null()
            );
        }
        assert_eq!(
            response(cbm_atlas_symbol_history_json(
                probe.0,
                p,
                c"../etc/passwd".as_ptr(),
                1,
                3
            ))["available"],
            false
        );
        drop(probe);
        let dir = TestDir::new("history");
        let root = dir.path();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/w1.c"),"int a(void) {\n    return 1;\n}\n\nint b(void) {\n    return 2;\n}\n").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "seed a for #42"]);
        git(
            root,
            &["remote", "add", "origin", "git@github.com:foo/bar.git"],
        );
        let s = project(c"hist-test", root);
        let data = response(cbm_atlas_symbol_history_json(
            s.0,
            p,
            c"src/w1.c".as_ptr(),
            1,
            3,
        ));
        assert_eq!(data["available"], true);
        assert_eq!(data["remote_url"], "https://github.com/foo/bar");
        assert_eq!(data["commits"].as_array().unwrap().len(), 1);
        assert_eq!(data["commits"][0]["subject"], "seed a for #42");
        assert_eq!(data["commits"][0]["author"], "Test");
        assert_eq!(data["truncated"], false);
    }
}
fn histories(s: &TestStore, p: &CStr) -> [Value; 2] {
    let path = c"sample.c".as_ptr();
    // SAFETY: Both requests borrow the project for the duration of the call.
    unsafe {
        [
            response(cbm_atlas_file_history_json(s.0, p.as_ptr(), path)),
            response(cbm_atlas_symbol_history_json(s.0, p.as_ptr(), path, 1, 3)),
        ]
    }
}
#[test]
fn atlas_history_remote_urls_strip_credentials_and_force_https() {
    let dir = TestDir::new("remote");
    let remotes = [
        "https://fixture-user:fixture-token@example.invalid/org/repo.git",
        "http://fixture-user:fixture-token@example.invalid/org/repo.git",
    ];
    repo(dir.path(), "remote fixture history", remotes[0]);
    let p = c"atlas-remote-credentials";
    let s = project(p, dir.path());
    // SAFETY: Clear the response cache around this fixture.
    unsafe { cbm_atlas_metrics_cache_clear() };
    for url in remotes {
        git(dir.path(), &["remote", "set-url", "origin", url]);
        for data in histories(&s, p) {
            assert_eq!(data["remote_url"], "https://example.invalid/org/repo");
        }
    }
    // SAFETY: No further callers use this cache.
    unsafe { cbm_atlas_metrics_cache_clear() };
}
#[test]
fn atlas_history_ignores_inherited_git_context() {
    const SELECTED: &str = "MORI_ATLAS_SELECTED";
    let Some(path) = std::env::var_os(SELECTED) else {
        let dir = TestDir::new("git-context");
        let selected = dir.path().join("selected");
        let decoy = dir.path().join("decoy");
        repo(
            &selected,
            "selected repository history",
            "https://example.invalid/selected/repo.git",
        );
        repo(
            &decoy,
            "decoy repository history",
            "https://example.invalid/decoy/repo.git",
        );
        let mut child =
            clean_git_env(Command::new(std::env::current_exe().unwrap()));
        child.args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ]);
        let output = child.env(SELECTED, &selected)
            .env("GIT_DIR", decoy.join(".git"))
            .env("GIT_WORK_TREE", &decoy)
            .env("GIT_CONFIG", decoy.join(".git/config"))
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "remote.origin.url")
            .env("GIT_CONFIG_VALUE_0", "https://example.invalid/injected/repo.git")
            .env("GIT_CONFIG_PARAMETERS", "'remote.origin.url=https://example.invalid/parameters/repo.git'")
            .output().unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    };
    let p = c"atlas-git-context";
    let s = project(p, Path::new(&path));
    let vars = || {
        [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_CONFIG",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_CONFIG_PARAMETERS",
        ]
        .map(|k| std::env::var_os(k).unwrap())
    };
    let before = vars();
    // SAFETY: Metrics and history share the same live store in this child.
    unsafe {
        cbm_atlas_metrics_cache_clear();
        let metrics = cbm_atlas_metrics_json(s.0, p.as_ptr());
        cbm_free(0, metrics.cast());
    }
    let [file, symbol] = histories(&s, p);
    assert_eq!(vars(), before);
    for (data, key) in [(file, "recent"), (symbol, "commits")] {
        assert_eq!(data["available"], true);
        assert_eq!(data[key].as_array().unwrap().len(), 1);
        assert_eq!(data[key][0]["subject"], "selected repository history");
        assert_eq!(data["remote_url"], "https://example.invalid/selected/repo");
    }
    // SAFETY: The synchronous requests have returned.
    unsafe { cbm_atlas_metrics_cache_clear() };
}
#[test]
fn atlas_selection_impact_git_filters_and_worktree() {
    let dir = TestDir::new("cochange");
    let root = dir.path();
    git(root, &["init", "-q"]);
    let commit = || {
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "explicit impact test fixture"]);
    };
    for n in 1..=2 {
        for name in ["core", "consumer"] {
            fs::write(
                root.join(format!("{name}.c")),
                format!("int {name}(void) {{ return {n}; }}\n"),
            )
            .unwrap();
        }
        commit();
    }
    for i in 0..31 {
        fs::write(
            root.join(format!("mass-{i}.c")),
            "/* explicit mass-change fixture */\n",
        )
        .unwrap();
    }
    fs::write(root.join("core.c"), "int core(void) { return 3; }\n").unwrap();
    commit();
    git(root, &["checkout", "-qb", "fixture-side"]);
    git(root, &["commit", "--allow-empty", "-qm", "fixture branch"]);
    git(root, &["checkout", "-q", "-"]);
    git(
        root,
        &["merge", "--no-ff", "-qm", "fixture merge", "fixture-side"],
    );
    fs::write(root.join("core.c"), "int core(void) { return 4; }\n").unwrap();
    let p = c"impact-fixture";
    let s = project(p, root);
    // SAFETY: The history reads this live repository and store synchronously.
    let data = unsafe {
        response(cbm_atlas_impact_analysis_json(
            s.0,
            p.as_ptr(),
            c"core.c".as_ptr(),
            -1,
            ptr::null(),
        ))
    };
    let h = &data["history"];
    assert_eq!(h["available"], true);
    assert_eq!(h["selection_commits"], 2);
    assert_eq!(h["merges_excluded"], 1);
    assert_eq!(h["mass_changes_excluded"], 1);
    assert_eq!(h["selection_uncommitted"], true);
    assert_eq!(h["shallow"], false);
    let co = h["cochanges"].as_array().unwrap();
    assert_eq!(co.len(), 1);
    assert_eq!(co[0]["file_path"], "consumer.c");
    assert_eq!(co[0]["shared_commits"], 2);
    assert_eq!(co[0]["commit_refs"].as_array().unwrap().len(), 2);
}
#[test]
fn atlas_impact_completed_worker_memory_returns_to_caller_baseline() {
    use std::time::{Duration, Instant};
    isolated_store_test(|| {
        let dir = TestDir::new("worker-memory");
        // SAFETY: The worker uses the live store until shutdown. Each reply owns one OTHER allocation.
        unsafe {
            cbm_atlas_impact_analysis_shutdown();
            let s = TestStore::open(&dir.path().join("index.db"));
            register(&s, c"impact-memory", dir.path());
            for (name, status) in
                [(c"impact-memory", "ready"), (c"missing-project", "failed")]
            {
                let sentinel = cbm_alloc(0, 64);
                assert!(!sentinel.is_null());
                let usage = || {
                    (cbm_mem_class_live_blocks(0), cbm_mem_class_live_bytes(0))
                };
                let before = usage();
                let request = || {
                    cbm_atlas_impact_analysis_request(
                        s.0,
                        name.as_ptr(),
                        c"sample.c".as_ptr(),
                        -1,
                        ptr::null(),
                        false,
                    )
                };
                let deadline = Instant::now() + Duration::from_secs(15);
                let terminal = loop {
                    let json = request();
                    let data = document(json);
                    if data["status"] != "pending" {
                        assert_eq!(data["status"], status);
                        break json;
                    }
                    cbm_free(0, json.cast());
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                };
                let cached = request();
                assert_eq!(text(terminal), text(cached));
                cbm_free(0, cached.cast());
                cbm_free(0, terminal.cast());
                cbm_atlas_impact_analysis_shutdown();
                assert_eq!(before, usage());
                cbm_free(0, sentinel);
            }
        }
    });
}
#[test]
fn atlas_why_extracts_guard_chains() {
    let dir = TestDir::new("guards");
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/w1.c"), WHY_SAMPLE).unwrap();
    let p = c"why-test";
    let s = project(p, dir.path());
    let file = c"src/w1.c";
    // SAFETY: The fixture owns the store and retains its strings through each call.
    unsafe {
        let mut ids = [0; 4];
        for (i, name) in [c"beta", c"gamma_fn", c"delta", c"alpha"]
            .iter()
            .enumerate()
        {
            let qn =
                CString::new(format!("why-test::{}", name.to_str().unwrap()))
                    .unwrap();
            let node = Node {
                project: p.as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_ptr(),
                qualified_name: qn.as_ptr(),
                file_path: file.as_ptr(),
                start_line: if i == 3 { 4 } else { 1 },
                end_line: if i == 3 { 15 } else { 1 },
                ..Default::default()
            };
            ids[i] = cbm_store_upsert_node(s.0, &node);
            assert!(ids[i] > 0);
        }
        for (i, props) in [c"{\"line\":7}", c"{\"line\":13}", c"{\"line\":9}"]
            .iter()
            .enumerate()
        {
            let edge = StoreEdge {
                project: p.as_ptr(),
                source_id: ids[3],
                target_id: ids[i],
                kind: c"CALLS".as_ptr(),
                properties: props.as_ptr(),
                ..Default::default()
            };
            assert!(cbm_store_insert_edge(s.0, &edge) > 0);
        }
        let why = |i: usize, up| {
            response(cbm_atlas_why_json(
                s.0,
                p.as_ptr(),
                ids[i],
                ptr::null(),
                up,
            ))
        };
        let beta = why(0, true);
        let entries = beta["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], "alpha");
        let guards = entries[0]["guards"].as_array().unwrap();
        assert_eq!(guards.len(), 2);
        assert_eq!(guards[0]["cond"], "mode > 2");
        assert_eq!(guards[1]["cond"], "strict");
        assert!(guards[1].get("negated").is_none());
        let delta = why(2, true);
        let guards = delta["entries"][0]["guards"].as_array().unwrap();
        assert_eq!(guards.len(), 2);
        assert_eq!(guards[1]["negated"], true);
        assert_eq!(why(1, true)["entries"][0]["loop"], true);
        let down = why(3, false);
        assert_eq!(down["direction"], "down");
        assert_eq!(down["entries"].as_array().unwrap().len(), 3);
        let data = response(cbm_atlas_callsite_guards_json(
            s.0,
            p.as_ptr(),
            file.as_ptr(),
            7,
        ));
        assert_eq!(data["guards"].as_array().unwrap().len(), 2);
    }
}
const WHY_SAMPLE: &str = r#"void beta(void);
void gamma_fn(void);
void delta(void);
void alpha(int mode, int strict) {
    if (mode > 2) {
        if (strict) {
            beta();
        } else {
            delta();
        }
    }
    for (int i = 0; i < mode; i++) {
        gamma_fn();
    }
}
"#;
