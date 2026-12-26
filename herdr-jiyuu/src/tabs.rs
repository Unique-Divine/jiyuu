use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::{herdr_config_path, Client, HerdrError, Target};

#[derive(Serialize, Deserialize)]
struct Tab {
    tab_id: String,
    workspace_id: String,
    label: String,
    focused: bool,
    pane_count: usize,
    agent_status: String,
    #[serde(default)]
    agent_count: usize,
    #[serde(default)]
    status_icon: String,
    #[serde(default)]
    panes: Vec<EditorPane>,
}

#[derive(Serialize, Deserialize)]
struct EditorPane {
    pane_id: String,
    kind: String,
    title: String,
    status: String,
    status_icon: String,
}

#[derive(Deserialize)]
struct SnapshotPane {
    pane_id: String,
    tab_id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(flatten)]
    chat: Chat,
    #[serde(default)]
    display_agent: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    terminal_title_stripped: Option<String>,
    #[serde(default)]
    foreground_cwd: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    agent_status: String,
}

#[derive(Deserialize)]
struct Layout {
    tab_id: String,
    zoomed: bool,
    focused_pane_id: String,
}

#[derive(Deserialize)]
struct TabList {
    tabs: Vec<Tab>,
}

#[derive(Deserialize)]
struct SnapshotResponse {
    snapshot: Snapshot,
}

#[derive(Deserialize)]
struct Snapshot {
    workspaces: Vec<Workspace>,
    tabs: Vec<Tab>,
    agents: Vec<AgentLocation>,
    #[serde(default)]
    panes: Vec<SnapshotPane>,
    #[serde(default)]
    layouts: Vec<Layout>,
}

#[derive(Deserialize)]
struct Workspace {
    workspace_id: String,
    label: String,
}

#[derive(Deserialize)]
struct AgentLocation {
    tab_id: String,
}

#[derive(Serialize)]
struct EditorWorkspace {
    workspace_id: String,
    label: String,
    tabs: Vec<Tab>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WorkspaceOrder {
    workspace_id: String,
    tab_ids: Vec<String>,
}

/// What the editor sends: every workspace, tab and pane, in buffer order.
#[derive(Deserialize)]
struct EditedWorkspace {
    workspace_id: String,
    tabs: Vec<EditedTab>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct EditedTab {
    tab_id: String,
    pane_ids: Vec<String>,
}

#[derive(Deserialize)]
struct EditorSave {
    original: Vec<EditedWorkspace>,
    desired: Vec<EditedWorkspace>,
    /// What each pane held when the user confirmed closing it. Only these
    /// chats are asked to exit.
    #[serde(default)]
    closing: HashMap<String, Chat>,
}

/// Printed once a save has changed anything, even when a later step failed.
#[derive(Serialize)]
struct SaveReport {
    reordered: bool,
    moved: usize,
    closed: usize,
    /// Closed chats that did not exit by themselves first.
    forced: usize,
    error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Open a temporary pane beside `near`, so moving `near` out leaves `tab`
    /// open for a pane that arrives later.
    Hold {
        tab: String,
        near: String,
    },
    Move {
        pane: String,
        to: String,
    },
    /// Close the temporary pane in `tab`.
    Release {
        tab: String,
    },
    /// End a pane whose row was deleted.
    Close {
        pane: String,
    },
}

#[derive(Serialize, Deserialize)]
struct WorkspaceEdit {
    original: Vec<WorkspaceOrder>,
    desired: Vec<WorkspaceOrder>,
}

#[derive(Serialize, Deserialize)]
struct SavedOrder {
    order: Vec<WorkspaceOrder>,
    tab_id_changes: BTreeMap<String, String>,
    #[serde(default)]
    pane_id_changes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Edit {
    original: Vec<String>,
    desired: Vec<String>,
}

pub(crate) fn edit(target: &Target) -> Result<(), HerdrError> {
    let executable = env::current_exe()?;
    let nord = editor_uses_nord();
    let machine = if has_saved_machines() { "Local" } else { "" };
    let launch = |nvim: PathBuf| {
        Command::new(nvim)
            .args(["-u", "NONE", "-i", "NONE", "-n"])
            .arg("-c")
            .arg(concat!("lua ", include_str!("tab_editor.lua")))
            .env("HERDR_JIYUU_BIN", &executable)
            .env("HERDR_JIYUU_SOCKET", &target.socket_path)
            .env("HERDR_JIYUU_TAB", &target.tab_id)
            .env("HERDR_JIYUU_PANE", &target.pane_id)
            .env("HERDR_JIYUU_MACHINE", machine)
            .env("HERDR_JIYUU_NORD", if nord { "1" } else { "0" })
            .exec()
    };
    let home = env::var_os("HOME").map(PathBuf::from);
    let path = env::var_os("PATH");
    let shim =
        home.as_deref()
            .zip(path.as_deref())
            .is_some_and(|(home, path)| {
                path_uses_mise(path, &home.join(".local/bin/mise"))
            });
    let launch_mise = || home.as_deref().and_then(mise_nvim).map(launch);
    let launch_from_path = || launch(PathBuf::from("nvim"));
    let error = if shim {
        // The shim does more startup work than resolving the pinned binary.
        launch_mise().unwrap_or_else(launch_from_path)
    } else {
        let error = launch_from_path();
        if error.kind() == io::ErrorKind::NotFound {
            launch_mise().unwrap_or(error)
        } else {
            error
        }
    };
    Err(HerdrError::Target(format!(
        "could not start nvim for the tab editor: {error}"
    )))
}

/// The native menus name the machine only when others are saved.
fn has_saved_machines() -> bool {
    let herdr = env::var_os("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".into());
    Command::new(herdr)
        .args(["machine", "list", "--json"])
        .output()
        .ok()
        .and_then(|output| {
            serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout).ok()
        })
        .is_some_and(|machines| !machines.is_empty())
}

fn path_uses_mise(path: &OsStr, mise: &Path) -> bool {
    let Ok(mise) = mise.canonicalize() else {
        return false;
    };
    env::split_paths(path)
        .map(|dir| dir.join("nvim"))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .and_then(|candidate| candidate.canonicalize().ok())
        .is_some_and(|candidate| candidate == mise)
}

fn mise_nvim(home: &Path) -> Option<PathBuf> {
    let result = Command::new(home.join(".local/bin/mise"))
        .arg("--cd")
        .arg(home)
        .args(["which", "nvim"])
        .env("MISE_AUTO_INSTALL", "false")
        .output()
        .ok()?;
    let nvim = PathBuf::from(std::str::from_utf8(&result.stdout).ok()?.trim());
    (result.status.success() && nvim.is_absolute()).then_some(nvim)
}

fn editor_uses_nord() -> bool {
    let Ok(content) = std::fs::read_to_string(herdr_config_path()) else {
        return false;
    };
    let Ok(config) = toml::from_str::<toml::Table>(&content) else {
        return false;
    };
    let Some(theme) = config.get("theme").and_then(toml::Value::as_table) else {
        return false;
    };
    theme.get("name").and_then(toml::Value::as_str) == Some("nord")
        && theme.get("auto_switch").and_then(toml::Value::as_bool) != Some(true)
        && !theme.contains_key("custom")
}

pub(crate) fn tab_order(target: &Target, apply: bool) -> Result<(), HerdrError> {
    let client = Client::new(target.socket_path.clone());
    if !apply {
        let snapshot = read_snapshot(&client)?;
        serde_json::to_writer(
            io::stdout().lock(),
            &editor_workspaces(snapshot),
        )?;
        return Ok(());
    }
    let edit: EditorSave = serde_json::from_reader(io::stdin().lock())?;
    let report = save(&client, &edit, &target.pane_id)?;
    serde_json::to_writer(io::stdout().lock(), &report)?;
    Ok(())
}

/// Apply an edit. An error means nothing moved. A report with an error means
/// some changes were made before a step failed.
fn save(
    client: &Client,
    edit: &EditorSave,
    opened_from: &str,
) -> Result<SaveReport, HerdrError> {
    let snapshot = read_snapshot(client)?;
    let zoomed: HashMap<_, _> = snapshot
        .layouts
        .iter()
        .filter(|layout| layout.zoomed)
        .map(|layout| (layout.tab_id.clone(), layout.focused_pane_id.clone()))
        .collect();
    if snapshot.panes.iter().any(|pane| {
        edit.closing
            .get(&pane.pane_id)
            .is_some_and(|confirmed| *confirmed != pane.chat)
    }) {
        return Err(HerdrError::SnapshotChanged(
            "A pane changed while you were asked about closing it. Nothing was moved. Save again to check it.".into(),
        ));
    }
    let current: Vec<_> = editor_workspaces(snapshot)
        .into_iter()
        .map(|workspace| EditedWorkspace {
            workspace_id: workspace.workspace_id,
            tabs: workspace
                .tabs
                .into_iter()
                .map(|tab| EditedTab {
                    tab_id: tab.tab_id,
                    pane_ids: tab
                        .panes
                        .into_iter()
                        .map(|pane| pane.pane_id)
                        .collect(),
                })
                .collect(),
        })
        .collect();
    if !same_contents(&current, &edit.original) {
        return Err(HerdrError::SnapshotChanged(
            "Tabs or panes changed since this list was loaded. Reopen the editor. Nothing was moved.".into(),
        ));
    }
    validate(&edit.original, &edit.desired)?;

    let before = all_tabs(&edit.original);
    let after = all_tabs(&edit.desired);
    let steps = plan_moves(&before, &after);

    // Tabs go first. This one request is atomic, and it fills each workspace
    // before pane moves can close a tab that was the last one there.
    let original = tab_orders(&edit.original);
    let desired = with_closing_tabs(&original, tab_orders(&edit.desired));
    let saved = if original == desired {
        None
    } else {
        Some(reorder_tabs(client, WorkspaceEdit { original, desired })?)
    };
    let mut queue = Queue {
        client,
        tab_ids: BTreeMap::new(),
        pane_ids: BTreeMap::new(),
        holders: BTreeMap::new(),
        moved: 0,
        closed: 0,
        forced: 0,
    };
    let reordered = saved.is_some();
    if let Some(saved) = saved {
        queue.tab_ids = saved.tab_id_changes;
        queue.pane_ids = saved.pane_id_changes;
    }
    let result = queue
        .unzoom(&before, &steps, &zoomed)
        .and_then(|()| steps.iter().try_for_each(|step| queue.run(step)))
        .and_then(|()| queue.close(&steps, &edit.closing, opened_from));
    let error = result.err().map(|error| {
        let count = |wanted: fn(&Step) -> bool| {
            steps.iter().filter(|step| wanted(step)).count()
        };
        let moves = count(|step| matches!(step, Step::Move { .. }));
        let closes = count(|step| matches!(step, Step::Close { .. }));
        let tabs = if reordered {
            "Tabs were reordered. "
        } else {
            ""
        };
        let mut message = format!(
            "{tabs}Moved {} of {moves} panes and closed {} of {closes}, then stopped: {error}",
            queue.moved, queue.closed
        );
        // Closing one here could close its tab, its workspace, and any linked
        // worktree workspaces, because the pane it stood in for never arrived.
        if !queue.holders.is_empty() {
            let panes: Vec<_> =
                queue.holders.values().map(String::as_str).collect();
            message += &format!(
                ". Temporary panes left open: {}. Close them when you no longer need them",
                panes.join(", ")
            );
        }
        message
    });
    Ok(SaveReport {
        reordered,
        moved: queue.moved,
        closed: queue.closed,
        forced: queue.forced,
        error,
    })
}

/// Describe panes about to close, as they are now rather than when the editor
/// loaded. Only program names are read, because arguments can hold secrets.
pub(crate) fn pane_status(
    target: &Target,
    pane_ids: &[String],
) -> Result<(), HerdrError> {
    #[derive(Serialize)]
    struct Closing {
        #[serde(flatten)]
        pane: EditorPane,
        running: Option<String>,
        chat: Chat,
    }
    let client = Client::new(target.socket_path.clone());
    let mut panes: HashMap<_, _> = read_snapshot(&client)?
        .panes
        .into_iter()
        .map(|pane| (pane.pane_id.clone(), pane))
        .collect();
    let closing = pane_ids
        .iter()
        .map(|id| {
            let pane = panes.remove(id).ok_or_else(|| {
                HerdrError::SnapshotChanged(format!(
                    "Pane {id} is already gone. Reopen the editor. Nothing was moved."
                ))
            })?;
            let chat = pane.chat.clone();
            let pane = editor_pane(pane);
            let running = pane.status.is_empty().then(|| {
                let response: ProcessResponse = client
                    .request("pane.process_info", json!({ "pane_id": id }))
                    .ok()?;
                let info = response.process_info;
                info.foreground_processes
                    .into_iter()
                    .find(|process| Some(process.pid) != info.shell_pid)
                    .map(|process| process.name)
            });
            Ok(Closing {
                pane,
                running: running.flatten(),
                chat,
            })
        })
        .collect::<Result<Vec<_>, HerdrError>>()?;
    serde_json::to_writer(io::stdout().lock(), &closing)?;
    Ok(())
}

#[derive(Deserialize)]
struct ProcessResponse {
    process_info: ProcessInfo,
}

#[derive(Deserialize)]
struct ProcessInfo {
    #[serde(default)]
    shell_pid: Option<u32>,
    #[serde(default)]
    foreground_process_group_id: Option<u32>,
    #[serde(default)]
    foreground_processes: Vec<Process>,
}

#[derive(Deserialize)]
struct Process {
    pid: u32,
    name: String,
}

fn all_tabs(workspaces: &[EditedWorkspace]) -> Vec<EditedTab> {
    workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter().cloned())
        .collect()
}

fn tab_orders(workspaces: &[EditedWorkspace]) -> Vec<WorkspaceOrder> {
    workspaces
        .iter()
        .map(|workspace| WorkspaceOrder {
            workspace_id: workspace.workspace_id.clone(),
            tab_ids: workspace
                .tabs
                .iter()
                .map(|tab| tab.tab_id.clone())
                .collect(),
        })
        .collect()
}

/// Tab order matters. The order of panes within a tab does not.
fn same_contents(a: &[EditedWorkspace], b: &[EditedWorkspace]) -> bool {
    let panes = |workspaces: &[EditedWorkspace]| -> Vec<BTreeSet<String>> {
        all_tabs(workspaces)
            .into_iter()
            .map(|tab| tab.pane_ids.into_iter().collect())
            .collect()
    };
    tab_orders(a) == tab_orders(b) && panes(a) == panes(b)
}

/// Put tabs whose rows were deleted back where they were. Herdr reorders whole
/// lists, and these tabs close later, with their last pane.
fn with_closing_tabs(
    original: &[WorkspaceOrder],
    mut desired: Vec<WorkspaceOrder>,
) -> Vec<WorkspaceOrder> {
    let kept: HashSet<String> = desired
        .iter()
        .flat_map(|workspace| workspace.tab_ids.iter().cloned())
        .collect();
    for (before, after) in original.iter().zip(&mut desired) {
        for (index, tab) in before.tab_ids.iter().enumerate() {
            if !kept.contains(tab) {
                let index = index.min(after.tab_ids.len());
                after.tab_ids.insert(index, tab.clone());
            }
        }
    }
    desired
}

/// A pane missing from the edit is one to close. Anything else that does not
/// match the original is a mistake.
fn validate(
    original: &[EditedWorkspace],
    desired: &[EditedWorkspace],
) -> Result<(), HerdrError> {
    let same_workspaces = original.len() == desired.len()
        && original
            .iter()
            .zip(desired)
            .all(|(a, b)| a.workspace_id == b.workspace_id);
    let before = all_tabs(original);
    let after = all_tabs(desired);
    let known_once = |known: Vec<&String>, used: Vec<&String>| {
        let known: HashSet<_> = known.into_iter().collect();
        let mut seen = HashSet::new();
        used.into_iter()
            .all(|id| known.contains(id) && seen.insert(id))
    };
    let tab_ids = |tabs: &'_ [EditedTab]| -> Vec<String> {
        tabs.iter().map(|tab| tab.tab_id.clone()).collect()
    };
    let pane_ids = |tabs: &'_ [EditedTab]| -> Vec<String> {
        tabs.iter().flat_map(|tab| tab.pane_ids.clone()).collect()
    };
    if !same_workspaces
        || !known_once(
            tab_ids(&before).iter().collect(),
            tab_ids(&after).iter().collect(),
        )
        || !known_once(
            pane_ids(&before).iter().collect(),
            pane_ids(&after).iter().collect(),
        )
    {
        return Err(HerdrError::Target(
            "Keep every workspace in order, and use each tab and pane at most once."
                .into(),
        ));
    }
    if desired.iter().any(|workspace| {
        workspace.tabs.iter().all(|tab| tab.pane_ids.is_empty())
    }) {
        return Err(HerdrError::Target(
            "Keep at least one pane in each workspace.".into(),
        ));
    }
    Ok(())
}

/// Queue the pane moves. Herdr closes a tab when its last pane leaves, so a
/// tab that still expects a pane must never run out. Each pane moves once.
///
/// Panes missing from `after` close last, so a failed move closes nothing. The
/// pane the editor was opened from is the very last, as the editor may be in it.
fn plan_moves(before: &[EditedTab], after: &[EditedTab]) -> Vec<Step> {
    let target: HashMap<&str, &str> = after
        .iter()
        .flat_map(|tab| {
            tab.pane_ids
                .iter()
                .map(|pane| (pane.as_str(), tab.tab_id.as_str()))
        })
        .collect();
    let stays_open: HashSet<&str> = after
        .iter()
        .filter(|tab| !tab.pane_ids.is_empty())
        .map(|tab| tab.tab_id.as_str())
        .collect();
    let mut count: HashMap<&str, usize> = before
        .iter()
        .map(|tab| (tab.tab_id.as_str(), tab.pane_ids.len()))
        .collect();
    let mut pending: Vec<(&str, &str, &str)> = before
        .iter()
        .flat_map(|tab| {
            tab.pane_ids
                .iter()
                .map(|pane| (pane.as_str(), tab.tab_id.as_str()))
        })
        .filter_map(|(pane, from)| {
            let to = *target.get(pane)?;
            (from != to).then_some((pane, from, to))
        })
        .collect();
    let mut held = HashSet::new();
    let mut steps = vec![];
    while !pending.is_empty() {
        let index = pending
            .iter()
            .position(|(_, from, _)| {
                count[from] > 1 || !stays_open.contains(from)
            })
            .unwrap_or_else(|| {
                // Every tab left is down to one pane and waiting for another.
                let (pane, from, _) = pending[0];
                steps.push(Step::Hold {
                    tab: from.into(),
                    near: pane.into(),
                });
                held.insert(from);
                *count.get_mut(from).unwrap() += 1;
                0
            });
        let (pane, from, to) = pending.remove(index);
        steps.push(Step::Move {
            pane: pane.into(),
            to: to.into(),
        });
        *count.get_mut(from).unwrap() -= 1;
        *count.get_mut(to).unwrap() += 1;
        if held.remove(to) {
            steps.push(Step::Release { tab: to.into() });
            *count.get_mut(to).unwrap() -= 1;
        }
    }
    steps.extend(
        before
            .iter()
            .flat_map(|tab| &tab.pane_ids)
            .filter(|pane| !target.contains_key(pane.as_str()))
            .map(|pane| Step::Close { pane: pane.clone() }),
    );
    steps
}

struct Queue<'a> {
    client: &'a Client,
    /// IDs that changed when a tab crossed workspaces.
    tab_ids: BTreeMap<String, String>,
    pane_ids: BTreeMap<String, String>,
    /// Temporary panes, by the tab they hold open.
    holders: BTreeMap<String, String>,
    moved: usize,
    closed: usize,
    forced: usize,
}

impl Queue<'_> {
    fn tab(&self, id: &str) -> String {
        self.tab_ids.get(id).map_or(id, String::as_str).to_owned()
    }

    fn pane(&self, id: &str) -> String {
        self.pane_ids.get(id).map_or(id, String::as_str).to_owned()
    }

    /// Herdr leaves panes where they are when either tab is zoomed.
    fn unzoom(
        &self,
        before: &[EditedTab],
        steps: &[Step],
        zoomed: &HashMap<String, String>,
    ) -> Result<(), HerdrError> {
        let mut tabs = HashSet::new();
        for step in steps {
            if let Step::Move { pane, to } = step {
                tabs.insert(to.as_str());
                tabs.extend(
                    before
                        .iter()
                        .filter(|tab| tab.pane_ids.contains(pane))
                        .map(|tab| tab.tab_id.as_str()),
                );
            }
        }
        for (tab, pane) in zoomed {
            if tabs.contains(tab.as_str()) {
                self.client.request::<serde_json::Value>(
                    "pane.zoom",
                    json!({"pane_id": self.pane(pane), "mode": "off"}),
                )?;
            }
        }
        Ok(())
    }

    fn run(&mut self, step: &Step) -> Result<(), HerdrError> {
        match step {
            Step::Hold { tab, near } => {
                let response: SplitResponse = self
                    .client
                    .request(
                        "pane.split",
                        json!({
                            "target_pane_id": self.pane(near),
                            "direction": "down",
                            "focus": false,
                        }),
                    )
                    .map_err(|error| {
                        HerdrError::Protocol(format!(
                            "{error}. A temporary pane may have been left open beside pane {}",
                            self.pane(near)
                        ))
                    })?;
                self.holders.insert(tab.clone(), response.pane.pane_id);
            }
            Step::Move { pane, to } => {
                let response: MoveResponse = self.client.request(
                    "pane.move",
                    json!({
                        "pane_id": self.pane(pane),
                        "destination": {
                            "type": "tab",
                            "tab_id": self.tab(to),
                            "split": "right",
                        },
                        "focus": false,
                    }),
                )?;
                if !response.move_result.changed {
                    return Err(HerdrError::SnapshotChanged(format!(
                        "Herdr did not move pane {pane} ({})",
                        response.move_result.reason.unwrap_or_default()
                    )));
                }
                self.moved += 1;
            }
            Step::Release { tab } => {
                self.client.request::<serde_json::Value>(
                    "pane.close",
                    json!({ "pane_id": self.holders[tab] }),
                )?;
                self.holders.remove(tab);
            }
            // Method `close` runs these together, after every other step.
            Step::Close { .. } => {}
        }
        Ok(())
    }

    /// Close the deleted panes at the same time. The pane the editor was
    /// opened from goes last, because the editor can end with it.
    fn close(
        &mut self,
        steps: &[Step],
        confirmed: &HashMap<String, Chat>,
        opened_from: &str,
    ) -> Result<(), HerdrError> {
        let (last, first): (Vec<_>, Vec<_>) = steps
            .iter()
            .filter_map(|step| match step {
                Step::Close { pane } => Some(pane),
                _ => None,
            })
            .partition(|pane| pane.as_str() == opened_from);
        let mut failure = None;
        for group in [first, last] {
            let client = self.client;
            let results: Vec<_> = thread::scope(|scope| {
                let closing: Vec<_> = group
                    .into_iter()
                    .map(|pane| {
                        let id = self.pane(pane);
                        let chat = confirmed.get(pane).filter(|chat| {
                            matches!(
                                chat.agent.as_deref(),
                                Some("codex" | "claude")
                            )
                        });
                        scope.spawn(move || close_pane(client, &id, chat))
                    })
                    .collect();
                closing
                    .into_iter()
                    .map(|thread| {
                        thread.join().expect("closing a pane panicked")
                    })
                    .collect()
            });
            for result in results {
                match result {
                    Ok(forced) => {
                        self.closed += 1;
                        self.forced += usize::from(forced);
                    }
                    Err(error) => failure = failure.or(Some(error)),
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

/// Close one pane. Returns whether it held a chat that did not exit by itself.
fn close_pane(
    client: &Client,
    pane: &str,
    chat: Option<&Chat>,
) -> Result<bool, HerdrError> {
    let forced = chat.is_some_and(|chat| !exit_chat(client, pane, chat));
    match client
        .request::<serde_json::Value>("pane.close", json!({ "pane_id": pane }))
    {
        Err(error) if is_gone(&error) => Ok(false),
        result => result.map(|_| forced),
    }
}

fn is_gone(error: &HerdrError) -> bool {
    matches!(error, HerdrError::Api { code, .. } if code == "pane_not_found")
}

/// Ask a Codex or Claude chat to exit. Returns whether it did in time.
fn exit_chat(client: &Client, pane: &str, chat: &Chat) -> bool {
    let foreground = || {
        client
            .request("pane.process_info", json!({ "pane_id": pane }))
            .map(|response: ProcessResponse| {
                response.process_info.foreground_process_group_id
            })
    };
    let running = match foreground() {
        Ok(Some(group)) => move || match foreground() {
            // Herdr omits the group when it cannot read it.
            Ok(now) => now.is_none_or(|now| now == group),
            Err(error) => !is_gone(&error),
        },
        Ok(None) => return false,
        Err(error) => return is_gone(&error),
    };
    let limit = match ask_to_exit(client, pane, chat, &running) {
        Ok(true) => EXIT_WAIT,
        // It may still be on its way out.
        Ok(false) | Err(_) => QUIT_WAIT,
    };
    wait_until(limit, || !running())
}

/// Returns false, or an error, as soon as it is no longer safe to type.
fn ask_to_exit(
    client: &Client,
    pane: &str,
    chat: &Chat,
    running: &impl Fn() -> bool,
) -> Result<bool, HerdrError> {
    // Read before each input, so a chat that replaced this one gets none.
    let status = || {
        let AgentResponse { agent } =
            client.request("agent.get", json!({ "target": pane }))?;
        if agent.chat != *chat {
            return Err(HerdrError::SnapshotChanged(format!(
                "Pane {pane} holds another chat"
            )));
        }
        Ok(agent.agent_status)
    };
    let mut ready = false;
    for _ in 0..3 {
        // A Claude question closes only on a second press. After one, Herdr
        // reports the chat as done while Enter would still answer the question.
        // An idle chat gets a press too. It clears a draft that `/exit` would
        // otherwise be added to and sent with.
        let keys: &[&str] = if status()? == "blocked" {
            &["ctrl+c", "ctrl+c"]
        } else {
            &["ctrl+c"]
        };
        client.request::<serde_json::Value>(
            "agent.send_keys",
            json!({ "target": pane, "keys": keys }),
        )?;
        thread::sleep(POLL);
        ready = wait_until(INTERRUPT_WAIT, || {
            !running() || status().is_ok_and(|now| is_ready(&now))
        });
        if ready {
            break;
        }
    }
    // Ctrl+C alone quits an idle Codex, a moment later.
    if !ready || wait_until(QUIT_WAIT, || !running()) {
        return Ok(ready);
    }
    if !is_ready(&status()?) {
        return Ok(false);
    }
    client.request::<serde_json::Value>(
        "agent.prompt",
        json!({ "target": pane, "text": "/exit" }),
    )?;
    Ok(true)
}

fn is_ready(status: &str) -> bool {
    matches!(status, "idle" | "done")
}

const POLL: Duration = Duration::from_millis(200);
const INTERRUPT_WAIT: Duration = Duration::from_secs(1);
const QUIT_WAIT: Duration = Duration::from_millis(600);
const EXIT_WAIT: Duration = Duration::from_secs(5);

fn wait_until(limit: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
}

#[derive(Deserialize)]
struct AgentResponse {
    agent: AgentState,
}

#[derive(Deserialize)]
struct AgentState {
    #[serde(flatten)]
    chat: Chat,
    agent_status: String,
}

/// What identifies a chat within its pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Chat {
    #[serde(default)]
    terminal_id: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    /// Codex has none until its first message.
    #[serde(default)]
    agent_session: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct SplitResponse {
    pane: CreatedPane,
}

#[derive(Deserialize)]
struct CreatedPane {
    pane_id: String,
}

#[derive(Deserialize)]
struct MoveResponse {
    move_result: MoveResult,
}

#[derive(Deserialize)]
struct MoveResult {
    changed: bool,
    #[serde(default)]
    reason: Option<String>,
}

fn reorder_tabs(
    client: &Client,
    edit: WorkspaceEdit,
) -> Result<SavedOrder, HerdrError> {
    match client.request("tab.reorder", serde_json::to_value(&edit)?) {
        Err(HerdrError::Api { code, message })
            if code == "invalid_request"
                && message.contains("unknown variant `tab.reorder`") =>
        {
            apply_legacy_order(client, edit)
        }
        result => result,
    }
}

fn read_snapshot(client: &Client) -> Result<Snapshot, HerdrError> {
    let response: SnapshotResponse =
        client.request("session.snapshot", json!({}))?;
    Ok(response.snapshot)
}

fn editor_workspaces(snapshot: Snapshot) -> Vec<EditorWorkspace> {
    let mut counts = HashMap::new();
    for agent in snapshot.agents {
        *counts.entry(agent.tab_id).or_insert(0) += 1;
    }
    let mut panes: HashMap<_, Vec<_>> = HashMap::new();
    for pane in snapshot.panes {
        panes
            .entry(pane.tab_id.clone())
            .or_default()
            .push(editor_pane(pane));
    }
    let mut tabs_by_workspace: HashMap<_, Vec<_>> = HashMap::new();
    for mut tab in snapshot.tabs {
        tab.agent_count = counts.remove(&tab.tab_id).unwrap_or_default();
        tab.panes = panes.remove(&tab.tab_id).unwrap_or_default();
        if tab.agent_count > 0 {
            tab.status_icon =
                crate::app::agent_status_style(&tab.agent_status).0.into();
        }
        tabs_by_workspace
            .entry(tab.workspace_id.clone())
            .or_default()
            .push(tab);
    }
    snapshot
        .workspaces
        .into_iter()
        .map(|workspace| EditorWorkspace {
            tabs: tabs_by_workspace
                .remove(&workspace.workspace_id)
                .unwrap_or_default(),
            workspace_id: workspace.workspace_id,
            label: workspace.label,
        })
        .collect()
}

fn editor_pane(pane: SnapshotPane) -> EditorPane {
    let text = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
    let agent = text(pane.display_agent).or(text(pane.chat.agent));
    let cwd =
        text(pane.foreground_cwd)
            .or(text(pane.cwd))
            .map(|cwd| {
                match env::var("HOME").ok().and_then(|home| {
                    Path::new(&cwd)
                        .strip_prefix(home)
                        .ok()
                        .map(|rest| Path::new("~").join(rest))
                }) {
                    Some(short) => {
                        short.to_string_lossy().trim_end_matches('/').into()
                    }
                    None => cwd,
                }
            });
    let named = text(pane.label).or(text(pane.title));
    let terminal_title = text(pane.terminal_title_stripped);
    // A shell's own title is usually user@host:path, so its path reads better.
    let title = if agent.is_some() {
        named.or(terminal_title).or(cwd)
    } else {
        named.or(cwd).or(terminal_title)
    };
    let status_icon = if agent.is_some() {
        crate::app::agent_status_style(&pane.agent_status).0
    } else {
        ""
    };
    EditorPane {
        title: title.unwrap_or_else(|| pane.pane_id.clone()),
        kind: agent.unwrap_or_else(|| "shell".into()),
        status: if status_icon.is_empty() {
            String::new()
        } else {
            pane.agent_status
        },
        status_icon: status_icon.into(),
        pane_id: pane.pane_id,
    }
}

fn apply_legacy_order(
    client: &Client,
    edit: WorkspaceEdit,
) -> Result<SavedOrder, HerdrError> {
    let current: Vec<_> = editor_workspaces(read_snapshot(client)?)
        .into_iter()
        .map(|workspace| WorkspaceOrder {
            workspace_id: workspace.workspace_id,
            tab_ids: workspace.tabs.into_iter().map(|tab| tab.tab_id).collect(),
        })
        .collect();
    if current != edit.original {
        return Err(HerdrError::SnapshotChanged(
            "Workspace tabs changed. Reopen the editor to get the current order.".into(),
        ));
    }
    if current.len() != edit.desired.len()
        || !current.iter().zip(&edit.desired).all(|(before, after)| {
            before.workspace_id == after.workspace_id
                && before.tab_ids.len() == after.tab_ids.len()
                && before.tab_ids.iter().collect::<HashSet<_>>()
                    == after.tab_ids.iter().collect()
        })
    {
        return Err(HerdrError::Target(
            "Moving tabs between workspaces requires a Herdr server with tab.reorder. No tabs were moved.".into(),
        ));
    }
    for (before, after) in current.into_iter().zip(&edit.desired) {
        if before == *after {
            continue;
        }
        let original = before.tab_ids;
        let edit = Edit {
            original: original.clone(),
            desired: after.tab_ids.clone(),
        };
        apply_order(original, edit, |tab_id, index| {
            let response: TabList = client.request(
                "tab.move",
                json!({"tab_id": tab_id, "insert_index": index}),
            )?;
            Ok(response.tabs.into_iter().map(|tab| tab.tab_id).collect())
        })?;
    }
    Ok(SavedOrder {
        order: edit.desired,
        tab_id_changes: BTreeMap::new(),
        pane_id_changes: BTreeMap::new(),
    })
}

fn apply_order(
    mut current: Vec<String>,
    edit: Edit,
    mut move_tab: impl FnMut(&str, usize) -> Result<Vec<String>, HerdrError>,
) -> Result<(), HerdrError> {
    if current != edit.original {
        return Err(HerdrError::SnapshotChanged(
            "The workspace's tabs changed. Reopen the editor to get the current order.".into(),
        ));
    }
    let original: HashSet<_> = edit.original.iter().collect();
    let desired: HashSet<_> = edit.desired.iter().collect();
    if desired != original || edit.desired.len() != current.len() {
        return Err(HerdrError::Target(
            "Keep each original tab row exactly once.".into(),
        ));
    }

    for (index, id) in edit.desired.iter().enumerate() {
        if &current[index] == id {
            continue;
        }
        // Earlier positions already match, so this move always goes left.
        let from = current.iter().position(|tab| tab == id).unwrap();
        let tab = current.remove(from);
        current.insert(index, tab);
        let actual = move_tab(id, index).map_err(|error| {
            HerdrError::SnapshotChanged(format!(
                "Could not finish reordering: {error}. Reopen the editor to check the current order."
            ))
        })?;
        if actual != current {
            return Err(HerdrError::SnapshotChanged(
                "The tabs changed during the save. Reopen the editor to check the current order."
                    .into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::scripted_server;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn detects_mise_shims_in_path_order() {
        let root = tempfile::tempdir().unwrap();
        let direct = root.path().join("direct");
        let shims = root.path().join("shims");
        let links = root.path().join("links");
        for dir in [&direct, &shims, &links] {
            fs::create_dir(dir).unwrap();
        }
        let mise = root.path().join("mise");
        let direct_nvim = direct.join("nvim");
        for file in [&mise, &direct_nvim] {
            fs::write(file, "").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        symlink(&mise, shims.join("nvim")).unwrap();
        symlink(shims.join("nvim"), links.join("nvim")).unwrap();

        assert!(path_uses_mise(
            &env::join_paths([&links, &direct]).unwrap(),
            &mise
        ));
        assert!(!path_uses_mise(
            &env::join_paths([&direct, &links]).unwrap(),
            &mise
        ));
    }

    #[test]
    fn invalid_or_stale_edits_do_not_move_tabs() {
        let original = ids(&["a", "b", "c"]);
        for (current, desired) in [
            (&["a", "b", "c"][..], &["a", "a", "c"][..]),
            (&["a", "b", "c"][..], &["a", "b"][..]),
            (&["a", "b", "c"][..], &["a", "b", "x"][..]),
            (&["b", "a", "c"][..], &["c", "a", "b"][..]),
        ] {
            let edit = Edit {
                original: original.clone(),
                desired: ids(desired),
            };
            assert!(apply_order(ids(current), edit, |_, _| {
                panic!("invalid edits must never move a tab")
            })
            .is_err());
        }
    }

    #[test]
    fn applies_rows_in_the_requested_order() {
        let original = ids(&["a", "b", "c", "d"]);
        let edit = Edit {
            original: original.clone(),
            desired: ids(&["c", "d", "a", "b"]),
        };
        let mut moves = vec![];
        apply_order(original, edit, |id, index| {
            moves.push((id.to_owned(), index));
            let order = if id == "c" {
                ids(&["c", "a", "b", "d"])
            } else {
                ids(&["c", "d", "a", "b"])
            };
            Ok(order)
        })
        .unwrap();
        assert_eq!(moves, [("c".into(), 0), ("d".into(), 1)]);
    }

    #[test]
    fn stops_when_a_move_returns_an_unexpected_order() {
        let original = ids(&["a", "b", "c", "d"]);
        let edit = Edit {
            original: original.clone(),
            desired: ids(&["c", "d", "a", "b"]),
        };
        let mut moves = 0;
        let result = apply_order(original, edit, |_, _| {
            moves += 1;
            Ok(ids(&["c", "a", "b", "d", "e"]))
        });
        assert!(result.is_err());
        assert_eq!(moves, 1);
    }

    fn tabs(contents: &[&[u8]]) -> Vec<EditedTab> {
        contents
            .iter()
            .enumerate()
            .map(|(tab, panes)| EditedTab {
                tab_id: format!("t{tab}"),
                pane_ids: panes.iter().map(|pane| format!("p{pane}")).collect(),
            })
            .collect()
    }

    /// Run a queue the way Herdr would: an emptied tab closes for good.
    fn simulate(before: &[EditedTab], steps: &[Step]) -> Vec<EditedTab> {
        let mut open = before.to_vec();
        for step in steps {
            match step {
                Step::Hold { tab, near } => {
                    let tab =
                        open.iter_mut().find(|t| t.tab_id == *tab).unwrap();
                    assert!(tab.pane_ids.contains(near));
                    tab.pane_ids.push("holder".into());
                }
                Step::Move { pane, to } => {
                    let from = open
                        .iter()
                        .position(|t| t.pane_ids.contains(pane))
                        .unwrap();
                    open[from].pane_ids.retain(|p| p != pane);
                    open.iter_mut()
                        .find(|t| t.tab_id == *to)
                        .expect("the target tab closed too early")
                        .pane_ids
                        .push(pane.clone());
                }
                Step::Release { tab } => {
                    let tab =
                        open.iter_mut().find(|t| t.tab_id == *tab).unwrap();
                    tab.pane_ids.retain(|p| p != "holder");
                }
                Step::Close { pane } => {
                    for tab in &mut open {
                        tab.pane_ids.retain(|p| p != pane);
                    }
                }
            }
            open.retain(|tab| !tab.pane_ids.is_empty());
        }
        for tab in &mut open {
            tab.pane_ids.sort();
        }
        open
    }

    #[test]
    fn every_arrangement_of_small_tabs_is_reached() {
        for before in [
            tabs(&[&[0], &[1], &[2], &[3]]),
            tabs(&[&[0, 1], &[2], &[3, 4]]),
            tabs(&[&[0, 1, 2], &[3], &[4]]),
        ] {
            let panes: usize = before.iter().map(|t| t.pane_ids.len()).sum();
            // Each pane goes to one of the tabs, or closes.
            let choices = before.len() + 1;
            for arrangement in 0..choices.pow(panes as u32) {
                let mut after = before.clone();
                after.iter_mut().for_each(|tab| tab.pane_ids.clear());
                let mut rest = arrangement;
                let mut closing = 0;
                for pane in 0..panes {
                    match after.get_mut(rest % choices) {
                        Some(tab) => tab.pane_ids.push(format!("p{pane}")),
                        None => closing += 1,
                    }
                    rest /= choices;
                }
                let steps = plan_moves(&before, &after);
                let kept: Vec<_> =
                    after.iter().flat_map(|tab| &tab.pane_ids).collect();
                let changed = before
                    .iter()
                    .zip(&after)
                    .flat_map(|(a, b)| {
                        a.pane_ids.iter().filter(|pane| {
                            kept.contains(pane) && !b.pane_ids.contains(pane)
                        })
                    })
                    .count();
                let moves = steps
                    .iter()
                    .filter(|step| matches!(step, Step::Move { .. }))
                    .count();
                assert_eq!(moves, changed, "each pane moves once");
                let (first, last) = steps.split_at(steps.len() - closing);
                assert!(!first.iter().any(|s| matches!(s, Step::Close { .. })));
                assert!(last.iter().all(|s| matches!(s, Step::Close { .. })));
                let result = simulate(&before, &steps);
                after.retain(|tab| !tab.pane_ids.is_empty());
                assert_eq!(result, after);
            }
        }
    }

    #[test]
    fn only_a_trade_needs_a_temporary_pane() {
        let holds = |before: &[&[u8]], after: &[&[u8]]| {
            plan_moves(&tabs(before), &tabs(after))
                .iter()
                .filter(|step| matches!(step, Step::Hold { .. }))
                .count()
        };
        assert_eq!(holds(&[&[0], &[1]], &[&[1], &[0]]), 1);
        assert_eq!(holds(&[&[0], &[1], &[2]], &[&[2], &[0], &[1]]), 1);
        assert_eq!(holds(&[&[0, 1], &[2]], &[&[0], &[1, 2]]), 0);
        assert_eq!(holds(&[&[0], &[1]], &[&[], &[0, 1]]), 0);
    }

    #[test]
    fn refuses_unknown_panes_and_empty_workspaces() {
        let workspaces = |contents: &[&[&[u8]]]| -> Vec<EditedWorkspace> {
            let mut next = 0;
            contents
                .iter()
                .enumerate()
                .map(|(index, panes)| {
                    let mut tabs = tabs(panes);
                    for tab in &mut tabs {
                        tab.tab_id = format!("t{next}");
                        next += 1;
                    }
                    EditedWorkspace {
                        workspace_id: format!("w{index}"),
                        tabs,
                    }
                })
                .collect()
        };
        let original = workspaces(&[&[&[0], &[1]], &[&[2]]]);
        assert!(
            validate(&original, &workspaces(&[&[&[], &[0, 1]], &[&[2]]]))
                .is_ok()
        );
        assert!(
            validate(&original, &workspaces(&[&[&[0], &[]], &[&[2]]])).is_ok()
        );
        for bad in [
            workspaces(&[&[&[0], &[0]], &[&[2]]]),
            workspaces(&[&[&[0], &[9]], &[&[2]]]),
            workspaces(&[&[&[0], &[1]]]),
        ] {
            assert!(validate(&original, &bad).is_err());
        }
        assert!(
            validate(&original, &workspaces(&[&[&[0], &[1, 2]], &[&[]]]))
                .is_err()
        );
        assert!(!same_contents(
            &original,
            &workspaces(&[&[&[1], &[0]], &[&[2]]])
        ));
    }

    #[test]
    fn closing_tabs_keep_their_place_until_they_close() {
        let order = |tabs: &[&str]| WorkspaceOrder {
            workspace_id: "w".into(),
            tab_ids: ids(tabs),
        };
        let original = [order(&["a", "b", "c", "d"])];
        for (edited, sent) in [
            (&["a", "c", "d"][..], &["a", "b", "c", "d"][..]),
            (&["d"][..], &["a", "b", "c", "d"][..]),
            (&["c", "a", "d"][..], &["c", "b", "a", "d"][..]),
        ] {
            assert_eq!(
                with_closing_tabs(&original, vec![order(edited)]),
                [order(sent)]
            );
        }
    }

    /// Trade the only panes of two workspaces and close pane `c`, while Herdr
    /// answers the second move with `moved`.
    fn trade(moved: bool) -> (SaveReport, Vec<String>) {
        let tabs = [("w1", "t1", "a"), ("w2", "t2", "b"), ("w2", "t3", "c")];
        let snapshot = json!({"snapshot": {
            "workspaces": [
                {"workspace_id": "w1", "label": ""},
                {"workspace_id": "w2", "label": ""},
            ],
            "tabs": tabs.map(|(workspace, tab, _)| json!({
                "tab_id": tab, "workspace_id": workspace, "label": "",
                "focused": false, "pane_count": 1, "agent_status": "unknown",
            })),
            "panes": tabs.map(|(workspace, tab, pane)| json!({
                "pane_id": pane, "tab_id": tab, "workspace_id": workspace,
            })),
            "agents": [], "layouts": [],
        }});
        let edit = serde_json::from_value(json!({
            "original": [
                {"workspace_id": "w1", "tabs": [{"tab_id": "t1", "pane_ids": ["a"]}]},
                {"workspace_id": "w2", "tabs": [
                    {"tab_id": "t2", "pane_ids": ["b"]},
                    {"tab_id": "t3", "pane_ids": ["c"]},
                ]},
            ],
            "desired": [
                {"workspace_id": "w1", "tabs": [{"tab_id": "t1", "pane_ids": ["b"]}]},
                {"workspace_id": "w2", "tabs": [{"tab_id": "t2", "pane_ids": ["a"]}]},
            ],
        }))
        .unwrap();
        let (_directory, target, requests) = scripted_server(
            vec![
                snapshot,
                json!({"pane": {"pane_id": "temporary"}}),
                json!({"move_result": {"changed": true}}),
                json!({"move_result": {"changed": moved}}),
                json!({}),
                json!({}),
            ],
            "a",
        );
        let report = save(&Client::new(target.socket_path), &edit, "a").unwrap();
        let closed = std::iter::from_fn(|| {
            requests.recv_timeout(Duration::from_millis(100)).ok()
        })
        .filter(|request| request["method"] == "pane.close")
        .map(|request| request["params"]["pane_id"].as_str().unwrap().into())
        .collect();
        (report, closed)
    }

    /// Pane IDs with the input or close each one got.
    type Log = Arc<Mutex<Vec<(String, String)>>>;

    /// A Herdr that answers by method, since panes close in parallel. Each
    /// pane's ID says how it behaves. Logs the input and closes for each pane.
    fn fake_herdr(
        snapshot: serde_json::Value,
    ) -> (tempfile::TempDir, Client, Log) {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let sent = log.clone();
        thread::spawn(move || {
            let mut polls = 0;
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let request: serde_json::Value =
                    serde_json::from_str(&line).unwrap();
                let params = &request["params"];
                let pane = params["target"]
                    .as_str()
                    .or(params["pane_id"].as_str())
                    .unwrap_or_default();
                let mut sent = sent.lock().unwrap();
                let mut log = |text: &str| {
                    sent.push((pane.to_owned(), text.to_owned()));
                    sent.iter().filter(|(id, _)| id == pane).count()
                };
                let error = |code: &str| json!({"error": {"code": code}});
                let result = |value| json!({ "result": value });
                let response = match request["method"].as_str().unwrap() {
                    "session.snapshot" => {
                        result(json!({ "snapshot": snapshot }))
                    }
                    "pane.move" => {
                        result(json!({"move_result": {"changed": true}}))
                    }
                    "agent.send_keys" => {
                        for key in params["keys"].as_array().unwrap() {
                            log(key.as_str().unwrap());
                        }
                        result(json!({}))
                    }
                    "agent.prompt" => {
                        log(params["text"].as_str().unwrap());
                        if pane == "refused" {
                            error("agent_blocked")
                        } else {
                            result(json!({}))
                        }
                    }
                    "agent.get" if pane == "unreadable" => error("broken"),
                    "agent.get" => {
                        polls += 1;
                        let presses =
                            sent.iter().filter(|(id, _)| id == pane).count();
                        let status = match (pane, presses) {
                            ("blocked", _) | ("question", 0) => "blocked",
                            ("working", 0 | 1) => "working",
                            ("resumed", 1..) if polls > 2 => "working",
                            _ => "idle",
                        };
                        let session = match (pane, presses) {
                            ("replaced", 1..) => "other",
                            _ => "original",
                        };
                        result(json!({"agent": {
                            "terminal_id": pane, "agent": "codex",
                            "agent_session": session, "agent_status": status,
                        }}))
                    }
                    "pane.process_info" => {
                        let input = |text| {
                            sent.iter().any(|(id, sent)| {
                                id == pane && sent.as_str() == text
                            })
                        };
                        let exited = input("/exit")
                            && !matches!(pane, "stuck" | "refused")
                            || input("ctrl+c") && pane == "quits";
                        if pane == "gone" {
                            error("pane_not_found")
                        } else {
                            result(json!({"process_info": {
                                "foreground_process_group_id":
                                    if exited { 1 } else { 2 },
                            }}))
                        }
                    }
                    "pane.close" => {
                        log("close");
                        match pane {
                            "gone" => error("pane_not_found"),
                            "fails" => error("broken"),
                            _ => result(json!({})),
                        }
                    }
                    method => panic!("unexpected {method}"),
                };
                writeln!(stream, "{response}").unwrap();
            }
        });
        (directory, Client::new(socket), log)
    }

    #[test]
    fn chats_exit_first_and_every_failure_ends_in_a_plain_close() {
        thread::scope(|scope| {
            for (pane, forced, sent) in [
                ("idle", false, "ctrl+c /exit close"),
                ("working", false, "ctrl+c ctrl+c /exit close"),
                ("question", false, "ctrl+c ctrl+c /exit close"),
                ("quits", false, "ctrl+c close"),
                ("gone", false, "close"),
                (
                    "blocked",
                    true,
                    "ctrl+c ctrl+c ctrl+c ctrl+c ctrl+c ctrl+c close",
                ),
                ("refused", true, "ctrl+c /exit close"),
                ("resumed", true, "ctrl+c close"),
                ("stuck", true, "ctrl+c /exit close"),
                ("unreadable", true, "close"),
            ] {
                scope.spawn(move || {
                    let (_directory, client, log) = fake_herdr(json!({}));
                    let chat = Chat {
                        terminal_id: Some(pane.into()),
                        agent: Some("codex".into()),
                        agent_session: Some(json!("original")),
                    };
                    let was_forced =
                        close_pane(&client, pane, Some(&chat)).unwrap();
                    let was_sent: Vec<_> = log
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(_, text)| text.clone())
                        .collect();
                    assert_eq!(was_sent.join(" "), sent, "{pane}");
                    assert_eq!(was_forced, forced, "{pane}");
                });
            }
        });
    }

    #[test]
    fn a_save_types_only_into_deleted_chats_and_attempts_every_close() {
        let panes = [
            ("kept", "codex"),
            ("other", "codex"),
            ("idle", "claude"),
            ("replaced", "codex"),
            ("shell", ""),
            ("grok", "grok"),
            ("fails", ""),
            ("working", "codex"),
            ("opener", ""),
        ];
        let snapshot = json!({
            "workspaces": [{"workspace_id": "w1", "label": ""}],
            "tabs": panes.map(|(pane, _)| json!({
                "tab_id": pane, "workspace_id": "w1", "label": "",
                "focused": false, "pane_count": 1, "agent_status": "idle",
            })),
            "panes": panes.map(|(pane, agent)| json!({
                "pane_id": pane, "tab_id": pane, "workspace_id": "w1",
                "terminal_id": pane, "agent": agent,
                "agent_session": "original",
            })),
            "agents": [], "layouts": [],
        });
        // The fake reports Codex for every pane, so `idle` is a replaced agent.
        let (_directory, client, log) = fake_herdr(snapshot);
        let edit = serde_json::from_value(json!({
            "original": [{"workspace_id": "w1", "tabs": panes.map(|(pane, _)| {
                json!({"tab_id": pane, "pane_ids": [pane]})
            })}],
            "desired": [{"workspace_id": "w1", "tabs": [
                {"tab_id": "other", "pane_ids": ["other", "kept"]},
            ]}],
        }))
        .unwrap();
        let mut edit: EditorSave = edit;
        let mut confirmed = Chat {
            terminal_id: Some("replaced".into()),
            agent: Some("codex".into()),
            agent_session: Some(json!("before the question")),
        };
        edit.closing.insert("replaced".into(), confirmed.clone());
        edit.closing.insert(
            "idle".into(),
            Chat {
                terminal_id: Some("idle".into()),
                agent: Some("claude".into()),
                agent_session: Some(json!("original")),
            },
        );
        assert!(save(&client, &edit, "opener").is_err());
        assert!(log.lock().unwrap().is_empty());

        confirmed.agent_session = Some(json!("original"));
        edit.closing.insert("replaced".into(), confirmed);
        let report = save(&client, &edit, "opener").unwrap();
        let log = log.lock().unwrap();
        let sent = |pane: &str| -> Vec<&str> {
            log.iter()
                .filter(|(id, _)| id == pane)
                .map(|(_, text)| text.as_str())
                .collect()
        };
        assert_eq!(sent("kept"), [""; 0]);
        assert_eq!(sent("other"), [""; 0]);
        assert_eq!(sent("idle"), ["close"]);
        assert_eq!(sent("replaced"), ["ctrl+c", "close"]);
        // `working` was never confirmed, so it gets a plain close.
        for pane in ["shell", "grok", "fails", "working", "opener"] {
            assert_eq!(sent(pane), ["close"], "{pane}");
        }
        assert_eq!(log.last().unwrap().0, "opener");
        assert_eq!((report.moved, report.closed, report.forced), (1, 6, 2));
        assert!(report.error.unwrap().contains("closed 6 of 7"));
    }

    #[test]
    fn a_failed_trade_closes_nothing_and_names_its_temporary_pane() {
        let (report, closed) = trade(false);
        assert!(closed.is_empty(), "{closed:?}");
        assert_eq!((report.moved, report.closed), (1, 0));
        let error = report.error.unwrap();
        assert!(error.contains("left open: temporary"), "{error}");
    }

    #[test]
    fn a_finished_trade_closes_its_temporary_pane_then_the_chosen_one() {
        let (report, closed) = trade(true);
        assert_eq!(closed, ["temporary", "c"]);
        assert_eq!((report.moved, report.closed), (2, 1));
        assert!(report.error.is_none());
    }
}
