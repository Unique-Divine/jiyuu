//! What the project tools need from a request beyond the read tools: the
//! project lease, a writable store and replies in either output format.

use super::*;
use crate::store_api;

/// Recovery statuses from server/store.rs.
const RECOVERY_BUSY: c_int = 1;
const RECOVERY_NO_TRY_LEASE: c_int = 2;

impl<'a> Arguments<'a> {
    pub(crate) fn members(&self) -> impl Iterator<Item = (&str, &'a RawValue)> {
        self.0.iter().map(|(key, value)| (key.as_str(), *value))
    }
}

/// The exclusive right to change one project. An index of the project waits
/// until the lease drops, so drop every writer first.
pub(crate) struct Lease<'a> {
    server: *mut c_void,
    project: &'a CStr,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        // SAFETY: The request outlives the lease, which is released once.
        unsafe {
            cbm_mcp_project_mutation_end(self.server, c_str(self.project));
        }
    }
}

impl<'a> Request<'a> {
    /// Wait for the lease. `None` when the request was cancelled first or the
    /// daemon refused it.
    pub(crate) fn lease<'p>(&self, project: &'p CStr) -> Option<Lease<'p>> {
        self.leased(project, cbm_mcp_project_mutation_begin)
    }

    /// The lease, if no one holds it.
    pub(crate) fn try_lease<'p>(&self, project: &'p CStr) -> Option<Lease<'p>> {
        self.leased(project, cbm_mcp_project_mutation_try_begin)
    }

    fn leased<'p>(
        &self,
        project: &'p CStr,
        begin: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
    ) -> Option<Lease<'p>> {
        // SAFETY: The dispatcher owns the server for this request.
        let granted = unsafe { begin(self.server, c_str(project)) };
        // Build no lease for a refusal: its drop would release another's.
        granted.then(|| Lease {
            server: self.server,
            project,
        })
    }

    /// The lease for a request that is not cancelled, or its error reply.
    pub(crate) fn active_lease<'p>(
        &self,
        project: &'p CStr,
    ) -> Result<Lease<'p>, Reply> {
        let lease = self.lease(project).ok_or_else(lease_refused)?;
        if self.cancelled() {
            return Err(Reply::error(
                c"project operation cancelled for this request",
            ));
        }
        Ok(lease)
    }

    fn cached(&self, handle: *mut c_void) -> Option<Store<'a>> {
        ptr::NonNull::new(handle).map(|handle| Store {
            handle,
            owned: false,
            server: PhantomData,
        })
    }

    /// The project argument, or the reply that lists the projects.
    pub(crate) fn required_project(&self) -> Result<CString, Reply> {
        self.project().ok_or_else(|| self.no_store(None))
    }

    fn no_store(&self, project: Option<&CStr>) -> Reply {
        // SAFETY: C accepts a NULL project and returns an owned string.
        let detail = Owned(unsafe {
            cbm_mcp_build_no_store_error_checked(
                self.server,
                project.map_or(ptr::null(), c_str),
            )
        });
        // SAFETY: C copies the detail, and accepts NULL.
        Reply(unsafe { cbm_mcp_text_result(detail.0, true) })
    }

    /// As `store`, without the check that the database has the project's row.
    pub(crate) fn unverified_store(
        &self,
        project: &CStr,
    ) -> Result<Store<'a>, Reply> {
        self.find_store(project)
            .ok_or_else(|| self.no_store(Some(project)))
    }

    /// `unverified_store` without a reply.
    pub(crate) fn find_store(&self, project: &CStr) -> Option<Store<'a>> {
        // SAFETY: As in `store`.
        let handle =
            unsafe { cbm_mcp_resolve_store(self.server, c_str(project)) };
        self.cached(handle)
    }

    /// The store of a tool that may set a corrupt database aside. `leased`
    /// says that the caller holds the project lease. Without it, the call does
    /// not wait for one.
    pub(crate) fn recovered_store(
        &self,
        project: &CStr,
        leased: bool,
    ) -> Result<Store<'a>, Reply> {
        self.recover(project, leased)
            .map_err(|status| match status {
                RECOVERY_BUSY => {
                    Reply::error(c"project is busy; retry after indexing")
                }
                RECOVERY_NO_TRY_LEASE => Reply::error(
                    c"project recovery requires a nonblocking mutation guard",
                ),
                _ => self.no_store(Some(project)),
            })
    }

    /// `recovered_store` without a reply: a status says why there is no store.
    pub(crate) fn recover(
        &self,
        project: &CStr,
        leased: bool,
    ) -> Result<Store<'a>, c_int> {
        let mut status = 0;
        // SAFETY: The request borrows this server until its dispatch completes.
        let server =
            unsafe { self.server.cast::<crate::mcp_server::Server>().as_ref() }
                .ok_or(status)?;
        let handle = server
            .resolve(Some(project), leased, !leased, &mut status, true)
            .ok_or(status)?;
        self.cached(handle).ok_or(status)
    }

    /// Close the cached reader and open its database for writing: publication
    /// replaces a database without a WAL, and writing switches it back to WAL.
    /// An in-memory store is its own writer.
    pub(crate) fn writer(&self, reader: Store<'a>) -> Option<Store<'a>> {
        self.reopen(reader, store_api::open_path)
    }

    /// A store that can write the decision record, which has a file of its
    /// own. The index stays read-only, because WAL mode would stop the next
    /// update while another program reads the index.
    pub(crate) fn record_writer(&self, reader: Store<'a>) -> Option<Store<'a>> {
        self.reopen(reader, store_api::open_path_query)
    }

    fn reopen(
        &self,
        reader: Store<'a>,
        open: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    ) -> Option<Store<'a>> {
        // SAFETY: The reader is live, and the path dies with it, so copy it.
        let path = unsafe { optional(store_api::db_path(reader.as_ptr())) }
            .map(CStr::to_owned);
        let Some(path) = path else {
            return Some(reader);
        };
        drop(reader);
        self.forget_cached_store();
        // SAFETY: C reads the path and returns a handle this guard owns.
        let handle = unsafe { open(c_str(&path)) };
        ptr::NonNull::new(handle).map(|handle| Store {
            handle,
            owned: true,
            server: PhantomData,
        })
    }

    /// Close the store that the server caches. The next resolve reopens it.
    pub(crate) fn forget_cached_store(&self) {
        // SAFETY: The dispatcher owns the server, and callers hold no store.
        unsafe { cbm_mcp_invalidate_cached_store(self.server) };
    }

    /// A JSON body in the format that the arguments ask for.
    pub(crate) fn formatted(&self, body: &impl Serialize) -> Reply {
        let Some(json) = to_json(body) else {
            return Reply::error(c"out of memory");
        };
        // SAFETY: C reads both strings and returns an owned result.
        Reply(unsafe {
            cbm_mcp_result_from_json(c_str(self.arguments), c_str(&json))
        })
    }
}

impl Store<'_> {
    pub(crate) fn has_file(&self) -> bool {
        // SAFETY: The store is live.
        !unsafe { store_api::db_path(self.as_ptr()) }.is_null()
    }
}

pub(crate) fn lease_refused() -> Reply {
    Reply::error(c"project operation cancelled or blocked by an active index")
}

/// Read a file through C, which maps long Windows paths. Returns whether the
/// chunks are the whole file.
///
/// The read ends where the file does, and a device has no end. Check that the
/// path is an indexed file inside the project first.
pub(crate) fn read_file(path: &CStr, mut chunk: impl FnMut(&[u8])) -> bool {
    // SAFETY: Both strings are terminated.
    let file = unsafe { cbm_fopen(c_str(path), c"rb".as_ptr()) };
    if file.is_null() {
        return false;
    }
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        // SAFETY: The buffer is writable for its length, and the file is open.
        let read = unsafe {
            libc::fread(buffer.as_mut_ptr().cast(), 1, buffer.len(), file)
        };
        if read == 0 {
            break;
        }
        chunk(&buffer[..read]);
    }
    // SAFETY: This function owns the open file and closes it once.
    unsafe {
        let valid = libc::ferror(file) == 0;
        libc::fclose(file) == 0 && valid
    }
}

/// The text of a regular file, up to the size it has when it is opened. `None`
/// when that is zero, as it is for devices and files in `/proc`.
///
/// Like C, this keeps what it read before an error.
pub(crate) fn read_regular_text(path: &CStr) -> Option<Vec<u8>> {
    // SAFETY: Both strings are terminated. This function owns the open file and
    // closes it once.
    unsafe {
        let file = cbm_fopen(c_str(path), c"r".as_ptr());
        if file.is_null() {
            return None;
        }
        let text = regular_size(file).and_then(|size| {
            let mut text = Vec::<u8>::new();
            text.try_reserve_exact(size).ok()?;
            let read = libc::fread(text.as_mut_ptr().cast(), 1, size, file);
            text.set_len(read);
            Some(text)
        });
        libc::fclose(file);
        text
    }
}

/// The size of an open regular file that is not empty.
///
/// # Safety
/// The file must be open.
unsafe fn regular_size(file: *mut libc::FILE) -> Option<usize> {
    // SAFETY: Zero is a valid record, which fstat fills for the open file.
    let info = unsafe {
        let mut info: libc::stat = std::mem::zeroed();
        if libc::fstat(libc::fileno(file), &raw mut info) != 0 {
            return None;
        }
        info
    };
    // The width of both values differs by platform.
    let kind = i64::from(info.st_mode) & i64::from(libc::S_IFMT);
    if kind != i64::from(libc::S_IFREG) {
        return None;
    }
    usize::try_from(info.st_size).ok().filter(|&size| size > 0)
}

/// Log a line with two pairs of a key and a value.
pub(crate) fn warn(message: &CStr, fields: [(&CStr, &CStr); 2]) {
    const WARN: c_int = 2;
    let [(key, value), (next_key, next_value)] = fields;
    // SAFETY: Every argument is a terminated string, and NULL ends the list.
    unsafe {
        cbm_log(
            WARN,
            c_str(message),
            c_str(key),
            c_str(value),
            c_str(next_key),
            c_str(next_value),
            ptr::null::<c_char>(),
        );
    }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE;
    fn cbm_mcp_project_mutation_begin(
        server: *mut c_void,
        project: *const c_char,
    ) -> bool;
    fn cbm_mcp_project_mutation_try_begin(
        server: *mut c_void,
        project: *const c_char,
    ) -> bool;
    fn cbm_mcp_project_mutation_end(server: *mut c_void, project: *const c_char);
    fn cbm_mcp_resolve_store(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_void;
    fn cbm_mcp_build_no_store_error_checked(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_invalidate_cached_store(server: *mut c_void);
    fn cbm_mcp_result_from_json(
        arguments: *const c_char,
        json: *const c_char,
    ) -> *mut c_char;
}
