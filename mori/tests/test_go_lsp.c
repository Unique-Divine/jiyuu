/*
 * test_go_lsp.c — Tests for Go LSP type-aware call resolution.
 *
 * Ports from internal/cbm/lsp_test.go (49 tests).
 * Categories:
 *   - Single-file: param type inference, return type propagation, method chaining,
 *     multi-return, channels, range, type switch, closures, composites, builtins,
 *     type assertions, embedding, interfaces, generics, stdlib, diagnostics, etc.
 *   - Cross-file: method dispatch, return type chains, interface dispatch,
 *     field chains, map index, stdlib interfaces
 */
#include "test_framework.h"
#include "cbm.h"
#include "lsp/go_lsp.h"
#include "pipeline/lsp_resolve.h"
#include "pipeline/pass_lsp_cross.h"

/* ── Helpers ───────────────────────────────────────────────────── */

/* Extract a Go file using cbm_extract_file (runs single-file LSP internally) */
static CBMFileResult *extract_go(const char *source) {
    return cbm_extract_file(source, (int)strlen(source), CBM_LANG_GO, "test", "main.go", 0, NULL,
                            NULL);
}

/* Search resolved_calls for a match where caller contains callerSub
 * and callee contains calleeSub. Returns index or -1. */
static int find_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) && rc->callee_qn &&
            strstr(rc->callee_qn, calleeSub))
            return i;
    }
    return -1;
}

/* Assert that a resolved call exists. Returns the index. */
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

/* Count resolved calls matching pattern */
static int count_resolved(const CBMFileResult *r, const char *callerSub, const char *calleeSub) {
    int n = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) && rc->callee_qn &&
            strstr(rc->callee_qn, calleeSub))
            n++;
    }
    return n;
}

/* Search cross-file resolved calls array */
static int find_resolved_arr(const CBMResolvedCallArray *arr, const char *callerSub,
                             const char *calleeSub) {
    for (int i = 0; i < arr->count; i++) {
        const CBMResolvedCall *rc = &arr->items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, callerSub) && rc->callee_qn &&
            strstr(rc->callee_qn, calleeSub))
            return i;
    }
    return -1;
}

static int find_resolved_arr_confident(const CBMResolvedCallArray *arr, const char *callerSub,
                                       const char *calleeSub) {
    for (int i = 0; i < arr->count; i++) {
        const CBMResolvedCall *rc = &arr->items[i];
        if (rc->confidence > 0 && rc->caller_qn && strstr(rc->caller_qn, callerSub) &&
            rc->callee_qn && strstr(rc->callee_qn, calleeSub))
            return i;
    }
    return -1;
}

/* ── Category 1: Parameter type inference ──────────────────────── */

TEST(golsp_param_type_simple) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Database struct{}\n\n"
                                  "func (d *Database) Query(sql string) string { return \"\" }\n\n"
                                  "func doWork(db *Database) {\n\tdb.Query(\"SELECT 1\")\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doWork", "Query"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_param_type_multi) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Logger struct{}\ntype Config struct{}\n\n"
                                  "func (l *Logger) Info(msg string) {}\n"
                                  "func (c *Config) Get(key string) string { return \"\" }\n\n"
                                  "func setup(log *Logger, cfg *Config) {\n"
                                  "\tlog.Info(\"starting\")\n\tcfg.Get(\"port\")\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "setup", "Info"), 0);
    ASSERT_GTE(require_resolved(r, "setup", "Get"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 2: Return type propagation ───────────────────────── */

TEST(golsp_return_type) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type File struct{}\n\n"
                   "func (f *File) Read(buf []byte) int { return 0 }\n"
                   "func Open(path string) *File { return nil }\n\n"
                   "func doRead() {\n\tf := Open(\"/tmp/test\")\n\tf.Read(nil)\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doRead", "Read"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_return_type_chain) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Builder struct{}\ntype Result struct{}\n\n"
                   "func (b *Builder) Build() *Result { return nil }\n"
                   "func (r *Result) String() string { return \"\" }\n"
                   "func NewBuilder() *Builder { return nil }\n\n"
                   "func doChain() {\n\tb := NewBuilder()\n\tr := b.Build()\n\tr.String()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doChain", "Build"), 0);
    ASSERT_GTE(require_resolved(r, "doChain", "String"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 3: Method chaining ───────────────────────────────── */

TEST(golsp_method_chaining) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Query struct{}\n\n"
                   "func (q *Query) Where(cond string) *Query { return q }\n"
                   "func (q *Query) Limit(n int) *Query { return q }\n"
                   "func (q *Query) Execute() int { return 0 }\n"
                   "func NewQuery() *Query { return nil }\n\n"
                   "func doQuery() {\n\tNewQuery().Where(\"x=1\").Limit(10).Execute()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doQuery", "Where"), 0);
    ASSERT_GTE(require_resolved(r, "doQuery", "Limit"), 0);
    ASSERT_GTE(require_resolved(r, "doQuery", "Execute"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 4: Multi-return ──────────────────────────────────── */

TEST(golsp_multi_return) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Conn struct{}\n\n"
                   "func (c *Conn) Close() error { return nil }\n"
                   "func Dial(addr string) (*Conn, error) { return nil, nil }\n\n"
                   "func doConnect() {\n\tc, _ := Dial(\"localhost\")\n\tc.Close()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doConnect", "Close"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 5: Channel receive ───────────────────────────────── */

TEST(golsp_channel_receive) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Event struct{}\n\n"
                   "func (e *Event) Process() {}\n\n"
                   "func handleEvents(ch chan *Event) {\n\te := <-ch\n\te.Process()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "handleEvents", "Process"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 6: Range variables ───────────────────────────────── */

TEST(golsp_range_slice) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type User struct{}\n\n"
                                  "func (u *User) Name() string { return \"\" }\n\n"
                                  "func listNames(users []*User) {\n"
                                  "\tfor _, u := range users {\n\t\tu.Name()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "listNames", "Name"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_range_map) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Service struct{}\n\n"
                                  "func (s *Service) Start() {}\n\n"
                                  "func startAll(services map[string]*Service) {\n"
                                  "\tfor _, svc := range services {\n\t\tsvc.Start()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "startAll", "Start"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 7: Type switch ───────────────────────────────────── */

TEST(golsp_type_switch) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Dog struct{}\ntype Cat struct{}\n\n"
                                  "func (d *Dog) Speak() string { return \"woof\" }\n"
                                  "func (c *Cat) Speak() string { return \"meow\" }\n\n"
                                  "func describe(animal interface{}) {\n"
                                  "\tswitch a := animal.(type) {\n"
                                  "\tcase *Dog:\n\t\ta.Speak()\n"
                                  "\tcase *Cat:\n\t\ta.Speak()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    int n = count_resolved(r, "describe", "Speak");
    ASSERT_GT(n, 0);
    /* Verify strategy is type_dispatch */
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->caller_qn && strstr(rc->caller_qn, "describe") && rc->callee_qn &&
            strstr(rc->callee_qn, "Speak") && rc->confidence > 0) {
            ASSERT_STR_EQ(rc->strategy, "lsp_type_dispatch");
        }
    }
    cbm_free_result(r);
    PASS();
}

/* ── Category 8: Closures ──────────────────────────────────────── */

TEST(golsp_closure) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Database struct{}\n\n"
                                  "func (db *Database) Query() {}\n\n"
                                  "func startWorker(db *Database) {\n"
                                  "\tgo func() {\n\t\tdb.Query()\n\t}()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "startWorker", "Query"), 0);
    cbm_free_result(r);
    PASS();
}

/* The head and the default case of a type switch are code like any other. */
TEST(golsp_type_switch_parts) {
    CBMFileResult *r = extract_go(
        "package main\n\n"
        "type Shelf struct{}\n\nfunc (s *Shelf) Get() any { return nil }\n\n"
        "type Cart struct{}\n\nfunc (c *Cart) Get() any { return nil }\n\n"
        "type Getter interface{ Get() any }\n\n"
        "func Make() *Shelf { return nil }\n\n"
        "func value(s *Shelf) { switch s.Get().(type) { case int: } }\n\n"
        "func named(s *Shelf) { switch v := s.Get().(type) { case int: _ = v } }\n\n"
        "func start(s *Shelf) { switch x := s.Get(); v := x.(type) { case int: _ = v } }\n\n"
        "func bound() { switch x := Make(); v := x.Get().(type) { case int: _ = v } }\n\n"
        "func literal(c *Cart) {\n"
        "\tswitch v := func(s *Shelf) any { return s.Get() }(nil).(type) { case int: _ = v }\n"
        "}\n\n"
        "func after() { switch s := Make(); s.Get().(type) { case int: } }\n\n"
        "func last(s *Shelf) { switch any(1).(type) { case int: default: s.Get() } }\n\n"
        "func first(s *Shelf) { switch any(1).(type) { default: s.Get(); case int: } }\n\n"
        "func middle(s *Shelf) { switch any(1).(type) { case int: default: s.Get(); case bool: } "
        "}\n\n"
        "func empty(s *Shelf) { switch any(1).(type) { default: }; s.Get() }\n\n"
        "func inLiteral() {\n"
        "\tswitch any(1).(type) { default: func(s *Shelf) { s.Get() }(nil) }\n"
        "}\n\n"
        "func outer(x *Cart) { switch x := Make(); any(x).(type) { case int: }; x.Get() }\n\n"
        "func ofValue(g Getter, v *Cart) { switch v := g.(type) { default: v.Get() } }\n\n"
        "func ofTwo(g Getter) { switch v := g.(type) { case *Cart, *Shelf: v.Get() } }\n\n"
        "func ofMixed(g Getter, v *Cart) {\n"
        "\tswitch v := g.(type) { case *Cart, interface{ Put() }: v.Get() }\n"
        "}\n\n"
        "func ofInterface(g Getter, v *Cart) {\n"
        "\tswitch v := g.(type) { case interface{ Get() any; Put() }: v.Get() }\n"
        "}\n\n"
        "func ofOne(g Getter) { switch v := g.(type) { case *Cart: v.Get() } }\n");
    ASSERT_NOT_NULL(r);
    static const char *const callers[] = {"value", "named", "start",  "bound", "literal",  "after",
                                          "last",  "first", "middle", "empty", "inLiteral"};
    for (size_t i = 0; i < sizeof(callers) / sizeof(callers[0]); i++) {
        int right = count_resolved(r, callers[i], "Shelf.Get");
        if (right != 1) {
            printf("  %s: Shelf.Get %d\n", callers[i], right);
        }
        ASSERT_EQ(right, 1);
        ASSERT_EQ(count_resolved(r, callers[i], "Cart.Get"), 0);
    }
    ASSERT_EQ(count_resolved(r, "outer", "Cart.Get"), 1);
    ASSERT_EQ(count_resolved(r, "outer", "Shelf.Get"), 0);
    /* With several types or in the default case the name has the type of the value. */
    ASSERT_EQ(count_resolved(r, "ofValue", "Getter.Get"), 1);
    ASSERT_EQ(count_resolved(r, "ofValue", "Cart.Get"), 0);
    ASSERT_EQ(count_resolved(r, "ofTwo", "Getter.Get"), 1);
    ASSERT_EQ(count_resolved(r, "ofTwo", "Cart.Get"), 0);
    ASSERT_EQ(count_resolved(r, "ofMixed", "Getter.Get"), 1);
    ASSERT_EQ(count_resolved(r, "ofMixed", "Cart.Get"), 0);
    ASSERT_EQ(count_resolved(r, "ofInterface", "Cart.Get"), 0);
    ASSERT_EQ(count_resolved(r, "ofInterface", "Getter.Get"), 0);
    ASSERT_EQ(count_resolved(r, "ofOne", "Cart.Get"), 1);
    cbm_free_result(r);
    PASS();
}

/* Each variable of a package has its own type, alone or in a group. */
TEST(golsp_package_variable_types) {
    static const struct {
        const char *code;
        const char *right;
        const char *wrong;
    } cases[] = {
        {"var (\n\ts = Make()\n)\n\nfunc Run() { s.Add() }", "Shelf.Add", "Cart.Add"},
        {"var (\n\ta, b = Both()\n)\n\nfunc Run() { a.Add() }", "Cart.Add", "Shelf.Add"},
        {"var (\n\t_, b = Both()\n)\n\nfunc Run() { b.Add() }", "Shelf.Add", "Cart.Add"},
        {"var a, b = Both()\n\nfunc Run() { b.Add() }", "Shelf.Add", "Cart.Add"},
        {"var (\n\ta, b = MakeCart(), Make()\n)\n\nfunc Run() { b.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"var a, b = MakeCart(), Make()\n\nfunc Run() { b.Add() }", "Shelf.Add", "Cart.Add"},
        {"var a, b, c = Make(), /* x */ MakeCart(), Make()\n\nfunc Run() { c.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"var a, b = Make(), // first\n\tMake()\n\nfunc Run() { b.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"var a, /* x */ b = MakeCart(), Make()\n\nfunc Run() { b.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"func Run() { var a *Cart; var b *Shelf; a, b = /* x */ MakeCart(), Make(); b.Add() }",
         "Shelf.Add", "Cart.Add"},
        {"func Run() { var a *Cart; var b *Shelf; a, /* x */ b = MakeCart(), Make(); b.Add() }",
         "Shelf.Add", "Cart.Add"},
        {"func Run() { a, /* x */ b := Both(); b.Add() }", "Shelf.Add", "Cart.Add"},
        {"func Run() { a, b := /* x */ Both(); b.Add() }", "Shelf.Add", "Cart.Add"},
        {"func Run(m map[string]*Shelf) { for _, /* x */ s := range m { s.Add() } }", "Shelf.Add",
         "Cart.Add"},
        {"func Run(a *Shelf) { { var a, b = MakeCart(), a.Self(); b.Add() } }", "Shelf.Add",
         "Cart.Add"},
        {"func Run(a *Shelf, b *Cart) { { var a, b = b, a; b.Add() } }", "Shelf.Add", "Cart.Add"},
        {"func Run(x Adder, y Adder) { x, y = Make(), MakeCart(); x, y = y, x; y.Add() }",
         "Shelf.Add", "Cart.Add"},
        {"func Two() (c, d *Cart, s *Shelf) { panic(1) }\n\nfunc Run() { _, b, _ := Two(); b.Add() "
         "}",
         "Cart.Add", "Shelf.Add"},
        {"func Two() (c, d *Cart, s *Shelf) { panic(1) }\n\nfunc Run() { _, _, c := Two(); c.Add() "
         "}",
         "Shelf.Add", "Cart.Add"},
        {"func Two() (*Cart, /* x */ *Shelf) { panic(1) }\n\nfunc Run() { _, b := Two(); b.Add() }",
         "Shelf.Add", "Cart.Add"},
        {"func Two() (/* x */ *Cart, *Shelf) { panic(1) }\n\nfunc Run() { a, _ := Two(); a.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Two() (\n\t*Cart, // x\n\t*Shelf,\n) { panic(1) }\n\nfunc Run() { _, b := Two(); "
         "b.Add() }",
         "Shelf.Add", "Cart.Add"},
        {"func Two() (c, d *Cart, s *Shelf) { panic(1) }\n\nvar _, b, _ = Two()\n\nfunc Run() { "
         "b.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Run() { f := func() (c, d *Cart, s *Shelf) { panic(1) }; _, b, _ := f(); b.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Run() { f := func() (*Cart, /* x */ *Shelf) { panic(1) }; _, b := f(); b.Add() }",
         "Shelf.Add", "Cart.Add"},
        {"func Ap[T any](f func() (a, b *Shelf, c T)) T { panic(1) }\n\n"
         "func Run() { b := Ap(func() (*Shelf, *Shelf, *Cart) { panic(1) }); b.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Ap[T any](f func() (*Shelf, /* x */ T)) T { panic(1) }\n\n"
         "func Run() { b := Ap(func() (*Shelf, *Cart) { panic(1) }); b.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Two[T any](v T) (c, d T, s *Shelf) { panic(1) }\n\nfunc Run() { _, b, _ := "
         "Two(MakeCart()); b.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Two[T any](v T) (*Shelf, /* x */ T) { panic(1) }\n\nfunc Run() { _, b := "
         "Two(MakeCart()); b.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"func Two() (c, d *, s *Shelf) { panic(1) }\n\nfunc Run() { _, b, _ := Two(); b.Add() }",
         NULL, "Shelf.Add"},
        {"func Run() { f := func() (c, d *, s *Shelf) { panic(1) }; _, b, _ := f(); b.Add() }",
         NULL, "Shelf.Add"},
        {"var v, ok = map[int]*Shelf{}[1]\n\nfunc Run() { v.Add() }", "Shelf.Add", "Cart.Add"},
        {"func Run() { var a, b = MakeCart(), Make(); b.Add() }", "Shelf.Add", "Cart.Add"},
        {"var (\n\ta, b *Shelf\n)\n\nfunc Run() { b.Add() }", "Shelf.Add", "Cart.Add"},
        {"var (\n\tx = 1\n\ty = \"b\"\n)\n\nfunc Run() { s := Make(); s.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"var s = MakeCart()\n\nfunc Run() { var (\n\ts = Make()\n); s.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"var (\n\ts = MakeCart()\n)\n\nfunc Run() { s := Make(); s.Add() }", "Shelf.Add",
         "Cart.Add"},
        {"var (\n\ts = MakeCart()\n)\n\nfunc Other() { var (\n\ts = Make()\n); _ = s }\n\n"
         "func Run() { s.Add() }",
         "Cart.Add", "Shelf.Add"},
        {"const (\n\tx = 1\n\ts Cart = 2\n)\n\nfunc Run() { s.Add() }", "Cart.Add", "Shelf.Add"},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[1024];
        snprintf(source, sizeof(source),
                 "package main\n\n"
                 "type Shelf struct{}\n\nfunc (s *Shelf) Add() {}\n\n"
                 "func (s *Shelf) Self() *Shelf { return s }\n\n"
                 "type Adder interface{ Add() }\n\n"
                 "type Cart int\n\nfunc (c Cart) Add() {}\n\n"
                 "func (c Cart) Self() Cart { return c }\n\n"
                 "func Make() *Shelf { return nil }\n\nfunc MakeCart() *Cart { return nil }\n\n"
                 "func Both() (*Cart, *Shelf) { return nil, nil }\n\n%s\n",
                 cases[i].code);
        CBMFileResult *r = extract_go(source);
        ASSERT_NOT_NULL(r);
        int right = cases[i].right ? count_resolved(r, "Run", cases[i].right) : 1;
        int wrong = count_resolved(r, "Run", cases[i].wrong);
        if (right != 1 || wrong != 0) {
            printf("  %s: right %d, wrong %d\n", cases[i].code, right, wrong);
        }
        ASSERT_EQ(right, 1);
        ASSERT_EQ(wrong, 0);
        cbm_free_result(r);
    }
    PASS();
}

/* A function literal in a package variable has types like one in a function. Its
 * calls belong to the package. */
TEST(golsp_package_level_literals) {
    static const char *const values[] = {
        "var F = func(s *Shelf) { s.Add(\"a\") }",
        "var F func(*Shelf) = func(s *Shelf) { s.Add(\"a\") }",
        "var F = struct{ Run func(*Shelf) }{Run: func(s *Shelf) { s.Add(\"a\") }}",
        "var F = map[string]func(*Shelf){\"a\": func(s *Shelf) { s.Add(\"a\") }}",
        "var F = Each(func(s *Shelf) { s.Add(\"a\") })",
        "var F = func() { s := Make(); s.Add(\"a\") }",
        "var (\n\tG = 1\n\tF = func() { late.Add(\"a\") }\n)\n\nvar late = Make()",
        "var s *Cart\n\nvar F = func(s *Shelf) { s.Add(\"a\") }",
        "var (\n\tF = func() { late.Add(\"a\") }\n\tlate = Make()\n)",
        "var (\n\tG = 1\n\tshelf = Make()\n)\n\nfunc Run() { shelf.Add(\"a\") }",
        "var first = late\n\nvar late = Make()\n\nfunc Run() { first.Add(\"a\") }",
    };
    for (size_t i = 0; i < sizeof(values) / sizeof(values[0]); i++) {
        char source[1024];
        snprintf(source, sizeof(source),
                 "package main\n\n"
                 "type Shelf struct{}\n\nfunc (s *Shelf) Add(n string) {}\n\n"
                 "type Cart struct{}\n\nfunc (c *Cart) Add(n string) {}\n\n"
                 "func Each(f func(*Shelf)) int { return 0 }\n\n"
                 "func Make() *Shelf { return nil }\n\n%s\n",
                 values[i]);
        CBMFileResult *r = extract_go(source);
        ASSERT_NOT_NULL(r);
        int right = count_resolved(r, "", "Shelf.Add");
        if (right != 1) {
            printf("  %s: Shelf.Add %d\n", values[i], right);
        }
        ASSERT_EQ(right, 1);
        ASSERT_EQ(count_resolved(r, "", "Cart.Add"), 0);
        cbm_free_result(r);
    }
    PASS();
}

/* A parameter of a function literal has its type wherever the literal stands. */
TEST(golsp_function_literal_parameters) {
    CBMFileResult *r = extract_go(
        "package main\n\nimport \"net/http\"\n\n"
        "type Shelf struct{}\n\nfunc (s *Shelf) Add(n string) {}\n\n"
        "type Cart struct{}\n\nfunc (c *Cart) Add(n string) {}\n\n"
        "type Adder interface{ Add(n string) }\n\n"
        "func Each(f func(*Shelf)) {}\n\n"
        "func asArgument() { Each(func(s *Shelf) { s.Add(\"a\") }) }\n\n"
        "func asValue() { g := func(s *Shelf) { s.Add(\"a\") }; g(nil) }\n\n"
        "func asAssigned() { var g func(*Shelf); g = func(s *Shelf) { s.Add(\"a\") }; g(nil) }\n\n"
        "func inGo(x *Shelf) { go func(s *Shelf) { s.Add(\"a\") }(x) }\n\n"
        "func inDefer(x *Shelf) { defer func(s *Shelf) { s.Add(\"a\") }(x) }\n\n"
        "func inReturn() func(*Shelf) { return func(s *Shelf) { s.Add(\"a\") } }\n\n"
        "func inField() any { return struct{ F func(*Shelf) }{F: func(s *Shelf) { s.Add(\"a\") }} "
        "}\n\n"
        "func grouped() any { return func(r, s *Shelf) { s.Add(\"a\") } }\n\n"
        "func variadic() any { return func(s ...*Shelf) { s[0].Add(\"a\") } }\n\n"
        "func namedResult() any { return func() (s *Shelf) { s.Add(\"a\"); return } }\n\n"
        "func nested() { Each(func(s *Shelf) { Each(func(t *Shelf) { s.Add(\"a\") }) }) }\n\n"
        "func overOuter(s *Cart) { Each(func(s *Shelf) { s.Add(\"a\") }) }\n\n"
        "func afterLiteral(s *Shelf) { _ = func(s *Cart) {}; s.Add(\"a\") }\n\n"
        "func inSelectSame(s *Shelf) {\n"
        "\tselect { case s := <-func(s *Shelf) chan *Cart { s.Add(\"a\"); return nil }(s): _ = s "
        "}\n"
        "}\n\n"
        "func inSelectPlain(x *Shelf) {\n"
        "\tselect { case <-func(s *Shelf) chan int { s.Add(\"a\"); return nil }(x): }\n"
        "}\n\n"
        "func (s *Shelf) Each(f func(*Shelf)) chan int { return nil }\n\n"
        "func inSelectCall(x *Shelf) {\n"
        "\tselect { case v, ok := <-x.Each(func(s *Shelf) { s.Add(\"a\") }): _, _ = v, ok }\n"
        "}\n\n"
        "func fromLibrary(s *Cart) { _ = func(s http.Header) { s.Add(\"a\") } }\n\n"
        "func byInterface() any { return func(s Adder) { s.Add(\"a\") } }\n");
    ASSERT_NOT_NULL(r);
    static const char *const callers[] = {
        "asArgument",   "asValue",      "asAssigned",    "inGo",        "inDefer", "inReturn",
        "inField",      "grouped",      "variadic",      "namedResult", "nested",  "overOuter",
        "afterLiteral", "inSelectSame", "inSelectPlain", "inSelectCall"};
    for (size_t i = 0; i < sizeof(callers) / sizeof(callers[0]); i++) {
        int right = count_resolved(r, callers[i], "Shelf.Add");
        int wrong = count_resolved(r, callers[i], "Cart.Add");
        int open = count_resolved(r, callers[i], "s.Add");
        if (right != 1 || wrong != 0 || open != 0) {
            printf("  %s: Shelf.Add %d, Cart.Add %d, s.Add %d\n", callers[i], right, wrong, open);
        }
        ASSERT_EQ(right, 1);
        ASSERT_EQ(wrong, 0);
        ASSERT_EQ(open, 0);
    }
    ASSERT_EQ(count_resolved(r, "inSelectCall", "Shelf.Each"), 1);
    ASSERT_EQ(count_resolved(r, "fromLibrary", "Cart.Add"), 0);
    ASSERT_EQ(count_resolved(r, "byInterface", "Adder.Add"), 1);
    cbm_free_result(r);
    PASS();
}

/* ── Category 9: Composite literals ────────────────────────────── */

TEST(golsp_composite_literal) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Config struct{}\n\n"
                                  "func (c *Config) Validate() bool { return true }\n\n"
                                  "func makeConfig() {\n\tc := &Config{}\n\tc.Validate()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "makeConfig", "Validate"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_composite_literal_direct) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Handler struct{}\n\n"
                                  "func (h *Handler) ServeHTTP() {}\n\n"
                                  "func serve() {\n\t(&Handler{}).ServeHTTP()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "serve", "ServeHTTP"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 10: Builtins (make) ──────────────────────────────── */

TEST(golsp_make_slice) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Item struct{}\n\n"
                   "func (it *Item) Process() {}\n\n"
                   "func work() {\n\titems := make([]*Item, 0)\n\titems[0].Process()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "work", "Process"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 11: Type assertions ──────────────────────────────── */

TEST(golsp_type_assertion) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Writer struct{}\n\n"
                   "func (w *Writer) Write(data []byte) int { return 0 }\n\n"
                   "func writeData(x interface{}) {\n\tw := x.(*Writer)\n\tw.Write(nil)\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "writeData", "Write"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Category 12: Struct embedding ─────────────────────────────── */

TEST(golsp_struct_embedding) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Base struct{}\n\n"
                                  "func (b *Base) Save() {}\n\n"
                                  "type Extended struct {\n\tBase\n}\n\n"
                                  "func persist(e *Extended) {\n\te.Save()\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "persist", "Save");
    ASSERT_GTE(idx, 0);
    ASSERT_STR_EQ(r->resolved_calls.items[idx].strategy, "lsp_embed_dispatch");
    cbm_free_result(r);
    PASS();
}

/* ── Category 13: Interface dispatch ───────────────────────────── */

TEST(golsp_interface_dispatch) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Writer interface {\n\tWrite(data []byte) int\n}\n\n"
                                  "func writeAll(w Writer) {\n\tw.Write(nil)\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "writeAll", "Write");
    ASSERT_GTE(idx, 0);
    ASSERT_STR_EQ(r->resolved_calls.items[idx].strategy, "lsp_interface_dispatch");
    ASSERT_TRUE(r->resolved_calls.items[idx].confidence <= 0.90f);
    cbm_free_result(r);
    PASS();
}

/* ── Category 14-15: Generics ──────────────────────────────────── */

TEST(golsp_explicit_generics) {
    CBMFileResult *r = extract_go(
        "package main\n\n"
        "type User struct{}\nfunc (u User) Name() string { return \"\" }\n\n"
        "type Result struct{}\nfunc (r Result) Value() int { return 0 }\n\n"
        "func Filter[T any, U any](s []T, pred func(T) bool) []U {\n\treturn nil\n}\n\n"
        "func Transform[T any, R any](input T, f func(T) R) R {\n\treturn f(input)\n}\n\n"
        "func main() {\n"
        "\tvar users []User\n"
        "\tu := Filter[User, User](users, nil)\n"
        "\t_ = u\n\n"
        "\tr := Transform[User, Result](users[0], func(u User) Result { return Result{} })\n"
        "\tr.Value()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "Filter"), 0);
    ASSERT_GTE(require_resolved(r, "main", "Transform"), 0);
    ASSERT_GTE(require_resolved(r, "main", "Value"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_implicit_generics) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type User struct{}\nfunc (u User) Name() string { return \"\" }\n\n"
                   "func Filter[T any](s []T, pred func(T) bool) []T { return nil }\n\n"
                   "func main() {\n"
                   "\tvar users []User\n"
                   "\tresult := Filter(users, func(u User) bool { return true })\n"
                   "\tfor _, u := range result {\n\t\tu.Name()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "main", "Filter"), 0);
    ASSERT_GTE(require_resolved(r, "main", "Name"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Return types + param names ────────────────────────────────── */

TEST(golsp_return_types_extracted) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Foo struct{}\n\n"
                                  "func GetFoo() *Foo { return nil }\n"
                                  "func Multi() (int, error) { return 0, nil }\n");
    ASSERT_NOT_NULL(r);
    /* Verify that return_types are populated on definitions */
    int found_getfoo = 0, found_multi = 0;
    for (int i = 0; i < r->defs.count; i++) {
        if (strcmp(r->defs.items[i].name, "GetFoo") == 0) {
            found_getfoo = 1;
            /* return_type should contain "Foo" or "*Foo" */
            ASSERT_NOT_NULL(r->defs.items[i].return_type);
        }
        if (strcmp(r->defs.items[i].name, "Multi") == 0) {
            found_multi = 1;
        }
    }
    ASSERT_TRUE(found_getfoo);
    ASSERT_TRUE(found_multi);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_param_names_extracted) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "func Process(name string, count int, verbose bool) {}\n");
    ASSERT_NOT_NULL(r);
    /* Verify param_names on the Process def */
    int found = 0;
    for (int i = 0; i < r->defs.count; i++) {
        if (strcmp(r->defs.items[i].name, "Process") == 0) {
            found = 1;
            /* param_names should be populated in signature */
            ASSERT_NOT_NULL(r->defs.items[i].signature);
        }
    }
    ASSERT_TRUE(found);
    cbm_free_result(r);
    PASS();
}

/* ── Direct function calls ─────────────────────────────────────── */

TEST(golsp_direct_func_call) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "func helper() int { return 42 }\n\n"
                                  "func caller() {\n\thelper()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "caller", "helper"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Stdlib integration ────────────────────────────────────────── */

TEST(golsp_stdlib_os_open) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "import \"os\"\n\n"
                                  "func readFile(path string) {\n"
                                  "\tf, _ := os.Open(path)\n\tf.Close()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "readFile", "os.Open"), 0);
    ASSERT_GTE(require_resolved(r, "readFile", "Close"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_stdlib_fmt_sprintf) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "import \"fmt\"\n\n"
                                  "func format(name string) string {\n"
                                  "\treturn fmt.Sprintf(\"hello %s\", name)\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "format", "fmt.Sprintf"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Select receive ────────────────────────────────────────────── */

TEST(golsp_select_receive) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Msg struct{}\n\n"
                                  "func (m *Msg) Process() {}\n\n"
                                  "func worker(ch chan *Msg, done chan bool) {\n"
                                  "\tselect {\n\tcase msg := <-ch:\n\t\tmsg.Process()\n"
                                  "\tcase <-done:\n\t\treturn\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "worker", "Process"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Struct field access ───────────────────────────────────────── */

TEST(golsp_struct_field_access) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type User struct {\n\tName    string\n\tAge     int\n\tProfile *Profile\n}\n\n"
                   "type Profile struct {\n\tBio string\n}\n\n"
                   "func (p *Profile) Summary() string { return \"\" }\n\n"
                   "func showUser(u *User) {\n\t_ = u.Name\n\tp := u.Profile\n\tp.Summary()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "showUser", "Summary"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Pointer/value receivers ───────────────────────────────────── */

TEST(golsp_pointer_value_receivers) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Conn struct{}\n\n"
                                  "func (c *Conn) Close() {}\n"
                                  "func (c Conn) Status() string { return \"\" }\n\n"
                                  "func usePointer(c *Conn) {\n\tc.Close()\n\tc.Status()\n}\n\n"
                                  "func useValue(c Conn) {\n\tc.Status()\n\tc.Close()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "usePointer", "Close"), 0);
    ASSERT_GTE(require_resolved(r, "usePointer", "Status"), 0);
    ASSERT_GTE(require_resolved(r, "useValue", "Status"), 0);
    ASSERT_GTE(require_resolved(r, "useValue", "Close"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Diagnostics ───────────────────────────────────────────────── */

TEST(golsp_diagnostics) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "import \"unknownpkg\"\n\n"
                                  "func doStuff() {\n"
                                  "\tunknownpkg.Foo()\n\tx := getUnknown()\n\tx.Bar()\n}\n");
    ASSERT_NOT_NULL(r);
    /* Should have at least one diagnostic (confidence==0, reason non-null) */
    int diag_count = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->confidence == 0 && rc->reason != NULL && strlen(rc->reason) > 0) {
            diag_count++;
            ASSERT_STR_EQ(rc->strategy, "lsp_unresolved");
        }
    }
    ASSERT_GT(diag_count, 0);
    cbm_free_result(r);
    PASS();
}

/* ── Variadic args ─────────────────────────────────────────────── */

TEST(golsp_variadic_args) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Logger struct{}\n\n"
                                  "func (l *Logger) Info(msg string) {}\n\n"
                                  "func logAll(loggers ...*Logger) {\n"
                                  "\tfor _, l := range loggers {\n\t\tl.Info(\"hello\")\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "logAll", "Info");
    ASSERT_GTE(idx, 0);
    ASSERT_TRUE(r->resolved_calls.items[idx].confidence > 0);
    cbm_free_result(r);
    PASS();
}

/* ── Named returns ─────────────────────────────────────────────── */

TEST(golsp_named_returns) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Conn struct{}\n\n"
                                  "func (c *Conn) Close() {}\n\n"
                                  "func open() (conn *Conn, err error) {\n"
                                  "\tconn = &Conn{}\n\tconn.Close()\n\treturn\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "open", "Close");
    ASSERT_GTE(idx, 0);
    ASSERT_TRUE(r->resolved_calls.items[idx].confidence > 0);
    cbm_free_result(r);
    PASS();
}

/* ── Type alias ────────────────────────────────────────────────── */

TEST(golsp_type_alias) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Base struct{}\n\n"
                                  "func (b *Base) DoWork() {}\n\n"
                                  "type Alias = Base\n\n"
                                  "func useAlias(a *Alias) {\n\ta.DoWork()\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = require_resolved(r, "useAlias", "DoWork");
    ASSERT_GTE(idx, 0);
    ASSERT_TRUE(r->resolved_calls.items[idx].confidence > 0);
    cbm_free_result(r);
    PASS();
}

/* ── The only type of a file with the methods of an interface ───── */

TEST(golsp_interface_satisfaction) {
    CBMFileResult *r = extract_go(
        "package main\n\n"
        "type DataProcessor interface {\n"
        "\tProcessChunk(data []byte) (int, error)\n"
        "\tFinalize() error\n}\n\n"
        "type MyProcessor struct{}\n\n"
        "func (p *MyProcessor) ProcessChunk(data []byte) (int, error) { return 0, nil }\n"
        "func (p *MyProcessor) Finalize() error { return nil }\n\n"
        "func runProcessor(dp DataProcessor) {\n"
        "\tdp.ProcessChunk([]byte(\"hello\"))\n"
        "\tdp.Finalize()\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "runProcessor", "ProcessChunk");
    ASSERT_GTE(idx, 0);
    ASSERT_STR_EQ(r->resolved_calls.items[idx].strategy, "lsp_interface_dispatch");
    ASSERT_TRUE(strstr(r->resolved_calls.items[idx].callee_qn, "DataProcessor.ProcessChunk"));

    int idx2 = find_resolved(r, "runProcessor", "Finalize");
    ASSERT_GTE(idx2, 0);
    ASSERT_STR_EQ(r->resolved_calls.items[idx2].strategy, "lsp_interface_dispatch");
    cbm_free_result(r);
    PASS();
}

/* ── Package-level var/const ───────────────────────────────────── */

TEST(golsp_package_level_var) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Database struct{}\n\n"
                                  "func (d *Database) Query(sql string) string { return \"\" }\n\n"
                                  "func NewDatabase() *Database { return &Database{} }\n\n"
                                  "var db = NewDatabase()\n\n"
                                  "func handler() {\n\tdb.Query(\"SELECT 1\")\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "handler", "Query"), 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_package_level_const) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Logger struct{}\n\n"
                                  "func (l *Logger) Info(msg string) {}\n\n"
                                  "func NewLogger() *Logger { return &Logger{} }\n\n"
                                  "var logger = NewLogger()\n\n"
                                  "func doWork() {\n\tlogger.Info(\"starting\")\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doWork", "Info"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── If-init ───────────────────────────────────────────────────── */

TEST(golsp_if_init) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type MyError struct{}\n\n"
                                  "func (e *MyError) Error() string { return \"\" }\n"
                                  "func (e *MyError) Code() int { return 0 }\n\n"
                                  "func getError() *MyError { return nil }\n\n"
                                  "func handle() {\n"
                                  "\tif err := getError(); err != nil {\n\t\terr.Code()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "handle", "Code"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Embedded field promotion ──────────────────────────────────── */

TEST(golsp_embedded_field_promotion) {
    CBMFileResult *r = extract_go(
        "package main\n\n"
        "type Inner struct {\n\tName string\n}\n\n"
        "type Outer struct {\n\tInner\n}\n\n"
        "type Processor struct{}\n\n"
        "func (p *Processor) Process(name string) {}\n\n"
        "func doWork() {\n\to := &Outer{}\n\tp := &Processor{}\n\tp.Process(o.Name)\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "doWork", "Process"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── For-init ──────────────────────────────────────────────────── */

TEST(golsp_for_init) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Counter struct{}\n\n"
                   "func (c *Counter) Value() int { return 0 }\n\n"
                   "func NewCounter() *Counter { return &Counter{} }\n\n"
                   "func loop() {\n"
                   "\tfor c := NewCounter(); c.Value() < 10; {\n\t\tc.Value()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "loop", "Value"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Type conversion ───────────────────────────────────────────── */

TEST(golsp_type_conversion) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type MyString string\n\n"
                                  "func (s MyString) Upper() string { return \"\" }\n\n"
                                  "func convert() {\n\ts := MyString(\"hello\")\n\ts.Upper()\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "convert", "Upper"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Multi-name var ────────────────────────────────────────────── */

TEST(golsp_multi_name_var) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Config struct{}\n\n"
                   "func (c *Config) Get(key string) string { return \"\" }\n\n"
                   "var cfg1, cfg2 *Config\n\n"
                   "func readConfig() {\n\tcfg1.Get(\"port\")\n\tcfg2.Get(\"host\")\n}\n");
    ASSERT_NOT_NULL(r);
    int n = count_resolved(r, "readConfig", "Get");
    ASSERT_GTE(n, 2);
    cbm_free_result(r);
    PASS();
}

/* ── Switch init ───────────────────────────────────────────────── */

TEST(golsp_switch_init) {
    CBMFileResult *r = extract_go("package main\n\n"
                                  "type Validator struct{}\n\n"
                                  "func (v *Validator) Check() bool { return true }\n\n"
                                  "func NewValidator() *Validator { return &Validator{} }\n\n"
                                  "func validate() {\n"
                                  "\tswitch v := NewValidator(); v.Check() {\n"
                                  "\tcase true:\n\t\tv.Check()\n\t}\n}\n");
    ASSERT_NOT_NULL(r);
    ASSERT_GTE(require_resolved(r, "validate", "Check"), 0);
    cbm_free_result(r);
    PASS();
}

/* ── Interface method dispatch (single file) ───────────────────── */

TEST(golsp_interface_method_single_file) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Binder interface {\n\tBind(target any) error\n}\n\n"
                   "type DefaultBinder struct{}\n\n"
                   "func (d *DefaultBinder) Bind(target any) error { return nil }\n\n"
                   "func process(b Binder) {\n\tb.Bind(\"hello\")\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "process", "Bind");
    ASSERT_GTE(idx, 0);
    const char *s = r->resolved_calls.items[idx].strategy;
    ASSERT_STR_EQ(s, "lsp_interface_dispatch");
    cbm_free_result(r);
    PASS();
}

/* ── Interface method dispatch (field chain) ───────────────────── */

TEST(golsp_interface_method_field_chain) {
    CBMFileResult *r =
        extract_go("package main\n\n"
                   "type Binder interface {\n\tBind(target any) error\n}\n\n"
                   "type DefaultBinder struct{}\n"
                   "func (d *DefaultBinder) Bind(target any) error { return nil }\n\n"
                   "type App struct {\n\tBinder Binder\n}\n\n"
                   "type Context struct {\n\tapp *App\n}\n\n"
                   "func (c *Context) process() {\n\tc.app.Binder.Bind(\"hello\")\n}\n");
    ASSERT_NOT_NULL(r);
    int idx = find_resolved(r, "process", "Bind");
    ASSERT_GTE(idx, 0);
    const char *s = r->resolved_calls.items[idx].strategy;
    ASSERT_STR_EQ(s, "lsp_interface_dispatch");
    cbm_free_result(r);
    PASS();
}

/* Parser-backed calls already carry their full call-expression spans. The Go
 * semantic resolver must preserve the same occurrence identity; otherwise two
 * same-leaf calls in one caller both join whichever Render record appears
 * first in resolved_calls. Use concrete and ambiguous-interface dispatch so
 * the targets are distinct under Go's existing flat concrete-method QN model. */
TEST(golsp_ordinary_same_leaf_calls_join_by_exact_site) {
    const char *source = "package main\n\n"
                         "type Renderer interface { Render(label string) }\n\n"
                         "type A struct{}\n"
                         "func (A) Render(label string) {}\n\n"
                         "type B struct{}\n"
                         "func (B) Render(label string) {}\n\n"
                         "func run(a A, r Renderer) {\n"
                         "\ta.Render(\"alpha\")\n"
                         "\tr.Render(\"beta\")\n"
                         "}\n";
    static const char a_text[] = "a.Render(\"alpha\")";
    static const char b_text[] = "r.Render(\"beta\")";

    const char *a_site = strstr(source, a_text);
    const char *b_site = strstr(source, b_text);
    ASSERT_NOT_NULL(a_site);
    ASSERT_NOT_NULL(b_site);
    uint32_t a_start = (uint32_t)(a_site - source);
    uint32_t a_end = a_start + (uint32_t)strlen(a_text);
    uint32_t b_start = (uint32_t)(b_site - source);
    uint32_t b_end = b_start + (uint32_t)strlen(b_text);

    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);

    const CBMCall *a_call = NULL;
    const CBMCall *b_call = NULL;
    int render_carriers = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (!call->enclosing_func_qn || !strstr(call->enclosing_func_qn, "run") ||
            !call->callee_name || !strstr(call->callee_name, "Render")) {
            continue;
        }
        render_carriers++;
        if (strstr(call->callee_name, "a.Render"))
            a_call = call;
        if (strstr(call->callee_name, "r.Render"))
            b_call = call;
    }

    ASSERT_EQ(render_carriers, 2);
    ASSERT_NOT_NULL(a_call);
    ASSERT_NOT_NULL(b_call);
    ASSERT_EQ(a_call->site_start_byte, a_start);
    ASSERT_EQ(a_call->site_end_byte, a_end);
    ASSERT_EQ(b_call->site_start_byte, b_start);
    ASSERT_EQ(b_call->site_end_byte, b_end);
    ASSERT_NEQ(a_call->site_start_byte, b_call->site_start_byte);

    const CBMResolvedCall *a_semantic = NULL;
    const CBMResolvedCall *b_semantic = NULL;
    int render_semantics = 0;
    int zero_span_hijackers = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->kind != CBM_RESOLVED_INVOCATION || rc->confidence <= 0.0f || !rc->caller_qn ||
            !strstr(rc->caller_qn, "run") || !rc->callee_qn || !strstr(rc->callee_qn, ".Render")) {
            continue;
        }
        render_semantics++;
        if (rc->site_end_byte <= rc->site_start_byte)
            zero_span_hijackers++;
        if (rc->site_start_byte == a_start && rc->site_end_byte == a_end && rc->strategy &&
            strcmp(rc->strategy, "lsp_type_dispatch") == 0) {
            a_semantic = rc;
        }
        if (rc->site_start_byte == b_start && rc->site_end_byte == b_end && rc->strategy &&
            strcmp(rc->strategy, "lsp_interface_dispatch") == 0 &&
            strstr(rc->callee_qn, ".Renderer.Render")) {
            b_semantic = rc;
        }
    }

    ASSERT_EQ(render_semantics, 2);
    ASSERT_EQ(zero_span_hijackers, 0);
    ASSERT_NOT_NULL(a_semantic);
    ASSERT_NOT_NULL(b_semantic);
    ASSERT_TRUE(a_semantic != b_semantic);
    ASSERT_NEQ(a_semantic->site_start_byte, b_semantic->site_start_byte);

    const CBMResolvedCall *a_joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, a_call, false);
    const CBMResolvedCall *b_joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, b_call, false);
    ASSERT_NOT_NULL(a_joined);
    ASSERT_NOT_NULL(b_joined);
    ASSERT_TRUE(a_joined == a_semantic);
    ASSERT_TRUE(b_joined == b_semantic);
    ASSERT_TRUE(strcmp(a_joined->callee_qn, b_joined->callee_qn) != 0);
    ASSERT_EQ(a_joined->site_start_byte, a_start);
    ASSERT_EQ(a_joined->site_end_byte, a_end);
    ASSERT_EQ(b_joined->site_start_byte, b_start);
    ASSERT_EQ(b_joined->site_end_byte, b_end);

    cbm_free_result(r);
    PASS();
}

/* ── Cross-file tests (use cbm_run_go_lsp_cross directly) ──────── */

/* The production Go Tier-3 path promotes per-file unresolved records through
 * registry lookups without another AST walk. That promotion must copy the
 * original occurrence span: with the shared Render leaf, a zero-span promoted
 * record is otherwise eligible for both textual carriers and hijacks one edge. */
TEST(golsp_fast_crossfile_same_leaf_calls_preserve_exact_sites) {
    const char *source = "package main\n\n"
                         "type A struct{}\n"
                         "type B struct{}\n\n"
                         "func run(a A, b B) {\n"
                         "\ta.Render(\"alpha\")\n"
                         "\tb.Render(\"beta\")\n"
                         "}\n";
    static const char a_text[] = "a.Render(\"alpha\")";
    static const char b_text[] = "b.Render(\"beta\")";

    const char *a_site = strstr(source, a_text);
    const char *b_site = strstr(source, b_text);
    ASSERT_NOT_NULL(a_site);
    ASSERT_NOT_NULL(b_site);
    uint32_t a_start = (uint32_t)(a_site - source);
    uint32_t a_end = a_start + (uint32_t)strlen(a_text);
    uint32_t b_start = (uint32_t)(b_site - source);
    uint32_t b_end = b_start + (uint32_t)strlen(b_text);

    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);

    const CBMCall *a_call = NULL;
    const CBMCall *b_call = NULL;
    int render_carriers = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *call = &r->calls.items[i];
        if (!call->enclosing_func_qn || !strstr(call->enclosing_func_qn, "run") ||
            !call->callee_name || !strstr(call->callee_name, "Render")) {
            continue;
        }
        render_carriers++;
        if (strstr(call->callee_name, "a.Render"))
            a_call = call;
        if (strstr(call->callee_name, "b.Render"))
            b_call = call;
    }

    ASSERT_EQ(render_carriers, 2);
    ASSERT_NOT_NULL(a_call);
    ASSERT_NOT_NULL(b_call);
    ASSERT_EQ(a_call->site_start_byte, a_start);
    ASSERT_EQ(a_call->site_end_byte, a_end);
    ASSERT_EQ(b_call->site_start_byte, b_start);
    ASSERT_EQ(b_call->site_end_byte, b_end);
    ASSERT_NEQ(a_call->site_start_byte, b_call->site_start_byte);

    int unresolved_render_semantics = 0;
    const char *a_unresolved_qn = NULL;
    const char *b_unresolved_qn = NULL;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (rc->strategy && strcmp(rc->strategy, "lsp_unresolved") == 0 && rc->reason &&
            strcmp(rc->reason, "method_not_found") == 0 && rc->caller_qn &&
            strstr(rc->caller_qn, "run") && rc->callee_qn && strstr(rc->callee_qn, ".Render")) {
            unresolved_render_semantics++;
            if (strstr(rc->callee_qn, ".A.Render"))
                a_unresolved_qn = rc->callee_qn;
            if (strstr(rc->callee_qn, ".B.Render"))
                b_unresolved_qn = rc->callee_qn;
        }
    }
    ASSERT_EQ(unresolved_render_semantics, 2);
    ASSERT_NOT_NULL(a_unresolved_qn);
    ASSERT_NOT_NULL(b_unresolved_qn);

    const char *a_leaf = strrchr(a_unresolved_qn, '.');
    const char *b_leaf = strrchr(b_unresolved_qn, '.');
    ASSERT_NOT_NULL(a_leaf);
    ASSERT_NOT_NULL(b_leaf);
    const char *a_receiver =
        cbm_arena_strndup(&r->arena, a_unresolved_qn, (size_t)(a_leaf - a_unresolved_qn));
    const char *b_receiver =
        cbm_arena_strndup(&r->arena, b_unresolved_qn, (size_t)(b_leaf - b_unresolved_qn));
    ASSERT_NOT_NULL(a_receiver);
    ASSERT_NOT_NULL(b_receiver);

    CBMLSPDef defs[2];
    memset(defs, 0, sizeof(defs));
    defs[0].qualified_name = a_unresolved_qn;
    defs[0].short_name = "Render";
    defs[0].label = "Method";
    defs[0].receiver_type = a_receiver;
    defs[0].def_module_qn = r->module_qn;
    defs[0].lang = CBM_LANG_GO;
    defs[1] = defs[0];
    defs[1].qualified_name = b_unresolved_qn;
    defs[1].receiver_type = b_receiver;

    CBMTypeRegistry *reg = cbm_go_build_cross_registry(&r->arena, defs, 2);
    ASSERT_NOT_NULL(reg);
    _Atomic int cancelled = 1;
    int prior = r->resolved_calls.count;
    CBMResolvedCallArray staged = {0};
    ASSERT_EQ(cbm_go_stage_cross_metadata(r, reg, NULL, NULL, 0, &cancelled, &staged),
              CBM_GO_RESOLVE_CANCELLED);
    ASSERT_EQ(staged.count, 0);
    ASSERT_EQ(cbm_go_stage_cross_metadata(r, reg, NULL, NULL, 1, NULL, &staged),
              CBM_GO_RESOLVE_FAILED);
    ASSERT_EQ(staged.count, 0);
    ASSERT_EQ(cbm_go_stage_cross_metadata(r, reg, NULL, NULL, 0, NULL, &staged),
              CBM_GO_RESOLVE_COMPLETE);
    ASSERT_EQ(r->resolved_calls.count, prior);
    r->resolved_calls = staged;

    const CBMResolvedCall *a_semantic = NULL;
    const CBMResolvedCall *b_semantic = NULL;
    int promoted_render_semantics = 0;
    int zero_span_hijackers = 0;
    for (int i = 0; i < r->resolved_calls.count; i++) {
        const CBMResolvedCall *rc = &r->resolved_calls.items[i];
        if (!rc->strategy || strcmp(rc->strategy, "lsp_strategy_cross_file") != 0 ||
            rc->kind != CBM_RESOLVED_INVOCATION || !rc->caller_qn ||
            !strstr(rc->caller_qn, "run") || !rc->callee_qn || !strstr(rc->callee_qn, ".Render")) {
            continue;
        }
        promoted_render_semantics++;
        if (rc->site_end_byte <= rc->site_start_byte)
            zero_span_hijackers++;
        if (strcmp(rc->callee_qn, a_unresolved_qn) == 0 && rc->site_start_byte == a_start &&
            rc->site_end_byte == a_end) {
            a_semantic = rc;
        }
        if (strcmp(rc->callee_qn, b_unresolved_qn) == 0 && rc->site_start_byte == b_start &&
            rc->site_end_byte == b_end) {
            b_semantic = rc;
        }
    }

    if (promoted_render_semantics != 2) {
        printf("  fast-cross Render diagnostics (%d records):\n", r->resolved_calls.count);
        for (int i = 0; i < r->resolved_calls.count; i++) {
            const CBMResolvedCall *rc = &r->resolved_calls.items[i];
            printf("    %s -> %s [%s reason=%s site=%u:%u]\n",
                   rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)", rc->strategy ? rc->strategy : "(null)",
                   rc->reason ? rc->reason : "(null)", rc->site_start_byte, rc->site_end_byte);
        }
    }

    ASSERT_EQ(promoted_render_semantics, 2);
    ASSERT_EQ(zero_span_hijackers, 0);
    ASSERT_NOT_NULL(a_semantic);
    ASSERT_NOT_NULL(b_semantic);
    ASSERT_TRUE(a_semantic != b_semantic);
    ASSERT_NEQ(a_semantic->site_start_byte, b_semantic->site_start_byte);

    const CBMResolvedCall *a_joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, a_call, false);
    const CBMResolvedCall *b_joined =
        cbm_pipeline_find_lsp_resolution(&r->resolved_calls, b_call, false);
    ASSERT_NOT_NULL(a_joined);
    ASSERT_NOT_NULL(b_joined);
    ASSERT_STR_EQ(a_joined->callee_qn, a_unresolved_qn);
    ASSERT_STR_EQ(b_joined->callee_qn, b_unresolved_qn);
    ASSERT_EQ(a_joined->site_start_byte, a_start);
    ASSERT_EQ(a_joined->site_end_byte, a_end);
    ASSERT_EQ(b_joined->site_start_byte, b_start);
    ASSERT_EQ(b_joined->site_end_byte, b_end);

    cbm_free_result(r);
    PASS();
}

TEST(golsp_crossfile_method_dispatch) {
    const char *source = "package main\n\n"
                         "import \"myapp/db\"\n\n"
                         "func doQuery() {\n"
                         "\tconn := db.Connect(\"localhost\")\n"
                         "\tconn.Query(\"SELECT 1\")\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.doQuery",
         .short_name = "doQuery",
         .label = "Function",
         .def_module_qn = "test.main"},
        {.qualified_name = "myapp/db.Connect",
         .short_name = "Connect",
         .label = "Function",
         .def_module_qn = "myapp/db",
         .return_types = "*Conn"},
        {.qualified_name = "myapp/db.Conn",
         .short_name = "Conn",
         .label = "Type",
         .def_module_qn = "myapp/db"},
        {.qualified_name = "myapp/db.Conn.Query",
         .short_name = "Query",
         .label = "Method",
         .def_module_qn = "myapp/db",
         .receiver_type = "myapp/db.Conn"},
    };
    const char *imp_names[] = {"db"};
    const char *imp_qns[] = {"myapp/db"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 4, imp_names,
                         imp_qns, 1, NULL, &out);

    ASSERT_GTE(find_resolved_arr(&out, "doQuery", "Connect"), 0);
    int idx = find_resolved_arr(&out, "doQuery", "Query");
    ASSERT_GTE(idx, 0);
    ASSERT_STR_EQ(out.items[idx].strategy, "lsp_type_dispatch");

    cbm_arena_destroy(&arena);
    PASS();
}

/* As in Go, a local variable hides the import of its name, here `time`. */
TEST(golsp_crossfile_variable_hides_import) {
    const char *source =
        "package main\n\n"
        "import (\n\t\"myapp/clock\"\n\t\"time\"\n)\n\n"
        "func byParam(time clock.Clock) { time.Parse(\"a\") }\n"
        "func byResult() { time, err := clock.Make(); _ = err; time.Parse(\"a\") }\n"
        "func byValue(time clock.Clock) { keep(time.Parse) }\n"
        "func byImport() { time.Parse(\"a\") }\n"
        "func inDeclaration() { clock, err := clock.Make(); _ = err; clock.Parse(\"a\") }\n"
        "func inVar() { var clock = clock.One(); clock.Parse(\"a\") }\n"
        "func inIf() { if clock := clock.One(); true { clock.Parse(\"a\") } }\n"
        "func inRange() { for _, clock := range clock.All() { clock.Parse(\"a\") } }\n"
        "func afterBlock(c clock.Clock) { { time := c; _ = time }; time.Parse(\"a\") }\n"
        "func inCase(c clock.Clock, n int) {\n\tswitch n {\n"
        "\tcase 1:\n\t\ttime := c\n\t\ttime.Parse(\"a\")\n\t}\n}\n"
        "func nextCase(c clock.Clock, n int) {\n\tswitch n {\n"
        "\tcase 1:\n\t\ttime := c\n\t\t_ = time\n\tcase 2:\n\t\ttime.Parse(\"a\")\n\t}\n}\n"
        "func nextDefault(c clock.Clock, n int) {\n\tswitch n {\n"
        "\tcase 1:\n\t\ttime := c\n\t\t_ = time\n\tdefault:\n\t\ttime.Parse(\"a\")\n\t}\n}\n"
        "func afterDefault(c clock.Clock, n int) {\n\tswitch n {\n"
        "\tdefault:\n\t\ttime := c\n\t\t_ = time\n\tcase 2:\n\t\ttime.Parse(\"a\")\n\t}\n}\n"
        "func fallsThrough(c clock.Clock, n int) {\n\tswitch n {\n"
        "\tcase 1:\n\t\ttime := c\n\t\t_ = time\n\t\tfallthrough\n"
        "\tcase 2:\n\t\ttime.Parse(\"a\")\n\t}\n}\n"
        "func inHead(c clock.Clock) {\n\tswitch time := c; {\n"
        "\tcase true:\n\t\ttime.Parse(\"a\")\n\t}\n}\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "myapp/clock.Clock",
         .short_name = "Clock",
         .label = "Type",
         .def_module_qn = "myapp/clock"},
        {.qualified_name = "myapp/clock.Clock.Parse",
         .short_name = "Parse",
         .label = "Method",
         .def_module_qn = "myapp/clock",
         .receiver_type = "myapp/clock.Clock"},
        {.qualified_name = "myapp/clock.Make",
         .short_name = "Make",
         .label = "Function",
         .def_module_qn = "myapp/clock",
         .return_types = "Clock|error"},
        {.qualified_name = "myapp/clock.One",
         .short_name = "One",
         .label = "Function",
         .def_module_qn = "myapp/clock",
         .return_types = "Clock"},
        {.qualified_name = "myapp/clock.All",
         .short_name = "All",
         .label = "Function",
         .def_module_qn = "myapp/clock",
         .return_types = "[]Clock"},
        {.qualified_name = "time.Parse",
         .short_name = "Parse",
         .label = "Function",
         .def_module_qn = "time"},
    };
    const char *imp_names[] = {"clock", "time"};
    const char *imp_qns[] = {"myapp/clock", "time"};
    static const char *const right[][3] = {
        {"byParam", "Parse", "myapp/clock.Clock.Parse"},
        {"byResult", "Parse", "myapp/clock.Clock.Parse"},
        {"byValue", "Parse", "myapp/clock.Clock.Parse"},
        {"byImport", "Parse", "time.Parse"},
        {"afterBlock", "Parse", "time.Parse"},
        {"inCase", "Parse", "myapp/clock.Clock.Parse"},
        {"nextCase", "Parse", "time.Parse"},
        {"nextDefault", "Parse", "time.Parse"},
        {"afterDefault", "Parse", "time.Parse"},
        {"fallsThrough", "Parse", "time.Parse"},
        {"inHead", "Parse", "myapp/clock.Clock.Parse"},
        {"inDeclaration", "Make", "myapp/clock.Make"},
        {"inDeclaration", "Parse", "myapp/clock.Clock.Parse"},
        {"inVar", "One", "myapp/clock.One"},
        {"inVar", "Parse", "myapp/clock.Clock.Parse"},
        {"inIf", "One", "myapp/clock.One"},
        {"inIf", "Parse", "myapp/clock.Clock.Parse"},
        {"inRange", "All", "myapp/clock.All"},
        {"inRange", "Parse", "myapp/clock.Clock.Parse"},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};
    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 6, imp_names,
                         imp_qns, 2, NULL, &out);
    int wrong = 0;
    for (size_t i = 0; i < sizeof(right) / sizeof(right[0]); i++) {
        int idx = find_resolved_arr(&out, right[i][0], right[i][1]);
        if (idx < 0 || strcmp(out.items[idx].callee_qn, right[i][2]) != 0) {
            printf("  %s: %s, expected %s\n", right[i][0],
                   idx < 0 ? "nothing" : out.items[idx].callee_qn, right[i][2]);
            wrong++;
        }
    }
    cbm_arena_destroy(&arena);
    ASSERT_EQ(wrong, 0);
    PASS();
}

TEST(golsp_crossfile_return_type_chain) {
    const char *source = "package main\n\n"
                         "import \"myapp/repo\"\n\n"
                         "func showUser() {\n"
                         "\tuser := repo.GetUser(1)\n"
                         "\tuser.Name()\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.showUser",
         .short_name = "showUser",
         .label = "Function",
         .def_module_qn = "test.main"},
        {.qualified_name = "myapp/repo.GetUser",
         .short_name = "GetUser",
         .label = "Function",
         .def_module_qn = "myapp/repo",
         .return_types = "*User"},
        {.qualified_name = "myapp/repo.User",
         .short_name = "User",
         .label = "Type",
         .def_module_qn = "myapp/repo"},
        {.qualified_name = "myapp/repo.User.Name",
         .short_name = "Name",
         .label = "Method",
         .def_module_qn = "myapp/repo",
         .receiver_type = "myapp/repo.User"},
    };
    const char *imp_names[] = {"repo"};
    const char *imp_qns[] = {"myapp/repo"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 4, imp_names,
                         imp_qns, 1, NULL, &out);

    ASSERT_GTE(find_resolved_arr(&out, "showUser", "Name"), 0);
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_crossfile_interface_dispatch) {
    const char *source = "package main\n\n"
                         "import \"myapp/svc\"\n\n"
                         "func handler(b svc.Binder) {\n\tb.Bind(\"data\")\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.handler",
         .short_name = "handler",
         .label = "Function",
         .def_module_qn = "test.main"},
        {.qualified_name = "myapp/svc.Binder",
         .short_name = "Binder",
         .label = "Interface",
         .def_module_qn = "myapp/svc",
         .is_interface = true},
        {.qualified_name = "myapp/svc.DefaultBinder",
         .short_name = "DefaultBinder",
         .label = "Type",
         .def_module_qn = "myapp/svc"},
        {.qualified_name = "myapp/svc.DefaultBinder.Bind",
         .short_name = "Bind",
         .label = "Method",
         .def_module_qn = "myapp/svc",
         .receiver_type = "myapp/svc.DefaultBinder"},
    };
    const char *imp_names[] = {"svc"};
    const char *imp_qns[] = {"myapp/svc"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 4, imp_names,
                         imp_qns, 1, NULL, &out);

    int idx = find_resolved_arr_confident(&out, "handler", "Bind");
    ASSERT_GTE(idx, 0);
    const char *s = out.items[idx].strategy;
    ASSERT_STR_EQ(s, "lsp_interface_dispatch");

    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_crossfile_interface_field_chain) {
    const char *source = "package main\n\n"
                         "import \"myapp/echo\"\n\n"
                         "type Context struct {\n\techo *echo.Echo\n}\n\n"
                         "func (c *Context) process() {\n\tc.echo.Binder.Bind(\"hello\")\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.Context",
         .short_name = "Context",
         .label = "Type",
         .def_module_qn = "test.main"},
        {.qualified_name = "test.main.Context.process",
         .short_name = "process",
         .label = "Method",
         .def_module_qn = "test.main",
         .receiver_type = "test.main.Context"},
        {.qualified_name = "myapp/echo.Echo",
         .short_name = "Echo",
         .label = "Type",
         .def_module_qn = "myapp/echo",
         .field_defs = "Binder:Binder"},
        {.qualified_name = "myapp/echo.Binder",
         .short_name = "Binder",
         .label = "Interface",
         .def_module_qn = "myapp/echo",
         .is_interface = true},
        {.qualified_name = "myapp/echo.DefaultBinder",
         .short_name = "DefaultBinder",
         .label = "Type",
         .def_module_qn = "myapp/echo"},
        {.qualified_name = "myapp/echo.DefaultBinder.Bind",
         .short_name = "Bind",
         .label = "Method",
         .def_module_qn = "myapp/echo",
         .receiver_type = "myapp/echo.DefaultBinder"},
    };
    const char *imp_names[] = {"echo"};
    const char *imp_qns[] = {"myapp/echo"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 6, imp_names,
                         imp_qns, 1, NULL, &out);

    int idx = find_resolved_arr_confident(&out, "process", "Bind");
    ASSERT_GTE(idx, 0);
    ASSERT_TRUE(out.items[idx].confidence >= 0.8f);

    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_crossfile_map_index) {
    const char *source = "package main\n\n"
                         "import \"myapp/echo\"\n\n"
                         "func dispatch(vhosts map[string]*echo.Echo, host string) {\n"
                         "\tif vh, ok := vhosts[host]; ok {\n"
                         "\t\tvh.ServeHTTP(nil, nil)\n\t}\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.dispatch",
         .short_name = "dispatch",
         .label = "Function",
         .def_module_qn = "test.main"},
        {.qualified_name = "myapp/echo.Echo",
         .short_name = "Echo",
         .label = "Type",
         .def_module_qn = "myapp/echo"},
        {.qualified_name = "myapp/echo.Echo.ServeHTTP",
         .short_name = "ServeHTTP",
         .label = "Method",
         .def_module_qn = "myapp/echo",
         .receiver_type = "myapp/echo.Echo"},
    };
    const char *imp_names[] = {"echo"};
    const char *imp_qns[] = {"myapp/echo"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 3, imp_names,
                         imp_qns, 1, NULL, &out);

    int idx = find_resolved_arr_confident(&out, "dispatch", "ServeHTTP");
    ASSERT_GTE(idx, 0);
    ASSERT_STR_EQ(out.items[idx].strategy, "lsp_type_dispatch");

    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_crossfile_stdlib_interface) {
    const char *source = "package main\n\n"
                         "import \"context\"\n\n"
                         "func process(ctx context.Context) {\n"
                         "\t<-ctx.Done()\n\tctx.Err()\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.process",
         .short_name = "process",
         .label = "Function",
         .def_module_qn = "test.main"},
    };
    const char *imp_names[] = {"context"};
    const char *imp_qns[] = {"context"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 1, imp_names,
                         imp_qns, 1, NULL, &out);

    ASSERT_GTE(find_resolved_arr_confident(&out, "process", "Done"), 0);
    ASSERT_GTE(find_resolved_arr_confident(&out, "process", "Err"), 0);

    cbm_arena_destroy(&arena);
    PASS();
}

/* Cross-package receiver-method resolution when struct field type texts are
 * written through import aliases. parse_field_defs_into_type qualifies the
 * text with the defining module ("Svc:svc.Svc" in module test.main becomes
 * "test.main.svc.Svc") — a QN that exists nowhere in the project-wide
 * registry, so the dispatch must re-qualify the alias segment through the
 * calling file's import map and land on the real receiver type. Mirrors a
 * common cross-module shape: a service struct field typed from an sdk module
 * and an interface-typed client field from an api module. */
TEST(golsp_crossfile_aliased_field_requal) {
    const char *source = "package main\n\n"
                         "func callSvc(h *Handler) error {\n"
                         "\th.Svc.Ping()\n\treturn nil\n}\n\n"
                         "func callPb(h *Holder) error {\n"
                         "\th.C.Ping()\n\treturn nil\n}\n";

    CBMLSPDef defs[] = {
        /* myapp/svc — concrete service struct */
        {.qualified_name = "myapp/svc.Svc",
         .short_name = "Svc",
         .label = "Struct",
         .def_module_qn = "myapp/svc"},
        /* test.main — receiver structs; field texts use import aliases, the
         * trigger for the wrong qualification */
        {.qualified_name = "test.main.Handler",
         .short_name = "Handler",
         .label = "Struct",
         .def_module_qn = "test.main",
         .field_defs = "Svc:svc.Svc"},
        {.qualified_name = "test.main.Holder",
         .short_name = "Holder",
         .label = "Struct",
         .def_module_qn = "test.main",
         .field_defs = "C:pb.Client"},
        /* myapp/pb — client interface */
        {.qualified_name = "myapp/pb.Client",
         .short_name = "Client",
         .label = "Interface",
         .def_module_qn = "myapp/pb",
         .is_interface = true,
         .method_names_str = "Ping"},
        /* methods, after their receiver types (extraction order) */
        {.qualified_name = "myapp/svc.Svc.Ping",
         .short_name = "Ping",
         .label = "Method",
         .def_module_qn = "myapp/svc",
         .receiver_type = "myapp/svc.Svc",
         .return_types = "error"},
        {.qualified_name = "myapp/pb.Client.Ping",
         .short_name = "Ping",
         .label = "Method",
         .def_module_qn = "myapp/pb",
         .receiver_type = "myapp/pb.Client",
         .return_types = "error"},
    };
    const char *imp_names[] = {"svc", "pb"};
    const char *imp_qns[] = {"myapp/svc", "myapp/pb"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    CBMTypeRegistry *reg = cbm_go_build_cross_registry(&arena, defs, 6);
    ASSERT_NOT_NULL(reg);

    cbm_run_go_lsp_cross_with_registry(&arena, source, (int)strlen(source), "test.main", NULL, reg,
                                       imp_names, imp_qns, 2, NULL, &out);

    int svc_idx = find_resolved_arr_confident(&out, "callSvc", "Svc.Ping");
    if (svc_idx < 0) {
        printf("  cross-registry diagnostics (%d records):\n", out.count);
        for (int i = 0; i < out.count; i++) {
            const CBMResolvedCall *rc = &out.items[i];
            printf("    %s -> %s [%s %.2f]\n", rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)",
                   rc->strategy ? rc->strategy : "(null)", rc->confidence);
        }
    }
    ASSERT_GTE(svc_idx, 0);
    ASSERT_STR_EQ(out.items[svc_idx].callee_qn, "myapp/svc.Svc.Ping");
    ASSERT_STR_EQ(out.items[svc_idx].strategy, "lsp_type_dispatch");
    ASSERT_TRUE(out.items[svc_idx].confidence >= 0.9f);

    int pb_idx = find_resolved_arr_confident(&out, "callPb", "Client.Ping");
    ASSERT_GTE(pb_idx, 0);
    ASSERT_STR_EQ(out.items[pb_idx].callee_qn, "myapp/pb.Client.Ping");
    ASSERT_TRUE(strcmp(out.items[pb_idx].strategy, "lsp_interface_dispatch") == 0 ||
                strcmp(out.items[pb_idx].strategy, "lsp_type_dispatch") == 0);
    ASSERT_TRUE(out.items[pb_idx].confidence >= 0.8f);

    cbm_arena_destroy(&arena);
    PASS();
}

/* #2033: an identity alias declared in another file of the same package.
 * `type FeatureSet = bitmap` lives in one file, `bitmap.Set` in a second, the
 * call `reqs.Set` in a third, so none of it is in the calling file's AST and
 * only the defs can carry the alias. A defined type (`type Defined bitmap`)
 * must not inherit bitmap's methods. The decoy `other.Set` keeps a name-only
 * match from passing. Both cross-file registries are checked: the per-file
 * one and the prebuilt one shared by the parallel resolve. */
static CBMLSPDef go_crossfile_alias_defs[] = {
    {.qualified_name = "test.main.bitmap",
     .short_name = "bitmap",
     .label = "Class",
     .def_module_qn = "test.main"},
    {.qualified_name = "test.main.bitmap.Set",
     .short_name = "Set",
     .label = "Method",
     .def_module_qn = "test.main",
     .receiver_type = "test.main.bitmap"},
    {.qualified_name = "test.main.FeatureSet",
     .short_name = "FeatureSet",
     .label = "Type",
     .def_module_qn = "test.main",
     .alias_target = "bitmap"},
    {.qualified_name = "test.main.Defined",
     .short_name = "Defined",
     .label = "Class",
     .def_module_qn = "test.main"},
    {.qualified_name = "test.main.Framework",
     .short_name = "Framework",
     .label = "Struct",
     .def_module_qn = "test.main"},
    {.qualified_name = "test.main.Framework.NewFeatureSet",
     .short_name = "NewFeatureSet",
     .label = "Method",
     .def_module_qn = "test.main",
     .receiver_type = "test.main.Framework",
     .return_types = "FeatureSet"},
    {.qualified_name = "test.main.Framework.NewDefined",
     .short_name = "NewDefined",
     .label = "Method",
     .def_module_qn = "test.main",
     .receiver_type = "test.main.Framework",
     .return_types = "Defined"},
    {.qualified_name = "test.main.other",
     .short_name = "other",
     .label = "Struct",
     .def_module_qn = "test.main"},
    {.qualified_name = "test.main.other.Set",
     .short_name = "Set",
     .label = "Method",
     .def_module_qn = "test.main",
     .receiver_type = "test.main.other"},
};

static const char *go_crossfile_alias_source = "package main\n\n"
                                               "func useAlias(f *Framework) {\n"
                                               "\treqs := f.NewFeatureSet()\n"
                                               "\treqs.Set(3)\n}\n\n"
                                               "func useDefined(f *Framework) {\n"
                                               "\td := f.NewDefined()\n"
                                               "\td.Set(3)\n}\n";

static int go_crossfile_alias_check(const CBMResolvedCallArray *out) {
    int idx = find_resolved_arr_confident(out, "useAlias", ".Set");
    if (idx < 0 || strcmp(out->items[idx].callee_qn, "test.main.bitmap.Set") != 0) {
        printf("  resolved calls (%d):\n", out->count);
        for (int i = 0; i < out->count; i++) {
            const CBMResolvedCall *rc = &out->items[i];
            printf("    %s -> %s [%s %.2f]\n", rc->caller_qn ? rc->caller_qn : "(null)",
                   rc->callee_qn ? rc->callee_qn : "(null)", rc->strategy ? rc->strategy : "(null)",
                   rc->confidence);
        }
    }
    ASSERT_GTE(idx, 0);
    ASSERT_STR_EQ(out->items[idx].callee_qn, "test.main.bitmap.Set");
    /* Reached through alias_of, so the emitter reports it the way it reports
     * a same-file alias today (lsp_embed_dispatch): typed, not a name guess. */
    ASSERT_TRUE(strncmp(out->items[idx].strategy, "lsp_", 4) == 0);
    ASSERT_TRUE(strcmp(out->items[idx].strategy, "lsp_unresolved") != 0);
    ASSERT_TRUE(out->items[idx].confidence >= 0.9f);
    /* A defined type has its own (empty) method set. */
    ASSERT_EQ(find_resolved_arr_confident(out, "useDefined", "bitmap.Set"), -1);
    return 0;
}

TEST(golsp_crossfile_type_alias_method) {
    int n = (int)(sizeof(go_crossfile_alias_defs) / sizeof(go_crossfile_alias_defs[0]));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, go_crossfile_alias_source, (int)strlen(go_crossfile_alias_source),
                         "test.main", NULL, go_crossfile_alias_defs, n, NULL, NULL, 0, NULL, &out);
    if (go_crossfile_alias_check(&out) != 0) {
        cbm_arena_destroy(&arena);
        return 1;
    }

    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_crossfile_type_alias_method_prebuilt) {
    int n = (int)(sizeof(go_crossfile_alias_defs) / sizeof(go_crossfile_alias_defs[0]));
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    CBMTypeRegistry *reg = cbm_go_build_cross_registry(&arena, go_crossfile_alias_defs, n);
    ASSERT_NOT_NULL(reg);
    cbm_run_go_lsp_cross_with_registry(&arena, go_crossfile_alias_source,
                                       (int)strlen(go_crossfile_alias_source), "test.main", NULL,
                                       reg, NULL, NULL, 0, NULL, &out);
    if (go_crossfile_alias_check(&out) != 0) {
        cbm_arena_destroy(&arena);
        return 1;
    }

    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_crossfile_local_interface_single_impl) {
    const char *source =
        "package main\n\n"
        "import \"myapp/svc\"\n\n"
        "func process(s svc.Store) {\n\ts.Get(\"key\")\n\ts.Put(\"key\", \"val\")\n}\n";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.process",
         .short_name = "process",
         .label = "Function",
         .def_module_qn = "test.main"},
        {.qualified_name = "myapp/svc.Store",
         .short_name = "Store",
         .label = "Interface",
         .def_module_qn = "myapp/svc",
         .is_interface = true,
         .method_names_str = "Get|Put"},
        {.qualified_name = "myapp/svc.RedisStore",
         .short_name = "RedisStore",
         .label = "Class",
         .def_module_qn = "myapp/svc"},
        {.qualified_name = "myapp/svc.RedisStore.Get",
         .short_name = "Get",
         .label = "Method",
         .def_module_qn = "myapp/svc",
         .receiver_type = "myapp/svc.RedisStore"},
        {.qualified_name = "myapp/svc.RedisStore.Put",
         .short_name = "Put",
         .label = "Method",
         .def_module_qn = "myapp/svc",
         .receiver_type = "myapp/svc.RedisStore"},
    };
    const char *imp_names[] = {"svc"};
    const char *imp_qns[] = {"myapp/svc"};

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};

    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.main", NULL, defs, 5, imp_names,
                         imp_qns, 1, NULL, &out);

    int idxGet = find_resolved_arr_confident(&out, "process", "Get");
    ASSERT_GTE(idxGet, 0);
    ASSERT_STR_EQ(out.items[idxGet].strategy, "lsp_interface_dispatch");
    ASSERT_STR_EQ(out.items[idxGet].callee_qn, "myapp/svc.Store.Get");

    int idxPut = find_resolved_arr_confident(&out, "process", "Put");
    ASSERT_GTE(idxPut, 0);
    ASSERT_STR_EQ(out.items[idxPut].strategy, "lsp_interface_dispatch");

    cbm_arena_destroy(&arena);
    PASS();
}

/* ── Go init(): per-file caller QN (#1910) ──────────────────────── */

/* Every init() of a package is its own node, pkg.init#<file>:<N>
 * (cbm_go_init_qn). The LSP's enclosing-function QN must be exactly that QN:
 * the pipeline joins LSP rows to textual calls by caller QN, so a flat
 * pkg.init loses every LSP resolution inside an init body. Two inits in one
 * file pin the ordinal; the method name exists on both types, so only the
 * typed receiver tells the targets apart. */
TEST(golsp_init_caller_qn_matches_def) {
    const char *source = "package main\n\n"
                         "type Codec struct{}\n\n"
                         "func (c *Codec) register() {}\n\n"
                         "type Store struct{}\n\n"
                         "func (s *Store) register() {}\n\n"
                         "func init() {\n\tc := &Codec{}\n\tc.register()\n}\n\n"
                         "func init() {\n\ts := &Store{}\n\ts.register()\n}\n";
    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);
    const char *init1 = NULL;
    const char *init2 = NULL;
    for (int i = 0; i < r->defs.count; i++) {
        const CBMDefinition *d = &r->defs.items[i];
        if (d->name && strcmp(d->name, "init") == 0) {
            if (!init1) {
                init1 = d->qualified_name;
            } else {
                init2 = d->qualified_name;
            }
        }
    }
    ASSERT_NOT_NULL(init1);
    ASSERT_NOT_NULL(init2);
    ASSERT_NOT_NULL(strstr(init1, ".init#main.go:1"));
    ASSERT_NOT_NULL(strstr(init2, ".init#main.go:2"));

    int a = require_resolved(r, "init", "Codec.register");
    ASSERT_GTE(a, 0);
    ASSERT_STR_EQ(r->resolved_calls.items[a].caller_qn, init1);
    int b = require_resolved(r, "init", "Store.register");
    ASSERT_GTE(b, 0);
    ASSERT_STR_EQ(r->resolved_calls.items[b].caller_qn, init2);

    /* The join itself: each textual register() call (raw callee text
     * "c.register" / "s.register") finds its own init's row. */
    int joined = 0;
    for (int i = 0; i < r->calls.count; i++) {
        const CBMCall *c = &r->calls.items[i];
        if (!c->callee_name || !strstr(c->callee_name, ".register")) {
            continue;
        }
        const CBMResolvedCall *rc = cbm_pipeline_find_lsp_resolution(&r->resolved_calls, c, false);
        ASSERT_NOT_NULL(rc);
        ASSERT_STR_EQ(rc->caller_qn, c->enclosing_func_qn);
        ASSERT_NOT_NULL(
            strstr(rc->callee_qn, strcmp(c->enclosing_func_qn, init1) == 0 ? "Codec" : "Store"));
        joined++;
    }
    ASSERT_EQ(joined, 2);
    cbm_free_result(r);
    PASS();
}

/* Cross-file twin: both cross entry points (per-file defs, and the shared
 * Tier-2 registry the pipeline uses) name the init caller from rel_path. */
TEST(golsp_crossfile_init_caller_qn_per_file) {
    const char *source = "package reg\n\n"
                         "func init() {\n\tc := NewCodec()\n\tc.Register()\n}\n\n"
                         "func init() {\n\ts := NewStore()\n\ts.Register()\n}\n";
    CBMLSPDef defs[] = {
        {.qualified_name = "test.reg.NewCodec",
         .short_name = "NewCodec",
         .label = "Function",
         .def_module_qn = "test.reg",
         .return_types = "*Codec"},
        {.qualified_name = "test.reg.Codec",
         .short_name = "Codec",
         .label = "Class",
         .def_module_qn = "test.reg"},
        {.qualified_name = "test.reg.Codec.Register",
         .short_name = "Register",
         .label = "Method",
         .def_module_qn = "test.reg",
         .receiver_type = "test.reg.Codec"},
        {.qualified_name = "test.reg.NewStore",
         .short_name = "NewStore",
         .label = "Function",
         .def_module_qn = "test.reg",
         .return_types = "*Store"},
        {.qualified_name = "test.reg.Store",
         .short_name = "Store",
         .label = "Class",
         .def_module_qn = "test.reg"},
        {.qualified_name = "test.reg.Store.Register",
         .short_name = "Register",
         .label = "Method",
         .def_module_qn = "test.reg",
         .receiver_type = "test.reg.Store"},
    };

    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCallArray out = {0};
    cbm_run_go_lsp_cross(&arena, source, (int)strlen(source), "test.reg", "reg/b.go", defs, 6, NULL,
                         NULL, 0, NULL, &out);
    int c1 = find_resolved_arr_confident(&out, "init", "Codec.Register");
    ASSERT_GTE(c1, 0);
    ASSERT_STR_EQ(out.items[c1].caller_qn, "test.reg.init#b.go:1");
    int s1 = find_resolved_arr_confident(&out, "init", "Store.Register");
    ASSERT_GTE(s1, 0);
    ASSERT_STR_EQ(out.items[s1].caller_qn, "test.reg.init#b.go:2");

    CBMResolvedCallArray shared_out = {0};
    CBMTypeRegistry *reg = cbm_go_build_cross_registry(&arena, defs, 6);
    ASSERT_NOT_NULL(reg);
    cbm_run_go_lsp_cross_with_registry(&arena, source, (int)strlen(source), "test.reg", "reg/b.go",
                                       reg, NULL, NULL, 0, NULL, &shared_out);
    int c2 = find_resolved_arr_confident(&shared_out, "init", "Codec.Register");
    ASSERT_GTE(c2, 0);
    ASSERT_STR_EQ(shared_out.items[c2].caller_qn, "test.reg.init#b.go:1");
    int s2 = find_resolved_arr_confident(&shared_out, "init", "Store.Register");
    ASSERT_GTE(s2, 0);
    ASSERT_STR_EQ(shared_out.items[s2].caller_qn, "test.reg.init#b.go:2");

    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_rust_walk_stages_results_until_complete) {
    static const char source[] = "package app\nfunc Run() { Other() }\n";
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry registry;
    cbm_registry_init(&registry, &arena);
    CBMResolvedCall existing = {.callee_qn = "prior.Callee"};
    CBMResolvedCallArray output = {.items = &existing, .count = 1, .cap = 1};
    _Atomic int cancelled = 1;

    CBMGoResolveStatus status = cbm_run_go_lsp_cross_with_registry_status(
        &arena, source, (int)sizeof(source) - 1, "test.app", "app.go", &registry,
        NULL, NULL, 0, NULL, &output, &cancelled);
    ASSERT_EQ(status, CBM_GO_RESOLVE_CANCELLED);
    ASSERT_EQ(output.count, 1);
    ASSERT_TRUE(output.items == &existing);

    atomic_store(&cancelled, 0);
    status = cbm_run_go_lsp_cross_with_registry_status(
        &arena, NULL, 0, "test.app", "app.go", &registry, NULL, NULL, 0, NULL,
        &output, &cancelled);
    ASSERT_EQ(status, CBM_GO_RESOLVE_UNAVAILABLE);
    ASSERT_EQ(output.count, 1);
    ASSERT_TRUE(output.items == &existing);

    CBMArena exhausted = {0};
    status = cbm_run_go_lsp_cross_with_registry_status(
        &exhausted, source, (int)sizeof(source) - 1, "test.app", "app.go", &registry,
        NULL, NULL, 0, NULL, &output, &cancelled);
    ASSERT_EQ(status, CBM_GO_RESOLVE_FAILED);
    ASSERT_EQ(output.count, 1);
    ASSERT_TRUE(output.items == &existing);

    status = cbm_run_go_lsp_cross_with_registry_status(
        &arena, source, (int)sizeof(source) - 1, "test.app", "app.go", &registry,
        NULL, NULL, 0, NULL, &output, &cancelled);
    ASSERT_EQ(status, CBM_GO_RESOLVE_COMPLETE);
    ASSERT_EQ(output.count, 2);
    ASSERT_STR_EQ(output.items[0].callee_qn, "prior.Callee");
    ASSERT_STR_EQ(output.items[1].callee_qn, "Other");
    ASSERT_STR_EQ(output.items[1].reason, "function_not_in_registry");
    cbm_arena_destroy(&arena);
    PASS();
}

/* The left-associative chain puts Deep() past the default depth limit of 512. */
TEST(golsp_depth_limit_skips_only_deep_subtree) {
    const int terms = 2000;
    size_t size = (size_t)terms * 4 + 512;
    char *source = malloc(size);
    ASSERT_NOT_NULL(source);
    char *p = source;
    p += snprintf(p, size,
                  "package main\n\n"
                  "type Database struct{}\n\n"
                  "func (d *Database) Query() int { return 1 }\n\n"
                  "func doWork(db *Database, a int) int {\n\tdb.Query()\n\tx := Deep()");
    for (int i = 1; i < terms; i++) {
        memcpy(p, " + a", 4);
        p += 4;
    }
    snprintf(p, size - (size_t)(p - source), "\n\tdb.Query()\n\treturn x\n}\n");

    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_FALSE(r->lsp_skipped);
    ASSERT_EQ(count_resolved(r, "doWork", "Query"), 2);
    ASSERT_EQ(find_resolved(r, "doWork", "Deep"), -1);

    CBMLSPDef defs[] = {
        {.qualified_name = "test.main.Database",
         .short_name = "Database",
         .label = "Struct",
         .def_module_qn = "test.main",
         .lang = CBM_LANG_GO},
        {.qualified_name = "test.main.Database.Query",
         .short_name = "Query",
         .label = "Method",
         .def_module_qn = "test.main",
         .receiver_type = "test.main.Database",
         .return_types = "int",
         .lang = CBM_LANG_GO},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMTypeRegistry *registry = cbm_go_build_cross_registry(&arena, defs, 2);
    ASSERT_NOT_NULL(registry);
    int source_len = (int)strlen(source);
    for (int shared = 0; shared <= 1; shared++) {
        CBMResolvedCallArray out = {0};
        CBMGoResolveStatus status =
            shared ? cbm_run_go_lsp_cross_with_registry_status(
                         &arena, source, source_len, "test.main", "main.go", registry, NULL, NULL,
                         0, r->cached_tree, &out, NULL)
                   : cbm_run_go_lsp_cross_status(&arena, source, source_len, "test.main", "main.go",
                                                defs, 2, NULL, NULL, 0, NULL, &out, NULL);
        ASSERT_EQ(status, CBM_GO_RESOLVE_COMPLETE);
        ASSERT_EQ(out.count, 2);
        static const char call[] = "db.Query()";
        const char *site = source;
        for (int i = 0; i < out.count; i++) {
            site = strstr(site, call);
            ASSERT_NOT_NULL(site);
            const CBMResolvedCall *row = &out.items[i];
            ASSERT_STR_EQ(row->caller_qn, "test.main.doWork");
            ASSERT_STR_EQ(row->callee_qn, "test.main.Database.Query");
            ASSERT_STR_EQ(row->strategy, "lsp_type_dispatch");
            uint32_t start = (uint32_t)(site - source);
            ASSERT_EQ(row->site_start_byte, start);
            ASSERT_EQ(row->site_end_byte, start + sizeof(call) - 1);
            site += sizeof(call) - 1;
        }
    }
    cbm_arena_destroy(&arena);
    cbm_free_result(r);
    free(source);
    PASS();
}

/* The frozen C evaluator at 8bdd8fc2 typed both chains. The retained Rust
 * evaluator keeps its depth cap; the following shallow call still resolves. */
TEST(golsp_long_method_chain_typing_boundary) {
    static const char prefix[] = "package main\n"
                                 "type Builder struct{}\n"
                                 "func (b *Builder) Step() *Builder { return b }\n"
                                 "func (b *Builder) Finish() int { return 1 }\n"
                                 "func run(b *Builder) { b";
    static const char step[] = ".Step()";
    static const char suffix[] = ".Finish(); b.Finish() }\n";
    static const struct {
        int count;
        bool resolves;
    } cases[] = {{252, true}, {260, false}};
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        char source[sizeof(prefix) + 260 * (sizeof(step) - 1) + sizeof(suffix)];
        memcpy(source, prefix, sizeof(prefix) - 1);
        size_t used = sizeof(prefix) - 1;
        for (int n = 0; n < cases[i].count; n++) {
            memcpy(source + used, step, sizeof(step) - 1);
            used += sizeof(step) - 1;
        }
        memcpy(source + used, suffix, sizeof(suffix));

        CBMFileResult *r = extract_go(source);
        ASSERT_NOT_NULL(r);
        ASSERT_FALSE(r->has_error);
        ASSERT_FALSE(r->lsp_skipped);
        const char *shallow = strstr(source + used, "b.Finish()");
        ASSERT_NOT_NULL(shallow);
        uint32_t chain_start = sizeof(prefix) - 2;
        uint32_t chain_end = used + sizeof(".Finish()") - 1;
        int chain_calls = 0, unresolved_chain_calls = 0, shallow_calls = 0;
        for (int j = 0; j < r->resolved_calls.count; j++) {
            const CBMResolvedCall *row = &r->resolved_calls.items[j];
            if (!cases[i].resolves && row->kind == CBM_RESOLVED_INVOCATION &&
                row->site_start_byte == chain_start && row->site_end_byte == chain_end) {
                ASSERT_STR_EQ("lsp_unresolved", row->strategy);
                ASSERT_STR_EQ("unknown_receiver_type", row->reason);
                ASSERT_EQ(CBM_SOURCE_ORIGIN_RAW, row->source_origin);
                unresolved_chain_calls++;
            }
            if (!row->callee_qn || strcmp(row->callee_qn, "test.Builder.Finish") != 0)
                continue;
            ASSERT_STR_EQ("lsp_type_dispatch", row->strategy);
            if (row->site_start_byte == chain_start) {
                ASSERT_EQ(row->site_end_byte, chain_end);
                chain_calls++;
            } else {
                ASSERT_EQ(row->site_start_byte, (uint32_t)(shallow - source));
                ASSERT_EQ(row->site_end_byte, (uint32_t)(shallow - source) + sizeof("b.Finish()") - 1);
                shallow_calls++;
            }
        }
        cbm_free_result(r);
        ASSERT_EQ(chain_calls, cases[i].resolves ? 1 : 0);
        ASSERT_EQ(unresolved_chain_calls, cases[i].resolves ? 0 : 1);
        ASSERT_EQ(shallow_calls, 1);
    }
    PASS();
}

TEST(golsp_bridge_local_init_and_alias) {
    static const char source[] = "package main\n"
                                 "import f \"fmt\"\n"
                                 "type Widget struct{}\n"
                                 "func (w *Widget) Run() {}\n"
                                 "type Alias = Widget\n"
                                 "func identity[T any](value T) T { return value }\n"
                                 "func init() { w := &Alias{}; identity(w).Run(); f.Println(w) }\n"
                                 "func init() { w := &Widget{}; w.Run(); w.Run() }\n";
    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);
    ASSERT_FALSE(r->has_error);
    ASSERT_FALSE(r->lsp_skipped);
    ASSERT_GTE(require_resolved(r, "init#main.go:1", "Widget.Run"), 0);
    ASSERT_GTE(require_resolved(r, "init#main.go:1", "fmt.Println"), 0);
    ASSERT_EQ(count_resolved(r, "init#main.go:2", "Widget.Run"), 2);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_bridge_cross_import_order) {
    /* Cross-file input can contain duplicate alias rows. Put the second on
     * the next allocation block and check that the first still wins. */
    enum { IMPORT_COUNT = 34 };
    static const char source[] = "package main\n"
                                 "func Run() { lib.Ping(); lib.Ping(); lib.Missing() }";
    const char *names[IMPORT_COUNT];
    const char *qns[IMPORT_COUNT];
    for (int i = 0; i < IMPORT_COUNT; i++) {
        names[i] = "unused";
        qns[i] = "test.unused";
    }
    names[0] = names[IMPORT_COUNT - 1] = "lib";
    qns[0] = "test.first";
    qns[IMPORT_COUNT - 1] = "test.second";

    CBMLSPDef defs[] = {
        {.qualified_name = "test.first.Ping", .short_name = "Ping", .label = "Function",
         .def_module_qn = "test.first", .lang = CBM_LANG_GO},
        {.qualified_name = "test.second.Ping", .short_name = "Ping", .label = "Function",
         .def_module_qn = "test.second", .lang = CBM_LANG_GO},
    };
    CBMFileResult *parsed = extract_go(source);
    ASSERT_NOT_NULL(parsed);
    ASSERT_NOT_NULL(parsed->cached_tree);
    for (int use_registry = 0; use_registry <= 1; use_registry++) {
        CBMArena arena;
        cbm_arena_init(&arena);
        CBMResolvedCallArray out = {0};
        CBMGoResolveStatus status;
        if (use_registry) {
            CBMTypeRegistry *reg = cbm_go_build_cross_registry(&arena, defs, 2);
            ASSERT_NOT_NULL(reg);
            status = cbm_run_go_lsp_cross_with_registry_status(
                &arena, source, (int)sizeof(source) - 1, "test.main", "main.go", reg,
                names, qns, IMPORT_COUNT, parsed->cached_tree, &out, NULL);
        } else {
            status = cbm_run_go_lsp_cross_status(
                &arena, source, (int)sizeof(source) - 1, "test.main", "main.go", defs, 2,
                names, qns, IMPORT_COUNT, NULL, &out, NULL);
        }
        ASSERT_EQ(status, CBM_GO_RESOLVE_COMPLETE);
        ASSERT_EQ(out.count, 3);
        static const char expression[] = "lib.Ping()";
        const char *site = source;
        for (int i = 0; i < 2; i++) {
            site = strstr(site, expression);
            ASSERT_NOT_NULL(site);
            const CBMResolvedCall *row = &out.items[i];
            ASSERT_STR_EQ(row->caller_qn, "test.main.Run");
            ASSERT_STR_EQ(row->callee_qn, "test.first.Ping");
            ASSERT_STR_EQ(row->strategy, "lsp_direct");
            ASSERT_TRUE(row->confidence == 0.95f);
            ASSERT_EQ(row->kind, CBM_RESOLVED_INVOCATION);
            ASSERT_EQ(row->source_origin, CBM_SOURCE_ORIGIN_RAW);
            uint32_t start = (uint32_t)(site - source);
            ASSERT_EQ(row->site_start_byte, start);
            ASSERT_EQ(row->site_end_byte, start + sizeof(expression) - 1);
            site += sizeof(expression) - 1;
        }
        ASSERT_STR_EQ(out.items[2].strategy, "lsp_unresolved");
        ASSERT_STR_EQ(out.items[2].reason, "symbol_not_in_registry");
        cbm_arena_destroy(&arena);
    }
    cbm_free_result(parsed);
    PASS();
}

TEST(golsp_bridge_metadata_site_order) {
    static const char source[] = "package main\nfunc Run() { Ping(); Ping() }\n";
    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);
    char *target = cbm_arena_sprintf(&r->arena, "%s.Ping", r->module_qn);
    ASSERT_NOT_NULL(target);
    CBMLSPDef def = {.qualified_name = target, .short_name = "Ping", .label = "Function",
                     .def_module_qn = r->module_qn, .lang = CBM_LANG_GO};
    const CBMResolvedCallArray original = r->resolved_calls;
    ASSERT_EQ(original.count, 2);
    CBMTypeRegistry *reg = cbm_go_build_cross_registry(&r->arena, &def, 1);
    ASSERT_NOT_NULL(reg);
    CBMResolvedCallArray staged = {0};
    ASSERT_EQ(cbm_go_stage_cross_metadata(r, reg, NULL, NULL, 0, NULL, &staged),
              CBM_GO_RESOLVE_COMPLETE);
    ASSERT_EQ(r->resolved_calls.count, original.count);
    ASSERT_TRUE(r->resolved_calls.items == original.items);

    const CBMCrossLspRegistries registries = {.go = reg};
    cbm_pxc_dispatch_file(CBM_LANG_GO, r, NULL, 0, "main.go", r->module_qn, &registries, NULL,
                          &def, 1, NULL, NULL, 0, NULL, NULL);
    ASSERT_FALSE(r->has_error);

    const CBMResolvedCallArray *outputs[] = {&staged, &r->resolved_calls};
    for (size_t j = 0; j < sizeof(outputs) / sizeof(outputs[0]); j++) {
        const CBMResolvedCallArray *out = outputs[j];
        ASSERT_EQ(out->count, 4);
        ASSERT_TRUE(out->items != original.items);
        for (int i = 0; i < original.count; i++) {
            const CBMResolvedCall *prior = &original.items[i];
            const CBMResolvedCall *row = &out->items[i + original.count];
            ASSERT_STR_EQ(out->items[i].strategy, "lsp_unresolved");
            ASSERT_STR_EQ(row->caller_qn, prior->caller_qn);
            ASSERT_STR_EQ(row->callee_qn, target);
            ASSERT_STR_EQ(row->strategy, "lsp_strategy_cross_file");
            ASSERT_TRUE(row->confidence == 0.92f);
            ASSERT_EQ(row->kind, prior->kind);
            ASSERT_EQ(row->source_origin, prior->source_origin);
            ASSERT_EQ(row->site_start_byte, prior->site_start_byte);
            ASSERT_EQ(row->site_end_byte, prior->site_end_byte);
        }
    }
    cbm_free_result(r);
    PASS();
}

#ifdef CBM_ENABLE_TEST_SEAMS
TEST(golsp_late_cancel_keeps_original_metadata_rows) {
    static const char source[] = "package main\nfunc Run() { Ping(); Ping() }\n";
    CBMFileResult *r = extract_go(source);
    ASSERT_NOT_NULL(r);
    const CBMResolvedCallArray original = r->resolved_calls;
    ASSERT_EQ(original.count, 2);
    CBMResolvedCall original_rows[2];
    memcpy(original_rows, original.items, sizeof(original_rows));

    char *target = cbm_arena_sprintf(&r->arena, "%s.Ping", r->module_qn);
    ASSERT_NOT_NULL(target);
    CBMLSPDef def = {.qualified_name = target, .short_name = "Ping", .label = "Function",
                     .def_module_qn = r->module_qn, .lang = CBM_LANG_GO};
    const CBMCrossLspRegistries registries = {
        .go = cbm_go_build_cross_registry(&r->arena, &def, 1),
    };
    ASSERT_NOT_NULL(registries.go);

    _Atomic int cancelled = 0;
    cbm_pxc_test_go_cancel_before_metadata_publish(&cancelled);
    cbm_pxc_dispatch_file_with_php_bindings(CBM_LANG_GO, r, NULL, 0, "main.go", r->module_qn,
                                            &registries, NULL, &def, 1, NULL, NULL, 0, NULL, NULL,
                                            NULL, &cancelled);
    cbm_pxc_test_go_cancel_before_metadata_publish(NULL);

    ASSERT_EQ(atomic_load(&cancelled), 1);
    ASSERT_FALSE(r->has_error);
    ASSERT_EQ(r->resolved_calls.count, original.count);
    ASSERT_EQ(r->resolved_calls.cap, original.cap);
    ASSERT_TRUE(r->resolved_calls.items == original.items);
    ASSERT_TRUE(memcmp(original.items, original_rows, sizeof(original_rows)) == 0);
    cbm_free_result(r);
    PASS();
}

TEST(golsp_bridge_cancel_and_input_bounds) {
    static const char source[] = "package main\nfunc Run() { Ping(); Ping() }\n";
    const struct {
        int len;
        int cancelled;
        int cancel_after;
        CBMGoResolveStatus expected;
    } cases[] = {
        {0, 0, -1, CBM_GO_RESOLVE_UNAVAILABLE},
        {-1, 0, -1, CBM_GO_RESOLVE_UNAVAILABLE},
        {0, 1, -1, CBM_GO_RESOLVE_CANCELLED},
        {(int)sizeof(source) - 1, 0, 1, CBM_GO_RESOLVE_CANCELLED},
    };
    CBMArena arena;
    cbm_arena_init(&arena);
    CBMResolvedCall existing[] = {{.callee_qn = "prior.Callee"}, {.callee_qn = "unused"}};
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        CBMResolvedCallArray output = {.items = existing, .count = 1, .cap = 2};
        _Atomic int cancelled = cases[i].cancelled;
        cbm_go_test_cancel_walk_after(cases[i].cancel_after);
        CBMGoResolveStatus status = cbm_run_go_lsp_cross_status(
            &arena, source, cases[i].len, "test.main", "main.go", NULL, 0, NULL, NULL,
            0, NULL, &output, &cancelled);
        cbm_go_test_cancel_walk_after(-1);
        ASSERT_TRUE(output.items == existing);
        ASSERT_EQ(output.count, 1);
        ASSERT_EQ(output.cap, 2);
        ASSERT_STR_EQ(existing[1].callee_qn, "unused");
        ASSERT_EQ(status, cases[i].expected);
    }
    cbm_arena_destroy(&arena);
    PASS();
}

TEST(golsp_cancelled_cross_walk_discards_metadata_and_ast_rows) {
    static const char source[] = "package app\nfunc Run() { Other(); Other() }\n";
    CBMFileResult *result = extract_go(source);
    ASSERT_NOT_NULL(result);
    CBMResolvedCallArray original = result->resolved_calls;
    ASSERT_GTE(original.count, 2);
    char *target = cbm_arena_sprintf(&result->arena, "%s.Other", result->module_qn);
    ASSERT_NOT_NULL(target);
    CBMLSPDef definition = {.qualified_name = target,
                            .short_name = "Other",
                            .label = "Function",
                            .def_module_qn = result->module_qn,
                            .lang = CBM_LANG_GO};
    CBMArena project;
    cbm_arena_init(&project);
    CBMCrossLspRegistries registries = {
        .go = cbm_go_build_cross_registry(&project, &definition, 1),
    };
    ASSERT_NOT_NULL(registries.go);

    for (int staged = 0; staged <= 1; staged++) {
        cbm_go_test_cancel_walk_after(staged);
        cbm_pxc_dispatch_file(CBM_LANG_GO, result, source, (int)sizeof(source) - 1, "app.go",
                               result->module_qn, &registries, NULL, &definition, 1, NULL, NULL,
                               0, NULL, NULL);
        cbm_go_test_cancel_walk_after(-1);
        ASSERT_EQ(result->resolved_calls.count, original.count);
        ASSERT_TRUE(result->resolved_calls.items == original.items);
        ASSERT_TRUE(!result->has_error);
    }

    cbm_pxc_dispatch_file(CBM_LANG_GO, result, source, (int)sizeof(source) - 1, "app.go",
                           result->module_qn, &registries, NULL, &definition, 1, NULL, NULL,
                           0, NULL, NULL);
    ASSERT_GT(result->resolved_calls.count, original.count);
    ASSERT_GTE(find_resolved_arr_confident(&result->resolved_calls, "Run", "Other"), 0);
    cbm_arena_destroy(&project);
    cbm_free_result(result);
    PASS();
}

TEST(golsp_cross_publication_copy_failure_keeps_original_rows) {
    static const char source[] = "package app\nfunc Run() { Other(); Other() }\n";
    CBMFileResult *result = extract_go(source);
    ASSERT_NOT_NULL(result);
    CBMResolvedCallArray original = result->resolved_calls;
    ASSERT_EQ(original.count, 2);
    const CBMResolvedCall first_unresolved = original.items[0];
    char *target = cbm_arena_sprintf(&result->arena, "%s.Other", result->module_qn);
    ASSERT_NOT_NULL(target);
    CBMLSPDef definition = {.qualified_name = target,
                            .short_name = "Other",
                            .label = "Function",
                            .def_module_qn = result->module_qn,
                            .lang = CBM_LANG_GO};
    CBMArena project;
    cbm_arena_init(&project);
    CBMCrossLspRegistries registries = {
        .go = cbm_go_build_cross_registry(&project, &definition, 1),
    };
    ASSERT_NOT_NULL(registries.go);
    CBMResolvedCallArray metadata = {0};
    ASSERT_EQ(cbm_go_stage_cross_metadata(result, registries.go, NULL, NULL, 0, NULL, &metadata),
              CBM_GO_RESOLVE_COMPLETE);
    ASSERT_EQ(metadata.count, 4);

    const CBMCrossLspRegistries *routes[] = {NULL, &registries};
    for (size_t i = 0; i < sizeof(routes) / sizeof(routes[0]); i++) {
        const bool prebuilt = routes[i] != NULL;
        // Make the first fallback copy replace an existing key.
        if (!prebuilt) {
            original.items[0] = metadata.items[original.count];
            original.items[0].callee_sig = "()";
        }
        CBMResolvedCall original_rows[2];
        memcpy(original_rows, original.items, sizeof(original_rows));

        cbm_pxc_test_go_copy_fail_after(1);
        cbm_pxc_dispatch_file(CBM_LANG_GO, result, source, (int)sizeof(source) - 1, "app.go",
                              result->module_qn, routes[i], NULL, &definition, 1, NULL, NULL, 0,
                              NULL, NULL);
        ASSERT_EQ(cbm_pxc_test_go_copy_fail_after(-1), 0);
        ASSERT_TRUE(result->has_error);
        ASSERT_STR_EQ(result->error_msg, CBM_GO_RESOLVE_ERROR);
        ASSERT_EQ(result->resolved_calls.count, original.count);
        ASSERT_EQ(result->resolved_calls.cap, original.cap);
        ASSERT_TRUE(result->resolved_calls.items == original.items);
        ASSERT_TRUE(memcmp(original.items, original_rows, sizeof(original_rows)) == 0);
        result->has_error = false;
        result->error_msg = NULL;

        cbm_pxc_dispatch_file(CBM_LANG_GO, result, source, (int)sizeof(source) - 1, "app.go",
                              result->module_qn, routes[i], NULL, &definition, 1, NULL, NULL, 0,
                              NULL, NULL);
        ASSERT_FALSE(result->has_error);
        const int resolved_rows[] = {prebuilt ? 2 : 0, prebuilt ? 3 : 2};
        ASSERT_EQ(result->resolved_calls.count, resolved_rows[1] + 1);
        static const char call[] = "Other()";
        const char *site = source;
        for (int j = 0; j < original.count; j++) {
            site = strstr(site, call);
            ASSERT_NOT_NULL(site);
            const CBMResolvedCall *row = &result->resolved_calls.items[resolved_rows[j]];
            ASSERT_STR_EQ(row->caller_qn, original_rows[j].caller_qn);
            ASSERT_STR_EQ(row->callee_qn, target);
            ASSERT_STR_EQ(row->strategy, "lsp_direct");
            ASSERT_TRUE(row->confidence == 0.95f);
            uint32_t start = (uint32_t)(site - source);
            ASSERT_EQ(row->site_start_byte, start);
            ASSERT_EQ(row->site_end_byte, start + sizeof(call) - 1);
            site += sizeof(call) - 1;
        }
        if (!prebuilt)
            ASSERT_STR_EQ(result->resolved_calls.items[0].callee_sig, "()");
        original.items[0] = first_unresolved;
        result->resolved_calls = original;
    }
    cbm_arena_destroy(&project);
    cbm_free_result(result);
    PASS();
}

TEST(golsp_cancelled_extraction_keeps_prior_facts) {
    static const char source[] = "package app\nfunc Run() { Other(); Other() }\n";
    _Atomic int cancelled = 1;
    CBMFileResult *result = cbm_extract_file_ex_with_tests_cancellable(
        source, (int)sizeof(source) - 1, CBM_LANG_GO, "test", "app.go", 0,
        NULL, NULL, NULL, NULL, NULL, &cancelled);
    ASSERT_NOT_NULL(result);
    ASSERT_TRUE(result->lsp_skipped);
    ASSERT_EQ(result->resolved_calls.count, 0);
    ASSERT_GT(result->defs.count, 0);
    cbm_free_result(result);

    atomic_store(&cancelled, 0);
    cbm_go_test_cancel_walk_after(1);
    result = cbm_extract_file_ex_with_tests_cancellable(
        source, (int)sizeof(source) - 1, CBM_LANG_GO, "test", "app.go", 0,
        NULL, NULL, NULL, NULL, NULL, &cancelled);
    cbm_go_test_cancel_walk_after(-1);
    ASSERT_NOT_NULL(result);
    ASSERT_TRUE(result->lsp_skipped);
    ASSERT_EQ(result->resolved_calls.count, 0);
    ASSERT_GT(result->defs.count, 0);
    cbm_free_result(result);
    PASS();
}
#endif

/* ── Suite ─────────────────────────────────────────────────────── */

SUITE(go_lsp) {
    RUN_TEST(golsp_rust_walk_stages_results_until_complete);
    RUN_TEST(golsp_depth_limit_skips_only_deep_subtree);
    RUN_TEST(golsp_long_method_chain_typing_boundary);
    RUN_TEST(golsp_bridge_local_init_and_alias);
    RUN_TEST(golsp_bridge_cross_import_order);
    RUN_TEST(golsp_bridge_metadata_site_order);
#ifdef CBM_ENABLE_TEST_SEAMS
    RUN_TEST(golsp_late_cancel_keeps_original_metadata_rows);
    RUN_TEST(golsp_bridge_cancel_and_input_bounds);
    RUN_TEST(golsp_cancelled_cross_walk_discards_metadata_and_ast_rows);
    RUN_TEST(golsp_cross_publication_copy_failure_keeps_original_rows);
    RUN_TEST(golsp_cancelled_extraction_keeps_prior_facts);
#endif
    /* Single-file: param type inference */
    RUN_TEST(golsp_param_type_simple);
    RUN_TEST(golsp_param_type_multi);

    /* Return type propagation */
    RUN_TEST(golsp_return_type);
    RUN_TEST(golsp_return_type_chain);

    /* Method chaining */
    RUN_TEST(golsp_method_chaining);

    /* Multi-return */
    RUN_TEST(golsp_multi_return);

    /* Channel receive */
    RUN_TEST(golsp_channel_receive);

    /* Range variables */
    RUN_TEST(golsp_range_slice);
    RUN_TEST(golsp_range_map);

    /* Type switch */
    RUN_TEST(golsp_type_switch);

    /* Closures */
    RUN_TEST(golsp_closure);
    RUN_TEST(golsp_type_switch_parts);
    RUN_TEST(golsp_package_variable_types);
    RUN_TEST(golsp_package_level_literals);
    RUN_TEST(golsp_function_literal_parameters);

    /* Composite literals */
    RUN_TEST(golsp_composite_literal);
    RUN_TEST(golsp_composite_literal_direct);

    /* Builtins */
    RUN_TEST(golsp_make_slice);

    /* Type assertions */
    RUN_TEST(golsp_type_assertion);

    /* Struct embedding */
    RUN_TEST(golsp_struct_embedding);

    /* Interface dispatch */
    RUN_TEST(golsp_interface_dispatch);

    /* Generics */
    RUN_TEST(golsp_explicit_generics);
    RUN_TEST(golsp_implicit_generics);

    /* Return types + param names */
    RUN_TEST(golsp_return_types_extracted);
    RUN_TEST(golsp_param_names_extracted);

    /* Direct calls */
    RUN_TEST(golsp_direct_func_call);

    /* Stdlib */
    RUN_TEST(golsp_stdlib_os_open);
    RUN_TEST(golsp_stdlib_fmt_sprintf);

    /* Select receive */
    RUN_TEST(golsp_select_receive);

    /* Struct field access */
    RUN_TEST(golsp_struct_field_access);

    /* Pointer/value receivers */
    RUN_TEST(golsp_pointer_value_receivers);

    /* Diagnostics */
    RUN_TEST(golsp_diagnostics);

    /* Variadic */
    RUN_TEST(golsp_variadic_args);

    /* Named returns */
    RUN_TEST(golsp_named_returns);

    /* Type alias */
    RUN_TEST(golsp_type_alias);

    /* Interface satisfaction */
    RUN_TEST(golsp_interface_satisfaction);

    /* Package-level vars */
    RUN_TEST(golsp_package_level_var);
    RUN_TEST(golsp_package_level_const);

    /* If-init, for-init, switch-init */
    RUN_TEST(golsp_if_init);
    RUN_TEST(golsp_embedded_field_promotion);
    RUN_TEST(golsp_for_init);
    RUN_TEST(golsp_type_conversion);
    RUN_TEST(golsp_multi_name_var);
    RUN_TEST(golsp_switch_init);

    /* Interface method dispatch variants */
    RUN_TEST(golsp_interface_method_single_file);
    RUN_TEST(golsp_interface_method_field_chain);
    RUN_TEST(golsp_ordinary_same_leaf_calls_join_by_exact_site);

    /* Cross-file */
    RUN_TEST(golsp_fast_crossfile_same_leaf_calls_preserve_exact_sites);
    RUN_TEST(golsp_crossfile_method_dispatch);
    RUN_TEST(golsp_crossfile_variable_hides_import);
    RUN_TEST(golsp_crossfile_return_type_chain);
    RUN_TEST(golsp_crossfile_interface_dispatch);
    RUN_TEST(golsp_crossfile_interface_field_chain);
    RUN_TEST(golsp_crossfile_aliased_field_requal);
    RUN_TEST(golsp_crossfile_type_alias_method);
    RUN_TEST(golsp_crossfile_type_alias_method_prebuilt);
    RUN_TEST(golsp_crossfile_map_index);
    RUN_TEST(golsp_crossfile_stdlib_interface);
    RUN_TEST(golsp_crossfile_local_interface_single_impl);

    /* Go init(): per-file caller QN (#1910) */
    RUN_TEST(golsp_init_caller_qn_matches_def);
    RUN_TEST(golsp_crossfile_init_caller_qn_per_file);
}
