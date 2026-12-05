#include "rust_rustdoc.h"
#include "type_rep.h"

void cbm_rustdoc_register_type(CBMTypeRegistry *registry, CBMArena *arena,
                               const char *qn, const char *name, bool is_interface) {
    cbm_registry_add_type(registry, (CBMRegisteredType){
        .qualified_name = cbm_arena_strdup(arena, qn),
        .short_name = cbm_arena_strdup(arena, name),
        .is_interface = is_interface,
    });
}

void cbm_rustdoc_register_function(CBMTypeRegistry *registry, CBMArena *arena,
                                   const char *qn, const char *name, const CBMType *returns) {
    const CBMType *return_types[] = {returns, NULL};
    cbm_registry_add_func(registry, (CBMRegisteredFunc){
        .qualified_name = cbm_arena_strdup(arena, qn),
        .short_name = cbm_arena_strdup(arena, name),
        .signature = cbm_type_func(arena, NULL, NULL, return_types),
        .min_params = -1,
    });
}
