//! Compute change coupling and per-file timestamps from the bounded Git log.

use crate::ffi_output;
use crate::git_diff::is_trackable_file;
use crate::native_graph_buffer::{
    Node, cbm_gbuf_find_by_qn, cbm_gbuf_insert_edge, cbm_gbuf_upsert_node,
};
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_foreach, cbm_ht_free, cbm_ht_get,
    cbm_ht_set,
};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_longlong, c_void};
use std::{ptr, slice};

const PATH_SIZE: usize = 512;
const MAX_FILES_PER_COMMIT: usize = 20;
const MAX_COUPLINGS: usize = 8192;
const MAX_FILE_TEMPORAL: usize = 16384;

#[repr(C)]
#[derive(Clone, Copy)]
struct Coupling {
    file_a: [u8; PATH_SIZE],
    file_b: [u8; PATH_SIZE],
    co_change_count: c_int,
    coupling_score: f64,
    last_co_change: c_longlong,
}

#[repr(C)]
struct CommitFiles {
    files: *const *const c_char,
    count: c_int,
    timestamp: c_longlong,
}

#[derive(Default)]
struct Commit {
    files: Vec<CString>,
    timestamp: c_longlong,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FileTemporal {
    path: [u8; PATH_SIZE],
    change_count: c_int,
    last_modified: c_longlong,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HistoryResult {
    couplings: *mut Coupling,
    count: c_int,
    commit_count: c_int,
    file_temporal: *mut FileTemporal,
    file_temporal_count: c_int,
}

unsafe extern "C" {
    fn cbm_validate_shell_path_arg(path: *const c_char) -> bool;
    fn cbm_popen_git(command: *const c_char) -> *mut libc::FILE;
    fn cbm_pclose(stream: *mut libc::FILE) -> c_int;
    fn cbm_pipeline_fqn_compute(
        project: *const c_char,
        path: *const c_char,
        name: *const c_char,
    ) -> *mut c_char;
    fn cbm_json_escape(
        out: *mut c_char,
        size: c_int,
        text: *const c_char,
    ) -> c_int;
}

fn read_commits(repo: &CStr) -> Vec<Commit> {
    const LINE_SIZE: usize = 1024;
    #[cfg(windows)]
    const NULL_DEVICE: &[u8] = b"NUL";
    #[cfg(not(windows))]
    const NULL_DEVICE: &[u8] = b"/dev/null";

    if !unsafe { cbm_validate_shell_path_arg(ffi_output::c_str(repo)) } {
        return Vec::new();
    }
    let mut command = b"git -C \"".to_vec();
    command.extend_from_slice(repo.to_bytes());
    command.extend_from_slice(
        b"\" log --name-only --pretty=format:COMMIT:%H:%ct --since=\"1 year ago\" --max-count=10000 2>",
    );
    command.extend_from_slice(NULL_DEVICE);
    command.truncate(LINE_SIZE - 1);
    let command =
        CString::new(command).expect("Git command has no embedded NUL");
    let stream = unsafe { cbm_popen_git(ffi_output::c_str(&command)) };
    if stream.is_null() {
        return Vec::new();
    }

    let mut commits = Vec::new();
    let mut current = Commit::default();
    let mut buffer = [0; LINE_SIZE];
    while !unsafe {
        libc::fgets(buffer.as_mut_ptr(), LINE_SIZE as c_int, stream)
    }
    .is_null()
    {
        let mut line = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_bytes();
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line = &line[..line.len() - 1];
        }
        if let Some(header) = line.strip_prefix(b"COMMIT:") {
            if !current.files.is_empty() {
                commits.push(std::mem::take(&mut current));
            }
            if let Some(colon) = header.iter().position(|&byte| byte == b':') {
                let timestamp = CString::new(&header[colon + 1..])
                    .expect("Git log row has no NUL");
                current.timestamp = unsafe {
                    libc::strtoll(
                        ffi_output::c_str(&timestamp),
                        ptr::null_mut(),
                        10,
                    )
                };
            }
        } else if !line.is_empty() && is_trackable_file(line) {
            current
                .files
                .push(CString::new(line).expect("Git log row has no NUL"));
        }
    }
    if !current.files.is_empty() {
        commits.push(current);
    }
    // A failed Git command can still have emitted useful stdout.
    unsafe { cbm_pclose(stream) };
    commits
}

fn path_field(bytes: &[u8]) -> [u8; PATH_SIZE] {
    let len = bytes.len().min(PATH_SIZE - 1);
    let mut field = [0; PATH_SIZE];
    field[..len].copy_from_slice(&bytes[..len]);
    field
}

// Verstable bucket order determines which couplings survive the output cap.
// Reclaim the keys and counters only after the C table is destroyed.
struct PairCounts {
    table: *mut HashTable,
    entries: Vec<(*mut c_char, *mut PairCount)>,
}

struct PairCount {
    changes: c_int,
    timestamp: c_longlong,
}

impl PairCounts {
    fn new() -> Self {
        Self {
            table: unsafe { cbm_ht_create(2048) },
            entries: Vec::new(),
        }
    }

    fn add(&mut self, a: &CStr, b: &CStr, timestamp: c_longlong) {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let mut key =
            Vec::with_capacity(a.to_bytes().len() + b.to_bytes().len() + 2);
        key.extend_from_slice(a.to_bytes());
        key.push(1);
        key.extend_from_slice(b.to_bytes());
        let key = CString::new(key).expect("pair key has no embedded NUL");
        let count = unsafe { cbm_ht_get(self.table, ffi_output::c_str(&key)) }
            .cast::<PairCount>();
        if let Some(count) = unsafe { count.as_mut() } {
            count.changes += 1;
            count.timestamp = count.timestamp.max(timestamp);
        } else {
            let key_len = key.as_bytes_with_nul().len();
            let key = key.into_raw();
            let count = Box::into_raw(Box::new(PairCount {
                changes: 1,
                timestamp,
            }));
            self.entries.push((key, count));
            unsafe {
                ffi_output::written(key, key_len);
                cbm_ht_set(self.table, key, count.cast());
            }
        }
    }
}

impl Drop for PairCounts {
    fn drop(&mut self) {
        unsafe {
            cbm_ht_free(self.table);
            for &(key, count) in &self.entries {
                drop(CString::from_raw(key));
                drop(Box::from_raw(count));
            }
        }
    }
}

struct CollectCouplings<'a> {
    totals: &'a HashMap<&'a [u8], c_int>,
    out: Vec<Coupling>,
    limit: usize,
}

unsafe extern "C" fn collect_pair(
    key: *const c_char,
    count: *mut c_void,
    ctx: *mut c_void,
) {
    let ctx = unsafe { &mut *ctx.cast::<CollectCouplings<'_>>() };
    let count = unsafe { &*count.cast::<PairCount>() };
    if count.changes < 3 || ctx.out.len() >= ctx.limit {
        return;
    }
    let key = unsafe { CStr::from_ptr(key) }.to_bytes();
    let Some(sep) = key.iter().position(|&byte| byte == 1) else {
        return;
    };
    if sep >= PATH_SIZE {
        return;
    }
    let (a, b) = (&key[..sep], &key[sep + 1..]);
    let (Some(&total_a), Some(&total_b)) =
        (ctx.totals.get(a), ctx.totals.get(b))
    else {
        return;
    };
    let score = f64::from(count.changes) / f64::from(total_a.min(total_b));
    if score >= 0.3 {
        ctx.out.push(Coupling {
            file_a: path_field(a),
            file_b: path_field(b),
            co_change_count: count.changes,
            coupling_score: score,
            last_co_change: count.timestamp,
        });
    }
}

fn count_couplings<'a, Files>(
    commits: impl Iterator<Item = (Files, c_longlong)>,
    limit: usize,
) -> Vec<Coupling>
where
    Files: Iterator<Item = &'a CStr> + Clone,
{
    let mut totals = HashMap::new();
    let mut pairs = PairCounts::new();
    for (files, timestamp) in commits {
        for (index, a) in files.clone().enumerate() {
            *totals.entry(a.to_bytes()).or_insert(0) += 1;
            for b in files.clone().skip(index + 1) {
                pairs.add(a, b, timestamp);
            }
        }
    }
    let mut ctx = CollectCouplings {
        totals: &totals,
        out: Vec::new(),
        limit,
    };
    unsafe {
        cbm_ht_foreach(pairs.table, collect_pair, ptr::from_mut(&mut ctx).cast())
    };
    ctx.out
}

fn file_temporal(commits: &[Commit]) -> Vec<FileTemporal> {
    let mut indices = HashMap::<&CStr, usize>::new();
    let mut rows: Vec<FileTemporal> = Vec::new();
    for commit in commits
        .iter()
        .filter(|commit| commit.files.len() <= MAX_FILES_PER_COMMIT)
    {
        for file in &commit.files {
            if let Some(&index) = indices.get(file.as_c_str()) {
                let row = &mut rows[index];
                row.change_count += 1;
                row.last_modified = row.last_modified.max(commit.timestamp);
            } else if rows.len() < MAX_FILE_TEMPORAL {
                indices.insert(file, rows.len());
                rows.push(FileTemporal {
                    path: path_field(file.to_bytes()),
                    change_count: 1,
                    last_modified: commit.timestamp,
                });
            }
        }
    }
    rows
}

// C releases these arrays with free(), including empty arrays for a parsed history.
fn c_rows<T: Copy>(rows: &[T]) -> *mut T {
    unsafe {
        let out = libc::malloc(std::mem::size_of_val(rows).max(1)).cast::<T>();
        if !out.is_null() && !rows.is_empty() {
            ptr::copy_nonoverlapping(rows.as_ptr(), out, rows.len());
            ffi_output::written(out, rows.len());
        }
        out
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_compute_change_coupling(
    commits: *const CommitFiles,
    commit_count: c_int,
    out: *mut Coupling,
    max_out: c_int,
) -> c_int {
    if commit_count <= 0 || max_out <= 0 {
        return 0;
    }
    let commits =
        unsafe { slice::from_raw_parts(commits, commit_count as usize) };
    let rows = count_couplings(
        commits
            .iter()
            .filter(|commit| {
                (1..=MAX_FILES_PER_COMMIT as c_int).contains(&commit.count)
            })
            .map(|commit| {
                let files = unsafe {
                    slice::from_raw_parts(commit.files, commit.count as usize)
                };
                (
                    files.iter().map(|&file| unsafe { CStr::from_ptr(file) }),
                    commit.timestamp,
                )
            }),
        max_out as usize,
    );
    if !rows.is_empty() {
        unsafe {
            ptr::copy_nonoverlapping(rows.as_ptr(), out, rows.len());
            ffi_output::written(out, rows.len());
        }
    }
    rows.len() as c_int
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_pipeline_githistory_compute(
    repo: *const c_char,
    out: *mut HistoryResult,
) -> c_int {
    let mut result = HistoryResult {
        couplings: ptr::null_mut(),
        count: 0,
        commit_count: 0,
        file_temporal: ptr::null_mut(),
        file_temporal_count: 0,
    };
    if !repo.is_null() {
        let commits = read_commits(unsafe { CStr::from_ptr(repo) });
        if !commits.is_empty() {
            result.commit_count = commits.len() as c_int;
            let rows = count_couplings(
                commits
                    .iter()
                    .filter(|commit| commit.files.len() <= MAX_FILES_PER_COMMIT)
                    .map(|commit| {
                        (
                            commit.files.iter().map(CString::as_c_str),
                            commit.timestamp,
                        )
                    }),
                MAX_COUPLINGS,
            );
            result.couplings = c_rows(&rows);
            if !result.couplings.is_null() {
                result.count = rows.len() as c_int;
            }
            let rows = file_temporal(&commits);
            result.file_temporal = c_rows(&rows);
            if !result.file_temporal.is_null() {
                result.file_temporal_count = rows.len() as c_int;
            }
        }
    }
    unsafe { ffi_output::write(out, result) };
    0
}

unsafe fn find_file(
    graph: *mut c_void,
    project: *const c_char,
    path: &[u8],
) -> *const Node {
    ffi_output::bytes(path);
    unsafe {
        let qn = cbm_pipeline_fqn_compute(
            project,
            path.as_ptr().cast(),
            c"__file__".as_ptr(),
        );
        let node = cbm_gbuf_find_by_qn(graph, qn);
        libc::free(qn.cast());
        node
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_pipeline_githistory_apply(
    graph: *mut c_void,
    project: *const c_char,
    result: *const HistoryResult,
) -> c_int {
    let result = unsafe { &*result };
    let mut edge_count = 0;
    for index in 0..result.count as isize {
        unsafe {
            let coupling = &*result.couplings.offset(index);
            let a = find_file(graph, project, &coupling.file_a);
            let b = find_file(graph, project, &coupling.file_b);
            if a.is_null() || b.is_null() || (*a).id == (*b).id {
                continue;
            }
            let mut props = [0; 128];
            libc::snprintf(
                props.as_mut_ptr(),
                props.len(),
                c"{\"co_changes\":%d,\"coupling_score\":%.2f,\"last_co_change\":%lld}".as_ptr(),
                coupling.co_change_count, coupling.coupling_score, coupling.last_co_change,
            );
            ffi_output::written(props.as_ptr(), props.len());
            cbm_gbuf_insert_edge(
                graph,
                (*a).id,
                (*b).id,
                c"FILE_CHANGES_WITH".as_ptr(),
                props.as_ptr(),
            );
            edge_count += 1;
        }
    }
    for index in 0..result.file_temporal_count as isize {
        unsafe {
            let row = &*result.file_temporal.offset(index);
            let node = find_file(graph, project, &row.path);
            if node.is_null() {
                continue;
            }
            let path = CStr::from_ptr(row.path.as_ptr().cast()).to_bytes();
            let base_start = path
                .iter()
                .rposition(|&byte| byte == b'/')
                .map_or(0, |slash| slash + 1);
            let extension = path[base_start..]
                .iter()
                .rposition(|&byte| byte == b'.')
                .map_or(c"".as_ptr(), |dot| {
                    row.path.as_ptr().add(base_start + dot).cast()
                });
            let mut escaped = [0; 64];
            cbm_json_escape(
                escaped.as_mut_ptr(),
                escaped.len() as c_int,
                extension,
            );
            let mut props = [0; 256];
            libc::snprintf(
                props.as_mut_ptr(),
                props.len(),
                c"{\"extension\":\"%s\",\"last_modified\":%lld,\"change_count\":%d}".as_ptr(),
                escaped.as_ptr(), row.last_modified, row.change_count,
            );
            ffi_output::written(props.as_ptr(), props.len());
            cbm_gbuf_upsert_node(
                graph,
                (*node).label,
                (*node).name,
                (*node).qualified_name,
                (*node).file_path,
                (*node).start_line,
                (*node).end_line,
                props.as_ptr(),
            );
        }
    }
    edge_count
}
