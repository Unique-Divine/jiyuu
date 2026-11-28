#include "perl_lsp.h"
#include "../native_tree_ffi.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void mori_perl_resolve_file(const TSNode *root, const char *source, size_t source_len,
                                  CBMArena *arena, CBMFileResult *result,
                                  const CBMTypeRegistry *registry, const char *module_qn);

typedef struct {
    const char *qualified_name;
    const char *receiver_type;
    const char *named_return;
} PerlFuncInfo;

PerlFuncInfo cbm_perl_lsp_func_info(const CBMRegisteredFunc *func) {
    const CBMType *signature = func->signature;
    const CBMType *ret = signature && signature->kind == CBM_TYPE_FUNC &&
                                 signature->data.func.return_types
                             ? signature->data.func.return_types[0]
                             : NULL;
    return (PerlFuncInfo){
        .qualified_name = func->qualified_name,
        .receiver_type = func->receiver_type,
        .named_return = ret && ret->kind == CBM_TYPE_NAMED ? ret->data.named.qualified_name : NULL,
    };
}

void cbm_perl_lsp_push_call(CBMArena *arena, CBMFileResult *result, const char *caller,
                           const char *callee, const char *strategy, float confidence,
                           bool reference, uint32_t start, uint32_t end) {
    cbm_resolvedcall_push(&result->resolved_calls, arena,
                        (CBMResolvedCall){
                            .caller_qn = caller,
                            .callee_qn = callee,
                            .strategy = strategy,
                            .confidence = confidence,
                            .kind = reference ? CBM_RESOLVED_CALL_REFERENCE : CBM_RESOLVED_INVOCATION,
                            .site_start_byte = start,
                            .site_end_byte = end,
                        });
}

void cbm_perl_lsp_push_usage(CBMArena *arena, CBMFileResult *result, const char *caller,
                            const char *name, uint32_t start, uint32_t end) {
    CBMUsageArray *usages = &result->usages;
    for (int i = 0; i < usages->count; i++) {
        const CBMUsage *existing = &usages->items[i];
        if (existing->kind == CBM_USAGE_VALUE && existing->ref_name && existing->enclosing_func_qn &&
            existing->site_start_byte == start && existing->site_end_byte == end &&
            strcmp(existing->ref_name, name) == 0 && strcmp(existing->enclosing_func_qn, caller) == 0)
            return;
    }
    const char *saved_name = cbm_arena_strdup(arena, name);
    if (saved_name) {
        cbm_usages_push(usages, arena,
                        (CBMUsage){
                            .ref_name = saved_name,
                            .enclosing_func_qn = caller,
                            .kind = CBM_USAGE_VALUE,
                            .site_start_byte = start,
                            .site_end_byte = end,
                        });
    }
}

#ifdef CBM_ENABLE_TEST_SEAMS
static _Thread_local bool perl_test_use_c;

void cbm_perl_lsp_test_use_c(bool use_c) {
    perl_test_use_c = use_c;
}
#endif

void cbm_run_perl_lsp(CBMArena *arena, CBMFileResult *result, const char *source, int source_len,
                      TSNode root) {
    if (!result || !arena || !source || source_len < 0 || ts_node_is_null(root))
        return;

    CBMTypeRegistry registry;
    CBMTypeRegistry *reg = &registry;
    cbm_registry_init(reg, arena);

    /* Phase A: register stdlib types/functions (perlfunc + curated CPAN). */
    cbm_perl_stdlib_register(reg, arena);

    /* Phase B: register file-local subs (label Function/Method). Return types
     * are unknown — Perl has no declared types; v1 infers via bless/new at the
     * call site, not from declarations. */
    for (int i = 0; i < result->defs.count; i++) {
        CBMDefinition *d = &result->defs.items[i];
        if (!d->qualified_name || !d->name || !d->label)
            continue;
        if (strcmp(d->label, "Function") == 0 || strcmp(d->label, "Method") == 0) {
            CBMRegisteredFunc rf;
            memset(&rf, 0, sizeof(rf));
            rf.qualified_name = d->qualified_name;
            rf.short_name = d->name;
            if (strcmp(d->label, "Method") == 0 && d->parent_class)
                rf.receiver_type = d->parent_class;
            const CBMType **rets =
                (const CBMType **)cbm_arena_alloc(arena, 2 * sizeof(const CBMType *));
            if (rets) {
                rets[0] = cbm_type_unknown();
                rets[1] = NULL;
            }
            rf.signature = cbm_type_func(arena, NULL, NULL, rets);
            cbm_registry_add_func(reg, rf);
        }
    }

    CBMArena idx_arena;
    cbm_arena_init(&idx_arena);
    const char *module_qn = result->module_qn;
#ifdef CBM_ENABLE_TEST_SEAMS
    if (perl_test_use_c) {
        perl_resolve_legacy(arena, result, source, root, reg, &idx_arena);
    } else
#endif
    {
        cbm_registry_finalize_into(reg, &idx_arena);
        mori_perl_resolve_file(&root, source, (size_t)source_len, arena, result, reg, module_qn);
    }

    const char *debug = getenv("CBM_LSP_DEBUG");
    if (debug && debug[0]) {
        fprintf(stderr, "[perl_lsp] module_qn=%s defs=%d resolved=%d\n",
                module_qn ? module_qn : "(null)", result->defs.count, result->resolved_calls.count);
        for (int i = 0; i < result->resolved_calls.count; i++) {
            CBMResolvedCall *r = &result->resolved_calls.items[i];
            fprintf(stderr, "[perl_lsp]   %s -> %s [%s %.2f]\n", r->caller_qn, r->callee_qn,
                    r->strategy, r->confidence);
        }
    }

    cbm_arena_destroy(&idx_arena);
}
