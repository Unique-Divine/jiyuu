//! Searches files in this process and writes the records that `grep -Hn`
//! prints: `<path><separator><line number><separator><line>`.
//!
//! Each line of the pattern is a pattern of its own, as in a `grep -f` file,
//! and an empty one matches every line. A file with a NUL byte in its first
//! 32 KiB is binary and has no records. After a later NUL no more lines are
//! reported, as in GNU grep.

use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{Read, Write};

use super::native::{self, Regex, Stream};
use crate::ffi_output;
use crate::source_text::source_text;

pub(super) const FIELD_SEPARATOR: u8 = if cfg!(windows) { b'\t' } else { b':' };
/// PowerShell reads the file list by line, and `xargs -0` by NUL.
pub(super) const PATH_SEPARATOR: u8 = if cfg!(windows) { b'\n' } else { 0 };

const BINARY_PROBE: usize = 32 * 1024;
/// Lines between two checks of the deadline and the cancellation flag.
const CHECK_EVERY: usize = 4096;
/// A larger file fails the scan.
const MAX_FILE: usize = (1 << 30) - 2;

/// Why a scan ended before it was complete: `mcp_scan_cause_t` without success.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Cause {
    Failed = 1,
    ContainedFailure,
    OutputLimit,
    Deadline,
    Cancelled,
    Unsupervised,
}

/// Read an `mcp_scan_cause_t`.
pub(super) fn check(status: c_int) -> Result<(), Cause> {
    match status {
        0 => Ok(()),
        2 => Err(Cause::ContainedFailure),
        3 => Err(Cause::OutputLimit),
        4 => Err(Cause::Deadline),
        5 => Err(Cause::Cancelled),
        6 => Err(Cause::Unsupervised),
        _ => Err(Cause::Failed),
    }
}

/// The two events that stop a scan from outside. Once seen, each stays set, and
/// a cancellation wins over a passed deadline.
pub(super) struct Interrupt {
    pub(super) server: *mut c_void,
    pub(super) deadline_ms: u64,
    cancelled: bool,
    pub(super) deadline_passed: bool,
}

impl Interrupt {
    pub(super) fn new(server: *mut c_void, deadline_ms: u64) -> Self {
        Self {
            server,
            deadline_ms,
            cancelled: false,
            deadline_passed: false,
        }
    }

    pub(super) fn check(&mut self) -> Result<(), Cause> {
        self.cancelled |= native::cancelled(self.server);
        self.deadline_passed |= native::now_ms() >= self.deadline_ms;
        if self.cancelled {
            Err(Cause::Cancelled)
        } else if self.deadline_passed {
            Err(Cause::Deadline)
        } else {
            Ok(())
        }
    }
}

struct Patterns {
    literals: Vec<Vec<u8>>,
    regexes: Vec<Regex>,
    match_all: bool,
}

impl Patterns {
    fn new(pattern: &CStr, use_regex: bool) -> Option<Self> {
        let lines = pattern.to_bytes().split(|&byte| byte == b'\n');
        let (empty, lines): (Vec<_>, Vec<_>) =
            lines.partition(|line| line.is_empty());
        let mut patterns = Self {
            literals: Vec::new(),
            regexes: Vec::new(),
            match_all: !empty.is_empty(),
        };
        for line in lines {
            if use_regex {
                let line = CString::new(line).expect("no NUL in a C string");
                patterns.regexes.push(Regex::new(&line).ok()?);
            } else {
                patterns.literals.push(line.to_vec());
            }
        }
        Some(patterns)
    }

    /// `line` ends at its first NUL.
    fn matches(&self, line: &[u8]) -> bool {
        let text = &line[..line.len() - 1];
        self.match_all
            || self
                .literals
                .iter()
                .any(|literal| native::find(text, literal).is_some())
            || (!self.regexes.is_empty() && {
                let line = CStr::from_bytes_with_nul(line)
                    .expect("text files hold no NUL");
                self.regexes.iter().any(|regex| regex.is_match(line))
            })
    }

    /// The pattern, if the scan can jump from one occurrence to the next.
    fn single_literal(&self) -> Option<&[u8]> {
        match self.literals.as_slice() {
            [literal] if !self.match_all => Some(literal),
            _ => None,
        }
    }
}

struct Records<'a, W> {
    output: &'a mut W,
    written: usize,
    /// Zero means no limit.
    limit: usize,
}

impl<W: Write> Records<'_, W> {
    fn write(
        &mut self,
        path: &[u8],
        number: usize,
        line: &[u8],
    ) -> Result<(), Cause> {
        let mut head = path.to_vec();
        head.push(FIELD_SEPARATOR);
        head.extend_from_slice(number.to_string().as_bytes());
        head.push(FIELD_SEPARATOR);
        for part in [head.as_slice(), line, b"\n"] {
            self.output.write_all(part).map_err(|_| Cause::Failed)?;
            self.written += part.len();
        }
        if self.limit > 0 && self.written > self.limit {
            return Err(Cause::OutputLimit);
        }
        Ok(())
    }
}

/// Read a whole file into `buffer`.
fn read_file(path: &CStr, buffer: &mut Vec<u8>) -> Result<(), Cause> {
    buffer.clear();
    let file = Stream::open(path).ok_or(Cause::Failed)?;
    file.take(MAX_FILE as u64 + 1)
        .read_to_end(buffer)
        .map_err(|_| Cause::Failed)?;
    if buffer.len() > MAX_FILE {
        return Err(Cause::Failed);
    }
    ffi_output::bytes(buffer);
    Ok(())
}

/// The part of a file that has lines to report.
fn text_length(content: &[u8]) -> usize {
    match native::find_byte(content, 0) {
        None => content.len(),
        Some(nul) if nul < BINARY_PROBE => 0,
        Some(nul) => content[..nul]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |newline| newline + 1),
    }
}

/// Write the matching lines of one file. `content` is changed during the call.
fn scan_file(
    interrupt: &mut Interrupt,
    records: &mut Records<'_, impl Write>,
    patterns: &Patterns,
    path: &[u8],
    content: &mut Vec<u8>,
) -> Result<(), Cause> {
    let length = text_length(content);
    content.truncate(length);
    // The index has the text that this gives, so a search must match it too.
    if let Cow::Owned(text) = source_text(content) {
        *content = text;
    }
    let length = content.len();
    // The last line may lack a newline, whose place a terminator takes below.
    content.push(b'\n');
    let mut position = 0;
    let mut number = 1;
    let mut visited = 0;
    while position < length {
        visited += 1;
        if visited % CHECK_EVERY == 0 {
            interrupt.check()?;
        }
        let mut start = position;
        if let Some(literal) = patterns.single_literal() {
            let Some(hit) = native::find(&content[position..length], literal)
            else {
                break;
            };
            let skipped = &content[position..position + hit];
            if let Some(newline) =
                skipped.iter().rposition(|&byte| byte == b'\n')
            {
                start = position + newline + 1;
                number += skipped.iter().filter(|&&byte| byte == b'\n').count();
            }
        }
        let end = start
            + native::find_byte(&content[start..], b'\n')
                .expect("the content ends in a newline");
        // Windows matched lines without their carriage return, so `foo$` finds
        // a CRLF line there. grep sees the carriage return.
        let text_end = if cfg!(windows) && content[start..end].ends_with(b"\r") {
            end - 1
        } else {
            end
        };
        let matched = patterns.single_literal().is_some() || {
            let last = std::mem::replace(&mut content[text_end], 0);
            ffi_output::bytes(&content[text_end..=text_end]);
            let matched = patterns.matches(&content[start..=text_end]);
            content[text_end] = last;
            matched
        };
        if matched {
            records.write(path, number, &content[start..end])?;
        }
        position = end + 1;
        number += 1;
    }
    Ok(())
}

/// Search the files that `filelist` names, in its order. An unreadable file
/// fails the scan, because its matches would be missing.
pub(super) fn scan(
    interrupt: &mut Interrupt,
    filelist: &CStr,
    pattern: &CStr,
    use_regex: bool,
    output: &mut impl Write,
    output_limit: usize,
) -> Result<(), Cause> {
    let patterns = Patterns::new(pattern, use_regex).ok_or(Cause::Failed)?;
    let mut list = Vec::new();
    read_file(filelist, &mut list)?;
    let mut records = Records {
        output,
        written: 0,
        limit: output_limit,
    };
    let mut content = Vec::new();
    for path in list.split(|&byte| byte == PATH_SEPARATOR) {
        if path.is_empty() {
            continue;
        }
        interrupt.check()?;
        let file = CString::new(path).map_err(|_| Cause::Failed)?;
        read_file(&file, &mut content)?;
        scan_file(interrupt, &mut records, &patterns, path, &mut content)?;
    }
    Ok(())
}

/// The scanner for `cbm_mcp_run_search_scan_argv`. The status is an
/// `mcp_scan_cause_t`.
///
/// # Safety
/// `server` is NULL or the live server of this request. The strings are
/// terminated and `output` is an open stream, all for the whole call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_search_scan_in_process(
    server: *mut c_void,
    filelist: *const c_char,
    pattern: *const c_char,
    use_regex: bool,
    output: *mut libc::FILE,
    output_limit: usize,
    deadline_ms: u64,
) -> c_int {
    let scanned = std::panic::catch_unwind(|| {
        // SAFETY: The caller lends the strings and the stream.
        let (filelist, pattern, output) = unsafe {
            (
                CStr::from_ptr(filelist),
                CStr::from_ptr(pattern),
                Stream::borrowed(output),
            )
        };
        scan(
            &mut Interrupt::new(server, deadline_ms),
            filelist,
            pattern,
            use_regex,
            &mut *output.ok_or(Cause::Failed)?,
            output_limit,
        )
    });
    match scanned.unwrap_or(Err(Cause::Failed)) {
        Ok(()) => 0,
        Err(cause) => cause as c_int,
    }
}

/// Scan into the file `out_path`.
///
/// # Safety
/// As for `cbm_mcp_search_scan_in_process`, with a terminated `out_path`.
#[cfg(test)]
pub(crate) unsafe fn scan_for_test(
    server: *mut c_void,
    filelist: *const c_char,
    pattern: *const c_char,
    use_regex: bool,
    out_path: *const c_char,
    output_limit: usize,
    deadline_ms: u64,
) -> c_int {
    // SAFETY: The test lends the strings and the server. The stream is closed
    // after the scan.
    unsafe {
        let Some(output) = Stream::create(CStr::from_ptr(out_path)) else {
            return Cause::Failed as c_int;
        };
        let status = cbm_mcp_search_scan_in_process(
            server,
            filelist,
            pattern,
            use_regex,
            output.as_ptr(),
            output_limit,
            deadline_ms,
        );
        if !output.close() && status == 0 {
            return Cause::Failed as c_int;
        }
        status
    }
}

#[cfg(test)]
#[path = "scan_test.rs"]
mod tests;
