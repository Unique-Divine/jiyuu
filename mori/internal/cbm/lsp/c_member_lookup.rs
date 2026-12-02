//! Receiver simplification and member lookup for C and C++.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr::{self, null};

use crate::c_field_lookup::{RecordRow, VisitShort};
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{
    TYPE_FUNC, TYPE_NAMED, TYPE_PARAM, TYPE_POINTER, TYPE_TEMPLATE, Type,
    cbm_type_unknown,
};
use crate::java_access::cbm_type_is_unknown;
use crate::native_scope::{Scope, cbm_scope_lookup};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_sprintf,
    cbm_registry_lookup_method, cbm_registry_lookup_type,
};
use crate::ts_conditional::{ALIAS, cbm_type_resolve_alias};
use crate::ts_member_lookup::cbm_type_substitute;
use crate::ts_relater::terminated;

const MAX_LOOKUP_DEPTH: c_int = 16;
pub(crate) const REFERENCE: u32 = 12;
pub(crate) const RVALUE_REF: u32 = 13;

type Name = *const c_char;
type Names = *const Name;
type Method = *const RegisteredFunc;

/// Prefix of CBMRegisteredType through its template parameter vector.
#[repr(C)]
struct MemberOwner {
    _qualified_name: Name,
    _short_name: Name,
    _field_names: Names,
    _field_types: *const Type,
    _method_names: Names,
    _method_qns: Names,
    bases: Names,
    alias: Name,
    type_params: Names,
}

/// Prefix of CBMRegisteredFunc through its template parameters.
#[repr(C)]
pub(crate) struct FunctionRow {
    pub(crate) qualified: Name,
    pub(crate) receiver: Name,
    pub(crate) short: Name,
    pub(crate) signature: Type,
    pub(crate) type_params: Names,
}

/// CBMType with the alias member of its union active.
#[repr(C)]
struct Alias {
    _kind: u32,
    data: AliasData,
}

#[repr(C)]
struct AliasData {
    _qualified_name: Name,
    underlying: Type,
}

/// C owns the registry, scope, and negative memo and lends them for one lookup.
#[repr(C)]
struct Context {
    native: *mut c_void,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    scope: *const Scope,
    module: Name,
    module_len: usize,
    registry_shared: bool,
    visit_short: VisitShort,
    memo_contains: unsafe extern "C" fn(*const c_void, u64) -> bool,
    memo_insert: unsafe extern "C" fn(*mut c_void, u64),
}

unsafe extern "C" {
    fn cbm_rust_c_neg_memo_hash(receiver: Name, name: Name) -> u64;
}

pub(crate) unsafe fn type_name(ty: Type) -> Name {
    // SAFETY: The tag identifies the active type union member.
    unsafe {
        ty.as_ref().map_or(null(), |ty| match ty.kind {
            TYPE_NAMED => ty.data.name,
            TYPE_TEMPLATE => ty.data.template.name,
            _ => null(),
        })
    }
}

impl Context {
    unsafe fn arena_prefixed(&self, name: Name) -> Name {
        // SAFETY: Both inputs are terminated names borrowed from C.
        unsafe {
            cbm_arena_sprintf(self.arena, c_str(c"%s.%s"), self.module, name)
        }
    }

    unsafe fn stack_prefixed(
        &self,
        name: Name,
        buffer: &mut MaybeUninit<[c_char; 1024]>,
    ) -> Name {
        // SAFETY: Both names are terminated. The module byte length is cached by C.
        unsafe {
            let name_len = libc::strlen(name);
            let len = self.module_len + 1 + name_len + 1;
            if len > 1024 {
                return self.arena_prefixed(name);
            }
            let out = buffer.as_mut_ptr().cast::<c_char>();
            ptr::copy_nonoverlapping(self.module, out, self.module_len);
            out.add(self.module_len).write(b'.' as c_char);
            ptr::copy_nonoverlapping(
                name,
                out.add(self.module_len + 1),
                name_len + 1,
            );
            written(out, len);
            out
        }
    }

    unsafe fn owner(&self, name: Name) -> Option<&MemberOwner> {
        // SAFETY: The registry owns the returned row and its fields.
        unsafe {
            let mut owner = cbm_registry_lookup_type(self.registry, name);
            if owner.is_null() && !self.module.is_null() {
                owner = cbm_registry_lookup_type(
                    self.registry,
                    self.arena_prefixed(name),
                );
            }
            owner.cast::<MemberOwner>().as_ref()
        }
    }

    unsafe fn lookup(&self, receiver: Name, name: Name, depth: c_int) -> Method {
        if receiver.is_null() || name.is_null() || depth > MAX_LOOKUP_DEPTH {
            return null();
        }

        // SAFETY: Recursive keys come from the same borrowed registry or scope.
        unsafe {
            let direct =
                cbm_registry_lookup_method(self.registry, receiver, name);
            if !direct.is_null() {
                return direct;
            }

            let memo_key = (depth == 0 && self.registry_shared)
                .then(|| cbm_rust_c_neg_memo_hash(receiver, name));
            let memo_hit = memo_key
                .is_some_and(|key| (self.memo_contains)(self.native, key));
            if !memo_hit && !self.module.is_null() {
                let mut buffer = MaybeUninit::uninit();
                let prefixed = self.stack_prefixed(receiver, &mut buffer);
                let method =
                    cbm_registry_lookup_method(self.registry, prefixed, name);
                if !method.is_null() {
                    return method;
                }
            }

            // A lexical alias can change even when the shared registry is sealed.
            let scoped = cbm_scope_lookup(self.scope, receiver);
            if !scoped.is_null() && (*scoped).kind == ALIAS {
                let underlying = cbm_type_resolve_alias(scoped);
                if !underlying.is_null() && !cbm_type_is_unknown(underlying) {
                    let target = type_name(underlying);
                    if !target.is_null() {
                        let found = self.lookup(target, name, depth + 1);
                        if !found.is_null() {
                            return found;
                        }
                    }
                }
            }
            if memo_hit {
                return null();
            }

            let mut owner: *const RegisteredType =
                cbm_registry_lookup_type(self.registry, receiver);
            if owner.is_null() && !self.module.is_null() {
                let mut buffer = MaybeUninit::uninit();
                let prefixed = self.stack_prefixed(receiver, &mut buffer);
                owner = cbm_registry_lookup_type(self.registry, prefixed);
            }
            if let Some(owner) = owner.cast::<MemberOwner>().as_ref() {
                if !owner.alias.is_null() {
                    let found = self.lookup(owner.alias, name, depth + 1);
                    if !found.is_null() {
                        return found;
                    }
                }
                for base in terminated(owner.bases) {
                    let found = self.lookup(base, name, depth + 1);
                    if !found.is_null() {
                        return found;
                    }
                }
            }

            if depth == 0 && !self.registry.is_null() {
                // strrchr returns a pointer into the original terminated string.
                let dot = libc::strrchr(receiver, b'.'.into());
                let short = if dot.is_null() { receiver } else { dot.add(1) };
                let mut search = ShortName {
                    receiver,
                    short: CStr::from_ptr(short).to_bytes(),
                    module: self.module,
                    module_len: self.module_len,
                    best: null(),
                };
                (self.visit_short)(
                    self.native,
                    short,
                    select_short,
                    ptr::from_mut(&mut search).cast(),
                );
                if !search.best.is_null() {
                    let found = self.lookup(search.best, name, depth + 1);
                    if !found.is_null() {
                        return found;
                    }
                }
            }
            if let Some(key) = memo_key {
                (self.memo_insert)(self.native, key);
            }
            null()
        }
    }
}

struct ShortName<'a> {
    receiver: Name,
    short: &'a [u8],
    module: Name,
    module_len: usize,
    best: Name,
}

unsafe extern "C" fn select_short(data: *mut c_void, row: RecordRow) -> bool {
    if row.qualified_name.is_null() {
        return true;
    }
    // SAFETY: The registry lends the row and visits the search state synchronously.
    unsafe {
        let search = &mut *data.cast::<ShortName<'_>>();
        let name = CStr::from_ptr(row.qualified_name).to_bytes();
        if name.len() <= search.short.len() + 1
            || !name
                .strip_suffix(search.short)
                .is_some_and(|prefix| prefix.ends_with(b"."))
            || libc::strcmp(row.qualified_name, search.receiver) == 0
        {
            return true;
        }
        search.best = row.qualified_name;
        search.module.is_null()
            || libc::strncmp(
                row.qualified_name,
                search.module,
                search.module_len,
            ) != 0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_lookup_member(
    ctx: &Context,
    receiver: Name,
    name: Name,
    depth: c_int,
) -> Method {
    // SAFETY: C calls with a live context and borrowed names.
    unsafe { ctx.lookup(receiver, name, depth) }
}

fn smart_pointer(name: &CStr) -> bool {
    let name = name.to_bytes();
    let short = name.rsplit(|&byte| byte == b'.').next().unwrap_or_default();
    matches!(
        short,
        b"unique_ptr"
            | b"shared_ptr"
            | b"weak_ptr"
            | b"auto_ptr"
            | b"scoped_ptr"
    ) && (name.windows(3).any(|part| part == b"std")
        || name.windows(5).any(|part| part == b"boost"))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_is_smart_ptr(name: Name) -> bool {
    // SAFETY: C supplies a terminated name or NULL.
    !name.is_null() && smart_pointer(unsafe { CStr::from_ptr(name) })
}

unsafe fn first_return(method: Method) -> Option<Type> {
    // SAFETY: A function signature borrows a null-terminated return vector.
    unsafe {
        let signature =
            method.cast::<FunctionRow>().as_ref()?.signature.as_ref()?;
        if signature.kind != TYPE_FUNC {
            return None;
        }
        let ret = *signature.data.signature.returns.as_ref()?;
        (!ret.is_null()).then_some(ret)
    }
}

unsafe fn unwrap_pointer(ty: Type) -> Type {
    // SAFETY: The tag identifies the active type union member.
    unsafe {
        if (*ty).kind == TYPE_POINTER {
            (*ty).data.element
        } else {
            ty
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_c_simplify_type(
    ctx: &Context,
    mut ty: Type,
    unwrap: bool,
    in_template: bool,
    param_names: Names,
    param_defaults: *const Type,
    param_count: c_int,
) -> Type {
    // SAFETY: The context, types and their arrays are borrowed from the native resolver.
    unsafe {
        for _ in 0..64 {
            let Some(value) = ty.as_ref() else { break };
            match value.kind {
                ALIAS => {
                    let underlying = (*ty.cast::<Alias>()).data.underlying;
                    if underlying.is_null() {
                        break;
                    }
                    ty = underlying;
                    continue;
                }
                TYPE_PARAM if in_template => {
                    let name = value.data.name;
                    if name.is_null() || param_names.is_null() {
                        break;
                    }
                    let default = (0..param_count as isize)
                        .find(|&i| {
                            let param = *param_names.offset(i);
                            !param.is_null() && libc::strcmp(param, name) == 0
                        })
                        .map_or(null(), |i| *param_defaults.offset(i));
                    if default.is_null() {
                        break;
                    }
                    ty = default;
                    continue;
                }
                REFERENCE | RVALUE_REF => {
                    ty = value.data.element;
                    continue;
                }
                _ if !unwrap => break,
                TYPE_POINTER => ty = value.data.element,
                TYPE_NAMED => {
                    let method = cbm_registry_lookup_method(
                        ctx.registry,
                        value.data.name,
                        c_str(c"operator->"),
                    );
                    if let Some(ret) = first_return(method) {
                        ty = unwrap_pointer(ret);
                    }
                }
                TYPE_TEMPLATE => {
                    let template = value.data.template;
                    if cbm_rust_c_is_smart_ptr(template.name)
                        && template.count > 0
                        && !template.args.is_null()
                    {
                        ty = *template.args;
                        break;
                    }
                    let method =
                        ctx.lookup(template.name, c_str(c"operator->"), 0);
                    if let Some(mut ret) = first_return(method) {
                        if matches!(
                            (*ret).kind,
                            TYPE_PARAM | TYPE_POINTER | REFERENCE
                        ) {
                            let params = ctx
                                .owner(template.name)
                                .map_or(null(), |row| row.type_params);
                            ret = if params.is_null() {
                                let names = [
                                    c_str(c"T"),
                                    c_str(c"K"),
                                    c_str(c"V"),
                                    null(),
                                ];
                                let mut args = [null(); 3];
                                for (i, arg) in args
                                    .iter_mut()
                                    .take(template.count.max(0) as usize)
                                    .enumerate()
                                {
                                    *arg = *template.args.add(i);
                                }
                                written(names.as_ptr(), names.len());
                                written(args.as_ptr(), args.len());
                                cbm_type_substitute(
                                    ctx.arena,
                                    ret,
                                    names.as_ptr(),
                                    args.as_ptr(),
                                )
                            } else {
                                cbm_type_substitute(
                                    ctx.arena,
                                    ret,
                                    params,
                                    template.args,
                                )
                            };
                        }
                        ty = unwrap_pointer(ret);
                    }
                }
                _ => {}
            }
            break;
        }
        if ty.is_null() { cbm_type_unknown() } else { ty }
    }
}
