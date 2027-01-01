//! The Kotlin declarations of a changed file whose types other files now read in
//! another way.
//!
//! `find().mate.eat()` needs the type of `mate`, but the graph stores no edge for the
//! use of a property. So the file with this call is found by the word `mate`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_void};

use serde_json::Value;

/// What a definition tells other files about types, except for the names of its
/// parents and parameters: a change of those builds the index in full.
const TYPE_KEYS: [&str; 7] = ["sn", "rt", "ext", "ret", "lr", "li", "us"];

/// How many arguments a function takes. It depends on this which calls reach it.
const COUNT_KEYS: [&str; 2] = ["amin", "amax"];

/// The name of each visible declaration of a Kotlin file with all that decides its type.
fn typed_names(surface: &str) -> Option<BTreeSet<(String, String)>> {
    let surface: Value = serde_json::from_str(surface).ok()?;
    let mut names = BTreeSet::new();
    for def in surface["lsp"].as_array()? {
        if def["pv"] == true {
            continue;
        }
        let name = def["sn"].as_str()?;
        let types = TYPE_KEYS.map(|key| def[key].as_str().unwrap_or_default());
        let counts = COUNT_KEYS.map(|key| def[key].to_string());
        names.insert((
            name.to_owned(),
            [types.join("\n"), counts.join("\n")].concat(),
        ));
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
pub(crate) fn changed(stored: &str, fresh: &str) -> Option<BTreeSet<String>> {
    let (stored, fresh) = (typed_names(stored)?, typed_names(fresh)?);
    Some(
        stored
            .symmetric_difference(&fresh)
            .map(|(name, _)| name.clone())
            .collect(),
    )
}

/// Whether a type of both surfaces is now visible in another way. Then a short name
/// can mean another class in files that the callers of its users do not name.
fn type_scope_changed(stored: &str, fresh: &str) -> Option<bool> {
    let types = |surface: &str| {
        let surface: Value = serde_json::from_str(surface).ok()?;
        let mut types = BTreeMap::<String, BTreeSet<(bool, bool)>>::new();
        for def in surface["lsp"].as_array()? {
            if let Some("Class" | "Interface" | "Enum" | "Type") =
                def["lb"].as_str()
            {
                types
                    .entry(def["sn"].as_str()?.to_owned())
                    .or_default()
                    .insert((def["pv"] == true, def["in"] == true));
            }
        }
        Some(types)
    };
    let (stored, fresh) = (types(stored)?, types(fresh)?);
    Some(
        stored.iter().any(|(name, scope)| {
            fresh.get(name).is_some_and(|new| new != scope)
        }),
    )
}

/// True also when a surface cannot be read.
///
/// # Safety
/// The caller lends two C strings.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_closure_kotlin_type_scope_changed(
    stored: *const c_char,
    fresh: *const c_char,
) -> bool {
    // SAFETY: The caller lends both strings.
    let (stored, fresh) = unsafe {
        (
            CStr::from_ptr(stored).to_str(),
            CStr::from_ptr(fresh).to_str(),
        )
    };
    let (Ok(stored), Ok(fresh)) = (stored, fresh) else {
        return true;
    };
    type_scope_changed(stored, fresh).unwrap_or(true)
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
        format!(r#"{{"v":9,"lang":12,"lsp":[{}]}}"#, defs.join(","))
    }

    #[test]
    fn a_type_that_stays_can_change_its_scope() {
        let dog = |label: &str, private: bool, nested: bool| {
            surface(&[&format!(
                r#"{{"sn":"Dog","lb":"{label}","pv":{private},"in":{nested}}}"#
            )])
        };
        let changed = |a: &str, b: &str| type_scope_changed(a, b).unwrap();
        let open = dog("Class", false, false);
        let hidden = dog("Class", true, false);
        assert!(changed(&hidden, &open) && changed(&open, &hidden));
        assert!(changed(&open, &dog("Class", false, true)));
        assert!(!changed(&open, &open) && !changed(&open, &surface(&[])));
        // A function is found by the files that write its name.
        let functions = [true, false].map(|p| dog("Function", p, false));
        assert!(!changed(&functions[0], &functions[1]));
        assert!(type_scope_changed("{", &open).is_none());
    }

    #[test]
    fn a_changed_type_gives_the_name_of_its_declaration() {
        let class = |fields: &str, packages: &str| {
            format!(
                r#"{{"sn":"Pet","lb":"Class","fd":"{fields}","us":{packages},"pv":false}}"#
            )
        };
        let property = |ty: &str, private: bool| {
            format!(
                r#"{{"sn":"mate","lb":"Variable","rt":"c.Pet","ret":"{ty}","us":null,"pv":{private}}}"#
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
        let put = |least: i32| {
            format!(r#"{{"sn":"put","lb":"Method","amin":{least},"amax":2}}"#)
        };
        assert!(names(&[&put(2)], &[&put(2)]).is_empty());
        assert_eq!(names(&[&put(2)], &[&put(1)]), ["put"]);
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
