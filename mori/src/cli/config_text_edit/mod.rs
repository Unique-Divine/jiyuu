//! Byte-preserving edits for managed instruction blocks and owned documents.

use std::io;
use std::path::Path;

#[path = "file.rs"]
pub(crate) mod file;
#[cfg(test)]
#[path = "test_hooks.rs"]
mod test_hooks;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;

use file::{Snapshot, Target};

pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_MARKER_BYTES: usize = 4096;
const MAX_PATH_BYTES: usize = 32768;
const BOM: &str = "\u{feff}";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ownership {
    Owned,
    Foreign,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn text(bytes: &[u8], allow_bom: bool) -> io::Result<&str> {
    let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    if bytes.len() > MAX_BYTES {
        return Err(invalid("text exceeds the document limit"));
    }
    let body = if allow_bom {
        text.strip_prefix(BOM).unwrap_or(text)
    } else {
        text
    };
    for (offset, ch) in body.char_indices() {
        match ch {
            '\r' if body.as_bytes().get(offset + 1) == Some(&b'\n') => {}
            '\t' | '\n' => {}
            '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{feff}' => {
                return Err(invalid("disallowed character in text"));
            }
            _ => {}
        }
    }
    Ok(text)
}

/// A path in a printed line. The C `printf` wrote a path byte for byte, so
/// two directories that differ in a byte that is not UTF-8 print apart.
/// Each such byte is formatted as NUL and two hex digits, which no path
/// holds, and [`marked_bytes`] turns the mark back where the text is written.
/// The text of a path with such a byte is refused by the JSON, TOML and
/// YAML editors, as the C ones refused the path itself.
pub(crate) struct Shown<'a>(&'a std::path::Path);

pub(crate) fn shown(path: &(impl AsRef<std::path::Path> + ?Sized)) -> Shown<'_> {
    Shown(path.as_ref())
}

impl std::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A Windows path is text; one that is not prints as it always has.
        if cfg!(windows) {
            return std::fmt::Display::fmt(&self.0.display(), f);
        }
        f.write_str(&marked_text(self.0.as_os_str().as_encoded_bytes()))
    }
}

/// `bytes` as text, each byte that is not UTF-8 marked.
pub(crate) fn marked_text(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        for byte in chunk.invalid() {
            let _ = write!(text, "\0{byte:02x}");
        }
    }
    text
}

/// A path that is not UTF-8 as [`shown`] prints it, from at most `max` of
/// its bytes. The cut is made before the marks are written, so it never
/// falls inside one and a mark does not count three times.
pub(crate) fn shown_within(path: &Path, max: usize) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        marked_text(&bytes[..bytes.len().min(max)])
    }
    #[cfg(not(unix))]
    {
        let text = path.display().to_string();
        let mut end = text.len().min(max);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_owned()
    }
}

/// The bytes of formatted text, with every [`Shown`] mark turned back into
/// the path byte it stands for.
pub(crate) fn marked_bytes(text: &str) -> std::borrow::Cow<'_, [u8]> {
    if !text.contains('\0') {
        return text.as_bytes().into();
    }
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        rest = tail;
        let byte = (first == 0)
            .then(|| tail.get(..2))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match byte {
            Some(byte) => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            None => bytes.push(first),
        }
    }
    bytes.into()
}

/// A config file path as every entry point accepts it.
pub(crate) fn config_path(value: &[u8]) -> io::Result<&Path> {
    if value.is_empty() || value.len() > MAX_PATH_BYTES || value.contains(&b'\n')
    {
        return Err(invalid("invalid path"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        // File names can contain arbitrary bytes. Validate the Unicode
        // portions for the same control characters the text editor rejects.
        for chunk in value.utf8_chunks() {
            text(chunk.valid().as_bytes(), false)?;
        }
        Ok(Path::new(std::ffi::OsStr::from_bytes(value)))
    }
    #[cfg(windows)]
    {
        Ok(Path::new(single_line(value, MAX_PATH_BYTES)?))
    }
}

fn single_line(bytes: &[u8], limit: usize) -> io::Result<&str> {
    if bytes.is_empty() || bytes.len() > limit || bytes.contains(&b'\n') {
        return Err(invalid("invalid path or marker"));
    }
    text(bytes, false)
}

pub(crate) struct Markers<'a> {
    begin: &'a str,
    end: &'a str,
}

struct MarkerLine {
    start: usize,
    text_end: usize,
    full_end: usize,
}

impl<'a> Markers<'a> {
    pub(crate) fn new(begin: &'a [u8], end: &'a [u8]) -> io::Result<Self> {
        let begin = single_line(begin, MAX_MARKER_BYTES)?;
        let end = single_line(end, MAX_MARKER_BYTES)?;
        if begin.contains(end) || end.contains(begin) {
            return Err(invalid("managed markers contain one another"));
        }
        Ok(Self { begin, end })
    }

    fn region(
        &self,
        document: &str,
    ) -> io::Result<Option<(MarkerLine, MarkerLine)>> {
        let body = document.strip_prefix(BOM).unwrap_or(document);
        let mut offset = document.len() - body.len();
        let mut begin = None;
        let mut end = None;
        for line in body.split_inclusive('\n') {
            let bare = line
                .strip_suffix("\r\n")
                .or_else(|| line.strip_suffix('\n'))
                .unwrap_or(line);
            let marker = MarkerLine {
                start: offset,
                text_end: offset + bare.len(),
                full_end: offset + line.len(),
            };
            offset = marker.full_end;
            if bare == self.begin && begin.is_none() {
                begin = Some(marker);
            } else if bare == self.end && end.is_none() {
                end = Some(marker);
            }
        }
        // A marker anywhere outside its standalone line is ambiguous.
        if body.matches(self.begin).take(2).count()
            != usize::from(begin.is_some())
            || body.matches(self.end).take(2).count()
                != usize::from(end.is_some())
        {
            return Err(invalid("duplicate or inline managed marker"));
        }
        match (begin, end) {
            (None, None) => Ok(None),
            (Some(begin), Some(end)) if begin.start < end.start => {
                Ok(Some((begin, end)))
            }
            _ => Err(invalid("unpaired or reversed managed markers")),
        }
    }

    fn upsert(
        &self,
        document: &str,
        owned: &str,
        limit: usize,
    ) -> io::Result<String> {
        if owned.contains(self.begin) || owned.contains(self.end) {
            return Err(invalid("owned text contains a managed marker"));
        }
        let (prefix, separator, eol, trailing, suffix) =
            match self.region(document)? {
                Some((begin, end)) => (
                    &document[..begin.start],
                    "",
                    &document[begin.text_end..begin.full_end],
                    &document[end.text_end..end.full_end],
                    &document[end.full_end..],
                ),
                None => {
                    let eol = match document.find('\n') {
                        Some(at) if document[..at].ends_with('\r') => "\r\n",
                        _ => "\n",
                    };
                    let append_line = document.is_empty()
                        || document == BOM
                        || document.ends_with('\n');
                    (
                        document,
                        if append_line { "" } else { eol },
                        eol,
                        if append_line { eol } else { "" },
                        "",
                    )
                }
            };
        let mut updated = String::from(prefix);
        updated.push_str(separator);
        updated.push_str(self.begin);
        updated.push_str(eol);
        for line in owned.lines() {
            updated.push_str(line);
            updated.push_str(eol);
        }
        updated.push_str(self.end);
        updated.push_str(trailing);
        updated.push_str(suffix);
        if updated.len() > limit {
            return Err(invalid("managed document exceeds the requested limit"));
        }
        Ok(updated)
    }

    fn remove(&self, document: &str) -> io::Result<Option<String>> {
        let Some((begin, end)) = self.region(document)? else {
            return Ok(None);
        };
        let mut prefix = &document[..begin.start];
        if end.text_end == document.len() {
            // Upsert adds this separator to an unterminated document.
            prefix = prefix
                .strip_suffix("\r\n")
                .or_else(|| prefix.strip_suffix('\n'))
                .unwrap_or(prefix);
        }
        Ok(Some([prefix, &document[end.full_end..]].concat()))
    }
}

pub(crate) fn upsert(
    path: &Path,
    markers: Markers<'_>,
    owned: &[u8],
    limit: usize,
) -> io::Result<()> {
    if !(1..=MAX_BYTES).contains(&limit) {
        return Err(invalid("invalid document limit"));
    }
    let owned = text(owned, false)?;
    let target = Target::open(path)?;
    let old = target.read()?;
    let updated = markers.upsert(old.text()?, owned, limit)?;
    target.write(&old, updated.as_bytes(), None)
}

pub(crate) fn block_status(
    path: &Path,
    markers: Markers<'_>,
) -> io::Result<Ownership> {
    let old = Target::open(path)?.read()?;
    let document = old.text()?;
    if markers.region(document)?.is_some()
        || document
            .trim_start_matches(BOM)
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        Ok(Ownership::Owned)
    } else {
        Ok(Ownership::Foreign)
    }
}

pub(crate) fn remove_block(path: &Path, markers: Markers<'_>) -> io::Result<()> {
    let target = Target::open(path)?;
    let old = target.read()?;
    if let Some(updated) = markers.remove(old.text()?)? {
        target.write(&old, updated.as_bytes(), None)?;
    }
    Ok(())
}

pub(crate) enum Write<'a> {
    Overwrite,
    IfUnchanged(Option<&'a [u8]>),
}

pub(crate) fn write_document(
    path: &Path,
    current: &[u8],
    rule: Write<'_>,
) -> io::Result<()> {
    text(current, true)?;
    let target = Target::open(path)?;
    let old = target.read()?;
    let allowed = match rule {
        Write::Overwrite => {
            old.text()?;
            true
        }
        Write::IfUnchanged(expected) => {
            old.text()?;
            if let Some(expected) = expected {
                text(expected, true)?;
            }
            old.content() == expected
        }
    };
    if !allowed {
        return Err(invalid("document does not match the write precondition"));
    }
    target.write(&old, current, None)
}

/// A conditional write for a byte-scanning client format. Keep the usual
/// size, control-character and snapshot checks, while accepting non-UTF-8 bytes.
pub(crate) fn write_document_bytes_if_unchanged(
    path: &Path,
    current: &[u8],
    expected: &[u8],
) -> io::Result<()> {
    if std::str::from_utf8(current).is_ok()
        && std::str::from_utf8(expected).is_ok()
    {
        return write_document(
            path,
            current,
            Write::IfUnchanged(Some(expected)),
        );
    }
    for bytes in [current, expected] {
        if bytes.len() > MAX_BYTES {
            return Err(invalid("text exceeds the document limit"));
        }
        for (index, chunk) in bytes.utf8_chunks().enumerate() {
            text(chunk.valid().as_bytes(), index == 0)?;
        }
    }
    let target = Target::open(path)?;
    let old = target.read()?;
    if old.content() != Some(expected) {
        return Err(invalid("document does not match the write precondition"));
    }
    target.write(&old, current, None)
}

fn document_owner(
    old: &Snapshot,
    current: &[u8],
    released: &[&[u8]],
) -> io::Result<Ownership> {
    old.text()?;
    if old.content().is_none_or(|bytes| bytes == current) {
        return Ok(Ownership::Owned);
    }
    for candidate in released {
        text(candidate, true)?;
        if old.content() == Some(candidate) {
            return Ok(Ownership::Owned);
        }
    }
    Ok(Ownership::Foreign)
}

pub(crate) fn document_status(
    path: &Path,
    current: &[u8],
    released: &[&[u8]],
) -> io::Result<Ownership> {
    text(current, true)?;
    document_owner(&Target::open(path)?.read()?, current, released)
}

pub(crate) fn migrate(
    path: &Path,
    current: &[u8],
    released: &[&[u8]],
    mode: Option<u32>,
) -> io::Result<Ownership> {
    if mode.is_some_and(|mode| mode & !0o777 != 0 || mode & 0o400 == 0) {
        return Err(invalid("invalid owned document mode"));
    }
    validate_releases(current, released)?;
    let target = Target::open(path)?;
    let old = target.read()?;
    old.check_mode_owner(mode)?;
    let ownership = document_owner(&old, current, released)?;
    if ownership == Ownership::Owned {
        target.write(&old, current, mode)?;
    }
    Ok(ownership)
}

pub(crate) fn remove_document(
    path: &Path,
    current: &[u8],
    released: &[&[u8]],
) -> io::Result<Ownership> {
    validate_releases(current, released)?;
    let target = Target::open(path)?;
    let old = target.read()?;
    let ownership = document_owner(&old, current, released)?;
    if ownership == Ownership::Owned && old.content().is_some() {
        target.delete(&old)?;
    }
    Ok(ownership)
}

fn validate_releases(current: &[u8], released: &[&[u8]]) -> io::Result<()> {
    for candidate in std::iter::once(current).chain(released.iter().copied()) {
        text(candidate, true)?;
    }
    Ok(())
}
