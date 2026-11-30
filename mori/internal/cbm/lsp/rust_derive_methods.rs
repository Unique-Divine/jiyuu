//! Register the method signatures synthesized for the existing Rust derive list.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{self, null};

use crate::ffi_output;
use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_func, cbm_type_named, cbm_type_unknown,
};
use crate::go_registry_defs::cbm_label_is_type_like;
use crate::native_type_registry::{
    RegisteredType, TypeRegistry, cbm_arena_alloc,
};
use crate::php_names::cbm_arena_sprintf;
use crate::rust_local_defs::{
    FileDefs, Routine, TRAIT_IMPL, cbm_rust_local_add_routine,
    cbm_rust_local_def,
};
use crate::rust_registry_traits::cbm_rust_registry_embedded;

type Name = *const c_char;
type Derived = (&'static CStr, &'static [(&'static CStr, Return)]);

#[derive(Clone, Copy)]
enum Return {
    Unknown,
    Boolean,
    Unit,
    Receiver,
}

fn derived(name: &[u8]) -> Option<Derived> {
    use Return::{Boolean, Receiver, Unit, Unknown};
    Some(match name {
        b"Clone" => (c"core.clone.Clone", &[(c"clone", Unknown)]),
        b"Copy" => (c"core.marker.Copy", &[]),
        b"Debug" => (c"core.fmt.Debug", &[(c"fmt", Unknown)]),
        b"Display" => (c"core.fmt.Display", &[(c"fmt", Unknown)]),
        b"Default" => (c"core.default.Default", &[(c"default", Receiver)]),
        b"PartialEq" => {
            (c"core.cmp.PartialEq", &[(c"eq", Boolean), (c"ne", Boolean)])
        }
        b"Eq" => (c"core.cmp.Eq", &[]),
        b"PartialOrd" => (
            c"core.cmp.PartialOrd",
            &[
                (c"partial_cmp", Unknown),
                (c"lt", Boolean),
                (c"le", Boolean),
            ],
        ),
        b"Ord" => (c"core.cmp.Ord", &[(c"cmp", Unknown)]),
        b"Hash" => (c"core.hash.Hash", &[(c"hash", Unit)]),
        b"Send" => (c"core.marker.Send", &[]),
        b"Sync" => (c"core.marker.Sync", &[]),
        b"Serialize" => (c"serde.Serialize", &[(c"serialize", Unknown)]),
        b"Deserialize" => (c"serde.Deserialize", &[(c"deserialize", Receiver)]),
        b"Parser" => (
            c"clap.Parser",
            &[
                (c"parse", Receiver),
                (c"try_parse", Receiver),
                (c"parse_from", Receiver),
                (c"try_parse_from", Receiver),
            ],
        ),
        b"Args" => (c"clap.Args", &[]),
        b"Subcommand" => (c"clap.Subcommand", &[]),
        b"ValueEnum" => (c"clap.ValueEnum", &[]),
        b"Error" => (c"core.error.Error", &[]),
        _ => return None,
    })
}

fn names(decorator: &[u8]) -> impl Iterator<Item = &[u8]> {
    let args = decorator
        .windows(6)
        .position(|word| word == b"derive")
        .and_then(|at| {
            let args = &decorator[at..];
            let open = args.iter().position(|&byte| byte == b'(')?;
            let args = &args[open + 1..];
            let close = args.iter().position(|&byte| byte == b')')?;
            Some(&args[..close])
        })
        .unwrap_or_default();
    args.split(|&byte| matches!(byte, b',' | b' '))
        .filter_map(|word| {
            let name = word
                .windows(2)
                .rposition(|pair| pair == b"::")
                .map_or(word, |index| &word[index + 2..]);
            (!name.is_empty() && name.len() <= 64).then_some(name)
        })
}

unsafe extern "C" {
    pub(super) fn cbm_rust_local_first_type(
        registry: *mut TypeRegistry,
        index: *const c_void,
        name: Name,
    ) -> *mut RegisteredType;
}

/// # Safety
/// The extracted receiver and mutable native type row must stay live.
unsafe fn register(
    file: &FileDefs,
    row: *mut RegisteredType,
    qualified: Name,
    derived: Derived,
) {
    let (trait_name, methods) = derived;
    // SAFETY: The mutable row and every copied name belong to this build.
    unsafe {
        let trait_name = ffi_output::c_str(trait_name);
        let field = cbm_rust_registry_embedded(row);
        let old = *field;
        let mut count = 0;
        if !old.is_null() {
            while !(*old.add(count)).is_null() {
                count += 1;
            }
        }
        let Some(bytes) = (count + 2).checked_mul(size_of::<Name>()) else {
            return;
        };
        let new = cbm_arena_alloc(file.arena, bytes).cast::<Name>();
        if new.is_null() {
            return;
        }
        if count != 0 {
            ptr::copy_nonoverlapping(old, new, count);
            ffi_output::written(new, count);
        }
        // Derive synthesis appends repeated entries in decorator order.
        ffi_output::write(new.add(count), trait_name);
        ffi_output::write(new.add(count + 1), null());
        ffi_output::write(field, new);

        for &(short, kind) in methods {
            let short_name = ffi_output::c_str(short);
            let full = cbm_arena_sprintf(
                file.arena,
                ffi_output::c_str(c"%s.%s"),
                qualified,
                short_name,
            );
            let ty = match kind {
                Return::Unknown => cbm_type_unknown(),
                Return::Boolean => cbm_type_builtin(
                    file.arena.cast(),
                    ffi_output::c_str(c"bool"),
                ),
                Return::Unit => {
                    cbm_type_builtin(file.arena.cast(), ffi_output::c_str(c"()"))
                }
                Return::Receiver => cbm_type_named(file.arena.cast(), qualified),
            };
            let returns = cbm_arena_alloc(file.arena, 2 * size_of::<Type>())
                .cast::<Type>();
            if returns.is_null() {
                return;
            }
            ffi_output::write(returns, ty);
            ffi_output::write(returns.add(1), null());
            let row = Routine {
                qualified: full,
                name: short_name,
                receiver: qualified,
                signature: cbm_type_func(
                    file.arena.cast(),
                    null(),
                    null(),
                    returns,
                ),
                trait_name,
                flags: TRAIT_IMPL,
            };
            ffi_output::written(&row, 1);
            cbm_rust_local_add_routine(file.registry, &row);
        }
    }
}

/// # Safety
/// The local registry and definition index must be initialized and exclusive.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_register_derive_methods(file: &FileDefs) {
    // SAFETY: The extractor owns the terminated list and all decorator strings.
    unsafe {
        for index in 0..file.count {
            let def = cbm_rust_local_def(file.result, index);
            if def.qualified_name.is_null()
                || def.name.is_null()
                || !cbm_label_is_type_like(def.label)
                || def.decorators.is_null()
            {
                continue;
            }
            for i in 0.. {
                let decorator = *def.decorators.add(i);
                if decorator.is_null() {
                    break;
                }
                for info in names(CStr::from_ptr(decorator).to_bytes())
                    .filter_map(derived)
                {
                    let row = cbm_rust_local_first_type(
                        file.registry,
                        file.type_index,
                        def.qualified_name,
                    );
                    if !row.is_null() {
                        register(file, row, def.qualified_name, info);
                    }
                }
            }
        }
    }
}
