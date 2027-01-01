//! Write a trace as tree tables or JSON, within the output budget.

use std::ffi::{CStr, CString, c_char, c_int, c_longlong};
use std::ops::Range;

use super::edge_text::{self, Evidence};
use super::possibles::{Possible, PossibleCaller, Possibles, display_name};
use super::{Leg, Row};
use crate::decorator_tags::json::{write_real, write_str};
use crate::ffi_output::c_str;
use crate::file_outline::request::TreeBuffer;
use crate::project_response::encode_text;
use crate::request::lend;
use crate::trace_page::{Page, Start};

/// The compact JSON of one object. A value that JSON cannot hold spoils it.
struct Json {
    bytes: Vec<u8>,
    failed: bool,
}

impl Json {
    /// Start an item: only the first one in a container has no comma.
    fn item(&mut self) {
        if !matches!(self.bytes.last(), Some(b'{' | b'[' | b':')) {
            self.bytes.push(b',');
        }
    }

    fn key(&mut self, key: &CStr) {
        self.item();
        write_str(&mut self.bytes, key.to_bytes());
        self.bytes.push(b':');
    }

    fn open(&mut self, bracket: u8) {
        self.item();
        self.bytes.push(bracket);
    }

    fn close(&mut self, bracket: u8) {
        self.bytes.push(bracket);
    }

    fn text(&mut self, text: &CStr) {
        self.item();
        match encode_text(text) {
            Some(text) => write_str(&mut self.bytes, text.as_bytes()),
            None => self.failed = true,
        }
    }

    fn raw(&mut self, value: &[u8]) {
        self.item();
        self.bytes.extend_from_slice(value);
    }

    fn real(&mut self, value: f64) {
        self.item();
        if value.is_finite() {
            write_real(&mut self.bytes, value);
        } else {
            self.failed = true;
        }
    }

    fn texts(&mut self, texts: &[&CStr]) {
        self.open(b'[');
        for text in texts {
            self.text(text);
        }
        self.close(b']');
    }
}

enum Output {
    Tree(TreeBuffer),
    Json(Json),
}

impl Output {
    fn new(json: bool) -> Self {
        if json {
            Self::Json(Json {
                bytes: b"{".to_vec(),
                failed: false,
            })
        } else {
            Self::Tree(TreeBuffer::default())
        }
    }

    fn text(&mut self, key: &CStr, text: &CStr) {
        match self {
            // SAFETY: C copies the terminated strings into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_str(tree, c_str(key), c_str(text));
            },
            Self::Json(json) => {
                json.key(key);
                json.text(text);
            }
        }
    }

    fn int(&mut self, key: &CStr, value: usize) {
        match self {
            // SAFETY: C copies the terminated key into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_int(tree, c_str(key), value as c_longlong);
            },
            Self::Json(json) => {
                json.key(key);
                json.raw(value.to_string().as_bytes());
            }
        }
    }

    fn boolean(&mut self, key: &CStr, value: bool) {
        match self {
            // SAFETY: C copies the terminated key into the live buffer.
            Self::Tree(tree) => unsafe {
                cbm_tree_scalar_bool(tree, c_str(key), value);
            },
            Self::Json(json) => {
                json.key(key);
                json.raw(value.to_string().as_bytes());
            }
        }
    }

    fn null(&mut self, key: &CStr) {
        match self {
            Self::Tree(tree) => {
                append(tree, key);
                append(tree, c": null\n");
            }
            Self::Json(json) => {
                json.key(key);
                json.raw(b"null");
            }
        }
    }

    /// `None` when the output has no valid form or memory ran out.
    fn finish(self) -> Option<CString> {
        match self {
            Self::Tree(tree) => tree.text().map(CStr::to_owned),
            Self::Json(mut json) => {
                json.close(b'}');
                (!json.failed).then(|| {
                    CString::new(json.bytes).expect("JSON has no NUL byte")
                })
            }
        }
    }
}

fn append(tree: &mut TreeBuffer, text: &CStr) {
    // SAFETY: C copies the terminated text into the live buffer.
    unsafe { cbm_sb_append(tree, c_str(text)) };
}

fn table(tree: &mut TreeBuffer, key: &CStr, rows: usize, columns: &[&CStr]) {
    let columns: Vec<_> = columns.iter().map(|name| c_str(name)).collect();
    let (names, count) = lend(&columns);
    // SAFETY: C copies the terminated names into the live buffer.
    unsafe {
        cbm_tree_table_header(tree, c_str(key), rows as c_int, names, count);
    }
}

enum Cell<'a> {
    Text(&'a CStr),
    Int(c_int),
    Bool(bool),
    Real(f64),
    /// JSON text of an edge, as it was stored.
    Raw(&'a [u8]),
    Unknown,
}

fn tree_row(tree: &mut TreeBuffer, cells: &[Cell<'_>]) {
    // SAFETY: C copies the terminated cells into the live buffer.
    unsafe {
        cbm_tree_row_begin(tree);
        for (index, cell) in cells.iter().enumerate() {
            let first = index == 0;
            match cell {
                Cell::Text(text) => {
                    cbm_tree_cell_str(tree, c_str(text), first);
                }
                Cell::Int(value) => {
                    cbm_tree_cell_int(tree, (*value).into(), first);
                }
                Cell::Bool(value) => cbm_tree_cell_bool(tree, *value, first),
                Cell::Real(value) => cbm_tree_cell_real(tree, *value, first),
                Cell::Raw(text) => {
                    let text = CString::new(*text).expect("part of a C string");
                    cbm_tree_cell_str(tree, c_str(&text), first);
                }
                Cell::Unknown => cbm_tree_cell_str(tree, c_str(c"-"), first),
            }
        }
        cbm_tree_row_end(tree);
    }
}

fn json_row(json: &mut Json, cells: &[Cell<'_>]) {
    json.open(b'[');
    for cell in cells {
        match cell {
            Cell::Text(text) => json.text(text),
            Cell::Int(value) => json.raw(value.to_string().as_bytes()),
            Cell::Bool(value) => json.raw(value.to_string().as_bytes()),
            Cell::Real(value) => json.real(*value),
            Cell::Raw(text) => json.raw(text),
            Cell::Unknown => json.raw(b"null"),
        }
    }
    json.close(b']');
}

/// The optional columns, in their order after `hop`.
#[derive(Clone, Copy)]
struct Columns {
    risk: bool,
    tests: bool,
    evidence: bool,
    arguments: bool,
}

impl Columns {
    fn names(self, first: &'static CStr) -> Vec<&'static CStr> {
        let mut names = vec![first, c"hop"];
        if self.risk {
            names.push(c"risk");
        }
        if self.tests {
            names.push(c"test");
        }
        if self.evidence {
            names.extend([c"strategy", c"confidence"]);
        }
        if self.arguments {
            names.push(c"args");
        }
        names
    }

    fn cells<'a>(
        self,
        leg: &'a Leg<'_>,
        index: usize,
        name: &'a CStr,
    ) -> Vec<Cell<'a>> {
        let Row { node, hop } = leg.rows[index];
        let properties = leg
            .previous
            .get(index)
            .copied()
            .flatten()
            .map(|edge| leg.edges[edge].properties());
        let mut cells = vec![Cell::Text(name), Cell::Int(hop)];
        if self.risk {
            cells.push(Cell::Text(match hop {
                1 => c"CRITICAL",
                2 => c"HIGH",
                3 => c"MEDIUM",
                _ => c"LOW",
            }));
        }
        if self.tests {
            cells.push(Cell::Bool(edge_text::is_test_file(node.path())));
        }
        if self.evidence {
            let evidence = properties.and_then(edge_text::evidence);
            let (class, confidence) = evidence
                .map_or((None, None), |Evidence { class, confidence }| {
                    (Some(class), confidence)
                });
            cells.push(class.map_or(Cell::Unknown, Cell::Text));
            cells.push(confidence.map_or(Cell::Unknown, Cell::Real));
        }
        if self.arguments {
            cells.push(
                properties
                    .and_then(edge_text::arguments)
                    .map_or(Cell::Text(c""), Cell::Raw),
            );
        }
        cells
    }
}

/// Split a qualified name into its group prefix and the rest.
fn split<'a>(row: &Row<'a>) -> (&'a [u8], &'a CStr) {
    let qn = row.node.qn();
    let name = row.node.name;
    // SAFETY: C reads the two terminated strings, and accepts a NULL name.
    let length = unsafe { cbm_mcp_sg_qn_prefix_len(c_str(qn), name) };
    if length == 0 {
        return (b"", qn);
    }
    let rest = CStr::from_bytes_with_nul(&qn.to_bytes_with_nul()[length + 1..])
        .expect("the tail of a C string");
    (&qn.to_bytes()[..length], rest)
}

fn flat_table(
    tree: &mut TreeBuffer,
    key: &CStr,
    leg: &Leg<'_>,
    page: Range<usize>,
    columns: Columns,
) {
    table(tree, key, page.len(), &columns.names(c"qn"));
    for index in page {
        let name = leg.rows[index].node.qn();
        tree_row(tree, &columns.cells(leg, index, name));
    }
}

/// Rows below the prefix they share, in the order of their names.
fn grouped_table(
    tree: &mut TreeBuffer,
    key: &CStr,
    leg: &Leg<'_>,
    page: Range<usize>,
    columns: Columns,
) {
    let header = format!(
        "{}: {}  (rows: name hop{}{}; qn = group prefix empty ? \
         name : prefix + \".\" + name; \"\" marks empty prefix)\n",
        key.to_str().expect("an ASCII key"),
        page.len(),
        if columns.tests { " test" } else { "" },
        if columns.evidence {
            " strategy confidence"
        } else {
            ""
        },
    );
    append(tree, &CString::new(header).expect("no NUL in the header"));
    let mut order: Vec<_> = page.collect();
    order.sort_by_key(|&index| (leg.rows[index].node.qn(), leg.rows[index].hop));
    let mut group = None;
    for index in order {
        let (prefix, name) = split(&leg.rows[index]);
        if group != Some(prefix) {
            group = Some(prefix);
            let title = CString::new(prefix).expect("part of a C string");
            append(tree, if prefix.is_empty() { c"\"\"" } else { &title });
            append(tree, c":\n");
        }
        tree_row(tree, &columns.cells(leg, index, name));
    }
}

fn tree_leg(
    tree: &mut TreeBuffer,
    key: &CStr,
    leg: &Leg<'_>,
    page: Range<usize>,
    columns: Columns,
) {
    if columns.risk || columns.arguments {
        flat_table(tree, key, leg, page, columns);
        return;
    }
    // Groups save space unless the rows are few or scattered.
    let mut grouped = TreeBuffer::default();
    grouped_table(&mut grouped, key, leg, page.clone(), columns);
    let mut flat = TreeBuffer::default();
    flat_table(&mut flat, key, leg, page, columns);
    let shorter = match (flat.text(), grouped.text()) {
        (Some(flat), Some(grouped))
            if flat.count_bytes() >= grouped.count_bytes() =>
        {
            Some(grouped)
        }
        (flat, grouped) => flat.or(grouped),
    };
    if let Some(shorter) = shorter {
        append(tree, shorter);
    }
}

fn json_leg(
    json: &mut Json,
    key: &CStr,
    leg: &Leg<'_>,
    page: Range<usize>,
    columns: Columns,
) {
    json.key(key);
    json.open(b'{');
    json.key(c"qn_rule");
    json.text(c"qn = qn_prefix == \"\" ? name : qn_prefix + \".\" + name");
    json.key(c"cols");
    json.texts(&columns.names(c"name"));
    json.key(c"groups");
    json.open(b'[');
    let mut group = None;
    for index in page {
        let (prefix, name) = split(&leg.rows[index]);
        if group != Some(prefix) {
            if group.is_some() {
                json.close(b']');
                json.close(b'}');
            }
            group = Some(prefix);
            json.open(b'{');
            json.key(c"qn_prefix");
            json.text(&CString::new(prefix).expect("part of a C string"));
            json.key(c"rows");
            json.open(b'[');
        }
        json_row(json, &columns.cells(leg, index, name));
    }
    if group.is_some() {
        json.close(b']');
        json.close(b'}');
    }
    json.close(b']');
    json.close(b'}');
}

/// A trace with every row it reached. `fit` writes the page that fits.
pub(super) struct Trace<'a> {
    pub(super) name: &'a CStr,
    pub(super) direction: &'a CStr,
    pub(super) mode: Option<&'a CStr>,
    pub(super) json: bool,
    pub(super) recursion: [Option<bool>; 2],
    /// Whether the walk follows CALLS edges.
    pub(super) calls: bool,
    pub(super) outbound: bool,
    pub(super) inbound: bool,
    /// Whether unresolved calls make the callees or the callers unknown.
    pub(super) unresolved: (bool, bool),
    pub(super) callees: Leg<'a>,
    pub(super) callers: Leg<'a>,
    pub(super) possibles: Option<Possibles<Possible>>,
    pub(super) possible_callers: Option<Possibles<PossibleCaller>>,
    pub(super) tests: bool,
    pub(super) risk: bool,
    pub(super) data_flow: bool,
    pub(super) evidence: bool,
    pub(super) start: Start,
    pub(super) budget: usize,
}

/// What the output budget has left in the response.
#[derive(Clone, Copy)]
struct Shown {
    possibles: bool,
    optional: bool,
    over_budget: bool,
}

fn has_items<T>(possibles: Option<&Possibles<T>>) -> bool {
    possibles.is_some_and(|possibles| !possibles.items.is_empty())
}

impl Trace<'_> {
    /// Write the largest page of up to `requested` rows that fits the budget.
    /// The possible callees and callers go first, then the optional columns, then rows. A
    /// row is never cut.
    pub(super) fn fit(
        &self,
        requested: usize,
        page: impl Fn(usize) -> Page,
    ) -> Option<CString> {
        let has_possibles = has_items(self.possibles.as_ref())
            || has_items(self.possible_callers.as_ref());
        let mut shown = Shown {
            possibles: true,
            optional: true,
            over_budget: false,
        };
        let mut rows = requested;
        // The sizes still to try, and the largest that fits.
        let mut search: Option<(usize, usize)> = None;
        let mut best = 0;
        loop {
            let text = self.render(&page(rows), shown);
            let size = text.as_ref().map_or(0, |text| text.count_bytes());
            if size > self.budget {
                shown.over_budget = true;
                if shown.possibles && has_possibles {
                    shown.possibles = false;
                } else if shown.optional && self.has_optional() {
                    shown.optional = false;
                } else if rows <= 1 {
                    return self.floor(requested > 0, shown);
                } else {
                    let low = search.map_or(1, |(low, _)| low);
                    let high = rows - 1;
                    if low > high {
                        search = None;
                        rows = best.max(1);
                    } else {
                        search = Some((low, high));
                        rows = low + (high - low) / 2;
                    }
                }
                continue;
            }
            if let Some((_, high)) = search {
                best = rows;
                let low = rows + 1;
                if low <= high {
                    search = Some((low, high));
                    rows = low + (high - low).div_ceil(2);
                    continue;
                }
            }
            return text;
        }
    }

    fn has_optional(&self) -> bool {
        self.risk || self.data_flow || self.evidence
    }

    fn recursion(&self, out: &mut Output) {
        for (key, flag) in
            [c"self_recursive", c"recursive"].iter().zip(self.recursion)
        {
            match flag {
                Some(flag) => out.boolean(key, flag),
                None => out.null(key),
            }
        }
        if self.calls {
            out.text(c"self_call_policy", c"omitted");
        }
    }

    fn total(
        out: &mut Output,
        keys: [&CStr; 2],
        leg: &Leg<'_>,
        unresolved: bool,
    ) {
        out.int(keys[0], leg.rows.len());
        out.text(
            keys[1],
            match (unresolved, leg.truncated) {
                (true, _) => c"unknown",
                (false, true) => c"gte",
                (false, false) => c"eq",
            },
        );
    }

    fn callees_total(&self, out: &mut Output) {
        let keys = [c"callees_total", c"callees_total_relation"];
        Self::total(out, keys, &self.callees, self.unresolved.0);
    }

    fn callers_total(&self, out: &mut Output) {
        let keys = [c"callers_total", c"callers_total_relation"];
        Self::total(out, keys, &self.callers, self.unresolved.1);
    }

    fn omitted(&self, out: &mut Output, shown: Shown) {
        if self.has_optional() && !shown.optional {
            out.boolean(c"optional_fields_omitted", true);
            let mut names = Vec::new();
            if self.risk {
                names.push(c"risk");
            }
            if self.data_flow {
                names.push(c"args");
            }
            if self.evidence {
                names.extend([c"strategy", c"confidence"]);
            }
            let key = c"omitted_optional_fields";
            match out {
                Output::Tree(_) => {
                    let names: Vec<_> =
                        names.iter().map(|name| name.to_bytes()).collect();
                    let names = CString::new(names.join(&b','));
                    out.text(key, &names.expect("no NUL in the names"));
                }
                Output::Json(json) => {
                    json.key(key);
                    json.texts(&names);
                }
            }
        }
        if !shown.possibles && has_items(self.possibles.as_ref()) {
            out.boolean(c"possible_callees_omitted", true);
        }
        if let Some(callers) = self
            .possible_callers
            .as_ref()
            .filter(|callers| !shown.possibles && has_items(Some(*callers)))
        {
            out.boolean(c"possible_callers_omitted", true);
            out.int(c"possible_callers_total", callers.items.len());
            if callers.truncated {
                out.boolean(c"possible_callers_truncated", true);
            }
            if callers.incomplete {
                out.boolean(c"possible_callers_incomplete", true);
            }
        }
    }

    fn possible_callees(
        &self,
        out: &mut Output,
        possibles: &Possibles<Possible>,
    ) {
        let contract =
            |index: usize| display_name(self.callees.rows[index].node);
        let key = c"possible_callees";
        match out {
            Output::Tree(tree) => {
                let columns = [c"contract", c"implementation"];
                table(tree, key, possibles.items.len(), &columns);
                for item in &possibles.items {
                    tree_row(
                        tree,
                        &[
                            Cell::Text(contract(item.contract)),
                            Cell::Text(display_name(&item.implementation)),
                        ],
                    );
                }
            }
            Output::Json(json) => {
                json.key(key);
                json.open(b'[');
                for items in
                    possibles.items.chunk_by(|a, b| a.contract == b.contract)
                {
                    json.open(b'{');
                    json.key(c"contract");
                    json.text(contract(items[0].contract));
                    json.key(c"implementations");
                    let names: Vec<_> = items
                        .iter()
                        .map(|item| display_name(&item.implementation))
                        .collect();
                    json.texts(&names);
                    json.close(b'}');
                }
                json.close(b']');
            }
        }
        if possibles.truncated {
            out.boolean(c"possible_callees_truncated", true);
        }
        if possibles.incomplete {
            out.boolean(c"possible_callees_incomplete", true);
        }
    }

    /// Nothing when there is none, so most answers stay as they are.
    fn possible_callers(
        out: &mut Output,
        possibles: &Possibles<PossibleCaller>,
    ) {
        let items = &possibles.items;
        let key = c"possible_callers";
        match out {
            _ if items.is_empty() => {}
            Output::Tree(tree) => {
                let columns = [c"caller", c"contract", c"implementation"];
                table(tree, key, items.len(), &columns);
                for item in items {
                    tree_row(
                        tree,
                        &[
                            Cell::Text(&item.caller),
                            Cell::Text(&item.contract),
                            Cell::Text(&item.implementation),
                        ],
                    );
                }
            }
            Output::Json(json) => {
                json.key(key);
                json.open(b'[');
                for items in items.chunk_by(|a, b| {
                    a.contract == b.contract
                        && a.implementation == b.implementation
                }) {
                    json.open(b'{');
                    json.key(c"implementation");
                    json.text(&items[0].implementation);
                    json.key(c"contract");
                    json.text(&items[0].contract);
                    json.key(c"callers");
                    let names: Vec<_> = items
                        .iter()
                        .map(|item| item.caller.as_c_str())
                        .collect();
                    json.texts(&names);
                    json.close(b'}');
                }
                json.close(b']');
            }
        }
        if possibles.truncated {
            out.boolean(c"possible_callers_truncated", true);
        }
        if possibles.incomplete {
            out.boolean(c"possible_callers_incomplete", true);
        }
    }

    fn render(&self, page: &Page, shown: Shown) -> Option<CString> {
        let columns = Columns {
            risk: self.risk && shown.optional,
            tests: self.tests,
            evidence: self.evidence && shown.optional,
            arguments: self.data_flow && shown.optional,
        };
        let leg = |out: &mut Output, key, leg, start: usize, count: usize| {
            let rows = start..start + count;
            match out {
                Output::Tree(tree) => tree_leg(tree, key, leg, rows, columns),
                Output::Json(json) => json_leg(json, key, leg, rows, columns),
            }
        };
        let mut out = Output::new(self.json);
        out.text(c"function", self.name);
        out.text(c"direction", self.direction);
        if let Some(mode) = self.mode {
            out.text(c"mode", mode);
        }
        self.recursion(&mut out);
        if self.outbound {
            self.callees_total(&mut out);
            let start = self.start.outbound;
            leg(&mut out, c"callees", &self.callees, start, page.outbound);
        }
        if let Some(possibles) =
            self.possibles.as_ref().filter(|_| shown.possibles)
        {
            self.possible_callees(&mut out, possibles);
        }
        if self.inbound {
            self.callers_total(&mut out);
            let start = self.start.inbound;
            leg(&mut out, c"callers", &self.callers, start, page.inbound);
        }
        if let Some(possibles) =
            self.possible_callers.as_ref().filter(|_| shown.possibles)
        {
            Self::possible_callers(&mut out, possibles);
        }
        self.truncation(&mut out, page, shown);
        out.finish()
    }

    fn truncation(&self, out: &mut Output, page: &Page, shown: Shown) {
        let nodes_cut = self.callees.truncated || self.callers.truncated;
        let edges_cut =
            self.callees.edges_truncated || self.callers.edges_truncated;
        let reason = if shown.over_budget {
            c"output_budget"
        } else if page.has_more {
            c"page_limit"
        } else if nodes_cut {
            c"engine_limit"
        } else if edges_cut {
            c"edge_data_limit"
        } else {
            return;
        };
        out.boolean(c"truncated", true);
        out.boolean(c"has_more", page.has_more);
        out.text(c"truncation_reason", reason);
        if shown.over_budget {
            out.int(c"max_output_bytes", self.budget);
        }
        self.omitted(out, shown);
        if nodes_cut {
            out.boolean(c"engine_saturated", true);
        }
        if edges_cut {
            out.boolean(c"edge_data_saturated", true);
        }
        let next = page
            .next
            .as_deref()
            .map(|next| CString::new(next).expect("no NUL in a cursor"));
        if self.json {
            if let Some(next) = next {
                out.text(c"next_cursor", &next);
            }
            return;
        }
        let hint = if let Some(next) = next {
            out.text(c"next", &next);
            c"more rows exist — re-call with cursor set to 'next' and ALL \
              other arguments identical (no duplicates), or narrow with \
              depth/edge_types"
        } else if page.has_more {
            c"more rows exist — re-call with a higher 'limit' (cursors \
              unavailable: index predates generation tracking)"
        } else if nodes_cut {
            c"Traversal reached the 5000-node safety ceiling; narrow \
              depth/edge_types or use query_graph for a differently bounded \
              traversal."
        } else if !shown.possibles && has_items(self.possible_callers.as_ref()) {
            c"raise max_output_tokens to list the possible callers"
        } else {
            c"Optional edge evidence reached its 5000-edge ceiling; narrow \
              depth/edge_types or disable data_flow/include_evidence."
        };
        out.text(c"hint", hint);
    }

    /// The response when not even one row fits.
    fn floor(&self, has_more: bool, shown: Shown) -> Option<CString> {
        let mut out = Output::new(self.json);
        self.recursion(&mut out);
        if self.outbound {
            self.callees_total(&mut out);
        }
        if self.inbound {
            self.callers_total(&mut out);
        }
        out.boolean(c"has_more", has_more);
        if has_more {
            out.boolean(c"continuation_requires_higher_budget", true);
        }
        out.boolean(c"truncated", true);
        out.text(c"truncation_reason", c"output_budget");
        out.boolean(c"output_budget_floor_exceeded", true);
        out.int(c"max_output_bytes", self.budget);
        self.omitted(&mut out, shown);
        out.text(
            c"hint",
            c"raise max_output_tokens; no identifier was sliced",
        );
        out.finish()
    }
}

unsafe extern "C" {
    fn cbm_sb_append(tree: *mut TreeBuffer, text: *const c_char);
    fn cbm_mcp_sg_qn_prefix_len(qn: *const c_char, name: *const c_char)
    -> usize;
    fn cbm_tree_scalar_str(
        tree: *mut TreeBuffer,
        key: *const c_char,
        text: *const c_char,
    );
    fn cbm_tree_scalar_int(
        tree: *mut TreeBuffer,
        key: *const c_char,
        value: c_longlong,
    );
    fn cbm_tree_scalar_bool(
        tree: *mut TreeBuffer,
        key: *const c_char,
        value: bool,
    );
    fn cbm_tree_table_header(
        tree: *mut TreeBuffer,
        key: *const c_char,
        rows: c_int,
        columns: *const *const c_char,
        column_count: c_int,
    );
    fn cbm_tree_row_begin(tree: *mut TreeBuffer);
    fn cbm_tree_row_end(tree: *mut TreeBuffer);
    fn cbm_tree_cell_str(
        tree: *mut TreeBuffer,
        text: *const c_char,
        first: bool,
    );
    fn cbm_tree_cell_int(tree: *mut TreeBuffer, value: c_longlong, first: bool);
    fn cbm_tree_cell_real(tree: *mut TreeBuffer, value: f64, first: bool);
    fn cbm_tree_cell_bool(tree: *mut TreeBuffer, value: bool, first: bool);
}
