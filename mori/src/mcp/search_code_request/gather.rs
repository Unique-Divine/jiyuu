//! Scans the project and sorts the matches into nodes and raw lines.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_int, c_void};
use std::io::{self, BufRead, BufReader};

use super::PageRequest;
use super::graph::{Attribution, Node, count_calls};
use super::native::{
    self, Containment, Overrides, Regex, ScanLimits, ScanOutput, Scratch, Stream,
};
use super::operands;
use super::scan::{Cause, FIELD_SEPARATOR, Interrupt, check, scan};

const OUTPUT_LIMIT: usize = 64 * 1024 * 1024;
const TIMEOUT_MS: u64 = 30_000;
/// The match lines kept for one node. The others are only counted.
const MAX_LINES: usize = 500;
const MAX_PREVIEW: usize = 1023;
const MAX_LABEL: usize = 63;
/// The canonical-path buffers hold this many bytes with the terminator.
const MAX_PATH: usize = 4096;
/// The C degree query had room for this many nodes. Past it every node had
/// zero calls, and the ranking keeps that.
const MAX_DEGREES: usize = 2047;

/// A match outside every node.
pub(super) struct RawMatch {
    pub(super) file: CString,
    pub(super) line: c_int,
    /// A part of the line, which starts at byte `start` of `total`.
    pub(super) content: CString,
    pub(super) start: usize,
    pub(super) total: usize,
    pub(super) matched: Option<(usize, usize)>,
}

/// A node with matches.
pub(super) struct SearchResult {
    node_id: i64,
    pub(super) qualified_name: CString,
    pub(super) label: CString,
    pub(super) file: CString,
    pub(super) start_line: c_int,
    pub(super) end_line: c_int,
    pub(super) in_degree: c_int,
    pub(super) out_degree: c_int,
    /// The first matches, at most `MAX_LINES`.
    pub(super) match_lines: Vec<c_int>,
    pub(super) match_count: usize,
    pub(super) last_match_line: c_int,
}

#[derive(Default)]
pub(super) struct Gathered {
    pub(super) results: Vec<SearchResult>,
    /// The requested page of the `raw_count` raw matches.
    pub(super) raw: Vec<RawMatch>,
    pub(super) raw_count: usize,
    pub(super) raw_content_truncated: usize,
    pub(super) grep_count: usize,
    pub(super) scope_ms: u64,
    pub(super) scan_ms: u64,
    pub(super) enrich_ms: u64,
}

pub(super) enum Failure {
    Deadline,
    Message(CString),
}

impl Failure {
    fn message(text: impl Into<Vec<u8>>) -> Self {
        Self::Message(CString::new(text).expect("messages hold no NUL"))
    }
}

pub(super) struct Query<'a> {
    pub(super) pattern: &'a CStr,
    pub(super) use_regex: bool,
    pub(super) project: &'a CStr,
    pub(super) root: &'a CStr,
    pub(super) file_pattern: Option<&'a CStr>,
    pub(super) path_filter: Option<&'a Regex>,
    pub(super) raw: PageRequest,
    pub(super) raw_content_offset: Option<usize>,
}

/// Collect the matches of a complete scan. A scan that did not finish is an
/// error, never a shorter result.
pub(super) fn gather(
    server: *mut c_void,
    query: &Query<'_>,
) -> Result<Gathered, Failure> {
    let overrides = Overrides::read(server);
    let timeout = if overrides.timeout_set {
        overrides.timeout_ms
    } else {
        TIMEOUT_MS
    };
    let started = native::now_ms();
    let mut interrupt = Interrupt::new(server, started.saturating_add(timeout));
    let store = native::store(server, query.project);

    let scan_started;
    let mut data = {
        let unwritable = |interrupt: &mut Interrupt, error| {
            interrupt.check().err().map_or_else(
                || {
                    let mut text =
                        b"search failed: cannot create temp file (".to_vec();
                    text.extend_from_slice(native::error_text(error).as_bytes());
                    text.push(b')');
                    Failure::message(text)
                },
                |cause| failure(cause, 0),
            )
        };
        let mut scratch = Scratch::new(overrides.scratch_parent())
            .map_err(|error| unwritable(&mut interrupt, error))?;
        let (list_path, mut list) = scratch
            .file("files")
            .map_err(|error| unwritable(&mut interrupt, error))?;
        // Without a file node the scan walks the root directory.
        let listed = interrupt.check().ok().and_then(|()| {
            native::indexed_files(store, query.project).map(|files| {
                operands::write_list(
                    files,
                    query.root,
                    query.file_pattern,
                    query.path_filter,
                    &mut list,
                )
            })
        });
        list.close();
        scan_started = native::now_ms();
        if listed == Some(0) && interrupt.check().is_ok() {
            Gathered::default()
        } else {
            let output = run_scan(
                query,
                &overrides,
                &mut interrupt,
                &mut scratch,
                &list_path,
                listed.is_some(),
            )?;
            classify(query, store, output.stream).map_err(|_| {
                Failure::message(
                    "search failed before the complete result set was scanned",
                )
            })?
        }
    };
    let enrich_started = native::now_ms();
    data.scope_ms = scan_started - started;
    data.scan_ms = enrich_started - scan_started;
    count_degrees(store, &mut data.results);
    data.enrich_ms = native::now_ms() - enrich_started;
    Ok(data)
}

fn failure(cause: Cause, output_limit: usize) -> Failure {
    Failure::message(match cause {
        Cause::Deadline => return Failure::Deadline,
        Cause::Cancelled => "search_code cancelled for this request".to_owned(),
        Cause::Unsupervised => {
            "search failed: process supervision could not quiesce".to_owned()
        }
        Cause::OutputLimit => format!(
            "search failed: output exceeded the {output_limit}-byte safety limit"
        ),
        Cause::Failed | Cause::ContainedFailure => {
            "search failed before the complete result set was scanned: the \
             contained command could not complete"
                .to_owned()
        }
    })
}

/// The records of a complete scan. The file is removed on drop.
struct Records {
    stream: Stream,
    _file: Option<ScanOutput>,
}

/// Run the scan that fits the project. An indexed project is scanned in this
/// process. A child process serves a project without an index, a Windows file
/// pattern that only PowerShell can apply, and the command of a test.
fn run_scan(
    query: &Query<'_>,
    overrides: &Overrides,
    interrupt: &mut Interrupt,
    scratch: &mut Scratch,
    list: &CStr,
    listed: bool,
) -> Result<Records, Failure> {
    let limit = match overrides.output_limit {
        0 => OUTPUT_LIMIT,
        limit => limit,
    };
    let fail = |cause| failure(cause, limit);
    let unreadable =
        || Failure::message("search failed: contained output could not be read");
    let needs_powershell = cfg!(windows)
        && query.file_pattern.is_some_and(|pattern| {
            let pattern = pattern.to_bytes();
            !pattern.contains(&b'/') && !operands::can_prefilter(pattern)
        });
    let command = overrides.scan_command();
    if listed && command.is_none() && !needs_powershell {
        interrupt.check().map_err(fail)?;
        let (path, mut output) =
            scratch.file("scan").map_err(|_| fail(Cause::Failed))?;
        scan(
            interrupt,
            list,
            query.pattern,
            query.use_regex,
            &mut output,
            limit,
        )
        .map_err(fail)?;
        if !output.close() {
            return Err(fail(Cause::Failed));
        }
        return Ok(Records {
            stream: Stream::open(&path).ok_or_else(unreadable)?,
            _file: None,
        });
    }

    // Keep a deadline that has passed. The runner reads the flag of the server
    // for itself.
    let _ = interrupt.check();
    let limits = ScanLimits {
        output: limit,
        deadline_ms: interrupt.deadline_ms,
        deadline_passed: interrupt.deadline_passed,
    };
    let run = |command: &CStr| {
        native::run_scan_command(interrupt.server, command, &limits)
    };
    let (status, output) = match command {
        Some(command) => run(command),
        #[cfg(not(windows))]
        None => native::run_directory_scan(
            interrupt.server,
            query.root,
            query.file_pattern,
            query.pattern,
            query.use_regex,
            list,
            &limits,
        ),
        #[cfg(windows)]
        None => {
            use std::io::Write;
            let (path, mut file) =
                scratch.file("pat").map_err(|_| fail(Cause::Failed))?;
            let line = [query.pattern.to_bytes(), b"\n"].concat();
            if file.write_all(&line).is_err() || !file.close() {
                return Err(fail(Cause::Failed));
            }
            let scope = if listed {
                operands::Scope::List(list)
            } else {
                operands::Scope::Directory(query.root)
            };
            run(&operands::powershell_command(
                &scope,
                query.file_pattern,
                &path,
                query.use_regex,
            ))
        }
    };
    check(status).map_err(fail)?;
    Ok(Records {
        stream: Stream::open(output.path()).ok_or_else(unreadable)?,
        _file: Some(output),
    })
}

/// `<path><separator><line number><separator><line>`, cut at the first NUL.
fn split_record(record: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let end = record
        .iter()
        .rposition(|byte| !b"\r\n".contains(byte))
        .map_or(0, |last| last + 1);
    let record = record[..end].split(|&byte| byte == 0).next()?;
    let mut fields = record.splitn(3, |&byte| byte == FIELD_SEPARATOR);
    Some((fields.next()?, fields.next()?, fields.next()?))
}

/// The number at the start of `text`, or 0. A path with a `:` puts a part of
/// the path here.
fn line_number(text: &[u8]) -> c_int {
    let text = text_of(text);
    // SAFETY: The string is terminated, and no end pointer is asked for.
    let number = unsafe {
        libc::strtol(crate::ffi_output::c_str(&text), std::ptr::null_mut(), 10)
    };
    number as c_int
}

fn text_of(bytes: &[u8]) -> CString {
    CString::new(bytes).expect("a record is cut at its first NUL")
}

/// The path relative to the root. As in C, a path that merely starts with the
/// text of the root loses that text too.
fn relative(path: &[u8], root: &CStr) -> CString {
    let mut path = path.to_vec();
    if cfg!(windows) {
        path.push(0);
        native::normalize_separators(&mut path);
        path.pop();
    }
    let relative = path
        .strip_prefix(root.to_bytes())
        .map_or(path.as_slice(), |rest| {
            rest.strip_prefix(b"/").unwrap_or(rest)
        });
    text_of(relative)
}

/// Read every record. Only the nodes, their first match lines and the page of
/// raw matches are kept, so a common pattern does not fill the memory.
fn classify(
    query: &Query<'_>,
    store: *mut c_void,
    records: Stream,
) -> io::Result<Gathered> {
    let mut data = Gathered::default();
    let mut positions: HashMap<i64, usize> = HashMap::new();
    let mut containment = Containment::new(query.root);
    // The whole pattern, also when the scan took each line of it as a pattern.
    let regex = query
        .use_regex
        .then(|| Regex::with_positions(query.pattern).ok())
        .flatten();
    let graph = native::graph(store);
    let mut nodes = graph
        .as_ref()
        .and_then(|graph| Attribution::new(graph).ok());
    let mut attributed = false;
    let mut current: Option<(CString, bool)> = None;

    let mut records = BufReader::with_capacity(64 * 1024, records);
    let mut record = Vec::new();
    loop {
        record.clear();
        if records.read_until(b'\n', &mut record)? == 0 {
            break;
        }
        let Some((path, number, content)) = split_record(&record) else {
            continue;
        };
        let file = relative(path, query.root);
        if query
            .path_filter
            .is_some_and(|filter| !filter.is_match(&file))
        {
            continue;
        }
        // A scan reports the matches of a file together.
        if current.as_ref().is_none_or(|(name, _)| *name != file) {
            let path = native::join(query.root, &file);
            // An indexed path can pass through a link to a directory outside
            // the root.
            let inside = path.as_bytes_with_nul().len() <= MAX_PATH
                && containment.contains(&path);
            if inside && let Some(nodes) = &mut nodes {
                attributed |= nodes.load(query.project, &file).is_ok();
            }
            current = Some((file.clone(), inside));
        }
        if !current.as_ref().is_some_and(|(_, inside)| *inside) {
            continue;
        }
        data.grep_count += 1;
        let line = line_number(number);
        match nodes.as_ref().and_then(|nodes| nodes.find(line)) {
            Some(node) => {
                let index = *positions.entry(node.id).or_insert_with(|| {
                    data.results.push(SearchResult::new(node));
                    data.results.len() - 1
                });
                data.results[index].add(line);
            }
            None => {
                let matched = if query.use_regex {
                    regex
                        .as_ref()
                        .and_then(|regex| regex.find(&text_of(content)))
                } else {
                    let pattern = query.pattern.to_bytes();
                    native::find(content, pattern)
                        .map(|start| (start, start + pattern.len()))
                };
                let row = RawMatch::new(
                    file,
                    line,
                    content,
                    query.raw_content_offset,
                    matched,
                );
                data.raw_content_truncated += usize::from(row.truncated());
                if data.raw_count >= query.raw.offset
                    && data.raw.len() < query.raw.limit
                {
                    data.raw.push(row);
                }
                data.raw_count += 1;
            }
        }
    }
    if attributed {
        native::log_backend(c"search_code.attribution");
    }
    Ok(data)
}

impl SearchResult {
    fn new(node: &Node) -> Self {
        let label = node.label.as_bytes();
        Self {
            node_id: node.id,
            qualified_name: node.qualified_name.clone(),
            label: text_of(&label[..label.len().min(MAX_LABEL)]),
            file: node.file_path.clone(),
            start_line: node.start_line,
            end_line: node.end_line,
            in_degree: 0,
            out_degree: 0,
            match_lines: Vec::new(),
            match_count: 0,
            last_match_line: 0,
        }
    }

    fn add(&mut self, line: c_int) {
        self.match_count += 1;
        self.last_match_line = line;
        if self.match_lines.len() < MAX_LINES {
            self.match_lines.push(line);
        }
    }

    /// A function on line 1 of `file` with one match.
    #[cfg(feature = "native-engine-test-seams")]
    pub(super) fn fixture(qualified_name: &CStr, file: &CStr) -> Self {
        Self {
            node_id: 0,
            qualified_name: qualified_name.to_owned(),
            label: c"Function".to_owned(),
            file: file.to_owned(),
            start_line: 1,
            end_line: 1,
            in_degree: 0,
            out_degree: 0,
            match_lines: vec![1],
            match_count: 1,
            last_match_line: 0,
        }
    }
}

/// The byte range of the UTF-8 character that `at` splits. Bytes of malformed
/// text are not part of one, so each of them stays addressable.
fn split_character(text: &[u8], at: usize) -> Option<(usize, usize)> {
    let continues =
        |index: usize| text.get(index).is_some_and(|byte| byte & 0xC0 == 0x80);
    if !continues(at) {
        return None;
    }
    let start = (at.saturating_sub(3)..at).rev().find(|&i| !continues(i))?;
    let end = (start + 2..=(start + 4).min(text.len()))
        .find(|&end| std::str::from_utf8(&text[start..end]).is_ok())?;
    (end > at).then_some((start, end))
}

impl RawMatch {
    /// Keep a part of the line. It shows the whole match when that fits, or
    /// starts at `offset` when the caller pages through the line.
    pub(super) fn new(
        file: CString,
        line: c_int,
        content: &[u8],
        offset: Option<usize>,
        matched: Option<(usize, usize)>,
    ) -> Self {
        let total = content.len();
        let start = match (offset, matched) {
            (Some(offset), _) => offset.min(total),
            (None, Some((start, end))) if total > MAX_PREVIEW => {
                match MAX_PREVIEW.checked_sub(end - start) {
                    None | Some(0) => start,
                    Some(room) => {
                        start.saturating_sub(room / 2).min(total - MAX_PREVIEW)
                    }
                }
            }
            _ => 0,
        };
        let start =
            split_character(content, start).map_or(start, |(_, end)| end);
        let end = total.min(start + MAX_PREVIEW);
        let end = split_character(content, end).map_or(end, |(start, _)| start);
        Self {
            file,
            line,
            content: text_of(&content[start..end]),
            start,
            total,
            matched,
        }
    }

    pub(super) fn end(&self) -> usize {
        self.start + self.content.count_bytes()
    }

    pub(super) fn truncated(&self) -> bool {
        self.start > 0 || self.end() < self.total
    }
}

/// Read the calls of all results with one query. A graph that cannot answer
/// leaves them at zero.
fn count_degrees(store: *mut c_void, results: &mut [SearchResult]) {
    if results.is_empty() || results.len() > MAX_DEGREES {
        return;
    }
    let Some(graph) = native::graph(store) else {
        return;
    };
    let ids: Vec<_> = results.iter().map(|result| result.node_id).collect();
    if let Ok(counts) = count_calls(&graph, &ids) {
        for (result, (inbound, outbound)) in results.iter_mut().zip(counts) {
            result.in_degree = inbound;
            result.out_degree = outbound;
        }
        native::log_backend(c"search_code.degrees");
    }
}

#[cfg(test)]
#[path = "gather_test.rs"]
mod tests;
