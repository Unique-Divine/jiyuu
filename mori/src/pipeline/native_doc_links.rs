//! Native graph lookups and input records shared by document resolvers.

use crate::native_graph_buffer::{
    Node, cbm_gbuf_find_by_label, cbm_gbuf_find_by_name, cbm_gbuf_find_by_qn,
    cbm_pipeline_file_node,
};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

pub(crate) const PATH_CAP: usize = 1024;
const INCLUDE_FILE_MAX: usize = 8 * 1024 * 1024;

unsafe extern "C" {
    fn cbm_doclink_md_folder(
        md: *const c_void,
        path: *const c_char,
    ) -> *const Node;
    fn cbm_doclink_md_segment(
        md: *const c_void,
        path: *const c_char,
        first: u32,
        last: u32,
        member: *const c_char,
    ) -> *const Node;
    fn cbm_doclink_md_region(
        md: *const c_void,
        path: *const c_char,
        text: *const c_char,
        text_len: usize,
        first: u32,
        last: u32,
    ) -> *const Node;
    fn cbm_doclink_md_test_path(path: *const c_char) -> bool;
    fn cbm_fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE;
}

#[repr(C)]
pub(crate) struct BuildFile {
    pub(crate) path: *const c_char,
    pub(crate) scope: *const c_char,
    pub(crate) run_file: c_int,
}

// Layout and discriminants come from cbm_doclink_outcome_t in doc_links.h.
#[repr(C)]
pub(crate) struct Outcome {
    kind: c_int,
    target: *const Node,
    exact: bool,
    reason: c_int,
    first: u32,
    last: u32,
}

#[repr(i32)]
pub(crate) enum Reason {
    Missing = 0,
    Ambiguous = 1,
    TestOnly = 3,
    GraphGap = 5,
    Unparseable = 6,
}

impl Outcome {
    pub(crate) const LOCAL: Self = Self {
        kind: 2,
        target: ptr::null(),
        exact: false,
        reason: 0,
        first: 0,
        last: 0,
    };

    pub(crate) fn unresolved(reason: Reason) -> Self {
        Self {
            kind: 1,
            reason: reason as c_int,
            ..Self::LOCAL
        }
    }

    pub(crate) fn edge(node: &Node, exact: bool, first: u32, last: u32) -> Self {
        Self {
            kind: 0,
            target: node,
            exact,
            first,
            last,
            ..Self::LOCAL
        }
    }

    pub(crate) fn exact(node: &Node) -> Self {
        Self::edge(node, true, 0, 0)
    }
}

pub(crate) struct Graph {
    raw: *const c_void,
    md: *const c_void,
}

pub(crate) unsafe fn bytes<'a>(value: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: The caller supplies either NULL or a live C string.
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) }.to_bytes())
}

pub(crate) fn c_string(value: &[u8]) -> CString {
    CString::new(value).expect("doc-link strings contain no embedded NUL")
}

impl Graph {
    /// # Safety
    /// The graph must be live and immutable during lookups. Markdown lookups
    /// also require a live Markdown index for that graph.
    pub(crate) unsafe fn new(raw: *const c_void, md: *const c_void) -> Self {
        Self { raw, md }
    }

    pub(crate) fn by_label(&self, label: &CStr) -> impl Iterator<Item = &Node> {
        self.nodes(label, cbm_gbuf_find_by_label)
    }

    pub(crate) fn by_name(&self, name: &[u8]) -> impl Iterator<Item = &Node> {
        self.nodes(&c_string(name), cbm_gbuf_find_by_name)
    }

    fn nodes(
        &self,
        key: &CStr,
        find: unsafe extern "C" fn(
            *const c_void,
            *const c_char,
            *mut *const *const Node,
            *mut c_int,
        ) -> c_int,
    ) -> impl Iterator<Item = &Node> + use<'_> {
        let mut nodes = ptr::null();
        let mut count = 0;
        // SAFETY: The graph and its lookup arrays are read-only during resolution.
        let nodes = unsafe {
            if find(self.raw, key.as_ptr(), &mut nodes, &mut count) == 0
                && count > 0
            {
                slice::from_raw_parts(nodes, count as usize)
            } else {
                &[]
            }
        };
        nodes.iter().map(|&node| {
            // SAFETY: Every entry in a successful lookup points to a graph node.
            unsafe { &*node }
        })
    }

    pub(crate) fn by_qn(&self, name: &[u8]) -> Option<&Node> {
        // SAFETY: The graph is live and does not keep the lookup key.
        unsafe {
            cbm_gbuf_find_by_qn(self.raw, c_string(name).as_ptr()).as_ref()
        }
    }

    pub(crate) fn file(&self, project: &CStr, path: &[u8]) -> Option<&Node> {
        // SAFETY: The graph is live and does not keep the lookup keys.
        unsafe {
            cbm_pipeline_file_node(
                self.raw,
                project.as_ptr(),
                c_string(path).as_ptr(),
            )
            .as_ref()
        }
    }

    pub(crate) fn folder(&self, path: &[u8]) -> Option<&Node> {
        // SAFETY: The Markdown index is live and does not keep the lookup key.
        unsafe {
            cbm_doclink_md_folder(self.md, c_string(path).as_ptr()).as_ref()
        }
    }

    pub(crate) fn segment(
        &self,
        path: &[u8],
        first: u32,
        last: u32,
    ) -> Option<&Node> {
        // SAFETY: The Markdown index is live and does not keep the lookup key.
        unsafe {
            cbm_doclink_md_segment(
                self.md,
                c_string(path).as_ptr(),
                first,
                last,
                ptr::null(),
            )
            .as_ref()
        }
    }
    pub(crate) fn region(
        &self,
        path: &[u8],
        text: &[u8],
        first: u32,
        last: u32,
    ) -> Option<&Node> {
        // SAFETY: The index borrows path and text for the duration of this call.
        unsafe {
            cbm_doclink_md_region(
                self.md,
                c_string(path).as_ptr(),
                text.as_ptr().cast(),
                text.len(),
                first,
                last,
            )
            .as_ref()
        }
    }
}

pub(crate) fn path(node: &Node) -> &[u8] {
    // SAFETY: A graph node lends its strings for the same lifetime as the node.
    unsafe { bytes(node.file_path) }.unwrap_or_default()
}

pub(crate) fn label(node: &Node) -> &[u8] {
    // SAFETY: A graph node lends its strings for the same lifetime as the node.
    unsafe { bytes(node.label) }.unwrap_or_default()
}

pub(crate) fn qn(node: &Node) -> &[u8] {
    // SAFETY: A graph node lends its strings for the same lifetime as the node.
    unsafe { bytes(node.qualified_name) }.unwrap_or_default()
}

pub(crate) fn test_path(node: &Node) -> bool {
    // SAFETY: The graph owns a valid path string, if present.
    unsafe { cbm_doclink_md_test_path(node.file_path) }
}

pub(crate) fn split_last(value: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let pos = value.iter().rposition(|&b| b == delimiter)?;
    Some((&value[..pos], &value[pos + 1..]))
}

pub(crate) fn split_first(
    value: &[u8],
    delimiter: u8,
) -> Option<(&[u8], &[u8])> {
    let pos = value.iter().position(|&b| b == delimiter)?;
    Some((&value[..pos], &value[pos + 1..]))
}

pub(crate) fn dirname(path: &[u8]) -> &[u8] {
    split_last(path, b'/').map_or(b"", |(dir, _)| dir)
}

pub(crate) fn trunc(value: &[u8], capacity: usize) -> &[u8] {
    &value[..value.len().min(capacity - 1)]
}

pub(crate) fn bounded(parts: &[&[u8]], capacity: usize) -> Vec<u8> {
    let mut value = parts.concat();
    value.truncate(capacity - 1);
    value
}

pub(crate) fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub(crate) fn read_include(repo: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let absolute = c_string(&bounded(&[repo, b"/", path], PATH_CAP * 2));
    // SAFETY: The path and mode are live C strings.
    let file = unsafe { cbm_fopen(absolute.as_ptr(), c"rb".as_ptr()) };
    if file.is_null() {
        return None;
    }
    let mut text = vec![0; INCLUDE_FILE_MAX];
    // SAFETY: file is open and the buffer holds at least INCLUDE_FILE_MAX writable bytes.
    let len = unsafe {
        let len = libc::fread(text.as_mut_ptr().cast(), 1, text.len(), file);
        libc::fclose(file);
        len
    };
    text.truncate(len);
    Some(text)
}
