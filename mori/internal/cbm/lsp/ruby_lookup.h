#ifndef CBM_LSP_RUBY_LOOKUP_H
#define CBM_LSP_RUBY_LOOKUP_H

#include "type_registry.h"

typedef struct RubyAncestry RubyAncestry;

typedef enum {
    RUBY_LOOKUP_RECEIVER,
    RUBY_LOOKUP_SELF,
    RUBY_LOOKUP_SUPER,
} RubySearch;

typedef struct {
    const CBMRegisteredFunc *target;
    bool blocked;
    uint64_t steps;
} RubyMethodResult;

typedef const char *(*RubyTypeLookup)(const void *registry, const char *path);
typedef const CBMRegisteredFunc *(*RubyMethodLookup)(const void *registry, const char *receiver,
                                                     const char *name);

RubyAncestry *mori_ruby_ancestry_new(void);
void mori_ruby_ancestry_free(RubyAncestry *ancestry);
void mori_ruby_ancestry_declare(RubyAncestry *ancestry, const char *qn, const char *nesting,
                                const char *path, const char *parent);
void mori_ruby_ancestry_finalize(RubyAncestry *ancestry, const void *registry,
                                 RubyTypeLookup lookup);
/* Borrowed from ancestry. Copy to the file arena before retaining in an emitted row. */
const char *mori_ruby_ancestry_constant(const RubyAncestry *ancestry, const char *nesting,
                                        const char *path);
RubyMethodResult mori_ruby_ancestry_lookup(const RubyAncestry *ancestry, const void *registry,
                                           RubyMethodLookup lookup, const char *qn,
                                           const char *name, bool singleton, int search,
                                           uint32_t max_depth);

#endif
