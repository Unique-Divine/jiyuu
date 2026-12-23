//! Cursors of query_graph, which bind one complete result and not only an
//! offset: a query without an order can return its rows in another order while
//! the graph generation stays the same.
//!
//! Token: `q1.<generation>.<params hash>.<result digest>.<offset>.<seal>`
//!
//! The seal rejects an edited token. It is a checksum, not a signature.

use std::ffi::{CStr, c_int};

use sha2::{Digest, Sha256};

const DIGEST_CHARS: usize = 32;
const HASH_CHARS: usize = 16;
const MAX_GENERATION: usize = 95;

const INVALID: &CStr = c"invalid_cursor: unrecognized or modified token — \
re-run the original query without 'cursor'";
const OTHER_QUERY: &CStr = c"cursor_params_mismatch: this cursor was issued \
for a different query/project/graph — pass those arguments unchanged";
const REINDEXED: &CStr = c"stale_cursor: the project was reindexed since this \
cursor was issued — re-run the original query without 'cursor'";

/// A digest over fields with their lengths, so no two inputs collide.
pub(super) struct Hash(Sha256);

impl Hash {
    /// The hashed domain has always included its terminator.
    pub(super) fn new(domain: &CStr) -> Self {
        Self(Sha256::new_with_prefix(domain.to_bytes_with_nul()))
    }

    pub(super) fn byte(&mut self, value: u8) {
        self.0.update([value]);
    }

    pub(super) fn number(&mut self, value: u64) {
        self.0.update(value.to_be_bytes());
    }

    pub(super) fn field(&mut self, value: Option<&[u8]>) {
        self.byte(value.is_some().into());
        if let Some(value) = value {
            self.number(value.len() as u64);
            self.0.update(value);
        }
    }

    /// The first bytes of the digest as `chars` hex digits.
    pub(super) fn hex(self, chars: usize) -> String {
        let digest = self.0.finalize();
        digest[..chars / 2]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// What a cursor must match, apart from the offset.
pub(super) struct Snapshot<'a> {
    pub(super) generation: &'a CStr,
    pub(super) params: String,
}

impl<'a> Snapshot<'a> {
    pub(super) fn new(
        generation: &'a CStr,
        project: &CStr,
        query: &CStr,
        missed: bool,
    ) -> Self {
        let graph = if missed { c"missed" } else { c"code" };
        let mut hash = Hash::new(c"cbm.query_graph.params.v1");
        for field in [project, query, graph] {
            hash.field(Some(field.to_bytes()));
        }
        Self {
            generation,
            params: hash.hex(HASH_CHARS),
        }
    }

    /// Only an index with a generation can tell that a cursor is stale.
    pub(super) fn has_cursors(&self) -> bool {
        !self.generation.is_empty() && self.generation != c"legacy"
    }

    pub(super) fn token(&self, result: &str, offset: usize) -> String {
        let generation = self.generation.to_bytes();
        let seal = seal(generation, &self.params, result.as_bytes(), offset);
        let generation = String::from_utf8_lossy(generation);
        format!("q1.{generation}.{}.{result}.{offset}.{seal}", self.params)
    }

    /// Check every part that does not need the result.
    pub(super) fn decode<'t>(
        &self,
        token: &'t CStr,
    ) -> Result<Cursor<'t>, &'static CStr> {
        let (generation, params, cursor) =
            parse(token.to_bytes()).ok_or(INVALID)?;
        if params != self.params {
            return Err(OTHER_QUERY);
        }
        if generation != self.generation.to_bytes() {
            return Err(REINDEXED);
        }
        Ok(cursor)
    }
}

pub(super) struct Cursor<'a> {
    pub(super) result: &'a [u8],
    pub(super) offset: usize,
}

/// The digest of a complete result, as a cursor names it.
pub(super) fn result_digest(hash: Hash) -> String {
    hash.hex(DIGEST_CHARS)
}

fn seal(
    generation: &[u8],
    params: &str,
    result: &[u8],
    offset: usize,
) -> String {
    let params = u64::from_str_radix(params, 16).expect("16 hex digits");
    let mut hash = Hash::new(c"cbm.query_graph.cursor.v1");
    hash.field(Some(generation));
    hash.number(params);
    hash.field(Some(result));
    hash.number(offset as u64);
    hash.hex(HASH_CHARS)
}

fn is_hex(text: &[u8], len: usize) -> bool {
    text.len() == len && text.iter().all(u8::is_ascii_hexdigit)
}

/// Read an offset as `strtol` did: spaces and a plus sign may come first.
fn offset(text: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(text).ok()?;
    let digits =
        text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let digits = digits.strip_prefix('+').unwrap_or(digits);
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let offset: c_int = digits.parse().ok()?;
    (offset > 0).then_some(offset as usize)
}

/// Split a token whose seal fits its parts.
fn parse(token: &[u8]) -> Option<(&[u8], String, Cursor<'_>)> {
    let mut parts = token.strip_prefix(b"q1.")?.splitn(5, |byte| *byte == b'.');
    let mut part = || parts.next();
    let (generation, params, result) = (part()?, part()?, part()?);
    let (offset, sealed) = (offset(part()?)?, part()?);
    if !(1..=MAX_GENERATION).contains(&generation.len())
        || !is_hex(params, HASH_CHARS)
        || !is_hex(result, DIGEST_CHARS)
    {
        return None;
    }
    let params = String::from_utf8_lossy(params).to_ascii_lowercase();
    if sealed != seal(generation, &params, result, offset).as_bytes() {
        return None;
    }
    Some((generation, params, Cursor { result, offset }))
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;

    use super::*;

    #[test]
    fn only_an_unchanged_token_of_the_same_query_decodes() {
        let snapshot = Snapshot::new(c"0123-7", c"shop", c"RETURN 1", false);
        assert!(snapshot.has_cursors());
        let result = "0123456789abcdef0123456789abcdef";
        let token = snapshot.token(result, 40);
        let decode = |snapshot: &Snapshot<'_>, token: &str| {
            let token = CString::new(token).unwrap();
            snapshot.decode(&token).map(|cursor| cursor.offset)
        };
        assert_eq!(decode(&snapshot, &token), Ok(40));
        for spelled in [" 40", "+40", "\t040"] {
            let token = token.replace(".40.", &format!(".{spelled}."));
            assert_eq!(decode(&snapshot, &token), Ok(40), "{spelled:?}");
        }
        for changed in ["41", "-40", "", "4 0", "40 ", "2147483648", "+-40"] {
            let token = token.replace(".40.", &format!(".{changed}."));
            assert_eq!(decode(&snapshot, &token), Err(INVALID), "{changed:?}");
        }
        let other = Snapshot::new(c"0123-7", c"shop", c"RETURN 1", true);
        assert_eq!(decode(&other, &token), Err(OTHER_QUERY));
        let later = Snapshot::new(c"0123-8", c"shop", c"RETURN 1", false);
        assert_eq!(decode(&later, &token), Err(REINDEXED));
    }
}
