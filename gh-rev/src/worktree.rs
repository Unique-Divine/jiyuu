use std::{
    ffi::OsString,
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WorktreeEvidence {
    version: u32,
    staged_patch: String,
    unstaged_patch: String,
    untracked: Vec<UntrackedFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct UntrackedFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
    mode: String,
    object_id: String,
}

impl WorktreeEvidence {
    pub(super) fn capture(worktree: &Path, head_sha: &str) -> Result<Self> {
        let staged_patch = patch_hash(worktree, &["--cached", head_sha, "--"])?;
        let unstaged_patch = patch_hash(worktree, &["--"])?;
        let output = git_bytes(
            worktree,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        )?;
        let mut paths: Vec<_> = output
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
            .collect();
        paths.sort_unstable();
        let untracked = paths
            .into_iter()
            .map(|path| untracked_file(worktree, path))
            .collect::<Result<_>>()?;
        Ok(Self {
            version: 1,
            staged_patch,
            unstaged_patch,
            untracked,
        })
    }
}

fn patch_hash(worktree: &Path, args: &[&str]) -> Result<String> {
    let mut diff = Command::new("git")
        .current_dir(worktree)
        .args([
            "diff",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--ignore-submodules=none",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--submodule=short",
        ])
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .context("failed to start Git patch capture")?;
    let result = hash(
        worktree,
        diff.stdout.take().context("missing Git patch stream")?,
    );
    if !diff.wait()?.success() {
        bail!("Git patch capture failed");
    }
    result
}

fn untracked_file(worktree: &Path, bytes: &[u8]) -> Result<UntrackedFile> {
    let path = worktree.join(path_from_git(bytes)?);
    let metadata = fs::symlink_metadata(&path).with_context(|| {
        format!("failed to inspect untracked path {}", path.display())
    })?;
    let (mode, object_id) = if metadata.is_symlink() {
        let link = fs::read_link(&path)?;
        (
            "120000",
            hash(worktree, link.as_os_str().as_encoded_bytes())?,
        )
    } else if metadata.is_file() {
        let file = File::open(&path).with_context(|| {
            format!("failed to read untracked path {}", path.display())
        })?;
        (regular_mode(&metadata), hash(worktree, file)?)
    } else {
        bail!("unsupported untracked path {}", path.display());
    };
    let (path, path_hex) = match std::str::from_utf8(bytes) {
        Ok(path) => (Some(path.to_owned()), None),
        Err(_) => (
            None,
            Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect()),
        ),
    };
    Ok(UntrackedFile {
        path,
        path_hex,
        mode: mode.to_owned(),
        object_id,
    })
}

#[cfg(unix)]
fn regular_mode(metadata: &Metadata) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o111 != 0 {
        "100755"
    } else {
        "100644"
    }
}

#[cfg(not(unix))]
fn regular_mode(_metadata: &Metadata) -> &'static str {
    "100644"
}

fn hash(worktree: &Path, mut source: impl Read) -> Result<String> {
    let mut hash = Command::new("git")
        .current_dir(worktree)
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("failed to start Git evidence hashing")?;
    let mut input = hash.stdin.take().context("missing Git hash input")?;
    let transfer = io::copy(&mut source, &mut input);
    drop(input);
    let output = hash.wait_with_output()?;
    transfer.context("failed to read snapshot evidence")?;
    if !output.status.success() {
        bail!("Git evidence hashing failed");
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

#[cfg(unix)]
fn path_from_git(bytes: &[u8]) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

#[cfg(not(unix))]
fn path_from_git(bytes: &[u8]) -> Result<PathBuf> {
    Ok(PathBuf::from(OsString::from(std::str::from_utf8(bytes)?)))
}

fn git_bytes(worktree: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(worktree)
        .args(args)
        .output()?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

pub(super) fn root(checkout: &Path) -> Result<PathBuf> {
    let output = git_bytes(checkout, &["rev-parse", "--show-toplevel"])?;
    path_from_git(output.strip_suffix(b"\n").unwrap_or(&output))
}

#[derive(Default, Serialize)]
pub(super) struct Worktree {
    pub(super) path: PathBuf,
    pub(super) head: Option<String>,
    pub(super) branch: Option<String>,
    bare: bool,
    detached: bool,
    locked: bool,
    prunable: bool,
}

pub(super) fn list(checkout: &Path) -> Result<Vec<Worktree>> {
    let output =
        git_bytes(checkout, &["worktree", "list", "--porcelain", "-z"])?;
    let mut worktrees = Vec::<Worktree>::new();
    for field in output.split(|&byte| byte == 0) {
        if let Some(path) = field.strip_prefix(b"worktree ") {
            worktrees.push(Worktree {
                path: path_from_git(path)?,
                ..Worktree::default()
            });
        } else if let Some(worktree) = worktrees.last_mut() {
            if let Some(head) = field.strip_prefix(b"HEAD ") {
                worktree.head = Some(std::str::from_utf8(head)?.to_owned());
            } else if let Some(branch) =
                field.strip_prefix(b"branch refs/heads/")
            {
                worktree.branch = Some(std::str::from_utf8(branch)?.to_owned());
            } else {
                match field.split(|&byte| byte == b' ').next() {
                    Some(b"bare") => worktree.bare = true,
                    Some(b"detached") => worktree.detached = true,
                    Some(b"locked") => worktree.locked = true,
                    Some(b"prunable") => worktree.prunable = true,
                    _ => {}
                }
            }
        }
    }
    Ok(worktrees)
}
