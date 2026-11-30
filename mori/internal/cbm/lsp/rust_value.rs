//! Infer Rust value expression types outside symbol and call lookup.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::{self, null};

use crate::ffi_output;
use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_func, cbm_type_named, cbm_type_slice,
    cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::node_helpers::cbm_node_text;
use crate::rust_builtins::{cbm_rust_is_string_macro, cbm_rust_is_void_macro};
use crate::rust_rustdoc::cbm_type_reference;
use crate::rust_statement::{
    NAMED, REFERENCE, TEMPLATE, TypeView, cbm_rust_type_view,
};
use crate::ts_type_text::ffi::{cbm_type_template, cbm_type_tuple};

const POINTER: c_uint = 2;
const SLICE: c_uint = 3;

type Name = *const c_char;
type Eval = unsafe extern "C" fn(*mut c_void, &RawNode) -> Type;
type ResolveType = unsafe extern "C" fn(*mut c_void, Name) -> Name;

impl TypeView {
    /// # Safety
    /// The type and its arguments must remain live in their owning arena.
    unsafe fn template_argument(
        &self,
        name_parts: &[&[u8]],
        index: usize,
    ) -> Option<Type> {
        if self.kind != TEMPLATE || index >= self.count.max(0) as usize {
            return None;
        }
        // SAFETY: A template row with enough arguments lends them in order.
        unsafe {
            let name = CStr::from_ptr(self.name).to_bytes();
            name_parts
                .iter()
                .any(|part| name.windows(part.len()).any(|span| span == *part))
                .then(|| *self.children.add(index))
        }
    }
}

struct Evaluator {
    ctx: *mut c_void,
    arena: *mut c_void,
    source: Name,
    eval: Eval,
    parse: Eval,
    resolve: ResolveType,
}

impl Evaluator {
    /// # Safety
    /// The evaluator and node must borrow the same live native file.
    unsafe fn text(&self, node: Option<Node<'_>>) -> Name {
        let raw = node.map_or(RawNode::NULL, |node| *node.as_raw());
        // SAFETY: The native arena and source belong to this node's tree.
        unsafe { cbm_node_text(self.arena, raw, self.source) }
    }

    /// # Safety
    /// The evaluator, node, and native callback must be live.
    unsafe fn visit(&self, eval: Eval, node: Option<Node<'_>>) -> Type {
        let empty = RawNode::NULL;
        let raw = node.as_ref().map_or(&empty, Node::as_raw);
        // SAFETY: The callback borrows the initialized native node.
        unsafe {
            ffi_output::written(raw, 1);
            eval(self.ctx, raw)
        }
    }

    /// # Safety
    /// The evaluator and numeric node must borrow the same native file.
    unsafe fn number(&self, node: Node<'_>, integer: bool) -> Type {
        // SAFETY: The source and arena remain live through the type constructor.
        unsafe {
            let text = self.text(Some(node));
            let base = if integer { c"i32" } else { c"f64" };
            let name = if text.is_null() {
                ffi_output::c_str(base)
            } else {
                let bytes = CStr::from_ptr(text).to_bytes();
                let start = usize::from(integer && bytes.starts_with(b"-"));
                let count = bytes[start..]
                    .iter()
                    .take_while(|&&byte| {
                        byte.is_ascii_digit()
                            || if integer {
                                matches!(byte, b'_' | b'.' | b'x' | b'X' | b'o' | b'O' | b'a'..=b'f' | b'A'..=b'F')
                            } else {
                                matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-' | b'_')
                            }
                    })
                    .count();
                let suffix = start + count;
                if suffix == bytes.len() {
                    ffi_output::c_str(base)
                } else {
                    text.add(suffix)
                }
            };
            cbm_type_builtin(self.arena, name)
        }
    }

    /// # Safety
    /// The evaluator and macro node must borrow the same native file.
    unsafe fn macro_type(&self, node: Node<'_>) -> Type {
        // SAFETY: Macro text and its token children belong to this file.
        unsafe {
            let name = self.text(
                node.field(c"macro")
                    .or_else(|| node.named_children().next()),
            );
            if name.is_null() {
                return cbm_type_unknown();
            }
            if CStr::from_ptr(name) == c"vec" {
                let element = node.field(c"arguments").and_then(|args| {
                    args.named_children()
                        .map(|child| self.visit(self.eval, Some(child)))
                        .find(|&ty| !ty.is_null() && !cbm_type_is_unknown(ty))
                });
                return self.template(c"alloc.vec.Vec", element);
            }
            if cbm_rust_is_string_macro(name) {
                return cbm_type_named(
                    self.arena,
                    ffi_output::c_str(c"alloc.string.String"),
                );
            }
            if cbm_rust_is_void_macro(name) {
                return cbm_type_builtin(self.arena, ffi_output::c_str(c"()"));
            }
            cbm_type_unknown()
        }
    }

    /// # Safety
    /// The type argument, if present, belongs to the current arena or registry.
    unsafe fn template(&self, name: &CStr, argument: Option<Type>) -> Type {
        // SAFETY: The constructor copies the temporary argument pointer.
        unsafe {
            let (args, count) = argument
                .as_ref()
                .map_or((null(), 0), |arg| (ptr::from_ref(arg), 1));
            if count != 0 {
                ffi_output::written(args, 1);
            }
            cbm_type_template(self.arena, ffi_output::c_str(name), args, count)
        }
    }

    /// # Safety
    /// Nodes must belong to the native tree borrowed by this evaluator.
    unsafe fn value(&self, node: Node<'_>) -> Type {
        // SAFETY: All type calls use file-local native nodes and arena data.
        unsafe {
            let builtin =
                |name| cbm_type_builtin(self.arena, ffi_output::c_str(name));
            let eval = |expr| self.visit(self.eval, expr);
            let first = || node.named_children().next();
            let operator = || {
                node.children().filter(|child| !child.is_named()).find_map(
                    |child| {
                        let text = self.text(Some(child));
                        (!text.is_null())
                            .then(|| CStr::from_ptr(text).to_bytes())
                    },
                )
            };
            match node.kind().to_bytes() {
                b"integer_literal" => self.number(node, true),
                b"float_literal" => self.number(node, false),
                b"string_literal" | b"raw_string_literal" => {
                    cbm_type_reference(self.arena, builtin(c"str"))
                }
                b"char_literal" => builtin(c"char"),
                b"boolean_literal" | b"true" | b"false" => builtin(c"bool"),
                b"macro_invocation" => self.macro_type(node),
                b"reference_expression" => cbm_type_reference(
                    self.arena,
                    eval(node.field(c"value").or_else(first)),
                ),
                b"unary_expression" => {
                    let op = operator();
                    let inner = eval(node.named_children().last());
                    match op {
                        Some(b"*") => {
                            let view = cbm_rust_type_view(inner);
                            if matches!(view.kind, REFERENCE | POINTER) {
                                view.inner
                            } else {
                                inner
                            }
                        }
                        Some(b"!") => builtin(c"bool"),
                        _ => inner,
                    }
                }
                b"binary_expression" => {
                    if matches!(
                        operator(),
                        Some(
                            b"=="
                                | b"!="
                                | b"<"
                                | b">"
                                | b"<="
                                | b">="
                                | b"&&"
                                | b"||"
                        )
                    ) {
                        builtin(c"bool")
                    } else {
                        eval(node.field(c"left"))
                    }
                }
                b"index_expression" => {
                    let mut view = cbm_rust_type_view(eval(
                        node.field(c"value").or_else(first),
                    ));
                    while view.kind == REFERENCE {
                        view = cbm_rust_type_view(view.inner);
                    }
                    if view.kind == SLICE {
                        return view.inner;
                    }
                    view.template_argument(&[b"Vec"], 0)
                        .or_else(|| {
                            view.template_argument(&[b"HashMap", b"BTreeMap"], 1)
                        })
                        .unwrap_or_else(|| cbm_type_unknown())
                }
                b"parenthesized_expression" => eval(first()),
                b"try_expression" => {
                    let inner = eval(first());
                    cbm_rust_type_view(inner)
                        .template_argument(&[b"Result", b"Option"], 0)
                        .unwrap_or(inner)
                }
                b"await_expression" => {
                    let inner = eval(first());
                    let view = cbm_rust_type_view(inner);
                    if view.kind == TEMPLATE && view.count > 0 {
                        *view.children
                    } else {
                        inner
                    }
                }
                b"type_cast_expression" => {
                    self.visit(self.parse, node.field(c"type"))
                }
                b"tuple_expression" => {
                    let mut elements = [null(); 16];
                    let mut count = 0;
                    for child in node.named_children().take(elements.len()) {
                        elements[count] = eval(Some(child));
                        count += 1;
                    }
                    match count {
                        0 => builtin(c"()"),
                        1 => elements[0],
                        _ => {
                            ffi_output::written(elements.as_ptr(), count);
                            cbm_type_tuple(
                                self.arena,
                                elements.as_ptr(),
                                count as c_int,
                            )
                        }
                    }
                }
                b"array_expression" => first().map_or_else(
                    || cbm_type_unknown(),
                    |child| cbm_type_slice(self.arena, eval(Some(child))),
                ),
                b"range_expression" => {
                    let element = node
                        .named_children()
                        .map(|child| eval(Some(child)))
                        .find(|&ty| !ty.is_null() && !cbm_type_is_unknown(ty));
                    self.template(c"core.iter.Iterator", element)
                }
                b"struct_expression" => {
                    let Some(name) = node.field(c"name").or_else(first) else {
                        return cbm_type_unknown();
                    };
                    let path = self.text(Some(name));
                    if path.is_null() {
                        cbm_type_unknown()
                    } else {
                        cbm_type_named(
                            self.arena,
                            (self.resolve)(self.ctx, path),
                        )
                    }
                }
                b"if_expression" => eval(node.field(c"consequence")),
                b"match_expression" => {
                    let value = node.field(c"body").and_then(|body| {
                        body.named_children()
                            .filter(|arm| arm.kind() == c"match_arm")
                            .find_map(|arm| arm.field(c"value"))
                    });
                    eval(value)
                }
                b"block" => {
                    let is_tail = |child: &Node<'_>| {
                        !matches!(
                            child.kind().to_bytes(),
                            b"expression_statement"
                                | b"let_declaration"
                                | b"empty_statement"
                                | b"line_comment"
                                | b"block_comment"
                        )
                    };
                    // A bare tail is adjacent to the closing brace. Use a linear
                    // cursor scan when trivia hides it to avoid repeated child lookups.
                    let tail = node
                        .indexed_children()
                        .rev()
                        .take(2)
                        .find(|child| child.is_named() && is_tail(child))
                        .or_else(|| {
                            node.named_children().filter(is_tail).last()
                        });
                    tail.map_or_else(|| builtin(c"()"), |node| eval(Some(node)))
                }
                b"loop_expression" | b"unit_expression" => builtin(c"()"),
                b"closure_expression" => {
                    cbm_type_func(self.arena, null(), null(), null())
                }
                b"return_expression"
                | b"break_expression"
                | b"continue_expression"
                | b"yield_expression" => builtin(c"!"),
                _ => cbm_type_unknown(),
            }
        }
    }
}

/// # Safety
/// The context, tree, source, native callbacks, and arena must stay live.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_eval_value_type(
    ctx: *mut c_void,
    arena: *mut c_void,
    source: Name,
    node: &RawNode,
    eval: Eval,
    parse: Eval,
    resolve: ResolveType,
) -> Type {
    // SAFETY: The caller supplies matching, live native data and callbacks.
    unsafe {
        if node.is_null() {
            return cbm_type_unknown();
        }
        Evaluator {
            ctx,
            arena,
            source,
            eval,
            parse,
            resolve,
        }
        .value(Node::from_root(node))
    }
}

/// # Safety
/// Both types are borrowed from the current arena or registry.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_refine_value_type(
    synthesized: Type,
    expected: Type,
) -> Type {
    if expected.is_null() {
        return synthesized;
    }
    // SAFETY: The native type rows and their borrowed names remain live.
    unsafe {
        if synthesized.is_null() || cbm_type_is_unknown(synthesized) {
            return expected;
        }
        let got = cbm_rust_type_view(synthesized);
        let hint = cbm_rust_type_view(expected);
        if hint.kind == TEMPLATE
            && !hint.name.is_null()
            && !got.name.is_null()
            && (got.kind == NAMED
                || (got.kind == TEMPLATE && got.count == 0 && hint.count > 0))
            && CStr::from_ptr(got.name) == CStr::from_ptr(hint.name)
        {
            return expected;
        }
    }
    synthesized
}
