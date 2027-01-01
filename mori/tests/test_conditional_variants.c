/*
 * test_conditional_variants.c — one definition with mutually exclusive
 * variants is ONE identity in the graph, in every language.
 *
 * A variant is a second definition of the same name that only one build or
 * run ever sees: C-family #if/#else, C#/F# #if, Rust #[cfg], Swift #if,
 * Go build-tagged files, D version blocks, Erlang -ifdef, Haskell CPP,
 * Fortran .F90 preprocessing, Verilog `ifdef, Elixir/Python/Ruby/PHP
 * definitions under an `if`. C platform files (foo_win.c / foo_posix.c) are
 * the exception: each keeps its own node and path QN, so it is found by its
 * file, and they share a `variant_key` (cv_platform_check below).
 *
 * Every fixture defines `pick` twice — variant A calls `alpha`, variant B
 * calls `beta` — plus a `caller` that calls `pick`. The graph must hold:
 *   - exactly one node for `pick` (no per-variant twins, no condition text
 *     in its qualified name);
 *   - CALLS from that node to alpha AND beta (every variant's body counts);
 *   - a CALLS edge from caller to it;
 *   - its `variants` property listing every variant's span, so a change in
 *     any variant maps to the definition.
 * Fixtures avoid each language's unrelated extraction gaps (Ruby and Pascal
 * calls carry parentheses; Haskell calls are applications).
 */
#include "../src/foundation/compat.h"
#include "test_framework.h"
#include "test_helpers.h"
#include <foundation/compat_fs.h>
#include <mcp/mcp.h>
#include <pipeline/pipeline.h>
#include <pipeline/pipeline_internal.h>
#include <store/store.h>
#include <sqlite3.h>
#include "helpers.h" /* cbm_fqn_compute: the path-derived QN of a definition */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct {
    const char *name;
    const char *content;
} cv_file_t;

typedef struct {
    char tmpdir[256];
    char dbpath[1024];
    char *project;
    cbm_mcp_server_t *srv;
    cbm_store_t *store;
} cv_proj_t;

static bool cv_write(const char *root, const cv_file_t *file) {
    char path[700];
    snprintf(path, sizeof(path), "%s/%s", root, file->name);
    char *slash = strrchr(path, '/');
    if (slash && slash > path + strlen(root)) {
        *slash = '\0';
        cbm_mkdir_p(path, 0755);
        *slash = '/';
    }
    FILE *f = cbm_fopen(path, "wb");
    if (!f) {
        return false;
    }
    bool ok = fputs(file->content, f) >= 0;
    return fclose(f) == 0 && ok;
}

static bool cv_index(cv_proj_t *p, const cv_file_t *files, int count) {
    memset(p, 0, sizeof(*p));
    snprintf(p->tmpdir, sizeof(p->tmpdir), "%s", th_mktempdir("cbm-cv"));
    if (!p->tmpdir[0]) {
        return false;
    }
    for (int i = 0; i < count; i++) {
        if (!cv_write(p->tmpdir, &files[i])) {
            return false;
        }
    }
    p->project = cbm_project_name_from_path(p->tmpdir);
    if (!p->project) {
        return false;
    }
    /* Where the MCP server writes the project DB: CBM_CACHE_DIR, else the
     * per-user cache (same resolution as test_lang_contract.c). */
    char cache[700];
    const char *configured = getenv("CBM_CACHE_DIR");
    const char *home = getenv("HOME");
    if (configured && configured[0]) {
        snprintf(cache, sizeof(cache), "%s", configured);
    } else {
        snprintf(cache, sizeof(cache), "%s/.cache/mori", home ? home : "/tmp");
    }
    cbm_mkdir_p(cache, 0755);
    snprintf(p->dbpath, sizeof(p->dbpath), "%s/%s.db", cache, p->project);
    unlink(p->dbpath);
    p->srv = cbm_mcp_server_new(NULL);
    if (!p->srv) {
        return false;
    }
    char args[800];
    snprintf(args, sizeof(args), "{\"repo_path\":\"%s\"}", p->tmpdir);
    free(cbm_mcp_handle_tool(p->srv, "index_repository", args));
    p->store = cbm_store_open_path(p->dbpath);
    return p->store != NULL;
}

static void cv_cleanup(cv_proj_t *p) {
    if (p->store) {
        cbm_store_close(p->store);
    }
    if (p->srv) {
        cbm_mcp_server_free(p->srv);
    }
    if (p->dbpath[0]) {
        char side[1100];
        unlink(p->dbpath);
        snprintf(side, sizeof(side), "%s-wal", p->dbpath);
        unlink(side);
        snprintf(side, sizeof(side), "%s-shm", p->dbpath);
        unlink(side);
    }
    free(p->project);
    if (p->tmpdir[0]) {
        th_rmtree(p->tmpdir);
    }
    memset(p, 0, sizeof(*p));
}

/* One integer from SQL with text parameters; -1 on any query failure. */
static int cv_count(cv_proj_t *p, const char *sql, const char *a, const char *b) {
    sqlite3 *db = cbm_store_get_db(p->store);
    sqlite3_stmt *stmt = NULL;
    if (!db || sqlite3_prepare_v2(db, sql, -1, &stmt, NULL) != SQLITE_OK) {
        sqlite3_finalize(stmt);
        return -1;
    }
    int n = sqlite3_bind_parameter_count(stmt);
    const char *values[] = {p->project, a, b};
    for (int i = 0; i < n && i < 3; i++) {
        sqlite3_bind_text(stmt, i + 1, values[i], -1, SQLITE_TRANSIENT);
    }
    int count = sqlite3_step(stmt) == SQLITE_ROW ? sqlite3_column_int(stmt, 0) : -1;
    sqlite3_finalize(stmt);
    return count;
}

#define CV_DEF_LABELS "('Function','Method','Module','Class')"

typedef struct {
    int nodes;         /* distinct `pick` definitions */
    int clean_names;   /* of those, qualified names without condition text */
    int to_alpha;      /* CALLS pick -> alpha */
    int to_beta;       /* CALLS pick -> beta */
    int from_caller;   /* CALLS caller -> pick */
    int variant_spans; /* entries of pick's `variants` property */
} cv_result_t;

static cv_result_t cv_measure(cv_proj_t *p, const char *pick, const char *alpha, const char *beta,
                              const char *caller) {
    cv_result_t r;
    r.nodes = cv_count(p,
                       "SELECT COUNT(DISTINCT qualified_name) FROM nodes WHERE project=?1 "
                       "AND name=?2 AND label IN " CV_DEF_LABELS,
                       pick, NULL);
    r.clean_names = cv_count(
        p,
        "SELECT COUNT(*) FROM nodes WHERE project=?1 AND name=?2 AND label IN " CV_DEF_LABELS
        " AND qualified_name NOT GLOB '*[#[]()]*'",
        pick, NULL);
    const char *calls = "SELECT COUNT(*) FROM edges e JOIN nodes s ON s.id=e.source_id "
                        "JOIN nodes t ON t.id=e.target_id WHERE e.project=?1 AND e.type='CALLS' "
                        "AND s.name=?2 AND t.name=?3";
    r.to_alpha = cv_count(p, calls, pick, alpha);
    r.to_beta = cv_count(p, calls, pick, beta);
    r.from_caller = cv_count(p, calls, caller, pick);
    r.variant_spans =
        cv_count(p,
                 "SELECT COALESCE(MAX(json_array_length(properties,'$.variants')),0) "
                 "FROM nodes WHERE project=?1 AND name=?2 AND label IN " CV_DEF_LABELS,
                 pick, NULL);
    return r;
}

static int cv_expect(const char *lang, cv_result_t r) {
    bool ok = r.nodes == 1 && r.clean_names == 1 && r.to_alpha >= 1 && r.to_beta >= 1 &&
              r.from_caller >= 1 && r.variant_spans >= 2;
    if (!ok) {
        fprintf(
            stderr, "  [%s] nodes=%d clean=%d ->alpha=%d ->beta=%d caller->=%d variant_spans=%d\n",
            lang, r.nodes, r.clean_names, r.to_alpha, r.to_beta, r.from_caller, r.variant_spans);
    }
    return ok;
}

static int cv_run(const char *lang, const cv_file_t *files, int count, const char *pick,
                  const char *alpha, const char *beta, const char *caller) {
    cv_proj_t p;
    bool indexed = cv_index(&p, files, count);
    int ok = indexed && cv_expect(lang, cv_measure(&p, pick, alpha, beta, caller));
    if (!indexed) {
        fprintf(stderr, "  [%s] fixture could not be indexed\n", lang);
    }
    cv_cleanup(&p);
    return ok;
}

#define CV_ONE(lang, path, src)                                                  \
    do {                                                                         \
        static const cv_file_t files_[] = {{path, src}};                         \
        ASSERT_TRUE(cv_run(lang, files_, 1, "pick", "alpha", "beta", "caller")); \
    } while (0)

TEST(cv_c_preprocessor) {
    CV_ONE("c", "pick.c",
           "void alpha(void) {}\nvoid beta(void) {}\n#ifdef _WIN32\nvoid pick(void) { alpha(); }\n"
           "#else\nvoid pick(void) { beta(); }\n#endif\nvoid caller(void) { pick(); }\n");
    PASS();
}

TEST(cv_cpp_elif) {
    CV_ONE(
        "cpp", "pick.cpp",
        "void alpha() {}\nvoid beta() {}\n#if defined(_WIN32)\nvoid pick() { alpha(); }\n"
        "#elif defined(__linux__)\nvoid pick() { beta(); }\n#endif\nvoid caller() { pick(); }\n");
    PASS();
}

TEST(cv_cpp_class_members) {
    CV_ONE("cpp_member", "pick.cpp",
           "struct P {\n  void alpha() {}\n  void beta() {}\n#ifdef _WIN32\n  void pick() { "
           "alpha(); }\n"
           "#else\n  void pick() { beta(); }\n#endif\n  void caller() { pick(); }\n};\n");
    PASS();
}

TEST(cv_objc_methods) {
    CV_ONE("objc", "P.m",
           "@implementation P\n- (void)alpha {}\n- (void)beta {}\n#if TARGET_OS_IPHONE\n"
           "- (void)pick { alpha(); }\n#else\n- (void)pick { beta(); }\n#endif\n"
           "- (void)caller { pick(); }\n@end\nvoid alpha(void) {}\nvoid beta(void) {}\n"
           "void pick(void);\n");
    PASS();
}

TEST(cv_cuda) {
    CV_ONE(
        "cuda", "pick.cu",
        "__device__ void alpha() {}\n__device__ void beta() {}\n#ifdef USE_FAST\n"
        "__device__ void pick() { alpha(); }\n#else\n__device__ void pick() { beta(); }\n#endif\n"
        "__device__ void caller() { pick(); }\n");
    PASS();
}

TEST(cv_csharp_class_members) {
    static const cv_file_t files[] = {
        {"Picker.cs", "class Picker {\n  static void Alpha() {}\n  static void Beta() {}\n"
                      "#if WINDOWS\n  static void Pick() { Alpha(); }\n#else\n"
                      "  static void Pick() { Beta(); }\n#endif\n"
                      "  static void Caller() { Pick(); }\n}\n"}};
    ASSERT_TRUE(cv_run("csharp", files, 1, "Pick", "Alpha", "Beta", "Caller"));
    PASS();
}

TEST(cv_fsharp) {
    CV_ONE("fsharp", "Pick.fs",
           "module Pick\nlet alpha () = ()\nlet beta () = ()\n#if WINDOWS\nlet pick () = alpha ()\n"
           "#else\nlet pick () = beta ()\n#endif\nlet caller () = pick ()\n");
    PASS();
}

TEST(cv_rust_cfg_free_functions) {
    static const cv_file_t files[] = {
        {"Cargo.toml", "[package]\nname = \"cv\"\nversion = \"0.1.0\"\n"},
        {"src/lib.rs", "fn alpha() {}\nfn beta() {}\n#[cfg(windows)]\nfn pick() { alpha(); }\n"
                       "#[cfg(not(windows))]\nfn pick() { beta(); }\nfn caller() { pick(); }\n"}};
    ASSERT_TRUE(cv_run("rust", files, 2, "pick", "alpha", "beta", "caller"));
    PASS();
}

TEST(cv_rust_cfg_methods) {
    static const cv_file_t files[] = {
        {"Cargo.toml", "[package]\nname = \"cv\"\nversion = \"0.1.0\"\n"},
        {"src/lib.rs",
         "struct P;\nfn alpha() {}\nfn beta() {}\nimpl P {\n    #[cfg(target_os = \"linux\")]\n"
         "    fn pick(&self) { alpha(); }\n    #[cfg(not(target_os = \"linux\"))]\n"
         "    fn pick(&self) { beta(); }\n    fn caller(&self) { self.pick(); }\n}\n"}};
    ASSERT_TRUE(cv_run("rust_impl", files, 2, "pick", "alpha", "beta", "caller"));
    PASS();
}

TEST(cv_go_build_tag_files) {
    static const cv_file_t files[] = {
        {"go.mod", "module example.com/cv\n\ngo 1.22\n"},
        {"pick/pick_windows.go", "//go:build windows\npackage pick\n\nfunc Pick() { alpha() }\n"},
        {"pick/pick_posix.go", "//go:build !windows\npackage pick\n\nfunc Pick() { beta() }\n"},
        {"pick/common.go",
         "package pick\n\nfunc alpha() {}\nfunc beta() {}\nfunc Caller() { Pick() }\n"}};
    ASSERT_TRUE(cv_run("go", files, 4, "Pick", "alpha", "beta", "Caller"));
    PASS();
}

TEST(cv_swift) {
    CV_ONE("swift", "pick.swift",
           "func alpha() {}\nfunc beta() {}\n#if os(Windows)\nfunc pick() { alpha() }\n#else\n"
           "func pick() { beta() }\n#endif\nfunc caller() { pick() }\n");
    PASS();
}

TEST(cv_python_if) {
    CV_ONE("python", "pick.py",
           "import sys\ndef alpha(): pass\ndef beta(): pass\nif sys.platform == \"win32\":\n"
           "    def pick():\n        alpha()\nelse:\n    def pick():\n        beta()\n"
           "def caller():\n    pick()\n");
    PASS();
}

TEST(cv_ruby_if) {
    CV_ONE(
        "ruby", "pick.rb",
        "def alpha(); end\ndef beta(); end\nif RUBY_PLATFORM =~ /mswin/\n  def pick\n    alpha()\n"
        "  end\nelse\n  def pick\n    beta()\n  end\nend\ndef caller\n  pick()\nend\n");
    PASS();
}

TEST(cv_php_if) {
    CV_ONE("php", "pick.php",
           "<?php\nfunction alpha() {}\nfunction beta() {}\nif (PHP_OS_FAMILY === 'Windows') {\n"
           "    function pick() { alpha(); }\n} else {\n    function pick() { beta(); }\n}\n"
           "function caller() { pick(); }\n");
    PASS();
}

TEST(cv_d_version) {
    CV_ONE("d", "pick.d",
           "void alpha() {}\nvoid beta() {}\nversion (Windows) {\n    void pick() { alpha(); }\n"
           "} else {\n    void pick() { beta(); }\n}\nvoid caller() { pick(); }\n");
    PASS();
}

TEST(cv_erlang_ifdef) {
    CV_ONE("erlang", "pick.erl",
           "-module(pick).\n-export([caller/0]).\nalpha() -> ok.\nbeta() -> ok.\n-ifdef(WINDOWS).\n"
           "pick() -> alpha().\n-else.\npick() -> beta().\n-endif.\ncaller() -> pick().\n");
    PASS();
}

TEST(cv_haskell_cpp) {
    CV_ONE("haskell", "Pick.hs",
           "{-# LANGUAGE CPP #-}\nmodule Pick where\nalpha :: Int -> Int\nalpha x = x\n"
           "beta :: Int -> Int\nbeta x = x\n#if defined(mingw32_HOST_OS)\npick :: Int -> Int\n"
           "pick x = alpha x\n#else\npick :: Int -> Int\npick x = beta x\n#endif\n"
           "caller :: Int -> Int\ncaller x = pick x\n");
    PASS();
}

/* The first branch calls neither target: alpha is reached only through the
 * #elif branch, beta only through the nested group's # else inside #else. */
TEST(cv_haskell_cpp_elif_nested) {
    CV_ONE("haskell", "Pick.hs",
           "{-# LANGUAGE CPP #-}\nmodule Pick where\nalpha :: Int -> Int\nalpha x = x\n"
           "beta :: Int -> Int\nbeta x = x\n#if defined(mingw32_HOST_OS)\npick :: Int -> Int\n"
           "pick x = x\n#elif defined(darwin_HOST_OS)\npick :: Int -> Int\npick x = alpha x\n"
           "#else\n# if WORD_SIZE_IN_BITS == 64\npick :: Int -> Int\npick x = x\n# else\n"
           "pick :: Int -> Int\npick x = beta x\n# endif\n#endif\n"
           "caller :: Int -> Int\ncaller x = pick x\n");
    PASS();
}

TEST(cv_fortran_preprocessed) {
    CV_ONE("fortran", "pick.F90",
           "module pickmod\ncontains\n  subroutine alpha()\n  end subroutine alpha\n"
           "  subroutine beta()\n  end subroutine beta\n#ifdef WINDOWS\n  subroutine pick()\n"
           "    call alpha()\n  end subroutine pick\n#else\n  subroutine pick()\n    call beta()\n"
           "  end subroutine pick\n#endif\n  subroutine caller()\n    call pick()\n"
           "  end subroutine caller\nend module pickmod\n");
    PASS();
}

TEST(cv_pascal_ifdef) {
    CV_ONE("pascal", "pick.pas",
           "unit pick;\ninterface\nprocedure caller;\nimplementation\nprocedure alpha; begin end;\n"
           "procedure beta; begin end;\n{$IFDEF WINDOWS}\nprocedure pick; begin alpha(); end;\n"
           "{$ELSE}\nprocedure pick; begin beta(); end;\n{$ENDIF}\n"
           "procedure caller; begin pick(); end;\nend.\n");
    PASS();
}

TEST(cv_julia_static_if) {
    CV_ONE("julia", "pick.jl",
           "alpha() = nothing\nbeta() = nothing\n@static if Sys.iswindows()\n    pick() = alpha()\n"
           "else\n    pick() = beta()\nend\ncaller() = pick()\n");
    PASS();
}

TEST(cv_elixir_compile_time_if) {
    CV_ONE("elixir", "pick.ex",
           "defmodule Pick do\n  def alpha, do: :ok\n  def beta, do: :ok\n"
           "  if Code.ensure_loaded?(:win32) do\n    def pick, do: alpha()\n  else\n"
           "    def pick, do: beta()\n  end\n  def caller, do: pick()\nend\n");
    PASS();
}

/* A multi-clause function under a compile-time `if`. Each branch's clauses
 * fold into one definition spanning them (the clause fold), and the two
 * branches stay two variants of one identity: exactly the spans 5-6 and 8-9,
 * neither one span per clause (no fold) nor one span over both branches (a
 * fold across the branch boundary). */
TEST(cv_elixir_multi_clause_under_if) {
    static const cv_file_t files[] = {{"pick.ex", "defmodule Pick do\n"                   /* 1 */
                                                  "  def alpha(_), do: :ok\n"             /* 2 */
                                                  "  def beta(_), do: :ok\n"              /* 3 */
                                                  "  if Code.ensure_loaded?(:win32) do\n" /* 4 */
                                                  "    def pick(0), do: alpha(0)\n"       /* 5 */
                                                  "    def pick(n), do: alpha(n)\n"       /* 6 */
                                                  "  else\n"                              /* 7 */
                                                  "    def pick(0), do: beta(0)\n"        /* 8 */
                                                  "    def pick(n), do: beta(n)\n"        /* 9 */
                                                  "  end\n"                               /* 10 */
                                                  "  def caller, do: pick(1)\n"           /* 11 */
                                                  "end\n"}};                              /* 12 */
    cv_proj_t p;
    ASSERT_TRUE(cv_index(&p, files, 1));
    cv_result_t r = cv_measure(&p, "pick", "alpha", "beta", "caller");
    const char *span_do =
        "SELECT COUNT(*) FROM nodes n, json_each(n.properties,'$.variants') v "
        "WHERE n.project=?1 AND n.name=?2 AND n.label IN " CV_DEF_LABELS
        " AND json_extract(v.value,'$.start_line')=5 AND json_extract(v.value,'$.end_line')=6";
    const char *span_else =
        "SELECT COUNT(*) FROM nodes n, json_each(n.properties,'$.variants') v "
        "WHERE n.project=?1 AND n.name=?2 AND n.label IN " CV_DEF_LABELS
        " AND json_extract(v.value,'$.start_line')=8 AND json_extract(v.value,'$.end_line')=9";
    int do_spans = cv_count(&p, span_do, "pick", NULL);
    int else_spans = cv_count(&p, span_else, "pick", NULL);
    cv_cleanup(&p);
    ASSERT_TRUE(cv_expect("elixir_multi_clause", r));
    ASSERT_EQ(r.variant_spans, 2);
    ASSERT_EQ(do_spans, 1);
    ASSERT_EQ(else_spans, 1);
    PASS();
}

/* Verilog: the identity only. Module instantiation produces no CALLS edge in
 * this graph even without any `ifdef (a general Verilog gap, not a variant
 * one), so the body and caller edges are not this suite's to assert. */
TEST(cv_verilog_ifdef) {
    static const cv_file_t files[] = {
        {"pick.sv", "`ifdef FAST\nmodule pick(input a); alpha u(); endmodule\n`else\n"
                    "module pick(input a); beta u(); endmodule\n`endif\nmodule alpha(); endmodule\n"
                    "module beta(); endmodule\nmodule caller(); pick p(.a(1'b0)); endmodule\n"}};
    cv_proj_t p;
    ASSERT_TRUE(cv_index(&p, files, 1));
    cv_result_t r = cv_measure(&p, "pick", "alpha", "beta", "caller");
    cv_cleanup(&p);
    ASSERT_EQ(r.nodes, 1);
    ASSERT_EQ(r.clean_names, 1);
    ASSERT_GTE(r.variant_spans, 2);
    PASS();
}

/* One text value from SQL with text parameters (as cv_count); false when the
 * query fails or returns no row or NULL. */
static bool cv_text(cv_proj_t *p, const char *sql, const char *a, const char *b, char *out,
                    size_t n) {
    sqlite3 *db = cbm_store_get_db(p->store);
    sqlite3_stmt *stmt = NULL;
    out[0] = '\0';
    if (!db || sqlite3_prepare_v2(db, sql, -1, &stmt, NULL) != SQLITE_OK) {
        sqlite3_finalize(stmt);
        return false;
    }
    int params = sqlite3_bind_parameter_count(stmt);
    const char *values[] = {p->project, a, b};
    for (int i = 0; i < params && i < 3; i++) {
        sqlite3_bind_text(stmt, i + 1, values[i], -1, SQLITE_TRANSIENT);
    }
    const char *text =
        sqlite3_step(stmt) == SQLITE_ROW ? (const char *)sqlite3_column_text(stmt, 0) : NULL;
    if (text) {
        snprintf(out, n, "%s", text);
    }
    sqlite3_finalize(stmt);
    return text != NULL;
}

/* One platform variant of `pick`: its file, the function its body calls, and
 * the other variant's callee, which must not be reached from it. */
typedef struct {
    const char *file;
    const char *callee;
    const char *other_callee;
} cv_platform_t;

/* C platform variants (foo_win.c / foo_posix.c, src/unix/ vs src/win/): every
 * definition keeps its own node under its path-derived QN, the QN its file
 * and name compute (findability: a lookup by that QN finds it); it calls what
 * its own body calls; all of them carry the platform-neutral QN
 * `<project>.<neutral>.pick` as variant_key, which relates them, and no
 * `variants` list; a caller in a shared file binds to one of them. */
static int cv_platform_check(const char *lang, const cv_file_t *files, int count,
                             const cv_platform_t *variants, int variant_count,
                             const char *neutral) {
    cv_proj_t p;
    if (!cv_index(&p, files, count)) {
        fprintf(stderr, "  [%s] fixture could not be indexed\n", lang);
        cv_cleanup(&p);
        return 0;
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    char want_key[512];
    snprintf(want_key, sizeof(want_key), "%s.%s.pick", p.project, neutral);
    int ok = 1;
    int nodes = cv_count(&p,
                         "SELECT COUNT(DISTINCT qualified_name) FROM nodes WHERE project=?1 "
                         "AND name='pick' AND label='Function'",
                         NULL, NULL);
    if (nodes != variant_count) {
        fprintf(stderr, "  [%s] pick nodes=%d, want %d\n", lang, nodes, variant_count);
        ok = 0;
    }
    const char *calls = "SELECT COUNT(*) FROM edges e JOIN nodes s ON s.id=e.source_id "
                        "JOIN nodes t ON t.id=e.target_id WHERE e.project=?1 AND "
                        "e.type='CALLS' AND s.qualified_name=?2 AND t.name=?3";
    for (int i = 0; i < variant_count; i++) {
        const cv_platform_t *v = &variants[i];
        const char *want_qn = cbm_fqn_compute(&arena, p.project, v->file, "pick");
        char qn[512];
        char key[512];
        bool found = cv_text(&p,
                             "SELECT qualified_name FROM nodes WHERE project=?1 AND name='pick' "
                             "AND label='Function' AND file_path=?2",
                             v->file, NULL, qn, sizeof(qn));
        bool keyed = found && cv_text(&p,
                                      "SELECT json_extract(properties,'$.variant_key') FROM nodes "
                                      "WHERE project=?1 AND qualified_name=?2",
                                      qn, NULL, key, sizeof(key));
        int own = found ? cv_count(&p, calls, qn, v->callee) : -1;
        int other = found ? cv_count(&p, calls, qn, v->other_callee) : -1;
        if (!found || !want_qn || strcmp(qn, want_qn) != 0 || !keyed ||
            strcmp(key, want_key) != 0 || own != 1 || other != 0) {
            fprintf(stderr, "  [%s] %s: qn=%s (want %s) variant_key=%s (want %s) ->%s=%d ->%s=%d\n",
                    lang, v->file, found ? qn : "-", want_qn ? want_qn : "?", keyed ? key : "-",
                    want_key, v->callee, own, v->other_callee, other);
            ok = 0;
        }
    }
    int listed = cv_count(&p,
                          "SELECT COUNT(*) FROM nodes WHERE project=?1 AND name='pick' "
                          "AND json_extract(properties,'$.variants') IS NOT NULL",
                          NULL, NULL);
    int from_caller = cv_count(&p,
                               "SELECT COUNT(*) FROM edges e JOIN nodes s ON s.id=e.source_id "
                               "JOIN nodes t ON t.id=e.target_id WHERE e.project=?1 AND "
                               "e.type='CALLS' AND s.name='caller' AND t.name='pick'",
                               NULL, NULL);
    if (listed != 0 || from_caller < 1) {
        fprintf(stderr, "  [%s] pick nodes with variants=%d caller->pick=%d\n", lang, listed,
                from_caller);
        ok = 0;
    }
    cbm_arena_destroy(&arena);
    cv_cleanup(&p);
    return ok;
}

/* C platform files: the same function in foo_win.c and foo_posix.c. */
TEST(cv_c_platform_files) {
    static const cv_file_t files[] = {
        {"src/plat_win.c", "void alpha(void);\nvoid pick(void) { alpha(); }\n"},
        {"src/plat_posix.c", "void beta(void);\nvoid pick(void) { beta(); }\n"},
        {"src/plat.c", "void alpha(void) {}\nvoid beta(void) {}\nvoid pick(void);\n"
                       "void caller(void) { pick(); }\n"}};
    static const cv_platform_t variants[] = {{"src/plat_win.c", "alpha", "beta"},
                                             {"src/plat_posix.c", "beta", "alpha"}};
    ASSERT_TRUE(cv_platform_check("c_platform_files", files, 3, variants, 2, "src.plat"));
    PASS();
}

/* Platform directories (libuv's src/unix/ and src/win/) are platform variants
 * the same way platform suffixes are. */
TEST(cv_c_platform_directories) {
    static const cv_file_t files[] = {
        {"src/unix/fs.c", "void alpha(void);\nvoid pick(void) { alpha(); }\n"},
        {"src/win/fs.c", "void beta(void);\nvoid pick(void) { beta(); }\n"},
        {"src/core.c", "void alpha(void) {}\nvoid beta(void) {}\nvoid pick(void);\n"
                       "void caller(void) { pick(); }\n"}};
    static const cv_platform_t variants[] = {{"src/unix/fs.c", "alpha", "beta"},
                                             {"src/win/fs.c", "beta", "alpha"}};
    ASSERT_TRUE(cv_platform_check("c_platform_dirs", files, 3, variants, 2, "src.fs"));
    PASS();
}

/* Not variants: static functions are file-local even in platform files, and
 * same-named external functions in files without a platform token may belong
 * to different programs. Each keeps its own node, and none carries a
 * variant_key. */
TEST(cv_c_non_variants_keep_their_nodes) {
    static const cv_file_t files[] = {{"src/plat_win.c", "static void pick(void) {}\n"},
                                      {"src/plat_posix.c", "static void pick(void) {}\n"},
                                      {"tools/one.c", "void helper(void) {}\n"},
                                      {"tools/two.c", "void helper(void) {}\n"}};
    cv_proj_t p;
    ASSERT_TRUE(cv_index(&p, files, 4));
    int picks = cv_count(&p,
                         "SELECT COUNT(DISTINCT qualified_name) FROM nodes WHERE project=?1 "
                         "AND name='pick' AND label='Function'",
                         NULL, NULL);
    int helpers = cv_count(&p,
                           "SELECT COUNT(DISTINCT qualified_name) FROM nodes WHERE project=?1 "
                           "AND name='helper' AND label='Function'",
                           NULL, NULL);
    int keyed = cv_count(&p,
                         "SELECT COUNT(*) FROM nodes WHERE project=?1 "
                         "AND json_extract(properties,'$.variant_key') IS NOT NULL",
                         NULL, NULL);
    cv_cleanup(&p);
    ASSERT_EQ(picks, 2);
    ASSERT_EQ(helpers, 2);
    ASSERT_EQ(keyed, 0);
    PASS();
}

/* A call that names a function no definition of its own language provides
 * must not bind to a same-named definition in another language. */
TEST(cv_no_cross_language_name_binding) {
    static const cv_file_t files[] = {
        {"go.mod", "module example.com/cv\n\ngo 1.22\n"},
        {"pick/pick.go", "package pick\n\nfunc Pick() {}\n"},
        {"cs/Caller.cs", "class C {\n  static void Caller() { Pick(); }\n}\n"}};
    cv_proj_t p;
    ASSERT_TRUE(cv_index(&p, files, 3));
    /* Positive controls: both definitions are in the graph, so a missing
     * edge below is the rule at work, not an empty index. */
    int go_pick = cv_count(&p,
                           "SELECT COUNT(*) FROM nodes WHERE project=?1 AND name='Pick' "
                           "AND file_path LIKE '%.go'",
                           NULL, NULL);
    int cs_caller = cv_count(&p,
                             "SELECT COUNT(*) FROM nodes WHERE project=?1 AND name='Caller' "
                             "AND file_path LIKE '%.cs'",
                             NULL, NULL);
    int crossing =
        cv_count(&p,
                 "SELECT COUNT(*) FROM edges e JOIN nodes s ON s.id=e.source_id "
                 "JOIN nodes t ON t.id=e.target_id WHERE e.project=?1 AND e.type='CALLS' "
                 "AND s.name='Caller' AND t.file_path LIKE '%.go'",
                 NULL, NULL);
    cv_cleanup(&p);
    ASSERT_EQ(go_pick, 1);
    ASSERT_EQ(cs_caller, 1);
    ASSERT_EQ(crossing, 0);
    PASS();
}

/* ── Incremental: a definition written in several files ───────────────
 * Closure repair re-parses only the changed files and their recorded
 * dependents. `Pick` written in two Go build-tagged files is ONE node;
 * editing either file must re-parse the other too, or the repair drops the
 * other variant's span and calls (when the edited file holds the node) or
 * keeps the edited file's stale ones. C platform files are separate nodes
 * whose shared variant_key comes from each file alone, so the changed file
 * is all a repair re-parses. After each edit the repaired graph must be the
 * graph a full index of the same tree builds. */

static bool cv_pipeline(const char *repo, const char *db, cbm_incremental_route_t *route) {
    cbm_pipeline_t *p = cbm_pipeline_new(repo, db, CBM_MODE_FULL);
    if (!p) {
        return false;
    }
    bool ok = cbm_pipeline_set_project_name(p, "cvinc");
    cbm_pipeline_set_persistence(p, false);
    ok = ok && cbm_pipeline_run(p) == 0;
    if (route) {
        *route = cbm_pipeline_incremental_test_last_route();
    }
    cbm_pipeline_free(p);
    return ok;
}

/* CALLS edges by qualified name, every node's variant spans and every node's
 * variant_key, one line each. */
static bool cv_signature(const char *db_path, char *out, size_t n) {
    sqlite3 *db = NULL;
    if (sqlite3_open_v2(db_path, &db, SQLITE_OPEN_READONLY, NULL) != SQLITE_OK) {
        sqlite3_close(db);
        return false;
    }
    const char *sql =
        "SELECT line FROM (SELECT s.qualified_name || '>' || t.qualified_name AS line "
        "FROM edges e JOIN nodes s ON s.id=e.source_id JOIN nodes t ON t.id=e.target_id "
        "WHERE e.type='CALLS' "
        "UNION ALL SELECT 'variants ' || qualified_name || ' ' || "
        "json_extract(properties,'$.variants') FROM nodes "
        "WHERE json_extract(properties,'$.variants') IS NOT NULL "
        "UNION ALL SELECT 'key ' || qualified_name || ' ' || "
        "json_extract(properties,'$.variant_key') FROM nodes "
        "WHERE json_extract(properties,'$.variant_key') IS NOT NULL) ORDER BY line";
    sqlite3_stmt *stmt = NULL;
    bool ok = sqlite3_prepare_v2(db, sql, -1, &stmt, NULL) == SQLITE_OK;
    out[0] = '\0';
    while (ok && sqlite3_step(stmt) == SQLITE_ROW) {
        const char *line = (const char *)sqlite3_column_text(stmt, 0);
        size_t used = strlen(out);
        snprintf(out + used, n - used, "%s\n", line ? line : "?");
    }
    sqlite3_finalize(stmt);
    sqlite3_close(db);
    return ok;
}

/* Rewrite `name` in `repo`, repair the incremental DB, index the same tree
 * from scratch, and compare. */
static bool cv_write_or_delete(const char *repo, const cv_file_t *file) {
    if (file->content) {
        return cv_write(repo, file);
    }
    char path[600];
    snprintf(path, sizeof(path), "%s/%s", repo, file->name);
    return unlink(path) == 0;
}

static bool cv_edit_equals_full(const char *repo, const char *dbdir, const char *name,
                                const char *content, char *sig, size_t n,
                                cbm_incremental_route_t *route) {
    char inc_db[600];
    char full_db[600];
    snprintf(inc_db, sizeof(inc_db), "%s/inc.db", dbdir);
    snprintf(full_db, sizeof(full_db), "%s/full.db", dbdir);
    static char full_sig[8192];
    const cv_file_t file = {name, content};
    bool ok = cv_write_or_delete(repo, &file) && cv_pipeline(repo, inc_db, route);
    unlink(full_db);
    ok = ok && cv_pipeline(repo, full_db, NULL) && cv_signature(inc_db, sig, n) &&
         cv_signature(full_db, full_sig, sizeof(full_sig));
    if (ok && strcmp(sig, full_sig) != 0) {
        fprintf(stderr, "  [incremental %s] repaired:\n%s  full:\n%s", name, sig, full_sig);
        ok = false;
    }
    return ok;
}

/* The same for an edit that a repair of the changed files must handle. */
static bool cv_edit_matches_full(const char *repo, const char *dbdir, const char *name,
                                 const char *content, char *sig, size_t n) {
    cbm_incremental_route_t route = CBM_INCREMENTAL_ROUTE_NONE;
    bool ok = cv_edit_equals_full(repo, dbdir, name, content, sig, n, &route);
    if (route != CBM_INCREMENTAL_ROUTE_CLOSURE_REPAIR) {
        fprintf(stderr, "  [incremental %s] route %d, not closure repair\n", name, (int)route);
        ok = false;
    }
    return ok;
}

/* Write `files` into a fresh repository and index it once (the base the
 * edits repair). */
static bool cv_incremental_base(char *repo, size_t repo_n, char *dbdir, size_t dbdir_n,
                                const cv_file_t *files, int count) {
    snprintf(repo, repo_n, "%s", th_mktempdir("cbm-cvinc"));
    snprintf(dbdir, dbdir_n, "%s", th_mktempdir("cbm-cvdb"));
    bool ok = repo[0] && dbdir[0];
    for (int i = 0; ok && i < count; i++) {
        ok = cv_write(repo, &files[i]);
    }
    char inc_db[600];
    snprintf(inc_db, sizeof(inc_db), "%s/inc.db", dbdir);
    return ok && cv_pipeline(repo, inc_db, NULL);
}

TEST(cv_incremental_variant_partners) {
    char repo[300];
    char dbdir[300];
    static const cv_file_t files[] = {
        {"go.mod", "module example.com/cvinc\n\ngo 1.22\n"},
        {"pick/util.go", "package pick\n\nfunc alpha() {}\nfunc beta() {}\nfunc gammaFn() {}\n"},
        {"pick/pick_linux.go", "//go:build linux\npackage pick\n\nfunc Pick() { alpha() }\n"},
        {"pick/pick_windows.go", "//go:build windows\npackage pick\n\nfunc Pick() { beta() }\n"},
        {"pick/caller.go", "package pick\n\nfunc Caller() { Pick() }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static char sig[8192];
    /* Edit each variant file in turn (one of them holds the node). */
    ASSERT_TRUE(cv_edit_matches_full(
        repo, dbdir, "pick/pick_linux.go",
        "//go:build linux\npackage pick\n\nfunc Pick() { alpha(); gammaFn() }\n", sig,
        sizeof(sig)));
    ASSERT_TRUE(strstr(sig, "cvinc.pick.Pick>cvinc.pick.beta\n") &&
                strstr(sig, "cvinc.pick.Pick>cvinc.pick.gammaFn\n"));
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "pick/pick_windows.go",
                                     "//go:build windows\npackage pick\n\nfunc Pick() {\n"
                                     "\tbeta()\n}\n",
                                     sig, sizeof(sig)));
    ASSERT_TRUE(strstr(sig, "cvinc.pick.Pick>cvinc.pick.alpha\n") &&
                strstr(sig, "cvinc.pick.Pick>cvinc.pick.beta\n"));
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* The block of a Kotlin builder has the receiver that the builder declares, also when the
 * builder is in another file and the receiver in a third one that the caller does not
 * import. If only that receiver changes, an update corrects the callers: it indexes in
 * full, as for every changed parameter type. */
TEST(cv_incremental_kotlin_builder_receiver) {
    char repo[300];
    char dbdir[300];
#define KENNEL(receiver)                                                                   \
    "package kennel\nimport pets.*\nimport wild.Fox\nclass Kennel {\n    fun speak() {}\n" \
    "    fun make(block: " receiver ".() -> Unit) {}\n    }\n"                             \
    "fun build(block: " receiver ".() -> Unit) {}\n"
    static const cv_file_t files[] = {
        {"pets/Dog.kt", "package pets\nclass Dog {\n    fun speak() {}\n}\n"},
        {"wild/Fox.kt", "package wild\nclass Fox {\n    fun speak() {}\n}\n"},
        {"kennel/Kennel.kt", KENNEL("Dog")},
        {"use/Use.kt", "package use\nimport kennel.Kennel\nimport kennel.build\n"
                       "fun member(k: Kennel) { k.make { speak() } }\n"
                       "fun top() { build { speak() } }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    char inc_db[600];
    snprintf(inc_db, sizeof(inc_db), "%s/inc.db", dbdir);
    static char sig[8192];
    ASSERT_TRUE(cv_signature(inc_db, sig, sizeof(sig)));
    ASSERT_NOT_NULL(strstr(sig, ".member>cvinc.pets.Dog.Dog.speak\n"));
    ASSERT_NOT_NULL(strstr(sig, ".top>cvinc.pets.Dog.Dog.speak\n"));
    ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, "kennel/Kennel.kt", KENNEL("Fox"), sig,
                                    sizeof(sig), NULL));
    ASSERT_NOT_NULL(strstr(sig, ".member>cvinc.wild.Fox.Fox.speak\n"));
    ASSERT_NOT_NULL(strstr(sig, ".top>cvinc.wild.Fox.Fox.speak\n"));
#undef KENNEL
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* Whether a method takes a call depends on its defaults. A default that comes or goes reaches
 * the callers, also one that has no edge to the method. */
TEST(cv_incremental_kotlin_default_argument) {
    char repo[300];
    char dbdir[300];
#define SINK(type) "package a\nclass Sink {\n    fun put(k: String, n: " type ") {}\n}\n"
    static const cv_file_t files[] = {
        {"a/Sink.kt", SINK("Int")},
        {"b/Use.kt", "package b\nimport a.*\nfun use(s: Sink) { s.put(\"a\") }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static char sig[8192];
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "a/Sink.kt", SINK("Int = 0"), sig, sizeof(sig)));
    ASSERT_NOT_NULL(strstr(sig, ".use>cvinc.a.Sink.Sink.put\n"));
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "a/Sink.kt", SINK("Int"), sig, sizeof(sig)));
    ASSERT_NULL(strstr(sig, ".use>"));
#undef SINK
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* A companion that comes, gets a name, loses it, changes for Java or goes: each update has
 * the edges of a fresh index, and no function under its old name is left. */
TEST(cv_incremental_kotlin_companion) {
    char repo[300];
    char dbdir[300];
#define PLAIN(companion) "package cfg\nclass Plain {\n    fun own(): Int = 1\n" companion "}\n"
#define COMPANION(name, mark) \
    "    companion object" name " {\n        " mark "fun make(): Int = 1\n    }\n"
    static const cv_file_t files[] = {
        {"cfg/Plain.kt", PLAIN("")},
        {"use/Use.kt", "package use\nimport cfg.Plain\nfun byClass(): Int = Plain.make()\n"
                       "fun byName(): Int = Plain.Factory.make()\n"},
        {"use/Call.java", "package use;\nimport cfg.Plain;\nclass Call {\n"
                          "    int viaCompanion() { return Plain.Companion.make(); }\n}\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const struct {
        const char *content, *call, *gone;
    } edits[] = {
        {PLAIN(COMPANION("", "")), ".byClass>cvinc.cfg.Plain.Plain.Companion.make\n",
         ".Factory.make"},
        {PLAIN(COMPANION(" Factory", "")), ".byName>cvinc.cfg.Plain.Plain.Factory.make\n",
         ".Companion.make"},
        {PLAIN(COMPANION("", "")), ".viaCompanion>cvinc.cfg.Plain.Plain.Companion.make\n",
         ".Factory.make"},
        {PLAIN(COMPANION("", "@JvmStatic ")), ".byClass>cvinc.cfg.Plain.Plain.Companion.make\n",
         ".Factory.make"},
        {PLAIN(""), NULL, ".make"},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(edits) / sizeof(edits[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, "cfg/Plain.kt", edits[i].content, sig,
                                        sizeof(sig), NULL));
        ASSERT_TRUE(!edits[i].call || strstr(sig, edits[i].call));
        ASSERT_NULL(strstr(sig, edits[i].gone));
    }
#undef PLAIN
#undef COMPANION
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* `find().mate.eat()` depends on the type of `mate`, in a file that the caller neither
 * imports nor has an edge to. */
TEST(cv_incremental_kotlin_property_type) {
    char repo[300];
    char dbdir[300];
#define PET(first, mate)                                       \
    "package c\nimport a.Dog\nimport a.Cat\nimport d.Animal\n" \
    "open class Pet(" first ") : Animal() {\n    " mate " = TODO()\n}\n"
#define ANIMAL(old) \
    "package d\nimport a.Dog\nimport a.Cat\nopen class Animal {\n    " old " = TODO()\n}\n"
    static const cv_file_t files[] = {
        {"a/Use.kt", "package a\nimport b.find\nfun prop() = find().mate.eat()\n"},
        {"a/Prim.kt", "package a\nimport b.find\nfun prim() = find().first.eat()\n"},
        {"a/Base.kt", "package a\nimport b.find\nfun base() = find().old.eat()\n"},
        {"a/Dog.kt", "package a\nclass Dog {\n    fun eat(): Int = 1\n}\n"},
        {"a/Cat.kt", "package a\nclass Cat {\n    fun eat(): Int = 2\n}\n"},
        {"b/Make.kt", "package b\nimport c.Pet\nfun find(): Pet = TODO()\n"},
        {"c/Pet.kt", PET("val first: Dog", "val mate: Dog")},
        {"d/Animal.kt", ANIMAL("val old: Dog")},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const struct {
        const char *path, *content, *call; /* the new call, if a type is known */
    } edits[] = {
        {"c/Pet.kt", PET("val first: Dog", "val mate: Cat"), ".prop>cvinc.a.Cat.Cat.eat\n"},
        {"c/Pet.kt", PET("val first: Cat", "val mate: Cat"), ".prim>cvinc.a.Cat.Cat.eat\n"},
        {"d/Animal.kt", ANIMAL("val old: Cat"), ".base>cvinc.a.Cat.Cat.eat\n"},
        {"c/Pet.kt", PET("val first: Cat", "private val mate: Cat"), NULL},
        {"c/Pet.kt", PET("private val first: Cat", "private val mate: Cat"), NULL},
        {"c/Pet.kt", PET("val first: Dog", "val mate: Dog"), ".prop>cvinc.a.Dog.Dog.eat\n"},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(edits) / sizeof(edits[0]); i++) {
        ASSERT_TRUE(
            cv_edit_matches_full(repo, dbdir, edits[i].path, edits[i].content, sig, sizeof(sig)));
        ASSERT_TRUE(!edits[i].call || strstr(sig, edits[i].call));
    }
#undef PET
#undef ANIMAL
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* If a class becomes visible or hidden, `Dog` can mean another class in a file whose
 * callers do not write `Dog`. A nested class needs the name of the class around it. */
TEST(cv_incremental_kotlin_class_visibility) {
    char repo[300];
    char dbdir[300];
#define DOG(package, before) \
    "package " package "\n" before "class Dog {\n    fun eat(): Int = 1\n}\n"
    static const cv_file_t files[] = {
        {"use/Use.kt", "package use\nimport own.fetch\nfun run() = fetch().eat()\n"},
        {"own/Fetch.kt", "package own\nimport x.*\nimport y.*\nfun fetch(): Dog = TODO()\n"},
        {"own/Dog.kt", DOG("own", "private ")},
        {"x/Dog.kt", DOG("x", "")},
        {"y/Dog.kt", DOG("y", "private ")},
        {"own/Base.kt", "package own\nopen class Base {\n    class Dog {\n"
                        "        fun eat(): Int = 2\n    }\n}\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    char inc_db[600];
    snprintf(inc_db, sizeof(inc_db), "%s/inc.db", dbdir);
    static char sig[8192];
    ASSERT_TRUE(cv_signature(inc_db, sig, sizeof(sig)));
    ASSERT_NOT_NULL(strstr(sig, ".run>cvinc.x.Dog.Dog.eat\n"));
    static const struct {
        const char *path, *content, *call; /* NULL: no longer the class of x */
    } edits[] = {
        /* `Base.Dog` has the same registered name, so no class is certain. */
        {"own/Dog.kt", DOG("own", ""), NULL},
        {"own/Base.kt", "package own\nopen class Base\n", ".run>cvinc.own.Dog.Dog.eat\n"},
        {"own/Dog.kt", DOG("own", "private "), ".run>cvinc.x.Dog.Dog.eat\n"},
        {"y/Dog.kt", DOG("y", "internal "), NULL},
        {"y/Dog.kt", DOG("y", "private "), ".run>cvinc.x.Dog.Dog.eat\n"},
    };
    for (size_t i = 0; i < sizeof(edits) / sizeof(edits[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, edits[i].path, edits[i].content, sig,
                                        sizeof(sig), NULL));
        if (edits[i].call) {
            ASSERT_NOT_NULL(strstr(sig, edits[i].call));
        } else {
            ASSERT_NULL(strstr(sig, ".run>cvinc.x.Dog.Dog.eat\n"));
        }
    }
#undef DOG
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* A global using comes, changes and goes, and the files that it applies to stay as they
 * are. */
TEST(cv_incremental_csharp_global_using) {
    char repo[300];
    char dbdir[300];
#define PROJECT(items) "<Project Sdk=\"Microsoft.NET.Sdk\">\n" items "</Project>\n"
    static const cv_file_t files[] = {
        {"src/Shop.csproj", PROJECT("")},
        {"src/Tax.cs", "namespace Lib.Taxes;\npublic class Tax { public Tax(int n) {} "
                       "public void Go() {} }\n"},
        {"src/Fee.cs", "namespace Lib.Fees;\npublic class Tax { public Tax(int n) {} "
                       "public void Go() {} }\n"},
        {"src/Cart.cs", "namespace Shop;\npublic class Cart { public void Total() { "
                        "var t = new Tax(1); t.Go(); } }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const struct {
        const char *name;
        const char *content; /* NULL: the file goes */
        const char *call;    /* NULL: nothing decides */
    } steps[] = {
        {"src/Usings.cs", "global using Lib.Taxes;\n", ".Total>cvinc.src.Tax.Tax.Go\n"},
        {"src/Usings.cs", "global using Lib.Fees;\n", ".Total>cvinc.src.Fee.Tax.Go\n"},
        /* Only the caller is read again, not the file with the using. */
        {"src/Cart.cs",
         "namespace Shop;\npublic class Cart { public void Total() { "
         "var t = new Tax(1); int n = 2; t.Go(); } }\n",
         ".Total>cvinc.src.Fee.Tax.Go\n"},
        {"src/Usings.cs", NULL, NULL},
        {"src/Shop.csproj", PROJECT("<ItemGroup><Using Include=\"Lib.Fees\" /></ItemGroup>\n"),
         ".Total>cvinc.src.Fee.Tax.Go\n"},
        {"src/Shop.csproj", PROJECT(""), NULL},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, steps[i].name, steps[i].content, sig,
                                        sizeof(sig), NULL));
        ASSERT_TRUE(!steps[i].call || strstr(sig, steps[i].call));
    }
#undef PROJECT
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* The stored form of a project file does not show which files it links. While it links one
 * with a global using, the call stays; else no using reaches the type. */
TEST(cv_incremental_csharp_linked_using) {
    char repo[300];
    char dbdir[300];
#define PROJECT(items) "<Project Sdk=\"Microsoft.NET.Sdk\">\n" items "</Project>\n"
#define LINK(path) PROJECT("<ItemGroup><Compile Include=\"" path "\" /></ItemGroup>\n")
    static const cv_file_t files[] = {
        {"lib/Lib.csproj", PROJECT("")},
        {"lib/Usings.cs", "global using Lib.Taxes;\n"},
        {"lib/Tax.cs", "namespace Lib.Taxes;\npublic class Tax { public Tax(int n) {} "
                       "public void Go() {} }\n"},
        {"shop/Shop.csproj", PROJECT("")},
        {"shop/Cart.cs", "namespace Shop;\npublic class Cart { public void Total() { "
                         "var t = new Tax(1); t.Go(); } }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const struct {
        const char *name;
        const char *content; /* NULL: the file goes */
        bool call;
    } steps[] = {
        {"shop/Shop.csproj", LINK("../lib/Usings.cs"), true},
        {"shop/Shop.csproj", LINK("Cart.cs"), false},
        {"shop/Shop.csproj", LINK("$(Here)/Usings.cs"), true},
        {"shop/Shop.csproj", PROJECT(""), false},
        {"Directory.Build.props", PROJECT(""), false},
        {"Directory.Build.props", LINK("$(MSBuildThisFileDirectory)lib/Usings.cs"), true},
        {"Directory.Build.props", PROJECT(""), false},
        {"shop/Shop.csproj", PROJECT("<Sdk Name=\"Acme.Sdk\" />\n"), true},
        {"shop/Shop.csproj", PROJECT(""), false},
        {"shop/Shop.csproj", LINK("../lib/Usings.cs"), true},
        {"lib/Usings.cs", "// none\n", false},
        {"lib/Usings.cs", "global using Lib.Taxes;\n", true},
        {"lib/Usings.cs", NULL, false},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        bool equal = cv_edit_equals_full(repo, dbdir, steps[i].name, steps[i].content, sig,
                                         sizeof(sig), NULL);
        bool call = strstr(sig, ".Total>cvinc.lib.Tax.Tax.Go\n") != NULL;
        if (!equal || call != steps[i].call) {
            printf("  step %d: equal %d, call %d\n", (int)i, equal, call);
            FAIL("linked global using");
        }
    }
#undef LINK
#undef PROJECT
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* The stored definitions have no file path. A repair sets it again, and still
 * knows that a file in `Lib` means the `Gear` of `Lib`, not of `Lib.Core`. */
TEST(cv_incremental_csharp_folder_with_dot) {
    char repo[300];
    char dbdir[300];
#define GEAR(body) "namespace Shop;\npublic class Gear {\n    public int Turn() { " body " }\n}\n"
#define USE(body) \
    "namespace Shop;\npublic class Use {\n    public void Run(Gear g) { " body " }\n}\n"
#define KID(body) \
    "namespace Shop;\npublic class Kid : Gear {\n    public void Own() { " body " }\n}\n"
    static const cv_file_t files[] = {
        {"Lib/Parts/Gear.cs", GEAR("return 1;")},
        {"Lib.Core/Gear.cs", GEAR("return 2;")},
        {"Lib/Use.cs", USE("g.Turn();")},
        {"Lib/Kid.cs", KID("Turn();")},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const cv_file_t edits[] = {
        {"Lib/Use.cs", USE("int k = 1; g.Turn();")},
        {"Lib/Kid.cs", KID("int k = 1; Turn();")},
        {"Lib/Parts/Gear.cs", GEAR("return 3;")},
        {"Lib.Core/Gear.cs", GEAR("return 4;")},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(edits) / sizeof(edits[0]); i++) {
        ASSERT_TRUE(
            cv_edit_matches_full(repo, dbdir, edits[i].name, edits[i].content, sig, sizeof(sig)));
        ASSERT_NOT_NULL(strstr(sig, ".Run>cvinc.Lib.Parts.Gear.Gear.Turn\n"));
        ASSERT_NOT_NULL(strstr(sig, ".Own>cvinc.Lib.Parts.Gear.Gear.Turn\n"));
        ASSERT_NULL(strstr(sig, ">cvinc.Lib.Core."));
    }
#undef GEAR
#undef USE
#undef KID
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* An import by name goes before a class of the own package, also for a parent. */
TEST(cv_incremental_kotlin_parent_of_same_name) {
    char repo[300];
    char dbdir[300];
#define CHILD(import, parent) "package shapes\n" import "class Child : " parent "()\n"
    static const cv_file_t files[] = {
        {"lib/Base.kt", "package lib\nopen class Base {\n    fun area(): Int = 1\n}\n"},
        {"shapes/Base.kt", "package shapes\nopen class Base {\n    fun area(): Int = 2\n}\n"},
        {"shapes/Child.kt", CHILD("import lib.Base\n", "Base")},
        {"shapes/Round.java", "package shapes;\npublic class Round extends Base {\n}\n"},
        {"use/Use.kt", "package use\nimport shapes.Child\nfun run(c: Child) { c.area() }\n"},
        {"use/Java.kt", "package use\nimport shapes.Round\nfun java(r: Round) { r.area() }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    char inc_db[600];
    snprintf(inc_db, sizeof(inc_db), "%s/inc.db", dbdir);
    static char sig[8192];
    ASSERT_TRUE(cv_signature(inc_db, sig, sizeof(sig)));
    ASSERT_NOT_NULL(strstr(sig, ".run>cvinc.lib.Base.Base.area\n"));
    ASSERT_NOT_NULL(strstr(sig, ".java>cvinc.shapes.Base.Base.area\n"));
    static const struct {
        const char *content, *call;
    } edits[] = {
        {CHILD("", "Base"), ".run>cvinc.shapes.Base.Base.area\n"},
        {CHILD("import lib.Base as Far\n", "Far"), ".run>cvinc.lib.Base.Base.area\n"},
        {CHILD("import lib.*\n", "Base"), ".run>cvinc.shapes.Base.Base.area\n"},
    };
    for (size_t i = 0; i < sizeof(edits) / sizeof(edits[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, "shapes/Child.kt", edits[i].content, sig,
                                        sizeof(sig), NULL));
        ASSERT_NOT_NULL(strstr(sig, edits[i].call));
    }
#undef CHILD
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* A TypeScript function that moves into another function keeps its qualified
 * name, but other files can no longer name it. A repair must read them again,
 * in both directions. */
TEST(cv_incremental_script_function_scope) {
    char repo[300];
    char dbdir[300];
    static const char open_scope[] = "function describe(label: string) {\n"
                                     "  return label;\n}\n\n"
                                     "function Card() {\n  return describe('a');\n}\n";
    static const char nested[] = "function Card() {\n  function describe(label: string) {\n"
                                 "    return label;\n  }\n  return describe('a');\n}\n";
    static const cv_file_t files[] = {
        {"src/card.ts", open_scope},
        {"src/util.ts", "export function helper() {}\n"},
        /* The import makes `describe` a weak guess: it does not reach card.ts. */
        {"src/card.test.ts", "import { helper } from './util';\n"
                             "function check() {\n  helper();\n  describe('card');\n}\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static char sig[8192];
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "src/card.ts", nested, sig, sizeof(sig)));
    ASSERT_NOT_NULL(strstr(sig, "cvinc.src.card.Card>cvinc.src.card.describe\n"));
    ASSERT_NULL(strstr(sig, ".check>cvinc.src.card."));
    /* Back out: the file gains a name that doc links can mean, so the update
     * may index in full. Only the result matters here. */
    char inc_db[600];
    snprintf(inc_db, sizeof(inc_db), "%s/inc.db", dbdir);
    ASSERT_TRUE(cv_write(repo, &files[0]) && cv_pipeline(repo, inc_db, NULL) &&
                cv_signature(inc_db, sig, sizeof(sig)));
    ASSERT_NOT_NULL(strstr(sig, ".check>cvinc.src.card.describe\n"));
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* The same without any import in the calling file, where the guess is a strong one. */
TEST(cv_incremental_script_function_scope_without_import) {
    char repo[300];
    char dbdir[300];
#define OPEN "function price(a: string) {\n  return a;\n}\nfunction setup() {\n  price('a');\n}\n"
#define NESTED                                                                               \
    "function setup() {\n  function price(a: string) {\n    return a;\n  }\n  price('a');\n" \
    "  return price;\n}\n"
#define USER(line) "function check() {\n" line "  price('b');\n}\n"
    static const cv_file_t files[] = {
        {"src/shop.ts", OPEN},
        {"src/pad.ts", "export function pad() {\n  return 0;\n}\n"},
        {"src/user.ts", USER("")},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static char sig[8192];
    static const struct {
        const char *path;
        const char *text;
        bool found;
    } steps[] = {
        {"src/user.ts", USER("  const k = 1;\n"), true},
        {"src/shop.ts", NESTED, false},
        {"src/user.ts", USER("  const k = 2;\n"), false},
        /* The file now gives the name a value. */
        {"src/user.ts", USER("  const price = make();\n"), true},
        {"src/user.ts", USER(""), false},
        {"src/shop.ts", OPEN, true},
    };
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        cbm_incremental_route_t route = CBM_INCREMENTAL_ROUTE_NONE;
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, steps[i].path, steps[i].text, sig, sizeof(sig),
                                        &route));
        /* The last step gives the file a name that doc links can mean: a full index is fine. */
        ASSERT_TRUE(route == CBM_INCREMENTAL_ROUTE_CLOSURE_REPAIR ||
                    i + 1 == sizeof(steps) / sizeof(steps[0]));
        ASSERT_NOT_NULL(strstr(sig, "cvinc.src.shop.setup>cvinc.src.shop.price\n"));
        ASSERT_EQ(strstr(sig, ".check>cvinc.src.shop.price\n") != NULL, steps[i].found);
    }
#undef OPEN
#undef NESTED
#undef USER
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* `price` lies inside the first of two `setup` methods, which share one node.
 * A repair of another file must still know that it is local. */
TEST(cv_incremental_script_function_in_repeated_name) {
    char repo[300];
    char dbdir[300];
#define USER(body)                   \
    "import { pad } from './pad';\n" \
    "function check() {\n  pad();\n" body "  price('card');\n}\n"
    static const cv_file_t files[] = {
        {"src/shop.ts", "export const a = {\n  setup() {\n"
                        "    function price(label: string) {\n      return label;\n    }\n"
                        "    return price('a');\n  },\n};\n"
                        "export const b = {\n  setup() {\n    return 2;\n  },\n};\n"},
        {"src/pad.ts", "export function pad() {\n  return 0;\n}\n"},
        {"src/user.ts", USER("")},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static char sig[8192];
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "src/user.ts", USER("  const k = 1;\n"), sig,
                                     sizeof(sig)));
#undef USER
    ASSERT_NOT_NULL(strstr(sig, ".check>cvinc.src.pad.pad\n"));
    ASSERT_NOT_NULL(strstr(sig, "cvinc.src.shop.setup>cvinc.src.shop.price\n"));
    ASSERT_NULL(strstr(sig, ".check>cvinc.src.shop."));
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* A definition of one name in C++ and in Python: a call in Python means the second one,
 * also when the shared node belongs to the C++ file (jiyuu#2099). */
TEST(cv_incremental_two_languages) {
    char repo[300];
    char dbdir[300];
#define CPP "int build(int a) {\n  int b = a;\n  int c = b;\n  return c;\n}\n"
#define PY "def build(a):\n    return a\n"
#define RUN "def go():\n    return build(1)\n"
    static const cv_file_t files[] = {
        {"src/tool.cpp", CPP}, {"src/tool.py", PY}, {"src/run.py", RUN}};
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const struct {
        const char *name;
        const char *content; /* NULL: the file goes */
        bool called;
    } steps[] = {
        {"src/run.py", RUN "# x\n", true}, {"src/tool.py", "X = 1\n", false},
        {"src/tool.py", PY, true},         {"src/tool.cpp", "int x;\n", true},
        {"src/tool.cpp", CPP, true},       {"src/tool.py", NULL, false},
        {"src/tool.py", PY, true},         {"src/tool.cpp", NULL, true},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, steps[i].name, steps[i].content, sig,
                                        sizeof(sig), NULL));
        ASSERT_EQ(strstr(sig, ".go>cvinc.src.tool.build\n") != NULL, steps[i].called);
    }
#undef CPP
#undef PY
#undef RUN
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* A script without an extension, a constant and a function share the name `price`. The
 * constant counts for TypeScript as long as it is there, and no file for Go. */
TEST(cv_incremental_constant_beside_script) {
    char repo[300];
    char dbdir[300];
#define BASH "#!/usr/bin/env bash\nprice() {\n  echo 1\n}\n"
#define TS "const w = (f: any) => f;\nexport const price = w(1);\n"
#define PY "def price(l):\n    return l\n"
#define USER "function check() {\n  price('c');\n}\n"
    static const cv_file_t files[] = {{"src/shop", BASH},
                                      {"src/shop.ts", TS},
                                      {"src/shop.py", PY},
                                      {"src/user.ts", USER},
                                      {"src/user.go", "package u\n\nfunc gcheck() { price(1) }\n"},
                                      {"src/run", "#!/usr/bin/env bash\nstart() {\n  price\n}\n"}};
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const struct {
        const char *name;
        const char *content; /* NULL: the file goes */
        bool ts;
        bool bash;
    } steps[] = {
        {"src/user.ts", USER "// x\n", true, true},
        {"src/shop.ts", "export const tax = 1;\n", false, true},
        {"src/shop.ts", TS, true, true},
        {"src/shop.py", NULL, true, true},
        {"src/shop", NULL, true, false},
        {"src/shop.py", PY, true, false},
        {"src/shop.ts", NULL, false, false},
        {"src/shop", BASH, false, true},
        {"src/shop.ts", TS, true, true},
        {"src/shop", "#!/usr/bin/env bash\necho 1\n", true, false},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        bool equal = cv_edit_equals_full(repo, dbdir, steps[i].name, steps[i].content, sig,
                                         sizeof(sig), NULL);
        bool ts = strstr(sig, ".check>cvinc.src.shop.price\n") != NULL;
        bool bash = strstr(sig, ".start>cvinc.src.shop.price\n") != NULL;
        if (!equal || ts != steps[i].ts || bash != steps[i].bash ||
            strstr(sig, ".gcheck>cvinc.src.shop.price\n") != NULL) {
            fprintf(stderr, "  step %d, equal %d:\n%s", (int)i, equal, sig);
            FAIL("the callers of a shared name");
        }
    }
#undef BASH
#undef TS
#undef PY
#undef USER
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* The Ruby constant and the message share a node, which is in the .proto file. */
TEST(cv_incremental_constant_beside_message) {
    char repo[300];
    char dbdir[300];
#define RB "class Stress\n  M = Protos::M\n  def pack\n    M.new(1)\n    M.encode(2)\n  end\nend\n"
#define PROTO "syntax = \"proto3\";\nmessage M {\n  int32 a = 1;\n}\n"
    static const cv_file_t files[] = {{"src/stress.rb", RB}, {"src/stress.proto", PROTO}};
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static const cv_file_t steps[] = {{"src/stress.rb", RB "# x\n"},
                                      {"src/stress.proto", PROTO "// x\n"},
                                      {"src/stress.proto", NULL},
                                      {"src/stress.proto", PROTO}};
    static char sig[8192];
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, steps[i].name, steps[i].content, sig,
                                        sizeof(sig), NULL));
        if (strstr(sig, "pack>cvinc.src.stress.M\n") == NULL && i != 2) {
            fprintf(stderr, "  step %d:\n%s", (int)i, sig);
            FAIL("the call to the constant is lost");
        }
    }
#undef RB
#undef PROTO
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* A file beside `shop.ts` comes, changes and goes. The caller stays as it is, and
 * `price` stays local to `shop.ts`, until the other file has one at the top level. */
TEST(cv_incremental_script_twin_file) {
    char repo[300];
    char dbdir[300];
#define SETUP "export const b = {\n  setup() {\n    return 2;\n  },\n};\n"
#define TOP "export function price(label) {\n  return label;\n}\n"
#define VUE(script) "<template><p /></template>\n<script>\n" script "</script>\n"
#define USER "import { pad } from './pad';\nfunction check() {\n  pad();\n  price('card');\n}\n"
    static const cv_file_t files[] = {
        {"src/shop.ts", "export const a = {\n  setup() {\n"
                        "    function price(label: string) {\n      return label;\n    }\n"
                        "    return price('a');\n  },\n};\n"},
        {"src/pad.ts", "export function pad() {\n  return 0;\n}\n"},
        {"src/user.ts", USER},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    /* The node `price` of both files is in shop.py once that has one at the top level.
     * It is still a name that a script can call, whatever file the disk lists first. */
#define PY_SETUP "def setup():\n    return 2\n"
#define PY_TOP "def price(label):\n    return label\n"
    static const struct {
        const char *name;
        const char *content; /* NULL: the file goes */
        int guessed;
    } steps[] = {
        {"src/shop.js", SETUP, 0},
        {"src/shop.js", SETUP "// x\n", 0},
        {"src/shop.js", "// gone\n", 0},
        {"src/shop.js", SETUP TOP, 1},
        {"src/shop.js", SETUP, 0},
        {"src/shop.js", SETUP TOP, 1},
        {"src/shop.js", NULL, 0},
        {"src/shop.tsx", TOP, 1},
        {"src/shop.tsx", NULL, 0},
        {"src/shop.py", PY_SETUP, 0},
        {"src/shop.py", PY_SETUP PY_TOP, 1},
        {"src/user.ts", USER "// x\n", 1},
        {"src/shop.py", PY_SETUP, 0},
        {"src/shop.py", PY_SETUP PY_TOP, 1},
        {"src/shop.py", NULL, 0},
        {"src/shop.vue", VUE(SETUP), 0},
        {"src/shop.vue", VUE("function open() {\n  function price(x) {\n    return x;\n  }\n}\n"),
         0},
        {"src/shop.vue", VUE(TOP), 1},
        {"src/shop.vue", NULL, 0},
    };
    static char sig[8192];
    for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++) {
        ASSERT_TRUE(cv_edit_equals_full(repo, dbdir, steps[i].name, steps[i].content, sig,
                                        sizeof(sig), NULL));
        ASSERT_EQ(strstr(sig, ".check>cvinc.src.shop.price\n") != NULL, steps[i].guessed);
        /* A call inside shop.ts, whatever lies beside it. */
        ASSERT_NOT_NULL(strstr(sig, ".shop.setup>cvinc.src.shop.price\n"));
    }
#undef USER
#undef VUE
#undef SETUP
#undef TOP
#undef PY_SETUP
#undef PY_TOP
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

/* C platform files: each variant keeps its own node, calls and variant_key
 * through a repair of either file. */
TEST(cv_incremental_platform_files) {
    char repo[300];
    char dbdir[300];
    static const cv_file_t files[] = {
        {"util.c", "void alpha(void) {}\nvoid beta(void) {}\nvoid gamma_fn(void) {}\n"},
        {"pick_linux.c", "void pick(void) { alpha(); }\n"},
        {"pick_win.c", "void pick(void) { beta(); }\n"},
        {"caller.c", "void caller(void) { pick(); }\n"},
    };
    ASSERT_TRUE(cv_incremental_base(repo, sizeof(repo), dbdir, sizeof(dbdir), files,
                                    (int)(sizeof(files) / sizeof(files[0]))));
    static char sig[8192];
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "pick_linux.c",
                                     "void pick(void) { alpha(); gamma_fn(); }\n", sig,
                                     sizeof(sig)));
    ASSERT_TRUE(strstr(sig, "cvinc.pick_linux.pick>cvinc.util.gamma_fn\n") &&
                strstr(sig, "cvinc.pick_win.pick>cvinc.util.beta\n") &&
                strstr(sig, "key cvinc.pick_linux.pick cvinc.pick.pick\n") &&
                strstr(sig, "key cvinc.pick_win.pick cvinc.pick.pick\n"));
    ASSERT_TRUE(cv_edit_matches_full(repo, dbdir, "pick_win.c", "void pick(void) {\n  beta();\n}\n",
                                     sig, sizeof(sig)));
    ASSERT_TRUE(strstr(sig, "cvinc.pick_linux.pick>cvinc.util.alpha\n") &&
                strstr(sig, "cvinc.pick_win.pick>cvinc.util.beta\n") &&
                strstr(sig, "key cvinc.pick_linux.pick cvinc.pick.pick\n") &&
                strstr(sig, "key cvinc.pick_win.pick cvinc.pick.pick\n"));
    th_rmtree(repo);
    th_rmtree(dbdir);
    PASS();
}

SUITE(conditional_variants) {
    RUN_TEST(cv_c_preprocessor);
    RUN_TEST(cv_cpp_elif);
    RUN_TEST(cv_cpp_class_members);
    RUN_TEST(cv_objc_methods);
    RUN_TEST(cv_cuda);
    RUN_TEST(cv_csharp_class_members);
    RUN_TEST(cv_fsharp);
    RUN_TEST(cv_rust_cfg_free_functions);
    RUN_TEST(cv_rust_cfg_methods);
    RUN_TEST(cv_go_build_tag_files);
    RUN_TEST(cv_swift);
    RUN_TEST(cv_python_if);
    RUN_TEST(cv_ruby_if);
    RUN_TEST(cv_php_if);
    RUN_TEST(cv_d_version);
    RUN_TEST(cv_erlang_ifdef);
    RUN_TEST(cv_haskell_cpp);
    RUN_TEST(cv_haskell_cpp_elif_nested);
    RUN_TEST(cv_fortran_preprocessed);
    RUN_TEST(cv_pascal_ifdef);
    RUN_TEST(cv_julia_static_if);
    RUN_TEST(cv_elixir_compile_time_if);
    RUN_TEST(cv_elixir_multi_clause_under_if);
    RUN_TEST(cv_verilog_ifdef);
    RUN_TEST(cv_c_platform_files);
    RUN_TEST(cv_c_platform_directories);
    RUN_TEST(cv_c_non_variants_keep_their_nodes);
    RUN_TEST(cv_no_cross_language_name_binding);
    RUN_TEST(cv_incremental_variant_partners);
    RUN_TEST(cv_incremental_kotlin_builder_receiver);
    RUN_TEST(cv_incremental_kotlin_default_argument);
    RUN_TEST(cv_incremental_kotlin_companion);
    RUN_TEST(cv_incremental_kotlin_property_type);
    RUN_TEST(cv_incremental_kotlin_class_visibility);
    RUN_TEST(cv_incremental_csharp_folder_with_dot);
    RUN_TEST(cv_incremental_csharp_global_using);
    RUN_TEST(cv_incremental_csharp_linked_using);
    RUN_TEST(cv_incremental_kotlin_parent_of_same_name);
    RUN_TEST(cv_incremental_script_function_scope);
    RUN_TEST(cv_incremental_script_function_scope_without_import);
    RUN_TEST(cv_incremental_script_function_in_repeated_name);
    RUN_TEST(cv_incremental_two_languages);
    RUN_TEST(cv_incremental_constant_beside_script);
    RUN_TEST(cv_incremental_constant_beside_message);
    RUN_TEST(cv_incremental_script_twin_file);
    RUN_TEST(cv_incremental_platform_files);
}
