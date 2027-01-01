//! Find what gives a C# project global usings that the stored project files do not show:
//! a source file linked from elsewhere, or an SDK that is not Microsoft's.

use std::ffi::{CStr, c_char, c_int};
use std::path::Path;

const NOTHING: c_int = 0;
/// Links a file of the repository from outside the project's folder.
const LINKS: c_int = 1;
/// Can have any using: an unknown SDK, or a link that cannot be followed.
const UNKNOWN: c_int = 2;

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(equals) = rest.find('=') {
        let found = rest[..equals]
            .trim_end()
            .rsplit(char::is_whitespace)
            .next()?;
        let value = rest[equals + 1..].trim_start();
        let quote = value.chars().next()?;
        let (value, after) = value[1..].split_once(quote)?;
        if found == name {
            return Some(value);
        }
        rest = after;
    }
    None
}

/// `depth`: the folders above the file. `project`: a project and not an import.
fn link(include: &str, depth: usize, project: bool) -> c_int {
    const HERE: &str = "$(MSBuildThisFileDirectory)";
    let path = include.trim().replace('\\', "/");
    let (path, here) = path
        .strip_prefix(HERE)
        .map_or((path.as_str(), project), |path| (path, true));
    if path.contains(['$', '@', '%', '&', ':']) || path.starts_with('/') {
        return UNKNOWN;
    }
    match path.split('/').filter(|&part| part == "..").count() {
        0 if project || !here => NOTHING,
        up if here && up <= depth => LINKS,
        _ => UNKNOWN,
    }
}

fn read(text: &str, depth: usize, project: bool) -> c_int {
    let mut found = NOTHING;
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            rest = comment.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        let mut quote = None;
        let end = rest.find(|c| {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), _) if open == c => quote = None,
                _ => {}
            }
            quote.is_none() && c == '>'
        });
        let (tag, after) = rest.split_at(end.unwrap_or(rest.len()));
        rest = after;
        let name = tag.split([' ', '\t', '\r', '\n', '/']).next().unwrap_or("");
        let sdk = match name {
            "Project" | "Import" => attribute(tag, "Sdk"),
            "Sdk" => attribute(tag, "Name"),
            _ => None,
        };
        let mut sdks = sdk.unwrap_or("").split(';').map(str::trim);
        if !sdks.all(|sdk| sdk.is_empty() || sdk.starts_with("Microsoft.")) {
            return UNKNOWN;
        }
        if name.eq_ignore_ascii_case("Compile")
            && let Some(include) = attribute(tag, "Include")
        {
            let links =
                include.split(';').map(|path| link(path, depth, project));
            found = links.max().unwrap_or(NOTHING).max(found);
        }
    }
    found
}

/// Whether the stored form of a project file names an element that [`read`] looks at. It
/// lists every element, but not what the element says.
///
/// # Safety
/// `surface` is NULL or a live C string.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_cs_project_may_link(
    surface: *const c_char,
) -> bool {
    if surface.is_null() {
        return false;
    }
    // SAFETY: The caller keeps the string live during the call.
    let surface = unsafe { CStr::from_ptr(surface) }.to_string_lossy();
    surface.contains(r#""dl":"cs1\nP\t"#)
        && surface.split(r#""sn":""#).skip(1).any(|name| {
            let name = name.split('"').next().unwrap_or("");
            name == "Sdk" || name.eq_ignore_ascii_case("Compile")
        })
}

/// # Safety
/// Both paths are live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_cs_project_links(
    repository: *const c_char,
    file: *const c_char,
    project: bool,
) -> c_int {
    // SAFETY: The caller keeps both strings live during the call.
    let paths = unsafe { (CStr::from_ptr(repository), CStr::from_ptr(file)) };
    let (Ok(repository), Ok(file)) = (paths.0.to_str(), paths.1.to_str()) else {
        return UNKNOWN;
    };
    std::fs::read_to_string(Path::new(repository).join(file))
        .map_or(UNKNOWN, |text| {
            read(&text, file.matches('/').count(), project)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_elements() {
        let may_link = |surface: &CStr| unsafe {
            // SAFETY: The string is a literal.
            mori_cs_project_may_link(surface.as_ptr())
        };
        assert!(may_link(
            cr#"{"lsp":[{"sn":"Project"},{"sn":"Compile"}],"dl":"cs1\nP\t=A\t-\n"}"#
        ));
        assert!(!may_link(
            cr#"{"lsp":[{"sn":"PackageReference"}],"dl":"cs1\nP\t=A\t-\n"}"#
        ));
        // A class of that name in a C# file.
        assert!(!may_link(
            cr#"{"lsp":[{"sn":"Compile"}],"dl":"cs1\nT\t0\n"}"#
        ));
        assert!(!unsafe { mori_cs_project_may_link(std::ptr::null()) });
    }

    #[test]
    fn links_and_sdks() {
        let project = |text: &str| read(text, 1, true);
        let import = |text: &str| read(text, 0, false);
        let compile = |path: &str| format!("<Compile\n Include=\"{path}\" />");
        for (path, in_project, in_import) in [
            ("G.cs", NOTHING, NOTHING),
            ("sub/**/*.cs;a.cs", NOTHING, NOTHING),
            ("../lib/G.cs", LINKS, UNKNOWN),
            ("a.cs; ..\\lib\\*.cs", LINKS, UNKNOWN),
            ("$(MSBuildThisFileDirectory)G.cs", NOTHING, LINKS),
            ("$(MSBuildThisFileDirectory)../lib/G.cs", LINKS, UNKNOWN),
            ("../../far/G.cs", UNKNOWN, UNKNOWN),
            ("$(LibDir)/G.cs", UNKNOWN, UNKNOWN),
            ("@(Shared)", UNKNOWN, UNKNOWN),
            ("/usr/G.cs", UNKNOWN, UNKNOWN),
            ("C:\\G.cs", UNKNOWN, UNKNOWN),
        ] {
            assert_eq!(project(&compile(path)), in_project, "{path}");
            assert_eq!(import(&compile(path)), in_import, "{path}");
        }
        for (text, want) in [
            (
                "<Project Sdk=\"Microsoft.NET.Sdk\"><Compile Remove=\"../a.cs\" />",
                NOTHING,
            ),
            ("<Project Sdk=\"Microsoft.NET.Sdk;Acme.Sdk/1.0\">", UNKNOWN),
            ("<Import Project='Sdk.props' Sdk='Acme.Sdk' />", UNKNOWN),
            ("<Sdk Name=\"Acme.Sdk\" Version=\"1.0\" />", UNKNOWN),
            (
                "<!-- <Sdk Name=\"Acme.Sdk\" /> --><Import Project=\"a.props\" />",
                NOTHING,
            ),
            ("<Compile Condition=\"1 > 0\" Include=\"../a.cs\" />", LINKS),
        ] {
            assert_eq!(project(text), want, "{text}");
        }
    }
}
