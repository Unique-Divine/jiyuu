//! Renamed named imports for the TypeScript resolver, from `import` and `require`.

use std::ffi::{CStr, c_char, c_void};

use crate::{
    native_tree::{BorrowedNode, RawNode, TreeCursor},
    node_helpers::cbm_node_text,
    require_names,
};

type EmitAlias = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char);

fn named_child<'tree>(
    node: BorrowedNode<'tree>,
    kind: &CStr,
) -> Option<BorrowedNode<'tree>> {
    node.children()
        .find(|child| child.is_named() && child.kind() == kind)
}

/// # Safety
/// The caller keeps the tree, matching source buffer, arena, and output
/// context live until collection returns. The callback may retain the alias
/// strings for the lifetime of the arena.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_collect_import_aliases(
    root: RawNode,
    arena: *mut c_void,
    source: *const c_char,
    context: *mut c_void,
    emit: EmitAlias,
) {
    // SAFETY: The C resolver supplies a live root after checking for a null node.
    let root = unsafe { BorrowedNode::from_root(&root) };
    let record = |name: BorrowedNode<'_>, alias: BorrowedNode<'_>| {
        // SAFETY: Both nodes belong to the source buffer, and the arena
        // owns the NUL-terminated copies until the caller releases it.
        let (exported, local) = unsafe {
            (
                cbm_node_text(arena, *name.as_raw(), source),
                cbm_node_text(arena, *alias.as_raw(), source),
            )
        };
        if exported.is_null() || local.is_null() {
            return;
        }
        // SAFETY: The arena returned non-null C strings for both nodes.
        let (exported_name, local_name) =
            unsafe { (CStr::from_ptr(exported), CStr::from_ptr(local)) };
        if exported_name != c"default" && exported_name != local_name {
            // SAFETY: The caller supplies the live output context and callback.
            unsafe { emit(context, local, exported) };
        }
    };
    for statement in root
        .children()
        .filter(|node| node.kind() == c"import_statement")
    {
        let Some(imports) = named_child(statement, c"import_clause")
            .and_then(|clause| named_child(clause, c"named_imports"))
        else {
            continue;
        };
        for specifier in imports
            .children()
            .filter(|node| node.kind() == c"import_specifier")
        {
            let (Some(name), Some(alias)) =
                (specifier.field(c"name"), specifier.field(c"alias"))
            else {
                continue;
            };
            if name.kind() == c"identifier" && alias.kind() == c"identifier" {
                record(name, alias);
            }
        }
    }
    // SAFETY: The source buffer holds at least the bytes of its own tree.
    let text = unsafe {
        std::slice::from_raw_parts(source.cast::<u8>(), root.range().end)
    };
    // Unlike `import`, `require(…)` can stand at any depth.
    if !text.windows(8).any(|bytes| bytes == b"require(") {
        return;
    }
    // SAFETY: The caller keeps the root's tree live through this walk.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    loop {
        let raw = cursor.node();
        // SAFETY: The cursor and its nodes borrow the live tree.
        let node = unsafe { BorrowedNode::from_root(&raw) };
        if node.kind() == c"variable_declarator" {
            for (name, alias) in require_names::names(node, text) {
                record(name, alias);
            }
        }
        if cursor.first_child() {
            continue;
        }
        while !cursor.next_sibling() {
            if !cursor.parent() {
                return;
            }
        }
    }
}
