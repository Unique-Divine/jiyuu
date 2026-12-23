//! Dashboard metrics from the stored graph, and the churn and authorship
//! views from one bounded `git log` pass. Nothing here costs indexing time.
//!
//! History: one snapshot per `indexed_at` goes to a sidecar JSONL in the
//! cache directory, so the dashboard shows trends across reindexes.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_longlong, c_void};
use std::fs::{self, File};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::Connection;
use serde::Serialize;

use crate::ffi_output;
use crate::hooks::node::Node;
use crate::native_hash_table::{
    cbm_ht_create, cbm_ht_foreach, cbm_ht_free, cbm_ht_set,
};
use crate::ui_atlas::{
    OtherText, Store, Text, c_bytes, column, int, json, reply_to_c, sql_text,
};
use crate::ui_handler::{cache_path, valid_project};

const TOP: usize = 10;
const HISTORY_LINES: usize = 60;
/// Churn times complexity only ranks files at least this complex.
const RISKY_COMPLEXITY: i64 = 10;
/// Inclusive upper bounds. The last bucket of each histogram is open.
const COMPLEXITY_BUCKETS: [i64; 5] = [1, 5, 10, 20, 50];
const LINE_BUCKETS: [i64; 4] = [10, 30, 60, 120];
const RECENT_COMMITS: usize = 3;
const PEOPLE: usize = 8;
const SYMBOL_COMMITS: usize = 12;
const MAX_LINE: i64 = 10_000_000;
/// `fgets` buffers hold one byte less than their size.
const GIT_LINE: usize = 1024;
const SIDECAR_LINE: usize = 2047;
/// Shell commands are built in a buffer of 2048 bytes.
const MAX_COMMAND: usize = 2047;

unsafe extern "C" {
    fn cbm_validate_shell_path_arg(path: *const c_char) -> bool;
    fn cbm_popen_git(command: *const c_char) -> *mut libc::FILE;
    fn cbm_pclose(stream: *mut libc::FILE) -> c_int;
    fn cbm_workspace_cache_dir() -> *const c_char;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One index generation of a project. Both caches below hold one of them.
#[derive(Clone, PartialEq)]
struct Generation {
    project: Vec<u8>,
    stamp: Text,
}

static METRICS: Mutex<Option<(Generation, OtherText)>> = Mutex::new(None);
static HISTORY: Mutex<Option<(Generation, Churn)>> = Mutex::new(None);

fn generation(store: Store, project: &[u8]) -> (Generation, Vec<u8>) {
    let (mut stamp, mut root) = (Text::default(), Vec::new());
    if let Some(db) = store.db() {
        let _ = db.query_row(
            "SELECT indexed_at, root_path FROM projects WHERE name=?1",
            [sql_text(project)],
            |row| {
                stamp = Text::cut(column(row, 0).unwrap_or_default(), 127);
                root = Text::cut(column(row, 1).unwrap_or_default(), 1023).0;
                Ok(())
            },
        );
    }
    let project = project.to_vec();
    (Generation { project, stamp }, root)
}

#[derive(Serialize)]
struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    qn: Option<Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<Text>,
    value: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    commits: Option<i64>,
}

/// Insert before the first smaller value, so the first of two equals wins.
fn insert_ranked<T>(
    list: &mut Vec<T>,
    max: usize,
    rank: impl Fn(&T) -> i64,
    value: i64,
    item: impl FnOnce() -> T,
) {
    let at = list.partition_point(|other| rank(other) >= value);
    if at < max {
        list.truncate(max - 1);
        list.insert(at, item());
    }
}

/// The largest values of one metric.
#[derive(Default, Serialize)]
#[serde(transparent)]
struct Top(Vec<Entry>);

impl Top {
    fn offer(&mut self, value: i64, entry: impl FnOnce() -> Entry) {
        insert_ranked(&mut self.0, TOP, |entry| entry.value, value, entry);
    }

    fn offer_file(&mut self, file: &[u8], value: i64, commits: Option<i64>) {
        self.offer(value, || Entry {
            qn: None,
            name: None,
            file: Some(Text(file.to_vec())),
            value,
            commits,
        });
    }
}

struct Commit {
    hash: Text,
    time: i64,
    author: usize,
    subject: Text,
}

struct FileChurn {
    path: Vec<u8>,
    commits: i64,
    /// Newest first.
    recent: Vec<usize>,
    /// Author index and commits, in the order the log first names them.
    authors: Vec<(usize, i64)>,
}

#[derive(Default)]
struct Churn {
    commits: Vec<Commit>,
    authors: Vec<Text>,
    files: Vec<FileChurn>,
    by_path: HashMap<Vec<u8>, usize>,
}

struct LogLine<'a> {
    hash: &'a [u8],
    time: i64,
    author: &'a [u8],
    subject: Option<&'a [u8]>,
}

/// Read `COMMIT:<hash>:<epoch>:<author>:<subject>`. An author with a colon
/// spills into the subject.
fn log_line(line: &[u8]) -> Option<LogLine<'_>> {
    let mut fields = line.splitn(4, |&byte| byte == b':');
    Some(LogLine {
        hash: fields.next()?,
        time: std::str::from_utf8(fields.next()?)
            .ok()?
            .parse()
            .unwrap_or(0),
        author: fields.next()?,
        subject: fields.next(),
    })
}

fn shell_safe(path: &[u8]) -> bool {
    CString::new(path).is_ok_and(|path| {
        // SAFETY: the validator reads a NUL-terminated string.
        unsafe { cbm_validate_shell_path_arg(ffi_output::c_str(&path)) }
    })
}

/// Run `git -C <root> <rest>` and pass on each line of its output without
/// the line end. Longer lines come in pieces. Returns the wait status, or
/// `None` when git did not start. The caller checked `root` and `rest` for
/// shell metacharacters.
fn git_lines(
    root: &[u8],
    rest: &[u8],
    mut line: impl FnMut(&[u8]),
) -> Option<c_int> {
    #[cfg(windows)]
    const NULL_DEVICE: &[u8] = b"NUL";
    #[cfg(not(windows))]
    const NULL_DEVICE: &[u8] = b"/dev/null";

    let mut command =
        [b"git -C \"", root, b"\" ", rest, b" 2>", NULL_DEVICE].concat();
    command.truncate(MAX_COMMAND);
    let command = CString::new(command).ok()?;
    // SAFETY: the opener copies the command.
    let stream = unsafe { cbm_popen_git(ffi_output::c_str(&command)) };
    if stream.is_null() {
        return None;
    }
    let mut buffer = [0; GIT_LINE];
    // SAFETY: fgets terminates what it writes to the live buffer.
    while !unsafe { libc::fgets(buffer.as_mut_ptr(), GIT_LINE as c_int, stream) }
        .is_null()
    {
        // SAFETY: as above.
        let mut text = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_bytes();
        while let [head @ .., b'\n' | b'\r'] = text {
            text = head;
        }
        line(text);
    }
    // SAFETY: this closes the stream once.
    Some(unsafe { cbm_pclose(stream) })
}

impl Churn {
    fn scan(root: &[u8]) -> Self {
        let mut churn = Self::default();
        if root.is_empty() || !shell_safe(root) {
            return churn;
        }
        let mut authors = HashMap::new();
        let mut current = None;
        git_lines(
            root,
            b"log --name-only --pretty=format:COMMIT:%h:%ct:%an:%s \
              --since=\"1 year ago\" --max-count=10000",
            |line| {
                if let Some(header) = line.strip_prefix(b"COMMIT:") {
                    current = log_line(header).map(|commit| {
                        churn.commit(&commit, &mut authors);
                        churn.commits.len() - 1
                    });
                } else if !line.is_empty() {
                    churn.touch(line, current);
                }
            },
        );
        churn
    }

    fn commit(
        &mut self,
        commit: &LogLine<'_>,
        authors: &mut HashMap<Vec<u8>, usize>,
    ) {
        let name = Text::cut(commit.author, 63);
        let author = *authors.entry(name.0.clone()).or_insert_with(|| {
            self.authors.push(name);
            self.authors.len() - 1
        });
        self.commits.push(Commit {
            hash: Text::cut(commit.hash, 15),
            time: commit.time,
            author,
            subject: Text::cut(commit.subject.unwrap_or_default(), 159),
        });
    }

    fn touch(&mut self, path: &[u8], commit: Option<usize>) {
        let index = match self.by_path.get(path) {
            Some(&index) => index,
            None => {
                self.by_path.insert(path.to_vec(), self.files.len());
                self.files.push(FileChurn {
                    path: path.to_vec(),
                    commits: 0,
                    recent: Vec::new(),
                    authors: Vec::new(),
                });
                self.files.len() - 1
            }
        };
        let file = &mut self.files[index];
        file.commits += 1;
        let Some(commit) = commit else { return };
        if file.recent.len() < RECENT_COMMITS {
            file.recent.push(commit);
        }
        let author = self.commits[commit].author;
        match file.authors.iter_mut().find(|(other, _)| *other == author) {
            Some((_, commits)) => *commits += 1,
            None => file.authors.push((author, 1)),
        }
    }

    fn file(&self, path: &[u8]) -> Option<&FileChurn> {
        self.by_path.get(path).map(|&index| &self.files[index])
    }

    /// A file's authors in the bucket order of the C hash table, which
    /// decides the order of people with equal commits.
    fn table_order(&self, file: &FileChurn) -> Vec<(usize, i64)> {
        unsafe extern "C" fn visit(
            _: *const c_char,
            value: *mut c_void,
            order: *mut c_void,
        ) {
            // SAFETY: table_order passes its own Vec.
            unsafe { &mut *order.cast::<Vec<usize>>() }.push(value.addr() - 1);
        }

        let names: Vec<_> = file
            .authors
            .iter()
            .map(|&(author, _)| {
                CString::new(&*self.authors[author].0).expect("from a C string")
            })
            .collect();
        let mut order: Vec<usize> = Vec::with_capacity(names.len());
        // SAFETY: the names outlive the table that borrows them.
        unsafe {
            let table = cbm_ht_create(8);
            for (index, name) in names.iter().enumerate() {
                cbm_ht_set(
                    table,
                    ffi_output::c_str(name),
                    std::ptr::without_provenance_mut(index + 1),
                );
            }
            cbm_ht_foreach(table, visit, (&raw mut order).cast());
            cbm_ht_free(table);
        }
        order.into_iter().map(|index| file.authors[index]).collect()
    }
}

#[derive(Default, Serialize)]
struct Totals {
    callables: i64,
    dead: i64,
    tested_symbols: i64,
    similar_edges: i64,
    missed_files: i64,
    exported: i64,
    documented_exported: i64,
    avg_complexity: f64,
    files: i64,
}

#[derive(Default, Serialize)]
struct Certainty {
    calls: i64,
    call_reference: i64,
    usage: i64,
}

#[derive(Default, Serialize)]
struct Metrics {
    generated_from: Text,
    totals: Totals,
    certainty: Certainty,
    complexity_hist: [i64; 6],
    lines_hist: [i64; 5],
    top_complex: Top,
    top_cognitive: Top,
    top_long: Top,
    top_churn: Top,
    top_churn_complex: Top,
    churn_available: bool,
    churn_total_commits: i64,
    churn_total_files: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    history: Option<Vec<Node>>,
}

/// The first column of the one row, and 0 when the query fails.
fn count(db: &Connection, sql: &str, project: &[u8]) -> i64 {
    db.query_row(sql, [sql_text(project)], |row| Ok(int(row, 0)))
        .unwrap_or(0)
}

impl Metrics {
    /// Fill the per-callable numbers. Returns each file's highest complexity.
    /// A row that cannot be read ends the scan and keeps what came before.
    fn scan_callables(
        &mut self,
        db: &Connection,
        project: &[u8],
    ) -> rusqlite::Result<HashMap<Vec<u8>, i64>> {
        let mut statement = db.prepare(
            "SELECT name, qualified_name, file_path, \
             CAST(json_extract(properties,'$.complexity') AS INTEGER), \
             CAST(json_extract(properties,'$.cognitive') AS INTEGER), \
             CAST(json_extract(properties,'$.lines') AS INTEGER), \
             json_extract(properties,'$.docstring') IS NOT NULL, \
             CAST(json_extract(properties,'$.is_exported') AS INTEGER) \
             FROM nodes WHERE project=?1 AND label IN ('Function','Method')",
        )?;
        let mut rows = statement.query([sql_text(project)])?;
        let mut files: HashMap<Vec<u8>, i64> = HashMap::new();
        let mut complexity_sum = 0;
        while let Ok(Some(row)) = rows.next() {
            let (complexity, cognitive, lines) =
                (int(row, 3), int(row, 4), int(row, 5));
            self.totals.callables += 1;
            complexity_sum += complexity;
            self.complexity_hist
                [COMPLEXITY_BUCKETS.partition_point(|&max| complexity > max)] +=
                1;
            self.lines_hist[LINE_BUCKETS.partition_point(|&max| lines > max)] +=
                1;
            if int(row, 7) as i32 != 0 {
                self.totals.exported += 1;
                self.totals.documented_exported += int(row, 6);
            }
            for (top, value) in [
                (&mut self.top_complex, complexity),
                (&mut self.top_cognitive, cognitive),
                (&mut self.top_long, lines),
            ] {
                if value > 1 {
                    let text = |index| {
                        column(row, index).map(|text| Text(text.to_vec()))
                    };
                    top.offer(value, || Entry {
                        qn: text(1),
                        name: text(0),
                        file: text(2),
                        value,
                        commits: None,
                    });
                }
            }
            if let Some(file) = column(row, 2).filter(|file| !file.is_empty()) {
                match files.get_mut(file) {
                    Some(highest) => *highest = complexity.max(*highest),
                    None => {
                        files.insert(file.to_vec(), complexity.max(0));
                    }
                }
            }
        }
        if self.totals.callables > 0 {
            self.totals.avg_complexity =
                complexity_sum as f64 / self.totals.callables as f64;
        }
        Ok(files)
    }

    fn scan_edges(
        &mut self,
        db: &Connection,
        project: &[u8],
    ) -> rusqlite::Result<()> {
        let mut statement = db.prepare(
            "SELECT type, COUNT(*) FROM edges WHERE project=?1 AND type IN \
             ('CALLS','CALL_REFERENCE','USAGE') GROUP BY type",
        )?;
        let mut rows = statement.query([sql_text(project)])?;
        while let Some(row) = rows.next()? {
            *match column(row, 0) {
                Some(b"CALLS") => &mut self.certainty.calls,
                Some(b"CALL_REFERENCE") => &mut self.certainty.call_reference,
                _ => &mut self.certainty.usage,
            } = int(row, 1);
        }
        Ok(())
    }

    fn sidecar_line(&self) -> Vec<u8> {
        let Certainty {
            calls,
            call_reference,
            usage,
        } = self.certainty;
        let edges = calls + call_reference + usage;
        let share = if edges > 0 {
            usage as f64 / edges as f64
        } else {
            0.0
        };
        let totals = &self.totals;
        [
            b"{\"indexed_at\":\"",
            &*self.generated_from.0,
            format!(
                "\",\"callables\":{},\"dead\":{},\"avg_complexity\":{:.2},\
                 \"tested\":{},\"usage_share\":{share:.4}}}\n",
                totals.callables,
                totals.dead,
                totals.avg_complexity,
                totals.tested_symbols
            )
            .as_bytes(),
        ]
        .concat()
    }
}

/// Print a stored real the way yyjson prints the value it read.
fn shortest_reals(node: &mut Node) {
    match node {
        Node::Real(text) => {
            if let Ok(shortest) = text
                .parse::<f64>()
                .map_err(|_| ())
                .and_then(|value| serde_json::to_string(&value).map_err(|_| ()))
            {
                *text = shortest;
            }
        }
        Node::Array(items) => items.iter_mut().for_each(shortest_reals),
        Node::Object(members) => members
            .iter_mut()
            .for_each(|(_, value)| shortest_reals(value)),
        _ => {}
    }
}

/// The last snapshots of a sidecar, and whether one names `stamp`.
fn read_sidecar(text: &[u8], stamp: &[u8]) -> (Vec<Node>, bool) {
    let lines: Vec<_> = text
        .split_inclusive(|&byte| byte == b'\n')
        .flat_map(|line| line.chunks(SIDECAR_LINE))
        .collect();
    let seen = !stamp.is_empty()
        && lines
            .iter()
            .any(|line| line.windows(stamp.len()).any(|part| part == stamp));
    let snapshots = lines[lines.len().saturating_sub(HISTORY_LINES)..]
        .iter()
        .filter_map(|line| Node::parse_strict(line))
        .map(|mut node| {
            shortest_reals(&mut node);
            node
        })
        .collect();
    (snapshots, seen)
}

/// Append this index generation to the project's sidecar once. Returns the
/// snapshots that were there before.
fn sidecar_history(project: &[u8], metrics: &Metrics) -> Option<Vec<Node>> {
    let name = CString::new(project).ok()?;
    if !valid_project(&name) {
        return None;
    }
    // SAFETY: a non-null result is a live C string of the workspace module.
    let cache = unsafe { cbm_workspace_cache_dir() };
    let mut path = if cache.is_null() {
        PathBuf::from(".")
    } else {
        // SAFETY: as above.
        cache_path(unsafe { CStr::from_ptr(cache) })?.to_path_buf()
    };
    path.push(format!("atlas-metrics-{}.jsonl", name.to_str().ok()?));

    let stamp = &metrics.generated_from.0;
    let text = fs::read(&path).unwrap_or_default();
    let (snapshots, seen) = read_sidecar(&text, stamp);
    if !seen && !stamp.is_empty() {
        // The dashboard works without its trend, so a failed write is dropped.
        let _ = File::options()
            .append(true)
            .create(true)
            .open(&path)
            .and_then(|mut file| file.write_all(&metrics.sidecar_line()));
    }
    Some(snapshots)
}

fn build(store: Store, key: &Generation, root: &[u8]) -> Option<Vec<u8>> {
    let db = store.db()?;
    let project = &*key.project;
    let mut metrics = Metrics {
        generated_from: key.stamp.clone(),
        ..Metrics::default()
    };
    let file_complexity =
        metrics.scan_callables(&db, project).unwrap_or_default();
    let _ = metrics.scan_edges(&db, project);
    let totals = &mut metrics.totals;
    totals.files = count(
        &db,
        "SELECT COUNT(DISTINCT file_path) FROM nodes WHERE project=?1 AND \
         file_path IS NOT NULL AND file_path != ''",
        project,
    );
    // Candidates only: entry points, tests and exports may run unseen.
    totals.dead = count(
        &db,
        "SELECT COUNT(*) FROM nodes n WHERE n.project=?1 AND \
         n.label IN ('Function','Method') AND \
         COALESCE(json_extract(n.properties,'$.is_entry_point'),0)=0 AND \
         COALESCE(json_extract(n.properties,'$.is_test'),0)=0 AND \
         COALESCE(json_extract(n.properties,'$.is_exported'),0)=0 AND \
         NOT EXISTS (SELECT 1 FROM edges e WHERE e.project=n.project AND \
         e.target_id=n.id AND e.type IN ('CALLS','CALL_REFERENCE','USAGE'))",
        project,
    );
    totals.tested_symbols = count(
        &db,
        "SELECT COUNT(DISTINCT target_id) FROM edges WHERE project=?1 AND \
         type='TESTS'",
        project,
    );
    totals.similar_edges = count(
        &db,
        "SELECT COUNT(*) FROM edges WHERE project=?1 AND type='SIMILAR_TO'",
        project,
    );
    // The indexer keeps files it could not cover in a shadow project.
    totals.missed_files = count(
        &db,
        "SELECT COUNT(*) FROM nodes WHERE project=?1 AND label='File'",
        &[project, b"::missed"].concat(),
    );

    let churn = Churn::scan(root);
    for file in &churn.files {
        metrics.churn_total_commits += file.commits;
        metrics.top_churn.offer_file(&file.path, file.commits, None);
        let complexity = file_complexity.get(&file.path).copied().unwrap_or(0);
        if complexity >= RISKY_COMPLEXITY {
            metrics.top_churn_complex.offer_file(
                &file.path,
                file.commits * complexity,
                Some(file.commits),
            );
        }
    }
    metrics.churn_available = !churn.commits.is_empty();
    metrics.churn_total_files = churn.files.len();
    metrics.history = sidecar_history(project, &metrics);
    *lock(&HISTORY) = Some((key.clone(), churn));
    json(&metrics)
}

pub(super) fn metrics_json(store: Store, project: &[u8]) -> Option<Vec<u8>> {
    let (key, root) = generation(store, project);
    if let Some((cached, json)) = &*lock(&METRICS)
        && *cached == key
    {
        return Some(json.bytes().to_vec());
    }
    let json = build(store, &key, &root)?;
    *lock(&METRICS) = OtherText::new(&json).map(|json| (key, json));
    Some(json)
}

/// Run `read` on the churn of this index generation, scanning git first when
/// another generation is cached. `None` when the project has no history.
fn with_churn<T>(
    store: Store,
    project: &[u8],
    key: &Generation,
    read: impl FnOnce(&Churn) -> T,
) -> Option<T> {
    let fresh = lock(&HISTORY).as_ref().is_some_and(|(held, _)| held == key);
    if !fresh {
        metrics_json(store, project);
    }
    match &*lock(&HISTORY) {
        Some((held, churn)) if held == key && !churn.commits.is_empty() => {
            Some(read(churn))
        }
        _ => None,
    }
}

/// The credential-free https base of the origin remote, for commit links.
fn remote_url(root: &[u8]) -> Option<Text> {
    if root.is_empty() || !shell_safe(root) {
        return None;
    }
    let mut url = None;
    git_lines(root, b"config --get remote.origin.url", |line| {
        url.get_or_insert_with(|| line.to_vec());
    });
    let mut url = url?;
    while url
        .pop_if(|byte| matches!(byte, b'\n' | b'\r' | b' '))
        .is_some()
    {}
    let url = Some(url).filter(|url| {
        [&b"git@"[..], b"ssh://", b"https://", b"http://"]
            .iter()
            .any(|scheme| url.starts_with(scheme))
    })?;
    Some(Text::cut(&web_base(&url)?, 1023))
}

/// The `https://host/owner/repo` address of a git remote, without credentials
/// and a final `.git`. `None` when `url` has neither known form.
fn web_base(url: &[u8]) -> Option<Vec<u8>> {
    let find = |text: &[u8], byte| text.iter().position(|&other| other == byte);
    let mut page = if let Some(remote) = url.strip_prefix(b"git@") {
        let colon = find(remote, b':')?;
        [&remote[..colon], b"/", &remote[colon + 1..]].concat()
    } else {
        let scheme = url.windows(3).position(|part| part == b"://")?;
        let rest = &url[scheme + 3..];
        rest[find(rest, b'@').map_or(0, |at| at + 1)..].to_vec()
    };
    page.truncate(1023);
    if page.len() > 4 && page.ends_with(b".git") {
        page.truncate(page.len() - 4);
    }
    page.pop_if(|byte| *byte == b'/');
    Some([b"https://", &page[..]].concat())
}

#[derive(Serialize)]
struct CommitJson<'a> {
    hash: &'a Text,
    time: i64,
    author: &'a Text,
    subject: &'a Text,
}

#[derive(Default, Serialize)]
struct FileHistory<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_url: Option<Text>,
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    commits_1y: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recent: Option<Vec<CommitJson<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_author: Option<&'a Text>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_author_share: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    authors: Option<usize>,
}

/// Recent commits and the main author of one file.
fn file_history_json(
    store: Store,
    project: &[u8],
    path: &[u8],
) -> Option<Vec<u8>> {
    let (key, root) = generation(store, project);
    let remote = remote_url(&root);
    with_churn(store, project, &key, |churn| {
        let mut reply = FileHistory {
            remote_url: remote.clone(),
            available: true,
            ..FileHistory::default()
        };
        let Some(file) = churn.file(path) else {
            reply.commits_1y = Some(0);
            return json(&reply);
        };
        reply.commits_1y = Some(file.commits);
        reply.recent = Some(
            file.recent
                .iter()
                .map(|&index| &churn.commits[index])
                .map(|commit| CommitJson {
                    hash: &commit.hash,
                    time: commit.time,
                    author: &churn.authors[commit.author],
                    subject: &commit.subject,
                })
                .collect(),
        );
        let people = churn.table_order(file);
        // The first of several equals wins, unlike max_by_key.
        if let Some(&(author, commits)) =
            people.iter().rev().max_by_key(|(_, commits)| commits)
        {
            let total: i64 = people.iter().map(|(_, commits)| commits).sum();
            reply.top_author = Some(&churn.authors[author]);
            reply.top_author_share = Some(commits as f64 / total as f64);
            reply.authors = Some(people.len());
        }
        json(&reply)
    })
    .unwrap_or_else(|| {
        json(&FileHistory {
            remote_url: remote,
            ..FileHistory::default()
        })
    })
}

#[derive(Serialize)]
struct Person<'a> {
    name: &'a Text,
    commits_here: i64,
    files_repo_wide: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_seen: Option<i64>,
}

#[derive(Serialize)]
struct Who<'a> {
    window: &'a str,
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    commits_1y: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    people: Option<Vec<Person<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    people_total: Option<usize>,
}

/// People with commits in one file, each with their evidence: commits here,
/// breadth across the repo, and the last touch when the few newest commits
/// kept per file show it. Evidence only, never a performance score.
pub(super) fn who_json(
    store: Store,
    project: &[u8],
    path: &[u8],
) -> Option<Vec<u8>> {
    let (key, _) = generation(store, project);
    with_churn(store, project, &key, |churn| {
        let file = churn.file(path);
        let people = file.map_or_else(Vec::new, |file| churn.table_order(file));
        let mut shown: Vec<(usize, i64)> = Vec::new();
        for &(author, commits) in &people {
            insert_ranked(
                &mut shown,
                PEOPLE,
                |shown| shown.1,
                commits,
                || (author, commits),
            );
        }
        let person = |(author, commits_here): (usize, i64)| Person {
            name: &churn.authors[author],
            commits_here,
            files_repo_wide: churn
                .files
                .iter()
                .filter(|file| {
                    file.authors.iter().any(|&(other, _)| other == author)
                })
                .count(),
            last_seen: file
                .into_iter()
                .flat_map(|file| &file.recent)
                .map(|&index| &churn.commits[index])
                .find(|commit| commit.author == author)
                .map(|commit| commit.time)
                .filter(|&time| time > 0),
        };
        json(&Who {
            window: "1y",
            available: true,
            commits_1y: Some(file.map_or(0, |file| file.commits)),
            people: Some(shown.into_iter().map(person).collect()),
            people_total: Some(people.len()),
        })
    })
    .unwrap_or_else(|| {
        json(&Who {
            window: "1y",
            available: false,
            commits_1y: None,
            people: None,
            people_total: None,
        })
    })
}

#[derive(Serialize)]
struct SymbolCommit {
    hash: Text,
    time: i64,
    author: Text,
    subject: Text,
}

#[derive(Default, Serialize)]
struct SymbolHistory {
    max_commits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_url: Option<Text>,
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    commits: Option<Vec<SymbolCommit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
}

/// `git log -L` over a symbol's lines, which follows them through rewrites.
pub(super) fn symbol_history_json(
    store: Store,
    project: &[u8],
    path: &[u8],
    start: i64,
    end: i64,
) -> Option<Vec<u8>> {
    if path.is_empty() || start < 1 || end < start || end > MAX_LINE {
        return None;
    }
    let (_, root) = generation(store, project);
    let mut reply = SymbolHistory {
        max_commits: SYMBOL_COMMITS,
        ..SymbolHistory::default()
    };
    // Both paths go into a quoted shell argument.
    if root.is_empty()
        || !shell_safe(&root)
        || !shell_safe(path)
        || path.windows(2).any(|pair| pair == b"..")
    {
        return json(&reply);
    }
    reply.remote_url = remote_url(&root);
    let command = [
        format!(
            "log --no-patch --max-count={SYMBOL_COMMITS} \
             --pretty=format:COMMIT:%h:%ct:%an:%s -L {start},{end}:\""
        )
        .as_bytes(),
        path,
        b"\"",
    ]
    .concat();
    let mut commits = Vec::new();
    let status = git_lines(&root, &command, |line| {
        if let Some(commit) = line.strip_prefix(b"COMMIT:").and_then(log_line)
            && let Some(subject) = commit.subject
        {
            commits.push(SymbolCommit {
                hash: Text(commit.hash.to_vec()),
                time: commit.time,
                author: Text(commit.author.to_vec()),
                subject: Text(subject.to_vec()),
            });
        }
    });
    if let Some(status) = status {
        reply.available = status == 0 || !commits.is_empty();
        reply.truncated = Some(commits.len() >= SYMBOL_COMMITS);
        reply.commits = Some(commits);
    }
    json(&reply)
}

// For the exported calls, C passes NULL or an open store it keeps on this
// thread, and NULL or live NUL-terminated strings.

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_metrics_json(
    store: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        metrics_json(Store::borrow(store)?, c_bytes(project)?)
    })
}

#[unsafe(no_mangle)]
extern "C" fn cbm_atlas_metrics_cache_clear() {
    *lock(&METRICS) = None;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_file_history_json(
    store: *mut c_void,
    project: *const c_char,
    path: *const c_char,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        file_history_json(
            Store::borrow(store)?,
            c_bytes(project)?,
            c_bytes(path)?,
        )
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_who_json(
    store: *mut c_void,
    project: *const c_char,
    path: *const c_char,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        who_json(Store::borrow(store)?, c_bytes(project)?, c_bytes(path)?)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_symbol_history_json(
    store: *mut c_void,
    project: *const c_char,
    path: *const c_char,
    start: c_longlong,
    end: c_longlong,
) -> *mut c_char {
    // SAFETY: C keeps the store and strings live through this call.
    reply_to_c(|| unsafe {
        symbol_history_json(
            Store::borrow(store)?,
            c_bytes(project)?,
            c_bytes(path)?,
            start,
            end,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranked_lists_keep_the_first_of_equals() {
        let mut list = Vec::new();
        for (value, name) in [(1, 'a'), (3, 'b'), (1, 'c'), (3, 'd'), (2, 'e')] {
            insert_ranked(
                &mut list,
                3,
                |item: &(i64, char)| item.0,
                value,
                || (value, name),
            );
        }
        assert_eq!(list, [(3, 'b'), (3, 'd'), (2, 'e')]);
    }

    #[test]
    fn sidecar_averages_round_like_printf() {
        for (average, expected) in [
            (1.125, "1.12"),
            (1.375, "1.38"),
            (2.675, "2.67"),
            (0.0, "0.00"),
        ] {
            let metrics = Metrics {
                totals: Totals {
                    avg_complexity: average,
                    ..Totals::default()
                },
                ..Metrics::default()
            };
            let line = String::from_utf8(metrics.sidecar_line()).unwrap();
            assert!(
                line.contains(&format!("\"avg_complexity\":{expected},")),
                "{line}"
            );
        }
    }

    #[test]
    fn web_base_is_https_without_credentials() {
        for (url, expected) in [
            ("git@github.com:org/repo.git", "github.com/org/repo"),
            ("git@github.com:org/repo", "github.com/org/repo"),
            ("https://github.com/org/repo.git", "github.com/org/repo"),
            ("https://github.com/org/repo/", "github.com/org/repo"),
            ("ssh://git@github.com/org/repo.git", "github.com/org/repo"),
            ("https://user:token@github.com/o/r.git", "github.com/o/r"),
            ("https://.git", ".git"),
        ] {
            let page = web_base(url.as_bytes()).unwrap();
            assert_eq!(page, format!("https://{expected}").into_bytes());
        }
        for url in ["", "not-a-url", "git@github.com"] {
            assert_eq!(web_base(url.as_bytes()), None, "{url}");
        }
        let long = web_base(&[b"https://", &[b'x'; 2000][..]].concat());
        assert_eq!(long.unwrap().len(), 8 + 1023);
    }
}
