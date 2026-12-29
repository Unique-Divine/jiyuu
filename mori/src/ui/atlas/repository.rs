//! The semantic repository map, independent of the layout's node budget.

use std::ffi::{CStr, c_char, c_int, c_void};

use super::json::{J, Obj};
use super::{Store, c_string, each_row, int, is_null, real, text, with_store};

unsafe extern "C" {
    fn cbm_store_generation(
        store: *mut c_void,
        buf: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_qn_to_package(qualified_name: *const c_char) -> *const c_char;
}

const LABELS: &str = "('File','Module','Function','Method','Class','Interface','Struct','Enum','Route')";
const RELATIONS: &str =
    "('CALLS','IMPORTS','USAGE','INHERITS','IMPLEMENTS','DATA_FLOWS')";
const MAX_NODES: i64 = 20_000;
const MAX_EDGES: usize = 100_000;

/// `map_text`: only non-empty text is written.
fn put_text(obj: &mut Obj, key: &str, value: Option<Vec<u8>>) {
    obj.put_str(key, value.filter(|value| !value.is_empty()));
}

fn package_name(qualified_name: &[u8]) -> Vec<u8> {
    let Some(qualified_name) = c_string(qualified_name) else {
        return Vec::new();
    };
    // SAFETY: the helper returns a thread-local or static C string, copied
    // before any other call can reuse it.
    unsafe { CStr::from_ptr(cbm_qn_to_package(qualified_name.as_ptr())) }
        .to_bytes()
        .to_vec()
}

/// The map of one project. Counts, edges, locations and the generation
/// come from one read transaction.
pub(super) fn repository(store: &Store<'_>) -> Option<Vec<u8>> {
    store.db.execute_batch("BEGIN").ok()?;
    let map = read(store);
    let finished = map.is_some() && store.db.execute_batch("COMMIT").is_ok();
    if !finished {
        let _ = store.db.execute_batch("ROLLBACK");
        return None;
    }
    map
}

fn read(store: &Store<'_>) -> Option<Vec<u8>> {
    let project = store.project();
    let mut root = Obj::new();
    root.put("project", J::Str(store.project.to_bytes().to_vec()))
        .put("nodes", J::Arr(Vec::new()))
        .put("edges", J::Arr(Vec::new()))
        .put(
            "node_scope",
            "files, modules, callables, types and routes; variables omitted",
        );

    let mut statement = store
        .db
        .prepare(&format!(
            "SELECT indexed_at,(SELECT count(*) FROM nodes WHERE project=?1 AND label \
             IN {LABELS}),(SELECT count(*) FROM edges WHERE project=?1 AND type IN {RELATIONS}),\
             (SELECT count(*) FROM nodes WHERE project=?1) FROM projects WHERE name=?1"
        ))
        .ok()?;
    let mut totals = None;
    each_row(&mut statement, [project], |row| {
        put_text(&mut root, "indexed_at", text(row, 0));
        totals = Some((int(row, 1), int(row, 2)));
        root.put("total_nodes", int(row, 1))
            .put("total_edges", int(row, 2))
            .put("indexed_total_nodes", int(row, 3));
        false
    });
    drop(statement);
    let (total_nodes, total_edges) = totals?;

    let mut generation = [0 as c_char; 128];
    // SAFETY: the buffer has the stated size; the store is live.
    unsafe {
        cbm_store_generation(
            store.raw,
            generation.as_mut_ptr(),
            generation.len(),
        )
    };
    // SAFETY: the buffer started zeroed and the helper writes C strings.
    let generation = unsafe { CStr::from_ptr(generation.as_ptr()) }
        .to_bytes()
        .to_vec();
    root.put("generation", J::Str(generation));

    let mut statement = store
        .db
        .prepare(&format!(
            "SELECT id,label,name,qualified_name,file_path,start_line,end_line,\
             substr(json_extract(properties,'$.docstring'),1,280),\
             coalesce(json_extract(properties,'$.is_entry_point'),json_extract(\
             properties,'$.is_entry'),0),\
             coalesce(json_extract(properties,'$.is_test'),0),\
             coalesce(json_extract(properties,'$.is_exported'),0) \
             FROM nodes WHERE project=?1 AND label IN {LABELS} ORDER BY file_path,id LIMIT 20000"
        ))
        .ok()?;
    let mut nodes = Vec::new();
    let read_all = each_row(&mut statement, [project], |row| {
        let mut node = Obj::new();
        node.put("id", int(row, 0));
        put_text(&mut node, "label", text(row, 1));
        put_text(&mut node, "name", text(row, 2));
        let qualified_name = text(row, 3);
        put_text(&mut node, "qualified_name", qualified_name.clone());
        if let Some(qualified_name) = qualified_name {
            node.put("package_name", J::Str(package_name(&qualified_name)));
        }
        put_text(&mut node, "file_path", text(row, 4));
        node.put("start_line", int(row, 5))
            .put("end_line", int(row, 6));
        put_text(&mut node, "docstring", text(row, 7));
        node.put("is_entry", int(row, 8) as i32 != 0)
            .put("is_test", int(row, 9) as i32 != 0)
            .put("is_exported", int(row, 10) as i32 != 0);
        nodes.push(J::Obj(node));
        true
    });
    drop(statement);
    if !read_all {
        return None;
    }

    let mut statement = store
        .db
        .prepare(&format!(
            "WITH selected AS (SELECT id FROM nodes WHERE project=?1 AND label IN {LABELS} \
             ORDER BY file_path,id LIMIT 20000) \
             SELECT id,source_id,target_id,type,json_extract(properties,'$.line'),\
             CASE WHEN json_type(properties,'$.strategy')='text' THEN \
             json_extract(properties,'$.strategy') END,\
             CASE WHEN json_type(properties,'$.confidence') IN ('integer','real') THEN \
             json_extract(properties,'$.confidence') END FROM edges \
             WHERE project=?1 AND type IN {RELATIONS} \
             AND source_id IN selected AND target_id IN selected \
             ORDER BY id LIMIT 100001"
        ))
        .ok()?;
    let mut edges = Vec::new();
    let mut count = 0;
    let read_all = each_row(&mut statement, [project], |row| {
        count += 1;
        if count > MAX_EDGES {
            return false;
        }
        let mut edge = Obj::new();
        edge.put("id", int(row, 0))
            .put("source", int(row, 1))
            .put("target", int(row, 2));
        put_text(&mut edge, "type", text(row, 3));
        if !is_null(row, 4) {
            edge.put("line", int(row, 4));
        }
        put_text(&mut edge, "strategy", text(row, 5));
        if !is_null(row, 6) && real(row, 6).is_finite() {
            edge.put("confidence", J::Real(real(row, 6)));
        }
        edges.push(J::Obj(edge));
        true
    });
    drop(statement);
    if !read_all && count <= MAX_EDGES {
        return None;
    }

    let edges_truncated = count > MAX_EDGES || total_edges > edges.len() as i64;
    root.put("nodes_truncated", total_nodes > MAX_NODES)
        .put("edges_truncated", edges_truncated)
        .put(
            "edge_scope",
            "recorded relation types between retained semantic nodes; other endpoints omitted",
        );
    *root.get_mut("nodes")? = J::Arr(nodes);
    *root.get_mut("edges")? = J::Arr(edges);
    J::Obj(root).write()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_atlas_repository_json(
    store: *mut c_void,
    project: *const c_char,
) -> *mut c_char {
    // SAFETY: C passes a live store and a C string.
    unsafe { with_store(store, project, repository) }
}
