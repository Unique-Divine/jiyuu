//! The nodes of files and folders, and the edges between them.

use std::collections::HashSet;
use std::ffi::{CStr, CString};

/// The most bytes that the properties of a file take. Longer ones are cut.
const PROPERTY_BYTES: usize = 255;

trait Graph {
    /// None if the name is too long. Such a folder has no node.
    fn folder_name(&self, folder: &[u8]) -> Option<CString>;
    fn file_name(&self, path: &[u8]) -> Option<CString>;
    fn add(
        &mut self,
        label: &CStr,
        name: &[u8],
        qualified_name: Option<&CStr>,
        path: &[u8],
        properties: &[u8],
    );
    /// Adds an edge if both nodes exist.
    fn connect(&mut self, kind: &CStr, from: Option<&CStr>, to: Option<&CStr>);
}

/// The folder of a path, which is empty at the top, and the last part.
fn split(path: &[u8]) -> (&[u8], &[u8]) {
    match path.iter().rposition(|&b| b == b'/') {
        Some(at) => (&path[..at], &path[at + 1..]),
        None => (b"", path),
    }
}

fn add_folder(graph: &mut impl Graph, folder: &[u8]) -> Option<CString> {
    let name = graph.folder_name(folder);
    let last = split(folder).1;
    graph.add(c"Folder", last, name.as_deref(), folder, b"{}");
    name
}

/// Adds the files, their folders and the edges that contain them. `root` is the
/// node of the top level. Without it, the top level gets no edges. The order
/// decides the ids of the nodes.
fn add_structure<'a>(
    graph: &mut impl Graph,
    root: Option<&CStr>,
    paths: impl Iterator<Item = &'a [u8]>,
) {
    let mut seen = HashSet::new();
    for path in paths {
        let (folder, name) = split(path);
        let file = graph.file_name(path);
        let dot = name.iter().rposition(|&b| b == b'.');
        let extension = &name[dot.unwrap_or(name.len())..];
        let mut properties = [b"{\"extension\":\"", extension, b"\"}"].concat();
        properties.truncate(PROPERTY_BYTES);
        graph.add(c"File", name, file.as_deref(), path, &properties);

        let mut child = folder;
        while !child.is_empty() && seen.insert(child) {
            let child_name = add_folder(graph, child);
            let parent = split(child).0;
            // The edge needs the parent now, whatever file comes first.
            let parent_name = if parent.is_empty() {
                root.map(CStr::to_owned)
            } else {
                add_folder(graph, parent)
            };
            graph.connect(
                c"CONTAINS_FOLDER",
                parent_name.as_deref(),
                child_name.as_deref(),
            );
            child = parent;
        }
        let holder = if folder.is_empty() {
            root.map(CStr::to_owned)
        } else {
            graph.folder_name(folder)
        };
        graph.connect(c"CONTAINS_FILE", holder.as_deref(), file.as_deref());
    }
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Graph, add_structure};
    use crate::delta_rows_ffi::bytes;
    use crate::native_graph_buffer::{
        cbm_gbuf_find_by_qn, cbm_gbuf_insert_edge, cbm_gbuf_upsert_node,
    };
    use crate::pkgmap::FileInfo;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr::null;

    unsafe extern "C" {
        fn cbm_pkgmap_file_at(
            files: *const FileInfo,
            index: c_int,
            path: *mut *const c_char,
        ) -> *const c_char;
        fn cbm_stem_marks_folder_qn(
            marks: *const c_void,
            project: *const c_char,
            folder: *const c_char,
            out: *mut c_char,
            size: usize,
        ) -> *const c_char;
        fn cbm_pipeline_fqn_compute(
            project: *const c_char,
            path: *const c_char,
            name: *const c_char,
        ) -> *mut c_char;
        fn free(text: *mut c_void);
    }

    struct Buffer {
        graph: *mut c_void,
        project: *const c_char,
        marks: *const c_void,
    }

    fn terminated(text: &[u8]) -> CString {
        CString::new(text).expect("the text comes from C")
    }

    fn pointer(text: Option<&CStr>) -> *const c_char {
        text.map_or(null(), CStr::as_ptr)
    }

    impl Graph for Buffer {
        fn folder_name(&self, folder: &[u8]) -> Option<CString> {
            let mut out = [0; 8192];
            // SAFETY: C lends the marks and the project. The name is in `out`.
            unsafe {
                let name = cbm_stem_marks_folder_qn(
                    self.marks,
                    self.project,
                    terminated(folder).as_ptr(),
                    out.as_mut_ptr(),
                    out.len(),
                );
                (!name.is_null()).then(|| CStr::from_ptr(name).to_owned())
            }
        }

        fn file_name(&self, path: &[u8]) -> Option<CString> {
            // SAFETY: the result is null or a string that this call owns.
            unsafe {
                let name = cbm_pipeline_fqn_compute(
                    self.project,
                    terminated(path).as_ptr(),
                    c"__file__".as_ptr(),
                );
                let copy =
                    (!name.is_null()).then(|| CStr::from_ptr(name).to_owned());
                free(name.cast());
                copy
            }
        }

        fn add(
            &mut self,
            label: &CStr,
            name: &[u8],
            qualified_name: Option<&CStr>,
            path: &[u8],
            properties: &[u8],
        ) {
            // SAFETY: the graph copies the texts, and it accepts a null name.
            unsafe {
                cbm_gbuf_upsert_node(
                    self.graph,
                    label.as_ptr(),
                    terminated(name).as_ptr(),
                    pointer(qualified_name),
                    terminated(path).as_ptr(),
                    0,
                    0,
                    terminated(properties).as_ptr(),
                );
            }
        }

        fn connect(
            &mut self,
            kind: &CStr,
            from: Option<&CStr>,
            to: Option<&CStr>,
        ) {
            let (Some(from), Some(to)) = (from, to) else {
                return;
            };
            // SAFETY: only the ids of the nodes are read, before the write.
            unsafe {
                let id = |name: &CStr| {
                    cbm_gbuf_find_by_qn(self.graph, name.as_ptr())
                        .as_ref()
                        .map(|node| node.id)
                };
                if let (Some(from), Some(to)) = (id(from), id(to)) {
                    cbm_gbuf_insert_edge(
                        self.graph,
                        from,
                        to,
                        kind.as_ptr(),
                        c"{}".as_ptr(),
                    );
                }
            }
        }
    }

    /// `root` can be null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_add_file_structure(
        project: *const c_char,
        graph: *mut c_void,
        root: *const c_char,
        marks: *const c_void,
        files: *const FileInfo,
        count: c_int,
    ) {
        let mut buffer = Buffer {
            graph,
            project,
            marks,
        };
        // SAFETY: C lends the files, the marks and all texts for this call, and
        // nobody else uses the graph.
        unsafe {
            let paths = (0..count).filter_map(|index| {
                let mut absolute = null();
                let path = cbm_pkgmap_file_at(files, index, &mut absolute);
                (!path.is_null()).then(|| bytes(path))
            });
            let root = (!root.is_null()).then(|| CStr::from_ptr(root));
            add_structure(&mut buffer, root, paths);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(Vec<String>);

    fn text(name: Option<&CStr>) -> &str {
        name.map_or("none", |name| name.to_str().unwrap())
    }

    impl Graph for Log {
        fn folder_name(&self, folder: &[u8]) -> Option<CString> {
            (folder != b"long").then(|| CString::new(folder).unwrap())
        }
        fn file_name(&self, path: &[u8]) -> Option<CString> {
            CString::new([path, b"!"].concat()).ok()
        }
        fn add(
            &mut self,
            label: &CStr,
            name: &[u8],
            qualified_name: Option<&CStr>,
            _path: &[u8],
            properties: &[u8],
        ) {
            let [name, properties] = [name, properties]
                .map(|text| String::from_utf8_lossy(text).into_owned());
            self.0.push(format!(
                "{} {name} {} {properties}",
                label.to_str().unwrap(),
                text(qualified_name)
            ));
        }
        fn connect(
            &mut self,
            kind: &CStr,
            from: Option<&CStr>,
            to: Option<&CStr>,
        ) {
            self.0.push(format!(
                "{} {} {}",
                kind.to_str().unwrap(),
                text(from),
                text(to)
            ));
        }
    }

    fn log(root: Option<&CStr>, paths: &[&str]) -> Vec<String> {
        let mut log = Log::default();
        add_structure(&mut log, root, paths.iter().map(|path| path.as_bytes()));
        log.0
    }

    #[test]
    fn folders_come_once_and_up_to_the_root() {
        assert_eq!(
            log(Some(c"root"), &["a/b/x.py", "a/y", "z.tar.gz"]),
            [
                r#"File x.py a/b/x.py! {"extension":".py"}"#,
                "Folder b a/b {}",
                "Folder a a {}",
                "CONTAINS_FOLDER a a/b",
                "Folder a a {}",
                "CONTAINS_FOLDER root a",
                "CONTAINS_FILE a/b a/b/x.py!",
                r#"File y a/y! {"extension":""}"#,
                "CONTAINS_FILE a a/y!",
                r#"File z.tar.gz z.tar.gz! {"extension":".gz"}"#,
                "CONTAINS_FILE root z.tar.gz!",
            ]
        );
    }

    #[test]
    fn a_repair_has_no_root_and_a_long_folder_no_name() {
        assert_eq!(
            log(None, &["long/x"])[1..],
            [
                "Folder long none {}",
                "CONTAINS_FOLDER none none",
                "CONTAINS_FILE none long/x!",
            ]
        );
    }

    #[test]
    fn long_properties_are_cut() {
        let path = format!("x.{}", "e".repeat(400));
        let entry = &log(None, &[&path])[0];
        let properties = entry.split_once("! ").unwrap().1;
        assert_eq!(properties.len(), PROPERTY_BYTES);
    }
}
