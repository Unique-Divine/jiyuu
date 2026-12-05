/* Resolver table adapter for the Rust reStructuredText resolver. */
#include "pipeline/doc_links.h"

#include "doclink.h"
#include "foundation/mem_core.h"

enum {
    RST_DELEGATE = 0,
    RST_ROLE,
    RST_OBJECT,
    RST_AUTODOC,
    RST_INCLUDE,
    RST_LITERALINCLUDE,
    RST_KERNEL_DOC,
    RST_UNSUPPORTED,
};

void *mori_rst_links_build(const char *project, const char *repo, const cbm_gbuf_t *graph,
                           const cbm_doclink_file_t *files, int count, int run_count);
void mori_rst_links_destroy(void *index);
bool mori_rst_links_resolve(const void *index, const void *md, int run_file, const char *raw,
                            int syntax, const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out);

typedef struct {
    void *rust;
    void *md;
} rst_index_t;

static void *rst_build(const cbm_doclink_build_in_t *in) {
    if (!in->ctx || !in->ctx->project_name) {
        return NULL;
    }
    rst_index_t *index = cbm_alloc(CBM_MEM_CLASS_OTHER, sizeof(*index));
    if (!index) {
        return NULL;
    }
    index->md = cbm_doclink_md_resolver.build(in);
    if (!index->md) {
        cbm_free(CBM_MEM_CLASS_OTHER, index);
        return NULL;
    }
    index->rust = mori_rst_links_build(in->ctx->project_name, in->ctx->repo_path, in->graph,
                                      in->files, in->file_count, in->run_file_count);
    if (!index->rust) {
        cbm_doclink_md_resolver.destroy(index->md);
        cbm_free(CBM_MEM_CLASS_OTHER, index);
        return NULL;
    }
    return index;
}

static void rst_destroy(void *opaque) {
    rst_index_t *index = opaque;
    if (index) {
        mori_rst_links_destroy(index->rust);
        cbm_doclink_md_resolver.destroy(index->md);
        cbm_free(CBM_MEM_CLASS_OTHER, index);
    }
}

static int rst_syntax(int syntax) {
    switch (syntax) {
    case CBM_DOCLINK_RST_ROLE:
        return RST_ROLE;
    case CBM_DOCLINK_RST_OBJECT:
        return RST_OBJECT;
    case CBM_DOCLINK_RST_AUTODOC:
        return RST_AUTODOC;
    case CBM_DOCLINK_RST_INCLUDE:
        return RST_INCLUDE;
    case CBM_DOCLINK_RST_LITERALINCLUDE:
        return RST_LITERALINCLUDE;
    case CBM_DOCLINK_RST_KERNEL_DOC:
        return RST_KERNEL_DOC;
    case CBM_DOCLINK_MD_SUPERSEDES:
    case CBM_DOCLINK_MD_SUPERSEDES_PROSE:
    case CBM_DOCLINK_RST_CODE_PATH:
    case CBM_DOCLINK_RST_CODE_NAME:
        return RST_DELEGATE;
    default:
        return cbm_doclink_md_twin(syntax) != CBM_DOCLINK_NONE ? RST_DELEGATE : RST_UNSUPPORTED;
    }
}

static void rst_resolve(const void *opaque, void *state, int run_file, const CBMDocLink *link,
                        const cbm_gbuf_t *graph, cbm_doclink_outcome_t *out) {
    (void)state;
    const rst_index_t *index = opaque;
    out->kind = CBM_DOCLINK_LOCAL;
    if (mori_rst_links_resolve(index->rust, index->md, run_file, link->raw,
                               rst_syntax(link->syntax), graph, out)) {
        return;
    }
    if (link->syntax == CBM_DOCLINK_MD_SUPERSEDES ||
        link->syntax == CBM_DOCLINK_MD_SUPERSEDES_PROSE ||
        cbm_doclink_md_twin(link->syntax) != CBM_DOCLINK_NONE) {
        cbm_doclink_md_resolver.resolve(index->md, NULL, run_file, link, graph, out);
    } else if (link->syntax == CBM_DOCLINK_RST_CODE_PATH || link->syntax == CBM_DOCLINK_RST_CODE_NAME) {
        CBMDocLink md = *link;
        md.syntax = link->syntax == CBM_DOCLINK_RST_CODE_PATH ? CBM_DOCLINK_MD_CODE_PATH
                                                              : CBM_DOCLINK_MD_CODE_NAME;
        cbm_doclink_md_resolver.resolve(index->md, NULL, run_file, &md, graph, out);
    }
}

const cbm_doclink_resolver_t cbm_doclink_rst_resolver = {
    .langs = {CBM_LANG_RST, CBM_LANG_PYTHON},
    .lang_count = 2,
    .scope_tag = CBM_DOCLINK_PY_SCOPE_TAG,
    .build = rst_build,
    .destroy = rst_destroy,
    .resolve = rst_resolve,
    .via = "rst",
};
