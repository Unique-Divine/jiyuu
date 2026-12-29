//! Ranked full-text search for search_graph.

use std::ffi::{CStr, CString, c_int};

use super::native::{database, glob_to_like, log_debug};
use super::output::{Fields, Json, Tree};
use super::{fits, relation};
use crate::request::Store;
use crate::search::{RankFilters, RankRequest, RankedPage, first_text, rank};

/// Bytes of the token list, its terminator included.
const MAX_TOKENS: usize = 1024;
const MAX_LABEL: usize = 64;
const MAX_HINT_LABEL: usize = 255;
/// Cap the ranked window before the boosts and the paging.
const CANDIDATES: c_int = 2000;
const COLUMNS: [&CStr; 5] = [c"qn", c"label", c"file", c"lines", c"rank"];

const EXACT_LABEL: &str =
    "SELECT label FROM nodes WHERE project = ?1 AND label = ?2 LIMIT 1";
const ANY_CASE_LABEL: &str = "SELECT label FROM nodes \
    WHERE project = ?1 AND label = ?2 COLLATE NOCASE LIMIT 1";

pub(super) struct Query<'a> {
    pub(super) project: &'a CStr,
    pub(super) text: &'a CStr,
    pub(super) label: Option<&'a CStr>,
    pub(super) file_pattern: Option<&'a CStr>,
    pub(super) kind: Option<&'a CStr>,
    pub(super) namespace: Option<&'a CStr>,
    pub(super) limit: c_int,
    pub(super) offset: c_int,
}

fn is_token(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || *byte == b'_'
}

/// Join the words of `query` with OR. Every other byte separates words, so a
/// caller cannot send FTS5 operators.
fn tokens(query: &CStr) -> Vec<u8> {
    let mut out = Vec::new();
    for token in query.to_bytes().split(|byte| !is_token(byte)) {
        if token.is_empty() {
            continue;
        }
        let separator: &[u8] = if out.is_empty() { b"" } else { b" OR " };
        if out.len() + separator.len() + token.len() + 1 >= MAX_TOKENS {
            break;
        }
        out.extend(separator);
        out.extend(token);
    }
    out
}

/// Scope the match to one label, so that the label picks the ranked window
/// and is not a filter on it. FTS5 ignores case, so the SQL still compares
/// the label. Returns the weight of the label column too.
fn scope(tokens: Vec<u8>, label: Option<&CStr>) -> (CString, f64) {
    let label = label.map_or(&b""[..], CStr::to_bytes);
    let plain = !label.is_empty()
        && label.len() <= MAX_LABEL
        && label.iter().all(is_token);
    let (text, weight) = if plain {
        (
            [b"(", &tokens[..], b") AND label : \"", label, b"\""].concat(),
            0.0,
        )
    } else {
        (tokens, 1.0)
    };
    (CString::new(text).expect("tokens have no NUL"), weight)
}

/// A pattern without a wildcard matches any part of the path.
fn file_like(pattern: &CStr) -> Option<CString> {
    let like = glob_to_like(pattern)?;
    if pattern.to_bytes().iter().any(|byte| b"*?".contains(byte)) {
        return Some(like);
    }
    CString::new([b"%", like.to_bytes(), b"%"].concat()).ok()
}

/// Why a label has no rows: labels are case-sensitive. `None` when the
/// project has the label exactly.
fn label_hint(store: &Store<'_>, query: &Query<'_>) -> Option<CString> {
    let label = query.label.filter(|label| !label.is_empty())?;
    let db = database(store);
    // SAFETY: The store keeps its connection open.
    let found = |sql| unsafe { first_text(db, sql, [query.project, label]) };
    if !found(EXACT_LABEL)?.is_empty() {
        return None;
    }
    let mut stored = found(ANY_CASE_LABEL)?;
    if stored.is_empty() {
        return Some(
            c"no node in this project carries this label; get_graph_schema \
              lists the labels this index holds"
                .to_owned(),
        );
    }
    stored.truncate(MAX_HINT_LABEL);
    let hint = [
        b"no node carries this label as spelled; labels are case-sensitive \
          -- retry with label=\"",
        &stored[..],
        b"\"",
    ]
    .concat();
    CString::new(hint).ok()
}

/// `None` when the text has no word or the index has no full-text table. The
/// caller then searches by pattern.
pub(super) fn search(
    store: &Store<'_>,
    query: &Query<'_>,
    json: bool,
    budget: usize,
) -> Option<CString> {
    let tokens = tokens(query.text);
    if tokens.is_empty() {
        return None;
    }
    let (fts_query, label_weight) = scope(tokens, query.label);
    let file_like = query.file_pattern.and_then(file_like);
    let ranked = RankRequest {
        filters: RankFilters {
            fts_query: &fts_query,
            project: query.project,
            file_like: file_like.as_deref(),
            label: query.label,
            kind: query.kind,
            namespace: query.namespace,
            label_weight,
        },
        exact_query: query.text,
        limit: query.limit,
        offset: query.offset,
        candidate_limit: CANDIDATES,
    };
    // SAFETY: The store keeps its connection open.
    let page = unsafe { rank(database(store), &ranked) }?;
    log_debug(
        c"search_graph.reader",
        [c"mode", c"bm25"],
        Some([c"backend", c"rust"]),
    );
    let hint = (page.total == 0)
        .then(|| label_hint(store, query))
        .flatten();
    let mut view = View {
        page: &page,
        offset: query.offset,
        returned: page.rows.len(),
        budget,
        budget_hit: false,
        floor_exceeded: false,
        hint: hint.as_deref(),
    };
    let payload = view.render(json);
    if fits(&payload, budget) {
        return payload;
    }
    view.budget_hit = true;
    // A shorter page always has more matches after it, so its paging fields
    // only change in the width of the counts, and each row adds bytes. The
    // size therefore grows with the rows, and a binary search finds the
    // longest page that fits.
    let mut longest = None;
    let (mut low, mut high) = (1, page.rows.len());
    while low < high {
        view.returned = low.midpoint(high);
        let payload = view.render(json);
        if fits(&payload, budget) {
            longest = payload;
            low = view.returned + 1;
        } else {
            high = view.returned;
        }
    }
    if longest.is_some() {
        return longest;
    }
    view.returned = 0;
    view.floor_exceeded = !page.rows.is_empty();
    view.render(json)
}

struct View<'a> {
    page: &'a RankedPage,
    offset: c_int,
    returned: usize,
    budget: usize,
    budget_hit: bool,
    floor_exceeded: bool,
    hint: Option<&'a CStr>,
}

impl View<'_> {
    fn render(&self, json: bool) -> Option<CString> {
        let rows = &self.page.rows[..self.returned];
        let fields = self.fields(json);
        if json {
            let mut out = Json::object();
            out.key(c"cols");
            out.texts(COLUMNS);
            out.key(c"rows");
            out.open(b'[');
            for row in rows {
                out.open(b'[');
                for text in row.texts() {
                    out.text(text);
                }
                out.text(&row.lines());
                out.real(row.rank);
                out.close(b']');
            }
            out.close(b']');
            out.fields(&fields);
            return out.finish();
        }
        let mut out = Tree::new();
        out.header(c"results", rows.len(), &COLUMNS.map(CStr::as_ptr));
        for row in rows {
            let [qn, label, file] = row.texts();
            out.append("  ");
            out.text(qn, true);
            out.text(label, false);
            out.text(file, false);
            out.text(&row.lines(), false);
            out.real(row.rank);
            out.append("\n");
        }
        out.fields(&fields);
        out.finish()
    }

    fn fields(&self, json: bool) -> Fields<'_> {
        let total = i64::from(self.page.total);
        let saturated = self.page.saturated;
        let next = i64::from(self.offset) + self.returned as i64;
        let has_more = total > next;
        let mut out = Fields::default();
        out.add(c"total", total);
        out.add(c"total_relation", relation(!saturated));
        out.add_if(saturated, c"candidate_window_saturated", true);
        out.add(c"search_mode", c"bm25");
        out.add(c"returned", self.returned);
        out.add_if(json, c"count", self.returned);
        out.add(c"has_more", has_more);
        out.add_if(has_more && self.returned > 0, c"next_offset", next);
        out.add_if(
            has_more && self.returned == 0,
            c"continuation_requires_higher_budget",
            true,
        );
        let truncated = has_more || saturated || self.budget_hit;
        out.add(c"truncated", truncated);
        let reason = if self.budget_hit {
            c"output_budget"
        } else if has_more {
            c"page_limit"
        } else {
            c"candidate_window"
        };
        out.add_if(truncated, c"truncation_reason", reason);
        out.add_if(self.budget_hit, c"max_output_bytes", self.budget);
        if self.floor_exceeded {
            out.add(c"output_budget_floor_exceeded", true);
            out.add(c"hint", super::search::FLOOR_HINT);
        } else if let Some(hint) = self.hint {
            out.add(c"hint", hint);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_keep_their_words_and_a_plain_label_scopes_them() {
        assert_eq!(tokens(c"a-b  NEAR(c_1*"), b"a OR b OR NEAR OR c_1");
        assert_eq!(tokens(c"\"* -"), b"");
        let long = CString::new(vec![b'x'; 1023]).unwrap();
        assert_eq!(tokens(&long), b"");
        assert_eq!(tokens(&CString::new(vec![b'x'; 1022]).unwrap()).len(), 1022);

        let scoped = |label| scope(b"a".to_vec(), label);
        let expected = c"(a) AND label : \"Class\"".to_owned();
        assert_eq!(scoped(Some(c"Class")), (expected, 0.0));
        let long = CString::new(vec![b'L'; 65]).unwrap();
        for label in [None, Some(c""), Some(c"a b"), Some(long.as_c_str())] {
            assert_eq!(scoped(label), (c"a".to_owned(), 1.0));
        }
    }
}
