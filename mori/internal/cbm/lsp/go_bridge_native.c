/* C storage and sanitizer adapters for the Rust Go bridge. */
#include "go_lsp.h"
#include "../native_tree_ffi.h"
#include "lsp_neg_memo.h"
#include "lsp_work.h"
#include "../../../src/foundation/mem_core.h"
#include "../helpers.h"
#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdatomic.h>

/* The Rust evaluator reads a prefix of the native type and function records. */
_Static_assert(sizeof(CBMTypeKind) == sizeof(uint32_t), "Go evaluator type kind width");
_Static_assert(CBM_TYPE_UNKNOWN == 0 && CBM_TYPE_NAMED == 1 && CBM_TYPE_POINTER == 2 &&
                   CBM_TYPE_SLICE == 3 && CBM_TYPE_MAP == 4 && CBM_TYPE_CHANNEL == 5 &&
                   CBM_TYPE_FUNC == 6 && CBM_TYPE_INTERFACE == 7 && CBM_TYPE_BUILTIN == 9 && CBM_TYPE_TUPLE == 10 &&
                   CBM_TYPE_TYPE_PARAM == 11,
               "Go evaluator type tags");
_Static_assert(offsetof(CBMType, data) == sizeof(void *), "Go evaluator type payload");
_Static_assert(offsetof(CBMType, data.func.return_types) == 3 * sizeof(void *),
               "Go evaluator signature return types");
_Static_assert(offsetof(CBMRegisteredFunc, signature) == 3 * sizeof(void *),
               "Go evaluator function signature");
_Static_assert(offsetof(CBMRegisteredFunc, type_param_names) == 4 * sizeof(void *),
               "Go evaluator function type parameters");

_Static_assert(offsetof(CBMRegisteredType, method_names) == 4 * sizeof(void *),
               "Go resolver interface methods");
_Static_assert(offsetof(CBMRegisteredType, is_interface) == 9 * sizeof(void *),
               "Go resolver interface flag");
_Static_assert(CBM_RESOLVED_INVOCATION == 0 && CBM_RESOLVED_CALL_REFERENCE == 1,
               "Go resolver call kind");
_Static_assert(CBM_SOURCE_ORIGIN_RAW == 0, "Go resolver source origin");

typedef bool (*GoEvalVisitType)(void *, const CBMRegisteredType *);

void cbm_go_eval_visit_types(const CBMTypeRegistry *reg, void *context, GoEvalVisitType visit) {
    CBMTypeShortIter types;
    cbm_registry_all_types_chain(reg, &types);
    for (int i = cbm_type_short_iter_next(&types); i >= 0; i = cbm_type_short_iter_next(&types)) {
        if (!visit(context, &types.reg->types[i]))
            break;
    }
}

/* Copy names and lists from Rust before native code consumes them. Counts
 * let MemorySanitizer mark only bytes written by the Rust evaluator. */
const char *cbm_go_eval_copy_name(CBMArena *arena, const unsigned char *data, size_t len) {
    CBM_MSAN_WRITTEN(data, len);
    return cbm_arena_strndup(arena, (const char *)data, len);
}

const CBMType *cbm_go_eval_func(CBMArena *arena, const CBMType *const *params, size_t param_count,
                                const CBMType *const *returns, size_t return_count) {
    enum { MAX_SIGNATURE_TYPES = 15 };
    if (param_count > MAX_SIGNATURE_TYPES || return_count > MAX_SIGNATURE_TYPES)
        return cbm_type_unknown();
    const CBMType *p[MAX_SIGNATURE_TYPES + 1];
    const CBMType *r[MAX_SIGNATURE_TYPES + 1];
    CBM_MSAN_WRITTEN(params, param_count * sizeof(*params));
    CBM_MSAN_WRITTEN(returns, return_count * sizeof(*returns));
    memcpy(p, params, param_count * sizeof(*params));
    memcpy(r, returns, return_count * sizeof(*returns));
    p[param_count] = NULL;
    r[return_count] = NULL;
    return cbm_type_func(arena, NULL, param_count ? p : NULL, return_count ? r : NULL);
}

const CBMType *cbm_go_eval_tuple(CBMArena *arena, const CBMType **types, int count) {
    CBM_MSAN_WRITTEN(types, (size_t)count * sizeof(*types));
    return cbm_type_tuple(arena, types, count);
}

const CBMType *cbm_go_eval_substitute(CBMArena *arena, const CBMType *type, const char **names,
                                      const CBMType *const *args, size_t count) {
    enum { MAX_GO_TYPE_ARGS = 16 };
    if (count > MAX_GO_TYPE_ARGS)
        return type;
    const CBMType *values[MAX_GO_TYPE_ARGS + 1];
    CBM_MSAN_WRITTEN(args, count * sizeof(*args));
    memcpy(values, args, count * sizeof(*args));
    values[count] = NULL;
    return cbm_type_substitute(arena, type, names, values);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static _Thread_local int go_test_rows_before_cancel = -1;

void cbm_go_test_cancel_walk_after(int rows) {
    go_test_rows_before_cancel = rows;
}
#endif

bool mori_go_bridge_walk_cancelled(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    return go_test_rows_before_cancel == 0;
#else
    return false;
#endif
}

void mori_go_bridge_walk_emitted(void) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (go_test_rows_before_cancel > 0)
        go_test_rows_before_cancel--;
#endif
}

typedef struct {
    const char *qualified;
    const char *name;
    const char *label;
    const char *module;
    const char *receiver_qn;
    const char *receiver_spelling;
    const char *const *return_types;
    const char *return_text;
    const char *const *ordered_params;
    int ordered_count;
    const char *const *legacy_params;
    const char *const *parameter_names;
    const char *const *base_classes;
    const char *embedded_names;
    const char *field_defs;
    const char *method_names;
    const char *alias_target;
    bool interface;
} MoriGoDefinition;

bool mori_go_bridge_read_definition(const void *defs, uint32_t mode, size_t index,
                                    MoriGoDefinition *out) {
    if (mode == 0) {
        const CBMDefinition *def = &((const CBMDefinition *)defs)[index];
        *out = (MoriGoDefinition){
            .qualified = def->qualified_name,
            .name = def->name,
            .label = def->label,
            .receiver_qn = def->parent_class,
            .receiver_spelling = def->receiver,
            .return_types = def->return_types,
            .return_text = def->return_type,
            .ordered_params = def->signature_param_types,
            .ordered_count = def->signature_param_count,
            .legacy_params = def->param_types,
            .parameter_names = def->param_names,
            .base_classes = def->base_classes,
            .interface = def->label && strcmp(def->label, "Interface") == 0,
        };
        return true;
    }
    const CBMLSPDef *def = &((const CBMLSPDef *)defs)[index];
    if (mode == 2 && def->lang != CBM_LANG_GO)
        return false;
    *out = (MoriGoDefinition){
        .qualified = def->qualified_name,
        .name = def->short_name,
        .label = def->label,
        .module = def->def_module_qn,
        .receiver_qn = def->receiver_type,
        .return_text = def->return_types,
        .ordered_params = def->signature_param_types,
        .ordered_count = def->signature_param_count,
        .embedded_names = def->embedded_types,
        .field_defs = def->field_defs,
        .method_names = def->method_names_str,
        .alias_target = def->alias_target,
        .interface = def->is_interface ||
                     (def->label && strcmp(def->label, "Interface") == 0),
    };
    return true;
}

/* Keep C layout details here. Rust supplies aligned stack storage for the
 * temporary registry and import index so neither needs a heap allocation. */
_Static_assert(sizeof(CBMTypeRegistry) <= 64 * sizeof(size_t), "Go bridge registry storage");
_Static_assert(_Alignof(CBMTypeRegistry) <= _Alignof(size_t), "Go bridge registry alignment");
_Static_assert(sizeof(CBMNameRows) <= 8 * sizeof(size_t), "Go bridge import index storage");
_Static_assert(_Alignof(CBMNameRows) <= _Alignof(size_t), "Go bridge import index alignment");

typedef struct {
    CBMArena arena;
    CBMTypeRegistry registry;
} MoriGoStdlib;

CBMTypeRegistry *mori_go_bridge_stdlib_new(CBMArena **arena) {
    MoriGoStdlib *holder = cbm_calloc(CBM_MEM_CLASS_OTHER, sizeof(*holder));
    if (!holder)
        return NULL;
    cbm_arena_init(&holder->arena);
    if (holder->arena.nblocks == 0) {
        cbm_free(CBM_MEM_CLASS_OTHER, holder);
        return NULL;
    }
    *arena = &holder->arena;
    return &holder->registry;
}

void mori_go_bridge_stdlib_free(CBMTypeRegistry *registry) {
    MoriGoStdlib *holder = (MoriGoStdlib *)((char *)registry - offsetof(MoriGoStdlib, registry));
    cbm_arena_destroy(&holder->arena);
    cbm_free(CBM_MEM_CLASS_OTHER, holder);
}

CBMTypeRegistry *mori_go_bridge_project_alloc(CBMArena *arena) {
    return cbm_arena_alloc(arena, sizeof(CBMTypeRegistry));
}

void mori_go_bridge_registry_fallback(CBMTypeRegistry *registry, const CBMTypeRegistry *base) {
    registry->fallback = base;
}

const CBMTypeRegistry *mori_go_bridge_get_fallback(const CBMTypeRegistry *registry) {
    return registry->fallback;
}

void mori_go_bridge_registry_seal(CBMTypeRegistry *registry) {
    registry->read_only = true;
}

int mori_go_bridge_registry_count(const CBMTypeRegistry *registry, bool functions) {
    return functions ? registry->func_count : registry->type_count;
}

const char *mori_go_bridge_registry_name(const CBMTypeRegistry *registry, bool functions, int row) {
    return functions ? registry->funcs[row].qualified_name : registry->types[row].qualified_name;
}

void mori_go_bridge_work(void) {
    CBM_LSP_WORK(1);
}

int mori_go_bridge_add_type(CBMTypeRegistry *registry, const char *qn, const char *name,
                            const char *alias, const char **embeds, const char **methods,
                            bool interface) {
    CBMRegisteredType type = {
        .qualified_name = qn, .short_name = name, .alias_of = alias, .embedded_types = embeds,
        .method_names = methods, .is_interface = interface,
    };
    int count = registry->type_count;
    cbm_registry_add_type(registry, type);
    return registry->type_count > count ? count : -1;
}

void mori_go_bridge_set_alias(CBMTypeRegistry *registry, int row, const char *alias) {
    registry->types[row].alias_of = alias;
}

void mori_go_bridge_set_embeds(CBMTypeRegistry *registry, int row, const char **names) {
    registry->types[row].embedded_types = names;
}

void mori_go_bridge_set_methods(CBMTypeRegistry *registry, int row, const char **names) {
    registry->types[row].method_names = names;
}

void mori_go_bridge_set_fields(CBMTypeRegistry *registry, int row, const char **names,
                              const CBMType **types) {
    registry->types[row].field_names = names;
    registry->types[row].field_types = types;
}

void mori_go_bridge_add_function(CBMTypeRegistry *registry, const char *qn, const char *name,
                                const char *receiver, const CBMType *signature) {
    CBMRegisteredFunc function = {
        .qualified_name = qn, .short_name = name, .receiver_type = receiver, .signature = signature,
    };
    cbm_registry_add_func(registry, function);
}

const CBMType *mori_go_bridge_signature(const CBMTypeRegistry *registry, int row) {
    return registry->funcs[row].signature;
}

void mori_go_bridge_set_generics(CBMTypeRegistry *registry, int row, const char **names) {
    registry->funcs[row].type_param_names = names;
}

void mori_go_bridge_set_signature(CBMTypeRegistry *registry, int row, const CBMType *signature) {
    registry->funcs[row].signature = signature;
}

const char *mori_go_bridge_callable_name(const CBMRegisteredFunc *function) {
    return function->qualified_name;
}

const char *mori_go_bridge_callable_suffix(const CBMRegisteredFunc *function) {
    return function->sig;
}

const CBMType *mori_go_bridge_plain_type(CBMArena *arena, bool interface) {
    CBMType *type = cbm_arena_calloc(arena, sizeof(*type));
    if (!type)
        return cbm_type_unknown();
    type->kind = interface ? CBM_TYPE_INTERFACE : CBM_TYPE_STRUCT;
    return type;
}

int mori_go_bridge_find_import(CBMNameRows *rows, CBMArena *arena, const char *const *names,
                               int count, const char *name) {
    return cbm_name_rows_first(rows, arena, names, count, name);
}

bool mori_go_bridge_scope_lookup(CBMScope *scope, const char *name, const CBMType **type) {
    const CBMVarBinding *binding = cbm_scope_lookup_binding(scope, name);
    if (!binding)
        return false;
    *type = binding->type;
    return true;
}

int mori_go_bridge_depth(void) {
    return cbm_lsp_max_walk_depth();
}

bool mori_go_bridge_cancelled(const _Atomic int *cancelled) {
    return cancelled && atomic_load_explicit(cancelled, memory_order_relaxed);
}

bool mori_go_bridge_push_call(CBMResolvedCallArray *out, CBMArena *arena, const CBMResolvedCall *row) {
    CBM_MSAN_WRITTEN(out, sizeof(*out));
    CBM_MSAN_WRITTEN(row, sizeof(*row));
    int count = out->count;
    cbm_resolvedcall_push(out, arena, *row);
    return out->count > count;
}

typedef struct {
    CBMArena *arena;
    const char *module;
    const CBMDefinition *defs;
    int def_count;
    int import_count;
    CBMResolvedCallArray *out;
} MoriGoFile;

void mori_go_bridge_file(CBMFileResult *result, MoriGoFile *file) {
    *file = (MoriGoFile){
        .arena = &result->arena, .module = result->module_qn, .defs = result->defs.items,
        .def_count = result->defs.count, .import_count = result->imports.count,
        .out = &result->resolved_calls,
    };
}

void mori_go_bridge_import(const CBMFileResult *result, int row, const char **name, const char **qn) {
    const CBMImport *import = &result->imports.items[row];
    *name = import->local_name;
    *qn = import->module_path;
}

void mori_go_bridge_file_error(CBMFileResult *result) {
    result->has_error = true;
    result->error_msg = CBM_GO_RESOLVE_ERROR;
}

TSTree *mori_go_bridge_parse(TSParser *parser, const char *source, uint32_t len,
                              const _Atomic int *cancelled, bool (*progress)(TSParseState *)) {
    TSParseOptions options = {.payload = (void *)cancelled, .progress_callback = progress};
    return cbm_parse_source(parser, source, len, options);
}

void cbm_run_go_lsp(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                    TSNode root, const char *rel_path) {
    (void)cbm_run_go_lsp_status(arena, result, source, source_len, root, rel_path, NULL);
}

void cbm_run_go_lsp_cross(
    CBMArena *arena, const char *source, int source_len, const char *module_qn,
    const char *rel_path, CBMLSPDef *defs, int def_count, const char **import_names,
    const char **import_qns, int import_count, TSTree *cached_tree, CBMResolvedCallArray *out) {
    (void)cbm_run_go_lsp_cross_status(arena, source, source_len, module_qn, rel_path, defs, def_count,
                                     import_names, import_qns, import_count, cached_tree, out, NULL);
}

void cbm_run_go_lsp_cross_with_registry(
    CBMArena *arena, const char *source, int source_len, const char *module_qn,
    const char *rel_path, CBMTypeRegistry *reg, const char **import_names,
    const char **import_qns, int import_count, TSTree *cached_tree, CBMResolvedCallArray *out) {
    (void)cbm_run_go_lsp_cross_with_registry_status(
        arena, source, source_len, module_qn, rel_path, reg, import_names, import_qns, import_count,
        cached_tree, out, NULL);
}
