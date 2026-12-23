//! Tool search_graph: ranked full-text search, structural filters and vector
//! search over one graph.

use std::ffi::{CStr, CString, c_int};

use serde_json::value::RawValue;

use super::native::{self, Filters, Match, Matches, VectorMatch, VectorMatches};
use super::output::{Fields, Json, Tree, lines};
use super::schema::is_internal;
use super::{
    MAX_VISIBLE_ROWS, bm25, fits, is_json, output_budget, relation, reply,
};
use crate::request::{Arguments, Reply, Request, Store, optional, string};

const DEFAULT_LIMIT: c_int = 50;
const MAX_LIMIT: c_int = 500;
const MAX_FIELDS: usize = 12;
const MAX_KEYWORDS: usize = 32;
const MAX_RELATIONSHIP: usize = 64;
/// C read `kind` and `namespace` into a buffer of this size.
const MAX_RESOURCE_FILTER: usize = 255;

pub(super) const FLOOR_HINT: &CStr =
    c"first identity row exceeds max_output_bytes; raise max_output_tokens";
const OFFSET_TOO_LARGE: &CStr = c"semantic_offset maximum is 99998 — semantic \
ranking is resource-bounded; continue only with a semantic_next_offset \
emitted by search_graph.";
const TWO_RANKINGS: &CStr = c"query and semantic_query are mutually exclusive \
— use query for BM25 full-text ranking or semantic_query for vector ranking, \
then issue a separate request for the other mode.";
const BAD_KEYWORDS: &CStr = c"semantic_query must be an array of keyword \
strings, e.g. [\"send\",\"pubsub\",\"publish\"] — not a single string, and \
every element must be a string. Split your query into individual keywords; \
each is scored independently via per-keyword min-cosine.";
const VECTORS_FAILED: &CStr = c"semantic search failed: the vector index could \
not be scanned — see the server log for the SQLite error; reindex the project \
if it persists.";

pub(super) fn handle(request: &Request<'_>) -> Reply {
    native::mark_phase(c"handler.args");
    let project = request.project();
    native::mark_phase(c"handler.resolve_store");
    let store = request.store(project.as_deref());
    native::mark_phase(c"handler.body");
    let store = match store {
        Ok(store) => store,
        Err(reply) => return reply,
    };
    let project = project.expect("a store has a project");
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    match search(&store, &project, &arguments) {
        Ok(payload) => reply(payload),
        Err(error) => Reply::error(&error),
    }
}

fn search(
    store: &Store<'_>,
    project: &CStr,
    arguments: &Arguments<'_>,
) -> Result<Option<CString>, CString> {
    let json = is_json(arguments);
    let budget = output_budget(arguments);
    let limit = arguments.int("limit", DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = arguments.int("offset", 0).max(0);
    let semantic_limit = arguments
        .int("semantic_limit", DEFAULT_LIMIT)
        .clamp(0, MAX_LIMIT);
    let semantic_offset = arguments.int("semantic_offset", 0).max(0);
    if semantic_offset > MAX_VISIBLE_ROWS {
        return Err(OFFSET_TOO_LARGE.to_owned());
    }
    let resource = |key| {
        let mut text = arguments.string(key)?.into_bytes();
        text.truncate(MAX_RESOURCE_FILTER);
        CString::new(text).ok().filter(|text| !text.is_empty())
    };
    let filters = Filters {
        label: arguments.string("label"),
        name_pattern: arguments.string("name_pattern"),
        qn_pattern: arguments.string("qn_pattern"),
        file_pattern: arguments.string("file_pattern"),
        relationship: arguments.string("relationship"),
        kind: resource("kind"),
        namespace: resource("namespace"),
        exclude_entry_points: arguments.flag("exclude_entry_points"),
        min_degree: arguments.int("min_degree", -1),
        max_degree: arguments.int("max_degree", -1),
    };

    let query = arguments.string("query");
    let keywords = arguments.get("semantic_query");
    if query.is_some() && keywords.is_some() {
        return Err(TWO_RANKINGS.to_owned());
    }
    if let Some(text) = &query {
        let ranked = bm25::Query {
            project,
            text,
            label: filters.label.as_deref(),
            file_pattern: filters.file_pattern.as_deref(),
            kind: filters.kind.as_deref(),
            namespace: filters.namespace.as_deref(),
            limit,
            offset,
        };
        // Without a word or a full-text table, search by pattern.
        if let Some(payload) = bm25::search(store, &ranked, json, budget) {
            return Ok(Some(payload));
        }
    }

    if filters
        .relationship
        .as_deref()
        .is_some_and(|r| !is_edge_type(r))
    {
        let error = c"relationship must be uppercase letters and underscores";
        return Err(error.to_owned());
    }
    let include_connected = arguments.flag("include_connected");
    let ids = arguments.string("detail").as_deref() == Some(c"ids");
    let (names, core_requested) = field_names(arguments);
    let names = if ids { Vec::new() } else { names };

    // One match past the page tells whether more remain.
    let vector_limit = semantic_offset + semantic_limit + 1;
    let vectors = match keywords.map(parse_keywords) {
        None => VectorMatches::none(),
        Some(None) => return Err(BAD_KEYWORDS.to_owned()),
        Some(Some(words)) if words.is_empty() => VectorMatches::none(),
        Some(Some(words)) => {
            VectorMatches::read(store, project, &words, vector_limit)
                .ok_or(VECTORS_FAILED)?
        }
    };
    let found = vectors.rows();
    let semantic = keywords.map(|_| Semantic {
        total: found.len(),
        offset: semantic_offset as usize,
        limit: semantic_limit as usize,
        exact: found.len() < vector_limit as usize,
    });
    let vectors: Vec<_> = found
        .iter()
        .skip(semantic_offset as usize)
        .take(semantic_limit as usize)
        .collect();

    // A search for vectors alone has no page of unrelated symbols.
    let has_filters = filters.is_set();
    let semantic_only = semantic.is_some() && !has_filters;
    let matches = if semantic_only {
        Matches::none()
    } else {
        let basic = semantic.is_none()
            && !include_connected
            && filters.relationship.is_none()
            && !filters.exclude_entry_points
            && filters.min_degree < 0
            && filters.max_degree < 0
            && filters.kind.is_none()
            && filters.namespace.is_none();
        Matches::read(
            store,
            project,
            &filters,
            basic,
            include_connected,
            limit,
            offset,
        )?
    };

    let empty = if semantic_only {
        found.is_empty()
    } else {
        matches.total == 0
    };
    let hint = if empty && semantic_only {
        Some(
            c"No semantic matches; use a moderate/full index or broader \
              keywords.",
        )
    } else if empty && !semantic_only {
        has_filters.then_some(
            c"No results match the current filters; broaden or remove \
              filters and retry.",
        )
    } else {
        core_requested.then_some(
            c"Core qn/name/label/file/lines fields are already present.",
        )
    };
    let connected = include_connected && !ids;
    let relationship = filters.relationship.as_deref().unwrap_or(c"CALLS");
    let rows: Vec<_> = matches
        .rows()
        .iter()
        .map(|row| {
            let node = row.node.id;
            let neighbors = (connected && node > 0)
                .then(|| native::connected(store, node, relationship));
            Row::new(row, !names.is_empty(), neighbors)
        })
        .collect();
    let search = Search {
        rows,
        total: matches.total as usize,
        offset: offset as usize,
        names,
        connected,
        ids,
        semantic,
        semantic_only,
        vectors,
        hint,
        budget,
    };
    Ok(search.render_in_budget(json))
}

impl Filters {
    /// Whether the caller narrowed the structural search. A resource filter
    /// does not count.
    fn is_set(&self) -> bool {
        self.label.is_some()
            || self.name_pattern.is_some()
            || self.qn_pattern.is_some()
            || self.file_pattern.is_some()
            || self.relationship.is_some()
            || self.exclude_entry_points
            || self.min_degree != -1
            || self.max_degree != -1
    }
}

fn is_edge_type(name: &CStr) -> bool {
    let name = name.to_bytes();
    name.len() <= MAX_RELATIONSHIP
        && name.iter().all(|b| b.is_ascii_uppercase() || *b == b'_')
}

/// The first keywords, or `None` unless every element is a string.
fn parse_keywords(value: &RawValue) -> Option<Vec<CString>> {
    let items: Vec<&RawValue> = serde_json::from_str(value.get()).ok()?;
    let words: Option<Vec<_>> = items
        .into_iter()
        .map(|item| Some(crate::request::native(&string(item)?)))
        .collect();
    let mut words = words?;
    words.truncate(MAX_KEYWORDS);
    Some(words)
}

/// The properties to show, and whether `fields` named a column that every row
/// has anyway.
fn field_names(arguments: &Arguments<'_>) -> (Vec<CString>, bool) {
    let items: Vec<&RawValue> = arguments
        .get("fields")
        .and_then(|value| serde_json::from_str(value.get()).ok())
        .unwrap_or_default();
    let mut names = Vec::new();
    let mut core_requested = false;
    for name in items.into_iter().filter_map(string) {
        let name = crate::request::native(&name);
        if name.is_empty() || is_internal(&name) {
            continue;
        }
        if matches!(
            name.to_bytes(),
            b"qn"
                | b"qualified_name"
                | b"name"
                | b"label"
                | b"file"
                | b"file_path"
                | b"path"
                | b"lines"
                | b"in"
                | b"out"
        ) {
            core_requested = true;
        } else if names.len() < MAX_FIELDS {
            names.push(name);
        }
    }
    (names, core_requested)
}

struct Row<'a> {
    qualified_name: &'a CStr,
    prefix: &'a [u8],
    short_name: &'a CStr,
    label: &'a CStr,
    file: &'a CStr,
    lines: CString,
    in_degree: c_int,
    out_degree: c_int,
    properties: Arguments<'a>,
    /// `None` unless the call asked for them.
    connected: Option<Vec<CString>>,
}

impl<'a> Row<'a> {
    fn new(
        row: &'a Match,
        read_properties: bool,
        connected: Option<Vec<CString>>,
    ) -> Self {
        let node = &row.node;
        // SAFETY: The search result owns the strings while it is borrowed.
        let text = |text| unsafe { optional(text) }.unwrap_or(c"");
        let qualified_name = text(node.qualified_name);
        // SAFETY: Both strings are live, or the name is NULL.
        let split = unsafe {
            native::cbm_mcp_sg_qn_prefix_len(qualified_name.as_ptr(), node.name)
        };
        let short = if split > 0 { split + 1 } else { 0 };
        let with_nul = qualified_name.to_bytes_with_nul();
        Self {
            qualified_name,
            prefix: &with_nul[..split],
            short_name: CStr::from_bytes_with_nul(&with_nul[short..])
                .expect("the rest of the name is terminated"),
            label: text(node.label),
            file: text(node.file_path),
            lines: lines(node.start_line, node.end_line),
            in_degree: row.in_degree,
            out_degree: row.out_degree,
            properties: read_properties
                .then(|| Arguments::parse(text(node.properties_json)).ok())
                .flatten()
                .unwrap_or_default(),
            connected,
        }
    }

    fn prefix(&self) -> CString {
        CString::new(self.prefix).expect("part of a C string")
    }

    fn property(&self, name: &CStr) -> Option<&'a RawValue> {
        self.properties.get(name.to_str().ok()?)
    }
}

/// One page of vector matches.
struct Semantic {
    total: usize,
    offset: usize,
    limit: usize,
    /// The scan returned every match.
    exact: bool,
}

impl Semantic {
    /// The next offset is past the largest one that a call accepts.
    fn is_saturated(&self, returned: usize) -> bool {
        let next = self.offset + returned;
        self.total > next && returned > 0 && next > MAX_VISIBLE_ROWS as usize
    }

    fn fields(&self, returned: usize) -> Fields<'static> {
        let next = self.offset + returned;
        let saturated = self.is_saturated(returned);
        let has_more = self.total > next && !saturated;
        let mut out = Fields::default();
        out.add(c"semantic_total", self.total);
        out.add(
            c"semantic_total_relation",
            relation(self.exact && !saturated),
        );
        out.add(c"semantic_returned", returned);
        out.add(c"semantic_has_more", has_more);
        if has_more && returned > 0 {
            out.add(c"semantic_next_offset", next);
        } else if has_more && self.limit == 0 {
            out.add(c"semantic_continuation_requires_positive_limit", true);
        } else if has_more {
            out.add(c"semantic_continuation_requires_higher_budget", true);
        }
        if saturated {
            out.add(c"semantic_engine_saturated", true);
            out.add(c"semantic_continuation_unavailable", true);
        }
        out
    }
}

/// The page that the paging lines of a reply describe.
struct Paging {
    total: usize,
    offset: usize,
    returned: usize,
    /// The engine can return the rows that remain.
    can_continue: bool,
    needs_positive_limit: bool,
    fields_omitted: usize,
    connected_omitted: bool,
    budget_hit: bool,
    budget: usize,
    floor_exceeded: bool,
}

impl Paging {
    fn fields(&self, json: bool) -> Fields<'static> {
        let next = self.offset + self.returned;
        let rows_remain = self.total > next;
        let has_more = self.can_continue && rows_remain;
        let mut out = Fields::default();
        out.add(c"total", self.total);
        out.add(c"returned", self.returned);
        out.add_if(json, c"count", self.returned);
        out.add(c"has_more", has_more);
        if has_more && self.returned > 0 {
            out.add(c"next_offset", next);
        } else if has_more && self.needs_positive_limit {
            out.add(c"continuation_requires_positive_limit", true);
        } else if has_more {
            out.add(c"continuation_requires_higher_budget", true);
        }
        let truncated = rows_remain || self.budget_hit;
        out.add(c"truncated", truncated);
        let reason = if self.budget_hit {
            c"output_budget"
        } else if self.can_continue {
            c"page_limit"
        } else {
            c"engine_limit"
        };
        out.add_if(truncated, c"truncation_reason", reason);
        out.add_if(self.budget_hit, c"max_output_bytes", self.budget);
        let omitted = self.fields_omitted;
        out.add_if(omitted > 0, c"fields_omitted", omitted);
        out.add_if(self.connected_omitted, c"connected_omitted", true);
        if self.floor_exceeded {
            out.add(c"output_budget_floor_exceeded", true);
            out.add(c"hint", FLOOR_HINT);
        }
        out
    }
}

struct Search<'a> {
    rows: Vec<Row<'a>>,
    total: usize,
    offset: usize,
    /// The requested properties.
    names: Vec<CString>,
    connected: bool,
    /// Show qualified names only.
    ids: bool,
    semantic: Option<Semantic>,
    semantic_only: bool,
    vectors: Vec<&'a VectorMatch>,
    hint: Option<&'static CStr>,
    budget: usize,
}

/// The parts of a reply that still fit the budget.
struct Plan {
    rows: usize,
    names: usize,
    vectors: usize,
    connected: bool,
    hint: bool,
    budget_hit: bool,
}

impl Plan {
    /// Give up the least useful part: the hint, the extra columns from the
    /// right, then the lowest ranked rows. False when nothing is left.
    fn shrink(&mut self) -> bool {
        self.budget_hit = true;
        if self.hint {
            self.hint = false;
        } else if self.connected {
            self.connected = false;
        } else if self.names > 0 {
            self.names -= 1;
        } else if self.vectors > 0 {
            self.vectors -= 1;
        } else if self.rows > 0 {
            self.rows -= 1;
        } else {
            return false;
        }
        true
    }
}

impl Search<'_> {
    fn render_in_budget(&self, json: bool) -> Option<CString> {
        let mut plan = Plan {
            rows: self.rows.len(),
            names: self.names.len(),
            vectors: self.vectors.len(),
            connected: self.connected,
            hint: self.hint.is_some(),
            budget_hit: false,
        };
        loop {
            let payload = self.render(&plan, json);
            if fits(&payload, self.budget) {
                let lost_rows = plan.budget_hit
                    && plan.rows + plan.vectors == 0
                    && !(self.rows.is_empty() && self.vectors.is_empty());
                if lost_rows {
                    break;
                }
                return payload;
            }
            if !plan.shrink() {
                break;
            }
        }
        self.floor(json)
    }

    /// The page that the reply is about, before any budget cut.
    fn paging(&self, plan: &Plan) -> Paging {
        let page = self.semantic.as_ref().filter(|_| self.semantic_only);
        Paging {
            total: page.map_or(self.total, |page| page.total),
            offset: page.map_or(self.offset, |page| page.offset),
            returned: if page.is_some() {
                plan.vectors
            } else {
                plan.rows
            },
            can_continue: !page
                .is_some_and(|page| page.is_saturated(plan.vectors)),
            needs_positive_limit: page.is_some_and(|page| page.limit == 0),
            fields_omitted: self.names.len() - plan.names,
            connected_omitted: self.connected && !plan.connected,
            budget_hit: plan.budget_hit,
            budget: self.budget,
            floor_exceeded: false,
        }
    }

    /// The reply when not even one row fits.
    fn floor(&self, json: bool) -> Option<CString> {
        let paging = Paging {
            fields_omitted: 0,
            connected_omitted: false,
            floor_exceeded: true,
            ..self.paging(&Plan {
                rows: 0,
                names: 0,
                vectors: 0,
                connected: false,
                hint: false,
                budget_hit: true,
            })
        };
        let semantic = self.semantic.as_ref().map(|page| page.fields(0));
        paging_only(semantic, &paging, json)
    }

    fn render(&self, plan: &Plan, json: bool) -> Option<CString> {
        if json {
            self.json(plan).finish()
        } else {
            self.tree(plan)
        }
    }

    fn tree(&self, plan: &Plan) -> Option<CString> {
        let mut out = Tree::new();
        let rows = &self.rows[..plan.rows];
        if self.semantic_only {
            // No results section: "results: 0" would read as no match.
        } else if self.ids {
            out.header(c"results", rows.len(), &[c"qn".as_ptr()]);
            for row in rows {
                out.append("  ");
                out.text(row.qualified_name, true);
                out.append("\n");
            }
        } else {
            let mut table = self.grouped_tree(plan)?;
            if plan.names == 0 && !plan.connected {
                // Group headers cost more than they save for scattered rows.
                let flat = flat_tree(rows)?;
                if flat.count_bytes() < table.count_bytes() {
                    table = flat;
                }
            }
            out.append_bytes(table.to_bytes());
        }
        if let Some(page) = &self.semantic {
            out.fields(&page.fields(plan.vectors));
            out.header(
                c"semantic",
                plan.vectors,
                &VECTOR_COLUMNS.map(CStr::as_ptr),
            );
            for row in &self.vectors[..plan.vectors] {
                let [qn, label, file] = row.texts();
                out.append("  ");
                out.text(qn, true);
                out.text(label, false);
                out.text(file, false);
                out.real(row.score);
                out.append("\n");
            }
        }
        out.fields(&self.hint_field(plan));
        out.fields(&self.paging(plan).fields(false));
        out.finish()
    }

    /// Rows under their shared name prefix and file, each printed once.
    fn grouped_tree(&self, plan: &Plan) -> Option<CString> {
        let names = &self.names[..plan.names];
        let mut out = Tree::new();
        out.append(&format!(
            "results: {}  (rows: name label lines in out",
            plan.rows
        ));
        for name in names {
            out.append(" ");
            out.append_bytes(name.to_bytes());
        }
        if plan.connected {
            out.append(" connected");
        }
        out.append(
            "; group prefix \"-\" means empty; \
             qn = prefix empty ? name : prefix + \".\" + name)\n",
        );
        for group in groups(&self.rows[..plan.rows]) {
            out.text(&group[0].prefix(), true);
            out.append(" (");
            out.text(group[0].file, true);
            out.append("):\n");
            for row in group {
                out.append("  ");
                out.text(row.short_name, true);
                out.text(row.label, false);
                out.text(&row.lines, false);
                out.int(row.in_degree);
                out.int(row.out_degree);
                for name in names {
                    out.property(row.property(name));
                }
                if let Some(connected) =
                    row.connected.as_ref().filter(|_| plan.connected)
                {
                    let names: Vec<_> =
                        connected.iter().map(|n| n.to_bytes()).collect();
                    let joined = CString::new(names.join(&b';'));
                    out.text(&joined.expect("names have no NUL"), false);
                }
                out.append("\n");
            }
        }
        out.finish()
    }

    fn json(&self, plan: &Plan) -> Json {
        let mut out = Json::object();
        if self.semantic_only {
            out.key(c"groups");
            out.texts([]);
        } else if self.ids {
            out.key(c"cols");
            out.texts([c"qn"]);
            out.key(c"rows");
            out.open(b'[');
            for row in &self.rows[..plan.rows] {
                out.texts([row.qualified_name]);
            }
            out.close(b']');
        } else {
            self.grouped_json(plan, &mut out);
        }
        if let Some(page) = &self.semantic {
            out.fields(&page.fields(plan.vectors));
            out.key(c"semantic");
            out.open(b'{');
            out.key(c"cols");
            out.texts(VECTOR_COLUMNS);
            out.key(c"rows");
            out.open(b'[');
            for row in &self.vectors[..plan.vectors] {
                out.open(b'[');
                for text in row.texts() {
                    out.text(text);
                }
                out.real(row.score);
                out.close(b']');
            }
            out.close(b']');
            out.close(b'}');
        }
        out.fields(&self.hint_field(plan));
        out.fields(&self.paging(plan).fields(true));
        out
    }

    fn grouped_json(&self, plan: &Plan, out: &mut Json) {
        let names = &self.names[..plan.names];
        out.key(c"qn_rule");
        out.text(c"qn = qn_prefix == \"\" ? name : qn_prefix + \".\" + name");
        out.key(c"cols");
        out.open(b'[');
        for column in [c"name", c"label", c"lines", c"in", c"out"]
            .into_iter()
            .chain(names.iter().map(CString::as_c_str))
            .chain(plan.connected.then_some(c"connected"))
        {
            out.text(column);
        }
        out.close(b']');
        out.key(c"groups");
        out.open(b'[');
        for group in groups(&self.rows[..plan.rows]) {
            out.open(b'{');
            out.key(c"qn_prefix");
            out.text(&group[0].prefix());
            out.key(c"file");
            out.text(group[0].file);
            out.key(c"rows");
            out.open(b'[');
            for row in group {
                out.open(b'[');
                for text in [row.short_name, row.label, &row.lines] {
                    out.text(text);
                }
                out.int(row.in_degree);
                out.int(row.out_degree);
                for name in names {
                    out.property(row.property(name));
                }
                if let Some(connected) =
                    row.connected.as_ref().filter(|_| plan.connected)
                {
                    out.texts(connected.iter().map(CString::as_c_str));
                }
                out.close(b']');
            }
            out.close(b']');
            out.close(b'}');
        }
        out.close(b']');
    }

    fn hint_field(&self, plan: &Plan) -> Fields<'static> {
        let mut out = Fields::default();
        if let Some(hint) = self.hint.filter(|_| plan.hint) {
            out.add(c"hint", hint);
        }
        out
    }
}

const VECTOR_COLUMNS: [&CStr; 4] = [c"qn", c"label", c"file", c"score"];

fn groups<'r, 'a>(rows: &'r [Row<'a>]) -> impl Iterator<Item = &'r [Row<'a>]> {
    rows.chunk_by(|a, b| a.prefix == b.prefix && a.file == b.file)
}

fn flat_tree(rows: &[Row<'_>]) -> Option<CString> {
    let columns = [c"qn", c"label", c"file", c"lines", c"in", c"out"];
    let columns = columns.map(CStr::as_ptr);
    let mut out = Tree::new();
    if rows.is_empty() {
        out.header(c"results", 0, &columns);
        return out.finish();
    }
    let degrees: Vec<_> = rows
        .iter()
        .map(|row| {
            [row.in_degree, row.out_degree]
                .map(|count| crate::request::native(&count.to_string()))
        })
        .collect();
    let cells: Vec<_> = rows
        .iter()
        .zip(&degrees)
        .flat_map(|(row, [inbound, outbound])| {
            [
                row.qualified_name,
                row.label,
                row.file,
                &row.lines,
                inbound,
                outbound,
            ]
            .map(crate::ffi_output::c_str)
        })
        .collect();
    // SAFETY: The rows and the degrees outlive the call.
    unsafe {
        out.profiled(
            c"results",
            &columns,
            &cells,
            Some(&[true, true, true, true, false, false]),
            &[true, false, true, false, false, false],
        );
    }
    out.finish()
}

fn paging_only(
    semantic: Option<Fields<'_>>,
    paging: &Paging,
    json: bool,
) -> Option<CString> {
    let semantic = semantic.unwrap_or_default();
    if json {
        let mut out = Json::object();
        out.fields(&semantic);
        out.fields(&paging.fields(true));
        return out.finish();
    }
    let mut out = Tree::new();
    out.fields(&semantic);
    out.fields(&paging.fields(false));
    out.finish()
}

/// The paging part of a reply for vectors alone. A test cannot store enough
/// vectors to pass the last offset. The caller frees the string.
#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_render_semantic_paging_for_testing(
    total: c_int,
    offset: c_int,
    returned: c_int,
    limit: c_int,
    total_exact: bool,
    json: bool,
) -> *mut std::ffi::c_char {
    let semantic = Semantic {
        total: total as usize,
        offset: offset as usize,
        limit: limit as usize,
        exact: total_exact,
    };
    let returned = returned as usize;
    let paging = Paging {
        total: semantic.total,
        offset: semantic.offset,
        returned,
        can_continue: !semantic.is_saturated(returned),
        needs_positive_limit: false,
        fields_omitted: 0,
        connected_omitted: false,
        budget_hit: false,
        budget: usize::MAX,
        floor_exceeded: false,
    };
    let text = paging_only(Some(semantic.fields(returned)), &paging, json)
        .expect("render the paging fields");
    // SAFETY: C copies the terminated string with malloc.
    unsafe { libc::strdup(crate::ffi_output::c_str(&text)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_lists_fit_the_stack_of_a_request_thread() {
        let nested = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let json = format!(
            r#"{{"fields":["a",{nested},"qn","fp"],
                "semantic_query":["a",{nested}]}}"#
        );
        let json = CString::new(json).unwrap();
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let arguments = Arguments::parse(&json).ok().unwrap();
                let (names, core_requested) = field_names(&arguments);
                assert_eq!(names, [c"a".to_owned()]);
                assert!(core_requested);
                let keywords = arguments.get("semantic_query").unwrap();
                assert_eq!(parse_keywords(keywords), None);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
