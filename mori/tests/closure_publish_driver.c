/* Link the closure driver without the native storage engine to test its handoff. */
#include <assert.h>
#include <stdbool.h>
#include <stdio.h>

enum scenario {
    SUCCESS,
    CANCEL_EARLY,
    BAD_MANIFEST,
    DISCOVERY_LIMIT,
    SURFACE_FAILURE,
    CANCEL_AFTER_SURFACES,
    INSTALL_FAILURE
};
struct ops {
    int force_full, abort, discover_limit, resource_limit;
    void (*before_manifest)(void);
    bool (*cancelled)(void *);
    bool (*settle)(const void *, const void *, int, void **, int *);
    bool (*replace_surfaces)(const void *, void *);
    bool (*refresh_project)(void *, void *, const char *);
    int (*install)(const void *, char *, const void *, int);
};

extern int mori_closure_publish(const void *, const struct ops *, void *, const char *,
                                const void *, int, void **, char **);
static enum scenario scenario;
static int manifest, open_store, built, replaced, refreshed, closed, installed, freed;
static char pending_stage[] = "staged";

int cbm_pipeline_build_fresh_semantic_manifest(void *p, const char *project, void **rows,
                                               int *count) {
    assert(p && project);
    built++;
    *rows = &manifest;
    *count = 1;
    return scenario == DISCOVERY_LIMIT ? 1 : 0;
}

static bool settle(const void *run, const void *old, int old_count, void **fresh,
                   int *fresh_count) {
    assert(run && old == *fresh && old_count == 1 && *fresh_count == 1);
    return scenario != BAD_MANIFEST;
}

void cbm_pipeline_free_semantic_manifest(void *rows, int count) {
    assert(rows == &manifest && count == 1);
    freed++;
}

void cbm_store_close(void *store) {
    assert(store == &open_store && refreshed == 1 && closed == 0);
    closed++;
}

void cbm_log(int level, const char *event, ...) {
    assert(level == 2 && event);
}

static bool cancelled(void *p) {
    assert(p);
    return scenario == CANCEL_EARLY || (scenario == CANCEL_AFTER_SURFACES && replaced);
}

static bool replace(const void *run, void *s) {
    assert(run && s == &open_store && built == 1 && freed == 0);
    replaced++;
    return scenario != SURFACE_FAILURE;
}

static bool refresh(void *p, void *s, const char *project) {
    assert(p && project && s == &open_store && replaced == 1);
    refreshed++;
    return true;
}

static int install(const void *run, char *path, const void *rows, int count) {
    assert(run && path == pending_stage && rows == &manifest && count == 1 && closed == 1 &&
           !freed);
    installed++;
    return scenario == INSTALL_FAILURE ? -3 : 0;
}

int main(void) {
    const struct ops ops = {
        .force_full = -4,
        .abort = -2,
        .discover_limit = 1,
        .resource_limit = -6,
        .cancelled = cancelled,
        .settle = settle,
        .replace_surfaces = replace,
        .refresh_project = refresh,
        .install = install,
    };
    const int expected[] = {0, -2, -2, -6, -4, -2, -3};
    for (scenario = SUCCESS; scenario <= INSTALL_FAILURE; scenario++) {
        built = replaced = refreshed = closed = installed = freed = 0;
        void *store = &open_store;
        char *stage = pending_stage;
        int rc =
            mori_closure_publish(&manifest, &ops, &open_store, "p", &manifest, 1, &store, &stage);
        bool handoff = scenario == SUCCESS || scenario == INSTALL_FAILURE;
        assert(rc == expected[scenario]);
        assert(built == freed && built == (scenario != CANCEL_EARLY));
        assert(closed == handoff && installed == handoff);
        assert(refreshed == handoff);
        assert(replaced ==
               (handoff || scenario == SURFACE_FAILURE || scenario == CANCEL_AFTER_SURFACES));
        assert(store == (handoff ? NULL : &open_store) &&
               stage == (handoff ? NULL : pending_stage));
    }
    puts("Passed 7 standalone closure handoff cases, including cancellation and failed install.");
}
