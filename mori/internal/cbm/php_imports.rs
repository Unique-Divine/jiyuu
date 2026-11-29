//! PHP namespace uses and expression imports from Mori's live Tree-sitter tree.

use std::borrow::Cow;
use std::ffi::{CStr, c_char, c_void};

use crate::native_imports::{
    Emit, Import, ImportKind, c_string_bytes, generic_path,
};
use crate::native_tree::{BorrowedNode as Node, RawNode};

const PATH_KINDS: [&CStr; 3] = [c"qualified_name", c"namespace_name", c"name"];

fn named_descendant<'tree>(
    root: Node<'tree>,
    kind: &CStr,
) -> Option<Node<'tree>> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == kind {
            return Some(node);
        }
        let start = pending.len();
        pending.extend(node.named_children());
        pending[start..].reverse();
    }
    None
}

fn use_kind(node: Node<'_>) -> ImportKind {
    node.unnamed_children()
        .find_map(|child| match child.kind().to_bytes() {
            b"function" => Some(ImportKind::Function),
            b"const" => Some(ImportKind::Const),
            _ => None,
        })
        .unwrap_or(ImportKind::Module)
}

struct Extractor<'source> {
    source: &'source [u8],
    context: *mut c_void,
    emit: Emit,
}

impl Extractor<'_> {
    fn row(&self, row: Import<'_>) {
        // SAFETY: The FFI entry point supplies a live context and synchronous sink.
        unsafe { row.emit(self.context, self.emit) };
    }

    fn use_clause(
        &self,
        clause: Node<'_>,
        group_prefix: Option<&[u8]>,
        kind: ImportKind,
    ) {
        let Some(path) = PATH_KINDS
            .into_iter()
            .find_map(|kind| named_descendant(clause, kind))
            .and_then(|path| path.text(self.source))
            .map(c_string_bytes)
            .filter(|path| !path.is_empty())
        else {
            return;
        };
        let path = match group_prefix {
            Some(prefix) => {
                let mut qualified =
                    Vec::with_capacity(prefix.len() + 1 + path.len());
                qualified.extend_from_slice(prefix);
                qualified.push(b'\\');
                qualified.extend_from_slice(path);
                Cow::Owned(qualified)
            }
            None => Cow::Borrowed(path),
        };
        let mut row = Import::module(&path);
        if let Some(alias) = clause.field(c"alias") {
            row.local = alias.text(self.source);
        }
        row.kind = if kind == ImportKind::Module {
            use_kind(clause)
        } else {
            kind
        };
        self.row(row);
    }

    fn use_declaration(&self, declaration: Node<'_>) {
        let kind = use_kind(declaration);
        if let Some(group) =
            named_descendant(declaration, c"namespace_use_group")
        {
            let prefix = declaration
                .named_children()
                .find(|child| PATH_KINDS.contains(&child.kind()))
                .and_then(|child| child.text(self.source))
                .map(c_string_bytes)
                .filter(|prefix| !prefix.is_empty());
            for clause in group.named_children().filter(|node| {
                matches!(
                    node.kind().to_bytes(),
                    b"namespace_use_group_clause" | b"namespace_use_clause"
                )
            }) {
                self.use_clause(clause, prefix, kind);
            }
            return;
        }

        let mut clauses = declaration
            .named_children()
            .filter(|child| child.kind() == c"namespace_use_clause")
            .peekable();
        if clauses.peek().is_none() {
            // Some grammars put the path directly under the declaration.
            self.use_clause(declaration, None, kind);
        }
        for clause in clauses {
            self.use_clause(clause, None, kind);
        }
    }
}

/// The caller keeps the tree, source, and output context live until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_php_extract_imports(
    root: RawNode,
    source: *const c_char,
    source_len: usize,
    context: *mut c_void,
    emit: Emit,
) {
    if root.is_null() || source.is_null() {
        return;
    }
    // SAFETY: The source and root borrow the caller's live file and tree.
    let source =
        unsafe { std::slice::from_raw_parts(source.cast(), source_len) };
    let root = unsafe { Node::from_root(&root) };
    let extractor = Extractor {
        source,
        context,
        emit,
    };
    for node in root.children() {
        match node.kind().to_bytes() {
            b"namespace_use_declaration" => extractor.use_declaration(node),
            b"expression_statement" => {
                if let Some(path) = generic_path(node, source) {
                    extractor.row(Import::module(path));
                }
            }
            _ => {}
        }
    }
}
