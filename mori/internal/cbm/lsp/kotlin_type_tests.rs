//! What a Kotlin condition says about the type of a name.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_named};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_class_registration::{ClassRow, cbm_kotlin_add_ast_type};
use crate::kotlin_expression_nodes::kt_type_qn_of;
use crate::kotlin_inheritance::first_descendant;
use crate::kotlin_member_lookup::{ancestors, common_parent};
use crate::kotlin_names::registry;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_parse_type_node, cbm_kotlin_type_node_text,
};
use crate::native_scope::cbm_scope_lookup;
use crate::native_tree::BorrowedNode;
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_arena_alloc, cbm_arena_strdup,
    cbm_registry_lookup_type,
};

unsafe extern "C" {
    pub(crate) fn cbm_scope_bind(
        scope: *mut c_void,
        name: *const c_char,
        ty: Type,
    );
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// A name that has one of these types.
pub(crate) struct TypeFact {
    name: *const c_char,
    types: Vec<Type>,
}

/// Collects facts for a live context and its arena.
#[derive(Clone, Copy)]
pub(crate) struct TypeTests {
    pub(crate) ctx: *mut KotlinContext,
    pub(crate) arena: *mut Arena,
}

impl TypeTests {
    /// What follows if the condition is true, or false.
    ///
    /// # Safety
    /// The condition belongs to the context's tree.
    pub(crate) unsafe fn facts(
        self,
        condition: BorrowedNode<'_>,
        holds: bool,
    ) -> Vec<TypeFact> {
        let mut parts = condition.named_children();
        // SAFETY: Every part belongs to the same tree.
        unsafe {
            match condition.kind().to_bytes() {
                b"parenthesized_expression" => parts
                    .next()
                    .map_or_else(Vec::new, |inner| self.facts(inner, holds)),
                b"prefix_expression" if has_token(condition, c"!") => parts
                    .next()
                    .map_or_else(Vec::new, |inner| self.facts(inner, !holds)),
                // Both sides of `&&` are true, and both sides of a false `||`
                // are false.
                b"conjunction_expression" if holds => {
                    parts.flat_map(|part| self.facts(part, true)).collect()
                }
                b"disjunction_expression" if !holds => {
                    parts.flat_map(|part| self.facts(part, false)).collect()
                }
                b"check_expression" | b"is_expression"
                    if says_is(condition, holds) =>
                {
                    self.check(condition).into_iter().collect()
                }
                _ => Vec::new(),
            }
        }
    }

    /// What `is A, is B ->` says about the subject in its own branch, or in the
    /// later ones if it does not hold.
    ///
    /// # Safety
    /// The conditions belong to the context's tree, and the subject is a live
    /// C string.
    pub(crate) unsafe fn subject_facts(
        self,
        subject: *const c_char,
        conditions: &[BorrowedNode<'_>],
        holds: bool,
    ) -> Vec<TypeFact> {
        // SAFETY: The caller lends the tree and the subject.
        let fact = |types| TypeFact {
            name: subject,
            types,
        };
        let types = conditions.iter().map(|&condition| {
            let test = child_kind(condition, c"type_test")
                .filter(|&test| says_is(test, holds))?;
            let ty = first_descendant(test, c"type", 2)
                .or_else(|| first_descendant(test, c"user_type", 2))?;
            // SAFETY: The type belongs to the context's tree.
            Some(unsafe {
                cbm_kotlin_parse_type_node(self.ctx, self.arena, ty.as_raw())
            })
        });
        if holds {
            // One of the tests is true, so all of them must name a type.
            types
                .collect::<Option<Vec<_>>>()
                .map(fact)
                .into_iter()
                .collect()
        } else {
            types.flatten().map(|ty| fact(vec![ty])).collect()
        }
    }

    unsafe fn check(self, node: BorrowedNode<'_>) -> Option<TypeFact> {
        let name = node.named_children().next()?;
        let ty = node.named_children().last()?;
        if !matches!(
            name.kind().to_bytes(),
            b"identifier" | b"simple_identifier"
        ) {
            return None;
        }
        // SAFETY: Both nodes belong to the context's tree.
        unsafe {
            Some(TypeFact {
                name: cbm_kotlin_type_node_text(self.ctx, name.as_raw()),
                types: vec![cbm_kotlin_parse_type_node(
                    self.ctx,
                    self.arena,
                    ty.as_raw(),
                )],
            })
        }
    }

    /// The type of a name that is a `class` by its test and a `known` by its declaration,
    /// if neither extends the other. It has the members of both.
    unsafe fn both(
        self,
        registry: *const TypeRegistry,
        class: &CStr,
        known: &CStr,
    ) -> Option<Type> {
        // SAFETY: The arena and the registry live as long as the context.
        unsafe {
            if ancestors(registry, class).contains(&known) {
                return None;
            }
            let name =
                [class.to_bytes(), b"&", known.to_bytes(), b"\0"].concat();
            let name = cbm_arena_strdup(self.arena, name.as_ptr().cast());
            let bases =
                cbm_arena_alloc(self.arena, 3 * size_of::<*const c_char>())
                    .cast::<*const c_char>();
            if name.is_null() || bases.is_null() {
                return None;
            }
            if cbm_registry_lookup_type(registry, name).is_null() {
                for (i, base) in [class.as_ptr(), known.as_ptr(), ptr::null()]
                    .into_iter()
                    .enumerate()
                {
                    ffi_output::write(bases.add(i), base);
                }
                cbm_kotlin_add_ast_type(
                    self.ctx,
                    &ClassRow {
                        qualified: name,
                        short: name,
                        bases,
                        fields: ptr::null_mut(),
                        field_types: ptr::null_mut(),
                        interface: false,
                        object: false,
                    },
                );
            }
            Some(cbm_type_named(self.arena.cast(), name))
        }
    }

    /// Give the names their types in this scope. A type that says less than
    /// the known one does not replace it.
    ///
    /// # Safety
    /// The scope is live, and the facts come from the same context.
    pub(crate) unsafe fn bind(self, scope: *mut c_void, facts: &[TypeFact]) {
        // SAFETY: The registry and the names live as long as the context.
        unsafe {
            let registry = registry(self.ctx);
            for TypeFact { name, types } in facts {
                let names: Option<Vec<&CStr>> =
                    types.iter().map(|&ty| type_name(ty)).collect();
                let Some(names) = names.filter(|_| !name.is_null()) else {
                    continue;
                };
                if self.changes_elsewhere(scope, *name) {
                    continue;
                }
                let Some(class) = common_parent(registry, &names) else {
                    continue;
                };
                // A type that is no class here says nothing.
                let known = type_name(cbm_scope_lookup(scope.cast(), *name))
                    .filter(|&known| {
                        known != c"kotlin.Any"
                            && !cbm_registry_lookup_type(
                                registry,
                                known.as_ptr(),
                            )
                            .is_null()
                    });
                if known.is_some_and(|known| {
                    ancestors(registry, known).contains(&class)
                }) {
                    continue;
                }
                let ty = known
                    .and_then(|known| self.both(registry, class, known))
                    .unwrap_or_else(|| match types[..] {
                        [ty] => ty,
                        _ => cbm_type_named(self.arena.cast(), class.as_ptr()),
                    });
                self.cast(scope, *name, ty);
            }
        }
    }

    /// What holds after an `if` of which one branch leaves, as in
    /// `if (p !is Dog) return`.
    ///
    /// # Safety
    /// The scope is live, and the `if` belongs to the context's tree.
    pub(crate) unsafe fn bind_after_if(
        self,
        scope: *mut c_void,
        node: BorrowedNode<'_>,
    ) {
        let holds = match (
            node.field(c"consequence").is_some_and(leaves),
            node.field(c"alternative").is_some_and(leaves),
        ) {
            (true, false) => false,
            (false, true) => true,
            _ => return,
        };
        let Some(condition) = condition(node) else {
            return;
        };
        // SAFETY: The caller lends the tree and the scope.
        unsafe {
            let facts = self.facts(condition, holds);
            if !facts.is_empty() {
                self.bind(scope, &facts);
                self.end_casts(scope, node);
            }
        }
    }
}

/// The condition of an `if`.
pub(crate) fn condition(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    node.field(c"condition")
        .or_else(|| child_kind(node, c"condition"))
        .or_else(|| node.named_children().next())
}

/// Whether a branch ends with `return`, `throw`, `break` or `continue`.
fn leaves(branch: BorrowedNode<'_>) -> bool {
    match branch.kind().to_bytes() {
        b"jump_expression" => true,
        b"block" | b"control_structure_body" | b"statements" => branch
            .named_children()
            .filter(|child| !child.kind().to_bytes().ends_with(b"comment"))
            .last()
            .is_some_and(leaves),
        _ => false,
    }
}

/// Whether the outcome of an `is` or `!is` tells the type.
fn says_is(test: BorrowedNode<'_>, holds: bool) -> bool {
    // The grammar reads `!is` as two tokens.
    has_token(test, c"is") && has_token(test, c"!") != holds
}

fn has_token(node: BorrowedNode<'_>, token: &CStr) -> bool {
    node.children().any(|child| child.kind() == token)
}

pub(crate) unsafe fn type_name<'a>(ty: Type) -> Option<&'a CStr> {
    // SAFETY: The caller lends a type whose name lives in the arena.
    unsafe {
        if ty.is_null() || cbm_type_is_unknown(ty) {
            return None;
        }
        let name = kt_type_qn_of(ty);
        (!name.is_null()).then(|| CStr::from_ptr(name))
    }
}
