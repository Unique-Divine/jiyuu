#include "ruby_lsp.h"
#include "lsp_work.h"
#include "../../../src/foundation/sanitized.h"
#include <stdio.h>
#include <stdlib.h>

typedef struct {
    const char *module_qn;
    CBMTypeRegistry *registry;
    CBMArena *index_arena;
    CBMArena *arena;
    CBMResolvedCallArray *calls;
    uint32_t lookup_limit;
    bool debug;
} RubyLSPNative;

typedef struct {
    size_t classes;
    size_t mixins;
    uint64_t lookup_steps;
} RubyLSPStats;

typedef struct {
    const char *qn;
    const char *return_qn;
    bool return_known;
} RubyMethodView;

extern RubyLSPStats mori_run_ruby_lsp(const RubyLSPNative *native, const char *source,
                                     size_t source_len, const TSNode *root);

const char *cbm_ruby_lsp_type_qn(const CBMRegisteredType *type) {
    return type ? type->qualified_name : NULL;
}

RubyMethodView cbm_ruby_lsp_method_view(const CBMRegisteredFunc *func) {
    if (!func)
        return (RubyMethodView){0};
    const CBMType *sig = func->signature;
    const CBMType *ret = sig && sig->kind == CBM_TYPE_FUNC && sig->data.func.return_types
                             ? sig->data.func.return_types[0]
                             : NULL;
    return (RubyMethodView){
        .qn = func->qualified_name,
        .return_qn = ret && ret->kind == CBM_TYPE_NAMED ? ret->data.named.qualified_name : NULL,
        .return_known = !cbm_type_is_unknown(ret),
    };
}

void cbm_ruby_lsp_add_method(CBMTypeRegistry *reg, const char *qn, const char *receiver,
                             const char *name) {
    CBMArena *arena = reg->arena;
    CBMRegisteredFunc func = {
        .qualified_name = cbm_arena_strdup(arena, qn),
        .short_name = cbm_arena_strdup(arena, name),
        .receiver_type = cbm_arena_strdup(arena, receiver),
        .min_params = -1,
    };
    if (!func.qualified_name || !func.short_name || (receiver && !func.receiver_type))
        return;

    const CBMType **returns = cbm_arena_alloc(arena, 2 * sizeof(*returns));
    if (returns) {
        returns[0] = cbm_type_unknown();
        returns[1] = NULL;
    }
    func.signature = cbm_type_func(arena, NULL, NULL, returns);
    cbm_registry_add_func(reg, func);
}

void cbm_ruby_lsp_emit(const RubyLSPNative *native, const char *caller, const char *callee,
                       const char *strategy, float confidence, uint32_t start, uint32_t end) {
    CBMResolvedCall call = {
        .caller_qn = cbm_arena_strdup(native->arena, caller),
        .callee_qn = cbm_arena_strdup(native->arena, callee),
        .strategy = strategy,
        .confidence = confidence,
        .kind = CBM_RESOLVED_INVOCATION,
        .site_start_byte = start,
        .site_end_byte = end,
    };
    if (call.caller_qn && call.callee_qn)
        cbm_resolvedcall_push(native->calls, native->arena, call);
}

#ifdef CBM_ENABLE_TEST_SEAMS
static _Thread_local bool ruby_lsp_use_c;

void cbm_ruby_lsp_test_use_c(bool use_c) {
    ruby_lsp_use_c = use_c;
}
#endif

void cbm_run_ruby_lsp(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                      TSNode root) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (ruby_lsp_use_c) {
        cbm_run_ruby_lsp_c(arena, result, source, source_len, root);
        return;
    }
#endif
    if (!result || !arena || !source || source_len < 0 || ts_node_is_null(root))
        return;

    CBMTypeRegistry registry;
    cbm_registry_init(&registry, arena);
    cbm_ruby_stdlib_register(&registry, arena);

    CBMArena index_arena;
    cbm_arena_init(&index_arena);
    const char *debug = getenv("CBM_LSP_DEBUG");
    RubyLSPNative native = {
        .module_qn = result->module_qn,
        .registry = &registry,
        .index_arena = &index_arena,
        .arena = arena,
        .calls = &result->resolved_calls,
        .lookup_limit = CBM_LSP_MAX_LOOKUP_DEPTH,
        .debug = debug && debug[0],
    };
    RubyLSPStats stats = mori_run_ruby_lsp(&native, source, (size_t)source_len, &root);
    CBM_MSAN_WRITTEN(&stats, sizeof(stats));
    CBM_LSP_WORK(stats.lookup_steps);
    if (native.debug) {
        fprintf(stderr, "[ruby_lsp] module_qn=%s defs=%d resolved=%d classes=%zu mixins=%zu\n",
                native.module_qn ? native.module_qn : "(null)", result->defs.count,
                result->resolved_calls.count, stats.classes, stats.mixins);
        for (int i = 0; i < result->resolved_calls.count; i++) {
            const CBMResolvedCall *call = &result->resolved_calls.items[i];
            fprintf(stderr, "[ruby_lsp]   %s -> %s [%s %.2f]\n", call->caller_qn, call->callee_qn,
                    call->strategy, call->confidence);
        }
    }
    cbm_arena_destroy(&index_arena);
}
