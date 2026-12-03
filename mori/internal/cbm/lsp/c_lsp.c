#include "c_lsp.h"
#include "lsp_node_iter.h"
#include "lsp_work.h"
#include "../helpers.h"
#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <ctype.h>

#ifdef CBM_ENABLE_TEST_SEAMS
static _Thread_local int c_test_memo_allocations_left = -1;
static _Thread_local bool c_test_depth_failure;

void cbm_c_lsp_test_depth_fail(bool enabled) {
    c_test_depth_failure = enabled;
}
static _Thread_local uint32_t c_test_walks;
uint32_t cbm_c_lsp_test_walks_take(void) {
    uint32_t walks = c_test_walks;
    c_test_walks = 0;
    return walks;
}
void cbm_c_lsp_test_memo_fail_after(int successful_allocations) {
    c_test_memo_allocations_left = successful_allocations;
}
#endif

static void c_memo_test_stage(CLSPContext *ctx, const char *stage) {
#ifdef CBM_ENABLE_TEST_SEAMS
    c_test_walks++;
    const char *depth_stage = getenv("CBM_TEST_C_LSP_DEPTH_FAIL_STAGE");
    if (depth_stage && strcmp(depth_stage, stage) == 0)
        ctx->eval_depth = 257;
    const char *fail_stage = getenv("CBM_TEST_C_LSP_MEMO_FAIL_STAGE");
    if (fail_stage && strcmp(fail_stage, stage) == 0)
        ctx->test_memo_allocations_left = 0;
#else
    (void)ctx;
    (void)stage;
#endif
}

void cbm_c_lsp_record_failure(CBMFileResult *result, CBMLSPStatus status) {
    result->has_error = true;
    result->lsp_skipped = true;
    /* Static lifetime keeps the reason available even when the arena is full.
     * Result compaction/spilling copies strings, including non-arena strings. */
    result->error_msg =
        status == CBM_LSP_DEPTH_EXCEEDED ? CBM_C_LSP_DEPTH_ERROR : CBM_C_LSP_MEMO_ERROR;
}

// Forward declarations
static void c_resolve_calls_in_node(CLSPContext *ctx, TSNode node);
static void c_emit_resolved_call(CLSPContext *ctx, const char *callee_qn, const char *strategy,
                                 float confidence);
static void c_emit_unresolved_call(CLSPContext *ctx, const char *expr_text, const char *reason);
static const CBMType *c_lookup_field_type(CLSPContext *ctx, const char *type_qn,
                                          const char *field_name);
static const CBMRegisteredType *c_resolve_field_owner_type(CLSPContext *ctx, const char *type_qn);
static void c_process_function(CLSPContext *ctx, TSNode func_node);
static bool c_process_configured_test_body(CLSPContext *ctx, TSNode scope);
static void c_process_class(CLSPContext *ctx, TSNode class_node);
static void c_process_body_child(CLSPContext *ctx, TSNode child);
static void c_process_statement_ref(CLSPContext *ctx, const TSNode *node);
static const CBMType *c_parse_decl_ref(CLSPContext *ctx, const TSNode *node);
static const CBMType *c_eval_type_expression(CLSPContext *ctx, const TSNode *node);
static void c_parse_template_params(CLSPContext *ctx, TSNode node);
static const char *type_to_qn(const CBMType *t);
const CBMType *c_simplify_type(CLSPContext *ctx, const CBMType *t, bool unwrap_pointer);
const CBMType *c_eval_expr_type(CLSPContext *ctx, TSNode node);

// External tree-sitter language functions (defined in grammar_*.c)
extern const TSLanguage *tree_sitter_c(void);
extern const TSLanguage *tree_sitter_cpp(void);

extern bool cbm_rust_c_is_smart_ptr(const char *name);

// --- Helper: get node text ---
static char *c_node_text(CLSPContext *ctx, TSNode node) {
    return cbm_node_text(ctx->arena, node, ctx->source);
}

// --- Initialization ---

void c_lsp_init(CLSPContext *ctx, CBMArena *arena, const char *source, int source_len,
                const CBMTypeRegistry *registry, const char *module_qn, bool cpp_mode,
                CBMResolvedCallArray *out) {
    memset(ctx, 0, sizeof(CLSPContext));
#ifdef CBM_ENABLE_TEST_SEAMS
    ctx->test_memo_allocations_left = c_test_memo_allocations_left;
    if (c_test_depth_failure)
        ctx->eval_depth = 257;
#endif
    ctx->arena = arena;
    ctx->source = source;
    ctx->source_len = source_len;
    ctx->registry = registry;
    ctx->registry_head = (CBMTypeRegistry *)registry;
    ctx->module_qn = module_qn;
    ctx->module_qn_len = module_qn ? strlen(module_qn) : 0;
    ctx->enclosing_func_qn = module_qn;
    ctx->cpp_mode = cpp_mode;
    ctx->resolved_calls = out;
    ctx->source_origin = CBM_SOURCE_ORIGIN_RAW;
    ctx->current_scope = cbm_scope_push(arena, NULL);

    const char *debug_env = getenv("CBM_LSP_DEBUG");
    ctx->debug = (debug_env && debug_env[0]);
}

void c_lsp_add_include(CLSPContext *ctx, const char *header_path, const char *ns_qn) {
    if (ctx->include_count % 32 == 0) {
        int new_cap = ctx->include_count + 32;
        const char **new_paths =
            (const char **)cbm_arena_alloc(ctx->arena, (new_cap + 1) * sizeof(const char *));
        const char **new_qns =
            (const char **)cbm_arena_alloc(ctx->arena, (new_cap + 1) * sizeof(const char *));
        if (!new_paths || !new_qns)
            return;
        if (ctx->include_paths && ctx->include_count > 0) {
            memcpy(new_paths, ctx->include_paths, ctx->include_count * sizeof(const char *));
            memcpy(new_qns, ctx->include_ns_qns, ctx->include_count * sizeof(const char *));
        }
        ctx->include_paths = new_paths;
        ctx->include_ns_qns = new_qns;
    }
    ctx->include_paths[ctx->include_count] = cbm_arena_strdup(ctx->arena, header_path);
    ctx->include_ns_qns[ctx->include_count] = cbm_arena_strdup(ctx->arena, ns_qn);
    ctx->include_count++;
}

// --- Helper: add using namespace ---
static void c_add_using_namespace(CLSPContext *ctx, const char *ns_qn) {
    if (ctx->using_ns_count >= ctx->using_ns_cap) {
        int new_cap = ctx->using_ns_cap == 0 ? 16 : ctx->using_ns_cap * 2;
        const char **new_arr =
            (const char **)cbm_arena_alloc(ctx->arena, new_cap * sizeof(const char *));
        if (!new_arr)
            return;
        if (ctx->using_namespaces && ctx->using_ns_count > 0)
            memcpy(new_arr, ctx->using_namespaces, ctx->using_ns_count * sizeof(const char *));
        ctx->using_namespaces = new_arr;
        ctx->using_ns_cap = new_cap;
    }
    ctx->using_namespaces[ctx->using_ns_count++] = cbm_arena_strdup(ctx->arena, ns_qn);
}

// --- Helper: add using declaration ---
static void c_add_using_decl(CLSPContext *ctx, const char *short_name, const char *full_qn) {
    if (ctx->using_decl_count >= ctx->using_decl_cap) {
        int new_cap = ctx->using_decl_cap == 0 ? 16 : ctx->using_decl_cap * 2;
        const char **new_names =
            (const char **)cbm_arena_alloc(ctx->arena, new_cap * sizeof(const char *));
        const char **new_qns =
            (const char **)cbm_arena_alloc(ctx->arena, new_cap * sizeof(const char *));
        if (!new_names || !new_qns)
            return;
        if (ctx->using_decl_names && ctx->using_decl_count > 0) {
            memcpy(new_names, ctx->using_decl_names, ctx->using_decl_count * sizeof(const char *));
            memcpy(new_qns, ctx->using_decl_qns, ctx->using_decl_count * sizeof(const char *));
        }
        ctx->using_decl_names = new_names;
        ctx->using_decl_qns = new_qns;
        ctx->using_decl_cap = new_cap;
    }
    ctx->using_decl_names[ctx->using_decl_count] = cbm_arena_strdup(ctx->arena, short_name);
    ctx->using_decl_qns[ctx->using_decl_count] = cbm_arena_strdup(ctx->arena, full_qn);
    ctx->using_decl_count++;
}

// --- Helper: add namespace alias ---
static void c_add_ns_alias(CLSPContext *ctx, const char *alias, const char *full_qn) {
    if (ctx->ns_alias_count >= ctx->ns_alias_cap) {
        int new_cap = ctx->ns_alias_cap == 0 ? 8 : ctx->ns_alias_cap * 2;
        const char **new_names =
            (const char **)cbm_arena_alloc(ctx->arena, new_cap * sizeof(const char *));
        const char **new_qns =
            (const char **)cbm_arena_alloc(ctx->arena, new_cap * sizeof(const char *));
        if (!new_names || !new_qns)
            return;
        if (ctx->ns_alias_names && ctx->ns_alias_count > 0) {
            memcpy(new_names, ctx->ns_alias_names, ctx->ns_alias_count * sizeof(const char *));
            memcpy(new_qns, ctx->ns_alias_qns, ctx->ns_alias_count * sizeof(const char *));
        }
        ctx->ns_alias_names = new_names;
        ctx->ns_alias_qns = new_qns;
        ctx->ns_alias_cap = new_cap;
    }
    ctx->ns_alias_names[ctx->ns_alias_count] = cbm_arena_strdup(ctx->arena, alias);
    ctx->ns_alias_qns[ctx->ns_alias_count] = cbm_arena_strdup(ctx->arena, full_qn);
    ctx->ns_alias_count++;
}

extern void cbm_rust_c_add_fp_target(CBMArena *, CBMCLSPFunctionPointers *, const CBMScope *,
                                      const char *, const char *);
extern void cbm_rust_c_update_fp_target(CBMArena *, CBMCLSPFunctionPointers *, const CBMScope *,
                                         const char *, const char *);

static void c_add_fp_target(CLSPContext *ctx, const char *var_name, const char *target_qn) {
    cbm_rust_c_add_fp_target(ctx->arena, &ctx->fp_bindings, ctx->current_scope, var_name,
                             target_qn);
}

extern int cbm_rust_c_find_fp_binding_index(const char *const *, const CBMScope *const *, int,
                                            const CBMScope *, const char *);

static int c_find_fp_binding_index(CLSPContext *ctx, const char *var_name) {
    if (!ctx)
        return -1;
    return cbm_rust_c_find_fp_binding_index(ctx->fp_bindings.names, ctx->fp_bindings.scopes,
                                             ctx->fp_bindings.count, ctx->current_scope, var_name);
}

#ifdef CBM_ENABLE_TEST_SEAMS
int cbm_c_lsp_test_find_fp_binding_index(CLSPContext *ctx, const char *name) {
    return c_find_fp_binding_index(ctx, name);
}
#endif

// Look up an exact target; NULL also represents a present but ambiguous binding.
static const char *c_lookup_fp_target(CLSPContext *ctx, const char *var_name) {
    int index = c_find_fp_binding_index(ctx, var_name);
    return index >= 0 ? ctx->fp_bindings.targets[index] : NULL;
}

static void c_update_fp_target(CLSPContext *ctx, const char *var_name, const char *target_qn) {
    if (ctx)
        cbm_rust_c_update_fp_target(ctx->arena, &ctx->fp_bindings, ctx->current_scope, var_name,
                                    target_qn);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_c_lsp_test_add_fp_target(CLSPContext *ctx, const char *name, const char *target) {
    c_add_fp_target(ctx, name, target);
}

void cbm_c_lsp_test_update_fp_target(CLSPContext *ctx, const char *name, const char *target) {
    c_update_fp_target(ctx, name, target);
}
#endif

// --- Helper: extract function name from DLL/dynamic resolver call ---
// Heuristic: if an expression is a call (possibly cast-wrapped) with a string
// literal argument, the string is likely an external function name being resolved
// dynamically (GetProcAddress, dlsym, or custom resolver).
// Returns the function name string (without quotes), or NULL.
// Sets *out_has_cast to true if the expression was wrapped in a cast.
extern const char *cbm_rust_c_extract_dll_resolve_name(CBMArena *, const char *, TSNode, bool *);

static const char *c_extract_dll_resolve_name(CLSPContext *ctx, TSNode expr, bool *out_has_cast) {
    return cbm_rust_c_extract_dll_resolve_name(ctx->arena, ctx->source, expr, out_has_cast);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const char *cbm_c_lsp_test_dll_resolve_name(CBMArena *arena, const char *source, TSNode expr,
                                           bool *out_has_cast) {
    return cbm_rust_c_extract_dll_resolve_name(arena, source, expr, out_has_cast);
}
#endif

// --- Helper: pending template calls (member calls on TYPE_PARAM inside templates) ---
static void c_add_pending_template_call(CLSPContext *ctx, const char *func_qn,
                                        const char *type_param, const char *method_name,
                                        int arg_count) {
    if (!func_qn || !type_param || !method_name)
        return;
    if (ctx->pending_tc_count >= ctx->pending_tc_cap) {
        int new_cap = ctx->pending_tc_cap == 0 ? 16 : ctx->pending_tc_cap * 2;
        size_t sz = new_cap * sizeof(ctx->pending_template_calls[0]);
        void *new_arr = cbm_arena_alloc(ctx->arena, sz);
        if (!new_arr)
            return;
        if (ctx->pending_template_calls && ctx->pending_tc_count > 0)
            memcpy(new_arr, ctx->pending_template_calls,
                   ctx->pending_tc_count * sizeof(ctx->pending_template_calls[0]));
        ctx->pending_template_calls = new_arr;
        ctx->pending_tc_cap = new_cap;
    }
    const char *func_qn_copy = cbm_arena_strdup(ctx->arena, func_qn);
    const char *type_param_copy = cbm_arena_strdup(ctx->arena, type_param);
    const char *method_name_copy = cbm_arena_strdup(ctx->arena, method_name);
    if (!func_qn_copy || !type_param_copy || !method_name_copy)
        return;

    int i = ctx->pending_tc_count++;
    ctx->pending_template_calls[i].func_qn = func_qn_copy;
    ctx->pending_template_calls[i].type_param = type_param_copy;
    ctx->pending_template_calls[i].method_name = method_name_copy;
    ctx->pending_template_calls[i].arg_count = arg_count;
}

typedef struct {
    CLSPContext *native;
    const void *pending;
    int pending_count;
    const char **enclosing_func;
    void (*emit)(CLSPContext *, const char *, const char *, float);
} CLSPTemplateReplay;

extern void cbm_rust_c_resolve_pending_template_calls(const CLSPTemplateReplay *,
                                                        const CBMRegisteredFunc *,
                                                        const CBMType *const *, int);
extern const CBMType **cbm_rust_c_extract_call_arg_types(
    CLSPContext *, CBMArena *, const CBMType *(*)(CLSPContext *, const TSNode *), TSNode, int *);

static void c_resolve_pending_template_calls(CLSPContext *ctx, const CBMRegisteredFunc *callee,
                                              const CBMType **args, int arg_count) {
    const CLSPTemplateReplay view = {ctx, ctx->pending_template_calls, ctx->pending_tc_count,
                                      &ctx->enclosing_func_qn, c_emit_resolved_call};
    cbm_rust_c_resolve_pending_template_calls(&view, callee, args, arg_count);
}

static const CBMType **c_extract_call_arg_types(CLSPContext *ctx, TSNode call, int *count) {
    return cbm_rust_c_extract_call_arg_types(ctx, ctx->arena, c_eval_type_expression, call, count);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_c_lsp_test_add_pending_template_call(CLSPContext *ctx, const char *caller,
                                               const char *param, const char *method) {
    c_add_pending_template_call(ctx, caller, param, method, 0);
}

const CBMType **cbm_c_lsp_test_call_argument_types(CLSPContext *ctx, TSNode call, int *count) {
    return c_extract_call_arg_types(ctx, call, count);
}

void cbm_c_lsp_test_resolve_pending_template_calls(CLSPContext *ctx, const CBMRegisteredFunc *func,
                                                    const CBMType **args, int count) {
    c_resolve_pending_template_calls(ctx, func, args, count);
}
#endif

extern const CBMType *cbm_rust_c_template_default(const char *const *, const CBMType *const *,
                                                   int, const char *);

static const CBMType *c_resolve_template_param(CLSPContext *ctx, const char *name) {
    return cbm_rust_c_template_default(ctx->template_param_names, ctx->template_param_defaults,
                                        ctx->template_param_count, name);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_c_lsp_test_parse_template_parameters(CLSPContext *ctx, TSNode node) {
    c_parse_template_params(ctx, node);
}

const CBMType *cbm_c_lsp_test_template_default(CLSPContext *ctx, const char *name) {
    return c_resolve_template_param(ctx, name);
}
#endif

// --- Helper: resolve namespace alias ---
static const char *c_resolve_ns_alias(CLSPContext *ctx, const char *name) {
    for (int i = 0; i < ctx->ns_alias_count; i++) {
        if (strcmp(ctx->ns_alias_names[i], name) == 0)
            return ctx->ns_alias_qns[i];
    }
    return NULL;
}

// --- C/C++ builtin check ---
extern bool cbm_rust_c_is_builtin_type(const char *name);
extern bool cbm_rust_c_is_builtin_func(const char *name);

#ifdef CBM_ENABLE_TEST_SEAMS
bool cbm_c_lsp_test_builtin_type(const char *name) {
    return cbm_rust_c_is_builtin_type(name);
}

bool cbm_c_lsp_test_builtin_func(const char *name) {
    return cbm_rust_c_is_builtin_func(name);
}
#endif

// --- Qualified name construction ---

// Build a qualified name from a namespace-qualified identifier.
// Converts "::" to "." for our QN format.
extern const char *cbm_rust_c_build_qn(CBMArena *arena, const char *text);

static const char *c_build_qn(CLSPContext *ctx, const char *text) {
    return cbm_rust_c_build_qn(ctx->arena, text);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const char *cbm_c_lsp_test_build_qn(CBMArena *arena, const char *text) {
    return cbm_rust_c_build_qn(arena, text);
}
#endif

typedef struct {
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    const CBMScope *scope;
    const char **using_decl_names;
    const char **using_decl_qns;
    int using_decl_count;
    const char *enclosing_class_qn;
    const char **using_namespaces;
    int using_ns_count;
    const char *current_namespace;
    const char *module_qn;
} CLSPNameLookup;

extern const char *cbm_rust_c_resolve_name(const CLSPNameLookup *, const char *, bool);

static CLSPNameLookup c_name_lookup_view(const CLSPContext *ctx) {
    return (CLSPNameLookup){
        .arena = ctx->arena,
        .registry = ctx->registry,
        .scope = ctx->current_scope,
        .using_decl_names = ctx->using_decl_names,
        .using_decl_qns = ctx->using_decl_qns,
        .using_decl_count = ctx->using_decl_count,
        .enclosing_class_qn = ctx->enclosing_class_qn,
        .using_namespaces = ctx->using_namespaces,
        .using_ns_count = ctx->using_ns_count,
        .current_namespace = ctx->current_namespace,
        .module_qn = ctx->module_qn,
    };
}

static const char *c_lookup_function_name(CLSPContext *ctx, const char *name, bool check_scope) {
    const CLSPNameLookup lookup = c_name_lookup_view(ctx);
    return cbm_rust_c_resolve_name(&lookup, name, check_scope);
}

static const char *c_resolve_name(CLSPContext *ctx, const char *name) {
    return c_lookup_function_name(ctx, name, true);
}

// Function-pointer target lookup needs the registry QN even for a name bound in scope.
static const char *c_resolve_name_to_func_qn(CLSPContext *ctx, const char *name) {
    return c_lookup_function_name(ctx, name, false);
}

// Argument-dependent lookup uses the C expression evaluator for argument types.
typedef struct {
    CLSPContext *context;
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    const char *module_qn;
    const char *(*argument_qn)(CLSPContext *, const TSNode *);
} CLSPAdlLookup;

extern const char *cbm_rust_c_adl_namespace(CBMArena *, const char *);
extern const char *cbm_rust_c_adl_resolve(const CLSPAdlLookup *, const char *, TSNode);

static const char *extract_namespace_from_qn(CBMArena *arena, const char *qn) {
    return cbm_rust_c_adl_namespace(arena, qn);
}

static const char *c_adl_argument_qn(CLSPContext *ctx, const TSNode *argument) {
    const CBMType *type = c_eval_expr_type(ctx, *argument);
    return type_to_qn(c_simplify_type(ctx, type, false));
}

static const char *c_adl_resolve(CLSPContext *ctx, const char *name, TSNode call_node) {
    if (!ctx->cpp_mode)
        return NULL;
    const CLSPAdlLookup lookup = {
        .context = ctx,
        .arena = ctx->arena,
        .registry = ctx->registry,
        .module_qn = ctx->module_qn,
        .argument_qn = c_adl_argument_qn,
    };
    return cbm_rust_c_adl_resolve(&lookup, name, call_node);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const char *cbm_c_lsp_test_adl_resolve(CLSPContext *ctx, const char *name, TSNode node) {
    return c_adl_resolve(ctx, name, node);
}

const char *cbm_c_lsp_test_adl_namespace(CBMArena *arena, const char *qn) {
    return extract_namespace_from_qn(arena, qn);
}
#endif

#ifdef CBM_ENABLE_TEST_SEAMS
const char *cbm_c_lsp_test_resolve_name(CLSPContext *ctx, const char *name, bool check_scope) {
    return check_scope ? c_resolve_name(ctx, name) : c_resolve_name_to_func_qn(ctx, name);
}
#endif

extern const char *cbm_rust_c_exact_function_target(const CLSPNameLookup *,
                                                     const CBMCLSPFunctionPointers *,
                                                     const char *, TSNode);

static const char *c_exact_function_target_from_expr(CLSPContext *ctx, TSNode expr) {
    if (!ctx)
        return NULL;
    const CLSPNameLookup lookup = c_name_lookup_view(ctx);
    return cbm_rust_c_exact_function_target(&lookup, &ctx->fp_bindings, ctx->source, expr);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const char *cbm_c_lsp_test_exact_function_target(CLSPContext *ctx, TSNode node) {
    return c_exact_function_target_from_expr(ctx, node);
}
#endif

typedef struct {
    CLSPNameLookup names;
    const char **template_param_names;
    const CBMType **template_param_defaults;
    int template_param_count;
    bool in_template;
    bool cpp_mode;
} CLSPTypeNameLookup;

extern const CBMType *cbm_rust_c_resolve_type_name(const CLSPTypeNameLookup *, const char *);

static CLSPTypeNameLookup c_type_name_lookup_view(const CLSPContext *ctx) {
    return (CLSPTypeNameLookup){
        .names = c_name_lookup_view(ctx),
        .template_param_names = ctx->template_param_names,
        .template_param_defaults = ctx->template_param_defaults,
        .template_param_count = ctx->template_param_count,
        .in_template = ctx->in_template,
        .cpp_mode = ctx->cpp_mode,
    };
}

static const CBMType *c_resolve_name_to_type(CLSPContext *ctx, const char *name) {
    const CLSPTypeNameLookup lookup = c_type_name_lookup_view(ctx);
    return cbm_rust_c_resolve_type_name(&lookup, name);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_c_lsp_test_resolve_type_name(CLSPContext *ctx, const char *name) {
    return c_resolve_name_to_type(ctx, name);
}
#endif

static const char *c_resolve_scope_class_qn(CLSPContext *ctx, const char *scope_qn);

#ifdef CBM_ENABLE_TEST_SEAMS
const char *cbm_c_lsp_test_resolve_scope_class(CLSPContext *ctx, const char *name) {
    return c_resolve_scope_class_qn(ctx, name);
}
#endif

static const CBMRegisteredFunc *c_lookup_scope_member(CLSPContext *ctx, const char *class_qn,
                                                      const char *member_name);

typedef struct {
    CLSPContext *native;
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    const char *source;
    const char *module;
    const char *namespace_qn;
    const char *(*namespace_alias)(CLSPContext *, const char *);
    const CBMType *(*parse_argument)(CLSPContext *, const TSNode *);
} CLSPTemplateTypeParser;

static const CBMType *c_parse_type_child(CLSPContext *ctx, const TSNode *node) {
    return c_parse_type_node(ctx, *node);
}

static CLSPTemplateTypeParser c_template_type_parser(CLSPContext *ctx) {
    return (CLSPTemplateTypeParser){
        .native = ctx,
        .arena = ctx->arena,
        .registry = ctx->registry,
        .source = ctx->source,
        .module = ctx->module_qn,
        .namespace_qn = ctx->current_namespace,
        .namespace_alias = c_resolve_ns_alias,
        .parse_argument = c_parse_type_child,
    };
}

typedef struct {
    CLSPTemplateTypeParser template_parser;
    CLSPTypeNameLookup names;
    const CBMType *(*evaluate)(CLSPContext *, const TSNode *);
    const CBMType *(*anonymous_struct)(CBMArena *);
} CLSPTypeAstParser;

extern const CBMType *cbm_rust_c_parse_type_node(const CLSPTypeAstParser *, TSNode);
extern const CBMType *cbm_rust_c_parse_declaration_type(const CLSPTypeAstParser *, TSNode);

static const CBMType *c_eval_type_expression(CLSPContext *ctx, const TSNode *node) {
    return c_eval_expr_type(ctx, *node);
}

static const CBMType *c_anonymous_struct_type(CBMArena *arena) {
    CBMType *type = cbm_arena_alloc(arena, sizeof(CBMType));
    memset(type, 0, sizeof(*type));
    type->kind = CBM_TYPE_STRUCT;
    return type;
}

static CLSPTypeAstParser c_type_ast_parser(CLSPContext *ctx) {
    return (CLSPTypeAstParser){
        .template_parser = c_template_type_parser(ctx),
        .names = c_type_name_lookup_view(ctx),
        .evaluate = c_eval_type_expression,
        .anonymous_struct = c_anonymous_struct_type,
    };
}

const CBMType *c_parse_type_node(CLSPContext *ctx, TSNode node) {
    if (ts_node_is_null(node))
        return cbm_type_unknown();
    const CLSPTypeAstParser parser = c_type_ast_parser(ctx);
    return cbm_rust_c_parse_type_node(&parser, node);
}

// Get the QN string from a type (for member lookup)
static const char *type_to_qn(const CBMType *t) {
    if (!t)
        return NULL;
    switch (t->kind) {
    case CBM_TYPE_NAMED:
        return t->data.named.qualified_name;
    case CBM_TYPE_TEMPLATE:
        return t->data.template_type.template_name;
    default:
        return NULL;
    }
}

// ============================================================================
// c_eval_expr_type: recursive expression type evaluator
// ============================================================================

static const CBMType *c_eval_expr_type_inner(CLSPContext *ctx, TSNode node);

/* Stack guard: the evaluator recurses once per expression NESTING level (a
 * call argument, a lambda body, an operand outside a chain). The links of a
 * left-associative chain are not nesting and do not count against it; see
 * c_eval_chain_operands.
 * There is deliberately NO per-file work budget (#1527): the 10000-step cap
 * that used to sit here (#323) left every later expression in a large file
 * unresolved while the file still reported status `indexed`. What it was
 * containing -- a fluent chain re-evaluating its receiver at every link, 2^N
 * evaluations (the Bitcoin versionbits hang) -- is removed at the root by the
 * per-evaluation memo below. */
#define C_EVAL_DEPTH_LIMIT 256

static void *c_eval_memo_alloc(CLSPContext *ctx, size_t size) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (ctx->test_memo_allocations_left == 0)
        return NULL;
    if (ctx->test_memo_allocations_left > 0)
        ctx->test_memo_allocations_left--;
#endif
    return cbm_arena_alloc(ctx->arena, size);
}

typedef struct {
    struct CLSPEvalMemoSlot *slots;
    int *used;
    int capacity;
    int count;
} CLSPMemoView;

extern void cbm_rust_c_eval_memo_reset(struct CLSPEvalMemoSlot *, const int *, int);
extern const CBMType *cbm_rust_c_eval_memo_lookup(const struct CLSPEvalMemoSlot *, int,
                                                 const void *);
extern bool cbm_rust_c_eval_memo_insert(CLSPMemoView *, const void *, const CBMType *,
                                        CLSPContext *, void *(*)(CLSPContext *, size_t));

static void c_eval_memo_reset(CLSPContext *ctx) {
    cbm_rust_c_eval_memo_reset(ctx->eval_memo, ctx->eval_memo_used, ctx->eval_memo_count);
    ctx->eval_memo_count = 0;
}

static const CBMType *c_eval_memo_lookup(const CLSPContext *ctx, const void *id) {
    return cbm_rust_c_eval_memo_lookup(ctx->eval_memo, ctx->eval_memo_cap, id);
}

/* A rejected allocation stops refinement. Keep the old table available until then. */
static bool c_eval_memo_insert(CLSPContext *ctx, const void *id, const CBMType *result) {
    CLSPMemoView memo = {ctx->eval_memo, ctx->eval_memo_used, ctx->eval_memo_cap,
                         ctx->eval_memo_count};
    if (!cbm_rust_c_eval_memo_insert(&memo, id, result, ctx, c_eval_memo_alloc))
        return false;
    ctx->eval_memo = memo.slots;
    ctx->eval_memo_used = memo.used;
    ctx->eval_memo_cap = memo.capacity;
    ctx->eval_memo_count = memo.count;
    return true;
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_c_lsp_test_eval_memo_reset(CLSPContext *ctx) {
    c_eval_memo_reset(ctx);
}

const CBMType *cbm_c_lsp_test_eval_memo_lookup(const CLSPContext *ctx, const void *id) {
    return c_eval_memo_lookup(ctx, id);
}

bool cbm_c_lsp_test_eval_memo_insert(CLSPContext *ctx, const void *id, const CBMType *type) {
    return c_eval_memo_insert(ctx, id, type);
}
#endif

/* --- Left-associative chains are evaluated iteratively ------------------
 * A chain's length is not nesting. `a + b + ... + z`, `x.a().b()...`,
 * `p->f->g`, `m[i][j]`, consequence-nested `c ? (d ? ..) : e`, runs of
 * parentheses and comma lists are left-deep trees in which every link first
 * evaluates ONE operand and derives its own type from that operand's type.
 * Recursing through them spent native stack and a C_EVAL_DEPTH_LIMIT unit per
 * link, so a 300-term sum exceeded the guard and rolled back the whole file.
 *
 * c_eval_expr_type therefore first walks down the chain operands below the
 * node, then evaluates them innermost first, each at the caller's depth. When
 * a link is evaluated, its chain operand is already memoized, so the
 * evaluator's own recursive call into it is a memo hit one frame deep. The
 * types are exactly the recursive ones: every node is still evaluated by
 * c_eval_expr_type_inner, evaluation never mutates scope or context within
 * one outermost call (the memo relies on the same fact), and only an operand
 * the inner evaluator evaluates first and unconditionally is pre-evaluated,
 * so no node is evaluated that the recursion would not have evaluated.
 * Operands in any other position (call arguments, lambda bodies, std::move
 * operands, unary operands, ...) are genuine nesting and still count depth. */

#ifdef CBM_ENABLE_TEST_SEAMS
extern void cbm_rust_c_chain_operand(TSNode, const char *, uint32_t, TSNode *);
extern bool cbm_rust_c_eval_chain_push(CBMArena *, TSNode **, int *, int *, TSNode);

TSNode cbm_c_lsp_test_chain_operand(TSNode node, const char *source, int source_len) {
    TSNode selected;
    cbm_rust_c_chain_operand(node, source, (uint32_t)source_len, &selected);
    return selected;
}

bool cbm_c_lsp_test_chain_push(CLSPContext *ctx, TSNode link) {
    return cbm_rust_c_eval_chain_push(ctx->arena, &ctx->eval_chain, &ctx->eval_chain_len,
                                      &ctx->eval_chain_cap, link);
}
#endif

static const CBMType *c_eval_expr_type_node(CLSPContext *ctx, TSNode node);

typedef struct {
    CLSPContext *context;
    CBMArena *arena;
    const char *source;
    uint32_t source_len;
    TSNode **nodes;
    int *len;
    int *capacity;
    const CBMType *(*lookup)(const CLSPContext *, const void *);
    bool (*evaluate)(CLSPContext *, const TSNode *);
} CLSPChainWalk;

extern void cbm_rust_c_eval_chain_operands(const CLSPChainWalk *, TSNode);

static bool c_eval_chain_link(CLSPContext *ctx, const TSNode *link) {
    (void)c_eval_expr_type_node(ctx, *link);
    return ctx->eval_failure == CBM_LSP_COMPLETE;
}

static void c_eval_chain_operands(CLSPContext *ctx, TSNode node) {
    const CLSPChainWalk walk = {
        .context = ctx,
        .arena = ctx->arena,
        .source = ctx->source,
        .source_len = (uint32_t)ctx->source_len,
        .nodes = &ctx->eval_chain,
        .len = &ctx->eval_chain_len,
        .capacity = &ctx->eval_chain_cap,
        .lookup = c_eval_memo_lookup,
        .evaluate = c_eval_chain_link,
    };
    cbm_rust_c_eval_chain_operands(&walk, node);
}

#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_c_lsp_test_chain_operands(CLSPContext *ctx, TSNode node) {
    c_eval_chain_operands(ctx, node);
}
#endif

_Static_assert(sizeof(CBMLSPStatus) == sizeof(unsigned int) &&
                   _Alignof(CBMLSPStatus) == _Alignof(unsigned int) && CBM_LSP_COMPLETE == 0,
               "The Rust evaluator uses the native status layout");

typedef struct {
    CLSPContext *native;
    int *depth;
    uint32_t *truncations;
    CBMLSPStatus *failure;
    int depth_limit;
    CBMLSPStatus memo_failed;
    CBMLSPStatus depth_exceeded;
    void (*reset)(CLSPContext *);
    const CBMType *(*lookup)(const CLSPContext *, const void *);
    bool (*insert)(CLSPContext *, const void *, const CBMType *);
    void (*chain)(CLSPContext *, TSNode);
    const CBMType *(*inner)(CLSPContext *, const TSNode *);
} CLSPEvalControl;

extern const CBMType *cbm_rust_c_eval_expr(const CLSPEvalControl *, TSNode);
extern const CBMType *cbm_rust_c_eval_expr_node(const CLSPEvalControl *, TSNode);

static const CBMType *c_eval_expr_inner_counted(CLSPContext *ctx, const TSNode *node) {
    CBM_LSP_WORK(1);
    return c_eval_expr_type_inner(ctx, *node);
}

static CLSPEvalControl c_eval_control(CLSPContext *ctx) {
    return (CLSPEvalControl){
        .native = ctx,
        .depth = &ctx->eval_depth,
        .truncations = &ctx->eval_truncations,
        .failure = &ctx->eval_failure,
        .depth_limit = C_EVAL_DEPTH_LIMIT,
        .memo_failed = CBM_LSP_MEMO_FAILED,
        .depth_exceeded = CBM_LSP_DEPTH_EXCEEDED,
        .reset = c_eval_memo_reset,
        .lookup = c_eval_memo_lookup,
        .insert = c_eval_memo_insert,
        .chain = c_eval_chain_operands,
        .inner = c_eval_expr_inner_counted,
    };
}

static const CBMType *c_eval_expr_type_node(CLSPContext *ctx, TSNode node) {
    const CLSPEvalControl eval = c_eval_control(ctx);
    return cbm_rust_c_eval_expr_node(&eval, node);
}

const CBMType *c_eval_expr_type(CLSPContext *ctx, TSNode node) {
    const CLSPEvalControl eval = c_eval_control(ctx);
    return cbm_rust_c_eval_expr(&eval, node);
}

typedef struct {
    CLSPContext *native;
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    const char *module;
    const CBMType *(*evaluate)(CLSPContext *, const TSNode *);
    const CBMType *(*parse)(CLSPContext *, const TSNode *);
    const char *(*text)(CLSPContext *, const TSNode *);
} CLSPValueEvaluation;

extern const CBMType *cbm_rust_c_eval_value_expr(const CLSPValueEvaluation *, TSNode,
                                                 const char *);

typedef struct {
    CLSPValueEvaluation ast;
    const CBMScope *scope;
    const char *enclosing_class;
    bool in_template;
    const char *(*resolve_name)(CLSPContext *, const char *);
    const CBMType *(*resolve_type)(CLSPContext *, const char *);
    const char *(*build_qn)(CLSPContext *, const char *);
    const char *(*scope_class)(CLSPContext *, const char *);
    const CBMRegisteredFunc *(*scope_member)(CLSPContext *, const char *, const char *);
    const CBMType *(*field_type)(CLSPContext *, const char *, const char *);
    const CBMType *(*template_default)(CLSPContext *, const char *);
} CLSPLookupEvaluation;

extern const CBMType *cbm_rust_c_eval_lookup_expr(const CLSPLookupEvaluation *, TSNode,
                                                  const char *);

static const char *c_node_text_ref(CLSPContext *ctx, const TSNode *node) {
    return c_node_text(ctx, *node);
}

typedef struct {
    CLSPValueEvaluation ast;
    const char ***names;
    const CBMType ***defaults;
    int *count;
} CLSPTemplateParameters;

extern void cbm_rust_c_parse_template_parameters(const CLSPTemplateParameters *, TSNode);

static void c_parse_template_params(CLSPContext *ctx, TSNode node) {
    const CLSPTemplateParameters view = {
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .names = &ctx->template_param_names,
        .defaults = &ctx->template_param_defaults,
        .count = &ctx->template_param_count,
    };
    cbm_rust_c_parse_template_parameters(&view, node);
}

static const CBMType *c_eval_expr_type_inner(CLSPContext *ctx, TSNode node) {
    const char *kind = ts_node_type(node);
    const CLSPLookupEvaluation evaluation = {
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .scope = ctx->current_scope,
        .enclosing_class = ctx->enclosing_class_qn,
        .in_template = ctx->in_template,
        .resolve_name = c_resolve_name,
        .resolve_type = c_resolve_name_to_type,
        .build_qn = c_build_qn,
        .scope_class = c_resolve_scope_class_qn,
        .scope_member = c_lookup_scope_member,
        .field_type = c_lookup_field_type,
        .template_default = c_resolve_template_param,
    };
    const CBMType *type = cbm_rust_c_eval_lookup_expr(&evaluation, node, kind);
    return type ? type : cbm_rust_c_eval_value_expr(&evaluation.ast, node, kind);
}

// ============================================================================
// c_lookup_member: method/field lookup with base class traversal
// ============================================================================

typedef void *(*CSetAllocate)(size_t, size_t);

extern uint64_t cbm_rust_c_neg_memo_hash(const char *, const char *);
extern uint64_t cbm_rust_c_field_ref_hash(const char *, const char *, const char *);
extern bool cbm_rust_c_u64_set_contains(const uint64_t *, int, uint64_t);
extern bool cbm_rust_c_u64_set_insert(uint64_t **, int *, int *, uint64_t, CSetAllocate);
extern void cbm_rust_c_u64_set_free(uint64_t **, int *, int *);

static bool c_neg_memo_contains(const void *native, uint64_t h) {
    const CLSPContext *ctx = native;
    return cbm_rust_c_u64_set_contains(ctx->neg_memo, ctx->neg_memo_cap, h);
}

static void c_neg_memo_insert(void *native, uint64_t h) {
    CLSPContext *ctx = native;
    // A failed initial allocation leaves the memo empty. Failed growth keeps the table.
    (void)cbm_rust_c_u64_set_insert(&ctx->neg_memo, &ctx->neg_memo_cap,
                                    &ctx->neg_memo_count, h, calloc);
}

static void c_neg_memo_free(CLSPContext *ctx) {
    cbm_rust_c_u64_set_free(&ctx->neg_memo, &ctx->neg_memo_cap, &ctx->neg_memo_count);
    cbm_rust_c_u64_set_free(&ctx->field_ref_seen, &ctx->field_ref_seen_cap, &ctx->field_ref_seen_count);
}


// True if any BASE class of type_qn (not type_qn itself) declares member_name —
// i.e. a method found directly on type_qn is an OVERRIDE of an inherited method.
// This mirrors the existing virtual-dispatch notion (a derived override of a base
// method) for the case where the override is resolved directly on the derived
// type rather than through the base.
/* Type of the idx-th declared field, for structured-binding decomposition.
 * field_types[] is parallel to field_names[] and may hold NULL entries, so
 * only field_names[] bounds it: a binding list longer than the field list
 * (ill-formed, but present in compiler test suites) must yield NULL, never
 * read past the array into the next arena object (#1743). */
static const CBMType *c_struct_field_type_at(const CBMRegisteredType *rt, int idx) {
    if (!rt || !rt->field_names || !rt->field_types || idx < 0) {
        return NULL;
    }
    for (int i = 0; i < idx; i++) {
        if (!rt->field_names[i]) {
            return NULL;
        }
    }
    return rt->field_names[idx] ? rt->field_types[idx] : NULL;
}

/* Borrowed registry rows for c_field_lookup/mod.rs. The callbacks expose the
 * exact and short-name indexes, including shared-registry shadowing. */
typedef struct {
    const CBMRegisteredType *identity;
    const char *qualified_name;
    const char *alias_of;
    const char *const *bases;
    const char *const *field_names;
    const CBMType *const *field_types;
} CFieldRecord;

typedef bool (*CFieldVisit)(void *state, CFieldRecord row);
typedef void (*CFieldVisitShort)(const void *data, const char *name, CFieldVisit visit,
                                  void *state);

typedef struct {
    const void *data;
    CFieldRecord (*exact)(const void *data, const char *name);
    CFieldRecord (*exact_long_in_module)(const void *data, const char *name);
    CFieldVisitShort visit_short;
    const char *module;
    const char *const *includes;
    size_t include_count;
} CFieldRegistry;

extern const CBMRegisteredType *mori_c_field_lookup(const CFieldRegistry *registry,
                                                    const char *type_qn, const char *field_name,
                                                    const CBMType **field_type);

static CFieldRecord c_field_record(const CBMRegisteredType *record) {
    if (!record)
        return (CFieldRecord){0};
    return (CFieldRecord){record,
                          record->qualified_name,
                          record->alias_of,
                          record->embedded_types,
                          record->field_names,
                          record->field_types};
}

static CFieldRecord c_field_exact(const void *data, const char *name) {
    const CLSPContext *ctx = data;
    return c_field_record(cbm_registry_lookup_type(ctx->registry, name));
}

static CFieldRecord c_field_exact_long_in_module(const void *data, const char *name) {
    const CLSPContext *ctx = data;
    const char *prefixed = cbm_arena_sprintf(ctx->arena, "%s.%s", ctx->module_qn, name);
    return c_field_exact(ctx, prefixed);
}

static void c_field_visit_short(const void *data, const char *name, CFieldVisit visit,
                                void *state) {
    const CLSPContext *ctx = data;
    CBMTypeShortIter it;
    cbm_registry_types_by_short_name_chain(ctx->registry, name, &it);
    int index;
    while ((index = cbm_type_short_iter_next(&it)) >= 0) {
        if (!visit(state, c_field_record(&it.reg->types[index])))
            return;
    }
}

typedef struct {
    CLSPContext *native;
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    const CBMScope *scope;
    const char *module;
    size_t module_len;
    bool registry_shared;
    CFieldVisitShort visit_short;
    bool (*memo_contains)(const void *, uint64_t);
    void (*memo_insert)(void *, uint64_t);
} CLSPMemberLookup;

extern const CBMRegisteredFunc *cbm_rust_c_lookup_member(const CLSPMemberLookup *, const char *,
                                                         const char *, int);
extern bool cbm_rust_c_base_declares_member(const CLSPMemberLookup *, const char *, const char *);
extern const CBMType *cbm_rust_c_simplify_type(const CLSPMemberLookup *, const CBMType *, bool,
                                              bool, const char *const *, const CBMType *const *,
                                              int);

static CLSPMemberLookup c_member_lookup_view(CLSPContext *ctx) {
    return (CLSPMemberLookup){
        .native = ctx,
        .arena = ctx->arena,
        .registry = ctx->registry,
        .scope = ctx->current_scope,
        .module = ctx->module_qn,
        .module_len = ctx->module_qn_len,
        .registry_shared = ctx->registry_shared,
        .visit_short = c_field_visit_short,
        .memo_contains = c_neg_memo_contains,
        .memo_insert = c_neg_memo_insert,
    };
}

const CBMRegisteredFunc *c_lookup_member(CLSPContext *ctx, const char *type_qn,
                                          const char *member_name) {
    const CLSPMemberLookup view = c_member_lookup_view(ctx);
    return cbm_rust_c_lookup_member(&view, type_qn, member_name, 0);
}

/* A pinned class scope starts below depth zero to omit the short-name fallback. */
static const CBMRegisteredFunc *c_lookup_scope_member(CLSPContext *ctx, const char *class_qn,
                                                      const char *member_name) {
    const CLSPMemberLookup view = c_member_lookup_view(ctx);
    return cbm_rust_c_lookup_member(&view, class_qn, member_name, 1);
}

static bool c_base_declares_member(CLSPContext *ctx, const char *type, const char *name) {
    const CLSPMemberLookup view = c_member_lookup_view(ctx);
    return cbm_rust_c_base_declares_member(&view, type, name);
}

const CBMType *c_simplify_type(CLSPContext *ctx, const CBMType *type, bool unwrap_pointer) {
    const CLSPMemberLookup view = c_member_lookup_view(ctx);
    return cbm_rust_c_simplify_type(&view, type, unwrap_pointer, ctx->in_template,
                                     ctx->template_param_names, ctx->template_param_defaults,
                                     ctx->template_param_count);
}

extern const char *cbm_rust_c_resolve_scope_class(CBMArena *, const CBMTypeRegistry *,
                                                    const char *, const char *, const void *,
                                                    CFieldVisitShort);

static const char *c_resolve_scope_class_qn(CLSPContext *ctx, const char *scope_qn) {
    return cbm_rust_c_resolve_scope_class(ctx->arena, ctx->registry, ctx->module_qn, scope_qn,
                                         ctx, c_field_visit_short);
}

/* The registered type a member access is made on (field_name NULL), the type
 * that declares field_name (field_type NULL), or the declared field's type.
 * The lookup walks aliases and base classes; see c_field_lookup/mod.rs. */
static const CBMRegisteredType *c_find_field(CLSPContext *ctx, const char *type_qn,
                                             const char *field_name, const CBMType **field_type) {
    if (!ctx->registry)
        return NULL;
    CFieldRegistry registry = {.data = ctx,
                               .exact = c_field_exact,
                               .exact_long_in_module = c_field_exact_long_in_module,
                               .visit_short = c_field_visit_short,
                               .module = ctx->module_qn,
                               .includes = ctx->include_ns_qns,
                               .include_count = (size_t)ctx->include_count};
    return mori_c_field_lookup(&registry, type_qn, field_name, field_type);
}

static const CBMType *c_lookup_field_type(CLSPContext *ctx, const char *type_qn,
                                          const char *field_name) {
    const CBMType *type = NULL;
    if (!field_name)
        return NULL;
    c_find_field(ctx, type_qn, field_name, &type);
    return type;
}

static const CBMRegisteredType *c_lookup_field_owner(CLSPContext *ctx, const char *type_qn,
                                                     const char *field_name) {
    if (!field_name)
        return NULL;
    return c_find_field(ctx, type_qn, field_name, NULL);
}

static const CBMRegisteredType *c_resolve_field_owner_type(CLSPContext *ctx, const char *type_qn) {
    return c_find_field(ctx, type_qn, NULL, NULL);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMRegisteredType *cbm_c_lsp_test_field_lookup(CBMArena *arena,
                                                     const CBMTypeRegistry *registry,
                                                     const char *module_qn,
                                                     const char **include_ns_qns, int include_count,
                                                     const char *type_qn, const char *field_name,
                                                     const CBMType **field_type) {
    CLSPContext ctx = {0};
    ctx.arena = arena;
    ctx.registry = registry;
    ctx.module_qn = module_qn;
    ctx.include_ns_qns = include_ns_qns;
    ctx.include_count = include_count;
    if (!field_name)
        return c_resolve_field_owner_type(&ctx, type_qn);
    if (field_type) {
        *field_type = c_lookup_field_type(&ctx, type_qn, field_name);
        return NULL;
    }
    return c_lookup_field_owner(&ctx, type_qn, field_name);
}
#endif

// ============================================================================
// c_process_statement: bind variables from statements
// ============================================================================

// Parse a declaration to extract type and declarators
static const CBMType *c_parse_declaration_type(CLSPContext *ctx, TSNode node) {
    const CLSPTypeAstParser parser = c_type_ast_parser(ctx);
    return cbm_rust_c_parse_declaration_type(&parser, node);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_c_lsp_test_parse_declaration_type(CLSPContext *ctx, TSNode node) {
    return c_parse_declaration_type(ctx, node);
}
#endif

typedef struct {
    CLSPValueEvaluation ast;
    CBMScope *scope;
    int control_depth;
    const CBMType *(*parse_decl)(CLSPContext *, const TSNode *);
    const CBMType *(*field_at)(const CBMRegisteredType *, int);
    void (*bind)(CBMScope *, const char *, const CBMType *);
    const char *(*exact)(CLSPContext *, const TSNode *);
    const char *(*dynamic)(CLSPContext *, const TSNode *, bool *);
    void (*pointer_add)(CLSPContext *, const char *, const char *);
    int (*pointer_find)(CLSPContext *, const char *);
    void (*pointer_update)(CLSPContext *, const char *, const char *);
} CLSPDeclarationBindings;

extern void cbm_rust_c_bind_declaration(const CLSPDeclarationBindings *, TSNode, bool);

static const char *c_exact_function_target_ref(CLSPContext *ctx, const TSNode *node) {
    return c_exact_function_target_from_expr(ctx, *node);
}

static const char *c_extract_dll_resolve_name_ref(CLSPContext *ctx, const TSNode *node,
                                                  bool *has_cast) {
    return c_extract_dll_resolve_name(ctx, *node, has_cast);
}

static CLSPDeclarationBindings c_declaration_bindings_view(CLSPContext *ctx) {
    return (CLSPDeclarationBindings){
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .scope = ctx->current_scope,
        .control_depth = ctx->control_flow_depth,
        .parse_decl = c_parse_decl_ref,
        .field_at = c_struct_field_type_at,
        .bind = cbm_scope_bind,
        .exact = c_exact_function_target_ref,
        .dynamic = c_extract_dll_resolve_name_ref,
        .pointer_add = c_add_fp_target,
        .pointer_find = c_find_fp_binding_index,
        .pointer_update = c_update_fp_target,
    };
}

static void c_bind_declaration(CLSPContext *ctx, TSNode node, bool assignment) {
    const CLSPDeclarationBindings view = c_declaration_bindings_view(ctx);
    cbm_rust_c_bind_declaration(&view, node, assignment);
}

typedef struct {
    CLSPDeclarationBindings declarations;
    const char *namespace_qn;
    const char *(*build_qn)(CLSPContext *, const char *);
    void (*add_namespace)(CLSPContext *, const char *);
    void (*add_using)(CLSPContext *, const char *, const char *);
    void (*add_namespace_alias)(CLSPContext *, const char *, const char *);
} CLSPScopeBindings;

extern void cbm_rust_c_bind_scope_statement(const CLSPScopeBindings *, TSNode, const char *);

static void c_bind_scope_statement(CLSPContext *ctx, TSNode node, const char *kind) {
    const CLSPScopeBindings view = {
        .declarations = c_declaration_bindings_view(ctx),
        .namespace_qn = ctx->current_namespace,
        .build_qn = c_build_qn,
        .add_namespace = c_add_using_namespace,
        .add_using = c_add_using_decl,
        .add_namespace_alias = c_add_ns_alias,
    };
    cbm_rust_c_bind_scope_statement(&view, node, kind);
}

void c_process_statement(CLSPContext *ctx, TSNode node) {
    if (ctx->eval_failure)
        return;
    if (ts_node_is_null(node))
        return;
    const char *kind = ts_node_type(node);

    const bool assignment = strcmp(kind, "assignment_expression") == 0;
    if (assignment || strcmp(kind, "declaration") == 0) {
        c_bind_declaration(ctx, node, assignment);
        return;
    }

    c_bind_scope_statement(ctx, node, kind);
}

// ============================================================================
// Emit helpers
// ============================================================================

static void c_log_free_operator_candidate(CLSPContext *ctx, const CBMRegisteredFunc *candidate,
                                          const char *left_qn, const char *right_qn,
                                          bool associated, bool signature_matches) {
    const CBMType *const *params =
        candidate->signature && candidate->signature->kind == CBM_TYPE_FUNC
            ? candidate->signature->data.func.param_types
            : NULL;
    int param_count = 0;
    while (params && params[param_count]) {
        param_count++;
    }
    const char *p0 = param_count > 0 ? type_to_qn(c_simplify_type(ctx, params[0], false)) : NULL;
    const char *p1 = param_count > 1 ? type_to_qn(c_simplify_type(ctx, params[1], false)) : NULL;
    fprintf(stderr,
            "  [clsp] free operator candidate=%s lhs=%s rhs=%s associated=%d "
            "signature=%d p0=%s p1=%s extra=%d\n",
            candidate->qualified_name, left_qn ? left_qn : "?", right_qn ? right_qn : "?",
            associated, signature_matches, p0 ? p0 : "?", p1 ? p1 : "?", param_count > 2);
}

typedef bool (*CLSPVisitOperator)(void *, const CBMRegisteredFunc *);

static void c_visit_free_operator_candidates(const CBMTypeRegistry *registry, const char *name,
                                              CLSPVisitOperator visit, void *state) {
    CBMFreeFuncIter it;
    cbm_registry_free_funcs_by_short_name_chain(registry, name, &it);
    for (int index = cbm_free_func_iter_next(&it); index >= 0;
         index = cbm_free_func_iter_next(&it)) {
        if (index < it.reg->func_count && !visit(state, &it.reg->funcs[index]))
            return;
    }
}

typedef struct {
    CLSPContext *native;
    CBMArena *arena;
    const CBMTypeRegistry *registry;
    const char *module;
    const char *namespace_qn;
    void (*visit_free)(const CBMTypeRegistry *, const char *, CLSPVisitOperator, void *);
    void (*debug_candidate)(CLSPContext *, const CBMRegisteredFunc *, const char *,
                            const char *, bool, bool);
} CLSPOperatorLookup;

extern const CBMRegisteredFunc *cbm_rust_c_lookup_free_operator(
    const CLSPOperatorLookup *, const char *, const CBMType *, const CBMType *, bool);
extern const CBMRegisteredFunc *cbm_rust_c_lookup_member_operator(
    const CLSPOperatorLookup *, const char *, const char *, int);

static CLSPOperatorLookup c_operator_lookup_view(CLSPContext *ctx) {
    return (CLSPOperatorLookup){ctx, ctx->arena, ctx->registry, ctx->module_qn,
                                ctx->current_namespace, c_visit_free_operator_candidates,
                                ctx->debug ? c_log_free_operator_candidate : NULL};
}

static const CBMRegisteredFunc *c_lookup_free_operator(CLSPContext *ctx, const char *name,
                                                       const CBMType *left, const CBMType *right) {
    if (!ctx)
        return NULL;
    const CLSPOperatorLookup view = c_operator_lookup_view(ctx);
    return cbm_rust_c_lookup_free_operator(&view, name, left, right, false);
}

static const CBMRegisteredFunc *c_lookup_free_unary_operator(CLSPContext *ctx, const char *name,
                                                             const CBMType *operand) {
    if (!ctx)
        return NULL;
    const CLSPOperatorLookup view = c_operator_lookup_view(ctx);
    return cbm_rust_c_lookup_free_operator(&view, name, operand, NULL, true);
}

static const CBMRegisteredFunc *c_lookup_member_operator_by_arity(CLSPContext *ctx,
                                                                  const char *receiver,
                                                                  const char *name, int arity) {
    if (!ctx)
        return NULL;
    const CLSPOperatorLookup view = c_operator_lookup_view(ctx);
    return cbm_rust_c_lookup_member_operator(&view, receiver, name, arity);
}

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMRegisteredFunc *cbm_c_lsp_test_lookup_operator(CLSPContext *ctx, const char *receiver,
                                                       const char *name, const CBMType *left,
                                                       const CBMType *right, int arity) {
    if (receiver)
        return c_lookup_member_operator_by_arity(ctx, receiver, name, arity);
    if (right)
        return c_lookup_free_operator(ctx, name, left, right);
    return c_lookup_free_unary_operator(ctx, name, left);
}
#endif

/* The first three operations share the CBMResolvedKind values. */
enum { C_OUTPUT_UNRESOLVED = CBM_RESOLVED_FIELD_REFERENCE + 1 };

typedef struct {
    CBMArena *arena;
    CBMResolvedCallArray *rows;
    const char *caller;
    bool *owner_error;
    struct {
        uint32_t start;
        uint32_t end;
        CBMSourceOrigin origin;
    } site;
} CLSPCallOutput;

extern void cbm_rust_c_emit_output(const CLSPCallOutput *output, uint32_t operation,
                                 const char *target, const char *detail, const char *strategy,
                                 float confidence);

void cbm_c_push_output(CBMResolvedCallArray *rows, CBMArena *arena, const CBMResolvedCall *row);
void cbm_c_push_output(CBMResolvedCallArray *rows, CBMArena *arena, const CBMResolvedCall *row) {
    cbm_resolvedcall_push(rows, arena, *row);
}

static CLSPCallOutput c_call_output(CLSPContext *ctx, TSNode site) {
    CLSPCallOutput output = {
        .arena = ctx->arena,
        .rows = ctx->resolved_calls,
        .caller = ctx->enclosing_func_qn,
        .owner_error = ctx->test_definition_owners ? &ctx->test_owner_error : NULL,
        .site.origin = ctx->source_origin,
    };
    if (!ts_node_is_null(site)) {
        output.site.start = ts_node_start_byte(site);
        output.site.end = ts_node_end_byte(site);
    }
    return output;
}

#ifdef CBM_ENABLE_TEST_SEAMS
static bool c_use_c_output(void) {
    const char *setting = getenv("CBM_TEST_C_LSP_OUTPUT_C");
    return setting && strcmp(setting, "1") == 0;
}

/* The additive owner APIs publish rows that outlive their input owner,
 * definition and registry arenas. A registry entry may borrow a caller's QN,
 * so copy the published strings at the common emission boundary. NULL-owner
 * legacy calls retain their existing allocation and borrowing behavior. */
static void c_publish_resolved_call(CLSPContext *ctx, CBMResolvedCall call) {
    if (ctx->test_definition_owners) {
        const char **strings[] = {&call.caller_qn, &call.callee_qn, &call.strategy, &call.reason};
        for (size_t i = 0; i < sizeof(strings) / sizeof(strings[0]); i++) {
            if (!*strings[i])
                continue;
            *strings[i] = cbm_arena_strdup(ctx->arena, *strings[i]);
            if (!*strings[i]) {
                ctx->test_owner_error = true;
                return; /* No row containing a borrowed or failed string escapes. */
            }
        }
    }
    cbm_resolvedcall_push(ctx->resolved_calls, ctx->arena, call);
}

static void c_emit_resolved_call_orig_at_c(CLSPContext *ctx, const char *callee_qn, const char *orig,
                                         const char *strategy, float confidence, TSNode site) {
    if (!ctx->resolved_calls || !callee_qn || !ctx->enclosing_func_qn)
        return;
    CBMResolvedCall rc = {0};
    rc.caller_qn = ctx->enclosing_func_qn;
    rc.callee_qn = callee_qn;
    rc.strategy = strategy;
    rc.confidence = confidence;
    // For a data-flow resolution (e.g. a function pointer `fp` resolved to its
    // target), `reason` carries the ORIGINAL textual callee name the LSP
    // resolved FROM, so the pipeline join can match the call site on that name
    // even though it differs from the resolved callee_qn's short name. `reason`
    // is otherwise NULL for resolved calls and is never read for them by the
    // pipeline consumers, so this overload is side-effect-free.
    rc.reason = orig;
    rc.source_origin = ctx->source_origin;
    if (!ts_node_is_null(site)) {
        rc.site_start_byte = ts_node_start_byte(site);
        rc.site_end_byte = ts_node_end_byte(site);
    }
    c_publish_resolved_call(ctx, rc);
}

#endif

static void c_emit_resolved_call_orig_at(CLSPContext *ctx, const char *callee_qn, const char *orig,
                                        const char *strategy, float confidence, TSNode site) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (c_use_c_output()) {
        c_emit_resolved_call_orig_at_c(ctx, callee_qn, orig, strategy, confidence, site);
        return;
    }
#endif
    // Preserve the original spelling so data-flow calls join at their source name.
    const CLSPCallOutput output = c_call_output(ctx, site);
    cbm_rust_c_emit_output(&output, CBM_RESOLVED_INVOCATION, callee_qn, orig, strategy, confidence);
}

static void c_emit_resolved_call_orig(CLSPContext *ctx, const char *callee_qn, const char *orig,
                                      const char *strategy, float confidence) {
    c_emit_resolved_call_orig_at(ctx, callee_qn, orig, strategy, confidence, (TSNode){0});
}

static void c_emit_resolved_call(CLSPContext *ctx, const char *callee_qn, const char *strategy,
                                 float confidence) {
    c_emit_resolved_call_orig(ctx, callee_qn, NULL, strategy, confidence);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static void c_emit_resolved_reference_at_c(CLSPContext *ctx, const char *callee_qn,
                                         const char *source_name, TSNode site) {
    if (!ctx->resolved_calls || !callee_qn || !ctx->enclosing_func_qn || ts_node_is_null(site)) {
        return;
    }
    const char *target_leaf = strrchr(callee_qn, '.');
    target_leaf = target_leaf ? target_leaf + 1 : callee_qn;
    CBMResolvedCall resolved = {0};
    resolved.caller_qn = ctx->enclosing_func_qn;
    resolved.callee_qn = callee_qn;
    resolved.strategy = source_name && strcmp(source_name, target_leaf) != 0 ? "lsp_callable_alias"
                                                                             : "lsp_callable_value";
    resolved.confidence = 0.95f;
    resolved.reason = source_name;
    resolved.kind = CBM_RESOLVED_CALL_REFERENCE;
    resolved.site_start_byte = ts_node_start_byte(site);
    resolved.site_end_byte = ts_node_end_byte(site);
    resolved.source_origin = ctx->source_origin;
    c_publish_resolved_call(ctx, resolved);
}
#endif

static void c_emit_resolved_reference_at(CLSPContext *ctx, const char *callee_qn,
                                         const char *source_name, TSNode site) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (c_use_c_output()) {
        c_emit_resolved_reference_at_c(ctx, callee_qn, source_name, site);
        return;
    }
#endif
    if (ts_node_is_null(site))
        return;
    const CLSPCallOutput output = c_call_output(ctx, site);
    cbm_rust_c_emit_output(&output, CBM_RESOLVED_CALL_REFERENCE, callee_qn, source_name, NULL, 0.0f);
}

#ifdef CBM_ENABLE_TEST_SEAMS
uint64_t cbm_c_lsp_test_dedup_hash(const char *caller, const char *type, const char *member) {
    return caller ? cbm_rust_c_field_ref_hash(caller, type, member)
                  : cbm_rust_c_neg_memo_hash(type, member);
}

static void *c_test_reject_set_allocation(size_t count, size_t size) {
    (void)count;
    (void)size;
    return NULL;
}

bool cbm_c_lsp_test_dedup_insert(CBMCLSPTestSet *set, uint64_t hash, bool reject_allocation) {
    CSetAllocate allocate = reject_allocation ? c_test_reject_set_allocation : calloc;
    return cbm_rust_c_u64_set_insert(&set->slots, &set->capacity, &set->count, hash, allocate);
}

bool cbm_c_lsp_test_dedup_contains(const CBMCLSPTestSet *set, uint64_t hash) {
    return cbm_rust_c_u64_set_contains(set->slots, set->capacity, hash);
}

void cbm_c_lsp_test_dedup_free(CBMCLSPTestSet *set) {
    cbm_rust_c_u64_set_free(&set->slots, &set->capacity, &set->count);
}
#endif

/* `a.b` / `a->b`: only the type of `a` says WHICH struct's `b` is meant. The
 * usage and read/write resolvers see the member name alone, and a bare-name
 * lookup of `b` returns whichever Field happens to be called `b`. Publish the
 * owner here so they bind the member through its object's type.
 *
 * One row per (enclosing function, object type, field): the pipeline edge is
 * function -> Field, so repeating the row for every occurrence would add a
 * record per member access in the corpus and no edge. An object whose type is
 * unknown, or whose type declares no such field, publishes nothing. */
static void c_publish_field_owner(CLSPContext *ctx, const char *type_qn, const char *field_name);

typedef struct {
    CLSPValueEvaluation ast;
    const CBMScope *scope;
    bool active;
    bool cpp;
    bool (*seen_field)(CLSPContext *, const char *, const char *);
    const CBMRegisteredType *(*field_owner)(CLSPContext *, const char *, const char *);
    const CBMRegisteredType *(*type_owner)(CLSPContext *, const char *);
    void (*emit_field)(CLSPContext *, const char *, const char *);
    const char *(*pointer_target)(CLSPContext *, const char *);
    const char *(*function_target)(CLSPContext *, const char *);
    void (*emit_reference)(CLSPContext *, const char *, const char *, const TSNode *);
} CLSPCallCarriers;

extern void cbm_rust_c_publish_field_owner(const CLSPCallCarriers *, const char *, const char *);
extern void cbm_rust_c_emit_field_reference(const CLSPCallCarriers *, TSNode);
extern void cbm_rust_c_resolve_callable_arguments(const CLSPCallCarriers *, TSNode);

static bool c_note_field_reference(CLSPContext *ctx, const char *type, const char *field) {
    return cbm_rust_c_u64_set_insert(
        &ctx->field_ref_seen, &ctx->field_ref_seen_cap, &ctx->field_ref_seen_count,
        cbm_rust_c_field_ref_hash(ctx->enclosing_func_qn, type, field), calloc);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static void c_emit_field_owner_row_c(CLSPContext *ctx, const char *owner, const char *field) {
    CBMResolvedCall resolved = {0};
    resolved.caller_qn = ctx->enclosing_func_qn;
    resolved.callee_qn = cbm_arena_sprintf(ctx->arena, "%s.%s", owner, field);
    resolved.strategy = "lsp_field_access";
    resolved.confidence = 0.95f;
    resolved.kind = CBM_RESOLVED_FIELD_REFERENCE;
    resolved.source_origin = ctx->source_origin;
    if (resolved.callee_qn)
        c_publish_resolved_call(ctx, resolved);
}
#endif

static void c_emit_field_owner_row(CLSPContext *ctx, const char *owner, const char *field) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (c_use_c_output()) {
        c_emit_field_owner_row_c(ctx, owner, field);
        return;
    }
#endif
    const CLSPCallOutput output = c_call_output(ctx, (TSNode){0});
    cbm_rust_c_emit_output(&output, CBM_RESOLVED_FIELD_REFERENCE, owner, field, NULL, 0.0f);
}

static void c_emit_resolved_reference_ref(CLSPContext *ctx, const char *target,
                                           const char *name, const TSNode *site) {
    c_emit_resolved_reference_at(ctx, target, name, *site);
}

static CLSPCallCarriers c_call_carriers_view(CLSPContext *ctx) {
    return (CLSPCallCarriers){
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .scope = ctx->current_scope,
        .active = ctx->resolved_calls && ctx->enclosing_func_qn,
        .cpp = ctx->cpp_mode,
        .seen_field = c_note_field_reference,
        .field_owner = c_lookup_field_owner,
        .type_owner = c_resolve_field_owner_type,
        .emit_field = c_emit_field_owner_row,
        .pointer_target = c_lookup_fp_target,
        .function_target = c_resolve_name_to_func_qn,
        .emit_reference = c_emit_resolved_reference_ref,
    };
}

static void c_publish_field_owner(CLSPContext *ctx, const char *type, const char *field) {
    const CLSPCallCarriers view = c_call_carriers_view(ctx);
    cbm_rust_c_publish_field_owner(&view, type, field);
}

static void c_emit_field_reference(CLSPContext *ctx, TSNode node) {
    const CLSPCallCarriers view = c_call_carriers_view(ctx);
    cbm_rust_c_emit_field_reference(&view, node);
}

/* ── Designated initializers ─────────────────────────────────────────
 * `.open = my_open` names a member with no object expression: the type being
 * initialized says whose member it is. That type is known where the list
 * starts (a declarator, a compound literal, an enclosing list) and is handed
 * down the walk; nothing here looks upward, so a table of ten thousand entries
 * costs ten thousand steps. */

typedef struct {
    CLSPValueEvaluation ast;
    const CBMType **init_type;
    const void **init_id;
    const CBMType *(*parse_decl)(CLSPContext *, const TSNode *);
    void (*publish)(CLSPContext *, const char *, const char *);
    const CBMType *(*field_type)(CLSPContext *, const char *, const char *);
    const CBMRegisteredType *(*record)(CLSPContext *, const char *);
    const CBMType *(*field_at)(const CBMRegisteredType *, int);
    void (*walk)(CLSPContext *, const TSNode *);
} CLSPInitializerWalk;

extern bool cbm_rust_c_walk_initializer(const CLSPInitializerWalk *, TSNode, const char *);

static const CBMType *c_parse_decl_ref(CLSPContext *ctx, const TSNode *node) {
    return c_parse_declaration_type(ctx, *node);
}

static void c_resolve_calls_in_node_ref(CLSPContext *ctx, const TSNode *node) {
    c_resolve_calls_in_node(ctx, *node);
}

/* Only a list takes over traversal. Declarators and literals record a hint. */
static bool c_walk_initializer(CLSPContext *ctx, TSNode node, const char *kind) {
    if (strcmp(kind, "initializer_list") != 0 && strcmp(kind, "init_declarator") != 0 &&
        strcmp(kind, "compound_literal_expression") != 0)
        return false;
    const CLSPInitializerWalk view = {
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .init_type = &ctx->init_list_type,
        .init_id = &ctx->init_list_id,
        .parse_decl = c_parse_decl_ref,
        .publish = c_publish_field_owner,
        .field_type = c_lookup_field_type,
        .record = c_resolve_field_owner_type,
        .field_at = c_struct_field_type_at,
        .walk = c_resolve_calls_in_node_ref,
    };
    return cbm_rust_c_walk_initializer(&view, node, kind);
}

/* A direct identifier argument denotes a precise callable value only when its
 * nearest lexical binding is a tracked function pointer target, or when no
 * lexical value shadows one exact registered function. Conditional/composite
 * expressions are intentionally not walked here and remain ordinary USAGE. */
static void c_resolve_callable_argument_references(CLSPContext *ctx, TSNode call) {
    const CLSPCallCarriers view = c_call_carriers_view(ctx);
    cbm_rust_c_resolve_callable_arguments(&view, call);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static void c_emit_unresolved_call_c(CLSPContext *ctx, const char *expr_text, const char *reason) {
    if (!ctx->resolved_calls || !ctx->enclosing_func_qn)
        return;
    CBMResolvedCall rc = {0};
    rc.caller_qn = ctx->enclosing_func_qn;
    rc.callee_qn = expr_text ? expr_text : "?";
    rc.strategy = "lsp_unresolved";
    rc.confidence = 0.0f;
    rc.reason = reason;
    rc.source_origin = ctx->source_origin;
    c_publish_resolved_call(ctx, rc);
}
#endif

static void c_emit_unresolved_call(CLSPContext *ctx, const char *expr_text, const char *reason) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (c_use_c_output()) {
        c_emit_unresolved_call_c(ctx, expr_text, reason);
        return;
    }
#endif
    const CLSPCallOutput output = c_call_output(ctx, (TSNode){0});
    cbm_rust_c_emit_output(&output, C_OUTPUT_UNRESOLVED, expr_text, reason, NULL, 0.0f);
}

#ifdef CBM_ENABLE_TEST_SEAMS
// Exercise the emitters independently of target selection and AST traversal.
void cbm_c_lsp_test_emit_output_rows(CLSPContext *ctx, TSNode site, const char *target,
                                    const char *strategy, const char *reason,
                                    const char *leaf, const char *alias);
void cbm_c_lsp_test_emit_output_rows(CLSPContext *ctx, TSNode site, const char *target,
                                    const char *strategy, const char *reason,
                                    const char *leaf, const char *alias) {
    c_emit_resolved_call_orig_at(ctx, target, alias, strategy, 0.75f, site);
    c_emit_resolved_call(ctx, target, strategy, 0.5f);
    c_emit_unresolved_call(ctx, target, reason);
    c_emit_unresolved_call(ctx, NULL, reason);
    c_emit_resolved_reference_at(ctx, target, leaf, site);
    c_emit_resolved_reference_at(ctx, target, alias, site);
    c_emit_field_owner_row(ctx, "mod.Box", "slot");
}
#endif

// ============================================================================
// resolve_calls_in_node: walk AST and resolve calls
// ============================================================================

typedef struct {
    CLSPValueEvaluation ast;
    const CBMScope *scope;
    const char *class_qn;
    const char *function;
    bool in_template;
    const int *pending_count;
    const char *(*build_qn)(CLSPContext *, const char *);
    const char *(*resolve_name)(CLSPContext *, const char *);
    const CBMType *(*resolve_type)(CLSPContext *, const char *);
    bool (*concrete_type)(CLSPContext *, const char *);
    const char *(*pointer_target)(CLSPContext *, const char *);
    const char *(*scope_class)(CLSPContext *, const char *);
    const CBMRegisteredFunc *(*scope_method)(CLSPContext *, const char *, const char *);
    bool (*base_declares)(CLSPContext *, const char *, const char *);
    const CBMRegisteredFunc *(*method_by_types)(CLSPContext *, const char *, const char *,
                                                const CBMType **, int);
    const CBMType **(*arguments)(CLSPContext *, const TSNode *, int *);
    void (*add_pending)(CLSPContext *, const char *, const char *, const char *, int);
    void (*replay_pending)(CLSPContext *, const CBMRegisteredFunc *, const CBMType **, int);
    const char *(*adl)(CLSPContext *, const char *, const TSNode *);
    void (*emit)(CLSPContext *, const char *, const char *, const char *, float, const TSNode *);
    void (*unresolved)(CLSPContext *, const char *, const char *);
    void (*debug_lookup)(const char *, const char *, int);
    void (*debug_result)(const CBMRegisteredFunc *);
} CLSPCallTargets;

extern void cbm_rust_c_resolve_call_target(const CLSPCallTargets *, TSNode);

static bool c_is_concrete_type(CLSPContext *ctx, const char *qn) {
    const CBMRegisteredType *type = cbm_registry_lookup_type(ctx->registry, qn);
    return type && !type->is_interface;
}

static const CBMRegisteredFunc *c_method_by_types(CLSPContext *ctx, const char *receiver,
                                                   const char *name, const CBMType **args,
                                                   int count) {
    return cbm_registry_lookup_method_by_types(ctx->registry, receiver, name, args, count);
}

static const CBMType **c_call_arguments_ref(CLSPContext *ctx, const TSNode *node, int *count) {
    return c_extract_call_arg_types(ctx, *node, count);
}

static const char *c_adl_resolve_ref(CLSPContext *ctx, const char *name, const TSNode *node) {
    return c_adl_resolve(ctx, name, *node);
}

static void c_emit_call_ref(CLSPContext *ctx, const char *target, const char *source,
                             const char *strategy, float confidence, const TSNode *site) {
    c_emit_resolved_call_orig_at(ctx, target, source, strategy, confidence, *site);
}

static void c_debug_member_lookup(const char *receiver, const char *field, int count) {
    fprintf(stderr, "  [clsp] member call: type_qn=%s field=%s args=%d\n", receiver, field,
            count);
}

static void c_debug_member_result(const CBMRegisteredFunc *method) {
    fprintf(stderr, "  [clsp] member call result: %s\n", method ? method->qualified_name : "NULL");
}

static void c_resolve_call_target(CLSPContext *ctx, TSNode node) {
    const CLSPCallTargets view = {
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .scope = ctx->current_scope,
        .class_qn = ctx->enclosing_class_qn,
        .function = ctx->enclosing_func_qn,
        .in_template = ctx->in_template,
        .pending_count = &ctx->pending_tc_count,
        .build_qn = c_build_qn,
        .resolve_name = c_resolve_name,
        .resolve_type = c_resolve_name_to_type,
        .concrete_type = c_is_concrete_type,
        .pointer_target = c_lookup_fp_target,
        .scope_class = c_resolve_scope_class_qn,
        .scope_method = c_lookup_scope_member,
        .base_declares = c_base_declares_member,
        .method_by_types = c_method_by_types,
        .arguments = c_call_arguments_ref,
        .add_pending = c_add_pending_template_call,
        .replay_pending = c_resolve_pending_template_calls,
        .adl = c_adl_resolve_ref,
        .emit = c_emit_call_ref,
        .unresolved = c_emit_unresolved_call,
        .debug_lookup = ctx->debug ? c_debug_member_lookup : NULL,
        .debug_result = ctx->debug ? c_debug_member_result : NULL,
    };
    cbm_rust_c_resolve_call_target(&view, node);
}

typedef struct {
    CLSPValueEvaluation ast;
    bool cpp;
    CBMScope **scope;
    int *fp_count;
    int *control_depth;
    const CBMType *(*parse_decl)(CLSPContext *, const TSNode *);
    const CBMRegisteredFunc *(*member_arity)(CLSPContext *, const char *, const char *, int);
    const CBMRegisteredFunc *(*binary)(CLSPContext *, const char *, const CBMType *,
                                        const CBMType *);
    const CBMRegisteredFunc *(*unary)(CLSPContext *, const char *, const CBMType *);
    void (*emit)(CLSPContext *, const char *, const char *, const char *, float, const TSNode *);
    CBMScope *(*push_scope)(CBMArena *, CBMScope *);
    CBMScope *(*pop_scope)(CBMScope *);
    void (*bind)(CBMScope *, const char *, const CBMType *);
    void (*statement)(CLSPContext *, const TSNode *);
    void (*walk)(CLSPContext *, const TSNode *);
} CLSPSyntheticCalls;

static CLSPSyntheticCalls c_synthetic_calls_view(CLSPContext *ctx) {
    return (CLSPSyntheticCalls){
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .cpp = ctx->cpp_mode,
        .scope = &ctx->current_scope,
        .fp_count = &ctx->fp_bindings.count,
        .control_depth = &ctx->control_flow_depth,
        .parse_decl = c_parse_decl_ref,
        .member_arity = c_lookup_member_operator_by_arity,
        .binary = c_lookup_free_operator,
        .unary = c_lookup_free_unary_operator,
        .emit = c_emit_call_ref,
        .push_scope = cbm_scope_push,
        .pop_scope = cbm_scope_pop,
        .bind = cbm_scope_bind,
        .statement = c_process_statement_ref,
        .walk = c_resolve_calls_in_node_ref,
    };
}

typedef struct {
    CLSPContext *native;
    bool (*configured_owner)(CLSPContext *, TSNode);
    void (*function)(CLSPContext *, TSNode);
    void (*statement)(CLSPContext *, TSNode);
    bool (*initializer)(CLSPContext *, TSNode, const char *);
    void (*field_reference)(CLSPContext *, TSNode);
    void (*callable_arguments)(CLSPContext *, TSNode);
    void (*call_target)(CLSPContext *, TSNode);
    CLSPSyntheticCalls (*synthetic_view)(CLSPContext *);
} CLSPCallDispatch;

extern void cbm_rust_c_dispatch_call_node(const CLSPCallDispatch *, TSNode);

#define C_LSP_MAX_WALK_DEPTH 512

/* Depth-guarded entry: the AST walk recurses per nesting level and crashed
 * with a stack overflow on deeply nested real-world C++ (bitcoin, SIGSEGV in
 * cbm_type_substitute under hundreds of recursive c_resolve_calls_in_node
 * frames via c_adl_resolve). Past the cap the subtree is skipped — its calls
 * stay unresolved, which is graceful degradation, not a crash. */
static void c_resolve_calls_in_node(CLSPContext *ctx, TSNode node) {
    if (ctx->eval_failure)
        return;
    if (ctx->walk_depth >= C_LSP_MAX_WALK_DEPTH)
        return;
    ctx->walk_depth++;
    bool configured_owners =
        ctx->test_definition_owners && ctx->test_definition_owners->has_test_definition_owners &&
        ctx->test_definition_owners->test_owner_language == CBM_LANG_C;
    const CLSPCallDispatch dispatch = {
        .native = ctx,
        .configured_owner = configured_owners ? c_process_configured_test_body : NULL,
        .function = c_process_function,
        .statement = c_process_statement,
        .initializer = c_walk_initializer,
        .field_reference = c_emit_field_reference,
        .callable_arguments = c_resolve_callable_argument_references,
        .call_target = c_resolve_call_target,
        .synthetic_view = c_synthetic_calls_view,
    };
    cbm_rust_c_dispatch_call_node(&dispatch, node);
    ctx->walk_depth--;
}

// ============================================================================
// Process function: set enclosing QN, bind params, walk body
// ============================================================================

/* The source digest and RAW origin have already been checked by the entry
 * point, which reparses the source. The shared candidate then proves exact
 * name/body spans against an owner row in that fresh tree. Macro arguments are
 * not native function parameters: enter the proved body directly. */
typedef struct {
    CLSPContext *native;
    CBMArena *arena;
    const CBMFileResult *owners;
    bool own_names;
    int *seen;
    bool *error;
    const char **function;
    CBMScope **scope;
    int *fp_count;
    const char *(*owner)(const CBMFileResult *, const TSNode *);
    bool (*body)(const CBMFileResult *, const TSNode *, TSNode *);
    CBMScope *(*push_scope)(CBMArena *, CBMScope *);
    void (*walk)(CLSPContext *, const TSNode *);
} CLSPConfiguredOwner;

extern bool cbm_rust_c_walk_configured_owner(const CLSPConfiguredOwner *, TSNode);

static const char *c_configured_owner(const CBMFileResult *owners, const TSNode *node) {
    return cbm_test_definition_owner_qn(owners, *node);
}

static bool c_configured_body(const CBMFileResult *owners, const TSNode *node, TSNode *body) {
    TSNode name;
    return cbm_test_definition_candidate(*node, owners->test_owner_language, &name, body);
}

static bool c_process_configured_test_body(CLSPContext *ctx, TSNode scope) {
    if (!ctx->test_definition_owners ||
        ctx->test_definition_owners->test_owner_language != CBM_LANG_C)
        return false;
    const CLSPConfiguredOwner view = {
        .native = ctx,
        .arena = ctx->arena,
        .owners = ctx->test_definition_owners,
        .own_names = ctx->arena != &ctx->test_definition_owners->arena,
        .seen = &ctx->test_owner_seen_count,
        .error = &ctx->test_owner_error,
        .function = &ctx->enclosing_func_qn,
        .scope = &ctx->current_scope,
        .fp_count = &ctx->fp_bindings.count,
        .owner = c_configured_owner,
        .body = c_configured_body,
        .push_scope = cbm_scope_push,
        .walk = c_resolve_calls_in_node_ref,
    };
    return cbm_rust_c_walk_configured_owner(&view, scope);
}

// #946: a macro-wrapped definition (`Cls::__API_HOOK(Spawn)`, `FNAME(first)`) is
// named by the macro's argument, keeping any class qualifier: replace the last
// `::` segment of the walked name (or the whole unqualified name) with it, the
// same name cbm_resolve_c_declarator_name_node gives the def.
// ============================================================================
// Process namespace
// ============================================================================

typedef struct {
    CLSPValueEvaluation ast;
    const char **namespace_qn;
    bool *in_template;
    const char ***type_params;
    const CBMType ***defaults;
    int *param_count;
    bool shared_registry;
    bool (*failed)(const CLSPContext *);
    bool (*configured)(CLSPContext *, const TSNode *);
    void (*function)(CLSPContext *, const TSNode *);
    void (*class_body)(CLSPContext *, const TSNode *);
    void (*bind)(CLSPContext *, const TSNode *);
    void (*call)(CLSPContext *, const TSNode *);
    void (*parse_template)(CLSPContext *, const TSNode *);
    const char *(*build_qn)(CLSPContext *, const char *);
    void (*register_func)(CLSPContext *, const char *, const char *, const CBMType *);
} CLSPFileBodies;

extern void cbm_rust_c_process_body_child(const CLSPFileBodies *, TSNode);
extern void cbm_rust_c_process_file_bodies(const CLSPFileBodies *, const TSNode *, uint32_t);

static bool c_file_body_failed(const CLSPContext *ctx) {
    return ctx->eval_failure != CBM_LSP_COMPLETE;
}

static bool c_configured_test_body_ref(CLSPContext *ctx, const TSNode *node) {
    return c_process_configured_test_body(ctx, *node);
}

static void c_process_function_ref(CLSPContext *ctx, const TSNode *node) {
    c_process_function(ctx, *node);
}

static void c_process_class_ref(CLSPContext *ctx, const TSNode *node) {
    c_process_class(ctx, *node);
}

static void c_process_statement_ref(CLSPContext *ctx, const TSNode *node) {
    c_process_statement(ctx, *node);
}

static void c_parse_template_params_ref(CLSPContext *ctx, const TSNode *node) {
    c_parse_template_params(ctx, *node);
}

static void c_register_body_function(CLSPContext *ctx, const char *qualified, const char *name,
                                      const CBMType *type) {
    const CBMType **returns = cbm_arena_alloc(ctx->arena, 2 * sizeof(*returns));
    if (!returns)
        return;
    returns[0] = type;
    returns[1] = NULL;
    CBMRegisteredFunc function = {
        .qualified_name = qualified,
        .short_name = name,
        .signature = cbm_type_func(ctx->arena, NULL, NULL, returns),
    };
    if (ctx->in_template && ctx->template_param_count > 0) {
        int count = ctx->template_param_count;
        const char **params = cbm_arena_alloc(ctx->arena, (size_t)(count + 1) * sizeof(*params));
        if (!params)
            return;
        memcpy(params, ctx->template_param_names, (size_t)count * sizeof(*params));
        params[count] = NULL;
        function.type_param_names = params;
    }
    cbm_registry_add_func(ctx->registry_head, function);
}

static CLSPFileBodies c_file_bodies_view(CLSPContext *ctx) {
    return (CLSPFileBodies){
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .namespace_qn = &ctx->current_namespace,
        .in_template = &ctx->in_template,
        .type_params = &ctx->template_param_names,
        .defaults = &ctx->template_param_defaults,
        .param_count = &ctx->template_param_count,
        .shared_registry = ctx->registry_shared,
        .failed = c_file_body_failed,
        .configured = c_configured_test_body_ref,
        .function = c_process_function_ref,
        .class_body = c_process_class_ref,
        .bind = c_process_statement_ref,
        .call = c_resolve_calls_in_node_ref,
        .parse_template = c_parse_template_params_ref,
        .build_qn = c_build_qn,
        .register_func = c_register_body_function,
    };
}

static void c_process_body_child(CLSPContext *ctx, TSNode child) {
    const CLSPFileBodies view = c_file_bodies_view(ctx);
    cbm_rust_c_process_body_child(&view, child);
}

// ============================================================================
// Process class/struct: process method bodies
// ============================================================================

typedef struct {
    CLSPValueEvaluation ast;
    const char **class_qn;
    const char **function;
    const char *namespace_qn;
    CBMScope **scope;
    bool in_template;
    bool shared;
    const char ***template_names;
    const CBMType ***template_defaults;
    int *num_params;
    bool copy_owner;
    int *owner_seen;
    bool *owner_failed;
    const char *(*owner)(CLSPContext *, const TSNode *);
    bool (*reserved)(const char *);
    TSNode (*recover_name)(const TSNode *);
    TSNode (*recover_macro)(const TSNode *);
    bool (*recovered_scope)(const TSNode *);
    const char *(*build_qn)(CLSPContext *, const char *);
    CBMScope *(*push_scope)(CBMArena *, CBMScope *);
    void (*bind)(CBMScope *, const char *, const CBMType *);
    void (*bind_parameter)(CLSPContext *, const TSNode *);
    void (*walk)(CLSPContext *, const TSNode *);
    void (*body_child)(CLSPContext *, const TSNode *);
    const CBMType *(*parse_decl)(CLSPContext *, const TSNode *);
    const TSNode *(*children)(CBMArena *, const TSNode *, uint32_t *);
    void (*store_template_params)(CLSPContext *, const char *, bool);
    void (*store_min_params)(CLSPContext *, const char *, int);
    void (*refine_return)(CLSPContext *, const CBMRegisteredFunc *, const CBMType *);
    void (*register_method)(CLSPContext *, const char *, const char *, const char *,
                            const CBMType *);
} CLSPClassFunctions;

extern void cbm_rust_c_process_class_or_function(const CLSPClassFunctions *, TSNode, bool);

static const char *c_function_owner_ref(CLSPContext *ctx, const TSNode *node) {
    return cbm_test_definition_owner_qn(ctx->test_definition_owners, *node);
}

static TSNode c_recovered_function_name_ref(const TSNode *node) {
    return cbm_c_recovered_func_name(*node);
}

static TSNode c_macro_wrapped_function_name_ref(const TSNode *node) {
    return cbm_c_macro_wrapped_name_node(*node);
}

static bool c_qualifier_is_recovered_ref(const TSNode *node) {
    return cbm_c_qualifier_is_recovered(*node);
}

static void c_process_body_child_ref(CLSPContext *ctx, const TSNode *node) {
    c_process_body_child(ctx, *node);
}

static const TSNode *c_body_children_ref(CBMArena *arena, const TSNode *node, uint32_t *count) {
    return cbm_lsp_collect_children(arena, *node, count);
}

static void c_store_template_param_names(CLSPContext *ctx, const char *name, bool type) {
    const char ***slot = NULL;
    if (type) {
        CBMRegisteredType *row = cbm_registry_type_for_update(ctx->registry_head, name);
        if (row)
            slot = &row->type_param_names;
    } else {
        CBMRegisteredFunc *row = cbm_registry_func_for_update(ctx->registry_head, name);
        if (row)
            slot = &row->type_param_names;
    }
    if (!slot || *slot)
        return;
    int count = ctx->template_param_count;
    const char **names = cbm_arena_alloc(ctx->arena, (size_t)(count + 1) * sizeof(*names));
    if (!names)
        return;
    memcpy(names, ctx->template_param_names, (size_t)count * sizeof(*names));
    names[count] = NULL;
    *slot = names;
}

static void c_store_min_params(CLSPContext *ctx, const char *name, int min_params) {
    CBMRegisteredFunc *row = cbm_registry_func_for_update(ctx->registry_head, name);
    if (row && row->min_params < 0)
        row->min_params = min_params;
}

extern void cbm_rust_c_refine_method_return(CBMArena *arena, const CBMType **signature,
                                          const CBMType *ret);

#ifdef CBM_ENABLE_TEST_SEAMS
static void c_refine_method_return_c(CLSPContext *ctx, const CBMRegisteredFunc *existing,
                                    const CBMType *ret) {
    CBMRegisteredFunc *row = cbm_registry_func_for_update(ctx->registry_head,
                                                          existing->qualified_name);
    if (!row)
        return;
    const CBMType **returns = cbm_arena_alloc(ctx->arena, 2 * sizeof(*returns));
    if (!returns)
        return;
    returns[0] = ret;
    returns[1] = NULL;
    row->signature = cbm_type_func_replace_returns(ctx->arena, row->signature, returns);
}
#endif

static void c_refine_method_return(CLSPContext *ctx, const CBMRegisteredFunc *existing,
                                   const CBMType *ret) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (c_use_c_output()) {
        c_refine_method_return_c(ctx, existing, ret);
        return;
    }
#endif
    CBMRegisteredFunc *row = cbm_registry_func_for_update(ctx->registry_head,
                                                          existing->qualified_name);
    if (row)
        cbm_rust_c_refine_method_return(ctx->arena, &row->signature, ret);
}

static void c_register_class_method(CLSPContext *ctx, const char *qualified, const char *receiver,
                                     const char *name, const CBMType *ret) {
    const CBMType **returns = cbm_arena_alloc(ctx->arena, 2 * sizeof(*returns));
    if (!returns)
        return;
    returns[0] = ret;
    returns[1] = NULL;
    CBMRegisteredFunc row = {.qualified_name = qualified, .receiver_type = receiver,
                             .short_name = name, .min_params = -1,
                             .signature = cbm_type_func(ctx->arena, NULL, NULL, returns)};
    cbm_registry_add_func(ctx->registry_head, row);
}

static CLSPClassFunctions c_class_functions_view(CLSPContext *ctx) {
    return (CLSPClassFunctions){
        .ast = {ctx, ctx->arena, ctx->registry, ctx->module_qn, c_eval_type_expression,
                c_parse_type_child, c_node_text_ref},
        .class_qn = &ctx->enclosing_class_qn,
        .function = &ctx->enclosing_func_qn,
        .namespace_qn = ctx->current_namespace,
        .scope = &ctx->current_scope,
        .in_template = ctx->in_template,
        .shared = ctx->registry_shared,
        .template_names = &ctx->template_param_names,
        .template_defaults = &ctx->template_param_defaults,
        .num_params = &ctx->template_param_count,
        .copy_owner = ctx->test_definition_owners && ctx->arena != &ctx->test_definition_owners->arena,
        .owner_seen = &ctx->test_owner_seen_count,
        .owner_failed = &ctx->test_owner_error,
        .owner = c_function_owner_ref,
        .reserved = cbm_c_reserved_func_name,
        .recover_name = c_recovered_function_name_ref,
        .recover_macro = c_macro_wrapped_function_name_ref,
        .recovered_scope = c_qualifier_is_recovered_ref,
        .build_qn = c_build_qn,
        .push_scope = cbm_scope_push,
        .bind = cbm_scope_bind,
        .bind_parameter = c_process_statement_ref,
        .walk = c_resolve_calls_in_node_ref,
        .body_child = c_process_body_child_ref,
        .parse_decl = c_parse_decl_ref,
        .children = c_body_children_ref,
        .store_template_params = c_store_template_param_names,
        .store_min_params = c_store_min_params,
        .refine_return = c_refine_method_return,
        .register_method = c_register_class_method,
    };
}

static void c_process_function(CLSPContext *ctx, TSNode node) {
    if (ctx->eval_failure || c_process_configured_test_body(ctx, node))
        return;
    const CLSPClassFunctions view = c_class_functions_view(ctx);
    cbm_rust_c_process_class_or_function(&view, node, false);
}

static void c_process_class(CLSPContext *ctx, TSNode node) {
    const CLSPClassFunctions view = c_class_functions_view(ctx);
    cbm_rust_c_process_class_or_function(&view, node, true);
}

// Need forward declaration since c_process_namespace and c_process_class reference each other
// Already defined above via forward declaration pattern — both reference c_resolve_calls_in_node

// ============================================================================
// Process file: top-level walk
// ============================================================================

/* Pass 1 for one file-scope item: bind using declarations, typedefs and global
 * variables before any function body is walked. Preprocessor branches and
 * `extern "C"` blocks are descended: everything in a header sits inside its
 * include guard, and a global behind an `#ifdef` is a global. */
static void c_walk_file_bodies(CLSPContext *ctx, const TSNode *root) {
    // Collect top-level children once (O(n)); both passes reuse the array.
    // Indexing ts_node_child(root,i) per iteration is O(i) → O(n²) on a wide root.
    uint32_t kn = 0;
    TSNode *kids = cbm_lsp_collect_children(ctx->arena, *root, &kn);
    const CLSPFileBodies view = c_file_bodies_view(ctx);
    cbm_rust_c_process_file_bodies(&view, kids, kn);
}

typedef struct {
    CLSPContext *native;
    int *resolved_count;
    bool (*failed)(const CLSPContext *);
    void (*walk)(CLSPContext *, const TSNode *);
    void (*release)(CLSPContext *);
} CLSPFileWalk;

extern void cbm_rust_c_process_file(const CLSPFileWalk *, TSNode);

void c_lsp_process_file(CLSPContext *ctx, TSNode root) {
    const CLSPFileWalk view = {
        ctx, ctx->resolved_calls ? &ctx->resolved_calls->count : NULL,
        c_file_body_failed, c_walk_file_bodies, c_neg_memo_free,
    };
    cbm_rust_c_process_file(&view, root);
}

// ============================================================================
// Parse C/C++ return type text into CBMType (for cross-file defs)
// ============================================================================

extern const CBMType *cbm_rust_c_parse_return_type_text(CBMArena *, const char *, const char *);

#ifdef CBM_ENABLE_TEST_SEAMS
const CBMType *cbm_c_lsp_test_parse_return_type_text(CBMArena *arena, const char *text,
                                                    const char *module_qn) {
    return cbm_rust_c_parse_return_type_text(arena, text, module_qn);
}
#endif

// ============================================================================
// Entry point: single-file LSP
// ============================================================================

typedef struct {
    const char *name;
    const char *caller;
    uint32_t start;
    uint32_t end;
    CBMSourceOrigin origin;
} CLSPDestructorCarrier;

extern const char *cbm_rust_c_destructor_leaf(const CLSPDestructorCarrier *,
                                               const CBMResolvedCallArray *);

static void c_rewrite_proved_destructor_candidates(CBMFileResult *result) {
    if (!result)
        return;
    for (int i = 0; i < result->calls.count; i++) {
        CBMCall *call = &result->calls.items[i];
        if (!call->requires_lsp_resolution)
            continue;
        const CLSPDestructorCarrier view = {
            call->callee_name, call->enclosing_func_qn, call->site_start_byte,
            call->site_end_byte, call->source_origin,
        };
        const char *leaf = cbm_rust_c_destructor_leaf(&view, &result->resolved_calls);
        if (leaf)
            call->callee_name = leaf;
    }
}

/* Every configured owner must have been visited in this exact raw tree.
 * A stale/mismatched cached tree cannot quietly fall back to bare macro QNs. */
static bool c_definition_has_test_role(const CBMFileResult *owners, int index) {
    return owners->defs.items[index].test_role != CBM_TEST_ROLE_NONE;
}

extern bool cbm_rust_c_test_owners_complete(bool owner_error, int seen,
                                            const CBMFileResult *owners, int count,
                                            bool (*has_role)(const CBMFileResult *, int));

static bool c_test_owners_complete(const CLSPContext *ctx) {
    const CBMFileResult *owners = ctx->test_definition_owners;
    bool configured = !ctx->test_owner_error && owners && owners->has_test_definition_owners;
    return cbm_rust_c_test_owners_complete(
        ctx->test_owner_error, ctx->test_owner_seen_count, configured ? owners : NULL,
        configured ? owners->defs.count : 0, c_definition_has_test_role);
}

extern bool cbm_rust_c_type_first_alloc(CTypeFirstIndex *, CBMArena *, int);
extern void cbm_rust_c_type_first_note(CTypeFirstIndex *, CBMArena *, const char *, int,
                                        uint64_t *);
extern int cbm_rust_c_type_first_find(const CTypeFirstIndex *, const char *, uint64_t *);

#ifdef CBM_ENABLE_TEST_SEAMS
#define C_TYPE_FIRST_WORK (&cbm_lsp_work_steps)
#else
#define C_TYPE_FIRST_WORK NULL
#endif

static void c_type_first_note(CTypeFirstIndex *ix, CBMArena *arena, const CBMTypeRegistry *reg,
                              int idx) {
    cbm_rust_c_type_first_note(ix, arena, reg->types[idx].qualified_name, idx, C_TYPE_FIRST_WORK);
}

static int c_type_first_find(const CTypeFirstIndex *ix, const CBMTypeRegistry *reg,
                             const char *qn) {
    if (ix->cap > 0) {
        return cbm_rust_c_type_first_find(ix, qn, C_TYPE_FIRST_WORK);
    }
    // Scan registry rows in order when the scratch index is unavailable.
    for (int ri = 0; ri < reg->type_count; ri++) {
        CBM_LSP_WORK(1);
        if (strcmp(reg->types[ri].qualified_name, qn) == 0) {
            return ri;
        }
    }
    return -1;
}

#undef C_TYPE_FIRST_WORK

#ifdef CBM_ENABLE_TEST_SEAMS
bool cbm_c_lsp_test_type_first_alloc(CTypeFirstIndex *ix, CBMArena *arena, int cap) {
    return cbm_rust_c_type_first_alloc(ix, arena, cap);
}

void cbm_c_lsp_test_type_first_note(CTypeFirstIndex *ix, CBMArena *arena,
                                    const CBMTypeRegistry *reg, int index) {
    c_type_first_note(ix, arena, reg, index);
}

int cbm_c_lsp_test_type_first_find(const CTypeFirstIndex *ix, const CBMTypeRegistry *reg,
                                   const char *qn) {
    return c_type_first_find(ix, reg, qn);
}
#endif

/* cbm_registry_add_type plus the first-index bookkeeping. */
static void c_add_type_indexed(CBMTypeRegistry *reg, CTypeFirstIndex *ix, CBMArena *arena,
                               CBMRegisteredType rt) {
    int before = reg->type_count;
    cbm_registry_add_type(reg, rt);
    if (reg->type_count > before) {
        c_type_first_note(ix, arena, reg, before);
    }
}

typedef struct {
    CBMTypeRegistry *registry;
    CTypeFirstIndex *index;
    CBMArena *index_arena;
} CLSPLocalRegistry;

typedef struct {
    CBMRegisteredType *row;
    const char **names;
    const CBMType **types;
} CLSPLocalFields;

typedef struct {
    const char *name;
    const char *short_name;
    const char *label;
    const char *parent;
    const char **bases;
    const char *raw_return;
    const char **returns;
    const char **params;
    int param_count;
} CLSPLocalDefinition;

typedef struct {
    CLSPLocalRegistry *native;
    CBMArena *arena;
    const char *module;
    void (*add_type)(CLSPLocalRegistry *, const char *, const char *, const char **);
    CLSPLocalFields (*find_fields)(CLSPLocalRegistry *, const char *);
    void (*set_fields)(CBMRegisteredType *, const char **, const CBMType **);
    void (*add_function)(CLSPLocalRegistry *, const char *, const char *, const char *,
                         const CBMType *);
} CLSPLocalDefinitions;

extern void cbm_rust_c_register_local_definition(const CLSPLocalDefinitions *,
                                                  const CLSPLocalDefinition *);

static void c_add_local_type(CLSPLocalRegistry *registry, const char *name, const char *short_name,
                              const char **bases) {
    const CBMRegisteredType row = {
        .qualified_name = name, .short_name = short_name, .embedded_types = bases,
    };
    c_add_type_indexed(registry->registry, registry->index, registry->index_arena, row);
}

static CLSPLocalFields c_find_local_fields(CLSPLocalRegistry *registry, const char *name) {
    int i = c_type_first_find(registry->index, registry->registry, name);
    if (i < 0)
        return (CLSPLocalFields){0};
    CBMRegisteredType *row = &registry->registry->types[i];
    return (CLSPLocalFields){row, row->field_names, row->field_types};
}

static void c_set_local_fields(CBMRegisteredType *row, const char **names,
                                const CBMType **types) {
    row->field_names = names;
    row->field_types = types;
}

static void c_add_local_function(CLSPLocalRegistry *registry, const char *name,
                                  const char *short_name, const char *receiver,
                                  const CBMType *sig) {
    cbm_registry_add_func(registry->registry, (CBMRegisteredFunc){
        .qualified_name = name, .short_name = short_name, .receiver_type = receiver,
        .signature = sig, .min_params = -1,
    });
}

static void c_register_local_definitions(CBMArena *arena, CBMTypeRegistry *registry,
                                           CTypeFirstIndex *index, CBMArena *index_arena,
                                           const CBMFileResult *result) {
    CLSPLocalRegistry native = {registry, index, index_arena};
    const CLSPLocalDefinitions view = {&native, arena, result->module_qn, c_add_local_type,
                                         c_find_local_fields, c_set_local_fields,
                                         c_add_local_function};
    for (int i = 0; i < result->defs.count; i++) {
        const CBMDefinition *def = &result->defs.items[i];
        const CLSPLocalDefinition row = {
            .name = def->qualified_name, .short_name = def->name, .label = def->label,
            .parent = def->parent_class, .bases = def->base_classes,
            .raw_return = def->return_type, .returns = def->return_types,
            .params = def->signature_param_types, .param_count = def->signature_param_count,
        };
        cbm_rust_c_register_local_definition(&view, &row);
    }
}

void cbm_run_c_lsp(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                   TSNode root, bool cpp_mode, CBMSourceOrigin source_origin) {
    (void)cbm_run_c_lsp_with_test_owners(arena, result, source, source_len, root,
                                       cpp_mode, source_origin, NULL);
}

typedef struct {
    CBMArena *arena;
    CBMFileResult *result;
    const char *source;
    int source_len;
    TSNode root;
    bool cpp_mode;
    CBMSourceOrigin source_origin;
    const CBMFileResult *owners;
    CBMTypeRegistry *registry;
    CBMArena *index_arena;
    CLSPContext *context;
} CLSPLocalRun;

typedef struct {
    void *native;
    bool has_owners;
    bool raw_source;
    bool skipped;
    bool (*owners_match)(const void *);
    TSTree *(*parse)(const void *);
    bool (*walk)(void *, const TSTree *);
    bool (*record_failure)(void *);
    bool (*complete)(void *);
    void (*release)(void *);
} CLSPLocalDriver;

extern bool cbm_rust_c_run_local_driver(const CLSPLocalDriver *);

static bool c_local_owners_match(const void *native) {
    const CLSPLocalRun *run = native;
    return cbm_test_definition_owners_match(run->owners, run->source, run->source_len,
                                            run->cpp_mode, run->result->module_qn);
}

static TSTree *c_local_parse(const void *native) {
    const CLSPLocalRun *run = native;
    TSParser *parser = ts_parser_new();
    if (!parser)
        return NULL;
    const TSLanguage *language = run->cpp_mode ? tree_sitter_cpp() : tree_sitter_c();
    TSTree *tree = ts_parser_set_language(parser, language)
                      ? ts_parser_parse_string(parser, NULL, run->source, (uint32_t)run->source_len)
                      : NULL;
    ts_parser_delete(parser);
    return tree;
}

static bool c_local_walk(void *native, const TSTree *tree) {
    CLSPLocalRun *run = native;
    CBMArena *arena = run->arena;
    CBMFileResult *result = run->result;
    const char *source = run->source;
    int source_len = run->source_len;
    bool cpp_mode = run->cpp_mode;
    CBMSourceOrigin source_origin = run->source_origin;
    const CBMFileResult *test_owners = run->owners;
    CBMTypeRegistry *reg = run->registry;
    cbm_registry_init(reg, arena);

    // Register stdlib
    cbm_c_stdlib_register(reg, arena);
    if (cpp_mode)
        cbm_cpp_stdlib_register(reg, arena);

    const char *module_qn = result->module_qn;

    /* Scratch for the registration index and the registry's hash index; both
     * die with this call (quadratic-pattern #6: never per-file index memory in
     * a longer-lived arena). */
    CBMArena *idx_arena = run->index_arena;
    cbm_arena_init(idx_arena);
    CTypeFirstIndex first_ix = {0};
    if (cbm_rust_c_type_first_alloc(&first_ix, idx_arena, 256)) {
        for (int ti = 0; ti < reg->type_count; ti++) {
            c_type_first_note(&first_ix, idx_arena, reg, ti);
        }
    }

    c_register_local_definitions(arena, reg, &first_ix, idx_arena, result);

    /* Hash-index the registry before the walk (#1527): unindexed, every
     * resolver lookup scanned the stdlib plus all of this file's definitions,
     * O(calls x defs) per file. First-registered chains keep each duplicated
     * name resolving to the entry the scan returned; resolver additions after
     * this point stay visible through the registry's tail scan. */
    reg->index_first_registered = true;
    cbm_registry_finalize_into(reg, idx_arena);

    // Initialize context and run
    CLSPContext *ctx = run->context;
    c_lsp_init(ctx, arena, source, source_len, reg, module_qn, cpp_mode, &result->resolved_calls);
    ctx->source_origin = source_origin;
    ctx->test_definition_owners = test_owners;
    c_memo_test_stage(ctx,
                      source_origin == CBM_SOURCE_ORIGIN_PREPROCESSED ? "preprocessed" : "raw");

    c_lsp_process_file(ctx, tree ? ts_tree_root_node(tree) : run->root);
    return ctx->eval_failure != CBM_LSP_COMPLETE;
}

static bool c_local_record_failure(void *native) {
    CLSPLocalRun *run = native;
    cbm_c_lsp_record_failure(run->result, run->context->eval_failure);
    return !run->context->test_owner_error;
}

static bool c_local_complete(void *native) {
    CLSPLocalRun *run = native;
    c_rewrite_proved_destructor_candidates(run->result);
    return c_test_owners_complete(run->context);
}

static void c_local_release(void *native) {
    CLSPLocalRun *run = native;
    cbm_arena_destroy(run->index_arena);
}

bool cbm_run_c_lsp_with_test_owners(
    CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
    TSNode root, bool cpp_mode, CBMSourceOrigin source_origin,
    const CBMFileResult *test_owners) {
    CBMTypeRegistry registry;
    CBMArena index_arena;
    CLSPContext context;
    CLSPLocalRun run = {
        .arena = arena, .result = result, .source = source, .source_len = source_len,
        .root = root, .cpp_mode = cpp_mode, .source_origin = source_origin,
        .owners = test_owners, .registry = &registry, .index_arena = &index_arena,
        .context = &context,
    };
    const CLSPLocalDriver driver = {
        .native = &run,
        .has_owners = test_owners && test_owners->has_test_definition_owners,
        .raw_source = source_origin == CBM_SOURCE_ORIGIN_RAW,
        .skipped = result->lsp_skipped,
        .owners_match = c_local_owners_match,
        .parse = c_local_parse,
        .walk = c_local_walk,
        .record_failure = c_local_record_failure,
        .complete = c_local_complete,
        .release = c_local_release,
    };
    return cbm_rust_c_run_local_driver(&driver);
}

// ============================================================================
// Entry point: cross-file LSP
// ============================================================================

/* Register one batch of CBMLSPDef[] into a registry. Shared by the
 * per-file cross-LSP path and the Tier 2 pre-built registry builder.
 * Reads field/return/embedded info from the def strings (def-driven —
 * no per-file AST mutation), so the same defs always yield the same
 * registry entries regardless of which file is being processed. */
typedef struct {
    const char *name;
    const char *short_name;
    const char *label;
    const char *receiver;
    const char *module;
    const char *returns;
    const char *bases;
    const char *fields;
    const char **params;
    int param_count;
    bool is_interface;
} CLSPCrossDefinition;

typedef struct {
    CBMArena *arena;
    CBMTypeRegistry *registry;
    const char *module;
    void (*add_type)(CBMTypeRegistry *, const CLSPCrossDefinition *, const char **,
                      const char **, const CBMType **);
    void (*add_func)(CBMTypeRegistry *, const CLSPCrossDefinition *, const CBMType *);
} CLSPCrossRegistry;

extern void cbm_rust_c_register_cross_definition(const CLSPCrossRegistry *,
                                                  const CLSPCrossDefinition *);

static void c_add_cross_type(CBMTypeRegistry *registry, const CLSPCrossDefinition *def,
                               const char **bases, const char **fields, const CBMType **types) {
    cbm_registry_add_type(registry, (CBMRegisteredType){
        .qualified_name = def->name, .short_name = def->short_name,
        .embedded_types = bases, .field_names = fields, .field_types = types,
        .is_interface = def->is_interface,
    });
}

static void c_add_cross_function(CBMTypeRegistry *registry, const CLSPCrossDefinition *def,
                                   const CBMType *signature) {
    cbm_registry_add_func(registry, (CBMRegisteredFunc){
        .qualified_name = def->name, .short_name = def->short_name,
        .receiver_type = def->receiver, .signature = signature, .min_params = -1,
    });
}

static void c_register_lsp_defs(CBMArena *arena, CBMTypeRegistry *reg, const char *module_qn,
                                CBMLSPDef *defs, int def_count) {
    const CLSPCrossRegistry registry = {arena, reg, module_qn, c_add_cross_type,
                                        c_add_cross_function};
    for (int i = 0; i < def_count; i++) {
        const CBMLSPDef *def = &defs[i];
        const CLSPCrossDefinition row = {
            .name = def->qualified_name, .short_name = def->short_name, .label = def->label,
            .receiver = def->receiver_type, .module = def->def_module_qn,
            .returns = def->return_types, .bases = def->embedded_types, .fields = def->field_defs,
            .params = def->signature_param_types, .param_count = def->signature_param_count,
            .is_interface = def->is_interface,
        };
        cbm_rust_c_register_cross_definition(&registry, &row);
    }
}

/* Tier 2: build a project-wide C/C++/CUDA registry ONCE from all defs.
 * Registers both C and C++ stdlibs (C is a subset; harmless overlap)
 * and all C-family defs. Shared READ-ONLY across resolve workers.
 * Def-driven (no AST field collection) so produces identical entries
 * to the per-file build — zero quality loss. */
CBMTypeRegistry *cbm_c_build_cross_registry(CBMArena *arena, CBMLSPDef *defs, int def_count) {
    if (!arena)
        return NULL;
    CBMTypeRegistry *reg = (CBMTypeRegistry *)cbm_arena_alloc(arena, sizeof(*reg));
    if (!reg)
        return NULL;
    cbm_registry_init(reg, arena);
    cbm_c_stdlib_register(reg, arena);
    cbm_cpp_stdlib_register(reg, arena);
    for (int i = 0; i < def_count; i++) {
        CBMLSPDef *d = &defs[i];
        if (d->lang != CBM_LANG_C && d->lang != CBM_LANG_CPP && d->lang != CBM_LANG_CUDA) {
            continue;
        }
        c_register_lsp_defs(arena, reg, "", d, 1);
    }
    cbm_registry_finalize(reg);
    cbm_registry_build_type_short_index(reg);
    reg->read_only = true; /* seal: shared Tier-2 registry is read-only during resolve */
    return reg;
}

typedef struct {
    CBMArena *arena;
    const char *source;
    int source_len;
    const char *module_qn;
    bool cpp_mode;
    bool shared;
    CBMTypeRegistry *registry;
    CBMLSPDef *defs;
    int def_count;
    const char **include_paths;
    const char **include_ns_qns;
    int include_count;
    CBMResolvedCallArray *out;
    CBMSourceOrigin source_origin;
    const CBMFileResult *owners;
    CLSPContext *context;
} CLSPCrossRun;

typedef struct {
    void *native;
    TSTree *cached;
    CBMLSPStatus *status;
    bool has_owners;
    bool raw_source;
    bool valid_input;
    bool private_registry;
    bool (*owners_match)(const void *);
    void (*prepare_private)(void *);
    TSTree *(*parse)(const void *);
    void (*walk)(void *, const TSTree *);
    bool (*status_and_completion)(const void *, CBMLSPStatus *);
} CLSPCrossDriver;

extern bool cbm_rust_c_run_cross_driver(const CLSPCrossDriver *);

static bool c_cross_owners_match(const void *native) {
    const CLSPCrossRun *run = native;
    return cbm_test_definition_owners_match(run->owners, run->source, run->source_len,
                                            run->cpp_mode, run->module_qn);
}

static void c_cross_prepare_private(void *native) {
    CLSPCrossRun *run = native;
    CBMTypeRegistry *reg = run->registry;
    cbm_registry_init(reg, run->arena);
    cbm_c_stdlib_register(reg, run->arena);
    if (run->cpp_mode)
        cbm_cpp_stdlib_register(reg, run->arena);
    c_register_lsp_defs(run->arena, reg, run->module_qn, run->defs, run->def_count);
}

static TSTree *c_cross_parse(const void *native) {
    const CLSPCrossRun *run = native;
    TSParser *parser = ts_parser_new();
    if (!parser)
        return NULL;
    ts_parser_set_language(parser, run->cpp_mode ? tree_sitter_cpp() : tree_sitter_c());
    TSTree *tree = cbm_parse_source(parser, run->source, (uint32_t)run->source_len,
                                    (TSParseOptions){0});
    ts_parser_delete(parser);
    return tree;
}

static void c_cross_walk(void *native, const TSTree *tree) {
    CLSPCrossRun *run = native;
    if (!run->shared) {
        cbm_registry_finalize(run->registry);
        cbm_registry_build_type_short_index(run->registry);
    }
    CLSPContext *ctx = run->context;
    c_lsp_init(ctx, run->arena, run->source, run->source_len, run->registry,
               run->module_qn, run->cpp_mode, run->out);
    ctx->source_origin = run->source_origin;
    ctx->test_definition_owners = run->owners;
    ctx->registry_shared = run->shared;
    for (int i = 0; i < run->include_count; i++)
        c_lsp_add_include(ctx, run->include_paths[i], run->include_ns_qns[i]);
    c_memo_test_stage(ctx, "cross");
    c_lsp_process_file(ctx, ts_tree_root_node(tree));
}

static bool c_cross_status_and_completion(const void *native, CBMLSPStatus *status) {
    const CLSPCrossRun *run = native;
    *status = run->context->eval_failure;
    return c_test_owners_complete(run->context);
}

static bool c_cross_driver(CLSPCrossRun *run, TSTree *cached, CBMLSPStatus *status) {
    const CLSPCrossDriver driver = {
        .native = run,
        .cached = cached,
        .status = status,
        .has_owners = run->owners && run->owners->has_test_definition_owners,
        .raw_source = run->source_origin == CBM_SOURCE_ORIGIN_RAW,
        .valid_input = run->source && run->source_len != 0 && run->out &&
                       (!run->shared || run->registry),
        .private_registry = !run->shared,
        .owners_match = c_cross_owners_match,
        .prepare_private = c_cross_prepare_private,
        .parse = c_cross_parse,
        .walk = c_cross_walk,
        .status_and_completion = c_cross_status_and_completion,
    };
    return cbm_rust_c_run_cross_driver(&driver);
}

static bool c_lsp_cross_with_registry_run(CBMArena *arena, const char *source, int source_len,
                                          const char *module_qn, bool cpp_mode,
                                          CBMTypeRegistry *reg, const char **include_paths,
                                          const char **include_ns_qns, int include_count,
                                          TSTree *cached_tree, CBMResolvedCallArray *out,
                                          CBMSourceOrigin source_origin,
                                          const CBMFileResult *test_owners,
                                          CBMLSPStatus *status) {
    CLSPContext context;
    CLSPCrossRun run = {
        .arena = arena, .source = source, .source_len = source_len, .module_qn = module_qn,
        .cpp_mode = cpp_mode, .shared = true, .registry = reg, .include_paths = include_paths,
        .include_ns_qns = include_ns_qns, .include_count = include_count, .out = out,
        .source_origin = source_origin, .owners = test_owners, .context = &context,
    };
    return c_cross_driver(&run, cached_tree, status);
}

bool cbm_run_c_lsp_cross_with_registry(CBMArena *arena, const char *source, int source_len,
                                       const char *module_qn, bool cpp_mode, CBMTypeRegistry *reg,
                                       const char **include_paths, const char **include_ns_qns,
                                       int include_count, TSTree *cached_tree,
                                       CBMResolvedCallArray *out) {
    return cbm_run_c_lsp_cross_with_registry_status(
               arena, source, source_len, module_qn, cpp_mode, reg, include_paths, include_ns_qns,
               include_count, cached_tree, out) == CBM_LSP_COMPLETE;
}

CBMLSPStatus cbm_run_c_lsp_cross_with_registry_status(
    CBMArena *arena, const char *source, int source_len, const char *module_qn, bool cpp_mode,
    CBMTypeRegistry *reg, const char **include_paths, const char **include_ns_qns,
    int include_count, TSTree *cached_tree, CBMResolvedCallArray *out) {
    CBMLSPStatus status;
    (void)c_lsp_cross_with_registry_run(arena, source, source_len, module_qn, cpp_mode, reg,
                                        include_paths, include_ns_qns, include_count, cached_tree,
                                        out, CBM_SOURCE_ORIGIN_RAW, NULL, &status);
    return status;
}

/* A walk stopped by a memo or depth failure (#1527) cannot have proved every
 * configured owner, so it returns false: the caller discards the output and
 * reports the owners as unverified. */
bool cbm_run_c_lsp_cross_with_registry_with_test_owners(
    CBMArena *arena, const char *source, int source_len, const char *module_qn, bool cpp_mode,
    CBMTypeRegistry *reg, const char **include_paths, const char **include_ns_qns,
    int include_count, TSTree *cached_tree, CBMResolvedCallArray *out,
    CBMSourceOrigin source_origin, const CBMFileResult *test_owners) {
    CBMLSPStatus status;
    bool owners_ok = c_lsp_cross_with_registry_run(arena, source, source_len, module_qn, cpp_mode,
                                                   reg, include_paths, include_ns_qns,
                                                   include_count, cached_tree, out, source_origin,
                                                   test_owners, &status);
    return owners_ok && status == CBM_LSP_COMPLETE;
}

static bool c_lsp_cross_run(CBMArena *arena, const char *source, int source_len,
                            const char *module_qn, bool cpp_mode, CBMLSPDef *defs, int def_count,
                            const char **include_paths, const char **include_ns_qns, int include_count,
                            TSTree *cached_tree, CBMResolvedCallArray *out,
                            CBMSourceOrigin source_origin, const CBMFileResult *test_owners,
                            CBMLSPStatus *status) {
    CLSPContext context;
    CBMTypeRegistry registry;
    CLSPCrossRun run = {
        .arena = arena, .source = source, .source_len = source_len, .module_qn = module_qn,
        .cpp_mode = cpp_mode, .registry = &registry, .defs = defs, .def_count = def_count, .include_paths = include_paths,
        .include_ns_qns = include_ns_qns, .include_count = include_count, .out = out,
        .source_origin = source_origin, .owners = test_owners, .context = &context,
    };
    return c_cross_driver(&run, cached_tree, status);
}

bool cbm_run_c_lsp_cross(CBMArena *arena, const char *source, int source_len, const char *module_qn,
                         bool cpp_mode, CBMLSPDef *defs, int def_count, const char **include_paths,
                         const char **include_ns_qns, int include_count, TSTree *cached_tree,
                         CBMResolvedCallArray *out) {
    return cbm_run_c_lsp_cross_status(arena, source, source_len, module_qn, cpp_mode, defs,
                                      def_count, include_paths, include_ns_qns, include_count,
                                      cached_tree, out) == CBM_LSP_COMPLETE;
}

CBMLSPStatus cbm_run_c_lsp_cross_status(CBMArena *arena, const char *source, int source_len,
                                        const char *module_qn, bool cpp_mode, CBMLSPDef *defs,
                                        int def_count, const char **include_paths,
                                        const char **include_ns_qns, int include_count,
                                        TSTree *cached_tree, CBMResolvedCallArray *out) {
    CBMLSPStatus status;
    (void)c_lsp_cross_run(arena, source, source_len, module_qn, cpp_mode, defs, def_count,
                          include_paths, include_ns_qns, include_count, cached_tree, out,
                          CBM_SOURCE_ORIGIN_RAW, NULL, &status);
    return status;
}

/* Same owner contract as cbm_run_c_lsp_cross_with_registry_with_test_owners. */
bool cbm_run_c_lsp_cross_with_test_owners(CBMArena *arena, const char *source, int source_len,
                                          const char *module_qn, bool cpp_mode, CBMLSPDef *defs,
                                          int def_count, const char **include_paths,
                                          const char **include_ns_qns, int include_count,
                                          TSTree *cached_tree, CBMResolvedCallArray *out,
                                          CBMSourceOrigin source_origin,
                                          const CBMFileResult *test_owners) {
    CBMLSPStatus status;
    bool owners_ok = c_lsp_cross_run(arena, source, source_len, module_qn, cpp_mode, defs,
                                     def_count, include_paths, include_ns_qns, include_count,
                                     cached_tree, out, source_origin, test_owners, &status);
    return owners_ok && status == CBM_LSP_COMPLETE;
}

// --- Batch cross-file LSP ---

bool cbm_batch_c_lsp_cross(CBMArena *arena, CBMBatchCLSPFile *files, int file_count,
                           CBMResolvedCallArray *out) {
    if (!files || file_count <= 0 || !out)
        return true;

    bool complete = true;
    for (int f = 0; f < file_count; f++) {
        CBMBatchCLSPFile *file = &files[f];
        memset(&out[f], 0, sizeof(CBMResolvedCallArray));

        if (!file->source || file->source_len <= 0 || file->def_count <= 0)
            continue;

        // Per-file arena: registry + temp data freed after each file
        CBMArena file_arena;
        cbm_arena_init(&file_arena);

        CBMResolvedCallArray file_out;
        memset(&file_out, 0, sizeof(file_out));

        // Delegate to existing per-file function
        bool file_complete = cbm_run_c_lsp_cross(
            &file_arena, file->source, file->source_len, file->module_qn, file->cpp_mode,
            file->defs, file->def_count, file->include_paths, file->include_ns_qns,
            file->include_count, file->cached_tree, &file_out);

        complete = complete && file_complete;

        // Copy results to output arena (must outlive per-file arena)
        if (file_out.count > 0) {
            out[f].count = file_out.count;
            out[f].items =
                (CBMResolvedCall *)cbm_arena_alloc(arena, file_out.count * sizeof(CBMResolvedCall));
            for (int j = 0; j < file_out.count; j++) {
                CBMResolvedCall *src = &file_out.items[j];
                CBMResolvedCall *dst = &out[f].items[j];
                memset(dst, 0, sizeof(*dst));
                dst->caller_qn = src->caller_qn ? cbm_arena_strdup(arena, src->caller_qn) : NULL;
                dst->callee_qn = src->callee_qn ? cbm_arena_strdup(arena, src->callee_qn) : NULL;
                dst->strategy = src->strategy ? cbm_arena_strdup(arena, src->strategy) : NULL;
                dst->confidence = src->confidence;
                dst->reason = src->reason ? cbm_arena_strdup(arena, src->reason) : NULL;
                dst->kind = src->kind;
                dst->site_start_byte = src->site_start_byte;
                dst->site_end_byte = src->site_end_byte;
                dst->source_origin = src->source_origin;
            }
        }

        cbm_arena_destroy(&file_arena);
    }
    return complete;
}
