//! Answers the questions of `repair_refusals.rs` from the project on disk.

use crate::ansible::starts_sequence;
use crate::delta_rows_ffi::bytes;
use crate::file_kinds;
use crate::lang_specs::lang;
use crate::repair_refusals::Ask;
use crate::source_text::source_text;
use std::ffi::{CString, c_char, c_int, c_long};
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;

unsafe extern "C" {
    fn cbm_language_for_filename(path: *const c_char) -> c_int;
    fn cbm_max_file_bytes() -> c_long;
}

/// C keeps a path in a buffer of this size, with its end.
const PATH_SIZE: usize = 4096;
/// A larger file is no schema or resolver worth a scan.
const SCAN_MAX: u64 = 16 * 1024 * 1024;
/// How much of a file says whether it is a manifest.
const MANIFEST_HEAD: u64 = 4096;

/// The project at the root `repo`.
pub(crate) struct ProjectDisk<'a> {
    repo: &'a [u8],
}

impl<'a> ProjectDisk<'a> {
    pub(crate) fn new(repo: &'a [u8]) -> Self {
        Self { repo }
    }

    pub(crate) fn ask(&self, what: Ask, text: &[u8]) -> bool {
        match what {
            Ask::Exists => self.exists(text),
            Ask::WerfChart => self.is_werf_chart(text),
            Ask::HelmValues => file_kinds::is_helm_values(text),
            Ask::Kustomization => file_kinds::is_kustomization(text),
            Ask::ComposeBeside => self.has_compose_beside(text),
            Ask::Manifest => self.is_manifest(text),
            Ask::TaskList => self.is_task_list(text),
            Ask::GraphqlFile => language(text) == lang::GRAPHQL,
            Ask::GoFile => language(text) == lang::GO,
            Ask::GqlgenConfig => file_kinds::is_gqlgen_config(text),
            Ask::Schema => self
                .source(text)
                .is_some_and(|text| file_kinds::defines_schema(&text)),
            Ask::Method => self.has_method(text, b""),
            Ask::ResolverMethod => self.has_method(text, b"Resolver"),
        }
    }

    /// `None` if the path is too long for C or is no text on Windows.
    fn path(&self, parts: &[&[u8]]) -> Option<PathBuf> {
        let path = [self.repo, b"/", &parts.concat()].concat();
        if path.len() >= PATH_SIZE {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            Some(std::ffi::OsString::from_vec(path).into())
        }
        #[cfg(windows)]
        String::from_utf8(path).ok().map(PathBuf::from)
    }

    fn exists(&self, path: &[u8]) -> bool {
        self.path(&[path]).is_some_and(|path| path.exists())
    }

    /// werf deploys the chart in the folder `.helm` beside its `werf.yaml`.
    /// With a `Chart.yaml` in it, that is an ordinary chart.
    fn is_werf_chart(&self, folder: &[u8]) -> bool {
        let (parent, name) = split(folder);
        let any = |folder: &[&[u8]], names: [&[u8]; 2]| {
            names.iter().any(|name| {
                self.path(&[&folder.concat(), *name])
                    .is_some_and(|path| path.exists())
            })
        };
        name == b".helm"
            && self.path(&[folder]).is_some_and(|path| path.is_dir())
            && !any(&[folder, b"/"], [b"Chart.yaml", b"Chart.yml"])
            && any(&[parent], [b"werf.yaml", b"werf.yml"])
    }

    /// Compose fills in the `.env` of its own folder. A folder that cannot be
    /// named may have a compose file.
    fn has_compose_beside(&self, path: &[u8]) -> bool {
        let Some(folder) = self.path(&[split(path).0]) else {
            return true;
        };
        let Ok(entries) = fs::read_dir(folder) else {
            return false;
        };
        entries.map_while(Result::ok).any(|entry| {
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            file_kinds::is_build_file(name)
                && !name.starts_with(b"skaffold")
                && !entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
    }

    fn is_manifest(&self, path: &[u8]) -> bool {
        self.start_of(path, MANIFEST_HEAD).is_some_and(|head| {
            file_kinds::is_manifest(split(path).1, before_nul(&head))
        })
    }

    fn is_task_list(&self, path: &[u8]) -> bool {
        // SAFETY: it only reads the environment.
        let most = unsafe { cbm_max_file_bytes() };
        self.read(path, most.try_into().unwrap_or(0))
            .is_some_and(|text| starts_sequence(before_nul(&text)))
    }

    fn has_method(&self, path: &[u8], suffix: &[u8]) -> bool {
        self.source(path)
            .is_some_and(|text| file_kinds::has_go_method(&text, suffix))
    }

    fn source(&self, path: &[u8]) -> Option<Vec<u8>> {
        Some(source_text(&self.read(path, SCAN_MAX)?).into_owned())
    }

    /// The first `most` bytes of a file.
    pub(crate) fn start_of(&self, path: &[u8], most: u64) -> Option<Vec<u8>> {
        let mut start = Vec::new();
        // A failed read leaves what came before it, as in C.
        let _ = self.open(path)?.take(most).read_to_end(&mut start);
        Some(start)
    }

    fn open(&self, path: &[u8]) -> Option<File> {
        File::open(self.path(&[path])?).ok()
    }

    /// The whole file, or `None` if it has more than `most` bytes.
    fn read(&self, path: &[u8], most: u64) -> Option<Vec<u8>> {
        let file = self.open(path)?;
        let size = file.metadata().ok()?.len();
        if size > most {
            return None;
        }
        let mut text = Vec::new();
        text.try_reserve_exact(size.try_into().ok()?).ok()?;
        let _ = file.take(size).read_to_end(&mut text);
        Some(text)
    }
}

fn language(path: &[u8]) -> c_int {
    let path = CString::new(path).expect("the text comes from C");
    // SAFETY: the text is terminated.
    unsafe { cbm_language_for_filename(path.as_ptr()) }
}

/// The folder with its last slash, and the name.
fn split(path: &[u8]) -> (&[u8], &[u8]) {
    let name = path.iter().rposition(|&b| b == b'/').map_or(0, |at| at + 1);
    path.split_at(name)
}

/// C ends a text at its first zero byte.
fn before_nul(text: &[u8]) -> &[u8] {
    text.split(|&b| b == 0).next().unwrap_or(text)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_werf_helm_dir(
    repo: *const c_char,
    folder: *const c_char,
) -> bool {
    if repo.is_null() {
        return false;
    }
    // SAFETY: both texts are terminated.
    let (repo, folder) = unsafe { (bytes(repo), bytes(folder)) };
    ProjectDisk::new(repo).is_werf_chart(folder)
}

/// One answer, for the comparison with C.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_refusal_ask(
    repo: *const c_char,
    what: Ask,
    text: *const c_char,
) -> bool {
    // SAFETY: both texts are terminated.
    let (repo, text) = unsafe { (bytes(repo), bytes(text)) };
    ProjectDisk::new(repo).ask(what, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::test_dir::TestDir;

    #[test]
    fn answers_come_from_the_files() {
        let folder = TestDir::new("project-disk");
        let root = folder.path();
        for (path, text) in [
            ("app/werf.yaml", "project: shop\n"),
            ("app/.helm/values.yaml", "a: 1\n"),
            ("both/werf.yaml", "project: shop\n"),
            ("both/.helm/Chart.yaml", "name: shop\n"),
            ("run/compose.yaml", "services: {}\n"),
            ("run/.env", "A=1\n"),
            ("pod.yaml", "apiVersion: v1\nkind: Pod\n"),
            ("late.yaml", "a: 1\n\0apiVersion: v1\n"),
            ("tasks.yml", "- name: copy\n"),
            ("one.graphql", "type A { b: Int }\n"),
            ("two.graphql", "query { a }\n"),
            ("a.go", "package a\n\nfunc (r *queryResolver) A() {}\n"),
            ("b.go", "package a\n\nfunc (s *Server) A() {}\n"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let disk = ProjectDisk::new(root.as_os_str().as_encoded_bytes());
        for (what, yes, no) in [
            (Ask::Exists, "pod.yaml", "gone.yaml"),
            (Ask::WerfChart, "app/.helm", "both/.helm"),
            (Ask::WerfChart, "app/.helm", "run/.helm"),
            (Ask::ComposeBeside, "run/.env", "app/.env"),
            (Ask::Manifest, "pod.yaml", "late.yaml"),
            (Ask::TaskList, "tasks.yml", "pod.yaml"),
            (Ask::GraphqlFile, "one.graphql", "a.go"),
            (Ask::GoFile, "a.go", "one.graphql"),
            (Ask::Schema, "one.graphql", "two.graphql"),
            (Ask::Method, "b.go", "gone.go"),
            (Ask::ResolverMethod, "a.go", "b.go"),
        ] {
            assert!(disk.ask(what, yes.as_bytes()), "{yes}");
            assert!(!disk.ask(what, no.as_bytes()), "{no}");
        }
        // A path that C cannot hold may have a compose file beside it.
        let long = "a".repeat(PATH_SIZE) + "/.env";
        assert!(disk.ask(Ask::ComposeBeside, long.as_bytes()));
        assert!(!disk.ask(Ask::Exists, long.as_bytes()));
    }
}
