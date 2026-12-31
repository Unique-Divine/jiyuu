//! Replace the types in Kotlin definitions with the names that the project registers.
//!
//! A stored definition knows only its own file: `.pets.Pet` comes from an import by
//! name, and `Pet` can be in the package of the file or in one of its star imports.
//! With the definitions of all files at hand, both become `pets.Pet`.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::{CStr, c_char, c_int};

use crate::ffi_output;
use crate::lang_specs::lang::{JAVA, KOTLIN};
use crate::native_type_registry::{Arena, cbm_arena_alloc, cbm_arena_strndup};
use crate::python_registry_text::CrossDefinition;

type Name = *const c_char;

/// The bytes of a name that the definitions own, or none for null.
unsafe fn bytes<'a>(name: Name) -> &'a [u8] {
    if name.is_null() {
        return b"";
    }
    // SAFETY: The caller lends a C string that outlives this pass.
    unsafe { CStr::from_ptr(name) }.to_bytes()
}

#[derive(Clone, Copy)]
struct Class<'a> {
    nested: bool,
    /// Its file, or none if several files have a class of this name.
    module: Option<&'a [u8]>,
    /// The file that alone sees a private class.
    private_in: Option<&'a [u8]>,
}

/// The place of a definition, which decides what a short name means.
struct Place<'a> {
    module: &'a [u8],
    package: &'a [u8],
    star_imports: &'a [u8],
}

/// The Java and Kotlin classes by registered name, which leaves out the class around
/// a nested one: `pets.Cat.Inner` is `pets.Inner`.
struct Classes<'a>(HashMap<&'a [u8], Class<'a>>);

impl<'a> Classes<'a> {
    unsafe fn of(defs: &[CrossDefinition]) -> Self {
        let mut classes = HashMap::new();
        for def in defs
            .iter()
            .filter(|def| def.language == KOTLIN || def.language == JAVA)
        {
            // SAFETY: The caller lends the definitions and their strings.
            let (label, name, module) = unsafe {
                (bytes(def.label), bytes(def.qualified), bytes(def.module))
            };
            if !matches!(label, b"Class" | b"Interface" | b"Enum" | b"Type") {
                continue;
            }
            let class = Class {
                nested: def.nested,
                module: Some(module),
                private_in: def.private.then_some(module),
            };
            match classes.entry(name) {
                Entry::Vacant(slot) => {
                    slot.insert(class);
                }
                Entry::Occupied(mut slot) => {
                    let known: &mut Class<'_> = slot.get_mut();
                    known.nested &= class.nested;
                    known.module =
                        known.module.filter(|_| known.module == class.module);
                    known.private_in = known.private_in.and(class.private_in);
                }
            }
        }
        Self(classes)
    }

    fn get(&self, name: &[u8], place: &Place<'_>) -> Option<Class<'a>> {
        self.0.get(name).copied().filter(|class| {
            class.private_in.is_none_or(|module| module == place.module)
        })
    }

    /// The registered name of the class with this full name.
    fn registered(&self, path: &[u8], place: &Place<'_>) -> Option<Vec<u8>> {
        if self.get(path, place).is_some() {
            return Some(path.to_vec());
        }
        let (outer, name) = split_last(path)?;
        let outer = self.registered(outer, place)?;
        let (package, _) = split_last(&outer)?;
        let nested = [package, b".", name].concat();
        self.get(&nested, place)?.nested.then_some(nested)
    }

    /// The full name of a type, without `?` and type arguments. None if the type is
    /// no plain name, or if no class of the project fits a short name.
    fn full_name(&self, ty: &[u8], place: &Place<'_>) -> Option<Vec<u8>> {
        let end = ty.iter().position(|byte| b"<?".contains(byte));
        let name = &ty[..end.unwrap_or(ty.len())];
        if name.is_empty() || name.iter().any(|byte| b"( ,|".contains(byte)) {
            return None;
        }
        if let Some(path) = name.strip_prefix(b".") {
            let class = self.registered(path, place);
            return Some(class.unwrap_or_else(|| path.to_vec()));
        }
        let first = name.split(|&byte| byte == b'.').next()?;
        let within = |package: &[u8]| {
            // Another file has to name the class around a nested one.
            self.get(&[package, b".", first].concat(), place).filter(
                |class| !class.nested || class.module == Some(place.module),
            )?;
            self.registered(&[package, b".", name].concat(), place)
        };
        within(place.package).or_else(|| {
            let mut found = place
                .star_imports
                .split(|&byte| byte == b'|')
                .filter_map(within);
            let class = found.next()?;
            found.all(|other| other == class).then_some(class)
        })
    }

    /// `open:.pets.Dog|-hid:Dog` with full names.
    fn properties(&self, list: &[u8], place: &Place<'_>) -> Vec<u8> {
        map_list(list, |entry| {
            let colon = entry.iter().position(|&byte| byte == b':')?;
            let (name, ty) = entry.split_at(colon + 1);
            Some([name, &self.full_name(ty, place)?].concat())
        })
    }
}

fn split_last(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let dot = path.iter().rposition(|&byte| byte == b'.')?;
    Some((&path[..dot], &path[dot + 1..]))
}

/// Replace the entries of a `|` list for which `change` has a value.
fn map_list(list: &[u8], change: impl Fn(&[u8]) -> Option<Vec<u8>>) -> Vec<u8> {
    list.split(|&byte| byte == b'|')
        .map(|entry| change(entry).unwrap_or_else(|| entry.to_vec()))
        .collect::<Vec<_>>()
        .join(&b'|')
}

unsafe fn store(arena: *mut Arena, slot: &mut Name, text: &[u8]) {
    // SAFETY: The arena copies the text, and the definitions borrow from it.
    let copy =
        unsafe { cbm_arena_strndup(arena, text.as_ptr().cast(), text.len()) };
    if !copy.is_null() {
        *slot = copy;
    }
}

/// # Safety
///
/// The definition's strings, its parameter array and the arena are live.
unsafe fn resolve(
    arena: *mut Arena,
    classes: &Classes<'_>,
    def: &mut CrossDefinition,
) {
    // SAFETY: The caller lends the definition. Its parameter array can be shared
    // with other copies of the definition, so the new names get their own array.
    unsafe {
        let place = Place {
            module: bytes(def.module),
            package: bytes(def.namespace),
            star_imports: bytes(def.usings),
        };
        for slot in [
            &mut def.returns,
            &mut def.lambda_receiver,
            &mut def.lambda_it,
        ] {
            if let Some(name) = classes.full_name(bytes(*slot), &place) {
                store(arena, slot, &name);
            }
        }
        if !def.bases.is_null() {
            let bases = map_list(bytes(def.bases), |base| {
                classes.full_name(base, &place)
            });
            store(arena, &mut def.bases, &bases);
        }
        if !def.fields.is_null() {
            let fields = classes.properties(bytes(def.fields), &place);
            store(arena, &mut def.fields, &fields);
        }
        let count = usize::try_from(def.param_count).unwrap_or(0);
        if count == 0 || def.params.is_null() {
            return;
        }
        let params =
            cbm_arena_alloc(arena, count * size_of::<Name>()).cast::<Name>();
        if params.is_null() {
            return;
        }
        for index in 0..count {
            let mut param = *def.params.add(index);
            if let Some(name) = classes.full_name(bytes(param), &place) {
                store(arena, &mut param, &name);
            }
            params.add(index).write(param);
        }
        ffi_output::written(params, count);
        def.params = params;
    }
}

/// # Safety
///
/// `defs` holds `count` definitions of the project. Their strings and the arena
/// outlive every use of the definitions.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_kotlin_resolve_types(
    arena: *mut Arena,
    defs: *mut CrossDefinition,
    count: c_int,
) {
    let count = usize::try_from(count).unwrap_or(0);
    if defs.is_null() || count == 0 {
        return;
    }
    // SAFETY: The caller lends the array for this call.
    unsafe {
        let defs = std::slice::from_raw_parts_mut(defs, count);
        if !defs.iter().any(|def| def.language == KOTLIN) {
            return;
        }
        let classes = Classes::of(defs);
        for def in defs.iter_mut().filter(|def| def.language == KOTLIN) {
            resolve(arena, &classes, def);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_package_nesting_and_star_imports() {
        let open = |nested| Class {
            nested,
            module: Some(b"A"),
            private_in: None,
        };
        let hidden = Class {
            nested: false,
            module: Some(b"A"),
            private_in: Some(b"A"),
        };
        let classes = Classes(
            [
                ("app.Pet", open(false)),
                ("app.Hid", hidden),
                ("far.Hid", open(false)),
                ("far.Cat", open(false)),
                ("far.Inner", open(true)),
                ("app.Cat", open(true)),
                (
                    "app.Own",
                    Class {
                        module: Some(b"B"),
                        ..open(true)
                    },
                ),
                ("far.Two", open(false)),
                ("off.Two", open(false)),
            ]
            .map(|(name, class)| (name.as_bytes(), class))
            .into(),
        );
        let place = Place {
            module: b"B",
            package: b"app",
            star_imports: b"far|off|none",
        };
        let name = |ty: &str| {
            classes
                .full_name(ty.as_bytes(), &place)
                .map(|name| String::from_utf8(name).unwrap())
        };
        for (ty, expected) in [
            ("Pet", Some("app.Pet")),
            ("Pet<Int>?", Some("app.Pet")),
            (".app.Pet?", Some("app.Pet")),
            (".java.util.UUID", Some("java.util.UUID")),
            ("Cat", Some("far.Cat")),
            ("Cat.Inner", Some("far.Inner")),
            ("Inner", None),
            ("Own", Some("app.Own")),
            (".far.Cat.Inner", Some("far.Inner")),
            ("Hid", Some("far.Hid")),
            ("Two", None),
            ("String", None),
            ("(Pet) -> Unit", None),
            ("?", None),
            ("", None),
        ] {
            assert_eq!(name(ty).as_deref(), expected, "{ty}");
        }
        assert_eq!(
            classes.properties(b"open:.far.Cat|-hid:Pet|n:Int", &place),
            b"open:far.Cat|-hid:app.Pet|n:Int"
        );
    }
}
