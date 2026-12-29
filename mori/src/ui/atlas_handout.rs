//! The codebase handout: one self-contained HTML page that explains a project
//! to a newcomer, generated from the graph.
//!
//! No text comes from a model. Sections with nothing to say are left out,
//! caps are declared inline, and no host path is in the page, because it is
//! meant to be shared.

use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt::Write as _;

use rusqlite::Connection;
use serde_json::Value;

use crate::ffi_output;
use crate::ui_atlas::{OtherText, Store, c_bytes, json_int, reply_to_c};
use crate::ui_atlas_metrics::metrics_json;

const SHOWN_REGIONS: usize = 20;
const SHOWN_FLOWS: usize = 10;

unsafe extern "C" {
    fn cbm_layout_regions_json(
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_atlas_flows_json(
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_atlas_bridges_json(
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
}

type Producer = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char;

const STYLE: &str = "\
body{margin:0;background:#FBFCFD;color:#1A2128;font:15px/1.55 -apple-system,\
'Segoe UI',Roboto,Helvetica,Arial,sans-serif;}
main{max-width:860px;margin:0 auto;padding:40px 24px 80px;}
h1{font-size:26px;line-height:1.15;margin:0 0 6px;}
h2{font-size:18px;margin:36px 0 10px;border-bottom:1px solid #D7DEE4;\
padding-bottom:5px;}
p{margin:0 0 12px;}
.muted{color:#5C6870;font-size:13px;}
.accent{color:#1E7FB8;}
table{border-collapse:collapse;width:100%;font-size:13.5px;margin:10px 0 4px;}
th{font-size:11.5px;text-transform:uppercase;letter-spacing:.06em;\
color:#5C6870;text-align:left;padding:6px 10px;border-bottom:1px solid #C9D1D8;}
td{padding:5px 10px;border-bottom:1px solid #E4E9EE;vertical-align:top;}
td.num{text-align:right;font-variant-numeric:tabular-nums;\
font-family:ui-monospace,Menlo,Consolas,monospace;font-size:12.5px;}
code{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:.9em;\
background:#EEF2F5;padding:1px 4px;border-radius:3px;}
.why{color:#5C6870;font-size:13px;margin-top:2px;}
";

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A member's text, escaped. Empty when it is not a string.
fn text(object: &Value, key: &str) -> String {
    escape(object[key].as_str().unwrap_or_default())
}

fn rows<'a>(document: &'a Value, key: &str) -> &'a [Value] {
    document[key].as_array().map_or(&[], Vec::as_slice)
}

fn cohesion_word(cohesion: f64) -> &'static str {
    if cohesion >= 0.7 {
        "tightly connected"
    } else if cohesion >= 0.4 {
        "moderately connected"
    } else {
        "loosely connected"
    }
}

struct Facts {
    regions: Value,
    bridges: Value,
    flows: Value,
    metrics: Value,
}

fn write_regions(page: &mut String, document: &Value) -> std::fmt::Result {
    if !document["regions"].is_array() {
        return Ok(());
    }
    let regions = rows(document, "regions");
    write!(
        page,
        "<p class=\"muted\">{} symbols in {} regions",
        json_int(document, "total_nodes"),
        regions.len()
    )?;
    let unmapped = json_int(document, "unmapped_nodes");
    if unmapped > 0 {
        write!(page, " ({unmapped} outside any region)")?;
    }
    page.push_str(".</p>\n");
    if regions.is_empty() {
        return Ok(());
    }
    page.push_str(
        "<h2>The map — regions of related code</h2>\n\
         <p class=\"why\">Regions are call communities: code that talks to \
         itself far more than to the rest. Names come from the dominant \
         folder; the hub is the most-connected symbol inside.</p>\n<table>\n\
         <tr><th>Region</th><th>Hub</th><th>Symbols</th><th>Files</th>\
         <th>Cohesion</th></tr>\n",
    );
    for region in regions.iter().take(SHOWN_REGIONS) {
        // An integer is not a real to the C reader either.
        let cohesion = Some(&region["cohesion"])
            .filter(|cohesion| cohesion.is_f64())
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        writeln!(
            page,
            "<tr><td>{}</td><td><code>{}</code></td><td class=\"num\">{}</td>\
             <td class=\"num\">{}</td><td>{} ({cohesion:.2})</td></tr>",
            text(region, "name"),
            text(region, "hub"),
            json_int(region, "members"),
            json_int(region, "files"),
            cohesion_word(cohesion)
        )?;
    }
    page.push_str("</table>\n");
    if regions.len() > SHOWN_REGIONS {
        writeln!(
            page,
            "<p class=\"muted\">{SHOWN_REGIONS} of {} regions shown — the \
             rest are smaller.</p>",
            regions.len()
        )?;
    }
    Ok(())
}

fn write_bridges(page: &mut String, document: &Value) -> std::fmt::Result {
    let bridges = rows(document, "bridges");
    if bridges.is_empty() {
        return Ok(());
    }
    page.push_str(
        "<h2>Boundary spanners — where regions meet</h2>\n\
         <p class=\"why\">These call into the most distinct regions. Changes \
         here ripple furthest; mention them when a task spans areas.</p>\n\
         <table>\n<tr><th>Symbol</th><th>File</th><th>Regions reached</th>\
         <th>Cross calls</th></tr>\n",
    );
    for bridge in bridges {
        writeln!(
            page,
            "<tr><td><code>{}</code></td><td>{}</td><td class=\"num\">{}</td>\
             <td class=\"num\">{}</td></tr>",
            text(bridge, "name"),
            text(bridge, "file_path"),
            json_int(bridge, "regions"),
            json_int(bridge, "cross_calls")
        )?;
    }
    page.push_str("</table>\n");
    Ok(())
}

fn write_flows(page: &mut String, document: &Value) -> std::fmt::Result {
    let flows = rows(document, "flows");
    if flows.is_empty() {
        return Ok(());
    }
    page.push_str(
        "<h2>Main journeys — entry to effect</h2>\n\
         <p class=\"why\">Ranked walks from an entry point to a terminal \
         effect over resolved calls. Read one before touching the code it \
         crosses.</p>\n<table>\n<tr><th>Journey</th><th>Steps</th>\
         <th>Scope</th></tr>\n",
    );
    for flow in flows.iter().take(SHOWN_FLOWS) {
        writeln!(
            page,
            "<tr><td><code>{}</code></td><td class=\"num\">{}</td>\
             <td>{}</td></tr>",
            text(flow, "label"),
            json_int(flow, "steps"),
            if flow["cross_region"] == true {
                "crosses regions"
            } else {
                "one region"
            }
        )?;
    }
    writeln!(
        page,
        "</table>\n<p class=\"muted\">{} of {} detected journeys shown, \
         walked from {} callables.</p>",
        flows.len().min(SHOWN_FLOWS),
        flows.len(),
        json_int(document, "callable_total")
    )
}

fn write_churn(page: &mut String, metrics: &Value) -> std::fmt::Result {
    if metrics.is_null() {
        return Ok(());
    }
    if metrics["churn_available"] != true {
        page.push_str(
            "<h2>Where change concentrates</h2>\n<p class=\"muted\">No \
             readable git history at the indexed root, so churn cannot be \
             computed — this section would be guesswork and is omitted.</p>\n",
        );
        return Ok(());
    }
    let risky = rows(metrics, "top_churn_complex");
    if risky.is_empty() {
        return Ok(());
    }
    page.push_str(
        "<h2>Where change concentrates — churn × complexity</h2>\n\
         <p class=\"why\">Files that are both complicated and edited often: \
         the head of this list is where refactoring pays first.</p>\n<table>\n\
         <tr><th>File</th><th>Complexity</th><th>Commits (1y)</th></tr>\n",
    );
    for file in risky {
        writeln!(
            page,
            "<tr><td>{}</td><td class=\"num\">{}</td>\
             <td class=\"num\">{}</td></tr>",
            text(file, "file"),
            json_int(file, "value"),
            json_int(file, "commits")
        )?;
    }
    page.push_str("</table>\n");
    Ok(())
}

fn page(
    project: &str,
    facts: &Facts,
    generated: &str,
) -> Result<String, std::fmt::Error> {
    let project = escape(project);
    let mut page = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n\
         <meta charset=\"utf-8\">\n<meta name=\"viewport\" \
         content=\"width=device-width, initial-scale=1\">\n\
         <title>{project} — codebase handout</title>\n<style>\n{STYLE}\
         </style>\n</head>\n<body>\n<main>\n<h1>{project}</h1>\n\
         <p class=\"muted\">A handout for newcomers, generated from the code \
         graph. Every number below is computed from indexed structure — no \
         summaries were written by a model. Verify anything with the \
         <code>mori-graph</code> tools.</p>\n"
    );
    write_regions(&mut page, &facts.regions)?;
    write_bridges(&mut page, &facts.bridges)?;
    write_flows(&mut page, &facts.flows)?;
    write_churn(&mut page, &facts.metrics)?;
    write!(
        page,
        "<p class=\"muted\" style=\"margin-top:40px\">Generated {generated} \
         by CBM Atlas from the indexed graph. Regenerate after re-indexing; \
         do not edit by hand.</p>\n</main>\n</body>\n</html>\n"
    )?;
    Ok(page)
}

pub(super) fn handout_html(store: Store, project: &CStr) -> Option<Vec<u8>> {
    let read = |producer: Producer| {
        // SAFETY: the store is open, and each producer returns NULL or an
        // unowned OTHER string.
        unsafe {
            OtherText::from_c(producer(store.raw(), ffi_output::c_str(project)))
        }
        .and_then(|json| serde_json::from_slice(json.bytes()).ok())
        .unwrap_or(Value::Null)
    };
    let facts = Facts {
        regions: read(cbm_layout_regions_json),
        metrics: metrics_json(store, project.to_bytes())
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default(),
        flows: read(cbm_atlas_flows_json),
        bridges: read(cbm_atlas_bridges_json),
    };
    // Not the project's store: the page is also served when that is unreadable.
    let generated: String = Connection::open_in_memory()
        .ok()?
        .query_row("SELECT strftime('%Y-%m-%d %H:%M UTC')", [], |row| {
            row.get(0)
        })
        .ok()?;
    page(project.to_str().ok()?, &facts, &generated)
        .ok()
        .map(String::into_bytes)
}

/// C passes NULL or an open store it keeps on this thread, and NULL or a live
/// NUL-terminated project name.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_handout_html(
    store: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    reply_to_c(|| {
        // SAFETY: C keeps the name and the store live through this call.
        let project = CString::new(unsafe { c_bytes(project) }?).ok()?;
        // SAFETY: as above.
        handout_html(unsafe { Store::borrow(store) }?, &project)
    })
}
