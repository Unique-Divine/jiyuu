#ifndef CBM_GRAPHQL_EXTRACT_H
#define CBM_GRAPHQL_EXTRACT_H

#include "arena.h"
#include <stdbool.h>
#include <stdint.h>
#include <tree_sitter/api.h>

typedef struct {
    uint32_t start;
    uint32_t end;
    bool present;
} cbm_graphql_span_t;

typedef struct {
    cbm_graphql_span_t name;
    cbm_graphql_span_t type;
} cbm_graphql_field_spans_t;

/* The Rust extractor borrows the native tree. A missing child has present=false. */
cbm_graphql_field_spans_t mori_graphql_extract_field_spans(TSNode node);
/* A non-NULL valid reports whether every quoted-string escape is legal GraphQL. */
const char *mori_graphql_mask_string_escapes(CBMArena *arena, const char *source, int len,
                                             bool *valid);
bool mori_graphql_decode_rust_string(char *buffer, size_t len);

typedef void (*cbm_graphql_schema_emit_t)(void *, bool, cbm_graphql_field_spans_t);

/* Emit schema roots in source order. A schema definition sets the boolean
 * without emitting a root. The context and tree are valid only for this call. */
void cbm_graphql_set_schema_extractor(
    void (*extract)(TSNode, cbm_graphql_schema_emit_t, void *));

#endif
