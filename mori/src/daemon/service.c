/*
 * service.c — Stable daemon rendezvous, exact-build policy, and conflict log.
 */
#include "daemon/service.h"

#include "daemon/service_internal.h"

#include "foundation/sha256.h"

#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum {
    DAEMON_SERVICE_PATH_CAP = 4096,
    DAEMON_SERVICE_IO_CAP = 64 * 1024,
    DAEMON_SERVICE_ESCAPED_VERSION_CAP = (CBM_DAEMON_VERSION_TEXT_SIZE - 1) * 6 + 1,
    DAEMON_SERVICE_LOG_RECORD_CAP = 1536,
};

static cbm_daemon_conflict_log_test_hook_fn g_conflict_log_test_hook;
static void *g_conflict_log_test_context;

void cbm_daemon_conflict_log_set_test_hook(cbm_daemon_conflict_log_test_hook_fn hook,
                                           void *context) {
    g_conflict_log_test_context = context;
    g_conflict_log_test_hook = hook;
}

static void conflict_log_test_hook(cbm_daemon_conflict_log_test_stage_t stage) {
    if (g_conflict_log_test_hook) {
        g_conflict_log_test_hook(g_conflict_log_test_context, stage);
    }
}

static bool bounded_length(const char *value, size_t cap, size_t *length_out) {
    if (!value || cap == 0) {
        return false;
    }
    for (size_t i = 0; i < cap; i++) {
        if (value[i] == '\0') {
            if (length_out) {
                *length_out = i;
            }
            return true;
        }
    }
    return false;
}

static bool version_valid(const char *version) {
    size_t length = 0;
    if (!bounded_length(version, CBM_DAEMON_VERSION_TEXT_SIZE, &length) || length == 0) {
        return false;
    }
    /* Version text reaches stderr and a persistent JSON log. Keep it printable
     * ASCII so an untrusted HELLO cannot inject terminal control sequences or
     * malformed UTF-8 into either diagnostic channel. */
    for (size_t i = 0; i < length; i++) {
        unsigned char ch = (unsigned char)version[i];
        if (ch < 0x20 || ch > 0x7e) {
            return false;
        }
    }
    return true;
}

static bool fingerprint_valid(const char *fingerprint) {
    size_t length = 0;
    if (!bounded_length(fingerprint, CBM_DAEMON_BUILD_FINGERPRINT_SIZE, &length) ||
        length != CBM_SHA256_HEX_LEN) {
        return false;
    }
    for (size_t i = 0; i < length; i++) {
        char ch = fingerprint[i];
        if (!((ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f'))) {
            return false;
        }
    }
    return true;
}

static bool optional_fingerprint_valid(const char *fingerprint) {
    return !fingerprint || !fingerprint[0] || fingerprint_valid(fingerprint);
}

static bool identity_valid(const cbm_daemon_build_identity_t *identity) {
    return identity && version_valid(identity->semantic_version) &&
           fingerprint_valid(identity->build_fingerprint) &&
           optional_fingerprint_valid(identity->cache_fingerprint) && identity->protocol_abi != 0 &&
           identity->store_abi != 0 && identity->feature_abi != 0;
}

static bool conflict_status_valid(cbm_daemon_hello_status_t status) {
    return status >= CBM_DAEMON_HELLO_VERSION_CONFLICT && status <= CBM_DAEMON_HELLO_CACHE_CONFLICT;
}

static bool conflict_valid(const cbm_daemon_conflict_t *conflict) {
    return conflict && conflict_status_valid(conflict->status) &&
           version_valid(conflict->active_version) &&
           fingerprint_valid(conflict->active_build_fingerprint) &&
           version_valid(conflict->requested_version) &&
           fingerprint_valid(conflict->requested_build_fingerprint) &&
           (conflict->status != CBM_DAEMON_HELLO_CACHE_CONFLICT ||
            (fingerprint_valid(conflict->active_cache_fingerprint) &&
             fingerprint_valid(conflict->requested_cache_fingerprint)));
}

static const char *conflict_reason(cbm_daemon_hello_status_t status) {
    switch (status) {
    case CBM_DAEMON_HELLO_VERSION_CONFLICT:
        return "version";
    case CBM_DAEMON_HELLO_BUILD_CONFLICT:
        return "build";
    case CBM_DAEMON_HELLO_PROTOCOL_ABI_CONFLICT:
        return "protocol_abi";
    case CBM_DAEMON_HELLO_STORE_ABI_CONFLICT:
        return "store_abi";
    case CBM_DAEMON_HELLO_FEATURE_ABI_CONFLICT:
        return "feature_abi";
    case CBM_DAEMON_HELLO_CACHE_CONFLICT:
        return "cache_root";
    default:
        return NULL;
    }
}

static void digest_to_hex(const uint8_t digest[CBM_SHA256_DIGEST_LEN],
                          char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    static const char hex[] = "0123456789abcdef";
    for (size_t i = 0; i < CBM_SHA256_DIGEST_LEN; i++) {
        out[i * 2] = hex[digest[i] >> 4];
        out[i * 2 + 1] = hex[digest[i] & 0x0f];
    }
    out[CBM_SHA256_HEX_LEN] = '\0';
}

bool cbm_daemon_rendezvous_key(char out[CBM_DAEMON_KEY_SIZE]) {
    if (!out) {
        return false;
    }
    /* This product-domain string is intentionally the only key input. Account
     * isolation comes from the authenticated IPC runtime, not spoofable text. */
    static const unsigned char domain[] = "codebase-memory-mcp:coordination-daemon";
    uint64_t hash = 14695981039346656037ULL;
    for (size_t i = 0; i < sizeof(domain) - 1; i++) {
        hash ^= domain[i];
        hash *= 1099511628211ULL;
    }
    int written = snprintf(out, CBM_DAEMON_KEY_SIZE, "%016llx", (unsigned long long)hash);
    if (written != (int)CBM_DAEMON_KEY_SIZE - 1) {
        out[0] = '\0';
        return false;
    }
    return true;
}

cbm_daemon_hello_status_t cbm_daemon_hello_compare(const cbm_daemon_build_identity_t *active,
                                                   const cbm_daemon_build_identity_t *requested,
                                                   cbm_daemon_conflict_t *conflict_out) {
    if (conflict_out) {
        memset(conflict_out, 0, sizeof(*conflict_out));
        conflict_out->status = CBM_DAEMON_HELLO_INVALID;
    }
    if (!conflict_out || !identity_valid(active) || !identity_valid(requested)) {
        return CBM_DAEMON_HELLO_INVALID;
    }

    (void)snprintf(conflict_out->active_version, sizeof(conflict_out->active_version), "%s",
                   active->semantic_version);
    (void)snprintf(conflict_out->active_build_fingerprint,
                   sizeof(conflict_out->active_build_fingerprint), "%s", active->build_fingerprint);
    (void)snprintf(conflict_out->requested_version, sizeof(conflict_out->requested_version), "%s",
                   requested->semantic_version);
    (void)snprintf(conflict_out->requested_build_fingerprint,
                   sizeof(conflict_out->requested_build_fingerprint), "%s",
                   requested->build_fingerprint);
    if (active->cache_fingerprint) {
        (void)snprintf(conflict_out->active_cache_fingerprint,
                       sizeof(conflict_out->active_cache_fingerprint), "%s",
                       active->cache_fingerprint);
    }
    if (requested->cache_fingerprint) {
        (void)snprintf(conflict_out->requested_cache_fingerprint,
                       sizeof(conflict_out->requested_cache_fingerprint), "%s",
                       requested->cache_fingerprint);
    }

    cbm_daemon_hello_status_t status = CBM_DAEMON_HELLO_COMPATIBLE;
    if (strcmp(active->semantic_version, requested->semantic_version) != 0) {
        status = CBM_DAEMON_HELLO_VERSION_CONFLICT;
    } else if (strcmp(active->build_fingerprint, requested->build_fingerprint) != 0) {
        status = CBM_DAEMON_HELLO_BUILD_CONFLICT;
    } else if (active->protocol_abi != requested->protocol_abi) {
        status = CBM_DAEMON_HELLO_PROTOCOL_ABI_CONFLICT;
    } else if (active->store_abi != requested->store_abi) {
        status = CBM_DAEMON_HELLO_STORE_ABI_CONFLICT;
    } else if (active->feature_abi != requested->feature_abi) {
        status = CBM_DAEMON_HELLO_FEATURE_ABI_CONFLICT;
    }
    conflict_out->status = status;
    return status;
}

bool cbm_daemon_conflict_format(const cbm_daemon_conflict_t *conflict, char *out, size_t out_size) {
    if (!out || out_size == 0) {
        return false;
    }
    out[0] = '\0';
    const char *reason = conflict ? conflict_reason(conflict->status) : NULL;
    if (!reason || !conflict_valid(conflict)) {
        return false;
    }
    int written;
    if (conflict->status == CBM_DAEMON_HELLO_CACHE_CONFLICT) {
        written =
            snprintf(out, out_size,
                     "CBM could not start because the active account daemon uses a "
                     "different cache directory (active cache %s; requested cache %s). "
                     "Close all CBM sessions and commands, then retry with one "
                     "consistent CBM_CACHE_DIR.",
                     conflict->active_cache_fingerprint, conflict->requested_cache_fingerprint);
    } else {
        written = snprintf(out, out_size,
                           "CBM could not start because a conflicting CBM process is active "
                           "(%s; active version %s, build %s; requested version %s, build %s). "
                           "Close all CBM sessions and commands, then retry.",
                           reason, conflict->active_version, conflict->active_build_fingerprint,
                           conflict->requested_version, conflict->requested_build_fingerprint);
    }
    if (written < 0 || (size_t)written >= out_size) {
        out[0] = '\0';
        return false;
    }
    return true;
}

static bool json_escape_version(const char *value, char out[DAEMON_SERVICE_ESCAPED_VERSION_CAP]) {
    static const char hex[] = "0123456789abcdef";
    size_t length = 0;
    if (!version_valid(value) || !bounded_length(value, CBM_DAEMON_VERSION_TEXT_SIZE, &length)) {
        return false;
    }
    size_t used = 0;
    for (size_t i = 0; i < length; i++) {
        unsigned char ch = (unsigned char)value[i];
        if (ch == '"' || ch == '\\') {
            if (used + 2 >= DAEMON_SERVICE_ESCAPED_VERSION_CAP) {
                return false;
            }
            out[used++] = '\\';
            out[used++] = (char)ch;
        } else if (ch < 0x20) {
            if (used + 6 >= DAEMON_SERVICE_ESCAPED_VERSION_CAP) {
                return false;
            }
            out[used++] = '\\';
            out[used++] = 'u';
            out[used++] = '0';
            out[used++] = '0';
            out[used++] = hex[ch >> 4];
            out[used++] = hex[ch & 0x0f];
        } else {
            if (used + 1 >= DAEMON_SERVICE_ESCAPED_VERSION_CAP) {
                return false;
            }
            out[used++] = (char)ch;
        }
    }
    out[used] = '\0';
    return true;
}

static bool conflict_log_record(const cbm_daemon_conflict_t *conflict,
                                char out[DAEMON_SERVICE_LOG_RECORD_CAP], size_t *length_out) {
    char active[DAEMON_SERVICE_ESCAPED_VERSION_CAP];
    char requested[DAEMON_SERVICE_ESCAPED_VERSION_CAP];
    const char *reason = conflict ? conflict_reason(conflict->status) : NULL;
    if (!length_out || !reason || !conflict_valid(conflict) ||
        !json_escape_version(conflict->active_version, active) ||
        !json_escape_version(conflict->requested_version, requested)) {
        return false;
    }
    time_t timestamp = time(NULL);
    if (timestamp == (time_t)-1) {
        return false;
    }
    int written;
    if (conflict->status == CBM_DAEMON_HELLO_CACHE_CONFLICT) {
        written = snprintf(out, DAEMON_SERVICE_LOG_RECORD_CAP,
                           "{\"event\":\"daemon.version_conflict\",\"timestamp_unix_s\":%lld,"
                           "\"reason\":\"%s\",\"active_cache\":\"%s\","
                           "\"requested_cache\":\"%s\",\"active_version\":\"%s\","
                           "\"active_build\":\"%s\",\"requested_version\":\"%s\","
                           "\"requested_build\":\"%s\"}\n",
                           (long long)timestamp, reason, conflict->active_cache_fingerprint,
                           conflict->requested_cache_fingerprint, active,
                           conflict->active_build_fingerprint, requested,
                           conflict->requested_build_fingerprint);
    } else {
        written = snprintf(out, DAEMON_SERVICE_LOG_RECORD_CAP,
                           "{\"event\":\"daemon.version_conflict\",\"timestamp_unix_s\":%lld,"
                           "\"reason\":\"%s\","
                           "\"active_version\":\"%s\",\"active_build\":\"%s\","
                           "\"requested_version\":\"%s\",\"requested_build\":\"%s\"}\n",
                           (long long)timestamp, reason, active, conflict->active_build_fingerprint,
                           requested, conflict->requested_build_fingerprint);
    }
    if (written < 0 || written >= DAEMON_SERVICE_LOG_RECORD_CAP) {
        return false;
    }
    *length_out = (size_t)written;
    return true;
}

#include <fcntl.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

static bool fd_cloexec(int fd) {
    int flags = fcntl(fd, F_GETFD);
    return flags >= 0 && (flags & FD_CLOEXEC || fcntl(fd, F_SETFD, flags | FD_CLOEXEC) == 0);
}

static bool fd_regular_current_user(int fd, struct stat *status_out) {
    struct stat status;
    if (fstat(fd, &status) != 0 || !S_ISREG(status.st_mode) || status.st_uid != geteuid() ||
        status.st_nlink != 1) {
        return false;
    }
    if (status_out) {
        *status_out = status;
    }
    return true;
}

static bool fd_regular(int fd, struct stat *status_out) {
    struct stat status;
    if (fstat(fd, &status) != 0 || !S_ISREG(status.st_mode)) {
        return false;
    }
    if (status_out) {
        *status_out = status;
    }
    return true;
}

bool cbm_daemon_build_fingerprint_native_file(uintptr_t native_file,
                                              char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!out) {
        return false;
    }
    out[0] = '\0';
    if (native_file > INT_MAX) {
        return false;
    }
    int fd = (int)native_file;
    struct stat before;
    if (fd < 0 || !fd_regular(fd, &before) || before.st_size < 0) {
        return false;
    }

    cbm_sha256_ctx context;
    cbm_sha256_init(&context);
    unsigned char buffer[DAEMON_SERVICE_IO_CAP];
    off_t offset = 0;
    bool ok = true;
    while (offset < before.st_size) {
        off_t remaining = before.st_size - offset;
        size_t request = remaining < (off_t)sizeof(buffer) ? (size_t)remaining : sizeof(buffer);
        ssize_t count = pread(fd, buffer, request, offset);
        if (count > 0) {
            cbm_sha256_update(&context, buffer, (size_t)count);
            offset += (off_t)count;
        } else if (count == 0) {
            ok = false;
            break;
        } else if (errno != EINTR) {
            ok = false;
            break;
        }
    }
    struct stat after;
    ok = ok && fstat(fd, &after) == 0 && before.st_dev == after.st_dev &&
         before.st_ino == after.st_ino && before.st_size == after.st_size &&
         offset == after.st_size;
    if (!ok) {
        return false;
    }
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(&context, digest);
    digest_to_hex(digest, out);
    return true;
}

bool cbm_daemon_build_fingerprint_file(const char *path,
                                       char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!out) {
        return false;
    }
    out[0] = '\0';
    size_t path_length = 0;
    if (!bounded_length(path, DAEMON_SERVICE_PATH_CAP, &path_length) || path_length == 0) {
        return false;
    }
    int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    bool ok =
        fd >= 0 && fd_cloexec(fd) && cbm_daemon_build_fingerprint_native_file((uintptr_t)fd, out);
    if (fd >= 0 && close(fd) != 0) {
        ok = false;
    }
    if (!ok) {
        out[0] = '\0';
    }
    return ok;
}

typedef struct {
    int dir_fd;
    char storage[DAEMON_SERVICE_PATH_CAP];
    char *base;
    char rotated[NAME_MAX + 3];
    char lock[NAME_MAX + 1];
} posix_log_path_t;

static void posix_log_path_close(posix_log_path_t *path) {
    if (path && path->dir_fd >= 0) {
        (void)close(path->dir_fd);
        path->dir_fd = -1;
    }
}

static bool posix_log_path_open(const char *log_path, posix_log_path_t *path) {
    size_t length = 0;
    if (!path || !bounded_length(log_path, sizeof(path->storage), &length) || length == 0) {
        return false;
    }
    memset(path, 0, sizeof(*path));
    path->dir_fd = -1;
    memcpy(path->storage, log_path, length + 1);
    char *slash = strrchr(path->storage, '/');
    const char *parent = ".";
    if (slash) {
        path->base = slash + 1;
        if (slash == path->storage) {
            parent = "/";
        } else {
            *slash = '\0';
            parent = path->storage;
        }
    } else {
        path->base = path->storage;
    }
    size_t base_length = strlen(path->base);
    if (base_length == 0 || base_length > NAME_MAX - 5 || strcmp(path->base, ".") == 0 ||
        strcmp(path->base, "..") == 0) {
        return false;
    }
    int rotated_written = snprintf(path->rotated, sizeof(path->rotated), "%s.1", path->base);
    int lock_written = snprintf(path->lock, sizeof(path->lock), "%s.lock", path->base);
    if (rotated_written < 0 || (size_t)rotated_written >= sizeof(path->rotated) ||
        lock_written < 0 || (size_t)lock_written >= sizeof(path->lock)) {
        return false;
    }
    path->dir_fd = open(parent, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
    struct stat parent_status;
    if (path->dir_fd < 0 || !fd_cloexec(path->dir_fd) || fstat(path->dir_fd, &parent_status) != 0 ||
        !S_ISDIR(parent_status.st_mode) || parent_status.st_uid != geteuid() ||
        (parent_status.st_mode & 0022) != 0) {
        posix_log_path_close(path);
        return false;
    }
    return true;
}

static int posix_lock_file_open(const posix_log_path_t *path, bool *created_out) {
    int flags = O_RDWR | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK;
    int fd = openat(path->dir_fd, path->lock, flags | O_CREAT | O_EXCL, 0600);
    bool created = fd >= 0;
    if (fd < 0 && errno == EEXIST) {
        fd = openat(path->dir_fd, path->lock, flags);
    }
    struct stat status;
    struct stat by_path;
    if (fd < 0 || !fd_cloexec(fd) || !fd_regular_current_user(fd, &status) ||
        fchmod(fd, 0600) != 0 ||
        fstatat(path->dir_fd, path->lock, &by_path, AT_SYMLINK_NOFOLLOW) != 0 ||
        !S_ISREG(by_path.st_mode) || by_path.st_uid != geteuid() || by_path.st_nlink != 1 ||
        status.st_dev != by_path.st_dev || status.st_ino != by_path.st_ino) {
        if (fd >= 0) {
            (void)close(fd);
        }
        return -1;
    }
    *created_out = created;
    return fd;
}

static bool posix_lock_exclusive(int fd) {
    while (flock(fd, LOCK_EX) != 0) {
        if (errno != EINTR) {
            return false;
        }
    }
    return true;
}

static int posix_log_file_open(const posix_log_path_t *path, struct stat *status_out,
                               bool *created_out) {
    int flags = O_RDWR | O_APPEND | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK;
    int fd = openat(path->dir_fd, path->base, flags | O_CREAT | O_EXCL, 0600);
    bool created = fd >= 0;
    if (fd < 0 && errno == EEXIST) {
        fd = openat(path->dir_fd, path->base, flags);
    }
    struct stat status;
    struct stat by_path;
    if (fd < 0 || !fd_cloexec(fd) || !fd_regular_current_user(fd, &status) ||
        fchmod(fd, 0600) != 0 ||
        fstatat(path->dir_fd, path->base, &by_path, AT_SYMLINK_NOFOLLOW) != 0 ||
        !S_ISREG(by_path.st_mode) || status.st_dev != by_path.st_dev ||
        status.st_ino != by_path.st_ino) {
        if (fd >= 0) {
            (void)close(fd);
        }
        return -1;
    }
    *status_out = status;
    *created_out = created;
    return fd;
}

static bool posix_complete_write(int fd, const char *record, size_t record_length,
                                 off_t original_size) {
    size_t written = 0;
    while (written < record_length) {
        ssize_t count = write(fd, record + written, record_length - written);
        if (count > 0) {
            written += (size_t)count;
        } else if (count < 0 && errno == EINTR) {
            continue;
        } else {
            (void)ftruncate(fd, original_size);
            return false;
        }
    }
    while (fsync(fd) != 0) {
        if (errno != EINTR) {
            (void)ftruncate(fd, original_size);
            return false;
        }
    }
    return true;
}

static bool posix_sync(int fd) {
    for (;;) {
        if (fsync(fd) == 0) {
            return true;
        }
        if (errno != EINTR) {
            return false;
        }
    }
}

static bool posix_log_refresh_locked(const posix_log_path_t *path, int fd,
                                     struct stat *status_out) {
    struct stat current;
    struct stat by_path;
    if (!fd_regular_current_user(fd, &current) || current.st_size < 0 ||
        fstatat(path->dir_fd, path->base, &by_path, AT_SYMLINK_NOFOLLOW) != 0 ||
        !S_ISREG(by_path.st_mode) || current.st_dev != by_path.st_dev ||
        current.st_ino != by_path.st_ino) {
        return false;
    }
    *status_out = current;
    return true;
}

static bool posix_log_append(const char *log_path, const char *record, size_t record_length,
                             size_t cap_bytes) {
    posix_log_path_t path;
    if (!posix_log_path_open(log_path, &path)) {
        return false;
    }
    bool lock_created = false;
    int lock_fd = posix_lock_file_open(&path, &lock_created);
    if (lock_fd >= 0) {
        conflict_log_test_hook(CBM_DAEMON_CONFLICT_LOG_BEFORE_SERIALIZATION_LOCK);
    }
    bool ok = lock_fd >= 0 && posix_lock_exclusive(lock_fd);
    if (ok) {
        conflict_log_test_hook(CBM_DAEMON_CONFLICT_LOG_AFTER_SERIALIZATION_LOCK);
    }
    struct stat status;
    bool created = false;
    int fd = ok ? posix_log_file_open(&path, &status, &created) : -1;
    ok = ok && fd >= 0 && posix_log_refresh_locked(&path, fd, &status);
    bool directory_changed = lock_created || created;
    bool rotate = false;
    if (ok && status.st_size > 0) {
        uintmax_t size = (uintmax_t)status.st_size;
        rotate = size > cap_bytes || record_length > cap_bytes - (size_t)size;
    }
    if (ok && rotate) {
        ok = renameat(path.dir_fd, path.base, path.dir_fd, path.rotated) == 0;
        ok = close(fd) == 0 && ok;
        fd = -1;
        directory_changed = directory_changed || ok;
        if (ok) {
            fd = posix_log_file_open(&path, &status, &created);
            ok = fd >= 0 && posix_log_refresh_locked(&path, fd, &status);
            directory_changed = directory_changed || created;
        }
    }
    if (ok) {
        char last = '\n';
        if (status.st_size > 0) {
            ssize_t count;
            do {
                count = pread(fd, &last, 1, status.st_size - 1);
            } while (count < 0 && errno == EINTR);
            ok = count == 1 && last == '\n';
        }
        if (ok) {
            ok = posix_complete_write(fd, record, record_length, status.st_size);
        }
    }
    if (fd >= 0) {
        if (close(fd) != 0) {
            ok = false;
        }
    }
    if (lock_fd >= 0) {
        (void)flock(lock_fd, LOCK_UN);
        if (close(lock_fd) != 0) {
            ok = false;
        }
    }
    if (ok && directory_changed) {
        ok = posix_sync(path.dir_fd);
    }
    posix_log_path_close(&path);
    return ok;
}

bool cbm_daemon_conflict_log_append(const char *log_path, const cbm_daemon_conflict_t *conflict,
                                    size_t cap_bytes) {
    char record[DAEMON_SERVICE_LOG_RECORD_CAP];
    size_t record_length = 0;
    if (cap_bytes == 0 || !conflict_log_record(conflict, record, &record_length)) {
        return false;
    }
    return posix_log_append(log_path, record, record_length, cap_bytes);
}
