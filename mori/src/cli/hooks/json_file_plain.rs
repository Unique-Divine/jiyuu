//! Test stand-in for `json_file.rs`, used when the crate is built without
//! the C program. It keeps the same contract but rewrites the whole
//! document, so it does not keep comments or formatting. Tests that check
//! those run in the linked build.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::super::node::Node;
use super::{HookError, HookResult};

pub(super) fn read(path: &OsStr) -> HookResult<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(HookError),
    }
}

fn members(node: &mut Node) -> HookResult<&mut Vec<(String, Node)>> {
    match node {
        Node::Object(members) => Ok(members),
        _ => Err(HookError),
    }
}

fn member<'a>(
    members: &'a mut [(String, Node)],
    key: &str,
) -> Option<&'a mut Node> {
    members
        .iter_mut()
        .find_map(|(name, value)| (name == key).then_some(value))
}

pub(super) fn edit_event(
    path: &OsStr,
    hook_event: &str,
    raw: Option<&[u8]>,
    expected: Option<&[u8]>,
) -> HookResult {
    if read(path)?.as_deref() != expected {
        return Err(HookError);
    }
    let mut root = match expected {
        Some(document) => Node::parse(document)?,
        None => Node::Object(Vec::new()),
    };
    let root_members = members(&mut root)?;
    match raw {
        Some(raw) => {
            let event = Node::parse(raw)?;
            if member(root_members, "hooks").is_none() {
                root_members
                    .push(("hooks".to_owned(), Node::Object(Vec::new())));
            }
            let hooks =
                members(member(root_members, "hooks").ok_or(HookError)?)?;
            match member(hooks, hook_event) {
                Some(slot) => *slot = event,
                None => hooks.push((hook_event.to_owned(), event)),
            }
        }
        None => {
            if let Some(hooks) = member(root_members, "hooks") {
                members(hooks)?.retain(|(name, _)| name != hook_event);
            }
        }
    }
    if let Some(parent) = Path::new(path).parent() {
        fs::create_dir_all(parent).map_err(|_| HookError)?;
    }
    let mut out = root.pretty()?;
    out.push(b'\n');
    fs::write(path, out).map_err(|_| HookError)
}
