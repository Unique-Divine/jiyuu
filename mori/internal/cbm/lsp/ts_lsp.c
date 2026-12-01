/*
 * ts_lsp.c — TypeScript / JavaScript / JSX / TSX hybrid LSP type resolver.
 *
 * Phase 2 v1.0 resolver. Covers:
 *   - Categories 1–4: param type inference, return type propagation, method chaining,
 *                     multi-return / destructuring.
 *   - Categories 7–10: object literal property typing, type aliases, class field/method
 *                      dispatch (including `this`/`super`), interface dispatch.
 *   - Category 11 (partial): explicit/implicit generic instantiation via TEMPLATE types.
 *   - Category 12 (partial): hand-curated stdlib seeds (Promise, Array, Map, Set, etc.).
 *   - Category 13: optional chaining `obj?.member()` propagates type through.
 *   - Category 14: `await p` unwraps `Promise<T>` → T.
 *   - Category 15 (partial): `typeof` narrowing inside `if`/ternary.
 *   - Category 16: union member access tries each branch.
 *   - Category 17: literal types (string/number/bool literal types map to BUILTIN).
 *   - Category 20: imports surface `module.symbol` resolution against the registry.
 *   - Category 25: emits unresolved-call diagnostics (confidence 0).
 *
 * Cross-file resolution uses a shared project registry with a per-file overlay.
 *
 * Conventions (mirrors c_lsp / go_lsp):
 *   - Persistent results use ctx->arena; temporary walk/index buffers use tracked allocations.
 *   - ts_emit_resolved_call requires a non-NULL enclosing_func_qn — calls outside any
 *     function (module top-level) are not emitted.
 */

#include "ts_lsp.h"
#include "lsp_work.h"
#include "../../../src/foundation/platform.h"
#include "../helpers.h"
#include "../native_tree_ffi.h"
#include "../../../src/foundation/log.h"
#include "../../../src/foundation/mem_core.h"
#include <limits.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* TEST HOOK: full per-file cross-registry builds (stdlib + every cross-file
 * def registered + finalized, per file). This is the sequential-mode quadratic
 * that ground an 81k-file TS corpus for hours — the shared-registry dispatch
 * must keep it at ZERO; any nonzero count means a resolve path regressed to
 * the per-file build. */
static _Atomic long g_ts_full_reg_builds;
long cbm_ts_full_registry_builds(void) {
    return atomic_load(&g_ts_full_reg_builds);
}
void cbm_ts_full_registry_builds_reset(void) {
    atomic_store(&g_ts_full_reg_builds, 0);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static _Thread_local unsigned long g_ts_signature_lookup_work;
static _Thread_local int g_ts_max_member_lookup_steps;
static _Thread_local int g_ts_max_method_lookup_steps;

#endif

extern void cbm_rust_ts_reset_type_budget(size_t source_len, const char *override);

static void ts_type_budget_reset(size_t source_len) {
    cbm_rust_ts_reset_type_budget(source_len, cbm_runtime_getenv("CBM_TS_TYPE_BUDGET"));
}

#ifdef CBM_ENABLE_TEST_SEAMS
/* Complexity-regression seam: expose the thread's remaining eval budget and
 * the warned flag after a cbm_run_ts_lsp call. Budget units consumed are a
 * deterministic work counter — the memo turns the spread-bomb class from
 * O(2^n) evals into O(nodes), which tests assert without wall-clock. */
unsigned long cbm_ts_lsp_test_signature_lookup_work(void) {
    return g_ts_signature_lookup_work;
}
int cbm_ts_lsp_test_max_member_lookup_steps(void) {
    return g_ts_max_member_lookup_steps;
}
int cbm_ts_lsp_test_max_method_lookup_steps(void) {
    return g_ts_max_method_lookup_steps;
}
#endif

#define TS_LSP_FIELD_LEN(s) ((uint32_t)(sizeof(s) - 1))

// Tree-sitter grammar entry points for the three TS dialects (compiled into the binary).
extern const TSLanguage *tree_sitter_typescript(void);
extern const TSLanguage *tree_sitter_tsx(void);
extern const TSLanguage *tree_sitter_javascript(void);

// ── Forward declarations ──────────────────────────────────────────────────────

static const CBMType *parse_ts_type_text(CBMArena *arena, const char *text, const char *module_qn);
static void process_node(TSLSPContext *ctx, TSNode node);
static void process_function_body(TSLSPContext *ctx, TSNode body, const char *func_qn,
                                  const char *class_qn);
static const CBMType *type_of_identifier(TSLSPContext *ctx, const char *name);
static const CBMType *lookup_member_type(TSLSPContext *ctx, const CBMType *recv, const char *name);
static const CBMRegisteredFunc *lookup_method(TSLSPContext *ctx, const CBMType *recv,
                                              const char *method_name);
static char *node_text(TSLSPContext *ctx, TSNode node);

#ifdef CBM_ENABLE_TEST_SEAMS
/* out_n must be non-null, aligned, and exclusively writable. The returned
 * array borrows the arena and its nodes still borrow the syntax tree. */
extern TSNode *cbm_rust_ts_collect_children(CBMArena *arena, TSNode node, uint32_t *out_n);

TSNode *cbm_ts_lsp_test_collect_children(CBMArena *arena, TSNode node, uint32_t *count) {
    return cbm_rust_ts_collect_children(arena, node, count);
}
#endif

static const CBMType *simplify_type(TSLSPContext *ctx, const CBMType *t);
static const CBMType *unwrap_passthrough_template(const CBMType *t);

// ── Helpers ───────────────────────────────────────────────────────────────────

static char *node_text(TSLSPContext *ctx, TSNode node) {
    return cbm_node_text(ctx->arena, node, ctx->source);
}

_Static_assert(CBM_RESOLVED_INVOCATION == 0 && CBM_RESOLVED_CALL_REFERENCE == 1 &&
                   CBM_SOURCE_ORIGIN_RAW == 0,
               "Rust TypeScript resolved call tags match C");

static void ts_push_resolved_call(CBMResolvedCallArray *output, CBMArena *arena,
                                  const CBMResolvedCall *row) {
    cbm_resolvedcall_push(output, arena, *row);
}

extern void cbm_rust_ts_emit_call(CBMResolvedCallArray *output, CBMArena *arena, const char *caller,
                                 const char *callee, const char *strategy, float confidence,
                                 const char *reason, TSNode site, unsigned int mode,
                                 void (*push)(CBMResolvedCallArray *, CBMArena *,
                                              const CBMResolvedCall *));

static void ts_emit_rust(TSLSPContext *ctx, const char *callee, const char *strategy,
                         float confidence, const char *reason, TSNode site, unsigned int mode) {
    if (ctx)
        cbm_rust_ts_emit_call(ctx->resolved_calls, ctx->arena, ctx->enclosing_func_qn, callee,
                              strategy, confidence, reason, site, mode, ts_push_resolved_call);
}

/* Parse a textual TS type into a CBMType through ts_type_text.rs. The parser
 * trims a leading ":" and surrounding whitespace, charges the thread's type
 * budget for every slice it reads, and returns UNKNOWN once the budget runs
 * out. */
static void ts_warn_type_text_budget(const char *module_qn) {
    fprintf(stderr, "  [tslsp] type-text parse budget exhausted (module %s); returning unknown\n",
            module_qn ? module_qn : "?");
}

extern const CBMType *cbm_rust_ts_parse_budgeted_type_text(
    CBMArena *, const char *, const char *, void (*)(const char *));

static const CBMType *parse_ts_type_text(CBMArena *arena, const char *text, const char *module_qn) {
    return cbm_rust_ts_parse_budgeted_type_text(arena, text, module_qn, ts_warn_type_text_budget);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_ts_lsp_test_parse_type_text(CBMArena *arena, const char *text,
                                              const char *module_qn) {
    return parse_ts_type_text(arena, text, module_qn);
}

void cbm_ts_lsp_test_reset_work_budget(size_t len, const char *override) {
    cbm_rust_ts_reset_type_budget(len, override);
}

#endif

typedef struct {
    const char *module_qn;
} CBMTSLSPSignatureParserContext;

static const CBMType *cbm_ts_lsp_parse_signature_param_text(CBMArena *arena, const char *text,
                                                            void *parser_ctx) {
    const CBMTSLSPSignatureParserContext *ctx = (const CBMTSLSPSignatureParserContext *)parser_ctx;
    const char *module_qn = ctx && ctx->module_qn ? ctx->module_qn : "";
    return parse_ts_type_text(arena, text, module_qn);
}

// ── Partial structural subtyping (relater) ────────────────────────────────────
//
// Answers `is A assignable to B?` for the subset of TS types we support. Modeled
// loosely on typescript-go's `internal/checker/relater.go` but limited to the cases
// that matter for call-edge resolution. NOT a full type-checker — many edge cases
// return false rather than recursing into undecidable territory.
//
// Used by:
// - Conditional type evaluation (`T extends U ? X : Y`)
// - Generic constraint checks (`<T extends Animal>`)
// - Future overload-by-types refinement
//
// Rules implemented:
// - any/unknown/never on either side: liberal acceptance
// - NAMED == NAMED: equal QN OR walk the source's `embedded_types` (extends chain)
// - BUILTIN: identical name; LITERAL("string", X) ≤ BUILTIN("string"), etc.
// - TUPLE: same arity, element-wise
// - UNION source: every member assignable to target
// - UNION target: source assignable to any member
// - INTERSECTION source: any member assignable to target
// - INTERSECTION target: source assignable to all members
// - FUNC: param contravariance, return covariance, parameter-count tolerance
// - TEMPLATE: same name + each arg assignable
// - TYPE_PARAM: same name → true; otherwise check constraint when known
// - ALIAS: resolve and recurse
// - any UNKNOWN type: false
//
// Cycle/depth guard: max 64 nested calls. Pair-cache keyed on pointer identity
// (sufficient given arena-stable types within a single resolver pass).

typedef struct {
    const CBMType *type;
    unsigned int kind;
    const char *name;
    const char *value;
    const CBMType **children;
    int count;
    const CBMType **returns;
} TSRelaterTypeView;

_Static_assert(CBM_TYPE_NAMED == 1 && CBM_TYPE_FUNC == 6 && CBM_TYPE_BUILTIN == 9 &&
                   CBM_TYPE_TUPLE == 10 && CBM_TYPE_TYPE_PARAM == 11 && CBM_TYPE_TEMPLATE == 14 &&
                   CBM_TYPE_UNION == 16 && CBM_TYPE_INTERSECTION == 21 && CBM_TYPE_TS_LITERAL == 22 &&
                   CBM_TYPE_INFER == 28,
               "Rust TypeScript relater type tags match CBMTypeKind");

static TSRelaterTypeView ts_type_view(const CBMType *type) {
    if (!type)
        return (TSRelaterTypeView){0};

    TSRelaterTypeView view = {.type = type, .kind = type->kind};
    switch (type->kind) {
    case CBM_TYPE_NAMED:
        view.name = type->data.named.qualified_name;
        break;
    case CBM_TYPE_BUILTIN:
        view.name = type->data.builtin.name;
        break;
    case CBM_TYPE_TYPE_PARAM:
        view.name = type->data.type_param.name;
        break;
    case CBM_TYPE_INFER:
        view.name = type->data.infer.name;
        break;
    case CBM_TYPE_TS_LITERAL:
        view.name = type->data.literal_ts.tag;
        view.value = type->data.literal_ts.value;
        break;
    case CBM_TYPE_TUPLE:
        view.children = type->data.tuple.elems;
        view.count = type->data.tuple.count;
        break;
    case CBM_TYPE_TEMPLATE:
        view.name = type->data.template_type.template_name;
        view.children = type->data.template_type.template_args;
        view.count = type->data.template_type.arg_count;
        break;
    case CBM_TYPE_UNION:
    case CBM_TYPE_INTERSECTION:
        view.children = type->data.union_type.members;
        view.count = type->data.union_type.count;
        break;
    case CBM_TYPE_FUNC:
        view.children = type->data.func.param_types;
        view.returns = type->data.func.return_types;
        break;
    default:
        break;
    }
    return view;
}

static TSRelaterTypeView ts_relater_type_view(const CBMType *type) {
    if (type && type->kind == CBM_TYPE_ALIAS)
        type = cbm_type_resolve_alias(type);
    return ts_type_view(type);
}

static const char *const *ts_relater_embedded_types(const void *registry, const char *qn) {
    const CBMRegisteredType *type = cbm_registry_lookup_type(registry, qn);
    return type ? type->embedded_types : NULL;
}

extern bool cbm_rust_ts_is_assignable(const void *registry, const CBMType *a, const CBMType *b,
                                    TSRelaterTypeView (*view_type)(const CBMType *),
                                    const char *const *(*embedded_types)(const void *,
                                                                        const char *));

static bool ts_is_assignable(TSLSPContext *ctx, const CBMType *a, const CBMType *b) {
    return ctx && cbm_rust_ts_is_assignable(ctx->registry, a, b, ts_relater_type_view,
                                          ts_relater_embedded_types);
}

#ifdef CBM_ENABLE_TEST_SEAMS
bool cbm_ts_lsp_test_is_assignable(TSLSPContext *ctx, const CBMType *a, const CBMType *b) {
    return ts_is_assignable(ctx, a, b);
}
#endif

// ── Type evaluation ───────────────────────────────────────────────────────────

typedef struct {
    const CBMType *check;
    const CBMType *extends;
    const CBMType *yes;
    const CBMType *no;
} TSConditionalParts;

static TSConditionalParts ts_conditional_parts(const CBMType *type) {
    if (!type || type->kind != CBM_TYPE_CONDITIONAL)
        return (TSConditionalParts){0};
    return (TSConditionalParts){type->data.conditional.check, type->data.conditional.extends,
                                type->data.conditional.true_branch,
                                type->data.conditional.false_branch};
}

static bool ts_conditional_assignable(void *context, const CBMType *left, const CBMType *right) {
    return ts_is_assignable(context, left, right);
}

extern const CBMType *cbm_rust_ts_eval_conditional(
    CBMArena *arena, void *context, const CBMType *type, int depth,
    TSRelaterTypeView (*read_type)(const CBMType *),
    TSConditionalParts (*read_conditional)(const CBMType *),
    bool (*assignable)(void *, const CBMType *, const CBMType *));

static const CBMType *eval_conditional(TSLSPContext *ctx, const CBMType *type, int depth) {
    return cbm_rust_ts_eval_conditional(ctx->arena, ctx, type, depth, ts_type_view,
                                      ts_conditional_parts, ts_conditional_assignable);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_ts_lsp_test_eval_conditional(TSLSPContext *ctx, const CBMType *type, int depth) {
    return eval_conditional(ctx, type, depth);
}
#endif

_Static_assert(CBM_TYPE_ALIAS == 15 && CBM_TYPE_CONDITIONAL == 26,
               "Rust TypeScript simplify type tags match C");

extern const CBMType *cbm_rust_ts_simplify_type(
    void *, CBMArena *, const CBMTypeRegistry *, const CBMType *,
    TSRelaterTypeView (*)(const CBMType *), const CBMType *(*)(void *, const CBMType *, int),
    const char *(*)(const CBMRegisteredType *));

static const CBMType *ts_simplify_conditional(void *context, const CBMType *type, int depth) {
    return eval_conditional(context, type, depth);
}

static const char *ts_simplify_alias(const CBMRegisteredType *row) {
    return row->alias_of;
}

static const CBMType *simplify_type(TSLSPContext *ctx, const CBMType *type) {
    return ctx ? cbm_rust_ts_simplify_type(ctx, ctx->arena, ctx->registry, type, ts_type_view,
                                          ts_simplify_conditional, ts_simplify_alias)
               : type;
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_ts_lsp_test_simplify(TSLSPContext *ctx, const CBMType *type) {
    return simplify_type(ctx, type);
}
#endif

_Static_assert(offsetof(CBMScope, parent) == 0,
               "Rust reads the lexical parent from the native scope prefix");

typedef struct {
    void *native;
    CBMArena *arena;
    const CBMScope *scope;
    const CBMTypeRegistry *registry;
    const char *module_qn;
    const char **import_names;
    const char **import_modules;
    int import_count;
    const char **alias_names;
    const char **alias_exports;
    int alias_count;
    const char *(*join)(CBMArena *, const char *, const char *);
    int (*import_row)(void *, const char *, int);
    const CBMType *(*signature)(const CBMRegisteredFunc *);
} TSSymbolContext;

static const char *ts_symbol_join(CBMArena *arena, const char *scope, const char *name) {
    return cbm_arena_sprintf(arena, "%s.%s", scope, name);
}

static int ts_symbol_import_row(void *native, const char *name, int after) {
    TSLSPContext *ctx = native;
    return after < 0 ? ts_import_first(ctx, name) : ts_import_next(ctx, name, after);
}

static const CBMType *ts_symbol_signature(const CBMRegisteredFunc *function) {
    return function ? function->signature : NULL;
}

static TSSymbolContext ts_symbol_context(TSLSPContext *ctx) {
    return (TSSymbolContext){
        .native = ctx,
        .arena = ctx->arena,
        .scope = ctx->current_scope,
        .registry = ctx->registry,
        .module_qn = ctx->module_qn,
        .import_names = ctx->import_local_names,
        .import_modules = ctx->import_module_qns,
        .import_count = ctx->import_count,
        .alias_names = ctx->import_alias_locals,
        .alias_exports = ctx->import_alias_exports,
        .alias_count = ctx->import_alias_count,
        .join = ts_symbol_join,
        .import_row = ts_symbol_import_row,
        .signature = ts_symbol_signature,
    };
}

extern const CBMType *cbm_rust_ts_type_of_identifier(const TSSymbolContext *ctx, const char *name);
extern const char *cbm_rust_ts_builtin_wrapper_class(const char *name);

enum { TS_USAGE_POINTER_BYTES = 2 * sizeof(const char *) };
_Static_assert(sizeof(CBMUsage) == TS_USAGE_POINTER_BYTES + 24 &&
               offsetof(CBMUsage, site_start_byte) == TS_USAGE_POINTER_BYTES + 4 &&
               offsetof(CBMUsage, kind) == TS_USAGE_POINTER_BYTES + 12 &&
               offsetof(CBMUsage, may_be_call_reference) == TS_USAGE_POINTER_BYTES + 20 &&
               offsetof(CBMUsage, semantic_reference_blocked) == TS_USAGE_POINTER_BYTES + 21 &&
               offsetof(CBMUsage, semantic_reference_local_shadow) == TS_USAGE_POINTER_BYTES + 22 &&
               CBM_USAGE_VALUE == 0, "Rust TypeScript usage layout matches C");

extern void cbm_rust_ts_block_shadowed_usage(const CBMScope *, CBMUsage *, int, const char *,
                                             const char *, TSNode);

static void ts_block_shadowed_reference_usage(TSLSPContext *ctx, const char *name, TSNode site) {
    if (ctx && ctx->usages)
        cbm_rust_ts_block_shadowed_usage(ctx->current_scope, ctx->usages->items, ctx->usages->count,
                                         name, ctx->enclosing_func_qn, site);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_block_shadow(TSLSPContext *ctx, const char *name, TSNode site) {
    ts_block_shadowed_reference_usage(ctx, name, site);
}
#endif

static const CBMType *type_of_identifier(TSLSPContext *ctx, const char *name) {
    if (!ctx)
        return cbm_type_unknown();
    TSSymbolContext native = ts_symbol_context(ctx);
    return cbm_rust_ts_type_of_identifier(&native, name);
}

// Map BUILTIN type names to their wrapper class for method dispatch.
// `"x".split(...)` works because TS treats string primitives as having String prototype.
static const char *builtin_wrapper_class(const char *builtin_name) {
    return cbm_rust_ts_builtin_wrapper_class(builtin_name);
}

_Static_assert(CBM_TYPE_OBJECT_LIT == 27, "Rust TypeScript object literal tag matches C");

typedef struct {
    const char **names;
    const CBMType **types;
} TSMemberFields;

typedef struct {
    TSMemberFields fields;
    const char **method_names;
    const char **method_qns;
    const char **parents;
    const char **parameters;
} TSRegisteredMembers;

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    TSRelaterTypeView (*read_type)(const CBMType *);
    const CBMType *(*simplify)(TSLSPContext *, const CBMType *);
    const char *(*wrapper)(const char *);
    TSRegisteredMembers (*read_registered)(const CBMRegisteredType *);
    TSMemberFields (*read_object)(const CBMType *);
    const CBMType *(*signature)(const CBMRegisteredFunc *);
    void (*debug)(int, const char *, const char *);
    void (*allocation_failure)(void);
} TSMemberLookupContext;

static TSRegisteredMembers ts_member_registered_view(const CBMRegisteredType *row) {
    return (TSRegisteredMembers){
        .fields = {.names = row->field_names, .types = row->field_types},
        .method_names = row->method_names,
        .method_qns = row->method_qns,
        .parents = row->embedded_types,
        .parameters = row->type_param_names,
    };
}

static TSMemberFields ts_member_object_view(const CBMType *type) {
    return (TSMemberFields){type->data.object_lit.prop_names, type->data.object_lit.prop_types};
}

static void ts_member_debug(int kind, const char *qn, const char *method) {
    fprintf(stderr, "[ts_lsp] lookup_method: recv_kind=%d recv_qn=%s method=%s\n",
            kind, qn ? qn : "(null)", method);
}

static void ts_member_allocation_failure(void) {
    fprintf(stderr, "[tslsp] lookup visited allocation failed\n");
}

static TSMemberLookupContext ts_member_lookup_context(TSLSPContext *ctx) {
    return (TSMemberLookupContext){
        .native = ctx,
        .arena = ctx->arena,
        .registry = ctx->registry,
        .read_type = ts_type_view,
        .simplify = simplify_type,
        .wrapper = builtin_wrapper_class,
        .read_registered = ts_member_registered_view,
        .read_object = ts_member_object_view,
        .signature = ts_symbol_signature,
        .debug = ctx->debug ? ts_member_debug : NULL,
        .allocation_failure = ts_member_allocation_failure,
    };
}

extern const CBMType *cbm_rust_ts_lookup_member(const TSMemberLookupContext *ctx,
                                                const CBMType *recv, const char *name,
                                                int *steps);
extern const CBMRegisteredFunc *cbm_rust_ts_lookup_method(const TSMemberLookupContext *ctx,
                                                          const CBMType *recv, const char *name,
                                                          int *steps);
extern const CBMType *cbm_rust_ts_unwrap_passthrough_template(const CBMType *type,
                                                              TSRelaterTypeView (*view)(const CBMType *));
extern const CBMType *cbm_rust_ts_eval_keyof(const TSMemberLookupContext *ctx,
                                              const CBMType *operand);
extern const CBMType *cbm_rust_ts_eval_indexed_access(const TSMemberLookupContext *ctx,
                                                       const CBMType *object, const CBMType *key,
                                                       int *steps);

static const CBMType *lookup_member_type(TSLSPContext *ctx, const CBMType *recv, const char *name) {
    int steps = 1;
    const CBMType *result = cbm_type_unknown();
    if (ctx) {
        TSMemberLookupContext native = ts_member_lookup_context(ctx);
        result = cbm_rust_ts_lookup_member(&native, recv, name, &steps);
    }
#ifdef CBM_ENABLE_TEST_SEAMS
    if (steps > g_ts_max_member_lookup_steps)
        g_ts_max_member_lookup_steps = steps;
#endif
    return result;
}

static const CBMRegisteredFunc *lookup_method(TSLSPContext *ctx, const CBMType *recv,
                                              const char *method_name) {
    int steps = 1;
    const CBMRegisteredFunc *result = NULL;
    if (ctx) {
        TSMemberLookupContext native = ts_member_lookup_context(ctx);
        result = cbm_rust_ts_lookup_method(&native, recv, method_name, &steps);
    }
#ifdef CBM_ENABLE_TEST_SEAMS
    if (steps > g_ts_max_method_lookup_steps)
        g_ts_max_method_lookup_steps = steps;
#endif
    return result;
}

static const CBMType *unwrap_passthrough_template(const CBMType *type) {
    return cbm_rust_ts_unwrap_passthrough_template(type, ts_type_view);
}

static const CBMType *eval_keyof(TSLSPContext *ctx, const CBMType *operand) {
    if (!ctx)
        return cbm_type_unknown();
    TSMemberLookupContext native = ts_member_lookup_context(ctx);
    return cbm_rust_ts_eval_keyof(&native, operand);
}

static const CBMType *eval_indexed_access(TSLSPContext *ctx, const CBMType *object,
                                          const CBMType *key) {
    if (!ctx)
        return cbm_type_unknown();
    int steps = 0;
    TSMemberLookupContext native = ts_member_lookup_context(ctx);
    const CBMType *result = cbm_rust_ts_eval_indexed_access(&native, object, key, &steps);
#ifdef CBM_ENABLE_TEST_SEAMS
    if (steps > g_ts_max_member_lookup_steps)
        g_ts_max_member_lookup_steps = steps;
#endif
    return result;
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_ts_lsp_test_eval_member_type(TSLSPContext *ctx, const CBMType *object,
                                                const CBMType *key, bool keyof) {
    return keyof ? eval_keyof(ctx, object) : eval_indexed_access(ctx, object, key);
}
#endif

extern const CBMRegisteredFunc *cbm_rust_ts_method_overload(
    TSLSPContext *ctx, const CBMTypeRegistry *registry, const CBMRegisteredFunc *fallback,
    const char *receiver, const char *name, TSNode args);
extern const CBMRegisteredFunc *cbm_rust_ts_symbol_overload(
    TSLSPContext *ctx, CBMArena *arena, const CBMTypeRegistry *registry,
    const char *module_qn, const char *name, TSNode args);

/* First lookup preserves wrapper, alias, inheritance, template, and union traversal.
 * Its receiver identifies the concrete overload set for the Rust selector. */
static const CBMRegisteredFunc *ts_lookup_method_for_call(TSLSPContext *ctx, const CBMType *recv,
                                                          const char *method_name, TSNode args) {
    const CBMRegisteredFunc *fallback = lookup_method(ctx, recv, method_name);
    if (!fallback)
        return NULL;
    return cbm_rust_ts_method_overload(ctx, ctx->registry, fallback, fallback->receiver_type,
                                        method_name, args);
}

static const CBMRegisteredFunc *ts_lookup_symbol_for_call(TSLSPContext *ctx, const char *module_qn,
                                                          const char *symbol_name, TSNode args) {
    return ctx ? cbm_rust_ts_symbol_overload(ctx, ctx->arena, ctx->registry, module_qn,
                                              symbol_name, args) : NULL;
}

extern const CBMType *cbm_rust_ts_new_expression_type(const TSSymbolContext *ctx,
                                                       const char *source, TSNode node);
extern const CBMRegisteredFunc *cbm_rust_ts_lookup_namespace_call(
    const TSSymbolContext *ctx, const char *object, const char *method, TSNode args,
    bool *matched, const CBMRegisteredFunc *(*resolve)(TSLSPContext *, const char *,
                                                        const char *, TSNode));

static const CBMType *ts_new_expression_type(TSLSPContext *ctx, TSNode node) {
    TSSymbolContext native = ts_symbol_context(ctx);
    return cbm_rust_ts_new_expression_type(&native, ctx->source, node);
}

static const CBMRegisteredFunc *ts_lookup_namespace_call(TSLSPContext *ctx, const char *object_name,
                                                          const char *method_name, TSNode args,
                                                          bool *out_is_import) {
    TSSymbolContext native;
    if (ctx)
        native = ts_symbol_context(ctx);
    return cbm_rust_ts_lookup_namespace_call(ctx ? &native : NULL, object_name, method_name,
                                               args, out_is_import, ts_lookup_symbol_for_call);
}

static const CBMType *ts_signature_for_call(TSLSPContext *ctx, TSNode function, TSNode args);

typedef struct {
    TSRelaterTypeView (*view)(const CBMType *);
    const CBMType *(*evaluate)(TSLSPContext *, TSNode);
    const CBMType *(*identifier)(TSLSPContext *, const char *);
    const CBMType *(*member)(TSLSPContext *, const CBMType *, const char *);
    const CBMType *(*new_expression)(TSLSPContext *, TSNode);
    const CBMType *(*signature_for_call)(TSLSPContext *, TSNode, TSNode);
    const CBMType *(*parse_type_text)(CBMArena *, const char *, const char *);
    const char *const *(*embedded_types)(const void *, const char *);
    void (*debug_call)(const char *, int);
    void (*debug_return)(int, const char *);
} TSExpressionOps;

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const char *source;
    const char *module;
    const char *class;
    const CBMTypeRegistry *registry;
    bool debug;
} TSExpressionInput;

static void ts_expression_debug_call(const char *kind, int signature_kind) {
    fprintf(stderr, "[ts_lsp] eval call_expression: fn_kind=%s fn_type_kind=%d\n",
            kind, signature_kind);
}

static void ts_expression_debug_return(int kind, const char *qn) {
    fprintf(stderr, "[ts_lsp]   returns kind=%d qn=%s\n", kind, qn ? qn : "(null)");
}

static const TSExpressionOps ts_expression_ops = {
    .view = ts_type_view,
    .evaluate = ts_eval_expr_type,
    .identifier = type_of_identifier,
    .member = lookup_member_type,
    .new_expression = ts_new_expression_type,
    .signature_for_call = ts_signature_for_call,
    .parse_type_text = parse_ts_type_text,
    .embedded_types = ts_relater_embedded_types,
    .debug_call = ts_expression_debug_call,
    .debug_return = ts_expression_debug_return,
};

static void ts_warn_eval_budget(void) {
    fprintf(stderr, "  [tslsp] expression-eval budget exhausted; degrading to unknown\n");
}

typedef struct {
    struct TsEvalMemo **memo;
    int *depth;
} TSExpressionState;

extern const CBMType *cbm_rust_ts_eval_expression_guarded(
    const TSExpressionInput *, const TSExpressionOps *, TSNode, const TSExpressionState *,
    void (*)(void));

const CBMType *ts_eval_expr_type(TSLSPContext *ctx, TSNode node) {
    if (!ctx)
        return cbm_type_unknown();
    const TSExpressionInput input = {ctx, ctx->arena, ctx->source, ctx->module_qn,
                                     ctx->enclosing_class_qn, ctx->registry, ctx->debug};
    const TSExpressionState state = {&ctx->eval_memo, &ctx->eval_depth};
    return cbm_rust_ts_eval_expression_guarded(&input, &ts_expression_ops, node, &state,
                                               ts_warn_eval_budget);
}

// Walk a parsed type and replace NAMED references whose bare name matches a known
// import binding. Recurses through TEMPLATE / UNION / INTERSECTION compound kinds.
//
// Join the import's qualified name with the exported name. If the import
// already ends in the exported name, keep it unless the registry has the joined name.
extern const CBMType *cbm_rust_ts_rewrite_import_types(
    const TSSymbolContext *ctx, const CBMType *type,
    TSRelaterTypeView (*view_type)(const CBMType *));

static const CBMType *resolve_type_with_imports(TSLSPContext *ctx, const CBMType *type) {
    if (!ctx || !type)
        return type;
    TSSymbolContext symbols = ts_symbol_context(ctx);
    return cbm_rust_ts_rewrite_import_types(&symbols, type, ts_type_view);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_ts_lsp_test_rewrite_import_types(TSLSPContext *ctx, const CBMType *type) {
    return resolve_type_with_imports(ctx, type);
}
#endif

const CBMType *ts_parse_type_node(TSLSPContext *ctx, TSNode node) {
    if (!ctx || ts_node_is_null(node))
        return cbm_type_unknown();
    char *text = node_text(ctx, node);
    const CBMType *parsed = parse_ts_type_text(ctx->arena, text, ctx->module_qn);
    return resolve_type_with_imports(ctx, parsed);
}

// ── Statement processing ──────────────────────────────────────────────────────

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const char *source;
    CBMScope *scope;
} TSBindingInput;

typedef struct {
    TSRelaterTypeView (*view_type)(const CBMType *);
    const CBMType *(*evaluate)(TSLSPContext *, TSNode);
    const CBMType *(*parse_type)(TSLSPContext *, TSNode);
    const CBMType *(*member)(TSLSPContext *, const CBMType *, const char *);
} TSBindingOps;

static const TSBindingOps ts_binding_ops = {
    .view_type = ts_type_view,
    .evaluate = ts_eval_expr_type,
    .parse_type = ts_parse_type_node,
    .member = lookup_member_type,
};

extern void cbm_rust_ts_bind_node(const TSBindingInput *, const TSBindingOps *, TSNode, bool);

static void ts_bind_node(TSLSPContext *ctx, TSNode node, bool parameter) {
    TSBindingInput input = {ctx, ctx->arena, ctx->source, ctx->current_scope};
    cbm_rust_ts_bind_node(&input, &ts_binding_ops, node, parameter);
}

static void bind_parameter(TSLSPContext *ctx, TSNode node) {
    ts_bind_node(ctx, node, true);
}

void ts_process_statement(TSLSPContext *ctx, TSNode node) {
    if (ctx)
        ts_bind_node(ctx, node, false);
}

// ── Call resolution + tree walk ───────────────────────────────────────────────

typedef struct {
    TSRelaterTypeView (*view_type)(const CBMType *);
    const CBMType *(*evaluate)(TSLSPContext *, TSNode);
    const CBMType *(*simplify)(TSLSPContext *, const CBMType *);
    const CBMType *(*unwrap)(const CBMType *);
    const CBMRegisteredFunc *(*lookup_method)(TSLSPContext *, const CBMType *, const char *);
    const CBMRegisteredFunc *(*method_for_call)(TSLSPContext *, const CBMType *, const char *,
                                                TSNode);
    const CBMRegisteredFunc *(*symbol_for_call)(TSLSPContext *, const char *, const char *, TSNode);
    const CBMRegisteredFunc *(*namespace_call)(TSLSPContext *, const char *, const char *, TSNode,
                                                bool *);
    void (*mark_shadow)(TSLSPContext *, const char *, TSNode);
    void (*emit)(TSLSPContext *, const char *, const char *, float, const char *, TSNode,
                 unsigned int);
} TSResolveCallOps;

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const char *source;
    const TSSymbolContext *symbols;
    bool has_caller;
    bool cross_file;
} TSResolveCallInput;

static const TSResolveCallOps ts_resolve_call_ops = {
    .view_type = ts_type_view,
    .evaluate = ts_eval_expr_type,
    .simplify = simplify_type,
    .unwrap = unwrap_passthrough_template,
    .lookup_method = lookup_method,
    .method_for_call = ts_lookup_method_for_call,
    .symbol_for_call = ts_lookup_symbol_for_call,
    .namespace_call = ts_lookup_namespace_call,
    .mark_shadow = ts_block_shadowed_reference_usage,
    .emit = ts_emit_rust,
};

extern void cbm_rust_ts_resolve_call(const TSResolveCallInput *input, const TSResolveCallOps *ops,
                                       TSNode call, bool references);

static TSResolveCallInput ts_resolve_call_input(TSLSPContext *ctx, const TSSymbolContext *symbols) {
    return (TSResolveCallInput){
        .native = ctx,
        .arena = ctx->arena,
        .source = ctx->source,
        .symbols = symbols,
        .has_caller = ctx->enclosing_func_qn != NULL,
        .cross_file = ctx->cross_file_mode,
    };
}

static void ts_resolve_call_rust(TSLSPContext *ctx, TSNode call, bool references) {
    if (!ctx)
        return;
    TSSymbolContext symbols = ts_symbol_context(ctx);
    TSResolveCallInput input = ts_resolve_call_input(ctx, &symbols);
    cbm_rust_ts_resolve_call(&input, &ts_resolve_call_ops, call, references);
}

typedef struct {
    const CBMType *type;
    const char *receiver;
} TSMethodSignature;

typedef struct {
    const char *owner;
    const char **names;
} TSRegisteredParameters;

typedef struct {
    TSMethodSignature (*method)(const CBMRegisteredFunc *);
    TSRegisteredParameters (*parameters)(const CBMRegisteredType *);
    const CBMType *(*member_type)(TSLSPContext *, const CBMType *, const char *);
} TSCallSignatureOps;

static TSMethodSignature ts_call_method_signature(const CBMRegisteredFunc *row) {
    return (TSMethodSignature){row->signature, row->receiver_type};
}

static TSRegisteredParameters ts_call_registered_parameters(const CBMRegisteredType *row) {
    return (TSRegisteredParameters){row->qualified_name, row->type_param_names};
}

static const TSCallSignatureOps ts_call_signature_ops = {
    .method = ts_call_method_signature,
    .parameters = ts_call_registered_parameters,
    .member_type = lookup_member_type,
};

extern const CBMType *cbm_rust_ts_call_signature(
    const TSResolveCallInput *, const TSResolveCallOps *, const TSCallSignatureOps *, TSNode,
    TSNode);

static const CBMType *ts_signature_for_call(TSLSPContext *ctx, TSNode function, TSNode args) {
    if (!ctx || ts_node_is_null(function))
        return NULL;
    TSSymbolContext symbols = ts_symbol_context(ctx);
    TSResolveCallInput input = ts_resolve_call_input(ctx, &symbols);
    return cbm_rust_ts_call_signature(&input, &ts_resolve_call_ops, &ts_call_signature_ops,
                                       function, args);
}

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const char *source;
    const CBMScope *scope;
    const CBMTypeRegistry *registry;
    TSRelaterTypeView (*view_type)(const CBMType *);
    TSMemberFields (*fields)(const CBMRegisteredType *);
    const CBMType *(*parse_class)(TSLSPContext *, const char *);
} TSNarrowingContext;

static TSMemberFields ts_narrowing_fields(const CBMRegisteredType *row) {
    return (TSMemberFields){row->field_names, row->field_types};
}

static const CBMType *ts_narrowing_class(TSLSPContext *ctx, const char *name) {
    return resolve_type_with_imports(ctx, parse_ts_type_text(ctx->arena, name, ctx->module_qn));
}

static TSNarrowingContext ts_narrowing_context(TSLSPContext *ctx) {
    return (TSNarrowingContext){
        .native = ctx,
        .arena = ctx->arena,
        .source = ctx->source,
        .scope = ctx->current_scope,
        .registry = ctx->registry,
        .view_type = ts_type_view,
        .fields = ts_narrowing_fields,
        .parse_class = ts_narrowing_class,
    };
}

extern void cbm_rust_ts_resolve_jsx(const TSResolveCallInput *input,
                                       const TSResolveCallOps *ops, TSNode element);

static void resolve_jsx_element(TSLSPContext *ctx, TSNode element) {
    if (!ctx->jsx_mode)
        return;
    TSSymbolContext symbols = ts_symbol_context(ctx);
    TSResolveCallInput input = ts_resolve_call_input(ctx, &symbols);
    cbm_rust_ts_resolve_jsx(&input, &ts_resolve_call_ops, element);
}

typedef struct {
    void (*process)(TSLSPContext *, TSNode);
    CBMScope *(*current_scope)(TSLSPContext *);
    void (*push_binding)(TSLSPContext *, const char *, const CBMType *);
    void (*restore_scope)(TSLSPContext *, CBMScope *);
} TSFlowOps;

static CBMScope *ts_flow_scope(TSLSPContext *ctx) {
    return ctx->current_scope;
}

static void ts_flow_push_binding(TSLSPContext *ctx, const char *name, const CBMType *type) {
    ctx->current_scope = cbm_scope_push(ctx->arena, ctx->current_scope);
    cbm_scope_bind(ctx->current_scope, name, type);
}

static void ts_flow_restore_scope(TSLSPContext *ctx, CBMScope *scope) {
    ctx->current_scope = scope;
}

static const TSFlowOps ts_flow_ops = {
    .process = process_node,
    .current_scope = ts_flow_scope,
    .push_binding = ts_flow_push_binding,
    .restore_scope = ts_flow_restore_scope,
};

extern void cbm_rust_ts_process_flow(const TSNarrowingContext *, TSNode, const TSFlowOps *, bool);

static void ts_process_flow(TSLSPContext *ctx, TSNode node, bool switch_case) {
    TSNarrowingContext input = ts_narrowing_context(ctx);
    cbm_rust_ts_process_flow(&input, node, &ts_flow_ops, switch_case);
}

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const char *source;
    bool jsx;
} TSNodeWalkInput;

typedef struct {
    CBMScope *(*push_scope)(TSLSPContext *);
    void (*restore_scope)(TSLSPContext *, CBMScope *);
    const char *(*current_module)(TSLSPContext *);
    void (*set_module)(TSLSPContext *, const char *);
    const char *(*join)(CBMArena *, const char *, const char *);
    void (*process_statement)(TSLSPContext *, TSNode);
    void (*resolve_call)(TSLSPContext *, TSNode, bool);
    const CBMType *(*signature_for_call)(TSLSPContext *, TSNode, TSNode);
    TSRelaterTypeView (*view_type)(const CBMType *);
    void (*resolve_jsx)(TSLSPContext *, TSNode);
    void (*process_flow)(TSLSPContext *, TSNode, bool);
    void (*bind_parameter)(TSLSPContext *, TSNode);
    void (*process_function)(TSLSPContext *, TSNode, const char *, const char *);
    const CBMType *(*parse_type)(TSLSPContext *, TSNode);
    void (*bind)(TSLSPContext *, const char *, const CBMType *);
} TSNodeWalkOps;

static CBMScope *ts_walk_push_scope(TSLSPContext *ctx) {
    CBMScope *saved = ctx->current_scope;
    ctx->current_scope = cbm_scope_push(ctx->arena, saved);
    return saved;
}

static const char *ts_walk_current_module(TSLSPContext *ctx) {
    return ctx->module_qn;
}

static void ts_walk_set_module(TSLSPContext *ctx, const char *module_qn) {
    ctx->module_qn = module_qn;
}

static void ts_walk_bind(TSLSPContext *ctx, const char *name, const CBMType *type) {
    cbm_scope_bind(ctx->current_scope, name, type);
}

static const TSNodeWalkOps ts_node_walk_ops = {
    .push_scope = ts_walk_push_scope,
    .restore_scope = ts_flow_restore_scope,
    .current_module = ts_walk_current_module,
    .set_module = ts_walk_set_module,
    .join = ts_symbol_join,
    .process_statement = ts_process_statement,
    .resolve_call = ts_resolve_call_rust,
    .signature_for_call = ts_signature_for_call,
    .view_type = ts_type_view,
    .resolve_jsx = resolve_jsx_element,
    .process_flow = ts_process_flow,
    .bind_parameter = bind_parameter,
    .process_function = process_function_body,
    .parse_type = ts_parse_type_node,
    .bind = ts_walk_bind,
};

extern void cbm_rust_ts_process_node(const TSNodeWalkInput *, TSNode, const TSNodeWalkOps *);

static void process_node(TSLSPContext *ctx, TSNode node) {
    if (ctx && !ts_node_is_null(node)) {
        TSNodeWalkInput input = {ctx, ctx->arena, ctx->source, ctx->jsx_mode};
        cbm_rust_ts_process_node(&input, node, &ts_node_walk_ops);
    }
}

typedef struct {
    CBMScope *scope;
    const char *function;
    const char *class_qn;
} TSFileWalkFrame;

typedef struct {
    const char **names;
    const CBMType **types;
} TSFileSignatureParameters;

typedef struct {
    const char *(*module)(TSLSPContext *);
    const char *(*qualify)(CBMArena *, const char *, const char *);
    TSFileWalkFrame (*enter)(TSLSPContext *, const char *, const char *);
    void (*leave)(TSLSPContext *, TSFileWalkFrame);
    void (*annotation)(TSLSPContext *, TSNode);
    void (*statement)(TSLSPContext *, TSNode);
    void (*process)(TSLSPContext *, TSNode);
    void (*bind)(TSLSPContext *, const char *, const CBMType *);
    const CBMType *(*lookup)(TSLSPContext *, const char *);
    TSFileSignatureParameters (*read_parameters)(const CBMRegisteredFunc *);
} TSFileWalkOps;

typedef struct {
    TSLSPContext *native;
    CBMArena *arena;
    const char *source;
    const CBMTypeRegistry *registry;
} TSFileWalkInput;

static TSFileWalkFrame ts_file_walk_enter(TSLSPContext *ctx, const char *name, const char *owner) {
    TSFileWalkFrame previous = {ctx->current_scope, ctx->enclosing_func_qn, ctx->enclosing_class_qn};
    ctx->current_scope = cbm_scope_push(ctx->arena, previous.scope);
    ctx->enclosing_func_qn = name;
    ctx->enclosing_class_qn = owner ? owner : previous.class_qn;
    return previous;
}

static void ts_file_walk_leave(TSLSPContext *ctx, TSFileWalkFrame previous) {
    ctx->enclosing_class_qn = previous.class_qn;
    ctx->enclosing_func_qn = previous.function;
    ctx->current_scope = previous.scope;
}

static const CBMType *ts_file_walk_lookup(TSLSPContext *ctx, const char *name) {
    return cbm_scope_lookup(ctx->current_scope, name);
}

static TSFileSignatureParameters ts_file_walk_parameters(const CBMRegisteredFunc *row) {
    const CBMType *type = row->signature;
    if (!type || type->kind != CBM_TYPE_FUNC)
        return (TSFileSignatureParameters){0};
    return (TSFileSignatureParameters){type->data.func.param_names, type->data.func.param_types};
}

static const TSFileWalkOps ts_file_walk_ops = {
    .module = ts_walk_current_module,
    .qualify = ts_symbol_join,
    .enter = ts_file_walk_enter,
    .leave = ts_file_walk_leave,
    .annotation = bind_parameter,
    .statement = ts_process_statement,
    .process = process_node,
    .bind = ts_walk_bind,
    .lookup = ts_file_walk_lookup,
    .read_parameters = ts_file_walk_parameters,
};

extern void cbm_rust_ts_process_function_body(const TSFileWalkInput *, const TSFileWalkOps *,
                                                TSNode, const char *, const char *);
extern void cbm_rust_ts_process_file(const TSFileWalkInput *, const TSFileWalkOps *, TSNode);

static void process_function_body(TSLSPContext *ctx, TSNode node, const char *name,
                                  const char *owner) {
    TSFileWalkInput input = {ctx, ctx->arena, ctx->source, ctx->registry};
    cbm_rust_ts_process_function_body(&input, &ts_file_walk_ops, node, name, owner);
}

void ts_lsp_process_file(TSLSPContext *ctx, TSNode root) {
    if (ctx && !ctx->dts_mode && !ts_node_is_null(root)) {
        TSFileWalkInput input = {ctx, ctx->arena, ctx->source, ctx->registry};
        cbm_rust_ts_process_file(&input, &ts_file_walk_ops, root);
    }
}

// ── Initialization ────────────────────────────────────────────────────────────

void ts_lsp_init(TSLSPContext *ctx, CBMArena *arena, const char *source, int source_len,
                 const CBMTypeRegistry *registry, const char *module_qn, bool js_mode,
                 bool jsx_mode, bool dts_mode, CBMResolvedCallArray *out) {
    if (!ctx)
        return;
#ifdef CBM_ENABLE_TEST_SEAMS
    g_ts_signature_lookup_work = 0;
    g_ts_max_member_lookup_steps = 0;
    g_ts_max_method_lookup_steps = 0;
#endif
    memset(ctx, 0, sizeof(TSLSPContext));
    ctx->arena = arena;
    ctx->source = source;
    ctx->source_len = source_len;
    ctx->registry = registry;
    ctx->module_qn = module_qn;
    ctx->resolved_calls = out;
    ctx->js_mode = js_mode;
    ctx->jsx_mode = jsx_mode;
    ctx->dts_mode = dts_mode;
    ctx->current_scope = arena ? cbm_scope_push(arena, NULL) : NULL;

    const char *debug_env = getenv("CBM_LSP_DEBUG");
    ctx->debug = (debug_env && debug_env[0]);
}

enum { TS_SCRATCH_ARENA_BLOCK = 4096 };

extern void cbm_rust_ts_add_import(CBMArena *, const char ***, const char ***, int *, int *,
                                    const char *, const char *, char *(*)(CBMArena *, const char *),
                                    void (*)(int));
extern void cbm_rust_ts_add_import_alias(CBMArena *, const char ***, const char ***, int *,
                                          size_t *, const char *, const char *);

#ifdef CBM_ENABLE_TEST_SEAMS
static void ts_import_record_copies(int count) {
    CBM_LSP_WORK(count);
}
#else
#define ts_import_record_copies NULL
#endif

void ts_lsp_add_import(TSLSPContext *ctx, const char *local, const char *module) {
    if (ctx && ctx->arena && local && module)
        cbm_rust_ts_add_import(ctx->arena, &ctx->import_local_names, &ctx->import_module_qns,
                              &ctx->import_count, &ctx->import_capacity, local, module,
                              cbm_arena_strdup, ts_import_record_copies);
}

static void ts_lsp_add_import_alias(void *context, const char *local, const char *exported) {
    TSLSPContext *ctx = context;
    cbm_rust_ts_add_import_alias(ctx->arena, &ctx->import_alias_locals, &ctx->import_alias_exports,
                                &ctx->import_alias_count, &ctx->import_alias_capacity, local, exported);
}

/* Record each `import { foo as bar }` binding of the file (#2297). The import
 * map holds only local bindings, so a renamed binding spelled `<module>.bar`,
 * named nothing, and every call through it lost its CALLS edge. Reading the
 * file's own import statements serves the per-file and both cross-file entry
 * points alike. `default as x` keeps today's local-name lookup (a default
 * import binds no exported member name); string export names and identity
 * aliases need no entry. Must run before the type passes, which resolve
 * imported type names. */
extern void cbm_rust_ts_collect_import_aliases(TSNode root, CBMArena *arena, const char *source,
                                               void *context,
                                               void (*emit)(void *, const char *, const char *));

static void ts_lsp_collect_import_aliases(TSLSPContext *ctx, TSNode root) {
    if (!ctx || !ctx->arena || ts_node_is_null(root) || ctx->import_count == 0)
        return;
    cbm_rust_ts_collect_import_aliases(root, ctx->arena, ctx->source, ctx,
                                      ts_lsp_add_import_alias);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_collect_import_aliases(TSLSPContext *ctx, TSNode root) {
    ts_lsp_collect_import_aliases(ctx, root);
}
#endif

// ── Stdlib seeds (Phase 5 will replace with generator) ────────────────────────

typedef struct {
    const char *qn;
    const CBMType **signature;
} TSStdlibMethodSlot;

typedef struct {
    const char *(*join)(CBMArena *, const char *, const char *);
    void (*add_type)(CBMTypeRegistry *, const char *, const char *, const char **, const char **,
                     const char **);
    void (*add_method)(CBMTypeRegistry *, const char *, const char *, const char *,
                       const CBMType *, int);
    TSStdlibMethodSlot (*method_at)(CBMTypeRegistry *, int);
} TSStdlibOps;

static void ts_stdlib_add_type(CBMTypeRegistry *reg, const char *qn, const char *name,
                               const char **params, const char **methods, const char **method_qns) {
    CBMRegisteredType row = {.qualified_name = qn, .short_name = name, .type_param_names = params,
                             .method_names = methods, .method_qns = method_qns};
    cbm_registry_add_type(reg, row);
}

static TSStdlibMethodSlot ts_stdlib_method_at(CBMTypeRegistry *reg, int index) {
    if (index >= reg->func_count)
        return (TSStdlibMethodSlot){0};
    CBMRegisteredFunc *row = &reg->funcs[index];
    return (TSStdlibMethodSlot){row->qualified_name, &row->signature};
}

static void ts_shape_add_method(CBMTypeRegistry *, const char *, const char *, const char *,
                                const CBMType *, int);

const TSStdlibOps cbm_ts_stdlib_ops = {
    .join = ts_symbol_join,
    .add_type = ts_stdlib_add_type,
    .add_method = ts_shape_add_method,
    .method_at = ts_stdlib_method_at,
};

// ── Single-file entry point ───────────────────────────────────────────────────

/* The next function after `row` (-1: the first) whose receiver is `owner`, in
 * registration order: by name over `receivers` when it could be listed, else by
 * a scan. */
static int ts_receiver_row_next(const CBMTypeRegistry *reg, CBMNameRows *rows, CBMArena *arena,
                                const char **receivers, const char *owner, int row) {
    if (receivers) {
        return row < 0 ? cbm_name_rows_first(rows, arena, receivers, reg->func_count, owner)
                       : cbm_name_rows_next(rows, receivers, reg->func_count, owner, row);
    }
    for (int fi = row + 1; fi < reg->func_count; fi++) {
        CBM_LSP_WORK(1);
        if (reg->funcs[fi].receiver_type && strcmp(reg->funcs[fi].receiver_type, owner) == 0)
            return fi;
    }
    return -1;
}

static void ts_walk_overflow(int top, uint32_t count, const char *walker) {
    char pending[24];
    snprintf(pending, sizeof(pending), "%llu", (unsigned long long)count + (unsigned)top);
    cbm_log_error("extract.walk_stack_alloc_failed", "walker", walker, "pending", pending);
}

typedef void (*TSWalkOverflow)(int, uint32_t, const char *);

#ifdef CBM_ENABLE_TEST_SEAMS
extern int cbm_rust_ts_walk_pending_count(int top, uint32_t count, const char *walker,
                                          TSWalkOverflow overflow);

int cbm_ts_lsp_test_walk_pending_count(int top, uint32_t count) {
    return cbm_rust_ts_walk_pending_count(top, count, "ts_lsp_test", ts_walk_overflow);
}
#endif

extern const CBMType *cbm_rust_ts_infer_return_from_body(
    TSLSPContext *ctx, TSNode body, const CBMType *(*evaluate)(TSLSPContext *, const TSNode *),
    TSWalkOverflow overflow);

static const CBMType *ts_eval_return_operand(TSLSPContext *ctx, const TSNode *node) {
    cbm_ffi_ts_node_written(node);
    return ts_eval_expr_type(ctx, *node);
}

static const CBMType *infer_return_type_from_body(TSLSPContext *ctx, TSNode body) {
    return cbm_rust_ts_infer_return_from_body(ctx, body, ts_eval_return_operand, ts_walk_overflow);
}

// These two AST passes patch the FIRST matching local registration, even when
// the general registry index prefers the last duplicate. Do not follow fallback
// or copy its entries into the overlay. The snapshot lives only across these
// passes, which mutate signatures but never append or rename registered funcs.
typedef struct {
    CBMRegisteredFunc **slots;
    size_t capacity;
} TSSignatureIndex;

_Static_assert(offsetof(CBMRegisteredFunc, qualified_name) == 0,
               "Rust reads the qualified name from the native function row prefix");

extern TSSignatureIndex cbm_rust_ts_signature_index(CBMRegisteredFunc *rows, int count,
                                                    size_t stride, unsigned long *work,
                                                    void *(*allocate)(size_t));
extern CBMRegisteredFunc *cbm_rust_ts_signature_func(CBMRegisteredFunc *rows, int count,
                                                     size_t stride, unsigned long *work,
                                                     const TSSignatureIndex *index,
                                                     const char *qn);

static unsigned long *ts_signature_work_counter(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    return &g_ts_signature_lookup_work;
#else
    return NULL;
#endif
}

static void *ts_signature_alloc(size_t bytes) {
    return cbm_alloc(CBM_MEM_CLASS_EXTRACT, bytes);
}

static TSSignatureIndex ts_signature_index(CBMTypeRegistry *reg) {
    return cbm_rust_ts_signature_index(reg->funcs, reg->func_count, sizeof(*reg->funcs),
                                        ts_signature_work_counter(), ts_signature_alloc);
}

static CBMRegisteredFunc *ts_signature_func(CBMTypeRegistry *reg, const TSSignatureIndex *index,
                                            const char *qn) {
    return cbm_rust_ts_signature_func(reg->funcs, reg->func_count, sizeof(*reg->funcs),
                                       ts_signature_work_counter(), index, qn);
}

#ifdef CBM_ENABLE_TEST_SEAMS
int cbm_ts_lsp_test_signature_func_index(CBMTypeRegistry *reg, const char *qn) {
    TSSignatureIndex index = ts_signature_index(reg);
    CBMRegisteredFunc *func = ts_signature_func(reg, &index, qn);
    int result = func ? (int)(func - reg->funcs) : -1;
    cbm_free(CBM_MEM_CLASS_EXTRACT, index.slots);
    return result;
}

int cbm_ts_lsp_test_signature_index_work(CBMTypeRegistry *reg, const char *qn,
                                         bool force_scan, unsigned long *work) {
    unsigned long initial_work = g_ts_signature_lookup_work;
    TSSignatureIndex index = {0};
    if (!force_scan)
        index = ts_signature_index(reg);
    CBMRegisteredFunc *func = ts_signature_func(reg, &index, qn);
    int result = func ? (int)(func - reg->funcs) : -1;
    cbm_free(CBM_MEM_CLASS_EXTRACT, index.slots);
    *work = g_ts_signature_lookup_work - initial_work;
    return result;
}
#endif

static void rebuild_signatures_from_ast(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg,
                                        const TSSignatureIndex *index);

static void convert_signature_type_params(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg,
                                          const TSSignatureIndex *index);

// Build once after shape registration, then release before later passes may
// grow the registry. This keeps per-file lookup storage out of the result arena.
static void refine_ast_signatures(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    TSSignatureIndex index = ts_signature_index(reg);
    rebuild_signatures_from_ast(ctx, root, reg, &index);
    convert_signature_type_params(ctx, root, reg, &index);
    cbm_free(CBM_MEM_CLASS_EXTRACT, index.slots);
}

typedef struct {
    const char **names;
    const CBMType **types;
    const CBMType **returns;
} TSSignatureView;

typedef struct {
    CBMArena *arena;
    const char *source;
    const char *module;
    CBMTypeRegistry *registry;
} TSSignaturePassInput;

typedef struct {
    const char *(*qualify)(CBMArena *, const char *, const char *);
    TSSignatureView (*read_signature)(const CBMRegisteredFunc *);
    void (*write_signature)(CBMRegisteredFunc *, const CBMType *);
} TSSignaturePassOps;

static TSSignatureView ts_read_signature(const CBMRegisteredFunc *row) {
    const CBMType *type = row->signature;
    if (!type || type->kind != CBM_TYPE_FUNC)
        return (TSSignatureView){0};
    return (TSSignatureView){type->data.func.param_names, type->data.func.param_types,
                             type->data.func.return_types};
}

static void ts_write_signature(CBMRegisteredFunc *row, const CBMType *type) {
    row->signature = type;
}

extern void cbm_rust_ts_apply_jsdoc_signatures(
    const TSSignaturePassInput *, const TSSignaturePassOps *, TSNode,
    const CBMType *(*parse_type)(CBMArena *, const char *, const char *));
extern void cbm_rust_ts_infer_implicit_returns(
    const TSSignaturePassInput *, const TSSignaturePassOps *, TSNode, TSLSPContext *,
    const CBMType *(*infer_return)(TSLSPContext *, TSNode));

static const TSSignaturePassOps ts_signature_pass_ops = {
    .qualify = ts_symbol_join,
    .read_signature = ts_read_signature,
    .write_signature = ts_write_signature,
};

typedef struct {
    const CBMType *(*parse_type)(TSLSPContext *, TSNode);
    const char *(*qualify_method)(CBMArena *, const char *, const char *, const char *);
    CBMRegisteredFunc *(*find_function)(CBMTypeRegistry *, const TSSignatureIndex *, const char *);
    TSWalkOverflow overflow;
    const CBMType *(*signature)(const CBMRegisteredFunc *);
    void (*set_type_parameters)(CBMRegisteredFunc *, const char **);
} TSIndexedSignatureOps;

static const char *ts_qualify_method(CBMArena *arena, const char *module, const char *owner,
                                     const char *name) {
    return cbm_arena_sprintf(arena, "%s.%s.%s", module, owner, name);
}

static void ts_set_signature_type_parameters(CBMRegisteredFunc *row, const char **names) {
    row->type_param_names = names;
}

static const TSIndexedSignatureOps ts_indexed_signature_ops = {
    .parse_type = ts_parse_type_node,
    .qualify_method = ts_qualify_method,
    .find_function = ts_signature_func,
    .overflow = ts_walk_overflow,
    .signature = ts_symbol_signature,
    .set_type_parameters = ts_set_signature_type_parameters,
};

extern void cbm_rust_ts_rebuild_signatures(
    const TSSignaturePassInput *, const TSSignaturePassOps *, const TSIndexedSignatureOps *, TSNode,
    TSLSPContext *, const TSSignatureIndex *);
extern void cbm_rust_ts_convert_signature_type_parameters(
    const TSSignaturePassInput *, const TSSignaturePassOps *, const TSIndexedSignatureOps *, TSNode,
    const TSSignatureIndex *);

static void rebuild_signatures_from_ast(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg,
                                        const TSSignatureIndex *index) {
    if (!ts_node_is_null(root) && reg && ctx->module_qn) {
        TSSignaturePassInput input = {ctx->arena, ctx->source, ctx->module_qn, reg};
        cbm_rust_ts_rebuild_signatures(&input, &ts_signature_pass_ops, &ts_indexed_signature_ops,
                                       root, ctx, index);
    }
}

static void convert_signature_type_params(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg,
                                          const TSSignatureIndex *index) {
    if (!ts_node_is_null(root) && reg && ctx->module_qn) {
        TSSignaturePassInput input = {ctx->arena, ctx->source, ctx->module_qn, reg};
        cbm_rust_ts_convert_signature_type_parameters(
            &input, &ts_signature_pass_ops, &ts_indexed_signature_ops, root, index);
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_rebuild_signatures(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    TSSignatureIndex index = ts_signature_index(reg);
    rebuild_signatures_from_ast(ctx, root, reg, &index);
    cbm_free(CBM_MEM_CLASS_EXTRACT, index.slots);
}

void cbm_ts_lsp_test_convert_signature_type_parameters(TSLSPContext *ctx, TSNode root,
                                                       CBMTypeRegistry *reg) {
    TSSignatureIndex index = ts_signature_index(reg);
    convert_signature_type_params(ctx, root, reg, &index);
    cbm_free(CBM_MEM_CLASS_EXTRACT, index.slots);
}
#endif

static void apply_jsdoc_signatures(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    if (ctx->js_mode && !ts_node_is_null(root) && reg && ctx->module_qn) {
        TSSignaturePassInput input = {ctx->arena, ctx->source, ctx->module_qn, reg};
        cbm_rust_ts_apply_jsdoc_signatures(&input, &ts_signature_pass_ops, root, parse_ts_type_text);
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_apply_jsdoc_signatures(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    apply_jsdoc_signatures(ctx, root, reg);
}
#endif

static void infer_implicit_returns(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    if (!ts_node_is_null(root) && reg && ctx->module_qn) {
        TSSignaturePassInput input = {ctx->arena, ctx->source, ctx->module_qn, reg};
        cbm_rust_ts_infer_implicit_returns(&input, &ts_signature_pass_ops, root, ctx,
                                         infer_return_type_from_body);
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_infer_implicit_returns(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    infer_implicit_returns(ctx, root, reg);
}
#endif

extern const CBMType *cbm_rust_ts_interface_method_signature(
    TSLSPContext *, CBMArena *, const char *, TSNode, int *,
    const CBMType *(*parse_type)(TSLSPContext *, TSNode));

#ifdef CBM_ENABLE_TEST_SEAMS
/* Interface overloads can share a qualified name. Build each signature from its declaration. */
static const CBMType *interface_method_signature_from_ast(TSLSPContext *ctx, TSNode method,
                                                          int *out_min_params) {
    return cbm_rust_ts_interface_method_signature(ctx, ctx->arena, ctx->source, method,
                                                 out_min_params, ts_parse_type_node);
}

const CBMType *cbm_ts_lsp_test_interface_method_signature(TSLSPContext *ctx, TSNode method,
                                                          int *out_min_params) {
    return interface_method_signature_from_ast(ctx, method, out_min_params);
}
#endif

extern const CBMType *cbm_rust_ts_field_decl_type(
    TSLSPContext *, TSNode, const CBMType *(*parse_type)(TSLSPContext *, TSNode),
    const CBMType *(*new_type)(TSLSPContext *, TSNode));
extern int cbm_rust_ts_collect_param_properties(
    TSLSPContext *, CBMArena *, const char *, TSNode, const char **, const CBMType **, int, int,
    const CBMType *(*parse_type)(TSLSPContext *, TSNode));

#ifdef CBM_ENABLE_TEST_SEAMS
static const CBMType *ts_field_decl_type(TSLSPContext *ctx, TSNode node) {
    return cbm_rust_ts_field_decl_type(ctx, node, ts_parse_type_node, ts_new_expression_type);
}

static int ts_collect_param_properties(TSLSPContext *ctx, TSNode node, const char **names,
                                       const CBMType **types, int count, int cap) {
    return cbm_rust_ts_collect_param_properties(ctx, ctx->arena, ctx->source, node, names, types,
                                               count, cap, ts_parse_type_node);
}

const CBMType *cbm_ts_lsp_test_field_type(TSLSPContext *ctx, TSNode node) {
    return ts_field_decl_type(ctx, node);
}

int cbm_ts_lsp_test_collect_param_properties(TSLSPContext *ctx, TSNode node, const char **names,
                                             const CBMType **types, int count, int cap) {
    return ts_collect_param_properties(ctx, node, names, types, count, cap);
}
#endif

typedef struct {
    const CBMType *(*parse)(TSLSPContext *, TSNode);
    const CBMType *(*new_type)(TSLSPContext *, TSNode);
    void (*add_alias)(CBMTypeRegistry *, const char *, const char *, const char *);
    void (*set_alias)(CBMRegisteredType *, const char *);
    void (*add_method)(CBMTypeRegistry *, const char *, const char *, const char *,
                       const CBMType *, int);
    void (*set_fields)(CBMRegisteredType *, const char **, const CBMType **);
    void (*set_methods)(CBMRegisteredType *, const char **, const char **);
} TSShapeOps;

static void ts_shape_add_alias(CBMTypeRegistry *reg, const char *qn, const char *name,
                               const char *alias) {
    CBMRegisteredType row = {.qualified_name = qn, .short_name = name, .alias_of = alias};
    cbm_registry_add_type(reg, row);
}

static void ts_shape_set_alias(CBMRegisteredType *row, const char *alias) {
    row->alias_of = alias;
}

static void ts_shape_add_method(CBMTypeRegistry *reg, const char *qn, const char *name,
                                const char *owner, const CBMType *signature, int minimum) {
    CBMRegisteredFunc row = {.qualified_name = qn, .short_name = name, .receiver_type = owner,
                             .signature = signature, .min_params = minimum};
    cbm_registry_add_func(reg, row);
}

static void ts_shape_set_fields(CBMRegisteredType *row, const char **names, const CBMType **types) {
    row->field_names = names;
    row->field_types = types;
}

static void ts_shape_set_methods(CBMRegisteredType *row, const char **names, const char **qns) {
    row->method_names = names;
    row->method_qns = qns;
}

static const TSShapeOps ts_shape_ops = {
    .parse = ts_parse_type_node,
    .new_type = ts_new_expression_type,
    .add_alias = ts_shape_add_alias,
    .set_alias = ts_shape_set_alias,
    .add_method = ts_shape_add_method,
    .set_fields = ts_shape_set_fields,
    .set_methods = ts_shape_set_methods,
};

extern void cbm_rust_ts_sweep_shapes(const TSSignaturePassInput *, const TSSignaturePassOps *,
                                     const TSShapeOps *, TSNode, TSLSPContext *);

static void ast_sweep_shapes(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    if (!ts_node_is_null(root) && reg) {
        TSSignaturePassInput input = {ctx->arena, ctx->source, ctx->module_qn, reg};
        cbm_rust_ts_sweep_shapes(&input, &ts_signature_pass_ops, &ts_shape_ops, root, ctx);
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_sweep_shapes(TSLSPContext *ctx, TSNode root, CBMTypeRegistry *reg) {
    ast_sweep_shapes(ctx, root, reg);
}
#endif

typedef struct {
    const char *qn;
    const char *name;
    const char *label;
} TSPopulationSymbol;

typedef struct {
    TSPopulationSymbol symbol;
    const char **bases;
    const char *raw_return;
    const char **returns;
    const char **param_names;
    const char **param_types;
    const char *const *ordered_params;
    int ordered_count;
} TSFileDefinition;

typedef struct {
    TSPopulationSymbol symbol;
    const char *module;
    const char *embedded;
    const char *fields;
    const char *methods;
    const char *returns;
    const char *const *ordered_params;
    int ordered_count;
    const char *receiver;
} TSCrossDefinition;

typedef struct {
    const char *module;
    bool ts_only;
    bool (*in_ts_family)(const void *, int);
    const char *(*module_of)(const void *, int);
} TSCrossSelection;

typedef struct {
    const char *qn;
    const char *name;
    const char **embedded;
    const char **fields;
    const CBMType **field_types;
    bool interface;
} TSPopulationType;

typedef struct {
    const CBMType *(*parse)(CBMArena *, const char *, const char *);
    const CBMType **(*ordered)(CBMArena *, const char *const *, int, const char *);
    const char *(*qualify)(CBMArena *, const char *, const char *);
    void (*add_type)(CBMTypeRegistry *, const TSPopulationType *);
    void (*add_func)(CBMTypeRegistry *, const char *, const char *, const char *,
                     const CBMType *, int);
    CBMRegisteredType *(*last_type)(CBMTypeRegistry *);
    void (*set_methods)(CBMRegisteredType *, const char **, const char **);
} TSPopulationOps;

typedef struct {
    const char *name;
    const char *qn;
    const char *receiver;
} TSPopulationFunctionNames;

typedef struct {
    CBMRegisteredType *row;
    const char *qn;
} TSPopulationTypeName;

typedef struct {
    TSPopulationFunctionNames (*function)(const CBMTypeRegistry *, int);
    TSPopulationTypeName (*type_name)(CBMTypeRegistry *, int);
    int (*next)(const CBMTypeRegistry *, CBMNameRows *, CBMArena *, const char **, const char *,
                int);
    void (*set_methods)(CBMRegisteredType *, const char **, const char **);
    void (*count_probe)(void);
} TSMethodRowsOps;

static TSFileDefinition ts_file_definition(const void *defs, int index) {
    const CBMDefinition *d = &((const CBMDefinition *)defs)[index];
    return (TSFileDefinition){{d->qualified_name, d->name, d->label}, d->base_classes,
                             d->return_type, d->return_types, d->param_names, d->param_types,
                             d->signature_param_types, d->signature_param_count};
}

static TSCrossDefinition ts_cross_definition(const void *defs, int index) {
    const CBMLSPDef *d = &((const CBMLSPDef *)defs)[index];
    return (TSCrossDefinition){{d->qualified_name, d->short_name, d->label}, d->def_module_qn,
                              d->embedded_types, d->field_defs, d->method_names_str,
                              d->return_types, d->signature_param_types, d->signature_param_count,
                              d->receiver_type};
}

static bool ts_definition_in_ts_family(const void *defs, int index) {
    CBMLanguage lang = ((const CBMLSPDef *)defs)[index].lang;
    return lang == CBM_LANG_JAVASCRIPT || lang == CBM_LANG_TYPESCRIPT || lang == CBM_LANG_TSX;
}

static const char *ts_definition_module(const void *defs, int index) {
    return ((const CBMLSPDef *)defs)[index].def_module_qn;
}

static void ts_population_add_type(CBMTypeRegistry *reg, const TSPopulationType *type) {
    CBMRegisteredType row = {.qualified_name = type->qn, .short_name = type->name,
                             .embedded_types = type->embedded, .field_names = type->fields,
                             .field_types = type->field_types, .is_interface = type->interface};
    cbm_registry_add_type(reg, row);
}

static CBMRegisteredType *ts_population_last_type(CBMTypeRegistry *reg) {
    return reg->type_count > 0 ? &reg->types[reg->type_count - 1] : NULL;
}

static const CBMType **ts_population_ordered(CBMArena *arena, const char *const *texts,
                                             int count, const char *module) {
    CBMTSLSPSignatureParserContext parser = {module};
    return cbm_type_materialize_signature_params(
        arena, texts, count, cbm_ts_lsp_parse_signature_param_text, &parser);
}

static TSPopulationFunctionNames ts_population_function(const CBMTypeRegistry *reg, int row) {
    const CBMRegisteredFunc *f = &reg->funcs[row];
    return (TSPopulationFunctionNames){f->short_name, f->qualified_name, f->receiver_type};
}

static TSPopulationTypeName ts_population_type_name(CBMTypeRegistry *reg, int row) {
    return (TSPopulationTypeName){&reg->types[row], reg->types[row].qualified_name};
}

static const TSPopulationOps ts_population_ops = {
    .parse = parse_ts_type_text,
    .ordered = ts_population_ordered,
    .qualify = ts_symbol_join,
    .add_type = ts_population_add_type,
    .add_func = ts_shape_add_method,
    .last_type = ts_population_last_type,
    .set_methods = ts_shape_set_methods,
};

static void ts_receiver_count_probe(void) {
    CBM_LSP_WORK(1);
}

static const TSMethodRowsOps ts_method_rows_ops = {
    .function = ts_population_function,
    .type_name = ts_population_type_name,
    .next = ts_receiver_row_next,
    .set_methods = ts_shape_set_methods,
    .count_probe = ts_receiver_count_probe,
};

#ifdef CBM_ENABLE_TEST_SEAMS
typedef struct {
    const CBMTypeRegistry *registry;
    CBMNameRows *rows;
    CBMArena *scratch;
    const char **receivers;
    int func_count;
    const TSMethodRowsOps *ops;
} TSReceiverRows;

extern int cbm_rust_ts_next_receiver(const TSReceiverRows *, const char *, int);
int cbm_ts_lsp_test_receiver_row_next(const CBMTypeRegistry *reg, CBMNameRows *rows,
                                      CBMArena *arena, const char **receivers,
                                      const char *owner, int row);

int cbm_ts_lsp_test_receiver_row_next(const CBMTypeRegistry *reg, CBMNameRows *rows,
                                      CBMArena *arena, const char **receivers,
                                      const char *owner, int row) {
    const TSReceiverRows view = {reg, rows, arena, receivers, reg->func_count, &ts_method_rows_ops};
    return cbm_rust_ts_next_receiver(&view, owner, row);
}
#endif

extern void cbm_rust_ts_register_file_defs(CBMArena *, CBMTypeRegistry *, const void *, int,
                                           const char *, const TSPopulationOps *,
                                           TSFileDefinition (*)(const void *, int));
extern void cbm_rust_ts_register_cross_defs(CBMArena *, CBMTypeRegistry *, const void *, int,
                                            const TSCrossSelection *, const TSPopulationOps *,
                                            TSCrossDefinition (*)(const void *, int));
extern void cbm_rust_ts_attach_file_methods(CBMArena *, CBMTypeRegistry *, CBMArena *,
                                            CBMNameRows *, int, int, const TSMethodRowsOps *);

static void register_file_defs(CBMArena *arena, CBMTypeRegistry *reg, CBMFileResult *result,
                               const char *module_qn) {
    cbm_rust_ts_register_file_defs(arena, reg, result->defs.items, result->defs.count, module_qn,
                                   &ts_population_ops, ts_file_definition);
    CBMArena scratch;
    cbm_arena_init_lazy(&scratch, TS_SCRATCH_ARENA_BLOCK);
    CBMNameRows rows = {0};
    cbm_rust_ts_attach_file_methods(arena, reg, &scratch, &rows, reg->func_count, reg->type_count,
                                    &ts_method_rows_ops);
    cbm_arena_destroy(&scratch);
}

static void ts_register_lsp_defs(CBMArena *arena, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                 int count, const char *module, bool ts_only) {
    const TSCrossSelection selection = {module, ts_only, ts_definition_in_ts_family,
                                        ts_definition_module};
    cbm_rust_ts_register_cross_defs(arena, reg, defs, count, &selection, &ts_population_ops,
                                    ts_cross_definition);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static void ts_register_overlay_defs(CBMArena *arena, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                     int count, const char *module) {
    if (module)
        ts_register_lsp_defs(arena, reg, defs, count, module, false);
}

void cbm_ts_lsp_test_register_file_defs(CBMArena *arena, CBMTypeRegistry *reg,
                                        CBMFileResult *result, const char *module_qn) {
    register_file_defs(arena, reg, result, module_qn);
}
#endif

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_run_local_c(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                    TSNode root, bool js_mode, bool jsx_mode, bool dts_mode);

void cbm_ts_run_local_c(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                    TSNode root, bool js_mode, bool jsx_mode, bool dts_mode) {
    if (!arena || !result || !source || ts_node_is_null(root))
        return;
    ts_type_budget_reset((size_t)source_len);

    // Diagnostic / benchmarking knob: setting `CBM_LSP_DISABLED=1` skips the resolver.
    // This is used by the baseline-vs-LSP comparison tests to measure how many calls
    // the LSP-augmented path adds over plain tree-sitter extraction.
    const char *disabled = getenv("CBM_LSP_DISABLED");
    if (disabled && disabled[0] && disabled[0] != '0')
        return;

    CBMTypeRegistry reg;
    cbm_registry_init(&reg, arena);
    cbm_ts_stdlib_register(&reg, arena);
    /* The passes below ask about every definition of the file, while it fills and
     * after. It is indexed once its defs are in, with the first registration
     * answering as a scan does, and what the passes add after that is found by
     * name behind the index. The index memory is scratch: nothing reads it later. */
    reg.index_first_registered = true;
    CBMArena idx_arena;
    cbm_arena_init_lazy(&idx_arena, TS_SCRATCH_ARENA_BLOCK);
    reg.tail_arena = &idx_arena;
    register_file_defs(arena, &reg, result, result->module_qn);
    cbm_registry_finalize_into(&reg, &idx_arena);

    TSLSPContext ctx;
    ts_lsp_init(&ctx, arena, source, source_len, &reg, result->module_qn, js_mode, jsx_mode,
                dts_mode, &result->resolved_calls);
    ctx.usages = &result->usages;

    // Add imports early so type-resolution passes can rewrite NAMED references that
    // refer to imported symbols. ts_parse_type_node consults these via
    // resolve_type_with_imports.
    for (int i = 0; i < result->imports.count; i++) {
        const CBMImport *imp = &result->imports.items[i];
        if (imp->local_name && imp->module_path) {
            ts_lsp_add_import(&ctx, imp->local_name, imp->module_path);
        }
    }
    ts_lsp_collect_import_aliases(&ctx, root);

    ast_sweep_shapes(&ctx, root, &reg);
    refine_ast_signatures(&ctx, root, &reg);
    apply_jsdoc_signatures(&ctx, root, &reg);
    infer_implicit_returns(&ctx, root, &reg);

    ts_lsp_process_file(&ctx, root);
    cbm_arena_destroy(&idx_arena);
}
#endif

// ── Cross-file entry point (Phase 3) ──────────────────────────────────────────

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_lsp_test_register_cross_defs(CBMArena *arena, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                         int count) {
    ts_register_lsp_defs(arena, reg, defs, count, NULL, false);
}

void cbm_ts_lsp_test_register_project_defs(CBMArena *arena, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                           int count) {
    ts_register_lsp_defs(arena, reg, defs, count, NULL, true);
}

void cbm_ts_lsp_test_register_overlay_defs(CBMArena *arena, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                           int count, const char *module) {
    ts_register_overlay_defs(arena, reg, defs, count, module);
}
#endif

static void ts_project_populate(CBMArena *arena, CBMTypeRegistry *reg, CBMLSPDef *defs, int count) {
    ts_register_lsp_defs(arena, reg, defs, count, NULL, true);
}

static void ts_project_seal(CBMTypeRegistry *reg) {
    reg->read_only = true;
}

typedef struct {
    size_t registry_size;
    void (*initialize)(CBMTypeRegistry *, CBMArena *);
    void (*seed)(CBMTypeRegistry *, CBMArena *);
    void (*reset_budget)(size_t);
    void (*populate)(CBMArena *, CBMTypeRegistry *, CBMLSPDef *, int);
    void (*finalize)(CBMTypeRegistry *);
    void (*seal)(CBMTypeRegistry *);
} TSProjectRegistryOps;

const TSProjectRegistryOps cbm_ts_project_registry_ops = {
    sizeof(CBMTypeRegistry), cbm_registry_init, cbm_ts_stdlib_register, ts_type_budget_reset,
    ts_project_populate, cbm_registry_finalize, ts_project_seal,
};

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_ts_run_overlay_c(CBMArena *arena, const char *source, int source_len,
                                        const char *module_qn, bool js_mode, bool jsx_mode,
                                        bool dts_mode, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                        int def_count, const char **import_names,
                                        const char **import_qns, int import_count,
                                        TSTree *cached_tree, CBMResolvedCallArray *out);
void cbm_ts_run_fallback_c(CBMArena *arena, const char *source, int source_len,
                          const char *module_qn, bool js_mode, bool jsx_mode, bool dts_mode,
                          CBMLSPDef *defs, int def_count, const char **import_names,
                          const char **import_qns, int import_count, TSTree *cached_tree,
                          CBMResolvedCallArray *out);

/* Tier 2 per-file resolve. Builds a SMALL per-file overlay registry P
 * containing only this file's own-module defs (so the AST refinement
 * passes — which mutate type shapes/aliases of locally-declared types
 * — operate on P, not the shared base). P chains to the shared base
 * `reg` for cross-file + stdlib lookups. This preserves the per-file
 * AST refinement quality while avoiding re-registering imported
 * modules' defs in every file. */
void cbm_ts_run_overlay_c(CBMArena *arena, const char *source, int source_len,
                                        const char *module_qn, bool js_mode, bool jsx_mode,
                                        bool dts_mode, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                        int def_count, const char **import_names,
                                        const char **import_qns, int import_count,
                                        TSTree *cached_tree, CBMResolvedCallArray *out) {
    if (!arena || !out || !reg)
        return;

    ts_type_budget_reset((size_t)source_len);

    /* Per-file overlay: register only the file's own-module defs so the
     * AST passes can refine them. Imports/stdlib resolve via fallback. */
    CBMTypeRegistry overlay;
    cbm_registry_init(&overlay, arena);
    overlay.fallback = reg;
    ts_register_overlay_defs(arena, &overlay, defs, def_count, module_qn);

    TSTree *tree = cached_tree;
    bool owns_tree = false;
    if (!tree) {
        if (!source || source_len <= 0)
            return;
        TSParser *parser = ts_parser_new();
        if (!parser)
            return;
        const TSLanguage *lang =
            jsx_mode ? (js_mode ? tree_sitter_javascript() : tree_sitter_tsx())
                     : (js_mode ? tree_sitter_javascript() : tree_sitter_typescript());
        ts_parser_set_language(parser, lang);
        tree = cbm_parse_source(parser, source, (uint32_t)source_len, (TSParseOptions){0});
        ts_parser_delete(parser);
        if (!tree)
            return;
        owns_tree = true;
    }
    TSNode root = ts_tree_root_node(tree);
    if (ts_node_is_null(root)) {
        if (owns_tree)
            ts_tree_delete(tree);
        return;
    }

    cbm_registry_finalize(&overlay);

    TSLSPContext ctx;
    ts_lsp_init(&ctx, arena, source, source_len, &overlay, module_qn, js_mode, jsx_mode, dts_mode,
                out);
    ctx.cross_file_mode = true;
    for (int i = 0; i < import_count; i++) {
        if (import_names && import_qns && import_names[i] && import_qns[i]) {
            ts_lsp_add_import(&ctx, import_names[i], import_qns[i]);
        }
    }
    ts_lsp_collect_import_aliases(&ctx, root);

    ast_sweep_shapes(&ctx, root, &overlay);
    refine_ast_signatures(&ctx, root, &overlay);
    apply_jsdoc_signatures(&ctx, root, &overlay);
    infer_implicit_returns(&ctx, root, &overlay);

    ts_lsp_process_file(&ctx, root);

    if (owns_tree)
        ts_tree_delete(tree);
}

void cbm_ts_run_fallback_c(CBMArena *arena, const char *source, int source_len,
                          const char *module_qn, bool js_mode, bool jsx_mode, bool dts_mode,
                          CBMLSPDef *defs, int def_count, const char **import_names,
                          const char **import_qns, int import_count, TSTree *cached_tree,
                          CBMResolvedCallArray *out) {
    if (!arena || !out)
        return;

    atomic_fetch_add(&g_ts_full_reg_builds, 1);
    ts_type_budget_reset((size_t)source_len);
    CBMTypeRegistry reg;
    cbm_registry_init(&reg, arena);
    cbm_ts_stdlib_register(&reg, arena);

    ts_register_lsp_defs(arena, &reg, defs, def_count, NULL, false);

    // Use cached tree if available; otherwise parse internally and own it.
    TSTree *tree = cached_tree;
    bool owns_tree = false;
    if (!tree) {
        if (!source || source_len <= 0)
            return;
        TSParser *parser = ts_parser_new();
        if (!parser)
            return;
        const TSLanguage *lang =
            jsx_mode ? (js_mode ? tree_sitter_javascript() : tree_sitter_tsx())
                     : (js_mode ? tree_sitter_javascript() : tree_sitter_typescript());
        ts_parser_set_language(parser, lang);
        tree = cbm_parse_source(parser, source, (uint32_t)source_len, (TSParseOptions){0});
        ts_parser_delete(parser);
        if (!tree)
            return;
        owns_tree = true;
    }
    TSNode root = ts_tree_root_node(tree);
    if (ts_node_is_null(root)) {
        if (owns_tree)
            ts_tree_delete(tree);
        return;
    }

    // Build a faux CBMFileResult so register_file_defs's downstream paths work; we don't
    // need it here because cross-file defs already came in as CBMLSPDef.
    // Finalize registry — O(1) lookups. See go_lsp.c "3c. Finalize"
    // comment for the rationale.
    cbm_registry_finalize(&reg);

    TSLSPContext ctx;
    ts_lsp_init(&ctx, arena, source, source_len, &reg, module_qn, js_mode, jsx_mode, dts_mode, out);
    ctx.cross_file_mode = true;

    // Add imports early so type passes can resolve imported types.
    for (int i = 0; i < import_count; i++) {
        if (import_names && import_qns && import_names[i] && import_qns[i]) {
            ts_lsp_add_import(&ctx, import_names[i], import_qns[i]);
        }
    }
    ts_lsp_collect_import_aliases(&ctx, root);

    ast_sweep_shapes(&ctx, root, &reg);
    refine_ast_signatures(&ctx, root, &reg);
    apply_jsdoc_signatures(&ctx, root, &reg);
    infer_implicit_returns(&ctx, root, &reg);

    ts_lsp_process_file(&ctx, root);

    if (owns_tree)
        ts_tree_delete(tree);
}
#endif

typedef struct {
    CBMArena *arena;
    CBMTypeRegistry *registry;
    CBMArena *scratch;
    const CBMTypeRegistry *base;
    TSLSPContext *context;
    CBMFileResult *result;
    CBMLSPDef *defs;
    CBMResolvedCallArray *out;
    const char *source;
    const char *module;
    const char **import_names;
    const char **import_qns;
    TSTree *cached_tree;
    int source_len;
    int def_count;
    int import_count;
    bool js;
    bool jsx;
    bool dts;
} TSDriverRun;

typedef struct {
    const char *name;
    const char *target;
} TSDriverImport;

typedef struct {
    void (*reset_budget)(size_t);
    void (*prepare_registry)(const TSDriverRun *);
    void (*prepare_local_index)(const TSDriverRun *);
    void (*register_local)(CBMArena *, CBMTypeRegistry *, CBMFileResult *, const char *);
    void (*register_cross)(CBMArena *, CBMTypeRegistry *, CBMLSPDef *, int, const char *, bool);
    TSDriverImport (*local_import)(const CBMFileResult *, int);
    void (*init_context)(const TSDriverRun *, bool);
    void (*collect_aliases)(TSLSPContext *, TSNode);
    void (*sweep_shapes)(TSLSPContext *, TSNode, CBMTypeRegistry *);
    void (*refine_signatures)(TSLSPContext *, TSNode, CBMTypeRegistry *);
    void (*apply_jsdoc)(TSLSPContext *, TSNode, CBMTypeRegistry *);
    void (*infer_returns)(TSLSPContext *, TSNode, CBMTypeRegistry *);
    void (*count_full_registry)(void);
} TSDriverOps;

extern void cbm_rust_ts_run_local(const TSDriverRun *, const TSDriverOps *, TSNode);
extern void cbm_rust_ts_run_cross(const TSDriverRun *, const TSDriverOps *);

static void ts_driver_prepare_registry(const TSDriverRun *run) {
    cbm_registry_init(run->registry, run->arena);
    run->registry->fallback = run->base;
}

static void ts_driver_prepare_local_index(const TSDriverRun *run) {
    run->registry->index_first_registered = true;
    cbm_arena_init_lazy(run->scratch, TS_SCRATCH_ARENA_BLOCK);
    run->registry->tail_arena = run->scratch;
}

static TSDriverImport ts_driver_local_import(const CBMFileResult *result, int index) {
    const CBMImport *import = &result->imports.items[index];
    return (TSDriverImport){import->local_name, import->module_path};
}

static void ts_driver_init_context(const TSDriverRun *run, bool cross) {
    ts_lsp_init(run->context, run->arena, run->source, run->source_len, run->registry,
                run->module, run->js, run->jsx, run->dts, run->out);
    run->context->cross_file_mode = cross;
    if (run->result)
        run->context->usages = &run->result->usages;
}

static void ts_driver_count_full_registry(void) {
    atomic_fetch_add(&g_ts_full_reg_builds, 1);
}

static const TSDriverOps ts_driver_ops = {
    .reset_budget = ts_type_budget_reset,
    .prepare_registry = ts_driver_prepare_registry,
    .prepare_local_index = ts_driver_prepare_local_index,
    .register_local = register_file_defs,
    .register_cross = ts_register_lsp_defs,
    .local_import = ts_driver_local_import,
    .init_context = ts_driver_init_context,
    .collect_aliases = ts_lsp_collect_import_aliases,
    .sweep_shapes = ast_sweep_shapes,
    .refine_signatures = refine_ast_signatures,
    .apply_jsdoc = apply_jsdoc_signatures,
    .infer_returns = infer_implicit_returns,
    .count_full_registry = ts_driver_count_full_registry,
};

void cbm_run_ts_lsp(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                    TSNode root, bool js_mode, bool jsx_mode, bool dts_mode) {
    if (!arena || !result || !source || ts_node_is_null(root))
        return;
    CBMArena scratch;
    CBMTypeRegistry registry;
    TSLSPContext context;
    const TSDriverRun run = {
        .arena = arena,
        .registry = &registry,
        .scratch = &scratch,
        .context = &context,
        .result = result,
        .out = &result->resolved_calls,
        .source = source,
        .module = result->module_qn,
        .source_len = source_len,
        .import_count = result->imports.count,
        .js = js_mode,
        .jsx = jsx_mode,
        .dts = dts_mode,
    };
    cbm_rust_ts_run_local(&run, &ts_driver_ops, root);
}

static void ts_run_cross_driver(CBMArena *arena, const char *source, int source_len,
                                 const char *module_qn, bool js_mode, bool jsx_mode, bool dts_mode,
                                 const CBMTypeRegistry *base, CBMLSPDef *defs, int def_count,
                                 const char **import_names, const char **import_qns,
                                 int import_count, TSTree *cached_tree, CBMResolvedCallArray *out) {
    CBMTypeRegistry registry;
    TSLSPContext context;
    const TSDriverRun run = {
        .arena = arena,
        .registry = &registry,
        .base = base,
        .context = &context,
        .defs = defs,
        .out = out,
        .source = source,
        .module = module_qn,
        .import_names = import_names,
        .import_qns = import_qns,
        .cached_tree = cached_tree,
        .source_len = source_len,
        .def_count = def_count,
        .import_count = import_count,
        .js = js_mode,
        .jsx = jsx_mode,
        .dts = dts_mode,
    };
    cbm_rust_ts_run_cross(&run, &ts_driver_ops);
}

void cbm_run_ts_lsp_cross_with_registry(CBMArena *arena, const char *source, int source_len,
                                        const char *module_qn, bool js_mode, bool jsx_mode,
                                        bool dts_mode, CBMTypeRegistry *reg, CBMLSPDef *defs,
                                        int def_count, const char **import_names,
                                        const char **import_qns, int import_count,
                                        TSTree *cached_tree, CBMResolvedCallArray *out) {
    if (!arena || !out || !reg)
        return;
    ts_run_cross_driver(arena, source, source_len, module_qn, js_mode, jsx_mode, dts_mode, reg,
                        defs, def_count, import_names, import_qns, import_count, cached_tree, out);
}

void cbm_run_ts_lsp_cross(CBMArena *arena, const char *source, int source_len,
                          const char *module_qn, bool js_mode, bool jsx_mode, bool dts_mode,
                          CBMLSPDef *defs, int def_count, const char **import_names,
                          const char **import_qns, int import_count, TSTree *cached_tree,
                          CBMResolvedCallArray *out) {
    if (!arena || !out)
        return;
    ts_run_cross_driver(arena, source, source_len, module_qn, js_mode, jsx_mode, dts_mode, NULL,
                        defs, def_count, import_names, import_qns, import_count, cached_tree, out);
}
