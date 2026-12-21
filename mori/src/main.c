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
 * per-account daemon. One-shot CLI tool calls go through the same daemon and
 * start one for the length of the command when none runs. Only supervised
 * index workers run a server in-process.
 */
#ifdef _WIN32
/* winsock2 must precede every project header that can transitively include
 * windows.h, otherwise the legacy winsock declarations conflict. */
#include <winsock2.h>
#include <ws2tcpip.h>
#endif
#include <stddef.h>
#include "cbm.h"
#include "daemon/application.h"
#include "daemon/bootstrap.h"
#include "daemon/frontend.h"
#include "daemon/host.h"
#include "daemon/ipc.h"
#include "daemon/project_lock.h"
#include "daemon/version_cohort.h"
#include "mcp/mcp.h"
#include "foundation/constants.h"

enum {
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

#include "foundation/platform.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/sha256.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#ifndef _WIN32
#include <fcntl.h>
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

/* Keep these ABI assertions in sync with entry/mutation.rs: both files state
 * the same offsets, ends and sizes. Each compiler checks only its own struct.
 * A size rounds up to the alignment, so a bool added after the last field of
 * the mutation or maintenance struct changes no number here. ABI_END names
 * the last field: move it when you add one, and add the field to mutation.rs,
 * where the build stops until its assertions name every field. */
#define ABI_PTR sizeof(void *)
#define ABI_ALIGN _Alignof(void *)
#define ABI_ROUND(n, a) (((n) + (a) - 1) / (a) * (a))
#define ABI_FIELD(type, field, offset) _Static_assert(offsetof(type, field) == (offset), #field)
#define ABI_END(type, field, end) \
    _Static_assert(offsetof(type, field) + sizeof(((type *)0)->field) == (end), #field " end")
#define ABI_TYPE(type, size, align) \
    _Static_assert(sizeof(type) == (size), #type " size"); \
    _Static_assert(_Alignof(type) == (align), #type " alignment")
ABI_TYPE(main_local_cli_lease_t, 3 * ABI_PTR, ABI_ALIGN);
ABI_FIELD(main_local_cli_lease_t, project, 0);
ABI_FIELD(main_local_cli_lease_t, lease, ABI_PTR);
ABI_FIELD(main_local_cli_lease_t, next, 2 * ABI_PTR);
ABI_TYPE(main_local_cli_mutation_t, ABI_ROUND(3 * ABI_PTR + 2, ABI_ALIGN), ABI_ALIGN);
ABI_FIELD(main_local_cli_mutation_t, manager, 0);
ABI_FIELD(main_local_cli_mutation_t, leases, ABI_PTR);
ABI_FIELD(main_local_cli_mutation_t, feedback, 2 * ABI_PTR);
ABI_FIELD(main_local_cli_mutation_t, index_worker, 3 * ABI_PTR);
ABI_FIELD(main_local_cli_mutation_t, waiting_reported, 3 * ABI_PTR + 1);
ABI_END(main_local_cli_mutation_t, waiting_reported, 3 * ABI_PTR + 2);
#ifdef _WIN32
ABI_TYPE(CRITICAL_SECTION, 4 * ABI_PTR + 8, ABI_ALIGN);
ABI_FIELD(CRITICAL_SECTION, DebugInfo, 0);
ABI_FIELD(CRITICAL_SECTION, LockCount, ABI_PTR);
ABI_FIELD(CRITICAL_SECTION, RecursionCount, ABI_PTR + 4);
ABI_FIELD(CRITICAL_SECTION, OwningThread, ABI_PTR + 8);
ABI_FIELD(CRITICAL_SECTION, LockSemaphore, 2 * ABI_PTR + 8);
ABI_FIELD(CRITICAL_SECTION, SpinCount, 3 * ABI_PTR + 8);
ABI_TYPE(cbm_mutex_t, sizeof(CRITICAL_SECTION), _Alignof(CRITICAL_SECTION));
ABI_FIELD(cbm_mutex_t, cs, 0);
#else
ABI_TYPE(cbm_mutex_t, sizeof(pthread_mutex_t), _Alignof(pthread_mutex_t));
ABI_FIELD(cbm_mutex_t, mtx, 0);
#endif
#define ABI_SERVER ABI_ROUND(sizeof(cbm_mutex_t), ABI_ALIGN)
#define ABI_MAINT_ALIGN (_Alignof(cbm_mutex_t) > ABI_ALIGN ? _Alignof(cbm_mutex_t) : ABI_ALIGN)
ABI_TYPE(main_local_maintenance_context_t,
         ABI_ROUND(ABI_SERVER + ABI_PTR + 1, ABI_MAINT_ALIGN), ABI_MAINT_ALIGN);
ABI_FIELD(main_local_maintenance_context_t, mutex, 0);
ABI_FIELD(main_local_maintenance_context_t, server, ABI_SERVER);
ABI_FIELD(main_local_maintenance_context_t, maintenance_cancelled, ABI_SERVER + ABI_PTR);
ABI_END(main_local_maintenance_context_t, maintenance_cancelled, ABI_SERVER + ABI_PTR + 1);
#undef ABI_MAINT_ALIGN
#undef ABI_SERVER
#undef ABI_TYPE
#undef ABI_END
#undef ABI_FIELD
#undef ABI_ROUND
#undef ABI_ALIGN
#undef ABI_PTR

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

/* ── Help ───────────────────────────────────────────────────────── */

extern void cbm_rust_print_help(const char *version, const char *tools, FILE *out);

static void print_help(void) {
    char *tools = cbm_mcp_tools_help_list();
    cbm_rust_print_help(CBM_VERSION, tools, stdout);
    free(tools);
}

/* ── Main ───────────────────────────────────────────────────────── */

#ifdef CBM_AS_LIBRARY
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

void cbm_entry_daemon_endpoint_free(cbm_daemon_ipc_endpoint_t *endpoint);
void cbm_entry_daemon_endpoint_free(cbm_daemon_ipc_endpoint_t *endpoint) {
    cbm_daemon_ipc_endpoint_free(endpoint);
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
bool cbm_entry_daemon_ui_config_refused(void);
bool cbm_entry_daemon_ui_config_refused(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    char forced[8];
    if (cbm_safe_getenv("CBM_TEST_DAEMON_UI_CONFIG_REFUSED", forced, sizeof(forced), NULL) &&
        forced[0] == '1') {
        return true;
    }
#endif
    return false;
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
