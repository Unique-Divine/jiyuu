/* Kernel process fingerprint and cache tests for daemon/runtime.c. */
#include "test_framework.h"
#include "test_helpers.h"

#include "daemon/runtime.h"
#include "daemon/service.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/platform.h"

#include <limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <errno.h>
#include <fcntl.h>
#ifdef __APPLE__
#include <libproc.h>
#endif
#include <signal.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <spawn.h>
#include <unistd.h>

extern char **environ;

enum {
    RUNTIME_TEST_PATH_CAP = 1024,
};

static uint64_t runtime_test_process_id(void) {
    return (uint64_t)getpid();
}

static bool runtime_test_is_fingerprint(const char *value) {
    if (!value || strlen(value) != CBM_DAEMON_BUILD_FINGERPRINT_SIZE - 1) {
        return false;
    }
    for (size_t i = 0; i < CBM_DAEMON_BUILD_FINGERPRINT_SIZE - 1; i++) {
        char ch = value[i];
        if (!((ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f'))) {
            return false;
        }
    }
    return true;
}

#if defined(__APPLE__) || defined(__linux__)

static bool runtime_test_copy_executable(const char *source, const char *destination) {
    int source_fd = open(source, O_RDONLY | O_CLOEXEC);
    int destination_fd =
        source_fd >= 0 ? open(destination, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0700) : -1;
    unsigned char buffer[64 * 1024];
    bool ok = source_fd >= 0 && destination_fd >= 0;
    while (ok) {
        ssize_t count = read(source_fd, buffer, sizeof(buffer));
        if (count == 0) {
            break;
        }
        if (count < 0) {
            if (errno == EINTR) {
                continue;
            }
            ok = false;
            break;
        }
        size_t written = 0;
        while (written < (size_t)count) {
            ssize_t chunk = write(destination_fd, buffer + written, (size_t)count - written);
            if (chunk > 0) {
                written += (size_t)chunk;
            } else if (chunk < 0 && errno == EINTR) {
                continue;
            } else {
                ok = false;
                break;
            }
        }
    }
    if (destination_fd >= 0 && fchmod(destination_fd, 0700) != 0) {
        ok = false;
    }
    if (destination_fd >= 0 && close(destination_fd) != 0) {
        ok = false;
    }
    if (source_fd >= 0 && close(source_fd) != 0) {
        ok = false;
    }
    if (!ok) {
        (void)unlink(destination);
    }
    return ok;
}

/* PATH must be a copy of this runner: the child runs the
 * __cbm_runtime_image_holder mode, which blocks reading the release pipe
 * wired to its stdin. */
static pid_t runtime_test_spawn_blocked_executable(const char *path, int *release_fd_out) {
    int ready[2] = {-1, -1};
    int input[2] = {-1, -1};
    if (!path || !release_fd_out || pipe(ready) != 0 || pipe(input) != 0) {
        if (ready[0] >= 0) {
            (void)close(ready[0]);
            (void)close(ready[1]);
        }
        if (input[0] >= 0) {
            (void)close(input[0]);
            (void)close(input[1]);
        }
        return -1;
    }
    int ready_flags = fcntl(ready[1], F_GETFD);
    if (ready_flags < 0 || fcntl(ready[1], F_SETFD, ready_flags | FD_CLOEXEC) != 0) {
        (void)close(ready[0]);
        (void)close(ready[1]);
        (void)close(input[0]);
        (void)close(input[1]);
        return -1;
    }
    /* posix_spawn rather than fork+exec: this process can carry a sanitizer's
     * very large shadow mapping, and fork() duplicates the parent address
     * space. On macOS that duplicate trips the per-process memory limit and
     * jetsam SIGKILLs the child before exec ever replaces the image, so the
     * fixture fails under TSan for reasons unrelated to the code under test.
     * posix_spawn never copies the parent's address space. Exec failure is
     * reported by posix_spawn itself, so the child no longer needs to signal
     * it over the ready pipe; the pipe's FD_CLOEXEC close still marks a
     * successful exec with EOF exactly as before. */
    posix_spawn_file_actions_t actions;
    if (posix_spawn_file_actions_init(&actions) != 0) {
        (void)close(ready[0]);
        (void)close(ready[1]);
        (void)close(input[0]);
        (void)close(input[1]);
        return -1;
    }
    (void)posix_spawn_file_actions_addclose(&actions, ready[0]);
    (void)posix_spawn_file_actions_addclose(&actions, input[1]);
    (void)posix_spawn_file_actions_adddup2(&actions, input[0], STDIN_FILENO);
    if (input[0] != STDIN_FILENO) {
        (void)posix_spawn_file_actions_addclose(&actions, input[0]);
    }
    char *const child_argv[] = {(char *)path, "__cbm_runtime_image_holder", NULL};
    pid_t child = -1;
    if (posix_spawn(&child, path, &actions, NULL, child_argv, environ) != 0) {
        child = -1;
    }
    (void)posix_spawn_file_actions_destroy(&actions);
    (void)close(ready[1]);
    (void)close(input[0]);
    char unexpected = '\0';
    ssize_t ready_count;
    do {
        ready_count = read(ready[0], &unexpected, 1);
    } while (ready_count < 0 && errno == EINTR);
    (void)close(ready[0]);
    int status = 0;
    bool running = child > 0 && ready_count == 0 && waitpid(child, &status, WNOHANG) == 0;
    if (!running) {
        (void)close(input[1]);
        if (child > 0) {
            (void)kill(child, SIGKILL);
            while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
        }
        return -1;
    }
    *release_fd_out = input[1];
    return child;
}

static void runtime_test_stop_blocked_executable(pid_t child, int release_fd) {
    if (release_fd >= 0) {
        (void)close(release_fd);
    }
    if (child <= 0) {
        return;
    }
    (void)kill(child, SIGTERM);
    int status = 0;
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
}

#endif

#if defined(__APPLE__) || defined(__linux__)
static bool runtime_test_self_image_path(char source[RUNTIME_TEST_PATH_CAP]) {
#ifdef __APPLE__
    int length = proc_pidpath(getpid(), source, RUNTIME_TEST_PATH_CAP);
    bool resolved = length > 0 && length < RUNTIME_TEST_PATH_CAP;
    if (resolved) {
        source[length] = '\0';
    }
#else
    ssize_t length = readlink("/proc/self/exe", source, RUNTIME_TEST_PATH_CAP - 1);
    bool resolved = length > 0 && length < (ssize_t)RUNTIME_TEST_PATH_CAP - 1;
    if (resolved) {
        source[length] = '\0';
    }
#endif
    return resolved;
}
#endif

static bool runtime_test_copy_self_image(const char *destination) {
#if defined(__APPLE__) || defined(__linux__)
    char source[RUNTIME_TEST_PATH_CAP];
    return runtime_test_self_image_path(source) &&
           runtime_test_copy_executable(source, destination);
#else
    (void)destination;
    return false;
#endif
}

TEST(daemon_runtime_kernel_process_fingerprint_is_stable_and_fail_closed) {
    char first[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char repeated[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char invalid[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    bool first_ok = cbm_daemon_runtime_process_build_fingerprint(runtime_test_process_id(), first);
    bool repeated_ok =
        cbm_daemon_runtime_process_build_fingerprint(runtime_test_process_id(), repeated);
    bool invalid_rejected = !cbm_daemon_runtime_process_build_fingerprint(UINT64_MAX, invalid);

    ASSERT_TRUE(first_ok);
    ASSERT_TRUE(repeated_ok);
    ASSERT_TRUE(runtime_test_is_fingerprint(first));
    ASSERT_STR_EQ(first, repeated);
    ASSERT_TRUE(invalid_rejected);
    ASSERT_STR_EQ(invalid, "");
    PASS();
}

#if defined(__APPLE__) || defined(__linux__)
TEST(daemon_runtime_process_fingerprint_never_hashes_replacement_path) {
    char directory[RUNTIME_TEST_PATH_CAP] = {0};
    char image_path[RUNTIME_TEST_PATH_CAP] = {0};
    char replacement_path[RUNTIME_TEST_PATH_CAP] = {0};
    int directory_written =
        snprintf(directory, sizeof(directory), "%s/cbm-runtime-image-XXXXXX", cbm_tmpdir());
    bool setup = directory_written > 0 && directory_written < (int)sizeof(directory) &&
                 cbm_mkdtemp(directory) != NULL;
    int image_written =
        setup ? snprintf(image_path, sizeof(image_path), "%s/image", directory) : -1;
    int replacement_written =
        setup ? snprintf(replacement_path, sizeof(replacement_path), "%s/replacement", directory)
              : -1;
    /* The copied image is this runner in holder mode, not a system utility:
     * a multi-call coreutils /bin/cat (uutils) prints "unknown program" and
     * exits when executed under the copied name. */
    setup = setup && image_written > 0 && image_written < (int)sizeof(image_path) &&
            replacement_written > 0 && replacement_written < (int)sizeof(replacement_path) &&
            runtime_test_copy_self_image(image_path);

    FILE *replacement_file = setup ? cbm_fopen(replacement_path, "wb") : NULL;
    bool replacement_written_ok =
        replacement_file && fputs("cbm-posix-replacement-image", replacement_file) >= 0;
    if (replacement_file) {
        replacement_written_ok = fclose(replacement_file) == 0 && replacement_written_ok;
    }
    setup = setup && replacement_written_ok;

    char original[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char replacement[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char observed[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    setup = setup && cbm_daemon_build_fingerprint_file(image_path, original);
    int release_fd = -1;
    pid_t child = setup ? runtime_test_spawn_blocked_executable(image_path, &release_fd) : -1;
    setup = setup && child > 0 && rename(replacement_path, image_path) == 0 &&
            cbm_daemon_build_fingerprint_file(image_path, replacement) &&
            strcmp(original, replacement) != 0;
    bool fingerprinted =
        setup && cbm_daemon_runtime_process_build_fingerprint((uint64_t)child, observed);

    runtime_test_stop_blocked_executable(child, release_fd);
    (void)unlink(replacement_path);
    (void)unlink(image_path);
    (void)rmdir(directory);

    ASSERT_TRUE(setup);
#ifdef __linux__
    /* /proc/<pid>/exe is an openable kernel link to the mapped inode, even
     * after that inode has been unlinked by the atomic replacement. */
    ASSERT_TRUE(fingerprinted);
    ASSERT_STR_EQ(observed, original);
#else
    /* macOS exposes mapped vnode identity but not a public handle to the
     * mapped executable. If the old vnode no longer has an openable path we
     * must fail closed; resolving and hashing the new path is forbidden. */
    ASSERT_TRUE(!fingerprinted || strcmp(observed, original) == 0);
#endif
    ASSERT_TRUE(!fingerprinted || strcmp(observed, replacement) != 0);
    PASS();
}
#endif

/* The executable-image fingerprint cache short-circuits the full-image hash for
 * a repeated file identity, and rolls its key when the binary changes so a
 * rebuild or atomic replacement never returns a stale digest. Results are
 * gathered first and asserted only after the stub is disarmed: an assertion
 * returns early, and an armed stub would replace every later fingerprint in
 * this process. */
TEST(daemon_runtime_fingerprint_cache_hit_miss_key_roll) {
    /* 64-hex placeholders, distinct enough to tell "cached" from "recomputed". */
    static const char digest_a[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    static const char digest_b[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] =
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const cbm_daemon_runtime_fingerprint_identity_for_testing_t image = {1,   2,   3,  100,
                                                                         200, 300, 400};
    cbm_daemon_runtime_fingerprint_identity_for_testing_t rolled = image;
    char miss[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char hit[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char mtime_rolled[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char ctime_rolled[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char inode_rolled[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};

    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();
    /* Miss: first sight of this identity pays the hash and stores digest_a. */
    cbm_daemon_runtime_fingerprint_cache_set_hash_stub_for_testing(digest_a);
    bool miss_ok = cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&image, &image, miss);
    int hashes_after_miss = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    /* Hit: the same identity returns the cached digest without calling the
     * hash, even though the stub would now yield a different value. */
    cbm_daemon_runtime_fingerprint_cache_set_hash_stub_for_testing(digest_b);
    bool hit_ok = cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&image, &image, hit);
    int hashes_after_hit = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    /* Key roll: a changed mtime (a rebuilt binary) misses and recomputes. */
    rolled = image;
    rolled.mtime_seconds = 101;
    bool mtime_ok =
        cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&rolled, &rolled, mtime_rolled);
    int hashes_after_mtime_roll = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    /* A changed change time (an in-place write, a metadata edit) rolls it too. */
    rolled = image;
    rolled.ctime_seconds = 301;
    bool ctime_ok =
        cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&rolled, &rolled, ctime_rolled);
    int hashes_after_ctime_roll = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    /* A changed inode (atomic replacement) likewise rolls the key. */
    rolled = image;
    rolled.inode = 9;
    bool inode_ok =
        cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&rolled, &rolled, inode_rolled);
    int hashes_after_inode_roll = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();

    ASSERT_TRUE(miss_ok);
    ASSERT_STR_EQ(miss, digest_a);
    ASSERT_EQ(hashes_after_miss, 1);
    ASSERT_TRUE(hit_ok);
    ASSERT_STR_EQ(hit, digest_a);
    ASSERT_EQ(hashes_after_hit, 1);
    ASSERT_TRUE(mtime_ok);
    ASSERT_STR_EQ(mtime_rolled, digest_b);
    ASSERT_EQ(hashes_after_mtime_roll, 2);
    ASSERT_TRUE(ctime_ok);
    ASSERT_STR_EQ(ctime_rolled, digest_b);
    ASSERT_EQ(hashes_after_ctime_roll, 3);
    ASSERT_TRUE(inode_ok);
    ASSERT_STR_EQ(inode_rolled, digest_b);
    ASSERT_EQ(hashes_after_inode_roll, 4);
    PASS();
}

/* A digest is committed only when the identity observed after the hash is the
 * one it was keyed on. An image that changed under the hash still yields the
 * bytes read for that acquisition (the acquire chain's own post-hash stat check
 * is what rejects it) but is never cached, so the next sight of the original
 * identity hashes again. */
TEST(daemon_runtime_fingerprint_cache_skips_image_changed_under_hash) {
    static const char digest[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] =
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const cbm_daemon_runtime_fingerprint_identity_for_testing_t image = {1,   2,   3,  100,
                                                                         200, 300, 400};
    cbm_daemon_runtime_fingerprint_identity_for_testing_t moved = image;
    moved.ctime_seconds = 301;
    char first[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char second[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};

    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();
    cbm_daemon_runtime_fingerprint_cache_set_hash_stub_for_testing(digest);
    bool first_ok = cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&image, &moved, first);
    int hashes_after_first = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    bool second_ok =
        cbm_daemon_runtime_fingerprint_cache_resolve_for_testing(&image, &image, second);
    int hashes_after_second = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();

    ASSERT_TRUE(first_ok);
    ASSERT_STR_EQ(first, digest);
    ASSERT_EQ(hashes_after_first, 1);
    ASSERT_TRUE(second_ok);
    ASSERT_STR_EQ(second, digest);
    ASSERT_EQ(hashes_after_second, 2);
    PASS();
}

/* The real acquire path: fingerprinting this process twice pays the image hash
 * once, and the second call is served from the cache inside the same bracketed
 * identity checks. This drives cbm_daemon_runtime_process_build_fingerprint,
 * not the seam, so a cache wired into the seam but not into the platform's
 * acquire site fails here. */
TEST(daemon_runtime_process_fingerprint_hashes_own_image_once_per_process) {
    static const char digest[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] =
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    char first[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char second[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};

    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();
    cbm_daemon_runtime_fingerprint_cache_set_hash_stub_for_testing(digest);
    bool first_ok = cbm_daemon_runtime_process_build_fingerprint(runtime_test_process_id(), first);
    int hashes_after_first = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    bool second_ok =
        cbm_daemon_runtime_process_build_fingerprint(runtime_test_process_id(), second);
    int hashes_after_second = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();

    ASSERT_TRUE(first_ok);
    ASSERT_TRUE(second_ok);
    ASSERT_STR_EQ(first, digest);
    ASSERT_STR_EQ(second, digest);
    ASSERT_EQ(hashes_after_first, 1);
    ASSERT_EQ(hashes_after_second, 1);
    PASS();
}

#if defined(__APPLE__) || defined(__linux__)
/* Only this process's own image is cached. The peer here is this very runner
 * spawned in holder mode, so its image has exactly the file identity the own
 * image is cached under: a cache keyed on that identity alone would answer for
 * the peer. A peer must be hashed on every fingerprint, before and after the
 * own image is cached, while the own image still costs one hash. */
TEST(daemon_runtime_process_fingerprint_caches_only_own_image) {
    static const char digest[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] =
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    char image_path[RUNTIME_TEST_PATH_CAP] = {0};
    char peer_first[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char peer_second[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char own_first[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char own_second[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    char peer_after_own[CBM_DAEMON_BUILD_FINGERPRINT_SIZE] = {0};
    int release_fd = -1;
    bool setup = runtime_test_self_image_path(image_path);
    pid_t child = setup ? runtime_test_spawn_blocked_executable(image_path, &release_fd) : -1;
    setup = setup && child > 0;

    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();
    cbm_daemon_runtime_fingerprint_cache_set_hash_stub_for_testing(digest);
    bool peer_first_ok =
        setup && cbm_daemon_runtime_process_build_fingerprint((uint64_t)child, peer_first);
    bool peer_second_ok =
        setup && cbm_daemon_runtime_process_build_fingerprint((uint64_t)child, peer_second);
    int hashes_after_peer = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    bool own_first_ok =
        cbm_daemon_runtime_process_build_fingerprint(runtime_test_process_id(), own_first);
    bool own_second_ok =
        cbm_daemon_runtime_process_build_fingerprint(runtime_test_process_id(), own_second);
    int hashes_after_own = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    bool peer_after_own_ok =
        setup && cbm_daemon_runtime_process_build_fingerprint((uint64_t)child, peer_after_own);
    int hashes_after_peer_again = cbm_daemon_runtime_fingerprint_hash_call_count_for_testing();
    cbm_daemon_runtime_fingerprint_cache_reset_for_testing();
    runtime_test_stop_blocked_executable(child, release_fd);

    ASSERT_TRUE(setup);
    ASSERT_TRUE(peer_first_ok);
    ASSERT_TRUE(peer_second_ok);
    ASSERT_TRUE(own_first_ok);
    ASSERT_TRUE(own_second_ok);
    ASSERT_TRUE(peer_after_own_ok);
    ASSERT_STR_EQ(peer_first, digest);
    ASSERT_STR_EQ(peer_second, digest);
    ASSERT_STR_EQ(own_first, digest);
    ASSERT_STR_EQ(own_second, digest);
    ASSERT_STR_EQ(peer_after_own, digest);
    /* Each peer fingerprint pays its own hash: a peer is never cached. */
    ASSERT_EQ(hashes_after_peer, 2);
    /* The own image is hashed once, then served from the cache. */
    ASSERT_EQ(hashes_after_own, 3);
    /* The cached own entry never answers for the peer's identical file. */
    ASSERT_EQ(hashes_after_peer_again, 4);
    PASS();
}
#endif

SUITE(daemon_fingerprint) {
    RUN_TEST(daemon_runtime_kernel_process_fingerprint_is_stable_and_fail_closed);
#if defined(__APPLE__) || defined(__linux__)
    RUN_TEST(daemon_runtime_process_fingerprint_never_hashes_replacement_path);
#endif
    RUN_TEST(daemon_runtime_fingerprint_cache_hit_miss_key_roll);
    RUN_TEST(daemon_runtime_fingerprint_cache_skips_image_changed_under_hash);
    RUN_TEST(daemon_runtime_process_fingerprint_hashes_own_image_once_per_process);
#if defined(__APPLE__) || defined(__linux__)
    RUN_TEST(daemon_runtime_process_fingerprint_caches_only_own_image);
#endif
}
