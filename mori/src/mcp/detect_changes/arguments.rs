//! The arguments of detect_changes, with their teaching errors.

use std::ffi::{CStr, CString, c_int};

use serde_json::value::RawValue;

use crate::request::{Arguments, boolean, native, string};

const MAX_ERROR: usize = 1024;
const MAX_TYPES: usize = 16;
const MAX_TYPE_NAME: usize = 64;
const MAX_ROWS: c_int = 5000;
const TYPES_SHAPE: &str = "edge_types must be a non-empty array of at most 16 edge type names, e.g. [\"CALLS\",\"USAGE\"]";

/// `text` cut to what a C buffer of `size` bytes holds.
pub(super) fn bounded(mut text: Vec<u8>, size: usize) -> CString {
    text.truncate(size - 1);
    CString::new(text).expect("C strings have no NUL")
}

fn error(text: impl Into<Vec<u8>>) -> CString {
    bounded(text.into(), MAX_ERROR)
}

/// An argument that is absent or null was not given.
fn given<'a>(arguments: &Arguments<'a>, key: &str) -> Option<&'a RawValue> {
    arguments.get(key).filter(|value| value.get() != "null")
}

/// `cbm_mcp_get_int_arg`: anything but an integer in range is `default`.
pub(super) fn int(
    arguments: &Arguments<'_>,
    key: &str,
    default: c_int,
) -> c_int {
    arguments
        .get(key)
        .and_then(|value| value.get().parse().ok())
        .unwrap_or(default)
}

pub(super) fn direction(arguments: &Arguments<'_>) -> Result<CString, CString> {
    let direction = arguments
        .string("direction")
        .unwrap_or_else(|| c"inbound".to_owned());
    if [c"inbound", c"outbound", c"both"].contains(&direction.as_c_str()) {
        return Ok(direction);
    }
    Err(error(
        [
            b"invalid direction \"",
            direction.to_bytes(),
            "\" — use \"inbound\" (blast radius: transitive callers), \"outbound\" (dependencies), or \"both\"".as_bytes(),
        ]
        .concat(),
    ))
}

/// Which definitions seed the walk, and which of them to list.
pub(super) struct SeedRequest {
    pub(super) list: bool,
    /// Leave out the definitions that the project configuration calls tests.
    pub(super) product: bool,
    pub(super) page: Page,
    pub(super) config_path: CString,
}

impl SeedRequest {
    pub(super) fn parse(arguments: &Arguments<'_>) -> Result<Self, CString> {
        let choice = |key, off: &str, on: &str| {
            let Some(value) = given(arguments, key) else {
                return Ok(false);
            };
            match string(value) {
                Some(text) if text == on => Ok(true),
                Some(text) if text == off => Ok(false),
                _ => Err(error(format!("{key} must be \"{off}\" or \"{on}\""))),
            }
        };
        let number = |key, default, maximum: c_int| {
            let Some(value) = given(arguments, key) else {
                return Ok(default);
            };
            // "-0" is not unsigned, so it does not parse as u32.
            let number = value.get().parse::<u32>().ok();
            number
                .and_then(|number| c_int::try_from(number).ok())
                .filter(|number| *number <= maximum)
                .ok_or_else(|| {
                    error(format!(
                        "{key} must be an integer from 0 to {maximum}"
                    ))
                })
        };
        let text = |key, size, empty_allowed| {
            let Some(value) = given(arguments, key) else {
                return Ok(CString::default());
            };
            string(value)
                .filter(|text| {
                    text.len() < size && (empty_allowed || !text.is_empty())
                })
                .and_then(|text| CString::new(text).ok())
                .ok_or_else(|| {
                    error(format!("{key} must be a nonempty string within the path/cursor size limit"))
                })
        };
        let list = choice("seeds", "none", "list")?;
        let product = choice("seed_filter", "all", "product")?;
        let limit = number("seed_limit", 50, 1000)?;
        let offset = number("seed_offset", 0, c_int::MAX)?;
        let cursor = text("seed_cursor", 80, true)?;
        let config_path = text("config_path", 4096, false)?;
        #[cfg(windows)]
        let config_path =
            native(&config_path.to_string_lossy().replace('\\', "/"));
        if !cursor.is_empty() && !list {
            return Err(error("seed_cursor requires seeds:\"list\""));
        }
        Ok(Self {
            list,
            product,
            page: Page {
                limit,
                offset,
                cursor,
            },
            config_path,
        })
    }
}

/// The walk that `edge_types`, `fixpoint` or `via` asks for in place of the
/// depth-bounded CALLS traversal.
pub(super) struct Walk {
    /// Walk until nothing new is reached; `depth` is ignored.
    pub(super) fixpoint: bool,
    /// Rows also name the parent and the edge type that reached them.
    pub(super) via: bool,
    /// The order is the rank that picks the parent of a row.
    pub(super) types: Vec<CString>,
}

impl Walk {
    /// `None` when the request names none of the walk arguments. `known` reads
    /// the edge types that the index holds.
    pub(super) fn parse(
        arguments: &Arguments<'_>,
        direction: &CStr,
        known: impl FnOnce() -> Option<Vec<CString>>,
    ) -> Result<Option<Self>, CString> {
        let flag = |key| {
            given(arguments, key).map_or(Ok(false), |value| {
                boolean(value)
                    .ok_or_else(|| error(format!("{key} must be true or false")))
            })
        };
        let fixpoint = flag("fixpoint")?;
        let via = flag("via")?;
        let types = given(arguments, "edge_types")
            .map(|types| edge_types(types, known))
            .transpose()?;
        if types.is_none() && !fixpoint && !via {
            return Ok(None);
        }
        if direction != c"inbound" {
            return Err(error(
                "edge_types, fixpoint and via walk the blast radius only — use direction \"inbound\" (the default)",
            ));
        }
        Ok(Some(Self {
            fixpoint,
            via,
            types: types.unwrap_or_else(|| vec![c"CALLS".to_owned()]),
        }))
    }
}

fn edge_types(
    value: &RawValue,
    known: impl FnOnce() -> Option<Vec<CString>>,
) -> Result<Vec<CString>, CString> {
    let items = serde_json::from_str::<Vec<&RawValue>>(value.get())
        .ok()
        .filter(|items| (1..=MAX_TYPES).contains(&items.len()))
        .ok_or_else(|| error(TYPES_SHAPE))?;
    let known = known().ok_or_else(|| {
        error("index_metadata_error: the edge types of this index are unreadable; reindex before detecting changes")
    })?;
    let mut types = Vec::with_capacity(items.len());
    for item in items {
        let name = native(&string(item).ok_or_else(|| error(TYPES_SHAPE))?);
        let bytes = name.to_bytes();
        if !known.contains(&name) || bytes.len() >= MAX_TYPE_NAME {
            return Err(unknown_type(bytes, &known));
        }
        if types.contains(&name) {
            return Err(error(
                [b"edge type \"", bytes, b"\" is listed twice in edge_types"]
                    .concat(),
            ));
        }
        types.push(name);
    }
    Ok(types)
}

/// Name the types that the index does hold: a walk over a mistyped one would
/// come back empty and read as "nothing depends on this".
fn unknown_type(name: &[u8], known: &[CString]) -> CString {
    let known: Vec<_> = known.iter().map(|name| name.to_bytes()).collect();
    error(
        [
            b"unknown edge type \"",
            &name[..name.len().min(60)],
            "\" — this index has: ".as_bytes(),
            &known.join(&b", "[..]),
        ]
        .concat(),
    )
}

/// The rows of one list that a request asks for.
pub(super) struct Page {
    pub(super) limit: c_int,
    pub(super) offset: c_int,
    /// Empty when not given.
    pub(super) cursor: CString,
}

pub(super) struct Pages {
    pub(super) changed: Page,
    pub(super) impacted: Page,
    pub(super) modules: Page,
    pub(super) output_tokens: c_int,
}

impl Pages {
    pub(super) fn parse(arguments: &Arguments<'_>, max_modules: c_int) -> Self {
        let page = |name: &str, limit, offset: &str| Page {
            limit,
            offset: int(arguments, offset, 0).max(0),
            cursor: arguments
                .string(&format!("{name}_cursor"))
                .unwrap_or_default(),
        };
        Self {
            changed: page(
                "changed",
                int(arguments, "changed_limit", 20).clamp(0, MAX_ROWS),
                "changed_offset",
            ),
            impacted: page(
                "impact",
                int(arguments, "limit", 200).clamp(1, MAX_ROWS),
                "impact_offset",
            ),
            modules: page(
                "module",
                int(arguments, "module_limit", 20).clamp(0, max_modules),
                "module_offset",
            ),
            output_tokens: int(arguments, "max_output_tokens", 3200)
                .clamp(128, 1_000_000),
        }
    }
}

#[cfg(test)]
#[path = "arguments_test.rs"]
mod tests;
