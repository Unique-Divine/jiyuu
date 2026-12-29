//! The MCP recording includes the JSON text, so the order of object
//! members is part of the wire format. Keep that policy local to the
//! projection instead of changing serde_json's Map for every tool.
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::{Map, Value};

pub(super) struct Wire<'a>(pub &'a Value);

fn fields(object: &Map<String, Value>) -> &'static str {
    let has = |key: &str| object.contains_key(key);
    if has("qualified_name") {
        "id name qualified_name label file_path start_line end_line component_id group_id signature return_type parameters distance"
    } else if has("edge_id") {
        "edge_id source target type callsite resolution arguments argument_limit arguments_complete"
    } else if has("source_id") && !has("mode") {
        "id source_id target_id type callsite resolution arguments argument_limit arguments_complete"
    } else if has("witnesses") {
        "source target type count witnesses omitted_witnesses"
    } else if has("component_count") {
        "id label role basis component_count member_count file_count component_ids representatives omitted_representatives"
    } else if has("atom_count") {
        "id label basis member_count file_count atom_count role role_basis representatives omitted_members"
    } else if has("representatives") {
        "id label group_id basis role member_count file_count representatives omitted_members"
    } else if has("strategy") || has("confidence") || has("candidates") {
        "strategy confidence candidates"
    } else if has("file_path") {
        "file_path line"
    } else if has("i") {
        "i e v"
    } else if has("names") {
        "names types count"
    } else if has("entrypoint_id") {
        "entrypoint_id nodes edges"
    } else if has("mode") {
        "mode source_id target_id max_hops reachable_targets nodes edges cycles limits_hit totals reachable complete corridor_complete"
    } else if has("reachable_nodes") {
        "reachable_nodes omitted_targets corridor_nodes corridor_edges"
    } else if has("grouping_basis") {
        "grouping_basis grouping_depth groups components connections totals limits complete"
    } else if has("groups") {
        "groups components accounted_nodes connections"
    } else if has("omitted_connections") {
        "omitted_connections omitted_component_entries"
    } else if has("node_budget") {
        "node_budget edge_budget omitted_components omitted_dependencies omitted_entrypoints omitted_cycles paths_truncated path_depth behavior_evidence_budget_hit"
    } else if has("schema_version") {
        "schema_version kind project components dependencies cycles entrypoints paths warnings totals limits overview behavior status complete elapsed_ms"
    } else if has("structural_nodes") {
        "nodes files edges accounted_nodes structural_nodes components dependencies entrypoints cycles relationship_edges unmodeled_edges"
    } else {
        "component_ids node_ids"
    }
}

impl Serialize for Wire<'_> {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Array(items) => {
                serializer.collect_seq(items.iter().map(Wire))
            }
            Value::Object(obj) => {
                let mut map = serializer.serialize_map(Some(obj.len()))?;
                let mut emitted = 0;
                let order = fields(obj);
                for key in order.split_ascii_whitespace() {
                    if let Some(value) = obj.get(key) {
                        map.serialize_entry(key, &Wire(value))?;
                        emitted += 1;
                    }
                }
                if emitted != obj.len() {
                    for (key, value) in obj {
                        if !order.split_ascii_whitespace().any(|k| k == key) {
                            map.serialize_entry(key, &Wire(value))?;
                        }
                    }
                }
                map.end()
            }
            value => value.serialize(serializer),
        }
    }
}
