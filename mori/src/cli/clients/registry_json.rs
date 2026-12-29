use super::registry::{AgentClientId, AgentEdit};

const KEY: &str = "codebase-memory-mcp";

struct Scanner<'a> {
    text: &'a [u8],
    pos: usize,
}

type ScanResult<T> = Result<T, ()>;

impl<'a> Scanner<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn skip_space(&mut self) -> ScanResult<()> {
        loop {
            while self.peek().is_some_and(|ch| ch.is_ascii_whitespace()) {
                self.pos += 1;
            }
            match self.text.get(self.pos..self.pos + 2) {
                Some(b"//") => {
                    while self.peek().is_some_and(|ch| ch != b'\n') {
                        self.pos += 1;
                    }
                }
                Some(b"/*") => {
                    let end = self.text[self.pos + 2..]
                        .windows(2)
                        .position(|pair| pair == b"*/")
                        .ok_or(())?;
                    self.pos += end + 4;
                }
                _ => return Ok(()),
            }
        }
    }

    fn take(&mut self, expected: u8) -> ScanResult<()> {
        if self.peek() != Some(expected) {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    fn string(&mut self) -> ScanResult<&'a [u8]> {
        let quote = self.peek().ok_or(())?;
        self.pos += 1;
        let start = self.pos;
        while let Some(ch) = self.peek() {
            self.pos += 1;
            if ch == quote {
                return Ok(&self.text[start..self.pos - 1]);
            }
            if ch == b'\\' {
                if self.peek().is_none() {
                    return Err(());
                }
                self.pos += 1;
            } else if ch < 0x20 {
                return Err(());
            }
        }
        Err(())
    }

    fn key(&mut self) -> ScanResult<&'a [u8]> {
        if matches!(self.peek(), Some(b'"' | b'\'')) {
            return self.string();
        }
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || b"_$-".contains(&ch))
        {
            self.pos += 1;
        }
        (self.pos != start)
            .then(|| &self.text[start..self.pos])
            .ok_or(())
    }

    fn value(&mut self, depth: usize) -> ScanResult<()> {
        self.skip_space()?;
        if depth > 64 {
            return Err(());
        }
        match self.peek() {
            Some(b'{') => self.container(b'{', depth, None).map(|_| ()),
            Some(b'[') => self.container(b'[', depth, None).map(|_| ()),
            Some(b'"' | b'\'') => self.string().map(|_| ()),
            _ => {
                let start = self.pos;
                while self.peek().is_some_and(|ch| {
                    !ch.is_ascii_whitespace() && !b",]}".contains(&ch)
                }) {
                    self.pos += 1;
                }
                (self.pos != start).then_some(()).ok_or(())
            }
        }
    }

    fn container(
        &mut self,
        open: u8,
        depth: usize,
        lookup: Option<&str>,
    ) -> ScanResult<Option<&'a [u8]>> {
        if depth >= 64 {
            return Err(());
        }
        let close = if open == b'{' { b'}' } else { b']' };
        self.take(open)?;
        self.skip_space()?;
        let mut found = None;
        while self.peek() != Some(close) {
            let key = if open == b'{' {
                let key = self.key()?;
                self.skip_space()?;
                self.take(b':')?;
                self.skip_space()?;
                Some(key)
            } else {
                None
            };
            let start = self.pos;
            self.value(depth + 1)?;
            if key
                .zip(lookup)
                .is_some_and(|(key, lookup)| key_equals(key, lookup))
            {
                if found.is_some() {
                    return Err(());
                }
                found = Some(&self.text[start..self.pos]);
            }
            self.skip_space()?;
            if self.peek() == Some(close) {
                break;
            }
            self.take(b',')?;
            self.skip_space()?;
        }
        self.take(close)?;
        Ok(found)
    }
}

fn key_equals(mut key: &[u8], lookup: &str) -> bool {
    for expected in lookup.bytes() {
        let Some((&byte, rest)) = key.split_first() else {
            return false;
        };
        key = rest;
        let actual = if byte == b'\\' {
            let Some((&escape, rest)) = key.split_first() else {
                return false;
            };
            key = rest;
            match escape {
                b'u' | b'x' => {
                    let count = if escape == b'u' { 4 } else { 2 };
                    let Some(digits) = key.get(..count) else {
                        return false;
                    };
                    key = &key[count..];
                    let Ok(digits) = std::str::from_utf8(digits) else {
                        return false;
                    };
                    let Ok(value) = u8::from_str_radix(digits, 16) else {
                        return false;
                    };
                    value
                }
                b'\\' | b'/' | b'"' | b'\'' => escape,
                _ => return false,
            }
        } else {
            byte
        };
        if expected != actual {
            return false;
        }
    }
    key.is_empty()
}

pub(super) fn section(id: AgentClientId) -> Option<&'static str> {
    match id {
        AgentClientId::Amp => None,
        AgentClientId::VisualStudio => Some("servers"),
        AgentClientId::SourcegraphCody => Some("cody.mcpServers"),
        AgentClientId::Pochi => Some("mcp"),
        _ => Some("mcpServers"),
    }
}

pub(super) fn canonical(id: AgentClientId, binary: &str) -> String {
    use AgentClientId::*;
    let extra = match id {
        GitlabDuo | VisualStudio | Omp => r#", "type": "stdio""#,
        RovoDev => r#", "transport": "stdio""#,
        _ => "",
    };
    format!(
        r#"{{ "command": {}, "args": []{extra} }}"#,
        serde_json::Value::String(binary.to_owned())
    )
}

fn compact(text: &[u8]) -> Vec<u8> {
    let mut scanner = Scanner { text, pos: 0 };
    let mut output = Vec::new();
    while scanner.skip_space().is_ok() && scanner.pos < text.len() {
        let start = scanner.pos;
        if matches!(scanner.peek(), Some(b'"' | b'\'')) {
            if scanner.string().is_err() {
                break;
            }
        } else {
            scanner.pos += 1;
        }
        output.extend_from_slice(&text[start..scanner.pos]);
    }
    output
}

pub(super) fn find_entry<'a>(
    document: &'a [u8],
    section: Option<&str>,
) -> ScanResult<Option<&'a [u8]>> {
    let text = document.strip_prefix(b"\xef\xbb\xbf").unwrap_or(document);
    let mut scanner = Scanner { text, pos: 0 };
    scanner.skip_space()?;
    let root = scanner.container(b'{', 0, Some(section.unwrap_or(KEY)))?;
    scanner.skip_space()?;
    if scanner.pos != text.len() {
        return Err(());
    }
    match (section, root) {
        (Some(_), Some(text)) => {
            Scanner { text, pos: 0 }.container(b'{', 0, Some(KEY))
        }
        _ => Ok(root),
    }
}

pub(super) fn ownership(
    document: &[u8],
    section: Option<&str>,
    canonical: &str,
) -> Result<bool, AgentEdit> {
    match find_entry(document, section).map_err(|_| AgentEdit::Error)? {
        None => Ok(false),
        Some(entry) if compact(entry) == compact(canonical.as_bytes()) => {
            Ok(true)
        }
        Some(_) => Err(AgentEdit::Foreign),
    }
}
