//! The names of definitions that changed files have now and did not have
//! before, or the other way round. Other files that write one of them have to
//! be read again.

/// Nodes that no reference names, or that are found by their path instead.
fn has_name(label: &[u8]) -> bool {
    !matches!(
        label,
        b"File"
            | b"Folder"
            | b"Module"
            | b"Project"
            | b"Section"
            | b"DiagramElement"
            | b"Diagram"
    )
}

/// The name of a definition, and for a method also its type: a new method can
/// make a type of another file implement an interface.
fn names<'a>(
    label: &[u8],
    name: &'a [u8],
    qualified: &'a [u8],
) -> impl Iterator<Item = &'a [u8]> {
    let owner = qualified
        .len()
        .checked_sub(name.len() + 1)
        .filter(|_| label == b"Method")
        .and_then(|end| qualified[..end].rsplit(|&b| b == b'.').next());
    [Some(name), owner]
        .into_iter()
        .flatten()
        .filter(|name| !name.is_empty())
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{has_name, names};
    use crate::delta_patch_ffi::{cbm_gbuf_foreach_node, optional};
    use crate::delta_rows::Text;
    use crate::delta_rows_ffi::{Store, bytes, connection};
    use crate::go_results::mori_go_same_counts;
    use crate::lang_specs::lang;
    use crate::mcp_impact_graph::StoreRows;
    use crate::native_graph_buffer::Node as GraphNode;
    use crate::native_hash_table::{HashTable, cbm_ht_free, cbm_ht_get};
    use crate::store_api::{find_nodes_by_file, free_nodes};
    use crate::store_node_reads_ffi::cbm_store_find_variant_spans_by_file;
    use crate::store_rows::Node;
    use rusqlite::{Connection, OptionalExtension};
    use std::collections::{HashMap, HashSet};
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr::{null, null_mut};

    /// `CLOSURE_NAME_DEFINITION`.
    const DEFINITION: c_int = 1;

    /// Whether the file `?3` gave this name before. No row without a node, and
    /// null if no file defines it.
    const STORED: &str = "
     SELECT n.file_path = ?3 OR (SELECT MAX(f.file_path = ?3) FROM edges e
     CROSS JOIN nodes f ON f.id = e.source_id WHERE e.target_id = n.id
     AND e.type = 'DEFINES' AND f.label IN ('File', 'Module'))
     FROM nodes n WHERE n.project = ?1 AND n.qualified_name = ?2";

    /// `cbm_script_spans_t`.
    #[repr(C)]
    struct Spans {
        items: *mut c_void,
        count: c_int,
        capacity: c_int,
        failed: bool,
        node: *const GraphNode,
    }

    unsafe extern "C" {
        fn cbm_path_language(path: *const c_char) -> c_int;
        fn cbm_path_is_script(path: *const c_char) -> bool;
        fn cbm_lang_resolution_compatible(a: c_int, b: c_int) -> bool;
        fn cbm_script_spans_add(
            spans: *mut Spans,
            graph: *const c_void,
            node: *const GraphNode,
        );
        fn cbm_script_locals_finish(spans: *mut Spans) -> *mut HashTable;
        fn cbm_script_locals_of_gbuf(graph: *const c_void) -> *mut HashTable;
    }

    /// Records a name of `length` bytes.
    type Put = unsafe extern "C" fn(*mut c_void, *const c_char, usize, c_int);

    /// The functions inside another function. Another file cannot name them.
    struct Locals(*mut HashTable);

    impl Locals {
        fn has(&self, name: *const c_char) -> bool {
            // SAFETY: The set is alive and the name is terminated.
            !unsafe { cbm_ht_get(self.0, name) }.is_null()
        }
    }

    impl Drop for Locals {
        fn drop(&mut self) {
            // SAFETY: Nobody uses the set again.
            unsafe { cbm_ht_free(self.0) };
        }
    }

    /// The definitions of the changed and deleted files before the change.
    struct Definitions<'a> {
        db: Connection,
        project: &'a [u8],
        /// For each file its own nodes, then its places in all nodes: `shop.js`
        /// beside `shop.ts` shares them, and only one of the files owns a node.
        files: Vec<(*const c_char, [StoreRows<Node>; 2])>,
        /// By qualified name, with whether it was inside another function.
        /// Wrapping a function keeps its qualified name, but takes the name
        /// away from other files.
        stored: HashMap<&'a [u8], bool>,
        /// The properties of methods by qualified name.
        methods: HashMap<&'a [u8], *const c_char>,
        fresh: HashSet<Vec<u8>>,
    }

    impl Definitions<'_> {
        /// Whether the file gave this name before. Another file can have it,
        /// such as the variant for another system: then the name is new here,
        /// and both files are read. The built-in names of Python have one
        /// made-up file, so they are never new.
        fn is_stored(&self, name: &[u8], file: &[u8]) -> rusqlite::Result<bool> {
            if self.stored.contains_key(name) {
                return Ok(true);
            }
            let found = self
                .db
                .prepare_cached(STORED)?
                .query_row((Text(self.project), Text(name), Text(file)), |row| {
                    row.get::<_, Option<bool>>(0)
                })
                .optional()?;
            Ok(found.is_some_and(|by_file| by_file.unwrap_or(true)))
        }
    }

    /// Null if the index cannot be read.
    ///
    /// # Safety
    /// The store, the project and the paths stay alive until the end.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_definitions_open(
        store: Store,
        project: *const c_char,
        paths: *const *const c_char,
        count: c_int,
    ) -> *mut c_void {
        // SAFETY: the caller upholds it.
        unsafe { open(store, project, paths, count) }
            .map_or(null_mut(), |all| Box::into_raw(Box::new(all)).cast())
    }

    unsafe fn open<'a>(
        store: Store,
        project: *const c_char,
        paths: *const *const c_char,
        count: c_int,
    ) -> Option<Definitions<'a>> {
        let mut spans = Spans {
            items: null_mut(),
            count: 0,
            capacity: 0,
            failed: false,
            node: null(),
        };
        // SAFETY: the caller upholds it. The rows stay in place in `files`.
        unsafe {
            let read = |path: *const c_char| {
                let own = StoreRows::read(free_nodes, |rows, count| {
                    find_nodes_by_file(store, project, path, rows, count)
                });
                let shared = StoreRows::read(free_nodes, |rows, count| {
                    cbm_store_find_variant_spans_by_file(
                        store, project, path, rows, count,
                    )
                });
                Some((path, [own.ok()?, shared.ok()?]))
            };
            let files = (0..count as usize)
                .map(|i| read(*paths.add(i)))
                .collect::<Option<Vec<_>>>()?;
            let mut all = Definitions {
                db: connection(store)?,
                project: bytes(project),
                files,
                stored: HashMap::new(),
                methods: HashMap::new(),
                fresh: HashSet::new(),
            };
            let mut names = Vec::new();
            for (path, lists) in &all.files {
                for node in lists.iter().flat_map(|list| list.iter()) {
                    if let Some(name) = optional(node.qualified_name) {
                        names.push(node.qualified_name);
                        if bytes(node.label) == b"Method"
                            && !node.properties.is_null()
                        {
                            all.methods.insert(name, node.properties);
                        }
                    }
                    let node = GraphNode {
                        id: 0,
                        label: node.label,
                        name: null(),
                        qualified_name: node.qualified_name,
                        file_path: *path,
                        start_line: node.start_line,
                        end_line: node.end_line,
                        properties_json: null(),
                    };
                    cbm_script_spans_add(&mut spans, null(), &node);
                }
            }
            let locals = Locals(cbm_script_locals_finish(&mut spans));
            if locals.0.is_null() {
                return None;
            }
            all.stored = names
                .into_iter()
                .map(|name| (bytes(name), locals.has(name)))
                .collect();
            Some(all)
        }
    }

    struct Visit<'v, 'a> {
        all: &'v mut Definitions<'a>,
        locals: Locals,
        names: *mut c_void,
        go_methods: *mut c_void,
        put: Put,
        result: rusqlite::Result<()>,
    }

    impl Visit<'_, '_> {
        /// # Safety
        /// The node is alive, with terminated texts.
        unsafe fn node(&mut self, node: &GraphNode) -> rusqlite::Result<()> {
            // SAFETY: the caller upholds it.
            unsafe {
                let (Some(name), Some(label)) =
                    (optional(node.qualified_name), optional(node.label))
                else {
                    return Ok(());
                };
                if !has_name(label) {
                    return Ok(());
                }
                if !name.is_empty() {
                    self.all.fresh.insert(name.to_vec());
                }
                if label == b"Method" && is_changed_go(node, self.all) {
                    let put = self.put;
                    put(
                        self.go_methods,
                        node.qualified_name,
                        name.len(),
                        DEFINITION,
                    );
                }
                let is_local = self.locals.has(node.qualified_name);
                let is_scope_changed = self
                    .all
                    .stored
                    .get(name)
                    .is_some_and(|&was_local| was_local != is_local);
                if is_scope_changed
                    || !self.all.is_stored(name, bytes(node.file_path))?
                {
                    put_names(
                        self.put,
                        self.names,
                        label,
                        optional(node.name),
                        name,
                    );
                }
            }
            Ok(())
        }
    }

    /// A Go method with another number of values, or one that was a field.
    unsafe fn is_changed_go(node: &GraphNode, all: &Definitions) -> bool {
        // SAFETY: the node and the stored rows are alive.
        unsafe {
            !node.file_path.is_null()
                && cbm_path_language(node.file_path) == lang::GO
                && all.methods.get(bytes(node.qualified_name)).is_none_or(
                    |&stored| !mori_go_same_counts(stored, node.properties_json),
                )
        }
    }

    /// A node without a name gives none.
    unsafe fn put_names(
        put: Put,
        data: *mut c_void,
        label: &[u8],
        name: Option<&[u8]>,
        qualified: &[u8],
    ) {
        let Some(name) = name else { return };
        for name in names(label, name, qualified) {
            // SAFETY: C copies the text during the call.
            unsafe { put(data, name.as_ptr().cast(), name.len(), DEFINITION) };
        }
    }

    unsafe extern "C" fn visit(node: *const GraphNode, data: *mut c_void) {
        // SAFETY: the graph lends the node, and `data` is the visit below.
        unsafe {
            let visit = &mut *data.cast::<Visit>();
            if visit.result.is_ok() {
                visit.result = visit.node(&*node);
            }
        }
    }

    /// Gives the names in the graph of the changed files that are new to
    /// `names`, and the qualified names of Go methods with another number of
    /// values to `go_methods`. False if it cannot.
    ///
    /// # Safety
    /// `all` is from [`cbm_rust_definitions_open`], the graph is alive, and
    /// `put` takes both lists.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_definitions_fresh(
        all: *mut c_void,
        graph: *const c_void,
        names: *mut c_void,
        go_methods: *mut c_void,
        put: Put,
    ) -> bool {
        // SAFETY: the caller upholds it.
        unsafe {
            let locals = Locals(cbm_script_locals_of_gbuf(graph));
            if locals.0.is_null() {
                return false;
            }
            let mut state = Visit {
                all: &mut *all.cast::<Definitions>(),
                locals,
                names,
                go_methods,
                put,
                result: Ok(()),
            };
            cbm_gbuf_foreach_node(graph, Some(visit), (&raw mut state).cast());
            state.result.is_ok()
        }
    }

    /// Gives the names that the changed files do not have any more.
    ///
    /// # Safety
    /// As for [`cbm_rust_definitions_fresh`].
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_definitions_gone(
        all: *const c_void,
        names: *mut c_void,
        put: Put,
    ) {
        // SAFETY: the caller upholds it.
        unsafe {
            let all = &*all.cast::<Definitions>();
            for (path, [own, shared]) in &all.files {
                let nodes = own.iter().map(|node| (node, true));
                for (node, is_own) in
                    nodes.chain(shared.iter().map(|node| (node, false)))
                {
                    let (Some(name), Some(label)) =
                        (optional(node.qualified_name), optional(node.label))
                    else {
                        continue;
                    };
                    if has_name(label)
                        && !all.fresh.contains(name)
                        && (is_own || matters(*path, node.file_path))
                    {
                        put_names(put, names, label, optional(node.name), name);
                    }
                }
            }
        }
    }

    /// The name stays if another file has it too, but it can be nested there,
    /// or the callers in the language of this file lose it. The name of a file
    /// does not always tell its language.
    unsafe fn matters(path: *const c_char, other: *const c_char) -> bool {
        // SAFETY: both are null or terminated.
        unsafe {
            let language = cbm_path_language(path);
            let other = if other.is_null() {
                lang::COUNT
            } else {
                cbm_path_language(other)
            };
            cbm_path_is_script(path)
                || language == lang::COUNT
                || other == lang::COUNT
                || !cbm_lang_resolution_compatible(language, other)
        }
    }

    /// # Safety
    /// `all` is null or from [`cbm_rust_definitions_open`], and not used again.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_definitions_close(all: *mut c_void) {
        if !all.is_null() {
            // SAFETY: the caller upholds it.
            drop(unsafe { Box::from_raw(all.cast::<Definitions>()) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_also_gives_the_name_of_its_type() {
        for (label, name, qualified, expected) in [
            ("Function", "open", "shop.disk.open", "open"),
            ("Method", "Read", "shop.disk.File.Read", "Read File"),
            ("Method", "Read", "File.Read", "Read File"),
            ("Method", "Read", "Read", "Read"),
            ("Method", "Read", ".Read", "Read"),
            ("Method", "", "shop.File.", "File"),
            ("Class", "", "shop.File", ""),
        ] {
            let found: Vec<_> =
                names(label.as_bytes(), name.as_bytes(), qualified.as_bytes())
                    .collect();
            assert_eq!(found.join(&b' '), expected.as_bytes(), "{qualified}");
        }
        assert!(has_name(b"Class") && !has_name(b"Module"));
    }
}
