//! The Go methods of a changed file that now take or return another number of
//! values.
//!
//! That number decides which interfaces a type implements. The graph has no
//! edge between a type and an interface that did not fit before, so the files
//! of both are found by the name of the method.

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char, c_void};

use serde_json::Value;

/// Each method with its short name and its numbers of parameters and results.
type Methods = BTreeSet<(String, String, [usize; 2])>;

fn methods(surface: &str) -> Option<Methods> {
    let surface: Value = serde_json::from_str(surface).ok()?;
    let mut methods = Methods::new();
    for def in surface["lsp"].as_array()? {
        if def["lb"] != "Method" {
            continue;
        }
        let parameters = def["spt"].as_array().map_or(0, Vec::len);
        let results = def["ret"]
            .as_str()
            .filter(|types| !types.is_empty())
            .map_or(0, |types| types.split('|').count());
        methods.insert((
            def["qn"].as_str()?.to_owned(),
            def["sn"].as_str()?.to_owned(),
            [parameters, results],
        ));
    }
    Some(methods)
}

/// The names of the methods that differ between two surfaces of one file.
fn changed(stored: &str, fresh: &str) -> Option<BTreeSet<String>> {
    let (stored, fresh) = (methods(stored)?, methods(fresh)?);
    let changed = stored.symmetric_difference(&fresh);
    Some(changed.map(|(_, name, _)| name.clone()).collect())
}

/// Give `add` the name of each Go method that came, went or has another number
/// of values. False when a surface cannot be read.
///
/// # Safety
/// The caller lends two C strings, and `add` takes `ctx` and a name for its
/// call only.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_go_methods(
    stored: *const c_char,
    fresh: *const c_char,
    add: unsafe extern "C" fn(*mut c_void, *const c_char),
    ctx: *mut c_void,
) -> bool {
    // SAFETY: The caller lends both strings.
    let (stored, fresh) = unsafe {
        (
            CStr::from_ptr(stored).to_str(),
            CStr::from_ptr(fresh).to_str(),
        )
    };
    let (Ok(stored), Ok(fresh)) = (stored, fresh) else {
        return false;
    };
    let Some(names) = changed(stored, fresh) else {
        return false;
    };
    for name in names {
        let Ok(name) = CString::new(name) else {
            return false;
        };
        // SAFETY: The callback copies the name.
        unsafe { add(ctx, name.as_ptr()) };
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_number_of_values_counts() {
        let surface = |parameters: &str, results: &str| {
            format!(
                r#"{{"lsp":[{{"qn":"p.T.Read","sn":"Read","lb":"Method","spt":{parameters},"ret":{results}}},
                {{"qn":"p.Use","sn":"Use","lb":"Function","spt":{parameters},"ret":{results}}}]}}"#
            )
        };
        let names = |before: &str, after: &str| {
            Vec::from_iter(changed(before, after).unwrap())
        };
        let one = surface(r#"["int"]"#, r#""int|error""#);
        assert!(
            names(&one, &surface(r#"["T"]"#, r#""string|error""#)).is_empty()
        );
        for other in [
            surface(r#"["int","int"]"#, r#""int|error""#),
            surface("null", r#""int|error""#),
            surface(r#"["int"]"#, r#""int""#),
            surface(r#"["int"]"#, "null"),
            r#"{"lsp":[]}"#.to_owned(),
        ] {
            assert_eq!(names(&one, &other), ["Read"]);
            assert_eq!(names(&other, &one), ["Read"]);
        }
        assert!(changed("{", &one).is_none());
    }
}
