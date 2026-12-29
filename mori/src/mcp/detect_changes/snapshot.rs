//! The fingerprint of everything that an answer depends on.

use std::ffi::{CStr, CString};

use sha2::{Digest, Sha256};

use super::Graph;
use super::git::Revisions;
use super::native::{self, File, Metadata};
use crate::request::Request;

const READ_BUFFER: usize = 64 * 1024;

pub(super) struct Snapshot {
    /// The first 128 bits, in hexadecimal digits.
    pub(super) id: String,
    /// False when the content of a changed file is unknown. Such a snapshot
    /// does not identify the state, so it cannot be part of a cursor.
    pub(super) complete: bool,
}

struct Fields(Sha256);

impl Fields {
    fn add(&mut self, field: impl AsRef<[u8]>) {
        let field = field.as_ref();
        self.0.update(format!("{}:", field.len()));
        self.0.update(field);
        self.0.update(b"|");
    }

    fn finish(self) -> String {
        let digest = self.0.finalize();
        digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// False when the content could not be read.
    fn add_file(
        &mut self,
        request: &Request<'_>,
        root: &CStr,
        path: &CStr,
        buffer: &mut [u8],
    ) -> bool {
        self.add(path.to_bytes());
        let path = [root.to_bytes(), b"/", path.to_bytes()].concat();
        let path = CString::new(path).expect("C strings have no NUL");
        let info = match native::metadata(&path) {
            Metadata::Known(info) => info,
            Metadata::Absent => {
                self.add("absent");
                return true;
            }
            Metadata::Unavailable => {
                self.add("metadata_unavailable");
                return false;
            }
        };
        self.add(format!(
            "r{}:d{}:l{}:s{}:m{}",
            u8::from(info.is_regular),
            u8::from(info.is_directory),
            u8::from(info.is_symlink),
            info.size,
            info.mtime_ns,
        ));
        if info.is_regular {
            let Some(mut file) = native::may_read(request, &path)
                .then(|| File::open(&path))
                .flatten()
            else {
                self.add("open_error");
                return false;
            };
            loop {
                let count = file.read(buffer);
                if count == 0 {
                    break;
                }
                self.0.update(&buffer[..count]);
            }
            let failed = file.failed();
            self.add(if failed {
                "read_error"
            } else {
                "read_complete"
            });
            return !failed;
        }
        if info.is_symlink {
            // The metadata describes the link and not where it points to.
            self.add("link_identity_unavailable");
            return false;
        }
        true
    }
}

pub(super) struct State<'a> {
    pub(super) root: &'a CStr,
    pub(super) revisions: &'a Revisions,
    pub(super) merge_base: &'a CStr,
    pub(super) generation: &'a CStr,
    pub(super) files: &'a [CString],
    pub(super) graph: &'a Graph,
    /// The answer lists its seeds.
    pub(super) seeds: bool,
}

impl Snapshot {
    pub(super) fn take(request: &Request<'_>, state: &State<'_>) -> Self {
        let mut fields = Fields(Sha256::new());
        fields.add("detect_changes_snapshot_v1");
        fields.add(state.revisions.head.to_bytes());
        fields.add(state.revisions.base.to_bytes());
        fields.add(state.merge_base.to_bytes());
        fields.add(state.generation.to_bytes());
        let mut complete = true;
        let mut buffer = vec![0; READ_BUFFER];
        for file in state.files {
            complete &= fields.add_file(request, state.root, file, &mut buffer);
        }
        for row in state.graph.impacted() {
            fields.add(row.node.qualified_name().to_bytes());
            fields.add(row.node.label().to_bytes());
            fields.add(row.node.file_path().to_bytes());
            fields.add(format!("{}:{}", row.hop, row.node.id));
        }
        for (name, count) in &state.graph.modules.rows {
            fields.add(name.to_bytes());
            fields.add(count.to_string());
        }
        fields.add(state.graph.modules.overflow.to_string());
        let mut id = fields.finish();
        if state.seeds {
            let mut fields = Fields(Sha256::new());
            fields.add(&id);
            for seed in &state.graph.seeds {
                fields.add(seed.qn.to_bytes());
                fields.add(seed.label.to_bytes());
                fields.add(seed.file.to_bytes());
                fields.add(seed.reason().to_bytes());
                fields.add(format!("{}:{}", seed.start, seed.end));
            }
            id = fields.finish();
        }
        Self { id, complete }
    }
}
