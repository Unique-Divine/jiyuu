//! Named database selection, read batches and missing-project diagnostics.
use super::*;
use crate::compact::owned;
use crate::projects::{
    catalog::{Project, Store, full_path},
    paths::{Directory, bounded, cache, database},
};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_project(
        store: Handle,
        name: Text,
        row: *mut Project,
    ) -> i32;
    fn cbm_project_free_fields(row: *mut Project);
    fn cbm_store_check_integrity(store: Handle) -> bool;
    fn cbm_store_check_integrity_verdict(store: Handle) -> i32;
    fn cbm_store_read_batch_begin(store: Handle) -> bool;
    fn cbm_mcp_project_root_from_store(store: Handle, project: Text) -> Output;
    fn cbm_mcp_get_project_arg(args: Text) -> Output;
    fn cbm_store_adr_get(
        store: Handle,
        project: Text,
        adr: *mut [Text; 4],
    ) -> i32;
    fn cbm_store_adr_free(adr: *mut [Text; 4]);
}

fn take(store: Store) -> Handle {
    std::mem::ManuallyDrop::new(store).0
}

fn scan(
    server: Option<&Server>,
    mut visit: impl FnMut(&CStr, Store) -> bool,
) -> bool {
    let dir = cache(1024);
    let Some(files) = Directory::open(&dir) else {
        return true;
    };
    for file in files {
        // SAFETY: The directory entry is borrowed only for the synchronous hook.
        if unsafe {
            hooks::cbm_mcp_project_scan_should_stop(server, c_str(&file))
        } {
            return false;
        }
        if let Some(store) = Store::open(&full_path(&dir, &file))
            && let Some(name) = store.primary(1024)
            && !visit(&name, store)
        {
            break;
        }
    }
    true
}
fn fallback(server: Option<&Server>, project: &CStr) -> Option<Store> {
    let mut found = None;
    scan(server, |name, store| {
        if name == project {
            found = Some(store);
            false
        } else {
            true
        }
    });
    found
}

fn has_project(store: Handle, name: &CStr) -> bool {
    let mut row = Project::default();
    // SAFETY: The caller holds the store. The returned fields are released on success.
    unsafe {
        if cbm_store_get_project(store, c_str(name), &mut row) != 0 {
            return false;
        }
        cbm_project_free_fields(&mut row);
        true
    }
}

impl Server {
    fn recover(
        &self,
        path: &CStr,
        name: &CStr,
        held: bool,
        nonblocking: bool,
        status: &mut i32,
    ) -> Option<Store> {
        let project = c_str(name);
        // SAFETY: Call the registered guards in pairs with the same borrowed name.
        unsafe {
            if !held {
                let acquired = if nonblocking {
                    hooks::cbm_mcp_project_mutation_try_begin(self, project)
                } else {
                    hooks::cbm_mcp_project_mutation_begin(self, project)
                };
                if !acquired {
                    if nonblocking {
                        *status =
                            if self.hooks.try_begin.is_some() { 1 } else { 2 };
                    }
                    return None;
                }
            }
            let store = Store::open(path);
            let verdict = store
                .as_ref()
                .map_or(2, |s| cbm_store_check_integrity_verdict(s.0));
            let result = if verdict == 0 {
                store
            } else {
                drop(store);
                if verdict == 2 {
                    *status = 1;
                } else {
                    repair::quarantine(self, name, path);
                }
                None
            };
            if !held {
                hooks::cbm_mcp_project_mutation_end(self, project);
            }
            result
        }
    }
    fn resolve(
        &self,
        project: Option<&CStr>,
        held: bool,
        nonblocking: bool,
        status: &mut i32,
        recover: bool,
    ) -> Option<Handle> {
        self.corrupt.replace(None);
        let project = project?;
        self.last.set(now());
        if self.matches(project) && !self.store.get().is_null() {
            return Some(self.store.get());
        }
        self.close();
        let path = database(project, 1024);
        let mut store = if path.is_empty() {
            None
        } else {
            Store::open(&path)
        };
        if let Some(current) = store.as_ref() {
            // SAFETY: Integrity checks borrow live handles. The second check reopens a fresh connection on failure.
            unsafe {
                if !recover && !cbm_store_check_integrity(current.0) {
                    drop(store);
                    let fresh = Store::open(&path);
                    if fresh.is_some_and(|s| {
                        cbm_store_check_integrity_verdict(s.0) == 1
                    }) {
                        self.corrupt
                            .replace(Some(bounded(&[project.to_bytes()], 1024)));
                        *status = 3;
                        cbm_log(
                            2,
                            c_str(c"store.corrupt_readonly"),
                            c_str(c"project"),
                            c_str(project),
                            c_str(c"path"),
                            c_str(&path),
                            c_str(c"action"),
                            c_str(c"left in place for a write-side rebuild"),
                            null::<c_char>(),
                        );
                    } else {
                        *status = 1;
                    }
                    return None;
                }
                if !cbm_store_check_integrity(current.0) {
                    drop(store);
                    store = Some(self.recover(
                        &path,
                        project,
                        held,
                        nonblocking,
                        status,
                    )?);
                }
            }
        }
        let selected = store
            .filter(|s| has_project(s.0, project))
            .or_else(|| fallback(Some(self), project))?;
        self.project.replace(Some(project.to_owned()));
        self.store.set(take(selected));
        Some(self.store.get())
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_resolve_store_internal(
    s: &Server,
    project: Text,
    held: bool,
    nonblocking: bool,
    status: *mut i32,
    recover: bool,
) -> Handle {
    let mut code = 0;
    // SAFETY: The optional name lives through resolution and the optional status has one slot.
    unsafe {
        let result =
            s.resolve(optional(project), held, nonblocking, &mut code, recover);
        if !status.is_null() {
            crate::ffi_output::write(status, code);
        }
        result.unwrap_or(null_mut())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_resolve_store(s: &Server, project: Text) -> Handle {
    // SAFETY: The session owns the returned store and ends the batch after dispatch.
    unsafe {
        let store = cbm_mcp_resolve_store_internal(
            s,
            project,
            false,
            false,
            null_mut(),
            false,
        );
        if !store.is_null() && s.batch.get() {
            cbm_store_read_batch_begin(store);
        }
        store
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_open_project_store(
    s: Option<&Server>,
    project: Text,
) -> Handle {
    // SAFETY: The caller lends the project name and takes the selected store.
    let Some(name) = (unsafe { optional(project) }) else {
        return null_mut();
    };
    let path = database(name, 1024);
    let store = if path.is_empty() {
        None
    } else {
        Store::open(&path)
    };
    store
        .filter(|st| has_project(st.0, name))
        .or_else(|| fallback(s, name))
        .map_or(null_mut(), take)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_invalidate_cached_store(server: Option<&Server>) {
    if let Some(s) = server {
        s.close();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_get_project_root(
    s: &Server,
    project: Text,
) -> Output {
    // SAFETY: The store and name live through the metadata lookup.
    unsafe {
        cbm_mcp_project_root_from_store(
            cbm_mcp_resolve_store(s, project),
            project,
        )
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_resolve_project_arg(args: Text) -> Output {
    // SAFETY: The caller lends a terminated argument document.
    unsafe { cbm_mcp_get_project_arg(args) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_heap_strdup(s: Text) -> Output {
    // SAFETY: Copy the optional terminated input into a malloc-owned allocation.
    unsafe { optional(s) }.map_or(null_mut(), |s| owned(s.to_bytes()))
}

const NOT_FOUND: &CStr = c"project not found or not indexed";
fn list_error(server: Option<&Server>, reason: &CStr) -> Output {
    let mut names = Vec::new();
    let mut count = 0;
    let complete = scan(server, |name, _| {
        if names.len() + name.count_bytes() + 2 + usize::from(count > 0) >= 4096
        {
            return false;
        }
        if count > 0 {
            names.push(b',');
        }
        names.push(b'"');
        names.extend_from_slice(name.to_bytes());
        names.push(b'"');
        count += 1;
        true
    });
    let mut data = br#"{"error":""#.to_vec();
    data.extend_from_slice(reason.to_bytes());
    if !complete {
        data.extend_from_slice(br#""}"#);
    } else if count == 0 {
        data.extend_from_slice(br#"","hint":"No projects indexed yet. Call index_repository first."}"#);
    } else {
        data.extend_from_slice(br#"","hint":"Use list_projects and pass the name whose root_path contains your working directory (or that absolute directory) as the \"project\" argument; never a repo or folder name.","available_projects":["#);
        data.extend(names);
        data.extend_from_slice(format!("],\"count\":{count}}}").as_bytes());
    }
    data.truncate(5119);
    owned(&data)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_build_project_list_error(
    server: Option<&Server>,
    reason: Text,
) -> Output {
    // SAFETY: The reason lives through formatting.
    list_error(server, unsafe { optional(reason) }.unwrap_or(c""))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_build_no_store_error_checked(
    s: &Server,
    project: Text,
) -> Output {
    // SAFETY: Project names are borrowed for comparison.
    let Some(name) = (unsafe { optional(project) }) else {
        return owned(br#"{"error":"missing required argument: project","hint":"Pass the project as the \"project\" argument, e.g. {\"project\":\"<name from list_projects>\"}. Run list_projects to see indexed projects."}"#);
    };
    let corrupt = s.corrupt.borrow().as_deref() == Some(name);
    list_error(
        Some(s),
        if corrupt {
            c"project store is corrupt (left untouched); run index_repository to rebuild it"
        } else {
            NOT_FOUND
        },
    )
}

unsafe fn checked(
    s: &Server,
    project: Text,
    error: *mut Output,
    tool: bool,
) -> Handle {
    // SAFETY: Session and project live through the lookup. Caller supplies one error slot.
    unsafe {
        let store = cbm_mcp_resolve_store(s, project);
        let reason = if store.is_null() {
            if tool {
                cbm_mcp_build_no_store_error_checked(s, project)
            } else {
                list_error(Some(s), NOT_FOUND)
            }
        } else if optional(project).is_some_and(|p| has_project(store, p)) {
            crate::ffi_output::write(error, null_mut());
            return store;
        } else {
            list_error(None, c"project not indexed — run index_repository first")
        };
        let reason = Owned(reason);
        crate::ffi_output::write(error, cbm_mcp_text_result(reason.0, true));
        null_mut()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_resolve_read_store(
    s: &Server,
    project: Text,
    error: *mut Output,
) -> Handle {
    // SAFETY: Forward the caller's name and writable error slot.
    unsafe { checked(s, project, error, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_resolve_tool_store(
    s: &Server,
    project: Text,
    error: *mut Output,
) -> Handle {
    // SAFETY: Forward the caller's name and writable error slot.
    unsafe { checked(s, project, error, true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_project_has_adr(
    store: Handle,
    project: Text,
    root: Text,
) -> bool {
    // SAFETY: The borrowed store initializes four string fields on success.
    unsafe {
        let mut adr = [null(); 4];
        if !store.is_null()
            && !project.is_null()
            && cbm_store_adr_get(store, project, &mut adr) == 0
        {
            cbm_store_adr_free(&mut adr);
            return true;
        }
        let Some(root) = optional(root) else {
            return false;
        };
        let path =
            bounded(&[root.to_bytes(), b"/.codebase-memory/adr.md"], 4096);
        libc::stat(c_str(&path), std::mem::MaybeUninit::uninit().as_mut_ptr())
            == 0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_project_adr_presence(
    store: Handle,
    project: Text,
) -> i32 {
    let mut row = Project::default();
    // SAFETY: The returned root lives until the paired release below.
    unsafe {
        if cbm_store_get_project(store, project, &mut row) != 0 {
            return -1;
        }
        let value = if row.root_path.is_null() {
            -1
        } else {
            i32::from(cbm_mcp_project_has_adr(store, project, row.root_path))
        };
        cbm_project_free_fields(&mut row);
        value
    }
}
