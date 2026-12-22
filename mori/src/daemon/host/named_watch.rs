//! The optional list of checkouts that a permanent daemon always watches.
//! MORI_NAMED_WATCH_FILE names the file, and the daemon loop polls it.

use std::ffi::{CStr, CString, OsStr, c_char};
use std::fs::{File, symlink_metadata};
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::Deserialize;
use serde_json::value::RawValue;

const LIMIT: usize = 128;
const FILE_CAP: u64 = 64 * 1024;

/// cbm_daemon_named_watch_t
#[repr(C)]
pub(crate) struct NamedWatch {
    pub(crate) project: *const c_char,
    pub(crate) root: *const c_char,
    pending: bool,
}

/// One valid list. The entries point into the strings beside them, whose
/// buffers do not move with the snapshot.
pub(crate) struct Snapshot {
    pub(crate) entries: Vec<NamedWatch>,
    names: Vec<(CString, CString)>,
}

impl Snapshot {
    /// The file is an array of objects that hold exactly a project and a root.
    pub(crate) fn parse(content: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            project: String,
            root: String,
        }

        let items: Vec<&RawValue> = serde_json::from_slice(content).ok()?;
        if items.len() > LIMIT {
            return None;
        }
        let names = items
            .into_iter()
            .map(|item| {
                // A derived struct also reads arrays, which are not valid.
                let item = item.get();
                let entry: Entry = item
                    .starts_with('{')
                    .then(|| serde_json::from_str(item).ok())??;
                Some((
                    CString::new(entry.project).ok()?,
                    CString::new(entry.root).ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        let entries = names
            .iter()
            .map(|(project, root)| NamedWatch {
                project: crate::ffi_output::c_str(project),
                root: crate::ffi_output::c_str(root),
                pending: false,
            })
            .collect();
        Some(Self { entries, names })
    }

    /// Entries whose checkout does not exist.
    pub(crate) fn missing(&self) -> impl Iterator<Item = (&CStr, &CStr)> {
        self.names
            .iter()
            .filter(|(_, root)| {
                symlink_metadata(as_path(root)).is_err_and(|error| {
                    matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::NotADirectory
                    )
                })
            })
            .map(|(project, root)| (project.as_c_str(), root.as_c_str()))
    }
}

fn as_path(path: &CStr) -> &Path {
    Path::new(OsStr::from_bytes(path.to_bytes()))
}

/// Read the whole file, or nothing if it is not a small regular file or
/// changes during the read.
pub(crate) fn read_stable(path: &CStr) -> Option<Vec<u8>> {
    let path = as_path(path);
    let state = || {
        let status = symlink_metadata(path).ok()?;
        (status.is_file() && status.len() < FILE_CAP)
            .then(|| (status.len(), status.mtime(), status.mtime_nsec()))
    };
    let before = state()?;
    let mut content = Vec::new();
    File::open(path)
        .ok()?
        .take(FILE_CAP)
        .read_to_end(&mut content)
        .ok()?;
    (content.len() as u64 == before.0 && state()? == before).then_some(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(content: &str) -> Option<Vec<(String, String)>> {
        Snapshot::parse(content.as_bytes()).map(|snapshot| {
            assert_eq!(snapshot.entries.len(), snapshot.names.len());
            snapshot
                .entries
                .iter()
                .map(|entry| {
                    // SAFETY: The snapshot owns both strings.
                    let text = |value| unsafe {
                        CStr::from_ptr(value).to_str().unwrap().to_owned()
                    };
                    (text(entry.project), text(entry.root))
                })
                .collect()
        })
    }

    #[test]
    fn accepts_exact_entries_in_order() {
        assert_eq!(parsed(" [ ] \n"), Some(vec![]));
        assert_eq!(
            parsed(
                r#"[{"root":"/a","project":"\u0061"},
                    {"project":"","root":"é"}]"#
            ),
            Some(vec![
                ("a".to_owned(), "/a".to_owned()),
                (String::new(), "é".to_owned()),
            ])
        );
        let full = vec![r#"{"project":"p","root":"/r"}"#; LIMIT];
        assert_eq!(
            parsed(&format!("[{}]", full.join(","))).unwrap().len(),
            LIMIT
        );
    }

    #[test]
    fn rejects_every_other_shape() {
        let over = vec![r#"{"project":"p","root":"/r"}"#; LIMIT + 1];
        for content in [
            "",
            "{}",
            "null",
            "[1]",
            "[[\"p\",\"/r\"]]",
            r#"[{"project":"p"}]"#,
            r#"[{"project":"p","root":null}]"#,
            r#"[{"project":"p","root":"/r","more":1}]"#,
            r#"[{"project":"p","root":"/r","root":"/r"}]"#,
            r#"[{"project":"p\u0000","root":"/r"}]"#,
            r#"[{"project":"p","root":"/r"}] x"#,
            r#"[{"project":"p","root":"/r"},]"#,
            &format!("[{}]", over.join(",")),
            &"[".repeat(60_000),
        ] {
            assert!(parsed(content).is_none(), "{content:.80}");
        }
        assert!(
            Snapshot::parse(b"[{\"project\":\"\xff\",\"root\":\"\"}]").is_none()
        );
    }

    #[test]
    fn reads_only_small_regular_files() {
        let name = format!("mori-named-watch-{}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        std::fs::create_dir(&directory).unwrap();
        let path = |name: &str| {
            CString::new(directory.join(name).as_os_str().as_bytes()).unwrap()
        };
        let cap = usize::try_from(FILE_CAP).unwrap();
        std::fs::write(directory.join("fits"), vec![b' '; cap - 1]).unwrap();
        std::fs::write(directory.join("large"), vec![b' '; cap]).unwrap();
        std::os::unix::fs::symlink("fits", directory.join("link")).unwrap();

        let fits = read_stable(&path("fits")).map(|content| content.len());
        let refused = ["large", "link", "absent", "."]
            .map(|name| read_stable(&path(name)).is_some());

        let list = format!(
            r#"[{{"project":"here","root":{0:?}}},
                {{"project":"gone","root":"{1}/absent"}},
                {{"project":"file","root":"{1}/fits/below"}}]"#,
            directory,
            directory.display(),
        );
        let snapshot = Snapshot::parse(list.as_bytes()).unwrap();
        let missing: Vec<_> =
            snapshot.missing().map(|(project, _)| project).collect();
        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(fits, Some(cap - 1));
        assert_eq!(refused, [false; 4]);
        assert_eq!(missing, [c"gone", c"file"]);
    }
}
