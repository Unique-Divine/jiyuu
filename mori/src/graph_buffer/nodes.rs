use super::*;

unsafe fn collect(
    pool: &mut Pool,
    out: &mut Array<RawSpan, INDEX>,
    node: &Node,
) {
    // SAFETY: node strings are borrowed while each retained path is interned.
    unsafe {
        if let Some(list) = parsed_spans(node.properties_json) {
            for (file, start, end) in list {
                out.push(
                    RawSpan {
                        file: pool.intern(file.as_ptr()),
                        start,
                        end,
                    },
                    4,
                );
            }
        } else if node.start_line > 0 && props::definition(bytes(node.label)) {
            out.push(
                RawSpan {
                    file: pool
                        .intern(text(node.file_path).unwrap_or(c"").as_ptr()),
                    start: node.start_line,
                    end: node.end_line,
                },
                4,
            );
        }
    }
}
pub(super) unsafe fn parsed_spans(
    p: *const c_char,
) -> Option<Vec<(std::ffi::CString, i32, i32)>> {
    // SAFETY: property bytes are borrowed only while parsing.
    let raw = unsafe { bytes(p) };
    if !raw.windows(10).any(|w| w == br#""variants""#) {
        return None;
    }
    let doc: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let list = doc.get("variants")?.as_array()?;
    if list.is_empty() {
        return None;
    }
    Some(
        list.iter()
            .filter_map(|v| {
                let file = std::ffi::CString::new(
                    v.get("file_path")?.as_str()?.split('\0').next()?,
                )
                .ok()?;
                let start = v.get("start_line")?.as_i64()? as i32;
                let end = v.get("end_line").and_then(|x| x.as_i64()).unwrap_or(0)
                    as i32;
                (start > 0).then_some((file, start, end))
            })
            .collect(),
    )
}

impl Buffer {
    unsafe fn spans(
        &mut self,
        id: *const c_char,
        old: Option<&Node>,
        incoming: &Node,
        from: Option<&[RawSpan]>,
    ) {
        // SAFETY: both definitions and the worker array live until merge returns.
        unsafe {
            let has = |n: &Node| {
                (props::definition(bytes(n.label)) && n.start_line > 0)
                    || bytes(n.properties_json)
                        .windows(10)
                        .any(|w| w == br#""variants""#)
            };
            if old.is_none() && from.is_none() {
                return;
            }
            if !old.is_some_and(has)
                && !from.map_or_else(|| has(incoming), |v| !v.is_empty())
            {
                return;
            }
            let pool = &mut self.pool;
            let spans = self.variants.entry(id).or_insert_with(|| {
                let mut out = Array::default();
                if let Some(before) = old {
                    collect(pool, &mut out, before);
                }
                out
            });
            if let Some(from) = from {
                for s in from {
                    spans.push(
                        RawSpan {
                            file: pool.intern(s.file),
                            start: s.start,
                            end: s.end,
                        },
                        4,
                    );
                }
            } else {
                collect(pool, spans, incoming);
            }
        }
    }
    pub(super) unsafe fn put(
        &mut self,
        incoming: &Node,
        merge: bool,
        from: Option<&[RawSpan]>,
    ) -> i64 {
        // SAFETY: incoming is a stack copy or belongs to a separate worker.
        // Copy aliased strings before freeing any field of the current definition.
        unsafe {
            let p = self.primary.get(incoming.qualified_name);
            if let Some(old) = p.as_mut() {
                let label = bytes(incoming.label);
                if label == b"Module"
                    && matches!(bytes(old.label), b"Project" | b"Folder")
                {
                    // The worker may have merged a definition into the module.
                    self.spans(old.qualified_name, Some(old), incoming, from);
                    return old.id;
                }
                let a = bytes(old.properties_json);
                let b = bytes(incoming.properties_json);
                let wins = mori_gbuf_source_wins(
                    old,
                    props::rank(bytes(old.label), a),
                    incoming,
                    props::rank(label, b),
                );
                let mut data = owned(if wins {
                    props::swift(b, a)
                } else {
                    props::swift(a, b)
                });
                if !wins {
                    self.spans(old.qualified_name, Some(old), incoming, from);
                    if !data.is_null() {
                        cbm_free(STRING, old.properties_json.cast_mut().cast());
                        old.properties_json = data;
                    }
                    return old.id;
                }
                if data.is_null() && !incoming.properties_json.is_null() {
                    data = cbm_mem_strdup(STRING, incoming.properties_json);
                }
                let name = cbm_mem_strdup(
                    STRING,
                    text(incoming.name).unwrap_or(c"{}").as_ptr(),
                );
                let kind = self.pool.intern(incoming.label);
                let path = self.pool.intern(incoming.file_path);
                if name.is_null()
                    || kind.is_null()
                    || path.is_null()
                    || (merge
                        && !incoming.properties_json.is_null()
                        && data.is_null())
                {
                    cbm_free(STRING, name.cast());
                    cbm_free(STRING, data.cast());
                    return -1;
                }
                self.spans(old.qualified_name, Some(old), incoming, from);
                if let Some(s) = &mut self.secondary {
                    if bytes(old.label) != bytes(kind) {
                        s.labels.remove(old.label, |v| v == p);
                        s.labels.add(kind, p);
                    }
                    if bytes(old.name) != bytes(name) {
                        s.names.remove(old.name, |v| v == p);
                        s.names.add(name, p);
                    }
                }
                cbm_free(STRING, old.name.cast_mut().cast());
                old.name = name;
                old.label = kind;
                old.file_path = path;
                old.start_line = incoming.start_line;
                old.end_line = incoming.end_line;
                if !data.is_null() {
                    cbm_free(STRING, old.properties_json.cast_mut().cast());
                    old.properties_json = data;
                }
                return old.id;
            }
            let n = cbm_calloc(NODE, size_of::<Node>()).cast::<Node>();
            if n.is_null() {
                return -1;
            }
            let id = if merge { incoming.id } else { self.id() };
            let copy =
                |s| cbm_mem_strdup(STRING, text(s).unwrap_or(c"{}").as_ptr());
            n.write(Node {
                id,
                label: self.pool.intern(incoming.label),
                name: copy(incoming.name),
                qualified_name: copy(incoming.qualified_name),
                file_path: self.pool.intern(incoming.file_path),
                start_line: incoming.start_line,
                end_line: incoming.end_line,
                properties_json: copy(incoming.properties_json),
            });
            if (*n).qualified_name.is_null()
                || (*n).name.is_null()
                || (*n).label.is_null()
                || (*n).file_path.is_null()
                || (*n).properties_json.is_null()
                || !self.rows.nodes.push(n, 8)
            {
                free_node(n);
                return -1;
            }
            if !self.register(n, merge) {
                return -1;
            }
            if merge {
                self.rows.next = self.rows.next.max(id.saturating_add(1));
                self.spans((*n).qualified_name, None, incoming, from);
            }
            id
        }
    }
}
