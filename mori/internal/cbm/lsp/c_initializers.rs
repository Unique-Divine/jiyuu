//! Declared, positional, and designated initializer traversal for C and C++.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::c_member_lookup::{owner_alias, type_name};
use crate::c_value_expr::{Context as Ast, named};
use crate::ffi_output::{write, written};
use crate::go_eval::native::{TYPE_SLICE, Type, cbm_type_slice};
use crate::java_access::cbm_type_is_unknown;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::RegisteredType;

type Name = *const c_char;
type Node<'a> = BorrowedNode<'a>;
type Record = *const RegisteredType;

#[repr(C)]
struct Context {
    ast: Ast,
    init_type: *mut Type,
    init_id: *mut *const c_void,
    parse_decl: unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
    publish: unsafe extern "C" fn(*mut c_void, Name, Name),
    field_type: unsafe extern "C" fn(*mut c_void, Name, Name) -> Type,
    record: unsafe extern "C" fn(*mut c_void, Name) -> Record,
    field_at: unsafe extern "C" fn(Record, c_int) -> Type,
    walk: unsafe extern "C" fn(*mut c_void, *const RawNode),
}

unsafe extern "C" {
    fn c_simplify_type(ctx: *mut c_void, ty: Type, unwrap: bool) -> Type;
}

impl Context {
    unsafe fn hint(&self, list: Option<Node<'_>>, ty: Type) {
        // SAFETY: C lends writable initializer state and a live type and tree.
        unsafe {
            if let Some(list) = list
                && !ty.is_null()
                && !cbm_type_is_unknown(ty)
                && list.kind() == c"initializer_list"
            {
                write(self.init_type, ty);
                write(self.init_id, list.as_raw().identity());
            }
        }
    }

    unsafe fn hint_declared(&self, declarator: Node<'_>) {
        // SAFETY: The parent and its declarator belong to the borrowed tree.
        unsafe {
            let Some(value) = declarator
                .field(c"value")
                .filter(|value| value.kind() == c"initializer_list")
            else {
                return;
            };
            let Some(declaration) = declarator
                .parent()
                .filter(|parent| parent.kind() == c"declaration")
            else {
                return;
            };
            written(declaration.as_raw(), 1);
            let mut ty =
                (self.parse_decl)(self.ast.native, declaration.as_raw());
            let mut node = declarator.field(c"declarator");
            for _ in 0..8 {
                let Some(decl) = node else { break };
                match decl.kind().to_bytes() {
                    b"identifier" => {
                        self.hint(Some(value), ty);
                        return;
                    }
                    b"pointer_declarator" => ty = self.ast.pointer(ty),
                    b"array_declarator" => {
                        ty = cbm_type_slice(self.ast.arena.cast(), ty)
                    }
                    _ => return,
                }
                node = decl.field(c"declarator");
            }
        }
    }

    unsafe fn designate(&self, base: Type, name: Option<Node<'_>>) -> Type {
        // SAFETY: C lends the base type and owns the copied field name.
        unsafe {
            let Some(name) = name else { return null() };
            if base.is_null() {
                return null();
            }
            let receiver =
                type_name(c_simplify_type(self.ast.native, base, false));
            let name = self.ast.text(name);
            if receiver.is_null() || name.is_null() || *name == 0 {
                return null();
            }
            (self.publish)(self.ast.native, receiver, name);
            (self.field_type)(self.ast.native, receiver, name)
        }
    }

    unsafe fn element(&self, ty: Type) -> Type {
        // SAFETY: The live base type's tag identifies its active union member.
        unsafe {
            if ty.is_null() {
                return null();
            }
            let base = c_simplify_type(self.ast.native, ty, false);
            base.as_ref()
                .filter(|base| base.kind == TYPE_SLICE)
                .map_or(null(), |base| base.data.element)
        }
    }

    unsafe fn walk(&self, node: Node<'_>) {
        // SAFETY: The callback borrows the node and resolver synchronously.
        unsafe {
            written(node.as_raw(), 1);
            (self.walk)(self.ast.native, node.as_raw());
        }
    }

    unsafe fn pair(&self, pair: Node<'_>, mut ty: Type) {
        // SAFETY: The pair and its children belong to the live source tree.
        unsafe {
            let value = pair.field(c"value");
            for node in named(pair) {
                if value.is_some_and(|value| {
                    value.as_raw().identity() == node.as_raw().identity()
                }) {
                    continue;
                }
                match node.kind().to_bytes() {
                    b"field_designator" => {
                        ty = self.designate(ty, node.named_child(0))
                    }
                    b"field_identifier" => ty = self.designate(ty, Some(node)),
                    b"subscript_designator" | b"subscript_range_designator" => {
                        ty = self.element(ty);
                        self.walk(node);
                    }
                    _ => {}
                }
            }
            if let Some(value) = value {
                self.hint(Some(value), ty);
                self.walk(value);
            }
        }
    }

    unsafe fn list(&self, list: Node<'_>) {
        // SAFETY: C lends the context and registry. The list owns its current
        // hint before any nested walk can install another hint.
        unsafe {
            let ty = if self.init_id.read() == list.as_raw().identity() {
                self.init_type.read()
            } else {
                null()
            };
            write(self.init_type, null());
            write(self.init_id, null());
            let element = self.element(ty);
            let mut record = null();
            if !ty.is_null() && element.is_null() {
                let name =
                    type_name(c_simplify_type(self.ast.native, ty, false));
                if !name.is_null() {
                    record = (self.record)(self.ast.native, name);
                    for _ in 0..5 {
                        let alias = owner_alias(record);
                        if alias.is_null() {
                            break;
                        }
                        record = (self.record)(self.ast.native, alias);
                    }
                }
            }
            let mut position = 0;
            for node in named(list) {
                match node.kind().to_bytes() {
                    b"comment" => continue,
                    b"initializer_pair" => {
                        record = null();
                        self.pair(node, ty);
                        continue;
                    }
                    b"initializer_list" => {
                        let hint = if element.is_null() {
                            (self.field_at)(record, position)
                        } else {
                            element
                        };
                        self.hint(Some(node), hint);
                    }
                    _ => {}
                }
                position += 1;
                self.walk(node);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_walk_initializer(
    ctx: &Context,
    node: RawNode,
    kind: Name,
) -> bool {
    // SAFETY: C lends the resolver, live node, and terminated grammar kind.
    unsafe {
        let node = BorrowedNode::from_root(&node);
        match CStr::from_ptr(kind).to_bytes() {
            b"initializer_list" => {
                ctx.list(node);
                true
            }
            b"init_declarator" => {
                ctx.hint_declared(node);
                false
            }
            b"compound_literal_expression" => {
                if let Some(ty) = node.field(c"type") {
                    let value = node.field(c"value");
                    ctx.hint(value, ctx.ast.parse(Some(ty)));
                }
                false
            }
            _ => false,
        }
    }
}
