//! Scratch directories and settings-file helpers for the hook tests.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::node::Node;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A scratch directory under the system temp directory, removed on drop.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub(super) fn new(tag: &str) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = crate::settings::test_dir::canonical(&std::env::temp_dir())
            .expect("temp dir")
            .join(format!("mori-hooks-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&root).expect("create scratch dir");
        Self(root)
    }

    pub(super) fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().expect("UTF-8 path").to_owned()
    }

    pub(super) fn write(&self, name: &str, text: &str) -> String {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, text).expect("write fixture");
        self.path(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn read(path: &str) -> String {
    fs::read_to_string(path).expect("read file")
}

pub(super) fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// The C `test_count_exec_hook`: hooks under `event` whose entry matcher is
/// `matcher`, whose command is `command` and whose args are exactly `[arg]`.
pub(super) fn count_exec_hook(
    settings: &str,
    event: &str,
    matcher: &str,
    command: &str,
    arg: &str,
) -> usize {
    hooks_of(settings, event, Some(matcher))
        .iter()
        .filter(|hook| {
            hook.get("command").and_then(Node::as_str) == Some(command)
                && hook.get("args")
                    == Some(&Node::Array(vec![Node::String(arg.to_owned())]))
        })
        .count()
}

/// The C `test_count_hook_command`: hooks under `event` with this command.
pub(super) fn count_hook_command(
    settings: &str,
    event: &str,
    command: &str,
) -> usize {
    hooks_of(settings, event, None)
        .iter()
        .filter(|hook| {
            hook.get("command").and_then(Node::as_str) == Some(command)
        })
        .count()
}

/// Every hook object under `hooks.<event>`, optionally for one matcher.
pub(super) fn hooks_of(
    settings: &str,
    event: &str,
    matcher: Option<&str>,
) -> Vec<Node> {
    let root = Node::parse(settings.as_bytes()).expect("settings parse");
    let entries = root
        .get("hooks")
        .and_then(|hooks| hooks.get(event))
        .and_then(Node::as_array)
        .cloned()
        .unwrap_or_default();
    entries
        .iter()
        .filter(|entry| {
            matcher.is_none()
                || entry.get("matcher").and_then(Node::as_str) == matcher
        })
        .flat_map(|entry| {
            entry
                .get("hooks")
                .and_then(Node::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}
