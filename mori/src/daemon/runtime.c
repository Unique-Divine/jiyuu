/*
 * runtime.c — The version and process image checks of the daemon protocol. The
 * protocol itself is Rust, in src/daemon/runtime/.
 */
#include "daemon/runtime.h"
#include "daemon/runtime_peer.h"

#include "daemon/service_internal.h"

#include "foundation/compat_thread.h"
#include "foundation/log.h"

#include <limits.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

#ifdef CBM_ENABLE_TEST_SEAMS
/* #1383 test seam: force peer-image verification to fail so the rejection
 * -response path is reachable from the in-process harness — the peer pid is
 * OS-authenticated socket credentials, so a same-process peer always verifies
 * against the service's own active image. */
static atomic_bool runtime_force_peer_image_unverified_seam;
void cbm_daemon_runtime_force_peer_image_unverified_for_testing(bool force) {
    atomic_store(&runtime_force_peer_image_unverified_seam, force);
}
/* The two failure modes are NOT interchangeable and must be testable apart:
 * an image that cannot be examined at all is admitted (the peer already proved
 * build compatibility in the HELLO), while one that CAN be examined and differs
 * is rejected. One seam per mode keeps each contract honest. */
static atomic_bool runtime_force_peer_image_mismatch_seam;
void cbm_daemon_runtime_force_peer_image_mismatch_for_testing(bool force) {
    atomic_store(&runtime_force_peer_image_mismatch_seam, force);
}
/* #1955 test seam: make the active-image comparison miss, exactly as when the
 * peer runs a DIFFERENT file with identical bytes (a second install path, a
 * package-manager cache copy). Everything after that comparison - the full
 * fingerprint fallback and the verified-image cache - still runs for real. The
 * counter records every full-image fingerprint the HELLO path computes, so a
 * test asserts how often the O(image size) hash runs instead of timing it. */
static atomic_bool runtime_force_peer_image_distinct_copy_seam;
static atomic_uint_fast64_t runtime_peer_image_hash_count_seam;
void cbm_daemon_runtime_force_peer_image_distinct_copy_for_testing(bool force) {
    atomic_store(&runtime_force_peer_image_distinct_copy_seam, force);
}
uint64_t cbm_daemon_runtime_peer_image_hashes_for_testing(void) {
    return (uint64_t)atomic_load(&runtime_peer_image_hash_count_seam);
}
static void runtime_note_peer_image_hash(void) {
    (void)atomic_fetch_add(&runtime_peer_image_hash_count_seam, 1);
}
#else
static void runtime_note_peer_image_hash(void) {}
#endif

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

enum {
    /* Distinct peer image files (install paths / identical copies) whose full
     * fingerprint already matched this daemon. Each held entry pins one image
     * inode, so the bound is small; a full table only means later copies are
     * hashed per admission, exactly as before the table existed. */
    RUNTIME_VERIFIED_PEER_IMAGE_CAPACITY = 8,
};

/* src/daemon/runtime/ mirrors these layouts and values. */
_Static_assert(sizeof(cbm_daemon_build_identity_t) == 40 && sizeof(cbm_daemon_conflict_t) == 392 &&
                   sizeof(cbm_daemon_runtime_service_config_t) == 144 &&
                   sizeof(cbm_daemon_frame_t) == 12,
               "daemon runtime input layouts changed");
_Static_assert(sizeof(cbm_daemon_runtime_connect_result_t) == 936 &&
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
                   CBM_DAEMON_HELLO_STORE_ABI_CONFLICT == 5 &&
                   CBM_DAEMON_HELLO_FEATURE_ABI_CONFLICT == 6,
               "rendezvous hello status values changed");
_Static_assert(CBM_DAEMON_RENDEZVOUS_FRAME_VERSION == 1 && CBM_DAEMON_RENDEZVOUS_ABI == 1 &&
                   CBM_DAEMON_FRAME_REQUEST == 1 && CBM_DAEMON_FRAME_RESPONSE == 2 &&
                   CBM_DAEMON_RUNTIME_OP_HELLO == 1 &&
                   CBM_DAEMON_RUNTIME_OP_ACTIVATION_SHUTDOWN == 8 &&
                   CBM_DAEMON_RUNTIME_ACTIVATION_INSTALL == 1 &&
                   CBM_DAEMON_RUNTIME_ACTIVATION_UPDATE == 2 &&
                   CBM_DAEMON_RUNTIME_ACTIVATION_UNINSTALL == 3,
               "rendezvous framing values changed");

/* The service keeps the exact native image object whose bytes were hashed at
 * startup.  HELLO can then prove that a peer maps this same, still-stable file
 * object without reading the executable again.  A different file identity is
 * not a rejection by itself: identical copies remain supported through the
 * full fingerprint fallback. */
typedef struct {
    bool held;
#if defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
    int fd;
    struct stat status;
#endif
} runtime_process_image_reference_t;

struct mori_daemon_peer_images {
    cbm_mutex_t mutex;
    char build_fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];
    runtime_process_image_reference_t active_image;
    /* Guarded by mutex. Retained references keep each verified inode alive,
     * so its stat identity cannot be reused by a different file. */
    runtime_process_image_reference_t verified_peer_images[RUNTIME_VERIFIED_PEER_IMAGE_CAPACITY];
    size_t verified_peer_image_count;
};

/* Reuse the service layer's canonical printable-version and lowercase-SHA256
 * validation without importing detailed ABI values into rendezvous. Fixed
 * nonzero sentinels on both sides make only version/build ordering observable. */
cbm_daemon_hello_status_t mori_daemon_rendezvous_compare(const char *active_version,
                                                         const char *active_build,
                                                         const char *requested_version,
                                                         const char *requested_build,
                                                         cbm_daemon_conflict_t *conflict_out) {
    cbm_daemon_build_identity_t active = {
        .semantic_version = active_version,
        .build_fingerprint = active_build,
        .protocol_abi = 1,
        .store_abi = 1,
        .feature_abi = 1,
    };
    cbm_daemon_build_identity_t requested = {
        .semantic_version = requested_version,
        .build_fingerprint = requested_build,
        .protocol_abi = 1,
        .store_abi = 1,
        .feature_abi = 1,
    };
    cbm_daemon_hello_status_t status = cbm_daemon_hello_compare(&active, &requested, conflict_out);
    if (status != CBM_DAEMON_HELLO_INVALID && status != CBM_DAEMON_HELLO_COMPATIBLE &&
        status != CBM_DAEMON_HELLO_VERSION_CONFLICT && status != CBM_DAEMON_HELLO_BUILD_CONFLICT) {
        if (conflict_out) {
            memset(conflict_out, 0, sizeof(*conflict_out));
            conflict_out->status = CBM_DAEMON_HELLO_INVALID;
        }
        return CBM_DAEMON_HELLO_INVALID;
    }
    return status;
}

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
 * size, mtime and change time. A peer's image is never cached: it is hashed on every fingerprinting
 * acquire (re-hashing of a verified peer copy is avoided separately, #1955).
 *
 * Limiting the cache to the own image is what makes that key sufficient. The
 * change time moves on every write and cannot be set back. A rebuilt or
 * replaced binary rolls the key and misses, so the cache never returns a stale
 * digest and build-cohort admission keeps its exact meaning. One entry suffices: a process has one
 * own image.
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

/* Acquire one process instance's mapped image as a native object. Supplying a
 * fingerprint hashes that same held object; NULL performs metadata-only
 * acquisition for the HELLO fast path. Every platform brackets the process
 * identity/image lookup before returning the retained reference. */
static bool runtime_process_image_reference_acquire(
    uint64_t process_id, runtime_process_image_reference_t *reference,
    char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE]) {
    if (!reference || process_id == 0) {
        return false;
    }
    runtime_process_image_reference_init(reference);
    if (fingerprint) {
        fingerprint[0] = '\0';
    }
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
         (!fingerprint || runtime_build_fingerprint_resolve_posix(
                              (uintptr_t)fd, process_id, &file_before, fingerprint,
                              &fingerprint_key, &fingerprint_cached)) &&
         fstat(fd, &file_after) == 0 && runtime_mac_stat_same(&file_before, &file_after) &&
         runtime_mac_process_maps_file_executable(pid, &file_after) &&
         runtime_mac_process_instance(pid, &process_after) &&
         runtime_mac_process_instance_same(&process_before, &process_after);
    if (ok) {
        if (fingerprint) {
            runtime_fingerprint_cache_commit_posix(&file_after, &fingerprint_key,
                                                   fingerprint_cached, fingerprint);
        }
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
              (!fingerprint || runtime_build_fingerprint_resolve_posix(
                                   (uintptr_t)image_fd, process_id, &image_before, fingerprint,
                                   &fingerprint_key, &fingerprint_cached)) &&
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
        if (fingerprint) {
            runtime_fingerprint_cache_commit_posix(&image_after, &fingerprint_key,
                                                   fingerprint_cached, fingerprint);
        }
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
         (!fingerprint || runtime_build_fingerprint_resolve_posix(
                              (uintptr_t)image_fd, process_id, &image_before, fingerprint,
                              &fingerprint_key, &fingerprint_cached)) &&
         fstat(image_fd, &image_after) == 0 &&
         runtime_posix_stat_same_image(&image_before, &image_after);
    if (ok) {
        if (fingerprint) {
            runtime_fingerprint_cache_commit_posix(&image_after, &fingerprint_key,
                                                   fingerprint_cached, fingerprint);
        }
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
    if (!ok && fingerprint) {
        fingerprint[0] = '\0';
    }
    return ok;
}

/* True when a retained reference is still the unchanged image it captured AND
 * the freshly acquired peer maps that same image. Metadata only: no hashing. */
static bool runtime_process_image_reference_same(const runtime_process_image_reference_t *held,
                                                 const runtime_process_image_reference_t *peer) {
    if (!held || !held->held || !peer || !peer->held) {
        return false;
    }
#if defined(__APPLE__)
    struct stat held_now;
    return fstat(held->fd, &held_now) == 0 && runtime_mac_stat_same(&held->status, &held_now) &&
           runtime_mac_stat_same(&held->status, &peer->status);
#elif defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__)
    struct stat held_now;
    return fstat(held->fd, &held_now) == 0 &&
           runtime_posix_stat_same_image(&held->status, &held_now) &&
           runtime_posix_stat_same_image(&held->status, &peer->status);
#else
    return false;
#endif
}

/* A false result means only "not proven identical". The caller must use the
 * full fingerprint fallback before rejecting the peer. */
static bool runtime_process_image_reference_matches_process(
    const runtime_process_image_reference_t *active, uint64_t process_id) {
    if (!active || !active->held || process_id == 0) {
        return false;
    }
    runtime_process_image_reference_t peer;
    runtime_process_image_reference_init(&peer);
    bool same = runtime_process_image_reference_acquire(process_id, &peer, NULL) &&
                runtime_process_image_reference_same(active, &peer);
    bool released = runtime_process_image_reference_release(&peer);
    return same && released;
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

typedef enum {
    RUNTIME_PEER_IMAGE_VERIFIED,
    RUNTIME_PEER_IMAGE_UNVERIFIABLE,
    RUNTIME_PEER_IMAGE_MISMATCH,
} runtime_peer_image_verdict_t;

static bool runtime_verified_peer_image_known_locked(
    const mori_daemon_peer_images_t *images, const runtime_process_image_reference_t *peer) {
    for (size_t i = 0; i < images->verified_peer_image_count; i++) {
        if (runtime_process_image_reference_same(&images->verified_peer_images[i], peer)) {
            return true;
        }
    }
    return false;
}

/* #1955: the HELLO must prove the peer runs this daemon's build. The cheap
 * proof is "same image file as the daemon"; a peer running a DIFFERENT file
 * with identical bytes (a second install path, a package-manager copy) needs
 * the full fingerprint, i.e. hashing the whole (~300 MB) image. That hash is
 * slower than the client's HELLO budget, so the client abandoned it and every
 * re-probe started it again - admission never completed against a healthy
 * daemon. A copy is now hashed once: its verified reference is retained and
 * later admissions of the same unchanged file match it by metadata, exactly
 * like the active image. The accepted set of images is unchanged. */
static runtime_peer_image_verdict_t runtime_peer_image_verify(mori_daemon_peer_images_t *images,
                                                              uint64_t process_id,
                                                              const char *requested_build) {
    runtime_process_image_reference_t peer;
    runtime_process_image_reference_init(&peer);
    bool peer_held = runtime_process_image_reference_acquire(process_id, &peer, NULL);
    bool known = false;
    if (peer_held) {
        known = runtime_process_image_reference_same(&images->active_image, &peer);
#ifdef CBM_ENABLE_TEST_SEAMS
        if (atomic_load(&runtime_force_peer_image_distinct_copy_seam)) {
            known = false;
        }
#endif
        if (!known) {
            cbm_mutex_lock(&images->mutex);
            known = runtime_verified_peer_image_known_locked(images, &peer);
            cbm_mutex_unlock(&images->mutex);
        }
    }
    bool released = runtime_process_image_reference_release(&peer);
    if (known && released) {
        return RUNTIME_PEER_IMAGE_VERIFIED;
    }

    char fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];
    runtime_process_image_reference_t hashed;
    runtime_process_image_reference_init(&hashed);
    runtime_note_peer_image_hash();
    bool fingerprinted = runtime_process_image_reference_acquire(process_id, &hashed, fingerprint);
    bool verified = fingerprinted && strcmp(fingerprint, requested_build) == 0 &&
                    strcmp(fingerprint, images->build_fingerprint) == 0;
    if (verified) {
        cbm_mutex_lock(&images->mutex);
        if (images->verified_peer_image_count < RUNTIME_VERIFIED_PEER_IMAGE_CAPACITY &&
            !runtime_verified_peer_image_known_locked(images, &hashed)) {
            images->verified_peer_images[images->verified_peer_image_count++] = hashed;
            runtime_process_image_reference_init(&hashed);
        }
        cbm_mutex_unlock(&images->mutex);
    }
    (void)runtime_process_image_reference_release(&hashed);
    if (verified) {
        return RUNTIME_PEER_IMAGE_VERIFIED;
    }
    return fingerprinted ? RUNTIME_PEER_IMAGE_MISMATCH : RUNTIME_PEER_IMAGE_UNVERIFIABLE;
}

static void runtime_verified_peer_images_release(mori_daemon_peer_images_t *images) {
    for (size_t i = 0; i < images->verified_peer_image_count; i++) {
        (void)runtime_process_image_reference_release(&images->verified_peer_images[i]);
    }
    images->verified_peer_image_count = 0;
}

bool mori_daemon_peer_image_matches_claim(mori_daemon_peer_images_t *images, uint64_t process_id,
                                          const char *claimed_build) {
    if (!images || process_id == 0 || !claimed_build) {
        return false;
    }
    bool active_image =
        runtime_process_image_reference_matches_process(&images->active_image, process_id);
    if (active_image) {
        return strcmp(claimed_build, images->build_fingerprint) == 0;
    }
    char peer_fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];
    return cbm_daemon_runtime_process_build_fingerprint(process_id, peer_fingerprint) &&
           strcmp(peer_fingerprint, claimed_build) == 0;
}

bool mori_daemon_peer_image_admit(mori_daemon_peer_images_t *images, uint64_t process_id,
                                  const char *requested_build) {
    runtime_peer_image_verdict_t peer_image =
        runtime_peer_image_verify(images, process_id, requested_build);
    bool peer_image_verified = peer_image == RUNTIME_PEER_IMAGE_VERIFIED;
    bool peer_image_fingerprinted = peer_image != RUNTIME_PEER_IMAGE_UNVERIFIABLE;
#ifdef CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&runtime_force_peer_image_unverified_seam)) {
        peer_image_verified = false;
        peer_image_fingerprinted = false;
    }
    if (atomic_load(&runtime_force_peer_image_mismatch_seam)) {
        peer_image_verified = false;
        peer_image_fingerprinted = true;
    }
#endif
    /* Two different failures wear the same "unverified" flag, and treating them
     * alike broke every ephemeral-path client (#1539/#1383):
     *
     *   fingerprint_mismatch — the peer's image WAS read and hashes differently
     *     than the running daemon. That is the tamper/skew case the gate exists
     *     for. Still rejected, hard.
     *   image_unverifiable — the peer's image could not be examined at all
     *     (ephemeral npx cache paths, ptrace_scope restrictions, sandboxed
     *     hosts). Nothing was contradicted; we simply could not look. The peer
     *     ALREADY proved semantic version, build fingerprint, protocol/store/
     *     feature ABI and cache root in the HELLO exchange above — rejecting on
     *     top of that traded a real compatibility proof for an unavailable one,
     *     and made `npx codebase-memory-mcp` unusable with the daemon. Admit,
     *     and say so out loud so the weaker check is never invisible. */
    if (!peer_image_verified && !peer_image_fingerprinted) {
        cbm_log_warn("daemon.client_image_unverifiable_admitted", "reason", "image_unverifiable",
                     "basis", "rendezvous_hello_verified");
        peer_image_verified = true;
    }
    if (!peer_image_verified) {
        cbm_log_error("daemon.client_image_rejected", "reason", "fingerprint_mismatch");
    }
    return peer_image_verified;
}

mori_daemon_peer_images_t *mori_daemon_peer_images_new(const char *build_fingerprint) {
    char active_fingerprint[CBM_DAEMON_BUILD_FINGERPRINT_SIZE];
    runtime_process_image_reference_t active_image;
    runtime_process_image_reference_init(&active_image);
    /* WHY: cppcheck evaluates the unsupported-platform fail-closed branch
     * because its invocation defines no host OS macro. Production compilers
     * select one of the macOS/Linux/BSD native-image implementations. */
    // cppcheck-suppress knownConditionTrueFalse
    if (!runtime_process_image_reference_acquire(runtime_current_process_id(), &active_image,
                                                 active_fingerprint) ||
        strcmp(active_fingerprint, build_fingerprint) != 0) {
        (void)runtime_process_image_reference_release(&active_image);
        return NULL;
    }
    mori_daemon_peer_images_t *images = calloc(1, sizeof(*images));
    if (!images) {
        (void)runtime_process_image_reference_release(&active_image);
        return NULL;
    }
    cbm_mutex_init(&images->mutex);
    memcpy(images->build_fingerprint, active_fingerprint, sizeof(images->build_fingerprint));
    images->active_image = active_image;
    return images;
}

void mori_daemon_peer_images_free(mori_daemon_peer_images_t *images) {
    if (!images) {
        return;
    }
    (void)runtime_process_image_reference_release(&images->active_image);
    runtime_verified_peer_images_release(images);
    cbm_mutex_destroy(&images->mutex);
    free(images);
}
