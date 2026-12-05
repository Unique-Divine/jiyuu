/* Resolver table adapter for the Rust AsciiDoc resolver. */
#include "pipeline/doc_links.h"

#include "discover/discover.h"
#include "doclink.h"
#include "foundation/mem_core.h"

enum {
    ADOC_DELEGATE = 0,
    ADOC_INCLUDE,
    ADOC_ATTRIBUTE,
    ADOC_UNSUPPORTED,
};

void *mori_adoc_links_build(const char *project, const char *repo,
                            const cbm_doclink_file_t *files, int count, int run_count);
void mori_adoc_links_destroy(void *index);
bool mori_adoc_links_resolve(const void *index, const void *md, int run_file, const char *raw,
                             int syntax, const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out);
bool mori_adoc_links_indexable(const char *filename);

bool mori_adoc_links_indexable(const char *filename) {
    return cbm_language_for_filename(filename) != CBM_LANG_COUNT;
}

typedef struct {
    void *rust;
    void *md;
} adoc_index_t;

static void *adoc_build(const cbm_doclink_build_in_t *in) {
    if (!in->ctx || !in->ctx->project_name) {
        return NULL;
    }
    adoc_index_t *index = cbm_alloc(CBM_MEM_CLASS_OTHER, sizeof(*index));
    if (!index) {
        return NULL;
    }
    index->md = cbm_doclink_md_resolver.build(in);
    if (!index->md) {
        cbm_free(CBM_MEM_CLASS_OTHER, index);
        return NULL;
    }
    index->rust = mori_adoc_links_build(in->ctx->project_name, in->ctx->repo_path, in->files,
                                       in->file_count, in->run_file_count);
    if (!index->rust) {
        cbm_doclink_md_resolver.destroy(index->md);
        cbm_free(CBM_MEM_CLASS_OTHER, index);
        return NULL;
    }
    return index;
}

static void adoc_destroy(void *opaque) {
    adoc_index_t *index = opaque;
    if (index) {
        mori_adoc_links_destroy(index->rust);
        cbm_doclink_md_resolver.destroy(index->md);
        cbm_free(CBM_MEM_CLASS_OTHER, index);
    }
}

static int adoc_syntax(int syntax) {
    switch (syntax) {
    case CBM_DOCLINK_ADOC_INCLUDE:
        return ADOC_INCLUDE;
    case CBM_DOCLINK_ADOC_ATTRIBUTE:
        return ADOC_ATTRIBUTE;
    case CBM_DOCLINK_ADOC_CODE_PATH:
    case CBM_DOCLINK_ADOC_CODE_NAME:
        return ADOC_DELEGATE;
    default:
        return cbm_doclink_md_twin(syntax) != CBM_DOCLINK_NONE ? ADOC_DELEGATE : ADOC_UNSUPPORTED;
    }
}

static void adoc_resolve(const void *opaque, void *state, int run_file, const CBMDocLink *link,
                         const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out) {
    (void)state;
    const adoc_index_t *index = opaque;
    out->kind = CBM_DOCLINK_LOCAL;
    if (mori_adoc_links_resolve(index->rust, index->md, run_file, link->raw, adoc_syntax(link->syntax),
                                graph, out)) {
        return;
    }
    if (cbm_doclink_md_twin(link->syntax) != CBM_DOCLINK_NONE) {
        cbm_doclink_md_resolver.resolve(index->md, NULL, run_file, link, graph, out);
    } else if (link->syntax == CBM_DOCLINK_ADOC_CODE_PATH ||
               link->syntax == CBM_DOCLINK_ADOC_CODE_NAME) {
        CBMDocLink md = *link;
        md.syntax = link->syntax == CBM_DOCLINK_ADOC_CODE_PATH ? CBM_DOCLINK_MD_CODE_PATH
                                                               : CBM_DOCLINK_MD_CODE_NAME;
        cbm_doclink_md_resolver.resolve(index->md, NULL, run_file, &md, graph, out);
    }
}

const cbm_doclink_resolver_t cbm_doclink_adoc_resolver = {
    .langs = {CBM_LANG_ASCIIDOC, CBM_LANG_YAML},
    .lang_count = 2,
    .scope_tag = CBM_DOCLINK_ADOC_SCOPE_TAG,
    .build = adoc_build,
    .destroy = adoc_destroy,
    .resolve = adoc_resolve,
    .via = "asciidoc",
};
