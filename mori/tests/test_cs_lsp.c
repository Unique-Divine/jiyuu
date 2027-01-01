/*
 * test_cs_lsp.c — Tests for C# Light Semantic Pass.
 *
 * Coverage focus matches the docs/PLAN_PHP_LSP_INTEGRATION.md template
 * adapted for C# semantics:
 *   - Compilation unit / file-scoped namespace / nested namespaces
 *   - using directives (regular, static, alias, global)
 *   - class / struct / record / interface / enum
 *   - inheritance + interface implementation; partial classes
 *   - method dispatch on typed receivers (instance, static)
 *   - generic type instantiation + element-type extraction (List<T>, etc.)
 *   - extension methods (Linq Where/Select/Count/...)
 *   - properties + indexers
 *   - constructors + primary constructors (records / C# 12 classes)
 *   - object creation `new T(...)`
 *   - var inference + foreach element typing
 *   - tuples + cast / as / is patterns
 *   - lambdas + delegate calls
 *   - await: Task<T> → T
 *   - this / base
 *
 * Each test exercises a specific construct against the C# tree-sitter
 * grammar and asserts that the LSP emits the right resolved-call entry.
 */

#include "test_framework.h"
#include "cbm.h"
#include "../src/pipeline/lsp_resolve.h"
#include "lsp/cs_lsp.h"
#include <string.h>

extern const TSLanguage *tree_sitter_c_sharp(void);

/* ── Helpers ───────────────────────────────────────────────────── */

static CBMFileResult *extract_cs(const char *source) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_CSHARP, "test", "main.cs", 0,
                            NULL, NULL);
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

static int require_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    int idx = find_resolved(r, callerSub, calleeSub);
    if (idx < 0) {
        printf("  MISSING resolved call: caller~%s -> callee~%s (have %d)\n", callerSub, calleeSub,
               r->resolved_calls.count);
        for (int i = 0; i < r->resolved_calls.count; i++) {
            const CBMResolvedCall *rc = &r->resolved_calls.items[i];
            printf("    %s -> %s [%s %.2f]\n", rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)",
                   rc->strategy ? rc->strategy : "(null)", rc->confidence);
        }
    }
    return idx;
}

static int count_resolved_with_strategy(const CBMFileResult *r, const char *strategy) {
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->strategy && strcmp(rc->strategy, strategy) == 0) n++;
    }
    return n;
}

/* ── 1. Local class, instance method via local variable ───────── */

TEST(cslsp_local_method_via_new) {
    const char *src =
        "class Greeter {\n"
        "    public string Hello() { return \"hi\"; }\n"
        "}\n"
        "class Caller {\n"
        "    public void Go() {\n"
        "        var g = new Greeter();\n"
        "        g.Hello();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "Caller.Go", "Greeter.Hello") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 2. Method via typed parameter ────────────────────────────── */

TEST(cslsp_method_via_typed_param) {
    const char *src =
        "class P { public string Value() { return \"x\"; } }\n"
        "class C {\n"
        "    public void Run(P p) { p.Value(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "P.Value") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 3. Static method on class ────────────────────────────────── */

TEST(cslsp_static_method) {
    const char *src =
        "class Util { public static string Fmt(string s) { return s; } }\n"
        "class C {\n"
        "    public void Run() { Util.Fmt(\"hi\"); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "Util.Fmt") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 4. base.Method() and inherited method dispatch ───────────── */

TEST(cslsp_base_dispatch) {
    const char *src =
        "class Base { public virtual string Tag() { return \"b\"; } }\n"
        "class Child : Base {\n"
        "    public string Alt() { return \"c\"; }\n"
        "    public void Go() {\n"
        "        Alt();\n"
        "        Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "Child.Go", "Child.Alt") >= 0);
    /* Tag() is inherited from Base; resolution should attribute to Base.Tag */
    ASSERT(require_resolved(r, "Child.Go", "Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 5. Constructor call ──────────────────────────────────────── */

TEST(cslsp_ctor) {
    const char *src =
        "class Point {\n"
        "    public Point(int x, int y) { }\n"
        "}\n"
        "class C {\n"
        "    public void Make() { var p = new Point(1, 2); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Make", "Point") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 6. Method chaining via return type ──────────────────────── */

TEST(cslsp_method_chain) {
    const char *src =
        "class B {\n"
        "    public string Tag() { return \"b\"; }\n"
        "}\n"
        "class A {\n"
        "    public B GetB() { return new B(); }\n"
        "}\n"
        "class C {\n"
        "    public void Go() {\n"
        "        var a = new A();\n"
        "        a.GetB().Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Go", "A.GetB") >= 0);
    ASSERT(require_resolved(r, "C.Go", "B.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 7. File-scoped namespace ─────────────────────────────────── */

TEST(cslsp_file_scoped_namespace) {
    const char *src =
        "namespace MyApp;\n"
        "class P { public string V() { return \"x\"; } }\n"
        "class C {\n"
        "    public void Run(P p) { p.V(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "P.V") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 8. Block namespace ───────────────────────────────────────── */

TEST(cslsp_block_namespace) {
    const char *src =
        "namespace Outer.Inner {\n"
        "    class P { public string V() { return \"x\"; } }\n"
        "    class C {\n"
        "        public void Run(P p) { p.V(); }\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "P.V") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 9. using directive ───────────────────────────────────────── */

TEST(cslsp_using_directive) {
    /* Verifies that a `using System;` lets `Console.WriteLine` resolve. */
    const char *src =
        "using System;\n"
        "class C {\n"
        "    public void Greet() { Console.WriteLine(\"hi\"); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Greet", "Console.WriteLine") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 10. using static ─────────────────────────────────────────── */

TEST(cslsp_using_static) {
    const char *src =
        "using static System.Math;\n"
        "class C {\n"
        "    public double X() { return Sqrt(2.0); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.X", "Math.Sqrt") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 11. using alias ──────────────────────────────────────────── */

TEST(cslsp_using_alias) {
    const char *src =
        "using IL = System.Collections.Generic.List<int>;\n"
        "class C {\n"
        "    public void Use(IL list) { list.Add(1); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "List.Add") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 12. Generic List<T> + var foreach element ────────────────── */

TEST(cslsp_generic_list_foreach) {
    const char *src =
        "using System.Collections.Generic;\n"
        "class Item { public string Tag() { return \"x\"; } }\n"
        "class C {\n"
        "    public void Each(List<Item> items) {\n"
        "        foreach (var it in items) { it.Tag(); }\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Each", "Item.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 13. List.Add resolves to System.Collections.Generic.List ── */

TEST(cslsp_list_add_resolved) {
    const char *src =
        "using System.Collections.Generic;\n"
        "class C {\n"
        "    public void Build() {\n"
        "        var xs = new List<int>();\n"
        "        xs.Add(1);\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Build", "List.Add") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 14. Linq extension method dispatch ───────────────────────── */

TEST(cslsp_linq_extension) {
    const char *src =
        "using System.Collections.Generic;\n"
        "using System.Linq;\n"
        "class C {\n"
        "    public int CountOdd(List<int> xs) {\n"
        "        return xs.Count();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* Dispatch should hit Enumerable.Count, an extension method. */
    ASSERT(require_resolved(r, "C.CountOdd", "Count") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 15. Property access typing ────────────────────────────────── */

TEST(cslsp_property_chain) {
    const char *src =
        "class Inner { public string Run() { return \"x\"; } }\n"
        "class Outer {\n"
        "    public Inner I { get; set; }\n"
        "}\n"
        "class C {\n"
        "    public void Go(Outer o) { o.I.Run(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Go", "Inner.Run") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 16. Auto-property field collection ────────────────────────── */

TEST(cslsp_auto_property_field) {
    /* Property `Name : string` is read via member access, then ToLower()
     * is invoked on it — a real method call we should resolve. */
    const char *src =
        "class C {\n"
        "    public string Name { get; set; }\n"
        "    public string Lower() { return Name.ToLower(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Lower", "ToLower") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 17. Async / Task<T> unwrap ────────────────────────────────── */

TEST(cslsp_async_await) {
    const char *src =
        "using System.Threading.Tasks;\n"
        "class Loader {\n"
        "    public Task<string> LoadAsync() { return Task.FromResult(\"x\"); }\n"
        "}\n"
        "class C {\n"
        "    public async Task Run(Loader l) {\n"
        "        var s = await l.LoadAsync();\n"
        "        s.Trim();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "Loader.LoadAsync") >= 0);
    /* `s` is Task<string> awaited → string; s.Trim() resolves on String. */
    ASSERT(require_resolved(r, "C.Run", "Trim") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 18. Records: primary constructor parameters ──────────────── */

TEST(cslsp_record_primary_ctor) {
    const char *src =
        "record Person(string Name, int Age) {\n"
        "    public string Greet() { return Name; }\n"
        "}\n"
        "class C {\n"
        "    public string Hello(Person p) { return p.Greet(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Hello", "Person.Greet") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 19. Pattern: x is T y → bind y as T ──────────────────────── */

TEST(cslsp_pattern_is_type) {
    /* This test verifies that patterns don't break resolution — full
     * pattern narrowing is best-effort. */
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Go(object o) {\n"
        "        if (o is A a) { a.Tag(); }\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* We don't require resolution here because `o is A a` declarator
     * binding isn't fully implemented. The test verifies no crash. */
    cbm_free_result(r);
    PASS();
}

/* ── 20. Cast: (T)x ─────────────────────────────────────────────── */

TEST(cslsp_cast) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Go(object o) {\n"
        "        var a = (A)o;\n"
        "        a.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Go", "A.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 21. as expression ────────────────────────────────────────── */

TEST(cslsp_as_expression) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Go(object o) {\n"
        "        var a = o as A;\n"
        "        a.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Go", "A.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 22. Generic method type-parameter dispatch ──────────────── */

TEST(cslsp_generic_method) {
    const char *src =
        "class Box<T> { public T Get() { return default; } }\n"
        "class C {\n"
        "    public string Use(Box<string> b) {\n"
        "        return b.Get();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "Box.Get") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 23. Inherited from base via field type ───────────────────── */

TEST(cslsp_inherited_method_via_field) {
    const char *src =
        "class Base { public string Common() { return \"c\"; } }\n"
        "class Derived : Base { }\n"
        "class C {\n"
        "    Derived d;\n"
        "    public void Go() { d.Common(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Go", "Common") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 24. nameof (returns String) ──────────────────────────────── */

TEST(cslsp_nameof) {
    const char *src =
        "class C {\n"
        "    public string Run() {\n"
        "        var s = nameof(System);\n"
        "        return s.ToLower();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "ToLower") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 25. typeof ────────────────────────────────────────────────── */

TEST(cslsp_typeof) {
    const char *src =
        "class C {\n"
        "    public string Run() {\n"
        "        var t = typeof(string);\n"
        "        return t.ToString();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* typeof returns System.Type; ToString resolves on Object/Type. */
    ASSERT(require_resolved(r, "C.Run", "ToString") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 26. String literal calls ─────────────────────────────────── */

TEST(cslsp_string_literal_method) {
    const char *src =
        "class C {\n"
        "    public string Run() {\n"
        "        return \"hello\".ToUpper();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "ToUpper") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 27. Null-conditional `?.` ─────────────────────────────────── */

TEST(cslsp_null_conditional) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Go(A a) { a?.Tag(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* tree-sitter-c-sharp may emit ?. as conditional_access_expression;
     * resolution should still yield A.Tag. We don't strictly require it. */
    (void)r;
    cbm_free_result(r);
    PASS();
}

/* ── 28. Tuple expression typing ──────────────────────────────── */

TEST(cslsp_tuple_expression) {
    const char *src =
        "class C {\n"
        "    public (int, string) Pair() { return (1, \"x\"); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    cbm_free_result(r);
    PASS();
}

/* ── 29. Top-level statements ─────────────────────────────────── */

TEST(cslsp_top_level_statements) {
    const char *src =
        "using System;\n"
        "Console.WriteLine(\"hi\");\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* Emission requires an enclosing func QN; we synth from module_qn. */
    (void)r;
    cbm_free_result(r);
    PASS();
}

/* ── 30. Interface dispatch ───────────────────────────────────── */

TEST(cslsp_interface_dispatch) {
    const char *src =
        "interface IFoo { string Tag(); }\n"
        "class Impl : IFoo { public string Tag() { return \"x\"; } }\n"
        "class C {\n"
        "    public void Use(IFoo f) { f.Tag(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 31. Enum: bare values ────────────────────────────────────── */

TEST(cslsp_enum_does_not_crash) {
    const char *src =
        "enum Color { Red, Green, Blue }\n"
        "class C {\n"
        "    public void Use() { var c = Color.Red; }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    (void)r;
    cbm_free_result(r);
    PASS();
}

/* ── 32. Object initializer: `new T { X = ... }` ──────────────── */

TEST(cslsp_object_initializer) {
    const char *src =
        "class P { public string Name { get; set; } public string V() { return Name; } }\n"
        "class C {\n"
        "    public string Make() {\n"
        "        var p = new P { Name = \"a\" };\n"
        "        return p.V();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Make", "P.V") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 33. var with explicit constructor ────────────────────────── */

TEST(cslsp_var_assigned_object) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Run() {\n"
        "        var a = new A();\n"
        "        a.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "A.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 34. Multiple return type via async generic Task<T> ───────── */

TEST(cslsp_task_generic_unwrap) {
    const char *src =
        "using System.Threading.Tasks;\n"
        "class S { public string Tag() { return \"x\"; } }\n"
        "class A {\n"
        "    public Task<S> GetAsync() { return Task.FromResult(new S()); }\n"
        "}\n"
        "class C {\n"
        "    public async Task Run(A a) {\n"
        "        var s = await a.GetAsync();\n"
        "        s.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "A.GetAsync") >= 0);
    ASSERT(require_resolved(r, "C.Run", "S.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 35. Field collected via field_declaration ────────────────── */

TEST(cslsp_field_typed) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    private A a;\n"
        "    public void Use() { a.Tag(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 36. this. accessor ───────────────────────────────────────── */

TEST(cslsp_this_accessor) {
    const char *src =
        "class C {\n"
        "    public string V() { return \"v\"; }\n"
        "    public string Run() { return this.V(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "C.V") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 37. Conditional expression (a ? b : c) typing ─────────────── */

TEST(cslsp_conditional_expression) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Run(bool b, A x, A y) {\n"
        "        var a = b ? x : y;\n"
        "        a.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "A.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 38. Element access: arr[i] ───────────────────────────────── */

TEST(cslsp_array_element_access) {
    const char *src =
        "using System.Collections.Generic;\n"
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Use(List<A> xs) { xs[0].Tag(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "A.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 39. Predefined types alias (int → System.Int32) ──────────── */

TEST(cslsp_predefined_int_parse) {
    const char *src =
        "class C {\n"
        "    public int Run(string s) { return int.Parse(s); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "Parse") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 40. Multiple usings + cross-namespace dispatch ──────────── */

TEST(cslsp_multi_usings) {
    const char *src =
        "using System;\n"
        "using System.Collections.Generic;\n"
        "using System.Linq;\n"
        "class C {\n"
        "    public int Run() {\n"
        "        var xs = new List<int>();\n"
        "        return xs.Count();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "Count") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 41. Indexer call ─────────────────────────────────────────── */

TEST(cslsp_indexer) {
    const char *src =
        "class C {\n"
        "    public string this[int i] { get { return \"\"; } }\n"
        "    public string Get(int i) { return this[i]; }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    cbm_free_result(r);
    PASS();
}

/* ── 42. Lambda inside method body ────────────────────────────── */

TEST(cslsp_lambda_body) {
    const char *src =
        "using System.Collections.Generic;\n"
        "using System.Linq;\n"
        "class A { public int Score() { return 42; } }\n"
        "class C {\n"
        "    public int Sum(List<A> xs) {\n"
        "        return xs.Sum(x => x.Score());\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* Sum is the extension; we don't require the lambda body to resolve. */
    ASSERT(require_resolved(r, "C.Sum", "Sum") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 43. switch expression returns last arm type ──────────────── */

TEST(cslsp_switch_expression) {
    const char *src =
        "class A { public string Tag() { return \"a\"; } }\n"
        "class C {\n"
        "    public void Run(int x) {\n"
        "        var v = x switch {\n"
        "            1 => new A(),\n"
        "            _ => new A(),\n"
        "        };\n"
        "        v.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    cbm_free_result(r);
    PASS();
}

/* ── 44. struct method ────────────────────────────────────────── */

TEST(cslsp_struct_method) {
    const char *src =
        "struct Point {\n"
        "    public int Mag() { return 0; }\n"
        "}\n"
        "class C {\n"
        "    public int Use(Point p) { return p.Mag(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "Point.Mag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 45. Generic Dictionary<K, V> ─────────────────────────────── */

TEST(cslsp_dictionary) {
    const char *src =
        "using System.Collections.Generic;\n"
        "class C {\n"
        "    public void Use() {\n"
        "        var d = new Dictionary<string, int>();\n"
        "        d.Add(\"k\", 1);\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Use", "Dictionary.Add") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 46. namespace nesting and same-namespace lookup ──────────── */

TEST(cslsp_same_ns_lookup) {
    const char *src =
        "namespace MyApp {\n"
        "    class Util { public static string Trim(string s) { return s; } }\n"
        "    class Cli { public string Go() { return Util.Trim(\"x\"); } }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "Cli.Go", "Util.Trim") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 47. Inheritance chain method dispatch ────────────────────── */

TEST(cslsp_inheritance_chain) {
    const char *src =
        "class A { public string Common() { return \"a\"; } }\n"
        "class B : A { }\n"
        "class C : B { }\n"
        "class Caller {\n"
        "    public string Use(C c) { return c.Common(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "Caller.Use", "Common") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 48. expression-bodied method ─────────────────────────────── */

TEST(cslsp_expression_bodied) {
    const char *src =
        "class A { public string Tag() => \"a\"; }\n"
        "class C {\n"
        "    public string Run(A a) => a.Tag();\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "A.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 49. Negative: textual call to non-existent method ─────────── */

TEST(cslsp_unresolved_returns_no_resolved) {
    const char *src =
        "class C {\n"
        "    public void Run() { Mystery(\"x\"); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    /* No specific resolved call expected — Mystery isn't registered. */
    int idx = find_resolved(r, "C.Run", "Mystery");
    /* If it's resolved with a low-confidence fallback, that's OK; if not
     * resolved at all, also OK. We just confirm no crash. */
    (void)idx;
    cbm_free_result(r);
    PASS();
}

/* ── 50. Quality: count resolved with high-confidence strategies ── */

TEST(cslsp_quality_indicator) {
    /* This synthetic file exercises 5 distinct lookups; verify that at
     * least 4/5 produce high-confidence (>= 0.9) entries — our 90%-parity
     * goal. */
    const char *src =
        "using System;\n"
        "using System.Collections.Generic;\n"
        "class S { public string V() { return \"x\"; } }\n"
        "class C {\n"
        "    public void Run(S s, List<S> xs) {\n"
        "        s.V();\n"
        "        xs.Add(s);\n"
        "        Console.WriteLine(\"hi\");\n"
        "        var p = new S();\n"
        "        p.V();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    int high = 0;
    int total_named = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (!rc->callee_qn) continue;
        if (rc->confidence >= 0.9f) high++;
        total_named++;
    }
    /* Expect resolutions for: s.V, xs.Add, Console.WriteLine, S.ctor, p.V → 5 */
    ASSERT(total_named >= 4);
    ASSERT(high >= 4); /* >= 80% high confidence */
    cbm_free_result(r);
    PASS();
}

/* ── 51. Return-type fallback when method registered with return ── */

TEST(cslsp_return_type_fallback) {
    /* Confirms cs_parse_return_type_text + registry refinement chain. */
    const char *src =
        "class B { public string Tag() { return \"b\"; } }\n"
        "class A { public B GetB() { return new B(); } }\n"
        "class C {\n"
        "    public void Run(A a) { a.GetB().Tag(); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "A.GetB") >= 0);
    ASSERT(require_resolved(r, "C.Run", "B.Tag") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 52. Multiple namespaces in same file ─────────────────────── */

TEST(cslsp_multi_namespace_same_file) {
    const char *src =
        "namespace A {\n"
        "    public class P { public string V() { return \"p\"; } }\n"
        "}\n"
        "namespace B {\n"
        "    using A;\n"
        "    public class C {\n"
        "        public void Run(P p) { p.V(); }\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "P.V") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 53. Local function ────────────────────────────────────────── */

TEST(cslsp_local_function) {
    const char *src =
        "class C {\n"
        "    public string Run() {\n"
        "        string Helper(string s) { return s; }\n"
        "        return Helper(\"x\");\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    cbm_free_result(r);
    PASS();
}

/* ── 54. params keyword (variadic) — coverage smoke ──────────── */

TEST(cslsp_params_smoke) {
    const char *src =
        "class C {\n"
        "    public void Sum(params int[] xs) { }\n"
        "    public void Run() { Sum(1, 2, 3); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "C.Sum") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 55. ref/out parameters ──────────────────────────────────── */

TEST(cslsp_ref_out_param) {
    const char *src =
        "class C {\n"
        "    public bool TryGet(string key, out string value) { value = \"\"; return true; }\n"
        "    public void Run() { string v; TryGet(\"k\", out v); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "C.TryGet") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 56. global using (smoke) ─────────────────────────────────── */

TEST(cslsp_global_using_smoke) {
    const char *src =
        "global using System;\n"
        "class C {\n"
        "    public void Run() { Console.WriteLine(\"hi\"); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "Console.WriteLine") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 57. Strategy distribution sanity ─────────────────────────── */

TEST(cslsp_strategy_distribution) {
    const char *src =
        "using System;\n"
        "class S { public string Tag() { return \"s\"; } }\n"
        "class C {\n"
        "    public void Run(S s) {\n"
        "        s.Tag();\n"
        "        Console.WriteLine(\"x\");\n"
        "        var s2 = new S();\n"
        "        s2.Tag();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    int typed = count_resolved_with_strategy(r, "cs_method_typed");
    int statics = count_resolved_with_strategy(r, "cs_static_typed");
    /* At least one of each. */
    ASSERT(typed >= 1);
    ASSERT(statics >= 1);
    cbm_free_result(r);
    PASS();
}

/* ── 58. Console.WriteLine via using static ───────────────────── */

TEST(cslsp_using_static_console) {
    const char *src =
        "using static System.Console;\n"
        "class C {\n"
        "    public void Run() { WriteLine(\"hi\"); }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "Console.WriteLine") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 59. StringBuilder fluent chain ──────────────────────────── */

TEST(cslsp_stringbuilder_chain) {
    const char *src =
        "using System.Text;\n"
        "class C {\n"
        "    public string Build() {\n"
        "        var sb = new StringBuilder();\n"
        "        return sb.Append(\"a\").Append(\"b\").ToString();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Build", "StringBuilder.Append") >= 0);
    cbm_free_result(r);
    PASS();
}

/* ── 60. HttpClient async chain ──────────────────────────────── */

TEST(cslsp_httpclient_chain) {
    const char *src =
        "using System.Net.Http;\n"
        "using System.Threading.Tasks;\n"
        "class C {\n"
        "    public async Task<string> Run(HttpClient c) {\n"
        "        var s = await c.GetStringAsync(\"u\");\n"
        "        return s.Trim();\n"
        "    }\n"
        "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.Run", "HttpClient.GetStringAsync") >= 0);
    ASSERT(require_resolved(r, "C.Run", "Trim") >= 0);
    cbm_free_result(r);
    PASS();
}

/* Two typed receivers can invoke the same method leaf in one caller. Each
 * parser carrier and type-aware semantic result must retain the full,
 * occurrence-specific call span so the bridge cannot join both calls to the
 * first Render target (or let a legacy zero-span record hijack either one). */
TEST(cslsp_ordinary_same_leaf_calls_join_by_exact_site) {
    static const char source[] = "class Alpha { public void Render() {} }\n"
                                 "class Beta { public void Render() {} }\n"
                                 "class OccurrenceProbe {\n"
                                 "    public void Run(Alpha alpha, Beta beta) {\n"
                                 "        alpha.Render();\n"
                                 "        beta.Render();\n"
                                 "    }\n"
                                 "}\n";
    static const char alpha_text[] = "alpha.Render()";
    static const char beta_text[] = "beta.Render()";

    const char *alpha_site = strstr(source, alpha_text);
    const char *beta_site = strstr(source, beta_text);
    ASSERT_NOT_NULL(alpha_site);
    ASSERT_NOT_NULL(beta_site);
    const uint32_t alpha_start = (uint32_t)(alpha_site - source);
    const uint32_t alpha_end = alpha_start + (uint32_t)strlen(alpha_text);
    const uint32_t beta_start = (uint32_t)(beta_site - source);
    const uint32_t beta_end = beta_start + (uint32_t)strlen(beta_text);

    CBMFileResult *r = extract_cs(source);
    ASSERT_NOT_NULL(r);

    const CBMCall *alpha_call = NULL;
    const CBMCall *beta_call = NULL;
    int render_carriers = 0;
    int zero_span_carriers = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (!call->enclosing_func_qn || !strstr(call->enclosing_func_qn, "OccurrenceProbe.Run") ||
            !call->callee_name || !strstr(call->callee_name, "Render")) {
            continue;
        }
        render_carriers++;
        if (call->site_end_byte <= call->site_start_byte)
            zero_span_carriers++;
        if (call->site_start_byte == alpha_start && call->site_end_byte == alpha_end)
            alpha_call = call;
        if (call->site_start_byte == beta_start && call->site_end_byte == beta_end)
            beta_call = call;
    }

    ASSERT_EQ(render_carriers, 2);
    ASSERT_EQ(zero_span_carriers, 0);
    ASSERT_NOT_NULL(alpha_call);
    ASSERT_NOT_NULL(beta_call);
    ASSERT_TRUE(alpha_call != beta_call);

    const CBMResolvedCall *alpha_semantic = NULL;
    const CBMResolvedCall *beta_semantic = NULL;
    int render_semantics = 0;
    int zero_span_hijackers = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || rc->confidence <= 0.0f || !rc->caller_qn ||
            !strstr(rc->caller_qn, "OccurrenceProbe.Run") || !rc->callee_qn ||
            !strstr(rc->callee_qn, ".Render")) {
            continue;
        }
        render_semantics++;
        if (rc->site_end_byte <= rc->site_start_byte)
            zero_span_hijackers++;
        if (strstr(rc->callee_qn, "Alpha.Render") && rc->site_start_byte == alpha_start &&
            rc->site_end_byte == alpha_end) {
            alpha_semantic = rc;
        }
        if (strstr(rc->callee_qn, "Beta.Render") && rc->site_start_byte == beta_start &&
            rc->site_end_byte == beta_end) {
            beta_semantic = rc;
        }
    }

    ASSERT_EQ(render_semantics, 2);
    ASSERT_EQ(zero_span_hijackers, 0);
    ASSERT_NOT_NULL(alpha_semantic);
    ASSERT_NOT_NULL(beta_semantic);
    ASSERT_TRUE(alpha_semantic != beta_semantic);

    const CBMResolvedCall *alpha_join =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, alpha_call, false);
    const CBMResolvedCall *beta_join =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, beta_call, false);
    ASSERT_TRUE(alpha_join == alpha_semantic);
    ASSERT_TRUE(beta_join == beta_semantic);

    cbm_free_result(r);
    PASS();
}

/* A qualified type name resolves its qualifier as a TYPE when no namespace
 * binds it (nested types, #2120). A using alias whose target is qualified by
 * the alias itself (`using Loop = Loop.Inner;`) or by a mutual alias re-enters
 * that walk through the alias step forever: each `Loop` resolves the target
 * `Loop.Inner`, whose qualifier is `Loop` again. The walk is depth-bounded;
 * the file must still finish and resolve its ordinary calls. */
TEST(cslsp_cyclic_alias_qualifier_terminates) {
    const char *src = "using Loop = Loop.Inner;\n"
                      "using Ping = Pong.Inner;\n"
                      "using Pong = Ping.Inner;\n"
                      "namespace App {\n"
                      "    public class Svc { public void Go() { } }\n"
                      "    public class Runner {\n"
                      "        public void Run(Loop a, Ping b) {\n"
                      "            var x = new Loop();\n"
                      "            var y = new Ping.Leaf();\n"
                      "            var s = new Svc();\n"
                      "            s.Go();\n"
                      "        }\n"
                      "    }\n"
                      "}\n";
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "Runner.Run", "Svc.Go") >= 0);
    cbm_free_result(r);
    PASS();
}

static const CBMDefinition *find_def_named(const CBMFileResult *r, const char *name) {
    for (int i = 0; i < r->defs.count; i++) {
        if (r->defs.items[i].name && strcmp(r->defs.items[i].name, name) == 0)
            return &r->defs.items[i];
    }
    return NULL;
}

/* A top-level C# type records its declared namespace; "" means the global
 * namespace and is claimed only on a clean parse. The vendored grammar does
 * not parse a `ref partial struct` with members, and error recovery dissolves
 * the enclosing namespace, so the types after it surface with no namespace
 * ancestor. Those must not read as global (they would hide every imported
 * type of the same name); unknown (NULL) keeps them out of namespace binding
 * exactly as before global-namespace binding existed. */
TEST(cslsp_decl_namespace_global_needs_clean_parse) {
    CBMFileResult *clean = extract_cs("public class Loose { }\n"
                                      "namespace Acme.Lib { public class Kept { } }\n");
    ASSERT(clean);
    const CBMDefinition *loose = find_def_named(clean, "Loose");
    const CBMDefinition *kept = find_def_named(clean, "Kept");
    ASSERT(loose && kept);
    ASSERT(loose->decl_namespace && strcmp(loose->decl_namespace, "") == 0);
    ASSERT(kept->decl_namespace && strcmp(kept->decl_namespace, "Acme.Lib") == 0);
    cbm_free_result(clean);

    CBMFileResult *damaged = extract_cs("namespace Acme.Lib\n"
                                        "{\n"
                                        "    public ref partial struct Handler\n"
                                        "    {\n"
                                        "        public void Append(string value) { }\n"
                                        "    }\n"
                                        "    public static partial class Gadget { }\n"
                                        "}\n");
    ASSERT(damaged);
    const CBMDefinition *gadget = find_def_named(damaged, "Gadget");
    ASSERT(gadget);
    if (gadget->decl_namespace && !gadget->decl_namespace[0])
        printf("  Gadget after a parse error claims the global namespace\n");
    ASSERT(!gadget->decl_namespace || gadget->decl_namespace[0]);
    cbm_free_result(damaged);
    PASS();
}

static bool has_resolved_row(const CBMResolvedCallArray *out, const char *caller_qn,
                             const char *callee_qn) {
    for (int i = 0; i < out->count; i++) {
        const CBMResolvedCall *rc = &out->items[i];
        if (rc->caller_qn && rc->callee_qn && strcmp(rc->caller_qn, caller_qn) == 0 &&
            strcmp(rc->callee_qn, callee_qn) == 0)
            return true;
    }
    return false;
}

/* `partial` pieces of one namespaced type are separate registry entries, so
 * a member declared on another piece still binds (#2120). Types declared in
 * the GLOBAL namespace carry the empty namespace, and the same simple name
 * there is a different type per assembly across a repository (each test
 * project's own `Helper`). They must never pool as twins: the twin probe runs
 * before the base-class walk, so pooling bound `h.Stop()` on ToolA's Helper
 * to the unrelated ToolB Helper instead of ToolA's own base ToolABase. Runs
 * the production Tier-2 C# registry builder over cross-file defs. */
TEST(cslsp_global_namespace_types_are_not_partial_twins) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMLSPDef defs[] = {
        {.qualified_name = "p.ToolA.Helper.Helper",
         .short_name = "Helper",
         .label = "Class",
         .def_module_qn = "p.ToolA.Helper",
         .embedded_types = "p.ToolA.Base.ToolABase",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "p.ToolA.Helper.Helper.Start",
         .short_name = "Start",
         .label = "Method",
         .receiver_type = "p.ToolA.Helper.Helper",
         .def_module_qn = "p.ToolA.Helper",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "p.ToolA.Base.ToolABase",
         .short_name = "ToolABase",
         .label = "Class",
         .def_module_qn = "p.ToolA.Base",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "p.ToolA.Base.ToolABase.Stop",
         .short_name = "Stop",
         .label = "Method",
         .receiver_type = "p.ToolA.Base.ToolABase",
         .def_module_qn = "p.ToolA.Base",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "p.ToolB.Helper.Helper",
         .short_name = "Helper",
         .label = "Class",
         .def_module_qn = "p.ToolB.Helper",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "p.ToolB.Helper.Helper.Stop",
         .short_name = "Stop",
         .label = "Method",
         .receiver_type = "p.ToolB.Helper.Helper",
         .def_module_qn = "p.ToolB.Helper",
         .lang = CBM_LANG_CSHARP},
    };
    CBMTypeRegistry *reg =
        cbm_cs_build_cross_registry(&arena, defs, (int)(sizeof(defs) / sizeof(defs[0])));
    ASSERT_NOT_NULL(reg);
    /* No namespace anywhere: both Helpers and the base live in the global
     * namespace. The caller sits in ToolA's Helper file, so `new Helper()`
     * binds ToolA's Helper through the same-module step, independent of
     * registration order. */
    const char *src = "public class Helper : ToolABase { public void Start() { } }\n"
                      "public class Caller {\n"
                      "    public void Go() {\n"
                      "        var h = new Helper();\n"
                      "        h.Start();\n"
                      "        h.Stop();\n"
                      "    }\n"
                      "}\n";
    CBMResolvedCallArray out = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, src, (int)strlen(src), NULL, "p.ToolA.Helper", reg,
                                       NULL, 0, NULL, NULL, &out);
    const char *caller = "p.ToolA.Helper.Caller.Go";
    bool start_own = has_resolved_row(&out, caller, "p.ToolA.Helper.Helper.Start");
    bool stop_base = has_resolved_row(&out, caller, "p.ToolA.Base.ToolABase.Stop");
    bool stop_twin = has_resolved_row(&out, caller, "p.ToolB.Helper.Helper.Stop");
    if (!start_own || !stop_base || stop_twin) {
        printf("  start_own=%d stop_base=%d stop_unrelated_global_twin=%d\n", start_own, stop_base,
               stop_twin);
        for (int i = 0; i < out.count; i++) {
            printf("    %s -> %s [%s]\n", out.items[i].caller_qn ? out.items[i].caller_qn : "?",
                   out.items[i].callee_qn ? out.items[i].callee_qn : "?",
                   out.items[i].strategy ? out.items[i].strategy : "?");
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_TRUE(start_own);
    ASSERT_TRUE(stop_base);
    ASSERT_FALSE(stop_twin);
    PASS();
}

/* The using-directive walk kept its pending nodes in a fixed 256-entry stack
 * and skipped every child it had no room for. A file of 300 namespace blocks
 * left the last block, and the `using static` inside it, unwalked, so the
 * unqualified `Sqrt` that directive imports bound to nothing. The walk's
 * pending set grows with the file now. */
TEST(cslsp_using_after_many_namespace_blocks) {
    enum { PAD_BLOCKS = 300 };
    static char src[16384];
    size_t len = 0;
    for (int i = 0; i < PAD_BLOCKS; i++) {
        int w = snprintf(src + len, sizeof(src) - len, "namespace Pad%d { }\n", i);
        ASSERT(w > 0 && (size_t)w < sizeof(src) - len);
        len += (size_t)w;
    }
    int w = snprintf(src + len, sizeof(src) - len,
                     "namespace App {\n"
                     "    using static System.Math;\n"
                     "    class C { public double X() { return Sqrt(2.0); } }\n"
                     "}\n");
    ASSERT(w > 0 && (size_t)w < sizeof(src) - len);
    CBMFileResult *r = extract_cs(src);
    ASSERT(r);
    ASSERT(require_resolved(r, "C.X", "Math.Sqrt") >= 0);
    cbm_free_result(r);
    PASS();
}

typedef struct {
    const char *callee;
    const char *strategy;
    float confidence;
    const char *site;
} CSExpectedCall;

static int cs_assert_calls(const CBMResolvedCallArray *out, const char *source,
                           const CSExpectedCall *expected, int count) {
    ASSERT_EQ(count, out->count);
    for (int i = 0; i < count; i++) {
        const CBMResolvedCall *row = &out->items[i];
        const char *site = strstr(source, expected[i].site);
        ASSERT_NOT_NULL(site);
        ASSERT_STR_EQ("test.main.Caller.Run", row->caller_qn);
        ASSERT_STR_EQ(expected[i].callee, row->callee_qn);
        ASSERT_STR_EQ(expected[i].strategy, row->strategy);
        ASSERT_TRUE(row->confidence == expected[i].confidence);
        ASSERT_EQ(CBM_RESOLVED_INVOCATION, row->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, row->source_origin);
        const uint32_t start = (uint32_t)(site - source);
        ASSERT_EQ(start, row->site_start_byte);
        ASSERT_EQ(start + (uint32_t)strlen(expected[i].site), row->site_end_byte);
        ASSERT_STR_EQ(NULL, row->reason);
        ASSERT_STR_EQ(NULL, row->callee_sig);
    }
    PASS();
}

TEST(cslsp_name_lookup_occurrences) {
    static const char source[] =
        "using Default;\n"
        "using Numeric = global::System.Int32;\n"
        "namespace Client {\n"
        "    using Preferred;\n"
        "    class Caller {\n"
        "        void Run(Choice choice, Missing missing) {\n"
        "            choice.Hit();\n"
        "            Numeric.Parse(\"7\");\n"
        "            missing.Hit();\n"
        "        }\n"
        "    }\n"
        "}\n";
    /* The local registry has no Choice, and the namespace-body using wins
     * over both the global type and the compilation-unit using in cross lookup. */
    static const CSExpectedCall expected_local[] = {
        {"Choice.Hit", "cs_method_typed_unindexed", 0.55f, "choice.Hit()"},
        {"System.Int32.Parse", "cs_static_typed", 0.95f, "Numeric.Parse(\"7\")"},
        {"Missing.Hit", "cs_method_typed_unindexed", 0.55f, "missing.Hit()"},
    };
    static const CSExpectedCall expected_cross[] = {
        {"other.preferred.Choice.Hit", "cs_method_typed", 0.95f, "choice.Hit()"},
        {"System.Int32.Parse", "cs_static_typed", 0.95f, "Numeric.Parse(\"7\")"},
        {"Missing.Hit", "cs_method_typed_unindexed", 0.55f, "missing.Hit()"},
    };
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    ASSERT_EQ(0, cs_assert_calls(&local->resolved_calls, source, expected_local, 3));
    cbm_free_result(local);

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMLSPDef defs[] = {
        {.qualified_name = "other.default.Choice", .short_name = "Choice", .label = "Class",
         .def_module_qn = "other.default", .namespace_name = "Default", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.global.Choice", .short_name = "Choice", .label = "Class",
         .def_module_qn = "other.global", .namespace_name = "", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.preferred.Choice", .short_name = "Choice", .label = "Class",
         .def_module_qn = "other.preferred", .namespace_name = "Preferred", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.preferred.Choice.Hit", .short_name = "Hit", .label = "Method",
         .receiver_type = "other.preferred.Choice", .lang = CBM_LANG_CSHARP},
    };
    const int def_count = sizeof(defs) / sizeof(defs[0]);
    CBMTypeRegistry *shared = cbm_cs_build_cross_registry(&arena, defs, def_count);
    ASSERT_NOT_NULL(shared);
    CBMResolvedCallArray shared_calls = {0}, per_file_calls = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, source, sizeof(source) - 1, NULL, "test.main",
                                       shared, NULL, 0, NULL, NULL, &shared_calls);
    cbm_run_cs_lsp_cross(&arena, source, sizeof(source) - 1, "test.main", defs, def_count, NULL, 0,
                        NULL, &per_file_calls);
    ASSERT_EQ(0, cs_assert_calls(&shared_calls, source, expected_cross, 3));
    ASSERT_EQ(0, cs_assert_calls(&per_file_calls, source, expected_cross, 3));
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_alias_suffix_exact_match) {
    static const char source[] =
        "using Alias = Lib.Outer;\n"
        "class Caller {\n"
        "    void Run(Alias.Inner exact, Unmapped.Inner fallback) {\n"
        "        exact.Hit();\n"
        "        fallback.Hit();\n"
        "    }\n"
        "}\n";
    static const CSExpectedCall expected[] = {
        {"Lib.Outer.Inner.Hit", "cs_method_typed", 0.95f, "exact.Hit()"},
        {"other.Fallback.Inner.Hit", "cs_method_typed", 0.95f, "fallback.Hit()"},
    };
    /* The alias alone binds to project.Outer, which has no registered Inner.
     * A short-name lookup for Inner picks the first registered match. */
    CBMLSPDef defs[] = {
        {.qualified_name = "other.Fallback.Inner", .short_name = "Inner", .label = "Class",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "Lib.Outer.Inner", .short_name = "Inner", .label = "Class",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "project.Outer", .short_name = "Outer", .label = "Class",
         .def_module_qn = "project", .namespace_name = "Lib", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.Fallback.Inner.Hit", .short_name = "Hit", .label = "Method",
         .receiver_type = "other.Fallback.Inner", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "Lib.Outer.Inner.Hit", .short_name = "Hit", .label = "Method",
         .receiver_type = "Lib.Outer.Inner", .lang = CBM_LANG_CSHARP},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray calls = {0};
    cbm_run_cs_lsp_cross(&arena, source, sizeof(source) - 1, "test.main", defs,
                        sizeof(defs) / sizeof(defs[0]), NULL, 0, NULL, &calls);
    ASSERT_EQ(0, cs_assert_calls(&calls, source, expected, 2));
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_normalized_type_names) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "project.Outer", .short_name = "Outer", .namespace_qn = "Lib",
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "project.Outer.Inner", .short_name = "Inner",
    });
    CSLSPContext ctx;
    cs_lsp_init(&ctx, &arena, "", 0, &registry, "reader", NULL);
    cs_lsp_add_using(&ctx, CBM_CS_USING_ALIAS, "Alias", "Lib.Outer", false);
    for (int indexed = 0; indexed < 2; indexed++) {
        ASSERT_STR_EQ("System.Int32", cs_resolve_type_name(&ctx, "int"));
        ASSERT_STR_EQ("project.Outer", cs_resolve_type_name(&ctx, "global::Lib.Outer<int>"));
        ASSERT_STR_EQ("project.Outer.Inner", cs_resolve_type_name(&ctx, "Alias::Inner"));
        ASSERT_STR_EQ("Missing.Leaf", cs_resolve_type_name(&ctx, "::Missing::Leaf<int>"));
        ASSERT_STR_EQ(NULL, cs_resolve_type_name(&ctx, ""));
        cbm_registry_finalize(&registry);
    }
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_member_candidate_order) {
    static const char source[] =
        "using static App.ToolsA;\n"
        "using static App.ToolsB;\n"
        "namespace App {\n"
        "    class Caller {\n"
        "        void Run(Worker value, Missing missing) {\n"
        "            value.Hit();\n"
        "            value.FromBase();\n"
        "            value.FromInterface();\n"
        "            value.Extend();\n"
        "            value.ToString();\n"
        "            missing.ToString();\n"
        "            Solo();\n"
        "            Ambiguous();\n"
        "        }\n"
        "    }\n"
        "}\n";
    static const CSExpectedCall expected[] = {
        {"other.first.Worker.Hit", "cs_method_inherited", 0.95f, "value.Hit()"},
        /* The own parent comes before the parent of another copy. */
        {"other.parents.OwnBase.FromBase", "cs_method_inherited", 0.95f, "value.FromBase()"},
        {"other.parents.OwnBase.FromInterface", "cs_method_inherited", 0.95f,
         "value.FromInterface()"},
        {"unimported.Early.Extend", "cs_extension_method", 0.90f, "value.Extend()"},
        {"System.Object.ToString", "cs_method_inherited", 0.95f, "value.ToString()"},
        {"Missing.ToString", "cs_method_typed_unindexed", 0.55f, "missing.ToString()"},
        {"App.ToolsA.Solo", "cs_using_static", 0.90f, "Solo()"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_c_sharp()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);

    const char *parents[] = {"other.parents.OwnBase", "other.parents.Contract", NULL};
    const char *twin_parents[] = {"other.parents.TwinBase", NULL};
    const CBMRegisteredType types[] = {
        {.qualified_name = "test.main.Worker", .short_name = "Worker", .namespace_qn = "App",
         .embedded_types = parents},
        {.qualified_name = "other.first.Worker", .short_name = "Worker", .namespace_qn = "App",
         .embedded_types = twin_parents, .file_path = "other/first.cs"},
        {.qualified_name = "other.second.Worker", .short_name = "Worker", .namespace_qn = "App",
         .file_path = "other/second.cs"},
        {.qualified_name = "other.parents.OwnBase", .short_name = "OwnBase"},
        {.qualified_name = "other.parents.Contract", .short_name = "Contract", .is_interface = true},
        {.qualified_name = "other.parents.TwinBase", .short_name = "TwinBase"},
        {.qualified_name = "App.ToolsA", .short_name = "ToolsA"},
        {.qualified_name = "App.ToolsB", .short_name = "ToolsB"},
    };
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++)
        cbm_registry_add_type(&registry, types[i]);

    const char *extension_params[] = {"this", NULL};
    const CBMType *broad[] = {cbm_type_named(&arena, "System.Object"), NULL};
    const CBMType *specific[] = {cbm_type_named(&arena, "test.main.Worker"), NULL};
    const CBMRegisteredFunc funcs[] = {
        {.qualified_name = "other.first.Worker.Hit", .short_name = "Hit",
         .receiver_type = "other.first.Worker"},
        {.qualified_name = "other.second.Worker.Hit", .short_name = "Hit",
         .receiver_type = "other.second.Worker"},
        {.qualified_name = "other.parents.OwnBase.FromBase", .short_name = "FromBase",
         .receiver_type = "other.parents.OwnBase"},
        {.qualified_name = "other.parents.TwinBase.FromBase", .short_name = "FromBase",
         .receiver_type = "other.parents.TwinBase"},
        {.qualified_name = "other.parents.OwnBase.FromInterface", .short_name = "FromInterface",
         .receiver_type = "other.parents.OwnBase"},
        {.qualified_name = "other.parents.Contract.FromInterface", .short_name = "FromInterface",
         .receiver_type = "other.parents.Contract"},
        {.qualified_name = "System.Object.ToString", .short_name = "ToString",
         .receiver_type = "System.Object"},
        {.qualified_name = "App.NotAnExtension.Extend", .short_name = "Extend",
         .signature = cbm_type_func(&arena, NULL, specific, NULL)},
        {.qualified_name = "unimported.Early.Extend", .short_name = "Extend",
         .signature = cbm_type_func(&arena, extension_params, broad, NULL)},
        {.qualified_name = "App.Later.Extend", .short_name = "Extend",
         .signature = cbm_type_func(&arena, extension_params, specific, NULL)},
        {.qualified_name = "App.ToolsA.Solo", .short_name = "Solo", .receiver_type = "App.ToolsA"},
        {.qualified_name = "App.ToolsA.Ambiguous", .short_name = "Ambiguous",
         .receiver_type = "App.ToolsA"},
        {.qualified_name = "App.ToolsB.Ambiguous", .short_name = "Ambiguous",
         .receiver_type = "App.ToolsB"},
        /* The using-static conflict must also stop the namespace and free-function lookups. */
        {.qualified_name = "App.Ambiguous", .short_name = "Ambiguous"},
    };
    for (size_t i = 0; i < sizeof(funcs) / sizeof(funcs[0]); i++)
        cbm_registry_add_func(&registry, funcs[i]);

    for (int indexed = 0; indexed < 2; indexed++) {
        if (indexed)
            cbm_registry_finalize(&registry);
        CBMResolvedCallArray out = {0};
        CSLSPContext ctx;
        cs_lsp_init(&ctx, &arena, source, sizeof(source) - 1, &registry, "test.main", &out);
        cs_lsp_process_file(&ctx, ts_tree_root_node(tree));
        ASSERT_EQ(0, cs_assert_calls(&out, source, expected, sizeof(expected) / sizeof(expected[0])));
    }
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

TEST(cslsp_generic_and_nullable_occurrences) {
    static const char source[] =
        "using System.Collections.Generic;\n"
        "using System.Threading.Tasks;\n"
        "class Item { public string Tag() { return \"x\"; } }\n"
        "class Caller {\n"
        "    async Task Run(List<Item?> items, Task<Item> pending, Item? maybe,\n"
        "                   Nullable<Item> wrapped, Dictionary<string, Item> table) {\n"
        "        foreach (var entry in items) { entry.Tag(); }\n"
        "        var item = await pending;\n"
        "        item.Tag();\n"
        "        maybe.Tag();\n"
        "        items[0].Tag();\n"
        "        wrapped.Tag();\n"
        "        table[\"key\"].Tag();\n"
        "    }\n"
        "}\n";
    static const CSExpectedCall expected[] = {
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "entry.Tag()"},
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "item.Tag()"},
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "maybe.Tag()"},
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "items[0].Tag()"},
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "wrapped.Tag()"},
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "table[\"key\"].Tag()"},
    };
    const int count = sizeof(expected) / sizeof(expected[0]);
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    ASSERT_EQ(0, cs_assert_calls(&local->resolved_calls, source, expected, count));
    cbm_free_result(local);

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.Item", .short_name = "Item", .label = "Class",
         .def_module_qn = "test.main", .namespace_name = "", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.main.Item.Tag", .short_name = "Tag", .label = "Method",
         .receiver_type = "test.main.Item", .def_module_qn = "test.main",
         .return_types = "string", .lang = CBM_LANG_CSHARP},
    };
    const int def_count = sizeof(defs) / sizeof(defs[0]);
    CBMTypeRegistry *shared = cbm_cs_build_cross_registry(&arena, defs, def_count);
    ASSERT_NOT_NULL(shared);
    CBMResolvedCallArray shared_calls = {0}, per_file_calls = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, source, sizeof(source) - 1, NULL, "test.main",
                                       shared, NULL, 0, NULL, NULL, &shared_calls);
    cbm_run_cs_lsp_cross(&arena, source, sizeof(source) - 1, "test.main", defs, def_count, NULL, 0,
                        NULL, &per_file_calls);
    ASSERT_EQ(0, cs_assert_calls(&shared_calls, source, expected, count));
    ASSERT_EQ(0, cs_assert_calls(&per_file_calls, source, expected, count));
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_generic_receiver_substitution) {
    static const char source[] =
        "class Caller {\n"
        "    void Run(Box<Item> box, Box<Missing> missing) {\n"
        "        box.Content.Tag();\n"
        "        box.Get().Tag();\n"
        "        missing.Get().Tag();\n"
        "        box.Absent().Tag();\n"
        "    }\n"
        "}\n";
    static const CSExpectedCall expected[] = {
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "box.Content.Tag()"},
        {"test.main.Item.Tag", "cs_method_typed", 0.95f, "box.Get().Tag()"},
        {"test.main.Box.Get", "cs_method_typed", 0.95f, "box.Get()"},
        {"Missing.Tag", "cs_method_typed_unindexed", 0.55f, "missing.Get().Tag()"},
        {"test.main.Box.Get", "cs_method_typed", 0.95f, "missing.Get()"},
        {"test.main.Box.Absent", "cs_method_typed_unindexed", 0.55f, "box.Absent()"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_c_sharp()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const char *params[] = {"T", NULL};
    const char *fields[] = {"Content", NULL};
    const CBMType *field_types[] = {cbm_type_type_param(&arena, "T"), NULL};
    const CBMType *returns[] = {cbm_type_named(&arena, "T"), NULL};
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "test.main.Box", .short_name = "Box", .type_param_names = params,
        .field_names = fields, .field_types = field_types,
    });
    cbm_registry_add_type(&registry, (CBMRegisteredType){
        .qualified_name = "test.main.Item", .short_name = "Item",
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "test.main.Box.Get", .short_name = "Get", .receiver_type = "test.main.Box",
        .signature = cbm_type_func(&arena, NULL, NULL, returns),
    });
    cbm_registry_add_func(&registry, (CBMRegisteredFunc){
        .qualified_name = "test.main.Item.Tag", .short_name = "Tag", .receiver_type = "test.main.Item",
    });
    cbm_registry_finalize(&registry);
    CBMResolvedCallArray out = {0};
    CSLSPContext ctx;
    cs_lsp_init(&ctx, &arena, source, sizeof(source) - 1, &registry, "test.main", &out);
    cs_lsp_process_file(&ctx, ts_tree_root_node(tree));
    ASSERT_EQ(0, cs_assert_calls(&out, source, expected, sizeof(expected) / sizeof(expected[0])));
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

TEST(cslsp_callable_dispatch_occurrences) {
    static const char source[] =
        "using System;\n"
        "using System.Collections.Generic;\n"
        "using System.Linq;\n"
        "using static System.Math;\n"
        "class Tool { public Tool() {} public void Hit() {} }\n"
        "class Caller {\n"
        "    void Accept(Action callback) {}\n"
        "    void Run(List<int> items) {\n"
        "        var tool = new Tool();\n"
        "        Action alias = tool.Hit;\n"
        "        alias();\n"
        "        Accept(tool.Hit);\n"
        "        Sqrt(4.0);\n"
        "        items.Any();\n"
        "    }\n"
        "}\n";
    static const struct {
        CSExpectedCall call;
        const char *reason;
        CBMResolvedKind kind;
        uint32_t start_offset;
        uint32_t site_size;
    } expected[] = {
        {{"test.main.Tool.Tool", "cs_ctor", 0.95f, "new Tool()"}, NULL,
         CBM_RESOLVED_INVOCATION, 0, sizeof("new Tool()") - 1},
        {{"test.main.Tool.Hit", "lsp_callable_alias", 0.98f, "alias()"}, "alias",
         CBM_RESOLVED_INVOCATION, 0, sizeof("alias()") - 1},
        {{"test.main.Caller.Accept", "cs_self_method", 0.95f, "Accept(tool.Hit)"}, NULL,
         CBM_RESOLVED_INVOCATION, 0, sizeof("Accept(tool.Hit)") - 1},
        {{"test.main.Tool.Hit", "lsp_callable_value_reference", 0.95f, "Accept(tool.Hit)"}, "Hit",
         CBM_RESOLVED_CALL_REFERENCE, sizeof("Accept(tool.") - 1, sizeof("Hit") - 1},
        {{"System.Math.Sqrt", "cs_using_static", 0.90f, "Sqrt(4.0)"}, NULL,
         CBM_RESOLVED_INVOCATION, 0, sizeof("Sqrt(4.0)") - 1},
        {{"System.Linq.Enumerable.Any", "cs_extension_method", 0.90f, "items.Any()"}, NULL,
         CBM_RESOLVED_INVOCATION, 0, sizeof("items.Any()") - 1},
    };
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.Tool", .short_name = "Tool", .label = "Class",
         .def_module_qn = "test.main", .namespace_name = "", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.main.Caller", .short_name = "Caller", .label = "Class",
         .def_module_qn = "test.main", .namespace_name = "", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.main.Tool.Tool", .short_name = "Tool", .label = "Method",
         .receiver_type = "test.main.Tool", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.main.Tool.Hit", .short_name = "Hit", .label = "Method",
         .receiver_type = "test.main.Tool", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.main.Caller.Accept", .short_name = "Accept", .label = "Method",
         .receiver_type = "test.main.Caller", .lang = CBM_LANG_CSHARP},
    };
    const int def_count = sizeof(defs) / sizeof(defs[0]);
    CBMTypeRegistry *shared = cbm_cs_build_cross_registry(&arena, defs, def_count);
    ASSERT_NOT_NULL(shared);
    CBMResolvedCallArray shared_calls = {0}, per_file_calls = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, source, sizeof(source) - 1, NULL, "test.main",
                                       shared, NULL, 0, NULL, NULL, &shared_calls);
    cbm_run_cs_lsp_cross(&arena, source, sizeof(source) - 1, "test.main", defs, def_count, NULL, 0,
                        NULL, &per_file_calls);
    const CBMResolvedCallArray *outputs[] = {&local->resolved_calls, &shared_calls, &per_file_calls};
    for (size_t i = 0; i < sizeof(outputs) / sizeof(outputs[0]); i++) {
        const CBMResolvedCallArray *out = outputs[i];
        ASSERT_EQ(sizeof(expected) / sizeof(expected[0]), out->count);
        for (int row = 0; row < out->count; row++) {
            const CBMResolvedCall *call = &out->items[row];
            const char *site = strstr(source, expected[row].call.site);
            ASSERT_NOT_NULL(site);
            const uint32_t start = (uint32_t)(site - source) + expected[row].start_offset;
            ASSERT_STR_EQ("test.main.Caller.Run", call->caller_qn);
            ASSERT_STR_EQ(expected[row].call.callee, call->callee_qn);
            ASSERT_STR_EQ(expected[row].call.strategy, call->strategy);
            ASSERT_TRUE(expected[row].call.confidence == call->confidence);
            ASSERT_EQ(expected[row].kind, call->kind);
            ASSERT_STR_EQ(expected[row].reason, call->reason);
            ASSERT_STR_EQ(NULL, call->callee_sig);
            ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
            ASSERT_EQ(start, call->site_start_byte);
            ASSERT_EQ(start + expected[row].site_size, call->site_end_byte);
        }
    }

    const CBMResolvedCall *alias = &local->resolved_calls.items[1];
    int retargeted = 0;
    for (int i = 0; i < local->calls.count; i++) {
        const CBMCall *call = &local->calls.items[i];
        if (call->site_start_byte == alias->site_start_byte &&
            call->site_end_byte == alias->site_end_byte) {
            ASSERT_STR_EQ("Hit", call->callee_name);
            ASSERT_TRUE(call->requires_lsp_resolution);
            retargeted++;
        }
    }
    ASSERT_EQ(1, retargeted);
    cbm_free_result(local);
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_callable_bindings_after_assignment) {
    static const char source[] =
        "class Tool { public void First() {} public void Second() {} }\n"
        "class Caller {\n"
        "    void First() {}\n"
        "    void Run(Tool tool, bool flag) {\n"
        "        System.Action alias = tool.First;\n"
        "        alias();\n"
        "        alias = tool.Second;\n"
        "        alias();\n"
        "        if (flag) { alias = tool.First; alias(); }\n"
        "        alias();\n"
        "        { System.Action nested = tool.Second; nested(); }\n"
        "        alias();\n"
        "        System.Action First = null;\n"
        "        First();\n"
        "    }\n"
        "}\n";
    static const char *const targets[] = {
        "test.main.Tool.First", "test.main.Tool.Second", "test.main.Tool.First",
        "test.main.Tool.Second",
    };
    const char *sites[4];
    const char *cursor = source;
    for (int i = 0; i < 3; i++) {
        sites[i] = strstr(cursor, "alias()");
        ASSERT_NOT_NULL(sites[i]);
        cursor = sites[i] + sizeof("alias()") - 1;
    }
    sites[3] = strstr(cursor, "nested()");
    ASSERT_NOT_NULL(sites[3]);
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    const CBMResolvedCallArray *out = &local->resolved_calls;
    ASSERT_EQ(4, out->count);
    for (int i = 0; i < out->count; i++) {
        const CBMResolvedCall *row = &out->items[i];
        ASSERT_STR_EQ("test.main.Caller.Run", row->caller_qn);
        ASSERT_STR_EQ(targets[i], row->callee_qn);
        ASSERT_STR_EQ("lsp_callable_alias", row->strategy);
        ASSERT_STR_EQ(i == 3 ? "nested" : "alias", row->reason);
        ASSERT_TRUE(row->confidence == 0.98f);
        ASSERT_EQ(CBM_RESOLVED_INVOCATION, row->kind);
        ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, row->source_origin);
        ASSERT_STR_EQ(NULL, row->callee_sig);
        const uint32_t start = (uint32_t)(sites[i] - source);
        ASSERT_EQ(start, row->site_start_byte);
        ASSERT_EQ(start + (uint32_t)(strchr(sites[i], ')') - sites[i]) + 1, row->site_end_byte);
    }
    cbm_free_result(local);
    PASS();
}

TEST(cslsp_file_body_order) {
    static const char source[] =
        "namespace Outer;\n"
        "using static System.Math;\n"
        "class Caller {\n"
        "    double Value { get => Sqrt(4.0); }\n"
        "    double Run() => Sqrt(9.0);\n"
        "    class Nested { double NestedCall() => Sqrt(16.0); }\n"
        "    double Last() { return Sqrt(25.0); }\n"
        "}\n";
    static const char *const callers[] = {
        "test.main.Caller.Value", "test.main.Caller.Run", "test.main.Nested.NestedCall",
        "test.main.Caller.Last",
    };
    static const char *const sites[] = {
        "Sqrt(4.0)", "Sqrt(9.0)", "Sqrt(16.0)", "Sqrt(25.0)",
    };
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *shared = cbm_cs_build_cross_registry(&arena, NULL, 0);
    ASSERT_NOT_NULL(shared);
    CBMResolvedCallArray shared_calls = {0}, per_file_calls = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, source, sizeof(source) - 1, NULL, "test.main",
                                       shared, NULL, 0, NULL, NULL, &shared_calls);
    cbm_run_cs_lsp_cross(&arena, source, sizeof(source) - 1, "test.main", NULL, 0, NULL, 0,
                        NULL, &per_file_calls);
    const CBMResolvedCallArray *outputs[] = {&local->resolved_calls, &shared_calls, &per_file_calls};
    for (size_t i = 0; i < sizeof(outputs) / sizeof(outputs[0]); i++) {
        const CBMResolvedCallArray *out = outputs[i];
        ASSERT_EQ(sizeof(callers) / sizeof(callers[0]), out->count);
        for (int row = 0; row < out->count; row++) {
            const CBMResolvedCall *call = &out->items[row];
            ASSERT_STR_EQ(callers[row], call->caller_qn);
            ASSERT_STR_EQ("System.Math.Sqrt", call->callee_qn);
            ASSERT_STR_EQ("cs_using_static", call->strategy);
            ASSERT_EQ(CBM_RESOLVED_INVOCATION, call->kind);
            ASSERT_TRUE(call->confidence == 0.90f);
            ASSERT_STR_EQ(NULL, call->reason);
            ASSERT_STR_EQ(NULL, call->callee_sig);
            ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, call->source_origin);
            const char *site = strstr(source, sites[row]);
            ASSERT_NOT_NULL(site);
            const uint32_t start = (uint32_t)(site - source);
            ASSERT_EQ(start, call->site_start_byte);
            ASSERT_EQ(start + (uint32_t)strlen(sites[row]), call->site_end_byte);
        }
    }
    cbm_free_result(local);
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_cross_registry_definition_order) {
    static const char source[] =
        "class Caller { void Run(Reader reader, Target target) { "
        "reader.Make().Peek(); target.Peek(); } }\n";
    static const CSExpectedCall expected_shared[] = {
        {"lib.Provider.Target.Peek", "cs_method_typed", 0.95f, "reader.Make().Peek()"},
        {"lib.Provider.Reader.Make", "cs_method_typed", 0.95f, "reader.Make()"},
        {"lib.Provider.Target.Peek", "cs_method_typed", 0.95f, "target.Peek()"},
    };
    static const CSExpectedCall expected_per_file[] = {
        {"Target.Peek", "cs_method_typed_unindexed", 0.55f, "reader.Make().Peek()"},
        {"lib.Provider.Reader.Make", "cs_method_typed", 0.95f, "reader.Make()"},
        {"lib.Provider.Target.Peek", "cs_method_typed", 0.95f, "target.Peek()"},
    };
    const char *signature[] = {" : int? ", NULL, "Target"};
    CBMLSPDef defs[] = {
        {.qualified_name = "lib.Provider.Reader", .short_name = "Reader", .label = "Class",
         .def_module_qn = "lib.Provider", .namespace_name = "Lib",
         .embedded_types = "|lib.Provider.Base||lib.Provider.Contract|", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "lib.Provider.Reader.Make", .short_name = "Make", .label = "Method",
         .receiver_type = "lib.Provider.Reader", .def_module_qn = "lib.Provider",
         .return_types = " : Target? ", .signature_param_types = signature,
         .signature_param_count = 3, .lang = CBM_LANG_CSHARP},
        {.qualified_name = "lib.Provider.Target", .short_name = "Target", .label = "Class",
         .def_module_qn = "lib.Provider", .namespace_name = "Lib", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "lib.Provider.Target.Peek", .short_name = "Peek", .label = "Method",
         .receiver_type = "lib.Provider.Target", .def_module_qn = "lib.Provider",
         .return_types = "int", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "lib.Provider.Reader.Inner", .short_name = "Inner", .label = "Class",
         .def_module_qn = "lib.Provider", .namespace_name = "Lib", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "lib.Provider.Foreign", .short_name = "Foreign", .label = "Class",
         .def_module_qn = "lib.Provider", .namespace_name = "Lib", .lang = CBM_LANG_GO},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    const int def_count = sizeof(defs) / sizeof(defs[0]);
    CBMTypeRegistry *shared = cbm_cs_build_cross_registry(&arena, defs, def_count);
    ASSERT_NOT_NULL(shared);
    ASSERT_TRUE(shared->read_only);
    ASSERT_TRUE(shared->type_count >= 3);
    ASSERT_TRUE(shared->func_count >= 2);
    const CBMRegisteredType *reader = &shared->types[shared->type_count - 3];
    const CBMRegisteredType *target = &shared->types[shared->type_count - 2];
    const CBMRegisteredType *nested = &shared->types[shared->type_count - 1];
    ASSERT_STR_EQ("lib.Provider.Reader", reader->qualified_name);
    ASSERT_STR_EQ("lib.Provider.Target", target->qualified_name);
    ASSERT_STR_EQ("lib.Provider.Reader.Inner", nested->qualified_name);
    ASSERT_STR_EQ("Lib", reader->namespace_qn);
    ASSERT_STR_EQ("Lib", target->namespace_qn);
    ASSERT_STR_EQ(NULL, nested->namespace_qn);
    ASSERT_NOT_NULL(reader->embedded_types);
    ASSERT_STR_EQ("lib.Provider.Base", reader->embedded_types[0]);
    ASSERT_STR_EQ("lib.Provider.Contract", reader->embedded_types[1]);
    ASSERT_STR_EQ(NULL, reader->embedded_types[2]);
    ASSERT_NULL(cbm_registry_lookup_type(shared, "lib.Provider.Foreign"));

    const CBMRegisteredFunc *make = &shared->funcs[shared->func_count - 2];
    const CBMRegisteredFunc *peek = &shared->funcs[shared->func_count - 1];
    ASSERT_STR_EQ("lib.Provider.Reader.Make", make->qualified_name);
    ASSERT_STR_EQ("lib.Provider.Target.Peek", peek->qualified_name);
    ASSERT_EQ(-1, make->min_params);
    ASSERT_NOT_NULL(make->signature);
    ASSERT_EQ(CBM_TYPE_FUNC, make->signature->kind);
    const CBMType **params = make->signature->data.func.param_types;
    const CBMType **returns = make->signature->data.func.return_types;
    ASSERT_NOT_NULL(params);
    ASSERT_NOT_NULL(params[0]);
    ASSERT_NOT_NULL(params[1]);
    ASSERT_NOT_NULL(params[2]);
    ASSERT_NULL(params[3]);
    ASSERT_EQ(CBM_TYPE_NAMED, params[0]->kind);
    ASSERT_STR_EQ("System.Int32", params[0]->data.named.qualified_name);
    ASSERT_EQ(CBM_TYPE_UNKNOWN, params[1]->kind);
    ASSERT_EQ(CBM_TYPE_NAMED, params[2]->kind);
    ASSERT_STR_EQ("lib.Provider.Target", params[2]->data.named.qualified_name);
    ASSERT_NOT_NULL(returns);
    ASSERT_NOT_NULL(returns[0]);
    ASSERT_EQ(CBM_TYPE_NAMED, returns[0]->kind);
    ASSERT_STR_EQ("lib.Provider.Target", returns[0]->data.named.qualified_name);
    ASSERT_NULL(returns[1]);

    CBMResolvedCallArray shared_calls = {0}, per_file_calls = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, source, sizeof(source) - 1, NULL, "test.main",
                                       shared, NULL, 0, NULL, NULL, &shared_calls);
    cbm_run_cs_lsp_cross(&arena, source, sizeof(source) - 1, "test.main", defs, def_count, NULL, 0,
                        NULL, &per_file_calls);
    ASSERT_EQ(0, cs_assert_calls(&shared_calls, source, expected_shared, 3));
    ASSERT_EQ(0, cs_assert_calls(&per_file_calls, source, expected_per_file, 3));
    cbm_arena_destroy(&arena);
    PASS();
}

/* A stored definition holds its parents as written. The registry replaces each by the
 * declaration that the type's namespace and its file's usings lead to. */
TEST(cslsp_cross_registry_parents) {
#define CS_TYPE(QN, NAME, MODULE, NS, ...) \
    {.qualified_name = QN,                 \
     .short_name = NAME,                   \
     .label = "Class",                     \
     .def_module_qn = MODULE,              \
     .namespace_name = NS,                 \
     .lang = CBM_LANG_CSHARP,              \
     __VA_ARGS__}
    CBMLSPDef defs[] = {
        CS_TYPE("p.a.Base.Base", "Base", "p.a.Base", "K", .is_partial = false),
        CS_TYPE("p.b.Far.Far", "Far", "p.b.Far", "Lib.Deep", .is_partial = false),
        CS_TYPE("p.c.Two.Pair", "Pair", "p.c.Two", "K", .is_partial = false),
        CS_TYPE("p.c.Two2.Pair", "Pair", "p.c.Two2", "K", .type_param_count = 1),
        CS_TYPE("p.x.Same.Same", "Same", "p.x.Same", "K", .is_partial = false),
        CS_TYPE("p.y.Same.Same", "Same", "p.y.Same", "K", .is_partial = false),
        CS_TYPE("p.n.Nest.Item", "Item", "p.n.Nest", "K", .is_partial = false),
        /* Extraction gives a nested type no namespace, and its parents stay as written. */
        CS_TYPE("p.n.Nest.Outer.Item", "Item", "p.n.Nest", NULL, .is_partial = false),
        /* From here on: types with parents. */
        CS_TYPE("p.a.Child.Child", "Child", "p.a.Child", "K", .embedded_types = "Base|IOutside"),
        CS_TYPE("p.a.Inner.Inner", "Inner", "p.a.Inner", "K.Sub", .embedded_types = "Base"),
        CS_TYPE("p.a.Uses.Uses", "Uses", "p.a.Uses", "Other", .embedded_types = "Far",
                .usings = "System.Text|Lib.Deep"),
        CS_TYPE("p.a.Alias.Alias", "Alias", "p.a.Alias", "Other", .embedded_types = "Short",
                .usings = "System.Text|Short=Lib.Deep.Far"),
        CS_TYPE("p.a.Blind.Blind", "Blind", "p.a.Blind", "Other", .embedded_types = "Far"),
        CS_TYPE("p.a.Either.Either", "Either", "p.a.Either", "K", .embedded_types = "Pair"),
        CS_TYPE("p.a.Copies.Copies", "Copies", "p.a.Copies", "K", .embedded_types = "Same"),
        CS_TYPE("p.n.Nest.Outer.Use", "Use", "p.n.Nest", NULL, .embedded_types = "Item"),
        CS_TYPE("p.a.Damaged.Damaged", "Damaged", "p.a.Damaged", NULL, .embedded_types = "Base"),
    };
#undef CS_TYPE
    static const struct {
        const char *type;
        const char *parents[2];
    } expected[] = {
        {"p.a.Child.Child", {"p.a.Base.Base", "IOutside"}},
        {"p.a.Inner.Inner", {"p.a.Base.Base"}},
        {"p.a.Uses.Uses", {"p.b.Far.Far"}},
        {"p.a.Alias.Alias", {"p.b.Far.Far"}},
        {"p.a.Blind.Blind", {"Far"}},
        {"p.a.Either.Either", {"Pair"}},
        {"p.a.Copies.Copies", {"Same"}},
        {"p.n.Nest.Outer.Use", {"Item"}},
        {"p.a.Damaged.Damaged", {"Base"}},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *shared =
        cbm_cs_build_cross_registry(&arena, defs, sizeof(defs) / sizeof(defs[0]));
    ASSERT_NOT_NULL(shared);
    for (size_t i = 0; i < sizeof(expected) / sizeof(expected[0]); i++) {
        const CBMRegisteredType *type = cbm_registry_lookup_type(shared, expected[i].type);
        ASSERT_NOT_NULL(type);
        ASSERT_NOT_NULL(type->embedded_types);
        ASSERT_STR_EQ(expected[i].parents[0], type->embedded_types[0]);
        ASSERT_STR_EQ(expected[i].parents[1], type->embedded_types[1]);
    }
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(cslsp_ast_field_and_return_refinement) {
    static const char source[] =
        "class Leaf { public void Touch() {} }\n"
        "class Device {\n"
        "    public Leaf Child { get; }\n"
        "    public Leaf other;\n"
        "    public Leaf Make(int n) => Child;\n"
        "    public string Make(string label) => label;\n"
        "    public Leaf this[int i] => Child;\n"
        "}\n"
        "class Caller {\n"
        "    void Run(Device d) {\n"
        "        d.Child.Touch();\n"
        "        d.other.Touch();\n"
        "        d.Make(\"x\").Trim();\n"
        "    }\n"
        "}\n";
    static const CSExpectedCall expected[] = {
        {"test.main.Leaf.Touch", "cs_method_typed", 0.95f, "d.Child.Touch()"},
        {"test.main.Leaf.Touch", "cs_method_typed", 0.95f, "d.other.Touch()"},
        {"System.String.Trim", "cs_method_typed", 0.95f, "d.Make(\"x\").Trim()"},
        {"test.main.Device.Make", "cs_method_typed", 0.95f, "d.Make(\"x\")"},
    };
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    ASSERT_EQ(0, cs_assert_calls(&local->resolved_calls, source, expected,
                                 sizeof(expected) / sizeof(expected[0])));
    cbm_free_result(local);

    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_c_sharp()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    const CBMType *first_params[] = {cbm_type_named(&arena, "System.Int32"), NULL};
    const CBMType *second_params[] = {cbm_type_named(&arena, "System.String"), NULL};
    const CBMType *original_return[] = {cbm_type_named(&arena, "System.Boolean"), NULL};
    CBMRegisteredFunc method = {
        .qualified_name = "test.main.Device.Make", .short_name = "Make",
        .receiver_type = "test.main.Device", .min_params = 1,
        .signature = cbm_type_func(&arena, NULL, first_params, original_return),
    };
    cbm_registry_add_func(&registry, method);
    method.signature = cbm_type_func(&arena, NULL, second_params, original_return);
    cbm_registry_add_func(&registry, method);
    method.qualified_name = "test.main.Device.this[]";
    method.short_name = "this[]";
    method.signature = cbm_type_func(&arena, NULL, first_params, original_return);
    cbm_registry_add_func(&registry, method);
    CSLSPContext ctx;
    cs_lsp_init(&ctx, &arena, source, sizeof(source) - 1, &registry, "test.main", NULL);
    cbm_cs_refine_ast_return_types(&ctx, &registry, ts_tree_root_node(tree));
    ASSERT_EQ(3, registry.func_count);
    const char *const expected_params[] = {"System.Int32", "System.String", "System.Int32"};
    const char *const expected_returns[] = {"System.String", "System.Boolean", "Leaf"};
    for (int i = 0; i < registry.func_count; i++) {
        const CBMRegisteredFunc *func = &registry.funcs[i];
        ASSERT_EQ(1, func->min_params);
        ASSERT_NOT_NULL(func->signature);
        ASSERT_EQ(CBM_TYPE_FUNC, func->signature->kind);
        const CBMType **params = func->signature->data.func.param_types;
        const CBMType **returns = func->signature->data.func.return_types;
        ASSERT_NOT_NULL(params);
        ASSERT_NOT_NULL(returns);
        ASSERT_NOT_NULL(params[0]);
        ASSERT_NOT_NULL(returns[0]);
        ASSERT_EQ(CBM_TYPE_NAMED, params[0]->kind);
        ASSERT_EQ(CBM_TYPE_NAMED, returns[0]->kind);
        ASSERT_STR_EQ(expected_params[i], params[0]->data.named.qualified_name);
        ASSERT_STR_EQ(expected_returns[i], returns[0]->data.named.qualified_name);
        ASSERT_NULL(params[1]);
        ASSERT_NULL(returns[1]);
    }
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

/* Resolve `source` through both cross-file builders and compare every row. */
static int cs_assert_cross_calls(const char *source, CBMLSPDef *defs, int def_count,
                                 const CSExpectedCall *expected, int count) {
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *shared = cbm_cs_build_cross_registry(&arena, defs, def_count);
    ASSERT_NOT_NULL(shared);
    const int source_len = (int)strlen(source);
    CBMResolvedCallArray shared_calls = {0}, per_file_calls = {0};
    cbm_run_cs_lsp_cross_with_registry(&arena, source, source_len, NULL, "test.main", shared, NULL,
                                       0, NULL, NULL, &shared_calls);
    cbm_run_cs_lsp_cross(&arena, source, source_len, "test.main", defs, def_count, NULL, 0, NULL,
                         &per_file_calls);
    ASSERT_EQ(0, cs_assert_calls(&shared_calls, source, expected, count));
    ASSERT_EQ(0, cs_assert_calls(&per_file_calls, source, expected, count));
    cbm_arena_destroy(&arena);
    PASS();
}

/* A using after `namespace Client;` belongs to that namespace, so it wins over
 * the global type and the compilation-unit using. */
TEST(cslsp_file_scoped_import_precedence) {
    static const char source[] =
        "using Default;\n"
        "namespace Client;\n"
        "using Preferred;\n"
        "class Caller { void Run(Choice choice) { choice.Hit(); } }\n";
    static const CSExpectedCall expected[] = {
        {"other.preferred.Choice.Hit", "cs_method_typed", 0.95f, "choice.Hit()"},
    };
    CBMLSPDef defs[] = {
        {.qualified_name = "other.default.Choice", .short_name = "Choice", .label = "Class",
         .def_module_qn = "other.default", .namespace_name = "Default", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.global.Choice", .short_name = "Choice", .label = "Class",
         .def_module_qn = "other.global", .namespace_name = "", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.preferred.Choice", .short_name = "Choice", .label = "Class",
         .def_module_qn = "other.preferred", .namespace_name = "Preferred", .lang = CBM_LANG_CSHARP},
        {.qualified_name = "other.preferred.Choice.Hit", .short_name = "Hit", .label = "Method",
         .receiver_type = "other.preferred.Choice", .lang = CBM_LANG_CSHARP},
    };
    ASSERT_EQ(0, cs_assert_cross_calls(source, defs, sizeof(defs) / sizeof(defs[0]), expected, 1));
    PASS();
}

/* Equal module prefixes keep the first row, and a namespace function wins over
 * a free function that shares a longer prefix with the calling module. */
TEST(cslsp_free_function_selection) {
    static const char source[] =
        "namespace App {\n"
        "    class Caller { void Run() { Rank(); Place(); } }\n"
        "}\n";
    static const CSExpectedCall expected[] = {
        {"test.First.Rank", "cs_free_func_fallback", 0.65f, "Rank()"},
        {"App.Place", "cs_namespace_func", 0.92f, "Place()"},
    };
    CBMLSPDef defs[] = {
        {.qualified_name = "far.Away.Rank", .short_name = "Rank", .label = "Function",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.First.Rank", .short_name = "Rank", .label = "Function",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.Second.Rank", .short_name = "Rank", .label = "Function",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "test.main.Place", .short_name = "Place", .label = "Function",
         .lang = CBM_LANG_CSHARP},
        {.qualified_name = "App.Place", .short_name = "Place", .label = "Function",
         .lang = CBM_LANG_CSHARP},
    };
    ASSERT_EQ(0, cs_assert_cross_calls(source, defs, sizeof(defs) / sizeof(defs[0]), expected, 2));
    PASS();
}

/* The overlay is visited first, but the lower row index wins across layers. */
TEST(cslsp_extension_order_across_registry_layers) {
    static const char source[] =
        "class Caller { void Run(Worker value) { value.Extend(); } }\n";
    static const CSExpectedCall expected[] = {
        {"lib.Base.Extend", "cs_extension_method", 0.90f, "value.Extend()"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_c_sharp()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    CBMArena arena;
    cbm_arena_init(&arena);
    const char *param_names[] = {"this", NULL};
    const CBMType *params[] = {cbm_type_named(&arena, "test.main.Worker"), NULL};
    const CBMType *signature = cbm_type_func(&arena, param_names, params, NULL);
    CBMTypeRegistry layers[2];
    static const char *const targets[] = {"lib.Base.Extend", "lib.Overlay.Extend"};
    static const int rows_before[] = {2, 10};
    for (int layer = 0; layer < 2; layer++) {
        cbm_registry_init(&layers[layer], &arena);
        for (int i = 0; i < rows_before[layer]; i++) {
            cbm_registry_add_func(&layers[layer], (CBMRegisteredFunc){
                .qualified_name = cbm_arena_sprintf(&arena, "lib.Other%d.Row%d", layer, i),
                .short_name = cbm_arena_sprintf(&arena, "Row%d", i),
            });
        }
        cbm_registry_add_func(&layers[layer], (CBMRegisteredFunc){
            .qualified_name = targets[layer], .short_name = "Extend", .signature = signature,
        });
    }
    cbm_registry_add_type(&layers[0], (CBMRegisteredType){
        .qualified_name = "test.main.Worker", .short_name = "Worker",
    });
    layers[1].fallback = &layers[0];
    for (int indexed = 0; indexed < 2; indexed++) {
        if (indexed) {
            cbm_registry_finalize(&layers[0]);
            cbm_registry_finalize(&layers[1]);
        }
        CBMResolvedCallArray out = {0};
        CSLSPContext ctx;
        cs_lsp_init(&ctx, &arena, source, sizeof(source) - 1, &layers[1], "test.main", &out);
        cs_lsp_process_file(&ctx, ts_tree_root_node(tree));
        ASSERT_EQ(0, cs_assert_calls(&out, source, expected, 1));
    }
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

/* A delegate parameter hides the member of the same name even when its target
 * is unknown, so the call has no resolved row. */
TEST(cslsp_unknown_delegate_shadows_member) {
    CBMFileResult *local = extract_cs("class Caller {\n"
                                      "    void callback() {}\n"
                                      "    void Run(System.Action callback) { callback(); }\n"
                                      "}\n");
    ASSERT_NOT_NULL(local);
    ASSERT_EQ(0, local->resolved_calls.count);
    cbm_free_result(local);
    PASS();
}

TEST(cslsp_block_scope_restores_member) {
    CBMFileResult *local = extract_cs("class Tool { public void Second() {} }\n"
                                      "class Caller {\n"
                                      "    void Nested() {}\n"
                                      "    void Run(Tool tool) {\n"
                                      "        { System.Action Nested = tool.Second; Nested(); }\n"
                                      "        Nested();\n"
                                      "    }\n"
                                      "}\n");
    ASSERT_NOT_NULL(local);
    const CBMResolvedCallArray *out = &local->resolved_calls;
    ASSERT_EQ(2, out->count);
    ASSERT_STR_EQ("test.main.Tool.Second", out->items[0].callee_qn);
    ASSERT_STR_EQ("lsp_callable_alias", out->items[0].strategy);
    ASSERT_STR_EQ("test.main.Caller.Nested", out->items[1].callee_qn);
    ASSERT_STR_EQ("cs_self_method", out->items[1].strategy);
    cbm_free_result(local);
    PASS();
}

/* The source leaves out GetB's declaration, so only the definition's return
 * text can give the chained call its receiver type. */
TEST(cslsp_textual_return_without_declaration) {
    static const char source[] =
        "class Caller { void Run(A a) { a.GetB().Tag(); } }\n";
    static const CSExpectedCall expected[] = {
        {"test.main.B.Tag", "cs_method_typed", 0.95f, "a.GetB().Tag()"},
        {"test.main.A.GetB", "cs_method_typed", 0.95f, "a.GetB()"},
    };
    TSParser *parser = ts_parser_new();
    ASSERT_NOT_NULL(parser);
    ASSERT_TRUE(ts_parser_set_language(parser, tree_sitter_c_sharp()));
    TSTree *tree = ts_parser_parse_string(parser, NULL, source, sizeof(source) - 1);
    ASSERT_NOT_NULL(tree);
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMFileResult result = {.module_qn = "test.main"};
    const CBMDefinition defs[] = {
        {.qualified_name = "test.main.A", .name = "A", .label = "Class"},
        {.qualified_name = "test.main.B", .name = "B", .label = "Class"},
        {.qualified_name = "test.main.A.GetB", .name = "GetB", .label = "Method",
         .parent_class = "test.main.A", .return_type = "B"},
        {.qualified_name = "test.main.B.Tag", .name = "Tag", .label = "Method",
         .parent_class = "test.main.B"},
    };
    for (size_t i = 0; i < sizeof(defs) / sizeof(defs[0]); i++)
        cbm_defs_push(&result.defs, &arena, defs[i]);
    cbm_run_cs_lsp(&arena, &result, source, sizeof(source) - 1, ts_tree_root_node(tree));
    ASSERT_EQ(0, cs_assert_calls(&result.resolved_calls, source, expected, 2));
    cbm_arena_destroy(&arena);
    ts_tree_delete(tree);
    ts_parser_delete(parser);
    PASS();
}

TEST(cslsp_primary_constructor_field) {
    static const char source[] =
        "class Leaf { public void Touch() {} }\n"
        "record Person(Leaf Child);\n"
        "class Caller { void Run(Person p) { p.Child.Touch(); } }\n";
    static const CSExpectedCall expected[] = {
        {"test.main.Leaf.Touch", "cs_method_typed", 0.95f, "p.Child.Touch()"},
    };
    CBMFileResult *local = extract_cs(source);
    ASSERT_NOT_NULL(local);
    ASSERT_EQ(0, cs_assert_calls(&local->resolved_calls, source, expected, 1));
    cbm_free_result(local);
    PASS();
}

/* ── Suite ─────────────────────────────────────────────────── */

/* A constructor row for a type of another file stays below the join floor, as
 * method rows do. At 0.85 it conflicted with the cross-file row (#1811). */
TEST(cslsp_unindexed_constructor_below_floor) {
    CBMFileResult *local = extract_cs("class Known { }\n"
                                      "class Caller {\n"
                                      "    void Run() { new Known(); new Lib.Other(1); }\n"
                                      "}\n");
    ASSERT_NOT_NULL(local);
    const CBMResolvedCallArray *out = &local->resolved_calls;
    ASSERT_EQ(2, out->count);
    ASSERT_STR_EQ("test.main.Known", out->items[0].callee_qn);
    ASSERT_STR_EQ("cs_ctor_synthetic", out->items[0].strategy);
    ASSERT_TRUE(out->items[0].confidence == 0.85f);
    ASSERT_STR_EQ("Lib.Other", out->items[1].callee_qn);
    ASSERT_STR_EQ("cs_ctor_unindexed", out->items[1].strategy);
    ASSERT_TRUE(out->items[1].confidence == 0.55f);
    cbm_free_result(local);
    PASS();
}

SUITE(cs_lsp) {
    RUN_TEST(cslsp_local_method_via_new);
    RUN_TEST(cslsp_method_via_typed_param);
    RUN_TEST(cslsp_static_method);
    RUN_TEST(cslsp_base_dispatch);
    RUN_TEST(cslsp_ctor);
    RUN_TEST(cslsp_method_chain);
    RUN_TEST(cslsp_file_scoped_namespace);
    RUN_TEST(cslsp_block_namespace);
    RUN_TEST(cslsp_using_directive);
    RUN_TEST(cslsp_using_static);
    RUN_TEST(cslsp_using_alias);
    RUN_TEST(cslsp_generic_list_foreach);
    RUN_TEST(cslsp_list_add_resolved);
    RUN_TEST(cslsp_linq_extension);
    RUN_TEST(cslsp_property_chain);
    RUN_TEST(cslsp_auto_property_field);
    RUN_TEST(cslsp_async_await);
    RUN_TEST(cslsp_record_primary_ctor);
    RUN_TEST(cslsp_pattern_is_type);
    RUN_TEST(cslsp_cast);
    RUN_TEST(cslsp_as_expression);
    RUN_TEST(cslsp_generic_method);
    RUN_TEST(cslsp_inherited_method_via_field);
    RUN_TEST(cslsp_nameof);
    RUN_TEST(cslsp_typeof);
    RUN_TEST(cslsp_string_literal_method);
    RUN_TEST(cslsp_null_conditional);
    RUN_TEST(cslsp_tuple_expression);
    RUN_TEST(cslsp_top_level_statements);
    RUN_TEST(cslsp_interface_dispatch);
    RUN_TEST(cslsp_enum_does_not_crash);
    RUN_TEST(cslsp_object_initializer);
    RUN_TEST(cslsp_var_assigned_object);
    RUN_TEST(cslsp_task_generic_unwrap);
    RUN_TEST(cslsp_field_typed);
    RUN_TEST(cslsp_this_accessor);
    RUN_TEST(cslsp_conditional_expression);
    RUN_TEST(cslsp_array_element_access);
    RUN_TEST(cslsp_predefined_int_parse);
    RUN_TEST(cslsp_multi_usings);
    RUN_TEST(cslsp_indexer);
    RUN_TEST(cslsp_lambda_body);
    RUN_TEST(cslsp_switch_expression);
    RUN_TEST(cslsp_struct_method);
    RUN_TEST(cslsp_dictionary);
    RUN_TEST(cslsp_same_ns_lookup);
    RUN_TEST(cslsp_inheritance_chain);
    RUN_TEST(cslsp_expression_bodied);
    RUN_TEST(cslsp_unresolved_returns_no_resolved);
    RUN_TEST(cslsp_quality_indicator);
    RUN_TEST(cslsp_return_type_fallback);
    RUN_TEST(cslsp_multi_namespace_same_file);
    RUN_TEST(cslsp_local_function);
    RUN_TEST(cslsp_params_smoke);
    RUN_TEST(cslsp_ref_out_param);
    RUN_TEST(cslsp_global_using_smoke);
    RUN_TEST(cslsp_strategy_distribution);
    RUN_TEST(cslsp_using_static_console);
    RUN_TEST(cslsp_stringbuilder_chain);
    RUN_TEST(cslsp_httpclient_chain);
    RUN_TEST(cslsp_ordinary_same_leaf_calls_join_by_exact_site);
    RUN_TEST(cslsp_cyclic_alias_qualifier_terminates);
    RUN_TEST(cslsp_global_namespace_types_are_not_partial_twins);
    RUN_TEST(cslsp_decl_namespace_global_needs_clean_parse);
    RUN_TEST(cslsp_using_after_many_namespace_blocks);
    RUN_TEST(cslsp_name_lookup_occurrences);
    RUN_TEST(cslsp_alias_suffix_exact_match);
    RUN_TEST(cslsp_normalized_type_names);
    RUN_TEST(cslsp_member_candidate_order);
    RUN_TEST(cslsp_generic_and_nullable_occurrences);
    RUN_TEST(cslsp_generic_receiver_substitution);
    RUN_TEST(cslsp_callable_dispatch_occurrences);
    RUN_TEST(cslsp_callable_bindings_after_assignment);
    RUN_TEST(cslsp_file_body_order);
    RUN_TEST(cslsp_cross_registry_definition_order);
    RUN_TEST(cslsp_cross_registry_parents);
    RUN_TEST(cslsp_ast_field_and_return_refinement);
    RUN_TEST(cslsp_file_scoped_import_precedence);
    RUN_TEST(cslsp_free_function_selection);
    RUN_TEST(cslsp_extension_order_across_registry_layers);
    RUN_TEST(cslsp_unknown_delegate_shadows_member);
    RUN_TEST(cslsp_block_scope_restores_member);
    RUN_TEST(cslsp_textual_return_without_declaration);
    RUN_TEST(cslsp_primary_constructor_field);
    RUN_TEST(cslsp_unindexed_constructor_below_floor);
}
