//! Refine the local Rust registry with AST fields, return types, and impl relations.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_alloc,
};
use crate::node_helpers::cbm_node_text;
use crate::php_names::cbm_arena_sprintf;
use crate::rust_derive_methods::cbm_rust_register_derive_methods;
use crate::rust_expr_calls::{cbm_rust_expr_function, is_self};
use crate::rust_local_defs::{
    FileDefs, cbm_rust_local_add_type, cbm_rust_local_type_count,
    cbm_rust_register_local_defs,
};
use crate::rust_path::cbm_rust_path_strip_impl_args;
use crate::rust_registry_traits::{
    TraitIndex, cbm_rust_canonical_impl_trait,
    cbm_rust_registered_type_add_embedded, cbm_rust_trait_index_get,
    cbm_rust_trait_index_put, cbm_rust_trait_registry_row,
};

type Name = *const c_char;
const MAX_MEMBERS: usize = 63;

#[repr(C)]
struct Refine {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    result: *const c_void,
    module: Name,
    source: Name,
    types: *mut c_void,
    traits: *const TraitIndex,
    first_rows: *mut c_void,
    relation_count: c_int,
    source_len: c_int,
}

#[repr(C)]
struct Relation {
    receiver: Name,
    qualified: Name,
    trait_name: Name,
}

unsafe extern "C" {
    fn cbm_rust_local_type_start(index: *const c_void, name: Name) -> c_int;
    fn cbm_rust_refine_parse(
        file: &Refine,
        node: &RawNode,
        self_type: Name,
    ) -> Type;
    fn cbm_rust_refine_field_types(
        row: *mut RegisteredType,
        names: *const Name,
        types: *const Type,
    );
    fn cbm_rust_refine_interface(row: *mut RegisteredType, names: *const Name);
    fn cbm_rust_refine_function_count(registry: *const TypeRegistry) -> c_int;
    fn cbm_rust_refine_function_at(
        registry: *mut TypeRegistry,
        index: c_int,
    ) -> *mut RegisteredFunc;
    pub(super) fn cbm_rust_refine_type_at(
        registry: *mut TypeRegistry,
        index: c_int,
    ) -> *mut RegisteredType;
    fn cbm_rust_refine_returns(
        arena: *mut Arena,
        function: *mut RegisteredFunc,
        returns: *const Type,
    );
    fn cbm_rust_refine_relation(result: *const c_void, index: c_int)
    -> Relation;
    fn cbm_rust_refine_first_init(rows: *mut c_void);
    fn cbm_rust_refine_first_destroy(rows: *mut c_void);
    fn cbm_rust_refine_first_put(rows: *mut c_void, key: Name, index: c_int);
    fn cbm_rust_refine_first_start(
        rows: *const c_void,
        key: Name,
        count: c_int,
    ) -> c_int;
    fn cbm_rust_refine_method_key(
        rows: *mut c_void,
        receiver: Name,
        method: Name,
    ) -> Name;
}

/// # Safety
/// The registry, index, and name must stay live through the lookup.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_local_first_type(
    registry: *mut TypeRegistry,
    index: *const c_void,
    qualified: Name,
) -> *mut RegisteredType {
    // SAFETY: The native index and each inspected type row belong to this build.
    unsafe {
        let start = cbm_rust_local_type_start(index, qualified);
        if start < 0 {
            return null_mut();
        }
        let name = CStr::from_ptr(qualified);
        for row_index in start..cbm_rust_local_type_count(registry) {
            let row = cbm_rust_trait_registry_row(registry, row_index);
            if !row.name.is_null() && CStr::from_ptr(row.name) == name {
                return cbm_rust_refine_type_at(registry, row_index);
            }
        }
        null_mut()
    }
}

/// # Safety
/// The build views, scratch storage, and root must all belong to the same file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_refine_local_registry(
    definitions: &FileDefs,
    refine: &Refine,
    root: &RawNode,
) {
    // SAFETY: Each pass borrows the native registry and its build-time tables.
    unsafe {
        cbm_rust_register_local_defs(definitions);
        cbm_rust_refine_local_fields(refine, root);
        cbm_rust_register_derive_methods(definitions);
        cbm_rust_refine_local_methods(refine, root);
        cbm_rust_refine_local_relations(refine);
    }
}

struct FirstRows(*mut c_void);

impl Drop for FirstRows {
    fn drop(&mut self) {
        // SAFETY: The C scratch storage stays live until this phase returns.
        unsafe { cbm_rust_refine_first_destroy(self.0) };
    }
}

impl Refine {
    /// # Safety
    /// A non-null node must belong to the current native tree.
    unsafe fn text(&self, node: Option<Node<'_>>) -> *mut c_char {
        let raw = node.map_or(RawNode::NULL, |node| *node.as_raw());
        // SAFETY: The current file lends the source and arena for this node.
        unsafe { cbm_node_text(self.arena.cast(), raw, self.source) }
    }

    /// # Safety
    /// The module and name must remain live in the native arena.
    unsafe fn qualify(&self, name: Name) -> Name {
        // SAFETY: The formatter copies both borrowed strings immediately.
        unsafe {
            cbm_arena_sprintf(
                self.arena,
                ffi_output::c_str(c"%s.%s"),
                self.module,
                name,
            )
        }
    }

    /// # Safety
    /// A non-null tree node and self type must belong to the current registry.
    unsafe fn parse(&self, node: Option<Node<'_>>, self_type: Name) -> Type {
        let empty = RawNode::NULL;
        let raw = node.as_ref().map_or(&empty, Node::as_raw);
        // SAFETY: The callback borrows this live AST and native context.
        unsafe {
            ffi_output::written(raw, 1);
            cbm_rust_refine_parse(self, raw, self_type)
        }
    }

    /// # Safety
    /// The caller lends initialized rows and an arena to own their terminated copy.
    unsafe fn copy<T: Copy>(&self, rows: &[T], terminator: T) -> *const T {
        // SAFETY: The new allocation is exclusive and holds one trailing slot.
        unsafe {
            let size = (rows.len() + 1) * size_of::<T>();
            let out = cbm_arena_alloc(self.arena, size).cast::<T>();
            if out.is_null() {
                return null();
            }
            for (index, &row) in rows.iter().enumerate() {
                ffi_output::write(out.add(index), row);
            }
            ffi_output::write(out.add(rows.len()), terminator);
            out
        }
    }

    /// # Safety
    /// The structure definition and its field list belong to the current file.
    unsafe fn fields(&self, name: Name, body: Node<'_>) {
        // SAFETY: All field names, parsed types and output rows belong to this arena.
        unsafe {
            if body.kind() != c"field_declaration_list" {
                return;
            }
            let mut names: [Name; MAX_MEMBERS] = [null(); MAX_MEMBERS];
            let mut types: [Type; MAX_MEMBERS] = [null(); MAX_MEMBERS];
            let mut count = 0;
            for field in body
                .named_children()
                .filter(|field| field.kind() == c"field_declaration")
            {
                let field_name = self.text(field.field(c"name"));
                if field_name.is_null() {
                    continue;
                }
                names[count] = field_name;
                types[count] = self.parse(field.field(c"type"), null());
                count += 1;
                if count == MAX_MEMBERS {
                    break;
                }
            }
            if count != 0 {
                let row =
                    cbm_rust_local_first_type(self.registry, self.types, name);
                if !row.is_null() {
                    cbm_rust_refine_field_types(
                        row,
                        self.copy(&names[..count], null()),
                        self.copy(&types[..count], null()),
                    );
                }
            }
        }
    }

    /// # Safety
    /// The trait declaration and its type row belong to this build.
    unsafe fn interface(&self, name: Name, body: Option<Node<'_>>) {
        // SAFETY: The registry borrows its live type row and the method copies.
        unsafe {
            let row = cbm_rust_local_first_type(self.registry, self.types, name);
            if row.is_null() {
                return;
            }
            let mut methods: [Name; MAX_MEMBERS] = [null(); MAX_MEMBERS];
            let mut count = 0;
            if let Some(body) = body {
                for method in body.named_children().filter(|method| {
                    matches!(
                        method.kind().to_bytes(),
                        b"function_item" | b"function_signature_item"
                    )
                }) {
                    let Some(name) = method.field(c"name") else {
                        continue;
                    };
                    let name = self.text(Some(name));
                    if name.is_null() {
                        continue;
                    }
                    methods[count] = name;
                    count += 1;
                    if count == MAX_MEMBERS {
                        break;
                    }
                }
            }
            let methods = if count == 0 {
                null()
            } else {
                self.copy(&methods[..count], null())
            };
            cbm_rust_refine_interface(row, methods);
        }
    }

    /// # Safety
    /// The first-row scratch storage and registry must be live and writable.
    unsafe fn seed_rows(&self, methods: bool) -> FirstRows {
        // SAFETY: The native table is initialized in caller-owned scratch storage.
        unsafe {
            cbm_rust_refine_first_init(self.first_rows);
            for index in 0..cbm_rust_refine_function_count(self.registry) {
                let row = cbm_rust_expr_function(cbm_rust_refine_function_at(
                    self.registry,
                    index,
                ));
                if methods {
                    if row.receiver.is_null() || row.short_name.is_null() {
                        continue;
                    }
                    let key = cbm_rust_refine_method_key(
                        self.first_rows,
                        row.receiver,
                        row.short_name,
                    );
                    cbm_rust_refine_first_put(self.first_rows, key, index);
                } else if !row.qualified.is_null() && row.receiver.is_null() {
                    cbm_rust_refine_first_put(
                        self.first_rows,
                        row.qualified,
                        index,
                    );
                }
            }
            FirstRows(self.first_rows)
        }
    }

    /// # Safety
    /// This return type and both names must borrow the live registry.
    unsafe fn patch(&self, receiver: Name, name: Name, ty: Type) {
        // SAFETY: The scratch index is active for this pass and returns a valid start.
        unsafe {
            let key = if receiver.is_null() {
                name
            } else {
                cbm_rust_refine_method_key(self.first_rows, receiver, name)
            };
            let count = cbm_rust_refine_function_count(self.registry);
            let first = cbm_rust_refine_first_start(self.first_rows, key, count);
            for index in first..count {
                let raw = cbm_rust_refine_function_at(self.registry, index);
                let row = cbm_rust_expr_function(raw);
                let same = |left: Name, right: Name| {
                    !left.is_null()
                        && !right.is_null()
                        && CStr::from_ptr(left) == CStr::from_ptr(right)
                };
                let hit = if receiver.is_null() {
                    row.receiver.is_null() && same(row.qualified, name)
                } else {
                    same(row.receiver, receiver) && same(row.short_name, name)
                };
                if hit {
                    let returns = self.copy(&[ty], null());
                    if !returns.is_null() {
                        cbm_rust_refine_returns(self.arena, raw, returns);
                    }
                    break;
                }
            }
        }
    }
}

/// # Safety
/// The AST, build storage, arena and registry must belong to the same file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_refine_local_fields(
    file: &Refine,
    root: &RawNode,
) {
    if root.is_null() {
        return;
    }
    // SAFETY: Every visited AST node borrows the current file and its arena.
    unsafe {
        let root = Node::from_root(root);
        for item in root.children() {
            let kind = item.kind().to_bytes();
            if !matches!(kind, b"struct_item" | b"trait_item") {
                continue;
            }
            let body = item.field(c"body");
            let Some(name) = item.field(c"name") else {
                continue;
            };
            if kind == b"struct_item" && body.is_none() {
                continue;
            }
            let name = file.text(Some(name));
            if name.is_null() || *name == 0 {
                continue;
            }
            let name = file.qualify(name);
            if kind == b"trait_item" {
                file.interface(name, body);
            } else if let Some(body) = body {
                file.fields(name, body);
            }
        }
        let _rows = file.seed_rows(false);
        for function in root
            .children()
            .filter(|function| function.kind() == c"function_item")
        {
            let (Some(name), Some(result)) =
                (function.field(c"name"), function.field(c"return_type"))
            else {
                continue;
            };
            let name = file.text(Some(name));
            if !name.is_null() {
                let ty = file.parse(Some(result), null());
                file.patch(null(), file.qualify(name), ty);
            }
        }
    }
}

/// # Safety
/// The AST, build storage, arena and registry must belong to the same file.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_refine_local_methods(
    file: &Refine,
    root: &RawNode,
) {
    if root.is_null() {
        return;
    }
    // SAFETY: This pass borrows one AST and one mutable native registry.
    unsafe {
        let _rows = file.seed_rows(true);
        for item in Node::from_root(root)
            .children()
            .filter(|item| item.kind() == c"impl_item")
        {
            let (Some(receiver), Some(body)) =
                (item.field(c"type"), item.field(c"body"))
            else {
                continue;
            };
            let receiver = file.text(Some(receiver));
            cbm_rust_path_strip_impl_args(receiver);
            if receiver.is_null() || *receiver == 0 {
                continue;
            }
            let receiver = file.qualify(receiver);
            for function in body
                .named_children()
                .filter(|function| function.kind() == c"function_item")
            {
                let (Some(name), Some(result)) =
                    (function.field(c"name"), function.field(c"return_type"))
                else {
                    continue;
                };
                let name = file.text(Some(name));
                if !name.is_null() {
                    let mut ty = file.parse(Some(result), receiver);
                    if is_self(ty) {
                        ty = cbm_type_named(file.arena.cast(), receiver);
                    }
                    file.patch(receiver, name, ty);
                }
            }
        }
    }
}

/// # Safety
/// The native extraction rows and registry must stay live through registration.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_refine_local_relations(file: &Refine) {
    // SAFETY: Relations borrow the current file's arena, registry and trait names.
    unsafe {
        for index in 0..file.relation_count {
            let relation = cbm_rust_refine_relation(file.result, index);
            if relation.receiver.is_null() || relation.trait_name.is_null() {
                continue;
            }
            let qualified = if relation.qualified.is_null() {
                file.qualify(relation.receiver)
            } else {
                relation.qualified
            };
            let trait_name = cbm_rust_canonical_impl_trait(
                file.arena,
                &*file.traits,
                relation.trait_name,
                file.module,
            );
            if trait_name.is_null() || qualified.is_null() {
                continue;
            }
            let mut row = cbm_rust_trait_index_get(file.types, qualified);
            if row < 0 {
                let short = CStr::from_ptr(qualified)
                    .to_bytes()
                    .iter()
                    .rposition(|&byte| byte == b'.')
                    .map_or(qualified, |dot| qualified.add(dot + 1));
                cbm_rust_local_add_type(file.registry, qualified, short, false);
                row = cbm_rust_local_type_count(file.registry) - 1;
                cbm_rust_trait_index_put(file.types, file.arena, qualified, row);
            }
            if row >= 0 {
                cbm_rust_registered_type_add_embedded(
                    file.arena,
                    cbm_rust_refine_type_at(file.registry, row),
                    trait_name,
                );
            }
        }
    }
}
