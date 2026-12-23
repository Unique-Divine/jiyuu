//! Chooses the files that a scan reads, and builds the PowerShell command for
//! the Windows scans that cannot run in this process.

use std::ffi::{CStr, CString};
use std::io::Write;

use super::native::{self, Regex, Stream};
use super::scan::PATH_SEPARATOR;

/// Match a file pattern with a `/` against a repository path. `*` and `**`
/// match any run of characters, `/` included. `**/` also matches no directory,
/// `?` matches one byte, and a pattern without wildcards matches a substring.
/// All stars are equivalent, so one place to go back to is enough.
fn path_matches(mut pattern: &[u8], mut path: &[u8]) -> bool {
    if !pattern.iter().any(|byte| b"*?".contains(byte)) {
        return native::find(path, pattern).is_some();
    }
    let mut star: Option<(&[u8], &[u8])> = None;
    loop {
        match (pattern, path) {
            ([b'*', ..], _) => {
                let stars =
                    pattern.iter().take_while(|&&byte| byte == b'*').count();
                pattern = &pattern[stars..];
                if stars > 1 {
                    pattern = pattern.strip_prefix(b"/").unwrap_or(pattern);
                }
                star = Some((pattern, path));
            }
            ([wanted, rest @ ..], [byte, tail @ ..])
                if *wanted == b'?' || wanted == byte =>
            {
                (pattern, path) = (rest, tail);
            }
            ([], []) => return true,
            _ => match star {
                Some((after, [_, tail @ ..])) => {
                    star = Some((after, tail));
                    (pattern, path) = (after, tail);
                }
                _ => return false,
            },
        }
    }
}

/// Whether a Windows scan may drop files by this pattern before it reads them.
/// PowerShell applies `-like` to the full path afterwards, so only a plain
/// suffix such as `*.d.ts` is certain to select the same files.
pub(super) fn can_prefilter(file_pattern: &[u8]) -> bool {
    file_pattern.strip_prefix(b"*.").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.iter().all(|byte| {
                byte.is_ascii_alphanumeric() || b"._-".contains(byte)
            })
    })
}

#[cfg(any(windows, test, feature = "native-engine-test-seams"))]
/// Whether a path has the suffix of a pattern that `can_prefilter` accepts.
pub(super) fn matches_suffix(path: &[u8], file_pattern: &[u8]) -> bool {
    let suffix = &file_pattern[1..];
    path.len()
        .checked_sub(suffix.len())
        .is_some_and(|start| path[start..].eq_ignore_ascii_case(suffix))
}

#[cfg(unix)]
fn name_matches(file_pattern: &CStr, path: &CStr) -> bool {
    let name = path
        .to_bytes()
        .iter()
        .rposition(|&byte| byte == b'/')
        .map_or(0, |slash| slash + 1);
    let name = &path.to_bytes_with_nul()[name..];
    // SAFETY: Both strings are terminated.
    unsafe {
        libc::fnmatch(
            crate::ffi_output::c_str(file_pattern),
            name.as_ptr().cast(),
            0,
        ) == 0
    }
}

/// PowerShell filters by name after the scan. Only a suffix is applied here.
#[cfg(not(unix))]
fn name_matches(file_pattern: &CStr, path: &CStr) -> bool {
    let pattern = file_pattern.to_bytes();
    !can_prefilter(pattern) || matches_suffix(path.to_bytes(), pattern)
}

/// Write the indexed files that pass both filters, and return their number.
///
/// The path filter is the regex that is later applied to each match, so it can
/// only skip files whose matches would be dropped.
pub(super) fn write_list(
    files: Vec<CString>,
    root: &CStr,
    file_pattern: Option<&CStr>,
    path_filter: Option<&Regex>,
    list: &mut Stream,
) -> usize {
    let has_slash = |pattern: &&CStr| pattern.to_bytes().contains(&b'/');
    let path_glob = file_pattern.filter(has_slash);
    let name_glob = file_pattern.filter(|pattern| !has_slash(pattern));
    let mut written = 0;
    for mut file in files {
        // A line break would start another entry of the Windows list.
        if file.as_bytes().iter().any(|byte| b"\r\n".contains(byte)) {
            continue;
        }
        if cfg!(windows) && (path_filter.is_some() || path_glob.is_some()) {
            let mut path = file.into_bytes_with_nul();
            native::normalize_separators(&mut path);
            file = CString::from_vec_with_nul(path)
                .expect("the length does not change");
        }
        if path_filter.is_some_and(|filter| !filter.is_match(&file))
            || path_glob.is_some_and(|pattern| {
                !path_matches(pattern.to_bytes(), file.as_bytes())
            })
            || name_glob.is_some_and(|pattern| !name_matches(pattern, &file))
        {
            continue;
        }
        // The graph can still name a directory or a deleted file. Neither may
        // fail the scan. A link is not followed.
        let path = native::join(root, &file);
        if !native::is_regular_file(&path) {
            continue;
        }
        let mut entry = path.into_bytes();
        entry.push(PATH_SEPARATOR);
        // A short write is not reported, as in the C handler.
        let _ = list.write_all(&entry);
        written += 1;
    }
    written
}

#[cfg(any(windows, test, feature = "native-engine-test-seams"))]
/// The files of a command scan on Windows.
pub(super) enum Scope<'a> {
    /// A list with one path on each line.
    List(&'a CStr),
    Directory(&'a CStr),
}

#[cfg(any(windows, test, feature = "native-engine-test-seams"))]
/// The PowerShell scan. It prints path, line number and line with tabs between
/// them. Windows PowerShell 5.1 would write a pipe in the code page of the
/// console, so the command sets UTF-8 first.
pub(super) fn powershell_command(
    scope: &Scope<'_>,
    file_pattern: Option<&CStr>,
    pattern_file: &CStr,
    use_regex: bool,
) -> CString {
    let pattern_file = pattern_file.to_string_lossy();
    let file_pattern = file_pattern.map(CStr::to_string_lossy);
    let simple = if use_regex { "" } else { " -SimpleMatch" };
    let pipeline = match scope {
        Scope::List(list) => {
            let filter = file_pattern.map_or_else(String::new, |pattern| {
                format!(" | Where-Object {{ $_.Path -like '*{pattern}' }}")
            });
            format!(
                "$pat = Get-Content -Encoding UTF8 -LiteralPath '{pattern_file}'; \
                 Get-Content -Encoding UTF8 -LiteralPath '{}' | \
                 ForEach-Object {{ Select-String -LiteralPath $_ -Pattern $pat{simple} \
                 -ErrorAction Stop }}{filter}",
                list.to_string_lossy()
            )
        }
        Scope::Directory(root) => {
            let include = file_pattern.map_or_else(String::new, |pattern| {
                format!(" -Include '{pattern}'")
            });
            format!(
                "Get-ChildItem -Recurse -Path '{}\\*'{include} -File \
                 -ErrorAction SilentlyContinue | Select-String -Pattern \
                 (Get-Content -Encoding UTF8 -LiteralPath '{pattern_file}'){simple} \
                 -ErrorAction Stop",
                root.to_string_lossy()
            )
        }
    };
    CString::new(format!(
        "powershell -Command \"[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
         {pipeline} | ForEach-Object {{ $_.Path + [char]9 + $_.LineNumber + \
         [char]9 + $_.Line }}\""
    ))
    .expect("the parts are C strings")
}

#[cfg(test)]
#[path = "operands_test.rs"]
mod tests;
