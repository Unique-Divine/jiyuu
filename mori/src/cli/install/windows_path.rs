//! Remove matching user PATH segments while retaining their neighbors verbatim.

fn trim_end(value: &[u16], segment: bool) -> &[u16] {
    let mut end = value.len();
    while end > 0 {
        let last = value[end - 1];
        if last == u16::from(b'/')
            || last == u16::from(b'\\')
            || (segment && (last == u16::from(b' ') || last == u16::from(b'\t')))
        {
            end -= 1;
        } else {
            break;
        }
    }
    &value[..end]
}

pub(super) fn remove_segments(
    existing: &[u16],
    directory: &[u16],
    equal: impl Fn(&[u16], &[u16]) -> bool,
) -> Option<Vec<u16>> {
    let directory = trim_end(directory, false);
    let mut rebuilt = Vec::with_capacity(existing.len());
    let mut removed = false;
    let mut wrote_segment = false;
    let mut rest = existing;
    while !rest.is_empty() {
        let end = rest.iter().position(|&c| c == u16::from(b';'));
        let segment = &rest[..end.unwrap_or(rest.len())];
        let start = segment
            .iter()
            .position(|&c| c != u16::from(b' ') && c != u16::from(b'\t'))
            .unwrap_or(segment.len());
        let trimmed = trim_end(&segment[start..], true);
        if trimmed.len() == directory.len() && equal(trimmed, directory) {
            removed = true;
        } else {
            if wrote_segment {
                rebuilt.push(u16::from(b';'));
            }
            rebuilt.extend(segment);
            wrote_segment = true;
        }
        rest = end.map_or(&[], |index| &rest[index + 1..]);
    }
    removed.then_some(rebuilt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remove(value: &str, directory: &str) -> Option<String> {
        let existing: Vec<u16> = value.encode_utf16().collect();
        let directory: Vec<u16> = directory.encode_utf16().collect();
        let rebuilt = remove_segments(&existing, &directory, |left, right| {
            String::from_utf16_lossy(left).to_lowercase()
                == String::from_utf16_lossy(right).to_lowercase()
        })?;
        Some(String::from_utf16(&rebuilt).unwrap())
    }

    #[test]
    fn cli_uninstall_removes_only_its_own_windows_user_path_entry_issue2117() {
        let directory = r"C:\Users\dev\install_Ωμέγα\bin";
        let other = r"C:\Tools\alpha;C:\Tools\omega";
        assert_eq!(
            remove(&format!("{other};{directory}"), directory).as_deref(),
            Some(other)
        );
        assert_eq!(remove(other, directory), None);
        let middle = format!(r"C:\Tools\alpha;{directory};C:\Tools\omega");
        assert_eq!(remove(&middle, directory).as_deref(), Some(other));
    }

    #[test]
    fn retains_spaces_and_empty_segments_in_unrelated_entries() {
        assert_eq!(
            remove(" a ;; C:\\BIN\\ ;b ", "c:\\bin").as_deref(),
            Some(" a ;;b ")
        );
    }
}
