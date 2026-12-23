//! The C functions that search_code calls, with owners for what they return.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::ptr;

use rusqlite::Connection;
use rusqlite::ffi::sqlite3;

use crate::ffi_output::{self, c_str, written};
use crate::file_outline::request::TreeBuffer;

/// A string allocated by C and released with `free`.
pub(super) struct Owned(ptr::NonNull<c_char>);

impl Owned {
    /// # Safety
    /// `text` is NULL or an owned, terminated string.
    unsafe fn new(text: *mut c_char) -> Option<Self> {
        ptr::NonNull::new(text).map(Self)
    }
}

impl std::ops::Deref for Owned {
    type Target = CStr;

    fn deref(&self) -> &CStr {
        // SAFETY: This guard owns a terminated string.
        unsafe { CStr::from_ptr(self.0.as_ptr()) }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: C passed ownership of this block.
        unsafe { cbm_result_free(self.0.as_ptr().cast()) };
    }
}

/// The indexed project that a `project` argument selects.
pub(super) fn project(selector: &CStr) -> Option<Owned> {
    // SAFETY: Each call takes ownership of the previous owned string or NULL.
    unsafe {
        Owned::new(cbm_mcp_resolve_project_tail(cbm_mcp_normalize_project_arg(
            cbm_mcp_heap_strdup(c_str(selector)),
        )))
    }
}

pub(super) fn project_root(
    server: *mut c_void,
    project: &CStr,
) -> Option<Owned> {
    // SAFETY: The request owns the server, and C returns an owned string.
    unsafe { Owned::new(cbm_mcp_get_project_root(server, c_str(project))) }
}

/// The error text that lists the indexed projects.
pub(super) fn project_list_error(
    server: *mut c_void,
    message: &CStr,
) -> Option<Owned> {
    // SAFETY: The request owns the server, and C returns an owned string.
    unsafe {
        Owned::new(cbm_mcp_build_project_list_error(server, c_str(message)))
    }
}

/// The server's store. Unlike `Request::store`, a project that is not fully
/// indexed is accepted: its root is then searched as a directory.
pub(super) fn store(server: *mut c_void, project: &CStr) -> *mut c_void {
    // SAFETY: The request owns the server, which keeps the store it returns.
    unsafe { cbm_mcp_resolve_store(server, c_str(project)) }
}

/// The connection of a store. The store keeps it open.
pub(super) fn graph(store: *mut c_void) -> Option<Connection> {
    if store.is_null() {
        return None;
    }
    // SAFETY: The server keeps the store and its connection for the request.
    // The result does not close the connection.
    unsafe {
        let connection = cbm_store_get_db(store);
        (!connection.is_null())
            .then(|| Connection::from_handle(connection).ok())
            .flatten()
    }
}

pub(super) fn cancelled(server: *mut c_void) -> bool {
    // SAFETY: C accepts NULL and reads an atomic flag on a live server.
    unsafe { cbm_mcp_read_request_cancelled(server) }
}

pub(super) fn now_ms() -> u64 {
    // SAFETY: The clock takes no arguments.
    unsafe { cbm_now_ms() }
}

pub(super) fn log_slow(elapsed_ms: u64) {
    const WARN: c_int = 2;
    let elapsed = i64::from(elapsed_ms as c_int);
    // SAFETY: C copies the terminated literals.
    unsafe {
        cbm_log_int(
            WARN,
            c"search.slow".as_ptr(),
            c"elapsed_ms".as_ptr(),
            elapsed,
        );
    }
}

pub(super) fn log_backend(event: &CStr) {
    const DEBUG: c_int = 0;
    // SAFETY: The variadic call ends its string pairs with NULL.
    unsafe {
        cbm_log(
            DEBUG,
            event.as_ptr(),
            c"backend".as_ptr(),
            c"rust".as_ptr(),
            ptr::null::<c_char>(),
        );
    }
}

pub(super) fn json_tree(json: &CStr) -> Option<Owned> {
    // SAFETY: C reads the terminated JSON and returns an owned string.
    unsafe { Owned::new(cbm_json_to_tree(c_str(json))) }
}

pub(super) fn tree_table<const N: usize>(
    name: &CStr,
    columns: [&CStr; N],
    rows: Vec<[CString; N]>,
    strings: [bool; N],
    prefixes: [bool; N],
) -> Option<CString> {
    let columns = columns.map(c_str);
    let cells: Vec<_> = rows.iter().flatten().map(|cell| c_str(cell)).collect();
    let mut tree = TreeBuffer::default();
    // SAFETY: C borrows the initialized arrays and terminated strings for the
    // call, and the tree owns the text until it is dropped.
    unsafe {
        written(columns.as_ptr(), N);
        written(cells.as_ptr(), cells.len());
        written(strings.as_ptr(), N);
        written(prefixes.as_ptr(), N);
        let tree = ffi_output::lend_mut(&mut tree);
        let (columns, width) = (columns.as_ptr(), N as c_int);
        if rows.is_empty() {
            cbm_tree_table_header(tree, c_str(name), 0, columns, width);
        } else {
            cbm_tree_table_rows_profiled(
                tree,
                c_str(name),
                rows.len() as c_int,
                columns,
                width,
                cells.as_ptr(),
                strings.as_ptr(),
                prefixes.as_ptr(),
            );
        }
        (!tree.is_null() && !(*tree).oom && !(*tree).data.is_null())
            .then(|| CStr::from_ptr((*tree).data).to_owned())
    }
}

/// A POSIX extended regular expression of the platform's engine.
pub(super) struct Regex(Box<RegexStorage>);

/// `cbm_regex_t`: 256 bytes that hold the platform's `regex_t`.
#[repr(C, align(16))]
struct RegexStorage([u8; 256]);

#[repr(C)]
struct RegexMatch {
    start: c_int,
    end: c_int,
}

impl Regex {
    /// CBM_REG_ETOOBIG: the pattern was refused before it was compiled.
    pub(super) const TOO_BIG: c_int = 100;
    const EXTENDED: c_int = 1;
    const NO_POSITIONS: c_int = 4;

    /// A pattern that only answers `is_match`.
    pub(super) fn new(pattern: &CStr) -> Result<Self, c_int> {
        Self::compile(pattern, Self::EXTENDED | Self::NO_POSITIONS)
    }

    pub(super) fn with_positions(pattern: &CStr) -> Result<Self, c_int> {
        Self::compile(pattern, Self::EXTENDED)
    }

    fn compile(pattern: &CStr, flags: c_int) -> Result<Self, c_int> {
        let mut storage = Box::new(RegexStorage([0; 256]));
        // SAFETY: C initializes the storage when it returns zero. The box keeps
        // its address until the regex is freed.
        match unsafe { cbm_regcomp(&mut *storage, c_str(pattern), flags) } {
            0 => Ok(Self(storage)),
            // Not a value of this type, so nothing is freed.
            status => Err(status),
        }
    }

    pub(super) fn is_match(&self, text: &CStr) -> bool {
        // SAFETY: The regex is compiled and the text is terminated.
        unsafe { cbm_regexec(&*self.0, c_str(text), 0, ptr::null_mut(), 0) == 0 }
    }

    /// The byte range of the first match.
    pub(super) fn find(&self, text: &CStr) -> Option<(usize, usize)> {
        let mut found = RegexMatch { start: -1, end: -1 };
        // SAFETY: C writes at most one match.
        let status =
            unsafe { cbm_regexec(&*self.0, c_str(text), 1, &mut found, 0) };
        let range = (
            usize::try_from(found.start).ok()?,
            usize::try_from(found.end).ok()?,
        );
        (status == 0 && range.0 <= range.1).then_some(range)
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: A value of this type holds a compiled regex.
        unsafe { cbm_regfree(&mut *self.0) };
    }
}

/// `root_containment_t`: the canonical root, and a verdict for each path. Keep
/// in sync with mcp_private.h.
#[repr(C)]
struct ContainmentState {
    canonical: [c_char; 4096],
    resolved: bool,
    verdicts: *mut c_void,
}

/// Decides whether a path stays inside the project root after its links are
/// resolved.
pub(super) struct Containment(Box<ContainmentState>);

impl Containment {
    pub(super) fn new(root: &CStr) -> Self {
        let mut state = Box::new(ContainmentState {
            canonical: [0; 4096],
            resolved: false,
            verdicts: ptr::null_mut(),
        });
        // SAFETY: C initializes the state, whose address the box keeps.
        unsafe {
            cbm_mcp_root_containment_init(
                ffi_output::lend_mut(&mut *state),
                c_str(root),
            );
        }
        Self(state)
    }

    pub(super) fn contains(&mut self, path: &CStr) -> bool {
        // SAFETY: C copies the path into the live state.
        unsafe { cbm_mcp_root_containment_check(&mut *self.0, c_str(path)) }
    }
}

impl Drop for Containment {
    fn drop(&mut self) {
        // SAFETY: C initialized this state in `new`.
        unsafe { cbm_mcp_root_containment_free(&mut *self.0) };
    }
}

/// `<root>/<file>`
pub(super) fn join(root: &CStr, file: &CStr) -> CString {
    let path = [root.to_bytes(), b"/", file.to_bytes()].concat();
    CString::new(path).expect("C strings hold no NUL")
}

/// Reads the source lines that a reply quotes. The checks of a root outlive one
/// rendering, because a reply is rendered until it fits its budget.
pub(super) struct Sources<'a> {
    root: &'a CStr,
    containment: RefCell<Option<Containment>>,
}

impl<'a> Sources<'a> {
    pub(super) fn new(root: &'a CStr) -> Self {
        Self {
            root,
            containment: RefCell::default(),
        }
    }

    /// Lines `start` to `end` of a file inside the root.
    pub(super) fn read(
        &self,
        file: &CStr,
        start: c_int,
        end: c_int,
    ) -> Option<Owned> {
        let path = join(self.root, file);
        if !self.contains(&path) {
            return None;
        }
        // SAFETY: C reads terminated strings and returns owned ones.
        unsafe {
            let source =
                Owned::new(cbm_mcp_read_file_lines(c_str(&path), start, end))?;
            Owned::new(cbm_mcp_sanitize_utf8_lossy(source.0.as_ptr()))
        }
    }

    pub(super) fn contains_file(&self, file: &CStr) -> bool {
        self.contains(&join(self.root, file))
    }

    fn contains(&self, path: &CStr) -> bool {
        self.containment
            .borrow_mut()
            .get_or_insert_with(|| Containment::new(self.root))
            .contains(path)
    }
}

/// A C stream. Files are opened by C, which accepts UTF-8 paths on Windows.
pub(super) struct Stream(ptr::NonNull<libc::FILE>);

impl Stream {
    pub(super) fn open(path: &CStr) -> Option<Self> {
        // SAFETY: Both strings are terminated.
        ptr::NonNull::new(unsafe { cbm_fopen(c_str(path), c"rb".as_ptr()) })
            .map(Self)
    }

    #[cfg(feature = "native-engine-test-seams")]
    pub(super) fn create(path: &CStr) -> Option<Self> {
        // SAFETY: Both strings are terminated.
        ptr::NonNull::new(unsafe { cbm_fopen(c_str(path), c"wb".as_ptr()) })
            .map(Self)
    }

    #[cfg(feature = "native-engine-test-seams")]
    pub(super) fn as_ptr(&self) -> *mut libc::FILE {
        self.0.as_ptr()
    }

    /// Write to a descriptor, which the stream then owns.
    fn from_descriptor(descriptor: c_int) -> Option<Self> {
        // SAFETY: The caller passes ownership of an open descriptor.
        unsafe {
            let stream = libc::fdopen(descriptor, c"wb".as_ptr());
            if stream.is_null() {
                libc::close(descriptor);
            }
            ptr::NonNull::new(stream).map(Self)
        }
    }

    /// # Safety
    /// `stream` is open for as long as the result is used. C closes it.
    pub(super) unsafe fn borrowed(
        stream: *mut libc::FILE,
    ) -> Option<ManuallyDrop<Self>> {
        ptr::NonNull::new(stream).map(|stream| ManuallyDrop::new(Self(stream)))
    }

    /// Whether everything written has reached the file.
    pub(super) fn close(self) -> bool {
        let stream = ManuallyDrop::new(self);
        // SAFETY: This call takes over the ownership of the stream.
        unsafe { libc::fclose(stream.0.as_ptr()) == 0 }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: This value owns the open stream.
        unsafe { libc::fclose(self.0.as_ptr()) };
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: C writes at most the length of the buffer.
        let (count, failed) = unsafe {
            let stream = self.0.as_ptr();
            let count =
                libc::fread(buffer.as_mut_ptr().cast(), 1, buffer.len(), stream);
            (count, count < buffer.len() && libc::ferror(stream) != 0)
        };
        if failed {
            return Err(io::Error::other("the stream failed"));
        }
        Ok(count)
    }
}

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        ffi_output::bytes(bytes);
        // SAFETY: C reads the slice.
        let count = unsafe {
            libc::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), self.0.as_ptr())
        };
        if count < bytes.len() {
            return Err(io::Error::other("the stream failed"));
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The directory of one scan, which only this user can read. Its name and the
/// names of its files cannot be guessed, and each file is created exclusively,
/// so another user cannot redirect a write with a link. The directory and its
/// files are removed on drop.
pub(super) struct Scratch {
    directory: CString,
    files: Vec<CString>,
}

/// The `errno` that a C function left.
fn errno() -> c_int {
    #[cfg(windows)]
    // SAFETY: The C runtime returns the address of the thread's value.
    return unsafe { *_errno() };
    #[cfg(not(windows))]
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

const MAX_SCRATCH_PATH: usize = 512;

/// `<parent>/<name>-XXXXXX`, terminated.
fn template(parent: &CStr, name: &str) -> Vec<u8> {
    let mut path = parent.to_bytes().to_vec();
    path.extend_from_slice(format!("/{name}-XXXXXX\0").as_bytes());
    path.resize(path.len().max(MAX_SCRATCH_PATH), 0);
    path
}

fn created(path: &[u8]) -> CString {
    CStr::from_bytes_until_nul(path)
        .expect("C terminates the path")
        .to_owned()
}

impl Scratch {
    pub(super) fn new(parent: &CStr) -> Result<Self, c_int> {
        let mut path = template(parent, "cbm-search");
        // The C handler refused a longer path, with this error in its reply.
        if path.len() > MAX_SCRATCH_PATH {
            return Err(libc::ENOENT);
        }
        ffi_output::bytes(&path);
        // SAFETY: C replaces the suffix of the terminated template.
        if unsafe { cbm_mkdtemp(path.as_mut_ptr().cast()) }.is_null() {
            return Err(errno());
        }
        Ok(Self {
            directory: created(&path),
            files: Vec::new(),
        })
    }

    pub(super) fn file(
        &mut self,
        name: &str,
    ) -> Result<(CString, Stream), c_int> {
        let mut path = template(&self.directory, name);
        ffi_output::bytes(&path);
        // SAFETY: C replaces the suffix of the terminated template.
        let descriptor = unsafe { cbm_mkstemp(path.as_mut_ptr().cast()) };
        if descriptor < 0 {
            return Err(errno());
        }
        let path = created(&path);
        self.files.push(path.clone());
        let stream = Stream::from_descriptor(descriptor).ok_or_else(errno)?;
        Ok((path, stream))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for file in &self.files {
            remove_file(file);
        }
        // SAFETY: The path is terminated.
        unsafe { cbm_rmdir(c_str(&self.directory)) };
    }
}

pub(super) fn remove_file(path: &CStr) {
    // SAFETY: The path is terminated.
    unsafe { cbm_unlink(c_str(path)) };
}

pub(super) fn error_text(error: c_int) -> CString {
    // SAFETY: The C runtime returns a terminated string, which is copied before
    // the next call.
    unsafe { CStr::from_ptr(libc::strerror(error)) }.to_owned()
}

/// `cbm_path_info_t`
#[repr(C)]
#[derive(Default)]
struct PathInfo {
    is_regular: bool,
    is_directory: bool,
    is_symlink: bool,
    size: i64,
    mtime_ns: i64,
}

/// Whether `path` itself, not the target of a link, is a regular file.
pub(super) fn is_regular_file(path: &CStr) -> bool {
    let mut info = PathInfo::default();
    // SAFETY: C fills the live output when it returns zero.
    unsafe { cbm_path_info_utf8(c_str(path), &mut info) == 0 && info.is_regular }
}

/// The paths of a project that a scan reads, or `None` without an index.
pub(super) fn indexed_files(
    store: *mut c_void,
    project: &CStr,
) -> Option<Vec<CString>> {
    let (mut rows, mut count) = (ptr::null_mut(), 0);
    // SAFETY: C accepts a NULL store. It returns an owned array of owned
    // strings, also when the array is empty.
    let files: Vec<CString> = unsafe {
        let status =
            cbm_store_list_files(store, c_str(project), &mut rows, &mut count);
        let files = (0..count as usize)
            .filter_map(|index| Owned::new(*rows.add(index)))
            .map(|file| CStr::to_owned(&file))
            .collect();
        cbm_result_free(rows.cast());
        if status != 0 {
            return None;
        }
        files
    };
    (!files.is_empty()).then_some(files)
}

/// Use `/` in a Windows path. Other systems keep the path.
pub(super) fn normalize_separators(path: &mut [u8]) {
    if cfg!(windows) {
        debug_assert!(path.contains(&0));
        // SAFETY: The caller's buffer is terminated, and C keeps its length.
        unsafe { cbm_normalize_path_sep(path.as_mut_ptr().cast()) };
    }
}

pub(super) fn find_byte(text: &[u8], byte: u8) -> Option<usize> {
    // SAFETY: C reads the slice and returns NULL or a pointer into it.
    let found =
        unsafe { memchr(text.as_ptr().cast(), c_int::from(byte), text.len()) };
    (!found.is_null()).then(|| found.addr() - text.as_ptr().addr())
}

/// The first occurrence of `needle`, with the C library's search where it has
/// one.
pub(super) fn find(text: &[u8], needle: &[u8]) -> Option<usize> {
    #[cfg(not(windows))]
    {
        // SAFETY: C reads both slices and returns NULL or a pointer into text.
        let found = unsafe {
            libc::memmem(
                text.as_ptr().cast(),
                text.len(),
                needle.as_ptr().cast(),
                needle.len(),
            )
        };
        (!found.is_null()).then(|| found.addr() - text.as_ptr().addr())
    }
    #[cfg(windows)]
    {
        let Some(&first) = needle.first() else {
            return Some(0);
        };
        let mut from = 0;
        while let Some(at) = find_byte(&text[from..], first) {
            from += at;
            if text[from..].starts_with(needle) {
                return Some(from);
            }
            from += 1;
        }
        None
    }
}

/// Limits that tests set on the server. Zero and NULL mean the default. Keep in
/// sync with `cbm_mcp_search_overrides_t`.
#[repr(C)]
pub(super) struct Overrides {
    pub(super) output_limit: usize,
    pub(super) timeout_ms: u64,
    scan_command: *const c_char,
    scratch_parent: *const c_char,
    pub(super) timeout_set: bool,
}

impl Overrides {
    pub(super) fn read(server: *mut c_void) -> Self {
        let mut overrides = Self {
            output_limit: 0,
            timeout_ms: 0,
            scan_command: ptr::null(),
            scratch_parent: ptr::null(),
            timeout_set: false,
        };
        // SAFETY: C fills the live output from the request's server.
        unsafe { cbm_mcp_read_search_overrides(server, &mut overrides) };
        overrides
    }

    pub(super) fn scan_command(&self) -> Option<&CStr> {
        // SAFETY: The server keeps the string for the request.
        unsafe { crate::request::optional(self.scan_command) }
    }

    pub(super) fn scratch_parent(&self) -> &CStr {
        // SAFETY: C sets a string that lives for the request.
        unsafe { CStr::from_ptr(self.scratch_parent) }
    }
}

/// The path that a supervised scan writes its output to. The file is removed on
/// drop.
pub(super) struct ScanOutput([c_char; 2048]);

/// `cbm_proc_result_t`, which only C reads.
#[repr(C, align(16))]
struct ProcessResult([u8; 256]);

impl ScanOutput {
    pub(super) fn path(&self) -> &CStr {
        // SAFETY: C terminates the path in the array.
        unsafe { CStr::from_ptr(self.0.as_ptr()) }
    }
}

impl Drop for ScanOutput {
    fn drop(&mut self) {
        if !self.path().is_empty() {
            remove_file(self.path());
        }
    }
}

/// The limits of a supervised scan.
pub(super) struct ScanLimits {
    pub(super) output: usize,
    pub(super) deadline_ms: u64,
    pub(super) deadline_passed: bool,
}

/// Run a shell command under the supervised runner. The status is an
/// `mcp_scan_cause_t`.
pub(super) fn run_scan_command(
    server: *mut c_void,
    command: &CStr,
    limits: &ScanLimits,
) -> (c_int, ScanOutput) {
    let mut output = ScanOutput([0; 2048]);
    let mut result = ProcessResult([0; 256]);
    // SAFETY: C terminates the output path and fills the result.
    let status = unsafe {
        cbm_mcp_run_shell_command_cancellable_bounded(
            server,
            c_str(command),
            ffi_output::lend_mut(&mut output.0).cast(),
            limits.output,
            limits.deadline_ms,
            true,
            limits.deadline_passed,
            false,
            false,
            &mut result,
        )
    };
    (status, output)
}

/// Search every file below `root`: `find` and `sort` write `filelist`, which
/// the scanner then reads.
#[cfg(not(windows))]
pub(super) fn run_directory_scan(
    server: *mut c_void,
    root: &CStr,
    file_pattern: Option<&CStr>,
    pattern: &CStr,
    use_regex: bool,
    filelist: &CStr,
    limits: &ScanLimits,
) -> (c_int, ScanOutput) {
    let mut output = ScanOutput([0; 2048]);
    let mut result = ProcessResult([0; 256]);
    // SAFETY: C borrows the terminated strings, terminates the output path and
    // fills the result.
    let status = unsafe {
        cbm_mcp_run_search_scan_argv(
            server,
            use_regex,
            file_pattern.map_or(ptr::null(), c_str),
            c_str(pattern),
            c_str(filelist),
            c_str(root),
            ffi_output::lend_mut(&mut output.0).cast(),
            limits.output,
            limits.deadline_ms,
            limits.deadline_passed,
            &mut result,
        )
    };
    (status, output)
}

// Other modules declare some of these with their own handle types.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_result_free(block: *mut c_void);
    fn cbm_mcp_heap_strdup(text: *const c_char) -> *mut c_char;
    fn cbm_mcp_normalize_project_arg(project: *mut c_char) -> *mut c_char;
    fn cbm_mcp_resolve_project_tail(project: *mut c_char) -> *mut c_char;
    fn cbm_mcp_get_project_root(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_build_project_list_error(
        server: *mut c_void,
        reason: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_resolve_store(
        server: *mut c_void,
        project: *const c_char,
    ) -> *mut c_void;
    fn cbm_mcp_read_request_cancelled(server: *mut c_void) -> bool;
    fn cbm_mcp_read_search_overrides(
        server: *mut c_void,
        overrides: *mut Overrides,
    );
    fn cbm_mcp_root_containment_init(
        state: *mut ContainmentState,
        root: *const c_char,
    );
    fn cbm_mcp_root_containment_check(
        state: *mut ContainmentState,
        path: *const c_char,
    ) -> bool;
    fn cbm_mcp_root_containment_free(state: *mut ContainmentState);
    fn cbm_mcp_read_file_lines(
        path: *const c_char,
        start: c_int,
        end: c_int,
    ) -> *mut c_char;
    fn cbm_mcp_sanitize_utf8_lossy(text: *const c_char) -> *mut c_char;
    fn cbm_mcp_run_shell_command_cancellable_bounded(
        server: *mut c_void,
        command: *const c_char,
        output_path: *mut c_char,
        output_limit: usize,
        deadline_ms: u64,
        deadline_enabled: bool,
        deadline_latched: bool,
        exit_one_is_no_match: bool,
        git_child: bool,
        result: *mut ProcessResult,
    ) -> c_int;
    #[cfg(not(windows))]
    fn cbm_mcp_run_search_scan_argv(
        server: *mut c_void,
        use_regex: bool,
        file_pattern: *const c_char,
        pattern: *const c_char,
        filelist: *const c_char,
        root: *const c_char,
        output_path: *mut c_char,
        output_limit: usize,
        deadline_ms: u64,
        deadline_latched: bool,
        result: *mut ProcessResult,
    ) -> c_int;
    fn cbm_store_get_db(store: *mut c_void) -> *mut sqlite3;
    fn cbm_store_list_files(
        store: *mut c_void,
        project: *const c_char,
        files: *mut *mut *mut c_char,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_json_to_tree(json: *const c_char) -> *mut c_char;
    fn cbm_tree_table_header(
        tree: *mut TreeBuffer,
        key: *const c_char,
        rows: c_int,
        columns: *const *const c_char,
        column_count: c_int,
    );
    fn cbm_tree_table_rows_profiled(
        tree: *mut TreeBuffer,
        key: *const c_char,
        rows: c_int,
        columns: *const *const c_char,
        column_count: c_int,
        cells: *const *const c_char,
        string_columns: *const bool,
        prefix_columns: *const bool,
    );
    fn cbm_regcomp(
        regex: *mut RegexStorage,
        pattern: *const c_char,
        flags: c_int,
    ) -> c_int;
    fn cbm_regexec(
        regex: *const RegexStorage,
        text: *const c_char,
        count: c_int,
        matches: *mut RegexMatch,
        flags: c_int,
    ) -> c_int;
    fn cbm_regfree(regex: *mut RegexStorage);
    fn cbm_path_info_utf8(path: *const c_char, info: *mut PathInfo) -> c_int;
    fn cbm_normalize_path_sep(path: *mut c_char) -> *mut c_char;
    #[cfg_attr(not(windows), link_name = "mkdtemp")]
    fn cbm_mkdtemp(template: *mut c_char) -> *mut c_char;
    #[cfg_attr(not(windows), link_name = "mkstemp")]
    fn cbm_mkstemp(template: *mut c_char) -> c_int;
    fn cbm_unlink(path: *const c_char) -> c_int;
    fn cbm_rmdir(path: *const c_char) -> c_int;
    fn cbm_fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE;
    fn cbm_now_ms() -> u64;
    fn cbm_log(level: c_int, message: *const c_char, ...);
    fn cbm_log_int(
        level: c_int,
        message: *const c_char,
        key: *const c_char,
        value: i64,
    );
    fn memchr(text: *const c_void, byte: c_int, count: usize) -> *const c_void;
    #[cfg(windows)]
    fn _errno() -> *mut c_int;
}
