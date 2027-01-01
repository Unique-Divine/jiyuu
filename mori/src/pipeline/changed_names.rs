//! Which names a change adds or removes, and which documents to read again
//! for it. A document can mention a name or a member without an edge to its
//! file, so the edges alone do not find it.

use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

/// A document link that did not resolve.
struct Row<'a> {
    raw: &'a [u8],
    reason: &'a [u8],
}

/// The short names that the surface of a file defines, or `None` if it cannot
/// be read.
fn names(surface: &[u8]) -> Option<BTreeSet<String>> {
    let surface: Value = serde_json::from_slice(surface).ok()?;
    let named = |list: &str, key: &str| {
        let items = surface.get(list).and_then(Value::as_array);
        items
            .into_iter()
            .flatten()
            .filter_map(|item| item.get(key)?.as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut all = BTreeSet::from_iter(named("lsp", "sn"));
    all.extend(named("reg", "n"));
    Some(all)
}

/// Whether the file defines a name that it did not define before. `None` if a
/// surface cannot be read.
fn adds_names(stored: &[u8], fresh: &[u8]) -> Option<bool> {
    let (stored, fresh) = (names(stored)?, names(fresh)?);
    Some(!fresh.is_subset(&stored))
}

/// The names that the file does not define any more: all of them if it is
/// gone. `None` if a surface cannot be read.
fn removed_names(stored: &[u8], fresh: Option<&[u8]>) -> Option<Vec<String>> {
    let stored = names(stored)?;
    let fresh = fresh.map_or(Some(BTreeSet::new()), names)?;
    Some(stored.difference(&fresh).cloned().collect())
}

/// Whether a link mentions a removed name as a whole identifier.
fn mentions(raw: &[u8], removed: &dyn Fn(&[u8]) -> bool) -> bool {
    // Every byte of a character outside ASCII counts, as in the resolvers.
    raw.split(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80))
        .any(|word| !word.is_empty() && removed(word))
}

/// Whether a link names a member (`path::member`) of one of the files. Only
/// the file name counts, because a link can start at the document or at the
/// top of the project.
fn names_member(row: &Row, files: &HashSet<&[u8]>) -> bool {
    matches!(row.reason, b"missing" | b"ambiguous")
        && row
            .raw
            .windows(2)
            .position(|pair| pair == b"::")
            .is_some_and(|end| files.contains(base(&row.raw[..end])))
}

fn base(path: &[u8]) -> &[u8] {
    path.rsplit(|&b| b == b'/').next().unwrap_or(path)
}

#[cfg(feature = "native-engine-abi")]
pub(crate) mod ffi {
    use super::{Row, base};
    use crate::delta_rows_ffi::{bytes, list};
    use std::collections::HashSet;
    use std::ffi::{CString, c_char, c_int, c_void};

    /// Layout of `cbm_doc_link_row_t` in `store.h`.
    #[repr(C)]
    struct DocLinkRow {
        rel_path: *const c_char,
        line: c_int,
        syntax: *const c_char,
        raw: *const c_char,
        reason: *const c_char,
    }

    /// Records one name. False if it cannot.
    pub(crate) type PutName =
        unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> bool;
    type HasName = unsafe extern "C" fn(*const c_void, *const c_char) -> bool;
    /// Records the file of a row. The path belongs to the row.
    type PutPath = unsafe extern "C" fn(*mut c_void, *const c_char);

    /// 1 if the change adds a name, 0 if not, -1 if a surface is unreadable.
    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn cbm_rust_surface_adds_names(
        stored: *const c_char,
        fresh: *const c_char,
    ) -> c_int {
        // SAFETY: C lends both texts for this call.
        let (stored, fresh) = unsafe { (bytes(stored), bytes(fresh)) };
        super::adds_names(stored, fresh).map_or(-1, c_int::from)
    }

    /// `fresh` is null for a deleted file. False if a surface is unreadable or
    /// a name could not be recorded.
    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn cbm_rust_surface_removed_names(
        stored: *const c_char,
        fresh: *const c_char,
        put: PutName,
        data: *mut c_void,
    ) -> bool {
        // SAFETY: C lends the texts, and `put` accepts `data` and any name.
        unsafe {
            let fresh = (!fresh.is_null()).then(|| bytes(fresh));
            super::removed_names(bytes(stored), fresh).is_some_and(|names| {
                names
                    .iter()
                    .all(|name| put(data, name.as_ptr().cast(), name.len()))
            })
        }
    }

    /// # Safety
    /// `rows` points to `count` rows that stay live, and `put` accepts `data`.
    unsafe fn put_rows(
        rows: *const DocLinkRow,
        count: c_int,
        put: PutPath,
        data: *mut c_void,
        wanted: impl Fn(&Row) -> bool,
    ) {
        let mut listed = HashSet::new();
        for i in 0..count.max(0) as usize {
            // SAFETY: the caller upholds it.
            unsafe {
                let row = &*rows.add(i);
                let text = Row {
                    raw: bytes(row.raw),
                    reason: bytes(row.reason),
                };
                let path = bytes(row.rel_path);
                if !path.is_empty() && !listed.contains(path) && wanted(&text) {
                    listed.insert(path);
                    put(data, row.rel_path);
                }
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_doc_rows_of_names(
        rows: *const DocLinkRow,
        count: c_int,
        has: HasName,
        removed: *const c_void,
        put: PutPath,
        data: *mut c_void,
    ) {
        let has = |name: &[u8]| {
            let name = CString::new(name).expect("the text comes from C");
            // SAFETY: `has` accepts `removed` and any terminated name.
            unsafe { has(removed, name.as_ptr()) }
        };
        // SAFETY: C lends the rows and the callback for this call.
        unsafe {
            put_rows(rows, count, put, data, |row| {
                super::mentions(row.raw, &has)
            })
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_doc_rows_of_members(
        rows: *const DocLinkRow,
        count: c_int,
        paths: *const *const c_char,
        path_count: c_int,
        put: PutPath,
        data: *mut c_void,
    ) {
        // SAFETY: C lends the rows, the paths and the callback for this call.
        unsafe {
            let paths = list(paths, path_count.max(0) as usize);
            let files = paths.into_iter().map(base).collect();
            put_rows(rows, count, put, data, |row| {
                super::names_member(row, &files)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &[u8] =
        br#"{"lsp":[{"sn":"open"},{"sn":""}],"reg":[{"n":"Shop"}]}"#;

    #[test]
    fn names_of_both_lists_are_compared() {
        assert_eq!(adds_names(OLD, br#"{"lsp":[{"sn":"Shop"}]}"#), Some(false));
        assert_eq!(adds_names(OLD, br#"{"reg":[{"n":"shut"}]}"#), Some(true));
        assert_eq!(adds_names(OLD, b"{"), None);
        let removed = |fresh| removed_names(OLD, fresh);
        assert_eq!(removed(Some(OLD)), Some(vec![]));
        assert_eq!(removed(Some(b"{}")), removed(None));
        assert_eq!(removed(None).unwrap(), ["Shop", "open"]);
        assert_eq!(removed(Some(b"")), None);
    }

    #[test]
    fn a_name_is_mentioned_as_a_whole_word() {
        let open = |raw: &[u8]| mentions(raw, &|word| word == b"open");
        assert!(open(b"shop.open()"));
        assert!(!open(b"reopen open_all"));
        assert!(!open("\u{e9}open".as_bytes()));
        assert!(!open(b""));
    }

    #[test]
    fn a_member_is_found_by_the_name_of_its_file() {
        let files = HashSet::from([&b"shop.rs"[..]]);
        let found = |raw: &'static [u8], reason: &'static [u8]| {
            names_member(&Row { raw, reason }, &files)
        };
        assert!(found(b"../src/shop.rs::open", b"missing"));
        assert!(found(b"shop.rs::a::b", b"ambiguous"));
        assert!(!found(b"shop.rs::open", b"external"));
        assert!(!found(b"workshop.rs::open", b"missing"));
        assert!(!found(b"shop.rs", b"missing"));
        assert!(!found(b"::open", b"missing"));
    }
}
