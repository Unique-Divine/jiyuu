/* C entry points keep the comparison selector out of production builds. */
#ifdef CBM_ENABLE_TEST_SEAMS
static _Thread_local bool go_test_use_c_bridge;

void cbm_go_test_use_c_bridge(bool use_c) {
    go_test_use_c_bridge = use_c;
}
#define GO_BRIDGE_LEGACY(call) \
    do { \
        if (go_test_use_c_bridge) \
            return legacy_##call; \
    } while (0)
#else
#define GO_BRIDGE_LEGACY(call) ((void)0)
#endif

extern char *mori_go_bridge_receiver_type_name(CBMArena *arena, TSNode receiver, const char *source,
                                 int source_len);

char *cbm_go_receiver_type_name(CBMArena *arena, TSNode receiver, const char *source,
                                 int source_len) {
    GO_BRIDGE_LEGACY(cbm_go_receiver_type_name(arena, receiver, source, source_len));
    return mori_go_bridge_receiver_type_name(arena, receiver, source, source_len);
}

extern const char *mori_go_bridge_init_qn(CBMArena *arena, const char *base, const char *path, TSNode declaration,
                           const char *source, int source_len);

const char *cbm_go_init_qn(CBMArena *arena, const char *base, const char *path, TSNode declaration,
                           const char *source, int source_len) {
    GO_BRIDGE_LEGACY(cbm_go_init_qn(arena, base, path, declaration, source, source_len));
    return mori_go_bridge_init_qn(arena, base, path, declaration, source, source_len);
}

extern CBMGoResolveStatus mori_go_bridge_local(
    CBMArena *arena, CBMFileResult *result, const char *source, int source_len, TSNode root,
    const char *rel_path, const _Atomic int *cancelled);

CBMGoResolveStatus cbm_run_go_lsp_status(
    CBMArena *arena, CBMFileResult *result, const char *source, int source_len, TSNode root,
    const char *rel_path, const _Atomic int *cancelled) {
    GO_BRIDGE_LEGACY(cbm_run_go_lsp_status(arena, result, source, source_len, root, rel_path, cancelled));
    return mori_go_bridge_local(arena, result, source, source_len, root, rel_path, cancelled);
}

extern CBMGoResolveStatus mori_go_bridge_cross(
    CBMArena *arena, const char *source, int source_len, const char *module_qn,
    const char *rel_path, CBMLSPDef *defs, int def_count, const char **import_names,
    const char **import_qns, int import_count, TSTree *cached_tree, CBMResolvedCallArray *out,
    const _Atomic int *cancelled);

CBMGoResolveStatus cbm_run_go_lsp_cross_status(
    CBMArena *arena, const char *source, int source_len, const char *module_qn,
    const char *rel_path, CBMLSPDef *defs, int def_count, const char **import_names,
    const char **import_qns, int import_count, TSTree *cached_tree, CBMResolvedCallArray *out,
    const _Atomic int *cancelled) {
    GO_BRIDGE_LEGACY(cbm_run_go_lsp_cross_status(arena, source, source_len, module_qn, rel_path, defs, def_count, import_names,
        import_qns, import_count, cached_tree, out, cancelled));
    return mori_go_bridge_cross(arena, source, source_len, module_qn, rel_path, defs, def_count, import_names,
        import_qns, import_count, cached_tree, out, cancelled);
}

extern CBMTypeRegistry *mori_go_bridge_project_registry(CBMArena *arena, CBMLSPDef *defs, int def_count);

CBMTypeRegistry *cbm_go_build_cross_registry(CBMArena *arena, CBMLSPDef *defs, int def_count) {
    GO_BRIDGE_LEGACY(cbm_go_build_cross_registry(arena, defs, def_count));
    return mori_go_bridge_project_registry(arena, defs, def_count);
}

extern CBMGoResolveStatus mori_go_bridge_cross_with_registry(
    CBMArena *arena, const char *source, int source_len, const char *module_qn,
    const char *rel_path, CBMTypeRegistry *reg, const char **import_names,
    const char **import_qns, int import_count, TSTree *cached_tree,
    CBMResolvedCallArray *out, const _Atomic int *cancelled);

CBMGoResolveStatus cbm_run_go_lsp_cross_with_registry_status(
    CBMArena *arena, const char *source, int source_len, const char *module_qn,
    const char *rel_path, CBMTypeRegistry *reg, const char **import_names,
    const char **import_qns, int import_count, TSTree *cached_tree,
    CBMResolvedCallArray *out, const _Atomic int *cancelled) {
    GO_BRIDGE_LEGACY(cbm_run_go_lsp_cross_with_registry_status(arena, source, source_len, module_qn, rel_path, reg, import_names, import_qns,
        import_count, cached_tree, out, cancelled));
    return mori_go_bridge_cross_with_registry(arena, source, source_len, module_qn, rel_path, reg, import_names, import_qns,
        import_count, cached_tree, out, cancelled);
}

extern CBMGoResolveStatus mori_go_bridge_metadata(
    CBMFileResult *result, const CBMTypeRegistry *reg, const char **import_names,
    const char **import_qns, int import_count, const _Atomic int *cancelled);

CBMGoResolveStatus cbm_go_resolve_cross_metadata(
    CBMFileResult *result, const CBMTypeRegistry *reg, const char **import_names,
    const char **import_qns, int import_count, const _Atomic int *cancelled) {
    GO_BRIDGE_LEGACY(cbm_go_resolve_cross_metadata(result, reg, import_names, import_qns, import_count, cancelled));
    return mori_go_bridge_metadata(result, reg, import_names, import_qns, import_count, cancelled);
}

#undef GO_BRIDGE_LEGACY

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
