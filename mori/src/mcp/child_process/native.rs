//! The native process supervisor owns the process tree, pipes and log.
use super::*;
#[cfg(not(windows))]
use crate::ffi_output::rows;
use crate::ffi_output::{c_str, lend, written};
use crate::request::optional;
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::{self, null, null_mut};

type Text = *const c_char;
type Handle = *mut c_void;

/// `cbm_proc_opts_t` in `src/foundation/subprocess.h`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct ProcessOptions<'a> {
    pub(crate) bin: *const c_char,
    pub(crate) argv: *const *const c_char,
    pub(crate) env_overrides: *const *const c_char,
    pub(crate) windows_cmd_payload: *const c_char,
    pub(crate) log_file: *const c_char,
    pub(crate) on_log_line:
        Option<unsafe extern "C" fn(*const c_char, *mut c_void)>,
    pub(crate) log_context: *mut c_void,
    pub(crate) quiet_timeout_ms: c_int,
    pub(crate) cancel_grace_ms: c_int,
    pub(crate) memory_limit_bytes: usize,
    pub(crate) delete_log_on_exit: bool,
    pub(crate) strip_git_repo_env: bool,
    pub(crate) stdout_file: *const c_char,
    pub(crate) stdin_file: *const c_char,
    pub(crate) strings: std::marker::PhantomData<&'a std::ffi::CStr>,
}

/// `cbm_proc_result_t` in `src/foundation/subprocess.h`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct ProcessResult {
    pub(crate) outcome: c_int,
    pub(crate) exit_code: c_int,
    pub(crate) term_signal: c_int,
    pub(crate) cancellation_requested: bool,
    pub(crate) forced: bool,
    pub(crate) tree_quiesced: bool,
    pub(crate) supervision_failed: bool,
    pub(crate) job_memory_limit_bytes: usize,
    pub(crate) peak_job_memory_bytes: usize,
    pub(crate) job_memory_available: bool,
}

unsafe extern "C" {
    fn cbm_mcp_read_request_cancelled(server: Handle) -> bool;
    fn cbm_mcp_command_allowed(server: Handle, command: Text) -> bool;
    fn cbm_resolve_cache_dir() -> Text;
    fn cbm_mkdir_p_ex(path: Text, mode: c_int, policy: u32) -> bool;
    fn cbm_file_size(path: Text) -> i64;
    fn cbm_now_ms() -> u64;
    fn cbm_subprocess_spawn(
        options: *const ProcessOptions,
        out: *mut Handle,
    ) -> c_int;
    fn cbm_subprocess_poll(process: Handle, out: *mut ProcessResult) -> c_int;
    fn cbm_subprocess_request_cancel(process: Handle) -> bool;
    fn cbm_subprocess_destroy(process: Handle);
    fn cbm_unlink(path: Text) -> c_int;
    #[cfg(not(windows))]
    fn cbm_fopen(path: Text, mode: Text) -> *mut libc::FILE;
    #[cfg(not(windows))]
    fn cbm_mcp_search_scan_in_process(
        server: Handle,
        filelist: Text,
        pattern: Text,
        regex: bool,
        output: *mut libc::FILE,
        limit: usize,
        deadline: u64,
    ) -> c_int;
    #[cfg(windows)]
    fn cbm_mkstemp(template: *mut c_char) -> c_int;
    #[cfg(windows)]
    fn cbm_canonical_path(
        path: Text,
        out: *mut c_char,
        capacity: usize,
    ) -> c_int;
}

unsafe fn output_path(out: *mut c_char) -> bool {
    // SAFETY: The caller provides 2048 writable bytes, and the cache is thread-local.
    unsafe {
        let mut dir = if let Some(cache) =
            optional(cbm_resolve_cache_dir()).filter(|s| !s.is_empty())
        {
            let Ok(logs) = CString::new([cache.to_bytes(), b"/logs"].concat())
            else {
                return false;
            };
            if logs.as_bytes().len() >= 1024
                || !cbm_mkdir_p_ex(c_str(&logs), 0o700, 1)
            {
                return false;
            }
            logs.into_bytes()
        } else {
            #[cfg(windows)]
            let tmp = optional(libc::getenv(c"TEMP".as_ptr()))
                .or_else(|| optional(libc::getenv(c"TMP".as_ptr())))
                .unwrap_or(c".");
            #[cfg(not(windows))]
            let tmp = c"/tmp";
            tmp.to_bytes().to_vec()
        };
        if dir.is_empty() || dir.len() >= 1024 {
            return false;
        }
        dir.extend_from_slice(b"/.mcp-command-XXXXXX\0");
        ptr::copy_nonoverlapping(dir.as_ptr().cast(), out, dir.len());
        written(out, dir.len());
        #[cfg(not(windows))]
        let fd = libc::mkstemp(out);
        #[cfg(windows)]
        let fd = cbm_mkstemp(out);
        if fd < 0 {
            *out = 0;
            return false;
        }
        libc::close(fd);
        true
    }
}

impl Limits {
    unsafe fn sample(&mut self, server: Handle, path: Text) {
        // SAFETY: The request keeps the server and output path live during polling.
        unsafe {
            self.cancelled |= cbm_mcp_read_request_cancelled(server);
            self.timed_out |= self.deadline.is_some_and(|d| cbm_now_ms() >= d);
            if self.output != 0
                && !self.exceeded
                && !path.is_null()
                && *path != 0
            {
                let n = cbm_file_size(path);
                self.exceeded = n > 0 && n as u64 > self.output as u64;
            }
        }
    }
}

unsafe fn run(
    server: Handle,
    options: &ProcessOptions,
    limits: &mut Limits,
    no_match: bool,
    result: &mut ProcessResult,
) -> i32 {
    let mut process = null_mut();
    let path = options.log_file;
    *result = ProcessResult::default();
    // SAFETY: Each argument remains live through spawn. Only this loop owns the process.
    unsafe {
        limits.sample(server, path);
        if limits.cause() != SUCCESS {
            result.tree_quiesced = true;
            return limits.cause();
        }
        if cbm_subprocess_spawn(lend(options), &mut process) != 0 {
            result.tree_quiesced = true;
            if !path.is_null() {
                limits.sample(server, path);
                cbm_unlink(path);
                *path.cast_mut() = 0;
            }
            return limits.cause().max(FAILURE);
        }
        let state = loop {
            limits.sample(server, path);
            if limits.cause() != SUCCESS {
                cbm_subprocess_request_cancel(process);
            }
            let state = cbm_subprocess_poll(process, result);
            if !path.is_null() {
                limits.sample(server, path);
            }
            if state != 0 {
                break state;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        cbm_subprocess_destroy(process);
        if path.is_null() {
            limits.sample(server, path);
        } else if !limits.exceeded && limits.output != 0 {
            let size = cbm_file_size(path);
            limits.exceeded = size > 0 && size as u64 > limits.output as u64;
        }
        limits.finish(
            state == 1 && result.tree_quiesced && !result.supervision_failed,
            result.outcome,
            result.exit_code,
            no_match,
        )
    }
}

#[cfg(windows)]
fn command_interpreter() -> Option<[c_char; 4096]> {
    unsafe extern "system" {
        fn GetSystemDirectoryW(buf: *mut u16, n: u32) -> u32;
    }
    let mut wide = [0u16; 261];
    // SAFETY: The buffer length matches the system directory query.
    let n = unsafe { GetSystemDirectoryW(wide.as_mut_ptr(), 261) } as usize;
    if n == 0 || n + 9 > wide.len() {
        return None;
    }
    let dir = String::from_utf16(&wide[..n]).ok()?;
    let candidate = CString::new(format!("{dir}\\cmd.exe")).ok()?;
    let mut out = [0; 4096];
    // SAFETY: The candidate and writable output live through the canonicalization.
    (unsafe {
        cbm_canonical_path(c_str(&candidate), out.as_mut_ptr(), out.len())
    } != 0)
        .then_some(out)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_run_shell_command_cancellable_bounded(
    server: Handle,
    command: Text,
    path: *mut c_char,
    limit: usize,
    deadline: u64,
    enabled: bool,
    timed_out: bool,
    no_match: bool,
    git: bool,
    out: *mut ProcessResult,
) -> i32 {
    if server.is_null() || command.is_null() || path.is_null() || out.is_null() {
        return FAILURE;
    }
    let mut limits = Limits {
        output: limit,
        deadline: enabled.then_some(deadline),
        timed_out,
        ..Limits::default()
    };
    // SAFETY: The caller supplies a live server, a terminated command and writable outputs.
    unsafe {
        out.write(ProcessResult {
            tree_quiesced: true,
            ..ProcessResult::default()
        });
        written(out, 1);
        limits.sample(server, null());
        if limits.cause() != SUCCESS {
            return limits.cause();
        }
        if !output_path(path) {
            limits.sample(server, null());
            return limits.cause().max(FAILURE);
        }
        let allowed = cbm_mcp_command_allowed(server, command);
        limits.sample(server, path);
        if !allowed || limits.cause() != SUCCESS {
            return limits.cause().max(FAILURE);
        }
        let mut options = ProcessOptions {
            log_file: path,
            cancel_grace_ms: 1000,
            strip_git_repo_env: git,
            ..ProcessOptions::default()
        };
        #[cfg(not(windows))]
        let argv = [c"sh".as_ptr(), c"-c".as_ptr(), command, null()];
        #[cfg(not(windows))]
        {
            rows(&argv);
            options.argv = argv.as_ptr();
            options.bin = c"/bin/sh".as_ptr();
        }
        #[cfg(windows)]
        let Some(shell) = command_interpreter() else {
            limits.sample(server, path);
            cbm_unlink(path);
            *path = 0;
            return limits.cause().max(FAILURE);
        };
        #[cfg(windows)]
        {
            options.bin = shell.as_ptr();
            options.windows_cmd_payload = command;
        }
        run(
            server,
            &options,
            &mut limits,
            no_match && cfg!(not(windows)),
            &mut *out,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_run_shell_command_cancellable(
    server: Handle,
    command: Text,
    path: *mut c_char,
    out: *mut ProcessResult,
) -> i32 {
    // SAFETY: The Git wrapper borrows the same inputs and outputs as the bounded command.
    let cause = unsafe {
        cbm_mcp_run_shell_command_cancellable_bounded(
            server, command, path, 0, 0, false, false, false, true, out,
        )
    };
    if matches!(cause, FAILURE | SUPERVISION) {
        -1
    } else {
        0
    }
}

#[cfg(not(windows))]
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_run_search_scan_argv(
    server: Handle,
    regex: bool,
    file_pattern: Text,
    pattern: Text,
    filelist: Text,
    root: Text,
    path: *mut c_char,
    limit: usize,
    deadline: u64,
    timed_out: bool,
    out: *mut ProcessResult,
) -> i32 {
    let mut limits = Limits {
        deadline: Some(deadline),
        timed_out,
        ..Limits::default()
    };
    let mut find =
        vec![c"find".as_ptr(), root, c"-type".as_ptr(), c"f".as_ptr()];
    if !file_pattern.is_null() {
        find.extend([c"-name".as_ptr(), file_pattern]);
    }
    find.extend([c"-print0".as_ptr(), null()]);
    let sort = [
        c"sort".as_ptr(),
        c"-z".as_ptr(),
        c"-o".as_ptr(),
        filelist,
        filelist,
        null(),
    ];
    let env = [c"LC_ALL=C".as_ptr(), null()];
    rows(&env);
    // SAFETY: The caller keeps the paths and server live. The two stages complete synchronously.
    unsafe {
        out.write(ProcessResult::default());
        written(out, 1);
        for (args, vars, capture) in [
            (find.as_slice(), null(), filelist),
            (sort.as_slice(), env.as_ptr(), null()),
        ] {
            rows(args);
            let options = ProcessOptions {
                bin: args[0],
                argv: args.as_ptr(),
                env_overrides: vars,
                stdout_file: capture,
                cancel_grace_ms: 1000,
                ..ProcessOptions::default()
            };
            let cause = run(server, &options, &mut limits, false, &mut *out);
            if cause != SUCCESS {
                return cause;
            }
        }
        if !output_path(path) {
            return FAILURE;
        }
        let file = cbm_fopen(path, c"wb".as_ptr());
        let mut status = FAILURE;
        if !file.is_null() {
            status = cbm_mcp_search_scan_in_process(
                server, filelist, pattern, regex, file, limit, deadline,
            );
            if libc::fclose(file) != 0 && status == SUCCESS {
                status = FAILURE;
            }
        }
        if status != SUCCESS {
            cbm_unlink(path);
            *path = 0;
        }
        status
    }
}
