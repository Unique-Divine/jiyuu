//! Render the CLI lifecycle events from structured worker logs.

use std::io::Write;

pub(super) fn enabled(requested: bool, quiet: bool, tty: bool) -> bool {
    !quiet && (requested || tty)
}

pub(super) fn tool_name(name: &[u8]) -> &str {
    let name = &name[..name.len().min(63)];
    if name.is_empty()
        || !name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return "tool";
    }
    std::str::from_utf8(name).unwrap_or("tool")
}

fn field(line: &[u8], key: &str, capacity: usize) -> Option<Vec<u8>> {
    let key_eq = format!("{key}=");
    for (i, _) in line.iter().enumerate() {
        if (i == 0 || line[i - 1] == b' ')
            && line[i..].starts_with(key_eq.as_bytes())
        {
            return Some(
                line[i + key_eq.len()..]
                    .iter()
                    .copied()
                    .take_while(|b| *b != b' ')
                    .take(capacity - 1)
                    .collect(),
            );
        }
    }
    let key = if key == "msg" { "event" } else { key };
    let needle = format!("\"{key}\":");
    for (i, part) in line.windows(needle.len()).enumerate() {
        if part != needle.as_bytes() {
            continue;
        }
        let before = line[..i].iter().rev().find(|b| !matches!(b, b' ' | b'\t'));
        if !matches!(before, Some(b'{' | b',')) {
            continue;
        }
        let mut value = line[i + needle.len()..]
            .iter()
            .copied()
            .skip_while(|b| matches!(b, b' ' | b'\t'));
        if value.next()? != b'"' {
            return None;
        }
        let mut result = Vec::new();
        while result.len() < capacity - 1 {
            match value.next()? {
                b'"' => return Some(result),
                b'\\' => result.push(match value.next()? {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    other => other,
                }),
                byte => result.push(byte),
            }
        }
        return None;
    }
    None
}

fn number(bytes: &[u8]) -> i64 {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0x0b)
        .unwrap_or(bytes.len());
    let bytes = &bytes[start..];
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        Some(b'+') => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut value = 0i64;
    for b in digits.iter().take_while(|b| b.is_ascii_digit()) {
        let digit = i64::from(*b - b'0');
        value = value.saturating_mul(10).saturating_add(if negative {
            -digit
        } else {
            digit
        });
    }
    #[cfg(windows)]
    let value = value.clamp(i32::MIN as i64, i32::MAX as i64);
    value
}

pub(super) struct Progress {
    pending: bool,
    nodes: i32,
    edges: i32,
    preserve_details: bool,
}

impl Progress {
    pub(super) const fn new(preserve_details: bool) -> Self {
        Self {
            pending: false,
            nodes: -1,
            edges: -1,
            preserve_details,
        }
    }

    pub(super) fn finish(&mut self, out: &mut impl Write) {
        self.flush_carriage(out);
        let _ = out.flush();
    }

    fn flush_carriage(&mut self, out: &mut impl Write) {
        if self.pending {
            let _ = out.write_all(b"\n");
            self.pending = false;
        }
    }

    fn passthrough(&mut self, line: &[u8], out: &mut impl Write) {
        self.flush_carriage(out);
        let _ = out.write_all(line);
        if !line.ends_with(b"\n") {
            let _ = out.write_all(b"\n");
        }
        let _ = out.flush();
    }

    pub(super) fn render(&mut self, line: &[u8], out: &mut impl Write) {
        let get = |key, cap| field(line, key, cap);
        match get("level", 32).as_deref() {
            Some(b"warn" | b"error") => {
                self.passthrough(line, out);
                return;
            }
            Some(b"debug") if self.preserve_details => {
                self.passthrough(line, out);
                return;
            }
            Some(b"info") => {}
            _ => return,
        }
        match get("msg", 64).as_deref() {
            Some(b"pipeline.discover") => {
                if let Some(files) = get("files", 32) {
                    let _ = out.write_all(b"  Discovering files (");
                    let _ = out.write_all(&files);
                    let _ = out.write_all(b" found)\n");
                } else {
                    let _ = out.write_all(b"  Discovering files...\n");
                }
            }
            Some(b"pipeline.route") => {
                let _ = out.write_all(
                    if get("path", 32).as_deref() == Some(b"incremental") {
                        b"  Starting incremental index\n"
                    } else {
                        b"  Starting full index\n"
                    },
                );
            }
            Some(b"pass.start") => {
                if get("pass", 64).as_deref() == Some(b"structure") {
                    let _ = out.write_all(b"[1/9] Building file structure\n");
                }
            }
            Some(b"pass.timing") => {
                let Some(pass) = get("pass", 64) else {
                    return;
                };
                self.flush_carriage(out);
                let label = match pass.as_slice() {
                    b"parallel_extract" => "[2/9] Extracting definitions",
                    b"registry_build" => "[3/9] Building registry",
                    b"parallel_resolve" => "[4/9] Resolving calls & edges",
                    b"tests" => "[5/9] Detecting tests",
                    b"httplinks" => "[6/9] Scanning HTTP links",
                    b"githistory_compute" => "[7/9] Analyzing git history",
                    b"configlink" => "[8/9] Linking config files",
                    b"dump" => "[9/9] Writing database",
                    _ => return,
                };
                let _ = writeln!(out, "{label}");
            }
            Some(b"gbuf.dump") => {
                if let Some(nodes) = get("nodes", 32) {
                    self.nodes = number(&nodes) as i32;
                }
                if let Some(edges) = get("edges", 32) {
                    self.edges = number(&edges) as i32;
                }
                return;
            }
            Some(b"pipeline.done") => {
                self.flush_carriage(out);
                if self.nodes >= 0 && self.edges >= 0 {
                    let _ = write!(
                        out,
                        "Done: {} nodes, {} edges",
                        self.nodes, self.edges
                    );
                    if let Some(ms) = get("elapsed_ms", 32) {
                        let _ = out.write_all(b" (");
                        let _ = out.write_all(&ms);
                        let _ = out.write_all(b" ms)");
                    }
                    let _ = out.write_all(b"\n");
                } else {
                    let _ = out.write_all(b"Done.\n");
                }
            }
            Some(b"parallel.extract.progress") => {
                if let (Some(done), Some(total)) =
                    (get("done", 32), get("total", 32))
                {
                    let (d, t) = (number(&done), number(&total));
                    let pct = if t > 0 {
                        (d.wrapping_mul(100) / t) as i32
                    } else {
                        0
                    };
                    let _ =
                        write!(out, "\r  Extracting: {d}/{t} files ({pct}%)");
                    self.pending = true;
                }
            }
            Some(_) if self.preserve_details => self.passthrough(line, out),
            _ => return,
        }
        let _ = out.flush();
    }
}

#[cfg(test)]
#[path = "progress_test.rs"]
mod tests;
