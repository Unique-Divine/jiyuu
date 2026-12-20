//! CLI execution across the daemon and supervised worker paths.

use super::cli_output::OutputFlags;
use super::progress_ffi::{self, Stream, stderr_stream, stdout_stream};
use super::query_ffi;
use super::run_core::{USAGE, result_text, strip, strip_value};
use crate::ffi_output;
use libc::FILE;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write;
use std::ptr;

// Matches main_local_cli_mutation_t until the entry port owns coordination.
#[repr(C)]
struct Mutation {
    manager: *mut c_void,
    leases: *mut c_void,
    feedback: *mut FILE,
    index_worker: bool,
    waiting_reported: bool,
}

// Other native modules use their own opaque MCP server type.
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_sqlite_dedicated_heap(on: bool);
    fn cbm_memev_process_role(role: *const c_char);
    fn cbm_lower_cpu_priority() -> bool;
    fn cbm_log(level: c_int, msg: *const c_char, ...);
    fn cbm_index_set_worker_role_options(
        worker: bool,
        response: *const c_char,
        single: bool,
        marker: *const c_char,
        quarantine: *const c_char,
        budget: usize,
    );
    fn cbm_index_worker_memory_budget_bytes() -> usize;
    fn cbm_index_set_worker_publish_fence(fence: *const c_char);
    fn cbm_now_ms() -> u64;
    fn cbm_mcp_server_new(path: *const c_char) -> *mut c_void;
    fn cbm_mcp_server_free(server: *mut c_void);
    fn cbm_mcp_get_string_arg(
        args: *const c_char,
        key: *const c_char,
    ) -> *mut c_char;
    fn cbm_canonical_path(
        path: *const c_char,
        out: *mut c_char,
        size: usize,
    ) -> c_int;
    fn cbm_mcp_server_set_session_context(
        server: *mut c_void,
        session: *const c_char,
        allowed: *const c_char,
    ) -> bool;
    fn cbm_mcp_server_set_background_tasks(server: *mut c_void, enabled: bool);
    fn cbm_tool_cli_daemon_execute(
        tool: *const c_char,
        args: *const c_char,
        quiet: bool,
    ) -> *mut c_char;
    fn cbm_tool_cli_mutation_guard(server: *mut c_void, mutation: *mut Mutation);
    fn cbm_tool_cli_mutation_release(mutation: *mut Mutation);
    fn cbm_tool_cli_maintenance_bind(context: *mut c_void, server: *mut c_void);
    fn cbm_tool_cli_maintenance_cancelled(context: *mut c_void) -> bool;
    fn cbm_mcp_handle_tool(
        server: *mut c_void,
        tool: *const c_char,
        args: *const c_char,
    ) -> *mut c_char;
    fn cbm_index_worker_response_out() -> *const c_char;
    fn cbm_index_worker_active() -> bool;
    fn cbm_memev_process_exit();
    fn cbm_fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn cbm_cli_mcp_result_is_error(result: *const c_char) -> bool;
    fn cbm_cli_index_exit_status(result: *const c_char, exit: c_int) -> c_int;
    fn cbm_cli_exit_status_after_maintenance(
        exit: c_int,
        cancelled: bool,
    ) -> c_int;
}

struct OwnedC(*mut c_char);
impl Drop for OwnedC {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a C allocation or is null.
        unsafe {
            libc::free(self.0.cast());
        }
    }
}

fn pointer(arg: Option<&CStr>) -> *const c_char {
    arg.map_or(ptr::null(), CStr::as_ptr)
}

fn line(out: &mut Stream, bytes: &[u8]) {
    let _ = out.write_all(bytes);
    let _ = out.write_all(b"\n");
}
fn error(out: &mut Stream, parts: &[&[u8]]) {
    let _ = out.write_all(b"error: ");
    for part in parts {
        let _ = out.write_all(part);
    }
    let _ = out.write_all(b"\n");
}

fn slurp(stream: *mut FILE) -> CString {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        // SAFETY: the caller supplies a live stream and chunk is writable.
        let n = unsafe {
            libc::fread(chunk.as_mut_ptr().cast(), 1, chunk.len(), stream)
        };
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    data.truncate(data.iter().position(|&b| b == 0).unwrap_or(data.len()));
    CString::new(data).unwrap_or_default()
}

fn resolve_args<'a>(
    tool: &CStr,
    args: &[&'a CStr],
    quiet: bool,
    err: &mut Stream,
) -> Result<std::borrow::Cow<'a, CStr>, ()> {
    use std::borrow::Cow;
    if let Some(i) = args.iter().position(|a| a.to_bytes() == b"--args-file") {
        let Some(path) = args.get(i + 1) else {
            error(err, &[b"--args-file requires a path argument"]);
            return Err(());
        };
        // SAFETY: path and mode are live C strings.
        let file = unsafe { libc::fopen(path.as_ptr(), c"rb".as_ptr()) };
        if file.is_null() {
            error(err, &[b"cannot read args file '", path.to_bytes(), b"'"]);
            return Err(());
        }
        let result = slurp(file);
        // SAFETY: file was opened by fopen and is still live.
        unsafe {
            libc::fclose(file);
        }
        return Ok(Cow::Owned(result));
    }
    if let Some(first) = args.first() {
        let bytes = first.to_bytes();
        if bytes
            .iter()
            .find(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            == Some(&b'{')
        {
            if !quiet {
                let _ = err.write_all(b"warning: passing raw JSON to 'cli ");
                let _ = err.write_all(tool.to_bytes());
                let _ = err.write_all(b"' is deprecated and will be removed in a future release; use flags (run 'cli ");
                let _ = err.write_all(tool.to_bytes());
                line(err, b" --help'), --args-file <path>, or piped stdin.");
            }
            return Ok(Cow::Borrowed(first));
        }
        if bytes.starts_with(b"--") {
            let mut argv: Vec<_> =
                args.iter().map(|a| a.as_ptr().cast_mut()).collect();
            let mut message = OwnedC(ptr::null_mut());
            // SAFETY: arguments and output pointer are live for the call.
            let json = OwnedC(unsafe {
                query_ffi::cbm_cli_build_args_json(
                    tool.as_ptr(),
                    argv.len() as c_int,
                    argv.as_mut_ptr(),
                    &mut message.0,
                )
            });
            if json.0.is_null() {
                // SAFETY: an error returned by the builder is a C string.
                let message = if message.0.is_null() {
                    b"invalid arguments"
                } else {
                    unsafe { CStr::from_ptr(message.0) }.to_bytes()
                };
                error(err, &[message]);
                return Err(());
            }
            // SAFETY: the builder returns a NUL-terminated allocation.
            return Ok(Cow::Owned(unsafe { CStr::from_ptr(json.0) }.to_owned()));
        }
    }
    // SAFETY: tool is a live C string and the classifier accepts fd 0.
    if unsafe {
        query_ffi::cbm_cli_args_from_stdin_allowed(
            tool.as_ptr(),
            query_ffi::cbm_cli_stdin_kind(0),
        )
    } {
        let data = slurp(progress_ffi::stdin_pointer());
        if !data.as_bytes().is_empty() {
            return Ok(Cow::Owned(data));
        }
    }
    Ok(Cow::Borrowed(c"{}"))
}

unsafe fn scope_worker(
    server: *mut c_void,
    args: *const c_char,
) -> Option<&'static [u8]> {
    // SAFETY: server and args are live, and the string argument is owned by C.
    let path =
        OwnedC(unsafe { cbm_mcp_get_string_arg(args, c"repo_path".as_ptr()) });
    // SAFETY: a non-null path is a NUL-terminated C allocation.
    if path.0.is_null() || unsafe { *path.0 } == 0 {
        return Some(b"request names no repo_path");
    }
    let mut canonical = [0 as c_char; 4096];
    // SAFETY: path is a live C string; canonical covers the supplied capacity.
    let exists = unsafe {
        cbm_canonical_path(path.0, canonical.as_mut_ptr(), canonical.len())
    } != 0;
    let scope = if exists {
        canonical.as_ptr()
    } else {
        path.0.cast_const()
    };
    // SAFETY: both paths and server remain valid throughout session setup.
    let scoped = unsafe {
        cbm_mcp_server_set_session_context(
            server,
            scope,
            if exists { scope } else { ptr::null() },
        )
    };
    (!scoped).then_some(b"session context could not be installed")
}

fn print_result(
    result: &CStr,
    raw: bool,
    out: &mut Stream,
    err: &mut Stream,
) -> c_int {
    if raw {
        line(out, result.to_bytes());
        // SAFETY: result is a live C string.
        return c_int::from(unsafe {
            cbm_cli_mcp_result_is_error(result.as_ptr())
        });
    }
    let (is_error, text) = result_text(result.to_bytes());
    if let Some(text) = text {
        line(if is_error { err } else { out }, text.as_bytes());
    } else {
        line(out, result.to_bytes());
    }
    c_int::from(is_error)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cbm_rust_run_cli(
    mut argc: c_int,
    argv: *mut *mut c_char,
    project_locks: *mut c_void,
    maintenance: *mut c_void,
) -> c_int {
    let (mut out, mut err) = (stdout_stream(), stderr_stream());
    let mut flags = OutputFlags::default();
    let mut message = [0 as c_char; 512];
    // SAFETY: C supplies argc, argv slots and live argument strings.
    let valid = unsafe {
        progress_ffi::cbm_cli_output_flags_parse(
            &mut argc,
            argv,
            &mut flags,
            message.as_mut_ptr(),
            message.len(),
        )
    };
    if !valid {
        // SAFETY: the parser always NUL-terminates the initialized buffer.
        let message = unsafe { CStr::from_ptr(message.as_ptr()) }.to_bytes();
        error(
            &mut err,
            &[if message.is_empty() {
                b"invalid output mode"
            } else {
                message
            }],
        );
        let _ = err.write_all(USAGE);
        return 1;
    }
    progress_ffi::cbm_cli_diagnostics_configure(
        flags.quiet_requested,
        flags.verbose_requested,
    );
    // SAFETY: C supplies the compacted argv array for the process lifetime.
    let args = unsafe { std::slice::from_raw_parts(argv, argc.max(0) as usize) };
    let Some(mut args) = args
        .iter()
        .map(|&arg| {
            if arg.is_null() {
                return None;
            }
            // SAFETY: each non-null argument points to a live C string.
            Some(unsafe { CStr::from_ptr(arg) })
        })
        .collect::<Option<Vec<_>>>()
    else {
        return 1;
    };
    if args.len() == 1 && matches!(args[0].to_bytes(), b"--help" | b"-h") {
        let _ = out.write_all(USAGE);
        return 0;
    }
    if args.is_empty() {
        let _ = err.write_all(USAGE);
        return 1;
    }
    let raw = strip(&mut args, b"--json");
    let worker = strip(&mut args, b"--index-worker");
    strip_value(&mut args, b"--index-worker-build");
    let response = strip_value(&mut args, b"--response-out");
    strip_value(&mut args, b"--index-worker-memory-budget-bytes");
    let single = strip(&mut args, b"--index-worker-single-thread");
    let marker = strip_value(&mut args, b"--index-worker-marker");
    let quarantine = strip_value(&mut args, b"--index-worker-quarantine");
    let fence = strip_value(&mut args, b"--index-worker-publish-fence");
    // SAFETY: worker settings borrow process-lifetime arguments; logger accepts static strings.
    unsafe {
        if worker {
            cbm_sqlite_dedicated_heap(true);
            cbm_memev_process_role(c"worker".as_ptr());
            if !cbm_lower_cpu_priority() {
                cbm_log(
                    1,
                    c"index.worker.priority".as_ptr(),
                    c"lowered".as_ptr(),
                    c"false".as_ptr(),
                    ptr::null::<c_char>(),
                );
            }
        }
        cbm_index_set_worker_role_options(
            worker,
            pointer(response),
            single,
            pointer(marker),
            pointer(quarantine),
            cbm_index_worker_memory_budget_bytes(),
        );
        cbm_index_set_worker_publish_fence(if worker {
            pointer(fence)
        } else {
            ptr::null()
        });
    }
    let Some((&tool, args)) = args.split_first() else {
        let _ = err.write_all(USAGE);
        return 1;
    };
    if args
        .iter()
        .any(|a| matches!(a.to_bytes(), b"--help" | b"-h"))
    {
        // SAFETY: tool points to an argument with process lifetime.
        if unsafe { query_ffi::cbm_cli_print_tool_help(tool.as_ptr()) } != 0 {
            error(&mut err, &[b"unknown tool '", tool.to_bytes(), b"'"]);
            return 1;
        }
        return 0;
    }
    let Ok(args) = resolve_args(tool, args, flags.quiet_requested, &mut err)
    else {
        return 1;
    };
    let args_ptr = ffi_output::c_str(&args);
    // SAFETY: isatty accepts any descriptor.
    let progress = !worker
        && progress_ffi::cbm_cli_progress_enabled(
            flags.progress_requested,
            flags.quiet_requested,
            unsafe { libc::isatty(2) } != 0,
        );
    // SAFETY: the clock function has no pointer arguments.
    let started = unsafe { cbm_now_ms() };
    if progress {
        progress_ffi::cbm_progress_sink_init(err.pointer());
        // SAFETY: stderr and tool name are live throughout execution.
        unsafe {
            progress_ffi::cbm_cli_progress_start(err.pointer(), tool.as_ptr());
        }
    }
    let mut server = ptr::null_mut();
    let mut mutation = Mutation {
        manager: project_locks,
        leases: ptr::null_mut(),
        feedback: if progress {
            err.pointer()
        } else {
            ptr::null_mut()
        },
        index_worker: worker,
        waiting_reported: false,
    };
    let mut scope_refused = None;
    let mut binding_failed = false;
    let mut cancelled = false;
    // SAFETY: the coordination functions borrow process-owned contexts, live
    // tool arguments and the mutation for the duration of server execution.
    let result = OwnedC(unsafe {
        if !worker {
            cbm_tool_cli_daemon_execute(
                tool.as_ptr(),
                args_ptr,
                flags.quiet_requested,
            )
        } else {
            server = cbm_mcp_server_new(ptr::null());
            if !server.is_null() {
                scope_refused = scope_worker(server, args_ptr);
            }
            if !server.is_null() && scope_refused.is_none() {
                cbm_mcp_server_set_background_tasks(server, false);
                if !project_locks.is_null() {
                    ffi_output::written(&mutation, 1);
                    cbm_tool_cli_mutation_guard(server, &mut mutation);
                }
                binding_failed = maintenance.is_null();
                if !binding_failed {
                    cbm_tool_cli_maintenance_bind(maintenance, server);
                    let result =
                        cbm_mcp_handle_tool(server, tool.as_ptr(), args_ptr);
                    cbm_tool_cli_maintenance_bind(maintenance, ptr::null_mut());
                    cancelled = cbm_tool_cli_maintenance_cancelled(maintenance);
                    result
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            }
        }
    });
    let mut exit = 1;
    if result.0.is_null() {
        if let Some(reason) = scope_refused {
            error(&mut err, &[b"request workspace scope invalid: ", reason]);
        } else if binding_failed {
            error(&mut err,&[b"local worker maintenance cancellation could not bind safely"]);
        } else if worker {
            error(&mut err, &[b"failed to run local worker server"]);
        }
    } else {
        // SAFETY: result is C-owned until dropped; response path has process
        // lifetime; worker state and cleanup functions are valid here.
        unsafe {
            let ro = cbm_index_worker_response_out();
            if cbm_index_worker_active() {
                cbm_memev_process_exit();
            }
            let mut written = false;
            if !ro.is_null() {
                let file = cbm_fopen(ro, c"wb".as_ptr());
                if !file.is_null() {
                    let rc = libc::fputs(result.0, file);
                    let close = libc::fclose(file);
                    written = rc >= 0 && close == 0;
                }
            }
            exit =
                print_result(CStr::from_ptr(result.0), raw, &mut out, &mut err);
            if tool.to_bytes() == b"index_repository" {
                exit = cbm_cli_index_exit_status(result.0, exit);
            }
            exit = cbm_cli_exit_status_after_maintenance(exit, cancelled);
            if cbm_index_worker_active() {
                cbm_log(
                    1,
                    c"index.worker.fast_exit".as_ptr(),
                    c"action".as_ptr(),
                    c"_Exit".as_ptr(),
                    ptr::null::<c_char>(),
                );
                libc::fflush(ptr::null_mut());
                libc::_exit(if written { 0 } else { 1 });
            }
        }
    }
    drop(result);
    // SAFETY: server may be null; mutation is still live until release.
    unsafe {
        cbm_mcp_server_free(server);
        ffi_output::written(&mutation, 1);
        cbm_tool_cli_mutation_release(&mut mutation);
        if progress {
            progress_ffi::cbm_progress_sink_fini();
            progress_ffi::cbm_cli_progress_finish(
                err.pointer(),
                tool.as_ptr(),
                exit == 0,
                cbm_now_ms().wrapping_sub(started),
            );
        }
    }
    exit
}
