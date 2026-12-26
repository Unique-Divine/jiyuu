//! Dispatch MCP methods to C operations and decode tool call parameters.

use std::fmt;

use serde::Deserialize;
use serde::de::{MapAccess, Visitor};
use serde_json::value::RawValue;

#[derive(Default)]
pub(super) struct ToolCall<'a> {
    pub(super) name: Option<String>,
    pub(super) arguments: Option<&'a RawValue>,
}

impl<'de> Deserialize<'de> for ToolCall<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct ToolCallVisitor;

        impl<'de> Visitor<'de> for ToolCallVisitor {
            type Value = ToolCall<'de>;

            fn expecting(
                &self,
                formatter: &mut fmt::Formatter<'_>,
            ) -> fmt::Result {
                formatter.write_str("MCP tool call parameters")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut name: Option<&RawValue> = None;
                let mut arguments = None;
                while let Some((key, value)) =
                    map.next_entry::<String, &RawValue>()?
                {
                    // yyjson_obj_get returns the first key, even when
                    // its value is null or has the wrong type.
                    match key.as_str() {
                        "name" if name.is_none() => name = Some(value),
                        "arguments" if arguments.is_none() => {
                            arguments = Some(value)
                        }
                        _ => {}
                    }
                }
                let name = name
                    .filter(|value| value.get().starts_with('"'))
                    .map(|value| serde_json::from_str(value.get()))
                    .transpose()
                    .map_err(serde::de::Error::custom)?;
                Ok(ToolCall { name, arguments })
            }
        }

        deserializer.deserialize_map(ToolCallVisitor)
    }
}

pub(super) fn decode_tool_call(
    params: &str,
) -> serde_json::Result<ToolCall<'_>> {
    // The JSON-RPC parser has already validated the value. As in the C
    // build, looking up a key on a non-object gives a missing name.
    if params.trim_start().starts_with('{') {
        serde_json::from_str(params)
    } else {
        Ok(ToolCall::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_first_keys_without_rewriting_arguments() {
        let input = r#"{"name":"list_\u0070rojects","name":"ignored","arguments":{"format":"json","format":"tree"},"arguments":null}"#;
        let call = decode_tool_call(input).unwrap();
        assert_eq!(call.name.as_deref(), Some("list_projects"));
        assert_eq!(
            call.arguments.unwrap().get(),
            r#"{"format":"json","format":"tree"}"#,
        );

        let call = decode_tool_call(
            r#"{"name":null,"name":"ignored","arguments":null}"#,
        )
        .unwrap();
        assert!(call.name.is_none());
        assert_eq!(call.arguments.unwrap().get(), "null");
    }

    #[test]
    fn leaves_missing_fields_and_non_object_parameters_empty() {
        for input in ["", "null", "[]", "5", "{}"] {
            let call = decode_tool_call(input).unwrap();
            assert!(call.name.is_none(), "{input}");
            assert!(call.arguments.is_none(), "{input}");
        }
    }
}
