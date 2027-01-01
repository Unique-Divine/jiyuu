//! A gqlgen config (`gqlgen.yml`), as far as GraphQL routes need it: where the
//! schema files and the resolvers of a server are, as paths in the project.

use crate::delta_rows_ffi::bytes;
use crate::project_disk::ProjectDisk;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null_mut;

const MAX_BYTES: u64 = 256 * 1024;
const MAX_GLOBS: usize = 64;

/// The values of a config, as its file writes them.
#[derive(Default)]
struct Values<'a> {
    /// The items of a list with one line each.
    schema_list: Vec<&'a [u8]>,
    /// The text after `schema:`, which can be a list in brackets.
    schema: Option<&'a [u8]>,
    has_schema: bool,
    has_resolver: bool,
    layout: Option<&'a [u8]>,
    dir: Option<&'a [u8]>,
    filename: Option<&'a [u8]>,
}

pub(crate) struct Config {
    schema_globs: Vec<Vec<u8>>,
    /// The folder of the resolvers with its last slash, empty for the root of
    /// the project. `None` if the config generates no resolvers.
    pub(crate) resolver_folder: Option<Vec<u8>>,
}

pub(crate) fn load(disk: &ProjectDisk, path: &[u8]) -> Option<Config> {
    let text = disk.start_of(path, MAX_BYTES)?;
    let yaml = Yaml::parse(&text)?;
    Some(config(&yaml.values(), path))
}

fn config(values: &Values, path: &[u8]) -> Config {
    let folder = folder(path);
    let mut globs: Vec<_> = match values.schema {
        _ if !values.schema_list.is_empty() => values
            .schema_list
            .iter()
            .filter_map(|v| scalar(v))
            .collect(),
        Some(schema) => inline_list(schema),
        None => Vec::new(),
    };
    globs.truncate(MAX_GLOBS);
    if !values.has_schema {
        globs.push(b"schema.graphql"); // the default of gqlgen
    }
    let value =
        |text: Option<&'_ [u8]>| text.and_then(scalar).map(<[u8]>::to_vec);
    let resolver_folder = match value(values.layout) {
        _ if !values.has_resolver => None,
        Some(layout) if layout == b"follow-schema" => value(values.dir)
            .and_then(|dir| join(folder, &dir))
            .map(|mut dir| {
                if !dir.is_empty() && !dir.ends_with(b"/") {
                    dir.push(b'/');
                }
                dir
            }),
        _ => {
            let file = value(values.filename);
            join(folder, file.as_deref().unwrap_or(b"resolver.go"))
                .map(|file| self::folder(&file).to_vec())
        }
    };
    Config {
        schema_globs: globs
            .iter()
            .filter_map(|glob| join(folder, glob))
            .collect(),
        resolver_folder,
    }
}

/// The items of `[a, b]`, or the one value.
fn inline_list(text: &[u8]) -> Vec<&[u8]> {
    let Some(items) = trim_start(text).strip_prefix(b"[") else {
        return scalar(text).into_iter().collect();
    };
    let items = items.split(|&b| b == b']').next().unwrap_or(items);
    items.split(|&b| b == b',').filter_map(scalar).collect()
}

/// A value without the blanks around it, its quotes and a comment after it.
/// `None` if nothing is left.
fn scalar(text: &[u8]) -> Option<&[u8]> {
    let text = trim_start(text);
    let value = match text {
        [quote @ (b'"' | b'\''), rest @ ..] => {
            &rest[..rest.iter().position(|b| b == quote)?]
        }
        _ => {
            let comment = (0..text.len()).find(|&at| {
                text[at] == b'#' && (at == 0 || is_blank(text[at - 1]))
            });
            let text = &text[..comment.unwrap_or(text.len())];
            let end = text.iter().rposition(|&b| !is_blank(b));
            &text[..end.map_or(0, |at| at + 1)]
        }
    };
    (!value.is_empty()).then_some(value)
}

fn trim_start(text: &[u8]) -> &[u8] {
    let start = text.iter().position(|&b| !is_blank(b));
    &text[start.unwrap_or(text.len())..]
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// The path that the config in `folder` names, without `.` and `..`. A last
/// slash stays. `None` if the path leaves the project.
fn join(folder: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let path = [folder, path].concat();
    let mut parts = Vec::new();
    for part in path.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    let mut joined = parts.join(&b'/');
    if !parts.is_empty() && path.ends_with(b"/") {
        joined.push(b'/');
    }
    Some(joined)
}

/// The folder of a path with its last slash.
fn folder(path: &[u8]) -> &[u8] {
    let end = path.iter().rposition(|&b| b == b'/');
    &path[..end.map_or(0, |at| at + 1)]
}

/// A document of the YAML reader in C.
struct Yaml(*mut c_void);

unsafe extern "C" {
    fn cbm_yaml_parse(text: *const c_char, len: c_int) -> *mut c_void;
    fn cbm_yaml_free(doc: *mut c_void);
    fn cbm_yaml_has(doc: *const c_void, path: *const c_char) -> bool;
    fn cbm_yaml_get_str(
        doc: *const c_void,
        path: *const c_char,
    ) -> *const c_char;
    fn cbm_yaml_get_str_list(
        doc: *const c_void,
        path: *const c_char,
        items: *mut *const c_char,
        most: c_int,
    ) -> c_int;
}

impl Yaml {
    fn parse(text: &[u8]) -> Option<Self> {
        let len = text.len().try_into().ok()?;
        let text = [text, b"\0"].concat(); // a guard after the text
        // SAFETY: the text has `len` bytes, and the reader copies them.
        let doc = unsafe { cbm_yaml_parse(text.as_ptr().cast(), len) };
        (!doc.is_null()).then_some(Self(doc))
    }

    fn values(&self) -> Values<'_> {
        let mut items = [std::ptr::null(); MAX_GLOBS];
        // SAFETY: the document is valid, the paths are terminated and `items`
        // has room for its length. The texts live as long as the document.
        unsafe {
            let has = |path: &CStr| cbm_yaml_has(self.0, path.as_ptr());
            let get = |path: &CStr| {
                let text = cbm_yaml_get_str(self.0, path.as_ptr());
                (!text.is_null()).then(|| bytes(text))
            };
            let schema = c"schema";
            let count = cbm_yaml_get_str_list(
                self.0,
                schema.as_ptr(),
                items.as_mut_ptr(),
                MAX_GLOBS as c_int,
            );
            let items = &items[..count.max(0) as usize];
            Values {
                schema_list: items.iter().map(|item| bytes(*item)).collect(),
                schema: get(schema),
                has_schema: has(schema),
                has_resolver: has(c"resolver"),
                layout: get(c"resolver.layout"),
                dir: get(c"resolver.dir"),
                filename: get(c"resolver.filename"),
            }
        }
    }
}

impl Drop for Yaml {
    fn drop(&mut self) {
        // SAFETY: the document is ours.
        unsafe { cbm_yaml_free(self.0) }
    }
}

/// `cbm_gqlgen_config_t`.
#[repr(C)]
struct ConfigC {
    schema_globs: *mut *mut c_char,
    schema_count: c_int,
    resolver_folder: *mut c_char,
}

const EMPTY: ConfigC = ConfigC {
    schema_globs: null_mut(),
    schema_count: 0,
    resolver_folder: null_mut(),
};

/// Returns 0, or -1 if the config cannot be read. C frees `out` with
/// `cbm_gqlgen_config_free`.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gqlgen_config_load(
    repo: *const c_char,
    path: *const c_char,
    out: *mut ConfigC,
) -> c_int {
    let text = |text: Vec<u8>| {
        CString::new(text)
            .expect("the text comes from C")
            .into_raw()
    };
    // SAFETY: `out` is writable, and both texts are null or terminated.
    unsafe {
        out.write(EMPTY);
        if repo.is_null() || path.is_null() {
            return -1;
        }
        let disk = ProjectDisk::new(bytes(repo));
        let Some(config) = load(&disk, bytes(path)) else {
            return -1;
        };
        let globs: Box<[_]> =
            config.schema_globs.into_iter().map(text).collect();
        out.write(ConfigC {
            schema_count: globs.len() as c_int,
            schema_globs: Box::into_raw(globs).cast(),
            resolver_folder: config.resolver_folder.map_or(null_mut(), text),
        });
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gqlgen_config_free(config: *mut ConfigC) {
    // SAFETY: `config` is null, empty or from `cbm_gqlgen_config_load`.
    unsafe {
        let Some(config) = config.as_mut() else {
            return;
        };
        let config = std::mem::replace(config, EMPTY);
        if !config.schema_globs.is_null() {
            let globs = std::ptr::slice_from_raw_parts_mut(
                config.schema_globs,
                config.schema_count as usize,
            );
            for glob in Box::from_raw(globs) {
                drop(CString::from_raw(glob));
            }
        }
        if !config.resolver_folder.is_null() {
            drop(CString::from_raw(config.resolver_folder));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::test_dir::TestDir;

    /// The schema files and the folder of the resolvers that `text` gives for a
    /// config in the folder `api`.
    fn read(text: &str) -> (Vec<String>, Option<String>) {
        let folder = TestDir::new("gqlgen-config");
        std::fs::create_dir(folder.path().join("api")).unwrap();
        std::fs::write(folder.path().join("api/gqlgen.yml"), text).unwrap();
        let root = folder.path().as_os_str().as_encoded_bytes();
        let config = load(&ProjectDisk::new(root), b"api/gqlgen.yml").unwrap();
        let text = |text: Vec<u8>| String::from_utf8(text).unwrap();
        (
            config.schema_globs.into_iter().map(text).collect(),
            config.resolver_folder.map(text),
        )
    }

    #[test]
    fn schema_files_are_paths_in_the_project() {
        let globs = |text: &str| read(text).0;
        assert_eq!(globs("exec:\n  filename: a.go\n"), ["api/schema.graphql"]);
        assert_eq!(globs("schema: ../s/*.graphql # all\n"), ["s/*.graphql"]);
        assert_eq!(
            globs("schema: ['a.graphql', \"./b.graphql\"]\n"),
            ["api/a.graphql", "api/b.graphql"]
        );
        // The second one is outside of the project.
        assert_eq!(
            globs("schema:\n  - a/*.graphql\n  - ../../b.graphql\n"),
            ["api/a/*.graphql"]
        );
    }

    #[test]
    fn the_layout_says_where_the_resolvers_are() {
        let folder = |text: &str| read(text).1;
        assert_eq!(folder("schema: a.graphql\n"), None);
        for (resolver, expected) in [
            ("filename: graph/resolver.go", Some("api/graph/")),
            ("type: Resolver", Some("api/")),
            ("filename: ../resolver.go", Some("")),
            ("layout: follow-schema\n  dir: graph", Some("api/graph/")),
            ("layout: follow-schema\n  dir: ..", Some("")),
            ("layout: follow-schema\n  dir: ../..", None),
            ("layout: follow-schema", None),
        ] {
            let text = format!("resolver:\n  {resolver}\n");
            assert_eq!(folder(&text).as_deref(), expected, "{resolver}");
        }
    }

    #[test]
    fn a_missing_config_gives_nothing() {
        let folder = TestDir::new("gqlgen-config");
        let root = folder.path().as_os_str().as_encoded_bytes();
        assert!(load(&ProjectDisk::new(root), b"gqlgen.yml").is_none());
    }
}
