//! ES module and CommonJS imports from Mori's live Tree-sitter tree.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void};

use crate::native_imports::{
    Emit, Import, ImportKind, c_string_bytes, path_last, strip_quotes,
};
use crate::native_tree::{BorrowedNode as Node, RawNode, TreeCursor};

type ExtractStatic = unsafe extern "C" fn(*mut c_void, RawNode, bool) -> bool;

/// A name taken out of `require(…)`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Taken<'source> {
    path: &'source [u8],
    member: &'source [u8],
    local: &'source [u8],
}

struct Extractor<'source> {
    source: &'source [u8],
    context: *mut c_void,
    emit: Emit,
    taken: RefCell<Vec<Taken<'source>>>,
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
        // `const { a } = require(…)` or, one level up, `const a = require(…).a`.
        let declarator = parent.and_then(|node| match node.kind().to_bytes() {
            b"variable_declarator" => Some(node),
            b"member_expression" => node
                .parent()
                .filter(|node| node.kind() == c"variable_declarator"),
            _ => None,
        });
        let names = declarator.map_or_else(Vec::new, |node| {
            crate::require_names::names(node, self.source)
        });
        if !names.is_empty() {
            let text = |node: Node<'_>| node.text(self.source);
            self.taken.borrow_mut().extend(names.into_iter().filter_map(
                |(member, local)| {
                    let (member, local) = (text(member)?, text(local)?);
                    Some(Taken {
                        path,
                        member,
                        local,
                    })
                },
            ));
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

    /// An import counts for the whole file, a `const` only in its block. A name
    /// that the file takes from several places therefore binds nothing: each
    /// such row only records its module.
    fn emit_taken(&self) {
        let taken = self.taken.borrow();
        let mut first = HashMap::new();
        let mut several = HashSet::new();
        for name in taken.iter() {
            if *first.entry(name.local).or_insert(name) != name {
                several.insert(name.local);
            }
        }
        for name in taken.iter() {
            let one = !several.contains(name.local);
            self.emit(Import {
                path: name.path,
                local: Some(if one {
                    name.local
                } else {
                    path_last(name.path)
                }),
                member: one.then_some(name.member),
                is_default: false,
                local_name_synthesized: !one,
                kind: ImportKind::Module,
            });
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
    let extractor = Extractor {
        source,
        context,
        emit,
        taken: RefCell::default(),
    };
    extractor.walk(&root, extract_static, ts_static);
    extractor.emit_taken();
}
