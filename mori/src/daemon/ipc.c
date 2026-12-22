/*
 * ipc.c — Authenticated, owner-scoped local transport for the CBM daemon.
 */
#include "daemon/ipc.h"
#include "foundation/sanitized.h"
#include "daemon/ipc_codec.h"
#include "daemon/ipc_internal.h"

#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/log.h"
#include "foundation/macos_acl.h"
#include "foundation/platform.h"
#include "foundation/private_file_lock_internal.h"
#include "foundation/sha256.h"

#include <errno.h>
#include <limits.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if defined(__linux__)
#include <sys/vfs.h>
#endif

enum {
    CBM_DAEMON_IPC_SEND_TIMEOUT_MS = 5000,
    CBM_DAEMON_IPC_PATH_CAP = 4096,
    CBM_DAEMON_IPC_RETRY_INTERVAL_MS = 10,
    CBM_DAEMON_IPC_COORDINATION_CLEANUP_MS = 500,
    CBM_DAEMON_IPC_RELEASE_ERROR = -1,
    CBM_DAEMON_IPC_RELEASE_COMPLETE = 1,
};

/* Last private-namespace validation refusal, set at the exact failing check.
 * A bare "cache-private" status is undiagnosable in the field; the refusal
 * names the object and rule instead. Last-writer-wins, diagnostic only. */
static char ipc_validation_detail_buffer[384];

static void ipc_validation_detail_set(const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    (void)vsnprintf(ipc_validation_detail_buffer, sizeof(ipc_validation_detail_buffer), format,
                    arguments);
    va_end(arguments);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_daemon_ipc_set_validation_detail_for_testing(const char *detail) {
    (void)snprintf(ipc_validation_detail_buffer, sizeof(ipc_validation_detail_buffer), "%s",
                   detail ? detail : "");
}
#endif

const char *cbm_daemon_ipc_validation_detail(void) {
    return ipc_validation_detail_buffer;
}

/* #1717: a cache root on a network filesystem (a shared HPC home, an NFS or
 * SMB mount) is ACCEPTED -- this is advice, never a refusal. SQLite's WAL mode
 * relies on shared-memory locking that network filesystems do not provide
 * reliably, so indexes there can be slow or corrupt. Detection is statfs
 * f_type, Linux only; other platforms never warn. */
static const char *ipc_network_fs_name(unsigned long magic) {
    static const struct {
        unsigned long magic;
        const char *name;
    } kinds[] = {
        {0x6969UL, "NFS"},        {0xFF534D42UL, "CIFS"}, {0xFE534D42UL, "SMB2"},
        {0x0BD00BD0UL, "Lustre"}, {0x47504653UL, "GPFS"},
    };
    for (size_t index = 0; index < sizeof(kinds) / sizeof(kinds[0]); index++) {
        if (kinds[index].magic == magic) {
            return kinds[index].name;
        }
    }
    return NULL;
}

static atomic_bool g_ipc_network_cache_warned;
#ifdef CBM_ENABLE_TEST_SEAMS
static bool g_ipc_fs_magic_override_active;
static unsigned long g_ipc_fs_magic_override;
void cbm_daemon_ipc_set_fs_magic_for_test(bool active, unsigned long magic) {
    g_ipc_fs_magic_override_active = active;
    g_ipc_fs_magic_override = magic;
    atomic_store(&g_ipc_network_cache_warned, false);
}
#endif

static bool ipc_path_fs_magic(const char *path, unsigned long *magic_out) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (g_ipc_fs_magic_override_active) {
        *magic_out = g_ipc_fs_magic_override;
        return true;
    }
#endif
#if defined(__linux__)
    struct statfs status;
    if (statfs(path, &status) != 0) {
        return false;
    }
    /* f_type is a signed word on some ABIs; the magics are 32-bit. */
    *magic_out = (unsigned long)status.f_type & 0xFFFFFFFFUL;
    return true;
#else
    (void)path;
    (void)magic_out;
    return false;
#endif
}

bool cbm_daemon_ipc_warn_if_network_cache_root(const char *cache_root) {
    unsigned long magic = 0;
    const char *kind = NULL;
    if (!cache_root || !cache_root[0] || !ipc_path_fs_magic(cache_root, &magic) ||
        !(kind = ipc_network_fs_name(magic))) {
        return false;
    }
    if (atomic_exchange(&g_ipc_network_cache_warned, true)) {
        return false; /* one warning per process */
    }
    cbm_log_warn("daemon.cache_root_network_fs", "path", cache_root, "fs", kind, "reason",
                 "sqlite_wal_unreliable_on_network_fs", "hint",
                 "set CBM_CACHE_DIR to local storage (docs/CONFIGURATION.md)");
    return true;
}

static cbm_daemon_ipc_listen_failure_t ipc_listen_failure;

static void ipc_listen_failure_reset(void) {
    memset(&ipc_listen_failure, 0, sizeof(ipc_listen_failure));
}

/* Record and log one listener failure. `name` is an artifact inside the
 * endpoint's runtime directory, "" for the directory itself, or NULL when
 * the stage has no path. The log line names the errno symbolically and the
 * full path, so `daemon.ipc.listen_failed stage=pending_publication` alone
 * (the whole trace #1828's reporter had) can no longer happen. */
static void ipc_listen_failed(const char *runtime_dir, const char *stage, int errno_value,
                              const char *name) {
    ipc_listen_failure_reset();
    (void)snprintf(ipc_listen_failure.stage, sizeof(ipc_listen_failure.stage), "%s",
                   stage ? stage : "");
    ipc_listen_failure.errno_value = errno_value;
    if (runtime_dir && name) {
        int written = name[0] ? snprintf(ipc_listen_failure.path, sizeof(ipc_listen_failure.path),
                                         "%s/%s", runtime_dir, name)
                              : snprintf(ipc_listen_failure.path, sizeof(ipc_listen_failure.path),
                                         "%s", runtime_dir);
        if (written <= 0 || written >= (int)sizeof(ipc_listen_failure.path)) {
            ipc_listen_failure.path[0] = '\0';
        }
    }
    const char *errno_name = errno_value != 0 ? cbm_errno_name(errno_value) : NULL;
    if (errno_name && ipc_listen_failure.path[0]) {
        cbm_log_error("daemon.ipc.listen_failed", "stage", stage, "errno", errno_name, "path",
                      ipc_listen_failure.path);
    } else if (errno_name) {
        cbm_log_error("daemon.ipc.listen_failed", "stage", stage, "errno", errno_name);
    } else if (ipc_listen_failure.path[0]) {
        cbm_log_error("daemon.ipc.listen_failed", "stage", stage, "path", ipc_listen_failure.path);
    } else {
        cbm_log_error("daemon.ipc.listen_failed", "stage", stage);
    }
}

bool cbm_daemon_ipc_listen_failure_detail(cbm_daemon_ipc_listen_failure_t *out) {
    if (!out) {
        return false;
    }
    *out = ipc_listen_failure;
    return ipc_listen_failure.stage[0] != '\0';
}

static bool instance_key_valid(const char *key) {
    return key && strnlen(key, CBM_DAEMON_KEY_SIZE) == CBM_DAEMON_KEY_SIZE - 1U &&
           mori_ipc_instance_key_valid((const uint8_t *)key);
}

static char *string_copy(const char *value) {
    if (!value) {
        return NULL;
    }
    size_t length = strlen(value);
    char *copy = malloc(length + 1);
    if (copy) {
        memcpy(copy, value, length + 1);
    }
    return copy;
}

static char *string_format(const char *format, ...) {
    va_list args;
    va_start(args, format);
    va_list measure;
    va_copy(measure, args);
    int needed = vsnprintf(NULL, 0, format, measure);
    va_end(measure);
    if (needed < 0) {
        va_end(args);
        return NULL;
    }
    char *result = malloc((size_t)needed + 1);
    if (!result || vsnprintf(result, (size_t)needed + 1, format, args) != needed) {
        free(result);
        result = NULL;
    }
    va_end(args);
    return result;
}

static cbm_daemon_ipc_posix_publication_hook_fn g_posix_publication_hook_for_test;
static void *g_posix_publication_hook_context_for_test;

void cbm_daemon_ipc_posix_publication_hook_set_for_test(
    cbm_daemon_ipc_posix_publication_hook_fn hook, void *context) {
    g_posix_publication_hook_context_for_test = context;
    g_posix_publication_hook_for_test = hook;
}

static atomic_int g_posix_record_write_failure_errno_for_test;

void cbm_daemon_ipc_posix_record_write_failure_set_for_test(int errno_value) {
    atomic_store_explicit(&g_posix_record_write_failure_errno_for_test, errno_value,
                          memory_order_release);
}

#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stddef.h>
#if !defined(__linux__)
#include <pwd.h>
#endif
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#ifdef __FreeBSD__
#include <sys/ucred.h>
#endif
#include <time.h>
#include <unistd.h>
#if defined(__linux__)
#include <sys/vfs.h>
#endif

#ifndef O_CLOEXEC
#define O_CLOEXEC 0
#endif
#ifndef O_DIRECTORY
#define O_DIRECTORY 0
#endif
#ifndef O_NOFOLLOW
#define O_NOFOLLOW 0
#endif
#ifndef AT_SYMLINK_NOFOLLOW
#define AT_SYMLINK_NOFOLLOW 0
#endif

enum {
    POSIX_SOCKET_RECORD_MAGIC_SIZE = 8,
    POSIX_SOCKET_IDENTITY_DEVICE_OFFSET = POSIX_SOCKET_RECORD_MAGIC_SIZE,
    POSIX_SOCKET_IDENTITY_INODE_OFFSET = POSIX_SOCKET_IDENTITY_DEVICE_OFFSET + 8,
    POSIX_SOCKET_IDENTITY_CTIME_SECONDS_OFFSET = POSIX_SOCKET_IDENTITY_INODE_OFFSET + 8,
    POSIX_SOCKET_IDENTITY_CTIME_NANOSECONDS_OFFSET = POSIX_SOCKET_IDENTITY_CTIME_SECONDS_OFFSET + 8,
    POSIX_SOCKET_IDENTITY_RESERVED_OFFSET = POSIX_SOCKET_IDENTITY_CTIME_NANOSECONDS_OFFSET + 4,
    POSIX_SOCKET_ANCHOR_NAME_OFFSET = POSIX_SOCKET_IDENTITY_RESERVED_OFFSET + 4,
    POSIX_SOCKET_ANCHOR_NAME_CAP = 64,
    POSIX_SOCKET_RECORD_SIZE = POSIX_SOCKET_ANCHOR_NAME_OFFSET + POSIX_SOCKET_ANCHOR_NAME_CAP,
};

static const uint8_t POSIX_SOCKET_MARKER_MAGIC[POSIX_SOCKET_RECORD_MAGIC_SIZE] = {
    'C', 'B', 'M', 'S', 'O', 'C', 2, 0,
};

static const uint8_t POSIX_SOCKET_PENDING_MAGIC[POSIX_SOCKET_RECORD_MAGIC_SIZE] = {
    'C', 'B', 'M', 'P', 'E', 'N', 1, 0,
};

typedef struct {
    dev_t device;
    ino_t inode;
    int64_t ctime_seconds;
    uint32_t ctime_nanoseconds;
} posix_socket_identity_t;

typedef struct {
    posix_socket_identity_t identity;
    char anchor_name[POSIX_SOCKET_ANCHOR_NAME_CAP];
} posix_socket_record_t;

static void posix_publication_stage_reached(cbm_daemon_ipc_posix_publication_stage_t stage) {
    cbm_daemon_ipc_posix_publication_hook_fn hook = g_posix_publication_hook_for_test;
    if (hook) {
        hook(stage, g_posix_publication_hook_context_for_test);
    }
}

static void posix_record_publication_stage_reached(
    const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE], bool linked) {
    cbm_daemon_ipc_posix_publication_stage_t stage;
    if (memcmp(magic, POSIX_SOCKET_PENDING_MAGIC, POSIX_SOCKET_RECORD_MAGIC_SIZE) == 0) {
        stage = linked ? CBM_DAEMON_IPC_POSIX_PUBLICATION_PENDING_RECORD_LINKED
                       : CBM_DAEMON_IPC_POSIX_PUBLICATION_PENDING_TEMP_SYNCED;
    } else if (memcmp(magic, POSIX_SOCKET_MARKER_MAGIC, POSIX_SOCKET_RECORD_MAGIC_SIZE) == 0) {
        stage = linked ? CBM_DAEMON_IPC_POSIX_PUBLICATION_MARKER_RECORD_LINKED
                       : CBM_DAEMON_IPC_POSIX_PUBLICATION_MARKER_TEMP_SYNCED;
    } else {
        return;
    }
    posix_publication_stage_reached(stage);
}

struct cbm_daemon_ipc_endpoint {
    char *runtime_dir;
    char *address;
    char *socket_name;
    char *socket_anchor_address;
    char *socket_anchor_name;
    char *socket_identity_name;
    char *socket_pending_name;
    char *lock_name;
    char *startup_v2_lock_name;
    char *lifetime_lock_name;
    int dir_fd;
    dev_t dir_device;
    ino_t dir_inode;
};

struct cbm_daemon_ipc_lifetime_reservation {
    int fd;
    struct process_lock_entry *process_entry;
    pid_t owner_pid;
};

struct cbm_daemon_ipc_listener {
    int fd;
    int dir_fd;
    char *runtime_dir;
    dev_t dir_device;
    ino_t dir_inode;
    char *address;
    char *socket_name;
    char *socket_anchor_name;
    char *socket_identity_name;
    char *socket_pending_name;
    posix_socket_identity_t socket_identity;
    dev_t identity_device;
    ino_t identity_inode;
    pid_t owner_pid;
    cbm_daemon_ipc_lifetime_reservation_t *lifetime_reservation;
    cbm_daemon_ipc_participant_guard_t *participant_guard;
};

struct cbm_daemon_ipc_connection {
    int fd;
    atomic_bool poisoned;
};

typedef struct process_lock_entry {
    dev_t directory_device;
    ino_t directory_inode;
    char *lock_name;
    bool shared;
    struct process_lock_entry *next;
} process_lock_entry_t;

struct cbm_daemon_ipc_startup_lock {
    int startup_v2_fd;
    process_lock_entry_t *startup_v2_process_entry;
    int legacy_fd;
    process_lock_entry_t *legacy_process_entry;
    cbm_daemon_ipc_endpoint_t *endpoint_snapshot;
    pid_t owner_pid;
    bool prepared;
};

struct cbm_daemon_ipc_local_transition {
    int startup_v2_fd;
    process_lock_entry_t *startup_v2_process_entry;
    int legacy_fd;
    process_lock_entry_t *legacy_process_entry;
    const cbm_daemon_ipc_endpoint_t *endpoint;
    pid_t owner_pid;
    bool sealed;
    bool work_begun;
};

struct cbm_daemon_ipc_participant_guard {
    int legacy_fd;
    process_lock_entry_t *legacy_process_entry;
    pid_t owner_pid;
};

static pthread_mutex_t process_locks_mutex = PTHREAD_MUTEX_INITIALIZER;
static process_lock_entry_t *process_locks;

static bool posix_socket_status_secure_transport(const struct stat *status);

static int process_lock_claim_mode(const cbm_daemon_ipc_endpoint_t *endpoint, const char *lock_name,
                                   bool shared, process_lock_entry_t **entry_out) {
    *entry_out = NULL;
    if (!endpoint || !lock_name || pthread_mutex_lock(&process_locks_mutex) != 0) {
        return -1;
    }
    for (process_lock_entry_t *entry = process_locks; entry; entry = entry->next) {
        if (entry->directory_device == endpoint->dir_device &&
            entry->directory_inode == endpoint->dir_inode &&
            strcmp(entry->lock_name, lock_name) == 0 && (!shared || !entry->shared)) {
            (void)pthread_mutex_unlock(&process_locks_mutex);
            return 0;
        }
    }
    process_lock_entry_t *entry = calloc(1, sizeof(*entry));
    if (entry) {
        entry->lock_name = string_copy(lock_name);
    }
    if (!entry || !entry->lock_name) {
        free(entry);
        (void)pthread_mutex_unlock(&process_locks_mutex);
        return -1;
    }
    entry->directory_device = endpoint->dir_device;
    entry->directory_inode = endpoint->dir_inode;
    entry->shared = shared;
    entry->next = process_locks;
    process_locks = entry;
    *entry_out = entry;
    (void)pthread_mutex_unlock(&process_locks_mutex);
    return 1;
}

static int process_lock_claim(const cbm_daemon_ipc_endpoint_t *endpoint, const char *lock_name,
                              process_lock_entry_t **entry_out) {
    return process_lock_claim_mode(endpoint, lock_name, false, entry_out);
}

static void process_lock_unclaim(process_lock_entry_t *claimed) {
    if (!claimed || pthread_mutex_lock(&process_locks_mutex) != 0) {
        return;
    }
    process_lock_entry_t **cursor = &process_locks;
    while (*cursor && *cursor != claimed) {
        cursor = &(*cursor)->next;
    }
    if (*cursor) {
        *cursor = claimed->next;
        free(claimed->lock_name);
        free(claimed);
    }
    (void)pthread_mutex_unlock(&process_locks_mutex);
}

static int process_lock_is_claimed(const cbm_daemon_ipc_endpoint_t *endpoint,
                                   const char *lock_name) {
    if (!endpoint || !lock_name || pthread_mutex_lock(&process_locks_mutex) != 0) {
        return -1;
    }
    int claimed = 0;
    for (process_lock_entry_t *entry = process_locks; entry; entry = entry->next) {
        if (entry->directory_device == endpoint->dir_device &&
            entry->directory_inode == endpoint->dir_inode &&
            strcmp(entry->lock_name, lock_name) == 0) {
            claimed = 1;
            break;
        }
    }
    (void)pthread_mutex_unlock(&process_locks_mutex);
    return claimed;
}

static uint64_t ipc_now_ms(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) {
        return 0;
    }
    return (uint64_t)now.tv_sec * 1000U + (uint64_t)now.tv_nsec / 1000000U;
}

static uint64_t ipc_deadline_after(uint32_t timeout_ms) {
    if (timeout_ms == CBM_DAEMON_IPC_WAIT_FOREVER) {
        return UINT64_MAX;
    }
    return ipc_now_ms() + (uint64_t)timeout_ms;
}

static _Noreturn void ipc_coordination_cleanup_fail_stop(const char *component) {
    cbm_log_error("daemon.forced_shutdown", "component", component, "action",
                  "coordination_cleanup");
    (void)fflush(stdout);
    (void)fflush(stderr);
    _exit(EXIT_FAILURE);
}

static void ipc_startup_lock_release_complete(cbm_daemon_ipc_startup_lock_t **lock_io) {
    uint64_t deadline = ipc_deadline_after(CBM_DAEMON_IPC_COORDINATION_CLEANUP_MS);
    while (lock_io && *lock_io) {
        (void)cbm_daemon_ipc_startup_lock_release(lock_io);
        if (!*lock_io) {
            return;
        }
        if (ipc_now_ms() >= deadline) {
            ipc_coordination_cleanup_fail_stop("startup_lock_cleanup");
        }
        cbm_usleep(1000);
    }
}

static void ipc_participant_guard_release_complete(cbm_daemon_ipc_participant_guard_t **guard_io) {
    uint64_t deadline = ipc_deadline_after(CBM_DAEMON_IPC_COORDINATION_CLEANUP_MS);
    while (guard_io && *guard_io) {
        (void)cbm_daemon_ipc_participant_guard_release(guard_io);
        if (!*guard_io) {
            return;
        }
        if (ipc_now_ms() >= deadline) {
            ipc_coordination_cleanup_fail_stop("participant_guard_cleanup");
        }
        cbm_usleep(1000);
    }
}

static int deadline_remaining_ms(uint64_t deadline_ms) {
    uint64_t now_ms = ipc_now_ms();
    if (now_ms >= deadline_ms) {
        return 0;
    }
    uint64_t remaining = deadline_ms - now_ms;
    return remaining > (uint64_t)INT_MAX ? INT_MAX : (int)remaining;
}

static bool ipc_retry_pause(uint64_t deadline_ms) {
    int remaining_ms = deadline_remaining_ms(deadline_ms);
    if (remaining_ms <= 0) {
        return false;
    }
    int pause_ms = remaining_ms < CBM_DAEMON_IPC_RETRY_INTERVAL_MS
                       ? remaining_ms
                       : CBM_DAEMON_IPC_RETRY_INTERVAL_MS;
    struct timespec pause = {
        .tv_sec = 0,
        .tv_nsec = (long)pause_ms * 1000000L,
    };
    while (nanosleep(&pause, &pause) != 0 && errno == EINTR) {}
    return true;
}

static bool fd_set_cloexec(int fd) {
    int flags = fcntl(fd, F_GETFD);
    return flags >= 0 && fcntl(fd, F_SETFD, flags | FD_CLOEXEC) == 0;
}

static bool fd_set_nonblocking(int fd) {
    int flags = fcntl(fd, F_GETFL);
    return flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0;
}

static bool socket_disable_sigpipe(int fd) {
#ifdef SO_NOSIGPIPE
    int enabled = 1;
    return setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &enabled, sizeof(enabled)) == 0;
#else
    (void)fd;
    return true;
#endif
}

static int local_socket_new(void) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    if (!fd_set_cloexec(fd) || !fd_set_nonblocking(fd) || !socket_disable_sigpipe(fd)) {
        (void)close(fd);
        return -1;
    }
    return fd;
}

/* Keep the only raw connect call at a sockaddr_un-typed boundary so the
 * security audit can count and review the complete local IPC surface. */
static int local_socket_connect(int fd, const struct sockaddr_un *address,
                                socklen_t address_length) {
    return connect(fd, (const struct sockaddr *)address, address_length);
}

static bool unix_address_set(struct sockaddr_un *address, const char *path, socklen_t *length_out) {
    if (!address || !path || !length_out) {
        return false;
    }
    size_t path_length = strlen(path);
    if (path_length == 0 || path_length >= sizeof(address->sun_path)) {
        return false;
    }
    memset(address, 0, sizeof(*address));
    address->sun_family = AF_UNIX;
    memcpy(address->sun_path, path, path_length + 1);
    socklen_t address_length =
        (socklen_t)(offsetof(struct sockaddr_un, sun_path) + path_length + 1);
#if defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    address->sun_len = (uint8_t)address_length;
#endif
    *length_out = address_length;
    return true;
}

static bool runtime_parent_valid(const char *path) {
    struct stat status;
    return path && path[0] != '\0' && lstat(path, &status) == 0 && S_ISDIR(status.st_mode);
}

static bool private_runtime_snapshot(int fd, const char *path, bool require_empty_acl,
                                     struct stat *status_out) {
    struct stat by_handle;
    struct stat by_path;
    bool valid = fd >= 0 && path && path[0] != '\0' && fstat(fd, &by_handle) == 0 &&
                 lstat(path, &by_path) == 0 && S_ISDIR(by_handle.st_mode) &&
                 S_ISDIR(by_path.st_mode) && by_handle.st_uid == geteuid() &&
                 by_path.st_uid == geteuid() && (by_handle.st_mode & 07777) == 0700 &&
                 (by_path.st_mode & 07777) == 0700 && by_handle.st_dev == by_path.st_dev &&
                 by_handle.st_ino == by_path.st_ino &&
                 (!require_empty_acl || cbm_macos_extended_acl_fd_is_empty(fd));
    if (valid && status_out) {
        *status_out = by_handle;
    }
    return valid;
}

static int private_directory_tree_open(const char *directory_path);

static bool private_runtime_open(const char *path, int *fd_out, dev_t *device_out,
                                 ino_t *inode_out) {
    if (!path || !fd_out || !device_out || !inode_out) {
        return false;
    }

    int fd = private_directory_tree_open(path);
    if (fd < 0) {
        return false;
    }

    struct stat before;
    bool secured = private_runtime_snapshot(fd, path, true, &before);
    if (!secured) {
        (void)close(fd);
        return false;
    }
    *fd_out = fd;
    *device_out = before.st_dev;
    *inode_out = before.st_ino;
    return true;
}

static bool endpoint_runtime_still_valid(const cbm_daemon_ipc_endpoint_t *endpoint) {
    if (!endpoint || endpoint->dir_fd < 0) {
        return false;
    }
    struct stat current;
    return private_runtime_snapshot(endpoint->dir_fd, endpoint->runtime_dir, true, &current) &&
           current.st_dev == endpoint->dir_device && current.st_ino == endpoint->dir_inode;
}

static bool private_regular_file_snapshot(int directory_fd, const char *base_name, int fd,
                                          nlink_t expected_links, struct stat *status_out) {
    struct stat by_handle;
    struct stat by_path;
    bool valid = directory_fd >= 0 && base_name && base_name[0] != '\0' && fd >= 0 &&
                 fstat(fd, &by_handle) == 0 &&
                 fstatat(directory_fd, base_name, &by_path, AT_SYMLINK_NOFOLLOW) == 0 &&
                 S_ISREG(by_handle.st_mode) && S_ISREG(by_path.st_mode) &&
                 by_handle.st_uid == geteuid() && by_path.st_uid == geteuid() &&
                 by_handle.st_nlink == expected_links && by_path.st_nlink == expected_links &&
                 (by_handle.st_mode & 07777) == 0600 && (by_path.st_mode & 07777) == 0600 &&
                 by_handle.st_dev == by_path.st_dev && by_handle.st_ino == by_path.st_ino &&
                 cbm_macos_extended_acl_fd_is_empty(directory_fd) &&
                 cbm_macos_extended_acl_fd_is_empty(fd);
    if (valid && status_out) {
        *status_out = by_handle;
    }
    return valid;
}

static bool private_regular_file_at_is_safe(int directory_fd, const char *base_name,
                                            nlink_t expected_links) {
    int fd = openat(directory_fd, base_name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    bool safe = fd >= 0 && fd_set_cloexec(fd) &&
                private_regular_file_snapshot(directory_fd, base_name, fd, expected_links, NULL);
    if (fd >= 0 && close(fd) != 0) {
        safe = false;
    }
    return safe;
}

static int poll_until(int fd, short events, uint64_t deadline_ms) {
    for (;;) {
        struct pollfd descriptor = {.fd = fd, .events = events, .revents = 0};
        int timeout_ms = deadline_ms == UINT64_MAX ? -1 : deadline_remaining_ms(deadline_ms);
        int result = poll(&descriptor, 1, timeout_ms);
        if (result > 0) {
            if ((descriptor.revents & events) != 0) {
                return 1;
            }
            return -1;
        }
        if (result == 0) {
            return 0;
        }
        if (errno != EINTR) {
            return -1;
        }
    }
}

static bool socket_peer_is_current_user(int fd) {
#if defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    uid_t peer_uid = (uid_t)-1;
    gid_t peer_gid = (gid_t)-1;
    return getpeereid(fd, &peer_uid, &peer_gid) == 0 && peer_uid == geteuid();
#elif defined(__linux__)
    struct ucred credentials;
    socklen_t length = sizeof(credentials);
    return getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &credentials, &length) == 0 &&
           length == sizeof(credentials) && credentials.uid == geteuid();
#else
    (void)fd;
    return false;
#endif
}

static int connection_io_once(cbm_daemon_ipc_connection_t *connection, void *buffer,
                              size_t length, uint64_t deadline_ms, bool writing) {
    int ready = poll_until(connection->fd, writing ? POLLOUT : POLLIN, deadline_ms);
    if (ready != 1) {
        return ready;
    }
    ssize_t transferred;
    if (writing) {
#ifdef MSG_NOSIGNAL
        transferred = send(connection->fd, buffer, length, MSG_NOSIGNAL);
#else
        transferred = send(connection->fd, buffer, length, 0);
#endif
    } else {
        transferred = recv(connection->fd, buffer, length, 0);
    }
    if (transferred > 0) {
        return (int)transferred;
    }
    if (transferred < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)) {
        return MORI_IPC_IO_RETRY;
    }
    return -1;
}

cbm_daemon_ipc_endpoint_t *cbm_daemon_ipc_endpoint_new(const char *instance_key,
                                                       const char *runtime_parent) {
    if (!instance_key_valid(instance_key)) {
        return NULL;
    }
#ifdef __APPLE__
    const char *default_parent = "/private/tmp"; /* /tmp itself is a symlink on macOS. */
#else
    const char *default_parent = "/tmp";
#endif
    const char *requested_parent = runtime_parent ? runtime_parent : default_parent;
    char canonical_parent[CBM_DAEMON_IPC_PATH_CAP];
    if (!cbm_canonical_path(requested_parent, canonical_parent, sizeof(canonical_parent))) {
        return NULL;
    }
    const char *parent = canonical_parent;
    if (!runtime_parent_valid(parent)) {
        return NULL;
    }

    cbm_daemon_ipc_endpoint_t *endpoint = calloc(1, sizeof(*endpoint));
    if (!endpoint) {
        return NULL;
    }
    endpoint->dir_fd = -1;
    endpoint->runtime_dir =
        string_format("%s%s%s%lu", parent, parent[strlen(parent) - 1] == '/' ? "" : "/",
                      "cbm-daemon-", (unsigned long)geteuid());
    endpoint->socket_name = string_format("cbm-%s.sock", instance_key);
    endpoint->socket_anchor_name = string_format("cbm-%s.anc", instance_key);
    endpoint->socket_identity_name = string_format("cbm-%s.sock.identity", instance_key);
    endpoint->socket_pending_name = string_format("cbm-%s.sock.pending", instance_key);
    endpoint->lock_name = string_format("cbm-%s.lock", instance_key);
    endpoint->startup_v2_lock_name = string_format("cbm-%s.startup-v2.lock", instance_key);
    endpoint->lifetime_lock_name = string_format("cbm-%s.lifetime.lock", instance_key);
    if (!endpoint->runtime_dir || !endpoint->socket_name || !endpoint->socket_anchor_name ||
        !endpoint->socket_identity_name || !endpoint->socket_pending_name || !endpoint->lock_name ||
        !endpoint->startup_v2_lock_name || !endpoint->lifetime_lock_name ||
        !private_runtime_open(endpoint->runtime_dir, &endpoint->dir_fd, &endpoint->dir_device,
                              &endpoint->dir_inode)) {
        cbm_daemon_ipc_endpoint_free(endpoint);
        return NULL;
    }
    endpoint->address = string_format("%s/%s", endpoint->runtime_dir, endpoint->socket_name);
    endpoint->socket_anchor_address =
        string_format("%s/%s", endpoint->runtime_dir, endpoint->socket_anchor_name);
    struct sockaddr_un address;
    socklen_t address_length;
    if (!endpoint->address || !endpoint->socket_anchor_address ||
        strlen(endpoint->socket_anchor_name) >= POSIX_SOCKET_ANCHOR_NAME_CAP ||
        !unix_address_set(&address, endpoint->address, &address_length) ||
        !unix_address_set(&address, endpoint->socket_anchor_address, &address_length)) {
        cbm_daemon_ipc_endpoint_free(endpoint);
        return NULL;
    }
    return endpoint;
}

void cbm_daemon_ipc_endpoint_free(cbm_daemon_ipc_endpoint_t *endpoint) {
    if (!endpoint) {
        return;
    }
    if (endpoint->dir_fd >= 0) {
        (void)close(endpoint->dir_fd);
    }
    free(endpoint->runtime_dir);
    free(endpoint->address);
    free(endpoint->socket_name);
    free(endpoint->socket_anchor_address);
    free(endpoint->socket_anchor_name);
    free(endpoint->socket_identity_name);
    free(endpoint->socket_pending_name);
    free(endpoint->lock_name);
    free(endpoint->startup_v2_lock_name);
    free(endpoint->lifetime_lock_name);
    free(endpoint);
}

static cbm_daemon_ipc_endpoint_t *endpoint_snapshot_new(const cbm_daemon_ipc_endpoint_t *endpoint) {
    if (!endpoint_runtime_still_valid(endpoint)) {
        return NULL;
    }
    cbm_daemon_ipc_endpoint_t *snapshot = calloc(1, sizeof(*snapshot));
    if (!snapshot) {
        return NULL;
    }
    snapshot->dir_fd = -1;
    snapshot->runtime_dir = string_copy(endpoint->runtime_dir);
    snapshot->address = string_copy(endpoint->address);
    snapshot->socket_name = string_copy(endpoint->socket_name);
    snapshot->socket_anchor_address = string_copy(endpoint->socket_anchor_address);
    snapshot->socket_anchor_name = string_copy(endpoint->socket_anchor_name);
    snapshot->socket_identity_name = string_copy(endpoint->socket_identity_name);
    snapshot->socket_pending_name = string_copy(endpoint->socket_pending_name);
    snapshot->lock_name = string_copy(endpoint->lock_name);
    snapshot->startup_v2_lock_name = string_copy(endpoint->startup_v2_lock_name);
    snapshot->lifetime_lock_name = string_copy(endpoint->lifetime_lock_name);
    snapshot->dir_fd = dup(endpoint->dir_fd);
    snapshot->dir_device = endpoint->dir_device;
    snapshot->dir_inode = endpoint->dir_inode;
    if (!snapshot->runtime_dir || !snapshot->address || !snapshot->socket_name ||
        !snapshot->socket_anchor_address || !snapshot->socket_anchor_name ||
        !snapshot->socket_identity_name || !snapshot->socket_pending_name || !snapshot->lock_name ||
        !snapshot->startup_v2_lock_name || !snapshot->lifetime_lock_name || snapshot->dir_fd < 0 ||
        !fd_set_cloexec(snapshot->dir_fd) || !endpoint_runtime_still_valid(snapshot)) {
        cbm_daemon_ipc_endpoint_free(snapshot);
        return NULL;
    }
    return snapshot;
}

const char *cbm_daemon_ipc_endpoint_address(const cbm_daemon_ipc_endpoint_t *endpoint) {
    return endpoint ? endpoint->address : NULL;
}

const char *cbm_daemon_ipc_endpoint_runtime_dir(const cbm_daemon_ipc_endpoint_t *endpoint) {
    return endpoint ? endpoint->runtime_dir : NULL;
}

cbm_private_file_lock_status_t cbm_daemon_ipc_private_lock_directory_new(
    const cbm_daemon_ipc_endpoint_t *endpoint, cbm_private_lock_directory_t **directory_out) {
    if (directory_out) {
        *directory_out = NULL;
    }
    if (!directory_out || !endpoint_runtime_still_valid(endpoint)) {
        return CBM_PRIVATE_FILE_LOCK_UNSAFE;
    }
#ifdef F_DUPFD_CLOEXEC
    int duplicate = fcntl(endpoint->dir_fd, F_DUPFD_CLOEXEC, 0);
#else
    int duplicate = fcntl(endpoint->dir_fd, F_DUPFD, 0);
    if (duplicate >= 0 && !fd_set_cloexec(duplicate)) {
        (void)close(duplicate);
        duplicate = -1;
    }
#endif
    if (duplicate < 0) {
        return CBM_PRIVATE_FILE_LOCK_IO;
    }
    cbm_private_file_lock_status_t status =
        cbm_private_lock_directory_adopt_posix(duplicate, endpoint->runtime_dir, directory_out);
    if (status != CBM_PRIVATE_FILE_LOCK_OK) {
        (void)close(duplicate);
    }
    return status;
}

static void posix_named_lock_release(int fd, process_lock_entry_t *process_entry) {
    if (fd >= 0) {
        (void)flock(fd, LOCK_UN);
        (void)close(fd);
    }
    process_lock_unclaim(process_entry);
}

static int posix_named_lock_try_acquire_mode(const cbm_daemon_ipc_endpoint_t *endpoint,
                                             const char *lock_name, bool shared, int *fd_out,
                                             process_lock_entry_t **process_entry_out) {
    if (fd_out) {
        *fd_out = -1;
    }
    if (process_entry_out) {
        *process_entry_out = NULL;
    }
    if (!fd_out || !process_entry_out || !lock_name || !endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }

    process_lock_entry_t *process_entry = NULL;
    int process_result = process_lock_claim_mode(endpoint, lock_name, shared, &process_entry);
    if (process_result != 1) {
        return process_result == 0 &&
                       private_regular_file_at_is_safe(endpoint->dir_fd, lock_name, 1) &&
                       endpoint_runtime_still_valid(endpoint)
                   ? 0
                   : -1;
    }
    int fd = openat(endpoint->dir_fd, lock_name, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (fd < 0 || !fd_set_cloexec(fd)) {
        if (fd >= 0) {
            (void)close(fd);
        }
        process_lock_unclaim(process_entry);
        return -1;
    }
    if (fchmod(fd, 0600) != 0 ||
        !private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) ||
        !endpoint_runtime_still_valid(endpoint)) {
        (void)close(fd);
        process_lock_unclaim(process_entry);
        return -1;
    }
    if (flock(fd, (shared ? LOCK_SH : LOCK_EX) | LOCK_NB) != 0) {
        int lock_error = errno;
        bool still_private =
            private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) &&
            endpoint_runtime_still_valid(endpoint);
        (void)close(fd);
        process_lock_unclaim(process_entry);
        return still_private && (lock_error == EWOULDBLOCK || lock_error == EAGAIN) ? 0 : -1;
    }
    if (!private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) ||
        !endpoint_runtime_still_valid(endpoint)) {
        posix_named_lock_release(fd, process_entry);
        return -1;
    }
    *fd_out = fd;
    *process_entry_out = process_entry;
    return 1;
}

static int posix_named_lock_try_acquire(const cbm_daemon_ipc_endpoint_t *endpoint,
                                        const char *lock_name, int *fd_out,
                                        process_lock_entry_t **process_entry_out) {
    return posix_named_lock_try_acquire_mode(endpoint, lock_name, false, fd_out, process_entry_out);
}

static int posix_named_shared_lock_try_acquire(const cbm_daemon_ipc_endpoint_t *endpoint,
                                               const char *lock_name, int *fd_out,
                                               process_lock_entry_t **process_entry_out) {
    return posix_named_lock_try_acquire_mode(endpoint, lock_name, true, fd_out, process_entry_out);
}

/* Never open and close the lifetime lock file in a process that may already
 * hold it: fcntl(2) record locks are scoped to (process, inode), so that
 * close would silently release every lock this process holds on the file,
 * regardless of which fd took it. This lock is fcntl rather than flock for
 * exactly this reason in reverse: flock locks survive a fork, fcntl locks
 * do not, and a forked child must never appear to hold its parent's
 * reservation. */
static int posix_record_lock_set(int fd, short lock_type) {
    struct flock record_lock = {
        .l_type = lock_type,
        .l_whence = SEEK_SET,
        .l_start = 0,
        .l_len = 0,
    };
    int result;
    do {
        result = fcntl(fd, F_SETLK, &record_lock);
    } while (result != 0 && errno == EINTR);
    return result;
}

static int posix_lifetime_lock_probe(const cbm_daemon_ipc_endpoint_t *endpoint,
                                     const char *lock_name) {
    if (!lock_name || !endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }
    int process_claimed = process_lock_is_claimed(endpoint, lock_name);
    if (process_claimed < 0) {
        return -1;
    }
    if (process_claimed == 1) {
        /* Already held by this process per the in-process registry: trust
         * that alone. Opening a throwaway fd on the lock file here and then
         * closing it would release the real fcntl(2) record lock, which is
         * scoped to (process, inode) rather than (fd, inode): closing any
         * fd on this inode drops every lock this process holds on it, even
         * one held via a different, still-open fd. */
        return endpoint_runtime_still_valid(endpoint) ? 1 : -1;
    }

    int fd = openat(endpoint->dir_fd, lock_name, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) {
        return errno == ENOENT && process_claimed == 0 ? 0 : -1;
    }
    if (!fd_set_cloexec(fd) ||
        !private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) ||
        !endpoint_runtime_still_valid(endpoint)) {
        (void)close(fd);
        return -1;
    }
    struct flock record_lock = {
        .l_type = F_WRLCK,
        .l_whence = SEEK_SET,
        .l_start = 0,
        .l_len = 0,
    };
    int query_result;
    do {
        query_result = fcntl(fd, F_GETLK, &record_lock);
    } while (query_result != 0 && errno == EINTR);
    bool still_private = private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) &&
                         endpoint_runtime_still_valid(endpoint);
    (void)close(fd);
    if (query_result != 0 || !still_private) {
        return -1;
    }
    if (record_lock.l_type == F_UNLCK) {
        return 0;
    }
    return record_lock.l_type == F_RDLCK || record_lock.l_type == F_WRLCK ? 1 : -1;
}

static int posix_lifetime_lock_try_acquire(const cbm_daemon_ipc_endpoint_t *endpoint,
                                           const char *lock_name, int *fd_out,
                                           process_lock_entry_t **process_entry_out) {
    if (fd_out) {
        *fd_out = -1;
    }
    if (process_entry_out) {
        *process_entry_out = NULL;
    }
    if (!fd_out || !process_entry_out || !lock_name || !endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }
    process_lock_entry_t *process_entry = NULL;
    int process_result = process_lock_claim(endpoint, lock_name, &process_entry);
    if (process_result != 1) {
        /* Already held by this process per the in-process registry: trust
         * that alone, the same as the probe's early return above. Calling
         * private_regular_file_at_is_safe() here would open a throwaway fd
         * on the lock file and close it, releasing the real fcntl(2) record
         * lock this process holds, because that lock is scoped to (process,
         * inode) rather than (fd, inode). */
        return process_result == 0 && endpoint_runtime_still_valid(endpoint) ? 0 : -1;
    }
    int fd = openat(endpoint->dir_fd, lock_name, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (fd < 0 || !fd_set_cloexec(fd)) {
        if (fd >= 0) {
            (void)close(fd);
        }
        process_lock_unclaim(process_entry);
        return -1;
    }
    if (fchmod(fd, 0600) != 0 ||
        !private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) ||
        !endpoint_runtime_still_valid(endpoint)) {
        (void)close(fd);
        process_lock_unclaim(process_entry);
        return -1;
    }
    if (posix_record_lock_set(fd, F_WRLCK) != 0) {
        int lock_error = errno;
        bool still_private =
            private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) &&
            endpoint_runtime_still_valid(endpoint);
        (void)close(fd);
        process_lock_unclaim(process_entry);
        return still_private && (lock_error == EACCES || lock_error == EAGAIN) ? 0 : -1;
    }
    if (!private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL) ||
        !endpoint_runtime_still_valid(endpoint)) {
        (void)posix_record_lock_set(fd, F_UNLCK);
        (void)close(fd);
        process_lock_unclaim(process_entry);
        return -1;
    }
    *fd_out = fd;
    *process_entry_out = process_entry;
    return 1;
}

static void posix_lifetime_lock_release(int fd, process_lock_entry_t *process_entry) {
    if (fd >= 0) {
        (void)posix_record_lock_set(fd, F_UNLCK);
        (void)close(fd);
    }
    process_lock_unclaim(process_entry);
}

int cbm_daemon_ipc_lifetime_reservation_try_acquire(
    const cbm_daemon_ipc_endpoint_t *endpoint,
    cbm_daemon_ipc_lifetime_reservation_t **reservation_out) {
    if (reservation_out) {
        *reservation_out = NULL;
    }
    if (!endpoint || !reservation_out) {
        return -1;
    }
    int fd = -1;
    process_lock_entry_t *process_entry = NULL;
    int result = posix_lifetime_lock_try_acquire(endpoint, endpoint->lifetime_lock_name, &fd,
                                                 &process_entry);
    if (result != 1) {
        return result;
    }
    cbm_daemon_ipc_lifetime_reservation_t *reservation = malloc(sizeof(*reservation));
    if (!reservation) {
        posix_lifetime_lock_release(fd, process_entry);
        return -1;
    }
    reservation->fd = fd;
    reservation->process_entry = process_entry;
    reservation->owner_pid = getpid();
    *reservation_out = reservation;
    return 1;
}

void cbm_daemon_ipc_lifetime_reservation_release(
    cbm_daemon_ipc_lifetime_reservation_t *reservation) {
    if (!reservation) {
        return;
    }
    posix_lifetime_lock_release(reservation->fd, reservation->process_entry);
    free(reservation);
}

static bool lifetime_reservation_matches_endpoint(
    const cbm_daemon_ipc_endpoint_t *endpoint,
    const cbm_daemon_ipc_lifetime_reservation_t *reservation) {
    const process_lock_entry_t *entry = reservation ? reservation->process_entry : NULL;
    if (!endpoint_runtime_still_valid(endpoint) || !reservation || reservation->fd < 0 ||
        reservation->owner_pid != getpid() || !entry || !endpoint->lifetime_lock_name ||
        entry->directory_device != endpoint->dir_device ||
        entry->directory_inode != endpoint->dir_inode || !entry->lock_name ||
        strcmp(entry->lock_name, endpoint->lifetime_lock_name) != 0) {
        return false;
    }
    if (!private_regular_file_snapshot(endpoint->dir_fd, endpoint->lifetime_lock_name,
                                       reservation->fd, 1, NULL) ||
        !endpoint_runtime_still_valid(endpoint)) {
        return false;
    }
    /* Reasserting the same process-owned record lock is a no-op for a valid
     * reservation and fails if another process has replaced ownership. */
    return posix_record_lock_set(reservation->fd, F_WRLCK) == 0;
}

int cbm_daemon_ipc_lifetime_reservation_probe(const cbm_daemon_ipc_endpoint_t *endpoint) {
    return endpoint ? posix_lifetime_lock_probe(endpoint, endpoint->lifetime_lock_name) : -1;
}

static int posix_startup_lock_probe(const cbm_daemon_ipc_endpoint_t *endpoint) {
    if (!endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }
    int process_claimed = process_lock_is_claimed(endpoint, endpoint->lock_name);
    if (process_claimed < 0) {
        return -1;
    }
    int fd = openat(endpoint->dir_fd, endpoint->lock_name, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) {
        return errno == ENOENT && process_claimed == 0 ? 0 : -1;
    }
    if (!fd_set_cloexec(fd) ||
        !private_regular_file_snapshot(endpoint->dir_fd, endpoint->lock_name, fd, 1, NULL)) {
        (void)close(fd);
        return -1;
    }
    if (process_claimed == 1) {
        bool still_private = endpoint_runtime_still_valid(endpoint);
        return close(fd) == 0 && still_private ? 1 : -1;
    }
    int lock_result;
    do {
        lock_result = flock(fd, LOCK_SH | LOCK_NB);
    } while (lock_result != 0 && errno == EINTR);
    if (lock_result != 0) {
        int lock_error = errno;
        bool still_private =
            private_regular_file_snapshot(endpoint->dir_fd, endpoint->lock_name, fd, 1, NULL) &&
            endpoint_runtime_still_valid(endpoint);
        (void)close(fd);
        return still_private && (lock_error == EWOULDBLOCK || lock_error == EAGAIN) ? 1 : -1;
    }
    int unlock_result;
    do {
        unlock_result = flock(fd, LOCK_UN);
    } while (unlock_result != 0 && errno == EINTR);
    bool still_private =
        private_regular_file_snapshot(endpoint->dir_fd, endpoint->lock_name, fd, 1, NULL) &&
        endpoint_runtime_still_valid(endpoint);
    int close_result = close(fd);
    return unlock_result == 0 && still_private && close_result == 0 ? 0 : -1;
}

int cbm_daemon_ipc_legacy_generation_probe(const cbm_daemon_ipc_endpoint_t *endpoint) {
    if (!endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }
    struct stat status;
    if (fstatat(endpoint->dir_fd, endpoint->socket_name, &status, AT_SYMLINK_NOFOLLOW) == 0) {
        return posix_socket_status_secure_transport(&status) ? 1 : -1;
    }
    if (errno != ENOENT) {
        return -1;
    }
    return posix_startup_lock_probe(endpoint);
}

static bool private_log_base_name_valid(const char *base_name) {
    if (!base_name || !base_name[0] || strcmp(base_name, ".") == 0 ||
        strcmp(base_name, "..") == 0 || strchr(base_name, '/') || strchr(base_name, '\\')) {
        return false;
    }
    size_t length = strlen(base_name);
    return length <= NAME_MAX - 2;
}

static char *private_log_directory_path_copy(const char *directory_path) {
#if defined(__APPLE__) || defined(__FreeBSD__)
    /* Resolve only those root-owned aliases before the
     * component-wise O_NOFOLLOW walk.  Canonicalizing the complete caller path
     * would follow an attacker-controlled cache/log symlink and is forbidden. */
#if defined(__APPLE__)
    /* Darwin exposes the trusted top-level aliases /tmp -> /private/tmp and
     * /var -> /private/var. */
    static const char *const aliases[] = {"/tmp", "/var"};
#else
    /* FreeBSD additionally exposes /home -> /usr/home as a root-owned alias. */
    static const char *const aliases[] = {"/tmp", "/var", "/home"};
#endif
    for (size_t index = 0; index < sizeof(aliases) / sizeof(aliases[0]); index++) {
        const char *alias = aliases[index];
        size_t alias_length = strlen(alias);
        if (strncmp(directory_path, alias, alias_length) != 0 ||
            (directory_path[alias_length] != '\0' && directory_path[alias_length] != '/')) {
            continue;
        }
        struct stat alias_status;
        if (lstat(alias, &alias_status) != 0 || !S_ISLNK(alias_status.st_mode)) {
            break;
        }
        struct stat root_status;
        char resolved[CBM_DAEMON_IPC_PATH_CAP];
        if (alias_status.st_uid != 0 || lstat("/", &root_status) != 0 ||
            !S_ISDIR(root_status.st_mode) || root_status.st_uid != 0 ||
            (root_status.st_mode & 0022) != 0 || !realpath(alias, resolved)) {
            return NULL;
        }
        struct stat resolved_status;
        if (lstat(resolved, &resolved_status) != 0 || !S_ISDIR(resolved_status.st_mode) ||
            resolved_status.st_uid != 0) {
            return NULL;
        }
        return string_format("%s%s", resolved, directory_path + alias_length);
    }
#endif
    return string_copy(directory_path);
}

/* #1830 — single-uid user-namespace ancestors.
 *
 * Inside a 1:1 user namespace (for example `podman --userns=keep-id` or
 * `unshare -U --map-current-user`), ancestors whose real owner is unmapped —
 * the root-owned /, /tmp and the like — appear owned by the kernel overflow
 * uid (`/proc/sys/kernel/overflowuid`, conventionally 65534). Refusing every
 * overflow-owned ancestor made the daemon unusable in that legitimate setup.
 *
 * The overflow owner is tolerated for ANCESTORS ONLY, and ONLY when
 * /proc/self/uid_map is a single-uid map whose sole inside id is our euid. In
 * that shape no IN-NAMESPACE principal can be the overflow owner.
 *
 * Be precise about what that does and does not buy, because an earlier version
 * of this comment overstated it. The overflow uid is what EVERY unmapped host
 * uid maps to, not only host root (user_namespaces(7)), so "overflow-owned"
 * does NOT prove "created by root". On a shared host, a directory owned by
 * another local user is indistinguishable from root-owned /tmp once you are
 * inside the namespace -- and there is no in-namespace discriminator that could
 * tell them apart, which is precisely why the tolerance is scoped the way it
 * is rather than made smarter. The real guarantee is narrower and still
 * sufficient: no principal REACHABLE FROM INSIDE the namespace can create or
 * mutate such an ancestor, and the private directory itself is never tolerated
 * as overflow (see below), so a hostile host-side owner of an ancestor is
 * bounded to denial of service and socket-path control. It cannot reach the
 * leaf, which stays 0700 and euid-rechecked. A multi-uid map
 * (rootless podman with subuids) still shows host root as overflow and is
 * refused — conservative scope, not the safety argument. There is deliberately
 * no environment escape hatch.
 *
 * The private directory itself is never tolerated as overflow: it is created by
 * us (euid-owned) and re-checked `== geteuid()` by the created/final/snapshot
 * gates, which stay strict. A host-squatted /tmp/cbm-daemon-<uid> appears
 * overflow-owned and is refused there. */
#define POSIX_NO_OVERFLOW_UID ((uid_t) - 1)

#ifdef CBM_ENABLE_TEST_SEAMS
static bool g_posix_overflow_override_active;
static uid_t g_posix_overflow_override_uid = POSIX_NO_OVERFLOW_UID;
void cbm_daemon_ipc_posix_set_ancestor_overflow_uid_for_test(bool active,
                                                             unsigned long overflow_uid) {
    g_posix_overflow_override_active = active;
    g_posix_overflow_override_uid = active ? (uid_t)overflow_uid : POSIX_NO_OVERFLOW_UID;
}
#endif

#if defined(__linux__) || defined(CBM_ENABLE_TEST_SEAMS)
/* Parse a /proc/self/uid_map image. True iff it is exactly one mapping line
 * "<inside> <outside> <count>" with count == 1 and inside == euid. Extra lines,
 * a count other than 1, a different inside id, or malformed input all yield
 * false (no tolerance). */
static bool posix_uid_map_is_single_uid(const char *uid_map, uid_t euid) {
    if (!uid_map) {
        return false;
    }
    unsigned long inside = 0;
    unsigned long outside = 0;
    unsigned long count = 0;
    int consumed = 0;
    if (sscanf(uid_map, " %lu %lu %lu %n", &inside, &outside, &count, &consumed) != 3) {
        return false;
    }
    if (count != 1UL || (uid_t)inside != euid) {
        return false;
    }
    (void)outside;
    /* Reject a second mapping line: a single-uid map has exactly one. */
    const char *rest = uid_map + consumed;
    while (*rest == ' ' || *rest == '\t' || *rest == '\n' || *rest == '\r') {
        rest++;
    }
    return *rest == '\0';
}
#endif

#if defined(__linux__)
static bool posix_read_small_proc_file(const char *path, char *buffer, size_t capacity) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    size_t total = 0;
    bool ok = true;
    while (total + 1 < capacity) {
        ssize_t got = read(fd, buffer + total, capacity - 1 - total);
        if (got < 0) {
            if (errno == EINTR) {
                continue;
            }
            ok = false;
            break;
        }
        if (got == 0) {
            break;
        }
        total += (size_t)got;
    }
    (void)close(fd);
    if (!ok) {
        return false;
    }
    buffer[total] = '\0';
    return true;
}

#ifdef CBM_ENABLE_TEST_SEAMS
/* Counts real derivations. A cache here was a security hazard once (see the
 * note above posix_ancestor_overflow_uid); the contract test asserts this
 * climbs on EVERY call so re-introducing one fails loudly. */
static unsigned g_posix_overflow_compute_count;
unsigned cbm_daemon_ipc_posix_overflow_compute_count_for_test(void) {
    return g_posix_overflow_compute_count;
}
#endif

static uid_t posix_compute_ancestor_overflow_uid(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    g_posix_overflow_compute_count++;
#endif
    char map[256];
    if (!posix_read_small_proc_file("/proc/self/uid_map", map, sizeof(map)) ||
        !posix_uid_map_is_single_uid(map, geteuid())) {
        return POSIX_NO_OVERFLOW_UID;
    }
    char overflow_text[32];
    /* Unreadable → no tolerance; never hardcode 65534. */
    if (!posix_read_small_proc_file("/proc/sys/kernel/overflowuid", overflow_text,
                                    sizeof(overflow_text))) {
        return POSIX_NO_OVERFLOW_UID;
    }
    unsigned long overflow = 0;
    if (sscanf(overflow_text, " %lu", &overflow) != 1) {
        return POSIX_NO_OVERFLOW_UID;
    }
    return (uid_t)overflow;
}

#endif /* __linux__ */

/* The overflow uid tolerated for ancestors, or POSIX_NO_OVERFLOW_UID when none.
 *
 * DERIVED FRESH ON EVERY CALL, deliberately. This used to memoise via
 * pthread_once behind a comment claiming "immutable /proc state". That claim
 * was false in both halves: unshare(CLONE_NEWUSER) rewrites
 * /proc/self/uid_map, and pthread_once state survives a forked child already
 * marked done -- so a process that forked and then changed namespace kept the
 * parent answer and refused a directory it should have accepted.
 * (Spelled without the call syntax on purpose: scripts/security-audit.sh
 * blocks that literal in src/, and an allow-list entry to let a COMMENT pass
 * would weaken a real check on a real file.) It happened to be
 * harmless because every caller today runs in a freshly exec'd process, but
 * that made a security decision depend on an invariant nothing enforced, and
 * the next fork-without-exec caller would have silently inherited a stale
 * verdict.
 *
 * The cost of not caching is two small /proc reads per ancestor check, against
 * an openat + fstat + fchmod + ACL check per path component in the same walk.
 * Do not re-introduce a cache here; the contract test counts derivations. */
static uid_t posix_ancestor_overflow_uid(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (g_posix_overflow_override_active) {
        return g_posix_overflow_override_uid;
    }
#endif
#if defined(__linux__)
    return posix_compute_ancestor_overflow_uid();
#else
    return POSIX_NO_OVERFLOW_UID;
#endif
}

/* Ancestor owner acceptance. euid and root are always trusted; the namespace
 * overflow uid is trusted only when overflow_uid != POSIX_NO_OVERFLOW_UID. */
static bool posix_ancestor_owner_ok(uid_t owner, uid_t euid, uid_t overflow_uid) {
    return owner == (uid_t)0 || owner == euid ||
           (overflow_uid != POSIX_NO_OVERFLOW_UID && owner == overflow_uid);
}

/* Pure ancestor accept/refuse over (owner, mode). Mirrors the owner + write-bit
 * policy of posix_directory_parent_secure so the decision is unit-testable
 * without a chown-able overflow-owned directory (unprivileged tests cannot
 * create one). The ACL and fstat checks stay in the caller. */
static bool posix_ancestor_stat_ok(uid_t owner, mode_t mode, uid_t euid, uid_t overflow_uid) {
    if (!posix_ancestor_owner_ok(owner, euid, overflow_uid)) {
        return false;
    }
    bool owner_is_overflow = overflow_uid != POSIX_NO_OVERFLOW_UID && owner == overflow_uid &&
                             owner != euid && owner != (uid_t)0;
    if ((mode & 0002) != 0) {
        /* World-writable ancestor: only the root/overflow-owned sticky pattern
         * (for example /tmp). A plain writable ancestor lets any local user swap
         * a path component. */
        return (owner == (uid_t)0 || owner_is_overflow) && (mode & S_ISVTX) != 0;
    }
    if ((mode & 0020) != 0 && owner_is_overflow) {
        /* Group-writable is admitted with a warning for euid/root owners where
         * the group is knowable (#1537); for an unmapped overflow owner the
         * host-side group membership is unknown, so refuse. */
        return false;
    }
    return true;
}

/* #1687: WSL2 mounts Windows drives (/mnt/c, /mnt/e, ...) as DrvFs over 9p.
 * Without the `metadata` mount option such a mount reports 0777 for every
 * directory and ignores chmod, so both the ancestor rule (not world-writable)
 * and the leaf 0700 rule refuse it -- correctly: the 0777 is real. The gate
 * stays exactly as it is; this only lets the refusal name the remedy instead
 * of leaving a WSL user to guess. Detection is a statfs magic (9p) confirmed by
 * a WSL kernel release string, so plain 9p mounts elsewhere (QEMU virtfs) keep
 * the generic message. Diagnostic only: it never changes accept/refuse. */
#define POSIX_WSL_DRVFS_REMEDY                                                                   \
    "WSL DrvFs mount: set /etc/wsl.conf [automount] options = "                                  \
    "\"metadata,umask=22,fmask=11\", then run `wsl --shutdown`; or keep the cache on the Linux " \
    "filesystem (e.g. ~/.cache)"

#ifdef CBM_ENABLE_TEST_SEAMS
static bool g_posix_force_wsl_drvfs;
void cbm_daemon_ipc_posix_force_wsl_drvfs_for_test(bool force) {
    g_posix_force_wsl_drvfs = force;
}
#endif

#if defined(__linux__)
#define POSIX_V9FS_MAGIC 0x01021997UL

static bool posix_kernel_is_wsl(void) {
    char release[128];
    if (!posix_read_small_proc_file("/proc/sys/kernel/osrelease", release, sizeof(release))) {
        return false;
    }
    return strstr(release, "microsoft") != NULL || strstr(release, "Microsoft") != NULL ||
           strstr(release, "WSL") != NULL;
}
#endif

static bool posix_fd_on_wsl_drvfs(int directory_fd) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (g_posix_force_wsl_drvfs) {
        return true;
    }
#endif
#if defined(__linux__)
    struct statfs filesystem;
    return directory_fd >= 0 && fstatfs(directory_fd, &filesystem) == 0 &&
           (unsigned long)filesystem.f_type == POSIX_V9FS_MAGIC && posix_kernel_is_wsl();
#else
    (void)directory_fd;
    return false;
#endif
}

static bool posix_directory_ancestor_owner_trusted(uid_t owner) {
    return posix_ancestor_owner_ok(owner, geteuid(), posix_ancestor_overflow_uid());
}

#ifdef CBM_ENABLE_TEST_SEAMS
bool cbm_daemon_ipc_posix_uid_map_is_single_uid_for_test(const char *uid_map, unsigned long euid) {
    return posix_uid_map_is_single_uid(uid_map, (uid_t)euid);
}
bool cbm_daemon_ipc_posix_ancestor_stat_ok_for_test(unsigned long owner, unsigned int mode,
                                                    unsigned long euid, bool overflow_active,
                                                    unsigned long overflow_uid) {
    return posix_ancestor_stat_ok((uid_t)owner, (mode_t)mode, (uid_t)euid,
                                  overflow_active ? (uid_t)overflow_uid : POSIX_NO_OVERFLOW_UID);
}
#endif

static bool posix_directory_parent_secure(int directory_fd) {
    struct stat status;
    if (directory_fd < 0 || fstat(directory_fd, &status) != 0 || !S_ISDIR(status.st_mode) ||
        !cbm_macos_extended_acl_fd_is_deny_only(directory_fd)) {
        return false;
    }
    /* #1537: this ANCESTOR check refused any group-write bit, which is the same
     * rule #1535 removed on the activation side — and the sibling that decision
     * covers but that never got changed. A group-writable ~ or ~/.cache is
     * ordinary (WSL2 ships 0775, so do several distro skeletons and any site
     * with a shared primary group), and refusing it here made the daemon
     * unusable with no way for the reader to see why.
     *
     * WORLD-writable is still refused (apart from the root/overflow-owned sticky
     * pattern such as /tmp): any local user could swap a path component.
     * Group-writable is admitted for ancestors only — the private directory
     * itself is chmod'd to 0700 and verified after this walk, so the thing that
     * actually holds data stays owner-private either way. #1830 extends the
     * accepted owner set to the single-uid user-namespace overflow uid; see
     * posix_ancestor_stat_ok. */
    if (!posix_ancestor_stat_ok(status.st_uid, status.st_mode, geteuid(),
                                posix_ancestor_overflow_uid())) {
        return false;
    }
    if ((status.st_mode & 0020) != 0 && (status.st_mode & 0002) == 0) {
        char mode_text[16];
        (void)snprintf(mode_text, sizeof(mode_text), "%04o", (unsigned)(status.st_mode & 07777));
        cbm_log_warn("daemon.private_dir_group_writable_ancestor", "mode", mode_text);
    }
    return true;
}

/* Validate a path transition only through the two already-open directory
 * handles.  A group/other-writable parent is unsafe unless it is the standard
 * root/overflow-owned sticky-directory pattern (for example /tmp) and both the
 * parent and the selected child are trusted-owned (euid/root, or the single-uid
 * user-namespace overflow uid for #1830).  Existing ancestors are observed,
 * never chmod'd or ACL-rewritten.  The euid-only enforcement that stops a
 * squatted private directory lives in the created/final/snapshot checks, not
 * here — this only walks ancestors. */
#ifdef CBM_ENABLE_TEST_SEAMS
/* #1717 seam: report one directory (by dev/ino) as owned by a foreign uid, so
 * the foreign-owned-ancestor refusal and its diagnostic are testable without
 * root (an unprivileged test cannot chown a directory to another account). */
static bool g_posix_foreign_owner_active;
static dev_t g_posix_foreign_owner_dev;
static ino_t g_posix_foreign_owner_ino;
static uid_t g_posix_foreign_owner_uid;
bool cbm_daemon_ipc_posix_set_foreign_owned_dir_for_test(const char *directory_path,
                                                         unsigned long foreign_uid) {
    struct stat status;
    g_posix_foreign_owner_active = false;
    if (!directory_path || lstat(directory_path, &status) != 0 || !S_ISDIR(status.st_mode)) {
        return false;
    }
    g_posix_foreign_owner_dev = status.st_dev;
    g_posix_foreign_owner_ino = status.st_ino;
    g_posix_foreign_owner_uid = (uid_t)foreign_uid;
    g_posix_foreign_owner_active = true;
    return true;
}
void cbm_daemon_ipc_posix_clear_foreign_owned_dir_for_test(void) {
    g_posix_foreign_owner_active = false;
}
#endif

static uid_t posix_directory_observed_owner(const struct stat *status) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (g_posix_foreign_owner_active && status->st_dev == g_posix_foreign_owner_dev &&
        status->st_ino == g_posix_foreign_owner_ino) {
        return g_posix_foreign_owner_uid;
    }
#endif
    return status->st_uid;
}

enum { POSIX_OWNER_NAME_CAP = 33, POSIX_PASSWD_LINE_CAP = 1024 };

/* The account name for uid, or "" when it cannot be named. Diagnostic only.
 *
 * Linux reads /etc/passwd directly instead of calling getpwuid(): the Linux
 * release binary is statically linked against glibc, where getpwuid() loads the
 * HOST's NSS modules at runtime -- a version-mismatch crash hazard exactly on
 * the sssd/LDAP hosts (#1717's shared HPC filesystems) this message serves.
 * A directory-service account is then shown by uid only. */
static void posix_owner_name(uid_t uid, char out[POSIX_OWNER_NAME_CAP]) {
    out[0] = '\0';
#if defined(__linux__)
    FILE *passwd = cbm_fopen("/etc/passwd", "r");
    if (!passwd) {
        return;
    }
    char line[POSIX_PASSWD_LINE_CAP];
    while (fgets(line, sizeof(line), passwd)) {
        char *name_end = strchr(line, ':');
        char *password_end = name_end ? strchr(name_end + 1, ':') : NULL;
        if (!password_end || name_end == line) {
            continue;
        }
        char *uid_end = NULL;
        errno = 0;
        unsigned long line_uid = strtoul(password_end + 1, &uid_end, 10);
        if (errno == 0 && uid_end != password_end + 1 && *uid_end == ':' &&
            line_uid == (unsigned long)uid) {
            (void)snprintf(out, POSIX_OWNER_NAME_CAP, "%.*s", (int)(name_end - line), line);
            break;
        }
    }
    (void)fclose(passwd);
#else
    struct passwd entry;
    struct passwd *found = NULL;
    char storage[POSIX_PASSWD_LINE_CAP];
    if (getpwuid_r(uid, &entry, storage, sizeof(storage), &found) == 0 && found && found->pw_name) {
        (void)snprintf(out, POSIX_OWNER_NAME_CAP, "%s", found->pw_name);
    }
#endif
}

/* The foreign-owned-ancestor refusal. The remedy is the part the reader acts
 * on, so it must survive the fixed detail buffer: the path is shortened from
 * the LEFT ("...") to fit, which keeps the refusing component at its end. */
static void posix_foreign_owner_detail_set(const char *child_path, uid_t owner) {
    char name[POSIX_OWNER_NAME_CAP];
    posix_owner_name(owner, name);
    char owner_text[64];
    if (name[0]) {
        (void)snprintf(owner_text, sizeof(owner_text), "uid %ld (%s)", (long)owner, name);
    } else {
        (void)snprintf(owner_text, sizeof(owner_text), "uid %ld", (long)owner);
    }
    char tail[sizeof(ipc_validation_detail_buffer)];
    int tail_length = snprintf(tail, sizeof(tail),
                               "' is owned by %s, not by you (uid %ld) or root; that account "
                               "controls this path. Use a location whose parent directories are "
                               "yours or root's (e.g. set CBM_CACHE_DIR)",
                               owner_text, (long)geteuid());
    if (tail_length < 0) {
        return;
    }
    size_t used = (size_t)tail_length + 1; /* the opening quote */
    size_t room = used < sizeof(ipc_validation_detail_buffer)
                      ? sizeof(ipc_validation_detail_buffer) - 1 - used
                      : 0;
    size_t path_length = strlen(child_path);
    const char *ellipsis = "";
    const char *shown = child_path;
    if (path_length > room) {
        ellipsis = "...";
        shown = child_path + path_length - (room > 3 ? room - 3 : 0);
    }
    ipc_validation_detail_set("'%s%s%s", ellipsis, shown, tail);
}

static bool posix_directory_transition_secure(int parent_fd, int child_fd, const char *child_path) {
    struct stat parent;
    struct stat child;
    if (parent_fd < 0 || child_fd < 0 || !posix_directory_parent_secure(parent_fd) ||
        fstat(parent_fd, &parent) != 0 || fstat(child_fd, &child) != 0 ||
        !S_ISDIR(parent.st_mode) || !S_ISDIR(child.st_mode) ||
        !posix_directory_ancestor_owner_trusted(posix_directory_observed_owner(&parent))) {
        return false;
    }
    uid_t child_owner = posix_directory_observed_owner(&child);
    if (!posix_directory_ancestor_owner_trusted(child_owner)) {
        /* #1717: this refusal used to set no detail, so the caller printed
         * "ancestry component validation failed (errno 17)" -- a stale EEXIST
         * from the mkdirat() on the existing component, naming neither the
         * directory nor the reason. The policy is unchanged: an account that
         * owns an ancestor can rename or replace everything below it after
         * this walk, so it could redirect the private directory. Name it. */
        posix_foreign_owner_detail_set(child_path, child_owner);
        return false;
    }
    return true;
}

static int private_directory_tree_open(const char *directory_path) {
    if (!directory_path || !directory_path[0] || O_DIRECTORY == 0 || O_NOFOLLOW == 0) {
        return -1;
    }
    char *path = private_log_directory_path_copy(directory_path);
    if (!path) {
        return -1;
    }
    bool absolute = path[0] == '/';
    int current_fd = open(absolute ? "/" : ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
    bool ok = current_fd >= 0 && fd_set_cloexec(current_fd);
    char *cursor = path;
    while (ok && *cursor == '/') {
        cursor++;
    }
    bool visited = false;
    while (ok && *cursor) {
        char *component = cursor;
        while (*cursor && *cursor != '/') {
            cursor++;
        }
        char saved = *cursor;
        *cursor = '\0';
        if (strcmp(component, ".") == 0) {
            /* Relative paths may contain a harmless explicit current-dir
             * component. Parent traversal is never valid for private logs. */
        } else if (strcmp(component, "..") == 0 || !component[0]) {
            ok = false;
        } else {
            ok = posix_directory_parent_secure(current_fd);
            if (!ok) {
                /* #1537: this branch used to leave the detail empty, so the
                 * caller fell back to printing errno — which NOTHING here sets.
                 * A reporter was handed "errno 2" (ENOENT) for a permission
                 * refusal and went looking for a missing file that existed.
                 * An unset errno is not a diagnosis.
                 *
                 * The first version of that fix then named the WRONG directory.
                 * posix_directory_parent_secure() validates current_fd — the
                 * directory we are already in — but the message printed
                 * `component`, the child about to be entered. So #1537 read
                 * "ancestor '.cache'" when /Users/<user> was refusing, and
                 * #1621 read "cbm-daemon-501" when /private/tmp was. Both
                 * reporters inspected a directory that was not the one
                 * refusing, found it clean, and said so — correctly. Naming the
                 * containing directory is the difference between a report we
                 * can act on and weeks of talking past each other. */
                if (posix_fd_on_wsl_drvfs(current_fd)) {
                    /* #1687: shorter rule text so the remedy fits the buffer. */
                    ipc_validation_detail_set("%s: the directory CONTAINING '%s' is not private "
                                              "(DrvFs reports 0777). " POSIX_WSL_DRVFS_REMEDY,
                                              directory_path, component);
                } else {
                    ipc_validation_detail_set(
                        "%s: the directory CONTAINING '%s' is not a usable private-directory "
                        "parent (it must be owned by you, not world-writable, and carry no "
                        "allow-ACL). Check that containing directory, not '%s' itself",
                        directory_path, component, component);
                }
            }
            bool created = ok && mkdirat(current_fd, component, 0700) == 0;
            if (!created && errno != EEXIST) {
                ok = false;
            }
            int next_fd =
                ok ? openat(current_fd, component, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)
                   : -1;
            struct stat status;
            ok = next_fd >= 0 && fd_set_cloexec(next_fd) && fstat(next_fd, &status) == 0 &&
                 S_ISDIR(status.st_mode) &&
                 posix_directory_transition_secure(current_fd, next_fd, path);
            if (ok && created) {
                ok = status.st_uid == geteuid() && fchmod(next_fd, 0700) == 0 &&
                     cbm_macos_extended_acl_fd_clear(next_fd) &&
                     cbm_macos_extended_acl_fd_is_empty(next_fd);
            }
            if (ok) {
                (void)close(current_fd);
                current_fd = next_fd;
                visited = true;
            } else if (next_fd >= 0) {
                (void)close(next_fd);
            }
        }
        *cursor = saved;
        while (*cursor == '/') {
            cursor++;
        }
    }
    struct stat final_status;
    if (ok && !visited) {
        ipc_validation_detail_set("%s: no path components resolved", directory_path);
        ok = false;
    }
    if (ok && (fstat(current_fd, &final_status) != 0 || !S_ISDIR(final_status.st_mode))) {
        ipc_validation_detail_set("%s: final stat failed or not a directory (errno %d)",
                                  directory_path, errno);
        ok = false;
    }
    if (ok && final_status.st_uid != geteuid()) {
        ipc_validation_detail_set("%s: owner uid %ld, expected euid %ld", directory_path,
                                  (long)final_status.st_uid, (long)geteuid());
        ok = false;
    }
    if (ok && fchmod(current_fd, 0700) != 0) {
        ipc_validation_detail_set("%s: chmod 0700 failed (errno %d)", directory_path, errno);
        ok = false;
    }
    if (ok && !cbm_macos_extended_acl_fd_clear(current_fd)) {
        ipc_validation_detail_set("%s: extended ACL not clearable", directory_path);
        ok = false;
    }
    if (ok && (fstat(current_fd, &final_status) != 0 || (final_status.st_mode & 07777) != 0700)) {
        /* #1687: DrvFs without `metadata` ignores chmod; name the remedy. */
        bool drvfs = posix_fd_on_wsl_drvfs(current_fd);
        ipc_validation_detail_set("%s: mode 0%o survived chmod, expected 0700%s%s", directory_path,
                                  (unsigned)(final_status.st_mode & 07777), drvfs ? ". " : "",
                                  drvfs ? POSIX_WSL_DRVFS_REMEDY : "");
        ok = false;
    }
    if (ok && !cbm_macos_extended_acl_fd_is_empty(current_fd)) {
        ipc_validation_detail_set("%s: extended ACL still present after clear", directory_path);
        ok = false;
    }
    free(path);
    if (!ok) {
        if (current_fd >= 0) {
            (void)close(current_fd);
        }
        return -1;
    }
    return current_fd;
}

bool cbm_daemon_ipc_private_directory_secure(const char *directory_path) {
    ipc_validation_detail_set("%s", "");
    int directory_fd = private_directory_tree_open(directory_path);
    if (directory_fd < 0) {
        if (!ipc_validation_detail_buffer[0]) {
            ipc_validation_detail_set("%s: ancestry component validation failed (errno %d)",
                                      directory_path, errno);
        }
        return false;
    }
    return close(directory_fd) == 0;
}

static int private_log_file_open(int directory_fd, const char *base_name, struct stat *status_out) {
    int flags = O_WRONLY | O_APPEND | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK;
    int fd = openat(directory_fd, base_name, flags | O_CREAT | O_EXCL, 0600);
    if (fd < 0 && errno == EEXIST) {
        fd = openat(directory_fd, base_name, flags);
    }
    struct stat status;
    if (fd < 0 || !fd_set_cloexec(fd) || fchmod(fd, 0600) != 0 ||
        !private_regular_file_snapshot(directory_fd, base_name, fd, 1, &status) ||
        status.st_size < 0) {
        if (fd >= 0) {
            (void)close(fd);
        }
        return -1;
    }
    *status_out = status;
    return fd;
}

FILE *cbm_daemon_ipc_private_log_open(const char *directory_path, const char *base_name,
                                      size_t rotate_cap_bytes) {
    if (!private_log_base_name_valid(base_name) || rotate_cap_bytes == 0) {
        return NULL;
    }
    int directory_fd = private_directory_tree_open(directory_path);
    if (directory_fd < 0) {
        return NULL;
    }
    struct stat status;
    int fd = private_log_file_open(directory_fd, base_name, &status);
    bool ok = fd >= 0;
    if (ok && (uintmax_t)status.st_size > (uintmax_t)rotate_cap_bytes) {
        char rotated[NAME_MAX + 3];
        int written = snprintf(rotated, sizeof(rotated), "%s.1", base_name);
        struct stat destination;
        bool destination_ok = false;
        if (written > 0 && written < (int)sizeof(rotated)) {
            if (fstatat(directory_fd, rotated, &destination, AT_SYMLINK_NOFOLLOW) == 0) {
                destination_ok = S_ISREG(destination.st_mode) && destination.st_uid == geteuid() &&
                                 destination.st_nlink == 1;
            } else {
                destination_ok = errno == ENOENT;
            }
        }
        struct stat current;
        bool current_ok = fstatat(directory_fd, base_name, &current, AT_SYMLINK_NOFOLLOW) == 0 &&
                          S_ISREG(current.st_mode) && current.st_uid == geteuid() &&
                          current.st_nlink == 1 && current.st_dev == status.st_dev &&
                          current.st_ino == status.st_ino;
        ok = destination_ok && current_ok && close(fd) == 0;
        fd = -1;
        if (ok) {
            ok = renameat(directory_fd, base_name, directory_fd, rotated) == 0;
        }
        if (ok) {
            fd = private_log_file_open(directory_fd, base_name, &status);
            ok = fd >= 0;
        }
    }
    FILE *stream = NULL;
    if (ok) {
        stream = fdopen(fd, "ab");
        if (stream) {
            fd = -1;
        }
    }
    if (fd >= 0) {
        (void)close(fd);
    }
    (void)fsync(directory_fd);
    (void)close(directory_fd);
    return stream;
}

static bool posix_stat_ctime(const struct stat *status, int64_t *seconds_out,
                             uint32_t *nanoseconds_out) {
    if (!status || !seconds_out || !nanoseconds_out) {
        return false;
    }
#if defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    time_t raw_seconds = status->st_ctimespec.tv_sec;
    long raw_nanoseconds = status->st_ctimespec.tv_nsec;
#else
    time_t raw_seconds = status->st_ctim.tv_sec;
    long raw_nanoseconds = status->st_ctim.tv_nsec;
#endif
    int64_t seconds = (int64_t)raw_seconds;
    if ((time_t)seconds != raw_seconds || seconds < 0 || raw_nanoseconds < 0 ||
        raw_nanoseconds >= 1000000000L) {
        return false;
    }
    *seconds_out = seconds;
    *nanoseconds_out = (uint32_t)raw_nanoseconds;
    return true;
}

static bool posix_socket_identity_from_stat(const struct stat *status,
                                            posix_socket_identity_t *identity_out) {
    if (!status || !identity_out || !S_ISSOCK(status->st_mode)) {
        return false;
    }
    uint64_t device = (uint64_t)status->st_dev;
    uint64_t inode = (uint64_t)status->st_ino;
    int64_t ctime_seconds = 0;
    uint32_t ctime_nanoseconds = 0;
    if ((dev_t)device != status->st_dev || (ino_t)inode != status->st_ino ||
        !posix_stat_ctime(status, &ctime_seconds, &ctime_nanoseconds)) {
        return false;
    }
    identity_out->device = status->st_dev;
    identity_out->inode = status->st_ino;
    identity_out->ctime_seconds = ctime_seconds;
    identity_out->ctime_nanoseconds = ctime_nanoseconds;
    return true;
}

static bool posix_socket_identity_equal(const posix_socket_identity_t *left,
                                        const posix_socket_identity_t *right) {
    return left && right && left->device == right->device && left->inode == right->inode &&
           left->ctime_seconds == right->ctime_seconds &&
           left->ctime_nanoseconds == right->ctime_nanoseconds;
}

static bool posix_socket_inode_equal(const posix_socket_identity_t *left,
                                     const posix_socket_identity_t *right) {
    return left && right && left->device == right->device && left->inode == right->inode;
}

static bool posix_socket_status_secure_links(const struct stat *status, nlink_t links) {
    return status && S_ISSOCK(status->st_mode) && status->st_uid == geteuid() &&
           status->st_nlink == links && (status->st_mode & 0777) == 0600;
}

static bool posix_socket_status_secure_transport(const struct stat *status) {
    return status && S_ISSOCK(status->st_mode) && status->st_uid == geteuid() &&
           (status->st_nlink == 1 || status->st_nlink == 2) && (status->st_mode & 0777) == 0600;
}

static bool posix_socket_record_encode(const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE],
                                       const posix_socket_record_t *source,
                                       uint8_t record[POSIX_SOCKET_RECORD_SIZE]) {
    if (!magic || !source || !record) {
        return false;
    }
    mori_ipc_socket_identity_t identity = {
        .device = (uint64_t)source->identity.device,
        .inode = (uint64_t)source->identity.inode,
        .ctime_seconds = source->identity.ctime_seconds,
        .ctime_nanoseconds = source->identity.ctime_nanoseconds,
    };
    if ((dev_t)identity.device != source->identity.device ||
        (ino_t)identity.inode != source->identity.inode) {
        return false;
    }
    if (!mori_ipc_socket_record_encode(
            magic, &identity, (const uint8_t *)source->anchor_name,
            strnlen(source->anchor_name, POSIX_SOCKET_ANCHOR_NAME_CAP), record)) {
        return false;
    }
    CBM_MSAN_WRITTEN(record, POSIX_SOCKET_RECORD_SIZE);
    return true;
}

static bool posix_socket_record_decode(const uint8_t record[POSIX_SOCKET_RECORD_SIZE],
                                       const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE],
                                       posix_socket_record_t *record_out) {
    if (!record || !magic || !record_out) {
        return false;
    }
    mori_ipc_socket_identity_t identity;
    char anchor[POSIX_SOCKET_ANCHOR_NAME_CAP];
    if (!mori_ipc_socket_record_decode(magic, record, &identity, anchor)) {
        return false;
    }
    CBM_MSAN_WRITTEN(&identity, sizeof(identity));
    CBM_MSAN_WRITTEN(anchor, sizeof(anchor));
    if ((dev_t)identity.device != identity.device || (ino_t)identity.inode != identity.inode) {
        return false;
    }
    memset(record_out, 0, sizeof(*record_out));
    record_out->identity.device = (dev_t)identity.device;
    record_out->identity.inode = (ino_t)identity.inode;
    record_out->identity.ctime_seconds = identity.ctime_seconds;
    record_out->identity.ctime_nanoseconds = identity.ctime_nanoseconds;
    memcpy(record_out->anchor_name, anchor, sizeof(anchor));
    return true;
}

static bool posix_fd_write_all(int fd, const uint8_t *buffer, size_t length) {
    size_t offset = 0;
    while (offset < length) {
        ssize_t written = write(fd, buffer + offset, length - offset);
        if (written > 0) {
            offset += (size_t)written;
        } else if (written < 0 && errno == EINTR) {
            continue;
        } else {
            return false;
        }
    }
    return true;
}

/* The failing step of the most recent record publication in this process:
 * its errno (0 when a validation predicate, not a syscall, refused) and the
 * artifact name it was operating on. Read by the listener right after a
 * publish returns false. */
static int posix_publish_failure_errno;
static char posix_publish_failure_name[NAME_MAX + 1];

static void posix_publish_failure_note(int errno_value, const char *name) {
    posix_publish_failure_errno = errno_value;
    (void)snprintf(posix_publish_failure_name, sizeof(posix_publish_failure_name), "%s",
                   name ? name : "");
}

static bool posix_record_fd_write(int fd, const uint8_t *buffer, size_t length) {
    int injected =
        atomic_load_explicit(&g_posix_record_write_failure_errno_for_test, memory_order_acquire);
    if (injected != 0) {
        errno = injected;
        return false;
    }
    return posix_fd_write_all(fd, buffer, length);
}

static bool posix_fd_pread_all(int fd, uint8_t *buffer, size_t length) {
    size_t offset = 0;
    while (offset < length) {
        ssize_t count = pread(fd, buffer + offset, length - offset, (off_t)offset);
        if (count > 0) {
            offset += (size_t)count;
        } else if (count < 0 && errno == EINTR) {
            continue;
        } else {
            return false;
        }
    }
    return true;
}

typedef enum {
    POSIX_RECORD_UNSAFE = -1,
    POSIX_RECORD_ABSENT = 0,
    POSIX_RECORD_VALID = 1,
    POSIX_RECORD_UNKNOWN = 2,
} posix_record_state_t;

static posix_record_state_t posix_socket_record_read_links(
    const cbm_daemon_ipc_endpoint_t *endpoint, const char *record_name,
    const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE], nlink_t expected_links,
    posix_socket_record_t *record_out, struct stat *record_status_out) {
    if (!endpoint || !record_name || !magic || !record_out || !record_status_out ||
        !endpoint->socket_anchor_name || (expected_links != 1 && expected_links != 2) ||
        !endpoint_runtime_still_valid(endpoint)) {
        return POSIX_RECORD_UNSAFE;
    }
    int fd = openat(endpoint->dir_fd, record_name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0) {
        return errno == ENOENT ? POSIX_RECORD_ABSENT : POSIX_RECORD_UNSAFE;
    }
    struct stat before;
    struct stat after;
    struct stat by_path;
    int64_t before_ctime_seconds = 0;
    uint32_t before_ctime_nanoseconds = 0;
    int64_t after_ctime_seconds = 0;
    uint32_t after_ctime_nanoseconds = 0;
    bool metadata_safe =
        fd_set_cloexec(fd) && fstat(fd, &before) == 0 && S_ISREG(before.st_mode) &&
        before.st_uid == geteuid() && before.st_nlink == expected_links &&
        (before.st_mode & 07777) == 0600 && cbm_macos_extended_acl_fd_is_empty(fd) &&
        posix_stat_ctime(&before, &before_ctime_seconds, &before_ctime_nanoseconds);
    if (!metadata_safe) {
        (void)close(fd);
        return POSIX_RECORD_UNSAFE;
    }
    if (before.st_size != (off_t)POSIX_SOCKET_RECORD_SIZE) {
        bool still_private = private_regular_file_snapshot(endpoint->dir_fd, record_name, fd,
                                                           expected_links, NULL) &&
                             endpoint_runtime_still_valid(endpoint);
        int close_result = close(fd);
        return still_private && close_result == 0 ? POSIX_RECORD_UNKNOWN : POSIX_RECORD_UNSAFE;
    }
    uint8_t record[POSIX_SOCKET_RECORD_SIZE];
    bool read_ok = posix_fd_pread_all(fd, record, sizeof(record));
    bool stable = read_ok && fstat(fd, &after) == 0 &&
                  posix_stat_ctime(&after, &after_ctime_seconds, &after_ctime_nanoseconds) &&
                  fstatat(endpoint->dir_fd, record_name, &by_path, AT_SYMLINK_NOFOLLOW) == 0 &&
                  S_ISREG(after.st_mode) && after.st_uid == geteuid() &&
                  after.st_nlink == expected_links && (after.st_mode & 07777) == 0600 &&
                  cbm_macos_extended_acl_fd_is_empty(fd) && after.st_size == before.st_size &&
                  after.st_dev == before.st_dev && after.st_ino == before.st_ino &&
                  after_ctime_seconds == before_ctime_seconds &&
                  after_ctime_nanoseconds == before_ctime_nanoseconds && S_ISREG(by_path.st_mode) &&
                  by_path.st_uid == geteuid() && by_path.st_nlink == expected_links &&
                  (by_path.st_mode & 07777) == 0600 && by_path.st_dev == before.st_dev &&
                  by_path.st_ino == before.st_ino && endpoint_runtime_still_valid(endpoint);
    int close_result = close(fd);
    if (!stable || close_result != 0) {
        return POSIX_RECORD_UNSAFE;
    }
    if (!posix_socket_record_decode(record, magic, record_out) ||
        strcmp(record_out->anchor_name, endpoint->socket_anchor_name) != 0) {
        return POSIX_RECORD_UNKNOWN;
    }
    *record_status_out = before;
    return POSIX_RECORD_VALID;
}

static posix_record_state_t posix_socket_record_read(
    const cbm_daemon_ipc_endpoint_t *endpoint, const char *record_name,
    const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE], posix_socket_record_t *record_out,
    struct stat *record_status_out) {
    return posix_socket_record_read_links(endpoint, record_name, magic, 1, record_out,
                                          record_status_out);
}

static int posix_socket_path_identity_read(const cbm_daemon_ipc_endpoint_t *endpoint,
                                           const char *socket_name,
                                           posix_socket_identity_t *identity_out,
                                           struct stat *status_out) {
    struct stat status;
    if (!endpoint || !socket_name || !identity_out) {
        return -1;
    }
    if (fstatat(endpoint->dir_fd, socket_name, &status, AT_SYMLINK_NOFOLLOW) != 0) {
        return errno == ENOENT ? 0 : -1;
    }
    if (!posix_socket_status_secure_transport(&status) ||
        !posix_socket_identity_from_stat(&status, identity_out)) {
        return -1;
    }
    if (status_out) {
        *status_out = status;
    }
    return 1;
}

static bool posix_path_unlink_regular_if_matches(int dir_fd, const char *name, dev_t device,
                                                 ino_t inode, nlink_t links) {
    if (dir_fd < 0 || !name) {
        return false;
    }
    int fd = openat(dir_fd, name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    struct stat status;
    bool matches = fd >= 0 && fd_set_cloexec(fd) &&
                   private_regular_file_snapshot(dir_fd, name, fd, links, &status) &&
                   status.st_dev == device && status.st_ino == inode;
    if (fd >= 0 && close(fd) != 0) {
        matches = false;
    }
    return matches && unlinkat(dir_fd, name, 0) == 0;
}

static bool posix_socket_path_unlink_inode_if_matches(int dir_fd, const char *socket_name,
                                                      const posix_socket_identity_t *identity,
                                                      nlink_t links) {
    struct stat status;
    posix_socket_identity_t observed;
    return dir_fd >= 0 && socket_name && identity &&
           fstatat(dir_fd, socket_name, &status, AT_SYMLINK_NOFOLLOW) == 0 &&
           posix_socket_status_secure_links(&status, links) &&
           posix_socket_identity_from_stat(&status, &observed) &&
           posix_socket_inode_equal(&observed, identity) && unlinkat(dir_fd, socket_name, 0) == 0;
}

static bool posix_directory_sync(int dir_fd) {
    if (dir_fd < 0) {
        return false;
    }
    int result;
    do {
        result = fsync(dir_fd);
    } while (result != 0 && errno == EINTR);
    if (result == 0) {
        return true;
    }

    int sync_error = errno;
    bool unsupported = sync_error == EINVAL;
#ifdef ENOTSUP
    unsupported = unsupported || sync_error == ENOTSUP;
#endif
#ifdef EOPNOTSUPP
    unsupported = unsupported || sync_error == EOPNOTSUPP;
#endif
    /* Some POSIX filesystems, including Darwin filesystems, do not expose a
     * directory-sync operation. Record contents are still fsynced before
     * publication, and the recovery state machine accepts either atomic
     * namespace outcome after a crash. */
    return unsupported;
}

static bool posix_socket_link_pair_unlink_if_matches(const cbm_daemon_ipc_endpoint_t *endpoint,
                                                     const posix_socket_identity_t *identity) {
    posix_socket_identity_t stable = {0};
    posix_socket_identity_t anchor = {0};
    struct stat stable_status = {0};
    struct stat anchor_status = {0};
    return endpoint && identity &&
           posix_socket_path_identity_read(endpoint, endpoint->socket_name, &stable,
                                           &stable_status) == 1 &&
           posix_socket_path_identity_read(endpoint, endpoint->socket_anchor_name, &anchor,
                                           &anchor_status) == 1 &&
           stable_status.st_nlink == 2 && anchor_status.st_nlink == 2 &&
           posix_socket_identity_equal(&stable, identity) &&
           posix_socket_identity_equal(&anchor, identity) &&
           posix_socket_path_unlink_inode_if_matches(endpoint->dir_fd, endpoint->socket_name,
                                                     identity, 2) &&
           posix_socket_path_unlink_inode_if_matches(endpoint->dir_fd, endpoint->socket_anchor_name,
                                                     identity, 1);
}

static bool posix_socket_record_temp_name(const char *record_name, char temp_name[NAME_MAX + 1]) {
    if (!record_name || !temp_name) {
        return false;
    }
    int written = snprintf(temp_name, NAME_MAX + 1, "%s.tmp", record_name);
    return written > 0 && written <= NAME_MAX;
}

static int posix_record_artifact_status(const cbm_daemon_ipc_endpoint_t *endpoint, const char *name,
                                        struct stat *status_out) {
    if (!endpoint || !name || !status_out || !endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }
    struct stat status;
    if (fstatat(endpoint->dir_fd, name, &status, AT_SYMLINK_NOFOLLOW) != 0) {
        return errno == ENOENT ? 0 : -1;
    }
    if (!S_ISREG(status.st_mode) || status.st_uid != geteuid() ||
        (status.st_mode & 07777) != 0600 || (status.st_nlink != 1 && status.st_nlink != 2)) {
        return -1;
    }
    int fd = openat(endpoint->dir_fd, name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    struct stat by_handle;
    bool safe =
        fd >= 0 && fd_set_cloexec(fd) &&
        private_regular_file_snapshot(endpoint->dir_fd, name, fd, status.st_nlink, &by_handle) &&
        by_handle.st_dev == status.st_dev && by_handle.st_ino == status.st_ino;
    if (fd >= 0 && close(fd) != 0) {
        safe = false;
    }
    if (!safe) {
        return -1;
    }
    *status_out = status;
    return 1;
}

static int posix_socket_record_identity_corroborated(
    const cbm_daemon_ipc_endpoint_t *endpoint, const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE],
    const posix_socket_record_t *record) {
    if (!endpoint || !magic || !record) {
        return -1;
    }
    posix_socket_identity_t stable = {0};
    posix_socket_identity_t anchor = {0};
    struct stat stable_status = {0};
    struct stat anchor_status = {0};
    int stable_state =
        posix_socket_path_identity_read(endpoint, endpoint->socket_name, &stable, &stable_status);
    int anchor_state = posix_socket_path_identity_read(endpoint, endpoint->socket_anchor_name,
                                                       &anchor, &anchor_status);
    if (stable_state < 0 || anchor_state < 0) {
        return -1;
    }

    if (memcmp(magic, POSIX_SOCKET_PENDING_MAGIC, POSIX_SOCKET_RECORD_MAGIC_SIZE) == 0) {
        return stable_state == 0 && anchor_state == 1 && anchor_status.st_nlink == 1 &&
                       posix_socket_identity_equal(&record->identity, &anchor)
                   ? 1
                   : 0;
    }
    if (memcmp(magic, POSIX_SOCKET_MARKER_MAGIC, POSIX_SOCKET_RECORD_MAGIC_SIZE) == 0) {
        return stable_state == 1 && anchor_state == 1 && stable_status.st_nlink == 2 &&
                       anchor_status.st_nlink == 2 &&
                       posix_socket_identity_equal(&record->identity, &stable) &&
                       posix_socket_identity_equal(&record->identity, &anchor)
                   ? 1
                   : 0;
    }
    return -1;
}

/* Normalize only publication artifacts whose deterministic temp name,
 * owner/mode/link shape, encoded record, and socket phase all agree. A
 * mismatched artifact is preserved and blocks startup rather than becoming
 * deletion authority. */
static int posix_socket_record_publication_recover(
    const cbm_daemon_ipc_endpoint_t *endpoint, const char *record_name,
    const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE]) {
    char temp_name[NAME_MAX + 1];
    if (!posix_socket_record_temp_name(record_name, temp_name)) {
        return -1;
    }
    struct stat record_status = {0};
    struct stat temp_status = {0};
    int record_state = posix_record_artifact_status(endpoint, record_name, &record_status);
    int temp_state = posix_record_artifact_status(endpoint, temp_name, &temp_status);
    if (record_state < 0 || temp_state < 0) {
        return -1;
    }
    if (temp_state == 0) {
        return record_state == 0 || record_status.st_nlink == 1 ? 1 : 0;
    }

    posix_socket_record_t recovered = {0};
    struct stat recovered_status = {0};
    if (record_state == 0) {
        if (temp_status.st_nlink != 1) {
            return 0;
        }
        posix_record_state_t read_state = posix_socket_record_read_links(
            endpoint, temp_name, magic, 1, &recovered, &recovered_status);
        if (read_state != POSIX_RECORD_VALID) {
            return read_state == POSIX_RECORD_UNSAFE ? -1 : 0;
        }
    } else {
        if (record_status.st_nlink != 2 || temp_status.st_nlink != 2 ||
            record_status.st_dev != temp_status.st_dev ||
            record_status.st_ino != temp_status.st_ino) {
            return 0;
        }
        posix_record_state_t read_state = posix_socket_record_read_links(
            endpoint, record_name, magic, 2, &recovered, &recovered_status);
        if (read_state != POSIX_RECORD_VALID) {
            return read_state == POSIX_RECORD_UNSAFE ? -1 : 0;
        }
        if (recovered_status.st_dev != temp_status.st_dev ||
            recovered_status.st_ino != temp_status.st_ino) {
            return 0;
        }
    }

    int corroborated = posix_socket_record_identity_corroborated(endpoint, magic, &recovered);
    if (corroborated != 1) {
        return corroborated;
    }
    if (!posix_path_unlink_regular_if_matches(endpoint->dir_fd, temp_name, recovered_status.st_dev,
                                              recovered_status.st_ino, record_state == 1 ? 2 : 1) ||
        !posix_directory_sync(endpoint->dir_fd)) {
        return -1;
    }
    return 1;
}

static int posix_linkat_no_follow(int source_dir_fd, const char *source_name,
                                  int destination_dir_fd, const char *destination_name) {
    /* linkat without AT_SYMLINK_FOLLOW links the source entry itself, which is
     * the required no-follow behavior.  Do not pass Darwin's broader
     * AT_SYMLINK_NOFOLLOW_ANY constant: macOS 14 headers define it, but that
     * kernel rejects it for linkat with EINVAL.  The retained and validated
     * source state plus post-link inode/link-count checks retain the
     * fail-closed publication contract. */
    return linkat(source_dir_fd, source_name, destination_dir_fd, destination_name, 0);
}

static void posix_bound_socket_unlink_if_matches(int dir_fd, const char *socket_name, dev_t device,
                                                 ino_t inode) {
    struct stat status;
    if (dir_fd >= 0 && socket_name &&
        fstatat(dir_fd, socket_name, &status, AT_SYMLINK_NOFOLLOW) == 0 &&
        S_ISSOCK(status.st_mode) && status.st_uid == geteuid() && status.st_dev == device &&
        status.st_ino == inode) {
        (void)unlinkat(dir_fd, socket_name, 0);
    }
}

static bool posix_socket_record_publish(const cbm_daemon_ipc_endpoint_t *endpoint,
                                        const char *record_name,
                                        const uint8_t magic[POSIX_SOCKET_RECORD_MAGIC_SIZE],
                                        const posix_socket_record_t *source, dev_t *device_out,
                                        ino_t *inode_out) {
    if (!endpoint || !record_name || !magic || !source || !device_out || !inode_out ||
        !endpoint_runtime_still_valid(endpoint)) {
        return false;
    }
    struct stat existing;
    errno = 0;
    if (fstatat(endpoint->dir_fd, record_name, &existing, AT_SYMLINK_NOFOLLOW) == 0 ||
        errno != ENOENT) {
        posix_publish_failure_note(errno == 0 ? EEXIST : errno, record_name);
        return false;
    }
    uint8_t record[POSIX_SOCKET_RECORD_SIZE];
    if (!posix_socket_record_encode(magic, source, record)) {
        posix_publish_failure_note(0, record_name);
        return false;
    }

    char temp_name[NAME_MAX + 1];
    if (!posix_socket_record_temp_name(record_name, temp_name)) {
        posix_publish_failure_note(ENAMETOOLONG, record_name);
        return false;
    }
    int fd = openat(endpoint->dir_fd, temp_name,
                    O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK, 0600);
    if (fd < 0) {
        posix_publish_failure_note(errno, temp_name);
        return false;
    }

    struct stat created = {0};
    bool temp_exists = true;
    bool stable_linked = false;
    errno = 0;
    bool ok = fd_set_cloexec(fd) && fchmod(fd, 0600) == 0 &&
              private_regular_file_snapshot(endpoint->dir_fd, temp_name, fd, 1, &created) &&
              posix_record_fd_write(fd, record, sizeof(record)) && fsync(fd) == 0 &&
              private_regular_file_snapshot(endpoint->dir_fd, temp_name, fd, 1, &created) &&
              created.st_size == (off_t)POSIX_SOCKET_RECORD_SIZE &&
              endpoint_runtime_still_valid(endpoint);
    if (!ok) {
        posix_publish_failure_note(errno, temp_name);
    }
    if (ok) {
        posix_record_publication_stage_reached(magic, false);
        errno = 0;
        ok =
            posix_linkat_no_follow(endpoint->dir_fd, temp_name, endpoint->dir_fd, record_name) == 0;
        stable_linked = ok;
        if (!ok) {
            posix_publish_failure_note(errno, record_name);
        }
    }
    if (ok) {
        posix_record_publication_stage_reached(magic, true);
        errno = 0;
        ok = posix_path_unlink_regular_if_matches(endpoint->dir_fd, temp_name, created.st_dev,
                                                  created.st_ino, 2);
        temp_exists = !ok;
        if (!ok) {
            posix_publish_failure_note(errno, temp_name);
        }
    }
    if (ok) {
        errno = 0;
        ok = posix_directory_sync(endpoint->dir_fd);
        if (!ok) {
            posix_publish_failure_note(errno, "");
        }
    }
    errno = 0;
    if (close(fd) != 0) {
        if (ok) {
            posix_publish_failure_note(errno, temp_name);
        }
        ok = false;
    }

    posix_socket_record_t published_record;
    struct stat published_status;
    if (ok) {
        ok = posix_socket_record_read(endpoint, record_name, magic, &published_record,
                                      &published_status) == POSIX_RECORD_VALID &&
             posix_socket_identity_equal(&published_record.identity, &source->identity) &&
             strcmp(published_record.anchor_name, source->anchor_name) == 0 &&
             published_status.st_dev == created.st_dev && published_status.st_ino == created.st_ino;
        if (!ok) {
            posix_publish_failure_note(0, record_name);
        }
    }
    if (!ok) {
        if (stable_linked) {
            (void)posix_path_unlink_regular_if_matches(
                endpoint->dir_fd, record_name, created.st_dev, created.st_ino, temp_exists ? 2 : 1);
        }
        if (temp_exists) {
            (void)posix_path_unlink_regular_if_matches(endpoint->dir_fd, temp_name, created.st_dev,
                                                       created.st_ino, 1);
        }
        (void)posix_directory_sync(endpoint->dir_fd);
        return false;
    }
    *device_out = published_status.st_dev;
    *inode_out = published_status.st_ino;
    return true;
}

static bool posix_endpoint_namespace_equal(const cbm_daemon_ipc_endpoint_t *left,
                                           const cbm_daemon_ipc_endpoint_t *right) {
    return left && right && left->dir_device == right->dir_device &&
           left->dir_inode == right->dir_inode && left->socket_name && right->socket_name &&
           strcmp(left->socket_name, right->socket_name) == 0 && left->socket_anchor_name &&
           right->socket_anchor_name &&
           strcmp(left->socket_anchor_name, right->socket_anchor_name) == 0 &&
           left->socket_anchor_address && right->socket_anchor_address &&
           strcmp(left->socket_anchor_address, right->socket_anchor_address) == 0 &&
           left->socket_identity_name && right->socket_identity_name &&
           strcmp(left->socket_identity_name, right->socket_identity_name) == 0 &&
           left->socket_pending_name && right->socket_pending_name &&
           strcmp(left->socket_pending_name, right->socket_pending_name) == 0 && left->lock_name &&
           right->lock_name && strcmp(left->lock_name, right->lock_name) == 0 &&
           left->startup_v2_lock_name && right->startup_v2_lock_name &&
           strcmp(left->startup_v2_lock_name, right->startup_v2_lock_name) == 0 &&
           left->lifetime_lock_name && right->lifetime_lock_name &&
           strcmp(left->lifetime_lock_name, right->lifetime_lock_name) == 0;
}

static bool posix_named_lock_is_retained(const cbm_daemon_ipc_endpoint_t *endpoint,
                                         const char *lock_name, bool shared, int fd,
                                         const process_lock_entry_t *entry, pid_t owner_pid) {
    if (!endpoint_runtime_still_valid(endpoint) || !lock_name || fd < 0 || !entry ||
        entry->shared != shared || owner_pid != getpid()) {
        return false;
    }
    if (entry->directory_device != endpoint->dir_device ||
        entry->directory_inode != endpoint->dir_inode || !entry->lock_name ||
        strcmp(entry->lock_name, lock_name) != 0 ||
        process_lock_is_claimed(endpoint, lock_name) != 1) {
        return false;
    }

    if (!private_regular_file_snapshot(endpoint->dir_fd, lock_name, fd, 1, NULL)) {
        return false;
    }
    int lock_result;
    do {
        lock_result = flock(fd, (shared ? LOCK_SH : LOCK_EX) | LOCK_NB);
    } while (lock_result != 0 && errno == EINTR);
    return lock_result == 0;
}

static bool posix_startup_lock_matches_endpoint(const cbm_daemon_ipc_endpoint_t *endpoint,
                                                const cbm_daemon_ipc_startup_lock_t *startup_lock) {
    return startup_lock && endpoint_runtime_still_valid(startup_lock->endpoint_snapshot) &&
           posix_endpoint_namespace_equal(endpoint, startup_lock->endpoint_snapshot) &&
           posix_named_lock_is_retained(
               endpoint, endpoint->startup_v2_lock_name, false, startup_lock->startup_v2_fd,
               startup_lock->startup_v2_process_entry, startup_lock->owner_pid) &&
           posix_named_lock_is_retained(endpoint, endpoint->lock_name, true,
                                        startup_lock->legacy_fd, startup_lock->legacy_process_entry,
                                        startup_lock->owner_pid);
}

static int posix_stale_generation_cleanup_locked(const cbm_daemon_ipc_endpoint_t *endpoint) {
    /* Holding the startup lock excludes compliant starters. Reserving the
     * endpoint lifetime as well closes the check/unlink race against a caller
     * that already owns a transferred reservation. */
    cbm_daemon_ipc_lifetime_reservation_t *cleanup_reservation = NULL;
    int reservation_result =
        cbm_daemon_ipc_lifetime_reservation_try_acquire(endpoint, &cleanup_reservation);
    if (reservation_result != 1) {
        return reservation_result == 0 ? 0 : -1;
    }

    int result = -1;
    int pending_publication = posix_socket_record_publication_recover(
        endpoint, endpoint->socket_pending_name, POSIX_SOCKET_PENDING_MAGIC);
    int marker_publication = posix_socket_record_publication_recover(
        endpoint, endpoint->socket_identity_name, POSIX_SOCKET_MARKER_MAGIC);
    if (pending_publication != 1 || marker_publication != 1) {
        result = pending_publication < 0 || marker_publication < 0 ? -1 : 0;
        cbm_daemon_ipc_lifetime_reservation_release(cleanup_reservation);
        return result;
    }

    posix_socket_record_t marker = {0};
    posix_socket_record_t pending = {0};
    struct stat marker_status = {0};
    struct stat pending_status = {0};
    posix_record_state_t marker_state =
        posix_socket_record_read(endpoint, endpoint->socket_identity_name,
                                 POSIX_SOCKET_MARKER_MAGIC, &marker, &marker_status);
    posix_record_state_t pending_state =
        posix_socket_record_read(endpoint, endpoint->socket_pending_name,
                                 POSIX_SOCKET_PENDING_MAGIC, &pending, &pending_status);
    posix_socket_identity_t stable_identity = {0};
    posix_socket_identity_t anchor_identity = {0};
    struct stat stable_status = {0};
    struct stat anchor_status = {0};
    int stable_state = posix_socket_path_identity_read(endpoint, endpoint->socket_name,
                                                       &stable_identity, &stable_status);
    int anchor_state = posix_socket_path_identity_read(endpoint, endpoint->socket_anchor_name,
                                                       &anchor_identity, &anchor_status);

    if (marker_state == POSIX_RECORD_UNSAFE || pending_state == POSIX_RECORD_UNSAFE ||
        stable_state < 0 || anchor_state < 0) {
        result = -1;
        goto cleanup_done;
    }
    if (marker_state == POSIX_RECORD_UNKNOWN || pending_state == POSIX_RECORD_UNKNOWN ||
        (marker_state == POSIX_RECORD_VALID && pending_state == POSIX_RECORD_VALID &&
         !posix_socket_inode_equal(&marker.identity, &pending.identity))) {
        result = 0;
        goto cleanup_done;
    }

    /* A durable pending record may complete the commit only when both names
     * still corroborate its exact anchor inode. It never authorizes deleting
     * the stable name by itself. linkat changes ctime, so pending's pre-link
     * identity is compared by dev+ino and the final identity is captured now. */
    if (marker_state == POSIX_RECORD_ABSENT && pending_state == POSIX_RECORD_VALID &&
        stable_state == 1 && anchor_state == 1 && stable_status.st_nlink == 2 &&
        anchor_status.st_nlink == 2 &&
        posix_socket_inode_equal(&stable_identity, &anchor_identity) &&
        posix_socket_inode_equal(&pending.identity, &anchor_identity)) {
        posix_socket_record_t completed = {
            .identity = anchor_identity,
        };
        (void)snprintf(completed.anchor_name, sizeof(completed.anchor_name), "%s",
                       endpoint->socket_anchor_name);
        if (!posix_socket_record_publish(endpoint, endpoint->socket_identity_name,
                                         POSIX_SOCKET_MARKER_MAGIC, &completed,
                                         &marker_status.st_dev, &marker_status.st_ino)) {
            result = -1;
            goto cleanup_done;
        }
        marker = completed;
        marker_state = POSIX_RECORD_VALID;
    }

    if (marker_state == POSIX_RECORD_VALID) {
        bool anchor_owned =
            anchor_state == 1 && posix_socket_inode_equal(&marker.identity, &anchor_identity);
        if (stable_state == 1 && anchor_owned &&
            posix_socket_inode_equal(&stable_identity, &anchor_identity)) {
            if (stable_status.st_nlink != 2 || anchor_status.st_nlink != 2 ||
                !posix_socket_identity_equal(&marker.identity, &stable_identity) ||
                !posix_socket_identity_equal(&marker.identity, &anchor_identity)) {
                result = -1;
                goto cleanup_done;
            }
            if (!posix_socket_link_pair_unlink_if_matches(endpoint, &marker.identity)) {
                result = -1;
                goto cleanup_done;
            }
            stable_state = 0;
            anchor_state = 0;
        } else {
            /* A legacy/unknown process may have replaced stable. The retained
             * anchor proves which inode is ours; preserve every differing
             * stable socket and collect only our private publication state. */
            if (anchor_state == 1) {
                if (!anchor_owned || anchor_status.st_nlink != 1 ||
                    !posix_socket_path_unlink_inode_if_matches(
                        endpoint->dir_fd, endpoint->socket_anchor_name, &marker.identity, 1)) {
                    result = -1;
                    goto cleanup_done;
                }
                anchor_state = 0;
            }
        }

        if (!posix_path_unlink_regular_if_matches(endpoint->dir_fd, endpoint->socket_identity_name,
                                                  marker_status.st_dev, marker_status.st_ino, 1) ||
            (pending_state == POSIX_RECORD_VALID &&
             !posix_path_unlink_regular_if_matches(endpoint->dir_fd, endpoint->socket_pending_name,
                                                   pending_status.st_dev, pending_status.st_ino,
                                                   1)) ||
            !posix_directory_sync(endpoint->dir_fd)) {
            result = -1;
            goto cleanup_done;
        }
        result = stable_state == 0 ? 1 : 0;
        goto cleanup_done;
    }

    if (pending_state == POSIX_RECORD_VALID) {
        bool anchor_owned =
            anchor_state == 1 && posix_socket_inode_equal(&pending.identity, &anchor_identity);
        if (anchor_state == 1 && (!anchor_owned || anchor_status.st_nlink != 1)) {
            result = -1;
            goto cleanup_done;
        }
        if (anchor_owned && !posix_socket_path_unlink_inode_if_matches(endpoint->dir_fd,
                                                                       endpoint->socket_anchor_name,
                                                                       &pending.identity, 1)) {
            result = -1;
            goto cleanup_done;
        }
        if (!posix_path_unlink_regular_if_matches(endpoint->dir_fd, endpoint->socket_pending_name,
                                                  pending_status.st_dev, pending_status.st_ino,
                                                  1) ||
            !posix_directory_sync(endpoint->dir_fd)) {
            result = -1;
            goto cleanup_done;
        }
        result = stable_state == 0 ? 1 : 0;
        goto cleanup_done;
    }

    /* A hard kill can land after the stable link is durable but before either
     * publication record exists. With startup serialized and lifetime
     * reserved above, the exact owner-private two-name/two-link shape is
     * sufficient authority: no unrelated socket can acquire the deterministic
     * anchor name without being the same inode. Re-read both names immediately
     * before inode-matched unlinking so replacement or link-count races fail
     * closed. */
    if (stable_state == 1 && anchor_state == 1 && stable_status.st_nlink == 2 &&
        anchor_status.st_nlink == 2 &&
        posix_socket_identity_equal(&stable_identity, &anchor_identity)) {
        if (!posix_socket_link_pair_unlink_if_matches(endpoint, &stable_identity) ||
            !posix_directory_sync(endpoint->dir_fd)) {
            result = -1;
            goto cleanup_done;
        }
        result = 1;
        goto cleanup_done;
    }

    /* The deterministic generation-local anchor lets us collect the sole
     * otherwise-untrackable crash boundary: bind/listen completed but the
     * pending record was not yet durable. It never grants authority over a
     * differing stable socket, so preserve both names when one is present. */
    if (anchor_state == 1 && stable_state == 1) {
        result = 0;
        goto cleanup_done;
    }
    if (anchor_state == 1) {
        if (anchor_status.st_nlink != 1 ||
            !posix_socket_path_unlink_inode_if_matches(
                endpoint->dir_fd, endpoint->socket_anchor_name, &anchor_identity, 1) ||
            !posix_directory_sync(endpoint->dir_fd)) {
            result = -1;
            goto cleanup_done;
        }
    }
    result = stable_state == 0 ? 1 : 0;

cleanup_done:
    cbm_daemon_ipc_lifetime_reservation_release(cleanup_reservation);
    return result;
}

int cbm_daemon_ipc_stale_generation_cleanup(const cbm_daemon_ipc_endpoint_t *endpoint,
                                            const cbm_daemon_ipc_startup_lock_t *startup_lock) {
    return posix_startup_lock_matches_endpoint(endpoint, startup_lock)
               ? posix_stale_generation_cleanup_locked(endpoint)
               : -1;
}

static void posix_publication_abort(const cbm_daemon_ipc_endpoint_t *endpoint,
                                    const posix_socket_identity_t *anchor_identity,
                                    bool pending_published, const struct stat *pending_status,
                                    bool marker_published, const struct stat *marker_status) {
    if (!endpoint || !anchor_identity) {
        return;
    }
    posix_socket_identity_t stable = {0};
    posix_socket_identity_t anchor = {0};
    struct stat stable_status = {0};
    struct stat anchor_status = {0};
    int stable_state =
        posix_socket_path_identity_read(endpoint, endpoint->socket_name, &stable, &stable_status);
    int anchor_state = posix_socket_path_identity_read(endpoint, endpoint->socket_anchor_name,
                                                       &anchor, &anchor_status);
    if (stable_state == 1 && anchor_state == 1 && stable_status.st_nlink == 2 &&
        anchor_status.st_nlink == 2 && posix_socket_inode_equal(&stable, anchor_identity) &&
        posix_socket_inode_equal(&anchor, anchor_identity) &&
        posix_socket_path_unlink_inode_if_matches(endpoint->dir_fd, endpoint->socket_name,
                                                  anchor_identity, 2)) {
        anchor_status.st_nlink = 1;
    }
    if (anchor_state == 1 && anchor_status.st_nlink == 1 &&
        posix_socket_inode_equal(&anchor, anchor_identity)) {
        (void)posix_socket_path_unlink_inode_if_matches(
            endpoint->dir_fd, endpoint->socket_anchor_name, anchor_identity, 1);
    }
    if (marker_published && marker_status) {
        (void)posix_path_unlink_regular_if_matches(endpoint->dir_fd, endpoint->socket_identity_name,
                                                   marker_status->st_dev, marker_status->st_ino, 1);
    }
    if (pending_published && pending_status) {
        (void)posix_path_unlink_regular_if_matches(endpoint->dir_fd, endpoint->socket_pending_name,
                                                   pending_status->st_dev, pending_status->st_ino,
                                                   1);
    }
    (void)posix_directory_sync(endpoint->dir_fd);
}

cbm_daemon_ipc_listener_t *cbm_daemon_ipc_listen_reserved(
    const cbm_daemon_ipc_endpoint_t *endpoint,
    cbm_daemon_ipc_lifetime_reservation_t **reservation_io) {
    cbm_daemon_ipc_lifetime_reservation_t *lifetime_reservation =
        reservation_io ? *reservation_io : NULL;
    ipc_listen_failure_reset();
    posix_publish_failure_note(0, NULL);
    const char *runtime_dir = endpoint ? endpoint->runtime_dir : NULL;
    if (!lifetime_reservation_matches_endpoint(endpoint, lifetime_reservation)) {
        ipc_listen_failed(runtime_dir, "reservation_validation", 0, NULL);
        return NULL;
    }
    /* Stale removal happens only under the startup lock, before a daemon host
     * transfers this lifetime reservation. The listener path itself never
     * connects to, classifies, or removes pre-existing artifacts. */
    char identity_temp_name[NAME_MAX + 1];
    char pending_temp_name[NAME_MAX + 1];
    if (!posix_socket_record_temp_name(endpoint->socket_identity_name, identity_temp_name) ||
        !posix_socket_record_temp_name(endpoint->socket_pending_name, pending_temp_name)) {
        ipc_listen_failed(runtime_dir, "temp_names", ENAMETOOLONG, endpoint->socket_pending_name);
        return NULL;
    }
    struct stat existing;
    const char *required_absent[] = {
        endpoint->socket_name,         endpoint->socket_anchor_name, endpoint->socket_identity_name,
        endpoint->socket_pending_name, identity_temp_name,           pending_temp_name,
    };
    bool namespace_absent = true;
    const char *occupied_name = "";
    int occupied_errno = 0;
    for (size_t index = 0; index < sizeof(required_absent) / sizeof(required_absent[0]); index++) {
        errno = 0;
        if (fstatat(endpoint->dir_fd, required_absent[index], &existing, AT_SYMLINK_NOFOLLOW) ==
                0 ||
            errno != ENOENT) {
            namespace_absent = false;
            occupied_name = required_absent[index];
            occupied_errno = errno == 0 ? EEXIST : errno;
            break;
        }
    }
    if (!endpoint_runtime_still_valid(endpoint) || !namespace_absent) {
        ipc_listen_failed(runtime_dir, "namespace_validation", occupied_errno, occupied_name);
        return NULL;
    }

    int fd = local_socket_new();
    if (fd < 0) {
        ipc_listen_failed(runtime_dir, "socket_creation", errno, NULL);
        return NULL;
    }
    cbm_daemon_ipc_listener_t *listener = calloc(1, sizeof(*listener));
    if (!listener) {
        ipc_listen_failed(runtime_dir, "listener_allocation", ENOMEM, NULL);
        (void)close(fd);
        return NULL;
    }
    listener->fd = fd;
    listener->dir_fd = dup(endpoint->dir_fd);
    listener->runtime_dir = string_copy(endpoint->runtime_dir);
    listener->dir_device = endpoint->dir_device;
    listener->dir_inode = endpoint->dir_inode;
    listener->address = string_copy(endpoint->address);
    listener->socket_name = string_copy(endpoint->socket_name);
    listener->socket_anchor_name = string_copy(endpoint->socket_anchor_name);
    listener->socket_identity_name = string_copy(endpoint->socket_identity_name);
    listener->socket_pending_name = string_copy(endpoint->socket_pending_name);
    listener->owner_pid = getpid();
    if (listener->dir_fd < 0 || !fd_set_cloexec(listener->dir_fd) || !listener->runtime_dir ||
        !listener->address || !listener->socket_name || !listener->socket_anchor_name ||
        !listener->socket_identity_name || !listener->socket_pending_name) {
        ipc_listen_failed(runtime_dir, "listener_initialization",
                          listener->dir_fd < 0 ? errno : ENOMEM, NULL);
        if (listener->dir_fd >= 0) {
            (void)close(listener->dir_fd);
        }
        (void)close(fd);
        free(listener->runtime_dir);
        free(listener->address);
        free(listener->socket_name);
        free(listener->socket_anchor_name);
        free(listener->socket_identity_name);
        free(listener->socket_pending_name);
        free(listener);
        return NULL;
    }

    struct sockaddr_un address;
    socklen_t address_length;
    if (!unix_address_set(&address, endpoint->socket_anchor_address, &address_length)) {
        ipc_listen_failed(runtime_dir, "socket_address", ENAMETOOLONG,
                          endpoint->socket_anchor_name);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }
    if (bind(fd, (const struct sockaddr *)&address, address_length) != 0) {
        ipc_listen_failed(runtime_dir, "socket_bind", errno, endpoint->socket_anchor_name);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }

    struct stat bound_status;
    errno = 0;
    bool bound_path_ok = fstatat(endpoint->dir_fd, endpoint->socket_anchor_name, &bound_status,
                                 AT_SYMLINK_NOFOLLOW) == 0 &&
                         S_ISSOCK(bound_status.st_mode) && bound_status.st_uid == geteuid();
    struct stat anchor_status = {0};
    bool secured =
        bound_path_ok && fchmodat(endpoint->dir_fd, endpoint->socket_anchor_name, 0600, 0) == 0 &&
        fstatat(endpoint->dir_fd, endpoint->socket_anchor_name, &anchor_status,
                AT_SYMLINK_NOFOLLOW) == 0 &&
        posix_socket_status_secure_links(&anchor_status, 1) &&
        anchor_status.st_dev == bound_status.st_dev && anchor_status.st_ino == bound_status.st_ino;
    posix_socket_identity_t anchor_identity = {0};
    if (!secured || listen(fd, 32) != 0 ||
        fstatat(endpoint->dir_fd, endpoint->socket_anchor_name, &anchor_status,
                AT_SYMLINK_NOFOLLOW) != 0 ||
        !posix_socket_status_secure_links(&anchor_status, 1) ||
        anchor_status.st_dev != bound_status.st_dev ||
        anchor_status.st_ino != bound_status.st_ino ||
        !posix_socket_identity_from_stat(&anchor_status, &anchor_identity) ||
        !posix_directory_sync(endpoint->dir_fd)) {
        int security_errno = errno;
        if (bound_path_ok) {
            posix_bound_socket_unlink_if_matches(endpoint->dir_fd, endpoint->socket_anchor_name,
                                                 bound_status.st_dev, bound_status.st_ino);
        }
        ipc_listen_failed(runtime_dir, "socket_security", security_errno,
                          endpoint->socket_anchor_name);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }
    listener->socket_identity = anchor_identity;
    posix_publication_stage_reached(CBM_DAEMON_IPC_POSIX_PUBLICATION_ANCHOR_DURABLE);

    posix_socket_record_t pending = {
        .identity = anchor_identity,
    };
    (void)snprintf(pending.anchor_name, sizeof(pending.anchor_name), "%s",
                   endpoint->socket_anchor_name);
    struct stat pending_status = {0};
    bool pending_published = posix_socket_record_publish(
        endpoint, endpoint->socket_pending_name, POSIX_SOCKET_PENDING_MAGIC, &pending,
        &pending_status.st_dev, &pending_status.st_ino);
    if (!pending_published) {
        ipc_listen_failed(runtime_dir, "pending_publication", posix_publish_failure_errno,
                          posix_publish_failure_name);
        posix_publication_abort(endpoint, &anchor_identity, false, NULL, false, NULL);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }
    posix_publication_stage_reached(CBM_DAEMON_IPC_POSIX_PUBLICATION_PENDING_DURABLE);

    errno = 0;
    bool stable_linked = posix_linkat_no_follow(endpoint->dir_fd, endpoint->socket_anchor_name,
                                                endpoint->dir_fd, endpoint->socket_name) == 0 &&
                         posix_directory_sync(endpoint->dir_fd);
    int stable_errno = stable_linked ? 0 : errno;
    posix_socket_identity_t stable_identity = {0};
    posix_socket_identity_t committed_identity = {0};
    struct stat stable_status = {0};
    struct stat committed_anchor_status = {0};
    bool stable_valid =
        stable_linked &&
        posix_socket_path_identity_read(endpoint, endpoint->socket_name, &stable_identity,
                                        &stable_status) == 1 &&
        posix_socket_path_identity_read(endpoint, endpoint->socket_anchor_name, &committed_identity,
                                        &committed_anchor_status) == 1 &&
        stable_status.st_nlink == 2 && committed_anchor_status.st_nlink == 2 &&
        posix_socket_identity_equal(&stable_identity, &committed_identity) &&
        posix_socket_inode_equal(&anchor_identity, &committed_identity);
    if (!stable_valid) {
        ipc_listen_failed(runtime_dir, "stable_publication", stable_errno, endpoint->socket_name);
        posix_publication_abort(endpoint, &anchor_identity, pending_published, &pending_status,
                                false, NULL);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }
    listener->socket_identity = committed_identity;
    posix_publication_stage_reached(CBM_DAEMON_IPC_POSIX_PUBLICATION_STABLE_DURABLE);

    posix_socket_record_t marker = {
        .identity = committed_identity,
    };
    (void)snprintf(marker.anchor_name, sizeof(marker.anchor_name), "%s",
                   endpoint->socket_anchor_name);
    struct stat marker_status = {0};
    bool marker_published = posix_socket_record_publish(
        endpoint, endpoint->socket_identity_name, POSIX_SOCKET_MARKER_MAGIC, &marker,
        &marker_status.st_dev, &marker_status.st_ino);
    if (!marker_published) {
        ipc_listen_failed(runtime_dir, "marker_publication", posix_publish_failure_errno,
                          posix_publish_failure_name);
        posix_publication_abort(endpoint, &committed_identity, pending_published, &pending_status,
                                false, NULL);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }
    listener->identity_device = marker_status.st_dev;
    listener->identity_inode = marker_status.st_ino;
    posix_publication_stage_reached(CBM_DAEMON_IPC_POSIX_PUBLICATION_MARKER_DURABLE);

    errno = 0;
    if (!posix_path_unlink_regular_if_matches(endpoint->dir_fd, endpoint->socket_pending_name,
                                              pending_status.st_dev, pending_status.st_ino, 1) ||
        !posix_directory_sync(endpoint->dir_fd)) {
        ipc_listen_failed(runtime_dir, "pending_removal", errno, endpoint->socket_pending_name);
        posix_publication_abort(endpoint, &committed_identity, true, &pending_status,
                                marker_published, &marker_status);
        cbm_daemon_ipc_listener_close(listener);
        return NULL;
    }
    posix_publication_stage_reached(CBM_DAEMON_IPC_POSIX_PUBLICATION_PENDING_REMOVED);
    listener->lifetime_reservation = lifetime_reservation;
    *reservation_io = NULL;
    return listener;
}

cbm_daemon_ipc_listener_t *cbm_daemon_ipc_listen(const cbm_daemon_ipc_endpoint_t *endpoint) {
    cbm_daemon_ipc_startup_lock_t *startup_lock = NULL;
    if (cbm_daemon_ipc_startup_lock_try_acquire(endpoint, &startup_lock) != 1) {
        return NULL;
    }
    cbm_daemon_ipc_lifetime_reservation_t *reservation = NULL;
    cbm_daemon_ipc_participant_guard_t *participant_guard = NULL;
    if (cbm_daemon_ipc_stale_generation_cleanup(endpoint, startup_lock) != 1 ||
        cbm_daemon_ipc_participant_guard_try_join(endpoint, &participant_guard) != 1 ||
        cbm_daemon_ipc_lifetime_reservation_try_acquire(endpoint, &reservation) != 1) {
        ipc_participant_guard_release_complete(&participant_guard);
        ipc_startup_lock_release_complete(&startup_lock);
        return NULL;
    }
    cbm_daemon_ipc_listener_t *listener = cbm_daemon_ipc_listen_reserved(endpoint, &reservation);
    if (listener) {
        listener->participant_guard = participant_guard;
        participant_guard = NULL;
    }
    cbm_daemon_ipc_lifetime_reservation_release(reservation);
    ipc_participant_guard_release_complete(&participant_guard);
    ipc_startup_lock_release_complete(&startup_lock);
    return listener;
}

static void posix_listener_artifacts_remove_if_matches(cbm_daemon_ipc_listener_t *listener) {
    if (!listener || listener->dir_fd < 0 || !listener->socket_name ||
        !listener->socket_anchor_name || !listener->socket_identity_name ||
        !listener->socket_pending_name || listener->owner_pid != getpid()) {
        return;
    }
    cbm_daemon_ipc_endpoint_t view = {
        .runtime_dir = listener->runtime_dir,
        .dir_device = listener->dir_device,
        .dir_inode = listener->dir_inode,
        .socket_name = listener->socket_name,
        .socket_anchor_name = listener->socket_anchor_name,
        .socket_identity_name = listener->socket_identity_name,
        .socket_pending_name = listener->socket_pending_name,
        .dir_fd = listener->dir_fd,
    };
    posix_socket_record_t marker = {0};
    posix_socket_record_t pending = {0};
    struct stat marker_status = {0};
    struct stat pending_status = {0};
    posix_record_state_t marker_state = posix_socket_record_read(
        &view, listener->socket_identity_name, POSIX_SOCKET_MARKER_MAGIC, &marker, &marker_status);
    posix_record_state_t pending_state =
        posix_socket_record_read(&view, listener->socket_pending_name, POSIX_SOCKET_PENDING_MAGIC,
                                 &pending, &pending_status);
    bool marker_matches = marker_state == POSIX_RECORD_VALID &&
                          marker_status.st_dev == listener->identity_device &&
                          marker_status.st_ino == listener->identity_inode &&
                          posix_socket_identity_equal(&marker.identity, &listener->socket_identity);
    bool pending_matches =
        pending_state == POSIX_RECORD_ABSENT ||
        (pending_state == POSIX_RECORD_VALID &&
         posix_socket_inode_equal(&pending.identity, &listener->socket_identity));
    if (!marker_matches || !pending_matches) {
        return;
    }

    posix_socket_identity_t stable = {0};
    posix_socket_identity_t anchor = {0};
    struct stat stable_status = {0};
    struct stat anchor_status = {0};
    int stable_state =
        posix_socket_path_identity_read(&view, listener->socket_name, &stable, &stable_status);
    int anchor_state = posix_socket_path_identity_read(&view, listener->socket_anchor_name, &anchor,
                                                       &anchor_status);
    if (stable_state < 0 || anchor_state < 0) {
        return;
    }
    bool anchor_owned =
        anchor_state == 1 && posix_socket_inode_equal(&anchor, &listener->socket_identity);
    if (stable_state == 1 && anchor_owned && posix_socket_inode_equal(&stable, &anchor)) {
        if (stable_status.st_nlink != 2 || anchor_status.st_nlink != 2 ||
            !posix_socket_identity_equal(&stable, &listener->socket_identity) ||
            !posix_socket_identity_equal(&anchor, &listener->socket_identity) ||
            !posix_socket_path_unlink_inode_if_matches(listener->dir_fd, listener->socket_name,
                                                       &listener->socket_identity, 2) ||
            !posix_socket_path_unlink_inode_if_matches(
                listener->dir_fd, listener->socket_anchor_name, &listener->socket_identity, 1)) {
            return;
        }
    } else if (anchor_state == 1) {
        if (!anchor_owned || anchor_status.st_nlink != 1 ||
            !posix_socket_path_unlink_inode_if_matches(
                listener->dir_fd, listener->socket_anchor_name, &listener->socket_identity, 1)) {
            return;
        }
    }

    if (!posix_path_unlink_regular_if_matches(listener->dir_fd, listener->socket_identity_name,
                                              listener->identity_device, listener->identity_inode,
                                              1)) {
        return;
    }
    if (pending_state == POSIX_RECORD_VALID &&
        !posix_path_unlink_regular_if_matches(listener->dir_fd, listener->socket_pending_name,
                                              pending_status.st_dev, pending_status.st_ino, 1)) {
        return;
    }
    (void)posix_directory_sync(listener->dir_fd);
}

void cbm_daemon_ipc_listener_close(cbm_daemon_ipc_listener_t *listener) {
    if (!listener) {
        return;
    }
    if (listener->fd >= 0) {
        (void)close(listener->fd);
        listener->fd = -1;
    }
    if (listener->dir_fd >= 0) {
        posix_listener_artifacts_remove_if_matches(listener);
        (void)close(listener->dir_fd);
    }
    cbm_daemon_ipc_lifetime_reservation_release(listener->lifetime_reservation);
    ipc_participant_guard_release_complete(&listener->participant_guard);
    free(listener->runtime_dir);
    free(listener->address);
    free(listener->socket_name);
    free(listener->socket_anchor_name);
    free(listener->socket_identity_name);
    free(listener->socket_pending_name);
    free(listener);
}

/* Touch results: 1 refreshed, 0 lost (the path no longer names the owned
 * file), -1 transient (a still-valid file could not be refreshed). Touch
 * through the held descriptor only after proving the path still names it:
 * refreshing by path would keep a replacement inode fresh and hide the loss
 * (#2178). */
static int posix_touch_fold(int result, int next) {
    return result == 0 || next == 0 ? 0 : (result < 0 || next < 0 ? -1 : 1);
}

/* Whether base_name still names the regular file (device, inode): 1 yes,
 * 0 proven not (absent, another inode, a symlink or other non-regular
 * entry), -1 undetermined (any other lookup failure, e.g. EIO or ESTALE). */
static int posix_path_names_inode(int directory_fd, const char *base_name, dev_t device,
                                  ino_t inode) {
    struct stat by_path;
    if (fstatat(directory_fd, base_name, &by_path, AT_SYMLINK_NOFOLLOW) != 0) {
        return errno == ENOENT ? 0 : -1;
    }
    return S_ISREG(by_path.st_mode) && by_path.st_dev == device && by_path.st_ino == inode ? 1 : 0;
}

static int posix_held_file_touch(int directory_fd, const char *base_name, int fd) {
    struct stat by_handle;
    if (fstat(fd, &by_handle) != 0) {
        return -1;
    }
    int identity =
        by_handle.st_nlink == 0
            ? 0
            : posix_path_names_inode(directory_fd, base_name, by_handle.st_dev, by_handle.st_ino);
    if (identity <= 0) {
        return identity;
    }
    return futimens(fd, NULL) == 0 ? 1 : -1;
}

static int posix_held_lock_touch(int directory_fd, const process_lock_entry_t *entry, int fd) {
    return entry ? posix_held_file_touch(directory_fd, entry->lock_name, fd) : 0;
}

static int posix_identity_marker_touch(const cbm_daemon_ipc_listener_t *listener) {
    /* The marker is not held open. Classify by path first, so a symlink or
     * other replacement is loss; only then reopen it to refresh, where a
     * failure (EMFILE, EACCES) says nothing about the file and is transient. */
    int identity = posix_path_names_inode(listener->dir_fd, listener->socket_identity_name,
                                          listener->identity_device, listener->identity_inode);
    if (identity <= 0) {
        return identity;
    }
    int marker_fd = openat(listener->dir_fd, listener->socket_identity_name,
                           O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (marker_fd < 0) {
        return errno == ENOENT ? 0 : -1;
    }
    struct stat marker_status;
    int result = -1;
    if (fstat(marker_fd, &marker_status) == 0) {
        /* Replaced between the lookup and the open. */
        result = marker_status.st_dev != listener->identity_device ||
                         marker_status.st_ino != listener->identity_inode
                     ? 0
                     : (futimens(marker_fd, NULL) == 0 ? 1 : -1);
    }
    (void)close(marker_fd);
    return result;
}

int cbm_daemon_ipc_listener_touch(cbm_daemon_ipc_listener_t *listener,
                                  cbm_daemon_ipc_participant_guard_t *external_guard) {
    if (!listener || listener->dir_fd < 0 || listener->owner_pid != getpid() ||
        !listener->lifetime_reservation) {
        return 0;
    }
    int result =
        posix_held_lock_touch(listener->dir_fd, listener->lifetime_reservation->process_entry,
                              listener->lifetime_reservation->fd);
    const cbm_daemon_ipc_participant_guard_t *guards[] = {listener->participant_guard,
                                                          external_guard};
    for (size_t i = 0; i < sizeof(guards) / sizeof(guards[0]); i++) {
        if (guards[i]) {
            result = posix_touch_fold(result, posix_held_lock_touch(listener->dir_fd,
                                                                    guards[i]->legacy_process_entry,
                                                                    guards[i]->legacy_fd));
        }
    }
    return posix_touch_fold(result, posix_identity_marker_touch(listener));
}

int cbm_daemon_ipc_accept(cbm_daemon_ipc_listener_t *listener, uint32_t timeout_ms,
                          cbm_daemon_ipc_connection_t **connection_out) {
    if (connection_out) {
        *connection_out = NULL;
    }
    if (!listener || listener->fd < 0 || listener->owner_pid != getpid() || !connection_out) {
        return -1;
    }
    uint64_t deadline_ms = ipc_deadline_after(timeout_ms);
    for (;;) {
        int ready = poll_until(listener->fd, POLLIN, deadline_ms);
        if (ready != 1) {
            return ready;
        }
        int fd = accept(listener->fd, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
                continue;
            }
            return -1;
        }
        if (!fd_set_cloexec(fd) || !fd_set_nonblocking(fd) || !socket_disable_sigpipe(fd) ||
            !socket_peer_is_current_user(fd)) {
            (void)close(fd);
            return -1;
        }
        cbm_daemon_ipc_connection_t *connection = malloc(sizeof(*connection));
        if (!connection) {
            (void)close(fd);
            return -1;
        }
        connection->fd = fd;
        atomic_init(&connection->poisoned, false);
        *connection_out = connection;
        return 1;
    }
}

int cbm_daemon_ipc_endpoint_probe(const cbm_daemon_ipc_endpoint_t *endpoint, uint32_t timeout_ms) {
    if (!endpoint_runtime_still_valid(endpoint)) {
        return -1;
    }
    struct stat status;
    if (fstatat(endpoint->dir_fd, endpoint->socket_name, &status, AT_SYMLINK_NOFOLLOW) != 0) {
        return errno == ENOENT ? 0 : -1;
    }
    if (!posix_socket_status_secure_transport(&status)) {
        return -1;
    }

    int fd = local_socket_new();
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_un address;
    socklen_t address_length;
    if (!unix_address_set(&address, endpoint->address, &address_length)) {
        (void)close(fd);
        return -1;
    }

    int connected = local_socket_connect(fd, &address, address_length);
    int connect_error = connected == 0 ? 0 : errno;
    if (connected == 0) {
        bool authenticated = socket_peer_is_current_user(fd);
        (void)close(fd);
        return authenticated ? 1 : -1;
    }
    if (connect_error == ENOENT) {
        (void)close(fd);
        return 0;
    }
    if (connect_error == ECONNREFUSED) {
        /* BSD-derived kernels may report ECONNREFUSED when the listen queue
         * is full. A validated owner-only socket path therefore fails closed
         * as active; treating it as stale could permit an in-place update of
         * a running daemon. */
        (void)close(fd);
        return 1;
    }
    if (connect_error == EAGAIN || connect_error == EWOULDBLOCK) {
        /* A secure listening socket whose accept queue is full is active. */
        (void)close(fd);
        return 1;
    }
    if (connect_error != EINPROGRESS) {
        (void)close(fd);
        return -1;
    }

    int ready = poll_until(fd, POLLOUT, ipc_deadline_after(timeout_ms));
    int socket_error = 0;
    socklen_t error_length = sizeof(socket_error);
    if (ready == 0) {
        /* Still pending against a validated local socket: conservatively
         * active, most commonly a saturated accept queue. */
        (void)close(fd);
        return 1;
    }
    if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &socket_error, &error_length) != 0) {
        (void)close(fd);
        return -1;
    }
    if (socket_error == 0) {
        bool authenticated = socket_peer_is_current_user(fd);
        (void)close(fd);
        return authenticated ? 1 : -1;
    }
    (void)close(fd);
    if (socket_error == ENOENT) {
        return 0;
    }
    if (socket_error == ECONNREFUSED) {
        return 1;
    }
    if (socket_error == EAGAIN || socket_error == EWOULDBLOCK || socket_error == EINPROGRESS) {
        return 1;
    }
    return -1;
}

cbm_daemon_ipc_connection_t *cbm_daemon_ipc_connect(const cbm_daemon_ipc_endpoint_t *endpoint,
                                                    uint32_t timeout_ms) {
    if (!endpoint_runtime_still_valid(endpoint)) {
        return NULL;
    }
    uint64_t deadline_ms = ipc_deadline_after(timeout_ms);
    for (;;) {
        struct stat status;
        if (fstatat(endpoint->dir_fd, endpoint->socket_name, &status, AT_SYMLINK_NOFOLLOW) != 0) {
            int path_error = errno;
            if (path_error == ENOENT && ipc_retry_pause(deadline_ms)) {
                continue;
            }
            return NULL;
        }
        if (!posix_socket_status_secure_transport(&status)) {
            return NULL;
        }

        int fd = local_socket_new();
        if (fd < 0) {
            return NULL;
        }
        struct sockaddr_un address;
        socklen_t address_length;
        if (!unix_address_set(&address, endpoint->address, &address_length)) {
            (void)close(fd);
            return NULL;
        }

        int result = local_socket_connect(fd, &address, address_length);
        int connect_error = result == 0 ? 0 : errno;
        if (result != 0 && connect_error != EINPROGRESS && connect_error != EAGAIN &&
            connect_error != EWOULDBLOCK) {
            (void)close(fd);
            if ((connect_error == ENOENT || connect_error == ECONNREFUSED) &&
                ipc_retry_pause(deadline_ms)) {
                continue;
            }
            return NULL;
        }
        if (result != 0) {
            int ready = poll_until(fd, POLLOUT, deadline_ms);
            int socket_error = 0;
            socklen_t error_length = sizeof(socket_error);
            if (ready != 1 ||
                getsockopt(fd, SOL_SOCKET, SO_ERROR, &socket_error, &error_length) != 0) {
                (void)close(fd);
                return NULL;
            }
            if (socket_error != 0) {
                (void)close(fd);
                if ((socket_error == ENOENT || socket_error == ECONNREFUSED) &&
                    ipc_retry_pause(deadline_ms)) {
                    continue;
                }
                return NULL;
            }
        }
        if (!socket_peer_is_current_user(fd)) {
            (void)close(fd);
            return NULL;
        }

        cbm_daemon_ipc_connection_t *connection = malloc(sizeof(*connection));
        if (!connection) {
            (void)close(fd);
            return NULL;
        }
        connection->fd = fd;
        atomic_init(&connection->poisoned, false);
        return connection;
    }
}

void cbm_daemon_ipc_connection_close(cbm_daemon_ipc_connection_t *connection) {
    if (!connection) {
        return;
    }
    if (connection->fd >= 0) {
        (void)close(connection->fd);
    }
    free(connection);
}

void cbm_daemon_ipc_connection_drain(cbm_daemon_ipc_connection_t *connection, uint32_t timeout_ms) {
    /* POSIX stream sockets deliver buffered data after close; the final
     * response cannot be lost to an immediate close, so no wait is needed. */
    (void)connection;
    (void)timeout_ms;
}

void cbm_daemon_ipc_connection_interrupt(cbm_daemon_ipc_connection_t *connection) {
    if (connection && connection->fd >= 0) {
        (void)shutdown(connection->fd, SHUT_RDWR);
    }
}

uint64_t cbm_daemon_ipc_connection_peer_pid(const cbm_daemon_ipc_connection_t *connection) {
    if (!connection || connection->fd < 0 || !socket_peer_is_current_user(connection->fd)) {
        return 0;
    }
#if defined(__linux__)
    struct ucred credentials;
    socklen_t length = sizeof(credentials);
    if (getsockopt(connection->fd, SOL_SOCKET, SO_PEERCRED, &credentials, &length) != 0 ||
        length != sizeof(credentials) || credentials.uid != geteuid() || credentials.pid <= 0) {
        return 0;
    }
    return (uint64_t)credentials.pid;
#elif defined(__FreeBSD__)
    struct xucred credentials;
    socklen_t length = sizeof(credentials);
    if (getsockopt(connection->fd, SOL_LOCAL, LOCAL_PEERCRED, &credentials, &length) != 0 ||
        length != sizeof(credentials) || credentials.cr_version != XUCRED_VERSION ||
        credentials.cr_uid != geteuid() || credentials.cr_pid <= 0) {
        return 0;
    }
    return (uint64_t)credentials.cr_pid;
#elif defined(SOL_LOCAL) && defined(LOCAL_PEERPID)
    pid_t peer_pid = 0;
    socklen_t length = sizeof(peer_pid);
    if (getsockopt(connection->fd, SOL_LOCAL, LOCAL_PEERPID, &peer_pid, &length) != 0 ||
        length != sizeof(peer_pid) || peer_pid <= 0) {
        return 0;
    }
    return (uint64_t)peer_pid;
#elif defined(SOL_LOCAL) && defined(LOCAL_PEEREID)
    struct unpcbid peer_id;
    socklen_t length = sizeof(peer_id);
    if (getsockopt(connection->fd, SOL_LOCAL, LOCAL_PEEREID, &peer_id, &length) != 0 ||
        length != sizeof(peer_id) || peer_id.unp_pid <= 0) {
        return 0;
    }
    return (uint64_t)peer_id.unp_pid;
#else
    return 0;
#endif
}

int cbm_daemon_ipc_startup_lock_try_acquire(const cbm_daemon_ipc_endpoint_t *endpoint,
                                            cbm_daemon_ipc_startup_lock_t **lock_out) {
    if (lock_out) {
        *lock_out = NULL;
    }
    if (!lock_out || !endpoint) {
        return -1;
    }
    int startup_v2_fd = -1;
    process_lock_entry_t *startup_v2_process_entry = NULL;
    int startup_v2_result = posix_named_lock_try_acquire(endpoint, endpoint->startup_v2_lock_name,
                                                         &startup_v2_fd, &startup_v2_process_entry);
    if (startup_v2_result != 1) {
        return startup_v2_result;
    }
    int legacy_fd = -1;
    process_lock_entry_t *legacy_process_entry = NULL;
    int legacy_result = posix_named_shared_lock_try_acquire(endpoint, endpoint->lock_name,
                                                            &legacy_fd, &legacy_process_entry);
    if (legacy_result != 1) {
        posix_named_lock_release(startup_v2_fd, startup_v2_process_entry);
        return legacy_result;
    }
    cbm_daemon_ipc_startup_lock_t *lock = calloc(1, sizeof(*lock));
    if (lock) {
        lock->endpoint_snapshot = endpoint_snapshot_new(endpoint);
    }
    if (!lock || !lock->endpoint_snapshot) {
        if (lock) {
            cbm_daemon_ipc_endpoint_free(lock->endpoint_snapshot);
        }
        free(lock);
        posix_named_lock_release(legacy_fd, legacy_process_entry);
        posix_named_lock_release(startup_v2_fd, startup_v2_process_entry);
        return -1;
    }
    lock->startup_v2_fd = startup_v2_fd;
    lock->startup_v2_process_entry = startup_v2_process_entry;
    lock->legacy_fd = legacy_fd;
    lock->legacy_process_entry = legacy_process_entry;
    lock->owner_pid = getpid();
    *lock_out = lock;
    return 1;
}

int cbm_daemon_ipc_generation_probe_under_startup_lock(
    const cbm_daemon_ipc_endpoint_t *endpoint, const cbm_daemon_ipc_startup_lock_t *startup_lock) {
    if (!posix_startup_lock_matches_endpoint(endpoint, startup_lock) || startup_lock->prepared) {
        return -1;
    }
    int cleanup = cbm_daemon_ipc_stale_generation_cleanup(endpoint, startup_lock);
    if (cleanup == 1) {
        return 0;
    }
    return cleanup == 0 ? 1 : -1;
}

bool cbm_daemon_ipc_startup_lock_prepare_handoff(cbm_daemon_ipc_startup_lock_t *lock) {
    if (!lock || !lock->endpoint_snapshot) {
        return false;
    }
    if (lock->prepared) {
        return true;
    }
    lock->prepared = cbm_daemon_ipc_stale_generation_cleanup(lock->endpoint_snapshot, lock) == 1;
    return lock->prepared;
}

bool cbm_daemon_ipc_startup_lock_release(cbm_daemon_ipc_startup_lock_t **lock_io) {
    if (!lock_io) {
        return false;
    }
    cbm_daemon_ipc_startup_lock_t *lock = *lock_io;
    if (!lock) {
        return true;
    }
    if (lock->owner_pid != getpid()) {
        return false;
    }
    posix_named_lock_release(lock->legacy_fd, lock->legacy_process_entry);
    posix_named_lock_release(lock->startup_v2_fd, lock->startup_v2_process_entry);
    cbm_daemon_ipc_endpoint_free(lock->endpoint_snapshot);
    free(lock);
    *lock_io = NULL;
    return true;
}

int cbm_daemon_ipc_participant_guard_try_join(const cbm_daemon_ipc_endpoint_t *endpoint,
                                              cbm_daemon_ipc_participant_guard_t **guard_out) {
    if (guard_out) {
        *guard_out = NULL;
    }
    if (!endpoint || !guard_out) {
        return -1;
    }
    int legacy_fd = -1;
    process_lock_entry_t *legacy_process_entry = NULL;
    int result = posix_named_shared_lock_try_acquire(endpoint, endpoint->lock_name, &legacy_fd,
                                                     &legacy_process_entry);
    if (result != 1) {
        return result;
    }
    cbm_daemon_ipc_participant_guard_t *guard = calloc(1, sizeof(*guard));
    if (!guard) {
        posix_named_lock_release(legacy_fd, legacy_process_entry);
        return -1;
    }
    guard->legacy_fd = legacy_fd;
    guard->legacy_process_entry = legacy_process_entry;
    guard->owner_pid = getpid();
    *guard_out = guard;
    return 1;
}

bool cbm_daemon_ipc_participant_guard_release(cbm_daemon_ipc_participant_guard_t **guard_io) {
    if (!guard_io) {
        return false;
    }
    cbm_daemon_ipc_participant_guard_t *guard = *guard_io;
    if (!guard) {
        return true;
    }
    if (guard->legacy_fd < 0 || !guard->legacy_process_entry || guard->owner_pid != getpid()) {
        return false;
    }
    posix_named_lock_release(guard->legacy_fd, guard->legacy_process_entry);
    free(guard);
    *guard_io = NULL;
    return true;
}

int cbm_daemon_ipc_participant_guard_touch(const cbm_daemon_ipc_endpoint_t *endpoint,
                                           cbm_daemon_ipc_participant_guard_t *guard) {
    if (!endpoint || !guard || guard->owner_pid != getpid()) {
        return 0;
    }
    return posix_held_lock_touch(endpoint->dir_fd, guard->legacy_process_entry, guard->legacy_fd);
}

int cbm_daemon_ipc_local_transition_try_acquire(
    const cbm_daemon_ipc_endpoint_t *endpoint, cbm_daemon_ipc_local_transition_t **transition_out) {
    if (transition_out) {
        *transition_out = NULL;
    }
    if (!endpoint || !transition_out) {
        return -1;
    }
    int startup_v2_fd = -1;
    process_lock_entry_t *startup_v2_process_entry = NULL;
    int startup_v2_result = posix_named_lock_try_acquire(endpoint, endpoint->startup_v2_lock_name,
                                                         &startup_v2_fd, &startup_v2_process_entry);
    if (startup_v2_result != 1) {
        return startup_v2_result;
    }
    int legacy_fd = -1;
    process_lock_entry_t *legacy_process_entry = NULL;
    int legacy_result = posix_named_shared_lock_try_acquire(endpoint, endpoint->lock_name,
                                                            &legacy_fd, &legacy_process_entry);
    if (legacy_result != 1) {
        posix_named_lock_release(startup_v2_fd, startup_v2_process_entry);
        return legacy_result;
    }
    cbm_daemon_ipc_local_transition_t *transition = calloc(1, sizeof(*transition));
    if (!transition) {
        posix_named_lock_release(legacy_fd, legacy_process_entry);
        posix_named_lock_release(startup_v2_fd, startup_v2_process_entry);
        return -1;
    }
    transition->startup_v2_fd = startup_v2_fd;
    transition->startup_v2_process_entry = startup_v2_process_entry;
    transition->legacy_fd = legacy_fd;
    transition->legacy_process_entry = legacy_process_entry;
    transition->endpoint = endpoint;
    transition->owner_pid = getpid();
    *transition_out = transition;
    return 1;
}

int cbm_daemon_ipc_local_transition_seal_legacy(cbm_daemon_ipc_local_transition_t *transition) {
    if (!transition || !transition->endpoint ||
        !posix_named_lock_is_retained(
            transition->endpoint, transition->endpoint->startup_v2_lock_name, false,
            transition->startup_v2_fd, transition->startup_v2_process_entry,
            transition->owner_pid) ||
        !posix_named_lock_is_retained(transition->endpoint, transition->endpoint->lock_name, true,
                                      transition->legacy_fd, transition->legacy_process_entry,
                                      transition->owner_pid) ||
        transition->work_begun) {
        return -1;
    }
    if (transition->sealed) {
        return 1;
    }
    int lifetime = cbm_daemon_ipc_lifetime_reservation_probe(transition->endpoint);
    int result = lifetime == 1   ? 1
                 : lifetime == 0 ? posix_stale_generation_cleanup_locked(transition->endpoint)
                                 : -1;
    if (result == 1) {
        transition->sealed = true;
    }
    return result;
}

int cbm_daemon_ipc_local_transition_lifetime_probe(
    const cbm_daemon_ipc_endpoint_t *endpoint,
    const cbm_daemon_ipc_local_transition_t *transition) {
    if (!transition || !transition->sealed || !transition->endpoint || transition->work_begun ||
        !posix_endpoint_namespace_equal(endpoint, transition->endpoint) ||
        !posix_named_lock_is_retained(
            endpoint, endpoint->startup_v2_lock_name, false, transition->startup_v2_fd,
            transition->startup_v2_process_entry, transition->owner_pid) ||
        !posix_named_lock_is_retained(endpoint, endpoint->lock_name, true, transition->legacy_fd,
                                      transition->legacy_process_entry, transition->owner_pid)) {
        return -1;
    }
    return cbm_daemon_ipc_lifetime_reservation_probe(endpoint);
}

bool cbm_daemon_ipc_local_transition_begin_work(cbm_daemon_ipc_local_transition_t *transition) {
    if (!transition || !transition->sealed || transition->work_begun || !transition->endpoint ||
        !posix_named_lock_is_retained(
            transition->endpoint, transition->endpoint->startup_v2_lock_name, false,
            transition->startup_v2_fd, transition->startup_v2_process_entry,
            transition->owner_pid) ||
        !posix_named_lock_is_retained(transition->endpoint, transition->endpoint->lock_name, true,
                                      transition->legacy_fd, transition->legacy_process_entry,
                                      transition->owner_pid)) {
        return false;
    }
    posix_named_lock_release(transition->startup_v2_fd, transition->startup_v2_process_entry);
    transition->startup_v2_fd = -1;
    transition->startup_v2_process_entry = NULL;
    transition->work_begun = true;
    return true;
}

int cbm_daemon_ipc_local_transition_try_release(cbm_daemon_ipc_local_transition_t **transition_io) {
    if (!transition_io) {
        return CBM_DAEMON_IPC_RELEASE_ERROR;
    }
    cbm_daemon_ipc_local_transition_t *transition = *transition_io;
    if (!transition) {
        return CBM_DAEMON_IPC_RELEASE_COMPLETE;
    }
    if (transition->legacy_fd < 0 || !transition->legacy_process_entry ||
        transition->owner_pid != getpid() ||
        (!transition->work_begun &&
         (transition->startup_v2_fd < 0 || !transition->startup_v2_process_entry))) {
        return CBM_DAEMON_IPC_RELEASE_ERROR;
    }
    posix_named_lock_release(transition->legacy_fd, transition->legacy_process_entry);
    if (!transition->work_begun) {
        posix_named_lock_release(transition->startup_v2_fd, transition->startup_v2_process_entry);
    }
    free(transition);
    *transition_io = NULL;
    return CBM_DAEMON_IPC_RELEASE_COMPLETE;
}

bool cbm_daemon_ipc_local_transition_release(cbm_daemon_ipc_local_transition_t **transition_io) {
    return cbm_daemon_ipc_local_transition_try_release(transition_io) ==
           CBM_DAEMON_IPC_RELEASE_COMPLETE;
}

static void connection_poison(cbm_daemon_ipc_connection_t *connection) {
    atomic_store_explicit(&connection->poisoned, true, memory_order_release);
}

static bool connection_is_poisoned(cbm_daemon_ipc_connection_t *connection) {
    return atomic_load_explicit(&connection->poisoned, memory_order_acquire);
}

static void connection_mark_written(const void *buffer, size_t length) {
    (void)buffer;
    (void)length;
    CBM_MSAN_WRITTEN(buffer, length);
}

static const mori_ipc_transfer_ops_t transfer_ops = {
    .io_once = connection_io_once,
    .is_poisoned = connection_is_poisoned,
    .mark_written = connection_mark_written,
    .poison = connection_poison,
    .alloc = malloc,
    .free = free,
};

bool cbm_daemon_ipc_send_frame(cbm_daemon_ipc_connection_t *connection,
                               cbm_daemon_frame_type_t type, uint16_t flags, const void *payload,
                               uint32_t length) {
    return connection &&
           mori_ipc_send(connection, &transfer_ops, ipc_deadline_after(CBM_DAEMON_IPC_SEND_TIMEOUT_MS),
                         (int)type, flags, payload, length);
}

static int ipc_receive(cbm_daemon_ipc_connection_t *connection, uint32_t timeout_ms,
                       uint32_t max_payload_length, bool after_failed_send,
                       cbm_daemon_frame_t *frame_out, uint8_t **payload_out) {
    if (payload_out) {
        *payload_out = NULL;
    }
    if (!connection || !frame_out || !payload_out ||
        (!after_failed_send && connection_is_poisoned(connection))) {
        return -1;
    }
    if (after_failed_send) {
        connection_poison(connection);
    }
    memset(frame_out, 0, sizeof(*frame_out));
    mori_ipc_received_frame_t frame;
    int result = mori_ipc_receive(connection, &transfer_ops, ipc_deadline_after(timeout_ms),
                                  max_payload_length, after_failed_send, &frame);
    if (result == 1) {
        CBM_MSAN_WRITTEN(&frame, sizeof(frame));
        frame_out->type = (cbm_daemon_frame_type_t)frame.kind;
        frame_out->flags = frame.flags;
        frame_out->length = frame.length;
        *payload_out = frame.payload;
    }
    return result;
}

int cbm_daemon_ipc_receive_frame_bounded(cbm_daemon_ipc_connection_t *connection,
                                         uint32_t timeout_ms, uint32_t max_payload_length,
                                         cbm_daemon_frame_t *frame_out, uint8_t **payload_out) {
    return ipc_receive(connection, timeout_ms, max_payload_length, false, frame_out, payload_out);
}

int cbm_daemon_ipc_receive_frame(cbm_daemon_ipc_connection_t *connection, uint32_t timeout_ms,
                                 cbm_daemon_frame_t *frame_out, uint8_t **payload_out) {
    return cbm_daemon_ipc_receive_frame_bounded(connection, timeout_ms, CBM_DAEMON_MAX_FRAME_SIZE,
                                                frame_out, payload_out);
}

int cbm_daemon_ipc_receive_frame_after_failed_send(cbm_daemon_ipc_connection_t *connection,
                                                   uint32_t timeout_ms, uint32_t max_payload_length,
                                                   cbm_daemon_frame_t *frame_out,
                                                   uint8_t **payload_out) {
    return ipc_receive(connection, timeout_ms, max_payload_length, true, frame_out, payload_out);
}
