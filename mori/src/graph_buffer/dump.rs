//! Assemble final IDs in insertion order. The page writer borrows all rows.
static EMPTY: [c_char; 1] = [0];
use super::*;
use std::ffi::{CString, c_long};
use std::sync::RwLock;

const DUMP: i32 = 9;
type Writer = unsafe extern "C" fn(*const Dump) -> i32;
static WRITER: RwLock<Option<Writer>> = RwLock::new(None);

#[unsafe(no_mangle)]
extern "C" fn cbm_gbuf_set_staged_writer(writer: Option<Writer>) {
    if let Ok(mut slot) = WRITER.write() {
        *slot = writer;
    }
}

unsafe extern "C" {
    fn cbm_writer_open(path: *const c_char) -> *mut c_void;
    fn cbm_writer_append_nodes(
        w: *mut c_void,
        n: *const DumpNode,
        count: i32,
    ) -> i32;
    fn cbm_writer_finalize(
        w: *mut c_void,
        project: *const c_char,
        root: *const c_char,
        time: *const c_char,
        nodes: *mut DumpNode,
        n: i32,
        edges: *mut DumpEdge,
        e: i32,
        v: *mut DumpVector,
        nv: i32,
        t: *mut DumpTokenVector,
        nt: i32,
    ) -> i32;
    fn cbm_mem_budget() -> usize;
    fn cbm_mem_should_relieve() -> bool;
    fn cbm_mem_collect();
    fn cbm_log(level: i32, message: *const c_char, ...);
    fn cbm_profile_is_active() -> bool;
    fn cbm_profile_now(start: *mut libc::timespec);
    fn cbm_profile_log_elapsed(
        phase: *const c_char,
        sub: *const c_char,
        start: *const libc::timespec,
        items: c_long,
    );
}

fn start() -> Option<libc::timespec> {
    // SAFETY: native profiling is configured before indexing begins.
    unsafe {
        if !cbm_profile_is_active() {
            return None;
        }
        let mut t = std::mem::zeroed();
        cbm_profile_now(&mut t);
        Some(t)
    }
}
fn finish(t: Option<libc::timespec>, phase: &CStr, count: i32) {
    if let Some(t) = t {
        // SAFETY: the profiler reads the local timestamp and static phase name synchronously.
        unsafe {
            cbm_profile_log_elapsed(
                c"dump".as_ptr(),
                phase.as_ptr(),
                &t,
                count.into(),
            )
        }
    }
}
fn number(n: i32) -> CString {
    CString::new(n.to_string()).expect("decimal integer")
}
fn report(rc: i32, errno: i32, n: i32, e: i32) -> i32 {
    let nodes = number(n);
    let edges = number(e);
    let end = ptr::null::<c_char>();
    // SAFETY: every key/value string lives through the NULL-terminated variadic call.
    unsafe {
        if rc == 0 {
            cbm_log(
                1,
                c"gbuf.dump".as_ptr(),
                c"nodes".as_ptr(),
                nodes.as_ptr(),
                c"edges".as_ptr(),
                edges.as_ptr(),
                end,
            );
        } else {
            let code = number(rc);
            let reason = number(errno);
            cbm_log(
                3,
                c"gbuf.dump_failed".as_ptr(),
                c"rc".as_ptr(),
                code.as_ptr(),
                c"nodes".as_ptr(),
                nodes.as_ptr(),
                c"edges".as_ptr(),
                edges.as_ptr(),
                if errno == 0 { end } else { c"errno".as_ptr() },
                reason.as_ptr(),
                end,
            );
        }
    }
    rc
}
fn timestamp() -> CString {
    // SAFETY: libc writes to a local tm with the platform layout.
    unsafe {
        let time = libc::time(ptr::null_mut());
        let mut tm = std::mem::zeroed();
        #[cfg(unix)]
        let ok = !libc::gmtime_r(&time, &mut tm).is_null();
        #[cfg(windows)]
        let ok = libc::gmtime_s(&mut tm, &time) == 0;
        if !ok {
            return c"1970-01-01T00:00:00Z".to_owned();
        }
        CString::new(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        ))
        .expect("UTC timestamp")
    }
}

fn remap(ids: &[i64], id: i64) -> i64 {
    ids.get(id as usize).copied().unwrap_or(0)
}

fn vectors(rows: &mut DumpRows, ids: &[i64]) {
    let t = start();
    let v = &mut rows.vectors;
    let before = v.count;
    let mut kept = 0;
    for i in 0..before as usize {
        let mut row = v.slice()[i];
        row.node_id = remap(ids, row.node_id);
        if row.node_id > 0 {
            v.slice_mut()[kept] = row;
            kept += 1;
        } else {
            // SAFETY: the removed payload has no remaining owner in the compacted array.
            unsafe {
                cbm_free(SEMANTIC, row.vector.cast_mut().cast());
            }
        }
    }
    v.count = kept as i32;
    if v.count != before {
        let a = number(v.count);
        let b = number(before - v.count);
        // SAFETY: log arguments are terminated and live for the synchronous call.
        unsafe {
            cbm_log(
                1,
                c"dump.vectors.remap".as_ptr(),
                c"remapped".as_ptr(),
                a.as_ptr(),
                c"dropped".as_ptr(),
                b.as_ptr(),
                ptr::null::<c_char>(),
            );
        }
    }
    v.slice_mut().sort_by_key(|r| r.node_id);
    let mut n = 0;
    for i in 0..kept {
        let row = v.slice()[i];
        if i + 1 < kept && v.slice()[i + 1].node_id == row.node_id {
            // SAFETY: only the last payload for this node remains in the live prefix.
            unsafe {
                cbm_free(SEMANTIC, row.vector.cast_mut().cast());
            }
        } else {
            v.slice_mut()[n] = row;
            n += 1;
        }
    }
    v.count = n as i32;
    finish(t, c"5_vector_remap_sort", v.count);
}

fn property(props: &CStr, key: &str, marker: &CStr) -> *const c_char {
    // SAFETY: both inputs are terminated strings borrowed for the search.
    if !unsafe { libc::strstr(props.as_ptr(), marker.as_ptr()) }.is_null()
        && let Ok(obj) =
            serde_json::from_slice::<props::Object>(props.to_bytes())
        && let Some(value) = obj.string(key)
        && let Ok(s) = CString::new(value.split('\0').next().unwrap_or_default())
    {
        // SAFETY: the dump owns this copy through finalization.
        let p = unsafe { cbm_mem_strdup(DUMP, s.as_ptr()) };
        if !p.is_null() {
            return p;
        }
    }
    EMPTY.as_ptr()
}
struct Edges(Array<DumpEdge, DUMP>);
impl Drop for Edges {
    fn drop(&mut self) {
        for row in self.0.slice() {
            for p in [row.local_name, row.url_path] {
                if !ptr::eq(p, EMPTY.as_ptr()) {
                    // SAFETY: property returns a dump allocation or the empty literal.
                    unsafe { cbm_free(DUMP, p.cast_mut().cast()) }
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_dump_to_sqlite_staged(
    g: *mut Buffer,
    path: *const c_char,
) -> i32 {
    if g.is_null() || path.is_null() {
        return -1;
    }
    // SAFETY: the caller gives the dump exclusive access through finalization.
    unsafe {
        abi::cbm_gbuf_settle_variants(g);
    }
    let t = start();
    // SAFETY: live rows are stable and the dump has not released indexes yet.
    let b = unsafe { &mut *g };
    let count = b
        .rows
        .nodes
        .slice()
        .iter()
        .filter(|&&p| {
            // SAFETY: deleted rows retain their node allocation with a null name.
            unsafe { !(*p).qualified_name.is_null() }
        })
        .count() as i32;
    finish(t, c"1_count_live_nodes", count);
    let t = start();
    let Ok(max) = i32::try_from(b.rows.next) else {
        return report(-1, 0, 0, 0);
    };
    let mut ids = Array::<i64, DUMP>::default();
    let mut nodes = Array::<DumpNode, DUMP>::default();
    let mut sources = Array::<*mut Node, DUMP>::default();
    if max < 1
        || !ids.reserve(max, max)
        || !nodes.reserve(count.max(1), count.max(1))
    {
        return report(-1, errno(), 0, 0);
    }
    // SAFETY: the ID array has max writable slots, zero means no live mapping.
    unsafe {
        ptr::write_bytes(ids.items, 0, max as usize);
    }
    ids.count = max;
    let have_sources = sources.reserve(count, count.max(1));
    for &p in b.rows.nodes.slice() {
        // SAFETY: nodes own their strings until the corresponding partition is persisted.
        unsafe {
            let n = &*p;
            if n.qualified_name.is_null() {
                continue;
            }
            let id = i64::from(nodes.count) + 1;
            if let Some(slot) = ids.slice_mut().get_mut(n.id as usize) {
                *slot = id;
            }
            if !nodes.push(
                DumpNode {
                    id,
                    project: b.rows.project,
                    label: n.label,
                    name: n.name,
                    qualified_name: n.qualified_name,
                    file_path: text(n.file_path).unwrap_or(c"").as_ptr(),
                    start_line: n.start_line,
                    end_line: n.end_line,
                    properties: text(n.properties_json)
                        .unwrap_or(c"{}")
                        .as_ptr(),
                },
                1,
            ) {
                return report(-1, errno(), 0, 0);
            }
            if have_sources {
                sources.push(p, 1);
            }
        }
    }
    finish(t, c"2_build_dump_nodes", nodes.count);
    let t = start();
    b.release();
    finish(t, c"4_release_gbuf_indexes", 0);
    let time = timestamp();
    let writer = WRITER.read().ok().and_then(|w| *w);
    let mut rc = 0;
    let mut w = ptr::null_mut();
    if writer.is_none() {
        // SAFETY: the caller lends a NUL-terminated stage path.
        w = unsafe { cbm_writer_open(path) };
        if w.is_null() {
            return report(-1, errno(), nodes.count, 0);
        }
        let t = start();
        let mut relieve = false;
        for (index, part) in nodes.slice_mut().chunks_mut(1 << 16).enumerate() {
            // SAFETY: the writer consumes this partition synchronously. No row is
            // released before append succeeds, and finalize never reads its properties.
            unsafe {
                rc =
                    cbm_writer_append_nodes(w, part.as_ptr(), part.len() as i32);
                if rc != 0 {
                    break;
                }
                relieve = relieve
                    || (cbm_mem_budget() > 0 && cbm_mem_should_relieve());
                if relieve && have_sources {
                    for (n, &p) in
                        part.iter_mut().zip(&sources.slice()[index << 16..])
                    {
                        cbm_free(STRING, (*p).properties_json.cast_mut().cast());
                        (*p).properties_json = ptr::null();
                        n.properties = ptr::null();
                    }
                    cbm_mem_collect();
                }
            }
        }
        finish(t, c"2b_stream_append_nodes", nodes.count);
    }
    // SAFETY: the partition writer has returned and holds no rows.
    let b = unsafe { &mut *g };
    let mut edges = Edges(Array::default());
    if rc == 0 {
        let t = start();
        let valid = |p: *mut Edge| {
            // SAFETY: pointers come from the live edge array.
            unsafe {
                remap(ids.slice(), (*p).source_id) > 0
                    && remap(ids.slice(), (*p).target_id) > 0
            }
        };
        let cap = b
            .rows
            .edges
            .slice()
            .iter()
            .filter(|p| valid(**p))
            .count()
            .max(1) as i32;
        if !edges.0.reserve(cap, cap) {
            rc = -1;
        } else {
            for &p in b.rows.edges.slice() {
                if !valid(p) {
                    continue;
                }
                // SAFETY: all edge fields remain live until the page writer returns.
                unsafe {
                    let e = &*p;
                    let props = text(e.properties_json).unwrap_or(c"{}");
                    let local_name = if bytes(e.kind) == b"IMPORTS" {
                        property(props, "local_name", cr#""local_name""#)
                    } else {
                        EMPTY.as_ptr()
                    };
                    edges.0.push(
                        DumpEdge {
                            id: i64::from(edges.0.count) + 1,
                            project: b.rows.project,
                            source_id: remap(ids.slice(), e.source_id),
                            target_id: remap(ids.slice(), e.target_id),
                            kind: e.kind,
                            properties: props.as_ptr(),
                            url_path: property(
                                props,
                                "url_path",
                                cr#""url_path""#,
                            ),
                            local_name,
                        },
                        1,
                    );
                }
            }
            finish(t, c"3_build_dump_edges", edges.0.count);
            vectors(&mut b.rows, ids.slice());
        }
    }
    let r = &b.rows;
    let edge_count = edges.0.count;
    if let Some(write) = writer {
        if rc != 0 {
            return report(rc, errno(), nodes.count, edge_count);
        }
        let dump = Dump {
            path,
            project: r.project,
            indexed_at: time.as_ptr(),
            root_path: r.root,
            nodes: nodes.items,
            node_count: nodes.count,
            edges: edges.0.items,
            edge_count,
            vectors: r.vectors.items,
            vector_count: r.vectors.count,
            tokens: r.tokens.items,
            token_count: r.tokens.count,
        };
        // SAFETY: all borrowed arrays live through the registered synchronous writer.
        let rc = unsafe { write(&dump) };
        if rc == 0 {
            // SAFETY: static strings and the variadic terminator match the logging ABI.
            unsafe {
                cbm_log(
                    1,
                    c"gbuf.dump_writer".as_ptr(),
                    c"implementation".as_ptr(),
                    c"rust".as_ptr(),
                    ptr::null::<c_char>(),
                );
            }
        }
        return report(rc, 0, nodes.count, edge_count);
    }
    let t = start();
    // SAFETY: finalize consumes the writer even on append failure. Arrays
    // stay allocated until after it returns.
    let result = unsafe {
        cbm_writer_finalize(
            w,
            r.project,
            r.root,
            time.as_ptr(),
            nodes.items,
            nodes.count,
            edges.0.items,
            edge_count,
            r.vectors.items,
            r.vectors.count,
            r.tokens.items,
            r.tokens.count,
        )
    };
    let reason = errno();
    finish(
        t,
        c"6_write_db_finalize",
        nodes.count.saturating_add(edge_count),
    );
    report(
        if rc == 0 { result } else { rc },
        reason,
        nodes.count,
        edge_count,
    )
}

fn errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or_default()
}
