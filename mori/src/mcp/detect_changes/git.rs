//! What git says about the change: its revisions, paths and hunks.
//!
//! Every command runs as a supervised child of the request. Its output is
//! complete, or the request fails: a partial list would read as a small change.

use std::collections::BTreeSet;
use std::ffi::{CStr, CString};

use super::native::{self, Failure};
use crate::git_diff::{ChangedHunk, hunks};
use crate::request::Request;

const MAX_COMMAND: usize = 2048;
const MAX_LINE: usize = 1024;
const MAX_PREFIX: usize = 4096;
const MAX_HUNKS: usize = 4096;

const QUOTE: &str = if cfg!(windows) { "\"" } else { "'" };
const SILENT: &str = if cfg!(windows) {
    " 2>NUL"
} else {
    " 2>/dev/null"
};
/// Print paths as they are.
const RAW_PATHS: &str = "-c core.quotePath=false ";

pub(super) const CANCELLED: &CStr = c"detect_changes cancelled for this request";

/// Whether the quotes of the shell hold `text`. An ampersand is common in
/// directory names, and the quotes do hold it. cmd.exe expands `%` and `!`
/// inside its quotes, and `^` is its escape character.
pub(super) fn quotable(text: &CStr) -> bool {
    !text.to_bytes().iter().any(|byte| {
        b"'\";|$`<>\n\r".contains(byte)
            || if cfg!(windows) {
                b"%!^".contains(byte)
            } else {
                *byte == b'\\'
            }
    })
}

/// Whether `text` can stand for a revision in a command. Git would read a
/// leading dash as an option, such as `--output=<path>`.
pub(super) fn is_revision(text: &CStr) -> bool {
    let bytes = text.to_bytes();
    quotable(text) && !bytes.contains(&b'&') && !bytes.starts_with(b"-")
}

pub(super) struct Git<'a> {
    pub(super) request: &'a Request<'a>,
    /// Must be [`quotable`].
    pub(super) root: &'a CStr,
}

/// The commits that the answer is about.
#[derive(Debug, PartialEq)]
pub(super) struct Revisions {
    pub(super) head: CString,
    pub(super) base: CString,
    /// The project's directory in the repository, "" or "dir/".
    pub(super) prefix: Vec<u8>,
}

pub(super) enum Unresolved {
    Child(Failure),
    /// Git printed both commits but not the directory.
    Prefix,
}

impl Git<'_> {
    fn command(
        &self,
        options: &str,
        command: &str,
        quoted: &[&[u8]],
        rest: &str,
    ) -> Vec<u8> {
        let mut line = format!("git {options}-C ").into_bytes();
        let quote = |line: &mut Vec<u8>, text: &[u8]| {
            line.extend(QUOTE.as_bytes());
            line.extend(text);
            line.extend(QUOTE.as_bytes());
        };
        quote(&mut line, self.root.to_bytes());
        line.push(b' ');
        line.extend(command.as_bytes());
        for text in quoted {
            line.push(b' ');
            quote(&mut line, text);
        }
        line.extend(rest.as_bytes());
        line.extend(SILENT.as_bytes());
        line
    }

    fn run(&self, command: Vec<u8>) -> Result<Vec<u8>, Failure> {
        native::run(self.request, &whole(command)?)
    }

    fn first_line(&self, command: Vec<u8>) -> Option<CString> {
        first_line(&self.run(command).ok()?)
    }

    /// The branch to compare with when the request names none, or `None` when
    /// the repository has no candidate: origin/HEAD, main, master, then the
    /// upstream. The upstream is last on purpose: a pushed feature branch
    /// tracks its own remote twin, and the difference to that is only the
    /// commits that are not pushed.
    pub(super) fn default_base(&self) -> Option<CString> {
        self.first_line(self.command(
            "",
            "symbolic-ref -q --short refs/remotes/origin/HEAD",
            &[],
            "",
        ))
        .or_else(|| {
            [c"main", c"master"].into_iter().find_map(|branch| {
                let commit =
                    [b"refs/heads/", branch.to_bytes(), b"^{commit}"].concat();
                self.first_line(self.command(
                    "",
                    "rev-parse -q --verify",
                    &[&commit],
                    "",
                ))
                .map(|_| branch.to_owned())
            })
        })
        .or_else(|| {
            self.first_line(self.command(
                "",
                "rev-parse -q --abbrev-ref --symbolic-full-name",
                &[b"@{upstream}"],
                "",
            ))
        })
    }

    /// Freeze both ends first, so that a commit made during the request cannot
    /// mix two revisions in one answer.
    pub(super) fn revisions(
        &self,
        base: &CStr,
    ) -> Result<Revisions, Unresolved> {
        let base = [base.to_bytes(), b"^{commit}"].concat();
        let output = self
            .run(self.command(
                "",
                "rev-parse",
                &[b"HEAD^{commit}", &base],
                " --show-prefix",
            ))
            .map_err(Unresolved::Child)?;
        parse_revisions(&output)
    }

    pub(super) fn merge_base(
        &self,
        revisions: &Revisions,
    ) -> Result<CString, &'static CStr> {
        let Revisions { head, base, .. } = revisions;
        self.run(self.command(
            "",
            "merge-base",
            &[base.to_bytes(), head.to_bytes()],
            "",
        ))
        .and_then(|output| {
            let (line, _) = line(&mut &output[..]).ok_or(Failure::Command)?;
            object_id(line).ok_or(Failure::Command)
        })
        .map_err(|failure| match failure {
            Failure::Cancelled => CANCELLED,
            Failure::Child => c"git merge-base failed: the contained command could not complete",
            Failure::Command => c"git merge-base failed: base_branch has no common ancestor with HEAD",
        })
    }

    /// The changed paths of the commits and of the working tree, relative to
    /// the project and sorted.
    pub(super) fn changed_files(
        &self,
        merge_base: &CStr,
        revisions: &Revisions,
    ) -> Result<Vec<CString>, &'static CStr> {
        const DIFF: &str = "diff --name-only -z";
        let commits = [merge_base.to_bytes(), revisions.head.to_bytes()];
        let diff = self
            .run(both(
                self.command(RAW_PATHS, DIFF, &commits, " --"),
                self.command(RAW_PATHS, DIFF, &[], " --"),
            ))
            .map_err(|failure| match failure {
                Failure::Cancelled => CANCELLED,
                Failure::Child => {
                    c"git diff failed: the contained command could not complete"
                }
                Failure::Command => {
                    c"git diff failed while collecting changed paths"
                }
            })?;
        let mut files = BTreeSet::new();
        add_diff(&diff, &revisions.prefix, &mut files)
            .ok_or(c"git diff returned a malformed path record")?;
        let status = self
            .run(self.command(
                &format!("--no-optional-locks {RAW_PATHS}"),
                "status --porcelain=v1 -z --untracked-files=all",
                &[],
                " --",
            ))
            .map_err(|failure| match failure {
                Failure::Cancelled => CANCELLED,
                Failure::Child => c"git status failed: the contained command could not complete",
                Failure::Command => c"git status failed while collecting changed paths",
            })?;
        add_status(&status, &revisions.prefix, &mut files)
            .ok_or(c"git status returned a malformed path record")?;
        Ok(files.into_iter().collect())
    }

    /// The changed lines. They limit the seeds to the definitions that the
    /// change touches; without them every definition in a changed file is one.
    /// The line numbers match the graph as long as the index is fresh.
    pub(super) fn changed_hunks(
        &self,
        merge_base: &CStr,
        revisions: &Revisions,
    ) -> Vec<ChangedHunk> {
        const DIFF: &str = "diff --relative --unified=0";
        let commits = [merge_base.to_bytes(), revisions.head.to_bytes()];
        let output = self.run(both(
            self.command("", DIFF, &commits, " --"),
            self.command("", DIFF, &[], " --"),
        ));
        let Ok(output) = output else {
            return Vec::new();
        };
        let hunks: Vec<_> = hunks(until_nul(&output)).take(MAX_HUNKS).collect();
        if hunks.len() == MAX_HUNKS {
            // Files past the limit would look unchanged.
            native::log_hunk_limit();
            return Vec::new();
        }
        hunks
    }
}

/// A command that is too long fails here. The shell could run a cut one: the
/// start of `2>/dev/null` is also a path, and git would list only that.
fn whole(command: Vec<u8>) -> Result<CString, Failure> {
    if command.len() >= MAX_COMMAND {
        return Err(Failure::Command);
    }
    Ok(CString::new(command).expect("C strings have no NUL"))
}

fn both(mut first: Vec<u8>, second: Vec<u8>) -> Vec<u8> {
    first.extend(b" && ");
    first.extend(second);
    first
}

fn until_nul(text: &[u8]) -> &[u8] {
    text.split(|byte| *byte == 0).next().unwrap_or_default()
}

/// The next record, and whether its delimiter was there.
fn record<'a>(input: &mut &'a [u8], delimiter: u8) -> Option<(&'a [u8], bool)> {
    if input.is_empty() {
        return None;
    }
    let end = input.iter().position(|byte| *byte == delimiter);
    let (record, rest) = input.split_at(end.unwrap_or(input.len()));
    *input = rest.get(1..).unwrap_or_default();
    Some((record, end.is_some()))
}

fn line<'a>(input: &mut &'a [u8]) -> Option<(&'a [u8], bool)> {
    let (line, complete) = record(input, b'\n')?;
    let line = until_nul(line);
    Some((line.strip_suffix(b"\r").unwrap_or(line), complete))
}

/// The first line of the output when it can stand for a revision.
fn first_line(output: &[u8]) -> Option<CString> {
    let limit = output.len().min(MAX_LINE - 1);
    let line = output[..limit]
        .split_inclusive(|byte| *byte == b'\n')
        .next()?;
    let line = until_nul(line);
    // A line that filled the limit without its newline was cut off.
    line.strip_suffix(b"\n")?;
    let end = line.iter().rposition(|byte| !b"\r\n".contains(byte))?;
    CString::new(&line[..=end])
        .ok()
        .filter(|line| is_revision(line))
}

fn object_id(text: &[u8]) -> Option<CString> {
    (matches!(text.len(), 40 | 64) && text.iter().all(u8::is_ascii_hexdigit))
        .then(|| CString::new(text).expect("hexadecimal digits"))
}

fn parse_revisions(mut output: &[u8]) -> Result<Revisions, Unresolved> {
    let mut next = || {
        line(&mut output).and_then(|(line, complete)| complete.then_some(line))
    };
    let head = next().and_then(object_id);
    let base = next().and_then(object_id);
    let prefix = next().filter(|prefix| {
        prefix.len() < MAX_PREFIX
            && (prefix.is_empty() || prefix.ends_with(b"/"))
    });
    match (head, base, prefix) {
        (Some(head), Some(base), Some(prefix)) => Ok(Revisions {
            head,
            base,
            prefix: prefix.to_vec(),
        }),
        (Some(_), Some(_), None) => Err(Unresolved::Prefix),
        _ => Err(Unresolved::Child(Failure::Command)),
    }
}

/// Add a path that git reports from the top of the repository, unless it is
/// outside the project.
fn add(path: &[u8], prefix: &[u8], files: &mut BTreeSet<CString>) {
    if let Some(path) = path.strip_prefix(prefix).filter(|path| !path.is_empty())
    {
        files.insert(CString::new(path).expect("records end at NUL"));
    }
}

/// `None` for a malformed record.
fn add_diff(
    mut output: &[u8],
    prefix: &[u8],
    files: &mut BTreeSet<CString>,
) -> Option<()> {
    while let Some((path, complete)) = record(&mut output, 0) {
        complete.then_some(())?;
        add(path, prefix, files);
    }
    Some(())
}

/// Records are `XY path`. After a rename or copy, the next record is the
/// source path. `None` for a malformed record.
fn add_status(
    mut output: &[u8],
    prefix: &[u8],
    files: &mut BTreeSet<CString>,
) -> Option<()> {
    while let Some((entry, complete)) = record(&mut output, 0) {
        let (state, path) = entry.split_at_checked(3)?;
        if !complete || path.is_empty() || state[2] != b' ' {
            return None;
        }
        add(path, prefix, files);
        if state[..2].iter().any(|state| matches!(state, b'R' | b'C')) {
            let (source, complete) = record(&mut output, 0)?;
            if !complete || source.is_empty() {
                return None;
            }
        }
    }
    Some(())
}

#[cfg(test)]
#[path = "git_test.rs"]
mod tests;
