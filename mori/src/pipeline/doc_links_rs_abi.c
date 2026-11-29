/* Native allocator, logging and pipeline bindings for the Rust doc-link index. */
#include "pipeline/doc_links.h"

#include "doclink.h"
#include "foundation/arena.h"
#include "foundation/constants.h"
#include "foundation/log.h"
#include "foundation/mem_core.h"
#include "helpers.h"

#include <stdio.h>

_Static_assert(CBM_DOCLINK_EDGE == 0 && CBM_DOCLINK_UNRESOLVED == 1 && CBM_DOCLINK_LOCAL == 2 &&
                   CBM_DOCLINK_REASON_MISSING == 0,
               "Rust doc link index outcome ABI");
_Static_assert(CBM_MEM_CLASS_OTHER == 0, "Rust doc link index memory ABI");
_Static_assert(CBM_DOCLINK_RS_DIS_NONE == 0 && CBM_DOCLINK_RS_DIS_STRUCT == 1 &&
                   CBM_DOCLINK_RS_DIS_ENUM == 2 && CBM_DOCLINK_RS_DIS_TRAIT == 3 &&
                   CBM_DOCLINK_RS_DIS_UNION == 4 && CBM_DOCLINK_RS_DIS_TYALIAS == 5 &&
                   CBM_DOCLINK_RS_DIS_MOD == 6 && CBM_DOCLINK_RS_DIS_CONST == 7 &&
                   CBM_DOCLINK_RS_DIS_STATIC == 8 && CBM_DOCLINK_RS_DIS_FN == 9 &&
                   CBM_DOCLINK_RS_DIS_DERIVE == 10 && CBM_DOCLINK_RS_DIS_FIELD == 11 &&
                   CBM_DOCLINK_RS_DIS_VARIANT == 12 && CBM_DOCLINK_RS_DIS_MACRO_BANG == 13 &&
                   CBM_DOCLINK_RS_DIS_TYPE_NS == 14 && CBM_DOCLINK_RS_DIS_VALUE_NS == 15 &&
                   CBM_DOCLINK_RS_DIS_MACRO_NS == 16 && CBM_DOCLINK_RS_DIS_PRIM == 17,
               "Rust doc link disambiguator ABI");
_Static_assert(CBM_DOCLINK_REASON_MISSING == 0 && CBM_DOCLINK_REASON_AMBIGUOUS == 1 &&
                   CBM_DOCLINK_REASON_EXTERNAL == 2 && CBM_DOCLINK_REASON_TEST_ONLY == 3 &&
                   CBM_DOCLINK_REASON_GRAPH_GAP == 5,
               "Rust doc link reason ABI");
_Static_assert(CBM_DOCLINK_RS_MAX_SEGS == 16 && CBM_DOCLINK_RS_SEG_CAP == 96 &&
                   CBM_DOCLINK_FLAG_FILE == 1 &&
                   CBM_DOCLINK_RS_PATH_OK == 0 && CBM_DOCLINK_REASON_UNPARSEABLE == 6,
               "Rust doc link reference ABI");
_Static_assert(CBM_DOCLINK_DELTA_LOCAL == 0 && CBM_DOCLINK_DELTA_GLOBAL == 1 && CBM_NOT_FOUND == -1,
               "Rust doc link scope delta ABI");

void *mori_rust_doc_index_build(const char *project, const cbm_doclink_file_t *files, int file_count,
                                 int run_count);
void mori_rust_doc_index_destroy(void *index);
void mori_rust_doc_index_resolve(const void *index, int run_file, const CBMDocLink *link,
                                 const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out);
int mori_rust_doc_scope_delta(const char *stored, const char *fresh, cbm_doclink_name_fn removed,
                              void *ud);

CBMArena *mori_doclink_rs_arena_new(void) {
    CBMArena *arena = cbm_alloc(CBM_MEM_CLASS_OTHER, sizeof(*arena));
    if (arena) {
        cbm_arena_init(arena);
    }
    return arena;
}

void mori_doclink_rs_arena_drop(CBMArena *arena) {
    if (arena) {
        cbm_arena_destroy(arena);
        cbm_free(CBM_MEM_CLASS_OTHER, arena);
    }
}

bool mori_doclink_rs_is_test_file(const char *rel_path) {
    return cbm_is_test_file(rel_path, CBM_LANG_RUST);
}

const char *mori_doclink_rs_module_qn(CBMArena *arena, const char *project, const char *rel_path) {
    return cbm_fqn_module_source_lang(arena, project, rel_path, CBM_LANG_RUST);
}

void mori_doclink_rs_log_index(int sources, int packages, int roots, int orphans, int modules,
                              int items, int imports, int gaps) {
    enum { N_FILES = 0, N_PKGS, N_ROOTS, N_ORPHANS, N_MODS, N_ITEMS, N_IMPORTS, N_GAPS, N_COUNT };
    const int values[] = {sources, packages, roots, orphans, modules, items, imports, gaps};
    char strings[N_COUNT][CBM_SZ_32];
    for (int i = 0; i < N_COUNT; i++) {
        snprintf(strings[i], sizeof(strings[i]), "%d", values[i]);
    }
    cbm_log_info("doc_links.rs.index", "files", strings[N_FILES], "manifests", strings[N_PKGS],
                 "crate_roots", strings[N_ROOTS], "orphan_files", strings[N_ORPHANS], "modules",
                 strings[N_MODS], "items", strings[N_ITEMS], "imports", strings[N_IMPORTS],
                 "unfollowed_imports", strings[N_GAPS]);
}

void mori_doclink_rs_log_error(const char *step) {
    cbm_log_error("doc_links.rs.error", "step", step, "reason", "alloc");
}

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
static atomic_bool rs_test_use_c_index;

void cbm_doclink_rs_test_use_c_index(bool enabled) {
    atomic_store(&rs_test_use_c_index, enabled);
}
#endif

static void *rs_build(const cbm_doclink_build_in_t *input) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&rs_test_use_c_index)) {
        return cbm_doclink_rs_c_resolver.build(input);
    }
#endif
    return mori_rust_doc_index_build(input->ctx->project_name, input->files, input->file_count,
                                    input->run_file_count);
}

static void rs_destroy(void *index) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&rs_test_use_c_index)) {
        cbm_doclink_rs_c_resolver.destroy(index);
        return;
    }
#endif
    mori_rust_doc_index_destroy(index);
}

static void rs_resolve(const void *index, void *state, int run_file, const CBMDocLink *link,
                       const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&rs_test_use_c_index)) {
        cbm_doclink_rs_c_resolver.resolve(index, state, run_file, link, graph, out);
        return;
    }
#endif
    (void)state;
    mori_rust_doc_index_resolve(index, run_file, link, graph, out);
}

const cbm_doclink_resolver_t cbm_doclink_rs_resolver = {
    .langs = {CBM_LANG_RUST, CBM_LANG_TOML},
    .lang_count = 2,
    .scope_tag = CBM_DOCLINK_RS_SCOPE_TAG,
    .build = rs_build,
    .destroy = rs_destroy,
    .resolve = rs_resolve,
    .scope_delta = mori_rust_doc_scope_delta,
};
