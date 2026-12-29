//! Path normalization and exact-path policy for check_index_coverage.

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rejected {
    /// The path leaves the project or is too long.
    Outside,
    Invalid,
}

/// A repository-relative path, checked without touching the filesystem. The
/// root itself is the empty path. `capacity` counts a terminator.
pub(crate) fn normalize_path(
    input: &[u8],
    allow_root: bool,
    capacity: usize,
) -> Result<Vec<u8>, Rejected> {
    let separator = |byte| matches!(byte, b'/' | b'\\');
    if input.is_empty()
        || input.len() >= capacity
        || separator(input[0])
        || (input[0].is_ascii_alphabetic() && input.get(1) == Some(&b':'))
    {
        return Err(Rejected::Outside);
    }

    let mut path = Vec::with_capacity(input.len());
    for part in input.split(|&byte| separator(byte)) {
        match part {
            b"" | b"." => continue,
            b".." => return Err(Rejected::Outside),
            _ if part.iter().any(|&byte| byte < b' ') => {
                return Err(Rejected::Invalid);
            }
            _ => {}
        }
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend(part);
    }
    if path.is_empty() && !allow_root {
        return Err(Rejected::Invalid);
    }
    Ok(path)
}

/// One recorded gap: the path it covers and its kind.
pub(crate) type Gap<'a> = (&'a [u8], &'a [u8]);

/// What is known about one requested path.
pub(crate) struct Evidence<'a> {
    pub(crate) gaps: &'a [Gap<'a>],
    pub(crate) path: &'a [u8],
    pub(crate) recording_status: &'a [u8],
    pub(crate) outside: bool,
    pub(crate) lookup_ok: bool,
    pub(crate) generation_matches: bool,
    pub(crate) exact_path_verified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    OutsideProject,
    Unavailable,
    Unusable,
    Partial,
    Excluded,
    Skipped,
    UnresolvedCalls,
    NoRecordedIssue,
}

impl Status {
    #[cfg(feature = "native-engine-abi")]
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::OutsideProject => "outside_project",
            Self::Unavailable => "coverage_unavailable",
            Self::Unusable => "unusable",
            Self::Partial => "partial",
            Self::Excluded => "excluded",
            Self::Skipped => "skipped",
            Self::UnresolvedCalls => "unresolved_calls",
            Self::NoRecordedIssue => "no_recorded_issue",
        }
    }

    pub(crate) fn recommendation(self, content_current: bool) -> &'static str {
        if !content_current {
            return "read_source_and_reindex";
        }
        match self {
            Self::Partial => "read_ranges_and_verify_scope",
            Self::UnresolvedCalls => "read_source_and_verify_calls",
            Self::Unusable | Self::Skipped => "read_source_directly",
            Self::Excluded => "read_source_or_change_ignore_rules",
            Self::NoRecordedIssue => "use_graph_with_best_effort_caveat",
            Self::OutsideProject | Self::Unavailable => {
                "read_source_and_reindex"
            }
        }
    }
}

fn row_status(kind: &[u8]) -> Option<(u8, Status)> {
    match kind {
        b"parse_unusable" => Some((0, Status::Unusable)),
        b"parse_partial" => Some((0, Status::Partial)),
        kind if kind.starts_with(b"not_indexed") => Some((1, Status::Excluded)),
        b"unresolved_calls" => Some((3, Status::UnresolvedCalls)),
        b"" => None,
        _ => Some((2, Status::Skipped)),
    }
}

impl Evidence<'_> {
    pub(crate) fn status(&self) -> Status {
        if self.outside {
            return Status::OutsideProject;
        }
        if !self.lookup_ok {
            return Status::Unavailable;
        }
        let has_exact = self.gaps.iter().any(|(path, _)| *path == self.path);
        // Prefer exact rows to ancestor rows. Among the rows under
        // consideration, min_by_key keeps the first row in each priority.
        let best_row = self
            .gaps
            .iter()
            .filter(|(path, _)| !has_exact || *path == self.path)
            .filter_map(|(_, kind)| row_status(kind))
            .min_by_key(|(priority, _)| *priority);
        if let Some((_, status)) = best_row {
            status
        } else if self.generation_matches
            && (self.recording_status == b"complete"
                || (self.exact_path_verified
                    && self.recording_status == b"truncated"))
        {
            Status::NoRecordedIssue
        } else {
            Status::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_path_bytes() {
        type Case = (&'static [u8], bool, Result<&'static [u8], Rejected>);
        let cases: &[Case] = &[
            (b"./src\\x\xff.py//", false, Ok(b"src/x\xff.py")),
            (b"./.", true, Ok(b"")),
            (b".", false, Err(Rejected::Invalid)),
            (b"src/bad\x1f.py", false, Err(Rejected::Invalid)),
            (b"src/../file.py", false, Err(Rejected::Outside)),
            (b"C:relative.py", false, Err(Rejected::Outside)),
            (b"\\\\host\\repo", false, Err(Rejected::Outside)),
            (b"", true, Err(Rejected::Outside)),
        ];
        for (input, allow_root, expected) in cases {
            let actual = normalize_path(input, *allow_root, 32);
            assert_eq!(
                actual.as_deref(),
                expected.as_ref().map(|path| *path),
                "{input:?}"
            );
        }
        assert_eq!(normalize_path(b"./x", false, 3), Err(Rejected::Outside));
        assert_eq!(normalize_path(b"ab", false, 3), Ok(b"ab".to_vec()));
    }

    const PATH: &[u8] = b"src/file.rs";

    fn evidence<'a>(gaps: &'a [Gap<'a>]) -> Evidence<'a> {
        Evidence {
            gaps,
            path: PATH,
            recording_status: b"complete",
            outside: false,
            lookup_ok: true,
            generation_matches: true,
            exact_path_verified: true,
        }
    }

    #[test]
    fn exact_rows_hide_ancestors_and_keep_their_order_within_a_priority() {
        let rows: [Gap<'_>; 2] =
            [(b"src", b"not_indexed_dir"), (PATH, b"unresolved_calls")];
        assert_eq!(evidence(&rows).status(), Status::UnresolvedCalls);

        let rows: [Gap<'_>; 3] = [
            (PATH, b"not_indexed_file"),
            (PATH, b"parse_partial"),
            (PATH, b"parse_unusable"),
        ];
        assert_eq!(evidence(&rows).status(), Status::Partial);
        assert_eq!(evidence(&[rows[2], rows[1]]).status(), Status::Unusable);
    }

    #[test]
    fn a_truncated_recording_requires_exact_verified_content() {
        let mut path = evidence(&[]);
        assert_eq!(path.status(), Status::NoRecordedIssue);

        path.recording_status = b"truncated";
        assert_eq!(path.status(), Status::NoRecordedIssue);
        path.exact_path_verified = false;
        assert_eq!(path.status(), Status::Unavailable);

        path.recording_status = b"unknown";
        path.exact_path_verified = true;
        assert_eq!(path.status(), Status::Unavailable);

        path.recording_status = b"complete";
        path.generation_matches = false;
        assert_eq!(path.status(), Status::Unavailable);
    }

    #[test]
    fn existing_rows_survive_stale_metadata_but_freshness_changes_the_action() {
        let rows: [Gap<'_>; 1] = [(b"src", b"not_indexed_dir")];
        let mut path = evidence(&rows);
        path.generation_matches = false;
        assert_eq!(path.status(), Status::Excluded);
        assert_eq!(
            path.status().recommendation(true),
            "read_source_or_change_ignore_rules"
        );
        assert_eq!(
            path.status().recommendation(false),
            "read_source_and_reindex"
        );
        path.lookup_ok = false;
        assert_eq!(path.status(), Status::Unavailable);
        path.outside = true;
        assert_eq!(path.status(), Status::OutsideProject);
    }
}
