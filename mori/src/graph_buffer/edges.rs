use super::*;

#[derive(Default)]
pub(super) struct Operations {
    names: Vec<String>,
    slots: Charge<STRING>,
    name_bytes: Charge<STRING>,
    base_bytes: Charge<STRING>,
    base: Option<(f64, String)>,
    current: *mut c_char,
}
impl Drop for Operations {
    fn drop(&mut self) {
        // SAFETY: merged properties belong to this union, unlike interned edge properties.
        unsafe {
            cbm_free(STRING, self.current.cast());
        }
    }
}
impl Operations {
    fn add_name(&mut self, name: String) {
        if let Err(at) = self.names.binary_search(&name) {
            self.name_bytes.add(name.capacity());
            self.names.insert(at, name);
            self.slots.set(self.names.capacity() * size_of::<String>());
        }
    }

    fn absorb(&mut self, raw: &CStr) {
        let Ok(obj) = serde_json::from_slice::<props::Object>(raw.to_bytes())
        else {
            return;
        };
        if let Some(name) = obj.string("operation") {
            self.add_name(name);
        }
        if let Some((_, list)) = obj.0.iter().find(|(k, _)| k == "operations")
            && let Ok(names) =
                serde_json::from_str::<Vec<serde_json::Value>>(list.get())
        {
            for name in names {
                if let serde_json::Value::String(n) = name {
                    self.add_name(n);
                }
            }
        }
        let mut base = String::from("{");
        for (k, v) in obj.0 {
            if matches!(k.as_str(), "operation" | "operations") {
                continue;
            }
            if base.len() > 1 {
                base.push(',')
            }
            let Ok(name) = serde_json::to_string(&k) else {
                return;
            };
            base.push_str(&name);
            base.push(':');
            // The C union compared serialized bases, including normalized
            // numbers. Unmerged edges still retain the original blob.
            let Ok(value) = serde_json::from_str::<serde_json::Value>(v.get())
            else {
                return;
            };
            base.push_str(&value.to_string());
        }
        base.push('}');
        let candidate = (props::confidence(raw), base);
        if self.base.as_ref().is_none_or(|old| candidate > *old) {
            self.base_bytes.set(candidate.1.capacity());
            self.base = Some(candidate);
        }
    }
    fn render(&mut self) -> Option<*const c_char> {
        use std::fmt::Write;
        fn quoted(out: &mut String, s: &str) {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' | '\\' => {
                        out.push('\\');
                        out.push(c);
                    }
                    '\0'..='\x1f' => {
                        let _ = write!(out, "\\u{:04x}", c as u32);
                    }
                    _ => out.push(c),
                }
            }
            out.push('"');
        }
        let base = self.base.as_ref()?;
        let mut out = base.1.clone();
        out.pop();
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(r#""operation":"#);
        quoted(&mut out, self.names.first()?);
        out.push_str(r#","operations":["#);
        for (i, name) in self.names.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            quoted(&mut out, name);
        }
        out.push_str("]}");
        let p = owned(Some(out));
        if p.is_null() {
            return None;
        }
        // SAFETY: current is the previous owned result, replaced before returning.
        unsafe { cbm_free(STRING, self.current.cast()) }
        self.current = p;
        Some(p)
    }
}

pub(super) fn endpoint(id: i64, kind: &[u8]) -> [u8; 256] {
    let mut buf = [0; 256];
    keys::key(&mut buf, id, None, kind, &[]);
    buf
}
fn edge_key(source: i64, target: i64, kind: &[u8], props: &[u8]) -> (u64, u64) {
    let mut buf = [0; 256];
    keys::key(&mut buf, source, Some(target), kind, props);
    keys::hash(&buf[..buf.iter().position(|b| *b == 0).unwrap_or(buf.len())])
}

impl Secondary {
    unsafe fn index(&mut self, p: *mut Edge, remove: bool) {
        // SAFETY: all keys are terminated and copied on insertion.
        unsafe {
            let e = &*p;
            let kind = bytes(e.kind);
            let src = endpoint(e.source_id, kind);
            let dst = endpoint(e.target_id, kind);
            for (index, key) in [
                (&mut self.sources, src.as_ptr().cast()),
                (&mut self.targets, dst.as_ptr().cast()),
                (&mut self.kinds, e.kind),
            ] {
                if remove {
                    index.remove(key, |q| (*q).id == e.id)
                } else {
                    index.add(key, p)
                }
            }
        }
    }
}
impl Buffer {
    pub(super) unsafe fn edge(
        &mut self,
        source: i64,
        target: i64,
        kind: *const c_char,
        props: *const c_char,
        strict: bool,
    ) -> i64 {
        if kind.is_null() {
            return 0;
        }
        // SAFETY: pooled strings and heap rows stay live for the buffer lifetime.
        unsafe {
            let key = edge_key(source, target, bytes(kind), bytes(props));
            if let Some(&p) = self.dedup.get(&key) {
                let e = &mut *p;
                let old = text(e.properties_json);
                let new = text(props);
                let replace = props::replace(old, new);
                if bytes(kind) == b"GRAPHQL_CALLS"
                    && let (Some(a), Some(b)) = (old, new)
                {
                    let ops = self.operations.entry(e.id).or_insert_with(|| {
                        let mut ops = Operations::default();
                        ops.absorb(a);
                        ops
                    });
                    ops.absorb(b);
                    if let Some(out) = ops.render() {
                        e.properties_json = out;
                        return e.id;
                    }
                }
                if replace {
                    let value = self.pool.intern(props);
                    if strict && value.is_null() {
                        return 0;
                    }
                    e.properties_json = value;
                }
                return e.id;
            }
            let e = cbm_calloc(EDGE, size_of::<Edge>()).cast::<Edge>();
            if e.is_null() {
                return 0;
            }
            let id = self.id();
            let kind = self.pool.intern(kind);
            let properties_json = self.pool.intern(props);
            e.write(Edge {
                id,
                source_id: source,
                target_id: target,
                kind,
                properties_json,
            });
            if kind.is_null()
                || (strict && properties_json.is_null())
                || !self.rows.edges.push(e, 8)
            {
                cbm_free(EDGE, e.cast());
                return 0;
            }
            self.dedup.entry(key).or_insert(e);
            if let Some(s) = &mut self.secondary {
                s.index(e, false);
            }
            id
        }
    }
    pub(super) fn delete_edges(
        &mut self,
        cascade: bool,
        drop: impl Fn(*mut Edge) -> bool,
    ) {
        let edges = &mut self.rows.edges;
        let mut kept = 0;
        for i in 0..edges.count as usize {
            let p = edges.slice()[i];
            if !drop(p) {
                edges.slice_mut()[kept] = p;
                kept += 1;
                continue;
            }
            // SAFETY: remove the row from all owning indexes before freeing it.
            unsafe {
                let e = &*p;
                self.dedup.remove(&edge_key(
                    e.source_id,
                    e.target_id,
                    bytes(e.kind),
                    bytes(e.properties_json),
                ));
                if bytes(e.kind) == b"GRAPHQL_CALLS" {
                    self.operations.remove(&e.id);
                }
                if cascade && let Some(s) = &mut self.secondary {
                    s.index(p, true);
                }
                cbm_free(EDGE, p.cast());
            }
        }
        let changed = kept != edges.count as usize;
        edges.count = kept as i32;
        if changed
            && !cascade
            && let Some(s) = &mut self.secondary
        {
            s.sources = Index::new(256);
            s.targets = Index::new(256);
            s.kinds = Index::new(32);
            for &p in edges.slice() {
                // SAFETY: compacted rows are live in insertion order.
                unsafe { s.index(p, false) }
            }
        }
    }
}
