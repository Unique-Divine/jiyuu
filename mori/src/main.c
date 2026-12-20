/*
 * main.c — Entry point for codebase-memory-mcp.
 *
 * Modes:
 *   (default)       Run as MCP server on stdin/stdout (JSON-RPC 2.0)
 *   cli <tool> <json>  Run a single tool call and print result
 *   --version       Print version and exit
 *   --help          Print usage and exit
 *   cli --quiet     Show errors only; disable automatic terminal progress
 *   cli --verbose   Include informational logs for one-shot commands
 *   --ui=true/false Enable/disable HTTP UI server (persisted)
 *   --port=N        Set HTTP UI port (persisted, default 9749)
 *   --tool-profile=analysis|scout  Expose a restricted agent tool surface
 *
 * Long-lived MCP and hook frontends are thin clients of one mandatory
 * per-account daemon. One-shot CLI tool calls run in an isolated local server
 * and never create or retain a daemon generation.
 */
#ifdef _WIN32
/* winsock2 must precede every project header that can transitively include
 * windows.h, otherwise the legacy winsock declarations conflict. */
#include <winsock2.h>
#include <ws2tcpip.h>
#endif
#include "cbm.h"
#include "store/store.h" // cbm_alloc_init — bind 3rd-party allocators to mimalloc before any sqlite/git init
#include "daemon/application.h"
#include "daemon/bootstrap.h"
#include "daemon/frontend.h"
#include "daemon/host.h"
#include "daemon/ipc.h"
#include "daemon/project_lock.h"
#include "daemon/version_cohort.h"
#include "mcp/mcp.h"
#include "mcp/index_supervisor.h"
#include "cli/cli.h"
#include "cli/runtime_settings.h"
#include "foundation/platform.h"
#include "cli/progress_sink.h"
#include "foundation/constants.h"

enum {
    MAIN_MIN_ARGC = 1,
    MAIN_PATH_CAP = 4096,
    /* The watchdog only polls, so the STACK it needs is tiny — but on glibc the
     * thread's static TLS block is carved out of this same allocation, and this
     * image's TLS is ~50 KB. At the old 64 KB the request was almost entirely
     * TLS, and when TLS grew past it the thread stopped being creatable at all:
     * the worker then refused to index without containment and SIGKILLed its own
     * group, reported everywhere as a bare "killed (signal 9)" (PR #2233).
     * Sized to hold the TLS block AND a real stack; tests/
     * test_thread_stack_tls_contract.sh keeps the two from converging again. */
    PARENT_WATCHDOG_STACK_SIZE = 256 * CBM_SZ_1K,
};

#include "foundation/log.h"
#include "foundation/diagnostics.h"
#include "foundation/platform.h"
#include "foundation/workspace.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/mem.h"
#include "foundation/mem_events.h"
#include "foundation/profile.h"
#include "foundation/sha256.h"
#include "foundation/secure_random.h"
#include "foundation/win_utf8.h" /* cbm_wide_to_utf8 — Windows UTF-8 argv (#423/#20); no-op on POSIX */
#ifdef _WIN32
#include <shellapi.h> /* CommandLineToArgvW — not pulled in by windows.h under WIN32_LEAN_AND_MEAN */
#include <io.h>
#include <tlhelp32.h> /* CreateToolhelp32Snapshot — parent PID discovery for the parent-death watchdog */
#endif
#include "ui/http_server.h"
#include "ui/embedded_assets.h"
#include "ui/config.h"
#include <yyjson/yyjson.h>

#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <stdatomic.h>
#ifndef _WIN32
#include <arpa/inet.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#endif

#ifndef CBM_VERSION
#define CBM_VERSION "dev"
#endif

/* The name `--version` prints. libmori-c (Makefile.cbm) sets it to "mori" for
 * the Rust binary. */
#ifndef CBM_PROGRAM_NAME
#define CBM_PROGRAM_NAME "codebase-memory-mcp"
#endif

typedef struct main_local_cli_lease main_local_cli_lease_t;

struct main_local_cli_lease {
    char *project;
    cbm_project_lock_lease_t *lease;
    main_local_cli_lease_t *next;
};

typedef struct {
    cbm_project_lock_manager_t *manager;
    main_local_cli_lease_t *leases;
    FILE *feedback;
    bool index_worker;
    bool waiting_reported;
} main_local_cli_mutation_t;

typedef struct {
    cbm_mutex_t mutex;
    cbm_mcp_server_t *server;
    bool maintenance_cancelled;
} main_local_maintenance_context_t;

extern void cbm_rust_local_maintenance_server_bind(main_local_maintenance_context_t *context,
                                                   cbm_mcp_server_t *server);
#define main_local_maintenance_server_bind cbm_rust_local_maintenance_server_bind
extern bool cbm_rust_local_maintenance_was_cancelled(main_local_maintenance_context_t *context);
#define main_local_maintenance_was_cancelled cbm_rust_local_maintenance_was_cancelled

/* Test-only ownership proof consumed by the POSIX worker-lease contract tests.
 * The environment variable is otherwise inert, and only a supervised physical
 * worker may publish it. Publication occurs after the native project lease is
 * acquired, so a marker from the worker also proves that its polling supervisor
 * did not retain the same exclusive lease.
 *
 * COMPILED OUT of ordinary builds alongside the watchdog probe above. This one
 * is benign in isolation (an O_EXCL|O_NOFOLLOW PID file), but it is still
 * test-only code reachable through a caller-supplied path in a shipped binary,
 * and its consumers all build with TEST_SEAMS=1. The crash/hang injectors in
 * internal/cbm/cbm.c are governed by the same boundary. The narrowly validated
 * Windows PATH smoke redirect remains in release artifacts so artifact tests
 * never mutate the runner's live user PATH. */
#ifdef CBM_ENABLE_TEST_SEAMS
static bool main_test_worker_project_lock_marker(const main_local_cli_mutation_t *mutation) {
#ifdef _WIN32
    (void)mutation;
    return true;
#else
    if (!mutation || !mutation->index_worker) {
        return true;
    }
    char marker_path[MAIN_PATH_CAP] = {0};
    if (!cbm_safe_getenv("CBM_TEST_WORKER_PROJECT_LOCK_PID_FILE", marker_path, sizeof(marker_path),
                         NULL) ||
        !marker_path[0]) {
        return true;
    }
    int flags = O_WRONLY | O_CREAT | O_EXCL;
#ifdef O_CLOEXEC
    flags |= O_CLOEXEC;
#endif
#ifdef O_NOFOLLOW
    flags |= O_NOFOLLOW;
#endif
    int marker = open(marker_path, flags, 0600);
    if (marker < 0) {
        return false;
    }
    char identity[96];
    int length = snprintf(identity, sizeof(identity), "%ld %ld\n", (long)getpid(), (long)getpgrp());
    bool written = length > 0 && length < (int)sizeof(identity) &&
                   write(marker, identity, (size_t)length) == (ssize_t)length;
    return close(marker) == 0 && written;
#endif
}
#endif

bool cbm_entry_worker_project_lock_marker(const main_local_cli_mutation_t *mutation);
bool cbm_entry_worker_project_lock_marker(const main_local_cli_mutation_t *mutation) {
#ifdef CBM_ENABLE_TEST_SEAMS
    return main_test_worker_project_lock_marker(mutation);
#else
    (void)mutation;
    return true;
#endif
}
extern bool cbm_rust_local_cli_mutation_begin(void *context, const char *project);
extern bool cbm_rust_local_cli_mutation_try_begin(void *context, const char *project);
extern void cbm_rust_local_cli_mutation_end(void *context, const char *project);
extern void cbm_rust_local_cli_mutation_release_all(main_local_cli_mutation_t *mutation);
#define main_local_cli_mutation_begin cbm_rust_local_cli_mutation_begin
#define main_local_cli_mutation_try_begin cbm_rust_local_cli_mutation_try_begin
#define main_local_cli_mutation_end cbm_rust_local_cli_mutation_end
#define main_local_cli_mutation_release_all cbm_rust_local_cli_mutation_release_all

#ifdef _WIN32
FILE *cbm_entry_stdin(void);
FILE *cbm_entry_stdin(void) {
    return stdin;
}
#endif

/* Parent watchdogs run in Rust using the native thread compatibility layer. */
#ifndef _WIN32
/* Test-only crash-orphan probe used by tests/test_worker_watchdog.sh. It is
 * created before the watchdog thread so fork never occurs in a multithreaded
 * worker, and inherits the worker's isolated process group.
 *
 * COMPILED OUT of ordinary builds (see TEST_SEAMS in Makefile.cbm). "Fork a
 * child that ignores SIGTERM and loops forever, then write its PID to a path
 * the caller chose" is a fine test probe and an appalling thing to find in a
 * shipped executable — it is precisely the shape a generic malware classifier
 * is built to notice, and it has no production caller. Seams are OPT-IN so the
 * failure mode of forgetting the flag is a clean binary, not a leaky one; the
 * suites that need it build with TEST_SEAMS=1, and
 * scripts/ci/check-binary-composition.sh fails the release if the marker
 * string ever reappears in an artifact. */
#ifdef CBM_ENABLE_TEST_SEAMS
static bool worker_start_watchdog_test_descendant(void) {
    char pid_path[CBM_SZ_4K] = {0};
    if (!cbm_safe_getenv("CBM_TEST_WORKER_DESCENDANT_PID_FILE", pid_path, sizeof(pid_path), NULL) ||
        !pid_path[0]) {
        return true;
    }
    pid_t descendant = fork();
    if (descendant < 0) {
        return false;
    }
    if (descendant == 0) {
        (void)signal(SIGTERM, SIG_IGN);
        for (;;) {
            cbm_usleep(100000);
        }
    }
    int open_flags = O_WRONLY | O_CREAT | O_EXCL;
#ifdef O_NOFOLLOW
    open_flags |= O_NOFOLLOW;
#endif
    int pid_file = open(pid_path, open_flags, 0600);
    if (pid_file < 0) {
        (void)kill(descendant, SIGKILL);
        (void)waitpid(descendant, NULL, 0);
        return false;
    }
    char pid_text[32];
    int pid_length = snprintf(pid_text, sizeof(pid_text), "%ld\n", (long)descendant);
    bool written = pid_length > 0 && pid_length < (int)sizeof(pid_text) &&
                   write(pid_file, pid_text, (size_t)pid_length) == (ssize_t)pid_length;
    written = close(pid_file) == 0 && written;
    if (!written) {
        (void)unlink(pid_path);
        (void)kill(descendant, SIGKILL);
        (void)waitpid(descendant, NULL, 0);
    }
    return written;
}
#endif

#else
FILE *cbm_entry_stderr(void);
FILE *cbm_entry_stderr(void) {
    return stderr;
}
#endif

/* ── CLI mode ───────────────────────────────────────────────────── */

#define CLI_USAGE CBM_CLI_USAGE /* `cli --help`; wording lives in cli.h (#2102) */

/* Extract text content from MCP tool result envelope and print it.
 * MCP results: {"content":[{"type":"text","text":"..."}],"isError":...}
 * Returns 1 if the result was an error, 0 otherwise. */
static int cli_print_mcp_result(const char *result) {
    yyjson_doc *doc = yyjson_read(result, strlen(result), 0);
    if (!doc) {
        printf("%s\n", result);
        return 0;
    }

    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *err_val = yyjson_obj_get(root, "isError");
    bool is_error = err_val && yyjson_get_bool(err_val);

    const char *text = NULL;
    yyjson_val *content = yyjson_obj_get(root, "content");
    if (yyjson_is_arr(content) && yyjson_arr_size(content) > 0) {
        yyjson_val *tv = yyjson_obj_get(yyjson_arr_get_first(content), "text");
        text = tv ? yyjson_get_str(tv) : NULL;
    }

    if (text) {
        (void)fprintf(is_error ? stderr : stdout, "%s\n", text);
    } else {
        printf("%s\n", result);
    }

    yyjson_doc_free(doc);
    return is_error ? SKIP_ONE : 0;
}

/* Strip a flag from argv, returning true if found. */
static bool cli_strip_flag(int *argc, char **argv, const char *flag) {
    for (int i = 0; i < *argc; i++) {
        if (strcmp(argv[i], flag) != 0) {
            continue;
        }
        for (int j = i; j < *argc - SKIP_ONE; j++) {
            argv[j] = argv[j + SKIP_ONE];
        }
        (*argc)--;
        return true;
    }
    return false;
}

/* Strip a flag AND its following value from argv, returning the value (a pointer
 * into the original argv strings, valid for the process lifetime) or NULL if the
 * flag is absent. */
static const char *cli_strip_flag_value(int *argc, char **argv, const char *flag) {
    for (int i = 0; i < *argc; i++) {
        if (strcmp(argv[i], flag) != 0) {
            continue;
        }
        const char *value = (i + SKIP_ONE < *argc) ? argv[i + SKIP_ONE] : NULL;
        int remove_count = value ? 2 : 1;
        for (int j = i; j < *argc - remove_count; j++) {
            argv[j] = argv[j + remove_count];
        }
        *argc -= remove_count;
        return value;
    }
    return NULL;
}

/* Portable "is fd a terminal?" — _isatty on Windows, isatty on POSIX. */
#ifdef _WIN32
#define cli_isatty(fd) _isatty(fd)
#else
#define cli_isatty(fd) isatty(fd)
#endif

enum { CLI_SLURP_CHUNK = 4096 };

/* Read an open stream fully into a heap, NUL-terminated string. Caller frees.
 * Returns NULL on allocation failure. Reads binary-clean (UTF-8 JSON, no shell
 * quoting needed). */
static char *cli_slurp_stream(FILE *f) {
    size_t cap = CLI_SLURP_CHUNK;
    size_t len = 0;
    char *buf = malloc(cap);
    if (!buf) {
        return NULL;
    }
    char tmp[CLI_SLURP_CHUNK];
    size_t n;
    while ((n = fread(tmp, 1, sizeof(tmp), f)) > 0) {
        if (len + n + 1 > cap) {
            while (len + n + 1 > cap) {
                cap *= 2;
            }
            char *nb = realloc(buf, cap);
            if (!nb) {
                free(buf);
                return NULL;
            }
            buf = nb;
        }
        memcpy(buf + len, tmp, n);
        len += n;
    }
    buf[len] = '\0';
    return buf;
}

/* Slurp a file path into a heap, NUL-terminated string. Caller frees. */
static char *cli_slurp_file(const char *path) {
    FILE *f = fopen(path, "rb");
    if (!f) {
        return NULL;
    }
    char *s = cli_slurp_stream(f);
    (void)fclose(f);
    return s;
}

/* True if the first non-whitespace byte of s is '{' (raw-JSON detection). */
static bool cli_first_nonspace_is_brace(const char *s) {
    while (*s == ' ' || *s == '\t' || *s == '\n' || *s == '\r') {
        s++;
    }
    return *s == '{';
}

static char *main_local_cli_daemon_execute(const char *tool_name, const char *args_json,
                                           bool quiet_requested);

/* A supervised worker runs in the DAEMON's environment, not the requesting
 * client's. The daemon admitted this request under the client's session policy
 * and re-executed us with the canonical repo_path in the args (both daemon
 * spawn paths rewrite it), so the request itself is the worker's workspace
 * scope: repository == session root == allowed root. Without this, a fresh
 * server fell back to the process-wide CBM_ALLOWED_ROOT inherited from whoever
 * started the daemon and refused every admitted session outside it. Returns
 * NULL once scoped, otherwise the reason to fail closed: a worker never indexes
 * under an ambient policy.
 *
 * A repository that cannot be canonicalized (it does not exist) can only have
 * been admitted by a session with no declared boundary, because containment
 * needs a real path. The worker mirrors that with an explicit unrestricted
 * policy - still never the environment fallback - so the pipeline reports the
 * missing repository as the tool error it always was, instead of the
 * supervisor misreading a refused worker as a crash. */
static const char *main_index_worker_scope_request(cbm_mcp_server_t *srv, const char *args_json) {
    char *repo_path = cbm_mcp_get_string_arg(args_json, "repo_path");
    if (!repo_path || !repo_path[0]) {
        free(repo_path);
        return "request names no repo_path";
    }
    char canonical[MAIN_PATH_CAP];
    bool exists = cbm_canonical_path(repo_path, canonical, sizeof(canonical)) != 0;
    const char *scope = exists ? canonical : repo_path;
    bool scoped = cbm_mcp_server_set_session_context(srv, scope, exists ? scope : NULL);
    free(repo_path);
    return scoped ? NULL : "session context could not be installed";
}

int cbm_run_cli(int argc, char **argv, cbm_project_lock_manager_t *project_locks,
                   main_local_maintenance_context_t *maintenance_context) {
    cbm_cli_output_flags_t output_flags;
    char output_error[CBM_SZ_512] = {0};
    if (!cbm_cli_output_flags_parse(&argc, argv, &output_flags, output_error,
                                    sizeof(output_error))) {
        (void)fprintf(stderr, "error: %s\n",
                      output_error[0] ? output_error : "invalid output mode");
        (void)fprintf(stderr, CLI_USAGE);
        return SKIP_ONE;
    }
    cbm_cli_diagnostics_configure(output_flags.quiet_requested, output_flags.verbose_requested);
    if (argc == 1 && argv && (strcmp(argv[0], "--help") == 0 || strcmp(argv[0], "-h") == 0)) {
        (void)fputs(CLI_USAGE, stdout);
        return 0;
    }
    if (argc < MAIN_MIN_ARGC) {
        (void)fprintf(stderr, CLI_USAGE);
        return SKIP_ONE;
    }

    bool raw_json = cli_strip_flag(&argc, argv, "--json");

    /* Supervisor worker role: when this process was spawned as a supervised index
     * worker, run indexing in-process (never re-supervise) and write the result to
     * the given file for the parent to read back. Stripped here so the tool
     * dispatch below sees only the tool name + its args. */
    bool index_worker = cli_strip_flag(&argc, argv, "--index-worker");
    (void)cli_strip_flag_value(&argc, argv, CBM_INDEX_WORKER_BUILD_ARG);
    const char *response_out = cli_strip_flag_value(&argc, argv, "--response-out");
    (void)cli_strip_flag_value(&argc, argv, CBM_INDEX_WORKER_MEMORY_BUDGET_ARG);
    bool worker_single_thread = cli_strip_flag(&argc, argv, CBM_INDEX_WORKER_SINGLE_THREAD_ARG);
    const char *worker_marker = cli_strip_flag_value(&argc, argv, CBM_INDEX_WORKER_MARKER_ARG);
    const char *worker_quarantine =
        cli_strip_flag_value(&argc, argv, CBM_INDEX_WORKER_QUARANTINE_ARG);
    const char *worker_publish_fence =
        cli_strip_flag_value(&argc, argv, CBM_INDEX_WORKER_PUBLISH_FENCE_ARG);
    if (index_worker) {
        /* The graph lives on this process's heaps: SQLite gets heaps of its
         * own here, and only here (cbm_sqlite_dedicated_heap). */
        cbm_sqlite_dedicated_heap(true);
        cbm_memev_process_role("worker");
        /* A full index saturates every core; run it below normal priority so
         * interactive CLI/MCP queries are not starved. Before any indexing
         * thread exists, so they all inherit it. Failure is harmless. */
        if (!cbm_lower_cpu_priority()) {
            cbm_log_info("index.worker.priority", "lowered", "false");
        }
    }
    cbm_index_set_worker_role_options(index_worker, response_out, worker_single_thread,
                                      worker_marker, worker_quarantine,
                                      cbm_index_worker_memory_budget_bytes());
    cbm_index_set_worker_publish_fence(index_worker ? worker_publish_fence : NULL);

    if (argc < MAIN_MIN_ARGC) {
        (void)fprintf(stderr, CLI_USAGE);
        return SKIP_ONE;
    }

    const char *tool_name = argv[0];
    int rem_argc = argc - SKIP_ONE; /* args following the tool name */
    char **rem_argv = argv + SKIP_ONE;

    /* --help / -h : print per-tool help (from the tool's input_schema) and exit
     * before any server work. */
    for (int i = 0; i < rem_argc; i++) {
        if (strcmp(rem_argv[i], "--help") == 0 || strcmp(rem_argv[i], "-h") == 0) {
            if (cbm_cli_print_tool_help(tool_name) != 0) {
                (void)fprintf(stderr, "error: unknown tool '%s'\n", tool_name);
                return SKIP_ONE;
            }
            return 0;
        }
    }

    /* Resolve the JSON arguments. Precedence: --args-file, then raw JSON
     * (back-compat), then --flags, then piped stdin, then empty {}. */
    char *heap_args = NULL; /* freed before return when set */
    const char *args_json = "{}";

    int args_file_idx = -1;
    for (int i = 0; i < rem_argc; i++) {
        if (strcmp(rem_argv[i], "--args-file") == 0) {
            args_file_idx = i;
            break;
        }
    }

    if (args_file_idx >= 0) {
        if (args_file_idx + SKIP_ONE >= rem_argc) {
            (void)fprintf(stderr, "error: --args-file requires a path argument\n");
            return SKIP_ONE;
        }
        const char *path = rem_argv[args_file_idx + SKIP_ONE];
        heap_args = cli_slurp_file(path);
        if (!heap_args) {
            (void)fprintf(stderr, "error: cannot read args file '%s'\n", path);
            return SKIP_ONE;
        }
        args_json = heap_args;
    } else if (rem_argc >= SKIP_ONE && cli_first_nonspace_is_brace(rem_argv[0])) {
        /* raw-JSON back-compat: cli <tool> '{"k":"v"}' (deprecated path). Warn on
         * STDERR only — stdout must stay clean JSON for piping. */
        if (!output_flags.quiet_requested) {
            (void)fprintf(stderr,
                          "warning: passing raw JSON to 'cli %s' is deprecated and "
                          "will be removed in a future release; use flags (run 'cli "
                          "%s --help'), --args-file <path>, or piped stdin.\n",
                          tool_name, tool_name);
        }
        args_json = rem_argv[0];
    } else if (rem_argc >= SKIP_ONE && strncmp(rem_argv[0], "--", 2) == 0) {
        /* flag form: cli <tool> --flag value --bare-bool ... */
        char *err = NULL;
        heap_args = cbm_cli_build_args_json(tool_name, rem_argc, rem_argv, &err);
        if (!heap_args) {
            (void)fprintf(stderr, "error: %s\n", err ? err : "invalid arguments");
            free(err);
            return SKIP_ONE;
        }
        args_json = heap_args;
    } else if (cbm_cli_args_from_stdin_allowed(tool_name, cbm_cli_stdin_kind(0))) {
        /* piped stdin (UTF-8 clean, no shell quoting): cli <tool> < args.json.
         * Gated (#1359): a call complete without arguments must not read a pipe
         * nobody is going to write to or close — see the WHY on the predicate. */
        heap_args = cli_slurp_stream(stdin);
        if (heap_args && heap_args[0]) {
            args_json = heap_args;
        } else {
            free(heap_args);
            heap_args = NULL;
            args_json = "{}";
        }
    }

    bool progress =
        !index_worker && cbm_cli_progress_enabled(output_flags.progress_requested,
                                                  output_flags.quiet_requested, cli_isatty(2) != 0);
    uint64_t progress_started_ms = cbm_now_ms();
    if (progress) {
        cbm_progress_sink_init(stderr);
        cbm_cli_progress_start(stderr, tool_name);
    }

    /* Indexing always executes daemon-side now (the daemon's supervisor
     * spawns and budgets the worker); no local supervision prep remains for
     * one-shot commands. */
    cbm_mcp_server_t *srv = NULL;
    char *result = NULL;
    main_local_cli_mutation_t mutation = {
        .manager = project_locks,
        .feedback = progress ? stderr : NULL,
        .index_worker = index_worker,
    };
    bool maintenance_binding_failed = false;
    bool maintenance_cancelled = false;
    const char *worker_scope_refused = NULL;
    if (!index_worker) {
        result = main_local_cli_daemon_execute(tool_name, args_json, output_flags.quiet_requested);
    } else {
        srv = cbm_mcp_server_new(NULL);
        if (srv) {
            worker_scope_refused = main_index_worker_scope_request(srv, args_json);
        }
        if (srv && !worker_scope_refused) {
            /* The in-process worker is a standalone instance: it may not
             * launch MCP-session background tasks. It receives project_locks
             * from its own process-level coordination setup and therefore
             * owns the mutation lease while it performs the physical write. */
            cbm_mcp_server_set_background_tasks(srv, false);
            if (project_locks) {
                cbm_mcp_server_set_project_mutation_guard(srv, main_local_cli_mutation_begin,
                                                          main_local_cli_mutation_end, &mutation);
                cbm_mcp_server_set_project_mutation_try_guard(srv,
                                                              main_local_cli_mutation_try_begin);
            }
        }
        maintenance_binding_failed = srv && !worker_scope_refused && !maintenance_context;
        if (srv && !worker_scope_refused && maintenance_context) {
            main_local_maintenance_server_bind(maintenance_context, srv);
            result = cbm_mcp_handle_tool(srv, tool_name, args_json);
            /* Unbind under the same mutex used by cancellation before any
             * server teardown. The process-level monitor remains active
             * across all parsing and cleanup, but can no longer race a freed
             * server. */
            main_local_maintenance_server_bind(maintenance_context, NULL);
            maintenance_cancelled = main_local_maintenance_was_cancelled(maintenance_context);
        }
    }
    if (!result) {
        if (worker_scope_refused) {
            (void)fprintf(stderr, "error: request workspace scope invalid: %s\n",
                          worker_scope_refused);
        } else if (maintenance_binding_failed) {
            (void)fprintf(stderr,
                          "error: local %s maintenance cancellation could not bind safely\n",
                          index_worker ? "worker" : "CLI");
        } else if (index_worker) {
            (void)fprintf(stderr, "error: failed to run local worker server\n");
        }
        cbm_mcp_server_free(srv);
        main_local_cli_mutation_release_all(&mutation);
        if (progress) {
            cbm_progress_sink_fini();
            cbm_cli_progress_finish(stderr, tool_name, false, cbm_now_ms() - progress_started_ms);
        }
        free(heap_args);
        return SKIP_ONE;
    }
    int exit_code = 0;

    {
        /* Supervised worker: hand the full result string to the parent via the
         * response file before printing (parent reads it back on a clean exit). */
        const char *ro = cbm_index_worker_response_out();
        if (cbm_index_worker_active()) {
            /* Waste dump + execution counts BEFORE the response: the parent may
             * end the worker as soon as the response file is complete, and the
             * fast exit below skips every at-exit writer anyway. */
            cbm_memev_process_exit();
        }
        bool worker_response_written = false;
        if (ro) {
            FILE *rf = cbm_fopen(ro, "wb");
            if (rf) {
                int write_rc = fputs(result, rf);
                int close_rc = fclose(rf);
                worker_response_written = write_rc >= 0 && close_rc == 0;
            }
        }
        if (raw_json) {
            printf("%s\n", result);
            /* Raw JSON changes presentation only. Preserve a failing process
             * status for MCP tool errors so scripts and activation-driven
             * cancellation cannot be reported as successful work. */
            exit_code = cbm_cli_mcp_result_is_error(result) ? SKIP_ONE : 0;
        } else {
            exit_code = cli_print_mcp_result(result);
        }
        /* One place for both presentations: a gate reading the status must get
         * the same verdict whether or not the caller asked for --json. */
        if (tool_name && strcmp(tool_name, "index_repository") == 0) {
            exit_code = cbm_cli_index_exit_status(result, exit_code);
        }
        exit_code = cbm_cli_exit_status_after_maintenance(exit_code, maintenance_cancelled);
        if (cbm_index_worker_active()) {
            /* The supervisor protocol classifies the PROCESS, not the tool
             * result: a valid MCP error response is a healthy worker outcome.
             * Propagating cli_print_mcp_result's isError exit code made the
             * parent discard that response and falsely report exit_nonzero as
             * "crashed on a file". Fail only when the response transport itself
             * failed. Skip multi-GB teardown; the OS reclaims it at exit. */
            cbm_log_info("index.worker.fast_exit", "action", "_Exit");
            fflush(NULL);
            _Exit(worker_response_written ? 0 : SKIP_ONE);
        }
        free(result);
    }

    cbm_mcp_server_free(srv);
    main_local_cli_mutation_release_all(&mutation);
    if (progress) {
        cbm_progress_sink_fini();
        cbm_cli_progress_finish(stderr, tool_name, exit_code == 0,
                                cbm_now_ms() - progress_started_ms);
    }
    free(heap_args);
    return exit_code;
}

/* ── Help ───────────────────────────────────────────────────────── */

extern void cbm_rust_print_help(const char *version, const char *tools, FILE *out);

static void print_help(void) {
    char *tools = cbm_mcp_tools_help_list();
    cbm_rust_print_help(CBM_VERSION, tools, stdout);
    free(tools);
}

/* ── Main ───────────────────────────────────────────────────────── */

extern void cbm_rust_init_diagnostics(const char *version, bool quiet, bool worker);
extern void cbm_rust_enable_requested_profile(int argc, char **argv);

#ifdef CBM_AS_LIBRARY
/* Called only for the informational role, before any database or parser use. */
const char *cbm_linked_startup_prepare_info(int argc, char **argv);
const char *cbm_linked_startup_prepare_info(int argc, char **argv) {
    cbm_alloc_init();
    cbm_rust_init_diagnostics(CBM_VERSION, true, false);
    cbm_rust_enable_requested_profile(argc, argv);
    return CBM_VERSION;
}

void cbm_linked_startup_print_help(void);
void cbm_linked_startup_print_help(void) {
    print_help();
}
#endif

extern int cbm_rust_handle_subcommand(int argc, char **argv,
                                      cbm_project_lock_manager_t *project_locks,
                                      main_local_maintenance_context_t *maintenance_context,
                                      const char *program, const char *version,
                                      FILE *out, FILE *err, void (*help)(void));

int cbm_entry_handle_subcommand(int argc, char **argv, cbm_project_lock_manager_t *project_locks,
                             main_local_maintenance_context_t *maintenance_context) {
    return cbm_rust_handle_subcommand(argc, argv, project_locks, maintenance_context,
                                      CBM_PROGRAM_NAME, CBM_VERSION, stdout, stderr, print_help);
}

/* Parse --ui= and --port= into a per-field daemon mutation. */
typedef enum {
    MAIN_BUILD_IDENTITY_OK = 0,
    MAIN_BUILD_IDENTITY_INVALID_OUTPUT,
    MAIN_BUILD_IDENTITY_PROCESS_FINGERPRINT,
    MAIN_BUILD_IDENTITY_CACHE_RESOLVE,
    MAIN_BUILD_IDENTITY_CACHE_CANONICALIZE,
    MAIN_BUILD_IDENTITY_CACHE_PRIVATE,
    MAIN_BUILD_IDENTITY_CACHE_ENVIRONMENT,
} main_build_identity_status_t;

extern main_build_identity_status_t cbm_rust_build_identity(
    cbm_daemon_build_identity_t *identity, const char *version, uint32_t protocol_abi,
    char *cache_fingerprint, int (*set_env)(const char *, const char *, int));

main_build_identity_status_t cbm_entry_build_identity(cbm_daemon_build_identity_t *identity) {
    static char cache_fingerprint[CBM_SHA256_HEX_LEN + 1];
    return cbm_rust_build_identity(identity, CBM_VERSION, CBM_DAEMON_RUNTIME_WIRE_ABI,
                                   cache_fingerprint, cbm_setenv);
}

cbm_daemon_ipc_endpoint_t *cbm_entry_daemon_endpoint_new(void) {
    const char *runtime_parent = NULL;
#ifdef CBM_ENABLE_TEST_SEAMS
    /* Product daemon coordination is deliberately account-wide. Product-level
     * lifecycle guards need an isolated rendezvous namespace so they cannot
     * attach to or retire a developer's real daemon while exercising exact
     * start/open/stop behavior. The seam is opt-in at compile time and the
     * detached child inherits the same environment value. */
    char seam_runtime_parent[MAIN_PATH_CAP];
    runtime_parent = cbm_safe_getenv("CBM_TEST_DAEMON_RUNTIME_PARENT", seam_runtime_parent,
                                     sizeof(seam_runtime_parent), NULL);
#endif
    return cbm_daemon_bootstrap_endpoint_new(runtime_parent);
}

extern char *cbm_rust_local_cli_daemon_execute(const char *tool_name, const char *args_json,
                                               bool quiet_requested);
static char *main_local_cli_daemon_execute(const char *tool_name, const char *args_json,
                                           bool quiet_requested) {
    return cbm_rust_local_cli_daemon_execute(tool_name, args_json, quiet_requested);
}

void *cbm_entry_alloc(size_t size);
void *cbm_entry_alloc(size_t size) {
    return malloc(size);
}

void cbm_entry_free(void *memory);
void cbm_entry_free(void *memory) {
    free(memory);
}

enum { MAIN_DAEMON_CTL_UI_READY_TIMEOUT_MS = 30000 };

uint32_t cbm_entry_daemon_ui_ready_timeout_ms(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    char timeout_text[32];
    const char *configured = cbm_safe_getenv("CBM_TEST_DAEMON_UI_READY_TIMEOUT_MS", timeout_text,
                                             sizeof(timeout_text), NULL);
    if (configured) {
        char *end = NULL;
        errno = 0;
        unsigned long parsed = strtoul(configured, &end, 10);
        if (errno == 0 && end && *end == '\0' && parsed >= 50UL &&
            parsed <= MAIN_DAEMON_CTL_UI_READY_TIMEOUT_MS) {
            return (uint32_t)parsed;
        }
    }
#endif
    return MAIN_DAEMON_CTL_UI_READY_TIMEOUT_MS;
}

bool cbm_entry_browser_test_marker(const char *url);
bool cbm_entry_browser_test_marker(const char *url) {
#ifdef CBM_ENABLE_TEST_SEAMS
    char marker_path[MAIN_PATH_CAP];
    if (cbm_safe_getenv("CBM_TEST_DAEMON_OPEN_MARKER", marker_path, sizeof(marker_path), NULL)) {
        FILE *marker = cbm_fopen(marker_path, "wb");
        bool opened = marker && fwrite(url, 1, strlen(url), marker) == strlen(url);
        if (marker && fclose(marker) != 0) {
            opened = false;
        }
        if (!opened) {
            (void)fprintf(stderr, "hint: could not record the test browser request\n");
        }
        return true;
    }
#endif
    (void)url;
    return false;
}

/* Ask the daemon to enable the UI on `port`; true when it accepted.
 *
 * The seam below forces the refusal that the caller must survive. Reproducing it
 * for real needs a machine loaded enough to miss a bounded handshake, which is
 * not a state a test can ask for; it is COMPILED OUT of ordinary builds (see
 * TEST_SEAMS in Makefile.cbm). */
bool cbm_entry_daemon_ctl_apply_ui_config(cbm_daemon_runtime_client_t *client,
                                            uint8_t update_mask, int port, uint32_t timeout_ms) {
#ifdef CBM_ENABLE_TEST_SEAMS
    char forced[8];
    if (cbm_safe_getenv("CBM_TEST_DAEMON_UI_CONFIG_REFUSED", forced, sizeof(forced), NULL) &&
        forced[0] == '1') {
        return false;
    }
#endif
    return cbm_daemon_application_client_set_ui_config(
               client, update_mask, true, port, timeout_ms) == CBM_DAEMON_RUNTIME_APPLICATION_OK;
}

extern int cbm_rust_entry_main(int argc, char **argv);

const char *cbm_entry_version(void);
const char *cbm_entry_version(void) {
    return CBM_VERSION;
}

#ifdef CBM_AS_LIBRARY
int cbm_c_main(int argc, char **argv);
int cbm_c_main(int argc, char **argv) {
#else
int main(int argc, char **argv) {
#endif
    return cbm_rust_entry_main(argc, argv);
}

int cbm_entry_run_role(int argc, char **argv, cbm_daemon_process_role_t role, uint32_t parent);
extern int cbm_rust_run_role(int argc, char **argv, cbm_daemon_process_role_t role,
                             uint32_t parent, main_local_maintenance_context_t *maintenance,
                             FILE *in, FILE *out, FILE *err, size_t watchdog_stack);
int cbm_entry_run_role(int argc, char **argv, cbm_daemon_process_role_t role, uint32_t parent) {
    main_local_maintenance_context_t maintenance;
    return cbm_rust_run_role(argc, argv, role, parent, &maintenance, stdin, stdout, stderr,
                             PARENT_WATCHDOG_STACK_SIZE);
}

void cbm_entry_hook_build_seam(cbm_daemon_process_role_t role, cbm_daemon_build_identity_t *identity);
void cbm_entry_hook_build_seam(cbm_daemon_process_role_t role, cbm_daemon_build_identity_t *identity) {
#ifdef CBM_ENABLE_TEST_SEAMS
    static char seam_hook_build[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];
    const char *seam_forced_build = cbm_safe_getenv("CBM_TEST_HOOK_CLIENT_BUILD", seam_hook_build,
                                                    sizeof(seam_hook_build), NULL);
    if (role == CBM_DAEMON_PROCESS_HOOK_CLIENT && seam_forced_build && seam_forced_build[0]) {
        identity->build_fingerprint = seam_hook_build;
    }
#else
    (void)role;
    (void)identity;
#endif
}

#ifndef _WIN32
bool cbm_entry_worker_test_descendant(void);
bool cbm_entry_worker_test_descendant(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    return worker_start_watchdog_test_descendant();
#else
    return true;
#endif
}
#endif
