//! The files a crashed or hung worker still had open, from its marker file.

use std::io::{BufRead, Read};

const LINE_MAX: usize = 4095;
/// Open files the daemon reads from a marker before it gives up on blame.
pub(super) const MAX_OPEN: usize = 65536;
/// Lines between two checks for cancellation.
const CANCEL_INTERVAL: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Suspects {
    Open(Vec<Vec<u8>>),
    /// The marker blames no file, or is unusable.
    Unknown,
    Cancelled,
}

/// The worker writes `S path` when it starts a file and `D path` when it is
/// done. A line it could not finish ends the marker.
pub(super) fn read(
    mut marker: impl BufRead,
    max_open: usize,
    mut cancelled: impl FnMut() -> bool,
) -> Suspects {
    let mut open: Vec<Vec<u8>> = Vec::new();
    for count in 0.. {
        let mut line = Vec::new();
        let complete = marker
            .by_ref()
            .take(LINE_MAX as u64)
            .read_until(b'\n', &mut line)
            .is_ok();
        if !complete || line.is_empty() {
            break;
        }
        if count % CANCEL_INTERVAL == 0 && cancelled() {
            return Suspects::Cancelled;
        }
        if line.pop() != Some(b'\n') || line.contains(&0) {
            break;
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let (&[kind @ (b'S' | b'D'), b' '], path @ [_, ..]) =
            line.split_at(line.len().min(2))
        else {
            continue;
        };
        let known = open.iter().position(|other| other == path);
        match (kind, known) {
            (b'S', None) if open.len() >= max_open => return Suspects::Unknown,
            (b'S', None) => open.push(path.to_vec()),
            (b'D', Some(at)) => {
                open.remove(at);
            }
            _ => {}
        }
    }
    if open.is_empty() {
        Suspects::Unknown
    } else {
        Suspects::Open(open)
    }
}

/// The quarantine line for a path. `None` when the path cannot be one field.
pub(super) fn quarantine_line(path: &[u8], phase: &str) -> Option<Vec<u8>> {
    if path.is_empty() || path.iter().any(|b| matches!(b, b'\r' | b'\n' | b'\t'))
    {
        return None;
    }
    Some([path, b"\t", phase.as_bytes(), b"\n"].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(marker: &[u8]) -> Vec<String> {
        match read(marker, MAX_OPEN, || false) {
            Suspects::Open(paths) => paths
                .into_iter()
                .map(|path| String::from_utf8(path).unwrap())
                .collect(),
            Suspects::Unknown => Vec::new(),
            Suspects::Cancelled => panic!("not cancelled"),
        }
    }

    #[test]
    fn finished_files_are_not_suspects() {
        assert_eq!(
            open(b"S a.c\nS b c.c\r\nS a.c\nD a.c\nD z.c\nS d.c\n"),
            ["b c.c", "d.c"]
        );
        assert!(open(b"S a.c\nD a.c\n").is_empty());
        assert!(open(b"").is_empty());
    }

    #[test]
    fn other_lines_are_skipped_and_a_broken_one_ends_the_marker() {
        assert_eq!(open(b"\nS\nS \nX a\nSa.c\nS a.c\nS b.c"), ["a.c"]);
        assert_eq!(open(b"S a.c\nS b\0.c\nS c.c\n"), ["a.c"]);
        let long = [b"S a.c\nS ", &[b'x'; 5000][..], b"\nS c.c\n"].concat();
        assert_eq!(open(&long), ["a.c"]);
        let fits = [b"S ", &[b'x'; LINE_MAX - 3][..], b"\n"].concat();
        assert_eq!(open(&fits).len(), 1);
    }

    #[test]
    fn cancellation_is_polled_while_reading() {
        let marker = b"S a.c\n".repeat(CANCEL_INTERVAL + 1);
        let mut checks = 0;
        let result = read(&marker[..], MAX_OPEN, || {
            checks += 1;
            checks == 2
        });
        assert_eq!((result, checks), (Suspects::Cancelled, 2));
    }

    #[test]
    fn too_many_open_files_blame_none() {
        let marker = b"S a\nS b\nS c\n";
        assert_eq!(read(&marker[..], 2, || false), Suspects::Unknown);
        assert!(matches!(read(&marker[..], 3, || false), Suspects::Open(_)));
    }

    #[test]
    fn quarantine_refuses_a_path_with_separators() {
        assert_eq!(quarantine_line(b"a b.c", "hang").unwrap(), b"a b.c\thang\n");
        for bad in [&b""[..], b"a\tb", b"a\nb", b"a\rb"] {
            assert_eq!(quarantine_line(bad, "crash"), None);
        }
    }
}
