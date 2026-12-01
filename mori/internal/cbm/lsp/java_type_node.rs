//! Parse Java type nodes into the resolver's arena-owned type records.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_slice, cbm_type_unknown,
};
use crate::native_tree::{BorrowedNode, RawNode};

const MAX_TYPE_ARGUMENTS: usize = 16;

#[repr(C)]
pub(crate) struct JavaContext {
    _opaque: [u8; 0],
}

type Arena = *mut c_void;

// The PHP name module declares cbm_arena_sprintf with a typed `*mut Arena` and
// a `*mut c_char` result; this module keeps the untyped arena pointer. Both
// name the same C function and pass pointers, so the ABI is identical.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    pub(crate) fn cbm_java_type_node_text(
        ctx: *mut JavaContext,
        node: &RawNode,
    ) -> *const c_char;
    fn cbm_java_type_is_registered(
        ctx: *const JavaContext,
        name: *const c_char,
    ) -> bool;
    pub(crate) fn cbm_java_named_type_name(ty: Type) -> *const c_char;
    pub(crate) fn java_resolve_type_name(
        ctx: *mut JavaContext,
        name: *const c_char,
    ) -> *const c_char;
    pub(crate) fn cbm_arena_strndup(
        arena: Arena,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
    pub(crate) fn cbm_arena_sprintf(
        arena: Arena,
        format: *const c_char,
        ...
    ) -> *const c_char;
    fn cbm_type_type_param(arena: Arena, name: *const c_char) -> Type;
    pub(crate) fn cbm_type_template(
        arena: Arena,
        name: *const c_char,
        args: *const Type,
        count: c_int,
    ) -> Type;
    pub(crate) fn cbm_ffi_mark_written(address: *const c_void, size: usize);
}

struct TypeParser {
    ctx: *mut JavaContext,
    arena: Arena,
}

// A parser lives only for the native call that lends it the context, arena,
// and tree. Type constructors copy strings and template arguments into the arena.
impl TypeParser {
    fn text(&self, node: BorrowedNode<'_>) -> *const c_char {
        // SAFETY: The node belongs to the tree parsed from the context's source.
        unsafe { cbm_java_type_node_text(self.ctx, node.as_raw()) }
    }

    fn parse(&self, node: Option<BorrowedNode<'_>>) -> Type {
        // SAFETY: The parser has a live context and arena, and all nodes here
        // borrow the caller's tree. Non-null text pointers are arena C strings.
        unsafe {
            let Some(node) = node else {
                return cbm_type_unknown();
            };
            match node.kind().to_bytes() {
                b"void_type" => cbm_type_builtin(self.arena, c"void".as_ptr()),
                b"boolean_type" => {
                    cbm_type_builtin(self.arena, c"boolean".as_ptr())
                }
                b"integral_type" | b"floating_point_type" => {
                    let text = self.text(node);
                    cbm_type_builtin(
                        self.arena,
                        if text.is_null() {
                            c"int".as_ptr()
                        } else {
                            text
                        },
                    )
                }
                b"generic_type" => self.generic(node),
                b"array_type" => {
                    let element = node
                        .field(c"element")
                        .or_else(|| node.named_children().next());
                    cbm_type_slice(self.arena, self.parse(element))
                }
                b"wildcard" => self.parse(node.named_children().last()),
                b"type_parameter" => {
                    let name = node
                        .named_children()
                        .next()
                        .map_or(null(), |child| self.text(child));
                    if name.is_null() {
                        cbm_type_unknown()
                    } else {
                        cbm_type_type_param(self.arena, name)
                    }
                }
                kind => {
                    let text = self.text(node);
                    if text.is_null() {
                        return cbm_type_unknown();
                    }
                    let name = match kind {
                        b"type_identifier" => {
                            let resolved =
                                java_resolve_type_name(self.ctx, text);
                            if resolved.is_null() { text } else { resolved }
                        }
                        b"scoped_type_identifier" => self.scoped_name(text),
                        _ => text,
                    };
                    cbm_type_named(self.arena, name)
                }
            }
        }
    }

    fn scoped_name(&self, text: *const c_char) -> *const c_char {
        // SAFETY: The caller supplies a live, arena-owned C string.
        unsafe {
            if cbm_java_type_is_registered(self.ctx, text) {
                return text;
            }
            let Some(dot) = CStr::from_ptr(text)
                .to_bytes()
                .iter()
                .position(|&byte| byte == b'.')
            else {
                return text;
            };
            let head = cbm_arena_strndup(self.arena, text, dot);
            let resolved = java_resolve_type_name(self.ctx, head);
            if resolved.is_null() {
                return text;
            }
            cbm_arena_sprintf(
                self.arena,
                c"%s%s".as_ptr(),
                resolved,
                text.add(dot),
            )
        }
    }

    fn generic(&self, node: BorrowedNode<'_>) -> Type {
        let mut children =
            node.indexed_children().filter(|child| child.is_named());
        let base = self.parse(children.next());
        // SAFETY: The base and its name live for the arena borrow. The template
        // constructor copies exactly the initialized arguments before returning.
        unsafe {
            let name = cbm_java_named_type_name(base);
            if name.is_null() {
                return base;
            }
            let mut args = [null(); MAX_TYPE_ARGUMENTS];
            let mut count = 0;
            if let Some(arguments) = children
                .next()
                .filter(|node| node.kind() == c"type_arguments")
            {
                for arg in arguments
                    .indexed_children()
                    .filter(|child| child.is_named())
                    .take(MAX_TYPE_ARGUMENTS)
                {
                    args[count] = self.parse(Some(arg));
                    count += 1;
                }
            }
            if count == 0 {
                args[0] = cbm_type_unknown();
                count = 1;
            }
            cbm_ffi_mark_written(
                args.as_ptr().cast(),
                size_of_val(&args[..count]),
            );
            cbm_type_template(self.arena, name, args.as_ptr(), count as c_int)
        }
    }
}

/// # Safety
///
/// C supplies a live context and arena. The node belongs to the tree parsed
/// from that context's source. The result is owned by the arena or is static.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_java_parse_type_node(
    ctx: *mut JavaContext,
    arena: Arena,
    node: &RawNode,
) -> Type {
    // SAFETY: The C entry point checks for a non-null tree-sitter node.
    TypeParser { ctx, arena }
        .parse(Some(unsafe { BorrowedNode::from_root(node) }))
}
