//! Cursors `d1.<stream>.<snapshot>.<query hash>.<offset>`.
//!
//! A cursor continues one list of one answer. It is refused once the question
//! or the state of the repository and the graph differs.

use std::ffi::{CStr, c_int};

const UNRECOGNIZED: &CStr = c"invalid_cursor: unrecognized detect_changes cursor — rerun without the cursor";
const OTHER_QUERY: &CStr = c"cursor_params_mismatch: detect_changes cursor belongs to different semantic arguments — rerun without the cursor";
const OTHER_SNAPSHOT: &CStr = c"snapshot_changed: commits, worktree, or graph changed since this cursor was issued — rerun detect_changes without the cursor";

/// The FNV-1a hash of the arguments that decide the answer. Page sizes are not
/// part of it.
#[derive(Clone, Copy)]
pub(super) struct QueryHash(u64);

impl QueryHash {
    pub(super) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(super) fn add(&mut self, text: &[u8]) {
        for byte in text {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
}

pub(super) struct Cursors<'a> {
    pub(super) snapshot: &'a str,
    pub(super) query: QueryHash,
}

impl Cursors<'_> {
    pub(super) fn encode(&self, stream: char, offset: usize) -> String {
        let Self { snapshot, query } = self;
        format!("d1.{stream}.{snapshot}.{:016x}.{offset}", query.0)
    }

    /// The offset in `token`.
    pub(super) fn decode(
        &self,
        stream: char,
        token: &CStr,
    ) -> Result<c_int, &'static CStr> {
        let (snapshot, query, offset) =
            fields(token.to_bytes(), stream).ok_or(UNRECOGNIZED)?;
        if query != self.query.0 {
            return Err(OTHER_QUERY);
        }
        if snapshot != self.snapshot.as_bytes() {
            return Err(OTHER_SNAPSHOT);
        }
        Ok(offset)
    }
}

fn fields(token: &[u8], stream: char) -> Option<(&[u8], u64, c_int)> {
    let mut parts = token
        .strip_prefix(format!("d1.{stream}.").as_bytes())?
        .splitn(3, |byte| *byte == b'.');
    let mut hex = |digits| {
        parts.next().filter(|part| {
            part.len() == digits && part.iter().all(u8::is_ascii_hexdigit)
        })
    };
    let snapshot = hex(32)?;
    let query = std::str::from_utf8(hex(16)?).ok()?;
    let query = u64::from_str_radix(query, 16).ok()?;
    // As strtol: leading white space and a plus sign are accepted.
    let offset = std::str::from_utf8(parts.next()?).ok()?;
    let offset =
        offset.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let offset = offset.parse().ok().filter(|offset| *offset > 0)?;
    Some((snapshot, query, offset))
}

#[cfg(test)]
#[path = "cursor_test.rs"]
mod tests;
