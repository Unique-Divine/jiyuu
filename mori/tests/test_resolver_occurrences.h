#ifndef TEST_RESOLVER_OCCURRENCES_H
#define TEST_RESOLVER_OCCURRENCES_H

#include "test_framework.h"
#include "cbm.h"
#include "../src/foundation/compat_fs.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Read a resolver fixture relative to the mori/ directory the runner uses. */
static inline char *read_resolver_fixture(const char *path) {
    FILE *f = cbm_fopen(path, "rb");
    if (!f)
        return NULL;
    char *buf = NULL;
    long len = -1;
    if (fseek(f, 0, SEEK_END) == 0)
        len = ftell(f);
    if (len >= 0 && fseek(f, 0, SEEK_SET) == 0)
        buf = malloc((size_t)len + 1);
    if (buf && fread(buf, 1, (size_t)len, f) == (size_t)len) {
        buf[len] = '\0';
    } else {
        free(buf);
        buf = NULL;
    }
    fclose(f);
    return buf;
}

static inline bool resolver_fixture_call_matches(const CBMResolvedCall *call, const char *caller,
                                                 const char *callee) {
    return call->kind == CBM_RESOLVED_INVOCATION && call->caller_qn && call->callee_qn &&
           strcmp(call->caller_qn, caller) == 0 && strcmp(call->callee_qn, callee) == 0;
}

/* The graph combines repeated calls into a single edge. Check the native row
 * for each byte range in the same fixture table before that collapse. */
static inline int assert_resolver_fixture_occurrences(CBMLanguage language, const char *suffix) {
    char *table = read_resolver_fixture("tests/fixtures/resolver/expected.tsv");
    ASSERT_NOT_NULL(table);
    int rows = 0;
    size_t suffix_len = strlen(suffix);
    char *save_row = NULL;
    for (char *row = strtok_r(table, "\n", &save_row); row; row = strtok_r(NULL, "\n", &save_row)) {
        if (row[0] == '#')
            continue;
        char *col[7] = {0};
        int n = 0;
        for (char *field = row; n < 7;) {
            col[n++] = field;
            char *tab = strchr(field, '\t');
            if (!tab)
                break;
            *tab = '\0';
            field = tab + 1;
        }
        size_t path_len = strlen(col[0]);
        if (path_len < suffix_len || strcmp(col[0] + path_len - suffix_len, suffix) != 0)
            continue;
        ASSERT_EQ(n, 7);
        rows++;

        char path[256];
        snprintf(path, sizeof(path), "tests/fixtures/resolver/%s", col[0]);
        char *source = read_resolver_fixture(path);
        ASSERT_NOT_NULL(source);
        char module[128];
        snprintf(module, sizeof(module), "test.%.*s.main", (int)strcspn(col[0], "/"), col[0]);
        char caller[256];
        char callee[256];
        snprintf(caller, sizeof(caller), "%s.%s", module, col[1]);
        snprintf(callee, sizeof(callee), "%s.%s", module, col[2]);

        CBMFileResult *result =
            cbm_extract_file(source, (int)strlen(source), language, "test", col[0], 0, NULL, NULL);
        ASSERT_NOT_NULL(result);
        ASSERT_FALSE(result->lsp_skipped);

        int spans = 0;
        int matched_spans = 0;
        char *save_span = NULL;
        for (char *span = strtok_r(col[4], ",", &save_span); span;
             span = strtok_r(NULL, ",", &save_span)) {
            unsigned start = 0;
            unsigned end = 0;
            ASSERT_EQ(sscanf(span, "%u:%u", &start, &end), 2);
            int matches = 0;
            for (int i = 0; i < result->resolved_calls.count; i++) {
                const CBMResolvedCall *call = &result->resolved_calls.items[i];
                if (call->source_origin == CBM_SOURCE_ORIGIN_RAW && call->site_start_byte == start &&
                    call->site_end_byte == end && resolver_fixture_call_matches(call, caller, callee))
                    matches++;
            }
            spans++;
            if (matches == 1)
                matched_spans++;
            else
                printf("  %s: %d rows for %s -> %s at %s\n", col[0], matches, caller, callee, span);
        }

        int emitted = 0;
        for (int i = 0; i < result->resolved_calls.count; i++) {
            if (resolver_fixture_call_matches(&result->resolved_calls.items[i], caller, callee))
                emitted++;
        }
        cbm_free_result(result);
        free(source);
        ASSERT_GT(spans, 0);
        ASSERT_EQ(matched_spans, spans);
        ASSERT_EQ(emitted, spans);
    }
    free(table);
    ASSERT_GT(rows, 0);
    return 0;
}

#endif
