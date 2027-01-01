use super::*;

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_new(
    project: *const c_char,
    root: *const c_char,
) -> *mut Buffer {
    // SAFETY: construction copies both strings.
    unsafe { new(project, root, ptr::null_mut(), false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_new_shared_ids(
    project: *const c_char,
    root: *const c_char,
    ids: *mut AtomicI64,
) -> *mut Buffer {
    // SAFETY: the caller retains the counter through buffer destruction.
    unsafe { new(project, root, ids, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_new_worker(
    project: *const c_char,
    root: *const c_char,
    ids: *mut AtomicI64,
) -> *mut Buffer {
    // SAFETY: the caller retains the counter through worker destruction.
    unsafe { new(project, root, ids, true) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_free(g: *mut Buffer) {
    if !g.is_null() {
        // SAFETY: the caller transfers ownership of a buffer allocated by new.
        unsafe {
            ptr::drop_in_place(g);
            cbm_free(0, g.cast());
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_next_id(g: *const Buffer) -> i64 {
    // SAFETY: the buffer and optional counter live through the read.
    unsafe {
        g.as_ref().map_or(1, |b| {
            b.shared
                .as_ref()
                .map_or(b.rows.next, |p| p.load(Ordering::SeqCst))
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_set_next_id(g: *mut Buffer, id: i64) {
    // SAFETY: the caller owns the local counter.
    if let Some(b) = unsafe { g.as_mut() } {
        b.rows.next = id
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_raise_next_id(g: *mut Buffer, id: i64) {
    // SAFETY: the caller owns the local counter.
    if let Some(b) = unsafe { g.as_mut() } {
        b.rows.next = b.rows.next.max(id)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_node_count(g: *const Buffer) -> i32 {
    // SAFETY: the primary table belongs to this buffer.
    unsafe { g.as_ref() }.map_or(0, |b| b.primary.len())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_edge_count(g: *const Buffer) -> i32 {
    // SAFETY: the caller lends a live buffer or NULL.
    unsafe { g.as_ref() }.map_or(0, |b| b.rows.edges.count)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_node_set_properties_json(
    node: *mut Node,
    json: *const c_char,
) -> i32 {
    // SAFETY: caller has exclusive access to this property slot. Copy before freeing aliased input.
    unsafe {
        let Some(n) = node.as_mut() else { return -1 };
        let copy = cbm_mem_strdup(STRING, text(json).unwrap_or(c"{}").as_ptr());
        if copy.is_null() {
            return -1;
        }
        cbm_free(STRING, n.properties_json.cast_mut().cast());
        n.properties_json = copy;
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_upsert_node(
    g: *mut Buffer,
    label: *const c_char,
    name: *const c_char,
    qualified_name: *const c_char,
    file_path: *const c_char,
    start_line: i32,
    end_line: i32,
    properties_json: *const c_char,
) -> i64 {
    if g.is_null() || qualified_name.is_null() {
        return 0;
    }
    let n = Node {
        id: 0,
        label,
        name,
        qualified_name,
        file_path,
        start_line,
        end_line,
        properties_json,
    };
    // SAFETY: the caller lends strings through the update and serializes inserts.
    unsafe { (*g).put(&n, false, None).max(0) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_insert_edge(
    g: *mut Buffer,
    src: i64,
    tgt: i64,
    kind: *const c_char,
    props: *const c_char,
) -> i64 {
    // SAFETY: the caller lends strings through the update and serializes inserts.
    unsafe {
        g.as_mut()
            .map_or(0, |b| b.edge(src, tgt, kind, props, false))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_by_qn(
    g: *const Buffer,
    key: *const c_char,
) -> *const Node {
    // SAFETY: the buffer owns the returned node until deletion.
    unsafe { g.as_ref().map_or(ptr::null(), |b| b.primary.get(key)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_by_id(
    g: *const Buffer,
    id: i64,
) -> *const Node {
    // SAFETY: a slot holds a stable pointer or NULL for a hole.
    unsafe { g.as_ref() }
        .and_then(|b| {
            b.secondary
                .as_ref()?
                .by_id
                .slice()
                .get(id as usize)
                .copied()
        })
        .unwrap_or(ptr::null_mut())
}

unsafe fn lookup<T>(
    g: *const Buffer,
    out: *mut *const *mut T,
    count: *mut i32,
    find: impl FnOnce(&Secondary) -> &[*mut T],
) -> i32 {
    if g.is_null() || out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: callers provide writable output slots. Results borrow the live array until mutation.
    unsafe {
        let found = (*g).secondary.as_ref().map_or(&[][..], find);
        *out = if found.is_empty() {
            ptr::null()
        } else {
            found.as_ptr()
        };
        *count = found.len() as i32;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_edge_count_by_type(
    g: *const Buffer,
    kind: *const c_char,
) -> i32 {
    // SAFETY: the kind and buffer are borrowed for one lookup.
    unsafe {
        g.as_ref()
            .and_then(|b| b.secondary.as_ref())
            .map_or(0, |s| s.kinds.find(kind).len() as i32)
    }
}
/// Calls `visit` with the qualified name, the file and the properties of each
/// node. A text that is missing is null.
///
/// # Safety
/// `graph` is null or live, and `visit` does not change it.
pub(crate) unsafe fn each_node(
    graph: *const c_void,
    mut visit: impl FnMut(*const c_char, *const c_char, *const c_char),
) {
    unsafe extern "C" fn call<F>(node: *const Node, visit: *mut c_void)
    where
        F: FnMut(*const c_char, *const c_char, *const c_char),
    {
        // SAFETY: `cbm_gbuf_foreach_node` passes a live node and the closure.
        unsafe {
            let node = &*node;
            (*visit.cast::<F>())(
                node.qualified_name,
                node.file_path,
                node.properties_json,
            );
        }
    }
    fn caller<F>(_: &F) -> unsafe extern "C" fn(*const Node, *mut c_void)
    where
        F: FnMut(*const c_char, *const c_char, *const c_char),
    {
        call::<F>
    }
    let call = caller(&visit);
    // SAFETY: the caller upholds it, and `visit` outlives the call.
    unsafe {
        cbm_gbuf_foreach_node(graph.cast(), Some(call), (&raw mut visit).cast())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_foreach_node(
    g: *const Buffer,
    visit: Option<unsafe extern "C" fn(*const Node, *mut c_void)>,
    data: *mut c_void,
) {
    let Some(visit) = visit else { return };
    if g.is_null() {
        return;
    }
    // SAFETY: reload the array after each visitor, which may mutate the graph.
    unsafe {
        let mut i = 0;
        while i < (*g).rows.nodes.count {
            let p = *(*g).rows.nodes.items.add(i as usize);
            if !(*p).qualified_name.is_null()
                && !(*g).primary.get((*p).qualified_name).is_null()
            {
                visit(p, data)
            }
            i += 1;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_foreach_edge(
    g: *const Buffer,
    visit: Option<unsafe extern "C" fn(*const Edge, *mut c_void)>,
    data: *mut c_void,
) {
    let Some(visit) = visit else { return };
    if g.is_null() {
        return;
    }
    // SAFETY: no array or row borrow spans the callback.
    unsafe {
        let mut i = 0;
        while i < (*g).rows.edges.count {
            let p = *(*g).rows.edges.items.add(i as usize);
            visit(p, data);
            i += 1;
        }
    }
}
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_gbuf_settle_variants(g: *mut Buffer) {
    // SAFETY: each QN belongs to a live node. Deletion removes its pending spans.
    unsafe {
        let Some(b) = g.as_mut() else { return };
        for (qn, v) in std::mem::take(&mut b.variants).drain() {
            let p = b.primary.get(qn);
            if !p.is_null() {
                mori_gbuf_variants(p, v.items, v.count as usize);
            }
        }
    }
}
type Visit = unsafe extern "C" fn(*const c_char, i32, i32, *mut c_void);
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_foreach_span(
    g: *const Buffer,
    n: *const Node,
    visit: Option<Visit>,
    data: *mut c_void,
) {
    let Some(visit) = visit else { return };
    if n.is_null() {
        return;
    }
    // SAFETY: copied span records reference stable paths. Parsed paths live through each call.
    unsafe {
        if let Some(v) = g
            .as_ref()
            .and_then(|g| g.variants.get(&(*n).qualified_name))
            && v.count > 0
        {
            let copy = v.slice().to_vec();
            for span in copy {
                visit(span.file, span.start, span.end, data);
            }
            return;
        }
        if let Some(v) = parsed_spans((*n).properties_json)
            && !v.is_empty()
        {
            for (path, start, end) in v {
                visit(path.as_ptr(), start, end, data);
            }
        } else if !(*n).file_path.is_null() && (*n).start_line > 0 {
            visit((*n).file_path, (*n).start_line, (*n).end_line, data);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_by_label(
    g: *const Buffer,
    key: *const c_char,
    out: *mut *const *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: borrow the terminated key and return the buffer's live index array.
    unsafe {
        lookup(g, out, count, |s| {
            s.labels.find(text(key).unwrap_or(c"").as_ptr())
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_by_name(
    g: *const Buffer,
    key: *const c_char,
    out: *mut *const *mut Node,
    count: *mut i32,
) -> i32 {
    // SAFETY: borrow the terminated key and return the buffer's live index array.
    unsafe {
        lookup(g, out, count, |s| {
            s.names.find(text(key).unwrap_or(c"").as_ptr())
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_edges_by_type(
    g: *const Buffer,
    key: *const c_char,
    out: *mut *const *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: borrow the terminated key and return the buffer's live index array.
    unsafe {
        lookup(g, out, count, |s| {
            s.kinds.find(text(key).unwrap_or(c"").as_ptr())
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_edges_by_source_type(
    g: *const Buffer,
    id: i64,
    key: *const c_char,
    out: *mut *const *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: borrow the terminated key and return the buffer's live index array.
    unsafe {
        lookup(g, out, count, |s| {
            s.sources.find(endpoint(id, bytes(key)).as_ptr().cast())
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_find_edges_by_target_type(
    g: *const Buffer,
    id: i64,
    key: *const c_char,
    out: *mut *const *mut Edge,
    count: *mut i32,
) -> i32 {
    // SAFETY: borrow the terminated key and return the buffer's live index array.
    unsafe {
        lookup(g, out, count, |s| {
            s.targets.find(endpoint(id, bytes(key)).as_ptr().cast())
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_delete_edges(
    g: *mut Buffer,
    edges: *mut *mut Edge,
    n: i32,
) -> i32 {
    if g.is_null() || edges.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: the caller supplies a sortable list of live edge pointers.
    unsafe {
        let selected = std::slice::from_raw_parts_mut(edges, n as usize);
        selected.sort_unstable();
        (*g).delete_edges(false, |p| selected.binary_search(&p).is_ok());
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_delete_unreferenced(
    g: *mut Buffer,
    label: *const c_char,
    types: *const *const c_char,
) -> i32 {
    // SAFETY: types ends at the first NULL. Snapshot victims before changing buckets.
    unsafe {
        if g.is_null()
            || label.is_null()
            || types.is_null()
            || (*types).is_null()
        {
            return -1;
        }
        let b = &mut *g;
        let Some(s) = &mut b.secondary else { return 0 };
        let mut victims = Vec::new();
        for &p in s.labels.find(label) {
            let id = (*p).id;
            let mut t = types;
            while !(*t).is_null() {
                let k = endpoint(id, bytes(*t));
                let key = k.as_ptr().cast();
                if !s.sources.find(key).is_empty()
                    || !s.targets.find(key).is_empty()
                {
                    break;
                }
                t = t.add(1);
            }
            if (*t).is_null() {
                victims.push(p);
            }
        }
        if victims.is_empty() {
            return 0;
        }
        let mut deleted = std::collections::HashSet::new();
        let count = victims.len() as i32;
        for p in victims {
            let n = &mut *p;
            deleted.insert(n.id);
            s.labels.remove(n.label, |q| q == p);
            s.names.remove(n.name, |q| q == p);
            b.variants.remove(&n.qualified_name);
            b.primary.remove(n.qualified_name);
            if let Some(slot) = s.by_id.slice_mut().get_mut(n.id as usize) {
                *slot = ptr::null_mut();
            }
            cbm_free(STRING, n.qualified_name.cast_mut().cast());
            n.qualified_name = ptr::null();
        }
        b.delete_edges(true, |e| {
            deleted.contains(&(*e).source_id)
                || deleted.contains(&(*e).target_id)
        });
        count
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_merge(
    dst: *mut Buffer,
    src: *const Buffer,
) -> i32 {
    if dst.is_null() || src.is_null() {
        return -1;
    }
    if ptr::eq(dst, src) {
        return 0;
    }
    // SAFETY: distinct buffers, only dst changes during the merge.
    unsafe {
        let b = &mut *dst;
        let source = &*src;
        let mut remap = IdRemap::new(account);
        for &p in source.rows.nodes.slice() {
            let node = &*p;
            if node.qualified_name.is_null()
                || source.primary.get(node.qualified_name).is_null()
            {
                continue;
            }
            let spans =
                source.variants.get(&node.qualified_name).map(Array::slice);
            let id = b.put(node, true, spans);
            if id < 0 {
                return -1;
            }
            if id != 0 && id != node.id {
                if remap.reserve(1).is_err() {
                    return -1;
                }
                remap.ids.insert(node.id, id);
            }
        }
        let canonical = |id| remap.ids.get(&id).copied().unwrap_or(id);
        for &p in source.rows.edges.slice() {
            let e = &*p;
            if b.edge(
                canonical(e.source_id),
                canonical(e.target_id),
                e.kind,
                e.properties_json,
                true,
            ) == 0
            {
                return -1;
            }
        }
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_store_vector(
    g: *mut Buffer,
    node_id: i64,
    bytes: *const u8,
    vector_len: i32,
) -> i32 {
    if g.is_null() || bytes.is_null() || vector_len <= 0 {
        return -1;
    }
    // SAFETY: the caller provides vector_len readable bytes, copied before return.
    unsafe {
        let b = &mut (*g).rows;
        let vector = cbm_alloc(SEMANTIC, vector_len as usize).cast::<u8>();
        if vector.is_null() {
            return -1;
        }
        ptr::copy_nonoverlapping(bytes, vector, vector_len as usize);
        if !b.vectors.push(
            DumpVector {
                node_id,
                project: b.project,
                vector,
                vector_len,
            },
            1024,
        ) {
            cbm_free(SEMANTIC, vector.cast());
            return -1;
        }
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_store_token_vector(
    g: *mut Buffer,
    token: *const c_char,
    bytes: *const u8,
    vector_len: i32,
    idf: f32,
) -> i32 {
    if g.is_null() || token.is_null() || bytes.is_null() || vector_len <= 0 {
        return -1;
    }
    // SAFETY: copy the borrowed token and byte slice into semantic storage.
    unsafe {
        let b = &mut (*g).rows;
        let vector = cbm_alloc(SEMANTIC, vector_len as usize).cast::<u8>();
        if vector.is_null() {
            return -1;
        }
        ptr::copy_nonoverlapping(bytes, vector, vector_len as usize);
        let token = cbm_mem_strdup(SEMANTIC, token);
        let id = i64::from(b.tokens.count) + 1;
        if token.is_null()
            || !b.tokens.push(
                DumpTokenVector {
                    id,
                    project: b.project,
                    token,
                    vector,
                    vector_len,
                    idf,
                },
                256,
            )
        {
            cbm_free(SEMANTIC, vector.cast());
            cbm_free(SEMANTIC, token.cast());
            return -1;
        }
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_vectors(
    g: *const Buffer,
    count: *mut i32,
) -> *const DumpVector {
    // SAFETY: count is writable and the returned rows remain buffer-owned.
    unsafe {
        *count = (*g).rows.vectors.count;
        (*g).rows.vectors.items
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_gbuf_token_vectors(
    g: *const Buffer,
    count: *mut i32,
) -> *const DumpTokenVector {
    // SAFETY: count is writable and the returned rows remain buffer-owned.
    unsafe {
        *count = (*g).rows.tokens.count;
        (*g).rows.tokens.items
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "graph_buffer_test.rs"]
mod graph_buffer;
