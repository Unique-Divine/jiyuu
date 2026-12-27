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
// Session strings must remain valid until close, including while a job
// thread retries automatic indexing.
#[derive(Default)]
pub(super) struct Context {
    pub(super) root: CString,
    session: CString,
    pub(super) allowed: Option<CString>,
    pub(super) policy: bool,
}

impl Server {
    pub(super) fn context(&self) -> &Context {
        // Reading before initialize must not bind an empty context.
        static EMPTY: std::sync::LazyLock<Context> =
            std::sync::LazyLock::new(Context::default);
        self.context.get().unwrap_or(&EMPTY)
    }

    pub(super) fn detect(&self) {
        self.context.get_or_init(Context::detect);
    }
}

impl Context {
    fn detect() -> Self {
        let mut context = Self::default();
        let mut cwd = [0; 1024];
        // SAFETY: getcwd terminates on success. The home directory is borrowed for comparison.
        unsafe {
            if libc::getcwd(cwd.as_mut_ptr(), cwd.len() as _).is_null() {
                return context;
            }
            let path = CStr::from_ptr(cwd.as_ptr());
            if path == c"/" || optional(cbm_get_home_dir()) == Some(path) {
                return context;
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
        context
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
    let context = s.context.get_or_init(|| Context {
        root: root.to_owned(),
        session: name,
        allowed: allowed.map(CStr::to_owned),
        policy: true,
    });
    context.policy
        && context.root.as_c_str() == root
        && context.allowed.as_deref() == allowed
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_session_root(
    server: Option<&Server>,
) -> Text {
    server.map_or(null(), |s| c_str(&s.context().root))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_session_project(
    server: Option<&Server>,
) -> Text {
    server.map_or(null(), |s| c_str(&s.context().session))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_server_allowed_root(
    server: Option<&Server>,
) -> Text {
    server.map_or(null(), |s| ptr(s.context().allowed.as_deref()))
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

#[cfg(all(test, feature = "c-backend"))]
mod tests {
    use super::*;

    #[test]
    fn initialize_keeps_session_strings_stable_during_retry() {
        let server = Server::default();
        let bind = |root: &CStr| {
            // SAFETY: Both paths are terminated and borrowed only for the call.
            unsafe {
                cbm_mcp_server_set_session_context(
                    Some(&server),
                    c_str(root),
                    c_str(c"/work"),
                )
            }
        };
        assert!(server.context().root.is_empty());
        assert!(bind(c"/work/project"));
        let published = &server.context;
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                let original = published.get().expect("bound context");
                for _ in 0..1000 {
                    let ctx = published.get().expect("context stays bound");
                    assert_eq!(ctx.root.as_c_str(), c"/work/project");
                    assert_eq!(ctx.session.as_ptr(), original.session.as_ptr());
                    assert_eq!(ctx.allowed.as_deref(), Some(c"/work"));
                }
            });
            barrier.wait();
            for _ in 0..32 {
                let line = cr#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
                // SAFETY: The dispatch thread owns the server and the frame is static.
                let reply = Owned(unsafe {
                    super::super::dispatch::cbm_mcp_server_handle(
                        &server,
                        c_str(line),
                    )
                });
                let text = reply.text().expect("initialize response");
                let response: serde_json::Value =
                    serde_json::from_slice(text.to_bytes()).expect("JSON reply");
                assert!(response["result"]["protocolVersion"].is_string());
            }
            assert!(bind(c"/work/project"));
            assert!(!bind(c"/work/other"));
        });
    }

    #[test]
    fn distinct_roots_and_allowed_root_policy() {
        // SAFETY: both servers live through all getter calls. The paths are
        // static strings and the getters return server-owned strings.
        unsafe {
            let a = cbm_mcp_server_new(null());
            let b = cbm_mcp_server_new(null());
            assert!(!a.is_null() && !b.is_null());
            assert!(cbm_mcp_server_set_session_context(
                a.as_ref(),
                c"/tmp/cbm-session-a".as_ptr(),
                c"/tmp".as_ptr()
            ));
            assert!(cbm_mcp_server_set_session_context(
                b.as_ref(),
                c"/tmp/cbm-session-b".as_ptr(),
                null()
            ));
            assert_eq!(
                optional(cbm_mcp_server_session_root(a.as_ref()))
                    .expect("published session field"),
                c"/tmp/cbm-session-a"
            );
            assert_eq!(
                optional(cbm_mcp_server_allowed_root(a.as_ref()))
                    .expect("published session field"),
                c"/tmp"
            );
            assert_eq!(
                optional(cbm_mcp_server_session_root(b.as_ref()))
                    .expect("published session field"),
                c"/tmp/cbm-session-b"
            );
            assert!(cbm_mcp_server_allowed_root(b.as_ref()).is_null());
            assert_ne!(
                optional(cbm_mcp_server_session_project(a.as_ref()))
                    .expect("published session field"),
                optional(cbm_mcp_server_session_project(b.as_ref()))
                    .expect("published session field")
            );
            cbm_mcp_server_free(a);
            cbm_mcp_server_free(b);
        }
    }

    #[test]
    fn policy_spelling() {
        // SAFETY: the server owns the returned paths until freed.
        unsafe {
            let server = cbm_mcp_server_new(null());
            assert!(!server.is_null());
            let root = cr"C:\repos\cbm";
            let allowed = cr"C:\repos";
            assert!(cbm_mcp_server_set_session_context(
                server.as_ref(),
                root.as_ptr(),
                allowed.as_ptr()
            ));
            assert_eq!(
                optional(cbm_mcp_server_session_root(server.as_ref()))
                    .expect("published session field"),
                root
            );
            assert_eq!(
                optional(cbm_mcp_server_allowed_root(server.as_ref()))
                    .expect("published session field"),
                allowed
            );
            cbm_mcp_server_free(server);
        }
    }
}
