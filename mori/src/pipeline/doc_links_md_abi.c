/* Native resolver table and services used by the Rust Markdown resolver. */
#include "pipeline/doc_links.h"

#include "discover/discover.h"
#include "doclink.h"
#include "foundation/compat_fs.h"
#include "foundation/constants.h"
#include "foundation/limits.h"
#include "foundation/mem_core.h"

#include <stdatomic.h>
#include <string.h>

void *mori_md_links_build(const char *project, const char *repo, const cbm_gbuf_t *graph,
                          const cbm_doclink_file_t *files, int file_count, int run_file_count);
void mori_md_links_destroy(void *index);
void mori_md_links_resolve(const void *index, int run_file, const char *raw, int syntax,
                           const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out);
const cbm_gbuf_node_t *mori_md_links_segment(const void *index, const char *path, uint32_t first,
                                            uint32_t last, const char *member);
const cbm_gbuf_node_t *mori_md_links_region(const void *index, const char *path, const char *text,
                                           size_t len, uint32_t first, uint32_t last);
const cbm_gbuf_node_t *mori_md_links_folder(const void *index, const char *path);
bool mori_md_links_test_path(const char *path);

/* Inputs and outputs shared with markdown_doc_links.rs. */
enum md_syntax {
    MD_OTHER,
    MD_LINK,
    MD_PATH,
    MD_CODE_NAME,
    MD_CODE_PATH,
    MD_SUPERSEDES,
    MD_OPERATION_ID,
};

_Static_assert(CBM_DOCLINK_EDGE == 0 && CBM_DOCLINK_UNRESOLVED == 1 && CBM_DOCLINK_LOCAL == 2,
               "Markdown outcome kind ABI");
_Static_assert(CBM_DOCLINK_REASON_MISSING == 0 && CBM_DOCLINK_REASON_AMBIGUOUS == 1 &&
                   CBM_DOCLINK_REASON_TEST_ONLY == 3 && CBM_DOCLINK_REASON_UNPARSEABLE == 6,
               "Markdown outcome reason ABI");
_Static_assert(CBM_DOCLINK_MD_FILENAME == 2 && CBM_DOCLINK_MD_DIR == 3 &&
                   CBM_DOCLINK_MD_QUALIFIED == 4,
               "Markdown span shape ABI");

const cbm_gbuf_node_t *mori_md_file_node(const cbm_gbuf_t *graph, const char *project,
                                          const char *path) {
    return cbm_pipeline_file_node(graph, project, path);
}

int mori_md_file_kind(const char *path, const char *base) {
    CBMLanguage lang = cbm_language_for_filename(base);
    if (lang == CBM_LANG_COUNT) {
        return 0;
    }
    return lang != CBM_LANG_MARKDOWN && lang != CBM_LANG_RST && lang != CBM_LANG_ASCIIDOC &&
                   lang != CBM_LANG_PDF && lang != CBM_LANG_DIAGRAM && lang != CBM_LANG_OPENAPI &&
                   lang != CBM_LANG_HTML && lang != CBM_LANG_CSS && lang != CBM_LANG_SCSS &&
                   !cbm_has_config_extension(path)
               ? 2
               : 1;
}

/* Keep the native filesystem encoding, file-size limit and tracked buffer. */
char *mori_md_read_member_file(const char *path, size_t *len) {
    FILE *f = cbm_fopen(path, "rb");
    if (!f) {
        return NULL;
    }
    long size = fseek(f, 0, SEEK_END) == 0 ? ftell(f) : CBM_NOT_FOUND;
    char *text = size >= 0 && size <= cbm_max_file_bytes() && fseek(f, 0, SEEK_SET) == 0
                     ? cbm_alloc(CBM_MEM_CLASS_OTHER, (size_t)size + 1)
                     : NULL;
    if (text && fread(text, 1, (size_t)size, f) != (size_t)size) {
        cbm_free(CBM_MEM_CLASS_OTHER, text);
        text = NULL;
    }
    (void)fclose(f);
    *len = size >= 0 ? (size_t)size : 0;
    return text;
}

void mori_md_free_member_file(char *text) {
    cbm_free(CBM_MEM_CLASS_OTHER, text);
}

static int md_syntax(const CBMDocLink *link) {
    if (link->syntax == CBM_DOCLINK_OPENAPI_OPERATION_ID && link->raw &&
        !strchr(link->raw, '.')) {
        return MD_OPERATION_ID;
    }
    int twin = cbm_doclink_md_twin(link->syntax);
    switch (twin != CBM_DOCLINK_NONE ? twin : link->syntax) {
    case CBM_DOCLINK_MD_LINK:
        return MD_LINK;
    case CBM_DOCLINK_MD_PATH:
        return MD_PATH;
    case CBM_DOCLINK_MD_CODE_NAME:
        return MD_CODE_NAME;
    case CBM_DOCLINK_MD_BARE_PATH:
    case CBM_DOCLINK_MD_CODE_PATH:
        return MD_CODE_PATH;
    case CBM_DOCLINK_MD_SUPERSEDES:
    case CBM_DOCLINK_MD_SUPERSEDES_PROSE:
        return MD_SUPERSEDES;
    default:
        return MD_OTHER;
    }
}

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
static atomic_bool md_test_use_c;

void cbm_doclink_md_test_use_c(bool enabled) {
    atomic_store(&md_test_use_c, enabled);
}
#endif

static void *md_build(const cbm_doclink_build_in_t *in) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        return cbm_doclink_md_c_resolver.build(in);
    }
#endif
    return in->ctx ? mori_md_links_build(in->ctx->project_name, in->ctx->repo_path, in->graph,
                                         in->files, in->file_count, in->run_file_count)
                   : NULL;
}

static void md_destroy(void *index) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        cbm_doclink_md_c_resolver.destroy(index);
        return;
    }
#endif
    mori_md_links_destroy(index);
}

static void md_resolve(const void *index, void *state, int run_file, const CBMDocLink *link,
                       const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        cbm_doclink_md_c_resolver.resolve(index, state, run_file, link, graph, out);
        return;
    }
#endif
    (void)state;
    mori_md_links_resolve(index, run_file, link->raw, md_syntax(link), graph, out);
}

const cbm_gbuf_node_t *cbm_doclink_md_segment(const void *index, const char *path, uint32_t first,
                                             uint32_t last, const char *member) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        return cbm_doclink_md_c_segment(index, path, first, last, member);
    }
#endif
    return mori_md_links_segment(index, path, first, last, member);
}

const cbm_gbuf_node_t *cbm_doclink_md_region(const void *index, const char *path, const char *text,
                                            size_t len, uint32_t first, uint32_t last) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        return cbm_doclink_md_c_region(index, path, text, len, first, last);
    }
#endif
    return mori_md_links_region(index, path, text, len, first, last);
}

const cbm_gbuf_node_t *cbm_doclink_md_folder(const void *index, const char *path) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        return cbm_doclink_md_c_folder(index, path);
    }
#endif
    return mori_md_links_folder(index, path);
}

bool cbm_doclink_md_test_path(const char *path) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (atomic_load(&md_test_use_c)) {
        return cbm_doclink_md_c_test_path(path);
    }
#endif
    return mori_md_links_test_path(path);
}

const cbm_doclink_resolver_t cbm_doclink_md_resolver = {
    /* Diagram links and OpenAPI operation IDs also use Markdown resolution. */
    .langs = {CBM_LANG_MARKDOWN, CBM_LANG_MERMAID, CBM_LANG_DIAGRAM, CBM_LANG_OPENAPI,
              CBM_LANG_JSON},
    .lang_count = 5,
    .build = md_build,
    .destroy = md_destroy,
    .resolve = md_resolve,
    .via = "markdown",
};
