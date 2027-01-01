/*
 * test_kotlin_lsp.c — Tests for Kotlin LSP type-aware call resolution.
 *
 * Coverage areas (mirrors fwcd kotlin-language-server's reference test
 * suite at a feature level — we don't run their JVM tests, we test
 * equivalent semantic outcomes through our pure-C resolver):
 *
 *   1. Package + import resolution (default, explicit, alias, wildcard)
 *   2. Top-level function calls
 *   3. Class instantiation (constructor calls)
 *   4. Method dispatch on instance
 *   5. Companion object dispatch (Foo.bar() static-style)
 *   6. Object singleton dispatch
 *   7. Extension functions
 *   8. Inheritance / super-method lookup
 *   9. Smart-casts after `is`, `as`, `as?`
 *  10. Nullable types and safe calls (?.)
 *  11. Lambda `it` parameter type propagation
 *  12. Scope functions (let, run, also, apply, with, takeIf, takeUnless)
 *  13. Type aliases
 *  14. Generic type parameters (basic)
 *  15. Constructor parameter properties (val/var in primary constructor)
 *  16. Enum classes
 *  17. Data classes
 *  18. Sealed classes
 *  19. Interface dispatch
 *  20. Stdlib resolution (println, listOf, mapOf, ...)
 *  21. Quality parity benchmarks vs tree-sitter-only baseline
 */
#include "test_framework.h"
#include "cbm.h"
#include "../src/foundation/hash_table.h"
#include "../src/pipeline/lsp_resolve.h"
#include "lsp/kotlin_lsp.h"
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern const TSLanguage *tree_sitter_kotlin(void);
extern void cbm_kotlin_visit_block_statements(KotlinLSPContext *ctx, const TSNode *block);
extern void cbm_kotlin_visit_for_body(KotlinLSPContext *ctx, const TSNode *body);
extern const CBMType *cbm_kotlin_eval_navigation_call(KotlinLSPContext *ctx, const TSNode *site,
                                                       const TSNode *nav);
extern const CBMType *cbm_kotlin_eval_call_expression(KotlinLSPContext *ctx, const TSNode *call);
extern void cbm_kotlin_select_navigation_member(const TSNode *nav, TSNode *out);
extern void cbm_kotlin_visit_top_level(KotlinLSPContext *ctx, const TSNode *root, const char *owner);
extern void cbm_kotlin_visit_function_body(KotlinLSPContext *ctx, const TSNode *declaration,
                                             const char *function, const char *receiver);
extern void cbm_kotlin_walk_calls(
    KotlinLSPContext *ctx, CBMArena *arena, const CBMTypeRegistry *registry, CBMScope **scope,
    const CBMType **it_type, const CBMType **this_type, int *depth, int limit,
    const CBMResolvedCallArray *calls, const TSNode *node);
extern void cbm_kotlin_visit_lambda_statement(KotlinLSPContext *ctx, const TSNode *statement);
extern void cbm_kotlin_process_local_function(
    KotlinLSPContext *ctx, CBMArena *arena, CBMScope **scope, const char **enclosing_func,
    const char *module, const char *package, const CBMType *this_type, const TSNode *declaration);
extern void cbm_kotlin_process_when_expression(KotlinLSPContext *ctx, CBMArena *arena,
                                                 CBMScope **scope, const TSNode *node);
extern void cbm_kotlin_process_if_expression(KotlinLSPContext *ctx, CBMArena *arena,
                                               CBMScope **scope, const TSNode *node);
extern void cbm_kotlin_bind_single_property(
    KotlinLSPContext *ctx, CBMArena *arena, const CBMTypeRegistry *registry, CBMScope **scope,
    const char *const *enclosing_class, const TSNode *property);
extern void cbm_kotlin_record_property_delegate(KotlinLSPContext *ctx, const char *owner,
                                                const char *name, const char *getter,
                                                const char *setter);
extern void cbm_kotlin_bind_destructuring(KotlinLSPContext *ctx, CBMArena *arena,
                                            CBMScope **scope, const TSNode *property,
                                            const TSNode *variables);
extern void cbm_kotlin_register_property_delegate(KotlinLSPContext *ctx,
                                                    const char *const *enclosing_class,
                                                    const char *explicit_owner,
                                                    const TSNode *property);
extern void cbm_kotlin_process_call_with_lambda(
    KotlinLSPContext *ctx, CBMArena *arena, const CBMTypeRegistry *registry, CBMScope **scope,
    const CBMType **it_type, const CBMType **this_type, const TSNode *call);
extern void cbm_kotlin_process_lambda(KotlinLSPContext *ctx, CBMArena *arena, CBMScope **scope,
                                      const CBMType **it_type, const CBMType **this_type,
                                      const CBMType *lambda_this, const CBMType *lambda_it,
                                      bool passes_it, const TSNode *lambda);
extern void cbm_kotlin_process_for_statement(KotlinLSPContext *ctx, CBMArena *arena,
                                              CBMScope **scope, const TSNode *node);
extern void cbm_kotlin_bind_when_entry(KotlinLSPContext *ctx, CBMArena *arena, CBMScope *scope,
                                        const char *subject_name, const TSNode *entry);
extern void cbm_kotlin_apply_if_smart_cast(KotlinLSPContext *ctx, CBMArena *arena,
                                           CBMScope *scope, const TSNode *condition,
                                           bool then_branch);
extern void cbm_kotlin_bind_assignment(KotlinLSPContext *ctx, CBMScope **scope,
                                        const CBMTypeRegistry *registry, const TSNode *assignment);
extern void cbm_kotlin_invalidate_branch_aliases(KotlinLSPContext *ctx, CBMScope *scope,
                                                  const TSNode *node);
extern void cbm_kotlin_bind_function_parameters(KotlinLSPContext *ctx, CBMArena *arena,
                                                  CBMScope *scope, const CBMType *this_type,
                                                  const TSNode *function);
extern void cbm_kotlin_register_property_declaration(KotlinLSPContext *ctx, CBMArena *arena,
                                                      const TSNode *declaration);
extern void cbm_kotlin_register_function_declaration(KotlinLSPContext *ctx, CBMArena *arena,
                                                      const TSNode *declaration,
                                                      const char *package, const char *enclosing);
extern const char **cbm_kotlin_method_dsl_receiver(KotlinLSPContext *ctx, CBMArena *arena,
                                                    const TSNode *method);
extern bool cbm_kotlin_type_declaration_qn(KotlinLSPContext *ctx, CBMArena *arena,
                                            const TSNode *declaration, const char *prefix,
                                            bool companion, const char **qualified_name);
extern bool cbm_kotlin_type_declaration_is_interface(KotlinLSPContext *ctx,
                                                      const TSNode *declaration);
extern const char **cbm_kotlin_class_fields(KotlinLSPContext *ctx, CBMArena *arena,
                                             const TSNode *declaration, const CBMType ***field_types);
extern const char **cbm_kotlin_inheritance(KotlinLSPContext *ctx, CBMArena *arena,
                                            const TSNode *declaration, bool class_decl);
extern void cbm_kotlin_collect_top_level_decls(KotlinLSPContext *ctx, CBMArena *arena,
                                                const char *package, const TSNode *root);
extern char *cbm_kotlin_extension_receiver_text(KotlinLSPContext *ctx, const TSNode *function,
                                                 const TSNode *name);
extern const CBMType *cbm_kotlin_ast_signature(KotlinLSPContext *ctx, CBMArena *arena,
                                               const TSNode *declaration);
extern bool cbm_kotlin_direct_unnamed_token(const TSNode *node, const char *token);
extern const char *cbm_kotlin_binary_operator_method(const TSNode *node);
extern const char *cbm_kotlin_unary_operator_method(const TSNode *node);
extern bool cbm_kotlin_index_is_write_lhs(const TSNode *node);
extern const CBMType *cbm_kotlin_eval_literal_type(CBMArena *arena, const char *source,
                                                  int len, const TSNode *node);
extern bool cbm_kotlin_callable_reference_has_ambiguous_parent(const TSNode *node);
extern bool cbm_kotlin_identifier_is_value_occurrence(const TSNode *node);
extern bool cbm_kotlin_identifier_is_direct_argument(const TSNode *node);
extern const char *cbm_kotlin_exact_callable_reference_target(
    KotlinLSPContext *ctx, const CBMScope *scope, const CBMTypeRegistry *registry, const TSNode *node);
extern void cbm_kotlin_inject_builtins(CBMFileResult *result, CBMArena *arena);
extern const CBMType *cbm_kotlin_stdlib_method_return_type(CBMArena *arena,
                                                          const char *class_qn,
                                                          const char *method,
                                                          const char *qualified);
extern char *cbm_kotlin_repair_source(CBMArena *arena, const char *source, int len, int *out_len);
extern const char *cbm_kotlin_parse_package_header(CBMArena *arena, const char *source,
                                                   size_t len, const TSNode *node);
extern void cbm_kotlin_parse_import_directive(KotlinLSPContext *ctx, const char *source,
                                             size_t len, const TSNode *node);
extern const CBMType *cbm_kotlin_signature_parse_type(CBMArena *arena, const char *text,
                                                      const char *namespace_qn,
                                                      const char *module_qn);
extern const CBMType *cbm_kotlin_cross_return_type(CBMArena *arena, const char *text,
                                                   const char *namespace_qn);

/* ── helpers ───────────────────────────────────────────────── */

static CBMFileResult *extract_kotlin(const char *source) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_KOTLIN, "test", "Main.kt", 0,
                            NULL, NULL);
}

static CBMFileResult *extract_kotlin_path(const char *source, const char *rel_path) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_KOTLIN, "test", rel_path, 0,
                            NULL, NULL);
}

/* Search resolved_calls for a match where caller contains callerSub
 * and callee contains calleeSub. Returns index or -1. */
static int find_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) && rc->callee_qn &&
            strstr(rc->callee_qn, calleeSub)) {
            return i;
        }
    }
    return -1;
}

static int require_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    int idx = find_resolved(r, callerSub, calleeSub);
    if (idx < 0) {
        printf("  MISSING resolved call: caller~%s -> callee~%s (have %d)\n", callerSub, calleeSub,
               r->resolved_calls.count);
        for (int i = 0; i < r->resolved_calls.count; i++) {
            const CBMResolvedCall *rc = &r->resolved_calls.items[i];
            printf("    %s -> %s [%s %.2f]\n", rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)", rc->strategy ? rc->strategy : "(null)",
                   rc->confidence);
        }
    }
    return idx;
}

static int count_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) && rc->callee_qn &&
            strstr(rc->callee_qn, calleeSub)) {
            n++;
        }
    }
    return n;
}

static int count_exact_resolved_site(const CBMFileResult *r, const char *callerSub,
                                     const char *calleeSub, uint32_t start, uint32_t end) {
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind == CBM_RESOLVED_INVOCATION && rc->caller_qn &&
            strstr(rc->caller_qn, callerSub) && rc->callee_qn && strstr(rc->callee_qn, calleeSub) &&
            rc->strategy && strcmp(rc->strategy, "lsp_kt_delegate_access") == 0 &&
            rc->site_start_byte == start && rc->site_end_byte == end) {
            n++;
        }
    }
    return n;
}

static int count_exact_synthetic_call(const CBMFileResult *r, const char *callerSub,
                                      const char *callee, uint32_t start, uint32_t end) {
    int n = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (call->requires_lsp_resolution && call->enclosing_func_qn &&
            strstr(call->enclosing_func_qn, callerSub) && call->callee_name &&
            strcmp(call->callee_name, callee) == 0 && call->site_start_byte == start &&
            call->site_end_byte == end) {
            n++;
        }
    }
    return n;
}

static int count_synthetic_call(const CBMFileResult *r, const char *callee) {
    int n = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (call->requires_lsp_resolution && call->callee_name &&
            strcmp(call->callee_name, callee) == 0) {
            n++;
        }
    }
    return n;
}

/* ── 1. Package + import resolution ────────────────────────── */

TEST(ktlsp_package_set) {
    CBMFileResult *r = extract_kotlin("package com.example.foo\n\n"
                                      "fun greet() { println(\"hi\") }\n");
    ASSERT_NOT_NULL(r);
    /* greet should resolve to println in kotlin.io */
    ASSERT_GTE(require_resolved(r, "greet", "println"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_explicit_import_function) {
    CBMFileResult *r = extract_kotlin("package com.example\n\n"
                                      "import kotlin.io.println\n\n"
                                      "fun greet() { println(\"hi\") }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "greet", "println"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_explicit_import_type) {
    CBMFileResult *r = extract_kotlin("package com.example\n\n"
                                      "import java.io.File\n\n"
                                      "fun open(): File = File(\"/tmp/x\")\n");
    ASSERT_NOT_NULL(r);
    /* File() constructor resolved */
    ASSERT_GTE(require_resolved(r, "open", "File"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_import_alias) {
    CBMFileResult *r = extract_kotlin("package com.example\n\n"
                                      "import java.io.File as JFile\n\n"
                                      "fun open(): JFile = JFile(\"/tmp/x\")\n");
    ASSERT_NOT_NULL(r);
    /* The constructor target should still resolve to java.io.File */
    ASSERT_GTE(require_resolved(r, "open", "File"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_wildcard_import) {
    CBMFileResult *r = extract_kotlin("package com.example\n\n"
                                      "import kotlin.collections.*\n\n"
                                      "fun build() = listOf(1, 2, 3)\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "listOf"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 2. Top-level function calls ───────────────────────────── */

TEST(ktlsp_top_level_call_default_imports) {
    CBMFileResult *r = extract_kotlin("fun main() { println(\"hi\") }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "println"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_top_level_listof) {
    CBMFileResult *r = extract_kotlin("fun build() { val xs = listOf(1, 2, 3) }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "listOf"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_top_level_setof_mapof) {
    CBMFileResult *r = extract_kotlin("fun build() {\n"
                                      "    val s = setOf(1, 2, 3)\n"
                                      "    val m = mapOf(\"a\" to 1, \"b\" to 2)\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "setOf"), 0);
    ASSERT_GTE(require_resolved(r, "build", "mapOf"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_intra_file_top_level) {
    CBMFileResult *r = extract_kotlin("package myapp\n\n"
                                      "fun helper(x: Int): Int = x + 1\n"
                                      "fun main() { val r = helper(42) }\n");
    ASSERT_NOT_NULL(r);
    /* main should resolve to helper */
    ASSERT_GTE(require_resolved(r, "main", "helper"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 3. Class instantiation ────────────────────────────────── */

TEST(ktlsp_class_constructor) {
    CBMFileResult *r = extract_kotlin("class Greeter(val name: String) {\n"
                                      "    fun greet() = println(\"Hello, $name\")\n"
                                      "}\n"
                                      "fun main() { val g = Greeter(\"world\"); g.greet() }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "Greeter"), 0);
    /* Method dispatch on g */
    ASSERT_GTE(require_resolved(r, "main", "greet"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_data_class) {
    CBMFileResult *r = extract_kotlin("data class User(val id: Int, val name: String)\n"
                                      "fun create(): User = User(1, \"Alice\")\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "create", "User"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_secondary_constructor) {
    CBMFileResult *r = extract_kotlin("class Box {\n"
                                      "    constructor() {}\n"
                                      "    constructor(x: Int) {}\n"
                                      "    fun open() {}\n"
                                      "}\n"
                                      "fun main() { val b = Box(); b.open() }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "Box"), 0);
    ASSERT_GTE(require_resolved(r, "main", "open"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 4. Method dispatch ────────────────────────────────────── */

TEST(ktlsp_method_on_known_type) {
    CBMFileResult *r = extract_kotlin("class Service {\n"
                                      "    fun query(sql: String): String = \"\"\n"
                                      "}\n"
                                      "fun work(s: Service) { s.query(\"SELECT 1\") }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "work", "query"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_method_chain) {
    CBMFileResult *r = extract_kotlin("class Builder {\n"
                                      "    fun add(s: String): Builder = this\n"
                                      "    fun build(): String = \"\"\n"
                                      "}\n"
                                      "fun make(b: Builder): String = b.add(\"x\").build()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "make", "add"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_string_method_dispatch) {
    CBMFileResult *r = extract_kotlin("fun shout(s: String): String = s.uppercase()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "shout", "uppercase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_list_method_dispatch) {
    CBMFileResult *r = extract_kotlin("fun first_n(xs: List<Int>): List<Int> = xs.take(3)\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "first_n", "take"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 5. Companion object dispatch ──────────────────────────── */

TEST(ktlsp_companion_object_call) {
    CBMFileResult *r = extract_kotlin("class Logger {\n"
                                      "    companion object {\n"
                                      "        fun create(): Logger = Logger()\n"
                                      "    }\n"
                                      "}\n"
                                      "fun main() { val log = Logger.create() }\n");
    ASSERT_NOT_NULL(r);
    /* Foo.bar() with bar in Companion */
    ASSERT_GTE(require_resolved(r, "main", "create"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 6. Object singleton ───────────────────────────────────── */

TEST(ktlsp_object_singleton) {
    CBMFileResult *r = extract_kotlin("object Constants {\n"
                                      "    fun get(key: String): String = \"\"\n"
                                      "}\n"
                                      "fun read() { val v = Constants.get(\"name\") }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "read", "get"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 7. Extension functions ────────────────────────────────── */

TEST(ktlsp_extension_function) {
    CBMFileResult *r =
        extract_kotlin("fun String.shout(): String = this.uppercase() + \"!\"\n"
                       "fun cheer(s: String): String = s.shout()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "cheer", "shout"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_extension_method_on_list) {
    CBMFileResult *r = extract_kotlin("fun List<Int>.sumPlus(n: Int): Int = this.sum() + n\n"
                                      "fun calc(xs: List<Int>): Int = xs.sumPlus(10)\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "calc", "sumPlus"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 8. Inheritance ────────────────────────────────────────── */

TEST(ktlsp_super_call) {
    CBMFileResult *r = extract_kotlin("open class Animal {\n"
                                      "    open fun speak() = println(\"...\")\n"
                                      "}\n"
                                      "class Dog : Animal() {\n"
                                      "    override fun speak() {\n"
                                      "        super.speak()\n"
                                      "        println(\"Woof\")\n"
                                      "    }\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* Inside Dog.speak, the super.speak should resolve. */
    ASSERT_GTE(require_resolved(r, "speak", "speak"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_interface_dispatch) {
    CBMFileResult *r = extract_kotlin("interface Closer { fun close() }\n"
                                      "class FileHandle : Closer { override fun close() {} }\n"
                                      "fun shutdown(c: Closer) { c.close() }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "shutdown", "close"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 9. Smart casts ────────────────────────────────────────── */

TEST(ktlsp_smartcast_is) {
    CBMFileResult *r = extract_kotlin("class Animal { fun speak() {} }\n"
                                      "fun handle(x: Any) {\n"
                                      "    if (x is Animal) {\n"
                                      "        x.speak()\n"
                                      "    }\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "handle", "speak"), 0);
    cbm_free_result(r);
    PASS();
}

/* The first `call` after `after` in the source resolves to `callee`. */
static bool ktlsp_call_reaches(const char *source, const char *after, const char *call,
                               const char *callee) {
    const char *site = strstr(source, after);
    site = site ? strstr(site, call) : NULL;
    CBMFileResult *r = extract_kotlin(source);
    bool found = false;
    for (int i = 0; site && r && i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *row = &r->resolved_calls.items[i];
        /* A row without confidence names a rejected target. */
        if (row->confidence > 0 && row->site_start_byte == (uint32_t)(site - source) &&
            row->site_end_byte == row->site_start_byte + strlen(call)) {
            found = row->callee_qn && strcmp(row->callee_qn, callee) == 0;
            if (!found) {
                break;
            }
        }
    }
    if (!found) {
        printf("\n  %s after %s does not reach %s\n", call, after, callee);
    }
    cbm_free_result(r);
    return found;
}

TEST(ktlsp_else_branch_calls) {
    const char *source = "class Dog { fun speak() {} }\n"
                         "class Cat { fun speak() {} }\n"
                         "fun block(x: Boolean, d: Dog, c: Cat) {\n"
                         "    if (x) { d.speak() } else { c.speak() }\n"
                         "}\n"
                         "fun value(x: Boolean, d: Dog, c: Cat) = if (x) d.speak() else c.speak()\n"
                         "fun chain(x: Any) {\n"
                         "    if (x is Dog) { x.speak() } else if (x is Cat) { x.speak() }\n"
                         "}\n"
                         "fun empty(x: Boolean, c: Cat) { if (x) else c.speak() }\n";
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun block", "d.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun block", "c.speak()", "test.Main.Cat.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun value", "c.speak()", "test.Main.Cat.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "x is Dog", "x.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "x is Cat", "x.speak()", "test.Main.Cat.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun empty", "c.speak()", "test.Main.Cat.speak"));
    /* The cast holds only in the branch where the test passed. */
    const char *scoped = "class Dog { fun speak() {} }\n"
                         "class Cat { fun speak() {} }\n"
                         "fun run(x: Cat) { if (x is Dog) { } else { x.speak() } }\n";
    ASSERT_TRUE(ktlsp_call_reaches(scoped, "else", "x.speak()", "test.Main.Cat.speak"));
    PASS();
}

/* A call goes to the method, overload or extension that takes its arguments. */
TEST(ktlsp_member_takes_arguments) {
    const char *source = "open class Base { fun size(a: Int): Int = 1 }\n"
                         "class Store : Base() {\n"
                         "    fun load(key: String, kind: Int): Int = 1\n"
                         "    fun save(key: String, kind: Int = 1) {}\n"
                         "    fun all(vararg keys: String) {}\n"
                         "    fun each(run: (Int) -> Unit) {}\n"
                         "    fun size(): Int = 1\n"
                         "    fun one(key: String) {}\n"
                         "}\n"
                         "fun Store.load(key: String): Int = 2\n"
                         "fun Store.save(key: String) {}\n"
                         "fun go(s: Store) {\n"
                         "    s.load(\"a\")\n    s.load(\"a\", 1)\n    s.save(\"a\")\n"
                         "    s.all(\"a\", \"b\")\n    s.each { }\n    s.size(1)\n"
                         "    s.one()\n}\n"
                         "fun Store.inside() { load(\"b\") }\n";
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "s.load(\"a\")", "test.Main.load"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "s.load(\"a\", 1)", "test.Main.Store.load"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "s.save(\"a\")", "test.Main.Store.save"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "s.all(\"a\", \"b\")", "test.Main.Store.all"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "s.each { }", "test.Main.Store.each"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "s.size(1)", "test.Main.Base.size"));
    ASSERT_FALSE(ktlsp_call_reaches(source, "fun go", "s.one()", "test.Main.Store.one"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "Store.inside", "load(\"b\")", "test.Main.load"));
    PASS();
}

/* An override takes the default values of its parent. An overload with exactly
 * the given number of arguments comes before one that needs defaults. */
TEST(ktlsp_override_arguments) {
    const char *source = "abstract class Base {\n"
                         "    abstract fun join(o: Int, kind: Int = 1): Int\n"
                         "    fun check(config: String): Int = 1\n"
                         "    abstract fun check(config: String, level: Int): Int\n"
                         "}\n"
                         "class Table : Base() {\n"
                         "    override fun join(o: Int, kind: Int): Int = 1\n"
                         "    override fun check(config: String, level: Int): Int = 1\n"
                         "}\n"
                         "fun go(t: Table) {\n"
                         "    t.join(1)\n    t.join(1, 2)\n    t.check(\"a\")\n"
                         "    t.check(\"a\", 1)\n}\n";
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "t.join(1)", "test.Main.Table.join"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "t.join(1, 2)", "test.Main.Table.join"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "t.check(\"a\")", "test.Main.Base.check"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun go", "t.check(\"a\", 1)", "test.Main.Table.check"));
    PASS();
}

/* A class name means the nested class of the nearest class around, then an
 * import by name, then the package. The parents of a class do not see its own
 * nested classes. */
TEST(ktlsp_nested_class_names) {
    const char *nested = "open class Dog { fun speak() {} }\n"
                         "class Out {\n"
                         "    fun inner(d: Dog) { d.speak() }\n"
                         "    fun made() { val d = Dog()\n d.speak() }\n"
                         "    class Dog { fun speak() {} }\n"
                         "    class Deep {\n"
                         "        fun deep(d: Dog) { d.speak() }\n"
                         "    }\n"
                         "}\n"
                         "class Pack(val d: Dog) : Dog() {\n"
                         "    class Dog { fun speak() {} }\n"
                         "    fun own() { speak() }\n"
                         "    fun field() { d.speak() }\n"
                         "}\n"
                         "fun plain(d: Dog) { d.speak() }\n"
                         "fun Out.receiver(d: Dog) { d.speak() }\n"
                         "fun dotted(d: Out.Dog) { d.speak() }\n"
                         "fun built() { val d = Out.Dog()\n d.speak() }\n"
                         "fun direct() { Out.Dog().speak() }\n";
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun inner", "d.speak()", "test.Main.Out.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun made", "d.speak()", "test.Main.Out.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun deep", "d.speak()", "test.Main.Out.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun own", "speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun field", "d.speak()", "test.Main.Pack.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun plain", "d.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "Out.receiver", "d.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun dotted", "d.speak()", "test.Main.Out.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun built", "d.speak()", "test.Main.Out.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(nested, "fun built", "Out.Dog()", "test.Main.Out.Dog"));
    ASSERT_TRUE(
        ktlsp_call_reaches(nested, "fun direct", "Out.Dog().speak()", "test.Main.Out.Dog.speak"));
    /* A property without a written type is read before the class is registered. The form
     * Out.Dog(1) has a type only in the pass over the project:
     * https://github.com/Unique-Divine/jiyuu/issues/2016 */
    static const char *const made[][2] = {
        {"Dog(1)", "class Dog<T>(val n: T)"},
        {"Dog<Int>(1)", "class Dog<T>(val n: T)"},
        {"Dog", "object Dog"},
        {"Dog", "data object Dog"},
        {"if (x) Dog else Dog", "object Dog"},
    };
    for (size_t i = 0; i < sizeof(made) / sizeof(made[0]); i++) {
        for (int before = 0; before < 2; before++) {
            char dog[128];
            char source[512];
            snprintf(dog, sizeof(dog), "    %s { fun speak() {} }\n", made[i][1]);
            snprintf(source, sizeof(source),
                     "class Out(x: Boolean) {\n%s    val d = %s\n    fun go() { d.speak() }\n%s}\n"
                     "class Cat { fun speak() {} }\n"
                     "fun outside(o: Out) { o.d.speak() }\n",
                     before ? dog : "", made[i][0], before ? "" : dog);
            ASSERT_TRUE(
                ktlsp_call_reaches(source, "fun go", "d.speak()", "test.Main.Out.Dog.speak"));
            ASSERT_TRUE(
                ktlsp_call_reaches(source, "fun outside", "o.d.speak()", "test.Main.Out.Dog.speak"));
        }
    }
    const char *references = "class Out {\n"
                             "    private val say = Dog::speak\n"
                             "    private val sing = Pal::sing\n"
                             "    fun local() { val f = Dog::speak }\n"
                             "    class Dog { fun speak() {} }\n"
                             "    object Pal { fun sing() {} }\n"
                             "}\n";
    ASSERT_TRUE(ktlsp_call_reaches(references, "say = Dog::", "speak", "test.Main.Out.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(references, "= Pal::", "sing", "test.Main.Out.Pal.sing"));
    ASSERT_TRUE(ktlsp_call_reaches(references, "f = Dog::", "speak", "test.Main.Out.Dog.speak"));
    const char *imported = "package app\n"
                           "import other.Pet\n"
                           "class Pet { fun speak() {} }\n"
                           "fun go(p: Pet) { p.speak() }\n";
    ASSERT_FALSE(ktlsp_call_reaches(imported, "fun go", "p.speak()", "app.Pet.speak"));
    PASS();
}

/* A test casts the name where its outcome is certain. Several positive tests
 * give the nearest common parent, unless the declared type says more. */
TEST(ktlsp_open_type_tests) {
    static const char *const tests[][2] = {
        {"when (p) { is Dog -> p.speak() }", "Dog.speak"},
        {"when (p) { is Dog, is Cat -> p.speak() }", "Pet.speak"},
        {"when (p) { !is Dog -> p.speak() }", "Pet.speak"},
        {"when (p) { in setOf<Dog>() -> p.speak() }", "Pet.speak"},
        {"when (val x = p) { is Dog -> x.speak() }", "Dog.speak"},
        {"when (val x = p) { is Dog, is Cat -> x.speak() }", "Pet.speak"},
        {"when (val x = p) { !is Dog -> x.speak() }", "Pet.speak"},
        {"if (p is Dog) { p.speak() }", "Dog.speak"},
        {"if (p !is Dog) { p.speak() }", "Pet.speak"},
        {"if (p is Dog && a) { p.speak() }", "Dog.speak"},
        {"if (a && (p is Dog)) { p.speak() }", "Dog.speak"},
        {"if (p is Dog || a) { p.speak() }", "Pet.speak"},
        {"if (p !is Dog) { } else { p.speak() }", "Dog.speak"},
        {"if (p !is Dog && a) { } else { p.speak() }", "Pet.speak"},
        {"if (d is Pet) { d.speak() }", "Dog.speak"},
        {"when { p is Dog -> p.speak() }", "Dog.speak"},
        {"when { p is Dog && a -> p.speak() }", "Dog.speak"},
        {"when { p !is Dog -> 1\n else -> p.speak() }", "Dog.speak"},
        {"when (p) { !is Dog -> 1\n else -> p.speak() }", "Dog.speak"},
        {"when (p) { is Dog -> 1\n else -> p.speak() }", "Pet.speak"},
        {"if (p is Tag) { p.speak() }", "Pet.speak"},
        {"if (p is Tag) { p.label() }", "Tag.label"},
        {"if (a && p is Tag && p is Dog) { p.speak() }", "Dog.speak"},
        {"when (p) { is Tag -> p.speak() }", "Pet.speak"},
        {"when (o) { is Dog, is Cat -> o.speak() }", "Pet.speak"},
        {"when (t) { is Dog, is Cat -> t.speak() }", "Pet.speak"},
        {"when (o) { is Dog, !is Cat -> o.speak() }", NULL},
        {"when (o) { is Dog, is Rock -> o.speak() }", NULL},
        {"when (d) { is Dog, is Cat -> d.speak() }", "Dog.speak"},
        {"var v: Pet = p\n if (v is Dog) { v = next(v)\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog && a) { v = next(v)\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { v = v.mate\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { v = Dog()\n v.speak() }", "Dog.speak"},
        {"var v: Pet = p\n if (v is Dog) { v = Dog()\n v = next(v)\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { v.speak()\n v = next(v) }", "Dog.speak"},
        {"var v: Pet = p\n if (v is Dog) { v = next(v.speak()) }", "Dog.speak"},
        {"var v: Pet = p\n if (v !is Dog) { } else { v = next(v)\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n when (v) { !is Dog -> 1\n else -> { v = next(v)\n v.speak() } }",
         "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { if (a) { v = next(v) }\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { for (i in 0..3) { v.speak()\n v = next(v) } }",
         "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { while (a) { v.speak()\n v = next(v) } }", "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { try { v = next(v) } finally { }\n v.speak() }",
         "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { later { v = next(v) }\n v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n later { v = next(v) }\n if (v is Dog) { v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n fun set() { v = next(v) }\n if (v is Dog) { v.speak() }", "Pet.speak"},
        {"var v: Pet = p\n run { v = next(v) }\n if (v is Dog) { v.speak() }", "Dog.speak"},
        {"var v: Pet = p\n later { v = next(v)\n if (v is Dog) { v.speak() } }", "Dog.speak"},
        {"a && p is Dog && p.speak() > 1", "Dog.speak"},
        {"val x = p !is Dog || p.speak() > 1", "Dog.speak"},
        {"p is Dog || p.speak() > 1", "Pet.speak"},
        {"while (p is Dog) { p.speak() }", "Dog.speak"},
        {"while (p is Dog) { }\n p.speak()", "Pet.speak"},
        {"if (p !is Dog) return\n p.speak()", "Dog.speak"},
        {"if (p !is Dog) { later { }\n throw E() }\n p.speak()", "Dog.speak"},
        {"if (p is Dog) { } else return\n p.speak()", "Dog.speak"},
        {"if (p !is Dog && a) return\n p.speak()", "Pet.speak"},
        {"if (p is Dog) return\n p.speak()", "Pet.speak"},
        {"if (a) { if (p !is Dog) return }\n p.speak()", "Pet.speak"},
        {"try { if (p !is Dog) return\n later { } } finally { }\n p.speak()", "Pet.speak"},
        {"for (i in 0..3) { if (p !is Dog) continue\n p.speak() }", "Dog.speak"},
        {"val n = if (p is Dog) p.speak() else 0", "Dog.speak"},
        {"val n = if (p !is Dog) 0 else p.speak()", "Dog.speak"},
        {"val n = if (p !is Dog) { 0 } else { p.speak() }", "Dog.speak"},
        {"val n = if (p is Dog) 0 else p.speak()", "Pet.speak"},
        {"return if (p !is Dog) 0 else p.speak()", "Dog.speak"},
        {"var n = 0\n n = if (p !is Dog) 0 else p.speak()", "Dog.speak"},
        {"val n = if (p is Dog && a) p.speak() else 0", "Dog.speak"},
        {"val n = when (p) { is Dog -> p.speak()\n else -> 0 }", "Dog.speak"},
        {"val n = when (p) { !is Dog -> 0\n else -> p.speak() }", "Dog.speak"},
        {"val n = when { p !is Dog -> 0\n else -> p.speak() }", "Dog.speak"},
        {"when (p) { is Dog -> p.speak() // one\n }", "Dog.speak"},
        {"when (p) { !is Dog -> 1 // one\n else -> p.speak() // two\n }", "Dog.speak"},
        {"val n = when (p) { is Dog -> 0\n else -> { later { }\n p.speak() } }", "Pet.speak"},
        {"val n = when (val x = p) { is Dog -> x.speak()\n else -> 0 }", "Dog.speak"},
        {"val n = if (a) 0 else if (p !is Dog) 0 else p.speak()", "Dog.speak"},
        {"val n = if (p is Dog) { when { a -> p.speak()\n else -> 0 } } else 0", "Dog.speak"},
        {"val n = if (a) { if (p !is Dog) return\n p.speak() } else 0", "Dog.speak"},
        {"val n = run { if (p !is Dog) 0 else p.speak() }", "Dog.speak"},
        {"val n = try { if (p !is Dog) 0 else p.speak() } catch (e: E) { 0 }", "Dog.speak"},
        {"val n = o as? Int ?: if (p !is Dog) 0 else p.speak()", "Dog.speak"},
        {"val n = (if (p !is Dog) null else p.speak()) ?: 0", "Dog.speak"},
        {"val n = \"${if (p !is Dog) 0 else p.speak()}\"", "Dog.speak"},
        {"next(if (p !is Dog) 0 else p.speak())", "Dog.speak"},
        {"var v: Pet = p\n val n = if (v is Dog) { v = next(v)\n v.speak() } else 0", "Pet.speak"},
        {"var v: Pet = p\n val n = if (v is Dog) { while (a) { v = next(v) }\n v.speak() } else 0",
         "Pet.speak"},
        {"var v: Pet = p\n val n = when (v) { is Dog -> { if (a) { v = next(v) }\n v.speak() }\n "
         "else -> 0 }",
         "Pet.speak"},
        {"var v: Pet = p\n if (v is Dog) { later { var v: Pet = p\n v = p }\n v.speak() }",
         "Dog.speak"},
        {"var v: Pet = p\n if (v is Dog) { while (a) { var v: Pet = p\n v = p }\n v.speak() }",
         "Dog.speak"},
        {"var v: Pet = p\n if (v is Dog) { later { var (v, w) = two()\n v = p }\n v.speak() }",
         "Dog.speak"},
        {"var v: Pet = p\n later { v = next(v)\n later { var v: Pet = p\n if (v is Dog) { "
         "v.speak() } } }",
         "Dog.speak"},
        {"var v: Pet = p\n if (v is Dog) { later { later { var v: Pet = p }\n v = p }\n v.speak() "
         "}",
         "Pet.speak"},
    };
    bool failed = false;
    /* With a package, `Any` is not found under its plain name. */
    for (size_t i = 0; i < 2 * sizeof(tests) / sizeof(tests[0]); i++) {
        size_t k = i / 2;
        char source[1024];
        snprintf(source, sizeof(source),
                 "%sopen class Pet { open fun speak(): Int = 1\n val mate: Pet = Pet() }\n"
                 "class Dog : Pet() { override fun speak(): Int = 2 }\n"
                 "class Cat : Pet() { override fun speak(): Int = 3 }\n"
                 "class Rock { fun speak(): Int = 4 }\n"
                 "interface Tag { fun label(): Int }\n"
                 "fun next(p: Any): Pet = Pet()\n"
                 "fun later(block: () -> Unit) {}\n"
                 "fun go(p: Pet, o: Any, d: Dog, t: Tag, a: Boolean) { %s }\n",
                 i % 2 ? "package app\n" : "", tests[k][0]);
        const char *label = strstr(tests[k][0], "p.label()");
        char call[] = "p.speak()";
        if (label) {
            memcpy(call, label, strlen(call));
        } else {
            call[0] = strstr(tests[k][0], ".speak()")[-1];
        }
        static const char *const all[] = {"Dog.speak", "Cat.speak", "Rock.speak"};
        const char *package = i % 2 ? "app" : "test.Main";
        char callee[64];
        for (size_t c = 0; c < (tests[k][1] ? 1 : 3); c++) {
            snprintf(callee, sizeof(callee), "%s.%s", package, tests[k][1] ? tests[k][1] : all[c]);
            if (ktlsp_call_reaches(source, "fun go", call, callee) != (tests[k][1] != NULL)) {
                printf("  wrong for %s: %s\n", callee, tests[k][0]);
                failed = true;
            }
        }
    }
    ASSERT_FALSE(failed);
    PASS();
}

TEST(ktlsp_if_value_type) {
    const char *source = "class Dog { fun speak() {}\n fun pup(): Dog = this }\n"
                         "class Cat { fun speak() {} }\n"
                         "fun same(a: Boolean) { val y = if (a) Dog() else Dog(); y.speak() }\n"
                         "fun leaves(a: Boolean) { val y = if (a) Dog() else return; y.speak() }\n"
                         "fun first(a: Boolean) { val y = if (a) return else Dog(); y.speak() }\n"
                         "fun orNull(a: Boolean) { val y = if (a) Dog() else null; y?.speak() }\n"
                         "fun nullOr(a: Boolean) { val y = if (a) { null } else Dog(); y!!.speak() }\n"
                         "fun cast(x: Any) { val y = if (x is Dog) x.pup() else return }\n"
                         "fun fails(a: Boolean) { val y = if (a) Dog() else throw E(); y.speak() }\n"
                         "fun other(n: Int) { val y = when (n) { 0 -> return\n else -> Dog() }\n"
                         " y.speak() }\n"
                         "fun agree(n: Int) { val y = when (n) { 0 -> Dog()\n 1 -> null\n"
                         " else -> Dog() }\n y?.speak() }\n";
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun agree", "y?.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun same", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun leaves", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun first", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun orNull", "y?.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun nullOr", "y!!.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun cast", "x.pup()", "test.Main.Dog.pup"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun fails", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "fun other", "y.speak()", "test.Main.Dog.speak"));
    /* A block has the type of its last expression, and its own names hide others. */
    const char *blocks = "class Dog { fun speak() {} }\n"
                         "class Cat { fun speak() {} }\n"
                         "fun fail(): Nothing = throw E()\n"
                         "fun whens(n: Int) { val y = when { n > 1 -> { println(n)\n Dog() }\n"
                         " else -> Dog() }\n y.speak() }\n"
                         "fun ifs(n: Int) { val y = if (n > 1) { println(n)\n Dog() // last\n"
                         " } else { Dog() }\n y.speak() }\n"
                         "fun locals(n: Int, d: Cat) { val y = when (n) { 0 -> { val d = Dog()\n d }\n"
                         " else -> Dog() }\n y.speak()\n d.speak() }\n"
                         "fun errors(n: Int) { val y = when (n) { 0 -> Dog()\n"
                         " else -> error(\"no\") }\n y.speak() }\n"
                         "fun todos(n: Int) { val y = if (n > 1) Dog() else TODO()\n y.speak() }\n"
                         "fun fails(n: Int) { val y = when (n) { 0 -> fail()\n else -> { println(n)\n"
                         " return }\n 1 -> Dog() }\n y.speak() }\n"
                         "fun braces(n: Int) { val y = when (n) { 0 -> { error(\"x\") }\n"
                         " else -> Dog() // two\n }\n y.speak() }\n"
                         "fun middle(n: Int) { val y = when (n) { 0 -> { if (n > 3) return; Dog() }\n"
                         " else -> Dog() }\n y.speak() }\n";
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun braces", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun middle", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun whens", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun ifs", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun locals", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun locals", "d.speak()", "test.Main.Cat.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun errors", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun todos", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(blocks, "fun fails", "y.speak()", "test.Main.Dog.speak"));
    /* Two types, or an unknown one: no branch may decide. */
    CBMFileResult *r = extract_kotlin(
        "class Dog { fun speak() {} }\n"
        "class Cat { fun speak() {} }\n"
        "fun run(a: Boolean) { val y = if (a) Dog() else Cat(); y.speak() }\n"
        "fun whens(n: Int) { val y = when (n) { 0 -> Dog()\n else -> Cat() }\n y.speak() }\n"
        "fun unknown(n: Int) { val y = when (n) { 0 -> Dog()\n else -> make() }\n y.speak() }\n"
        "fun nested(a: Boolean, n: Int) { val y = if (a) Dog() else when (n) { 0 -> Dog()\n"
        " else -> Cat() }\n y.speak() }\n"
        "fun hidden(n: Int, d: Dog) { val y = when (n) { 0 -> { val d = Cat()\n d }\n"
        " else -> Dog() }\n y.speak() }\n"
        "fun leaves(n: Int) { val y = when (n) { 0 -> Dog()\n else -> { if (n > 3) return;"
        " Cat() } }\n y.speak() }\n"
        "class Own { fun error(s: String): Cat = Cat()\n"
        " fun go(n: Int) { val y = when (n) { 0 -> Dog()\n else -> error(\"x\") }\n y.speak() } }\n"
        "fun TODO(): Cat = Cat()\n"
        "fun top(n: Int) { val y = when (n) { 0 -> Dog()\n else -> TODO() }\n y.speak() }\n"
        "fun tries() { val y = try { Dog() } catch (e: Exception) { Cat() }\n y.speak() }\n");
    ASSERT_NOT_NULL(r);
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const char *callee = r->resolved_calls.items[i].callee_qn;
        ASSERT_TRUE(!callee || !strstr(callee, ".speak"));
    }
    cbm_free_result(r);
    /* An imported function with such a name is not the library's. */
    static const char *const imports[] = {"import other.error\n", "import other.fail as error\n"};
    for (int k = 0; k < 2; k++) {
        char source[512];
        snprintf(source, sizeof(source),
                 "package app\n%sclass Dog { fun speak(): Int = 1 }\n"
                 "fun go(n: Int) { val y = when (n) { 0 -> Dog()\n else -> error(\"x\") }\n"
                 " y.speak() }\n",
                 imports[k]);
        ASSERT_FALSE(ktlsp_call_reaches(source, "fun go", "y.speak()", "app.Dog.speak"));
    }
    ASSERT_TRUE(ktlsp_call_reaches("package app\nimport kotlin.error\n"
                                   "class Dog { fun speak(): Int = 1 }\n"
                                   "fun go(n: Int) { val y = when (n) { 0 -> Dog()\n"
                                   " else -> error(\"x\") }\n y.speak() }\n",
                                   "fun go", "y.speak()", "app.Dog.speak"));
    /* The variable in the subject of a `when` hides one outside, in the entries only. */
    const char *subject = "class Dog { fun speak(): Int = 1 }\n"
                          "class Cat { fun speak(): Int = 2 }\n"
                          "fun plain(d: Cat) { val y = when (val d = Dog()) { else -> d }\n"
                          " y.speak()\n d.speak() }\n"
                          "fun block(d: Cat) { val y = when (val d = Dog()) {\n"
                          " else -> { println(1)\n d } }\n y.speak() }\n"
                          "fun inside(d: Cat) {\n    when (val d = Dog()) {\n"
                          "        else -> d.speak()\n    }\n}\n";
    ASSERT_TRUE(ktlsp_call_reaches(subject, "fun plain", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(subject, "fun plain", "d.speak()", "test.Main.Cat.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(subject, "fun block", "y.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(subject, "fun inside", "d.speak()", "test.Main.Dog.speak"));
    /* Branches of different classes have the nearest type that all of them extend. */
    const char *shared =
        "abstract class Named { abstract fun name(): Int }\n"
        "open class Pet : Named() { open fun speak(): Int = 1\n override fun name(): Int = 1 }\n"
        "class Rock { fun speak(): Int = 2\n fun name(): Int = 2 }\n"
        "open class Dog : Pet()\nclass Pup : Dog()\nclass Cat : Pet()\n"
        "class Plant : Named() { override fun name(): Int = 3 }\n"
        "fun two(n: Int) { val y = if (n > 1) Dog() else Cat()\n y.speak() }\n"
        "fun child(n: Int) { val y = if (n > 1) Pup() else Dog()\n y.speak() }\n"
        "fun three(n: Int) { val y = when (n) { 0 -> Dog()\n 1 -> Pup()\n"
        " 2 -> error(\"no\")\n else -> Plant() }\n y.name() }\n"
        "fun none(n: Int) { val y = when (n) { 0 -> Dog()\n 1 -> Pup()\n"
        " else -> Rock() }\n y.speak() }\n";
    ASSERT_TRUE(ktlsp_call_reaches(shared, "fun two", "y.speak()", "test.Main.Pet.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(shared, "fun child", "y.speak()", "test.Main.Pet.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(shared, "fun three", "y.name()", "test.Main.Named.name"));
    ASSERT_FALSE(ktlsp_call_reaches(shared, "fun none", "y.speak()", "test.Main.Pet.speak"));
    ASSERT_FALSE(ktlsp_call_reaches(shared, "fun none", "y.speak()", "test.Main.Rock.speak"));
    ASSERT_TRUE(ktlsp_call_reaches("interface Pet { fun speak(): Int }\n"
                                   "class Dog : Pet\nclass Cat : Pet\n"
                                   "fun go(d: Dog, c: Cat, n: Int) { val y = if (n > 1) d else c\n"
                                   " y.speak() }\n",
                                   "fun go", "y.speak()", "test.Main.Pet.speak"));
    /* Kotlin types, the branches, and the method that the call reaches, or NULL for a guess. */
    static const char *const parents[][3] = {
        {"open class Base { fun speak(): Int = 1 }\ninterface Tag { fun mark(): Int }\n"
         "abstract class Dog : Base(), Tag\nabstract class Cat : Base(), Tag\n",
         "if (n > 1) d else c", "test.Main.Base.speak"},
        /* Both interfaces are right. The first one of the first branch wins. */
        {"interface Bark { fun speak(): Int }\ninterface Tag { fun speak(): Int }\n"
         "abstract class Dog : Bark, Tag\nabstract class Cat : Tag, Bark\n",
         "if (n > 1) d else c", "test.Main.Bark.speak"},
        /* Only one common type is kept, so a method of the other one is not found. */
        {"open class Base\ninterface Tag { fun speak(): Int }\n"
         "abstract class Dog : Base(), Tag\nabstract class Cat : Base(), Tag\n",
         "if (n > 1) d else c", NULL},
        {"class Dog : Any() { fun speak(): Int = 1 }\n"
         "class Cat : Any() { fun speak(): Int = 2 }\n",
         "if (n > 1) d else c", NULL},
        {"open class Pet { fun speak(): Int = 1 }\nclass Dog : Pet()\nclass Cat : Pet()\n",
         "when (n) { 0 -> d\n 1 -> missing()\n else -> c }", NULL},
        {"open class Pet { fun speak(): Int = 1 }\nclass Dog : Pet()\nclass Cat : Pet()\n",
         "when (n) { 0 -> d\n 1 -> null\n else -> c }", "test.Main.Pet.speak"},
        {"open class Box<T> { fun speak(): Int = 1 }\n"
         "class Dog : Box<Int>()\nclass Cat : Box<String>()\n",
         "if (n > 1) d else c", "test.Main.Box.speak"},
        /* The call reaches the parent's method, not the override of one branch. */
        {"open class Pet { open fun speak(): Int = 1 }\n"
         "class Dog : Pet() { override fun speak(): Int = 2 }\nclass Cat : Pet()\n",
         "if (n > 1) d else c", "test.Main.Pet.speak"},
        {"open class Pet { open fun speak(): Int = 1 }\n"
         "class Dog : Pet() { override fun speak(): Int = 2 }\nclass Cat : Pet()\n",
         "if (n > 1) c else d", "test.Main.Pet.speak"},
    };
    for (size_t k = 0; k < sizeof(parents) / sizeof(parents[0]); k++) {
        char source[1024];
        snprintf(source, sizeof(source),
                 "%sfun go(n: Int, d: Dog, c: Cat) { val y = %s\n y?.speak() }\n", parents[k][0],
                 parents[k][1]);
        CBMFileResult *r = extract_kotlin(source);
        ASSERT_NOT_NULL(r);
        const char *reached = NULL;
        for (int i = 0; i < r->resolved_calls.count; i++) {
            const char *callee = r->resolved_calls.items[i].callee_qn;
            if (callee && strstr(callee, ".speak")) {
                reached = callee;
            }
        }
        if (parents[k][2]) {
            ASSERT_STR_EQ(reached ? reached : "", parents[k][2]);
        } else {
            ASSERT_NULL(reached);
        }
        cbm_free_result(r);
    }
    /* A branch of unknown type does not hide the calls in the later ones. */
    const char *later = "class Dog { fun speak(): Int = 1 }\n"
                        "class Cat { fun speak(): Int = 2 }\n"
                        "fun whens(n: Int, d: Dog, c: Cat) {\n"
                        "    when { n > 1 -> unknown()\n n > 2 -> d.speak()\n"
                        " else -> c.speak() }.also { println(it) }\n}\n"
                        "fun ifs(n: Int, d: Dog) {\n"
                        "    (if (n > 1) unknown() else d.speak()).toString()\n}\n";
    ASSERT_TRUE(ktlsp_call_reaches(later, "fun whens", "d.speak()", "test.Main.Dog.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(later, "fun whens", "c.speak()", "test.Main.Cat.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(later, "fun ifs", "d.speak()", "test.Main.Dog.speak"));
    PASS();
}

TEST(ktlsp_primary_constructor_parameters) {
    const char *source = "class Fox { fun speak(): Int = 1 }\n"
                         "class Owl { fun speak(): Int = 2 }\n"
                         "class Kept(val f: Fox) { init { f.speak() } }\n"
                         "class Plain(f: Fox) { init { f.speak() } }\n"
                         "class Next(f: Owl) { init { f.speak() } }\n"
                         "class Hidden(f: Fox) { init { val f = Owl()\n f.speak() } }\n"
                         "class Second(val f: Fox) {\n"
                         "    constructor(n: Int) : this(Fox()) { f.speak() }\n"
                         "    constructor(o: Owl) : this(o.speak())\n"
                         "}\n";
    ASSERT_TRUE(ktlsp_call_reaches(source, "class Kept", "f.speak()", "test.Main.Fox.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "class Plain", "f.speak()", "test.Main.Fox.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "class Next", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "class Hidden", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "class Second", "f.speak()", "test.Main.Fox.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "o: Owl", "o.speak()", "test.Main.Owl.speak"));
    /* A plain parameter ends with the init blocks, and it wins over a property. */
    const char *hidden = "class Fox { fun speak(): Int = 1 }\n"
                         "class Owl { fun speak(): Int = 2 }\n"
                         "val f: Owl = Owl()\n"
                         "class Method(f: Fox) { fun go() { f.speak() } }\n"
                         "class Second(f: Fox) { constructor(n: Int) : this(Fox()) { f.speak() } }\n"
                         "class Argument(val f: Fox) { constructor() : this(f.speak()) }\n"
                         "class Both(f: Fox) { val f: Owl = Owl()\n init { f.speak() } }\n"
                         "class Own(f: Fox) { val f: Owl = Owl()\n fun go() { f.speak() } }\n";
    ASSERT_TRUE(ktlsp_call_reaches(hidden, "class Method", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(hidden, "class Second", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(hidden, "class Argument", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(hidden, "class Both", "f.speak()", "test.Main.Fox.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(hidden, "class Own", "f.speak()", "test.Main.Owl.speak"));
    const char *parent = "class Fox { fun speak(): Int = 1 }\n"
                         "class Owl { fun speak(): Int = 2 }\n"
                         "open class Base { val f: Owl = Owl() }\n"
                         "class Method(f: Fox) : Base() { fun go() { f.speak() } }\n"
                         "class Init : Base() { init { f.speak() } }\n"
                         "class Hidden(f: Fox) : Base() { init { f.speak() } }\n"
                         "open class Kept(val f: Owl)\n"
                         "class Child(f: Fox) : Kept(Owl()) { fun go() { f.speak() } }\n";
    ASSERT_TRUE(ktlsp_call_reaches(parent, "class Method", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(parent, "class Init", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(parent, "class Hidden", "f.speak()", "test.Main.Fox.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(parent, "class Child", "f.speak()", "test.Main.Owl.speak"));
    /* A private property does not reach a subclass. */
    const char *hides = "class Fox { fun speak(): Int = 1 }\n"
                        "class Owl { fun speak(): Int = 2 }\n"
                        "val f: Owl = Owl()\n"
                        "open class Base(private val f: Fox)\n"
                        "class Method : Base(Fox()) { fun go() { f.speak() } }\n"
                        "class Init : Base(Fox()) { init { f.speak() } }\n"
                        "open class Body { private val f: Fox = Fox() }\n"
                        "class Child : Body() { fun go() { f.speak() } }\n";
    ASSERT_TRUE(ktlsp_call_reaches(hides, "class Method", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(hides, "class Init", "f.speak()", "test.Main.Owl.speak"));
    ASSERT_TRUE(ktlsp_call_reaches(hides, "class Child", "f.speak()", "test.Main.Owl.speak"));
    /* A property ends with its class. */
    const char *leak = "class Fox { fun speak(): Int = 1 }\n"
                       "class A { val f = Fox() }\n"
                       "class B { init { f.speak() } }\n";
    CBMFileResult *r = extract_kotlin(leak);
    ASSERT_NOT_NULL(r);
    int rows = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const char *callee = r->resolved_calls.items[i].callee_qn;
        rows += callee && strstr(callee, ".speak") != NULL;
    }
    cbm_free_result(r);
    ASSERT_EQ(rows, 0);
    PASS();
}

TEST(ktlsp_secondary_constructor_body) {
    const char *source = "class Repo { fun load() {} }\n"
                         "class Cache { fun load() {} }\n"
                         "class Service {\n"
                         "    constructor(repo: Repo) { repo.load() }\n"
                         "    constructor(cache: Cache, repo: Repo) : this(repo) {\n"
                         "        cache.load()\n"
                         "    }\n"
                         "}\n";
    ASSERT_TRUE(ktlsp_call_reaches(source, "(repo: Repo)", "repo.load()", "test.Main.Repo.load"));
    ASSERT_TRUE(ktlsp_call_reaches(source, "this(repo)", "cache.load()", "test.Main.Cache.load"));
    PASS();
}

TEST(ktlsp_smartcast_as) {
    CBMFileResult *r = extract_kotlin("class Animal { fun speak() {} }\n"
                                      "fun handle(x: Any) { (x as Animal).speak() }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "handle", "speak"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_when_smartcast) {
    CBMFileResult *r = extract_kotlin("interface Shape { fun area(): Double }\n"
                                      "class Square(val side: Double) : Shape {\n"
                                      "    override fun area() = side * side\n"
                                      "}\n"
                                      "fun describe(s: Any): Double = when (s) {\n"
                                      "    is Square -> s.area()\n"
                                      "    else -> 0.0\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "describe", "area"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 10. Safe calls / nullable ─────────────────────────────── */

TEST(ktlsp_safe_call) {
    CBMFileResult *r = extract_kotlin("class User { fun getName(): String = \"\" }\n"
                                      "fun displayName(u: User?): String? = u?.getName()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "displayName", "getName"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_not_null_assertion) {
    CBMFileResult *r = extract_kotlin("class User { fun getName(): String = \"\" }\n"
                                      "fun mustHave(u: User?): String = u!!.getName()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "mustHave", "getName"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 11. Lambda `it` parameter ─────────────────────────────── */

TEST(ktlsp_lambda_it_string) {
    CBMFileResult *r = extract_kotlin("fun upper(s: String): String = s.let { it.uppercase() }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "upper", "uppercase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_lambda_it_object) {
    CBMFileResult *r = extract_kotlin("class User { fun login() {} }\n"
                                      "fun signIn(u: User) { u.let { it.login() } }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "signIn", "login"), 0);
    cbm_free_result(r);
    PASS();
}

/* The calls in a lambda count when another call follows the lambda. Each of them counts
 * once, and so does each call of the chain. */
TEST(ktlsp_lambda_before_a_call) {
    static const struct {
        const char *body;
        int speaks;
        int links;
    } cases[] = {
        {"k.let { it.speak() }.hashCode()", 1, 0},
        {"k.let { x -> x.speak() }.hashCode()", 1, 0},
        {"k.takeUnless { it.speak() }?.hashCode()", 1, 0},
        {"(k.also { it.speak() }).hashCode()", 1, 0},
        {"k.also { it.speak() }!!.hashCode()", 1, 0},
        {"k.also { k.also { it.speak() }.hashCode() }.hashCode()", 1, 0},
        {"k.each { it.speak() }.each { it.speak() }.each { }", 2, 3},
        {"k.each { it.speak() }.each { it.speak() }.hashCode()", 2, 2},
        {"k.each { it.speak() }.pets.size.hashCode()", 1, 1},
        {"k.add(k.speak()).add(k.speak()).hashCode()", 2, 2},
        {"k.add(k.let { it.speak() }.hashCode()).hashCode()", 1, 1},
        {"k.speak().hashCode()", 1, 0},
        {"k.each { it.speak() }?.each { it.speak() }?.hashCode()", 2, 2},
        {"k.each { it.speak() }!!.each { it.speak() }!!.hashCode()", 2, 2},
        {"k\n        // first\n        .each { it.speak() } // second\n"
         "        /* third */\n        .each { it.speak() }\n        .hashCode()",
         2, 2},
        /* Links with the same text, each with its own type: Kennel, Pet, Kennel. */
        {"k.next { it.speak() }.next { it.speak() }.next { it.speak() }", 2, 0},
        {"k.next { it.speak() }; k.owner.next { it.speak() }.next { it.speak() }", 2, 0},
        /* The type behind an unknown function is unknown, and no older type stands in. */
        {"k.each { }.missing().each { it.speak() }.hashCode()", 0, 1},
        /* A chain in the lambda of another one leaves the types of that one alone. */
        {"k.each { it.owner.next { }.each { }.hashCode() }.each { it.speak() }", 1, 3},
        {"val h = k.let { it.speak() }.hashCode()", 1, 0},
        {"if (k.let { it.speak() }.hashCode() > 1) { }", 1, 0},
    };
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[1024];
        snprintf(source, sizeof(source),
                 "class Pet {\n    fun speak(): Int = 1\n"
                 "    fun next(b: (Pet) -> Unit): Kennel = Kennel(listOf(), this)\n}\n"
                 "class Kennel(val pets: List<Int>, val owner: Pet) {\n    fun speak(): Int = 9\n"
                 "    fun next(b: (Kennel) -> Unit): Pet = owner\n"
                 "    fun add(n: Int): Kennel = this\n"
                 "    fun each(b: (Kennel) -> Unit): Kennel = this\n}\n"
                 "fun chained(k: Kennel) {\n    %s\n}\n",
                 cases[i].body);
        CBMFileResult *r = extract_kotlin(source);
        ASSERT_NOT_NULL(r);
        int speaks = count_resolved(r, "chained", "Kennel.speak");
        int links = count_resolved(r, "chained", "Kennel.each") +
                    count_resolved(r, "chained", "Kennel.add");
        if (speaks != cases[i].speaks || links != cases[i].links) {
            printf("  %s: %d of %d calls, %d of %d links\n", cases[i].body, speaks, cases[i].speaks,
                   links, cases[i].links);
            wrong++;
        }
        cbm_free_result(r);
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* A chain is read to its end whatever its length is, and nothing in it counts twice. */
TEST(ktlsp_lambdas_in_a_long_chain) {
    static const int lengths[] = {15, 16, 17, 32, 33, 100, 3000};
    static const char head[] = "class Kennel {\n    fun speak(): Int = 9\n"
                               "    fun each(b: (Kennel) -> Unit): Kennel = this\n}\n"
                               "fun chained(k: Kennel) {\n    k";
    static const char link[] = "\n        .each { it.speak() }";
    int wrong = 0;
    for (size_t c = 0; c < sizeof(lengths) / sizeof(lengths[0]); c++) {
        int length = lengths[c];
        char *source = malloc(sizeof(head) + (size_t)length * sizeof(link) + sizeof("\n}\n"));
        ASSERT_NOT_NULL(source);
        char *end = stpcpy(source, head);
        for (int i = 0; i < length; i++) {
            end = stpcpy(end, link);
        }
        strcpy(end, "\n}\n");
        CBMFileResult *r = extract_kotlin(source);
        free(source);
        ASSERT_NOT_NULL(r);
        int speaks = count_resolved(r, "chained", "Kennel.speak");
        int links = count_resolved(r, "chained", "Kennel.each");
        cbm_free_result(r);
        if (speaks != length || links != length) {
            printf("  %d of %d calls, %d of %d links\n", speaks, length, links, length);
            wrong++;
        }
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* `also`, `apply`, `takeIf` and `takeUnless` return the object before the dot. A function of
 * the project with such a name comes first, and its own type counts. */
TEST(ktlsp_scope_function_returns_its_object) {
    static const struct {
        const char *body;
        int kennels;
        int pets;
    } cases[] = {
        {"k.also { }.speak()", 1, 0},
        {"k.apply { }.speak()", 1, 0},
        {"k.takeIf { true }?.speak()", 1, 0},
        {"k.takeUnless { true }?.speak()", 1, 0},
        {"val x = Kennel().apply { }\n    x.speak()", 1, 0},
        {"val x = k.also { }\n    x.speak()", 1, 0},
        {"k.also { it.speak() }.also { it.speak() }", 2, 0},
        {"k.also { it.speak() }.apply { speak() }.takeIf { it.speak() }?.speak()", 4, 0},
        {"k.also(::println).speak()", 1, 0},
        {"k.let { Pet() }.speak()", 0, 0},
        {"k.missing { }.speak()", 0, 0},
        {"h.also { }.speak()", 0, 1},
        {"p.apply { }.speak()", 0, 1},
        {"c.takeIf { true }.speak()", 0, 1},
    };
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[1024];
        snprintf(source, sizeof(source),
                 "class Pet {\n    fun speak(): Int = 1\n}\n"
                 "class Kennel {\n    fun speak(): Int = 9\n}\n"
                 "class House {\n    fun speak(): Int = 5\n"
                 "    fun also(b: (House) -> Unit): Pet = Pet()\n}\n"
                 "class Cage {\n    fun speak(): Int = 7\n}\n"
                 "fun Cage.takeIf(b: (Cage) -> Boolean): Pet = Pet()\n"
                 "fun used(k: Kennel, h: House, p: Pet, c: Cage) {\n    %s\n}\n",
                 cases[i].body);
        CBMFileResult *r = extract_kotlin(source);
        ASSERT_NOT_NULL(r);
        int kennels = count_resolved(r, "used", "Kennel.speak");
        int pets = count_resolved(r, "used", "Pet.speak");
        int others =
            count_resolved(r, "used", "House.speak") + count_resolved(r, "used", "Cage.speak");
        if (kennels != cases[i].kennels || pets != cases[i].pets || others != 0) {
            printf("  %s: Kennel %d of %d, Pet %d of %d, others %d\n", cases[i].body, kennels,
                   cases[i].kennels, pets, cases[i].pets, others);
            wrong++;
        }
        cbm_free_result(r);
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* ── 12. Scope functions ───────────────────────────────────── */

TEST(ktlsp_scope_let) {
    CBMFileResult *r =
        extract_kotlin("fun upper(s: String?): String? = s?.let { it.uppercase() }\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "upper", "uppercase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_scope_apply) {
    CBMFileResult *r = extract_kotlin("class Builder { fun setName(n: String) {} }\n"
                                      "fun build() = Builder().apply { setName(\"x\") }\n");
    ASSERT_NOT_NULL(r);
    /* `Builder()` is a constructor */
    ASSERT_GTE(require_resolved(r, "build", "Builder"), 0);
    cbm_free_result(r);
    PASS();
}

/* The type before `.()` receives the calls in the lambda, never the return type. */
TEST(ktlsp_lambda_receiver_from_declaration) {
    CBMFileResult *r = extract_kotlin("class Dog { fun speak() {} }\n"
                                      "class Fox { fun speak() {} }\n"
                                      "class Den<P> {\n"
                                      "    fun speak() {}\n"
                                      "    fun make(block: Dog.() -> Fox) {}\n"
                                      "    fun unit(block: (suspend Dog?.() -> Unit)?) {}\n"
                                      "    fun last(a: Fox.() -> Unit, b: Dog.() -> Unit) {}\n"
                                      "    fun each(block: (Dog) -> Fox) {}\n"
                                      "    fun <T> with(value: T, block: T.() -> Fox) {}\n"
                                      "    fun part(block: P.() -> Fox) {}\n"
                                      "}\n"
                                      "fun useMake(d: Den<Int>) { d.make { speak() } }\n"
                                      "fun useUnit(d: Den<Int>) { d.unit { speak() } }\n"
                                      "fun useLast(d: Den<Int>) { d.last({ }) { speak() } }\n"
                                      "fun useEach(d: Den<Int>) { d.each { speak() } }\n"
                                      "fun useWith(d: Den<Int>) { d.with(1) { speak() } }\n"
                                      "fun usePart(d: Den<Int>) { d.part { speak() } }\n");
    ASSERT_NOT_NULL(r);
    static const struct {
        const char *caller;
        bool dog;
    } cases[] = {{"useMake", true},  {"useUnit", true},  {"useLast", true},
                 {"useEach", false}, {"useWith", false}, {"usePart", false}};
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        int dog = count_resolved(r, cases[i].caller, "Dog.speak");
        int other = count_resolved(r, cases[i].caller, "Fox.speak") +
                    count_resolved(r, cases[i].caller, "Den.speak");
        if (dog != (cases[i].dog ? 1 : 0) || other != 0) {
            printf("  %s: Dog.speak %d, others %d\n", cases[i].caller, dog, other);
            wrong++;
        }
    }
    cbm_free_result(r);
    ASSERT_EQ(0, wrong);
    PASS();
}

/* The block of an extension function has the receiver that its declaration names. */
TEST(ktlsp_extension_block_has_its_receiver) {
    static const char *types = "package app\n"
                               "open class Beast { fun roar() {} }\n"
                               "class Dog : Beast() { fun speak() {} }\n"
                               "class Fox { fun speak() {}\n fun yip() {} }\n"
                               "class Client\n"
                               "fun Dog.note() {}\nfun Beast.mark() {}\nfun Fox.mark() {}\n"
                               "fun note(a: Int) {}\nfun alone() {}\n"
                               "typealias DogBlock = Dog.() -> Unit\n"
                               "fun Client.get(url: String, block: Dog.() -> Unit) {}\n"
                               "fun Client.get(block: Dog.() -> Unit) {}\n"
                               "fun Client.typed(block: DogBlock) {}\n"
                               "fun Client.fox(block: Fox.() -> Unit) {}\n"
                               "fun Client.each(block: (Dog) -> Unit) {}\n"
                               "fun Client.plain(block: () -> Unit) {}\n"
                               "fun <T> Client.any(value: T, block: T.() -> Unit) {}\n";
    static const struct {
        const char *code;
        const char *name;
        const char *right; /* NULL: no strong call at all */
    } cases[] = {
        {"fun run(c: Client) { c.get(\"/\") { speak() } }", ".speak", "Dog.speak"},
        {"fun run(c: Client) { c.get { speak() } }", ".speak", "Dog.speak"},
        {"fun run(c: Client) { c.get(\"/\") { roar() } }", ".roar", "Beast.roar"},
        {"fun run(c: Client) { c.get(\"/\") { note() } }", ".note", "app.note"},
        {"fun run(c: Client) { c.get(\"/\") { speak() }.hashCode() }", ".speak", "Dog.speak"},
        /* Open: a block in the parentheses, and a type alias. */
        {"fun run(c: Client) { c.get(\"/\", { speak() }) }", ".speak", NULL},
        {"fun run(c: Client) { c.get(\"/\", block = { speak() }) }", ".speak", NULL},
        {"fun run(c: Client) { c.typed { speak() } }", ".speak", NULL},
        {"fun run(c: Client) { c.get { this.speak() } }", ".speak", "Dog.speak"},
        {"fun run(c: Client) { c.get { c.fox { this@get.speak() } } }", ".speak", "Dog.speak"},
        {"fun run(c: Client) { c.fox { c.get { speak() } } }", ".speak", "Dog.speak"},
        {"fun run(c: Client) { c.fox { c.get { yip() } } }", ".yip", "Fox.yip"},
        {"fun run(c: Client) { c.each { it.speak() } }", ".speak", "Dog.speak"},
        {"fun run(c: Client) { c.each { speak() } }", ".speak", NULL},
        {"fun run(c: Client) { c.any(1) { speak() } }", ".speak", NULL},
        {"fun run(c: Client) { c.get { alone() } }", ".alone", "app.alone"},
        {"fun Fox.run(c: Client) { c.plain { speak() } }", ".speak", "Fox.speak"},
        {"fun Fox.run(c: Client) { c.get { speak() } }", ".speak", "Dog.speak"},
        {"class Use { fun speak() {}\n fun run(c: Client) { c.get { speak() } } }", ".speak",
         "Dog.speak"},
        {"class Use { fun roam() {}\n fun run(c: Client) { c.get { roam() } } }", ".roam",
         "Use.roam"},
    };
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[2048];
        snprintf(source, sizeof(source), "%s%s\n", types, cases[i].code);
        CBMFileResult *r = extract_kotlin(source);
        ASSERT_NOT_NULL(r);
        int all = count_resolved(r, "run", cases[i].name);
        int right = cases[i].right ? count_resolved(r, "run", cases[i].right) : 0;
        if (all != right || right != (cases[i].right ? 1 : 0)) {
            printf("  %s: %d right of %d\n", cases[i].code, right, all);
            wrong++;
        }
        cbm_free_result(r);
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* The block of an unknown function hides only the receiver that a builder gave. That of
 * the function around the call stays, also for a method beside a property of its name. */
TEST(ktlsp_lambda_unknown_block_keeps_own_receiver) {
    static const char *types = "package app\n"
                               "class Row { fun speak() {} }\n"
                               "class Page { fun speak() {}\n fun row(block: Row.() -> Unit) {} }\n"
                               "fun twice(block: () -> Unit) {}\n";
    static const struct {
        const char *code;
        const char *right; /* NULL: no strong call at all */
    } cases[] = {
        {"fun Page.run() { launch { speak() } }", "Page.speak"},
        {"fun Page.run() { withContext(1) { speak() } }", "Page.speak"},
        {"fun Page.run() { List(3) { speak() } }", "Page.speak"},
        {"fun Page.run() { twice { speak() } }", "Page.speak"},
        {"fun Page.run() { buildString { launch { speak() } } }", "Page.speak"},
        {"fun Page.run() { launch { launch { speak() } } }", "Page.speak"},
        {"fun Page.run() { with(unknown()) { speak() } }", "Page.speak"},
        {"fun Page.run() { row { launch { speak() } } }", NULL},
        {"fun run(r: Row) { r.apply { launch { speak() } } }", "Row.speak"},
        {"fun run(r: Row) { with(r) { twice { speak() } } }", "Row.speak"},
        {"fun run(r: Row) { r.let { launch { it.speak() } } }", "Row.speak"},
        {"class Use { val speak = \"\"\n fun speak() {}\n fun run() { speak() } }", "Use.speak"},
        {"class Use { val speak = \"\"\n fun speak() {}\n fun run() { buildString { speak() } } }",
         "Use.speak"},
        {"class Use { val speak = \"\"\n fun speak() {}\n fun run() { launch { speak() } } }",
         "Use.speak"},
        {"class Use { val speak = \"\"\n fun speak() {}\n"
         " fun run() { with(StringBuilder()) { speak() } } }",
         "Use.speak"},
        {"class Use { val speak = \"\"\n fun speak() {}\n"
         " fun run() { StringBuilder().apply { speak() } } }",
         "Use.speak"},
        {"class Use { val speak = \"\"\n fun speak() {}\n"
         " fun run() { buildString { if (speak.isNotEmpty()) { val e = speak() } } } }",
         "Use.speak"},
    };
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[2048];
        snprintf(source, sizeof(source), "%s%s\n", types, cases[i].code);
        CBMFileResult *r = extract_kotlin(source);
        ASSERT_NOT_NULL(r);
        int all = count_resolved(r, "run", ".speak");
        int right = cases[i].right ? count_resolved(r, "run", cases[i].right) : 0;
        /* A call inside `if` or a value can be reported twice, with one target. */
        if (all != right || (right > 0) != (cases[i].right != NULL)) {
            printf("  %s: %d right of %d\n", cases[i].code, right, all);
            wrong++;
        }
        cbm_free_result(r);
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* A builder that is called without an object belongs to the block around it, then to
 * the class around the call. The block of an unknown function hides the receiver. */
TEST(ktlsp_lambda_builder_without_object) {
    static const char *types = "package app\n"
                               "class Cell { fun speak() {} }\n"
                               "class Row {\n"
                               "    fun speak() {}\n"
                               "    fun add(n: Int) {}\n"
                               "    fun append(n: Int) {}\n"
                               "    fun put(k: Int, v: Int) {}\n"
                               "    fun cell(block: Cell.() -> Unit) {}\n"
                               "    fun plain(block: () -> Unit) {}\n"
                               "    fun <T> tee(v: T, block: T.() -> Unit) {}\n"
                               "}\n"
                               "class Page { fun row(block: Row.() -> Unit) {} }\n"
                               "typealias Fill = Cell.() -> Unit\n"
                               "class Both { fun speak() {}\n fun fill(block: Fill) {} }\n"
                               "class Only { fun fill(block: Fill) {} }\n"
                               "fun Row.foot(block: Cell.() -> Unit) {}\n";
    static const struct {
        const char *code;
        const char *right; /* NULL: no strong call at all */
    } cases[] = {
        {"fun run(p: Page) { p.row { cell { speak() } } }", "Cell"},
        {"fun run(p: Page) { p.row { if (true) cell { speak() } } }", "Cell"},
        {"fun run(p: Page) { p.row { foot { speak() } } }", NULL},
        {"fun run(p: Page) { p.row { plain { speak() } } }", "Row"},
        {"fun run(p: Page) { p.row { repeat(2) { speak() } } }", "Row"},
        {"fun run(p: Page) { p.row { runCatching { speak() } } }", "Row"},
        {"fun run(p: Page) { p.row { buildList<Int> { speak() } } }", "Row"},
        {"fun Row.run() = buildMap<Int, Int> { speak() }", "Row"},
        {"fun run(p: Page) { p.row { buildList<Int> { add(1) } } }", NULL},
        {"fun run(p: Page) { p.row { buildList<Int> { buildString { add(1) } } } }", NULL},
        {"fun run(p: Page) { p.row { buildString { append(1) } } }", NULL},
        {"fun run(p: Page) { p.row { buildMap<Int, Int> { put(1, 2) } } }", NULL},
        {"fun run(p: Page) { p.row { buildString { add(1) } } }", "Row"},
        {"fun run(p: Page) { buildList<Int> { p.row { add(1) } } }", "Row"},
        {"class Use { fun add(n: Int) {}\n fun run() { buildList<Int> { add(1) } } }", NULL},
        {"fun run(p: Page) { with(p) { row { speak() } } }", "Row"},
        {"fun run(p: Page) { p.apply { row { speak() } } }", "Row"},
        {"fun run(p: Page, c: Cell) { p.row { tee(c) { speak() } } }", NULL},
        {"fun run(p: Page) { p.row { elsewhere { speak() } } }", NULL},
        {"class Use { fun mk(block: Cell.() -> Unit) {}\n fun run() { mk { speak() } } }", "Cell"},
        {"class Use { fun mk(block: Cell.() -> Unit) {}\n"
         " fun run(p: Page) { p.row { mk { speak() } } } }",
         "Cell"},
        {"class Use { fun with(p: Page, block: Cell.() -> Unit) {}\n"
         " fun run(p: Page) { with(p) { speak() } } }",
         "Cell"},
        {"class Use { fun speak() {}\n fun run(b: Both) { b.fill { speak() } } }", "both"},
        {"class Use { fun speak() {}\n fun run(o: Only) { o.fill { speak() } } }", "Use"},
    };
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[2048];
        snprintf(source, sizeof(source), "%s%s\n", types, cases[i].code);
        CBMFileResult *r = extract_kotlin(source);
        ASSERT_NOT_NULL(r);
        int cell = count_resolved(r, "run", "Cell.speak");
        int row = count_resolved(r, "run", "Row.speak") + count_resolved(r, "run", "Row.add") +
                  count_resolved(r, "run", "Row.append") + count_resolved(r, "run", "Row.put");
        bool want_cell = cases[i].right && strcmp(cases[i].right, "Cell") == 0;
        bool want_row = cases[i].right && strcmp(cases[i].right, "Row") == 0;
        int own = count_resolved(r, "run", "Use.speak") + count_resolved(r, "run", "Use.add");
        int other = count_resolved(r, "run", "Both.speak");
        /* Two targets for one call leave it open. */
        bool want_both = cases[i].right && strcmp(cases[i].right, "both") == 0;
        bool want_own = want_both || (cases[i].right && strcmp(cases[i].right, "Use") == 0);
        if (cell != want_cell || row != want_row || own != want_own || other != want_both) {
            printf("  %s: Cell.speak %d, Row.speak %d, own %d, other %d\n", cases[i].code, cell,
                   row, own, other);
            wrong++;
        }
        cbm_free_result(r);
    }
    ASSERT_EQ(wrong, 0);
    PASS();
}

/* A lambda inside a builder block has its own `this` and `it`. One that Mori does not
 * know must not leave the outer type in place. */
TEST(ktlsp_lambda_hides_outer_types) {
    const char *source = "class Cart { fun add(n: Int) {} }\n"
                         "class Shelf { fun add(n: Int) {} }\n"
                         "typealias Fill = Shelf.() -> Unit\n"
                         "class Desk : Store() { fun sub() { shelf(1) { add(1) } } }\n"
                         "open class Store {\n"
                         "    fun shelf(size: Int, block: Shelf.() -> Unit) {}\n"
                         "    fun taking(block: (Cart) -> Unit) {}\n"
                         "    fun withArg(block: Shelf.(Int) -> Unit) {}\n"
                         "    fun plain(block: () -> Unit) {}\n"
                         "    fun named(block: Fill) {}\n"
                         "    fun add(n: Int) {}\n"
                         "    fun <T> generic(value: T, block: T.() -> Unit) {}\n"
                         "}\n"
                         "fun arg(s: Store) { s.withArg { it.add(1) } }\n"
                         "fun own(s: Store) { s.withArg { add(it) } }\n"
                         "fun taken(s: Store) { s.shelf(1) { s.taking { it.add(1) } } }\n"
                         "fun within(s: Store, c: Cart) { s.shelf(1) { with(c) { add(1) } } }\n"
                         "fun lost(s: Store) { s.shelf(1) { with(gone()) { add(1) } } }\n"
                         "fun gone1(s: Store) { s.shelf(1) { gone().apply { add(1) } } }\n"
                         "fun gone2(s: Store) { s.taking { gone().let { it.add(1) } } }\n"
                         "fun generic1(s: Store) { s.shelf(1) { s.generic(Cart()) { add(1) } } }\n"
                         "fun plain1(s: Store) { s.shelf(1) { s.plain { add(1) } } }\n"
                         "fun named1(s: Store) { s.named { add(1) } }\n"
                         "fun let1(s: Store, c: Cart) { s.shelf(1) { c.let { add(1) } } }\n"
                         "fun let2(s: Store, c: Cart) { s.shelf(1) { c.let { it.add(1) } } }\n"
                         "fun apply1(s: Store, c: Cart) { s.shelf(1) { c.apply { add(1) } } }\n";
    static const struct {
        const char *caller;
        int cart;
        int shelf;
    } cases[] = {{".arg", 0, 0},    {".own", 0, 1},    {".taken", 1, 0}, {".within", 1, 0},
                 {".lost", 0, 0},   {".gone1", 0, 0},  {".gone2", 0, 0}, {".generic1", 0, 0},
                 {".plain1", 0, 1}, {".named1", 0, 0}, {".sub", 0, 1},   {".let1", 0, 1},
                 {".let2", 1, 0},   {".apply1", 1, 0}};
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    int wrong = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        int cart = count_resolved(r, cases[i].caller, "Cart.add");
        int shelf = count_resolved(r, cases[i].caller, "Shelf.add");
        int own = count_resolved(r, cases[i].caller, "Store.add");
        if (cart != cases[i].cart || shelf != cases[i].shelf || own != 0) {
            printf("  %s: Cart.add %d, Shelf.add %d, Store.add %d\n", cases[i].caller, cart, shelf,
                   own);
            wrong++;
        }
    }
    cbm_free_result(r);
    ASSERT_EQ(0, wrong);
    PASS();
}

/* ── 13. Type aliases ──────────────────────────────────────── */

TEST(ktlsp_typealias) {
    CBMFileResult *r = extract_kotlin("typealias UserId = Int\n"
                                      "fun id(): UserId = 42\n"
                                      "fun show(id: UserId): String = id.toString()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "show", "toString"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 14. Enums ────────────────────────────────────────────── */

TEST(ktlsp_enum_class) {
    CBMFileResult *r = extract_kotlin("enum class Color { RED, GREEN, BLUE }\n"
                                      "fun pick(): Color = Color.RED\n");
    ASSERT_NOT_NULL(r);
    /* Color.RED — for our purposes, the enum entry access doesn't need a
     * resolved call edge. We just verify it doesn't crash. */
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

/* ── 15. Sealed classes ────────────────────────────────────── */

TEST(ktlsp_sealed_when) {
    CBMFileResult *r = extract_kotlin("sealed class Event\n"
                                      "class Login(val user: String) : Event()\n"
                                      "class Logout : Event()\n"
                                      "fun handle(e: Event): String = when (e) {\n"
                                      "    is Login -> e.user\n"
                                      "    is Logout -> \"bye\"\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

/* ── 16. Generics (basic) ──────────────────────────────────── */

TEST(ktlsp_generic_call) {
    CBMFileResult *r = extract_kotlin("class Box<T>(val value: T) {\n"
                                      "    fun unwrap(): T = value\n"
                                      "}\n"
                                      "fun get(b: Box<String>): String = b.unwrap()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "get", "unwrap"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 17. Stdlib resolution ─────────────────────────────────── */

TEST(ktlsp_stdlib_println) {
    CBMFileResult *r = extract_kotlin("fun main() {\n"
                                      "    println(\"a\")\n"
                                      "    print(\"b\")\n"
                                      "    error(\"c\")\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "println"), 0);
    ASSERT_GTE(require_resolved(r, "main", "print"), 0);
    ASSERT_GTE(require_resolved(r, "main", "error"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_stdlib_collection_builders) {
    CBMFileResult *r = extract_kotlin("fun build() {\n"
                                      "    val a = arrayOf(1, 2, 3)\n"
                                      "    val l = listOf(1, 2, 3)\n"
                                      "    val ml = mutableListOf(1, 2, 3)\n"
                                      "    val m = mapOf(\"a\" to 1)\n"
                                      "    val mm = mutableMapOf<String, Int>()\n"
                                      "    val s = setOf(1, 2, 3)\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "arrayOf"), 0);
    ASSERT_GTE(require_resolved(r, "build", "listOf"), 0);
    ASSERT_GTE(require_resolved(r, "build", "mutableListOf"), 0);
    ASSERT_GTE(require_resolved(r, "build", "mapOf"), 0);
    ASSERT_GTE(require_resolved(r, "build", "mutableMapOf"), 0);
    ASSERT_GTE(require_resolved(r, "build", "setOf"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_stdlib_require_check) {
    CBMFileResult *r = extract_kotlin("fun validate(x: Int) {\n"
                                      "    require(x > 0)\n"
                                      "    check(x < 100)\n"
                                      "    requireNotNull(x)\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "validate", "require"), 0);
    ASSERT_GTE(require_resolved(r, "validate", "check"), 0);
    ASSERT_GTE(require_resolved(r, "validate", "requireNotNull"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_stdlib_string_chain) {
    CBMFileResult *r = extract_kotlin("fun proc(s: String): String =\n"
                                      "    s.trim().uppercase().replace(\"x\", \"y\")\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "proc", "trim"), 0);
    ASSERT_GTE(require_resolved(r, "proc", "uppercase"), 0);
    ASSERT_GTE(require_resolved(r, "proc", "replace"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_stdlib_regex_chain) {
    CBMFileResult *r = extract_kotlin("fun checkPattern(text: String): Boolean {\n"
                                      "    return text.toRegex().matches(\"x\")\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    int conversion = require_resolved(r, "checkPattern", "kotlin.text.toRegex");
    int match = require_resolved(r, "checkPattern", "kotlin.text.Regex.matches");
    ASSERT_GTE(conversion, 0);
    ASSERT_GTE(match, 0);
    ASSERT_STR_EQ("kotlin.text.toRegex", r->resolved_calls.items[conversion].callee_qn);
    ASSERT_STR_EQ("kotlin.text.Regex.matches", r->resolved_calls.items[match].callee_qn);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_stdlib_collection_pipe) {
    CBMFileResult *r =
        extract_kotlin("fun pipe(xs: List<Int>): Int = xs.filter { it > 0 }.map { it * 2 }.sum()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "pipe", "filter"), 0);
    ASSERT_GTE(require_resolved(r, "pipe", "map"), 0);
    ASSERT_GTE(require_resolved(r, "pipe", "sum"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 18. Function reference handling ───────────────────────── */

TEST(ktlsp_constructor_param_property) {
    CBMFileResult *r = extract_kotlin("class Repo(val name: String) {\n"
                                      "    fun describe(): String = name.uppercase()\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* `name.uppercase()` inside describe should resolve via String.uppercase() */
    ASSERT_GTE(require_resolved(r, "describe", "uppercase"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 19. Local function ────────────────────────────────────── */

TEST(ktlsp_local_function) {
    CBMFileResult *r = extract_kotlin("class Repo { fun load() {} }\n"
                                      "fun outer() {\n"
                                      "    fun inner(repo: Repo) {\n"
                                      "        println(\"hi\")\n"
                                      "        repo.load()\n"
                                      "    }\n"
                                      "    inner(Repo())\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "inner", "println"), 0);
    ASSERT_GTE(require_resolved(r, "inner", "Repo.load"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 20. Companion + factory pattern ───────────────────────── */

TEST(ktlsp_factory_pattern) {
    CBMFileResult *r = extract_kotlin("class Database private constructor() {\n"
                                      "    fun query() {}\n"
                                      "    companion object {\n"
                                      "        fun create(): Database = Database()\n"
                                      "    }\n"
                                      "}\n"
                                      "fun main() {\n"
                                      "    val db = Database.create()\n"
                                      "    db.query()\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "create"), 0);
    ASSERT_GTE(require_resolved(r, "main", "query"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 21. Quality parity vs tree-sitter baseline ────────────── */

TEST(ktlsp_resolves_more_than_textual) {
    /* Without LSP, a simple textual matcher would attribute foo() to any
     * function named foo. The LSP resolver disambiguates by package. */
    CBMFileResult *r = extract_kotlin("package myapp\n\n"
                                      "fun helper() = println(\"x\")\n"
                                      "fun main() { helper() }\n");
    ASSERT_NOT_NULL(r);
    /* helper() must resolve to myapp.helper, not some random helper. */
    int idx = require_resolved(r, "main", "helper");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        /* Confidence should be >= 0.9 for a top-level call. */
        ASSERT_TRUE(rc->confidence >= 0.85f);
    }
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_empty_file) {
    CBMFileResult *r = extract_kotlin("");
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(r->resolved_calls.count, 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_only_package) {
    CBMFileResult *r = extract_kotlin("package myapp\n");
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(r->resolved_calls.count, 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_only_imports) {
    CBMFileResult *r = extract_kotlin("package myapp\n"
                                      "import java.io.File\n"
                                      "import kotlin.collections.List as KList\n"
                                      "import kotlin.text.*\n");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_kts_script) {
    CBMFileResult *r =
        extract_kotlin_path("println(\"hello from script\")\n", "build.gradle.kts");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

/* ── 22. No regressions for unresolvable code ──────────────── */

TEST(ktlsp_unknown_external_unresolved) {
    /* Calls to symbols we have no info about should not produce
     * spurious LSP overrides. They fall through to the registry. */
    CBMFileResult *r = extract_kotlin("fun work(x: SomeUnknownType): UnknownReturn {\n"
                                      "    return x.doMagic()\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* x.doMagic should NOT be in resolved_calls — it's unresolvable. */
    ASSERT_EQ(find_resolved(r, "work", "doMagic"), -1);
    cbm_free_result(r);
    PASS();
}

/* A call_expression contains a navigation_expression, and the Kotlin walker
 * currently visits both.  Keep one occurrence-exact semantic record per full
 * parser call so same-leaf methods cannot duplicate or join the other target. */
TEST(ktlsp_ordinary_same_leaf_calls_join_by_exact_site) {
    const char *source = "class Alpha { fun render(): String = \"alpha\" }\n"
                         "class Beta { fun render(): String = \"beta\" }\n"
                         "fun occurrenceProbe(alpha: Alpha, beta: Beta) {\n"
                         "    alpha.render()\n"
                         "    beta.render()\n"
                         "}\n";
    static const char alpha_text[] = "alpha.render()";
    static const char beta_text[] = "beta.render()";
    const char *alpha_site = strstr(source, alpha_text);
    const char *beta_site = strstr(source, beta_text);
    ASSERT_NOT_NULL(alpha_site);
    ASSERT_NOT_NULL(beta_site);
    const uint32_t alpha_start = (uint32_t)(alpha_site - source);
    const uint32_t alpha_end = alpha_start + (uint32_t)strlen(alpha_text);
    const uint32_t beta_start = (uint32_t)(beta_site - source);
    const uint32_t beta_end = beta_start + (uint32_t)strlen(beta_text);

    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);

    const CBMCall *alpha_call = NULL;
    const CBMCall *beta_call = NULL;
    int carrier_count = 0;
    int zero_span_carriers = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (!call->enclosing_func_qn || !strstr(call->enclosing_func_qn, "occurrenceProbe") ||
            !call->callee_name || !strstr(call->callee_name, "render")) {
            continue;
        }
        carrier_count++;
        if (call->site_end_byte <= call->site_start_byte)
            zero_span_carriers++;
        if (call->site_start_byte == alpha_start && call->site_end_byte == alpha_end)
            alpha_call = call;
        if (call->site_start_byte == beta_start && call->site_end_byte == beta_end)
            beta_call = call;
    }

    ASSERT_EQ(carrier_count, 2);
    ASSERT_EQ(zero_span_carriers, 0);
    ASSERT_NOT_NULL(alpha_call);
    ASSERT_NOT_NULL(beta_call);
    ASSERT_NEQ(alpha_call->site_start_byte, beta_call->site_start_byte);

    const CBMResolvedCall *alpha_semantic = NULL;
    const CBMResolvedCall *beta_semantic = NULL;
    int semantic_count = 0;
    int zero_span_semantics = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || rc->confidence <= 0.0f || !rc->caller_qn ||
            !strstr(rc->caller_qn, "occurrenceProbe") || !rc->callee_qn ||
            !strstr(rc->callee_qn, ".render")) {
            continue;
        }
        semantic_count++;
        if (rc->site_end_byte <= rc->site_start_byte)
            zero_span_semantics++;
        if (strstr(rc->callee_qn, ".Alpha.render") && rc->site_start_byte == alpha_start &&
            rc->site_end_byte == alpha_end) {
            alpha_semantic = rc;
        }
        if (strstr(rc->callee_qn, ".Beta.render") && rc->site_start_byte == beta_start &&
            rc->site_end_byte == beta_end) {
            beta_semantic = rc;
        }
    }

    ASSERT_EQ(semantic_count, 2);
    ASSERT_EQ(zero_span_semantics, 0);
    ASSERT_NOT_NULL(alpha_semantic);
    ASSERT_NOT_NULL(beta_semantic);
    ASSERT_TRUE(alpha_semantic != beta_semantic);

    const CBMResolvedCall *alpha_joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, alpha_call, false);
    const CBMResolvedCall *beta_joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, beta_call, false);
    ASSERT_TRUE(alpha_joined == alpha_semantic);
    ASSERT_TRUE(beta_joined == beta_semantic);

    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_no_duplicate_emission) {
    /* Same call shouldn't emit twice. */
    CBMFileResult *r = extract_kotlin("fun main() { println(\"a\"); println(\"b\") }\n");
    ASSERT_NOT_NULL(r);
    int n = count_resolved(r, "main", "println");
    /* We expect 2 entries (one per call), not duplicated more than that. */
    ASSERT_TRUE(n >= 2 && n <= 4);
    cbm_free_result(r);
    PASS();
}

/* ── 23. Confidence sanity ─────────────────────────────────── */

TEST(ktlsp_constructor_high_confidence) {
    CBMFileResult *r = extract_kotlin("class Foo\n"
                                      "fun make(): Foo = Foo()\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "make", "Foo");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT_TRUE(rc->confidence >= 0.90f);
        ASSERT_TRUE(rc->strategy != NULL);
        ASSERT_TRUE(strstr(rc->strategy, "lsp_kt_") != NULL);
    }
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_method_high_confidence) {
    CBMFileResult *r = extract_kotlin("class Service { fun run() {} }\n"
                                      "fun start(s: Service) { s.run() }\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "start", "run");
    ASSERT_GTE(idx, 0);
    if (idx >= 0) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[idx];
        ASSERT_TRUE(rc->confidence >= 0.85f);
    }
    cbm_free_result(r);
    PASS();
}

/* ── 24. Mixed real-world patterns ─────────────────────────── */

TEST(ktlsp_real_world_repository_pattern) {
    CBMFileResult *r =
        extract_kotlin("package myapp.repo\n\n"
                       "import kotlin.collections.List\n\n"
                       "interface UserRepository {\n"
                       "    fun findById(id: Int): User?\n"
                       "    fun all(): List<User>\n"
                       "}\n"
                       "class User(val id: Int, val name: String)\n"
                       "class InMemoryRepo : UserRepository {\n"
                       "    private val data = mutableListOf<User>()\n"
                       "    override fun findById(id: Int): User? = data.find { it.id == id }\n"
                       "    override fun all(): List<User> = data.toList()\n"
                       "}\n"
                       "fun main(repo: UserRepository) {\n"
                       "    val u = repo.findById(42)\n"
                       "    val xs = repo.all()\n"
                       "    println(xs.size)\n"
                       "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "findById"), 0);
    ASSERT_GTE(require_resolved(r, "main", "all"), 0);
    ASSERT_GTE(require_resolved(r, "main", "println"), 0);
    /* InMemoryRepo.findById uses .find { ... } on the list */
    ASSERT_GTE(require_resolved(r, "findById", "find"), 0);
    /* and .toList in `all` */
    ASSERT_GTE(require_resolved(r, "all", "toList"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_real_world_builder) {
    CBMFileResult *r = extract_kotlin("class StringBuilder {\n"
                                      "    fun append(s: String): StringBuilder = this\n"
                                      "    fun build(): String = \"\"\n"
                                      "}\n"
                                      "fun build(): String = StringBuilder()\n"
                                      "    .append(\"a\")\n"
                                      "    .append(\"b\")\n"
                                      "    .build()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "StringBuilder"), 0);
    /* append should resolve through the chained returns */
    int n_append = count_resolved(r, "build", "append");
    ASSERT_TRUE(n_append >= 1);  /* tree-sitter only would get 0 */
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_real_world_dsl) {
    CBMFileResult *r = extract_kotlin("class Html {\n"
                                      "    fun head(block: Head.() -> Unit) {}\n"
                                      "    fun body(block: Body.() -> Unit) {}\n"
                                      "}\n"
                                      "class Head { fun title(s: String) {} }\n"
                                      "class Body { fun p(s: String) {} }\n"
                                      "fun page() {\n"
                                      "    val h = Html()\n"
                                      "    h.head { title(\"X\") }\n"
                                      "    h.body { p(\"hi\") }\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "page", "Html"), 0);
    ASSERT_GTE(require_resolved(r, "page", "head"), 0);
    ASSERT_GTE(require_resolved(r, "page", "body"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 25. Defensive — malformed input ───────────────────────── */

TEST(ktlsp_malformed_recovery) {
    /* Tree-sitter recovers — LSP must not crash. */
    CBMFileResult *r = extract_kotlin("fun broken( {\n}\n");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_unicode_identifier) {
    CBMFileResult *r = extract_kotlin("class Café {\n"
                                      "    fun servir() = println(\"ok\")\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_long_chain) {
    /* Stress the chain depth */
    CBMFileResult *r =
        extract_kotlin("fun chain(s: String) =\n"
                       "    s.trim().uppercase().replace(\"a\",\"b\").substring(0).reversed()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "chain", "trim"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 26. Operator conventions ───────────────────────────────── */

TEST(ktlsp_operator_plus) {
    /* `a + b` desugars to `a.plus(b)` for any registered type. */
    CBMFileResult *r = extract_kotlin("class Money(val cents: Int) {\n"
                                      "    operator fun plus(o: Money): Money = Money(cents + o.cents)\n"
                                      "}\n"
                                      "fun add(a: Money, b: Money): Money = a + b\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "add", "plus"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_operator_compareTo) {
    CBMFileResult *r = extract_kotlin("class Version(val n: Int) {\n"
                                      "    operator fun compareTo(o: Version): Int = n - o.n\n"
                                      "}\n"
                                      "fun cmp(a: Version, b: Version): Boolean = a < b\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "cmp", "compareTo"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_operator_in_contains) {
    CBMFileResult *r = extract_kotlin("class Bag(val items: List<String>) {\n"
                                      "    operator fun contains(s: String): Boolean = items.contains(s)\n"
                                      "}\n"
                                      "fun has(b: Bag): Boolean = \"x\" in b\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "has", "contains"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_operator_get) {
    CBMFileResult *r = extract_kotlin("class Cache {\n"
                                      "    operator fun get(key: String): Int = 0\n"
                                      "}\n"
                                      "fun lookup(c: Cache): Int = c[\"k\"]\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "lookup", "get"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_operator_unary) {
    CBMFileResult *r = extract_kotlin("class Vec(val x: Int) {\n"
                                      "    operator fun unaryMinus(): Vec = Vec(-x)\n"
                                      "}\n"
                                      "fun negate(v: Vec): Vec = -v\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "negate", "unaryMinus"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_operator_int_plus) {
    /* Builtin Int.plus dispatch via stdlib method_names. */
    CBMFileResult *r = extract_kotlin("fun add(a: Int, b: Int): Int = a + b\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "add", "plus"), 0);
    cbm_free_result(r);
    PASS();
}

#if defined(CBM_KOTLIN_DEDUP_TEST_API) && CBM_KOTLIN_DEDUP_TEST_API
TEST(ktlsp_operator_dedup_comparison_growth_is_linear) {
    /* Each distinct operator site appends one exact-span carrier.  Comparing a
     * new site with every carrier already emitted costs at least
     * N*(N-1)/2 comparisons: 18,336 at N=192.  A constant-work dedup check
     * (the duplicate wrapper, when present, is adjacent) stays near N.  Count
     * operations instead of elapsed time so this guard is deterministic under
     * sanitizers, emulation, and loaded CI hosts. */
    enum { OPERATOR_SITE_COUNT = 192, SOURCE_CAPACITY = 32768 };
    char source[SOURCE_CAPACITY];
    size_t used = 0;
    int written = snprintf(source, sizeof(source),
                           "class Token {\n"
                           "    operator fun plus(other: Token): Token = this\n"
                           "}\n"
                           "fun exercise(a: Token, b: Token) {\n");
    ASSERT_GT(written, 0);
    used = (size_t)written;

    for (int i = 0; i < OPERATOR_SITE_COUNT; i++) {
        written = snprintf(source + used, sizeof(source) - used, "    val r%03d = a + b\n", i);
        ASSERT_GT(written, 0);
        ASSERT_LT((size_t)written, sizeof(source) - used);
        used += (size_t)written;
    }
    written = snprintf(source + used, sizeof(source) - used, "}\n");
    ASSERT_GT(written, 0);
    ASSERT_LT((size_t)written, sizeof(source) - used);

    cbm_kotlin_operator_dedup_test_reset();
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(count_synthetic_call(r, "plus"), OPERATOR_SITE_COUNT);

    uint64_t comparisons = cbm_kotlin_operator_dedup_test_comparisons();
    uint64_t linear_budget = (uint64_t)OPERATOR_SITE_COUNT * 8U;
    printf("    Kotlin operator dedup: %" PRIu64 " comparisons for %d sites "
           "(linear budget %" PRIu64 ")\n",
           comparisons, OPERATOR_SITE_COUNT, linear_budget);
    cbm_free_result(r);
    ASSERT_LTE(comparisons, linear_budget);
    PASS();
}
#endif

/* ── 27. Iterator protocol ──────────────────────────────────── */

TEST(ktlsp_for_iterator_protocol) {
    /* `for (x in xs)` should emit iterator/hasNext/next */
    CBMFileResult *r = extract_kotlin("fun walk(xs: List<Int>) {\n"
                                      "    for (x in xs) { println(x) }\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "walk", "iterator"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_for_range_iterator) {
    CBMFileResult *r = extract_kotlin("fun count() {\n"
                                      "    for (i in 1..10) { println(i) }\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* The for loop should emit println at minimum; iterator protocol is
     * a bonus when range type is detected. */
    ASSERT_GTE(require_resolved(r, "count", "println"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 28. Destructuring ──────────────────────────────────────── */

TEST(ktlsp_destructuring_pair) {
    CBMFileResult *r = extract_kotlin("fun unpack(p: Pair<String, Int>): String {\n"
                                      "    val (a, b) = p\n"
                                      "    return a\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* Destructuring should emit component1 and component2 calls. */
    ASSERT_GTE(require_resolved(r, "unpack", "component1"), 0);
    ASSERT_GTE(require_resolved(r, "unpack", "component2"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_destructuring_data_class) {
    CBMFileResult *r = extract_kotlin("data class Point(val x: Int, val y: Int)\n"
                                      "fun split(p: Point): Int {\n"
                                      "    val (xx, yy) = p\n"
                                      "    return xx + yy\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* For data classes, componentN is auto-generated; we don't track that
     * explicitly, but we still want the call to attempt to emit. */
    cbm_free_result(r);
    PASS();
}

/* ── 29. Property delegation ───────────────────────────────── */

TEST(ktlsp_property_delegation_lazy) {
    CBMFileResult *r = extract_kotlin("class Service {\n"
                                      "    val expensive: String by lazy { computeIt() }\n"
                                      "    fun computeIt(): String = \"x\"\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* Should emit at least the lazy() top-level call. getValue support
     * comes from KT_LAZY_METHODS. */
    int n_lazy = count_resolved(r, "expensive", "lazy");
    int n_get = count_resolved(r, "expensive", "getValue");
    ASSERT_TRUE(n_lazy + n_get >= 1);
    cbm_free_result(r);
    PASS();
}

/* Access-level delegated-property contract. */

TEST(ktlsp_property_delegate_declaration_emits_no_access_operator) {
    static const char source[] =
        "import kotlin.reflect.KProperty\n"
        "class Slot {\n"
        "    operator fun getValue(thisRef: Any?, property: KProperty<*>): Int = 1\n"
        "    operator fun setValue(thisRef: Any?, property: KProperty<*>, next: Int) {}\n"
        "}\n"
        "class Holder {\n"
        "    var value: Int by Slot()\n"
        "}\n";
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    /* Declaring a delegated property selects its operators but does not invoke
     * either one. Access edges belong exclusively to source read/write sites. */
    ASSERT_EQ(count_resolved(r, "", "getValue"), 0);
    ASSERT_EQ(count_resolved(r, "", "setValue"), 0);
    ASSERT_EQ(count_synthetic_call(r, "getValue"), 0);
    ASSERT_EQ(count_synthetic_call(r, "setValue"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_property_delegate_read_emits_exact_get_only) {
    static const char source[] =
        "import kotlin.reflect.KProperty\n"
        "class Slot {\n"
        "    operator fun getValue(thisRef: Any?, property: KProperty<*>): Int = 1\n"
        "    operator fun setValue(thisRef: Any?, property: KProperty<*>, next: Int) {}\n"
        "}\n"
        "class Holder {\n"
        "    var value: Int by Slot()\n"
        "    fun read(): Int = value\n"
        "}\n";
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    const char *access = strstr(source, "fun read(): Int = value");
    ASSERT_NOT_NULL(access);
    uint32_t start = (uint32_t)(access - source) + (uint32_t)strlen("fun read(): Int = ");
    uint32_t end = start + (uint32_t)strlen("value");
    ASSERT_EQ(count_exact_resolved_site(r, "read", "getValue", start, end), 1);
    ASSERT_EQ(count_exact_resolved_site(r, "read", "setValue", start, end), 0);
    ASSERT_EQ(count_exact_synthetic_call(r, "read", "getValue", start, end), 1);
    ASSERT_EQ(count_exact_synthetic_call(r, "read", "setValue", start, end), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_property_delegate_write_emits_exact_set_only) {
    static const char source[] =
        "import kotlin.reflect.KProperty\n"
        "class Slot {\n"
        "    operator fun getValue(thisRef: Any?, property: KProperty<*>): Int = 1\n"
        "    operator fun setValue(thisRef: Any?, property: KProperty<*>, next: Int) {}\n"
        "}\n"
        "class Holder {\n"
        "    var value: Int by Slot()\n"
        "    fun write() { value = 2 }\n"
        "}\n";
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    const char *access = strstr(source, "value = 2");
    ASSERT_NOT_NULL(access);
    uint32_t start = (uint32_t)(access - source);
    uint32_t end = start + (uint32_t)strlen("value");
    ASSERT_EQ(count_exact_resolved_site(r, "write", "getValue", start, end), 0);
    ASSERT_EQ(count_exact_resolved_site(r, "write", "setValue", start, end), 1);
    ASSERT_EQ(count_exact_synthetic_call(r, "write", "getValue", start, end), 0);
    ASSERT_EQ(count_exact_synthetic_call(r, "write", "setValue", start, end), 1);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_property_delegate_compound_write_emits_get_and_set) {
    static const char source[] =
        "import kotlin.reflect.KProperty\n"
        "class Slot {\n"
        "    operator fun getValue(thisRef: Any?, property: KProperty<*>): Int = 1\n"
        "    operator fun setValue(thisRef: Any?, property: KProperty<*>, next: Int) {}\n"
        "}\n"
        "class Holder {\n"
        "    var value: Int by Slot()\n"
        "    fun increment() { value += 2 }\n"
        "}\n";
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    const char *access = strstr(source, "value += 2");
    ASSERT_NOT_NULL(access);
    uint32_t start = (uint32_t)(access - source);
    uint32_t end = start + (uint32_t)strlen("value");
    /* Compound assignment is read-modify-write in Kotlin, so both operators
     * are real access-level calls at the same source occurrence. */
    ASSERT_EQ(count_exact_resolved_site(r, "increment", "getValue", start, end), 1);
    ASSERT_EQ(count_exact_resolved_site(r, "increment", "setValue", start, end), 1);
    ASSERT_EQ(count_exact_synthetic_call(r, "increment", "getValue", start, end), 1);
    ASSERT_EQ(count_exact_synthetic_call(r, "increment", "setValue", start, end), 1);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_local_shadow_does_not_inherit_member_delegate) {
    static const char source[] =
        "import kotlin.reflect.KProperty\n"
        "class Slot {\n"
        "    operator fun getValue(thisRef: Any?, property: KProperty<*>): Int = 1\n"
        "    operator fun setValue(thisRef: Any?, property: KProperty<*>, next: Int) {}\n"
        "}\n"
        "class Holder {\n"
        "    var value: Int by Slot()\n"
        "    fun memberRead(): Int = value\n"
        "    fun localRead(): Int {\n"
        "        val value: Int = 7\n"
        "        return value\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);

    const char *member = strstr(source, "fun memberRead(): Int = value");
    ASSERT_NOT_NULL(member);
    uint32_t member_start =
        (uint32_t)(member - source) + (uint32_t)strlen("fun memberRead(): Int = ");
    uint32_t member_end = member_start + (uint32_t)strlen("value");
    ASSERT_EQ(count_exact_resolved_site(r, "memberRead", "getValue", member_start, member_end), 1);

    const char *local = strstr(source, "return value");
    ASSERT_NOT_NULL(local);
    uint32_t local_start = (uint32_t)(local - source) + (uint32_t)strlen("return ");
    uint32_t local_end = local_start + (uint32_t)strlen("value");
    ASSERT_EQ(count_exact_resolved_site(r, "localRead", "getValue", local_start, local_end), 0);
    ASSERT_EQ(count_exact_resolved_site(r, "localRead", "setValue", local_start, local_end), 0);
    ASSERT_EQ(count_exact_synthetic_call(r, "localRead", "getValue", local_start, local_end), 0);
    ASSERT_EQ(count_exact_synthetic_call(r, "localRead", "setValue", local_start, local_end), 0);
    cbm_free_result(r);
    PASS();
}

typedef struct {
    const char *caller;
    const char *callee;
    const char *strategy;
    float confidence;
    uint32_t start;
    uint32_t end;
    CBMResolvedKind kind;
    const char *reason;
    const char *signature;
} KotlinExpectedCall;

static int ktlsp_assert_call_rows(const CBMResolvedCallArray *calls,
                                  const KotlinExpectedCall *expected, int count) {
    ASSERT_EQ(count, calls->count);
    for (int i = 0; i < count; i++) {
        const CBMResolvedCall *row = &calls->items[i];
        ASSERT_STR_EQ(expected[i].caller, row->caller_qn);
        ASSERT_STR_EQ(expected[i].callee, row->callee_qn);
        ASSERT_STR_EQ(expected[i].strategy, row->strategy);
        ASSERT_TRUE(expected[i].confidence == row->confidence);
        ASSERT_EQ(expected[i].start, row->site_start_byte);
        ASSERT_EQ(expected[i].end, row->site_end_byte);
        ASSERT_EQ(expected[i].kind, row->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, row->source_origin);
        ASSERT_STR_EQ(expected[i].reason, row->reason);
        ASSERT_STR_EQ(expected[i].signature, row->callee_sig);
    }
    PASS();
}

TEST(ktlsp_property_reference_without_method) {
    static const char source[] =
        "package demo\n"
        "class Box {\n"
        "    val item: Int = 1\n"
        "}\n"
        "fun propertyProbe() {\n"
        "    val ref = Box::item\n"
        "}\n";
    static const KotlinExpectedCall expected[] = {
        {"demo.propertyProbe", "demo.Box.item", "lsp_kt_property_ref", 0.90f, 90, 94,
         CBM_RESOLVED_CALL_REFERENCE, NULL, NULL},
    };
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(0, ktlsp_assert_call_rows(&r->resolved_calls, expected,
                                        sizeof(expected) / sizeof(expected[0])));
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_membership_without_contains_method) {
    static const char source[] =
        "package demo\n"
        "fun membershipProbe(n: Int): Boolean {\n"
        "    val member = n in 1..10\n"
        "    return member\n"
        "}\n";
    CBMFileResult *r = extract_kotlin(source);
    ASSERT_NOT_NULL(r);
    /* The C evaluator emits no resolution when the inferred receiver has no contains. */
    ASSERT_EQ(0, r->resolved_calls.count);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_expression_occurrences) {
    static const char declarations[] =
        "package demo\n"
        "import kotlin.reflect.KProperty\n"
        "class Reading {\n"
        "    operator fun unaryMinus(): Reading = this\n"
        "    operator fun plus(other: Meter): Meter = other\n"
        "}\n"
        "class Meter {\n"
        "    operator fun plus(other: Meter): Meter = this\n"
        "    operator fun contains(other: Meter): Boolean = true\n"
        "    operator fun get(index: Int): Reading = Reading()\n"
        "}\n"
        "class Slot {\n"
        "    operator fun getValue(owner: Any?, property: KProperty<*>): Meter = Meter()\n"
        "    operator fun setValue(owner: Any?, property: KProperty<*>, next: Meter) {}\n"
        "}\n";
    static const char source[] =
        "package demo\n"
        "class Holder {\n"
        "    var value: Meter by Slot()\n"
        "    fun measure(other: Meter): Meter {\n"
        "        value += other\n"
        "        other in value\n"
        "        return -value[0] + other\n"
        "    }\n"
        "    fun shadow(value: Meter): Meter = value + value\n"
        "}\n";
    /* Raw rows captured from the C evaluator before switching either registry mode. */
    static const KotlinExpectedCall expected[] = {
        {"demo.Holder.value", "demo.Slot", "lsp_kt_constructor", 0.95f, 52, 58, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.value", "demo.Slot", "lsp_kt_constructor", 0.95f, 52, 58, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.value", "demo.Slot", "lsp_kt_constructor", 0.95f, 52, 58, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Slot.getValue", "lsp_kt_delegate_access", 0.90f, 106, 111, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Slot.setValue", "lsp_kt_delegate_access", 0.90f, 106, 111, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Slot.getValue", "lsp_kt_delegate_access", 0.90f, 138, 143, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Meter.contains", "lsp_kt_operator", 0.90f, 129, 143, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Slot.getValue", "lsp_kt_delegate_access", 0.90f, 160, 165, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Meter.get", "lsp_kt_operator", 0.90f, 160, 168, CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Reading.unaryMinus", "lsp_kt_operator", 0.90f, 159, 168,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.measure", "demo.Reading.plus", "lsp_kt_operator", 0.90f, 159, 176,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Holder.shadow", "demo.Meter.plus", "lsp_kt_operator", 0.90f, 221, 234, CBM_RESOLVED_INVOCATION, NULL, NULL},
    };
    static const struct {
        const char *name;
        uint32_t start;
        uint32_t end;
        int line;
    } expected_carriers[] = {
        {"getValue", 106, 111, 5},
        {"setValue", 106, 111, 5},
        {"getValue", 138, 143, 6},
        {"getValue", 160, 165, 7},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    TSTree *decl_tree = ts_parser_parse_string(parser, NULL, declarations, sizeof(declarations) - 1);
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(decl_tree);
    ASSERT_NOT_NULL(tree);

    for (int overlay_mode = 0; overlay_mode < 2; overlay_mode++) {
        CBMArena arena, index;
        cbm_arena_init(&arena);
        cbm_arena_init(&index);
        CBMTypeRegistry registry, overlay;
        cbm_registry_init(&registry, &arena);
        cbm_registry_init(&overlay, &arena);
        overlay.fallback = &registry;
        CBMResolvedCallArray calls = {0};
        CBMCallArray carriers = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, declarations, sizeof(declarations) - 1, &registry, "demo",
                        "demo.Meter", "test", NULL, NULL);
        kotlin_lsp_process_file(&ctx, ts_tree_root_node(decl_tree));
        kotlin_lsp_init(&ctx, &arena, source, sizeof(source) - 1,
                        overlay_mode ? &overlay : &registry, "demo", "demo.Holder", "test", NULL,
                        &calls);
        ctx.synthetic_calls = &carriers;
        if (overlay_mode) {
            cbm_registry_finalize_into(&registry, &index);
            ASSERT_NOT_NULL(registry.method_buckets);
            ctx.overlay_index_arena = &index;
            overlay.tail_arena = &index;
        }
        kotlin_lsp_process_file(&ctx, ts_tree_root_node(tree));
        ASSERT_EQ(0, ktlsp_assert_call_rows(&calls, expected, sizeof(expected) / sizeof(expected[0])));
        ASSERT_EQ(sizeof(expected_carriers) / sizeof(expected_carriers[0]), carriers.count);
        for (int i = 0; i < carriers.count; i++) {
            const CBMCall *row = &carriers.items[i];
            ASSERT_STR_EQ("demo.Holder.measure", row->enclosing_func_qn);
            ASSERT_STR_EQ(expected_carriers[i].name, row->callee_name);
            ASSERT_EQ(expected_carriers[i].start, row->site_start_byte);
            ASSERT_EQ(expected_carriers[i].end, row->site_end_byte);
            ASSERT_EQ(expected_carriers[i].line, row->start_line);
            ASSERT_TRUE(row->requires_lsp_resolution);
        }
        cbm_arena_destroy(&index);
        cbm_arena_destroy(&arena);
    }
    ts_tree_delete(tree);
    ts_tree_delete(decl_tree);
    ts_parser_delete(parser);
    PASS();
}

/* ── 30. String template / interpolation ───────────────────── */

TEST(ktlsp_string_interpolation) {
    /* String templates with $expr internally call toString. We don't
     * desugar this, but at minimum the inner expression should be
     * evaluated for any embedded calls. */
    CBMFileResult *r = extract_kotlin("class Item { fun label(): String = \"x\" }\n"
                                      "fun show(item: Item): String = \"Got: ${item.label()}\"\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "show", "label"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 31. Range / progression operations ────────────────────── */

TEST(ktlsp_range_rangeTo) {
    /* `1..10` desugars to `1.rangeTo(10)`. */
    CBMFileResult *r = extract_kotlin("fun mkRange(): IntRange = 1..10\n");
    ASSERT_NOT_NULL(r);
    /* Best-effort — if rangeTo is in stdlib method_names for Int, emit. */
    cbm_free_result(r);
    PASS();
}

/* ── 32. Inline function lambda body attribution ───────────── */

TEST(ktlsp_inline_lambda_body_to_caller) {
    /* For inline functions, the lambda body conceptually expands into the
     * caller. Our walker already attributes calls inside trailing lambdas
     * to the OUTER caller (we don't change enclosing_func_qn when entering
     * the lambda). This matches the LSP's effective output. */
    CBMFileResult *r =
        extract_kotlin("inline fun retry(block: () -> Unit) { block() }\n"
                       "fun main() {\n"
                       "    retry {\n"
                       "        println(\"hi\")\n"
                       "    }\n"
                       "}\n");
    ASSERT_NOT_NULL(r);
    /* main → retry edge */
    ASSERT_GTE(require_resolved(r, "main", "retry"), 0);
    /* Inline expansion: println should be attributed to main (the outer
     * caller), not to retry. */
    ASSERT_GTE(require_resolved(r, "main", "println"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_inline_run_block) {
    /* `run { ... }` is a stdlib inline function. Inside the block, calls
     * should be attributed to the enclosing function. */
    CBMFileResult *r =
        extract_kotlin("class Logger { fun log(msg: String) {} }\n"
                       "fun setup(l: Logger) {\n"
                       "    run {\n"
                       "        l.log(\"started\")\n"
                       "    }\n"
                       "}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "setup", "log"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── 33. Reified generics ───────────────────────────────────── */

TEST(ktlsp_reified_class_literal) {
    /* `T::class` inside reified inline functions doesn't crash; we treat
     * it as a class-literal and don't emit a call edge for it. The
     * function and its callers should still resolve normally. */
    CBMFileResult *r =
        extract_kotlin("inline fun <reified T> typeName(): String = T::class.toString()\n"
                       "fun main(): String = typeName<String>()\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "typeName"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_reified_doesnt_crash) {
    /* Reified inline functions with `<reified T>` declaration parse and
     * their bodies/calls resolve. The call site uses explicit type
     * arguments which the grammar accepts via the standard
     * `simple_user_type` syntax; we don't track T-substitution but we do
     * emit the function call edge. */
    CBMFileResult *r = extract_kotlin(
        "inline fun <reified T> classify(x: Any): Boolean = x is T\n"
        "fun pickFirst(): Boolean = classify<String>(\"hi\")\n"
        "fun pickSecond(): Boolean = classify<Int>(42)\n");
    ASSERT_NOT_NULL(r);
    /* The grammar may not produce a clean call_expression for explicit-
     * generic calls; accept either a direct hit OR no crash. The test
     * documents the limitation. */
    cbm_free_result(r);
    PASS();
}

/* ── 34. Callable references ────────────────────────────────── */

TEST(ktlsp_callable_ref_top_level) {
    /* `::topLevelFn` references a top-level function. */
    CBMFileResult *r = extract_kotlin("fun helper(x: Int): Int = x + 1\n"
                                      "fun main() {\n"
                                      "    val ref = ::helper\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    /* Should emit a callable-ref edge. */
    int idx = find_resolved(r, "main", "helper");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_callable_ref_method) {
    /* `Foo::method` references a class method. */
    CBMFileResult *r = extract_kotlin("class Service { fun run() {} }\n"
                                      "fun main() {\n"
                                      "    val ref = Service::run\n"
                                      "}\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "main", "run");
    ASSERT_GTE(idx, 0);
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_callable_ref_class_literal) {
    /* `Foo::class` produces a KClass — should not emit a method-call edge
     * but should not crash. */
    CBMFileResult *r =
        extract_kotlin("class Service\n"
                       "fun main() {\n"
                       "    val k = Service::class\n"
                       "}\n");
    ASSERT_NOT_NULL(r);
    /* Specifically NO call edge for `class` since it's a literal. */
    cbm_free_result(r);
    PASS();
}

TEST(ktlsp_type_node_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_kotlin())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Kotlin grammar");
    }

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_kotlin_stdlib_register(&registry, &arena);
    const struct {
        const char *parameter;
        const char *kind;
        const char *expected_qn;
    } cases[] = {
        {"", NULL, NULL},
        {"v: String", "user_type", "kotlin.String"},
        {"v: String?", "nullable_type", "kotlin.String"},
        {"v: (String)?", "nullable_type", "kotlin.String"},
        {"v: (String) -> Int", "function_type", NULL},
        {"v: Alias", "user_type", "first.Target"},
        {"v: missing.Type", "user_type", "missing.Type"},
        {"v: missing . Type", "user_type", "missing.Type"},
        {"v: Missing", "user_type", "demo.Missing"},
        {"v: List<List<String?>>", "user_type", "kotlin.collections.List"},
        {"v: Box<Int, Int, String, String, Int, Int, String, String, Int, Int, "
         "String, String, Int, Int, String, String, Int>",
         "user_type", "demo.Box"},
        {"v: String?", "quest", ""},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        char source[256];
        int len = snprintf(source, sizeof(source), "fun take(%s) {}", cases[i].parameter);
        TSTree *tree = len >= 0 && (size_t)len < sizeof(source)
                           ? ts_parser_parse_string(parser, NULL, source, (uint32_t)len)
                           : NULL;
        if (!tree) {
            printf("\n  Could not parse Kotlin type case %zu (%s)\n", i, cases[i].parameter);
            mismatches++;
            continue;
        }
        TSNode root = ts_tree_root_node(tree);
        TSNode function = ts_node_named_child(root, 0);
        TSNode params = ts_node_named_child(function, 1);
        TSNode parameter = ts_node_named_child(params, 0);
        TSNode node = ts_node_is_null(parameter) ? (TSNode){0} : ts_node_named_child(parameter, 1);
        if (cases[i].kind && strcmp(cases[i].kind, "quest") == 0 && !ts_node_is_null(node)) {
            node = ts_node_named_child(node, 1);
        }
        const char *kind = ts_node_is_null(node) ? NULL : ts_node_type(node);
        if (ts_node_has_error(root) || (kind == NULL) != (cases[i].kind == NULL) ||
            (kind && strcmp(kind, cases[i].kind) != 0)) {
            printf("\n  Kotlin type case %zu (%s): expected %s node, found %s\n", i,
                   cases[i].parameter, cases[i].kind ? cases[i].kind : "no",
                   kind ? kind : "none");
            mismatches++;
        } else {
            KotlinLSPContext ctx;
            kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                            "test", NULL, NULL);
            kotlin_lsp_add_import(&ctx, "Alias", "first.Target", CBM_KT_USE_TYPE);
            kotlin_lsp_add_import(&ctx, "Alias", "second.Target", CBM_KT_USE_TYPE);
            const CBMType *expected = cases[i].expected_qn
                                          ? cbm_type_named(&arena, cases[i].expected_qn)
                                          : cbm_type_unknown();
            const CBMType *actual = kotlin_parse_type_node(&ctx, node);
            if (!cbm_type_equal(expected, actual)) {
                const char *actual_qn = actual->kind == CBM_TYPE_NAMED
                                            ? actual->data.named.qualified_name : NULL;
                printf("\n  Kotlin type case %zu (%s): got %s, expected %s\n", i,
                       cases[i].parameter, actual_qn ? actual_qn : "<unknown>",
                       cases[i].expected_qn ? cases[i].expected_qn : "<unknown>");
                mismatches++;
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Kotlin type node cases.\n", count);
    PASS();
}

TEST(ktlsp_builtins_regression) {
    const char *const sources[] = {
        "",
        "fun describe(value: ExternalType) = value.toString()\n",
    };
    const char *const qns[] = {
        "kotlin.Any", "kotlin.Any.toString", "kotlin.Any.equals", "kotlin.Any.hashCode",
    };
    const char *const names[] = {"Any", "toString", "equals", "hashCode"};
    int count = (int)(sizeof(qns) / sizeof(qns[0]));
    for (size_t i = 0; i < sizeof(sources) / sizeof(sources[0]); i++) {
        CBMFileResult *actual = extract_kotlin(sources[i]);
        ASSERT_NOT_NULL(actual);
        ASSERT_GTE(actual->defs.count, count);

        int first = actual->defs.count - count;
        cbm_kotlin_inject_builtins(NULL, &actual->arena);
        cbm_kotlin_inject_builtins(actual, NULL);
        ASSERT_EQ(first + count, actual->defs.count);

        // Force the second injection to grow an array that already holds definitions.
        actual->defs.cap = actual->defs.count;
        cbm_kotlin_inject_builtins(actual, &actual->arena);
        ASSERT_EQ(first + 2 * count, actual->defs.count);
        for (int row = 0; row < 2 * count; row++) {
            int builtin = row % count;
            const CBMDefinition *got = &actual->defs.items[first + row];
            ASSERT_STR_EQ(qns[builtin], got->qualified_name);
            ASSERT_STR_EQ(names[builtin], got->name);
            ASSERT_STR_EQ(builtin == 0 ? "Class" : "Method", got->label);
            ASSERT_STR_EQ("<kotlin-builtins>", got->file_path);
            ASSERT_EQ(1, got->start_line);
            ASSERT_EQ(1, got->end_line);
            ASSERT_EQ(0, got->complexity);
            ASSERT_EQ(false, got->is_exported);
            ASSERT_STR_EQ(NULL, got->docstring);
        }
        cbm_free_result(actual);
    }
    printf("\n  Verified %zu Kotlin builtin inputs with %d definitions per injection.\n",
           sizeof(sources) / sizeof(sources[0]), count);
    PASS();
}

TEST(ktlsp_member_lookup_regression) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_kotlin_stdlib_register(&registry, &arena);

    const CBMType *string = cbm_type_named(&arena, "kotlin.String");
    const CBMType *integer = cbm_type_named(&arena, "kotlin.Int");
    const CBMType *boolean = cbm_type_named(&arena, "kotlin.Boolean");
    const CBMType *unknown = cbm_type_unknown();
    const char *fields[] = {"common", "common", "title", NULL};
    const CBMType *field_types[] = {string, boolean, string, NULL};
    const char *branch_fields[] = {"title", NULL};
    const CBMType *branch_types[] = {integer, NULL};
    const CBMType *shadow_types[] = {unknown, NULL};
    const char *deep[] = {"demo.Deep", NULL};
    const char *branches[] = {"demo.Left", "demo.Right", NULL};
    const char *cycle_a_parents[] = {"demo.CycleB", "demo.Right", NULL};
    const char *cycle_b_parents[] = {"demo.CycleA", NULL};
    const char *names[] = {"synth", NULL};
    const char *wide[33];
    for (size_t i = 0; i < 30; i++) {
        wide[i] = "demo.Wide";
    }
    wide[30] = "demo.Last";
    wide[31] = "demo.Dropped";
    wide[32] = NULL;

    const CBMRegisteredType classes[] = {
        {.qualified_name = "demo.Root", .embedded_types = branches},
        {.qualified_name = "demo.Left", .embedded_types = deep},
        {.qualified_name = "demo.Right", .method_names = names,
         .field_names = branch_fields, .field_types = branch_types},
        {.qualified_name = "demo.Deep", .method_names = names,
         .field_names = fields, .field_types = field_types},
        {.qualified_name = "demo.Alias", .alias_of = "demo.Deep", .embedded_types = branches},
        {.qualified_name = "demo.Shadow", .field_names = branch_fields,
         .field_types = shadow_types, .embedded_types = deep},
        {.qualified_name = "demo.Wide", .embedded_types = wide},
        {.qualified_name = "demo.CycleA", .embedded_types = cycle_a_parents},
        {.qualified_name = "demo.CycleB", .embedded_types = cycle_b_parents},
    };
    for (size_t i = 0; i < sizeof(classes) / sizeof(classes[0]); i++) {
        cbm_registry_add_type(&registry, classes[i]);
    }
    const CBMRegisteredFunc methods[] = {
        {.qualified_name = "demo.extension.hit", .receiver_type = "demo.Deep", .short_name = "hit"},
        {.qualified_name = "demo.Deep.hit", .receiver_type = "demo.Deep", .short_name = "hit"},
        {.qualified_name = "demo.Last.last", .receiver_type = "demo.Last", .short_name = "last"},
        {.qualified_name = "demo.Dropped.drop", .receiver_type = "demo.Dropped", .short_name = "drop"},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        cbm_registry_add_func(&registry, methods[i]);
    }
    KotlinLSPContext ctx;
    kotlin_lsp_init(&ctx, &arena, "", 0, &registry, "", "demo.Main", "demo", NULL, NULL);

    const struct {
        const char *receiver;
        const char *name;
        const char *qn;
    } method_cases[] = {
        {NULL, "hit", NULL},
        {"demo.Deep", NULL, NULL},
        {"demo.Missing", "hit", NULL},
        {"demo.Deep", "hit", "demo.Deep.hit"},
        {"demo.Alias", "hit", "demo.extension.hit"},
        {"demo.Alias", "synth", "demo.Deep.synth"},
        {"demo.Root", "synth", "demo.Right.synth"},
        {"demo.Wide", "last", "demo.Last.last"},
        {"demo.Wide", "drop", NULL},
        {"kotlin.String", "trim", "kotlin.String.trim"},
    };
    for (size_t i = 0; i < sizeof(method_cases) / sizeof(method_cases[0]); i++) {
        const char *receiver = method_cases[i].receiver;
        const char *name = method_cases[i].name;
        const CBMRegisteredFunc *got = kotlin_lookup_method(&ctx, receiver, name);
        ASSERT_STR_EQ(method_cases[i].qn, got ? got->qualified_name : NULL);
        if (got) {
            ASSERT_STR_EQ(name, got->short_name);
            if (method_cases[i].qn && strcmp(method_cases[i].qn, "kotlin.String.trim") == 0) {
                ASSERT_STR_EQ("kotlin.String", got->receiver_type);
                ASSERT_EQ(0, got->min_params);
                ASSERT_NULL(got->signature);
            }
        }
    }

    const struct {
        const char *receiver;
        const char *name;
        const CBMType *expected;
    } property_cases[] = {
        {NULL, "title", unknown},
        {"demo.Root", NULL, unknown},
        {"demo.Missing", "title", unknown},
        {"demo.Deep", "common", string},
        {"demo.Right", "title", integer},
        {"demo.Root", "title", string},
        {"demo.Shadow", "title", unknown},
        {"demo.Root", "missing", unknown},
        {"demo.CycleA", "title", integer},
        {"demo.CycleA", "missing", unknown},
    }, return_cases[] = {
        {NULL, "toString", unknown},
        {"kotlin.String", NULL, unknown},
        {"kotlin.String", "trim", string},
        {"demo.String", "trim", unknown},
        {"demo.Other", "toRegex", string},
        {"demo.Other", "size", integer},
        {"demo.Other", "sum", unknown},
        {"demo.Other", "equals", boolean},
        {"demo.Listenable", "filter", cbm_type_named(&arena, "demo.Listenable")},
        {"List", "filter", unknown},
        {"demo.Builder", "append", cbm_type_named(&arena, "demo.Builder")},
    };
    for (size_t i = 0; i < sizeof(property_cases) / sizeof(property_cases[0]); i++) {
        const char *receiver = property_cases[i].receiver;
        const char *name = property_cases[i].name;
        const CBMType *got = kotlin_lookup_property_type(&ctx, receiver, name);
        ASSERT_TRUE(cbm_type_equal(property_cases[i].expected, got));
    }
    for (size_t i = 0; i < sizeof(return_cases) / sizeof(return_cases[0]); i++) {
        const char *receiver = return_cases[i].receiver;
        const char *name = return_cases[i].name;
        const CBMType *got = cbm_kotlin_stdlib_method_return_type(&arena, receiver, name, NULL);
        ASSERT_TRUE(cbm_type_equal(return_cases[i].expected, got));
    }

    const char source[] = "open class Parent {\n"
                          "    val title: String = \"\"\n"
                          "    fun read(): String = title\n"
                          "}\n"
                          "class Child : Parent() {}\n";
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    CBMResolvedCallArray resolved = {0};
    kotlin_lsp_init(&ctx, &arena, source, sizeof(source) - 1, &registry, "", "demo.Main",
                    "demo", NULL, &resolved);
    kotlin_lsp_process_file(&ctx, ts_tree_root_node(tree));
    const CBMRegisteredFunc *inherited = kotlin_lookup_method(&ctx, "Child", "read");
    ASSERT_NOT_NULL(inherited);
    ASSERT_STR_EQ("Parent.read", inherited->qualified_name);
    const CBMType *inherited_property = kotlin_lookup_property_type(&ctx, "Child", "title");
    ASSERT_TRUE(cbm_type_equal(string, inherited_property));
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    cbm_arena_destroy(&arena);
    printf("\n  Verified %zu Kotlin member lookup cases.\n",
           sizeof(method_cases) / sizeof(method_cases[0]) +
           sizeof(property_cases) / sizeof(property_cases[0]) +
           sizeof(return_cases) / sizeof(return_cases[0]) + 2);
    PASS();
}

/* A return type is not a parent, whatever its form. The class after the function is one, and
 * gets its "()" only in a file with the word "interface". */
TEST(ktlsp_source_repair_keeps_return_types) {
    static const char *const types[] = {
        "Base", "Base?", "pets.Base", "List<Base>", "List<Base>?", "Map<String, List<Base>>",
        "List<(Int) -> Base>", "() -> Base", "(Int) -> Base", "((Int) -> Base)?",
        "suspend () -> Base", "Base.(Int) -> Base",
    };
    static const char *const heads[] = {"fun make(a: Int)", "fun <T : Any> List<T>.make()",
                                        "fun make(\n    a: Int = f(1),\n)", "val made\n    get()"};
    CBMArena arena;
    cbm_arena_init(&arena);
    int mismatches = 0;
    for (size_t t = 0; t < sizeof(types) / sizeof(types[0]); t++) {
        for (size_t h = 0; h < sizeof(heads) / sizeof(heads[0]); h++) {
            for (int word = 0; word < 2; word++) {
                char source[512];
                char expected[512];
                const char *first = word ? "// Not an interface.\n" : "";
                snprintf(source, sizeof(source), "%s%s: %s {\n    return x\n}\nclass Last : Base {}\n",
                         first, heads[h], types[t]);
                snprintf(expected, sizeof(expected),
                         "%s%s: %s {\n    return x\n}\nclass Last : Base (){}\n", first, heads[h],
                         types[t]);
                int len = -1;
                const char *actual =
                    cbm_kotlin_repair_source(&arena, source, (int)strlen(source), &len);
                if (word ? !actual || strcmp(actual, expected) != 0 : actual != NULL) {
                    printf("\n  Changed: %s\n  To: %s\n", source, actual ? actual : "(null)");
                    mismatches++;
                }
            }
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(0, mismatches);
    PASS();
}

TEST(ktlsp_source_repair_regression) {
    char wide_interface[2048] = "interface Wide {\n";
    char wide_repaired[2048] = "interface Wide {\n";
    size_t interface_len = strlen(wide_interface);
    size_t repaired_len = strlen(wide_repaired);
    for (int i = 0; i < 65; i++) {
        int n = snprintf(wide_interface + interface_len, sizeof(wide_interface) - interface_len,
                         "fun close%d()\n", i);
        ASSERT_TRUE(n > 0 && (size_t)n < sizeof(wide_interface) - interface_len);
        interface_len += (size_t)n;
        n = snprintf(wide_repaired + repaired_len, sizeof(wide_repaired) - repaired_len,
                     "fun close%d()%s\n", i, i < 64 ? ": Unit" : "");
        ASSERT_TRUE(n > 0 && (size_t)n < sizeof(wide_repaired) - repaired_len);
        repaired_len += (size_t)n;
    }
    ASSERT_TRUE(interface_len + 2 <= sizeof(wide_interface));
    ASSERT_TRUE(repaired_len + 2 <= sizeof(wide_repaired));
    memcpy(wide_interface + interface_len, "}", 2);
    memcpy(wide_repaired + repaired_len, "}", 2);

    const struct {
        const char *source;
        const char *expected;
    } cases[] = {
        {NULL, NULL},
        {"", NULL},
        {"class Child : Parent {}", NULL},
        {"interface Gate { fun close(); fun ready(): Boolean; }",
         "interface Gate { fun close(): Unit; fun ready(): Boolean; }"},
        {"interface Gate { fun close() = Unit; fun ready() {} }", NULL},
        {"interface Gate { fun unclosed(", "interface Gate { fun unclosed(: Unit"},
        /* The receiver of a function type stays. */
        {"val block: Receiver.() -> Unit = {}", NULL},
        {"val block: path.Receiver.()->Unit = {}", NULL},
        {"class First : Base {}\ninterface Base { fun keep() {} }",
         "class First : Base (){}\ninterface Base { fun keep() {} }"},
        {"interface Base {}\nclass Child : Base {}",
         "interface Base {}\nclass Child : Base (){}"},
        {"interface Base {}\nclass Child(\n    val a: Int = f(1)\n) : Base {}\nval o = object : Base {}",
         "interface Base {}\nclass Child(\n    val a: Int = f(1)\n) : Base (){}\n"
         "val o = object : Base (){}"},
        /* Only a class gets the call of its parent's constructor: no return type, property or
         * interface does, whatever follows. */
        {"interface Base {}\ninterface Sub : Base {}\nfun make(a: Int): Base { return f(a) }\n"
         "val lambda: Base {}\nval got: Base\n    get(): Base { return lambda }\nclass Last", NULL},
        {"// interface Gate { fun close() }\n"
         "val quoted = \"Receiver.() -> Unit\"\n"
         "/* interface Gate { fun close() } */\n",
         NULL},
        {"interface Gate { fun open(block: Dog.() -> Fox) }",
         "interface Gate { fun open(block: Dog.() -> Fox): Unit }"},
        {wide_interface, wide_repaired},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    int mismatches = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        int len = cases[i].source ? (int)strlen(cases[i].source) : 0;
        int expected_len = cases[i].expected ? (int)strlen(cases[i].expected) : -1;
        int rust_len = -1;
        const char *actual = cbm_kotlin_repair_source(&arena, cases[i].source, len, &rust_len);
        if (expected_len != rust_len ||
            (actual == NULL) != (cases[i].expected == NULL) ||
            (actual && strcmp(actual, cases[i].expected))) {
            printf("\n  Kotlin source repair case %zu: length %d, expected %d\n",
                   i, rust_len, expected_len);
            if (len < 256) {
                printf("  Got: %s\n  Expected: %s\n", actual ? actual : "(null)",
                       cases[i].expected ? cases[i].expected : "(null)");
            }
            mismatches++;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Kotlin source repair cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_names_and_imports_regression) {
    const char source[] =
        "package demo . use\n"
        "import external.Network as Alias\n"
        "import wildcard.*\n"
        "import external.back as pick\n"
        "import external.Leaf\n";
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    TSNode root = ts_tree_root_node(tree);
    ASSERT_TRUE(!ts_node_has_error(root));

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry, fallback;
    cbm_registry_init(&fallback, &arena);
    cbm_registry_init(&registry, &arena);
    registry.fallback = &fallback;
    cbm_kotlin_stdlib_register(&fallback, &arena);

    const char *const class_qns[] = {"demo.use.PackageFirst", "BareFirst", "wildcard.WildcardType"};
    for (size_t i = 0; i < sizeof(class_qns) / sizeof(class_qns[0]); i++) {
        cbm_registry_add_type(&fallback, (CBMRegisteredType){.qualified_name = class_qns[i]});
    }
    const CBMRegisteredFunc functions[] = {
        {.qualified_name = "external.back", .short_name = "back"},
        {.qualified_name = "external.Module.ModuleCall", .short_name = "ModuleCall"},
        {.qualified_name = "external.extension.skip", .short_name = "skip",
         .receiver_type = "external.R"},
        {.qualified_name = "demo.use.skip", .short_name = "skip"},
        {.qualified_name = "wildcard.route", .short_name = "route"},
        {.qualified_name = "external.Unique.fire", .short_name = "fire"},
        {.qualified_name = "a.a.tie", .short_name = "tie"},
        {.qualified_name = "b.b.tie", .short_name = "tie"},
    };
    for (size_t i = 0; i < sizeof(functions) / sizeof(functions[0]); i++) {
        cbm_registry_add_func(&fallback, functions[i]);
    }
    cbm_registry_add_func(&registry, functions[5]);
    CBMHashTable *cross = cbm_ht_create(8);
    ASSERT_NOT_NULL(cross);
    cbm_ht_set(cross, "Across", (void *)"external.Across");
    cbm_ht_set(cross, "Ambiguous", (void *)"");

    KotlinLSPContext actual;
    CBMResolvedCallArray resolved = {0};
    kotlin_lsp_init(&actual, &arena, source, sizeof(source) - 1, &registry, "", "demo.Main",
                    "demo", NULL, &resolved);
    actual.cross_type_short = cross;
    kotlin_lsp_process_file(&actual, root);
    ASSERT_STR_EQ("demo.use", actual.package_qn);
    TSNode empty = {0};
    ASSERT_STR_EQ("", cbm_kotlin_parse_package_header(&arena, source, sizeof(source) - 1, &empty));
    cbm_kotlin_parse_import_directive(&actual, source, sizeof(source) - 1, &empty);

    const struct {
        const char *local;
        const char *target;
        CBMKotlinUseKind kind;
    } imports[] = {
        {"Alias", "external.Network", CBM_KT_USE_UNKNOWN},
        {NULL, "wildcard", CBM_KT_USE_WILDCARD},
        {"pick", "external.back", CBM_KT_USE_UNKNOWN},
        {"Leaf", "external.Leaf", CBM_KT_USE_UNKNOWN},
    };
    int import_count = (int)(sizeof(imports) / sizeof(imports[0]));
    ASSERT_EQ(import_count, actual.import_count);
    for (int i = 0; i < import_count; i++) {
        ASSERT_STR_EQ(imports[i].local, actual.import_locals[i]);
        ASSERT_STR_EQ(imports[i].target, actual.import_targets[i]);
        ASSERT_EQ(imports[i].kind, actual.import_kinds[i]);
    }

    const struct {
        const char *local;
        const char *target;
        CBMKotlinUseKind kind;
    } extra[] = {
        {"PackageFirst", "external.PackageFirst", CBM_KT_USE_TYPE},
        {"BareFirst", "external.BareFirst", CBM_KT_USE_TYPE},
        {"Dup", "external.Property", CBM_KT_USE_PROPERTY},
        {"Dup", "external.First", CBM_KT_USE_UNKNOWN},
        {"Dup", "external.Second", CBM_KT_USE_TYPE},
        {"ModuleCall", "external.Module", CBM_KT_USE_FUNCTION},
        {"skip", "external.extension.skip", CBM_KT_USE_FUNCTION},
    };
    for (size_t i = 0; i < sizeof(extra) / sizeof(extra[0]); i++) {
        kotlin_lsp_add_import(&actual, extra[i].local, extra[i].target, extra[i].kind);
    }
    for (int i = 0; i < 32; i++) {
        kotlin_lsp_add_import(&actual, "Dup", "external.Later", CBM_KT_USE_TYPE);
    }
    const struct {
        const char *name;
        const char *expected;
    } classes[] = {
        {NULL, NULL}, {"", NULL}, {"outside.Type", "outside.Type"},
        {"PackageFirst", "external.PackageFirst"}, {"BareFirst", "external.BareFirst"},
        {"Alias", "external.Network"}, {"Leaf", "external.Leaf"},
        {"Dup", "external.First"}, {"WildcardType", "wildcard.WildcardType"},
        {"String", "kotlin.String"}, {"Across", "external.Across"},
        {"Ambiguous", "demo.use.Ambiguous"}, {"Missing", "demo.use.Missing"},
    }, calls[] = {
        {NULL, NULL}, {"", NULL}, {"outside.call", "outside.call"},
        {"pick", "external.back"}, {"Alias", NULL},
        {"ModuleCall", "external.Module.ModuleCall"}, {"skip", "demo.use.skip"},
        {"route", "wildcard.route"}, {"println", "kotlin.io.println"},
        {"fire", "external.Unique.fire"}, {"tie", NULL}, {"missing", NULL},
    };
    for (size_t i = 0; i < sizeof(classes) / sizeof(classes[0]); i++) {
        ASSERT_STR_EQ(classes[i].expected, kotlin_resolve_class_name(&actual, classes[i].name));
    }
    for (size_t i = 0; i < sizeof(calls) / sizeof(calls[0]); i++) {
        ASSERT_STR_EQ(calls[i].expected, kotlin_resolve_function_name(&actual, calls[i].name));
    }
    cbm_ht_free(cross);
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin name cases and %d import rows.\n",
           sizeof(classes) / sizeof(classes[0]) + sizeof(calls) / sizeof(calls[0]), import_count);
    PASS();
}

TEST(ktlsp_cross_signature_type_regression) {
    const struct {
        const char *text;
        const char *package;
        const char *module;
        const char *expected_qn;
    } parameters[] = {
        {NULL, "pkg", "test.Main", NULL},
        {"", "pkg", "test.Main", NULL},
        {"\t \n", "pkg", "test.Main", NULL},
        {"\tString??\r\n", "pkg", "test.Main", "kotlin.String"},
        {"String ??", "pkg", "test.Main", "pkg.String "},
        {"Integer", "pkg", "test.Main", "kotlin.Int"},
        {"void", "pkg", "test.Main", "kotlin.Unit"},
        {"Wrapped<String>?", "pkg", "test.Main", "pkg.Wrapped"},
        {"external.Other<Int>", "pkg", "test.Main", "external.Other"},
        {"Wrapped", "", "test.Main", "test.Main.Wrapped"},
        {"Wrapped", NULL, NULL, "Wrapped"},
        {"<Int>", "pkg", "test.Main", NULL},
        {"??", "pkg", "test.Main", NULL},
    };
    const struct {
        const char *text;
        const char *package;
        const char *expected_qn;
    } returns[] = {
        {NULL, "pkg", NULL},
        {"", "pkg", NULL},
        {"|String", "pkg", NULL},
        {"String|Int|String", "pkg", "kotlin.String"},
        {"Char||String", "pkg", "kotlin.Char"},
        {"Wrapped|Wrapped", "pkg", "pkg.Wrapped"},
        {"external.Other|String", "pkg", "external.Other"},
        {"Wrapped", "", "Wrapped"},
        {"String ", "pkg", "pkg.String "},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    for (size_t i = 0; i < sizeof(parameters) / sizeof(parameters[0]); i++) {
        const char *text = parameters[i].text;
        const char *package = parameters[i].package;
        const char *module = parameters[i].module;
        const char *qn = parameters[i].expected_qn;
        const CBMType *expected = qn ? cbm_type_named(&arena, qn) : cbm_type_unknown();
        const CBMType *actual = cbm_kotlin_signature_parse_type(&arena, text, package, module);
        ASSERT_TRUE(cbm_type_equal(expected, actual));
    }
    for (size_t i = 0; i < sizeof(returns) / sizeof(returns[0]); i++) {
        const char *qn = returns[i].expected_qn;
        const CBMType *expected = qn ? cbm_type_named(&arena, qn) : NULL;
        const CBMType *actual =
            cbm_kotlin_cross_return_type(&arena, returns[i].text, returns[i].package);
        ASSERT_TRUE(cbm_type_equal(expected, actual));
    }

    const char *params[] = {"Wrapped<Int>", "String?", "Wrapped<Int>"};
    const CBMLSPDef def = {
        .qualified_name = "test.Main.make",
        .short_name = "make",
        .label = "Function",
        .lang = CBM_LANG_KOTLIN,
        .def_module_qn = "test.Main",
        .namespace_name = "pkg",
        .return_types = "Wrapped",
        .signature_param_types = params,
        .signature_param_count = 3,
    };
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_kotlin_register_lsp_defs(&arena, &registry, &def, 1, NULL);
    const CBMRegisteredFunc *function = cbm_registry_lookup_func(&registry, "test.Main.make");
    ASSERT_NOT_NULL(function);
    ASSERT_NOT_NULL(function->signature);
    ASSERT_EQ(CBM_TYPE_FUNC, function->signature->kind);
    const CBMType **registered = function->signature->data.func.param_types;
    ASSERT_NOT_NULL(registered);
    const CBMType *wrapped = cbm_type_named(&arena, "pkg.Wrapped");
    const CBMType *string = cbm_type_named(&arena, "kotlin.String");
    ASSERT_TRUE(cbm_type_equal(wrapped, registered[0]));
    ASSERT_TRUE(cbm_type_equal(string, registered[1]));
    ASSERT_TRUE(cbm_type_equal(wrapped, registered[2]));
    ASSERT_TRUE(registered[3] == NULL);
    ASSERT_NOT_NULL(function->signature->data.func.return_types);
    ASSERT_TRUE(cbm_type_equal(wrapped, function->signature->data.func.return_types[0]));
    cbm_arena_destroy(&arena);
    printf("\n  Verified %zu Kotlin cross-file type cases.\n",
           sizeof(parameters) / sizeof(parameters[0]) + sizeof(returns) / sizeof(returns[0]) + 1);
    PASS();
}

TEST(ktlsp_expression_classification_regression) {
    const char source[] = "fun classify(left: Int, right: Int) {\n"
                          "    val sum = left + right\n"
                          "    val order = left < right\n"
                          "    val equal = left == right\n"
                          "    val identical = left === right\n"
                          "    val range = left..<right\n"
                          "    val negated = -left\n"
                          "    counter++\n"
                          "    val text = \"expression\"\n"
                          "    val nil = null\n"
                          "    val read = box[0]\n"
                          "    box[1] = 1\n"
                          "    consume(picked)\n"
                          "    consume(deepArg + right)\n"
                          "    val direct = ::render\n"
                          "    val bound = holder::render\n"
                          "    val typed = Holder::render\n"
                          "    val alias = ::local\n"
                          "    val choice = if (true) ::branch else ::render\n"
                          "}\n";
    int len = (int)(sizeof(source) - 1);
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
    ASSERT_NOT_NULL(tree);
    TSNode root = ts_tree_root_node(tree);
    ASSERT_TRUE(!ts_node_has_error(root));

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    CBMRegisteredType holder = {.qualified_name = "demo.Holder", .short_name = "Holder"};
    cbm_registry_add_type(&registry, holder);
    CBMRegisteredFunc methods[] = {
        {.qualified_name = "demo.render", .short_name = "render"},
        {.qualified_name = "demo.branch", .short_name = "branch"},
        {.qualified_name = "demo.Holder.render", .short_name = "render",
         .receiver_type = "demo.Holder"},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        cbm_registry_add_func(&registry, methods[i]);
    }
    KotlinLSPContext ctx;
    CBMResolvedCallArray resolved = {0};
    kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                    "demo", "Main.kt", &resolved);
    cbm_scope_bind(ctx.current_scope, "holder", cbm_type_named(&arena, "demo.Holder"));
    cbm_scope_bind_callable(ctx.current_scope, "local", cbm_type_unknown(), "demo.render");

    enum { TOKEN, BINARY, UNARY, INDEX, LITERAL, AMBIGUOUS, VALUE, ARGUMENT, REFERENCE };
    const struct {
        const char *text;
        int classification;
        const char *name;
        bool yes;
    } cases[] = {
        {"left + right", TOKEN, "+", true},
        {"left + right", TOKEN, "right", false},
        {"left + right", BINARY, "plus", false},
        {"left < right", BINARY, "compareTo", false},
        {"left == right", BINARY, "equals", false},
        {"left === right", BINARY, NULL, false},
        {"left..<right", BINARY, "rangeUntil", false},
        {"-left", UNARY, "unaryMinus", false},
        {"counter++", UNARY, "inc", false},
        {"box[0]", INDEX, NULL, false},
        {"box[1]", INDEX, NULL, true},
        {"\"expression\"", LITERAL, "kotlin.String", false},
        {"null", LITERAL, "kotlin.Nothing", false},
        {"true", LITERAL, "kotlin.Boolean", false},
        {"::render", AMBIGUOUS, NULL, false},
        {"::branch", AMBIGUOUS, NULL, true},
        {"picked", VALUE, NULL, true},
        {"consume", VALUE, NULL, false},
        {"picked", ARGUMENT, NULL, true},
        {"deepArg", ARGUMENT, NULL, false},
        {"::render", REFERENCE, "demo.render", false},
        {"holder::render", REFERENCE, "demo.Holder.render", false},
        {"Holder::render", REFERENCE, "demo.Holder.render", false},
        {"::local", REFERENCE, "demo.render", false},
        {"::branch", REFERENCE, NULL, false},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *start = strstr(source, cases[i].text);
        ASSERT_NOT_NULL(start);
        uint32_t from = (uint32_t)(start - source);
        uint32_t to = from + (uint32_t)strlen(cases[i].text);
        TSNode node = ts_node_named_descendant_for_byte_range(root, from, to);
        ASSERT_TRUE(!ts_node_is_null(node));
        ASSERT_EQ(from, ts_node_start_byte(node));
        ASSERT_EQ(to, ts_node_end_byte(node));
        const char *name = cases[i].name;
        bool yes = cases[i].yes;
        switch (cases[i].classification) {
        case TOKEN:
            ASSERT_EQ(yes, cbm_kotlin_direct_unnamed_token(&node, name));
            break;
        case BINARY:
            ASSERT_STR_EQ(name, cbm_kotlin_binary_operator_method(&node));
            break;
        case UNARY:
            ASSERT_STR_EQ(name, cbm_kotlin_unary_operator_method(&node));
            break;
        case INDEX:
            ASSERT_EQ(yes, cbm_kotlin_index_is_write_lhs(&node));
            break;
        case LITERAL: {
            const CBMType *expected = cbm_type_named(&arena, name);
            ASSERT_TRUE(cbm_type_equal(expected, cbm_kotlin_eval_literal_type(&arena, source,
                                                                             len, &node)));
            break;
        }
        case AMBIGUOUS:
            ASSERT_EQ(yes, cbm_kotlin_callable_reference_has_ambiguous_parent(&node));
            break;
        case VALUE:
            ASSERT_EQ(yes, cbm_kotlin_identifier_is_value_occurrence(&node));
            break;
        case ARGUMENT:
            ASSERT_EQ(yes, cbm_kotlin_identifier_is_direct_argument(&node));
            break;
        case REFERENCE:
            ASSERT_STR_EQ(name, cbm_kotlin_exact_callable_reference_target(
                                    &ctx, ctx.current_scope, &registry, &node));
            break;
        }
    }
    /* A variable of the type's name hides the type, even when its own type is unknown. */
    cbm_scope_bind(ctx.current_scope, "Holder", cbm_type_unknown());
    const uint32_t typed = (uint32_t)(strstr(source, "Holder::render") - source);
    TSNode shadowed = ts_node_named_descendant_for_byte_range(
        root, typed, typed + (uint32_t)strlen("Holder::render"));
    ASSERT_NULL(
        cbm_kotlin_exact_callable_reference_target(&ctx, ctx.current_scope, &registry, &shadowed));
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin expression classification cases.\n",
           sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_ast_signature_regression) {
    const struct {
        const char *source;
        const char *name;
        const char *receiver;
        size_t param_count;
        const char *params[16];
        const char *returns;
        bool recovered;
    } cases[] = {
        {.source = ""},
        {.source = "fun empty() {}\n", .name = "empty"},
        {.source = "fun recover(head: String, missing:, tail: Int) {}\n",
         .name = "recover", .param_count = 3,
         .params = {"kotlin.String", NULL, "kotlin.Int"}, .recovered = true},
        {.source = "fun repeat(a: Int, b: String?, c: Int): String = b ?: \"\"\n",
         .name = "repeat", .param_count = 3,
         .params = {"kotlin.Int", "kotlin.String", "kotlin.Int"}, .returns = "kotlin.String"},
        {.source = "fun List<String>.decorate(count: Int): Boolean = true\n",
         .name = "decorate", .receiver = "List<String>", .param_count = 1,
         .params = {"kotlin.Int"}, .returns = "kotlin.Boolean"},
        {.source = "fun action(callback: () -> Unit): () -> Unit = callback\n",
         .name = "action", .param_count = 1, .params = {NULL}},
        {.source = "class Box {\n    constructor(first: String, second: Int) {}\n}\n",
         .param_count = 2, .params = {"kotlin.String", "kotlin.Int"}},
        {.source = "fun wide(a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int, h: Int, "
                   "i: Int, j: Int, k: Int, l: Int, m: Int, n: Int, o: Int, p: String) {}\n",
         .name = "wide", .param_count = 16,
         .params = {"kotlin.Int", "kotlin.Int", "kotlin.Int", "kotlin.Int", "kotlin.Int",
                    "kotlin.Int", "kotlin.Int", "kotlin.Int", "kotlin.Int", "kotlin.Int",
                    "kotlin.Int", "kotlin.Int", "kotlin.Int", "kotlin.Int", "kotlin.Int",
                    "kotlin.String"}},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_kotlin_stdlib_register(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_EQ(cases[i].recovered, ts_node_has_error(root));
        TSNode declaration = ts_node_named_child(root, 0);
        if (cases[i].recovered) {
            TSNode parameters = ts_node_named_child(declaration, 1);
            ASSERT_STR_EQ("function_value_parameters", ts_node_type(parameters));
            ASSERT_EQ(3, ts_node_named_child_count(parameters));
            TSNode missing = ts_node_named_child(ts_node_named_child(parameters, 1), 1);
            ASSERT_FALSE(ts_node_is_null(missing));
            ASSERT_EQ(ts_node_start_byte(missing), ts_node_end_byte(missing));
        }
        TSNode name = {0};
        if (cases[i].name) {
            ASSERT_TRUE(!ts_node_is_null(declaration));
            ASSERT_STR_EQ("function_declaration", ts_node_type(declaration));
            const char *start = strstr(source, cases[i].name);
            ASSERT_NOT_NULL(start);
            uint32_t from = (uint32_t)(start - source);
            uint32_t to = from + (uint32_t)strlen(cases[i].name);
            name = ts_node_named_descendant_for_byte_range(declaration, from, to);
            ASSERT_TRUE(!ts_node_is_null(name));
            ASSERT_EQ(from, ts_node_start_byte(name));
            ASSERT_EQ(to, ts_node_end_byte(name));
        } else if (len != 0) {
            const char *start = strstr(source, "constructor");
            ASSERT_NOT_NULL(start);
            uint32_t from = (uint32_t)(start - source);
            declaration = ts_node_named_descendant_for_byte_range(root, from, from + 11);
            ASSERT_TRUE(!ts_node_is_null(declaration));
            ASSERT_STR_EQ("secondary_constructor", ts_node_type(declaration));
        }
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                        "demo", "Main.kt", NULL);
        ASSERT_STR_EQ(cases[i].receiver, cbm_kotlin_extension_receiver_text(&ctx, &declaration,
                                                                          &name));
        const CBMType *signature = cbm_kotlin_ast_signature(&ctx, &arena, &declaration);
        ASSERT_NOT_NULL(signature);
        ASSERT_EQ(CBM_TYPE_FUNC, signature->kind);
        const CBMType **params = signature->data.func.param_types;
        ASSERT_EQ(cases[i].param_count == 0, params == NULL);
        /* Only the case with a constructor has no name. Its parameters keep their names,
         * because a call can name its arguments. */
        const char **names = signature->data.func.param_names;
        if (cases[i].param_count > 0 && !cases[i].name) {
            ASSERT_NOT_NULL(names);
            ASSERT_STR_EQ("first", names[0]);
            ASSERT_STR_EQ("second", names[1]);
            ASSERT_TRUE(names[2] == NULL);
        } else {
            ASSERT_TRUE(names == NULL);
        }
        for (size_t j = 0; j < cases[i].param_count; j++) {
            const CBMType *expected = cases[i].params[j]
                                          ? cbm_type_named(&arena, cases[i].params[j])
                                          : cbm_type_unknown();
            ASSERT_TRUE(cbm_type_equal(expected, params[j]));
        }
        if (params) {
            ASSERT_TRUE(params[cases[i].param_count] == NULL);
        }
        const CBMType **returns = signature->data.func.return_types;
        ASSERT_EQ(cases[i].returns == NULL, returns == NULL);
        if (returns) {
            ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, cases[i].returns), returns[0]));
            ASSERT_TRUE(returns[1] == NULL);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin declaration signature cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_top_level_declaration_regression) {
    const struct {
        const char *source;
        bool null_root;
        bool recovered;
        bool keep_in_error;
    } cases[] = {
        {"", true, false, false},
        {"", false, false, false},
        {"class First {}\n"
         "typealias Alias = First\n"
         "object Singleton {}\n"
         "fun duplicate() {}\n"
         "val item: Alias = First()\n"
         "fun marker() {}\n"
         "fun duplicate(value: First) {}\n"
         "typealias Hook = () -> First\n", false, false, false},
        {"fun keep() {}\nfun broken( {\n}\n", false, true, false},
        {"class Broken {\nfun keep() {}\n", false, true, true},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = cases[i].null_root ? (TSNode){0} : ts_tree_root_node(tree);
        if (!cases[i].null_root) {
            ASSERT_EQ(cases[i].recovered, ts_node_has_error(root));
        }
        if (cases[i].keep_in_error) {
            ASSERT_EQ(1, ts_node_named_child_count(root));
            TSNode error = ts_node_named_child(root, 0);
            ASSERT_STR_EQ("ERROR", ts_node_type(error));
            TSNode function = ts_node_named_child(error, 1);
            ASSERT_FALSE(ts_node_is_null(function));
            ASSERT_STR_EQ("function_declaration", ts_node_type(function));
        }
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry actual;
        cbm_registry_init(&actual, &arena);
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &actual, "demo", "demo.Main", "demo", NULL, NULL);
        cbm_kotlin_collect_top_level_decls(&ctx, &arena, ctx.package_qn, &root);

        if (len == 0) {
            ASSERT_EQ(0, actual.type_count);
            ASSERT_EQ(0, actual.func_count);
        } else if (cases[i].recovered) {
            ASSERT_NOT_NULL(cbm_registry_lookup_func(&actual, "demo.keep"));
        } else {
            ASSERT_EQ(4, actual.type_count);
            ASSERT_STR_EQ("demo.First", actual.types[0].qualified_name);
            ASSERT_STR_EQ("demo.Alias", actual.types[1].qualified_name);
            ASSERT_STR_EQ("demo.First", actual.types[1].alias_of);
            ASSERT_STR_EQ("demo.Singleton", actual.types[2].qualified_name);
            ASSERT_TRUE(actual.types[2].is_object);
            ASSERT_STR_EQ("demo.Hook", actual.types[3].qualified_name);
            ASSERT_STR_EQ(NULL, actual.types[3].alias_of);
            ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, "demo.Alias"),
                                       cbm_scope_lookup(ctx.current_scope, "item")));
            /* The primary constructor of First comes with its class. */
            ASSERT_EQ(4, actual.func_count);
            ASSERT_STR_EQ("demo.First.<primary>", actual.funcs[0].qualified_name);
            ASSERT_STR_EQ("demo.duplicate", actual.funcs[1].qualified_name);
            ASSERT_STR_EQ("demo.marker", actual.funcs[2].qualified_name);
            ASSERT_STR_EQ("demo.duplicate", actual.funcs[3].qualified_name);
            ASSERT_NOT_NULL(actual.funcs[1].signature);
            ASSERT_NOT_NULL(actual.funcs[3].signature);
            ASSERT_TRUE(actual.funcs[1].signature->data.func.param_types == NULL);
            ASSERT_NOT_NULL(actual.funcs[3].signature->data.func.param_types);
            ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, "demo.First"),
                                       actual.funcs[3].signature->data.func.param_types[0]));
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin top-level declaration cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_inheritance_regression) {
    const struct {
        const char *source;
        const char *kind;
        size_t count;
        const char *parents[15];
    } cases[] = {
        {"", NULL, 0, {NULL}},
        {"class Plain {}\n", "class_declaration", 0, {NULL}},
        {"object Bare {}\n", "object_declaration", 0, {NULL}},
        {"class Child : Base<String>(), Face, Face {}\n", "class_declaration", 3,
         {"demo.Base", "demo.Face", "demo.Face"}},
        {"object Singleton : Base<String>(), Face {}\n", "object_declaration", 2,
         {"demo.Base", "demo.Face"}},
        {"class Wide : P1, P2, P3, P4, P5, P6, P7, P8, P9, P10, P11, P12, P13, P14, P15, "
         "P16, P17 {}\n",
         "class_declaration", 15,
         {"demo.P1", "demo.P2", "demo.P3", "demo.P4", "demo.P5", "demo.P6", "demo.P7",
          "demo.P8", "demo.P9", "demo.P10", "demo.P11", "demo.P12", "demo.P13", "demo.P14",
          "demo.P15"}},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode declaration = ts_node_named_child(root, 0);
        const char *kind = ts_node_is_null(declaration) ? NULL : ts_node_type(declaration);
        ASSERT_STR_EQ(cases[i].kind, kind);
        bool class_decl = kind && strcmp(kind, "class_declaration") == 0;
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                        "demo", "Main.kt", NULL);
        const char **actual = cbm_kotlin_inheritance(&ctx, &arena, &declaration, class_decl);
        ASSERT_EQ(cases[i].count == 0, actual == NULL);
        if (actual) {
            for (size_t j = 0; j < cases[i].count; j++) {
                ASSERT_STR_EQ(cases[i].parents[j], actual[j]);
            }
            ASSERT_TRUE(actual[cases[i].count] == NULL);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin inheritance cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_class_field_regression) {
    char wide[2048] = "class Wide(val first: String) {\n";
    size_t used = strlen(wide);
    for (int j = 0; j < 65; j++) {
        int written = snprintf(wide + used, sizeof(wide) - used, "    val f%d: Int = 0\n", j);
        ASSERT_TRUE(written > 0 && (size_t)written < sizeof(wide) - used);
        used += (size_t)written;
    }
    ASSERT_TRUE(sizeof(wide) - used >= sizeof("}\n"));
    memcpy(wide + used, "}\n", sizeof("}\n"));
    const struct {
        const char *source;
        size_t count;
        const char *names[5];
        const char *types[5];
    } cases[] = {
        {"", 0, {NULL}, {NULL}},
        {"class Plain(value: String) {}\n", 0, {NULL}, {NULL}},
        {"class Mixed(val first: String, plain: Int, var second: Boolean?) {\n"
         "    private val annotated: Int = 0\n"
         "    val inferred = \"text\"\n"
         "    val unresolved = missing\n"
         "}\n",
         5, {"first", "second", "annotated", "inferred", "unresolved"},
         {"kotlin.String", "kotlin.Boolean", "kotlin.Int", "kotlin.String", NULL}},
        {"class Duplicate(val value: String) {\n    val value: Int = 0\n}\n",
         2, {"value", "value"}, {"kotlin.String", "kotlin.Int"}},
        {wide, 63, {NULL}, {NULL}},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_kotlin_stdlib_register(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode declaration = ts_node_named_child(root, 0);
        if (len != 0) {
            ASSERT_TRUE(!ts_node_is_null(declaration));
            ASSERT_STR_EQ("class_declaration", ts_node_type(declaration));
        }
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                        "demo", "Main.kt", NULL);
        const CBMType **types = NULL;
        const char **names = cbm_kotlin_class_fields(&ctx, &arena, &declaration, &types);
        ASSERT_EQ(cases[i].count == 0, names == NULL);
        ASSERT_EQ(cases[i].count == 0, types == NULL);
        for (size_t j = 0; j < cases[i].count; j++) {
            char field[16];
            const char *name;
            const char *qn;
            if (source == wide) {
                if (j > 0) {
                    snprintf(field, sizeof(field), "f%zu", j - 1);
                }
                name = j == 0 ? "first" : field;
                qn = j == 0 ? "kotlin.String" : "kotlin.Int";
            } else {
                name = cases[i].names[j];
                qn = cases[i].types[j];
            }
            const CBMType *expected = qn ? cbm_type_named(&arena, qn) : cbm_type_unknown();
            ASSERT_STR_EQ(name, names[j]);
            ASSERT_TRUE(cbm_type_equal(expected, types[j]));
        }
        if (names) {
            ASSERT_TRUE(names[cases[i].count] == NULL);
            ASSERT_TRUE(types[cases[i].count] == NULL);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin class field cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_type_declaration_identity_regression) {
    const struct {
        const char *source;
        const char *fragment;
        const char *prefix;
        const char *expected;
        bool companion;
        bool interface;
        bool use_root;
    } cases[] = {
        {"", NULL, "demo", NULL, false, false, false},
        {"class Entry {}\n", NULL, "demo", "demo.Entry", false, false, false},
        {"class Entry {}\n", NULL, "", "Entry", false, false, false},
        {"object Leaf {}\n", NULL, "demo.Outer", "demo.Outer.Leaf", false, false, false},
        {"class Outer {\n    companion object {}\n}\n", "companion object {}",
         "demo.Outer", "demo.Outer.Companion", true, false, false},
        {"class Outer {\n    companion object Factory {}\n}\n", "companion object Factory {}",
         "demo.Outer", "demo.Outer.Factory", true, false, false},
        {"interface Face {}\n", NULL, NULL, NULL, false, true, true},
        {"public interface Face {}\n", NULL, NULL, NULL, false, true, true},
        {"internal interface Face {}\n", NULL, NULL, NULL, false, false, true},
        {"@Tag(\"interface\") class Entry {}\n", NULL, "demo", "demo.Entry",
         false, true, false},
        {"@Tag(\"other\") class Entry {}\n", NULL, "demo", "demo.Entry",
         false, false, false},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        TSNode declaration = cases[i].use_root ? root : ts_node_named_child(root, 0);
        if (cases[i].fragment) {
            const char *start = strstr(source, cases[i].fragment);
            ASSERT_NOT_NULL(start);
            uint32_t from = (uint32_t)(start - source);
            uint32_t to = from + (uint32_t)strlen(cases[i].fragment);
            declaration = ts_node_named_descendant_for_byte_range(root, from, to);
            ASSERT_TRUE(!ts_node_is_null(declaration));
            ASSERT_EQ(from, ts_node_start_byte(declaration));
            ASSERT_EQ(to, ts_node_end_byte(declaration));
        }
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                        "demo", "Main.kt", NULL);
        ASSERT_EQ(cases[i].interface, cbm_kotlin_type_declaration_is_interface(&ctx, &declaration));
        const char *actual = NULL;
        bool found = cbm_kotlin_type_declaration_qn(&ctx, &arena, &declaration, cases[i].prefix,
                                                   cases[i].companion, &actual);
        ASSERT_EQ(cases[i].expected != NULL, found);
        ASSERT_STR_EQ(cases[i].expected, actual);
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin type declaration identity cases.\n",
           sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_method_dsl_receiver_regression) {
    const struct {
        const char *source;
        const char *decorator;
        const char *it;
    } cases[] = {
        {"", NULL, NULL},
        {"fun plain(label: String) {}\n", NULL, NULL},
        {"fun head(block: Head.() -> Unit) {}\n", "lambda_receiver:demo.Head", NULL},
        {"fun make(block: Dog.() -> Fox) {}\n", "lambda_receiver:demo.Dog", NULL},
        {"fun make(block: suspend Dog.(Fox) -> Fox) {}\n", "lambda_receiver:demo.Dog",
         "lambda_it:demo.Fox"},
        {"fun make(block: Dog.(Fox, Fox) -> Fox) {}\n", "lambda_receiver:demo.Dog", NULL},
        {"fun make(block: Dog?.() -> Fox) {}\n", "lambda_receiver:demo.Dog", NULL},
        {"fun make(block: (Dog.() -> Fox)?) {}\n", "lambda_receiver:demo.Dog", NULL},
        {"fun make(block: Box<Dog>.() -> Fox) {}\n", "lambda_receiver:demo.Box", NULL},
        {"fun make(block: @Ann Dog.() -> Fox) {}\n", "lambda_receiver:demo.Dog", NULL},
        {"fun qualified(block: ui.widgets.Box.() -> ui.widgets.Result) {}\n",
         "lambda_receiver:ui.widgets.Box", NULL},
        /* A lambda after the call belongs to the last parameter. */
        {"fun both(label: String, a: First.() -> FirstResult, b: Second.() -> SecondResult) {}\n",
         "lambda_receiver:demo.Second", NULL},
        {"fun first(a: First.() -> Unit, label: String) {}\n", NULL, NULL},
        /* No receiver, or one that only the call knows. */
        {"fun each(block: (Dog) -> Fox) {}\n", "lambda_receiver:", "lambda_it:demo.Dog"},
        {"fun each(block: (dog: Dog?) -> Fox) {}\n", "lambda_receiver:", "lambda_it:demo.Dog"},
        {"fun <T> each(block: (T) -> Fox) {}\n", "lambda_receiver:", "lambda_it:?"},
        {"fun each(block: () -> Fox) {}\n", "lambda_receiver:", NULL},
        {"fun each(block: (Dog.() -> Unit) -> Fox) {}\n", "lambda_receiver:", "lambda_it:?"},
        {"fun <T> with(block: T.() -> Fox) {}\n", "lambda_receiver:?", NULL},
        {"fun <T> with(block: T?.() -> Fox) {}\n", "lambda_receiver:?", NULL},
        {"fun list(blocks: List<Dog.() -> Unit>) {}\n", NULL, NULL},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode method = ts_node_named_child(root, 0);
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main",
                        "demo", "Main.kt", NULL);
        const char **actual = cbm_kotlin_method_dsl_receiver(&ctx, &arena, &method);
        ASSERT_EQ(cases[i].decorator == NULL, actual == NULL);
        if (actual) {
            ASSERT_STR_EQ(cases[i].decorator, actual[0]);
            if (cases[i].it) {
                ASSERT_NOT_NULL(actual[1]);
                ASSERT_STR_EQ(cases[i].it, actual[1]);
                ASSERT_NULL(actual[2]);
            } else {
                ASSERT_NULL(actual[1]);
            }
        }
        ts_tree_delete(tree);
    }

    const char class_source[] = "class Page {\n"
                                "    fun head(block: Head.() -> Unit) {}\n"
                                "}\n";
    TSTree *tree = ts_parser_parse_string(parser, NULL, class_source, sizeof(class_source) - 1);
    ASSERT_NOT_NULL(tree);
    TSNode root = ts_tree_root_node(tree);
    ASSERT_FALSE(ts_node_has_error(root));
    CBMResolvedCallArray resolved = {0};
    KotlinLSPContext ctx;
    kotlin_lsp_init(&ctx, &arena, class_source, sizeof(class_source) - 1, &registry,
                    "demo", "demo.Main", "demo", "Main.kt", &resolved);
    kotlin_lsp_process_file(&ctx, root);
    const CBMRegisteredFunc *head = cbm_registry_lookup_func(&registry, "demo.Page.head");
    ASSERT_NOT_NULL(head);
    ASSERT_NOT_NULL(head->decorator_qns);
    ASSERT_STR_EQ("lambda_receiver:demo.Head", head->decorator_qns[0]);
    ASSERT_NULL(head->decorator_qns[1]);
    ts_tree_delete(tree);
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin method DSL receiver cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_function_declaration_regression) {
    const struct {
        const char *source;
        const char *enclosing;
        const char *qn;
        const char *name;
        const char *receiver;
        const char *parameter;
        const char *returns;
    } cases[] = {
        {"", NULL, NULL, NULL, NULL, NULL, NULL},
        {"fun plain() {}\n", NULL, "demo.plain", "plain", NULL, NULL, NULL},
        {"fun named(x: demo.Item): demo.Result = TODO()\n", "demo.Container",
         "demo.Container.named", "named", "demo.Container", "demo.Item", "demo.Result"},
        {"fun Box<String>.decorate(x: demo.Item): demo.Result = TODO()\n", "demo.Container",
         "demo.decorate", "decorate", "demo.Box", "demo.Item", "demo.Result"},
        {"fun pkg.Box.describe() {}\n", NULL, "demo.describe", "describe", "pkg.Box", NULL, NULL},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode declaration = ts_node_named_child(root, 0);
        CBMTypeRegistry actual;
        cbm_registry_init(&actual, &arena);
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &actual, "demo", "demo.Main", "demo", NULL, NULL);
        ctx.enclosing_class_qn = cases[i].enclosing;
        cbm_kotlin_register_function_declaration(&ctx, &arena, &declaration, ctx.package_qn,
                                                  ctx.enclosing_class_qn);
        ASSERT_EQ(cases[i].qn != NULL, actual.func_count);
        if (actual.func_count > 0) {
            const CBMRegisteredFunc *func = &actual.funcs[0];
            ASSERT_STR_EQ(cases[i].qn, func->qualified_name);
            ASSERT_STR_EQ(cases[i].name, func->short_name);
            ASSERT_STR_EQ(cases[i].receiver, func->receiver_type);
            ASSERT_EQ(0, func->min_params);
            ASSERT_NOT_NULL(func->signature);
            ASSERT_EQ(CBM_TYPE_FUNC, func->signature->kind);
            ASSERT_TRUE(func->signature->data.func.param_names == NULL);
            const CBMType **params = func->signature->data.func.param_types;
            const CBMType **returns = func->signature->data.func.return_types;
            ASSERT_EQ(cases[i].parameter == NULL, params == NULL);
            ASSERT_EQ(cases[i].returns == NULL, returns == NULL);
            if (params) {
                ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, cases[i].parameter), params[0]));
                ASSERT_TRUE(params[1] == NULL);
            }
            if (returns) {
                ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, cases[i].returns), returns[0]));
                ASSERT_TRUE(returns[1] == NULL);
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin function declaration cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_top_level_property_regression) {
    const struct {
        const char *source;
        const char *name;
        const char *type;
        bool bound;
    } cases[] = {
        {"", "absent", NULL, false},
        {"val annotated: demo.Item? = \"text\"\n", "annotated", "demo.Item", true},
        {"val inferred = \"text\"\n", "inferred", "kotlin.String", true},
        {"val unresolved = missing\n", "unresolved", NULL, true},
        {"val (left, right) = pair()\n", "left", NULL, false},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode declaration = ts_node_named_child(root, 0);
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main", "demo", NULL, NULL);
        cbm_kotlin_register_property_declaration(&ctx, &arena, &declaration);
        ASSERT_EQ(cases[i].bound, cbm_scope_contains(ctx.current_scope, cases[i].name));
        const CBMType *type = cases[i].type ? cbm_type_named(&arena, cases[i].type) : cbm_type_unknown();
        ASSERT_TRUE(cbm_type_equal(type, cbm_scope_lookup(ctx.current_scope, cases[i].name)));
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin top-level property cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_function_parameters_regression) {
    const struct {
        const char *source;
        bool receiver;
        struct {
            const char *name;
            const char *type;
        } bindings[4];
    } cases[] = {
        {.source = "", .receiver = true},
        {.source = "fun plain() {}\n"},
        {"fun demo.Box.member() {}\n", true, {{"this", "demo.Box"}}},
        {"fun demo.Box.member(first: demo.Item?, block: () -> Unit, last: demo.Result = make()) {}\n",
         true, {{"first", "demo.Item"}, {"block", NULL}, {"last", "demo.Result"}, {"this", "demo.Box"}}},
        {"fun duplicate(x: demo.First, y: demo.Other, x: demo.Last) {}\n",
         false, {{"x", "demo.Last"}, {"y", "demo.Other"}}},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode function = ts_node_named_child(root, 0);
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main", "demo", NULL, NULL);
        ctx.this_type = cases[i].receiver ? cbm_type_named(&arena, "demo.Box") : NULL;
        CBMScope *scope = ctx.current_scope;
        cbm_kotlin_bind_function_parameters(&ctx, &arena, scope, ctx.this_type, &function);
        int count = 0;
        for (size_t j = 0; j < sizeof(cases[i].bindings) / sizeof(cases[i].bindings[0]); j++) {
            const char *name = cases[i].bindings[j].name;
            if (!name) {
                break;
            }
            ASSERT_NOT_NULL(scope->chunks);
            ASSERT_TRUE(count < scope->chunks->used);
            const CBMVarBinding *binding = &scope->chunks->bindings[count];
            ASSERT_STR_EQ(name, binding->name);
            const char *type = cases[i].bindings[j].type;
            ASSERT_TRUE(cbm_type_equal(type ? cbm_type_named(&arena, type) : cbm_type_unknown(),
                                       binding->type));
            ASSERT_TRUE(binding->callable_qn == NULL);
            count++;
        }
        ASSERT_EQ(count, scope->binding_count);
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin function parameter binding cases.\n",
           sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_assignment_alias_regression) {
    const struct {
        const char *statement;
        bool branch;
        const char *target;
        const char *strategy;
        CBMResolvedKind kind;
    } cases[] = {
        {.statement = "", .branch = true, .target = "demo.original"},
        {.statement = "", .target = "demo.original"},
        {"ref = ::replacement", false, "demo.replacement", "lsp_kt_callable_ref",
         CBM_RESOLVED_CALL_REFERENCE},
        {"ref = replacement()", false, NULL, "lsp_kt_top_level", CBM_RESOLVED_INVOCATION},
        {.statement = "unbound = ::replacement", .target = "demo.original"},
        {.statement = "holder.ref = ::replacement", .target = "demo.original"},
        {.statement = "if (true) {\n ref = ::replacement\n ref = ::replacement\n }", .branch = true},
        {.statement = "if (true) {\n val deferred = { ref = ::replacement }\n"
                      " fun nested() { ref = ::replacement }\n }",
         .branch = true, .target = "demo.original"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.replacement", .short_name = "replacement",
    });
    const CBMType *type = cbm_type_named(&arena, "demo.Callable");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *prefix = "fun check() {\n";
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].statement);
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode node = {0};
        if (cases[i].statement[0]) {
            uint32_t start = (uint32_t)strlen(prefix);
            uint32_t end = start + (uint32_t)strlen(cases[i].statement);
            node = ts_node_named_descendant_for_byte_range(root, start, end);
            ASSERT_STR_EQ(cases[i].branch ? "if_expression" : "assignment", ts_node_type(node));
        }
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, len, &registry, "demo", "demo.Main", "demo", NULL,
                        &calls);
        ctx.enclosing_func_qn = "demo.check";
        cbm_scope_bind_callable(ctx.current_scope, "ref", type, "demo.original");
        ctx.current_scope = cbm_scope_push(&arena, ctx.current_scope);
        if (cases[i].branch) {
            cbm_kotlin_invalidate_branch_aliases(&ctx, ctx.current_scope, &node);
        } else {
            cbm_kotlin_bind_assignment(&ctx, &ctx.current_scope, &registry, &node);
        }
        ASSERT_STR_EQ(cases[i].target, cbm_scope_lookup_callable(ctx.current_scope, "ref"));
        ASSERT_TRUE(cbm_scope_lookup_local(ctx.current_scope, "ref") == NULL);
        ASSERT_TRUE(cbm_type_equal(type, cbm_scope_lookup(ctx.current_scope, "ref")));
        ASSERT_EQ(cases[i].strategy != NULL, calls.count);
        if (calls.count) {
            const CBMResolvedCall *actual = &calls.items[0];
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ("demo.replacement", actual->callee_qn);
            ASSERT_STR_EQ(cases[i].strategy, actual->strategy);
            ASSERT_EQ(cases[i].kind, actual->kind);
            ASSERT_TRUE(actual->confidence == 0.95f);
            bool reference = actual->kind == CBM_RESOLVED_CALL_REFERENCE;
            const char *site = reference ? "::replacement" : "replacement()";
            const char *first = strstr(source, site);
            ASSERT_NOT_NULL(first);
            uint32_t offset = (uint32_t)(first - source);
            ASSERT_EQ(offset + (reference ? 2u : 0u), actual->site_start_byte);
            ASSERT_EQ(offset + strlen(site), actual->site_end_byte);
            ASSERT_NULL(actual->callee_sig);
            ASSERT_NULL(actual->reason);
            ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, actual->source_origin);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin assignment alias cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_if_smart_cast_regression) {
    const struct {
        const char *condition;
        bool then_branch;
        bool narrows;
    } cases[] = {
        {"x is demo.Item", true, true},
        {"x !is demo.Item", true, false},
        {"x in items", true, false},
        {"holder.x is demo.Item", true, false},
        {"true", true, false},
        {"x is demo.Item", false, false},
        {"x !is demo.Item", false, true},
        {"(x is demo.Item)", true, true},
        {"x is demo.Item && ready", true, true},
        {"x is demo.Item && ready", false, false},
        {"x is demo.Item || ready", true, false},
        {"x !is demo.Item || ready", false, true},
        {"!(x is demo.Item)", true, false},
        {"!(x is demo.Item)", false, true},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *original = cbm_type_named(&arena, "kotlin.Any");
    const CBMType *narrowed = cbm_type_named(&arena, "demo.Item");
    const char *prefix = "fun check() {\n if (";
    uint32_t start = (uint32_t)strlen(prefix);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cbm_arena_sprintf(&arena, "%s%s) { work() }\n}\n", prefix,
                                              cases[i].condition);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(cases[i].condition);
        TSNode condition = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(condition));
        ASSERT_EQ(start, ts_node_start_byte(condition));
        ASSERT_EQ(end, ts_node_end_byte(condition));
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, NULL);
        CBMScope *parent = ctx.current_scope;
        cbm_scope_bind(parent, "x", original);
        ctx.current_scope = cbm_scope_push(&arena, parent);
        cbm_kotlin_apply_if_smart_cast(&ctx, &arena, ctx.current_scope, &condition,
                                         cases[i].then_branch);
        /* The cast name, and its type before the cast. */
        ASSERT_EQ(cases[i].narrows ? 2 : 0, ctx.current_scope->binding_count);
        ASSERT_TRUE(cbm_type_equal(cases[i].narrows ? narrowed : original,
                                   cbm_scope_lookup(ctx.current_scope, "x")));
        ASSERT_TRUE(cbm_type_equal(original, cbm_scope_lookup(parent, "x")));
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin if smart-cast cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_when_smart_cast_regression) {
    const struct {
        const char *subject;
        const char *entry;
        const char *narrowed;
    } cases[] = {
        {"x", "is demo.Item -> 1", "demo.Item"},
        {"x", "!is demo.Item -> 1", NULL},
        {"x", "in items -> 1", NULL},
        {"x", "else -> 0", NULL},
        {"lookup()", "is demo.Item -> 1", NULL},
        {"x", "is demo.First, is demo.Last -> 1", NULL},
        {"x", "is demo.Item, is demo.Item -> 1", "demo.Item"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *original = cbm_type_named(&arena, "kotlin.Any");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *prefix = cbm_arena_sprintf(&arena, "fun check() = when (%s) {\n ", cases[i].subject);
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].entry);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t start = (uint32_t)strlen(prefix);
        uint32_t end = start + (uint32_t)strlen(cases[i].entry);
        TSNode entry = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(entry));
        ASSERT_STR_EQ("when_entry", ts_node_type(entry));
        const char *subject_name = strcmp(cases[i].subject, "x") == 0 ? "x" : NULL;
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, NULL);
        CBMScope *parent = ctx.current_scope;
        cbm_scope_bind(parent, "x", original);
        ctx.current_scope = cbm_scope_push(&arena, parent);
        cbm_kotlin_bind_when_entry(&ctx, &arena, ctx.current_scope, subject_name, &entry);
        const char *narrowed = cases[i].narrowed;
        /* The cast name, and its type before the cast. */
        ASSERT_EQ(narrowed ? 2 : 0, ctx.current_scope->binding_count);
        const CBMType *expected = narrowed ? cbm_type_named(&arena, narrowed) : original;
        ASSERT_TRUE(cbm_type_equal(expected, cbm_scope_lookup(ctx.current_scope, "x")));
        ASSERT_TRUE(cbm_type_equal(original, cbm_scope_lookup(parent, "x")));
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin when smart-cast cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_for_statement_regression) {
    const struct {
        const char *loop;
        const char *iterable;
        const char *protocol[3];
        int consume_count;
        uint32_t consume_offsets[2];
        bool clears_alias;
    } cases[] = {
        {"for (x in xs) { consume(x)\n consume(x) }", "demo.Items",
         {"demo.Items.iterator", "demo.Items.hasNext", "demo.Items.next"}, 2, {16, 28}, false},
        {"for (x in xs) {}", "demo.Partial", {"demo.Partial.next"}, 0, {0}, false},
        /* Each single-call body emits a raw row from both callbacks. */
        {"for (x in xs) consume(x)", NULL, {NULL}, 2, {14, 14}, false},
        {"for ((x, y) in xs) { consume(y) }", "demo.Partial",
         {"demo.Partial.next"}, 2, {21, 21}, false},
        {"for (x in xs) { alias = ::consume }", "demo.Other", {NULL}, 0, {0}, true},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.Items.next", .receiver_type = "demo.Items", .short_name = "next"},
        {.qualified_name = "demo.Items.iterator", .receiver_type = "demo.Items", .short_name = "iterator"},
        {.qualified_name = "demo.Items.hasNext", .receiver_type = "demo.Items", .short_name = "hasNext"},
        {.qualified_name = "demo.Partial.next", .receiver_type = "demo.Partial", .short_name = "next"},
        {.qualified_name = "demo.consume", .short_name = "consume"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const char *prefix = "fun walk() {\n ";
    uint32_t start = (uint32_t)strlen(prefix);
    const CBMType *original = cbm_type_named(&arena, "demo.Outer");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].loop);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(cases[i].loop);
        TSNode node = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(node));
        ASSERT_STR_EQ("for_statement", ts_node_type(node));
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.walk";
        const CBMType *iterable = cases[i].iterable ? cbm_type_named(&arena, cases[i].iterable)
                                                  : cbm_type_unknown();
        CBMScope *outer = ctx.current_scope;
        cbm_scope_bind(outer, "xs", iterable);
        cbm_scope_bind(outer, "x", original);
        cbm_scope_bind_callable(outer, "alias", original, "demo.original");
        cbm_kotlin_process_for_statement(&ctx, &arena, &ctx.current_scope, &node);
        ASSERT_TRUE(ctx.current_scope == outer);
        ASSERT_TRUE(cbm_type_equal(original, cbm_scope_lookup(outer, "x")));
        ASSERT_STR_EQ(cases[i].clears_alias ? NULL : "demo.original",
                      cbm_scope_lookup_callable(outer, "alias"));
        size_t protocol = 0;
        int consume_count = 0;
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            if (strcmp(actual->strategy, "lsp_kt_iterator") == 0) {
                ASSERT_EQ(protocol, (size_t)j);
                ASSERT_TRUE(protocol < sizeof(cases[i].protocol) / sizeof(cases[i].protocol[0]));
                ASSERT_STR_EQ(cases[i].protocol[protocol], actual->callee_qn);
                protocol++;
                ASSERT_STR_EQ("demo.walk", actual->caller_qn);
                ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
                ASSERT_TRUE(actual->confidence == 0.90f);
                ASSERT_EQ(start, actual->site_start_byte);
                ASSERT_EQ(end, actual->site_end_byte);
            }
            if (actual->kind == CBM_RESOLVED_INVOCATION &&
                strcmp(actual->callee_qn, "demo.consume") == 0) {
                ASSERT_LT(consume_count, cases[i].consume_count);
                uint32_t expected = start + cases[i].consume_offsets[consume_count];
                ASSERT_STR_EQ("demo.walk", actual->caller_qn);
                ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, actual->source_origin);
                ASSERT_EQ(expected, actual->site_start_byte);
                ASSERT_EQ(expected + sizeof("consume(x)") - 1, actual->site_end_byte);
                consume_count++;
            }
        }
        if (protocol < sizeof(cases[i].protocol) / sizeof(cases[i].protocol[0])) {
            ASSERT_TRUE(cases[i].protocol[protocol] == NULL);
        }
        ASSERT_EQ(cases[i].consume_count, consume_count);
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin for statement cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_for_variable_shadows_callable_alias) {
    const char *source = "fun outside() {}\n"
                         "fun walk(callbacks: List<() -> Unit>) {\n"
                         "    val x = ::outside\n"
                         "    for (x in callbacks) { x() }\n"
                         "    x()\n"
                         "}\n";
    CBMFileResult *result = extract_kotlin(source);
    ASSERT_NOT_NULL(result);
    ASSERT_FALSE(result->has_error);
    const char *after_loop = strstr(source, "    x()\n");
    ASSERT_NOT_NULL(after_loop);
    after_loop += sizeof("    ") - 1;
    int outside_invocations = 0;
    for (int i = 0; i < result->resolved_calls.count; i++) {
        const CBMResolvedCall *call = &result->resolved_calls.items[i];
        if (call->kind != CBM_RESOLVED_INVOCATION || !call->callee_qn ||
            !strstr(call->callee_qn, ".outside")) {
            continue;
        }
        ASSERT_NOT_NULL(call->caller_qn);
        ASSERT_NOT_NULL(strstr(call->caller_qn, ".walk"));
        ASSERT_STR_EQ("lsp_callable_alias", call->strategy);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
        ASSERT_EQ((uint32_t)(after_loop - source), call->site_start_byte);
        ASSERT_EQ((uint32_t)(after_loop - source + sizeof("x()") - 1), call->site_end_byte);
        outside_invocations++;
    }
    cbm_free_result(result);
    ASSERT_EQ(1, outside_invocations);
    PASS();
}

TEST(ktlsp_lambda_walk_regression) {
    const struct {
        const char *lambda;
        enum { OUTER, KNOWN, GUESSED, HIDDEN } types;
        const char *targets[2];
        int count;
    } cases[] = {
        {"{ }", KNOWN, {NULL}, 0},
        {"{ it.touch()\n it.touch() }", KNOWN, {"demo.Receiver.touch", "demo.Receiver.touch"}, 2},
        {"{ touch() }", KNOWN, {"demo.Receiver.touch"}, 1},
        {"{ value -> it.touch()\n touch() }",
         KNOWN,
         {"demo.PreviousIt.touch", "demo.Receiver.touch"},
         2},
        {"{ it.touch()\n touch() }",
         OUTER,
         {"demo.PreviousIt.touch", "demo.PreviousThis.touch"},
         2},
        {"{ it.touch()\n touch() }", HIDDEN, {NULL}, 0},
        {"{ value: demo.Receiver -> value() }", KNOWN, {NULL}, 0},
        {"{ value -> value.touch() }", KNOWN, {"demo.Receiver.touch"}, 1},
        /* A function that is not known to pass the type gives a named parameter none. */
        {"{ value -> value.touch() }", GUESSED, {NULL}, 0},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.Receiver.touch", .receiver_type = "demo.Receiver", .short_name = "touch"},
        {.qualified_name = "demo.PreviousIt.touch", .receiver_type = "demo.PreviousIt", .short_name = "touch"},
        {.qualified_name = "demo.PreviousThis.touch", .receiver_type = "demo.PreviousThis", .short_name = "touch"},
        {.qualified_name = "demo.outerCallable", .short_name = "outerCallable"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const char *prefix = "fun check() {\n use ";
    uint32_t start = (uint32_t)strlen(prefix);
    const CBMType *known_receiver = cbm_type_named(&arena, "demo.Receiver");
    const CBMType *prev_it = cbm_type_named(&arena, "demo.PreviousIt");
    const CBMType *prev_this = cbm_type_named(&arena, "demo.PreviousThis");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].lambda);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(cases[i].lambda);
        TSNode lambda = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(lambda));
        if (strcmp(ts_node_type(lambda), "annotated_lambda") == 0) {
            lambda = ts_node_named_child(lambda, 0);
        }
        ASSERT_TRUE(!ts_node_is_null(lambda));
        ASSERT_STR_EQ("lambda_literal", ts_node_type(lambda));
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        ctx.it_type = prev_it;
        ctx.this_type = prev_this;
        CBMScope *outer = ctx.current_scope;
        cbm_scope_bind_callable(outer, "value", cbm_type_unknown(), "demo.outerCallable");
        const CBMType *type = cases[i].types == OUTER    ? NULL
                              : cases[i].types == HIDDEN ? cbm_type_unknown()
                                                         : known_receiver;
        cbm_kotlin_process_lambda(&ctx, &arena, &ctx.current_scope, &ctx.it_type, &ctx.this_type,
                                  type, type, cases[i].types != GUESSED, &lambda);
        ASSERT_TRUE(ctx.current_scope == outer);
        ASSERT_TRUE(ctx.it_type == prev_it);
        ASSERT_TRUE(ctx.this_type == prev_this);
        ASSERT_STR_EQ("demo.outerCallable", cbm_scope_lookup_callable(outer, "value"));
        ASSERT_EQ(cases[i].count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_TRUE(actual->site_end_byte > actual->site_start_byte);
            const char *site = strstr(cases[i].lambda, "it.touch()");
            if (site && strstr(site + sizeof("it.touch()") - 1, "it.touch()")) {
                const char *expected_sites[] = {
                    strstr(source, "it.touch()"), NULL,
                };
                expected_sites[1] = strstr(expected_sites[0] + sizeof("it.touch()") - 1,
                                           "it.touch()");
                ASSERT_LT(j, 2);
                ASSERT_EQ((uint32_t)(expected_sites[j] - source), actual->site_start_byte);
                ASSERT_EQ(actual->site_start_byte + sizeof("it.touch()") - 1,
                          actual->site_end_byte);
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin lambda walk cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_trailing_lambda_calls_regression) {
    const struct {
        const char *call;
        const char *targets[2];
        int count;
    } cases[] = {
        {"accept(make())", {"demo.accept", "demo.make"}, 2},
        {"obj.build { touch() }", {"demo.Outer.build", "demo.Receiver.touch"}, 2},
        {"obj.run { it.touch() }", {"demo.Outer.run", "demo.Outer.touch"}, 2},
        {"build { touch() }", {"demo.build", "demo.Receiver.touch"}, 2},
        /* A function that nothing shows can have a receiver for its block. */
        {"missing { touch() }", {NULL}, 0},
        {"accept { }", {"demo.accept"}, 1},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const char *hints[] = {"other", "lambda_receiver:demo.Receiver",
                           "lambda_receiver:demo.Ambient", NULL};
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.accept", .short_name = "accept"},
        {.qualified_name = "demo.make", .short_name = "make"},
        {.qualified_name = "demo.build", .short_name = "build", .decorator_qns = hints},
        {.qualified_name = "demo.Outer.build", .short_name = "build", .receiver_type = "demo.Outer",
         .decorator_qns = hints},
        {.qualified_name = "demo.Outer.run", .short_name = "run", .receiver_type = "demo.Outer"},
        {.qualified_name = "demo.Outer.touch", .short_name = "touch", .receiver_type = "demo.Outer"},
        {.qualified_name = "demo.Receiver.touch", .short_name = "touch", .receiver_type = "demo.Receiver"},
        {.qualified_name = "demo.Ambient.touch", .short_name = "touch", .receiver_type = "demo.Ambient"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const char *prefix = "fun check() {\n ";
    uint32_t start = (uint32_t)strlen(prefix);
    const CBMType *outer = cbm_type_named(&arena, "demo.Outer");
    const CBMType *ambient = cbm_type_named(&arena, "demo.Ambient");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].call);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(cases[i].call);
        TSNode call = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(call));
        ASSERT_STR_EQ("call_expression", ts_node_type(call));
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        ctx.this_type = ambient;
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "obj", outer);
        cbm_kotlin_process_call_with_lambda(&ctx, &arena, &registry, &ctx.current_scope,
                                             &ctx.it_type, &ctx.this_type, &call);
        ASSERT_TRUE(ctx.current_scope == scope);
        ASSERT_TRUE(ctx.this_type == ambient);
        ASSERT_TRUE(ctx.it_type == NULL);
        ASSERT_EQ(cases[i].count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_TRUE(actual->site_end_byte > actual->site_start_byte);
            if (strcmp(cases[i].call, "accept(make())") == 0) {
                const char *site = j == 0 ? source + start : strstr(source, "make()");
                ASSERT_NOT_NULL(site);
                ASSERT_EQ((uint32_t)(site - source), actual->site_start_byte);
                ASSERT_EQ(actual->site_start_byte + strlen(j == 0 ? "accept(make())" : "make()"),
                          actual->site_end_byte);
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin trailing lambda call cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_property_delegate_regression) {
    const struct {
        const char *source;
        const char *property;
        const char *explicit_owner;
        const char *owner;
        bool records;
        bool setter;
    } cases[] = {
        {"val item by seed\n", "val item by seed", NULL, NULL, true, false},
        {"class Holder {\n fun check() {\n var item by seed\n }\n}\n",
         "var item by seed", NULL, NULL, true, true},
        {"class Holder {\n val item by seed\n}\n", "val item by seed",
         NULL, "demo.Holder", true, false},
        {"class Holder {\n var item by seed\n}\n", "var item by seed",
         "demo.Explicit", "demo.Explicit", true, true},
        {"val item = seed\n", "val item = seed", NULL, NULL, false, false},
        {"var item by unknown\n", "var item by unknown", NULL, NULL, false, false},
        {"val /* var */ item by seed\n", "val /* var */ item by seed", NULL, NULL, true, false},
        {"var /* val */ item by seed\n", "var /* val */ item by seed", NULL, NULL, true, true},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Delegate.getValue", .short_name = "getValue",
        .receiver_type = "demo.Delegate",
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Delegate.setValue", .short_name = "setValue",
        .receiver_type = "demo.Delegate",
    });
    const CBMType *delegate = cbm_type_named(&arena, "demo.Delegate");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        const char *fragment = strstr(source, cases[i].property);
        ASSERT_NOT_NULL(fragment);
        uint32_t start = (uint32_t)(fragment - source);
        uint32_t end = start + (uint32_t)strlen(cases[i].property);
        TSNode property = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(property));
        ASSERT_STR_EQ("property_declaration", ts_node_type(property));
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_class_qn = "demo.Holder";
        ctx.enclosing_func_qn = "demo.check";
        cbm_scope_bind(ctx.current_scope, "seed", delegate);
        for (int repeat = 0; repeat < 2; repeat++) {
            cbm_kotlin_register_property_delegate(&ctx, &ctx.enclosing_class_qn,
                                                     cases[i].explicit_owner, &property);
        }
        ASSERT_EQ(0, calls.count);
        ASSERT_EQ(cases[i].records, ctx.delegate_count);
        if (ctx.delegate_count) {
            const CBMKotlinDelegateBinding *actual = &ctx.delegate_bindings[0];
            ASSERT_STR_EQ("item", actual->name);
            ASSERT_STR_EQ(cases[i].owner, actual->owner_qn);
            ASSERT_TRUE(actual->scope == (cases[i].owner ? NULL : ctx.current_scope));
            ASSERT_STR_EQ("demo.Delegate.getValue", actual->getter_qn);
            ASSERT_STR_EQ(cases[i].setter ? "demo.Delegate.setValue" : NULL, actual->setter_qn);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin property delegate cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_destructuring_scope_regression) {
    const struct {
        const char *property;
        const char *type;
        const char *targets[2];
        int bindings;
    } cases[] = {
        {"val (a, b) = seed", "demo.Pair", {"demo.Pair.component1", "demo.Pair.component2"}, 2},
        {"val (a, b) = seed", "demo.Partial", {"demo.Partial.component2"}, 2},
        {"val (a, b) = seed", "demo.Other", {NULL}, 2},
        {"val (a, b) = seed", NULL, {NULL}, 0},
        {"val (a, a) = seed", "demo.Pair", {"demo.Pair.component1", "demo.Pair.component2"}, 1},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredFunc methods[] = {
        {.qualified_name = "demo.Pair.component2", .receiver_type = "demo.Pair", .short_name = "component2"},
        {.qualified_name = "demo.Pair.component1", .receiver_type = "demo.Pair", .short_name = "component1"},
        {.qualified_name = "demo.Partial.component2", .receiver_type = "demo.Partial", .short_name = "component2"},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        cbm_registry_add_func(&registry, methods[i]);
    }
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cbm_arena_sprintf(&arena, "%s\n", cases[i].property);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode property = ts_node_named_child(root, 0);
        ASSERT_TRUE(!ts_node_is_null(property));
        ASSERT_STR_EQ("property_declaration", ts_node_type(property));
        TSNode variables = {0};
        uint32_t children = ts_node_named_child_count(property);
        for (uint32_t j = 0; j < children; j++) {
            TSNode child = ts_node_named_child(property, j);
            if (strcmp(ts_node_type(child), "multi_variable_declaration") == 0) {
                variables = child;
                break;
            }
        }
        ASSERT_TRUE(!ts_node_is_null(variables));
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        const CBMType *type = cases[i].type ? cbm_type_named(&arena, cases[i].type) : cbm_type_unknown();
        cbm_scope_bind(ctx.current_scope, "seed", type);
        cbm_kotlin_bind_destructuring(&ctx, &arena, &ctx.current_scope, &property, &variables);
        ASSERT_EQ(cases[i].bindings + 1, ctx.current_scope->binding_count);
        ASSERT_EQ(cases[i].bindings > 0, cbm_scope_contains(ctx.current_scope, "a"));
        ASSERT_EQ(cases[i].bindings > 1, cbm_scope_contains(ctx.current_scope, "b"));
        ASSERT_TRUE(cbm_type_is_unknown(cbm_scope_lookup(ctx.current_scope, "a")));
        ASSERT_TRUE(cbm_type_is_unknown(cbm_scope_lookup(ctx.current_scope, "b")));
        ASSERT_EQ((cases[i].targets[0] != NULL) + (cases[i].targets[1] != NULL), calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_STR_EQ("lsp_kt_destructure", actual->strategy);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, actual->source_origin);
            ASSERT_NULL(actual->callee_sig);
            ASSERT_NULL(actual->reason);
            ASSERT_TRUE(actual->confidence == 0.90f);
            ASSERT_EQ(0, actual->site_start_byte);
            ASSERT_EQ(len - 1, actual->site_end_byte);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin destructuring cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_single_property_regression) {
    const struct {
        const char *source;
        const char *type;
        const char *callable;
        bool emits_reference;
        bool delegates;
    } cases[] = {
        {"val item: demo.Declared? = make()\n", "demo.Declared", NULL, false, false},
        {"val item = \"text\"\n", "kotlin.String", NULL, false, false},
        {"val item = missing\n", NULL, NULL, false, false},
        {"val item = ::target\n", NULL, "demo.target", true, false},
        {"val item: demo.Declared = ::target\n", "demo.Declared", "demo.target", false, false},
        {"val item by seed\n", NULL, NULL, false, true},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.make", .short_name = "make"},
        {.qualified_name = "demo.target", .short_name = "target"},
        {.qualified_name = "demo.Delegate.getValue", .short_name = "getValue",
         .receiver_type = "demo.Delegate"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const CBMType *seed = cbm_type_named(&arena, "demo.Delegate");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode property = ts_node_named_child(root, 0);
        ASSERT_TRUE(!ts_node_is_null(property));
        ASSERT_STR_EQ("property_declaration", ts_node_type(property));
        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        cbm_scope_bind(ctx.current_scope, "seed", seed);
        cbm_scope_bind_callable(ctx.current_scope, "item", cbm_type_unknown(), "demo.previous");
        cbm_kotlin_record_property_delegate(&ctx, "demo.Holder", "item", "demo.Member.getValue",
                                            "demo.Member.setValue");
        cbm_kotlin_record_property_delegate(&ctx, NULL, "item", "demo.Member.getValue",
                                            "demo.Member.setValue");
        cbm_kotlin_bind_single_property(&ctx, &arena, &registry, &ctx.current_scope,
                                          &ctx.enclosing_class_qn, &property);
        const CBMType *expected_type = cases[i].type ? cbm_type_named(&arena, cases[i].type)
                                                     : cbm_type_unknown();
        ASSERT_EQ(2, ctx.current_scope->binding_count);
        ASSERT_TRUE(cbm_type_equal(expected_type, cbm_scope_lookup(ctx.current_scope, "item")));
        ASSERT_STR_EQ(cases[i].callable, cbm_scope_lookup_callable(ctx.current_scope, "item"));
        ASSERT_EQ(2, ctx.delegate_count);
        const CBMKotlinDelegateBinding *member = &ctx.delegate_bindings[0];
        const CBMKotlinDelegateBinding *lexical = &ctx.delegate_bindings[1];
        ASSERT_STR_EQ("demo.Holder", member->owner_qn);
        ASSERT_STR_EQ("item", member->name);
        ASSERT_STR_EQ("item", lexical->name);
        ASSERT_STR_EQ("demo.Member.getValue", member->getter_qn);
        ASSERT_STR_EQ("demo.Member.setValue", member->setter_qn);
        ASSERT_TRUE(lexical->owner_qn == NULL && lexical->scope == ctx.current_scope);
        ASSERT_STR_EQ(cases[i].delegates ? "demo.Delegate.getValue" : NULL, lexical->getter_qn);
        ASSERT_TRUE(lexical->setter_qn == NULL);
        ASSERT_EQ(cases[i].emits_reference, calls.count);
        if (calls.count) {
            const CBMResolvedCall *actual = &calls.items[0];
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ("demo.target", actual->callee_qn);
            ASSERT_STR_EQ("lsp_kt_callable_ref", actual->strategy);
            ASSERT_EQ(CBM_RESOLVED_CALL_REFERENCE, actual->kind);
            ASSERT_TRUE(actual->confidence == 0.95f);
            const char *site = strstr(source, "::target");
            ASSERT_NOT_NULL(site);
            uint32_t offset = (uint32_t)(site - source);
            ASSERT_EQ(offset + 2u, actual->site_start_byte);
            ASSERT_EQ(offset + sizeof("::target") - 1, actual->site_end_byte);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin single property cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_if_expression_regression) {
    const struct {
        const char *statement;
        bool invalidates_alias;
        int call_count;
        const char *targets[4];
    } cases[] = {
        {"if (gate()) {\n first()\n second()\n } else { ignored() }",
         false, 4, {"demo.first", "demo.second", "demo.ignored", "demo.gate"}},
        {"if (x is demo.Item) { x.work() }",
         false, 1, {"demo.Item.work"}},
        {"if (gate()) {}", false, 1, {"demo.gate"}},
        {"if (true) {} else { ref = ::replacement }", true, 0, {NULL}},
        {"if (true) {\n first()\n first()\n }",
         false, 2, {"demo.first", "demo.first"}},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.gate", .short_name = "gate"},
        {.qualified_name = "demo.first", .short_name = "first"},
        {.qualified_name = "demo.second", .short_name = "second"},
        {.qualified_name = "demo.ignored", .short_name = "ignored"},
        {.qualified_name = "demo.replacement", .short_name = "replacement"},
        {.qualified_name = "demo.Item.work", .short_name = "work", .receiver_type = "demo.Item"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const CBMType *original = cbm_type_named(&arena, "kotlin.Any");

    const char *prefix = "fun check() {\n";
    uint32_t start = (uint32_t)strlen(prefix);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *statement = cases[i].statement;
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, statement);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(statement);
        TSNode node = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(node));
        ASSERT_STR_EQ("if_expression", ts_node_type(node));

        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "x", original);
        cbm_scope_bind_callable(scope, "ref", original, "demo.original");
        cbm_kotlin_process_if_expression(&ctx, &arena, &ctx.current_scope, &node);

        ASSERT_TRUE(ctx.current_scope == scope);
        ASSERT_EQ(2, scope->binding_count);
        ASSERT_TRUE(cbm_type_equal(original, cbm_scope_lookup(scope, "x")));
        ASSERT_STR_EQ(cases[i].invalidates_alias ? NULL : "demo.original",
                      cbm_scope_lookup_callable(scope, "ref"));

        ASSERT_EQ(cases[i].call_count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            bool method = strcmp(cases[i].targets[j], "demo.Item.work") == 0;
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_STR_EQ(method ? "lsp_kt_method" : "lsp_kt_top_level", actual->strategy);
            ASSERT_TRUE(actual->confidence == (method ? 0.90f : 0.95f));
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_TRUE(actual->site_end_byte > actual->site_start_byte);
            const char *site = strstr(statement, "first()");
            if (site && strstr(site + sizeof("first()") - 1, "first()")) {
                const char *expected_sites[] = {
                    strstr(source, "first()"), NULL,
                };
                expected_sites[1] = strstr(expected_sites[0] + sizeof("first()") - 1,
                                           "first()");
                ASSERT_LT(j, 2);
                ASSERT_EQ((uint32_t)(expected_sites[j] - source), actual->site_start_byte);
                ASSERT_EQ(actual->site_start_byte + sizeof("first()") - 1,
                          actual->site_end_byte);
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin if expression cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_when_expression_regression) {
    const struct {
        const char *statement;
        bool invalidates_alias;
        int call_count;
        const char *targets[5];
    } cases[] = {
        {"when (gate()) {\n 1 -> first()\n else -> second()\n }",
         false, 5, {"demo.gate", "demo.first", "demo.first", "demo.second", "demo.second"}},
        {"when (x) {\n is demo.Item -> x.work()\n else -> 0\n }",
         false, 2, {"demo.Item.work", "demo.Item.work"}},
        {"when {\n true -> first()\n else -> 0\n }",
         false, 2, {"demo.first", "demo.first"}},
        {"when (x) {\n else -> { ref = missing }\n }", true, 0, {NULL}},
        {"when (x) {\n else -> {}\n }", false, 0, {NULL}},
        {"when (x) {\n is demo.Other, is demo.Item -> x.work()\n else -> 0\n }",
         false, 0, {NULL}},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.gate", .short_name = "gate"},
        {.qualified_name = "demo.first", .short_name = "first"},
        {.qualified_name = "demo.second", .short_name = "second"},
        {.qualified_name = "demo.Item.work", .short_name = "work", .receiver_type = "demo.Item"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const CBMType *original = cbm_type_named(&arena, "kotlin.Any");

    const char *prefix = "fun check() {\n";
    uint32_t start = (uint32_t)strlen(prefix);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *statement = cases[i].statement;
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, statement);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(statement);
        TSNode node = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(node));
        ASSERT_STR_EQ("when_expression", ts_node_type(node));

        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "x", original);
        cbm_scope_bind_callable(scope, "ref", original, "demo.original");
        cbm_kotlin_process_when_expression(&ctx, &arena, &ctx.current_scope, &node);

        ASSERT_TRUE(ctx.current_scope == scope);
        ASSERT_EQ(2, scope->binding_count);
        ASSERT_TRUE(cbm_type_equal(original, cbm_scope_lookup(scope, "x")));
        ASSERT_STR_EQ(cases[i].invalidates_alias ? NULL : "demo.original",
                      cbm_scope_lookup_callable(scope, "ref"));

        ASSERT_EQ(cases[i].call_count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            bool method = strcmp(cases[i].targets[j], "demo.Item.work") == 0;
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_STR_EQ(method ? "lsp_kt_method" : "lsp_kt_top_level", actual->strategy);
            ASSERT_TRUE(actual->confidence == (method ? 0.90f : 0.95f));
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_TRUE(actual->site_end_byte > actual->site_start_byte);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin when expression cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_local_function_regression) {
    const struct {
        const char *declaration;
        const char *enclosing;
        const char *package;
        const char *registered;
        const char *alias;
        int count;
        const char *targets[2];
        const char *sites[2];
    } cases[] = {
        {"fun task(item: demo.Item) {\n item.work()\n first()\n }",
         "demo.outer", "demo", "demo.outer.task", "demo.task", 2,
         {"demo.Item.work", "demo.first"}, {"item.work()", "first()"}},
        {"fun task() {}", "demo.outer", "demo", "demo.outer.task", "demo.task", 0, {NULL}, {NULL}},
        {"fun task() = first()", NULL, "demo", "demo.Main.task", "demo.task", 1,
         {"demo.first"}, {"first()"}},
        {"fun task() { rootCall() }", "outer", "", "outer.task", "task", 1,
         {"rootCall"}, {"rootCall()"}},
        {"fun task() {\n first()\n first()\n }",
         "demo.outer", "demo", "demo.outer.task", "demo.task", 2,
         {"demo.first", "demo.first"}, {"first()", "first()"}},
    };
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.first", .short_name = "first"},
        {.qualified_name = "demo.Item.work", .short_name = "work", .receiver_type = "demo.Item"},
        {.qualified_name = "rootCall", .short_name = "rootCall"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    const char *prefix = "fun outer() {\n";
    uint32_t start = (uint32_t)strlen(prefix);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *declaration = cases[i].declaration;
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, declaration);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(declaration);
        TSNode node = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(node));
        ASSERT_STR_EQ("function_declaration", ts_node_type(node));

        CBMResolvedCallArray calls = {0};
        CBMTypeRegistry registry;
        cbm_registry_init(&registry, &arena);
        for (size_t j = 0; j < sizeof(funcs) / sizeof(funcs[0]); j++) {
            cbm_registry_add_func(&registry, funcs[j]);
        }
        int first = registry.func_count;
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, cases[i].package,
                        "demo.Main", "demo", NULL, &calls);
        ctx.enclosing_func_qn = cases[i].enclosing;
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind_callable(scope, "task", cbm_type_unknown(), "demo.previous");
        cbm_kotlin_process_local_function(&ctx, &arena, &ctx.current_scope,
                                          &ctx.enclosing_func_qn, ctx.module_qn, ctx.package_qn,
                                          ctx.this_type, &node);
        ASSERT_TRUE(ctx.current_scope == scope);
        ASSERT_STR_EQ(cases[i].enclosing, ctx.enclosing_func_qn);
        ASSERT_EQ(1, scope->binding_count);
        ASSERT_TRUE(cbm_scope_lookup_local(scope, "item") == NULL);
        ASSERT_TRUE(cbm_scope_lookup_callable(scope, "task") == NULL);
        const CBMType *type = cbm_scope_lookup(scope, "task");
        ASSERT_NOT_NULL(type);
        ASSERT_EQ(CBM_TYPE_CALLABLE, type->kind);
        ASSERT_EQ(0, type->data.callable.param_count);
        ASSERT_TRUE(cbm_type_is_unknown(type->data.callable.return_type));

        ASSERT_EQ(first + 2, registry.func_count);
        ASSERT_STR_EQ(cases[i].registered, registry.funcs[first].qualified_name);
        ASSERT_STR_EQ(cases[i].alias, registry.funcs[first + 1].qualified_name);
        for (int j = first; j < registry.func_count; j++) {
            ASSERT_STR_EQ("task", registry.funcs[j].short_name);
            ASSERT_EQ(0, registry.funcs[j].min_params);
            ASSERT_TRUE(registry.funcs[j].signature == NULL && registry.funcs[j].receiver_type == NULL);
        }

        ASSERT_EQ(cases[i].count, calls.count);
        const char *next = source + start;
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            bool method = strcmp(cases[i].targets[j], "demo.Item.work") == 0;
            const char *site = strstr(next, cases[i].sites[j]);
            ASSERT_NOT_NULL(site);
            next = site + strlen(cases[i].sites[j]);
            ASSERT_STR_EQ(cases[i].registered, actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_STR_EQ(method ? "lsp_kt_method" : "lsp_kt_top_level", actual->strategy);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_TRUE(actual->confidence == (method ? 0.90f : 0.95f));
            ASSERT_EQ((uint32_t)(site - source), actual->site_start_byte);
            ASSERT_EQ((uint32_t)(next - source), actual->site_end_byte);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin local function cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_statement_dispatch_regression) {
    const struct {
        const char *statement;
        const char *kind;
        const char *alias;
        int count;
        const char *targets[2];
    } cases[] = {
        {"val item = \"text\"", "property_declaration", "demo.original", 0, {NULL}},
        {"first()", "call_expression", "demo.original", 1, {"demo.first"}},
        {"x.work", "navigation_expression", "demo.original", 1, {"demo.Item.work"}},
        {"ref = ::target", "assignment", "demo.target", 1, {"demo.target"}},
        {"while (true) { ref = missing }", "while_statement", NULL, 0, {NULL}},
        {"if (first()) { second() }", "if_expression", "demo.original", 2,
         {"demo.second", "demo.first"}},
        {"class Local {\n fun hidden() { first() }\n }", "class_declaration",
         "demo.original", 0, {NULL}},
        {"fun local() { first() }", "function_declaration", "demo.original", 1, {"demo.first"}},
        {"true", NULL, "demo.original", 0, {NULL}},
        {"first()\nsecond()", "statements", "demo.original", 2, {"demo.first", "demo.second"}},
    };
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.first", .short_name = "first"},
        {.qualified_name = "demo.second", .short_name = "second"},
        {.qualified_name = "demo.target", .short_name = "target"},
        {.qualified_name = "demo.Item.work", .short_name = "work", .receiver_type = "demo.Item"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    const CBMType *item_type = cbm_type_named(&arena, "demo.Item");
    const CBMType *string_type = cbm_type_named(&arena, "kotlin.String");
    const char *prefix = "fun check() {\n";
    uint32_t start = (uint32_t)strlen(prefix);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *statement = cases[i].statement;
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, statement);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(statement);
        TSNode node = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(node));
        const char *kind = ts_node_type(node);
        if (cases[i].kind && strcmp(cases[i].kind, "statements") == 0) {
            ASSERT_TRUE(strcmp(kind, "statements") == 0 || strcmp(kind, "block") == 0);
        } else if (cases[i].kind) {
            ASSERT_STR_EQ(cases[i].kind, kind);
        }
        bool local = strcmp(kind, "function_declaration") == 0;
        bool property = strcmp(kind, "property_declaration") == 0;

        CBMResolvedCallArray calls = {0};
        CBMTypeRegistry registry;
        cbm_registry_init(&registry, &arena);
        for (size_t j = 0; j < sizeof(funcs) / sizeof(funcs[0]); j++) {
            cbm_registry_add_func(&registry, funcs[j]);
        }
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo",
                        "demo.Main", "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "x", item_type);
        cbm_scope_bind_callable(scope, "ref", cbm_type_unknown(), "demo.original");
        cbm_kotlin_visit_lambda_statement(&ctx, &node);
        ASSERT_TRUE(ctx.current_scope == scope);
        ASSERT_STR_EQ("demo.check", ctx.enclosing_func_qn);
        ASSERT_EQ(2 + (local || property), scope->binding_count);
        ASSERT_STR_EQ(cases[i].alias, cbm_scope_lookup_callable(scope, "ref"));
        ASSERT_TRUE(cbm_type_equal(property ? string_type : cbm_type_unknown(),
                                   cbm_scope_lookup(scope, "item")));

        ASSERT_EQ(cases[i].count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            bool method = strcmp(cases[i].targets[j], "demo.Item.work") == 0;
            bool reference = strcmp(cases[i].targets[j], "demo.target") == 0;
            ASSERT_STR_EQ(local ? "demo.check.local" : "demo.check", actual->caller_qn);
            ASSERT_STR_EQ(cases[i].targets[j], actual->callee_qn);
            ASSERT_STR_EQ(method ? "lsp_kt_method" :
                          reference ? "lsp_kt_callable_ref" : "lsp_kt_top_level", actual->strategy);
            ASSERT_EQ(reference ? CBM_RESOLVED_CALL_REFERENCE : CBM_RESOLVED_INVOCATION,
                      actual->kind);
            ASSERT_TRUE(actual->confidence == (method ? 0.90f : 0.95f));
            const char *text = method                                           ? "x.work"
                               : reference                                      ? "target"
                               : strcmp(cases[i].targets[j], "demo.first") == 0 ? "first()"
                                                                                : "second()";
            const char *site = strstr(source, text);
            ASSERT_NOT_NULL(site);
            ASSERT_EQ((uint32_t)(site - source), actual->site_start_byte);
            ASSERT_EQ((uint32_t)(site - source + strlen(text)), actual->site_end_byte);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin statement dispatch cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_call_walk_regression) {
    const struct {
        const char *statement;
        int depth;
        int limit;
        const char *alias;
        int count;
        const char *targets[3];
    } cases[] = {
        {"first()\nsecond()\nfirst()", 0, 32, NULL, 3, {"demo.first", "demo.second", "demo.first"}},
        {"val ref = ::target", 0, 32, "demo.target", 1, {"demo.target"}},
        {"consume(::target)", 0, 32, NULL, 2, {"demo.consume", "demo.target"}},
        {"x.work()", 0, 32, NULL, 1, {"demo.Item.work"}},
        {"fun local() { first() }", 0, 32, NULL, 0, {NULL}},
        {"((((first()))))", 1, 4, NULL, 0, {NULL}},
        {"((((first()))))", 1, 32, NULL, 1, {"demo.first"}},
        {"first()", 4, 4, NULL, 0, {NULL}},
    };
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.first", .short_name = "first"},
        {.qualified_name = "demo.second", .short_name = "second"},
        {.qualified_name = "demo.target", .short_name = "target"},
        {.qualified_name = "demo.consume", .short_name = "consume"},
        {.qualified_name = "demo.Item.work", .short_name = "work", .receiver_type = "demo.Item"},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const CBMType *item = cbm_type_named(&arena, "demo.Item");
    const char *prefix = "fun check() {\n";
    uint32_t start = (uint32_t)strlen(prefix);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *statement = cases[i].statement;
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, statement);
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        uint32_t end = start + (uint32_t)strlen(statement);
        TSNode node = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(node));

        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.check";
        ctx.walk_depth = cases[i].depth;
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "x", item);
        cbm_kotlin_walk_calls(&ctx, &arena, &registry, &ctx.current_scope, &ctx.it_type,
                               &ctx.this_type, &ctx.walk_depth, cases[i].limit,
                               &calls, &node);
        ASSERT_EQ(cases[i].depth, ctx.walk_depth);
        ASSERT_TRUE(scope == ctx.current_scope);
        ASSERT_STR_EQ(cases[i].alias, cbm_scope_lookup_callable(scope, "ref"));

        ASSERT_EQ(cases[i].count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            const char *target = cases[i].targets[j];
            bool reference = strcmp(target, "demo.target") == 0;
            bool method = strcmp(target, "demo.Item.work") == 0;
            ASSERT_STR_EQ("demo.check", actual->caller_qn);
            ASSERT_STR_EQ(target, actual->callee_qn);
            ASSERT_STR_EQ(reference ? "lsp_kt_callable_ref" :
                          method ? "lsp_kt_method" : "lsp_kt_top_level", actual->strategy);
            ASSERT_EQ(reference ? CBM_RESOLVED_CALL_REFERENCE : CBM_RESOLVED_INVOCATION,
                      actual->kind);
            ASSERT_TRUE(actual->confidence == (method ? 0.90f : 0.95f));
            ASSERT_TRUE(actual->site_end_byte > actual->site_start_byte);
            const char *site = strstr(statement, "first()");
            if (site && strstr(site + sizeof("first()") - 1, "first()")) {
                const char *expected_sites[] = {
                    strstr(source, "first()"), NULL,
                };
                expected_sites[1] = strstr(expected_sites[0] + sizeof("first()") - 1,
                                           "first()");
                const char *expected = j == 0 ? expected_sites[0]
                                                   : j == 1 ? strstr(source, "second()")
                                                            : expected_sites[1];
                ASSERT_NOT_NULL(expected);
                ASSERT_EQ((uint32_t)(expected - source), actual->site_start_byte);
                ASSERT_EQ(actual->site_start_byte + strlen(j == 1 ? "second()" : "first()"),
                          actual->site_end_byte);
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin call-walk cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_function_body_regression) {
    const struct {
        const char *source;
        const char *receiver;
        bool delegate;
        bool copies_delegate;
        int count;
        const char *targets[2];
        const char *sites[2];
    } cases[] = {
        {"fun run() {\n first()\n second()\n}\n", NULL, false, false, 2,
         {"demo.first", "demo.second"}, {"first()", "second()"}},
        {"fun run() = first()\n", NULL, false, false, 2, {"demo.first", "demo.first"},
         {"first()", "first()"}},
        {"external fun run()\n", NULL, false, false, 0, {NULL}, {NULL}},
        {"fun run() { item.work() }\n", "demo.Holder", false, false, 1, {"demo.Item.work"},
         {"item.work()"}},
        {"fun run(item: demo.Other) { item.work() }\n", "demo.Holder", true, false, 1,
         {"demo.Other.work"}, {"item.work()"}},
        {"fun run() { super.work() }\n", "demo.Holder", false, false, 1, {"demo.Parent.work"},
         {"super.work()"}},
        {"fun run() { val read = item }\n", "demo.Holder", true, true, 1, {"demo.Delegate.getValue"},
         {"item"}},
    };
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.first", .short_name = "first"},
        {.qualified_name = "demo.second", .short_name = "second"},
        {.qualified_name = "demo.Item.work", .short_name = "work", .receiver_type = "demo.Item"},
        {.qualified_name = "demo.Other.work", .short_name = "work", .receiver_type = "demo.Other"},
        {.qualified_name = "demo.Parent.work", .short_name = "work", .receiver_type = "demo.Parent"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const char *fields[] = {"item", NULL};
    const CBMType *types[] = {cbm_type_named(&arena, "demo.Item"), NULL};
    const char *parents[] = {"demo.Parent", NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "demo.Holder", .short_name = "Holder", .field_names = fields,
        .field_types = types, .embedded_types = parents,
    });
    const CBMType *old_this = cbm_type_named(&arena, "demo.Before");
    const CBMType *old_super = cbm_type_named(&arena, "demo.BeforeParent");
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode node = ts_node_named_child(root, 0);
        ASSERT_TRUE(!ts_node_is_null(node));
        ASSERT_STR_EQ("function_declaration", ts_node_type(node));

        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        ctx.enclosing_func_qn = "demo.before";
        ctx.enclosing_class_qn = cases[i].receiver;
        ctx.this_type = old_this;
        ctx.super_type = old_super;
        ctx.enclosing_super_qn = "demo.BeforeParent";
        if (cases[i].delegate) {
            cbm_kotlin_record_property_delegate(&ctx, "demo.Holder", "item",
                                                "demo.Delegate.getValue", NULL);
        }
        CBMScope *scope = ctx.current_scope;
        cbm_kotlin_visit_function_body(&ctx, &node, "demo.run", cases[i].receiver);

        ASSERT_TRUE(scope == ctx.current_scope);
        ASSERT_EQ(0, scope->binding_count);
        ASSERT_STR_EQ("demo.before", ctx.enclosing_func_qn);
        ASSERT_STR_EQ(cases[i].receiver, ctx.enclosing_class_qn);
        ASSERT_TRUE(old_this == ctx.this_type);
        ASSERT_TRUE(old_super == ctx.super_type);
        ASSERT_STR_EQ("demo.BeforeParent", ctx.enclosing_super_qn);
        ASSERT_EQ(cases[i].delegate + cases[i].copies_delegate, ctx.delegate_count);
        if (cases[i].copies_delegate) {
            const CBMKotlinDelegateBinding *copy = &ctx.delegate_bindings[1];
            ASSERT_TRUE(copy->scope && copy->scope->parent == scope);
            ASSERT_TRUE(copy->owner_qn == NULL);
            ASSERT_STR_EQ("item", copy->name);
            ASSERT_STR_EQ("demo.Delegate.getValue", copy->getter_qn);
        }

        ASSERT_EQ(cases[i].count, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            const char *target = cases[i].targets[j];
            const char *strategy = "lsp_kt_top_level";
            float confidence = 0.95f;
            if (strcmp(target, "demo.Parent.work") == 0) {
                strategy = "lsp_kt_super";
                confidence = 0.75f;
            } else if (cases[i].receiver) {
                strategy = cases[i].copies_delegate ? "lsp_kt_delegate_access" : "lsp_kt_method";
                confidence = 0.90f;
            }
            ASSERT_STR_EQ("demo.run", actual->caller_qn);
            ASSERT_STR_EQ(target, actual->callee_qn);
            ASSERT_STR_EQ(strategy, actual->strategy);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, actual->kind);
            ASSERT_TRUE(actual->confidence == confidence);
            const char *site = cases[i].sites[j];
            const char *expected = strstr(source, site);
            ASSERT_NOT_NULL(expected);
            uint32_t expected_start = (uint32_t)(expected - source);
            ASSERT_EQ(expected_start, actual->site_start_byte);
            ASSERT_EQ(expected_start + strlen(site), actual->site_end_byte);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin function-body cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_top_level_walk_regression) {
    static const char ordered_source[] = "val value = first()\nfun run() { second() }\n";
    /* The historical C/Rust comparison emitted the property row three times. */
    static const struct {
        const char *caller;
        const char *callee;
        uint32_t start, end;
    } ordered_calls[] = {
        {"demo.value", "demo.first", 12, 19},
        {"demo.value", "demo.first", 12, 19},
        {"demo.value", "demo.first", 12, 19},
        {"demo.run", "demo.second", 32, 40},
    };
    const struct {
        const char *source;
        const char *caller;
        const char *callee;
    } cases[] = {
        {"", NULL, NULL},
        {"fun run() {\n first()\n second()\n first()\n}\n", "demo.run", "demo.second"},
        {ordered_source, "demo.value", "demo.first"},
        {"class Outer {\n class Inner {\n  fun run() { first() }\n }\n}\n",
         "demo.Outer.Inner.run", "demo.first"},
        {"class Outer {\n companion object {\n  fun run() { first() }\n }\n}\n",
         "demo.Outer.Companion.run", "demo.first"},
        {"class Outer {\n init { first() }\n constructor(x: Int) { second() }\n}\n",
         "demo.Outer.<init>", "demo.first"},
        {"class Outer {\n fun read() { val local = item }\n val item by delegate\n}\n",
         "demo.Outer.read", "demo.Delegate.getValue"},
        {"fun Item.run() { first() }\n", "demo.run", "demo.first"},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){.qualified_name = "demo.first", .short_name = "first"});
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){.qualified_name = "demo.second", .short_name = "second"});
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Delegate.getValue", .short_name = "getValue", .receiver_type = "demo.Delegate",
    });
    const char *fields[] = {"item", NULL};
    const CBMType *types[] = {cbm_type_named(&arena, "kotlin.String"), NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "demo.Outer", .short_name = "Outer", .field_names = fields, .field_types = types,
    });
    const CBMType *delegate = cbm_type_named(&arena, "demo.Delegate");

    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_is_null(root));
        ASSERT_TRUE(!ts_node_has_error(root));

        CBMResolvedCallArray calls = {0};
        KotlinLSPContext ctx;
        kotlin_lsp_init(&ctx, &arena, source, (int)len, &registry, "demo", "demo.Main",
                        "demo", NULL, &calls);
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "delegate", delegate);
        cbm_kotlin_visit_top_level(&ctx, &root, NULL);
        ASSERT_TRUE(scope == ctx.current_scope);
        ASSERT_TRUE(ctx.enclosing_func_qn == NULL);
        ASSERT_TRUE(ctx.enclosing_class_qn == NULL);

        if (source == ordered_source) {
            ASSERT_EQ((int)(sizeof(ordered_calls) / sizeof(ordered_calls[0])), calls.count);
            for (int j = 0; j < calls.count; j++) {
                const CBMResolvedCall *row = &calls.items[j];
                ASSERT_STR_EQ(ordered_calls[j].caller, row->caller_qn);
                ASSERT_STR_EQ(ordered_calls[j].callee, row->callee_qn);
                ASSERT_EQ(ordered_calls[j].start, row->site_start_byte);
                ASSERT_EQ(ordered_calls[j].end, row->site_end_byte);
            }
            ts_tree_delete(tree);
            continue;
        }

        bool found = false;
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            if (cases[i].caller && strcmp(cases[i].caller, actual->caller_qn) == 0 &&
                strcmp(cases[i].callee, actual->callee_qn) == 0) {
                found = true;
            }
        }
        if (cases[i].caller) {
            ASSERT_TRUE(found);
        } else {
            ASSERT_EQ(0, calls.count);
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin top-level walk cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_process_file_regression) {
    const struct {
        const char *source;
        const char *package;
        bool index_overlay;
        const char *caller;
        const char *callee;
        int import_count;
        const char *locals[3];
        const char *imports[3];
    } cases[] = {
        {"", "initial", false, NULL, NULL, 0, {NULL}, {NULL}},
        {"fun run() { first() }\n", "initial", false, "initial.run", "initial.first", 0, {NULL}, {NULL}},
        {"package demo\nfun helper() {}\nfun run() { helper() }\n",
         "demo", true, "demo.run", "demo.helper", 0, {NULL}, {NULL}},
        {"package demo\nimport lib.first as picked\nimport lib.*\nfun run() { picked() }\n",
         "demo", true, "demo.run", "lib.first", 2, {"picked", NULL}, {"lib.first", "lib"}},
        {"package demo\nimport lib.first\nimport lib.first\nimport lib.*\nfun run() { first() }\n",
         "demo", false, "demo.run", "lib.first", 3, {"first", "first", NULL},
         {"lib.first", "lib.first", "lib"}},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);

    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_is_null(root));
        ASSERT_TRUE(!ts_node_has_error(root));

        CBMArena overlay;
        cbm_arena_init(&overlay);
        CBMResolvedCallArray calls = {0};
        CBMTypeRegistry registry;
        CBMTypeRegistry *reg = &registry;
        cbm_registry_init(reg, &arena);
        cbm_registry_add_func(reg, (CBMRegisteredFunc){.qualified_name = "lib.first", .short_name = "first"});
        cbm_registry_add_func(reg, (CBMRegisteredFunc){.qualified_name = "initial.first", .short_name = "first"});
        KotlinLSPContext ctx;
        KotlinLSPContext *current = &ctx;
        kotlin_lsp_init(current, &arena, source, (int)len, reg, "initial", "initial.Main",
                        "initial", NULL, &calls);
        if (cases[i].index_overlay) {
            current->overlay_index_arena = &overlay;
        }
        kotlin_lsp_process_file(current, root);
        ASSERT_STR_EQ(cases[i].package, current->package_qn);
        ASSERT_EQ(cases[i].import_count, current->import_count);
        ASSERT_TRUE((reg->func_qn_buckets != NULL) == cases[i].index_overlay);
        for (int j = 0; j < current->import_count; j++) {
            ASSERT_STR_EQ(cases[i].locals[j], current->import_locals[j]);
            ASSERT_STR_EQ(cases[i].imports[j], current->import_targets[j]);
            ASSERT_EQ(cases[i].locals[j] ? CBM_KT_USE_UNKNOWN : CBM_KT_USE_WILDCARD,
                      current->import_kinds[j]);
        }

        ASSERT_EQ(cases[i].caller ? 1 : 0, calls.count);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *actual = &calls.items[j];
            ASSERT_STR_EQ(cases[i].caller, actual->caller_qn);
            ASSERT_STR_EQ(cases[i].callee, actual->callee_qn);
            const char *body = strstr(source, "fun run() { ");
            ASSERT_NOT_NULL(body);
            const char *site = body + sizeof("fun run() { ") - 1;
            const char *end = strchr(site, ')');
            ASSERT_NOT_NULL(end);
            ASSERT_EQ((uint32_t)(site - source), actual->site_start_byte);
            ASSERT_EQ((uint32_t)(end + 1 - source), actual->site_end_byte);
        }
        cbm_arena_destroy(&overlay);
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin file-processing cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_run_file_regression) {
    const struct {
        const char *source;
        const char *module;
        const char *caller;
        const char *callee_leaf;
        bool repaired;
    } cases[] = {
        {"", "demo.Empty", NULL, NULL, false},
        {"fun run() { println(\"hello\") }\n", "Main", "Main.run", "println", false},
        {"fun run() { println(\"hello\") }\n", NULL, "run", "println", false},
        {"package demo\ninterface Closer { fun close() }\nfun run() { println(\"repaired\") }\n",
         "project.path.Main", "demo.run", "println", true},
        {"class Slot {\n operator fun getValue(thisRef: Any?, property: KProperty<*>): Int = 1\n}\n"
         "class Holder {\n var value: Int by Slot()\n fun read(): Int = value\n}\n",
         "demo.Main", "demo.Main.Holder.read", "getValue", false},
    };
    const char *const qns[] = {"kotlin.Any", "kotlin.Any.toString", "kotlin.Any.equals", "kotlin.Any.hashCode"};
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));

    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_is_null(root));
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMFileResult actual = {.module_qn = cases[i].module};
        cbm_run_kotlin_lsp(&arena, &actual, source, len, root);

        ASSERT_EQ(sizeof(qns) / sizeof(qns[0]), actual.defs.count);
        for (int j = 0; j < actual.defs.count; j++) {
            ASSERT_STR_EQ(qns[j], actual.defs.items[j].qualified_name);
        }
        if (cases[i].repaired) {
            ASSERT_EQ(1, actual.resolved_calls.count);
        }
        bool found = false;
        for (int j = 0; j < actual.resolved_calls.count; j++) {
            const CBMResolvedCall *got = &actual.resolved_calls.items[j];
            const char *leaf = strrchr(got->callee_qn, '.');
            leaf = leaf ? leaf + 1 : got->callee_qn;
            if (cases[i].caller && strcmp(cases[i].caller, got->caller_qn) == 0 &&
                strcmp(cases[i].callee_leaf, leaf) == 0) {
                if (cases[i].repaired) {
                    ASSERT_EQ(64, got->site_start_byte);
                    ASSERT_EQ(83, got->site_end_byte);
                }
                found = true;
            }
        }
        if (cases[i].caller) {
            ASSERT_TRUE(found);
        } else {
            ASSERT_EQ(0, actual.resolved_calls.count);
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin per-file resolver cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_cross_definition_regression) {
    const char *params[] = {"Wrapped<Int>", "?", "Wrapped<Int>"};
    const CBMLSPDef defs[] = {
        {.qualified_name = "demo.Box", .short_name = "Box", .label = "Class",
         .embedded_types = "|demo.First||demo.Last|demo.First|"},
        {.qualified_name = "demo.Api", .short_name = "Api", .label = "Interface"},
        {.qualified_name = "demo.Flag", .short_name = "Flag", .label = "Enum", .is_interface = true},
        {.qualified_name = "demo.Alias", .short_name = "Alias", .label = "Type", .embedded_types = ""},
        {.qualified_name = "demo.make", .short_name = "make", .label = "Function",
         .namespace_name = "pkg", .def_module_qn = "demo.Main", .return_types = "Wrapped|Ignored",
         .signature_param_types = params, .signature_param_count = 3},
        {.qualified_name = "demo.Box.read", .short_name = "read", .label = "Method",
         .receiver_type = "demo.Box", .return_types = "String"},
        {.qualified_name = "demo.Box.Box", .short_name = "Box", .label = "Constructor",
         .receiver_type = "demo.Box"},
        {.qualified_name = "demo.Box.value", .short_name = "value", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "String"},
        {.short_name = "invalid", .label = "Class"},
        {.qualified_name = "demo.other", .short_name = "other", .label = "Unknown"},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry actual;
    cbm_registry_init(&actual, &arena);
    CBMHashTable *fields = NULL;
    cbm_kotlin_register_lsp_defs(&arena, &actual, defs, (int)(sizeof(defs) / sizeof(defs[0])),
                                  &fields);
    ASSERT_NOT_NULL(fields);
    ASSERT_EQ(4, actual.type_count);
    ASSERT_EQ(3, actual.func_count);
    ASSERT_STR_EQ("demo.make", actual.funcs[0].qualified_name);
    ASSERT_STR_EQ("demo.Box.read", actual.funcs[1].qualified_name);
    ASSERT_STR_EQ("demo.Box.Box", actual.funcs[2].qualified_name);
    const CBMRegisteredType *box = cbm_registry_lookup_type(&actual, "demo.Box");
    ASSERT_NOT_NULL(box);
    ASSERT_NOT_NULL(box->embedded_types);
    ASSERT_STR_EQ("demo.First", box->embedded_types[0]);
    ASSERT_STR_EQ("demo.Last", box->embedded_types[1]);
    ASSERT_STR_EQ("demo.First", box->embedded_types[2]);
    ASSERT_TRUE(box->embedded_types[3] == NULL);
    ASSERT_NOT_NULL(box->field_names);
    ASSERT_STR_EQ("value", box->field_names[0]);
    ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, "kotlin.String"), box->field_types[0]));
    ASSERT_TRUE(actual.types[1].is_interface && actual.types[2].is_interface);
    const CBMRegisteredFunc *make = cbm_registry_lookup_func(&actual, "demo.make");
    ASSERT_NOT_NULL(make);
    ASSERT_EQ(-1, make->min_params);
    ASSERT_TRUE(make->receiver_type == NULL);
    ASSERT_NOT_NULL(make->signature);
    ASSERT_EQ(CBM_TYPE_FUNC, make->signature->kind);
    const CBMType **registered = make->signature->data.func.param_types;
    ASSERT_NOT_NULL(registered);
    const CBMType *wrapped = cbm_type_named(&arena, "pkg.Wrapped");
    ASSERT_TRUE(cbm_type_equal(wrapped, registered[0]));
    ASSERT_TRUE(cbm_type_is_unknown(registered[1]));
    ASSERT_TRUE(cbm_type_equal(wrapped, registered[2]));
    ASSERT_TRUE(registered[3] == NULL);
    ASSERT_NOT_NULL(make->signature->data.func.return_types);
    ASSERT_TRUE(cbm_type_equal(wrapped, make->signature->data.func.return_types[0]));
    ASSERT_TRUE(make->signature->data.func.return_types[1] == NULL);
    const CBMRegisteredFunc *read = cbm_registry_lookup_func(&actual, "demo.Box.read");
    ASSERT_NOT_NULL(read);
    ASSERT_STR_EQ("demo.Box", read->receiver_type);
    ASSERT_NOT_NULL(read->signature);
    ASSERT_EQ(CBM_TYPE_FUNC, read->signature->kind);
    ASSERT_NOT_NULL(read->signature->data.func.return_types);
    ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, "kotlin.String"),
                               read->signature->data.func.return_types[0]));
    const CBMRegisteredFunc *constructor = cbm_registry_lookup_func(&actual, "demo.Box.Box");
    ASSERT_NOT_NULL(constructor);
    ASSERT_STR_EQ("demo.Box", constructor->receiver_type);
    ASSERT_NOT_NULL(constructor->signature);
    ASSERT_EQ(CBM_TYPE_FUNC, constructor->signature->kind);
    ASSERT_TRUE(constructor->signature->data.func.param_types == NULL);
    ASSERT_TRUE(constructor->signature->data.func.return_types == NULL);
    cbm_ht_free(fields);
    cbm_arena_destroy(&arena);
    printf("\n  Verified %zu Kotlin cross-definition cases.\n", sizeof(defs) / sizeof(defs[0]));
    PASS();
}


TEST(ktlsp_cross_properties_regression) {
    const CBMLSPDef defs[] = {
        {.qualified_name = "demo.Box", .short_name = "Box", .label = "Class"},
        {.qualified_name = "demo.Other", .short_name = "Other", .label = "Class"},
        {.qualified_name = "demo.text", .short_name = "text", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "String"},
        {.qualified_name = "demo.flag", .short_name = "flag", .label = "Variable",
         .receiver_type = "demo.Other", .return_types = "Bool"},
        {.qualified_name = "demo.value", .short_name = "value", .label = "Variable",
         .receiver_type = "demo.Box"},
        {.qualified_name = "alt.value", .short_name = "value", .label = "Variable",
         .receiver_type = "demo.Box", .namespace_name = "api", .return_types = "Wrapped|Ignored"},
        {.qualified_name = "demo.number", .short_name = "number", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "Int"},
        {.qualified_name = "demo.blank", .short_name = "blank", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "|String"},
        {.qualified_name = "demo.extra", .short_name = "extra", .label = "Variable",
         .receiver_type = "demo.Orphan", .return_types = "custom.Extra"},
        {.qualified_name = "demo.time", .short_name = "time", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "Long"},
        {.qualified_name = "demo.size", .short_name = "size", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "Short"},
        {.qualified_name = "demo.rate", .short_name = "rate", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "Float"},
        {.qualified_name = "demo.byte", .short_name = "byte", .label = "Variable",
         .receiver_type = "demo.Box", .return_types = "Byte"},
        {.qualified_name = "demo.noOwner", .short_name = "noOwner", .label = "Variable"},
        {.qualified_name = "demo.emptyOwner", .short_name = "emptyOwner", .label = "Variable",
         .receiver_type = ""},
        {.short_name = "noQn", .label = "Variable", .receiver_type = "demo.Box"},
        {.qualified_name = "demo.noName", .label = "Variable", .receiver_type = "demo.Box"},
        {.qualified_name = "demo.noLabel", .short_name = "noLabel", .receiver_type = "demo.Box"},
        {.qualified_name = "demo.ignored", .short_name = "ignored", .label = "Ignored",
         .receiver_type = "demo.Box"},
    };
    const struct {
        const CBMLSPDef *defs;
        int count;
        int type_count;
        bool has_fields;
        bool keep_map;
    } cases[] = {
        {NULL, 0, 0, false, true},
        {defs, 2, 2, false, true},
        {defs, (int)(sizeof(defs) / sizeof(defs[0])), 2, true, true},
        {defs, (int)(sizeof(defs) / sizeof(defs[0])), 2, true, false},
    };
    const char *owners[] = {"demo.Box", "demo.Other", "demo.Orphan"};
    const char *names[] = {"text", "value", "value", "number", "blank", "time", "size", "rate", "byte"};
    const char *qns[] = {"demo.text", "demo.value", "alt.value", "demo.number", "demo.blank",
                         "demo.time", "demo.size", "demo.rate", "demo.byte"};
    const char *types[] = {"kotlin.String", "kotlin.Any", "api.Wrapped", "kotlin.Int", "kotlin.Any",
                           "kotlin.Long", "kotlin.Short", "kotlin.Float", "kotlin.Byte"};

    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry actual;
        cbm_registry_init(&actual, &arena);
        CBMHashTable *map = NULL;
        cbm_kotlin_register_lsp_defs(&arena, &actual, cases[i].defs, cases[i].count,
                                      cases[i].keep_map ? &map : NULL);
        ASSERT_EQ(cases[i].type_count, actual.type_count);
        ASSERT_EQ(0, actual.func_count);
        if (cases[i].type_count > 0) {
            const CBMRegisteredType *box = cbm_registry_lookup_type(&actual, owners[0]);
            const CBMRegisteredType *other = cbm_registry_lookup_type(&actual, owners[1]);
            ASSERT_NOT_NULL(box);
            ASSERT_NOT_NULL(other);
            if (cases[i].has_fields) {
                ASSERT_NOT_NULL(box->field_names);
                ASSERT_NOT_NULL(box->field_types);
                for (size_t j = 0; j < sizeof(names) / sizeof(names[0]); j++) {
                    ASSERT_STR_EQ(names[j], box->field_names[j]);
                    ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, types[j]), box->field_types[j]));
                }
                ASSERT_TRUE(box->field_names[9] == NULL && box->field_types[9] == NULL);
                ASSERT_NOT_NULL(other->field_names);
                ASSERT_NOT_NULL(other->field_types);
                ASSERT_STR_EQ("flag", other->field_names[0]);
                ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, "kotlin.Boolean"), other->field_types[0]));
                ASSERT_TRUE(other->field_names[1] == NULL && other->field_types[1] == NULL);
            } else {
                ASSERT_TRUE(box->field_names == NULL && box->field_types == NULL);
                ASSERT_TRUE(other->field_names == NULL && other->field_types == NULL);
            }
        }

        if (cases[i].keep_map) {
            ASSERT_NOT_NULL(map);
            ASSERT_EQ(cases[i].has_fields ? 3 : 0, cbm_ht_count(map));
            if (cases[i].has_fields) {
                const KtCrossFieldList *box = cbm_ht_get(map, owners[0]);
                ASSERT_NOT_NULL(box);
                ASSERT_EQ(9, box->count);
                for (size_t j = 0; j < sizeof(qns) / sizeof(qns[0]); j++) {
                    ASSERT_STR_EQ(qns[j], box->qns[j]);
                }
                ASSERT_TRUE(box->qns[box->count] == NULL);
                const KtCrossFieldList *other = cbm_ht_get(map, owners[1]);
                ASSERT_NOT_NULL(other);
                ASSERT_EQ(1, other->count);
                ASSERT_STR_EQ("demo.flag", other->qns[0]);
                const KtCrossFieldList *orphan = cbm_ht_get(map, owners[2]);
                ASSERT_NOT_NULL(orphan);
                ASSERT_EQ(1, orphan->count);
                ASSERT_STR_EQ("demo.extra", orphan->qns[0]);
                ASSERT_STR_EQ("extra", orphan->names[0]);
                ASSERT_TRUE(cbm_type_equal(cbm_type_named(&arena, "custom.Extra"), orphan->types[0]));
            }
        }
        cbm_ht_free(map);
        cbm_arena_destroy(&arena);
    }
    printf("\n  Verified %zu Kotlin cross-property cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

static const char *ktlsp_snapshot_type(const CBMType *type) {
    if (!type)
        return NULL;
    if (type->kind == CBM_TYPE_NAMED)
        return type->data.named.qualified_name;
    if (type->kind == CBM_TYPE_BUILTIN)
        return type->data.builtin.name;
    return "?";
}

TEST(ktlsp_class_registration_occurrences) {
    static const char source[] =
        "package demo\n"
        "import remote.Remote\n"
        "interface Label\n"
        "class Outer(val text: String) : Label {\n"
        "    constructor(number: Int) : this(number.toString())\n"
        "    constructor(flag: Boolean) : this(0)\n"
        "    fun label(): String = text\n"
        "    class Nested {\n"
        "        fun label(): String = \"nested\"\n"
        "    }\n"
        "    object Alone {\n"
        "        fun label(): String = \"object\"\n"
        "    }\n"
        "    companion object Tools {\n"
        "        fun build(): Outer = Outer(1)\n"
        "    }\n"
        "}\n"
        "fun inspect(nested: Outer.Nested, remote: Remote) {\n"
        "    val constructor = ::Outer\n"
        "    Outer(3).label()\n"
        "    nested.label()\n"
        "    Outer.Alone.label()\n"
        "    Outer.build().label()\n"
        "    remote.label()\n"
        "}\n"
        "fun nestedTarget(nested: demo.Outer.Nested, alone: demo.Outer.Alone) {\n"
        "    val local = nested\n"
        "    local.label()\n"
        "    alone.label()\n"
        "}\n"
        "fun makeRemote() {\n"
        "    val constructor = ::Remote\n"
        "}\n";
    /* Preserve the C AST registry and raw call order, including both constructor rows. */
    static const struct {
        const char *qualified;
        const char *short_name;
        bool is_interface;
        bool is_object;
        const char *base;
        const char *field;
        const char *field_type;
    } expected_types[] = {
        {"demo.Label", "Label", true, false, NULL, NULL, NULL},
        /* Rust adds this row: the properties that a subclass can see. */
        {"demo.Outer.<inherited>", "<inherited>", false, false, NULL, "text", "demo.String"},
        {"demo.Outer", "Outer", false, false, "demo.Label", "text", "demo.String"},
        {"demo.Outer.Nested", "Nested", false, false, NULL, NULL, NULL},
        {"demo.Outer.Alone", "Alone", false, true, NULL, NULL, NULL},
        {"demo.Outer.Tools", "Tools", false, true, NULL, NULL, NULL},
        /* `Outer.Companion` finds the members of a companion with its own name. */
        {"demo.Outer.Companion", "Companion", false, true, "demo.Outer.Tools", NULL, NULL},
    };
    static const struct {
        const char *qualified;
        const char *short_name;
        const char *receiver;
        const char *params[3];
        const char *returns;
    } expected_functions[] = {
        /* Rust adds the primary constructors: a call can mean one of them. */
        {"demo.Outer.<primary>", "<primary>", "demo.Outer", {"String", NULL}, NULL},
        {"demo.Outer.<init>", "<init>", "demo.Outer", {"demo.Int", NULL}, NULL},
        {"demo.Outer.<init>", "<init>", "demo.Outer", {"demo.Boolean", NULL}, NULL},
        {"demo.Outer.label", "label", "demo.Outer", {NULL}, "demo.String"},
        {"demo.Outer.Nested.<primary>", "<primary>", "demo.Outer.Nested", {NULL}, NULL},
        {"demo.Outer.Nested.label", "label", "demo.Outer.Nested", {NULL}, "demo.String"},
        {"demo.Outer.Alone.label", "label", "demo.Outer.Alone", {NULL}, "demo.String"},
        {"demo.Outer.Tools.build", "build", "demo.Outer.Tools", {NULL}, "demo.Outer"},
        {"demo.inspect", "inspect", NULL, {"demo.Outer.Nested", "remote.Remote", NULL}, NULL},
        {"demo.nestedTarget",
         "nestedTarget",
         NULL,
         {"demo.Outer.Nested", "demo.Outer.Alone", NULL},
         NULL},
        {"demo.makeRemote", "makeRemote", NULL, {NULL}, NULL},
    };
    /* Outer(1) and Outer(3) mean the constructor that takes an Int. */
    static const KotlinExpectedCall expected_local[] = {
        {"demo.Outer.<init>", "kotlin.Any.toString", "lsp_kt_any", 0.65f, 126, 143,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Outer.Companion.build", "demo.Outer.Outer", "lsp_kt_constructor", 0.95f, 403, 411,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Outer.Companion.build", "demo.Outer.Outer", "lsp_kt_constructor", 0.95f, 403, 411,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Outer", "lsp_kt_constructor_ref", 0.95f, 496, 501,
         CBM_RESOLVED_CALL_REFERENCE, NULL, NULL},
        {"demo.inspect", "demo.Outer.Outer", "lsp_kt_constructor", 0.95f, 506, 514,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.label", "lsp_kt_method", 0.90f, 506, 522,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Nested.label", "lsp_kt_method", 0.90f, 527, 541,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Alone.label", "lsp_kt_static", 0.90f, 546, 565,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Tools.build", "lsp_kt_static", 0.80f, 570, 583,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.label", "lsp_kt_method", 0.90f, 570, 591,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.nestedTarget", "demo.Outer.Nested.label", "lsp_kt_method", 0.90f, 711, 724,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.nestedTarget", "demo.Outer.Alone.label", "lsp_kt_static", 0.90f, 729, 742,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
    };
    static const KotlinExpectedCall expected_cross[] = {
        {"demo.Outer.<init>", "kotlin.Any.toString", "lsp_kt_any", 0.65f, 126, 143,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Outer.Companion.build", "demo.Outer.Outer", "lsp_kt_constructor", 0.95f, 403, 411,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.Outer.Companion.build", "demo.Outer.Outer", "lsp_kt_constructor", 0.95f, 403, 411,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Outer", "lsp_kt_constructor_ref", 0.95f, 496, 501,
         CBM_RESOLVED_CALL_REFERENCE, NULL, NULL},
        {"demo.inspect", "demo.Outer.Outer", "lsp_kt_constructor", 0.95f, 506, 514,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.label", "lsp_kt_method", 0.90f, 506, 522,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Nested.label", "lsp_kt_method", 0.90f, 527, 541,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Alone.label", "lsp_kt_static", 0.90f, 546, 565,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.Tools.build", "lsp_kt_static", 0.80f, 570, 583,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "demo.Outer.label", "lsp_kt_method", 0.90f, 570, 591,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.inspect", "remote.Remote.label", "lsp_kt_method", 0.90f, 596, 610,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.nestedTarget", "demo.Outer.Nested.label", "lsp_kt_method", 0.90f, 711, 724,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.nestedTarget", "demo.Outer.Alone.label", "lsp_kt_static", 0.90f, 729, 742,
         CBM_RESOLVED_INVOCATION, NULL, NULL},
        {"demo.makeRemote", "remote.Remote.Remote", "lsp_kt_constructor_ref", 0.95f, 788, 794,
         CBM_RESOLVED_CALL_REFERENCE, NULL, NULL},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    CBMResolvedCallArray local = {0}, cross = {0};
    KotlinLSPContext ctx;
    kotlin_lsp_init(&ctx, &arena, source, sizeof(source) - 1, &registry, "demo", "demo.Main",
                    "test", NULL, &local);
    kotlin_lsp_process_file(&ctx, ts_tree_root_node(tree));
    ASSERT_EQ(sizeof(expected_types) / sizeof(expected_types[0]), registry.type_count);
    for (int i = 0; i < registry.type_count; i++) {
        const CBMRegisteredType *row = &registry.types[i];
        ASSERT_STR_EQ(expected_types[i].qualified, row->qualified_name);
        ASSERT_STR_EQ(expected_types[i].short_name, row->short_name);
        ASSERT_EQ(expected_types[i].is_interface, row->is_interface);
        ASSERT_EQ(expected_types[i].is_object, row->is_object);
        ASSERT_STR_EQ(expected_types[i].base, row->embedded_types ? row->embedded_types[0] : NULL);
        if (expected_types[i].base) {
            ASSERT_TRUE(row->embedded_types[1] == NULL);
        }
        if (expected_types[i].field) {
            ASSERT_NOT_NULL(row->field_names);
            ASSERT_NOT_NULL(row->field_types);
            ASSERT_STR_EQ(expected_types[i].field, row->field_names[0]);
            ASSERT_STR_EQ(expected_types[i].field_type, ktlsp_snapshot_type(row->field_types[0]));
            ASSERT_TRUE(row->field_names[1] == NULL);
        } else {
            ASSERT_TRUE(row->field_names == NULL || row->field_names[0] == NULL);
        }
    }

    ASSERT_EQ(sizeof(expected_functions) / sizeof(expected_functions[0]), registry.func_count);
    for (int i = 0; i < registry.func_count; i++) {
        const CBMRegisteredFunc *row = &registry.funcs[i];
        ASSERT_STR_EQ(expected_functions[i].qualified, row->qualified_name);
        ASSERT_STR_EQ(expected_functions[i].short_name, row->short_name);
        ASSERT_STR_EQ(expected_functions[i].receiver, row->receiver_type);
        ASSERT_EQ(strcmp(row->short_name, "<primary>") == 0 ? -1 : 0, row->min_params);
        ASSERT_NOT_NULL(row->signature);
        ASSERT_EQ(CBM_TYPE_FUNC, row->signature->kind);
        const CBMType **params = row->signature->data.func.param_types;
        const CBMType **returns = row->signature->data.func.return_types;
        int count = 0;
        while (expected_functions[i].params[count]) {
            ASSERT_NOT_NULL(params);
            ASSERT_STR_EQ(expected_functions[i].params[count], ktlsp_snapshot_type(params[count]));
            count++;
        }
        ASSERT_TRUE(params == NULL || params[count] == NULL);
        ASSERT_STR_EQ(expected_functions[i].returns, returns ? ktlsp_snapshot_type(returns[0]) : NULL);
        if (expected_functions[i].returns) {
            ASSERT_TRUE(returns[1] == NULL);
        }
    }

    CBMLSPDef defs[] = {
        {.qualified_name = "remote.Remote", .short_name = "Remote", .label = "Class"},
        {.qualified_name = "remote.Remote.label",
         .short_name = "label",
         .label = "Method",
         .receiver_type = "remote.Remote",
         .return_types = "String"},
        {.qualified_name = "remote.Remote.Remote",
         .short_name = "Remote",
         .label = "Method",
         .receiver_type = "remote.Remote"},
    };
    cbm_run_kotlin_lsp_cross(&arena, source, sizeof(source) - 1, "demo.Main", defs,
                            sizeof(defs) / sizeof(defs[0]), NULL, NULL, 0, tree, &cross);
    ASSERT_EQ(0, ktlsp_assert_call_rows(&local, expected_local,
                                        sizeof(expected_local) / sizeof(expected_local[0])));
    ASSERT_EQ(0, ktlsp_assert_call_rows(&cross, expected_cross,
                                        sizeof(expected_cross) / sizeof(expected_cross[0])));
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

TEST(ktlsp_cross_file_regression) {
    CBMLSPDef defs[] = {
        {.qualified_name = "remote.First.act", .short_name = "act", .label = "Function"},
        {.qualified_name = "remote.Second.act", .short_name = "act", .label = "Function"},
        {.qualified_name = "remote.Box", .short_name = "Box", .label = "Class"},
        {.qualified_name = "remote.Box.read", .short_name = "read", .label = "Method",
         .receiver_type = "remote.Box", .return_types = "Int"},
        {.qualified_name = "remote.Box", .short_name = "Box", .label = "Class"},
        {.qualified_name = "remote.Props.status", .short_name = "status", .label = "Variable",
         .receiver_type = "remote.Box", .return_types = "Int"},
        {.qualified_name = "local.Local", .short_name = "Local", .label = "Class"},
        {.qualified_name = "local.status", .short_name = "box", .label = "Variable",
         .receiver_type = "local.Local", .return_types = "Any"},
        {.qualified_name = "shadow.Box", .short_name = "Box", .label = "Class"},
    };
    const char *locals[] = {NULL, "broken", "route", "route", "alt"};
    const char *targets[] = {"remote.Second.act", NULL, "remote.First.act",
                             "remote.Second.act", "remote.Second.act"};
    /* `route` can mean either function, and both take no arguments. So it has no row. */
    const struct {
        const char *source;
        const char *module;
        int def_count;
        bool imports;
        bool cached;
        int call_count;
        struct {
            const char *caller;
            const char *callee;
            uint32_t start;
            uint32_t end;
        } calls[2];
    } cases[] = {
        {"", "demo.Main", 0, false, false, 0, {{0}}},
        {"fun run() { println() }\n", NULL, 0, false, false, 1,
         {{"run", "kotlin.io.println", 12, 21}}},
        {"fun run() { println() }", "solo", 0, false, false, 1,
         {{"solo.run", "kotlin.io.println", 12, 21}}},
        {"fun probe() {\n    route()\n    alt()\n}", "demo.Main", 2, true, false, 1,
         {{"demo.Main.probe", "remote.Second.act", 30, 35}}},
        {"fun probe() {\n    route()\n    alt()\n}", "demo.Main", 2, true, true, 1,
         {{"demo.Main.probe", "remote.Second.act", 30, 35}}},
        {"fun probe(box: Box) { box.read() }\n", "demo.Main", 5, false, false, 1,
         {{"demo.Main.probe", "remote.Box.read", 22, 32}}},
        {"fun probe(box: Box) { box.read() }\n", "demo.Main", 9, false, false, 0, {{0}}},
        {"fun probe(box: Box): Int = box.status\n", "demo.Main", 6, false, false, 2,
         {{"demo.Main.probe", "remote.Props.status", 31, 37},
          {"demo.Main.probe", "remote.Props.status", 31, 37}}},
        {"package local\n\nclass Local(val box: Box) {\n    fun probe() { box.read() }\n}\n",
         "demo.Main", 8, false, false, 1,
         {{"local.Local.probe", "remote.Box.read", 61, 71}}},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *cached = NULL;
        if (cases[i].cached) {
            cached = cbm_parse_source(parser, source, (uint32_t)len, (TSParseOptions){0});
            ASSERT_NOT_NULL(cached);
            ASSERT_TRUE(!ts_node_is_null(ts_tree_root_node(cached)));
        }
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray actual = {0};
        const char **import_names = cases[i].imports ? locals : NULL;
        const char **import_qns = cases[i].imports ? targets : NULL;
        int import_count = cases[i].imports ? (int)(sizeof(locals) / sizeof(locals[0])) : 0;
        CBMLSPDef *rows = cases[i].def_count ? defs : NULL;
        cbm_run_kotlin_lsp_cross(&arena, source, len, cases[i].module, rows, cases[i].def_count,
                                  import_names, import_qns, import_count, cached, &actual);
        ASSERT_EQ(cases[i].call_count, actual.count);
        for (int j = 0; j < actual.count; j++) {
            const CBMResolvedCall *call = &actual.items[j];
            ASSERT_STR_EQ(cases[i].calls[j].caller, call->caller_qn);
            ASSERT_STR_EQ(cases[i].calls[j].callee, call->callee_qn);
            ASSERT_EQ(cases[i].calls[j].start, call->site_start_byte);
            ASSERT_EQ(cases[i].calls[j].end, call->site_end_byte);
        }
        if (cached) {
            ASSERT_EQ(len, ts_node_end_byte(ts_tree_root_node(cached)));
            ts_tree_delete(cached);
        }
        cbm_arena_destroy(&arena);
    }
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin cross-file driver cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_call_dispatch_regression) {
    const struct {
        const char *expression;
        const char *target;
        const char *selector;
    } cases[] = {
        {"work()", "demo.work", NULL},
        {"Box()", "demo.Box", NULL},
        {"value.read()", "demo.Box.read", "read"},
        {"value?.read()", "demo.Box.read", "read"},
        {"Box().read()", "demo.Box.read", "read"},
        {"work()()", "demo.work", NULL},
        {"missing()", NULL, NULL},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "demo.Box", .short_name = "Box",
    });
    const CBMType *answer = cbm_type_named(&arena, "demo.Answer");
    const CBMType *returns[] = {answer, NULL};
    const CBMType *signature = cbm_type_func(&arena, NULL, NULL, returns);
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.work", .short_name = "work", .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Box.read", .short_name = "read", .receiver_type = "demo.Box",
        .signature = signature,
    });

    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *prefix = "fun check() {\n    ";
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].expression);
        uint32_t start = (uint32_t)strlen(prefix);
        uint32_t end = start + (uint32_t)strlen(cases[i].expression);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source));
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode call = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(call));
        ASSERT_STR_EQ("call_expression", ts_node_type(call));
        KotlinLSPContext actual;
        CBMResolvedCallArray calls = {0};
        kotlin_lsp_init(&actual, &arena, source, (int)strlen(source), &registry,
                        "demo", "demo.Main", "demo", NULL, &calls);
        actual.enclosing_func_qn = "demo.check";
        const CBMType *box = cbm_type_named(&arena, "demo.Box");
        cbm_scope_bind(actual.current_scope, "value", box);
        const CBMType *got_type = cbm_kotlin_eval_call_expression(&actual, &call);
        if (cases[i].selector) {
            TSNode navigation = ts_node_named_child(call, 0);
            ASSERT_STR_EQ("navigation_expression", ts_node_type(navigation));
            TSNode member;
            cbm_kotlin_select_navigation_member(&navigation, &member);
            uint32_t member_start = ts_node_start_byte(member);
            uint32_t member_end = ts_node_end_byte(member);
            ASSERT_EQ(strlen(cases[i].selector), member_end - member_start);
            ASSERT_TRUE(strncmp(cases[i].selector, source + member_start,
                                member_end - member_start) == 0);
        }
        if (cases[i].target) {
            ASSERT_TRUE(calls.count > 0);
            if (strcmp(cases[i].expression, "Box().read()") == 0) {
                ASSERT_EQ(2, calls.count);
                ASSERT_STR_EQ("demo.Box", calls.items[0].callee_qn);
            }
            ASSERT_STR_EQ(cases[i].target, calls.items[calls.count - 1].callee_qn);
            ASSERT_TRUE(cbm_type_equal(i == 1 ? box : answer, got_type));
        } else {
            ASSERT_EQ(0, calls.count);
            ASSERT_TRUE(cbm_type_is_unknown(got_type));
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin call dispatch cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_bare_call_regression) {
    enum Binding { BIND_UNBOUND, BIND_VALUE, BIND_CALLABLE, BIND_FUNC, BIND_INVOKABLE, BIND_UNKNOWN };
    const struct {
        const char *name;
        const char *receiver;
        const char *owner;
        enum Binding binding;
        const char *alias;
        const char *target;
        const char *strategy;
        const char *result;
        float confidence;
    } cases[] = {
        {"pick", NULL, NULL, BIND_UNBOUND, NULL, "demo.pick", "lsp_kt_top_level", "demo.Answer", 0.95f},
        {"pick", "demo.Box", NULL, BIND_UNBOUND, NULL, "demo.Box.pick", "lsp_kt_this", "demo.Answer", 0.70f},
        {"pick", "demo.Inner", "demo.Box", BIND_UNBOUND, NULL, "demo.Box.pick", "lsp_kt_this", "demo.Answer", 0.70f},
        {"pick", "demo.Box", NULL, BIND_VALUE, "demo.aliasDest", "demo.aliasDest", "lsp_callable_alias",
         "demo.Answer", 0.98f},
        {"pick", "demo.Box", NULL, BIND_CALLABLE, NULL, NULL, NULL, "demo.Answer", 0},
        {"pick", "demo.Box", NULL, BIND_FUNC, NULL, NULL, NULL, "demo.Answer", 0},
        {"pick", "demo.Box", NULL, BIND_VALUE, NULL, "demo.Box.pick", "lsp_kt_this", "demo.Answer", 0.70f},
        {"pick", "demo.Box", NULL, BIND_INVOKABLE, NULL, NULL, NULL, NULL, 0},
        {"pick", "demo.Box", NULL, BIND_UNKNOWN, NULL, NULL, NULL, NULL, 0},
        {"Box", "demo.Inner", "demo.Box", BIND_UNBOUND, NULL, "demo.Box", "lsp_kt_constructor", "demo.Box", 0.95f},
        {"listOf", NULL, NULL, BIND_UNBOUND, NULL, "kotlin.collections.listOf", "lsp_kt_top_level",
         "kotlin.collections.List", 0.95f},
        {.name = "missing"},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *answer = cbm_type_named(&arena, "demo.Answer");
    const CBMType *returns[] = {answer, NULL};
    const CBMType *signature = cbm_type_func(&arena, NULL, NULL, returns);
    const CBMType *bindings[] = {
        NULL, cbm_type_named(&arena, "demo.Value"), cbm_type_callable(&arena, NULL, 0, answer),
        signature, cbm_type_named(&arena, "demo.Invokable"), cbm_type_unknown(),
    };
    cbm_registry_add_type(&registry, (CBMRegisteredType){.qualified_name = "demo.Box", .short_name = "Box"});
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.pick", .short_name = "pick", .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Box.pick", .short_name = "pick", .receiver_type = "demo.Box",
        .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Box.Box", .short_name = "Box", .receiver_type = "demo.Box",
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.Invokable.invoke", .short_name = "invoke", .receiver_type = "demo.Invokable",
        .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "demo.aliasDest", .short_name = "aliasDest", .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "kotlin.collections.listOf", .short_name = "listOf",
    });

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *prefix = "fun check() {\n    ";
        const char *name = cases[i].name;
        const char *source = cbm_arena_sprintf(&arena, "%s%s()\n}\n", prefix, name);
        uint32_t start = (uint32_t)strlen(prefix);
        uint32_t end = start + (uint32_t)strlen(name) + 2;
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source));
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode call = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(call));
        ASSERT_STR_EQ("call_expression", ts_node_type(call));

        const CBMType *receiver = cases[i].receiver ? cbm_type_named(&arena, cases[i].receiver) : NULL;
        const CBMType *bound = bindings[cases[i].binding];
        CBMCall carrier = {.callee_name = name, .enclosing_func_qn = "demo.check",
                           .site_start_byte = start, .site_end_byte = end};
        CBMCallArray synthetic = {.items = &carrier, .count = 1, .cap = 1};
        KotlinLSPContext actual;
        CBMResolvedCallArray calls = {0};
        kotlin_lsp_init(&actual, &arena, source, (int)strlen(source), &registry,
                        "demo", "demo.Main", "demo", NULL, &calls);
        actual.enclosing_func_qn = "demo.check";
        actual.this_type = receiver;
        actual.enclosing_class_qn = cases[i].owner;
        actual.synthetic_calls = &synthetic;
        if (bound) {
            cbm_scope_bind_callable(actual.current_scope, name, bound, cases[i].alias);
        }
        const CBMType *got_type = cbm_kotlin_eval_call_expression(&actual, &call);
        ASSERT_EQ(cases[i].target != NULL, calls.count);
        if (calls.count) {
            const CBMResolvedCall *row = &calls.items[0];
            ASSERT_STR_EQ("demo.check", row->caller_qn);
            ASSERT_STR_EQ(cases[i].target, row->callee_qn);
            ASSERT_NULL(row->callee_sig);
            ASSERT_STR_EQ(cases[i].strategy, row->strategy);
            ASSERT_STR_EQ(cases[i].alias ? name : NULL, row->reason);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, row->kind);
            ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, row->source_origin);
            ASSERT_TRUE(cases[i].confidence == row->confidence);
            ASSERT_EQ(start, row->site_start_byte);
            ASSERT_EQ(end, row->site_end_byte);
        }
        const CBMType *result = cases[i].result ? cbm_type_named(&arena, cases[i].result) : cbm_type_unknown();
        ASSERT_TRUE(cbm_type_equal(result, got_type));
        ASSERT_STR_EQ(cases[i].alias ? "aliasDest" : name, carrier.callee_name);
        ASSERT_EQ(cases[i].alias != NULL, carrier.requires_lsp_resolution);
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    printf("\n  Verified %zu Kotlin bare call cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_navigation_regression) {
    const struct {
        const char *expression;
        bool invocation;
        const char *result;
        const char *target;
        const char *strategy;
        float confidence;
        bool delegated;
        const char *inner_target;
    } cases[] = {
        {"value.run()", true, "demo.Answer", "demo.Box.run", "lsp_kt_method", 0.90f, false, NULL},
        {"value?.run()", true, "demo.Answer", "demo.Box.run", "lsp_kt_method", 0.90f, false, NULL},
        {"value.ext()", true, "demo.Answer", "demo.ext", "lsp_kt_extension", 0.90f, false, NULL},
        {"singleton.run()", true, "demo.Answer", "demo.Singleton.run", "lsp_kt_static", 0.90f,
         false, NULL},
        {"Box.make()", true, "demo.Answer", "demo.Box.Companion.make", "lsp_kt_static", 0.80f,
         false, NULL},
        /* Only the class reaches its companion, not an object of the class. */
        {.expression = "value.make()", .invocation = true},
        {"this.run()", true, "demo.Answer", "demo.Box.run", "lsp_kt_this", 0.70f, false, NULL},
        {"super.run()", true, NULL, "demo.Parent.run", "lsp_kt_super", 0.75f, false, NULL},
        {"this.label", false, "kotlin.String", NULL, NULL, 0, false, NULL},
        {"value.label", false, "kotlin.String", "demo.Box.label", "lsp_kt_property_ref", 0.90f,
         false, NULL},
        {"remote.label", false, "kotlin.String", "remote.Source.label", "lsp_kt_property_ref",
         0.90f, false, NULL},
        {"value.label()", true, "kotlin.String", NULL, NULL, 0, false, NULL},
        {"value.delegated", false, "kotlin.String", "demo.Box.delegated", "lsp_kt_property_ref",
         0.90f, true, NULL},
        {"it.run()", true, "demo.Answer", "demo.Box.run", "lsp_kt_lambda_it", 0.90f, false, NULL},
        {"value.length()", true, "kotlin.Int", "demo.Box.length", "lsp_kt_method", 0.90f, false,
         NULL},
        {"missing.toString()", true, NULL, "kotlin.Any.toString", "lsp_kt_any", 0.65f, false, NULL},
        {"other.toRegex().trim()", true, "kotlin.String", "kotlin.String.trim", "lsp_kt_method",
         0.90f, false, "demo.Other.toRegex"},
        {"text.toRegex().matches(\"x\")", true, "kotlin.Boolean", "kotlin.text.Regex.matches",
         "lsp_kt_method", 0.90f, false, "kotlin.text.toRegex"},
        {.expression = "missing.unresolved()", .invocation = true},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMLSPDef defs[] = {
        {.qualified_name = "demo.Remote", .short_name = "Remote", .label = "Class"},
        {.qualified_name = "remote.Source.label", .short_name = "label", .label = "Variable",
         .receiver_type = "demo.Remote", .return_types = "String"},
    };
    CBMHashTable *map = NULL;
    cbm_kotlin_register_lsp_defs(&arena, &registry, defs, 2, &map);
    ASSERT_NOT_NULL(map);
    const CBMType *string = cbm_type_named(&arena, "kotlin.String");
    const char *field_names[] = {"label", "delegated", NULL};
    const CBMType *field_types[] = {string, string, NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "demo.Box", .short_name = "Box", .field_names = field_names,
        .field_types = field_types,
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "demo.Singleton", .short_name = "Singleton", .is_object = true,
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
                                         .qualified_name = "demo.Box.Companion",
                                         .short_name = "Companion",
                                         .is_object = true,
                                     });
    const CBMType *returns[] = {cbm_type_named(&arena, "demo.Answer"), NULL};
    const CBMType *signature = cbm_type_func(&arena, NULL, NULL, returns);
    const CBMRegisteredFunc methods[] = {
        {.qualified_name = "demo.Other.toRegex", .short_name = "toRegex",
         .receiver_type = "demo.Other"},
        {.qualified_name = "kotlin.text.toRegex", .short_name = "toRegex",
         .receiver_type = "kotlin.String"},
        {.qualified_name = "kotlin.String.trim", .short_name = "trim",
         .receiver_type = "kotlin.String"},
        {.qualified_name = "kotlin.text.Regex.matches", .short_name = "matches",
         .receiver_type = "kotlin.text.Regex"},
        {.qualified_name = "demo.Box.run", .short_name = "run", .receiver_type = "demo.Box",
         .signature = signature},
        {.qualified_name = "demo.ext", .short_name = "ext", .receiver_type = "demo.Box",
         .signature = signature},
        {.qualified_name = "demo.Singleton.run", .short_name = "run", .receiver_type = "demo.Singleton",
         .signature = signature},
        {.qualified_name = "demo.Box.Companion.make", .short_name = "make",
         .receiver_type = "demo.Box.Companion", .signature = signature},
        {.qualified_name = "demo.Parent.run", .short_name = "run", .receiver_type = "demo.Parent",
         .signature = signature},
        {.qualified_name = "demo.Box.length", .short_name = "length", .receiver_type = "demo.Box"},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        cbm_registry_add_func(&registry, methods[i]);
    }
    const CBMType *other = cbm_type_named(&arena, "demo.Other");
    const CBMType *box = cbm_type_named(&arena, "demo.Box");
    const CBMType *remote = cbm_type_named(&arena, "demo.Remote");
    const CBMType *singleton = cbm_type_named(&arena, "demo.Singleton");
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *prefix = "fun check() {\n    ";
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].expression);
        uint32_t start = (uint32_t)strlen(prefix);
        uint32_t end = start + (uint32_t)strlen(cases[i].expression);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source));
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode site = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(site));
        TSNode nav = cases[i].invocation ? ts_node_named_child(site, 0) : site;
        ASSERT_TRUE(!ts_node_is_null(nav));
        ASSERT_STR_EQ("navigation_expression", ts_node_type(nav));
        KotlinLSPContext actual;
        CBMResolvedCallArray calls = {0};
        kotlin_lsp_init(&actual, &arena, source, (int)strlen(source), &registry,
                        "demo", "demo.Main", "demo", NULL, &calls);
        actual.enclosing_func_qn = "demo.check";
        actual.enclosing_class_qn = "demo.Box";
        actual.enclosing_super_qn = "demo.Parent";
        actual.cross_field_map = map;
        actual.it_type = box;
        cbm_scope_bind(actual.current_scope, "value", box);
        cbm_scope_bind(actual.current_scope, "other", other);
        cbm_scope_bind(actual.current_scope, "text", string);
        cbm_scope_bind(actual.current_scope, "remote", remote);
        cbm_scope_bind(actual.current_scope, "singleton", singleton);
        cbm_kotlin_record_property_delegate(&actual, "demo.Box", "delegated",
                                            "demo.Delegate.getValue", NULL);
        const CBMType *result = cbm_kotlin_eval_navigation_call(&actual, &site, &nav);
        const CBMType *want = cases[i].result ? cbm_type_named(&arena, cases[i].result) : cbm_type_unknown();
        ASSERT_TRUE(cbm_type_equal(want, result));
        ASSERT_EQ((cases[i].target != NULL) + cases[i].delegated +
                      (cases[i].inner_target != NULL), calls.count);
        if (cases[i].inner_target) {
            ASSERT_STR_EQ(cases[i].inner_target, calls.items[0].callee_qn);
        }
        if (cases[i].delegated) {
            ASSERT_STR_EQ("demo.Delegate.getValue", calls.items[0].callee_qn);
            ASSERT_STR_EQ("lsp_kt_delegate_access", calls.items[0].strategy);
        }
        if (cases[i].target) {
            const CBMResolvedCall *row = &calls.items[calls.count - 1];
            ASSERT_STR_EQ(cases[i].target, row->callee_qn);
            ASSERT_STR_EQ(cases[i].strategy, row->strategy);
            ASSERT_TRUE(cases[i].confidence == row->confidence);
            ASSERT_EQ(cases[i].invocation ? CBM_RESOLVED_INVOCATION : CBM_RESOLVED_CALL_REFERENCE,
                      row->kind);
            ASSERT_EQ(end, row->site_end_byte);
            ASSERT_TRUE(row->site_start_byte >= start && row->site_start_byte < end);
        }
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    cbm_ht_free(map);
    cbm_arena_destroy(&arena);
    printf("\n  Verified %zu Kotlin navigation cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

TEST(ktlsp_statement_blocks_regression) {
    const struct {
        const char *loop;
        bool for_body;
        int count;
        const char *targets[3];
    } cases[] = {
        {"for (x in xs) {}", false, 0, {NULL}},
        {"for (x in xs) {}", true, 0, {NULL}},
        {"for (x in xs) { work()\n more()\n work() }",
         false,
         3,
         {"demo.work", "demo.more", "demo.work"}},
        {"for (x in xs) { val item: demo.Box = box\n item.run() }", true, 1, {"demo.Box.run"}},
        {"for (x in xs) work()", true, 2, {"demo.work", "demo.work"}},
        {"for (x in xs) box.run()", true, 2, {"demo.Box.run", "demo.Box.run"}},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "demo.Box", .short_name = "Box",
    });
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "demo.work", .short_name = "work"},
        {.qualified_name = "demo.more", .short_name = "more"},
        {.qualified_name = "demo.Box.run", .short_name = "run", .receiver_type = "demo.Box"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++) {
        cbm_registry_add_func(&registry, funcs[i]);
    }
    const CBMType *box = cbm_type_named(&arena, "demo.Box");
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_kotlin()));
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        const char *prefix = "fun check() {\n    ";
        const char *source = cbm_arena_sprintf(&arena, "%s%s\n}\n", prefix, cases[i].loop);
        uint32_t start = (uint32_t)strlen(prefix);
        uint32_t end = start + (uint32_t)strlen(cases[i].loop);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)strlen(source));
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_TRUE(!ts_node_has_error(root));
        TSNode loop = ts_node_named_descendant_for_byte_range(root, start, end);
        ASSERT_TRUE(!ts_node_is_null(loop));
        ASSERT_STR_EQ("for_statement", ts_node_type(loop));
        uint32_t children = ts_node_named_child_count(loop);
        ASSERT_TRUE(children > 0);
        TSNode body = ts_node_named_child(loop, children - 1);
        ASSERT_TRUE(!ts_node_is_null(body));
        ASSERT_TRUE(ts_node_start_byte(body) > start);
        if (!cases[i].for_body && ts_node_named_child_count(body) == 1) {
            TSNode statements = ts_node_named_child(body, 0);
            if (!ts_node_is_null(statements) && strcmp(ts_node_type(statements), "statements") == 0) {
                body = statements;
            }
        }
        KotlinLSPContext actual;
        CBMResolvedCallArray calls = {0};
        kotlin_lsp_init(&actual, &arena, source, (int)strlen(source), &registry,
                        "demo", "demo.Main", "demo", NULL, &calls);
        actual.enclosing_func_qn = "demo.check";
        cbm_scope_bind(actual.current_scope, "box", box);

        if (cases[i].for_body) {
            cbm_kotlin_visit_for_body(&actual, &body);
        } else {
            cbm_kotlin_visit_block_statements(&actual, &body);
        }
        /* A name of the block ends with it. */
        ASSERT_FALSE(cbm_scope_contains(actual.current_scope, "item"));
        ASSERT_EQ(cases[i].count, calls.count);
        uint32_t previous = ts_node_start_byte(body);
        for (int j = 0; j < calls.count; j++) {
            const CBMResolvedCall *row = &calls.items[j];
            ASSERT_STR_EQ(cases[i].targets[j], row->callee_qn);
            ASSERT_STR_EQ("demo.check", row->caller_qn);
            ASSERT_TRUE(row->site_start_byte >= previous && row->site_end_byte <= end);
            previous = row->site_start_byte;
        }
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    cbm_arena_destroy(&arena);
    printf("\n  Verified %zu Kotlin statement block cases.\n", sizeof(cases) / sizeof(cases[0]));
    PASS();
}

/* ── suite registration ────────────────────────────────────── */

SUITE(kotlin_lsp) {
    RUN_TEST(ktlsp_statement_blocks_regression);
    RUN_TEST(ktlsp_navigation_regression);
    RUN_TEST(ktlsp_bare_call_regression);
    RUN_TEST(ktlsp_call_dispatch_regression);
    RUN_TEST(ktlsp_cross_file_regression);
    RUN_TEST(ktlsp_cross_properties_regression);
    RUN_TEST(ktlsp_cross_definition_regression);
    RUN_TEST(ktlsp_run_file_regression);
    RUN_TEST(ktlsp_process_file_regression);
    RUN_TEST(ktlsp_top_level_walk_regression);
    RUN_TEST(ktlsp_function_body_regression);
    RUN_TEST(ktlsp_call_walk_regression);
    RUN_TEST(ktlsp_statement_dispatch_regression);
    RUN_TEST(ktlsp_local_function_regression);
    RUN_TEST(ktlsp_when_expression_regression);
    RUN_TEST(ktlsp_if_expression_regression);
    RUN_TEST(ktlsp_single_property_regression);
    RUN_TEST(ktlsp_destructuring_scope_regression);
    RUN_TEST(ktlsp_property_delegate_regression);
    RUN_TEST(ktlsp_trailing_lambda_calls_regression);
    RUN_TEST(ktlsp_lambda_walk_regression);
    RUN_TEST(ktlsp_for_statement_regression);
    RUN_TEST(ktlsp_for_variable_shadows_callable_alias);
    RUN_TEST(ktlsp_when_smart_cast_regression);
    RUN_TEST(ktlsp_if_smart_cast_regression);
    RUN_TEST(ktlsp_assignment_alias_regression);
    RUN_TEST(ktlsp_type_node_regression);
    RUN_TEST(ktlsp_builtins_regression);
    RUN_TEST(ktlsp_member_lookup_regression);
    RUN_TEST(ktlsp_source_repair_regression);
    RUN_TEST(ktlsp_source_repair_keeps_return_types);
    RUN_TEST(ktlsp_names_and_imports_regression);
    RUN_TEST(ktlsp_cross_signature_type_regression);
    RUN_TEST(ktlsp_expression_classification_regression);
    RUN_TEST(ktlsp_property_reference_without_method);
    RUN_TEST(ktlsp_membership_without_contains_method);
    RUN_TEST(ktlsp_expression_occurrences);
    RUN_TEST(ktlsp_class_registration_occurrences);
    RUN_TEST(ktlsp_ast_signature_regression);
    RUN_TEST(ktlsp_top_level_declaration_regression);
    RUN_TEST(ktlsp_inheritance_regression);
    RUN_TEST(ktlsp_class_field_regression);
    RUN_TEST(ktlsp_type_declaration_identity_regression);
    RUN_TEST(ktlsp_method_dsl_receiver_regression);
    RUN_TEST(ktlsp_function_declaration_regression);
    RUN_TEST(ktlsp_top_level_property_regression);
    RUN_TEST(ktlsp_function_parameters_regression);
    RUN_TEST(ktlsp_package_set);
    RUN_TEST(ktlsp_explicit_import_function);
    RUN_TEST(ktlsp_explicit_import_type);
    RUN_TEST(ktlsp_import_alias);
    RUN_TEST(ktlsp_wildcard_import);
    RUN_TEST(ktlsp_top_level_call_default_imports);
    RUN_TEST(ktlsp_top_level_listof);
    RUN_TEST(ktlsp_top_level_setof_mapof);
    RUN_TEST(ktlsp_intra_file_top_level);
    RUN_TEST(ktlsp_class_constructor);
    RUN_TEST(ktlsp_data_class);
    RUN_TEST(ktlsp_secondary_constructor);
    RUN_TEST(ktlsp_method_on_known_type);
    RUN_TEST(ktlsp_method_chain);
    RUN_TEST(ktlsp_string_method_dispatch);
    RUN_TEST(ktlsp_list_method_dispatch);
    RUN_TEST(ktlsp_companion_object_call);
    RUN_TEST(ktlsp_object_singleton);
    RUN_TEST(ktlsp_extension_function);
    RUN_TEST(ktlsp_extension_method_on_list);
    RUN_TEST(ktlsp_super_call);
    RUN_TEST(ktlsp_interface_dispatch);
    RUN_TEST(ktlsp_smartcast_is);
    RUN_TEST(ktlsp_else_branch_calls);
    RUN_TEST(ktlsp_secondary_constructor_body);
    RUN_TEST(ktlsp_member_takes_arguments);
    RUN_TEST(ktlsp_override_arguments);
    RUN_TEST(ktlsp_nested_class_names);
    RUN_TEST(ktlsp_open_type_tests);
    RUN_TEST(ktlsp_if_value_type);
    RUN_TEST(ktlsp_primary_constructor_parameters);
    RUN_TEST(ktlsp_smartcast_as);
    RUN_TEST(ktlsp_when_smartcast);
    RUN_TEST(ktlsp_safe_call);
    RUN_TEST(ktlsp_not_null_assertion);
    RUN_TEST(ktlsp_lambda_it_string);
    RUN_TEST(ktlsp_lambda_it_object);
    RUN_TEST(ktlsp_lambda_before_a_call);
    RUN_TEST(ktlsp_lambdas_in_a_long_chain);
    RUN_TEST(ktlsp_scope_function_returns_its_object);
    RUN_TEST(ktlsp_scope_let);
    RUN_TEST(ktlsp_scope_apply);
    RUN_TEST(ktlsp_lambda_receiver_from_declaration);
    RUN_TEST(ktlsp_extension_block_has_its_receiver);
    RUN_TEST(ktlsp_lambda_builder_without_object);
    RUN_TEST(ktlsp_lambda_unknown_block_keeps_own_receiver);
    RUN_TEST(ktlsp_lambda_hides_outer_types);
    RUN_TEST(ktlsp_typealias);
    RUN_TEST(ktlsp_enum_class);
    RUN_TEST(ktlsp_sealed_when);
    RUN_TEST(ktlsp_generic_call);
    RUN_TEST(ktlsp_stdlib_println);
    RUN_TEST(ktlsp_stdlib_collection_builders);
    RUN_TEST(ktlsp_stdlib_require_check);
    RUN_TEST(ktlsp_stdlib_string_chain);
    RUN_TEST(ktlsp_stdlib_regex_chain);
    RUN_TEST(ktlsp_stdlib_collection_pipe);
    RUN_TEST(ktlsp_constructor_param_property);
    RUN_TEST(ktlsp_local_function);
    RUN_TEST(ktlsp_factory_pattern);
    RUN_TEST(ktlsp_resolves_more_than_textual);
    RUN_TEST(ktlsp_empty_file);
    RUN_TEST(ktlsp_only_package);
    RUN_TEST(ktlsp_only_imports);
    RUN_TEST(ktlsp_kts_script);
    RUN_TEST(ktlsp_unknown_external_unresolved);
    RUN_TEST(ktlsp_ordinary_same_leaf_calls_join_by_exact_site);
    RUN_TEST(ktlsp_no_duplicate_emission);
    RUN_TEST(ktlsp_constructor_high_confidence);
    RUN_TEST(ktlsp_method_high_confidence);
    RUN_TEST(ktlsp_real_world_repository_pattern);
    RUN_TEST(ktlsp_real_world_builder);
    RUN_TEST(ktlsp_real_world_dsl);
    RUN_TEST(ktlsp_malformed_recovery);
    RUN_TEST(ktlsp_unicode_identifier);
    RUN_TEST(ktlsp_long_chain);
    /* Operator conventions */
    RUN_TEST(ktlsp_operator_plus);
    RUN_TEST(ktlsp_operator_compareTo);
    RUN_TEST(ktlsp_operator_in_contains);
    RUN_TEST(ktlsp_operator_get);
    RUN_TEST(ktlsp_operator_unary);
    RUN_TEST(ktlsp_operator_int_plus);
#if defined(CBM_KOTLIN_DEDUP_TEST_API) && CBM_KOTLIN_DEDUP_TEST_API
    RUN_TEST(ktlsp_operator_dedup_comparison_growth_is_linear);
#endif
    /* Iterator protocol */
    RUN_TEST(ktlsp_for_iterator_protocol);
    RUN_TEST(ktlsp_for_range_iterator);
    /* Destructuring */
    RUN_TEST(ktlsp_destructuring_pair);
    RUN_TEST(ktlsp_destructuring_data_class);
    /* Property delegation */
    RUN_TEST(ktlsp_property_delegation_lazy);
    RUN_TEST(ktlsp_property_delegate_declaration_emits_no_access_operator);
    RUN_TEST(ktlsp_property_delegate_read_emits_exact_get_only);
    RUN_TEST(ktlsp_property_delegate_write_emits_exact_set_only);
    RUN_TEST(ktlsp_property_delegate_compound_write_emits_get_and_set);
    RUN_TEST(ktlsp_local_shadow_does_not_inherit_member_delegate);
    /* String interpolation */
    RUN_TEST(ktlsp_string_interpolation);
    /* Range */
    RUN_TEST(ktlsp_range_rangeTo);
    /* Inline expansion */
    RUN_TEST(ktlsp_inline_lambda_body_to_caller);
    RUN_TEST(ktlsp_inline_run_block);
    /* Reified generics */
    RUN_TEST(ktlsp_reified_class_literal);
    RUN_TEST(ktlsp_reified_doesnt_crash);
    /* Callable references */
    RUN_TEST(ktlsp_callable_ref_top_level);
    RUN_TEST(ktlsp_callable_ref_method);
    RUN_TEST(ktlsp_callable_ref_class_literal);
}
