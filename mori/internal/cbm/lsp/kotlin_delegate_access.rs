//! Select delegated-property operators at their source access sites.

use std::ffi::{CStr, c_char, c_int};
use std::{ptr, slice};

use crate::kotlin_bare_call::cbm_kotlin_emit_bare_call;
use crate::kotlin_expression_nodes::direct_token;
use crate::kotlin_type_node::KotlinContext;
use crate::native_scope::{Scope, cbm_scope_lookup_local};
use crate::native_tree::{BorrowedNode, RawNode};

type Name = *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct Binding {
    scope: *const Scope,
    owner: Name,
    name: Name,
    getter: Name,
    setter: Name,
}

#[repr(C)]
struct DelegateView {
    rows: *mut Binding,
    count: c_int,
    scope: *const Scope,
    class: Name,
    source: *const u8,
    len: c_int,
}

unsafe extern "C" {
    fn cbm_kotlin_append_delegate_binding(
        ctx: *mut KotlinContext,
        binding: &Binding,
    );
    fn cbm_kotlin_has_delegate_resolution(
        ctx: *const KotlinContext,
        callee: Name,
        site: &RawNode,
    ) -> bool;
    fn cbm_kotlin_inject_delegate_call(
        ctx: *mut KotlinContext,
        callee: Name,
        site: &RawNode,
    );
}

unsafe fn equal(left: Name, right: Name) -> bool {
    left == right
        // SAFETY: The caller lends non-null names as NUL-terminated strings.
        || (!left.is_null() && !right.is_null()
            && unsafe { CStr::from_ptr(left) == CStr::from_ptr(right) })
}

impl DelegateView {
    unsafe fn rows(&self) -> &[Binding] {
        if self.count <= 0 {
            return &[];
        }
        // SAFETY: The native table holds initialized arena-owned rows.
        unsafe { slice::from_raw_parts(self.rows, self.count as usize) }
    }

    unsafe fn select(
        &self,
        scope: *const Scope,
        owner: Name,
        name: Name,
    ) -> Option<Binding> {
        // SAFETY: All rows and names belong to the borrowed resolver.
        unsafe {
            self.rows().iter().rev().copied().find(|row| {
                !row.name.is_null()
                    && equal(row.name, name)
                    && if scope.is_null() {
                        !owner.is_null() && equal(owner, row.owner)
                    } else {
                        scope == row.scope
                    }
            })
        }
    }

    unsafe fn record(&self, ctx: *mut KotlinContext, binding: Binding) {
        if binding.name.is_null()
            || (binding.getter.is_null() && binding.setter.is_null())
        {
            return;
        }
        // SAFETY: Native storage is exclusively borrowed for lookup and update.
        unsafe {
            let match_index = self.rows().iter().position(|row| {
                row.scope == binding.scope
                    && equal(row.owner, binding.owner)
                    && equal(row.name, binding.name)
            });
            if let Some(index) = match_index {
                let row = self.rows.add(index);
                (*row).getter = binding.getter;
                (*row).setter = binding.setter;
            } else {
                cbm_kotlin_append_delegate_binding(ctx, &binding);
            }
        }
    }

    unsafe fn access(&self, expression: BorrowedNode<'_>) -> (bool, bool) {
        let mut child = expression;
        for _ in 0..4 {
            let Some(parent) = child.parent() else { break };
            match parent.kind().to_bytes() {
                b"assignment" => {
                    let count = parent.named_child_count();
                    if count < 2 {
                        return (false, true);
                    }
                    let (Some(lhs), Some(rhs)) =
                        (parent.named_child(0), parent.named_child(count - 1))
                    else {
                        return (false, true);
                    };
                    let lhs = lhs.range();
                    if !lhs.contains(&expression.range().start) {
                        return (true, false);
                    }
                    let rhs_start = rhs.range().start;
                    if rhs_start > lhs.end
                        && self.len >= 0
                        && rhs_start <= self.len as usize
                    {
                        // SAFETY: The bounds are inside the file's live source.
                        let between = unsafe {
                            slice::from_raw_parts(
                                self.source.add(lhs.end),
                                rhs_start - lhs.end,
                            )
                        };
                        // Retain the original source-slice test, including comments.
                        return (
                            between.windows(2).any(|pair| {
                                matches!(
                                    pair,
                                    b"+=" | b"-=" | b"*=" | b"/=" | b"%="
                                )
                            }),
                            true,
                        );
                    }
                    return (false, true);
                }
                b"postfix_expression" | b"prefix_expression"
                    if direct_token(parent, c"++")
                        || direct_token(parent, c"--") =>
                {
                    return (true, true);
                }
                b"navigation_expression"
                | b"parenthesized_expression"
                | b"directly_assignable_expression"
                | b"assignable_expression"
                | b"parenthesized_directly_assignable_expression"
                | b"expression" => child = parent,
                _ => break,
            }
        }
        (true, false)
    }
}

/// # Safety
/// The adapter lends exclusive scope and row storage and live arena-backed strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_register_delegate_binding(
    ctx: *mut KotlinContext,
    view: &DelegateView,
    owner: Name,
    name: Name,
    getter: Name,
    setter: Name,
) {
    let scope = if owner.is_null() {
        view.scope
    } else {
        ptr::null()
    };
    // SAFETY: Every pointer comes from the same live native context.
    unsafe {
        view.record(
            ctx,
            Binding {
                scope,
                owner,
                name,
                getter,
                setter,
            },
        )
    };
}

/// # Safety
/// The adapter lends exclusive row storage and a live lexical scope and name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_clear_delegate_binding(
    view: &DelegateView,
    scope: *const Scope,
    name: Name,
) {
    if scope.is_null() || name.is_null() {
        return;
    }
    // SAFETY: The row can be updated after the lookup borrow ends.
    unsafe {
        let match_index = view.rows().iter().rposition(|row| {
            row.scope == scope && row.owner.is_null() && equal(row.name, name)
        });
        if let Some(index) = match_index {
            let row = view.rows.add(index);
            // Keep the tombstone so the binding cannot fall through to a member.
            (*row).getter = ptr::null();
            (*row).setter = ptr::null();
        }
    }
}

/// # Safety
/// The adapter lends exclusive scope and row storage and live arena-backed strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_copy_field_delegate(
    ctx: *mut KotlinContext,
    view: &DelegateView,
    owner: Name,
    name: Name,
) {
    // SAFETY: Read the member row before appending its lexical copy.
    unsafe {
        if let Some(binding) = view.select(ptr::null(), owner, name) {
            view.record(
                ctx,
                Binding {
                    scope: view.scope,
                    owner: ptr::null(),
                    name,
                    ..binding
                },
            );
        }
    }
}

/// # Safety
/// The view and all nodes and strings borrow the same live resolver context.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_kotlin_resolve_delegate_access(
    ctx: *mut KotlinContext,
    view: &DelegateView,
    name: Name,
    owner: Name,
    expression: &RawNode,
    site: &RawNode,
) {
    if name.is_null() {
        return;
    }
    // SAFETY: All scope ancestors and binding rows outlive the lookup.
    unsafe {
        let mut scope = ptr::null();
        let mut owner = owner;
        if owner.is_null() {
            scope = view.scope;
            while !scope.is_null()
                && cbm_scope_lookup_local(scope, name).is_null()
            {
                scope = (*scope).parent;
            }
            // An ordinary lexical declaration shadows every class binding.
            if scope.is_null() {
                owner = view.class;
            }
        }
        let Some(binding) = view.select(scope, owner, name) else {
            return;
        };
        let (read, write) = view.access(BorrowedNode::from_root(expression));
        for (enabled, callee) in
            [(read, binding.getter), (write, binding.setter)]
        {
            if enabled && !callee.is_null() {
                if !cbm_kotlin_has_delegate_resolution(ctx, callee, site) {
                    cbm_kotlin_emit_bare_call(
                        ctx,
                        site,
                        callee,
                        c"lsp_kt_delegate_access".as_ptr(),
                        ptr::null(),
                        0.90,
                    );
                }
                cbm_kotlin_inject_delegate_call(ctx, callee, site);
            }
        }
    }
}
