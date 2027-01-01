//! `artifact.json`, the description beside an exported index.
//!
//! The file is checked in with the project, so its content is not trusted.

use serde::Serialize;
use serde_json::{Serializer, Value, ser::PrettyFormatter};

/// The only basis that an import may reconcile from.
const CLEAN_HEAD: &str = "git-clean-head";

#[derive(Serialize)]
struct Written<'a> {
    schema_version: i32,
    commit: &'a str,
    indexed_at: &'a str,
    project: &'a str,
    nodes: i32,
    edges: i32,
    original_size: u64,
    compressed_size: u64,
    compression_level: i32,
    /// Only if the index matches a clean checkout of `commit`. An older Mori
    /// ignores this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    reconcile_basis: Option<&'static str>,
}

fn write(metadata: &Written<'_>) -> Option<Vec<u8>> {
    let mut json = Vec::new();
    let format = PrettyFormatter::with_indent(b"    ");
    metadata
        .serialize(&mut Serializer::with_formatter(&mut json, format))
        .ok()?;
    Some(json)
}

#[derive(Debug, PartialEq)]
struct Stored {
    /// -1 if the file names none.
    schema_version: i32,
    original_size: u64,
    reconcile_trusted: bool,
    commit: Option<String>,
}

fn read(json: &[u8]) -> Option<Stored> {
    let root: Value = serde_json::from_slice(json).ok()?;
    // C reads these texts up to the first NUL.
    let text =
        |key| -> Option<&str> { root.get(key)?.as_str()?.split('\0').next() };
    Some(Stored {
        schema_version: root
            .get("schema_version")
            .map_or(-1, |version| version.as_i64().unwrap_or_default() as i32),
        original_size: root
            .get("original_size")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        reconcile_trusted: text("reconcile_basis") == Some(CLEAN_HEAD),
        commit: text("commit")
            .filter(|commit| !commit.is_empty())
            .map(str::to_owned),
    })
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{CLEAN_HEAD, Written};
    use crate::compile_commands::malloc_string;
    use std::ffi::{CStr, c_char, c_int};
    use std::ptr::null_mut;

    #[repr(C)]
    struct CWritten {
        schema_version: c_int,
        commit: *const c_char,
        indexed_at: *const c_char,
        project: *const c_char,
        nodes: c_int,
        edges: c_int,
        original_size: u64,
        compressed_size: u64,
        compression_level: c_int,
        reconcile_trusted: bool,
    }

    #[repr(C)]
    struct CStored {
        schema_version: c_int,
        original_size: u64,
        reconcile_trusted: bool,
    }

    /// The text of `artifact.json`, which C frees. NULL if a name is not UTF-8.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_metadata_write(
        metadata: *const CWritten,
    ) -> *mut c_char {
        // SAFETY: C lends the record and its terminated strings for this call.
        let json = unsafe {
            let from = &*metadata;
            let text = |value| CStr::from_ptr(value).to_str().ok();
            (|| {
                super::write(&Written {
                    schema_version: from.schema_version,
                    commit: text(from.commit)?,
                    indexed_at: text(from.indexed_at)?,
                    project: text(from.project)?,
                    nodes: from.nodes,
                    edges: from.edges,
                    original_size: from.original_size,
                    compressed_size: from.compressed_size,
                    compression_level: from.compression_level,
                    reconcile_basis: from
                        .reconcile_trusted
                        .then_some(CLEAN_HEAD),
                })
            })()
        };
        json.map_or(null_mut(), |json| malloc_string(&json))
    }

    /// False if the text is not JSON. If `commit` is not NULL, it receives a
    /// string that C frees, or NULL if the file names no commit.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_metadata_read(
        json: *const c_char,
        len: usize,
        out: *mut CStored,
        commit: *mut *mut c_char,
    ) -> bool {
        // SAFETY: C lends `len` bytes, and the outputs are writable.
        unsafe {
            let json = std::slice::from_raw_parts(json.cast(), len);
            let Some(stored) = super::read(json) else {
                return false;
            };
            out.write(CStored {
                schema_version: stored.schema_version,
                original_size: stored.original_size,
                reconcile_trusted: stored.reconcile_trusted,
            });
            if let Some(commit) = commit.as_mut() {
                *commit = stored
                    .commit
                    .map_or(null_mut(), |text| malloc_string(text.as_bytes()));
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_written_file_keeps_its_layout() {
        let mut metadata = Written {
            schema_version: 2,
            commit: "ab12",
            indexed_at: "2026-01-02T03:04:05Z",
            project: "caf\u{e9} \"x\"/y",
            nodes: 3,
            edges: -1,
            original_size: u64::MAX,
            compressed_size: 7,
            compression_level: 9,
            reconcile_basis: None,
        };
        let plain = r#"{
    "schema_version": 2,
    "commit": "ab12",
    "indexed_at": "2026-01-02T03:04:05Z",
    "project": "café \"x\"/y",
    "nodes": 3,
    "edges": -1,
    "original_size": 18446744073709551615,
    "compressed_size": 7,
    "compression_level": 9
}"#;
        let text = |metadata: &Written<'_>| {
            String::from_utf8(write(metadata).unwrap()).unwrap()
        };
        assert_eq!(text(&metadata), plain);
        metadata.reconcile_basis = Some(CLEAN_HEAD);
        let trusted = plain.replace(
            "9\n}",
            "9,\n    \"reconcile_basis\": \"git-clean-head\"\n}",
        );
        assert_eq!(text(&metadata), trusted);
    }

    #[test]
    fn a_stored_file_is_read_with_care() {
        let stored = |schema_version, original_size, trusted, commit| {
            Some(Stored {
                schema_version,
                original_size,
                reconcile_trusted: trusted,
                commit: Option::map(commit, str::to_owned),
            })
        };
        for (json, expected) in [
            (
                r#"{"schema_version":2,"original_size":10,"commit":"ab",
                    "reconcile_basis":"git-clean-head"}"#,
                stored(2, 10, true, Some("ab")),
            ),
            (r#"{"commit":"","x":1}"#, stored(-1, 0, false, None)),
            (
                r#"{"schema_version":"2","original_size":"9","commit":4,
                    "reconcile_basis":"other"}"#,
                stored(0, 0, false, None),
            ),
            ("[1]", stored(-1, 0, false, None)),
            (r#"{"schema_version":2"#, None),
            ("", None),
        ] {
            assert_eq!(read(json.as_bytes()), expected, "{json}");
        }
    }
}
