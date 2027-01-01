//! Find the files that a new or removed name can affect.
//!
//! The graph knows who used a name that is gone, but not who would use a new
//! one: a reference that found nothing is not always stored. A reference has to
//! be written down, though, so a file whose text holds none of the names keeps
//! its edges.

use crate::source_text::{is_pdf, source_text};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A definition.
pub(crate) const DEFINITION: c_int = 1;
/// A folder, or the name of a code file without its extension.
pub(crate) const MODULE: c_int = 2;
/// `index`, `mod`, and so on: written only as the end of a path.
pub(crate) const ENTRY: c_int = 4;
/// The repository path of a file. It is found by its file name.
pub(crate) const FILE: c_int = 8;
/// Like `FILE`, for a file name that no other file has.
pub(crate) const FIRST_FILE: c_int = 16;

/// Shorter names pair up with too many file names.
const MIN_PAIRED_STEM: usize = 3;

#[repr(C)]
pub(crate) struct ChangedName {
    pub(crate) text: *const c_char,
    kind: c_int,
}

#[repr(C)]
pub(crate) struct ScanFile {
    pub(crate) path: *const c_char,
    pub(crate) rel_path: *const c_char,
    pub(crate) markdown: bool,
    pub(crate) hit: bool,
}

#[derive(Default)]
struct Names<'a> {
    words: HashMap<Vec<u8>, c_int>,
    files: HashMap<Vec<u8>, Vec<(&'a [u8], bool)>>,
    stems: Vec<Vec<u8>>,
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') || b >= 128
}

/// `my-file`, `my_file` and `myFile` are one name in some of the lookups.
fn fold(word: &[u8]) -> Vec<u8> {
    word.iter()
        .filter(|b| !matches!(b, b'_' | b'-'))
        .map(u8::to_ascii_lowercase)
        .collect()
}

fn split_path(path: &[u8]) -> (&[u8], &[u8]) {
    path.iter()
        .rposition(|&b| b == b'/')
        .map_or((&[][..], path), |at| (&path[..at], &path[at + 1..]))
}

fn trim_dots(mut name: &[u8]) -> &[u8] {
    while let [b'.', rest @ ..] | [rest @ .., b'.'] = name {
        name = rest;
    }
    name
}

impl<'a> Names<'a> {
    fn add(&mut self, text: &'a [u8], kind: c_int) {
        if kind & (FILE | FIRST_FILE) != 0 {
            let base = trim_dots(split_path(text).1);
            if base.iter().all(|&b| word_byte(b) || b == b'.') {
                self.files
                    .entry(base.to_ascii_lowercase())
                    .or_default()
                    .push((text, kind == FIRST_FILE));
                return;
            }
        }
        // A name with other characters is found by its longest word.
        let base = split_path(text).1;
        let word = base
            .split(|&b| !word_byte(b))
            .max_by_key(|word| word.len())
            .unwrap_or_default();
        let key = fold(word);
        if key.is_empty() {
            return;
        }
        if kind == MODULE && key.len() >= MIN_PAIRED_STEM {
            self.stems.push(key.clone());
        }
        let kind = if word.len() == text.len() {
            kind
        } else {
            DEFINITION | MODULE
        };
        *self.words.entry(key).or_default() |= kind;
    }

    /// `foo.py` and `foo_test.py` pair up by their names alone.
    fn pairs_with(&self, rel_path: &[u8]) -> bool {
        let base = split_path(rel_path).1;
        let stem = base.split(|&b| b == b'.').next().unwrap_or(base);
        let stem = fold(stem);
        stem.len() >= MIN_PAIRED_STEM
            && self
                .stems
                .iter()
                .any(|name| contains(&stem, name) || contains(name, &stem))
    }

    fn in_text(&self, text: &[u8], rel_path: &[u8], markdown: bool) -> bool {
        let mut at = 0;
        while at < text.len() {
            if !word_byte(text[at]) {
                at += 1;
                continue;
            }
            let start = at;
            while at < text.len() && word_byte(text[at]) {
                at += 1;
            }
            if self.word_at(text, start, at, markdown)
                || self.file_at(text, start, at, rel_path, markdown)
            {
                return true;
            }
        }
        false
    }

    fn word_at(
        &self,
        text: &[u8],
        start: usize,
        end: usize,
        markdown: bool,
    ) -> bool {
        let word = &text[start..end];
        let known = |word: &[u8]| {
            self.words.get(&fold(word)).is_some_and(|&kind| {
                stands_for(kind, text, start, end, markdown)
            })
        };
        if known(word) {
            return true;
        }
        // `\nfoo` in a string, and `%20foo` in a link.
        let escape = escape_len(text, start);
        if escape > 0 && word.len() > escape && known(&word[escape..]) {
            return true;
        }
        // `a-b` can also be a subtraction.
        word.contains(&b'-') && word.split(|&b| b == b'-').any(known)
    }

    /// The file name that ends in the word at `start..end`, if it is one.
    fn file_at(
        &self,
        text: &[u8],
        start: usize,
        end: usize,
        rel_path: &[u8],
        markdown: bool,
    ) -> bool {
        if self.files.is_empty()
            || (text.get(end) == Some(&b'.')
                && text.get(end + 1).is_some_and(|&b| word_byte(b)))
        {
            return false; // a longer name follows
        }
        let run = |stop: fn(u8) -> bool| {
            text[..start]
                .iter()
                .rposition(|&b| !stop(b))
                .map_or(0, |at| at + 1)
        };
        let first = run(|b| word_byte(b) || b == b'.');
        let name = trim_dots(&text[first..end]);
        let escape = escape_len(text, first);
        [name, name.get(escape..).unwrap_or_default()]
            .iter()
            .filter_map(|name| self.files.get(&name.to_ascii_lowercase()))
            .flatten()
            .any(|&(path, first_of_name)| {
                if !markdown {
                    return true;
                }
                let from = run(|b| {
                    word_byte(b)
                        || matches!(b, b'.' | b'/' | b'%' | b'~' | b'+' | b'@')
                });
                link_can_reach(&text[from..end], rel_path, path, first_of_name)
            })
    }
}

fn contains(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len()).any(|window| window == part)
}

fn escape_len(text: &[u8], start: usize) -> usize {
    match start.checked_sub(1).map(|at| text[at]) {
        Some(b'\\') => 1,
        Some(b'%') => 2,
        _ => 0,
    }
}

/// In code every word counts. In Markdown a reference is a path, a dotted name,
/// `path::name`, or `name()`, so plain prose does not count.
fn stands_for(
    kind: c_int,
    text: &[u8],
    start: usize,
    end: usize,
    markdown: bool,
) -> bool {
    let before = start.checked_sub(1).map(|at| text[at]);
    let after = text.get(end).copied();
    let joins = |b: u8| {
        after == Some(b) && text.get(end + 1).is_some_and(|&b| word_byte(b))
    };
    let ends_path = matches!(before, Some(b'/' | b'.'));
    if kind & ENTRY != 0 && ends_path {
        return true;
    }
    if !markdown {
        return kind & (DEFINITION | MODULE) != 0;
    }
    if matches!(before, Some(b'\\' | b'%')) {
        return true;
    }
    (kind & DEFINITION != 0
        && (matches!(before, Some(b'.' | b':'))
            || after == Some(b'(')
            || joins(b'.')))
        || (kind & MODULE != 0
            && (ends_path
                || matches!(before, Some(b'(' | b'<' | b'`'))
                || (before == Some(b' ')
                    && start >= 2
                    && text[start - 2] == b':')
                || after == Some(b'/')
                || joins(b'.')))
}

/// Can `link`, written in the document `doc`, name the file `path`? A link is
/// read from the folder of the document and from the root.
fn link_can_reach(
    link: &[u8],
    doc: &[u8],
    path: &[u8],
    first_of_name: bool,
) -> bool {
    if link.contains(&b'%') {
        return true;
    }
    let mut rest = link;
    while let [b'.', b'/', tail @ ..] | [b'.', b'.', b'/', tail @ ..] = rest {
        rest = tail;
    }
    if rest.contains(&b'/') {
        let rest = rest.strip_prefix(b"/").unwrap_or(rest);
        return path.len() >= rest.len()
            && path[path.len() - rest.len()..].eq_ignore_ascii_case(rest)
            && (path.len() == rest.len()
                || path[path.len() - rest.len() - 1] == b'/');
    }
    first_of_name
        || rest.len() < link.len()
        || split_path(doc).0 == split_path(path).0
}

/// Set `hit` on each file whose text can refer to one of the names. Returns
/// false when a file could not be read.
///
/// # Safety
/// The caller lends both arrays and their strings for this call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_closure_find_names(
    names: *const ChangedName,
    name_count: usize,
    files: *mut ScanFile,
    file_count: usize,
    workers: c_int,
) -> bool {
    if name_count == 0 || file_count == 0 {
        return true;
    }
    // SAFETY: both arrays are nonempty and live, and `files` is not shared.
    let (names, files) = unsafe {
        (
            slice::from_raw_parts(names, name_count),
            slice::from_raw_parts_mut(files, file_count),
        )
    };
    let mut wanted = Names::default();
    for name in names {
        // SAFETY: the caller passes NUL-terminated strings.
        wanted.add(unsafe { CStr::from_ptr(name.text) }.to_bytes(), name.kind);
    }
    let paths: Vec<_> = files
        .iter()
        .map(|file| {
            // SAFETY: the caller passes NUL-terminated strings.
            let (path, rel_path) = unsafe {
                (CStr::from_ptr(file.path), CStr::from_ptr(file.rel_path))
            };
            (path.to_string_lossy(), rel_path.to_bytes(), file.markdown)
        })
        .collect();
    let hits: Vec<_> = files.iter().map(|_| AtomicBool::new(false)).collect();
    let (next, failed) = (AtomicUsize::new(0), AtomicBool::new(false));
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, 16) {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, rel_path, markdown)) = paths.get(at) else {
                        return;
                    };
                    let Ok(text) = std::fs::read(path.as_ref()) else {
                        failed.store(true, Ordering::Relaxed);
                        return;
                    };
                    let text = source_text(&text);
                    // The words of a binary document cannot be read here.
                    let hit = is_pdf(&text)
                        || text.iter().take(8192).any(|&b| b == 0)
                        || wanted.pairs_with(rel_path)
                        || wanted.in_text(&text, rel_path, *markdown);
                    hits[at].store(hit, Ordering::Relaxed);
                }
            });
        }
    });
    for (file, hit) in files.iter_mut().zip(hits) {
        file.hit = hit.into_inner();
    }
    !failed.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str, kind: c_int, doc: &str, text: &str) -> bool {
        let mut names = Names::default();
        names.add(name.as_bytes(), kind);
        names.in_text(text.as_bytes(), doc.as_bytes(), doc.ends_with(".md"))
    }

    #[test]
    fn code_counts_every_whole_word() {
        for text in [
            "load_user()",
            "x = loadUser",
            "a-load_user",
            r#""\nload_user""#,
            "// see load-user",
        ] {
            assert!(found("load_user", DEFINITION, "a.py", text), "{text}");
        }
        for text in ["reload_user()", "load_users", "load user"] {
            assert!(!found("load_user", DEFINITION, "a.py", text), "{text}");
        }
        assert!(found("index", ENTRY, "a.ts", "from './lib/index'"));
        assert!(!found("index", ENTRY, "a.ts", "for (const index of x)"));
    }

    #[test]
    fn markdown_counts_only_references() {
        for text in ["`mod.run`", "`a.py::run`", "`run()`", "`run.now`"] {
            assert!(found("run", DEFINITION, "a.md", text), "{text}");
        }
        for text in ["a long run.", "run the tests", "`run`"] {
            assert!(!found("run", DEFINITION, "a.md", text), "{text}");
        }
        for text in ["`tools/`", "[x](tools)", "[x]: tools", "`tools.run`"] {
            assert!(found("tools", MODULE, "a.md", text), "{text}");
        }
        assert!(!found("tools", MODULE, "a.md", "the tools we use."));
    }

    #[test]
    fn a_link_counts_when_it_can_reach_the_file() {
        let doc = "docs/guide.md";
        let path = "docs/api/README.md";
        for text in [
            "[x](api/README.md)",
            "[x](../docs/api/README.md)",
            "`docs/api/README.md`",
            "[x](api%2FREADME.md)",
        ] {
            assert!(found(path, FILE, doc, text), "{text}");
        }
        for text in ["[x](README.md)", "`other/README.md`", "README.md.bak"] {
            assert!(!found(path, FILE, doc, text), "{text}");
        }
        assert!(found(path, FILE, "docs/api/a.md", "`README.md`"));
        // The first file of this name turns a plain word into a reference.
        assert!(found(path, FIRST_FILE, doc, "`README.md`"));
        assert!(found(path, FILE, "a.py", "open('README.md')"));
        assert!(found("docs/my plan.md", FILE, "a.md", "[x](my%20plan.md)"));
    }

    #[test]
    fn tests_pair_with_files_by_name() {
        let mut names = Names::default();
        names.add(b"parser", MODULE);
        assert!(names.pairs_with(b"tests/test_parser.py"));
        assert!(!names.pairs_with(b"tests/test_lexer.py"));
    }
}
