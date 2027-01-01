//! Replace the types in Kotlin definitions with the names that the project registers.
//!
//! A stored definition knows only its own file: `.pets.Pet` comes from an import by
//! name, and `Pet` can be in the package of the file or in one of its star imports.
//! With the definitions of all files at hand, both become `pets.Pet`.

use std::collections::{HashMap, HashSet};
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

/// All classes with one registered name.
struct Class<'a> {
    nested: bool,
    private: bool,
    /// Whether another file can write the short name of one of them.
    open: bool,
    /// The files of the private and the nested ones.
    files: Vec<&'a [u8]>,
}

/// The place of a definition, which decides what a short name means.
struct Place<'a> {
    module: &'a [u8],
    package: &'a [u8],
    star_imports: &'a [u8],
}

struct Classes<'a> {
    /// The Java and Kotlin classes by registered name, which leaves out the class around
    /// a nested one: `pets.Cat.Inner` is `pets.Inner`.
    named: HashMap<&'a [u8], Class<'a>>,
    /// The registered names of the Kotlin classes in files without a package, by short name.
    /// They start with the file, since such classes share no package name.
    unpackaged: HashMap<&'a [u8], Vec<&'a [u8]>>,
    /// The short names of nested and of Java classes. Whether a file can mean such a class
    /// is not clear from its name.
    unclear: HashSet<&'a [u8]>,
}

impl<'a> Classes<'a> {
    unsafe fn of(defs: &[CrossDefinition]) -> Self {
        let mut classes = HashMap::<_, Class<'_>>::new();
        let mut unpackaged = HashMap::<_, Vec<_>>::new();
        let mut unclear = HashSet::new();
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
            if let Some((_, short)) = split_last(name) {
                // SAFETY: As above.
                let package = unsafe { bytes(def.namespace) };
                if def.nested || def.language == JAVA {
                    unclear.insert(short);
                } else if package.is_empty() {
                    unpackaged.entry(short).or_default().push(name);
                }
            }
            let class = classes.entry(name).or_insert(Class {
                nested: true,
                private: true,
                open: false,
                files: Vec::new(),
            });
            class.nested &= def.nested;
            class.private &= def.private;
            if def.nested || def.private {
                class.files.push(module);
            } else {
                class.open = true;
            }
        }
        Self {
            named: classes,
            unpackaged,
            unclear,
        }
    }

    fn get(&self, name: &[u8], place: &Place<'_>) -> Option<&Class<'a>> {
        self.named.get(name).filter(|class| {
            !class.private || class.files.contains(&place.module)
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

    /// The only class of this name in the other files without a package. None if the project
    /// also has a nested or a Java class of the name, or if a star import can have one.
    fn without_package(
        &self,
        name: &[u8],
        place: &Place<'_>,
    ) -> Option<Vec<u8>> {
        if !(place.package.is_empty() && place.star_imports.is_empty())
            || self.unclear.contains(name)
        {
            return None;
        }
        let mut seen = self
            .unpackaged
            .get(name)?
            .iter()
            .filter(|class| self.get(class, place).is_some());
        let class = seen.next()?;
        seen.next().is_none().then(|| class.to_vec())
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
        if place.package.is_empty() {
            let own = [place.module, b".", name].concat();
            let classes = self.unpackaged.get(name);
            if classes.is_some_and(|classes| classes.contains(&&own[..])) {
                return Some(own);
            }
        }
        let within = |package: &[u8]| {
            // Another file has to name the class around a nested one.
            self.get(&[package, b".", first].concat(), place).filter(
                |class| class.open || class.files.contains(&place.module),
            )?;
            self.registered(&[package, b".", name].concat(), place)
        };
        // Files without a package can belong to different programs, so a class that the file
        // imports comes before one of another such file.
        let imported = || {
            let mut found = place
                .star_imports
                .split(|&byte| byte == b'|')
                .filter_map(within);
            let class = found.next()?;
            found.all(|other| other == class).then_some(class)
        };
        within(place.package)
            .or_else(imported)
            .or_else(|| self.without_package(name, place))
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
        let class = |nested, private, open, files: &[&'static [u8]]| Class {
            nested,
            private,
            open,
            files: files.to_vec(),
        };
        let top = || class(false, false, true, &[]);
        let classes = Classes {
            unpackaged: HashMap::new(),
            unclear: HashSet::new(),
            named: [
                ("app.Pet", top()),
                ("app.Hid", class(false, true, false, &[b"A"])),
                ("far.Hid", top()),
                ("far.Cat", top()),
                ("far.Inner", class(true, false, false, &[b"A"])),
                ("app.Cat", class(true, false, false, &[b"A"])),
                ("app.Own", class(true, false, false, &[b"B"])),
                // A private class in one file and a nested one in another.
                ("app.Far", class(false, false, false, &[b"A", b"C"])),
                ("far.Far", top()),
                ("app.Near", class(false, false, false, &[b"A", b"B"])),
                ("far.Near", top()),
                ("far.Two", top()),
                ("off.Two", top()),
            ]
            .map(|(name, class)| (name.as_bytes(), class))
            .into(),
        };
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
            ("Far", Some("far.Far")),
            ("Near", Some("app.Near")),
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

    #[test]
    fn files_without_a_package_share_their_classes() {
        let class = |private| Class {
            nested: false,
            private,
            open: !private,
            files: vec![b"p.a.A".as_slice()],
        };
        let classes = Classes {
            named: [
                (b"p.a.A.Pet".as_slice(), class(false)),
                (b"p.a.A.Hid", class(true)),
                (b"p.a.A.Two", class(false)),
                (b"p.b.B.Two", class(false)),
                (b"p.a.A.Inner", class(false)),
                (b"p.a.A.Star", class(false)),
                (b"p.a.A.StarOfLibrary", class(false)),
                (b"lib.Star", class(false)),
            ]
            .into(),
            unclear: [b"Inner".as_slice(), b"Two"].into(),
            unpackaged: [
                (b"Pet".as_slice(), vec![b"p.a.A.Pet".as_slice()]),
                (b"Hid", vec![b"p.a.A.Hid"]),
                (b"Two", vec![b"p.a.A.Two", b"p.b.B.Two"]),
                (b"Inner", vec![b"p.a.A.Inner"]),
                (b"Star", vec![b"p.a.A.Star"]),
                (b"StarOfLibrary", vec![b"p.a.A.StarOfLibrary"]),
            ]
            .into(),
        };
        let name = |ty: &str, module: &'static [u8], package| {
            let place = Place {
                module,
                package,
                star_imports: if ty.starts_with("Star") { b"lib" } else { b"" },
            };
            classes
                .full_name(ty.as_bytes(), &place)
                .map(|name| String::from_utf8(name).unwrap())
        };
        for (ty, module, package, expected) in [
            ("Pet?", b"p.b.B", b"".as_slice(), Some("p.a.A.Pet")),
            ("Pet", b"p.b.B", b"app", None),
            ("Hid", b"p.b.B", b"", None),
            ("Hid", b"p.a.A", b"", Some("p.a.A.Hid")),
            ("Two", b"p.b.B", b"", Some("p.b.B.Two")),
            ("Two", b"p.c.C", b"", None),
            ("Inner", b"p.b.B", b"", None),
            ("Inner", b"p.a.A", b"", Some("p.a.A.Inner")),
            ("Star", b"p.b.B", b"", Some("lib.Star")),
            ("StarOfLibrary", b"p.b.B", b"", None),
            ("Star", b"p.a.A", b"", Some("p.a.A.Star")),
            ("String", b"p.c.C", b"", None),
        ] {
            assert_eq!(name(ty, module, package).as_deref(), expected, "{ty}");
        }
    }
}
