/*
 * artifact.c — Persistent artifact export/import for team sharing.
 *
 * Export: strip indexes → VACUUM INTO temp → zstd compress → write .zst + metadata
 * Import: decompress → write to cache → open (auto-creates indexes) → integrity check
 */
#include "foundation/constants.h"

enum {
    ART_DIR_PERMS = 0755,
    ART_ZSTD_FAST = 3,
    ART_ZSTD_BEST = 9,
    ART_RATIO_SCALE = 10,        /* multiply ratio by 10 for integer logging */
    ART_NUL = 1,                 /* NUL terminator byte */
    ART_NS_PER_SEC = 1000000000, /* nanoseconds per second (mtime_ns helper) */
    ART_OID_SHA1_LEN = 40,       /* hex length of a SHA-1 git object id */
    ART_OID_SHA256_LEN = 64,     /* hex length of a SHA-256 git object id */
};
#define ART_BYTES_PER_MB ((size_t)1024 * 1024)

/* Generous ceiling on an imported artifact's decompressed size. Real indexes
 * (a full Linux-kernel DB is ~14 GB) fit comfortably; a frame that declares
 * more than this is rejected before any allocation so a crafted content size
 * can neither trigger a runaway allocation nor be used to desync the decoder
 * capacity from the destination buffer. */
#define ART_MAX_DECOMPRESSED_BYTES ((size_t)64 * 1024 * ART_BYTES_PER_MB)

#include "pipeline/artifact.h"
#include "store/store.h"
#include "foundation/platform.h"
#include "foundation/compat_fs.h"
#include "foundation/compat.h"
#include "foundation/log.h"
#include "foundation/str_util.h"   /* cbm_validate_shell_arg — git shell-out hardening */
#include "foundation/hash_table.h" /* CBMHashTable — reconcile membership sets */

#include "zstd_store.h"

#include <sqlite3.h>
#include <yyjson/yyjson.h>

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#ifdef _WIN32
#include <windows.h>
#include "foundation/win_utf8.h" /* cbm_path_to_wide */
#endif

/* ── Helpers ──────────────────────────────────────────────────────── */

/* Thread-local rotating buffers for small int→string conversions (logging).
 * Rotating allows multiple itoa_buf() calls in a single log statement. */
enum { ART_RING = 4, ART_RING_MASK = 3 };
static _Thread_local char g_export_error[CBM_SZ_512];

static const char *itoa_buf(int v) {
    static _Thread_local char bufs[ART_RING][CBM_SZ_32];
    static _Thread_local int idx = 0;
    int i = idx;
    idx = (idx + ART_NUL) & ART_RING_MASK;
    snprintf(bufs[i], sizeof(bufs[i]), "%d", v);
    return bufs[i];
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* Same rotating-buffer trick for 64-bit values. mtime_ns does not fit an int,
 * and a diagnostic that truncates the number it is there to explain is worse
 * than no diagnostic. */
static const char *i64_buf(int64_t v) {
    static _Thread_local char bufs[ART_RING][CBM_SZ_32];
    static _Thread_local int idx = 0;
    int i = idx;
    idx = (idx + ART_NUL) & ART_RING_MASK;
    snprintf(bufs[i], sizeof(bufs[i]), "%lld", (long long)v);
    return bufs[i];
}
#endif

const char *cbm_artifact_export_last_error(void) {
    return g_export_error[0] ? g_export_error : NULL;
}

static void clear_export_error(void) {
    g_export_error[0] = '\0';
}

static int artifact_export_fail(const char *stage, const char *path, const char *err, int err_no) {
    const char *safe_stage = stage ? stage : "unknown";
    const char *safe_err = err ? err : "unknown";

    if (path && err_no != 0) {
        snprintf(g_export_error, sizeof(g_export_error), "%s: %s errno=%d path=%s", safe_stage,
                 safe_err, err_no, path);
    } else if (path) {
        snprintf(g_export_error, sizeof(g_export_error), "%s: %s path=%s", safe_stage, safe_err,
                 path);
    } else if (err_no != 0) {
        snprintf(g_export_error, sizeof(g_export_error), "%s: %s errno=%d", safe_stage, safe_err,
                 err_no);
    } else {
        snprintf(g_export_error, sizeof(g_export_error), "%s: %s", safe_stage, safe_err);
    }

    if (path && err_no != 0) {
        cbm_log_error("artifact.export", "stage", safe_stage, "err", safe_err, "errno",
                      itoa_buf(err_no), "path", path);
    } else if (path) {
        cbm_log_error("artifact.export", "stage", safe_stage, "err", safe_err, "path", path);
    } else if (err_no != 0) {
        cbm_log_error("artifact.export", "stage", safe_stage, "err", safe_err, "errno",
                      itoa_buf(err_no));
    } else {
        cbm_log_error("artifact.export", "stage", safe_stage, "err", safe_err);
    }
    return CBM_NOT_FOUND;
}

/* Build path: <repo>/.codebase-memory/<name> into caller-owned buf. */
static bool artifact_path(char *buf, size_t bufsz, const char *repo_path, const char *name) {
    int n = snprintf(buf, bufsz, "%s/%s/%s", repo_path, CBM_ARTIFACT_DIR, name);
    return n >= 0 && (size_t)n < bufsz;
}

/* Read entire file into malloc'd buffer. Sets *out_len. Returns NULL on error. */
static char *read_file_alloc(const char *path, size_t *out_len) {
    FILE *fp = cbm_fopen(path, "rb");
    if (!fp) {
        return NULL;
    }
    (void)fseek(fp, 0, SEEK_END);
    long sz = ftell(fp);
    if (sz <= 0) {
        (void)fclose(fp);
        return NULL;
    }
    (void)fseek(fp, 0, SEEK_SET);
    char *buf = malloc((size_t)sz);
    if (!buf) {
        (void)fclose(fp);
        return NULL;
    }
    size_t rd = fread(buf, ART_NUL, (size_t)sz, fp);
    (void)fclose(fp);
    if ((long)rd != sz) {
        free(buf);
        return NULL;
    }
    *out_len = (size_t)sz;
    return buf;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/artifact_file.rs replaces, for comparison. */
static void file_error_clear(cbm_artifact_file_error_t *out) {
    if (out) {
        out->err = NULL;
        out->err_no = 0;
    }
}

static void file_error_set(cbm_artifact_file_error_t *out, const char *err, int err_no) {
    if (out) {
        out->err = err;
        out->err_no = err_no;
    }
}

int cbm_artifact_test_write_file_c(const char *path, const void *data, size_t len,
                                   cbm_artifact_file_error_t *out_err) {
    file_error_clear(out_err);

    char tmp[CBM_SZ_4K];
    int n = snprintf(tmp, sizeof(tmp), "%s.tmp", path);
    if (n < 0 || (size_t)n >= sizeof(tmp)) {
        file_error_set(out_err, "path_too_long", 0);
        return CBM_NOT_FOUND;
    }

    /* cbm_fopen / cbm_rename_replace: wide paths on Windows. The ANSI CRT fopen
     * and MoveFileExA mangled a repo path outside the active code page (a CJK
     * checkout), so every persistent export failed there (#1171). */
    FILE *fp = cbm_fopen(tmp, "wb");
    if (!fp) {
        file_error_set(out_err, "open_temp", errno);
        return CBM_NOT_FOUND;
    }

    size_t wr = fwrite(data, ART_NUL, len, fp);
    if (wr != len) {
        int saved_errno = ferror(fp) ? errno : 0;
        (void)fclose(fp);
        cbm_unlink(tmp);
        file_error_set(out_err, "write_temp", saved_errno);
        return CBM_NOT_FOUND;
    }

    if (fclose(fp) != 0) {
        int saved_errno = errno;
        cbm_unlink(tmp);
        file_error_set(out_err, "close_temp", saved_errno);
        return CBM_NOT_FOUND;
    }

    /* Replace-existing rename (MoveFileExW write-through on Windows, the
     * approach suggested by @Ayush7Ranjan in #492); errno carries the cause. */
    if (cbm_rename_replace(tmp, path) != 0) {
        int saved_errno = errno;
        cbm_unlink(tmp);
        file_error_set(out_err, "rename_temp", saved_errno);
        return CBM_NOT_FOUND;
    }
    return 0;
}
#endif

#ifdef _WIN32
#define ARTIFACT_NULL_DEV "NUL"
#else
#define ARTIFACT_NULL_DEV "/dev/null"
#endif

/* See artifact.h. Mirrors git_context.c's git_validate_repo_path (the best-hardened
 * git shell-out): cbm_validate_shell_arg rejects quote / backslash / substitution
 * metacharacters, and on Windows we also reject the cmd.exe expansion metacharacters
 * % ! ^. Callers then use DOUBLE quotes (honored by both POSIX sh and cmd.exe, unlike
 * single quotes on cmd.exe), so a repo path may legitimately contain spaces. */
bool cbm_artifact_repo_path_is_shell_safe(const char *repo_path) {
    return cbm_validate_shell_path_arg(repo_path);
}

/* Get current git HEAD hash. buf must be >= CBM_SZ_64. Returns false on error. */
static bool git_head_hash(const char *repo_path, char *buf, size_t bufsz) {
    char cmd[CBM_SZ_1K];
    if (!cbm_artifact_repo_path_is_shell_safe(repo_path)) {
        buf[0] = '\0';
        return false;
    }
    int n =
        snprintf(cmd, sizeof(cmd), "git -C \"%s\" rev-parse HEAD 2>" ARTIFACT_NULL_DEV, repo_path);
    if (n < 0 || (size_t)n >= sizeof(cmd)) {
        buf[0] = '\0'; /* truncated command → don't run a malformed shell string (parity with
                          git_context.c) */
        return false;
    }
    FILE *fp = cbm_popen_git(cmd);
    if (!fp) {
        buf[0] = '\0';
        return false;
    }
    buf[0] = '\0';
    if (fgets(buf, (int)bufsz, fp)) {
        /* Strip trailing newline */
        size_t len = strlen(buf);
        while (len > 0 && (buf[len - ART_NUL] == '\n' || buf[len - ART_NUL] == '\r')) {
            buf[--len] = '\0';
        }
    }
    (void)cbm_pclose(fp);
    return buf[0] != '\0';
}

/* Generate ISO 8601 timestamp into buf. */
static void iso_timestamp(char *buf, size_t bufsz) {
    time_t now = time(NULL);
    struct tm tm;
#ifdef _WIN32
    gmtime_s(&tm, &now);
#else
    gmtime_r(&now, &tm);
#endif
    (void)strftime(buf, bufsz, "%Y-%m-%dT%H:%M:%SZ", &tm);
}

/* ── Git + trust helpers for bootstrap reconciliation ─────────────
 *
 * SHELL QUOTING RULE (see cbm_artifact_repo_path_is_shell_safe above): every
 * git command built here is run through cbm_popen, which on Windows executes
 * `cmd.exe /c <cmd>`. cmd.exe does NOT honor single quotes — it passes them
 * through to git as literal characters — so a single-quoted argument silently
 * becomes part of the value and the command misbehaves rather than failing
 * loudly. DOUBLE quotes are honored by both POSIX sh and cmd.exe and are the
 * only form used below. For the same reason no argument here contains `^`:
 * that is cmd.exe's escape character. */

/* Portable mtime in nanoseconds. MUST stay bit-identical to
 * pipeline_incremental.c's stat_mtime_ns: that is the function the incremental
 * classifier compares a restamped row against, and a differing encoding would
 * make every restamped row look changed. */
static int64_t art_stat_mtime_ns(const struct stat *st) {
#ifdef __APPLE__
    return ((int64_t)st->st_mtimespec.tv_sec * ART_NS_PER_SEC) + (int64_t)st->st_mtimespec.tv_nsec;
#elif defined(_WIN32)
    return (int64_t)st->st_mtime * ART_NS_PER_SEC;
#else
    return ((int64_t)st->st_mtim.tv_sec * ART_NS_PER_SEC) + (int64_t)st->st_mtim.tv_nsec;
#endif
}

/* Stat a path, refusing symlinks. Returns 0 on success, CBM_NOT_FOUND to skip.
 * Mirrors discover.c's safe_stat / pass_pkgmap.c's pkgmap_safe_stat.
 *
 * Symlinks are refused rather than followed because git tracks a symlink's
 * LINK TEXT, not its target's content: "unchanged" from git means the link
 * still points at the same name, which says nothing about the bytes the
 * indexer would actually parse. Following it would stamp the target's mtime
 * into the row and let a changed target read as unchanged. Discovery already
 * skips symlinks (discover.c safe_stat), so in practice no such row exists —
 * this keeps the invariant true even if that ever changes.
 *
 * On Windows the wide stat also keeps non-ASCII repo paths off the ANSI CRT
 * (the cbm_fopen rule applied to stat). */
static int reconcile_stat_no_symlink(const char *abs_path, struct stat *st) {
#ifdef _WIN32
    wchar_t *wpath = cbm_path_to_wide(abs_path);
    if (!wpath) {
        return CBM_NOT_FOUND;
    }
    DWORD attr = GetFileAttributesW(wpath);
    if (attr != INVALID_FILE_ATTRIBUTES && (attr & FILE_ATTRIBUTE_REPARSE_POINT)) {
        free(wpath);
        return CBM_NOT_FOUND; /* junction / symlink — same escape hatch */
    }
    struct _stat64 wst;
    int ret = _wstat64(wpath, &wst);
    free(wpath);
    if (ret != 0) {
        return CBM_NOT_FOUND;
    }
    st->st_mode = wst.st_mode;
    st->st_size = wst.st_size;
    st->st_mtime = wst.st_mtime;
    return 0;
#else
    if (lstat(abs_path, st) != 0) {
        return CBM_NOT_FOUND;
    }
    if (S_ISLNK(st->st_mode)) {
        return CBM_NOT_FOUND;
    }
    return 0;
#endif
}

/* Build `git -C "<repo>" <args> 2><null>` with a shell-validated repo path.
 * repo_path is the only untrusted component; args is a trusted literal or a
 * hex-validated commit string (never arbitrary data). Returns false on
 * shell-arg validation failure or truncation. */
static bool build_git_cmd(char *buf, size_t bufsz, const char *repo_path, const char *args) {
    if (!cbm_artifact_repo_path_is_shell_safe(repo_path)) {
        return false;
    }
    int n = snprintf(buf, bufsz, "git -C \"%s\" %s 2>" ARTIFACT_NULL_DEV, repo_path, args);
    return n >= 0 && (size_t)n < bufsz;
}

/* Run a git command; return true iff it exits 0. Output is drained (not kept)
 * so `diff --quiet` semantics work and large outputs don't SIGPIPE. */
static bool git_run_ok(const char *repo_path, const char *args) {
    char cmd[CBM_SZ_2K];
    if (!build_git_cmd(cmd, sizeof(cmd), repo_path, args)) {
        return false;
    }
    FILE *fp = cbm_popen_git(cmd);
    if (!fp) {
        return false;
    }
    char drain[CBM_SZ_4K];
    while (fread(drain, 1, sizeof(drain), fp) > 0) {}
    return cbm_pclose(fp) == 0;
}

/* Run a git command and capture the FULL stdout (NUL bytes preserved) into a
 * growing malloc'd buffer. Empty output is success with *out_len = 0. Returns
 * 0 on success, CBM_NOT_FOUND on popen / non-zero-exit / OOM. Caller frees *out. */
static int git_capture_full(const char *repo_path, const char *args, char **out, size_t *out_len) {
    *out = NULL;
    *out_len = 0;
    char cmd[CBM_SZ_2K];
    if (!build_git_cmd(cmd, sizeof(cmd), repo_path, args)) {
        return CBM_NOT_FOUND;
    }
    FILE *fp = cbm_popen_git(cmd);
    if (!fp) {
        return CBM_NOT_FOUND;
    }
    size_t cap = CBM_SZ_4K;
    size_t len = 0;
    char *buf = malloc(cap);
    if (!buf) {
        (void)cbm_pclose(fp);
        return CBM_NOT_FOUND;
    }
    size_t n;
    while ((n = fread(buf + len, 1, cap - len, fp)) > 0) {
        len += n;
        if (len == cap) {
            size_t ncap = cap * PAIR_LEN;
            char *tmp = realloc(buf, ncap);
            if (!tmp) {
                free(buf);
                (void)cbm_pclose(fp);
                return CBM_NOT_FOUND;
            }
            buf = tmp;
            cap = ncap;
        }
    }
    int rc = cbm_pclose(fp);
    if (rc != 0) {
        free(buf);
        return CBM_NOT_FOUND;
    }
    *out = buf;
    *out_len = len;
    return 0;
}

/* True iff `commit` names an object that exists locally AND is a commit
 * (shallow/partial-clone guard).
 *
 * Deliberately `cat-file -t <oid>` rather than `cat-file -e <oid>^{commit}`:
 * the peel suffix contains `^`, which is cmd.exe's escape character. Quoting
 * cannot be relied on to neutralise it across both shells, and a mangled
 * argument here would silently disable reconciliation on Windows. `-t` needs
 * no metacharacters at all — the oid is already hex-validated. */
static bool git_commit_exists(const char *repo_path, const char *commit) {
    char args[CBM_SZ_128];
    int n = snprintf(args, sizeof(args), "cat-file -t %s", commit);
    if (n < 0 || (size_t)n >= sizeof(args)) {
        return false;
    }
    char *type = NULL;
    size_t type_len = 0;
    if (git_capture_full(repo_path, args, &type, &type_len) != 0) {
        return false;
    }
    static const char kCommit[] = "commit";
    size_t want = sizeof(kCommit) - ART_NUL;
    bool is_commit = type_len >= want && memcmp(type, kCommit, want) == 0 &&
                     (type_len == want || type[want] == '\n' || type[want] == '\r');
    free(type);
    return is_commit;
}

/* True iff the working tree has no tracked/staged/untracked changes outside
 * .codebase-memory/. The export itself writes .codebase-memory/, so a blanket
 * dirty check would always fail; excluding that subtree is what makes the
 * "clean export" invariant checkable.
 *
 * The `:(exclude)` pathspec is DOUBLE-quoted: its parentheses are shell
 * grouping metacharacters under POSIX sh and cmd.exe alike, and double quotes
 * are the one form both honor. (Single quotes here were the Windows bug: under
 * cmd.exe git received a literal leading `'`, no path ever matched the
 * pathspec, `diff --quiet` reported dirty, and the clean-basis marker was
 * never written on Windows.) */
static bool tree_clean_for_reconcile(const char *repo_path) {
    /* Tracked (staged + unstaged) changes vs HEAD, excluding .codebase-memory. */
    if (!git_run_ok(repo_path, "diff --quiet HEAD -- . \":(exclude).codebase-memory\"")) {
        return false;
    }
    /* Untracked (non-ignored) files outside .codebase-memory. */
    static const char *const ls_args =
        "ls-files -z --others --exclude-standard -- . \":(exclude).codebase-memory\"";
    char *untracked = NULL;
    size_t un_len = 0;
    if (git_capture_full(repo_path, ls_args, &untracked, &un_len) != 0) {
        return false;
    }
    bool clean = (un_len == 0);
    free(untracked);
    return clean;
}

/* Description of why the last export on THIS thread withheld the clean-basis
 * marker; empty when it wrote one. See cbm_artifact_reconcile_basis_last_blocker. */
static _Thread_local char g_basis_blocker[CBM_SZ_512];

const char *cbm_artifact_reconcile_basis_last_blocker(void) {
    return g_basis_blocker[0] ? g_basis_blocker : NULL;
}

typedef struct {
    const char *repo_path;
    const char *db_path;
    const char *project;
    cbm_store_t *store;
    cbm_file_hash_t *rows;
    int row_count;
} artifact_basis_t;

static bool artifact_basis_tree_clean(void *data) {
    return tree_clean_for_reconcile(((artifact_basis_t *)data)->repo_path);
}

static int artifact_basis_rows(void *data, const cbm_file_hash_t **rows, int *count) {
    artifact_basis_t *basis = data;
    /* A normal open would put the index into WAL mode. The next update could
     * then not replace it while another program reads it. */
    basis->store = cbm_store_open_path_query(basis->db_path);
    if (!basis->store) {
        return 1;
    }
    if (cbm_store_get_file_hashes(basis->store, basis->project, &basis->rows, &basis->row_count) !=
        CBM_STORE_OK) {
        return 2;
    }
    *rows = basis->rows;
    *count = basis->row_count;
    return 0;
}

/* The stamp of one file.
 *
 * The disk side MUST be read with cbm_path_info_utf8, because that is the
 * function that WROTE the rows being compared: the semantic manifest stamps
 * every row via pipeline_incremental.c's semantic_manifest_hash_file, which
 * calls cbm_path_info_utf8. On POSIX any lstat-based helper agrees with it,
 * but on Windows cbm_path_info_utf8 derives mtime_ns from ftLastWriteTime
 * (100-ns FILETIME ticks) while a _wstat64 st_mtime carries WHOLE SECONDS —
 * so a seconds-truncated re-stat can only ever equal the stored value when a
 * file's write time lands exactly on a second boundary. It essentially never
 * does, which made this check fail for every row on Windows and only on
 * Windows, suppressing the reconcile_basis marker there. Compare like with
 * like: same function on both sides, no encoding to keep in sync.
 *
 * cbm_path_info_utf8 reports symlinks/reparse points rather than following
 * them, so the is_symlink/is_regular guard below preserves exactly the
 * refusal reconcile_stat_no_symlink provides (git tracks a symlink's link
 * text, not its target's bytes). */
static int artifact_basis_disk(void *data, const char *rel_path, int64_t *mtime_ns, int64_t *size) {
    char abs[CBM_SZ_4K];
    int n = snprintf(abs, sizeof(abs), "%s/%s", ((artifact_basis_t *)data)->repo_path, rel_path);
    if (n < 0 || n >= (int)sizeof(abs)) {
        return 1;
    }
    cbm_path_info_t info;
    if (cbm_path_info_utf8(abs, &info) != 0 || !info.is_regular || info.is_symlink) {
        return 2;
    }
    *mtime_ns = info.mtime_ns;
    *size = info.size;
    return 0;
}

/* Whether the index matches a clean checkout of `commit`. artifact_basis.rs
 * decides. The reason is kept in g_basis_blocker, because a later check would
 * find another one: the export leaves an untracked .gitattributes behind. */
static bool reconcile_basis_trusted(const char *repo_path, const char *db_path,
                                    const char *project_name, const char *commit) {
    static const cbm_artifact_basis_ops_t ops = {
        .tree_clean = artifact_basis_tree_clean,
        .rows = artifact_basis_rows,
        .disk = artifact_basis_disk,
    };
    artifact_basis_t basis = {.repo_path = repo_path, .db_path = db_path, .project = project_name};
    bool trusted = cbm_rust_artifact_basis(&basis, &ops, commit, project_name, g_basis_blocker,
                                           sizeof(g_basis_blocker));
    cbm_store_free_file_hashes(basis.rows, basis.row_count);
    if (basis.store) {
        cbm_store_close(basis.store);
    }
    return trusted;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/artifact_basis.rs replaces, for comparison. */
static bool is_hex_oid(const char *s) {
    if (!s) {
        return false;
    }
    size_t len = strlen(s);
    if (len != ART_OID_SHA1_LEN && len != ART_OID_SHA256_LEN) {
        return false;
    }
    for (size_t i = 0; i < len; i++) {
        char c = s[i];
        if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F'))) {
            return false;
        }
    }
    return true;
}

static bool reconcile_is_synthetic_row(const char *rel_path) {
    static const char prefix[] = CBM_ARTIFACT_DIR "/";
    return rel_path && strncmp(rel_path, prefix, sizeof(prefix) - ART_NUL) == 0;
}

static bool basis_rows_match_c(void *data, const cbm_artifact_basis_ops_t *ops, const char *project,
                               char *detail, size_t detail_sz) {
    const cbm_file_hash_t *hashes = NULL;
    int count = 0;
    int rc = ops->rows(data, &hashes, &count);
    if (rc == 1) {
        snprintf(detail, detail_sz, "store_unreadable");
        return false;
    }
    if (rc != 0) {
        snprintf(detail, detail_sz, "file_hashes_unreadable project=%s", project);
        return false;
    }
    for (int i = 0; i < count; i++) {
        if (reconcile_is_synthetic_row(hashes[i].rel_path)) {
            continue;
        }
        int64_t mtime_ns = 0;
        int64_t size = 0;
        rc = ops->disk(data, hashes[i].rel_path, &mtime_ns, &size);
        if (rc != 0) {
            snprintf(detail, detail_sz, "path=%s reason=%s", hashes[i].rel_path,
                     rc == 1 ? "path_too_long" : "not_a_readable_regular_file");
            return false;
        }
        if (mtime_ns != hashes[i].mtime_ns || size != hashes[i].size) {
            snprintf(detail, detail_sz,
                     "path=%s reason=%s stored_mtime_ns=%s disk_mtime_ns=%s stored_size=%s "
                     "disk_size=%s",
                     hashes[i].rel_path, size != hashes[i].size ? "size_differs" : "mtime_differs",
                     i64_buf(hashes[i].mtime_ns), i64_buf(mtime_ns), i64_buf(hashes[i].size),
                     i64_buf(size));
            return false;
        }
    }
    return true;
}

bool cbm_artifact_test_basis_c(void *data, const cbm_artifact_basis_ops_t *ops, const char *commit,
                               const char *project, char *reason, size_t capacity) {
    reason[0] = '\0';
    if (!commit[0]) {
        snprintf(reason, capacity, "head_unresolved");
        return false;
    }
    if (!is_hex_oid(commit)) {
        snprintf(reason, capacity, "head_not_hex_oid");
        return false;
    }
    if (!ops->tree_clean(data)) {
        snprintf(reason, capacity, "tree_not_clean");
        return false;
    }
    char detail[CBM_SZ_256] = "";
    if (!basis_rows_match_c(data, ops, project, detail, sizeof(detail))) {
        snprintf(reason, capacity, "db_hashes_differ_from_disk %s", detail);
        return false;
    }
    return true;
}
#endif

/* ── Metadata read/write ─────────────────────────────────────────── */

/* Read artifact.json. False if it is missing or not JSON. `commit` is optional;
 * the caller frees it. */
static bool read_metadata(const char *repo_path, cbm_artifact_metadata_t *out, char **commit) {
    char meta_path[CBM_SZ_4K];
    if (!artifact_path(meta_path, sizeof(meta_path), repo_path, CBM_ARTIFACT_META)) {
        return false;
    }
    size_t len = 0;
    char *json = read_file_alloc(meta_path, &len);
    if (!json) {
        return false;
    }
    bool ok = cbm_rust_artifact_metadata_read(json, len, out, commit);
    free(json);
    return ok;
}

/* Read schema_version from artifact.json. Returns -1 if missing/invalid. */
static int read_metadata_version(const char *repo_path) {
    cbm_artifact_metadata_t meta;
    return read_metadata(repo_path, &meta, NULL) ? meta.schema_version : CBM_NOT_FOUND;
}

/* Write artifact.json metadata. */
static int write_metadata(const char *repo_path, const char *project_name, const char *commit,
                          int nodes, int edges, size_t original_size, size_t compressed_size,
                          int compression_level, bool reconcile_trusted) {
    char ts[CBM_SZ_64];
    iso_timestamp(ts, sizeof(ts));
    const cbm_artifact_metadata_write_t meta = {
        .schema_version = CBM_ARTIFACT_SCHEMA_VERSION,
        .commit = commit,
        .indexed_at = ts,
        .project = project_name,
        .nodes = nodes,
        .edges = edges,
        .original_size = original_size,
        .compressed_size = compressed_size,
        .compression_level = compression_level,
        .reconcile_trusted = reconcile_trusted,
    };
    char *json = cbm_rust_artifact_metadata_write(&meta);
    if (!json) {
        return artifact_export_fail("write_metadata", NULL, "json_encode", 0);
    }

    char meta_path[CBM_SZ_4K];
    if (!artifact_path(meta_path, sizeof(meta_path), repo_path, CBM_ARTIFACT_META)) {
        free(json);
        return artifact_export_fail("write_metadata", repo_path, "path_too_long", 0);
    }
    cbm_artifact_file_error_t ioerr;
    int rc = cbm_rust_artifact_write_file(meta_path, json, strlen(json), &ioerr);
    free(json);
    if (rc != 0) {
        return artifact_export_fail("write_metadata", meta_path, ioerr.err, ioerr.err_no);
    }
    return rc;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/artifact_metadata.rs replaces, for comparison. */
char *cbm_artifact_test_metadata_write_c(const cbm_artifact_metadata_write_t *meta) {
    yyjson_mut_doc *doc = yyjson_mut_doc_new(NULL);
    yyjson_mut_val *root = yyjson_mut_obj(doc);
    yyjson_mut_doc_set_root(doc, root);
    yyjson_mut_obj_add_int(doc, root, "schema_version", meta->schema_version);
    yyjson_mut_obj_add_str(doc, root, "commit", meta->commit);
    yyjson_mut_obj_add_str(doc, root, "indexed_at", meta->indexed_at);
    yyjson_mut_obj_add_str(doc, root, "project", meta->project);
    yyjson_mut_obj_add_int(doc, root, "nodes", meta->nodes);
    yyjson_mut_obj_add_int(doc, root, "edges", meta->edges);
    yyjson_mut_obj_add_uint(doc, root, "original_size", meta->original_size);
    yyjson_mut_obj_add_uint(doc, root, "compressed_size", meta->compressed_size);
    yyjson_mut_obj_add_int(doc, root, "compression_level", meta->compression_level);
    if (meta->reconcile_trusted) {
        yyjson_mut_obj_add_str(doc, root, "reconcile_basis", "git-clean-head");
    }
    char *json = yyjson_mut_write(doc, YYJSON_WRITE_PRETTY, NULL);
    yyjson_mut_doc_free(doc);
    return json;
}

bool cbm_artifact_test_metadata_read_c(const char *json, size_t len, cbm_artifact_metadata_t *out,
                                       char **commit) {
    yyjson_doc *doc = yyjson_read(json, len, 0);
    if (!doc) {
        return false;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *ver = yyjson_obj_get(root, "schema_version");
    out->schema_version = ver ? yyjson_get_int(ver) : CBM_NOT_FOUND;
    yyjson_val *size = yyjson_obj_get(root, "original_size");
    out->original_size = size ? yyjson_get_uint(size) : 0;
    const char *basis = yyjson_get_str(yyjson_obj_get(root, "reconcile_basis"));
    out->reconcile_trusted = basis && strcmp(basis, "git-clean-head") == 0;
    const char *text = yyjson_get_str(yyjson_obj_get(root, "commit"));
    *commit = NULL;
    if (text && text[0]) {
        size_t text_len = strlen(text);
        *commit = malloc(text_len + ART_NUL);
        if (*commit) {
            memcpy(*commit, text, text_len + ART_NUL);
        }
    }
    yyjson_doc_free(doc);
    return true;
}
#endif

/* ── .gitattributes setup ────────────────────────────────────────── */

static void ensure_gitattributes(const char *repo_path) {
    char ga_path[CBM_SZ_4K];
    artifact_path(ga_path, sizeof(ga_path), repo_path, ".gitattributes");

    /* Atomic create-only-if-absent: the "x" mode (O_CREAT|O_EXCL) closes the
     * TOCTOU window between checking existence and writing. If the file
     * exists, the open fails with EEXIST and we leave it untouched.
     * cbm_fopen, not open(): the ANSI CRT open() cannot create the file under
     * a repo path outside the active code page on Windows, which silently
     * dropped the merge=ours protection there (#1171). */
    errno = 0;
    FILE *fp = cbm_fopen(ga_path, "wbx");
    if (!fp) {
        int open_errno = errno;
        if (open_errno != EEXIST) {
            cbm_log_warn("artifact.gitattributes.open", "path", ga_path, "err",
                         strerror(open_errno));
        }
        /* fall through to merge driver setup either way */
    } else {
        /* Order matters: attributes apply left to right and the `binary`
         * macro expands to `-diff -merge -text`, so a trailing `binary`
         * unsets `merge=ours` and the conflict prevention this file
         * exists for never engages. The macro must come first. */
        (void)fputs("# Auto-generated by codebase-memory-mcp\n"
                    "# Prevent merge conflicts on compressed artifact\n" CBM_ARTIFACT_FILENAME
                    " binary merge=ours\n",
                    fp);
        (void)fclose(fp);
    }

    /* Best-effort: configure merge driver */
    if (!cbm_artifact_repo_path_is_shell_safe(repo_path)) {
        return;
    }
    char cmd[CBM_SZ_1K];
    int n = snprintf(cmd, sizeof(cmd),
                     "git -C \"%s\" config merge.ours.driver true 2>" ARTIFACT_NULL_DEV, repo_path);
    if (n < 0 || (size_t)n >= sizeof(cmd)) {
        return; /* truncated command → skip (parity with git_context.c) */
    }
    FILE *p = cbm_popen_git(cmd);
    if (p) {
        (void)cbm_pclose(p);
    }
}

/* ── Export helpers ───────────────────────────────────────────────── */

/* Owner-private scratch directory holding the snapshot copy.
 *
 * VACUUM INTO refuses to write a destination that already exists, so the
 * destination file cannot be pre-created with exclusive semantics the way
 * cbm_mkstemp would — sqlite has to be the one that creates it. Containing it in
 * a directory only this user can enter buys the same protection: cbm_mkdtemp
 * creates with 0700 on POSIX and an explicit owner-only DACL on Windows, and the
 * XXXXXX suffix makes the path unguessable. The old fixed
 * "<tmp>/cbm_artifact_tmp.db" was vulnerable on both counts — another local user
 * could pre-plant a symlink there to redirect the copy, and two concurrent
 * exports collided on the one name. */
typedef struct {
    char dir[CBM_SZ_512]; /* cbm_mkdtemp copies its result back into this buffer */
    char db[CBM_SZ_4K];
} artifact_snapshot_tmp_t;

static bool artifact_snapshot_tmp_open(artifact_snapshot_tmp_t *tmp) {
    tmp->dir[0] = '\0';
    tmp->db[0] = '\0';
    int written = snprintf(tmp->dir, sizeof(tmp->dir), "%s/cbm-artifact-XXXXXX", cbm_tmpdir());
    if (written <= 0 || (size_t)written >= sizeof(tmp->dir) || !cbm_mkdtemp(tmp->dir)) {
        tmp->dir[0] = '\0';
        return false;
    }
    written = snprintf(tmp->db, sizeof(tmp->db), "%s/snapshot.db", tmp->dir);
    if (written <= 0 || (size_t)written >= sizeof(tmp->db)) {
        (void)cbm_rmdir(tmp->dir);
        tmp->dir[0] = '\0';
        return false;
    }
    return true;
}

/* Anchored cleanup — every exit from prepare_snapshot_db runs this, so neither
 * the copy nor its WAL/SHM sidecars outlive the export. Removing the directory
 * last doubles as the check that nothing was left inside it: rmdir only
 * succeeds once it is empty. */
static void artifact_snapshot_tmp_close(artifact_snapshot_tmp_t *tmp) {
    if (tmp->dir[0] == '\0') {
        return;
    }
    static const char *const suffixes[] = {"-wal", "-shm"};
    for (size_t i = 0; i < sizeof(suffixes) / sizeof(suffixes[0]); i++) {
        char sidecar[CBM_SZ_4K];
        int written = snprintf(sidecar, sizeof(sidecar), "%s%s", tmp->db, suffixes[i]);
        if (written > 0 && (size_t)written < sizeof(sidecar)) {
            (void)cbm_unlink(sidecar);
        }
    }
    (void)cbm_unlink(tmp->db);
    (void)cbm_rmdir(tmp->dir);
    tmp->dir[0] = '\0';
}

/* Copy the index as one consistent state and read the copy. `strip_indexes` drops
 * the indexes that an import builds again. Returns malloc'd buffer or NULL. */
static char *prepare_snapshot_db(const char *db_path, size_t *out_size, bool strip_indexes,
                                 const cbm_adr_t *adr) {
    artifact_snapshot_tmp_t tmp;
    if (!artifact_snapshot_tmp_open(&tmp)) {
        artifact_export_fail("prepare_snapshot_dir", cbm_tmpdir(), "private_tmpdir_failed", errno);
        return NULL;
    }
    /* Fresh private directory ⇒ the destination is absent by construction, which
     * is exactly what VACUUM INTO requires. The old unlink-the-stale-file step
     * is gone with the fixed name it existed to clear. */
    const char *tmp_path = tmp.db;

    char *error = NULL;
    int rc = cbm_rust_artifact_snapshot(db_path, tmp_path, strip_indexes, adr, &error);
    if (rc != 0) {
        artifact_export_fail(rc == 1 ? "open_source_db" : "vacuum_into",
                             rc == 1 ? db_path : tmp_path, error, 0);
        free(error);
        artifact_snapshot_tmp_close(&tmp);
        return NULL;
    }

    /* Reopened by path rather than held on a descriptor across VACUUM INTO,
     * because sqlite owns the create. The private directory is what makes that
     * safe: an attacker who cannot enter it cannot swap the file underneath. */
    char *data = read_file_alloc(tmp_path, out_size);
    if (!data || *out_size == 0) {
        artifact_export_fail("read_stripped_db", tmp_path, "empty_or_unreadable", errno);
    }
    /* Removes the copy, its WAL/SHM sidecars, and the private directory. */
    artifact_snapshot_tmp_close(&tmp);
    return data;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/artifact_snapshot.rs replaces, for comparison. */
/* SQL to drop all user-created indexes (not autoindexes, not FTS5). */
static const char *DROP_INDEXES_SQL = "DROP INDEX IF EXISTS idx_nodes_label;"
                                      "DROP INDEX IF EXISTS idx_nodes_name;"
                                      "DROP INDEX IF EXISTS idx_nodes_file;"
                                      "DROP INDEX IF EXISTS idx_edges_source;"
                                      "DROP INDEX IF EXISTS idx_edges_target;"
                                      "DROP INDEX IF EXISTS idx_edges_type;"
                                      "DROP INDEX IF EXISTS idx_edges_target_type;"
                                      "DROP INDEX IF EXISTS idx_edges_source_type;"
                                      "DROP INDEX IF EXISTS idx_edges_url_path;";

/* Make the snapshot's project_summaries carry exactly the current ADR — and
 * nothing stale. ADRs now live in the "<db>.adr.db" sidecar, but a legacy
 * pre-sidecar row can still linger in the graph DB and gets copied into the
 * snapshot by VACUUM INTO; incremental/closure-repair clones keep carrying it.
 * So ALWAYS clear project_summaries first, then insert only when an ADR is
 * present (`adr` is NULL when the sidecar has none). Otherwise a no-ADR export
 * would ship the stale row and a teammate's import would restore a decision
 * record that was deleted. Best-effort: on any failure the artifact simply
 * omits the ADR, as before the sidecar existed. */
static void snapshot_inject_adr(const char *snapshot_path, const cbm_adr_t *adr) {
    sqlite3 *db = NULL;
    if (sqlite3_open_v2(snapshot_path, &db, SQLITE_OPEN_READWRITE, NULL) != SQLITE_OK) {
        sqlite3_close(db);
        return;
    }
    sqlite3_exec(db,
                 "CREATE TABLE IF NOT EXISTS project_summaries ("
                 "  project TEXT PRIMARY KEY, summary TEXT NOT NULL, source_hash TEXT NOT NULL,"
                 "  created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
                 NULL, NULL, NULL);
    /* Drop any stale row (a deleted ADR must not resurrect through the export). */
    sqlite3_exec(db, "DELETE FROM project_summaries;", NULL, NULL, NULL);
    if (adr && adr->project && adr->content) {
        sqlite3_stmt *st = NULL;
        if (sqlite3_prepare_v2(db,
                               "INSERT INTO project_summaries "
                               "(project, summary, source_hash, created_at, updated_at) "
                               "VALUES (?1, ?2, '', ?3, ?4);",
                               -1, &st, NULL) == SQLITE_OK) {
            sqlite3_bind_text(st, 1, adr->project, -1, SQLITE_TRANSIENT);
            sqlite3_bind_text(st, 2, adr->content, -1, SQLITE_TRANSIENT);
            sqlite3_bind_text(st, 3, adr->created_at ? adr->created_at : "", -1, SQLITE_TRANSIENT);
            sqlite3_bind_text(st, 4, adr->updated_at ? adr->updated_at : "", -1, SQLITE_TRANSIENT);
            sqlite3_step(st);
            sqlite3_finalize(st);
        }
    }
    sqlite3_close(db);
}

int cbm_artifact_test_snapshot_c(const char *db_path, const char *tmp_path, bool strip_indexes,
                                 const cbm_adr_t *adr) {
    sqlite3 *raw_db = NULL;
    if (sqlite3_open_v2(db_path, &raw_db, SQLITE_OPEN_READWRITE, NULL) != SQLITE_OK) {
        sqlite3_close(raw_db);
        return 1;
    }
    char vacuum_sql[CBM_SZ_4K];
    snprintf(vacuum_sql, sizeof(vacuum_sql), "VACUUM INTO '%s';", tmp_path);
    int vrc = sqlite3_exec(raw_db, vacuum_sql, NULL, NULL, NULL);
    sqlite3_close(raw_db);
    if (vrc != SQLITE_OK) {
        return 2;
    }
    if (strip_indexes) {
        sqlite3 *tmp_db = NULL;
        if (sqlite3_open_v2(tmp_path, &tmp_db, SQLITE_OPEN_READWRITE, NULL) == SQLITE_OK) {
            sqlite3_exec(tmp_db, DROP_INDEXES_SQL, NULL, NULL, NULL);
            sqlite3_exec(tmp_db, "VACUUM;", NULL, NULL, NULL);
            sqlite3_close(tmp_db);
        }
    }
    snapshot_inject_adr(tmp_path, adr);
    return 0;
}
#endif

/* ── Export ───────────────────────────────────────────────────────── */

/* One export. The artifact_step_* functions fill it in step by step. */
typedef struct {
    const char *db_path;
    const char *repo_path;
    const char *project;
    int quality;
    int level;
    char *db_data;
    size_t db_size;
    char *compressed;
    size_t compressed_size;
    char zst_path[CBM_SZ_4K];
    int nodes;
    int edges;
    char commit[CBM_SZ_64];
    bool reconcile_trusted;
} artifact_export_t;

static int artifact_step_folder(artifact_export_t *run) {
    char art_dir[CBM_SZ_4K];
    int dir_len = snprintf(art_dir, sizeof(art_dir), "%s/%s", run->repo_path, CBM_ARTIFACT_DIR);
    if (dir_len < 0 || (size_t)dir_len >= sizeof(art_dir)) {
        return artifact_export_fail("prepare_artifact_dir", run->repo_path, "path_too_long", 0);
    }
    /* Deliberately the STRICT walk: art_dir is inside the checkout being
     * indexed, where a symlink is a checked-in file owned by whoever cloned.
     * A repository shipping `.codebase-memory -> ~/.ssh` must not redirect
     * this write, so user-owned links are not followed here. */
    errno = 0;
    if (!cbm_mkdir_p(art_dir, ART_DIR_PERMS)) {
        return artifact_export_fail("prepare_artifact_dir", art_dir, "mkdir_or_not_directory",
                                    errno);
    }
    if (!cbm_is_dir(art_dir)) {
        return artifact_export_fail("prepare_artifact_dir", art_dir, "not_directory", 0);
    }
    return 0;
}

static int artifact_step_copy(artifact_export_t *run) {
    /* The ADR is stored beside the index (read-only here; not created), and the
     * copy has to carry it. */
    cbm_adr_t adr = {0};
    bool have_adr = false;
    cbm_store_t *adr_src = cbm_store_open_path_query(run->db_path);
    if (adr_src) {
        have_adr = cbm_store_adr_get(adr_src, run->project, &adr) == CBM_STORE_OK;
        cbm_store_close(adr_src);
    }
    run->db_data = prepare_snapshot_db(run->db_path, &run->db_size,
                                       run->quality == CBM_ARTIFACT_BEST, have_adr ? &adr : NULL);
    cbm_store_adr_free(&adr);
    if (run->db_data && run->db_size > 0) {
        return 0;
    }
    if (cbm_artifact_export_last_error()) {
        return CBM_NOT_FOUND;
    }
    return artifact_export_fail("read_db", run->db_path, "empty_or_unreadable", errno);
}

static int artifact_step_compress(artifact_export_t *run) {
    size_t bound = cbm_zstd_compress_bound(run->db_size);
    run->compressed = malloc(bound);
    if (!run->compressed) {
        return artifact_export_fail("compress", NULL, "alloc_compressed_buffer", 0);
    }
    int64_t clen =
        cbm_zstd_compress(run->db_data, run->db_size, run->compressed, bound, run->level);
    /* Both can be large, so neither is kept longer than needed. */
    free(run->db_data);
    run->db_data = NULL;
    if (clen <= 0) {
        return artifact_export_fail("compress", NULL, "zstd_compress", 0);
    }
    run->compressed_size = (size_t)clen;
    return 0;
}

static int artifact_step_store(artifact_export_t *run) {
    if (!artifact_path(run->zst_path, sizeof(run->zst_path), run->repo_path,
                       CBM_ARTIFACT_FILENAME)) {
        return artifact_export_fail("write_artifact", run->repo_path, "path_too_long", 0);
    }
    cbm_artifact_file_error_t ioerr;
    int rc =
        cbm_rust_artifact_write_file(run->zst_path, run->compressed, run->compressed_size, &ioerr);
    free(run->compressed);
    run->compressed = NULL;
    if (rc != 0) {
        return artifact_export_fail("write_artifact", run->zst_path, ioerr.err, ioerr.err_no);
    }
    return 0;
}

static void artifact_step_count(artifact_export_t *run) {
    cbm_store_t *store = cbm_store_open_path_query(run->db_path);
    if (store) {
        run->nodes = cbm_store_count_nodes(store, run->project);
        run->edges = cbm_store_count_edges(store, run->project);
        cbm_store_close(store);
    }
}

static void artifact_step_basis(artifact_export_t *run) {
    /* The commit stays empty if git does not name one. */
    (void)git_head_hash(run->repo_path, run->commit, sizeof(run->commit));
    run->reconcile_trusted =
        reconcile_basis_trusted(run->repo_path, run->db_path, run->project, run->commit);
    if (!run->reconcile_trusted) {
        cbm_log_info("artifact.reconcile_basis_omitted", "reason", g_basis_blocker);
    }
}

static void artifact_step_report(const artifact_export_t *run) {
    double ratio = (double)run->db_size / (double)run->compressed_size;
    cbm_log_info("artifact.export", "quality", run->quality == CBM_ARTIFACT_BEST ? "best" : "fast",
                 "original_mb", itoa_buf((int)(run->db_size / ART_BYTES_PER_MB)), "compressed_mb",
                 itoa_buf((int)(run->compressed_size / ART_BYTES_PER_MB)), "ratio",
                 itoa_buf((int)(ratio * ART_RATIO_SCALE)));
}

static int artifact_step(void *data, cbm_artifact_step_t step) {
    artifact_export_t *run = data;
    switch (step) {
    case CBM_ARTIFACT_STEP_FOLDER:
        return artifact_step_folder(run);
    case CBM_ARTIFACT_STEP_COPY:
        return artifact_step_copy(run);
    case CBM_ARTIFACT_STEP_COMPRESS:
        return artifact_step_compress(run);
    case CBM_ARTIFACT_STEP_STORE:
        return artifact_step_store(run);
    case CBM_ARTIFACT_STEP_COUNT:
        artifact_step_count(run);
        return 0;
    case CBM_ARTIFACT_STEP_BASIS:
        artifact_step_basis(run);
        return 0;
    case CBM_ARTIFACT_STEP_DESCRIBE:
        return write_metadata(run->repo_path, run->project, run->commit, run->nodes, run->edges,
                              run->db_size, run->compressed_size, run->level,
                              run->reconcile_trusted);
    case CBM_ARTIFACT_STEP_DISCARD:
        cbm_unlink(run->zst_path);
        return 0;
    case CBM_ARTIFACT_STEP_ATTRIBUTES:
        ensure_gitattributes(run->repo_path);
        return 0;
    case CBM_ARTIFACT_STEP_REPORT:
        artifact_step_report(run);
        return 0;
    case CBM_ARTIFACT_STEP_RELEASE:
        free(run->db_data);
        free(run->compressed);
        return 0;
    }
    return CBM_NOT_FOUND;
}

/* Matches Shared in artifact_mark.rs. */
typedef struct {
    const char *database;
    const char *graph;
    const char *description;
    const char *record[3];
} cbm_shared_t;
bool cbm_rust_shared_matches(const cbm_shared_t *shared);
char *cbm_rust_shared_local(const cbm_shared_t *shared);
void cbm_rust_shared_write(const cbm_shared_t *shared, char *local, bool done);

typedef struct {
    cbm_shared_t paths;
    cbm_adr_t adr;
    char graph[CBM_SZ_4K];
    char description[CBM_SZ_4K];
} artifact_shared_t;

/* False if the index cannot be read. Call shared_close in every case. */
static bool shared_open(artifact_shared_t *shared, const char *db_path, const char *repo_path,
                        const char *project_name) {
    memset(shared, 0, sizeof(*shared));
    if (!db_path || !repo_path || !project_name ||
        !artifact_path(shared->graph, sizeof(shared->graph), repo_path, CBM_ARTIFACT_FILENAME) ||
        !artifact_path(shared->description, sizeof(shared->description), repo_path,
                       CBM_ARTIFACT_META)) {
        return false;
    }
    cbm_store_t *store = cbm_store_open_path_query(db_path);
    if (!store) {
        return false;
    }
    int found = cbm_store_adr_get(store, project_name, &shared->adr);
    cbm_store_close(store);
    shared->paths = (cbm_shared_t){
        .database = db_path, .graph = shared->graph, .description = shared->description};
    if (found == CBM_STORE_OK) {
        shared->paths.record[0] = shared->adr.content;
        shared->paths.record[1] = shared->adr.created_at;
        shared->paths.record[2] = shared->adr.updated_at;
    }
    return found == CBM_STORE_OK || found == CBM_STORE_NOT_FOUND;
}

static void shared_close(artifact_shared_t *shared) {
    cbm_store_adr_free(&shared->adr);
}

int cbm_artifact_export(const char *db_path, const char *repo_path, const char *project_name,
                        int quality) {
    clear_export_error();

    if (!db_path || !repo_path || !project_name) {
        return artifact_export_fail("validate_args", NULL, "missing_argument", 0);
    }
    artifact_export_t run = {
        .db_path = db_path,
        .repo_path = repo_path,
        .project = project_name,
        .quality = quality,
        .level = quality == CBM_ARTIFACT_BEST ? ART_ZSTD_BEST : ART_ZSTD_FAST,
    };
    /* The state from before the copy: a later change is not in the files. */
    artifact_shared_t shared;
    char *local = shared_open(&shared, db_path, repo_path, project_name)
                      ? cbm_rust_shared_local(&shared.paths)
                      : NULL;
    int rc = cbm_rust_artifact_export(&run, artifact_step);
    cbm_rust_shared_write(&shared.paths, local, rc == 0);
    shared_close(&shared);
    return rc;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The order that src/pipeline/artifact_export.rs replaces, for comparison. */
int cbm_artifact_test_export_c(void *data, cbm_artifact_step_fn step) {
    static const cbm_artifact_step_t first[] = {CBM_ARTIFACT_STEP_FOLDER, CBM_ARTIFACT_STEP_COPY,
                                                CBM_ARTIFACT_STEP_COMPRESS,
                                                CBM_ARTIFACT_STEP_STORE};
    int rc = 0;
    for (size_t i = 0; rc == 0 && i < sizeof(first) / sizeof(first[0]); i++) {
        rc = step(data, first[i]);
    }
    if (rc == 0) {
        (void)step(data, CBM_ARTIFACT_STEP_COUNT);
        (void)step(data, CBM_ARTIFACT_STEP_BASIS);
        rc = step(data, CBM_ARTIFACT_STEP_DESCRIBE);
        if (rc != 0) {
            (void)step(data, CBM_ARTIFACT_STEP_DISCARD);
        } else {
            (void)step(data, CBM_ARTIFACT_STEP_ATTRIBUTES);
            (void)step(data, CBM_ARTIFACT_STEP_REPORT);
        }
    }
    (void)step(data, CBM_ARTIFACT_STEP_RELEASE);
    return rc;
}
#endif

/* ── Import ──────────────────────────────────────────────────────── */

/* Restore the imported ADR (carried in the graph DB's project_summaries) into
 * the per-project sidecar so it arrives with the shared artifact — even for a
 * teammate who already indexed the project (a marked sidecar with no ADR),
 * which the marker-gated migrate-once would skip. INSERT OR IGNORE means a
 * local ADR is never overwritten. Best-effort: the graph DB is already
 * installed when this runs, so a failed restore never fails the import, but it
 * is logged with the store's reason so a team ADR that did not arrive is
 * diagnosable instead of silently missing. */
static void artifact_import_restore_adr(const char *cache_db_path) {
    /* This only reads the index. A normal open would put it into WAL mode. */
    cbm_store_t *restore = cbm_store_open_path_query(cache_db_path);
    if (!restore) {
        cbm_log_warn("artifact.import", "err", "adr_restore", "detail", "reopen_imported_db",
                     "path", cache_db_path);
        return;
    }
    if (cbm_store_adr_restore_from_graph_if_absent(restore) != CBM_STORE_OK) {
        cbm_log_warn("artifact.import", "err", "adr_restore", "detail", cbm_store_error(restore),
                     "path", cache_db_path);
    }
    cbm_store_close(restore);
}

/* One import. The import_step_* functions fill it in step by step. */
typedef struct {
    const char *repo_path;
    const char *cache_db_path;
    const char *project;  /* its name here, or NULL to keep the exported one */
    size_t original_size; /* as the description names it */
    char *data;
    size_t size;
    char tmp_path[CBM_SZ_4K];
} artifact_import_t;

static int import_step_describe(artifact_import_t *run) {
    cbm_artifact_metadata_t meta = {.schema_version = CBM_NOT_FOUND};
    (void)read_metadata(run->repo_path, &meta, NULL);
    int version = meta.schema_version;
    if (version < 0 || version > CBM_ARTIFACT_SCHEMA_VERSION) {
        cbm_log_info("artifact.import", "skip", "schema_version_mismatch", "artifact_ver",
                     itoa_buf(version), "current_ver", itoa_buf(CBM_ARTIFACT_SCHEMA_VERSION));
        return CBM_NOT_FOUND;
    }
    run->original_size = (size_t)meta.original_size;
    if (run->original_size == 0) {
        cbm_log_error("artifact.import", "err", "missing_original_size");
        return CBM_NOT_FOUND;
    }
    return 0;
}

static int import_step_load(artifact_import_t *run) {
    char zst_path[CBM_SZ_4K];
    artifact_path(zst_path, sizeof(zst_path), run->repo_path, CBM_ARTIFACT_FILENAME);
    size_t clen = 0;
    char *compressed = read_file_alloc(zst_path, &clen);
    if (!compressed) {
        cbm_log_error("artifact.import", "err", "read_artifact");
        return CBM_NOT_FOUND;
    }

    /* Size the destination from the zstd frame's own content-size header, not
     * from the separately-stored (attacker-controllable) original_size field.
     * The allocation and the decoder capacity are then the SAME size_t value,
     * so a crafted size can never make the capacity exceed the real buffer
     * (the int-truncation that used to do exactly that is gone with the size_t
     * signature). Require the metadata field to agree, and cap the total. */
    run->size = cbm_zstd_frame_content_size(compressed, clen);
    if (run->size == 0 || run->size > ART_MAX_DECOMPRESSED_BYTES ||
        run->size != run->original_size) {
        free(compressed);
        cbm_log_error("artifact.import", "err", "bad_decompressed_size");
        return CBM_NOT_FOUND;
    }
    run->data = malloc(run->size);
    if (!run->data) {
        free(compressed);
        return CBM_NOT_FOUND;
    }
    int64_t dlen = cbm_zstd_decompress(compressed, clen, run->data, run->size);
    free(compressed);
    if (dlen <= 0 || (size_t)dlen != run->size) {
        cbm_log_error("artifact.import", "err", "zstd_decompress");
        return CBM_NOT_FOUND;
    }
    return 0;
}

static int import_step_store(artifact_import_t *run) {
    char cache_dir[CBM_SZ_1K];
    snprintf(cache_dir, sizeof(cache_dir), "%s", run->cache_db_path);
    char *last_slash = strrchr(cache_dir, '/');
    if (last_slash) {
        *last_slash = '\0';
        cbm_mkdir_p_ex(cache_dir, ART_DIR_PERMS, CBM_MKDIR_FOLLOW_OWNED);
    }

    /* An import that was killed can leave the log of its temporary file.
     * SQLite would apply it to the new file, which has the same name. */
    if (cbm_remove_db_sidecars(run->tmp_path) != 0) {
        cbm_log_error("artifact.import", "err", "remove_old_log", "path", run->tmp_path);
        return CBM_NOT_FOUND;
    }

    cbm_artifact_file_error_t ioerr;
    int rc = cbm_rust_artifact_write_file(run->tmp_path, run->data, run->size, &ioerr);
    free(run->data); /* large, so not kept while the file is checked */
    run->data = NULL;
    if (rc == 0) {
        return 0;
    }
    if (ioerr.err_no != 0) {
        cbm_log_error("artifact.import", "err", "write_temp_db", "detail", ioerr.err, "errno",
                      itoa_buf(ioerr.err_no), "path", run->tmp_path);
    } else {
        cbm_log_error("artifact.import", "err", "write_temp_db", "detail", ioerr.err, "path",
                      run->tmp_path);
    }
    return CBM_NOT_FOUND;
}

static int import_step_verify(const artifact_import_t *run) {
    /* An export has few indexes. Opening the store makes the others, so the
     * rows are renamed first. */
    int renamed =
        run->project ? cbm_rust_artifact_rename(run->tmp_path, run->project, run->repo_path) : 0;
    if (renamed == 2) {
        cbm_log_warn("artifact.import", "skip", "project_name_clash", "project", run->project,
                     "detail",
                     "the program, a path or a builtin uses the exported or the local name");
        return CBM_NOT_FOUND;
    }
    if (renamed == 3) {
        cbm_log_warn("artifact.import", "skip", "invalid_project_name", "project", run->project);
        return CBM_NOT_FOUND;
    }
    if (renamed < 0) {
        cbm_log_error("artifact.import", "err", "rename_project", "project", run->project);
        return CBM_NOT_FOUND;
    }
    /* cbm_store_open_path creates missing indexes and the search table. */
    cbm_store_t *store = cbm_store_open_path(run->tmp_path);
    if (!store) {
        cbm_log_error("artifact.import", "err", "open_imported_db");
        return CBM_NOT_FOUND;
    }
    /* The shallow check reads only the projects table, so a file with damaged
     * pages was installed (#895). */
    int rc = cbm_store_check_integrity_deep(store) ? 0 : CBM_NOT_FOUND;
    if (rc != 0) {
        cbm_log_error("artifact.import", "err", "integrity_check_failed");
    } else if (renamed) {
        /* The search table keeps words of the names, but not its text. */
        rc = cbm_store_fts_rebuild(store, NULL, 0);
        if (rc != 0) {
            cbm_log_error("artifact.import", "err", "fill_search_table");
        }
    }
    /* Only the main file is installed. It must hold everything that is still
     * in the log, and be on disk. */
    if (rc == 0 && cbm_store_seal_for_atomic_publish(store) != 0) {
        cbm_log_error("artifact.import", "err", "seal_imported_db", "detail",
                      cbm_store_error(store));
        rc = CBM_NOT_FOUND;
    }
    cbm_store_close(store);
    return rc == 0 ? 0 : CBM_NOT_FOUND;
}

static int import_step_install(const artifact_import_t *run) {
    if (cbm_rename_replace(run->tmp_path, run->cache_db_path) != 0) {
        cbm_log_error("artifact.import", "err", "rename_to_cache");
        return CBM_NOT_FOUND;
    }
    return 0;
}

static int artifact_import_step(void *data, cbm_artifact_import_step_t step) {
    artifact_import_t *run = data;
    switch (step) {
    case CBM_IMPORT_STEP_DESCRIBE:
        return import_step_describe(run);
    case CBM_IMPORT_STEP_LOAD:
        return import_step_load(run);
    case CBM_IMPORT_STEP_STORE:
        return import_step_store(run);
    case CBM_IMPORT_STEP_VERIFY:
        return import_step_verify(run);
    case CBM_IMPORT_STEP_CLEAR_OLD:
        cbm_remove_db_sidecars(run->cache_db_path); /* (#897) */
        return 0;
    case CBM_IMPORT_STEP_INSTALL:
        return import_step_install(run);
    case CBM_IMPORT_STEP_DISCARD:
        cbm_unlink(run->tmp_path);
        (void)cbm_remove_db_sidecars(run->tmp_path);
        return 0;
    case CBM_IMPORT_STEP_TIDY:
        cbm_remove_db_sidecars(run->tmp_path);
        return 0;
    case CBM_IMPORT_STEP_DECISION:
        artifact_import_restore_adr(run->cache_db_path);
        return 0;
    case CBM_IMPORT_STEP_REPORT:
        cbm_log_info("artifact.import", "db", run->cache_db_path, "size_mb",
                     itoa_buf((int)(run->size / ART_BYTES_PER_MB)));
        return 0;
    case CBM_IMPORT_STEP_RELEASE:
        free(run->data);
        return 0;
    }
    return CBM_NOT_FOUND;
}

int cbm_artifact_import(const char *repo_path, const char *cache_db_path, const char *project) {
    if (!repo_path || !cache_db_path) {
        return CBM_NOT_FOUND;
    }
    artifact_import_t run = {
        .repo_path = repo_path, .cache_db_path = cache_db_path, .project = project};
    snprintf(run.tmp_path, sizeof(run.tmp_path), "%s.import_tmp", cache_db_path);
    return cbm_rust_artifact_import(&run, artifact_import_step);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The order that src/pipeline/artifact_import.rs replaces, for comparison. */
int cbm_artifact_test_import_c(void *data, cbm_artifact_import_step_fn step) {
    int rc = step(data, CBM_IMPORT_STEP_DESCRIBE);
    if (rc == 0) {
        rc = step(data, CBM_IMPORT_STEP_LOAD);
    }
    if (rc == 0) {
        rc = step(data, CBM_IMPORT_STEP_STORE);
    }
    if (rc != 0) {
        (void)step(data, CBM_IMPORT_STEP_RELEASE);
        return rc;
    }
    rc = step(data, CBM_IMPORT_STEP_VERIFY);
    if (rc == 0) {
        (void)step(data, CBM_IMPORT_STEP_CLEAR_OLD);
        rc = step(data, CBM_IMPORT_STEP_INSTALL);
    }
    if (rc != 0) {
        (void)step(data, CBM_IMPORT_STEP_DISCARD);
    } else {
        (void)step(data, CBM_IMPORT_STEP_TIDY);
        (void)step(data, CBM_IMPORT_STEP_DECISION);
        (void)step(data, CBM_IMPORT_STEP_REPORT);
    }
    (void)step(data, CBM_IMPORT_STEP_RELEASE);
    return rc;
}
#endif

/* ── Existence check ─────────────────────────────────────────────── */

bool cbm_artifact_describes(const char *db_path, const char *repo_path, const char *project_name) {
    artifact_shared_t shared = {0}; /* shared_open may not run */
    bool fits = read_metadata_version(repo_path) == CBM_ARTIFACT_SCHEMA_VERSION &&
                shared_open(&shared, db_path, repo_path, project_name) &&
                cbm_rust_shared_matches(&shared.paths);
    shared_close(&shared);
    return fits;
}

void cbm_artifact_mark_imported(const char *repo_path, const char *db_path,
                                const char *project_name) {
    artifact_shared_t shared;
    if (shared_open(&shared, db_path, repo_path, project_name)) {
        cbm_rust_shared_write(&shared.paths, cbm_rust_shared_local(&shared.paths), true);
    }
    shared_close(&shared);
}

bool cbm_artifact_exists(const char *repo_path) {
    if (!repo_path) {
        return false;
    }

    char zst_path[CBM_SZ_4K];
    artifact_path(zst_path, sizeof(zst_path), repo_path, CBM_ARTIFACT_FILENAME);

    /* Present and non-empty. cbm_fopen, not stat(): the ANSI CRT stat misses a
     * repo path outside the active Windows code page (#1171). */
    FILE *fp = cbm_fopen(zst_path, "rb");
    if (!fp) {
        return false;
    }
    int first = fgetc(fp);
    (void)fclose(fp);
    if (first == EOF) {
        return false;
    }

    /* Check schema version is compatible */
    int version = read_metadata_version(repo_path);
    return version >= 0 && version <= CBM_ARTIFACT_SCHEMA_VERSION;
}

/* ── Commit hash extraction ──────────────────────────────────────── */

char *cbm_artifact_commit(const char *repo_path) {
    if (!repo_path) {
        return NULL;
    }

    cbm_artifact_metadata_t meta;
    char *commit = NULL;
    (void)read_metadata(repo_path, &meta, &commit);
    return commit;
}

/* ── Bootstrap reconciliation ─────────────────────────────────────── */

/* One reuse of an imported index's rows. artifact_reuse.rs chooses the rows. */
typedef struct {
    const char *repo_path;
    const char *cache_db_path;
    const char *project;
    cbm_store_t *store;
    cbm_file_hash_t *rows;
    int row_count;
} artifact_reuse_t;

static int artifact_reuse_rows(void *data, const cbm_file_hash_t **rows, int *count) {
    artifact_reuse_t *run = data;
    run->store = cbm_store_open_path(run->cache_db_path);
    if (!run->store || cbm_store_get_file_hashes(run->store, run->project, &run->rows,
                                                 &run->row_count) != CBM_STORE_OK) {
        return 1;
    }
    *rows = run->rows;
    *count = run->row_count;
    return 0;
}

/* art_stat_mtime_ns, NOT cbm_path_info_utf8 (which db_hashes_match_disk
 * uses): the two disagree on Windows and each side must match ITS OWN
 * consumer. A restamped row exists to be read by the incremental
 * classifier (pipeline_incremental.c classify_files) and by
 * check_index_coverage (mcp_project_tools.c coverage_path_freshness) — both stat()
 * the file and encode whole seconds on Windows. Stamping a 100-ns
 * FILETIME value here would make every restamped row read as changed
 * there and reconcile would buy nothing. Do not unify these two call
 * sites without changing those consumers first. */
static int artifact_reuse_disk(void *data, const char *rel_path, int64_t *mtime_ns, int64_t *size) {
    char abs[CBM_SZ_4K];
    int n = snprintf(abs, sizeof(abs), "%s/%s", ((artifact_reuse_t *)data)->repo_path, rel_path);
    struct stat st;
    if (n < 0 || n >= (int)sizeof(abs) || reconcile_stat_no_symlink(abs, &st) != 0) {
        return 1;
    }
    *mtime_ns = art_stat_mtime_ns(&st);
    *size = (int64_t)st.st_size;
    return 0;
}

static int artifact_reuse_save(void *data, const cbm_file_hash_t *rows, int count) {
    return cbm_store_upsert_file_hash_batch(((artifact_reuse_t *)data)->store, rows, count) ==
                   CBM_STORE_OK
               ? 0
               : 1;
}

/* Ask git what differs from `commit`. The caller frees the three texts, also
 * after a failure. */
static bool artifact_reuse_lists(const char *repo_path, const char *commit, char *text[3],
                                 size_t len[3]) {
    /* diff: content changed between the artifact commit and the working tree.
     * ls-files --others: untracked files (git cannot vouch for them).
     * ls-tree: the paths tracked AT the artifact commit — the eligibility set.
     *
     * NUL-delimited (-z) output is parsed directly; line-oriented parsing
     * cannot handle paths containing newlines or quotes. The tracked set
     * exists because git diff/ls-files are blind to files git IGNORES: a
     * gitignored-yet-indexed file (a .cbmignore negation un-skipping a
     * generated dir, #500) would otherwise be restamped as "unchanged" while
     * its content is not under git's control at all. */
    char changed[CBM_SZ_256];
    char tracked[CBM_SZ_256];
    int cn = snprintf(changed, sizeof(changed), "diff -z --name-only --no-renames %s --", commit);
    int tn = snprintf(tracked, sizeof(tracked), "ls-tree -r -z --name-only %s --", commit);
    if (cn < 0 || (size_t)cn >= sizeof(changed) || tn < 0 || (size_t)tn >= sizeof(tracked)) {
        return false;
    }
    const char *const args[] = {changed, "ls-files -z --others --exclude-standard --", tracked};
    for (int i = 0; i < 3; i++) {
        if (git_capture_full(repo_path, args[i], &text[i], &len[i]) != 0) {
            return false;
        }
    }
    return true;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/artifact_reuse.rs replaces, for comparison. */
static int g_reconcile_sentinel;

static bool reconcile_add_nul_entries(CBMHashTable *ht, const char *buf, size_t len) {
    if (!ht) {
        return false;
    }
    if (!buf || len == 0) {
        return true;
    }
    size_t i = 0;
    while (i < len) {
        const char *entry = buf + i;
        size_t j = i;
        while (j < len && buf[j] != '\0') {
            j++;
        }
        if (j > i) {
            cbm_ht_set(ht, entry, &g_reconcile_sentinel);
            if (!cbm_ht_has(ht, entry)) {
                return false;
            }
        }
        i = (j < len) ? j + 1 : len;
    }
    return true;
}

int cbm_artifact_test_reuse_c(void *data, const cbm_artifact_reuse_ops_t *ops,
                              const cbm_artifact_lists_t *lists, const char *project,
                              cbm_artifact_reuse_counts_t *counts) {
    const cbm_artifact_list_t *all[] = {&lists->changed, &lists->untracked, &lists->tracked};
    for (int i = 0; i < 3; i++) {
        if (all[i]->len > 0 && all[i]->text[all[i]->len - 1] != '\0') {
            return 1;
        }
    }
    CBMHashTable *changed = cbm_ht_create(CBM_SZ_64);
    CBMHashTable *tracked = cbm_ht_create(CBM_SZ_64);
    cbm_file_hash_t *batch = NULL;
    const cbm_file_hash_t *stored = NULL;
    int stored_count = 0;
    int batch_n = 0;
    int skipped = 0;
    int rc = 1;
    if (!changed || !tracked ||
        !reconcile_add_nul_entries(changed, lists->changed.text, lists->changed.len) ||
        !reconcile_add_nul_entries(changed, lists->untracked.text, lists->untracked.len) ||
        !reconcile_add_nul_entries(tracked, lists->tracked.text, lists->tracked.len)) {
        goto done;
    }
    rc = 2;
    if (ops->rows(data, &stored, &stored_count) != 0) {
        goto done;
    }
    batch = calloc((size_t)stored_count + 1, sizeof(*batch));
    if (!batch) {
        goto done;
    }
    for (int i = 0; i < stored_count; i++) {
        if (reconcile_is_synthetic_row(stored[i].rel_path)) {
            continue;
        }
        if (!cbm_ht_get(tracked, stored[i].rel_path) || cbm_ht_get(changed, stored[i].rel_path)) {
            continue;
        }
        cbm_file_hash_t *row = &batch[batch_n];
        if (ops->disk(data, stored[i].rel_path, &row->mtime_ns, &row->size) != 0) {
            skipped++;
            continue;
        }
        row->project = project;
        row->rel_path = stored[i].rel_path;
        row->sha256 = stored[i].sha256;
        batch_n++;
    }
    if (batch_n == 0 || ops->save(data, batch, batch_n) == 0) {
        rc = 0;
        counts->restamped = batch_n;
        counts->changed = (int)cbm_ht_count(changed);
        counts->skipped = skipped;
    }
done:
    free(batch);
    cbm_ht_free(changed);
    cbm_ht_free(tracked);
    return rc;
}
#endif

/* See artifact.h for the contract and the trust trade-off this implements.
 *
 * Windows/autocrlf note: on-disk bytes may differ from the exporter's while git
 * reports "unchanged"; line numbers and parse results are equivalent, so
 * re-stamping by git's diff is correct. */
int cbm_artifact_reconcile_hashes(const char *repo_path, const char *cache_db_path,
                                  const char *project_name) {
    if (!repo_path || !cache_db_path || !project_name) {
        return CBM_NOT_FOUND;
    }

    /* 1. The producer-written clean-basis marker must be present. This alone is
     *    NOT trust (see artifact.h) — it only opens the door to the git checks
     *    below, each of which is evaluated against the LOCAL repository. */
    cbm_artifact_metadata_t meta;
    if (!read_metadata(repo_path, &meta, NULL) || !meta.reconcile_trusted) {
        return CBM_NOT_FOUND;
    }
    char *commit = cbm_artifact_commit(repo_path);
    if (!commit || !cbm_rust_artifact_is_object_id(commit)) {
        /* Hard gate: repo-controlled metadata never reaches a git command
         * unless it is pure hex. */
        free(commit);
        return CBM_NOT_FOUND;
    }

    /* 2. That commit must exist locally as a commit (shallow-clone guard). */
    if (!git_commit_exists(repo_path, commit)) {
        free(commit);
        return CBM_NOT_FOUND;
    }

    /* 3. Ask git, and stamp the rows of unchanged files. */
    static const cbm_artifact_reuse_ops_t ops = {
        .rows = artifact_reuse_rows,
        .disk = artifact_reuse_disk,
        .save = artifact_reuse_save,
    };
    artifact_reuse_t run = {
        .repo_path = repo_path, .cache_db_path = cache_db_path, .project = project_name};
    cbm_artifact_reuse_counts_t counts = {0};
    char *text[3] = {NULL, NULL, NULL};
    size_t len[3] = {0, 0, 0};
    int rc = 1;
    if (artifact_reuse_lists(repo_path, commit, text, len)) {
        cbm_artifact_lists_t lists = {{text[0], len[0]}, {text[1], len[1]}, {text[2], len[2]}};
        rc = cbm_rust_artifact_reuse(&run, &ops, &lists, project_name, &counts);
    }
    free(commit);
    for (int i = 0; i < 3; i++) {
        free(text[i]);
    }
    cbm_store_free_file_hashes(run.rows, run.row_count);
    if (run.store) {
        /* Opening the store put the index into WAL mode. In that mode the next
         * update cannot replace it while another program reads it. */
        if (cbm_store_seal_for_atomic_publish(run.store) != 0) {
            cbm_log_warn("artifact.reconcile", "err", "leave_wal_mode", "detail",
                         cbm_store_error(run.store));
        }
        cbm_store_close(run.store);
    }
    if (rc != 0) {
        cbm_log_info("artifact.reconcile_skipped", "reason",
                     rc == 1 ? "git_sets_unavailable" : "store_unavailable");
        return CBM_NOT_FOUND;
    }
    cbm_log_info("artifact.reconcile", "restamped", itoa_buf(counts.restamped), "changed",
                 itoa_buf(counts.changed), "skipped", itoa_buf(counts.skipped));
    return counts.restamped;
}
