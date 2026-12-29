/*
 * runtime.c — The build fingerprint of a running process. The daemon protocol
 * is Rust, in src/daemon/runtime/.
 */
#include "daemon/runtime.h"

#include "daemon/service_internal.h"

#include <limits.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

#if defined(__APPLE__)
#include <fcntl.h>
#include <libproc.h>
#include <mach/vm_prot.h>
#include <sys/proc_info.h>
#include <sys/stat.h>
#include <unistd.h>
#elif defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#if defined(__FreeBSD__) || defined(__NetBSD__)
#include <sys/types.h>
#include <sys/sysctl.h>
#endif
#endif

/* src/daemon/runtime/ mirrors these layouts and values. */
_Static_assert(sizeof(cbm_daemon_build_identity_t) == 32 && sizeof(cbm_daemon_conflict_t) == 400 &&
                   sizeof(cbm_daemon_runtime_service_config_t) == 136 &&
                   sizeof(cbm_daemon_frame_t) == 12,
               "daemon runtime input layouts changed");
_Static_assert(sizeof(cbm_daemon_runtime_connect_result_t) == 944 &&
                   sizeof(cbm_daemon_runtime_status_t) == 136 &&
                   sizeof(cbm_daemon_runtime_stop_result_t) == 40 &&
                   sizeof(cbm_daemon_runtime_activation_result_t) == 24,
               "daemon runtime result layouts changed");
_Static_assert(CBM_DAEMON_RENDEZVOUS_VERSION_TEXT_CAP == CBM_DAEMON_VERSION_TEXT_SIZE,
               "service version capacity requires a new rendezvous strategy");
_Static_assert(CBM_DAEMON_RENDEZVOUS_BUILD_FINGERPRINT_CAP == CBM_DAEMON_BUILD_FINGERPRINT_SIZE,
               "service fingerprint capacity requires a new rendezvous strategy");
_Static_assert(CBM_DAEMON_RENDEZVOUS_MESSAGE_CAP == CBM_DAEMON_CONFLICT_MESSAGE_SIZE,
               "service message capacity requires a new rendezvous strategy");
_Static_assert(CBM_DAEMON_RUNTIME_CONNECT_ERROR == 0 && CBM_DAEMON_RUNTIME_CONNECT_ACCEPTED == 1 &&
                   CBM_DAEMON_RUNTIME_CONNECT_CONFLICT == 2 &&
                   CBM_DAEMON_RUNTIME_CONNECT_REJECTED == 3,
               "rendezvous connect status values changed");
_Static_assert(CBM_DAEMON_HELLO_INVALID == 0 && CBM_DAEMON_HELLO_COMPATIBLE == 1 &&
                   CBM_DAEMON_HELLO_VERSION_CONFLICT == 2 && CBM_DAEMON_HELLO_BUILD_CONFLICT == 3 &&
                   CBM_DAEMON_HELLO_PROTOCOL_ABI_CONFLICT == 4 &&
                   CBM_DAEMON_HELLO_CACHE_CONFLICT == 7,
               "rendezvous hello status values changed");
_Static_assert(CBM_DAEMON_RENDEZVOUS_FRAME_VERSION == 1 && CBM_DAEMON_RENDEZVOUS_ABI == 1 &&
                   CBM_DAEMON_FRAME_REQUEST == 1 && CBM_DAEMON_FRAME_RESPONSE == 2 &&
                   CBM_DAEMON_RUNTIME_OP_HELLO == 1 &&
                   CBM_DAEMON_RUNTIME_OP_ACTIVATION_SHUTDOWN == 8 &&
                   CBM_DAEMON_RUNTIME_ACTIVATION_INSTALL == 1 &&
                   CBM_DAEMON_RUNTIME_ACTIVATION_UPDATE == 2 &&
                   CBM_DAEMON_RUNTIME_ACTIVATION_UNINSTALL == 3,
               "rendezvous framing values changed");

/* The open image file of one process, held while it is hashed and checked. */
typedef struct {
    bool held;
#if defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
    int fd;
    struct stat status;
#endif
} runtime_process_image_reference_t;

static uint64_t runtime_current_process_id(void) {
#if defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
    return (uint64_t)getpid();
#else
    return 0;
#endif
}

static void runtime_process_image_reference_init(runtime_process_image_reference_t *reference) {
    if (!reference) {
        return;
    }
    memset(reference, 0, sizeof(*reference));
#if defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
    reference->fd = -1;
#endif
}

static bool runtime_process_image_reference_release(runtime_process_image_reference_t *reference) {
    if (!reference) {
        return false;
    }
    bool ok = true;
#if defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
    if (reference->fd >= 0 && close(reference->fd) != 0) {
        ok = false;
    }
#endif
    runtime_process_image_reference_init(reference);
    return ok;
}

#if defined(__APPLE__)

static bool runtime_mac_process_instance(int process_id, struct proc_bsdinfo *info) {
    if (!info) {
        return false;
    }
    memset(info, 0, sizeof(*info));
    return proc_pidinfo(process_id, PROC_PIDTBSDINFO, 0, info, (int)sizeof(*info)) ==
               (int)sizeof(*info) &&
           info->pbi_pid == (uint32_t)process_id;
}

static bool runtime_mac_process_instance_same(const struct proc_bsdinfo *first,
                                              const struct proc_bsdinfo *second) {
    return first && second && first->pbi_pid == second->pbi_pid &&
           first->pbi_start_tvsec == second->pbi_start_tvsec &&
           first->pbi_start_tvusec == second->pbi_start_tvusec;
}

static bool runtime_mac_stat_matches_vnode(const struct stat *status,
                                           const struct vinfo_stat *vnode) {
    return status && vnode && S_ISREG(vnode->vst_mode) &&
           vnode->vst_dev == (uint32_t)status->st_dev &&
           vnode->vst_ino == (uint64_t)status->st_ino && vnode->vst_size == status->st_size &&
           vnode->vst_mtime == status->st_mtimespec.tv_sec &&
           vnode->vst_mtimensec == status->st_mtimespec.tv_nsec &&
           vnode->vst_ctime == status->st_ctimespec.tv_sec &&
           vnode->vst_ctimensec == status->st_ctimespec.tv_nsec;
}

static bool runtime_mac_stat_same(const struct stat *first, const struct stat *second) {
    return first && second && first->st_dev == second->st_dev && first->st_ino == second->st_ino &&
           first->st_size == second->st_size &&
           first->st_mtimespec.tv_sec == second->st_mtimespec.tv_sec &&
           first->st_mtimespec.tv_nsec == second->st_mtimespec.tv_nsec &&
           first->st_ctimespec.tv_sec == second->st_ctimespec.tv_sec &&
           first->st_ctimespec.tv_nsec == second->st_ctimespec.tv_nsec;
}

static bool runtime_mac_process_maps_file_executable(int process_id, const struct stat *status) {
    uint64_t address = 0;
    for (size_t region_count = 0; region_count < 65536; region_count++) {
        struct proc_regionwithpathinfo region;
        memset(&region, 0, sizeof(region));
        int received =
            proc_pidinfo(process_id, PROC_PIDREGIONPATHINFO, address, &region, (int)sizeof(region));
        if (received != (int)sizeof(region)) {
            return false;
        }
        if ((region.prp_prinfo.pri_protection & VM_PROT_EXECUTE) != 0 &&
            runtime_mac_stat_matches_vnode(status, &region.prp_vip.vip_vi.vi_stat)) {
            return true;
        }
        uint64_t region_address = region.prp_prinfo.pri_address;
        uint64_t region_size = region.prp_prinfo.pri_size;
        if (region_size == 0 || region_address > UINT64_MAX - region_size) {
            return false;
        }
        uint64_t next = region_address + region_size;
        if (next <= address) {
            return false;
        }
        address = next;
    }
    return false;
}

#elif defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)

static bool runtime_posix_stat_same_image(const struct stat *first, const struct stat *second) {
    return first && second && S_ISREG(first->st_mode) && S_ISREG(second->st_mode) &&
           first->st_dev == second->st_dev && first->st_ino == second->st_ino &&
           first->st_size == second->st_size && first->st_mtim.tv_sec == second->st_mtim.tv_sec &&
           first->st_mtim.tv_nsec == second->st_mtim.tv_nsec &&
           first->st_ctim.tv_sec == second->st_ctim.tv_sec &&
           first->st_ctim.tv_nsec == second->st_ctim.tv_nsec;
}

#endif

/* ── Executable-image fingerprint cache ──────────────────────────────────────
 * The build-identity fingerprint is a SHA-256 over the entire executable
 * (cbm_daemon_build_fingerprint_native_file), a full read of a ~300 MB image.
 * A daemon process otherwise pays it twice for its own image at start (the
 * supervisor's startup capture, then the runtime service's active-image check),
 * so the digest of this process's OWN image is cached, keyed by the file
 * identity the acquire path verifies as stable across the hash: device, inode,
 * size, mtime and change time. Another process's image is never cached.
 *
 * Limiting the cache to the own image is what makes that key sufficient. The
 * change time moves on every write and cannot be set back. A rebuilt or
 * replaced binary rolls the key and misses, so the cache never returns a stale
 * digest. One entry suffices: a process has one own image.
 *
 * The cache is process-local: a fresh process (a hook, a CLI call) still hashes
 * its own image once. A hit does not weaken the identity proof: the acquire
 * chain still brackets the held image with its before/after stat and
 * process-maps checks, so the returned digest is bound to that same verified
 * image; only the re-read of bytes whose identity is unchanged is skipped. A
 * freshly hashed digest is committed only after that post-hash check has
 * passed, under the identity observed after the hash, so an image that changed
 * under the hash is never cached. */
#if defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)

typedef struct {
    bool valid;
    uint64_t device;
    uint64_t inode;
    uint64_t size;
    int64_t mtime_seconds;
    int64_t mtime_nanoseconds;
    int64_t ctime_seconds;
    int64_t ctime_nanoseconds;
} runtime_fingerprint_key_t;

/* The single entry: this process's own image. */
static atomic_flag runtime_fingerprint_cache_lock = ATOMIC_FLAG_INIT;
static runtime_fingerprint_key_t runtime_fingerprint_cache_key;
static char runtime_fingerprint_cache_digest[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];

#ifdef CBM_ENABLE_TEST_SEAMS
static atomic_int runtime_fingerprint_hash_call_count;
static atomic_bool runtime_fingerprint_hash_stub_active;
static char runtime_fingerprint_hash_stub_digest[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];
#endif

static bool runtime_fingerprint_key_equal(const runtime_fingerprint_key_t *a,
                                          const runtime_fingerprint_key_t *b) {
    return a->valid && b->valid && a->device == b->device && a->inode == b->inode &&
           a->size == b->size && a->mtime_seconds == b->mtime_seconds &&
           a->mtime_nanoseconds == b->mtime_nanoseconds && a->ctime_seconds == b->ctime_seconds &&
           a->ctime_nanoseconds == b->ctime_nanoseconds;
}

static void runtime_fingerprint_cache_enter(void) {
    while (
        atomic_flag_test_and_set_explicit(&runtime_fingerprint_cache_lock, memory_order_acquire)) {}
}

static void runtime_fingerprint_cache_leave(void) {
    atomic_flag_clear_explicit(&runtime_fingerprint_cache_lock, memory_order_release);
}

static bool runtime_fingerprint_cache_lookup(const runtime_fingerprint_key_t *key,
                                             char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!key->valid) {
        return false;
    }
    runtime_fingerprint_cache_enter();
    bool hit = runtime_fingerprint_key_equal(&runtime_fingerprint_cache_key, key);
    if (hit) {
        memcpy(out, runtime_fingerprint_cache_digest, CBM_DAEMON_BUILD_FINGERPRINT_SIZE);
    }
    runtime_fingerprint_cache_leave();
    return hit;
}

static void runtime_fingerprint_cache_store(
    const runtime_fingerprint_key_t *key,
    const char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!key->valid || fingerprint[0] == '\0') {
        return;
    }
    runtime_fingerprint_cache_enter();
    runtime_fingerprint_cache_key = *key;
    memcpy(runtime_fingerprint_cache_digest, fingerprint, CBM_DAEMON_BUILD_FINGERPRINT_SIZE);
    runtime_fingerprint_cache_leave();
}

/* The single point where the expensive image hash is paid; a test seam counts
 * calls and can substitute a stub digest so the cache's hit/miss behaviour is
 * observable without a real full-image read. */
static bool runtime_fingerprint_hash_native_file(uintptr_t native_file,
                                                 char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
#ifdef CBM_ENABLE_TEST_SEAMS
    atomic_fetch_add_explicit(&runtime_fingerprint_hash_call_count, 1, memory_order_relaxed);
    if (atomic_load_explicit(&runtime_fingerprint_hash_stub_active, memory_order_acquire)) {
        memcpy(out, runtime_fingerprint_hash_stub_digest, CBM_DAEMON_BUILD_FINGERPRINT_SIZE);
        return true;
    }
#endif
    return cbm_daemon_build_fingerprint_native_file(native_file, out);
}

/* Resolve the digest for the image identity `key` of process `process_id`:
 * from the cache when that process is this one and the cache already holds
 * that identity, otherwise by hashing the held native image. `cached` reports
 * which. Every acquire site resolves through here, so this is where the cache
 * is limited to the own image: a peer's key is marked invalid, which is never
 * looked up and never committed. A freshly hashed digest is deliberately not
 * stored here: the acquire site commits it (runtime_fingerprint_cache_commit)
 * only once its post-hash identity check has proven the hashed bytes belong to
 * the identity they were keyed on. */
static bool runtime_build_fingerprint_resolve(uintptr_t native_file, uint64_t process_id,
                                              runtime_fingerprint_key_t *key,
                                              char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE],
                                              bool *cached) {
    if (process_id != runtime_current_process_id()) {
        key->valid = false;
    }
    *cached = runtime_fingerprint_cache_lookup(key, fingerprint);
    return *cached || runtime_fingerprint_hash_native_file(native_file, fingerprint);
}

/* Commit a freshly hashed digest after the acquire chain has passed. The
 * identity observed after the hash must equal the one the digest was resolved
 * under; otherwise the bytes read belong to no single identity and are not
 * cached. A cache hit has nothing to commit, and neither has a peer, whose
 * resolved key is invalid. */
static void runtime_fingerprint_cache_commit(
    const runtime_fingerprint_key_t *before, const runtime_fingerprint_key_t *after, bool cached,
    const char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!cached && runtime_fingerprint_key_equal(before, after)) {
        runtime_fingerprint_cache_store(after, fingerprint);
    }
}

static void runtime_fingerprint_key_posix(const struct stat *status,
                                          runtime_fingerprint_key_t *key) {
    memset(key, 0, sizeof(*key));
    key->valid = status != NULL && S_ISREG(status->st_mode);
    if (key->valid) {
        key->device = (uint64_t)status->st_dev;
        key->inode = (uint64_t)status->st_ino;
        key->size = (uint64_t)status->st_size;
#ifdef __APPLE__
        key->mtime_seconds = status->st_mtimespec.tv_sec;
        key->mtime_nanoseconds = status->st_mtimespec.tv_nsec;
        key->ctime_seconds = status->st_ctimespec.tv_sec;
        key->ctime_nanoseconds = status->st_ctimespec.tv_nsec;
#else
        key->mtime_seconds = status->st_mtim.tv_sec;
        key->mtime_nanoseconds = status->st_mtim.tv_nsec;
        key->ctime_seconds = status->st_ctim.tv_sec;
        key->ctime_nanoseconds = status->st_ctim.tv_nsec;
#endif
    }
}

static bool runtime_build_fingerprint_resolve_posix(
    uintptr_t native_file, uint64_t process_id, const struct stat *status,
    char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE], runtime_fingerprint_key_t *key,
    bool *cached) {
    runtime_fingerprint_key_posix(status, key);
    return runtime_build_fingerprint_resolve(native_file, process_id, key, fingerprint, cached);
}

static void runtime_fingerprint_cache_commit_posix(
    const struct stat *status, const runtime_fingerprint_key_t *key, bool cached,
    const char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    runtime_fingerprint_key_t key_after;
    runtime_fingerprint_key_posix(status, &key_after);
    runtime_fingerprint_cache_commit(key, &key_after, cached, fingerprint);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_daemon_runtime_fingerprint_cache_reset_for_testing(void) {
    runtime_fingerprint_cache_enter();
    memset(&runtime_fingerprint_cache_key, 0, sizeof(runtime_fingerprint_cache_key));
    memset(runtime_fingerprint_cache_digest, 0, sizeof(runtime_fingerprint_cache_digest));
    runtime_fingerprint_cache_leave();
    atomic_store_explicit(&runtime_fingerprint_hash_call_count, 0, memory_order_relaxed);
    atomic_store_explicit(&runtime_fingerprint_hash_stub_active, false, memory_order_release);
    memset(runtime_fingerprint_hash_stub_digest, 0, sizeof(runtime_fingerprint_hash_stub_digest));
}

void cbm_daemon_runtime_fingerprint_cache_set_hash_stub_for_testing(const char *digest) {
    if (!digest) {
        atomic_store_explicit(&runtime_fingerprint_hash_stub_active, false, memory_order_release);
        return;
    }
    memset(runtime_fingerprint_hash_stub_digest, 0, sizeof(runtime_fingerprint_hash_stub_digest));
    size_t length = strlen(digest);
    if (length >= CBM_DAEMON_BUILD_FINGERPRINT_SIZE) {
        length = CBM_DAEMON_BUILD_FINGERPRINT_SIZE - 1;
    }
    memcpy(runtime_fingerprint_hash_stub_digest, digest, length);
    atomic_store_explicit(&runtime_fingerprint_hash_stub_active, true, memory_order_release);
}

int cbm_daemon_runtime_fingerprint_hash_call_count_for_testing(void) {
    return atomic_load_explicit(&runtime_fingerprint_hash_call_count, memory_order_relaxed);
}

static runtime_fingerprint_key_t runtime_fingerprint_key_for_testing(
    const cbm_daemon_runtime_fingerprint_identity_for_testing_t *identity) {
    runtime_fingerprint_key_t key = {.valid = true,
                                     .device = identity->device,
                                     .inode = identity->inode,
                                     .size = identity->size,
                                     .mtime_seconds = identity->mtime_seconds,
                                     .mtime_nanoseconds = identity->mtime_nanoseconds,
                                     .ctime_seconds = identity->ctime_seconds,
                                     .ctime_nanoseconds = identity->ctime_nanoseconds};
    return key;
}

bool cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(
    const cbm_daemon_runtime_fingerprint_identity_for_testing_t *before,
    const cbm_daemon_runtime_fingerprint_identity_for_testing_t *after,
    char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    /* There is no native image behind a synthetic identity: only the stubbed
     * hash may ever be reached from here. The identity stands for this
     * process's own image, the only one the cache serves. */
    if (!before || !after || !out ||
        !atomic_load_explicit(&runtime_fingerprint_hash_stub_active, memory_order_acquire)) {
        return false;
    }
    runtime_fingerprint_key_t key_before = runtime_fingerprint_key_for_testing(before);
    runtime_fingerprint_key_t key_after = runtime_fingerprint_key_for_testing(after);
    bool cached = false;
    if (!runtime_build_fingerprint_resolve((uintptr_t)0, runtime_current_process_id(), &key_before,
                                           out, &cached)) {
        return false;
    }
    runtime_fingerprint_cache_commit(&key_before, &key_after, cached, out);
    return true;
}
#endif

#endif /* supported platform: executable-image fingerprint cache */

/* Acquire one process instance's mapped image as a native object and hash that
 * same held object. Every platform brackets the process identity/image lookup
 * before returning the retained reference. */
static bool runtime_process_image_reference_acquire(
    uint64_t process_id, runtime_process_image_reference_t *reference,
    char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!reference || !fingerprint || process_id == 0) {
        return false;
    }
    runtime_process_image_reference_init(reference);
    fingerprint[0] = '\0';
#if defined(__APPLE__)
    if (process_id > INT_MAX) {
        return false;
    }
    int pid = (int)process_id;
    struct proc_bsdinfo process_before;
    struct proc_bsdinfo process_after;
    char path[PROC_PIDPATHINFO_MAXSIZE];
    int path_length = 0;
    bool ok = runtime_mac_process_instance(pid, &process_before) &&
              (path_length = proc_pidpath(pid, path, sizeof(path))) > 0 &&
              path_length < (int)sizeof(path);
    if (ok) {
        path[path_length] = '\0';
    }
    int fd = ok ? open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK) : -1;
    struct stat file_before;
    struct stat file_after;
    runtime_fingerprint_key_t fingerprint_key = {0};
    bool fingerprint_cached = false;
    ok = ok && fd >= 0 && fstat(fd, &file_before) == 0 && S_ISREG(file_before.st_mode) &&
         runtime_mac_process_maps_file_executable(pid, &file_before) &&
         runtime_build_fingerprint_resolve_posix(
                              (uintptr_t)fd, process_id, &file_before, fingerprint,
                              &fingerprint_key, &fingerprint_cached) &&
         fstat(fd, &file_after) == 0 && runtime_mac_stat_same(&file_before, &file_after) &&
         runtime_mac_process_maps_file_executable(pid, &file_after) &&
         runtime_mac_process_instance(pid, &process_after) &&
         runtime_mac_process_instance_same(&process_before, &process_after);
    if (ok) {
        runtime_fingerprint_cache_commit_posix(&file_after, &fingerprint_key,
                                                   fingerprint_cached, fingerprint);
        reference->held = true;
        reference->fd = fd;
        reference->status = file_after;
    } else if (fd >= 0) {
        (void)close(fd);
    }
#elif defined(__linux__)
    char proc_path[64];
    int written =
        snprintf(proc_path, sizeof(proc_path), "/proc/%llu", (unsigned long long)process_id);
    if (written <= 0 || written >= (int)sizeof(proc_path)) {
        return false;
    }
    int process_fd = open(proc_path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    int image_fd = process_fd >= 0 ? openat(process_fd, "exe", O_RDONLY | O_CLOEXEC) : -1;
    struct stat image_before;
    struct stat image_after;
    runtime_fingerprint_key_t fingerprint_key = {0};
    bool fingerprint_cached = false;
    bool ok = image_fd >= 0 && fstat(image_fd, &image_before) == 0 &&
              S_ISREG(image_before.st_mode) &&
              runtime_build_fingerprint_resolve_posix(
                                   (uintptr_t)image_fd, process_id, &image_before, fingerprint,
                                   &fingerprint_key, &fingerprint_cached) &&
              fstat(image_fd, &image_after) == 0 &&
              runtime_posix_stat_same_image(&image_before, &image_after);
    int verify_fd = ok ? openat(process_fd, "exe", O_RDONLY | O_CLOEXEC) : -1;
    struct stat verify_status;
    ok = ok && verify_fd >= 0 && fstat(verify_fd, &verify_status) == 0 &&
         runtime_posix_stat_same_image(&image_after, &verify_status);
    if (verify_fd >= 0 && close(verify_fd) != 0) {
        ok = false;
    }
    if (process_fd >= 0 && close(process_fd) != 0) {
        ok = false;
    }
    if (ok) {
        runtime_fingerprint_cache_commit_posix(&image_after, &fingerprint_key,
                                                   fingerprint_cached, fingerprint);
        reference->held = true;
        reference->fd = image_fd;
        reference->status = image_after;
    } else if (image_fd >= 0) {
        (void)close(image_fd);
    }
#elif defined(__FreeBSD__) || defined(__NetBSD__)
    if (process_id > INT_MAX) {
        return false;
    }
    int pid = (int)process_id;
#if defined(__NetBSD__)
    int mib[4] = {CTL_KERN, KERN_PROC_ARGS, pid, KERN_PROC_PATHNAME};
#else
    int mib[4] = {CTL_KERN, KERN_PROC, KERN_PROC_PATHNAME, pid};
#endif
    char path[PATH_MAX];
    size_t path_length = sizeof(path);
    bool ok = sysctl(mib, 4, path, &path_length, NULL, 0) == 0 && path_length > 0;
    if (ok) {
        path[path_length < sizeof(path) ? path_length : sizeof(path) - 1] = '\0';
    }
    int image_fd = ok ? open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK) : -1;
    struct stat image_before;
    struct stat image_after;
    runtime_fingerprint_key_t fingerprint_key = {0};
    bool fingerprint_cached = false;
    ok = image_fd >= 0 && fstat(image_fd, &image_before) == 0 && S_ISREG(image_before.st_mode) &&
         runtime_build_fingerprint_resolve_posix(
                              (uintptr_t)image_fd, process_id, &image_before, fingerprint,
                              &fingerprint_key, &fingerprint_cached) &&
         fstat(image_fd, &image_after) == 0 &&
         runtime_posix_stat_same_image(&image_before, &image_after);
    if (ok) {
        runtime_fingerprint_cache_commit_posix(&image_after, &fingerprint_key,
                                                   fingerprint_cached, fingerprint);
        reference->held = true;
        reference->fd = image_fd;
        reference->status = image_after;
    } else if (image_fd >= 0) {
        (void)close(image_fd);
    }
#else
    (void)process_id;
    bool ok = false;
#endif
    if (!ok) {
        fingerprint[0] = '\0';
    }
    return ok;
}

bool cbm_daemon_runtime_process_build_fingerprint(uint64_t process_id,
                                                  char out[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!out) {
        return false;
    }
    out[0] = '\0';
    runtime_process_image_reference_t reference;
    runtime_process_image_reference_init(&reference);
    bool ok = runtime_process_image_reference_acquire(process_id, &reference, out);
    if (!runtime_process_image_reference_release(&reference)) {
        ok = false;
    }
    if (!ok) {
        out[0] = '\0';
    }
    return ok;
}
