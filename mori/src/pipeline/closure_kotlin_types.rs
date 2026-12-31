//! The Kotlin declarations of a changed file whose types other files now read in
//! another way.
//!
//! `find().mate.eat()` needs the type of `mate`, but the graph stores no edge for the
//! use of a property. So the file with this call is found by the word `mate`.

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char, c_void};

use serde_json::Value;

use crate::lang_specs::lang::KOTLIN;

/// What a definition tells other files about types, except for the names of its
/// parents and parameters: a change of those builds the index in full.
const TYPE_KEYS: [&str; 7] = ["sn", "rt", "ext", "ret", "lr", "li", "us"];

/// The name of each visible declaration with all that decides its type.
fn typed_names(surface: &str) -> Option<BTreeSet<(String, String)>> {
    let surface: Value = serde_json::from_str(surface).ok()?;
    let mut names = BTreeSet::new();
    for def in surface["lsp"].as_array()? {
        if def["lg"] != i64::from(KOTLIN) || def["pv"] == true {
            continue;
        }
        let name = def["sn"].as_str()?;
        let types = TYPE_KEYS.map(|key| def[key].as_str().unwrap_or_default());
        names.insert((name.to_owned(), types.join("\n")));
        let properties = def["fd"].as_str().unwrap_or_default();
        for entry in properties.split('|') {
            let entry = entry.strip_prefix('=').unwrap_or(entry);
            let Some((property, _)) = entry.split_once(':') else {
                continue;
            };
            if property.starts_with(['-', '~', '*']) {
                continue; // no other file can use it
            }
            let place = [name, types[6], entry].join("\n");
            names.insert((property.to_owned(), place));
        }
    }
    Some(names)
}

/// The names whose types differ between two surfaces of one file.
fn changed(stored: &str, fresh: &str) -> Option<BTreeSet<String>> {
    let (stored, fresh) = (typed_names(stored)?, typed_names(fresh)?);
    Some(
        stored
            .symmetric_difference(&fresh)
            .map(|(name, _)| name.clone())
            .collect(),
    )
}

/// Give `add` the name of each Kotlin declaration whose type changed. False when a
/// surface cannot be read.
///
/// # Safety
/// The caller lends two C strings, and `add` takes `ctx` and a name for its call only.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_closure_kotlin_types(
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

    fn surface(defs: &[&str]) -> String {
        format!(r#"{{"v":7,"lang":12,"lsp":[{}]}}"#, defs.join(","))
    }

    #[test]
    fn a_changed_type_gives_the_name_of_its_declaration() {
        let class = |fields: &str, packages: &str| {
            format!(
                r#"{{"sn":"Pet","lb":"Class","fd":"{fields}","us":{packages},"lg":{KOTLIN},"pv":false}}"#
            )
        };
        let property = |ty: &str, private: bool| {
            format!(
                r#"{{"sn":"mate","lb":"Variable","rt":"c.Pet","ret":"{ty}","us":null,"lg":{KOTLIN},"pv":{private}}}"#
            )
        };
        let names = |before: &[&str], after: &[&str]| {
            changed(&surface(before), &surface(after))
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>()
        };
        let dog = property(".a.Dog", false);
        assert!(names(&[&dog], &[&dog]).is_empty());
        assert_eq!(names(&[&dog], &[&property(".a.Cat", false)]), ["mate"]);
        assert_eq!(names(&[&dog], &[&property(".a.Dog", true)]), ["mate"]);
        assert_eq!(names(&[&dog], &[]), ["mate"]);
        let hidden = property(".a.Dog", true);
        assert!(names(&[&hidden], &[&property(".a.Cat", true)]).is_empty());

        let first = class("first:.a.Dog|=n:Int|-own:.a.Dog|~arg:.a.Dog", "null");
        let second =
            class("first:.a.Cat|=n:Int|-own:.a.Cat|~arg:.a.Cat", "null");
        assert_eq!(names(&[&first], &[&second]), ["first"]);
        let private =
            class("-first:.a.Dog|n:Int|-own:.a.Dog|~arg:.a.Dog", "null");
        assert_eq!(names(&[&first], &[&private]), ["first"]);
        // Another star import can give `Dog` another meaning.
        let stars = [class("a:Dog", r#""x""#), class("a:Dog", r#""x|y""#)];
        assert_eq!(names(&[&stars[0]], &[&stars[1]]), ["Pet", "a"]);
        assert!(changed("{", &surface(&[])).is_none());
    }
}
