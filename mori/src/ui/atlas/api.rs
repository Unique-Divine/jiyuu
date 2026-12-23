//! The Modules tree, the symbol bundle, scent, bridges and blast.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};

use rusqlite::params;

use super::json::{J, Obj};
use super::{
    Store, Text, c_str, each_row, int, is_test_file, real, text, with_store,
};

unsafe extern "C" {
    fn cbm_store_coverage_shadow_project(
        dst: *mut c_char,
        size: usize,
        project: *const c_char,
    );
    fn cbm_atlas_file_history_json(
        store: *mut c_void,
        project: *const c_char,
        file_path: *const c_char,
    ) -> *mut c_char;
    fn cbm_free(class: c_int, ptr: *mut c_void);
}

/// `snprintf` into a buffer of `cap` bytes: at most `cap - 1` bytes.
pub(super) fn clip(mut bytes: Vec<u8>, cap: usize) -> Vec<u8> {
    bytes.truncate(cap - 1);
    bytes
}

// ── /api/tree ────────────────────────────────────────────────────

const TREE_MAX_CHILDREN: usize = 4096;

struct Child {
    name: Vec<u8>,
    symbols: i64,
    files: i32,
    missed: i32,
    region: i32,
    region_best: i32,
    is_file: bool,
}

/// The next path component of `full` under folder `prefix` ("" is the
/// root), and whether `full` is a file directly inside it.
fn child_component<'a>(
    full: &'a [u8],
    prefix: &[u8],
) -> Option<(&'a [u8], bool)> {
    let mut rest = full;
    if !prefix.is_empty() {
        rest = full.strip_prefix(prefix)?.strip_prefix(b"/")?;
    }
    let slash = rest.iter().position(|&byte| byte == b'/');
    let component = &rest[..slash.unwrap_or(rest.len())];
    (!component.is_empty() && component.len() < 256)
        .then_some((component, slash.is_none()))
}

/// Folder `path` normalized: "" and "." are the root; trailing '/' goes.
fn tree_prefix(path: &[u8]) -> Vec<u8> {
    if path.is_empty() || path == b"." {
        return Vec::new();
    }
    let mut prefix = clip(path.to_vec(), 512);
    while prefix.last() == Some(&b'/') {
        prefix.pop();
    }
    prefix
}

pub(super) fn tree(store: &Store<'_>, path: &[u8]) -> Option<Vec<u8>> {
    let prefix = tree_prefix(path);
    let mut children: Vec<Child> = Vec::new();
    let mut by_key: HashMap<(bool, Vec<u8>), usize> = HashMap::new();
    let mut dropped = 0;
    let mut total_symbols: i64 = 0;
    let mut total_files: i32 = 0;

    let mut statement = store
        .db
        .prepare(
            "SELECT file_path, COUNT(*) FROM nodes WHERE project=?1 AND \
             file_path IS NOT NULL AND file_path != '' GROUP BY file_path",
        )
        .ok()?;
    each_row(&mut statement, [store.project()], |row| {
        let Some(file) = text(row, 0) else {
            return true;
        };
        let symbols = int(row, 1);
        let Some((component, direct)) = child_component(&file, &prefix) else {
            return true;
        };
        total_symbols += symbols;
        total_files += 1;
        let key = (direct, component.to_vec());
        let index = match by_key.get(&key) {
            Some(&index) => index,
            None if children.len() >= TREE_MAX_CHILDREN => {
                dropped += 1;
                return true;
            }
            None => {
                children.push(Child {
                    name: component.to_vec(),
                    symbols: 0,
                    files: 0,
                    missed: 0,
                    region: -1,
                    region_best: 0,
                    is_file: direct,
                });
                by_key.insert(key, children.len() - 1);
                children.len() - 1
            }
        };
        let child = &mut children[index];
        child.symbols += symbols;
        child.files += 1;
        let region = store.region(&file);
        if region >= 0 {
            // A majority vote, Boyer-Moore style: a cheap display hint.
            if child.region == region {
                child.region_best += 1;
            } else if child.region_best == 0 {
                child.region = region;
                child.region_best = 1;
            } else {
                child.region_best -= 1;
            }
        }
        true
    });
    drop(statement);

    // Missed coverage: File nodes of the shadow project under each child.
    let mut shadow = [0 as c_char; 512];
    // SAFETY: the buffer has the stated size and the project is a C string.
    unsafe {
        cbm_store_coverage_shadow_project(
            shadow.as_mut_ptr(),
            shadow.len(),
            store.project.as_ptr(),
        )
    };
    // SAFETY: snprintf left the buffer NUL terminated.
    let shadow = unsafe { CStr::from_ptr(shadow.as_ptr()) }
        .to_bytes()
        .to_vec();
    if let Ok(mut statement) = store.db.prepare(
        "SELECT file_path FROM nodes WHERE project=?1 AND label='File' AND \
         file_path IS NOT NULL",
    ) {
        each_row(&mut statement, [Text(&shadow)], |row| {
            if let Some(file) = text(row, 0)
                && let Some((component, direct)) =
                    child_component(&file, &prefix)
                && let Some(&index) = by_key.get(&(direct, component.to_vec()))
            {
                children[index].missed += 1;
            }
            true
        });
    }

    // Folders first, then more symbols, then by name.
    children.sort_by(|a, b| {
        a.is_file
            .cmp(&b.is_file)
            .then(b.symbols.cmp(&a.symbols))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut root = Obj::new();
    root.put("path", J::Str(prefix.clone()))
        .put("files", total_files)
        .put("symbols", total_symbols);
    if dropped > 0 {
        root.put("children_dropped", dropped);
    }
    let items = children
        .iter()
        .map(|child| {
            let mut full = prefix.clone();
            if !prefix.is_empty() {
                full.push(b'/');
            }
            full.extend_from_slice(&child.name);
            let mut obj = Obj::new();
            obj.put("name", J::Str(child.name.clone()))
                .put("path", J::Str(clip(full, 512)))
                .put("kind", if child.is_file { "file" } else { "dir" })
                .put("symbols", child.symbols)
                .put("files", child.files);
            if child.missed > 0 {
                obj.put("missed", child.missed);
            }
            if child.region >= 0 {
                obj.put("region", child.region);
            }
            J::Obj(obj)
        })
        .collect::<Vec<_>>();
    root.put("children", items);
    J::Obj(root).write()
}

// ── /api/symbol ──────────────────────────────────────────────────

/// Call-ish edge families on the symbol page, most certain first.
const CALLISH: &str =
    "'CALLS','CALL_REFERENCE','USAGE','HTTP_CALLS','ASYNC_CALLS'";
const CALLISH_ORDER: &str = "CASE e.type WHEN 'CALLS' THEN 0 WHEN 'CALL_REFERENCE' THEN 1 ELSE 2 END, n.id";

/// Callers (inbound) or callees of `id`, with totals and pagination.
fn connections(
    store: &Store<'_>,
    id: i64,
    inbound: bool,
    limit: i32,
    offset: i32,
) -> J {
    let (near, far) = if inbound {
        ("target_id", "source_id")
    } else {
        ("source_id", "target_id")
    };
    let project = store.project();
    let mut section = Obj::new();
    let mut total: i64 = 0;
    let mut by_type = Obj::new();
    if let Ok(mut statement) = store.db.prepare(&format!(
        "SELECT e.type, COUNT(*) FROM edges e WHERE e.project=?1 AND e.{near}=?2 \
         AND e.type IN ({CALLISH}) GROUP BY e.type"
    )) {
        each_row(&mut statement, params![project, id], |row| {
            let count = int(row, 1);
            if let Some(edge_type) = text(row, 0) {
                by_type.0.push((edge_type, J::Int(count)));
            }
            total += count;
            true
        });
    }
    section
        .put("total", total)
        .put("by_type", by_type)
        .put("limit", limit)
        .put("offset", offset);

    if let Ok(mut statement) = store.db.prepare(&format!(
        "SELECT e.type, n.id, n.label, n.name, n.file_path, n.start_line, \
         n.qualified_name FROM edges e JOIN nodes n ON n.project=e.project AND \
         n.id=e.{far} WHERE e.project=?1 AND e.{near}=?2 AND e.type IN \
         ({CALLISH}) ORDER BY {CALLISH_ORDER} LIMIT ?3 OFFSET ?4"
    )) {
        let mut items = Vec::new();
        each_row(&mut statement, params![project, id, limit, offset], |row| {
            let file = text(row, 4);
            let mut item = Obj::new();
            item.put_str("type", text(row, 0))
                .put("id", int(row, 1))
                .put_str("label", text(row, 2))
                .put_str("name", text(row, 3))
                .put_str("file_path", file.clone());
            let line = int(row, 5) as i32;
            if line > 0 {
                item.put("start_line", line);
            }
            item.put_str("qualified_name", text(row, 6));
            if let Some(file) = &file {
                let region = store.region(file);
                if region >= 0 {
                    item.put("region", region);
                }
            }
            items.push(J::Obj(item));
            true
        });
        section.put("items", items);
    }

    // The hidden remainder grouped by file (top 10 files): a bare "+N more"
    // hides who calls a high-degree node.
    let shown = offset.wrapping_add(limit);
    if total > i64::from(shown)
        && let Ok(mut statement) = store.db.prepare(&format!(
            "SELECT file_path, COUNT(*) FROM (SELECT n.file_path AS file_path FROM edges \
             e JOIN nodes n ON n.project=e.project AND n.id=e.{far} WHERE \
             e.project=?1 AND e.{near}=?2 AND e.type IN ({CALLISH}) ORDER \
             BY {CALLISH_ORDER} LIMIT -1 OFFSET ?3) WHERE file_path IS NOT NULL GROUP BY file_path \
             ORDER BY COUNT(*) DESC, file_path LIMIT 10"
        ))
    {
        let mut tail = Vec::new();
        each_row(&mut statement, params![project, id, shown], |row| {
            if let Some(file) = text(row, 0) {
                let mut item = Obj::new();
                item.put("file", J::Str(file)).put("count", int(row, 1));
                tail.push(J::Obj(item));
            }
            true
        });
        section.put("overflow_by_file", tail);
    }
    J::Obj(section)
}

/// Rows of `{id, name, file_path?, score?}` for tests and near-clones.
fn scored_rows(
    store: &Store<'_>,
    sql: &str,
    id: i64,
    score_column: Option<usize>,
) -> Option<Vec<J>> {
    let mut statement = store.db.prepare(sql).ok()?;
    let mut rows = Vec::new();
    each_row(&mut statement, params![store.project(), id], |row| {
        let mut item = Obj::new();
        item.put("id", int(row, 0))
            .put_str("name", text(row, 1))
            .put_str("file_path", text(row, 2));
        if let Some(column) = score_column {
            let score = real(row, column);
            if score > 0.0 {
                item.put("score", J::Real(score));
            }
        }
        rows.push(J::Obj(item));
        true
    });
    Some(rows)
}

pub(super) fn symbol(
    store: &Store<'_>,
    node_id: i64,
    qualified_name: Option<&[u8]>,
    limit: i32,
    offset: i32,
) -> Option<Vec<u8>> {
    let limit = if limit <= 0 || limit > 500 { 50 } else { limit };
    let offset = offset.max(0);
    let project = store.project();

    const NODE: &str = "SELECT id, label, name, qualified_name, file_path, start_line, end_line, \
         json_extract(properties,'$.docstring'), \
         json_extract(properties,'$.is_entry_point'), \
         json_extract(properties,'$.is_test'), \
         json_extract(properties,'$.is_exported') FROM nodes WHERE project=?1 AND ";
    let (mut statement, key): (_, &dyn rusqlite::ToSql) = if node_id >= 0 {
        (store.db.prepare(&format!("{NODE}id=?2")).ok()?, &node_id)
    } else {
        (
            store
                .db
                .prepare(&format!("{NODE}qualified_name=?2 ORDER BY id LIMIT 1"))
                .ok()?,
            &Text(qualified_name.unwrap_or_default()),
        )
    };
    let mut node = Obj::new();
    let mut found = None;
    each_row(&mut statement, params![project, key], |row| {
        let id = int(row, 0);
        let file = text(row, 4);
        node.put("id", id)
            .put_str("label", text(row, 1))
            .put_str("name", text(row, 2))
            .put_str("qualified_name", text(row, 3))
            .put_str("file_path", file.clone());
        let (start, end) = (int(row, 5) as i32, int(row, 6) as i32);
        if start > 0 {
            node.put("start_line", start);
        }
        if end > 0 {
            node.put("end_line", end);
        }
        node.put_str("docstring", text(row, 7).filter(|doc| !doc.is_empty()));
        for (column, flag) in
            [(8, "is_entry"), (9, "is_test"), (10, "is_exported")]
        {
            if int(row, column) as i32 != 0 {
                node.put(flag, true);
            }
        }
        found = Some((id, file));
        false
    });
    drop(statement);
    let (id, file) = found?;

    let mut root = Obj::new();
    root.put("node", node);
    if let Some(file) = &file {
        let (region, name) = store.region_named(file);
        if region >= 0 {
            let mut obj = Obj::new();
            obj.put("id", region).put_str("name", name);
            root.put("region", obj);
        }
    }
    root.put("callers", connections(store, id, true, limit, offset));
    root.put("callees", connections(store, id, false, limit, offset));

    // A panel that can only ever say "none" should not render.
    let any_data_flows = store
        .db
        .prepare(
            "SELECT 1 FROM edges WHERE project=?1 AND type='DATA_FLOWS' LIMIT 1",
        )
        .is_ok_and(|mut statement| {
            let mut any = false;
            each_row(&mut statement, [project], |_| {
                any = true;
                false
            });
            any
        });
    root.put("project_has_data_flows", any_data_flows);

    if let Some(tests) = scored_rows(
        store,
        "SELECT n.id, n.name, n.file_path FROM edges e JOIN nodes n ON \
         n.project=e.project AND n.id=e.source_id WHERE e.project=?1 AND \
         e.target_id=?2 AND e.type='TESTS' ORDER BY n.id LIMIT 50",
        id,
        None,
    ) {
        root.put("tests", tests);
    }

    // Co-change partners of the symbol's file, either direction.
    if let Some(file) = &file
        && let Ok(mut statement) = store.db.prepare(
            "SELECT o.file_path, json_extract(e.properties,'$.coupling_score') FROM nodes f \
             JOIN edges e ON e.project=f.project AND e.type='FILE_CHANGES_WITH' AND \
             (e.source_id=f.id OR e.target_id=f.id) JOIN nodes o ON o.project=f.project AND \
             o.id=CASE WHEN e.source_id=f.id THEN e.target_id ELSE e.source_id END \
             WHERE f.project=?1 AND f.label='File' AND f.file_path=?2 ORDER BY 2 DESC \
             LIMIT 20",
        )
    {
        let mut partners = Vec::new();
        each_row(&mut statement, params![project, Text(file)], |row| {
            if let Some(other) = text(row, 0) {
                let mut item = Obj::new();
                item.put("file_path", J::Str(other));
                let score = real(row, 1);
                if score > 0.0 {
                    item.put("score", J::Real(score));
                }
                partners.push(J::Obj(item));
            }
            true
        });
        root.put("co_change", partners);
    }

    // Data flows in and out, with the arg→param detail stored on the edge.
    for (near, far, field) in [
        ("target_id", "source_id", "data_in"),
        ("source_id", "target_id", "data_out"),
    ] {
        let Ok(mut statement) = store.db.prepare(&format!(
            "SELECT n.id, n.label, n.name, n.file_path, e.properties FROM edges e JOIN nodes n \
             ON n.project=e.project AND n.id=e.{far} WHERE e.project=?1 AND e.{near}=?2 \
             AND e.type='DATA_FLOWS' ORDER BY n.id LIMIT 25"
        )) else {
            continue;
        };
        let mut flows = Vec::new();
        each_row(&mut statement, params![project, id], |row| {
            let mut item = Obj::new();
            item.put("id", int(row, 0))
                .put_str("label", text(row, 1))
                .put_str("name", text(row, 2))
                .put_str("file_path", text(row, 3));
            if let Some(properties) = text(row, 4)
                && !properties.is_empty()
                && properties != b"{}"
                && let Some(detail) = J::parse(&properties)
            {
                item.put("detail", detail);
            }
            flows.push(J::Obj(item));
            true
        });
        root.put(field, flows);
    }

    // Recent history and ownership of the file: the rationale proxy.
    if let Some(file) = file.as_deref().and_then(super::c_string) {
        // SAFETY: the store and strings are live; the result is an OTHER
        // string this block frees.
        let history = unsafe {
            let history = cbm_atlas_file_history_json(
                store.raw,
                store.project.as_ptr(),
                file.as_ptr(),
            );
            let copy = c_str(history).map(|text| text.to_bytes().to_vec());
            cbm_free(super::OTHER, history.cast());
            copy
        };
        if let Some(history) = history.as_deref().and_then(J::parse) {
            root.put("file_history", history);
        }
    }

    if let Some(similar) = scored_rows(
        store,
        "SELECT n.id, n.name, n.file_path, json_extract(e.properties,'$.score') FROM \
         edges e JOIN nodes n ON n.project=e.project AND n.id=CASE WHEN e.source_id=?2 \
         THEN e.target_id ELSE e.source_id END WHERE e.project=?1 AND \
         e.type='SIMILAR_TO' AND (e.source_id=?2 OR e.target_id=?2) ORDER BY n.id \
         LIMIT 20",
        id,
        Some(3),
    ) {
        root.put("similar", similar);
    }
    J::Obj(root).write()
}

// ── /api/scent ───────────────────────────────────────────────────

const SCENT_MAX_MATCHES: i64 = 50_000;
const MAX_REGIONS: usize = 4096;

pub(super) fn scent(store: &Store<'_>, query: &[u8]) -> Option<Vec<u8>> {
    if query.len() < 2 {
        return None;
    }
    // Escape LIKE wildcards so a literal "_" stays literal.
    let mut pattern = vec![b'%'];
    for &byte in query {
        if pattern.len() >= 509 {
            break;
        }
        if matches!(byte, b'%' | b'_' | b'\\') {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    pattern.push(b'%');

    let mut statement = store
        .db
        .prepare(
            "SELECT file_path FROM nodes WHERE project=?1 AND name LIKE ?2 \
             ESCAPE '\\' COLLATE NOCASE AND file_path IS NOT NULL \
             AND label NOT IN ('File','Folder')",
        )
        .ok()?;
    let mut counts = vec![0_i64; MAX_REGIONS];
    let (mut total, mut unmapped, mut capped) = (0_i64, 0_i64, false);
    each_row(
        &mut statement,
        params![store.project(), Text(&pattern)],
        |row| {
            if total >= SCENT_MAX_MATCHES {
                capped = true;
                return false;
            }
            total += 1;
            let region = text(row, 0).map_or(-1, |file| store.region(&file));
            match usize::try_from(region) {
                Ok(region) if region < MAX_REGIONS => counts[region] += 1,
                _ => unmapped += 1,
            }
            true
        },
    );

    let mut root = Obj::new();
    root.put("query", J::Str(query.to_vec()))
        .put("total", total)
        .put("unmapped", unmapped)
        .put("capped", capped)
        .put("regions", region_counts(&counts, |_| None));
    J::Obj(root).write()
}

fn region_counts(
    counts: &[i64],
    mut name: impl FnMut(usize) -> Option<Vec<u8>>,
) -> Vec<J> {
    counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count != 0)
        .map(|(region, count)| {
            let mut obj = Obj::new();
            obj.put("region", region as i64)
                .put_str("name", name(region))
                .put("count", *count);
            J::Obj(obj)
        })
        .collect()
}

// ── /api/bridges ─────────────────────────────────────────────────
// Ranked by distinct foreign regions a node calls into, cross-call count as
// the tiebreak. Inbound calls are ignored and test files excluded.

const BRIDGE_TRACK: usize = 8;
const BRIDGE_TOP: usize = 5;
const BRIDGE_EDGE_CAP: i64 = 2_000_000;

struct Bridge {
    id: i64,
    regions: Vec<i32>,
    cross_calls: i64,
}

pub(super) fn bridges(store: &Store<'_>) -> Option<Vec<u8>> {
    let mut nodes: Vec<Option<Bridge>> = Vec::new();
    let mut index: HashMap<i64, usize> = HashMap::new();
    let mut scanned: i64 = 0;
    if let Ok(mut statement) = store.db.prepare(
        "SELECT e.source_id, ns.file_path, e.target_id, nt.file_path FROM \
         edges e JOIN nodes ns ON ns.project=e.project AND ns.id=e.source_id \
         JOIN nodes nt ON nt.project=e.project AND nt.id=e.target_id WHERE \
         e.project=?1 AND e.type='CALLS'",
    ) {
        each_row(&mut statement, [store.project()], |row| {
            if scanned >= BRIDGE_EDGE_CAP {
                return false;
            }
            scanned += 1;
            let (Some(source_file), Some(target_file)) =
                (text(row, 1), text(row, 3))
            else {
                return true;
            };
            if is_test_file(&source_file) {
                return true;
            }
            let source_region = store.region(&source_file);
            let target_region = store.region(&target_file);
            if source_region < 0
                || target_region < 0
                || source_region == target_region
            {
                return true;
            }
            let id = int(row, 0);
            let at = *index.entry(id).or_insert_with(|| {
                nodes.push(Some(Bridge {
                    id,
                    regions: Vec::new(),
                    cross_calls: 0,
                }));
                nodes.len() - 1
            });
            let node = nodes[at]
                .as_mut()
                .expect("bridge nodes leave only when picked");
            node.cross_calls += 1;
            if !node.regions.contains(&target_region)
                && node.regions.len() < BRIDGE_TRACK
            {
                node.regions.push(target_region);
            }
            true
        });
    }

    let mut root = Obj::new();
    root.put("cross_edges_scanned", scanned);
    let mut picked = Vec::new();
    let mut pick = 0;
    while pick < BRIDGE_TOP {
        // The first node with the most regions, then the most cross calls.
        let mut best: Option<usize> = None;
        for (at, node) in nodes.iter().enumerate() {
            let Some(node) = node else { continue };
            let better =
                best.and_then(|best| nodes[best].as_ref())
                    .is_none_or(|have| {
                        node.regions.len() > have.regions.len()
                            || (node.regions.len() == have.regions.len()
                                && node.cross_calls > have.cross_calls)
                    });
            if better {
                best = Some(at);
            }
        }
        let Some(node) = best.and_then(|best| nodes[best].take()) else {
            break;
        };
        if node.regions.len() < 2 {
            break;
        }
        pick += 1;
        let Ok(mut statement) = store.db.prepare(
            "SELECT name, file_path, qualified_name FROM nodes WHERE \
             project=?1 AND id=?2 AND label NOT IN ('File','Folder') LIMIT 1",
        ) else {
            continue;
        };
        let mut row_found = false;
        each_row(&mut statement, params![store.project(), node.id], |row| {
            let mut obj = Obj::new();
            obj.put("id", node.id)
                .put_str("name", text(row, 0))
                .put_str("file_path", text(row, 1))
                .put_str("qualified_name", text(row, 2))
                .put("regions", node.regions.len() as i64)
                .put("cross_calls", node.cross_calls);
            picked.push(J::Obj(obj));
            row_found = true;
            false
        });
        if !row_found {
            // A File node slipped in: skip it without using a slot.
            pick -= 1;
        }
    }
    root.put("bridges", picked);
    J::Obj(root).write()
}

// ── /api/blast ───────────────────────────────────────────────────

const BLAST_MAX_FILES: i32 = 200;

pub(super) fn blast(store: &Store<'_>, files_csv: &[u8]) -> Option<Vec<u8>> {
    if files_csv.is_empty() {
        return None;
    }
    let mut counts = vec![0_i64; MAX_REGIONS];
    let mut names: Vec<Option<Vec<u8>>> = vec![None; MAX_REGIONS];
    let (mut files, mut unmapped, mut truncated) = (0_i32, 0_i32, false);
    for file in files_csv
        .split(|&byte| byte == b',')
        .filter(|file| !file.is_empty())
    {
        if files >= BLAST_MAX_FILES {
            truncated = true;
            break;
        }
        files += 1;
        let (region, name) = store.region_named(file);
        match usize::try_from(region) {
            Ok(region) if region < MAX_REGIONS => {
                counts[region] += 1;
                if names[region].is_none() {
                    names[region] = name;
                }
            }
            _ => unmapped += 1,
        }
    }
    let mut root = Obj::new();
    root.put("files", files)
        .put("unmapped", unmapped)
        .put("truncated", truncated)
        .put(
            "regions",
            region_counts(&counts, |region| names[region].take()),
        );
    J::Obj(root).write()
}

// ── C entry points ───────────────────────────────────────────────

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_tree_json(
    store: *mut c_void,
    project: *const c_char,
    path: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and C strings.
    let path = unsafe { c_str(path) }
        .map(CStr::to_bytes)
        .unwrap_or_default();
    unsafe { with_store(store, project, |store| tree(store, path)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_symbol_json(
    store: *mut c_void,
    project: *const c_char,
    node_id: i64,
    qualified_name: *const c_char,
    limit: c_int,
    offset: c_int,
) -> *mut c_char {
    // SAFETY: C passes a live store and C strings.
    let qualified_name = unsafe { c_str(qualified_name) }.map(CStr::to_bytes);
    unsafe {
        with_store(store, project, |store| {
            symbol(store, node_id, qualified_name, limit, offset)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_scent_json(
    store: *mut c_void,
    project: *const c_char,
    query: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and C strings.
    let Some(query) = (unsafe { c_str(query) }) else {
        return std::ptr::null_mut();
    };
    unsafe { with_store(store, project, |store| scent(store, query.to_bytes())) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_bridges_json(
    store: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and a C string.
    unsafe { with_store(store, project, bridges) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_blast_json(
    store: *mut c_void,
    project: *const c_char,
    files_csv: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and C strings.
    let Some(files) = (unsafe { c_str(files_csv) }) else {
        return std::ptr::null_mut();
    };
    unsafe { with_store(store, project, |store| blast(store, files.to_bytes())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_components_follow_the_folder() {
        assert_eq!(child_component(b"src/a.c", b""), Some((&b"src"[..], false)));
        assert_eq!(child_component(b"a.c", b""), Some((&b"a.c"[..], true)));
        assert_eq!(
            child_component(b"src/a.c", b"src"),
            Some((&b"a.c"[..], true))
        );
        assert_eq!(child_component(b"srcx/a.c", b"src"), None);
        assert_eq!(child_component(b"src/", b"src"), None);
        assert_eq!(child_component(b"src//a", b"src"), None);
        assert_eq!(child_component(&[b'a'; 256], b""), None);
        assert_eq!(tree_prefix(b"."), b"");
        assert_eq!(tree_prefix(b"src//"), b"src");
    }
}
