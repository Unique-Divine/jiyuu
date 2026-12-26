//! The MCP initialize result for the linked Mori daemon.

use serde::Serialize;

#[derive(Serialize)]
struct ServerInfo<'a> {
    name: &'a str,
    version: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListCapability {
    list_changed: bool,
}

#[derive(Serialize)]
struct Capabilities {
    tools: ListCapability,
    prompts: ListCapability,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Initialize<'a> {
    protocol_version: &'a str,
    server_info: ServerInfo<'a>,
    capabilities: Capabilities,
    instructions: &'a str,
}

pub(super) fn build_initialize(
    requested: Option<&str>,
    supported: &[&str],
    name: &str,
    version: &str,
    instructions: &str,
) -> Option<Vec<u8>> {
    let latest = *supported.first()?;
    let protocol_version = requested
        .filter(|version| supported.contains(version))
        .unwrap_or(latest);
    let response = Initialize {
        protocol_version,
        server_info: ServerInfo { name, version },
        capabilities: Capabilities {
            tools: ListCapability {
                list_changed: false,
            },
            prompts: ListCapability {
                list_changed: false,
            },
        },
        instructions,
    };
    serde_json::to_vec(&response).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn negotiates_from_the_servers_ordered_versions() {
        let versions = ["2025-11-25", "2025-06-18", "2024-11-05"];
        for (requested, expected) in [
            (Some("2024-11-05"), "2024-11-05"),
            (Some("9999-01-01"), "2025-11-25"),
            (None, "2025-11-25"),
        ] {
            let response = build_initialize(
                requested,
                &versions,
                "mori-graph",
                "0.13.1",
                "Scout instructions with a \"quote\".",
            )
            .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&response).unwrap(),
                json!({
                    "protocolVersion": expected,
                    "serverInfo": {"name": "mori-graph", "version": "0.13.1"},
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "prompts": {"listChanged": false},
                    },
                    "instructions": "Scout instructions with a \"quote\".",
                }),
            );
        }
        assert!(build_initialize(None, &[], "mori", "test", "").is_none());
    }
}
