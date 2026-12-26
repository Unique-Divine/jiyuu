//! Byte offsets refer to the original ADR, including any CRLF pairs.
use std::ops::Range;

fn padding(b: &u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r')
}
fn trim_end(mut text: &[u8], pred: fn(&u8) -> bool) -> &[u8] {
    while text.last().is_some_and(pred) {
        text = &text[..text.len() - 1]
    }
    text
}

// The legacy reader recognizes only canonical sections. It predates the
// fence-aware scanner and uses a fixed 8192-byte buffer per section.
pub fn sections(doc: &[u8]) -> Vec<(&[u8], Vec<u8>)> {
    let mut out: Vec<(&[u8], Vec<u8>)> = Vec::new();
    for line in doc.split(|&b| b == b'\n') {
        if let Some(name) = line
            .strip_prefix(b"## ")
            .map(|s| trim_end(&s[..s.len().min(63)], padding))
            && matches!(
                name,
                b"PURPOSE"
                    | b"STACK"
                    | b"ARCHITECTURE"
                    | b"PATTERNS"
                    | b"TRADEOFFS"
                    | b"PHILOSOPHY"
            )
        {
            if out.len() == 16 {
                break;
            }
            out.push((name, Vec::new()));
        } else if let Some((_, body)) = out.last_mut() {
            if !body.is_empty() && body.len() < 8191 {
                body.push(b'\n')
            }
            if body.len() + line.len() < 8191 {
                body.extend(line)
            }
        }
    }
    for (_, body) in &mut out {
        let len = trim_end(body, |b| matches!(b, b' ' | b'\n')).len();
        body.truncate(len);
        let start = body
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\n'))
            .count();
        body.drain(..start);
    }
    out
}

pub struct Heading<'a> {
    pub name: &'a [u8],
    pub start: usize,
    pub body: Range<usize>,
}
pub fn headings(doc: &[u8]) -> Option<Vec<Heading<'_>>> {
    let mut out: Vec<Heading> = Vec::new();
    let mut fence = None;
    let mut start = 0;
    for raw in doc.split_inclusive(|&b| b == b'\n') {
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let indent = line.iter().take(3).take_while(|&&b| b == b' ').count();
        if let Some(&ch @ (b'~' | b'`')) = line.get(indent) {
            let n = line[indent..].iter().take_while(|&&b| b == ch).count();
            match fence {
                None if n >= 3 => fence = Some((ch, n)),
                Some((c, min))
                    if c == ch
                        && n >= min
                        && line[indent + n..].iter().all(padding) =>
                {
                    fence = None
                }
                _ => {}
            }
        }
        if fence.is_none()
            && let Some(name) = line.strip_prefix(b"## ")
        {
            let name = trim_end(name, padding);
            if !matches!(name.first(), None | Some(b' ' | b'\t')) {
                if let Some(prev) = out.last_mut() {
                    prev.body.end = start;
                }
                out.push(Heading {
                    name,
                    start,
                    body: start + raw.len()..doc.len(),
                })
            }
        }
        start += raw.len();
    }
    fence.is_none().then_some(out)
}

fn newline(b: &u8) -> bool {
    matches!(b, b'\n' | b'\r')
}
pub fn splice(doc: &[u8], name: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    let body = trim_end(body, newline);
    if let Some(h) = headings(doc)?.into_iter().find(|h| h.name == name) {
        let end = h.body.start + trim_end(&doc[h.body.clone()], newline).len();
        return Some([&doc[..h.body.start], body, &doc[end..]].concat());
    }
    let crlf = doc.windows(2).filter(|s| *s == b"\r\n").count();
    let eol: &[u8] = if 2 * crlf > doc.iter().filter(|&&b| b == b'\n').count() {
        b"\r\n"
    } else {
        b"\n"
    };
    let mut out = doc.to_vec();
    let mut tail = doc;
    if !doc.is_empty() {
        for _ in 0..2 {
            if let Some(rest) = tail
                .strip_suffix(b"\r\n")
                .or_else(|| tail.strip_suffix(b"\n"))
                .or_else(|| tail.strip_suffix(b"\r"))
            {
                tail = rest
            } else {
                out.extend(eol)
            }
        }
    }
    out.extend(b"## ");
    out.extend(name);
    out.extend(eol);
    out.extend(body);
    Some(out)
}

pub fn validate(name: &[u8]) -> Result<(), Vec<u8>> {
    let msg: &[u8] = if name.is_empty() {
        b"section name must not be empty"
    } else if name.len() >= 64 {
        b"section name must be shorter than 64 characters"
    } else if name[0] == b'#' {
        return Err([
            b"section name must not start with '#': ".as_slice(),
            name,
        ]
        .concat());
    } else if name.iter().any(newline) {
        b"section name must not contain a line break"
    } else if padding(&name[0]) || padding(&name[name.len() - 1]) {
        return Err([
            b"section name must not start or end with whitespace: '".as_slice(),
            name,
            b"'",
        ]
        .concat());
    } else {
        return Ok(());
    };
    Err(msg.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fenced_and_repeated_headings() {
        let doc = b"~~~\r\n## A\r\n~~~\r\n## A\r\none\r\n\r\n## A\r\ntwo";
        assert_eq!(
            splice(doc, b"A", b"x\n").unwrap(),
            b"~~~\r\n## A\r\n~~~\r\n## A\r\nx\r\n\r\n## A\r\ntwo"
        );
        assert!(headings(b"## A\n~~~\n## B").is_none());
    }
}
