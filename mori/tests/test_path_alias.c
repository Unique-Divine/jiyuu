/*
 * test_path_alias.c -- Tests for build-tool path alias resolution.
 *
 * Covers the in-memory resolver (cbm_path_alias_resolve), the
 * directory-scoped collection lookup (cbm_path_alias_find_for_file),
 * and the resource-cap behaviour. Filesystem-based loading is exercised
 * indirectly via the integration test that builds a tmp tsconfig tree.
 */
#include "test_framework.h"
#include "test_helpers.h"
#include "../src/pipeline/path_alias.h"
#include "../src/foundation/compat.h"
#include "../src/foundation/compat_fs.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Build a path alias map programmatically (no file I/O), respecting the
 * specificity ordering invariant the loader establishes via qsort. */
static cbm_path_alias_map_t *make_map(const char *base_url, int count, ...) {
    cbm_path_alias_map_t *map = calloc(1, sizeof(*map));
    map->base_url = base_url ? strdup(base_url) : NULL;
    map->entries = calloc((size_t)count, sizeof(cbm_path_alias_t));
    map->count = count;

    va_list args;
    va_start(args, count);
    for (int i = 0; i < count; i++) {
        const char *alias_pattern = va_arg(args, const char *);
        const char *target_pattern = va_arg(args, const char *);
        const char *star = strchr(alias_pattern, '*');
        if (star) {
            map->entries[i].has_wildcard = true;
            map->entries[i].alias_prefix =
                cbm_strndup(alias_pattern, (size_t)(star - alias_pattern));
            map->entries[i].alias_suffix = strdup(star + 1);
        } else {
            map->entries[i].has_wildcard = false;
            map->entries[i].alias_prefix = strdup(alias_pattern);
            map->entries[i].alias_suffix = strdup("");
        }
        const char *tstar = strchr(target_pattern, '*');
        if (tstar) {
            map->entries[i].target_prefix =
                cbm_strndup(target_pattern, (size_t)(tstar - target_pattern));
            map->entries[i].target_suffix = strdup(tstar + 1);
        } else {
            map->entries[i].target_prefix = strdup(target_pattern);
            map->entries[i].target_suffix = strdup("");
        }
    }
    va_end(args);

    /* Mimic the loader's specificity sort. */
    for (int i = 0; i < count - 1; i++) {
        for (int j = i + 1; j < count; j++) {
            size_t li = strlen(map->entries[i].alias_prefix);
            size_t lj = strlen(map->entries[j].alias_prefix);
            if (lj > li) {
                cbm_path_alias_t tmp = map->entries[i];
                map->entries[i] = map->entries[j];
                map->entries[j] = tmp;
            }
        }
    }
    return map;
}

/* make_map() allocates with the C allocator, the loader through the memory
 * core, so a map built here is freed with this helper and never handed to
 * cbm_path_alias_collection_free. */
static void free_map(cbm_path_alias_map_t *map) {
    if (!map) {
        return;
    }
    for (int i = 0; i < map->count; i++) {
        free(map->entries[i].alias_prefix);
        free(map->entries[i].alias_suffix);
        free(map->entries[i].target_prefix);
        free(map->entries[i].target_suffix);
    }
    free(map->entries);
    free(map->base_url);
    free(map);
}

/* ── Basic wildcard alias ──────────────────────────────────────── */

TEST(path_alias_at_wildcard) {
    cbm_path_alias_map_t *m = make_map(NULL, 1, "@/*", "src/*");
    char *r = cbm_path_alias_resolve(m, "@/lib/auth");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "src/lib/auth");
    free(r);
    free_map(m);
    PASS();
}

TEST(path_alias_at_nested) {
    cbm_path_alias_map_t *m = make_map(NULL, 1, "@/*", "src/*");
    char *r = cbm_path_alias_resolve(m, "@/components/Button");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "src/components/Button");
    free(r);
    free_map(m);
    PASS();
}

/* ── Specificity ordering: longest matching prefix wins ────────── */

TEST(path_alias_specificity_longest_first) {
    // @/lib/* must beat @/* even though @/* would also match.
    cbm_path_alias_map_t *m =
        make_map(NULL, 2, "@/*", "src/*", "@/lib/*", "src/shared/lib/*");
    char *r = cbm_path_alias_resolve(m, "@/lib/auth");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "src/shared/lib/auth");
    free(r);
    /* Non-/lib paths still match the broader rule. */
    char *r2 = cbm_path_alias_resolve(m, "@/components/X");
    ASSERT_NOT_NULL(r2);
    ASSERT_STR_EQ(r2, "src/components/X");
    free(r2);
    free_map(m);
    PASS();
}

/* ── Exact match (no wildcard) ─────────────────────────────────── */

TEST(path_alias_exact_match) {
    cbm_path_alias_map_t *m = make_map(NULL, 1, "@app/config", "src/config/index");
    char *r = cbm_path_alias_resolve(m, "@app/config");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "src/config/index");
    free(r);
    /* Anything else under @app/ should not match. */
    char *miss = cbm_path_alias_resolve(m, "@app/other");
    ASSERT_NULL(miss);
    free_map(m);
    PASS();
}

/* ── Extension stripping ───────────────────────────────────────── */

TEST(path_alias_strips_ext) {
    cbm_path_alias_map_t *m = make_map(NULL, 1, "@/*", "src/*.ts");
    char *r = cbm_path_alias_resolve(m, "@/lib/auth");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "src/lib/auth");
    free(r);
    free_map(m);
    PASS();
}

/* ── baseUrl fallback for non-relative, non-package imports ────── */

TEST(path_alias_baseurl_fallback) {
    cbm_path_alias_map_t *m = make_map("src", 0);
    /* Looks like a sub-path → resolve against baseUrl. */
    char *r = cbm_path_alias_resolve(m, "lib/auth");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "src/lib/auth");
    free(r);
    /* Bare package name → not a baseUrl candidate. */
    char *miss = cbm_path_alias_resolve(m, "react");
    ASSERT_NULL(miss);
    free_map(m);
    PASS();
}

/* ── NULL safety ───────────────────────────────────────────────── */

TEST(path_alias_null_safety) {
    ASSERT_NULL(cbm_path_alias_resolve(NULL, "anything"));
    cbm_path_alias_map_t *m = make_map(NULL, 1, "@/*", "src/*");
    ASSERT_NULL(cbm_path_alias_resolve(m, NULL));
    free_map(m);
    /* Free of NULL collection is a no-op, not a crash. */
    cbm_path_alias_collection_free(NULL);
    PASS();
}

/* ── Collection lookup: nearest-ancestor scope wins ───────────── */

TEST(path_alias_find_for_file_nearest_ancestor) {
    /* Build a synthetic collection by hand: two scopes, "" (root) and
     * "apps/manager". A file inside apps/manager/src/... must pick the
     * deeper scope; a file under packages/utils must fall back to root. */
    cbm_path_alias_collection_t *coll = calloc(1, sizeof(*coll));
    coll->scopes = calloc(2, sizeof(cbm_path_alias_scope_t));
    coll->count = 2;

    /* Order matters: most specific first (loader does this via qsort). */
    coll->scopes[0].dir_prefix = strdup("apps/manager");
    coll->scopes[0].map = make_map(NULL, 1, "@/*", "src/*");

    coll->scopes[1].dir_prefix = strdup("");
    coll->scopes[1].map = make_map(NULL, 1, "@root/*", "shared/*");

    const cbm_path_alias_map_t *m1 =
        cbm_path_alias_find_for_file(coll, "apps/manager/src/lib/auth.ts");
    ASSERT_NOT_NULL(m1);
    ASSERT_EQ(m1->count, 1);
    ASSERT_STR_EQ(m1->entries[0].alias_prefix, "@/");

    const cbm_path_alias_map_t *m2 =
        cbm_path_alias_find_for_file(coll, "packages/utils/index.ts");
    ASSERT_NOT_NULL(m2);
    ASSERT_EQ(m2->count, 1);
    ASSERT_STR_EQ(m2->entries[0].alias_prefix, "@root/");

    for (int i = 0; i < coll->count; i++) {
        free(coll->scopes[i].dir_prefix);
        free_map(coll->scopes[i].map);
    }
    free(coll->scopes);
    free(coll);
    PASS();
}

/* ── End-to-end via the loader: real tsconfig in a tmp dir ─────── */

static int write_file(const char *path, const char *content) {
    FILE *f = fopen(path, "w");
    if (!f) {
        return -1;
    }
    size_t len = strlen(content);
    int rc = fwrite(content, 1, len, f) == len ? 0 : -1;
    fclose(f);
    return rc;
}

TEST(path_alias_loader_monorepo) {
    char tmpl[256];
    snprintf(tmpl, sizeof(tmpl), "/tmp/cbm_palias_XXXXXX");
    char *root = cbm_mkdtemp(tmpl);
    ASSERT_NOT_NULL(root);

    char sub[512];
    snprintf(sub, sizeof(sub), "%s/apps", root);
    cbm_mkdir(sub);
    snprintf(sub, sizeof(sub), "%s/apps/manager", root);
    cbm_mkdir(sub);

    char path[512];
    snprintf(path, sizeof(path), "%s/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@root/*\": [\"shared/*\"]\n    }\n  }\n}\n"),
              0);
    snprintf(path, sizeof(path), "%s/apps/manager/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  // monorepo subpackage\n  \"compilerOptions\": {\n"
                         "    \"paths\": {\n      \"@/*\": [\"./src/*\"]\n    }\n  },\n}\n"),
              0);

    cbm_path_alias_collection_t *coll = cbm_load_path_aliases(root);
    ASSERT_NOT_NULL(coll);
    ASSERT_EQ(coll->count, 2);

    /* sub-package file picks up its own tsconfig. */
    const cbm_path_alias_map_t *m =
        cbm_path_alias_find_for_file(coll, "apps/manager/src/feature/x.ts");
    ASSERT_NOT_NULL(m);
    char *r = cbm_path_alias_resolve(m, "@/lib/auth");
    ASSERT_NOT_NULL(r);
    /* Target paths in the sub-tsconfig are dir_prefix-relative. */
    ASSERT_STR_EQ(r, "apps/manager/src/lib/auth");
    free(r);

    /* Root file falls back to the root tsconfig's aliases. */
    const cbm_path_alias_map_t *m2 = cbm_path_alias_find_for_file(coll, "scripts/build.ts");
    ASSERT_NOT_NULL(m2);
    char *r2 = cbm_path_alias_resolve(m2, "@root/utils");
    ASSERT_NOT_NULL(r2);
    ASSERT_STR_EQ(r2, "shared/utils");
    free(r2);

    cbm_path_alias_collection_free(coll);

    /* Cleanup tmp tree. */
    snprintf(path, sizeof(path), "%s/apps/manager/tsconfig.json", root);
    unlink(path);
    snprintf(path, sizeof(path), "%s/tsconfig.json", root);
    unlink(path);
    snprintf(path, sizeof(path), "%s/apps/manager", root);
    rmdir(path);
    snprintf(path, sizeof(path), "%s/apps", root);
    rmdir(path);
    rmdir(root);
    PASS();
}

static bool alias_same_text(const char *a, const char *b) {
    return a == b || (a && b && strcmp(a, b) == 0);
}

/* `baseUrl` and `paths` can come from a file that the configuration extends. Each counts
 * from the folder of the file that it stands in, but `paths` from the `baseUrl` if there is
 * one. The nearest file with an option counts. Only the nearest configuration counts. */
TEST(path_alias_extends) {
#define BASE(base) "{\"compilerOptions\":{\"baseUrl\":\"" base "\"}}"
#define PATHS(target) "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"" target "/*\"]}}}"
    static const char *const files[][2] = {
        {"base.json", BASE("src")},
        {"conf/both.json",
         "{\"compilerOptions\":{\"baseUrl\":\"..\",\"paths\":{\"@/*\":[\"up/*\"]}}}"},
        {"conf/second.json", "{// two levels\n\"extends\":\"./both.json\",}"},
        {"conf/paths.json", PATHS("other")},
        {"plain/tsconfig.json", "{\"extends\":\"../base.json\"}"},
        {"short/tsconfig.json", "{\"extends\":\"../base\",\"compilerOptions\":{\"strict\":true}}"},
        {"js/jsconfig.json", "{\"extends\":\"../base.json\"}"},
        {"deep/tsconfig.json", "{\"extends\":\"../conf/second.json\"}"},
        {"own/tsconfig.json",
         "{\"extends\":\"../conf/both.json\",\"compilerOptions\":{\"baseUrl\":\"lib\"}}"},
        {"ownpaths/tsconfig.json", "{\"extends\":\"../conf/both.json\",\"compilerOptions\":"
                                   "{\"paths\":{\"#/*\":[\"in/*\"]}}}"},
        {"list/tsconfig.json", "{\"extends\":[\"../conf/both.json\",\"../base.json\"]}"},
        {"list2/tsconfig.json", "{\"extends\":[\"../conf/both.json\",\"../conf/paths.json\"]}"},
        {"only/tsconfig.json", "{\"extends\":\"../conf/paths.json\"}"},
        {"near/tsconfig.json", "{\"extends\":\"./near.json\"}"},
        {"near/near.json",
         "{\"compilerOptions\":{\"baseUrl\":\"src\",\"paths\":{\"@/*\":[\"./*\"]}}}"},
        {"self/tsconfig.json", "{\"extends\":\"../conf/self.json\"}"},
        {"conf/self.json", "{\"compilerOptions\":{\"baseUrl\":\"${configDir}/src\","
                           "\"paths\":{\"@/*\":[\"${configDir}/ui/*\"]}}}"},
        {"empty/tsconfig.json",
         "{\"extends\":\"../conf/both.json\",\"compilerOptions\":{\"paths\":{}}}"},
        {"knot/tsconfig.json", "{\"extends\":\"./a.json\"}"},
        {"knot/a.json",
         "{\"extends\":\"./tsconfig.json\",\"compilerOptions\":{\"baseUrl\":\"src\"}}"},
        {"list3/tsconfig.json",
         "{\"extends\":[\"../base.json\",\"./gone.json\",\"some/package\"]}"},
        /* `paths` beside a `baseUrl`, of its own or of the other file. */
        {"beside/tsconfig.json",
         "{\"compilerOptions\":{\"baseUrl\":\"src\",\"paths\":{\"@/*\":[\"./*\"]}}}"},
        {"ownup/tsconfig.json", "{\"extends\":\"../conf/both.json\",\"compilerOptions\":"
                                "{\"paths\":{\"@/*\":[\"in/*\"]}}}"},
        /* A package of the project, by its name and not by its folder. */
        {"kits/ts/package.json", "{\"name\":\"@acme/tsconfig\"}"},
        {"kits/ts/tsconfig.json", PATHS("whole")},
        {"kits/ts/base.json", BASE("src")},
        {"kits/plain/package.json", "{\"name\":\"tsplain\"}"},
        {"kits/plain/conf/web.json", "{\"extends\":\"@acme/tsconfig/base.json\"}"},
        {"kits/one/package.json", "{\"name\":\"twice\"}"},
        {"kits/one/base.json", BASE("src")},
        {"kits/two/package.json", "{\"name\":\"twice\"}"},
        {"kits/two/base.json", BASE("src")},
        {"pkgfile/tsconfig.json", "{\"extends\":\"@acme/tsconfig/base.json\"}"},
        {"pkgshort/tsconfig.json", "{\"extends\":\"@acme/tsconfig/base\"}"},
        {"pkgwhole/tsconfig.json", "{\"extends\":\"@acme/tsconfig\"}"},
        {"pkgdeep/tsconfig.json", "{\"extends\":\"tsplain/conf/web\"}"},
        {"pkgtwice/tsconfig.json", "{\"extends\":\"twice/base.json\"}"},
        {"pkgup/tsconfig.json", "{\"extends\":\"tsplain/../../../../OUTSIDE.json\"}"},
        {"pkggone/tsconfig.json", "{\"extends\":\"@acme/tsconfig/gone.json\"}"},
        {"pkgfolder/tsconfig.json", "{\"extends\":\"kits/ts/base.json\"}"},
        /* A nearer configuration without both ends the reach of the one above, unless Mori
         * does not read all of its settings. */
        {"above/tsconfig.json", BASE("src")},
        {"above/strict/tsconfig.json", "{\"compilerOptions\":{\"strict\":true}}"},
        {"above/js/jsconfig.json", "{}"},
        {"above/through/tsconfig.json", "{\"extends\":\"../../conf/strict.json\"}"},
        {"conf/strict.json", "{\"compilerOptions\":{\"strict\":true}}"},
        {"above/again/tsconfig.json", "{\"extends\":\"../tsconfig.json\"}"},
        {"above/refs/tsconfig.json", "{\"files\":[],\"references\":[{\"path\":\"./a.json\"}]}"},
        {"above/package/tsconfig.json", "{\"extends\":\"@tsconfig/node20/tsconfig.json\"}"},
        {"above/gone/tsconfig.json", "{\"extends\":[\"../../conf/strict.json\",\"./gone.json\"]}"},
        {"above/broken/tsconfig.json", "{\"compilerOptions\":"},
        /* None of these gives anything. `away.json` is a link out of the project. */
        {"link/tsconfig.json", "{\"extends\":\"./away.json\"}"},
        {"cycle/tsconfig.json", "{\"extends\":\"./a.json\"}"},
        {"cycle/a.json", "{\"extends\":\"./tsconfig.json\"}"},
        {"gone/tsconfig.json", "{\"extends\":\"./gone.json\"}"},
        {"package/tsconfig.json", "{\"extends\":\"@tsconfig/node20/tsconfig.json\"}"},
        {"outside/tsconfig.json", "{\"extends\":\"../../OUTSIDE.json\"}"},
        {"broken/tsconfig.json", "{\"extends\":\"./bad.json\"}"},
        {"broken/bad.json", "{\"compilerOptions\":"},
    };
#undef BASE
#undef PATHS
    static const struct {
        const char *folder;
        const char *base;  /* "" is the project folder, NULL none */
        const char *alias; /* where `@/x` leads */
    } want[] = {
        {"plain", "src", NULL},
        {"short", "src", NULL},
        {"js", "src", NULL},
        {"deep", "", "up/x"},
        {"own", "own/lib", "own/lib/up/x"},
        {"ownpaths", "", NULL},
        {"list", "src", "src/up/x"},
        {"list2", "", "other/x"},
        {"only", NULL, "conf/other/x"},
        {"near", "near/src", "near/src/x"},
        {"self", "self/src", "self/ui/x"},
        {"empty", "", NULL},
        {"knot", "knot/src", NULL},
        {"list3", "src", NULL},
        {"beside", "beside/src", "beside/src/x"},
        {"ownup", "", "in/x"},
        {"pkgfile", "kits/ts/src", NULL},
        {"pkgshort", "kits/ts/src", NULL},
        {"pkgwhole", NULL, "kits/ts/whole/x"},
        {"pkgdeep", "kits/ts/src", NULL},
        {"pkgtwice", NULL, NULL},
        {"pkgup", NULL, NULL},
        {"pkggone", NULL, NULL},
        {"pkgfolder", NULL, NULL},
        {"above", "above/src", NULL},
        {"above/plain", "above/src", NULL},
        {"above/strict", NULL, NULL},
        {"above/strict/deep", NULL, NULL},
        {"above/js", NULL, NULL},
        {"above/through", NULL, NULL},
        {"above/again", "above/src", NULL},
        {"above/refs", "above/src", NULL},
        {"above/package", "above/src", NULL},
        {"above/gone", "above/src", NULL},
        {"above/broken", "above/src", NULL},
        {"link", NULL, NULL},
        {"cycle", NULL, NULL},
        {"gone", NULL, NULL},
        {"package", NULL, NULL},
        {"outside", NULL, NULL},
        {"broken", NULL, NULL},
    };
    char top[256], root[300], path[512], text[256];
    snprintf(top, sizeof(top), "/tmp/cbm_palias_extends_XXXXXX");
    ASSERT_NOT_NULL(cbm_mkdtemp(top));
    snprintf(root, sizeof(root), "%s/project", top);
    snprintf(path, sizeof(path), "%s/OUTSIDE.json", top);
    ASSERT_EQ(th_write_file(path, files[0][1]), 0);
    for (size_t i = 0; i < sizeof(files) / sizeof(files[0]); i++) {
        snprintf(path, sizeof(path), "%s/%s", root, files[i][0]);
        ASSERT_EQ(th_write_file(path, files[i][1]), 0);
    }
#ifndef _WIN32
    char away[512];
    snprintf(path, sizeof(path), "%s/OUTSIDE.json", top);
    snprintf(away, sizeof(away), "%s/link/away.json", root);
    ASSERT_EQ(symlink(path, away), 0);
#endif
    cbm_path_alias_collection_t *all = cbm_load_path_aliases(root);
    ASSERT_NOT_NULL(all);
    ASSERT_NOT_NULL(all->extended);
    int wrong = 0;
    for (size_t i = 0; i < sizeof(want) / sizeof(want[0]); i++) {
        snprintf(text, sizeof(text), "%s/a.ts", want[i].folder);
        const cbm_path_alias_map_t *map = cbm_path_alias_find_for_file(all, text);
        const char *base = !map ? NULL : map->base_is_root ? "" : map->base_url;
        char *alias = map ? cbm_path_alias_resolve(map, "@/x") : NULL;
        if (!alias_same_text(base, want[i].base) || !alias_same_text(alias, want[i].alias)) {
            printf("    %s: base %s, alias %s\n", want[i].folder, base ? base : "none",
                   alias ? alias : "none");
            wrong++;
        }
        free(alias);
    }
    cbm_path_alias_collection_free(all);
    th_rmtree(top);
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* ── Monorepo alias climbing out of its tsconfig's directory (#730) ── */

TEST(path_alias_loader_monorepo_dotdot_climb) {
    char tmpl[256];
    snprintf(tmpl, sizeof(tmpl), "/tmp/cbm_palias_climb_XXXXXX");
    char *root = cbm_mkdtemp(tmpl);
    ASSERT_NOT_NULL(root);

    char sub[512];
    snprintf(sub, sizeof(sub), "%s/apps", root);
    cbm_mkdir(sub);
    snprintf(sub, sizeof(sub), "%s/apps/web", root);
    cbm_mkdir(sub);

    char path[512];
    snprintf(path, sizeof(path), "%s/apps/web/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@shared/*\": [\"../../packages/shared/src/*\"]\n"
                         "    }\n  }\n}\n"),
              0);

    cbm_path_alias_collection_t *coll = cbm_load_path_aliases(root);
    ASSERT_NOT_NULL(coll);

    const cbm_path_alias_map_t *m =
        cbm_path_alias_find_for_file(coll, "apps/web/src/feature/x.ts");
    ASSERT_NOT_NULL(m);
    char *r = cbm_path_alias_resolve(m, "@shared/utils");
    ASSERT_NOT_NULL(r);
    /* "../.." from apps/web climbs to repo root, then descends into
     * packages/shared/src — not the literal (unmatchable) "apps/web/../../..." */
    ASSERT_STR_EQ(r, "packages/shared/src/utils");
    free(r);

    cbm_path_alias_collection_free(coll);

    snprintf(path, sizeof(path), "%s/apps/web/tsconfig.json", root);
    unlink(path);
    snprintf(path, sizeof(path), "%s/apps/web", root);
    rmdir(path);
    snprintf(path, sizeof(path), "%s/apps", root);
    rmdir(path);
    rmdir(root);
    PASS();
}

/* ── Loader honors discovery exclusions (#792) ─────────────────── */

/* find_alias_files must not descend into discovery-excluded subtrees.
 * Control run first (no exclusions → both configs collected) so the
 * exclusion assertion below cannot pass vacuously. */
TEST(path_alias_loader_honors_discovery_exclusions) {
    char tmpl[256];
    snprintf(tmpl, sizeof(tmpl), "/tmp/cbm_palias_excl_XXXXXX");
    char *root = cbm_mkdtemp(tmpl);
    ASSERT_NOT_NULL(root);

    char sub[512];
    snprintf(sub, sizeof(sub), "%s/big_generated", root);
    cbm_mkdir(sub);

    char path[512];
    snprintf(path, sizeof(path), "%s/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@root/*\": [\"shared/*\"]\n    }\n  }\n}\n"),
              0);
    snprintf(path, sizeof(path), "%s/big_generated/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@gen/*\": [\"./src/*\"]\n    }\n  }\n}\n"),
              0);

    /* Control: the unexcluded loader collects BOTH configs. */
    cbm_path_alias_collection_t *coll = cbm_load_path_aliases(root);
    ASSERT_NOT_NULL(coll);
    ASSERT_EQ(coll->count, 2);
    cbm_path_alias_collection_free(coll);

    /* Excluding big_generated drops its config; the root one survives. */
    char *excluded[] = {(char *)"big_generated"};
    coll = cbm_load_path_aliases_excluded(root, excluded, 1);
    ASSERT_NOT_NULL(coll);
    ASSERT_EQ(coll->count, 1);
    const cbm_path_alias_map_t *m = cbm_path_alias_find_for_file(coll, "src/x.ts");
    ASSERT_NOT_NULL(m);
    char *r = cbm_path_alias_resolve(m, "@root/utils");
    ASSERT_NOT_NULL(r);
    ASSERT_STR_EQ(r, "shared/utils");
    free(r);
    cbm_path_alias_collection_free(coll);

    snprintf(path, sizeof(path), "%s/big_generated/tsconfig.json", root);
    unlink(path);
    snprintf(path, sizeof(path), "%s/tsconfig.json", root);
    unlink(path);
    snprintf(path, sizeof(path), "%s/big_generated", root);
    rmdir(path);
    rmdir(root);
    PASS();
}

/* ── Loader returns NULL when no configs found ─────────────────── */

TEST(path_alias_loader_no_configs) {
    char tmpl[256];
    snprintf(tmpl, sizeof(tmpl), "/tmp/cbm_palias_empty_XXXXXX");
    char *root = cbm_mkdtemp(tmpl);
    ASSERT_NOT_NULL(root);

    cbm_path_alias_collection_t *coll = cbm_load_path_aliases(root);
    ASSERT_NULL(coll);

    rmdir(root);
    PASS();
}

/* ── Loader does not follow a linked directory ─────────────────── */

/* The walk must not leave the repository through a link, as discovery does
 * not. A config in a real subdirectory is collected; one reachable only
 * through a link to a directory outside the tree is not. */
TEST(path_alias_loader_skips_linked_directory) {
#ifdef _WIN32
    /* symlink() does not exist on Windows, and creating a symbolic link there
     * needs a privilege an ordinary account (and the CI runner) does not hold.
     * The Windows shape of this case is a directory junction (cmd.exe mklink
     * /J), which this file has no cmd.exe fixture for; the junction case is
     * not covered here. */
    SKIP_PLATFORM("Windows: symlink() unavailable; links need a privilege");
#else
    char tmpl[256];
    snprintf(tmpl, sizeof(tmpl), "/tmp/cbm_palias_link_XXXXXX");
    char *root = cbm_mkdtemp(tmpl);
    ASSERT_NOT_NULL(root);
    char outside_tmpl[256];
    snprintf(outside_tmpl, sizeof(outside_tmpl), "/tmp/cbm_palias_outside_XXXXXX");
    char *outside = cbm_mkdtemp(outside_tmpl);
    ASSERT_NOT_NULL(outside);

    char sub[512];
    snprintf(sub, sizeof(sub), "%s/pkg", root);
    cbm_mkdir(sub);

    char path[512];
    snprintf(path, sizeof(path), "%s/pkg/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@pkg/*\": [\"./src/*\"]\n    }\n  }\n}\n"),
              0);
    snprintf(path, sizeof(path), "%s/tsconfig.json", outside);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@out/*\": [\"./src/*\"]\n    }\n  }\n}\n"),
              0);

    char link[512];
    snprintf(link, sizeof(link), "%s/linked", root);
    ASSERT_EQ(symlink(outside, link), 0);

    cbm_path_alias_collection_t *coll = cbm_load_path_aliases(root);
    ASSERT_NOT_NULL(coll);
    /* Only the real subdirectory contributes a scope. */
    ASSERT_EQ(coll->count, 1);
    ASSERT_STR_EQ(coll->scopes[0].dir_prefix, "pkg");
    ASSERT_NULL(cbm_path_alias_find_for_file(coll, "linked/src/x.ts"));
    cbm_path_alias_collection_free(coll);

    unlink(link);
    snprintf(path, sizeof(path), "%s/pkg/tsconfig.json", root);
    unlink(path);
    snprintf(path, sizeof(path), "%s/pkg", root);
    rmdir(path);
    rmdir(root);
    snprintf(path, sizeof(path), "%s/tsconfig.json", outside);
    unlink(path);
    rmdir(outside);
    PASS();
#endif
}

#ifdef _WIN32
/* ── Loader does not follow a directory junction (Windows) ─────── */

/* The Windows shape of the linked-directory case. A junction needs no
 * privilege (a symbolic link does), and the directory listing reports it
 * with the directory attribute, so is_dir alone would descend through it.
 * Compiled out elsewhere: cmd.exe and junctions exist only on Windows, so
 * this case runs on the Windows leg and nowhere else. */
TEST(path_alias_loader_skips_junction) {
    char root_tmpl[512];
    char outside_tmpl[512];
    snprintf(root_tmpl, sizeof(root_tmpl), "%s/cbm_palias_junction_XXXXXX", cbm_tmpdir());
    snprintf(outside_tmpl, sizeof(outside_tmpl), "%s/cbm_palias_outside_XXXXXX", cbm_tmpdir());
    char *root = cbm_mkdtemp(root_tmpl);
    ASSERT_NOT_NULL(root);
    char *outside = cbm_mkdtemp(outside_tmpl);
    ASSERT_NOT_NULL(outside);

    char sub[600];
    snprintf(sub, sizeof(sub), "%s/pkg", root);
    cbm_mkdir(sub);

    char path[700];
    snprintf(path, sizeof(path), "%s/pkg/tsconfig.json", root);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@pkg/*\": [\"./src/*\"]\n    }\n  }\n}\n"),
              0);
    snprintf(path, sizeof(path), "%s/tsconfig.json", outside);
    ASSERT_EQ(write_file(path,
                         "{\n  \"compilerOptions\": {\n    \"paths\": {\n"
                         "      \"@out/*\": [\"./src/*\"]\n    }\n  }\n}\n"),
              0);

    /* cbm_tmpdir() can expose the MSYS spelling C:/msys64/...; cmd's mklink
     * builtin treats the slash before "msys64" as another option delimiter.
     * Native backslashes are required only at this cmd.exe fixture boundary. */
    char junction[600];
    snprintf(junction, sizeof(junction), "%s/linked", root);
    char junction_native[sizeof(junction)];
    char outside_native[sizeof(outside_tmpl)];
    snprintf(junction_native, sizeof(junction_native), "%s", junction);
    snprintf(outside_native, sizeof(outside_native), "%s", outside);
    for (char *cursor = junction_native; *cursor; cursor++) {
        if (*cursor == '/') {
            *cursor = '\\';
        }
    }
    for (char *cursor = outside_native; *cursor; cursor++) {
        if (*cursor == '/') {
            *cursor = '\\';
        }
    }
    const char *junction_argv[] = {"cmd.exe",       "/d",           "/c", "mklink", "/J",
                                   junction_native, outside_native, NULL};
    ASSERT_EQ(cbm_exec_no_shell(junction_argv), 0);

    cbm_path_alias_collection_t *coll = cbm_load_path_aliases(root);
    ASSERT_NOT_NULL(coll);
    /* Only the real subdirectory contributes a scope. */
    ASSERT_EQ(coll->count, 1);
    ASSERT_STR_EQ(coll->scopes[0].dir_prefix, "pkg");
    ASSERT_NULL(cbm_path_alias_find_for_file(coll, "linked/src/x.ts"));
    cbm_path_alias_collection_free(coll);

    /* Removing the junction removes the link, not its target. */
    cbm_rmdir(junction);
    snprintf(path, sizeof(path), "%s/pkg/tsconfig.json", root);
    cbm_unlink(path);
    cbm_rmdir(sub);
    cbm_rmdir(root);
    snprintf(path, sizeof(path), "%s/tsconfig.json", outside);
    cbm_unlink(path);
    cbm_rmdir(outside);
    PASS();
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* ── Rust against the C code that it replaces ──────────────────── */

static bool alias_same(const cbm_path_alias_collection_t *c, const cbm_path_alias_collection_t *r) {
    if (!c || !r)
        return c == r;
    bool same = c->count == r->count;
    for (int i = 0; same && i < c->count; i++) {
        const cbm_path_alias_scope_t *cs = &c->scopes[i], *rs = &r->scopes[i];
        same = alias_same_text(cs->dir_prefix, rs->dir_prefix) &&
               alias_same_text(cs->source_rel_path, rs->source_rel_path) &&
               alias_same_text(cs->map->base_url, rs->map->base_url) &&
               cs->map->count == rs->map->count;
        for (int j = 0; same && j < cs->map->count; j++) {
            const cbm_path_alias_t *ca = &cs->map->entries[j], *ra = &rs->map->entries[j];
            same = alias_same_text(ca->alias_prefix, ra->alias_prefix) &&
                   alias_same_text(ca->alias_suffix, ra->alias_suffix) &&
                   alias_same_text(ca->target_prefix, ra->target_prefix) &&
                   alias_same_text(ca->target_suffix, ra->target_suffix) &&
                   ca->has_wildcard == ra->has_wildcard;
        }
    }
    return same;
}

/* Loads with both, and resolves imports from the root and from web/a.ts.
 * Returns the number of scopes, or -1 if they differ. */
static int alias_compare(const char *root, char **excluded, int excluded_count, int *resolved) {
    static const char *const imports[] = {
        "@/a",    "@/a.ts", "@/a/ui",   "@/",     "@",        "a/b",     "a/b.jsx", "react",
        "./a",    "../a",   "@scope/a", "config", "config/x", "x-mid-y", "x--y",    "x-y",
        "shared", "",       "/a",       "@/.ts",  ".ts",      "a/.ts",   "lib/",    "@/a/b/c.tsx",
    };
    cbm_path_alias_collection_t *c =
        cbm_load_path_aliases_excluded_c(root, excluded, excluded_count);
    cbm_path_alias_collection_t *r = cbm_load_path_aliases_excluded(root, excluded, excluded_count);
    bool same = alias_same(c, r);
    int scopes = c ? c->count : 0;
    static const char *const files[] = {"a.ts", "web/a.ts", "web", "webs/a.ts"};
    for (size_t f = 0; same && f < sizeof(files) / sizeof(files[0]); f++) {
        const cbm_path_alias_map_t *cm = cbm_path_alias_find_for_file_c(c, files[f]);
        const cbm_path_alias_map_t *rm = cbm_path_alias_find_for_file(r, files[f]);
        same = !cm == !rm &&
               alias_same_text(cbm_path_alias_base_url_c(cm), cbm_path_alias_base_url(rm));
        for (size_t i = 0; same && i < sizeof(imports) / sizeof(imports[0]); i++) {
            char *cp = cbm_path_alias_resolve_c(cm, imports[i]);
            char *rp = cbm_path_alias_resolve(rm, imports[i]);
            char small[2][8] = {"", ""};
            bool cs = cbm_path_alias_resolve_into_c(cm, imports[i], small[0], sizeof(small[0]));
            bool rs = cbm_path_alias_resolve_into(rm, imports[i], small[1], sizeof(small[1]));
            same = alias_same_text(cp, rp) && cs == rs && (!cs || strcmp(small[0], small[1]) == 0);
            if (!same)
                printf("    %s from %s: %s, %s\n", imports[i], files[f], cp ? cp : "-",
                       rp ? rp : "-");
            *resolved += cp != NULL;
            free(cp);
            free(rp);
        }
    }
    cbm_path_alias_collection_free_c(c);
    cbm_path_alias_collection_free(r);
    return same ? scopes : -1;
}

#define ALIAS_OPTIONS(text) "{\"compilerOptions\":{" text "}}"

static const char *const alias_configs[] = {
    ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"src/*\"]}"),
    ALIAS_OPTIONS("\"baseUrl\":\"src\""),
    ALIAS_OPTIONS("\"baseUrl\":\".\""),
    ALIAS_OPTIONS("\"baseUrl\":\"./\",\"paths\":{\"@/*\":[\"*\"]}"),
    ALIAS_OPTIONS("\"baseUrl\":\"\",\"paths\":{}"),
    ALIAS_OPTIONS("\"baseUrl\":\"../lib\""),
    ALIAS_OPTIONS("\"paths\":{\"config\":[\"./src/config.ts\"]}"),
    ALIAS_OPTIONS("\"baseUrl\":7,\"paths\":{\"@/*\":[\"src/*\"]}"),
    /* Several targets, none, and values that are no text. */
    ALIAS_OPTIONS(
        "\"paths\":{\"@/*\":[\"one/*\",\"two/*\"],\"config\":[],\"a/*\":[3],\"b\":\"c\"}"),
    ALIAS_OPTIONS(
        "\"paths\":{\"x-*-y\":[\"mid/*/end.ts\"],\"@/*/ui\":[\"ui/*\"],\"@/*\":[\"s/*\"]}"),
    ALIAS_OPTIONS("\"paths\":{\"*\":[\"any/*\"],\"a/*\":[\"*\"],\"@/**\":[\"two/**\"]}"),
    /* Equal lengths, and the same name twice. */
    ALIAS_OPTIONS(
        "\"paths\":{\"@/*b\":[\"1/*\"],\"@/*\":[\"2/*\"],\"@/*c\":[\"3/*\"],\"@/*\":[\"4/*\"]}"),
    ALIAS_OPTIONS("\"paths\":[\"@/*\"]"),
    ALIAS_OPTIONS("\"paths\":null"),
    "{\"compilerOptions\":{\"baseUrl\":\"one\"},\"compilerOptions\":{\"baseUrl\":\"two\"}}",
    "{\n  // a comment\n  \"compilerOptions\": { /* one */ \"paths\": {\"@/*\": [\"src/*\",],},\n  "
    "},\n}\n",
    "\xef\xbb\xbf" ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"src/*\"]}"),
    ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"src/*\"]"),
    ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"src/\xff*\"]}"),
    ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"a\\u0000b/*\"]}"),
    "",
    /* Here Rust differs from C, see path_alias_extends: a configuration without both options,
     * `paths` beside a `baseUrl` in another folder, and a file that is there. */
    "{\"extends\":\"./gone.json\"}",
    "{\"extends\":\"./tsconfig.json\",\"compilerOptions\":{\"baseUrl\":\"src\"}}",
    "{\"extends\":\"@tsconfig/node20/tsconfig.json\",\"compilerOptions\":{\"paths\":{\"@/*\":[\"p/"
    "*\"]}}}",
    "{\"extends\":[\"./base.json\",\"./more.json\"],\"compilerOptions\":{\"paths\":{\"@/*\":[\"q/"
    "*\"]}}}",
    "{\"files\":[],\"references\":[{\"path\":\"./web\"},{\"path\":\"./lib\"}]}",
};

/* Each configuration in the root beside each in a folder, in both names. */
TEST(path_alias_matches_c_for_configurations) {
    enum { CONFIGS = sizeof(alias_configs) / sizeof(alias_configs[0]) };
    char root[256];
    snprintf(root, sizeof(root), "/tmp/cbm_palias_same_XXXXXX");
    ASSERT_NOT_NULL(cbm_mkdtemp(root));
    char web[300], top[320], ts[320], js[320], base[320];
    snprintf(web, sizeof(web), "%s/web", root);
    ASSERT_EQ(cbm_mkdir(web), 0);
    snprintf(top, sizeof(top), "%s/tsconfig.json", root);
    snprintf(ts, sizeof(ts), "%s/tsconfig.json", web);
    snprintf(js, sizeof(js), "%s/jsconfig.json", web);
    snprintf(base, sizeof(base), "%s/base.json", web);
    ASSERT_EQ(write_file(base, ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"base/*\"]}")), 0);
    int found[3] = {0}, resolved = 0;
    for (int i = 0; i < CONFIGS; i++) {
        for (int j = 0; j < CONFIGS; j++) {
            ASSERT_EQ(write_file(top, alias_configs[i]), 0);
            /* Only tsconfig, then both, then only jsconfig. */
            for (int names = 0; names < 3; names++) {
                cbm_unlink(ts);
                cbm_unlink(js);
                if (names < 2)
                    ASSERT_EQ(write_file(ts, alias_configs[j]), 0);
                if (names > 0)
                    ASSERT_EQ(write_file(js, alias_configs[(j + 1) % CONFIGS]), 0);
                int scopes = alias_compare(root, NULL, 0, &resolved);
                if (scopes < 0)
                    printf("    differ: root %d, web %d, names %d\n", i, j, names);
                ASSERT_GTE(scopes, 0);
                found[scopes]++;
            }
        }
    }
    printf("    scopes 0: %d, 1: %d, 2: %d, resolved %d\n", found[0], found[1], found[2], resolved);
    ASSERT_GT(found[0], 50);
    ASSERT_GT(found[1], 50);
    ASSERT_GT(found[2], 50);
    ASSERT_GT(resolved, 1000);
    th_rmtree(root);
    PASS();
}

/* The configuration changes, goes, comes back, is a folder, a link, or closed. */
TEST(path_alias_matches_c_after_changes) {
    char root[256];
    snprintf(root, sizeof(root), "/tmp/cbm_palias_moves_XXXXXX");
    ASSERT_NOT_NULL(cbm_mkdtemp(root));
    char web[300], ts[320], js[320], other[320];
    snprintf(web, sizeof(web), "%s/web", root);
    ASSERT_EQ(cbm_mkdir(web), 0);
    snprintf(ts, sizeof(ts), "%s/tsconfig.json", web);
    snprintf(js, sizeof(js), "%s/jsconfig.json", web);
    snprintf(other, sizeof(other), "%s/other.json", root);
    const char *first = ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"src/*\"]}");
    const char *second = ALIAS_OPTIONS("\"baseUrl\":\"lib\"");
    int resolved = 0;
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 0);
    ASSERT_EQ(write_file(ts, first), 0);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    ASSERT_EQ(write_file(ts, second), 0);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    ASSERT_EQ(write_file(js, first), 0);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    char *excluded[] = {"", "web"};
    ASSERT_EQ(alias_compare(root, excluded, 1, &resolved), 1);
    ASSERT_EQ(alias_compare(root, excluded, 2, &resolved), 0);
#ifndef _WIN32
    /* A closed tsconfig.json does not hide jsconfig.json. */
    ASSERT_EQ(chmod(ts, 0), 0);
    int closed = alias_compare(root, NULL, 0, &resolved);
    ASSERT_EQ(chmod(ts, 0600), 0);
    ASSERT_EQ(closed, 1);
    ASSERT_EQ(chmod(web, 0), 0);
    closed = alias_compare(root, NULL, 0, &resolved);
    ASSERT_EQ(chmod(web, 0700), 0);
    ASSERT_GTE(closed, 0);
#endif
    cbm_unlink(ts);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    /* A folder with the name of a configuration. */
    ASSERT_EQ(cbm_mkdir(ts), 0);
    ASSERT_GTE(alias_compare(root, NULL, 0, &resolved), 0);
    ASSERT_EQ(cbm_rmdir(ts), 0);
#ifndef _WIN32
    ASSERT_EQ(write_file(other, second), 0);
    ASSERT_EQ(symlink("../other.json", ts), 0);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    cbm_unlink(other);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    cbm_unlink(ts);
#endif
    cbm_unlink(js);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 0);
    ASSERT_EQ(write_file(ts, first), 0);
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 1);
    ASSERT_GT(resolved, 20);
    th_rmtree(root);
    PASS();
}

/* Folders left out by name, many and large configurations, and long paths. */
TEST(path_alias_matches_c_at_the_limits) {
    char root[256];
    snprintf(root, sizeof(root), "/tmp/cbm_palias_limits_XXXXXX");
    ASSERT_NOT_NULL(cbm_mkdtemp(root));
    static const char *const folders[] = {"node_modules", "dist", "build", "coverage", "target",
                                          ".next",        ".x",   "Build", "builds",   "web"};
    const char *config = ALIAS_OPTIONS("\"paths\":{\"@/*\":[\"src/*\"]}");
    char path[4096];
    for (size_t i = 0; i < sizeof(folders) / sizeof(folders[0]); i++) {
        snprintf(path, sizeof(path), "%s/%s", root, folders[i]);
        ASSERT_EQ(cbm_mkdir(path), 0);
        snprintf(path, sizeof(path), "%s/%s/tsconfig.json", root, folders[i]);
        ASSERT_EQ(write_file(path, config), 0);
    }
    int resolved = 0;
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 3);

    /* 255, 256 and 257 aliases, and a file of 64 KB and one byte more. */
    size_t capacity = 128 * 1024;
    char *text = malloc(capacity);
    ASSERT_NOT_NULL(text);
    snprintf(path, sizeof(path), "%s/tsconfig.json", root);
    for (int count = 255; count <= 257; count++) {
        size_t used = (size_t)snprintf(text, capacity, "{\"compilerOptions\":{\"paths\":{\"no\":1");
        for (int i = 1; i < count; i++)
            used += (size_t)snprintf(text + used, capacity - used, ",\"%.*s%d/*\":[\"t%d/*\"]",
                                     i % 7, "@@@@@@@", i, i);
        snprintf(text + used, capacity - used, "}}}");
        ASSERT_EQ(write_file(path, text), 0);
        ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 4);
    }
    for (int over = 0; over < 2; over++) {
        size_t size = 64 * 1024 + (size_t)over;
        memset(text, ' ', size);
        memcpy(text, config, strlen(config));
        text[size] = '\0';
        ASSERT_EQ(write_file(path, text), 0);
        ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 4 - over);
    }
    free(text);

    /* Down to 34 folders, and past the length at which C cuts a path. */
    for (int length = 1; length <= 21; length += 10) {
        int used = snprintf(path, sizeof(path), "%s", root);
        for (int depth = 0; depth < 34; depth++) {
            used += snprintf(path + used, sizeof(path) - (size_t)used, "/%.*s", length,
                             "abcdefghijklmnopqrstuvwxyz");
            ASSERT_EQ(cbm_mkdir(path), 0);
            snprintf(path + used, sizeof(path) - (size_t)used, "/tsconfig.json");
            ASSERT_EQ(write_file(path, config), 0);
            path[used] = '\0';
        }
        ASSERT_GT(alias_compare(root, NULL, 0, &resolved), 10);
    }
    th_rmtree(root);

    /* More configurations than one project can have. */
    snprintf(root, sizeof(root), "/tmp/cbm_palias_many_XXXXXX");
    ASSERT_NOT_NULL(cbm_mkdtemp(root));
    for (int i = 0; i < 260; i++) {
        snprintf(path, sizeof(path), "%s/p%d", root, i);
        ASSERT_EQ(cbm_mkdir(path), 0);
        snprintf(path, sizeof(path), "%s/p%d/jsconfig.json", root, i);
        ASSERT_EQ(write_file(path, config), 0);
    }
    ASSERT_EQ(alias_compare(root, NULL, 0, &resolved), 256);
    ASSERT_NULL(cbm_load_path_aliases(NULL));
    th_rmtree(root);
    PASS();
}
#endif

void suite_path_alias(void);
void suite_path_alias(void) {
    RUN_TEST(path_alias_at_wildcard);
    RUN_TEST(path_alias_at_nested);
    RUN_TEST(path_alias_specificity_longest_first);
    RUN_TEST(path_alias_exact_match);
    RUN_TEST(path_alias_strips_ext);
    RUN_TEST(path_alias_baseurl_fallback);
    RUN_TEST(path_alias_null_safety);
    RUN_TEST(path_alias_find_for_file_nearest_ancestor);
    RUN_TEST(path_alias_loader_monorepo);
    RUN_TEST(path_alias_loader_monorepo_dotdot_climb);
    RUN_TEST(path_alias_loader_honors_discovery_exclusions);
    RUN_TEST(path_alias_loader_no_configs);
    RUN_TEST(path_alias_loader_skips_linked_directory);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    RUN_TEST(path_alias_extends);
    RUN_TEST(path_alias_matches_c_for_configurations);
    RUN_TEST(path_alias_matches_c_after_changes);
    RUN_TEST(path_alias_matches_c_at_the_limits);
#endif
#ifdef _WIN32
    RUN_TEST(path_alias_loader_skips_junction);
#endif
}
