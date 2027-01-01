//! Name Go imports by the `package` line of the folder that they import.

use super::c_bytes;
use super::graph::{Context, Import, Text, cbm_pipeline_fqn_module_dir};
use super::resolve::cbm_pipeline_resolve_module;
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int};
use std::ptr::null_mut;

/// The package name of each folder with Go files, by the folder's module QN.
/// The name is empty if no file has one: an index from before these names were
/// stored, or a folder that no build takes.
pub(crate) struct GoPackages(HashMap<Vec<u8>, CString>);

/// A test file can declare `shop_test` beside `shop`, which no file imports.
fn declares_import(path: &[u8]) -> bool {
    path.ends_with(b".go") && !path.ends_with(b"_test.go")
}

/// The name that an import path without a known folder most likely has: its
/// last part, or the part before a version.
fn guess(path: &[u8]) -> &[u8] {
    let before_version = |path: &'_ [u8], separator: u8| {
        let at = path.iter().rposition(|&b| b == separator)?;
        let digits = path[at + 1..].strip_prefix(b"v")?;
        let is_version =
            !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
        (is_version && at > 0).then_some(at)
    };
    let path = &path[..before_version(path, b'/').unwrap_or(path.len())];
    let path = &path[..before_version(path, b'.').unwrap_or(path.len())];
    path.rsplit(|&b| b == b'/').next().unwrap_or(path)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_go_packages_build(
    project: *const c_char,
    names: *const *const c_char,
    rels: *const *const c_char,
    count: c_int,
) -> *mut GoPackages {
    let mut packages = HashMap::new();
    for index in 0..usize::try_from(count).unwrap_or(0) {
        // SAFETY: C lends `count` paths and names.
        let (rel, name) = unsafe { (*rels.add(index), *names.add(index)) };
        let Some(path) = (unsafe { c_bytes(rel) }) else {
            continue;
        };
        if !declares_import(path) {
            continue;
        }
        let text = unsafe { c_bytes(name) }.unwrap_or_default();
        let Some(folder) = Text::new(unsafe {
            cbm_pipeline_fqn_module_dir(project, rel, true)
        }) else {
            continue;
        };
        let known: &mut CString =
            packages.entry(folder.bytes().to_vec()).or_default();
        if known.is_empty() {
            *known = CString::new(text).unwrap_or_default();
        }
    }
    Box::into_raw(Box::new(GoPackages(packages)))
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_go_packages_free(
    packages: *mut GoPackages,
) {
    if !packages.is_null() {
        // SAFETY: The pointer comes from `mori_go_packages_build`.
        drop(unsafe { Box::from_raw(packages) });
    }
}

/// The name of an import that the file gives no name, if it differs from the
/// stored one. A folder of the project without a known name keeps the last part
/// of the path, so an index from before loses no link in an update. The caller frees it with `mori_go_import_name_free`.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_go_import_name(
    packages: *const GoPackages,
    ctx: *const Context,
    source: *const c_char,
    import: *const Import,
) -> *mut c_char {
    // SAFETY: C lends the import and the packages for the call.
    let (Some(packages), Some(import)) =
        (unsafe { packages.as_ref() }, unsafe { import.as_ref() })
    else {
        return null_mut();
    };
    let Some(path) = import.path().filter(|_| import.local_name_from_path)
    else {
        return null_mut();
    };
    let folder = Text::new(unsafe {
        cbm_pipeline_resolve_module(ctx, source, import.module_path)
    });
    let declared = folder.and_then(|qn| packages.0.get(qn.bytes()));
    let name = declared.map_or_else(|| guess(path), |name| name.as_bytes());
    if name.is_empty() || import.local() == Some(name) {
        return null_mut();
    }
    CString::new(name).map_or(null_mut(), CString::into_raw)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_go_import_name_free(name: *mut c_char) {
    if !name.is_null() {
        // SAFETY: The pointer comes from `mori_go_import_name`.
        drop(unsafe { CString::from_raw(name) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses_the_name_of_a_package_outside_the_project() {
        for (path, name) in [
            ("fmt", "fmt"),
            ("net/http", "http"),
            ("example.com/shop/v2", "shop"),
            ("gopkg.in/yaml.v3", "yaml"),
            ("example.com/shop/v2/core", "core"),
            ("example.com/api/vault", "vault"),
            ("v2", "v2"),
        ] {
            assert_eq!(guess(path.as_bytes()), name.as_bytes(), "{path}");
        }
    }

    #[test]
    fn a_test_file_does_not_name_the_package() {
        assert!(declares_import(b"shop/shop.go"));
        assert!(!declares_import(b"shop/shop_test.go"));
        assert!(!declares_import(b"shop/shop.java"));
    }
}
