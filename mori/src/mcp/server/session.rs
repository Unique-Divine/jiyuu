use super::*;

#[repr(C)]
#[derive(Default)]
struct Discover {
    mode: i32,
    ignore: Text,
    max_size: i64,
    policy: Handle,
    violation: Handle,
}
#[repr(C)]
#[derive(Default)]
struct Info {
    regular: bool,
    directory: bool,
    symlink: bool,
    size: i64,
    mtime: i64,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_get_home_dir() -> Text;
    fn cbm_config_get_bool(config: Handle, key: Text, default: bool) -> bool;
    fn cbm_config_open(path: Text) -> Handle;
    fn cbm_config_close(config: Handle);
    fn cbm_path_info_utf8(path: Text, info: *mut Info) -> i32;
    fn cbm_now_ms() -> u64;
    fn cbm_discover_count_bounded(
        root: Text,
        opts: *const Discover,
        max: i32,
        deadline: u64,
        count: *mut i32,
    ) -> i32;
}

fn project(root: &CStr) -> Option<CString> {
    // SAFETY: The path is terminated and the newly allocated project belongs to us.
    Owned(unsafe { cbm_project_name_from_path(c_str(root)) }).text()
}
// The dispatch thread replaces the context between requests. Accessors
// lend its strings until the next replacement. Cancellation uses only Scope.
#[derive(Default)]
pub(super) struct Context {
    pub(super) root: CString,
    session: CString,
    pub(super) allowed: Option<CString>,
    pub(super) policy: bool,
    detected: bool,
}

impl Server {
    pub(super) fn detect(&self) {
        let mut context = self.context.borrow_mut();
        if std::mem::replace(&mut context.detected, true) {
            return;
        }
        let mut cwd = [0; 1024];
        // SAFETY: getcwd terminates on success. The home directory is borrowed for comparison.
        unsafe {
            if libc::getcwd(cwd.as_mut_ptr(), cwd.len() as _).is_null() {
                return;
            }
            let path = CStr::from_ptr(cwd.as_ptr());
            if path == c"/" || optional(cbm_get_home_dir()) == Some(path) {
                return;
            }
            context.root = path.to_owned();
            cbm_log(
                1,
                c_str(c"session.root.cwd"),
                c_str(c"path"),
                c_str(path),
                null::<c_char>(),
            );
        }
        if let Some(name) = project(&context.root) {
            let bytes = name.to_bytes();
            context.session = crate::projects::paths::bounded(&[bytes], 256);
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_server_set_session_context(
    server: Option<&Server>,
    root: Text,
    allowed: Text,
) -> bool {
    let Some(s) = server else {
        return false;
    };
    // SAFETY: Both strings are borrowed only until copied.
    let (root, allowed) = unsafe { (optional(root), optional(allowed)) };
    let Some(root) = root.filter(|r| !r.is_empty() && r.count_bytes() < 1024)
    else {
        return false;
    };
    let Some(name) =
        project(root).filter(|n| !n.is_empty() && n.count_bytes() < 256)
    else {
        return false;
    };
    s.context.replace(Context {
        root: root.to_owned(),
        session: name,
        allowed: allowed.map(CStr::to_owned),
        policy: true,
        detected: true,
    });
    true
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_session_root(
    server: Option<&Server>,
) -> Text {
    server.map_or(null(), |s| c_str(&s.context.borrow().root))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_session_project(
    server: Option<&Server>,
) -> Text {
    server.map_or(null(), |s| c_str(&s.context.borrow().session))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_allowed_root(
    server: Option<&Server>,
) -> Text {
    server.map_or(null(), |s| ptr(s.context.borrow().allowed.as_deref()))
}

fn worktrees(config: Handle) -> bool {
    // SAFETY: The non-null config belongs to the caller for this read.
    !config.is_null()
        && unsafe {
            cbm_config_get_bool(config, c_str(c"ignore_worktrees"), false)
        }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_ignore_worktrees_enabled(
    server: Option<&Server>,
) -> bool {
    server.is_some_and(|s| worktrees(s.hooks.config))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_ignore_worktrees_runtime_enabled(
    server: Option<&Server>,
) -> bool {
    if let Some(s) = server
        && !s.hooks.config.is_null()
    {
        return worktrees(s.hooks.config);
    }
    // SAFETY: Only open an existing regular configuration database and close our own handle.
    unsafe {
        let Some(dir) = optional(cbm_resolve_cache_dir()) else {
            return false;
        };
        let Ok(path) = CString::new([dir.to_bytes(), b"/_config.db"].concat())
        else {
            return false;
        };
        let mut info = Info::default();
        if path.count_bytes() >= 4096
            || cbm_path_info_utf8(c_str(&path), &mut info) != 0
            || !info.regular
        {
            return false;
        }
        let config = cbm_config_open(c_str(dir));
        let result = worktrees(config);
        cbm_config_close(config);
        result
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_auto_index_within_file_limit(
    root: Text,
    limit: i32,
    out: *mut i32,
) -> bool {
    let mut count = -1;
    // SAFETY: The root is borrowed. Discovery consumes options synchronously and writes one count.
    unsafe {
        let status =
            if limit >= 0 && optional(root).is_some_and(|s| !s.is_empty()) {
                cbm_discover_count_bounded(
                    root,
                    crate::ffi_output::lend(&Discover::default()),
                    limit,
                    cbm_now_ms().saturating_add(5000),
                    &mut count,
                )
            } else {
                -1
            };
        if !out.is_null() {
            crate::ffi_output::write(
                out,
                if status == 1 {
                    limit.saturating_add(1)
                } else {
                    count
                },
            );
        }
        status == 0
    }
}
