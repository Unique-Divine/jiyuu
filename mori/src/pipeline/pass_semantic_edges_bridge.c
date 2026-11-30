#include "pipeline/pipeline_internal.h"
#include "pipeline/worker_pool.h"
#include "foundation/compat.h"
#include "foundation/mem.h"
#include "foundation/mem_core.h"
#include "foundation/platform.h"
#include "foundation/profile.h"
#include "semantic/semantic.h"

#define XXH_INLINE_ALL
#include "xxhash/xxhash.h"

#include <stdio.h>
#include <stdlib.h>

extern void mori_semantic_edges(cbm_gbuf_t *graph, cbm_pipeline_t *pipeline, bool doc_only,
                                int workers);

#ifdef CBM_ENABLE_TEST_SEAMS
static CBM_TLS bool semantic_reference_for_test;

void cbm_pipeline_semantic_reference_for_test(bool enabled) {
    semantic_reference_for_test = enabled;
}
#endif

int cbm_pipeline_pass_semantic_edges(cbm_pipeline_ctx_t *ctx) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (semantic_reference_for_test) {
        return cbm_pipeline_pass_semantic_edges_c(ctx);
    }
#endif
    mori_semantic_edges(ctx->gbuf, ctx->pipeline, ctx->mode == CBM_MODE_FAST,
                         cbm_default_worker_count(false));
    return 0;
}

void cbm_semantic_run_workers(int count, cbm_parallel_fn run, void *data) {
    cbm_parallel_for_opts_t opts = {.max_workers = count, .force_pthreads = false};
    cbm_parallel_for(count, run, data, opts);
}

uint64_t cbm_semantic_seed(uint32_t value, uint64_t seed) {
    return XXH3_64bits_withSeed(&value, sizeof(value), seed);
}

void *cbm_semantic_alloc(size_t bytes) {
    return cbm_alloc(CBM_MEM_CLASS_SEMANTIC, bytes);
}

void cbm_semantic_free(void *value) {
    cbm_free(CBM_MEM_CLASS_SEMANTIC, value);
}

void *cbm_semantic_doc_rows_alloc(size_t count) {
    return cbm_calloc(CBM_MEM_CLASS_STORE, count * sizeof(cbm_doc_candidate_t));
}

char *cbm_semantic_doc_strdup(const char *value) {
    return cbm_mem_strdup(CBM_MEM_CLASS_STORE, value);
}

size_t cbm_semantic_mem_mb(bool peak) {
    size_t bytes = peak ? cbm_mem_class_peak_bytes(CBM_MEM_CLASS_SEMANTIC)
                        : cbm_mem_class_live_bytes(CBM_MEM_CLASS_SEMANTIC);
    return bytes / (1024 * 1024);
}

/* Keep the stored decimal and the parse used for calibration on the C runtime. */
void cbm_semantic_edge_properties(float score, bool same_file, char *out, size_t capacity) {
    char score_text[CBM_SZ_32];
    snprintf(score_text, sizeof(score_text), "%.3f", (double)score);
    snprintf(out, capacity, "{\"score\":%s,\"same_file\":%s,\"p\":%.2f}", score_text,
             same_file ? "true" : "false", (double)cbm_sem_calibrated_p(strtof(score_text, NULL)));
}

/* Keep struct timespec on the C side of the platform ABI. */
uint64_t cbm_semantic_profile_start(void) {
    if (!cbm_profile_active) {
        return 0;
    }
    struct timespec ts;
    cbm_profile_now(&ts);
    return (uint64_t)ts.tv_sec * 1000000000 + (uint64_t)ts.tv_nsec;
}

void cbm_semantic_profile_end(const char *phase, uint64_t tick, long count) {
    if (tick != 0) {
        struct timespec ts = {.tv_sec = (time_t)(tick / 1000000000),
                              .tv_nsec = (long)(tick % 1000000000)};
        cbm_profile_log_elapsed("semantic_edges", phase, &ts, count);
    }
}

/* Match the native compiler's float contraction on each architecture. */
float cbm_semantic_dense_dot(const float *a, const float *b, size_t count) {
    float dot = 0.0F;
    for (size_t i = 0; i < count; i++) {
        dot += a[i] * b[i];
    }
    return dot;
}

float cbm_semantic_section_dot(const float *weights, const int *marks, int stamp,
                               const int *indices, const float *terms, int count, int *shared) {
    float dot = 0.0F;
    *shared = 0;
    for (int i = 0; i < count; i++) {
        int term = indices[i];
        if (marks[term] == stamp) {
            dot += weights[term] * terms[i];
            (*shared)++;
        }
    }
    return dot;
}
