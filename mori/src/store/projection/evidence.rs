use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Evidence {
    pub scope: Cell<usize>,
    pub omitted: Cell<bool>,
    pub suppressed: Cell<bool>,
    costs: [Cell<usize>; 3],
    metadata: RefCell<HashMap<i64, Value>>,
    metadata_bytes: Cell<usize>,
}
impl Evidence {
    fn remaining(&self) -> usize {
        let i = self.scope.get();
        [256, 768, 1024][i] * 1024 - self.costs[i].get()
    }
    fn admit(&self, n: usize) -> bool {
        if self.suppressed.get() {
            return false;
        }
        if n > self.remaining() {
            self.omitted.set(true);
            return false;
        }
        let cell = &self.costs[self.scope.get()];
        cell.set(cell.get() + n);
        true
    }
    pub fn reset(&self) {
        for c in &self.costs {
            c.set(0);
        }
        self.scope.set(0);
        self.omitted.set(false);
    }
    fn arguments(&self, properties: &Value, out: &mut Value) {
        let Some(args) = properties["args"].as_array() else {
            return;
        };
        let mut cost = 384;
        let mut result = Vec::new();
        for arg in args.iter().take(8) {
            let (Some(index), Some(expr)) =
                (index(&arg["i"]), string(&arg["e"], 1024))
            else {
                continue;
            };
            cost += 256 + charge(expr);
            let mut value = json!({"i": index,"e": expr});
            if let Some(v) = string(&arg["v"], 1024) {
                cost += charge(v);
                value["v"] = json!(v);
            }
            result.push(value);
        }
        if self.admit(cost) {
            out["arguments"] = Value::Array(result);
            out["argument_limit"] = json!(8);
            out["arguments_complete"] = json!(false);
        }
    }
    fn declaration(&self, db: &Connection, id: i64, out: &mut Value) {
        if self.suppressed.get() {
            return;
        }
        if self.remaining() < 128 {
            self.omitted.set(true);
            return;
        }
        let mut cache = self.metadata.borrow_mut();
        let props = cache.entry(id).or_insert_with(|| {
            if self.metadata_bytes.get() >= JSON {
                self.omitted.set(true);
                return Value::Null;
            }
            properties(db, NODE, id, Some(&self.metadata_bytes))
                .unwrap_or_default()
        });
        for (k, max) in [("signature", 4096), ("return_type", 1024)] {
            if let Some(s) = string(&props[k], max)
                && self.admit(charge(s))
            {
                out[k] = json!(s);
            }
        }
        let (Some(names), Some(types), Some(count)) = (
            props["param_names"].as_array(),
            props["param_types"].as_array(),
            index(&props["param_count"]),
        ) else {
            return;
        };
        if names.len().max(types.len()) > 64.min(count as usize) {
            return;
        }
        let mut cost = 384;
        for p in names.iter().chain(types) {
            let Some(s) = string(p, 1024) else { return };
            cost += charge(s);
        }
        if self.admit(cost) {
            out["parameters"] =
                json!({"names": names,"types": types,"count": count});
        }
    }
}
fn index(v: &Value) -> Option<i64> {
    v.as_i64()
        .filter(|&n| (0..=i64::from(i32::MAX)).contains(&n))
}
fn string(v: &Value, max: usize) -> Option<&str> {
    v.as_str().filter(|s| s.len() <= max)
}
fn charge(s: &str) -> usize {
    128 + 8 * s.len()
}
const NODE: &str = "SELECT CASE WHEN length(CAST(properties AS BLOB))<=16384 THEN properties END FROM nodes WHERE id=?1";
const EDGE: &str = "SELECT CASE WHEN length(CAST(properties AS BLOB))<=16384 THEN properties END FROM edges WHERE id=?1";
fn properties(
    db: &Connection,
    sql: &str,
    id: i64,
    cost: Option<&Cell<usize>>,
) -> Option<Value> {
    db.prepare(sql)
        .ok()?
        .query_row([id], |r| {
            let raw = r.get_ref(0)?.as_bytes_or_null()?.unwrap_or_default();
            if let Some(cost) = cost {
                cost.set(cost.get() + raw.len());
            }
            Ok(serde_json::from_slice(raw).ok())
        })
        .ok()
        .flatten()
}

impl render::Budget {
    // yyjson_val_mut_copy allocates a scalar or a flat parameter array
    // in one contiguous block before attaching it to the parent.
    fn evidence_field(&self, value: &Value) {
        match value {
            Value::Array(items) => {
                self.allocate(1 + items.len(), 1);
                for s in items.iter().filter_map(Value::as_str) {
                    self.copy(s);
                }
            }
            Value::String(s) => {
                self.singles(1);
                self.copy(s);
            }
            Value::Number(_) => self.singles(1),
            _ => return,
        }
        self.fields(1);
    }
}

impl Graph<'_> {
    pub(super) fn symbol(&self, i: usize) -> Value {
        let n = &self.nodes[i];
        let [name, qn, file, label] =
            self.names[i].each_ref().map(|s| s.to_string_lossy());
        for s in [&name, &qn, &label, &file] {
            self.response.copy(s);
        }
        let mut value = json!({
            "id": n.id,
            "name": name,
            "qualified_name": qn,
            "file_path": file,
            "label": label,
            "start_line": n.line,
            "end_line": n.end,
            "component_id": self.component_id(n.component)
        });
        if n.component >= 0 && !self.groups.is_empty() {
            self.response.copy(&self.groups[self.components[n.component as usize].overview_group as usize].id);
            value["group_id"] = json!(
                self.groups[self.components[n.component as usize].overview_group
                    as usize]
                    .id
            );
        }
        self.response.singles(1);
        self.response
            .fields(8 + usize::from(value.get("group_id").is_some()));
        if self.control.options.evidence {
            self.evidence.declaration(self.db, n.id, &mut value);
            self.response.evidence_field(&value["signature"]);
            self.response.evidence_field(&value["return_type"]);
            if let Some(params) = value.get("parameters") {
                self.response.singles(1);
                for key in ["names", "types", "count"] {
                    self.response.evidence_field(&params[key]);
                }
                self.response.fields(1);
            }
        }
        value
    }
    pub(super) fn edge(&self, i: usize, witness: bool) -> Value {
        let e = &self.edges[i];
        let (a, b) = e.endpoints();
        self.response.singles(1);
        let mut value = if witness {
            self.response.fields(1);
            let source = self.symbol(a);
            self.response.fields(1);
            let target = self.symbol(b);
            self.response.fields(2);
            json!({"edge_id": e.id,"source": source,"target": target})
        } else {
            self.response.fields(4);
            json!({"id": e.id,"source_id": self.nodes[a].id,"target_id": self.nodes[b].id})
        };
        value["type"] = json!(TYPES[e.kind as usize]);
        let Some(props) = properties(self.db, EDGE, e.id, None) else {
            return value;
        };
        let file = &self.names[a][2];
        if let Some(line) = props["line"].as_i64().filter(|&v| v > 0)
            && !file.is_empty()
        {
            self.response.singles(1);
            self.response.fields(3);
            self.response.copy(&file.to_string_lossy());
            value["callsite"] =
                json!({"file_path": file.to_string_lossy(),"line": line});
        }
        let mut resolution = json!({});
        if let Some(strategy) = string(&props["strategy"], 128) {
            self.response.copy(strategy);
            resolution["strategy"] = json!(strategy);
        }
        if let Some(c) = props["confidence"].as_f64() {
            resolution["confidence"] = json!(c);
        }
        if let Some(c) = props["candidates"].as_i64().filter(|&v| v >= 0) {
            resolution["candidates"] = json!(c);
        }
        self.response.singles(1); // even when the empty resolution is discarded
        if let Some(fields) = resolution.as_object().filter(|o| !o.is_empty()) {
            self.response.fields(fields.len() + 1);
            value["resolution"] = resolution;
        }
        if e.kind == 1 && self.control.options.evidence {
            self.evidence.arguments(&props, &mut value);
            if let Some(args) = value["arguments"].as_array() {
                self.response.singles(1);
                for arg in args {
                    self.response.singles(1);
                    for key in ["i", "e", "v"] {
                        self.response.evidence_field(&arg[key]);
                    }
                }
                self.response.fields(3); // arguments and two limits
            }
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_evidence_skips_invalid_slots_without_renumbering() {
        let evidence = Evidence::default();
        let mut edge = json!({});
        let props = json!({
            "args":  [
            {"i":  -1,
            "e":  "skip"},
            {"i":  1,
            "e":  "a",
            "v":  "bound"},
            {"i":  2,
            "e":  "x".repeat(1025)},
            {"i":  3,
            "e":  "b"}
        ]
        });
        evidence.arguments(&props, &mut edge);
        assert_eq!(
            edge["arguments"],
            json!([
                {"i": 1, "e": "a", "v": "bound"}, {"i": 3, "e": "b"}
            ])
        );
        assert_eq!(edge["arguments_complete"], false);
    }

    #[test]
    fn evidence_budgets_are_independent() {
        let evidence = Evidence::default();
        assert!(evidence.admit(256 * 1024));
        assert!(!evidence.admit(1));
        evidence.scope.set(1);
        assert!(evidence.admit(768 * 1024));
        evidence.scope.set(2);
        assert!(evidence.admit(1024 * 1024));
        assert!(evidence.omitted.get());
        evidence.reset();
        assert_eq!(evidence.remaining(), 256 * 1024);
        assert!(!evidence.omitted.get());
    }
}
