//! JSDoc and implicit return updates to registered routines.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::{copy_nonoverlapping, null};
use std::slice;

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::native_tree::RawNode;
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_alloc,
    cbm_registry_first_own_func, cbm_registry_first_own_type,
    cbm_registry_lookup_func,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_member_lookup::cbm_type_substitute;
use crate::ts_type_text::ffi::{
    cbm_type_func, cbm_type_type_param, mark_written,
};
use crate::ts_walk::{Overflow, walk_signature_declarations};

const MAX_PARAMS: usize = 16;

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_arena_strndup(
        arena: *mut c_void,
        text: *const c_char,
        len: usize,
    ) -> *mut c_char;
}

type ParseType =
    unsafe extern "C" fn(*mut Arena, *const c_char, *const c_char) -> Type;
type InferReturn = unsafe extern "C" fn(*mut c_void, RawNode) -> Type;

fn skip_horizontal_space(text: &[u8]) -> &[u8] {
    let count = text
        .iter()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    &text[count..]
}

fn scan_tags(mut text: &[u8], mut emit: impl FnMut(&[u8], Option<&[u8]>)) {
    while let Some(at) = text.iter().position(|&b| b == b'@') {
        text = &text[at + 1..];
        let tag_len = text.iter().take_while(|b| b.is_ascii_lowercase()).count();
        let (tag, after_tag) = text.split_at(tag_len);
        text = after_tag;
        if !matches!(tag, b"param" | b"return" | b"returns") {
            continue;
        }

        text = skip_horizontal_space(text);
        let Some(body) = text.strip_prefix(b"{") else {
            continue;
        };
        let mut depth = 1;
        let Some(close) = body.iter().position(|&b| {
            match b {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let ty = &body[..close];
        text = &body[close + 1..];

        if tag == b"param" {
            text = skip_horizontal_space(text);
            let name_len = text
                .iter()
                .take_while(|&&b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.')
                })
                .count();
            let (name, remaining) = text.split_at(name_len);
            text = remaining;
            // The resolver parses the type even when the parameter name is empty.
            emit(ty, Some(name));
        } else {
            emit(ty, None);
        }
    }
}

#[repr(C)]
struct Signature {
    names: *const *const c_char,
    types: *const Type,
    returns: *const Type,
}

#[repr(C)]
struct Input {
    arena: *mut Arena,
    source: *const c_char,
    module: *const c_char,
    registry: *mut TypeRegistry,
}

#[repr(C)]
struct Operations {
    collect_children:
        unsafe extern "C" fn(*mut Arena, RawNode, *mut c_uint) -> *mut RawNode,
    qualify: unsafe extern "C" fn(
        *mut Arena,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    read_signature: unsafe extern "C" fn(*const RegisteredFunc) -> Signature,
    write_signature: unsafe extern "C" fn(*mut RegisteredFunc, Type),
}

unsafe fn copy_to_arena<T: Copy>(arena: *mut Arena, values: &[T]) -> *const T {
    // SAFETY: Native arena storage is aligned and sized for the copied array.
    unsafe {
        let dest: *mut T = cbm_arena_alloc(arena, size_of_val(values)).cast();
        if !dest.is_null() {
            copy_nonoverlapping(values.as_ptr(), dest, values.len());
            mark_written(slice::from_raw_parts(dest, values.len()));
        }
        dest
    }
}

unsafe fn apply_signature(
    input: &Input,
    ops: &Operations,
    function: RawNode,
    comment: RawNode,
    parse_type: ParseType,
) {
    // SAFETY: All nodes, strings, and signature slots belong to this file's live resolver.
    unsafe {
        let arena = input.arena;
        let text = cbm_node_text(arena.cast(), comment, input.source);
        if text.is_null() {
            return;
        }
        let text = CStr::from_ptr(text).to_bytes();
        if text.len() < 4 || !text.starts_with(b"/**") {
            return;
        }

        let mut names = [null(); MAX_PARAMS + 1];
        let mut types = [null(); MAX_PARAMS + 1];
        let mut count = 0;
        let mut returns = null();
        scan_tags(&text[3..], |ty, name| {
            let ty_text =
                cbm_arena_strndup(arena.cast(), ty.as_ptr().cast(), ty.len());
            let ty = parse_type(arena, ty_text, input.module);
            if let Some(name) = name {
                if !name.is_empty() && count < MAX_PARAMS {
                    names[count] = cbm_arena_strndup(
                        arena.cast(),
                        name.as_ptr().cast(),
                        name.len(),
                    );
                    types[count] = ty;
                    count += 1;
                }
            } else {
                returns = ty;
            }
        });

        let Some(name) = function.field(c"name") else {
            return;
        };
        let name = cbm_node_text(arena.cast(), name, input.source);
        if name.is_null() {
            return;
        }
        let qn = (ops.qualify)(arena, input.module, name);
        let row = cbm_registry_first_own_func(input.registry, qn);
        if row.is_null() {
            return;
        }
        let mut signature = (ops.read_signature)(row);
        if !returns.is_null() && !cbm_type_is_unknown(returns) {
            signature.returns = copy_to_arena(arena, &[returns, null()]);
        }
        if count > 0 {
            let names = copy_to_arena(arena, &names[..=count]);
            let types = copy_to_arena(arena, &types[..=count]);
            (signature.names, signature.types) =
                if names.is_null() || types.is_null() {
                    (null(), null())
                } else {
                    (names, types)
                };
        }
        let ty = cbm_type_func(
            arena.cast(),
            signature.names,
            signature.types,
            signature.returns,
        );
        (ops.write_signature)(row, ty);
    }
}

/// # Safety
/// The caller lends the live syntax tree, arena, and mutable file registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_apply_jsdoc_signatures(
    input: &Input,
    ops: &Operations,
    root: RawNode,
    parse_type: ParseType,
) {
    // SAFETY: The caller keeps native state and the collected children alive through the pass.
    unsafe {
        let mut count = 0;
        let nodes = (ops.collect_children)(input.arena, root, &mut count);
        if count == 0 {
            return;
        }
        let mut comment = None;
        for &node in slice::from_raw_parts(nodes, count as usize) {
            if node.is(c"comment") {
                comment = Some(node);
            } else if node.is_named()
                && let Some(previous) = comment.take()
                && node.is(c"function_declaration")
            {
                apply_signature(input, ops, node, previous, parse_type);
            }
        }
    }
}

/// # Safety
/// The caller lends the live syntax tree, arena, and mutable file registry. The
/// evaluator borrows the live resolver state for each function body.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_infer_implicit_returns(
    input: &Input,
    ops: &Operations,
    root: RawNode,
    context: *mut c_void,
    infer_return: InferReturn,
) {
    // SAFETY: Native entry points keep the input, registry rows, and trees live.
    unsafe {
        let mut count = 0;
        let nodes = (ops.collect_children)(input.arena, root, &mut count);
        if count == 0 {
            return;
        }
        for &node in slice::from_raw_parts(nodes, count as usize) {
            let decl = if node.is(c"export_statement") {
                node.field(c"declaration").unwrap_or(node)
            } else {
                node
            };
            if !decl.is(c"function_declaration") {
                continue;
            }
            let (Some(name), Some(body)) =
                (decl.field(c"name"), decl.field(c"body"))
            else {
                continue;
            };
            let name = cbm_node_text(input.arena.cast(), name, input.source);
            if name.is_null() {
                continue;
            }
            let qn = (ops.qualify)(input.arena, input.module, name);
            let row = cbm_registry_lookup_func(input.registry, qn);
            if row.is_null() {
                continue;
            }
            let signature = (ops.read_signature)(row);
            if !signature.returns.is_null()
                && !cbm_type_is_unknown(*signature.returns)
            {
                continue;
            }
            let inferred = infer_return(context, body);
            if cbm_type_is_unknown(inferred) {
                continue;
            }
            let returns = [inferred, null()];
            mark_written(&returns);
            let ty = cbm_type_func(
                input.arena.cast(),
                signature.names,
                signature.types,
                returns.as_ptr(),
            );
            let row = cbm_registry_first_own_func(input.registry, qn);
            if !row.is_null() {
                (ops.write_signature)(row, ty);
            }
        }
    }
}

type ParseNodeType = unsafe extern "C" fn(*mut c_void, RawNode) -> Type;

#[repr(C)]
struct ShapeOperations {
    parse: ParseNodeType,
    new_type: ParseNodeType,
    duplicate: unsafe extern "C" fn(*mut Arena, *const c_char) -> *mut c_char,
    add_alias: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_char,
        *const c_char,
        *const c_char,
    ),
    set_alias: unsafe extern "C" fn(*mut RegisteredType, *const c_char),
    add_method: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_char,
        *const c_char,
        *const c_char,
        Type,
        c_int,
    ),
    set_fields: unsafe extern "C" fn(
        *mut RegisteredType,
        *const *const c_char,
        *const Type,
    ),
    set_methods: unsafe extern "C" fn(
        *mut RegisteredType,
        *const *const c_char,
        *const *const c_char,
    ),
}

struct ShapeSweep<'a> {
    input: &'a Input,
    ops: &'a Operations,
    shapes: &'a ShapeOperations,
    context: *mut c_void,
}

impl ShapeSweep<'_> {
    unsafe fn alias(
        &self,
        node: RawNode,
        name: *const c_char,
        qn: *const c_char,
    ) {
        // SAFETY: The alias node, strings, and registry belong to the file resolver.
        unsafe {
            let Some(value) = node.field(c"value") else {
                return;
            };
            let arena = self.input.arena;
            let value = cbm_node_text(arena.cast(), value, self.input.source);
            let mut alias = null();
            if !value.is_null() {
                let bytes = CStr::from_ptr(value).to_bytes();
                if !bytes.is_empty()
                    && !bytes.iter().any(|&b| matches!(b, b' ' | b'|' | b'&'))
                {
                    alias = if bytes[0].is_ascii_uppercase()
                        && !bytes.contains(&b'.')
                    {
                        (self.ops.qualify)(arena, self.input.module, value)
                    } else {
                        (self.shapes.duplicate)(arena, value)
                    };
                }
            }
            let row = cbm_registry_first_own_type(self.input.registry, qn);
            if row.is_null() {
                (self.shapes.add_alias)(self.input.registry, qn, name, alias);
            } else if !alias.is_null() {
                (self.shapes.set_alias)(row, alias);
            }
        }
    }

    unsafe fn members(&self, body: RawNode, qn: *const c_char, interface: bool) {
        // SAFETY: The registry owns the row and every member node belongs to the live tree.
        unsafe {
            let row = cbm_registry_first_own_type(self.input.registry, qn);
            if row.is_null() {
                return;
            }
            const LIMIT: usize = 63;
            let mut field_names = [null(); LIMIT + 1];
            let mut field_types = [null(); LIMIT + 1];
            let mut field_count = 0;
            let mut method_names = [null(); LIMIT + 1];
            let mut method_qns = [null(); LIMIT + 1];
            let mut method_count = 0;
            let arena = self.input.arena;
            let source = self.input.source;
            for member in body.named_children() {
                if field_count == LIMIT {
                    break;
                }
                match member.kind().to_bytes() {
                    b"public_field_definition" | b"property_signature" => {
                        let Some(name) = member.field(c"name") else {
                            continue;
                        };
                        let name = cbm_node_text(arena.cast(), name, source);
                        if name.is_null() {
                            continue;
                        }
                        field_names[field_count] = name;
                        field_types[field_count] = cbm_rust_ts_field_decl_type(
                            self.context,
                            member,
                            self.shapes.parse,
                            self.shapes.new_type,
                        );
                        field_count += 1;
                    }
                    b"method_definition" if !interface => {
                        field_count = cbm_rust_ts_collect_param_properties(
                            self.context,
                            arena,
                            source,
                            member,
                            field_names.as_mut_ptr(),
                            field_types.as_mut_ptr(),
                            field_count as c_int,
                            LIMIT as c_int,
                            self.shapes.parse,
                        ) as usize;
                    }
                    b"method_signature" if interface && method_count < LIMIT => {
                        let Some(name) = member.field(c"name") else {
                            continue;
                        };
                        let name = cbm_node_text(arena.cast(), name, source);
                        if name.is_null() {
                            continue;
                        }
                        let mut minimum = -1;
                        let signature = cbm_rust_ts_interface_method_signature(
                            self.context,
                            arena,
                            source,
                            member,
                            &mut minimum,
                            self.shapes.parse,
                        );
                        let qualified = (self.ops.qualify)(arena, qn, name);
                        method_names[method_count] = name;
                        method_qns[method_count] = qualified;
                        method_count += 1;
                        (self.shapes.add_method)(
                            self.input.registry,
                            qualified,
                            name,
                            qn,
                            signature,
                            minimum,
                        );
                    }
                    _ => {}
                }
            }
            if field_count > 0 {
                let names = copy_to_arena(arena, &field_names[..=field_count]);
                let types = copy_to_arena(arena, &field_types[..=field_count]);
                if !names.is_null() && !types.is_null() {
                    (self.shapes.set_fields)(row, names, types);
                }
            }
            if method_count > 0 {
                let names = copy_to_arena(arena, &method_names[..=method_count]);
                let qns = copy_to_arena(arena, &method_qns[..=method_count]);
                if !names.is_null() && !qns.is_null() {
                    (self.shapes.set_methods)(row, names, qns);
                }
            }
        }
    }
}

/// The syntax tree and mutable registry belong to the live file resolver.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_sweep_shapes(
    input: &Input,
    ops: &Operations,
    shapes: &ShapeOperations,
    root: RawNode,
    context: *mut c_void,
) {
    // SAFETY: The caller lends the root and native context for this pass.
    unsafe {
        let mut count = 0;
        let nodes = (ops.collect_children)(input.arena, root, &mut count);
        if count == 0 || input.module.is_null() {
            return;
        }
        let pass = ShapeSweep {
            input,
            ops,
            shapes,
            context,
        };
        for &node in slice::from_raw_parts(nodes, count as usize) {
            let decl = if node.is(c"export_statement") {
                node.field(c"declaration").unwrap_or(node)
            } else {
                node
            };
            let kind = decl.kind().to_bytes();
            let body = match kind {
                b"type_alias_declaration" if decl.field(c"value").is_some() => {
                    None
                }
                b"class_declaration" | b"interface_declaration" => {
                    let Some(body) = decl.field(c"body") else {
                        continue;
                    };
                    Some(body)
                }
                _ => continue,
            };
            let Some(name) = decl.field(c"name") else {
                continue;
            };
            let name = cbm_node_text(input.arena.cast(), name, input.source);
            if name.is_null() {
                continue;
            }
            let qn = (ops.qualify)(input.arena, input.module, name);
            if let Some(body) = body {
                pass.members(body, qn, kind == b"interface_declaration");
            } else {
                pass.alias(decl, name, qn);
            }
        }
    }
}

/// The caller lends the field node and the native resolver used by both callbacks.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_field_decl_type(
    context: *mut c_void,
    node: RawNode,
    parse: ParseNodeType,
    new_type: ParseNodeType,
) -> Type {
    // SAFETY: The node and resolver remain live throughout the callbacks.
    unsafe {
        if let Some(annotation) = node.field(c"type") {
            return annotation_type(Some(annotation), context, parse);
        }
        if let Some(value) = node.field(c"value")
            && value.is(c"new_expression")
        {
            let ty = new_type(context, value);
            if !ty.is_null() {
                return ty;
            }
        }
        cbm_type_unknown()
    }
}

/// The node and source borrow the live resolver. Both output arrays have `cap`
/// slots, with the prefix through `count` already filled by the caller.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_collect_param_properties(
    context: *mut c_void,
    arena: *mut Arena,
    source: *const c_char,
    method: RawNode,
    names: *mut *const c_char,
    types: *mut Type,
    mut count: c_int,
    cap: c_int,
    parse: ParseNodeType,
) -> c_int {
    // SAFETY: The caller supplies live tree nodes and writable output slots.
    unsafe {
        let Some(name) = method.field(c"name") else {
            return count;
        };
        let name = cbm_node_text(arena.cast(), name, source);
        if name.is_null() || CStr::from_ptr(name) != c"constructor" {
            return count;
        }
        let Some(params) = method.field(c"parameters") else {
            return count;
        };
        for param in params.named_children() {
            if count >= cap {
                break;
            }
            if !(param.is(c"required_parameter")
                || param.is(c"optional_parameter"))
                || !param.children().any(|child| {
                    matches!(
                        child.kind().to_bytes(),
                        b"accessibility_modifier"
                            | b"readonly"
                            | b"override_modifier"
                    )
                })
            {
                continue;
            }
            let Some(pattern) =
                param.field(c"pattern").filter(|pat| pat.is(c"identifier"))
            else {
                continue;
            };
            let name = cbm_node_text(arena.cast(), pattern, source);
            if name.is_null() {
                continue;
            }
            let name_slot = names.add(count as usize);
            let type_slot = types.add(count as usize);
            name_slot.write(name);
            type_slot.write(annotation_type(
                param.field(c"type"),
                context,
                parse,
            ));
            mark_written(slice::from_raw_parts(name_slot, 1));
            mark_written(slice::from_raw_parts(type_slot, 1));
            count += 1;
        }
        count
    }
}

#[repr(C)]
struct IndexedOperations {
    parse_type: ParseNodeType,
    qualify_method: unsafe extern "C" fn(
        *mut Arena,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    find_function: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_void,
        *const c_char,
    ) -> *mut RegisteredFunc,
    overflow: Overflow,
    signature: unsafe extern "C" fn(*const RegisteredFunc) -> Type,
    set_type_parameters:
        unsafe extern "C" fn(*mut RegisteredFunc, *const *const c_char),
}

unsafe fn annotation_type(
    annotation: Option<RawNode>,
    context: *mut c_void,
    parse: ParseNodeType,
) -> Type {
    // SAFETY: The node and context borrow the live resolver and its tree.
    unsafe {
        annotation
            .and_then(|node| {
                if node.is(c"type_annotation") {
                    node.named_children().next()
                } else {
                    Some(node)
                }
            })
            .map_or_else(|| cbm_type_unknown(), |node| parse(context, node))
    }
}

unsafe fn parameter_annotation(param: RawNode) -> Option<RawNode> {
    // SAFETY: The parameter and its children borrow the caller's live tree.
    unsafe {
        param.field(c"type").or_else(|| {
            param
                .named_children()
                .find(|child| child.is(c"type_annotation"))
        })
    }
}

struct IndexedSignaturePass<'a> {
    input: &'a Input,
    ops: &'a Operations,
    indexed: &'a IndexedOperations,
    index: *const c_void,
}

impl IndexedSignaturePass<'_> {
    unsafe fn qualified_name(
        &self,
        node: RawNode,
        method: bool,
    ) -> Option<*const c_char> {
        // SAFETY: The caller lends the tree, arena, and module name.
        unsafe {
            let arena = self.input.arena;
            let name = cbm_node_text(
                arena.cast(),
                node.field(c"name")?,
                self.input.source,
            );
            if name.is_null() {
                return None;
            }
            if !method {
                return Some((self.ops.qualify)(arena, self.input.module, name));
            }
            let mut class = node.parent();
            while let Some(parent) = class {
                if parent.is(c"class_declaration") {
                    break;
                }
                class = parent.parent();
            }
            let class = class?.field(c"name")?;
            let owner = cbm_node_text(arena.cast(), class, self.input.source);
            if owner.is_null() {
                return None;
            }
            Some((self.indexed.qualify_method)(
                arena,
                self.input.module,
                owner,
                name,
            ))
        }
    }

    unsafe fn rebuild(&self, node: RawNode, method: bool, context: *mut c_void) {
        // SAFETY: The caller lends the tree, arena, and mutable local registry.
        unsafe {
            let arena = self.input.arena;
            let Some(qn) = self.qualified_name(node, method) else {
                return;
            };

            let mut names = [null(); 32];
            let mut types = [null(); 32];
            let mut count = 0;
            if let Some(params) = node.field(c"parameters") {
                for param in params.named_children() {
                    if count == names.len() - 1 {
                        break;
                    }
                    if !(param.is(c"required_parameter")
                        || param.is(c"optional_parameter"))
                    {
                        continue;
                    }
                    let Some(name) = param
                        .field(c"pattern")
                        .or_else(|| param.field(c"name"))
                        .filter(|name| name.is(c"identifier"))
                    else {
                        continue;
                    };
                    let name =
                        cbm_node_text(arena.cast(), name, self.input.source);
                    if name.is_null() {
                        continue;
                    }
                    names[count] = name;
                    types[count] = annotation_type(
                        parameter_annotation(param),
                        context,
                        self.indexed.parse_type,
                    );
                    count += 1;
                }
            }
            let ret = annotation_type(
                node.field(c"return_type"),
                context,
                self.indexed.parse_type,
            );
            let mut returns = [ret, null()];
            mark_written(&names);
            mark_written(&types);
            mark_written(&returns);
            let mut signature = cbm_type_func(
                arena.cast(),
                names.as_ptr(),
                types.as_ptr(),
                returns.as_ptr(),
            );
            let row = (self.indexed.find_function)(
                self.input.registry,
                self.index,
                qn,
            );
            if !row.is_null() {
                let previous = (self.ops.read_signature)(row);
                if cbm_type_is_unknown(ret)
                    && !previous.returns.is_null()
                    && !cbm_type_is_unknown(*previous.returns)
                {
                    returns[0] = *previous.returns;
                    mark_written(&returns);
                    signature = cbm_type_func(
                        arena.cast(),
                        names.as_ptr(),
                        types.as_ptr(),
                        returns.as_ptr(),
                    );
                }
                (self.ops.write_signature)(row, signature);
            }
        }
    }

    unsafe fn convert_type_parameters(&self, node: RawNode, method: bool) {
        // SAFETY: The caller lends the current tree and an indexed local registry.
        unsafe {
            let Some(params) = node.field(c"type_parameters") else {
                return;
            };
            let arena = self.input.arena;
            let mut names = [null(); 16];
            let mut args = [null(); 16];
            let mut count = 0;
            for param in params.named_children() {
                if count == names.len() - 1 {
                    break;
                }
                let Some(name) = param
                    .field(c"name")
                    .or_else(|| param.named_children().next())
                else {
                    continue;
                };
                let name = cbm_node_text(arena.cast(), name, self.input.source);
                if name.is_null() {
                    continue;
                }
                names[count] = name;
                args[count] = cbm_type_type_param(arena.cast(), name);
                count += 1;
            }
            if count == 0 {
                return;
            }
            let Some(qn) = self.qualified_name(node, method) else {
                return;
            };
            let row = (self.indexed.find_function)(
                self.input.registry,
                self.index,
                qn,
            );
            if row.is_null() {
                return;
            }
            let signature = (self.indexed.signature)(row);
            if signature.is_null() {
                return;
            }
            mark_written(&names);
            mark_written(&args);
            let converted = cbm_type_substitute(
                arena,
                signature,
                names.as_ptr(),
                args.as_ptr(),
            );
            if !converted.is_null() {
                (self.ops.write_signature)(row, converted);
            }
            let stored = copy_to_arena(arena, &names[..=count]);
            if !stored.is_null() {
                (self.indexed.set_type_parameters)(row, stored);
            }
        }
    }
}

/// # Safety
/// The caller lends the current syntax tree, resolver, and local signature index.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_rebuild_signatures(
    input: &Input,
    ops: &Operations,
    indexed: &IndexedOperations,
    root: RawNode,
    context: *mut c_void,
    index: *const c_void,
) {
    let pass = IndexedSignaturePass {
        input,
        ops,
        indexed,
        index,
    };
    // SAFETY: The index, context, and tree remain live until the walk ends.
    unsafe {
        walk_signature_declarations(
            root,
            c"ts_lsp_rebuild_signatures".as_ptr(),
            indexed.overflow,
            |node, method| pass.rebuild(node, method, context),
        );
    }
}

/// # Safety
/// The caller lends the current syntax tree and a live local signature index.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_convert_signature_type_parameters(
    input: &Input,
    ops: &Operations,
    indexed: &IndexedOperations,
    root: RawNode,
    index: *const c_void,
) {
    let pass = IndexedSignaturePass {
        input,
        ops,
        indexed,
        index,
    };
    // SAFETY: The pass borrows native state and the tree until the walk ends.
    unsafe {
        walk_signature_declarations(
            root,
            c"ts_lsp_type_params".as_ptr(),
            indexed.overflow,
            |node, method| pass.convert_type_parameters(node, method),
        );
    }
}

/// # Safety
/// The caller lends the live TypeScript resolver, method, source, and arena.
/// A non-null minimum arity destination must be writable for one C integer.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_interface_method_signature(
    context: *mut c_void,
    arena: *mut Arena,
    source: *const c_char,
    method: RawNode,
    out_minimum: *mut c_int,
    parse: ParseNodeType,
) -> Type {
    // SAFETY: Native state and the borrowed source remain live across each parse.
    unsafe {
        let mut types = [null(); 32];
        let mut count = 0;
        let mut minimum = 0;
        if let Some(params) = method.field(c"parameters") {
            for param in params.named_children() {
                if count == types.len() - 1 {
                    break;
                }
                let required = param.is(c"required_parameter");
                if !required && !param.is(c"optional_parameter") {
                    continue;
                }
                let pattern =
                    param.field(c"pattern").or_else(|| param.field(c"name"));
                if let Some(pattern) = pattern {
                    let name = cbm_node_text(arena.cast(), pattern, source);
                    if !name.is_null() && CStr::from_ptr(name) == c"this" {
                        continue;
                    }
                }
                types[count] =
                    annotation_type(parameter_annotation(param), context, parse);
                count += 1;
                if required
                    && param.field(c"value").is_none()
                    && !pattern.is_some_and(|node| node.is(c"rest_pattern"))
                {
                    minimum += 1;
                }
            }
        }
        let returns = [
            annotation_type(method.field(c"return_type"), context, parse),
            null(),
        ];
        if !out_minimum.is_null() {
            out_minimum.write(minimum);
            mark_written(slice::from_raw_parts(out_minimum, 1));
        }
        mark_written(&types);
        mark_written(&returns);
        let types = if count == 0 { null() } else { types.as_ptr() };
        cbm_type_func(arena.cast(), null(), types, returns.as_ptr())
    }
}
