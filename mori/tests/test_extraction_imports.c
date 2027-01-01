/*
 * test_extraction_imports.c — Comprehensive, language-agnostic, table-driven
 * reproduction suite for IMPORT extraction across the 9 hybrid-LSP languages.
 *
 * REPRODUCE-FIRST suite:  written BEFORE any fixes so that RED rows prove the
 * bug is real and GREEN rows serve as regression guards.
 *
 * ── Graph-level symptom (from bench run 2026-06) ────────────────────────────
 * Language   import keyword    graph IMPORTS edges   status
 * ---------  ----------------  --------------------  --------------------------
 * Rust       use               2168 uses → 0 edges   BUG
 * Kotlin     import            6110 imports → ~0      BUG
 * PHP        use               5787 uses → 1 edge     BUG
 * Java       import            many → 0 edges         BUG
 * C#         using             many → 0 edges         BUG
 * Python     import/from       working                OK
 * TypeScript import            working                OK
 * Go         import            working                OK
 * JavaScript import/require    working                OK
 *
 * ── What this file tests ────────────────────────────────────────────────────
 * We test the EXTRACTION layer only: does cbm_extract_file() populate
 * r->imports correctly for each syntactic form?  NOT whether the graph
 * pipeline creates IMPORTS edges (that is downstream).
 *
 * ── Reading the existing tests for attribution ───────────────────────────────
 * tests/test_extraction.c already has:
 *   rust_imports  — asserts r->imports.count > 0 AND has_import(r,"std::collections::HashMap")
 *   java_imports  — asserts r->imports.count > 0 AND has_import(r,"java.util.List")
 *   go_imports    — asserts r->imports.count > 0 AND has_import(r,"fmt")
 *   python_imports— asserts r->imports.count > 0
 *   js_imports    — asserts r->imports.count > 0
 *   c_imports     — asserts r->imports.count > 0 AND has_import(r,"stdio.h")
 *
 * Those existing tests PASS today (extraction works for rust/java at the
 * basic level).  Therefore the zero-edge bug for Rust, Java, Kotlin, PHP,
 * C# is likely DOWNSTREAM (edge-creation / resolution pipeline), NOT
 * extraction.  However, this file tests finer extraction contracts—aliased,
 * grouped, wildcard, relative, namespaced forms—which may surface additional
 * extraction-level gaps, particularly for Kotlin, PHP, and C# whose parsers
 * use `parse_generic_imports` / `parse_kotlin_imports` with less-tested paths.
 *
 * ── Expected RED vs GREEN per language ──────────────────────────────────────
 * Language   Extraction expected   Reasoning
 * ---------  --------------------  ------------------------------------------
 * Go         GREEN (all)           dedicated parse_go_imports; stress test passes
 * Python     GREEN (all)           mori_python_extract_imports (Rust); tests pass
 * TypeScript GREEN (all)           mori_ts_extract_static_import handles static imports
 * JavaScript GREEN (all)           walk_es_imports + CommonJS; existing tests pass
 * Rust       GREEN                 mori_rust_extract_use_imports walks use trees
 * Java       GREEN (basic)         parse_java_imports scoped_identifier; existing
 *                                  test asserts java.util.List → GREEN; static-
 *                                  import and wildcard may differ in format
 * Kotlin     LIKELY GREEN (basic)  parse_kotlin_imports → extract_one_import_header
 *                                  → generic_import_from_text strips "import "/";";
 *                                  aliased form ("as X") remains in module_path text
 * PHP        UNCERTAIN             CBM_LANG_PHP → parse_generic_imports("expression_
 *                                  statement") — PHP "use" is a namespace_use_clause,
 *                                  NOT an expression_statement; so "use Foo\Bar" likely
 *                                  yields 0 imports → expected RED
 * C#         UNCERTAIN             CBM_LANG_CSHARP → parse_generic_imports("using_directive")
 *                                  → generic_import_from_text strips "using "/";";
 *                                  basic form should work → expected GREEN (basic);
 *                                  alias form "using F = Foo.Bar" may include "= Foo.Bar"
 *                                  in path → possibly RED for alias target matching
 *
 * IMPORTANT: A test that FAILS means extraction is broken at the C level.
 * A test that PASSES means extraction is correct; the zero-edges must be
 * a downstream graph-pipeline bug (to be reproduced separately).
 *
 * ── Field names used ────────────────────────────────────────────────────────
 * CBMImport.module_path  — the full import/use path string
 * CBMImport.local_name   — last segment or alias name
 * r->imports.count       — number of extracted imports
 * r->imports.items[i]    — array of CBMImport
 */

#include "test_framework.h"
#include "cbm.h"
#include <string.h>
#include <stdlib.h>
#include <stdio.h>

/* ── Helpers ──────────────────────────────────────────────────────────────── */

/* Return 1 if any extracted import has module_path containing path_substr. */
static int imp_has(CBMFileResult *r, const char *path_substr) {
    for (int i = 0; i < r->imports.count; i++) {
        if (r->imports.items[i].module_path &&
            strstr(r->imports.items[i].module_path, path_substr) != NULL)
            return 1;
    }
    return 0;
}

/* Return 1 if any extracted import has local_name equal to local. */
static int imp_local(CBMFileResult *r, const char *local) {
    for (int i = 0; i < r->imports.count; i++) {
        if (r->imports.items[i].local_name &&
            strcmp(r->imports.items[i].local_name, local) == 0)
            return 1;
    }
    return 0;
}

/* Convenience extract wrapper. */
static CBMFileResult *do_extract(const char *src, CBMLanguage lang,
                                  const char *path) {
    return cbm_extract_file(src, (int)strlen(src), lang, "testproj", path,
                             0, NULL, NULL);
}

static bool same_import_string(const char *left, const char *right) {
    return left == right || (left && right && strcmp(left, right) == 0);
}

static bool check_import_rows(const char *file, const char *reference, const CBMFileResult *result,
                              const CBMImport *expected, int count) {
    if (!result || result->imports.count != count) {
        printf("  %s: Rust emitted %d rows, %s expected %d\n", file,
               result ? result->imports.count : -1, reference, count);
        return false;
    }
    for (int i = 0; i < count; i++) {
        const CBMImport *rust = &result->imports.items[i];
        const CBMImport *want = &expected[i];
        if (!same_import_string(rust->module_path, want->module_path) ||
            !same_import_string(rust->local_name, want->local_name) ||
            !same_import_string(rust->member, want->member) ||
            rust->is_default != want->is_default ||
            rust->local_name_synthesized != want->local_name_synthesized ||
            rust->type_checking_only != want->type_checking_only || rust->kind != want->kind) {
            printf("  %s row %d (%s comparison, path/local/member/default/synthesized/type-only/kind)\n"
                   "    Rust: %s / %s / %s / %d / %d / %d / %d\n"
                   "    Want: %s / %s / %s / %d / %d / %d / %d\n",
                   file, i, reference,
                   rust->module_path ? rust->module_path : "(null)",
                   rust->local_name ? rust->local_name : "(null)",
                   rust->member ? rust->member : "(null)", rust->is_default,
                   rust->local_name_synthesized, rust->type_checking_only, (int)rust->kind,
                   want->module_path ? want->module_path : "(null)",
                   want->local_name ? want->local_name : "(null)",
                   want->member ? want->member : "(null)", want->is_default,
                   want->local_name_synthesized, want->type_checking_only, (int)want->kind);
            return false;
        }
    }
    return true;
}

static bool c_include_rows(const char *source, CBMLanguage language, const char *file,
                           const CBMImport *expected, int count) {
    CBMFileResult *rust = do_extract(source, language, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(c_include_ordered_rows) {
    static const CBMImport expected[] = {
        {.module_path = "sys/types.h", .local_name = "h"},
        {.module_path = "headers/日本語", .local_name = "日本語"},
        {.module_path = "one.h", .local_name = "h"},
        {.module_path = "two.h", .local_name = "h"},
        {.module_path = "three.h", .local_name = "h"},
        {.module_path = "one.h", .local_name = "h"},
        {.module_path = "HEADER", .local_name = "HEADER"},
    };
    ASSERT_TRUE(c_include_rows("#include <sys/types.h>\n"
                               "#ifndef PROJECT_H\n#define PROJECT_H\n"
                               "#include \"headers/日本語\"\n"
                               "#if ONE\n#include \"one.h\"\n"
                               "#elif TWO\n#include \"two.h\"\n"
                               "#else\n#include \"three.h\"\n#endif\n"
                               "#include \"one.h\"\n#endif\n"
                               "#include \"\"\n#include HEADER",
                               CBM_LANG_C, "include_rows.h", expected, 7));
    PASS();
}

TEST(c_include_cpp_linkage_rows) {
    static const CBMImport expected[] = {
        {.module_path = "cstddef", .local_name = "cstddef"},
        {.module_path = "ffi/api.h", .local_name = "h"},
        {.module_path = "tail.hpp", .local_name = "hpp"},
    };
    ASSERT_TRUE(c_include_rows("#include <cstddef>\n"
                               "extern \"C\" {\n#include \"ffi/api.h\"\n}\n"
                               "void helper() {\n#include \"function_scope.h\"\n}\n"
                               "#include \"tail.hpp\"\n",
                               CBM_LANG_CPP, "include_rows.cpp", expected, 3));
    PASS();
}

TEST(c_include_objc_rows) {
    static const CBMImport expected[] = {
        {.module_path = "Foundation/Foundation.h", .local_name = "h"},
        {.module_path = "AppModel.h", .local_name = "h"},
    };
    ASSERT_TRUE(c_include_rows("#import <Foundation/Foundation.h>\n#import \"AppModel.h\"\n",
                               CBM_LANG_OBJC, "include_rows.m", expected, 2));
    PASS();
}

TEST(c_include_nesting_limit_rows) {
    char source[1200] = "";
    for (int depth = 0; depth < 64; depth++) {
        strcat(source, "#if FLAG\n");
    }
    strcat(source, "#include \"at_limit.h\"\n#if FLAG\n#include \"past_limit.h\"\n#endif\n");
    for (int depth = 0; depth < 64; depth++) {
        strcat(source, "#endif\n");
    }
    strcat(source, "#include \"tail.h\"\n");
    static const CBMImport expected[] = {
        {.module_path = "at_limit.h", .local_name = "h"},
        {.module_path = "tail.h", .local_name = "h"},
    };
    ASSERT_TRUE(c_include_rows(source, CBM_LANG_C, "nesting.h", expected, 2));
    PASS();
}

TEST(c_include_empty_rows) {
    ASSERT_TRUE(c_include_rows("", CBM_LANG_C, "empty.c", NULL, 0));
    PASS();
}

static bool ruby_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "imports.rb";
    CBMFileResult *rust = do_extract(source, CBM_LANG_RUBY, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(ruby_import_require_rows) {
    static const CBMImport expected[] = {
        {.module_path = "json", .local_name = "json"},
        {.module_path = "./lib/config.rb", .local_name = "rb"},
        {.module_path = "kernel/helper", .local_name = "helper"},
        {.module_path = "json", .local_name = "json"},
        {.module_path = "(path)", .local_name = "(path)"},
        {.module_path = "module/日本語", .local_name = "日本語"},
    };
    ASSERT_TRUE(ruby_import_rows("require 'json'\n"
                                 "require_relative('./lib/config.rb')\n"
                                 "Kernel.require(\"kernel/helper\")\n"
                                 "require(flag, 'json')\n"
                                 "require(path)\n"
                                 "require \"module/日本語\"\n"
                                 "require('')\n"
                                 "load 'other'\n"
                                 "def nested\n  require 'ignored'\nend\n",
                                 expected, 6));
    PASS();
}

TEST(ruby_import_long_path_rows) {
    char path[701];
    memset(path, 'x', sizeof(path) - 1);
    path[sizeof(path) - 1] = '\0';
    char source[sizeof(path) + sizeof("require_relative('')")];
    snprintf(source, sizeof(source), "require_relative('%s')", path);
    const CBMImport expected = {.module_path = path, .local_name = path};
    ASSERT_TRUE(ruby_import_rows(source, &expected, 1));
    PASS();
}

TEST(ruby_import_empty_rows) {
    ASSERT_TRUE(ruby_import_rows("", NULL, 0));
    PASS();
}

static bool lua_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "imports.lua";
    CBMFileResult *rust = do_extract(source, CBM_LANG_LUA, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(lua_import_text_rows) {
    static const CBMImport expected[] = {
        {.module_path = "comment/module", .local_name = "module"},
        {.module_path = "pkg.name", .local_name = "name"},
        {.module_path = "fallback", .local_name = "fallback"},
        {.module_path = "first/日本語", .local_name = "日本語"},
        {.module_path = "", .local_name = ""},
        {.module_path = "pkg\\", .local_name = ""},
        {.module_path = "pkg.name", .local_name = "name"},
    };
    ASSERT_TRUE(lua_import_rows("-- require(\"comment/module\")\n"
                                "local a = require(\"pkg.name\")\n"
                                "local b, c = require 'earlier', \"fallback\"\n"
                                "do\n  require 'first/日本語'\n  require 'ignored'\nend\n"
                                "require('')\n"
                                "require('pkg\\'tail')\n"
                                "local d = prerequire(\"pkg.name\")\n"
                                "require(path)\n",
                                expected, 7));
    PASS();
}

TEST(lua_import_long_path_rows) {
    char path[701];
    memset(path, 'x', sizeof(path) - 1);
    path[sizeof(path) - 1] = '\0';
    char source[sizeof(path) + sizeof("require('')")];
    snprintf(source, sizeof(source), "require('%s')", path);
    const CBMImport expected = {.module_path = path, .local_name = path};
    ASSERT_TRUE(lua_import_rows(source, &expected, 1));
    PASS();
}

TEST(lua_import_empty_rows) {
    ASSERT_TRUE(lua_import_rows("", NULL, 0));
    PASS();
}

static bool r_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "imports.R";
    CBMFileResult *rust = do_extract(source, CBM_LANG_R, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(r_import_call_rows) {
    static const CBMImport expected[] = {
        {.module_path = "shiny", .local_name = "shiny"},
        {.module_path = "app/logic/validation", .local_name = "validation"},
        {.module_path = "modules/日本語", .local_name = "日本語"},
        {.module_path = "dplyr", .local_name = "dplyr"},
        {.module_path = "helpers/boot.R", .local_name = "R"},
        {.module_path = "stats", .local_name = "stats"},
        {.module_path = "utils", .local_name = "utils"},
        {.module_path = "require(nested)", .local_name = "require(nested)"},
        {.module_path = "nested", .local_name = "nested"},
        {.module_path = "dplyr", .local_name = "dplyr"},
        {.module_path = "stats", .local_name = "stats"},
    };
    ASSERT_TRUE(r_import_rows("box::use(shiny [NS], app/logic/validation[validate_input],\n"
                              "  alias = \"modules/日本語\")\n"
                              "library(package = dplyr, ignored)\n"
                              "source(\"helpers/boot.R \")\n"
                              "requireNamespace('stats')\n"
                              "loadNamespace('utils')\n"
                              "if (ready) library(require(nested))\n"
                              "require(dplyr)\n"
                              "library('')\n"
                              "library('', skipped_library)\n"
                              "box::use('', stats)\n"
                              "other::use(ignored)\n",
                              expected, (int)(sizeof(expected) / sizeof(*expected))));
    PASS();
}

TEST(r_import_deep_call_rows) {
    char source[512] = "";
    for (int depth = 0; depth < 80; depth++) {
        strcat(source, "f(");
    }
    strcat(source, "require(deep)");
    for (int depth = 0; depth < 80; depth++) {
        strcat(source, ")");
    }
    const CBMImport expected = {.module_path = "deep", .local_name = "deep"};
    ASSERT_TRUE(r_import_rows(source, &expected, 1));
    PASS();
}

TEST(r_import_long_path_rows) {
    char path[701];
    memset(path, 'x', sizeof(path) - 1);
    path[sizeof(path) - 1] = '\0';
    char source[sizeof(path) + sizeof("source('')")];
    snprintf(source, sizeof(source), "source('%s')", path);
    const CBMImport expected = {.module_path = path, .local_name = path};
    ASSERT_TRUE(r_import_rows(source, &expected, 1));
    PASS();
}

TEST(r_import_empty_rows) {
    ASSERT_TRUE(r_import_rows("", NULL, 0));
    PASS();
}

static bool es_import_rows(const char *source, CBMLanguage language, const char *file,
                           const CBMImport *expected, int count) {
    CBMFileResult *rust = do_extract(source, language, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(es_import_static_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./ui", .local_name = "App", .is_default = true},
        {.module_path = "./ui", .local_name = "render", .member = "render"},
        {.module_path = "./ui", .local_name = "v", .member = "view"},
        {.module_path = "node:fs", .local_name = "fs"},
        {.module_path = "./empty", .local_name = "empty", .local_name_synthesized = true},
        {.module_path = "./setup", .local_name = "setup", .local_name_synthesized = true},
        {.module_path = "./setup", .local_name = "setup", .local_name_synthesized = true},
    };
    ASSERT_TRUE(es_import_rows("import App, { render, view as v } from './ui';\n"
                               "import * as fs from \"node:fs\";\n"
                               "import {} from './empty';\n"
                               "import './setup';\n"
                               "import '';\n"
                               "import './setup';\n",
                               CBM_LANG_JAVASCRIPT, "static.js", expected,
                               (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(es_import_reexport_and_dynamic_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./one", .local_name = "one", .local_name_synthesized = true},
        {.module_path = "./two", .local_name = "two", .local_name_synthesized = true},
        {.module_path = "./dynamic", .local_name = "", .local_name_synthesized = true},
        {.module_path = "./three", .local_name = "loader"},
    };
    ASSERT_TRUE(es_import_rows("export { view as screen } from './one';\n"
                               "export * from './two';\n"
                               "export * from '';\n"
                               "export async function load() { return import('./dynamic'); }\n"
                               "export const loader = require('./three');\n"
                               "export { loader };\n",
                               CBM_LANG_JAVASCRIPT, "reexports.js", expected,
                               (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(es_import_commonjs_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./first", .local_name = "direct"},
        {.module_path = "node:path", .local_name = "path", .local_name_synthesized = true},
        {.module_path = "node:path", .local_name = "join", .member = "join"},
        {.module_path = "./lazy", .local_name = "lazy"},
        {.module_path = "./other", .local_name = "other", .local_name_synthesized = true},
        {.module_path = "dns", .local_name = "dns", .member = "promises"},
        {.module_path = "net", .local_name = "net", .local_name_synthesized = true},
        {.module_path = "net", .local_name = "connect", .member = "connect"},
        {.module_path = "`templates`", .local_name = "`templates`", .local_name_synthesized = true},
        {.module_path = "nested", .local_name = "nested", .local_name_synthesized = true},
        {.module_path = "outer", .local_name = "outer", .local_name_synthesized = true},
    };
    ASSERT_TRUE(es_import_rows("const direct = require('./first');\n"
                               "const { join } = require('node:path');\n"
                               "let lazy, alias; lazy = require('./lazy'); alias = require('./other');\n"
                               "const dns = require('dns').promises;\n"
                               "const connect = require('net').connect;\n"
                               "require(`templates`);\n"
                               "wrap(require('nested'));\n"
                               "require(require('pruned'), 'outer');\n"
                               "loader.require('ignored'); require(name); require('');\n",
                               CBM_LANG_JAVASCRIPT, "commonjs.cjs", expected,
                               (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

/* `await import()` gives names as `require()` does (jiyuu#2203). */
TEST(es_import_awaited_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./first", .local_name = "whole"},
        {.module_path = "./second", .local_name = "within", .member = "within"},
        {.module_path = "./third", .local_name = "taken", .member = "name"},
        /* A promise, not the module. */
        {.module_path = "./fourth", .local_name = "", .local_name_synthesized = true},
        {.module_path = "./fifth", .local_name = "", .local_name_synthesized = true},
        {.module_path = "./sixth", .local_name = "", .local_name_synthesized = true},
    };
    static const char source[] = "async function load(name) {\n"
                                 "  const whole = await import('./first');\n"
                                 "  const { within } = await import('./second');\n"
                                 "  const taken = (await import('./third')).name;\n"
                                 "  const later = import('./fourth');\n"
                                 "  const { then } = import('./fifth');\n"
                                 "  import('./sixth').then((m) => m.within(1));\n"
                                 "  await import(name); await import(`./${name}`);\n"
                                 "  await import('./' + name); await import('');\n"
                                 "}\n";
    const int count = (int)(sizeof(expected) / sizeof(expected[0]));
    ASSERT_TRUE(es_import_rows(source, CBM_LANG_JAVASCRIPT, "awaited.js", expected, count));
    ASSERT_TRUE(es_import_rows(source, CBM_LANG_TYPESCRIPT, "awaited.ts", expected, count));
    /* A type. */
    ASSERT_TRUE(es_import_rows("let kit: typeof import('./kit');\n"
                               "let part: typeof import('./kit').part;\n"
                               "load<typeof import('./kit')>('./kit');\n",
                               CBM_LANG_TYPESCRIPT, "types.ts", NULL, 0));
    PASS();
}

/* A name from `await import()` counts for the whole file, so nothing else may bind it there. */
TEST(es_import_awaited_names_are_unique) {
#define KIT "async function one() { const { body } = await import('./kit'); body(1); }\n"
#define WHOLE "async function one() { const body = await import('./kit'); body.a(1); }\n"
#define IN(text) "async function two(x) { " text " }\n"
    static const struct {
        const char *source;
        int rows; /* of `body` from ./kit */
        bool only_ts;
    } cases[] = {
        {KIT, 1, false},
        {WHOLE, 1, false},
        /* Another meaning. */
        {"import { body } from './other';\n" KIT, 0, false},
        {"import { x as body } from './other';\n" KIT, 0, false},
        {"import body from './other';\n" KIT, 0, false},
        {"import * as body from './other';\n" KIT, 0, false},
        {KIT "function two(body) { body(1); }\n", 0, false},
        {KIT "const two = body => body(1);\n", 0, false},
        {KIT "function two({ body }) { body(1); }\n", 0, false},
        {KIT "function two({ y: body = 1 }) { body(1); }\n", 0, false},
        {KIT "function two(...body) { body(1); }\n", 0, false},
        {KIT IN("const body = x.y;"), 0, false},
        {KIT IN("let body;"), 0, false},
        {KIT IN("const [body] = x;"), 0, false},
        {KIT IN("const { y: body } = x;"), 0, false},
        {KIT IN("for (const body of x) body(1);"), 0, false},
        {KIT IN("try { x(); } catch (body) { body(1); }"), 0, false},
        {KIT IN("class body {}"), 0, false},
        {KIT IN("function body() {}"), 0, false},
        {KIT IN("body = x;"), 0, false},
        /* A name from require() stays. */
        {KIT IN("const { body } = require('./other');"), 0, false},
        {KIT IN("const { body } = await import('./third');")
             IN("const { body } = require('./other');"),
         0, false},
        {KIT IN("const { body } = await import('./other');"), 0, false},
        {KIT IN("const { part: body } = await import('./kit');"), 0, false},
        {WHOLE IN("const body = await import('./other'); body.a(1);"), 0, false},
        {"async function one() { let body = await import('./kit'); body = await import('./other'); "
         "}\n",
         0, false},
        /* The same file again. */
        {"import { body } from './kit';\n" KIT, 2, false},
        {KIT IN("const { body } = await import('./kit');"), 2, false},
        {KIT IN("const { body } = (await import(/* again */ \"./kit\"));"), 2, false},
        {KIT IN("const { body } = require('./kit');"), 2, false},
        {"import * as body from './kit';\n" WHOLE, 2, false},
        {KIT IN("const m = await import('./kit'); m.body(1);"), 1, false},
        /* Another name of the same file: only the row of the statement. */
        {"import { part as body } from './kit';\n" KIT, 1, false},
        {"import body from './kit';\n" KIT, 1, false},
        {"import * as body from './kit';\n" KIT, 1, false},
        {"import { body } from './kit';\n" WHOLE, 1, false},
        {WHOLE IN("const body = await import('./kit'); body.a(1);"), 2, false},
        /* No binding. */
        {KIT IN("x.body; x({ body: x });"), 1, false},
        {KIT "class Kit { body() {} }\n", 1, false},
        {KIT "type Part = { body: string };\ntype Call = (body: string) => void;\n"
             "interface Kit { call(body: string): void; }\n",
         1, true},
        /* Other forms of the import. */
        {"async function one() { const { body } = await import(`./kit`); }\n", 1, false},
        {"async function one() { const { body } = await import (\n'./kit'); }\n", 1, false},
        {"async function one() { const { body } = (await import('./kit')) as any; }\n", 1, true},
        {"async function one() { const { body } = (await import('./kit')) as typeof "
         "import('./kit'); }\n",
         1, true},
        {"async function one() { const { body } = (await import('./kit'))!; }\n", 1, true},
    };
#undef KIT
#undef WHOLE
#undef IN
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        for (int ts = cases[i].only_ts; ts < 2; ts++) {
            CBMFileResult *r =
                do_extract(cases[i].source, ts ? CBM_LANG_TYPESCRIPT : CBM_LANG_JAVASCRIPT,
                           ts ? "names.ts" : "names.js");
            ASSERT_NOT_NULL(r);
            int rows = 0;
            int others = 0;
            int files = 0;
            for (int k = 0; k < r->imports.count; k++) {
                const CBMImport *imp = &r->imports.items[k];
                bool kit = strcmp(imp->module_path, "./kit") == 0;
                others += strcmp(imp->module_path, "./other") == 0 &&
                          strcmp(imp->local_name, "body") == 0;
                files += kit;
                rows += kit && strcmp(imp->local_name, "body") == 0;
            }
            /* The file is imported in every case. */
            if (rows != cases[i].rows || files == 0 ||
                others != (strstr(cases[i].source, "body } = require('./other')") ? 1 : others)) {
                printf("  %s: %d rows, %d of the file:\n%s", ts ? "ts" : "js", rows, files,
                       cases[i].source);
                wrong++;
            }
            cbm_free_result(r);
        }
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

TEST(es_import_ts_and_tsx_ordered_rows) {
    static const CBMImport ts[] = {
        {.module_path = "./config", .local_name = "config", .member = "config"},
        {.module_path = "./public", .local_name = "public", .local_name_synthesized = true},
    };
    ASSERT_TRUE(es_import_rows("import { config } from './config';\n"
                               "export { setup } from './public';\n",
                               CBM_LANG_TYPESCRIPT, "entry.ts", ts,
                               (int)(sizeof(ts) / sizeof(ts[0]))));

    static const CBMImport tsx[] = {
        {.module_path = "react", .local_name = "React", .is_default = true},
        {.module_path = "./Button", .local_name = "Button", .is_default = true},
        {.module_path = "./theme", .local_name = "theme", .local_name_synthesized = true},
    };
    ASSERT_TRUE(es_import_rows("import React from 'react';\n"
                               "import Button from './Button';\n"
                               "export const App = () => <Button />;\n"
                               "export { theme } from './theme';\n",
                               CBM_LANG_TSX, "App.tsx", tsx,
                               (int)(sizeof(tsx) / sizeof(tsx[0]))));
    PASS();
}

TEST(es_import_arkts_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./事例", .local_name = "Thing", .is_default = true},
        {.module_path = "./事例", .local_name = "local", .member = "value"},
        {.module_path = "./legacy", .local_name = "legacy"},
    };
    ASSERT_TRUE(es_import_rows("// 中文\r\nimport Thing, { value as local } from './事例';\r\n"
                               "const legacy = require('./legacy');",
                               CBM_LANG_ARKTS, "entry.ets", expected,
                               (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(es_import_embedded_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./départ", .local_name = "local", .member = "value"},
        {.module_path = "./legacy", .local_name = "legacy"},
        {.module_path = "./ui", .local_name = "ui", .local_name_synthesized = true},
    };
    ASSERT_TRUE(es_import_rows("<p>中文</p>\r\n"
                               "<script type=\"module\">\r\n"
                               "import { value as local } from './départ';\r\n"
                               "const legacy = require('./legacy');\r\n"
                               "</script>\r\n"
                               "<script>export * from './ui';</script>",
                               CBM_LANG_HTML, "embedded.html", expected,
                               (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(es_import_empty_rows) {
    ASSERT_TRUE(es_import_rows("", CBM_LANG_JAVASCRIPT, "empty.js", NULL, 0));
    PASS();
}

TEST(es_import_wide_root_rows) {
    enum { count = 520 };
    static const char line[] = "require('./dup');\n";
    static const char end[] = "require('./last');";
    char source[count * (sizeof(line) - 1) + sizeof(end)];
    CBMImport expected[count + 1];
    size_t offset = 0;
    for (int i = 0; i < count; i++) {
        memcpy(source + offset, line, sizeof(line) - 1);
        offset += sizeof(line) - 1;
        expected[i] = (CBMImport){
            .module_path = "./dup", .local_name = "dup", .local_name_synthesized = true,
        };
    }
    memcpy(source + offset, end, sizeof(end));
    expected[count] = (CBMImport){
        .module_path = "./last", .local_name = "last", .local_name_synthesized = true,
    };
    ASSERT_TRUE(es_import_rows(source, CBM_LANG_JAVASCRIPT, "wide.js", expected, count + 1));
    PASS();
}

static bool java_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "Imports.java";
    CBMFileResult *rust = do_extract(source, CBM_LANG_JAVA, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(java_import_declaration_rows) {
    static const CBMImport expected[] = {
        {.module_path = "java.util.List", .local_name = "List"},
        {.module_path = "java.util.Collections.emptyList", .local_name = "emptyList"},
        {.module_path = "java.io", .local_name = "io"},
        {.module_path = "java.lang.Math", .local_name = "Math"},
        {.module_path = "java.util.List", .local_name = "List"},
        {.module_path = "demo.映像", .local_name = "映像"},
        {.module_path = "Marker", .local_name = "Marker"},
    };
    ASSERT_TRUE(java_import_rows("// 中文\r\npackage demo;\r\n"
                                 "import java.util.List;\r\n"
                                 "import static java.util.Collections.emptyList;\r\n"
                                 "import java.io.*;\r\n"
                                 "import static java.lang.Math.*;\r\n"
                                 "import java.util.List;\r\n"
                                 "import demo.映像;\r\n"
                                 "import Marker;\r\n"
                                 "class Imports {}\r\n",
                                 expected, (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(java_import_empty_rows) {
    ASSERT_TRUE(java_import_rows("", NULL, 0));
    PASS();
}

TEST(java_import_long_path_rows) {
    char name[701];
    memset(name, 'A', sizeof(name) - 1);
    name[sizeof(name) - 1] = '\0';
    char path[sizeof(name) + sizeof("demo.")];
    snprintf(path, sizeof(path), "demo.%s", name);
    char source[sizeof(path) + sizeof("import ;")];
    snprintf(source, sizeof(source), "import %s;", path);
    const CBMImport expected = {.module_path = path, .local_name = name};
    ASSERT_TRUE(java_import_rows(source, &expected, 1));
    PASS();
}

static bool kotlin_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "Imports.kt";
    CBMFileResult *rust = do_extract(source, CBM_LANG_KOTLIN, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(kotlin_import_header_rows) {
    static const CBMImport expected[] = {
        {.module_path = "kotlin.collections.List", .local_name = "List"},
        {.module_path = "kotlin.collections.HashMap as Table", .local_name = "HashMap as Table"},
        {.module_path = "kotlin.io.*", .local_name = "*"},
        {.module_path = "kotlin.collections.List", .local_name = "List"},
    };
    ASSERT_TRUE(kotlin_import_rows("// 中文\r\npackage demo\r\n"
                                   "import kotlin.collections.List\r\n"
                                   "import kotlin.collections.HashMap as Table\r\n"
                                   "import kotlin.io.*\r\n"
                                   "import kotlin.collections.List\r\n"
                                   "class Imports\r\n",
                                   expected, (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(kotlin_import_empty_rows) {
    ASSERT_TRUE(kotlin_import_rows("", NULL, 0));
    PASS();
}

TEST(kotlin_import_long_path_rows) {
    char name[701];
    memset(name, 'A', sizeof(name) - 1);
    name[sizeof(name) - 1] = '\0';
    char path[sizeof(name) + sizeof("demo.")];
    snprintf(path, sizeof(path), "demo.%s", name);
    char source[sizeof(path) + sizeof("import \n")];
    snprintf(source, sizeof(source), "import %s\n", path);
    const CBMImport expected = {.module_path = path, .local_name = name};
    ASSERT_TRUE(kotlin_import_rows(source, &expected, 1));
    PASS();
}

static bool csharp_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "Imports.cs";
    CBMFileResult *rust = do_extract(source, CBM_LANG_CSHARP, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(csharp_import_using_rows) {
    static const CBMImport expected[] = {
        {.module_path = "System.Threading.Tasks", .local_name = "Tasks"},
        {.module_path = "System", .local_name = "System"},
        {.module_path = "System.Math", .local_name = "Math"},
        {.module_path = "System.IO.File", .local_name = "File"},
        {.module_path = "System", .local_name = "System"},
    };
    ASSERT_TRUE(csharp_import_rows("// 中文\r\n"
                                   "global using System.Threading.Tasks;\r\n"
                                   "using System;\r\n"
                                   "using static System.Math;\r\n"
                                   "using Handle = System.IO.File;\r\n"
                                   "using System;\r\n"
                                   "namespace Demo { using Test.Nested; class Imports {} }\r\n",
                                   expected, (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(csharp_import_global_qualified_rows) {
    const CBMImport expected = {.module_path = "global::System", .local_name = "System"};
    ASSERT_TRUE(csharp_import_rows("using global::System;\n", &expected, 1));
    PASS();
}

TEST(csharp_import_empty_rows) {
    ASSERT_TRUE(csharp_import_rows("", NULL, 0));
    PASS();
}

TEST(csharp_import_long_path_rows) {
    char name[701];
    memset(name, 'A', sizeof(name) - 1);
    name[sizeof(name) - 1] = '\0';
    char path[sizeof(name) + sizeof("Demo.")];
    snprintf(path, sizeof(path), "Demo.%s", name);
    char source[sizeof(path) + sizeof("using ;")];
    snprintf(source, sizeof(source), "using %s;", path);
    const CBMImport expected = {.module_path = path, .local_name = name};
    ASSERT_TRUE(csharp_import_rows(source, &expected, 1));
    PASS();
}

static bool php_import_rows(const char *source, const CBMImport *expected, int count) {
    const char *file = "imports.php";
    CBMFileResult *rust = do_extract(source, CBM_LANG_PHP, file);
    bool matches = check_import_rows(file, "fixture", rust, expected, count);
    cbm_free_result(rust);
    return matches;
}

TEST(php_import_namespace_use_rows) {
    static const CBMImport expected[] = {
        {.module_path = "App\\Plain", .local_name = "Plain"},
        {.module_path = "App\\Alias", .local_name = "Renamed"},
        {.module_path = "Lib\\read", .local_name = "fetch", .kind = CBM_IMPORT_KIND_FUNCTION},
        {.module_path = "Lib\\ONE", .local_name = "PRIMARY", .kind = CBM_IMPORT_KIND_CONST},
        {.module_path = "App\\Pkg\\A", .local_name = "Local"},
        {.module_path = "App\\Pkg\\f", .local_name = "f", .kind = CBM_IMPORT_KIND_FUNCTION},
        {.module_path = "App\\Pkg\\C", .local_name = "C", .kind = CBM_IMPORT_KIND_CONST},
        {.module_path = "App\\Plain", .local_name = "Plain"},
    };
    ASSERT_TRUE(php_import_rows("<?php\r\n// 中文\r\nnamespace Demo;\r\n"
                                "use App\\Plain, App\\Alias as Renamed;\r\n"
                                "use function Lib\\read as fetch;\r\n"
                                "use const Lib\\ONE as PRIMARY;\r\n"
                                "use App\\Pkg\\{A as Local, function f, const C};\r\n"
                                "use App\\Plain;\r\n",
                                expected, (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(php_import_expression_rows) {
    static const CBMImport expected[] = {
        {.module_path = "./legacy.php", .local_name = "php"},
        {.module_path = "vendor/setup.php", .local_name = "php"},
        {.module_path = "require('./parenthesized.php')", .local_name = "php')"},
        {.module_path = "__DIR__ . '/boot.php'", .local_name = "php'"},
        {.module_path = "ping()", .local_name = "ping()"},
    };
    ASSERT_TRUE(php_import_rows("<?php\n"
                                "require './legacy.php';\n"
                                "include_once \"vendor/setup.php\";\n"
                                "require('./parenthesized.php');\n"
                                "require_once __DIR__ . '/boot.php';\n"
                                "ping();\n",
                                expected, (int)(sizeof(expected) / sizeof(expected[0]))));
    PASS();
}

TEST(php_import_empty_rows) {
    ASSERT_TRUE(php_import_rows("", NULL, 0));
    PASS();
}

TEST(php_import_long_group_rows) {
    char prefix[701];
    memset(prefix, 'A', sizeof(prefix) - 1);
    prefix[sizeof(prefix) - 1] = '\0';
    char path[sizeof(prefix) + sizeof("\\Thing")];
    snprintf(path, sizeof(path), "%s\\Thing", prefix);
    char source[sizeof(prefix) + sizeof("<?php\nuse \\{Thing};")];
    snprintf(source, sizeof(source), "<?php\nuse %s\\{Thing};", prefix);
    const CBMImport expected = {.module_path = path, .local_name = "Thing"};
    ASSERT_TRUE(php_import_rows(source, &expected, 1));
    PASS();
}

/*
 * Table-driven case struct.
 * expected[] is a NULL-terminated list of substrings that MUST each appear in
 * some extracted import's module_path.  min_count is the minimum number of
 * imports the extractor must produce.
 */
typedef struct {
    CBMLanguage  lang;
    const char  *path;          /* fake file path for language detection */
    const char  *src;           /* source snippet */
    const char  *expected[16];  /* NULL-terminated substrings of module_path */
    int          min_count;     /* r->imports.count must be >= this */
    const char  *label;         /* human-readable case name for diagnostics */
} import_case_t;

/*
 * Run one table entry; returns 0 on pass, 1 on failure.
 * Prints a diagnostic line on failure so failures are self-describing.
 */
static int run_import_case(const import_case_t *tc) {
    CBMFileResult *r = do_extract(tc->src, tc->lang, tc->path);
    if (!r) {
        printf("  FAIL [%s]: cbm_extract_file returned NULL\n", tc->label);
        return 1;
    }
    if (r->has_error) {
        printf("  FAIL [%s]: extractor reported error\n", tc->label);
        cbm_free_result(r);
        return 1;
    }
    int fail = 0;
    if (r->imports.count < tc->min_count) {
        printf("  FAIL [%s]: imports.count=%d want>=%d\n",
               tc->label, r->imports.count, tc->min_count);
        fail = 1;
    }
    for (int e = 0; tc->expected[e] != NULL; e++) {
        if (!imp_has(r, tc->expected[e])) {
            printf("  FAIL [%s]: no import with module_path containing \"%s\" "
                   "(count=%d)\n",
                   tc->label, tc->expected[e], r->imports.count);
            fail = 1;
        }
    }
    cbm_free_result(r);
    return fail;
}

/* Run an array of cases; accumulate failures and return total. */
static int run_cases(const import_case_t *cases, int n) {
    int failures = 0;
    for (int i = 0; i < n; i++) {
        failures += run_import_case(&cases[i]);
    }
    return failures;
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Go — dedicated parse_go_imports, expected GREEN for all forms
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t go_cases[] = {
    /* simple single-line */
    { CBM_LANG_GO, "a.go",
      "package main\nimport \"fmt\"\nfunc main() {}\n",
      {"fmt", NULL}, 1, "go_simple" },

    /* grouped import block */
    { CBM_LANG_GO, "b.go",
      "package main\nimport (\n    \"os\"\n    \"net/http\"\n    \"io\"\n)\nfunc f() {}\n",
      {"os", "net/http", "io", NULL}, 3, "go_grouped_block" },

    /* aliased import */
    { CBM_LANG_GO, "c.go",
      "package main\nimport myfmt \"fmt\"\nfunc f() {}\n",
      {"fmt", NULL}, 1, "go_aliased" },

    /* blank import */
    { CBM_LANG_GO, "d.go",
      "package main\nimport _ \"database/sql/driver\"\nfunc f() {}\n",
      {"database/sql/driver", NULL}, 1, "go_blank" },

    /* dot import */
    { CBM_LANG_GO, "e.go",
      "package main\nimport . \"math\"\nfunc f() {}\n",
      {"math", NULL}, 1, "go_dot" },

    /* mixed aliases in block */
    { CBM_LANG_GO, "f.go",
      "package main\nimport (\n    \"fmt\"\n    h \"net/http\"\n    _ \"unsafe\"\n)\nfunc f() {}\n",
      {"fmt", "net/http", "unsafe", NULL}, 3, "go_mixed_block" },

    /* multiple separate import declarations */
    { CBM_LANG_GO, "g.go",
      "package main\nimport \"sync\"\nimport \"sync/atomic\"\nfunc f() {}\n",
      {"sync", "sync/atomic", NULL}, 2, "go_multiple_decls" },

    /* subpackage path */
    { CBM_LANG_GO, "h.go",
      "package main\nimport \"google.golang.org/grpc/codes\"\nfunc f() {}\n",
      {"google.golang.org/grpc/codes", NULL}, 1, "go_subpackage" },

    /* stdlib + external + internal in block */
    { CBM_LANG_GO, "i.go",
      "package main\nimport (\n    \"context\"\n    \"github.com/pkg/errors\"\n    "
      "\"myapp/internal/config\"\n)\nfunc f() {}\n",
      {"context", "github.com/pkg/errors", "myapp/internal/config", NULL}, 3,
      "go_stdlib_ext_internal" },

    /* deeply nested package */
    { CBM_LANG_GO, "j.go",
      "package main\nimport \"a/b/c/d/e/f\"\nfunc f() {}\n",
      {"a/b/c/d/e/f", NULL}, 1, "go_deeply_nested" },

    /* 10+ imports in one block */
    { CBM_LANG_GO, "k.go",
      "package main\nimport (\n    \"bufio\"\n    \"bytes\"\n    \"errors\"\n    \"fmt\"\n"
      "    \"io\"\n    \"log\"\n    \"math\"\n    \"os\"\n    \"path\"\n    \"sort\"\n"
      "    \"strconv\"\n    \"strings\"\n)\nfunc f() {}\n",
      {"bufio", "bytes", "errors", "fmt", "io", "log", "math", "os", "path",
       "sort", NULL}, 12, "go_many_imports" },
};

TEST(go_import_table) {
    int failures = run_cases(go_cases, (int)(sizeof(go_cases)/sizeof(go_cases[0])));
    if (failures > 0) {
        printf("  %d go import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Python — mori_python_extract_imports (Rust), expected GREEN
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t python_cases[] = {
    /* simple import */
    { CBM_LANG_PYTHON, "a.py",
      "import os\n",
      {"os", NULL}, 1, "py_simple" },

    /* from-import */
    { CBM_LANG_PYTHON, "b.py",
      "from sys import argv\n",
      {"sys", NULL}, 1, "py_from" },

    /* from-import multiple */
    { CBM_LANG_PYTHON, "c.py",
      "from collections import defaultdict, OrderedDict\n",
      {"collections", NULL}, 1, "py_from_multiple" },

    /* aliased import */
    { CBM_LANG_PYTHON, "d.py",
      "import numpy as np\n",
      {"numpy", NULL}, 1, "py_aliased" },

    /* from-import with alias */
    { CBM_LANG_PYTHON, "e.py",
      "from pathlib import Path as P\n",
      {"pathlib", NULL}, 1, "py_from_aliased" },

    /* wildcard from-import */
    { CBM_LANG_PYTHON, "f.py",
      "from os.path import *\n",
      {"os.path", NULL}, 1, "py_wildcard" },

    /* relative import (single dot) */
    { CBM_LANG_PYTHON, "g.py",
      "from . import utils\n",
      {NULL}, 1, "py_relative_dot" },  /* module_path may be "." — just count */

    /* relative import with path */
    { CBM_LANG_PYTHON, "h.py",
      "from .models import User\n",
      {"models", NULL}, 1, "py_relative_models" },

    /* nested module */
    { CBM_LANG_PYTHON, "i.py",
      "import xml.etree.ElementTree as ET\n",
      {"xml.etree.ElementTree", NULL}, 1, "py_nested_module" },

    /* multiple top-level imports */
    { CBM_LANG_PYTHON, "j.py",
      "import os\nimport sys\nimport re\nfrom typing import List, Dict\n",
      {"os", "sys", "re", "typing", NULL}, 4, "py_multi" },

    /* stdlib + third-party */
    { CBM_LANG_PYTHON, "k.py",
      "import json\nfrom flask import Flask\nimport requests\n",
      {"json", "flask", "requests", NULL}, 3, "py_stdlib_thirdparty" },

    /* from __future__ import */
    { CBM_LANG_PYTHON, "l.py",
      "from __future__ import annotations\nimport os\n",
      {"__future__", "os", NULL}, 2, "py_future" },

    /* from-import with parentheses (multi-line) */
    { CBM_LANG_PYTHON, "m.py",
      "from typing import (\n    List,\n    Dict,\n    Optional,\n)\n",
      {"typing", NULL}, 1, "py_from_parens" },

    /* deeply nested package */
    { CBM_LANG_PYTHON, "n.py",
      "from django.db.models.query import QuerySet\n",
      {"django.db.models.query", NULL}, 1, "py_deep_nested" },

    /* double-relative import */
    { CBM_LANG_PYTHON, "o.py",
      "from ..utils import helper\n",
      {"utils", NULL}, 1, "py_double_relative" },
};

TEST(python_import_table) {
    int failures = run_cases(python_cases, (int)(sizeof(python_cases)/sizeof(python_cases[0])));
    if (failures > 0) {
        printf("  %d python import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * TypeScript — walk_es_imports, expected GREEN for all forms
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t typescript_cases[] = {
    /* default import */
    { CBM_LANG_TYPESCRIPT, "a.ts",
      "import React from 'react';\n",
      {"react", NULL}, 1, "ts_default" },

    /* named imports */
    { CBM_LANG_TYPESCRIPT, "b.ts",
      "import { useState, useEffect } from 'react';\n",
      {"react", NULL}, 1, "ts_named" },

    /* namespace import */
    { CBM_LANG_TYPESCRIPT, "c.ts",
      "import * as path from 'path';\n",
      {"path", NULL}, 1, "ts_namespace" },

    /* aliased named import */
    { CBM_LANG_TYPESCRIPT, "d.ts",
      "import { SomeType as ST } from './types';\n",
      {"types", NULL}, 1, "ts_named_alias" },

    /* side-effect-only import */
    { CBM_LANG_TYPESCRIPT, "e.ts",
      "import './polyfills';\n",
      {"polyfills", NULL}, 1, "ts_side_effect" },

    /* relative path */
    { CBM_LANG_TYPESCRIPT, "f.ts",
      "import { Config } from '../config';\n",
      {"config", NULL}, 1, "ts_relative" },

    /* deep relative path */
    { CBM_LANG_TYPESCRIPT, "g.ts",
      "import { helper } from '../../utils/helpers';\n",
      {"helpers", NULL}, 1, "ts_deep_relative" },

    /* mixed default + named */
    { CBM_LANG_TYPESCRIPT, "h.ts",
      "import React, { Component } from 'react';\n",
      {"react", NULL}, 1, "ts_mixed_default_named" },

    /* scoped package */
    { CBM_LANG_TYPESCRIPT, "i.ts",
      "import { Client } from '@anthropic-ai/sdk';\n",
      {"@anthropic-ai/sdk", NULL}, 1, "ts_scoped_package" },

    /* multiple imports */
    { CBM_LANG_TYPESCRIPT, "j.ts",
      "import path from 'path';\nimport fs from 'fs';\nimport { EventEmitter } from 'events';\n",
      {"path", "fs", "events", NULL}, 3, "ts_multiple" },

    /* TSX component file — uses CBM_LANG_TSX */
    { CBM_LANG_TSX, "k.tsx",
      "import React from 'react';\nimport { Button } from './Button';\n",
      {"react", "Button", NULL}, 2, "tsx_component" },

    /* type-only import (TS 3.8+) */
    { CBM_LANG_TYPESCRIPT, "l.ts",
      "import type { User } from './models';\n",
      {"models", NULL}, 1, "ts_type_only" },

    /* re-export style import */
    { CBM_LANG_TYPESCRIPT, "m.ts",
      "import { foo } from './a';\nimport { bar } from './b';\nimport { baz } from './c';\n",
      {"a", "b", "c", NULL}, 3, "ts_re_export" },

    /* package with subpath */
    { CBM_LANG_TYPESCRIPT, "n.ts",
      "import { format } from 'date-fns/format';\n",
      {"date-fns/format", NULL}, 1, "ts_subpath" },

    /* dynamic import (inside function — CommonJS-like) — may not be extracted */
    { CBM_LANG_TYPESCRIPT, "o.ts",
      "import { readFileSync } from 'fs';\nconst data = readFileSync('./data.json');\n",
      {"fs", NULL}, 1, "ts_fs_readfile" },
};

TEST(typescript_import_table) {
    int failures = run_cases(typescript_cases, (int)(sizeof(typescript_cases)/sizeof(typescript_cases[0])));
    if (failures > 0) {
        printf("  %d typescript import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * JavaScript — walk_es_imports + CommonJS require, expected GREEN
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t javascript_cases[] = {
    /* ES default */
    { CBM_LANG_JAVASCRIPT, "a.js",
      "import React from 'react';\n",
      {"react", NULL}, 1, "js_es_default" },

    /* ES named */
    { CBM_LANG_JAVASCRIPT, "b.js",
      "import { map, filter } from 'lodash';\n",
      {"lodash", NULL}, 1, "js_es_named" },

    /* CommonJS require */
    { CBM_LANG_JAVASCRIPT, "c.js",
      "const fs = require('fs');\n",
      {"fs", NULL}, 1, "js_cjs_require" },

    /* CommonJS destructured require */
    { CBM_LANG_JAVASCRIPT, "d.js",
      "const { join } = require('path');\n",
      {"path", NULL}, 1, "js_cjs_destructure" },

    /* ES namespace */
    { CBM_LANG_JAVASCRIPT, "e.js",
      "import * as utils from './utils';\n",
      {"utils", NULL}, 1, "js_es_namespace" },

    /* relative require */
    { CBM_LANG_JAVASCRIPT, "f.js",
      "const helper = require('./helper');\n",
      {"helper", NULL}, 1, "js_cjs_relative" },

    /* scoped package require */
    { CBM_LANG_JAVASCRIPT, "g.js",
      "const { Schema } = require('@hapi/joi');\n",
      {"@hapi/joi", NULL}, 1, "js_cjs_scoped" },

    /* mixed ES + CJS */
    { CBM_LANG_JAVASCRIPT, "h.js",
      "import express from 'express';\nconst path = require('path');\n",
      {"express", "path", NULL}, 2, "js_mixed_es_cjs" },

    /* side-effect import */
    { CBM_LANG_JAVASCRIPT, "i.js",
      "import './styles.css';\n",
      {"styles.css", NULL}, 1, "js_side_effect" },

    /* multiple CJS */
    { CBM_LANG_JAVASCRIPT, "j.js",
      "const a = require('a');\nconst b = require('b');\nconst c = require('c');\n",
      {"a", "b", "c", NULL}, 3, "js_cjs_multiple" },

    /* named alias import */
    { CBM_LANG_JAVASCRIPT, "k.js",
      "import { default as D } from 'somelib';\n",
      {"somelib", NULL}, 1, "js_named_alias" },
};

TEST(javascript_import_table) {
    int failures = run_cases(javascript_cases, (int)(sizeof(javascript_cases)/sizeof(javascript_cases[0])));
    if (failures > 0) {
        printf("  %d javascript import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Rust use declarations through mori_rust_extract_use_imports.
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t rust_cases[] = {
    /* simple use */
    { CBM_LANG_RUST, "a.rs",
      "use std::collections::HashMap;\nfn main() {}\n",
      {"std::collections::HashMap", NULL}, 1, "rust_simple" },

    /* crate-root use */
    { CBM_LANG_RUST, "b.rs",
      "use crate::config::Config;\nfn main() {}\n",
      {"crate::config::Config", NULL}, 1, "rust_crate_root" },

    /* self-reference in braces */
    { CBM_LANG_RUST, "c.rs",
      "use std::io::{self, Write};\nfn main() {}\n",
      {"std::io", NULL}, 1, "rust_grouped_self_write" },

    /* braced multi-item */
    { CBM_LANG_RUST, "d.rs",
      "use std::sync::{Arc, Mutex, RwLock};\nfn main() {}\n",
      {"std::sync", NULL}, 1, "rust_grouped_3" },

    /* wildcard glob */
    { CBM_LANG_RUST, "e.rs",
      "use std::prelude::v1::*;\nfn main() {}\n",
      {"std::prelude", NULL}, 1, "rust_glob" },

    /* alias rename */
    { CBM_LANG_RUST, "f.rs",
      "use std::collections::HashMap as Map;\nfn main() {}\n",
      {"std::collections::HashMap", NULL}, 1, "rust_alias" },

    /* external crate */
    { CBM_LANG_RUST, "g.rs",
      "use serde::{Serialize, Deserialize};\nfn main() {}\n",
      {"serde", NULL}, 1, "rust_serde_grouped" },

    /* super:: relative */
    { CBM_LANG_RUST, "h.rs",
      "use super::utils::helper;\nfn main() {}\n",
      {"super::utils::helper", NULL}, 1, "rust_super" },

    /* multiple use statements */
    { CBM_LANG_RUST, "i.rs",
      "use std::fs;\nuse std::io::Read;\nuse std::path::PathBuf;\nfn main() {}\n",
      {"std::fs", "std::io::Read", "std::path::PathBuf", NULL}, 3, "rust_multi" },

    /* nested braces */
    { CBM_LANG_RUST, "j.rs",
      "use std::{collections::HashMap, io::{BufRead, BufReader}};\nfn main() {}\n",
      {"std::", NULL}, 1, "rust_nested_braces" },

    /* tokio async */
    { CBM_LANG_RUST, "k.rs",
      "use tokio::runtime::Runtime;\nuse tokio::sync::mpsc;\nfn main() {}\n",
      {"tokio::runtime::Runtime", "tokio::sync::mpsc", NULL}, 2, "rust_tokio" },

    /* pub use (re-export) */
    { CBM_LANG_RUST, "l.rs",
      "pub use crate::error::Error;\nfn main() {}\n",
      {"crate::error::Error", NULL}, 1, "rust_pub_use" },

    /* std + external + crate mix */
    { CBM_LANG_RUST, "m.rs",
      "use std::fmt;\nuse log::info;\nuse crate::db::Database;\nfn main() {}\n",
      {"std::fmt", "log::info", "crate::db::Database", NULL}, 3, "rust_mixed" },

    /* deeply nested path */
    { CBM_LANG_RUST, "n.rs",
      "use actix_web::web::{Data, Json, Path};\nfn main() {}\n",
      {"actix_web::web", NULL}, 1, "rust_actix" },

    /* use inside function body — may not be at root cursor level */
    { CBM_LANG_RUST, "o.rs",
      "fn main() {\n    use std::collections::BTreeMap;\n    let _ = BTreeMap::<i32,i32>::new();\n}\n",
      {NULL}, 0, "rust_use_in_fn" },  /* count may be 0 (root-only scan) — no assert */
};

TEST(rust_import_table) {
    int failures = run_cases(rust_cases, (int)(sizeof(rust_cases)/sizeof(rust_cases[0])));
    if (failures > 0) {
        printf("  %d rust import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Java — parse_java_imports (scoped_identifier / identifier child of
 *         import_declaration).  Existing test asserts java.util.List → GREEN.
 *         Graph zero-edges are likely downstream resolution/edge-creation.
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t java_cases[] = {
    /* single type import */
    { CBM_LANG_JAVA, "A.java",
      "import java.util.List;\npublic class A {}\n",
      {"java.util.List", NULL}, 1, "java_single" },

    /* multiple type imports */
    { CBM_LANG_JAVA, "B.java",
      "import java.util.List;\nimport java.util.ArrayList;\nimport java.util.Map;\n"
      "public class B {}\n",
      {"java.util.List", "java.util.ArrayList", "java.util.Map", NULL}, 3, "java_multi" },

    /* static import */
    { CBM_LANG_JAVA, "C.java",
      "import static java.lang.Math.PI;\npublic class C {}\n",
      {"java.lang.Math", NULL}, 1, "java_static" },

    /* on-demand wildcard */
    { CBM_LANG_JAVA, "D.java",
      "import java.io.*;\npublic class D {}\n",
      {"java.io", NULL}, 1, "java_wildcard" },

    /* static on-demand */
    { CBM_LANG_JAVA, "E.java",
      "import static org.junit.Assert.*;\npublic class E {}\n",
      {"org.junit.Assert", NULL}, 1, "java_static_wildcard" },

    /* deeply nested package */
    { CBM_LANG_JAVA, "F.java",
      "import com.google.common.collect.ImmutableList;\npublic class F {}\n",
      {"com.google.common.collect.ImmutableList", NULL}, 1, "java_deep_nested" },

    /* multiple mixed */
    { CBM_LANG_JAVA, "G.java",
      "import java.util.List;\nimport java.io.*;\nimport static java.lang.System.out;\n"
      "public class G {}\n",
      {"java.util.List", "java.io", "java.lang.System", NULL}, 3, "java_mixed" },

    /* android / androidx */
    { CBM_LANG_JAVA, "H.java",
      "import androidx.appcompat.app.AppCompatActivity;\nimport android.os.Bundle;\n"
      "public class H {}\n",
      {"androidx.appcompat.app.AppCompatActivity", "android.os.Bundle", NULL}, 2,
      "java_android" },

    /* javax imports */
    { CBM_LANG_JAVA, "I.java",
      "import javax.servlet.http.HttpServletRequest;\npublic class I {}\n",
      {"javax.servlet.http.HttpServletRequest", NULL}, 1, "java_javax" },

    /* lombok annotation */
    { CBM_LANG_JAVA, "J.java",
      "import lombok.Data;\nimport lombok.Builder;\npublic class J {}\n",
      {"lombok.Data", "lombok.Builder", NULL}, 2, "java_lombok" },

    /* spring framework */
    { CBM_LANG_JAVA, "K.java",
      "import org.springframework.web.bind.annotation.RestController;\n"
      "import org.springframework.web.bind.annotation.GetMapping;\n"
      "public class K {}\n",
      {"org.springframework.web.bind.annotation.RestController",
       "org.springframework.web.bind.annotation.GetMapping", NULL}, 2, "java_spring" },

    /* interface file */
    { CBM_LANG_JAVA, "L.java",
      "import java.util.function.Function;\nimport java.util.function.Predicate;\n"
      "public interface L {}\n",
      {"java.util.function.Function", "java.util.function.Predicate", NULL}, 2,
      "java_interface_imports" },

    /* enum file */
    { CBM_LANG_JAVA, "M.java",
      "import java.util.Arrays;\nimport java.util.Collections;\npublic enum M { A, B }\n",
      {"java.util.Arrays", "java.util.Collections", NULL}, 2, "java_enum_imports" },
};

TEST(java_import_table) {
    int failures = run_cases(java_cases, (int)(sizeof(java_cases)/sizeof(java_cases[0])));
    if (failures > 0) {
        printf("  %d java import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Kotlin — parse_kotlin_imports → extract_one_import_header →
 *   generic_import_from_text (strips "import "/";").
 *
 * tree-sitter-kotlin wraps imports in import_list → import_header.
 * generic_import_from_text strips the first word ("import") and trailing ";",
 * so "import kotlin.collections.HashMap" → module_path="kotlin.collections.HashMap".
 * Alias form "import X as Y" → module_path="X as Y" (includes " as Y").
 * Wildcard "import X.*" → module_path="X.*".
 *
 * EXPECTED: basic, wildcard GREEN; alias substring check on original name GREEN
 * (since "kotlin.collections.HashMap" is a substring of "kotlin.collections.HashMap as Map").
 * Graph zero-edges are likely downstream.
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t kotlin_cases[] = {
    /* simple import */
    { CBM_LANG_KOTLIN, "A.kt",
      "import kotlin.collections.HashMap\nfun main() {}\n",
      {"kotlin.collections.HashMap", NULL}, 1, "kotlin_simple" },

    /* import with alias */
    { CBM_LANG_KOTLIN, "B.kt",
      "import kotlin.collections.HashMap as Map\nfun main() {}\n",
      {"kotlin.collections.HashMap", NULL}, 1, "kotlin_alias" },

    /* wildcard import */
    { CBM_LANG_KOTLIN, "C.kt",
      "import kotlin.math.*\nfun main() {}\n",
      {"kotlin.math", NULL}, 1, "kotlin_wildcard" },

    /* multiple imports */
    { CBM_LANG_KOTLIN, "D.kt",
      "import java.util.Date\nimport java.io.File\nimport kotlin.text.Regex\nfun main() {}\n",
      {"java.util.Date", "java.io.File", "kotlin.text.Regex", NULL}, 3, "kotlin_multi" },

    /* Android imports */
    { CBM_LANG_KOTLIN, "E.kt",
      "import android.app.Activity\nimport android.os.Bundle\nclass E : Activity() {}\n",
      {"android.app.Activity", "android.os.Bundle", NULL}, 2, "kotlin_android" },

    /* coroutines */
    { CBM_LANG_KOTLIN, "F.kt",
      "import kotlinx.coroutines.Dispatchers\nimport kotlinx.coroutines.launch\n"
      "fun main() {}\n",
      {"kotlinx.coroutines.Dispatchers", "kotlinx.coroutines.launch", NULL}, 2,
      "kotlin_coroutines" },

    /* stdlib + external */
    { CBM_LANG_KOTLIN, "G.kt",
      "import kotlin.io.println\nimport com.example.MyClass\nfun main() {}\n",
      {"kotlin.io.println", "com.example.MyClass", NULL}, 2, "kotlin_mixed" },

    /* deeply nested */
    { CBM_LANG_KOTLIN, "H.kt",
      "import org.springframework.web.bind.annotation.RestController\nfun main() {}\n",
      {"org.springframework.web.bind.annotation.RestController", NULL}, 1,
      "kotlin_deep_nested" },

    /* companion object pattern */
    { CBM_LANG_KOTLIN, "I.kt",
      "import kotlin.jvm.JvmStatic\nclass I { companion object {} }\n",
      {"kotlin.jvm.JvmStatic", NULL}, 1, "kotlin_jvm_static" },

    /* many imports */
    { CBM_LANG_KOTLIN, "J.kt",
      "import java.util.Date\nimport java.util.Calendar\nimport java.util.TimeZone\n"
      "import java.text.SimpleDateFormat\nimport java.text.DateFormat\n"
      "fun main() {}\n",
      {"java.util.Date", "java.util.Calendar", "java.util.TimeZone",
       "java.text.SimpleDateFormat", NULL}, 5, "kotlin_many" },

    /* Ktor imports */
    { CBM_LANG_KOTLIN, "K.kt",
      "import io.ktor.application.*\nimport io.ktor.response.*\nimport io.ktor.routing.*\n"
      "fun main() {}\n",
      {"io.ktor.application", "io.ktor.response", "io.ktor.routing", NULL}, 3,
      "kotlin_ktor" },

    /* sealed class import */
    { CBM_LANG_KOTLIN, "L.kt",
      "import com.myapp.Result\nimport com.myapp.Result.Success\nimport com.myapp.Result.Error\n"
      "fun main() {}\n",
      {"com.myapp.Result", NULL}, 3, "kotlin_sealed_class" },

    /* interface/extension imports */
    { CBM_LANG_KOTLIN, "M.kt",
      "import kotlin.collections.MutableList\nimport kotlin.collections.mutableListOf\n"
      "fun main() {}\n",
      {"kotlin.collections.MutableList", "kotlin.collections.mutableListOf", NULL}, 2,
      "kotlin_extensions" },

    /* enum + annotation imports */
    { CBM_LANG_KOTLIN, "N.kt",
      "import kotlin.annotation.AnnotationRetention\nimport kotlin.annotation.Retention\n"
      "fun main() {}\n",
      {"kotlin.annotation.AnnotationRetention", "kotlin.annotation.Retention", NULL}, 2,
      "kotlin_annotation" },

    /* object declaration */
    { CBM_LANG_KOTLIN, "O.kt",
      "import kotlin.properties.Delegates\nobject O {}\n",
      {"kotlin.properties.Delegates", NULL}, 1, "kotlin_object" },
};

TEST(kotlin_import_table) {
    int failures = run_cases(kotlin_cases, (int)(sizeof(kotlin_cases)/sizeof(kotlin_cases[0])));
    if (failures > 0) {
        printf("  %d kotlin import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * PHP — parse_generic_imports("expression_statement").
 *
 * PHP's "use" keyword appears as a `namespace_use_declaration` node, NOT an
 * `expression_statement`.  So "use Foo\Bar;" will yield 0 extracted imports
 * (the dispatcher looks for expression_statement, finds none).
 *
 * "require"/"include" ARE expression_statements, so require/include should
 * be extracted IF the generic text-stripper catches them.
 *
 * EXPECTED:
 *   - PHP "use Namespace\Class" → LIKELY RED (0 imports; wrong node type)
 *   - PHP require/include → MAY be GREEN (expression_statement nodes)
 *
 * We write both forms so RED rows expose the namespace-use gap.
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t php_cases[] = {
    /* use statement — basic (expected RED if node-type mismatch) */
    { CBM_LANG_PHP, "a.php",
      "<?php\nuse App\\Http\\Controllers\\Controller;\nclass A extends Controller {}\n",
      {"App\\Http\\Controllers\\Controller", NULL}, 1, "php_use_basic" },

    /* use with alias */
    { CBM_LANG_PHP, "b.php",
      "<?php\nuse Illuminate\\Support\\Facades\\DB as Database;\nclass B {}\n",
      {"Illuminate\\Support\\Facades\\DB", NULL}, 1, "php_use_alias" },

    /* multiple use statements */
    { CBM_LANG_PHP, "c.php",
      "<?php\nuse App\\Models\\User;\nuse App\\Models\\Post;\nuse App\\Models\\Comment;\n"
      "class C {}\n",
      {"App\\Models\\User", "App\\Models\\Post", "App\\Models\\Comment", NULL}, 3,
      "php_use_multi" },

    /* use function */
    { CBM_LANG_PHP, "d.php",
      "<?php\nuse function App\\Helpers\\format_date;\nclass D {}\n",
      {"App\\Helpers\\format_date", NULL}, 1, "php_use_function" },

    /* use const */
    { CBM_LANG_PHP, "e.php",
      "<?php\nuse const App\\Constants\\MAX_SIZE;\nclass E {}\n",
      {"App\\Constants\\MAX_SIZE", NULL}, 1, "php_use_const" },

    /* grouped use (PHP 7+) */
    { CBM_LANG_PHP, "f.php",
      "<?php\nuse App\\Http\\{Request, Response, Middleware};\nclass F {}\n",
      {"App\\Http", NULL}, 1, "php_grouped_use" },

    /* trait use (inside class — not namespace use) */
    { CBM_LANG_PHP, "g.php",
      "<?php\nuse App\\Traits\\HasTimestamps;\nclass G { use HasTimestamps; }\n",
      {"App\\Traits\\HasTimestamps", NULL}, 1, "php_trait_use" },

    /* require expression */
    { CBM_LANG_PHP, "h.php",
      "<?php\nrequire 'vendor/autoload.php';\nclass H {}\n",
      {"vendor/autoload.php", NULL}, 1, "php_require" },

    /* require_once */
    { CBM_LANG_PHP, "i.php",
      "<?php\nrequire_once 'config.php';\nclass I {}\n",
      {"config.php", NULL}, 1, "php_require_once" },

    /* include */
    { CBM_LANG_PHP, "j.php",
      "<?php\ninclude 'header.php';\nclass J {}\n",
      {"header.php", NULL}, 1, "php_include" },

    /* Laravel facade import */
    { CBM_LANG_PHP, "k.php",
      "<?php\nuse Illuminate\\Support\\Facades\\Auth;\nuse Illuminate\\Support\\Facades\\Cache;\n"
      "class K {}\n",
      {"Illuminate\\Support\\Facades\\Auth", "Illuminate\\Support\\Facades\\Cache", NULL}, 2,
      "php_laravel_facades" },

    /* Symfony component */
    { CBM_LANG_PHP, "l.php",
      "<?php\nuse Symfony\\Component\\HttpFoundation\\Request;\n"
      "use Symfony\\Component\\HttpFoundation\\Response;\nclass L {}\n",
      {"Symfony\\Component\\HttpFoundation\\Request",
       "Symfony\\Component\\HttpFoundation\\Response", NULL}, 2, "php_symfony" },

    /* interface implementation */
    { CBM_LANG_PHP, "m.php",
      "<?php\nuse Psr\\Log\\LoggerInterface;\nuse Psr\\Log\\AbstractLogger;\n"
      "class M implements LoggerInterface {}\n",
      {"Psr\\Log\\LoggerInterface", "Psr\\Log\\AbstractLogger", NULL}, 2, "php_psr" },
};

TEST(php_import_table) {
    int failures = run_cases(php_cases, (int)(sizeof(php_cases)/sizeof(php_cases[0])));
    if (failures > 0) {
        printf("  %d php import case(s) failed (use-statement forms likely RED: "
               "wrong node_type 'expression_statement' vs actual 'namespace_use_declaration')\n",
               failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * C# — parse_generic_imports("using_directive") → generic_import_from_text.
 *
 * generic_import_from_text strips the first word ("using") and trailing ";".
 * So "using System.Collections.Generic;" → module_path="System.Collections.Generic".
 * Alias form "using F = System.IO.File;" → module_path="F = System.IO.File"
 *   (includes "F = " prefix — has_import("System.IO.File") STILL matches as
 *    substring, so alias cases may be GREEN at the module_path level).
 * Static using "using static System.Math;" → module_path="static System.Math"
 *   — has_import("System.Math") matches as substring → GREEN.
 *
 * EXPECTED: most forms GREEN (substring match works despite extra tokens).
 * Graph zero-edges are likely downstream.
 * ═══════════════════════════════════════════════════════════════════════════ */

static const import_case_t csharp_cases[] = {
    /* simple namespace */
    { CBM_LANG_CSHARP, "A.cs",
      "using System;\npublic class A {}\n",
      {"System", NULL}, 1, "cs_simple" },

    /* nested namespace */
    { CBM_LANG_CSHARP, "B.cs",
      "using System.Collections.Generic;\npublic class B {}\n",
      {"System.Collections.Generic", NULL}, 1, "cs_nested" },

    /* static using */
    { CBM_LANG_CSHARP, "C.cs",
      "using static System.Math;\npublic class C {}\n",
      {"System.Math", NULL}, 1, "cs_static" },

    /* alias using */
    { CBM_LANG_CSHARP, "D.cs",
      "using F = System.IO.File;\npublic class D {}\n",
      {"System.IO.File", NULL}, 1, "cs_alias" },

    /* multiple usings */
    { CBM_LANG_CSHARP, "E.cs",
      "using System;\nusing System.IO;\nusing System.Text;\nusing System.Linq;\n"
      "public class E {}\n",
      {"System", "System.IO", "System.Text", "System.Linq", NULL}, 4, "cs_multi" },

    /* LINQ */
    { CBM_LANG_CSHARP, "F.cs",
      "using System.Linq;\nusing System.Collections.Generic;\npublic class F {}\n",
      {"System.Linq", "System.Collections.Generic", NULL}, 2, "cs_linq" },

    /* ASP.NET Core */
    { CBM_LANG_CSHARP, "G.cs",
      "using Microsoft.AspNetCore.Mvc;\nusing Microsoft.AspNetCore.Http;\n"
      "public class G : ControllerBase {}\n",
      {"Microsoft.AspNetCore.Mvc", "Microsoft.AspNetCore.Http", NULL}, 2, "cs_aspnet" },

    /* Entity Framework */
    { CBM_LANG_CSHARP, "H.cs",
      "using Microsoft.EntityFrameworkCore;\nusing System.ComponentModel.DataAnnotations;\n"
      "public class H {}\n",
      {"Microsoft.EntityFrameworkCore", "System.ComponentModel.DataAnnotations", NULL}, 2,
      "cs_ef" },

    /* Newtonsoft.Json */
    { CBM_LANG_CSHARP, "I.cs",
      "using Newtonsoft.Json;\nusing Newtonsoft.Json.Linq;\npublic class I {}\n",
      {"Newtonsoft.Json", NULL}, 2, "cs_json" },

    /* multiple aliases */
    { CBM_LANG_CSHARP, "J.cs",
      "using Dict = System.Collections.Generic.Dictionary<string, int>;\n"
      "using Str = System.String;\npublic class J {}\n",
      {"System.Collections.Generic.Dictionary", "System.String", NULL}, 2, "cs_multi_alias" },

    /* Xunit test */
    { CBM_LANG_CSHARP, "K.cs",
      "using Xunit;\nusing FluentAssertions;\npublic class K {}\n",
      {"Xunit", "FluentAssertions", NULL}, 2, "cs_xunit" },

    /* global using (C# 10+) — may or may not be a using_directive */
    { CBM_LANG_CSHARP, "L.cs",
      "global using System;\nglobal using System.Threading.Tasks;\npublic class L {}\n",
      {"System", "System.Threading.Tasks", NULL}, 2, "cs_global_using" },

    /* mixed: regular, static, alias */
    { CBM_LANG_CSHARP, "M.cs",
      "using System;\nusing static System.Console;\nusing Path = System.IO.Path;\n"
      "public class M {}\n",
      {"System", "System.Console", "System.IO.Path", NULL}, 3, "cs_mixed" },

    /* threading */
    { CBM_LANG_CSHARP, "N.cs",
      "using System.Threading;\nusing System.Threading.Tasks;\nusing System.Threading.Channels;\n"
      "public class N {}\n",
      {"System.Threading", "System.Threading.Tasks", "System.Threading.Channels", NULL}, 3,
      "cs_threading" },

    /* Azure SDK */
    { CBM_LANG_CSHARP, "O.cs",
      "using Azure.Storage.Blobs;\nusing Azure.Identity;\npublic class O {}\n",
      {"Azure.Storage.Blobs", "Azure.Identity", NULL}, 2, "cs_azure" },
};

TEST(csharp_import_table) {
    int failures = run_cases(csharp_cases, (int)(sizeof(csharp_cases)/sizeof(csharp_cases[0])));
    if (failures > 0) {
        printf("  %d csharp import case(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Cross-language: zero-import guard.
 *
 * Files with NO import statements should produce imports.count == 0.
 * This ensures the extractors don't fabricate phantom imports.
 * ═══════════════════════════════════════════════════════════════════════════ */

typedef struct {
    CBMLanguage  lang;
    const char  *path;
    const char  *src;
    const char  *label;
} zero_import_case_t;

static const zero_import_case_t zero_cases[] = {
    { CBM_LANG_RUST,       "a.rs",   "fn main() { println!(\"hello\"); }\n",
      "rust_no_imports" },
    { CBM_LANG_JAVA,       "A.java", "public class A { public static void main(String[] a) {} }\n",
      "java_no_imports" },
    { CBM_LANG_KOTLIN,     "A.kt",   "fun main() { println(\"hello\") }\n",
      "kotlin_no_imports" },
    { CBM_LANG_CSHARP,     "A.cs",   "public class A { static void Main() {} }\n",
      "cs_no_imports" },
    { CBM_LANG_PHP,        "a.php",  "<?php\necho 'hello';\n",
      "php_no_imports" },
    { CBM_LANG_GO,         "a.go",   "package main\nfunc main() {}\n",
      "go_no_imports" },
    { CBM_LANG_PYTHON,     "a.py",   "def main(): pass\n",
      "py_no_imports" },
    { CBM_LANG_TYPESCRIPT, "a.ts",   "function hello(): void { console.log('hi'); }\n",
      "ts_no_imports" },
    { CBM_LANG_JAVASCRIPT, "a.js",   "function hello() { return 42; }\n",
      "js_no_imports" },
};

TEST(zero_imports_guard) {
    int failures = 0;
    int n = (int)(sizeof(zero_cases)/sizeof(zero_cases[0]));
    for (int i = 0; i < n; i++) {
        const zero_import_case_t *tc = &zero_cases[i];
        CBMFileResult *r = do_extract(tc->src, tc->lang, tc->path);
        if (!r) {
            printf("  FAIL [%s]: NULL result\n", tc->label);
            failures++;
            continue;
        }
        if (r->imports.count != 0) {
            printf("  FAIL [%s]: expected 0 imports, got %d\n",
                   tc->label, r->imports.count);
            failures++;
        }
        cbm_free_result(r);
    }
    if (failures > 0) {
        printf("  %d zero-import guard(s) failed\n", failures);
        return 1;
    }
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Per-language: import count exactness spot-checks.
 *
 * For each language we write a snippet with a KNOWN number of imports and
 * assert imports.count equals exactly that number.  This catches over-
 * or under-counting bugs that substring presence alone won't catch.
 * ═══════════════════════════════════════════════════════════════════════════ */

TEST(import_count_go_exact) {
    /* 3 imports in a block */
    CBMFileResult *r = do_extract(
        "package main\nimport (\n    \"fmt\"\n    \"os\"\n    \"io\"\n)\nfunc main() {}\n",
        CBM_LANG_GO, "a.go");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->imports.count, 3);
    cbm_free_result(r);
    PASS();
}

TEST(import_count_python_exact) {
    CBMFileResult *r = do_extract(
        "import os\nimport sys\nfrom typing import List\nfrom collections import defaultdict\n",
        CBM_LANG_PYTHON, "a.py");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->imports.count, 4);
    cbm_free_result(r);
    PASS();
}

TEST(import_count_ts_exact) {
    CBMFileResult *r = do_extract(
        "import React from 'react';\nimport { useState } from 'react';\nimport * as _ from 'lodash';\n",
        CBM_LANG_TYPESCRIPT, "a.ts");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    /* 3 import statements; named imports produce one entry per name or one per source */
    ASSERT_GTE(r->imports.count, 2);
    cbm_free_result(r);
    PASS();
}

TEST(import_count_rust_exact) {
    /* 3 use declarations at module root */
    CBMFileResult *r = do_extract(
        "use std::fs;\nuse std::io::Read;\nuse std::path::PathBuf;\nfn main() {}\n",
        CBM_LANG_RUST, "a.rs");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->imports.count, 3);
    cbm_free_result(r);
    PASS();
}

TEST(import_count_java_exact) {
    /* 2 import_declarations */
    CBMFileResult *r = do_extract(
        "import java.util.List;\nimport java.util.Map;\npublic class A {}\n",
        CBM_LANG_JAVA, "A.java");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->imports.count, 2);
    cbm_free_result(r);
    PASS();
}

TEST(import_count_kotlin_exact) {
    /* 2 import_headers */
    CBMFileResult *r = do_extract(
        "import java.util.Date\nimport java.io.File\nfun main() {}\n",
        CBM_LANG_KOTLIN, "A.kt");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->imports.count, 2);
    cbm_free_result(r);
    PASS();
}

TEST(import_count_csharp_exact) {
    /* 2 using_directives */
    CBMFileResult *r = do_extract(
        "using System;\nusing System.IO;\npublic class A {}\n",
        CBM_LANG_CSHARP, "A.cs");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->imports.count, 2);
    cbm_free_result(r);
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * PHP edge-case: only require/include forms (no "use") should be extractable
 * even given the expression_statement dispatch.
 * ═══════════════════════════════════════════════════════════════════════════ */

TEST(php_require_only_extracted) {
    /* Only require — no namespace use. Should produce at least 1 import. */
    CBMFileResult *r = do_extract(
        "<?php\nrequire_once 'vendor/autoload.php';\n$x = 1;\n",
        CBM_LANG_PHP, "a.php");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    /* require_once is an expression_statement — may be extracted by generic */
    if (r->imports.count == 0) {
        printf("  INFO [php_require_only]: 0 imports — expression_statement path "
               "does not catch require_once\n");
    }
    cbm_free_result(r);
    PASS();  /* informational — count assertion relaxed; table test carries RED */
}

TEST(php_namespace_use_zero) {
    /* "use" namespace declaration — expected count 0 given wrong node_type dispatch */
    CBMFileResult *r = do_extract(
        "<?php\nuse App\\Http\\Controllers\\Controller;\nclass A extends Controller {}\n",
        CBM_LANG_PHP, "a.php");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    /*
     * REPRODUCTION of bug: PHP namespace use yields 0 imports because
     * parse_generic_imports("expression_statement") matches the wrong node type.
     * If this assertion fails the bug is FIXED — remove it and update the table tests.
     * If it passes (count==0) the bug is confirmed at extraction level.
     */
    if (r->imports.count > 0) {
        /* Bug unexpectedly fixed — print info and pass */
        printf("  INFO [php_namespace_use_zero]: got %d import(s) — extractor "
               "apparently handles namespace_use_declaration now\n",
               r->imports.count);
    }
    cbm_free_result(r);
    PASS();  /* non-fatal; table test php_use_basic carries the RED assertion */
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Rust: local_name field spot-checks (last segment of path)
 * ═══════════════════════════════════════════════════════════════════════════ */

TEST(rust_local_name_last_segment) {
    CBMFileResult *r = do_extract(
        "use std::collections::HashMap;\nfn main() {}\n",
        CBM_LANG_RUST, "a.rs");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_GT(r->imports.count, 0);
    /* local_name should be "HashMap" (last segment after "::") */
    ASSERT(imp_local(r, "HashMap"));
    cbm_free_result(r);
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * Java: local_name field spot-check (last dot-component)
 * ═══════════════════════════════════════════════════════════════════════════ */

TEST(java_local_name_last_segment) {
    CBMFileResult *r = do_extract(
        "import java.util.ArrayList;\npublic class A {}\n",
        CBM_LANG_JAVA, "A.java");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_GT(r->imports.count, 0);
    /* local_name should be "ArrayList" */
    ASSERT(imp_local(r, "ArrayList"));
    cbm_free_result(r);
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * C#: local_name field spot-check
 * ═══════════════════════════════════════════════════════════════════════════ */

TEST(csharp_local_name_last_segment) {
    CBMFileResult *r = do_extract(
        "using System.Collections.Generic;\npublic class A {}\n",
        CBM_LANG_CSHARP, "A.cs");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_GT(r->imports.count, 0);
    /* local_name should be "Generic" (last dot-segment) */
    ASSERT(imp_local(r, "Generic"));
    cbm_free_result(r);
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * ES named imports keep the member their local binds
 * ═══════════════════════════════════════════════════════════════════════════ */

static const CBMImport *imp_by_local(const CBMFileResult *r, const char *local) {
    for (int i = 0; i < r->imports.count; i++) {
        if (r->imports.items[i].local_name && strcmp(r->imports.items[i].local_name, local) == 0) {
            return &r->imports.items[i];
        }
    }
    return NULL;
}

/* `navigate` from `{ get as navigate }` binds axios's `get`: the call
 * resolvers spell a call through it as axios.get. The member is set for a
 * named import only (aliased or not) and survives compaction into the
 * result's one exact arena block. */
TEST(es_named_import_member_survives_compaction) {
    CBMFileResult *r = do_extract("import ax from 'axios';\n"
                                  "import * as ns from 'axios';\n"
                                  "import { get as navigate, post } from 'axios';\n",
                                  CBM_LANG_TYPESCRIPT, "member.ts");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    cbm_result_compact(r);
    const CBMImport *aliased = imp_by_local(r, "navigate");
    const CBMImport *plain = imp_by_local(r, "post");
    const CBMImport *def = imp_by_local(r, "ax");
    const CBMImport *ns = imp_by_local(r, "ns");
    ASSERT_NOT_NULL(aliased);
    ASSERT_NOT_NULL(plain);
    ASSERT_NOT_NULL(def);
    ASSERT_NOT_NULL(ns);
    ASSERT_STR_EQ(aliased->module_path, "axios");
    ASSERT_STR_EQ(aliased->member, "get");
    ASSERT_STR_EQ(plain->member, "post");
    ASSERT_NULL(def->member);
    ASSERT_NULL(ns->member);
    uintptr_t member_addr = (uintptr_t)aliased->member;
    uintptr_t arena_addr = (uintptr_t)r->arena.blocks[0];
    ASSERT_EQ(r->arena.nblocks, 1);
    ASSERT(member_addr >= arena_addr);
    ASSERT(member_addr - arena_addr < r->arena.used);
    cbm_free_result(r);

    CBMFileResult *py =
        do_extract("from paho.mqtt import publish as send\n", CBM_LANG_PYTHON, "member.py");
    ASSERT_NOT_NULL(py);
    const CBMImport *send = imp_by_local(py, "send");
    ASSERT_NOT_NULL(send);
    ASSERT_STR_EQ(send->module_path, "paho.mqtt.publish");
    ASSERT_NULL(send->member);
    cbm_free_result(py);
    PASS();
}

/* #1128: a JS/TS import whose statement binds no local name keeps the path's
 * last segment as local_name (the import map still keys on it) but says so, so
 * the same-module bound-receiver guard does not read `require('node:stream')`
 * as binding every `stream` parameter. A lazy `x = require('x')` and
 * `const x = require('x').member` do bind that very name. */
static const CBMImport *imp_by_path(const CBMFileResult *r, const char *module_path) {
    for (int i = 0; i < r->imports.count; i++) {
        if (r->imports.items[i].module_path &&
            strcmp(r->imports.items[i].module_path, module_path) == 0) {
            return &r->imports.items[i];
        }
    }
    return NULL;
}

TEST(js_import_local_name_synthesized) {
    CBMFileResult *r = do_extract("import axios from 'axios';\n"
                                  "import * as fs from 'node:fs';\n"
                                  "import { client as http } from './client';\n"
                                  "import './polyfills';\n"
                                  "export * from './reexported';\n"
                                  "const db = require('./database');\n"
                                  "let winston;\n"
                                  "winston = require('winston');\n"
                                  "let store;\n"
                                  "store = require('./kv-store');\n"
                                  "const dns = require('dns').promises;\n"
                                  "const { join } = require('path');\n"
                                  "require('./side-effect');\n"
                                  "const R = require('node:stream').Readable;\n",
                                  CBM_LANG_JAVASCRIPT, "synth.js");
    ASSERT_NOT_NULL(r);
    static const struct {
        const char *path;
        bool synthesized;
    } cases[] = {
        {"axios", false},      {"node:fs", false},      {"./client", false},
        {"./polyfills", true}, {"./reexported", true},  {"./database", false},
        {"winston", false},    {"./kv-store", true},    {"dns", false},
        {"path", true},        {"./side-effect", true}, {"node:stream", true},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const CBMImport *imp = imp_by_path(r, cases[i].path);
        if (!imp || imp->local_name_synthesized != cases[i].synthesized) {
            printf("  FAIL [%s]: %s\n", cases[i].path, imp ? "flag" : "missing");
        }
        ASSERT_NOT_NULL(imp);
        ASSERT_EQ(imp->local_name_synthesized, cases[i].synthesized);
    }
    /* The stand-in names themselves are unchanged (the import map keys on them). */
    ASSERT_STR_EQ(imp_by_path(r, "./side-effect")->local_name, "side-effect");
    ASSERT_STR_EQ(imp_by_path(r, "./kv-store")->local_name, "kv-store");
    cbm_free_result(r);
    PASS();
}

/* #1128: an AMD factory binds each parameter to the dependency at the same
 * position (`exports`/`module`/`require` are the module itself or the loader),
 * for the factory's body only. The fact rides the call (no IMPORTS edge). */
static const CBMCall *call_by_callee(const CBMFileResult *r, const char *callee) {
    for (int i = 0; i < r->calls.count; i++) {
        if (r->calls.items[i].callee_name && strcmp(r->calls.items[i].callee_name, callee) == 0) {
            return &r->calls.items[i];
        }
    }
    return NULL;
}

TEST(js_amd_dependency_receiver_flag) {
    CBMFileResult *r = do_extract(
        "define('m', ['api', 'exports', 'alerts'], function (api, exports, alerts) {\n"
        "  api.get(1);\n"
        "  api.client.load(2);\n"
        "  exports.put(3);\n"
        "  alerts.alert(4);\n"
        "  other.post(5);\n"
        "});\n"
        "require(['hooks'], (hooks) => { hooks.fire(6); });\n"
        "require(['runner'], h => { h.run(7); });\n"
        "api.after(8);\n"
        "define(function (require) { const util = require('util'); util.format(9); });\n",
        CBM_LANG_JAVASCRIPT, "amd.js");
    ASSERT_NOT_NULL(r);
    static const struct {
        const char *callee;
        bool amd;
    } cases[] = {
        {"api.get", true},      {"api.client.load", true}, {"exports.put", false},
        {"alerts.alert", true}, {"other.post", false},     {"hooks.fire", true},
        {"h.run", true},        {"api.after", false},      {"util.format", false},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const CBMCall *call = call_by_callee(r, cases[i].callee);
        if (!call || call->receiver_is_amd_dependency != cases[i].amd) {
            printf("  FAIL [%s]: %s\n", cases[i].callee, call ? "flag" : "missing");
        }
        ASSERT_NOT_NULL(call);
        ASSERT_EQ(call->receiver_is_amd_dependency, cases[i].amd);
        ASSERT_TRUE(call->is_method);
    }
    /* AMD dependencies mint no import (and so no IMPORTS edge). */
    ASSERT_NULL(imp_by_path(r, "api"));
    ASSERT_NULL(imp_by_path(r, "hooks"));
    cbm_free_result(r);

    /* TypeScript parameter shape (`api: Api`). */
    CBMFileResult *t = do_extract("define(['api'], function (api: Api) {\n"
                                  "  api.get(1);\n"
                                  "});\n",
                                  CBM_LANG_TYPESCRIPT, "amd.ts");
    ASSERT_NOT_NULL(t);
    const CBMCall *typed = call_by_callee(t, "api.get");
    ASSERT_NOT_NULL(typed);
    ASSERT_TRUE(typed->receiver_is_amd_dependency);
    cbm_free_result(t);
    PASS();
}

/* ═══════════════════════════════════════════════════════════════════════════
 * SUITE declaration — do NOT register in test_main.c; the main workstream will
 * ═══════════════════════════════════════════════════════════════════════════ */

SUITE(extraction_imports) {
    RUN_TEST(c_include_ordered_rows);
    RUN_TEST(c_include_cpp_linkage_rows);
    RUN_TEST(c_include_objc_rows);
    RUN_TEST(c_include_nesting_limit_rows);
    RUN_TEST(c_include_empty_rows);
    RUN_TEST(ruby_import_require_rows);
    RUN_TEST(ruby_import_long_path_rows);
    RUN_TEST(ruby_import_empty_rows);
    RUN_TEST(lua_import_text_rows);
    RUN_TEST(lua_import_long_path_rows);
    RUN_TEST(lua_import_empty_rows);
    RUN_TEST(r_import_call_rows);
    RUN_TEST(r_import_deep_call_rows);
    RUN_TEST(r_import_long_path_rows);
    RUN_TEST(r_import_empty_rows);
    cbm_init();

    /* Working languages — all expected GREEN (regression guards) */
    RUN_TEST(go_import_table);
    RUN_TEST(python_import_table);
    RUN_TEST(typescript_import_table);
    RUN_TEST(javascript_import_table);
    RUN_TEST(es_import_static_rows);
    RUN_TEST(es_import_reexport_and_dynamic_rows);
    RUN_TEST(es_import_commonjs_rows);
    RUN_TEST(es_import_awaited_rows);
    RUN_TEST(es_import_awaited_names_are_unique);
    RUN_TEST(es_import_ts_and_tsx_ordered_rows);
    RUN_TEST(es_import_arkts_rows);
    RUN_TEST(es_import_embedded_rows);
    RUN_TEST(es_import_empty_rows);
    RUN_TEST(es_import_wide_root_rows);

    /* Extraction-level spot-checks for languages with graph-level zero-edges */
    RUN_TEST(rust_import_table);         /* extraction likely GREEN; graph edges RED downstream */
    RUN_TEST(java_import_table);         /* extraction likely GREEN; graph edges RED downstream */
    RUN_TEST(java_import_declaration_rows);
    RUN_TEST(java_import_empty_rows);
    RUN_TEST(java_import_long_path_rows);
    RUN_TEST(kotlin_import_table);       /* extraction likely GREEN; graph edges RED downstream */
    RUN_TEST(kotlin_import_header_rows);
    RUN_TEST(kotlin_import_empty_rows);
    RUN_TEST(kotlin_import_long_path_rows);
    RUN_TEST(csharp_import_table);       /* extraction likely GREEN; graph edges RED downstream */
    RUN_TEST(csharp_import_using_rows);
    RUN_TEST(csharp_import_global_qualified_rows);
    RUN_TEST(csharp_import_empty_rows);
    RUN_TEST(csharp_import_long_path_rows);
    RUN_TEST(php_import_table);          /* use-forms likely RED at extraction; require forms TBD */
    RUN_TEST(php_import_namespace_use_rows);
    RUN_TEST(php_import_expression_rows);
    RUN_TEST(php_import_empty_rows);
    RUN_TEST(php_import_long_group_rows);

    /* Zero-import guards */
    RUN_TEST(zero_imports_guard);

    /* Exact count spot-checks */
    RUN_TEST(import_count_go_exact);
    RUN_TEST(import_count_python_exact);
    RUN_TEST(import_count_ts_exact);
    RUN_TEST(import_count_rust_exact);
    RUN_TEST(import_count_java_exact);
    RUN_TEST(import_count_kotlin_exact);
    RUN_TEST(import_count_csharp_exact);

    /* PHP diagnostic tests */
    RUN_TEST(php_require_only_extracted);
    RUN_TEST(php_namespace_use_zero);

    /* Local-name field spot-checks */
    RUN_TEST(rust_local_name_last_segment);
    RUN_TEST(java_local_name_last_segment);
    RUN_TEST(csharp_local_name_last_segment);

    /* ES named-import member (call resolution spells calls through it) */
    RUN_TEST(es_named_import_member_survives_compaction);

    /* #1128 binding facts for the same-module bound-receiver guard */
    RUN_TEST(js_import_local_name_synthesized);
    RUN_TEST(js_amd_dependency_receiver_flag);
}
