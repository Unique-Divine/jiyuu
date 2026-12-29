//! Layouts shared by store.h readers and traversal results.
use std::ffi::c_char;
pub(super) type Text = *const c_char;
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct Node {
    pub id: i64,
    pub project: Text,
    pub label: Text,
    pub name: Text,
    pub qualified_name: Text,
    pub file_path: Text,
    pub start_line: i32,
    pub end_line: i32,
    pub properties: Text,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct Hop {
    pub node: Node,
    pub hop: i32,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct EdgeInfo {
    pub from_name: Text,
    pub to_name: Text,
    pub kind: Text,
    pub confidence: f64,
    pub source_id: i64,
    pub target_id: i64,
    pub properties: Text,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub id: i64,
    pub project: Text,
    pub source: i64,
    pub target: i64,
    pub kind: Text,
    pub props: Text,
}
