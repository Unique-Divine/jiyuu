//! Tool get_graph_schema: the node labels and edge types of one project.

use std::cmp::Reverse;
use std::ffi::{CStr, c_char, c_int, c_void};

use super::output::{Fields, Json};
use crate::architecture::native::{CountRow, Schema};
use crate::ffi_output::{self, c_str};
use crate::request::{Arguments, Reply, Request, Store};

const ADR_HINT: &CStr = c"No ADR found. Use manage_adr(mode='update') to \
persist architectural decisions across sessions. Run \
get_architecture(aspects=['all']) first.";

/// Mirrors cbm_mcp_graph_schema_options_t.
#[repr(C)]
struct Options {
    limit: c_int,
    offset: c_int,
    include_properties: bool,
}

pub(super) fn handle(request: &Request<'_>) -> Reply {
    let project = request.project();
    let store = match request.store(project.as_deref()) {
        Ok(store) => store,
        Err(reply) => return reply,
    };
    let project = project.expect("a store has a project");
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let full = arguments.string("diagnostics").as_deref() == Some(c"full");
    let options = Options {
        limit: arguments.int("limit", 50).clamp(1, 500),
        offset: arguments.int("offset", 0).max(0),
        include_properties: full,
    };
    // SAFETY: C reads the live strings and options, and returns an owned
    // result when a reader is registered.
    let overridden = unsafe {
        Reply::owned(cbm_mcp_try_read_override(
            c"get_graph_schema".as_ptr(),
            c_str(request.arguments),
            ffi_output::lend(&options).cast(),
            store.as_ptr(),
            c_str(&project),
        ))
    };
    overridden.unwrap_or_else(|| {
        Reply::from_json(
            request.arguments,
            render(&store, &project, &options).finish().as_deref(),
        )
    })
}

fn render(store: &Store<'_>, project: &CStr, options: &Options) -> Json {
    let full = options.include_properties;
    let schema = if full {
        Schema::read_with_properties(store, project)
    } else {
        Schema::read(store, project, None)
    };
    let nodes = schema.node_labels().iter().map(|row| (false, row));
    let edges = schema.edge_types().iter().map(|row| (true, row));
    let mut records: Vec<(bool, &CountRow)> = nodes.chain(edges).collect();
    records
        .sort_by_key(|(edge, row)| (*edge, Reverse(row.count), row.name.get()));

    let total = records.len();
    let start = (options.offset as usize).min(total);
    let end = (start + options.limit as usize).min(total);
    let mut json = Json::object();
    for (section, name, edges) in [
        (c"node_labels", c"label", false),
        (c"edge_types", c"type", true),
    ] {
        json.key(section);
        json.open(b'[');
        for (edge, row) in &records[start..end] {
            if *edge != edges {
                continue;
            }
            json.open(b'{');
            json.key(name);
            json.text(row.name.get());
            json.key(c"count");
            json.int(row.count);
            if full {
                let keys = row.properties().iter().map(|key| key.get());
                json.key(c"properties");
                json.texts(keys.filter(|key| edges || !is_internal(key)));
            }
            json.close(b'}');
        }
        json.close(b']');
    }
    let mut fields = Fields::default();
    fields.add(c"total", total);
    fields.add(c"returned", end - start);
    fields.add(c"has_more", end < total);
    fields.add_if(end < total, c"next_offset", end);
    // SAFETY: C reads the live store and the terminated name.
    let adr =
        unsafe { cbm_mcp_project_adr_presence(store.as_ptr(), c_str(project)) };
    fields.add_if(adr >= 0, c"adr_present", adr != 0);
    fields.add_if(adr == 0 && full, c"adr_hint", ADR_HINT);
    json.fields(&fields);
    json
}

/// Similarity data of a node, which no reply shows.
pub(super) fn is_internal(property: &CStr) -> bool {
    matches!(property.to_bytes(), b"fp" | b"sp" | b"bt")
}

// Keep in sync with the graph query ABI assertions in tests/test_mcp.c.
const _: () = assert!(std::mem::size_of::<Options>() == 12);

unsafe extern "C" {
    fn cbm_mcp_try_read_override(
        tool: *const c_char,
        arguments: *const c_char,
        options: *const c_void,
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_project_adr_presence(
        store: *mut c_void,
        project: *const c_char,
    ) -> c_int;
}
