
/*
 * registry.c — Function/Method/Class registry for call resolution.
 *
 * Indexes all callable symbols by qualified name and simple name.
 * Resolution uses a prioritized strategy chain:
 *   1. Import map lookup
 *   2. Same-module match
 *   3. Unique name (single candidate project-wide)
 *   4. Suffix match with import distance scoring
 */
#include "foundation/constants.h"

enum { REG_INIT_CAP = 16, REG_MIN_CANDIDATES = 3, REG_RESOLVED = 1, REG_SUFFIX_ALLOC = 2 };
/* Names with more registered definitions than this are unresolvable by name
 * alone: candidate_count_penalty already floors their confidence to ~3/count
 * (<= 0.006 at 256), so the emitted edge is noise — while the candidate walk
 * (reachability + scoring per candidate, re-done per file) is the dominant
 * resolution cost on identifier-dense repos. On the Linux kernel, 274 names
 * exceed 256 candidates ("list_head" 7188, "flags" 5520, "dev" 4374, ...) and
 * accounted for ~900 s of the 987 s usage-resolution CPU. Bail out early. */
enum { REG_MAX_CANDIDATES = 256 };
#define REG_FULL_CONF 1.0
#define REG_HALF_PENALTY 0.5

#define DEFAULT_CONFIDENCE 0.5
#include "pipeline/pipeline.h"
#include "pipeline/pipeline_internal.h"
#include "cbm.h"               /* cbm_label_is_relation — the resolve-time relation veto */
#include "foundation/compat.h" /* CBM_TLS */
#include "foundation/hash_table.h"
#include "foundation/arena.h"
#include "foundation/log.h"
#include "foundation/dyn_array.h"
#include "foundation/mem_core.h"
#include "foundation/platform.h"
#include "helpers.h"      /* cbm_is_test_file */
#include "callable_sig.h" /* cbm_qn_callable_base_len_named: overloads share the name key */
#include "yyjson/yyjson.h"

#include <ctype.h>
#include <math.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* Confidence score → human-readable band label. */
#define CONF_BAND_HIGH 0.7
#define CONF_BAND_MEDIUM 0.45
#define CONF_BAND_SPECULATIVE 0.25

const char *cbm_confidence_band(double score) {
    if (score >= CONF_BAND_HIGH) {
        return "high";
    }
    if (score >= CONF_BAND_MEDIUM) {
        return "medium";
    }
    if (score >= CONF_BAND_SPECULATIVE) {
        return "speculative";
    }
    return "";
}

/* ── Resolution confidence scores ────────────────────────────────── */
/* Strategy 1: import_map — direct import → high confidence */
#define CONF_IMPORT_MAP 0.95
#define CONF_IMPORT_MAP_SUFFIX 0.85
/* Strategy 2: same_module — same file/package → high confidence */
#define CONF_SAME_MODULE 0.90
/* Python lexical scope — a def bound in an enclosing function (LEGB) */
#define CONF_LEXICAL_SCOPE 0.95
/* Strategy 3: unique_name — only one candidate project-wide */
#define CONF_UNIQUE_NAME 0.75
/* Strategy 4: suffix_match — multiple candidates, filtered */
#define CONF_SUFFIX_MATCH 0.55
/* Fuzzy fallback: lower confidence */
#define CONF_FUZZY_SINGLE 0.40
#define CONF_FUZZY_MULTI 0.30
/* Candidate count penalty cap */
#define CANDIDATE_PENALTY_CAP 3.0

/* ── Internal types ──────────────────────────────────────────────── */

/* Array of QN strings for byName index, with each entry's test verdict beside
 * it. The verdict is the extractor's, handed to cbm_registry_add by the caller
 * that already computed it from the file path and the definition's attributes;
 * it is stored rather than derived, so every entry always has one. Field order
 * and names match CBM_DYN_ARRAY(char *) so cbm_da_push works on it. */
typedef struct {
    char **items;
    int count;
    int cap;
    uint8_t *is_test; /* the caller's verdict for items[i], one byte per entry */
    int is_test_cap;
    /* Language of the file that defined items[i] (a CBMLanguage; CBM_LANG_COUNT
     * = unknown, compatible with every caller), one byte per entry. Grown in
     * lockstep with is_test, so is_test_cap bounds it too. */
    uint8_t *lang;
    int companions; /* how many of items[] belong to an unnamed Kotlin companion */
} qn_array_t;

/* The part `Plain.Companion.make` or `Plain.Companion` of the QN of an unnamed Kotlin companion
 * or of its member, or NULL for every other QN. */
static const char *companion_tail(const char *qn) {
    static const char word[] = "Companion";
    const size_t len = sizeof(word) - SKIP_ONE;
    const char *last = strrchr(qn, '.');
    if (!last) {
        return NULL;
    }
    const char *at = last + SKIP_ONE;
    if (strcmp(at, word) != 0) {
        if ((size_t)(last - qn) < len + PAIR_LEN) {
            return NULL;
        }
        at = last - len;
        if (strncmp(at, word, len) != 0 || at[-1] != '.') {
            return NULL;
        }
    }
    const char *class_name = at - SKIP_ONE;
    while (class_name > qn && class_name[-1] != '.') {
        class_name--;
    }
    return class_name;
}

typedef struct {
    uint64_t defaults;
    const char *selector;
    uint8_t count;
} swift_signature_t;
typedef struct cbm_rust_swift_signature_index cbm_rust_swift_signature_index_t;

/* The exact map owns QNs. Rust owns selectors and overload buckets until
 * the next signature update or until the registry is freed. */
extern void cbm_rust_swift_signature_set(cbm_rust_swift_signature_index_t **index,
                                        const char *canonical_qn, size_t base_len,
                                        uint64_t defaults, uint8_t count, const char *selector);
extern swift_signature_t
cbm_rust_swift_signature_get(const cbm_rust_swift_signature_index_t *index, const char *canonical_qn);
extern const char *const *cbm_rust_swift_overloads(const cbm_rust_swift_signature_index_t *index,
                                                  const char *base, size_t *count);
extern void cbm_rust_swift_signature_free(cbm_rust_swift_signature_index_t *index);

typedef struct swift_owner swift_owner_t;
/* Rust owns the strings and links in this read-only view. */
struct swift_owner {
    const char *qn;
    const char *path;
    const char *module;
    const char *module_name;
    const char *manifest;
    const char *imports;
    bool declaration;
    const swift_owner_t *primary;
    const swift_owner_t *members;
    const swift_owner_t *next_member;
};

typedef struct cbm_rust_swift_owner_index cbm_rust_swift_owner_index_t;

extern cbm_rust_swift_owner_index_t *cbm_rust_swift_owners_new(void);
extern void cbm_rust_swift_owners_free(cbm_rust_swift_owner_index_t *index);
extern bool cbm_rust_swift_owner_add(cbm_rust_swift_owner_index_t *index,
                                    const char *qn, const char *path, const char *imports,
                                    bool declaration, const char *file, size_t module_len,
                                    const char *manifest, const char *target_name);
extern bool cbm_rust_swift_owner_add_return(cbm_rust_swift_owner_index_t *index, const char *qn,
                                            const char *returned);
extern bool cbm_rust_swift_owners_finish(cbm_rust_swift_owner_index_t *index);
extern const swift_owner_t *cbm_rust_swift_owner_by_qn(const cbm_rust_swift_owner_index_t *index,
                                                       const char *qn);
extern const swift_owner_t *
cbm_rust_swift_owner_by_module_path(const cbm_rust_swift_owner_index_t *index, const char *key);
extern bool cbm_rust_swift_owner_imports(const swift_owner_t *owner, const char *module_name);
extern const swift_owner_t *cbm_rust_swift_owner_primary(const cbm_rust_swift_owner_index_t *index,
                                                        const swift_owner_t *owner, bool imports_only);
extern const char *cbm_rust_swift_owner_return(const cbm_rust_swift_owner_index_t *index,
                                               const char *qn);

typedef struct {
    CBMArena arena;
    cbm_pkg_entries_t targets;
    CBMHashTable *by_source_root;
    CBMHashTable *by_manifest_root;
    CBMHashTable *by_target_name;
    cbm_pkg_entry_t ambiguous_target;
    cbm_rust_swift_owner_index_t *owners;
} swift_owners_t;
_Static_assert(CBM_LANG_COUNT <= UINT8_MAX, "CBMLanguage must fit the per-entry lang byte");

/* passed_values_ffi.rs */
typedef struct mori_passed_values mori_passed_values_t;
extern mori_passed_values_t *mori_passed_values_new(void);
extern void mori_passed_values_free(mori_passed_values_t *table);
extern void mori_passed_values_file(mori_passed_values_t *table, const char *scope,
                                    size_t scope_len, const char *path, const char *passes_on);
extern void mori_passed_values_make(mori_passed_values_t *table, const char *variable,
                                    const char *made_of);
extern void mori_passed_values_import(mori_passed_values_t *table, const char *scope,
                                      size_t scope_len, const char *local, const char *target,
                                      size_t target_len, const char *path);
extern bool mori_passed_values_seed(mori_passed_values_t *table, cbm_store_t *store,
                                    const char *project);
typedef const char *(*mori_label_fn)(const void *registry, const char *qn);
extern bool mori_passed_values_find(const mori_passed_values_t *table, const char *from,
                                    const char *name, const char *member, mori_label_fn label_of,
                                    const void *registry, char *out, size_t out_len);

struct cbm_registry {
    /* Interned label strings (<=~30 distinct labels; owned here, freed in
     * _free). The exact map's VALUES point into this pool instead of one
     * strdup per registered definition (~8.5M strdups on the kernel). */
    char *label_pool[64];
    int label_pool_n;
    /* exact: qualifiedName → label string (heap-owned copies) */
    CBMHashTable *exact;

    /* byName: simpleName → qn_array_t* (heap-owned) */
    CBMHashTable *by_name;
    cbm_rust_swift_signature_index_t *swift_signatures;
    swift_owners_t *swift_owners;
    /* Script functions inside another function (cbm_registry_mark_script_locals):
     * a set of exact's keys, NULL when there are none. */
    CBMHashTable *script_locals;
    /* The languages of a name that files of several languages define
     * (cbm_registry_note_language): one of exact's keys -> shared_langs_t. */
    CBMHashTable *shared_langs;
    /* What script files pass on (cbm_registry_passed_file), NULL when none does. */
    mori_passed_values_t *passed;
};

/* ── Helpers ─────────────────────────────────────────────────────── */

/* Extract the last path segment from a QN. Returns pointer into s.
 * Recognizes both '.' (most langs) and Rust/C++ '::' separators, so a
 * scoped callee like "lib::square" yields "square" rather than the whole
 * scoped path (which never matches the by-name index). */
static const char *simple_name(const char *qn) {
    const char *dot = strrchr(qn, '.');
    const char *seg = dot ? dot + SKIP_ONE : qn;
    /* Find the last "::" and, if it sits after the last '.', use the
     * segment following it. */
    const char *colons = NULL;
    for (const char *p = qn; (p = strstr(p, "::")) != NULL; p += 2) {
        colons = p;
    }
    if (colons && colons + 2 > seg) {
        seg = colons + 2;
    }
    return seg;
}

/* Extract everything before the last dot. Returns heap-allocated string. */

/* Count common dot-separated prefix segments. One pass over the shared prefix:
 * the same answer as measuring each segment of both strings with strchr and
 * strlen and comparing them, which walked every candidate's whole name per
 * call (the scaling lane's x3.4, waste sanitizer 2026-09-17). */
static int common_prefix_len(const char *a, const char *b) {
    if (!a || !b) {
        return 0;
    }
    int count = 0;
    size_t i = 0;
    while (a[i] != '\0' && b[i] != '\0') { /* a segment starts here in both */
        while (a[i] == b[i] && a[i] != '.' && a[i] != '\0') {
            i++;
        }
        bool a_ends = a[i] == '.' || a[i] == '\0';
        bool b_ends = b[i] == '.' || b[i] == '\0';
        if (!a_ends || !b_ends) {
            break; /* the segments differ in content or in length */
        }
        count++;
        if (a[i] == '\0' || b[i] == '\0') {
            break; /* one name stops here: no further segment to compare */
        }
        i++; /* both stand on '.': step into the next segment */
    }
    return count;
}

enum { REG_TEST_PENALTY = 1000 };

/* A directory segment that, by name alone, holds test doubles: Go's generated
 * fake clientsets and listers (pkg/client/.../fake), mock packages, and the
 * testing / testutil helper packages. Whole segments only, compared exactly. */
static bool test_double_dir_segment(const char *seg, size_t len) {
    static const char *const dirs[] = {"fake", "mock", "mocks", "testing", "testutil"};
    for (size_t i = 0; i < sizeof(dirs) / sizeof(dirs[0]); i++) {
        if (strlen(dirs[i]) == len && memcmp(seg, dirs[i], len) == 0) {
            return true;
        }
    }
    return false;
}

/* `base` is a Go file named `prefix`*.go. */
static bool go_file_with_prefix(const char *base, const char *prefix) {
    static const char go_ext[] = ".go";
    size_t blen = strlen(base);
    size_t plen = strlen(prefix);
    size_t elen = sizeof(go_ext) - SKIP_ONE;
    return blen >= plen + elen && strncmp(base, prefix, plen) == 0 &&
           strcmp(base + blen - elen, go_ext) == 0;
}

bool cbm_registry_test_double_path(const char *rel_path) {
    if (!rel_path) {
        return false;
    }
    const char *seg = rel_path;
    for (const char *slash = strchr(seg, '/'); slash; slash = strchr(seg, '/')) {
        if (test_double_dir_segment(seg, (size_t)(slash - seg))) {
            return true;
        }
        seg = slash + SKIP_ONE;
    }
    /* `seg` is the file name now. */
    return go_file_with_prefix(seg, "mock_") || go_file_with_prefix(seg, "fake_");
}

/* The stored test verdicts. index_under_name drops an entry it cannot record a
 * verdict for, so this covers every entry of a non-empty bucket. */
static const uint8_t *qn_test_flags(const qn_array_t *arr) {
    return arr->is_test;
}

/* The stored candidate languages. Both side arrays grow together and share
 * is_test_cap, and index_under_name drops an entry that does not fit both, so
 * this covers every entry of a non-empty bucket too. */
static const uint8_t *qn_lang_flags(const qn_array_t *arr) {
    return arr->lang;
}

/* Score a candidate for tiebreaking. Higher = better.
 * Layer 1: Non-test code preferred over test code (+1000)
 * Layer 2: Namespace proximity via common prefix length (+plen)
 * `is_test` is the verdict stored for this candidate at registration. */
static int candidate_score(const char *candidate_qn, const char *module_qn, bool is_test) {
    int score = 0;
    if (!is_test) {
        score += REG_TEST_PENALTY;
    }
    score += common_prefix_len(candidate_qn, module_qn);
    return score;
}

/* How plainly a candidate is something a call can target, lower = better: a
 * function or method; then any other definition (a class for a constructor
 * call, a macro, a type); then a candidate whose label is unknown; last a
 * variable or field, which a call reaches only when it holds a function. */
enum {
    REG_RANK_CALLABLE = 0,
    REG_RANK_OTHER_DEF = 1,
    REG_RANK_UNKNOWN = 2,
    REG_RANK_DATA = 3,
};

static int callable_rank(const cbm_registry_t *r, const char *qn) {
    const char *label = r ? cbm_registry_label_of(r, qn) : NULL;
    if (!label) {
        return REG_RANK_UNKNOWN;
    }
    if (strcmp(label, "Function") == 0 || strcmp(label, "Method") == 0) {
        return REG_RANK_CALLABLE;
    }
    if (strcmp(label, "Variable") == 0 || strcmp(label, "Field") == 0) {
        return REG_RANK_DATA;
    }
    return REG_RANK_OTHER_DEF;
}

/* A .NET reference assembly (`src/libraries/<Asm>/ref/<Asm>.cs`) declares an
 * assembly's public surface with `throw null` bodies in one shallow file; a
 * call that could equally mean the implementation means the implementation.
 * C# only: elsewhere a `ref` directory is an ordinary name. */
static bool csharp_reference_stub(const char *qn, uint8_t lang) {
    return lang == CBM_LANG_CSHARP && strstr(qn, ".ref.") != NULL;
}

/* Total order among candidates that tie on candidate_score. The registry's
 * by-name bucket is in registration order, which follows the file list; a
 * tie broken by bucket position made the resolved target a function of
 * that order (kernel: 632 CALLS edges differed between two indexes of the
 * same tree, `dev_name` flipping between twenty same-named struct fields
 * and unresolved, `sg_set_buf` between include/linux and tools/virtio).
 * The rule, a pure function of the candidate set (O9):
 *   1. the more plainly callable candidate (`dev_name` the function over the
 *      struct fields; Kotlin `where(...)` the method over the property);
 *   2. for C#, an implementation over a reference-assembly stub;
 *   3. the lexicographically smaller QN (include/linux over tools/virtio).
 * Nesting depth is deliberately not a criterion: "least nested wins" sent
 * django's `Model.objects.filter` to the template `Library.filter`, one
 * segment shallower than `QuerySet.filter` (2026-10-10 audit). */
static bool candidate_outranks_on_tie(const cbm_registry_t *r, const char *candidate,
                                      uint8_t candidate_lang, const char *best, uint8_t best_lang) {
    int ck = callable_rank(r, candidate);
    int bk = callable_rank(r, best);
    if (ck != bk) {
        return ck < bk;
    }
    bool cs = csharp_reference_stub(candidate, candidate_lang);
    bool bs = csharp_reference_stub(best, best_lang);
    if (cs != bs) {
        return !cs;
    }
    return strcmp(candidate, best) < 0;
}

/* Pick candidate with highest composite score (test-deprioritization + namespace
 * proximity), ties settled by candidate_outranks_on_tie. `is_test_flags` are
 * the candidates' stored test verdicts, always given: every by-name entry has
 * one, and a filtered subset carries its own copies. `lang_flags` are their
 * languages, or NULL when the caller has none. `caller_test`: the reference
 * comes from test or test-double code, which may use test code as freely as
 * real code, so no candidate takes the test penalty and proximity alone ranks
 * (kafka: a clients test's `new MockTime()` binds the clients test helper,
 * not a same-named class in a test-support module). Production references
 * keep the full penalty. */
static const char *best_by_import_distance(const cbm_registry_t *r, const char **candidates,
                                           const uint8_t *is_test_flags, const uint8_t *lang_flags,
                                           int count, const char *module_qn, bool caller_test) {
    const char *best = NULL;
    uint8_t best_lang = (uint8_t)CBM_LANG_COUNT;
    int best_score = CBM_NOT_FOUND;
    for (int i = 0; i < count; i++) {
        int score =
            candidate_score(candidates[i], module_qn, is_test_flags[i] != 0 && !caller_test);
        uint8_t lang = lang_flags ? lang_flags[i] : (uint8_t)CBM_LANG_COUNT;
        if (score > best_score ||
            (score == best_score && best &&
             candidate_outranks_on_tie(r, candidates[i], lang, best, best_lang))) {
            best_score = score;
            best = candidates[i];
            best_lang = lang;
        }
    }
    return best;
}

/* ── Per-file is_import_reachable memoization cache ───────────────
 *
 * The hot path on kubernetes spends ~50% of resolve_calls CPU in
 * is_import_reachable's O(candidates × imports × strstr) scan. The
 * SAME candidate_qn is re-evaluated dozens of times per file because
 * the same callee_name appears in multiple call sites and each lookup
 * re-checks all candidates for that name.
 *
 * Cache life-cycle is per-FILE (because import_vals changes between
 * files). resolve_file_calls calls _begin at file entry and _end at
 * file exit. Thread-local so each worker has its own cache without
 * contention. */
static CBM_TLS CBMHashTable *_reach_cache = NULL;
/* The cache's key copies live in one per-file arena, released with the cache:
 * a strdup per memoized candidate was 12.5 M malloc + free pairs on the Go
 * corpus (waste sanitizer, 2026-09-17). Keys are still copies -- the public
 * cbm_registry_is_import_reachable may be handed a caller's buffer. */
static CBM_TLS CBMArena _reach_keys;
static CBM_TLS bool _reach_keys_live = false;
/* The arena opens on the first memoized key, with a small first block that
 * doubles: opened eagerly at the 64 KB default, the per-file arenas were 1.4 GB
 * of cumulative allocation on the Go corpus, almost all of it never written
 * (waste sanitizer, 2026-09-17). */
enum { REACH_KEYS_FIRST_BLOCK = 4096 };

/* Sentinels stored as values in the cache. NULL means "not cached".
 * We need two distinct non-NULL pointers to encode true/false. */
#define REACH_CACHE_TRUE ((void *)(uintptr_t)1)
#define REACH_CACHE_FALSE ((void *)(uintptr_t)2)

void cbm_registry_reach_cache_begin(int estimated_capacity) {
    if (_reach_cache) {
        /* Defensive: caller forgot to call _end. Clear and reuse. */
        cbm_ht_clear(_reach_cache);
        if (_reach_keys_live) {
            cbm_arena_reset(&_reach_keys);
        }
        return;
    }
    if (estimated_capacity < 16)
        estimated_capacity = 16;
    _reach_cache = cbm_ht_create((uint32_t)estimated_capacity);
}

void cbm_registry_reach_cache_end(void) {
    if (!_reach_cache)
        return;
    cbm_ht_free(_reach_cache);
    _reach_cache = NULL;
    if (_reach_keys_live) {
        cbm_arena_destroy(&_reach_keys);
        _reach_keys_live = false;
    }
}

/* ── Per-file import-map prefix → module-QN hash ──────────────────
 *
 * resolve_import_map does a linear strcmp scan over the per-file
 * import list for every call (and every usage, throw, rw, def). On
 * kubernetes typical files have 20-30 imports and ~200 calls. That's
 * 4000-6000 strcmps per file × 20K files = ~80M strcmps.
 *
 * Build a hash from prefix → module_qn ONCE per file at file entry.
 * Each lookup becomes O(1). Keys and values are BORROWED from the
 * caller's import_map — they outlive the cache scope. */
static CBM_TLS CBMHashTable *_import_map_cache = NULL;

void cbm_registry_import_map_cache_begin(const char **keys, const char **vals, int count) {
    if (_import_map_cache) {
        cbm_ht_free(_import_map_cache);
        _import_map_cache = NULL;
    }
    if (!keys || !vals || count <= 0)
        return;
    _import_map_cache = cbm_ht_create((uint32_t)count * 2u + 8u);
    if (!_import_map_cache)
        return;
    for (int i = 0; i < count; i++) {
        if (keys[i] && vals[i]) {
            cbm_ht_set(_import_map_cache, keys[i], (void *)(uintptr_t)vals[i]);
        }
    }
}

void cbm_registry_import_map_cache_end(void) {
    if (!_import_map_cache)
        return;
    /* Keys/values borrowed from caller — no free callback needed. */
    cbm_ht_free(_import_map_cache);
    _import_map_cache = NULL;
}

/* ── Per-file full-result cache for cbm_registry_resolve ──────────
 *
 * THE big one: 98.7% of resolve_calls CPU on kubernetes lives inside
 * cbm_registry_resolve's strategy chain (suffix_match iterating
 * hundreds of candidates per common name like "Get"/"Add"/"New"
 * × 1M LSP-miss calls = ~800s of work).
 *
 * Since module_qn is CONSTANT per file, the resolution for a given
 * callee_name within a file is also constant — same name resolves
 * to the same QN every time. Cache the full cbm_resolution_t result
 * keyed by callee_name; first lookup does the full chain, repeats
 * are O(1). On K8s a typical file has ~200 calls but only ~50
 * unique callee_names → ~75% hit rate → ~75% of the resolve cost
 * eliminated. */
typedef struct {
    cbm_resolution_t res;
    size_t scope_len;  /* raw and Python-scoped requests may share one file cache */
    bool skip_members; /* a C call and a C reference to the same name share it too */
    bool calls_path;   /* a call and a reference to the same name share it too */
    bool cs_keywords;  /* a C# call and a C# reference to the same name share it too */
    bool caller_test;  /* a test and a production function of one file share it too */
} resolve_cache_entry_t;

static CBM_TLS CBMHashTable *_resolve_cache = NULL;
/* Entries are malloc'd; keys are strdup'd. Both freed in _end. */

static void resolve_cache_free_entry(const char *key, void *val, void *ud) {
    (void)ud;
    free((char *)key);
    free(val);
}

void cbm_registry_resolve_cache_begin(int estimated_capacity) {
    if (_resolve_cache) {
        cbm_ht_foreach(_resolve_cache, resolve_cache_free_entry, NULL);
        cbm_ht_free(_resolve_cache);
        _resolve_cache = NULL;
    }
    if (estimated_capacity < 32)
        estimated_capacity = 32;
    _resolve_cache = cbm_ht_create((uint32_t)estimated_capacity);
}

void cbm_registry_resolve_cache_end(void) {
    if (!_resolve_cache)
        return;
    cbm_ht_foreach(_resolve_cache, resolve_cache_free_entry, NULL);
    cbm_ht_free(_resolve_cache);
    _resolve_cache = NULL;
}

/* Check if candidate's module prefix appears in import map values.
 * Uses stack buffer to avoid malloc/free per call in hot resolution loop.
 * Per-file memoization via TLS cache: repeated lookups of the same
 * candidate_qn (same name appears in many call sites) become O(1)
 * after the first computation. */
static bool is_import_reachable(const char *candidate_qn, const char **import_vals,
                                int import_count) {
    if (_reach_cache) {
        void *cached = cbm_ht_get(_reach_cache, candidate_qn);
        if (cached == REACH_CACHE_TRUE)
            return true;
        if (cached == REACH_CACHE_FALSE)
            return false;
    }

    char cand_mod[CBM_SZ_512];
    const char *last = strrchr(candidate_qn, '.');
    if (last) {
        size_t len = (size_t)(last - candidate_qn);
        if (len >= sizeof(cand_mod)) {
            len = sizeof(cand_mod) - SKIP_ONE;
        }
        memcpy(cand_mod, candidate_qn, len);
        cand_mod[len] = '\0';
    } else {
        snprintf(cand_mod, sizeof(cand_mod), "%s", candidate_qn);
    }
    bool reachable = false;
    for (int i = 0; i < import_count; i++) {
        if (strstr(cand_mod, import_vals[i]) || strstr(import_vals[i], cand_mod)) {
            reachable = true;
            break;
        }
    }

    if (_reach_cache) {
        if (!_reach_keys_live) {
            cbm_arena_init_sized(&_reach_keys, REACH_KEYS_FIRST_BLOCK);
            _reach_keys_live = true;
        }
        char *kdup = cbm_arena_strdup(&_reach_keys, candidate_qn);
        if (kdup) {
            cbm_ht_set(_reach_cache, kdup, reachable ? REACH_CACHE_TRUE : REACH_CACHE_FALSE);
        }
    }
    return reachable;
}

/* Scale confidence inversely with candidate count. */
static double candidate_count_penalty(double base, int count) {
    if (count <= REG_MIN_CANDIDATES) {
        return base;
    }
    return base * fmin(REG_FULL_CONF, CANDIDATE_PENALTY_CAP / (double)count);
}

static cbm_resolution_t empty_result(void) {
    cbm_resolution_t r = {0};
    return r;
}

/* ── Perl builtin guard (#459 follow-up: call-graph noise) ──────────
 * Curated subset of perlfunc core builtins. When a Perl CALL resolves
 * only by the generic short-name matcher (no LSP, no import, after the
 * same-module/name-lookup chain), a builtin name like `push`/`shift`/
 * `keys` must NOT be wired to a project sub that merely shares the name
 * — that is virtually always a false positive. A genuine intra-project
 * call is resolved by earlier (LSP/textual) stages before this guard.
 * MUST stay sorted ASCII-ascending for bsearch. */
static const char *const PERL_BUILTINS[] = {
    "abs",       "atan2",   "binmode", "bless",     "caller",   "chdir",    "chmod",   "chomp",
    "chop",      "chown",   "chr",     "chroot",    "close",    "closedir", "cos",     "defined",
    "delete",    "die",     "do",      "each",      "eof",      "eval",     "exec",    "exists",
    "exit",      "fork",    "gmtime",  "goto",      "grep",     "hex",      "index",   "int",
    "join",      "keys",    "last",    "lc",        "lcfirst",  "length",   "local",   "localtime",
    "log",       "lstat",   "map",     "mkdir",     "my",       "next",     "oct",     "open",
    "opendir",   "ord",     "our",     "pop",       "pos",      "print",    "printf",  "push",
    "quotemeta", "rand",    "read",    "readdir",   "readline", "redo",     "ref",     "rename",
    "require",   "return",  "reverse", "rindex",    "rmdir",    "say",      "scalar",  "seek",
    "shift",     "sin",     "sleep",   "sort",      "splice",   "split",    "sprintf", "sqrt",
    "srand",     "stat",    "substr",  "system",    "time",     "uc",       "ucfirst", "undef",
    "unlink",    "unshift", "values",  "wantarray", "warn",     "write",
};

static int perl_builtin_cmp(const void *key, const void *elem) {
    return strcmp((const char *)key, *(const char *const *)elem);
}

/* True if `name` is one of the curated Perl core builtins. Used to suppress
 * generic-resolver CALLS edges from Perl builtin invocations to project subs
 * that happen to share the builtin's name. Perl-scoped: callers gate on the
 * file language so no other language's resolution is affected. */
bool cbm_perl_is_builtin(const char *name) {
    if (!name || !name[0]) {
        return false;
    }
    return bsearch(name, PERL_BUILTINS, sizeof(PERL_BUILTINS) / sizeof(PERL_BUILTINS[0]),
                   sizeof(PERL_BUILTINS[0]), perl_builtin_cmp) != NULL;
}

/* Decide whether a *resolved* Perl call edge is generic-resolver noise that
 * should be suppressed (#476). Returns true only for Perl, only for a builtin
 * invocation or a method call, and only when the registry landed the match via
 * a WEAK short-name strategy. High-confidence import/same-module strategies
 * (same_module, import_map, import_map_suffix) are KEPT so a genuine same-file
 * or imported call to a builtin-named sub still resolves — only the weak
 * short-name guesses (suffix_match, unique_name) are dropped. `strategy` is the
 * cbm_resolution_t.strategy of a non-empty match;
 * NULL/empty (no match) returns false. Pure + side-effect-free so the
 * suppression contract is unit-testable without a full pipeline. */
bool cbm_perl_suppress_generic_match(bool is_perl, bool is_method, const char *callee_name,
                                     const char *strategy) {
    if (!is_perl) {
        return false;
    }
    if (!(is_method || cbm_perl_is_builtin(callee_name))) {
        return false;
    }
    if (!strategy || !strategy[0]) {
        return false;
    }
    if (strcmp(strategy, "same_module") == 0 || strcmp(strategy, "import_map") == 0 ||
        strcmp(strategy, "import_map_suffix") == 0) {
        return false; /* high-confidence import/same-module match — keep the genuine edge */
    }
    return true; /* weak short-name match (suffix_match / unique_name / …) → drop */
}

/* Dynamic-language analogue of the Perl guard above (#592/#606/#1276
 * direction; precedent #477). A member call `x.foo()` reaches the weak textual
 * cascade ONLY when the language's LSP could not resolve the receiver type —
 * type-resolved calls win via lsp_* strategies before the registry runs.
 * Binding such a call to a project symbol by a weak short-name strategy
 * fabricates a CALLS edge (`re.test()` -> SalesforceRestClient.test,
 * `accelerator.print()` -> MockAccelerator.print). Drop ONLY the weak
 * strategies; keep import/same-module/qualified-tail matches and every lsp_*
 * strategy. Uses an EXPLICIT drop-list (not keep-list + default-drop) because
 * the parallel resolver runs lsp_* strategies through the same guard variable —
 * a default-drop would silently kill lsp_ts_method. Pure + side-effect-free so
 * the contract is unit-testable without a full pipeline.
 *
 * `enabled` is the CALLER's per-language gate, deliberately kept OUT of this
 * helper: the guard applies only to the language set each call site enumerates
 * (today Python plus the JS/TS family including ArkTS). Widening it is a
 * per-language decision made at the call sites in pass_calls.c and
 * pass_parallel.c, which MUST stay in lockstep — a gate added to only one of
 * them diverges the sequential and parallel resolvers. */
/* The weak short-name strategies that actually reach the call-resolution
 * guards: the registry's suffix_match / unique_name and the parallel
 * field_type_hint. "fuzzy" is listed as defensive insurance only —
 * cbm_registry_fuzzy_resolve is not wired into the sequential/parallel resolvers
 * today, so it never reaches these helpers, but naming it keeps a future wiring
 * from silently reintroducing the noise. Everything else — same_module /
 * import_map / import_map_suffix / qualified_suffix / callee_suffix /
 * service_pattern / lsp_* — is a receiver- or import-aware match and is KEPT.
 *
 * Shared by BOTH weak-call guards below so the drop-list exists exactly once: a
 * list that drifted between the member guard and the local-binding guard would
 * make the two disagree about what "weak" means. */
static bool weak_short_name_strategy(const char *strategy) {
    if (!strategy || !strategy[0]) {
        return false;
    }
    return strcmp(strategy, "suffix_match") == 0 || strcmp(strategy, "unique_name") == 0 ||
           strcmp(strategy, "field_type_hint") == 0 || strcmp(strategy, "fuzzy") == 0;
}

bool cbm_suppress_weak_member_match(bool enabled, bool is_method, const char *strategy) {
    if (!enabled || !is_method) {
        return false;
    }
    return weak_short_name_strategy(strategy);
}

/* ── Python builtin-type members ─────────────────────────────────────────
 * Methods of Python's builtin types (str, bytes, list, dict, set, file objects)
 * plus the builtin functions that appear as attribute calls. Like PERL_BUILTINS
 * this is a fact about the LANGUAGE, not about corpus fashion: a member call
 * whose name is a builtin's own method — `parts.extend(...)`, `line.strip()`,
 * `d.items()` — is that builtin's method whenever the receiver is untyped, so a
 * project symbol that merely shares the spelling must not bind. MUST stay
 * sorted ASCII-ascending for bsearch. */
static const char *const PYTHON_BUILTIN_MEMBERS[] = {
    "add",        "append",       "capitalize",
    "casefold",   "center",       "clear",
    "close",      "copy",         "count",
    "decode",     "difference",   "discard",
    "encode",     "endswith",     "expandtabs",
    "extend",     "fileno",       "find",
    "flush",      "format",       "get",
    "index",      "insert",       "intersection",
    "isalnum",    "isalpha",      "isdecimal",
    "isdigit",    "isidentifier", "islower",
    "isnumeric",  "isprintable",  "isspace",
    "istitle",    "isupper",      "issubset",
    "issuperset", "items",        "join",
    "keys",       "ljust",        "lower",
    "lstrip",     "partition",    "pop",
    "popitem",    "print",        "read",
    "readable",   "readline",     "readlines",
    "remove",     "replace",      "reverse",
    "rfind",      "rindex",       "rjust",
    "rpartition", "rsplit",       "rstrip",
    "seek",       "setdefault",   "sort",
    "split",      "splitlines",   "startswith",
    "strip",      "swapcase",     "symmetric_difference",
    "tell",       "title",        "truncate",
    "union",      "update",       "upper",
    "values",     "writable",     "write",
    "writelines", "zfill",
};

static int python_builtin_member_cmp(const void *key, const void *elem) {
    return strcmp((const char *)key, *(const char *const *)elem);
}

bool cbm_python_is_builtin_member(const char *name) {
    if (!name || !name[0]) {
        return false;
    }
    return bsearch(name, PYTHON_BUILTIN_MEMBERS,
                   sizeof(PYTHON_BUILTIN_MEMBERS) / sizeof(PYTHON_BUILTIN_MEMBERS[0]),
                   sizeof(PYTHON_BUILTIN_MEMBERS[0]), python_builtin_member_cmp) != NULL;
}

/* The member guard's one exemption. A Python member call whose receiver could
 * not be typed still carries real evidence when three facts line up: the callee
 * name has exactly ONE definition in the whole project (strategy unique_name),
 * the receiver is an attribute chain rooted at self/cls — an object the class
 * owns, not a parameter handed in — and the name is not a builtin type's own
 * method. `self.compiler.apply_converters()` names the only apply_converters in
 * django and nothing else it could mean exists. Measured on django/django
 * (v0.10.8 → v0.11.0 A/B, 2026-09-16): the unconditional guard dropped 800 such
 * self-rooted edges, every sampled one a real call in the source. A bare
 * parameter receiver (`accelerator.backward()`, #1276's own case) carries no
 * ownership evidence and stays suppressed, as does every builtin-member name
 * (`self.parts.extend()`). Python only: the JS/TS family keeps the TS-LSP trade
 * recorded in the resolution probe. Pure; unit-tested in test_registry.c. */
bool cbm_weak_member_unique_name_exempt(bool is_python, bool receiver_is_self_attribute,
                                        const char *callee_name, const char *strategy) {
    if (!is_python || !receiver_is_self_attribute) {
        return false;
    }
    if (!strategy || strcmp(strategy, "unique_name") != 0) {
        return false;
    }
    if (!callee_name || !callee_name[0]) {
        return false;
    }
    return !cbm_python_is_builtin_member(simple_name(callee_name));
}

/* Bare-call counterpart of the member guard above. A Python call `foo()` whose
 * callee identifier is bound as a parameter of an enclosing scope cannot be the
 * module-level `foo`: the parameter shadows it for the whole body. Binding such
 * a call to a project Function/Method by a weak short-name strategy fabricates
 * the edge by construction (`def _run_with_heavy_slot(run): run()` ->
 * SatoriLive.run).
 *
 * This is deliberately NOT keyed on the callee's spelling. A list of
 * "generic-looking" names (get / run / execute) asserts that certain spellings
 * are usually noise, which is a claim about corpus fashion rather than about
 * what the resolver knew — and it ages invisibly, because nothing fails when the
 * distribution shifts, the graph just quietly loses different edges. A parameter
 * binding is a fact about THIS file's scope, decidable outright.
 *
 * `enabled` is the caller's per-language gate, kept out of the helper for the
 * same reason as the member guard: the two call sites in pass_calls.c and
 * pass_parallel.c MUST enumerate the identical language set, or the sequential
 * and parallel resolvers diverge. Pure; unit-tested in test_registry.c. */
bool cbm_suppress_weak_local_binding_call(bool enabled, bool callee_is_locally_bound,
                                          const char *strategy) {
    if (!enabled || !callee_is_locally_bound) {
        return false;
    }
    return weak_short_name_strategy(strategy);
}

/* A module specifier that names a path inside the indexed tree ("./x", "../x",
 * "/abs/x", and on Windows "C:\x", "C:/x", "\\server\share\x") rather than an
 * external package. Package specifiers are everything else — "drizzle-orm",
 * "rxjs/operators", "@scope/pkg". Windows paths must count as in-tree here:
 * pr-smoke runs this pipeline on Windows, and misclassifying a drive-letter or
 * UNC specifier as "external" is exactly the false-external edge this guard
 * exists to prevent (#1355). */
static bool specifier_is_relative(const char *module_path) {
    if (!module_path || !module_path[0]) {
        return false;
    }
    if (module_path[0] == '.' || module_path[0] == '/') {
        return true;
    }
    /* UNC share: \\server\share\... */
    if (module_path[0] == '\\' && module_path[1] == '\\') {
        return true;
    }
    /* Drive-letter absolute path: C:\repo\... or C:/repo/... */
    if (isalpha((unsigned char)module_path[0]) && module_path[1] == ':' &&
        (module_path[2] == '\\' || module_path[2] == '/')) {
        return true;
    }
    return false;
}

/* True when the specifier names a package that the indexed tree DECLARES —
 * a workspace sibling, not a third-party dependency. `indexed_packages` is the
 * pipeline's package map, keyed by the `name` of every manifest found in the
 * tree (package.json, go.mod, Cargo.toml, ...), so a pnpm/npm/cargo workspace
 * registers each of its own packages here.
 *
 * The key is the bare package name, so a subpath specifier is walked back one
 * slash at a time: "drizzle-orm/pg-core" -> "drizzle-orm". Scoped names keep
 * their leading segment ("@scope/pkg/sub" -> "@scope/pkg" -> "@scope").
 *
 * Deliberately a NAME test, not a resolution test. A workspace package usually
 * points `main`/`module` at a build artifact ("./index.cjs") that is not
 * checked in, so asking whether the entry file exists in the graph answers
 * "no" for exactly the monorepos this has to protect. Whether the tree claims
 * the name is decidable from the manifest alone. */
static bool specifier_names_indexed_package(const CBMHashTable *indexed_packages,
                                            const char *module_path) {
    if (!indexed_packages || !module_path || !module_path[0]) {
        return false;
    }
    if (cbm_ht_has(indexed_packages, module_path)) {
        return true;
    }
    char buf[CBM_SZ_512];
    if (strlen(module_path) >= sizeof(buf)) {
        return false;
    }
    snprintf(buf, sizeof(buf), "%s", module_path);
    for (char *slash = strrchr(buf, '/'); slash != NULL; slash = strrchr(buf, '/')) {
        *slash = '\0';
        if (cbm_ht_has(indexed_packages, buf)) {
            return true;
        }
    }
    return false;
}

/* True when the specifier is a package PATH the indexed tree itself DECLARES.
 * `declared_packages` is the pipeline's namespace map, keyed by the
 * dot-normalized `package` / `namespace` / `use` declaration of every indexed
 * file (cbm_pipeline_namespace_map_build), so this is the JVM/CLR/PHP
 * counterpart of the manifest-name test above: those languages have no
 * specifier shape that separates in-tree from third-party, and their manifests
 * (pom.xml, build.gradle) name artifacts, not packages.
 *
 * A package-path specifier names a member inside a package, so the trailing
 * segment is walked off one at a time, exactly like the namespace-map lookup in
 * cbm_pipeline_resolve_import_node: `org.jetbrains.exposed.v1.tests.shared
 * .assertEquals` -> `org.jetbrains.exposed.v1.tests.shared`, which Exposed's
 * own Assert.kt declares, so the call keeps its edge. `java.net.URL` walks to
 * `java.net` then `java`, which no project file declares, so it stays external
 * and the guard still cuts its bind to an in-tree `URL` class.
 *
 * Separator normalization mirrors the map builder's: PHP writes `\`, some
 * grammars `::` or `/`. NULL disables the check. */
bool cbm_registry_names_declared_package(const CBMHashTable *declared_packages,
                                         const char *module_path) {
    if (!declared_packages || !module_path || !module_path[0]) {
        return false;
    }
    char buf[CBM_SZ_512];
    if (strlen(module_path) >= sizeof(buf)) {
        return false;
    }
    snprintf(buf, sizeof(buf), "%s", module_path);
    char *brace = strchr(buf, '{');
    if (brace) {
        *brace = '\0'; /* grouped import — the prefix is the package */
    }
    char *alias = strstr(buf, " as ");
    if (alias) {
        *alias = '\0';
    }
    for (char *p = buf; *p; p++) {
        if (*p == '\\' || *p == ':' || *p == '/') {
            *p = '.';
        }
    }
    /* Collapse the empty segments "::" just produced, then strip glob/
     * separator noise off the tail. */
    for (;;) {
        char *dd = strstr(buf, "..");
        if (!dd) {
            break;
        }
        memmove(dd, dd + 1, strlen(dd + 1) + 1);
    }
    size_t len = strlen(buf);
    while (len > 0 && (buf[len - 1] == '*' || buf[len - 1] == '.' || buf[len - 1] == ' ')) {
        buf[--len] = '\0';
    }
    if (buf[0] == '\0') {
        return false;
    }
    if (cbm_ht_has(declared_packages, buf)) {
        return true;
    }
    /* The walk has no floor, and that is a deliberate false-NEGATIVE: once the
     * tree declares `com.example`, EVERY specifier under `com.example.**` reads
     * as in-tree, including a third-party library that happens to publish under
     * a declared prefix. Such a call keeps the same-name fallback it has on
     * main, so the cost is a fabricated edge this guard could have removed —
     * never a real edge lost. Stopping earlier would need a rule for where a
     * package path ends and a type begins, and getting that wrong fails the
     * other way. Pinned by external_import_shadow_declared_prefix_is_permissive
     * in test_registry.c. */
    for (char *dot = strrchr(buf, '.'); dot != NULL; dot = strrchr(buf, '.')) {
        *dot = '\0';
        if (cbm_ht_has(declared_packages, buf)) {
            return true;
        }
    }
    return false;
}

static bool import_map_binds(const char **import_map_keys, int import_map_count,
                             const char *local_name) {
    if (!import_map_keys || import_map_count <= 0) {
        return false;
    }
    for (int i = 0; i < import_map_count; i++) {
        if (import_map_keys[i] && strcmp(import_map_keys[i], local_name) == 0) {
            return true;
        }
    }
    return false;
}

/* #1355: a bare call whose name the calling file binds to an EXTERNAL package
 * import must not fall back to a project-wide same-name guess.
 *
 * `import { eq } from "drizzle-orm"` binds `eq` in this file's scope. When the
 * package is not part of the indexed tree it materializes no IMPORTS edge, so
 * the import map has no entry, strategies 1-2 miss, and strategy 3/4 attach
 * `eq(users.id, id)` to whatever project symbol happens to share the simple
 * name — a CALLS edge into an unrelated local helper. The explicit import
 * statement is positive evidence, taken from the caller's own source, that the
 * identifier does NOT denote that symbol.
 *
 * Fires only when ALL of:
 *   - the callee is a BARE identifier: member (`x.foo()`) and package/namespace
 *     qualified callees are the receiver-aware guards' business, not this one;
 *   - the match came from a project-wide guess (suffix_match / unique_name;
 *     field_type_hint / fuzzy listed for the same defensive reason as the TS/JS
 *     guard) — every import-, receiver- or module-aware strategy is KEPT;
 *   - the file imports that exact local name from a NON-RELATIVE specifier;
 *   - no import-map key binds the name, i.e. that import resolved to nothing in
 *     the graph. A name the map does bind already had its chance at strategy 1
 *     and is import-aware by construction.
 *
 * Relative specifiers are deliberately excluded: they name a path inside the
 * indexed tree, so a missing IMPORTS edge is an in-project resolution gap and
 * the same-name fallback can still be right. A name imported from both a
 * relative and a package specifier keeps the edge — the relative binding wins
 * the tie explicitly, so the outcome does not depend on import order.
 *
 * `indexed_packages` extends that same reasoning to workspace monorepos, where
 * a BARE specifier also names in-tree code: `import { eq } from "drizzle-orm"`
 * inside the drizzle-orm repository is a sibling package, not a dependency. A
 * specifier the tree's own manifests claim is treated exactly like a relative
 * one. NULL disables the check and restores the specifier-shape-only contract.
 *
 * `declared_packages` closes the same hole for the package-path languages,
 * where NO specifier shape says in-tree: `import
 * org.jetbrains.exposed.v1.tests.shared.assertEquals` is spelled exactly like
 * `import kotlin.test.assertEquals`, and only the tree's own `package`
 * declarations tell them apart. It is permissive by construction — any
 * specifier UNDER a declared package prefix counts as in-tree, see the note on
 * the walk — so it can leave a fabricated edge in place, never remove a real
 * one. NULL disables the check.
 *
 * Pure + side-effect-free so the contract is unit-testable without a pipeline. */
bool cbm_suppress_external_import_shadow(const char *callee_name, const char *strategy,
                                         const CBMImportArray *file_imports,
                                         const char **import_map_keys, int import_map_count,
                                         const CBMHashTable *indexed_packages,
                                         const CBMHashTable *declared_packages) {
    if (!callee_name || !callee_name[0] || !strategy || !strategy[0]) {
        return false;
    }
    if (strcmp(strategy, "suffix_match") != 0 && strcmp(strategy, "unique_name") != 0 &&
        strcmp(strategy, "field_type_hint") != 0 && strcmp(strategy, "fuzzy") != 0) {
        return false;
    }
    if (strchr(callee_name, '.') != NULL || strstr(callee_name, "::") != NULL) {
        return false;
    }
    if (!file_imports || file_imports->count <= 0) {
        return false;
    }
    if (import_map_binds(import_map_keys, import_map_count, callee_name)) {
        return false;
    }
    bool external_binding = false;
    for (int i = 0; i < file_imports->count; i++) {
        const CBMImport *imp = &file_imports->items[i];
        if (!imp->local_name || !imp->module_path || strcmp(imp->local_name, callee_name) != 0) {
            continue;
        }
        if (specifier_is_relative(imp->module_path) ||
            specifier_names_indexed_package(indexed_packages, imp->module_path) ||
            cbm_registry_names_declared_package(declared_packages, imp->module_path)) {
            return false; /* an in-tree binding for this name — never suppress */
        }
        external_binding = true;
    }
    return external_binding;
}

const char *cbm_import_bound_name(bool is_go, const char *callee_name, char *buf, size_t buf_len) {
    const char *dot = is_go && callee_name ? strchr(callee_name, '.') : NULL;
    /* A package gives access to exported names only. In `fs.decorate(...)` a
     * variable has the name of the import. */
    if (!dot || (dot[SKIP_ONE] >= 'a' && dot[SKIP_ONE] <= 'z') || dot[SKIP_ONE] == '_' ||
        (size_t)(dot - callee_name) >= buf_len) {
        return callee_name;
    }
    memcpy(buf, callee_name, (size_t)(dot - callee_name));
    buf[dot - callee_name] = '\0';
    return buf;
}

static bool is_path_part(const char *part, size_t len, const char *dir, size_t dir_len) {
    return len == dir_len && memcmp(part, dir, len) == 0;
}

bool cbm_go_import_can_hold(const char *import_path, const char *file_path) {
    const char *file = file_path ? strrchr(file_path, '/') : NULL;
    size_t len = import_path ? strlen(import_path) : 0;
    if (!import_path || !file_path) {
        return false;
    }
    if (cbm_go_is_std_path(import_path)) {
        /* The library's own repository has `strings` in `src/strings`. */
        static const char src[] = "src/";
        return file && strncmp(file_path, src, strlen(src)) == 0 &&
               is_path_part(import_path, len, file_path + strlen(src),
                            (size_t)(file - file_path) - strlen(src));
    }
    if (!file) {
        return true; /* the folder of the project itself: its name is not known here */
    }
    const char *dir = file;
    while (dir > file_path && dir[-SKIP_ONE] != '/') {
        dir--;
    }
    size_t dir_len = (size_t)(file - dir);
    const char *part = import_path + len;
    while (part > import_path && part[-SKIP_ONE] != '/') {
        part--;
    }
    size_t part_len = (size_t)(import_path + len - part);
    if (is_path_part(part, part_len, dir, dir_len)) {
        return true;
    }
    /* `example.com/clock/v2` can lie in `clock`. */
    if (part == import_path || part_len < PAIR_LEN || part[0] != 'v' ||
        strspn(part + SKIP_ONE, "0123456789") != part_len - SKIP_ONE) {
        return false;
    }
    const char *end = part - SKIP_ONE;
    part = end;
    while (part > import_path && part[-SKIP_ONE] != '/') {
        part--;
    }
    return is_path_part(part, (size_t)(end - part), dir, dir_len);
}

bool cbm_suppress_external_import_call(bool is_go, const char *callee_name,
                                       const cbm_resolution_t *res, const CBMImportArray *imports,
                                       const char **import_map_keys, int import_map_count,
                                       const cbm_gbuf_t *gbuf) {
    char buf[CBM_SZ_256];
    const char *name = cbm_import_bound_name(is_go, callee_name, buf, sizeof(buf));
    if (!cbm_suppress_external_import_shadow(name, res->strategy, imports, import_map_keys,
                                             import_map_count, cbm_pipeline_get_pkgmap(),
                                             cbm_pipeline_get_nsmap())) {
        return false;
    }
    if (name == callee_name) {
        return true;
    }
    const cbm_gbuf_node_t *target = cbm_gbuf_find_by_qn(gbuf, res->qualified_name);
    for (int i = 0; target && i < imports->count; i++) {
        const CBMImport *imp = &imports->items[i];
        if (imp->local_name && strcmp(imp->local_name, name) == 0 &&
            cbm_go_import_can_hold(imp->module_path, target->file_path)) {
            return false;
        }
    }
    return true;
}

bool cbm_go_suppress_weak_method_match(bool is_go, bool is_method, const char *strategy,
                                       double confidence) {
    /* Go analog of the TS/JS guard above, same failure class: a selector call
     * whose receiver the Go LSP could not type reaches the registry and a bare
     * short-name strategy binds it to an arbitrary same-named project symbol
     * (`f.Close()` on an os.File -> a project `Close`, suffix_match over 15
     * candidates). Built on the shared drop-list so "weak" means one thing
     * for every guard; Go narrows it in one place only (unique_name below).
     * field_type_hint stays weak: it is a receiver-NAME substring match, not
     * a declared-type lookup (the parallel resolver no longer produces it for
     * Go; a typed field call such as lrp_go_s8's `s.repo.Find()` resolves
     * through the Go LSP). */
    if (!is_go || !is_method || !weak_short_name_strategy(strategy)) {
        return false;
    }
    if (strcmp(strategy, "unique_name") != 0) {
        return true; /* suffix_match, field_type_hint, fuzzy */
    }
    /* unique_name is dropped only when PENALIZED: resolve_name_lookup scales
     * CONF_UNIQUE_NAME by DEFAULT_CONFIDENCE exactly when the lone candidate
     * is not reachable through the caller's imports — the stdlib/vendor
     * hijack shape (`io.Copy` -> a project `Copy`). An unpenalized
     * unique_name target sits inside the caller's import closure (or the
     * file has no imports, e.g. a same-package call) and must be kept —
     * dropping it kills genuinely-typed lone-candidate calls that never
     * enter the field-type-hint upgrade (candidate_count == 1). */
    return confidence < CONF_UNIQUE_NAME;
}

bool cbm_go_suppress_bare_bind(bool is_go, bool is_member, const char *name, const char *strategy,
                               const char *target_label) {
    /* The Go spec gives `init` no binding in the package block: the
     * identifier declares init functions and nothing else, and "init
     * functions cannot be referred to from anywhere in a program". A method
     * or a field named init is reached only through a selector (`x.init()`,
     * `e.init`), which arrives here as is_member and is left alone. So a
     * BARE `init` is always a local name: a closure (`init :=
     * func(ctx) {...}; init(ctx)`, 22 kubernetes e2e storage suites), a
     * parameter (`func sum(init func() ref.Val)`), or the `package init`
     * clause of a directory named init. None of them is a project node.
     *
     * Every Go Function named init is a package init (no other package-level
     * `init` can be declared), so that target is refused for every registry
     * strategy. Before #1915 the flat QN made same_module bind the bare name
     * to its own package's init; after it, the per-file QN misses there and
     * the name fallback binds unrelated init methods instead. A Method or
     * Field namesake is refused when only the name found it (the shared weak
     * drop-list), which is how every such edge was minted. lsp_* answers are
     * untouched: the sequential resolver emits them before its registry
     * guards run, so refusing one here would split the two resolvers.
     *
     * The same holds for every other bare name: Go reaches a method or a field
     * only through a selector. `int64(n)` and `string(b)` are conversions, and
     * `check(err)` calls a local or a package function, never a method that
     * has the same name.
     *
     * Go-gated: elsewhere `init` is an ordinary name. A bare `init()` in a
     * Java, C#, C++, Kotlin or Ruby method calls the class's own method, and
     * a C, Python or JS `init` function is called by its bare name. */
    if (!is_go || is_member || !name || !target_label) {
        return false;
    }
    if (strategy && strncmp(strategy, "lsp_", strlen("lsp_")) == 0) {
        return false;
    }
    if (strcmp(target_label, "Function") == 0) {
        return strcmp(name, "init") == 0;
    }
    if (strcmp(target_label, "Method") == 0 || strcmp(target_label, "Field") == 0) {
        return weak_short_name_strategy(strategy);
    }
    return false;
}

/* Import-binding counterpart of the parameter guard above (#2127). An import
 * binds the identifier for the whole module; when that import is external it
 * never materializes, and the chain falls through to project-wide short-name
 * strategies (`from unittest.mock import patch; patch()` -> a REST view's
 * `PkgConfigView.patch`). The caller decides whether the binding contradicts
 * the target (cbm_python_import_binding_contradicts: a SCOPE FACT about this
 * file, not a spelling list); only weak strategies are dropped, so import_map /
 * same_module / lsp_* edges are untouched. Pure; unit-tested in test_registry.c. */
bool cbm_suppress_weak_import_bound_call(bool enabled, bool import_binding_contradicts,
                                         const char *strategy) {
    if (!enabled || !import_binding_contradicts) {
        return false;
    }
    return weak_short_name_strategy(strategy);
}

static bool js_ts_family(CBMLanguage lang) {
    return lang == CBM_LANG_JAVASCRIPT || lang == CBM_LANG_TYPESCRIPT || lang == CBM_LANG_TSX ||
           lang == CBM_LANG_ARKTS;
}

/* ── Same-module bound-receiver guard (#1128) ─────────────────────────────
 * Strategy 2 (same_module) looks a callee up in its own module twice: first the
 * whole callee (`Api.get` -> <module>.Api.get), then the name after the first
 * separator (`axios.get` -> <module>.get). The second lookup drops the
 * receiver, so a member call binds a module-level definition only because this
 * file happens to define one with the member's name: `axios.get(url)` in a file
 * with its own `function get()` became a 0.90 CALLS edge to that function. The
 * weak-member guard above deliberately keeps same_module, so this class needs a
 * guard of its own.
 *
 * Refusing every non-self receiver is wrong for this family: methods of an
 * object literal (`const context = { push() {} }`) and functions assigned onto
 * an object (`Translator.create = function create() {}`) are stored as plain
 * module-level functions, so `context.push()` reaching the module's `push`
 * through this lookup is usually right (2026-10-19 measurement on vuejs/core
 * and NodeBB). So the binding is refused only when the caller's own source
 * says the receiver is something else:
 *   - an import of this file: an ES `import` (default, namespace or named) or a
 *     CommonJS `const x = require(...)`, read from the file's import list;
 *   - an AMD dependency: a parameter of the factory passed to
 *     `define([...], function (dep) {...})` or `require([...], ...)`. AMD
 *     dependencies are not imports (they mint no IMPORTS edges), so the
 *     extractor's walk decides it per call (CBMCall.receiver_is_amd_dependency);
 *   - a builtin global of the JS runtime (`console.log`, `Math.max`,
 *     `JSON.parse`, `Object.keys`, `process.exit`, ...).
 * Only the receiver-dropping lookup is refused. When the whole callee matched
 * (`search.init()` -> <scope>.search.init: in NodeBB's chats.js that is the
 * AMD dependency's own module) the receiver is part of what matched. A local
 * name an import statement only synthesizes from its path (side-effect import,
 * re-export, `require('x').y`) binds nothing and does not count.
 * Self receivers (`this`/`super`) never reach it: the extractor leaves those
 * calls unflagged (is_method false). CommonJS `exports.get()` and
 * `module.exports.get()` name this module and are in neither list.
 *
 * It is a call-site suppressor, not a change to the strategy chain: the chain
 * also resolves type references, field types, reads/writes, SQL lineage and
 * the cross-LSP pass, for every language at once. Like the guards above it only
 * marks the plain-CALLS fall-through for dropping, so service and route edges
 * are unchanged. The language list lives here and both call sites read it
 * through this helper, so pass_calls.c and pass_parallel.c cannot drift: the
 * JS/TS family plus the hosts whose <script> bodies are JS/TS (the weak-member
 * guard's set without Python). Go must never join: its receiver methods carry
 * flat QNs that only this lookup reaches. */
static bool same_module_receiver_guard_lang(CBMLanguage lang) {
    return js_ts_family(lang) || lang == CBM_LANG_HTML || lang == CBM_LANG_VUE ||
           lang == CBM_LANG_SVELTE || lang == CBM_LANG_ASTRO;
}

static bool registered_in_test(const cbm_registry_t *r, const char *qn) {
    const qn_array_t *arr = cbm_ht_get(r->by_name, simple_name(qn));
    for (int i = 0; arr && i < arr->count; i++) {
        if (strcmp(arr->items[i], qn) == 0) {
            return qn_test_flags(arr)[i] != 0;
        }
    }
    return false;
}

void cbm_script_trust_imported_name(const cbm_registry_t *r, CBMLanguage lang,
                                    const char *callee_name, const CBMImportArray *imports,
                                    bool caller_test, cbm_resolution_t *res) {
    if (!same_module_receiver_guard_lang(lang) || !callee_name || !imports || !res->strategy ||
        strcmp(res->strategy, "unique_name") != 0 ||
        (!caller_test && registered_in_test(r, res->qualified_name))) {
        return;
    }
    for (int i = 0; i < imports->count; i++) {
        const CBMImport *imp = &imports->items[i];
        /* `{ within as near }`: a project function called `near` is another one. */
        if (imp->local_name && strcmp(imp->local_name, callee_name) == 0 &&
            (!imp->member || strcmp(imp->member, callee_name) == 0)) {
            res->confidence = CONF_UNIQUE_NAME;
            return;
        }
    }
}

/* Builtin globals of the JS runtime (ECMAScript, browser, Node/CommonJS). Like
 * PERL_BUILTINS a fact about the language, not about corpus fashion. MUST stay
 * sorted ASCII-ascending for bsearch. */
static const char *const JS_BUILTIN_GLOBALS[] = {
    "Array",    "ArrayBuffer",    "Atomics",     "BigInt",
    "Boolean",  "Buffer",         "DataView",    "Date",
    "Error",    "Intl",           "JSON",        "Map",
    "Math",     "Number",         "Object",      "Promise",
    "Proxy",    "Reflect",        "RegExp",      "Set",
    "String",   "Symbol",         "URL",         "WeakMap",
    "WeakSet",  "WebAssembly",    "console",     "document",
    "global",   "globalThis",     "history",     "localStorage",
    "location", "navigator",      "performance", "process",
    "require",  "sessionStorage", "window",
};

/* Identifier bytes: ASCII letters, digits, `_`, `$`, and every byte of a
 * multi-byte UTF-8 sequence (a non-ASCII identifier is still one name). */
enum { JS_FIRST_NON_ASCII_BYTE = 0x80 };

static bool js_identifier_byte(unsigned char c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_' ||
           c == '$' || c >= JS_FIRST_NON_ASCII_BYTE;
}

/* Length of the identifier that roots `callee` when a member access (`.` or
 * `?.`) follows it, else 0: `axios.get` -> 5, `a.b.c` -> 1, `_store().get` ->
 * 0 (a call result is not a binding). The registry splits the callee at this
 * same first separator. */
static size_t js_receiver_root_len(const char *callee) {
    size_t n = 0;
    while (js_identifier_byte((unsigned char)callee[n])) {
        n++;
    }
    if (n == 0 || (callee[0] >= '0' && callee[0] <= '9')) {
        return 0;
    }
    if (callee[n] == '.' || (callee[n] == '?' && callee[n + SKIP_ONE] == '.')) {
        return n;
    }
    return 0;
}

static bool js_builtin_global(const char *root, size_t len) {
    char key[CBM_SZ_32];
    if (len >= sizeof(key)) {
        return false; /* longer than every table entry */
    }
    memcpy(key, root, len);
    key[len] = '\0';
    return bsearch(key, JS_BUILTIN_GLOBALS,
                   sizeof(JS_BUILTIN_GLOBALS) / sizeof(JS_BUILTIN_GLOBALS[0]),
                   sizeof(JS_BUILTIN_GLOBALS[0]), python_builtin_member_cmp) != NULL;
}

/* Per-file scan: imports.count is a file-local number, never the corpus, so
 * this stays O(file) per call (the Python receiver check does the same). A
 * synthesized local (side-effect import, re-export, `require('x').y`) is the
 * path's last segment, not a name the file binds: `require('node:stream')`
 * must not make every `stream` parameter read as the stream module. */
static bool receiver_bound_by_import(const CBMImportArray *imports, const char *root, size_t len) {
    if (!imports) {
        return false;
    }
    for (int i = 0; i < imports->count; i++) {
        const CBMImport *imp = &imports->items[i];
        if (imp->local_name && !imp->local_name_synthesized &&
            strncmp(imp->local_name, root, len) == 0 && imp->local_name[len] == '\0') {
            return true;
        }
    }
    return false;
}

/* True when the same_module hit kept the receiver: the whole-callee lookup
 * matched `<scope>.search.init` for `search.init()`, so the receiver is part of
 * what matched, not dropped. That lookup is never this guard's business. */
static bool same_module_hit_kept_receiver(const char *callee_name, const char *resolved_qn) {
    size_t clen = strlen(callee_name);
    size_t qlen = strlen(resolved_qn);
    return qlen > clen && resolved_qn[qlen - clen - SKIP_ONE] == '.' &&
           strcmp(resolved_qn + (qlen - clen), callee_name) == 0;
}

bool cbm_suppress_same_module_bound_receiver(CBMLanguage lang, bool is_method,
                                             const char *callee_name, const char *resolved_qn,
                                             const char *strategy,
                                             const CBMImportArray *file_imports,
                                             bool receiver_is_amd_dependency) {
    if (!same_module_receiver_guard_lang(lang) || !is_method) {
        return false;
    }
    if (!strategy || strcmp(strategy, "same_module") != 0) {
        return false;
    }
    if (!callee_name || !resolved_qn || same_module_hit_kept_receiver(callee_name, resolved_qn)) {
        return false;
    }
    size_t len = js_receiver_root_len(callee_name);
    if (len == 0) {
        return false; /* no identifier receiver: `_store().get`, a bare call */
    }
    return receiver_is_amd_dependency || js_builtin_global(callee_name, len) ||
           receiver_bound_by_import(file_imports, callee_name, len);
}

/* C and C++ are one family for cross-language checks: .h maps to CBM_LANG_CPP
 * in the extension table, so a .c file referencing a symbol declared in its
 * own header would otherwise read as a language boundary. */
static bool c_cpp_family(CBMLanguage lang) {
    return lang == CBM_LANG_C || lang == CBM_LANG_CPP;
}

/* ── Cross-language resolution compatibility ─────────────────────────
 * A name-based registry guess (qualified_suffix / unique_name / suffix_match)
 * carries no import or type evidence, so its answer only stands when the
 * caller's language can actually call the target by that name
 * (cbm_registry_name_guess_vetoed). same_module joins them: module QNs drop
 * the extension, so tests/x.c and tests/x.py share one module, and a call in
 * the C file found the Python function by name inside it. Families are the interop
 * groups the resolvers already honour, plus the well-known interop pairs:
 *   - JS family: JS/TS/TSX/ArkTS (the #725 and #1928 guards) and the script
 *     hosts whose calls ARE JS/TS (HTML/Vue/Svelte/Astro, the weak-member
 *     guard's embedded-script set; QML embeds JS and imports .js files).
 *   - C family: C/C++ (.h maps to C++, the #1928 guard), plus CUDA and ObjC,
 *     which call C/C++ declarations from shared headers directly.
 *   - JVM: Java/Kotlin/Scala/Groovy call each other's classes directly (the
 *     JVM cross-file LSP pairs Java with Kotlin).
 *   - .NET: C#/F#. PHP: PHP/Blade. Go: Go/templ (templ compiles to Go).
 *     Lua: Lua/Luau/Teal. BEAM: Erlang/Elixir/Gleam. Shell: Bash/Zsh.
 *     SQL: SQL/PL-SQL. Salesforce: Apex/SOQL/SOSL. HDL: Verilog/SystemVerilog.
 *     CFML: tag and script dialects. ObjectScript: UDL/routine/export.
 *   - Swift additionally calls the C family (C and ObjC headers import into
 *     Swift as native declarations), and Python calls ObjectScript (IRIS
 *     Embedded Python, iris.cls(...), #1260) and back.
 * Every other language is its own family. An unknown language on either side
 * (CBM_LANG_COUNT) is compatible with everything: without evidence, no filter.
 * The languages are the DETECTED languages of the calling file and of the
 * defining file (not a filename guess: .m is MATLAB by extension but ObjC by
 * content), so full, parallel and incremental registries agree. */
enum {
    XL_FAM_NONE = 0,
    XL_FAM_JS,
    XL_FAM_C,
    XL_FAM_JVM,
    XL_FAM_DOTNET,
    XL_FAM_PHP,
    XL_FAM_GO,
    XL_FAM_LUA,
    XL_FAM_BEAM,
    XL_FAM_SHELL,
    XL_FAM_SQL,
    XL_FAM_SALESFORCE,
    XL_FAM_HDL,
    XL_FAM_CFML,
    XL_FAM_OBJECTSCRIPT,
};

static int xl_family(CBMLanguage lang) {
    switch (lang) {
    case CBM_LANG_JAVASCRIPT:
    case CBM_LANG_TYPESCRIPT:
    case CBM_LANG_TSX:
    case CBM_LANG_ARKTS:
    case CBM_LANG_HTML:
    case CBM_LANG_VUE:
    case CBM_LANG_SVELTE:
    case CBM_LANG_ASTRO:
    case CBM_LANG_QML:
        return XL_FAM_JS;
    case CBM_LANG_C:
    case CBM_LANG_CPP:
    case CBM_LANG_CUDA:
    case CBM_LANG_OBJC:
        return XL_FAM_C;
    case CBM_LANG_JAVA:
    case CBM_LANG_KOTLIN:
    case CBM_LANG_SCALA:
    case CBM_LANG_GROOVY:
        return XL_FAM_JVM;
    case CBM_LANG_CSHARP:
    case CBM_LANG_FSHARP:
        return XL_FAM_DOTNET;
    case CBM_LANG_PHP:
    case CBM_LANG_BLADE:
        return XL_FAM_PHP;
    case CBM_LANG_GO:
    case CBM_LANG_TEMPL:
        return XL_FAM_GO;
    case CBM_LANG_LUA:
    case CBM_LANG_LUAU:
    case CBM_LANG_TEAL:
        return XL_FAM_LUA;
    case CBM_LANG_ERLANG:
    case CBM_LANG_ELIXIR:
    case CBM_LANG_GLEAM:
        return XL_FAM_BEAM;
    case CBM_LANG_BASH:
    case CBM_LANG_ZSH:
        return XL_FAM_SHELL;
    case CBM_LANG_SQL:
    case CBM_LANG_PLSQL:
        return XL_FAM_SQL;
    case CBM_LANG_APEX:
    case CBM_LANG_SOQL:
    case CBM_LANG_SOSL:
        return XL_FAM_SALESFORCE;
    case CBM_LANG_VERILOG:
    case CBM_LANG_SYSTEMVERILOG:
        return XL_FAM_HDL;
    case CBM_LANG_CFML:
    case CBM_LANG_CFSCRIPT:
        return XL_FAM_CFML;
    case CBM_LANG_OBJECTSCRIPT_UDL:
    case CBM_LANG_OBJECTSCRIPT_ROUTINE:
    case CBM_LANG_OBJECTSCRIPT_EXPORT:
        return XL_FAM_OBJECTSCRIPT;
    default:
        return XL_FAM_NONE;
    }
}

bool cbm_lang_resolution_compatible(CBMLanguage caller, CBMLanguage target) {
    if (caller < 0 || caller >= CBM_LANG_COUNT || target < 0 || target >= CBM_LANG_COUNT) {
        return true; /* unknown on either side: no evidence to filter on */
    }
    if (caller == target) {
        return true;
    }
    int cf = xl_family(caller);
    int tf = xl_family(target);
    if (cf != XL_FAM_NONE && cf == tf) {
        return true;
    }
    /* Swift imports C and ObjC headers as native declarations. IRIS Embedded
     * Python and ObjectScript call each other's classes by name
     * (iris.cls("Pkg.A").Run(), #1260). */
    return (caller == CBM_LANG_SWIFT && tf == XL_FAM_C) ||
           (target == CBM_LANG_SWIFT && cf == XL_FAM_C) ||
           (caller == CBM_LANG_PYTHON && tf == XL_FAM_OBJECTSCRIPT) ||
           (target == CBM_LANG_PYTHON && cf == XL_FAM_OBJECTSCRIPT);
}

/* Python and Kotlin LSP passes assign synthetic paths to their builtin
 * definitions. Derive the language from that path. */
CBMLanguage cbm_registry_synthetic_path_language(const char *file_path) {
    if (!file_path) {
        return CBM_LANG_COUNT;
    }
    if (strcmp(file_path, "<python-builtins>") == 0) {
        return CBM_LANG_PYTHON;
    }
    if (strcmp(file_path, "<kotlin-builtins>") == 0) {
        return CBM_LANG_KOTLIN;
    }
    return CBM_LANG_COUNT;
}

static const char *path_basename(const char *path) {
    if (!path || !path[0]) {
        return path;
    }
    const char *slash = strrchr(path, '/');
#ifdef _WIN32
    const char *bslash = strrchr(path, '\\');
    if (bslash && (!slash || bslash > slash)) {
        slash = bslash;
    }
#endif
    return slash ? slash + 1 : path;
}

/* Build and configuration languages have no cross-language call semantics: a
 * Makefile's `$(eval ...)` or a CMake `function(...)` names nothing in a C
 * file, so a bare-name bind into another language is always a collision
 * (2026-09-16 probe: kernel Makefile targets bound to `sk_psock.eval`). */
static bool build_config_language(CBMLanguage lang) {
    return lang == CBM_LANG_MAKEFILE || lang == CBM_LANG_CMAKE || lang == CBM_LANG_YAML ||
           lang == CBM_LANG_TOML || lang == CBM_LANG_JSON || lang == CBM_LANG_INI ||
           lang == CBM_LANG_DOCKERFILE;
}

bool cbm_suppress_cross_language_suffix_match(CBMLanguage caller_lang, const char *target_file_path,
                                              const char *strategy) {
    /* Two same-named symbols in different languages: suffix_match picks one
     * winner by import-distance and attaches every bare-name call to it
     * (#725, Bash/Python main, JS/Python commit). unique_name is the
     * candidates==1 case (#1572) and is not this guard — except for a build
     * or configuration caller, where even a unique match into another
     * language is a collision by construction. */
    if (!strategy) {
        return false;
    }
    bool config_caller = build_config_language(caller_lang);
    if (strcmp(strategy, "suffix_match") != 0 &&
        !(config_caller && strcmp(strategy, "unique_name") == 0)) {
        return false;
    }
    if (caller_lang == CBM_LANG_COUNT || !target_file_path || !target_file_path[0]) {
        return false;
    }
    CBMLanguage target_lang = cbm_language_for_filename(path_basename(target_file_path));
    if (target_lang == CBM_LANG_COUNT) {
        return false;
    }
    if (caller_lang == target_lang) {
        return false;
    }
    if (js_ts_family(caller_lang) && js_ts_family(target_lang)) {
        return false;
    }
    return true;
}

bool cbm_suppress_cross_language_ref(CBMLanguage caller_lang, const char *target_file_path) {
    /* #1928: USAGE / WRITES / READS analog of the CALLS guard above. A
     * variable or field reference resolved by the short-name registry must
     * not cross a language boundary: unlike CALLS, a reference edge carries
     * no import-closure evidence at all — a Go test's local `event` and an
     * eBPF C probe's automatic `event` share nothing but the spelling, so
     * EVERY registry strategy is a bare-name guess here and none is exempt.
     * LSP-backed semantic references resolve before the registry fallback
     * and never reach this predicate, which is where a genuine cross-language
     * binding (a future cgo resolver) would live. The JS/TS family keeps its
     * exemption (.js/.ts/.d.ts pairs legitimately share symbols), and C/C++
     * count as one family (.h maps to CBM_LANG_CPP). */
    if (caller_lang == CBM_LANG_COUNT || !target_file_path || !target_file_path[0]) {
        return false;
    }
    CBMLanguage target_lang = cbm_language_for_filename(path_basename(target_file_path));
    if (target_lang == CBM_LANG_COUNT) {
        return false;
    }
    if (caller_lang == target_lang) {
        return false;
    }
    if (js_ts_family(caller_lang) && js_ts_family(target_lang)) {
        return false;
    }
    if (c_cpp_family(caller_lang) && c_cpp_family(target_lang)) {
        return false;
    }
    return true;
}

bool cbm_suppress_bare_field_ref(CBMLanguage lang, bool is_member_access,
                                 const char *target_label) {
    /* #1942/#1962: a bare Go identifier can never denote a struct field —
     * field access is always a selector expression (x.f). The extractor
     * strips the receiver before the resolver runs (resolve_lhs_write_name
     * records the trailing field name; is_reference_node records the inner
     * field_identifier), so the reference TEXT is always dot-less and cannot
     * carry the distinction — the recorded is_member_access shape can. Only a
     * reference that was never the member half of a selector is refused a
     * Field bind.
     *
     * #2666: C has the same rule. A struct member is named only as the member
     * half of `a.b`, `a->b` or a designator `.b`, all recorded as
     * field_identifier; a bare C identifier (a macro argument such as
     * RUN_SELECTED_SUITE(mcp), a stray name in an unexpanded macro body) is
     * never one. The call path already drops a bare C call onto a Field
     * (cbm_call_onto_field_policy).
     *
     * Go- and C-gated: a C#/Java/C++/Python method body legitimately
     * references its own members bare (cp_reads_writes_cs_static_field pins
     * that shape as required), so a global veto would break those languages.
     * A `.h` is parsed as C++ and keeps that behavior. */
    if ((lang != CBM_LANG_GO && lang != CBM_LANG_C) || is_member_access || !target_label) {
        return false;
    }
    return strcmp(target_label, "Field") == 0;
}

cbm_field_call_policy_t cbm_call_onto_field_policy(CBMLanguage caller_lang, const char *callee_text,
                                                   const char *target_label,
                                                   const char *target_file_path) {
    /* The short-name registry holds Field nodes, so a call spelled like some
     * struct member can resolve onto that Field. Three shapes are decided here:
     *   - a caller in another language: nothing but the spelling connects a
     *     Bash `command` or a Python `sorted()` to a C struct member. The
     *     unique_name exemption of the CALLS guard (#1572) is about functions;
     *     for a Field the #1928 reference rule applies, with its JS/TS and
     *     C/C++ family exemptions;
     *   - a bare C call (`socket(...)`, a function-pointer parameter
     *     `want(x)`): a bare C name is never a struct member;
     *   - a C or C++ member call (`cb.close(ctx)`, `text.size()`): the type of
     *     the object decides which struct's member is called, never the
     *     member name alone. The C LSP publishes owners in both modes.
     * A bare C++ call keeps its resolution (a method body reaches its own
     * members without a selector), and so does every other language. */
    if (!target_label || strcmp(target_label, "Field") != 0) {
        return CBM_FIELD_CALL_KEEP;
    }
    if (cbm_suppress_cross_language_ref(caller_lang, target_file_path)) {
        return CBM_FIELD_CALL_DROP;
    }
    if (caller_lang != CBM_LANG_C && caller_lang != CBM_LANG_CPP) {
        return CBM_FIELD_CALL_KEEP;
    }
    if (callee_text && (strchr(callee_text, '.') || strstr(callee_text, "->"))) {
        return CBM_FIELD_CALL_BY_OWNER;
    }
    return caller_lang == CBM_LANG_C ? CBM_FIELD_CALL_DROP : CBM_FIELD_CALL_KEEP;
}

bool cbm_c_arrow_member_call(CBMLanguage caller_lang, const char *callee_text) {
    if (caller_lang != CBM_LANG_C && caller_lang != CBM_LANG_CPP) {
        return false;
    }
    return callee_text != NULL && strstr(callee_text, "->") != NULL;
}

bool cbm_c_member_rule_file(CBMLanguage lang, const char *rel_path) {
    if (lang == CBM_LANG_C) {
        return true;
    }
    if (lang != CBM_LANG_CPP || !rel_path) {
        return false;
    }
    size_t len = strlen(rel_path);
    return len > PAIR_LEN && strcmp(rel_path + len - PAIR_LEN, ".h") == 0;
}

bool cbm_c_member_binds_by_owner(bool is_c, bool is_member_access) {
    /* The member half of `a.b` / `a->b` is not a name in any C scope: only the
     * type of `a` gives `b` a meaning. Handing the bare `b` to the short-name
     * registry bound whichever Field (or function, or variable) was called
     * `b` -- on this repository 9,150 USAGE and 2,810 WRITES edges onto
     * Fields, 3,976 of the USAGE edges on a name several structs share. Such a
     * reference binds through the C LSP's field-owner rows; an object the LSP
     * could not type binds only a member name that is unique in the project
     * (cbm_registry_unique_field_qn), never one of several.
     *
     * C-gated like the Go rule above: a C++ or Objective-C method body
     * reaches its own members without a selector, and their member accesses
     * keep the existing resolution until their LSPs publish owners too. */
    return is_c && is_member_access;
}

bool cbm_java_suppress_call_to_data_member(bool is_java, const char *target_label) {
    /* A Java call expression never names data. `p.x()` is a method invocation
     * whatever `x` spells elsewhere in the tree, so a CALLS edge into a
     * Variable or a Field is a spelling collision and not a call.
     *
     * The bind is reached when the type-aware resolver finds no method to
     * return: a record's accessors are implicit, so `record Point(double x,
     * double y, double z)` declares no `x()` for java_lookup_method to find,
     * and every `p.x()` falls through to the short-name registry — which
     * matches the first `x` anywhere in the project, typically an unrelated
     * class's private field. Measured on a 600-file Java tree (2026-09-22):
     * 278 of 2444 CALLS edges landed on fields that way, and the callers of
     * one four-field class absorbed every record read in the project.
     *
     * Java-gated, like the Go guard above, because the veto is only sound
     * where no callable name can be anything but a method: Kotlin properties
     * hold function values (`val f: () -> Unit; f()`) and C has function
     * pointers, so both legitimately call through data. */
    if (!is_java || !target_label) {
        return false;
    }
    return strcmp(target_label, "Variable") == 0 || strcmp(target_label, "Field") == 0;
}

/* ── Lifecycle ──────────────────────────────────────────────────── */

cbm_registry_t *cbm_registry_new(void) {
    cbm_registry_t *r = calloc(CBM_ALLOC_ONE, sizeof(cbm_registry_t));
    if (!r) {
        return NULL;
    }
    r->exact = cbm_ht_create(CBM_SZ_1K);
    r->by_name = cbm_ht_create(CBM_SZ_512);
    return r;
}

static void free_label(const char *key, void *value, void *ud) {
    (void)ud;
    (void)value; /* interned in the registry's label_pool */
    free((void *)key);
}

static void free_qn_array(const char *key, void *value, void *ud) {
    (void)ud;
    qn_array_t *arr = value;
    if (arr) {
        /* items borrow the exact map's keys — freed there, not here */
        cbm_free(CBM_MEM_CLASS_DYN_ARRAY, arr->is_test);
        cbm_free(CBM_MEM_CLASS_DYN_ARRAY, arr->lang);
        cbm_da_free(arr);
        free(arr);
    }
    free((void *)key);
}

static void swift_owners_free(swift_owners_t *index) {
    if (!index) {
        return;
    }
    cbm_rust_swift_owners_free(index->owners);
    cbm_ht_free(index->by_source_root);
    cbm_ht_free(index->by_manifest_root);
    cbm_ht_free(index->by_target_name);
    cbm_pkg_entries_free(&index->targets);
    cbm_arena_destroy(&index->arena);
    cbm_free(CBM_MEM_CLASS_OTHER, index);
}

void cbm_registry_free(cbm_registry_t *r) {
    if (!r) {
        return;
    }
    /* by_name, script_locals and shared_langs first: they borrow exact's keys. */
    cbm_ht_free(r->script_locals);
    cbm_ht_free(r->shared_langs);
    mori_passed_values_free(r->passed);
    cbm_ht_foreach(r->by_name, free_qn_array, NULL);
    cbm_ht_free(r->by_name);
    swift_owners_free(r->swift_owners);
    cbm_rust_swift_signature_free(r->swift_signatures);
    cbm_ht_foreach(r->exact, free_label, NULL);
    cbm_ht_free(r->exact);
    for (int i = 0; i < r->label_pool_n; i++) {
        free(r->label_pool[i]);
    }
    free(r);
}

/* ── Registration ────────────────────────────────────────────────── */

/* Up to eight languages, each as one byte that is the language plus one. */
typedef uint64_t shared_langs_t;
_Static_assert(sizeof(shared_langs_t) <= sizeof(void *), "the value of a hash table holds it");

void cbm_registry_note_language(cbm_registry_t *r, const char *qualified_name, CBMLanguage lang) {
    const char *owned = r ? cbm_ht_get_key(r->exact, qualified_name) : NULL;
    if (!owned || lang < 0 || lang >= CBM_LANG_COUNT) {
        return; /* an unknown language would fit every caller */
    }
    if (!r->shared_langs && !(r->shared_langs = cbm_ht_create(CBM_SZ_16))) {
        return;
    }
    shared_langs_t langs = (shared_langs_t)(uintptr_t)cbm_ht_get(r->shared_langs, owned);
    int shift = 0;
    while (shift < 64 && (uint8_t)(langs >> shift) != 0) {
        if ((uint8_t)(langs >> shift) == (uint8_t)(lang + SKIP_ONE)) {
            return;
        }
        shift += 8;
    }
    if (shift < 64) {
        langs |= (shared_langs_t)(uint8_t)(lang + SKIP_ONE) << shift;
        cbm_ht_set(r->shared_langs, owned, (void *)(uintptr_t)langs);
    }
}

/* Record `owned_qn` in the by-name bucket for `key`, keeping the bucket's
 * is_test and lang side arrays in step with its entries.
 *
 * No array dedup needed: cbm_registry_add's exact-map check guarantees the QN
 * is new, and it calls this at most once per distinct key. */
static void index_under_name(cbm_registry_t *r, const char *key, const char *owned_qn, bool is_test,
                             CBMLanguage lang) {
    qn_array_t *arr = cbm_ht_get(r->by_name, key);
    if (!arr) {
        arr = calloc(CBM_ALLOC_ONE, sizeof(qn_array_t));
        cbm_ht_set(r->by_name, strdup(key), arr);
    }
    int before = arr->count;
    cbm_da_push(arr, (char *)owned_qn);
    if (arr->count == before) {
        return; /* the name could not be recorded: no verdict to store */
    }
    if (arr->count > arr->is_test_cap) {
        int want = arr->cap > 0 ? arr->cap : arr->count;
        uint8_t *grown =
            cbm_realloc(CBM_MEM_CLASS_DYN_ARRAY, arr->is_test, (size_t)want * sizeof(uint8_t));
        if (grown) {
            arr->is_test = grown;
            uint8_t *grown_lang =
                cbm_realloc(CBM_MEM_CLASS_DYN_ARRAY, arr->lang, (size_t)want * sizeof(uint8_t));
            /* Both side arrays share is_test_cap: on failure it stays below
             * count, and the entry is dropped below. */
            if (grown_lang) {
                arr->lang = grown_lang;
                arr->is_test_cap = want;
            }
        }
    }
    if (arr->count > arr->is_test_cap) {
        /* The verdict can no longer be recomputed from the QN, so an entry
         * without one would be scored as non-test and outrank real code. Drop
         * it instead: one missing candidate beats a wrong winner. The language
         * shares is_test_cap, so the drop covers it as well. */
        arr->count = before;
        cbm_log_warn("registry.verdict_alloc_failed", "key", key);
        return;
    }
    arr->companions += lang == CBM_LANG_KOTLIN && companion_tail(owned_qn);
    arr->is_test[arr->count - SKIP_ONE] = is_test ? 1 : 0;
    arr->lang[arr->count - SKIP_ONE] =
        (uint8_t)(lang >= 0 && lang < CBM_LANG_COUNT ? lang : CBM_LANG_COUNT);
}

static bool registry_label_is_callable(const char *label) {
    return label && (strcmp(label, "Function") == 0 || strcmp(label, "Method") == 0);
}

/* Length of the QN prefix the defs of the caller's file carry: its module QN
 * (cbm_pipeline_fqn_module), minus the trailing `__init__` / `index` segment
 * that symbol QNs drop (pkg/__init__.py defines proj.pkg.f). 0 when there is
 * no module QN or `qualified_name` does not extend that prefix. */
static size_t file_def_prefix_len(const char *module_qn, const char *qualified_name) {
    static const char *const dropped[] = {".__init__", ".index"};
    size_t n = module_qn ? strlen(module_qn) : 0;
    for (size_t i = 0; i < sizeof(dropped) / sizeof(dropped[0]); i++) {
        size_t k = strlen(dropped[i]);
        if (n > k && strcmp(module_qn + n - k, dropped[i]) == 0) {
            n -= k;
            break;
        }
    }
    if (n == 0 || !qualified_name || strncmp(qualified_name, module_qn, n) != 0 ||
        qualified_name[n] != '.') {
        return 0;
    }
    return n;
}

/* Whether `qualified_name` sits inside a def of its OWN file: only prefixes
 * strictly longer than `module_prefix_len` (cbm_pipeline_fqn_symbol_prefix_len
 * of the defining file) count. A package's __init__.py can define a function
 * whose QN equals a submodule's (poetry: layouts/__init__.py `def layout` vs
 * layouts/layout.py), so an unbounded walk read the submodule's classes as
 * that function's locals -- and the answer depended on which file registered
 * first. */
bool cbm_registry_qn_is_function_local(const cbm_registry_t *r, const char *qualified_name,
                                       size_t module_prefix_len) {
    char scope[CBM_SZ_512];
    size_t len = qualified_name ? strlen(qualified_name) : 0;
    size_t floor = module_prefix_len;
    if (!r || floor == 0 || len <= floor || len >= sizeof(scope) || qualified_name[floor] != '.') {
        return false;
    }
    memcpy(scope, qualified_name, len + SKIP_ONE);
    for (char *dot = strrchr(scope, '.'); dot && (size_t)(dot - scope) > floor;
         dot = strrchr(scope, '.')) {
        *dot = '\0';
        if (registry_label_is_callable(cbm_ht_get(r->exact, scope))) {
            return true;
        }
    }
    return false;
}

/* Record `qualified_name` in the exact map. Returns the registry's owned copy
 * of the QN, or NULL when it is already registered or cannot be recorded. */
/* Intern the label (bounded set; linear scan is fine at this size). */
static const char *registry_intern_label(cbm_registry_t *r, const char *label) {
    const char *interned = NULL;
    for (int i = 0; i < r->label_pool_n; i++) {
        if (strcmp(r->label_pool[i], label) == 0) {
            interned = r->label_pool[i];
            break;
        }
    }
    if (!interned && r->label_pool_n < (int)(sizeof(r->label_pool) / sizeof(r->label_pool[0]))) {
        r->label_pool[r->label_pool_n] = strdup(label);
        interned = r->label_pool[r->label_pool_n];
        r->label_pool_n++;
    }
    return interned;
}

static const char *registry_add_exact(cbm_registry_t *r, const char *qualified_name,
                                      const char *label) {
    /* Check for duplicate */
    if (cbm_ht_get(r->exact, qualified_name)) {
        return NULL;
    }
    const char *interned = registry_intern_label(r, label);
    if (!interned) {
        return NULL; /* pool exhausted (cannot happen with sane label sets) */
    }

    /* Store in exact map: QN → interned label. The key is the registry's ONE
     * owned copy of the QN; by_name borrows it (same lifetime) instead
     * of a second strdup — this pair of copies was ~280 MB on the kernel. */
    cbm_ht_set(r->exact, strdup(qualified_name), (void *)interned);
    return cbm_ht_get_key(r->exact, qualified_name);
}

void cbm_registry_add(cbm_registry_t *r, const char *name, const char *qualified_name,
                      const char *label, bool is_test) {
    cbm_registry_add_lang_in_module(r, name, qualified_name, label, CBM_LANG_COUNT, 0, is_test);
}

void cbm_registry_add_lang(cbm_registry_t *r, const char *name, const char *qualified_name,
                           const char *label, CBMLanguage lang, bool is_test) {
    cbm_registry_add_lang_in_module(r, name, qualified_name, label, lang, 0, is_test);
}

/* Python nests defs: a def or class declared in a function body -- a closure,
 * an app factory's route handler, a local class and its methods -- is a local
 * of that function, and its QN extends the function's
 * (proj.mod.create_app.index). No code outside the function can name it, so it
 * stays out of the short-name index: the weak name strategies (unique_name,
 * suffix_match) must not offer django's per-test `class MyModelAdmin` or a
 * decorator's `def wrapper` to a caller in another function or file. The exact
 * map still holds it, for LSP targets and cbm_registry_resolve_lexical. One
 * file's defs register parent first, so the enclosing function is already in
 * the exact map when its locals arrive; the walk never leaves the symbol's own
 * file (`module_prefix_len`, cbm_pipeline_fqn_symbol_prefix_len of the defining
 * file; 0 = no local detection).
 * Gated to Python: probing every prefix of every symbol would cost a kernel
 * index seconds for nothing. */
void cbm_registry_add_lang_in_module(cbm_registry_t *r, const char *name,
                                     const char *qualified_name, const char *label,
                                     CBMLanguage lang, size_t module_prefix_len, bool is_test) {
    if (!r || !qualified_name || !label) {
        return;
    }
    if (lang == CBM_LANG_PYTHON &&
        cbm_registry_qn_is_function_local(r, qualified_name, module_prefix_len)) {
        (void)registry_add_exact(r, qualified_name, label);
        return;
    }
    const char *owned_qn = registry_add_exact(r, qualified_name, label);
    if (!owned_qn) {
        cbm_registry_note_language(r, qualified_name, lang);
        return;
    }

    /* Index the symbol under the QN's last dot segment, and additionally under
     * the name its caller passed when that segment carries a '#' fence.
     *
     * The derived key is the one every language has always used and it stays
     * unconditional, so a grammar whose QNs carry no '#' is byte-identical to
     * before this commit. The second key exists for one shape: a fenced tail is
     * a literal string no bare callee is ever written as. A QN such as
     * "proj.lib.add#cfg(test)" (Rust cfg twins were minted that way until they
     * became variants of one definition) would otherwise be filed under the
     * whole string "add#cfg(test)" — simple_name() has no '#' handling — where
     * no bare `add` callee could reach it.
     *
     * Gating on the fence rather than on the file's language is what makes
     * "unchanged for every other grammar" checkable instead of asserted. Every
     * by-name lookup keys through simple_name(), which splits on '.' and "::"
     * only, so a passed name that differs from the derived key by anything
     * OTHER than a fence is a key no lookup can reach: an HCL block's
     * "resource.aws_instance.web" and a TOML table's "tool.poetry.dependencies"
     * are both already indexed under the tail a reference spells, and adding
     * their dotted form would only widen the bucket the scorer walks.
     *
     * `name` is NULL or empty only for callers that have no symbol name to
     * give; those have the derived key and nothing else.
     *
     * A signature-qualified callable (#2061) is indexed by its bare `name` in
     * place of the derived key, so every overload shares one bucket; any other
     * QN keeps its historical last-segment key. */
    const char *derived = simple_name(qualified_name);
    const char *primary =
        name && cbm_qn_callable_base_len_named(owned_qn, name) < strlen(owned_qn) ? name : derived;
    index_under_name(r, primary, owned_qn, is_test, lang);
    /* '#' is a QN fence; no extractor mints one for a REGISTERED definition
     * today (Rust cfg twins are variants of one plain QN; a C macro's QN ends in
     * "#macro", but Macro is no registry label, so it never gets here). A
     * grammar that starts
     * minting a '#' opts into this second key by doing so, whatever it means by
     * the fence: its symbols become reachable under the passed name as well,
     * and they share that name's bucket with everything else filed under it.
     * The passed name is compared with the key already written: a
     * signature-qualified callable is filed under `name` already, and its
     * capped suffix may carry a '#' of its own. */
    if (name && name[0] && strchr(derived, '#') && strcmp(name, primary) != 0) {
        index_under_name(r, name, owned_qn, is_test, lang);
    }
}

void cbm_registry_set_swift_signature(cbm_registry_t *r, const char *qualified_name,
                                      uint64_t default_mask, uint8_t param_count,
                                      const char *selector) {
    if (!r || !qualified_name) {
        return;
    }
    const char *canonical = cbm_ht_get_key(r->exact, qualified_name);
    if (canonical) {
        cbm_rust_swift_signature_set(&r->swift_signatures, canonical,
                                     cbm_qn_callable_base_len(canonical), default_mask, param_count,
                                     selector);
    }
}

/* A generated member (a Java record's implicit accessor) is a definition the
 * source never spells: no call names it except through its owner's type. The
 * exact map holds it for the LSP targets and the import/same-module lookups,
 * as it holds a Python function's locals; the by-name index does not, so no
 * unique_name / suffix_match / field_type_hint / fuzzy guess can land on it. */
/* Two definitions can share a QN: a Rust field and the method of that name, or
 * two cfg twins. The graph keeps one of them by content (cbm_gbuf_upsert_node),
 * and a repair seeds its registry from the graph, so the entry follows it. */
void cbm_registry_follow_node(cbm_registry_t *r, const cbm_gbuf_node_t *node, CBMLanguage lang) {
    const char *label = r && node ? cbm_registry_label_of(r, node->qualified_name) : NULL;
    if (!label || !cbm_label_is_registry_symbol(node->label)) {
        return;
    }
    const char *owned_qn = cbm_ht_get_key(r->exact, node->qualified_name);
    if (strcmp(label, node->label) != 0) {
        const char *interned = registry_intern_label(r, node->label);
        if (interned) {
            cbm_ht_set(r->exact, owned_qn, (void *)interned);
        }
    }
    qn_array_t *arr = cbm_ht_get(r->by_name, simple_name(owned_qn));
    for (int i = 0; arr && i < arr->count; i++) {
        if (arr->items[i] == owned_qn) {
            arr->is_test[i] = cbm_node_is_test(node) || cbm_is_test_file(node->file_path, lang) ||
                              cbm_registry_test_double_path(node->file_path);
            cbm_registry_note_language(r, owned_qn, (CBMLanguage)arr->lang[i]);
            arr->lang[i] = (uint8_t)(lang >= 0 && lang < CBM_LANG_COUNT ? lang : CBM_LANG_COUNT);
            break;
        }
    }
}

void cbm_registry_add_qn_only(cbm_registry_t *r, const char *qualified_name, const char *label) {
    if (!r || !qualified_name || !label) {
        return;
    }
    (void)registry_add_exact(r, qualified_name, label);
}

bool cbm_def_props_generated(const char *const *extra_props) {
    for (const char *const *kv = extra_props; kv && kv[0] && kv[SKIP_ONE]; kv += PAIR_LEN) {
        if (strcmp(kv[0], CBM_PROP_GENERATED) == 0) {
            return true;
        }
    }
    return false;
}

bool cbm_node_props_generated(const char *properties_json) {
    /* The key as the definition passes write it: "generated":"<value>". */
    return properties_json && strstr(properties_json, "\"" CBM_PROP_GENERATED "\":\"") != NULL;
}

double cbm_call_confidence(const char *target_properties_json, double confidence) {
    bool several = target_properties_json &&
                   strstr(target_properties_json, "\"" CBM_PROP_SEVERAL_IMPLS "\":\"") != NULL;
    return several && confidence > CONF_SUFFIX_MATCH ? CONF_SUFFIX_MATCH : confidence;
}

/* ── Values that script files pass on ────────────────────────────── */

static const char *def_text(const CBMDefinition *def, const char *key) {
    const char **props = def->extra_props;
    return props && props[0] && strcmp(props[0], key) == 0 ? props[SKIP_ONE] : NULL;
}

bool cbm_registry_passed_file(cbm_registry_t *r, const char *project, const char *rel,
                              const CBMFileResult *result) {
    const char *passes_on = NULL;
    const char *qn = NULL;
    for (int i = 0; i < result->defs.count; i++) {
        const CBMDefinition *def = &result->defs.items[i];
        const char *text = def_text(def, CBM_PROP_PASSES_ON);
        if (def->qualified_name && (text || def_text(def, CBM_PROP_MADE_OF))) {
            qn = def->qualified_name;
            passes_on = text ? text : passes_on;
        }
    }
    size_t len = qn ? cbm_pipeline_fqn_symbol_prefix_len(project, rel) : 0;
    if (len == 0 || len > strlen(qn)) {
        return false;
    }
    if (!r->passed) {
        r->passed = mori_passed_values_new();
    }
    mori_passed_values_file(r->passed, qn, len, rel, passes_on);
    for (int i = 0; i < result->defs.count; i++) {
        const CBMDefinition *def = &result->defs.items[i];
        const char *made_of = def_text(def, CBM_PROP_MADE_OF);
        if (def->qualified_name && made_of) {
            mori_passed_values_make(r->passed, def->qualified_name, made_of);
        }
    }
    return true;
}

void cbm_registry_passed_import(cbm_registry_t *r, const char *project, const char *rel,
                                const char *file_qn, const char *local, const char *target_qn,
                                const char *target_label, const char *target_file) {
    size_t len = strlen(target_qn);
    if (!target_label || strcmp(target_label, "Folder") != 0) {
        size_t scope = cbm_pipeline_fqn_symbol_prefix_len(project, target_file);
        len = scope > 0 && scope < len ? scope : len;
    }
    mori_passed_values_import(r->passed, file_qn, cbm_pipeline_fqn_symbol_prefix_len(project, rel),
                              local, target_qn, len, target_file);
}

bool cbm_registry_seed_passed(cbm_registry_t *r, cbm_store_t *store, const char *project) {
    if (!r->passed) {
        r->passed = mori_passed_values_new();
    }
    return mori_passed_values_seed(r->passed, store, project);
}

static const char *passed_label(const void *registry, const char *qn) {
    return cbm_registry_label_of(registry, qn);
}

/* ── Lookup ──────────────────────────────────────────────────────── */

bool cbm_registry_exists(const cbm_registry_t *r, const char *qn) {
    if (!r || !qn) {
        return false;
    }
    return cbm_ht_get(r->exact, qn) != NULL;
}

const char *cbm_registry_label_of(const cbm_registry_t *r, const char *qn) {
    if (!r || !qn) {
        return NULL;
    }
    return cbm_ht_get(r->exact, qn);
}

const char *cbm_registry_value_target(const cbm_registry_t *r, const char *qn) {
    const char *label = cbm_registry_label_of(r, qn);
    if (!label || strcmp(label, "Method") != 0) {
        return qn;
    }
    char twin[CBM_SZ_1K];
    int n = snprintf(twin, sizeof(twin), "%s#field", qn);
    if (n < 0 || (size_t)n >= sizeof(twin)) {
        return qn;
    }
    const char *owned = cbm_ht_get_key(r->exact, twin);
    return owned ? owned : qn;
}

/* Python evaluates a class statement's bases in the namespace of the body
 * that encloses it. For a class nested in a class, a bare base naming a class
 * defined EARLIER in that same class body is that sibling
 * (`class IntegrityError(DatabaseError)` in sqlalchemy's asyncpg adapter),
 * whatever same-named classes the project has elsewhere. A sibling defined
 * later is not bound yet when the base is evaluated. Exact lookups only. */
const char *cbm_registry_resolve_python_class_body_base(const cbm_registry_t *r,
                                                        const cbm_gbuf_t *gb, const char *class_qn,
                                                        const char *base, CBMLanguage lang) {
    if (lang != CBM_LANG_PYTHON || !r || !gb || !class_qn || !base || !base[0] ||
        strchr(base, '.')) {
        return NULL;
    }
    const char *dot = strrchr(class_qn, '.');
    if (!dot || dot == class_qn) {
        return NULL;
    }
    char sibling[CBM_SZ_1K];
    int enclosing_len = (int)(dot - class_qn);
    int n = snprintf(sibling, sizeof(sibling), "%.*s", enclosing_len, class_qn);
    if (n < 0 || (size_t)n >= sizeof(sibling) ||
        !cbm_label_is_type_like(cbm_registry_label_of(r, sibling))) {
        return NULL; /* not nested in a class body (module level, or a def) */
    }
    n = snprintf(sibling, sizeof(sibling), "%.*s.%s", enclosing_len, class_qn, base);
    if (n < 0 || (size_t)n >= sizeof(sibling) || strcmp(sibling, class_qn) == 0) {
        return NULL;
    }
    const char *owned = cbm_ht_get_key(r->exact, sibling);
    if (!owned || !cbm_label_is_type_like(cbm_registry_label_of(r, owned))) {
        return NULL;
    }
    const cbm_gbuf_node_t *cls = cbm_gbuf_find_by_qn(gb, class_qn);
    const cbm_gbuf_node_t *sib = cbm_gbuf_find_by_qn(gb, owned);
    if (!cls || !sib || !cls->file_path || !sib->file_path ||
        strcmp(cls->file_path, sib->file_path) != 0 || sib->start_line >= cls->start_line) {
        return NULL;
    }
    return owned;
}

typedef struct {
    char *qn;
    uint8_t is_test;
    uint8_t lang;
} name_entry_t;

static int name_entry_cmp(const void *a, const void *b) {
    return strcmp(((const name_entry_t *)a)->qn, ((const name_entry_t *)b)->qn);
}

static void sort_name(const char *key, void *value, void *userdata) {
    (void)key;
    (void)userdata;
    qn_array_t *arr = value;
    int i = 1;
    while (i < arr->count && strcmp(arr->items[i - 1], arr->items[i]) <= 0) {
        i++;
    }
    name_entry_t *entries = i < arr->count ? malloc((size_t)arr->count * sizeof(*entries)) : NULL;
    if (!entries) {
        return;
    }
    for (i = 0; i < arr->count; i++) {
        entries[i] = (name_entry_t){arr->items[i], arr->is_test[i], arr->lang[i]};
    }
    qsort(entries, (size_t)arr->count, sizeof(*entries), name_entry_cmp);
    for (i = 0; i < arr->count; i++) {
        arr->items[i] = entries[i].qn;
        arr->is_test[i] = entries[i].is_test;
        arr->lang[i] = entries[i].lang;
    }
    free(entries);
}

struct cbm_script_span {
    const char *file; /* where it is written, which can be another file than the node's */
    char *own_file;   /* a copy, if it is another one */
    const char *qn;
    int start;
    int end;
    bool is_function;
    bool is_script;
    bool is_local; /* inside another one; set by script_spans_sort */
};

static bool lang_is_script(CBMLanguage lang) {
    return lang == CBM_LANG_JAVASCRIPT || lang == CBM_LANG_TYPESCRIPT || lang == CBM_LANG_TSX ||
           lang == CBM_LANG_VUE || lang == CBM_LANG_SVELTE;
}

CBMLanguage cbm_path_language(const char *path) {
    const char *slash = strrchr(path, '/');
    return cbm_language_for_filename(slash ? slash + SKIP_ONE : path);
}

bool cbm_path_is_script(const char *path) {
    return lang_is_script(cbm_path_language(path));
}

static void script_span_push(const char *file, int start, int end, void *userdata) {
    cbm_script_spans_t *spans = userdata;
    if (spans->count == spans->cap) {
        int cap = spans->cap ? spans->cap * PAIR_LEN : CBM_SZ_256;
        struct cbm_script_span *grown = realloc(spans->items, (size_t)cap * sizeof(*grown));
        if (!grown) {
            spans->failed = true;
            return;
        }
        spans->items = grown;
        spans->cap = cap;
    }
    const cbm_gbuf_node_t *node = spans->node;
    /* `a.js` beside `a.ts` shares its nodes. The path lives only for this call. */
    char *own_file = NULL;
    if (strcmp(file, node->file_path) != 0) {
        own_file = strdup(file);
        spans->failed |= !own_file;
    }
    spans->items[spans->count++] =
        (struct cbm_script_span){.file = own_file ? own_file : node->file_path,
                                 .own_file = own_file,
                                 .qn = node->qualified_name,
                                 .start = start,
                                 .end = end,
                                 .is_function = strcmp(node->label, "Function") == 0,
                                 .is_script = cbm_path_is_script(file)};
}

void cbm_script_spans_add(cbm_script_spans_t *spans, const cbm_gbuf_t *gbuf,
                          const cbm_gbuf_node_t *node) {
    if (!node->label || !node->file_path || !node->qualified_name || spans->failed ||
        (strcmp(node->label, "Function") != 0 && strcmp(node->label, "Method") != 0)) {
        return;
    }
    int first = spans->count;
    spans->node = node;
    cbm_gbuf_foreach_span(gbuf, node, script_span_push, spans);
    for (int i = first; i < spans->count; i++) {
        if (spans->items[i].is_script) {
            return;
        }
    }
    while (spans->count > first) {
        free(spans->items[--spans->count].own_file);
    }
}

/* By file, then the outer one first. */
static int script_span_cmp(const void *a, const void *b) {
    const struct cbm_script_span *x = a;
    const struct cbm_script_span *y = b;
    int c = strcmp(x->file, y->file);
    if (c == 0) {
        c = (x->start > y->start) - (x->start < y->start);
    }
    return c != 0 ? c : (y->end > x->end) - (y->end < x->end);
}

/* Sort the spans and find the functions inside another one. A function on the
 * first or the last line of another one could stand beside it: not counted. */
static void script_spans_sort(cbm_script_spans_t *spans) {
    if (spans->count == 0) {
        return;
    }
    qsort(spans->items, (size_t)spans->count, sizeof(*spans->items), script_span_cmp);
    const struct cbm_script_span *outer = &spans->items[0];
    for (int i = SKIP_ONE; i < spans->count; i++) {
        struct cbm_script_span *s = &spans->items[i];
        if (strcmp(s->file, outer->file) != 0 || s->end > outer->end) {
            outer = s;
        } else {
            s->is_local =
                s->is_script && s->is_function && s->start > outer->start && s->start < outer->end;
        }
    }
}

CBMHashTable *cbm_script_locals_finish(cbm_script_spans_t *spans) {
    CBMHashTable *locals = spans->failed ? NULL : cbm_ht_create(CBM_SZ_256);
    if (locals) {
        script_spans_sort(spans);
        for (int i = 0; i < spans->count; i++) {
            if (spans->items[i].is_local) {
                cbm_ht_set(locals, spans->items[i].qn, (void *)spans->items[i].qn);
            }
        }
        /* Two functions of a file with one name share a node, and other files can name
         * the one at the top level. */
        for (int i = 0; i < spans->count; i++) {
            if (!spans->items[i].is_local) {
                cbm_ht_delete(locals, spans->items[i].qn);
            }
        }
    }
    for (int i = 0; i < spans->count; i++) {
        free(spans->items[i].own_file);
    }
    free(spans->items);
    *spans = (cbm_script_spans_t){0};
    return locals;
}

typedef struct {
    cbm_script_spans_t spans;
    const cbm_gbuf_t *gbuf;
} script_span_walk_t;

static void script_span_visit(const cbm_gbuf_node_t *node, void *userdata) {
    script_span_walk_t *walk = userdata;
    cbm_script_spans_add(&walk->spans, walk->gbuf, node);
}

CBMHashTable *cbm_script_locals_of_gbuf(const cbm_gbuf_t *gbuf) {
    script_span_walk_t walk = {.gbuf = gbuf};
    if (gbuf) {
        cbm_gbuf_foreach_node(gbuf, script_span_visit, &walk);
    }
    return cbm_script_locals_finish(&walk.spans);
}

static void mark_script_local(const char *key, void *value, void *userdata) {
    (void)value;
    cbm_registry_t *r = userdata;
    const char *owned = cbm_ht_get_key(r->exact, key);
    if (owned) {
        cbm_ht_set(r->script_locals, owned, (void *)owned);
    }
}

void cbm_registry_mark_script_locals(cbm_registry_t *r, const cbm_gbuf_t *gbuf) {
    if (!r) {
        return;
    }
    cbm_ht_free(r->script_locals);
    r->script_locals = NULL;
    CBMHashTable *locals = cbm_script_locals_of_gbuf(gbuf);
    if (locals && cbm_ht_count(locals) > 0) {
        r->script_locals = cbm_ht_create(CBM_SZ_256);
        if (r->script_locals) {
            cbm_ht_foreach(locals, mark_script_local, r);
        }
    }
    cbm_ht_free(locals);
}

/* What follows the first `len` bytes of `scope` in `module_qn`, or NULL if it starts with
 * something else. A hidden folder leaves a second dot in the module of the calling file
 * (`p..site.menu` for `.site/menu.ts`), and none in the names of its functions. */
static const char *after_scope(const char *module_qn, const char *scope, size_t len) {
    for (size_t i = 0; i < len; i++, module_qn++) {
        if (i > 0 && scope[i - 1] == '.' && module_qn[0] == '.') {
            module_qn++;
        }
        if (*module_qn != scope[i]) {
            return NULL;
        }
    }
    return module_qn;
}

/* Does `qn` name a script function that lies inside another function of a file
 * other than the caller's? The function's name follows the module of its file
 * directly. The module of `dir/index.ts` ends in `.index`, the names in it do
 * not (strip_init_or_index in fqn.c). */
static bool script_local_elsewhere(const cbm_registry_t *r, const char *qn, const char *module_qn) {
    if (!r->script_locals || !qn || !cbm_ht_has(r->script_locals, qn)) {
        return false;
    }
    const char *dot = strrchr(qn, '.');
    size_t len = dot ? (size_t)(dot - qn) : 0;
    const char *rest = module_qn ? after_scope(module_qn, qn, len) : NULL;
    return !rest || (rest[0] != '\0' && strcmp(rest, ".index") != 0);
}

bool cbm_registry_script_local_vetoed(const cbm_registry_t *r, const char *module_qn,
                                      const cbm_resolution_t *res) {
    return res->confidence < CONF_SUFFIX_MATCH && weak_short_name_strategy(res->strategy) &&
           script_local_elsewhere(r, res->qualified_name, module_qn);
}

bool cbm_registry_script_local_call_vetoed(const cbm_registry_t *r, const CBMCall *call,
                                           const char *module_qn, const cbm_resolution_t *res) {
    if (call->callee_is_unpacked) {
        return false;
    }
    if (cbm_registry_script_local_vetoed(r, module_qn, res)) {
        return true;
    }
    return !call->callee_is_given && !strchr(call->callee_name, '.') &&
           weak_short_name_strategy(res->strategy) &&
           script_local_elsewhere(r, res->qualified_name, module_qn);
}

/* Several strategies take the first candidate that fits, or look at the first
 * 256. Files arrive in another order in a repair than in a full build. */
void cbm_registry_sort_names(cbm_registry_t *r) {
    if (r) {
        cbm_ht_foreach(r->by_name, sort_name, NULL);
    }
}

int cbm_registry_find_by_name(const cbm_registry_t *r, const char *name, const char ***out,
                              int *count) {
    if (!r || !out || !count) {
        return CBM_NOT_FOUND;
    }
    qn_array_t *arr = cbm_ht_get(r->by_name, name);
    if (arr && arr->count > 0) {
        *out = (const char **)arr->items;
        *count = arr->count;
    } else {
        *out = NULL;
        *count = 0;
    }
    return 0;
}

const char *cbm_registry_unique_field_qn(const cbm_registry_t *r, const char *member_name) {
    /* A member name that exactly one Field in the whole project carries names
     * that Field without any choice being made. This is what an untyped C
     * member access may still bind: the defect in bare-name member resolution
     * was the arbitrary pick among SEVERAL same-named members (kernel: 359,236
     * of the edges a typed-only rule dropped were onto such a unique name).
     * Only Fields are candidates -- a function or variable of the same name
     * can never be what `a.b` means -- and two of them bind nothing. */
    const char **qns = NULL;
    int count = 0;
    if (!member_name || cbm_registry_find_by_name(r, member_name, &qns, &count) != 0 || !qns) {
        return NULL;
    }
    const char *only = NULL;
    for (int i = 0; i < count; i++) {
        const char *label = qns[i] ? cbm_registry_label_of(r, qns[i]) : NULL;
        if (!label || strcmp(label, "Field") != 0) {
            continue;
        }
        if (only) {
            return NULL;
        }
        only = qns[i];
    }
    return only;
}

bool cbm_registry_has_type_named(const cbm_registry_t *r, const char *name) {
    if (!r || !name || !name[0]) {
        return false;
    }
    const char **qns = NULL;
    int count = 0;
    cbm_registry_find_by_name(r, name, &qns, &count);
    for (int i = 0; i < count; i++) {
        if (cbm_label_is_type_like(cbm_registry_label_of(r, qns[i]))) {
            return true;
        }
    }
    return false;
}

int cbm_registry_size(const cbm_registry_t *r) {
    return r ? (int)cbm_ht_count(r->exact) : 0;
}

/* ── Resolution ──────────────────────────────────────────────────── */

/* Callback context for import_map_suffix scan */
/* How well `local.suffix()` fits `qn`, a name below the file that the one value
 * `local` comes from. Such a call says nothing about a class that is not named:
 * `logger.error()` is no proof for `ClickHouseLogger.error` in some file of the
 * same folder, and `schema.parse()` none for `parse` in `schema.test.ts`. */
typedef enum { BELOW_NO, BELOW_ONE_CLASS, BELOW_BESIDE, BELOW_NAMED } below_fit_t;

/* The length of the segment that starts at `part`, without its dot. */
static size_t segment_len(const char *part, const char *end) {
    const char *dot = memchr(part, '.', (size_t)(end - part));
    return (size_t)((dot ? dot : end) - part);
}

/* `media.ts` has its code in `media.web.ts` or `media/index.ios.ts` too. Gives
 * the part of the path after such an ending. */
static const char *skip_platform(const char *part, const char *end) {
    static const char *const names[] = {"web", "ios", "android", "native"};
    const char *at = part;
    if (segment_len(at, end) == strlen("index") && strncmp(at, "index.", strlen("index.")) == 0) {
        at += strlen("index.");
    }
    size_t len = at < end ? segment_len(at, end) : 0;
    for (size_t i = 0; len > 0 && i < sizeof(names) / sizeof(names[0]); i++) {
        if (len == strlen(names[i]) && strncmp(at, names[i], len) == 0) {
            return at[len] == '.' ? at + len + SKIP_ONE : at + len;
        }
    }
    return part;
}

/* Is there a variable `value` beside the symbol that `qn` names up to `end`? */
static bool variable_beside(const cbm_registry_t *r, const char *qn, const char *end,
                            const char *value) {
    char beside[CBM_SZ_512];
    int len = snprintf(beside, sizeof(beside), "%.*s.%s", (int)(end - qn), qn, value);
    const char *label =
        len > 0 && (size_t)len < sizeof(beside) ? cbm_registry_label_of(r, beside) : NULL;
    return label && strcmp(label, "Variable") == 0;
}

/* Is a part of `part` up to `end` called `value`, in any case? */
static bool has_segment(const char *part, const char *end, const char *value) {
    size_t value_len = strlen(value);
    while (part < end) {
        size_t len = segment_len(part, end);
        if (len == value_len && strncasecmp(part, value, len) == 0) {
            return true;
        }
        part += len + SKIP_ONE;
    }
    return false;
}

static below_fit_t one_value_fit(const cbm_registry_t *r, const char *qn, bool is_test,
                                 size_t base_len, const char *value, size_t suffix_len) {
    const char *label = cbm_registry_label_of(r, qn);
    const char *end = qn + strlen(qn) - suffix_len;
    const char *below = qn + base_len;
    /* An index file passes `pick` on from the file of `export const pick = { near }`. */
    if (variable_beside(r, qn, end, value)) {
        return BELOW_BESIDE;
    }
    const char *in_file = skip_platform(below, end);
    /* In a test only what the import names itself counts. */
    if (!is_test) {
        const char *part = below - SKIP_ONE;
        while (part > qn && part[-SKIP_ONE] != '.') {
            part--; /* the last segment of the import itself: `client` in `./client` */
        }
        if (cbm_label_is_type_like(label) || has_segment(part, end, value) ||
            (in_file >= end && in_file > below)) {
            return BELOW_NAMED;
        }
    }
    if (in_file >= end || !label || strcmp(label, "Method") != 0) {
        return BELOW_NO;
    }
    /* A class of the imported file, or of the file of `export const pick = new Act()`. */
    const char *class_dot = end - SKIP_ONE;
    while (*class_dot != '.') {
        class_dot--; /* at the latest the dot before `below` */
    }
    bool one_part = segment_len(in_file, end) == (size_t)(end - in_file);
    return (one_part && !is_test) || variable_beside(r, qn, class_dot, value) ? BELOW_ONE_CLASS
                                                                              : BELOW_NO;
}

/* import_map_suffix fallback: a QN that starts with resolved+"." and ends with
 * "."+suffix. Its last segment equals the last segment of suffix, so probe the
 * by_name index and tail-check the (few) candidates instead of cbm_ht_foreach
 * over the WHOLE exact table — that scan ran per unresolved call and dominated
 * elasticsearch's resolve phase (94% of samples: 700k-entry foreach + strlen per
 * entry). `value`: see imported_value. Then a file or class with this name decides, or
 * the only function beside a variable with this name, or else the only class with the
 * method in the imported file or beside such a variable. */
static cbm_resolution_t resolve_below_import(const cbm_registry_t *r, const char *resolved,
                                             const char *suffix, const char *value) {
    char base[CBM_SZ_512];
    char tail[CBM_SZ_256];
    snprintf(base, sizeof(base), "%s.", resolved);
    snprintf(tail, sizeof(tail), ".%s", suffix);
    size_t base_len = strlen(base);
    size_t tail_len = strlen(tail);
    const qn_array_t *arr = cbm_ht_get(r->by_name, simple_name(suffix));
    const uint8_t *is_test = arr ? qn_test_flags(arr) : NULL;
    const char *only = NULL;
    below_fit_t best = BELOW_NO;
    int count = 0;
    for (int i = 0; arr && i < arr->count && best != BELOW_NAMED; i++) {
        const char *qn = arr->items[i];
        size_t len = strlen(qn);
        if (len < base_len + tail_len || strncmp(qn, base, base_len) != 0 ||
            strcmp(qn + len - tail_len, tail) != 0) {
            continue;
        }
        below_fit_t fit = BELOW_NAMED;
        if (value) {
            fit = one_value_fit(r, qn, is_test[i], base_len, value, tail_len);
        }
        if (fit > best) {
            best = fit;
            only = qn;
            count = 0;
        }
        count += fit == best;
    }
    return only && count == SKIP_ONE
               ? (cbm_resolution_t){only, "import_map_suffix", CONF_IMPORT_MAP_SUFFIX, REG_RESOLVED}
               : empty_result();
}

/* What the import map has for a local name. Prefers the per-file TLS hash
 * cache (O(1)) over the linear scan when available. */
static const char *import_map_value(const char *local, const char **keys, const char **vals,
                                    int map_count) {
    if (_import_map_cache) {
        return (const char *)cbm_ht_get(_import_map_cache, local);
    }
    for (int i = 0; keys && vals && i < map_count; i++) {
        if (strcmp(keys[i], local) == 0) {
            return vals[i];
        }
    }
    return NULL;
}

/* `import paint from './color'` stands for the function `color` there, so that
 * `paint()` finds it. With `export default { color, other }` it is an object of
 * functions of the file: `paint.other` is `other` beside `color`. */
static cbm_resolution_t resolve_beside_default(const cbm_registry_t *r, const char *value,
                                               const char *suffix) {
    const char *leaf = value ? strrchr(value, '.') : NULL;
    size_t leaf_len = leaf ? strlen(leaf) : 0;
    size_t module_len = leaf ? (size_t)(leaf - value) : 0;
    if (!suffix || !suffix[0] || module_len <= leaf_len ||
        strncmp(leaf - leaf_len, leaf, leaf_len) != 0) {
        return empty_result();
    }
    const char *label = cbm_registry_label_of(r, value);
    if (!label || strcmp(label, "Function") != 0) {
        return empty_result();
    }
    char candidate[CBM_SZ_512];
    int len = snprintf(candidate, sizeof(candidate), "%.*s.%s", (int)module_len, value, suffix);
    const char *stored =
        len > 0 && (size_t)len < sizeof(candidate) ? cbm_ht_get_key(r->exact, candidate) : NULL;
    return stored ? (cbm_resolution_t){stored, "import_map", CONF_IMPORT_MAP, REG_RESOLVED}
                  : empty_result();
}

/* Strategy 1: Import map lookup (exact → suffix fallback) */
static cbm_resolution_t resolve_import_map(const cbm_registry_t *r, const char *prefix,
                                           const char *suffix, const char **keys, const char **vals,
                                           int map_count, const char *value) {
    if (!keys || !vals || map_count <= 0) {
        return empty_result();
    }

    const char *resolved = import_map_value(prefix, keys, vals, map_count);
    if (!resolved) {
        return empty_result();
    }

    /* Build candidate: resolved.suffix or resolved.prefix.
     * When the callee has a dot ("pkg.Func"), prefix="pkg" is the import key
     * and suffix="Func" is the function name, so the target QN is
     * resolved.Func. When the callee is bare ("requireAdmin"), prefix IS the
     * function name and suffix is NULL, so the target QN must be
     * resolved.requireAdmin — not just resolved, which would point at the
     * module node and miss the function entirely. */
    /* Direct hit ONLY for suffix-less callees (an aliased direct-symbol
     * import called bare: `from m import f as g; g()` — #875/#979; Yui
     * `import execute as bridge_execute`). With a suffix present
     * (`imported.method()`), returning the bare base here would swallow
     * the suffix and bind the call to the imported symbol's own node
     * (a Variable/Class/module) instead of base.method — exactly the
     * mis-resolution the comment above warns about. That regressed
     * django-scale graphs by ~11K CALLS/TESTS edges (Signal.send calls
     * degraded to edges onto the signal variables themselves). #1000 */
    if (!suffix || !suffix[0]) {
        const char *direct = cbm_ht_get_key(r->exact, resolved);
        if (direct) {
            return (cbm_resolution_t){direct, "import_map", CONF_IMPORT_MAP, REG_RESOLVED};
        }
    }
    char candidate[CBM_SZ_512];
    if (suffix && suffix[0]) {
        snprintf(candidate, sizeof(candidate), "%s.%s", resolved, suffix);
    } else {
        snprintf(candidate, sizeof(candidate), "%s.%s", resolved, prefix);
    }
    /* Use cbm_ht_get_key to get the persistent heap-owned key string */
    const char *stored_key = cbm_ht_get_key(r->exact, candidate);
    if (stored_key) {
        return (cbm_resolution_t){stored_key, "import_map", CONF_IMPORT_MAP, REG_RESOLVED};
    }

    if (!suffix || !suffix[0]) {
        return empty_result();
    }
    return resolve_below_import(r, resolved, suffix, value);
}

/* Exact same-module lookup without ever hashing a truncated candidate. The
 * long path uses the canonical short-name bucket, not heuristic name limits. */
static const char *same_module_candidate(const cbm_registry_t *r, const char *module_qn,
                                         size_t scope_len, const char *name) {
    if (!module_qn || !name)
        return NULL;
    size_t name_len = strlen(name);
    char candidate[CBM_SZ_512];
    if (scope_len < sizeof(candidate) && name_len < sizeof(candidate) - scope_len - 1) {
        memcpy(candidate, module_qn, scope_len);
        candidate[scope_len] = '.';
        memcpy(candidate + scope_len + 1, name, name_len + 1);
        return cbm_ht_get_key(r->exact, candidate);
    }
    qn_array_t *arr = (qn_array_t *)cbm_ht_get(r->by_name, simple_name(name));
    if (!arr)
        return NULL;
    for (int i = 0; i < arr->count; i++) {
        const char *qn = arr->items[i];
        if (!qn)
            continue;
        size_t qn_len = strlen(qn);
        if (qn_len > scope_len && qn_len - scope_len - 1 == name_len &&
            memcmp(qn, module_qn, scope_len) == 0 && qn[scope_len] == '.' &&
            memcmp(qn + scope_len + 1, name, name_len) == 0)
            return qn;
    }
    return NULL;
}

/* Strategy 2: Same-module match. Scoring elsewhere retains the raw file QN. */
static cbm_resolution_t resolve_same_module(const cbm_registry_t *r, const char *callee_name,
                                            const char *suffix, const char *module_qn,
                                            size_t scope_len) {
    const char *stored_key = same_module_candidate(r, module_qn, scope_len, callee_name);
    if (!stored_key && suffix && suffix[0])
        stored_key = same_module_candidate(r, module_qn, scope_len, suffix);
    if (stored_key)
        return (cbm_resolution_t){stored_key, "same_module", CONF_SAME_MODULE, REG_RESOLVED};
    return empty_result();
}

/* Strategy 4: multiple candidates with import filtering. `caller_test`: see
 * best_by_import_distance. */
static cbm_resolution_t resolve_multi_with_imports(const cbm_registry_t *r, const qn_array_t *arr,
                                                   const char *module_qn, const char **import_vals,
                                                   int import_count, bool caller_test) {
    const char *filtered[CBM_SZ_256];
    uint8_t filtered_test[CBM_SZ_256];
    uint8_t filtered_lang[CBM_SZ_256];
    const uint8_t *flags = qn_test_flags(arr);
    const uint8_t *langs = qn_lang_flags(arr);
    int fcount = 0;
    for (int i = 0; i < arr->count && fcount < CBM_SZ_256; i++) {
        if (is_import_reachable(arr->items[i], import_vals, import_count)) {
            filtered_test[fcount] = flags[i];
            filtered_lang[fcount] = langs[i];
            filtered[fcount] = arr->items[i];
            fcount++;
        }
    }
    if (fcount == SKIP_ONE) {
        double conf = candidate_count_penalty(CONF_SUFFIX_MATCH, arr->count);
        return (cbm_resolution_t){filtered[0], "suffix_match", conf, arr->count};
    }
    if (fcount > SKIP_ONE) {
        const char *best = best_by_import_distance(r, filtered, filtered_test, filtered_lang,
                                                   fcount, module_qn, caller_test);
        if (best) {
            double conf = candidate_count_penalty(CONF_SUFFIX_MATCH, fcount);
            return (cbm_resolution_t){best, "suffix_match", conf, fcount};
        }
    }
    /* No import-reachable — use all candidates with penalty */
    const char *best =
        best_by_import_distance(r, (const char **)arr->items, qn_test_flags(arr),
                                qn_lang_flags(arr), arr->count, module_qn, caller_test);
    if (best) {
        double conf = candidate_count_penalty(CONF_SUFFIX_MATCH * REG_HALF_PENALTY, arr->count);
        return (cbm_resolution_t){best, "suffix_match", conf, arr->count};
    }
    return empty_result();
}

/* Confidence for a full qualified-tail match (Strategy 3.5). A package- or
 * namespace-qualified callee that uniquely matches one candidate's full tail is
 * as trustworthy as a same-module hit. */
#define CONF_QUALIFIED_SUFFIX 0.90

/* When a callee is package/namespace-qualified (Foo::Bar::sub or Foo.Bar.sub),
 * disambiguate among same-simple-name candidates by matching the FULL qualified
 * tail against each candidate QN at a segment boundary. Returns the sole
 * candidate whose QN equals or ends with ".<dotted-callee>", or NULL when zero
 * or several candidates match (the caller then falls back to bare-name scoring).
 *
 * Fixes qualified cross-file calls collapsing onto one namespace when the bare
 * symbol name is defined in several — e.g. Perl's Foo::Bar::run and Foo::Baz::run
 * both reduce to "run", so the bare-name scorer would route every caller to a
 * single winner. Language agnostic: callees with no separator return NULL and
 * leave behavior unchanged. */
static const char *qualified_suffix_match(const qn_array_t *arr, const char *callee_name) {
    /* Normalize "::" → "." so the tail composes with dotted candidate QNs. */
    char dotted[CBM_SZ_512];
    size_t w = 0;
    for (const char *s = callee_name; *s && w + SKIP_ONE < sizeof(dotted);) {
        if (s[0] == ':' && s[1] == ':') {
            dotted[w++] = '.';
            s += 2;
        } else {
            dotted[w++] = *s++;
        }
    }
    dotted[w] = '\0';
    /* Must be qualified (contain a '.') — a bare name matches every candidate
     * and carries no disambiguating signal. */
    if (!strchr(dotted, '.')) {
        return NULL;
    }
    const char *match = NULL;
    for (int i = 0; i < arr->count; i++) {
        const char *qn = arr->items[i];
        size_t qlen = strlen(qn);
        if (qlen < w) {
            continue;
        }
        const char *tail = qn + (qlen - w);
        if (strcmp(tail, dotted) != 0) {
            continue;
        }
        /* Segment boundary: tail is the whole QN or is preceded by '.'. */
        if (tail != qn && tail[-1] != '.') {
            continue;
        }
        if (match) {
            return NULL; /* ambiguous — more than one qualified tail matches */
        }
        match = qn;
    }
    return match;
}

/* True when the first segment of the dotted chain `dotted` is one of C#'s
 * built-in type keywords (int, string, bool, ...; nint and nuint since C# 9).
 * Closed list: these words are grammar, not a naming heuristic. `dynamic` is
 * not on it: the type has no static members, so `dynamic.X` is a variable
 * named `dynamic` and stays an ordinary lower-case value root. */
static bool cs_type_keyword_root(const char *dotted) {
    static const char *const keywords[] = {
        "bool",  "byte",   "char",  "decimal", "double", "float", "int",   "long",   "nint",
        "nuint", "object", "sbyte", "short",   "string", "uint",  "ulong", "ushort", "void",
    };
    const char *dot = strchr(dotted, '.');
    size_t len = dot ? (size_t)(dot - dotted) : strlen(dotted);
    for (size_t i = 0; i < sizeof(keywords) / sizeof(keywords[0]); i++) {
        if (strlen(keywords[i]) == len && strncmp(dotted, keywords[i], len) == 0) {
            return true;
        }
    }
    return false;
}

/* A dotted callee whose FIRST segment starts upper-case names a type — URLSession,
 * Calendar, JSONEncoder. That receiver chain is evidence the bare-name scorers
 * throw away, and throwing it away binds Foundation's URLSession.shared.data to
 * a project's own PickedFile.data: high confidence, and nothing in the graph
 * shows it is wrong. Require instead that the candidate's own parent segment
 * appears somewhere in the chain. Calendar.utcGregorian.startOfDayUTC resolving
 * to AuthDTOs.Calendar.startOfDayUTC passes, because Calendar is in the chain.
 *
 * Only an upper-case first segment is guarded here. A lower-case root names a
 * value (vm.load, http.Get, os.path.join) whose declared type the chain does
 * not show, so the chain proves nothing there and the call passes through
 * unchanged; on the CALLS path value_receiver_blind judges it instead. A
 * callee with no separator passes through as well.
 *
 * One exception, for C# CALLS only (#2121): C# spells its built-in types as
 * lower-case keywords, so in `int.TryParse` or `string.Join` the root names a
 * type and gets the same check (cs_type_keyword_root). `lang` is the calling
 * file's language on the CALLS path (cbm_registry_resolve_call_lang) and
 * CBM_LANG_COUNT on every other resolve. In Python, JS or Go these words are
 * ordinary identifiers, so a variable named `object` stays a value root there.
 *
 * Otherwise language agnostic by design: every language that writes receiver
 * chains gains the same protection. */
static bool receiver_chain_admits(const char *callee_name, const char *candidate_qn,
                                  CBMLanguage lang) {
    /* Normalize "::" -> "." so the chain composes with dotted candidate QNs,
     * the same way qualified_suffix_match does. */
    char dotted[CBM_SZ_512];
    size_t w = 0;
    for (const char *s = callee_name; *s && w + SKIP_ONE < sizeof(dotted);) {
        if (s[0] == ':' && s[1] == ':') {
            dotted[w++] = '.';
            s += 2;
        } else {
            dotted[w++] = *s++;
        }
    }
    dotted[w] = '\0';

    const char *last_dot = strrchr(dotted, '.');
    if (!last_dot) {
        return true; /* bare name — no receiver chain to judge */
    }
    if ((dotted[0] < 'A' || dotted[0] > 'Z') &&
        !(lang == CBM_LANG_CSHARP && cs_type_keyword_root(dotted))) {
        return true; /* lower-case root names a value, not a type */
    }
    /* A name written in capitals with underscores is a constant holding a
     * value, not a type: ISO_4217_URL.lower is a string's own method. JSON and
     * URL carry no underscore and stay guarded. */
    int has_underscore = 0;
    int all_caps = 1;
    for (size_t i = 0; i < w && dotted[i] != '.'; i++) {
        if (dotted[i] == '_') {
            has_underscore = 1;
        } else if (dotted[i] >= 'a' && dotted[i] <= 'z') {
            all_caps = 0;
            break;
        }
    }
    if (all_caps && has_underscore) {
        return true;
    }

    /* The candidate's ancestry: every segment before its final name. */
    const char *cand_last = strrchr(candidate_qn, '.');
    if (!cand_last || cand_last == candidate_qn) {
        return true; /* top-level candidate — no ancestry to look for */
    }

    /* Walk the chain — every segment before the final callee name. A trailing
     * "()" is dropped so JSONEncoder().encode reads as JSONEncoder. A chain
     * segment admits the candidate when it names ANY segment of the candidate's
     * ancestry, not only the immediate parent: Settings.builder().putList binds
     * settings.Settings.Builder.putList because Settings owns Builder, and
     * RequestOptions.DEFAULT.toBuilder().setWarningsHandler binds
     * RequestOptions.Builder.setWarningsHandler the same way. Measured on
     * elastic/elasticsearch: the parent-only rule refused 9,473 unique-name
     * calls, most of them exactly these factory chains into a nested Builder.
     * A foreign root still finds nothing in the ancestry — Base64.getEncoder
     * does not admit DocOffsetsCodec.getEncoder, URLSession.shared.data does
     * not admit PickedFile.data — so the #1893 refusals hold. */
    for (const char *seg = dotted; seg < last_dot;) {
        const char *end = strchr(seg, '.');
        size_t len = (size_t)(end - seg);
        if (len >= 2 && seg[len - 2] == '(' && seg[len - 1] == ')') {
            len -= 2; /* an empty "()" — JSONEncoder().encode names JSONEncoder */
        }
        for (const char *anc = candidate_qn; anc < cand_last;) {
            const char *anc_end = strchr(anc, '.');
            size_t anc_len = (size_t)(anc_end - anc);
            if (anc_len == len && len > 0 && strncmp(seg, anc, len) == 0) {
                return true;
            }
            anc = anc_end + SKIP_ONE;
        }
        seg = end + SKIP_ONE;
    }
    return false;
}

/* A receiver ROOT that is the calling object or its class hierarchy: a call
 * through it names a member the caller's own class defines or inherits, so
 * its receiver is not unknown. `this_` and `_this` are the local aliases of
 * `this` generated protobuf code and compiled JavaScript use. Lower-case
 * spellings only; an upper-case root (Self, Me, MyBase) stays with
 * receiver_chain_admits as before. */
static bool self_receiver_root(const char *root, size_t len) {
    static const char *const roots[] = {"this",  "self",  "cls",   "super", "base",
                                        "$this", "$self", "this_", "_this"};
    for (size_t i = 0; i < sizeof(roots) / sizeof(roots[0]); i++) {
        if (strlen(roots[i]) == len && strncmp(root, roots[i], len) == 0) {
            return true;
        }
    }
    static const char labelled[] = "this@"; /* Kotlin's this@Outer */
    return len > sizeof(labelled) - SKIP_ONE && strncmp(root, labelled, sizeof(labelled) - 1) == 0;
}

static bool ascii_is_upper(char c) {
    return c >= 'A' && c <= 'Z';
}

static char ascii_upper(char c) {
    return c >= 'a' && c <= 'z' ? (char)(c - ('a' - 'A')) : c;
}

static bool ascii_is_space(char c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r';
}

/* One receiver-chain segment, normalized for naming: surrounding whitespace,
 * a constructor's `new `, a call's or an index's trailing `(...)` / `[...]`
 * dropped, then a field prefix `_` / `m_` and a trailing number
 * (`context2`). */
typedef struct {
    const char *text;
    size_t len;
} gate_seg_t;

static gate_seg_t gate_segment(const char *seg, size_t len) {
    while (len > 0 && ascii_is_space(seg[0])) {
        seg++;
        len--;
    }
    static const char ctor[] = "new ";
    if (len > sizeof(ctor) - SKIP_ONE && strncmp(seg, ctor, sizeof(ctor) - SKIP_ONE) == 0) {
        seg += sizeof(ctor) - SKIP_ONE;
        len -= sizeof(ctor) - SKIP_ONE;
    }
    for (size_t i = 0; i < len; i++) {
        if (seg[i] == '(' || seg[i] == '[' || seg[i] == '<') {
            len = i;
            break;
        }
    }
    while (len > 0 && ascii_is_space(seg[len - 1])) {
        len--;
    }
    if (len > 0 && (seg[0] == '_' || seg[0] == '$')) {
        seg++;
        len--;
    }
    if (len > 2 && seg[0] == 'm' && seg[1] == '_') {
        seg += 2;
        len -= 2;
    }
    while (len > 1 && seg[len - 1] >= '0' && seg[len - 1] <= '9') {
        len--;
    }
    return (gate_seg_t){seg, len};
}

/* A name split into words at `_` / `-` and at camel-case boundaries:
 * fetchSize -> fetch|size, JSONParser -> JSON|parser, flagd_ui -> flagd|ui,
 * otel_guard -> otel|guard. Compared case-blind, word by word. */
enum { GATE_WORDS_MAX = 16, GATE_WORDS_MIN_CHARS = 3 };

typedef struct {
    const char *at[GATE_WORDS_MAX];
    size_t len[GATE_WORDS_MAX];
    int n;
    size_t chars;
} gate_words_t;

static bool ascii_is_lower_or_digit(char c) {
    return (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9');
}

static bool gate_word_sep(char c) {
    return c == '_' || c == '-' || c == '$';
}

static void gate_words(const char *s, size_t len, gate_words_t *out) {
    out->n = 0;
    out->chars = 0;
    size_t i = 0;
    while (i < len && out->n < GATE_WORDS_MAX) {
        while (i < len && gate_word_sep(s[i])) {
            i++;
        }
        if (i >= len) {
            break;
        }
        size_t start = i++;
        while (i < len && !gate_word_sep(s[i])) {
            bool acronym_end = ascii_is_upper(s[i - 1]) && i + SKIP_ONE < len &&
                               s[i + SKIP_ONE] >= 'a' && s[i + SKIP_ONE] <= 'z';
            if (ascii_is_upper(s[i]) && (ascii_is_lower_or_digit(s[i - 1]) || acronym_end)) {
                break;
            }
            i++;
        }
        out->at[out->n] = s + start;
        out->len[out->n] = i - start;
        out->chars += i - start;
        out->n++;
    }
}

static bool gate_word_eq(const gate_words_t *a, int i, const gate_words_t *b, int j) {
    if (a->len[i] != b->len[j]) {
        return false;
    }
    for (size_t k = 0; k < a->len[i]; k++) {
        if (ascii_upper(a->at[i][k]) != ascii_upper(b->at[j][k])) {
            return false;
        }
    }
    return true;
}

static bool gate_words_equal(const gate_words_t *a, const gate_words_t *b) {
    if (a->n == 0 || a->n != b->n) {
        return false;
    }
    for (int i = 0; i < a->n; i++) {
        if (!gate_word_eq(a, i, b, i)) {
            return false;
        }
    }
    return true;
}

/* `a`'s words appear in order among `b`'s, ending on `b`'s last word:
 * client in Mock|Client, transaction|manager in Transaction|State|Manager. */
static bool gate_words_end_within(const gate_words_t *a, const gate_words_t *b) {
    if (a->n == 0 || a->n > b->n || a->chars < GATE_WORDS_MIN_CHARS ||
        !gate_word_eq(a, a->n - 1, b, b->n - 1)) {
        return false;
    }
    int j = b->n - 2;
    for (int i = a->n - 2; i >= 0; i--) {
        while (j >= 0 && !gate_word_eq(a, i, b, j)) {
            j--;
        }
        if (j < 0) {
            return false;
        }
        j--;
    }
    return true;
}

/* A chain segment names an ancestry segment: the same words (`repo` / Repo,
 * `store` / the store package, `otel_guard` / OtelGuard), or, for a type
 * (upper-case) ancestry segment, the words of one end within the other's
 * (`cleanerManager` / LogCleanerManager, `spyLogManager` / LogManager,
 * `transactionManager` / TransactionStateManager, `client` / MockClient). */
static bool segment_names(gate_seg_t s, const char *anc, size_t anc_len) {
    if (s.len == 0 || anc_len == 0) {
        return false;
    }
    gate_words_t sw;
    gate_words_t aw;
    gate_words(s.text, s.len, &sw);
    gate_words(anc, anc_len, &aw);
    if (gate_words_equal(&sw, &aw)) {
        return true;
    }
    return ascii_is_upper(anc[0]) &&
           (gate_words_end_within(&sw, &aw) || gate_words_end_within(&aw, &sw));
}

/* The same words only: a type root (`Scheduler` for the scheduler module,
 * `FlagdUi` for flagd_ui) names its type exactly. */
static bool segment_names_exactly(gate_seg_t s, const char *anc, size_t anc_len) {
    gate_words_t sw;
    gate_words_t aw;
    gate_words(s.text, s.len, &sw);
    gate_words(anc, anc_len, &aw);
    return gate_words_equal(&sw, &aw);
}

/* Calls `visit` on each top-level segment of the receiver chain of
 * `callee_name` (every segment before the final name; dots inside a call's
 * arguments do not split), and on the receiver a mocking call hands in
 * (`verify(consumer).commitAsync`, `when(rlm).fetch`, `doReturn(x).when(log)`:
 * its first argument). Stops and returns true when `visit` does. */
typedef bool (*gate_visit_fn)(gate_seg_t seg, const char *candidate_qn);

static bool gate_visit_segment(const char *seg, size_t len, gate_visit_fn visit,
                               const char *candidate_qn) {
    gate_seg_t s = gate_segment(seg, len);
    if (s.len > 0 && visit(s, candidate_qn)) {
        return true;
    }
    static const char *const mockers[] = {"verify", "when", "spy", "inOrder"};
    for (size_t m = 0; m < sizeof(mockers) / sizeof(mockers[0]); m++) {
        size_t mlen = strlen(mockers[m]);
        if (s.len != mlen || strncmp(s.text, mockers[m], mlen) != 0) {
            continue;
        }
        const char *open = memchr(seg, '(', len);
        if (!open) {
            return false;
        }
        const char *arg = open + SKIP_ONE;
        const char *end = arg;
        while (end < seg + len && *end != ',' && *end != ')' && *end != '(') {
            end++;
        }
        gate_seg_t a = gate_segment(arg, (size_t)(end - arg));
        return a.len > 0 && visit(a, candidate_qn);
    }
    return false;
}

static bool gate_chain_any(const char *callee_name, gate_visit_fn visit, const char *candidate_qn) {
    const char *seg = callee_name;
    int depth = 0;
    const char *last_top_dot = NULL;
    for (const char *p = callee_name; *p; p++) {
        if (*p == '(' || *p == '[') {
            depth++;
        } else if ((*p == ')' || *p == ']') && depth > 0) {
            depth--;
        } else if (*p == '.' && depth == 0) {
            last_top_dot = p;
        }
    }
    if (!last_top_dot) {
        return false;
    }
    depth = 0;
    for (const char *p = callee_name; p <= last_top_dot; p++) {
        if (*p == '(' || *p == '[') {
            depth++;
        } else if ((*p == ')' || *p == ']') && depth > 0) {
            depth--;
        } else if (*p == '.' && depth == 0) {
            if (gate_visit_segment(seg, (size_t)(p - seg), visit, candidate_qn)) {
                return true;
            }
            seg = p + SKIP_ONE;
        }
    }
    return false;
}

/* Some ancestry segment of `candidate_qn` (everything before its final name)
 * is named by `seg` (segment_names). */
static bool seg_names_ancestry(gate_seg_t seg, const char *candidate_qn) {
    const char *cand_last = strrchr(candidate_qn, '.');
    if (!cand_last || cand_last == candidate_qn) {
        return false;
    }
    for (const char *anc = candidate_qn; anc < cand_last;) {
        const char *anc_end = strchr(anc, '.');
        if (segment_names(seg, anc, (size_t)(anc_end - anc))) {
            return true;
        }
        anc = anc_end + SKIP_ONE;
    }
    return false;
}

/* As seg_names_ancestry, by segment_names_exactly. */
static bool seg_names_ancestry_exactly(gate_seg_t seg, const char *candidate_qn) {
    const char *cand_last = strrchr(candidate_qn, '.');
    if (!cand_last || cand_last == candidate_qn) {
        return false;
    }
    for (const char *anc = candidate_qn; anc < cand_last;) {
        const char *anc_end = strchr(anc, '.');
        if (segment_names_exactly(seg, anc, (size_t)(anc_end - anc))) {
            return true;
        }
        anc = anc_end + SKIP_ONE;
    }
    return false;
}

/* The field-type hint's own convention (try_field_type_hint, pass_parallel.c):
 * the candidate's owner -- the segment before its final name -- is the
 * receiver's name capitalized, or that name with an interface `I`. */
static bool seg_is_hint_owner(gate_seg_t seg, const char *candidate_qn) {
    const char *last = strrchr(candidate_qn, '.');
    if (!last || last == candidate_qn) {
        return false;
    }
    const char *owner = last;
    while (owner > candidate_qn && owner[-1] != '.') {
        owner--;
    }
    size_t olen = (size_t)(last - owner);
    if (olen == seg.len + SKIP_ONE && owner[0] == 'I') {
        owner++;
        olen--;
    }
    return olen == seg.len && seg.len > 0 && owner[0] == ascii_upper(seg.text[0]) &&
           strncmp(owner + SKIP_ONE, seg.text + SKIP_ONE, seg.len - SKIP_ONE) == 0;
}

/* The first top-level dot of `callee_name` (not one inside a call's
 * arguments), or NULL. */
static const char *gate_first_dot(const char *callee_name) {
    int depth = 0;
    for (const char *p = callee_name; *p; p++) {
        if (*p == '(' || *p == '[') {
            depth++;
        } else if ((*p == ')' || *p == ']') && depth > 0) {
            depth--;
        } else if (*p == '.' && depth == 0) {
            return p;
        }
    }
    return NULL;
}

/* receiver_chain_admits judges a chain rooted in a TYPE and lets a lower-case
 * root through: `tp.topic`, `vm.load`, `os.path.join` name a value or a module
 * whose type the chain does not show. So on the CALLS path the name alone
 * chose the target of every such member call the LSP had not typed: kafka's
 * `tp.topic()` (a TopicPartition) bound ConsumerRecord.topic, the project's
 * one `topic`, and `new DeleteRecordsPartitionResult().setErrorCode()` a
 * builder of another type. This is the same gate for those calls, a value root
 * or a constructor root (`new X(...)`, whose type the chain does name): the
 * name-only exits (unique_name, suffix_match) bind such a call only on
 * evidence that it means the chosen candidate --
 *   - a chain segment names a segment of its ancestry (segment_names: `repo`
 *     for Repo, `store` for the store package, `cleanerManager` for
 *     LogCleanerManager, `new RaftContext.Builder()` for RaftContext.Builder);
 *   - it lives in the caller's own module (a class beside the caller, a nested
 *     class of its file);
 *   - it is reachable through the file's imports;
 *   - or, in C and C++, the C member resolver decides a call onto a struct
 *     member from the object's type (cbm_call_onto_field_policy), and a
 *     candidate whose owner type the caller's own file declares
 *     (caller_declares_owner) is that type's member.
 * When another candidate is the field-type hint's own pick (its owner is the
 * receiver's name capitalized) the call is left as before, for the parallel
 * resolver to re-pick. Otherwise the guess is refused: a veto, never a
 * re-pick, so a refused call stays unresolved instead of falling to the next
 * name-only candidate. A self receiver (this, self, cls, super, base, $this,
 * $self, this_, _this) is not unknown, and a `::` path (a Rust, C++ or PHP
 * namespace) is not a receiver; both, and a type root, stay with
 * receiver_chain_admits. Every strategy before these exits -- import_map,
 * same_module, qualified_suffix and lsp_* -- is untouched. `lang` is the
 * calling file's language (CALLS path only); a C# keyword root
 * (`int.TryParse`) is a type there. */
/* C and C++: the caller's own file declares the candidate's owner type -- a
 * class re-declared or declared ahead of its use in the calling translation
 * unit (`class Widget { public: int get_id() const; };` above `Widget w(n);
 * w.get_id()`). The C++ resolver types the receiver against that declaration,
 * whose methods have no definition to bind; the candidate is the type's
 * definition elsewhere. */
static bool caller_declares_owner(const cbm_registry_t *r, const char *chosen,
                                  const char *module_qn) {
    const char *last = strrchr(chosen, '.');
    if (!last || !module_qn || !module_qn[0]) {
        return false;
    }
    const char *owner = last;
    while (owner > chosen && owner[-1] != '.') {
        owner--;
    }
    if (owner == chosen || owner == last) {
        return false;
    }
    char qn[CBM_SZ_1K];
    int n = snprintf(qn, sizeof(qn), "%s.%.*s", module_qn, (int)(last - owner), owner);
    if (n < 0 || (size_t)n >= sizeof(qn)) {
        return false;
    }
    return cbm_label_is_type_like(cbm_registry_label_of(r, qn));
}

static bool value_receiver_blind(const cbm_registry_t *r, const qn_array_t *arr,
                                 const char *callee_name, const char *chosen, const char *module_qn,
                                 const char **import_vals, int import_count, CBMLanguage lang) {
    const char *dot = gate_first_dot(callee_name);
    const char *colons = strstr(callee_name, "::");
    if (!dot || (colons && colons < dot)) {
        return false; /* bare name, or a :: path */
    }
    const char *start = callee_name;
    while (ascii_is_space(*start)) {
        start++;
    }
    bool ctor = strncmp(start, "new ", 4) == 0;
    if (!ctor &&
        (ascii_is_upper(start[0]) || (lang == CBM_LANG_CSHARP && cs_type_keyword_root(start)))) {
        return false; /* a type root: receiver_chain_admits */
    }
    gate_seg_t root = gate_segment(start, (size_t)(dot - start));
    if (!ctor && self_receiver_root(root.text, root.len)) {
        return false;
    }
    if (import_count > 0 && is_import_reachable(chosen, import_vals, import_count)) {
        return false;
    }
    size_t mlen = module_qn ? strlen(module_qn) : 0;
    if (mlen > 0 && strncmp(chosen, module_qn, mlen) == 0 && chosen[mlen] == '.') {
        return false;
    }
    if (lang == CBM_LANG_C || lang == CBM_LANG_CPP) {
        const char *label = cbm_registry_label_of(r, chosen);
        if (label && strcmp(label, "Field") == 0) {
            return false; /* CBM_FIELD_CALL_BY_OWNER: the C member resolver decides */
        }
        if (caller_declares_owner(r, chosen, module_qn)) {
            return false;
        }
    }
    if (gate_chain_any(callee_name, seg_names_ancestry, chosen)) {
        return false;
    }
    if (!ctor && lang != CBM_LANG_GO) { /* the hint never runs for Go */
        for (int i = 0; i < arr->count; i++) {
            if (arr->items[i] != chosen && seg_is_hint_owner(root, arr->items[i])) {
                return false;
            }
        }
    }
    return true;
}

/* Where the receiver gate applies, by the calling file's language: an
 * allowlist by measurement. A language is listed only where a hand-read
 * seeded sample of the calls the gate refuses there, on a real corpus, was
 * at least ~85% wrong. GATE_FULL: both its unique_name binds and its
 * suffix_match picks cleared that. GATE_SUFFIX_ONLY: only the suffix_match
 * picks (a choice among same-named candidates by path proximity alone) did,
 * so the language keeps its unique_name binds. Every other language -- the
 * ones measured below the bar (Java, Kotlin, Swift, Ruby, Objective-C), the
 * ones where it refused nothing (C, Dart, and the languages with their own
 * member-call guard after resolution: Python, the JS/TS family, Perl), and
 * every language not measured -- keeps its name-only binds. */
typedef enum { GATE_OFF, GATE_SUFFIX_ONLY, GATE_FULL } gate_scope_t;

static gate_scope_t gate_scope(CBMLanguage lang) {
    switch (lang) {
    case CBM_LANG_GO:
    case CBM_LANG_CPP:
    case CBM_LANG_CSHARP:
    case CBM_LANG_LUA:
    case CBM_LANG_TCL:
    case CBM_LANG_GROOVY:
    case CBM_LANG_ELIXIR:
        return GATE_FULL;
    case CBM_LANG_SCALA:
    case CBM_LANG_RUST:
    case CBM_LANG_PHP:
        return GATE_SUFFIX_ONLY;
    default:
        return GATE_OFF;
    }
}

/* #1897's type check for the one name-only exit it did not cover: the
 * fallback of resolve_multi_with_imports that ranks every candidate when the
 * file's imports reach none (Scala `Future.exception` bound a Variable in a
 * test, then MultiplexedFinagleService.exception). Refused when the chosen
 * candidate's ancestry is not in the chain and no candidate's is by the same
 * words (Elixir's `Scheduler` names the scheduler module) -- when one is, the
 * pick is left for the parallel resolver's field-type hint. */
static bool type_receiver_blind(const qn_array_t *arr, const char *callee_name, const char *chosen,
                                CBMLanguage lang) {
    if (receiver_chain_admits(callee_name, chosen, lang)) {
        return false;
    }
    for (int i = 0; i < arr->count; i++) {
        if (gate_chain_any(callee_name, seg_names_ancestry_exactly, arr->items[i])) {
            return false;
        }
    }
    return true;
}

/* A reference as its file writes it, and what the file imports. */
typedef struct {
    const char *written;
    const char *module_qn;
    const char **import_vals;
    int import_count;
} name_scope_t;

/* Whether `written` is `<class><rest>`, or ends with it behind something else than a name. */
static bool ends_with_member(const char *written, const char *class_name, size_t class_len,
                             const char *rest) {
    size_t len = strlen(written);
    size_t rest_len = strlen(rest);
    if (len < class_len + rest_len) {
        return false;
    }
    const char *at = written + len - class_len - rest_len;
    return strncmp(at, class_name, class_len) == 0 && strcmp(at + class_len, rest) == 0 &&
           (at == written || (!isalnum((unsigned char)at[-1]) && at[-1] != '_'));
}

/* An unnamed companion, or a member of it, has no name that a file sees by itself. A reference
 * means it only in the file of the class, through the class (`Plain.make`,
 * `Plain.Companion.make`), or through an import of exactly this definition. */
static bool companion_in_reach(const char *qn, const name_scope_t *scope) {
    const char *tail = companion_tail(qn);
    if (!tail) {
        return true;
    }
    size_t module_len = scope->module_qn ? strlen(scope->module_qn) : 0;
    if (module_len > 0 && strncmp(qn, scope->module_qn, module_len) == 0 && qn[module_len] == '.') {
        return true;
    }
    size_t class_len = strcspn(tail, ".");
    const char *rest = tail + class_len;
    const char *member = strchr(rest + SKIP_ONE, '.');
    if (ends_with_member(scope->written, tail, class_len, rest) ||
        (member && ends_with_member(scope->written, tail, class_len, member))) {
        return true;
    }
    for (int i = 0; scope->import_vals && i < scope->import_count; i++) {
        /* The QN of the target, or in a parallel run the path as Kotlin writes it. */
        if (scope->import_vals[i] &&
            ends_with_member(scope->import_vals[i], tail, class_len, rest)) {
            return true;
        }
    }
    return false;
}

/* The same-name candidates in reach, on request without the members -- Field and
 * Method nodes -- in `view` (backed by the caller's buffers, at most REG_MAX_CANDIDATES
 * entries). Every entry of a non-empty bucket has its stored verdict and
 * language (index_under_name), and the view carries them over. */
static void candidates_in_reach(const cbm_registry_t *r, const qn_array_t *arr, bool skip_members,
                                const name_scope_t *scope, qn_array_t *view, char **items,
                                uint8_t *is_test, uint8_t *lang) {
    const uint8_t *flags = qn_test_flags(arr);
    const uint8_t *langs = qn_lang_flags(arr);
    int n = 0;
    for (int i = 0; i < arr->count; i++) {
        const char *label = skip_members ? cbm_registry_label_of(r, arr->items[i]) : NULL;
        if ((label && (strcmp(label, "Field") == 0 || strcmp(label, "Method") == 0)) ||
            (arr->companions > 0 && !companion_in_reach(arr->items[i], scope))) {
            continue;
        }
        items[n] = arr->items[i];
        is_test[n] = flags[i];
        lang[n] = langs[i];
        n++;
    }
    *view = (qn_array_t){
        .items = items, .count = n, .cap = n, .is_test = is_test, .is_test_cap = n, .lang = lang};
}

/* Is `qn` a top-level symbol of the caller's file, or a member of one? For
 * `app/index.ts`, whose symbols are `app.name`, `app.other.name` can also be of
 * the file `app/other.ts`. So the owner must be a symbol too. */
static bool declared_in_file(const cbm_registry_t *r, const char *qn, const char *module_qn) {
    size_t len = file_def_prefix_len(module_qn, qn);
    const char *last = strrchr(qn, '.');
    if (len == 0 || last == qn + len) {
        return len != 0;
    }
    char owner[CBM_SZ_512];
    int n = snprintf(owner, sizeof(owner), "%.*s", (int)(last - qn), qn);
    return n > 0 && (size_t)n < sizeof(owner) &&
           !memchr(qn + len + SKIP_ONE, '.', (size_t)(last - qn) - len - SKIP_ONE) &&
           cbm_registry_label_of(r, owner) != NULL;
}

/* Strategies 3.5, 3 and 4 over one same-name candidate set. `lang` reaches
 * receiver_chain_admits and value_receiver_blind only (see there): it is the
 * calling file's language on the CALLS path and CBM_LANG_COUNT on every other
 * resolve. `caller_test` reaches best_by_import_distance only. */
static cbm_resolution_t resolve_name_candidates(const cbm_registry_t *r, const qn_array_t *arr,
                                                const char *callee_name, const char *module_qn,
                                                const char **import_vals, int import_count,
                                                CBMLanguage lang, bool caller_test) {
    gate_scope_t gate = gate_scope(lang);
    /* Strategy 3.5: a qualified callee disambiguates among multiple same-name
     * candidates by full qualified tail, before bare-name scoring collapses
     * them onto a single winner. */
    if (arr->count > 1) {
        const char *q = qualified_suffix_match(arr, callee_name);
        if (q) {
            return (cbm_resolution_t){q, "qualified_suffix", CONF_QUALIFIED_SUFFIX, REG_RESOLVED};
        }
    }

    /* Strategy 3: unique name, judged by the receiver gate only where it is
     * whole (gate_scope). */
    if (arr->count == SKIP_ONE) {
        if (!receiver_chain_admits(callee_name, arr->items[0], lang) ||
            (gate == GATE_FULL &&
             value_receiver_blind(r, arr, callee_name, arr->items[0], module_qn, import_vals,
                                  import_count, lang))) {
            return empty_result();
        }
        double conf = CONF_UNIQUE_NAME;
        /* A mock below an imported folder is not what product code calls. */
        bool mock = same_module_receiver_guard_lang(lang) && !caller_test &&
                    qn_test_flags(arr)[0] && strchr(callee_name, '.');
        if (import_vals && import_count > 0 &&
            (mock || !is_import_reachable(arr->items[0], import_vals, import_count)) &&
            !(same_module_receiver_guard_lang(lang) &&
              declared_in_file(r, arr->items[0], module_qn))) {
            conf *= DEFAULT_CONFIDENCE;
        }
        return (cbm_resolution_t){arr->items[0], "unique_name", conf, REG_RESOLVED};
    }

    /* Strategy 4: multiple candidates */
    if (import_vals && import_count > 0) {
        cbm_resolution_t res =
            resolve_multi_with_imports(r, arr, module_qn, import_vals, import_count, caller_test);
        /* An answer the file's imports do not reach came from the fallback
         * that ranks every candidate: a name-only guess like the exits here,
         * so on the CALLS path it passes the same receiver gates. */
        if (gate != GATE_OFF && res.qualified_name && res.qualified_name[0] &&
            !is_import_reachable(res.qualified_name, import_vals, import_count) &&
            (type_receiver_blind(arr, callee_name, res.qualified_name, lang) ||
             value_receiver_blind(r, arr, callee_name, res.qualified_name, module_qn, import_vals,
                                  import_count, lang))) {
            return empty_result();
        }
        return res;
    }
    const char *best =
        best_by_import_distance(r, (const char **)arr->items, qn_test_flags(arr),
                                qn_lang_flags(arr), arr->count, module_qn, caller_test);
    if (best) {
        if (!receiver_chain_admits(callee_name, best, lang) ||
            (gate != GATE_OFF &&
             value_receiver_blind(r, arr, callee_name, best, module_qn, NULL, 0, lang))) {
            return empty_result();
        }
        double conf = candidate_count_penalty(CONF_SUFFIX_MATCH, arr->count);
        return (cbm_resolution_t){best, "suffix_match", conf, arr->count};
    }
    return empty_result();
}

/* Strategy 3+4: Name lookup + suffix match. skip_members: the callee cannot
 * name a member (a bare C call: C has no methods, and a struct member is only
 * ever reached through its object), so Field and Method nodes do not compete.
 * With a Field in the bucket, a unique header function became a suffix_match
 * that the #725 guard then refused (.h is C++): kernel `put_page(page)`
 * 345 -> 9 callers (2026-10-13 graph audit). Dropping only the Fields made
 * libc `read()` the unique name of a C++ adapter's Method instead. */
static cbm_resolution_t resolve_name_lookup(const cbm_registry_t *r, const char *callee_name,
                                            const char *module_qn, const char **import_vals,
                                            int import_count, bool skip_members, CBMLanguage lang,
                                            bool caller_test) {
    const char *lookup = simple_name(callee_name);
    const qn_array_t *arr = cbm_ht_get(r->by_name, lookup);
    if (!arr || arr->count == 0) {
        return empty_result();
    }
    const name_scope_t scope = {callee_name, module_qn, import_vals, import_count};
    int count = arr->count;
    for (int i = 0; arr->companions > 0 && i < arr->count; i++) {
        count -= !companion_in_reach(arr->items[i], &scope);
    }
    if (count > REG_MAX_CANDIDATES) {
        return empty_result(); /* unresolvably ambiguous — see REG_MAX_CANDIDATES */
    }
    if (skip_members || count < arr->count) {
        qn_array_t view;
        char *view_items[REG_MAX_CANDIDATES];
        uint8_t view_test[REG_MAX_CANDIDATES];
        uint8_t view_lang[REG_MAX_CANDIDATES];
        candidates_in_reach(r, arr, skip_members, &scope, &view, view_items, view_test, view_lang);
        if (view.count == 0) {
            return empty_result();
        }
        return resolve_name_candidates(r, &view, callee_name, module_qn, import_vals, import_count,
                                       lang, caller_test);
    }
    return resolve_name_candidates(r, arr, callee_name, module_qn, import_vals, import_count, lang,
                                   caller_test);
}

/* The strategy chain shared by both public resolve variants (no caching here —
 * cbm_registry_resolve owns the per-file cache). `lang`: see
 * receiver_chain_admits; `caller_test`: see best_by_import_distance. */
static cbm_resolution_t registry_resolve_chain(const cbm_registry_t *r, const char *callee_name,
                                               const char *module_qn, const char **import_map_keys,
                                               const char **import_map_vals, int import_map_count,
                                               size_t scope_len, bool skip_members,
                                               CBMLanguage lang, bool caller_test,
                                               const char *value) {
    /* Split callee at the first path separator: "pkg.Func" → prefix="pkg",
     * suffix="Func".  Rust/C++ use "::" rather than ".", so honor whichever
     * separator appears first ("lib::square" → prefix="lib", suffix="square").
     * Both separators are unambiguous, so handling "::" never affects "."-only
     * callees. */
    char prefix[CBM_SZ_256] = {0};
    const char *suffix = NULL;
    const char *dot = strchr(callee_name, '.');
    const char *colons = strstr(callee_name, "::");
    const char *sep = dot;
    size_t sep_len = SKIP_ONE; /* length of '.' */
    if (colons && (!sep || colons < sep)) {
        sep = colons;
        sep_len = 2; /* length of "::" */
    }
    if (sep) {
        size_t plen = sep - callee_name;
        if (plen >= sizeof(prefix)) {
            plen = sizeof(prefix) - SKIP_ONE;
        }
        memcpy(prefix, callee_name, plen);
        prefix[plen] = '\0';
        suffix = sep + sep_len;
    } else {
        snprintf(prefix, sizeof(prefix), "%s", callee_name);
    }

    /* Strategy 1: import map */
    cbm_resolution_t res = resolve_import_map(r, prefix, suffix, import_map_keys, import_map_vals,
                                              import_map_count, value);
    if (!(res.qualified_name && res.qualified_name[0]) && same_module_receiver_guard_lang(lang)) {
        res = resolve_beside_default(
            r, import_map_value(prefix, import_map_keys, import_map_vals, import_map_count),
            suffix);
    }
    if (!(res.qualified_name && res.qualified_name[0])) {
        /* Strategy 2: same module */
        res = resolve_same_module(r, callee_name, suffix, module_qn, scope_len);
    }
    if (!(res.qualified_name && res.qualified_name[0])) {
        /* Strategy 3+4: name lookup */
        res = resolve_name_lookup(r, callee_name, module_qn, import_map_vals, import_map_count,
                                  skip_members, lang, caller_test);
    }
    return res;
}

/* The recorded language of the registry entry `qn` (the owned key pointer a
 * resolution returns), or CBM_LANG_COUNT when unknown. The by-name bucket is
 * at most REG_MAX_CANDIDATES long whenever a name strategy produced `qn`. */
static CBMLanguage registry_entry_language(const cbm_registry_t *r, const char *qn) {
    const qn_array_t *arr = cbm_ht_get(r->by_name, simple_name(qn));
    if (!arr) {
        return CBM_LANG_COUNT;
    }
    for (int i = 0; i < arr->count; i++) {
        if (arr->items[i] == qn || strcmp(arr->items[i], qn) == 0) {
            return (CBMLanguage)arr->lang[i];
        }
    }
    return CBM_LANG_COUNT;
}

/* Can a caller in this language mean the entry `qn`? `price` of `shop.py` and of
 * `shop.ts` is one entry, so one language that fits is enough. */
static bool registry_entry_fits(const cbm_registry_t *r, CBMLanguage caller_lang, const char *qn) {
    if (cbm_lang_resolution_compatible(caller_lang, registry_entry_language(r, qn))) {
        return true;
    }
    shared_langs_t langs =
        r->shared_langs ? (shared_langs_t)(uintptr_t)cbm_ht_get(r->shared_langs, qn) : 0;
    for (; langs != 0; langs >>= 8) {
        if (cbm_lang_resolution_compatible(caller_lang, (CBMLanguage)((uint8_t)langs - SKIP_ONE))) {
            return true;
        }
    }
    return false;
}

/* The cross-language veto (see cbm_lang_resolution_compatible). A name-only
 * answer carries no import or module evidence, so it only stands when the
 * caller's language can call the target: a JS `app.get` must not bind
 * Python's builtins.dict.get because it is the one "get" in the project.
 * Callers turn a vetoed answer into an EMPTY resolution BEFORE their empty-
 * resolution fallbacks, so route registration / HTTP classification still
 * run. A veto, not a re-pick among the remaining candidates: re-picking
 * promotes the next same-language short-name guess (measured on n8n: +3.1k
 * CALLS, 88% of them jest `describe()` bound to a project method).
 * field_type_hint is included: it re-picks by type-name substring across ALL
 * candidates, language-blind. */
bool cbm_registry_name_guess_vetoed(const cbm_registry_t *r, CBMLanguage caller_lang,
                                    const cbm_resolution_t *res) {
    if (!r || !res || caller_lang < 0 || caller_lang >= CBM_LANG_COUNT || !res->qualified_name ||
        !res->qualified_name[0] || !res->strategy) {
        return false;
    }
    if (strcmp(res->strategy, "unique_name") != 0 && strcmp(res->strategy, "suffix_match") != 0 &&
        strcmp(res->strategy, "qualified_suffix") != 0 &&
        strcmp(res->strategy, "field_type_hint") != 0 &&
        strcmp(res->strategy, "same_module") != 0) {
        return false;
    }
    return !registry_entry_fits(r, caller_lang, res->qualified_name);
}

/* call_lang: the calling file's language for a CALLS resolve, CBM_LANG_COUNT
 * for every other one (see receiver_chain_admits). caller_test: the reference
 * comes from test or test-double code (see best_by_import_distance). */
static cbm_resolution_t registry_resolve_scoped(const cbm_registry_t *r, const char *callee_name,
                                                const char *module_qn, const char **import_map_keys,
                                                const char **import_map_vals, int import_map_count,
                                                size_t scope_len, bool skip_members,
                                                CBMLanguage call_lang, bool caller_test,
                                                const char *value) {
    if (!r || !callee_name) {
        return empty_result();
    }

    /* Per-file cache: same callee_name in N call sites → 1 chain walk
     * + N-1 O(1) hash hits. module_qn is constant per file so the
     * cache key only needs callee_name. Within one file call_lang is
     * either the file's own language (a CALLS resolve, which the receiver
     * gate and the C# keyword rule read) or CBM_LANG_COUNT, so "is it a
     * CALLS resolve" pins it and is all the entry has to record of it
     * beside the C# bit; the caller's test verdict can differ between two
     * functions of one file. */
    bool calls_path = call_lang < CBM_LANG_COUNT;
    bool cs_keywords = call_lang == CBM_LANG_CSHARP;
    resolve_cache_entry_t *cached =
        _resolve_cache ? (resolve_cache_entry_t *)cbm_ht_get(_resolve_cache, callee_name) : NULL;
    if (cached && cached->scope_len == scope_len && cached->skip_members == skip_members &&
        cached->calls_path == calls_path && cached->cs_keywords == cs_keywords &&
        cached->caller_test == caller_test)
        return cached->res;

    cbm_resolution_t res = registry_resolve_chain(r, callee_name, module_qn, import_map_keys,
                                                  import_map_vals, import_map_count, scope_len,
                                                  skip_members, call_lang, caller_test, value);

    /* Data relations (Table/View) are lineage-only registry members: common
     * table names (users, orders, config) collide with code identifiers across
     * every language, so the DEFAULT resolve never returns them — a veto, not a
     * re-route, so a name-collision does not fall through to a weaker strategy.
     * Every consumer (CALLS/USAGE/READS/WRITES/THROWS/handlers/decorators,
     * present and future) is thereby relation-safe by construction. The SQL
     * lineage path opts in via cbm_registry_resolve_lineage. */
    if (res.qualified_name && res.qualified_name[0] &&
        cbm_label_is_relation(cbm_registry_label_of(r, res.qualified_name))) {
        res = empty_result();
    }

    /* Cache the result (including empty — caching the negative answer
     * is just as valuable; same name asks the same question). */
    if (cached) {
        /* Same key, different effective scope: reuse its owned entry/key. */
        cached->res = res;
        cached->scope_len = scope_len;
        cached->skip_members = skip_members;
        cached->calls_path = calls_path;
        cached->cs_keywords = cs_keywords;
        cached->caller_test = caller_test;
    } else if (_resolve_cache) {
        resolve_cache_entry_t *e = (resolve_cache_entry_t *)malloc(sizeof(*e));
        if (e) {
            e->res = res;
            e->scope_len = scope_len;
            e->skip_members = skip_members;
            e->calls_path = calls_path;
            e->cs_keywords = cs_keywords;
            e->caller_test = caller_test;
            char *kdup = strdup(callee_name);
            if (kdup) {
                cbm_ht_set(_resolve_cache, kdup, e);
            } else {
                free(e);
            }
        }
    }
    return res;
}

/* Read labels from the uncapped selector. Types may contain commas in
 * tuples, generic arguments or function types, so only top-level commas split
 * parameters. The type text is used only to recognize a trailing closure. */
typedef struct {
    int parens;
    int brackets;
    int angles;
} swift_parameter_depth_t;

static void swift_parameter_depth_step(swift_parameter_depth_t *depth, char ch, char previous) {
    switch (ch) {
    case '(':
        depth->parens++;
        break;
    case ')':
        if (depth->parens > 0) {
            depth->parens--;
        }
        break;
    case '[':
        depth->brackets++;
        break;
    case ']':
        if (depth->brackets > 0) {
            depth->brackets--;
        }
        break;
    case '<':
        depth->angles++;
        break;
    case '>':
        if (depth->angles > 0 && previous != '=') {
            depth->angles--;
        }
        break;
    default:
        break;
    }
}

static bool swift_type_wraps(const char *start, const char *end) {
    if (*start != '(') {
        return false;
    }
    swift_parameter_depth_t depth = {0};
    bool comma = false;
    for (const char *p = start; p < end; p++) {
        swift_parameter_depth_step(&depth, *p, p == start ? '\0' : p[-SKIP_ONE]);
        if (*p == ')' && depth.parens == 0) {
            return p == end - SKIP_ONE && !comma;
        }
        if (*p == ',' && depth.parens == SKIP_ONE && depth.brackets == 0 && depth.angles == 0) {
            comma = true;
        }
    }
    return false;
}

static bool swift_type_is_closure(const char *start, const char *end) {
    while (start < end) {
        if (end[-SKIP_ONE] == '?') {
            end--;
            continue;
        }
        if (!swift_type_wraps(start, end)) {
            break;
        }
        start++;
        end--;
    }
    swift_parameter_depth_t depth = {0};
    for (const char *p = start; p + SKIP_ONE < end; p++) {
        if (*p == '=' && p[SKIP_ONE] == '>' && depth.parens == 0 && depth.brackets == 0 &&
            depth.angles == 0) {
            return true;
        }
        swift_parameter_depth_step(&depth, *p, p == start ? '\0' : p[-SKIP_ONE]);
    }
    return false;
}

enum { SWIFT_MAX_PARAMETERS = 64, SWIFT_INCOMPATIBLE = -1 };

typedef struct {
    const char *labels[SWIFT_MAX_PARAMETERS];
    size_t label_lens[SWIFT_MAX_PARAMETERS];
    bool closures[SWIFT_MAX_PARAMETERS];
    bool variadics[SWIFT_MAX_PARAMETERS];
    unsigned count;
} swift_parameters_t;

/* Exact match for a later trailing closure's label. NULL and empty labels
 * never match, so a call with no captured label binds nothing by label. */
static bool swift_label_matches(const char *label, const char *want, size_t want_len) {
    return label && label[0] && strlen(label) == want_len && memcmp(label, want, want_len) == 0;
}

/* Whether trailing closure used may bind signature parameter i. The first
 * unlabelled closure skips a default or variadic parameter only if a required
 * parameter precedes the first parameter matching the next trailing label. */
static bool swift_trailing_binds(const swift_signature_t *meta, const CBMCall *call,
                                 const swift_parameters_t *params, unsigned i, unsigned total,
                                 unsigned used) {
    if (used >= total || !params->closures[i]) {
        return false;
    }
    if (used > 0) {
        const char *tl = call->trailing_closure_labels ? call->trailing_closure_labels[used] : NULL;
        return swift_label_matches(tl, params->labels[i], params->label_lens[i]);
    }
    if (!params->variadics[i] && (meta->defaults & (UINT64_C(1) << i)) == 0) {
        return true;
    }
    const char *next_label = total > SKIP_ONE && call->trailing_closure_labels
                                 ? call->trailing_closure_labels[SKIP_ONE]
                                 : NULL;
    for (unsigned j = i + SKIP_ONE; j < params->count; j++) {
        if (swift_label_matches(next_label, params->labels[j], params->label_lens[j])) {
            break;
        }
        if (!params->variadics[j] && (meta->defaults & (UINT64_C(1) << j)) == 0) {
            return false;
        }
    }
    return true;
}

static bool swift_parameter_add(swift_parameters_t *params, const char *entry, const char *end) {
    if (params->count >= SWIFT_MAX_PARAMETERS) {
        return false;
    }
    const char *colon = memchr(entry, ':', (size_t)(end - entry));
    if (!colon) {
        return false;
    }
    unsigned i = params->count;
    params->labels[i] = entry;
    params->label_lens[i] = (size_t)(colon - entry);
    params->variadics[i] = end > colon + SKIP_ONE && end[-SKIP_ONE] == '~';
    const char *type_end = params->variadics[i] ? end - SKIP_ONE : end;
    params->closures[i] = swift_type_is_closure(colon + SKIP_ONE, type_end);
    params->count++;
    return true;
}

/* Declaration requirements distinguish nodes, without proving applicability. */
static size_t swift_generic_prefix_len(const char *sig, size_t n) {
    unsigned depth = 0;
    for (size_t i = 0; i < n; i++) {
        if (sig[i] == '<') {
            depth++;
        } else if (sig[i] == '>' && (i == 0 || sig[i - SKIP_ONE] != '=')) {
            if (depth == 0) {
                return 0;
            }
            if (--depth == 0) {
                return i + SKIP_ONE;
            }
        }
    }
    return 0;
}

/* Split only at top-level commas; preserve the closure/variadic spelling rules. */
static bool swift_parameters_read(const swift_signature_t *meta, swift_parameters_t *params) {
    const char *sig = meta->selector;
    size_t n = cbm_callable_return_offset(sig);
    const size_t async_len = sizeof("async") - SKIP_ONE;
    if (n >= async_len && memcmp(sig + n - async_len, "async", async_len) == 0) {
        n -= async_len;
    }
    /* Declaration generic requirements distinguish nodes, but do not prove
     * applicability. Read only params when selecting compatible candidates. */
    if (n && sig[0] == '<') {
        size_t i = swift_generic_prefix_len(sig, n);
        if (i == 0 || i >= n) {
            return false;
        }
        sig += i;
        n -= i;
    }
    if (n < PAIR_LEN || sig[0] != '(' || sig[n - SKIP_ONE] != ')' || strchr(sig, '#')) {
        return false;
    }
    const char *entry = sig + SKIP_ONE;
    const char *end = sig + n - SKIP_ONE;
    swift_parameter_depth_t depth = {0};
    for (const char *p = entry; p <= end; p++) {
        bool boundary = p == end || (*p == ',' && depth.parens == 0 && depth.brackets == 0 &&
                                     depth.angles == 0);
        if (boundary) {
            if (p > entry && !swift_parameter_add(params, entry, p)) {
                return false;
            }
            entry = p + SKIP_ONE;
            continue;
        }
        char previous = p == entry ? '\0' : p[-SKIP_ONE];
        swift_parameter_depth_step(&depth, *p, previous);
    }
    return params->count == meta->count;
}

static bool swift_argument_label_matches(const swift_parameters_t *params, const CBMCall *call,
                                         unsigned i, int arg) {
    if (arg >= call->arg_count) {
        return false;
    }
    const char *given = call->args[arg].keyword;
    if (!given) {
        given = "_";
    }
    return strlen(given) == params->label_lens[i] &&
           memcmp(given, params->labels[i], params->label_lens[i]) == 0;
}

static int swift_variadic_advance(const CBMCall *call, int arg, bool label_matches) {
    if (!label_matches) {
        return arg;
    }
    arg++;
    while (arg < call->arg_count && !call->args[arg].keyword) {
        arg++;
    }
    return arg;
}

static uint16_t swift_trailing_advance(const swift_parameters_t *params,
                                       const swift_signature_t *meta, const CBMCall *call,
                                       unsigned i, unsigned total, uint16_t states) {
    uint16_t next = 0;
    for (unsigned used = 0; used < total; used++) {
        if ((states & (UINT16_C(1) << used)) &&
            swift_trailing_binds(meta, call, params, i, total, used)) {
            next |= (uint16_t)(UINT16_C(1) << (used + SKIP_ONE));
        }
    }
    return next;
}

static void swift_parameter_advance(const swift_parameters_t *params, const swift_signature_t *meta,
                                    const CBMCall *call, unsigned i, unsigned total, int arg,
                                    uint16_t states, uint16_t *next) {
    uint16_t trailing =
        arg == call->arg_count ? swift_trailing_advance(params, meta, call, i, total, states) : 0;
    if (params->variadics[i] || (meta->defaults & (UINT64_C(1) << i))) {
        /* After explicit arguments, preserve the first eligible trailing
         * binding instead of skipping it to a later one. */
        next[arg] |= states & (uint16_t)~(trailing >> SKIP_ONE);
    }
    if (swift_argument_label_matches(params, call, i, arg)) {
        int end = params->variadics[i] ? swift_variadic_advance(call, arg, true) : arg + SKIP_ONE;
        next[end] |= states;
        if (params->variadics[i] && end == call->arg_count) {
            next[end] |= swift_trailing_advance(params, meta, call, i, total, states);
        }
    }
    next[arg] |= trailing;
}

static bool swift_parameters_match(const swift_parameters_t *params, const swift_signature_t *meta,
                                   const CBMCall *call) {
    /* Preserve the legacy bool as one unlabelled closure for manual callers. */
    unsigned trailing_total = call->trailing_closure_count;
    if (trailing_total == 0 && call->has_trailing_closure) {
        trailing_total = SKIP_ONE;
    }
    /* Each argument cursor retains the reachable trailing-closure counts.
     * A matching label must not greedily consume an earlier default when
     * the same label is needed by a later required parameter. */
    uint16_t states[CBM_MAX_CALL_ARGS + SKIP_ONE] = {SKIP_ONE};
    for (unsigned i = 0; i < params->count; i++) {
        uint16_t next[CBM_MAX_CALL_ARGS + SKIP_ONE] = {0};
        for (int arg = 0; arg <= call->arg_count; arg++) {
            if (!states[arg]) {
                continue;
            }
            swift_parameter_advance(params, meta, call, i, trailing_total, arg, states[arg], next);
        }
        memcpy(states, next, sizeof(states));
    }
    return (states[call->arg_count] & (UINT16_C(1) << trailing_total)) != 0;
}

static bool swift_signature_matches(const swift_signature_t *meta, const CBMCall *call) {
    if (!meta || meta->count == UINT8_MAX || call->arg_count < 0 ||
        call->arg_count > CBM_MAX_CALL_ARGS || (call->arg_count > 0 && !call->args) ||
        call->args_truncated || call->trailing_closure_truncated ||
        call->trailing_closure_count > CBM_MAX_TRAILING_CLOSURES) {
        return false;
    }
    swift_parameters_t params;
    params.count = 0;
    if (!swift_parameters_read(meta, &params)) {
        return false;
    }
    return swift_parameters_match(&params, meta, call);
}

/* Keep receiver choice ahead of general import/name choice. Without a module,
 * this path still uses the deterministic distance tie-break, as before.
 * `match_test` holds the stored test verdict of each of `matches`, and
 * `scratch_test` is the matching scratch, so every filtered list the scorer
 * sees carries its own verdicts. */
static const char *swift_choose_receiver(const cbm_registry_t *r, const char **matches,
                                         const uint8_t *match_test, int matched, const char *name,
                                         const CBMCall *call, const char *module_qn,
                                         const char **import_vals, int import_count,
                                         const char **scratch, uint8_t *scratch_test) {
    if (!strchr(call->callee_name, '.')) {
        return NULL;
    }
    size_t callee_len = strlen(call->callee_name);
    const char **receiver_matches = scratch;
    uint8_t *receiver_test = scratch_test;
    int receiver_count = 0;
    for (int i = 0; i < matched; i++) {
        size_t base = cbm_qn_callable_base_len_named(matches[i], name);
        if (base >= callee_len &&
            memcmp(matches[i] + base - callee_len, call->callee_name, callee_len) == 0 &&
            (base == callee_len || matches[i][base - callee_len - SKIP_ONE] == '.')) {
            receiver_test[receiver_count] = match_test[i];
            receiver_matches[receiver_count++] = matches[i];
        }
    }
    if (receiver_count == 0) {
        return NULL;
    }
    const char **reachable = scratch + matched;
    uint8_t *reachable_test = scratch_test + matched;
    int reachable_count = 0;
    if (import_vals) {
        for (int i = 0; i < receiver_count; i++) {
            if (is_import_reachable(receiver_matches[i], import_vals, import_count)) {
                reachable_test[reachable_count] = receiver_test[i];
                reachable[reachable_count++] = receiver_matches[i];
            }
        }
    }
    const char **preferred = reachable_count > 0 ? reachable : receiver_matches;
    const uint8_t *preferred_test = reachable_count > 0 ? reachable_test : receiver_test;
    int preferred_count = reachable_count > 0 ? reachable_count : receiver_count;
    return best_by_import_distance(r, preferred, preferred_test, NULL, preferred_count, module_qn,
                                   false);
}

static const char *swift_choose_candidate(const cbm_registry_t *r, const char **matches,
                                          const uint8_t *match_test, int matched, const char *name,
                                          const CBMCall *call, const char *module_qn,
                                          const char **import_vals, int import_count,
                                          const char **scratch, uint8_t *scratch_test) {
    const char *chosen =
        swift_choose_receiver(r, matches, match_test, matched, name, call, module_qn, import_vals,
                              import_count, scratch, scratch_test);
    if (chosen) {
        return chosen;
    }
    const char **reachable = scratch;
    uint8_t *reachable_test = scratch_test;
    int reachable_count = 0;
    if (import_vals) {
        for (int i = 0; i < matched; i++) {
            if (is_import_reachable(matches[i], import_vals, import_count)) {
                reachable_test[reachable_count] = match_test[i];
                reachable[reachable_count++] = matches[i];
            }
        }
    }
    if (reachable_count > 0) {
        chosen = module_qn ? best_by_import_distance(r, reachable, reachable_test, NULL,
                                                     reachable_count, module_qn, false)
                           : reachable[0];
    }
    if (!chosen) {
        chosen = module_qn ? best_by_import_distance(r, matches, match_test, NULL, matched,
                                                     module_qn, false)
                           : matches[0];
    }
    return chosen;
}

static int swift_owner_bucket(const cbm_registry_t *r, const CBMCall *call, const char *type_qn,
                              const char *name, const char **out, int out_cap, int found) {
    char base[CBM_SZ_4K];
    int n = snprintf(base, sizeof(base), "%s.%s", type_qn, name);
    if (n < 0 || (size_t)n >= sizeof(base)) {
        return SWIFT_INCOMPATIBLE;
    }
    size_t count = 0;
    const char *const *bucket = cbm_rust_swift_overloads(r->swift_signatures, base, &count);
    for (size_t i = 0; i < count; i++) {
        swift_signature_t meta = cbm_rust_swift_signature_get(r->swift_signatures, bucket[i]);
        if (meta.selector && swift_signature_matches(&meta, call)) {
            if (found == out_cap) {
                return SWIFT_INCOMPATIBLE;
            }
            out[found++] = bucket[i];
        }
    }
    return found;
}

static yyjson_doc *swift_type_properties(const cbm_gbuf_t *graph, const char *qn) {
    const cbm_gbuf_node_t *node = cbm_gbuf_find_by_qn(graph, qn);
    if (!node || !node->properties_json) {
        return NULL;
    }
    return yyjson_read(node->properties_json, strlen(node->properties_json), 0);
}

/* shortcut: files outside literal SwiftPM targets use their source directory,
 * add build-system module maps when other project formats are supported. */
static size_t swift_owner_module_length(const char *file) {
    const char *end = strrchr(file, '/');
    for (const char *part = file; *part;) {
        const char *slash = strchr(part, '/');
        if (!slash) {
            break;
        }
        size_t n = (size_t)(slash - part);
        if (n == strlen("Source") && memcmp(part, "Source", n) == 0) {
            end = slash;
            break;
        }
        if ((n == strlen("Sources") && memcmp(part, "Sources", n) == 0) ||
            (n == strlen("Tests") && memcmp(part, "Tests", n) == 0)) {
            const char *target = strchr(slash + SKIP_ONE, '/');
            if (target) {
                end = target;
            }
            break;
        }
        part = slash + SKIP_ONE;
    }
    return end ? (size_t)(end - file) : 0;
}

static const cbm_pkg_entry_t *swift_owner_target(const swift_owners_t *index, const char *file) {
    char directory[CBM_SZ_4K];
    size_t len = strlen(file);
    if (len >= sizeof(directory)) {
        return NULL;
    }
    memcpy(directory, file, len + SKIP_ONE);
    for (;;) {
        char *slash = strrchr(directory, '/');
        if (slash) {
            *slash = '\0';
        } else {
            directory[0] = '\0';
        }
        const cbm_pkg_entry_t *target = cbm_ht_get(index->by_source_root, directory);
        if (target) {
            return target;
        }
        if (cbm_ht_has(index->by_manifest_root, directory)) {
            return &index->ambiguous_target;
        }
        if (!directory[0]) {
            return NULL;
        }
    }
}

typedef struct {
    const cbm_registry_t *registry;
    swift_owners_t *index;
    bool failed;
} swift_owner_collection_t;

static void swift_owner_collect(const cbm_gbuf_node_t *node, void *userdata) {
    swift_owner_collection_t *collection = userdata;
    const cbm_registry_t *r = collection->registry;
    swift_owners_t *index = collection->index;
    if (collection->failed || !node->properties_json) {
        return;
    }
    const char *qn = cbm_ht_get_key(r->exact, node->qualified_name);
    bool has_signature = qn && cbm_rust_swift_signature_get(r->swift_signatures, qn).selector;
    bool has_owner = node->file_path &&
                     (strstr(node->properties_json, "\"swift_type_path\"") ||
                      strstr(node->properties_json, "\"swift_extension\""));
    if (!has_signature && !has_owner) {
        return;
    }

    yyjson_doc *doc = yyjson_read(node->properties_json, strlen(node->properties_json), 0);
    yyjson_val *props = yyjson_doc_get_root(doc);
    const char *returned = has_signature ? yyjson_get_str(yyjson_obj_get(props, "return_type")) : NULL;
    if (returned && !cbm_rust_swift_owner_add_return(index->owners, qn, returned)) {
        collection->failed = true;
    } else if (has_owner) {
        const char *declaration = yyjson_get_str(yyjson_obj_get(props, "swift_type_path"));
        const char *path = declaration ? declaration
                                       : yyjson_get_str(yyjson_obj_get(props, "swift_extension"));
        if (path) {
            const char *file = node->file_path;
            const cbm_pkg_entry_t *target = swift_owner_target(index, file);
            const char *imports = yyjson_get_str(yyjson_obj_get(props, "swift_imports"));
            size_t module_len = target ? strlen(file) : swift_owner_module_length(file);
            collection->failed =
                !cbm_rust_swift_owner_add(index->owners, node->qualified_name, path,
                                         imports ? imports : "", declaration != NULL, file,
                                         module_len, target ? target->manifest_rel : NULL,
                                         target ? target->pkg_name : NULL);
        }
    }
    yyjson_doc_free(doc);
}

void cbm_registry_build_swift_owners(cbm_registry_t *r, const cbm_gbuf_t *graph,
                                     const char *repo_path, char **excluded_dirs,
                                     int excluded_count) {
    if (!r || !graph) {
        return;
    }
    swift_owners_free(r->swift_owners);
    r->swift_owners = NULL;
    if (!r->swift_signatures) {
        return;
    }
    swift_owners_t *index = cbm_calloc(CBM_MEM_CLASS_OTHER, sizeof(*index));
    if (!index) {
        return;
    }
    cbm_arena_init(&index->arena);
    cbm_pkg_entries_init(&index->targets);
    (void)cbm_pkgmap_scan_swift_targets(repo_path, &index->targets, excluded_dirs, excluded_count);
    index->by_source_root = cbm_ht_create(CBM_SZ_512);
    index->by_manifest_root = cbm_ht_create(CBM_SZ_512);
    index->by_target_name = cbm_ht_create(CBM_SZ_512);
    index->owners = cbm_rust_swift_owners_new();
    if (!index->by_source_root || !index->by_manifest_root || !index->by_target_name ||
        !index->owners) {
        swift_owners_free(index);
        return;
    }
    for (int i = 0; i < index->targets.count; i++) {
        cbm_pkg_entry_t *target = &index->targets.items[i];
        if (target->manifest_rel && !target->pkg_name && target->entry_rel) {
            cbm_ht_set(index->by_manifest_root, target->entry_rel, target);
        }
        if (target->manifest_rel && target->pkg_name && target->entry_rel) {
            const char *module =
                cbm_arena_sprintf(&index->arena, "%s\n%s", target->manifest_rel, target->pkg_name);
            if (module) {
                cbm_ht_set(index->by_target_name, module, target);
            }
            cbm_pkg_entry_t *prior = cbm_ht_get(index->by_source_root, target->entry_rel);
            if (prior && (!prior->pkg_name || strcmp(prior->pkg_name, target->pkg_name) != 0 ||
                          strcmp(prior->manifest_rel, target->manifest_rel) != 0)) {
                cbm_ht_set(index->by_source_root, target->entry_rel, &index->ambiguous_target);
            } else {
                cbm_ht_set(index->by_source_root, target->entry_rel, target);
            }
        }
    }
    swift_owner_collection_t collection = {.registry = r, .index = index};
    cbm_gbuf_foreach_node(graph, swift_owner_collect, &collection);
    /* A failed Rust build may have partial entries and links. */
    if (collection.failed || !cbm_rust_swift_owners_finish(index->owners)) {
        swift_owners_free(index);
        return;
    }
    r->swift_owners = index;
}

static bool swift_module_visible(const swift_owners_t *index, const cbm_pkg_entry_t *target,
                                 const CBMFileResult *file, const swift_owner_t *owner);

static const char *swift_caller_path(const CBMFileResult *file, const cbm_gbuf_t *graph,
                                     const char *module_qn) {
    const cbm_gbuf_node_t *module =
        graph && module_qn ? cbm_gbuf_find_by_qn(graph, module_qn) : NULL;
    if (module && module->file_path) {
        return module->file_path;
    }
    return file && file->defs.count ? file->defs.items[0].file_path : NULL;
}

static bool swift_extension_visible(const swift_owners_t *index, const CBMFileResult *file,
                                    const cbm_gbuf_t *graph, const char *module_qn,
                                    const swift_owner_t *provider) {
    if (provider->declaration || !file ||
        (provider->primary && provider->primary->declaration &&
         strcmp(provider->module, provider->primary->module) == 0)) {
        return true;
    }
    const char *path = swift_caller_path(file, graph, module_qn);
    const cbm_pkg_entry_t *target = path ? swift_owner_target(index, path) : NULL;
    if (path && (!target || !target->pkg_name)) {
        size_t length = target ? strlen(path) : swift_owner_module_length(path);
        if (length == strlen(provider->module) && memcmp(path, provider->module, length) == 0) {
            return true;
        }
    }
    return swift_module_visible(index, target, file, provider);
}

static int swift_owner_candidates(const cbm_registry_t *r, const cbm_gbuf_t *graph,
                                  const CBMFileResult *file, const char *module_qn,
                                  const CBMCall *call, const char *name, const char **out,
                                  int out_cap, const char **owner) {
    const swift_owners_t *index = r->swift_owners;
    const swift_owner_t *type = index ? cbm_rust_swift_owner_by_qn(index->owners, *owner) : NULL;
    if (!type || !type->primary) {
        return swift_owner_bucket(r, call, *owner, name, out, out_cap, 0);
    }
    if (type->primary->declaration) {
        *owner = type->primary->qn;
    }
    int found = 0;
    for (const swift_owner_t *member = type->primary->members; member && found >= 0;
         member = member->next_member) {
        if (swift_extension_visible(r->swift_owners, file, graph, module_qn, member)) {
            found = swift_owner_bucket(r, call, member->qn, name, out, out_cap, found);
        }
    }
    return found;
}

enum { SWIFT_MAX_ANCESTORS = 64 };

static bool swift_receiver_type_text(const char *type, char *out, size_t cap);

static const swift_owner_t *swift_lexical_type(const swift_owners_t *index,
                                               const swift_owner_t *scope, const char *nominal) {
    size_t prefix = strlen(scope->path);
    while (prefix) {
        char key[CBM_SZ_4K];
        int length = snprintf(key, sizeof(key), "%s\n%.*s.%s", scope->module, (int)prefix,
                              scope->path, nominal);
        const swift_owner_t *type = length >= 0 && (size_t)length < sizeof(key)
                                        ? cbm_rust_swift_owner_by_module_path(index->owners, key)
                                        : NULL;
        if (type) {
            return type;
        }
        while (prefix && scope->path[prefix - SKIP_ONE] != '.') {
            prefix--;
        }
        if (prefix) {
            prefix--;
        }
    }
    return NULL;
}

/* A declared type name belongs to the declaration's file, not the caller's. */
static const char *swift_type_in_owner(const cbm_registry_t *r, const char *owner,
                                       const char *type) {
    char nominal[CBM_SZ_4K];
    if (!swift_receiver_type_text(type, nominal, sizeof(nominal))) {
        return NULL;
    }
    swift_owners_t *index = r->swift_owners;
    const swift_owner_t *context = index ? cbm_rust_swift_owner_by_qn(index->owners, owner) : NULL;
    if (!context) {
        return cbm_registry_resolve(r, nominal, owner, NULL, NULL, 0).qualified_name;
    }
    swift_owner_t reference = *context;
    reference.path = nominal;
    const swift_owner_t *resolved = swift_lexical_type(index, context, nominal);
    if (!resolved && context->primary) {
        resolved = swift_lexical_type(index, context->primary, nominal);
    }
    if (!resolved) {
        resolved = cbm_rust_swift_owner_primary(index->owners, &reference, false);
    }
    if (resolved) {
        return resolved->qn;
    }
    char *dot = strchr(nominal, '.');
    if (!dot) {
        return NULL;
    }
    *dot = '\0';
    bool local = strcmp(nominal, context->module_name) == 0;
    if (!local && !cbm_rust_swift_owner_imports(context, nominal)) {
        return NULL;
    }
    reference.path = dot + SKIP_ONE;
    reference.imports = local ? "" : nominal;
    resolved = cbm_rust_swift_owner_primary(index->owners, &reference, !local);
    return resolved ? resolved->qn : NULL;
}

static bool swift_type_seen(const char **types, int count, const char *qn) {
    for (int i = 0; i < count; i++) {
        if (strcmp(types[i], qn) == 0) {
            return true;
        }
    }
    return false;
}

static void swift_parent_types(const cbm_registry_t *r, const cbm_gbuf_t *graph, const char *owner,
                               const char **types, int *count) {
    yyjson_doc *doc = swift_type_properties(graph, owner);
    if (!doc) {
        return;
    }
    yyjson_val *bases = yyjson_obj_get(yyjson_doc_get_root(doc), "base_classes");
    size_t i;
    size_t max;
    yyjson_val *base;
    yyjson_arr_foreach(bases, i, max, base) {
        const char *name = yyjson_get_str(base);
        if (*count == SWIFT_MAX_ANCESTORS) {
            break;
        }
        if (!name) {
            continue;
        }
        const char *parent = swift_type_in_owner(r, owner, name);
        if (parent && !swift_type_seen(types, *count, parent)) {
            types[(*count)++] = parent;
        }
    }
    yyjson_doc_free(doc);
}

static int swift_typed_candidates(const cbm_registry_t *r, const cbm_gbuf_t *graph,
                                  const CBMFileResult *file, const char *module_qn,
                                  const CBMCall *call, const char *type_qn, const char *name,
                                  const char **out, int out_cap) {
    const char *types[SWIFT_MAX_ANCESTORS] = {type_qn};
    int count = SKIP_ONE;
    /* shortcut: visit at most 64 hierarchy types, expand for larger valid hierarchies. */
    for (int i = 0; i < count; i++) {
        const char *owner = types[i];
        int found =
            swift_owner_candidates(r, graph, file, module_qn, call, name, out, out_cap, &owner);
        if (found != 0) {
            return found;
        }
        if (!graph || strcmp(name, "init") == 0 || strcmp(name, "deinit") == 0) {
            break;
        }
        swift_parent_types(r, graph, owner, types, &count);
    }
    return SWIFT_INCOMPATIBLE;
}

enum { SWIFT_NO_TYPE_RECEIVER = -2 };

static const swift_owner_t *swift_target_type(const swift_owners_t *index,
                                              const cbm_pkg_entry_t *target, const char *type) {
    char key[CBM_SZ_4K];
    int n = snprintf(key, sizeof(key), "%s\n%s\n%s", target->manifest_rel, target->pkg_name, type);
    return n >= 0 && (size_t)n < sizeof(key)
               ? cbm_rust_swift_owner_by_module_path(index->owners, key)
               : NULL;
}

static const swift_owner_t *swift_imported_type(const swift_owners_t *index,
                                                const cbm_pkg_entry_t *target,
                                                const CBMFileResult *file, const char *type,
                                                bool *ambiguous) {
    const swift_owner_t *selected = NULL;
    for (int i = 0; i < file->imports.count; i++) {
        const char *name = file->imports.items[i].module_path;
        if (!name) {
            continue;
        }
        size_t length = strcspn(name, ".");
        char key[CBM_SZ_4K];
        int n = snprintf(key, sizeof(key), "%s\n%.*s", target->manifest_rel, (int)length, name);
        const cbm_pkg_entry_t *imported =
            n >= 0 && (size_t)n < sizeof(key) ? cbm_ht_get(index->by_target_name, key) : NULL;
        if (!imported) {
            continue;
        }
        const char *nominal = strncmp(type, name, length) == 0 && type[length] == '.'
                                  ? type + length + SKIP_ONE
                                  : type;
        const swift_owner_t *candidate = swift_target_type(index, imported, nominal);
        if (candidate) {
            *ambiguous =
                *ambiguous || (selected && strcmp(selected->module, candidate->module) != 0);
            selected = candidate;
        }
    }
    return selected;
}

static bool swift_module_visible(const swift_owners_t *index, const cbm_pkg_entry_t *target,
                                 const CBMFileResult *file, const swift_owner_t *owner) {
    if (target && target->pkg_name && owner->manifest &&
        strcmp(owner->manifest, target->manifest_rel) == 0 &&
        strcmp(owner->module_name, target->pkg_name) == 0) {
        return true;
    }
    bool visible = false;
    size_t length = strlen(owner->module_name);
    for (int i = 0; i < file->imports.count; i++) {
        const char *name = file->imports.items[i].module_path;
        visible = visible || (name && length && strncmp(name, owner->module_name, length) == 0 &&
                              (name[length] == '\0' || name[length] == '.'));
    }
    if (!target || !target->pkg_name) {
        return visible;
    }
    char key[CBM_SZ_4K];
    int n = snprintf(key, sizeof(key), "%s\n%s", target->manifest_rel, owner->module_name);
    bool local_module = n >= 0 && (size_t)n < sizeof(key) && cbm_ht_has(index->by_target_name, key);
    if (!visible || (local_module &&
                     (!owner->manifest || strcmp(owner->manifest, target->manifest_rel) != 0))) {
        return false;
    }
    return true;
}

static bool swift_receiver_visible(const swift_owners_t *index, const cbm_pkg_entry_t *target,
                                   const CBMFileResult *file, const swift_owner_t *owner) {
    owner = owner->primary && owner->primary->declaration ? owner->primary : owner;
    return swift_module_visible(index, target, file, owner);
}

/* The global import map has one value per name. SwiftPM packages can each
 * declare Core, so retain the caller's package before choosing its receiver. */
static const char *swift_receiver_qn(const cbm_registry_t *r, const CBMFileResult *file,
                                     const cbm_gbuf_t *graph, const char *type,
                                     const char *module_qn, const char **import_vals,
                                     int import_count) {
    const swift_owners_t *index = r->swift_owners;
    const char *path = swift_caller_path(file, graph, module_qn);
    const cbm_pkg_entry_t *target =
        index && path ? swift_owner_target(r->swift_owners, path) : NULL;
    if (target && target->pkg_name && file) {
        const swift_owner_t *selected = swift_target_type(index, target, type);
        if (selected) {
            return selected->qn;
        }
        bool ambiguous = false;
        selected = swift_imported_type(index, target, file, type, &ambiguous);
        if (ambiguous || selected) {
            return ambiguous ? NULL : selected->qn;
        }
    }
    cbm_resolution_t fallback =
        cbm_registry_resolve(r, type, module_qn, NULL, import_vals, import_count);
    const swift_owner_t *owner =
        index ? cbm_rust_swift_owner_by_qn(index->owners, fallback.qualified_name) : NULL;
    if (owner && target && target->pkg_name && file &&
        !swift_receiver_visible(index, target, file, owner)) {
        return NULL;
    }
    return fallback.qualified_name;
}

static int swift_named_candidates(const cbm_registry_t *r, const cbm_gbuf_t *graph,
                                  const CBMFileResult *file, const CBMCall *call,
                                  const char *module_qn, const char **import_vals, int import_count,
                                  const char **out, int out_cap) {
    const char *dot = strrchr(call->callee_name, '.');
    if (dot && isupper((unsigned char)call->callee_name[0]) &&
        (size_t)(dot - call->callee_name) < CBM_SZ_512) {
        char type[CBM_SZ_512];
        memcpy(type, call->callee_name, (size_t)(dot - call->callee_name));
        type[dot - call->callee_name] = '\0';
        const char *receiver =
            swift_receiver_qn(r, file, graph, type, module_qn, import_vals, import_count);
        if (receiver) {
            return swift_typed_candidates(r, graph, file, module_qn, call, receiver,
                                          simple_name(call->callee_name), out, out_cap);
        }
        return SWIFT_INCOMPATIBLE;
    }
    return SWIFT_NO_TYPE_RECEIVER;
}

int cbm_registry_swift_candidates(const cbm_registry_t *r, const CBMCall *call,
                                  const char *module_qn, const char **import_vals, int import_count,
                                  const char **out, int out_cap) {
    if (!r || !r->swift_signatures || !call || !call->callee_name || !out || out_cap < SKIP_ONE) {
        return 0;
    }
    const char *name = simple_name(call->callee_name);
    int typed = swift_named_candidates(r, NULL, NULL, call, module_qn, import_vals, import_count,
                                       out, out_cap);
    if (typed != SWIFT_NO_TYPE_RECEIVER) {
        return typed;
    }
    qn_array_t *bucket = cbm_ht_get(r->by_name, name);
    if (!bucket) {
        return 0;
    }
    /* Three QN lists (the matches and the choosers' two scratch lists), each
     * with a parallel byte per entry for its stored test verdict, in one block. */
    enum { SWIFT_MATCH_BUFFERS = 3 };
    const size_t slot = sizeof(const char *) + sizeof(uint8_t);
    if ((size_t)bucket->count > SIZE_MAX / slot / SWIFT_MATCH_BUFFERS) {
        return SWIFT_INCOMPATIBLE;
    }
    size_t slots = (size_t)bucket->count * SWIFT_MATCH_BUFFERS;
    const char **matches = cbm_alloc(CBM_MEM_CLASS_OTHER, slots * slot);
    if (!matches) {
        return SWIFT_INCOMPATIBLE;
    }
    uint8_t *match_test = (uint8_t *)(matches + slots);
    const uint8_t *bucket_test = qn_test_flags(bucket);
    int matched = 0;
    bool has_swift = false;
    for (int i = 0; i < bucket->count; i++) {
        const char *qn = bucket->items[i];
        swift_signature_t meta = cbm_rust_swift_signature_get(r->swift_signatures, qn);
        has_swift = has_swift || meta.selector != NULL;
        if (meta.selector && receiver_chain_admits(call->callee_name, qn, CBM_LANG_SWIFT) &&
            swift_signature_matches(&meta, call)) {
            match_test[matched] = bucket_test[i];
            matches[matched++] = qn;
        }
    }
    if (matched == 0) {
        cbm_free(CBM_MEM_CLASS_OTHER, matches);
        return has_swift ? SWIFT_INCOMPATIBLE : 0;
    }
    const char *chosen =
        swift_choose_candidate(r, matches, match_test, matched, name, call, module_qn, import_vals,
                               import_count, matches + bucket->count, match_test + bucket->count);
    if (!chosen) {
        cbm_free(CBM_MEM_CLASS_OTHER, matches);
        return 0;
    }
    size_t chosen_base = cbm_qn_callable_base_len_named(chosen, name);
    int found = 0;
    for (int i = 0; i < matched; i++) {
        size_t base = cbm_qn_callable_base_len_named(matches[i], name);
        if (base == chosen_base && memcmp(matches[i], chosen, base) == 0) {
            if (found == out_cap) {
                cbm_free(CBM_MEM_CLASS_OTHER, matches);
                return SWIFT_INCOMPATIBLE;
            }
            out[found++] = matches[i];
        }
    }
    cbm_free(CBM_MEM_CLASS_OTHER, matches);
    return found;
}

enum { SWIFT_SCOPE_MODULE = 1, SWIFT_SCOPE_CLASS = 2, SWIFT_SCOPE_LOCAL = 3 };
enum { SWIFT_INITIALIZER_BINDINGS = 8 };

typedef struct {
    const CBMTypeAssign *assignment;
    const char *type;
    bool ready;
} swift_inferred_binding_t;

typedef struct {
    swift_inferred_binding_t items[SWIFT_INITIALIZER_BINDINGS];
    unsigned count;
    const CBMTypeAssign *missing;
} swift_binding_work_t;

typedef struct {
    const cbm_registry_t *registry;
    const CBMFileResult *file;
    const cbm_gbuf_t *graph;
    const char *module_qn;
    const char **imports;
    int import_count;
    /* Inferring an initializer's type: a label match is a guess, never a type. */
    bool strict;
} swift_inference_t;

static const char *swift_initializer_type(const swift_inference_t *context,
                                          swift_binding_work_t *work,
                                          const CBMTypeAssign *assignment);
static int swift_candidates_for_file(const swift_inference_t *context, swift_binding_work_t *work,
                                     const CBMCall *call, const char **out, int out_cap);

static int swift_binding_rank(const char *binding, const char *scope, const char *class_qn,
                              const char *module_qn, bool field) {
    if (!field && scope && strcmp(binding, scope) == 0) {
        return SWIFT_SCOPE_LOCAL;
    }
    if (class_qn && strcmp(binding, class_qn) == 0) {
        return SWIFT_SCOPE_CLASS;
    }
    if (!field && module_qn && strcmp(binding, module_qn) == 0) {
        return SWIFT_SCOPE_MODULE;
    }
    return 0;
}

/* A block-local binding names the variable only where it is in scope: after
 * its declaration and inside its block. `var request = try request.make()`
 * reads the parameter on its right-hand side and the new variable after it. */
static int swift_assignment_rank(const CBMTypeAssign *assignment, const char *name,
                                 const CBMCall *call, const char *class_qn, const char *module_qn,
                                 bool field) {
    if (!assignment->var_name || !assignment->enclosing_func_qn ||
        strcmp(assignment->var_name, name) != 0) {
        return 0;
    }
    int rank = swift_binding_rank(assignment->enclosing_func_qn, call->enclosing_func_qn, class_qn,
                                  module_qn, field);
    if (rank == SWIFT_SCOPE_LOCAL && assignment->scope_end_byte &&
        (call->site_start_byte < assignment->decl_end_byte ||
         call->site_start_byte >= assignment->scope_end_byte)) {
        return 0;
    }
    return rank;
}

static int swift_cached_binding(const swift_binding_work_t *work, const CBMTypeAssign *assignment) {
    for (unsigned i = 0; i < work->count; i++) {
        if (work->items[i].assignment == assignment) {
            return (int)i;
        }
    }
    return CBM_NOT_FOUND;
}

static const char *swift_binding_cached_type(swift_binding_work_t *work,
                                             const CBMTypeAssign *assignment) {
    int cached = swift_cached_binding(work, assignment);
    if (cached >= 0 && work->items[cached].ready) {
        return work->items[cached].type;
    }
    if (!work->missing) {
        work->missing = assignment;
    }
    return "";
}

/* Where a receiver's type came from: no binding, a declaration (an annotation
 * or a parameter), a constructor call, or only an initializer whose type was
 * inferred from the call it makes. */
typedef enum {
    SWIFT_ORIGIN_NONE,
    SWIFT_ORIGIN_DECLARED,
    SWIFT_ORIGIN_CONSTRUCTED,
    SWIFT_ORIGIN_INFERRED
} swift_origin_t;

/* Of the block-local bindings in scope at the call, the innermost block's: a
 * local shadows a same-name local of an enclosing block, and a parameter,
 * whose block is its whole function. Zero when no binding records a block. */
static uint32_t swift_innermost_block(const CBMFileResult *file, const char *name,
                                      const CBMCall *call) {
    uint32_t block = 0;
    for (int i = 0; i < file->type_assigns.count; i++) {
        const CBMTypeAssign *a = &file->type_assigns.items[i];
        if (a->scope_end_byte && (!block || a->scope_end_byte < block) &&
            swift_assignment_rank(a, name, call, NULL, NULL, false) == SWIFT_SCOPE_LOCAL) {
            block = a->scope_end_byte;
        }
    }
    return block;
}

/* Conflicting bindings of one block ("") select no same-name method on either
 * type. A binding whose initializer type could not be inferred leaves the
 * receiver unknown (NULL), so the call keeps the label match (#2061). */
static const char *swift_binding_type(const swift_inference_t *context, swift_binding_work_t *work,
                                      const char *name, const CBMCall *call, const char *class_qn,
                                      const char *module_qn, bool field, swift_origin_t *origin) {
    const CBMFileResult *file = context->file;
    int best = 0;
    for (int i = 0; i < file->type_assigns.count; i++) {
        const CBMTypeAssign *a = &file->type_assigns.items[i];
        int rank = swift_assignment_rank(a, name, call, class_qn, module_qn, field);
        if (rank > best) {
            best = rank;
        }
    }
    *origin = best ? SWIFT_ORIGIN_INFERRED : SWIFT_ORIGIN_NONE;
    if (!best) {
        return NULL;
    }
    uint32_t block = best == SWIFT_SCOPE_LOCAL ? swift_innermost_block(file, name, call) : 0;
    const char *type = NULL;
    bool unknown = false;
    for (int i = 0; i < file->type_assigns.count; i++) {
        const CBMTypeAssign *a = &file->type_assigns.items[i];
        if (swift_assignment_rank(a, name, call, class_qn, module_qn, field) != best ||
            (block && a->scope_end_byte && a->scope_end_byte != block)) {
            continue;
        }
        const char *candidate = a->type_name;
        if (candidate) {
            /* A declaration among the bindings decides; else a constructor. */
            if (!a->constructed) {
                *origin = SWIFT_ORIGIN_DECLARED;
            } else if (*origin != SWIFT_ORIGIN_DECLARED) {
                *origin = SWIFT_ORIGIN_CONSTRUCTED;
            }
        } else {
            candidate = swift_binding_cached_type(work, a);
            if (!candidate[0]) {
                unknown = true;
                continue;
            }
        }
        if (type && strcmp(type, candidate) != 0) {
            return "";
        }
        type = candidate;
    }
    return unknown ? NULL : type;
}

static void swift_enclosing_class(const CBMCall *call, char *class_qn) {
    class_qn[0] = '\0';
    if (!call->enclosing_func_qn || strlen(call->enclosing_func_qn) >= CBM_SZ_4K) {
        return;
    }
    size_t n = cbm_qn_callable_base_len(call->enclosing_func_qn);
    memcpy(class_qn, call->enclosing_func_qn, n);
    class_qn[n] = '\0';
    char *dot = strrchr(class_qn, '.');
    if (dot) {
        *dot = '\0';
    }
}

static const char *swift_file_receiver(const swift_inference_t *context, swift_binding_work_t *work,
                                       const CBMCall *call, const char *module_qn, char *expression,
                                       char *class_qn, char **member, swift_origin_t *origin) {
    swift_enclosing_class(call, class_qn);
    *origin = SWIFT_ORIGIN_DECLARED;
    char *dot = strchr(expression, '.');
    *dot = '\0';
    *member = dot + SKIP_ONE;
    if (strcmp(expression, "self") == 0) {
        dot = strchr(*member, '.');
        if (!dot) {
            return class_qn;
        }
        *dot = '\0';
        const char *type =
            swift_binding_type(context, work, *member, call, class_qn, module_qn, true, origin);
        *member = dot + SKIP_ONE;
        return type;
    }
    const char *type =
        swift_binding_type(context, work, expression, call, class_qn, module_qn, false, origin);
    if (*origin == SWIFT_ORIGIN_NONE && isupper((unsigned char)expression[0])) {
        *origin = SWIFT_ORIGIN_DECLARED;
        return expression;
    }
    return type;
}

/* Dots inside arguments do not separate receiver segments. */
static char *swift_after_arguments(char *args) {
    unsigned depth = SKIP_ONE;
    char quote = '\0';
    for (char *p = args + SKIP_ONE; *p; p++) {
        if (*p == '\\' && p[SKIP_ONE]) {
            p++;
        } else if (quote) {
            if (*p == quote) {
                quote = '\0';
            }
        } else if (*p == '"') {
            quote = *p;
        } else if (*p == '(') {
            depth++;
        } else if (*p == ')' && --depth == 0) {
            p++;
            while (isspace((unsigned char)*p)) {
                p++;
            }
            return p;
        }
    }
    return NULL;
}

static const CBMCall *swift_inner_call(const CBMFileResult *file, const CBMCall *call,
                                       size_t prefix) {
    for (int i = 0; i < file->calls.count; i++) {
        const CBMCall *candidate = &file->calls.items[i];
        if (candidate->callee_name && strlen(candidate->callee_name) == prefix &&
            strncmp(candidate->callee_name, call->callee_name, prefix) == 0 &&
            candidate->site_start_byte >= call->site_start_byte &&
            candidate->site_end_byte <= call->site_end_byte) {
            return candidate;
        }
    }
    return NULL;
}

static const char *swift_chain_return_spelling(const cbm_registry_t *r, const char *qn) {
    const char *key = cbm_ht_get_key(r->exact, qn);
    swift_signature_t sig = cbm_rust_swift_signature_get(r->swift_signatures, key);
    const char *signature = sig.selector ? sig.selector : qn;
    size_t offset = cbm_callable_return_offset(signature);
    if (!signature[offset]) {
        signature = qn;
        offset = cbm_callable_return_offset(signature);
    }
    return offset && signature[offset] ? signature + offset + PAIR_LEN : NULL;
}

static const char *swift_chain_return_qn(const cbm_registry_t *r, const char *qn,
                                         const char *receiver, const char *member,
                                         const char *returned) {
    if (strcmp(returned, "Self") == 0) {
        return receiver;
    }
    char owner[CBM_SZ_4K];
    size_t base = cbm_qn_callable_base_len_named(qn, member);
    size_t name_length = strlen(member);
    if (base <= name_length || base - name_length - SKIP_ONE >= sizeof(owner)) {
        return NULL;
    }
    size_t length = base - name_length - SKIP_ONE;
    memcpy(owner, qn, length);
    owner[length] = '\0';
    const swift_owners_t *index = r->swift_owners;
    const char *raw = index ? cbm_rust_swift_owner_return(index->owners, qn) : NULL;
    return swift_type_in_owner(r, owner, raw ? raw : returned);
}

static const char *swift_function_return_type(const swift_inference_t *context, const char *qn,
                                              const char *returned) {
    const cbm_registry_t *r = context->registry;
    swift_owners_t *index = r->swift_owners;
    const cbm_gbuf_node_t *declaration = cbm_gbuf_find_by_qn(context->graph, qn);
    if (!index || !declaration || !declaration->file_path) {
        return NULL;
    }
    const char *raw = cbm_rust_swift_owner_return(index->owners, qn);
    char nominal[CBM_SZ_4K];
    if (!swift_receiver_type_text(raw ? raw : returned, nominal, sizeof(nominal))) {
        return NULL;
    }
    const cbm_pkg_entry_t *target = swift_owner_target(index, declaration->file_path);
    const swift_owner_t *type = NULL;
    if (target && target->pkg_name) {
        type = swift_target_type(index, target, nominal);
    } else if (!target) {
        char key[CBM_SZ_4K];
        size_t length = swift_owner_module_length(declaration->file_path);
        int n =
            snprintf(key, sizeof(key), "%.*s\n%s", (int)length, declaration->file_path, nominal);
        type = n >= 0 && (size_t)n < sizeof(key)
                   ? cbm_rust_swift_owner_by_module_path(index->owners, key)
                   : NULL;
    }
    if (type) {
        return type->qn;
    }
    const char *caller = swift_caller_path(context->file, context->graph, context->module_qn);
    if (caller && strcmp(caller, declaration->file_path) == 0) {
        const char *resolved =
            swift_receiver_qn(r, context->file, context->graph, nominal, context->module_qn,
                              context->imports, context->import_count);
        const swift_owner_t *owner = cbm_rust_swift_owner_by_qn(index->owners, resolved);
        return owner && swift_receiver_visible(index, target, context->file, owner) ? resolved
                                                                                    : NULL;
    }
    return NULL; /* No declaring-file imports are available for a remote free function. */
}

/* `func run<Result>() -> Result`: the callee's own generic parameter names no
 * type, so the value it returns stays unknown (#2061). The QN keeps the
 * declaration's generic clause unless the signature was capped. */
static bool swift_returns_generic_parameter(const char *qn, const char *member,
                                            const char *returned) {
    char nominal[CBM_SZ_4K];
    if (!member || !swift_receiver_type_text(returned, nominal, sizeof(nominal))) {
        return false;
    }
    const char *clause = qn + cbm_qn_callable_base_len_named(qn, member);
    size_t length = clause[0] == '<' ? swift_generic_prefix_len(clause, strlen(clause)) : 0;
    size_t name_length = strlen(nominal);
    unsigned depth = 0;
    for (size_t i = SKIP_ONE; i + SKIP_ONE < length && clause[i] != ';'; i++) {
        bool entry = depth == 0 && (i == SKIP_ONE || clause[i - SKIP_ONE] == ',');
        if (entry && strncmp(clause + i, nominal, name_length) == 0 && clause[i + name_length] &&
            strchr(":,;>", clause[i + name_length])) {
            return true;
        }
        if (clause[i] == '<') {
            depth++;
        } else if (clause[i] == '>' && clause[i - SKIP_ONE] != '=' && depth) {
            depth--;
        }
    }
    return false;
}

static const char *swift_candidates_return_type(const swift_inference_t *context, int count,
                                                const char **out, const char *receiver,
                                                const char *member) {
    const cbm_registry_t *r = context->registry;
    const char *type = NULL;
    const char *spelling = NULL;
    for (int i = 0; i < count; i++) {
        const char *returned = swift_chain_return_spelling(r, out[i]);
        if (!returned || (spelling && strcmp(spelling, returned) != 0) ||
            swift_returns_generic_parameter(out[i], member, returned)) {
            return NULL;
        }
        const char *label = cbm_ht_get(r->exact, out[i]);
        const char *resolved = label && strcmp(label, "Function") == 0
                                   ? swift_function_return_type(context, out[i], returned)
                                   : swift_chain_return_qn(r, out[i], receiver, member, returned);
        if (!resolved || (type && strcmp(type, resolved) != 0)) {
            return NULL;
        }
        spelling = returned;
        type = resolved;
    }
    return type;
}

static const char *swift_chain_return(const swift_inference_t *context, const CBMCall *inner,
                                      const char *receiver, const char *member, const char **out,
                                      int out_cap) {
    if (!inner) {
        return NULL;
    }
    int count = swift_typed_candidates(context->registry, context->graph, context->file,
                                       context->module_qn, inner, receiver, member, out, out_cap);
    return swift_candidates_return_type(context, count, out, receiver, member);
}

static const CBMCall *swift_initializer_call(const CBMFileResult *file,
                                             const CBMTypeAssign *assignment) {
    const CBMCall *selected = NULL;
    uint32_t widest = 0;
    if (assignment->value_end_byte <= assignment->value_start_byte) {
        return NULL;
    }
    for (int i = 0; i < file->calls.count; i++) {
        const CBMCall *call = &file->calls.items[i];
        if (!call->callee_name || call->site_start_byte < assignment->value_start_byte ||
            call->site_end_byte != assignment->value_end_byte ||
            call->site_end_byte <= call->site_start_byte) {
            continue;
        }
        uint32_t width = call->site_end_byte - call->site_start_byte;
        if (width > widest) {
            selected = call;
            widest = width;
        } else if (width == widest && selected &&
                   (call->site_start_byte != selected->site_start_byte ||
                    strcmp(call->callee_name, selected->callee_name) != 0)) {
            return NULL;
        }
    }
    return selected;
}

static bool swift_initializer_function_visible(const swift_inference_t *context, const char *qn) {
    const swift_owners_t *index = context->registry->swift_owners;
    const cbm_gbuf_node_t *node = cbm_gbuf_find_by_qn(context->graph, qn);
    if (!index || !node || !node->file_path) {
        return false;
    }
    const cbm_pkg_entry_t *target = swift_owner_target(index, node->file_path);
    char module[CBM_SZ_4K];
    swift_owner_t provider = {.module = module};
    if (target && target->pkg_name) {
        int n = snprintf(module, sizeof(module), "%s\n%s", target->manifest_rel, target->pkg_name);
        if (n < 0 || (size_t)n >= sizeof(module)) {
            return false;
        }
        provider.module_name = target->pkg_name;
        provider.manifest = target->manifest_rel;
    } else {
        size_t length =
            target ? strlen(node->file_path) : swift_owner_module_length(node->file_path);
        if (length >= sizeof(module)) {
            return false;
        }
        memcpy(module, node->file_path, length);
        module[length] = '\0';
        const char *leaf = strrchr(module, '/');
        provider.module_name = leaf ? leaf + SKIP_ONE : module;
    }
    return swift_extension_visible(index, context->file, context->graph, context->module_qn,
                                   &provider);
}

static int swift_initializer_member_candidates(const swift_inference_t *context,
                                               swift_binding_work_t *work, const CBMCall *call,
                                               const char **out) {
    char expression[CBM_SZ_4K];
    char owner[CBM_SZ_4K];
    if (strlen(call->callee_name) >= sizeof(expression)) {
        return SWIFT_INCOMPATIBLE;
    }
    (void)snprintf(expression, sizeof(expression), "%s", call->callee_name);
    char *member = NULL;
    swift_origin_t origin;
    const char *type = swift_file_receiver(context, work, call, context->module_qn, expression,
                                           owner, &member, &origin);
    if (!type || !type[0]) {
        return SWIFT_INCOMPATIBLE; /* Unknown roots cannot establish an initializer's type. */
    }
    swift_inference_t strict = *context;
    strict.strict = true;
    return swift_candidates_for_file(&strict, work, call, out, REG_MAX_CANDIDATES);
}

static int swift_initializer_candidates(const swift_inference_t *context,
                                        swift_binding_work_t *work, const CBMTypeAssign *assignment,
                                        const CBMCall *call, const char **out, char *owner) {
    owner[0] = '\0';
    if (strchr(call->callee_name, '.')) {
        return swift_initializer_member_candidates(context, work, call, out);
    }
    swift_enclosing_class(call, owner);
    const swift_owners_t *index = context->registry->swift_owners;
    if (index && cbm_rust_swift_owner_by_qn(index->owners, assignment->enclosing_func_qn)) {
        (void)snprintf(owner, CBM_SZ_4K, "%s", assignment->enclosing_func_qn);
    }
    if (index && cbm_rust_swift_owner_by_qn(index->owners, owner)) {
        int count = swift_typed_candidates(context->registry, context->graph, context->file,
                                           context->module_qn, call, owner, call->callee_name, out,
                                           REG_MAX_CANDIDATES);
        if (count > 0) {
            return count;
        }
    }
    owner[0] = '\0';
    int count =
        cbm_registry_swift_candidates(context->registry, call, context->module_qn, context->imports,
                                      context->import_count, out, REG_MAX_CANDIDATES);
    for (int i = 0; i < count; i++) {
        const char *label = cbm_ht_get(context->registry->exact, out[i]);
        if (!label || strcmp(label, "Function") != 0 ||
            !swift_initializer_function_visible(context, out[i])) {
            return SWIFT_INCOMPATIBLE;
        }
    }
    return count;
}

static const char *swift_initializer_type(const swift_inference_t *context,
                                          swift_binding_work_t *work,
                                          const CBMTypeAssign *assignment) {
    const CBMCall *call = swift_initializer_call(context->file, assignment);
    if (!call) {
        return NULL;
    }
    const char *out[REG_MAX_CANDIDATES];
    char owner[CBM_SZ_4K];
    int count = swift_initializer_candidates(context, work, assignment, call, out, owner);
    return swift_candidates_return_type(context, count, out, owner[0] ? owner : NULL,
                                        simple_name(call->callee_name));
}

/* Evaluate only demanded initializer dependencies. Pending entries identify
 * cycles; capacity exhaustion leaves the dependent binding unknown.
 * shortcut: at most 8 demanded bindings per call, expand for longer real initializer chains. */
static void swift_resolve_initializer_bindings(const swift_inference_t *context,
                                               swift_binding_work_t *work,
                                               const CBMTypeAssign *assignment) {
    if (work->count >= SWIFT_INITIALIZER_BINDINGS) {
        return;
    }
    unsigned stack[SWIFT_INITIALIZER_BINDINGS];
    unsigned depth = SKIP_ONE;
    stack[0] = work->count++;
    work->items[stack[0]].assignment = assignment;
    while (depth) {
        swift_inferred_binding_t *entry = &work->items[stack[depth - SKIP_ONE]];
        work->missing = NULL;
        const char *type = swift_initializer_type(context, work, entry->assignment);
        if (work->missing) {
            int dependency = swift_cached_binding(work, work->missing);
            if (dependency < 0 && work->count < SWIFT_INITIALIZER_BINDINGS) {
                unsigned next = work->count++;
                work->items[next].assignment = work->missing;
                stack[depth++] = next;
                continue;
            }
            type = NULL;
        }
        entry->type = type ? type : "";
        entry->ready = true;
        depth--;
    }
}

static bool swift_receiver_type_text(const char *type, char *out, size_t cap) {
    size_t n = strcspn(type, "<?! (");
    size_t metatype_len = sizeof(".Type") - SKIP_ONE;
    if (n > metatype_len && memcmp(type + n - metatype_len, ".Type", metatype_len) == 0) {
        n -= metatype_len;
    }
    if (n == 0 || n >= cap) {
        return false;
    }
    memcpy(out, type, n);
    out[n] = '\0';
    return true;
}

static bool swift_call_uses_named_receiver(const CBMFileResult *file, const CBMCall *call) {
    return !file || !strchr(call->callee_name, '.') ||
           (isupper((unsigned char)call->callee_name[0]) && !strchr(call->callee_name, '('));
}

/* Walk the receiver chain from its root type: each `name(...)` segment
 * continues on the return type its compatible candidates agree on. */
static int swift_receiver_candidates(const swift_inference_t *context, const CBMCall *call,
                                     char *expression, const char *type, char *member,
                                     const char **out, int out_cap) {
    const cbm_registry_t *r = context->registry;
    bool from_chain = r->swift_owners && cbm_rust_swift_owner_by_qn(r->swift_owners->owners, type);
    while (type && type[0]) {
        char type_text[CBM_SZ_4K];
        if (!from_chain && !swift_receiver_type_text(type, type_text, sizeof(type_text))) {
            return SWIFT_INCOMPATIBLE;
        }
        const char *receiver =
            from_chain
                ? cbm_ht_get_key(r->exact, type)
                : swift_receiver_qn(r, context->file, context->graph, type_text, context->module_qn,
                                    context->imports, context->import_count);
        if (!receiver) {
            return SWIFT_INCOMPATIBLE; /* known non-project receiver */
        }
        char *args = strchr(member, '(');
        if (!args) {
            return swift_typed_candidates(r, context->graph, context->file, context->module_qn,
                                          call, receiver, member, out, out_cap);
        }
        char *after = swift_after_arguments(args);
        if (!after || *after != '.') {
            return SWIFT_INCOMPATIBLE;
        }
        *args = '\0';
        const CBMCall *inner = swift_inner_call(context->file, call, (size_t)(args - expression));
        type = swift_chain_return(context, inner, receiver, member, out, out_cap);
        from_chain = true;
        member = after + SKIP_ONE;
    }
    return SWIFT_INCOMPATIBLE;
}

/* A type that only an initializer gives (a constructor call, or a call whose
 * return type was inferred) narrows the label match: when it has no member
 * with this name and these labels, the call keeps the label match, as before
 * initializer types were read (#2061). That holds for every constructor type,
 * including one the project does not declare (DispatchSemaphore(), Data()). */
static bool swift_keeps_label_match(const swift_inference_t *context, swift_origin_t origin) {
    if (context->strict) {
        return false; /* Inferring an initializer's type: a label match is a guess. */
    }
    return origin == SWIFT_ORIGIN_CONSTRUCTED || origin == SWIFT_ORIGIN_INFERRED;
}

/* The property of this class. The graph files it under the module and names its class only in
 * `parent_class`. */
static const char *swift_property(const cbm_gbuf_t *graph, const char *class_qn, const char *name) {
    const cbm_gbuf_node_t **nodes = NULL;
    int count = 0;
    if (cbm_gbuf_find_by_name(graph, name, &nodes, &count) != 0) {
        return NULL;
    }
    char parent[CBM_SZ_4K];
    int n = snprintf(parent, sizeof(parent), "\"parent_class\":\"%s\"", class_qn);
    if (n < 0 || (size_t)n >= sizeof(parent)) {
        return NULL;
    }
    for (int i = 0; i < count; i++) {
        if (strcmp(nodes[i]->label, "Variable") == 0 && nodes[i]->properties_json &&
            strstr(nodes[i]->properties_json, parent)) {
            return nodes[i]->qualified_name;
        }
    }
    return NULL;
}

static bool swift_class_binds(const CBMFileResult *file, const CBMCall *call, const char *class_qn,
                              const char *name) {
    for (int i = 0; i < file->type_assigns.count; i++) {
        if (swift_assignment_rank(&file->type_assigns.items[i], name, call, class_qn, NULL,
                                  false) == SWIFT_SCOPE_CLASS) {
            return true;
        }
    }
    return false;
}

/* A call without a receiver can run the closure in a local value, a parameter or a property.
 * Swift takes a local name first, then the members of the class. Among those, a method that
 * fits wins. The result is the property in `out`, no target for another value, or 0 if the
 * call runs none. */
static int swift_value_candidates(const swift_inference_t *context, const CBMCall *call,
                                  const char **out, int out_cap) {
    const CBMFileResult *file = context->file;
    const char *name = call->callee_name;
    if (!file || !context->graph || strchr(name, '.')) {
        return 0;
    }
    /* A local name that holds the property of the class calls that property, and no method. */
    bool holds_property = call->callee_holds_own_member;
    if (call->callee_is_locally_bound && !holds_property) {
        return SWIFT_INCOMPATIBLE;
    }
    char class_qn[CBM_SZ_4K];
    swift_enclosing_class(call, class_qn);
    /* In a global function the name around it is the module. In a computed property the module
     * itself is the caller. Neither names a class. */
    const char *module_qn = context->module_qn;
    bool has_class =
        class_qn[0] && !(module_qn && (strcmp(class_qn, module_qn) == 0 ||
                                       strcmp(call->enclosing_func_qn, module_qn) == 0));
    const char *types[SWIFT_MAX_ANCESTORS] = {class_qn};
    const char *property = NULL;
    int count = has_class ? SKIP_ONE : 0;
    for (int i = 0; i < count; i++) {
        const char *owner = types[i];
        if (swift_owner_candidates(context->registry, context->graph, file, context->module_qn,
                                   call, name, out, out_cap, &owner) != 0 &&
            !holds_property) {
            return 0;
        }
        if (!property) {
            property = swift_property(context->graph, types[i], name);
        }
        if (!property) {
            property = swift_property(context->graph, owner, name);
        }
        swift_parent_types(context->registry, context->graph, owner, types, &count);
    }
    if (!property && context->module_qn) {
        /* A value at the top of the file has no class. Properties of one name in two classes of
         * a file share a node, which names one of them. */
        char qn[CBM_SZ_4K];
        int n = snprintf(qn, sizeof(qn), "%s.%s", context->module_qn, name);
        const cbm_gbuf_node_t *node =
            n > 0 && (size_t)n < sizeof(qn) ? cbm_gbuf_find_by_qn(context->graph, qn) : NULL;
        bool found = node && strcmp(node->label, "Variable") == 0;
        bool in_class =
            found && node->properties_json && strstr(node->properties_json, "\"parent_class\":");
        /* Without a known class, a local name that holds the property takes the one of this file.
         */
        if (holds_property ? has_class : in_class) {
            found = in_class && has_class && swift_class_binds(file, call, class_qn, name);
        }
        property = found ? node->qualified_name : NULL;
    }
    out[0] = property;
    if (!property) {
        return holds_property ? SWIFT_INCOMPATIBLE : 0;
    }
    return SKIP_ONE;
}

static int swift_candidates_for_file(const swift_inference_t *context, swift_binding_work_t *work,
                                     const CBMCall *call, const char **out, int out_cap) {
    const cbm_registry_t *r = context->registry;
    const CBMFileResult *file = context->file;
    const char *module_qn = context->module_qn;
    const char **import_vals = context->imports;
    int import_count = context->import_count;
    if (!r || !call || !call->callee_name || !out || out_cap < SKIP_ONE) {
        return 0;
    }
    int value = swift_value_candidates(context, call, out, out_cap);
    if (value != 0) {
        return value;
    }
    if (swift_call_uses_named_receiver(file, call)) {
        const cbm_gbuf_t *graph = context->graph;
        int named = swift_named_candidates(r, graph, file, call, module_qn, import_vals,
                                           import_count, out, out_cap);
        return named == SWIFT_NO_TYPE_RECEIVER
                   ? cbm_registry_swift_candidates(r, call, module_qn, import_vals, import_count,
                                                   out, out_cap)
                   : named;
    }
    char expression[CBM_SZ_4K];
    char class_qn[CBM_SZ_4K] = {0};
    if (strlen(call->callee_name) >= sizeof(expression)) {
        return SWIFT_INCOMPATIBLE;
    }
    (void)snprintf(expression, sizeof(expression), "%s", call->callee_name);
    char *member = NULL;
    swift_origin_t origin;
    const char *type =
        swift_file_receiver(context, work, call, module_qn, expression, class_qn, &member, &origin);
    if (!type) {
        return cbm_registry_swift_candidates(r, call, module_qn, import_vals, import_count, out,
                                             out_cap);
    }
    int found = swift_receiver_candidates(context, call, expression, type, member, out, out_cap);
    if (found <= 0 && swift_keeps_label_match(context, origin)) {
        return cbm_registry_swift_candidates(r, call, module_qn, import_vals, import_count, out,
                                             out_cap);
    }
    return found;
}

int cbm_registry_swift_candidates_in_file(const cbm_registry_t *r, const CBMCall *call,
                                          const CBMFileResult *file, const cbm_gbuf_t *graph,
                                          const char *module_qn, const char **import_vals,
                                          int import_count, const char **out, int out_cap) {
    swift_binding_work_t work = {0};
    swift_inference_t context = {
        .registry = r,
        .file = file,
        .graph = graph,
        .module_qn = module_qn,
        .imports = import_vals,
        .import_count = import_count,
    };
    for (unsigned attempt = 0; attempt <= SWIFT_INITIALIZER_BINDINGS; attempt++) {
        work.missing = NULL;
        int count = swift_candidates_for_file(&context, &work, call, out, out_cap);
        if (!work.missing) {
            return count;
        }
        if (work.count >= SWIFT_INITIALIZER_BINDINGS) {
            return SWIFT_INCOMPATIBLE;
        }
        swift_resolve_initializer_bindings(&context, &work, work.missing);
    }
    return SWIFT_INCOMPATIBLE;
}

/* For every name but that of a call: the resolvers of calls ask
 * cbm_registry_script_local_call_vetoed themselves, after the hint from the receiver's name. */
static cbm_resolution_t refuse_script_local(const cbm_registry_t *r, const char *module_qn,
                                            cbm_resolution_t res) {
    return cbm_registry_script_local_vetoed(r, module_qn, &res) ? empty_result() : res;
}

cbm_resolution_t cbm_registry_resolve(const cbm_registry_t *r, const char *callee_name,
                                      const char *module_qn, const char **import_map_keys,
                                      const char **import_map_vals, int import_map_count) {
    cbm_resolution_t res = registry_resolve_scoped(
        r, callee_name, module_qn, import_map_keys, import_map_vals, import_map_count,
        module_qn ? strlen(module_qn) : 0, false, CBM_LANG_COUNT, false, NULL);
    return refuse_script_local(r, module_qn, res);
}

static size_t lang_scope_len(const char *module_qn, CBMLanguage lang) {
    return lang == CBM_LANG_PYTHON ? cbm_fqn_symbol_scope_len(module_qn)
                                   : (module_qn ? strlen(module_qn) : 0);
}

cbm_resolution_t cbm_registry_resolve_lang(const cbm_registry_t *r, const char *callee_name,
                                           const char *module_qn, const char **import_map_keys,
                                           const char **import_map_vals, int import_map_count,
                                           CBMLanguage lang) {
    cbm_resolution_t res = registry_resolve_scoped(
        r, callee_name, module_qn, import_map_keys, import_map_vals, import_map_count,
        lang_scope_len(module_qn, lang), false, CBM_LANG_COUNT, false, NULL);
    return refuse_script_local(r, module_qn, res);
}

cbm_resolution_t cbm_registry_resolve_ref(const cbm_registry_t *r, const char *ref_name,
                                          const char *module_qn, const char **import_map_keys,
                                          const char **import_map_vals, int import_map_count,
                                          CBMLanguage lang, bool caller_test, bool unpacked) {
    cbm_resolution_t res = registry_resolve_scoped(
        r, ref_name, module_qn, import_map_keys, import_map_vals, import_map_count,
        lang_scope_len(module_qn, lang), false, CBM_LANG_COUNT, caller_test, NULL);
    return unpacked ? res : refuse_script_local(r, module_qn, res);
}

/* The import that gives a script file the `x` of a call `x.name`, or NULL. */
static const CBMImport *receiver_import(CBMLanguage lang, const char *callee_name,
                                        const CBMImportArray *imports) {
    const char *dot = callee_name ? strchr(callee_name, '.') : NULL;
    size_t len = dot ? (size_t)(dot - callee_name) : 0;
    for (int i = 0;
         len > 0 && imports && same_module_receiver_guard_lang(lang) && i < imports->count; i++) {
        const CBMImport *imp = &imports->items[i];
        if (imp->local_name && strlen(imp->local_name) == len &&
            strncmp(imp->local_name, callee_name, len) == 0) {
            return imp;
        }
    }
    return NULL;
}

/* The name that the other file exports it under. NULL for `import * as x`, which gives all
 * that the module exports, also from other files. */
static const char *exported_name(const CBMImport *imp) {
    if (!imp || (!imp->member && !imp->is_default)) {
        return NULL;
    }
    return imp->member ? imp->member : "default";
}

/* `import { x as y }` and `import x` give one value of the module: its name there, for a call
 * on it. A default export has no name, so that of the importing file has to do. */
static const char *imported_value(const CBMImport *imp) {
    const char *name = exported_name(imp);
    return name && strcmp(name, "default") == 0 ? imp->local_name : name;
}

static cbm_resolution_t resolve_call_lang(const cbm_registry_t *r, const char *callee_name,
                                          const char *module_qn, const char **import_map_keys,
                                          const char **import_map_vals, int import_map_count,
                                          CBMLanguage lang, bool caller_test, const char *value) {
    /* A bare C call never names a member: a struct member is reached through
     * its object (cbm_call_onto_field_policy refuses every Field it lands on)
     * and C has no methods. So its Field and Method namesakes do not compete
     * for the name; a C member call and every other language keep them. */
    bool skip_members = lang == CBM_LANG_C && callee_name && !strchr(callee_name, '.') &&
                        !strstr(callee_name, "->");
    return registry_resolve_scoped(r, callee_name, module_qn, import_map_keys, import_map_vals,
                                   import_map_count, lang_scope_len(module_qn, lang), skip_members,
                                   lang, caller_test, value);
}

cbm_resolution_t cbm_registry_resolve_call_lang(const cbm_registry_t *r, const char *callee_name,
                                                const char *module_qn, const char **import_map_keys,
                                                const char **import_map_vals, int import_map_count,
                                                CBMLanguage lang) {
    return resolve_call_lang(r, callee_name, module_qn, import_map_keys, import_map_vals,
                             import_map_count, lang, false, NULL);
}

/* ── Class-qualified route handlers (PHP, #1146) ─────────────────── */

/* Method QNs are path-based: <project>.<dirs>.<file stem>.<Class>.<method>.
 * A PHP class is named by its namespace instead, so a "Ns\\Class::method"
 * handler is placed on a QN by what places the class file itself. */
#define CONF_PSR4_MEMBER 0.95
#define CONF_NAMESPACE_PATH_MEMBER 0.90

static bool seg_eq_nocase(const char *a, size_t alen, const char *b, size_t blen) {
    if (alen != blen) {
        return false;
    }
    for (size_t i = 0; i < alen; i++) {
        char ca = (char)((a[i] >= 'A' && a[i] <= 'Z') ? a[i] - 'A' + 'a' : a[i]);
        char cb = (char)((b[i] >= 'A' && b[i] <= 'Z') ? b[i] - 'A' + 'a' : b[i]);
        if (ca != cb) {
            return false;
        }
    }
    return true;
}

/* Does qn end with ".<cls>.<member>"? Returns the offset of that tail or -1. */
static int qn_class_member_tail(const char *qn, const char *cls, size_t cls_len,
                                const char *member) {
    size_t qlen = strlen(qn);
    size_t mlen = strlen(member);
    if (qlen < cls_len + mlen + PAIR_LEN) {
        return CBM_NOT_FOUND;
    }
    const char *m = qn + qlen - mlen;
    const char *c = m - SKIP_ONE - cls_len;
    if (strcmp(m, member) != 0 || m[-SKIP_ONE] != '.' || strncmp(c, cls, cls_len) != 0 ||
        c[-SKIP_ONE] != '.') {
        return CBM_NOT_FOUND;
    }
    return (int)(c - SKIP_ONE - qn);
}

/* PSR-4: the class file Composer's autoloader loads for the FQN, the class it
 * defines, and that class's member — through the PSR-4 import resolver
 * (cbm_pipeline_psr4_member_qn), so a root whose folder does not mirror its
 * namespace (Acme\\Blog\\ -> packages/blog/src) places the class as well.
 * Returns its tri-state outcome; *out_qn is the member QN when RESOLVED. */
static cbm_psr4_member_t psr4_member_qn(const cbm_gbuf_t *gbuf, const char *fqn, size_t fqn_len,
                                        const char *member, const char **out_qn) {
    char cls_fqn[CBM_SZ_512];
    *out_qn = NULL;
    if (!gbuf || fqn_len >= sizeof(cls_fqn)) {
        return CBM_PSR4_MEMBER_NOT_COVERED;
    }
    memcpy(cls_fqn, fqn, fqn_len);
    cls_fqn[fqn_len] = '\0';
    return cbm_pipeline_psr4_member_qn(gbuf, cls_fqn, member, out_qn);
}

/* Do the directory segments of qn (between the project root segment and the
 * file stem, i.e. before offset tail = ".<Class>.<member>") end with every
 * segment of the namespace fqn[0, ns_len)? Case-insensitive: App\\Http is
 * conventionally app/Http. An empty namespace is trivially aligned. */
static bool namespace_matches_dirs(const char *qn, int tail, const char *fqn, size_t ns_len) {
    const char *root_dot = strchr(qn, '.');
    const char *stem_end = qn + tail;
    if (!root_dot || stem_end <= root_dot) {
        return false;
    }
    const char *dir_end = stem_end - SKIP_ONE; /* back over the file stem */
    while (*dir_end != '.') {
        dir_end--;
    }
    size_t ns_end = ns_len;
    while (ns_end > 0) {
        size_t ns_start = ns_end;
        while (ns_start > 0 && fqn[ns_start - SKIP_ONE] != '\\') {
            ns_start--;
        }
        if (dir_end <= root_dot) {
            return false; /* more namespace segments than directories */
        }
        const char *dir_start = dir_end;
        while (dir_start[-SKIP_ONE] != '.') {
            dir_start--;
        }
        if (!seg_eq_nocase(fqn + ns_start, ns_end - ns_start, dir_start,
                           (size_t)(dir_end - dir_start))) {
            return false;
        }
        dir_end = dir_start - SKIP_ONE;
        ns_end = ns_start > 0 ? ns_start - SKIP_ONE : 0;
    }
    return true;
}

/* Namespace/path alignment: the one "<Class>.<member>" candidate that sits
 * where its namespace says. NULL when none or several do. */
static const char *aligned_member_qn(const cbm_registry_t *r, const char *fqn, size_t ns_len,
                                     const char *cls, size_t cls_len, const char *member) {
    const qn_array_t *arr = cbm_ht_get(r->by_name, member);
    const char *match = NULL;
    for (int i = 0; arr && i < arr->count; i++) {
        const char *qn = arr->items[i];
        int tail = qn_class_member_tail(qn, cls, cls_len, member);
        if (tail == CBM_NOT_FOUND || !namespace_matches_dirs(qn, tail, fqn, ns_len)) {
            continue;
        }
        if (match) {
            return NULL; /* ambiguous */
        }
        match = qn;
    }
    return match;
}

cbm_resolution_t cbm_registry_resolve_handler(const cbm_registry_t *r, const char *handler_ref,
                                              const char *module_qn, const char **import_map_keys,
                                              const char **import_map_vals, int import_map_count,
                                              const cbm_gbuf_t *gbuf, CBMLanguage lang) {
    const char *sep = handler_ref ? strstr(handler_ref, "::") : NULL;
    if (!r || !sep) {
        return cbm_registry_resolve_lang(r, handler_ref, module_qn, import_map_keys,
                                         import_map_vals, import_map_count, lang);
    }
    const char *member = sep + PAIR_LEN;
    size_t fqn_len = (size_t)(sep - handler_ref);
    size_t ns_len = fqn_len;
    while (ns_len > 0 && handler_ref[ns_len - SKIP_ONE] != '\\') {
        ns_len--;
    }
    const char *cls = handler_ref + ns_len;
    size_t cls_len = fqn_len - ns_len;
    ns_len = ns_len > 0 ? ns_len - SKIP_ONE : 0; /* drop the separator before the class */
    if (cls_len == 0 || !member[0]) {
        return empty_result();
    }
    const char *qn = NULL;
    switch (psr4_member_qn(gbuf, handler_ref, fqn_len, member, &qn)) {
    case CBM_PSR4_MEMBER_RESOLVED:
        return (cbm_resolution_t){qn, "php_psr4", CONF_PSR4_MEMBER, REG_RESOLVED};
    case CBM_PSR4_MEMBER_UNRESOLVED:
        /* A covered class lives where PSR-4 says or nowhere; a namespace-
         * mirroring folder elsewhere would be a guessed edge (#1186). */
        return empty_result();
    case CBM_PSR4_MEMBER_NOT_COVERED:
        break;
    }
    qn = aligned_member_qn(r, handler_ref, ns_len, cls, cls_len, member);
    if (qn) {
        return (cbm_resolution_t){qn, "php_namespace_path", CONF_NAMESPACE_PATH_MEMBER,
                                  REG_RESOLVED};
    }
    return empty_result();
}

cbm_resolution_t cbm_registry_resolve_lineage(const cbm_registry_t *r, const char *callee_name,
                                              const char *module_qn, const char **import_map_keys,
                                              const char **import_map_vals, int import_map_count) {
    if (!r || !callee_name) {
        return empty_result();
    }
    /* Relation-permitting variant for SQL FROM/JOIN lineage usages ONLY.
     * Deliberately uncached: the per-file cache is keyed by bare callee_name
     * and stores the relation-vetoed answer of the default variant — sharing
     * it would poison one variant with the other's semantics. SQL files hold
     * few distinct relation refs, so the chain walk stays cheap. */
    cbm_resolution_t res = registry_resolve_chain(
        r, callee_name, module_qn, import_map_keys, import_map_vals, import_map_count,
        module_qn ? strlen(module_qn) : 0, false, CBM_LANG_COUNT, false, NULL);
    return refuse_script_local(r, module_qn, res);
}

/* Python looks a bare name up in the calling def's own scope, then in each
 * enclosing def's scope, and only then in the module and the builtins; a class
 * body is never among them. So a bare `index()` in create_app, or `visit(...)`
 * in a def nested in method Tree.visit, names the def bound in the nearest
 * enclosing def -- create_app.index, Tree.visit.visit -- before anything a
 * module-wide strategy would find. Walks scope_qn outward while its prefixes
 * are registered defs or classes (skipping the classes) and stops at the
 * caller's module (`module_qn`), which the other strategies own -- a
 * same-QN function of a package __init__.py is never an enclosing scope.
 * Empty unless such a local exists. Uncached: the answer depends on the
 * caller, not only on the name. */
cbm_resolution_t cbm_registry_resolve_lexical(const cbm_registry_t *r, const char *callee_name,
                                              const char *scope_qn, const char *module_qn) {
    char scope[CBM_SZ_512];
    char candidate[CBM_SZ_512];
    size_t len = scope_qn ? strlen(scope_qn) : 0;
    size_t floor = file_def_prefix_len(module_qn, scope_qn);
    if (!r || !callee_name || !callee_name[0] || strchr(callee_name, '.') ||
        strstr(callee_name, "::") || len == 0 || len >= sizeof(scope) || floor == 0) {
        return empty_result();
    }
    memcpy(scope, scope_qn, len + SKIP_ONE);
    while (strlen(scope) > floor) {
        const char *label = cbm_ht_get(r->exact, scope);
        if (!label) {
            break;
        }
        if (registry_label_is_callable(label)) {
            int n = snprintf(candidate, sizeof(candidate), "%s.%s", scope, callee_name);
            const char *stored_key =
                n > 0 && (size_t)n < sizeof(candidate) ? cbm_ht_get_key(r->exact, candidate) : NULL;
            if (stored_key) {
                return (cbm_resolution_t){stored_key, "lexical_scope", CONF_LEXICAL_SCOPE,
                                          REG_RESOLVED};
            }
        }
        char *dot = strrchr(scope, '.');
        if (!dot) {
            break;
        }
        *dot = '\0';
    }
    return empty_result();
}

/* `Toc.insert()` with `import { Toc } from './toc'`: the function that `insert` is in the
 * object `Toc`, which can come from another file again. `exported`: see exported_name. */
static const char *passed_function(const cbm_registry_t *r, const char *callee,
                                   const char *exported, const char **keys, const char **vals,
                                   int count) {
    const char *dot = strchr(callee, '.');
    char name[CBM_SZ_256];
    if (!r || !r->passed || !dot || strchr(dot + SKIP_ONE, '.') ||
        (size_t)(dot - callee) >= sizeof(name) || !keys || !vals) {
        return NULL;
    }
    snprintf(name, sizeof(name), "%.*s", (int)(dot - callee), callee);
    const char *from = import_map_value(name, keys, vals, count);
    char found[CBM_SZ_512];
    return from && mori_passed_values_find(r->passed, from, exported, dot + SKIP_ONE, passed_label,
                                           r, found, sizeof(found))
               ? cbm_ht_get_key(r->exact, found)
               : NULL;
}

/* The registry step both call resolvers (pass_calls.c, pass_parallel.c) run
 * once the LSP has not answered: a Python bare name bound in an enclosing def
 * first (the LSP binds those locals itself; this covers the sites it did not
 * resolve), then the language-aware chain. One entry point, so the two
 * resolvers cannot diverge on the rule. */
cbm_resolution_t cbm_registry_resolve_call_scoped(
    const cbm_registry_t *r, const char *callee_name, const char *module_qn,
    const char **import_map_keys, const char **import_map_vals, int import_map_count,
    CBMLanguage lang, const char *scope_qn, bool caller_test, const CBMImportArray *imports,
    bool receiver_is_hidden) {
    if (lang == CBM_LANG_PYTHON) {
        cbm_resolution_t lexical =
            cbm_registry_resolve_lexical(r, callee_name, scope_qn, module_qn);
        if (lexical.qualified_name && lexical.qualified_name[0]) {
            return lexical;
        }
    }
    const CBMImport *import = receiver_import(lang, callee_name, imports);
    const char *name = exported_name(import);
    const char *passed = name && !receiver_is_hidden
                             ? passed_function(r, callee_name, name, import_map_keys,
                                               import_map_vals, import_map_count)
                             : NULL;
    if (passed) {
        return (cbm_resolution_t){passed, "import_map", CONF_IMPORT_MAP, REG_RESOLVED};
    }
    return resolve_call_lang(r, callee_name, module_qn, import_map_keys, import_map_vals,
                             import_map_count, lang, caller_test, imported_value(import));
}

/* ── Fuzzy Resolve ──────────────────────────────────────────────── */

/* Filter candidates by import reachability. Returns count of reachable. */
/* Keeps `out_flags` and `out_langs` in step with `out`: the verdicts are
 * stored per entry and cannot be recomputed from the QN, so a filtered view has
 * to carry its own, and the languages travel with them. */
static int filter_import_reachable(const char **candidates, const uint8_t *flags,
                                   const uint8_t *langs, int count, const char **import_vals,
                                   int import_count, const char **out, uint8_t *out_flags,
                                   uint8_t *out_langs, int max_out) {
    int n = 0;
    for (int i = 0; i < count && n < max_out; i++) {
        if (is_import_reachable(candidates[i], import_vals, import_count)) {
            out_flags[n] = flags[i];
            out_langs[n] = langs[i];
            out[n++] = candidates[i];
        }
    }
    return n;
}

cbm_fuzzy_result_t cbm_registry_fuzzy_resolve(const cbm_registry_t *r, const char *callee_name,
                                              const char *module_qn, const char **import_map_keys,
                                              const char **import_map_vals, int import_map_count) {
    (void)import_map_keys;
    cbm_fuzzy_result_t no_match = {{0}, false};
    if (!r || !callee_name) {
        return no_match;
    }

    /* Extract simple name (last segment after dots) */
    const char *lookup = simple_name(callee_name);
    qn_array_t *arr = cbm_ht_get(r->by_name, lookup);
    if (!arr || arr->count == 0) {
        return no_match;
    }
    if (arr->count > REG_MAX_CANDIDATES) {
        return no_match; /* unresolvably ambiguous — see REG_MAX_CANDIDATES */
    }

    bool have_imports = (import_map_vals && import_map_count > 0);

    /* Single candidate */
    if (arr->count == SKIP_ONE) {
        double conf = CONF_FUZZY_SINGLE;
        if (have_imports &&
            !is_import_reachable(arr->items[0], import_map_vals, import_map_count)) {
            conf *= DEFAULT_CONFIDENCE;
        }
        return (cbm_fuzzy_result_t){{arr->items[0], "fuzzy", conf, REG_RESOLVED}, true};
    }

    /* Multiple candidates: filter by import reachability */
    const char *filtered[CBM_SZ_256];
    uint8_t filtered_flags[CBM_SZ_256];
    uint8_t filtered_langs[CBM_SZ_256];
    int fcount = arr->count;
    const char **fptr = (const char **)arr->items;
    const uint8_t *fflags = qn_test_flags(arr);
    const uint8_t *flangs = qn_lang_flags(arr);

    if (have_imports) {
        fcount = filter_import_reachable((const char **)arr->items, qn_test_flags(arr),
                                         qn_lang_flags(arr), arr->count, import_map_vals,
                                         import_map_count, filtered, filtered_flags, filtered_langs,
                                         CBM_SZ_256);
        fptr = filtered;
        fflags = filtered_flags;
        flangs = filtered_langs;
    }

    if (fcount == 0) {
        /* No import-reachable — use originals with penalty */
        const char *best =
            best_by_import_distance(r, (const char **)arr->items, qn_test_flags(arr),
                                    qn_lang_flags(arr), arr->count, module_qn, false);
        if (!best) {
            return no_match;
        }
        return (cbm_fuzzy_result_t){
            {best, "fuzzy",
             candidate_count_penalty(CONF_FUZZY_MULTI * REG_HALF_PENALTY, arr->count), arr->count},
            true};
    }
    if (fcount == SKIP_ONE) {
        return (cbm_fuzzy_result_t){
            {fptr[0], "fuzzy", candidate_count_penalty(CONF_FUZZY_SINGLE, arr->count), arr->count},
            true};
    }
    const char *best = best_by_import_distance(r, fptr, fflags, flangs, fcount, module_qn, false);
    if (!best) {
        return no_match;
    }
    return (cbm_fuzzy_result_t){
        {best, "fuzzy", candidate_count_penalty(CONF_FUZZY_MULTI, fcount), fcount}, true};
}

/* ── FindEndingWith ─────────────────────────────────────────────── */

struct few_ctx {
    const char *target; /* ".suffix" */
    size_t target_len;
    const char **results;
    int count;
    int cap;
};

static void few_scan(const char *key, void *value, void *ud) {
    (void)value;
    struct few_ctx *ctx = ud;
    size_t klen = strlen(key);
    if (klen >= ctx->target_len && strcmp(key + klen - ctx->target_len, ctx->target) == 0) {
        if (ctx->count >= ctx->cap) {
            ctx->cap = ctx->cap ? ctx->cap * PAIR_LEN : REG_INIT_CAP;
            ctx->results = safe_realloc(ctx->results, (size_t)ctx->cap * sizeof(char *));
        }
        ctx->results[ctx->count++] = key;
    }
}

int cbm_registry_find_ending_with(const cbm_registry_t *r, const char *suffix, const char ***out) {
    if (!r || !suffix || !out) {
        if (out) {
            *out = NULL;
        }
        return 0;
    }

    /* Build ".suffix" target */
    size_t slen = strlen(suffix);
    char *target = cbm_alloc(CBM_MEM_CLASS_OTHER, slen + REG_SUFFIX_ALLOC);
    target[0] = '.';
    memcpy(target + SKIP_ONE, suffix, slen + SKIP_ONE);

    struct few_ctx ctx = {target, slen + SKIP_ONE, NULL, 0, 0};
    cbm_ht_foreach(r->exact, few_scan, &ctx);

    cbm_free(CBM_MEM_CLASS_OTHER, target);
    *out = ctx.results;
    return ctx.count;
}

/* Public wrapper for is_import_reachable (testing). */
bool cbm_registry_is_import_reachable(const char *candidate_qn, const char **import_vals,
                                      int import_count) {
    return is_import_reachable(candidate_qn, import_vals, import_count);
}
