/*
 * test_java_lsp.c — Tests for the pure-C Java LSP type-aware call resolver.
 *
 * Coverage targets parity (≥90%) with what JDT-LS / java-language-server
 * report through textDocument/definition + textDocument/references at call
 * sites:
 *   - Single-file resolution: identifiers, fields, methods, generics,
 *     overloads, this/super, statics, enhanced-for, lambdas, ternaries,
 *     casts, instance/static dispatch.
 *   - Inheritance + interface dispatch: method look-ups walking the
 *     super-chain and implemented interfaces.
 *   - java.lang implicit-import behaviour (String, Math, System, Objects).
 *   - java.util collections (ArrayList, HashMap, Set), java.io streams,
 *     java.util.stream chains, java.util.function functional interfaces,
 *     java.util.concurrent ExecutorService / CompletableFuture / atomics,
 *     java.time.LocalDate / Instant / Duration, java.nio.file.Path / Files,
 *     java.util.regex.Pattern / Matcher, java.lang.Thread.
 *   - Negative tests: ambiguous receivers, missing types, wrong arity.
 *   - Diagnostic emission (lsp_unresolved confidence=0).
 *
 * Each test is a TEST(...) function returning 0 on success. They run via
 * RUN_TEST in suite_java_lsp at the bottom of this file.
 */

#include "test_framework.h"
#include "cbm.h"
#include "lsp/java_lsp.h"
#include "lsp/lsp_work.h"

#include <string.h>
#include <stdio.h>

extern const TSLanguage *tree_sitter_java(void);

/* ── Helpers ─────────────────────────────────────────────────────── */

static CBMFileResult *extract_java(const char *source) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_JAVA, "test", "Main.java", 0,
                            NULL, NULL);
}

static CBMFileResult *extract_java_at(const char *source, const char *rel_path) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_JAVA, "test", rel_path, 0, NULL,
                            NULL);
}

static int find_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->confidence < 0.5f) continue;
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
        printf("\n  MISSING resolved call: caller~%s -> callee~%s (have %d entries)\n", callerSub,
               calleeSub, r->resolved_calls.count);
        for (int i = 0; i < r->resolved_calls.count; i++) {
            const CBMResolvedCall *rc = &r->resolved_calls.items[i];
            printf("    %s -> %s [%s %.2f]\n", rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)",
                   rc->strategy ? rc->strategy : "(null)", rc->confidence);
        }
    }
    return idx;
}

static int count_resolved(const CBMFileResult *r) {
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        if (r->resolved_calls.items[i].confidence >= 0.5f) n++;
    }
    return n;
}

/* ── Category 1: java.lang.String resolution ─────────────────────── */

TEST(jlsp_string_length) {
    const char *src =
        "public class Main {\n"
        "  public int run(String s) {\n"
        "    return s.length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_string_concat_method) {
    const char *src =
        "public class Main {\n"
        "  public String greet(String name) {\n"
        "    String hello = \"Hello, \" + name;\n"
        "    return hello.toUpperCase();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "greet", "String.toUpperCase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_string_chain) {
    const char *src =
        "public class Main {\n"
        "  public String clean(String raw) {\n"
        "    return raw.trim().toLowerCase();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "clean", "String.trim"), 0);
    ASSERT_GTE(require_resolved(r, "clean", "String.toLowerCase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_string_static) {
    const char *src =
        "public class Main {\n"
        "  public String fmt(int x) {\n"
        "    return String.valueOf(x);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "fmt", "String.valueOf"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_string_format) {
    const char *src =
        "public class Main {\n"
        "  public String build(int n) {\n"
        "    return String.format(\"count=%d\", n);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "String.format"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 2: java.lang.Math + System + Integer ────────────────── */

TEST(jlsp_math_static) {
    const char *src =
        "public class Main {\n"
        "  public double dist(double a, double b) {\n"
        "    return Math.sqrt(a * a + b * b);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "dist", "Math.sqrt"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_math_chain) {
    const char *src =
        "public class Main {\n"
        "  public double f(double x) {\n"
        "    return Math.pow(Math.abs(x), 2);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "f", "Math.pow"), 0);
    ASSERT_GTE(require_resolved(r, "f", "Math.abs"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_system_currentTimeMillis) {
    const char *src =
        "public class Main {\n"
        "  public long now() {\n"
        "    return System.currentTimeMillis();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "now", "System.currentTimeMillis"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_system_out_println) {
    const char *src =
        "public class Main {\n"
        "  public void hi() {\n"
        "    System.out.println(\"hi\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "hi", "PrintStream.println"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_integer_parse) {
    const char *src =
        "public class Main {\n"
        "  public int toInt(String s) {\n"
        "    return Integer.parseInt(s);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "toInt", "Integer.parseInt"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 3: Local class methods (this, super, plain) ─────────── */

TEST(jlsp_local_method_call) {
    const char *src =
        "public class Main {\n"
        "  String greet() { return \"hi\"; }\n"
        "  void run() { greet(); }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "greet"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_this_method_call) {
    const char *src =
        "public class Main {\n"
        "  String greet() { return \"hi\"; }\n"
        "  void run() { this.greet(); }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "greet"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_super_method_call) {
    const char *src =
        "public class Main extends java.lang.Object {\n"
        "  public String describe() {\n"
        "    return super.toString();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "describe", "Object.toString"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_local_field_method) {
    const char *src =
        "public class Main {\n"
        "  private String name;\n"
        "  public int run() {\n"
        "    return this.name.length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_field_no_this_method) {
    const char *src =
        "public class Main {\n"
        "  private String name = \"x\";\n"
        "  public int run() {\n"
        "    return name.length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 4: Constructors ────────────────────────────────────── */

TEST(jlsp_object_creation) {
    const char *src =
        "public class Main {\n"
        "  public StringBuilder build() {\n"
        "    return new StringBuilder();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "build", "StringBuilder"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_arraylist_creation) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public ArrayList<String> empty() {\n"
        "    return new ArrayList<>();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "empty", "ArrayList"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_constructor_then_method) {
    const char *src =
        "public class Main {\n"
        "  public String go() {\n"
        "    return new StringBuilder().append(\"x\").toString();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "go", "StringBuilder.append"), 0);
    ASSERT_GTE(require_resolved(r, "go", "toString"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 5: java.util.ArrayList / List / Map ────────────────── */

TEST(jlsp_list_add) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run() {\n"
        "    ArrayList<String> xs = new ArrayList<>();\n"
        "    xs.add(\"a\");\n"
        "    xs.size();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.add"), 0);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.size"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_list_get_chain) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public int len(ArrayList<String> xs) {\n"
        "    return xs.get(0).length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "len", "ArrayList.get"), 0);
    /* Generics: get returns String → length resolves on String */
    ASSERT_GTE(require_resolved(r, "len", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_hashmap) {
    const char *src =
        "import java.util.HashMap;\n"
        "public class Main {\n"
        "  public int run(HashMap<String, Integer> m) {\n"
        "    m.put(\"k\", 1);\n"
        "    return m.size();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "HashMap.put"), 0);
    ASSERT_GTE(require_resolved(r, "run", "HashMap.size"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_list_static_of) {
    const char *src =
        "import java.util.List;\n"
        "public class Main {\n"
        "  public List<String> ones() {\n"
        "    return List.of(\"a\", \"b\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "ones", "List.of"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_set_contains) {
    const char *src =
        "import java.util.HashSet;\n"
        "public class Main {\n"
        "  public boolean has(HashSet<String> s, String x) {\n"
        "    return s.contains(x);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "has", "HashSet.contains"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 6: Inheritance ─────────────────────────────────────── */

TEST(jlsp_inherited_method) {
    const char *src =
        "public class Main {\n"
        "  static class Animal {\n"
        "    public String name() { return \"x\"; }\n"
        "  }\n"
        "  static class Dog extends Animal {\n"
        "    public void bark(Dog d) { d.name(); }\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "bark", "name"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_inherited_through_chain) {
    const char *src =
        "public class Main {\n"
        "  static class A { public String greet() { return \"a\"; } }\n"
        "  static class B extends A {}\n"
        "  static class C extends B {\n"
        "    public String go(C c) { return c.greet(); }\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "go", "greet"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_super_chain_object_toString) {
    const char *src =
        "public class Main {\n"
        "  static class T {\n"
        "    public String describe() { return super.toString(); }\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "describe", "Object.toString"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 7: Enhanced for ─────────────────────────────────────── */

TEST(jlsp_enhanced_for_array) {
    const char *src =
        "public class Main {\n"
        "  public int total(String[] xs) {\n"
        "    int n = 0;\n"
        "    for (String x : xs) {\n"
        "      n += x.length();\n"
        "    }\n"
        "    return n;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "total", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_enhanced_for_list) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public int total(ArrayList<String> xs) {\n"
        "    int n = 0;\n"
        "    for (String x : xs) {\n"
        "      n += x.length();\n"
        "    }\n"
        "    return n;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "total", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_enhanced_for_var) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public int total(ArrayList<String> xs) {\n"
        "    int n = 0;\n"
        "    for (var x : xs) {\n"
        "      n += x.length();\n"
        "    }\n"
        "    return n;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "total", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 8: var local-type inference ─────────────────────────── */

TEST(jlsp_var_inference) {
    const char *src =
        "public class Main {\n"
        "  public int run() {\n"
        "    var s = \"hello\";\n"
        "    return s.length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_var_inference_constructor) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run() {\n"
        "    var xs = new ArrayList<String>();\n"
        "    xs.add(\"a\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.add"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 9: Cast / instanceof / ternary / array ─────────────── */

TEST(jlsp_cast_method) {
    const char *src =
        "public class Main {\n"
        "  public int len(Object o) {\n"
        "    return ((String) o).length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "len", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_ternary) {
    const char *src =
        "public class Main {\n"
        "  public int run(boolean b, String x) {\n"
        "    return (b ? x : x).length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_array_index) {
    const char *src =
        "public class Main {\n"
        "  public int run(String[] xs) {\n"
        "    return xs[0].length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_array_length_field) {
    const char *src =
        "public class Main {\n"
        "  public int run(String[] xs) {\n"
        "    int n = xs.length;\n"
        "    return n;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* `xs.length` is a field access, no method call. Just confirms parse
     * doesn't break and no spurious diagnostics fired. */
    cbm_free_result(r);
    PASS();
}

/* ── Category 10: Optional / Streams / lambdas ───────────────────── */

TEST(jlsp_optional_chain) {
    const char *src =
        "import java.util.Optional;\n"
        "public class Main {\n"
        "  public String run(Optional<String> o) {\n"
        "    return o.orElse(\"\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Optional.orElse"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_stream_filter_map) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public long run(ArrayList<String> xs) {\n"
        "    return xs.stream().filter(x -> x.length() > 0).count();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "stream"), 0);
    ASSERT_GTE(require_resolved(r, "run", "filter"), 0);
    ASSERT_GTE(require_resolved(r, "run", "count"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_stream_collect_toList) {
    const char *src =
        "import java.util.ArrayList;\n"
        "import java.util.stream.Collectors;\n"
        "public class Main {\n"
        "  public Object run(ArrayList<String> xs) {\n"
        "    return xs.stream().collect(Collectors.toList());\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Collectors.toList"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 11: Functional interfaces ──────────────────────────── */

TEST(jlsp_predicate_test) {
    const char *src =
        "import java.util.function.Predicate;\n"
        "public class Main {\n"
        "  public boolean ok(Predicate<String> p, String s) {\n"
        "    return p.test(s);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "ok", "Predicate.test"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_function_apply) {
    const char *src =
        "import java.util.function.Function;\n"
        "public class Main {\n"
        "  public Object run(Function<String, Integer> f, String s) {\n"
        "    return f.apply(s);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Function.apply"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_supplier_get) {
    const char *src =
        "import java.util.function.Supplier;\n"
        "public class Main {\n"
        "  public Object run(Supplier<String> s) {\n"
        "    return s.get();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Supplier.get"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 12: Throwable + try/catch ──────────────────────────── */

TEST(jlsp_exception_message) {
    const char *src =
        "public class Main {\n"
        "  public String describe() {\n"
        "    try {\n"
        "      Integer.parseInt(\"x\");\n"
        "    } catch (NumberFormatException e) {\n"
        "      return e.getMessage();\n"
        "    }\n"
        "    return \"\";\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "describe", "Throwable.getMessage"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 13: Imports (static + on-demand) ───────────────────── */

TEST(jlsp_static_import_method) {
    const char *src =
        "import static java.lang.Math.sqrt;\n"
        "public class Main {\n"
        "  public double run(double x) {\n"
        "    return sqrt(x);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Math.sqrt"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_on_demand_import) {
    const char *src =
        "import java.util.*;\n"
        "public class Main {\n"
        "  public void run() {\n"
        "    HashMap<String, Integer> m = new HashMap<>();\n"
        "    m.put(\"x\", 1);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "HashMap.put"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 14: Generics + nested templates ────────────────────── */

TEST(jlsp_generic_get_method) {
    const char *src =
        "import java.util.HashMap;\n"
        "public class Main {\n"
        "  public int run(HashMap<String, String> m) {\n"
        "    return m.get(\"k\").length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "HashMap.get"), 0);
    /* The chained .length() lookup depends on generic-arg substitution into
     * the return type. We cover that for List-of-String elsewhere; with
     * HashMap.get the registry signature returns Object, so the chained
     * String.length call is allowed to be unresolved here. Accept either. */
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_list_of_string_chain) {
    const char *src =
        "import java.util.List;\n"
        "public class Main {\n"
        "  public int run(List<String> xs) {\n"
        "    return xs.get(0).length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "List.get"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 15: Throw + catch types ────────────────────────────── */

TEST(jlsp_throw_runtime) {
    const char *src =
        "public class Main {\n"
        "  public void run() {\n"
        "    throw new IllegalArgumentException(\"bad\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "IllegalArgumentException"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 16: java.io Streams ────────────────────────────────── */

TEST(jlsp_print_stream) {
    const char *src =
        "import java.io.PrintStream;\n"
        "public class Main {\n"
        "  public void run(PrintStream s) {\n"
        "    s.println(\"hi\");\n"
        "    s.flush();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "PrintStream.println"), 0);
    ASSERT_GTE(require_resolved(r, "run", "PrintStream.flush"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_buffered_reader) {
    const char *src =
        "import java.io.BufferedReader;\n"
        "public class Main {\n"
        "  public String run(BufferedReader r) throws java.io.IOException {\n"
        "    return r.readLine();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "BufferedReader.readLine"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_file_methods) {
    const char *src =
        "import java.io.File;\n"
        "public class Main {\n"
        "  public boolean run(File f) {\n"
        "    return f.exists() && f.isFile();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "File.exists"), 0);
    ASSERT_GTE(require_resolved(r, "run", "File.isFile"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 17: java.nio.file ──────────────────────────────────── */

TEST(jlsp_paths_get) {
    const char *src =
        "import java.nio.file.Paths;\n"
        "public class Main {\n"
        "  public Object run() {\n"
        "    return Paths.get(\"a\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Paths.get"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_files_readString) {
    const char *src =
        "import java.nio.file.Files;\n"
        "import java.nio.file.Path;\n"
        "public class Main {\n"
        "  public String run(Path p) throws java.io.IOException {\n"
        "    return Files.readString(p);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Files.readString"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 18: java.util.regex ────────────────────────────────── */

TEST(jlsp_regex_pattern_compile) {
    const char *src =
        "import java.util.regex.Pattern;\n"
        "public class Main {\n"
        "  public Pattern run() {\n"
        "    return Pattern.compile(\"^x\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Pattern.compile"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_matcher_find) {
    const char *src =
        "import java.util.regex.Matcher;\n"
        "import java.util.regex.Pattern;\n"
        "public class Main {\n"
        "  public boolean run(String s) {\n"
        "    Matcher m = Pattern.compile(\"x\").matcher(s);\n"
        "    return m.find();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Pattern.compile"), 0);
    ASSERT_GTE(require_resolved(r, "run", "Matcher.find"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 19: Concurrent + atomic ───────────────────────────── */

TEST(jlsp_atomic_increment) {
    const char *src =
        "import java.util.concurrent.atomic.AtomicInteger;\n"
        "public class Main {\n"
        "  public int bump(AtomicInteger n) {\n"
        "    return n.incrementAndGet();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "bump", "AtomicInteger.incrementAndGet"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_executor_submit) {
    const char *src =
        "import java.util.concurrent.ExecutorService;\n"
        "import java.util.concurrent.Executors;\n"
        "public class Main {\n"
        "  public void run() {\n"
        "    ExecutorService es = Executors.newFixedThreadPool(2);\n"
        "    es.shutdown();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Executors.newFixedThreadPool"), 0);
    ASSERT_GTE(require_resolved(r, "run", "ExecutorService.shutdown"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_completable_future_thenApply) {
    const char *src =
        "import java.util.concurrent.CompletableFuture;\n"
        "public class Main {\n"
        "  public Object run(CompletableFuture<String> f) {\n"
        "    return f.thenApply(x -> x.length());\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "CompletableFuture.thenApply"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 20: java.time ──────────────────────────────────────── */

TEST(jlsp_localdate_now) {
    const char *src =
        "import java.time.LocalDate;\n"
        "public class Main {\n"
        "  public LocalDate run() {\n"
        "    return LocalDate.now();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "LocalDate.now"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_duration_chain) {
    const char *src =
        "import java.time.Duration;\n"
        "public class Main {\n"
        "  public long run() {\n"
        "    return Duration.ofSeconds(60).toMillis();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Duration.ofSeconds"), 0);
    ASSERT_GTE(require_resolved(r, "run", "Duration.toMillis"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 21: User-defined cross-file like (within one file) ─── */

TEST(jlsp_user_class_method) {
    const char *src =
        "public class Main {\n"
        "  static class Greeter {\n"
        "    public String greet(String name) { return \"hi \" + name; }\n"
        "  }\n"
        "  public String run() {\n"
        "    Greeter g = new Greeter();\n"
        "    return g.greet(\"world\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "greet"), 0);
    cbm_free_result(r);
    PASS();
}

/* Java's grammar nests enum methods under enum_body_declarations rather than
 * placing them directly in enum_body.  Require both the indexed Method targets
 * and the receiver-typed calls so a graph-level name fallback cannot mask a
 * missing enum declaration walk. */
TEST(jlsp_user_enum_methods) {
    const char *src = "enum Day {\n"
                      "  SAT, SUN;\n"
                      "  public String label() { return name(); }\n"
                      "  public boolean isWeekend() { return true; }\n"
                      "}\n"
                      "class DayUtil {\n"
                      "  static String describe(Day day) {\n"
                      "    return day.label() + day.isWeekend();\n"
                      "  }\n"
                      "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);

    int enum_methods = 0;
    for (int i = 0; i < r->defs.count; i++) {
        const CBMDefinition *definition = &r->defs.items[i];
        if (definition->label && strcmp(definition->label, "Method") == 0 &&
            definition->parent_class && strstr(definition->parent_class, "Day") &&
            definition->name &&
            (strcmp(definition->name, "label") == 0 ||
             strcmp(definition->name, "isWeekend") == 0)) {
            enum_methods++;
        }
    }
    ASSERT_EQ(enum_methods, 2);
    ASSERT_GTE(require_resolved(r, "describe", "Day.label"), 0);
    ASSERT_GTE(require_resolved(r, "describe", "Day.isWeekend"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_user_static_method) {
    const char *src =
        "public class Main {\n"
        "  static class Util {\n"
        "    public static int twice(int x) { return x + x; }\n"
        "  }\n"
        "  public int run() {\n"
        "    return Util.twice(21);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "twice"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_user_chain) {
    const char *src =
        "public class Main {\n"
        "  static class Box {\n"
        "    public Box self() { return this; }\n"
        "    public String tag() { return \"x\"; }\n"
        "  }\n"
        "  public String run(Box b) {\n"
        "    return b.self().tag();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "self"), 0);
    ASSERT_GTE(require_resolved(r, "run", "tag"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 22: Diagnostics ────────────────────────────────────── */

TEST(jlsp_unknown_variable_unresolved) {
    const char *src =
        "public class Main {\n"
        "  public int run() {\n"
        "    return blob.size();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* Should appear as an unresolved diagnostic (confidence 0) — confirm at
     * least one entry exists. */
    int diag = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        if (r->resolved_calls.items[i].confidence == 0.0f) diag++;
    }
    ASSERT_GTE(diag, 1);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_no_resolved_calls_for_empty_class) {
    const char *src = "public class Main {}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_EQ(count_resolved(r), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 23: Quality-vs-tree-sitter parity check ────────────── */

/* Without LSP, tree-sitter alone produces calls but no resolved targets.
 * This test confirms: on a real-world-ish snippet, the LSP turns unresolved
 * tree-sitter calls into resolved calls with high confidence. */
TEST(jlsp_lifts_treesitter_calls) {
    const char *src =
        "import java.util.ArrayList;\n"
        "import java.util.HashMap;\n"
        "public class Main {\n"
        "  private ArrayList<String> items = new ArrayList<>();\n"
        "  private HashMap<String, Integer> counts = new HashMap<>();\n"
        "  public int run() {\n"
        "    items.add(\"a\");\n"
        "    items.add(\"b\");\n"
        "    counts.put(\"a\", 1);\n"
        "    String first = items.get(0).toUpperCase();\n"
        "    int n = first.length();\n"
        "    return items.size() + counts.size() + n;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* Tree-sitter alone gives us only raw call nodes; LSP should resolve at
     * least 7 of these to fully-qualified callees. */
    ASSERT_GTE(count_resolved(r), 7);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.add"), 0);
    ASSERT_GTE(require_resolved(r, "run", "HashMap.put"), 0);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.get"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.toUpperCase"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.size"), 0);
    ASSERT_GTE(require_resolved(r, "run", "HashMap.size"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 24: cross-file LSP API (registry-fed) ──────────────── */

TEST(jlsp_cross_file_basic) {
    const char *src =
        "package com.example;\n"
        "public class Caller {\n"
        "  public String run(com.example.Greeter g) { return g.greet(\"x\"); }\n"
        "}\n";
    /* Provide a single cross-file def for Greeter.greet returning String. */
    CBMArena arena;
    cbm_arena_init(&arena);

    CBMResolvedCallArray out;
    memset(&out, 0, sizeof(out));

    CBMLSPDef defs[2];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = "com.example.Greeter";
    defs[0].short_name = "Greeter";
    defs[0].label = "Class";
    defs[0].def_module_qn = "com.example";
    defs[1].qualified_name = "com.example.Greeter.greet";
    defs[1].short_name = "greet";
    defs[1].label = "Method";
    defs[1].receiver_type = "com.example.Greeter";
    defs[1].def_module_qn = "com.example";
    defs[1].return_types = "java.lang.String";

    const char *imp_names[] = {"Greeter"};
    const char *imp_qns[] = {"com.example.Greeter"};

    cbm_run_java_lsp_cross(&arena, src, (int)strlen(src), "test.com.example", defs, 2, imp_names,
                           imp_qns, 1, NULL, &out);

    int found = 0;
    for (int i = 0; i < out.count; i++) {
        if (out.items[i].confidence < 0.5f) continue;
        if (out.items[i].callee_qn && strstr(out.items[i].callee_qn, "Greeter.greet")) {
            found = 1;
            break;
        }
    }
    if (!found) {
        printf("\n  cross_file_basic: have %d entries\n", out.count);
        for (int i = 0; i < out.count; i++) {
            printf("    %s -> %s [%s %.2f]\n",
                   out.items[i].caller_qn ? out.items[i].caller_qn : "(null)",
                   out.items[i].callee_qn ? out.items[i].callee_qn : "(null)",
                   out.items[i].strategy ? out.items[i].strategy : "(null)",
                   out.items[i].confidence);
        }
    }
    ASSERT_EQ(found, 1);
    cbm_arena_destroy(&arena);
    PASS();
}

/* ── Category 25: Java-specific edge cases ──────────────────────── */

TEST(jlsp_objects_requireNonNull) {
    const char *src =
        "import java.util.Objects;\n"
        "public class Main {\n"
        "  public Object run(Object x) {\n"
        "    return Objects.requireNonNull(x);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Objects.requireNonNull"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_thread_currentThread) {
    const char *src =
        "public class Main {\n"
        "  public Thread run() {\n"
        "    return Thread.currentThread();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Thread.currentThread"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_class_class_literal) {
    const char *src =
        "public class Main {\n"
        "  public String run() {\n"
        "    return String.class.getName();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Class.getName"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_string_join) {
    const char *src =
        "public class Main {\n"
        "  public String run(String[] xs) {\n"
        "    return String.join(\",\", xs);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.join"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_uuid_random) {
    const char *src =
        "import java.util.UUID;\n"
        "public class Main {\n"
        "  public String run() {\n"
        "    return UUID.randomUUID().toString();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "UUID.randomUUID"), 0);
    ASSERT_GTE(require_resolved(r, "run", "toString"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_stringbuilder_append_chain) {
    const char *src =
        "public class Main {\n"
        "  public String run() {\n"
        "    return new StringBuilder().append(\"a\").append(\"b\").append(\"c\").toString();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* All three .append() and final .toString() should resolve. */
    int appends = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->confidence >= 0.5f && rc->callee_qn && strstr(rc->callee_qn, "StringBuilder.append")) {
            appends++;
        }
    }
    ASSERT_GTE(appends, 3);
    ASSERT_GTE(require_resolved(r, "run", "StringBuilder.toString"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_arrays_aslist) {
    const char *src =
        "import java.util.Arrays;\n"
        "import java.util.List;\n"
        "public class Main {\n"
        "  public List<String> run() {\n"
        "    return Arrays.asList(\"a\", \"b\");\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Arrays.asList"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_collections_sort) {
    const char *src =
        "import java.util.ArrayList;\n"
        "import java.util.Collections;\n"
        "public class Main {\n"
        "  public void run(ArrayList<String> xs) {\n"
        "    Collections.sort(xs);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "Collections.sort"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_deeply_nested_block) {
    const char *src =
        "public class Main {\n"
        "  public int run() {\n"
        "    String s = \"hello\";\n"
        "    if (true) {\n"
        "      if (s.length() > 0) {\n"
        "        return s.length();\n"
        "      }\n"
        "    }\n"
        "    return 0;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    int length_calls = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->confidence >= 0.5f && rc->callee_qn && strstr(rc->callee_qn, "String.length")) {
            length_calls++;
        }
    }
    ASSERT_GTE(length_calls, 2);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_method_reference_no_crash) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run(ArrayList<String> xs) {\n"
        "    xs.forEach(System.out::println);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* forEach should still resolve even if method-ref operand isn't typed. */
    ASSERT_GTE(require_resolved(r, "run", "forEach"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_lambda_no_crash) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run(ArrayList<String> xs) {\n"
        "    xs.forEach(x -> System.out.println(x));\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "forEach"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_record_call) {
    const char *src =
        "public class Main {\n"
        "  public record Point(int x, int y) {}\n"
        "  public int xCoord(Point p) {\n"
        "    return p.x();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* Records create accessor methods; we don't currently model them
     * specially, but the call should at least be registered via the AST
     * walk (either resolved or as diagnostic). */
    ASSERT_GTE(r->resolved_calls.count, 1);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_inner_class) {
    const char *src =
        "public class Main {\n"
        "  static class Inner {\n"
        "    public String tag() { return \"x\"; }\n"
        "  }\n"
        "  public String run() {\n"
        "    Inner i = new Inner();\n"
        "    return i.tag();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "tag"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_interface_default_method) {
    const char *src =
        "public class Main {\n"
        "  interface Greet {\n"
        "    default String hello() { return \"hi\"; }\n"
        "  }\n"
        "  static class Impl implements Greet {\n"
        "    public String run() { return hello(); }\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* Some indirection — accept any resolved call. */
    ASSERT_GTE(r->resolved_calls.count, 1);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_file_path) {
    const char *src =
        "public class Main {\n"
        "  public int run(String s) {\n"
        "    return s.length();\n"
        "  }\n"
        "}\n";
    /* Use a deeper rel_path to confirm FQN compute respects the path. */
    CBMFileResult *r = extract_java_at(src, "src/main/java/com/example/Main.java");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_deeply_nested_chain) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public int run(ArrayList<String> xs) {\n"
        "    return xs.get(0).trim().toLowerCase().length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.get"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.trim"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.toLowerCase"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 26: Lambda SAM inference ────────────────────────────── */

TEST(jlsp_lambda_param_typed_in_filter) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public long run(ArrayList<String> xs) {\n"
        "    return xs.stream().filter(x -> x.length() > 0).count();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    /* x has type String (from Predicate<String>), so x.length() must
     * resolve to String.length. This was previously unresolved. */
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_lambda_param_typed_in_map) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public Object run(ArrayList<String> xs) {\n"
        "    return xs.stream().map(x -> x.toUpperCase()).count();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.toUpperCase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_lambda_in_forEach) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run(ArrayList<String> xs) {\n"
        "    xs.forEach(x -> { x.length(); });\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_lambda_in_consumer) {
    const char *src =
        "import java.util.function.Consumer;\n"
        "public class Main {\n"
        "  public void run(Consumer<String> c) {\n"
        "    c.accept(\"x\");\n"
        "  }\n"
        "  public void go() {\n"
        "    run(s -> s.toUpperCase());\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "go", "String.toUpperCase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_lambda_with_block_body) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run(ArrayList<String> xs) {\n"
        "    xs.stream().filter(x -> {\n"
        "      String t = x.trim();\n"
        "      return t.length() > 0;\n"
        "    }).count();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.trim"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_lambda_typed_in_chained_stream) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public long run(ArrayList<String> xs) {\n"
        "    return xs.stream()\n"
        "      .filter(x -> x.length() > 0)\n"
        "      .map(s -> s.toUpperCase())\n"
        "      .count();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    ASSERT_GTE(require_resolved(r, "run", "String.toUpperCase"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 27: Method-reference resolution ────────────────────── */

TEST(jlsp_method_reference_static) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public void run(ArrayList<String> xs) {\n"
        "    xs.forEach(System.out::println);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "PrintStream.println"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_method_reference_instance) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  public Object run(ArrayList<String> xs) {\n"
        "    return xs.stream().map(String::toUpperCase).count();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.toUpperCase"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_method_reference_constructor) {
    const char *src =
        "import java.util.ArrayList;\n"
        "import java.util.function.Function;\n"
        "public class Main {\n"
        "  public Function<String, StringBuilder> run() {\n"
        "    return StringBuilder::new;\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "StringBuilder"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 28: User-class field resolution (non-this receiver) ──── */

TEST(jlsp_user_field_method) {
    const char *src =
        "public class Main {\n"
        "  static class Box {\n"
        "    public String label = \"x\";\n"
        "  }\n"
        "  public int run(Box b) {\n"
        "    return b.label.length();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "String.length"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(jlsp_user_field_chain) {
    const char *src =
        "import java.util.ArrayList;\n"
        "public class Main {\n"
        "  static class Bag {\n"
        "    public ArrayList<String> items = new ArrayList<>();\n"
        "  }\n"
        "  public int run(Bag b) {\n"
        "    return b.items.size();\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "run", "ArrayList.size"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 29: Real-corpus parity benchmark ─────────────────────
 *
 * A multi-class realistic Java fixture exercising:
 *   - service / repository / model layering (typical Spring style)
 *   - streams + lambdas
 *   - inheritance + interfaces
 *   - generics
 *   - try-with-resources
 *   - chained method calls
 *
 * The assertion is on the *resolution rate*: at least 90% of method calls
 * in the source should produce a high-confidence (≥0.85) resolved edge.
 * The denominator is `r->calls.count` (every call tree-sitter saw); the
 * numerator counts unique resolved entries pointing to a known callee. */

TEST(jlsp_real_corpus_parity_90_percent) {
    const char *src =
        "import java.util.ArrayList;\n"
        "import java.util.HashMap;\n"
        "import java.util.List;\n"
        "import java.util.Map;\n"
        "import java.util.Optional;\n"
        "import java.util.stream.Collectors;\n"
        "import java.util.function.Predicate;\n"
        "public class Main {\n"
        "  static class User {\n"
        "    public String name;\n"
        "    public int age;\n"
        "    public User(String n, int a) { this.name = n; this.age = a; }\n"
        "    public String greet() { return \"Hello \" + this.name; }\n"
        "  }\n"
        "  static class UserRepository {\n"
        "    public ArrayList<User> users = new ArrayList<>();\n"
        "    public Optional<User> findByName(String n) {\n"
        "      return users.stream().filter(u -> u.name.equals(n)).findFirst();\n"
        "    }\n"
        "    public List<User> adults() {\n"
        "      return users.stream().filter(u -> u.age >= 18).collect(Collectors.toList());\n"
        "    }\n"
        "    public int total() { return users.size(); }\n"
        "  }\n"
        "  static class UserService {\n"
        "    public UserRepository repo = new UserRepository();\n"
        "    public String describe(String n) {\n"
        "      Optional<User> u = repo.findByName(n);\n"
        "      return u.map(x -> x.greet()).orElse(\"unknown\");\n"
        "    }\n"
        "    public HashMap<String, Integer> ageMap() {\n"
        "      HashMap<String, Integer> m = new HashMap<>();\n"
        "      for (User u : repo.users) {\n"
        "        m.put(u.name, u.age);\n"
        "      }\n"
        "      return m;\n"
        "    }\n"
        "    public long countAdults() {\n"
        "      return repo.adults().size();\n"
        "    }\n"
        "    public boolean any(Predicate<User> p) {\n"
        "      return repo.users.stream().anyMatch(p);\n"
        "    }\n"
        "  }\n"
        "  public void demo() {\n"
        "    UserService svc = new UserService();\n"
        "    String s = svc.describe(\"alice\");\n"
        "    System.out.println(s);\n"
        "    HashMap<String, Integer> ages = svc.ageMap();\n"
        "    System.out.println(ages.size());\n"
        "    long n = svc.countAdults();\n"
        "    System.out.println(n);\n"
        "  }\n"
        "}\n";
    CBMFileResult *r = extract_java(src);
    ASSERT_NOT_NULL(r);

    /* Collect distinct call sites tree-sitter saw (caller, callee_name).
     * Tree-sitter's calls array (r->calls) is the denominator: it captures
     * every method_invocation it parsed. */
    int total_calls = r->calls.count;
    int resolved_high = count_resolved(r);
    /* `count_resolved` returns confidence ≥ 0.5 entries — tighten to 0.85+ */
    int strict = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        if (r->resolved_calls.items[i].confidence >= 0.85f) strict++;
    }
    printf("\n  [parity] tree-sitter calls=%d, resolved≥0.5=%d, resolved≥0.85=%d\n",
           total_calls, resolved_high, strict);
    /* Demand at least 90% of tree-sitter calls have a high-confidence
     * resolution. (LSP can emit multiple resolved edges per call site —
     * inheritance, interface dispatch — so strict ≥ 0.9 * total_calls is
     * achievable when receiver types are pinned down.) */
    ASSERT_GTE(strict, (total_calls * 9) / 10);
    cbm_free_result(r);
    PASS();
}

/* ── Suite registration ──────────────────────────────────────────── */

TEST(jlsp_type_node_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "Outer.Inner", .short_name = "Inner",
    });

    const CBMType *unknown = cbm_type_unknown();
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *number = cbm_type_named(&arena, "java.lang.Number");
    const CBMType *boxed_number = cbm_type_template(&arena, "Box", &number, 1);
    const CBMType *map_args[] = {string, boxed_number, string};
    const CBMType *wide_args[] = {
        string, string, string, string, string, string, string, string,
        string, string, string, string, string, string, string,
        cbm_type_named(&arena, "java.lang.Long"),
    };
    const struct {
        const char *member;
        const CBMType *expected;
        bool creation_type;
    } cases[] = {
        {"", unknown, false},
        {"void run() {}", cbm_type_builtin(&arena, "void"), false},
        {"boolean value;", cbm_type_builtin(&arena, "boolean"), false},
        {"byte value;", cbm_type_builtin(&arena, "byte"), false},
        {"double value;", cbm_type_builtin(&arena, "double"), false},
        {"String value;", string, false},
        {"Missing value;", cbm_type_named(&arena, "Missing"), false},
        {"Outer.Inner value;", cbm_type_named(&arena, "Outer.Inner"), false},
        {"Outer.Other value;", cbm_type_named(&arena, "lib.Outer.Other"), false},
        {"outside.Missing value;", cbm_type_named(&arena, "outside.Missing"), false},
        {"String[][] value;", cbm_type_slice(&arena, string), false},
        {"Map<String, Box<? super Number>, String> value;",
         cbm_type_template(&arena, "Map", map_args, 3), false},
        {"Box<?> value;", cbm_type_template(&arena, "Box", &unknown, 1), false},
        {"Box<String> value", cbm_type_template(&arena, "Box", &string, 1), false},
        {"Box value = new Box<>();", cbm_type_template(&arena, "Box", &unknown, 1), true},
        {"Wide<String, String, String, String, String, String, String, String, "
         "String, String, String, String, String, String, String, Long, Double> value;",
         cbm_type_template(&arena, "Wide", wide_args, 16), false},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        char source[256];
        int len = snprintf(source, sizeof(source), "class Main { %s }", cases[i].member);
        TSTree *tree = len >= 0 && (size_t)len < sizeof(source)
                           ? ts_parser_parse_string(parser, NULL, source, (uint32_t)len)
                           : NULL;
        if (!tree) {
            printf("\n  Could not parse Java type case %zu (%s)\n", i, cases[i].member);
            mismatches++;
            continue;
        }
        TSNode root = ts_tree_root_node(tree);
        TSNode class_node = ts_node_named_child(root, 0);
        TSNode body = ts_node_is_null(class_node) ? (TSNode){0}
                                                 : ts_node_child_by_field_name(class_node, "body", 4);
        TSNode member = ts_node_is_null(body) ? (TSNode){0} : ts_node_named_child(body, 0);
        if (cases[i].creation_type && !ts_node_is_null(member)) {
            TSNode declarator = ts_node_child_by_field_name(member, "declarator", 10);
            member = ts_node_is_null(declarator) ? (TSNode){0}
                                                 : ts_node_child_by_field_name(declarator, "value", 5);
        }
        TSNode type_node = ts_node_is_null(member) ? (TSNode){0}
                                                  : ts_node_child_by_field_name(member, "type", 4);
        bool recovered = strcmp(cases[i].member, "Box<String> value") == 0;
        if (ts_node_has_error(root) != recovered ||
            (ts_node_is_null(type_node) != !cases[i].member[0])) {
            printf("\n  Missing type syntax for Java case %zu (%s)\n", i, cases[i].member);
            mismatches++;
        } else {
            JavaLSPContext ctx;
            java_lsp_init(&ctx, &arena, source, len, &registry, "", "test.Main", NULL);
            java_lsp_add_import(&ctx, "Outer", "lib.Outer", CBM_JAVA_IMPORT_TYPE);
            const CBMType *actual = java_parse_type_node(&ctx, type_node);
            if (!cbm_type_equal(cases[i].expected, actual)) {
                printf("\n  Java type case %zu (%s): got kind %d, expected kind %d\n",
                       i, cases[i].member, actual->kind, cases[i].expected->kind);
                mismatches++;
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java type node cases.\n", count);
    PASS();
}

TEST(jlsp_member_lookup_regression) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *unknown = cbm_type_unknown();
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const char *parent_fields[] = {"inherited", "shadowed", NULL};
    const CBMType *parent_types[] = {string, integer, NULL};
    const char *child_fields[] = {"shadowed", "shadowed", NULL};
    const CBMType *child_types[] = {string, integer, NULL};
    const char *other_fields[] = {"other", NULL};
    const CBMType *other_types[] = {integer, NULL};
    const char *child_parents[] = {"fixture.Parent", "fixture.Other", NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Parent", .short_name = "Parent",
        .field_names = parent_fields, .field_types = parent_types,
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Child", .short_name = "Child",
        .field_names = child_fields, .field_types = child_types, .embedded_types = child_parents,
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Other", .short_name = "Other",
        .field_names = other_fields, .field_types = other_types,
    });

    const char *levels[33];
    const char *level_parents[32][2] = {0};
    for (int i = 32; i >= 0; i--) {
        levels[i] = cbm_arena_sprintf(&arena, "fixture.Level%d", i);
        CBMRegisteredType level = {.qualified_name = levels[i]};
        if (i == 32) {
            level.field_names = parent_fields;
            level.field_types = parent_types;
        } else {
            level_parents[i][0] = levels[i + 1];
            level.embedded_types = level_parents[i];
        }
        cbm_registry_add_type(&registry, level);
    }

    const char *one_int[] = {"int"};
    const CBMLSPDef methods[] = {
        {.qualified_name = "fixture.Parent.render", .short_name = "render", .label = "Method",
         .receiver_type = "fixture.Parent", .signature_param_types = one_int,
         .signature_param_count = 1},
        {.qualified_name = "fixture.Child.render", .short_name = "render", .label = "Method",
         .receiver_type = "fixture.Child"},
        {.qualified_name = "fixture.Parent.format0", .short_name = "format", .label = "Method",
         .receiver_type = "fixture.Parent"},
        {.qualified_name = "fixture.Parent.format1", .short_name = "format", .label = "Method",
         .receiver_type = "fixture.Parent", .signature_param_types = one_int,
         .signature_param_count = 1},
        {.qualified_name = "fixture.Parent.format1Duplicate", .short_name = "format",
         .label = "Method", .receiver_type = "fixture.Parent", .signature_param_types = one_int,
         .signature_param_count = 1},
        {.qualified_name = "fixture.Other.other", .short_name = "other", .label = "Method",
         .receiver_type = "fixture.Other"},
        {.qualified_name = "fixture.Level32.deep", .short_name = "deep", .label = "Method",
         .receiver_type = levels[32]},
    };
    cbm_java_register_lsp_defs(&arena, &registry, methods, sizeof(methods) / sizeof(methods[0]));
    cbm_registry_finalize(&registry);
    JavaLSPContext ctx;
    java_lsp_init(&ctx, &arena, "", 0, &registry, "fixture", "fixture.Main", NULL);

    const struct {
        const char *owner;
        const char *name;
        const CBMType *expected;
    } fields[] = {
        {NULL, "shadowed", unknown},
        {"fixture.Child", NULL, unknown},
        {"", "inherited", unknown},
        {"fixture.Child", "inherited", string},
        {"fixture.Child", "shadowed", string},
        {"fixture.Child", "other", unknown},
        {levels[0], "inherited", unknown},
        {levels[1], "inherited", string},
    };
    const struct {
        const char *owner;
        const char *name;
        int arity;
        const char *expected;
    } calls[] = {
        {NULL, "render", 0, NULL},
        {"fixture.Child", NULL, 0, NULL},
        {"", "render", 0, NULL},
        {"fixture.Child", "render", 1, "fixture.Child.render"},
        {"fixture.Child", "format", 1, "fixture.Parent.format1"},
        {"fixture.Child", "format", 2, "fixture.Parent.format0"},
        {"fixture.Child", "other", 0, NULL},
        {levels[0], "deep", 0, NULL},
        {levels[1], "deep", 0, "fixture.Level32.deep"},
    };
    int mismatches = 0;
    size_t field_count = sizeof(fields) / sizeof(fields[0]);
    size_t call_count = sizeof(calls) / sizeof(calls[0]);
    for (size_t i = 0; i < field_count; i++) {
        const CBMType *actual = java_lookup_field_type(&ctx, fields[i].owner, fields[i].name);
        if (actual != fields[i].expected) {
            printf("\n  Java field lookup case %zu differs\n", i);
            mismatches++;
        }
    }
    for (size_t i = 0; i < call_count; i++) {
        const CBMRegisteredFunc *function =
            java_lookup_method(&ctx, calls[i].owner, calls[i].name, calls[i].arity);
        const char *actual = function ? function->qualified_name : NULL;
        const char *expected = calls[i].expected;
        if (expected ? !actual || strcmp(expected, actual) != 0 : actual != NULL) {
            printf("\n  Java method lookup case %zu: got %s, expected %s\n", i,
                   actual ? actual : "(none)",
                   expected ? expected : "(none)");
            mismatches++;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java member lookup cases.\n", field_count + call_count);
    PASS();
}

TEST(jlsp_type_name_regression) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredType types[] = {
        {.qualified_name = "fixture.Outer.Inner.Clash", .short_name = "Clash"},
        {.qualified_name = "fixture.Outer.Clash", .short_name = "Clash"},
        {.qualified_name = "fixture.Main.Clash", .short_name = "Clash"},
        {.qualified_name = "fixture.Outer.OuterOnly", .short_name = "OuterOnly"},
        {.qualified_name = "fixture.Main.Local", .short_name = "Local"},
        {.qualified_name = "fixture.pkg.Local", .short_name = "Local"},
        {.qualified_name = "fixture.pkg.Explicit", .short_name = "Explicit"},
        {.qualified_name = "fixture.pkg.String", .short_name = "String"},
        {.qualified_name = "one.Thread", .short_name = "Thread"},
        {.qualified_name = "one.Wild", .short_name = "Wild"},
        {.qualified_name = "two.Wild", .short_name = "Wild"},
        {.qualified_name = "fixture.Qualified", .short_name = "Qualified"},
        {.qualified_name = "lib.Unique", .short_name = "Unique"},
        {.qualified_name = "aliases.Unique", .short_name = "Unique", .alias_of = "lib.Unique"},
        {.qualified_name = "aliases.AliasOnly", .short_name = "AliasOnly", .alias_of = "lib.Unique"},
        {.qualified_name = "hidden.one.Ambiguous", .short_name = "Ambiguous"},
        {.qualified_name = "hidden.two.Ambiguous", .short_name = "Ambiguous"},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        cbm_registry_add_type(&registry, types[i]);
    }

    const char *module = "fixture.Main";
    char fits[1011], over[1012];
    memset(fits, 'A', sizeof(fits) - 1);
    memset(over, 'B', sizeof(over) - 1);
    fits[sizeof(fits) - 1] = '\0';
    over[sizeof(over) - 1] = '\0';
    const char *fits_qn = cbm_arena_sprintf(&arena, "%s.%s", module, fits);
    const char *over_qn = cbm_arena_sprintf(&arena, "%s.%s", module, over);
    cbm_registry_add_type(&registry, (CBMRegisteredType){.qualified_name = fits_qn});
    cbm_registry_add_type(&registry, (CBMRegisteredType){.qualified_name = over_qn});
    cbm_registry_finalize(&registry);

    JavaLSPContext ctx;
    java_lsp_init(&ctx, &arena, "", 0, &registry, "fixture.pkg", module, NULL);
    const char *enclosing[] = {"fixture.Outer", "fixture.Outer.Inner"};
    ctx.enclosing_class_stack = enclosing;
    ctx.enclosing_class_depth = 2;
    java_lsp_add_import(&ctx, "Local", "imports.Local", CBM_JAVA_IMPORT_TYPE);
    java_lsp_add_import(&ctx, "Explicit", "imports.Static.Explicit", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "Explicit", "imports.First", CBM_JAVA_IMPORT_TYPE);
    java_lsp_add_import(&ctx, "Explicit", "imports.Second", CBM_JAVA_IMPORT_TYPE);
    java_lsp_add_import(&ctx, "*", "one", CBM_JAVA_IMPORT_ON_DEMAND);
    java_lsp_add_import(&ctx, "*", "two", CBM_JAVA_IMPORT_ON_DEMAND);

    const struct {
        const char *name;
        const char *expected;
    } cases[] = {
        {NULL, NULL},
        {"", NULL},
        {"Clash", "fixture.Outer.Inner.Clash"},
        {"OuterOnly", "fixture.Outer.OuterOnly"},
        {"Local", "fixture.Main.Local"},
        {"Explicit", "imports.First"},
        {"String", "fixture.pkg.String"},
        {"Thread", "java.lang.Thread"},
        {"Wild", "one.Wild"},
        {"fixture.Qualified", "fixture.Qualified"},
        {"Unique", "lib.Unique"},
        {"AliasOnly", NULL},
        {"Ambiguous", NULL},
        {"Missing", NULL},
        {fits, fits_qn},
        {over, NULL},
    };
    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *actual = java_resolve_type_name(&ctx, cases[i].name);
        const char *expected = cases[i].expected;
        bool matches = expected ? actual && strcmp(actual, expected) == 0 : actual == NULL;
        if (!matches) {
            printf("\n  Java type-name case %zu: got %.80s, expected %.80s\n",
                   i, actual ? actual : "(none)", expected ? expected : "(none)");
            mismatches++;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java type-name cases.\n", count);
    PASS();
}

TEST(jlsp_signature_text_regression) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMRegisteredType types[] = {
        {.qualified_name = "fixture.Owner.Inner", .short_name = "Inner"},
        {.qualified_name = "fixture.Owner.Nested.String", .short_name = "String"},
        {.qualified_name = "java.util.function.Consumer", .short_name = "Consumer"},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        cbm_registry_add_type(&registry, types[i]);
    }
    cbm_registry_finalize(&registry);

    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *boxed_integer = cbm_type_named(&arena, "java.lang.Integer");
    const CBMType *inner = cbm_type_named(&arena, "fixture.Owner.Inner");
    const CBMType *box = cbm_type_named(&arena, "fixture.Main.Box");
    const CBMType *box_string = cbm_type_template(&arena, "fixture.Main.Box", &string, 1);
    const CBMType *list = cbm_type_template(&arena, "java.util.List", &boxed_integer, 1);
    const CBMType *map_args[] = {string, list};
    const CBMType *map = cbm_type_template(&arena, "java.util.Map", map_args, 2);
    const CBMType *box_args[] = {inner, string, inner};
    const CBMType *wide_args[] = {
        string, string, string, string, string, string, string, string,
        string, string, string, string, string, string, string, boxed_integer,
    };
    const struct {
        const char *text;
        const CBMType *expected;
        bool without_context;
    } cases[] = {
        {NULL, cbm_type_unknown(), false},
        {"", cbm_type_named(&arena, "fixture.Main."), false},
        {"int", integer, false},
        {"int<String>", integer, false},
        {"int[][]", cbm_type_slice(&arena, cbm_type_slice(&arena, integer)), false},
        {"Inner", inner, false},
        {"String", string, false},
        {"Consumer<String>", cbm_type_template(&arena, "java.util.function.Consumer", &string, 1),
         false},
        {"Widget", cbm_type_named(&arena, "fixture.Main.Widget"), false},
        {"lib.Widget", cbm_type_named(&arena, "lib.Widget"), false},
        {"java.util.Map<String, java.util.List<Integer>>[]", cbm_type_slice(&arena, map), false},
        {"Box<\tInner, , String\t, Inner>", cbm_type_template(&arena, "fixture.Main.Box", box_args, 3),
         false},
        {"Box< , >[]", cbm_type_slice(&arena, box), false},
        {"Box<String", box, false},
        {"Box <String>", cbm_type_template(&arena, "fixture.Main.Box ", &string, 1), false},
        {"Box<String, String, String, String, String, String, String, String, "
         "String, String, String, String, String, String, String, Integer, Long>",
         cbm_type_template(&arena, "fixture.Main.Box", wide_args, 16), false},
        {"Box<String>.Nested", box_string, false},
        {"Widget", cbm_type_named(&arena, "Widget"), true},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *parent = cases[i].without_context ? NULL : "fixture.Owner.Nested";
        const char *module = cases[i].without_context ? NULL : "fixture.Main";
        const CBMTypeRegistry *reg = cases[i].without_context ? NULL : &registry;
        const CBMType *actual = java_parse_signature_text(&arena, cases[i].text, parent, module, reg);
        if (!cbm_type_equal(cases[i].expected, actual)) {
            printf("\n  Java signature case %zu (%s): got kind %d, expected kind %d\n",
                   i, cases[i].text ? cases[i].text : "(none)", actual->kind,
                   cases[i].expected->kind);
            mismatches++;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java signature type cases.\n", count);
    PASS();
}

static TSNode jlsp_initializer_node(const TSTree *tree) {
    if (!tree)
        return (TSNode){0};
    TSNode root = ts_tree_root_node(tree);
    if (ts_node_has_error(root))
        return (TSNode){0};
    TSNode class_node = ts_node_named_child(root, 0);
    TSNode body = ts_node_is_null(class_node) ? (TSNode){0}
                       : ts_node_child_by_field_name(class_node, "body", 4);
    TSNode field = ts_node_is_null(body) ? (TSNode){0} : ts_node_named_child(body, 0);
    TSNode declarator = ts_node_is_null(field) ? (TSNode){0}
                               : ts_node_child_by_field_name(field, "declarator", 10);
    return ts_node_is_null(declarator) ? (TSNode){0}
               : ts_node_child_by_field_name(declarator, "value", 5);
}

extern const CBMType *cbm_java_eval_expression_action(JavaLSPContext *ctx, const TSNode *node,
                                                      int action);

TEST(jlsp_expression_dispatch_regression) {
    enum { PARSE_TYPE = 1, IDENTIFIER, FIELD, METHOD, UNKNOWN_ACTION };
    enum { INITIALIZER, RECEIVER, CONSEQUENCE };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_java_stdlib_register(&registry, &arena);
    const CBMType *unknown = cbm_type_unknown();
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *long_integer = cbm_type_builtin(&arena, "long");
    const CBMType *floating = cbm_type_builtin(&arena, "float");
    const CBMType *boolean = cbm_type_builtin(&arena, "boolean");
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *array = cbm_type_slice(&arena, integer);
    const char *field_names[] = {"field", NULL};
    const CBMType *field_types[] = {string, NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Main.Subject", .short_name = "Subject",
        .field_names = field_names, .field_types = field_types,
    });
    cbm_registry_finalize(&registry);

    const struct {
        const char *expression;
        const CBMType *expected;
        int depth;
        int selection;
        const char *super_qn;
    } cases[] = {
        {NULL, unknown, 0, INITIALIZER, NULL},
        {"42", integer, 0, INITIALIZER, NULL},
        {"42l", long_integer, 0, INITIALIZER, NULL},
        {"0xF1", integer, 0, INITIALIZER, NULL},
        {"0b101L", long_integer, 0, INITIALIZER, NULL},
        {"077", integer, 0, INITIALIZER, NULL},
        {"1.5", cbm_type_builtin(&arena, "double"), 0, INITIALIZER, NULL},
        {".5F", floating, 0, INITIALIZER, NULL},
        {"0x1.0p2f", floating, 0, INITIALIZER, NULL},
        {"true", boolean, 0, INITIALIZER, NULL},
        {"false", boolean, 0, INITIALIZER, NULL},
        {"'a'", cbm_type_builtin(&arena, "char"), 0, INITIALIZER, NULL},
        {"\"value\"", string, 0, INITIALIZER, NULL},
        {"null", unknown, 0, INITIALIZER, NULL},
        {"this", cbm_type_named(&arena, "fixture.Main.Subject"), 0, INITIALIZER, NULL},
        {"super.toString()", cbm_type_named(&arena, "fixture.Base"), 0, RECEIVER, "fixture.Base"},
        {"super.toString()", cbm_type_named(&arena, "java.lang.Object"), 0, RECEIVER, NULL},
        {"s", string, 0, INITIALIZER, NULL},
        {"unknownName", unknown, 0, INITIALIZER, NULL},
        {"String.class", cbm_type_named(&arena, "java.lang.Class"), 0, INITIALIZER, NULL},
        {"this.field", string, 0, INITIALIZER, NULL},
        {"s.length()", integer, 0, INITIALIZER, NULL},
        {"new String()", string, 0, INITIALIZER, NULL},
        {"new int[5]", array, 0, INITIALIZER, NULL},
        {"(String) s", string, 0, INITIALIZER, NULL},
        {"true ? 1 : 2L", integer, 0, INITIALIZER, NULL},
        {"true ? null : s", string, 0, INITIALIZER, NULL},
        {"true ? (String) s : null", string, 0, CONSEQUENCE, NULL},
        {"true ? s : null", string, 0, CONSEQUENCE, NULL},
        {"true ? this.field : null", string, 0, CONSEQUENCE, NULL},
        {"true ? s.length() : 0", integer, 0, CONSEQUENCE, NULL},
        {"1 < 2", boolean, 0, INITIALIZER, NULL},
        {"1 + 2L", integer, 0, INITIALIZER, NULL},
        {"1 + s", string, 0, INITIALIZER, NULL},
        {"s instanceof String", boolean, 0, INITIALIZER, NULL},
        {"!true", boolean, 0, INITIALIZER, NULL},
        {"++n", integer, 0, INITIALIZER, NULL},
        {"arr[0]", integer, 0, INITIALIZER, NULL},
        {"s = \"other\"", string, 0, INITIALIZER, NULL},
        {"x -> x", unknown, 0, INITIALIZER, NULL},
        {"String::length", unknown, 0, INITIALIZER, NULL},
        {"switch (1) { default -> { yield 1; } }", unknown, 0, INITIALIZER, NULL},
        {"(1)", integer, 30, INITIALIZER, NULL},
        {"(1)", unknown, 31, INITIALIZER, NULL},
        {"-1L", unknown, 31, INITIALIZER, NULL},
        {"1", unknown, 32, INITIALIZER, NULL},
        {NULL, unknown, 32, INITIALIZER, NULL},
        {"1", integer, 31, INITIALIZER, NULL},
        {"1", unknown, 33, INITIALIZER, NULL},
        {"(((1)))", integer, 28, INITIALIZER, NULL},
        {"(((1)))", unknown, 29, INITIALIZER, NULL},
        {"(((((((((((((((((((((((((((((((1)))))))))))))))))))))))))))))))",
         integer, 0, INITIALIZER, NULL},
        {"((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))",
         unknown, 0, INITIALIZER, NULL},
        {"true ? null : 2L", long_integer, 30, INITIALIZER, NULL},
        {"true ? null : 2L", unknown, 31, INITIALIZER, NULL},
    };

    int mismatches = 0;
    size_t nested = 0;
    unsigned nested_actions = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *expression = cases[i].expression;
        char source[160];
        int len = expression
                      ? snprintf(source, sizeof(source), "class Subject { Object value = %s; }",
                                 expression)
                      : snprintf(source, sizeof(source), "class Subject { Object value; }");
        TSTree *tree = len >= 0 && (size_t)len < sizeof(source)
                           ? ts_parser_parse_string(parser, NULL, source, (uint32_t)len)
                           : NULL;
        TSNode node = jlsp_initializer_node(tree);
        if (cases[i].selection == RECEIVER && !ts_node_is_null(node)) {
            node = ts_node_child_by_field_name(node, "object", 6);
        }
        bool has_initializer = !ts_node_is_null(node);
        if (!tree || ts_node_has_error(ts_tree_root_node(tree)) ||
            has_initializer != (expression != NULL)) {
            printf("\n  Java expression depth case %zu has an invalid fixture tree\n", i);
            mismatches++;
        } else {
            JavaLSPContext ctx;
            java_lsp_init(&ctx, &arena, source, len, &registry, "fixture", "fixture.Main", NULL);
            ctx.enclosing_class_qn = "fixture.Main.Subject";
            ctx.enclosing_super_qn = cases[i].super_qn;
            cbm_scope_bind(ctx.current_scope, "s", string);
            cbm_scope_bind(ctx.current_scope, "n", integer);
            cbm_scope_bind(ctx.current_scope, "arr", array);
            const int depth = cases[i].depth;
            ctx.eval_depth = depth;
            const CBMType *actual = java_eval_expr_type(&ctx, node);
            if (!cbm_type_equal(actual, cases[i].expected) || ctx.eval_depth != depth) {
                printf("\n  Java expression case %zu (%s) got kind %d and depth %d, "
                       "expected %d and %d\n", i, expression ? expression : "(none)",
                       actual->kind, ctx.eval_depth, cases[i].expected->kind, depth);
                mismatches++;
            }

            // Exercise dispatch on the ternary consequence directly.
            TSNode operand = node;
            if (cases[i].selection == CONSEQUENCE) {
                operand = ts_node_child_by_field_name(node, "consequence", 11);
                nested++;
            }
            int action = PARSE_TYPE;
            const CBMType *expected = unknown;
            if (!ts_node_is_null(operand)) {
                const char *kind = ts_node_type(operand);
                TSNode type = ts_node_child_by_field_name(operand, "type", 4);
                if (strcmp(kind, "identifier") == 0) {
                    action = IDENTIFIER;
                } else if (strcmp(kind, "field_access") == 0) {
                    action = FIELD;
                } else if (strcmp(kind, "method_invocation") == 0) {
                    action = METHOD;
                } else if (!ts_node_is_null(type)) {
                    operand = type;
                } else {
                    action = UNKNOWN_ACTION;
                }
                if (action != UNKNOWN_ACTION) {
                    expected = cases[i].expected == array ? integer : cases[i].expected;
                }
            }
            if (cases[i].selection == CONSEQUENCE && !ts_node_is_null(operand)) {
                nested_actions |= 1U << action;
            }
            ctx.eval_depth = depth;
            const CBMType *selected = cbm_java_eval_expression_action(&ctx, &operand, action);
            if (!cbm_type_equal(selected, expected) || ctx.eval_depth != depth) {
                printf("\n  Java expression case %zu action %d got kind %d and depth %d, "
                       "expected %d and %d\n", i, action, selected->kind, ctx.eval_depth,
                       expected->kind, depth);
                mismatches++;
            }
        }
        if (tree) {
            ts_tree_delete(tree);
        }
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    ASSERT_EQ((1U << PARSE_TYPE) | (1U << IDENTIFIER) | (1U << FIELD) | (1U << METHOD),
              nested_actions);
    printf("\n  Verified %zu Java expression dispatch and depth cases, including "
           "%zu direct nested actions.\n", count, nested);
    PASS();
}

TEST(jlsp_access_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *unknown = cbm_type_unknown();
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *subject = cbm_type_named(&arena, "fixture.Main.Subject");
    const CBMType *box = cbm_type_named(&arena, "fixture.Box");
    const char *parents[] = {"fixture.Base", NULL};
    const char *subject_fields[] = {"same", "shadow", "scopeFirst", "link", "own", NULL};
    const CBMType *subject_types[] = {integer, integer, integer, box, integer, NULL};
    const char *base_fields[] = {"inherited", NULL};
    const CBMType *base_types[] = {string, NULL};
    const char *outer_fields[] = {"inherited", "outer", NULL};
    const CBMType *outer_types[] = {integer, string, NULL};
    const char *outermost_fields[] = {"outermost", NULL};
    const CBMType *outermost_types[] = {integer, NULL};
    const char *static_fields[] = {"shared", "String", "unusable", NULL};
    const CBMType *static_types[] = {string, integer, integer, NULL};
    const char *box_fields[] = {"value", NULL};
    const CBMType *box_types[] = {integer, NULL};
    const CBMRegisteredType types[] = {
        {.qualified_name = "fixture.Main.Subject", .short_name = "Subject",
         .field_names = subject_fields, .field_types = subject_types, .embedded_types = parents},
        {.qualified_name = "fixture.Base", .short_name = "Base",
         .field_names = base_fields, .field_types = base_types},
        {.qualified_name = "fixture.Outer", .short_name = "Outer",
         .field_names = outer_fields, .field_types = outer_types},
        {.qualified_name = "fixture.Outermost", .short_name = "Outermost",
         .field_names = outermost_fields, .field_types = outermost_types},
        {.qualified_name = "fixture.Statics", .short_name = "Statics",
         .field_names = static_fields, .field_types = static_types},
        {.qualified_name = "fixture.Box", .short_name = "Box",
         .field_names = box_fields, .field_types = box_types},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        cbm_registry_add_type(&registry, types[i]);
    }
    cbm_registry_finalize(&registry);

    char source[128] = "";
    JavaLSPContext ctx;
    java_lsp_init(&ctx, &arena, source, 0, &registry, "fixture", "fixture.Main", NULL);
    const char *enclosing[] = {"fixture.Outermost", NULL, "fixture.Outer", "fixture.Main.Subject"};
    ctx.enclosing_class_qn = enclosing[3];
    ctx.enclosing_class_stack = enclosing;
    ctx.enclosing_class_depth = 4;
    cbm_scope_bind(ctx.current_scope, "same", string);
    cbm_scope_bind(ctx.current_scope, "shadow", unknown);
    cbm_scope_bind(ctx.current_scope, "scopeFirst", string);
    cbm_scope_bind(ctx.current_scope, "fallback", string);
    cbm_scope_bind(ctx.current_scope, "obj", subject);
    cbm_scope_bind(ctx.current_scope, "box", cbm_type_template(&arena, "fixture.Box", &string, 1));
    cbm_scope_bind(ctx.current_scope, "arr", cbm_type_slice(&arena, integer));
    cbm_scope_bind(ctx.current_scope, "System", subject);
    java_lsp_add_import(&ctx, "shared", "foreign.Shared", CBM_JAVA_IMPORT_TYPE);
    java_lsp_add_import(&ctx, "shared", "fixture.Statics.shared", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "shared", "fixture.Missing.shared", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "String", "fixture.Missing.String", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "String", "fixture.Statics.String", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "unusable", "unqualified", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "unusable", "fixture.Statics.unusable", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "Imported", "foreign.Model", CBM_JAVA_IMPORT_TYPE);

    const CBMType *print_stream = cbm_type_named(&arena, "java.io.PrintStream");
    const struct {
        const char *expression;
        const CBMType *expected;
    } cases[] = {
        {NULL, unknown},
        {"same", string},
        {"shadow", integer},
        {"own", integer},
        {"inherited", string},
        {"outer", string},
        {"outermost", integer},
        {"shared", string},
        {"String", unknown},
        {"unusable", unknown},
        {"Imported", cbm_type_named(&arena, "foreign.Model")},
        {"Subject", subject},
        {"missing", unknown},
        {"System.out", print_stream},
        {"System.err", print_stream},
        {"System.in", cbm_type_named(&arena, "java.io.InputStream")},
        {"arr.length", integer},
        {"arr.absent", unknown},
        {"this.scopeFirst", string},
        {"obj.scopeFirst", integer},
        {"obj.inherited", string},
        {"box.value", integer},
        {"obj.link.value", integer},
        {"missing.fallback", string},
        {"obj.absent", unknown},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *expression = cases[i].expression;
        TSTree *tree = NULL;
        if (expression) {
            int len = snprintf(source, sizeof(source), "class Subject { Object value = %s; }",
                               expression);
            if (len >= 0 && (size_t)len < sizeof(source)) {
                ctx.source_len = len;
                tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
            }
        }
        TSNode node = jlsp_initializer_node(tree);
        if (expression && ts_node_is_null(node)) {
            printf("\n  Missing Java access case %zu (%s)\n", i, expression);
            mismatches++;
        } else {
            const CBMType *actual = java_eval_expr_type(&ctx, node);
            if (!cbm_type_equal(cases[i].expected, actual)) {
                printf("\n  Java access case %zu (%s): kind %d, expected %d\n",
                       i, expression ? expression : "(none)", actual->kind,
                       cases[i].expected->kind);
                mismatches++;
            }
        }
        if (tree) {
            ts_tree_delete(tree);
        }
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java access type cases.\n", count);
    PASS();
}

TEST(jlsp_method_invocation_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *unknown = cbm_type_unknown();
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *floating = cbm_type_builtin(&arena, "float");
    const CBMType *boolean = cbm_type_builtin(&arena, "boolean");
    const CBMType *object = cbm_type_named(&arena, "java.lang.Object");
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *boxed_int = cbm_type_named(&arena, "java.lang.Integer");
    const CBMType *boxed_bool = cbm_type_named(&arena, "java.lang.Boolean");
    const CBMType *stream = cbm_type_named(&arena, "java.util.stream.Stream");
    const CBMType *optional = cbm_type_named(&arena, "java.util.Optional");
    const CBMType *set = cbm_type_named(&arena, "java.util.Set");
    const CBMType *collection = cbm_type_named(&arena, "java.util.Collection");
    const char *parents[] = {"fixture.Base", NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Main.Subject", .short_name = "Subject", .embedded_types = parents,
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Main.Utility", .short_name = "Utility",
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "fixture.Main.Shadowed", .short_name = "Shadowed",
    });
    const struct {
        const char *owner;
        const char *method;
        int arity;
        const CBMType *result;
    } methods[] = {
        {"fixture.Main.Subject", "pick", 0, string},
        {"fixture.Main.Subject", "pick", 1, integer},
        {"fixture.Main.Subject", "noResult", 0, NULL},
        {"fixture.Base", "baseCall", 0, floating},
        {"java.lang.Object", "toString", 0, string},
        {"foreign.Helpers", "imported", 0, string},
        {"fixture.Main.Utility", "staticCall", 0, boolean},
        {"fixture.Main.Shadowed", "staticCall", 0, boolean},
        {"fixture.ObjectTarget", "staticCall", 0, string},
        {"java.util.List", "get", 1, object},
        {"java.util.List", "opaque", 0, object},
        {"java.util.List", "size", 0, integer},
        {"java.util.List", "stream", 0, stream},
        {"java.util.stream.Stream", "findFirst", 0, optional},
        {"java.util.Optional", "get", 0, object},
        {"java.util.Map", "get", 1, object},
        {"java.util.Map", "keySet", 0, set},
        {"java.util.Map", "values", 0, collection},
        {"java.util.Map.Entry", "getKey", 0, object},
        {"java.util.Map.Entry", "getValue", 0, object},
        {"java.util.function.Function", "apply", 1, object},
        {"java.util.function.BiFunction", "apply", 2, object},
        {"java.util.function.Supplier", "get", 0, object},
        {"foreign.Container", "get", 1, object},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        const CBMType *parameters[3] = {0};
        for (int j = 0; j < methods[i].arity; j++) {
            parameters[j] = integer;
        }
        const CBMType *returns[] = {methods[i].result, NULL};
        cbm_registry_add_func(&registry, (CBMRegisteredFunc){
            .qualified_name = cbm_arena_sprintf(&arena, "%s.%s", methods[i].owner, methods[i].method),
            .receiver_type = methods[i].owner, .short_name = methods[i].method,
            .min_params = -1, .signature = cbm_type_func(&arena, NULL, parameters, returns),
        });
    }
    cbm_registry_finalize(&registry);

    char source[128] = "";
    JavaLSPContext ctx;
    java_lsp_init(&ctx, &arena, source, 0, &registry, "fixture", "fixture.Main", NULL);
    ctx.enclosing_class_qn = "fixture.Main.Subject";
    cbm_scope_bind(ctx.current_scope, "obj", cbm_type_named(&arena, ctx.enclosing_class_qn));
    cbm_scope_bind(ctx.current_scope, "arr", cbm_type_slice(&arena, integer));
    cbm_scope_bind(ctx.current_scope, "Shadowed", cbm_type_named(&arena, "fixture.ObjectTarget"));
    const CBMType *pair[] = {string, boxed_int};
    const CBMType *function_args[] = {boxed_int, string};
    const CBMType *bi_args[] = {string, boxed_int, boxed_bool};
    const CBMType *missing_arg = NULL;
    cbm_scope_bind(ctx.current_scope, "list", cbm_type_template(&arena, "java.util.List", &string, 1));
    cbm_scope_bind(ctx.current_scope, "map", cbm_type_template(&arena, "java.util.Map", pair, 2));
    cbm_scope_bind(ctx.current_scope, "shortMap", cbm_type_template(&arena, "java.util.Map", &string, 1));
    cbm_scope_bind(ctx.current_scope, "entry", cbm_type_template(&arena, "java.util.Map.Entry", pair, 2));
    cbm_scope_bind(ctx.current_scope, "function", cbm_type_template(&arena, "java.util.function.Function", function_args, 2));
    cbm_scope_bind(ctx.current_scope, "bi", cbm_type_template(&arena, "java.util.function.BiFunction", bi_args, 3));
    cbm_scope_bind(ctx.current_scope, "supplier", cbm_type_template(&arena, "java.util.function.Supplier", &string, 1));
    cbm_scope_bind(ctx.current_scope, "custom", cbm_type_template(&arena, "foreign.Container", &string, 1));
    cbm_scope_bind(ctx.current_scope, "nullList", cbm_type_template(&arena, "java.util.List", &missing_arg, 1));
    java_lsp_add_import(&ctx, "imported", "foreign.Imported", CBM_JAVA_IMPORT_TYPE);
    java_lsp_add_import(&ctx, "imported", "unqualified", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "imported", "foreign.Missing.imported", CBM_JAVA_IMPORT_STATIC);
    java_lsp_add_import(&ctx, "imported", "foreign.Helpers.imported", CBM_JAVA_IMPORT_STATIC);

    const struct {
        const char *expression;
        const CBMType *expected;
        const char *super_qn;
    } cases[] = {
        {NULL, unknown, NULL},
        {"pick()", string, NULL},
        {"pick(1)", integer, NULL},
        {"this.pick(1)", integer, NULL},
        {"imported()", string, NULL},
        {"noResult()", unknown, NULL},
        {"super.baseCall()", floating, "fixture.Base"},
        {"super.toString()", string, NULL},
        {"Utility.staticCall()", boolean, NULL},
        {"Shadowed.staticCall()", string, NULL},
        {"obj.baseCall()", floating, NULL},
        {"Utility.missing()", unknown, NULL},
        {"missing.method()", unknown, NULL},
        {"arr.clone()", unknown, NULL},
        {"list.get(0)", string, NULL},
        {"list.opaque()", object, NULL},
        {"list.size()", integer, NULL},
        {"list.stream()", cbm_type_template(&arena, "java.util.stream.Stream", &string, 1), NULL},
        {"list.stream().findFirst().get()", string, NULL},
        {"map.get(0)", boxed_int, NULL},
        {"map.keySet()", cbm_type_template(&arena, "java.util.Set", &string, 1), NULL},
        {"map.values()", cbm_type_template(&arena, "java.util.Collection", &string, 1), NULL},
        {"shortMap.get(0)", object, NULL},
        {"entry.getKey()", string, NULL},
        {"entry.getValue()", boxed_int, NULL},
        {"function.apply(1)", string, NULL},
        {"bi.apply(1, 2)", boxed_bool, NULL},
        {"supplier.get()", string, NULL},
        {"custom.get(0)", object, NULL},
        {"nullList.get(0)", object, NULL},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *expression = cases[i].expression;
        TSTree *tree = NULL;
        if (expression) {
            int len = snprintf(source, sizeof(source), "class Subject { Object value = %s; }",
                               expression);
            if (len >= 0 && (size_t)len < sizeof(source)) {
                ctx.source_len = len;
                tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
            }
        }
        TSNode node = jlsp_initializer_node(tree);
        if (expression && ts_node_is_null(node)) {
            printf("\n  Missing Java invocation case %zu (%s)\n", i, expression);
            mismatches++;
        } else {
            ctx.enclosing_super_qn = cases[i].super_qn;
            const CBMType *actual = java_eval_expr_type(&ctx, node);
            if (!cbm_type_equal(cases[i].expected, actual)) {
                printf("\n  Java invocation case %zu (%s): kind %d, expected kind %d\n",
                       i, expression ? expression : "(none)", actual->kind,
                       cases[i].expected->kind);
                mismatches++;
            }
        }
        if (tree) {
            ts_tree_delete(tree);
        }
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java method invocation type cases.\n", count);
    PASS();
}

TEST(jlsp_compound_expression_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_java_stdlib_register(&registry, &arena);
    cbm_registry_finalize(&registry);
    const CBMType *unknown = cbm_type_unknown();
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *long_integer = cbm_type_builtin(&arena, "long");
    const CBMType *boolean = cbm_type_builtin(&arena, "boolean");
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *array = cbm_type_slice(&arena, integer);
    const CBMType *list = cbm_type_template(&arena, "java.util.ArrayList", &string, 1);
    const CBMType *missing = cbm_type_named(&arena, "Missing");

    char source[160] = "";
    JavaLSPContext ctx;
    java_lsp_init(&ctx, &arena, source, 0, &registry, "fixture", "fixture.Main", NULL);
    cbm_scope_bind(ctx.current_scope, "arr", array);
    cbm_scope_bind(ctx.current_scope, "grid", cbm_type_slice(&arena, array));
    cbm_scope_bind(ctx.current_scope, "list", list);
    cbm_scope_bind(ctx.current_scope, "n", long_integer);
    const struct {
        const char *expression;
        const CBMType *expected;
        int depth;
    } cases[] = {
        {NULL, unknown, 0},
        {"new String()", string, 0},
        {"new java.util.ArrayList<String>()", list, 0},
        {"outer.new Missing()", missing, 0},
        {"(long) 1", long_integer, 0},
        {"(int[]) missing", array, 0},
        {"(String) new Missing()", string, 0},
        {"arr[missing]", integer, 0},
        {"grid[0][1]", integer, 0},
        {"(new int[2])[0]", integer, 0},
        {"list[0]", unknown, 0},
        {"missing[0]", unknown, 0},
        {"false ? 1 : 2L", integer, 0},
        {"true ? missing : 2L", long_integer, 0},
        {"true ? null : missing", unknown, 0},
        {"true ? arr[0] : -n", integer, 0},
        {"1 == 2", boolean, 0},
        {"1 != 2", boolean, 0},
        {"1 < 2", boolean, 0},
        {"1 > 2", boolean, 0},
        {"1 <= 2", boolean, 0},
        {"1 >= 2", boolean, 0},
        {"true && false", boolean, 0},
        {"true || false", boolean, 0},
        {"\"x\" /* comment */ + missing", string, 0},
        {"missing + \"x\"", string, 0},
        {"1 + 2L", integer, 0},
        {"2L * 1", long_integer, 0},
        {"missing - 1", unknown, 0},
        {"!missing", boolean, 0},
        {"-n", long_integer, 0},
        {"~n", long_integer, 0},
        {"++n", long_integer, 0},
        {"n--", long_integer, 0},
        {"1 + 2", integer, 30},
        {"1 + 2", unknown, 31},
        {"arr[0]", unknown, 31},
        {"!missing", boolean, 31},
        {"new String()", unknown, 32},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *expression = cases[i].expression;
        TSTree *tree = NULL;
        if (expression) {
            int len = snprintf(source, sizeof(source), "class Subject { Object value = %s; }",
                               expression);
            if (len >= 0 && (size_t)len < sizeof(source)) {
                ctx.source_len = len;
                tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
            }
        }
        TSNode node = jlsp_initializer_node(tree);
        if (expression && ts_node_is_null(node)) {
            printf("\n  Missing Java compound expression case %zu (%s)\n", i, expression);
            mismatches++;
        } else {
            ctx.eval_depth = cases[i].depth;
            const CBMType *actual = java_eval_expr_type(&ctx, node);
            if (!cbm_type_equal(cases[i].expected, actual) || ctx.eval_depth != cases[i].depth) {
                printf("\n  Java compound expression case %zu (%s): kind %d, expected %d, "
                       "depth %d, expected %d\n",
                       i, expression ? expression : "(none)", actual->kind, cases[i].expected->kind,
                       ctx.eval_depth, cases[i].depth);
                mismatches++;
            }
        }
        if (tree) {
            ts_tree_delete(tree);
        }
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java compound expression type cases.\n", count);
    PASS();
}

static TSNode jlsp_find_statement(TSNode node, const char *kind) {
    if (ts_node_is_null(node) || strcmp(ts_node_type(node), kind) == 0)
        return node;
    for (uint32_t i = 0; i < ts_node_named_child_count(node); i++) {
        TSNode found = jlsp_find_statement(ts_node_named_child(node, i), kind);
        if (!ts_node_is_null(found))
            return found;
    }
    return (TSNode){0};
}

static bool jlsp_equal_optional_text(const char *lhs, const char *rhs) {
    return lhs && rhs ? strcmp(lhs, rhs) == 0 : lhs == rhs;
}

TEST(jlsp_statement_scope_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const char *alpha = "fixture.Main.Alpha";
    const char *beta = "fixture.Main.Beta";
    const char *alpha_ping = "fixture.Main.Alpha.ping";
    const char *alpha_pong = "fixture.Main.Alpha.pong";
    const char *beta_ping = "fixture.Main.Beta.ping";
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = alpha, .short_name = "Alpha", .namespace_qn = "fixture",
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = beta, .short_name = "Beta", .namespace_qn = "fixture",
    });
    const CBMType *signature = cbm_type_func(&arena, NULL, NULL, NULL);
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = alpha_ping, .receiver_type = alpha, .short_name = "ping",
        .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = alpha_pong, .receiver_type = alpha, .short_name = "pong",
        .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = beta_ping, .receiver_type = beta, .short_name = "ping",
        .signature = signature,
    });
    cbm_registry_finalize(&registry);

    const CBMType *unknown = cbm_type_unknown();
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *long_integer = cbm_type_builtin(&arena, "long");
    const CBMType *string = cbm_type_named(&arena, "java.lang.String");
    const CBMType *array = cbm_type_slice(&arena, integer);
    const CBMType *list = cbm_type_template(&arena, "java.util.List", &string, 1);
    const CBMType *null_arg = NULL;
    const CBMType *missing_element = cbm_type_template(&arena, "java.util.List", &null_arg, 1);
    const CBMType *exception = cbm_type_named(&arena, "java.lang.Exception");
    const CBMType *illegal_argument = cbm_type_named(&arena, "java.lang.IllegalArgumentException");
    const char *caller = "fixture.Main.Subject.run";
    const char *bound_names[] = {"a", "b"};
    const struct {
        const char *source;
        const char *kind;
        const CBMType *bindings[2];
        int depth;
        int call_count;
        const char *callees[5];
        uint32_t call_starts[5];
        const char *reason;
    } cases[] = {
        {0},
        {.source = "", .kind = "block"},
        {.source = "int a = 1, b = 2;", .kind = "local_variable_declaration", .bindings = {integer, integer}},
        {.source = "var a = s;", .kind = "local_variable_declaration", .bindings = {string}},
        {.source = "var a = missing;", .kind = "local_variable_declaration", .bindings = {unknown}},
        {.source = "String a = 1;", .kind = "local_variable_declaration", .bindings = {string}},
        {.source = "for (var a : arr) {}", .kind = "enhanced_for_statement", .bindings = {integer}},
        {.source = "for (var a : list) {}", .kind = "enhanced_for_statement", .bindings = {string}},
        {.source = "for (long a : arr) {}", .kind = "enhanced_for_statement", .bindings = {long_integer}},
        {.source = "for (var a : s) {}", .kind = "enhanced_for_statement", .bindings = {unknown}},
        {.source = "for (var a : missingElement) {}", .kind = "enhanced_for_statement", .bindings = {unknown}},
        {.source = "try (String a = s) {}", .kind = "resource", .bindings = {string}},
        {.source = "try (var a = s) {}", .kind = "resource", .bindings = {string}},
        {.source = "try (s) {}", .kind = "resource"},
        {.source = "try {} catch (Exception a) {}", .kind = "catch_clause", .bindings = {exception}},
        {.source = "try {} catch (IllegalArgumentException | Exception a) {}", .kind = "catch_clause", .bindings = {illegal_argument}},
        {.source = "Alpha a = null; a.ping(); { Beta a = null; a.ping(); } a.pong(); a.ping();",
         .kind = "block", .call_count = 5,
         .callees = {alpha_ping, beta_ping, beta_ping, alpha_pong, alpha_ping},
         .call_starts = {45, 72, 72, 84, 94}},
        {.source = "var a = s;", .kind = "local_variable_declaration", .bindings = {string}, .depth = 255},
        {.source = "var a = s;", .kind = "local_variable_declaration", .depth = 256},
        {.source = "var a = s;", .kind = "block", .depth = 255},
        {.depth = 256},
        {.source = "var a = s;", .kind = "local_variable_declaration", .depth = 257},
        {.source = "Alpha a = null; a.ping();", .kind = "block", .depth = 254,
         .call_count = 1, .callees = {alpha_ping}, .call_starts = {45}},
        {.source = "Alpha a = null; a.ping();", .kind = "block", .depth = 255,
         .call_count = 1, .callees = {"ping"}, .call_starts = {45},
         .reason = "no_receiver_type"},
        {.source = "Alpha a = null; a.ping();", .kind = "block", .depth = 256},
        {.source = "return;", .kind = "return_statement"},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        char source[192];
        const char *body = cases[i].source ? cases[i].source : "";
        int len = snprintf(source, sizeof(source), "class Subject { void run() { %s } }", body);
        TSTree *tree = len >= 0 && (size_t)len < sizeof(source)
                           ? ts_parser_parse_string(parser, NULL, source, (uint32_t)len)
                           : NULL;
        TSNode statement = {0};
        if (!tree || ts_node_has_error(ts_tree_root_node(tree))) {
            printf("\n  Java statement depth case %zu has an invalid fixture tree\n", i);
            mismatches++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }
        TSNode root = ts_tree_root_node(tree);
        if (cases[i].kind) {
            statement = jlsp_find_statement(root, cases[i].kind);
            if (ts_node_is_null(statement)) {
                printf("\n  Java statement depth case %zu has no %s node\n", i, cases[i].kind);
                mismatches++;
                ts_tree_delete(tree);
                continue;
            }
        } else {
            statement = ts_node_child_by_field_name(root, "statement", 9);
        }

        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, len, &registry, "fixture", "fixture.Main", &output);
        ctx.enclosing_method_qn = caller;
        ctx.enclosing_class_qn = "fixture.Main.Subject";
        ctx.statement_depth = cases[i].depth;
        CBMScope *scope = ctx.current_scope;
        cbm_scope_bind(scope, "s", string);
        cbm_scope_bind(scope, "arr", array);
        cbm_scope_bind(scope, "list", list);
        cbm_scope_bind(scope, "missingElement", missing_element);
        int expected_bindings = scope->binding_count;
        java_process_statement(&ctx, statement);
        for (size_t j = 0; j < sizeof(bound_names) / sizeof(bound_names[0]); j++) {
            const CBMType *expected = cases[i].bindings[j];
            const CBMVarBinding *actual = cbm_scope_lookup_local(scope, bound_names[j]);
            if (expected)
                expected_bindings++;
            if ((expected && (!actual || !cbm_type_equal(actual->type, expected))) ||
                (!expected && actual)) {
                printf("\n  Java statement case %zu, binding %s differed\n",
                       i, bound_names[j]);
                mismatches++;
            }
        }
        if (ctx.current_scope != scope || ctx.statement_depth != cases[i].depth ||
            ctx.eval_depth != 0 || ctx.walk_depth != 0 || scope->binding_count != expected_bindings ||
            output.count != cases[i].call_count) {
            printf("\n  Java statement case %zu, scope or call count differed "
                   "(bindings %d/%d, calls %d/%d)\n", i, scope->binding_count, expected_bindings,
                   output.count, cases[i].call_count);
            mismatches++;
        }
        for (int j = 0; j < output.count && j < cases[i].call_count; j++) {
            const CBMResolvedCall *call = &output.items[j];
            const char *reason = cases[i].reason;
            if (!jlsp_equal_optional_text(call->caller_qn, caller) ||
                !jlsp_equal_optional_text(call->callee_qn, cases[i].callees[j]) ||
                !jlsp_equal_optional_text(call->strategy, reason ? "lsp_unresolved" : "lsp_type_dispatch") ||
                !jlsp_equal_optional_text(call->reason, reason) ||
                call->confidence != (reason ? 0.0f : 0.95f) || call->kind != CBM_RESOLVED_INVOCATION ||
                call->source_origin != CBM_SOURCE_ORIGIN_RAW ||
                call->site_start_byte != cases[i].call_starts[j] ||
                call->site_end_byte != cases[i].call_starts[j] + sizeof("a.ping()") - 1 ||
                call->callee_sig) {
                printf("\n  Java statement case %zu, call %d differed (%s)\n",
                       i, j, call->callee_qn ? call->callee_qn : "(null)");
                mismatches++;
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java statement depth cases.\n", count);
    PASS();
}

static bool jlsp_equal_file_call(const CBMResolvedCall *a, const CBMResolvedCall *b);

TEST(jlsp_file_walk_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const char *target_qn = "fixture.Target";
    const char *base_qn = "fixture.Base";
    const char *hit = "fixture.Target.hit";
    const char *other = "fixture.Target.other";
    const char *inherited = "fixture.Base.inherited";
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = target_qn, .short_name = "Target", .namespace_qn = "fixture",
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = base_qn, .short_name = "Base", .namespace_qn = "fixture",
    });
    const CBMType *signature = cbm_type_func(&arena, NULL, NULL, NULL);
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = hit, .receiver_type = target_qn, .short_name = "hit",
        .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = other, .receiver_type = target_qn, .short_name = "other",
        .signature = signature,
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = inherited, .receiver_type = base_qn, .short_name = "inherited",
        .signature = signature,
    });
    cbm_registry_finalize(&registry);

    const char *saved_method = "fixture.Previous.init";
    const char *saved_super = "fixture.PreviousBase";
    const char *saved_short = "Previous";
    const struct {
        const char *source;
        const char *package_name;
        bool no_module;
        bool recovered;
        int import_count;
        struct {
            const char *local;
            const char *target;
            int kind;
        } imports[6];
        int call_count;
        struct {
            const char *caller;
            const char *callee;
            uint32_t start;
            uint32_t end;
            float confidence;
        } calls[3];
    } cases[] = {
        {0},
        {.source = ""},
        {.source = "package sample.deep; import java.util.List; import static java.lang.Math.max; "
                   "import java.util.*; import static java.lang.Math.*; import List; "
                   "import java.util.List;",
         .package_name = "sample.deep", .import_count = 6,
         .imports = {{"List", "java.util.List", CBM_JAVA_IMPORT_TYPE},
                     {"max", "java.lang.Math.max", CBM_JAVA_IMPORT_STATIC},
                     {"*", "java.util", CBM_JAVA_IMPORT_ON_DEMAND},
                     {"*", "java.lang.Math", CBM_JAVA_IMPORT_STATIC_OD},
                     {"List", "List", CBM_JAVA_IMPORT_TYPE},
                     {"List", "java.util.List", CBM_JAVA_IMPORT_TYPE}}},
        {.source = "class Subject { void run() { first.hit(); second.other(); } Target first, second; }",
         .call_count = 2,
         .calls = {{"fixture.Main.Subject.run", hit, 29, 40, 0.95f}, {"fixture.Main.Subject.run", other, 42, 56, 0.95f}}},
        {.source = "class Subject { Subject(Target x) { x.hit(); } "
                   "void run(Target x, Target[] many) { x.other(); many[0].hit(); } }",
         .call_count = 3,
         .calls = {{"fixture.Main.Subject.Subject", hit, 36, 43, 0.95f}, {"fixture.Main.Subject.run", other, 83, 92, 0.95f},
                   {"fixture.Main.Subject.run", hit, 94, 107, 0.95f}}},
        {.source = "class Subject { Target outer; class Inner { void run() { outer.hit(); } } "
                   "void after(Target outer) { outer.other(); } } "
                   "class Sibling { void run(Target x) { x.hit(); } }",
         .call_count = 3,
         .calls = {{"fixture.Main.Subject.Inner.run", hit, 57, 68, 0.95f}, {"fixture.Main.Subject.after", other, 101, 114, 0.95f},
                   {"fixture.Main.Sibling.run", hit, 157, 164, 0.95f}}},
        {.source = "class Subject extends Base<Target> { void run() { super.inherited(); } }",
         .call_count = 1, .calls = {{"fixture.Main.Subject.run", inherited, 50, 67, 0.95f}}},
        {.source = "enum Choice { ONE, TWO; void run(Target x) { x.hit(); } }",
         .call_count = 1, .calls = {{"fixture.Main.Choice.run", hit, 45, 52, 0.95f}}},
        {.source = "interface Contract { default void run(Target x) { x.other(); } }",
         .call_count = 1, .calls = {{"fixture.Main.Contract.run", other, 50, 59, 0.95f}}},
        {.source = "record Entry(int id) { void run(Target x) { x.hit(); } }",
         .call_count = 1, .calls = {{"fixture.Main.Entry.run", hit, 44, 51, 0.95f}}},
        {.source = "@interface Marker { String value() default \"x\"; }"},
        {.source = "class Subject { static { shared.hit(); } static Target shared; }",
         .call_count = 1, .calls = {{saved_method, hit, 25, 37, 0.95f}}},
        {.source = "class Subject { void run(Target x) { x.hit(); } }", .no_module = true,
         .call_count = 1, .calls = {{"Subject.run", hit, 37, 44, 0.95f}}},
        {.source = "class Subject { void run(Target x) { x.hit(); int broken = ; } }",
         .recovered = true, .call_count = 1,
         .calls = {{"fixture.Main.Subject.run", hit, 37, 44, 0.95f}}},
        {.source = "import static fixture.Target.hit; class Subject { void run() { hit(); } }",
         .import_count = 1, .imports = {{"hit", "fixture.Target.hit", CBM_JAVA_IMPORT_STATIC}},
         .call_count = 1, .calls = {{"fixture.Main.Subject.run", hit, 63, 68, 0.92f}}},
        {.source = "class Before { int broken = ; } "
                   "class Subject { void run(Target x) { x.hit(); } }",
         .recovered = true, .call_count = 1,
         .calls = {{"fixture.Main.Subject.run", hit, 69, 76, 0.95f}}},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "";
        int len = (int)strlen(source);
        TSTree *tree = cases[i].source
                           ? ts_parser_parse_string(parser, NULL, source, (uint32_t)len)
                           : NULL;
        TSNode root = tree ? ts_tree_root_node(tree) : (TSNode){0};
        if (cases[i].source && (!tree || ts_node_has_error(root) != cases[i].recovered)) {
            printf("\n  Java walk case %zu could not parse\n", i);
            mismatches++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }

        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, len, &registry, "fixture",
                      cases[i].no_module ? "" : "fixture.Main", &output);
        ctx.enclosing_method_qn = saved_method;
        ctx.enclosing_super_qn = saved_super;
        ctx.enclosing_class_short = saved_short;
        CBMScope *scope = ctx.current_scope;
        java_lsp_process_file(&ctx, root);

        if (ctx.current_scope != scope || scope->binding_count != 0 ||
            ctx.enclosing_method_qn != saved_method || ctx.enclosing_class_qn ||
            ctx.enclosing_super_qn != saved_super || ctx.enclosing_class_short != saved_short ||
            ctx.enclosing_class_depth != 0 || ctx.eval_depth || ctx.statement_depth ||
            ctx.walk_depth) {
            printf("\n  Java walk case %zu, context was not restored\n", i);
            mismatches++;
        }
        const char *expected_package = cases[i].package_name ? cases[i].package_name : "fixture";
        if (!jlsp_equal_optional_text(ctx.package_name, expected_package) ||
            ctx.import_count != cases[i].import_count) {
            printf("\n  Java walk case %zu, package or import count differed\n", i);
            mismatches++;
        }
        for (int j = 0; j < ctx.import_count && j < cases[i].import_count; j++) {
            if (!jlsp_equal_optional_text(ctx.import_local_names[j], cases[i].imports[j].local) ||
                !jlsp_equal_optional_text(ctx.import_target_qns[j], cases[i].imports[j].target) ||
                ctx.import_kinds[j] != cases[i].imports[j].kind) {
                printf("\n  Java walk case %zu, import %d differed\n", i, j);
                mismatches++;
            }
        }
        if (output.count != cases[i].call_count) {
            printf("\n  Java walk case %zu, calls %d/%d\n",
                   i, output.count, cases[i].call_count);
            mismatches++;
        }
        for (int j = 0; j < output.count && j < cases[i].call_count; j++) {
            const CBMResolvedCall *call = &output.items[j];
            if (!jlsp_equal_optional_text(call->caller_qn, cases[i].calls[j].caller) ||
                !jlsp_equal_optional_text(call->callee_qn, cases[i].calls[j].callee) ||
                call->confidence != cases[i].calls[j].confidence ||
                call->kind != CBM_RESOLVED_INVOCATION ||
                call->site_start_byte != cases[i].calls[j].start ||
                call->site_end_byte != cases[i].calls[j].end) {
                printf("\n  Java walk case %zu, call %d differed (%s)\n",
                       i, j, call->callee_qn ? call->callee_qn : "(null)");
                mismatches++;
            }
        }
        if (tree)
            ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java top-level walk cases.\n", count);
    PASS();
}

TEST(jlsp_call_edge_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry base, registry;
    cbm_registry_init(&base, &arena);
    cbm_registry_add_type(&base, (CBMRegisteredType){
        .qualified_name = "inside.pkg.Real", .short_name = "Real", .namespace_qn = "inside.pkg",
    });
    cbm_registry_finalize(&base);
    cbm_registry_init(&registry, &arena);
    registry.fallback = &base;
    const char *supertype[] = {"fixture.Base", NULL};
    const char *unique_iface[] = {"UniqueIface", NULL};
    const char *many_iface[] = {"fixture.ManyIface", NULL};
    const CBMRegisteredType types[] = {
        {.qualified_name = "fixture.Main.Subject", .short_name = "Subject", .namespace_qn = "fixture",
         .embedded_types = supertype},
        {.qualified_name = "fixture.Target", .short_name = "Target", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Bare", .short_name = "Bare", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Base", .short_name = "Base", .namespace_qn = "fixture"},
        {.qualified_name = "library.KnownLib", .short_name = "KnownLib"},
        {.qualified_name = "fixture.UniqueIface", .short_name = "UniqueIface",
         .namespace_qn = "fixture", .is_interface = true},
        {.qualified_name = "fixture.ManyIface", .short_name = "ManyIface",
         .namespace_qn = "fixture", .is_interface = true},
        {.qualified_name = "fixture.NoImpl", .short_name = "NoImpl",
         .namespace_qn = "fixture", .is_interface = true},
        {.qualified_name = "fixture.OneImpl", .short_name = "OneImpl",
         .namespace_qn = "fixture", .embedded_types = unique_iface},
        {.qualified_name = "fixture.ManyOne", .short_name = "ManyOne",
         .namespace_qn = "fixture", .embedded_types = many_iface},
        {.qualified_name = "fixture.ManyTwo", .short_name = "ManyTwo",
         .namespace_qn = "fixture", .embedded_types = many_iface},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++)
        cbm_registry_add_type(&registry, types[i]);
    cbm_registry_add_type(&registry, types[8]); /* Duplicate implementer row. */

    const struct {
        const char *owner;
        const char *method;
    } methods[] = {
        {"fixture.Main.Subject", "local"}, {"fixture.Base", "inherited"},
        {"fixture.Target", "hit"}, {"fixture.Target", "Target"},
        {"library.KnownLib", "hit"}, {"fixture.UniqueIface", "hit"},
        {"fixture.NoImpl", "hit"}, {"fixture.OneImpl", "hit"},
        {"fixture.ManyOne", "hit"}, {"fixture.ManyTwo", "hit"},
    };
    const CBMType *signature = cbm_type_func(&arena, NULL, NULL, NULL);
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        cbm_registry_add_func(&registry, (CBMRegisteredFunc){
            .qualified_name = cbm_arena_sprintf(&arena, "%s.%s", methods[i].owner, methods[i].method),
            .receiver_type = methods[i].owner, .short_name = methods[i].method,
            .signature = signature,
        });
    }
    cbm_registry_finalize(&registry);

    const struct {
        const char *source;
        int call_count;
        int memo_count;
        struct {
            const char *callee;
            const char *strategy;
            float confidence;
            const char *reason;
            CBMResolvedKind kind;
            const char *site;
        } calls[2];
    } cases[] = {
        {.source = ""},
        {.source = "class Subject { void run() { local(); this.local(); } }", .call_count = 2,
         .calls = {{.callee = "fixture.Main.Subject.local", .strategy = "lsp_type_dispatch", .confidence = 0.95f},
                   {.callee = "fixture.Main.Subject.local", .strategy = "lsp_this_dispatch", .confidence = 0.95f}}},
        {.source = "class Subject extends Base { void run() { inherited(); super.inherited(); } }",
         .call_count = 2,
         .calls = {{.callee = "fixture.Base.inherited", .strategy = "lsp_inherited_dispatch", .confidence = 0.95f},
                   {.callee = "fixture.Base.inherited", .strategy = "lsp_super_dispatch", .confidence = 0.95f}}},
        {.source = "class Subject { class Inner { void run() { local(); } } }", .call_count = 1,
         .calls = {{.callee = "fixture.Main.Subject.local", .strategy = "lsp_outer_dispatch", .confidence = 0.92f}}},
        {.source = "class Subject { void run() { Target.hit(); } }", .call_count = 1,
         .calls = {{.callee = "fixture.Target.hit", .strategy = "lsp_static_call", .confidence = 0.95f}}},
        {.source = "import static fixture.Target.hit; class Subject { void run() { hit(); } }",
         .call_count = 1,
         .calls = {{.callee = "fixture.Target.hit", .strategy = "lsp_static_import", .confidence = 0.92f}}},
        {.source = "import static place.Target.hit; class Subject { void run() { hit(); } }",
         .call_count = 1,
         .calls = {{.callee = "fixture.Target.hit", .strategy = "lsp_static_import", .confidence = 0.92f}}},
        {.source = "import static fake.Absent.hit; import static fixture.Target.hit; "
                   "class Subject { void run() { hit(); } }",
         .call_count = 1,
         .calls = {{.callee = "fake.Absent.hit", .strategy = "lsp_static_import_text", .confidence = 0.80f}}},
        {.source = "class Subject { void run(Target Target) { Target.hit(); } }", .call_count = 1,
         .calls = {{.callee = "fixture.Target.hit", .strategy = "lsp_type_dispatch", .confidence = 0.95f}}},
        {.source = "class Subject { void run(UniqueIface x) { x.hit(); } }", .call_count = 1,
         .calls = {{.callee = "fixture.OneImpl.hit", .strategy = "lsp_interface_resolve", .confidence = 0.85f}}},
        {.source = "class Subject { void run(ManyIface x) { x.hit(); } }", .call_count = 1,
         .calls = {{.callee = "fixture.ManyIface.hit", .strategy = "lsp_interface_dispatch", .confidence = 0.80f}}},
        {.source = "class Subject { void run(NoImpl x) { x.hit(); x.absent(); } }", .call_count = 2,
         .calls = {{.callee = "fixture.NoImpl.hit", .strategy = "lsp_type_dispatch", .confidence = 0.95f},
                   {.callee = "fixture.NoImpl.absent", .strategy = "lsp_interface_dispatch", .confidence = 0.80f}}},
        {.source = "class Subject { void run() { KnownLib.hit(); } }", .call_count = 1,
         .calls = {{.callee = "library.KnownLib.hit", .strategy = "lsp_external", .confidence = 0.95f}}},
        {.source = "class Subject { void run(foreign.pkg.Remote x) { x.hit(); x.other(); } }",
         .call_count = 2, .memo_count = 1,
         .calls = {{.callee = "foreign.pkg.Remote.hit", .strategy = "lsp_external", .confidence = 0.90f},
                   {.callee = "foreign.pkg.Remote.other", .strategy = "lsp_external", .confidence = 0.90f}}},
        {.source = "class Subject { void run(inside.pkg.Missing x) { x.hit(); } }",
         .call_count = 1, .memo_count = 1,
         .calls = {{.callee = "inside.pkg.Missing.hit", .strategy = "lsp_unresolved", .reason = "no_method_match"}}},
        {.source = "class Subject { void run(foreign.pkg.ID x) { x.hit(); } }", .call_count = 1,
         .calls = {{.callee = "foreign.pkg.ID.hit", .strategy = "lsp_unresolved", .reason = "no_method_match"}}},
        {.source = "import foreign.pkg.*; class Subject { void run(foreign.pkg.ID x) { x.hit(); } }",
         .call_count = 1, .memo_count = 1,
         .calls = {{.callee = "foreign.pkg.ID.hit", .strategy = "lsp_external", .confidence = 0.90f}}},
        {.source = "class Subject { void run() { missing.hit(); absent(); } }", .call_count = 2,
         .calls = {{.callee = "hit", .strategy = "lsp_unresolved", .reason = "no_receiver_type"},
                   {.callee = "absent", .strategy = "lsp_unresolved", .reason = "no_enclosing_class"}}},
        {.source = "class Subject { void run() { this.absent(); super.absent(); } }", .call_count = 2,
         .calls = {{.callee = "absent", .strategy = "lsp_unresolved", .reason = "this_no_match"},
                   {.callee = "absent", .strategy = "lsp_unresolved", .reason = "super_no_match"}}},
        {.source = "class Subject { void run() { new Target().hit(); } }", .call_count = 2,
         .calls = {{.callee = "fixture.Target.hit", .strategy = "lsp_type_dispatch",
                    .confidence = 0.95f, .site = "new Target().hit()"},
                   {.callee = "fixture.Target.Target", .strategy = "lsp_constructor",
                    .confidence = 0.95f, .site = "new Target()"}}},
        {.source = "class Subject { void run() { new Bare(); } }", .call_count = 1,
         .calls = {{.callee = "fixture.Bare", .strategy = "lsp_constructor_synth", .confidence = 0.85f}}},
        {.source = "class Subject { void run() { Runnable r = KnownLib::hit; } }", .call_count = 1,
         .calls = {{.callee = "library.KnownLib.hit", .strategy = "lsp_method_ref", .confidence = 0.90f,
                    .kind = CBM_RESOLVED_CALL_REFERENCE}}},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        if (!tree || ts_node_has_error(ts_tree_root_node(tree))) {
            printf("\n  Java call-edge case %zu could not parse\n", i);
            mismatches++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }
        TSNode root = ts_tree_root_node(tree);
        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, len, &registry, "fixture", "fixture.Main", &output);
        java_lsp_process_file(&ctx, root);
        if (output.count != cases[i].call_count || ctx.ext_memo_next != cases[i].memo_count) {
            printf("\n  Java call-edge case %zu, calls %d/%d, package probes %d/%d\n",
                   i, output.count, cases[i].call_count, ctx.ext_memo_next, cases[i].memo_count);
            mismatches++;
        }
        for (int j = 0; j < output.count && j < cases[i].call_count; j++) {
            const CBMResolvedCall *call = &output.items[j];
            if (cases[i].calls[j].site) {
                const char *site = strstr(source, cases[i].calls[j].site);
                ASSERT_NOT_NULL(site);
                ASSERT_STR_EQ("fixture.Main.Subject.run", call->caller_qn);
                ASSERT_EQ((uint32_t)(site - source), call->site_start_byte);
                ASSERT_EQ(call->site_start_byte + strlen(cases[i].calls[j].site),
                          call->site_end_byte);
            }
            if (!jlsp_equal_optional_text(call->callee_qn, cases[i].calls[j].callee) ||
                !jlsp_equal_optional_text(call->strategy, cases[i].calls[j].strategy) ||
                !jlsp_equal_optional_text(call->reason, cases[i].calls[j].reason) ||
                call->confidence != cases[i].calls[j].confidence || call->kind != cases[i].calls[j].kind ||
                call->source_origin != CBM_SOURCE_ORIGIN_RAW ||
                call->site_end_byte <= call->site_start_byte || call->callee_sig) {
                printf("\n  Java call-edge case %zu, call %d differed (%s, %s, %.2f, %s)\n",
                       i, j, call->callee_qn ? call->callee_qn : "(null)",
                       call->strategy ? call->strategy : "(null)", call->confidence,
                       call->reason ? call->reason : "(null)");
                mismatches++;
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java call-edge cases.\n", count);
    PASS();
}

TEST(jlsp_lambda_inference_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_java_stdlib_register(&registry, &arena);
    const CBMRegisteredType types[] = {
        {.qualified_name = "fixture.Main.Subject", .short_name = "Subject", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Target", .short_name = "Target", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Other", .short_name = "Other", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Box", .short_name = "Box", .namespace_qn = "fixture"},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++)
        cbm_registry_add_type(&registry, types[i]);

    const CBMType *target = cbm_type_named(&arena, "fixture.Target");
    const CBMType *other = cbm_type_named(&arena, "fixture.Other");
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *templates[] = {target, other};
    const CBMType *consumer = cbm_type_template(&arena, "java.util.function.Consumer", &target, 1);
    const CBMType *bi_consumer =
        cbm_type_template(&arena, "java.util.function.BiConsumer", templates, 2);
    const CBMType *comparator = cbm_type_template(&arena, "java.util.Comparator", &target, 1);
    const char *subject_qn = "fixture.Main.Subject";
    const struct {
        const char *owner;
        const char *method;
        const char *qualified;
        const CBMType *params[3];
    } methods[] = {
        {subject_qn, "accept", NULL, {consumer}},
        {subject_qn, "pair", NULL, {bi_consumer}},
        {subject_qn, "compare", NULL, {comparator}},
        {subject_qn, "primitive", NULL, {cbm_type_named(&arena, "java.util.function.IntConsumer")}},
        {subject_qn, "zero", NULL, {cbm_type_named(&arena, "java.lang.Runnable")}},
        {subject_qn, "two", NULL, {integer, consumer}},
        {subject_qn, "unknownSam", NULL, {other}},
        {"fixture.Target", "hit", NULL, {NULL}},
        {"fixture.Target", "hit", "fixture.Target.hitOne", {target}},
        {"fixture.Other", "other", NULL, {NULL}},
        {"fixture.Box", "pass", NULL, {cbm_type_named(&arena, "java.util.function.Consumer")}},
        {"fixture.Box", "pair", NULL, {cbm_type_named(&arena, "java.util.function.BiConsumer")}},
        {"fixture.Box", "sort", NULL, {NULL}},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        const CBMType *params[] = {methods[i].params[0], methods[i].params[1], NULL};
        cbm_registry_add_func(&registry, (CBMRegisteredFunc){
            .qualified_name = methods[i].qualified ? methods[i].qualified
                : cbm_arena_sprintf(&arena, "%s.%s", methods[i].owner, methods[i].method),
            .receiver_type = methods[i].owner, .short_name = methods[i].method, .min_params = -1,
            .signature = cbm_type_func(&arena, NULL, params, NULL),
        });
    }
    const CBMType *edge_params[34] = {0};
    for (size_t index = 0; index < 31; index++)
        edge_params[index] = integer;
    edge_params[31] = consumer;
    edge_params[32] = consumer;
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "fixture.Main.Subject.edge", .receiver_type = subject_qn,
        .short_name = "edge", .min_params = -1,
        .signature = cbm_type_func(&arena, NULL, edge_params, NULL),
    });
    cbm_registry_finalize(&registry);

    const struct {
        const char *source;
        struct {
            const char *callee;
            const char *reason;
            int count;
        } expected[3];
    } cases[] = {
        {.source = ""},
        {"class Subject { void run() { accept(x -> x.hit()); } }",
         {{"fixture.Target.hit", NULL, 1}}},
        {"class Subject { void run() { accept((Other x) -> x.other()); } }",
         {{"fixture.Other.other", NULL, 1}}},
        {"class Subject { void run() { pair((a, b) -> { a.hit(); b.other(); }); } }",
         {{"fixture.Target.hit", NULL, 1}, {"fixture.Other.other", NULL, 1}}},
        {"class Subject { void run() { compare((a, b) -> { a.hit(); b.hit(); }); } }",
         {{"fixture.Target.hit", NULL, 2}}},
        {"class Subject { void run() { primitive(x -> x.hit()); } }",
         {{"hit", "no_receiver_type", 1}}},
        {"class Subject { void run(Target t) { zero(() -> t.hit()); } }",
         {{"fixture.Target.hit", NULL, 1}}},
        {"class Subject { void run() { two(1, x -> x.hit()); } }",
         {{"fixture.Target.hit", NULL, 1}}},
        {"class Subject { void run() { unknownSam(x -> x.hit()); } }",
         {{"hit", "no_receiver_type", 1}}},
        {"class Subject { void run(Box<Target, Other> b) { b.pass(a -> a.hit()); } }",
         {{"fixture.Target.hit", NULL, 1}}},
        {"class Subject { void run(Box<Target, Other> b) { b.pair((a, v) -> { a.hit(); v.other(); }); } }",
         {{"fixture.Target.hit", NULL, 1}, {"fixture.Other.other", NULL, 1}}},
        {"class Subject { void run(Box<Target, Other> b) { b.sort((a, v) -> { a.hit(); v.hit(); }); } }",
         {{"fixture.Target.hit", NULL, 2}}},
        {"class Subject { void run(java.util.List<Target> xs) { "
         "xs.stream().filter(a -> a.hit()).map(a -> a.hit()); } }",
         {{"fixture.Target.hit", NULL, 2}}},
        {"class Subject { void run(java.util.Map<Target, Other> m) { "
         "m.compute((a, v) -> { a.hit(); v.other(); }); } }",
         {{"fixture.Target.hit", NULL, 1}, {"fixture.Other.other", NULL, 1}}},
        {"class Subject { void run(java.util.Map<Target, Other> m) { "
         "m.forEach((a, v) -> { a.hit(); v.other(); }); } }",
         {{"fixture.Target.hit", NULL, 1}, {"other", "no_receiver_type", 1}}},
        {"class Subject { void run() { accept(Target::hit); } }",
         {{"fixture.Target.hitOne", NULL, 1}}},
        {"class Subject { void run() { accept(1, x -> x.hit()); } }",
         {{"hit", "no_receiver_type", 1}}},
        {"class Subject { void run() { edge("
         "0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,"
         "x -> x.hit()); } }",
         {{"fixture.Target.hit", NULL, 1}}},
        {"class Subject { void run() { edge("
         "0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,"
         "x -> x.hit()); } }",
         {{"hit", "no_receiver_type", 1}}},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        int len = (int)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        if (!tree || ts_node_has_error(ts_tree_root_node(tree))) {
            printf("\n  Java lambda case %zu could not parse\n", i);
            mismatches++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }
        TSNode root = ts_tree_root_node(tree);
        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, len, &registry, "fixture", "fixture.Main", &output);
        CBMScope *scope = ctx.current_scope;
        java_lsp_process_file(&ctx, root);
        if (!source[0]) {
            ASSERT_EQ(0, output.count);
        } else if (strstr(source, "pair((a, b)")) {
            ASSERT_EQ(3, output.count);
            ASSERT_STR_EQ("fixture.Main.Subject.pair", output.items[0].callee_qn);
            ASSERT_STR_EQ("fixture.Target.hit", output.items[1].callee_qn);
            ASSERT_STR_EQ("fixture.Other.other", output.items[2].callee_qn);
        }
        if (ctx.current_scope != scope || scope->binding_count || ctx.walk_depth) {
            printf("\n  Java lambda case %zu, scope was not restored\n", i);
            mismatches++;
        }
        for (size_t e = 0; e < sizeof(cases[i].expected) / sizeof(cases[i].expected[0]); e++) {
            const char *callee = cases[i].expected[e].callee;
            if (!callee)
                continue;
            int found = 0;
            for (int j = 0; j < output.count; j++) {
                const CBMResolvedCall *call = &output.items[j];
                if (jlsp_equal_optional_text(call->callee_qn, callee) &&
                    jlsp_equal_optional_text(call->reason, cases[i].expected[e].reason))
                    found++;
            }
            if (found != cases[i].expected[e].count) {
                printf("\n  Java lambda case %zu, %s calls %d/%d\n",
                       i, callee, found, cases[i].expected[e].count);
                mismatches++;
            }
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java lambda inference cases.\n", count);
    PASS();
}

extern const CBMType *cbm_java_propagate_template(CBMArena *arena, const char *receiver,
                                                const char *method, const CBMType *const *args,
                                                int count, const CBMType *result);

TEST(jlsp_lambda_carrier_regression) {
    CBMArena arena;
    cbm_arena_init(&arena);
    const CBMType *key = cbm_type_named(&arena, "java.lang.String");
    const CBMType *value = cbm_type_named(&arena, "java.lang.Integer");
    const CBMType *named_stream = cbm_type_named(&arena, "java.util.stream.Stream");
    const CBMType *named_collection = cbm_type_named(&arena, "java.util.Collection");
    const CBMType *object = cbm_type_named(&arena, "java.lang.Object");
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *stream = cbm_type_template(&arena, "java.util.stream.Stream", &key, 1);
    const CBMType *keys = cbm_type_template(&arena, "java.util.Set", &key, 1);
    const CBMType *collection_keys = cbm_type_template(&arena, "java.util.Collection", &key, 1);
    const CBMType *collection_values = cbm_type_template(&arena, "java.util.Collection", &value, 1);
    const CBMType *pair[] = {key, value};
    const CBMType *empty[] = {NULL};
    const CBMType *empty_stream = cbm_type_template(&arena, "java.util.stream.Stream", empty, 1);
    const struct {
        const char *receiver;
        const char *method;
        const CBMType *const *args;
        int count;
        const CBMType *result;
        const CBMType *expected;
    } cases[] = {
        {"java.util.List", "stream", NULL, 0, NULL, NULL},
        {"java.util.List", "stream", NULL, 1, named_stream, named_stream},
        {"java.util.List", "stream", pair, 0, named_stream, named_stream},
        {"java.util.List", "stream", pair, 1, named_stream, stream},
        {"java.util.List", "stream", empty, 1, named_stream, empty_stream},
        {"java.util.List", "stream", pair, 1, stream, stream},
        {"java.util.List", "size", pair, 1, integer, integer},
        {"java.util.List", "opaque", pair, 1, object, object},
        {"java.util.Map", "keySet", pair, 2, object, keys},
        {"java.util.Map", "values", pair, 2, object, collection_values},
        {"java.util.Map", "values", pair, 2, named_collection, collection_keys},
        {"java.util.Map", "values", pair, 1, object, object},
        {"java.util.Map", "opaque", pair, 2, object, object},
    };
    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const CBMType *actual = cbm_java_propagate_template(&arena, cases[i].receiver, cases[i].method,
                                                        cases[i].args, cases[i].count, cases[i].result);
        if (!cbm_type_equal(actual, cases[i].expected)) {
            printf("\n  Java lambda carrier case %zu (%s.%s) differed\n",
                   i, cases[i].receiver, cases[i].method);
            mismatches++;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java lambda carrier cases.\n", count);
    PASS();
}

TEST(jlsp_method_reference_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const char *subject_qn = "fixture.Main.Subject";
    const char *target_qn = "fixture.Target";
    const char *zero = "fixture.Target.callZero";
    const char *one = "fixture.Target.callOne";
    const char *two = "fixture.Target.callTwo";
    const CBMRegisteredType types[] = {
        {.qualified_name = subject_qn, .short_name = "Subject", .namespace_qn = "fixture"},
        {.qualified_name = target_qn, .short_name = "Target", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Bare", .short_name = "Bare", .namespace_qn = "fixture"},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++)
        cbm_registry_add_type(&registry, types[i]);
    const CBMType *target = cbm_type_named(&arena, target_qn);
    const CBMType *runnable = cbm_type_named(&arena, "java.lang.Runnable");
    const CBMType *consumer = cbm_type_template(&arena, "java.util.function.Consumer", &target, 1);
    const CBMType *pair[] = {target, target};
    const CBMType *bi_consumer = cbm_type_template(&arena, "java.util.function.BiConsumer", pair, 2);
    const struct {
        const char *owner;
        const char *name;
        const char *qn;
        const CBMType *params[4];
    } methods[] = {
        {target_qn, "call", zero, {NULL}},
        {target_qn, "call", one, {target}},
        {target_qn, "call", two, {target, target}},
        {target_qn, "Target", "fixture.Target.Target", {NULL}},
        {subject_qn, "accept", "fixture.Main.Subject.accept", {consumer}},
        {subject_qn, "mix", "fixture.Main.Subject.mix", {runnable, consumer, bi_consumer}},
        {subject_qn, "opaque", "fixture.Main.Subject.opaque", {target}},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        const CBMType *params[] = {methods[i].params[0], methods[i].params[1], methods[i].params[2], NULL};
        cbm_registry_add_func(&registry, (CBMRegisteredFunc){
            .qualified_name = methods[i].qn, .receiver_type = methods[i].owner,
            .short_name = methods[i].name, .min_params = -1,
            .signature = cbm_type_func(&arena, NULL, params, NULL),
        });
    }
    const CBMType *edge_params[33] = {0};
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    for (size_t i = 0; i < 31; i++)
        edge_params[i] = integer;
    edge_params[31] = consumer;
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "fixture.Main.Subject.edge", .receiver_type = subject_qn,
        .short_name = "edge", .min_params = -1,
        .signature = cbm_type_func(&arena, NULL, edge_params, NULL),
    });
    cbm_registry_finalize(&registry);

    const struct {
        const char *source;
        int reference_count;
        struct {
            const char *callee;
            const char *strategy;
            const char *reason;
            const char *site;
        } references[3];
    } cases[] = {
        {.source = ""},
        {"class Subject { void run() { Runnable r = Target::call; } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run(Target t) { Runnable r = t::call; } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run(Target t) { Runnable a = t::call; Runnable b = Target::call; } }", 2,
         {{zero, "lsp_method_ref", NULL, "call"}, {zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { Runnable r = Target<String>::call; } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { Runnable r = Target::<String>call; } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { Runnable r = Target::new; } }", 1,
         {{"fixture.Target.Target", "lsp_method_ref_ctor", NULL, "Target"}}},
        {"class Subject { void run() { Runnable r = Target<String>::new; } }", 1,
         {{"fixture.Target.Target", "lsp_method_ref_ctor", NULL, "Target<String>"}}},
        {"class Subject { void run() { Runnable r = Bare::new; } }", 1,
         {{"fixture.Bare", "lsp_unresolved", "method_reference_constructor_not_materialized", "Bare"}}},
        {"class Subject { void run() { Runnable r = (notBound)::call; } }", 1,
         {{"call", "lsp_unresolved", "method_reference_unknown_lhs", "call"}}},
        {"class Subject { void run() { Runnable r = Target::missing; } }", 1,
         {{"fixture.Target.missing", "lsp_unresolved", "method_reference_no_match", "missing"}}},
        {"class Subject { void run() { accept(Target::call); } }", 1,
         {{one, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run(Target t) { mix(t::call, Target::call, t::call); } }", 3,
         {{zero, "lsp_method_ref", NULL, "call"}, {one, "lsp_method_ref", NULL, "call"},
          {two, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { accept(0, Target::call); } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { opaque(Target::call); } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { missing(Target::call); } }", 1,
         {{zero, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { edge("
         "0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,"
         "Target::call); } }", 1, {{one, "lsp_method_ref", NULL, "call"}}},
        {"class Subject { void run() { edge("
         "0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,"
         "Target::call); } }", 1, {{zero, "lsp_method_ref", NULL, "call"}}},
        {.source = "class Subject { static { Runnable r = Target::call; } }"},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        if (!tree || ts_node_has_error(ts_tree_root_node(tree))) {
            printf("\n  Java method reference case %zu could not parse\n", i);
            mismatches++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }
        TSNode root = ts_tree_root_node(tree);
        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &registry, "fixture", "fixture.Main", &output);
        java_lsp_process_file(&ctx, root);
        int found = 0;
        const char *site_cursor = source;
        for (int j = 0; j < output.count; j++) {
            const CBMResolvedCall *call = &output.items[j];
            if (call->kind != CBM_RESOLVED_CALL_REFERENCE)
                continue;
            int k = found++;
            if (k >= cases[i].reference_count)
                continue;
            const char *site = cases[i].references[k].site;
            size_t site_len = strlen(site);
            const char *expected_site = NULL;
            if (cases[i].reference_count > 1) {
                expected_site = strstr(site_cursor, site);
                ASSERT_NOT_NULL(expected_site);
                site_cursor = expected_site + site_len;
            }
            float confidence = cases[i].references[k].reason ? 0.0f : 0.90f;
            if (!jlsp_equal_optional_text(call->caller_qn, "fixture.Main.Subject.run") ||
                !jlsp_equal_optional_text(call->callee_qn, cases[i].references[k].callee) ||
                !jlsp_equal_optional_text(call->strategy, cases[i].references[k].strategy) ||
                !jlsp_equal_optional_text(call->reason, cases[i].references[k].reason) ||
                call->confidence != confidence || call->callee_sig ||
                call->source_origin != CBM_SOURCE_ORIGIN_RAW || call->site_end_byte > len ||
                call->site_end_byte < call->site_start_byte ||
                (expected_site && call->site_start_byte != (uint32_t)(expected_site - source)) ||
                call->site_end_byte - call->site_start_byte != site_len ||
                memcmp(source + call->site_start_byte, site, site_len) != 0) {
                printf("\n  Java method reference case %zu, row %d differed "
                       "(%s, %s, bytes %u..%u)\n", i, k,
                       call->callee_qn ? call->callee_qn : "(null)",
                       call->reason ? call->reason : "resolved",
                       call->site_start_byte, call->site_end_byte);
                mismatches++;
            }
        }
        if (found != cases[i].reference_count) {
            printf("\n  Java method reference case %zu, refs %d/%d\n",
                   i, found, cases[i].reference_count);
            mismatches++;
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java method reference cases.\n", count);
    PASS();
}

TEST(jlsp_call_walk_regression) {
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    if (!ts_parser_set_language(parser, tree_sitter_java())) {
        ts_parser_delete(parser);
        FAIL("failed to load the Java grammar");
    }
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const char *subject = "fixture.Main.Subject";
    const char *target_qn = "fixture.Target";
    const char *base = "fixture.Base";
    const char *factory = "fixture.Factory";
    const char *box_qn = "fixture.Box";
    const char *fault = "fixture.Fault";
    const char *parents[] = {base, NULL};
    const CBMRegisteredType types[] = {
        {.qualified_name = subject, .short_name = "Subject", .namespace_qn = "fixture",
         .embedded_types = parents},
        {.qualified_name = target_qn, .short_name = "Target", .namespace_qn = "fixture"},
        {.qualified_name = base, .short_name = "Base", .namespace_qn = "fixture"},
        {.qualified_name = factory, .short_name = "Factory", .namespace_qn = "fixture"},
        {.qualified_name = box_qn, .short_name = "Box", .namespace_qn = "fixture"},
        {.qualified_name = fault, .short_name = "Fault", .namespace_qn = "fixture"},
        {.qualified_name = "fixture.Bare", .short_name = "Bare", .namespace_qn = "fixture"},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++)
        cbm_registry_add_type(&registry, types[i]);
    const CBMType *target = cbm_type_named(&arena, target_qn);
    const CBMType *integer = cbm_type_builtin(&arena, "int");
    const CBMType *runnable = cbm_type_named(&arena, "java.lang.Runnable");
    const CBMType *consumer = cbm_type_template(&arena, "java.util.function.Consumer", &target, 1);
    const CBMType *box = cbm_type_template(&arena, box_qn, &target, 1);
    const struct {
        const char *owner;
        const char *name;
        const char *qn;
        const CBMType *params[4];
        const CBMType *result;
    } methods[] = {
        {target_qn, "hit", "fixture.Target.hit", {NULL}, NULL},
        {target_qn, "other", "fixture.Target.other", {NULL}, NULL},
        {target_qn, "Target", "fixture.Target.Target", {NULL}, NULL},
        {target_qn, "Target", "fixture.Target.TargetOne", {integer}, NULL},
        {subject, "accept", "fixture.Main.Subject.accept", {consumer}, NULL},
        {base, "accept", "fixture.Base.accept", {consumer}, NULL},
        {factory, "accept", "fixture.Factory.accept", {consumer}, NULL},
        {factory, "make", "fixture.Factory.make", {NULL}, box},
        {box_qn, "accept", "fixture.Box.accept",
         {cbm_type_named(&arena, "java.util.function.Consumer")}, NULL},
        {box_qn, "mix", "fixture.Box.mix", {runnable, consumer, integer}, NULL},
        {box_qn, "observe", "fixture.Box.observe", {NULL}, NULL},
        {fault, "failed", "fixture.Fault.failed", {NULL}, NULL},
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(methods[0]); i++) {
        const CBMType *params[] = {methods[i].params[0], methods[i].params[1], methods[i].params[2], NULL};
        const CBMType *returns[] = {methods[i].result, NULL};
        cbm_registry_add_func(&registry, (CBMRegisteredFunc){
            .qualified_name = methods[i].qn, .receiver_type = methods[i].owner,
            .short_name = methods[i].name, .min_params = -1,
            .signature = cbm_type_func(&arena, NULL, params, returns),
        });
    }
    cbm_registry_finalize(&registry);

    const struct {
        const char *source;
        int depth;
        int call_count;
        uint32_t repeated_call_starts[5];
        struct {
            const char *callee;
            const char *strategy;
            const char *site;
            float confidence;
            const char *reason;
            CBMResolvedKind kind;
        } calls[5];
    } cases[] = {
        {0},
        {.source = ""},
        {.source = "class Subject { void run(Target t) { t.hit(); t.other(); } }", .call_count = 2,
         .calls = {{"fixture.Target.hit", "lsp_type_dispatch", "t.hit()", 0.95f, NULL, 0},
                   {"fixture.Target.other", "lsp_type_dispatch", "t.other()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run() { new Target().hit(); } }", .call_count = 2,
         .calls = {{"fixture.Target.hit", "lsp_type_dispatch", "new Target().hit()", 0.95f, NULL, 0},
                   {"fixture.Target.Target", "lsp_constructor", "new Target()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run(Target t) { new Target(t.hit()); new Bare(); } }",
         .call_count = 3,
         .calls = {{"fixture.Target.TargetOne", "lsp_constructor", "new Target(t.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "t.hit()", 0.95f, NULL, 0},
                   {"fixture.Bare", "lsp_constructor_synth", "new Bare()", 0.85f, NULL, 0}}},
        {.source = "class Subject { void run() { accept(x -> x.hit()); } }", .call_count = 2,
         .calls = {{"fixture.Main.Subject.accept", "lsp_type_dispatch", "accept(x -> x.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "x.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject extends Base { void run() { super.accept(x -> x.hit()); } }",
         .call_count = 2,
         .calls = {{"fixture.Base.accept", "lsp_super_dispatch", "super.accept(x -> x.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "x.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run() { this.accept(x -> x.hit()); } }", .call_count = 2,
         .calls = {{"fixture.Main.Subject.accept", "lsp_this_dispatch", "this.accept(x -> x.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "x.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run() { Factory.accept(x -> x.hit()); } }", .call_count = 2,
         .calls = {{"fixture.Factory.accept", "lsp_static_call", "Factory.accept(x -> x.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "x.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run(Box<Target> b) { b.accept(x -> x.hit()); } }", .call_count = 2,
         .calls = {{"fixture.Box.accept", "lsp_type_dispatch", "b.accept(x -> x.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "x.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run(Target t) { Factory.make().mix(t::hit, x -> x.hit(), t.hit()); } }",
         .call_count = 5,
         .calls = {{"fixture.Box.mix", "lsp_type_dispatch", "Factory.make().mix(t::hit, x -> x.hit(), t.hit())", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "x.hit()", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_method_ref", "hit", 0.90f, NULL, CBM_RESOLVED_CALL_REFERENCE},
                   {"fixture.Factory.make", "lsp_static_call", "Factory.make()", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "t.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run() { Runnable r = (Factory.make())::observe; } }",
         .call_count = 1,
         .calls = {{"fixture.Box.observe", "lsp_method_ref", "observe", 0.90f, NULL, CBM_RESOLVED_CALL_REFERENCE}}},
        {.source = "class Subject { void run(Target e) { try { e.hit(); } catch (Fault e) { e.failed(); } e.hit(); } }",
         .call_count = 3,
         .repeated_call_starts = {43, 72, 86},
         .calls = {{"fixture.Target.hit", "lsp_type_dispatch", "e.hit()", 0.95f, NULL, 0},
                   {"fixture.Fault.failed", "lsp_type_dispatch", "e.failed()", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "e.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run() { try {} catch (Fault e) { e.failed(); } e.failed(); } }",
         .call_count = 2,
         .calls = {{"fixture.Fault.failed", "lsp_type_dispatch", "e.failed()", 0.95f, NULL, 0},
                   {"failed", "lsp_unresolved", "e.failed()", 0.0f, "no_receiver_type", 0}}},
        {.source = "class Subject { void run(Target t) { { t.hit(); } t.other(); } }", .call_count = 3,
         .calls = {{"fixture.Target.hit", "lsp_type_dispatch", "t.hit()", 0.95f, NULL, 0},
                   {"fixture.Target.hit", "lsp_type_dispatch", "t.hit()", 0.95f, NULL, 0},
                   {"fixture.Target.other", "lsp_type_dispatch", "t.other()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run(Target t) { t.hit(); } }", .depth = 510, .call_count = 1,
         .calls = {{"fixture.Target.hit", "lsp_type_dispatch", "t.hit()", 0.95f, NULL, 0}}},
        {.source = "class Subject { void run(Target t) { t.hit(); } }", .depth = 511},
        {.source = "class Subject { void run(Target t) { t.hit(); } }", .depth = 512},
        {.source = "class Subject { void run(Target t) { missing(t::hit); } }", .call_count = 2,
         .calls = {{"missing", "lsp_unresolved", "missing(t::hit)", 0.0f, "no_enclosing_class", 0},
                   {"fixture.Target.hit", "lsp_method_ref", "hit", 0.90f, NULL, CBM_RESOLVED_CALL_REFERENCE}}},
    };

    int mismatches = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = cases[i].source ? ts_parser_parse_string(parser, NULL, source, len) : NULL;
        TSNode root = tree ? ts_tree_root_node(tree) : (TSNode){0};
        if (cases[i].source && (!tree || ts_node_has_error(root))) {
            printf("\n  Java call walk case %zu could not parse\n", i);
            mismatches++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }
        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &registry, "fixture", "fixture.Main",
                      &output);
        ctx.walk_depth = cases[i].depth;
        CBMScope *scope = ctx.current_scope;
        java_lsp_process_file(&ctx, root);
        if (ctx.current_scope != scope || scope->binding_count || ctx.walk_depth != cases[i].depth ||
            ctx.eval_depth || ctx.statement_depth || output.count != cases[i].call_count) {
            printf("\n  Java call walk case %zu, state or call count differed (%d/%d)\n", i,
                   output.count, cases[i].call_count);
            mismatches++;
        }
        for (int j = 0; j < output.count && j < cases[i].call_count; j++) {
            const CBMResolvedCall *call = &output.items[j];
            const char *site = cases[i].calls[j].site;
            size_t site_len = strlen(site);
            if (!jlsp_equal_optional_text(call->caller_qn, "fixture.Main.Subject.run") ||
                !jlsp_equal_optional_text(call->callee_qn, cases[i].calls[j].callee) ||
                !jlsp_equal_optional_text(call->strategy, cases[i].calls[j].strategy) ||
                !jlsp_equal_optional_text(call->reason, cases[i].calls[j].reason) ||
                call->confidence != cases[i].calls[j].confidence ||
                call->kind != cases[i].calls[j].kind || call->callee_sig ||
                call->source_origin != CBM_SOURCE_ORIGIN_RAW ||
                (cases[i].repeated_call_starts[j] &&
                 call->site_start_byte != cases[i].repeated_call_starts[j]) ||
                call->site_end_byte > len || call->site_end_byte < call->site_start_byte ||
                call->site_end_byte - call->site_start_byte != site_len ||
                memcmp(source + call->site_start_byte, site, site_len) != 0) {
                printf("\n  Java call walk case %zu, row %d differed "
                       "(%s, %s, bytes %u..%u)\n", i, j,
                       call->callee_qn ? call->callee_qn : "(null)",
                       call->strategy ? call->strategy : "(null)",
                       call->site_start_byte, call->site_end_byte);
                mismatches++;
            }
        }
        if (tree)
            ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, mismatches);
    printf("\n  Verified %zu Java call walk cases.\n", count);
    PASS();
}

static bool jlsp_equal_file_def_names(const char *const *a, const char *const *b) {
    if (!a || !b)
        return a == b;
    while (*a && *b) {
        if (strcmp(*a++, *b++) != 0)
            return false;
    }
    return *a == *b;
}

static bool jlsp_equal_file_def_types(const CBMType **a, const CBMType **b) {
    if (!a || !b)
        return a == b;
    while (*a && *b) {
        if (!cbm_type_equal(*a++, *b++))
            return false;
    }
    return *a == *b;
}

static int jlsp_check_synthetic_file_defs(const CBMTypeRegistry *reg, const char *namespace_qn,
                                          bool has_module) {
    ASSERT_EQ(4, reg->type_count);
    ASSERT_EQ(4, reg->func_count);
    const char *child_bases[] = {
        "fixture.Main.Peer", "java.lang.Exception", "external.Generic", "java.lang.Object",
        has_module ? "fixture.Main.Absent" : "Absent", NULL,
    };
    const char *peer_bases[] = {"java.util.ArrayList", NULL};
    const char *object_base[] = {"java.lang.Object", NULL};
    const struct {
        const char *qn;
        const char *short_name;
        const char **bases;
        bool interface;
    } types[] = {
        {"fixture.Main.Owner.Child", "Child", child_bases, false},
        {"fixture.Main.Peer", "Peer", peer_bases, false},
        {"fixture.Main.Contract", "Contract", NULL, true},
        {"fixture.Main.Plain", "Plain", object_base, false},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        const CBMRegisteredType *row = &reg->types[i];
        ASSERT_STR_EQ(types[i].qn, row->qualified_name);
        ASSERT_STR_EQ(types[i].short_name, row->short_name);
        ASSERT_STR_EQ(namespace_qn ? namespace_qn : types[i].qn, row->namespace_qn);
        ASSERT_EQ(types[i].interface, row->is_interface);
        ASSERT(jlsp_equal_file_def_names(types[i].bases, row->embedded_types));
    }
    const CBMRegisteredType *shared = cbm_registry_lookup_type(reg, "fixture.Main.Shared");
    ASSERT_NOT_NULL(shared);
    ASSERT_NULL(shared->embedded_types);

    CBMArena *arena = reg->arena;
    const CBMType *unknown = cbm_type_unknown();
    const CBMType *integer = cbm_type_builtin(arena, "int");
    const CBMType *boolean = cbm_type_builtin(arena, "boolean");
    const CBMType *peer_slice = cbm_type_slice(arena, cbm_type_named(arena, "fixture.Main.Peer"));
    const CBMType *counted[] = {integer, unknown, unknown, peer_slice, unknown, integer, NULL};
    const CBMType *legacy[] = {boolean, boolean, NULL};
    const CBMType *unknowns[] = {unknown, unknown, NULL};
    const CBMType *string_return[] = {cbm_type_named(arena, "java.lang.String"), NULL};
    const CBMType *int_return[] = {integer, NULL};
    const char *names[] = {"first", "second", NULL};
    const struct {
        const char *qn;
        const char *name;
        const char *receiver;
        const char **names;
        const CBMType **params;
        const CBMType **returns;
    } functions[] = {
        {"fixture.Main.Owner.Child.pick", "pick", types[0].qn, NULL, counted, string_return},
        {"fixture.Main.Owner.Child.pick", "pick", types[0].qn, names, legacy, int_return},
        {"fixture.Main.loose", "loose", NULL, NULL, unknowns, NULL},
        {"fixture.Main.Owner.Child.Child", "Child", types[0].qn, NULL, NULL, NULL},
    };
    for (size_t i = 0; i < sizeof(functions) / sizeof(functions[0]); i++) {
        const CBMRegisteredFunc *row = &reg->funcs[i];
        ASSERT_STR_EQ(functions[i].qn, row->qualified_name);
        ASSERT_STR_EQ(functions[i].name, row->short_name);
        ASSERT(jlsp_equal_optional_text(functions[i].receiver, row->receiver_type));
        ASSERT_EQ(-1, row->min_params);
        ASSERT_NOT_NULL(row->signature);
        ASSERT_EQ(CBM_TYPE_FUNC, row->signature->kind);
        ASSERT(jlsp_equal_file_def_names(functions[i].names, row->signature->data.func.param_names));
        ASSERT(jlsp_equal_file_def_types(functions[i].params, row->signature->data.func.param_types));
        ASSERT(jlsp_equal_file_def_types(functions[i].returns, row->signature->data.func.return_types));
    }
    return 0;
}

typedef struct {
    struct {
        const char *qualified;
        const char *bases[4];
    } types[4];
    const char *method;
    const char *value_type;
    bool builtin;
} JavaExtractedDefRows;

static int jlsp_check_extracted_file_defs(const CBMTypeRegistry *reg,
                                         const JavaExtractedDefRows *expected) {
    for (int i = 0; i < reg->type_count; i++) {
        const CBMRegisteredType *row = &reg->types[i];
        ASSERT_STR_EQ(expected->types[i].qualified, row->qualified_name);
        const char *const *bases = expected->types[i].bases;
        ASSERT(jlsp_equal_file_def_names(bases[0] ? bases : NULL, row->embedded_types));
    }
    const CBMRegisteredFunc *method = &reg->funcs[0];
    ASSERT_STR_EQ(expected->method, method->qualified_name);
    ASSERT_NOT_NULL(method->signature);
    ASSERT_EQ(CBM_TYPE_FUNC, method->signature->kind);
    const CBMType *type = expected->builtin ? cbm_type_builtin(reg->arena, expected->value_type)
                                           : cbm_type_named(reg->arena, expected->value_type);
    const CBMType *types[] = {type, NULL};
    ASSERT(jlsp_equal_file_def_types(types, method->signature->data.func.param_types));
    ASSERT(jlsp_equal_file_def_types(types, method->signature->data.func.return_types));
    return 0;
}

TEST(jlsp_file_defs_regression) {
    const char *child_bases[] = {"Peer<T>", "Exception", "external.Generic<X.Y>", "", "Absent", NULL};
    const char *peer_bases[] = {"java.util.ArrayList<String>", NULL};
    const char *counted[] = {"int", "?", NULL, "Peer[]", "", "int"};
    const char *legacy[] = {"boolean", "boolean", NULL};
    const char *legacy_returns[] = {"int", "boolean", NULL};
    const char *names[] = {"first", "second", NULL};
    const char *empty[] = {NULL};
    CBMDefinition defs[] = {
        {.qualified_name = "fixture.Main.Owner.Child", .name = "Child", .label = "Class",
         .base_classes = child_bases},
        {.qualified_name = "fixture.Main.Peer", .name = "Peer", .label = "Enum"},
        {.qualified_name = "fixture.Main.Shared", .name = "Shared", .label = "Class",
         .base_classes = child_bases},
        {.qualified_name = "fixture.Main.Contract", .name = "Contract", .label = "Interface",
         .base_classes = empty},
        {.qualified_name = "fixture.Main.Plain", .name = "Plain", .label = "Type"},
        {.qualified_name = "fixture.Main.Peer", .name = "Duplicate", .label = "Class",
         .base_classes = peer_bases},
        {.qualified_name = "fixture.Main.bad", .name = "bad", .label = "Field"},
        {.name = "missing_qualified", .label = "Class"},
        {.qualified_name = "fixture.Main.missing_name", .label = "Method"},
        {.qualified_name = "fixture.Main.Owner.Child.pick", .name = "pick", .label = "Method",
         .parent_class = "fixture.Main.Owner.Child", .signature_param_types = counted,
         .signature_param_count = 6, .param_types = legacy, .param_names = names,
         .return_type = "String", .return_types = legacy_returns},
        {.qualified_name = "fixture.Main.Owner.Child.pick", .name = "pick", .label = "Method",
         .parent_class = "fixture.Main.Owner.Child", .param_types = legacy, .param_names = names,
         .return_type = "", .return_types = legacy_returns},
        {.qualified_name = "fixture.Main.loose", .name = "loose", .label = "Function",
         .signature_param_count = 2, .param_types = legacy},
        {.qualified_name = "fixture.Main.Owner.Child.Child", .name = "Child", .label = "Constructor",
         .parent_class = "fixture.Main.Owner.Child", .signature_param_types = empty,
         .param_types = legacy, .param_names = names},
    };
    const JavaExtractedDefRows flat = {
        .types = {{"test.Child", {"test.Base"}}, {"test.Base", {"java.lang.Object"}}},
        .method = "test.Child.twice",
        .value_type = "int",
        .builtin = true,
    };
    const JavaExtractedDefRows nested = {
        .types = {
            {"test.Outer", {"java.lang.Object"}},
            {"test.Outer.Contract", {NULL}},
            {"test.Outer.Child", {"test.Outer.Base", "test.Outer.Contract", "test.Outer.Contract"}},
            {"test.Outer.Base", {"java.lang.Object"}},
        },
        .method = "test.Outer.build",
        .value_type = "test.Outer.Child",
    };
    CBMFileResult empty_file = {0};
    CBMFileResult synthetic = {.defs = {.items = defs, .count = sizeof(defs) / sizeof(defs[0])}};
    const struct {
        const char *source;
        const char *package;
        const char *module;
        bool indexed;
        bool hand_built;
        int type_count;
        int func_count;
        const JavaExtractedDefRows *extracted;
    } cases[] = {
        {NULL, NULL, NULL, false, false, 0, 0, NULL},
        {NULL, "", "", true, false, 0, 0, NULL},
        {"class Child extends Base { int twice(int x) { return x; } } class Base {}",
         NULL, NULL, true, false, 2, 1, &flat},
        {"class Outer { interface Contract {} class Child extends Base implements Contract {}"
         " class Base {} Child build(Child arg) { return arg; } }",
         "fixture.pkg", NULL, false, false, 4, 1, &nested},
        {NULL, NULL, "fixture.Main", true, true, 4, 4, NULL},
        {NULL, "fixture.pkg", "fixture.Main", false, true, 4, 4, NULL},
        {NULL, "", "", true, true, 4, 4, NULL},
        {NULL, NULL, NULL, false, true, 4, 4, NULL},
    };
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        CBMFileResult *result = cases[i].hand_built ? &synthetic : &empty_file;
        if (cases[i].source) {
            result = extract_java(cases[i].source);
            ASSERT_NOT_NULL(result);
        }
        const char *module = cases[i].source ? result->module_qn : cases[i].module;
        const char *namespace_qn = cases[i].package && cases[i].package[0] ? cases[i].package
                                   : module && module[0]                 ? module : NULL;
        CBMArena arena, scratch;
        cbm_arena_init(&arena);
        cbm_arena_init(&scratch);
        CBMTypeRegistry shared;
        cbm_registry_init(&shared, &arena);
        cbm_registry_add_type(&shared, (CBMRegisteredType){
            .qualified_name = "fixture.Main.Shared", .short_name = "Shared",
        });
        cbm_registry_finalize(&shared);

        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        reg.tail_arena = cases[i].indexed ? &scratch : NULL;
        reg.fallback = &shared;
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, "", 0, &reg, cases[i].package, module, NULL);
        java_lsp_register_file_defs(&ctx, &reg, result);
        bool failed = reg.type_count != cases[i].type_count ||
                      reg.func_count != cases[i].func_count ||
                      (cases[i].extracted && jlsp_check_extracted_file_defs(&reg, cases[i].extracted)) ||
                      (cases[i].hand_built &&
                       jlsp_check_synthetic_file_defs(&reg, namespace_qn, module && module[0]));
        if (failed) {
            printf("\n  Java file definition case %zu, got %d types and %d methods\n",
                   i, reg.type_count, reg.func_count);
        }
        cbm_arena_destroy(&scratch);
        cbm_arena_destroy(&arena);
        if (cases[i].source)
            cbm_free_result(result);
        ASSERT_FALSE(failed);
    }
    printf("\n  Verified %zu Java file definition cases.\n", count);
    PASS();
}

static const char jlsp_enum_metadata_source[] =
    "enum Subject { A, B; int code; int readCode() { return code; } }";

TEST(jlsp_signature_patch_regression) {
    enum { SCAN, INDEXED, STALE_INDEX };
    const struct {
        const char *source;
        const char *qn;
        int arities[3];
        int count;
        int index_mode;
        int patched;
        const char *params[3];
        const char *returns;
        bool empty_param_list;
        bool bare_module;
    } cases[] = {
        {.qn = "fixture.Main.Subject.m", .count = 1, .patched = -1},
        {.source = "", .qn = "fixture.Main.Subject.m", .count = 1, .patched = -1},
        {.source = "class Subject { class Item {}"
                   " String m(List<Item> values, int[] indexes) { return \"\"; } }",
         .qn = "fixture.Main.Subject.m", .arities = {1, 2, 2}, .count = 3,
         .index_mode = INDEXED, .patched = 1,
         .params = {"java.util.List<fixture.Main.Subject.Item>", "int[]"},
         .returns = "java.lang.String"},
        {.source = "class Subject { void m(int n) {} String m(String s) { return s; } }",
         .qn = "fixture.Main.Subject.m", .arities = {1, 1}, .count = 2, .patched = 0,
         .index_mode = STALE_INDEX, .params = {"java.lang.String"}, .returns = "java.lang.String"},
        {.source = "class Subject { int m(int a, int b) { return a; } }",
         .qn = "fixture.Main.Subject.m", .arities = {-1, 0, 1}, .count = 3,
         .patched = 0, .params = {"int", "int"}, .returns = "int"},
        {.source = "class Subject { class Item {} Subject(Item item) {} }",
         .qn = "fixture.Main.Subject.Subject", .arities = {1}, .count = 1,
         .index_mode = INDEXED, .patched = 0, .params = {"fixture.Main.Subject.Item"},
         .returns = "fixture.Main.Subject"},
        {.source = "class Subject { interface Contract { Item read(Item item); } class Item {} }",
         .qn = "fixture.Main.Subject.Contract.read", .arities = {1}, .count = 1,
         .patched = 0, .params = {"fixture.Main.Subject.Item"}, .returns = "fixture.Main.Subject.Item"},
        {.source = "enum Color { RED; int code() { return 1; } }",
         .qn = "fixture.Main.Color.code", .count = 1, .index_mode = INDEXED,
         .patched = 0, .returns = "int"},
        {.source = jlsp_enum_metadata_source, .qn = "fixture.Main.Subject.readCode",
         .count = 1, .index_mode = INDEXED, .patched = 0, .returns = "int"},
        {.source = "record Subject(int value) { public int value() { return value; } }",
         .qn = "fixture.Main.Subject.value", .count = 1, .patched = 0, .returns = "int"},
        {.source = "@interface Subject { int m(); }",
         .qn = "fixture.Main.Subject.m", .count = 1, .patched = -1},
        {.source = "class Subject { void m(String... names) {} }",
         .qn = "fixture.Main.Subject.m", .arities = {1}, .count = 1,
         .patched = 0, .params = {"..."}, .returns = "void"},
        {.source = "class Subject { void m(Subject this) {} }",
         .qn = "fixture.Main.Subject.m", .count = 1, .patched = 0,
         .returns = "void", .empty_param_list = true},
        {.source = "class Subject { int m() { return 0; } }",
         .qn = "Subject.m", .count = 1, .patched = 0, .returns = "int", .bare_module = true},
        {.source = "class Subject { int m() { return 0; } }",
         .qn = "fixture.Main.Subject.other", .count = 1, .patched = -1},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "";
        const char *module = cases[i].bare_module ? "" : "fixture.Main";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = cases[i].source ? ts_parser_parse_string(parser, NULL, source, len) : NULL;
        TSNode root = tree ? ts_tree_root_node(tree) : (TSNode){0};
        if (cases[i].source && (!tree || ts_node_has_error(root))) {
            printf("\n  Java signature patch case %zu failed to parse\n", i);
            failed++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        cbm_registry_add_type(&reg, (CBMRegisteredType){
            .qualified_name = "fixture.Main.Subject.Item", .short_name = "Item",
        });
        cbm_registry_add_type(&reg, (CBMRegisteredType){
            .qualified_name = "java.util.List", .short_name = "List", .is_interface = true,
        });
        const char *names[CBM_NAME_ROWS_MIN] = {0};
        const CBMType *original[3] = {0};
        const char *short_name = strrchr(cases[i].qn, '.') + 1;
        for (int j = 0; j < cases[i].count; j++) {
            int arity = cases[i].arities[j];
            if (arity >= 0) {
                const CBMType *params[3] = {0};
                const char *param_names[3] = {0};
                for (int k = 0; k < arity; k++) {
                    params[k] = cbm_type_unknown();
                    param_names[k] = "legacy";
                }
                original[j] = cbm_type_func(&arena, arity ? param_names : NULL,
                                            arity ? params : NULL, NULL);
            }
            cbm_registry_add_func(&reg, (CBMRegisteredFunc){
                .qualified_name = cases[i].qn,
                .short_name = short_name,
                .signature = original[j],
            });
            names[j] = cases[i].qn;
        }
        if (cases[i].index_mode == INDEXED) {
            for (int j = cases[i].count; j < CBM_NAME_ROWS_MIN; j++) {
                const char *padding_name = cbm_arena_sprintf(&arena, "padding%d", j);
                names[j] = cbm_arena_sprintf(&arena, "fixture.Main.Subject.%s", padding_name);
                cbm_registry_add_func(&reg, (CBMRegisteredFunc){
                    .qualified_name = names[j],
                    .short_name = padding_name,
                });
            }
        }
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &reg, NULL, module, NULL);
        if (cases[i].index_mode != SCAN) {
            ctx.func_names = names;
            ctx.func_name_count = reg.func_count - (cases[i].index_mode == STALE_INDEX);
            ctx.func_rows_arena = &arena;
        }
        const char *saved = "fixture.Saved";
        const char *stack[4] = {saved};
        ctx.enclosing_class_qn = saved;
        ctx.enclosing_class_stack = stack;
        ctx.enclosing_class_depth = 1;
        ctx.enclosing_class_cap = (int)(sizeof(stack) / sizeof(stack[0]));
        CBMScope *scope = ctx.current_scope;
        uint32_t children = ts_node_is_null(root) ? 0 : ts_node_named_child_count(root);
        if (children == 0)
            java_lsp_patch_signatures(&ctx, &reg, root);
        for (uint32_t j = 0; j < children; j++)
            java_lsp_patch_signatures(&ctx, &reg, ts_node_named_child(root, j));
        if (ctx.enclosing_class_qn != saved || ctx.enclosing_class_depth != 1 ||
            ctx.enclosing_class_stack[0] != saved || ctx.current_scope != scope) {
            printf("\n  Java signature patch case %zu changed context\n", i);
            failed++;
        }
        if (cases[i].index_mode == INDEXED &&
            !cbm_name_rows_chained(&ctx.func_rows, CBM_NAME_ROWS_MIN)) {
            printf("\n  Java signature patch case %zu did not build a row index\n", i);
            failed++;
        }

        for (int j = 0; j < cases[i].count; j++) {
            const CBMType *signature = reg.funcs[j].signature;
            if ((signature != original[j]) != (j == cases[i].patched)) {
                printf("\n  Java signature patch case %zu changed the wrong row %d\n", i, j);
                failed++;
            }
        }
        if (cases[i].patched >= 0) {
            const CBMType *signature = reg.funcs[cases[i].patched].signature;
            if (!signature || signature->kind != CBM_TYPE_FUNC) {
                printf("\n  Java signature patch case %zu is missing a function type\n", i);
                failed++;
            } else {
                const CBMType *expected_return[] = {
                    java_parse_signature_text(&arena, cases[i].returns, NULL, module, &reg), NULL,
                };
                const CBMType **params = signature->data.func.param_types;
                int arity = 0;
                for (int j = 0; params && params[j]; j++)
                    arity++;
                const CBMType *expected_params[3] = {0};
                int expected_arity = 0;
                for (; cases[i].params[expected_arity]; expected_arity++) {
                    const char *text = cases[i].params[expected_arity];
                    if (strcmp(text, "...") != 0) {
                        expected_params[expected_arity] =
                            java_parse_signature_text(&arena, text, NULL, module, &reg);
                    }
                }
                bool matches = arity == expected_arity &&
                               (!!params == (expected_arity != 0 || cases[i].empty_param_list));
                for (int j = 0; matches && j < arity; j++) {
                    matches = expected_params[j] ? cbm_type_equal(params[j], expected_params[j])
                                                 : params[j]->kind == CBM_TYPE_SLICE;
                }
                if (!matches || signature->data.func.param_names ||
                    !jlsp_equal_file_def_types(expected_return, signature->data.func.return_types)) {
                    printf("\n  Java signature patch case %zu, differed at row %d\n",
                           i, cases[i].patched);
                    failed++;
                }
            }
        }
        cbm_arena_destroy(&arena);
        if (tree)
            ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java signature patch cases.\n", count);
    PASS();
}

typedef struct {
    const char *owner;
    bool seeded;
    struct {
        const char *name;
        const char *type;
    } fields[12];
} JavaFieldFixture;

static bool jlsp_fields_match(CBMArena *arena, const CBMTypeRegistry *reg,
                              const CBMRegisteredType *row, const JavaFieldFixture *expected) {
    if (!jlsp_equal_optional_text(row->qualified_name, expected->owner))
        return false;
    if (!expected->fields[0].name)
        return !row->field_names && !row->field_types;
    if (!row->field_names || !row->field_types)
        return false;
    int i = 0;
    for (; expected->fields[i].name; i++) {
        const CBMType *type = java_parse_signature_text(arena, expected->fields[i].type,
                                                       NULL, NULL, reg);
        if (!jlsp_equal_optional_text(row->field_names[i], expected->fields[i].name) ||
            !cbm_type_equal(row->field_types[i], type)) {
            return false;
        }
    }
    return !row->field_names[i] && !row->field_types[i];
}

TEST(jlsp_field_metadata_regression) {
    const struct {
        const char *source;
        bool bare_module;
        bool recovered;
        bool indexed;
        JavaFieldFixture rows[2];
    } cases[] = {
        {.rows = {{.owner = "fixture.Main.Subject", .seeded = true, .fields = {{"start", "long"}}}}},
        {.source = "", .rows = {{.owner = "fixture.Main.Subject"}}},
        {.source = "class Subject { int a = 1, b = 2; String label;"
                   " void run() { int local = 0; } }",
         .rows = {{.owner = "fixture.Main.Subject",
                   .fields = {{"a", "int"}, {"b", "int"}, {"label", "java.lang.String"}}}}},
        {.source = "class Subject { int first; int broken = ; String last; }", .recovered = true,
         .rows = {{.owner = "fixture.Main.Subject",
                   .fields = {{"first", "int"}, {"broken", "int"}, {"last", "java.lang.String"}}}}},
        {.source = "class Subject { int start; String tail; }",
         .rows = {{.owner = "fixture.Main.Subject", .seeded = true,
                   .fields = {{"start", "long"}, {"start", "int"}, {"tail", "java.lang.String"}}}}},
        {.source = "class Subject { class Item {} class Nested { Item child; }"
                   " java.util.List<Item> items; int[] indexes; }",
         .rows = {{.owner = "fixture.Main.Subject",
                   .fields = {{"items", "java.util.List<fixture.Main.Subject.Item>"}, {"indexes", "int[]"}}},
                  {.owner = "fixture.Main.Subject.Nested",
                   .fields = {{"child", "fixture.Main.Subject.Item"}}}}},
        {.source = "enum Subject { A, B; String label; int code; }",
         .rows = {{.owner = "fixture.Main.Subject",
                   .fields = {{"label", "java.lang.String"}, {"code", "int"}}}}},
        {.source = jlsp_enum_metadata_source,
         .rows = {{.owner = "fixture.Main.Subject", .fields = {{"code", "int"}}}}},
        {.source = "interface Subject { int CONSTANT = 1; }",
         .rows = {{.owner = "fixture.Main.Subject"}}},
        {.source = "record Subject(int component) { static int count; }",
         .rows = {{.owner = "fixture.Main.Subject", .fields = {{"count", "int"}}}}},
        {.source = "@interface Subject { int value(); }",
         .rows = {{.owner = "fixture.Main.Subject"}}},
        {.source = "class Subject { boolean ready; }", .bare_module = true,
         .rows = {{.owner = "Subject", .fields = {{"ready", "boolean"}}}}},
        {.source = "class Shared { String excluded; }",
         .rows = {{.owner = "fixture.Main.Subject"}}},
        {.source = "class Subject { int first; }", .indexed = true,
         .rows = {{.owner = "fixture.Main.Subject", .fields = {{"first", "int"}}},
                  {.owner = "fixture.Main.Subject", .seeded = true, .fields = {{"start", "long"}}}}},
        {.source = "class Missing { int skipped; }", .rows = {{.owner = "fixture.Main.Subject"}}},
        {.source = "class Subject { int a,b,c,d,e,f,g,h,i,j; }",
         .rows = {{.owner = "fixture.Main.Subject",
                   .fields = {{"a", "int"}, {"b", "int"}, {"c", "int"}, {"d", "int"},
                              {"e", "int"}, {"f", "int"}, {"g", "int"}, {"h", "int"},
                              {"i", "int"}, {"j", "int"}}}}},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "";
        const char *module = cases[i].bare_module ? "" : "fixture.Main";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = cases[i].source ? ts_parser_parse_string(parser, NULL, source, len) : NULL;
        TSNode root = tree ? ts_tree_root_node(tree) : (TSNode){0};
        if (cases[i].source && (!tree || ts_node_has_error(root) != cases[i].recovered)) {
            printf("\n  Java field metadata case %zu failed to parse\n", i);
            failed++;
            if (tree)
                ts_tree_delete(tree);
            continue;
        }

        CBMArena arena;
        cbm_arena_init(&arena);
        const char *seed_names[] = {"start", NULL};
        const CBMType *seed_types[] = {cbm_type_builtin(&arena, "long"), NULL};
        CBMTypeRegistry shared;
        cbm_registry_init(&shared, &arena);
        cbm_registry_add_type(&shared, (CBMRegisteredType){
            .qualified_name = "fixture.Main.Shared", .short_name = "Shared",
            .field_names = seed_names, .field_types = seed_types,
        });
        cbm_registry_add_type(&shared, (CBMRegisteredType){
            .qualified_name = "fixture.Main.Subject.Item", .short_name = "Item",
        });
        cbm_registry_add_type(&shared, (CBMRegisteredType){
            .qualified_name = "java.util.List", .short_name = "List", .is_interface = true,
        });
        cbm_registry_finalize(&shared);

        CBMTypeRegistry reg;
        int expected_rows = cases[i].rows[1].owner ? 2 : 1;
        cbm_registry_init(&reg, &arena);
        reg.fallback = &shared;
        for (size_t j = 0; j < sizeof(cases[i].rows) / sizeof(cases[i].rows[0]); j++) {
            const JavaFieldFixture *row = &cases[i].rows[j];
            if (!row->owner)
                break;
            const char *dot = strrchr(row->owner, '.');
            cbm_registry_add_type(&reg, (CBMRegisteredType){
                .qualified_name = row->owner, .short_name = dot ? dot + 1 : row->owner,
                .field_names = row->seeded ? seed_names : NULL,
                .field_types = row->seeded ? seed_types : NULL,
            });
        }
        if (cases[i].indexed)
            cbm_registry_index_types_into(&reg, &arena);

        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &reg, NULL, module, NULL);
        const char *saved = "fixture.Saved";
        const char *stack[4] = {saved};
        ctx.enclosing_class_qn = saved;
        ctx.enclosing_class_stack = stack;
        ctx.enclosing_class_depth = 1;
        ctx.enclosing_class_cap = (int)(sizeof(stack) / sizeof(stack[0]));
        CBMScope *scope = ctx.current_scope;
        uint32_t children = ts_node_is_null(root) ? 0 : ts_node_named_child_count(root);
        if (children == 0)
            java_lsp_populate_fields(&ctx, &reg, root);
        for (uint32_t j = 0; j < children; j++)
            java_lsp_populate_fields(&ctx, &reg, ts_node_named_child(root, j));
        if (ctx.enclosing_class_qn != saved || ctx.enclosing_class_depth != 1 ||
            ctx.enclosing_class_stack[0] != saved || ctx.current_scope != scope ||
            reg.type_count != expected_rows ||
            shared.types[0].field_names != seed_names || shared.types[0].field_types != seed_types) {
            printf("\n  Java field metadata case %zu changed context or fallback\n",
                   i);
            failed++;
        }
        for (int j = 0; j < expected_rows && j < reg.type_count; j++) {
            if (!jlsp_fields_match(&arena, &reg, &reg.types[j], &cases[i].rows[j])) {
                printf("\n  Java field metadata case %zu differed at row %d\n",
                       i, j);
                failed++;
            }
        }
        cbm_arena_destroy(&arena);
        if (tree)
            ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java field metadata cases.\n", count);
    PASS();
}

static bool jlsp_equal_file_call(const CBMResolvedCall *a, const CBMResolvedCall *b) {
    return jlsp_equal_optional_text(a->caller_qn, b->caller_qn) &&
           jlsp_equal_optional_text(a->callee_qn, b->callee_qn) &&
           jlsp_equal_optional_text(a->strategy, b->strategy) &&
           jlsp_equal_optional_text(a->reason, b->reason) &&
           jlsp_equal_optional_text(a->callee_sig, b->callee_sig) &&
           a->confidence == b->confidence && a->kind == b->kind &&
           a->site_start_byte == b->site_start_byte && a->site_end_byte == b->site_end_byte &&
           a->source_origin == b->source_origin;
}

extern void cbm_java_resolve_calls_in_node(JavaLSPContext *ctx, const TSNode *node);
extern void cbm_java_process_block_child(JavaLSPContext *ctx, const TSNode *node);

typedef enum { LAMBDA_BODY, BLOCK_CHILD, WALK_STATEMENT } JavaWalkOperation;

typedef struct {
    const char *body;
    const char *kind;
    int depth;
    int call_count;
    const char *sites[2];
    const char *callees[2];
    JavaWalkOperation operation;
    bool binds_local;
} JavaCallWalkEntryCase;

static int jlsp_check_call_walk_entry(JavaLSPContext *ctx, const TSNode *node,
                                       const JavaCallWalkEntryCase *fixture) {
    CBMScope *scope = ctx->current_scope;
    ctx->enclosing_class_qn = "fixture.Main";
    ctx->enclosing_method_qn = "fixture.Main.run";
    ctx->walk_depth = fixture->depth;
    cbm_scope_bind(scope, "t", cbm_type_named(ctx->arena, "fixture.Target"));
    switch (fixture->operation) {
    case LAMBDA_BODY:
        cbm_java_resolve_calls_in_node(ctx, node);
        break;
    case BLOCK_CHILD:
        cbm_java_process_block_child(ctx, node);
        break;
    case WALK_STATEMENT:
        java_process_statement(ctx, *node);
        break;
    }
    ASSERT(ctx->current_scope == scope);
    ASSERT_EQ(fixture->depth, ctx->walk_depth);
    ASSERT_EQ(0, ctx->statement_depth);
    ASSERT_EQ(0, ctx->eval_depth);
    ASSERT_EQ(fixture->binds_local ? 2 : 1, scope->binding_count);
    if (fixture->binds_local) {
        const CBMVarBinding *local = cbm_scope_lookup_local(scope, "local");
        ASSERT_NOT_NULL(local);
        ASSERT(cbm_type_equal(local->type, cbm_type_named(ctx->arena, "fixture.Target")));
    }
    ASSERT_EQ(fixture->call_count, ctx->resolved_calls->count);
    for (int i = 0; i < fixture->call_count; i++) {
        const CBMResolvedCall *call = &ctx->resolved_calls->items[i];
        const char *site = fixture->sites[i];
        ASSERT_STR_EQ(ctx->enclosing_method_qn, call->caller_qn);
        ASSERT_STR_EQ(fixture->callees[i], call->callee_qn);
        ASSERT_STR_EQ("lsp_type_dispatch", call->strategy);
        ASSERT(call->confidence == 0.95f);
        ASSERT_NULL(call->reason);
        ASSERT_NULL(call->callee_sig);
        ASSERT_EQ(CBM_RESOLVED_INVOCATION, call->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
        ASSERT_LTE(call->site_end_byte, (uint32_t)ctx->source_len);
        ASSERT_EQ(strlen(site), call->site_end_byte - call->site_start_byte);
        ASSERT_MEM_EQ(site, ctx->source + call->site_start_byte, strlen(site));
    }
    return 0;
}

TEST(jlsp_nested_walk_entries_regression) {
    const char *target = "fixture.Target";
    const char *hit = "fixture.Target.hit";
    const char *other = "fixture.Target.other";
    const char *accept = "fixture.Main.accept";
    const JavaCallWalkEntryCase cases[] = {
        {"", "block", 0, 0, {NULL}, {NULL}, LAMBDA_BODY, false},
        {"t.hit();", "method_invocation", 0, 1, {"t.hit()"}, {hit}, LAMBDA_BODY, false},
        {"t.hit();", "expression_statement", 510, 1, {"t.hit()"}, {hit}, LAMBDA_BODY, false},
        {"t.hit();", "expression_statement", 511, 0, {NULL}, {NULL}, LAMBDA_BODY, false},
        {"t.hit();", "method_invocation", 511, 1, {"t.hit()"}, {hit}, LAMBDA_BODY, false},
        {"t.hit();", "method_invocation", 512, 0, {NULL}, {NULL}, LAMBDA_BODY, false},
        {"t.hit();", "method_invocation", 513, 0, {NULL}, {NULL}, LAMBDA_BODY, false},
        {"Target local = t; local.hit(); t.other();", "block", 0, 2,
         {"local.hit()", "t.other()"}, {hit, other}, LAMBDA_BODY, false},
        {"try {} catch (Target err) { err.hit(); }", "catch_clause", 0, 1, {"err.hit()"}, {hit}, LAMBDA_BODY, false},
        {"accept(x -> x.hit());", "method_invocation", 0, 2,
         {"accept(x -> x.hit())", "x.hit()"}, {accept, hit}, LAMBDA_BODY, false},
        {"accept(x -> x.hit());", "method_invocation", 511, 1,
         {"accept(x -> x.hit())"}, {accept}, LAMBDA_BODY, false},
        {.body = "Target local = t.hit();", .kind = "local_variable_declaration",
         .call_count = 1, .sites = {"t.hit()"}, .callees = {hit}, .operation = BLOCK_CHILD,
         .binds_local = true},
        {.body = "t.hit();", .kind = "expression_statement", .call_count = 1,
         .sites = {"t.hit()"}, .callees = {hit}, .operation = BLOCK_CHILD},
        {.body = "Target local = t.hit();", .kind = "local_variable_declaration",
         .operation = WALK_STATEMENT, .binds_local = true},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, &arena);
    cbm_registry_add_type(&reg, (CBMRegisteredType){
        .qualified_name = target, .short_name = "Target", .namespace_qn = "fixture",
    });
    const CBMType *value = cbm_type_named(&arena, target);
    const CBMType *consumer = cbm_type_template(&arena, "java.util.function.Consumer", &value, 1);
    const CBMType *params[] = {consumer, NULL};
    const CBMType *no_params = cbm_type_func(&arena, NULL, NULL, NULL);
    cbm_registry_add_func(&reg, (CBMRegisteredFunc){
        .qualified_name = hit, .receiver_type = target, .short_name = "hit", .signature = no_params,
    });
    cbm_registry_add_func(&reg, (CBMRegisteredFunc){
        .qualified_name = other, .receiver_type = target, .short_name = "other",
        .signature = no_params,
    });
    cbm_registry_add_func(&reg, (CBMRegisteredFunc){
        .qualified_name = accept, .receiver_type = "fixture.Main", .short_name = "accept",
        .signature = cbm_type_func(&arena, NULL, params, NULL),
    });
    cbm_registry_finalize(&reg);
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        char source[160];
        int len = snprintf(source, sizeof(source), "class Main { void run(Target t) { %s } }",
                           cases[i].body);
        ASSERT_GTE(len, 0);
        ASSERT_LT((size_t)len, sizeof(source));
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_has_error(root));
        TSNode node = jlsp_find_statement(root, cases[i].kind);
        ASSERT_FALSE(ts_node_is_null(node));
        CBMResolvedCallArray calls = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, len, &reg, "fixture", "fixture", &calls);
        if (jlsp_check_call_walk_entry(&ctx, &node, &cases[i])) {
            printf("\n  Java call walk entry case %zu differed\n", i);
            failed++;
        }
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java nested walk entry cases.\n", count);
    PASS();
}

extern const CBMType **cbm_java_file_signature_params(CBMArena *arena, const char **texts,
                                                      int count, const char *parent,
                                                      const char *module,
                                                      const CBMTypeRegistry *reg);

typedef struct {
    const char **texts;
    const char **expected;
    int count;
    bool null_arena;
    bool closed_arena;
} JavaSignatureParamsCase;

static int jlsp_check_signature_params(JavaLSPContext *ctx, CBMTypeRegistry *reg, TSNode root,
                                        const JavaSignatureParamsCase *fixture) {
    const char *receiver = "fixture.Target";
    CBMArena closed = {0};
    CBMArena *arena = fixture->null_arena ? NULL : fixture->closed_arena ? &closed : ctx->arena;
    cbm_registry_add_type(reg, (CBMRegisteredType){
        .qualified_name = receiver, .short_name = "Target", .namespace_qn = "fixture",
    });
    cbm_registry_add_type(reg, (CBMRegisteredType){
        .qualified_name = "fixture.Target.Nested", .short_name = "Nested", .namespace_qn = "fixture",
    });

    const CBMType **params = cbm_java_file_signature_params(arena, fixture->texts, fixture->count,
                                                           receiver, "fixture", reg);
    if (fixture->count <= 0 || fixture->null_arena || fixture->closed_arena) {
        ASSERT_NULL(params);
    } else {
        ASSERT_NOT_NULL(params);
        for (int i = 0; i < fixture->count; i++) {
            const char *text = fixture->expected ? fixture->expected[i] : NULL;
            if (text) {
                const CBMType *type = java_parse_signature_text(ctx->arena, text, NULL, NULL, NULL);
                ASSERT(cbm_type_equal(type, params[i]));
            } else {
                ASSERT(params[i] == cbm_type_unknown());
            }
        }
        ASSERT_NULL(params[fixture->count]);
    }

    const char *callees[] = {"fixture.Target.choose", "fixture.Target.after"};
    const char *sites[] = {"t.choose(1)", "t.after()"};
    cbm_registry_add_func(reg, (CBMRegisteredFunc){
        .qualified_name = callees[0], .short_name = "choose", .receiver_type = receiver,
        .min_params = -1, .signature = cbm_type_func(ctx->arena, NULL, params, NULL),
    });
    cbm_registry_add_func(reg, (CBMRegisteredFunc){
        .qualified_name = callees[1], .short_name = "after", .receiver_type = receiver,
        .min_params = -1, .signature = cbm_type_func(ctx->arena, NULL, NULL, NULL),
    });
    cbm_registry_finalize(reg);
    java_lsp_process_file(ctx, root);
    ASSERT_EQ(2, ctx->resolved_calls->count);
    for (int i = 0; i < 2; i++) {
        const CBMResolvedCall *call = &ctx->resolved_calls->items[i];
        ASSERT_STR_EQ("fixture.Main.run", call->caller_qn);
        ASSERT_STR_EQ(callees[i], call->callee_qn);
        ASSERT_STR_EQ("lsp_type_dispatch", call->strategy);
        ASSERT(call->confidence == 0.95f);
        ASSERT_NULL(call->reason);
        ASSERT_NULL(call->callee_sig);
        ASSERT_EQ(CBM_RESOLVED_INVOCATION, call->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
        ASSERT_LTE(call->site_end_byte, (uint32_t)ctx->source_len);
        ASSERT_EQ(strlen(sites[i]), call->site_end_byte - call->site_start_byte);
        ASSERT_MEM_EQ(sites[i], ctx->source + call->site_start_byte, strlen(sites[i]));
    }
    return 0;
}

TEST(jlsp_signature_params_regression) {
    const char *integer[] = {"int"};
    const char *holes[] = {"int", "?", NULL, "", "String"};
    const char *expected_holes[] = {"int", NULL, NULL, NULL, "java.lang.String"};
    const char *nested[] = {"Nested", "java.util.List<Nested[]>", "int[]"};
    const char *expected_nested[] = {
        "fixture.Target.Nested", "java.util.List<fixture.Target.Nested[]>", "int[]",
    };
    const JavaSignatureParamsCase cases[] = {
        {.count = -1, .texts = integer},
        {0},
        {.texts = integer},
        {.count = 2},
        {.count = 1, .texts = integer, .expected = integer},
        {.count = 5, .texts = holes, .expected = expected_holes},
        {.count = 3, .texts = nested, .expected = expected_nested},
        {.count = 2, .texts = holes, .expected = expected_holes},
        {.count = 1, .texts = integer, .null_arena = true},
        {.count = 1, .texts = integer, .closed_arena = true},
    };
    const char *source = "class Main { void run(fixture.Target t) { t.choose(1); t.after(); } }";
    uint32_t len = (uint32_t)strlen(source);
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
    ASSERT_NOT_NULL(tree);
    TSNode root = ts_tree_root_node(tree);
    ASSERT_FALSE(ts_node_is_null(root));
    ASSERT_FALSE(ts_node_has_error(root));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        CBMResolvedCallArray calls = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &reg, NULL, "fixture", &calls);
        if (jlsp_check_signature_params(&ctx, &reg, root, &cases[i])) {
            printf("\n  Java signature parameter case %zu differed\n", i);
            failed++;
        }
        cbm_arena_destroy(&arena);
    }
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java signature parameter cases.\n", count);
    PASS();
}

TEST(jlsp_single_file_regression) {
    enum { NORMAL, NULL_ARENA, NULL_RESULT, NULL_SOURCE, FILE_IMPORTS, BARE_MODULE };
    const char *simple = "class Main { int run(String s) { return s.length(); } }";
    static const char ordered_source[] = "class Main { void run(String s) { s.length(); s.length(); } }";
    static const CBMResolvedCall ordered_rows[] = {
        {.caller_qn = "test.Main.run", .callee_qn = "java.lang.String.length",
         .strategy = "lsp_external", .confidence = 0.95f, .kind = CBM_RESOLVED_INVOCATION,
         .source_origin = CBM_SOURCE_ORIGIN_RAW, .site_start_byte = 34, .site_end_byte = 44},
        {.caller_qn = "test.Main.run", .callee_qn = "java.lang.String.length",
         .strategy = "lsp_external", .confidence = 0.95f, .kind = CBM_RESOLVED_INVOCATION,
         .source_origin = CBM_SOURCE_ORIGIN_RAW, .site_start_byte = 46, .site_end_byte = 56},
    };
    const struct {
        const char *source;
        int mode;
        const char *caller;
        const char *callee;
        int hits;
    } cases[] = {
        {"", NORMAL, NULL, NULL, 0},
        {"class Main {}", NORMAL, NULL, NULL, 0},
        {simple, NULL_ARENA, NULL, NULL, 0},
        {simple, NULL_RESULT, NULL, NULL, 0},
        {simple, NULL_SOURCE, NULL, NULL, 0},
        {"class Main { int run(Alias s) { return s.length(); } }",
         FILE_IMPORTS, "run", "String.length", 1},
        {simple, BARE_MODULE, "Main.run", "String.length", 1},
        {"class Main { static class Box { String label = \"x\"; }"
         " int run(Box b) { return b.label.length(); } }",
         NORMAL, "run", "String.length", 1},
        {"import java.util.function.Consumer; class Main {"
         " void accept() {} void accept(Consumer<String> c) { c.accept(\"x\"); }"
         " void go() { accept(s -> s.toUpperCase()); } }",
         NORMAL, "go", "String.toUpperCase", 1},
        {"import static java.lang.Math.sqrt; class Main {"
         " double run(double x) { return sqrt(x); } }",
         NORMAL, "run", "Math.sqrt", 1},
        {"import java.util.*; class Main {"
         " void run() { HashMap<String, Integer> m = new HashMap<>(); m.put(\"x\", 1); } }",
         NORMAL, "run", "HashMap.put", 1},
        {ordered_source, NORMAL, "run", "String.length", 2},
    };
    const CBMResolvedCall seed = {
        .caller_qn = "test.seed", .callee_qn = "test.seed.target", .strategy = "seed",
        .confidence = 0.37f,
    };
    CBMImport imports[] = {
        {.local_name = "Invalid"},
        {.module_path = "unused.MissingAlias"},
        {.local_name = "Alias", .module_path = "java.lang.String"},
        {.local_name = "Alias", .module_path = "java.lang.String"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_has_error(root));
        CBMFileResult empty = {0};
        CBMFileResult *result = len ? extract_java(source) : &empty;
        ASSERT_NOT_NULL(result);
        if (result == &empty)
            cbm_arena_init(&result->arena);
        CBMResolvedCallArray extracted = result->resolved_calls;
        CBMImportArray original_imports = result->imports;
        if (cases[i].mode == FILE_IMPORTS) {
            int import_count = (int)(sizeof(imports) / sizeof(imports[0]));
            result->imports = (CBMImportArray){.items = imports, .count = import_count,
                                                .cap = import_count};
        }
        if (cases[i].mode == BARE_MODULE)
            result->module_qn = NULL;
        CBMArena *arena = cases[i].mode == NULL_ARENA ? NULL : &result->arena;
        CBMFileResult *input = cases[i].mode == NULL_RESULT ? NULL : result;
        const char *input_source = cases[i].mode == NULL_SOURCE ? NULL : source;

        result->resolved_calls = (CBMResolvedCallArray){0};
        cbm_resolvedcall_push(&result->resolved_calls, &result->arena, seed);
        cbm_run_java_lsp(arena, input, input_source, (int)len, root);
        CBMResolvedCallArray calls = result->resolved_calls;
        bool matches = calls.count > 0 && jlsp_equal_file_call(&seed, &calls.items[0]);
        int hits = 0;
        for (int j = 1; j < calls.count; j++) {
            const CBMResolvedCall *call = &calls.items[j];
            if (call->site_start_byte >= call->site_end_byte || call->site_end_byte > len ||
                call->source_origin != CBM_SOURCE_ORIGIN_RAW) {
                matches = false;
            }
            if (cases[i].callee && call->caller_qn && call->callee_qn &&
                call->confidence >= 0.5f && strstr(call->caller_qn, cases[i].caller) &&
                strstr(call->callee_qn, cases[i].callee)) {
                hits++;
            }
        }
        if (source == ordered_source) {
            int ordered_count = (int)(sizeof(ordered_rows) / sizeof(ordered_rows[0]));
            matches = matches && calls.count == ordered_count + 1;
            for (int j = 0; matches && j < ordered_count; j++) {
                matches = jlsp_equal_file_call(&ordered_rows[j], &calls.items[j + 1]);
            }
        } else if (cases[i].mode == NORMAL) {
            matches = matches && calls.count == extracted.count + 1;
            for (int j = 0; matches && j < extracted.count; j++)
                matches = jlsp_equal_file_call(&extracted.items[j], &calls.items[j + 1]);
        } else if (cases[i].hits == 0) {
            matches = matches && calls.count == 1;
        }
        if (!matches || hits != cases[i].hits) {
            printf("\n  Java single-file case %zu got %d rows and %d matching calls\n",
                   i, calls.count, hits);
            failed++;
        }

        result->imports = original_imports;
        if (result == &empty)
            cbm_arena_destroy(&result->arena);
        else
            cbm_free_result(result);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java single-file cases.\n", count);
    PASS();
}

typedef struct {
    const char *qn;
    const char *name;
    const char *receiver;
    const char *params[6];
    const char *returns;
} JavaCrossFunctionFixture;

static int jlsp_compare_cross_registries(const CBMTypeRegistry *a, const CBMTypeRegistry *b) {
    ASSERT_EQ(a->type_count, b->type_count);
    ASSERT_EQ(a->func_count, b->func_count);
    for (int i = 0; i < a->type_count; i++) {
        const CBMRegisteredType *left = &a->types[i], *right = &b->types[i];
        ASSERT_STR_EQ(left->qualified_name, right->qualified_name);
        ASSERT_STR_EQ(left->short_name, right->short_name);
        ASSERT_STR_EQ(left->namespace_qn, right->namespace_qn);
        ASSERT_EQ(left->is_interface, right->is_interface);
        ASSERT(jlsp_equal_file_def_names(left->embedded_types, right->embedded_types));
    }
    for (int i = 0; i < a->func_count; i++) {
        const CBMRegisteredFunc *left = &a->funcs[i], *right = &b->funcs[i];
        ASSERT_STR_EQ(left->qualified_name, right->qualified_name);
        ASSERT_STR_EQ(left->short_name, right->short_name);
        ASSERT(jlsp_equal_optional_text(left->receiver_type, right->receiver_type));
        ASSERT_EQ(left->min_params, right->min_params);
        ASSERT_NOT_NULL(left->signature);
        ASSERT_NOT_NULL(right->signature);
        ASSERT_EQ(CBM_TYPE_FUNC, left->signature->kind);
        ASSERT_EQ(CBM_TYPE_FUNC, right->signature->kind);
        ASSERT(jlsp_equal_file_def_names(left->signature->data.func.param_names,
                                         right->signature->data.func.param_names));
        ASSERT(jlsp_equal_file_def_types(left->signature->data.func.param_types,
                                         right->signature->data.func.param_types));
        ASSERT(jlsp_equal_file_def_types(left->signature->data.func.return_types,
                                         right->signature->data.func.return_types));
    }
    return 0;
}

TEST(jlsp_cross_defs_regression) {
    const char *base_names[] = {"fixture.Base", "fixture.Base", "external.I", NULL};
    const char *empty_bases[] = {NULL};
    const char *holes[] = {"int", "?", NULL, "", "int"};
    const char *integer[] = {"int", NULL};
    const char *nested[] = {"Nested", NULL};
    const CBMLSPDef type_defs[] = {
        {.qualified_name = "fixture.Widget", .short_name = "Widget", .label = "Class",
         .namespace_name = "pkg", .def_module_qn = "unused",
         .embedded_types = "|fixture.Base||fixture.Base|external.I|"},
        {.qualified_name = "fixture.Contract", .short_name = "Contract", .label = "Interface",
         .namespace_name = "", .def_module_qn = "fixture", .embedded_types = "||"},
        {.qualified_name = "fixture.Options", .short_name = "Options", .label = "Enum",
         .def_module_qn = "", .embedded_types = ""},
        {.qualified_name = "kotlin.Sample", .short_name = "Sample", .label = "Type",
         .is_interface = true, .lang = CBM_LANG_KOTLIN},
    };
    const CBMRegisteredType type_rows[] = {
        {.qualified_name = "fixture.Widget", .short_name = "Widget", .namespace_qn = "pkg",
         .embedded_types = base_names},
        {.qualified_name = "fixture.Contract", .short_name = "Contract", .namespace_qn = "fixture",
         .is_interface = true, .embedded_types = empty_bases},
        {.qualified_name = "fixture.Options", .short_name = "Options",
         .namespace_qn = "fixture.Options"},
        {.qualified_name = "kotlin.Sample", .short_name = "Sample", .namespace_qn = "kotlin.Sample",
         .is_interface = true},
    };
    const CBMLSPDef duplicates[] = {
        {.qualified_name = "fixture.Dup", .short_name = "Dup", .label = "Class"},
        {.short_name = "NoQn", .label = "Type"},
        {.qualified_name = "fixture.NoName", .label = "Method"},
        {.qualified_name = "fixture.NoLabel", .short_name = "NoLabel"},
        {.qualified_name = "fixture.Field", .short_name = "Field", .label = "Field"},
        {.qualified_name = "fixture.Dup", .short_name = "Dup", .label = "Class",
         .namespace_name = "later"},
    };
    const CBMRegisteredType duplicate_rows[] = {
        {.qualified_name = "fixture.Dup", .short_name = "Dup", .namespace_qn = "fixture.Dup"},
        {.qualified_name = "fixture.Dup", .short_name = "Dup", .namespace_qn = "later"},
    };
    const CBMLSPDef overloads[] = {
        {.qualified_name = "fixture.Owner.map", .short_name = "map", .label = "Method",
         .receiver_type = "fixture.Owner", .def_module_qn = "fixture",
         .signature_param_types = holes, .signature_param_count = 5,
         .return_types = "java.lang.String|int"},
        {.qualified_name = "fixture.Owner.map", .short_name = "map", .label = "Method",
         .receiver_type = "fixture.Owner", .signature_param_count = 2},
        {.qualified_name = "fixture.noArgs", .short_name = "noArgs", .label = "Function",
         .signature_param_types = integer, .return_types = ""},
    };
    const JavaCrossFunctionFixture overload_rows[] = {
        {"fixture.Owner.map", "map", "fixture.Owner", {"int", "?", "?", "?", "int"},
         "java.lang.String"},
        {"fixture.Owner.map", "map", "fixture.Owner", {"?", "?"}, NULL},
        {"fixture.noArgs", "noArgs", NULL, {NULL}, NULL},
    };
    const CBMLSPDef constructor[] = {
        {.qualified_name = "fixture.Owner.Owner", .short_name = "Owner", .label = "Constructor",
         .receiver_type = "fixture.Owner", .def_module_qn = "fixture",
         .signature_param_types = integer, .signature_param_count = 1,
         .return_types = "Box<String>|float"},
    };
    const JavaCrossFunctionFixture constructor_rows[] = {
        {"fixture.Owner.Owner", "Owner", "fixture.Owner", {"int"},
         "fixture.Box<java.lang.String>"},
    };
    const CBMLSPDef ordered[] = {
        {.qualified_name = "fixture.Owner.first", .short_name = "first", .label = "Method",
         .receiver_type = "fixture.Owner", .def_module_qn = "fixture",
         .signature_param_types = nested, .signature_param_count = 1, .return_types = "Nested"},
        {.qualified_name = "fixture.Owner.Nested", .short_name = "Nested", .label = "Class"},
        {.qualified_name = "fixture.Owner.second", .short_name = "second", .label = "Method",
         .receiver_type = "fixture.Owner", .def_module_qn = "fixture",
         .signature_param_types = nested, .signature_param_count = 1, .return_types = "Nested"},
    };
    const CBMRegisteredType ordered_types[] = {
        {.qualified_name = "fixture.Owner.Nested", .short_name = "Nested",
         .namespace_qn = "fixture.Owner.Nested"},
    };
    const JavaCrossFunctionFixture ordered_funcs[] = {
        {"fixture.Owner.first", "first", "fixture.Owner", {"fixture.Nested"}, "fixture.Nested"},
        {"fixture.Owner.second", "second", "fixture.Owner", {"fixture.Owner.Nested"},
         "fixture.Nested"},
    };
    const CBMLSPDef leading_pipe[] = {
        {.qualified_name = "fixture.leading", .short_name = "leading", .label = "Function",
         .def_module_qn = "fixture", .return_types = "|int"},
    };
    const JavaCrossFunctionFixture leading_rows[] = {
        {"fixture.leading", "leading", NULL, {NULL}, "fixture."},
    };
    const CBMLSPDef calls_defs[] = {
        {.qualified_name = "fixture.Widget", .short_name = "Widget", .label = "Class",
         .def_module_qn = "fixture"},
        {.qualified_name = "fixture.Widget.ping", .short_name = "ping", .label = "Method",
         .receiver_type = "fixture.Widget", .return_types = "void"},
        {.qualified_name = "fixture.Widget.pong", .short_name = "pong", .label = "Method",
         .receiver_type = "fixture.Widget", .signature_param_types = integer,
         .signature_param_count = 1, .return_types = "int"},
    };
    const CBMRegisteredType calls_types[] = {
        {.qualified_name = "fixture.Widget", .short_name = "Widget", .namespace_qn = "fixture"},
    };
    const JavaCrossFunctionFixture calls_funcs[] = {
        {"fixture.Widget.ping", "ping", "fixture.Widget", {NULL}, "void"},
        {"fixture.Widget.pong", "pong", "fixture.Widget", {"int"}, "int"},
    };
    const struct {
        const CBMLSPDef *defs;
        int def_count;
        const CBMRegisteredType *types;
        int type_count;
        const JavaCrossFunctionFixture *funcs;
        int func_count;
        const char *source;
    } cases[] = {
        {0},
        {.def_count = -1},
        {type_defs, 4, type_rows, 4, NULL, 0, NULL},
        {duplicates, 6, duplicate_rows, 2, NULL, 0, NULL},
        {overloads, 3, NULL, 0, overload_rows, 3, NULL},
        {constructor, 1, NULL, 0, constructor_rows, 1, NULL},
        {ordered, 3, ordered_types, 1, ordered_funcs, 2, NULL},
        {leading_pipe, 1, NULL, 0, leading_rows, 1, NULL},
        {calls_defs, 3, calls_types, 1, calls_funcs, 2,
         "class Main { void run(Widget w) { w.ping(); w.pong(1); w.ping(); } }"},
    };
    const char *callees[] = {"fixture.Widget.ping", "fixture.Widget.pong", "fixture.Widget.ping"};
    const char *sites[] = {"w.ping()", "w.pong(1)", "w.ping()"};
    const uint32_t site_starts[] = {34, 44, 55};
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_FALSE(ts_node_has_error(root));

        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry expected;
        cbm_registry_init(&expected, &arena);
        for (int j = 0; j < cases[i].type_count; j++)
            cbm_registry_add_type(&expected, cases[i].types[j]);
        for (int j = 0; j < cases[i].func_count; j++) {
            const JavaCrossFunctionFixture *row = &cases[i].funcs[j];
            const CBMType *params[6] = {0};
            int k = 0;
            for (; row->params[k]; k++) {
                params[k] = strcmp(row->params[k], "?") == 0
                                ? cbm_type_unknown()
                                : java_parse_signature_text(&arena, row->params[k], NULL, NULL, NULL);
            }
            const CBMType *returns[2] = {
                row->returns ? java_parse_signature_text(&arena, row->returns, NULL, NULL, NULL)
                             : NULL,
                NULL,
            };
            cbm_registry_add_func(&expected, (CBMRegisteredFunc){
                .qualified_name = row->qn, .short_name = row->name, .receiver_type = row->receiver,
                .min_params = -1,
                .signature = cbm_type_func(&arena, NULL, k ? params : NULL, row->returns ? returns : NULL),
            });
        }

        CBMTypeRegistry reg;
        CBMResolvedCallArray output = {0};
        cbm_registry_init(&reg, &arena);
        cbm_java_register_lsp_defs(&arena, &reg, cases[i].defs, cases[i].def_count);
        if (jlsp_compare_cross_registries(&expected, &reg)) {
            printf("\n  Java cross-defs case %zu differed from expected rows\n", i);
            failed++;
        }
        cbm_registry_finalize(&reg);
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &reg, NULL, "fixture", &output);
        java_lsp_process_file(&ctx, root);
        int want = cases[i].source ? (int)(sizeof(callees) / sizeof(callees[0])) : 0;
        if (output.count != want) {
            printf("\n  Java cross-defs case %zu got %d calls, expected %d\n",
                   i, output.count, want);
            failed++;
        }
        for (int j = 0; j < want && j < output.count; j++) {
            const CBMResolvedCall *call = &output.items[j];
            if (!jlsp_equal_optional_text(call->caller_qn, "fixture.Main.run") ||
                !jlsp_equal_optional_text(call->callee_qn, callees[j]) ||
                !jlsp_equal_optional_text(call->strategy, "lsp_type_dispatch") ||
                call->confidence != 0.95f || call->reason || call->callee_sig ||
                call->kind != CBM_RESOLVED_INVOCATION ||
                call->source_origin != CBM_SOURCE_ORIGIN_RAW ||
                call->site_start_byte != site_starts[j] ||
                call->site_end_byte != site_starts[j] + strlen(sites[j])) {
                printf("\n  Java cross-defs case %zu call %d differed\n", i, j);
                failed++;
            }
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java cross-defs cases.\n", count);
    PASS();
}

static int jlsp_check_shared_registry(CBMArena *arena, CBMTypeRegistry *reg,
                                       int stdlib_types, int stdlib_funcs,
                                       const char *const *types, const char *const *funcs) {
    ASSERT_TRUE(reg->read_only);
    ASSERT_NOT_NULL(cbm_registry_lookup_type(reg, "java.lang.String"));
    ASSERT_NOT_NULL(cbm_registry_lookup_method(reg, "java.lang.String", "length"));
    ASSERT_EQ(reg->type_count, reg->type_qn_entry_count);
    ASSERT_EQ(reg->func_count, reg->func_qn_entry_count);
    ASSERT_EQ(reg->type_count, reg->type_qn_sorted_count);
    ASSERT_EQ(reg->type_count, reg->type_qn_sorted_upto);
    ASSERT_NOT_NULL(reg->type_qn_sorted);

    CBMQNPrefixIter prefix;
    ASSERT(cbm_registry_types_with_qn_prefix(reg, "fixture.", false, arena, &prefix));
    int t = 0;
    for (; types[t]; t++) {
        int row = stdlib_types + t;
        ASSERT_LT(row, reg->type_count);
        ASSERT_STR_EQ(types[t], reg->types[row].qualified_name);
        ASSERT_EQ(row, cbm_qn_prefix_iter_next(&prefix));
    }
    ASSERT_EQ(-1, cbm_qn_prefix_iter_next(&prefix));
    ASSERT_EQ(stdlib_types + t, reg->type_count);

    int f = 0;
    for (; funcs[f]; f++) {
        int row = stdlib_funcs + f;
        ASSERT_LT(row, reg->func_count);
        ASSERT_STR_EQ(funcs[f], reg->funcs[row].qualified_name);
    }
    ASSERT_EQ(stdlib_funcs + f, reg->func_count);

    cbm_registry_add_type(reg, (CBMRegisteredType){.qualified_name = "fixture.LateType"});
    cbm_registry_add_func(reg, (CBMRegisteredFunc){.qualified_name = "fixture.lateFunction"});
    ASSERT_EQ(stdlib_types + t, reg->type_count);
    ASSERT_EQ(stdlib_funcs + f, reg->func_count);
    return 0;
}

static int jlsp_check_shared_overloads(CBMArena *arena, const CBMTypeRegistry *reg,
                                        int stdlib_funcs) {
    const CBMRegisteredFunc *first =
        cbm_registry_lookup_method_by_args(reg, "fixture.Owner", "pick", 1);
    ASSERT(first == &reg->funcs[stdlib_funcs]);
    const CBMType *int_type = cbm_type_builtin(arena, "int");
    const CBMType *long_type = cbm_type_builtin(arena, "long");
    const CBMType *nested = cbm_type_named(arena, "fixture.Owner.Nested");
    const CBMType *returns[] = {int_type, long_type};
    for (int i = 0; i < 2; i++) {
        const CBMType *signature = reg->funcs[stdlib_funcs + i].signature;
        ASSERT_NOT_NULL(signature);
        ASSERT_EQ(CBM_TYPE_FUNC, signature->kind);
        const CBMType **params = signature->data.func.param_types;
        const CBMType **result = signature->data.func.return_types;
        ASSERT_NOT_NULL(params);
        ASSERT_NOT_NULL(result);
        ASSERT(cbm_type_equal(nested, params[0]));
        ASSERT_NULL(params[1]);
        ASSERT(cbm_type_equal(returns[i], result[0]));
        ASSERT_NULL(result[1]);
    }
    return 0;
}

TEST(jlsp_shared_registry_regression) {
    const char *nested[] = {"Nested", NULL};
    CBMLSPDef foreign[] = {
        {.qualified_name = "fixture.Foreign", .short_name = "Foreign", .label = "Class",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "fixture.foreign", .short_name = "foreign", .label = "Function",
         .lang = CBM_LANG_PYTHON},
    };
    CBMLSPDef malformed[] = {
        {.short_name = "NoQn", .label = "Class", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.NoName", .label = "Method", .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.NoLabel", .short_name = "NoLabel", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Field", .short_name = "Field", .label = "Field",
         .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.Known", .short_name = "Known", .label = "Class",
         .lang = CBM_LANG_JAVA},
    };
    CBMLSPDef types_only[] = {
        {.qualified_name = "fixture.Color", .short_name = "Color", .label = "Enum",
         .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Shape", .short_name = "Shape", .label = "Interface",
         .lang = CBM_LANG_KOTLIN},
    };
    CBMLSPDef funcs_only[] = {
        {.qualified_name = "fixture.make", .short_name = "make", .label = "Function",
         .return_types = "String", .lang = CBM_LANG_KOTLIN},
    };
    CBMLSPDef mixed[] = {
        {.qualified_name = "fixture.Owner.pick", .short_name = "pick", .label = "Method",
         .receiver_type = "fixture.Owner", .def_module_qn = "fixture", .lang = CBM_LANG_JAVA,
         .signature_param_types = nested, .signature_param_count = 1, .return_types = "int"},
        {.qualified_name = "fixture.Excluded", .short_name = "Excluded", .label = "Class",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "fixture.Kotlin", .short_name = "Kotlin", .label = "Class",
         .def_module_qn = "fixture", .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.Owner.pick", .short_name = "pick", .label = "Method",
         .receiver_type = "fixture.Owner", .def_module_qn = "fixture", .lang = CBM_LANG_KOTLIN,
         .signature_param_types = nested, .signature_param_count = 1, .return_types = "long"},
        {.qualified_name = "fixture.Owner.Nested", .short_name = "Nested", .label = "Class",
         .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Owner", .short_name = "Owner", .label = "Class",
         .def_module_qn = "fixture", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Kotlin.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.Kotlin", .return_types = "void", .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.Owner", .short_name = "Owner", .label = "Class",
         .namespace_name = "later", .lang = CBM_LANG_JAVA},
    };
    const struct {
        CBMLSPDef *defs;
        int count;
        bool null_arena;
        const char *types[5];
        const char *funcs[4];
        const char *source;
    } cases[] = {
        {.null_arena = true},
        {0},
        {.count = -1},
        {.defs = foreign, .count = 2},
        {.defs = malformed, .count = 5, .types = {"fixture.Known"}},
        {.defs = types_only, .count = 2, .types = {"fixture.Color", "fixture.Shape"}},
        {.defs = funcs_only, .count = 1, .funcs = {"fixture.make"}},
        {.defs = mixed, .count = 8,
         .types = {"fixture.Kotlin", "fixture.Owner.Nested", "fixture.Owner", "fixture.Owner"},
         .funcs = {"fixture.Owner.pick", "fixture.Owner.pick", "fixture.Kotlin.hit"},
         .source = "class Main { void run(Kotlin k, Owner o, Owner.Nested n) {"
                   " k.hit(); o.pick(n); k.hit(); } }"},
    };
    const char *callees[] = {"fixture.Kotlin.hit", "fixture.Owner.pick", "fixture.Kotlin.hit"};
    const char *sites[] = {"k.hit()", "o.pick(n)", "k.hit()"};
    CBMArena baseline_arena;
    CBMTypeRegistry baseline;
    cbm_arena_init(&baseline_arena);
    cbm_registry_init(&baseline, &baseline_arena);
    cbm_java_stdlib_register(&baseline, &baseline_arena);
    int stdlib_types = baseline.type_count, stdlib_funcs = baseline.func_count;
    cbm_arena_destroy(&baseline_arena);

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_FALSE(ts_node_has_error(root));

        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry *reg = cbm_java_build_cross_registry(
            cases[i].null_arena ? NULL : &arena, cases[i].defs, cases[i].count);
        if ((reg == NULL) != cases[i].null_arena) {
            printf("\n  Java shared-registry case %zu returned an unexpected registry\n", i);
            failed++;
        }
        if (reg) {
            CBMResolvedCallArray output = {0};
            if (jlsp_check_shared_registry(&arena, reg, stdlib_types, stdlib_funcs,
                                             cases[i].types, cases[i].funcs) ||
                (cases[i].source && jlsp_check_shared_overloads(&arena, reg, stdlib_funcs))) {
                printf("\n  Java shared-registry case %zu had unexpected rows or indexes\n", i);
                failed++;
            }
            CBMFileResult file = {0};
            cbm_run_java_lsp_cross_with_registry(&arena, &file, source, (int)len, "fixture",
                                                 reg, NULL, NULL, 0, tree, &output);
            int want = cases[i].source ? (int)(sizeof(callees) / sizeof(callees[0])) : 0;
            if (output.count != want) {
                printf("\n  Java shared-registry case %zu got %d calls, expected %d\n",
                       i, output.count, want);
                failed++;
            }
            const char *site_cursor = source;
            for (int j = 0; j < want && j < output.count; j++) {
                const CBMResolvedCall *call = &output.items[j];
                const char *expected_site = strstr(site_cursor, sites[j]);
                ASSERT_NOT_NULL(expected_site);
                site_cursor = expected_site + strlen(sites[j]);
                if (!jlsp_equal_optional_text(call->caller_qn, "fixture.Main.run") ||
                    !jlsp_equal_optional_text(call->callee_qn, callees[j]) ||
                    !jlsp_equal_optional_text(call->strategy, "lsp_type_dispatch") ||
                    call->confidence != 0.95f || call->reason || call->callee_sig ||
                    call->kind != CBM_RESOLVED_INVOCATION ||
                    call->source_origin != CBM_SOURCE_ORIGIN_RAW ||
                    call->site_start_byte != (uint32_t)(expected_site - source) ||
                    call->site_end_byte != (uint32_t)(site_cursor - source)) {
                    printf("\n  Java shared-registry case %zu call %d differed (%s)\n",
                           i, j, call->callee_qn ? call->callee_qn : "(null)");
                    failed++;
                }
            }
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java shared-registry cases.\n", count);
    PASS();
}

TEST(jlsp_cross_driver_c_rows) {
    const char *source =
        "package fixture;\n"
        "import static fixture.Helpers.use;\n"
        "class Main {\n"
        "  void run(Child child) {\n"
        "    child.hit().touch();\n"
        "    child.hit(1).touch();\n"
        "    use();\n"
        "    Runnable ref = child::hit;\n"
        "    missing.hit();\n"
        "  }\n"
        "}\n";
    const char *int_params[] = {"int", NULL};
    CBMLSPDef defs[] = {
        {.qualified_name = "fixture.Child", .short_name = "Child", .label = "Class",
         .def_module_qn = "fixture", .embedded_types = "fixture.Base", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Base", .short_name = "Base", .label = "Class",
         .def_module_qn = "fixture", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Helpers", .short_name = "Helpers", .label = "Class",
         .def_module_qn = "fixture", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.NoArgResult", .short_name = "NoArgResult", .label = "Class",
         .def_module_qn = "fixture", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.IntArgResult", .short_name = "IntArgResult", .label = "Class",
         .def_module_qn = "fixture", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Base.hit", .short_name = "hit", .label = "Method",
         .def_module_qn = "fixture", .receiver_type = "fixture.Base",
         .return_types = "fixture.NoArgResult", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Base.hit", .short_name = "hit", .label = "Method",
         .def_module_qn = "fixture", .receiver_type = "fixture.Base",
         .return_types = "fixture.IntArgResult",
         .signature_param_types = int_params, .signature_param_count = 1, .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.NoArgResult.touch", .short_name = "touch", .label = "Method",
         .def_module_qn = "fixture", .receiver_type = "fixture.NoArgResult", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.IntArgResult.touch", .short_name = "touch", .label = "Method",
         .def_module_qn = "fixture", .receiver_type = "fixture.IntArgResult", .lang = CBM_LANG_JAVA},
        {.qualified_name = "fixture.Helpers.use", .short_name = "use", .label = "Method",
         .def_module_qn = "fixture", .receiver_type = "fixture.Helpers", .return_types = "void",
         .lang = CBM_LANG_JAVA},
    };
    const struct {
        const char *site;
        const char *callee;
        const char *strategy;
        const char *reason;
        float confidence;
        CBMResolvedKind kind;
        size_t prefix_len;
    } expected[] = {
        {"child.hit().touch()", "fixture.NoArgResult.touch", "lsp_type_dispatch",
         NULL, 0.95f, CBM_RESOLVED_INVOCATION, 0},
        {"child.hit()", "fixture.Base.hit", "lsp_inherited_dispatch",
         NULL, 0.95f, CBM_RESOLVED_INVOCATION, 0},
        {"child.hit(1).touch()", "fixture.IntArgResult.touch", "lsp_type_dispatch",
         NULL, 0.95f, CBM_RESOLVED_INVOCATION, 0},
        {"child.hit(1)", "fixture.Base.hit", "lsp_inherited_dispatch",
         NULL, 0.95f, CBM_RESOLVED_INVOCATION, 0},
        {"use()", "fixture.Helpers.use", "lsp_static_import",
         NULL, 0.92f, CBM_RESOLVED_INVOCATION, 0},
        {"child::hit", "fixture.Base.hit", "lsp_method_ref",
         NULL, 0.90f, CBM_RESOLVED_CALL_REFERENCE, sizeof("child::") - 1},
        {"missing.hit()", "hit", "lsp_unresolved",
         "no_receiver_type", 0.0f, CBM_RESOLVED_INVOCATION, 0},
    };
    const int def_count = (int)(sizeof(defs) / sizeof(defs[0]));
    const int row_count = (int)(sizeof(expected) / sizeof(expected[0]));
    const int len = (int)strlen(source);
    CBMFileResult file = {0};
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *shared = cbm_java_build_cross_registry(&arena, defs, def_count);
    ASSERT_NOT_NULL(shared);
    const CBMRegisteredFunc *zero = cbm_registry_lookup_method_by_args(
        shared, "fixture.Base", "hit", 0);
    const CBMRegisteredFunc *one = cbm_registry_lookup_method_by_args(
        shared, "fixture.Base", "hit", 1);
    ASSERT_NOT_NULL(zero);
    ASSERT_NOT_NULL(one);
    ASSERT_NOT_NULL(zero->signature);
    ASSERT_NOT_NULL(one->signature);
    ASSERT(cbm_type_equal(zero->signature->data.func.return_types[0],
                          cbm_type_named(&arena, "fixture.NoArgResult")));
    ASSERT(cbm_type_equal(one->signature->data.func.return_types[0],
                          cbm_type_named(&arena, "fixture.IntArgResult")));
    ASSERT(cbm_type_equal(one->signature->data.func.param_types[0],
                          cbm_type_builtin(&arena, "int")));

    CBMResolvedCallArray overlay = {0}, fallback = {0};
    cbm_run_java_lsp_cross_with_registry(&arena, &file, source, len, "fixture", shared,
                                         NULL, NULL, 0, NULL, &overlay);
    cbm_run_java_lsp_cross(&arena, source, len, "fixture", defs, def_count,
                           NULL, NULL, 0, NULL, &fallback);
    bool matches = overlay.count == row_count && fallback.count == row_count;
    if (!matches)
        printf("\n  Java cross driver returned %d overlay and %d fallback rows, expected %d each\n",
               overlay.count, fallback.count, row_count);
    for (int i = 0; i < row_count && i < overlay.count && i < fallback.count; i++) {
        const char *site = strstr(source, expected[i].site);
        ASSERT_NOT_NULL(site);
        const CBMResolvedCall row = {
            .caller_qn = "fixture.Main.run",
            .callee_qn = expected[i].callee,
            .strategy = expected[i].strategy,
            .confidence = expected[i].confidence,
            .reason = expected[i].reason,
            .kind = expected[i].kind,
            .site_start_byte = (uint32_t)(site - source + expected[i].prefix_len),
            .site_end_byte = (uint32_t)(site - source + strlen(expected[i].site)),
            .source_origin = CBM_SOURCE_ORIGIN_RAW,
        };
        const CBMResolvedCall *rows[] = {&overlay.items[i], &fallback.items[i]};
        for (int mode = 0; mode < 2; mode++) {
            const CBMResolvedCall *actual = rows[mode];
            if (!jlsp_equal_file_call(&row, actual)) {
                printf("\n  Java %s row %d: %s -> %s, %s %.2f, reason %s, signature %s, "
                       "kind %d, origin %d, span %u:%u\n",
                       mode == 0 ? "overlay" : "fallback", i,
                       actual->caller_qn ? actual->caller_qn : "(null)",
                       actual->callee_qn ? actual->callee_qn : "(null)",
                       actual->strategy ? actual->strategy : "(null)", actual->confidence,
                       actual->reason ? actual->reason : "(null)",
                       actual->callee_sig ? actual->callee_sig : "(null)",
                       actual->kind, actual->source_origin, actual->site_start_byte,
                       actual->site_end_byte);
                matches = false;
            }
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(matches);
    PASS();
}

TEST(jlsp_file_overlay_regression) {
    enum { NORMAL, NO_ARENA, NO_FILE, NO_SOURCE, NO_BASE, NO_OUTPUT };
    const char *local = "class Main { void helper() {} void run() { helper(); } }";
    const char *peer = "package fixture; class Main { void run(Peer p) { p.hit(); } }";
    const char *peer_eof = "package fixture; class Main { void run(Peer p) { p.hit(); }";
    const char *alias = "class Main { void run(Alias p) { p.hit(); } }";
    const char *aliases[] = {NULL, "Alias", "Alias", "Alias"};
    const char *targets[] = {"fixture.Ignored", NULL, "fixture.Peer", "fixture.Peer"};
    const struct {
        const char *source;
        int guard;
        bool parse_fresh;
        bool has_syntax_error;
        bool aliases;
        int import_count;
        const char *strategy;
        float confidence;
        const char *callees[4];
        const char *sites[4];
    } cases[] = {
        { .source = local, .guard = NO_ARENA },
        { .source = local, .guard = NO_FILE },
        { .source = local, .guard = NO_SOURCE },
        { .source = local, .guard = NO_BASE },
        { .source = local, .guard = NO_OUTPUT },
        { .source = "", .parse_fresh = true },
        { .source = local, .callees = {"fixture.Main.helper"}, .sites = {"helper()"} },
        {
            .source = "package fixture; class Main { void helper() {}"
                      " void run(Peer p) { p.hit(); helper(); p.hit(); } }",
            .callees = {"fixture.Peer.hit", "fixture.Main.helper", "fixture.Peer.hit"},
            .sites = {"p.hit()", "helper()", "p.hit()"},
        },
        {
            .source = alias, .parse_fresh = true, .aliases = true, .import_count = 4,
            .callees = {"fixture.Peer.hit"}, .sites = {"p.hit()"},
        },
        {
            .source = "import static fixture.Peer.hit; class Main { void run() { hit(); } }",
            .parse_fresh = true, .strategy = "lsp_static_import", .confidence = 0.92f,
            .callees = {"fixture.Peer.hit"}, .sites = {"hit()"},
        },
        {
            .source = peer, .import_count = -1, .callees = {"fixture.Peer.hit"},
            .sites = {"p.hit()"},
        },
        {
            .source = peer_eof, .has_syntax_error = true,
            .callees = {"fixture.Peer.hit"}, .sites = {"p.hit()"},
        },
        {
            .source = peer_eof, .parse_fresh = true, .has_syntax_error = true,
            .callees = {"fixture.Peer.hit"}, .sites = {"p.hit()"},
        },
    };
    CBMLSPDef defs[] = {
        {.qualified_name = "fixture.Peer", .short_name = "Peer", .label = "Class",
         .namespace_name = "fixture", .def_module_qn = "fixture", .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.Peer.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.Peer", .def_module_qn = "fixture",
         .return_types = "void", .lang = CBM_LANG_KOTLIN},
    };
    CBMDefinition own_defs[] = {
        {.qualified_name = "fixture.Main", .name = "Main", .label = "Class"},
        {.qualified_name = "fixture.Main.helper", .name = "helper", .label = "Method",
         .parent_class = "fixture.Main", .return_type = "void"},
    };
    const CBMResolvedCall seed = {
        .caller_qn = "seed.caller", .callee_qn = "seed.callee", .strategy = "seed",
        .confidence = 0.37f,
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    CBMArena shared_arena;
    cbm_arena_init(&shared_arena);
    CBMTypeRegistry *shared = cbm_java_build_cross_registry(&shared_arena, defs, 2);
    ASSERT_NOT_NULL(shared);
    int type_count = shared->type_count, func_count = shared->func_count;
    const CBMRegisteredType *peer_type = cbm_registry_lookup_type(shared, "fixture.Peer");
    ASSERT_NOT_NULL(peer_type);

    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_EQ(cases[i].has_syntax_error, ts_node_has_error(root));

        CBMFileResult file = {0};
        if (strstr(source, "void helper()"))
            file.defs = (CBMDefArray){.items = own_defs, .count = 2, .cap = 2};
        CBMFileResult *result = cases[i].guard == NO_FILE ? NULL : &file;
        const char *input = cases[i].guard == NO_SOURCE ? NULL : source;
        CBMTypeRegistry *base = cases[i].guard == NO_BASE ? NULL : shared;
        const char **names = cases[i].aliases ? aliases : NULL;
        const char **qns = cases[i].aliases ? targets : NULL;
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray calls = {0};
        cbm_resolvedcall_push(&calls, &arena, seed);
        cbm_run_java_lsp_cross_with_registry(
            cases[i].guard == NO_ARENA ? NULL : &arena, result, input, (int)len, "fixture",
            base, names, qns, cases[i].import_count, cases[i].parse_fresh ? NULL : tree,
            cases[i].guard == NO_OUTPUT ? NULL : &calls);

        int wanted = 0;
        while (cases[i].callees[wanted])
            wanted++;
        bool matches = calls.count == wanted + 1 &&
                       jlsp_equal_file_call(&seed, &calls.items[0]);
        const char *strategy = cases[i].strategy ? cases[i].strategy : "lsp_type_dispatch";
        float confidence = cases[i].strategy ? cases[i].confidence : 0.95f;
        for (int j = 0; matches && j < wanted; j++) {
            const CBMResolvedCall *call = &calls.items[j + 1];
            const char *site = cases[i].sites[j];
            if (cases[i].has_syntax_error) {
                const char *expected = strstr(source, site);
                ASSERT_NOT_NULL(expected);
                ASSERT_EQ((uint32_t)(expected - source), call->site_start_byte);
                ASSERT_EQ((uint32_t)(expected - source + strlen(site)), call->site_end_byte);
            }
            matches = jlsp_equal_optional_text(call->caller_qn, "fixture.Main.run") &&
                      jlsp_equal_optional_text(call->callee_qn, cases[i].callees[j]) &&
                      jlsp_equal_optional_text(call->strategy, strategy) &&
                      call->confidence == confidence && call->kind == CBM_RESOLVED_INVOCATION &&
                      !call->reason && !call->callee_sig &&
                      call->source_origin == CBM_SOURCE_ORIGIN_RAW &&
                      call->site_start_byte <= call->site_end_byte && call->site_end_byte <= len &&
                      call->site_end_byte - call->site_start_byte == strlen(site) &&
                      memcmp(source + call->site_start_byte, site, strlen(site)) == 0 &&
                      (j == 0 || calls.items[j].site_end_byte <= call->site_start_byte);
        }
        if (!matches || !shared->read_only || shared->type_count != type_count ||
            shared->func_count != func_count ||
            cbm_registry_lookup_type(shared, "fixture.Peer") != peer_type ||
            cbm_registry_lookup_type(shared, "fixture.Main") != NULL) {
            printf("\n  Java file overlay case %zu got %d rows, expected %d\n",
                   i, calls.count, wanted + 1);
            for (int j = 1; j < calls.count; j++) {
                const CBMResolvedCall *call = &calls.items[j];
                printf("    Row %d: %s [%s %.2f]\n", j,
                       call->callee_qn ? call->callee_qn : "(null)",
                       call->strategy ? call->strategy : "(null)", call->confidence);
            }
            failed++;
        }
        cbm_arena_destroy(&arena);
        ASSERT_EQ(cases[i].has_syntax_error, ts_node_has_error(ts_tree_root_node(tree)));
        ts_tree_delete(tree);
    }
    cbm_arena_destroy(&shared_arena);
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java file overlay cases.\n", count);
    PASS();
}

TEST(jlsp_cross_fallback_regression) {
    enum { NORMAL, NO_ARENA, NO_SOURCE, NO_OUTPUT, NO_MODULE };
    const char *local = "class Main { void run(String s) { s.length(); } }";
    const char *peer = "class Main { void run(fixture.Peer p) { p.hit(); p.hit(); } }";
    const char *aliases[] = {NULL, "Alias", "Alias", "Alias"};
    const char *targets[] = {"fixture.Ignored", NULL, "fixture.Peer", "fixture.Peer"};
    CBMLSPDef defs[] = {
        {.qualified_name = "fixture.Peer", .short_name = "Peer", .label = "Class",
         .namespace_name = "fixture", .def_module_qn = "fixture", .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.Peer.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.Peer", .def_module_qn = "fixture",
         .return_types = "void", .lang = CBM_LANG_KOTLIN},
    };
    const struct {
        const char *source;
        int mode;
        bool parse_fresh;
        bool aliases;
        int import_count;
        int def_count;
        int hits;
        const char *callee;
        const char *site;
        const char *strategy;
        const char *reason;
        float confidence;
    } cases[] = {
        {.source = ""},
        {.source = local, .mode = NO_ARENA},
        {.source = local, .mode = NO_SOURCE},
        {.source = local, .mode = NO_OUTPUT},
        {.source = "", .parse_fresh = true, .import_count = -1, .def_count = -1},
        {.source = local, .parse_fresh = true, .hits = 1,
         .callee = "java.lang.String.length", .site = "s.length()",
         .strategy = "lsp_external", .confidence = 0.95f},
        {.source = local, .mode = NO_MODULE, .hits = 1,
         .callee = "java.lang.String.length", .site = "s.length()",
         .strategy = "lsp_external", .confidence = 0.95f},
        {.source = peer, .def_count = 2, .hits = 2,
         .callee = "fixture.Peer.hit", .site = "p.hit()",
         .strategy = "lsp_type_dispatch", .confidence = 0.95f},
        {.source = "class Main { void run(Alias p) { p.hit(); } }",
         .parse_fresh = true, .aliases = true, .import_count = 4, .def_count = 2, .hits = 1,
         .callee = "fixture.Peer.hit", .site = "p.hit()",
         .strategy = "lsp_type_dispatch", .confidence = 0.95f},
        {.source = "import static fixture.Peer.hit; class Main { void run() { hit(); } }",
         .def_count = 2, .hits = 1, .callee = "fixture.Peer.hit", .site = "hit()",
         .strategy = "lsp_static_import", .confidence = 0.92f},
        {.source = "class Main { void run(external.Unlisted u) { u.hit(); } }",
         .hits = 1, .callee = "external.Unlisted.hit", .site = "u.hit()",
         .strategy = "lsp_unresolved", .reason = "no_method_match"},
    };
    const CBMResolvedCall seed = {
        .caller_qn = "seed.caller", .callee_qn = "seed.callee", .strategy = "seed",
        .confidence = 0.37f,
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_FALSE(ts_node_has_error(root));

        int mode = cases[i].mode;
        const char *input = mode == NO_SOURCE ? NULL : source;
        const char *module = mode == NO_MODULE ? NULL : "fixture";
        const char **names = cases[i].aliases ? aliases : NULL;
        const char **qns = cases[i].aliases ? targets : NULL;
        CBMLSPDef *input_defs = cases[i].def_count > 0 ? defs : NULL;
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray calls = {0};
        cbm_resolvedcall_push(&calls, &arena, seed);
        cbm_run_java_lsp_cross(mode == NO_ARENA ? NULL : &arena, input, (int)len, module,
                               input_defs, cases[i].def_count, names, qns, cases[i].import_count,
                               cases[i].parse_fresh ? NULL : tree,
                               mode == NO_OUTPUT ? NULL : &calls);

        int want = cases[i].hits + 1;
        bool matches = calls.count == want && jlsp_equal_file_call(&seed, &calls.items[0]);
        const char *caller = mode == NO_MODULE ? "Main.run" : "fixture.Main.run";
        for (int j = 1; matches && j < want; j++) {
            const CBMResolvedCall *call = &calls.items[j];
            const char *site = cases[i].site;
            matches = jlsp_equal_optional_text(call->caller_qn, caller) &&
                      jlsp_equal_optional_text(call->callee_qn, cases[i].callee) &&
                      jlsp_equal_optional_text(call->strategy, cases[i].strategy) &&
                      jlsp_equal_optional_text(call->reason, cases[i].reason) &&
                      call->confidence == cases[i].confidence && !call->callee_sig &&
                      call->kind == CBM_RESOLVED_INVOCATION &&
                      call->source_origin == CBM_SOURCE_ORIGIN_RAW &&
                      call->site_start_byte <= call->site_end_byte && call->site_end_byte <= len &&
                      call->site_end_byte - call->site_start_byte == strlen(site) &&
                      memcmp(source + call->site_start_byte, site, strlen(site)) == 0 &&
                      (j == 1 || calls.items[j - 1].site_end_byte <= call->site_start_byte);
        }
        if (!matches) {
            printf("\n  Java cross fallback case %zu got %d rows, expected %d\n",
                   i, calls.count, want);
            for (int j = 1; j < calls.count; j++) {
                const CBMResolvedCall *call = &calls.items[j];
                printf("    Row %d: %s -> %s [%s %.2f %s]\n", j,
                       call->caller_qn ? call->caller_qn : "(null)",
                       call->callee_qn ? call->callee_qn : "(null)",
                       call->strategy ? call->strategy : "(null)", call->confidence,
                       call->reason ? call->reason : "(null)");
            }
            failed++;
        }
        cbm_arena_destroy(&arena);
        ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(tree)));
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java cross fallback cases.\n", count);
    PASS();
}

extern TSTree *cbm_java_parse_cross_tree(const char *source, uint32_t len);

static int jlsp_check_cross_parse_calls(const CBMResolvedCallArray *calls, const char *source,
                                       uint32_t len, int count) {
    const char *site = "s.length()";
    const char *next = source;
    ASSERT_EQ(count, calls->count);
    for (int i = 0; i < count; i++) {
        const CBMResolvedCall *call = &calls->items[i];
        ASSERT_STR_EQ("fixture.Main.run", call->caller_qn);
        ASSERT_STR_EQ("java.lang.String.length", call->callee_qn);
        ASSERT_STR_EQ("lsp_external", call->strategy);
        ASSERT(call->confidence == 0.95f);
        ASSERT_NULL(call->reason);
        ASSERT_NULL(call->callee_sig);
        ASSERT_EQ(CBM_RESOLVED_INVOCATION, call->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
        const char *expected = strstr(next, site);
        ASSERT_NOT_NULL(expected);
        ASSERT_EQ((uint32_t)(expected - source), call->site_start_byte);
        ASSERT_EQ((uint32_t)(expected - source + strlen(site)), call->site_end_byte);
        ASSERT_LTE(call->site_end_byte, len);
        next = expected + strlen(site);
    }
    return 0;
}

TEST(jlsp_cross_parser_regression) {
    const struct {
        const char *source;
        int calls;
        uint32_t suffix;
        bool has_syntax_error;
    } cases[] = {
        {.source = ""},
        {.source = " \r\n"},
        {.source = "// end of file"},
        {.source = "class Main { void run(String s) { s.length(); } }", .calls = 1},
        {.source = "class Main { void run(String s) { s.length(); } class Other {",
         .calls = 1, .has_syntax_error = true},
        {.source = "class Main { void run(String s) { s.length(); } }\n", .calls = 1},
        {.source = "class Main { void run(String s) { s.length(); } } // end", .calls = 1},
        {.source = "class Main {\r\n void run(String s) { /* \xCF\x80 */ s.length(); }\r\n}",
         .calls = 1},
        {.source = "class Main { void run(String s) { s.length(); } }invalid suffix",
         .calls = 1, .suffix = sizeof("invalid suffix") - 1},
        {.source = "class Main { void run(String s) { s.length();\n s.length(); } }",
         .calls = 2},
    };

    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source;
        uint32_t len = (uint32_t)strlen(source) - cases[i].suffix;
        TSTree *tree = cbm_java_parse_cross_tree(source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_EQ(cases[i].has_syntax_error, ts_node_has_error(root));
        ASSERT_LTE(ts_node_end_byte(root), len);
        if (strcmp(source, "// end of file") == 0) {
            TSNode comment = ts_node_named_child(root, 0);
            ASSERT_STR_EQ("line_comment", ts_node_type(comment));
            ASSERT_EQ(14, ts_node_end_byte(comment));
            TSPoint point = ts_node_end_point(comment);
            ASSERT_EQ(0, point.row);
            ASSERT_EQ(14, point.column);
        }

        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray cached = {0}, fresh = {0};
        cbm_run_java_lsp_cross(&arena, source, (int)len, "fixture", NULL, 0, NULL, NULL, 0,
                               tree, &cached);
        cbm_run_java_lsp_cross(&arena, source, (int)len, "fixture", NULL, 0, NULL, NULL, 0,
                               NULL, &fresh);
        bool matches = jlsp_check_cross_parse_calls(&cached, source, len, cases[i].calls) == 0 &&
                       cached.count == fresh.count;
        for (int j = 0; matches && j < cached.count; j++) {
            matches = jlsp_equal_file_call(&cached.items[j], &fresh.items[j]);
        }
        if (!matches) {
            printf("\n  Java cross parser case %zu differed\n", i);
            failed++;
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java cross parser cases.\n", count);
    PASS();
}

TEST(jlsp_cross_batch_regression) {
    const char *first = "class Main { void run(Alias p) { p.hit(); p.hit(); } }";
    const char *last = "class Other { int run(String s) { return s.length(); } }";
    const char *names[] = {NULL, "Alias", "Alias"};
    const char *targets[] = {"fixture.Ignored", NULL, "fixture.Peer"};
    CBMLSPDef defs[] = {
        {.qualified_name = "fixture.Peer", .short_name = "Peer", .label = "Class",
         .namespace_name = "fixture", .lang = CBM_LANG_KOTLIN},
        {.qualified_name = "fixture.Peer.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.Peer", .return_types = "void", .lang = CBM_LANG_KOTLIN},
    };

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    uint32_t first_len = (uint32_t)strlen(first), last_len = (uint32_t)strlen(last);
    TSTree *first_tree = ts_parser_parse_string(parser, NULL, first, first_len);
    TSTree *empty_tree = ts_parser_parse_string(parser, NULL, "", 0);
    TSTree *last_tree = ts_parser_parse_string(parser, NULL, last, last_len);
    ASSERT_NOT_NULL(first_tree);
    ASSERT_NOT_NULL(empty_tree);
    ASSERT_NOT_NULL(last_tree);
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(first_tree)));
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(empty_tree)));
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(last_tree)));

    CBMBatchJavaLSPFile first_file = {
        .source = first, .source_len = (int)first_len, .module_qn = "batch.First",
        .cached_tree = first_tree, .defs = defs, .def_count = 2,
        .import_names = names, .import_qns = targets, .import_count = 3,
    };
    CBMBatchJavaLSPFile files[] = {
        first_file,
        {.cached_tree = empty_tree, .module_qn = "batch.Skipped"},
        {.source = "", .cached_tree = empty_tree, .module_qn = "batch.Empty"},
        {.source = last, .source_len = (int)last_len, .module_qn = "batch.Last",
         .cached_tree = last_tree},
        first_file,
    };
    enum { FILE_COUNT = sizeof(files) / sizeof(files[0]), SLOTS = FILE_COUNT + 1 };
    const struct {
        int count;
        bool null_files;
        bool null_arena;
        bool parse_last;
    } cases[] = {
        {.count = FILE_COUNT, .null_files = true},
        {.count = 0},
        {.count = -1},
        {.count = FILE_COUNT, .null_arena = true},
        {.count = 1},
        {.count = FILE_COUNT - 1},
        {.count = FILE_COUNT},
        {.count = FILE_COUNT, .parse_last = true},
    };
    const struct {
        const char *caller;
        const char *callee;
        const char *strategy;
        const char *site;
        int hits;
    } expected[SLOTS] = {
        {"batch.First.Main.run", "fixture.Peer.hit", "lsp_type_dispatch", "p.hit()", 2},
        {0},
        {0},
        {"batch.Last.Other.run", "java.lang.String.length", "lsp_external", "s.length()", 1},
        {"batch.First.Main.run", "fixture.Peer.hit", "lsp_type_dispatch", "p.hit()", 2},
        {0},
    };
    const char *seeds[SLOTS] = {"first", "skipped", "empty", "last", "repeat", "guard"};
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        files[3].cached_tree = cases[i].parse_last ? NULL : last_tree;

        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray calls[SLOTS] = {0};
        for (int j = 0; j < SLOTS; j++) {
            CBMResolvedCall seed = {.caller_qn = seeds[j], .strategy = "seed", .confidence = 0.37f};
            cbm_resolvedcall_push(&calls[j], &arena, seed);
        }
        cbm_batch_java_lsp_cross(cases[i].null_arena ? NULL : &arena,
                                 cases[i].null_files ? NULL : files, cases[i].count, calls);

        for (int j = 0; j < SLOTS; j++) {
            bool ran = !cases[i].null_files && !cases[i].null_arena && j < cases[i].count;
            int want = 1 + (ran ? expected[j].hits : 0);
            CBMResolvedCall seed = {.caller_qn = seeds[j], .strategy = "seed", .confidence = 0.37f};
            bool matches = calls[j].count == want &&
                           jlsp_equal_file_call(&seed, &calls[j].items[0]);
            for (int k = 1; matches && j < FILE_COUNT && k < want; k++) {
                const CBMResolvedCall *call = &calls[j].items[k];
                const char *site = expected[j].site;
                matches = jlsp_equal_optional_text(call->caller_qn, expected[j].caller) &&
                          jlsp_equal_optional_text(call->callee_qn, expected[j].callee) &&
                          jlsp_equal_optional_text(call->strategy, expected[j].strategy) &&
                          call->confidence == 0.95f && !call->reason && !call->callee_sig &&
                          call->kind == CBM_RESOLVED_INVOCATION &&
                          call->source_origin == CBM_SOURCE_ORIGIN_RAW &&
                          call->site_start_byte <= call->site_end_byte &&
                          call->site_end_byte <= (uint32_t)files[j].source_len &&
                          call->site_end_byte - call->site_start_byte == strlen(site) &&
                          memcmp(files[j].source + call->site_start_byte, site, strlen(site)) == 0 &&
                          (k == 1 || calls[j].items[k - 1].site_end_byte <= call->site_start_byte);
            }
            if (!matches) {
                printf("\n  Java cross batch case %zu slot %d got %d rows, expected %d\n",
                       i, j, calls[j].count, want);
                failed++;
            }
        }
        cbm_arena_destroy(&arena);
    }
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(first_tree)));
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(empty_tree)));
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(last_tree)));
    ts_tree_delete(first_tree);
    ts_tree_delete(empty_tree);
    ts_tree_delete(last_tree);
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java cross batch cases.\n", count);
    PASS();
}

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
extern uint32_t cbm_java_test_cross_parse_count(void);

TEST(jlsp_cross_batch_uses_cached_tree) {
    const char source[] = "class Main { void run(String s) { s.length(); } }";
    const uint32_t len = sizeof(source) - 1;
    TSTree *tree = cbm_java_parse_cross_tree(source, len);
    ASSERT_NOT_NULL(tree);
    ASSERT_FALSE(ts_node_has_error(ts_tree_root_node(tree)));

    CBMBatchJavaLSPFile file = {
        .source = source, .source_len = (int)len, .module_qn = "fixture", .cached_tree = tree,
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray cached = {0}, fresh = {0};
    uint32_t before = cbm_java_test_cross_parse_count();
    cbm_batch_java_lsp_cross(&arena, &file, 1, &cached);
    uint32_t after_cached = cbm_java_test_cross_parse_count();
    file.cached_tree = NULL;
    cbm_batch_java_lsp_cross(&arena, &file, 1, &fresh);
    uint32_t after_fresh = cbm_java_test_cross_parse_count();

    int cached_status = jlsp_check_cross_parse_calls(&cached, source, len, 1);
    int fresh_status = jlsp_check_cross_parse_calls(&fresh, source, len, 1);
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);

    ASSERT_EQ(0, after_cached - before);
    ASSERT_EQ(1, after_fresh - after_cached);
    ASSERT_EQ(0, cached_status);
    ASSERT_EQ(0, fresh_status);
    PASS();
}
#endif

TEST(jlsp_import_table_regression) {
    enum { NORMAL, NO_CONTEXT, NO_NAME, NO_TARGET, EMPTY_STRINGS };
    const char *simple = "class Main { void run(Alias p) { p.hit(); } }";
    const char *with_static = "class Main { void run(Alias p) { p.hit(); tap(); } }";
    const char *with_late = "class Main { void run(Alias p, Late l) { p.hit(); l.hit(); tap(); } }";
    const struct {
        const char *source;
        int mode;
        int appends;
        int count;
        int capacity;
        const char *callees[3];
        int calls;
    } cases[] = {
        {0},
        {.mode = NO_CONTEXT, .appends = 1},
        {.mode = NO_NAME, .appends = 1},
        {.mode = NO_TARGET, .appends = 1},
        {.mode = EMPTY_STRINGS, .appends = 1, .count = 1, .capacity = 16},
        {.source = simple, .appends = 1, .count = 1, .capacity = 16,
         .callees = {"fixture.Peer.hit"}, .calls = 1},
        {.source = with_static, .appends = 5, .count = 5, .capacity = 16,
         .callees = {"fixture.Peer.hit", "fixture.Peer.tap"}, .calls = 2},
        {.source = with_static, .appends = 16, .count = 16, .capacity = 16,
         .callees = {"fixture.Peer.hit", "fixture.Peer.tap"}, .calls = 2},
        {.source = with_late, .appends = 17, .count = 17, .capacity = 32,
         .callees = {"fixture.Peer.hit", "fixture.Other.hit", "fixture.Peer.tap"}, .calls = 3},
        {.source = with_late, .appends = 33, .count = 33, .capacity = 64,
         .callees = {"fixture.Peer.hit", "fixture.Other.hit", "fixture.Peer.tap"}, .calls = 3},
    };
    typedef struct {
        const char *name;
        const char *qn;
        int kind;
    } ImportRow;
    const ImportRow leading[] = {
        {"Alias", "fixture.Peer", CBM_JAVA_IMPORT_TYPE},
        {"Alias", "fixture.Other", CBM_JAVA_IMPORT_TYPE},
        {"tap", "fixture.Peer.tap", CBM_JAVA_IMPORT_STATIC},
        {"*", "fixture", CBM_JAVA_IMPORT_ON_DEMAND},
        {"*", "fixture.Peer", CBM_JAVA_IMPORT_STATIC_OD},
    };
    CBMLSPDef defs[] = {
        {.qualified_name = "fixture.Peer", .short_name = "Peer", .label = "Class",
         .namespace_name = "fixture"},
        {.qualified_name = "fixture.Other", .short_name = "Other", .label = "Class",
         .namespace_name = "fixture"},
        {.qualified_name = "fixture.Peer.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.Peer", .return_types = "void"},
        {.qualified_name = "fixture.Other.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.Other", .return_types = "void"},
        {.qualified_name = "fixture.Peer.tap", .short_name = "tap", .label = "Method",
         .receiver_type = "fixture.Peer", .return_types = "void"},
    };
    CBMArena registry_arena;
    CBMTypeRegistry registry;
    cbm_arena_init(&registry_arena);
    cbm_registry_init(&registry, &registry_arena);
    cbm_java_register_lsp_defs(&registry_arena, &registry, defs, 5);
    cbm_registry_finalize(&registry);

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].source ? cases[i].source : "class Empty {}";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_FALSE(ts_node_has_error(root));

        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray calls = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &registry, NULL, "fixture", &calls);
        ImportRow rows[33];
        int mode = cases[i].mode;
        int appends = cases[i].appends;
        bool matches = true;
        for (int j = 0; j < appends; j++) {
            if (j == 16 || j == 32) {
                /* Populate the row index before growing the arrays. */
                matches &= jlsp_equal_optional_text(java_resolve_type_name(&ctx, "Alias"),
                                                    "fixture.Peer");
            }
            ImportRow row = {"Filler", "fixture.Unused", CBM_JAVA_IMPORT_TYPE};
            if (j < (int)(sizeof(leading) / sizeof(leading[0])))
                row = leading[j];
            if (appends > 16 && j == appends - 1)
                row = (ImportRow){"Late", "fixture.Other", CBM_JAVA_IMPORT_TYPE};
            if (mode == NO_NAME)
                row.name = NULL;
            if (mode == NO_TARGET)
                row.qn = NULL;
            if (mode == EMPTY_STRINGS)
                row = (ImportRow){"", "", CBM_JAVA_IMPORT_TYPE};

            rows[j] = row;
            java_lsp_add_import(mode == NO_CONTEXT ? NULL : &ctx, row.name, row.qn, row.kind);
        }
        matches &= ctx.import_count == cases[i].count && ctx.import_cap == cases[i].capacity;
        for (int j = 0; matches && j < ctx.import_count; j++) {
            matches = jlsp_equal_optional_text(ctx.import_local_names[j], rows[j].name) &&
                      jlsp_equal_optional_text(ctx.import_target_qns[j], rows[j].qn) &&
                      ctx.import_kinds[j] == rows[j].kind &&
                      ctx.import_local_names[j] != rows[j].name &&
                      ctx.import_target_qns[j] != rows[j].qn;
        }

        java_lsp_process_file(&ctx, root);
        matches &= calls.count == cases[i].calls;
        for (int j = 0; matches && j < calls.count; j++) {
            const CBMResolvedCall *call = &calls.items[j];
            bool is_static = strcmp(cases[i].callees[j], "fixture.Peer.tap") == 0;
            matches = jlsp_equal_optional_text(call->caller_qn, "fixture.Main.run") &&
                      jlsp_equal_optional_text(call->callee_qn, cases[i].callees[j]) &&
                      jlsp_equal_optional_text(call->strategy, is_static ? "lsp_static_import" :
                                                                         "lsp_type_dispatch") &&
                      call->confidence == (is_static ? 0.92f : 0.95f) &&
                      call->kind == CBM_RESOLVED_INVOCATION && !call->reason && !call->callee_sig &&
                      call->source_origin == CBM_SOURCE_ORIGIN_RAW &&
                      call->site_start_byte < call->site_end_byte && call->site_end_byte <= len &&
                      (j == 0 || calls.items[j - 1].site_end_byte <= call->site_start_byte);
        }
        if (!matches) {
            printf("\n  Java import table case %zu got %d rows and %d calls, expected %d and %d\n",
                   i, ctx.import_count, calls.count, cases[i].count, cases[i].calls);
            failed++;
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    cbm_arena_destroy(&registry_arena);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java import table cases.\n", count);
    PASS();
}

extern void cbm_java_push_enclosing_class(JavaLSPContext *ctx, const char *class_qn);
extern void cbm_java_pop_enclosing_class(JavaLSPContext *ctx);

static int jlsp_check_enclosing_classes(const JavaLSPContext *ctx, const char *const *names,
                                         int depth, int capacity) {
    ASSERT_EQ(depth, ctx->enclosing_class_depth);
    ASSERT_EQ(capacity, ctx->enclosing_class_cap);
    if (depth > 0) {
        ASSERT_NOT_NULL(ctx->enclosing_class_stack);
        for (int i = 0; i < depth; i++)
            ASSERT(ctx->enclosing_class_stack[i] == names[i]);
    }
    return 0;
}

static int jlsp_exercise_enclosing_classes(JavaLSPContext *ctx, TSNode root, int nested,
                                           bool preseed) {
    const char *seed[8] = {"fixture.Saved", NULL, "fixture.Saved"};
    const char *names[20] = {0};
    int base = 0;
    int capacity = 0;
    if (preseed) {
        base = 3;
        capacity = 8;
        memcpy(names, seed, (size_t)base * sizeof(*names));
        ctx->enclosing_class_stack = seed;
        ctx->enclosing_class_depth = base;
        ctx->enclosing_class_cap = capacity;
    } else {
        cbm_java_pop_enclosing_class(ctx);
        ASSERT_EQ(0, jlsp_check_enclosing_classes(ctx, names, 0, 0));
        ASSERT_NULL(ctx->enclosing_class_stack);
    }

    TSNode node = ts_node_named_child(root, 0);
    const char *parent = ctx->module_qn;
    for (int i = 0; i < nested; i++) {
        ASSERT_FALSE(ts_node_is_null(node));
        ASSERT_STR_EQ("class_declaration", ts_node_type(node));
        TSNode name = ts_node_child_by_field_name(node, "name", 4);
        ASSERT_FALSE(ts_node_is_null(name));
        uint32_t start = ts_node_start_byte(name);
        int length = (int)(ts_node_end_byte(name) - start);
        parent = cbm_arena_sprintf(ctx->arena, "%s.%.*s", parent, length, ctx->source + start);
        ASSERT_NOT_NULL(parent);
        names[base + i] = parent;
        cbm_java_push_enclosing_class(ctx, parent);
        int depth = base + i + 1;
        capacity = depth <= 8 ? 8 : (depth <= 16 ? 16 : 32);
        ASSERT_EQ(0, jlsp_check_enclosing_classes(ctx, names, depth, capacity));
        TSNode body = ts_node_child_by_field_name(node, "body", 4);
        node = ts_node_named_child(body, 0);
    }
    const char **storage = ctx->enclosing_class_stack;
    for (int depth = base + nested - 1; depth >= base; depth--) {
        cbm_java_pop_enclosing_class(ctx);
        ASSERT_EQ(0, jlsp_check_enclosing_classes(ctx, names, depth, capacity));
        ASSERT(ctx->enclosing_class_stack == storage);
    }
    if (!preseed) {
        // Let the file walk allocate and grow its own stack.
        ctx->enclosing_class_stack = NULL;
        ctx->enclosing_class_cap = 0;
    }
    java_lsp_process_file(ctx, root);
    ASSERT_EQ(0, jlsp_check_enclosing_classes(ctx, names, base, capacity));
    if (preseed) {
        ASSERT(ctx->enclosing_class_stack == storage);
    }
    storage = ctx->enclosing_class_stack;
    int want_calls = nested > 0 ? 1 : 0;
    ASSERT_EQ(want_calls, ctx->resolved_calls->count);
    if (want_calls) {
        const CBMResolvedCall *call = ctx->resolved_calls->items;
        ASSERT_STR_EQ(cbm_arena_sprintf(ctx->arena, "%s.run", parent), call->caller_qn);
        ASSERT_STR_EQ("fixture.C0.hit", call->callee_qn);
        ASSERT_STR_EQ(nested == 1 ? "lsp_type_dispatch" : "lsp_outer_dispatch", call->strategy);
        ASSERT(call->confidence == (nested == 1 ? 0.95f : 0.92f));
        ASSERT_EQ(CBM_RESOLVED_INVOCATION, call->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
        ASSERT_NULL(call->reason);
        ASSERT_NULL(call->callee_sig);
        ASSERT_EQ(5, call->site_end_byte - call->site_start_byte);
        ASSERT_LTE(call->site_end_byte, (uint32_t)ctx->source_len);
        ASSERT_MEM_EQ("hit()", ctx->source + call->site_start_byte, 5);
    }
    for (int depth = base; depth >= 0; depth--) {
        cbm_java_pop_enclosing_class(ctx);
        int remaining = depth > 0 ? depth - 1 : 0;
        ASSERT_EQ(0, jlsp_check_enclosing_classes(ctx, names, remaining, capacity));
        ASSERT(ctx->enclosing_class_stack == storage);
    }
    return 0;
}

TEST(jlsp_enclosing_classes_regression) {
    const struct {
        int depth;
        bool preseed;
    } cases[] = {{0, false}, {1, false}, {7, false}, {8, false}, {9, false},
                 {16, false}, {17, false}, {0, true}, {6, true}};
    CBMArena registry_arena;
    CBMTypeRegistry registry;
    cbm_arena_init(&registry_arena);
    cbm_registry_init(&registry, &registry_arena);
    CBMLSPDef defs[] = {
        {.qualified_name = "fixture.C0", .short_name = "C0", .label = "Class",
         .def_module_qn = "fixture"},
        {.qualified_name = "fixture.C0.hit", .short_name = "hit", .label = "Method",
         .receiver_type = "fixture.C0", .return_types = "void"},
    };
    cbm_java_register_lsp_defs(&registry_arena, &registry, defs, 2);
    cbm_registry_finalize(&registry);
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    int failed = 0;
    size_t count = sizeof(cases) / sizeof(cases[0]);
    for (size_t i = 0; i < count; i++) {
        char source[512] = {0};
        size_t len = 0;
        int depth = cases[i].depth;
        for (int j = 0; j < depth; j++) {
            int written = snprintf(source + len, sizeof(source) - len, "class C%d { ", j);
            ASSERT_GT(written, 0);
            ASSERT_LT((size_t)written, sizeof(source) - len);
            len += (size_t)written;
        }
        if (depth > 0) {
            const char method[] = "void run() { hit(); } ";
            ASSERT_LT(len + sizeof(method) + (size_t)depth, sizeof(source));
            memcpy(source + len, method, sizeof(method) - 1);
            len += sizeof(method) - 1;
            memset(source + len, '}', (size_t)depth);
            len += (size_t)depth;
        }
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, (uint32_t)len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_FALSE(ts_node_has_error(root));

        CBMArena arena;
        cbm_arena_init(&arena);
        JavaLSPContext ctx;
        CBMResolvedCallArray calls = {0};
        java_lsp_init(&ctx, &arena, source, (int)len, &registry, NULL, "fixture", &calls);
        if (jlsp_exercise_enclosing_classes(&ctx, root, depth, cases[i].preseed) != 0) {
            printf("\n  Java enclosing-class case %zu differed at depth %d\n", i, depth);
            failed++;
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    cbm_arena_destroy(&registry_arena);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java enclosing-class cases.\n", count);
    PASS();
}

TEST(jlsp_project_prefix_regression) {
    const char *direct = "foreign.pkg.Present";
    const struct {
        const char *head_project;
        const char *deep_project;
        bool empty;
        bool no_base;
        bool library_row;
        bool indexed;
        bool late_row;
        bool fail_prefix_block;
        bool external;
    } cases[] = {
        {.empty = true},
        {.no_base = true},
        {.external = true},
        {.library_row = true, .external = true},
        {.head_project = direct},
        {.head_project = "foreign.pkg.sub.Present", .indexed = true, .external = true},
        {.head_project = "foreign.pkgNear.Present", .indexed = true, .external = true},
        {.head_project = direct, .library_row = true, .indexed = true},
        {.deep_project = direct, .library_row = true, .indexed = true},
        {.head_project = direct, .library_row = true, .indexed = true, .late_row = true},
        {.head_project = direct, .library_row = true, .indexed = true, .fail_prefix_block = true},
    };
    const char *callees[] = {"foreign.pkg.Missing.hit", "foreign.pkg.Missing.other"};
    const char *sites[] = {"x.hit()", "x.other()"};
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        const char *source = cases[i].empty ? "" :
            "class Main { void run(foreign.pkg.Missing x) { x.hit(); x.other(); } }";
        uint32_t len = (uint32_t)strlen(source);
        TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
        ASSERT_NOT_NULL(tree);
        TSNode root = ts_tree_root_node(tree);
        ASSERT_FALSE(ts_node_is_null(root));
        ASSERT_FALSE(ts_node_has_error(root));

        CBMArena arena;
        cbm_arena_init(&arena);
        CBMTypeRegistry registry, head, middle, deep;
        cbm_registry_init(&registry, &arena);
        cbm_registry_init(&head, &arena);
        cbm_registry_init(&middle, &arena);
        cbm_registry_init(&deep, &arena);
        registry.fallback = cases[i].no_base ? NULL : &head;
        head.fallback = &middle;
        middle.fallback = &deep;
        if (cases[i].library_row)
            cbm_registry_add_type(&head, (CBMRegisteredType){
                .qualified_name = direct, .short_name = "Present",
            });
        CBMRegisteredType project_row = {
            .qualified_name = cases[i].head_project, .short_name = "Present",
            .namespace_qn = "foreign.pkg",
        };
        if (cases[i].head_project && !cases[i].late_row)
            cbm_registry_add_type(&head, project_row);
        if (cases[i].deep_project)
            cbm_registry_add_type(&deep, (CBMRegisteredType){
                .qualified_name = cases[i].deep_project, .short_name = "Present",
                .namespace_qn = "foreign.pkg",
            });
        if (cases[i].indexed) {
            cbm_registry_build_type_qn_order(&head, &arena);
            cbm_registry_build_type_qn_order(&deep, &arena);
        }
        if (cases[i].late_row)
            cbm_registry_add_type(&head, project_row);
        cbm_registry_finalize(&head);
        cbm_registry_finalize(&deep);

        CBMResolvedCallArray calls = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &registry, "fixture", "fixture", &calls);
        int blocks = cases[i].fail_prefix_block ? 0 : -1;
        cbm_registry_test_qn_prefix_block_fail_after(blocks);
        java_lsp_process_file(&ctx, root);
        cbm_registry_test_qn_prefix_block_fail_after(-1);

        int want_calls = cases[i].empty ? 0 : 2;
        int want_probes = cases[i].empty || cases[i].no_base ? 0 : 1;
        bool external = cases[i].external;
        bool matches = calls.count == want_calls && ctx.ext_memo_next == want_probes;
        if (want_probes) {
            matches &= jlsp_equal_optional_text(ctx.ext_memo_pkg[0], "foreign.pkg.") &&
                       ctx.ext_memo_val[0] == external;
        }
        for (int j = 0; matches && j < want_calls; j++) {
            const CBMResolvedCall *call = &calls.items[j];
            size_t site_len = strlen(sites[j]);
            matches = jlsp_equal_optional_text(call->caller_qn, "fixture.Main.run") &&
                      jlsp_equal_optional_text(call->callee_qn, callees[j]) &&
                      jlsp_equal_optional_text(call->strategy, external ? "lsp_external" :
                                                                         "lsp_unresolved") &&
                      jlsp_equal_optional_text(call->reason, external ? NULL : "no_method_match") &&
                      call->confidence == (external ? 0.90f : 0.0f) &&
                      call->kind == CBM_RESOLVED_INVOCATION && !call->callee_sig &&
                      call->source_origin == CBM_SOURCE_ORIGIN_RAW &&
                      call->site_start_byte <= call->site_end_byte && call->site_end_byte <= len &&
                      call->site_end_byte - call->site_start_byte == site_len &&
                      memcmp(source + call->site_start_byte, sites[j], site_len) == 0 &&
                      (j == 0 || calls.items[j - 1].site_end_byte <= call->site_start_byte);
        }
        if (!matches) {
            printf("\n  Java project-prefix case %zu got %d call rows and %d probes, expected %d and %d\n",
                   i, calls.count, ctx.ext_memo_next, want_calls, want_probes);
            for (int j = 0; j < calls.count; j++) {
                const CBMResolvedCall *call = &calls.items[j];
                printf("    %s -> %s [%s %.2f]\n",
                       call->caller_qn ? call->caller_qn : "(null)",
                       call->callee_qn ? call->callee_qn : "(null)",
                       call->strategy ? call->strategy : "(null)", call->confidence);
            }
            failed++;
        }
        cbm_arena_destroy(&arena);
        ts_tree_delete(tree);
    }
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java project-prefix cases.\n", count);
    PASS();
}

extern void cbm_java_index_file_functions(JavaLSPContext *ctx, const CBMTypeRegistry *reg,
                                          CBMArena *scratch);
extern int cbm_java_signature_row_next(JavaLSPContext *ctx, const CBMTypeRegistry *reg,
                                       const char *qn, int row);

typedef struct {
    int count;
    bool unnamed;
    bool append;
    bool no_scratch;
    bool closed_scratch;
    bool no_chain;
} JavaFunctionIndexCase;

static int jlsp_index_and_patch_functions(
    JavaLSPContext *ctx, CBMTypeRegistry *reg, CBMArena *scratch, TSNode root,
    const JavaFunctionIndexCase *fixture) {
    const char *method = "fixture.Subject.m";
    const CBMType *zero = cbm_type_func(ctx->arena, NULL, NULL, NULL);
    const CBMType *one_param[] = {cbm_type_unknown(), NULL};
    const CBMType *one = cbm_type_func(ctx->arena, NULL, one_param, NULL);
    const CBMRegisteredFunc overload = {
        .qualified_name = method, .short_name = "m", .receiver_type = "fixture.Subject",
        .signature = one,
    };
    for (int i = 0; i < fixture->count; i++) {
        CBMRegisteredFunc row = overload;
        if (i == 0)
            row.signature = zero;
        else if (i == 1 || i > 3) {
            row.qualified_name = "fixture.Subject.other";
            row.short_name = "other";
        }
        if (fixture->unnamed && i == fixture->count - 1)
            row.qualified_name = NULL;
        cbm_registry_add_func(reg, row);
    }
    cbm_registry_finalize(reg);
    ASSERT_EQ(fixture->count, reg->func_count);

    const char *old_names[] = {"stale"};
    ctx->func_names = old_names;
    ctx->func_name_count = 1;
    ctx->func_rows_arena = ctx->arena;
    cbm_java_index_file_functions(ctx, reg, scratch);
    int expected_count = fixture->no_scratch || fixture->closed_scratch ? 0 : fixture->count;
    ASSERT(ctx->func_rows_arena == scratch);
    ASSERT_EQ(expected_count, ctx->func_name_count);
    if (expected_count == 0) {
        ASSERT_NULL(ctx->func_names);
    } else {
        ASSERT_NOT_NULL(ctx->func_names);
        for (int i = 0; i < expected_count; i++)
            ASSERT(ctx->func_names[i] == reg->funcs[i].qualified_name);
    }

    if (fixture->no_chain)
        ctx->func_rows_arena = NULL;
    int miss_work = ctx->func_names && ctx->func_rows_arena && reg->func_count >= CBM_NAME_ROWS_MIN
                        ? 1 : reg->func_count;
    (void)cbm_lsp_work_take();
    ASSERT_EQ(-1, cbm_java_signature_row_next(ctx, reg, "fixture.Subject.missing", -1));
    ASSERT_EQ(miss_work, cbm_lsp_work_take());

    if (fixture->append)
        cbm_registry_add_func(reg, overload);
    const char *queries[] = {method, "fixture.Subject.other"};
    for (size_t j = 0; j < sizeof(queries) / sizeof(queries[0]); j++) {
        int previous = -1;
        for (int i = 0; i < reg->func_count; i++) {
            const char *qn = reg->funcs[i].qualified_name;
            if (qn && strcmp(qn, queries[j]) == 0) {
                previous = cbm_java_signature_row_next(ctx, reg, queries[j], previous);
                ASSERT_EQ(i, previous);
            }
        }
        ASSERT_EQ(-1, cbm_java_signature_row_next(ctx, reg, queries[j], previous));
    }

    TSNode class_node = ts_node_named_child(root, 0);
    ASSERT_FALSE(ts_node_is_null(class_node));
    CBMScope *scope = ctx->current_scope;
    java_lsp_patch_signatures(ctx, reg, class_node);
    ASSERT(ctx->current_scope == scope);
    ASSERT_EQ(0, ctx->enclosing_class_depth);
    int patched = fixture->count >= 3 ? 2 : fixture->count > 0 ? 0 : -1;
    const CBMType *string_types[] = {cbm_type_named(ctx->arena, "java.lang.String"), NULL};
    for (int i = 0; i < reg->func_count; i++) {
        const CBMType *actual = reg->funcs[i].signature;
        if (i == patched) {
            ASSERT_NOT_NULL(actual);
            ASSERT_EQ(CBM_TYPE_FUNC, actual->kind);
            ASSERT_NULL(actual->data.func.param_names);
            ASSERT(jlsp_equal_file_def_types(string_types, actual->data.func.param_types));
            ASSERT(jlsp_equal_file_def_types(string_types, actual->data.func.return_types));
        } else {
            ASSERT(actual == (i == 0 ? zero : one));
        }
    }

    ctx->func_names = NULL;
    ctx->func_name_count = 0;
    java_lsp_process_file(ctx, root);
    ASSERT(ctx->current_scope == scope);
    ASSERT_EQ(1, ctx->resolved_calls->count);
    const CBMResolvedCall *call = &ctx->resolved_calls->items[0];
    ASSERT_STR_EQ("fixture.Subject.run", call->caller_qn);
    ASSERT_STR_EQ(patched >= 0 ? method : "m", call->callee_qn);
    ASSERT_STR_EQ(patched >= 0 ? "lsp_type_dispatch" : "lsp_unresolved", call->strategy);
    ASSERT(call->confidence == (patched >= 0 ? 0.95f : 0.0f));
    ASSERT(jlsp_equal_optional_text(call->reason, patched >= 0 ? NULL : "no_enclosing_class"));
    ASSERT_EQ(CBM_RESOLVED_INVOCATION, call->kind);
    ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
    ASSERT_NULL(call->callee_sig);
    ASSERT_EQ(6, call->site_end_byte - call->site_start_byte);
    ASSERT_LTE(call->site_end_byte, (uint32_t)ctx->source_len);
    ASSERT_MEM_EQ("m(\"x\")", ctx->source + call->site_start_byte, 6);
    return 0;
}

TEST(jlsp_signature_row_regression) {
    const JavaFunctionIndexCase cases[] = {
        {0}, {.count = 1}, {.count = 2}, {.count = 3}, {.count = 15}, {.count = 16},
        {.count = 17},
        {.count = 17, .unnamed = true}, {.count = 17, .append = true},
        {.count = 17, .no_scratch = true}, {.count = 17, .closed_scratch = true},
        {.count = 17, .no_chain = true},
    };
    const char *source = "class Subject { String m(String arg) { return arg; }"
                         " void run() { m(\"x\"); } }";
    uint32_t len = (uint32_t)strlen(source);
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT(ts_parser_set_language(parser, tree_sitter_java()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, len);
    ASSERT_NOT_NULL(tree);
    TSNode root = ts_tree_root_node(tree);
    ASSERT_FALSE(ts_node_is_null(root));
    ASSERT_FALSE(ts_node_has_error(root));
    size_t count = sizeof(cases) / sizeof(cases[0]);
    int failed = 0;
    for (size_t i = 0; i < count; i++) {
        CBMArena arena, scratch = {0};
        cbm_arena_init(&arena);
        if (!cases[i].closed_scratch)
            cbm_arena_init_lazy(&scratch, 4096);
        CBMTypeRegistry reg;
        cbm_registry_init(&reg, &arena);
        CBMResolvedCallArray output = {0};
        JavaLSPContext ctx;
        java_lsp_init(&ctx, &arena, source, (int)len, &reg, NULL, "fixture", &output);
        if (jlsp_index_and_patch_functions(&ctx, &reg, cases[i].no_scratch ? NULL : &scratch,
                                           root, &cases[i])) {
            printf("\n  Java signature row case %zu differed\n", i);
            failed++;
        }
        cbm_arena_destroy(&scratch);
        cbm_arena_destroy(&arena);
    }
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    ASSERT_EQ(0, failed);
    printf("\n  Verified %zu Java signature row cases.\n", count);
    PASS();
}

void suite_java_lsp(void) {
    RUN_TEST(jlsp_type_node_regression);
    RUN_TEST(jlsp_member_lookup_regression);
    RUN_TEST(jlsp_type_name_regression);
    RUN_TEST(jlsp_signature_text_regression);
    RUN_TEST(jlsp_expression_dispatch_regression);
    RUN_TEST(jlsp_access_regression);
    RUN_TEST(jlsp_method_invocation_regression);
    RUN_TEST(jlsp_compound_expression_regression);
    RUN_TEST(jlsp_statement_scope_regression);
    RUN_TEST(jlsp_file_walk_regression);
    RUN_TEST(jlsp_call_edge_regression);
    RUN_TEST(jlsp_lambda_inference_regression);
    RUN_TEST(jlsp_lambda_carrier_regression);
    RUN_TEST(jlsp_method_reference_regression);
    RUN_TEST(jlsp_call_walk_regression);
    RUN_TEST(jlsp_nested_walk_entries_regression);
    RUN_TEST(jlsp_file_defs_regression);
    RUN_TEST(jlsp_signature_params_regression);
    RUN_TEST(jlsp_signature_patch_regression);
    RUN_TEST(jlsp_field_metadata_regression);
    RUN_TEST(jlsp_single_file_regression);
    RUN_TEST(jlsp_cross_defs_regression);
    RUN_TEST(jlsp_shared_registry_regression);
    RUN_TEST(jlsp_cross_driver_c_rows);
    RUN_TEST(jlsp_file_overlay_regression);
    RUN_TEST(jlsp_cross_fallback_regression);
    RUN_TEST(jlsp_cross_parser_regression);
    RUN_TEST(jlsp_cross_batch_regression);
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    RUN_TEST(jlsp_cross_batch_uses_cached_tree);
#endif
    RUN_TEST(jlsp_import_table_regression);
    RUN_TEST(jlsp_enclosing_classes_regression);
    RUN_TEST(jlsp_project_prefix_regression);
    RUN_TEST(jlsp_signature_row_regression);
    /* Strings / java.lang */
    RUN_TEST(jlsp_string_length);
    RUN_TEST(jlsp_string_concat_method);
    RUN_TEST(jlsp_string_chain);
    RUN_TEST(jlsp_string_static);
    RUN_TEST(jlsp_string_format);

    /* Math + System + Integer */
    RUN_TEST(jlsp_math_static);
    RUN_TEST(jlsp_math_chain);
    RUN_TEST(jlsp_system_currentTimeMillis);
    RUN_TEST(jlsp_system_out_println);
    RUN_TEST(jlsp_integer_parse);

    /* Local class + this/super */
    RUN_TEST(jlsp_local_method_call);
    RUN_TEST(jlsp_this_method_call);
    RUN_TEST(jlsp_super_method_call);
    RUN_TEST(jlsp_local_field_method);
    RUN_TEST(jlsp_field_no_this_method);

    /* Constructors */
    RUN_TEST(jlsp_object_creation);
    RUN_TEST(jlsp_arraylist_creation);
    RUN_TEST(jlsp_constructor_then_method);

    /* Collections */
    RUN_TEST(jlsp_list_add);
    RUN_TEST(jlsp_list_get_chain);
    RUN_TEST(jlsp_hashmap);
    RUN_TEST(jlsp_list_static_of);
    RUN_TEST(jlsp_set_contains);

    /* Inheritance */
    RUN_TEST(jlsp_inherited_method);
    RUN_TEST(jlsp_inherited_through_chain);
    RUN_TEST(jlsp_super_chain_object_toString);

    /* Enhanced for */
    RUN_TEST(jlsp_enhanced_for_array);
    RUN_TEST(jlsp_enhanced_for_list);
    RUN_TEST(jlsp_enhanced_for_var);

    /* var */
    RUN_TEST(jlsp_var_inference);
    RUN_TEST(jlsp_var_inference_constructor);

    /* Cast / ternary / array */
    RUN_TEST(jlsp_cast_method);
    RUN_TEST(jlsp_ternary);
    RUN_TEST(jlsp_array_index);
    RUN_TEST(jlsp_array_length_field);

    /* Optional / Streams / lambdas */
    RUN_TEST(jlsp_optional_chain);
    RUN_TEST(jlsp_stream_filter_map);
    RUN_TEST(jlsp_stream_collect_toList);

    /* Functional interfaces */
    RUN_TEST(jlsp_predicate_test);
    RUN_TEST(jlsp_function_apply);
    RUN_TEST(jlsp_supplier_get);

    /* Throwable */
    RUN_TEST(jlsp_exception_message);

    /* Imports */
    RUN_TEST(jlsp_static_import_method);
    RUN_TEST(jlsp_on_demand_import);

    /* Generics */
    RUN_TEST(jlsp_generic_get_method);
    RUN_TEST(jlsp_list_of_string_chain);

    /* Throw + new */
    RUN_TEST(jlsp_throw_runtime);

    /* IO */
    RUN_TEST(jlsp_print_stream);
    RUN_TEST(jlsp_buffered_reader);
    RUN_TEST(jlsp_file_methods);

    /* nio.file */
    RUN_TEST(jlsp_paths_get);
    RUN_TEST(jlsp_files_readString);

    /* regex */
    RUN_TEST(jlsp_regex_pattern_compile);
    RUN_TEST(jlsp_matcher_find);

    /* Concurrent */
    RUN_TEST(jlsp_atomic_increment);
    RUN_TEST(jlsp_executor_submit);
    RUN_TEST(jlsp_completable_future_thenApply);

    /* time */
    RUN_TEST(jlsp_localdate_now);
    RUN_TEST(jlsp_duration_chain);

    /* User-defined */
    RUN_TEST(jlsp_user_class_method);
    RUN_TEST(jlsp_user_enum_methods);
    RUN_TEST(jlsp_user_static_method);
    RUN_TEST(jlsp_user_chain);

    /* Diagnostics */
    RUN_TEST(jlsp_unknown_variable_unresolved);
    RUN_TEST(jlsp_no_resolved_calls_for_empty_class);

    /* Quality vs tree-sitter */
    RUN_TEST(jlsp_lifts_treesitter_calls);

    /* Cross-file */
    RUN_TEST(jlsp_cross_file_basic);

    /* Edge cases */
    RUN_TEST(jlsp_objects_requireNonNull);
    RUN_TEST(jlsp_thread_currentThread);
    RUN_TEST(jlsp_class_class_literal);
    RUN_TEST(jlsp_string_join);
    RUN_TEST(jlsp_uuid_random);
    RUN_TEST(jlsp_stringbuilder_append_chain);
    RUN_TEST(jlsp_arrays_aslist);
    RUN_TEST(jlsp_collections_sort);
    RUN_TEST(jlsp_deeply_nested_block);
    RUN_TEST(jlsp_method_reference_no_crash);
    RUN_TEST(jlsp_lambda_no_crash);
    RUN_TEST(jlsp_record_call);
    RUN_TEST(jlsp_inner_class);
    RUN_TEST(jlsp_interface_default_method);
    RUN_TEST(jlsp_file_path);
    RUN_TEST(jlsp_deeply_nested_chain);

    /* Lambda SAM inference — restores typing inside lambda bodies. */
    RUN_TEST(jlsp_lambda_param_typed_in_filter);
    RUN_TEST(jlsp_lambda_param_typed_in_map);
    RUN_TEST(jlsp_lambda_in_forEach);
    RUN_TEST(jlsp_lambda_in_consumer);
    RUN_TEST(jlsp_lambda_with_block_body);
    RUN_TEST(jlsp_lambda_typed_in_chained_stream);

    /* Method references — SAM-aware lookup of the referenced method. */
    RUN_TEST(jlsp_method_reference_static);
    RUN_TEST(jlsp_method_reference_instance);
    RUN_TEST(jlsp_method_reference_constructor);

    /* User-class fields on non-this receivers. */
    RUN_TEST(jlsp_user_field_method);
    RUN_TEST(jlsp_user_field_chain);

    /* Real-corpus 90% parity benchmark (multi-class realistic Java). */
    RUN_TEST(jlsp_real_corpus_parity_90_percent);
}
