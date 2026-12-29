//! Trace cursor identity, validation, and paging in canonical (hop, node ID) order.

use std::ffi::CStr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Leg {
    Outbound,
    Inbound,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Watermark {
    pub(crate) hop: i32,
    pub(crate) node_id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CursorError {
    Invalid,
    ParamsMismatch,
    Stale,
    Unsupported,
    MissingWatermark,
}

impl CursorError {
    fn message(self) -> &'static CStr {
        match self {
            Self::Invalid => {
                c"invalid_cursor: unrecognized token — re-run the original query without 'cursor'"
            }
            Self::ParamsMismatch => {
                c"cursor_params_mismatch: this cursor was issued for different arguments — \
                 pass the cursor back with ALL other arguments identical"
            }
            Self::Stale => {
                c"stale_cursor: the project was reindexed since this cursor was issued — \
                 re-run the original query without 'cursor' (node identities changed)"
            }
            Self::Unsupported => {
                c"cursor_unsupported: this project's index predates generation tracking, so cursor \
                 staleness cannot be detected. Re-call with a higher 'limit' instead, or re-index \
                 the project to enable pagination."
            }
            Self::MissingWatermark => {
                c"invalid_cursor: watermark is not present in the selected visible trace leg — \
                 re-run the original query without 'cursor'"
            }
        }
    }
}

/// The arguments a cursor belongs to. An absent string counts as empty.
pub(crate) struct Params<'a> {
    pub(crate) project: &'a CStr,
    pub(crate) function_name: &'a CStr,
    pub(crate) direction: &'a CStr,
    pub(crate) mode: Option<&'a CStr>,
    pub(crate) parameter_name: Option<&'a CStr>,
    pub(crate) depth: i32,
    pub(crate) limit: i32,
    pub(crate) include_tests: bool,
    pub(crate) risk_labels: bool,
    pub(crate) include_evidence: bool,
    pub(crate) include_overrides: bool,
}

fn hash_params<'a>(
    params: &Params,
    edges: impl Iterator<Item = &'a CStr>,
) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    let mut add = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    for field in [
        params.project,
        params.function_name,
        params.direction,
        params.mode.unwrap_or_default(),
        params.parameter_name.unwrap_or_default(),
    ] {
        add(field.to_bytes());
        add(b"|");
    }
    let numbers = format!(
        "{}|{}|{}|{}|{}",
        params.depth,
        u8::from(params.include_tests),
        u8::from(params.risk_labels),
        u8::from(params.include_evidence),
        params.limit
    );
    add(numbers.as_bytes());
    if params.include_overrides {
        add(b"|include_overrides");
    }
    add(b"|edge_types=");
    for kind in edges {
        add(kind.to_bytes());
        add(b";");
    }
    hash
}

#[derive(Clone, Copy)]
struct Cursor {
    leg: Leg,
    watermark: Watermark,
}

fn c_decimal(text: &str) -> &str {
    // strtol and strtoll accept leading ASCII whitespace and optional '+'.
    text.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '\u{b}')
}

impl Cursor {
    fn decode(
        token: &str,
        generation: &str,
        hash: u64,
    ) -> Result<Self, CursorError> {
        let invalid = CursorError::Invalid;
        let mut fields = token.split('.');
        if fields.next() != Some("c1") {
            return Err(invalid);
        }
        let leg = match fields.next() {
            Some("o") => Leg::Outbound,
            Some("i") => Leg::Inbound,
            _ => return Err(invalid),
        };
        let stamp = fields
            .next()
            .filter(|part| !part.is_empty() && part.len() < 96)
            .ok_or(invalid)?;
        let token_hash = fields
            .next()
            .filter(|part| {
                part.len() == 16
                    && part.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or(invalid)?;
        let hop: i32 = c_decimal(fields.next().ok_or(invalid)?)
            .parse()
            .map_err(|_| invalid)?;
        let node_id: i64 = c_decimal(fields.next().ok_or(invalid)?)
            .parse()
            .map_err(|_| invalid)?;
        if fields.next().is_some() || hop < 1 || node_id < 1 {
            return Err(invalid);
        }
        if u64::from_str_radix(token_hash, 16) != Ok(hash) {
            return Err(CursorError::ParamsMismatch);
        }
        if generation != stamp {
            return Err(CursorError::Stale);
        }
        Ok(Self {
            leg,
            watermark: Watermark { hop, node_id },
        })
    }

    fn encode(self, generation: &str, hash: u64) -> String {
        let leg = match self.leg {
            Leg::Outbound => 'o',
            Leg::Inbound => 'i',
        };
        let Watermark { hop, node_id } = self.watermark;
        format!("c1.{leg}.{generation}.{hash:016x}.{hop}.{node_id}")
    }
}

/// The identity of one query, and the row its cursor resumes after.
pub(crate) struct Pagination {
    hash: u64,
    cursor: Option<Cursor>,
}

/// The first row of a page in each leg.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Start {
    pub(crate) outbound: usize,
    pub(crate) inbound: usize,
}

/// The number of rows a page takes from each leg.
pub(crate) struct Page {
    pub(crate) outbound: usize,
    pub(crate) inbound: usize,
    pub(crate) has_more: bool,
    /// The cursor of the next page, when the index can detect a stale one.
    pub(crate) next: Option<String>,
}

/// A stamp that identifies a generation. An old index has none.
fn stamp(generation: &CStr) -> Option<&str> {
    let stamp = generation.to_str().unwrap_or_default();
    (stamp != "legacy").then_some(stamp)
}

fn after_watermark(
    rows: &[Watermark],
    watermark: Watermark,
) -> Result<usize, &'static CStr> {
    rows.binary_search(&watermark)
        .map(|index| index + 1)
        .map_err(|_| CursorError::MissingWatermark.message())
}

impl Pagination {
    /// Check `token` against the query and the generation. `edges` are the
    /// edge types as the client sent them.
    pub(crate) fn decode<'a>(
        params: &Params,
        edges: impl Iterator<Item = &'a CStr>,
        generation: &CStr,
        token: Option<&CStr>,
    ) -> Result<Self, &'static CStr> {
        let hash = hash_params(params, edges);
        let cursor = token
            .filter(|token| !token.is_empty())
            .map(|token| {
                let stamp = stamp(generation).ok_or(CursorError::Unsupported)?;
                let token = token.to_str().map_err(|_| CursorError::Invalid)?;
                Cursor::decode(token, stamp, hash)
            })
            .transpose()
            .map_err(CursorError::message)?;
        Ok(Self { hash, cursor })
    }

    /// Whether the query still requests the leg of the cursor.
    pub(crate) fn fits(&self, outbound: bool, inbound: bool) -> bool {
        self.cursor.is_none_or(|cursor| match cursor.leg {
            Leg::Outbound => outbound,
            Leg::Inbound => inbound,
        })
    }

    pub(crate) fn start(
        &self,
        outbound: &[Watermark],
        inbound: &[Watermark],
    ) -> Result<Start, &'static CStr> {
        Ok(match self.cursor {
            None => Start::default(),
            Some(Cursor {
                leg: Leg::Outbound,
                watermark,
            }) => Start {
                outbound: after_watermark(outbound, watermark)?,
                inbound: 0,
            },
            Some(Cursor {
                leg: Leg::Inbound,
                watermark,
            }) => Start {
                outbound: outbound.len(),
                inbound: after_watermark(inbound, watermark)?,
            },
        })
    }

    /// Up to `budget` rows from `start`, outbound rows first.
    pub(crate) fn page(
        &self,
        generation: &CStr,
        outbound: &[Watermark],
        inbound: &[Watermark],
        start: Start,
        budget: usize,
    ) -> Page {
        let out_rest = &outbound[start.outbound..];
        let in_rest = &inbound[start.inbound..];
        let out_count = out_rest.len().min(budget);
        let in_count = in_rest.len().min(budget - out_count);
        let has_more = out_count < out_rest.len() || in_count < in_rest.len();
        let last = in_rest[..in_count]
            .last()
            .map(|row| (Leg::Inbound, row))
            .or(out_rest[..out_count].last().map(|row| (Leg::Outbound, row)));
        let next = stamp(generation).filter(|_| has_more).zip(last).map(
            |(stamp, (leg, &watermark))| {
                Cursor { leg, watermark }.encode(stamp, self.hash)
            },
        );
        Page {
            outbound: out_count,
            inbound: in_count,
            has_more,
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAMP: &CStr = c"u0001020304050607g4";
    const HASH: u64 = 0x2e36648389ed6960;

    fn params() -> Params<'static> {
        Params {
            project: c"p",
            function_name: c"p.app.run",
            direction: c"both",
            mode: None,
            parameter_name: None,
            depth: 3,
            limit: 2,
            include_tests: false,
            risk_labels: false,
            include_evidence: false,
            include_overrides: false,
        }
    }

    fn hash(params: &Params, edges: &[&CStr]) -> u64 {
        hash_params(params, edges.iter().copied())
    }

    #[test]
    fn cursor_identity_preserves_raw_edge_order_and_overrides() {
        let mut request = params();
        let edges = [c"CALLS", c"IMPORTS"];
        assert_eq!(hash(&request, &edges), HASH);
        assert_eq!(
            hash(&request, &[c"CALLS", c"<non-string>", c"IMPORTS"]),
            0x75e5f6d6908eae5e,
        );
        request.include_overrides = true;
        assert_eq!(hash(&request, &edges), 0x58a2f0a0814c57de);
        assert_ne!(hash(&request, &[c"IMPORTS", c"CALLS"]), 0x58a2f0a0814c57de,);
    }

    const fn row(hop: i32, node_id: i64) -> Watermark {
        Watermark { hop, node_id }
    }

    fn page(
        stamp: &CStr,
        token: &str,
        budget: usize,
    ) -> Result<(Start, Page), &'static CStr> {
        let token = std::ffi::CString::new(token).unwrap();
        let state = Pagination::decode(
            &params(),
            [c"CALLS", c"IMPORTS"].into_iter(),
            stamp,
            Some(&token),
        )?;
        let outbound = [row(1, 7), row(1, 9)];
        let inbound = [row(1, 4), row(2, 3), row(2, 5)];
        let start = state.start(&outbound, &inbound)?;
        Ok((start, state.page(stamp, &outbound, &inbound, start, budget)))
    }

    #[test]
    fn exact_leg_boundary_and_trimmed_page_use_last_emitted_row() {
        let (_, first) = page(STAMP, "", 2).unwrap();
        assert_eq!((first.outbound, first.inbound), (2, 0));
        let token = first.next.unwrap();
        assert_eq!(token, "c1.o.u0001020304050607g4.2e36648389ed6960.1.9");
        let (_, trimmed) = page(STAMP, &token, 1).unwrap();
        assert_eq!((trimmed.outbound, trimmed.inbound), (0, 1));
        let token = trimmed.next.unwrap();
        assert_eq!(token, "c1.i.u0001020304050607g4.2e36648389ed6960.1.4");
        let (start, last) = page(STAMP, &token, 2).unwrap();
        assert_eq!((start.outbound, start.inbound), (2, 1));
        assert_eq!((last.outbound, last.inbound), (0, 2));
        assert!(!last.has_more);
        assert!(last.next.is_none());
    }

    #[test]
    fn a_cursor_needs_its_leg() {
        let fits = |leg, outbound, inbound| {
            let watermark = row(1, 7);
            let cursor = Some(Cursor { leg, watermark });
            Pagination { hash: HASH, cursor }.fits(outbound, inbound)
        };
        assert!(fits(Leg::Outbound, true, false));
        assert!(!fits(Leg::Outbound, false, true));
        assert!(fits(Leg::Inbound, false, true));
        assert!(!fits(Leg::Inbound, true, false));
    }

    #[test]
    fn rejects_bad_replays_and_never_mints_a_legacy_cursor() {
        let token = "c1.o.u0001020304050607g4.2e36648389ed6960.1.7";
        let (_, legacy) = page(c"legacy", "", 1).unwrap();
        assert!(legacy.has_more);
        assert!(legacy.next.is_none());
        for (stamp, token, error) in [
            (c"legacy", token, CursorError::Unsupported),
            (c"u0001020304050607g5", token, CursorError::Stale),
            (
                STAMP,
                "c1.o.u0001020304050607g4.3e36648389ed6960.1.7",
                CursorError::ParamsMismatch,
            ),
            (
                STAMP,
                "c1.o.u0001020304050607g4.2e36648389ed6960.1.6",
                CursorError::MissingWatermark,
            ),
            (STAMP, "c1.o", CursorError::Invalid),
            (
                STAMP,
                "c1.o.u0001020304050607g4.2e36648389ed6960.1.9223372036854775808",
                CursorError::Invalid,
            ),
        ] {
            assert_eq!(page(stamp, token, 1).err(), Some(error.message()));
        }
    }
}
