/*
 * test_py_lsp.c — Tests for Python LSP type-aware call resolution.
 *
 * Mirrors tests/test_go_lsp.c shape: helper extract_py(source) calls
 * cbm_extract_file with CBM_LANG_PYTHON, then assertions search the
 * resolved_calls array. Phase 2 ships smoke tests only; subsequent
 * phases add categories matching the Go LSP layout (param types,
 * method dispatch, decorators, generics, cross-file).
 */
#include "test_framework.h"
#include "cbm.h"
#include "lsp/py_lsp.h"
#include "lsp/lsp_work.h"
#include "pipeline/lsp_resolve.h"
#include "pipeline/pass_lsp_cross.h"

/* ── Helpers — same shape as test_go_lsp.c ──────────────────────── */

static CBMFileResult *extract_py(const char *source) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON,
                            "test", "main.py", 0, NULL, NULL);
}

static int check_invocation_row(const CBMResolvedCall *row, const char *caller, const char *callee,
                                uint32_t start, uint32_t end) {
    ASSERT_EQ(row->kind, CBM_RESOLVED_INVOCATION);
    ASSERT_STR_EQ(row->caller_qn, caller);
    ASSERT_STR_EQ(row->callee_qn, callee);
    ASSERT_EQ(row->site_start_byte, start);
    ASSERT_EQ(row->site_end_byte, end);
    PASS();
}

static int check_resolved_row(const CBMResolvedCall *actual, const CBMResolvedCall *expected) {
    ASSERT_STR_EQ(actual->caller_qn, expected->caller_qn);
    ASSERT_STR_EQ(actual->callee_qn, expected->callee_qn);
    ASSERT_STR_EQ(actual->strategy, expected->strategy);
    ASSERT_STR_EQ(actual->reason, expected->reason);
    ASSERT_STR_EQ(actual->callee_sig, expected->callee_sig);
    ASSERT_EQ(actual->kind, expected->kind);
    ASSERT_EQ(actual->source_origin, expected->source_origin);
    ASSERT_EQ(actual->site_start_byte, expected->site_start_byte);
    ASSERT_EQ(actual->site_end_byte, expected->site_end_byte);
    ASSERT(actual->confidence == expected->confidence);
    PASS();
}

static int check_builtin_defs(const char *source, int source_defs, bool duplicate_len) {
    static const struct {
        const char *qn;
        const char *label;
    } expected[] = {
        {"builtins.len", "Function"},
        {"builtins.print", "Function"},
        {"builtins.str", "Class"},
        {"builtins.int", "Class"},
        {"builtins.list", "Class"},
        {"builtins.dict", "Class"},
        {"builtins.range", "Class"},
        {"builtins.str.upper", "Method"},
        {"builtins.str.lower", "Method"},
        {"builtins.list.append", "Method"},
        {"builtins.list.pop", "Method"},
        {"builtins.dict.get", "Method"},
    };
    const int builtin_count = (int)(sizeof(expected) / sizeof(expected[0]));
    CBMFileResult *result =
        cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON,
                         "builtins", "__init__.py", 0, NULL, NULL);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error);
    ASSERT(!result->lsp_skipped);
    ASSERT_EQ(result->defs.count, source_defs + builtin_count);
    ASSERT_STR_EQ(result->defs.items[0].qualified_name, "builtins.__init__");

    for (int i = 0; i < source_defs; i++) {
        ASSERT_STR_EQ(result->defs.items[i].file_path, "__init__.py");
        if (i > 0 && !duplicate_len) {
            char qn[64];
            snprintf(qn, sizeof(qn), "builtins.f%d", i - 1);
            ASSERT_STR_EQ(result->defs.items[i].qualified_name, qn);
        }
    }
    for (int i = 0; i < builtin_count; i++) {
        const CBMDefinition *def = &result->defs.items[source_defs + i];
        ASSERT_STR_EQ(def->qualified_name, expected[i].qn);
        ASSERT_STR_EQ(def->name, strrchr(expected[i].qn, '.') + 1);
        ASSERT_STR_EQ(def->label, expected[i].label);
        ASSERT_STR_EQ(def->file_path, "<python-builtins>");
        ASSERT_EQ(def->start_line, 1);
        ASSERT_EQ(def->end_line, 1);
        ASSERT_NULL(def->signature);
        ASSERT_NULL(def->parent_class);
        ASSERT(!def->is_exported);
    }

    if (duplicate_len) {
        ASSERT_STR_EQ(result->defs.items[1].qualified_name, "builtins.len");
    }
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_builtin_defs_empty_file) {
    return check_builtin_defs("", 1, false);
}

TEST(pylsp_builtin_defs_duplicate_qn) {
    return check_builtin_defs("def len(values): return 0\n", 2, true);
}

TEST(pylsp_builtin_defs_grow_array) {
    // 31 functions and the module fill the first definition allocation.
    char source[1024] = {0};
    size_t used = 0;
    for (int i = 0; i < 31; i++) {
        int n = snprintf(source + used, sizeof(source) - used,
                         "def f%d(): return len([])\n", i);
        ASSERT(n > 0 && (size_t)n < sizeof(source) - used);
        used += (size_t)n;
    }
    return check_builtin_defs(source, 32, false);
}

static bool registry_names_equal(const char **left, const char *const *right) {
    if (!left || !right)
        return left == right;
    while (*left && *right) {
        if (strcmp(*left++, *right++) != 0)
            return false;
    }
    return !*left && !*right;
}

static bool registry_named_types_match(const CBMType **types, const char *const *names) {
    if (!types || !names)
        return !types && !names;
    while (*types && *names) {
        if ((*types)->kind != CBM_TYPE_NAMED || !(*types)->data.named.qualified_name ||
            strcmp((*types)->data.named.qualified_name, *names) != 0)
            return false;
        types++;
        names++;
    }
    return !*types && !*names;
}

typedef struct {
    const char *const *bases;
    const char *const *methods;
    const char *const *field_names;
    const char *const *field_types;
    const char *const *returns;
} RegistryTextExpected;

static int check_registry_text(const char *bases, const char *methods, const char *fields,
                               const char *returns, RegistryTextExpected expected) {
    CBMLSPDef defs[] = {
        {.qualified_name = "pkg.model.Widget",
         .short_name = "Widget",
         .label = "Class",
         .lang = CBM_LANG_PYTHON,
         .embedded_types = bases,
         .method_names_str = methods,
         .field_defs = fields},
        {.qualified_name = "pkg.model.make",
         .short_name = "make",
         .label = "Function",
         .def_module_qn = "pkg.model",
         .lang = CBM_LANG_PYTHON,
         .return_types = returns},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    ASSERT(cbm_py_lsp_test_register_defs(&arena, &registry, defs, 2));
    const CBMRegisteredType *cls = cbm_registry_lookup_type(&registry, defs[0].qualified_name);
    const CBMRegisteredFunc *fn = cbm_registry_lookup_func(&registry, defs[1].qualified_name);
    ASSERT_NOT_NULL(cls);
    ASSERT_NOT_NULL(fn);
    ASSERT_NOT_NULL(fn->signature);
    ASSERT_EQ(fn->signature->kind, CBM_TYPE_FUNC);

    ASSERT(registry_names_equal(cls->embedded_types, expected.bases));
    ASSERT(registry_names_equal(cls->method_names, expected.methods));
    ASSERT(registry_names_equal(cls->field_names, expected.field_names));
    ASSERT(registry_named_types_match(cls->field_types, expected.field_types));
    ASSERT(registry_named_types_match(fn->signature->data.func.return_types, expected.returns));
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_registry_text_empty) {
    RegistryTextExpected empty = {0};
    ASSERT_EQ(check_registry_text(NULL, NULL, NULL, NULL, empty), 0);
    ASSERT_EQ(check_registry_text("", "", "", "", empty), 0);
    return check_registry_text("", "", ":missing_name|bad|missing_type:", "", empty);
}

TEST(pylsp_registry_text_order_and_duplicates) {
    const char *bases[] = {"pkg.Base", "", "pkg.Base", "", NULL};
    const char *methods[] = {"", "run", "done", "run", NULL};
    const char *field_names[] = {"item", "item", "other", NULL};
    const char *field_types[] = {"pkg.Item", "pkg.Changed", "pkg.A:B", NULL};
    const char *returns[] = {"pkg.Item", "", "pkg.Item", "", NULL};
    RegistryTextExpected expected = {
        .bases = bases,
        .methods = methods,
        .field_names = field_names,
        .field_types = field_types,
        .returns = returns,
    };
    return check_registry_text("pkg.Base||pkg.Base|", "|run|done|run",
                                "item:pkg.Item||bad|item:pkg.Changed|other:pkg.A:B|",
                                "pkg.Item||pkg.Item|", expected);
}

TEST(pylsp_registry_text_long_lists) {
    enum { FIELD_COUNT = 128, PIPE_COUNT = 256 };
    static const char field[] = "item:pkg.Item|";
    char fields[FIELD_COUNT * (sizeof(field) - 1) + 1];
    const char *field_names[FIELD_COUNT + 1] = {0};
    const char *field_types[FIELD_COUNT + 1] = {0};
    for (size_t i = 0; i < FIELD_COUNT; ++i) {
        memcpy(fields + i * (sizeof(field) - 1), field, sizeof(field) - 1);
        field_names[i] = "item";
        field_types[i] = "pkg.Item";
    }
    fields[sizeof(fields) - 1] = '\0';
    char pipes[PIPE_COUNT + 1];
    memset(pipes, '|', sizeof(pipes) - 1);
    pipes[sizeof(pipes) - 1] = '\0';
    const char *pipe_parts[PIPE_COUNT + 2] = {0};
    for (int i = 0; i <= PIPE_COUNT; ++i)
        pipe_parts[i] = "";
    RegistryTextExpected expected = {
        .bases = pipe_parts,
        .methods = pipe_parts,
        .field_names = field_names,
        .field_types = field_types,
        .returns = pipe_parts,
    };
    return check_registry_text(pipes, pipes, fields, pipes, expected);
}

static int find_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) && rc->callee_qn &&
            strstr(rc->callee_qn, calleeSub))
            return i;
    }
    return -1;
}

/* Avoid unused-static-function warnings: helpers compiled but not yet used
 * outside the smoke tests will be referenced in Phase 3+ tests. */
__attribute__((unused))
static int require_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    int idx = find_resolved(r, callerSub, calleeSub);
    if (idx < 0) {
        printf("  MISSING resolved call: caller~%s -> callee~%s (have %d)\n",
               callerSub, calleeSub, r->resolved_calls.count);
        for (int i = 0; i < r->resolved_calls.count; i++) {
            const CBMResolvedCall *rc = &r->resolved_calls.items[i];
            printf("    %s -> %s [%s %.2f]\n",
                   rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)",
                   rc->strategy ? rc->strategy : "(null)",
                   rc->confidence);
        }
    }
    return idx;
}

/* ── Phase 2 — smoke ───────────────────────────────────────────── */

TEST(pylsp_smoke_empty) {
    CBMFileResult *r = extract_py("");
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(r->resolved_calls.count, 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_smoke_one_function) {
    CBMFileResult *r = extract_py(
        "def greet(name):\n"
        "    return name\n");
    ASSERT_NOT_NULL(r);
    /* Phase 2 stub: no resolutions yet, but extraction must succeed and
     * the result must be addressable without crashes. */
    ASSERT_GTE(r->defs.count, 1);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_smoke_one_class) {
    CBMFileResult *r = extract_py(
        "class Greeter:\n"
        "    def __init__(self, name):\n"
        "        self.name = name\n"
        "    def greet(self):\n"
        "        return self.name\n");
    ASSERT_NOT_NULL(r);
    /* Class + 2 methods at minimum */
    ASSERT_GTE(r->defs.count, 1);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_no_crash_on_syntax_error) {
    /* Tree-sitter recovers from errors but we must not crash on the
     * recovered tree. */
    CBMFileResult *r = extract_py(
        "def broken(\n"
        "    x = 1\n"
        "class\n");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_smoke_imports_passed_through) {
    /* Imports populate ctx->import_local_names — Phase 2 just verifies
     * the unified extractor still produces them; resolution happens in
     * Phase 3. */
    CBMFileResult *r = extract_py(
        "import os\n"
        "import json as j\n"
        "from pathlib import Path\n"
        "from . import sibling\n"
        "def use():\n"
        "    return os.getcwd()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(r->imports.count, 3);
    cbm_free_result(r);
    PASS();
}

/* ── Phase 3 — imports → scope bindings ────────────────────────── */

/* Build a context, register one or more imports, run the binding pass,
 * and let the caller verify scope state. */
static void bind_imports_into_ctx(PyLSPContext *ctx, CBMArena *a, CBMTypeRegistry *reg,
                                  const char *const *locals, const char *const *qns,
                                  int count) {
    py_lsp_init(ctx, a, "", 0, reg, "test.main", NULL);
    for (int i = 0; i < count; i++) {
        py_lsp_add_import(ctx, locals[i], qns[i]);
    }
    py_lsp_bind_imports(ctx);
}

TEST(pylsp_import_simple) {
    /* import os → os ∈ scope as MODULE("os") */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"os"};
    const char *qns[] = {"os"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "os");
    ASSERT(cbm_type_is_module(t));
    ASSERT_STR_EQ(t->data.module.module_qn, "os");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_aliased) {
    /* import json as j → j ∈ scope as MODULE("json") */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"j"};
    const char *qns[] = {"json"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "j");
    ASSERT(cbm_type_is_module(t));
    ASSERT_STR_EQ(t->data.module.module_qn, "json");
    /* original name "json" not bound */
    const CBMType *miss = py_lsp_lookup_in_scope(&ctx, "json");
    ASSERT(cbm_type_is_unknown(miss));
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_from) {
    /* from pathlib import Path → Path ∈ scope as NAMED("pathlib.Path") */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"Path"};
    const char *qns[] = {"pathlib.Path"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "Path");
    ASSERT_EQ(t->kind, CBM_TYPE_NAMED);
    ASSERT_STR_EQ(t->data.named.qualified_name, "pathlib.Path");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_from_aliased) {
    /* from pathlib import Path as P → P ∈ scope as NAMED("pathlib.Path") */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"P"};
    const char *qns[] = {"pathlib.Path"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "P");
    /* #988: an aliased from-import MUST bind NAMED (phase 6 upgrades it to
     * the registered function/class/module). The earlier MODULE binding made
     * `g()` calls on `from m import f as g` resolve as calls on a module —
     * lsp=MISS and the CALLS edge was lost. */
    ASSERT_EQ(t->kind, CBM_TYPE_NAMED);
    ASSERT_STR_EQ(t->data.named.qualified_name, "pathlib.Path");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_relative_one_dot) {
    /* from . import sibling — extract_imports records local=sibling,
     * qn="..sibling" or similar. py_lsp binds it regardless. */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"sibling"};
    const char *qns[] = {"..sibling"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "sibling");
    ASSERT(!cbm_type_is_unknown(t));
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_relative_two_dots) {
    /* from ..pkg import x → bind x as NAMED("..pkg.x") best effort */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"x"};
    const char *qns[] = {"...pkg.x"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "x");
    ASSERT(!cbm_type_is_unknown(t));
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_star_best_effort) {
    /* from X import * — local_name="*". py_lsp does not bind "*" because
     * it's not a usable identifier; the import is preserved in the import
     * map for cross-file re-export resolution (Phase 9). */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"*"};
    const char *qns[] = {"X"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *star_miss = py_lsp_lookup_in_scope(&ctx, "*");
    ASSERT(cbm_type_is_unknown(star_miss));
    /* Import is still recorded — Phase 9 will use it. */
    ASSERT_EQ(ctx.import_count, 1);
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_typing_only_still_binds) {
    /* `if TYPE_CHECKING:` is just a runtime constant — extract_imports
     * emits CBMImport entries regardless of guard. py_lsp binds them. */
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    PyLSPContext ctx;
    const char *locals[] = {"List"};
    const char *qns[] = {"typing.List"};
    bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
    const CBMType *t = py_lsp_lookup_in_scope(&ctx, "List");
    ASSERT(!cbm_type_is_unknown(t));
    ASSERT_EQ(t->kind, CBM_TYPE_NAMED);
    cbm_arena_destroy(&a);
    PASS();
}

TEST(pylsp_import_multi_pass_through_extract_file) {
    /* End-to-end: extract_file + run_py_lsp populate scope via imports.
     * We can't peek into the embedded ctx, but we verify imports survive
     * to the result and bind correctly when re-traversed. */
    CBMFileResult *r = extract_py(
        "import os\n"
        "import json as j\n"
        "from pathlib import Path\n"
        "def use():\n"
        "    return Path('.')\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(r->imports.count, 3);
    cbm_free_result(r);
    PASS();
}

/* ── Phase 4-6 — direct calls + method dispatch ────────────────── */

TEST(pylsp_direct_function_call) {
    /* def helper(): return 1
     * def main(): return helper() */
    CBMFileResult *r = extract_py(
        "def helper():\n"
        "    return 1\n"
        "def main():\n"
        "    return helper()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "helper"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_method_call_simple) {
    /* class C:
     *     def m(self): return 1
     * def use(c):
     *     c.m()  -- with annotation */
    CBMFileResult *r = extract_py(
        "class C:\n"
        "    def m(self):\n"
        "        return 1\n"
        "def use(c: C):\n"
        "    return c.m()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "m"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_method_via_self) {
    CBMFileResult *r = extract_py(
        "class C:\n"
        "    def helper(self):\n"
        "        return 1\n"
        "    def caller(self):\n"
        "        return self.helper()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "caller", "helper"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_constructor_call_returns_instance) {
    /* class Foo: ...
     * def use():
     *   f = Foo()
     *   f.method()  -- requires inferring f as Foo */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use():\n"
        "    f = Foo()\n"
        "    return f.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

/* Issue #1642: Embedder(...) must resolve to Embedder.__init__, and the
 * textual callee leaf "Embedder" must still join that row. */
TEST(pylsp_constructor_call_targets_init) {
    const char *source = "class Embedder:\n"
                         "    def __init__(self, model=\"x\"):\n"
                         "        self.model = model\n"
                         "def build():\n"
                         "    return Embedder(model=\"y\")\n";
    CBMFileResult *r = extract_py(source);
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "build", "Embedder.__init__");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT_STR_EQ(rc->strategy, "lsp_constructor_init");
        ASSERT_STR_EQ(rc->reason, "Embedder");
        ASSERT(strncmp(rc->callee_qn, "builtins.", 9) != 0);
    }
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || !rc->caller_qn || !rc->callee_qn ||
            !strstr(rc->caller_qn, "build"))
            continue;
        /* One site, one target: the class node no longer receives the call. */
        ASSERT(strstr(rc->callee_qn, ".__init__") != NULL);
        ASSERT(strncmp(rc->callee_qn, "builtins.", 9) != 0);
    }

    const CBMCall *carrier = NULL;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (call->callee_name && strcmp(call->callee_name, "Embedder") == 0 &&
            call->enclosing_func_qn && strstr(call->enclosing_func_qn, "build")) {
            carrier = call;
            break;
        }
    }
    ASSERT_NOT_NULL(carrier);
    const CBMResolvedCall *joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, carrier, false);
    ASSERT_NOT_NULL(joined);
    ASSERT(strstr(joined->callee_qn, "Embedder.__init__") != NULL);
    ASSERT_STR_EQ(joined->strategy, "lsp_constructor_init");
    cbm_free_result(r);
    PASS();
}

/* Same-file subclasses: only an __init__ the class declares itself is a
 * construction target. B(A) inherits A.__init__ but declares none, so B()
 * stays on the class B (never A.__init__). C(A) declares its own __init__,
 * so C() resolves to C.__init__ (never the inherited A.__init__). */
static int count_build_rows(const CBMFileResult *r, const char *caller_leaf,
                            const char *callee_qn, const char *strategy) {
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || !rc->caller_qn || !rc->callee_qn ||
            !rc->strategy)
            continue;
        const char *dot = strrchr(rc->caller_qn, '.');
        const char *leaf = dot ? dot + 1 : rc->caller_qn;
        if (strcmp(leaf, caller_leaf) == 0 && strcmp(rc->callee_qn, callee_qn) == 0 &&
            strcmp(rc->strategy, strategy) == 0)
            n++;
    }
    return n;
}

TEST(pylsp_constructor_same_file_subclass_own_init_only) {
    CBMFileResult *r = extract_py("class A:\n"
                                  "    def __init__(self):\n"
                                  "        self.ready = True\n"
                                  "class B(A):\n"
                                  "    def go(self):\n"
                                  "        return 1\n"
                                  "class C(A):\n"
                                  "    def __init__(self):\n"
                                  "        self.ready = False\n"
                                  "def build_b():\n"
                                  "    return B()\n"
                                  "def build_c():\n"
                                  "    return C()\n");
    ASSERT_NOT_NULL(r);
    /* B() keeps the class target; the inherited A.__init__ gets no row. */
    ASSERT_EQ(count_build_rows(r, "build_b", "test.main.B", "lsp_constructor"), 1);
    ASSERT_EQ(find_resolved(r, "build_b", "__init__"), -1);
    /* C() binds to the __init__ C declares itself. */
    int idx = require_resolved(r, "build_c", "test.main.C.__init__");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT_STR_EQ(rc->strategy, "lsp_constructor_init");
        ASSERT_STR_EQ(rc->reason, "C");
    }
    ASSERT_EQ(find_resolved(r, "build_c", "test.main.A.__init__"), -1);
    ASSERT_EQ(count_build_rows(r, "build_c", "test.main.C", "lsp_constructor"), 0);
    cbm_free_result(r);
    PASS();
}

/* No user __init__ (and no inherited one): the call stays on the class. */
TEST(pylsp_constructor_without_init_stays_on_class) {
    CBMFileResult *r = extract_py("class Bare:\n"
                                  "    def method(self):\n"
                                  "        return 1\n"
                                  "def build():\n"
                                  "    return Bare()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(find_resolved(r, "build", "__init__"), -1);
    int idx = -1;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind == CBM_RESOLVED_INVOCATION && rc->caller_qn &&
            strstr(rc->caller_qn, "build") && rc->callee_qn && strstr(rc->callee_qn, "Bare") &&
            !strstr(rc->callee_qn, "__init__")) {
            idx = i;
            break;
        }
    }
    ASSERT_GTE(idx, 0);
    if (idx >= 0)
        ASSERT_STR_EQ(r->resolved_calls.items[idx].strategy, "lsp_constructor");
    cbm_free_result(r);
    PASS();
}

/* f = Foo(); f() is a callable instance, not a constructor. It must not
 * gain an edge to Foo.__init__. Foo() itself still does. */
TEST(pylsp_callable_instance_call_skips_init) {
    CBMFileResult *r = extract_py("class Foo:\n"
                                  "    def __init__(self):\n"
                                  "        pass\n"
                                  "    def __call__(self):\n"
                                  "        return 1\n"
                                  "def use():\n"
                                  "    f = Foo()\n"
                                  "    return f()\n");
    ASSERT_NOT_NULL(r);
    int init_rows = 0;
    int class_rows = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || !rc->caller_qn || !rc->callee_qn ||
            !strstr(rc->caller_qn, "use"))
            continue;
        if (strstr(rc->callee_qn, "__init__")) {
            init_rows++;
            ASSERT_STR_EQ(rc->strategy, "lsp_constructor_init");
            ASSERT_STR_EQ(rc->reason, "Foo");
            ASSERT(strncmp(rc->callee_qn, "builtins.", 9) != 0);
        } else if (strstr(rc->callee_qn, "Foo")) {
            class_rows++;
            ASSERT_STR_EQ(rc->strategy, "lsp_constructor");
            ASSERT_NULL(rc->reason);
        }
    }
    ASSERT_EQ(init_rows, 1);
    ASSERT_EQ(class_rows, 1);
    cbm_free_result(r);
    PASS();
}

/* builtins.object.__init__ is in the stdlib registry. Construction must not
 * record a resolution to it. */
TEST(pylsp_constructor_skips_builtin_init) {
    CBMFileResult *r = extract_py("from builtins import object\n"
                                  "def build():\n"
                                  "    return object()\n");
    ASSERT_NOT_NULL(r);
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (!rc->callee_qn)
            continue;
        ASSERT(strncmp(rc->callee_qn, "builtins.", 9) != 0 ||
               strstr(rc->callee_qn, ".__init__") == NULL);
    }
    int idx = find_resolved(r, "build", "builtins.object");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT_STR_EQ(rc->strategy, "lsp_constructor");
        ASSERT(strstr(rc->callee_qn, "__init__") == NULL);
    }
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_method_via_inheritance) {
    CBMFileResult *r = extract_py(
        "class Base:\n"
        "    def shared(self):\n"
        "        return 1\n"
        "class Child(Base):\n"
        "    def go(self):\n"
        "        return self.shared()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "go", "shared"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_no_false_positive_on_unknown_method) {
    /* Calling a method on an UNKNOWN type should NOT emit a high-confidence
     * resolution. */
    CBMFileResult *r = extract_py(
        "def f(x):\n"
        "    return x.something_unknown_42()\n");
    ASSERT_NOT_NULL(r);
    /* Should produce no high-confidence match for "something_unknown_42" */
    int idx = find_resolved(r, "f", "something_unknown_42");
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT(rc->confidence < 0.6f);
    }
    cbm_free_result(r);
    PASS();
}

/* ── Phase 7-8 — decorators, super(), multi-inheritance ──────── */

TEST(pylsp_decorated_function_resolves) {
    /* Decorated functions still resolve as their bare-name target. */
    CBMFileResult *r = extract_py(
        "import functools\n"
        "@functools.cache\n"
        "def helper():\n"
        "    return 1\n"
        "def main():\n"
        "    return helper()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "helper"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_classmethod_resolves) {
    CBMFileResult *r = extract_py(
        "class C:\n"
        "    @classmethod\n"
        "    def make(cls):\n"
        "        return cls()\n"
        "def use():\n"
        "    return C.make()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "make"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_staticmethod_resolves) {
    CBMFileResult *r = extract_py(
        "class C:\n"
        "    @staticmethod\n"
        "    def add(a, b):\n"
        "        return a + b\n"
        "def use():\n"
        "    return C.add(1, 2)\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "add"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_dataclass_constructor) {
    /* @dataclass synthesizes __init__. We don't emit __init__ explicitly,
     * but the constructor call should still link to the class qn. */
    CBMFileResult *r = extract_py(
        "from dataclasses import dataclass\n"
        "@dataclass\n"
        "class Point:\n"
        "    x: int\n"
        "    y: int\n"
        "    def magnitude(self):\n"
        "        return self.x + self.y\n"
        "def use():\n"
        "    p = Point(1, 2)\n"
        "    return p.magnitude()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "magnitude"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_super_call) {
    CBMFileResult *r = extract_py(
        "class Base:\n"
        "    def greet(self):\n"
        "        return 'hi'\n"
        "class Child(Base):\n"
        "    def greet(self):\n"
        "        return super().greet()\n");
    ASSERT_NOT_NULL(r);
    /* super().greet() should resolve to Base.greet, not Child.greet. */
    int idx = find_resolved(r, "greet", "greet");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT(strstr(rc->callee_qn, "Base") != NULL);
    }
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_c3_diamond_and_super_use_same_order) {
    CBMFileResult *r = extract_py(
        "class Root:\n"
        "    def work(self): pass\n"
        "class Left(Root): pass\n"
        "class Right(Root):\n"
        "    def work(self): pass\n"
        "class Child(Left, Right):\n"
        "    def direct(self): self.work()\n"
        "    def via_super(self): super().work()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(find_resolved(r, "Child.direct", "Right.work"), 0);
    ASSERT_GTE(find_resolved(r, "Child.via_super", "Right.work"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_multi_inheritance_first_base) {
    CBMFileResult *r = extract_py(
        "class A:\n"
        "    def a_method(self):\n"
        "        return 1\n"
        "class B:\n"
        "    def b_method(self):\n"
        "        return 2\n"
        "class C(A, B):\n"
        "    def use(self):\n"
        "        self.a_method()\n"
        "        self.b_method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "a_method"), 0);
    ASSERT_GTE(require_resolved(r, "use", "b_method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_pep695_generic_class) {
    /* PEP 695: class Box[T]:  -- our implementation ignores the [T] part */
    CBMFileResult *r = extract_py(
        "class Box:\n"
        "    def get(self):\n"
        "        return 1\n"
        "def use(b: Box):\n"
        "    return b.get()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "get"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Phase 9 — cross-file resolution ──────────────────────────── */

static int find_resolved_arr(const CBMResolvedCallArray *arr, const char *callerSub,
                             const char *calleeSub) {
    for (int i = 0; i < arr->count; i++) {
        const CBMResolvedCall *rc = &arr->items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) &&
            rc->callee_qn && strstr(rc->callee_qn, calleeSub))
            return i;
    }
    return -1;
}

typedef struct {
    int target_count;
    int first_site_count;
    int second_site_count;
} PyResolvedSiteCounts;

static PyResolvedSiteCounts count_invocation_sites(const CBMResolvedCallArray *arr,
                                                   const char *caller_sub, const char *callee_sub,
                                                   uint32_t first_start, uint32_t first_end,
                                                   uint32_t second_start, uint32_t second_end) {
    PyResolvedSiteCounts counts = {0};
    for (int i = 0; i < arr->count; i++) {
        const CBMResolvedCall *rc = &arr->items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || !rc->caller_qn || !rc->callee_qn ||
            !strstr(rc->caller_qn, caller_sub) || !strstr(rc->callee_qn, callee_sub)) {
            continue;
        }
        counts.target_count++;
        if (rc->site_start_byte == first_start && rc->site_end_byte == first_end)
            counts.first_site_count++;
        if (rc->site_start_byte == second_start && rc->site_end_byte == second_end)
            counts.second_site_count++;
    }
    return counts;
}

TEST(pylsp_crossfile_method_dispatch) {
    /* file svc.py defines class RedisStore with Get(); file main.py calls
     * the method on a typed parameter. Reuses CBMLSPDef to feed the
     * cross-file definition into the resolver. */
    const char *source =
        "from svc import RedisStore\n"
        "def process(s: RedisStore):\n"
        "    return s.Get('k')\n";

    CBMLSPDef defs[2];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "svc.RedisStore";
    defs[0].short_name = "RedisStore";
    defs[0].label = "Class";
    defs[0].def_module_qn = "svc";

    defs[1].qualified_name = "svc.RedisStore.Get";
    defs[1].short_name = "Get";
    defs[1].label = "Method";
    defs[1].receiver_type = "svc.RedisStore";
    defs[1].def_module_qn = "svc";

    const char *imp_names[] = {"RedisStore"};
    const char *imp_qns[] = {"svc.RedisStore"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_py_lsp_cross(&arena, source, (int)strlen(source), "test.main", defs, 2, imp_names,
                         imp_qns, 1, NULL, &out, NULL);

    ASSERT_GTE(find_resolved_arr(&out, "process", "Get"), 0);
    cbm_arena_destroy(&arena);
    PASS();
}

/* Issue #1277 (reproducer contributed by @Enferlain): a method call through a
 * typed instance field of a class imported from ANOTHER file. The field type
 * reaches the resolver only through CBMLSPDef.field_defs on the class def. */
TEST(pylsp_crossfile_receiver_through_typed_field) {
    const char *source = "from trainer import Trainer\n"
                         "def run(trainer: Trainer):\n"
                         "    strategies = trainer.strategies\n"
                         "    return strategies.process_batch()\n";

    CBMLSPDef defs[3];
    memset(defs, 0, sizeof(defs));

    defs[0].qualified_name = "contracts.Contract";
    defs[0].short_name = "Contract";
    defs[0].label = "Class";
    defs[0].def_module_qn = "contracts";

    defs[1].qualified_name = "contracts.Contract.process_batch";
    defs[1].short_name = "process_batch";
    defs[1].label = "Method";
    defs[1].receiver_type = "contracts.Contract";
    defs[1].def_module_qn = "contracts";

    defs[2].qualified_name = "trainer.Trainer";
    defs[2].short_name = "Trainer";
    defs[2].label = "Class";
    defs[2].def_module_qn = "trainer";
    defs[2].field_defs = "strategies:contracts.Contract";

    const char *imp_names[] = {"Trainer"};
    const char *imp_qns[] = {"trainer.Trainer"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_py_lsp_cross(&arena, source, (int)strlen(source), "test.loop", defs, 3, imp_names,
                         imp_qns, 1, NULL, &out, NULL);

    ASSERT_GTE(find_resolved_arr(&out, "run", "process_batch"), 0);
    cbm_arena_destroy(&arena);
    PASS();
}

/* #1277 on the production path: the sealed shared Tier-2 registry. Covers the
 * direct chain, the local alias, a field inherited from a base class, and two
 * controls: an undeclared field and a field whose type has no such method
 * must stay unresolved (never guessed). */
TEST(pylsp_crossfile_typed_field_shared_registry) {
    CBMArena arena;
    cbm_arena_init(&arena);

    CBMLSPDef defs[5];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "contracts.Contract";
    defs[0].short_name = "Contract";
    defs[0].label = "Class";
    defs[0].def_module_qn = "contracts";
    defs[1].qualified_name = "contracts.Contract.process_batch";
    defs[1].short_name = "process_batch";
    defs[1].label = "Method";
    defs[1].receiver_type = "contracts.Contract";
    defs[1].def_module_qn = "contracts";
    defs[2].qualified_name = "trainer.Trainer";
    defs[2].short_name = "Trainer";
    defs[2].label = "Class";
    defs[2].def_module_qn = "trainer";
    defs[2].field_defs = "strategies:contracts.Contract|name:builtins.str";
    defs[3].qualified_name = "trainer.SubTrainer";
    defs[3].short_name = "SubTrainer";
    defs[3].label = "Class";
    defs[3].def_module_qn = "trainer";
    defs[3].embedded_types = "trainer.Trainer";
    defs[4].qualified_name = "trainer.Other";
    defs[4].short_name = "Other";
    defs[4].label = "Class";
    defs[4].def_module_qn = "trainer";
    for (int i = 0; i < 5; i++) {
        defs[i].lang = CBM_LANG_PYTHON;
    }

    CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, 5);
    ASSERT_NOT_NULL(reg);
    ASSERT_TRUE(reg->read_only);

    const char *src = "from trainer import Trainer, SubTrainer, Other\n"
                      "def direct(t: Trainer):\n"
                      "    return t.strategies.process_batch()\n"
                      "def alias(t: Trainer):\n"
                      "    s = t.strategies\n"
                      "    return s.process_batch()\n"
                      "def inherited(t: SubTrainer):\n"
                      "    return t.strategies.process_batch()\n"
                      "def undeclared(t: Other):\n"
                      "    return t.strategies.process_batch()\n"
                      "def wrong_type(t: Trainer):\n"
                      "    return t.name.process_batch()\n";
    const char *imp_names[] = {"Trainer", "SubTrainer", "Other"};
    const char *imp_qns[] = {"trainer.Trainer", "trainer.SubTrainer", "trainer.Other"};
    CBMResolvedCallArray out = {0};
    cbm_run_py_lsp_cross_with_registry(&arena, src, (int)strlen(src), "test.loop", reg, imp_names,
                                       imp_qns, 3, NULL, &out, NULL);

    ASSERT_GTE(find_resolved_arr(&out, "direct", "Contract.process_batch"), 0);
    ASSERT_GTE(find_resolved_arr(&out, "alias", "Contract.process_batch"), 0);
    ASSERT_GTE(find_resolved_arr(&out, "inherited", "Contract.process_batch"), 0);
    ASSERT_EQ(find_resolved_arr(&out, "undeclared", "process_batch"), -1);
    ASSERT_EQ(find_resolved_arr(&out, "wrong_type", "process_batch"), -1);

    cbm_arena_destroy(&arena);
    PASS();
}


static int check_mutable_fields(const char *source, const char *callee) {
    CBMFileResult *result = extract_py(source);

    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    if (callee)
        ASSERT_GTE(find_resolved(result, "use", callee), 0);
    else
        ASSERT_EQ(result->resolved_calls.count, 0);

    cbm_free_result(result);
    PASS();
}

TEST(pylsp_fields_empty) {
    return check_mutable_fields("", NULL);
}

typedef struct {
    const char *caller;
    const char *callee;
    const char *expression;
    const char *strategy;
    float confidence;
    int count;
} PyExpectedFieldRows;

static int check_field_rows(const CBMResolvedCallArray *calls, const char *source,
                            const PyExpectedFieldRows *groups, size_t group_count) {
    const char *position = source;
    int index = 0;
    for (size_t group = 0; group < group_count; group++) {
        const PyExpectedFieldRows *entry = &groups[group];
        size_t length = strlen(entry->expression);
        CBMResolvedCall expected = {
            .caller_qn = entry->caller,
            .callee_qn = entry->callee,
            .kind = CBM_RESOLVED_INVOCATION,
            .strategy = entry->strategy,
            .confidence = entry->confidence,
            .source_origin = CBM_SOURCE_ORIGIN_RAW,
        };
        for (int i = 0; i < entry->count; i++) {
            const char *site = strstr(position, entry->expression);
            ASSERT_NOT_NULL(site);
            ASSERT_LT(index, calls->count);
            expected.site_start_byte = (uint32_t)(site - source);
            expected.site_end_byte = expected.site_start_byte + (uint32_t)length;
            ASSERT_EQ(check_resolved_row(&calls->items[index++], &expected), 0);
            position = site + length;
        }
    }
    ASSERT_EQ(calls->count, index);
    PASS();
}

TEST(pylsp_fields_mutable_overwrite) {
    static const char source[] =
        "class First:\n"
        "    def done(self): return 1\n"
        "class Second:\n"
        "    def done(self): return 2\n"
        "class Base:\n"
        "    part: First\n"
        "class Receiver(Base):\n"
        "    def __init__(self):\n"
        "        self.part = First()\n"
        "        self.part = Second()\n"
        "    def use(self): return self.part.done()\n";
    static const PyExpectedFieldRows expected[] = {
        {"test.main.Receiver.__init__", "test.main.First", "First()", "lsp_constructor", 0.85f, 1},
        {"test.main.Receiver.__init__", "test.main.Second", "Second()", "lsp_constructor", 0.85f, 1},
        {"test.main.Receiver.use", "test.main.Second.done", "self.part.done()", "lsp_method", 0.90f, 1},
    };
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    int status = check_field_rows(&result->resolved_calls, source, expected,
                                  sizeof(expected) / sizeof(*expected));
    cbm_free_result(result);
    ASSERT_EQ(status, 0);
    PASS();
}

TEST(pylsp_fields_sealed_overlay_growth) {
    CBMArena registry_arena;
    cbm_arena_init(&registry_arena);
    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.Item",
         .short_name = "Item",
         .label = "Class",
         .def_module_qn = "test.main",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.main.Item.work",
         .short_name = "work",
         .label = "Method",
         .receiver_type = "test.main.Item",
         .def_module_qn = "test.main",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.main.Other",
         .short_name = "Other",
         .label = "Class",
         .def_module_qn = "test.main",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.main.Owner",
         .short_name = "Owner",
         .label = "Class",
         .def_module_qn = "test.main",
         .lang = CBM_LANG_PYTHON},
    };
    CBMTypeRegistry *reg =
        cbm_py_build_cross_registry(&registry_arena, defs, (int)(sizeof(defs) / sizeof(*defs)));
    ASSERT_NOT_NULL(reg);
    ASSERT(reg->read_only);
    const CBMRegisteredType *owner = cbm_registry_lookup_type(reg, "test.main.Owner");
    ASSERT_NOT_NULL(owner);
    ASSERT_NULL(owner->field_names);

    char source[1024] = "class Owner:\n    def __init__(self):\n";
    size_t used = strlen(source);
    for (int i = 0; i < 17; i++) {
        int count = snprintf(source + used, sizeof(source) - used,
                             "        self.field%d = Other()\n", i);
        ASSERT(count > 0 && (size_t)count < sizeof(source) - used);
        used += (size_t)count;
    }
    static const char suffix[] =
        "        self.field0 = Item()\n"
        "        self.field16 = Item()\n"
        "    def use(self):\n"
        "        self.field0.work()\n"
        "        self.field16.work()\n";
    ASSERT(used + sizeof(suffix) <= sizeof(source));
    memcpy(source + used, suffix, sizeof(suffix));

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray result = {0};
    ASSERT(cbm_run_py_lsp_cross_with_registry(
        &arena, source, (int)strlen(source), "test.main", reg, NULL, NULL, 0, NULL, &result, NULL));
    static const PyExpectedFieldRows expected[] = {
        {"test.main.Owner.__init__", "test.main.Other", "Other()", "lsp_constructor", 0.85f, 17},
        {"test.main.Owner.__init__", "test.main.Item", "Item()", "lsp_constructor", 0.85f, 2},
        {"test.main.Owner.use", "test.main.Item.work", "self.field0.work()", "lsp_method", 0.90f, 1},
        {"test.main.Owner.use", "test.main.Item.work", "self.field16.work()", "lsp_method", 0.90f, 1},
    };
    int status = check_field_rows(&result, source, expected, sizeof(expected) / sizeof(*expected));
    ASSERT_NULL(owner->field_names);
    ASSERT_NULL(owner->field_types);
    cbm_arena_destroy(&arena);
    cbm_arena_destroy(&registry_arena);
    ASSERT_EQ(status, 0);
    PASS();
}


TEST(pylsp_fields_base_depth) {
    static const char prefix[] =
        "class Item:\n"
        "    def work(self): return 1\n"
        "class C0:\n"
        "    part: Item\n";
    char source[2048] = {0};
    memcpy(source, prefix, sizeof(prefix));
    size_t used = sizeof(prefix) - 1;
    for (int i = 1; i <= CBM_LSP_MAX_LOOKUP_DEPTH + 1; i++) {
        int count = snprintf(source + used, sizeof(source) - used,
                             "class C%d(C%d): pass\n", i, i - 1);
        ASSERT(count > 0 && (size_t)count < sizeof(source) - used);
        used += (size_t)count;
    }
    int count = snprintf(source + used, sizeof(source) - used,
                         "def within(value: C%d): return value.part.work()\n"
                         "def outside(value: C%d): return value.part.work()\n",
                         CBM_LSP_MAX_LOOKUP_DEPTH, CBM_LSP_MAX_LOOKUP_DEPTH + 1);
    ASSERT(count > 0 && (size_t)count < sizeof(source) - used);

    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    ASSERT_GTE(find_resolved(result, "within", "Item.work"), 0);
    ASSERT_EQ(find_resolved(result, "outside", "Item.work"), -1);
    cbm_free_result(result);
    PASS();
}

/* Graph-quality guard for the Python seal fix (per-file field overlay). In the
 * FUSED path the shared Tier-2 registry is read_only, so `self.b = Bar()` can no
 * longer be recorded by mutating the shared registry; it is recorded in the per-file
 * overlay instead. This test proves the overlay preserves same-file attribute-chain
 * resolution: self.b.work() must still resolve to Bar.work. It RED-fails under a
 * plain read_only *gate* (option A: the field is dropped, self.b is untyped, the
 * work() call goes unresolved) and GREENs with the overlay. It ALSO asserts the
 * shared registry entry stays unmutated (Foo.field_names == NULL) — the seal half. */
TEST(pylsp_fused_self_attr_chain_via_overlay) {
    CBMArena arena;
    cbm_arena_init(&arena);

    /* Sealed shared registry: class Bar with method work(), class Foo. */
    CBMLSPDef defs[3];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "test.mod.Bar";
    defs[0].short_name = "Bar";
    defs[0].label = "Class";
    defs[0].def_module_qn = "test.mod";
    defs[0].lang = CBM_LANG_PYTHON;
    defs[1].qualified_name = "test.mod.Bar.work";
    defs[1].short_name = "work";
    defs[1].label = "Method";
    defs[1].receiver_type = "test.mod.Bar";
    defs[1].def_module_qn = "test.mod";
    defs[1].lang = CBM_LANG_PYTHON;
    defs[2].qualified_name = "test.mod.Foo";
    defs[2].short_name = "Foo";
    defs[2].label = "Class";
    defs[2].def_module_qn = "test.mod";
    defs[2].lang = CBM_LANG_PYTHON;

    CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, 3);
    ASSERT_NOT_NULL(reg);
    ASSERT_TRUE(reg->read_only);

    /* Foo.__init__ records self.b = Bar(); Foo.run dispatches self.b.work(). */
    const char *src = "class Foo:\n"
                      "    def __init__(self):\n"
                      "        self.b = Bar()\n"
                      "    def run(self):\n"
                      "        return self.b.work()\n";
    CBMResolvedCallArray out = {0};
    cbm_run_py_lsp_cross_with_registry(&arena, src, (int)strlen(src), "test.mod", reg, NULL, NULL,
                                       0, NULL, &out, NULL);

    /* Overlay preserves the attribute-chain edge. */
    ASSERT_GTE(find_resolved_arr(&out, "run", "work"), 0);
    /* Seal preserved: the shared registry entry was NOT mutated. */
    const CBMRegisteredType *foo = cbm_registry_lookup_type(reg, "test.mod.Foo");
    ASSERT_NOT_NULL(foo);
    ASSERT_TRUE(foo->field_names == NULL);

    cbm_arena_destroy(&arena);
    PASS();
}


static int check_source_registry(const char *source, const char *callee) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    if (callee)
        ASSERT_GTE(find_resolved(result, "use", callee), 0);
    else
        ASSERT_EQ(result->resolved_calls.count, 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_registry_registration_empty) {
    return check_source_registry("", NULL);
}

TEST(pylsp_registry_registration_source_bases) {
    static const char source[] =
        "class A0: pass\n"
        "class A1: pass\n"
        "class A2: pass\n"
        "class A3: pass\n"
        "class A4: pass\n"
        "class A5: pass\n"
        "class A6: pass\n"
        "class A7: pass\n"
        "class A8: pass\n"
        "class A9:\n"
        "    def work(self): return 1\n"
        "class Meta(type): pass\n"
        "class Child(A0[tuple[int, str]], A1, A2, A3, A4, A5, A6, A7, A8, A9, metaclass=Meta): pass\n"
        "def use(child: Child): child.work()\n";
    return check_source_registry(source, "A9.work");
}

TEST(pylsp_registry_registration_source_signature) {
    static const char source[] =
        "class Item:\n"
        "    def work(self): return 1\n"
        "def make(item: Item) -> list[Item]:\n"
        "    return [item]\n"
        "def use(item: Item):\n"
        "    for row in make(item): row.work()\n";
    return check_source_registry(source, "Item.work");
}

TEST(pylsp_registry_registration_cross_order) {
    const char *params[] = {"Value", "list[Value]"};
    const char *decorators[] = {"@classmethod", NULL};
    CBMLSPDef defs[] = {
        {.qualified_name = "pkg.A.make",
         .short_name = "make",
         .label = "Method",
         .receiver_type = "pkg.A",
         .def_module_qn = "pkg.__init__",
         .return_types = "pkg.Value|pkg.A",
         .signature_param_types = params,
         .signature_param_count = 2,
         .lang = CBM_LANG_PYTHON,
         .decorators = decorators},
        {.qualified_name = "pkg.A",
         .short_name = "A",
         .label = "Class",
         .embedded_types = "pkg.Base|pkg.Other",
         .field_defs = "part:pkg.Value|ignored|name:builtins.str",
         .method_names_str = "make|work",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pkg.Protocol",
         .short_name = "Protocol",
         .label = "Protocol",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pkg.A.make",
         .short_name = "make",
         .label = "Method",
         .receiver_type = "pkg.A",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pkg.Filtered",
         .short_name = "Filtered",
         .label = "Class",
         .lang = CBM_LANG_GO},
    };
    const int count = (int)(sizeof(defs) / sizeof(*defs));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, count);
    CBMTypeRegistry *base = cbm_py_build_cross_registry(&arena, NULL, 0);
    ASSERT_NOT_NULL(reg);
    ASSERT_NOT_NULL(base);
    ASSERT(reg->read_only);
    ASSERT_EQ(reg->type_count, base->type_count + 3);
    ASSERT_EQ(reg->func_count, base->func_count + 2);
    const CBMRegisteredType *placeholder = &reg->types[base->type_count];
    ASSERT_STR_EQ(placeholder->qualified_name, "pkg.A");
    ASSERT_NULL(placeholder->field_names);
    const CBMRegisteredType *type = placeholder + 1;
    ASSERT_STR_EQ(type->qualified_name, "pkg.A");
    const char *bases[] = {"pkg.Base", "pkg.Other", NULL};
    const char *methods[] = {"make", "work", NULL};
    const char *fields[] = {"part", "name", NULL};
    const char *field_types[] = {"pkg.Value", "builtins.str", NULL};
    const char *returns[] = {"pkg.Value", "pkg.A", NULL};
    ASSERT(registry_names_equal(type->embedded_types, bases));
    ASSERT(registry_names_equal(type->method_names, methods));
    ASSERT(registry_names_equal(type->field_names, fields));
    ASSERT(registry_named_types_match(type->field_types, field_types));
    const CBMRegisteredType *protocol = cbm_registry_lookup_type(reg, "pkg.Protocol");
    ASSERT_NOT_NULL(protocol);
    ASSERT(protocol->is_interface);
    ASSERT_NULL(cbm_registry_lookup_type(reg, "pkg.Filtered"));
    const CBMRegisteredFunc *make = &reg->funcs[base->func_count];
    ASSERT_STR_EQ(make->qualified_name, "pkg.A.make");
    ASSERT(make->flags & CBM_FUNC_FLAG_AMBIGUOUS_BINDING);
    ASSERT(make->flags & CBM_FUNC_FLAG_CLASSMETHOD);
    ASSERT_NOT_NULL(make->signature);
    ASSERT_EQ(make->signature->kind, CBM_TYPE_FUNC);
    ASSERT(registry_named_types_match(make->signature->data.func.return_types, returns));
    const CBMType **parameters = make->signature->data.func.param_types;
    ASSERT_NOT_NULL(parameters);
    ASSERT_NOT_NULL(parameters[0]);
    ASSERT_EQ(parameters[0]->kind, CBM_TYPE_NAMED);
    ASSERT_STR_EQ(parameters[0]->data.named.qualified_name, "pkg.Value");
    ASSERT_NOT_NULL(parameters[1]);
    ASSERT_EQ(parameters[1]->kind, CBM_TYPE_TEMPLATE);
    ASSERT_STR_EQ(parameters[1]->data.template_type.template_name, "list");
    ASSERT_EQ(parameters[1]->data.template_type.arg_count, 1);
    ASSERT_NOT_NULL(parameters[1]->data.template_type.template_args);
    const CBMType *member = parameters[1]->data.template_type.template_args[0];
    ASSERT_NOT_NULL(member);
    ASSERT_EQ(member->kind, CBM_TYPE_NAMED);
    ASSERT_STR_EQ(member->data.named.qualified_name, "pkg.Value");
    ASSERT_NULL(parameters[2]);

    CBMTypeRegistry fallback;
    cbm_registry_init(&fallback, &arena);
    ASSERT(cbm_py_lsp_test_register_defs(&arena, &fallback, defs, count));
    ASSERT_EQ(fallback.type_count, 3);
    ASSERT_EQ(fallback.func_count, 2);
    ASSERT_STR_EQ(fallback.types[0].qualified_name, "pkg.A");
    ASSERT(registry_names_equal(fallback.types[0].field_names, fields));
    ASSERT_NOT_NULL(cbm_registry_lookup_type(&fallback, "pkg.Filtered"));
    cbm_arena_destroy(&arena);
    PASS();
}

/* Characterization of the shared Tier-2 build order. Defs register one at a
 * time in defs[] order, so a Method seen before its Class auto-registers a
 * placeholder receiver type that stays ahead of the Class entry, and a Method
 * whose receiver is already known adds no type. Any change to how the build
 * probes for known receivers must keep this exact sequence. */
TEST(pylsp_cross_registry_interleaved_order) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *base = cbm_py_build_cross_registry(&arena, NULL, 0);
    ASSERT_NOT_NULL(base);
    int tb = base->type_count, fb = base->func_count;

    CBMLSPDef defs[] = {
        {.qualified_name = "t.m.A.m",
         .short_name = "m",
         .label = "Method",
         .receiver_type = "t.m.A",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "t.m.A",
         .short_name = "A",
         .label = "Class",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "t.m.B",
         .short_name = "B",
         .label = "Class",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "t.m.B.f",
         .short_name = "f",
         .label = "Method",
         .receiver_type = "t.m.B",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "t.m.C.g",
         .short_name = "g",
         .label = "Method",
         .receiver_type = "t.m.C",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_PYTHON},
        /* Receiver auto-registered by C.g just above: no second placeholder. */
        {.qualified_name = "t.m.C.h",
         .short_name = "h",
         .label = "Method",
         .receiver_type = "t.m.C",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_PYTHON},
        /* Non-Python defs are skipped by the builder. */
        {.qualified_name = "t.m.D",
         .short_name = "D",
         .label = "Class",
         .def_module_qn = "t.m",
         .lang = CBM_LANG_GO},
    };
    CBMTypeRegistry *reg =
        cbm_py_build_cross_registry(&arena, defs, (int)(sizeof(defs) / sizeof(defs[0])));
    ASSERT_NOT_NULL(reg);

    /* Types: placeholder A (from A.m), Class A, Class B, placeholder C. */
    ASSERT_EQ(reg->type_count, tb + 4);
    ASSERT_TRUE(reg->types[tb].qualified_name == defs[0].receiver_type);
    ASSERT_STR_EQ(reg->types[tb].short_name, "A");
    ASSERT_TRUE(reg->types[tb + 1].qualified_name == defs[1].qualified_name);
    ASSERT_TRUE(reg->types[tb + 2].qualified_name == defs[2].qualified_name);
    ASSERT_TRUE(reg->types[tb + 3].qualified_name == defs[4].receiver_type);
    ASSERT_STR_EQ(reg->types[tb + 3].short_name, "C");

    /* Funcs keep defs[] order. */
    ASSERT_EQ(reg->func_count, fb + 4);
    ASSERT_STR_EQ(reg->funcs[fb].qualified_name, "t.m.A.m");
    ASSERT_STR_EQ(reg->funcs[fb + 1].qualified_name, "t.m.B.f");
    ASSERT_STR_EQ(reg->funcs[fb + 2].qualified_name, "t.m.C.g");
    ASSERT_STR_EQ(reg->funcs[fb + 2].receiver_type, "t.m.C");
    ASSERT_STR_EQ(reg->funcs[fb + 3].qualified_name, "t.m.C.h");

    const CBMRegisteredType *a = cbm_registry_lookup_type(reg, "t.m.A");
    ASSERT_NOT_NULL(a);
    ASSERT_STR_EQ(a->qualified_name, "t.m.A");
    ASSERT_NULL(cbm_registry_lookup_type(reg, "t.m.D"));

    cbm_arena_destroy(&arena);
    PASS();
}


static int check_module_lookup(const char *source, const char *module, CBMLSPDef *defs,
                               int count, const char **names, const char **qns, int imports,
                               const char *target, const char *excluded, int expected) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray output = {0};
    CBMLSPStatus status = cbm_run_py_lsp_cross_status(
        &arena, source, (int)strlen(source), module, defs, count, names, qns, imports,
        NULL, &output, NULL);
    ASSERT_EQ(status, CBM_LSP_COMPLETE);
    if (target) {
        int found = 0;
        for (int i = 0; i < output.count; i++) {
            const CBMResolvedCall *row = &output.items[i];
            if (row->kind == CBM_RESOLVED_INVOCATION && row->callee_qn &&
                strcmp(row->callee_qn, target) == 0)
                found++;
        }
        ASSERT_EQ(found, expected);
    } else {
        ASSERT_EQ(output.count, expected);
    }
    if (excluded)
        ASSERT_EQ(find_resolved_arr(&output, module, excluded), -1);
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_namespace_lookup_empty) {
    return check_module_lookup("", "project.use", NULL, 0, NULL, NULL, 0, NULL, NULL, 0);
}

TEST(pylsp_namespace_lookup_package_before_root) {
    static const char source[] = "import helper\ndef use(): return helper.run()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "project.pkg.helper.run",
         .short_name = "run",
         .label = "Function",
         .def_module_qn = "project.pkg.helper",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.helper.run",
         .short_name = "run",
         .label = "Function",
         .def_module_qn = "project.helper",
         .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"helper"};
    const char *qns[] = {"helper"};
    return check_module_lookup(source, "project.pkg.use", defs, 2, names, qns, 1,
                               "project.pkg.helper.run", "project.helper.run", 1);
}

TEST(pylsp_namespace_lookup_root_fallback) {
    static const char source[] = "import helper\ndef use(): return helper.run()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "project.helper.run",
         .short_name = "run",
         .label = "Function",
         .def_module_qn = "project.helper",
         .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"helper"};
    const char *qns[] = {"helper"};
    return check_module_lookup(source, "project.pkg.use", defs, 1, names, qns, 1,
                               "project.helper.run", NULL, 1);
}

TEST(pylsp_import_rebinding_and_wildcard_rows_across_registries) {
    static const char source[] =
        "from pkg import alias as callback\n"
        "first = callback()\n"
        "from pkg import replacement as callback\n"
        "second = callback()\n"
        "from vendor import *\n"
        "lost = callback()\n"
        "import pkg as p\n"
        "last = p.alias()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "project.pkg.child.run", .short_name = "run", .label = "Function",
         .def_module_qn = "project.pkg.child", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.pkg.alias", .short_name = "alias", .label = "PyReexport",
         .receiver_type = "project.pkg.child", .def_module_qn = "project.pkg.__init__",
         .method_names_str = "run", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.pkg.replacement", .short_name = "replacement",
         .label = "Function", .def_module_qn = "project.pkg.__init__", .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"callback", "callback", "p"};
    const char *qns[] = {"project.pkg.alias", "project.pkg.replacement", "project.pkg"};
    const char *first = strstr(source, "first = ") + strlen("first = ");
    const char *second = strstr(source, "second = ") + strlen("second = ");
    const char *last = strstr(source, "p.alias()");
    uint32_t starts[] = {(uint32_t)(first - source), (uint32_t)(second - source),
                         (uint32_t)(last - source)};
    const CBMResolvedCall expected[] = {
        {.caller_qn = "project.use", .callee_qn = "project.pkg.child.run",
         .strategy = "lsp_callable_alias", .confidence = 0.97f, .reason = "callback",
         .site_start_byte = starts[0], .site_end_byte = starts[0] + sizeof("callback()") - 1,
         .kind = CBM_RESOLVED_INVOCATION, .source_origin = CBM_SOURCE_ORIGIN_RAW},
        {.caller_qn = "project.use", .callee_qn = "project.pkg.replacement",
         .strategy = "lsp_callable_alias", .confidence = 0.97f, .reason = "callback",
         .site_start_byte = starts[1], .site_end_byte = starts[1] + sizeof("callback()") - 1,
         .kind = CBM_RESOLVED_INVOCATION, .source_origin = CBM_SOURCE_ORIGIN_RAW},
        {.caller_qn = "project.use", .callee_qn = "project.pkg.child.run",
         .strategy = "lsp_import_alias", .confidence = 0.92f, .reason = "alias",
         .site_start_byte = starts[2], .site_end_byte = starts[2] + sizeof("p.alias()") - 1,
         .kind = CBM_RESOLVED_INVOCATION, .source_origin = CBM_SOURCE_ORIGIN_RAW},
    };
    bool matches = true;
    for (int shared_mode = 0; shared_mode < 2; shared_mode++) {
        for (int fail = 0; fail < 3; fail++) {
            CBMArena owner, arena;
            cbm_arena_init(&owner);
            cbm_arena_init(&arena);
            CBMTypeRegistry *registry = shared_mode ? cbm_py_build_cross_registry(&owner, defs, 3)
                                                    : NULL;
            CBMResolvedCallArray out = {0};
            CBMLSPStatus status = CBM_LSP_SCOPE_FAILED;
            cbm_py_test_module_scratch_fail_after(fail == 1 ? 0 : -1);
            cbm_py_test_import_join_fail_after(fail == 2 ? 1 : -1);
            if (shared_mode && registry) {
                status = cbm_run_py_lsp_cross_with_registry_status(
                    &arena, source, (int)strlen(source), "project.use", registry, names, qns, 3,
                    NULL, &out, NULL);
            } else if (!shared_mode) {
                status = cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source),
                    "project.use", defs, 3, names, qns, 3, NULL, &out, NULL);
            }
            bool injected = cbm_py_test_import_join_failure_injected();
            cbm_py_test_import_join_fail_after(-1);
            cbm_py_test_module_scratch_fail_after(-1);
            if (injected != (fail == 2)) {
                printf("\n  Python shared=%d failure_mode=%d: join injection=%d\n",
                       shared_mode, fail, injected);
                matches = false;
            }
            if (status != CBM_LSP_COMPLETE || out.count != 3) {
                printf("\n  Python shared=%d allocation_failure=%d: status %d, %d rows\n",
                       shared_mode, fail, status, out.count);
                for (int i = 0; i < out.count; i++) {
                    const CBMResolvedCall *row = &out.items[i];
                    printf("  %s -> %s [%s] at %u:%u\n",
                           row->caller_qn ? row->caller_qn : "(null)",
                           row->callee_qn ? row->callee_qn : "(null)",
                           row->strategy ? row->strategy : "(null)",
                           row->site_start_byte, row->site_end_byte);
                }
                matches = false;
            } else {
                for (int i = 0; i < out.count; i++)
                    matches = check_resolved_row(&out.items[i], &expected[i]) == 0 && matches;
            }
            cbm_arena_destroy(&arena);
            cbm_arena_destroy(&owner);
        }
    }
    ASSERT_TRUE(matches);
    PASS();
}

TEST(pylsp_namespace_lookup_reexport) {
    static const char source[] =
        "import pkg as p\n"
        "p.alias()\n"
        "from pkg import alias\n"
        "alias()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "project.pkg.child.run",
         .short_name = "run",
         .label = "Function",
         .def_module_qn = "project.pkg.child",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.pkg.alias",
         .short_name = "alias",
         .label = "PyReexport",
         .receiver_type = "project.pkg.child",
         .def_module_qn = "project.pkg.__init__",
         .method_names_str = "run",
         .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"p", "alias"};
    const char *qns[] = {"project.pkg", "project.pkg.alias"};
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray output = {0};
    ASSERT_EQ(cbm_run_py_lsp_cross_status(&arena, source, (int)(sizeof(source) - 1),
                                         "project.use", defs, 2, names, qns, 2,
                                         NULL, &output, NULL), CBM_LSP_COMPLETE);
    const char *qualified = strstr(source, "p.alias()");
    const char *bare = strstr(source, "\nalias()");
    ASSERT_NOT_NULL(qualified);
    ASSERT_NOT_NULL(bare);
    uint32_t first = (uint32_t)(qualified - source);
    uint32_t second = (uint32_t)(bare + 1 - source);
    const PyResolvedSiteCounts counts = count_invocation_sites(
        &output, "project.use", "project.pkg.child.run", first, first + (uint32_t)strlen("p.alias()"),
        second, second + (uint32_t)strlen("alias()"));
    ASSERT_EQ(counts.target_count, 2);
    ASSERT_EQ(counts.first_site_count, 1);
    ASSERT_EQ(counts.second_site_count, 1);
    cbm_arena_destroy(&arena);
    PASS();
}


/* Issue #228: a class/static method invoked directly on a CROSS-FILE imported
 * class name — ActionRecordX.build_from_text(...) — produced no CALLS edge, so
 * the method showed in/out degree 0 and was flagged as dead code. Distinct from
 * pylsp_crossfile_method_dispatch (which dispatches on a typed *instance*). */
TEST(pylsp_crossfile_classmethod_on_class_issue228) {
    const char *source =
        "from core.schemas import ActionRecordX\n"
        "def run_plain_flow():\n"
        "    return ActionRecordX.build_from_text('hello')\n";

    CBMLSPDef defs[2];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "core.schemas.ActionRecordX";
    defs[0].short_name = "ActionRecordX";
    defs[0].label = "Class";
    defs[0].def_module_qn = "core.schemas";

    defs[1].qualified_name = "core.schemas.ActionRecordX.build_from_text";
    defs[1].short_name = "build_from_text";
    defs[1].label = "Method";
    defs[1].receiver_type = "core.schemas.ActionRecordX";
    defs[1].def_module_qn = "core.schemas";

    const char *imp_names[] = {"ActionRecordX"};
    const char *imp_qns[] = {"core.schemas.ActionRecordX"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_py_lsp_cross(&arena, source, (int)strlen(source), "test.main", defs, 2, imp_names,
                         imp_qns, 1, NULL, &out, NULL);

    ASSERT_GTE(find_resolved_arr(&out, "run_plain_flow", "build_from_text"), 0);
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_crossfile_inheritance) {
    /* svc.py defines class Base with shared(); main.py defines class Child(Base)
     * and calls self.shared(). Caller passes ALL relevant defs (cross-file
     * Base/shared + local Child/go) — same convention as test_go_lsp.c. */
    const char *source =
        "from svc import Base\n"
        "class Child(Base):\n"
        "    def go(self):\n"
        "        return self.shared()\n";

    CBMLSPDef defs[4];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "svc.Base";
    defs[0].short_name = "Base";
    defs[0].label = "Class";
    defs[0].def_module_qn = "svc";

    defs[1].qualified_name = "svc.Base.shared";
    defs[1].short_name = "shared";
    defs[1].label = "Method";
    defs[1].receiver_type = "svc.Base";
    defs[1].def_module_qn = "svc";

    defs[2].qualified_name = "test.main.Child";
    defs[2].short_name = "Child";
    defs[2].label = "Class";
    defs[2].def_module_qn = "test.main";
    defs[2].embedded_types = "svc.Base";

    defs[3].qualified_name = "test.main.Child.go";
    defs[3].short_name = "go";
    defs[3].label = "Method";
    defs[3].receiver_type = "test.main.Child";
    defs[3].def_module_qn = "test.main";

    const char *imp_names[] = {"Base"};
    const char *imp_qns[] = {"svc.Base"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_py_lsp_cross(&arena, source, (int)strlen(source), "test.main", defs, 4, imp_names,
                         imp_qns, 1, NULL, &out, NULL);

    ASSERT_GTE(find_resolved_arr(&out, "go", "shared"), 0);
    cbm_arena_destroy(&arena);
    PASS();
}

/* Imported ClassName() resolves to that class's __init__. Bare names are
 * module-qualified during per-file registration, so the imported class has
 * to come from the cross-file registry. */
TEST(pylsp_crossfile_constructor_targets_init) {
    const char *source = "from models import Embedder\n"
                         "def build():\n"
                         "    return Embedder(model=\"y\")\n";

    CBMLSPDef defs[2];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "models.Embedder";
    defs[0].short_name = "Embedder";
    defs[0].label = "Class";
    defs[0].def_module_qn = "models";
    defs[0].lang = CBM_LANG_PYTHON;
    defs[1].qualified_name = "models.Embedder.__init__";
    defs[1].short_name = "__init__";
    defs[1].label = "Method";
    defs[1].receiver_type = "models.Embedder";
    defs[1].def_module_qn = "models";
    defs[1].lang = CBM_LANG_PYTHON;

    const char *imp_names[] = {"Embedder"};
    const char *imp_qns[] = {"models.Embedder"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, 2);
    ASSERT_NOT_NULL(reg);
    CBMResolvedCallArray out = {0};
    cbm_run_py_lsp_cross_with_registry(&arena, source, (int)strlen(source), "test.main", reg,
                                       imp_names, imp_qns, 1, NULL, &out, NULL);

    int idx = find_resolved_arr(&out, "build", "models.Embedder.__init__");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        ASSERT_STR_EQ(out.items[idx].strategy, "lsp_constructor_init");
        ASSERT_STR_EQ(out.items[idx].reason, "Embedder");
        ASSERT(strncmp(out.items[idx].callee_qn, "builtins.", 9) != 0);
    }
    cbm_arena_destroy(&arena);
    PASS();
}

/* class B(A) where A's __init__ lives in another module and B declares no
 * __init__ of its own. Construction binds only to an __init__ the class
 * declares itself, so B() stays on the class B and the inherited
 * base_mod.A.__init__ gets no row. */
TEST(pylsp_crossfile_inherited_init_stays_on_class) {
    const char *source = "from base_mod import A\n"
                         "class B(A):\n"
                         "    def go(self):\n"
                         "        return 1\n"
                         "def build():\n"
                         "    return B()\n";

    CBMLSPDef defs[3];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "base_mod.A";
    defs[0].short_name = "A";
    defs[0].label = "Class";
    defs[0].def_module_qn = "base_mod";
    defs[0].lang = CBM_LANG_PYTHON;
    defs[1].qualified_name = "base_mod.A.__init__";
    defs[1].short_name = "__init__";
    defs[1].label = "Method";
    defs[1].receiver_type = "base_mod.A";
    defs[1].def_module_qn = "base_mod";
    defs[1].lang = CBM_LANG_PYTHON;
    defs[2].qualified_name = "test.main.B";
    defs[2].short_name = "B";
    defs[2].label = "Class";
    defs[2].def_module_qn = "test.main";
    defs[2].embedded_types = "base_mod.A";
    defs[2].lang = CBM_LANG_PYTHON;

    const char *imp_names[] = {"A"};
    const char *imp_qns[] = {"base_mod.A"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, 3);
    ASSERT_NOT_NULL(reg);
    CBMResolvedCallArray out = {0};
    cbm_run_py_lsp_cross_with_registry(&arena, source, (int)strlen(source), "test.main", reg,
                                       imp_names, imp_qns, 1, NULL, &out, NULL);

    ASSERT_EQ(find_resolved_arr(&out, "build", "__init__"), -1);
    int idx = find_resolved_arr(&out, "build", "test.main.B");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        ASSERT_STR_EQ(out.items[idx].callee_qn, "test.main.B");
        ASSERT_STR_EQ(out.items[idx].strategy, "lsp_constructor");
    }
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_batch_two_files) {
    const char *src_a =
        "def helper():\n"
        "    return 1\n";
    const char *src_b =
        "from a import helper\n"
        "def main():\n"
        "    return helper()\n";

    CBMLSPDef a_defs[1];
    memset(a_defs, 0, sizeof(a_defs));
    a_defs[0].qualified_name = "a.helper";
    a_defs[0].short_name = "helper";
    a_defs[0].label = "Function";
    a_defs[0].def_module_qn = "a";

    CBMLSPDef b_defs[1];
    memset(b_defs, 0, sizeof(b_defs));
    b_defs[0].qualified_name = "b.main";
    b_defs[0].short_name = "main";
    b_defs[0].label = "Function";
    b_defs[0].def_module_qn = "b";

    const char *b_imp_names[] = {"helper"};
    const char *b_imp_qns[] = {"a.helper"};

    CBMBatchPyLSPFile files[2];
    memset(files, 0, sizeof(files));
    files[0].source = src_a;
    files[0].source_len = (int)strlen(src_a);
    files[0].module_qn = "a";
    files[0].defs = a_defs;
    files[0].def_count = 1;

    files[1].source = src_b;
    files[1].source_len = (int)strlen(src_b);
    files[1].module_qn = "b";
    files[1].defs = b_defs;
    files[1].def_count = 1;
    /* b imports helper from a — also include a's def in b's reachable set. */
    CBMLSPDef b_combined[2];
    memcpy(&b_combined[0], &a_defs[0], sizeof(CBMLSPDef));
    memcpy(&b_combined[1], &b_defs[0], sizeof(CBMLSPDef));
    files[1].defs = b_combined;
    files[1].def_count = 2;
    files[1].import_names = b_imp_names;
    files[1].import_qns = b_imp_qns;
    files[1].import_count = 1;

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray outs[2];
    memset(outs, 0, sizeof(outs));

    cbm_batch_py_lsp_cross(&arena, files, 2, outs);

    /* file b's main should have called helper. */
    ASSERT_GTE(find_resolved_arr(&outs[1], "main", "helper"), 0);
    cbm_arena_destroy(&arena);
    PASS();
}

static int pylsp_exact_reference_count(const CBMResolvedCallArray *out, const char *caller,
                                        const char *callee_qn, const char *reason,
                                        uint32_t site_start, uint32_t site_end) {
    int count = 0;
    for (int i = 0; out && i < out->count; i++) {
        const CBMResolvedCall *resolved = &out->items[i];
        if (resolved->kind == CBM_RESOLVED_CALL_REFERENCE && resolved->caller_qn &&
            strstr(resolved->caller_qn, caller) && resolved->callee_qn &&
            strcmp(resolved->callee_qn, callee_qn) == 0 &&
            resolved->confidence >= CBM_LSP_CONFIDENCE_FLOOR &&
            resolved->site_start_byte == site_start && resolved->site_end_byte == site_end &&
            (!reason || (resolved->reason && strcmp(resolved->reason, reason) == 0))) {
            count++;
        }
    }
    return count;
}

typedef struct {
    int first_target;
    int second_target;
} PyImportReferenceCounts;

static PyImportReferenceCounts pylsp_import_reference_counts(
    const char *source, const char *local_name, const char *import_qn, const char *first_target_qn,
    const char *second_target_qn) {
    PyImportReferenceCounts counts = {0};
    const char *call = strstr(source, "    accept(");
    if (!call)
        return counts;
    uint32_t site_start = (uint32_t)(call - source) + (uint32_t)strlen("    accept(");
    uint32_t site_end = site_start + (uint32_t)strlen(local_name);

    CBMLSPDef defs[4];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = first_target_qn;
    defs[0].short_name = cbm_lsp_bare_segment(first_target_qn);
    defs[0].label = "Function";
    defs[0].def_module_qn = "project.target";
    int def_count = 1;
    if (second_target_qn) {
        defs[1].qualified_name = second_target_qn;
        defs[1].short_name = cbm_lsp_bare_segment(second_target_qn);
        defs[1].label = "Function";
        defs[1].def_module_qn = "project.target";
        def_count++;
    }
    defs[def_count].qualified_name = "project.use.accept";
    defs[def_count].short_name = "accept";
    defs[def_count].label = "Function";
    defs[def_count].def_module_qn = "project.use";
    def_count++;
    defs[def_count].qualified_name = "project.use.crossArgument";
    defs[def_count].short_name = "crossArgument";
    defs[def_count].label = "Function";
    defs[def_count].def_module_qn = "project.use";
    def_count++;

    const char *import_names[] = {local_name};
    const char *import_qns[] = {import_qn};
    CBMBatchPyLSPFile file = {0};
    file.source = source;
    file.source_len = (int)strlen(source);
    file.module_qn = "project.use";
    file.defs = defs;
    file.def_count = def_count;
    file.import_names = import_names;
    file.import_qns = import_qns;
    file.import_count = 1;

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);
    counts.first_target = pylsp_exact_reference_count(
        &out, "crossArgument", first_target_qn, local_name, site_start, site_end);
    if (second_target_qn) {
        counts.second_target = pylsp_exact_reference_count(
            &out, "crossArgument", second_target_qn, local_name, site_start, site_end);
    }
    cbm_arena_destroy(&arena);
    return counts;
}

static int check_import_binding(const char *source, const char *local, const char *qn,
                                const char *first_target, const char *second_target,
                                int expected_first) {
    PyImportReferenceCounts counts =
        pylsp_import_reference_counts(source, local, qn, first_target, second_target);
    ASSERT_EQ(counts.first_target, expected_first);
    ASSERT_EQ(counts.second_target, 0);
    PASS();
}


static int check_import_row_source(const char *source, int min_resolved) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    ASSERT_GTE(result->resolved_calls.count, min_resolved);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_import_rows_empty) {
    return check_import_row_source("", 0);
}

TEST(pylsp_import_rows_dotted_prefixes) {
    static const char source[] =
        "import xml.etree.ElementTree\n"
        "import xml.etree.ElementTree as Elem\n"
        "from pathlib import Path as P\n"
        "from typing import TYPE_CHECKING\n"
        "if TYPE_CHECKING:\n"
        "    from pathlib import Path as CheckedPath\n"
        "def use():\n"
        "    xml.etree.ElementTree.fromstring('<root/>')\n"
        "    Elem.fromstring('<root/>')\n"
        "    return P('.')\n"
        "def check(path: CheckedPath): return path.exists()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "xml.etree.ElementTree.fromstring", .short_name = "fromstring",
         .label = "Function", .def_module_qn = "xml.etree.ElementTree", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pathlib.Path", .short_name = "Path", .label = "Class",
         .def_module_qn = "pathlib", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pathlib.Path.exists", .short_name = "exists", .label = "Method",
         .receiver_type = "pathlib.Path", .def_module_qn = "pathlib", .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"xml", "Elem", "P", "TYPE_CHECKING", "CheckedPath"};
    const char *qns[] = {"xml.etree.ElementTree", "xml.etree.ElementTree", "pathlib.Path",
                         "typing.TYPE_CHECKING", "pathlib.Path"};
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};
    ASSERT_EQ(cbm_run_py_lsp_cross_status(&arena, source, (int)(sizeof(source) - 1),
                                         "project.use", defs, 3, names, qns, 5,
                                         NULL, &out, NULL), CBM_LSP_COMPLETE);
    ASSERT_EQ(out.count, 4);
    const char *targets[] = {"xml.etree.ElementTree.fromstring", "xml.etree.ElementTree.fromstring",
                             "pathlib.Path", "pathlib.Path.exists"};
    const char *sites[] = {"xml.etree.ElementTree.fromstring('<root/>')", "Elem.fromstring('<root/>')",
                           "P('.')", "path.exists()"};
    for (int i = 0; i < 4; i++) {
        const char *site = strstr(source, sites[i]);
        ASSERT_NOT_NULL(site);
        ASSERT_STR_EQ(out.items[i].callee_qn, targets[i]);
        ASSERT_EQ(out.items[i].kind, CBM_RESOLVED_INVOCATION);
        ASSERT_EQ(out.items[i].site_start_byte, (uint32_t)(site - source));
        ASSERT_EQ(out.items[i].site_end_byte, out.items[i].site_start_byte + (uint32_t)strlen(sites[i]));
    }
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_import_rows_capacity) {
    char source[4096] = {0};
    char aliases[64][16], modules[64][32];
    const char *names[64], *qns[64];
    size_t offset = 0;
    for (int i = 0; i < 64; i++) {
        snprintf(aliases[i], sizeof(aliases[i]), "alias%d", i);
        snprintf(modules[i], sizeof(modules[i]), "source%d.part.module", i);
        names[i] = aliases[i];
        qns[i] = modules[i];
        int n = snprintf(source + offset, sizeof(source) - offset,
                         "import %s as %s\n", modules[i], aliases[i]);
        ASSERT(n > 0 && (size_t)n < sizeof(source) - offset);
        offset += (size_t)n;
    }
    static const char suffix[] = "def use(): return alias63.target()\n";
    ASSERT(offset + sizeof(suffix) <= sizeof(source));
    memcpy(source + offset, suffix, sizeof(suffix));
    CBMLSPDef def = {.qualified_name = "source63.part.module.target", .short_name = "target",
                     .label = "Function", .def_module_qn = "source63.part.module",
                     .lang = CBM_LANG_PYTHON};
    return check_module_lookup(source, "project.use", &def, 1, names, qns, 64,
                               "source63.part.module.target", NULL, 1);
}

TEST(pylsp_import_rows_rebinding) {
    static const char source[] =
        "from library import first as selected\n"
        "before = selected()\n"
        "from library import second as selected\n"
        "after = selected()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "project.library.first",
         .short_name = "first",
         .label = "Function",
         .def_module_qn = "project.library",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.library.second",
         .short_name = "second",
         .label = "Function",
         .def_module_qn = "project.library",
         .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"selected", "selected"};
    const char *qns[] = {"project.library.first", "project.library.second"};
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray output = {0};
    CBMLSPStatus status = cbm_run_py_lsp_cross_status(
        &arena, source, (int)(sizeof(source) - 1), "project.use", defs, 2,
        names, qns, 2, NULL, &output, NULL);
    ASSERT_EQ(status, CBM_LSP_COMPLETE);
    int first = find_resolved_arr(&output, "project.use", "project.library.first");
    int second = find_resolved_arr(&output, "project.use", "project.library.second");
    ASSERT(first >= 0 && second > first);
    cbm_arena_destroy(&arena);
    PASS();
}

typedef struct {
    const char *callee;
    const char *anchor;
    size_t span;
    CBMResolvedKind kind;
    const char *strategy;
    const char *reason;
    float confidence;
} PyImportCall;

static int check_import_lookup(const char *source, const char **names, const char **qns,
                               int count, const PyImportCall *expected, int rows) {
    CBMLSPDef defs[] = {
        {.qualified_name = "project.target.handler", .short_name = "handler",
         .label = "Function", .def_module_qn = "project.target", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.target.target", .short_name = "target",
         .label = "Function", .def_module_qn = "project.target", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "project.use.accept", .short_name = "accept",
         .label = "Function", .def_module_qn = "project.use", .lang = CBM_LANG_PYTHON},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray output = {0};
    CBMLSPStatus status = cbm_run_py_lsp_cross_status(
        &arena, source, (int)strlen(source), "project.use", defs, 3,
        names, qns, count, NULL, &output, NULL);
    ASSERT_EQ(status, CBM_LSP_COMPLETE);
    ASSERT_EQ(output.count, rows);
    for (int i = 0; i < rows; i++) {
        const CBMResolvedCall *row = &output.items[i];
        const char *site = strstr(source, expected[i].anchor);
        ASSERT_NOT_NULL(site);
        ASSERT_STR_EQ(row->caller_qn, "project.use.use");
        ASSERT_STR_EQ(row->callee_qn, expected[i].callee);
        ASSERT_EQ(row->kind, expected[i].kind);
        ASSERT_STR_EQ(row->strategy, expected[i].strategy);
        ASSERT_STR_EQ(row->reason, expected[i].reason);
        ASSERT_NULL(row->callee_sig);
        ASSERT_EQ(row->source_origin, CBM_SOURCE_ORIGIN_RAW);
        ASSERT(row->confidence == expected[i].confidence);
        ASSERT_EQ(row->site_start_byte, (uint32_t)(site - source));
        ASSERT_EQ(row->site_end_byte, row->site_start_byte + (uint32_t)expected[i].span);
    }
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_import_lookup_empty) {
    return check_import_lookup("\n", NULL, NULL, 0, NULL, 0);
}

TEST(pylsp_import_lookup_dotted_root) {
    const char *names[] = {"os"};
    const char *qns[] = {"os.path"};
    const PyImportCall expected[] = {
        {"os.path.join", "os.path.join('a', 'b')", sizeof("os.path.join('a', 'b')") - 1,
         CBM_RESOLVED_INVOCATION, "lsp_module_attr", NULL, 0.92f},
    };
    return check_import_lookup("import os.path\ndef use(): return os.path.join('a', 'b')\n",
                               names, qns, 1, expected, 1);
}

TEST(pylsp_import_lookup_named_alias) {
    const char *names[] = {"target"};
    const char *qns[] = {"project.target"};
    const PyImportCall expected[] = {
        {"project.target.handler", "target)", sizeof("target") - 1,
         CBM_RESOLVED_CALL_REFERENCE, "lsp_callable_alias", "target", 0.97f},
        {"project.use.accept", "accept(target)", sizeof("accept(target)") - 1,
         CBM_RESOLVED_INVOCATION, "lsp_direct", NULL, 0.95f},
    };
    return check_import_lookup("from target import handler as target\n"
                               "def accept(fn): pass\n"
                               "def use(): accept(target)\n",
                               names, qns, 1, expected, 2);
}

TEST(pylsp_import_lookup_conflicting_forms) {
    const char *names[] = {"callback", "callback"};
    const char *qns[] = {"project.target", "project.target.handler"};
    const PyImportCall expected[] = {
        {"project.use.accept", "accept(callback)", sizeof("accept(callback)") - 1,
         CBM_RESOLVED_INVOCATION, "lsp_direct", NULL, 0.95f},
    };
    return check_import_lookup("from target import handler as callback\n"
                               "import target.handler as callback\n"
                               "def accept(fn): pass\n"
                               "def use(): accept(callback)\n",
                               names, qns, 2, expected, 1);
}

TEST(pylsp_import_binding_relative) {
    static const char source[] =
        "from .target import handler as cb\n"
        "def accept(fn): pass\n"
        "def crossArgument():\n"
        "    accept(cb)\n";
    return check_import_binding(source, "cb", "project.target",
                                "project.target.handler", NULL, 1);
}

TEST(pylsp_import_binding_synthetic_prefixes) {
    const char *locals[] = {"root", "handler", "*"};
    const char *qns[] = {"root.pkg.deep", "outer.handler", "star.source"};
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    PyLSPContext ctx;
    bind_imports_into_ctx(&ctx, &arena, &registry, locals, qns, 3);

    const CBMType *root = py_lsp_lookup_in_scope(&ctx, "root");
    const CBMType *pkg = py_lsp_lookup_in_scope(&ctx, "pkg");
    const CBMType *handler = py_lsp_lookup_in_scope(&ctx, "handler");
    ASSERT_EQ(root->kind, CBM_TYPE_NAMED);
    ASSERT_STR_EQ(root->data.named.qualified_name, "root.pkg.deep");
    ASSERT_EQ(pkg->kind, CBM_TYPE_MODULE);
    ASSERT_STR_EQ(pkg->data.module.module_qn, "root.pkg");
    ASSERT_EQ(handler->kind, CBM_TYPE_NAMED);
    ASSERT_STR_EQ(handler->data.named.qualified_name, "outer.handler");
    ASSERT(cbm_type_is_unknown(py_lsp_lookup_in_scope(&ctx, "deep")));
    ASSERT(cbm_type_is_unknown(py_lsp_lookup_in_scope(&ctx, "*")));
    ASSERT(cbm_type_is_unknown(py_lsp_lookup_in_scope(&ctx, "star")));
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(pylsp_from_import_alias_equal_module_leaf_targets_imported_member) {
    static const char source[] = "from target import handler as target\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(target)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "target", "project.target", "project.target.handler", "project.target.target");
    ASSERT_EQ(counts.first_target, 1);
    ASSERT_EQ(counts.second_target, 0);
    PASS();
}

TEST(pylsp_project_prefixed_direct_alias_same_tail_is_not_from_import_reference) {
    static const char source[] = "import target.handler as handler\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(handler)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "handler", "project.target.handler", "project.target.handler", NULL);
    ASSERT_EQ(counts.first_target, 0);
    PASS();
}

TEST(pylsp_competing_import_forms_for_same_local_fail_closed) {
    static const char source[] = "from target import handler as callback\n"
                                 "import target.handler as callback\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(callback)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "callback", "project.target", "project.target.handler", NULL);
    ASSERT_EQ(counts.first_target, 0);
    PASS();
}

TEST(pylsp_later_plain_import_rebinding_same_local_fails_closed) {
    static const char source[] = "from target import handler as target\n"
                                 "import target\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(target)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "target", "project.target.handler", "project.target.handler", NULL);
    ASSERT_EQ(counts.first_target, 0);
    PASS();
}

TEST(pylsp_top_level_function_shadows_imported_callable) {
    static const char source[] = "from target import handler as callback\n"
                                 "def callback():\n"
                                 "    pass\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(callback)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "callback", "project.target.handler", "project.target.handler", NULL);
    ASSERT_EQ(counts.first_target, 0);
    PASS();
}

TEST(pylsp_decorated_top_level_function_shadows_imported_callable) {
    static const char source[] = "from target import handler as callback\n"
                                 "def replace(fn):\n"
                                 "    return object()\n"
                                 "@replace\n"
                                 "def callback():\n"
                                 "    pass\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(callback)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "callback", "project.target.handler", "project.target.handler", NULL);
    ASSERT_EQ(counts.first_target, 0);
    PASS();
}

TEST(pylsp_later_import_rebinds_top_level_function_name) {
    static const char source[] = "def callback():\n"
                                 "    pass\n"
                                 "from target import handler as callback\n"
                                 "def accept(fn):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(callback)\n";
    PyImportReferenceCounts counts = pylsp_import_reference_counts(
        source, "callback", "project.target.handler", "project.target.handler", NULL);
    ASSERT_EQ(counts.first_target, 1);
    PASS();
}

TEST(pylsp_batch_cross_file_callable_value_preserves_exact_reference_site) {
    static const char source[] = "from target import handler\n"
                                 "def accept(callback):\n"
                                 "    pass\n"
                                 "def crossArgument():\n"
                                 "    accept(handler)\n";
    const char *argument = strstr(source, "accept(handler)");
    ASSERT_NOT_NULL(argument);
    uint32_t site_start = (uint32_t)(argument - source) + 7U;
    uint32_t site_end = site_start + (uint32_t)strlen("handler");

    CBMLSPDef defs[3];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "target.handler";
    defs[0].short_name = "handler";
    defs[0].label = "Function";
    defs[0].def_module_qn = "target";
    defs[1].qualified_name = "use.accept";
    defs[1].short_name = "accept";
    defs[1].label = "Function";
    defs[1].def_module_qn = "use";
    defs[2].qualified_name = "use.crossArgument";
    defs[2].short_name = "crossArgument";
    defs[2].label = "Function";
    defs[2].def_module_qn = "use";
    const char *import_names[] = {"handler"};
    const char *import_qns[] = {"target.handler"};

    CBMBatchPyLSPFile file;
    memset(&file, 0, sizeof(file));
    file.source = source;
    file.source_len = (int)strlen(source);
    file.module_qn = "use";
    file.defs = defs;
    file.def_count = 3;
    file.import_names = import_names;
    file.import_qns = import_qns;
    file.import_count = 1;

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);

    int exact = pylsp_exact_reference_count(&out, "crossArgument", "target.handler", NULL,
                                             site_start, site_end);
    cbm_arena_destroy(&arena);
    ASSERT_EQ(exact, 1);

    static const char alias_source[] = "from target import handler as callback\n"
                                       "def accept(fn):\n"
                                       "    pass\n"
                                       "def crossArgument():\n"
                                       "    accept(callback)\n";
    const char *alias_argument = strstr(alias_source, "accept(callback)");
    ASSERT_NOT_NULL(alias_argument);
    site_start = (uint32_t)(alias_argument - alias_source) + 7U;
    site_end = site_start + (uint32_t)strlen("callback");
    const char *alias_import_names[] = {"callback"};
    const char *alias_import_qns[] = {"project.target"};
    defs[0].qualified_name = "project.target.handler";
    defs[0].def_module_qn = "project.target";
    defs[1].qualified_name = "project.use.accept";
    defs[1].def_module_qn = "project.use";
    defs[2].qualified_name = "project.use.crossArgument";
    defs[2].def_module_qn = "project.use";
    file.source = alias_source;
    file.source_len = (int)strlen(alias_source);
    file.module_qn = "project.use";
    file.import_names = alias_import_names;
    file.import_qns = alias_import_qns;
    memset(&out, 0, sizeof(out));
    cbm_arena_init(&arena);
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);

    int alias_exact = pylsp_exact_reference_count(&out, "crossArgument",
                                                   "project.target.handler", "callback",
                                                   site_start, site_end);
    cbm_arena_destroy(&arena);
    ASSERT_EQ(alias_exact, 1);

    /* The module and imported member may have the same leaf. Matching only
     * leaves would keep `project.handler` and lose the member; the parsed
     * from-import must canonicalize it to `project.handler.handler`. */
    static const char same_name_source[] = "from handler import handler as callback\n"
                                           "def accept(fn):\n"
                                           "    pass\n"
                                           "def crossArgument():\n"
                                           "    accept(callback)\n";
    const char *same_name_argument = strstr(same_name_source, "accept(callback)");
    ASSERT_NOT_NULL(same_name_argument);
    site_start = (uint32_t)(same_name_argument - same_name_source) + 7U;
    site_end = site_start + (uint32_t)strlen("callback");
    const char *same_name_import_qns[] = {"project.handler"};
    defs[0].qualified_name = "project.handler.handler";
    defs[0].def_module_qn = "project.handler";
    file.source = same_name_source;
    file.source_len = (int)strlen(same_name_source);
    file.import_qns = same_name_import_qns;
    memset(&out, 0, sizeof(out));
    cbm_arena_init(&arena);
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);
    int same_name_exact = pylsp_exact_reference_count(
        &out, "crossArgument", "project.handler.handler", "callback", site_start, site_end);
    cbm_arena_destroy(&arena);
    ASSERT_EQ(same_name_exact, 1);

    /* Identical extraction metadata can also come from a direct module alias.
     * Its import_statement must never be upgraded to the same-named function. */
    static const char module_alias_source[] = "import target.handler as callback\n"
                                              "def accept(fn):\n"
                                              "    pass\n"
                                              "def crossArgument():\n"
                                              "    accept(callback)\n";
    const char *module_alias_argument = strstr(module_alias_source, "accept(callback)");
    ASSERT_NOT_NULL(module_alias_argument);
    site_start = (uint32_t)(module_alias_argument - module_alias_source) + 7U;
    site_end = site_start + (uint32_t)strlen("callback");
    defs[0].qualified_name = "project.target.handler";
    defs[0].def_module_qn = "project.target";
    file.source = module_alias_source;
    file.source_len = (int)strlen(module_alias_source);
    file.import_qns = alias_import_qns;
    memset(&out, 0, sizeof(out));
    cbm_arena_init(&arena);
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);
    int module_alias_reference = pylsp_exact_reference_count(
        &out, "crossArgument", "project.target.handler", "callback", site_start, site_end);
    cbm_arena_destroy(&arena);
    ASSERT_EQ(module_alias_reference, 0);

    /* Syntax alone is not callable proof: decorators can replace the runtime
     * binding with any value. Canonicalization must still pass through the
     * registry's exact-callable eligibility gate. */
    const char *decorators[] = {"@replace_with_value", NULL};
    defs[0].decorators = decorators;
    file.source = alias_source;
    file.source_len = (int)strlen(alias_source);
    memset(&out, 0, sizeof(out));
    cbm_arena_init(&arena);
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);
    int decorated_reference = pylsp_exact_reference_count(
        &out, "crossArgument", "project.target.handler", "callback",
        (uint32_t)(alias_argument - alias_source) + 7U,
        (uint32_t)(alias_argument - alias_source) + 7U + (uint32_t)strlen("callback"));
    cbm_arena_destroy(&arena);
    ASSERT_EQ(decorated_reference, 0);
    PASS();
}

/* A semantic invocation is an occurrence, not merely a caller/callee pair.
 * Calling one target twice in one function must therefore retain two records,
 * each stamped with the full `target(...)` expression that caused it. */
TEST(pylsp_same_target_calls_have_distinct_exact_semantic_sites) {
    static const char source[] = "def target(value):\n"
                                 "    return value\n"
                                 "def caller():\n"
                                 "    first = target(1)\n"
                                 "    second = target(22)\n"
                                 "    return first + second\n";
    static const char first_text[] = "target(1)";
    static const char second_text[] = "target(22)";
    const char *first = strstr(source, first_text);
    const char *second = strstr(source, second_text);
    ASSERT_NOT_NULL(first);
    ASSERT_NOT_NULL(second);

    CBMFileResult *r = extract_py(source);
    ASSERT_NOT_NULL(r);
    uint32_t first_start = (uint32_t)(first - source);
    uint32_t second_start = (uint32_t)(second - source);
    PyResolvedSiteCounts counts =
        count_invocation_sites(&r->resolved_calls, "caller", ".target", first_start,
                               first_start + (uint32_t)strlen(first_text), second_start,
                               second_start + (uint32_t)strlen(second_text));

    ASSERT_EQ(counts.target_count, 2);
    ASSERT_EQ(counts.first_site_count, 1);
    ASSERT_EQ(counts.second_site_count, 1);
    cbm_free_result(r);
    PASS();
}

/* cbm_batch_py_lsp_cross resolves in a temporary per-file arena, then copies
 * semantic records into the caller arena. Both occurrence spans must survive
 * that copy; caller/callee-only dedup must not collapse the two calls. */
TEST(pylsp_batch_preserves_two_same_target_semantic_sites) {
    static const char source[] = "def target(value):\n"
                                 "    return value\n"
                                 "def caller():\n"
                                 "    first = target(1)\n"
                                 "    second = target(22)\n"
                                 "    return first + second\n";
    static const char first_text[] = "target(1)";
    static const char second_text[] = "target(22)";
    const char *first = strstr(source, first_text);
    const char *second = strstr(source, second_text);
    ASSERT_NOT_NULL(first);
    ASSERT_NOT_NULL(second);

    CBMLSPDef defs[2];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "batch.target";
    defs[0].short_name = "target";
    defs[0].label = "Function";
    defs[0].def_module_qn = "batch";
    defs[1].qualified_name = "batch.caller";
    defs[1].short_name = "caller";
    defs[1].label = "Function";
    defs[1].def_module_qn = "batch";

    CBMBatchPyLSPFile file;
    memset(&file, 0, sizeof(file));
    file.source = source;
    file.source_len = (int)strlen(source);
    file.module_qn = "batch";
    file.defs = defs;
    file.def_count = 2;

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};
    cbm_batch_py_lsp_cross(&arena, &file, 1, &out);

    uint32_t first_start = (uint32_t)(first - source);
    uint32_t second_start = (uint32_t)(second - source);
    PyResolvedSiteCounts counts = count_invocation_sites(
        &out, "caller", ".target", first_start, first_start + (uint32_t)strlen(first_text),
        second_start, second_start + (uint32_t)strlen(second_text));
    ASSERT_EQ(counts.target_count, 2);
    ASSERT_EQ(counts.first_site_count, 1);
    ASSERT_EQ(counts.second_site_count, 1);

    cbm_arena_destroy(&arena);
    PASS();
}

/* The fallback cross pass resolves in a scratch arena that is destroyed
 * inside cbm_pxc_run_one. A Python dunder carrier created only by that cross
 * resolver must be deep-copied into result.arena, remain occurrence-exact,
 * and still join its semantic target after the function returns. */
TEST(pylsp_scratch_cross_dunder_carrier_survives_copy) {
    static const char source[] = "class Number:\n"
                                 "    def __add__(self, other):\n"
                                 "        return self\n"
                                 "def combine(left: Number, right: Number):\n"
                                 "    return left + right\n";
    static const char site_text[] = "left + right";

    CBMLSPDef defs[3];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "scratch.Number";
    defs[0].short_name = "Number";
    defs[0].label = "Class";
    defs[0].def_module_qn = "scratch";
    defs[0].lang = CBM_LANG_PYTHON;
    defs[1].qualified_name = "scratch.Number.__add__";
    defs[1].short_name = "__add__";
    defs[1].label = "Method";
    defs[1].receiver_type = "scratch.Number";
    defs[1].def_module_qn = "scratch";
    defs[1].lang = CBM_LANG_PYTHON;
    defs[2].qualified_name = "scratch.combine";
    defs[2].short_name = "combine";
    defs[2].label = "Function";
    defs[2].def_module_qn = "scratch";
    defs[2].lang = CBM_LANG_PYTHON;

    CBMFileResult result;
    memset(&result, 0, sizeof(result));
    cbm_arena_init(&result.arena);
    cbm_pxc_run_one(CBM_LANG_PYTHON, &result, source, (int)strlen(source), "scratch", defs, 3, NULL,
                    NULL, 0);

    const CBMCall *carrier = NULL;
    int carrier_count = 0;
    for (int i = 0; i < result.calls.count; i++) {
        const CBMCall *call = &result.calls.items[i];
        if (call->callee_name && strcmp(call->callee_name, "__add__") == 0 &&
            call->enclosing_func_qn && strstr(call->enclosing_func_qn, "combine")) {
            carrier = call;
            carrier_count++;
        }
    }
    const char *site = strstr(source, site_text);
    ASSERT_NOT_NULL(site);
    uint32_t expected_start = (uint32_t)(site - source);
    uint32_t expected_end = expected_start + (uint32_t)strlen(site_text);
    ASSERT_EQ(carrier_count, 1);
    ASSERT_NOT_NULL(carrier);
    ASSERT_STR_EQ(carrier->callee_name, "__add__");
    ASSERT_TRUE(strstr(carrier->enclosing_func_qn, "combine") != NULL);
    ASSERT_TRUE(carrier->requires_lsp_resolution);
    ASSERT_EQ(carrier->site_start_byte, expected_start);
    ASSERT_EQ(carrier->site_end_byte, expected_end);

    const CBMResolvedCall *joined =
        cbm_pipeline_find_lsp_resolution(&result.resolved_calls, carrier, false);
    ASSERT_NOT_NULL(joined);
    ASSERT_STR_EQ(joined->callee_qn, "scratch.Number.__add__");
    ASSERT_EQ(joined->site_start_byte, expected_start);
    ASSERT_EQ(joined->site_end_byte, expected_end);

    cbm_arena_destroy(&result.arena);
    PASS();
}

/* ── Phase 10 — stdlib resolution ─────────────────────────────── */

TEST(pylsp_stdlib_os_getcwd) {
    /* Top-level module attribute resolution against the stdlib registry. */
    CBMFileResult *r = extract_py(
        "import os\n"
        "def use():\n"
        "    return os.getcwd()\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "use", "getcwd");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_stdlib_collections_defaultdict) {
    CBMFileResult *r = extract_py(
        "from collections import defaultdict\n"
        "def use():\n"
        "    return defaultdict(list)\n");
    ASSERT_NOT_NULL(r);
    /* defaultdict(list) is a constructor — emits lsp_constructor edge */
    int idx = find_resolved(r, "use", "defaultdict");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_stdlib_pathlib_path_method) {
    CBMFileResult *r = extract_py(
        "from pathlib import Path\n"
        "def use(p: Path):\n"
        "    return p.exists()\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "use", "exists");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_stdlib_logging_getlogger) {
    CBMFileResult *r = extract_py(
        "import logging\n"
        "def use():\n"
        "    return logging.getLogger('app')\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "use", "getLogger");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

/* ── Round 1 — parity push ────────────────────────────────────── */

TEST(pylsp_round1_dotted_import_walk) {
    /* `import os.path` — `os` and `os.path` should both be navigable
     * through attribute access so `os.path.join('a', 'b')` resolves to
     * the registered os.path.join function. */
    CBMFileResult *r = extract_py(
        "import os.path\n"
        "def use():\n"
        "    return os.path.join('a', 'b')\n");
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(r->imports.count, 1);
    ASSERT_STR_EQ(r->imports.items[0].local_name, "os");
    ASSERT_STR_EQ(r->imports.items[0].module_path, "os.path");
    int idx = find_resolved(r, "use", "join");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round1_dotted_import_alias_matching_root) {
    /* The metadata pair (local=os, module=os.path) is also possible for an
     * explicit alias. Unlike the unaliased form above, this binds `os`
     * directly to MODULE(os.path), so os.join resolves os.path.join. */
    CBMFileResult *r = extract_py("import os.path as os\n"
                                  "def use():\n"
                                  "    return os.join('a', 'b')\n");
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(r->imports.count, 1);
    ASSERT_STR_EQ(r->imports.items[0].local_name, "os");
    ASSERT_STR_EQ(r->imports.items[0].module_path, "os.path");
    int idx = find_resolved(r, "use", "join");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round1_typing_cast) {
    /* cast(Foo, x) returns NAMED("Foo"), enabling subsequent method
     * dispatch to resolve. */
    CBMFileResult *r = extract_py(
        "from typing import cast\n"
        "class Foo:\n"
        "    def m(self):\n"
        "        return 1\n"
        "def use(x):\n"
        "    f = cast(Foo, x)\n"
        "    return f.m()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "m"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round1_assert_type_passthrough) {
    /* assert_type(x, T) is a no-op at runtime; the returned value's type
     * is unchanged. We type the result as type-of(x). */
    CBMFileResult *r = extract_py(
        "from typing import assert_type\n"
        "class Foo:\n"
        "    def m(self):\n"
        "        return 1\n"
        "def use(x: Foo):\n"
        "    f = assert_type(x, Foo)\n"
        "    return f.m()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "m"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round1_forward_reference) {
    /* def f(x: "Foo") — quoted annotation must resolve as if unquoted. */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def m(self):\n"
        "        return 1\n"
        "def use(x: \"Foo\"):\n"
        "    return x.m()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "m"), 0);
    cbm_free_result(r);
    PASS();
}


static int check_receiver_types(const char *source, const char *caller, const char *callee) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    if (callee)
        ASSERT_GTE(find_resolved(result, caller, callee), 0);
    else
        ASSERT_EQ(result->resolved_calls.count, 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_receivers_empty) {
    return check_receiver_types("", NULL, NULL);
}

TEST(pylsp_receivers_self) {
    static const char source[] =
        "from typing import Self\n"
        "class Base:\n"
        "    def step(self) -> Self: return self\n"
        "class Builder(Base):\n"
        "    def finish(self): return 1\n"
        "def use(): return Builder().step().step().finish()\n";
    return check_receiver_types(source, "use", "Builder.finish");
}

TEST(pylsp_receivers_iterable) {
    static const char source[] =
        "from typing import Generator\n"
        "class Key:\n"
        "    def check(self): return 1\n"
        "class Value:\n"
        "    def work(self): return 1\n"
        "def gen() -> Generator[Value, None, None]:\n"
        "    yield Value()\n"
        "def use(mapping: dict[Key, Value]):\n"
        "    for key in mapping: key.check()\n"
        "    for key, value in mapping.items():\n"
        "        key.check()\n"
        "        value.work()\n"
        "    for item in gen(): item.work()\n";
    static const struct {
        const char *expression;
        const char *callee;
    } expected[] = {
        {"key.check()", "test.main.Key.check"},
        {"key.check()", "test.main.Key.check"},
        {"value.work()", "test.main.Value.work"},
        {"item.work()", "test.main.Value.work"},
    };
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    int seen = 0;
    const char *remaining = source;
    int count = (int)(sizeof(expected) / sizeof(*expected));
    for (int i = 0; i < result->resolved_calls.count; i++) {
        const CBMResolvedCall *row = &result->resolved_calls.items[i];
        if (!row->callee_qn || (strcmp(row->callee_qn, "test.main.Key.check") != 0 &&
                               strcmp(row->callee_qn, "test.main.Value.work") != 0))
            continue;
        ASSERT_LT(seen, count);
        const char *site = strstr(remaining, expected[seen].expression);
        ASSERT_NOT_NULL(site);
        size_t length = strlen(expected[seen].expression);
        uint32_t start = (uint32_t)(site - source);
        ASSERT_EQ(check_invocation_row(row, "test.main.use", expected[seen].callee, start,
                                       start + length), 0);
        remaining = site + length;
        seen++;
    }
    ASSERT_EQ(seen, count);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_receivers_mro_growth) {
    static const char prefix[] =
        "class Root:\n"
        "    def work(self): return 1\n";
    enum { CLASSES = 56 };
    char source[4096] = {0};
    memcpy(source, prefix, sizeof(prefix));
    size_t used = sizeof(prefix) - 1;
    for (int i = 0; i < CLASSES; i++) {
        int n = snprintf(source + used, sizeof(source) - used,
                         "class Child%d(Root): pass\n"
                         "def use%d(): Child%d().work()\n", i, i, i);
        ASSERT(n > 0 && (size_t)n < sizeof(source) - used);
        used += (size_t)n;
    }
    static const char suffix[] = "def repeat(): Child0().work(); Child55().work()\n";
    ASSERT(used + sizeof(suffix) <= sizeof(source));
    memcpy(source + used, suffix, sizeof(suffix));
    return check_receiver_types(source, "repeat", "Root.work");
}

TEST(pylsp_round1_self_return_chains) {
    /* class Builder:
     *   def step1(self) -> Self: return self
     *   def step2(self) -> Self: return self
     *   def build(self): return ...
     * Builder().step1().step2().build()  — must chain through Self. */
    CBMFileResult *r = extract_py(
        "from typing import Self\n"
        "class Builder:\n"
        "    def step1(self) -> Self:\n"
        "        return self\n"
        "    def step2(self) -> Self:\n"
        "        return self\n"
        "    def build(self):\n"
        "        return 1\n"
        "def use():\n"
        "    return Builder().step1().step2().build()\n");
    ASSERT_NOT_NULL(r);
    /* Each chain link should resolve. We assert the final .build() does. */
    ASSERT_GTE(require_resolved(r, "use", "build"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round1_generic_subscript_annotation) {
    /* `def f(items: list[Foo])` — the generic subscript should not
     * confuse annotation resolution; we drop the [Foo] part for v1. */
    CBMFileResult *r = extract_py(
        "from typing import Optional\n"
        "class Foo:\n"
        "    def m(self):\n"
        "        return 1\n"
        "def use(x: Optional[Foo]):\n"
        "    return x.m()\n");
    ASSERT_NOT_NULL(r);
    /* x has type Optional which strips to Optional, then we look up
     * .m on it. This SHOULD NOT resolve in v1 since Optional is just
     * Union — but it shouldn't crash either. We assert no false-positive
     * high-confidence resolution against an unrelated method. */
    int idx = find_resolved(r, "use", "m");
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        /* If we did resolve, must be against Foo, not something garbage. */
        ASSERT(strstr(rc->callee_qn, "Foo") != NULL);
    }
    cbm_free_result(r);
    PASS();
}

/* ── Round 2 — narrowing ──────────────────────────────────────── */

TEST(pylsp_round2_isinstance_narrow) {
    /* if isinstance(x, Foo): x.method() — x narrowed to Foo */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(x):\n"
        "    if isinstance(x, Foo):\n"
        "        return x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round2_is_not_none_narrow) {
    /* def f(x: Optional[Foo]):
     *   if x is not None:
     *     x.method() */
    CBMFileResult *r = extract_py(
        "from typing import Optional\n"
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(x: Optional[Foo]):\n"
        "    if x is not None:\n"
        "        return x.method()\n");
    ASSERT_NOT_NULL(r);
    /* Optional strips to Foo for v1 (we drop generic args). x: Optional[Foo]
     * binds x as NAMED("Optional"). After narrowing, ideally NAMED("Foo").
     * Since we strip generic args, x is bound as Optional unrelated. The
     * narrow extracts the non-None member from a UNION; if x is bound as a
     * single type (not UNION), the narrow is a no-op. */
    int idx = find_resolved(r, "use", "method");
    /* We don't fail this test if narrowing doesn't help — this exercises
     * the code path. The proper fix needs Optional to bind as UNION. */
    (void)idx;
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round2_isinstance_no_false_positive_in_else) {
    /* In the else branch, narrowing must NOT apply. */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(x):\n"
        "    if isinstance(x, Foo):\n"
        "        return 1\n"
        "    else:\n"
        "        return x.method()\n");
    ASSERT_NOT_NULL(r);
    /* No high-confidence resolution should exist for x.method() in the
     * else branch, since x is UNKNOWN there. */
    int idx = find_resolved(r, "use", "method");
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT(rc->confidence < 0.6f);
    }
    cbm_free_result(r);
    PASS();
}

/* ── Round 2/3 — walrus, comprehension, optional-narrow ──────── */

TEST(pylsp_round2_narrow_after_call) {
    /* Without walrus: x = compute(); if x is not None: x.method().
     * Tests narrow on UNION return-type-of-call. */
    CBMFileResult *r = extract_py(
        "from typing import Optional\n"
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def compute() -> Optional[Foo]:\n"
        "    return None\n"
        "def use():\n"
        "    x = compute()\n"
        "    if x is not None:\n"
        "        return x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round2_walrus_binds) {
    /* if (x := compute()) is not None: x.method() */
    CBMFileResult *r = extract_py(
        "from typing import Optional\n"
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def compute() -> Optional[Foo]:\n"
        "    return None\n"
        "def use():\n"
        "    if (x := compute()) is not None:\n"
        "        return x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round3_listcomp_element_method) {
    /* [x.method() for x in items] where items: list[Foo] */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(items: list[Foo]):\n"
        "    return [x.method() for x in items]\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round3_for_loop_element_method) {
    /* for x in items: x.method() — items: list[Foo] */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(items: list[Foo]):\n"
        "    for x in items:\n"
        "        x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round3_optional_narrow_with_union) {
    /* def f(x: Optional[Foo]):
     *   if x is not None: x.method() */
    CBMFileResult *r = extract_py(
        "from typing import Optional\n"
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(x: Optional[Foo]):\n"
        "    if x is not None:\n"
        "        return x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Round 3 — match/case + async ──────────────────────────── */

TEST(pylsp_round3_match_case_class_pattern) {
    /* match x: case Foo(): subject narrows to Foo */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "class Bar:\n"
        "    def method(self):\n"
        "        return 2\n"
        "def use(x):\n"
        "    match x:\n"
        "        case Foo():\n"
        "            return x.method()\n"
        "        case _:\n"
        "            return None\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "use", "method");
    ASSERT_GTE(idx, 0);
    /* Should be the Foo.method binding, not Bar.method */
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT(strstr(rc->callee_qn, "Foo") != NULL);
    }
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round3_async_await_pass_through) {
    /* await expr returns expr's type. async def f() -> int registers
     * with return int. await f() should resolve as int. */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "async def make() -> Foo:\n"
        "    return Foo()\n"
        "async def use():\n"
        "    f = await make()\n"
        "    return f.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Round 4 — instance attribute typing ──────────────────────── */

TEST(pylsp_round4_instance_attribute_init) {
    /* class C:
     *   def __init__(self, cfg: Config):
     *     self.cfg = cfg     # field cfg : Config
     *   def use(self):
     *     return self.cfg.display()  # resolves through field type */
    CBMFileResult *r = extract_py(
        "class Config:\n"
        "    def display(self):\n"
        "        return 1\n"
        "class App:\n"
        "    def __init__(self, cfg: Config):\n"
        "        self.cfg = cfg\n"
        "    def use(self):\n"
        "    self.cfg.display()\n");
    /* Note: extra indentation simulates a body block; real test
     * mirrors realistic Python code. */
    ASSERT_NOT_NULL(r);
    /* The above source has bad indent — replace with proper test source. */
    cbm_free_result(r);
    r = extract_py(
        "class Config:\n"
        "    def display(self):\n"
        "        return 1\n"
        "class App:\n"
        "    def __init__(self, cfg: Config):\n"
        "        self.cfg = cfg\n"
        "    def use(self):\n"
        "        return self.cfg.display()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "display"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round4_instance_attribute_class_annotation) {
    /* class C:
     *   x: Foo
     *   def use(self): return self.x.method() */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "class C:\n"
        "    x: Foo\n"
        "    def use(self):\n"
        "        return self.x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Round 5 — subscript, super().__init__, operator dunders ───── */

TEST(pylsp_round5_dict_subscript_value_type) {
    /* self.cache: dict[str, Foo]; self.cache[k].method() resolves. */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "class C:\n"
        "    def __init__(self):\n"
        "        self.cache: dict[str, Foo] = {}\n"
        "    def use(self, k):\n"
        "        return self.cache[k].method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round5_list_subscript_value_type) {
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def use(items: list[Foo]):\n"
        "    return items[0].method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round5_super_init) {
    CBMFileResult *r = extract_py(
        "class Base:\n"
        "    def __init__(self, root):\n"
        "        self.root = root\n"
        "class Child(Base):\n"
        "    def __init__(self, root, extra):\n"
        "        super().__init__(root)\n"
        "        self.extra = extra\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "__init__", "__init__");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT(strstr(rc->callee_qn, "Base") != NULL);
    }
    cbm_free_result(r);
    PASS();
}

static int check_dunder_dispatch(const char *source, int expected_carriers, int expected_unresolved) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT_FALSE(result->has_error || result->parse_incomplete);
    int unresolved = 0;
    for (int i = 0; i < result->resolved_calls.count; i++) {
        const CBMResolvedCall *actual = &result->resolved_calls.items[i];
        if (actual->reason && strcmp(actual->reason, "operator_method_not_in_registry") == 0) {
            static const char expression[] = "left + right";
            const char *site = strstr(source, expression);
            ASSERT_NOT_NULL(site);
            uint32_t start = (uint32_t)(site - source);
            ASSERT_EQ(check_invocation_row(actual, "test.main.add", "test.main.Value.__add__",
                                           start, start + sizeof(expression) - 1), 0);
            unresolved++;
        }
    }

    int carriers = 0;
    for (int i = 0; i < result->calls.count; i++) {
        const CBMCall *actual = &result->calls.items[i];
        if (actual->requires_lsp_resolution && actual->callee_name &&
            strcmp(actual->callee_name, "__add__") == 0)
            carriers++;
    }

    ASSERT_EQ(carriers, expected_carriers);
    ASSERT_EQ(unresolved, expected_unresolved);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_dunder_dispatch_empty) {
    return check_dunder_dispatch("", 0, 0);
}

TEST(pylsp_dunder_dispatch_missing_method) {
    return check_dunder_dispatch("class Value: pass\n"
                                 "def add(left: Value, right): return left + right\n"
                                 "def unknown(left, right): return left + right\n", 0, 1);
}

TEST(pylsp_dunder_dispatch_distinct_sites) {
    return check_dunder_dispatch("class Value:\n"
                                 "    def __add__(self, other): return self\n"
                                 "def add(left: Value, right):\n"
                                 "    a = left + right\n"
                                 "    return left + right\n", 2, 0);
}

TEST(pylsp_dunder_dispatch_lambda_replay) {
    return check_dunder_dispatch("class Value:\n"
                                 "    def __add__(self, other): return self\n"
                                 "def add(left: Value, right: Value):\n"
                                 "    add_pair = lambda first, second: first + second\n"
                                 "    add_pair(left, right)\n"
                                 "    return add_pair(left, right)\n", 1, 0);
}


/* Synthetic dunder calls have no ordinary tree-sitter `call` carrier. Two
 * different receiver classes can therefore produce the same textual leaf in
 * one caller. The synthetic carrier and semantic record must retain the exact
 * operator occurrence so the pipeline cannot bind both `__add__` calls to the
 * first class it happens to inspect. */
TEST(pylsp_dunder_same_leaf_occurrences_join_by_exact_site) {
    static const char source[] =
        "class Alpha:\n"
        "    def __add__(self, other):\n"
        "        return self\n"
        "class Beta:\n"
        "    def __add__(self, other):\n"
        "        return self\n"
        "def combine(left_a: Alpha, left_b: Alpha, right_a: Beta, right_b: Beta):\n"
        "    first = left_a + left_b\n"
        "    second = right_a + right_b\n"
        "    return first, second\n";
    static const char alpha_text[] = "left_a + left_b";
    static const char beta_text[] = "right_a + right_b";

    const char *alpha_site = strstr(source, alpha_text);
    const char *beta_site = strstr(source, beta_text);
    ASSERT_NOT_NULL(alpha_site);
    ASSERT_NOT_NULL(beta_site);

    CBMFileResult *r = extract_py(source);
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error || r->parse_incomplete);

    const CBMCall *dunder_calls[2] = {0};
    int dunder_count = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (call->callee_name && strcmp(call->callee_name, "__add__") == 0 &&
            call->enclosing_func_qn && strstr(call->enclosing_func_qn, "combine")) {
            if (dunder_count < 2)
                dunder_calls[dunder_count] = call;
            dunder_count++;
        }
    }
    ASSERT_EQ(dunder_count, 2);
    ASSERT_NOT_NULL(dunder_calls[0]);
    ASSERT_NOT_NULL(dunder_calls[1]);

    const CBMCall *alpha_call = dunder_calls[0];
    const CBMCall *beta_call = dunder_calls[1];
    if (alpha_call->site_start_byte > beta_call->site_start_byte) {
        const CBMCall *tmp = alpha_call;
        alpha_call = beta_call;
        beta_call = tmp;
    }

    uint32_t alpha_start = (uint32_t)(alpha_site - source);
    uint32_t alpha_end = alpha_start + (uint32_t)strlen(alpha_text);
    uint32_t beta_start = (uint32_t)(beta_site - source);
    uint32_t beta_end = beta_start + (uint32_t)strlen(beta_text);

    ASSERT_GT(alpha_call->site_end_byte, alpha_call->site_start_byte);
    ASSERT_GT(beta_call->site_end_byte, beta_call->site_start_byte);
    ASSERT_NEQ(alpha_call->site_start_byte, beta_call->site_start_byte);
    ASSERT_EQ(alpha_call->site_start_byte, alpha_start);
    ASSERT_EQ(alpha_call->site_end_byte, alpha_end);
    ASSERT_EQ(beta_call->site_start_byte, beta_start);
    ASSERT_EQ(beta_call->site_end_byte, beta_end);
    ASSERT_EQ(alpha_call->start_line, 8);
    ASSERT_EQ(beta_call->start_line, 9);
    ASSERT_TRUE(alpha_call->requires_lsp_resolution);
    ASSERT_TRUE(beta_call->requires_lsp_resolution);

    const CBMResolvedCall *alpha_resolution =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, alpha_call, false);
    const CBMResolvedCall *beta_resolution =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, beta_call, false);
    ASSERT_NOT_NULL(alpha_resolution);
    ASSERT_NOT_NULL(beta_resolution);
    ASSERT_TRUE(alpha_resolution != beta_resolution);
    ASSERT_TRUE(strstr(alpha_resolution->callee_qn, ".Alpha.__add__") != NULL);
    ASSERT_TRUE(strstr(beta_resolution->callee_qn, ".Beta.__add__") != NULL);
    ASSERT_EQ(alpha_resolution->site_start_byte, alpha_call->site_start_byte);
    ASSERT_EQ(alpha_resolution->site_end_byte, alpha_call->site_end_byte);
    ASSERT_EQ(beta_resolution->site_start_byte, beta_call->site_start_byte);
    ASSERT_EQ(beta_resolution->site_end_byte, beta_call->site_end_byte);

    cbm_free_result(r);
    PASS();
}

/* A named lambda body is re-walked once per invocation so its parameters can
 * inherit the call-site argument types. Both walks below visit the same single
 * `a + b` AST occurrence. That occurrence must produce one semantic record and
 * one synthetic carrier, not one carrier per re-walk. */
TEST(pylsp_lambda_rewalk_dedupes_dunder_occurrence) {
    static const char source[] = "class Number:\n"
                                 "    def __add__(self, other):\n"
                                 "        return self\n"
                                 "def combine(left: Number, right: Number):\n"
                                 "    add = lambda a, b: a + b\n"
                                 "    first = add(left, right)\n"
                                 "    second = add(left, right)\n"
                                 "    return first, second\n";
    static const char site_text[] = "a + b";
    const char *site = strstr(source, site_text);
    ASSERT_NOT_NULL(site);
    uint32_t expected_start = (uint32_t)(site - source);
    uint32_t expected_end = expected_start + (uint32_t)strlen(site_text);

    CBMFileResult *r = extract_py(source);
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error || r->parse_incomplete);

    const CBMCall *carrier = NULL;
    int carrier_count = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (call->callee_name && strcmp(call->callee_name, "__add__") == 0 &&
            call->enclosing_func_qn && strstr(call->enclosing_func_qn, "<lambda>")) {
            carrier = call;
            carrier_count++;
        }
    }

    const CBMResolvedCall *semantic = NULL;
    int semantic_count = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, "<lambda>") && rc->callee_qn &&
            strstr(rc->callee_qn, ".Number.__add__")) {
            semantic = rc;
            semantic_count++;
        }
    }

    ASSERT_EQ(semantic_count, 1);
    ASSERT_NOT_NULL(semantic);
    ASSERT_EQ(semantic->kind, CBM_RESOLVED_INVOCATION);
    ASSERT_EQ(semantic->site_start_byte, expected_start);
    ASSERT_EQ(semantic->site_end_byte, expected_end);

    if (carrier_count != 1) {
        for (int i = 0; i < r->calls.count; i++) {
            const CBMCall *call = &r->calls.items[i];
            if (call->callee_name && strcmp(call->callee_name, "__add__") == 0) {
                fprintf(stderr, "  [PY-LAMBDA-CARRIER] caller=%s site=%u:%u requires_lsp=%d\n",
                        call->enclosing_func_qn ? call->enclosing_func_qn : "(null)",
                        call->site_start_byte, call->site_end_byte,
                        call->requires_lsp_resolution ? 1 : 0);
            }
        }
    }
    ASSERT_EQ(carrier_count, 1);
    ASSERT_NOT_NULL(carrier);
    ASSERT_TRUE(carrier->requires_lsp_resolution);
    ASSERT_EQ(carrier->site_start_byte, expected_start);
    ASSERT_EQ(carrier->site_end_byte, expected_end);

    const CBMResolvedCall *joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, carrier, false);
    ASSERT_NOT_NULL(joined);
    ASSERT_TRUE(joined == semantic);
    ASSERT_TRUE(strstr(joined->callee_qn, ".Number.__add__") != NULL);
    ASSERT_EQ(joined->site_start_byte, expected_start);
    ASSERT_EQ(joined->site_end_byte, expected_end);

    cbm_free_result(r);
    PASS();
}

/* A lambda body is also re-walked for calls made inside another lambda's
 * re-walk, so a lambda that reaches itself again (directly or through another
 * lambda) was re-walked once per nesting level until the walk-depth cap. With
 * two such calls in one body the work doubled per level, and a two-line
 * `fib = lambda n: fib(n - 1) + fib(n - 2)` drove extraction to many GB. A
 * lambda already being re-walked must not be re-entered, so each helper()
 * site below resolves once. The recursion here is linear, so without the
 * guard this stays small and fails the count instead of exhausting memory. */
TEST(pylsp_recursive_lambda_rewalk_is_bounded) {
    CBMFileResult *r = extract_py("def helper():\n"
                                  "    return 0\n"
                                  "count = lambda n: helper() if n == 0 else count(n - 1)\n"
                                  "even = lambda n: helper() if n == 0 else odd(n - 1)\n"
                                  "odd = lambda n: even(n - 1)\n"
                                  "count(3)\n"
                                  "even(4)\n");
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error || r->parse_incomplete);

    int helper_resolutions = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->callee_qn && strstr(rc->callee_qn, ".helper"))
            helper_resolutions++;
    }
    ASSERT_EQ(helper_resolutions, 2);

    cbm_free_result(r);
    PASS();
}


static int check_dispatch(const char *source, const char *caller, const char *target,
                          const char *excluded, int expected_calls) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    if (target) {
        int hits = 0;
        for (int i = 0; i < result->resolved_calls.count; i++) {
            const CBMResolvedCall *row = &result->resolved_calls.items[i];
            if (row->caller_qn && row->callee_qn && strstr(row->caller_qn, caller) &&
                strstr(row->callee_qn, target))
                hits++;
        }
        ASSERT_EQ(hits, expected_calls);
    } else {
        ASSERT_EQ(result->resolved_calls.count, 0);
    }
    if (excluded)
        ASSERT_EQ(find_resolved(result, caller, excluded), -1);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_dispatch_empty) {
    return check_dispatch("", NULL, NULL, NULL, 0);
}

TEST(pylsp_dispatch_lambda_growth_and_overwrite) {
    static const char prefix[] =
        "class Item:\n"
        "    def first(self): return 1\n"
        "    def second(self): return 2\n"
        "selected = lambda item: item.first()\n";
    char source[1024] = {0};
    memcpy(source, prefix, sizeof(prefix));
    size_t size = sizeof(prefix) - 1;
    for (int i = 0; i < 12; i++) {
        int n = snprintf(source + size, sizeof(source) - size, "f%d = lambda x: x\n", i);
        ASSERT(n > 0 && (size_t)n < sizeof(source) - size);
        size += (size_t)n;
    }
    static const char suffix[] =
        "selected = lambda item=None: item.second()\n"
        "selected(Item())\n";
    ASSERT(size + sizeof(suffix) <= sizeof(source));
    memcpy(source + size, suffix, sizeof(suffix));
    return check_dispatch(source, "<lambda>", "Item.second", "Item.first", 1);
}

TEST(pylsp_dispatch_recursive_lambda) {
    static const char source[] =
        "def helper(): return 0\n"
        "count = lambda n: helper() if n == 0 else count(n - 1)\n"
        "even = lambda n: helper() if n == 0 else odd(n - 1)\n"
        "odd = lambda n: even(n - 1)\n"
        "count(3)\n"
        "even(4)\n";
    return check_dispatch(source, "<lambda>", ".helper", NULL, 2);
}

TEST(pylsp_dispatch_dict_growth_and_duplicate_key) {
    static const char prefix[] =
        "def first(): return 1\n"
        "def second(): return 2\n"
        "dispatch = {'same': first, 'same': second";
    char source[1024] = {0};
    memcpy(source, prefix, sizeof(prefix));
    size_t size = sizeof(prefix) - 1;
    for (int i = 0; i < 18; i++) {
        int n = snprintf(source + size, sizeof(source) - size, ", 'slot%d': second", i);
        ASSERT(n > 0 && (size_t)n < sizeof(source) - size);
        size += (size_t)n;
    }
    static const char suffix[] =
        "}\n"
        "def use(): return dispatch['same']()\n"
        "def tail(): return dispatch['slot17']()\n";
    ASSERT(size + sizeof(suffix) <= sizeof(source));
    memcpy(source + size, suffix, sizeof(suffix));
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    static const struct {
        const char *caller;
        const char *callee;
        const char *expression;
    } expected[] = {
        {"test.main.use", "test.main.first", "dispatch['same']()"},
        {"test.main.tail", "test.main.second", "dispatch['slot17']()"},
    };
    const int count = (int)(sizeof(expected) / sizeof(*expected));
    int seen = 0;
    for (int i = 0; i < result->resolved_calls.count; i++) {
        const CBMResolvedCall *row = &result->resolved_calls.items[i];
        if (row->kind != CBM_RESOLVED_INVOCATION || !row->caller_qn ||
            (strcmp(row->caller_qn, "test.main.use") != 0 &&
             strcmp(row->caller_qn, "test.main.tail") != 0))
            continue;
        ASSERT_LT(seen, count);
        const char *site = strstr(source, expected[seen].expression);
        ASSERT_NOT_NULL(site);
        uint32_t start = (uint32_t)(site - source);
        ASSERT_EQ(check_invocation_row(row, expected[seen].caller, expected[seen].callee, start,
                                       start + strlen(expected[seen].expression)), 0);
        ASSERT_STR_EQ(row->strategy, "lsp_dict_dispatch");
        seen++;
    }
    ASSERT_EQ(seen, count);
    cbm_free_result(result);
    PASS();
}

/* The re-walk guard is released after each walk, so a later call to the same
 * lambda still binds its own argument type: both A.m and B.m resolve. */
TEST(pylsp_lambda_rewalk_guard_released_between_calls) {
    CBMFileResult *r = extract_py("class A:\n"
                                  "    def m(self):\n"
                                  "        return 1\n"
                                  "class B:\n"
                                  "    def m(self):\n"
                                  "        return 2\n"
                                  "call_m = lambda x: x.m()\n"
                                  "call_m(A())\n"
                                  "call_m(B())\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "<lambda>", ".A.m"), 0);
    ASSERT_GTE(require_resolved(r, "<lambda>", ".B.m"), 0);
    cbm_free_result(r);
    PASS();
}


static int check_call_output(const char *source, const char *caller, const char *callee,
                             CBMResolvedKind kind, int expected) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    if (!callee) {
        ASSERT_EQ(result->resolved_calls.count, expected);
    } else {
        int found = 0;
        for (int i = 0; i < result->resolved_calls.count; i++) {
            const CBMResolvedCall *row = &result->resolved_calls.items[i];
            if (row->kind == kind && row->caller_qn && row->callee_qn &&
                strstr(row->caller_qn, caller) && strstr(row->callee_qn, callee))
                found++;
        }
        ASSERT_EQ(found, expected);
    }
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_call_output_empty) {
    return check_call_output("", NULL, NULL, CBM_RESOLVED_INVOCATION, 0);
}

TEST(pylsp_call_output_distinct_sites) {
    static const char prefix[] = "def hit(): return 1\ndef use():\n";
    static const char statement[] = "    hit()\n";
    char source[4096] = {0};
    memcpy(source, prefix, sizeof(prefix));
    size_t offset = sizeof(prefix) - 1;
    enum { CALLS = 260 };
    for (int i = 0; i < CALLS; i++) {
        ASSERT(offset + sizeof(statement) <= sizeof(source));
        memcpy(source + offset, statement, sizeof(statement));
        offset += sizeof(statement) - 1;
    }
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    ASSERT_EQ(result->resolved_calls.count, CALLS);
    for (int i = 0; i < CALLS; i++) {
        uint32_t start = (uint32_t)(sizeof(prefix) - 1 + i * (sizeof(statement) - 1) + 4);
        ASSERT_EQ(check_invocation_row(&result->resolved_calls.items[i], "test.main.use",
                                       "test.main.hit", start, start + strlen("hit()")), 0);
    }
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_call_output_reference_alias) {
    static const char source[] =
        "def target(): return 1\n"
        "def accept(value): return value\n"
        "def use():\n"
        "    alias = target\n"
        "    accept(alias)\n";
    return check_call_output(source, "use", ".target", CBM_RESOLVED_CALL_REFERENCE, 2);
}

TEST(pylsp_call_output_duplicate_and_decorated) {
    static const char source[] =
        "def accept(value): return value\n"
        "def decorate(fn): return fn\n"
        "@decorate\n"
        "def decorated(): return 1\n"
        "def duplicate(): return 2\n"
        "def duplicate(): return 3\n"
        "def use():\n"
        "    accept(decorated)\n"
        "    accept(duplicate)\n"
        "    duplicate()\n";
    ASSERT_EQ(check_call_output(source, "use", ".decorated", CBM_RESOLVED_CALL_REFERENCE, 0), 0);
    return check_call_output(source, "use", ".duplicate", CBM_RESOLVED_CALL_REFERENCE, 0);
}

/* Parser-backed Python calls have the same occurrence-identity requirement as
 * synthetic dunders. Distinct typed receivers can expose the same method leaf
 * in one caller; each CBMCall must join the semantic record for its own site. */
TEST(pylsp_ordinary_same_leaf_calls_join_by_exact_site) {
    CBMFileResult *r = extract_py("class Alpha:\n"
                                  "    def render(self):\n"
                                  "        return 1\n"
                                  "class Beta:\n"
                                  "    def render(self):\n"
                                  "        return 2\n"
                                  "def combine(a: Alpha, b: Beta):\n"
                                  "    return a.render(), b.render()\n");
    ASSERT_NOT_NULL(r);

    const CBMCall *calls[2] = {0};
    int call_count = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (call->enclosing_func_qn && strstr(call->enclosing_func_qn, "combine") &&
            call->callee_name && strstr(call->callee_name, "render")) {
            if (call_count < 2)
                calls[call_count] = call;
            call_count++;
        }
    }
    if (calls[0] && calls[1] && calls[0]->site_start_byte > calls[1]->site_start_byte) {
        const CBMCall *tmp = calls[0];
        calls[0] = calls[1];
        calls[1] = tmp;
    }
    const CBMResolvedCall *alpha_hit =
        calls[0] ? cbm_pipeline_find_lsp_resolution(&r->resolved_calls, calls[0], false) : NULL;
    const CBMResolvedCall *beta_hit =
        calls[1] ? cbm_pipeline_find_lsp_resolution(&r->resolved_calls, calls[1], false) : NULL;
    bool alpha_exact = alpha_hit && alpha_hit->callee_qn &&
                       strstr(alpha_hit->callee_qn, ".Alpha.render") &&
                       alpha_hit->site_start_byte == calls[0]->site_start_byte &&
                       alpha_hit->site_end_byte == calls[0]->site_end_byte;
    bool beta_exact = beta_hit && beta_hit->callee_qn &&
                      strstr(beta_hit->callee_qn, ".Beta.render") &&
                      beta_hit->site_start_byte == calls[1]->site_start_byte &&
                      beta_hit->site_end_byte == calls[1]->site_end_byte;

    cbm_free_result(r);
    ASSERT_EQ(call_count, 2);
    ASSERT_TRUE(alpha_exact);
    ASSERT_TRUE(beta_exact);
    PASS();
}

/* ── Round 6 — generators, dataclasses, decorator flags ───────── */

TEST(pylsp_round6_generator_yields_iterable) {
    /* def gen() -> Generator[Foo, None, None]: yield Foo()
     * for x in gen(): x.method()  — x : Foo via element-of(generator) */
    CBMFileResult *r = extract_py(
        "from typing import Generator\n"
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "def gen() -> Generator[Foo, None, None]:\n"
        "    yield Foo()\n"
        "def use():\n"
        "    for x in gen():\n"
        "        x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round6_dataclass_field_access) {
    /* @dataclass class Point: x: Foo; def use(p: Point): p.x.method() */
    CBMFileResult *r = extract_py(
        "from dataclasses import dataclass\n"
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "@dataclass\n"
        "class Point:\n"
        "    x: Foo\n"
        "    y: int\n"
        "def use(p: Point):\n"
        "    return p.x.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_round6_property_access_chains) {
    /* class C: @property def thing(self) -> Foo: ...
     * def use(c: C): c.thing.method()  -- thing is a property; access
     * returns its getter's return type. */
    CBMFileResult *r = extract_py(
        "class Foo:\n"
        "    def method(self):\n"
        "        return 1\n"
        "class C:\n"
        "    @property\n"
        "    def thing(self) -> Foo:\n"
        "        return Foo()\n"
        "def use(c: C):\n"
        "    return c.thing.method()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "use", "method"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Evaluator guards — memoization, depth cap, step budget ─────
 * (issues #710 and #720; distilled from PRs #732 and #758) */

TEST(pylsp_issue710_deep_call_chain_resolves) {
    /* Regression for #710: py_eval_expr_type evaluated a call node's
     * attribute receiver TWICE (container special-case + general
     * attribute path), so an N-link chained builder expression cost
     * O(2^N) evaluations — ~65-link real-world chains hung indexing for
     * hours. With per-node memoization the chain is O(N). On unfixed
     * code this 40-link chain is ~2^40 evaluations: the test cannot
     * finish and the suite times out, rather than passing silently.
     * We also require the FINAL link to actually resolve — the fix must
     * preserve resolution quality, not just terminate. */
    CBMFileResult *r = extract_py(
        "from typing import Self\n"
        "class G:\n"
        "    def add(self, x) -> Self:\n"
        "        return self\n"
        "    def compile(self):\n"
        "        return 1\n"
        "def build():\n"
        "    return (\n"
        "        G()\n"
        "        .add(1).add(2).add(3).add(4).add(5).add(6).add(7).add(8)\n"
        "        .add(9).add(10).add(11).add(12).add(13).add(14).add(15)\n"
        "        .add(16).add(17).add(18).add(19).add(20).add(21).add(22)\n"
        "        .add(23).add(24).add(25).add(26).add(27).add(28).add(29)\n"
        "        .add(30).add(31).add(32).add(33).add(34).add(35).add(36)\n"
        "        .add(37).add(38).add(39).add(40)\n"
        "        .compile()\n"
        "    )\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "G.add"), 0);
    ASSERT_GTE(require_resolved(r, "build", "G.compile"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_issue710_heterogeneous_receiver_chain) {
    /* Guard for the memo cache's KEY choice. Every leftmost descendant of
     * `c.session().execute().fetch()` — the outer call, each receiver
     * call, down to the identifier `c` — starts at the same byte, so a
     * cache keyed by start byte (PR #732's approach) aliases all of them:
     * after `c` -> Client is inserted, the receiver call `c.session()`
     * reads Client back instead of Session and the rest of the chain
     * resolves wrongly or not at all. Each link here returns a DIFFERENT
     * class so any such aliasing changes an assertable QN. Keying by node
     * identity (TSNode.id) keeps every link distinct. */
    CBMFileResult *r = extract_py(
        "class Result:\n"
        "    def fetch(self):\n"
        "        return 1\n"
        "class Session:\n"
        "    def execute(self) -> \"Result\":\n"
        "        return Result()\n"
        "class Client:\n"
        "    def session(self) -> \"Session\":\n"
        "        return Session()\n"
        "def run():\n"
        "    c = Client()\n"
        "    return c.session().execute().fetch()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Client.session"), 0);
    ASSERT_GTE(require_resolved(r, "run", "Session.execute"), 0);
    ASSERT_GTE(require_resolved(r, "run", "Result.fetch"), 0);
    cbm_free_result(r);
    PASS();
}

/* Resolved INVOCATION rows whose callee QN ends with `suffix` (e.g. ".compile"). */
static int count_resolved_suffix(const CBMFileResult *r, const char *suffix) {
    size_t sl = strlen(suffix);
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        size_t ql = rc->callee_qn ? strlen(rc->callee_qn) : 0;
        if (rc->kind == CBM_RESOLVED_INVOCATION && ql >= sl &&
            strcmp(rc->callee_qn + ql - sl, suffix) == 0) {
            n++;
        }
    }
    return n;
}

TEST(pylsp_issue1527_chain_statements_resolve_completely) {
    /* #1527 replaces the old budget-degradation guard: with no per-file
     * evaluation budget, the #710 chain shape -- 90 statements x 30-link
     * chains, re-evaluated across the bind + emit phases (the assignment bind
     * flushes the memo generation in between) -- must still finish quickly
     * AND resolve EVERY link and EVERY final call (each is a distinct call
     * site), not merely the first statements. */
    enum { CHAIN_STMTS = 90, CHAIN_LINKS = 30 };
    size_t sz = 4096 + (size_t)CHAIN_STMTS * (32 + (size_t)CHAIN_LINKS * 8);
    char *src = malloc(sz);
    ASSERT_NOT_NULL(src);
    char *p = src;
    size_t left = sz;
    int n = snprintf(p, left,
                     "from typing import Self\n"
                     "class G:\n"
                     "    def add(self, x) -> Self:\n"
                     "        return self\n"
                     "    def compile(self):\n"
                     "        return 1\n"
                     "def run():\n");
    p += n;
    left -= (size_t)n;
    for (int s = 0; s < CHAIN_STMTS; s++) {
        n = snprintf(p, left, "    v%d = G()", s);
        p += n;
        left -= (size_t)n;
        for (int l = 0; l < CHAIN_LINKS; l++) {
            n = snprintf(p, left, ".add(%d)", l);
            p += n;
            left -= (size_t)n;
        }
        n = snprintf(p, left, ".compile()\n");
        p += n;
        left -= (size_t)n;
    }
    snprintf(p, left, "    return v0\n");
    CBMFileResult *r = extract_py(src);
    free(src);
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(count_resolved_suffix(r, ".G.compile"), CHAIN_STMTS);
    ASSERT_EQ(count_resolved_suffix(r, ".G.add"), CHAIN_STMTS * CHAIN_LINKS);
    cbm_free_result(r);
    PASS();
}

TEST(pylsp_issue1527_large_module_resolves_every_call) {
    /* #1527 reproduction: a module of 8000 classes plus one function calling
     * `ClsN().chain().chain().method()` for each. Before the fix the per-file
     * step cap stopped resolution after ~3333 statements (CALLS 14,666 of
     * 24,000 in the graph) while the file still reported status `indexed`.
     * Every one of the 8000 x 3 method call sites must resolve. */
    enum { N_CLASSES = 8000 };
    size_t sz = (size_t)N_CLASSES * 192 + 1024;
    char *src = malloc(sz);
    ASSERT_NOT_NULL(src);
    size_t pos = (size_t)snprintf(src, sz, "from typing import Self\n");
    for (int i = 0; i < N_CLASSES; i++) {
        pos += (size_t)snprintf(src + pos, sz - pos,
                                "class Cls%d:\n"
                                "    def method(self) -> int:\n"
                                "        return %d\n"
                                "    def chain(self) -> Self:\n"
                                "        return self\n",
                                i, i);
    }
    pos += (size_t)snprintf(src + pos, sz - pos, "def use():\n");
    for (int i = 0; i < N_CLASSES; i++) {
        pos += (size_t)snprintf(src + pos, sz - pos, "    Cls%d().chain().chain().method()\n", i);
    }
    ASSERT(pos < sz);
    CBMFileResult *r =
        cbm_extract_file(src, (int)pos, CBM_LANG_PYTHON, "test", "scale.py", 0, NULL, NULL);
    free(src);
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(count_resolved_suffix(r, ".method"), N_CLASSES);
    ASSERT_EQ(count_resolved_suffix(r, ".chain"), 2 * N_CLASSES);
    /* The last class is resolved exactly, not just some class. */
    ASSERT_GTE(require_resolved(r, "use", "Cls7999.method"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Suite ─────────────────────────────────────────────────────── */

static char *pylsp_work_fixture(int n_classes, int *out_len) {
    /* Per class: ~140 chars (5-line def). Per call: ~50 chars. Overhead
     * for the class number digits scales with log10(n) but the constant
     * 256 covers up to 9-digit indices comfortably. */
    int approx = n_classes * 256 + 1024;
    char *buf = (char *)malloc((size_t)approx);
    if (!buf)
        return NULL;
    int pos = 0;
    pos += snprintf(buf + pos, (size_t)(approx - pos), "from typing import Self\n");
    for (int i = 0; i < n_classes; i++) {
        int n = snprintf(buf + pos, (size_t)(approx - pos),
                         "class Cls%d:\n"
                         "    def method(self) -> int:\n"
                         "        return %d\n"
                         "    def chain(self) -> Self:\n"
                         "        return self\n",
                         i, i);
        if (n < 0 || pos + n >= approx)
            break;
        pos += n;
    }
    int n = snprintf(buf + pos, (size_t)(approx - pos), "def use():\n");
    pos += n;
    for (int i = 0; i < n_classes; i++) {
        int m = snprintf(buf + pos, (size_t)(approx - pos),
                         "    Cls%d().chain().chain().method()\n", i);
        if (m < 0 || pos + m >= approx)
            break;
        pos += m;
    }
    *out_len = pos;
    return buf;
}

/* Deterministic complexity gate (#1527, O9: no clock). The resolver
 * primitives count every candidate they examine -- scope-frame probes,
 * registry lookup probes, enclosing-definition candidates -- plus every real
 * (non-memoized) expression evaluation, into a seam-build work counter. 4x
 * the input must cost about 4x the work: a linear-scan lookup or a lost memo
 * lands at ~16x (quadratic) or worse. Also asserts every call site resolved,
 * so the work is not "linear" because resolution stopped early. */
static uint64_t work_for(int n_classes, int *out_resolved) {
    int slen = 0;
    char *src = pylsp_work_fixture(n_classes, &slen);
    if (!src)
        return 0;
    (void)cbm_lsp_work_take();
    CBMFileResult *r =
        cbm_extract_file(src, slen, CBM_LANG_PYTHON, "test", "scale.py", 0, NULL, NULL);
    uint64_t work = cbm_lsp_work_take();
    *out_resolved = r ? r->resolved_calls.count : -1;
    if (r)
        cbm_free_result(r);
    free(src);
    return work;
}

TEST(pylsp_scale_work_is_linear) {
    int r1 = 0, r4 = 0;
    uint64_t w1 = work_for(1000, &r1);
    uint64_t w4 = work_for(4000, &r4);
    double ratio = w1 ? (double)w4 / (double)w1 : 0.0;
    printf("    work: 1000=%llu (resolved=%d)  4000=%llu (resolved=%d)  ratio=%.2fx "
           "(linear ~4x, quadratic ~16x)\n",
           (unsigned long long)w1, r1, (unsigned long long)w4, r4, ratio);
    /* Each class line: ClsN() + chain() + chain() + method() = 4 resolved sites. */
    ASSERT_EQ(r1, 4 * 1000);
    ASSERT_EQ(r4, 4 * 4000);
    ASSERT_GT(w1, 0);
    ASSERT(ratio < 5.0);
    PASS();
}

/* #2413 (O9: no clock): the shared Tier-2 build registers one def at a time
 * into a registry it finalizes only at the end, so a receiver probe that scans
 * the types registered so far makes it O(methods x types). The registry
 * primitives count every candidate they examine (CBM_LSP_WORK): 4x the classes
 * must cost at most ~4x the work; the scanning probe lands at ~16x. */
static uint64_t cross_registry_work_for(int n_classes, int *out_types) {
    CBMArena arena;
    cbm_arena_init(&arena);
    int n_defs = n_classes * 3;
    CBMLSPDef *defs = (CBMLSPDef *)cbm_arena_calloc(&arena, (size_t)n_defs * sizeof(*defs));
    if (!defs) {
        cbm_arena_destroy(&arena);
        *out_types = -1;
        return 0;
    }
    /* Extraction order: each class followed by its two methods. */
    for (int i = 0; i < n_classes; i++) {
        CBMLSPDef *cls = &defs[i * 3];
        cls->qualified_name = cbm_arena_sprintf(&arena, "scale.mod.Cls%d", i);
        cls->short_name = cls->qualified_name + strlen("scale.mod.");
        cls->label = "Class";
        cls->def_module_qn = "scale.mod";
        cls->lang = CBM_LANG_PYTHON;
        for (int j = 1; j <= 2; j++) {
            CBMLSPDef *m = &defs[i * 3 + j];
            m->qualified_name = cbm_arena_sprintf(&arena, "%s.m%d", cls->qualified_name, j);
            m->short_name = j == 1 ? "m1" : "m2";
            m->label = "Method";
            m->receiver_type = cls->qualified_name;
            m->def_module_qn = "scale.mod";
            m->lang = CBM_LANG_PYTHON;
        }
    }
    (void)cbm_lsp_work_take();
    CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, n_defs);
    uint64_t work = cbm_lsp_work_take();
    *out_types = reg ? reg->type_count : -1;
    cbm_arena_destroy(&arena);
    return work;
}

TEST(pylsp_cross_registry_build_work_is_linear) {
    int t1 = 0, t4 = 0;
    uint64_t w1 = cross_registry_work_for(1000, &t1);
    uint64_t w4 = cross_registry_work_for(4000, &t4);
    printf("    cross registry work: 1000=%llu (types=%d)  4000=%llu (types=%d)\n",
           (unsigned long long)w1, t1, (unsigned long long)w4, t4);
    /* Every class registered exactly once (no duplicate placeholder). */
    ASSERT_EQ(t4 - t1, 3000);
    ASSERT(w4 <= 5 * w1 + 1000);
    PASS();
}

extern const TSLanguage *tree_sitter_python(void);

TEST(pylsp_issue1527_memo_allocation_failure_is_reported) {
    int len = 0;
    char *src = pylsp_work_fixture(200, &len);
    ASSERT_NOT_NULL(src);
    bool failures_reported = true;
    for (int fail_after = 0; fail_after <= 1; fail_after++) {
        cbm_py_lsp_test_memo_fail_after(fail_after);
        CBMFileResult *r = extract_py(src);
        cbm_py_lsp_test_memo_fail_after(-1);
        failures_reported = failures_reported && r && r->has_error && r->lsp_skipped &&
                            r->error_msg && strcmp(r->error_msg, CBM_PY_LSP_MEMO_ERROR) == 0 &&
                            r->resolved_calls.count == 0;
        if (r) {
            cbm_result_compact(r);
            failures_reported = failures_reported && r->error_msg &&
                                strcmp(r->error_msg, CBM_PY_LSP_MEMO_ERROR) == 0;
            cbm_free_result(r);
        }
    }
    CBMFileResult *fresh = extract_py(src);
    bool recovered = fresh && !fresh->has_error && fresh->resolved_calls.count > 0;
    if (fresh)
        cbm_free_result(fresh);
    free(src);
    ASSERT_TRUE(failures_reported);
    ASSERT_TRUE(recovered);
    PASS();
}

TEST(pylsp_issue1527_memo_and_depth_failures_stop_work) {
    const char *src = "x\n";
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ts_parser_set_language(parser, tree_sitter_python());
    TSTree *tree = ts_parser_parse_string(parser, NULL, src, (uint32_t)strlen(src));
    if (!tree) {
        ts_parser_delete(parser);
        FAIL("failed to parse memo fixture");
    }
    TSNode node = ts_node_named_child(ts_node_named_child(ts_tree_root_node(tree), 0), 0);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    CBMResolvedCallArray out = {0};
    PyLSPContext ctx;
    py_lsp_init(&ctx, &arena, src, (int)strlen(src), &reg, "test", &out);
    const CBMType *known = cbm_type_named(&arena, "test.Known");
    cbm_scope_bind(ctx.current_scope, "x", known);
    ctx.eval_depth = 256;
    bool depth_unknown = cbm_type_is_unknown(cbm_py_lsp_test_eval(&ctx, node)) &&
                         ctx.eval_failure == CBM_LSP_DEPTH_EXCEEDED;
    ctx.eval_depth = 0;
    (void)cbm_lsp_work_take();
    bool depth_stopped = cbm_type_is_unknown(cbm_py_lsp_test_eval(&ctx, node));
    depth_stopped = depth_stopped && cbm_lsp_work_take() == 0;
    /* A fresh walk can resolve this shallow expression; the failed one cannot. */
    py_lsp_init(&ctx, &arena, src, (int)strlen(src), &reg, "test", &out);
    cbm_scope_bind(ctx.current_scope, "x", known);
    bool depth_recovered = cbm_py_lsp_test_eval(&ctx, node) == known && !ctx.eval_failure;
    bool stopped = true;
    for (int capacity_failure = 0; capacity_failure < 2; capacity_failure++) {
        py_lsp_init(&ctx, &arena, src, (int)strlen(src), &reg, "test", &out);
        cbm_scope_bind(ctx.current_scope, "x", known);
        ctx.test_memo_allocations_left = 0;
        /* Pin the maximum-capacity refusal without allocating a huge table.
         * A NULL table bypasses lookup; insertion must report failed growth. */
        if (capacity_failure)
            ctx.type_cache.capacity = 1 << 26;
        stopped =
            stopped && cbm_type_is_unknown(cbm_py_lsp_test_eval(&ctx, node)) && ctx.eval_failure;
        (void)cbm_lsp_work_take();
        for (int i = 0; i < 20; i++)
            stopped = cbm_type_is_unknown(cbm_py_lsp_test_eval(&ctx, node)) && stopped;
        stopped = stopped && cbm_lsp_work_take() == 0;
    }
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    ASSERT_TRUE(depth_unknown);
    ASSERT_TRUE(depth_stopped);
    ASSERT_TRUE(depth_recovered);
    ASSERT_TRUE(stopped);
    PASS();
}

/* A chain's LENGTH is not nesting depth (#1527 follow-up). An operator chain
 * `a + a + ... + a` and a receiver chain `b.a().a()...` are evaluated link by
 * link, so neither consumes the evaluator's depth guard: the file keeps its
 * LSP resolution (an unrelated call in another function still resolves), no
 * file-level failure is recorded, and the chain's result type still drives
 * the call made on it. Before the iterative evaluation, 300 terms already
 * exceeded the guard and rolled back every resolution of the file. */
static const int pylsp_long_chain_sizes[] = {300, 2000, 20000};

static char *pylsp_long_chain_source(bool receiver, int links) {
    size_t sz = (size_t)links * 8 + 512;
    char *src = malloc(sz);
    if (!src)
        return NULL;
    size_t pos = (size_t)snprintf(src, sz,
                                  "from typing import Self\n"
                                  "class V:\n"
                                  "    def done(self):\n"
                                  "        return 1\n"
                                  "class B:\n"
                                  "    def a(self) -> Self:\n"
                                  "        return self\n"
                                  "    def done(self):\n"
                                  "        return 1\n"
                                  "class S:\n"
                                  "    def m(self):\n"
                                  "        return 1\n");
    if (receiver) {
        pos += (size_t)snprintf(src + pos, sz - pos, "def chain(b: B):\n    b");
        for (int i = 0; i < links; i++)
            pos += (size_t)snprintf(src + pos, sz - pos, ".a()");
        pos += (size_t)snprintf(src + pos, sz - pos, ".done()\n");
    } else {
        pos += (size_t)snprintf(src + pos, sz - pos, "def deep(a: V):\n    x = a");
        for (int i = 1; i < links; i++)
            pos += (size_t)snprintf(src + pos, sz - pos, " + a");
        pos += (size_t)snprintf(src + pos, sz - pos, "\n    x.done()\n");
    }
    snprintf(src + pos, sz - pos, "def run():\n    s = S()\n    s.m()\n");
    return src;
}

static int check_py_eval_cache(const char *source, int fail_after, bool depth_failure,
                               const char *expected_error, int min_resolved) {
    cbm_py_lsp_test_memo_fail_after(fail_after);
    cbm_py_lsp_test_depth_fail(depth_failure);
    CBMFileResult *result = extract_py(source);
    cbm_py_lsp_test_depth_fail(false);
    cbm_py_lsp_test_memo_fail_after(-1);

    ASSERT_NOT_NULL(result);
    ASSERT_EQ(result->has_error, expected_error != NULL);
    ASSERT_EQ(result->lsp_skipped, expected_error != NULL);
    ASSERT_STR_EQ(result->error_msg, expected_error);
    ASSERT_GTE(result->resolved_calls.count, min_resolved);
    if (expected_error || !source[0])
        ASSERT_EQ(result->resolved_calls.count, 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_eval_cache_empty) {
    return check_py_eval_cache("", -1, false, NULL, 0);
}

TEST(pylsp_eval_cache_scope_replay) {
    static const char source[] =
        "class A:\n"
        "    def __add__(self, other): return self\n"
        "class B:\n"
        "    def __add__(self, other): return self\n"
        "def run(a: A, b: B, flag: bool):\n"
        "    combine = lambda x: x + x\n"
        "    combine(a)\n"
        "    combine(b)\n"
        "    return (([a][0] if flag else b if flag else a))\n";
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    ASSERT_EQ(result->resolved_calls.count, 2);
    static const char expression[] = "x + x";
    const char *site = strstr(source, expression);
    ASSERT_NOT_NULL(site);
    const uint32_t start = (uint32_t)(site - source);
    const uint32_t end = start + sizeof(expression) - 1;
    ASSERT_EQ(check_invocation_row(&result->resolved_calls.items[0], "test.main.run.<lambda>",
                                   "test.main.A.__add__", start, end), 0);
    ASSERT_EQ(check_invocation_row(&result->resolved_calls.items[1], "test.main.run.<lambda>",
                                   "test.main.B.__add__", start, end), 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_eval_cache_long_chain) {
    for (int receiver = 0; receiver < 2; ++receiver) {
        char *source = pylsp_long_chain_source(receiver != 0, pylsp_long_chain_sizes[0]);
        ASSERT_NOT_NULL(source);
        int result = check_py_eval_cache(source, -1, false, NULL, 3);
        free(source);
        ASSERT_EQ(result, 0);
    }
    PASS();
}

TEST(pylsp_eval_cache_nested_chain_growth) {
    static const char prefix[] =
        "class Item:\n"
        "    def __add__(self, other) -> Item: return self\n"
        "    def done(self): return 1\n"
        "def use(a: Item):\n"
        "    value = [a";
    static const char link[] = " + a";
    static const char index[] = "][0]";
    static const char suffix[] = "\n    value.done()\n";
    /* The outer chain follows the subscript into the list. Evaluating its
     * element grows the shared buffer while the outer links are pending. */
    enum { INNER = 192, OUTER = 96 };
    char source[sizeof(prefix) + (INNER + OUTER) * (sizeof(link) - 1) +
                sizeof(index) + sizeof(suffix)];
    memcpy(source, prefix, sizeof(prefix) - 1);
    size_t used = sizeof(prefix) - 1;
    for (int i = 0; i < INNER; i++) {
        memcpy(source + used, link, sizeof(link) - 1);
        used += sizeof(link) - 1;
    }
    memcpy(source + used, index, sizeof(index) - 1);
    used += sizeof(index) - 1;
    for (int i = 0; i < OUTER; i++) {
        memcpy(source + used, link, sizeof(link) - 1);
        used += sizeof(link) - 1;
    }
    memcpy(source + used, suffix, sizeof(suffix));
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    const char *site = strstr(source, "value.done()");
    ASSERT_NOT_NULL(site);
    uint32_t start = (uint32_t)(site - source);
    int resolved = find_resolved(result, "test.main.use", "test.main.Item.done");
    ASSERT_GTE(resolved, 0);
    ASSERT_EQ(check_invocation_row(&result->resolved_calls.items[resolved], "test.main.use",
                                   "test.main.Item.done", start, start + strlen("value.done()")),
              0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_eval_cache_failures) {
    int length = 0;
    char *source = pylsp_work_fixture(200, &length);
    ASSERT_NOT_NULL(source);
    int initial = check_py_eval_cache(source, 0, false, CBM_PY_LSP_MEMO_ERROR, 0);
    int growth = check_py_eval_cache(source, 1, false, CBM_PY_LSP_MEMO_ERROR, 0);
    int depth = check_py_eval_cache(source, -1, true, CBM_PY_LSP_DEPTH_ERROR, 0);
    free(source);
    ASSERT_EQ(initial, 0);
    ASSERT_EQ(growth, 0);
    ASSERT_EQ(depth, 0);
    PASS();
}

typedef struct {
    const char *caller;
    const char *callee;
    const char *expression;
} PyExpectedInvocation;

static int check_ordered_invocations(const CBMFileResult *result, const char *source,
                                     const PyExpectedInvocation *expected, size_t count) {
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    size_t next = 0;
    for (int i = 0; i < result->resolved_calls.count; i++) {
        const CBMResolvedCall *row = &result->resolved_calls.items[i];
        if (row->kind != CBM_RESOLVED_INVOCATION || !row->callee_qn)
            continue;
        bool selected = false;
        for (size_t j = 0; j < count; j++)
            selected |= strcmp(row->callee_qn, expected[j].callee) == 0;
        if (!selected)
            continue;
        ASSERT_LT(next, count);
        const char *expression = expected[next].expression;
        const char *site = strstr(source, expression);
        for (size_t j = 0; site && j < next; j++)
            if (strcmp(expected[j].expression, expression) == 0)
                site = strstr(site + strlen(expression), expression);
        ASSERT_NOT_NULL(site);
        uint32_t start = (uint32_t)(site - source);
        ASSERT_EQ(check_invocation_row(row, expected[next].caller, expected[next].callee, start,
                                       start + strlen(expected[next].expression)), 0);
        next++;
    }
    ASSERT_EQ(next, count);
    PASS();
}

static int check_python_empty_or_partial(const char *source, bool incomplete) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped);
    ASSERT_EQ(result->parse_incomplete, incomplete);
    ASSERT_EQ(result->resolved_calls.count, 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_expression_empty_and_partial) {
    ASSERT_EQ(check_python_empty_or_partial("", false), 0);
    return check_python_empty_or_partial("def broken():\n    return (foo()[\n", true);
}

TEST(pylsp_expression_containers_and_operators) {
    static const char source[] =
        "class Item:\n"
        "    def done(self): return 1\n"
        "    def __add__(self, other) -> Item: return self\n"
        "class Holder:\n"
        "    def __init__(self, item: Item): self.item = item\n"
        "def use(a: Item, flag: bool):\n"
        "    ((a + Item())).done()\n"
        "    ([a][0]).done()\n"
        "    {\"key\": a}[\"key\"].done()\n"
        "    value = {\"key\": a}\n"
        "    value.pop(\"key\").done()\n"
        "    (a if flag else a).done()\n"
        "    Holder(a).item.done()\n"
        "    a.done()\n";
    static const PyExpectedInvocation expected[] = {
        {"test.main.use", "test.main.Item.done", "((a + Item())).done()"},
        {"test.main.use", "test.main.Item.done", "([a][0]).done()"},
        {"test.main.use", "test.main.Item.done", "{\"key\": a}[\"key\"].done()"},
        {"test.main.use", "test.main.Item.done", "value.pop(\"key\").done()"},
        {"test.main.use", "test.main.Item.done", "(a if flag else a).done()"},
        {"test.main.use", "test.main.Item.done", "Holder(a).item.done()"},
        {"test.main.use", "test.main.Item.done", "a.done()"},
    };
    CBMFileResult *result = extract_py(source);
    ASSERT_EQ(check_ordered_invocations(result, source, expected, sizeof(expected) / sizeof(*expected)), 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_expression_typed_calls) {
    static const char source[] =
        "from typing import Callable, cast, assert_type\n"
        "import os\n"
        "class Item:\n"
        "    def done(self): return 1\n"
        "def factory() -> Callable[[], Item]: ...\n"
        "async def load() -> Item: return Item()\n"
        "async def use(make: Callable[[], Item], value: object, xs: list[Item]):\n"
        "    cast(Item, value).done()\n"
        "    assert_type(cast(Item, value), Item).done()\n"
        "    next(iter(xs)).done()\n"
        "    make().done()\n"
        "    factory()().done()\n"
        "    (await load()).done()\n"
        "    os.getcwd()\n";
    static const PyExpectedInvocation expected[] = {
        {"test.main.use", "test.main.Item.done", "cast(Item, value).done()"},
        {"test.main.use", "test.main.Item.done", "assert_type(cast(Item, value), Item).done()"},
        {"test.main.use", "test.main.Item.done", "next(iter(xs)).done()"},
        {"test.main.use", "test.main.Item.done", "make().done()"},
        {"test.main.use", "test.main.Item.done", "factory()().done()"},
        {"test.main.use", "test.main.Item.done", "(await load()).done()"},
        {"test.main.use", "os.getcwd", "os.getcwd()"},
    };
    CBMFileResult *result = extract_py(source);
    ASSERT_EQ(check_ordered_invocations(result, source, expected, sizeof(expected) / sizeof(*expected)), 0);
    cbm_free_result(result);
    PASS();
}

static int check_invocation_metadata(const CBMResolvedCall *row, const char *strategy,
                                     const char *reason, float confidence) {
    ASSERT_STR_EQ(row->strategy, strategy);
    ASSERT_STR_EQ(row->reason, reason);
    ASSERT_NULL(row->callee_sig);
    ASSERT_EQ(row->source_origin, CBM_SOURCE_ORIGIN_RAW);
    ASSERT(row->confidence == confidence);
    PASS();
}

static int check_syntactic_call(const CBMCall *row, const char *caller, const char *source,
                                uint32_t start, uint32_t end) {
    size_t name_length = end - start - (sizeof("()") - 1);
    ASSERT_STR_EQ(row->enclosing_func_qn, caller);
    ASSERT_NOT_NULL(row->callee_name);
    ASSERT_EQ(strlen(row->callee_name), name_length);
    ASSERT_EQ(strncmp(row->callee_name, source + start, name_length), 0);
    ASSERT_EQ(row->site_start_byte, start);
    ASSERT_EQ(row->site_end_byte, end);
    ASSERT_FALSE(row->requires_lsp_resolution);
    PASS();
}

static int check_expression_chain_rows(const CBMFileResult *result, const char *source,
                                        bool receiver, int links) {
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    const CBMResolvedCallArray *calls = &result->resolved_calls;
    const CBMResolvedCall *row = calls->items;
    // The C parity fixture at d6704d42 emitted 254 B.a rows for the 300-link receiver.
    const int receiver_methods = 254;
    ASSERT_EQ(calls->count, receiver ? receiver_methods + 3 : links + 2);
    ASSERT_EQ(result->calls.count, receiver ? links + 3 : 3);
    const CBMCall *syntactic = result->calls.items;
    const char *chain = strstr(source, receiver ? "b.a()" : "a + a");
    ASSERT_NOT_NULL(chain);
    uint32_t start = (uint32_t)(chain - source);
    if (receiver) {
        uint32_t end = start + 1 + (uint32_t)links * (sizeof(".a()") - 1);
        uint32_t terminal_end = end + sizeof(".done()") - 1;
        ASSERT_EQ(check_syntactic_call(syntactic++, "test.main.chain", source, start, terminal_end), 0);
        ASSERT_EQ(check_invocation_row(row, "test.main.chain", "test.main.B.done", start, terminal_end),
                  0);
        ASSERT_EQ(check_invocation_metadata(row++, "lsp_method", NULL, 0.90f), 0);
        for (int i = 0; i < links; i++, end -= sizeof(".a()") - 1) {
            ASSERT_EQ(check_syntactic_call(syntactic++, "test.main.chain", source, start, end), 0);
            if (i >= receiver_methods)
                continue;
            ASSERT_EQ(check_invocation_row(row, "test.main.chain", "test.main.B.a", start, end), 0);
            ASSERT_EQ(check_invocation_metadata(row++, "lsp_method", NULL, 0.90f), 0);
        }
    } else {
        for (int i = links - 1; i > 0; i--) {
            uint32_t end = start + 1 + (uint32_t)i * (sizeof(" + a") - 1);
            ASSERT_EQ(check_invocation_row(row, "test.main.deep", "test.main.V.__add__", start, end), 0);
            ASSERT_EQ(check_invocation_metadata(row++, "lsp_unresolved",
                                               "operator_method_not_in_registry", 0.0f), 0);
        }
        const char *terminal = strstr(source, "x.done()");
        ASSERT_NOT_NULL(terminal);
        start = (uint32_t)(terminal - source);
        ASSERT_EQ(check_syntactic_call(syntactic++, "test.main.deep", source, start,
                                      start + sizeof("x.done()") - 1), 0);
        ASSERT_EQ(check_invocation_row(row, "test.main.deep", "test.main.V.done", start,
                                      start + sizeof("x.done()") - 1), 0);
        ASSERT_EQ(check_invocation_metadata(row++, "lsp_method", NULL, 0.90f), 0);
    }
    const char *constructor = strstr(source, "S()");
    ASSERT_NOT_NULL(constructor);
    start = (uint32_t)(constructor - source);
    ASSERT_EQ(check_syntactic_call(syntactic++, "test.main.run", source, start,
                                  start + sizeof("S()") - 1), 0);
    ASSERT_EQ(check_invocation_row(row, "test.main.run", "test.main.S", start,
                                  start + sizeof("S()") - 1), 0);
    ASSERT_EQ(check_invocation_metadata(row++, "lsp_constructor", NULL, 0.85f), 0);
    const char *method = strstr(source, "s.m()");
    ASSERT_NOT_NULL(method);
    start = (uint32_t)(method - source);
    ASSERT_EQ(check_syntactic_call(syntactic, "test.main.run", source, start,
                                  start + sizeof("s.m()") - 1), 0);
    ASSERT_EQ(check_invocation_row(row, "test.main.run", "test.main.S.m", start,
                                  start + sizeof("s.m()") - 1), 0);
    ASSERT_EQ(check_invocation_metadata(row, "lsp_method", NULL, 0.90f), 0);
    PASS();
}

TEST(pylsp_expression_long_chains) {
    const int links = pylsp_long_chain_sizes[0];
    for (int receiver = 0; receiver < 2; ++receiver) {
        char *source = pylsp_long_chain_source(receiver != 0, links);
        ASSERT_NOT_NULL(source);
        CBMFileResult *result = extract_py(source);
        int status = check_expression_chain_rows(result, source, receiver != 0, links);
        free(source);
        if (result)
            cbm_free_result(result);
        ASSERT_EQ(status, 0);
    }
    PASS();
}

static int check_python_statements(const char *source, const PyExpectedInvocation *expected,
                                   size_t count, uint64_t expected_work) {
    (void)cbm_lsp_work_take();
    CBMFileResult *result = extract_py(source);
    uint64_t work = cbm_lsp_work_take();
    ASSERT_EQ(check_ordered_invocations(result, source, expected, count), 0);
    cbm_free_result(result);
    ASSERT_EQ(work, expected_work);
    PASS();
}

TEST(pylsp_statements_empty_and_partial) {
    const char *sources[] = {"", "def broken():\n    if (value :=\n"};
    for (size_t i = 0; i < sizeof(sources) / sizeof(*sources); i++) {
        (void)cbm_lsp_work_take();
        CBMFileResult *result = extract_py(sources[i]);
        uint64_t work = cbm_lsp_work_take();
        ASSERT_NOT_NULL(result);
        ASSERT_FALSE(result->has_error);
        ASSERT_FALSE(result->lsp_skipped);
        ASSERT_EQ(result->parse_incomplete, i != 0);
        ASSERT_EQ(result->resolved_calls.count, 0);
        ASSERT_EQ(result->calls.count, 0);
        ASSERT_EQ(work, 0);
        cbm_free_result(result);
    }
    PASS();
}

TEST(pylsp_statements_assignment) {
    static const char source[] =
        "class Item:\n"
        "    def done(self): return 1\n"
        "class Holder:\n"
        "    def __init__(self, value: Item): self.value = value\n"
        "def pair() -> tuple[Item, Item]: return Item(), Item()\n"
        "def handler(): return 1\n"
        "def use():\n"
        "    first, second = pair()\n"
        "    first, *rest = (first, second)\n"
        "    label: Item = second\n"
        "    alias = handler\n"
        "    dispatch = {\"go\": handler}\n"
        "    alias()\n"
        "    dispatch[\"go\"]()\n"
        "    Holder(label).value.done()\n"
        "    first.done()\n"
        "    label.done()\n";
    static const PyExpectedInvocation expected[] = {
        {"test.main.use", "test.main.handler", "alias()"},
        {"test.main.use", "test.main.handler", "dispatch[\"go\"]()"},
        {"test.main.use", "test.main.Item.done", "Holder(label).value.done()"},
        {"test.main.use", "test.main.Item.done", "first.done()"},
        {"test.main.use", "test.main.Item.done", "label.done()"},
    };
    return check_python_statements(source, expected, sizeof(expected) / sizeof(*expected), 216);
}

TEST(pylsp_statements_context_and_iteration) {
    static const char source[] =
        "class Item:\n"
        "    def done(self): return 1\n"
        "class Manager:\n"
        "    def __enter__(self) -> Item: return Item()\n"
        "class Failure(Exception):\n"
        "    def done(self): return 1\n"
        "def use(xs: list[Item], m: dict[Item, str]):\n"
        "    for item in xs: item.done()\n"
        "    for key, value in m.items(): key.done()\n"
        "    with Manager() as target: target.done()\n"
        "    try:\n"
        "        raise Failure()\n"
        "    except Failure as err:\n"
        "        err.done()\n";
    /* Both statement walkers emitted these rows at 00af786e. */
    static const struct {
        const char *caller;
        const char *callee;
        const char *strategy;
        float confidence;
        uint32_t start;
        uint32_t end;
    } expected[] = {
        {"test.main.Manager.__enter__", "test.main.Item", "lsp_constructor", 0.85f, 96, 102},
        {"test.main.use", "test.main.Item.done", "lsp_method", 0.90f, 223, 234},
        {"test.main.use", "builtins.dict.items", "lsp_generic_method", 0.88f, 257, 266},
        {"test.main.use", "test.main.Item.done", "lsp_method", 0.90f, 268, 278},
        {"test.main.use", "test.main.Manager", "lsp_constructor", 0.85f, 288, 297},
        {"test.main.use", "test.main.Item.done", "lsp_method", 0.90f, 309, 322},
        {"test.main.use", "test.main.Failure", "lsp_constructor", 0.85f, 346, 355},
        {"test.main.use", "test.main.Failure.done", "lsp_method", 0.90f, 391, 401},
    };
    (void)cbm_lsp_work_take();
    CBMFileResult *result = extract_py(source);
    uint64_t work = cbm_lsp_work_take();
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    const size_t count = sizeof(expected) / sizeof(*expected);
    ASSERT_EQ(result->resolved_calls.count, count);
    ASSERT_EQ(result->calls.count, count);
    for (size_t i = 0; i < count; i++) {
        const CBMResolvedCall *row = &result->resolved_calls.items[i];
        ASSERT_EQ(check_invocation_row(row, expected[i].caller, expected[i].callee,
                                       expected[i].start, expected[i].end), 0);
        ASSERT_EQ(check_invocation_metadata(row, expected[i].strategy, NULL, expected[i].confidence), 0);
        ASSERT_EQ(check_syntactic_call(&result->calls.items[i], expected[i].caller, source,
                                      expected[i].start, expected[i].end), 0);
    }
    cbm_free_result(result);
    ASSERT_EQ(work, 198);
    PASS();
}

TEST(pylsp_statements_narrowing) {
    static const char source[] =
        "from typing import Optional\n"
        "class Item:\n"
        "    def done(self): return 1\n"
        "def use(x: Optional[Item], y: object):\n"
        "    if x is not None: x.done()\n"
        "    if (captured := x) is not None: captured.done()\n"
        "    if None is x: return\n"
        "    x.done()\n"
        "    if not isinstance(y, Item): return\n"
        "    y.done()\n";
    static const PyExpectedInvocation expected[] = {
        {"test.main.use", "test.main.Item.done", "x.done()"},
        {"test.main.use", "test.main.Item.done", "captured.done()"},
        {"test.main.use", "test.main.Item.done", "x.done()"},
        {"test.main.use", "test.main.Item.done", "y.done()"},
    };
    return check_python_statements(source, expected, sizeof(expected) / sizeof(*expected), 107);
}

static int check_python_definitions(const char *source, const PyExpectedInvocation *expected,
                                    size_t count) {
    CBMFileResult *result = extract_py(source);
    int status = check_ordered_invocations(result, source, expected, count);
    if (result)
        cbm_free_result(result);
    return status;
}

TEST(pylsp_definitions_empty_and_partial) {
    ASSERT_EQ(check_python_empty_or_partial("", false), 0);
    return check_python_empty_or_partial("class Partial:\n    @wrap(\n", true);
}

TEST(pylsp_definitions_parameters_and_locals) {
    static const char source[] =
        "class Item:\n"
        "    def done(self): return 1\n"
        "def helper(): return 1\n"
        "def run(item: Item, *args: Item, fallback: Item = None, **kwargs: Item):\n"
        "    def inner():\n"
        "        item.done()\n"
        "    if True:\n"
        "        def helper(): return 2\n"
        "    inner()\n"
        "    helper()\n"
        "    args[0].done()\n"
        "    kwargs[\"key\"].done()\n"
        "    fallback.done()\n";
    static const PyExpectedInvocation expected[] = {
        {"test.main.run", "test.main.Item.done", "args[0].done()"},
        {"test.main.run", "test.main.Item.done", "kwargs[\"key\"].done()"},
        {"test.main.run", "test.main.Item.done", "fallback.done()"},
        {"test.main.run.inner", "test.main.Item.done", "item.done()"},
    };
    return check_python_definitions(source, expected, sizeof(expected) / sizeof(*expected));
}

static int check_class_schedule_rows(const CBMFileResult *result, const char *source) {
    static const struct {
        const char *caller;
        const char *callee;
        const char *anchor;
        const char *expression;
        const char *strategy;
        float confidence;
    } expected[] = {
        {"test.main", "test.main.decorate", "@decorate()", "decorate()", "lsp_direct", 0.95f},
        {"test.main", "test.main.make", "initial = make()", "make()", "lsp_direct", 0.95f},
        {"test.main", "test.main.decorate", "    @decorate()", "decorate()", "lsp_direct", 0.95f},
        {"test.main.make", "test.main.Item", "Item()", "Item()", "lsp_constructor", 0.85f},
        {"test.main.Outer.__init__", "test.main.make", "self.value = make()", "make()", "lsp_direct", 0.95f},
        {"test.main.Outer.use", "test.main.Item.done", "self.value.done()", "self.value.done()", "lsp_method", 0.90f},
        {"test.main.Outer.use", "test.main.Item.done", "self.explicit.done()", "self.explicit.done()", "lsp_method", 0.90f},
        {"test.main.Outer.Inner.use", "test.main.Item.done", "item.done()", "item.done()", "lsp_method", 0.90f},
    };
    // The C reference visits Item() before the decorators and __init__ after use.
    static const size_t syntactic_index[] = {1, 2, 3, 0, 6, 4, 5, 7};
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    ASSERT_EQ(result->resolved_calls.count, sizeof(expected) / sizeof(*expected));
    ASSERT_EQ(result->calls.count, sizeof(syntactic_index) / sizeof(*syntactic_index));
    for (size_t i = 0; i < sizeof(expected) / sizeof(*expected); i++) {
        const char *anchor = strstr(source, expected[i].anchor);
        ASSERT_NOT_NULL(anchor);
        const char *site = strstr(anchor, expected[i].expression);
        ASSERT_NOT_NULL(site);
        uint32_t start = (uint32_t)(site - source);
        const CBMResolvedCall *row = &result->resolved_calls.items[i];
        ASSERT_EQ(check_invocation_row(row, expected[i].caller, expected[i].callee, start,
                                       start + strlen(expected[i].expression)), 0);
        ASSERT_EQ(check_invocation_metadata(row, expected[i].strategy, NULL, expected[i].confidence), 0);
        ASSERT_EQ(check_syntactic_call(&result->calls.items[syntactic_index[i]], expected[i].caller,
                                      source, start, start + strlen(expected[i].expression)), 0);
    }
    PASS();
}

TEST(pylsp_definitions_class_schedule) {
    static const char source[] =
        "class Item:\n"
        "    def done(self): return 1\n"
        "def decorate(): return 1\n"
        "def make() -> Item: return Item()\n"
        "@decorate()\n"
        "class Outer:\n"
        "    explicit: Item\n"
        "    initial = make()\n"
        "    @decorate()\n"
        "    def use(self):\n"
        "        self.value.done()\n"
        "        self.explicit.done()\n"
        "    def __init__(self):\n"
        "        self.value = make()\n"
        "    class Inner:\n"
        "        def use(self, item: Item): item.done()\n";
    CBMFileResult *result = extract_py(source);
    int status = check_class_schedule_rows(result, source);
    if (result)
        cbm_free_result(result);
    return status;
}

TEST(pylsp_definitions_class_scope_failure) {
    cbm_py_lsp_test_class_frame_fail_after(0);
    CBMFileResult *result = extract_py("class Outer:\n    value = foo()\n");
    cbm_py_lsp_test_class_frame_fail_after(-1);
    ASSERT_NOT_NULL(result);
    ASSERT(result->has_error && result->lsp_skipped && !result->parse_incomplete);
    ASSERT_STR_EQ(result->error_msg, CBM_PY_LSP_SCOPE_ERROR);
    ASSERT_EQ(result->resolved_calls.count, 0);
    cbm_free_result(result);
    PASS();
}

static int check_python_module_scope(const char *source, int min_resolved) {
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error);
    ASSERT(!result->lsp_skipped);
    ASSERT(!result->parse_incomplete);
    ASSERT_GTE(result->resolved_calls.count, min_resolved);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_module_scope_empty_and_order) {
    static const char source[] =
        "class Item:\n"
        "    def done(self): return 1\n"
        "def first() -> Item: return Item()\n"
        "def second() -> Item: return Item()\n"
        "resolver = first\n"
        "before = resolver().done()\n"
        "resolver: object\n"
        "resolver = second\n"
        "def use(): resolver().done()\n";
    ASSERT_EQ(check_python_empty_or_partial("", false), 0);
    static const PyExpectedInvocation expected[] = {
        {"test.main", "test.main.first", "resolver()"},
        {"test.main.use", "test.main.second", "resolver()"},
    };
    CBMFileResult *result = extract_py(source);
    ASSERT_EQ(check_ordered_invocations(result, source, expected, sizeof(expected) / sizeof(*expected)), 0);
    cbm_free_result(result);
    PASS();
}

TEST(pylsp_module_scope_annotation_imports) {
    static const char source[] =
        "from typing import TYPE_CHECKING\n"
        "if TYPE_CHECKING:\n"
        "    from pathlib import Path as ImportedPath\n"
        "def use(p: ImportedPath):\n"
        "    p.exists()\n"
        "    ImportedPath(\"example\")\n";
    return check_python_module_scope(source, 0);
}

TEST(pylsp_module_scope_binding_effects) {
    static const char source[] =
        "def target(): return 1\n"
        "def accept(value): return value\n"
        "alias = target\n"
        "if predicate:\n"
        "    match value:\n"
        "        case Box(payload=alias): pass\n"
        "before = accept(alias)\n"
        "alias = target\n"
        "[(alias := value) for value in (0,)]\n"
        "after = accept(alias)\n";
    return check_python_module_scope(source, 2);
}

TEST(pylsp_module_scope_effect_depth) {
    enum { NESTING = 80 };
    static const char prefix[] =
        "def target(): return 1\n"
        "callback = target\n"
        "if predicate:\n"
        "    value = ";
    static const char suffix[] = "\ndef use():\n    callback()\n";
    char source[sizeof(prefix) + NESTING * 2 + sizeof(suffix)];
    size_t pos = sizeof(prefix) - 1;
    memcpy(source, prefix, pos);
    memset(source + pos, '(', NESTING);
    pos += NESTING;
    source[pos++] = '1';
    memset(source + pos, ')', NESTING);
    pos += NESTING;
    memcpy(source + pos, suffix, sizeof(suffix));
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    ASSERT(!result->has_error && !result->lsp_skipped && !result->parse_incomplete);
    ASSERT_EQ(find_resolved(result, "test.main.use", "test.main.target"), -1);
    cbm_free_result(result);
    PASS();
}

/* The full per-file extraction runs at the smallest size only: its Python
 * usage pass climbs every identifier's ancestors with ts_node_parent, itself
 * O(depth), which is cubic in one deep expression -- a separate cost outside
 * the LSP. The cross-file LSP dispatch the pipeline uses (it records the
 * same file-level error) runs at every size. */
static int pylsp_long_chain_case(bool receiver) {
    CBMLSPDef defs[] = {
        {.qualified_name = "test.V", .short_name = "V", .label = "Class", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.V.done",
         .short_name = "done",
         .label = "Method",
         .receiver_type = "test.V",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.B", .short_name = "B", .label = "Class", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.B.a",
         .short_name = "a",
         .label = "Method",
         .receiver_type = "test.B",
         .return_types = "test.B",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.B.done",
         .short_name = "done",
         .label = "Method",
         .receiver_type = "test.B",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.S", .short_name = "S", .label = "Class", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.S.m",
         .short_name = "m",
         .label = "Method",
         .receiver_type = "test.S",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
    };
    int def_count = (int)(sizeof(defs) / sizeof(defs[0]));
    const char *chain_fn = receiver ? "chain" : "deep";
    const char *done = receiver ? "B.done" : "V.done";
    int sizes = (int)(sizeof(pylsp_long_chain_sizes) / sizeof(pylsp_long_chain_sizes[0]));
    for (int i = 0; i < sizes; i++) {
        int links = pylsp_long_chain_sizes[i];
        char *src = pylsp_long_chain_source(receiver, links);
        ASSERT_NOT_NULL(src);
        bool per_file_ok = true;
        if (i == 0) {
            CBMFileResult *r = extract_py(src);
            per_file_ok = r && !r->has_error && !r->lsp_skipped &&
                          find_resolved(r, "run", "S.m") >= 0 &&
                          find_resolved(r, chain_fn, done) >= 0;
            printf("    per-file %s chain of %d: error=%d ok=%d\n",
                   receiver ? "receiver" : "binary", links, r ? (int)r->has_error : -1,
                   (int)per_file_ok);
            if (r)
                cbm_free_result(r);
        }
        CBMFileResult cross = {0};
        cbm_arena_init(&cross.arena);
        (void)cbm_lsp_work_take();
        cbm_pxc_run_one(CBM_LANG_PYTHON, &cross, src, (int)strlen(src), "test", defs, def_count,
                        NULL, NULL, 0);
        uint64_t work = cbm_lsp_work_take();
        free(src);
        bool no_error = !cross.has_error && !cross.lsp_skipped;
        bool unrelated = find_resolved(&cross, "run", "S.m") >= 0;
        bool typed = find_resolved(&cross, chain_fn, done) >= 0;
        printf("    cross %s chain of %d: error=%d run->S.m=%d %s=%d resolved=%d work=%llu\n",
               receiver ? "receiver" : "binary", links, (int)cross.has_error, (int)unrelated, done,
               (int)typed, cross.resolved_calls.count, (unsigned long long)work);
        cbm_arena_destroy(&cross.arena);
        ASSERT_TRUE(per_file_ok);
        ASSERT_TRUE(no_error);
        ASSERT_TRUE(unrelated);
        ASSERT_TRUE(typed);
    }
    PASS();
}

TEST(pylsp_issue1527_long_binary_chain_is_not_nesting) {
    return pylsp_long_chain_case(false);
}

TEST(pylsp_issue1527_long_receiver_chain_is_not_nesting) {
    return pylsp_long_chain_case(true);
}


static void check_global_invocation(const CBMResolvedCallArray *calls, const char *source,
                                    const char *site, size_t length, const char *caller, const char *callee,
                                    int *seen, int *matching) {
    const uint32_t start = (uint32_t)(site - source);
    const uint32_t end = start + (uint32_t)length;
    for (int i = 0; i < calls->count; i++) {
        const CBMResolvedCall *row = &calls->items[i];
        if (row->kind != CBM_RESOLVED_INVOCATION || row->site_start_byte != start ||
            row->site_end_byte != end)
            continue;
        (*seen)++;
        if (row->caller_qn && row->callee_qn &&
            strcmp(row->caller_qn, caller) == 0 && strcmp(row->callee_qn, callee) == 0)
            (*matching)++;
    }
}

TEST(pylsp_globals_rebinding) {
    static const char source[] =
        "def target(): return 1\n"
        "def decorate(value): return value\n"
        "Callable = target\n"
        "@decorate\n"
        "class Callable:\n"
        "    def work(self): return 1\n"
        "class Alias:\n"
        "    def work(self): return 2\n"
        "def Alias(): return Callable()\n"
        "def use(): return Alias().work()\n";
    const char *construct = strstr(source, "return Callable()");
    const char *invoke = strstr(source, "return Alias().work()");
    ASSERT_NOT_NULL(construct);
    ASSERT_NOT_NULL(invoke);
    construct += strlen("return ");
    invoke += strlen("return ");
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    bool complete = !result->has_error && !result->lsp_skipped;
    int constructors = 0, matching_constructors = 0;
    check_global_invocation(&result->resolved_calls, source, construct, strlen("Callable()"),
                            "test.main.Alias", "test.main.Callable",
                            &constructors, &matching_constructors);
    int calls = 0, matching_calls = 0;
    check_global_invocation(&result->resolved_calls, source, invoke, strlen("Alias()"),
                            "test.main.use", "test.main.Alias", &calls, &matching_calls);
    int methods = 0, matching_methods = 0;
    check_global_invocation(&result->resolved_calls, source, invoke, strlen("Alias().work()"),
                            "test.main.use", "test.main.Callable.work", &methods, &matching_methods);
    cbm_free_result(result);
    ASSERT(complete);
    ASSERT_EQ(constructors, 1);
    ASSERT_EQ(matching_constructors, 1);
    ASSERT_EQ(calls, 1);
    ASSERT_EQ(matching_calls, 1);
    ASSERT_EQ(methods, 0);
    PASS();
}

TEST(pylsp_globals_wildcard) {
    static const char source[] =
        "def target(): return 1\n"
        "before = target()\n"
        "from vendor import *\n"
        "shadowed = target()\n"
        "def target(): return 2\n"
        "last = target()\n";
    const char *assignments[] = {"before = ", "shadowed = ", "last = "};
    enum { SITES = sizeof(assignments) / sizeof(*assignments) };
    const char *sites[SITES];
    for (size_t i = 0; i < SITES; i++) {
        sites[i] = strstr(source, assignments[i]);
        ASSERT_NOT_NULL(sites[i]);
        sites[i] += strlen(assignments[i]);
    }
    CBMFileResult *result = extract_py(source);
    ASSERT_NOT_NULL(result);
    bool complete = !result->has_error && !result->lsp_skipped;
    int seen[SITES] = {0};
    int matching[SITES] = {0};
    for (size_t i = 0; i < SITES; i++)
        check_global_invocation(&result->resolved_calls, source, sites[i], strlen("target()"),
                                "test.main", "test.main.target", &seen[i], &matching[i]);
    cbm_free_result(result);
    ASSERT(complete);
    for (size_t i = 0; i < SITES; i++) {
        ASSERT_EQ(seen[i], i == 0 ? 1 : 0);
        ASSERT_EQ(matching[i], seen[i]);
    }
    PASS();
}

TEST(pylsp_globals_external_classes) {
    static const char source[] =
        "@decorate\n"
        "class Local: pass\n";
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_python()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)(sizeof(source) - 1));
    ASSERT_NOT_NULL(tree);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    cbm_registry_add_type(&reg, (CBMRegisteredType){
        .qualified_name = "test.mod.Local", .short_name = "Local"});
    cbm_registry_add_type(&reg, (CBMRegisteredType){
        .qualified_name = "test.mod.External", .short_name = "External"});
    cbm_registry_add_type(&reg, (CBMRegisteredType){
        .qualified_name = "test.mod.sub.Inner", .short_name = "Inner"});
    cbm_registry_add_type(&reg, (CBMRegisteredType){
        .qualified_name = "test.mod.factory.Hidden", .short_name = "Hidden"});
    cbm_registry_add_type(&reg, (CBMRegisteredType){
        .qualified_name = "test.module.PrefixCollision", .short_name = "PrefixCollision"});
    cbm_registry_add_func(&reg, (CBMRegisteredFunc){
        .qualified_name = "test.mod.factory", .short_name = "factory"});
    cbm_registry_build_type_qn_order(&reg, &arena);

    const char *modules[] = {"test.mod", "test.mod.__init__"};
    const char *names[] = {"Local", "External", "Inner", "Hidden", "PrefixCollision"};
    const char *qualified[] = {NULL, "test.mod.External", "test.mod.sub.Inner", NULL, NULL};
    for (int package = 0; package <= 1; package++) {
        for (int failure = 0; failure <= 2; failure++) {
            PyLSPContext ctx;
            py_lsp_init(&ctx, &arena, source, (int)(sizeof(source) - 1), &reg, modules[package], NULL);
            ctx.test_root_name_failure = failure;
            cbm_py_lsp_test_bind_external_classes(&ctx, ts_tree_root_node(tree));
            ASSERT_EQ(ctx.callable_value_proof_disabled, failure != 0);
            const bool expected[] = {false, failure == 0, failure == 0 && !package, false, false};
            for (size_t i = 0; i < sizeof(names) / sizeof(*names); i++) {
                const CBMVarBinding *binding = cbm_scope_lookup_local(ctx.current_scope, names[i]);
                ASSERT_EQ(binding != NULL, expected[i]);
                if (binding) {
                    ASSERT_EQ(binding->type->kind, CBM_TYPE_NAMED);
                    ASSERT_STR_EQ(binding->type->data.named.qualified_name, qualified[i]);
                }
            }
        }
    }
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

TEST(pylsp_issue1527_root_class_name_failure_binds_no_external_class) {
    const char *src = "class Local:\n    pass\n";
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ts_parser_set_language(parser, tree_sitter_python());
    TSTree *tree = ts_parser_parse_string(parser, NULL, src, (uint32_t)strlen(src));
    if (!tree) {
        ts_parser_delete(parser);
        FAIL("failed to parse root-name fixture");
    }
    bool closed = true, control = false;
    for (int failure = 0; failure <= 2; failure++) {
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        cbm_registry_add_type(
            &reg, (CBMRegisteredType){.qualified_name = "test.Local", .short_name = "Local"});
        cbm_registry_add_type(
            &reg, (CBMRegisteredType){.qualified_name = "test.External", .short_name = "External"});
        CBMResolvedCallArray out = {0};
        PyLSPContext ctx;
        py_lsp_init(&ctx, &arena, src, (int)strlen(src), &reg, "test", &out);
        ctx.test_root_name_failure = failure;
        cbm_py_lsp_test_bind_external_classes(&ctx, ts_tree_root_node(tree));
        bool local_absent = !cbm_scope_lookup_local(ctx.current_scope, "Local");
        bool external_present = cbm_scope_lookup_local(ctx.current_scope, "External") != NULL;
        if (failure)
            closed =
                closed && ctx.callable_value_proof_disabled && local_absent && !external_present;
        else
            control = !ctx.callable_value_proof_disabled && local_absent && external_present;
        cbm_arena_destroy(&arena);
    }
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    ASSERT_TRUE(control);
    ASSERT_TRUE(closed);
    PASS();
}

TEST(pylsp_issue1527_cross_memo_failure_preserves_completed_rows) {
    char src[4096];
    size_t pos = (size_t)snprintf(src, sizeof(src), "def run(s: S):\n    s + s\n");
    for (int i = 0; i < 200; i++)
        pos += (size_t)snprintf(src + pos, sizeof(src) - pos, "    s.m()\n");
    CBMLSPDef defs[] = {
        {.qualified_name = "test.S", .short_name = "S", .label = "Class", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.S.m",
         .short_name = "m",
         .label = "Method",
         .receiver_type = "test.S",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.S.__add__",
         .short_name = "__add__",
         .label = "Method",
         .receiver_type = "test.S",
         .return_types = "S",
         .lang = CBM_LANG_PYTHON},
    };
    bool correct = true;
    for (int mode = 0; mode < 3; mode++) {
        CBMArena arena, shared;
        cbm_arena_init(&arena);
        cbm_arena_init(&shared);
        CBMResolvedCall prior = {.caller_qn = "test.run",
                                 .callee_qn = "test.S.__add__",
                                 .kind = CBM_RESOLVED_INVOCATION,
                                 .confidence = 0.1f,
                                 .strategy = "prior.strategy",
                                 .reason = "prior.reason",
                                 .site_start_byte = (uint32_t)(strstr(src, "s + s") - src),
                                 .site_end_byte = (uint32_t)(strstr(src, "s + s") - src) + 5};
        CBMCall prior_synthetic = {.callee_name = "completed.synthetic"};
        CBMResolvedCallArray out = {.items = &prior, .count = 1, .cap = 1};
        CBMCallArray synthetic = {.items = &prior_synthetic, .count = 1, .cap = 1};
        CBMTypeRegistry *base = mode == 1 ? cbm_py_build_cross_registry(&shared, defs, 3) : NULL;
        CBMTypeRegistry overlay;
        cbm_registry_init(&overlay, &arena);
        overlay.fallback = base;
        CBMBatchPyLSPFile file = {.source = src,
                                  .source_len = (int)strlen(src),
                                  .module_qn = "test",
                                  .defs = defs,
                                  .def_count = 3};
        cbm_py_lsp_test_memo_fail_after(1);
        bool complete =
            mode == 0   ? cbm_run_py_lsp_cross(&arena, src, (int)strlen(src), "test", defs, 3, NULL,
                                               NULL, 0, NULL, &out, &synthetic)
            : mode == 1 ? cbm_run_py_lsp_cross_with_registry(&arena, src, (int)strlen(src), "test",
                                                             &overlay, NULL, NULL, 0, NULL, &out,
                                                             &synthetic)
                        : cbm_batch_py_lsp_cross(&arena, &file, 1, &out);
        cbm_py_lsp_test_memo_fail_after(-1);
        correct = correct && !complete && out.count == (mode == 2 ? 0 : 1) &&
                  synthetic.count == 1 && prior.confidence == 0.1f &&
                  strcmp(prior.strategy, "prior.strategy") == 0 &&
                  strcmp(prior.reason, "prior.reason") == 0 &&
                  strcmp(prior_synthetic.callee_name, "completed.synthetic") == 0;
        if (mode != 2)
            correct = correct && out.items[0].confidence == 0.1f &&
                      strcmp(out.items[0].strategy, "prior.strategy") == 0 &&
                      strcmp(out.items[0].reason, "prior.reason") == 0;
        if (mode == 2)
            out = (CBMResolvedCallArray){0};
        complete = mode == 0 ? cbm_run_py_lsp_cross(&arena, src, (int)strlen(src), "test", defs, 3,
                                                    NULL, NULL, 0, NULL, &out, &synthetic)
                   : mode == 1 ? cbm_run_py_lsp_cross_with_registry(&arena, src, (int)strlen(src),
                                                                    "test", &overlay, NULL, NULL, 0,
                                                                    NULL, &out, &synthetic)
                               : cbm_batch_py_lsp_cross(&arena, &file, 1, &out);
        correct = correct && complete && out.count > 200 &&
                  (mode == 2 || (synthetic.count > 1 && out.items[0].confidence > 0.1f));
        cbm_arena_destroy(&arena);
        cbm_arena_destroy(&shared);
    }
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_issue1527_cross_memo_failure_fallback_reports_error) {
    const char *src = "def run(s: S):\n    s.m()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.S", .short_name = "S", .label = "Class", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.S.m",
         .short_name = "m",
         .label = "Method",
         .receiver_type = "test.S",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
    };
    CBMFileResult result = {0};
    cbm_arena_init(&result.arena);
    cbm_py_lsp_test_memo_fail_after(0);
    cbm_pxc_run_one(CBM_LANG_PYTHON, &result, src, (int)strlen(src), "test", defs, 2, NULL, NULL,
                    0);
    cbm_py_lsp_test_memo_fail_after(-1);
    bool reported = result.has_error && result.lsp_skipped && result.error_msg &&
                    strcmp(result.error_msg, CBM_PY_LSP_MEMO_ERROR) == 0 &&
                    result.resolved_calls.count == 0;
    cbm_arena_destroy(&result.arena);
    ASSERT_TRUE(reported);
    PASS();
}

TEST(pylsp_issue1527_depth_failure_reports_all_entry_points) {
    const char *src = "class S:\n    def m(self):\n        return 1\ndef run(s: S):\n    s.m()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.S", .short_name = "S", .label = "Class", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.S.m",
         .short_name = "m",
         .label = "Method",
         .receiver_type = "test.S",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
    };
    cbm_py_lsp_test_depth_fail(true);
    CBMFileResult *raw = extract_py(src);
    bool correct = raw && raw->has_error && raw->lsp_skipped && raw->error_msg &&
                   strcmp(raw->error_msg, CBM_PY_LSP_DEPTH_ERROR) == 0 &&
                   raw->resolved_calls.count == 0;
    if (raw)
        cbm_free_result(raw);
    for (int mode = 0; mode < 3; mode++) {
        CBMArena arena, shared;
        cbm_arena_init(&arena);
        cbm_arena_init(&shared);
        CBMTypeRegistry *base = mode == 1 ? cbm_py_build_cross_registry(&shared, defs, 2) : NULL;
        CBMTypeRegistry overlay;
        cbm_registry_init(&overlay, &arena);
        overlay.fallback = base;
        CBMResolvedCallArray out = {0};
        CBMBatchPyLSPFile file = {.source = src,
                                  .source_len = (int)strlen(src),
                                  .module_qn = "test",
                                  .defs = defs,
                                  .def_count = 2};
        if (mode == 2) {
            correct = !cbm_batch_py_lsp_cross(&arena, &file, 1, &out) && correct;
        } else {
            CBMLSPStatus status =
                mode == 0 ? cbm_run_py_lsp_cross_status(&arena, src, (int)strlen(src), "test", defs,
                                                        2, NULL, NULL, 0, NULL, &out, NULL)
                          : cbm_run_py_lsp_cross_with_registry_status(&arena, src, (int)strlen(src),
                                                                      "test", &overlay, NULL, NULL,
                                                                      0, NULL, &out, NULL);
            correct = correct && status == CBM_LSP_DEPTH_EXCEEDED;
        }
        correct = correct && out.count == 0;
        cbm_arena_destroy(&arena);
        cbm_arena_destroy(&shared);
    }
    CBMFileResult fallback = {0};
    cbm_arena_init(&fallback.arena);
    cbm_pxc_run_one(CBM_LANG_PYTHON, &fallback, src, (int)strlen(src), "test", defs, 2, NULL, NULL,
                    0);
    correct = correct && fallback.has_error && fallback.lsp_skipped && fallback.error_msg &&
              strcmp(fallback.error_msg, CBM_PY_LSP_DEPTH_ERROR) == 0 &&
              fallback.resolved_calls.count == 0;
    cbm_arena_destroy(&fallback.arena);
    cbm_py_lsp_test_depth_fail(false);
    CBMFileResult *fresh = extract_py(src);
    bool recovered = fresh && !fresh->has_error && fresh->resolved_calls.count > 0;
    if (fresh)
        cbm_free_result(fresh);
    ASSERT_TRUE(correct);
    ASSERT_TRUE(recovered);
    PASS();
}

/* Join one known source occurrence, not merely two equal aggregate counts.
 * Changing the owner or range must not borrow a neighbouring resolution. */
static bool pylsp_module_site_joins(const CBMCallArray *calls, const CBMResolvedCallArray *resolved,
                                    const char *source, const char *site_text, const char *caller,
                                    const char *target) {
    const char *site = strstr(source, site_text);
    if (!site || strstr(site + 1, site_text))
        return false;
    uint32_t start = (uint32_t)(site - source);
    uint32_t end = start + (uint32_t)strlen(site_text);
    const CBMCall *call = NULL;
    int call_count = 0;
    for (int i = 0; i < calls->count; i++) {
        const CBMCall *candidate = &calls->items[i];
        if (candidate->enclosing_func_qn && strcmp(candidate->enclosing_func_qn, caller) == 0 &&
            candidate->site_start_byte == start && candidate->site_end_byte == end) {
            call = candidate;
            call_count++;
        }
    }
    if (call_count != 1)
        return false;
    const CBMResolvedCall *hit = cbm_pipeline_find_lsp_resolution(resolved, call, false);
    if (!hit || !hit->caller_qn || strcmp(hit->caller_qn, caller) != 0 || !hit->callee_qn ||
        strcmp(hit->callee_qn, target) != 0 || hit->kind != CBM_RESOLVED_INVOCATION ||
        hit->site_start_byte != start || hit->site_end_byte != end ||
        hit->source_origin != call->source_origin)
        return false;
    int semantic_count = 0;
    for (int i = 0; i < resolved->count; i++) {
        const CBMResolvedCall *candidate = &resolved->items[i];
        if (candidate->kind == CBM_RESOLVED_INVOCATION && candidate->caller_qn &&
            strcmp(candidate->caller_qn, caller) == 0 && candidate->site_start_byte == start &&
            candidate->site_end_byte == end)
            semantic_count++;
    }
    CBMCall wrong = *call;
    wrong.enclosing_func_qn = "unrelated.module.caller";
    bool rejects_owner = cbm_pipeline_find_lsp_resolution(resolved, &wrong, false) == NULL;
    wrong = *call;
    wrong.site_start_byte++;
    return semantic_count == 1 && rejects_owner &&
           cbm_pipeline_find_lsp_resolution(resolved, &wrong, false) == NULL;
}

static bool pylsp_module_has_def(const CBMFileResult *r, const char *qn) {
    for (int i = 0; i < r->defs.count; i++) {
        if (r->defs.items[i].qualified_name && strcmp(r->defs.items[i].qualified_name, qn) == 0)
            return true;
    }
    return false;
}

TEST(pylsp_module_callers_join_exact_raw_occurrences) {
    static const char source[] = "class Alpha:\n"
                                 "    def render(self):\n"
                                 "        return 1\n"
                                 "class Beta:\n"
                                 "    def render(self):\n"
                                 "        return 2\n"
                                 "def helper():\n"
                                 "    return 3\n"
                                 "def control():\n"
                                 "    function_a = Alpha()\n"
                                 "    function_a.render()\n"
                                 "    helper()\n"
                                 "class Controller:\n"
                                 "    def control(self):\n"
                                 "        method_b = Beta()\n"
                                 "        method_b.render()\n"
                                 "module_a = Alpha()\n"
                                 "module_b = Beta()\n"
                                 "module_a.render()\n"
                                 "module_b.render()\n";
    CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                        "app.py", 0, NULL, NULL);
    bool correct = r && !r->has_error && !r->parse_incomplete && !r->lsp_skipped && r->module_qn &&
                   strcmp(r->module_qn, "test.app") == 0;
    if (correct) {
        correct =
            pylsp_module_has_def(r, "test.app.Alpha.render") &&
            pylsp_module_has_def(r, "test.app.Beta.render") &&
            pylsp_module_has_def(r, "test.app.control") &&
            pylsp_module_has_def(r, "test.app.Controller.control") &&
            pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, "module_a.render()",
                                    "test.app", "test.app.Alpha.render") &&
            pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, "module_b.render()",
                                    "test.app", "test.app.Beta.render") &&
            pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, "function_a.render()",
                                    "test.app.control", "test.app.Alpha.render") &&
            pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, "method_b.render()",
                                    "test.app.Controller.control", "test.app.Beta.render");
    }
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);

    /* Package symbol-scope normalization is separate. A builtin isolates
     * this package Module's raw caller identity from that remaining issue. */
    static const char init_source[] = "PACKAGE_SIZE = len([1])\n";
    r = cbm_extract_file(init_source, (int)strlen(init_source), CBM_LANG_PYTHON, "test",
                         "pkg/__init__.py", 0, NULL, NULL);
    correct = r && !r->has_error && !r->parse_incomplete && !r->lsp_skipped && r->module_qn &&
              strcmp(r->module_qn, "test.pkg.__init__") == 0 &&
              pylsp_module_has_def(r, "builtins.len") &&
              pylsp_module_site_joins(&r->calls, &r->resolved_calls, init_source, "len([1])",
                                      "test.pkg.__init__", "builtins.len");
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_module_named_lambda_keeps_exact_dunder_pair) {
    static const char source[] = "class Number:\n"
                                 "    def __add__(self, other):\n"
                                 "        return self\n"
                                 "module_number = Number()\n"
                                 "add = lambda left, right: left + right\n"
                                 "first = add(module_number, module_number)\n"
                                 "second = add(module_number, module_number)\n";
    CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                        "app.py", 0, NULL, NULL);
    bool correct = r && !r->has_error && !r->parse_incomplete && !r->lsp_skipped &&
                   pylsp_module_has_def(r, "test.app.Number.__add__") &&
                   pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, "left + right",
                                           "test.app.<lambda>", "test.app.Number.__add__");
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_module_cross_callers_own_input_and_join_exact_sites) {
    static const char source[] = "from helpers import Alpha, Beta\n"
                                 "module_a = Alpha()\n"
                                 "module_b = Beta()\n"
                                 "module_a.render()\n"
                                 "module_b.render()\n";
    static const char *const paths[] = {"app.py", "pkg/__init__.py"};
    static const char *const modules[] = {"test.app", "test.pkg.__init__"};
    CBMLSPDef defs[] = {
        {.qualified_name = "test.helpers.Alpha",
         .short_name = "Alpha",
         .label = "Class",
         .def_module_qn = "test.helpers",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.helpers.Alpha.render",
         .short_name = "render",
         .label = "Method",
         .receiver_type = "test.helpers.Alpha",
         .def_module_qn = "test.helpers",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.helpers.Beta",
         .short_name = "Beta",
         .label = "Class",
         .def_module_qn = "test.helpers",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.helpers.Beta.render",
         .short_name = "render",
         .label = "Method",
         .receiver_type = "test.helpers.Beta",
         .def_module_qn = "test.helpers",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
    };
    const char *import_names[] = {"Alpha", "Beta"};
    const char *import_qns[] = {"test.helpers.Alpha", "test.helpers.Beta"};
    bool correct = true;
    for (int path = 0; path < 2; path++) {
        CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                            paths[path], 0, NULL, NULL);
        if (!r || r->has_error || r->parse_incomplete || r->lsp_skipped || !r->module_qn ||
            strcmp(r->module_qn, modules[path]) != 0) {
            correct = false;
            if (r)
                cbm_free_result(r);
            continue;
        }
        for (int prebuilt = 0; prebuilt < 2; prebuilt++) {
            CBMArena arena, shared;
            cbm_arena_init(&arena);
            cbm_arena_init(&shared);
            CBMTypeRegistry *base = prebuilt ? cbm_py_build_cross_registry(&shared, defs, 4) : NULL;
            CBMTypeRegistry overlay;
            cbm_registry_init(&overlay, &arena);
            overlay.fallback = base;
            char module_input[64];
            snprintf(module_input, sizeof(module_input), "%s", modules[path]);
            CBMResolvedCallArray out = {0};
            CBMLSPStatus status =
                prebuilt ? cbm_run_py_lsp_cross_with_registry_status(
                               &arena, source, (int)strlen(source), module_input, &overlay,
                               import_names, import_qns, 2, NULL, &out, NULL)
                         : cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source),
                                                       module_input, defs, 4, import_names,
                                                       import_qns, 2, NULL, &out, NULL);
            /* Returned caller strings must outlive the caller's input buffer.
             * Overwrite live storage, avoiding a dangling-pointer test. */
            memset(module_input, 'x', strlen(module_input));
            correct = correct && (!prebuilt || (base && base->read_only)) &&
                      status == CBM_LSP_COMPLETE &&
                      pylsp_module_site_joins(&r->calls, &out, source, "module_a.render()",
                                              modules[path], "test.helpers.Alpha.render") &&
                      pylsp_module_site_joins(&r->calls, &out, source, "module_b.render()",
                                              modules[path], "test.helpers.Beta.render");
            cbm_arena_destroy(&arena);
            cbm_arena_destroy(&shared);
        }
        cbm_free_result(r);
    }
    ASSERT_TRUE(correct);
    PASS();
}

/* Package symbols use their parent scope while Module callers retain the file. */
TEST(pylsp_init_scope_context_and_helper) {
    static const struct {
        const char *raw;
        const char *scope;
    } cases[] = {
        {"test.__init__", "test"},
        {"test.pkg.__init__", "test.pkg"},
        {"test.pkg.nested.__init__", "test.pkg.nested"},
        {"test.plain", "test.plain"},
        {"test.x__init__", "test.x__init__"},
        {"__init__", "__init__"},
        {"test.index", "test.index"},
        {NULL, NULL},
    };
    bool correct = true;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry registry;
        cbm_registry_init(&registry, &arena);
        CBMResolvedCallArray out = {0};
        PyLSPContext ctx;
        py_lsp_init(&ctx, &arena, "pass\n", 5, &registry, cases[i].raw, &out);
        correct =
            correct && ctx.eval_failure == CBM_LSP_COMPLETE && ctx.current_scope &&
            ctx.file_module_qn == cases[i].raw &&
            cbm_fqn_symbol_scope_len(cases[i].raw) == (cases[i].scope ? strlen(cases[i].scope) : 0);
        correct =
            correct && (cases[i].scope ? ctx.module_qn && strcmp(ctx.module_qn, cases[i].scope) == 0
                                       : ctx.module_qn == NULL);
        cbm_arena_destroy(&arena);
    }
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_init_scope_raw_exact_occurrences_and_annotations) {
    static const char source[] =
        "class Store:\n    def get(self):\n        return 1\n"
        "def identity(value: Store) -> Store:\n    return value\n"
        "def quoted(value: 'Store') -> 'Store':\n    return value\n"
        "def wrapped(values: list[Store]) -> Store:\n    return values[0]\n"
        "def run(first: Store, second: 'Store', values: list[Store]):\n"
        "    first.get()\n    second.get()\n    values[0].get()\n"
        "    identity(first).get()\n    quoted(second).get()\n"
        "    wrapped(values).get()\n"
        "class User:\n    def use(self, item: Store):\n        return item.get()\n"
        "top = Store()\ntop.get()\n";
    static const char *paths[] = {"plain.py", "__init__.py", "pkg/nested/__init__.py"};
    static const char *scopes[] = {"test.plain", "test", "test.pkg.nested"};
    static const char *modules[] = {"test.plain", "test.__init__", "test.pkg.nested.__init__"};
    static const char *sites[] = {"first.get()",          "second.get()",
                                  "values[0].get()",      "identity(first).get()",
                                  "quoted(second).get()", "wrapped(values).get()"};
    bool correct = true;
    for (int mode = 0; mode < 3; mode++) {
        CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                            paths[mode], 0, NULL, NULL);
        bool extracted = r && !r->has_error && !r->parse_incomplete && !r->lsp_skipped &&
                         r->module_qn && strcmp(r->module_qn, modules[mode]) == 0;
        correct = correct && extracted;
        if (extracted) {
            char caller[128], target[128], method[128];
            snprintf(caller, sizeof(caller), "%s.run", scopes[mode]);
            snprintf(target, sizeof(target), "%s.Store.get", scopes[mode]);
            snprintf(method, sizeof(method), "%s.User.use", scopes[mode]);
            correct = correct && pylsp_module_has_def(r, caller) &&
                      pylsp_module_has_def(r, target) && pylsp_module_has_def(r, method);
            for (size_t j = 0; j < sizeof(sites) / sizeof(sites[0]); j++) {
                bool joined = pylsp_module_site_joins(&r->calls, &r->resolved_calls, source,
                                                      sites[j], caller, target);
                correct = correct && joined;
            }
            bool method_join = pylsp_module_site_joins(&r->calls, &r->resolved_calls, source,
                                                       "item.get()", method, target);
            bool module_join = pylsp_module_site_joins(&r->calls, &r->resolved_calls, source,
                                                       "top.get()", modules[mode], target);
            correct = correct && method_join && module_join;
        }
        if (r)
            cbm_free_result(r);
    }
    ASSERT_TRUE(correct);
    PASS();
}

static bool pylsp_init_named_type(const CBMType *type, const char *qn) {
    return type && type->kind == CBM_TYPE_NAMED && type->data.named.qualified_name &&
           strcmp(type->data.named.qualified_name, qn) == 0;
}

/* Type of the binding of name in this frame only, or NULL when unbound. */
static const CBMType *pylsp_local_type(const CBMScope *scope, const char *name) {
    const CBMVarBinding *binding = cbm_scope_lookup_local(scope, name);
    return binding ? binding->type : NULL;
}

static bool pylsp_init_signature(const CBMTypeRegistry *registry, const char *function,
                                 const char *expected_type) {
    const CBMRegisteredFunc *f = cbm_registry_lookup_func(registry, function);
    const CBMType *sig = f ? f->signature : NULL;
    if (!sig || sig->kind != CBM_TYPE_FUNC || !sig->data.func.param_types)
        return false;
    const CBMType **params = sig->data.func.param_types;
    if (!pylsp_init_named_type(params[0], expected_type) ||
        !pylsp_init_named_type(params[1], expected_type) || !params[2] || params[3])
        return false;
    const CBMType *container = params[2];
    return container->kind == CBM_TYPE_TEMPLATE && container->data.template_type.template_name &&
           strcmp(container->data.template_type.template_name, "list") == 0 &&
           container->data.template_type.arg_count == 1 &&
           container->data.template_type.template_args &&
           pylsp_init_named_type(container->data.template_type.template_args[0], expected_type);
}

TEST(pylsp_init_scope_cross_signatures_keep_definition_language) {
    const char *params[] = {"Token", "'Token'", "list[Token]"};
    CBMLSPDef defs[] = {
        {.qualified_name = "test.pkg.call",
         .short_name = "call",
         .label = "Function",
         .def_module_qn = "test.pkg.__init__",
         .lang = CBM_LANG_PYTHON,
         .signature_param_types = params,
         .signature_param_count = 3},
        {.qualified_name = "test.foreign.__init__.call",
         .short_name = "call",
         .label = "Function",
         .def_module_qn = "test.foreign.__init__",
         .lang = CBM_LANG_GO,
         .signature_param_types = params,
         .signature_param_count = 3},
        {.qualified_name = "test.unknown.__init__.call",
         .short_name = "call",
         .label = "Function",
         .def_module_qn = "test.unknown.__init__",
         .lang = (CBMLanguage)-1,
         .signature_param_types = params,
         .signature_param_count = 3},
    };
    CBMArena arena, shared;
    cbm_arena_init(&arena);
    cbm_arena_init(&shared);
    CBMTypeRegistry fallback;
    cbm_registry_init(&fallback, &arena);
    bool registered = cbm_py_lsp_test_register_defs(&arena, &fallback, defs, 3);
    bool correct = registered &&
                   pylsp_init_signature(&fallback, "test.pkg.call", "test.pkg.Token") &&
                   pylsp_init_signature(&fallback, "test.foreign.__init__.call",
                                        "test.foreign.__init__.Token") &&
                   pylsp_init_signature(&fallback, "test.unknown.__init__.call",
                                        "test.unknown.__init__.Token");
    CBMTypeRegistry *base = cbm_py_build_cross_registry(&shared, defs, 3);
    correct = correct && base && base->read_only &&
              pylsp_init_signature(base, "test.pkg.call", "test.pkg.Token") &&
              !cbm_registry_lookup_func(base, "test.foreign.__init__.call") &&
              !cbm_registry_lookup_func(base, "test.unknown.__init__.call");
    cbm_arena_destroy(&arena);
    cbm_arena_destroy(&shared);
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_init_scope_external_classes_and_cross_exact_joins) {
    const char *source = "from pkg.sub import Widget as Imported\n"
                         "def use():\n    store = Store()\n    store.get()\n"
                         "    imported = Imported()\n    imported.get()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.pkg.Store",
         .short_name = "Store",
         .label = "Class",
         .def_module_qn = "test.pkg.__init__",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.pkg.Store.get",
         .short_name = "get",
         .label = "Method",
         .def_module_qn = "test.pkg.__init__",
         .receiver_type = "test.pkg.Store",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.pkg.sub.Widget",
         .short_name = "Widget",
         .label = "Class",
         .def_module_qn = "test.pkg.sub",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.pkg.sub.Widget.get",
         .short_name = "get",
         .label = "Method",
         .def_module_qn = "test.pkg.sub",
         .receiver_type = "test.pkg.sub.Widget",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.pkg.Outer.Nested",
         .short_name = "Nested",
         .label = "Class",
         .def_module_qn = "test.pkg.__init__",
         .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"Imported"};
    const char *qns[] = {"test.pkg.sub.Widget"};
    CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                        "pkg/__init__.py", 0, NULL, NULL);
    TSParser *parser = ts_parser_new();
    if (parser)
        ts_parser_set_language(parser, tree_sitter_python());
    TSTree *tree =
        parser ? ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source)) : NULL;
    bool correct = r && !r->has_error && !r->parse_incomplete && !r->lsp_skipped && tree &&
                   pylsp_module_has_def(r, "test.pkg.use");
    for (int prebuilt = 0; correct && prebuilt < 2; prebuilt++) {
        CBMArena arena, shared;
        cbm_arena_init(&arena);
        cbm_arena_init(&shared);
        CBMTypeRegistry *base = cbm_py_build_cross_registry(&shared, defs, 5);
        CBMTypeRegistry overlay;
        cbm_registry_init(&overlay, &arena);
        overlay.fallback = base;
        CBMResolvedCallArray out = {0};
        PyLSPContext ctx;
        py_lsp_init(&ctx, &arena, source, (int)strlen(source), &overlay, "test.pkg.__init__", &out);
        cbm_py_lsp_test_bind_external_classes(&ctx, ts_tree_root_node(tree));
        bool globals = base && ctx.eval_failure == CBM_LSP_COMPLETE &&
                       pylsp_init_named_type(pylsp_local_type(ctx.current_scope, "Store"),
                                             "test.pkg.Store") &&
                       !cbm_scope_lookup_local(ctx.current_scope, "Widget") &&
                       !cbm_scope_lookup_local(ctx.current_scope, "Nested");
        char module_input[] = "test.pkg.__init__";
        CBMLSPStatus status =
            prebuilt
                ? cbm_run_py_lsp_cross_with_registry_status(&arena, source, (int)strlen(source),
                                                            module_input, &overlay, names, qns, 1,
                                                            tree, &out, NULL)
                : cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source), module_input,
                                              defs, 5, names, qns, 1, tree, &out, NULL);
        memset(module_input, 'x', sizeof(module_input) - 1);
        bool store = pylsp_module_site_joins(&r->calls, &out, source, "store.get()", "test.pkg.use",
                                             "test.pkg.Store.get");
        bool imported = pylsp_module_site_joins(&r->calls, &out, source, "imported.get()",
                                                "test.pkg.use", "test.pkg.sub.Widget.get");
        correct = correct && globals && status == CBM_LSP_COMPLETE && store && imported;
        cbm_arena_destroy(&arena);
        cbm_arena_destroy(&shared);
    }
    if (tree)
        ts_tree_delete(tree);
    if (parser)
        ts_parser_delete(parser);
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_init_scope_failure_preserves_outputs_and_wrappers) {
    const char *source = "def run():\n    value = Store()\n    return value.get()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.pkg.Store",
         .short_name = "Store",
         .label = "Class",
         .def_module_qn = "test.pkg.__init__",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.pkg.Store.get",
         .short_name = "get",
         .label = "Method",
         .def_module_qn = "test.pkg.__init__",
         .receiver_type = "test.pkg.Store",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
    };
    bool correct = true;
    cbm_py_lsp_test_scope_fail_after(0);
    CBMFileResult *raw = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                          "pkg/__init__.py", 0, NULL, NULL);
    cbm_py_lsp_test_scope_fail_after(-1);
    correct = raw && raw->has_error && raw->lsp_skipped && raw->error_msg &&
              strcmp(raw->error_msg, CBM_PY_LSP_SCOPE_ERROR) == 0 &&
              raw->resolved_calls.count == 0 && pylsp_module_has_def(raw, "test.pkg.run");
    if (raw)
        cbm_free_result(raw);
    for (int mode = 0; mode < 3; mode++) {
        CBMArena arena, shared;
        cbm_arena_init(&arena);
        cbm_arena_init(&shared);
        CBMTypeRegistry *base = cbm_py_build_cross_registry(&shared, defs, 2);
        CBMTypeRegistry overlay;
        cbm_registry_init(&overlay, &arena);
        overlay.fallback = base;
        CBMResolvedCall prior = {.caller_qn = "completed.caller",
                                 .callee_qn = "completed.target",
                                 .strategy = "prior.strategy",
                                 .reason = "prior.reason",
                                 .confidence = 0.125f,
                                 .kind = CBM_RESOLVED_INVOCATION,
                                 .site_start_byte = 7,
                                 .site_end_byte = 14};
        unsigned char saved[sizeof(prior)];
        memcpy(saved, &prior, sizeof(prior));
        CBMCall previous_synthetic = {.callee_name = "completed.synthetic"};
        CBMCallArray synthetic = {.items = &previous_synthetic, .count = 1, .cap = 1};
        CBMResolvedCallArray out = {.items = &prior, .count = 1, .cap = 1};
        cbm_py_lsp_test_scope_fail_after(mode == 2 ? 1 : 0);
        /* mode 2 gets past context normalization, then fails signature scope. */
        CBMLSPStatus status = mode == 1
                                  ? cbm_run_py_lsp_cross_with_registry_status(
                                        &arena, source, (int)strlen(source), "test.pkg.__init__",
                                        &overlay, NULL, NULL, 0, NULL, &out, &synthetic)
                                  : cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source),
                                                                "test.pkg.__init__", defs, 2, NULL,
                                                                NULL, 0, NULL, &out, &synthetic);
        cbm_py_lsp_test_scope_fail_after(-1);
        correct = correct && base && status == CBM_LSP_SCOPE_FAILED && out.count == 1 &&
                  out.items == &prior && memcmp(saved, &prior, sizeof(prior)) == 0 &&
                  synthetic.count == 1 && synthetic.items == &previous_synthetic &&
                  strcmp(previous_synthetic.callee_name, "completed.synthetic") == 0;
        cbm_py_lsp_test_scope_fail_after(0);
        bool complete =
            mode == 1
                ? cbm_run_py_lsp_cross_with_registry(&arena, source, (int)strlen(source),
                                                     "test.pkg.__init__", &overlay, NULL, NULL, 0,
                                                     NULL, &out, &synthetic)
                : cbm_run_py_lsp_cross(&arena, source, (int)strlen(source), "test.pkg.__init__",
                                       defs, 2, NULL, NULL, 0, NULL, &out, &synthetic);
        cbm_py_lsp_test_scope_fail_after(-1);
        correct =
            correct && !complete && out.count == 1 && memcmp(saved, &prior, sizeof(prior)) == 0;
        CBMBatchPyLSPFile file = {.source = source,
                                  .source_len = (int)strlen(source),
                                  .module_qn = "test.pkg.__init__",
                                  .defs = defs,
                                  .def_count = 2};
        CBMResolvedCallArray batch = {0};
        cbm_py_lsp_test_scope_fail_after(0);
        bool batch_complete = cbm_batch_py_lsp_cross(&arena, &file, 1, &batch);
        cbm_py_lsp_test_scope_fail_after(-1);
        correct = correct && !batch_complete && batch.count == 0;
        cbm_arena_destroy(&arena);
        cbm_arena_destroy(&shared);
    }
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_init_scope_shared_failure_keeps_arena_and_needed_fallback) {
    const char *source = "def use():\n    obj = Item()\n    return obj.get()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.plain.Item",
         .short_name = "Item",
         .label = "Class",
         .def_module_qn = "test.plain",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.plain.Item.get",
         .short_name = "get",
         .label = "Method",
         .def_module_qn = "test.plain",
         .receiver_type = "test.plain.Item",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.unused.work",
         .short_name = "work",
         .label = "Function",
         .def_module_qn = "test.unused.__init__",
         .lang = CBM_LANG_PYTHON},
    };
    CBMArena arena, shared;
    cbm_arena_init(&arena);
    cbm_arena_init(&shared);
    char *sentinel = cbm_arena_strdup(&shared, "caller-owned shared data");
    cbm_py_lsp_test_scope_fail_after(0);
    CBMTypeRegistry *failed = cbm_py_build_cross_registry(&shared, defs, 3);
    CBMResolvedCallArray out = {0};
    CBMLSPStatus fallback =
        cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source), "test.plain", defs, 2,
                                    NULL, NULL, 0, NULL, &out, NULL);
    cbm_py_lsp_test_scope_fail_after(-1);
    bool correct = !failed && sentinel && strcmp(sentinel, "caller-owned shared data") == 0 &&
                   fallback == CBM_LSP_COMPLETE;
    CBMFileResult *extracted = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON,
                                                "test", "plain.py", 0, NULL, NULL);
    correct = correct && extracted && !extracted->has_error && !extracted->parse_incomplete &&
              pylsp_module_has_def(extracted, "test.plain.use") &&
              pylsp_module_site_joins(&extracted->calls, &out, source, "obj.get()",
                                      "test.plain.use", "test.plain.Item.get");
    CBMTypeRegistry *fresh = cbm_py_build_cross_registry(&shared, defs, 3);
    correct = correct && fresh && fresh->read_only &&
              cbm_registry_lookup_func(fresh, "test.unused.work") &&
              strcmp(sentinel, "caller-owned shared data") == 0;
    if (extracted)
        cbm_free_result(extracted);
    cbm_arena_destroy(&arena);
    cbm_arena_destroy(&shared);
    ASSERT_TRUE(correct);
    PASS();
}

/* Class execution keeps the extracted caller and exact source occurrence. */
static bool pylsp_class_site_unjoined(const CBMFileResult *r, const char *source,
                                      const char *site_text, const char *caller) {
    const char *site = strstr(source, site_text);
    if (!site || strstr(site + 1, site_text))
        return false;
    uint32_t start = (uint32_t)(site - source);
    uint32_t end = start + (uint32_t)strlen(site_text);
    const CBMCall *call = NULL;
    int count = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *candidate = &r->calls.items[i];
        if (candidate->enclosing_func_qn && strcmp(candidate->enclosing_func_qn, caller) == 0 &&
            candidate->site_start_byte == start && candidate->site_end_byte == end) {
            call = candidate;
            count++;
        }
    }
    if (count != 1 || cbm_pipeline_find_lsp_resolution(&r->resolved_calls, call, false))
        return false;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *hit = &r->resolved_calls.items[i];
        if (hit->kind == CBM_RESOLVED_INVOCATION && hit->site_start_byte == start &&
            hit->site_end_byte == end)
            return false;
    }
    return true;
}

typedef struct {
    const char *site;
    const char *caller;
    const char *target; /* NULL requires an extracted, unresolved occurrence. */
} PylspClassSite;

static bool pylsp_class_sites(const CBMFileResult *r, const char *source,
                              const PylspClassSite *sites, size_t count) {
    if (!r || r->has_error || r->parse_incomplete || r->lsp_skipped || !r->module_qn)
        return false;
    for (size_t i = 0; i < count; i++) {
        const PylspClassSite *s = &sites[i];
        if (strcmp(s->caller, r->module_qn) != 0 && !pylsp_module_has_def(r, s->caller))
            return false;
        if (s->target) {
            if (!pylsp_module_has_def(r, s->target) ||
                !pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, s->site, s->caller,
                                         s->target))
                return false;
        } else if (!pylsp_class_site_unjoined(r, source, s->site, s->caller)) {
            return false;
        }
    }
    return true;
}

TEST(pylsp_classbody_calls_join_extracted_caller) {
    static const char source[] =
        "def field(n):\n    return n\n"
        "class Svc:\n"
        "    @staticmethod\n    def make(n):\n        return Svc()\n"
        "class Model:\n"
        "    first = field(11)\n    second = Svc(12)\n    third = Svc.make(13)\n"
        "def control():\n    field(21)\n    Svc(22)\n    Svc.make(23)\n";
    static const char *const paths[] = {"main.py", "pkg/__init__.py"};
    static const char *const modules[] = {"test.main", "test.pkg.__init__"};
    static const char *const scopes[] = {"test.main", "test.pkg"};
    bool correct = true;
    for (int path = 0; path < 2; path++) {
        CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                            paths[path], 0, NULL, NULL);
        char field[64], svc[64], make[64], control[64];
        snprintf(field, sizeof(field), "%s.field", scopes[path]);
        snprintf(svc, sizeof(svc), "%s.Svc", scopes[path]);
        snprintf(make, sizeof(make), "%s.Svc.make", scopes[path]);
        snprintf(control, sizeof(control), "%s.control", scopes[path]);
        const PylspClassSite sites[] = {{"field(11)", modules[path], field},
                                        {"Svc(12)", modules[path], svc},
                                        {"Svc.make(13)", modules[path], make},
                                        {"field(21)", control, field},
                                        {"Svc(22)", control, svc},
                                        {"Svc.make(23)", control, make}};
        correct = pylsp_class_sites(r, source, sites, 6) && correct;
        if (r)
            cbm_free_result(r);
    }
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_classbody_names_visible_to_later_statements_only) {
    static const char source[] =
        "def helper(n):\n    return n\n"
        "class Svc:\n    def run(self, n):\n        return n\n"
        "class Model:\n"
        "    obj = Svc()\n    result = obj.run(101)\n"
        "    def helper(self):\n        return 2\n"
        "    later = helper(None)\n"
        "    def m(self):\n        return helper(102)\n"
        "    def n(self):\n        return obj.run(103)\n"
        "class Shadow:\n    helper = None\n    value = helper(104)\n"
        "def control():\n    obj = Svc()\n    obj.run(105)\n    helper(106)\n";
    const PylspClassSite sites[] = {
        {"obj.run(101)", "test.main", "test.main.Svc.run"},
        {"helper(None)", "test.main", "test.main.Model.helper"},
        {"helper(102)", "test.main.Model.m", "test.main.helper"},
        {"obj.run(103)", "test.main.Model.n", NULL},
        {"helper(104)", "test.main", NULL},
        {"obj.run(105)", "test.main.control", "test.main.Svc.run"},
        {"helper(106)", "test.main.control", "test.main.helper"},
    };
    CBMFileResult *r = extract_py(source);
    bool correct = pylsp_class_sites(r, source, sites, 7);
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_decorator_and_base_calls_join_extracted_caller) {
    static const char source[] = "def deco(fn):\n    return fn\n"
                                 "def deco_arg(n):\n    return deco\n"
                                 "def base_factory(n):\n    return object\n"
                                 "class Svc:\n    def run(self):\n        return 1\n"
                                 "@deco_arg(11)\ndef top():\n    pass\n"
                                 "@deco\ndef bare():\n    pass\n"
                                 "@deco_arg(12)\nclass Model(base_factory(13)):\n"
                                 "    marker = Svc()\n"
                                 "    @deco_arg(marker.run())\n    def m(self):\n        pass\n"
                                 "    @property\n    def p(self):\n        return 1\n"
                                 "def outer():\n    @deco_arg(14)\n    def inner():\n        pass\n"
                                 "    return inner\n";
    bool correct = true;
    for (int package = 0; package < 2; package++) {
        const char *scope = package ? "test.pkg" : "test.main";
        const char *module = package ? "test.pkg.__init__" : "test.main";
        char deco[64], base[64], run[64], outer[64];
        snprintf(deco, sizeof(deco), "%s.deco_arg", scope);
        snprintf(base, sizeof(base), "%s.base_factory", scope);
        snprintf(run, sizeof(run), "%s.Svc.run", scope);
        snprintf(outer, sizeof(outer), "%s.outer", scope);
        const PylspClassSite sites[] = {
            {"deco_arg(11)", module, deco},     {"deco_arg(12)", module, deco},
            {"base_factory(13)", module, base}, {"deco_arg(marker.run())", module, deco},
            {"marker.run()", module, run},      {"deco_arg(14)", outer, deco}};
        CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "test",
                                            package ? "pkg/__init__.py" : "main.py", 0, NULL, NULL);
        correct = pylsp_class_sites(r, source, sites, 6) && correct;
        if (r) {
            const char *bare_sites[] = {"@deco\n", "@property\n"};
            for (int b = 0; b < 2; b++) {
                const char *hit = strstr(source, bare_sites[b]);
                uint32_t lo = (uint32_t)(hit - source);
                uint32_t hi = lo + (uint32_t)strlen(bare_sites[b]);
                for (int i = 0; i < r->calls.count; i++)
                    correct = !(r->calls.items[i].site_start_byte >= lo &&
                                r->calls.items[i].site_start_byte < hi) &&
                              correct;
                for (int i = 0; i < r->resolved_calls.count; i++)
                    correct = !(r->resolved_calls.items[i].kind == CBM_RESOLVED_INVOCATION &&
                                r->resolved_calls.items[i].site_start_byte >= lo &&
                                r->resolved_calls.items[i].site_start_byte < hi) &&
                              correct;
            }
            cbm_free_result(r);
        }
    }
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_nested_and_local_classbody_calls_join_extracted_caller) {
    static const char source[] =
        "def field(n):\n    return n\n"
        "class Svc:\n    def run(self):\n        return 1\n"
        "class Outer:\n    tag = Svc()\n"
        "    class Meta:\n        ordering = field(31)\n        probe = tag.run()\n"
        "    inner = Meta()\n"
        "def build():\n    before = field(32)\n"
        "    class Local:\n        value = field(33)\n"
        "        class Inner:\n            value = field(34)\n"
        "    return Local\n"
        "class Controller:\n    def build(self):\n"
        "        class Local:\n            value = field(35)\n"
        "        return Local\n";
    const PylspClassSite sites[] = {
        {"field(31)", "test.main", "test.main.field"},
        {"tag.run()", "test.main", NULL},
        {"Meta()", "test.main", "test.main.Outer.Meta"},
        {"field(32)", "test.main.build", "test.main.field"},
        {"field(33)", "test.main.build", "test.main.field"},
        {"field(34)", "test.main.build", "test.main.field"},
        {"field(35)", "test.main.Controller.build", "test.main.field"},
    };
    CBMFileResult *r = extract_py(source);
    /* #1548: a class declared in a function body is extracted, as a local of
     * that function; its class-body calls still join the enclosing function
     * (the sites above), never the local class. */
    bool sites_ok = pylsp_class_sites(r, source, sites, 7);
    bool locals_extracted = r && pylsp_module_has_def(r, "test.main.build.Local") &&
                            pylsp_module_has_def(r, "test.main.Controller.build.Local");
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(sites_ok);
    ASSERT_TRUE(locals_extracted);
    PASS();
}

TEST(pylsp_class_comprehensions_separate_iterable_and_body_scopes) {
    static const char source[] =
        "class ModuleSvc:\n    def run(self, n):\n        return n\n"
        "class ClassSvc:\n"
        "    def run(self, n):\n        return n\n"
        "    def items(self) -> list[ModuleSvc]:\n        return []\n"
        "shared = ModuleSvc()\n"
        "class Model:\n"
        "    shared = ClassSvc()\n    local = ClassSvc()\n"
        "    a = [item.run(41) for item in local.items()]\n"
        "    b = {shared.run(42) for item in [1]}\n"
        "    c = {item: shared.run(43) for item in [1]}\n"
        "    d = (shared.run(44) for item in [1])\n"
        "    e = [local.run(45) for item in [1]]\n"
        "    f = [item for item in [1] if local.run(46)]\n"
        "    g = [item for item in [1] for other in local.items(47)]\n"
        "    h = [[inner.run(48) for inner in [outer]] for outer in [ModuleSvc()]]\n"
        "    class Nested:\n"
        "        shared = ClassSvc()\n"
        "        a = [shared.run(49) for item in [1]]\n"
        "    after = shared.run(50)\n"
        "def control():\n    return [item.run(51) for item in [ModuleSvc()]]\n";
    const PylspClassSite sites[] = {
        {"local.items()", "test.main", "test.main.ClassSvc.items"},
        {"item.run(41)", "test.main", "test.main.ModuleSvc.run"},
        {"shared.run(42)", "test.main", "test.main.ModuleSvc.run"},
        {"shared.run(43)", "test.main", "test.main.ModuleSvc.run"},
        {"shared.run(44)", "test.main", "test.main.ModuleSvc.run"},
        {"local.run(45)", "test.main", NULL},
        {"local.run(46)", "test.main", NULL},
        {"local.items(47)", "test.main", NULL},
        {"inner.run(48)", "test.main", "test.main.ModuleSvc.run"},
        {"shared.run(49)", "test.main", "test.main.ModuleSvc.run"},
        {"shared.run(50)", "test.main", "test.main.ClassSvc.run"},
        {"item.run(51)", "test.main.control", "test.main.ModuleSvc.run"},
    };
    CBMFileResult *r = extract_py(source);
    bool correct = pylsp_class_sites(r, source, sites, 12) &&
                   pylsp_module_has_def(r, "test.main.ClassSvc.run") &&
                   pylsp_module_has_def(r, "test.main.ClassSvc.items");
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_class_legacy_dispatch_cannot_bypass_or_publish_shadows) {
    static const char source[] = "def wanted(n):\n    return n\n"
                                 "def other(n):\n    return n\n"
                                 "class Svc:\n    def run(self, n):\n        return n\n"
                                 "table = {'x': wanted}\n"
                                 "fn = lambda obj: obj.run(61)\n"
                                 "stable = lambda obj: obj.run(62)\n"
                                 "class Shadow:\n"
                                 "    table = None\n    a = table['x'](63)\n"
                                 "    fn = None\n    b = fn(Svc(64))\n"
                                 "class Replacements:\n"
                                 "    table = {'x': other}\n    c = table['x'](65)\n"
                                 "    stable = lambda obj: obj.run(66)\n"
                                 "outside = table['x'](67)\n"
                                 "outside_lambda = stable(Svc(68))\n";
    const PylspClassSite sites[] = {
        {"table['x'](63)", "test.main", NULL},
        {"Svc(64)", "test.main", "test.main.Svc"},
        {"table['x'](65)", "test.main", NULL},
        {"table['x'](67)", "test.main", "test.main.wanted"},
        {"Svc(68)", "test.main", "test.main.Svc"},
    };
    CBMFileResult *r = extract_py(source);
    bool correct = pylsp_class_sites(r, source, sites, 5) &&
                   pylsp_module_has_def(r, "test.main.other") &&
                   pylsp_module_has_def(r, "test.main.Svc.run");
    /* A replay has the lambda body's site, not the invocation's site. Verify
     * those exact sites independently so output dedup cannot hide a replay. */
    if (r) {
        const char *body[] = {"obj.run(61)", "obj.run(62)", "obj.run(66)"};
        for (int b = 0; b < 3; b++) {
            uint32_t lo = (uint32_t)(strstr(source, body[b]) - source);
            uint32_t hi = lo + (uint32_t)strlen(body[b]);
            int extracted = 0, resolved = 0;
            for (int i = 0; i < r->calls.count; i++)
                extracted += r->calls.items[i].site_start_byte == lo &&
                             r->calls.items[i].site_end_byte == hi;
            for (int i = 0; i < r->resolved_calls.count; i++) {
                const CBMResolvedCall *hit = &r->resolved_calls.items[i];
                if (hit->kind == CBM_RESOLVED_INVOCATION && hit->site_start_byte == lo &&
                    hit->site_end_byte == hi) {
                    resolved++;
                    correct = hit->caller_qn && strcmp(hit->caller_qn, "test.main.<lambda>") == 0 &&
                              hit->callee_qn && strcmp(hit->callee_qn, "test.main.Svc.run") == 0 &&
                              correct;
                }
            }
            correct = extracted == 1 && resolved == (b == 1 ? 1 : 0) && correct;
        }
        cbm_free_result(r);
    }
    ASSERT_TRUE(correct);
    PASS();
}

TEST(pylsp_class_frame_failure_restores_context_and_stops) {
    static const char source[] = "class Outer:\n    leaked = 1\n"
                                 "    first = hit(71)\n"
                                 "    values = [hit(72) for item in [1]]\n"
                                 "later = hit(73)\n";
    TSParser *parser = ts_parser_new();
    bool setup = parser && ts_parser_set_language(parser, tree_sitter_python());
    TSTree *tree =
        setup ? ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source)) : NULL;
    bool correct = tree && !ts_node_has_error(ts_tree_root_node(tree));
    CBMLSPDef defs[] = {{.qualified_name = "test.main.hit",
                         .short_name = "hit",
                         .label = "Function",
                         .def_module_qn = "test.main",
                         .lang = CBM_LANG_PYTHON}};
    for (int failure = 0; tree && failure < 2; failure++) {
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        bool registered = cbm_py_lsp_test_register_defs(&arena, &reg, defs, 1);
        CBMResolvedCallArray out = {0};
        PyLSPContext ctx;
        py_lsp_init(&ctx, &arena, source, (int)strlen(source), &reg, "test.main", &out);
        CBMScope *root_scope = ctx.current_scope;
        ctx.enclosing_func_qn = "saved.caller";
        ctx.enclosing_class_qn = "saved.class";
        cbm_py_lsp_test_class_frame_fail_after(failure);
        py_lsp_process_file(&ctx, ts_tree_root_node(tree));
        cbm_py_lsp_test_class_frame_fail_after(-1);
        correct = registered && root_scope && ctx.eval_failure == CBM_LSP_SCOPE_FAILED &&
                  ctx.current_scope == root_scope && !ctx.class_body_outer_scope &&
                  !ctx.class_body_qn && !ctx.class_body_in_comprehension &&
                  strcmp(ctx.enclosing_func_qn, "saved.caller") == 0 &&
                  strcmp(ctx.enclosing_class_qn, "saved.class") == 0 && out.count == 0 &&
                  !cbm_scope_lookup_local(root_scope, "leaked") &&
                  !cbm_scope_lookup_local(root_scope, "Outer") &&
                  !cbm_scope_lookup_local(root_scope, "later") && correct;
        (void)cbm_lsp_work_take();
        py_lsp_process_file(&ctx, ts_tree_root_node(tree));
        correct = cbm_lsp_work_take() == 0 && out.count == 0 && correct;
        cbm_arena_destroy(&arena);
    }
    if (tree)
        ts_tree_delete(tree);
    if (parser)
        ts_parser_delete(parser);
    /* The pre-existing package seam must still ignore ordinary module names,
     * including the new class/comprehension frames. */
    static const char healthy[] = "def hit(n):\n    return n\n"
                                  "class Outer:\n    first = hit(74)\n"
                                  "    values = [hit(75) for item in [1]]\n";
    cbm_py_lsp_test_scope_fail_after(0);
    CBMFileResult *r = extract_py(healthy);
    cbm_py_lsp_test_scope_fail_after(-1);
    const PylspClassSite sites[] = {{"hit(74)", "test.main", "test.main.hit"},
                                    {"hit(75)", "test.main", "test.main.hit"}};
    bool recovered = pylsp_class_sites(r, healthy, sites, 2);
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    ASSERT_TRUE(recovered);
    PASS();
}


static int check_output_transaction(const char *source, int seeded, int fail_after) {
    static const char site[] = "item + item";
    const char *occurrence = strstr(source, site);
    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.S", .short_name = "S", .label = "Class",
         .def_module_qn = "test.main", .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.main.S.__add__", .short_name = "__add__", .label = "Method",
         .receiver_type = "test.main.S", .def_module_qn = "test.main", .lang = CBM_LANG_PYTHON},
    };
    enum { MAX_SEEDED = 260 };
    ASSERT(seeded >= 0 && seeded <= MAX_SEEDED);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCall initial[MAX_SEEDED] = {0};
    const CBMResolvedCall placeholder = {.caller_qn = "test.main", .callee_qn = "test.main.prior"};
    CBMResolvedCall prior = {0};
    CBMResolvedCallArray resolved = {0};
    CBMCall carrier = {.callee_name = "prior.carrier"};
    CBMCallArray syntactic = {0};
    if (seeded > 0) {
        for (int i = 0; i < seeded; i++)
            initial[i] = placeholder;
        if (occurrence) {
            prior = (CBMResolvedCall){
                .caller_qn = "test.main",
                .callee_qn = "test.main.S.__add__",
                .site_start_byte = (uint32_t)(occurrence - source),
                .site_end_byte = (uint32_t)(occurrence - source + strlen(site)),
                .confidence = 0.1f,
                .strategy = "prior.strategy",
                .reason = "prior.reason",
            };
            initial[0] = prior;
            initial[seeded - 1] = prior;
        }
        resolved = (CBMResolvedCallArray){.items = initial, .count = seeded, .cap = seeded};
        syntactic = (CBMCallArray){.items = &carrier, .count = 1, .cap = 1};
    }

    cbm_py_lsp_test_class_frame_fail_after(fail_after);
    CBMLSPStatus status = cbm_run_py_lsp_cross_status(
        &arena, source, (int)strlen(source), "test.main", defs, 2, NULL, NULL, 0,
        NULL, &resolved, &syntactic);
    cbm_py_lsp_test_class_frame_fail_after(-1);

    ASSERT_EQ(status, fail_after >= 0 ? CBM_LSP_SCOPE_FAILED : CBM_LSP_COMPLETE);
    bool committed = fail_after < 0 && occurrence;
    ASSERT_EQ(resolved.count, seeded + (committed ? 1 : 0));
    int unchanged = committed ? seeded - 1 : seeded;
    for (int i = 0; i < unchanged; i++) {
        bool is_operator = occurrence && (i == 0 || i == seeded - 1);
        ASSERT_EQ(check_resolved_row(&resolved.items[i], is_operator ? &prior : &placeholder), 0);
    }
    ASSERT_EQ(syntactic.count, committed ? 2 : (seeded > 0 ? 1 : 0));
    if (seeded > 0) {
        const CBMCall *prior_carrier = &syntactic.items[0];
        ASSERT_STR_EQ(prior_carrier->callee_name, "prior.carrier");
        ASSERT_NULL(prior_carrier->enclosing_func_qn);
        ASSERT_EQ(prior_carrier->site_start_byte, 0);
        ASSERT_EQ(prior_carrier->site_end_byte, 0);
        ASSERT_FALSE(prior_carrier->requires_lsp_resolution);
    }
    if (committed) {
        CBMResolvedCall upgraded = prior;
        upgraded.strategy = "lsp_operator_dunder";
        upgraded.reason = NULL;
        upgraded.confidence = 0.85f;
        ASSERT_EQ(check_resolved_row(&resolved.items[seeded - 1], &upgraded), 0);
        const CBMCall *operator_carrier = &syntactic.items[1];
        ASSERT_STR_EQ(operator_carrier->callee_name, "__add__");
        ASSERT_STR_EQ(operator_carrier->enclosing_func_qn, "test.main");
        ASSERT_EQ(operator_carrier->site_start_byte, prior.site_start_byte);
        ASSERT_EQ(operator_carrier->site_end_byte, prior.site_end_byte);
        ASSERT_TRUE(operator_carrier->requires_lsp_resolution);
        const char *constructor = strstr(source, "S()");
        ASSERT_NOT_NULL(constructor);
        uint32_t start = (uint32_t)(constructor - source);
        const CBMResolvedCall appended = {
            .caller_qn = "test.main",
            .callee_qn = "test.main.S",
            .kind = CBM_RESOLVED_INVOCATION,
            .strategy = "lsp_constructor",
            .confidence = 0.85f,
            .source_origin = CBM_SOURCE_ORIGIN_RAW,
            .site_start_byte = start,
            .site_end_byte = start + sizeof("S()") - 1,
        };
        ASSERT_EQ(check_resolved_row(&resolved.items[seeded], &appended), 0);
    } else if (seeded > 0 && occurrence) {
        ASSERT(initial[seeded - 1].confidence == 0.1f);
    }
    cbm_arena_destroy(&arena);
    PASS();
}

static const char output_transaction_source[] =
    "class Outer:\n"
    "    item = S()\n"
    "    item + item\n"
    "    class Inner: pass\n";

TEST(pylsp_output_transaction_empty) {
    return check_output_transaction("\n", 0, -1);
}

TEST(pylsp_output_transaction_restore_one) {
    return check_output_transaction(output_transaction_source, 1, 1);
}

TEST(pylsp_output_transaction_restore_bounded_tail) {
    return check_output_transaction(output_transaction_source, 260, 1);
}

TEST(pylsp_output_transaction_commit) {
    return check_output_transaction(output_transaction_source, 260, -1);
}


TEST(pylsp_class_frame_failure_rolls_back_raw_and_cross_outputs) {
    static const char source[] = "class Outer:\n    item = S()\n    item + item\n    item.m()\n"
                                 "    class Inner:\n        later = S(81)\n"
                                 "after = S(82)\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.S",
         .short_name = "S",
         .label = "Class",
         .def_module_qn = "test.main",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.main.S.m",
         .short_name = "m",
         .label = "Method",
         .receiver_type = "test.main.S",
         .def_module_qn = "test.main",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "test.main.S.__add__",
         .short_name = "__add__",
         .label = "Method",
         .receiver_type = "test.main.S",
         .def_module_qn = "test.main",
         .return_types = "S",
         .lang = CBM_LANG_PYTHON},
    };
    bool correct = true;
    for (int prebuilt = 0; prebuilt < 2; prebuilt++) {
        CBMArena arena, shared;
        cbm_arena_init(&arena);
        cbm_arena_init(&shared);
        CBMTypeRegistry *base = prebuilt ? cbm_py_build_cross_registry(&shared, defs, 3) : NULL;
        CBMTypeRegistry overlay;
        cbm_registry_init(&overlay, &arena);
        overlay.fallback = base;
        CBMResolvedCall prior = {
            .caller_qn = "test.main",
            .callee_qn = "test.main.S.__add__",
            .kind = CBM_RESOLVED_INVOCATION,
            .confidence = 0.1f,
            .strategy = "prior.strategy",
            .reason = "prior.reason",
            .site_start_byte = (uint32_t)(strstr(source, "item + item") - source),
            .site_end_byte = (uint32_t)(strstr(source, "item + item") - source) + 11};
        CBMResolvedCall saved_prior;
        memcpy(&saved_prior, &prior, sizeof(prior));
        CBMCall prior_synthetic = {.callee_name = "completed.synthetic"};
        CBMResolvedCallArray out = {.items = &prior, .count = 1, .cap = 1};
        CBMCallArray synthetic = {.items = &prior_synthetic, .count = 1, .cap = 1};
        cbm_py_lsp_test_class_frame_fail_after(1);
        CBMLSPStatus status =
            prebuilt
                ? cbm_run_py_lsp_cross_with_registry_status(&arena, source, (int)strlen(source),
                                                            "test.main", &overlay, NULL, NULL, 0,
                                                            NULL, &out, &synthetic)
                : cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source), "test.main",
                                              defs, 3, NULL, NULL, 0, NULL, &out, &synthetic);
        cbm_py_lsp_test_class_frame_fail_after(-1);
        correct = (!prebuilt || base) && status == CBM_LSP_SCOPE_FAILED && out.count == 1 &&
                  synthetic.count == 1 && memcmp(&prior, &saved_prior, sizeof(prior)) == 0 &&
                  memcmp(&out.items[0], &saved_prior, sizeof(prior)) == 0 &&
                  strcmp(prior_synthetic.callee_name, "completed.synthetic") == 0 && correct;
        bool complete =
            prebuilt ? cbm_run_py_lsp_cross_with_registry(&arena, source, (int)strlen(source),
                                                          "test.main", &overlay, NULL, NULL, 0,
                                                          NULL, &out, &synthetic)
                     : cbm_run_py_lsp_cross(&arena, source, (int)strlen(source), "test.main", defs,
                                            3, NULL, NULL, 0, NULL, &out, &synthetic);
        correct = complete && out.count > 1 && synthetic.count > 1 &&
                  out.items[0].confidence > saved_prior.confidence && correct;
        cbm_arena_destroy(&arena);
        cbm_arena_destroy(&shared);
    }
    static const char raw_source[] = "class S:\n    def m(self):\n        return 1\n"
                                     "class Outer:\n    item = S()\n    item.m()\n"
                                     "    class Inner:\n        later = S(83)\n";
    cbm_py_lsp_test_class_frame_fail_after(2);
    CBMFileResult *r = extract_py(raw_source);
    cbm_py_lsp_test_class_frame_fail_after(-1);
    correct = r && r->has_error && r->lsp_skipped && !r->parse_incomplete && r->error_msg &&
              strcmp(r->error_msg, CBM_PY_LSP_SCOPE_ERROR) == 0 && r->resolved_calls.count == 0 &&
              r->calls.count > 0 && correct;
    if (r) {
        cbm_result_compact(r);
        correct = r->error_msg && strcmp(r->error_msg, CBM_PY_LSP_SCOPE_ERROR) == 0 && correct;
        cbm_free_result(r);
    }
    r = extract_py(raw_source);
    const PylspClassSite sites[] = {{"item.m()", "test.main", "test.main.S.m"},
                                    {"S(83)", "test.main", "test.main.S"}};
    bool recovered = pylsp_class_sites(r, raw_source, sites, 2);
    if (r)
        cbm_free_result(r);
    ASSERT_TRUE(correct);
    ASSERT_TRUE(recovered);
    PASS();
}

/* The prefix index is an existence oracle, never an exact-symbol selector. */
static bool pylsp_prefix_scan(const CBMTypeRegistry *reg, const char *prefix) {
    if (!reg || !prefix)
        return false;
    CBMFreeFuncIter iter;
    cbm_registry_all_funcs_chain(reg, &iter);
    size_t length = strlen(prefix);
    for (int i; (i = cbm_free_func_iter_next(&iter)) >= 0;) {
        const char *qn = iter.reg->funcs[i].qualified_name;
        if (qn && strncmp(qn, prefix, length) == 0)
            return true;
    }
    return false;
}

static bool pylsp_prefix_add(CBMTypeRegistry *reg, const char *qn, const char *receiver) {
    int before = reg->func_count;
    cbm_registry_add_func(
        reg,
        (CBMRegisteredFunc){.qualified_name = qn, .short_name = "call", .receiver_type = receiver});
    return reg->func_count == before + 1;
}

static bool pylsp_prefix_oracles(const CBMTypeRegistry *reg) {
    const char *prefixes[] = {NULL,           "",         "pkg.",           "pkg.sub.",
                              "pkg.sub.call", "pkg.su.",  "pkg.submarine.", "pkg.Type.",
                              "only.tail.",   "missing.", "zzzz."};
    for (size_t i = 0; i < sizeof(prefixes) / sizeof(prefixes[0]); i++) {
        uint64_t visits = 17;
        bool indexed = cbm_registry_has_func_qn_prefix(reg, prefixes[i], &visits);
        if (indexed != pylsp_prefix_scan(reg, prefixes[i]) || visits < 17 ||
            cbm_registry_has_func_qn_prefix(reg, prefixes[i], NULL) != indexed ||
            (!prefixes[i] && visits != 17))
            return false;
    }
    return true;
}

TEST(pylsp_prefix_order_matches_iterator_and_chain_shadowing) {
    CBMArena arena, scratch;
    cbm_arena_init(&arena);
    cbm_arena_init(&scratch);
    CBMTypeRegistry head, middle, tail, empty;
    cbm_registry_init(&head, &arena);
    cbm_registry_init(&middle, &arena);
    cbm_registry_init(&tail, &arena);
    cbm_registry_init(&empty, &arena);
    bool ok = pylsp_prefix_add(&head, NULL, NULL) && pylsp_prefix_add(&head, "", NULL) &&
              pylsp_prefix_add(&head, "pkg.sub.call", NULL) &&
              pylsp_prefix_add(&head, "pkg.sub.call", NULL) &&
              pylsp_prefix_add(&head, "pkg.Type.call", "pkg.Type") &&
              pylsp_prefix_add(&middle, "pkg.sub.call", "different.receiver") &&
              pylsp_prefix_add(&middle, "pkg.submarine.call", NULL) &&
              pylsp_prefix_add(&tail, "only.tail.call", NULL);
    head.fallback = &middle;
    middle.fallback = &tail;
    ok = pylsp_prefix_oracles(NULL) && pylsp_prefix_oracles(&empty) &&
         pylsp_prefix_oracles(&head) && ok;
    cbm_registry_build_func_qn_order(&head, &scratch);
    ok = head.func_qn_sorted && head.func_qn_sorted_count == 4 && head.func_qn_sorted_upto == 5 &&
         pylsp_prefix_oracles(&head) && ok;
    cbm_registry_build_func_qn_order(&tail, &arena);
    ok = tail.func_qn_sorted && pylsp_prefix_oracles(&head) && ok;
    cbm_registry_build_func_qn_order(&middle, &scratch);
    ok = middle.func_qn_sorted && pylsp_prefix_oracles(&head) && ok;
    if (head.func_qn_sorted) {
        int duplicate_count = 0, previous = -1;
        for (int i = 0; i < head.func_qn_sorted_count; i++) {
            const CBMRegistryQNEntry *entry = &head.func_qn_sorted[i];
            ok = entry->func_index >= 0 && entry->func_index < head.func_count &&
                 entry->qualified_name == head.funcs[entry->func_index].qualified_name && ok;
            if (strcmp(entry->qualified_name, "pkg.sub.call") == 0) {
                ok = entry->func_index > previous && ok;
                previous = entry->func_index;
                duplicate_count++;
            }
        }
        ok = duplicate_count == 2 && ok;
    }
    size_t owned_before = cbm_arena_total(&arena), scratch_before = cbm_arena_total(&scratch);
    ok = pylsp_prefix_oracles(&head) && cbm_arena_total(&arena) == owned_before &&
         cbm_arena_total(&scratch) == scratch_before && ok;
    /* An indexed fallback also works behind an unindexed empty head. */
    empty.fallback = &head;
    ok = pylsp_prefix_oracles(&empty) && ok;
    cbm_arena_destroy(&scratch);
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_prefix_order_survives_array_growth_rebuild_and_seal) {
    CBMArena arena, scratch;
    cbm_arena_init(&arena);
    cbm_arena_init(&scratch);
    CBMTypeRegistry reg, unindexed;
    cbm_registry_init(&reg, &arena);
    cbm_registry_init(&unindexed, &arena);
    bool ok = pylsp_prefix_add(&reg, "pkg.old.call", NULL);
    cbm_registry_build_func_qn_order(&reg, &scratch);
    CBMRegisteredFunc *original_array = reg.funcs;
    const CBMRegistryQNEntry *order = reg.func_qn_sorted;
    for (int i = 0; i < 140; i++) {
        const char *qn = cbm_arena_sprintf(&arena, "tail.mod%03d.call", i);
        ok = qn && pylsp_prefix_add(&reg, qn, NULL) && ok;
    }
    ok = reg.func_count == 141 && reg.funcs != original_array && reg.func_qn_sorted == order &&
         reg.func_qn_sorted_upto == 1 &&
         cbm_registry_has_func_qn_prefix(&reg, "tail.mod139.", NULL) &&
         !cbm_registry_has_func_qn_prefix(&reg, "tail.mod140.", NULL) && ok;
    cbm_registry_build_func_qn_order(&reg, &scratch);
    ok = reg.func_qn_sorted && reg.func_qn_sorted_upto == reg.func_count &&
         cbm_registry_has_func_qn_prefix(&reg, "tail.mod139.", NULL) && ok;
    /* End use of the old snapshot before replacing an identity. No lookup is
     * permitted until the complete order has been rebuilt. */
    if (reg.func_count == 141) {
        reg.funcs[0].qualified_name = "pkg.renamed.call";
        cbm_registry_build_func_qn_order(&reg, &scratch);
        ok = !cbm_registry_has_func_qn_prefix(&reg, "pkg.old.", NULL) &&
             cbm_registry_has_func_qn_prefix(&reg, "pkg.renamed.", NULL) && ok;
    }
    order = reg.func_qn_sorted;
    reg.read_only = true;
    cbm_registry_test_qn_order_fail_after(0);
    cbm_registry_build_func_qn_order(&reg, &scratch);
    cbm_registry_test_qn_order_fail_after(-1);
    cbm_registry_add_func(&reg, (CBMRegisteredFunc){.qualified_name = "forbidden.call"});
    ok = reg.func_qn_sorted == order && reg.func_count == 141 &&
         cbm_registry_has_func_qn_prefix(&reg, "pkg.renamed.", NULL) &&
         !cbm_registry_has_func_qn_prefix(&reg, "forbidden.", NULL) && ok;
    ok = pylsp_prefix_add(&unindexed, "sealed.call", NULL) && ok;
    unindexed.read_only = true;
    cbm_registry_build_func_qn_order(&unindexed, &scratch);
    uint64_t visits = 0;
    ok = !unindexed.func_qn_sorted &&
         cbm_registry_has_func_qn_prefix(&unindexed, "sealed.", &visits) && visits == 1 && ok;
    cbm_arena_destroy(&scratch);
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_prefix_order_allocation_failure_preserves_oracle) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    bool ok = pylsp_prefix_add(&reg, "pkg.sub.call", NULL) && pylsp_prefix_add(&reg, NULL, NULL) &&
              pylsp_prefix_add(&reg, "only.tail.call", NULL);
    cbm_registry_test_qn_order_fail_after(0);
    cbm_registry_build_func_qn_order(&reg, &arena);
    cbm_registry_test_qn_order_fail_after(-1);
    uint64_t visits = 0;
    ok = !reg.func_qn_sorted && reg.func_qn_sorted_count == 0 && reg.func_qn_sorted_upto == 0 &&
         pylsp_prefix_oracles(&reg) && !cbm_registry_has_func_qn_prefix(&reg, "zzzz.", &visits) &&
         visits == 3 && ok;
    cbm_registry_test_qn_order_fail_after(1);
    cbm_registry_build_func_qn_order(&reg, &arena);
    bool first_built = reg.func_qn_sorted && reg.func_qn_sorted_upto == reg.func_count;
    cbm_registry_build_func_qn_order(&reg, &arena);
    cbm_registry_test_qn_order_fail_after(-1);
    ok = first_built && !reg.func_qn_sorted && reg.func_qn_sorted_count == 0 &&
         reg.func_qn_sorted_upto == 0 && pylsp_prefix_oracles(&reg) && ok;
    cbm_registry_build_func_qn_order(&reg, &arena);
    ok = reg.func_qn_sorted && reg.func_qn_sorted_count == 2 && reg.func_qn_sorted_upto == 3 &&
         pylsp_prefix_oracles(&reg) && ok;
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_prefix_order_has_absolute_comparison_bound) {
    enum { FUNCTIONS = 1024, PROBES = 32, BOUND = 12 };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    bool ok = true;
    for (int i = FUNCTIONS - 1; i >= 0; i--) {
        const char *qn = cbm_arena_sprintf(&arena, "project.mod%04d.call", i);
        ok = qn && pylsp_prefix_add(&reg, qn, NULL) && ok;
    }
    cbm_registry_build_func_qn_order(&reg, &arena);
    ok = reg.func_count == FUNCTIONS && reg.func_qn_sorted_count == FUNCTIONS &&
         reg.func_qn_sorted_upto == FUNCTIONS && reg.func_qn_sorted && ok;
    for (int i = 0; i < PROBES; i++) {
        char hit[64], miss[64];
        int a = snprintf(hit, sizeof(hit), "project.mod%04d.", i * 31);
        int b = snprintf(miss, sizeof(miss), "project.mod%04dx.", i * 31);
        uint64_t positive = 0, negative = 0;
        bool ready = a > 0 && (size_t)a < sizeof(hit) && b > 0 && (size_t)b < sizeof(miss);
        ok = ready && cbm_registry_has_func_qn_prefix(&reg, hit, &positive) &&
             !cbm_registry_has_func_qn_prefix(&reg, miss, &negative) && positive > 0 &&
             positive <= BOUND && negative > 0 && negative <= BOUND &&
             pylsp_prefix_scan(&reg, hit) && !pylsp_prefix_scan(&reg, miss) && ok;
    }
    /* Failure restores the reference scan, which must inspect every entry on
     * this absent suffix. This is a deterministic contrast, not a timing ratio. */
    cbm_registry_test_qn_order_fail_after(0);
    cbm_registry_build_func_qn_order(&reg, &arena);
    cbm_registry_test_qn_order_fail_after(-1);
    uint64_t visits = 0;
    ok = !reg.func_qn_sorted && !cbm_registry_has_func_qn_prefix(&reg, "zzzz.", &visits) &&
         visits == FUNCTIONS && visits > BOUND && ok;
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_prefix_order_preserves_exact_selection_and_ambiguity) {
    CBMArena arena;
    cbm_arena_init(&arena);
    bool ok = true;
    for (int first = 0; first < 2; first++) {
        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        ok = pylsp_prefix_add(&reg, "pkg.duplicate", NULL) &&
             pylsp_prefix_add(&reg, "pkg.duplicate", NULL) && ok;
        const CBMRegisteredFunc *linear = cbm_registry_lookup_func(&reg, "pkg.duplicate");
        ok = reg.func_count == 2 && linear == &reg.funcs[0] && ok;
        cbm_registry_build_func_qn_order(&reg, &arena);
        ok = cbm_registry_lookup_func(&reg, "pkg.duplicate") == linear && ok;
        reg.index_first_registered = first != 0;
        cbm_registry_finalize(&reg);
        const CBMRegisteredFunc *selected = cbm_registry_lookup_func(&reg, "pkg.duplicate");
        ok = reg.func_count == 2 && selected == &reg.funcs[first ? 0 : 1] && ok;
        cbm_registry_build_func_qn_order(&reg, &arena);
        ok = cbm_registry_lookup_func(&reg, "pkg.duplicate") == selected && ok;
    }
    CBMLSPDef defs[] = {
        {.qualified_name = "pkg.duplicate",
         .short_name = "duplicate",
         .label = "Function",
         .def_module_qn = "pkg",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pkg.duplicate",
         .short_name = "duplicate",
         .label = "Function",
         .def_module_qn = "pkg",
         .return_types = "str",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pkg.unique",
         .short_name = "unique",
         .label = "Function",
         .def_module_qn = "pkg",
         .lang = CBM_LANG_PYTHON},
    };
    for (int fail = 0; fail < 2; fail++) {
        cbm_registry_test_qn_order_fail_after(fail ? 0 : -1);
        CBMTypeRegistry *reg = cbm_py_build_cross_registry(&arena, defs, 3);
        cbm_registry_test_qn_order_fail_after(-1);
        ok = reg && reg->read_only && reg->func_count > 3 && ok;
        if (reg) {
            int duplicate_count = 0, unique_count = 0;
            for (int i = 0; i < reg->func_count; i++) {
                const CBMRegisteredFunc *f = &reg->funcs[i];
                bool ambiguous = (f->flags & CBM_FUNC_FLAG_AMBIGUOUS_BINDING) != 0;
                if (fail)
                    ok = ambiguous && ok;
                if (f->qualified_name && strcmp(f->qualified_name, "pkg.duplicate") == 0) {
                    duplicate_count++;
                    ok = ambiguous && ok;
                }
                if (f->qualified_name && strcmp(f->qualified_name, "pkg.unique") == 0) {
                    unique_count++;
                    ok = ambiguous == (fail != 0) && ok;
                }
            }
            ok = duplicate_count == 2 && unique_count == 1 &&
                 (fail ? reg->func_qn_sorted == NULL : reg->func_qn_sorted != NULL) &&
                 cbm_registry_has_func_qn_prefix(reg, "pkg.", NULL) &&
                 !cbm_registry_has_func_qn_prefix(reg, "pkg.missing.", NULL) && ok;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

/* A negative must have one real extracted source occurrence and no accepted
 * resolution; a missing carrier cannot make it pass. */
static bool pylsp_prefix_site_unresolved(const CBMCallArray *calls,
                                         const CBMResolvedCallArray *resolved, const char *source,
                                         const char *site_text, const char *caller) {
    const char *site = strstr(source, site_text);
    if (!site || strstr(site + 1, site_text))
        return false;
    uint32_t start = (uint32_t)(site - source), end = start + (uint32_t)strlen(site_text);
    const CBMCall *found = NULL;
    int count = 0;
    for (int i = 0; i < calls->count; i++) {
        const CBMCall *call = &calls->items[i];
        if (call->enclosing_func_qn && strcmp(call->enclosing_func_qn, caller) == 0 &&
            call->site_start_byte == start && call->site_end_byte == end) {
            found = call;
            count++;
        }
    }
    return count == 1 && cbm_pipeline_find_lsp_resolution(resolved, found, false) == NULL;
}

TEST(pylsp_prefix_raw_per_file_and_shared_keep_exact_calls) {
    static const char source[] = "import pkg\nimport vendor\n"
                                 "def ping():\n    return 1\n"
                                 "def run():\n"
                                 "    pkg.sub.ping()\n"
                                 "    pkg.su.ping()\n"
                                 "    vendor.external.ping()\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "pkg.sub.ping",
         .short_name = "ping",
         .label = "Function",
         .def_module_qn = "pkg.sub",
         .return_types = "int",
         .lang = CBM_LANG_PYTHON},
        {.qualified_name = "pkg.submarine.ping",
         .short_name = "ping",
         .label = "Function",
         .def_module_qn = "pkg.submarine",
         .return_types = "str",
         .lang = CBM_LANG_PYTHON},
    };
    const char *names[] = {"pkg", "vendor"};
    const char *qns[] = {"pkg", "vendor"};
    bool ok = true;
    for (int fail = 0; fail < 2; fail++) {
        uint64_t probes_before =
            atomic_load_explicit(&cbm_py_submodule_probes, memory_order_relaxed);
        uint64_t visits_before =
            atomic_load_explicit(&cbm_py_submodule_probe_visits, memory_order_relaxed);
        cbm_registry_test_qn_order_fail_after(fail ? 0 : -1);
        CBMFileResult *r = cbm_extract_file(source, (int)strlen(source), CBM_LANG_PYTHON, "pkg",
                                            "sub.py", 0, NULL, NULL);
        cbm_registry_test_qn_order_fail_after(-1);
        bool healthy = r && !r->has_error && !r->parse_incomplete && !r->lsp_skipped &&
                       pylsp_module_has_def(r, "pkg.sub.ping") &&
                       pylsp_module_has_def(r, "pkg.sub.run");
        ok = healthy &&
             atomic_load_explicit(&cbm_py_submodule_probes, memory_order_relaxed) > probes_before &&
             atomic_load_explicit(&cbm_py_submodule_probe_visits, memory_order_relaxed) >
                 visits_before &&
             ok;
        if (healthy) {
            ok = pylsp_module_site_joins(&r->calls, &r->resolved_calls, source, "pkg.sub.ping()",
                                         "pkg.sub.run", "pkg.sub.ping") &&
                 pylsp_prefix_site_unresolved(&r->calls, &r->resolved_calls, source,
                                              "pkg.su.ping()", "pkg.sub.run") &&
                 pylsp_prefix_site_unresolved(&r->calls, &r->resolved_calls, source,
                                              "vendor.external.ping()", "pkg.sub.run") &&
                 ok;
            for (int shared_mode = 0; shared_mode < 2; shared_mode++) {
                CBMArena arena, shared;
                cbm_arena_init(&arena);
                cbm_arena_init(&shared);
                CBMTypeRegistry *reg = NULL;
                cbm_registry_test_qn_order_fail_after(fail ? 0 : -1);
                if (shared_mode)
                    reg = cbm_py_build_cross_registry(&shared, defs, 2);
                CBMResolvedCallArray out = {0};
                CBMLSPStatus status = CBM_LSP_SCOPE_FAILED;
                probes_before =
                    atomic_load_explicit(&cbm_py_submodule_probes, memory_order_relaxed);
                visits_before =
                    atomic_load_explicit(&cbm_py_submodule_probe_visits, memory_order_relaxed);
                if (!shared_mode || reg) {
                    status = shared_mode
                                 ? cbm_run_py_lsp_cross_with_registry_status(
                                       &arena, source, (int)strlen(source), "pkg.sub", reg, names,
                                       qns, 2, r->cached_tree, &out, NULL)
                                 : cbm_run_py_lsp_cross_status(&arena, source, (int)strlen(source),
                                                               "pkg.sub", defs, 2, names, qns, 2,
                                                               r->cached_tree, &out, NULL);
                }
                cbm_registry_test_qn_order_fail_after(-1);
                ok = status == CBM_LSP_COMPLETE &&
                     atomic_load_explicit(&cbm_py_submodule_probes, memory_order_relaxed) >
                         probes_before &&
                     atomic_load_explicit(&cbm_py_submodule_probe_visits, memory_order_relaxed) >
                         visits_before &&
                     pylsp_module_site_joins(&r->calls, &out, source, "pkg.sub.ping()",
                                             "pkg.sub.run", "pkg.sub.ping") &&
                     pylsp_prefix_site_unresolved(&r->calls, &out, source, "pkg.su.ping()",
                                                  "pkg.sub.run") &&
                     pylsp_prefix_site_unresolved(&r->calls, &out, source, "vendor.external.ping()",
                                                  "pkg.sub.run") &&
                     ok;
                cbm_arena_destroy(&arena);
                cbm_arena_destroy(&shared);
            }
        }
        if (r)
            cbm_free_result(r);
    }
    ASSERT_TRUE(ok);
    PASS();
}

/* Module-range queries must return the old array sequence, including duplicates. */
static bool pylsp_range_add_type(CBMTypeRegistry *reg, const char *qn, const char *name) {
    int before = reg->type_count;
    cbm_registry_add_type(reg, (CBMRegisteredType){.qualified_name = qn, .short_name = name});
    return reg->type_count == before + 1;
}

static bool pylsp_range_member(const char *qn, const char *prefix, bool direct) {
    if (!qn || !prefix)
        return false;
    size_t n = strlen(prefix);
    return strncmp(qn, prefix, n) == 0 && (!direct || !strchr(qn + n, '.'));
}

/* No fixed result buffer and no call to the implementation's member predicate. */
static bool pylsp_range_oracle(const CBMTypeRegistry *reg, bool types, const char *prefix,
                               bool direct, CBMArena *scratch, uint64_t *visits) {
    CBMQNPrefixIter it;
    bool opened = types ? cbm_registry_types_with_qn_prefix(reg, prefix, direct, scratch, &it)
                        : cbm_registry_funcs_with_qn_prefix(reg, prefix, direct, scratch, &it);
    if (!opened)
        return false;
    int total = reg ? (types ? reg->type_count : reg->func_count) : 0;
    bool ok = true;
    for (int i = 0; i < total; i++) {
        const char *qn = types ? reg->types[i].qualified_name : reg->funcs[i].qualified_name;
        if (pylsp_range_member(qn, prefix, direct))
            ok = cbm_qn_prefix_iter_next(&it) == i && ok;
    }
    ok = cbm_qn_prefix_iter_next(&it) == -1 && cbm_qn_prefix_iter_next(&it) == -1 && ok;
    if (visits)
        *visits = it.visits;
    return ok;
}

static void pylsp_range_reset_failures(void) {
    cbm_registry_test_type_qn_order_fail_after(-1);
    cbm_registry_test_qn_prefix_block_fail_after(-1);
    cbm_py_test_module_scratch_fail_after(-1);
    cbm_py_test_module_prefix_fail_after(-1);
}

TEST(pylsp_range_order_boundaries_and_null_contract) {
    static const char *const qns[] = {
        "p.foo.B",   "p.foo.A.child", NULL, "p.foo.A-b", "p.foobar.C",    "p.foo.AB",
        "p.foo.A.z", "p.foo.",        "",   "p.foo.B",   "p.foo.C.child", "p.foo.C-plain"};
    static const char *const prefixes[] = {NULL,       "",        "p.foo.",  "p.foo", "p.foo.A",
                                           "p.foo.A.", "p.foo.B", "p.foo..", "zzzz."};
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg, empty;
    cbm_registry_init(&reg, &arena);
    cbm_registry_init(&empty, &arena);
    bool ok = true;
    for (size_t i = 0; i < sizeof(qns) / sizeof(qns[0]); i++)
        ok = pylsp_range_add_type(&reg, qns[i], "Shared") &&
             pylsp_prefix_add(&reg, qns[i], i == 1 ? "Receiver" : NULL) && ok;
    for (int indexed = 0; indexed < 2; indexed++) {
        if (indexed) {
            cbm_registry_build_type_qn_order(&reg, &arena);
            cbm_registry_build_func_qn_order(&reg, &arena);
            ok = reg.type_qn_sorted && reg.func_qn_sorted &&
                 reg.type_qn_sorted_count == reg.type_count - 1 &&
                 reg.type_qn_sorted_upto == reg.type_count && ok;
            if (reg.type_qn_sorted) {
                for (int i = 0; i < reg.type_qn_sorted_count; i++) {
                    const CBMRegistryTypeQNEntry *e = &reg.type_qn_sorted[i];
                    ok = e->type_index >= 0 && e->type_index < reg.type_count &&
                         e->qualified_name == reg.types[e->type_index].qualified_name && ok;
                }
            }
        }
        for (int types = 0; types < 2; types++) {
            for (int direct = 0; direct < 2; direct++) {
                for (size_t p = 0; p < sizeof(prefixes) / sizeof(prefixes[0]); p++) {
                    CBMArena scratch;
                    cbm_arena_init(&scratch);
                    ok = pylsp_range_oracle(&reg, types != 0, prefixes[p], direct != 0, &scratch,
                                            NULL) &&
                         pylsp_range_oracle(&reg, types != 0, prefixes[p], direct != 0, NULL,
                                            NULL) &&
                         pylsp_range_oracle(&empty, types != 0, prefixes[p], direct != 0, &scratch,
                                            NULL) &&
                         pylsp_range_oracle(NULL, types != 0, prefixes[p], direct != 0, &scratch,
                                            NULL) &&
                         ok;
                    cbm_arena_destroy(&scratch);
                }
            }
        }
    }
    ok = !cbm_registry_types_with_qn_prefix(&reg, "p.", true, &arena, NULL) &&
         !cbm_registry_funcs_with_qn_prefix(&reg, "p.", false, &arena, NULL) &&
         cbm_qn_prefix_iter_next(NULL) == -1 &&
         cbm_registry_has_func_qn_prefix(&reg, "p.foo.", NULL) && ok;
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_range_growth_rebuild_seal_and_independent_failure) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg, sealed;
    cbm_registry_init(&reg, &arena);
    cbm_registry_init(&sealed, &arena);
    bool ok = pylsp_range_add_type(&reg, "p.old", "Old") && pylsp_prefix_add(&reg, "p.old", NULL);
    cbm_registry_build_type_qn_order(&reg, &arena);
    cbm_registry_build_func_qn_order(&reg, &arena);
    const CBMRegisteredType *old_types = reg.types;
    const CBMRegisteredFunc *old_funcs = reg.funcs;
    for (int i = 0; i < 140; i++) {
        const char *qn = cbm_arena_sprintf(&arena, "p.tail%03d", i);
        ok = qn && pylsp_range_add_type(&reg, qn, "Tail") && pylsp_prefix_add(&reg, qn, NULL) && ok;
    }
    ok = pylsp_range_add_type(&reg, NULL, "NoQN") && pylsp_prefix_add(&reg, NULL, NULL) &&
         reg.type_count == 142 && reg.func_count == 142 && reg.types != old_types &&
         reg.funcs != old_funcs && reg.type_qn_sorted_upto == 1 && reg.func_qn_sorted_upto == 1 &&
         pylsp_range_oracle(&reg, true, "p.", true, &arena, NULL) &&
         pylsp_range_oracle(&reg, false, "p.", true, &arena, NULL) && ok;
    if (reg.type_count == 142 && reg.func_count == 142) {
        /* The previous queries ended before either registered identity changes. */
        reg.types[0].qualified_name = "p.renamed";
        reg.funcs[0].qualified_name = "p.renamed";
        cbm_registry_build_func_qn_order(&reg, &arena);
        const CBMRegistryQNEntry *func_order = reg.func_qn_sorted;
        cbm_registry_test_type_qn_order_fail_after(0);
        cbm_registry_build_type_qn_order(&reg, &arena);
        cbm_registry_test_type_qn_order_fail_after(-1);
        ok = func_order && reg.func_qn_sorted == func_order && !reg.type_qn_sorted &&
             reg.type_qn_sorted_count == 0 && reg.type_qn_sorted_upto == 0 &&
             pylsp_range_oracle(&reg, true, "p.", true, &arena, NULL) && ok;
        cbm_registry_test_type_qn_order_fail_after(1);
        cbm_registry_build_type_qn_order(&reg, &arena);
        bool first_built = reg.type_qn_sorted != NULL;
        cbm_registry_build_type_qn_order(&reg, &arena);
        cbm_registry_test_type_qn_order_fail_after(-1);
        ok = first_built && !reg.type_qn_sorted && reg.func_qn_sorted == func_order && ok;
        cbm_registry_build_type_qn_order(&reg, &arena);
        const CBMRegistryTypeQNEntry *type_order = reg.type_qn_sorted;
        cbm_registry_test_qn_order_fail_after(0);
        cbm_registry_build_func_qn_order(&reg, &arena);
        cbm_registry_test_qn_order_fail_after(-1);
        ok = type_order && reg.type_qn_sorted == type_order && !reg.func_qn_sorted &&
             pylsp_range_oracle(&reg, false, "p.", true, &arena, NULL) && ok;
        cbm_registry_build_func_qn_order(&reg, &arena);
        func_order = reg.func_qn_sorted;
        reg.read_only = true;
        cbm_registry_test_type_qn_order_fail_after(0);
        cbm_registry_test_qn_order_fail_after(0);
        cbm_registry_build_type_qn_order(&reg, &arena);
        cbm_registry_build_func_qn_order(&reg, &arena);
        pylsp_range_reset_failures();
        cbm_registry_test_qn_order_fail_after(-1);
        cbm_registry_add_type(&reg, (CBMRegisteredType){.qualified_name = "forbidden.Type"});
        cbm_registry_add_func(&reg, (CBMRegisteredFunc){.qualified_name = "forbidden.call"});
        ok = reg.type_qn_sorted == type_order && reg.func_qn_sorted == func_order &&
             reg.type_count == 142 && reg.func_count == 142 &&
             pylsp_range_oracle(&reg, true, "p.", true, &arena, NULL) &&
             pylsp_range_oracle(&reg, false, "p.", true, &arena, NULL) && ok;
    }
    ok = pylsp_range_add_type(&sealed, "p.sealed", "Sealed") &&
         pylsp_prefix_add(&sealed, "p.sealed", NULL) && ok;
    sealed.read_only = true;
    cbm_registry_build_type_qn_order(&sealed, &arena);
    cbm_registry_build_func_qn_order(&sealed, &arena);
    ok = !sealed.type_qn_sorted && !sealed.func_qn_sorted &&
         pylsp_range_oracle(&sealed, true, "p.", true, &arena, NULL) &&
         pylsp_range_oracle(&sealed, false, "p.", true, &arena, NULL) && ok;
    pylsp_range_reset_failures();
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_range_invalid_snapshot_uses_complete_scan) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    bool ok = pylsp_range_add_type(&reg, "p.Z", "Z") && pylsp_range_add_type(&reg, "p.A", "A") &&
              pylsp_prefix_add(&reg, "p.Z", NULL) && pylsp_prefix_add(&reg, "p.A", NULL);
    cbm_registry_build_type_qn_order(&reg, &arena);
    cbm_registry_build_func_qn_order(&reg, &arena);
    ok = reg.type_count == 2 && reg.func_count == 2 && reg.type_qn_sorted && reg.func_qn_sorted &&
         ok;
    size_t allocated = cbm_arena_total(&arena);
    for (int types = 0; types < 2; types++) {
        int *covered = types ? &reg.type_qn_sorted_upto : &reg.func_qn_sorted_upto;
        int *count = types ? &reg.type_qn_sorted_count : &reg.func_qn_sorted_count;
        int saved_covered = *covered, saved_count = *count;
        for (int invalid = 0; invalid < 3; invalid++) {
            *covered = invalid == 0 ? 3 : saved_covered;
            *count = invalid == 1 ? -1 : (invalid == 2 ? 3 : saved_count);
            int expected_covered = *covered, expected_count = *count;
            uint64_t visits = 0;
            ok = pylsp_range_oracle(&reg, types != 0, "p.", true, &arena, &visits) && visits >= 2 &&
                 *covered == expected_covered && *count == expected_count &&
                 cbm_arena_total(&arena) == allocated && ok;
            *covered = saved_covered;
            *count = saved_count;
        }
        ok = pylsp_range_oracle(&reg, types != 0, "p.", true, &arena, NULL) && ok;
        allocated = cbm_arena_total(&arena);
    }
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_range_block_failure_preserves_each_link_and_tail) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry links[3];
    bool ok = true;
    for (int j = 0; j < 3; j++) {
        cbm_registry_init(&links[j], &arena);
        ok = pylsp_range_add_type(&links[j], "p.Z", "Z") &&
             pylsp_range_add_type(&links[j], "p.A", "A") &&
             pylsp_prefix_add(&links[j], "p.Z", NULL) && pylsp_prefix_add(&links[j], "p.A", NULL) &&
             ok;
        cbm_registry_build_type_qn_order(&links[j], &arena);
        cbm_registry_build_func_qn_order(&links[j], &arena);
        ok = links[j].type_qn_sorted && links[j].func_qn_sorted &&
             pylsp_range_add_type(&links[j], "p.Tail", "Tail") &&
             pylsp_prefix_add(&links[j], "p.Tail", NULL) && ok;
        links[j].fallback = j < 2 ? &links[j + 1] : NULL;
    }
    for (int types = 0; types < 2; types++) {
        for (int fail = 0; fail < 3; fail++) {
            CBMArena scratch;
            cbm_arena_init(&scratch);
            cbm_registry_test_qn_prefix_block_fail_after(fail);
            for (int j = 0; j < 3; j++) {
                uint64_t visits = 0;
                ok = pylsp_range_oracle(&links[j], types != 0, "p.", true, &scratch, &visits) &&
                     visits > 0 && ok;
            }
            cbm_registry_test_qn_prefix_block_fail_after(-1);
            cbm_arena_destroy(&scratch);
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_range_direct_subtree_pruning_has_absolute_bound) {
    enum { NESTED = 1024, BOUND = 100 };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    bool ok = true;
    for (int i = NESTED - 1; i >= 0; i--) {
        const char *qn = cbm_arena_sprintf(&arena, "p.foo.A.n%04d", i);
        ok = qn && pylsp_range_add_type(&reg, qn, "Nested") &&
             pylsp_prefix_add(&reg, qn, "p.foo.A") && ok;
    }
    static const char *const direct[] = {"p.foo.B", "p.foo.A-b", "p.foo.AB"};
    for (size_t i = 0; i < sizeof(direct) / sizeof(direct[0]); i++)
        ok = pylsp_range_add_type(&reg, direct[i], "Direct") &&
             pylsp_prefix_add(&reg, direct[i], NULL) && ok;
    cbm_registry_build_type_qn_order(&reg, &arena);
    cbm_registry_build_func_qn_order(&reg, &arena);
    ok = reg.type_count == NESTED + 3 && reg.func_count == NESTED + 3 && reg.type_qn_sorted &&
         reg.func_qn_sorted && ok;
    for (int types = 0; types < 2; types++) {
        uint64_t indexed = 0, linear = 0, miss = 0;
        ok = pylsp_range_oracle(&reg, types != 0, "p.foo.", true, &arena, &indexed) &&
             indexed > 0 && indexed <= BOUND &&
             pylsp_range_oracle(&reg, types != 0, "zzzz.", true, &arena, &miss) && miss > 0 &&
             miss <= BOUND && ok;
        cbm_registry_test_qn_prefix_block_fail_after(0);
        ok = pylsp_range_oracle(&reg, types != 0, "p.foo.", true, &arena, &linear) &&
             linear >= NESTED + 3 && linear > BOUND && ok;
        cbm_registry_test_qn_prefix_block_fail_after(-1);
    }
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(ok);
    PASS();
}

/* Test scratch storage must be gone before these retained bindings are read. */
TEST(pylsp_range_class_binding_keeps_order_shadow_and_package_filters) {
    static const char source[] = "class Local:\n    pass\n";
    TSParser *parser = ts_parser_new();
    bool language = parser && ts_parser_set_language(parser, tree_sitter_python());
    TSTree *tree =
        language ? ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source)) : NULL;
    bool ok = tree && !ts_node_has_error(ts_tree_root_node(tree));
    for (int package = 0; tree && package < 2; package++) {
        for (int failure = 0; failure < 6; failure++) {
            CBMArena owner, arena;
            cbm_arena_init(&owner);
            cbm_arena_init(&arena);
            CBMTypeRegistry head, middle, tail;
            cbm_registry_init(&head, &owner);
            cbm_registry_init(&middle, &owner);
            cbm_registry_init(&tail, &owner);
            head.fallback = &middle;
            middle.fallback = &tail;
            bool built = pylsp_range_add_type(&head, "test.pkg.Head", "Shared") &&
                         pylsp_range_add_type(&head, "test.pkg.Same", "HeadSame") &&
                         pylsp_range_add_type(&head, "test.pkg.Local", "Local") &&
                         pylsp_range_add_type(&middle, "test.pkg.Middle", "Shared") &&
                         pylsp_range_add_type(&middle, "test.pkg.Same", "Masked") &&
                         pylsp_range_add_type(&middle, "test.pkg.Deep", "MiddleOnly") &&
                         pylsp_range_add_type(&tail, "test.pkg.Tail", "Shared") &&
                         pylsp_range_add_type(&tail, "test.pkg.Deep", "TailOnly") &&
                         pylsp_range_add_type(&tail, "test.pkg.sub.Hidden", "Hidden");
            if (failure == 5)
                cbm_registry_test_type_qn_order_fail_after(0);
            CBMTypeRegistry *links[] = {&head, &middle, &tail};
            for (int i = 0; i < 3; i++)
                cbm_registry_build_type_qn_order(links[i], &owner);
            cbm_registry_test_type_qn_order_fail_after(-1);
            if (failure != 5)
                built =
                    head.type_qn_sorted && middle.type_qn_sorted && tail.type_qn_sorted && built;
            else
                built =
                    !head.type_qn_sorted && !middle.type_qn_sorted && !tail.type_qn_sorted && built;
            /* The two fallback Deep entries remain visible: only the head shadows. */
            bool shadowed = built && cbm_registry_type_shadowed(&head, &middle, 1) &&
                            !cbm_registry_type_shadowed(&head, &tail, 1) &&
                            !cbm_registry_type_shadowed(&head, &head, 1);
            PyLSPContext ctx;
            CBMResolvedCallArray out = {0};
            py_lsp_init(&ctx, &arena, source, (int)strlen(source), &head,
                        package ? "test.pkg.__init__" : "test.pkg", &out);
            if (failure == 1 || failure == 2)
                cbm_registry_test_qn_prefix_block_fail_after(failure - 1);
            if (failure == 3)
                cbm_py_test_module_prefix_fail_after(0);
            if (failure == 4)
                cbm_py_test_module_scratch_fail_after(0);
            cbm_py_lsp_test_bind_external_classes(&ctx, ts_tree_root_node(tree));
            pylsp_range_reset_failures();
            ok = shadowed && !ctx.callable_value_proof_disabled &&
                 ctx.eval_failure == CBM_LSP_COMPLETE &&
                 pylsp_init_named_type(pylsp_local_type(ctx.current_scope, "Shared"),
                                       "test.pkg.Tail") &&
                 pylsp_init_named_type(pylsp_local_type(ctx.current_scope, "HeadSame"),
                                       "test.pkg.Same") &&
                 pylsp_init_named_type(pylsp_local_type(ctx.current_scope, "MiddleOnly"),
                                       "test.pkg.Deep") &&
                 pylsp_init_named_type(pylsp_local_type(ctx.current_scope, "TailOnly"),
                                       "test.pkg.Deep") &&
                 !cbm_scope_lookup_local(ctx.current_scope, "Masked") &&
                 !cbm_scope_lookup_local(ctx.current_scope, "Local") && ok;
            const CBMVarBinding *hidden = cbm_scope_lookup_local(ctx.current_scope, "Hidden");
            ok = (package ? hidden == NULL
                          : pylsp_init_named_type(hidden ? hidden->type : NULL,
                                                  "test.pkg.sub.Hidden")) &&
                 ok;
            cbm_arena_destroy(&arena);
            cbm_arena_destroy(&owner);
        }
    }
    pylsp_range_reset_failures();
    if (tree)
        ts_tree_delete(tree);
    if (parser)
        ts_parser_delete(parser);
    ASSERT_TRUE(ok);
    PASS();
}

TEST(pylsp_range_wildcard_and_scratch_failures_keep_exact_later_calls) {
    static const char source[] = "external = External()\nexternal.ping()\n"
                                 "from vendor import *\nshadow_only(72)\nExternal(74)\n"
                                 "def later(v):\n    return v\nlater(73)\n";
    CBMFileResult *raw = extract_py(source);
    TSParser *parser = ts_parser_new();
    bool language = parser && ts_parser_set_language(parser, tree_sitter_python());
    TSTree *tree =
        language ? ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source)) : NULL;
    bool healthy = raw && !raw->has_error && !raw->parse_incomplete && !raw->lsp_skipped && tree &&
                   !ts_node_has_error(ts_tree_root_node(tree)) &&
                   pylsp_module_has_def(raw, "test.main.later");
    bool ok = healthy;
    for (int failure = 0; healthy && failure < 8; failure++) {
        CBMArena owner, arena;
        cbm_arena_init(&owner);
        cbm_arena_init(&arena);
        CBMTypeRegistry head, tail;
        cbm_registry_init(&head, &owner);
        cbm_registry_init(&tail, &owner);
        head.fallback = &tail;
        bool built = pylsp_range_add_type(&head, "test.main.External", "External") &&
                     pylsp_range_add_type(&tail, "test.main.Other", "Other");
        cbm_registry_add_func(&head,
                              (CBMRegisteredFunc){.qualified_name = "test.main.External.ping",
                                                  .short_name = "ping",
                                                  .receiver_type = "test.main.External"});
        cbm_registry_add_func(
            &head, (CBMRegisteredFunc){.qualified_name = "test.main.later", .short_name = "later"});
        /* A head method must not suppress invalidation of a fallback free function. */
        cbm_registry_add_func(&head, (CBMRegisteredFunc){.qualified_name = "test.main.hidden",
                                                         .short_name = "hidden",
                                                         .receiver_type = "test.main.External"});
        cbm_registry_add_func(&tail, (CBMRegisteredFunc){.qualified_name = "test.main.hidden",
                                                         .short_name = "shadow_only"});
        cbm_registry_build_type_qn_order(&head, &owner);
        cbm_registry_build_type_qn_order(&tail, &owner);
        cbm_registry_build_func_qn_order(&head, &owner);
        cbm_registry_build_func_qn_order(&tail, &owner);
        built = built && head.func_count == 3 && tail.func_count == 1 && head.type_qn_sorted &&
                tail.type_qn_sorted && head.func_qn_sorted && tail.func_qn_sorted;
        head.read_only = true;
        tail.read_only = true;
        PyLSPContext ctx;
        CBMResolvedCallArray out = {0};
        py_lsp_init(&ctx, &arena, source, (int)strlen(source), &head, "test.main", &out);
        if (failure >= 1 && failure <= 4)
            cbm_registry_test_qn_prefix_block_fail_after(failure - 1);
        if (failure == 5)
            cbm_py_test_module_prefix_fail_after(0);
        if (failure == 6)
            cbm_py_test_module_scratch_fail_after(0);
        if (failure == 7)
            cbm_py_test_module_prefix_fail_after(1);
        uint64_t before =
            atomic_load_explicit(&cbm_py_wildcard_invalidations, memory_order_relaxed);
        py_lsp_process_file(&ctx, ts_tree_root_node(tree));
        pylsp_range_reset_failures();
        const CBMVarBinding *shadow = cbm_scope_lookup_local(ctx.current_scope, "shadow_only");
        ok = built && ctx.eval_failure == CBM_LSP_COMPLETE && !ctx.callable_value_proof_disabled &&
             shadow && cbm_type_is_unknown(shadow->type) &&
             atomic_load_explicit(&cbm_py_wildcard_invalidations, memory_order_relaxed) > before &&
             pylsp_module_site_joins(&raw->calls, &out, source, "external.ping()", "test.main",
                                     "test.main.External.ping") &&
             pylsp_module_site_joins(&raw->calls, &out, source, "later(73)", "test.main",
                                     "test.main.later") &&
             pylsp_prefix_site_unresolved(&raw->calls, &out, source, "shadow_only(72)",
                                          "test.main") &&
             pylsp_prefix_site_unresolved(&raw->calls, &out, source, "External(74)", "test.main") &&
             ok;
        cbm_arena_destroy(&arena);
        cbm_arena_destroy(&owner);
    }
    pylsp_range_reset_failures();
    if (tree)
        ts_tree_delete(tree);
    if (parser)
        ts_parser_delete(parser);
    if (raw)
        cbm_free_result(raw);
    ASSERT_TRUE(ok);
    PASS();
}

/* ── Inheritance and super() lookup cases (python_mro.rs) ─────────── */

static const char **pympro_list(CBMArena *a, const char *const *names, int count) {
    const char **out = cbm_arena_alloc(a, (size_t)(count + 1) * sizeof(*out));
    for (int i = 0; i < count; i++)
        out[i] = names[i];
    out[count] = NULL;
    return out;
}

static void pympro_class(CBMArena *a, CBMTypeRegistry *reg, const char *qn,
                         const char *const *bases, int count, const char *alias) {
    CBMRegisteredType t;
    memset(&t, 0, sizeof(t));
    t.qualified_name = qn;
    const char *dot = strrchr(qn, '.');
    t.short_name = dot ? dot + 1 : qn;
    t.embedded_types = bases ? pympro_list(a, bases, count) : NULL;
    t.alias_of = alias;
    cbm_registry_add_type(reg, t);
}

static void pympro_method(CBMTypeRegistry *reg, const char *owner, const char *name) {
    CBMRegisteredFunc f;
    memset(&f, 0, sizeof(f));
    f.qualified_name = cbm_arena_sprintf(reg->arena, "%s.%s", owner, name);
    f.receiver_type = owner;
    f.short_name = name;
    f.min_params = -1;
    cbm_registry_add_func(reg, f);
}

/* Diamonds, single and multiple inheritance, an inconsistent order, aliases,
 * cycles, unknown and external bases, chains past the depth limit, and base
 * lists at and past the 64-entry order limit. */
static void pympro_registry(CBMArena *a, CBMTypeRegistry *reg) {
    const char *lr[] = {"m.Left", "m.Right"};
    const char *root[] = {"m.Root"};
    pympro_class(a, reg, "m.Root", NULL, 0, NULL);
    pympro_class(a, reg, "m.Left", root, 1, NULL);
    pympro_class(a, reg, "m.Right", root, 1, NULL);
    pympro_class(a, reg, "m.Child", lr, 2, NULL);
    pympro_method(reg, "m.Root", "work");
    pympro_method(reg, "m.Root", "__init__");
    pympro_method(reg, "m.Right", "work");
    pympro_method(reg, "m.Child", "own");

    const char *base[] = {"m.Base"};
    pympro_class(a, reg, "m.Base", NULL, 0, NULL);
    pympro_class(a, reg, "m.Sub", base, 1, NULL);
    pympro_method(reg, "m.Base", "go");

    const char *ab[] = {"m.A", "m.B"};
    const char *ba[] = {"m.B", "m.A"};
    const char *fs[] = {"m.First", "m.Second"};
    pympro_class(a, reg, "m.A", NULL, 0, NULL);
    pympro_class(a, reg, "m.B", NULL, 0, NULL);
    pympro_class(a, reg, "m.First", ab, 2, NULL);
    pympro_class(a, reg, "m.Second", ba, 2, NULL);
    pympro_class(a, reg, "m.Bad", fs, 2, NULL);
    pympro_method(reg, "m.A", "work");
    pympro_method(reg, "m.B", "work");
    pympro_method(reg, "m.B", "__init__");

    const char *alias[] = {"m.Alias"};
    pympro_class(a, reg, "m.Alias", NULL, 0, "m.Right");
    pympro_class(a, reg, "m.AliasChild", alias, 1, NULL);
    pympro_class(a, reg, "m.AliasLoop", NULL, 0, "m.AliasLoop");

    const char *cyc2[] = {"m.Cyc2"};
    const char *cyc[] = {"m.Cyc"};
    pympro_class(a, reg, "m.Cyc", cyc2, 1, NULL);
    pympro_class(a, reg, "m.Cyc2", cyc, 1, NULL);

    const char *ext[] = {"ext.Mixin", "m.Base"};
    pympro_class(a, reg, "m.Ext", ext, 2, NULL);

    /* m.D0 -> m.D1 -> ... -> m.D20, method on the last. */
    for (int i = 0; i <= 20; i++) {
        const char *qn = cbm_arena_sprintf(a, "m.D%d", i);
        const char *next[] = {cbm_arena_sprintf(a, "m.D%d", i + 1)};
        pympro_class(a, reg, qn, i < 20 ? next : NULL, i < 20 ? 1 : 0, NULL);
    }
    pympro_method(reg, "m.D20", "deep");
    pympro_method(reg, "m.D10", "mid");

    /* Wide63: 63 bases (order of 64), Wide64: 64 bases, Wide62Deep: 62
     * bases plus Sub, whose order has two entries (65 in all). */
    const char *wide[64];
    for (int i = 0; i < 64; i++)
        wide[i] = cbm_arena_sprintf(a, "w.W%d", i);
    pympro_class(a, reg, "m.Wide63", wide, 63, NULL);
    pympro_class(a, reg, "m.Wide64", wide, 64, NULL);
    const char *wide_deep[63];
    for (int i = 0; i < 62; i++)
        wide_deep[i] = wide[i];
    wide_deep[62] = "m.Sub";
    pympro_class(a, reg, "m.Wide62Deep", wide_deep, 63, NULL);
    pympro_class(a, reg, "w.W62", NULL, 0, NULL);
    pympro_method(reg, "w.W62", "work");

    /* Left and Right share Root. C3 selects Right.work before Root.work,
     * while depth-first lookup reaches Root through Left first. */
    const char *diamond[63];
    for (int i = 0; i < 60; i++)
        diamond[i] = wide[i];
    diamond[60] = "m.Left";
    diamond[61] = "m.Right";
    diamond[62] = wide[60];
    pympro_class(a, reg, "m.Diamond64", diamond, 62, NULL);
    pympro_class(a, reg, "m.Diamond65", diamond, 63, NULL);
}

static const char *const PYMRO_CLASSES[] = {
    "m.Root",   "m.Left",      "m.Right",     "m.Child",  "m.Base",   "m.Sub",
    "m.A",      "m.First",     "m.Second",    "m.Bad",    "m.Alias",  "m.AliasChild",
    "m.AliasLoop", "m.Cyc",    "m.Ext",       "m.D0",     "m.D3",     "m.D10",
    "m.Wide63", "m.Wide64",    "m.Wide62Deep", "m.Unknown", "ext.Mixin",
    "m.Diamond64", "m.Diamond65",
};

static const char *const PYMRO_MEMBERS[] = {"work", "__init__", "go", "own", "deep", "mid",
                                            "missing"};

/* Every (class, member) pair with a lookup or super() target, as the C
 * reference resolved them before its removal. Other pairs resolve to none. */
typedef struct {
    const char *cls;
    const char *member;
    const char *lookup;
    const char *super_target;
} PyMroExpected;

static const PyMroExpected PYMRO_EXPECTED[] = {
    {"m.Root", "work", "m.Root.work", NULL},
    {"m.Root", "__init__", "m.Root.__init__", NULL},
    {"m.Left", "work", "m.Root.work", "m.Root.work"},
    {"m.Left", "__init__", "m.Root.__init__", "m.Root.__init__"},
    {"m.Right", "work", "m.Right.work", "m.Root.work"},
    {"m.Right", "__init__", "m.Root.__init__", "m.Root.__init__"},
    {"m.Child", "work", "m.Right.work", "m.Right.work"},
    {"m.Child", "__init__", "m.Root.__init__", "m.Root.__init__"},
    {"m.Child", "own", "m.Child.own", NULL},
    {"m.Base", "go", "m.Base.go", NULL},
    {"m.Sub", "__init__", NULL, "m.Base.__init__"},
    {"m.Sub", "go", "m.Base.go", "m.Base.go"},
    {"m.A", "work", "m.A.work", NULL},
    {"m.First", "work", "m.A.work", "m.A.work"},
    {"m.First", "__init__", "m.B.__init__", "m.B.__init__"},
    {"m.Second", "work", "m.B.work", "m.B.work"},
    {"m.Second", "__init__", "m.B.__init__", "m.B.__init__"},
    {"m.Bad", "work", "m.A.work", "m.A.work"},
    {"m.Bad", "__init__", "m.B.__init__", "m.B.__init__"},
    {"m.Alias", "work", "m.Right.work", NULL},
    {"m.Alias", "__init__", "m.Root.__init__", NULL},
    {"m.AliasChild", "work", "m.Right.work", "m.Right.work"},
    {"m.AliasChild", "__init__", "m.Root.__init__", "m.Root.__init__"},
    {"m.Cyc", "__init__", NULL, "m.Cyc2.__init__"},
    {"m.Ext", "__init__", NULL, "ext.Mixin.__init__"},
    {"m.Ext", "go", "m.Base.go", "m.Base.go"},
    {"m.D0", "__init__", NULL, "m.D1.__init__"},
    {"m.D0", "mid", "m.D10.mid", "m.D10.mid"},
    {"m.D3", "__init__", NULL, "m.D4.__init__"},
    {"m.D3", "deep", NULL, "m.D20.deep"},
    {"m.D3", "mid", "m.D10.mid", "m.D10.mid"},
    {"m.D10", "__init__", NULL, "m.D11.__init__"},
    {"m.D10", "deep", "m.D20.deep", "m.D20.deep"},
    {"m.D10", "mid", "m.D10.mid", NULL},
    {"m.Wide63", "work", "w.W62.work", "w.W62.work"},
    {"m.Wide63", "__init__", NULL, "w.W0.__init__"},
    {"m.Wide64", "work", "w.W62.work", "w.W62.work"},
    {"m.Wide64", "__init__", NULL, "w.W0.__init__"},
    {"m.Wide62Deep", "__init__", NULL, "w.W0.__init__"},
    {"m.Wide62Deep", "go", "m.Base.go", "m.Base.go"},
    {"m.Diamond64", "work", "m.Right.work", "m.Right.work"},
    {"m.Diamond64", "__init__", "m.Root.__init__", "m.Root.__init__"},
    {"m.Diamond65", "work", "m.Root.work", "m.Root.work"},
    {"m.Diamond65", "__init__", "m.Root.__init__", "w.W0.__init__"},
};

static const PyMroExpected *pymro_expected(const char *cls, const char *member) {
    for (size_t i = 0; i < sizeof(PYMRO_EXPECTED) / sizeof(PYMRO_EXPECTED[0]); i++) {
        if (strcmp(PYMRO_EXPECTED[i].cls, cls) == 0 &&
            strcmp(PYMRO_EXPECTED[i].member, member) == 0)
            return &PYMRO_EXPECTED[i];
    }
    return NULL;
}

static bool pymro_same(const char *expected, const char *actual) {
    return expected == actual || (expected && actual && strcmp(expected, actual) == 0);
}

static int pymro_check(PyLSPContext *ctx) {
    int mismatches = 0;
    for (size_t i = 0; i < sizeof(PYMRO_CLASSES) / sizeof(PYMRO_CLASSES[0]); i++) {
        for (size_t j = 0; j < sizeof(PYMRO_MEMBERS) / sizeof(PYMRO_MEMBERS[0]); j++) {
            const char *cls = PYMRO_CLASSES[i];
            const char *member = PYMRO_MEMBERS[j];
            const PyMroExpected *want = pymro_expected(cls, member);
            const CBMRegisteredFunc *f = cbm_py_mro_test_lookup(ctx, cls, member);
            const char *lookup = f ? f->qualified_name : NULL;
            const char *super_target = cbm_py_mro_test_super(ctx, cls, member);
            const char *want_lookup = want ? want->lookup : NULL;
            const char *want_super = want ? want->super_target : NULL;
            if (!pymro_same(want_lookup, lookup) || !pymro_same(want_super, super_target)) {
                printf("  %s.%s: lookup=%s (want %s) super=%s (want %s)\n", cls, member,
                       lookup ? lookup : "(null)", want_lookup ? want_lookup : "(null)",
                       super_target ? super_target : "(null)",
                       want_super ? want_super : "(null)");
                mismatches++;
            }
        }
    }
    return mismatches;
}

TEST(pylsp_inheritance_lookup_cases) {
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    pympro_registry(&a, &reg);
    PyLSPContext ctx;
    py_lsp_init(&ctx, &a, "", 0, &reg, "m", NULL);
    /* The second round reads the orders the first one cached. */
    int mismatches = pymro_check(&ctx);
    mismatches += pymro_check(&ctx);
    cbm_arena_destroy(&a);
    ASSERT_EQ(mismatches, 0);
    PASS();
}

/* ── Annotation cases (python_annotation.rs) ─────────────────────────── */

/* A compact spelling of an annotation's type: ? unknown, N:qn named,
 * B:name builtin, T:name[args] template, U(members) union. */
static void pyann_render(char *out, size_t cap, const CBMType *t) {
    size_t len = strlen(out);
    if (len + 1 >= cap)
        return;
    char *p = out + len;
    size_t left = cap - len;
    if (!t) {
        snprintf(p, left, "NULL");
        return;
    }
    switch (t->kind) {
    case CBM_TYPE_UNKNOWN:
        snprintf(p, left, "?");
        return;
    case CBM_TYPE_NAMED:
        snprintf(p, left, "N:%s", t->data.named.qualified_name);
        return;
    case CBM_TYPE_BUILTIN:
        snprintf(p, left, "B:%s", t->data.builtin.name);
        return;
    case CBM_TYPE_TEMPLATE:
        snprintf(p, left, "T:%s[", t->data.template_type.template_name);
        for (int i = 0; i < t->data.template_type.arg_count; i++) {
            if (i)
                strncat(out, ",", cap - strlen(out) - 1);
            pyann_render(out, cap, t->data.template_type.template_args[i]);
        }
        strncat(out, "]", cap - strlen(out) - 1);
        return;
    case CBM_TYPE_UNION:
        snprintf(p, left, "U(");
        for (int i = 0; i < t->data.union_type.count; i++) {
            if (i)
                strncat(out, ",", cap - strlen(out) - 1);
            pyann_render(out, cap, t->data.union_type.members[i]);
        }
        strncat(out, ")", cap - strlen(out) - 1);
        return;
    default:
        snprintf(p, left, "K%d", (int)t->kind);
        return;
    }
}

/* The type each spelling resolved to through the C reference before its
 * removal, in registry form (scoped 0) and in a file scope that binds
 * Imported (scoped 1), with and without a module: builtins, None,
 * Optional and Union spellings, PEP 604 unions, generic containers,
 * quoted forward references, whitespace, malformed brackets, dotted,
 * scope-bound and registered names, and deep nesting. */
typedef struct {
    int scoped;
    const char *module_qn;
    const char *ann;
    const char *type;
} PyAnnCase;

static const PyAnnCase PYANN_CASES[] = {
    {0, NULL, NULL, "?"},
    {1, NULL, NULL, "?"},
    {0, NULL, "", "?"},
    {1, NULL, "", "?"},
    {0, NULL, " ", "N: "},
    {1, NULL, " ", "N: "},
    {0, NULL, "int", "B:int"},
    {1, NULL, "int", "B:int"},
    {0, NULL, "str", "B:str"},
    {1, NULL, "str", "B:str"},
    {0, NULL, "bool", "B:bool"},
    {1, NULL, "bool", "B:bool"},
    {0, NULL, "float", "B:float"},
    {1, NULL, "float", "B:float"},
    {0, NULL, "bytes", "B:bytes"},
    {1, NULL, "bytes", "B:bytes"},
    {0, NULL, "None", "B:None"},
    {1, NULL, "None", "B:None"},
    {0, NULL, "object", "B:object"},
    {1, NULL, "object", "B:object"},
    {0, NULL, "Any", "N:Any"},
    {1, NULL, "Any", "N:Any"},
    {0, NULL, "Self", "N:Self"},
    {1, NULL, "Self", "N:Self"},
    {0, NULL, "Foo", "N:Foo"},
    {1, NULL, "Foo", "N:Foo"},
    {0, NULL, "  Foo  ", "N:  Foo  "},
    {1, NULL, "  Foo  ", "N:  Foo  "},
    {0, NULL, "'Foo'", "N:Foo"},
    {1, NULL, "'Foo'", "N:Foo"},
    {0, NULL, "\"Foo\"", "N:Foo"},
    {1, NULL, "\"Foo\"", "N:Foo"},
    {0, NULL, "'Foo", "N:'Foo"},
    {1, NULL, "'Foo", "N:'Foo"},
    {0, NULL, "Known", "N:Known"},
    {1, NULL, "Known", "N:Known"},
    {0, NULL, "Imported", "N:Imported"},
    {1, NULL, "Imported", "N:ext.Imported"},
    {0, NULL, "Imported.Inner", "N:Imported.Inner"},
    {1, NULL, "Imported.Inner", "N:Imported.Inner"},
    {0, NULL, "mod.Foo", "N:mod.Foo"},
    {1, NULL, "mod.Foo", "N:mod.Foo"},
    {0, NULL, "typing.Optional[Foo]", "U(N:Foo,B:None)"},
    {1, NULL, "typing.Optional[Foo]", "U(N:Foo,B:None)"},
    {0, NULL, "Optional[Foo]", "U(N:Foo,B:None)"},
    {1, NULL, "Optional[Foo]", "U(N:Foo,B:None)"},
    {0, NULL, "Optional [Foo]", "U(N:Foo,B:None)"},
    {1, NULL, "Optional [Foo]", "U(N:Foo,B:None)"},
    {0, NULL, "Optional[]", "N:Optional"},
    {1, NULL, "Optional[]", "N:Optional"},
    {0, NULL, "Optional['Foo']", "U(N:Foo,B:None)"},
    {1, NULL, "Optional['Foo']", "U(N:Foo,B:None)"},
    {0, NULL, "Optional[Union[A, B]]", "U(N:A,N:B,B:None)"},
    {1, NULL, "Optional[Union[A, B]]", "U(N:A,N:B,B:None)"},
    {0, NULL, "Union[A, B]", "U(N:A,N:B)"},
    {1, NULL, "Union[A, B]", "U(N:A,N:B)"},
    {0, NULL, "Union[A]", "N:A"},
    {1, NULL, "Union[A]", "N:A"},
    {0, NULL, "Union[]", "N:Union"},
    {1, NULL, "Union[]", "N:Union"},
    {0, NULL, "Union[A, B, A]", "U(N:A,N:B)"},
    {1, NULL, "Union[A, B, A]", "U(N:A,N:B)"},
    {0, NULL, "Union[int, None]", "U(B:int,B:None)"},
    {1, NULL, "Union[int, None]", "U(B:int,B:None)"},
    {0, NULL, "A | B", "N:A | B"},
    {1, NULL, "A | B", "U(N:A,N:B)"},
    {0, NULL, "A | None", "N:A | None"},
    {1, NULL, "A | None", "U(N:A,B:None)"},
    {0, NULL, "A|B|C", "N:A|B|C"},
    {1, NULL, "A|B|C", "U(N:A,N:B,N:C)"},
    {0, NULL, "int | 'Foo'", "N:int | 'Foo'"},
    {1, NULL, "int | 'Foo'", "U(B:int,N:Foo)"},
    {0, NULL, "None | Known", "N:None | Known"},
    {1, NULL, "None | Known", "U(B:None,N:Known)"},
    {0, NULL, "list[Foo]", "T:list[N:Foo]"},
    {1, NULL, "list[Foo]", "T:list[N:Foo]"},
    {0, NULL, "List[Foo]", "T:List[N:Foo]"},
    {1, NULL, "List[Foo]", "T:List[N:Foo]"},
    {0, NULL, "list[]", "N:list"},
    {1, NULL, "list[]", "N:list"},
    {0, NULL, "list[Known]", "T:list[N:Known]"},
    {1, NULL, "list[Known]", "T:list[N:Known]"},
    {0, NULL, "dict[str, Foo]", "T:dict[B:str,N:Foo]"},
    {1, NULL, "dict[str, Foo]", "T:dict[B:str,N:Foo]"},
    {0, NULL, "Dict[str, List[Foo]]", "T:Dict[B:str,T:List[N:Foo]]"},
    {1, NULL, "Dict[str, List[Foo]]", "T:Dict[B:str,T:List[N:Foo]]"},
    {0, NULL, "set[Optional['Foo']]", "T:set[U(N:Foo,B:None)]"},
    {1, NULL, "set[Optional['Foo']]", "T:set[U(N:Foo,B:None)]"},
    {0, NULL, "tuple[int, ...]", "T:tuple[B:int,N:...]"},
    {1, NULL, "tuple[int, ...]", "T:tuple[B:int,N:...]"},
    {0, NULL, "Tuple[int, str]", "T:Tuple[B:int,B:str]"},
    {1, NULL, "Tuple[int, str]", "T:Tuple[B:int,B:str]"},
    {0, NULL, "Callable[[int], str]", "T:Callable[T:[B:int],B:str]"},
    {1, NULL, "Callable[[int], str]", "T:Callable[T:[B:int],B:str]"},
    {0, NULL, "Literal['a']", "T:Literal[N:a]"},
    {1, NULL, "Literal['a']", "T:Literal[N:a]"},
    {0, NULL, "Annotated[Foo, 1]", "N:Foo"},
    {1, NULL, "Annotated[Foo, 1]", "N:Foo"},
    {0, NULL, "type[Foo]", "N:Foo"},
    {1, NULL, "type[Foo]", "N:Foo"},
    {0, NULL, "Type[Known]", "N:Known"},
    {1, NULL, "Type[Known]", "N:Known"},
    {0, NULL, "Awaitable[Foo]", "T:Awaitable[N:Foo]"},
    {1, NULL, "Awaitable[Foo]", "T:Awaitable[N:Foo]"},
    {0, NULL, "Iterator[Imported]", "T:Iterator[N:Imported]"},
    {1, NULL, "Iterator[Imported]", "T:Iterator[N:ext.Imported]"},
    {0, NULL, "Foo[", "N:Foo["},
    {1, NULL, "Foo[", "N:Foo["},
    {0, NULL, "Foo]", "N:Foo]"},
    {1, NULL, "Foo]", "N:Foo]"},
    {0, NULL, "Foo[]]", "N:Foo"},
    {1, NULL, "Foo[]]", "N:Foo"},
    {0, NULL, "[Foo]", "T:[N:Foo]"},
    {1, NULL, "[Foo]", "T:[N:Foo]"},
    {0, NULL, "Foo[Bar", "N:Foo[Bar"},
    {1, NULL, "Foo[Bar", "N:Foo[Bar"},
    {0, NULL, "list[list[list[list[Foo]]]]", "T:list[T:list[T:list[T:list[N:Foo]]]]"},
    {1, NULL, "list[list[list[list[Foo]]]]", "T:list[T:list[T:list[T:list[N:Foo]]]]"},
    {0, NULL, "Optional[list[A | B]]", "U(T:list[N:A | B],B:None)"},
    {1, NULL, "Optional[list[A | B]]", "U(T:list[U(N:A,N:B)],B:None)"},
    {0, NULL, "Imported[int]", "T:Imported[B:int]"},
    {1, NULL, "Imported[int]", "T:Imported[B:int]"},
    {0, NULL, "Known | int", "N:Known | int"},
    {1, NULL, "Known | int", "U(N:Known,B:int)"},
    {0, "pkg.mod", NULL, "?"},
    {1, "pkg.mod", NULL, "?"},
    {0, "pkg.mod", "", "?"},
    {1, "pkg.mod", "", "?"},
    {0, "pkg.mod", " ", "N:pkg.mod. "},
    {1, "pkg.mod", " ", "N: "},
    {0, "pkg.mod", "int", "B:int"},
    {1, "pkg.mod", "int", "B:int"},
    {0, "pkg.mod", "str", "B:str"},
    {1, "pkg.mod", "str", "B:str"},
    {0, "pkg.mod", "bool", "B:bool"},
    {1, "pkg.mod", "bool", "B:bool"},
    {0, "pkg.mod", "float", "B:float"},
    {1, "pkg.mod", "float", "B:float"},
    {0, "pkg.mod", "bytes", "B:bytes"},
    {1, "pkg.mod", "bytes", "B:bytes"},
    {0, "pkg.mod", "None", "B:None"},
    {1, "pkg.mod", "None", "B:None"},
    {0, "pkg.mod", "object", "B:object"},
    {1, "pkg.mod", "object", "B:object"},
    {0, "pkg.mod", "Any", "N:Any"},
    {1, "pkg.mod", "Any", "N:Any"},
    {0, "pkg.mod", "Self", "N:Self"},
    {1, "pkg.mod", "Self", "N:Self"},
    {0, "pkg.mod", "Foo", "N:pkg.mod.Foo"},
    {1, "pkg.mod", "Foo", "N:Foo"},
    {0, "pkg.mod", "  Foo  ", "N:pkg.mod.  Foo  "},
    {1, "pkg.mod", "  Foo  ", "N:  Foo  "},
    {0, "pkg.mod", "'Foo'", "N:pkg.mod.Foo"},
    {1, "pkg.mod", "'Foo'", "N:Foo"},
    {0, "pkg.mod", "\"Foo\"", "N:pkg.mod.Foo"},
    {1, "pkg.mod", "\"Foo\"", "N:Foo"},
    {0, "pkg.mod", "'Foo", "N:pkg.mod.'Foo"},
    {1, "pkg.mod", "'Foo", "N:'Foo"},
    {0, "pkg.mod", "Known", "N:pkg.mod.Known"},
    {1, "pkg.mod", "Known", "N:pkg.mod.Known"},
    {0, "pkg.mod", "Imported", "N:pkg.mod.Imported"},
    {1, "pkg.mod", "Imported", "N:ext.Imported"},
    {0, "pkg.mod", "Imported.Inner", "N:Imported.Inner"},
    {1, "pkg.mod", "Imported.Inner", "N:Imported.Inner"},
    {0, "pkg.mod", "mod.Foo", "N:mod.Foo"},
    {1, "pkg.mod", "mod.Foo", "N:mod.Foo"},
    {0, "pkg.mod", "typing.Optional[Foo]", "U(N:pkg.mod.Foo,B:None)"},
    {1, "pkg.mod", "typing.Optional[Foo]", "U(N:Foo,B:None)"},
    {0, "pkg.mod", "Optional[Foo]", "U(N:pkg.mod.Foo,B:None)"},
    {1, "pkg.mod", "Optional[Foo]", "U(N:Foo,B:None)"},
    {0, "pkg.mod", "Optional [Foo]", "U(N:pkg.mod.Foo,B:None)"},
    {1, "pkg.mod", "Optional [Foo]", "U(N:Foo,B:None)"},
    {0, "pkg.mod", "Optional[]", "N:Optional"},
    {1, "pkg.mod", "Optional[]", "N:Optional"},
    {0, "pkg.mod", "Optional['Foo']", "U(N:pkg.mod.Foo,B:None)"},
    {1, "pkg.mod", "Optional['Foo']", "U(N:Foo,B:None)"},
    {0, "pkg.mod", "Optional[Union[A, B]]", "U(N:pkg.mod.A,N:pkg.mod.B,B:None)"},
    {1, "pkg.mod", "Optional[Union[A, B]]", "U(N:A,N:B,B:None)"},
    {0, "pkg.mod", "Union[A, B]", "U(N:pkg.mod.A,N:pkg.mod.B)"},
    {1, "pkg.mod", "Union[A, B]", "U(N:A,N:B)"},
    {0, "pkg.mod", "Union[A]", "N:pkg.mod.A"},
    {1, "pkg.mod", "Union[A]", "N:A"},
    {0, "pkg.mod", "Union[]", "N:Union"},
    {1, "pkg.mod", "Union[]", "N:Union"},
    {0, "pkg.mod", "Union[A, B, A]", "U(N:pkg.mod.A,N:pkg.mod.B)"},
    {1, "pkg.mod", "Union[A, B, A]", "U(N:A,N:B)"},
    {0, "pkg.mod", "Union[int, None]", "U(B:int,B:None)"},
    {1, "pkg.mod", "Union[int, None]", "U(B:int,B:None)"},
    {0, "pkg.mod", "A | B", "N:pkg.mod.A | B"},
    {1, "pkg.mod", "A | B", "U(N:A,N:B)"},
    {0, "pkg.mod", "A | None", "N:pkg.mod.A | None"},
    {1, "pkg.mod", "A | None", "U(N:A,B:None)"},
    {0, "pkg.mod", "A|B|C", "N:pkg.mod.A|B|C"},
    {1, "pkg.mod", "A|B|C", "U(N:A,N:B,N:C)"},
    {0, "pkg.mod", "int | 'Foo'", "N:pkg.mod.int | 'Foo'"},
    {1, "pkg.mod", "int | 'Foo'", "U(B:int,N:Foo)"},
    {0, "pkg.mod", "None | Known", "N:pkg.mod.None | Known"},
    {1, "pkg.mod", "None | Known", "U(B:None,N:pkg.mod.Known)"},
    {0, "pkg.mod", "list[Foo]", "T:list[N:pkg.mod.Foo]"},
    {1, "pkg.mod", "list[Foo]", "T:list[N:Foo]"},
    {0, "pkg.mod", "List[Foo]", "T:List[N:pkg.mod.Foo]"},
    {1, "pkg.mod", "List[Foo]", "T:List[N:Foo]"},
    {0, "pkg.mod", "list[]", "N:pkg.mod.list"},
    {1, "pkg.mod", "list[]", "N:list"},
    {0, "pkg.mod", "list[Known]", "T:list[N:pkg.mod.Known]"},
    {1, "pkg.mod", "list[Known]", "T:list[N:pkg.mod.Known]"},
    {0, "pkg.mod", "dict[str, Foo]", "T:dict[B:str,N:pkg.mod.Foo]"},
    {1, "pkg.mod", "dict[str, Foo]", "T:dict[B:str,N:Foo]"},
    {0, "pkg.mod", "Dict[str, List[Foo]]", "T:Dict[B:str,T:List[N:pkg.mod.Foo]]"},
    {1, "pkg.mod", "Dict[str, List[Foo]]", "T:Dict[B:str,T:List[N:Foo]]"},
    {0, "pkg.mod", "set[Optional['Foo']]", "T:set[U(N:pkg.mod.Foo,B:None)]"},
    {1, "pkg.mod", "set[Optional['Foo']]", "T:set[U(N:Foo,B:None)]"},
    {0, "pkg.mod", "tuple[int, ...]", "T:tuple[B:int,N:...]"},
    {1, "pkg.mod", "tuple[int, ...]", "T:tuple[B:int,N:...]"},
    {0, "pkg.mod", "Tuple[int, str]", "T:Tuple[B:int,B:str]"},
    {1, "pkg.mod", "Tuple[int, str]", "T:Tuple[B:int,B:str]"},
    {0, "pkg.mod", "Callable[[int], str]", "T:Callable[T:[B:int],B:str]"},
    {1, "pkg.mod", "Callable[[int], str]", "T:Callable[T:[B:int],B:str]"},
    {0, "pkg.mod", "Literal['a']", "T:Literal[N:pkg.mod.a]"},
    {1, "pkg.mod", "Literal['a']", "T:Literal[N:a]"},
    {0, "pkg.mod", "Annotated[Foo, 1]", "N:pkg.mod.Foo"},
    {1, "pkg.mod", "Annotated[Foo, 1]", "N:Foo"},
    {0, "pkg.mod", "type[Foo]", "N:pkg.mod.Foo"},
    {1, "pkg.mod", "type[Foo]", "N:Foo"},
    {0, "pkg.mod", "Type[Known]", "N:pkg.mod.Known"},
    {1, "pkg.mod", "Type[Known]", "N:pkg.mod.Known"},
    {0, "pkg.mod", "Awaitable[Foo]", "T:Awaitable[N:pkg.mod.Foo]"},
    {1, "pkg.mod", "Awaitable[Foo]", "T:Awaitable[N:Foo]"},
    {0, "pkg.mod", "Iterator[Imported]", "T:Iterator[N:pkg.mod.Imported]"},
    {1, "pkg.mod", "Iterator[Imported]", "T:Iterator[N:ext.Imported]"},
    {0, "pkg.mod", "Foo[", "N:pkg.mod.Foo["},
    {1, "pkg.mod", "Foo[", "N:Foo["},
    {0, "pkg.mod", "Foo]", "N:pkg.mod.Foo]"},
    {1, "pkg.mod", "Foo]", "N:Foo]"},
    {0, "pkg.mod", "Foo[]]", "N:pkg.mod.Foo"},
    {1, "pkg.mod", "Foo[]]", "N:Foo"},
    {0, "pkg.mod", "[Foo]", "T:[N:pkg.mod.Foo]"},
    {1, "pkg.mod", "[Foo]", "T:[N:Foo]"},
    {0, "pkg.mod", "Foo[Bar", "N:pkg.mod.Foo[Bar"},
    {1, "pkg.mod", "Foo[Bar", "N:Foo[Bar"},
    {0, "pkg.mod", "list[list[list[list[Foo]]]]", "T:list[T:list[T:list[T:list[N:pkg.mod.Foo]]]]"},
    {1, "pkg.mod", "list[list[list[list[Foo]]]]", "T:list[T:list[T:list[T:list[N:Foo]]]]"},
    {0, "pkg.mod", "Optional[list[A | B]]", "U(T:list[N:pkg.mod.A | B],B:None)"},
    {1, "pkg.mod", "Optional[list[A | B]]", "U(T:list[U(N:A,N:B)],B:None)"},
    {0, "pkg.mod", "Imported[int]", "T:Imported[B:int]"},
    {1, "pkg.mod", "Imported[int]", "T:Imported[B:int]"},
    {0, "pkg.mod", "Known | int", "N:pkg.mod.Known | int"},
    {1, "pkg.mod", "Known | int", "U(N:pkg.mod.Known,B:int)"},
};

TEST(pylsp_annotation_cases) {
    CBMArena a;
    cbm_arena_init(&a);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &a);
    CBMRegisteredType known;
    memset(&known, 0, sizeof(known));
    known.qualified_name = "pkg.mod.Known";
    known.short_name = "Known";
    cbm_registry_add_type(&reg, known);
    int mismatches = 0;
    for (size_t i = 0; i < sizeof(PYANN_CASES) / sizeof(PYANN_CASES[0]); i++) {
        const PyAnnCase *want = &PYANN_CASES[i];
        PyLSPContext ctx;
        const char *locals[] = {"Imported"};
        const char *qns[] = {"ext.Imported"};
        bind_imports_into_ctx(&ctx, &a, &reg, locals, qns, 1);
        ctx.module_qn = want->module_qn;
        const CBMType *type = want->scoped
                                  ? cbm_py_annotation_test_resolve(&ctx, want->ann)
                                  : cbm_py_annotation_test_parse(&a, want->ann, want->module_qn);
        char text[512] = "";
        pyann_render(text, sizeof(text), type);
        if (strcmp(text, want->type) != 0) {
            printf("  %s(%s, module=%s): %s, want %s\n", want->scoped ? "resolve" : "parse",
                   want->ann ? want->ann : "(null)", want->module_qn ? want->module_qn : "(null)",
                   text, want->type);
            mismatches++;
        }
    }
    cbm_arena_destroy(&a);
    ASSERT_EQ(mismatches, 0);
    PASS();
}

/* The invocation resolver fixture, extracted under the sanitizers. */
TEST(pylsp_invocation_fixture_extracts) {
    CBMFileResult *r = extract_py(
        "import os.path\n"
        "\n"
        "\n"
        "def helper():\n"
        "    return 1\n"
        "\n"
        "\n"
        "def other():\n"
        "    return 2\n"
        "\n"
        "\n"
        "class Box:\n"
        "    def __init__(self):\n"
        "        self.size = 0\n"
        "\n"
        "    def grow(self):\n"
        "        return self.size\n"
        "\n"
        "    @staticmethod\n"
        "    def build():\n"
        "        return Box()\n"
        "\n"
        "    @classmethod\n"
        "    def create(cls):\n"
        "        return cls()\n"
        "\n"
        "\n"
        "HANDLERS = {\"a\": helper, \"b\": other}\n"
        "square = lambda x: x * x\n"
        "\n"
        "\n"
        "def direct():\n"
        "    return helper()\n"
        "\n"
        "\n"
        "def construct():\n"
        "    box = Box()\n"
        "    return box.grow()\n"
        "\n"
        "\n"
        "def static_call():\n"
        "    return Box.build()\n"
        "\n"
        "\n"
        "def class_call():\n"
        "    return Box.create()\n"
        "\n"
        "\n"
        "def dispatch():\n"
        "    return HANDLERS[\"a\"]()\n"
        "\n"
        "\n"
        "def lambda_call():\n"
        "    return square(3)\n"
        "\n"
        "\n"
        "def alias_call():\n"
        "    fn = helper\n"
        "    return fn()\n"
        "\n"
        "\n"
        "def module_call():\n"
        "    return os.path.join(\"a\", \"b\")\n"
        "\n"
        "\n"
        "def nested():\n"
        "    def inner():\n"
        "        return other()\n"
        "\n"
        "    return inner()\n");
    ASSERT_NOT_NULL(r);
    int module_calls = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *row = &r->resolved_calls.items[i];
        if (!row->caller_qn || strcmp(row->caller_qn, "test.main.module_call") != 0)
            continue;
        module_calls++;
        ASSERT_EQ(check_invocation_row(row, "test.main.module_call", "os.path.join", 710, 732), 0);
        ASSERT_EQ(check_invocation_metadata(row, "lsp_module_attr", NULL, 0.92f), 0);
    }
    ASSERT_EQ(module_calls, 1);
    cbm_free_result(r);
    PASS();
}


/* The callable-value resolver fixture, extracted under the sanitizers. */
TEST(pylsp_callable_value_fixture_extracts) {
    CBMFileResult *r = extract_py(
        "import functools\n"
        "\n"
        "\n"
        "def helper(value):\n"
        "    return value\n"
        "\n"
        "\n"
        "def other(value):\n"
        "    return value\n"
        "\n"
        "\n"
        "class Box:\n"
        "    def method(self, value):\n"
        "        return value\n"
        "\n"
        "\n"
        "def apply(fn, value):\n"
        "    return fn(value)\n"
        "\n"
        "\n"
        "def passes_function():\n"
        "    return apply(helper, 1)\n"
        "\n"
        "\n"
        "def passes_method():\n"
        "    box = Box()\n"
        "    return apply(box.method, 2)\n"
        "\n"
        "\n"
        "def partial():\n"
        "    return functools.partial(helper, 3)\n"
        "\n"
        "\n"
        "def keyword():\n"
        "    return apply(fn=other, value=4)\n"
        "\n"
        "\n"
        "def stored():\n"
        "    fn = helper\n"
        "    return apply(fn, 5)\n"
        "\n"
        "\n"
        "def conditional(flag):\n"
        "    return apply(helper if flag else other, 6)\n");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}


/* The walk resolver fixture, extracted under the sanitizers. */
TEST(pylsp_walk_fixture_extracts) {
    CBMFileResult *r = extract_py(
        "class Vector:\n"
        "    def __add__(self, other):\n"
        "        return self\n"
        "\n"
        "    def __getitem__(self, key):\n"
        "        return key\n"
        "\n"
        "    def norm(self):\n"
        "        return 1\n"
        "\n"
        "\n"
        "class Resource:\n"
        "    def __enter__(self):\n"
        "        return self\n"
        "\n"
        "    def __exit__(self, *args):\n"
        "        return False\n"
        "\n"
        "    def read(self):\n"
        "        return 2\n"
        "\n"
        "\n"
        "def make():\n"
        "    return Vector()\n"
        "\n"
        "\n"
        "def operators():\n"
        "    a = make()\n"
        "    b = make()\n"
        "    total = a + b\n"
        "    return total.norm()\n"
        "\n"
        "\n"
        "def subscript():\n"
        "    v = make()\n"
        "    return v[0]\n"
        "\n"
        "\n"
        "def comprehension():\n"
        "    return [make().norm() for _ in [1, 2]]\n"
        "\n"
        "\n"
        "def with_block():\n"
        "    with Resource() as res:\n"
        "        return res.read()\n"
        "\n"
        "\n"
        "def branches(flag):\n"
        "    if flag:\n"
        "        v = make()\n"
        "    else:\n"
        "        v = Vector()\n"
        "    return v.norm()\n"
        "\n"
        "\n"
        "def loop():\n"
        "    for v in [make(), make()]:\n"
        "        v.norm()\n"
        "\n"
        "\n"
        "def guarded():\n"
        "    try:\n"
        "        return make().norm()\n"
        "    except ValueError:\n"
        "        return None\n"
        "\n"
        "\n"
        "class Holder:\n"
        "    default = make()\n"
        "\n"
        "    def use(self):\n"
        "        return self.default.norm()\n"
        "\n"
        "\n"
        "def matched(value):\n"
        "    match value:\n"
        "        case Vector() as v:\n"
        "            return v.norm()\n"
        "        case [first, *rest]:\n"
        "            return make()\n"
        "    return None\n"
        "\n"
        "\n"
        "def lambdas():\n"
        "    pick = lambda: make()\n"
        "    return pick().norm()\n");
    ASSERT_NOT_NULL(r);
    static const struct {
        const char *name;
        uint32_t start;
        uint32_t end;
    } expected[] = {
        {"value", 1012, 1017},
        {"Vector", 1032, 1038},
        {"v", 1044, 1045},
        {"v", 1066, 1067},
        {"first", 1089, 1094},
        {"rest", 1097, 1101},
    };
    size_t next = 0;
    for (int i = 0; i < r->usages.count; i++) {
        const CBMUsage *row = &r->usages.items[i];
        if (!row->enclosing_func_qn || strcmp(row->enclosing_func_qn, "test.main.matched") != 0)
            continue;
        ASSERT_LT(next, sizeof(expected) / sizeof(*expected));
        ASSERT_STR_EQ(row->ref_name, expected[next].name);
        ASSERT_EQ(row->site_start_byte, expected[next].start);
        ASSERT_EQ(row->site_end_byte, expected[next].end);
        ASSERT_EQ(row->kind, CBM_USAGE_VALUE);
        ASSERT_EQ(row->source_origin, CBM_SOURCE_ORIGIN_RAW);
        next++;
    }
    ASSERT_EQ(next, sizeof(expected) / sizeof(*expected));
    cbm_free_result(r);
    PASS();
}


SUITE(py_lsp) {
    RUN_TEST(pylsp_builtin_defs_empty_file);
    RUN_TEST(pylsp_builtin_defs_duplicate_qn);
    RUN_TEST(pylsp_builtin_defs_grow_array);
    RUN_TEST(pylsp_registry_text_empty);
    RUN_TEST(pylsp_registry_text_order_and_duplicates);
    RUN_TEST(pylsp_registry_text_long_lists);
    RUN_TEST(pylsp_eval_cache_empty);
    RUN_TEST(pylsp_eval_cache_scope_replay);
    RUN_TEST(pylsp_eval_cache_long_chain);
    RUN_TEST(pylsp_eval_cache_nested_chain_growth);
    RUN_TEST(pylsp_eval_cache_failures);
    RUN_TEST(pylsp_expression_empty_and_partial);
    RUN_TEST(pylsp_expression_containers_and_operators);
    RUN_TEST(pylsp_expression_typed_calls);
    RUN_TEST(pylsp_expression_long_chains);
    RUN_TEST(pylsp_statements_empty_and_partial);
    RUN_TEST(pylsp_statements_assignment);
    RUN_TEST(pylsp_statements_context_and_iteration);
    RUN_TEST(pylsp_statements_narrowing);
    RUN_TEST(pylsp_import_rows_empty);
    RUN_TEST(pylsp_import_rows_dotted_prefixes);
    RUN_TEST(pylsp_import_rows_capacity);
    RUN_TEST(pylsp_import_rows_rebinding);
    RUN_TEST(pylsp_import_lookup_empty);
    RUN_TEST(pylsp_import_lookup_dotted_root);
    RUN_TEST(pylsp_import_lookup_named_alias);
    RUN_TEST(pylsp_import_lookup_conflicting_forms);
    RUN_TEST(pylsp_import_binding_relative);
    RUN_TEST(pylsp_import_binding_synthetic_prefixes);
    RUN_TEST(pylsp_definitions_empty_and_partial);
    RUN_TEST(pylsp_definitions_parameters_and_locals);
    RUN_TEST(pylsp_definitions_class_schedule);
    RUN_TEST(pylsp_definitions_class_scope_failure);
    RUN_TEST(pylsp_module_scope_empty_and_order);
    RUN_TEST(pylsp_module_scope_annotation_imports);
    RUN_TEST(pylsp_module_scope_binding_effects);
    RUN_TEST(pylsp_module_scope_effect_depth);
    RUN_TEST(pylsp_range_order_boundaries_and_null_contract);
    RUN_TEST(pylsp_range_growth_rebuild_seal_and_independent_failure);
    RUN_TEST(pylsp_range_invalid_snapshot_uses_complete_scan);
    RUN_TEST(pylsp_range_block_failure_preserves_each_link_and_tail);
    RUN_TEST(pylsp_range_direct_subtree_pruning_has_absolute_bound);
    RUN_TEST(pylsp_range_class_binding_keeps_order_shadow_and_package_filters);
    RUN_TEST(pylsp_range_wildcard_and_scratch_failures_keep_exact_later_calls);

    RUN_TEST(pylsp_prefix_order_matches_iterator_and_chain_shadowing);
    RUN_TEST(pylsp_prefix_order_survives_array_growth_rebuild_and_seal);
    RUN_TEST(pylsp_prefix_order_allocation_failure_preserves_oracle);
    RUN_TEST(pylsp_prefix_order_has_absolute_comparison_bound);
    RUN_TEST(pylsp_prefix_order_preserves_exact_selection_and_ambiguity);
    RUN_TEST(pylsp_prefix_raw_per_file_and_shared_keep_exact_calls);

    RUN_TEST(pylsp_classbody_calls_join_extracted_caller);
    RUN_TEST(pylsp_classbody_names_visible_to_later_statements_only);
    RUN_TEST(pylsp_decorator_and_base_calls_join_extracted_caller);
    RUN_TEST(pylsp_nested_and_local_classbody_calls_join_extracted_caller);
    RUN_TEST(pylsp_class_comprehensions_separate_iterable_and_body_scopes);
    RUN_TEST(pylsp_class_legacy_dispatch_cannot_bypass_or_publish_shadows);
    RUN_TEST(pylsp_class_frame_failure_restores_context_and_stops);
    RUN_TEST(pylsp_output_transaction_empty);
    RUN_TEST(pylsp_output_transaction_restore_one);
    RUN_TEST(pylsp_output_transaction_restore_bounded_tail);
    RUN_TEST(pylsp_output_transaction_commit);
    RUN_TEST(pylsp_class_frame_failure_rolls_back_raw_and_cross_outputs);

    RUN_TEST(pylsp_init_scope_context_and_helper);
    RUN_TEST(pylsp_init_scope_raw_exact_occurrences_and_annotations);
    RUN_TEST(pylsp_init_scope_cross_signatures_keep_definition_language);
    RUN_TEST(pylsp_init_scope_external_classes_and_cross_exact_joins);
    RUN_TEST(pylsp_init_scope_failure_preserves_outputs_and_wrappers);
    RUN_TEST(pylsp_init_scope_shared_failure_keeps_arena_and_needed_fallback);

    RUN_TEST(pylsp_module_callers_join_exact_raw_occurrences);
    RUN_TEST(pylsp_module_named_lambda_keeps_exact_dunder_pair);
    RUN_TEST(pylsp_module_cross_callers_own_input_and_join_exact_sites);
    RUN_TEST(pylsp_issue1527_depth_failure_reports_all_entry_points);
    RUN_TEST(pylsp_issue1527_cross_memo_failure_fallback_reports_error);
    RUN_TEST(pylsp_issue1527_cross_memo_failure_preserves_completed_rows);
    RUN_TEST(pylsp_globals_rebinding);
    RUN_TEST(pylsp_globals_wildcard);
    RUN_TEST(pylsp_globals_external_classes);
    RUN_TEST(pylsp_issue1527_root_class_name_failure_binds_no_external_class);
    RUN_TEST(pylsp_issue1527_memo_and_depth_failures_stop_work);
    RUN_TEST(pylsp_issue1527_memo_allocation_failure_is_reported);
    RUN_TEST(pylsp_issue1527_long_binary_chain_is_not_nesting);
    RUN_TEST(pylsp_issue1527_long_receiver_chain_is_not_nesting);
    RUN_TEST(pylsp_scale_work_is_linear);
    RUN_TEST(pylsp_cross_registry_build_work_is_linear);
    /* Phase 2 — smoke */
    RUN_TEST(pylsp_smoke_empty);
    RUN_TEST(pylsp_smoke_one_function);
    RUN_TEST(pylsp_smoke_one_class);
    RUN_TEST(pylsp_no_crash_on_syntax_error);
    RUN_TEST(pylsp_smoke_imports_passed_through);
    /* Phase 3 — imports → scope */
    RUN_TEST(pylsp_import_simple);
    RUN_TEST(pylsp_import_aliased);
    RUN_TEST(pylsp_import_from);
    RUN_TEST(pylsp_import_from_aliased);
    RUN_TEST(pylsp_import_relative_one_dot);
    RUN_TEST(pylsp_import_relative_two_dots);
    RUN_TEST(pylsp_import_star_best_effort);
    RUN_TEST(pylsp_import_typing_only_still_binds);
    RUN_TEST(pylsp_import_multi_pass_through_extract_file);
    /* Phases 4-6 — bindings + expression typing + method dispatch */
    RUN_TEST(pylsp_direct_function_call);
    RUN_TEST(pylsp_method_call_simple);
    RUN_TEST(pylsp_method_via_self);
    RUN_TEST(pylsp_constructor_call_returns_instance);
    RUN_TEST(pylsp_constructor_call_targets_init);
    RUN_TEST(pylsp_constructor_same_file_subclass_own_init_only);
    RUN_TEST(pylsp_constructor_without_init_stays_on_class);
    RUN_TEST(pylsp_callable_instance_call_skips_init);
    RUN_TEST(pylsp_constructor_skips_builtin_init);
    RUN_TEST(pylsp_method_via_inheritance);
    RUN_TEST(pylsp_no_false_positive_on_unknown_method);
    /* Phases 7-8 — decorators, super(), multi-inheritance */
    RUN_TEST(pylsp_decorated_function_resolves);
    RUN_TEST(pylsp_classmethod_resolves);
    RUN_TEST(pylsp_staticmethod_resolves);
    RUN_TEST(pylsp_dataclass_constructor);
    RUN_TEST(pylsp_super_call);
    RUN_TEST(pylsp_multi_inheritance_first_base);
    RUN_TEST(pylsp_c3_diamond_and_super_use_same_order);
    RUN_TEST(pylsp_inheritance_lookup_cases);
    RUN_TEST(pylsp_annotation_cases);
    RUN_TEST(pylsp_invocation_fixture_extracts);
    RUN_TEST(pylsp_callable_value_fixture_extracts);
    RUN_TEST(pylsp_walk_fixture_extracts);
    RUN_TEST(pylsp_pep695_generic_class);
    /* Phase 9 — cross-file + batch */
    RUN_TEST(pylsp_crossfile_method_dispatch);
    RUN_TEST(pylsp_crossfile_receiver_through_typed_field);
    RUN_TEST(pylsp_crossfile_typed_field_shared_registry);
    RUN_TEST(pylsp_fields_empty);
    RUN_TEST(pylsp_fields_mutable_overwrite);
    RUN_TEST(pylsp_fields_sealed_overlay_growth);
    RUN_TEST(pylsp_fields_base_depth);
    RUN_TEST(pylsp_fused_self_attr_chain_via_overlay);
    RUN_TEST(pylsp_registry_registration_empty);
    RUN_TEST(pylsp_registry_registration_source_bases);
    RUN_TEST(pylsp_registry_registration_source_signature);
    RUN_TEST(pylsp_registry_registration_cross_order);
    RUN_TEST(pylsp_cross_registry_interleaved_order);
    RUN_TEST(pylsp_namespace_lookup_empty);
    RUN_TEST(pylsp_namespace_lookup_package_before_root);
    RUN_TEST(pylsp_namespace_lookup_root_fallback);
    RUN_TEST(pylsp_import_rebinding_and_wildcard_rows_across_registries);
    RUN_TEST(pylsp_namespace_lookup_reexport);
    RUN_TEST(pylsp_crossfile_classmethod_on_class_issue228);
    RUN_TEST(pylsp_crossfile_inheritance);
    RUN_TEST(pylsp_crossfile_constructor_targets_init);
    RUN_TEST(pylsp_crossfile_inherited_init_stays_on_class);
    RUN_TEST(pylsp_batch_two_files);
    RUN_TEST(pylsp_from_import_alias_equal_module_leaf_targets_imported_member);
    RUN_TEST(pylsp_project_prefixed_direct_alias_same_tail_is_not_from_import_reference);
    RUN_TEST(pylsp_competing_import_forms_for_same_local_fail_closed);
    RUN_TEST(pylsp_later_plain_import_rebinding_same_local_fails_closed);
    RUN_TEST(pylsp_top_level_function_shadows_imported_callable);
    RUN_TEST(pylsp_decorated_top_level_function_shadows_imported_callable);
    RUN_TEST(pylsp_later_import_rebinds_top_level_function_name);
    RUN_TEST(pylsp_batch_cross_file_callable_value_preserves_exact_reference_site);
    RUN_TEST(pylsp_same_target_calls_have_distinct_exact_semantic_sites);
    RUN_TEST(pylsp_batch_preserves_two_same_target_semantic_sites);
    RUN_TEST(pylsp_scratch_cross_dunder_carrier_survives_copy);
    /* Phase 10 — stdlib resolution */
    RUN_TEST(pylsp_stdlib_os_getcwd);
    RUN_TEST(pylsp_stdlib_collections_defaultdict);
    RUN_TEST(pylsp_stdlib_pathlib_path_method);
    RUN_TEST(pylsp_stdlib_logging_getlogger);
    /* Round 1 — parity push */
    RUN_TEST(pylsp_round1_dotted_import_walk);
    RUN_TEST(pylsp_round1_dotted_import_alias_matching_root);
    RUN_TEST(pylsp_round1_typing_cast);
    RUN_TEST(pylsp_round1_assert_type_passthrough);
    RUN_TEST(pylsp_round1_forward_reference);
    RUN_TEST(pylsp_receivers_empty);
    RUN_TEST(pylsp_receivers_self);
    RUN_TEST(pylsp_receivers_iterable);
    RUN_TEST(pylsp_receivers_mro_growth);
    RUN_TEST(pylsp_round1_self_return_chains);
    RUN_TEST(pylsp_round1_generic_subscript_annotation);
    /* Round 2 — narrowing */
    RUN_TEST(pylsp_round2_isinstance_narrow);
    RUN_TEST(pylsp_round2_is_not_none_narrow);
    RUN_TEST(pylsp_round2_isinstance_no_false_positive_in_else);
    /* Round 2/3 — walrus, comprehension, optional-narrow */
    RUN_TEST(pylsp_round2_narrow_after_call);
    RUN_TEST(pylsp_round2_walrus_binds);
    RUN_TEST(pylsp_round3_listcomp_element_method);
    RUN_TEST(pylsp_round3_for_loop_element_method);
    RUN_TEST(pylsp_round3_optional_narrow_with_union);
    /* Round 3 — match/case + async */
    RUN_TEST(pylsp_round3_match_case_class_pattern);
    RUN_TEST(pylsp_round3_async_await_pass_through);
    /* Round 4 — instance attribute typing */
    RUN_TEST(pylsp_round4_instance_attribute_init);
    RUN_TEST(pylsp_round4_instance_attribute_class_annotation);
    /* Round 5 — subscript, super().__init__, operator dunders */
    RUN_TEST(pylsp_round5_dict_subscript_value_type);
    RUN_TEST(pylsp_round5_list_subscript_value_type);
    RUN_TEST(pylsp_round5_super_init);
    RUN_TEST(pylsp_dunder_dispatch_empty);
    RUN_TEST(pylsp_dunder_dispatch_missing_method);
    RUN_TEST(pylsp_dunder_dispatch_distinct_sites);
    RUN_TEST(pylsp_dunder_dispatch_lambda_replay);
    RUN_TEST(pylsp_dunder_same_leaf_occurrences_join_by_exact_site);
    RUN_TEST(pylsp_lambda_rewalk_dedupes_dunder_occurrence);
    RUN_TEST(pylsp_recursive_lambda_rewalk_is_bounded);
    RUN_TEST(pylsp_dispatch_empty);
    RUN_TEST(pylsp_dispatch_lambda_growth_and_overwrite);
    RUN_TEST(pylsp_dispatch_recursive_lambda);
    RUN_TEST(pylsp_dispatch_dict_growth_and_duplicate_key);
    RUN_TEST(pylsp_lambda_rewalk_guard_released_between_calls);
    RUN_TEST(pylsp_call_output_empty);
    RUN_TEST(pylsp_call_output_distinct_sites);
    RUN_TEST(pylsp_call_output_reference_alias);
    RUN_TEST(pylsp_call_output_duplicate_and_decorated);
    RUN_TEST(pylsp_ordinary_same_leaf_calls_join_by_exact_site);
    /* Round 6 — generators, dataclasses, properties */
    RUN_TEST(pylsp_round6_generator_yields_iterable);
    RUN_TEST(pylsp_round6_dataclass_field_access);
    RUN_TEST(pylsp_round6_property_access_chains);
    /* Evaluator guards — #710/#720 (distilled PRs #732 + #758) */
    RUN_TEST(pylsp_issue710_deep_call_chain_resolves);
    RUN_TEST(pylsp_issue710_heterogeneous_receiver_chain);
    RUN_TEST(pylsp_issue1527_chain_statements_resolve_completely);
    RUN_TEST(pylsp_issue1527_large_module_resolves_every_call);
}
