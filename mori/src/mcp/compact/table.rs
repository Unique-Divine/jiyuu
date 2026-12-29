use super::{header, numeric, quoted, text};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fmt::Write;

pub(crate) struct Table<'a> {
    pub key: &'a [u8],
    pub rows: i32,
    pub cols: &'a [&'a [u8]],
    pub cells: &'a [Option<&'a [u8]>],
    pub strings: &'a [bool],
    pub prefixes: &'a [bool],
}

fn units(s: &str) -> usize {
    let mut bytes = s.as_bytes();
    let mut count = 0;
    while let Some(&first) = bytes.first() {
        let same: fn(&u8) -> bool = match first {
            b'0'..=b'9' => u8::is_ascii_digit,
            b'a'..=b'z' | b'A'..=b'Z' | 128..=255 => {
                |b| b.is_ascii_alphabetic() || !b.is_ascii()
            }
            9..=13 | 32 => |b| matches!(b, 9..=13 | 32),
            _ => {
                bytes = &bytes[1..];
                count += 1;
                continue;
            }
        };
        let end = bytes.iter().position(|b| !same(b)).unwrap_or(bytes.len());
        count += if first.is_ascii_digit() {
            end.div_ceil(3)
        } else {
            1
        };
        bytes = &bytes[end..];
    }
    count
}

fn boundary(bytes: &[u8]) -> usize {
    let mut end = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' | b'/' | b'\\' => end = i + 1,
            b':' if bytes.get(i + 1) == Some(&b':') => {
                i += 1;
                end = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    end
}

fn bare(value: &[u8]) -> Option<&str> {
    let s = str::from_utf8(value).ok()?;
    (s.len() >= 12
        && !numeric(s)
        && !s.bytes().any(|b| b <= 32 || b == 127 || b == b'"'))
    .then_some(s)
}

fn longest(value: &str, refs: &[&str]) -> Option<usize> {
    refs.iter()
        .enumerate()
        .filter(|(_, p)| value.starts_with(**p))
        .max_by_key(|(_, p)| p.len())
        .map(|(i, _)| i)
}

fn literal(out: &mut String, raw: &[u8]) {
    if let Some(rest) = raw.strip_prefix(b"@")
        && rest.first().is_some_and(u8::is_ascii_digit)
        && rest.iter().find(|b| !b.is_ascii_digit()) == Some(&b'+')
    {
        let _ = quoted(out, raw, "");
    } else {
        text(out, raw, false);
    }
}

impl Table<'_> {
    fn string(&self, i: usize) -> bool {
        self.strings
            .get(i % self.cols.len())
            .copied()
            .unwrap_or(true)
    }
    fn prefixable(&self, i: usize) -> bool {
        self.string(i) && self.prefixes.get(i % self.cols.len()) == Some(&true)
    }

    fn directory(&self) -> Vec<&str> {
        if self.prefixes.is_empty() || self.rows < 3 || self.cells.len() > 8192 {
            return vec![];
        }
        let mut values: Vec<_> = self
            .cells
            .iter()
            .enumerate()
            .filter(|(i, _)| self.prefixable(*i))
            .filter_map(|(_, v)| bare((*v)?))
            .collect();
        let mut seeds = values[..values.len().min(1024)].to_vec();
        seeds.sort_unstable();
        let mut prefixes = BTreeSet::new();
        for pair in seeds.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            let len = left
                .bytes()
                .zip(right.bytes())
                .take(16384)
                .take_while(|(a, b)| a == b)
                .count();
            if left == right && len == left.len() {
                prefixes.insert(left);
            }
            let end = boundary(&left.as_bytes()[..len]);
            if end >= 12 && prefixes.len() < 512 {
                prefixes.insert(&left[..end]);
            }
            if prefixes.len() == 512 {
                break;
            }
        }
        values.retain(|s| !s.starts_with("@bytes:") && !s.starts_with("@utf8:"));
        values.sort_unstable();
        let mut scored = Vec::new();
        for p in prefixes {
            let start = values.partition_point(|v| *v < p);
            let count = values[start..].partition_point(|v| v.starts_with(p));
            let score = (count * (p.len() - 5)).saturating_sub(p.len() + 12);
            if count >= 3 && score > 0 {
                scored.push((Reverse(score), Reverse(p.len()), p));
            }
        }
        scored.sort_unstable();
        let selected: Vec<_> =
            scored.iter().take(16).map(|item| item.2).collect();
        let mut uses = [0; 16];
        for value in values {
            if let Some(i) = longest(value, &selected) {
                uses[i] += 1;
            }
        }
        selected
            .into_iter()
            .enumerate()
            .filter_map(|(i, p)| (uses[i] >= 3).then_some(p))
            .collect()
    }

    fn render(&self, refs: &[&str]) -> String {
        let mut out = String::new();
        if !refs.is_empty() {
            header(
                &mut out,
                &[self.key, b"_refs"].concat(),
                refs.len() as i32,
                &[b"id", b"prefix"],
            );
            for (i, p) in refs.iter().enumerate() {
                let _ = write!(out, "  {i} ");
                literal(&mut out, p.as_bytes());
                out.push('\n');
            }
            text(&mut out, &[self.key, b"_ref_rule"].concat(), true);
            out.push_str(": @N+suffix=prefix+suffix\n");
        }
        header(&mut out, self.key, self.rows, self.cols);
        for row in 0..self.rows as usize {
            out.push_str("  ");
            for col in 0..self.cols.len() {
                if col > 0 {
                    out.push(' ');
                }
                let value = self.cells[row * self.cols.len() + col];
                let bytes = value.unwrap_or_default();
                if !self.string(col) {
                    out.push_str(&String::from_utf8_lossy(
                        value.unwrap_or(b"null"),
                    ));
                } else if refs.is_empty() {
                    text(&mut out, bytes, false);
                } else if self.prefixable(col)
                    && let Some(s) = bare(bytes)
                    && !s.starts_with("@bytes:")
                    && !s.starts_with("@utf8:")
                    && let Some(id) = longest(s, refs)
                {
                    let _ = write!(out, "@{id}+{}", &s[refs[id].len()..]);
                } else {
                    literal(&mut out, bytes);
                }
            }
            out.push('\n');
        }
        out
    }

    pub(crate) fn output(&self) -> String {
        let plain = self.render(&[]);
        let refs = self.directory();
        if refs.is_empty() {
            return plain;
        }
        let compact = self.render(&refs);
        let saved = plain.len().saturating_sub(compact.len());
        if saved >= 64
            && saved * 100 >= plain.len() * 15
            && units(&compact) * 100 <= units(&plain) * 99
        {
            compact
        } else {
            plain
        }
    }
}

#[test]
fn reference_literals_preserve_c_escaping_only_with_a_directory() {
    let table = Table {
        key: b"projects",
        cols: &[b"name"],
        rows: 5,
        cells: &[
            Some(b"@123+\xff"),
            Some(b"@0+\xc3\xa9\x80"),
            Some(b"@+\xfe"),
            Some(b"@1+abc"),
            Some(b"@2\xff"),
        ],
        strings: &[true],
        prefixes: &[false],
    };
    let rows = |s: String| s.split_once("(cols: name)\n").unwrap().1.to_owned();
    assert_eq!(
        rows(table.render(&["/root/"])),
        concat!(
            "  \"@123+\\u00ff\"\n",
            "  \"@0+é\\u0080\"\n",
            "  @bytes:402bfe\n  \"@1+abc\"\n  @bytes:4032ff\n"
        )
    );
    assert_eq!(
        rows(table.render(&[])),
        concat!(
            "  @bytes:403132332bff\n  @bytes:40302bc3a980\n",
            "  @bytes:402bfe\n  @1+abc\n  @bytes:4032ff\n"
        )
    );
}
