//! ES module and CommonJS imports from Mori's live Tree-sitter tree.

use std::ffi::{c_char, c_void};

use crate::native_imports::{
    Emit, Import, ImportKind, c_string_bytes, path_last, strip_quotes,
};
use crate::native_tree::{BorrowedNode as Node, RawNode, TreeCursor};

type ExtractStatic = unsafe extern "C" fn(*mut c_void, RawNode, bool) -> bool;

struct Extractor<'source> {
    source: &'source [u8],
    context: *mut c_void,
    emit: Emit,
}

impl<'source> Extractor<'source> {
    fn path(&self, node: Node<'_>) -> Option<&'source [u8]> {
        node.text(self.source)
            .map(strip_quotes)
            .filter(|path| !path.is_empty())
    }

    fn emit(&self, import: Import<'source>) {
        // SAFETY: The FFI entry point supplies a live context and callback.
        unsafe { import.emit(self.context, self.emit) }
    }

    fn commonjs_require(&self, call: Node<'_>) -> Option<()> {
        call.indexed_children().nth(1)?;
        let function = call
            .field(c"function")
            .or_else(|| call.indexed_children().next())?;
        if function.kind() != c"identifier"
            || function.text(self.source).map(c_string_bytes) != Some(b"require")
        {
            return None;
        }
        let argument =
            call.field(c"arguments")?.named_children().find(|arg| {
                matches!(
                    arg.kind().to_bytes(),
                    b"string" | b"string_literal" | b"template_string"
                )
            })?;
        let path = self.path(argument)?;
        let parent = call.parent();
        let names = parent.map_or_else(Vec::new, |node| self.taken_names(node));
        if !names.is_empty() {
            for (member, local) in names {
                self.emit(Import {
                    path,
                    local: Some(local),
                    member: Some(member),
                    is_default: false,
                    local_name_synthesized: false,
                    kind: ImportKind::Module,
                });
            }
            return Some(());
        }
        let declared = parent
            .filter(|node| node.kind() == c"variable_declarator")
            .and_then(|node| self.identifier_field(node, c"name"));
        let (name, synthesized) = match declared {
            Some(name) => (name, false),
            None => {
                let name = path_last(path);
                let bound =
                    parent.and_then(|node| self.require_bound_name(node));
                (name, bound.map(c_string_bytes) != Some(name))
            }
        };
        self.emit(Import {
            path,
            local: Some(name),
            member: None,
            is_default: false,
            local_name_synthesized: synthesized,
            kind: ImportKind::Module,
        });
        Some(())
    }

    /// The names a declaration takes out of `require(…)`, each as the exported
    /// and the local one: `const { a, b: c } = require(…)` or
    /// `const c = require(…).b`.
    fn taken_names(
        &self,
        parent: Node<'_>,
    ) -> Vec<(&'source [u8], &'source [u8])> {
        let text = |node: Node<'_>| node.text(self.source);
        if parent.kind() == c"member_expression" {
            let member = parent.field(c"property").and_then(text);
            let local = parent
                .parent()
                .filter(|node| node.kind() == c"variable_declarator")
                .and_then(|node| self.identifier_field(node, c"name"));
            return member.zip(local).into_iter().collect();
        }
        let Some(pattern) = parent
            .field(c"name")
            .filter(|_| parent.kind() == c"variable_declarator")
            .filter(|name| name.kind() == c"object_pattern")
        else {
            return Vec::new();
        };
        // `{ a = 1 }` and `{ a: b = 1 }` wrap the name together with its default.
        let bare = |node: Node<'_>| {
            let name = match node.kind().to_bytes() {
                b"object_assignment_pattern" | b"assignment_pattern" => {
                    node.field(c"left").and_then(text)
                }
                b"shorthand_property_identifier_pattern" | b"identifier" => {
                    text(node)
                }
                _ => None,
            };
            name.filter(|name| {
                !name.starts_with(b"{") && !name.starts_with(b"[")
            })
        };
        pattern
            .named_children()
            .filter_map(|entry| {
                if entry.kind() == c"pair_pattern" {
                    let key = entry
                        .field(c"key")
                        .filter(|key| key.kind() == c"property_identifier");
                    return key
                        .and_then(text)
                        .zip(entry.field(c"value").and_then(bare));
                }
                let name = bare(entry)?;
                Some((name, name))
            })
            .collect()
    }

    fn identifier_field(
        &self,
        node: Node<'_>,
        field: &std::ffi::CStr,
    ) -> Option<&'source [u8]> {
        let name = node.field(field)?;
        (name.kind() == c"identifier")
            .then(|| name.text(self.source))
            .flatten()
    }

    fn require_bound_name(&self, parent: Node<'_>) -> Option<&'source [u8]> {
        match parent.kind().to_bytes() {
            b"assignment_expression" => self.identifier_field(parent, c"left"),
            b"member_expression" => {
                let declarator = parent
                    .parent()
                    .filter(|node| node.kind() == c"variable_declarator")?;
                self.identifier_field(declarator, c"name")
            }
            _ => None,
        }
    }

    fn walk(
        &self,
        root: &RawNode,
        extract_static: ExtractStatic,
        ts_static: bool,
    ) {
        // SAFETY: The FFI caller keeps the root's tree live through this walk.
        let mut cursor = unsafe { TreeCursor::new(*root) };
        loop {
            let raw = cursor.node();
            // SAFETY: The cursor and its nodes borrow the live tree.
            let node = unsafe { Node::from_root(&raw) };
            let consumed = match node.kind().to_bytes() {
                // SAFETY: The callback borrows the same context and live tree.
                b"import_statement" => unsafe {
                    extract_static(self.context, raw, ts_static)
                },
                b"export_statement" => {
                    if let Some(path) = node
                        .field(c"source")
                        .and_then(|source| self.path(source))
                    {
                        self.emit(Import {
                            path,
                            local: Some(path_last(path)),
                            member: None,
                            is_default: false,
                            local_name_synthesized: true,
                            kind: ImportKind::Module,
                        });
                    }
                    false
                }
                b"call_expression" => self.commonjs_require(node).is_some(),
                _ => false,
            };
            if !consumed && cursor.first_child() {
                continue;
            }
            while !cursor.next_sibling() {
                if !cursor.parent() {
                    return;
                }
            }
        }
    }
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_es_extract_imports(
    root: RawNode,
    source: *const c_char,
    source_len: usize,
    context: *mut c_void,
    emit: Emit,
    extract_static: ExtractStatic,
    ts_static: bool,
) {
    if root.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The caller supplies the original buffer, including for embedded trees.
    let source =
        unsafe { std::slice::from_raw_parts(source.cast(), source_len) };
    Extractor {
        source,
        context,
        emit,
    }
    .walk(&root, extract_static, ts_static);
}
