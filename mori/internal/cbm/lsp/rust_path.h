#ifndef CBM_LSP_RUST_PATH_H
#define CBM_LSP_RUST_PATH_H

#include "rust_lsp.h"

/* The Rust Lookups struct in rust_path.rs mirrors this callback table. */
typedef struct {
    const char *(*use_alias)(RustLSPContext *, const char *);
    bool (*declared_module)(RustLSPContext *, const char *);
    bool (*registered_type)(RustLSPContext *, const char *);
} RustPathLookups;

void *cbm_rust_path_arena_alloc(CBMArena *arena, size_t bytes);
const char *cbm_rust_path_resolve(CBMArena *arena, RustLSPContext *ctx,
                                  const RustPathLookups *lookups, const char *path,
                                  const char *module, const char *self_type, bool type_path);
const char *cbm_rust_path_normalize(CBMArena *arena, const char *path);
const char *cbm_rust_path_leaf(const char *path);
const char *cbm_rust_path_prelude(const char *name);
void cbm_rust_path_strip_turbofish(char *path);
void cbm_rust_path_strip_impl_args(char *path);

#endif
