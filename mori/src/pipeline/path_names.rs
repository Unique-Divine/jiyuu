//! The names that a new or deleted file gives or takes away by its path. Other
//! files can import it by such a name, so they are read again.

use crate::closure_names::{DEFINITION, ENTRY, FILE, FIRST_FILE, MODULE};
use crate::import_path::stem;
use serde_json::Value;
use std::ffi::{CStr, c_int};

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
// Keep the discriminants aligned with cbm_path_language_t.
enum Language {
    /// Mori does not know how other files refer to such a file.
    Unknown = 0,
    /// Text such as Markdown or JSON, which nobody imports by a module name.
    Data = 1,
    /// Only C makes this value.
    #[allow(dead_code)]
    Code = 2,
    Go = 3,
    Rust = 4,
    /// JavaScript or TypeScript.
    Script = 5,
}

struct Change<'a> {
    path: &'a [u8],
    deleted: bool,
    language: Language,
    /// The paths of the other generation: the stored ones for a new file, and
    /// the current ones for a deleted file.
    others: &'a [&'a [u8]],
    /// Path aliases without a wildcard, and what they stand for.
    aliases: &'a [(&'a [u8], &'a [u8])],
}

type Put<'a> = &'a mut dyn FnMut(&[u8], c_int);

fn base(path: &[u8]) -> &[u8] {
    path.rsplit(|&b| b == b'/').next().unwrap_or(path)
}

/// Give the names of the path to `put`. The result is the reason why a repair
/// cannot find all users of the file, if there is one. `read` and `exists` take
/// paths in the project.
fn path_names(
    change: &Change,
    read: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    exists: &dyn Fn(&[u8]) -> bool,
    put: Put,
) -> Option<&'static CStr> {
    let Change { path, language, .. } = *change;
    if language == Language::Unknown {
        return (!change.deleted).then_some(c"new_file_language");
    }
    let base = base(path);
    let folder = &path[..path.len() - base.len()];
    let is_known = change.others.iter().any(|other| self::base(other) == base);
    put(path, if is_known { FILE } else { FIRST_FILE });
    for (end, _) in path.iter().enumerate().filter(|(_, b)| **b == b'/') {
        let below = &path[..=end];
        if !change.others.iter().any(|other| other.starts_with(below)) {
            put(self::base(&path[..end]), MODULE);
        }
    }
    if language == Language::Data {
        return None;
    }
    // A dot at the start is part of the name, as in `.eslintrc.js`.
    let hidden = usize::from(base.starts_with(b"."));
    let dot = base[hidden..].iter().position(|&b| b == b'.');
    let stem = &base[..dot.map_or(base.len(), |at| at + hidden)];
    let is_entry = matches!(stem, b"index" | b"__init__" | b"mod" | b"lib");
    put(stem, if is_entry { ENTRY } else { MODULE });
    if language == Language::Rust && base == b"lib.rs" {
        // Other crates write the name in Cargo.toml.
        return Some(c"crate_root_changed");
    }
    if language == Language::Go && exists(&[folder, b"go.mod"].concat()) {
        // Importers write the path of the module.
        return Some(c"module_root_changed");
    }
    if !folder.is_empty() && (is_entry || language == Language::Go) {
        put(self::base(&folder[..folder.len() - 1]), MODULE);
    }
    if language == Language::Script {
        package_names(change, base, is_entry, read, put);
    }
    None
}

/// Does a path in the manifest name the file? `dist/hue.js` stands for
/// `src/hue.ts` too, and `dist/*-part.js` for `src/low-part.ts`. A `*` alone is
/// written out by the importer.
fn lists(manifest: &Value, file: &[u8]) -> bool {
    match manifest {
        Value::String(path) => {
            let listed = stem(base(path.as_bytes()));
            let name = stem(file);
            match listed.iter().position(|&b| b == b'*') {
                None => listed == name,
                Some(at) => {
                    let (start, end) = (&listed[..at], &listed[at + 1..]);
                    listed.len() > 1
                        && name.len() >= listed.len()
                        && name.starts_with(start)
                        && name.ends_with(end)
                }
            }
        }
        Value::Array(items) => items.iter().any(|item| lists(item, file)),
        Value::Object(fields) => fields.values().any(|item| lists(item, file)),
        _ => false,
    }
}

/// Names under which code can import the file without writing its path: a path
/// alias, and the name of a package that lists the file or is entered by it.
/// The folder `src` of a package is its entry if the listed file is built.
fn package_names(
    change: &Change,
    base: &[u8],
    is_entry: bool,
    read: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    put: Put,
) {
    let path = change.path;
    let extension = base.iter().rev().position(|&b| b == b'.');
    let stem = &path[..path.len() - extension.map_or(0, |len| len + 1)];
    for (alias, target) in change.aliases {
        if target.starts_with(stem) || path.starts_with(target) {
            put(alias, MODULE);
        }
    }
    let folders = (0..=path.len() - base.len())
        .rev()
        .filter(|&end| end == 0 || path[end - 1] == b'/');
    for end in folders {
        let Some(text) = read(&[&path[..end], b"package.json"].concat()) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&text) else {
            continue;
        };
        let first_source = || {
            path[end..].starts_with(b"src/")
                && !change
                    .others
                    .iter()
                    .any(|other| other.starts_with(&path[..end + 4]))
        };
        if let Some(name) = manifest["name"].as_str()
            && (is_entry
                || text.windows(base.len()).any(|part| part == base)
                || lists(&manifest, base)
                || first_source())
        {
            put(name.as_bytes(), MODULE);
        }
    }
}

/// A module passes on what it imports, so the names that a new or deleted
/// Python file binds count as well.
fn bound_names(surface: &[u8], put: Put) {
    let surface = serde_json::from_slice(surface).unwrap_or(Value::Null);
    let events = surface["py"]["events"].as_array();
    for name in events.into_iter().flatten().filter_map(|e| e["n"].as_str()) {
        put(name.as_bytes(), DEFINITION);
    }
}

#[cfg(feature = "native-engine-abi")]
pub(crate) mod ffi {
    use super::{Change, Language, bound_names, path_names};
    use crate::delta_rows_ffi::{bytes, list};
    use crate::settings::ffi::path;
    use crate::source_text::source_text;
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::fs::File;
    use std::io::Read;
    use std::ptr::null;
    use std::slice::from_raw_parts;

    /// A larger manifest is not read.
    const LARGEST: u64 = 16 << 20;

    /// Layout of `cbm_path_alias_t` in `path_alias.h`.
    #[repr(C)]
    struct Alias {
        alias_prefix: *const c_char,
        alias_suffix: *const c_char,
        target_prefix: *const c_char,
        target_suffix: *const c_char,
        has_wildcard: bool,
    }

    /// Layout of `cbm_path_alias_map_t`.
    #[repr(C)]
    struct Map {
        entries: *const Alias,
        count: c_int,
        base_url: *const c_char,
    }

    /// Layout of `cbm_path_alias_scope_t`.
    #[repr(C)]
    pub(crate) struct Scope {
        dir_prefix: *const c_char,
        pub(crate) source_rel_path: *const c_char,
        map: *const Map,
    }

    /// Layout of `cbm_path_alias_collection_t`.
    #[repr(C)]
    pub(crate) struct Aliases {
        pub(crate) scopes: *const Scope,
        pub(crate) count: c_int,
    }

    #[repr(C)]
    struct PathChange {
        repo: *const c_char,
        path: *const c_char,
        deleted: bool,
        language: Language,
        others: *const *const c_char,
        other_count: c_int,
        aliases: *const Aliases,
    }

    type PutName =
        unsafe extern "C" fn(*mut c_void, *const c_char, usize, c_int);

    /// # Safety
    /// `rows` points to `count` rows that live as long as the result.
    pub(crate) unsafe fn rows<'a, T>(rows: *const T, count: c_int) -> &'a [T] {
        if rows.is_null() || count <= 0 {
            return &[];
        }
        // SAFETY: the caller upholds it.
        unsafe { from_raw_parts(rows, count as usize) }
    }

    /// The reason why a repair cannot follow the change, or null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_path_names(
        change: *const PathChange,
        put: PutName,
        data: *mut c_void,
    ) -> *const c_char {
        // SAFETY: C lends the change with all it points to, and `put` accepts
        // `data` and any name.
        unsafe {
            let change = &*change;
            let scopes = change.aliases.as_ref();
            let aliases: Vec<_> = scopes
                .map_or(&[][..], |all| rows(all.scopes, all.count))
                .iter()
                .filter_map(|scope| scope.map.as_ref())
                .flat_map(|map| rows(map.entries, map.count))
                .filter(|a| !a.has_wildcard && !a.target_prefix.is_null())
                .map(|a| (bytes(a.alias_prefix), bytes(a.target_prefix)))
                .collect();
            let repo = bytes(change.repo);
            let file = |rel: &[u8]| {
                CString::new([repo, b"/", rel].concat())
                    .expect("both parts come from C")
            };
            let read = |rel: &[u8]| {
                let file = File::open(path(&file(rel))?).ok()?;
                let mut text = Vec::new();
                file.take(LARGEST + 1).read_to_end(&mut text).ok()?;
                (text.len() as u64 <= LARGEST)
                    .then(|| source_text(&text).into_owned())
            };
            let exists =
                |rel: &[u8]| path(&file(rel)).is_some_and(|file| file.exists());
            path_names(
                &Change {
                    path: bytes(change.path),
                    deleted: change.deleted,
                    language: change.language,
                    others: &list(
                        change.others,
                        change.other_count.max(0) as usize,
                    ),
                    aliases: &aliases,
                },
                &read,
                &exists,
                &mut |name, kind| {
                    put(data, name.as_ptr().cast(), name.len(), kind)
                },
            )
            .map_or(null(), |reason| reason.as_ptr())
        }
    }

    /// `surface` can be null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_bound_names(
        surface: *const c_char,
        put: PutName,
        data: *mut c_void,
    ) {
        // SAFETY: C lends the text, and `put` accepts `data` and any name.
        unsafe {
            bound_names(bytes(surface), &mut |name, kind| {
                put(data, name.as_ptr().cast(), name.len(), kind)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(
        path: &str,
        deleted: bool,
        language: Language,
    ) -> (Vec<(String, c_int)>, Option<&'static CStr>) {
        let others: [&[u8]; 3] = [b"web/cart.ts", b"api/pay.go", b"app/b.py"];
        let aliases: [(&[u8], &[u8]); 2] =
            [(b"~cart", b"web/new/cart"), (b"~all", b"web/")];
        let change = Change {
            path: path.as_bytes(),
            deleted,
            language,
            others: &others,
            aliases: &aliases,
        };
        let read = |path: &[u8]| match path {
            b"package.json" => Some(br#"{"name":"shop","main":"x.ts"}"#.into()),
            b"web/package.json" => {
                Some(br#"{"name":"@shop/web","files":["cart.ts"]}"#.into())
            }
            _ => None,
        };
        let mut found = Vec::new();
        let reason = path_names(
            &change,
            &read,
            &|path| path == b"mod/go.mod",
            &mut |name, kind| {
                let name = String::from_utf8(name.to_vec()).unwrap();
                found.push((name, kind));
            },
        );
        (found, reason)
    }

    #[test]
    fn a_path_gives_the_names_that_importers_write() {
        let check = |path, language, expected: &[(&str, c_int)]| {
            let (found, reason) = names(path, false, language);
            let found: Vec<_> = found
                .iter()
                .map(|(name, kind)| (name.as_str(), *kind))
                .collect();
            assert_eq!(found, expected, "{path}");
            assert_eq!(reason, None, "{path}");
        };
        // The folder `app` is known, and `new` is not.
        check(
            "app/new/a.b.py",
            Language::Code,
            &[
                ("app/new/a.b.py", FIRST_FILE),
                ("new", MODULE),
                ("a", MODULE),
            ],
        );
        check(
            "app/__init__.py",
            Language::Code,
            &[
                ("app/__init__.py", FIRST_FILE),
                ("__init__", ENTRY),
                ("app", MODULE),
            ],
        );
        check("app/pay.go", Language::Data, &[("app/pay.go", FILE)]);
        check(
            "api/new.go",
            Language::Go,
            &[("api/new.go", FIRST_FILE), ("new", MODULE), ("api", MODULE)],
        );
        // An alias for the file, one for its folder, and the package that
        // lists it. The other package does not.
        check(
            "web/new/cart.ts",
            Language::Script,
            &[
                ("web/new/cart.ts", FILE),
                ("new", MODULE),
                ("cart", MODULE),
                ("~cart", MODULE),
                ("~all", MODULE),
                ("@shop/web", MODULE),
            ],
        );
        check(
            ".rc.js",
            Language::Script,
            &[(".rc.js", FIRST_FILE), (".rc", MODULE)],
        );
        // An entry stands for its package without being listed.
        check(
            "index.js",
            Language::Script,
            &[("index.js", FIRST_FILE), ("index", ENTRY), ("shop", MODULE)],
        );
    }

    #[test]
    fn a_source_gives_the_name_of_its_package() {
        let gives = |path: &str, manifest: &str, others: &[&[u8]]| {
            let change = Change {
                path: path.as_bytes(),
                deleted: false,
                language: Language::Script,
                others,
                aliases: &[],
            };
            let read = |path: &[u8]| {
                (path == b"kit/package.json").then(|| {
                    format!(r#"{{"name":"@acme/kit",{manifest}}}"#).into()
                })
            };
            let mut found = false;
            path_names(&change, &read, &|_| false, &mut |name, _| {
                found |= name == b"@acme/kit";
            });
            found
        };
        let built = r#""main":"dist/main.js""#;
        let exports = r#""exports":{"./hue":{"types":"./dist/tint.d.ts"},
            "./x/*":"./dist/x/*.js","./y/*":["./dist/y/*-part.js"]}"#;
        let known: &[&[u8]] = &[b"kit/src/a.ts"];
        for (path, manifest, others, expected) in [
            ("kit/src/main.ts", built, known, true),
            ("kit/src/other.ts", built, known, false),
            ("kit/src/other.ts", built, &[][..], true),
            ("kit/lib/other.ts", built, &[], false),
            ("kit/src/tint.tsx", exports, known, true),
            ("kit/src/y/low-part.ts", exports, known, true),
            ("kit/src/y/-par.ts", exports, known, false),
            ("kit/src/x/low.ts", exports, known, false),
        ] {
            assert_eq!(gives(path, manifest, others), expected, "{path}");
        }
    }

    #[test]
    fn a_file_whose_users_cannot_be_found_is_refused() {
        for (path, deleted, language, expected) in [
            (
                "a.zig",
                false,
                Language::Unknown,
                Some(c"new_file_language"),
            ),
            ("a.zig", true, Language::Unknown, None),
            (
                "x/lib.rs",
                true,
                Language::Rust,
                Some(c"crate_root_changed"),
            ),
            ("x/lib.py", true, Language::Code, None),
            (
                "mod/a.go",
                false,
                Language::Go,
                Some(c"module_root_changed"),
            ),
            ("mod/sub/a.go", false, Language::Go, None),
        ] {
            assert_eq!(names(path, deleted, language).1, expected, "{path}");
        }
    }

    #[test]
    fn the_names_that_a_module_binds_are_listed() {
        let mut found = Vec::new();
        for surface in [
            r#"{"py":{"events":[{"n":"fee"},{"n":7},3,{"n":"tax"}]}}"#,
            r#"{"py":{"events":{"n":"x"}}}"#,
            "[]",
            "",
        ] {
            bound_names(surface.as_bytes(), &mut |name, kind| {
                assert_eq!(kind, DEFINITION);
                found.push(name.to_vec());
            });
        }
        assert_eq!(found, [b"fee", b"tax"]);
    }
}
