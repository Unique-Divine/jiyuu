#ifndef CBM_SEMANTIC_ADMISSION_H
#define CBM_SEMANTIC_ADMISSION_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Shared with semantic_admission.rs. */
typedef struct {
    int64_t source_id;
    int64_t target_id;
    float score;
    bool same_file;
    bool below; /* recorded for pair signals only */
    int i;
    int j;
    int c; /* candidate rank for function i */
} cbm_semantic_pair_t;

_Static_assert(sizeof(cbm_semantic_pair_t) == 40 &&
                   offsetof(cbm_semantic_pair_t, source_id) == 0 &&
                   offsetof(cbm_semantic_pair_t, target_id) == 8 &&
                   offsetof(cbm_semantic_pair_t, score) == 16 &&
                   offsetof(cbm_semantic_pair_t, same_file) == 20 &&
                   offsetof(cbm_semantic_pair_t, below) == 21 &&
                   offsetof(cbm_semantic_pair_t, i) == 24 &&
                   offsetof(cbm_semantic_pair_t, j) == 28 &&
                   offsetof(cbm_semantic_pair_t, c) == 32,
               "Rust semantic pair ABI");

/* Pairs are in canonical (i, c) order. counts has one slot per function.
 * order is scratch for n indices. admitted is written in canonical order. */
void mori_semantic_admit_best_first(const cbm_semantic_pair_t *pairs, int n, int max_edges,
                                   int *counts, int func_count, int *order, bool *admitted);

#endif
