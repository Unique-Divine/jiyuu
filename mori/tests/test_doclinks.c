/*
 * test_doclinks.c — Tests for markdown → file reference linking.
 *
 * Unit-test approach mirrors test_configlink.c: create real files in a
 * tmpdir (the pass reads content from disk), set up File nodes in a gbuf,
 * run the pass, check REFERENCES_FILE edges.
 */
#include "../src/foundation/compat.h"
#include "test_framework.h"
#include "test_helpers.h"
#include "test_doc_mentions_helpers.h"
#include "pipeline/pipeline.h"
#include "pipeline/pipeline_internal.h"
#include "graph_buffer/graph_buffer.h"
#include "foundation/log.h"

#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <stdatomic.h>

/* ── Helpers ─────────────────────────────────────────────────────── */

/* Run the pass with a minimal ctx (same shape as run_configlink). */
static int run_doclinks_with_cancel(cbm_gbuf_t *gb, const char *project, const char *repo_path,
                                    bool cancel) {
    atomic_int cancelled;
    atomic_init(&cancelled, cancel);
    cbm_pipeline_ctx_t ctx = {
        .project_name = project,
        .repo_path = repo_path,
        .gbuf = gb,
        .cancelled = &cancelled,
    };
    return cbm_pipeline_pass_doclinks(&ctx);
}

static int run_doclinks(cbm_gbuf_t *gb, const char *project, const char *repo_path) {
    return run_doclinks_with_cancel(gb, project, repo_path, false);
}

/* Create a File node the way pass_structure does: QN via fqn_compute with
 * "__file__", file_path = repo-relative path. Returns the node id. */
static int64_t add_file_node(cbm_gbuf_t *gb, const char *project, const char *rel) {
    char *qn = cbm_pipeline_fqn_compute(project, rel, "__file__");
    const char *slash = strrchr(rel, '/');
    const char *basename = slash ? slash + 1 : rel;
    int64_t id = cbm_gbuf_upsert_node(gb, "File", basename, qn, rel, 0, 0, NULL);
    free(qn);
    return id;
}

/* Find the REFERENCES_FILE edge between two node ids. NULL if absent. */
static const cbm_gbuf_edge_t *find_ref_edge(cbm_gbuf_t *gb, int64_t src, int64_t tgt) {
    const cbm_gbuf_edge_t **edges = NULL;
    int count = 0;
    cbm_gbuf_find_edges_by_type(gb, "REFERENCES_FILE", &edges, &count);
    for (int i = 0; i < count; i++) {
        if (edges[i]->source_id == src && edges[i]->target_id == tgt) {
            return edges[i];
        }
    }
    return NULL;
}

/* True when the edge's props JSON carries the given strategy. */
static bool edge_has_strategy(const cbm_gbuf_edge_t *e, const char *strategy) {
    char needle[64];
    snprintf(needle, sizeof(needle), "\"strategy\":\"%s\"", strategy);
    return e && e->properties_json && strstr(e->properties_json, needle) != NULL;
}

/* Total REFERENCES_FILE edge count. */
static int ref_edge_count(cbm_gbuf_t *gb) {
    return cbm_gbuf_edge_count_by_type(gb, "REFERENCES_FILE");
}

/* Fixture: tmpdir + project + gbuf. */
typedef struct {
    char tmpdir[256];
    char *project;
    cbm_gbuf_t *gb;
} dl_fix_t;

static bool dl_fix_init(dl_fix_t *fx) {
    snprintf(fx->tmpdir, sizeof(fx->tmpdir), "/tmp/cbm_doclinks_XXXXXX");
    if (!cbm_mkdtemp(fx->tmpdir)) {
        return false;
    }
    fx->project = cbm_project_name_from_path(fx->tmpdir);
    fx->gb = cbm_gbuf_new(fx->project, fx->tmpdir);
    return fx->gb != NULL;
}

static void dl_fix_free(dl_fix_t *fx) {
    cbm_gbuf_free(fx->gb);
    free(fx->project);
    th_rmtree(fx->tmpdir);
}

/* ── Markdown: inline link ───────────────────────────────────────── */

TEST(doclinks_md_inline_link) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "docs/guide.md"),
                  "# Guide\n\nSee [the build script](../scripts/build.sh) for details.\n");
    th_write_file(TH_PATH(fx.tmpdir, "scripts/build.sh"), "#!/bin/sh\necho build\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "docs/guide.md");
    int64_t script_id = add_file_node(fx.gb, fx.project, "scripts/build.sh");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_GT(n, 0);

    const cbm_gbuf_edge_t *e = find_ref_edge(fx.gb, doc_id, script_id);
    ASSERT_NOT_NULL(e);
    ASSERT_TRUE(edge_has_strategy(e, "md_inline_link"));
    ASSERT_NOT_NULL(strstr(e->properties_json, "\"confidence\":0.95"));

    dl_fix_free(&fx);
    PASS();
}

/* ── Markdown: backtick path ─────────────────────────────────────── */

TEST(doclinks_md_backtick_path) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "Run `scripts/build.sh` before pushing. `not_a_file.xyz` is unknown.\n");
    th_write_file(TH_PATH(fx.tmpdir, "scripts/build.sh"), "#!/bin/sh\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "README.md");
    int64_t script_id = add_file_node(fx.gb, fx.project, "scripts/build.sh");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);

    const cbm_gbuf_edge_t *e = find_ref_edge(fx.gb, doc_id, script_id);
    ASSERT_NOT_NULL(e);
    ASSERT_TRUE(edge_has_strategy(e, "md_backtick_path"));
    /* `not_a_file.xyz` has no File node → no invented target */
    ASSERT_EQ(ref_edge_count(fx.gb), 1);

    dl_fix_free(&fx);
    PASS();
}

/* ── Markdown: bare mention ──────────────────────────────────────── */

TEST(doclinks_md_bare_mention) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "STANDARDS.md"),
                  "All handlers live in src/handlers.c and follow the pattern there.\n");
    th_write_file(TH_PATH(fx.tmpdir, "src/handlers.c"), "int h(void) { return 0; }\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "STANDARDS.md");
    int64_t code_id = add_file_node(fx.gb, fx.project, "src/handlers.c");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);

    const cbm_gbuf_edge_t *e = find_ref_edge(fx.gb, doc_id, code_id);
    ASSERT_NOT_NULL(e);
    ASSERT_TRUE(edge_has_strategy(e, "md_bare_mention"));
    ASSERT_NOT_NULL(strstr(e->properties_json, "\"confidence\":0.70"));

    dl_fix_free(&fx);
    PASS();
}

/* ── Markdown: non-file links ignored (http / mailto / #anchor) ──── */

TEST(doclinks_md_non_file_link_ignored) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "See [the site](https://example.com/scripts/build.sh) or\n"
                  "[mail us](mailto:dev@example.com) or [below](#usage).\n");
    th_write_file(TH_PATH(fx.tmpdir, "scripts/build.sh"), "#!/bin/sh\n");

    add_file_node(fx.gb, fx.project, "README.md");
    add_file_node(fx.gb, fx.project, "scripts/build.sh");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);

    dl_fix_free(&fx);
    PASS();
}

/* ── Markdown: anchor suffix on a file link still resolves ───────── */

TEST(doclinks_md_link_with_anchor_resolves_file) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "docs/a.md"), "See [setup](../INSTALL.md#quick-start).\n");
    th_write_file(TH_PATH(fx.tmpdir, "INSTALL.md"), "# Install\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "docs/a.md");
    int64_t tgt_id = add_file_node(fx.gb, fx.project, "INSTALL.md");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_NOT_NULL(find_ref_edge(fx.gb, doc_id, tgt_id));

    dl_fix_free(&fx);
    PASS();
}

/* ── Dedupe: repeated references collapse to one counted edge ────── */

TEST(doclinks_dedupe_keeps_count) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "Use [build](scripts/build.sh) daily.\n"
                  "Run `scripts/build.sh` first, then scripts/build.sh again.\n");
    th_write_file(TH_PATH(fx.tmpdir, "scripts/build.sh"), "#!/bin/sh\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "README.md");
    int64_t script_id = add_file_node(fx.gb, fx.project, "scripts/build.sh");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    /* three matches, ONE edge */
    ASSERT_EQ(n, 1);
    ASSERT_EQ(ref_edge_count(fx.gb), 1);

    const cbm_gbuf_edge_t *e = find_ref_edge(fx.gb, doc_id, script_id);
    ASSERT_NOT_NULL(e);
    ASSERT_NOT_NULL(strstr(e->properties_json, "\"count\":3"));
    /* highest-confidence match kind wins the edge label */
    ASSERT_TRUE(edge_has_strategy(e, "md_inline_link"));
    ASSERT_NOT_NULL(strstr(e->properties_json, "\"confidence\":0.95"));

    dl_fix_free(&fx);
    PASS();
}

/* ── Path resolution: relative to the referencing file's directory ── */

TEST(doclinks_resolves_relative_to_file_dir) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    /* docs/deep/page.md links an upward "../../src/main.c" path and a
     * sibling-relative "notes.md" path, neither repo-root-relative. */
    th_write_file(TH_PATH(fx.tmpdir, "docs/deep/page.md"),
                  "See [main](../../src/main.c) and [notes](notes.md).\n");
    th_write_file(TH_PATH(fx.tmpdir, "docs/deep/notes.md"), "# notes\n");
    th_write_file(TH_PATH(fx.tmpdir, "src/main.c"), "int main(void) { return 0; }\n");

    int64_t page_id = add_file_node(fx.gb, fx.project, "docs/deep/page.md");
    int64_t notes_id = add_file_node(fx.gb, fx.project, "docs/deep/notes.md");
    int64_t main_id = add_file_node(fx.gb, fx.project, "src/main.c");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);

    ASSERT_NOT_NULL(find_ref_edge(fx.gb, page_id, main_id));
    ASSERT_NOT_NULL(find_ref_edge(fx.gb, page_id, notes_id));

    dl_fix_free(&fx);
    PASS();
}

/* ── Never invent nodes: unresolvable targets produce nothing ────── */

TEST(doclinks_unresolvable_target_no_edge) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "See [gone](docs/removed.md) and `also/missing.sh`.\n");

    add_file_node(fx.gb, fx.project, "README.md");

    int node_count_before = cbm_gbuf_node_count(fx.gb);
    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);
    ASSERT_EQ(cbm_gbuf_node_count(fx.gb), node_count_before);

    dl_fix_free(&fx);
    PASS();
}

/* ── NULL repo_path (configlink-style unit setups) is a clean skip ── */

TEST(doclinks_null_repo_path_skips) {
    cbm_gbuf_t *gb = cbm_gbuf_new("test", "/tmp/test");
    add_file_node(gb, "test", "README.md");
    int n = run_doclinks(gb, "test", NULL);
    ASSERT_EQ(n, 0);
    cbm_gbuf_free(gb);
    PASS();
}

/* ── Rooted "/x" resolves against the repo root ONLY ─────────────── */

TEST(doclinks_rooted_reference_skips_directory_join) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    /* docs/guide.md links "/README.md" (repo-root-relative by doc
     * convention). Both docs/README.md and the root README.md exist: a
     * rooted reference must resolve to the root file, never to a
     * same-named file in the referencing directory. */
    th_write_file(TH_PATH(fx.tmpdir, "docs/guide.md"), "See [home](/README.md).\n");
    th_write_file(TH_PATH(fx.tmpdir, "docs/README.md"), "# Wrong target\n");
    th_write_file(TH_PATH(fx.tmpdir, "README.md"), "# Root\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "docs/guide.md");
    int64_t docs_readme_id = add_file_node(fx.gb, fx.project, "docs/README.md");
    int64_t root_readme_id = add_file_node(fx.gb, fx.project, "README.md");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);

    ASSERT_NOT_NULL(find_ref_edge(fx.gb, doc_id, root_readme_id));
    ASSERT_NULL(find_ref_edge(fx.gb, doc_id, docs_readme_id));

    dl_fix_free(&fx);
    PASS();
}

/* ── Explicit "./x" resolves against the referencing dir ONLY ────── */

TEST(doclinks_explicit_relative_no_root_fallback) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    /* docs/a.md links "./config.md". docs/config.md does not exist, but a
     * root config.md does — an explicit "./" reference must not fall back
     * to an unrelated same-named file at the repo root. */
    th_write_file(TH_PATH(fx.tmpdir, "docs/a.md"), "See [cfg](./config.md).\n");
    th_write_file(TH_PATH(fx.tmpdir, "config.md"), "# Root config\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "docs/a.md");
    add_file_node(fx.gb, fx.project, "config.md");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);
    (void)doc_id;

    dl_fix_free(&fx);
    PASS();
}

/* ── A line past the old 4 KiB copy cap is scanned in full ───────── */

TEST(doclinks_long_line_no_truncation) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    /* Padding + "src/foo.cpp" (no trailing newline) straddles the old
     * CBM_SZ_4K line-copy cap so that, under the old bug, the copy cut
     * exactly after "src/foo.c" and dropped "pp": a bare mention of
     * src/foo.cpp silently became a reference to the wrong file. Both
     * files exist so a wrong match is observable. */
    enum { FILLER_WORDS = 681 }; /* 681 * strlen("lorem ") == 4086 */
    char content[CBM_SZ_4K * 2];
    size_t pos = 0;
    for (int i = 0; i < FILLER_WORDS; i++) {
        memcpy(content + pos, "lorem ", 6);
        pos += 6;
    }
    ASSERT_EQ((int)pos, 4086);
    memcpy(content + pos, "src/foo.cpp", 11);
    pos += 11;
    content[pos] = '\0';

    th_write_file(TH_PATH(fx.tmpdir, "README.md"), content);
    th_write_file(TH_PATH(fx.tmpdir, "src/foo.c"), "// wrong target\n");
    th_write_file(TH_PATH(fx.tmpdir, "src/foo.cpp"), "// right target\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "README.md");
    int64_t short_id = add_file_node(fx.gb, fx.project, "src/foo.c");
    int64_t long_id = add_file_node(fx.gb, fx.project, "src/foo.cpp");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);

    ASSERT_NOT_NULL(find_ref_edge(fx.gb, doc_id, long_id));
    ASSERT_NULL(find_ref_edge(fx.gb, doc_id, short_id));

    dl_fix_free(&fx);
    PASS();
}

/* ── More than the old 256-target cap: nothing is dropped ────────── */

TEST(doclinks_many_distinct_targets_no_cap) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    enum { TARGETS = 300 }; /* > the old DOCLINK_MAX_REFS (256) */
    char content[TARGETS * 24];
    size_t pos = 0;
    int64_t doc_id = add_file_node(fx.gb, fx.project, "MANY.md");
    for (int i = 0; i < TARGETS; i++) {
        char rel[32];
        char line[40];
        snprintf(rel, sizeof(rel), "gen/f%03d.txt", i);
        th_write_file(TH_PATH(fx.tmpdir, rel), "x\n");
        add_file_node(fx.gb, fx.project, rel);
        int n = snprintf(line, sizeof(line), "%s\n", rel);
        memcpy(content + pos, line, (size_t)n);
        pos += (size_t)n;
    }
    content[pos] = '\0';
    th_write_file(TH_PATH(fx.tmpdir, "MANY.md"), content);

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, TARGETS);
    ASSERT_EQ(ref_edge_count(fx.gb), TARGETS);
    (void)doc_id;

    dl_fix_free(&fx);
    PASS();
}

/* ── ".." past the repo root is dropped, not resolved ────────────── */

TEST(doclinks_dotdot_escaping_root_dropped) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    /* README.md sits at the repo root (depth 0): "../outside.md" has
     * nowhere to go up from and must be dropped, not resolved. */
    th_write_file(TH_PATH(fx.tmpdir, "README.md"), "See [x](../outside.md).\n");

    add_file_node(fx.gb, fx.project, "README.md");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);

    dl_fix_free(&fx);
    PASS();
}

/* ── A bare URL in prose is not mistaken for a repo file path ────── */

TEST(doclinks_bare_url_in_prose_no_edge) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "Fetch it from http://host/path/file.c directly.\n");
    th_write_file(TH_PATH(fx.tmpdir, "path/file.c"), "int x;\n");

    add_file_node(fx.gb, fx.project, "README.md");
    add_file_node(fx.gb, fx.project, "path/file.c");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);

    dl_fix_free(&fx);
    PASS();
}

/* ── Exact-path matching: a bare basename never fuzzy-binds ──────── */

TEST(doclinks_backtick_basename_does_not_fuzzy_match) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    /* `main.c` in docs/ must resolve against docs/main.c or the repo-root
     * main.c ONLY (exact path match) — never against src/main.c just
     * because the basename matches. */
    th_write_file(TH_PATH(fx.tmpdir, "docs/a.md"), "See `main.c` for the entry point.\n");
    th_write_file(TH_PATH(fx.tmpdir, "src/main.c"), "int main(void) { return 0; }\n");

    add_file_node(fx.gb, fx.project, "docs/a.md");
    add_file_node(fx.gb, fx.project, "src/main.c");

    int n = run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_EQ(n, 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);

    dl_fix_free(&fx);
    PASS();
}

/* ── CRLF line endings do not corrupt a matched target ───────────── */

TEST(doclinks_crlf_line_endings) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "# Title\r\nSee [build](scripts/build.sh) for details.\r\n");
    th_write_file(TH_PATH(fx.tmpdir, "scripts/build.sh"), "#!/bin/sh\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "README.md");
    int64_t script_id = add_file_node(fx.gb, fx.project, "scripts/build.sh");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);
    ASSERT_NOT_NULL(find_ref_edge(fx.gb, doc_id, script_id));

    dl_fix_free(&fx);
    PASS();
}

/* ── Fenced code blocks are scanned like prose (pinned, not fixed) ── */

TEST(doclinks_fenced_code_block_bare_mention_pinned) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"),
                  "Build it:\n\n```\ngcc src/main.c -o out\n```\n");
    th_write_file(TH_PATH(fx.tmpdir, "src/main.c"), "int main(void) { return 0; }\n");

    int64_t doc_id = add_file_node(fx.gb, fx.project, "README.md");
    int64_t code_id = add_file_node(fx.gb, fx.project, "src/main.c");

    run_doclinks(fx.gb, fx.project, fx.tmpdir);

    const cbm_gbuf_edge_t *e = find_ref_edge(fx.gb, doc_id, code_id);
    ASSERT_NOT_NULL(e);
    ASSERT_TRUE(edge_has_strategy(e, "md_bare_mention"));
    ASSERT_NOT_NULL(strstr(e->properties_json, "\"confidence\":0.70"));

    dl_fix_free(&fx);
    PASS();
}

TEST(doclinks_cancelled_before_first_file) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "README.md"), "[build](scripts/build.sh)\n");
    add_file_node(fx.gb, fx.project, "README.md");
    add_file_node(fx.gb, fx.project, "scripts/build.sh");

    ASSERT_EQ(run_doclinks_with_cancel(fx.gb, fx.project, fx.tmpdir, true), 0);
    ASSERT_EQ(ref_edge_count(fx.gb), 0);

    dl_fix_free(&fx);
    PASS();
}

TEST(doclinks_emits_in_file_then_target_id_order) {
    dl_fix_t fx;
    ASSERT_TRUE(dl_fix_init(&fx));

    th_write_file(TH_PATH(fx.tmpdir, "z-first.mdx"), "[two](two.sh) [one](one.sh)\n");
    th_write_file(TH_PATH(fx.tmpdir, "a-second.md"), "[one](one.sh)\n");
    int64_t first = add_file_node(fx.gb, fx.project, "z-first.mdx");
    int64_t second = add_file_node(fx.gb, fx.project, "a-second.md");
    int64_t one = add_file_node(fx.gb, fx.project, "one.sh");
    int64_t two = add_file_node(fx.gb, fx.project, "two.sh");

    ASSERT_EQ(run_doclinks(fx.gb, fx.project, fx.tmpdir), 3);
    const cbm_gbuf_edge_t *first_one = find_ref_edge(fx.gb, first, one);
    const cbm_gbuf_edge_t *first_two = find_ref_edge(fx.gb, first, two);
    const cbm_gbuf_edge_t *second_one = find_ref_edge(fx.gb, second, one);
    ASSERT_NOT_NULL(first_one);
    ASSERT_NOT_NULL(first_two);
    ASSERT_NOT_NULL(second_one);
    ASSERT_LT(first_one->id, first_two->id);
    ASSERT_LT(first_two->id, second_one->id);

    dl_fix_free(&fx);
    PASS();
}

static void doclinks_write_rs_fixture(const char *tmp) {
    th_write_file(TH_PATH(tmp, "Cargo.toml"),
                  "[package]\nname = \"line-index\"\nedition = \"2021\"\n");
    th_write_file(TH_PATH(tmp, "src/empty.rs"), "");
    th_write_file(TH_PATH(tmp, "src/lib.rs"),
                  "pub mod empty;\n"
                  "pub struct Root;\n"
                  "pub mod outer { pub mod inner {\n"
                  "    pub struct Inner;\n"
                  "    impl Inner {\n"
                  "        pub fn answer(&self) {}\n"
                  "        /// [`Self::answer`] [`Inner`]\n"
                  "        /// [`Self::answer`]\n"
                  "        pub fn documented(&self) {}\n"
                  "    }\n"
                  "    /// [`r#type`] [FirstMissing]\n"
                  "    /// [SecondMissing]\n"
                  "    pub fn with_param(r#type: u32) {}\n"
                  "} }\n"
                  "#[cfg(test)]\n"
                  "pub fn test_helper() {}\n"
                  "/// [test_helper()]\n"
                  "#[test]\n"
                  "pub fn test_source() {}\n"
                  "/// [`Root`] [test_helper()]\n"
                  "pub fn after_modules() {}\n");
}

TEST(doclinks_rs_line_indexes_repository) {
    char tmp[] = "/tmp/cbm_dlrs_lines_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    doclinks_write_rs_fixture(tmp);

    char db[512];
    snprintf(db, sizeof(db), "%s/rust.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "documented", "answer", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":7"));
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    ASSERT_EQ(dm_mentions_from(db, "documented"), 2);
    ASSERT_EQ(dm_mentions_from(db, "after_modules"), 1);
    ASSERT_EQ(dm_mentions_from(db, "test_source"), 1);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved WHERE raw = 'r#type'"), 0);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved "
                                "WHERE raw = 'test_helper()' AND reason = 'test_only_target'"),
              1);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved a "
                                "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                                "WHERE a.raw = 'FirstMissing' AND b.raw = 'SecondMissing'"),
              1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_rs_line_indexes_bounds) {
    const char *path = "src/lib.rs";
    CBMFileResult *file = dm_extract("pub struct Root;\n", CBM_LANG_RUST, path);
    ASSERT_NOT_NULL(file);
    ASSERT_NOT_NULL(file->doc_scope);
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Struct", "Root", "p.src.lib.Root", path, 1, 1, NULL),
              0);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_file_t files[] = {{.rel_path = path, .scope = file->doc_scope, .run_file = 0}};
    cbm_doclink_build_in_t in = {.ctx = &ctx, .graph = graph, .files = files};
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_rs_resolver;
    CBMDocLink link = {.raw = "Root", .source_qn = "p.src.lib.Root"};
    for (int file_count = 0; file_count <= 1; file_count++) {
        in.file_count = file_count;
        in.run_file_count = file_count;
        void *index = resolver->build(&in);
        ASSERT_NOT_NULL(index);
        for (int run_file = -1; run_file <= 1; run_file++) {
            const uint32_t lines[] = {0, 1, 2, UINT32_MAX};
            for (size_t i = 0; i < sizeof(lines) / sizeof(lines[0]); i++) {
                link.def_line = lines[i];
                cbm_doclink_outcome_t out = {0};
                resolver->resolve(index, NULL, run_file, &link, graph, &out);
                if (file_count == 1 && run_file == 0) {
                    ASSERT_EQ(out.kind, CBM_DOCLINK_EDGE);
                    ASSERT_NOT_NULL(out.target);
                    ASSERT_STR_EQ(out.target->qualified_name, "p.src.lib.Root");
                } else {
                    ASSERT_EQ(out.kind, CBM_DOCLINK_UNRESOLVED);
                    ASSERT_EQ(out.reason, CBM_DOCLINK_REASON_MISSING);
                    ASSERT_NULL(out.target);
                    ASSERT_FALSE(out.exact);
                }
            }
        }
        resolver->destroy(index);
    }
    cbm_gbuf_free(graph);
    cbm_free_result(file);
    PASS();
}

TEST(doclinks_rs_reference_repository) {
    char tmp[] = "/tmp/cbm_dlrs_ref_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    doclinks_write_rs_fixture(tmp);
    th_write_file(TH_PATH(tmp, "src/empty.rs"),
                  "//! [`crate::Root`] [`crate::Root`]\n"
                  "//! [`Root(x)`]\n"
                  "pub struct Extra;\n");
    char db[512];
    snprintf(db, sizeof(db), "%s/rust.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved "
                                 "WHERE rel_path = 'src/empty.rs' AND raw = 'Root(x)' "
                                 "AND reason = 'unparseable'"),
              1);
    char props[256];
    int n;
    dm_edge(db, "src.empty.rs.__file__", "src.lib.Root", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":1"));
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"exact\""));
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_rs_reference_notes_and_bounds) {
    const char *path = "src/lib.rs";
    CBMFileResult *file = dm_extract("pub struct Root;\npub fn documented() {}\n", CBM_LANG_RUST,
                                     path);
    ASSERT_NOT_NULL(file);
    ASSERT_NOT_NULL(file->doc_scope);
    char scope[1024];
    int len = snprintf(scope, sizeof(scope), "%s\nP\t3\tother\nP\t2\tr#shadow,more\n"
                                             "P\t2\tthird\nZ\t2\tdocumented\nE\t4\n",
                       file->doc_scope);
    ASSERT_GT(len, 0);
    ASSERT_LT(len, (int)sizeof(scope));
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Struct", "Root", "p.src.lib.Root", path, 1, 1, NULL),
              0);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_file_t files[] = {{.rel_path = path, .scope = scope, .run_file = 0}};
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 1, .run_file_count = 1,
    };
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_rs_resolver;
    void *index = resolver->build(&in);
    ASSERT_NOT_NULL(index);

    char too_long[CBM_DOCLINK_RS_RAW_CAP + 1];
    memset(too_long, 'a', sizeof(too_long) - 1);
    too_long[sizeof(too_long) - 1] = '\0';
    static const char *source = "p.src.lib.documented";
    const struct {
        const char *raw;
        const char *qn;
        uint32_t line;
        uint16_t flags;
        cbm_doclink_kind_t kind;
        int reason;
    } cases[] = {
        {"Root", source, 1, 0, CBM_DOCLINK_EDGE, 0},
        {"Root", source, 2, 0, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"Root", NULL, 2, 0, CBM_DOCLINK_EDGE, 0},
        {"Root", "p.other.documented", 2, 0, CBM_DOCLINK_EDGE, 0},
        {"r#shadow", source, 2, 0, CBM_DOCLINK_LOCAL, 0},
        {"third", source, 2, 0, CBM_DOCLINK_LOCAL, 0},
        // This file has no Cargo manifest, so unresolved extern names are graph gaps.
        {"r#shadow", source, 3, 0, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"Root", source, 4, 0, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"Root", source, UINT32_MAX, CBM_DOCLINK_FLAG_FILE, CBM_DOCLINK_EDGE, 0},
        {"bad path", source, 4, 0, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_UNPARSEABLE},
        {too_long, source, 1, 0, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_UNPARSEABLE},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const CBMDocLink link = {.raw = cases[i].raw,
                                 .source_qn = cases[i].qn,
                                 .def_line = cases[i].line,
                                 .flags = cases[i].flags};
        cbm_doclink_outcome_t out = {0};
        resolver->resolve(index, NULL, 0, &link, graph, &out);
        ASSERT_EQ(out.kind, cases[i].kind);
        ASSERT_FALSE(out.exact);
        if (out.kind == CBM_DOCLINK_EDGE) {
            ASSERT_NOT_NULL(out.target);
            ASSERT_STR_EQ(out.target->qualified_name, "p.src.lib.Root");
        } else {
            ASSERT_NULL(out.target);
            if (out.kind == CBM_DOCLINK_UNRESOLVED) {
                ASSERT_EQ(out.reason, cases[i].reason);
            }
        }
    }
    resolver->destroy(index);
    cbm_gbuf_free(graph);
    cbm_free_result(file);
    PASS();
}

TEST(doclinks_rs_scope_repository) {
    char tmp[] = "/tmp/cbm_dlrs_scope_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Cargo.toml"),
                  "[package]\nname = \"scope-fixture\"\nedition = \"2021\"\n");
    th_write_file(TH_PATH(tmp, "src/empty.rs"), "");
    th_write_file(TH_PATH(tmp, "src/inner.rs"), "pub struct Target;\n");
    th_write_file(TH_PATH(tmp, "src/lib.rs"),
                  "pub mod empty;\n"
                  "pub mod inner;\n"
                  "pub use crate::inner::Target as Alias;\n"
                  "pub use crate::unknown::Target as Broken;\n"
                  "macro_rules! generate { () => { pub struct Generated; } }\n"
                  "generate!();\n"
                  "pub struct Data { pub field: u32 }\n"
                  "impl Data { pub fn work(&self) {} }\n"
                  "/// [Alias] [inner::Target] [Broken] [Generated]\n"
                  "/// [Data::work] [Data::field] [MissingOne]\n"
                  "/// [MissingTwo]\n"
                  "pub struct Links;\n");
    char db[512];
    snprintf(db, sizeof(db), "%s/rust.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Links", "inner.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":9"));
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Links", "src.lib.Data.work", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":10"));
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved "
                                "WHERE raw IN ('Broken', 'Generated') AND reason = 'graph_gap'"),
              2);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved a "
                                "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                                "WHERE a.raw = 'MissingOne' AND b.raw = 'MissingTwo'"),
              1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_rs_scope_bounds) {
    const char *path = "src/lib.rs";
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Struct", "Root", "p.src.lib.Root", path, 1, 1, NULL),
              0);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    cbm_doclink_file_t files[] = {{.rel_path = path, .run_file = 0}};
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 1, .run_file_count = 1,
    };
    const CBMDocLink link = {.raw = "Root", .source_qn = "p.src.lib.Documented", .def_line = 1};
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_rs_resolver;
    const struct {
        const char *blob;
        cbm_doclink_kind_t kind;
    } cases[] = {
        {NULL, CBM_DOCLINK_UNRESOLVED},
        {"", CBM_DOCLINK_UNRESOLVED},
        {"rs1", CBM_DOCLINK_UNRESOLVED},
        {"rs10\nT\t0\t1\t1\tp\tS\tRoot\tS=\t-", CBM_DOCLINK_UNRESOLVED},
        {"rs1\nC\nT\t0\t1\t1\tp\tS\tRoot\tS=\t-", CBM_DOCLINK_UNRESOLVED},
        {"rs1\nT\t0\t1\t1\tp\tS\tRoot\tS=\t-", CBM_DOCLINK_EDGE},
        {"rs1\nN\t2147483648\t0\t1\t4\tp\tbad\n"
         "T\t0\t1\t1\tp\tS\tRoot\tS=\t-\textra\n", CBM_DOCLINK_EDGE},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        files[0].scope = cases[i].blob;
        void *index = resolver->build(&in);
        ASSERT_NOT_NULL(index);
        cbm_doclink_outcome_t out = {0};
        resolver->resolve(index, NULL, 0, &link, graph, &out);
        ASSERT_EQ(out.kind, cases[i].kind);
        ASSERT_FALSE(out.exact);
        if (out.kind == CBM_DOCLINK_EDGE) {
            ASSERT_NOT_NULL(out.target);
            ASSERT_STR_EQ(out.target->qualified_name, "p.src.lib.Root");
        } else {
            ASSERT_EQ(out.reason, CBM_DOCLINK_REASON_GRAPH_GAP);
            ASSERT_NULL(out.target);
        }
        resolver->destroy(index);
    }
    cbm_gbuf_free(graph);
    PASS();
}

TEST(doclinks_rs_binding_repository) {
    char tmp[] = "/tmp/cbm_dlrs_bindings_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Cargo.toml"),
                  "[package]\nname = \"binding-fixture\"\nedition = \"2021\"\n");
    th_write_file(TH_PATH(tmp, "src/empty.rs"), "");
    th_write_file(TH_PATH(tmp, "src/defs.rs"),
                  "pub struct Tool;\n"
                  "impl Tool { pub fn first(&self) {} pub fn second(&self) {} }\n");
    th_write_file(TH_PATH(tmp, "src/lib.rs"),
                  "pub mod defs;\n"
                  "pub use self::Renamed as Again;\n"
                  "pub use crate::defs::Tool as Renamed;\n"
                  "pub type Alias = Again;\n"
                  "pub enum Tone { Light, Dark }\n"
                  "pub use Tone::*;\n"
                  "/// [Again] [Renamed] [Alias::second] [Alias::first]\n"
                  "/// [Tone::Dark] [Dark] [MissingOne]\n"
                  "/// [MissingTwo]\n"
                  "pub struct Links;\n");
    char db[512];
    snprintf(db, sizeof(db), "%s/rust.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);
    char props[256];
    int n;
    dm_edge(db, "Links", "defs.Tool", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":7"));
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    const char *methods[] = {"defs.Tool.second", "defs.Tool.first"};
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        dm_edge(db, "Links", methods[i], props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        ASSERT_NOT_NULL(strstr(props, "\"line\":7"));
    }
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved "
                           "WHERE raw IN ('Tone::Dark', 'Dark') AND reason = 'graph_gap'"),
              2);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved a "
                                "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                                "WHERE a.raw = 'MissingOne' AND b.raw = 'MissingTwo'"),
              1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_rs_lookup_repository) {
    char tmp[] = "/tmp/cbm_dlrs_lookup_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Cargo.toml"),
                  "[package]\nname = \"lookup-fixture\"\nedition = \"2021\"\n");
    th_write_file(TH_PATH(tmp, "src/empty.rs"), "");
    th_write_file(TH_PATH(tmp, "src/lib.rs"),
                  "pub mod empty;\n"
                  "pub struct Root;\n"
                  "pub mod first { pub struct Twin; pub struct First; }\n"
                  "pub mod second { pub struct Twin; }\n"
                  "pub mod via { pub use crate::first::*; }\n"
                  "pub mod local {\n"
                  "    pub use crate::via::*;\n"
                  "    pub use crate::second::*;\n"
                  "    /// [crate::Root] [super::Root] [First] [Twin] [::std::vec::Vec]\n"
                  "    /// [MissingOne]\n"
                  "    /// [MissingTwo]\n"
                  "    pub struct Links;\n"
                  "}\n"
                  "pub mod wide;\n");
    th_write_file(TH_PATH(tmp, "src/wide.rs"),
                  "pub mod a { pub struct Crowd; } pub use self::a::*;\n"
                  "pub mod b { pub struct Crowd; } pub use self::b::*;\n"
                  "pub mod c { pub struct Crowd; } pub use self::c::*;\n"
                  "pub mod d { pub struct Crowd; } pub use self::d::*;\n"
                  "pub mod e { pub struct Crowd; } pub use self::e::*;\n"
                  "pub mod f { pub struct Crowd; } pub use self::f::*;\n"
                  "pub mod g { pub struct Crowd; } pub use self::g::*;\n"
                  "pub mod h { pub struct Crowd; } pub use self::h::*;\n"
                  "pub mod i { pub struct Crowd; } pub use self::i::*;\n"
                  "/// [Crowd]\n"
                  "pub struct Bounds;\n");
    char db[512];
    snprintf(db, sizeof(db), "%s/rust.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);
    char props[256];
    int n;
    dm_edge(db, "Links", "src.lib.Root", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":9"));
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Links", "src.lib.First", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":9"));
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved "
                                "WHERE raw IN ('Twin', 'Crowd') AND reason = 'ambiguous'"),
              2);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved a "
                                "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                                "WHERE a.raw = 'MissingOne' AND b.raw = 'MissingTwo'"),
              1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_rs_index_full_and_incremental) {
    char tmp[] = "/tmp/cbm_dlrs_index_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Cargo.toml"),
                  "[package]\nname = \"index-fixture\"\nedition = \"2021\"\n");
    th_write_file(TH_PATH(tmp, "src/definitions.rs"),
                  "pub struct First;\npub struct Second;\n");
    char db[512];
    snprintf(db, sizeof(db), "%s/rust.db", tmp);
    const char *sources[] = {
        "pub mod definitions;\n"
        "/// [definitions::First] [definitions::First]\n"
        "pub struct Links;\n",
        "pub mod definitions;\n"
        "/// [definitions::Second]\n"
        "pub struct Links;\n",
    };
    for (size_t pass = 0; pass < sizeof(sources) / sizeof(sources[0]); pass++) {
        th_write_file(TH_PATH(tmp, "src/lib.rs"), sources[pass]);
        cbm_pipeline_incremental_test_reset_faults();
        ASSERT_EQ(dm_index(tmp, db, NULL), 0);
        if (pass > 0) {
            ASSERT_EQ(cbm_pipeline_incremental_test_last_route(), CBM_INCREMENTAL_ROUTE_CLOSURE_REPAIR);
        }
        char props[256];
        int n;
        dm_edge(db, "Links", pass == 0 ? "definitions.First" : "definitions.Second",
                props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        ASSERT_NOT_NULL(strstr(props, "\"line\":2"));
        ASSERT_NOT_NULL(strstr(props, pass == 0 ? "\"count\":2" : "\"count\":1"));
        dm_edge(db, "Links", pass == 0 ? "definitions.Second" : "definitions.First",
                props, sizeof(props), &n);
        ASSERT_EQ(n, 0);
    }
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_scope_repository) {
    char tmp[] = "/tmp/cbm_dlcs_scope_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Target.cs"),
                  "namespace Library {\n"
                  "    public class Target<T> {\n"
                  "        public void Work<U>(U arg) { }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "namespace Client {\n"
                  "    using Library;\n"
                  "    /// <summary><see cref=\"Target{T}\"/> <see cref=\"Target{T}\"/>\n"
                  "    /// <see cref=\"Target{T}.Work{U}(U)\"/>\n"
                  "    /// <see cref=\"MissingFirst\"/>\n"
                  "    /// <see cref=\"MissingSecond\"/></summary>\n"
                  "    public class Docs { }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/scope.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Target.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":3"));
    dm_edge(db, "Docs.Docs", "Target.Target.Work", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    const char *edges_ordered =
        "SELECT count(*) FROM edges a JOIN edges b ON a.source_id = b.source_id AND a.id < b.id "
        "JOIN nodes s ON s.id = a.source_id JOIN nodes x ON x.id = a.target_id "
        "JOIN nodes y ON y.id = b.target_id WHERE a.type = 'MENTIONS' AND b.type = 'MENTIONS' "
        "AND s.qualified_name LIKE '%.Docs.Docs' AND x.qualified_name LIKE '%.Target.Target' "
        "AND y.qualified_name LIKE '%.Target.Target.Work'";
    ASSERT_EQ(dm_count(db, edges_ordered), 1);
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'MissingFirst' AND b.raw = 'MissingSecond' "
                          "AND a.reason = 'missing' AND b.reason = 'missing'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_scope_bounds) {
    const char *path = "Scope.cs";
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Class", "Local", "p.Scope.Local", path, 1, 8, NULL), 0);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    cbm_doclink_file_t files[] = {{.rel_path = path, .run_file = 0}};
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 1, .run_file_count = 1,
    };
    const CBMDocLink link = {.raw = "Local", .def_line = 4};
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    const struct {
        const char *scope;
        bool accepted;
        cbm_doclink_kind_t kind;
        int reason;
    } cases[] = {
        {NULL, true, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {"", false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\n", true, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {"cs1\n!\trejected", false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\n!\trejected\nQ\tLocal\n", true, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\n!\trejected\nQ\tLocal", false, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\n\n", false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\nT\t0\t1\t8\tc\t-\tLocal\t\t", true, CBM_DOCLINK_EDGE, 0},
        {"cs1\nT\t000000000\t1\t8\tc\t-\tLocal\t\t", false, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\nT\t0\t1\t8\tc\t0\tLocal\t\t", false, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\nT\t0\t1\t8\tc\t-\tLocal\t\t\nX\t5\t6\nX\t2\t5\nX\t3\t4", true,
         CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\nR\t1\t0\t1\t10\tLibrary.Nested", true, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_MISSING},
        {"cs1\nR\t1\t0\t1\t10\tLibrary..Nested", false, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_GRAPH_GAP},
        {"cs1\nR\t1\t1\t1\t10\tCycle", false, CBM_DOCLINK_UNRESOLVED,
         CBM_DOCLINK_REASON_GRAPH_GAP},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        files[0].scope = cases[i].scope;
        ASSERT_EQ(resolver->scope_accepted(cases[i].scope), cases[i].accepted);
        void *index = resolver->build(&in);
        ASSERT_NOT_NULL(index);
        cbm_doclink_outcome_t out = {0};
        resolver->resolve(index, NULL, 0, &link, graph, &out);
        ASSERT_EQ(out.kind, cases[i].kind);
        ASSERT_EQ(out.reason, cases[i].reason);
        ASSERT_EQ(out.target_first, 0);
        ASSERT_EQ(out.target_last, 0);
        if (out.kind == CBM_DOCLINK_EDGE) {
            ASSERT_NOT_NULL(out.target);
            ASSERT_STR_EQ(out.target->qualified_name, "p.Scope.Local");
            ASSERT_FALSE(out.exact);
        }
        resolver->destroy(index);
    }
    cbm_gbuf_free(graph);
    PASS();
}

TEST(doclinks_cs_source_location) {
    const char *path = "Context.cs";
    CBMFileResult *source = dm_extract(
        "namespace Fixture\n"
        "{\n"
        "    using Alias = Fixture.Target;\n"
        "    public class Target { }\n"
        "    public class Outer<T>\n"
        "    {\n"
        "        public class Inner<U>\n"
        "        {\n"
        "            public void Plain() { } public void Generic<V>() { }\n"
        "        }\n"
        "    }\n"
        "}\n",
        CBM_LANG_CSHARP, path);
    ASSERT_NOT_NULL(source);
    ASSERT_NOT_NULL(source->doc_scope);
    char scope[4096];
    int scope_len = snprintf(scope, sizeof(scope), "%sX\t6\t6\n", source->doc_scope);
    ASSERT_GT(scope_len, 0);
    ASSERT_LT((size_t)scope_len, sizeof(scope));
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Class", "Target", "p.Context.Target", path, 4, 4, NULL),
              0);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_file_t files[] = {{.rel_path = path, .scope = scope, .run_file = 0}};
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 1, .run_file_count = 1,
    };
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    void *index = resolver->build(&in);
    ASSERT_NOT_NULL(index);

    const struct {
        const char *raw;
        uint32_t line;
        uint8_t flags;
        cbm_doclink_kind_t kind;
    } cases[] = {
        {"Alias", 3, 0, CBM_DOCLINK_EDGE},
        {"Alias", 12, 0, CBM_DOCLINK_EDGE},
        {"Alias", 13, 0, CBM_DOCLINK_UNRESOLVED},
        {"Alias", 3, CBM_DOCLINK_FLAG_FILE, CBM_DOCLINK_UNRESOLVED},
        {"T", 5, 0, CBM_DOCLINK_LOCAL},
        {"T", 6, 0, CBM_DOCLINK_UNRESOLVED},
        {"T", 11, 0, CBM_DOCLINK_LOCAL},
        {"U", 7, 0, CBM_DOCLINK_LOCAL},
        {"U", 11, 0, CBM_DOCLINK_UNRESOLVED},
        {"V", 8, 0, CBM_DOCLINK_UNRESOLVED},
        {"V", 9, 0, CBM_DOCLINK_LOCAL},
        {"V", 10, 0, CBM_DOCLINK_UNRESOLVED},
        {"V", 9, CBM_DOCLINK_FLAG_FILE, CBM_DOCLINK_UNRESOLVED},
        {"T", 0, 0, CBM_DOCLINK_UNRESOLVED},
        {"T", UINT32_MAX, 0, CBM_DOCLINK_UNRESOLVED},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const CBMDocLink link = {.raw = cases[i].raw, .def_line = cases[i].line,
                                 .flags = cases[i].flags};
        cbm_doclink_outcome_t out = {0};
        resolver->resolve(index, NULL, 0, &link, graph, &out);
        ASSERT_EQ(out.kind, cases[i].kind);
        ASSERT_EQ(out.target_first, 0);
        ASSERT_EQ(out.target_last, 0);
        if (out.kind == CBM_DOCLINK_EDGE) {
            ASSERT_NOT_NULL(out.target);
            ASSERT_STR_EQ(out.target->qualified_name, "p.Context.Target");
            ASSERT_TRUE(out.exact);
        } else if (out.kind == CBM_DOCLINK_UNRESOLVED) {
            ASSERT_EQ(out.reason, cases[i].line == 6 ? CBM_DOCLINK_REASON_GRAPH_GAP
                                                     : CBM_DOCLINK_REASON_MISSING);
        }
    }
    resolver->destroy(index);
    cbm_gbuf_free(graph);
    cbm_free_result(source);
    PASS();
}

TEST(doclinks_cs_unordered_type_location) {
    const char *scope = "cs1\n"
                        "T\t0\t10\t40\tc\t-\tFirst\tT\t\n"
                        "T\t0\t30\t40\tc\t-\tSecond\tU\t\n"
                        "T\t0\t20\t40\tc\t-\tThird\tV\t\n";
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_file_t files[] = {{.rel_path = "Types.cs", .scope = scope, .run_file = 0}};
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 1, .run_file_count = 1,
    };
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    ASSERT_TRUE(resolver->scope_accepted(scope));
    void *index = resolver->build(&in);
    ASSERT_NOT_NULL(index);
    const CBMDocLink link = {.raw = "T", .def_line = 25};
    cbm_doclink_outcome_t out = {0};
    resolver->resolve(index, NULL, 0, &link, graph, &out);
    resolver->destroy(index);
    cbm_gbuf_free(graph);
    ASSERT_EQ(out.kind, CBM_DOCLINK_LOCAL);
    PASS();
}

TEST(doclinks_cs_node_binding_repository) {
    char tmp[] = "/tmp/cbm_dlcs_nodes_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Shapes.cs"),
                  "namespace Shapes {\n"
                  "    public class Box { public void Work(int n) {} }\n"
                  "    public class Box<T> {\n"
                  "        public void Work(int n) {}\n"
                  "        public void Work(string s) {}\n"
                  "        public int Size;\n"
                  "    }\n"
                  "    /// <summary><see cref=\"Box\"/> <see cref=\"Box{T}\"/>\n"
                  "    /// <see cref=\"Box.Work(int)\"/> <see cref=\"Box{T}.Work(int)\"/>\n"
                  "    /// <see cref=\"Box{T}.Work(string)\"/> <see cref=\"Box{T}.Size\"/>\n"
                  "    /// </summary>\n"
                  "    public class Docs {}\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/nodes.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Shapes.Docs", "Shapes.Box", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":1}"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    dm_edge(db, "Shapes.Docs", "Shapes.Box.Work", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2}"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":9"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    dm_edge(db, "Shapes.Docs", "Shapes.Box.Size", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":1}"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'Box' AND b.raw = 'Box.Work(int)' "
                          "AND a.reason = 'graph_gap' AND b.reason = 'graph_gap'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_node_binding_qn_limit) {
    const char *scope = "cs1\nT\t0\t1\t1\tc\t-\tBound\t\t\n";
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    const CBMDocLink link = {.raw = "Bound", .def_line = 0};
    for (int qn_len = 2047; qn_len <= 2048; qn_len++) {
        char path[2050];
        char qn[2050];
        int stem_len = qn_len - (int)strlen("p..Bound");
        memset(path, 'x', (size_t)stem_len);
        memcpy(path + stem_len, ".cs", sizeof(".cs"));
        ASSERT_EQ(snprintf(qn, sizeof(qn), "p.%.*s.Bound", stem_len, path), qn_len);
        cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
        ASSERT_NOT_NULL(graph);
        ASSERT_GT(cbm_gbuf_upsert_node(graph, "Class", "Bound", qn, path, 1, 1, NULL), 0);
        const cbm_doclink_file_t files[] = {{.rel_path = path, .scope = scope, .run_file = 0}};
        const cbm_doclink_build_in_t in = {
            .ctx = &ctx, .graph = graph, .files = files, .file_count = 1, .run_file_count = 1,
        };
        void *index = resolver->build(&in);
        ASSERT_NOT_NULL(index);
        cbm_doclink_outcome_t out = {0};
        resolver->resolve(index, NULL, 0, &link, graph, &out);
        if (qn_len == 2047) {
            ASSERT_EQ(out.kind, CBM_DOCLINK_EDGE);
            ASSERT_NOT_NULL(out.target);
            ASSERT_STR_EQ(out.target->qualified_name, qn);
        } else {
            ASSERT_EQ(out.kind, CBM_DOCLINK_UNRESOLVED);
            ASSERT_EQ(out.reason, CBM_DOCLINK_REASON_GRAPH_GAP);
        }
        resolver->destroy(index);
        cbm_gbuf_free(graph);
    }
    PASS();
}

static char cs_index_records[2048];

static void capture_cs_index_diagnostics(const char *line) {
    if (strstr(line, "msg=doc_links.cs.")) {
        size_t used = strlen(cs_index_records);
        snprintf(cs_index_records + used, sizeof(cs_index_records) - used, "%s\n", line);
    }
}

static bool collect_cs_index_diagnostics(const cbm_doclink_build_in_t *in, int rejected_file,
                                         cbm_doclink_outcome_t outcomes[4]) {
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    CBMLogLevel level = cbm_log_get_level();
    CBMLogFormat format = cbm_log_get_format();
    cs_index_records[0] = '\0';
    cbm_log_set_level(CBM_LOG_INFO);
    cbm_log_set_format(CBM_LOG_FORMAT_TEXT);
    cbm_log_set_sink(capture_cs_index_diagnostics);
    void *index = resolver->build(in);
    bool built = index != NULL;
    if (built) {
        const char *names[] = {"Hidden", "Grüße", "Unseen", "Other"};
        for (size_t n = 0; n < sizeof(names) / sizeof(names[0]); n++) {
            if (n == 3 && rejected_file < 0) {
                break;
            }
            const CBMDocLink link = {.raw = names[n], .def_line = 1};
            resolver->resolve(index, NULL, n == 3 ? rejected_file : 0, &link, in->graph,
                              &outcomes[n]);
        }
        resolver->destroy(index);
    }
    cbm_log_set_sink(NULL);
    cbm_log_set_format(format);
    cbm_log_set_level(level);
    return built;
}

typedef struct {
    CBMFileResult *source;
    char *marker;
    char *empty;
    cbm_gbuf_t *graph;
} cs_index_diagnostics_fixture_t;

static int check_cs_index_diagnostics(cs_index_diagnostics_fixture_t *fixture) {
    CBMFileResult *source = fixture->source;
    ASSERT_NOT_NULL(source);
    ASSERT_NOT_NULL(source->doc_scope);
    char bad_scope[1024];
    int scope_len = snprintf(bad_scope, sizeof(bad_scope),
                             "%sQ\tHidden\nQ\tGrüße\nQ\tbad name\n!\tmalformed\n",
                             source->doc_scope);
    ASSERT_GT(scope_len, 0);
    ASSERT_LT((size_t)scope_len, sizeof(bad_scope));

    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    char *marker = fixture->marker = resolver->rejected_scope(bad_scope);
    char *empty = fixture->empty = resolver->rejected_scope("");
    ASSERT_NOT_NULL(marker);
    ASSERT_NOT_NULL(empty);
    ASSERT_STR_EQ(marker, "cs1\n!\trejected\nQ\tHidden\nQ\tHidden\nQ\tGrüße\n");
    ASSERT_STR_EQ(empty, "cs1\n!\trejected\n");
    const struct {
        const char *stored;
        const char *fresh;
        int delta;
    } changes[] = {
        {marker, marker, CBM_DOCLINK_DELTA_LOCAL},
        {"cs1\n!\trejected\n", "cs1\n!\trejected\n\n", CBM_DOCLINK_DELTA_GLOBAL},
        {"cs1\n", "cs1\n\n", CBM_DOCLINK_DELTA_LOCAL},
        {marker, empty, CBM_DOCLINK_DELTA_GLOBAL},
        {source->doc_scope, marker, CBM_DOCLINK_DELTA_GLOBAL},
        {source->doc_scope, source->doc_scope, CBM_DOCLINK_DELTA_LOCAL},
    };
    for (size_t i = 0; i < sizeof(changes) / sizeof(changes[0]); i++) {
        int delta = resolver->scope_delta(changes[i].stored, changes[i].fresh, NULL, NULL);
        ASSERT_EQ(delta, changes[i].delta);
    }
    const char *prefix = "cs1\n!\trejected\nQ\t";
    for (size_t len = 512; len <= 513; len++) {
        char bound[550];
        size_t prefix_len = strlen(prefix);
        memcpy(bound, prefix, prefix_len);
        memset(bound + prefix_len, 'x', len);
        memcpy(bound + prefix_len + len, "\n", sizeof("\n"));
        ASSERT_EQ(resolver->scope_accepted(bound), len == 512);
    }

    cbm_gbuf_t *graph = fixture->graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    cbm_doclink_file_t files[] = {{.rel_path = "Bad.cs", .scope = bad_scope, .run_file = 1},
                                  {.rel_path = "Docs.cs", .run_file = 0}};
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 2, .run_file_count = 2,
    };
    const struct {
        const char *scope;
        int run_file;
        bool valid;
    } cases[] = {{bad_scope, 1, true}, {marker, -1, true}, {bad_scope, -1, false}};
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        files[0].scope = cases[i].scope;
        files[0].run_file = cases[i].run_file;
        cbm_doclink_outcome_t rust[4] = {0};
        cbm_doclink_outcome_t c[4] = {0};
        int rejected_file = i == 0 ? cases[i].run_file : -1;
        bool built = collect_cs_index_diagnostics(&in, rejected_file, rust);
        char records[sizeof(cs_index_records)];
        memcpy(records, cs_index_records, sizeof(records));
        cbm_doclink_cs_test_use_c_index_diagnostics(true);
        bool c_built = collect_cs_index_diagnostics(&in, rejected_file, c);
        cbm_doclink_cs_test_use_c_index_diagnostics(false);
        ASSERT_EQ(built, cases[i].valid);
        ASSERT_EQ(c_built, built);
        ASSERT_STR_EQ(records, cs_index_records);
        if (!built) {
            ASSERT_NOT_NULL(strstr(records, "msg=doc_links.cs.error step=scopes "
                                           "reason=bad_scope file=Bad.cs"));
            continue;
        }
        ASSERT_NOT_NULL(strstr(records, "msg=doc_links.cs.index files=2 "));
        ASSERT_NOT_NULL(strstr(records, "msg=doc_links.cs.msbuild "));
        const char *warning =
            rejected_file >= 0 ? "\nlevel=warn msg=doc_links.cs.rejected_scopes files=1 references=1\n"
                               : "\nlevel=warn msg=doc_links.cs.rejected_scopes files=1 references=0\n";
        ASSERT_NOT_NULL(strstr(records, warning));
        for (size_t n = 0; n < (rejected_file >= 0 ? 4u : 3u); n++) {
            ASSERT_EQ(rust[n].kind, CBM_DOCLINK_UNRESOLVED);
            ASSERT_EQ(rust[n].reason,
                      n == 2 ? CBM_DOCLINK_REASON_MISSING : CBM_DOCLINK_REASON_GRAPH_GAP);
            ASSERT_NULL(rust[n].target);
            ASSERT_EQ(rust[n].kind, c[n].kind);
            ASSERT_EQ(rust[n].reason, c[n].reason);
            ASSERT_NULL(c[n].target);
        }
    }
    PASS();
}

TEST(doclinks_cs_index_diagnostics_parity) {
    cs_index_diagnostics_fixture_t fixture = {
        .source = dm_extract("namespace Library { public class Hidden { } }\n", CBM_LANG_CSHARP,
                             "Bad.cs"),
    };
    int result = check_cs_index_diagnostics(&fixture);
    cbm_gbuf_free(fixture.graph);
    cbm_free(CBM_MEM_CLASS_OTHER, fixture.empty);
    cbm_free(CBM_MEM_CLASS_OTHER, fixture.marker);
    cbm_free_result(fixture.source);
    return result;
}

TEST(doclinks_cs_msbuild_diagnostic_totals) {
    const char *project_path = "App.csproj";
    const char *source_path = "Docs.cs";
    CBMFileResult *project = dm_extract(
        "<Project><Import Project=\"Missing.props\"/></Project>",
        CBM_LANG_XML, project_path);
    CBMFileResult *source =
        dm_extract("public class Docs {}\n", CBM_LANG_CSHARP, source_path);
    ASSERT_NOT_NULL(project);
    ASSERT_NOT_NULL(source);
    ASSERT_NOT_NULL(project->doc_scope);
    ASSERT_NOT_NULL(source->doc_scope);

    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_file_t files[] = {
        {.rel_path = project_path, .scope = project->doc_scope, .run_file = -1},
        {.rel_path = source_path, .scope = source->doc_scope, .run_file = 0},
    };
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 2, .run_file_count = 1,
    };
    cbm_doclink_outcome_t rust[4] = {0}, c[4] = {0};
    bool rust_built = collect_cs_index_diagnostics(&in, -1, rust);
    char records[sizeof(cs_index_records)];
    memcpy(records, cs_index_records, sizeof(records));
    cbm_doclink_cs_test_use_c_index_diagnostics(true);
    bool c_built = collect_cs_index_diagnostics(&in, -1, c);
    cbm_doclink_cs_test_use_c_index_diagnostics(false);

    cbm_gbuf_free(graph);
    cbm_free_result(project);
    cbm_free_result(source);
    ASSERT_TRUE(rust_built);
    ASSERT_TRUE(c_built);
    ASSERT_STR_EQ(records, cs_index_records);
    ASSERT_NOT_NULL(strstr(records, "doc_links.cs.msbuild project_files=1 "
                                    "unevaluable=0 imports_outside=1 "));
    PASS();
}

TEST(doclinks_cs_reference_binding) {
    char tmp[] = "/tmp/cbm_dlcs_refs_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Target.cs"),
                  "namespace Library {\n"
                  "    public class Target {\n"
                  "        public Target(int arg) { }\n"
                  "        public void Work(int arg) { }\n"
                  "        public int Value { get; set; }\n"
                  "        public static Target operator +(Target a, Target b) { return a; }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "tests/Only.cs"),
                  "namespace Testing { public class Only { } }\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "namespace Client {\n"
                  "    using Alias = Library.Target;\n"
                  "    /// <summary><see cref=\"Alias\"/> <see cref=\"T:Library.Target\"/>\n"
                  "    /// <see cref=\"Alias.Work(int)\"/>\n"
                  "    /// <see cref=\"M:Library.Target.Work(System.Int32)\"/>\n"
                  "    /// <see cref=\"M:Library.Target.#ctor(System.Int32)\"/>\n"
                  "    /// <see cref=\"Alias.get_Value\"/> <see cref=\"P:Library.Target.Value\"/>\n"
                  "    /// <see cref=\"N:Library\"/> <see cref=\"T:Library.Missing\"/>\n"
                  "    /// <see cref=\"N:Absent\"/> <see cref=\"T:Testing.Only\"/>\n"
                  "    /// <see cref=\"Alias.operator +\"/> <see cref=\"M:Library\"/>\n"
                  "    /// </summary>\n"
                  "    public class Docs { }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/refs.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM edges e JOIN nodes s ON s.id = e.source_id "
                               "JOIN nodes t ON t.id = e.target_id WHERE e.type = 'MENTIONS' "
                               "AND s.qualified_name LIKE '%.Docs.Docs' AND t.label = 'Class' "
                               "AND t.qualified_name LIKE '%.Target.Target' "
                               "AND json_extract(e.properties, '$.count') = 2"),
              1);
    dm_edge(db, "Docs.Docs", "Target.Target.Work", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"line\":4"));
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Docs.Docs", "Target.Target.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Target.Target.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    const struct {
        const char *raw;
        const char *reason;
    } rows[] = {
        {"N:Library", "graph_gap"},
        {"T:Library.Missing", "missing"},
        {"N:Absent", "external"},
        {"T:Testing.Only", "test_only_target"},
        {"Alias.operator +", "graph_gap"},
        {"M:Library", "unparseable"},
    };
    char reason[80];
    for (size_t i = 0; i < sizeof(rows) / sizeof(rows[0]); i++) {
        dm_row(db, "Docs.cs", rows[i].raw, reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, rows[i].reason);
    }
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'N:Library' AND b.raw = 'T:Library.Missing'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_reference_path) {
    char tmp[] = "/tmp/cbm_dlcs_path_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Target.cs"),
                  "namespace Library.Nested {\n"
                  "    public class Outer {\n"
                  "        public class Inner { public static int Value; }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Alias = global::Library.Nested.Outer.Inner;\n"
                  "using static Library.Nested.Outer.Inner;\n"
                  "namespace Client {\n"
                  "    /// <summary><see cref=\"Alias\"/>\n"
                  "    /// <see cref=\"global::Library.Nested.Outer.Inner\"/>\n"
                  "    /// <see cref=\"Value\"/> <see cref=\"Alias.Value\"/>\n"
                  "    /// <see cref=\"Library.Nested.Missing\"/>\n"
                  "    /// <see cref=\"Library.Nested.Outer.Unknown.Deep\"/>\n"
                  "    /// <see cref=\"global::MissingNamespace.Child\"/>\n"
                  "    /// <see cref=\"T:Unknown.A.B.C.D.E.F.G.H.I.J.K.L.M.N.O\"/>\n"
                  "    /// <see cref=\"T:Unknown.A.B.C.D.E.F.G.H.I.J.K.L.M.N.O.P\"/>\n"
                  "    /// </summary>\n"
                  "    public class Docs { }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/path.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Target.Outer.Inner", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":4"));
    dm_edge(db, "Docs.Docs", "Target.Outer.Inner.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    const struct {
        const char *raw;
        const char *reason;
    } rows[] = {
        {"Library.Nested.Missing", "missing"},
        {"Library.Nested.Outer.Unknown.Deep", "missing"},
        {"global::MissingNamespace.Child", "external"},
        {"T:Unknown.A.B.C.D.E.F.G.H.I.J.K.L.M.N.O", "external"},
        {"T:Unknown.A.B.C.D.E.F.G.H.I.J.K.L.M.N.O.P", "unparseable"},
    };
    char reason[80];
    for (size_t i = 0; i < sizeof(rows) / sizeof(rows[0]); i++) {
        dm_row(db, "Docs.cs", rows[i].raw, reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, rows[i].reason);
    }
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'Library.Nested.Missing' "
                          "AND b.raw = 'Library.Nested.Outer.Unknown.Deep'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_signature) {
    char tmp[] = "/tmp/cbm_dlcs_signature_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Target.cs"),
                  "namespace Library {\n"
                  "    public class Box<T> {\n"
                  "        public class Nested<U> {\n"
                  "            /// <summary><see cref=\"V\"/></summary>\n"
                  "            public void Match<V>(T first, U second, V[] third) { }\n"
                  "            public void Match<V>(T first, U second, int[] third) { }\n"
                  "            public void Empty() { }\n"
                  "            public void Empty(int value) { }\n"
                  "            public void Pick(int value) { }\n"
                  "            public void Limit(int a, int b, int c, int d, int e, int f,\n"
                  "                              int g, int h, int i, int j, int k, int l,\n"
                  "                              int m, int n, int o, int p, int q, int r,\n"
                  "                              int s, int t, int u, int v, int w, int x) { }\n"
                  "        }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Library;\n"
                  "/// <summary><see cref=\"Box{X}.Nested{Y}.Match{Z}(X,Y,Z[])\"/>\n"
                  "/// <see cref=\"M:Library.Box`1.Nested`1.Match``1(`0,`1,``0[])\"/>\n"
                  "/// <see cref=\"M:Library.Box`1.Nested`1.Match``1(`1,`0,``0[])\"/>\n"
                  "/// <see cref=\"Box{X}.Nested{Y}.Match{Z}(X,Y,Z)\"/>\n"
                  "/// <see cref=\"Box{X}.Nested{Y}.Match{Z}(X,Y)\"/>\n"
                  "/// <see cref=\"Box{X}.Nested{Y}.Empty()\"/>\n"
                  "/// <see cref=\"Box{X}.Nested{Y}.Limit(int,int,int,int,int,int,int,int,"
                  "int,int,int,int,int,int,int,int,int,int,int,int,int,int,int,int)\"/>\n"
                  "/// </summary>\n"
                  "public class Docs { }\n");

    char long_type[257];
    memset(long_type, 'A', sizeof(long_type) - 1);
    long_type[sizeof(long_type) - 1] = '\0';
    char fallback[512];
    int fallback_len = snprintf(fallback, sizeof(fallback),
                                "using Library;\n"
                                "/// <see cref=\"Box{X}.Nested{Y}.Pick(%s)\"/>\n"
                                "/// <see cref=\"Box{X}.Nested{Y}.Pick(string)\"/>\n"
                                "public class Fallback { }\n",
                                long_type);
    ASSERT_GT(fallback_len, 0);
    ASSERT_LT((size_t)fallback_len, sizeof(fallback));
    th_write_file(TH_PATH(tmp, "Fallback.cs"), fallback);

    char db[512];
    snprintf(db, sizeof(db), "%s/signature.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Target.Box.Nested.Match", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":2"));
    dm_edge(db, "Docs.Docs", "Target.Box.Nested.Empty", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Target.Box.Nested.Limit", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Fallback.Fallback", "Target.Box.Nested.Pick", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "Fallback.cs", "Box{X}.Nested{Y}.Pick(string)", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    dm_row(db, "Docs.cs", "Box{X}.Nested{Y}.Match{Z}(X,Y)", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'M:Library.Box`1.Nested`1.Match``1(`1,`0,``0[])' "
                          "AND b.raw = 'Box{X}.Nested{Y}.Match{Z}(X,Y,Z)' "
                          "AND a.reason = 'missing' AND b.reason = 'missing'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved WHERE raw = 'V'"), 0);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_successful_signature_work) {
    const char *const declarations[] = {
        "",
        "int a, int b, int c, int d, int e, int f, int g, int h, "
        "int i, int j, int k, int l, int m, int n, int o, int p, "
        "int q, int r, int s, int t, int u, int v, int w, int x",
    };
    const char *const arguments[] = {
        "",
        "int,int,int,int,int,int,int,int,int,int,int,int,"
        "int,int,int,int,int,int,int,int,int,int,int,int",
    };
    uint64_t work[2];
    for (size_t i = 0; i < sizeof(work) / sizeof(work[0]); i++) {
        char tmp[] = "/tmp/cbm_dlcs_signature_work_XXXXXX";
        ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
        th_write_file(TH_PATH(tmp, "Empty.cs"), "");
        char source[512];
        int n = snprintf(source, sizeof(source), "public class Target { public void Limit(%s) { } }\n",
                         declarations[i]);
        ASSERT_GT(n, 0);
        ASSERT_LT((size_t)n, sizeof(source));
        th_write_file(TH_PATH(tmp, "Target.cs"), source);
        n = snprintf(source, sizeof(source), "/// <see cref=\"Target.Limit(%s)\"/>\npublic class Docs { }\n",
                     arguments[i]);
        ASSERT_GT(n, 0);
        ASSERT_LT((size_t)n, sizeof(source));
        th_write_file(TH_PATH(tmp, "Docs.cs"), source);
        char db[512];
        snprintf(db, sizeof(db), "%s/signature.db", tmp);
        cbm_doclink_cs_test_work_reset();
        ASSERT_EQ(dm_index(tmp, db, NULL), 0);
        work[i] = cbm_doclink_cs_test_work();
        char props[256];
        dm_edge(db, "Docs.Docs", "Target.Target.Limit", props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        th_cleanup(tmp);
    }
    ASSERT_EQ(work[1], work[0] + 24);
    PASS();
}

TEST(doclinks_cs_member_candidates) {
    char tmp[] = "/tmp/cbm_dlcs_members_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");

    FILE *source = fopen(TH_PATH(tmp, "Choices.cs"), "w");
    ASSERT_NOT_NULL(source);
    fputs("namespace Library { public class Choices {\n"
          "    public void Choose<T>(T value) { }\n"
          "    public void Choose(int value) { }\n"
          "    public void Mixed(bool value) { }\n"
          "    public void Mixed(int value) { }\n",
          source);
    for (int i = 0; i < 256; i++) {
        fprintf(source, "    public void Wide(Shape%d value) { }\n", i);
        if (i < 255) {
            fprintf(source, "    public void Bounded(Shape%d value) { }\n", i);
        }
    }
    fputs("    public void Wide() { }\n    public void Bounded() { }\n} }\n", source);
    ASSERT_EQ(fclose(source), 0);

    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Library;\n"
                  "/// <summary><see cref=\"Choices.Choose\"/> <see cref=\"Choices.Choose(int)\"/>\n"
                  "/// <see cref=\"Choices.Choose(int,int)\"/> <see cref=\"Choices.Mixed\"/>\n"
                  "/// <see cref=\"Choices.Wide()\"/> <see cref=\"Choices.Wide(long)\"/>\n"
                  "/// <see cref=\"Choices.Bounded()\"/> <see cref=\"Choices.Bounded(long)\"/>\n"
                  "/// </summary>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/members.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Choices.Choices.Choose", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":2"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    dm_edge(db, "Docs.Docs", "Choices.Choices.Wide", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":1}"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":4,"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    dm_edge(db, "Docs.Docs", "Choices.Choices.Bounded", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":1}"));
    ASSERT_NOT_NULL(strstr(props, "\"line\":5,"));
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    const struct {
        const char *raw;
        const char *reason;
    } rows[] = {
        {"Choices.Choose(int,int)", "missing"},
        {"Choices.Mixed", "ambiguous"},
        {"Choices.Wide(long)", "ambiguous"},
        {"Choices.Bounded(long)", "missing"},
    };
    char reason[80];
    for (size_t i = 0; i < sizeof(rows) / sizeof(rows[0]); i++) {
        dm_row(db, "Docs.cs", rows[i].raw, reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, rows[i].reason);
    }
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_overload_targets) {
    char tmp[] = "/tmp/cbm_dlcs_overload_targets_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "App.csproj"), "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n");
    th_write_file(TH_PATH(tmp, "Choices.cs"),
                  "namespace Library { public partial class Choices { public void Choose(int value) { } } }\n");
    th_write_file(TH_PATH(tmp, "GenericChoices.cs"),
                  "namespace Library { public partial class Choices { public void Choose<T>(T value) { } } }\n");
    th_write_file(TH_PATH(tmp, "Plain.cs"),
                  "using Library;\n/// <see cref=\"Choices.Choose\"/>\npublic class Plain { }\n");
    th_write_file(TH_PATH(tmp, "GenericDocs.cs"),
                  "using Library;\n/// <see cref=\"Choices.Choose{T}(T)\"/>\npublic class GenericDocs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/overloads.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);
    char props[256];
    int n;
    dm_edge(db, "Plain.Plain", "Choices.Choices.Choose", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Plain.Plain", "GenericChoices.Choices.Choose", props, sizeof(props), &n);
    ASSERT_EQ(n, 0);
    dm_edge(db, "GenericDocs.GenericDocs", "GenericChoices.Choices.Choose", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_declaration_targets) {
    char tmp[] = "/tmp/cbm_dlcs_targets_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    const char project[] = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";
    th_write_file(TH_PATH(tmp, "lib/ref/Acme.Lib.csproj"), project);
    th_write_file(TH_PATH(tmp, "lib/src/Acme.Lib.csproj"), project);
    th_write_file(TH_PATH(tmp, "lib/other/Acme.Lib.csproj"), project);
    th_write_file(TH_PATH(tmp, "app/App.csproj"), project);
    th_write_file(TH_PATH(tmp, "app/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "lib/ref/Stubs.cs"),
                  "namespace Library {\n"
                  "    public class Widget {\n"
                  "        public void Spin() { }\n"
                  "        public void StubOnly() { }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "lib/src/Widget.cs"),
                  "namespace Library {\n"
                  "    public class Widget { public void Spin() { } }\n"
                  "    public class Flavor { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "lib/other/Widget.cs"),
                  "namespace Library { public class Flavor { } }\n");
    th_write_file(TH_PATH(tmp, "lib/src/far/Part.cs"),
                  "namespace Library { public partial class Helper { public void Run() { } } }\n");
    th_write_file(TH_PATH(tmp, "lib/src/near/Part.cs"),
                  "namespace Library { public partial class Helper { public void Run() { } } }\n");
    th_write_file(TH_PATH(tmp, "lib/src/near/UsesHelper.cs"),
                  "namespace Library {\n"
                  "    /// <summary><see cref=\"Helper\"/> <see cref=\"Helper.Run()\"/>\n"
                  "    /// <see cref=\"Flavor\"/></summary>\n"
                  "    public class UsesHelper { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "app/Docs.cs"),
                  "/// <summary><see cref=\"Library.Widget\"/> <see cref=\"Library.Widget.Spin\"/>\n"
                  "/// <see cref=\"Library.Widget.StubOnly\"/> <see cref=\"Library.Flavor\"/>\n"
                  "/// </summary>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/targets.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    const struct {
        const char *source;
        const char *target;
    } edges[] = {
        {"app.Docs.Docs", "src.Widget.Widget"},
        {"app.Docs.Docs", "src.Widget.Widget.Spin"},
        {"app.Docs.Docs", "ref.Stubs.Widget.StubOnly"},
        {"near.UsesHelper.UsesHelper", "near.Part.Helper"},
        {"near.UsesHelper.UsesHelper", "near.Part.Helper.Run"},
        {"near.UsesHelper.UsesHelper", "src.Widget.Flavor"},
    };
    char props[256];
    int n;
    for (size_t i = 0; i < sizeof(edges) / sizeof(edges[0]); i++) {
        dm_edge(db, edges[i].source, edges[i].target, props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        ASSERT_NOT_NULL(strstr(props, "\"count\":1"));
    }
    char reason[80];
    dm_row(db, "app/Docs.cs", "Library.Flavor", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_lexical_lookup) {
    char tmp[] = "/tmp/cbm_dlcs_lookup_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "app/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "app/App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n");
    th_write_file(TH_PATH(tmp, "app/Globals.cs"),
                  "global using Library;\n"
                  "global using static Library.Tools;\n"
                  "global using GlobalPick = Library.Target;\n"
                  "global using RootPick = Library.Target;\n");
    th_write_file(TH_PATH(tmp, "lib/Targets.cs"),
                  "namespace Library {\n"
                  "    public class Target { }\n"
                  "    public class Other { }\n"
                  "    public static class Tools { public static int Value; }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "tests/Target.cs"),
                  "namespace Client.Scope { public class Target { } }\n");
    th_write_file(TH_PATH(tmp, "app/Docs.cs"),
                  "using RootPick = Library.Other;\n"
                  "namespace Client.Scope {\n"
                  "    using LocalPick = Library.Other;\n"
                  "    using Collision = Library.Other;\n"
                  "    public class Collision { }\n"
                  "    public class T { }\n"
                  "    public class U { }\n"
                  "    /// <see cref=\"T\"/> <see cref=\"U\"/>\n"
                  "    public class TypeNames { }\n"
                  "    /// <summary><see cref=\"GlobalPick\"/> <see cref=\"LocalPick\"/>\n"
                  "    /// <see cref=\"Target\"/> <see cref=\"Value\"/>\n"
                  "    /// <see cref=\"Collision\"/> <see cref=\"Unavailable\"/></summary>\n"
                  "    /// <see cref=\"RootPick\"/>\n"
                  "    public class Docs<T> {\n"
                  "        /// <summary><see cref=\"T\"/> <see cref=\"U\"/></summary>\n"
                  "        public void Read<U>() { }\n"
                  "    }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/lookup.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Targets.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Docs.Docs", "Targets.Other", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Targets.Tools.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM nodes"
                           " WHERE qualified_name LIKE '%.Docs.Docs.Read'"), 1);
    const char *type_names[] = {"Docs.T", "Docs.U"};
    for (size_t i = 0; i < sizeof(type_names) / sizeof(type_names[0]); i++) {
        dm_edge(db, "Docs.TypeNames", type_names[i], props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        dm_edge(db, "Docs.Docs.Read", type_names[i], props, sizeof(props), &n);
        ASSERT_EQ(n, 0);
    }
    char reason[80];
    dm_row(db, "app/Docs.cs", "Collision", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "app/Docs.cs", "Unavailable", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    dm_row(db, "app/Docs.cs", "RootPick", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'Collision' AND b.raw = 'Unavailable'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    ASSERT_EQ(dm_count(db, "SELECT count(*) FROM doc_link_unresolved WHERE raw IN ('T','U')"),
              0);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_hierarchy) {
    char tmp[] = "/tmp/cbm_dlcs_hierarchy_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Types.cs"),
                  "namespace Library {\n"
                  "    public class OpenRoot : ThirdParty.Parent { public void FromRoot() { } }\n"
                  "    public partial class OpenMid : OpenRoot { }\n"
                  "    public partial class OpenMid : OpenRoot { }\n"
                  "    public class OpenLeaf : OpenMid { }\n"
                  "    public class ClosedRoot { }\n"
                  "    public class ClosedLeaf : ClosedRoot { }\n"
                  "    public interface ClosedContract { }\n"
                  "    public partial interface Split : ClosedContract { }\n"
                  "    public partial class Quiet : ClosedRoot { }\n"
                  "    public class LoopA : LoopB { }\n"
                  "    public class LoopB : LoopA, ThirdParty.Marker { }\n"
                  "    public class SelfRoot : SelfRoot { }\n"
                  "    public interface OpenContract : ThirdParty.IMissing { void FromContract(); }\n"
                  "    public interface ViaFirst : OpenContract { }\n"
                  "    public interface ViaSecond : OpenContract { }\n"
                  "    public interface Diamond : ViaFirst, ViaSecond { }\n"
                  "    public class Container {\n"
                  "        public class OpenRoot { }\n"
                  "        public class NestedLeaf : OpenRoot { }\n"
                  "        public class GlobalLeaf : global::Library.OpenRoot { }\n"
                  "    }\n"
                  "}\n"
                  "namespace Consumers {\n"
                  "    using Parent = global::Library.ClosedRoot;\n"
                  "    public class AliasLeaf : Parent { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "ZParts.cs"),
                  "namespace Library {\n"
                  "    using Contract = global::Library.OpenContract;\n"
                  "    public partial interface Split : Contract { }\n"
                  "    public partial class Quiet { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Library;\n"
                  "/// <summary><see cref=\"OpenLeaf\"/> <see cref=\"ClosedLeaf\"/>\n"
                  "/// <see cref=\"OpenLeaf.Absent\"/> <see cref=\"ClosedLeaf.Absent\"/>\n"
                  "/// <see cref=\"LoopA.Absent\"/> <see cref=\"SelfRoot.Absent\"/>\n"
                  "/// <see cref=\"Diamond\"/> <see cref=\"Diamond.Absent\"/>\n"
                  "/// <see cref=\"Container.NestedLeaf.Absent\"/>\n"
                  "/// <see cref=\"Container.GlobalLeaf.Absent\"/>\n"
                  "/// <see cref=\"Container.GlobalLeaf.FromRoot()\"/>\n"
                  "/// <see cref=\"Consumers.AliasLeaf.Absent\"/>\n"
                  "/// <see cref=\"Split.Absent\"/> <see cref=\"Quiet.Absent\"/>\n"
                  "/// <see cref=\"Split.FromContract()\"/></summary>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/hierarchy.db", tmp);
    cbm_doclink_cs_test_enable_inherited(true);
    int rc = dm_index(tmp, db, NULL);
    cbm_doclink_cs_test_enable_inherited(false);
    ASSERT_EQ(rc, 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Types.OpenLeaf", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Types.ClosedLeaf", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Types.Diamond", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Types.OpenRoot.FromRoot", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Types.OpenContract.FromContract", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    const struct {
        const char *raw;
        const char *reason;
    } rows[] = {
        {"OpenLeaf.Absent", "external"},
        {"ClosedLeaf.Absent", "missing"},
        {"LoopA.Absent", "external"},
        {"SelfRoot.Absent", "missing"},
        {"Diamond.Absent", "external"},
        {"Container.NestedLeaf.Absent", "missing"},
        {"Container.GlobalLeaf.Absent", "external"},
        {"Consumers.AliasLeaf.Absent", "missing"},
        {"Split.Absent", "external"},
        {"Quiet.Absent", "missing"},
    };
    char reason[80];
    for (size_t i = 0; i < sizeof(rows) / sizeof(rows[0]); i++) {
        dm_row(db, "Docs.cs", rows[i].raw, reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, rows[i].reason);
    }
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'OpenLeaf.Absent' AND b.raw = 'Diamond.Absent'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_entity_names) {
    char tmp[] = "/tmp/cbm_dlcs_entities_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    const char project[] = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";
    th_write_file(TH_PATH(tmp, "app/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "app/App.csproj"), project);
    th_write_file(TH_PATH(tmp, "facade/ref/Acme.Facade.csproj"), project);
    th_write_file(TH_PATH(tmp, "shared/impl/Bag.cs"),
                  "namespace Acme.Coll {\n"
                  "    public class Bag { public void Add() { } public class Nested { } }\n"
                  "    public class Twice { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "second/Twice.cs"),
                  "namespace Acme.Coll { public class Twice { } }\n");
    th_write_file(TH_PATH(tmp, "facade/ref/Stubs.cs"),
                  "namespace Acme.Coll {\n"
                  "    public partial class Bag {\n"
                  "        public void Add() { }\n"
                  "        public void OnlyStub() { }\n"
                  "        public class Nested { }\n"
                  "    }\n"
                  "    public partial class Twice { }\n"
                  "    /// <summary><see cref=\"Bag.OnlyStub\"/></summary>\n"
                  "    public class UsesFacade { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "app/Docs.cs"),
                  "using Alias = Acme.Coll.Bag;\n"
                  "/// <summary><see cref=\"Alias\"/> <see cref=\"Acme.Coll.Bag.Add\"/>\n"
                  "/// <see cref=\"Acme.Coll.Bag.Nested\"/> <see cref=\"Acme.Coll.Twice\"/>\n"
                  "/// </summary>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/entities.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "app.Docs.Docs", "impl.Bag.Bag", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"unique\""));
    dm_edge(db, "app.Docs.Docs", "impl.Bag.Bag.Add", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "app.Docs.Docs", "impl.Bag.Bag.Nested", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "ref.Stubs.UsesFacade", "ref.Stubs.Bag.OnlyStub", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "app/Docs.cs", "Acme.Coll.Twice", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_import_indexes) {
    char tmp[] = "/tmp/cbm_dlcs_imports_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n");
    th_write_file(TH_PATH(tmp, "Defs.cs"),
                  "namespace Picks.Left {\n"
                  "    public class Choice { }\n"
                  "    public class OnlyLeft { }\n"
                  "    public static class Tools { public static int Value; }\n"
                  "}\n"
                  "namespace Picks.Right { public class Choice { } }\n");
    th_write_file(TH_PATH(tmp, "Globals.cs"),
                  "global using Picks.Right;\n"
                  "global using Alias = Picks.Left.OnlyLeft;\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Picks.Left;\n"
                  "using static Picks.Left.Tools;\n"
                  "using static Picks.Left.Tools;\n"
                  "/// <summary><see cref=\"Choice\"/> <see cref=\"OnlyLeft\"/>\n"
                  "/// <see cref=\"Alias\"/> <see cref=\"Value\"/>\n"
                  "/// <see cref=\"Unavailable\"/></summary>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/imports.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Defs.OnlyLeft", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Docs.Docs", "Defs.Tools.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "Docs.cs", "Choice", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "Docs.cs", "Unavailable", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_namespaces) {
    char tmp[] = "/tmp/cbm_dlcs_namespaces_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    FILE *rows = fopen(TH_PATH(tmp, "Rows.cs"), "w");
    ASSERT_NOT_NULL(rows);
    for (int i = 0; i < 260; i++) {
        fprintf(rows, "namespace Catalog.Row%d { public class Item%d { } }\n", i, i);
    }
    ASSERT_EQ(fclose(rows), 0);
    th_write_file(TH_PATH(tmp, "One.cs"),
                  "namespace Catalog.Shared { public class Thing { } }\n");
    th_write_file(TH_PATH(tmp, "Two.cs"),
                  "namespace Catalog.Shared { public class Other { } }\n"
                  "namespace Catalog.Grüße { public class NonAscii { } }\n");
    th_write_file(TH_PATH(tmp, "tests/Hidden.cs"),
                  "namespace Catalog.Tests { public class Hidden { } }\n");
    th_write_file(TH_PATH(tmp, "System.cs"),
                  "namespace System { public class FrameworkMarker { } }\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Alias = Catalog.Shared;\n"
                  "using System;\n"
                  "/// <summary><see cref=\"Catalog.Row0.Item0\"/>\n"
                  "/// <see cref=\"Catalog.Row259.Item259\"/> <see cref=\"Alias.Thing\"/>\n"
                  "/// <see cref=\"global::Catalog.Shared.Other\"/>\n"
                  "/// <see cref=\"Catalog.Grüße.NonAscii\"/> <see cref=\"Catalog.Tests.Hidden\"/>\n"
                  "/// <see cref=\"Catalog.Absent\"/> <see cref=\"System.Absent\"/>\n"
                  "/// <see cref=\"FrameworkMarker\"/> <see cref=\"UnqualifiedMissing\"/>\n"
                  "/// <see cref=\"Catalog.Row1.Absent\"/></summary>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/namespaces.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    const char *targets[] = {
        "Rows.Item0", "Rows.Item259", "One.Thing", "Two.Other", "Two.NonAscii",
        "System.FrameworkMarker",
    };
    for (size_t i = 0; i < sizeof(targets) / sizeof(targets[0]); i++) {
        dm_edge(db, "Docs.Docs", targets[i], props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
    }
    char reason[80];
    dm_row(db, "Docs.cs", "Catalog.Tests.Hidden", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "test_only_target");
    dm_row(db, "Docs.cs", "Catalog.Row1.Absent", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    const char *open_names[] = {"Catalog.Absent", "System.Absent", "UnqualifiedMissing"};
    for (size_t i = 0; i < sizeof(open_names) / sizeof(open_names[0]); i++) {
        dm_row(db, "Docs.cs", open_names[i], reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, "external");
    }
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_member_index) {
    char tmp[] = "/tmp/cbm_dlcs_member_index_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "library/Lib.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n");
    th_write_file(TH_PATH(tmp, "shared/Core.cs"),
                  "namespace Library {\n"
                  "    public partial class Wrap { public void Shared() { } }\n"
                  "    public partial class OpenParent : ThirdParty.Base { }\n"
                  "    /// <summary><see cref=\"Wrap.Shared()\"/> <see cref=\"Wrap.Extra()\"/>\n"
                  "    /// <see cref=\"Wrap.Nested\"/></summary>\n"
                  "    public class UsesShared { }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "library/Own.cs"),
                  "namespace Library {\n"
                  "    public interface IHidden { void Hidden(); }\n"
                  "    public partial class OpenParent { }\n"
                  "    public class OpenChild : OpenParent { }\n"
                  "    public class ClosedChild { }\n"
                  "    public partial class Wrap : IHidden {\n"
                  "        public void Extra(int value) { }\n"
                  "        public void Extra() { }\n"
                  "        public class Nested { }\n"
                  "        void IHidden.Hidden() { }\n"
                  "        public static Wrap operator +(Wrap a, Wrap b) { return a; }\n"
                  "    }\n"
                  "    /// <summary><see cref=\"Wrap.Shared()\"/> <see cref=\"Wrap.Extra()\"/>\n"
                  "    /// <see cref=\"Wrap.Nested\"/> <see cref=\"Wrap.Hidden\"/>\n"
                  "    /// <see cref=\"Wrap.operator +\"/>\n"
                  "    /// <see cref=\"OpenChild\"/> <see cref=\"OpenChild.Absent\"/>\n"
                  "    /// <see cref=\"ClosedChild.Absent\"/></summary>\n"
                  "    public class UsesOwn { }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/member-index.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Core.UsesShared", "Core.Wrap.Shared", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Own.UsesOwn", "Core.Wrap.Shared", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Own.UsesOwn", "Own.Wrap.Extra", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Own.UsesOwn", "Own.Wrap.Nested", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "shared/Core.cs", "Wrap.Extra()", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "shared/Core.cs", "Wrap.Nested", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "library/Own.cs", "Wrap.Hidden", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    dm_row(db, "library/Own.cs", "Wrap.operator +", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "graph_gap");
    dm_edge(db, "Own.UsesOwn", "Own.OpenChild", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_row(db, "library/Own.cs", "OpenChild.Absent", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "external");
    dm_row(db, "library/Own.cs", "ClosedChild.Absent", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_units) {
    char tmp[] = "/tmp/cbm_dlcs_units_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    const char project[] = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";
    th_write_file(TH_PATH(tmp, "kit/a/Kit.csproj"), project);
    th_write_file(TH_PATH(tmp, "kit/b/Kit.csproj"), project);
    th_write_file(TH_PATH(tmp, "kit/ref/Kit.csproj"), project);
    th_write_file(TH_PATH(tmp, "app/App.csproj"), project);
    th_write_file(TH_PATH(tmp, "app/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "kit/a/Impl.cs"),
                  "namespace Library { public class Widget { public void Work() { } } }\n");
    th_write_file(TH_PATH(tmp, "kit/b/Impl.cs"),
                  "namespace Library { public class Widget { public void Work() { } } }\n");
    th_write_file(TH_PATH(tmp, "kit/ref/Stubs.cs"),
                  "namespace Library {\n"
                  "    public class Widget { public void StubOnly() { } }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "kit/a/sub/Docs.cs"),
                  "/// <summary><see cref=\"Library.Widget\"/>\n"
                  "/// <see cref=\"Library.Widget.Work()\"/>\n"
                  "/// <see cref=\"Library.Widget.StubOnly()\"/></summary>\n"
                  "public class Docs { }\n");
    th_write_file(TH_PATH(tmp, "app/Outside.cs"),
                  "/// <summary><see cref=\"Library.Widget\"/>\n"
                  "/// <see cref=\"Library.Widget.Work()\"/></summary>\n"
                  "public class Outside { }\n");
    th_write_file(TH_PATH(tmp, "shared/a/Defs.cs"),
                  "namespace Library { public class Shared { } }\n");
    th_write_file(TH_PATH(tmp, "shared/b/sub/Use.cs"),
                  "/// <summary><see cref=\"Library.Shared\"/></summary>\n"
                  "public class Use { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/units.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "sub.Docs.Docs", "a.Impl.Widget", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "sub.Docs.Docs", "a.Impl.Widget.Work", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "sub.Docs.Docs", "ref.Stubs.Widget.StubOnly", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "sub.Use.Use", "a.Defs.Shared", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "app/Outside.cs", "Library.Widget", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "app/Outside.cs", "Library.Widget.Work()", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_entity_build) {
    char tmp[] = "/tmp/cbm_dlcs_entity_build_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    const char project[] = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";
    th_write_file(TH_PATH(tmp, "kit/Kit.csproj"), project);
    th_write_file(TH_PATH(tmp, "other/Kit.csproj"), project);
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "shared/First.cs"),
                  "namespace Company {\n"
                  "    public partial class Tool {\n"
                  "        public class Nested<T> { }\n"
                  "        public void Shared() { }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "shared/Second.cs"),
                  "namespace Company { public class Tool { public void Extra() { } } }\n");
    th_write_file(TH_PATH(tmp, "kit/Defs.cs"),
                  "namespace Company { public partial class Tool { } public class Variant { } }\n");
    th_write_file(TH_PATH(tmp, "other/Defs.cs"),
                  "namespace Company { public class Variant { } }\n");
    th_write_file(TH_PATH(tmp, "kit/Docs.cs"),
                  "/// <summary><see cref=\"Company.Tool.Shared()\"/>\n"
                  "/// <see cref=\"Company.Tool.Extra()\"/> <see cref=\"Company.Tool.Nested{T}\"/>\n"
                  "/// <see cref=\"Company.Variant\"/></summary>\n"
                  "public class Docs { }\n");
    th_write_file(TH_PATH(tmp, "outside/Uses.cs"),
                  "/// <summary><see cref=\"Company.Variant\"/></summary>\n"
                  "public class Uses { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/entities.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    const char *targets[] = {
        "First.Tool.Shared", "Second.Tool.Extra", "First.Tool.Nested", "kit.Defs.Variant",
    };
    for (size_t i = 0; i < sizeof(targets) / sizeof(targets[0]); i++) {
        dm_edge(db, "kit.Docs.Docs", targets[i], props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
    }
    char reason[80];
    dm_row(db, "outside/Uses.cs", "Company.Variant", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_using_resolution) {
    char tmp[] = "/tmp/cbm_dlcs_using_resolution_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n");
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Defs.cs"),
                  "namespace Lib {\n"
                  "    public class Target { }\n"
                  "    public static class Statics { public static int Value; }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Globals.cs"),
                  "global using Base = global::Lib;\n"
                  "global using static Lib.Statics;\n");
    th_write_file(TH_PATH(tmp, "tests/Only.cs"),
                  "namespace TestLibrary { public class Helper { } }\n");
    th_write_file(TH_PATH(tmp, "tests/Docs.cs"),
                  "/// <see cref=\"global::TestLibrary.Helper\"/>\n"
                  "public class TestDoc { }\n");
    th_write_file(TH_PATH(tmp, "Use.cs"),
                  "using FilePick = Lib.Target;\n"
                  "/// <see cref=\"FilePick\"/>\n"
                  "public class FileDoc { }\n"
                  "namespace App {\n"
                  "    using Parent = Lib;\n"
                  "    namespace Child {\n"
                  "        using Pick = Parent.Target;\n"
                  "        using Again = Base.Target;\n"
                  "        /// <see cref=\"Pick\"/> <see cref=\"Again\"/> <see cref=\"Value\"/>\n"
                  "        /// <see cref=\"Use.Absent\"/>\n"
                  "        /// <see cref=\"global::TestLibrary.Helper\"/>\n"
                  "        public class Use : Pick { }\n"
                  "    }\n"
                  "    namespace Sibling {\n"
                  "        using Parent = Unavailable;\n"
                  "        using Decoy = Parent.Target;\n"
                  "        /// <see cref=\"Decoy\"/> <see cref=\"Parent\"/>\n"
                  "        public class Mask { }\n"
                  "    }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/usings.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Use.FileDoc", "Defs.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Use.Use", "Defs.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Use.Use", "Defs.Statics.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Use.Mask", "Defs.Target", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.TestDoc", "Only.Helper", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "Use.cs", "Parent", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "external");
    dm_row(db, "Use.cs", "Use.Absent", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    dm_row(db, "Use.cs", "global::TestLibrary.Helper", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "test_only_target");
    const char *ordered =
        "SELECT count(*) FROM doc_link_unresolved a "
        "JOIN doc_link_unresolved b ON a.rowid < b.rowid AND a.rel_path = b.rel_path "
        "JOIN doc_link_unresolved c ON b.rowid < c.rowid AND b.rel_path = c.rel_path "
        "WHERE a.rel_path = 'Use.cs' AND a.raw = 'Use.Absent' "
        "AND b.raw = 'global::TestLibrary.Helper' AND c.raw = 'Parent'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_scope_transaction) {
    const char *paths[] = {"a/tests/Hidden.cs", "b/Bad.cs", "c/Repair.cs"};
    const char *texts[] = {
        "namespace Hidden { public class Target { } }\n",
        "namespace Hidden { public class Rejected { } }\n"
        "namespace Ghost { public class Lost { } }\n",
        "namespace Other { public class Helper { } }\n"
        "namespace Ghost { public class Restored { } }\n",
    };
    CBMFileResult *results[3];
    for (size_t i = 0; i < sizeof(results) / sizeof(results[0]); i++) {
        results[i] = dm_extract(texts[i], CBM_LANG_CSHARP, paths[i]);
        ASSERT_NOT_NULL(results[i]);
        ASSERT_NOT_NULL(results[i]->doc_scope);
    }
    // The bad outer index is decoded after the preceding namespaces and types.
    char bad_scope[1024];
    int len = snprintf(bad_scope, sizeof(bad_scope), "%sT\t0\t1\t1\tc\t99\tBroken\t\t\n",
                       results[1]->doc_scope);
    ASSERT_GT(len, 0);
    ASSERT_LT((size_t)len, sizeof(bad_scope));

    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Class", "Target", "p.a.tests.Hidden.Target",
                                  paths[0], 1, 1, NULL), 0);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Class", "Restored", "p.c.Repair.Restored",
                                  paths[2], 2, 2, NULL), 0);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    enum { BAD_SCOPE_ROW = 2 };
    cbm_doclink_file_t files[] = {
        {.rel_path = "Docs.cs", .run_file = 3},
        {.rel_path = paths[0], .scope = results[0]->doc_scope, .run_file = 0},
        [BAD_SCOPE_ROW] = {.rel_path = paths[1], .scope = bad_scope, .run_file = 1},
        {.rel_path = paths[2], .scope = results[2]->doc_scope, .run_file = 2},
        {.rel_path = "tests/Bad.cs", .scope = "cs1\n!\trejected\nQ\tHeldOnlyByTests\n",
         .run_file = 4},
        {.rel_path = "tests/Docs.cs", .run_file = 5},
    };
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files,
        .file_count = sizeof(files) / sizeof(files[0]), .run_file_count = 6,
    };
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    void *index = resolver->build(&in);
    ASSERT_NOT_NULL(index);

    const struct {
        const char *raw;
        int run_file;
        const char *target;
        cbm_doclink_reason_t reason;
    } cases[] = {
        {"Ghost.Restored", 3, "p.c.Repair.Restored", CBM_DOCLINK_REASON_MISSING},
        {"Other.Restored", 3, NULL, CBM_DOCLINK_REASON_MISSING},
        {"Hidden.Target", 3, NULL, CBM_DOCLINK_REASON_TEST_ONLY},
        {"Rejected", 3, NULL, CBM_DOCLINK_REASON_GRAPH_GAP},
        {"Ghost.Restored", 1, NULL, CBM_DOCLINK_REASON_GRAPH_GAP},
        /* A rejected test-only name affects test lookups but never product lookups. */
        {"HeldOnlyByTests", 3, NULL, CBM_DOCLINK_REASON_MISSING},
        {"HeldOnlyByTests", 5, NULL, CBM_DOCLINK_REASON_GRAPH_GAP},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const CBMDocLink link = {.raw = cases[i].raw, .def_line = 1};
        cbm_doclink_outcome_t out = {0};
        resolver->resolve(index, NULL, cases[i].run_file, &link, graph, &out);
        if (cases[i].target) {
            ASSERT_EQ(out.kind, CBM_DOCLINK_EDGE);
            ASSERT_NOT_NULL(out.target);
            ASSERT_TRUE(out.exact);
            ASSERT_STR_EQ(out.target->qualified_name, cases[i].target);
        } else {
            ASSERT_EQ(out.kind, CBM_DOCLINK_UNRESOLVED);
            ASSERT_EQ(out.reason, cases[i].reason);
            ASSERT_NULL(out.target);
        }
    }
    resolver->destroy(index);
    files[BAD_SCOPE_ROW].run_file = -1;
    ASSERT_NULL(resolver->build(&in));
    cbm_gbuf_free(graph);
    for (size_t i = 0; i < sizeof(results) / sizeof(results[0]); i++) {
        cbm_free_result(results[i]);
    }
    PASS();
}

static char cs_ambiguity_record[256];
static int cs_ambiguity_records;

static void capture_cs_ambiguity(const char *line) {
    if (strstr(line, "msg=doc_links.cs.ambiguous ")) {
        snprintf(cs_ambiguity_record, sizeof(cs_ambiguity_record), "%s", line);
        cs_ambiguity_records++;
    }
}

static int index_cs_ambiguity(const char *repo, const char *db) {
    CBMLogLevel level = cbm_log_get_level();
    CBMLogFormat format = cbm_log_get_format();
    cs_ambiguity_record[0] = '\0';
    cs_ambiguity_records = 0;
    cbm_log_set_level(CBM_LOG_INFO);
    cbm_log_set_format(CBM_LOG_FORMAT_TEXT);
    cbm_log_set_sink(capture_cs_ambiguity);
    int rc = dm_index(repo, db, NULL);
    cbm_log_set_sink(NULL);
    cbm_log_set_format(format);
    cbm_log_set_level(level);
    return rc;
}

TEST(doclinks_cs_outcomes) {
    char tmp[] = "/tmp/cbm_dlcs_outcomes_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Types.cs"),
                  "namespace Library {\n"
                  "    public class Widget { }\n"
                  "    public record Rec(int Width);\n"
                  "    public struct Point { public Point(int n) { } }\n"
                  "    public struct Explicit { public Explicit() { } }\n"
                  "    public class Sample : Outside.Parent {\n"
                  "        static Sample() { }\n"
                  "        public int Value { get; set; }\n"
                  "        public int this[int index] { get { return index; } }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Library;\n"
                  "/// <see cref=\"Widget()\"/> <see cref=\"Widget(int)\"/>\n"
                  "/// <see cref=\"Rec(Rec)\"/> <see cref=\"Point.Point\"/>\n"
                  "/// <see cref=\"M:Library.Sample.#cctor\"/>\n"
                  "/// <see cref=\"Sample.get_Value\"/> <see cref=\"Sample.get_Item\"/>\n"
                  "/// <see cref=\"Sample.set_Value\"/>\n"
                  "/// <see cref=\"Sample.Absent\"/> <see cref=\"Library.Absent\"/>\n"
                  "/// <see cref=\"N:Library\"/>\n"
                  "/// <see cref=\"Explicit.Explicit\"/>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/outcomes.db", tmp);
    ASSERT_EQ(index_cs_ambiguity(tmp, db), 0);
    ASSERT_EQ(cs_ambiguity_records, 1);
    const char *expected = "level=info msg=doc_links.cs.ambiguous scope_rules=1 shared_trees=0 "
                           "assemblies=0 flavours=0 unseen_parts=0 limits=0";
    ASSERT_STR_EQ(cs_ambiguity_record, expected);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Types.Sample.Sample", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"tier\":\"exact\""));
    dm_edge(db, "Docs.Docs", "Types.Sample.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Docs.Docs", "Types.Explicit.Explicit", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    const struct {
        const char *raw;
        const char *reason;
    } cases[] = {
        {"Widget()", "graph_gap"},
        {"Widget(int)", "missing"},
        {"Rec(Rec)", "graph_gap"},
        {"Point.Point", "ambiguous"},
        {"Sample.get_Item", "graph_gap"},
        {"Sample.Absent", "external"},
        {"Library.Absent", "missing"},
        {"N:Library", "graph_gap"},
    };
    char reason[80];
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        dm_row(db, "Docs.cs", cases[i].raw, reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, cases[i].reason);
    }
    char quiet[512];
    snprintf(quiet, sizeof(quiet), "%s/quiet", tmp);
    th_write_file(TH_PATH(tmp, "quiet/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "quiet/Docs.cs"),
                  "/// <see cref=\"Missing\"/>\npublic class Docs { }\n");
    snprintf(db, sizeof(db), "%s/quiet.db", tmp);
    ASSERT_EQ(index_cs_ambiguity(quiet, db), 0);
    ASSERT_EQ(cs_ambiguity_records, 0);
    dm_row(db, "Docs.cs", "Missing", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_scope_candidates) {
    char tmp[] = "/tmp/cbm_dlcs_scope_candidates_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Outer.cs"),
                  "namespace Outer {\n"
                  "    public class Choice { }\n"
                  "    public static class Tools {\n"
                  "        public static int Value;\n"
                  "        public class Nested { }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Inner.cs"),
                  "namespace Inner { public class Choice { } }\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Outer;\n"
                  "using static Outer.Tools;\n"
                  "using Same = Outer.Choice;\n"
                  "using Same = Outer.Choice;\n"
                  "using Alone = Inner.Choice;\n"
                  "using Both = Inner.Choice;\n"
                  "using Both = Outer.Choice;\n"
                  "/// <see cref=\"Same\"/> <see cref=\"Choice\"/> <see cref=\"Alone\"/>\n"
                  "/// <see cref=\"Both\"/> <see cref=\"Value\"/> <see cref=\"Tools.Nested\"/>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/candidates.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "Outer.Choice", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "Docs.Docs", "Inner.Choice", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Outer.Tools.Value", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Outer.Tools.Nested", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "Docs.cs", "Both", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_local_memo) {
    char tmp[] = "/tmp/cbm_dlcs_local_memo_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n");
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Outer.cs"),
                  "namespace Outer {\n"
                  "    public class Choice { }\n"
                  "    public static class Tools { public static int Value; }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Inner.cs"),
                  "namespace Inner { public class Choice { } }\n");
    th_write_file(TH_PATH(tmp, "Imports.cs"), "global using static Outer.Tools;\n");
    th_write_file(TH_PATH(tmp, "Other.cs"),
                  "using Inner;\n"
                  "/// <see cref=\"Choice\"/> <see cref=\"Value\"/> <see cref=\"Unknown\"/>\n"
                  "public class Other : Choice { }\n");
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Outer;\n"
                  "/// <see cref=\"Choice\"/> <see cref=\"Value\"/> <see cref=\"Unknown\"/>\n"
                  "public class First { }\n"
                  "/// <see cref=\"Choice\"/> <see cref=\"Value\"/> <see cref=\"Unknown\"/>\n"
                  "public class Second { }\n"
                  "namespace Feature {\n"
                  "    using Inner;\n"
                  "    /// <see cref=\"Choice\"/> <see cref=\"Value\"/>\n"
                  "    public class Third { }\n"
                  "    /// <see cref=\"Choice\"/> <see cref=\"Value\"/>\n"
                  "    public class Fourth { }\n"
                  "}\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/local-memo.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    const char *classes[] = {"Docs.First", "Docs.Second", "Docs.Third", "Docs.Fourth", "Other.Other"};
    const int choice_lines[] = {2, 4, 8, 10, 2};
    for (size_t i = 0; i < sizeof(classes) / sizeof(classes[0]); i++) {
        const char *choice = i < 2 ? "Outer.Choice" : "Inner.Choice";
        dm_edge(db, classes[i], choice, props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        ASSERT_NOT_NULL(strstr(props, "\"count\":1"));
        char line_property[32];
        snprintf(line_property, sizeof(line_property), "\"line\":%d,", choice_lines[i]);
        ASSERT_NOT_NULL(strstr(props, line_property));
        dm_edge(db, classes[i], "Outer.Tools.Value", props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
    }
    const char *missing = "SELECT COUNT(*) FROM doc_link_unresolved WHERE raw = 'Unknown' "
                          "AND reason = 'missing'";
    ASSERT_EQ(dm_count(db, missing), 3);
    const char *missing_sites =
        "WITH expected(path, source_line) AS (VALUES ('Docs.cs', 2), ('Docs.cs', 4), ('Other.cs', 2)) "
        "SELECT COUNT(*) FROM expected WHERE (SELECT COUNT(*) FROM doc_link_unresolved "
        "WHERE rel_path = path AND line = source_line AND raw = 'Unknown' AND reason = 'missing') = 1";
    ASSERT_EQ(dm_count(db, missing_sites), 3);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_unit_memo) {
    char tmp[] = "/tmp/cbm_dlcs_unit_memo_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n");
    th_write_file(TH_PATH(tmp, "Outer.cs"),
                  "namespace Outer { public class Both { } public class Only { } }");
    th_write_file(TH_PATH(tmp, "Inner.cs"),
                  "namespace Inner { public class Both { } }");
    th_write_file(TH_PATH(tmp, "Usings.cs"), "global using Outer;\nglobal using Inner;\n");
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    enum { DOCS = 64 }; /* Above the parallel pipeline's 50-file cutoff. */
    for (int i = 0; i < DOCS; i++) {
        char path[40];
        char source[200];
        snprintf(path, sizeof(path), "Docs%d.cs", i);
        snprintf(source, sizeof(source),
                 "%s/// <see cref=\"Both\"/> <see cref=\"Only\"/>\npublic class Docs%d { }\n",
                 i % 2 == 0 ? "using Outer;\n" : "", i);
        th_write_file(TH_PATH(tmp, path), source);
    }

    char db[512];
    snprintf(db, sizeof(db), "%s/unit-memo.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    for (int i = 0; i < DOCS; i++) {
        char qn[40];
        int n;
        snprintf(qn, sizeof(qn), "Docs%d.Docs%d", i, i);
        dm_edge(db, qn, "Outer.Only", props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        ASSERT_NOT_NULL(strstr(props, "\"count\":1"));
    }
    const char *ambiguous = "SELECT COUNT(*) FROM doc_link_unresolved WHERE raw = 'Both' "
                            "AND reason = 'ambiguous'";
    ASSERT_EQ(dm_count(db, ambiguous), DOCS);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_inherited) {
    char tmp[] = "/tmp/cbm_dlcs_inherited_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Types.cs"),
                  "namespace System { public class Object { public void Root() { } } }\n"
                  "namespace Library {\n"
                  "    public class Base { public void Run() { } }\n"
                  "    public class Mid : Base { public new void Run() { } }\n"
                  "    public class Child : Mid { }\n"
                  "}\n");
    char chain[8192];
    int len = snprintf(chain, sizeof(chain), "public class Node0 { public void Far() { } }\n");
    for (int i = 1; i <= 66; i++) {
        ASSERT_GT(len, 0);
        ASSERT_LT((size_t)len, sizeof(chain));
        len += snprintf(chain + len, sizeof(chain) - (size_t)len,
                        "public class Node%d : Node%d { }\n", i, i - 1);
    }
    th_write_file(TH_PATH(tmp, "Chain.cs"), chain);
    th_write_file(TH_PATH(tmp, "Docs.cs"),
                  "using Library;\n"
                  "/// <see cref=\"Child.Run()\"/> <see cref=\"Child.Root()\"/>\n"
                  "/// <see cref=\"Node64.Far()\"/> <see cref=\"Node65.Far()\"/>\n"
                  "/// <see cref=\"Node66.Far()\"/>\n"
                  "public class Docs { }\n");

    for (int enabled = 0; enabled <= 1; enabled++) {
        char db[512];
        snprintf(db, sizeof(db), "%s/inherited-%d.db", tmp, enabled);
        cbm_doclink_cs_test_enable_inherited(enabled != 0);
        int rc = dm_index(tmp, db, NULL);
        cbm_doclink_cs_test_enable_inherited(false);
        ASSERT_EQ(rc, 0);

        char reason[80];
        if (!enabled) {
            dm_row(db, "Docs.cs", "Child.Run()", reason, sizeof(reason), NULL, 0);
            ASSERT_STR_EQ(reason, "missing");
            dm_row(db, "Docs.cs", "Child.Root()", reason, sizeof(reason), NULL, 0);
            ASSERT_STR_EQ(reason, "missing");
            continue;
        }
        char props[256];
        int n;
        dm_edge(db, "Docs.Docs", "Types.Mid.Run", props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        dm_edge(db, "Docs.Docs", "Types.Object.Root", props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        dm_edge(db, "Docs.Docs", "Chain.Node0.Far", props, sizeof(props), &n);
        ASSERT_EQ(n, 1);
        ASSERT_NOT_NULL(strstr(props, "\"count\":1"));
        dm_row(db, "Docs.cs", "Node65.Far()", reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, "graph_gap");
        dm_row(db, "Docs.cs", "Node66.Far()", reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, "graph_gap");
    }
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_member_views) {
    char tmp[] = "/tmp/cbm_dlcs_member_views_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    const char project[] = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";
    th_write_file(TH_PATH(tmp, "one/One.csproj"), project);
    th_write_file(TH_PATH(tmp, "two/Two.csproj"), project);
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "shared/Core.cs"),
                  "namespace Library {\n"
                  "    public partial class Tool {\n"
                  "        public void Shared() { }\n"
                  "        public int this[int index] { get { return index; } }\n"
                  "        /// <see cref=\"Only()\"/> <see cref=\"ForeignType.Inner\"/>\n"
                  "        public void Refer() { }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "one/Part.cs"),
                  "namespace Library { public partial class Tool {\n"
                  "    public void Only() { }\n"
                  "    public class ForeignType { public class Inner { } }\n"
                  "} }\n");
    th_write_file(TH_PATH(tmp, "one/Docs.cs"),
                  "using Library;\n"
                  "/// <see cref=\"Tool.Shared()\"/> <see cref=\"Tool.Only()\"/>\n"
                  "/// <see cref=\"Tool.get_Item\"/>\n"
                  "/// <see cref=\"Tool.ForeignType\"/>\n"
                  "public class Docs { }\n");
    th_write_file(TH_PATH(tmp, "two/Docs.cs"),
                  "using Library;\n"
                  "/// <see cref=\"Tool.Shared()\"/> <see cref=\"Tool.Only()\"/>\n"
                  "/// <see cref=\"Tool.ForeignType\"/> <see cref=\"Tool.NotThere()\"/>\n"
                  "public class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/graph.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "one.Docs.Docs", "Core.Tool.Shared", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "one.Docs.Docs", "Part.Tool.Only", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "one.Docs.Docs", "Part.Tool.ForeignType", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "two.Docs.Docs", "Core.Tool.Shared", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "one/Docs.cs", "Tool.get_Item", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "graph_gap");
    dm_row(db, "two/Docs.cs", "Tool.Only()", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "two/Docs.cs", "Tool.ForeignType", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "two/Docs.cs", "Tool.NotThere()", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    dm_row(db, "shared/Core.cs", "Only()", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    dm_row(db, "shared/Core.cs", "ForeignType.Inner", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "ambiguous");
    const char *ordered = "SELECT count(*) FROM doc_link_unresolved a "
                          "JOIN doc_link_unresolved b ON a.rowid < b.rowid "
                          "WHERE a.raw = 'Tool.Only()' AND b.raw = 'Tool.ForeignType'";
    ASSERT_EQ(dm_count(db, ordered), 1);
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_link_dispatch) {
    const char *path = "Scope.cs";
    CBMFileResult *source = dm_extract(
        "namespace Library {\n"
        "    public class Target { }\n"
        "    public class Scope<T> {\n"
        "        public void Method<U>() { }\n"
        "    }\n"
        "}\n",
        CBM_LANG_CSHARP, path);
    ASSERT_NOT_NULL(source);
    ASSERT_NOT_NULL(source->doc_scope);
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    ASSERT_GT(cbm_gbuf_upsert_node(graph, "Class", "Target", "p.Scope.Target", path, 2, 2, NULL), 0);
    const cbm_gbuf_node_t *target = cbm_gbuf_find_by_qn(graph, "p.Scope.Target");
    ASSERT_NOT_NULL(target);
    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    const cbm_doclink_file_t files[] = {
        {.rel_path = "Empty.cs", .run_file = 1},
        {.rel_path = path, .scope = source->doc_scope, .run_file = 0},
    };
    const cbm_doclink_build_in_t in = {
        .ctx = &ctx, .graph = graph, .files = files, .file_count = 2, .run_file_count = 3,
    };
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    void *index = resolver->build(&in);
    ASSERT_NOT_NULL(index);
    const struct {
        const void *index;
        const char *raw;
        int file;
        bool file_doc;
        cbm_doclink_kind_t kind;
        cbm_doclink_reason_t reason;
    } cases[] = {
        {index, "global::Library.Target", 0, true, CBM_DOCLINK_EDGE, CBM_DOCLINK_REASON_MISSING},
        {index, "T", 0, false, CBM_DOCLINK_LOCAL, CBM_DOCLINK_REASON_MISSING},
        {index, "U", 0, false, CBM_DOCLINK_LOCAL, CBM_DOCLINK_REASON_MISSING},
        {index, "U", 0, true, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {index, "Unavailable", 1, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {index, "int[]", 1, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_EXTERNAL},
        {index, NULL, 1, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_UNPARSEABLE},
        {index, NULL, -1, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {index, NULL, 2, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {index, NULL, 3, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
        {NULL, NULL, 0, false, CBM_DOCLINK_UNRESOLVED, CBM_DOCLINK_REASON_MISSING},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const CBMDocLink link = {.raw = cases[i].raw,
                                 .line = 99,
                                 .def_line = 4,
                                 .flags = cases[i].file_doc ? CBM_DOCLINK_FLAG_FILE : 0};
        bool mapped = cases[i].index && cases[i].file >= 0 && cases[i].file < 2;
        const CBMDocLink *request = mapped ? &link : NULL;
        cbm_doclink_outcome_t out = {
            .target = target, .exact = true, .target_first = 5, .target_last = 9,
        };
        resolver->resolve(cases[i].index, NULL, cases[i].file, request, graph, &out);
        ASSERT_EQ(out.kind, cases[i].kind);
        ASSERT_EQ(out.reason, cases[i].reason);
        ASSERT_EQ(out.target_first, 5);
        ASSERT_EQ(out.target_last, 9);
        if (out.kind == CBM_DOCLINK_EDGE) {
            ASSERT_NOT_NULL(out.target);
            ASSERT_TRUE(out.exact);
            ASSERT_STR_EQ(out.target->qualified_name, "p.Scope.Target");
        } else {
            ASSERT_NULL(out.target);
            ASSERT_FALSE(out.exact);
        }
    }
    resolver->destroy(index);
    cbm_gbuf_free(graph);
    cbm_free_result(source);
    PASS();
}

TEST(doclinks_cs_project_usings) {
    char tmp[] = "/tmp/cbm_dlcs_project_usings_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "App/App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n"
                  "  <ItemGroup><Using Include=\"Library.Tool\" Alias=\"ProjectTool\"/></ItemGroup>\n"
                  "</Project>\n");
    th_write_file(TH_PATH(tmp, "App/Directory.Build.props"),
                  "<Project><ItemGroup><Using Include=\"PropsOnly\"/></ItemGroup></Project>\n");
    th_write_file(TH_PATH(tmp, "App/Imports.cs"), "global using Library;\nglobal using Library;\n");
    th_write_file(TH_PATH(tmp, "App/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "Library.cs"),
                  "namespace Library { public class Tool { } public class Helper { } }\n");
    th_write_file(TH_PATH(tmp, "PropsOnly.cs"),
                  "namespace PropsOnly { public class Settings { } }\n");
    th_write_file(TH_PATH(tmp, "App/Docs.cs"),
                  "/// <see cref=\"ProjectTool\"/> <see cref=\"Helper\"/> <see cref=\"Tool\"/>\n"
                  "/// <see cref=\"Settings\"/>\n"
                  "public class Docs { }\n");
    th_write_file(TH_PATH(tmp, "Outside/Docs.cs"),
                  "/// <see cref=\"ProjectTool\"/>\npublic class Docs { }\n");

    char db[512];
    snprintf(db, sizeof(db), "%s/graph.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    char props[256];
    int n;
    dm_edge(db, "App.Docs.Docs", "Library.Tool", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    dm_edge(db, "App.Docs.Docs", "Library.Helper", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "App.Docs.Docs", "PropsOnly.Settings", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    char reason[80];
    dm_row(db, "Outside/Docs.cs", "ProjectTool", reason, sizeof(reason), NULL, 0);
    ASSERT_STR_EQ(reason, "missing");
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_scope_open) {
    char tmp[] = "/tmp/cbm_dlcs_scope_open_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    const char project[] = "<Project Sdk=\"Microsoft.NET.Sdk\">\n</Project>\n";
    th_write_file(TH_PATH(tmp, "Closed/Closed.csproj"), project);
    th_write_file(TH_PATH(tmp, "Closed/Docs.cs"),
                  "namespace ClosedScope {\n"
                  "    /// <see cref=\"Absent\"/>\n"
                  "    public class ClosedDoc { }\n"
                  "}\n"
                  "namespace LocalScope {\n"
                  "    using External.LocalApi;\n"
                  "    /// <see cref=\"LocalMissing\"/>\n"
                  "    public class LocalDoc { }\n"
                  "    namespace Nested {\n"
                  "        /// <see cref=\"NestedMissing\"/>\n"
                  "        public class NestedDoc { }\n"
                  "    }\n"
                  "}\n");
    th_write_file(TH_PATH(tmp, "Open/Open.csproj"), project);
    th_write_file(TH_PATH(tmp, "Open/Imports.cs"), "global using External.ProjectApi;\n");
    th_write_file(TH_PATH(tmp, "Open/Docs.cs"),
                  "public class LocalTarget { }\n"
                  "/// <see cref=\"ProjectMissing\"/> <see cref=\"LocalTarget\"/>\n"
                  "/// <see cref=\"LocalTarget\"/>\n"
                  "public class ProjectDoc { }\n");
    th_write_file(TH_PATH(tmp, "Loose.cs"),
                  "/// <see cref=\"LooseMissing\"/>\npublic class LooseDoc { }\n");
    th_write_file(TH_PATH(tmp, "Empty.cs"), "");

    char db[512];
    snprintf(db, sizeof(db), "%s/graph.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);

    const struct {
        const char *file;
        const char *raw;
        const char *reason;
    } cases[] = {
        {"Closed/Docs.cs", "Absent", "missing"},
        {"Closed/Docs.cs", "LocalMissing", "external"},
        {"Closed/Docs.cs", "NestedMissing", "external"},
        {"Open/Docs.cs", "ProjectMissing", "external"},
        {"Loose.cs", "LooseMissing", "missing"},
    };
    char reason[80];
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        dm_row(db, cases[i].file, cases[i].raw, reason, sizeof(reason), NULL, 0);
        ASSERT_STR_EQ(reason, cases[i].reason);
    }
    char props[256];
    int n;
    dm_edge(db, "Open.Docs.ProjectDoc", "Open.Docs.LocalTarget", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    ASSERT_NOT_NULL(strstr(props, "\"count\":2"));
    th_cleanup(tmp);
    PASS();
}

TEST(doclinks_cs_index_build) {
    char tmp[] = "/tmp/cbm_dlcs_index_build_XXXXXX";
    ASSERT_NOT_NULL(cbm_mkdtemp(tmp));
    th_write_file(TH_PATH(tmp, "App/App.csproj"),
                  "<Project Sdk=\"Microsoft.NET.Sdk\">\n"
                  "  <ItemGroup><Using Include=\"Lib\" /></ItemGroup>\n"
                  "</Project>\n");
    th_write_file(TH_PATH(tmp, "Shared/Base.cs"),
                  "namespace Lib { public class Base { public int Value; } }\n");
    th_write_file(TH_PATH(tmp, "App/Tools.cs"),
                  "namespace Lib { public partial class Tools : Base { public int Number; } }\n");
    th_write_file(TH_PATH(tmp, "App/More.cs"),
                  "namespace Lib { public partial class Tools { public void Run() { } } }\n");
    th_write_file(TH_PATH(tmp, "App/Empty.cs"), "");
    th_write_file(TH_PATH(tmp, "App/Docs.cs"),
                  "/// <see cref=\"Tools\"/> <see cref=\"Tools.Run()\"/>\n"
                  "/// <see cref=\"Tools.Number\"/> <see cref=\"Tools.Missing\"/>\n"
                  "public class Docs { }\n");
    char db[512];
    snprintf(db, sizeof(db), "%s/graph.db", tmp);
    ASSERT_EQ(dm_index(tmp, db, NULL), 0);
    char props[256];
    int n;
    dm_edge(db, "Docs.Docs", "More.Tools.Run", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);
    dm_edge(db, "Docs.Docs", "Tools.Tools.Number", props, sizeof(props), &n);
    ASSERT_EQ(n, 1);

    char reason[80];
    dm_row(db, "App/Docs.cs", "Tools.Missing", reason, sizeof(reason), NULL, 0);
    ASSERT_TRUE(reason[0] != '\0');

    const cbm_pipeline_ctx_t ctx = {.project_name = "p"};
    cbm_gbuf_t *graph = cbm_gbuf_new("p", ".");
    ASSERT_NOT_NULL(graph);
    const cbm_doclink_build_in_t empty = {.ctx = &ctx, .graph = graph};
    const cbm_doclink_resolver_t *resolver = &cbm_doclink_cs_resolver;
    void *empty_rust = resolver->build(&empty);
    ASSERT_NOT_NULL(empty_rust);
    resolver->destroy(empty_rust);
    cbm_gbuf_free(graph);
    th_cleanup(tmp);
    PASS();
}

/* ── Suite ───────────────────────────────────────────────────────── */

int test_rst_resolver_regression(void);
int test_adoc_resolver_regression(void);

SUITE(doclinks) {
    RUN_TEST(rst_resolver_regression);
    RUN_TEST(adoc_resolver_regression);
    /* Markdown strategies */
    RUN_TEST(doclinks_md_inline_link);
    RUN_TEST(doclinks_md_backtick_path);
    RUN_TEST(doclinks_md_bare_mention);
    RUN_TEST(doclinks_md_non_file_link_ignored);
    RUN_TEST(doclinks_md_link_with_anchor_resolves_file);

    /* Dedupe + resolution + guards */
    RUN_TEST(doclinks_dedupe_keeps_count);
    RUN_TEST(doclinks_resolves_relative_to_file_dir);
    RUN_TEST(doclinks_unresolvable_target_no_edge);
    RUN_TEST(doclinks_null_repo_path_skips);
    RUN_TEST(doclinks_cancelled_before_first_file);
    RUN_TEST(doclinks_emits_in_file_then_target_id_order);

    /* Reference-kind precedence (rooted / explicit-relative / bare) */
    RUN_TEST(doclinks_rooted_reference_skips_directory_join);
    RUN_TEST(doclinks_explicit_relative_no_root_fallback);

    /* Negative controls / regression guards */
    RUN_TEST(doclinks_long_line_no_truncation);
    RUN_TEST(doclinks_many_distinct_targets_no_cap);
    RUN_TEST(doclinks_dotdot_escaping_root_dropped);
    RUN_TEST(doclinks_bare_url_in_prose_no_edge);
    RUN_TEST(doclinks_backtick_basename_does_not_fuzzy_match);
    RUN_TEST(doclinks_crlf_line_endings);
    RUN_TEST(doclinks_fenced_code_block_bare_mention_pinned);
    RUN_TEST(doclinks_rs_line_indexes_repository);
    RUN_TEST(doclinks_rs_line_indexes_bounds);
    RUN_TEST(doclinks_rs_index_full_and_incremental);
    RUN_TEST(doclinks_rs_lookup_repository);
    RUN_TEST(doclinks_rs_binding_repository);
    RUN_TEST(doclinks_rs_scope_repository);
    RUN_TEST(doclinks_rs_scope_bounds);
    RUN_TEST(doclinks_rs_reference_repository);
    RUN_TEST(doclinks_rs_reference_notes_and_bounds);
    RUN_TEST(doclinks_cs_scope_repository);
    RUN_TEST(doclinks_cs_scope_bounds);
    RUN_TEST(doclinks_cs_source_location);
    RUN_TEST(doclinks_cs_unordered_type_location);
    RUN_TEST(doclinks_cs_node_binding_repository);
    RUN_TEST(doclinks_cs_node_binding_qn_limit);
    RUN_TEST(doclinks_cs_index_diagnostics_parity);
    RUN_TEST(doclinks_cs_msbuild_diagnostic_totals);
    RUN_TEST(doclinks_cs_reference_binding);
    RUN_TEST(doclinks_cs_reference_path);
    RUN_TEST(doclinks_cs_signature);
    RUN_TEST(doclinks_cs_successful_signature_work);
    RUN_TEST(doclinks_cs_member_candidates);
    RUN_TEST(doclinks_cs_overload_targets);
    RUN_TEST(doclinks_cs_declaration_targets);
    RUN_TEST(doclinks_cs_lexical_lookup);
    RUN_TEST(doclinks_cs_hierarchy);
    RUN_TEST(doclinks_cs_entity_names);
    RUN_TEST(doclinks_cs_import_indexes);
    RUN_TEST(doclinks_cs_namespaces);
    RUN_TEST(doclinks_cs_member_index);
    RUN_TEST(doclinks_cs_units);
    RUN_TEST(doclinks_cs_entity_build);
    RUN_TEST(doclinks_cs_using_resolution);
    RUN_TEST(doclinks_cs_scope_transaction);
    RUN_TEST(doclinks_cs_outcomes);
    RUN_TEST(doclinks_cs_scope_candidates);
    RUN_TEST(doclinks_cs_local_memo);
    RUN_TEST(doclinks_cs_unit_memo);
    RUN_TEST(doclinks_cs_inherited);
    RUN_TEST(doclinks_cs_member_views);
    RUN_TEST(doclinks_cs_link_dispatch);
    RUN_TEST(doclinks_cs_project_usings);
    RUN_TEST(doclinks_cs_scope_open);
    RUN_TEST(doclinks_cs_index_build);
}
