use super::*;
const BASIS: &str = "common_source_directory_aggregate";
fn role(test: bool) -> &'static str {
    if test { "test" } else { "non_test" }
}
impl Graph<'_> {
    fn part(&self, i: usize, overview: bool) -> Value {
        let c = &self.components[i];
        let root = &self.nodes[c.root as usize];
        let rep = c.representative as usize;
        let basis = if c.atoms > 1 {
            "interaction_community"
        } else if self.nodes[rep].declared {
            "declared_module"
        } else {
            "unassigned"
        };
        self.response.copy(&self.names[rep][0].to_string_lossy());
        let mut v = json!({
            "id": self.component_id(i as i32),
            "label": self.names[rep][0].to_string_lossy(),
            "basis": basis,
            "role": role(root.test),
            "member_count": c.members,
            "file_count": c.files,
            "representatives": [self.symbol(rep)],
            "omitted_members": c.members - 1
        });
        if overview {
            self.response
                .copy(&self.groups[c.overview_group as usize].id);
            v["group_id"] = json!(self.groups[c.overview_group as usize].id);
        } else {
            v["atom_count"] = json!(c.atoms);
            v["role_basis"] = json!(if !root.test {
                "no_test_evidence"
            } else if root.test_property {
                "indexed_is_test"
            } else {
                "test_path_convention"
            });
        }
        v
    }
    fn links(
        &self,
        deps: &[Dependency],
        overview: bool,
    ) -> Result<(Vec<Value>, usize)> {
        let mut rows = Vec::new();
        let limit = if overview {
            4096
        } else {
            self.control.options.dependencies as usize
        };
        let id = |i: i32| {
            if overview {
                self.response.copy(&self.groups[i as usize].id);
                self.groups[i as usize].id.clone()
            } else {
                self.component_id(i)
            }
        };
        let mut total = 0;
        for group in deps.chunk_by(|a, b| {
            a.source == b.source && a.target == b.target && a.kind == b.kind
        }) {
            total += 1;
            let d = &group[0];
            if rows.len() < limit
                && (overview
                    || self.components[d.source as usize].displayed >= 0
                        && self.components[d.target as usize].displayed >= 0)
            {
                rows.push(json!({
                    "source": id(d.source),
                    "target": id(d.target),
                    "type": TYPES[d.kind as usize],
                    "count": group.len(),
                    "witnesses": [self.edge(d.edge as usize,true)],
                    "omitted_witnesses": group.len() - 1
                }));
            }
            self.check()?;
        }
        Ok((rows, total))
    }
    fn overview(&self) -> Result<Value> {
        let mut groups = Vec::new();
        let mut parts = Vec::new();
        let mut omitted = 0;
        let mut count = 0;
        let mut links = Vec::new();
        let ready = self.limited.is_none();
        if ready {
            for (g, group) in self.groups.iter().enumerate() {
                self.response.copy(&group.id);
                self.response.copy(&group.label);
                let mut ids = Vec::new();
                let mut reps = Vec::new();
                for (i, c) in self
                    .components
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.overview_group as usize == g)
                {
                    ids.push(self.component_id(i as i32));
                    if reps.is_empty() {
                        reps.push(self.symbol(c.representative as usize));
                    }
                }
                groups.push(json!({
                    "id": group.id,
                    "label": group.label,
                    "role": role(group.test),
                    "basis": BASIS,
                    "component_count": group.components,
                    "member_count": group.members,
                    "file_count": group.files,
                    "component_ids": ids,
                    "representatives": reps,
                    "omitted_representatives": (group.components - 1).max(0)
                }));
                self.check()?;
            }
            for (i, c) in self.components.iter().enumerate() {
                if !c.listed {
                    omitted += 1;
                    continue;
                }
                parts.push(self.part(i, true));
                if i % 256 == 0 {
                    self.check()?;
                }
            }
            (links, count) = self.links(&self.dependencies(true)?, true)?;
        }
        Ok(json!({
            "grouping_basis": BASIS,
            "grouping_depth": self.grouping_depth,
            "groups": groups,
            "components": parts,
            "connections": links,
            "complete": ready && links.len() == count && omitted == 0,
            "totals": {
                "groups": groups.len(),
                "components": parts.len() + omitted,
                "accounted_nodes": if ready { self.accounted } else { 0 },
                "connections": count
            },
            "limits": {
                "omitted_connections": count - links.len(),
                "omitted_component_entries": omitted
            }
        }))
    }

    pub(super) fn response(&mut self) -> Result<Vec<u8>> {
        let load = self.load();
        if self.control.cancelled.get() {
            return Err(-3);
        }
        if self.control.expired.get() {
            self.limited = Some(TIME_WARNING);
        }
        if self.limited.is_none() {
            load?;
        }
        let mut result = self.render();
        if result == Err(TEXT_LIMIT)
            && self.control.options.evidence
            && self.limited.is_none()
            && !self.control.stopped()
        {
            self.evidence.suppressed.set(true);
            result = self.render();
        }
        if result.is_err()
            && (result == Err(TEXT_LIMIT) || self.control.expired.get())
            && !self.control.cancelled.get()
        {
            self.limited = Some(if self.control.expired.get() {
                TIME_WARNING
            } else {
                JSON_WARNING
            });
            result = self.render();
        }
        result
    }
    fn render(&mut self) -> Result<Vec<u8>> {
        self.response = Budget::default();
        self.response.copy(&self.project.to_string_lossy());
        self.evidence.reset();
        let ready = self.limited.is_none();
        let shown = if ready {
            let n = self.rank()?;
            self.check()?;
            n as usize
        } else {
            0
        };
        let o = &self.control.options;
        let overview = self.overview()?;
        let mut parts = Vec::new();
        let mut dependencies = Vec::new();
        let mut dependency_count = 0;
        let mut entries = Vec::new();
        let mut indexes = Vec::new();
        let mut entry_count = 0;
        let mut paths = Vec::new();
        let mut truncated = false;
        let mut warnings = Vec::new();
        let mut cycles = Vec::new();
        let mut omitted = 0;
        if ready {
            for (i, c) in self.components.iter().enumerate() {
                if c.displayed >= 0 {
                    parts.push(self.part(i, false));
                }
            }
            let deps = self.dependencies(false)?;
            (dependencies, dependency_count) = self.links(&deps, false)?;
            (cycles, omitted) = self.cycles(&deps)?;
            for handlers in [false, true] {
                for (i, n) in self.nodes.iter().enumerate() {
                    if n.component < 0
                        || !(if handlers { n.handler } else { n.entry })
                    {
                        continue;
                    }
                    entry_count += 1;
                    if entries.len() < 128 {
                        indexes.push(i);
                        self.evidence.scope.set(if n.id == o.entry {
                            2
                        } else {
                            0
                        });
                        entries.push(self.symbol(i));
                    }
                }
            }
            self.evidence.scope.set(2);
            if o.target == 0 {
                if o.entry != 0 {
                    indexes.clear();
                    if let Some(i) = self
                        .find(o.entry)
                        .filter(|&i| self.nodes[i].component >= 0)
                    {
                        indexes.push(i);
                    } else {
                        warnings.push("The selected entry point is absent from this indexed generation.");
                    }
                }
                (paths, truncated) = self.paths(&indexes)?;
            }
            self.evidence.scope.set(0);
        }
        let behavior = self.behavior(&mut paths)?;
        let count = if ready { self.components.len() } else { 0 };
        let complete =
            ready && shown == count && dependencies.len() == dependency_count;
        let mut limits = json!({
            "node_budget": o.nodes,
            "edge_budget": o.edges,
            "omitted_components": count - shown,
            "omitted_dependencies": dependency_count - dependencies.len(),
            "omitted_entrypoints": entry_count - entries.len(),
            "omitted_cycles": omitted,
            "paths_truncated": truncated,
            "path_depth": o.depth
        });
        warnings.push("Component candidates are inferred from indexed declarations and interactions; they do not establish intended responsibilities or deployment boundaries.");
        warnings.push("Paths are bounded static witnesses, not observed executions. Callback references are not invocation evidence. Index coverage gaps remain possible.");
        if self.unmodeled != 0 && ready {
            warnings.push("Some indexed edge types are outside this projection's relationship vocabulary; see unmodeled_edges. Similarity and change-history edges are not structural interactions.");
        }
        if let Some(msg) = self.limited {
            warnings.push(msg);
        }
        if !complete && ready {
            warnings.push("The displayed projection is capped; totals include omitted components and dependencies.");
        }
        if omitted != 0 && ready {
            warnings.push("Dependency cycles involving omitted components are not drawn; see omitted_cycles.");
        }
        if o.evidence {
            let suppressed = self.evidence.suppressed.get();
            let limited = suppressed || self.evidence.omitted.get();
            limits["behavior_evidence_budget_hit"] = json!(limited);
            if suppressed {
                warnings.push("Optional behavior evidence was omitted entirely to keep the base graph within the response memory budget.");
            } else if limited {
                warnings.push("Optional behavior evidence was omitted from some symbols or calls after reaching its memory budget; absent fields remain unknown.");
            }
        }
        let visible = |n: i32| if ready { n } else { 0 };
        let totals = json!({
            "nodes": self.totals[0],
            "files": self.totals[2],
            "edges": self.totals[1],
            "accounted_nodes": visible(self.accounted),
            "structural_nodes": visible(self.nodes.len() as i32 - self.accounted),
            "components": count,
            "dependencies": dependency_count,
            "entrypoints": entry_count,
            "cycles": cycles.len() + omitted,
            "relationship_edges": visible(self.relationships),
            "unmodeled_edges": visible(self.unmodeled)
        });
        let mut root = json!({
            "schema_version": 1,
            "kind": "static_projection",
            "project": self.project.to_string_lossy(),
            "status": if ready { "ready" } else { "limited" },
            "complete": complete,
            "totals": totals,
            "elapsed_ms": native::now().saturating_sub(self.control.started)
        });
        for (key, value) in [
            ("overview", overview),
            ("components", Value::Array(parts)),
            ("dependencies", Value::Array(dependencies)),
            ("cycles", Value::Array(cycles)),
            ("entrypoints", Value::Array(entries)),
            ("paths", Value::Array(paths)),
            ("warnings", json!(warnings)),
            ("limits", limits),
            ("behavior", behavior),
        ] {
            root[key] = value;
        }
        let mut buffer = Bounded::new(&root, &self.response)?;
        serde_json::to_writer(&mut buffer, &wire::Wire(&root))
            .map_err(|_| TEXT_LIMIT)?;
        Ok(buffer.data)
    }
}

// yyjson owns all copied strings and allocated values until the entire
// document is freed, including the IDs of discarded SCCs. Each render
// attempt (including a retry without evidence) gets fresh pools.
#[derive(Default)]
pub(super) struct Budget {
    allocated: Cell<usize>,
    free: Cell<usize>,
    next: Cell<usize>,
    discarded: Cell<usize>,
}
impl Budget {
    pub(super) fn copy(&self, text: &str) {
        let need = text.len() + 1;
        if need > self.free.get() {
            let next = self.next.get().max(256);
            let size = next.max(need + 16);
            self.allocated.set(self.allocated.get() + size);
            self.free.set(size - 16);
            self.next.set((next * 2).min(0x10000000));
        }
        self.free.set(self.free.get() - need);
    }
    pub(super) fn discard(&self, count: usize) {
        self.discarded.set(self.discarded.get() + count);
    }
}
// Retain the native response budget in units of mutable JSON values.
// Object keys also occupy slots. The pool doubles from 16 slots and
// reserves one slot per chunk for its header. The compact writer starts
// with 18 bytes per value and grows by at least half its previous size.
struct Bounded {
    data: Vec<u8>,
    remaining: usize,
    capacity: usize,
}

fn slots(value: &Value) -> usize {
    1 + match value {
        Value::Array(a) => a.iter().map(slots).sum(),
        // yyjson_mut_obj_add_val reserves a key/value pair, then replaces
        // the second pointer with the already allocated child. That unused
        // slot still counts for containers and copied evidence scalars.
        Value::Object(o) => o
            .iter()
            .map(|(key, child)| {
                let attached = child.is_array()
                    || child.is_object()
                    || matches!(
                        key.as_str(),
                        "signature" | "return_type" | "i" | "e" | "v"
                    )
                    || key == "count" && o.contains_key("names");
                1 + usize::from(attached) + slots(child)
            })
            .sum::<usize>(),
        _ => 0,
    }
}

impl Bounded {
    fn new(root: &Value, budget: &Budget) -> Result<Self> {
        let values = slots(root) + budget.discarded.get();
        // Mutable document, including allocator and both pools.
        let mut remaining = JSON
            .checked_sub(120 + budget.allocated.get())
            .ok_or(TEXT_LIMIT)?;
        let mut chunk = 16;
        let mut available = 0;
        while available < values {
            remaining = remaining.checked_sub(chunk * 24).ok_or(TEXT_LIMIT)?;
            available += chunk - 1;
            chunk *= 2;
        }
        let capacity = values * 18 + 64;
        if capacity > remaining {
            return Err(TEXT_LIMIT);
        }
        let mut data = Vec::new();
        data.try_reserve_exact(capacity).map_err(|_| ERROR)?;
        Ok(Self {
            data,
            remaining,
            capacity,
        })
    }
}
impl std::io::Write for Bounded {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let need = self.data.len() + b.len();
        if need >= self.capacity {
            self.capacity += (self.capacity / 2).max(b.len());
            if self.capacity > self.remaining {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            self.data
                .try_reserve_exact(self.capacity - self.data.len())
                .map_err(|_| std::io::ErrorKind::OutOfMemory)?;
        }
        self.data.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
