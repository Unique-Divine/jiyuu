//! End a smart cast where its name gets another value.

use std::ffi::{CStr, c_char, c_void};

use crate::go_eval::native::{Type, cbm_type_unknown};
use crate::kotlin_assignments::{assignment_target, assignment_value};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_declarations::name_child;
use crate::kotlin_member_lookup::ancestors;
use crate::kotlin_names::registry;
use crate::kotlin_type_node::{
    cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::kotlin_type_tests::{TypeTests, cbm_scope_bind, type_name};
use crate::native_scope::{
    Scope, cbm_scope_contains, cbm_scope_lookup, cbm_scope_lookup_local,
};
use crate::native_tree::BorrowedNode;
use crate::native_type_registry::cbm_arena_strdup;

/// Library functions that run their block once in place, so that its assignments are like
/// those around it.
const IN_PLACE: [&[u8]; 5] = [b"run", b"let", b"also", b"apply", b"with"];

/// The frame of a block. It may cast a name that it changes itself.
const BLOCK: &CStr = c" block";

/// Mark the frame of a block.
///
/// # Safety
/// The scope is live.
pub(crate) unsafe fn mark_block(scope: *mut c_void) {
    // SAFETY: The name and the unknown type are static.
    unsafe { cbm_scope_bind(scope, BLOCK.as_ptr(), cbm_type_unknown()) };
}

impl TypeTests {
    /// The name of an entry beside the one of a name. No Kotlin name ends like this.
    unsafe fn entry(self, name: *const c_char, what: &CStr) -> *const c_char {
        // SAFETY: The name is a live C string, and the arena copies the result.
        unsafe {
            let name = CStr::from_ptr(name).to_bytes();
            let text = [name, what.to_bytes_with_nul()].concat();
            cbm_arena_strdup(self.arena, text.as_ptr().cast())
        }
    }

    /// The type that a name had before it was cast, if it is cast.
    unsafe fn before_cast(
        self,
        scope: *const c_void,
        name: *const c_char,
    ) -> Option<Type> {
        // SAFETY: The frames and their rows live as long as the context.
        unsafe {
            let before = self.entry(name, c" before");
            let mut frame: *const Scope = scope.cast();
            while !frame.is_null() {
                if !cbm_scope_lookup_local(frame, name).is_null() {
                    return (!cbm_scope_lookup_local(frame, before).is_null())
                        .then(|| cbm_scope_lookup(frame, before));
                }
                frame = (*frame).parent;
            }
            None
        }
    }

    /// Give a name a type that it has only until its next assignment.
    ///
    /// # Safety
    /// The scope and the name are live.
    pub(crate) unsafe fn cast(
        self,
        scope: *mut c_void,
        name: *const c_char,
        ty: Type,
    ) {
        // SAFETY: The caller lends the scope, and the names live in the arena.
        unsafe {
            let before = self
                .before_cast(scope, name)
                .unwrap_or_else(|| cbm_scope_lookup(scope.cast(), name));
            cbm_scope_bind(scope, self.entry(name, c" before"), before);
            cbm_scope_bind(scope, cbm_arena_strdup(self.arena, name), ty);
        }
    }

    /// Whether another block may change the name at any time. Kotlin does not cast it then.
    ///
    /// # Safety
    /// The scope and the name are live.
    pub(crate) unsafe fn changes_elsewhere(
        self,
        scope: *const c_void,
        name: *const c_char,
    ) -> bool {
        // SAFETY: The frames live as long as the context.
        unsafe {
            let changed = self.entry(name, c" changed");
            let mut frame: *const Scope = scope.cast();
            while !frame.is_null() {
                if !cbm_scope_lookup_local(frame, changed).is_null() {
                    return true;
                }
                // Another name further out can be the same word.
                let declared = !cbm_scope_lookup_local(frame, name).is_null()
                    && cbm_scope_lookup_local(
                        frame,
                        self.entry(name, c" before"),
                    )
                    .is_null();
                if declared
                    || !cbm_scope_lookup_local(frame, BLOCK.as_ptr()).is_null()
                {
                    return false;
                }
                frame = (*frame).parent;
            }
            false
        }
    }

    /// After `name = value`, a cast name has the type of the value if that says more than
    /// the declared type.
    ///
    /// # Safety
    /// The scope is live, and the assignment belongs to the context's tree.
    pub(crate) unsafe fn assign(
        self,
        scope: *mut c_void,
        assignment: BorrowedNode<'_>,
    ) {
        let Some(target) = assignment_target(assignment) else {
            return;
        };
        // SAFETY: The caller lends the tree and the scope.
        unsafe {
            let name = cbm_kotlin_type_node_text(self.ctx, target.as_raw());
            if name.is_null() {
                return;
            }
            let Some(before) = self.before_cast(scope, name) else {
                return;
            };
            // `+=` and the like give a value of another type than the right side.
            let value = assignment
                .children()
                .any(|child| child.kind() == c"=")
                .then(|| assignment_value(assignment))
                .flatten()
                .map(|value| {
                    cbm_kotlin_eval_expression_type(self.ctx, value.as_raw())
                })
                .filter(|&value| {
                    type_name(value).is_some_and(|value| {
                        type_name(before).is_some_and(|before| {
                            ancestors(registry(self.ctx), value)
                                .contains(&before)
                        })
                    })
                });
            self.cast(scope, name, value.unwrap_or(before));
        }
    }

    /// Do for the casts what a statement of a block does to them, without visiting its calls.
    ///
    /// # Safety
    /// The scope is live, and the statement belongs to the context's tree.
    pub(crate) unsafe fn after_statement(
        self,
        scope: *mut c_void,
        statement: BorrowedNode<'_>,
    ) {
        // SAFETY: The caller lends the tree and the scope.
        unsafe {
            if statement.kind() == c"assignment" {
                self.assign(scope, statement);
                return;
            }
            self.end_casts(scope, statement);
            if statement.kind() == c"if_expression" {
                self.bind_after_if(scope, statement);
            }
        }
    }

    /// Whether a block or class declares the name itself.
    unsafe fn declares(self, block: BorrowedNode<'_>, name: &CStr) -> bool {
        block
            .named_children()
            .filter(|child| child.kind() == c"property_declaration")
            .flat_map(|property| {
                child_kind(property, c"multi_variable_declaration")
                    .unwrap_or(property)
                    .named_children()
            })
            .filter(|child| child.kind() == c"variable_declaration")
            .filter_map(name_child)
            .any(|declared| {
                // SAFETY: The name belongs to the context's tree.
                unsafe {
                    let text =
                        cbm_kotlin_type_node_text(self.ctx, declared.as_raw());
                    !text.is_null() && CStr::from_ptr(text) == name
                }
            })
    }

    /// End the casts of all names that the node assigns anywhere. A name that a block inside
    /// declares itself is another one.
    ///
    /// # Safety
    /// The scope is live, and the node belongs to the context's tree.
    pub(crate) unsafe fn end_casts(
        self,
        scope: *mut c_void,
        node: BorrowedNode<'_>,
    ) {
        // Every node with the index of its parent, in the order of the walk.
        let mut nodes = vec![(node, None)];
        let mut pending = vec![(0, false)];
        while let Some((index, elsewhere)) = pending.pop() {
            let node: BorrowedNode<'_> = nodes[index].0;
            // SAFETY: The caller lends the tree and the scope.
            unsafe {
                let elsewhere = elsewhere
                    || match node.kind().to_bytes() {
                        b"lambda_literal" => !self.runs_in_place(node),
                        b"function_declaration" | b"anonymous_function" => true,
                        _ => false,
                    };
                if node.kind() == c"assignment"
                    && let Some(target) = assignment_target(node)
                {
                    let name =
                        cbm_kotlin_type_node_text(self.ctx, target.as_raw());
                    let mut around = std::iter::successors(Some(index), |&i| {
                        let (_, parent): (_, Option<usize>) = nodes[i];
                        parent
                    });
                    if !name.is_null()
                        && cbm_scope_contains(scope.cast(), name)
                        && !around.any(|i| {
                            self.declares(nodes[i].0, CStr::from_ptr(name))
                        })
                    {
                        if elsewhere {
                            cbm_scope_bind(
                                scope,
                                self.entry(name, c" changed"),
                                cbm_type_unknown(),
                            );
                        }
                        if let Some(before) = self.before_cast(scope, name) {
                            self.cast(scope, name, before);
                        }
                    }
                }
                for child in node.named_children() {
                    pending.push((nodes.len(), elsewhere));
                    nodes.push((child, Some(index)));
                }
            }
        }
    }

    /// Whether a lambda is the block of `run`, `let` and the like.
    unsafe fn runs_in_place(self, lambda: BorrowedNode<'_>) -> bool {
        let mut node = lambda.parent();
        while let Some(call) = node {
            match call.kind().to_bytes() {
                b"annotated_lambda" | b"call_suffix" => node = call.parent(),
                b"call_expression" => {
                    return call.named_children().next().is_some_and(|callee| {
                        // SAFETY: The callee belongs to the context's tree.
                        unsafe {
                            let text = cbm_kotlin_type_node_text(
                                self.ctx,
                                callee.as_raw(),
                            );
                            !text.is_null()
                                && CStr::from_ptr(text)
                                    .to_bytes()
                                    .rsplit(|&byte| byte == b'.')
                                    .next()
                                    .is_some_and(|name| IN_PLACE.contains(&name))
                        }
                    });
                }
                _ => return false,
            }
        }
        false
    }
}
