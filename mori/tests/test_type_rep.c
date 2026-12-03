/*
 * test_type_rep.c — Phase 1 type-rep extensions for Python LSP.
 *
 * Covers the five new kinds (UNION, LITERAL, PROTOCOL, MODULE, CALLABLE),
 * structural equality, union normalization (flatten + dedup + collapse),
 * Optional[T] sugar, and protocol structural matching.
 */
#include "test_framework.h"
#include "cbm.h"
#include "lsp/type_rep.h"

/* ── UNION: flatten, dedup, collapse ──────────────────────────── */

TEST(typerep_union_two_distinct) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i = cbm_type_builtin(&a, "int");
    const CBMType *s = cbm_type_builtin(&a, "str");
    const CBMType *m[2] = {i, s};
    const CBMType *u = cbm_type_union(&a, m, 2);
    ASSERT(cbm_type_is_union(u));
    ASSERT_EQ(u->data.union_type.count, 2);
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_union_dedupes_duplicates) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i1 = cbm_type_builtin(&a, "int");
    const CBMType *i2 = cbm_type_builtin(&a, "int");
    const CBMType *m[2] = {i1, i2};
    const CBMType *u = cbm_type_union(&a, m, 2);
    /* dedup collapses to a single int type, not a union */
    ASSERT(!cbm_type_is_union(u));
    ASSERT_EQ(u->kind, CBM_TYPE_BUILTIN);
    ASSERT_STR_EQ(u->data.builtin.name, "int");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_union_flattens_nested) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i = cbm_type_builtin(&a, "int");
    const CBMType *s = cbm_type_builtin(&a, "str");
    const CBMType *b = cbm_type_builtin(&a, "bytes");
    const CBMType *inner_pair[2] = {i, s};
    const CBMType *inner = cbm_type_union(&a, inner_pair, 2);
    const CBMType *outer_pair[2] = {inner, b};
    const CBMType *u = cbm_type_union(&a, outer_pair, 2);
    /* flattening yields 3 distinct members */
    ASSERT(cbm_type_is_union(u));
    ASSERT_EQ(u->data.union_type.count, 3);
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_union_single_member_collapses) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i = cbm_type_builtin(&a, "int");
    const CBMType *m[1] = {i};
    const CBMType *u = cbm_type_union(&a, m, 1);
    ASSERT(!cbm_type_is_union(u));
    ASSERT_EQ(u->kind, CBM_TYPE_BUILTIN);
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_union_empty_is_unknown) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *u = cbm_type_union(&a, NULL, 0);
    ASSERT(cbm_type_is_unknown(u));
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_optional_is_union_with_none) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i = cbm_type_builtin(&a, "int");
    const CBMType *opt = cbm_type_optional(&a, i);
    ASSERT(cbm_type_is_union(opt));
    ASSERT_EQ(opt->data.union_type.count, 2);
    /* membership: int + None */
    bool has_int = false, has_none = false;
    for (int k = 0; k < opt->data.union_type.count; k++) {
        const CBMType *m = opt->data.union_type.members[k];
        if (m->kind == CBM_TYPE_BUILTIN && strcmp(m->data.builtin.name, "int") == 0)
            has_int = true;
        if (m->kind == CBM_TYPE_BUILTIN && strcmp(m->data.builtin.name, "None") == 0)
            has_none = true;
    }
    ASSERT(has_int);
    ASSERT(has_none);
    cbm_arena_destroy(&a);
    PASS();
}

/* ── Equality and alias resolution ──────────────────────────── */

TEST(typerep_alias_equality_uses_qualified_name) {
    const CBMType integer = {.kind = CBM_TYPE_BUILTIN, .data.builtin.name = "int"};
    const CBMType string = {.kind = CBM_TYPE_BUILTIN, .data.builtin.name = "str"};
    const char qualified_name[] = "pkg.Value";
    const char equal_qualified_name[] = "pkg.Value";
    const CBMType alias = {.kind = CBM_TYPE_ALIAS, .data.alias = {qualified_name, &integer}};
    const CBMType same_name = {.kind = CBM_TYPE_ALIAS, .data.alias = {equal_qualified_name, &string}};
    const CBMType different_name = {.kind = CBM_TYPE_ALIAS, .data.alias = {"alt.Value", &integer}};

    ASSERT(cbm_type_equal(&alias, &same_name));
    ASSERT(!cbm_type_equal(&alias, &different_name));
    PASS();
}

TEST(typerep_alias_resolution_stops_after_sixteen_hops) {
    const CBMType leaf = {.kind = CBM_TYPE_BUILTIN, .data.builtin.name = "int"};
    enum { expected_hops = 16 };
    CBMType aliases[expected_hops + 1];
    const CBMType *underlying = &leaf;
    for (int i = 0; i <= expected_hops; i++) {
        aliases[i] = (CBMType){.kind = CBM_TYPE_ALIAS, .data.alias = {"pkg.Value", underlying}};
        underlying = &aliases[i];
    }

    ASSERT(cbm_type_resolve_alias(&aliases[expected_hops - 1]) == &leaf);
    ASSERT(cbm_type_resolve_alias(&aliases[expected_hops]) == &aliases[0]);
    PASS();
}

TEST(typerep_union_and_intersection_equality_ignore_order) {
    const CBMType integer = {.kind = CBM_TYPE_BUILTIN, .data.builtin.name = "int"};
    const CBMType string = {.kind = CBM_TYPE_BUILTIN, .data.builtin.name = "str"};
    const CBMType *forward[] = {&integer, &string, NULL};
    const CBMType *reverse[] = {&string, &integer, NULL};
    CBMType first = {.kind = CBM_TYPE_UNION, .data.union_type = {forward, 2}};
    CBMType second = {.kind = CBM_TYPE_UNION, .data.union_type = {reverse, 2}};

    ASSERT(cbm_type_equal(&first, &second));
    first.kind = CBM_TYPE_INTERSECTION;
    second.kind = CBM_TYPE_INTERSECTION;
    ASSERT(cbm_type_equal(&first, &second));
    PASS();
}

TEST(typerep_structural_kinds_use_identity) {
    const CBMTypeKind kinds[] = {
        CBM_TYPE_FUNC, CBM_TYPE_INTERFACE, CBM_TYPE_STRUCT,
        CBM_TYPE_OBJECT_LIT, CBM_TYPE_MAPPED,
    };
    for (size_t i = 0; i < sizeof(kinds) / sizeof(kinds[0]); i++) {
        const CBMType left = {.kind = kinds[i]};
        const CBMType right = left;
        ASSERT(cbm_type_equal(&left, &left));
        ASSERT(!cbm_type_equal(&left, &right));
    }
    PASS();
}

TEST(typerep_tuple_equality_is_recursive_and_positional) {
    const CBMType first = {.kind = CBM_TYPE_NAMED, .data.named = {"pkg.A"}};
    const CBMType same = first;
    const CBMType second = {.kind = CBM_TYPE_NAMED, .data.named = {"pkg.B"}};
    const CBMType reference = {.kind = CBM_TYPE_REFERENCE, .data.reference = {&first}};
    const CBMType same_reference = {.kind = CBM_TYPE_REFERENCE, .data.reference = {&same}};
    const CBMType rvalue = {.kind = CBM_TYPE_RVALUE_REF, .data.reference = {&first}};
    const CBMType *left_values[] = {&reference, &second, NULL};
    const CBMType *right_values[] = {&same_reference, &second, NULL};
    const CBMType *reordered_values[] = {&second, &same_reference, NULL};
    const CBMType left = {.kind = CBM_TYPE_TUPLE, .data.tuple = {left_values, 2}};
    const CBMType right = {.kind = CBM_TYPE_TUPLE, .data.tuple = {right_values, 2}};
    const CBMType reordered = {.kind = CBM_TYPE_TUPLE, .data.tuple = {reordered_values, 2}};
    ASSERT(!cbm_type_equal(&reference, &rvalue));
    ASSERT(cbm_type_equal(&left, &right));
    ASSERT(!cbm_type_equal(&left, &reordered));
    PASS();
}

TEST(typerep_intersection_membership_allows_reusing_matches) {
    const CBMType first = {.kind = CBM_TYPE_NAMED, .data.named = {"pkg.A"}};
    const CBMType second = {.kind = CBM_TYPE_NAMED, .data.named = {"pkg.B"}};
    const CBMType *duplicates[] = {&first, &first, NULL};
    const CBMType *distinct[] = {&first, &second, NULL};
    const CBMType left = {.kind = CBM_TYPE_INTERSECTION, .data.union_type = {duplicates, 2}};
    const CBMType right = {.kind = CBM_TYPE_INTERSECTION, .data.union_type = {distinct, 2}};
    ASSERT(cbm_type_equal(&left, &right));
    ASSERT(!cbm_type_equal(&right, &left));
    PASS();
}

TEST(typerep_alias_resolution_handles_null_and_cycles) {
    const CBMType missing = {.kind = CBM_TYPE_ALIAS, .data.alias = {"pkg.Missing", NULL}};
    CBMType cycle[3] = {
        {.kind = CBM_TYPE_ALIAS, .data.alias = {"pkg.A", &cycle[1]}},
        {.kind = CBM_TYPE_ALIAS, .data.alias = {"pkg.B", &cycle[2]}},
        {.kind = CBM_TYPE_ALIAS, .data.alias = {"pkg.C", &cycle[0]}},
    };
    ASSERT_NULL(cbm_type_resolve_alias(NULL));
    ASSERT(cbm_type_resolve_alias(&missing) == &missing);
    ASSERT(cbm_type_resolve_alias(&cycle[0]) == &cycle[1]);
    PASS();
}

/* ── LITERAL ───────────────────────────────────────────────────── */

TEST(typerep_literal_int_3) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *base = cbm_type_builtin(&a, "int");
    const CBMType *lit = cbm_type_literal(&a, base, "3");
    ASSERT_EQ(lit->kind, CBM_TYPE_LITERAL);
    ASSERT(cbm_type_equal(lit->data.literal.base, base));
    ASSERT_STR_EQ(lit->data.literal.literal_text, "3");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_literal_equality_distinguishes_text) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *base = cbm_type_builtin(&a, "str");
    const CBMType *foo = cbm_type_literal(&a, base, "\"foo\"");
    const CBMType *bar = cbm_type_literal(&a, base, "\"bar\"");
    const CBMType *foo2 = cbm_type_literal(&a, base, "\"foo\"");
    ASSERT(!cbm_type_equal(foo, bar));
    ASSERT(cbm_type_equal(foo, foo2));
    cbm_arena_destroy(&a);
    PASS();
}

/* ── PROTOCOL ──────────────────────────────────────────────────── */

TEST(typerep_protocol_method_set) {
    CBMArena a;
    cbm_arena_init(&a);
    const char *methods[] = {"read", "close", NULL};
    const CBMType *proto = cbm_type_protocol(&a, "typing.IO", methods, NULL);
    ASSERT(cbm_type_is_protocol(proto));
    ASSERT_STR_EQ(proto->data.protocol.qualified_name, "typing.IO");
    ASSERT_NOT_NULL(proto->data.protocol.method_names);
    ASSERT_STR_EQ(proto->data.protocol.method_names[0], "read");
    ASSERT_STR_EQ(proto->data.protocol.method_names[1], "close");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_protocol_satisfied_by_protocol_with_superset) {
    CBMArena a;
    cbm_arena_init(&a);
    const char *needed[] = {"read", "close", NULL};
    const char *have[] = {"read", "write", "close", "flush", NULL};
    const CBMType *proto = cbm_type_protocol(&a, "P1", needed, NULL);
    const CBMType *cand = cbm_type_protocol(&a, "P2", have, NULL);
    ASSERT(cbm_type_protocol_satisfied_by(proto, cand));
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_protocol_unsatisfied_when_method_missing) {
    CBMArena a;
    cbm_arena_init(&a);
    const char *needed[] = {"read", "close", NULL};
    const char *have[] = {"read", NULL};
    const CBMType *proto = cbm_type_protocol(&a, "P1", needed, NULL);
    const CBMType *cand = cbm_type_protocol(&a, "P2", have, NULL);
    ASSERT(!cbm_type_protocol_satisfied_by(proto, cand));
    cbm_arena_destroy(&a);
    PASS();
}

/* ── MODULE ────────────────────────────────────────────────────── */

TEST(typerep_module_carries_qn) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *m = cbm_type_module(&a, "os.path");
    ASSERT(cbm_type_is_module(m));
    ASSERT_STR_EQ(m->data.module.module_qn, "os.path");
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_module_equality_by_qn) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *a1 = cbm_type_module(&a, "os");
    const CBMType *a2 = cbm_type_module(&a, "os");
    const CBMType *b = cbm_type_module(&a, "sys");
    ASSERT(cbm_type_equal(a1, a2));
    ASSERT(!cbm_type_equal(a1, b));
    cbm_arena_destroy(&a);
    PASS();
}

/* ── CALLABLE ──────────────────────────────────────────────────── */

TEST(typerep_callable_with_args_and_return) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i = cbm_type_builtin(&a, "int");
    const CBMType *s = cbm_type_builtin(&a, "str");
    const CBMType *params[2] = {i, s};
    const CBMType *c = cbm_type_callable(&a, params, 2, i);
    ASSERT_EQ(c->kind, CBM_TYPE_CALLABLE);
    ASSERT_EQ(c->data.callable.param_count, 2);
    ASSERT(cbm_type_equal(c->data.callable.return_type, i));
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_callable_elliptic_arity_minus_one) {
    /* Callable[..., R] — variadic in Python type-hint sense. */
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *r = cbm_type_builtin(&a, "int");
    const CBMType *c = cbm_type_callable(&a, NULL, -1, r);
    ASSERT_EQ(c->data.callable.param_count, -1);
    cbm_arena_destroy(&a);
    PASS();
}

TEST(typerep_callable_equality) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *i = cbm_type_builtin(&a, "int");
    const CBMType *s = cbm_type_builtin(&a, "str");
    const CBMType *p1[1] = {i};
    const CBMType *c1 = cbm_type_callable(&a, p1, 1, s);
    const CBMType *c2 = cbm_type_callable(&a, p1, 1, s);
    const CBMType *c3 = cbm_type_callable(&a, p1, 1, i); /* different return */
    ASSERT(cbm_type_equal(c1, c2));
    ASSERT(!cbm_type_equal(c1, c3));
    cbm_arena_destroy(&a);
    PASS();
}

/* ── SUBSTITUTION ──────────────────────────────────────────────── */

TEST(typerep_substitute_unbound_param_preserved) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *t = cbm_type_type_param(&a, "T");
    const char *params[] = {"T", NULL};
    const CBMType *args[] = {NULL, NULL};
    const CBMType *sub = cbm_type_substitute(&a, t, params, args);
    ASSERT(sub == t);
    cbm_arena_destroy(&a);
    PASS();
}

/* #427: type_args may be SHORTER than type_params — a class template
 * instantiated with fewer args than declared params (e.g. `Box<Widget>` for
 * `template<class T, class U, class V>`) or trailing default template args.
 * Matching a param whose index exceeds the args length must NOT index past the
 * args array's NULL terminator. Pre-fix, this read args[2] one element past the
 * 2-slot stack array (ASan stack-buffer-overflow) and returned a bogus CBMType*
 * that was later dereferenced -> SEGV in type_to_qn (c_lsp.c). The unbound
 * param must be preserved as-is. */
TEST(typerep_substitute_short_args_no_oob_issue427) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *t = cbm_type_type_param(&a, "V");                   /* the 3rd declared param */
    const char *params[] = {"T", "U", "V", NULL};                      /* 3 declared params */
    const CBMType *args[] = {cbm_type_type_param(&a, "Widget"), NULL}; /* 1 arg */
    const CBMType *sub = cbm_type_substitute(&a, t, params, args);
    ASSERT(sub == t); /* "V" (index 2) has no supplied arg -> preserved, no OOB */
    cbm_arena_destroy(&a);
    PASS();
}

/* A caller that forgets to NULL-terminate type_args (a stack array) makes the
 * bounded walk read uninitialized memory — and a garbage "pointer" within the
 * param count would be BOUND to a type param and woven into the resulting type
 * graph (bitcoin serialize.h: Using<Fmt>(v) with explicit args bound T to stack
 * garbage; the corrupt graph was dereferenced later -> SIGSEGV). Implausible
 * values (misaligned / null-page) must act as the terminator instead. */
TEST(typerep_substitute_rejects_garbage_args_entries) {
    CBMArena a;
    cbm_arena_init(&a);
    const CBMType *t =
        cbm_type_reference(&a, cbm_type_type_param(&a, "T")); /* T& as in Wrapper<F, T&> */
    const char *params[] = {"F", "T", NULL};
    const CBMType *args[2];
    args[0] = cbm_type_named(&a, "proj.Fmt"); /* explicit arg for F */
    args[1] = (const CBMType *)0x37;          /* simulated uninitialized stack garbage */
    const CBMType *sub = cbm_type_substitute(&a, t, params, args);
    ASSERT_NOT_NULL(sub);
    ASSERT_EQ(sub->kind, CBM_TYPE_REFERENCE);
    /* T has no real binding: it must be preserved, never the garbage value. */
    ASSERT_TRUE(sub->data.reference.elem != (const CBMType *)0x37);
    ASSERT_EQ(sub->data.reference.elem->kind, CBM_TYPE_TYPE_PARAM);
    cbm_arena_destroy(&a);
    PASS();
}

/* ── Suite ─────────────────────────────────────────────────────── */

SUITE(type_rep) {
    /* UNION */
    RUN_TEST(typerep_union_two_distinct);
    RUN_TEST(typerep_union_dedupes_duplicates);
    RUN_TEST(typerep_union_flattens_nested);
    RUN_TEST(typerep_union_single_member_collapses);
    RUN_TEST(typerep_union_empty_is_unknown);
    RUN_TEST(typerep_optional_is_union_with_none);
    /* EQUALITY AND ALIAS RESOLUTION */
    RUN_TEST(typerep_alias_equality_uses_qualified_name);
    RUN_TEST(typerep_alias_resolution_stops_after_sixteen_hops);
    RUN_TEST(typerep_union_and_intersection_equality_ignore_order);
    RUN_TEST(typerep_structural_kinds_use_identity);
    RUN_TEST(typerep_tuple_equality_is_recursive_and_positional);
    RUN_TEST(typerep_intersection_membership_allows_reusing_matches);
    RUN_TEST(typerep_alias_resolution_handles_null_and_cycles);
    /* LITERAL */
    RUN_TEST(typerep_literal_int_3);
    RUN_TEST(typerep_literal_equality_distinguishes_text);
    /* PROTOCOL */
    RUN_TEST(typerep_protocol_method_set);
    RUN_TEST(typerep_protocol_satisfied_by_protocol_with_superset);
    RUN_TEST(typerep_protocol_unsatisfied_when_method_missing);
    /* MODULE */
    RUN_TEST(typerep_module_carries_qn);
    RUN_TEST(typerep_module_equality_by_qn);
    /* CALLABLE */
    RUN_TEST(typerep_callable_with_args_and_return);
    RUN_TEST(typerep_callable_elliptic_arity_minus_one);
    RUN_TEST(typerep_callable_equality);
    /* SUBSTITUTION */
    RUN_TEST(typerep_substitute_unbound_param_preserved);
    RUN_TEST(typerep_substitute_short_args_no_oob_issue427);
    RUN_TEST(typerep_substitute_rejects_garbage_args_entries);
}
