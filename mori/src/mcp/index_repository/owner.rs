//! Which project already has an index of a root.

use std::ffi::{CStr, CString};
use std::fs;

use super::native::{self, Host};
use super::{OWNERS_CAPACITY, bounded};

/// The name under which `root` is indexed. `None` means that the name from its
/// path is right: that project exists, or no other has this root.
///
/// Without this, an index without a name makes a second graph of a root that
/// was first indexed under a chosen name, and the first graph goes stale. When
/// several projects share the root, the error names them.
pub(super) fn resolve(
    host: &Host,
    root: &CStr,
) -> Result<Option<CString>, CString> {
    let Some(derived) = native::name_from_path(root) else {
        // The caller reports a path that gives no name.
        return Ok(None);
    };
    let database = native::database_path(&derived);
    if !database.is_empty() && native::file_exists(&database) {
        return Ok(None);
    }
    let mut owners = match stored_owners(root, &derived) {
        Ok(Some(owners)) => owners,
        Ok(None) => return Ok(None),
        Err(()) => {
            let message = [
                b"out of memory while resolving the project for root_path ",
                root.to_bytes(),
            ];
            return Err(bounded(message.concat(), OWNERS_CAPACITY));
        }
    };
    if owners.len() > 1 {
        let names: Vec<&[u8]> =
            owners.iter().map(|name| name.to_bytes()).collect();
        let message = [
            b"several indexed projects share root_path ",
            root.to_bytes(),
            b": ",
            &names.join(&b", "[..]),
            b". Pass name=<project> to choose which one to re-index (or delete_project the stale ones).",
        ];
        return Err(bounded(message.concat(), OWNERS_CAPACITY));
    }
    if let Some(owner) = owners.pop() {
        return Ok(Some(owner));
    }
    // A watch can have a name before its first index is on disk.
    let owner = host
        .named_owner(root)
        .map_err(|()| c"could not copy the named watch project".to_owned())?;
    Ok(owner.filter(|owner| *owner != derived))
}

/// The projects on disk with this root. `None` when `derived` is a project,
/// under whatever file name.
fn stored_owners(
    root: &CStr,
    derived: &CStr,
) -> Result<Option<Vec<CString>>, ()> {
    let directory = native::database_directory();
    let mut owners = Vec::new();
    let entries = fs::read_dir(native::os_path(&directory));
    for entry in entries.into_iter().flatten().flatten() {
        let file = entry.file_name().into_encoded_bytes();
        let Ok(file) = CString::new(file) else {
            continue;
        };
        if !native::is_project_database(&file) {
            continue;
        }
        let Some((name, path)) = native::project_record(&directory, &file)?
        else {
            continue;
        };
        if name.as_c_str() == derived {
            return Ok(None);
        }
        if path.as_c_str() == root {
            owners.push(name);
        }
    }
    Ok(Some(owners))
}
