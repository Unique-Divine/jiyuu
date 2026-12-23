/*
 * mcp_child_process.c — supervised child processes for search_code and detect_changes.
 */
#include "mcp/mcp_private.h"

#ifndef _WIN32
/* POSIX-only: supervised run of one argv stage (no shell). Same latch and
 * containment contract as the shell runner; the measured file's size plus
 * output_base counts toward output_limit so chained stages share one budget.
 * tolerate_exit_one maps a plain exit-1 (grep's no-match) to SUCCESS. */
static mcp_scan_cause_t mcp_run_argv_stage_cancellable_bounded(
    cbm_mcp_server_t *srv, const char *bin, const char *const *argv,
    const char *const *env_overrides, const char *stdout_capture, uint64_t output_base,
    size_t output_limit, uint64_t deadline_ms, bool deadline_enabled, bool tolerate_exit_one,
    bool *cancellation_latched, bool *deadline_latched, bool *output_limit_latched,
    cbm_proc_result_t *result_out);
#endif

/* Run shell-backed query helpers inside the same process-tree containment used
 * by indexing. A plain popen owns only its shell stream: on disconnect there is
 * no safe handle with which to stop a blocked git child or its descendants. */
static bool mcp_command_output_path(char out[CBM_SZ_2K]) {
    char directory[CBM_SZ_1K];
    const char *cache = cbm_resolve_cache_dir();
    int written;
    if (cache && cache[0]) {
        written = snprintf(directory, sizeof(directory), "%s/logs", cache);
        if (written <= 0 || written >= (int)sizeof(directory) ||
            !cbm_mkdir_p_ex(directory, 0700, CBM_MKDIR_FOLLOW_OWNED)) {
            return false;
        }
    } else {
        written = snprintf(directory, sizeof(directory), "%s", cbm_tmpdir());
        if (written <= 0 || written >= (int)sizeof(directory)) {
            return false;
        }
    }
    written = snprintf(out, CBM_SZ_2K, "%s/.mcp-command-XXXXXX", directory);
    if (written <= 0 || written >= CBM_SZ_2K) {
        out[0] = '\0';
        return false;
    }
    int descriptor = cbm_mkstemp(out);
    if (descriptor < 0) {
        out[0] = '\0';
        return false;
    }
#ifdef _WIN32
    (void)_close(descriptor);
#else
    (void)close(descriptor);
#endif
    return true;
}

#ifdef _WIN32
/* Resolve the OS-owned command processor without consulting PATH or mutable
 * COMSPEC. cbm_subprocess receives this as lpApplicationName and validates the
 * same absolute cmd.exe path before using the dedicated payload serializer. */
static bool mcp_resolve_windows_cmd(char out[CBM_SZ_4K]) {
    if (!out) {
        return false;
    }
    out[0] = '\0';
    wchar_t system_directory[MAX_PATH + 1];
    UINT directory_length = GetSystemDirectoryW(system_directory, MAX_PATH + 1);
    static const wchar_t suffix[] = L"\\cmd.exe";
    if (directory_length == 0 || directory_length > MAX_PATH ||
        (size_t)directory_length + (sizeof(suffix) / sizeof(suffix[0])) >
            sizeof(system_directory) / sizeof(system_directory[0])) {
        return false;
    }
    memcpy(system_directory + directory_length, suffix, sizeof(suffix));
    char *candidate = cbm_wide_to_utf8(system_directory);
    if (!candidate) {
        return false;
    }
    bool resolved = cbm_canonical_path(candidate, out, CBM_SZ_4K) != 0;
    free(candidate);
    return resolved;
}
#endif

static mcp_scan_cause_t mcp_scan_pre_spawn_cause(cbm_mcp_server_t *srv, const char *output_path,
                                                 size_t output_limit, uint64_t deadline_ms,
                                                 bool deadline_enabled, bool *cancellation_latched,
                                                 bool *deadline_latched,
                                                 bool *output_limit_latched) {
    *cancellation_latched = *cancellation_latched || cbm_mcp_request_cancelled(srv);
    *deadline_latched = *deadline_latched || (deadline_enabled && cbm_now_ms() >= deadline_ms);
    if (!*output_limit_latched && output_limit > 0 && output_path && output_path[0]) {
        int64_t output_size = cbm_file_size(output_path);
        *output_limit_latched = output_size > 0 && (uint64_t)output_size > output_limit;
    }
    if (*cancellation_latched) {
        return MCP_SCAN_CANCELLED;
    }
    if (*deadline_latched) {
        return MCP_SCAN_DEADLINE;
    }
    if (*output_limit_latched) {
        return MCP_SCAN_OUTPUT_LIMIT;
    }
    return MCP_SCAN_SUCCESS;
}

mcp_scan_cause_t cbm_mcp_run_shell_command_cancellable_bounded(
    cbm_mcp_server_t *srv, const char *command, char output_path[CBM_SZ_2K], size_t output_limit,
    uint64_t deadline_ms, bool deadline_enabled, bool deadline_latched, bool exit_one_is_no_match,
    bool git_child, cbm_proc_result_t *result_out) {
    if (!srv || !command || !output_path || !result_out) {
        return MCP_SCAN_COMMAND_FAILURE;
    }
    memset(result_out, 0, sizeof(*result_out));
    bool cancellation_latched = false;
    bool output_limit_latched = false;
    mcp_scan_cause_t pre_spawn_cause =
        mcp_scan_pre_spawn_cause(srv, NULL, output_limit, deadline_ms, deadline_enabled,
                                 &cancellation_latched, &deadline_latched, &output_limit_latched);
    if (pre_spawn_cause != MCP_SCAN_SUCCESS) {
        result_out->tree_quiesced = true; /* no child was spawned */
        return pre_spawn_cause;
    }
    if (!mcp_command_output_path(output_path)) {
        pre_spawn_cause = mcp_scan_pre_spawn_cause(srv, NULL, output_limit, deadline_ms,
                                                   deadline_enabled, &cancellation_latched,
                                                   &deadline_latched, &output_limit_latched);
        result_out->tree_quiesced = true;
        return pre_spawn_cause != MCP_SCAN_SUCCESS ? pre_spawn_cause : MCP_SCAN_COMMAND_FAILURE;
    }
    /* Internal test seam: rejecting after output allocation exercises the same
     * cleanup contract as a contained process-tree failure. */
    bool command_rejected =
        srv->command_test_hook && !srv->command_test_hook(srv->command_test_context, command);
    pre_spawn_cause =
        mcp_scan_pre_spawn_cause(srv, output_path, output_limit, deadline_ms, deadline_enabled,
                                 &cancellation_latched, &deadline_latched, &output_limit_latched);
    if (pre_spawn_cause != MCP_SCAN_SUCCESS || command_rejected) {
        result_out->tree_quiesced = true; /* no child was spawned */
        return pre_spawn_cause != MCP_SCAN_SUCCESS ? pre_spawn_cause : MCP_SCAN_COMMAND_FAILURE;
    }
#ifdef _WIN32
    char shell[CBM_SZ_4K];
    if (!mcp_resolve_windows_cmd(shell)) {
        pre_spawn_cause = mcp_scan_pre_spawn_cause(srv, output_path, output_limit, deadline_ms,
                                                   deadline_enabled, &cancellation_latched,
                                                   &deadline_latched, &output_limit_latched);
        (void)cbm_unlink(output_path);
        output_path[0] = '\0';
        result_out->tree_quiesced = true;
        return pre_spawn_cause != MCP_SCAN_SUCCESS ? pre_spawn_cause : MCP_SCAN_COMMAND_FAILURE;
    }
#else
    const char *shell = "/bin/sh";
    const char *argv[] = {"sh", "-c", command, NULL};
#endif
    cbm_proc_opts_t options = {
        .bin = shell,
#ifdef _WIN32
        .windows_cmd_payload = command,
#else
        .argv = argv,
#endif
        .log_file = output_path,
        .quiet_timeout_ms = 0,
        .cancel_grace_ms = CBM_SUBPROCESS_DEFAULT_CANCEL_GRACE_MS,
        .delete_log_on_exit = false,
        .strip_git_repo_env = git_child,
    };
    pre_spawn_cause =
        mcp_scan_pre_spawn_cause(srv, output_path, output_limit, deadline_ms, deadline_enabled,
                                 &cancellation_latched, &deadline_latched, &output_limit_latched);
    if (pre_spawn_cause != MCP_SCAN_SUCCESS) {
        result_out->tree_quiesced = true;
        return pre_spawn_cause;
    }
    cbm_subprocess_t *process = NULL;
    if (cbm_subprocess_spawn(&options, &process) != 0) {
        pre_spawn_cause = mcp_scan_pre_spawn_cause(srv, output_path, output_limit, deadline_ms,
                                                   deadline_enabled, &cancellation_latched,
                                                   &deadline_latched, &output_limit_latched);
        (void)cbm_unlink(output_path);
        output_path[0] = '\0';
        result_out->tree_quiesced = true;
        return pre_spawn_cause != MCP_SCAN_SUCCESS ? pre_spawn_cause : MCP_SCAN_COMMAND_FAILURE;
    }

    cbm_proc_poll_t state;
    for (;;) {
        if (cbm_mcp_request_cancelled(srv)) {
            cancellation_latched = true;
            (void)cbm_subprocess_request_cancel(process);
        }
        if (deadline_enabled && cbm_now_ms() >= deadline_ms) {
            deadline_latched = true;
            (void)cbm_subprocess_request_cancel(process);
        }
        if (!output_limit_latched && output_limit > 0) {
            int64_t output_size = cbm_file_size(output_path);
            if (output_size > 0 && (uint64_t)output_size > output_limit) {
                output_limit_latched = true;
                (void)cbm_subprocess_request_cancel(process);
            }
        }
        state = cbm_subprocess_poll(process, result_out);
        cancellation_latched = cancellation_latched || cbm_mcp_request_cancelled(srv);
        deadline_latched = deadline_latched || (deadline_enabled && cbm_now_ms() >= deadline_ms);
        if (!output_limit_latched && output_limit > 0) {
            int64_t output_size = cbm_file_size(output_path);
            output_limit_latched = output_size > 0 && (uint64_t)output_size > output_limit;
        }
        if (state != CBM_PROC_POLL_RUNNING) {
            break;
        }
        cbm_usleep(10000);
    }
    bool contained = state == CBM_PROC_POLL_TERMINAL && result_out->tree_quiesced &&
                     !result_out->supervision_failed;
    cbm_subprocess_destroy(process);
    if (!output_limit_latched && output_limit > 0) {
        int64_t final_size = cbm_file_size(output_path);
        output_limit_latched = final_size > 0 && (uint64_t)final_size > output_limit;
    }
    if (!contained) {
        return MCP_SCAN_SUPERVISION_FAILURE;
    }
    if (cancellation_latched) {
        return MCP_SCAN_CANCELLED;
    }
    if (deadline_latched) {
        return MCP_SCAN_DEADLINE;
    }
    if (output_limit_latched) {
        return MCP_SCAN_OUTPUT_LIMIT;
    }
#ifndef _WIN32
    if (exit_one_is_no_match && result_out->outcome == CBM_PROC_EXIT_NONZERO &&
        result_out->exit_code == 1) {
        return MCP_SCAN_SUCCESS; /* ordinary direct grep no-match */
    }
#endif
    return result_out->outcome == CBM_PROC_CLEAN ? MCP_SCAN_SUCCESS
                                                 : MCP_SCAN_CONTAINED_COMMAND_FAILURE;
}

/* Every caller is a detect_changes git command: the child environment drops
 * git's repository-local variables so an inherited GIT_DIR cannot redirect
 * `git -C <root>` (#2003). */
int cbm_mcp_run_shell_command_cancellable(cbm_mcp_server_t *srv, const char *command,
                                          char output_path[CBM_SZ_2K],
                                          cbm_proc_result_t *result_out) {
    mcp_scan_cause_t cause = cbm_mcp_run_shell_command_cancellable_bounded(
        srv, command, output_path, 0, 0, false, false, false, /*git_child=*/true, result_out);
    /* Legacy callers inspect result_out for cancellation/exit status. Preserve
     * their original contract: any contained terminal tree is transport
     * success; only spawn/rejection or failed supervision is a wrapper error. */
    return cause == MCP_SCAN_COMMAND_FAILURE || cause == MCP_SCAN_SUPERVISION_FAILURE ? -1 : 0;
}

#ifndef _WIN32
/* Latch poll shared by argv stages: request-cancellation, wall-clock deadline,
 * and the cumulative measured-file output budget. Mirrors the latch updates of
 * the shell runner so both paths fail the same way. */
static void mcp_argv_stage_poll_latches(cbm_mcp_server_t *srv, const char *measured_path,
                                        uint64_t output_base, size_t output_limit,
                                        uint64_t deadline_ms, bool deadline_enabled,
                                        bool *cancellation_latched, bool *deadline_latched,
                                        bool *output_limit_latched) {
    *cancellation_latched = *cancellation_latched || cbm_mcp_request_cancelled(srv);
    *deadline_latched = *deadline_latched || (deadline_enabled && cbm_now_ms() >= deadline_ms);
    if (!*output_limit_latched && output_limit > 0 && measured_path && measured_path[0]) {
        int64_t measured_size = cbm_file_size(measured_path);
        *output_limit_latched =
            measured_size > 0 && output_base + (uint64_t)measured_size > output_limit;
    }
}

static mcp_scan_cause_t mcp_run_argv_stage_cancellable_bounded(
    cbm_mcp_server_t *srv, const char *bin, const char *const *argv,
    const char *const *env_overrides, const char *stdout_capture, uint64_t output_base,
    size_t output_limit, uint64_t deadline_ms, bool deadline_enabled, bool tolerate_exit_one,
    bool *cancellation_latched, bool *deadline_latched, bool *output_limit_latched,
    cbm_proc_result_t *result_out) {
    memset(result_out, 0, sizeof(*result_out));
    mcp_argv_stage_poll_latches(srv, stdout_capture, output_base, output_limit, deadline_ms,
                                deadline_enabled, cancellation_latched, deadline_latched,
                                output_limit_latched);
    if (*cancellation_latched || *deadline_latched || *output_limit_latched) {
        result_out->tree_quiesced = true; /* no child was spawned */
        if (*cancellation_latched) {
            return MCP_SCAN_CANCELLED;
        }
        return *deadline_latched ? MCP_SCAN_DEADLINE : MCP_SCAN_OUTPUT_LIMIT;
    }
    cbm_proc_opts_t options = {
        .bin = bin,
        .argv = argv,
        .env_overrides = env_overrides,
        .log_file = NULL,
        .quiet_timeout_ms = 0,
        .cancel_grace_ms = CBM_SUBPROCESS_DEFAULT_CANCEL_GRACE_MS,
        .delete_log_on_exit = false,
        .strip_git_repo_env = false,
        .stdout_file = stdout_capture,
    };
    cbm_subprocess_t *process = NULL;
    if (cbm_subprocess_spawn(&options, &process) != 0) {
        result_out->tree_quiesced = true;
        return MCP_SCAN_COMMAND_FAILURE;
    }
    cbm_proc_poll_t state;
    for (;;) {
        mcp_argv_stage_poll_latches(srv, stdout_capture, output_base, output_limit, deadline_ms,
                                    deadline_enabled, cancellation_latched, deadline_latched,
                                    output_limit_latched);
        if (*cancellation_latched || *deadline_latched || *output_limit_latched) {
            (void)cbm_subprocess_request_cancel(process);
        }
        state = cbm_subprocess_poll(process, result_out);
        if (state != CBM_PROC_POLL_RUNNING) {
            break;
        }
        cbm_usleep(10000);
    }
    bool contained = state == CBM_PROC_POLL_TERMINAL && result_out->tree_quiesced &&
                     !result_out->supervision_failed;
    cbm_subprocess_destroy(process);
    mcp_argv_stage_poll_latches(srv, stdout_capture, output_base, output_limit, deadline_ms,
                                deadline_enabled, cancellation_latched, deadline_latched,
                                output_limit_latched);
    if (!contained) {
        return MCP_SCAN_SUPERVISION_FAILURE;
    }
    if (*cancellation_latched) {
        return MCP_SCAN_CANCELLED;
    }
    if (*deadline_latched) {
        return MCP_SCAN_DEADLINE;
    }
    if (*output_limit_latched) {
        return MCP_SCAN_OUTPUT_LIMIT;
    }
    if (tolerate_exit_one && result_out->outcome == CBM_PROC_EXIT_NONZERO &&
        result_out->exit_code == 1) {
        return MCP_SCAN_SUCCESS; /* ordinary grep no-match */
    }
    return result_out->outcome == CBM_PROC_CLEAN ? MCP_SCAN_SUCCESS
                                                 : MCP_SCAN_CONTAINED_COMMAND_FAILURE;
}

/* The unscoped (unindexed or not-fully-indexed root) search_code scan with no
 * shell anywhere: find writes the NUL-delimited candidate list and LC_ALL=C
 * sort orders it in place, both as argv stages, then the list feeds the
 * in-process scanner (cbm_mcp_search_scan_in_process). Search scopes and file patterns
 * reach find as plain arguments instead of shell-string interpolations (#2634).
 * find/sort failures fail closed, and an empty list is a successful empty
 * scan. */
mcp_scan_cause_t cbm_mcp_run_search_scan_argv(cbm_mcp_server_t *srv, bool use_regex,
                                              const char *file_pattern, const char *pattern,
                                              const char *filelist, const char *root_path,
                                              char output_path[CBM_SZ_2K], size_t output_limit,
                                              uint64_t deadline_ms, bool deadline_latched,
                                              cbm_proc_result_t *result_out) {
    bool cancellation_latched = false;
    bool output_limit_latched = false;

    const char *find_argv[9];
    int fa = 0;
    find_argv[fa++] = "find";
    find_argv[fa++] = root_path;
    find_argv[fa++] = "-type";
    find_argv[fa++] = "f";
    if (file_pattern) {
        find_argv[fa++] = "-name";
        find_argv[fa++] = file_pattern;
    }
    find_argv[fa++] = "-print0";
    find_argv[fa] = NULL;
    mcp_scan_cause_t cause = mcp_run_argv_stage_cancellable_bounded(
        srv, "find", find_argv, NULL, filelist, 0, 0, deadline_ms, true, false,
        &cancellation_latched, &deadline_latched, &output_limit_latched, result_out);
    if (cause != MCP_SCAN_SUCCESS) {
        return cause;
    }

    const char *sort_argv[] = {"sort", "-z", "-o", filelist, filelist, NULL};
    const char *sort_env[] = {"LC_ALL=C", NULL};
    cause = mcp_run_argv_stage_cancellable_bounded(
        srv, "sort", sort_argv, sort_env, NULL, 0, 0, deadline_ms, true, false,
        &cancellation_latched, &deadline_latched, &output_limit_latched, result_out);
    if (cause != MCP_SCAN_SUCCESS) {
        return cause;
    }

    if (!mcp_command_output_path(output_path)) {
        return MCP_SCAN_COMMAND_FAILURE;
    }
    FILE *out = cbm_fopen(output_path, "wb");
    if (!out) {
        (void)cbm_unlink(output_path);
        output_path[0] = '\0';
        return MCP_SCAN_COMMAND_FAILURE;
    }
    /* The sorted, NUL-separated file list feeds the same in-process scanner an
     * indexed project uses, so matching has one implementation. */
    mcp_scan_cause_t scan_cause = cbm_mcp_search_scan_in_process(srv, filelist, pattern, use_regex,
                                                                 out, output_limit, deadline_ms);
    if (fclose(out) != 0 && scan_cause == MCP_SCAN_SUCCESS) {
        scan_cause = MCP_SCAN_COMMAND_FAILURE;
    }
    if (scan_cause != MCP_SCAN_SUCCESS) {
        (void)cbm_unlink(output_path);
        output_path[0] = '\0';
    }
    return scan_cause;
}
#endif
