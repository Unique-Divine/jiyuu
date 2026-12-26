//! Encode the page selected by the MCP tool registry.

use serde::Serialize;
use serde_json::value::RawValue;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Annotations {
    read_only_hint: bool,
    destructive_hint: bool,
    idempotent_hint: bool,
    open_world_hint: bool,
}

#[derive(Serialize)]
struct ToolMeta {
    #[serde(rename = "anthropic/alwaysLoad")]
    always_load: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Tool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a RawValue,
    annotations: Annotations,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    meta: Option<ToolMeta>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolList<'a> {
    tools: Vec<Tool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

fn build_tool_list(
    tools: Vec<Tool<'_>>,
    next_cursor: Option<usize>,
) -> Option<Vec<u8>> {
    serde_json::to_vec(&ToolList {
        tools,
        next_cursor: next_cursor.map(|offset| offset.to_string()),
    })
    .ok()
}

pub(super) fn page(
    definitions: impl Iterator<Item = &'static super::Definition>,
    next: Option<usize>,
) -> Option<Vec<u8>> {
    let tools = definitions
        .map(|d| {
            Some(Tool {
                name: d.name.to_str().ok()?,
                description: d.description.to_str().ok()?,
                input_schema: serde_json::from_str(d.schema.to_str().ok()?)
                    .ok()?,
                annotations: Annotations {
                    read_only_hint: d.read_only,
                    destructive_hint: d.destructive,
                    idempotent_hint: d.idempotent,
                    open_world_hint: d.open_world,
                },
                meta: d.upfront.then_some(ToolMeta { always_load: true }),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    build_tool_list(tools, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_schema_and_annotations_and_omits_absent_cursor() {
        let schema = r#"{"type":"object","properties":{"z":{"type":"string"},"a":{"type":"integer"}}}"#;
        let tool = Tool {
            name: "search_graph",
            description: "Search the graph",
            input_schema: serde_json::from_str(schema).unwrap(),
            annotations: Annotations {
                read_only_hint: true,
                destructive_hint: false,
                idempotent_hint: true,
                open_world_hint: false,
            },
            meta: Some(ToolMeta { always_load: true }),
        };
        let response = build_tool_list(vec![tool], Some(8)).unwrap();
        assert_eq!(
            String::from_utf8(response).unwrap(),
            format!(
                r#"{{"tools":[{{"name":"search_graph","description":"Search the graph","inputSchema":{schema},"annotations":{{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}},"_meta":{{"anthropic/alwaysLoad":true}}}}],"nextCursor":"8"}}"#
            ),
        );
        assert_eq!(build_tool_list(vec![], None).unwrap(), br#"{"tools":[]}"#);
    }
}
