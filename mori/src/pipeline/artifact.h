/*
 * artifact.h — Persistent artifact export/import for team sharing.
 *
 * Exports the SQLite knowledge graph as a zstd-compressed artifact
 * to .codebase-memory/graph.db.zst in the repository. Teammates
 * can import the artifact to bootstrap their local index instead
 * of running a full pipeline from scratch.
 */
#ifndef CBM_ARTIFACT_H
#define CBM_ARTIFACT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "store/store.h"

/* Schema version — increment when DB schema changes (new tables/indexes).
 * Import refuses artifacts with schema_version > current.
 * v2: edges uniqueness widened to (source_id, target_id, type,
 *     local_name_gen) so sibling named imports coexist (#768) — old
 *     binaries cannot upsert against the widened constraint. */
#define CBM_ARTIFACT_SCHEMA_VERSION 2

#define CBM_ARTIFACT_FILENAME "graph.db.zst"
#define CBM_ARTIFACT_META "artifact.json"
#define CBM_ARTIFACT_DIR ".codebase-memory"

/* Export quality levels */
enum {
    CBM_ARTIFACT_FAST = 0, /* zstd -3, no index stripping (watcher path) */
    CBM_ARTIFACT_BEST = 1, /* zstd -9 + drop indexes + VACUUM INTO (explicit index) */
};

/* Export DB to .codebase-memory/graph.db.zst artifact.
 * quality: CBM_ARTIFACT_FAST or CBM_ARTIFACT_BEST.
 * Creates .codebase-memory/ dir, .gitattributes, and artifact.json.
 * Returns 0 on success, -1 on error. */
int cbm_artifact_export(const char *db_path, const char *repo_path, const char *project_name,
                        int quality);

/* Get details for the most recent export failure on this thread.
 * Returns NULL if no export error is recorded. */
const char *cbm_artifact_export_last_error(void);

/* Why the most recent cbm_artifact_export on THIS thread did NOT write the
 * optional "reconcile_basis" marker, or NULL when it did write one. The string
 * names the failing precondition (head_unresolved / head_not_hex_oid /
 * tree_not_clean / db_hashes_differ_from_disk) and, for the last of those, the
 * offending row with both stamps.
 *
 * Must be read from the thread that called export and BEFORE anything else
 * exports on it. It cannot be reconstructed by re-running export: export's own
 * ensure_gitattributes leaves an untracked .gitattributes behind, so a second
 * evaluation always answers tree_not_clean regardless of the real cause. */
const char *cbm_artifact_reconcile_basis_last_blocker(void);

/* Import artifact from .codebase-memory/graph.db.zst to cache_db_path.
 * Decompresses, runs integrity check, recreates indexes.
 * The index gets the name `project`. NULL keeps the name it was exported with.
 * Returns 0 on success, -1 on error or if the index cannot have that name. */
int cbm_artifact_import(const char *repo_path, const char *cache_db_path, const char *project);

/* src/pipeline/artifact_rename.rs: give the index in file `database` another
 * project name and root. Returns 0 if it has that name already, 1 if it was
 * renamed and its search table must be filled again, 2 if the program below
 * `root`, a path or a builtin uses the old or the new name, one of them is too
 * long, or the old one is left somewhere, 3 if one of them is not a valid
 * project name, and -1 on error. */
int cbm_rust_artifact_rename(const char *database, const char *project, const char *root);

/* Check if a compatible artifact exists in repo_path/.codebase-memory/.
 * Returns true only if both graph.db.zst and artifact.json exist
 * and schema_version is compatible. */
bool cbm_artifact_exists(const char *repo_path);

/* A local note that the shared files describe the index, see artifact_mark.rs.
 * It fits if the index, its decision record and both files are as they were
 * when it was written, and the description has the format of this version. */
bool cbm_artifact_describes(const char *db_path, const char *repo_path, const char *project_name);

/* The index was just imported from the shared files. */
void cbm_artifact_mark_imported(const char *repo_path, const char *db_path,
                                const char *project_name);

/* A run replaced the index file, and the shared files still describe it. */
void cbm_rust_shared_index_moved(const char *db_path);

/* Get the git commit hash from artifact metadata. Caller must free().
 * Returns NULL if artifact doesn't exist or has no commit field. */
char *cbm_artifact_commit(const char *repo_path);

/* Whether repo_path is safe to interpolate into a double-quoted `git -C "…"` shell
 * command (as artifact.c does via cbm_popen). Rejects quote / backslash / shell
 * substitution metacharacters (cbm_validate_shell_arg); on Windows also rejects the
 * cmd.exe expansion metacharacters % ! ^. Spaces ARE allowed — double quotes handle
 * them on both POSIX sh and cmd.exe (single quotes, which cmd.exe does not honor,
 * were the pre-existing bug). Exposed so the shell-safety contract is unit-tested. */
bool cbm_artifact_repo_path_is_shell_safe(const char *repo_path);

/* After importing a teammate's artifact, re-stamp the file_hashes rows whose
 * content git proves unchanged between the artifact's commit and the local
 * working tree, using local stat() values. Without this every imported row
 * carries the EXPORTER's mtime, so the first incremental run re-parses
 * ~every file and the artifact saves almost nothing (see #885).
 *
 * TRUST TRADE-OFF — read before widening this.
 *   Today an imported artifact is already trusted for graph CONTENT; nothing
 *   verifies that the nodes/edges inside it describe the code they claim to.
 *   What limits the damage is an accident of mechanics, not a check: the
 *   foreign mtimes force a full re-parse, so a poisoned artifact is
 *   auto-scrubbed the first time anyone indexes — the exposure is TRANSIENT
 *   and SELF-HEALING, and it ends at a clone time the attacker cannot predict.
 *
 *   Reconciliation deliberately removes that scrub for rows it restamps. The
 *   exposure becomes DURABLE: poisoned nodes survive until the file's content
 *   changes. And the gate that decides it is a string the artifact PRODUCER
 *   wrote ("reconcile_basis"), so it is only as trustworthy as whoever could
 *   write the artifact — the same party who could poison the graph.
 *
 *   What keeps that acceptable is that the marker alone is never sufficient.
 *   Every restamped row must ALSO be independently confirmed by the local git:
 *   tracked at a commit that exists in THIS clone, and reported unchanged
 *   against the local working tree. A row git cannot vouch for stays foreign
 *   and is re-parsed. So the marker can only ever suppress re-parsing of files
 *   whose bytes the local repository itself certifies.
 *
 *   Anyone extending this must preserve the polarity: on ANY doubt, skip the
 *   row (leave it foreign -> re-parse). A dropped entry must never be able to
 *   read as "unchanged".
 *
 * Returns the number of rows re-stamped, or -1 when reconciliation was skipped
 * (NULL args / no git / untrusted metadata / unknown or non-hex commit /
 * shallow clone / allocation failure / any parse uncertainty).
 * Best-effort: never fails the import. */
int cbm_artifact_reconcile_hashes(const char *repo_path, const char *cache_db_path,
                                  const char *project_name);

/* The steps of an export. src/pipeline/artifact_export.rs orders them. Keep the
 * values aligned with Step there. */
typedef enum {
    CBM_ARTIFACT_STEP_FOLDER = 0,
    CBM_ARTIFACT_STEP_COPY = 1,
    CBM_ARTIFACT_STEP_COMPRESS = 2,
    CBM_ARTIFACT_STEP_STORE = 3,
    CBM_ARTIFACT_STEP_COUNT = 4,
    CBM_ARTIFACT_STEP_BASIS = 5,
    CBM_ARTIFACT_STEP_DESCRIBE = 6,
    CBM_ARTIFACT_STEP_DISCARD = 7,
    CBM_ARTIFACT_STEP_ATTRIBUTES = 8,
    CBM_ARTIFACT_STEP_REPORT = 9,
    CBM_ARTIFACT_STEP_RELEASE = 10,
} cbm_artifact_step_t;
typedef int (*cbm_artifact_step_fn)(void *data, cbm_artifact_step_t step);
int cbm_rust_artifact_export(void *data, cbm_artifact_step_fn step);

/* The steps of an import. src/pipeline/artifact_import.rs orders them. Keep the
 * values aligned with Step there. */
typedef enum {
    CBM_IMPORT_STEP_DESCRIBE = 0,
    CBM_IMPORT_STEP_LOAD = 1,
    CBM_IMPORT_STEP_STORE = 2,
    CBM_IMPORT_STEP_VERIFY = 3,
    CBM_IMPORT_STEP_CLEAR_OLD = 4,
    CBM_IMPORT_STEP_INSTALL = 5,
    CBM_IMPORT_STEP_DISCARD = 6,
    CBM_IMPORT_STEP_TIDY = 7,
    CBM_IMPORT_STEP_DECISION = 8,
    CBM_IMPORT_STEP_REPORT = 9,
    CBM_IMPORT_STEP_RELEASE = 10,
} cbm_artifact_import_step_t;
typedef int (*cbm_artifact_import_step_fn)(void *data, cbm_artifact_import_step_t step);
int cbm_rust_artifact_import(void *data, cbm_artifact_import_step_fn step);

/* What the check for a clean basis asks. src/pipeline/artifact_basis.rs decides. */
typedef struct {
    bool (*tree_clean)(void *data);
    /* 0, 1 if the index cannot be opened, or 2 if its rows cannot be read. */
    int (*rows)(void *data, const cbm_file_hash_t **rows, int *count);
    /* 0, 1 if the path is too long, or 2 if it is no readable regular file. */
    int (*disk)(void *data, const char *rel_path, int64_t *mtime_ns, int64_t *size);
} cbm_artifact_basis_ops_t;
/* `commit` is empty if HEAD is unknown. `reason` receives why the index does not
 * match, or an empty text. */
bool cbm_rust_artifact_basis(void *data, const cbm_artifact_basis_ops_t *ops, const char *commit,
                             const char *project, char *reason, size_t capacity);
bool cbm_rust_artifact_is_object_id(const char *id);

/* Three answers of git, each with a NUL after every path. */
typedef struct {
    const char *text;
    size_t len;
} cbm_artifact_list_t;
typedef struct {
    cbm_artifact_list_t changed;
    cbm_artifact_list_t untracked;
    cbm_artifact_list_t tracked;
} cbm_artifact_lists_t;
typedef struct {
    /* 0, or 1 if the index cannot be read. */
    int (*rows)(void *data, const cbm_file_hash_t **rows, int *count);
    /* 0, or 1 if the file cannot be used. */
    int (*disk)(void *data, const char *rel_path, int64_t *mtime_ns, int64_t *size);
    int (*save)(void *data, const cbm_file_hash_t *rows, int count);
} cbm_artifact_reuse_ops_t;
typedef struct {
    int restamped;
    int changed;
    int skipped; /* unchanged for git, but no usable file here */
} cbm_artifact_reuse_counts_t;
/* src/pipeline/artifact_reuse.rs. 0, 1 if a list is cut off, or 2 if the index
 * cannot be read or written. `counts` is set if the result is 0. */
int cbm_rust_artifact_reuse(void *data, const cbm_artifact_reuse_ops_t *ops,
                            const cbm_artifact_lists_t *lists, const char *project,
                            cbm_artifact_reuse_counts_t *counts);

/* The step at which writing a file failed, and its errno or 0. */
typedef struct {
    const char *err;
    int err_no;
} cbm_artifact_file_error_t;
/* Write to a temporary file beside `path` and rename it. Returns 0, or -1 with
 * *error set. */
int cbm_rust_artifact_write_file(const char *path, const void *data, size_t len,
                                 cbm_artifact_file_error_t *error);

/* artifact.json, read and written by src/pipeline/artifact_metadata.rs. */
typedef struct {
    int schema_version;
    const char *commit;
    const char *indexed_at;
    const char *project;
    int nodes;
    int edges;
    uint64_t original_size;
    uint64_t compressed_size;
    int compression_level;
    bool reconcile_trusted;
} cbm_artifact_metadata_write_t;
typedef struct {
    int schema_version; /* -1 if the file names none */
    uint64_t original_size;
    bool reconcile_trusted;
} cbm_artifact_metadata_t;
/* The caller frees the text. NULL if a name is not UTF-8. */
char *cbm_rust_artifact_metadata_write(const cbm_artifact_metadata_write_t *meta);
/* False if the text is not JSON. `commit` may be NULL; the caller frees it. */
bool cbm_rust_artifact_metadata_read(const char *json, size_t len, cbm_artifact_metadata_t *out,
                                     char **commit);
/* Copy an index for the export. `copy_path` must not exist. `adr` may be NULL.
 * Returns 0, 1 if the index cannot be opened, or 2 if it cannot be copied. The
 * caller frees *error. */
int cbm_rust_artifact_snapshot(const char *db_path, const char *copy_path, bool strip_indexes,
                               const cbm_adr_t *adr, char **error);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
int cbm_artifact_test_export_c(void *data, cbm_artifact_step_fn step);
int cbm_artifact_test_import_c(void *data, cbm_artifact_import_step_fn step);
int cbm_artifact_test_reuse_c(void *data, const cbm_artifact_reuse_ops_t *ops,
                              const cbm_artifact_lists_t *lists, const char *project,
                              cbm_artifact_reuse_counts_t *counts);
bool cbm_artifact_test_basis_c(void *data, const cbm_artifact_basis_ops_t *ops, const char *commit,
                               const char *project, char *reason, size_t capacity);
int cbm_artifact_test_write_file_c(const char *path, const void *data, size_t len,
                                   cbm_artifact_file_error_t *error);
int cbm_artifact_test_snapshot_c(const char *db_path, const char *tmp_path, bool strip_indexes,
                                 const cbm_adr_t *adr);
char *cbm_artifact_test_metadata_write_c(const cbm_artifact_metadata_write_t *meta);
bool cbm_artifact_test_metadata_read_c(const char *json, size_t len, cbm_artifact_metadata_t *out,
                                       char **commit);
#endif

#endif /* CBM_ARTIFACT_H */
