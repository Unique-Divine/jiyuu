//! Registry, profile selection and wire responses shared by the daemon and native clients.
pub(crate) mod codec;
pub(crate) mod native;
mod prompts;
mod registry;
use crate::decorator_tags::json::{self, Value};
use registry::*;
use std::ffi::CStr;

struct Definition {
    name: &'static CStr,
    description: &'static CStr,
    schema: &'static CStr,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
    upfront: bool,
    analysis: bool,
    scout: bool,
}

impl Definition {
    fn allowed(&self, profile: i32) -> bool {
        match profile {
            0 => true,
            1 => self.analysis,
            2 => self.scout,
            _ => false,
        }
    }
}

fn lookup(name: &CStr) -> Option<&'static Definition> {
    TOOLS.iter().find(|tool| tool.name == name)
}

fn help() -> String {
    let mut text = String::from("Tools:");
    let mut column = text.len();
    for (i, tool) in TOOLS.iter().enumerate() {
        let sep = if i + 1 == TOOLS.len() { "" } else { "," };
        let size = 1 + tool.name.count_bytes() + sep.len();
        if i > 0 && column + size > 74 {
            text.push_str("\n ");
            column = 1;
        }
        text.push(' ');
        text.push_str(&tool.name.to_string_lossy());
        text.push_str(sep);
        column += size;
    }
    text.push('\n');
    text
}

fn text(value: &Value) -> Option<&str> {
    value.as_str()?.split('\0').next()
}

fn page(profile: i32, params: Option<&Value>) -> Option<Vec<u8>> {
    let cursor = params.and_then(|v| v.get("cursor"));
    let start = cursor.map_or(0, |v| {
        text(v)
            .and_then(|s| {
                s.trim_start_matches(|c: char| c.is_ascii_whitespace())
                    .parse::<i64>()
                    .ok()
            })
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(TOOLS.len())
            .min(TOOLS.len())
    });
    let count = if cursor.is_some() { 8 } else { TOOLS.len() };
    let tools = TOOLS
        .iter()
        .filter(|tool| tool.allowed(profile))
        .collect::<Vec<_>>();
    let next = (start + count < tools.len()).then_some(start + count);
    tool_list::page(tools.into_iter().skip(start).take(count), next)
}

fn initialize(
    profile: i32,
    params: Option<&Value>,
    version: &str,
) -> Option<Vec<u8>> {
    let instructions = match profile {
        1 => MCP_ANALYSIS_SERVER_INSTRUCTIONS,
        2 => MCP_SCOUT_SERVER_INSTRUCTIONS,
        _ => MCP_SERVER_INSTRUCTIONS,
    };
    initialize::build_initialize(
        params.and_then(|p| p.get("protocolVersion")).and_then(text),
        &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"],
        "mori-graph",
        version,
        instructions,
    )
}
mod initialize;
mod tool_list;

#[path = "../mcp_dispatch/mod.rs"]
mod decoder;

#[test]
fn all_schemas_can_be_listed() {
    for tool in TOOLS {
        assert!(
            tool_list::page(std::iter::once(tool), None).is_some(),
            "{:?}",
            tool.name
        );
    }
    assert!(page(0, None).is_some());
}

pub(crate) fn error_text(msg: &CStr) -> *mut std::ffi::c_char {
    codec::result(msg.to_bytes(), true)
        .map_or(std::ptr::null_mut(), |data| crate::compact::owned(&data))
}
