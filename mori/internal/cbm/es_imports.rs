//! ES module and CommonJS imports from Mori's live Tree-sitter tree.

use std::ffi::{c_char, c_void};

use crate::native_imports::{
    Emit, Import, ImportKind, c_string_bytes, path_last, strip_quotes,
};
use crate::native_tree::{BorrowedNode as Node, RawNode, TreeCursor};
use crate::require_names::{self, Taken};

type ExtractStatic = unsafe extern "C" fn(*mut c_void, RawNode, bool) -> bool;

/// Whether `import(…)` stands in `typeof import(…)`, also with a member. The
/// grammar reads `f<typeof import(…)>()` as an ordinary `typeof`.
fn is_type(call: Node<'_>, source: &[u8]) -> bool {
    let mut parent = call.parent();
    while let Some(node) =
        parent.filter(|node| node.kind() == c"member_expression")
    {
        parent = node.parent();
    }
    parent.is_some_and(|node| {
        node.kind() == c"type_query"
            || node.kind() == c"unary_expression"
                && node
                    .text(source)
                    .is_some_and(|text| text.starts_with(b"typeof"))
    })
}

struct Extractor<'source> {
    source: &'source [u8],
    context: *mut c_void,
    emit: Emit,
    taken: Taken<'source>,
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
        let is_import = function.kind() == c"import";
        if !is_import
            && (function.kind() != c"identifier"
                || function.text(self.source).map(c_string_bytes)
                    != Some(b"require"))
        {
            return None;
        }
        let path = require_names::path(call, self.source)?;
        // The names of a template are known only when it runs, and
        // `typeof import(…)` is a type.
        if is_import
            && (path.windows(2).any(|pair| pair == b"${")
                || is_type(call, self.source))
        {
            return None;
        }
        let mut parent = call.parent();
        let mut awaited = false;
        while let Some(node) =
            parent.filter(|&node| require_names::is_wrapper(node))
        {
            awaited |= node.kind() == c"await_expression";
            parent = node.parent();
        }
        // Without `await`, the value is a promise and not the module.
        let parent = parent.filter(|_| awaited || !is_import);
        // `const { a } = require(…)` or, one level up, `const a = require(…).a`.
        let declarator = parent.and_then(|node| match node.kind().to_bytes() {
            b"variable_declarator" => Some(node),
            b"member_expression" => node
                .parent()
                .filter(|node| node.kind() == c"variable_declarator"),
            _ => None,
        });
        let names = declarator.map_or_else(Vec::new, |node| {
            require_names::names(node, self.source)
        });
        if !names.is_empty() {
            let module = path_last(path);
            let is_taken = |member, local| {
                self.taken.is(local, call, Some(member), self.source)
            };
            let has_import =
                names.iter().any(|&(member, local)| is_taken(member, local));
            // A receiver often has the name of the module: after
            // `const { Linter } = require('./linter')`, `linter.verify()`.
            // `import()` is used like an `import` statement, which gives only
            // the names.
            let is_named = if is_import {
                has_import
            } else {
                self.taken.has(module)
            };
            if !is_named {
                self.emit(Import {
                    local: Some(if is_import { b"" } else { module }),
                    local_name_synthesized: true,
                    ..Import::module(path)
                });
            }
            for (member, local) in names {
                if !is_taken(member, local) {
                    continue;
                }
                let (member, local) =
                    (member.text(self.source), local.text(self.source));
                let is_default = member == Some(b"default");
                self.emit(Import {
                    local,
                    member: member.filter(|_| !is_default),
                    is_default,
                    ..Import::module(path)
                });
            }
            return Some(());
        }
        let declared = parent
            .filter(|node| node.kind() == c"variable_declarator")
            .filter(|node| {
                !is_import
                    || node.field(c"name").is_some_and(|name| {
                        self.taken.is(name, call, None, self.source)
                    })
            })
            .and_then(|node| self.identifier_field(node, c"name"));
        let (name, synthesized) = match declared {
            Some(name) => (name, false),
            // No variable has the module, or its name has other meanings.
            None if is_import => (&b""[..], true),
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
    // SAFETY: The caller keeps the root's tree live until this returns.
    let tree = unsafe { Node::from_root(&root) };
    Extractor {
        source,
        context,
        emit,
        taken: Taken::new(tree, source),
    }
    .walk(&root, extract_static, ts_static);
}
