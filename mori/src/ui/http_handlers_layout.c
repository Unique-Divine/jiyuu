/* http_handlers_layout.c: GET /api/layout for the graph UI. */
#include "ui/http_server_internal.h"
#include "ui/http_query.h"
#include "ui/layout3d.h"
#include "foundation/mem_core.h"
#include "foundation/platform.h"
#include "pipeline/pass_cross_repo.h"

#include <sqlite3/sqlite3.h>
#include <yyjson/yyjson.h>

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* ── Handle GET /api/layout ───────────────────────────────────── */

/* Find distinct target_project values from CROSS_* edges in a store.
 * Writes up to max_out project names (heap-allocated). Returns count. */
static int find_cross_repo_targets(cbm_store_t *store, const char *project, char **out,
                                   int max_out) {
    struct sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return 0;
    }
    sqlite3_stmt *s = NULL;
    if (sqlite3_prepare_v2(
            db,
            "SELECT DISTINCT json_extract(properties, '$.target_project') FROM edges "
            "WHERE project = ?1 AND type LIKE 'CROSS_%' "
            "AND json_extract(properties, '$.target_project') IS NOT NULL",
            -1, &s, NULL) != SQLITE_OK) {
        return 0;
    }
    sqlite3_bind_text(s, 1, project, -1, SQLITE_STATIC);
    int count = 0;
    while (sqlite3_step(s) == SQLITE_ROW && count < max_out) {
        const char *tp = (const char *)sqlite3_column_text(s, 0);
        if (tp && tp[0]) {
            size_t len = strlen(tp);
            out[count] = malloc(len + 1);
            memcpy(out[count], tp, len + 1);
            count++;
        }
    }
    sqlite3_finalize(s);
    return count;
}

enum { LAYOUT_MAX_LINKED = 16 };
#define LAYOUT_GALAXY_SPACING 600.0
#define LAYOUT_GALAXY_PAD 400.0

/* Bounding-radius of a layout result: max distance from origin across all
 * nodes. Used to size galaxy spacing so satellites don't overlap the primary
 * cluster. Layouts with a 1000-node cluster have radius ~1500; the previous
 * fixed 600 spacing buried satellites inside the primary mass. */
static double layout_radius(const cbm_layout_result_t *r) {
    if (!r || r->node_count == 0)
        return 0.0;
    double max_r2 = 0.0;
    for (int i = 0; i < r->node_count; i++) {
        double x = (double)r->nodes[i].x;
        double y = (double)r->nodes[i].y;
        double z = (double)r->nodes[i].z;
        if (!isfinite(x) || !isfinite(y) || !isfinite(z))
            continue;
        double r2 = x * x + y * y + z * z;
        if (r2 > max_r2)
            max_r2 = r2;
    }
    return sqrt(max_r2);
}

/* Attach the missed-graph skeleton (#963) to the primary layout doc as
 *   "missed_graph": {"nodes":[...], "edges":[...], "offset":{x,y,z}}
 * — the file structure of files the indexer could not fully cover, laid out
 * as a satellite cluster beside the code galaxy (the UI renders it as a white
 * skeleton; clicking it re-centers the camera there). The offset sits on the
 * -Y side: linked-project satellites spread counter-clockwise from +X, so
 * this slot collides last. Returns true when a non-empty skeleton was
 * attached; no-op when the project has no missed files. */
static bool attach_missed_graph(yyjson_mut_doc *mdoc, yyjson_mut_val *mroot, cbm_store_t *store,
                                const char *project, double primary_radius) {
    char covproj[512];
    cbm_store_coverage_shadow_project(covproj, sizeof(covproj), project);
    cbm_layout_result_t *ml = cbm_layout_compute(store, covproj, CBM_LAYOUT_OVERVIEW, NULL, 0, 0);
    if (!ml) {
        return false;
    }
    if (ml->node_count == 0) {
        cbm_layout_free(ml);
        return false;
    }
    double miss_radius = layout_radius(ml);
    char *mjson = cbm_layout_to_json(ml);
    cbm_layout_free(ml);
    if (!mjson) {
        return false;
    }
    yyjson_doc *mldoc = yyjson_read(mjson, strlen(mjson), 0);
    cbm_layout_free_json(mjson);
    if (!mldoc) {
        return false;
    }
    yyjson_mut_val *entry = yyjson_mut_obj(mdoc);
    yyjson_val *mlroot = yyjson_doc_get_root(mldoc);
    yyjson_val *mn = yyjson_obj_get(mlroot, "nodes");
    yyjson_val *me = yyjson_obj_get(mlroot, "edges");
    if (mn) {
        yyjson_mut_obj_add_val(mdoc, entry, "nodes", yyjson_val_mut_copy(mdoc, mn));
    }
    if (me) {
        yyjson_mut_obj_add_val(mdoc, entry, "edges", yyjson_val_mut_copy(mdoc, me));
    }
    yyjson_doc_free(mldoc);

    double dist = primary_radius + miss_radius + LAYOUT_GALAXY_PAD;
    if (dist < LAYOUT_GALAXY_SPACING) {
        dist = LAYOUT_GALAXY_SPACING;
    }
    yyjson_mut_val *offset = yyjson_mut_obj(mdoc);
    yyjson_mut_obj_add_real(mdoc, offset, "x", 0.0);
    yyjson_mut_obj_add_real(mdoc, offset, "y", -dist);
    yyjson_mut_obj_add_real(mdoc, offset, "z", 0.0);
    yyjson_mut_obj_add_val(mdoc, entry, "offset", offset);

    yyjson_mut_obj_add_val(mdoc, mroot, "missed_graph", entry);
    return true;
}

void handle_layout(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    char max_str[32] = {0};
    char graph_str[32] = {0};

    if (!cbm_ui_http_query_param(req->query, "project", project, (int)sizeof(project)) ||
        project[0] == '\0') {
        replyf(c, 400, c->cors_json, "{\"error\":\"missing project parameter\"}");
        return;
    }

    int max_nodes = 0; /* 0 → layout default budget */
    if (cbm_ui_http_query_param(req->query, "max_nodes", max_str, (int)sizeof(max_str))) {
        int v = atoi(max_str);
        if (v > 0)
            max_nodes = v;
    }

    /* graph=missed (#963): lay out the derived miss graph (shadow project
     * "<name>::missed" inside the SAME db file) instead of the code graph —
     * only files the indexer could not fully cover, as their file structure.
     * The db file still resolves from the validated base project name. */
    bool missed_graph = false;
    if (cbm_ui_http_query_param(req->query, "graph", graph_str, (int)sizeof(graph_str))) {
        missed_graph = strcmp(graph_str, "missed") == 0;
    }
    char scoped_project[320];
    if (missed_graph) {
        cbm_store_coverage_shadow_project(scoped_project, sizeof(scoped_project), project);
    } else {
        snprintf(scoped_project, sizeof(scoped_project), "%s", project);
    }

    char db_path[1024];
    db_path_for_project(project, db_path, sizeof(db_path));

    if (!cbm_file_exists(db_path)) {
        replyf(c, 404, c->cors_json, "{\"error\":\"project not found\"}");
        return;
    }

    cbm_store_t *store = cbm_store_open_path_query(db_path);
    if (!store) {
        replyf(c, 500, c->cors_json, "{\"error\":\"cannot open store\"}");
        return;
    }

    /* level=regions (CBM Atlas): the coarsest level of detail — one body per
     * region instead of one per node. Regions do not mix with the missed
     * skeleton or cross-repo satellites; the client asks for those at finer
     * levels. */
    char level_str[32] = {0};
    if (cbm_ui_http_query_param(req->query, "level", level_str, (int)sizeof(level_str)) &&
        strcmp(level_str, "regions") == 0 && !missed_graph) {
        char *regions_json = cbm_layout_regions_json(store, scoped_project);
        cbm_store_close(store);
        if (!regions_json) {
            replyf(c, 500, c->cors_json, "{\"error\":\"region computation failed\"}");
            return;
        }
        replyf(c, 200, c->cors_json, "%s", regions_json);
        cbm_free(CBM_MEM_CLASS_OTHER, regions_json);
        return;
    }

    /* scope=region:<id> — full-detail layout of one region's files only. */
    char scope_str[64] = {0};
    int scope_region = -1;
    if (cbm_ui_http_query_param(req->query, "scope", scope_str, (int)sizeof(scope_str)) &&
        strncmp(scope_str, "region:", 7) == 0) {
        scope_region = atoi(scope_str + 7);
        if (scope_region < 0) {
            cbm_store_close(store);
            replyf(c, 400, c->cors_json, "{\"error\":\"invalid scope\"}");
            return;
        }
    }
    if (scope_region >= 0 && !missed_graph) {
        cbm_layout_result_t *scoped =
            cbm_layout_compute_region(store, scoped_project, scope_region, max_nodes);
        cbm_store_close(store);
        if (!scoped) {
            replyf(c, 404, c->cors_json, "{\"error\":\"unknown region\"}");
            return;
        }
        char *scoped_json = cbm_layout_to_json(scoped);
        cbm_layout_free(scoped);
        if (!scoped_json) {
            replyf(c, 500, c->cors_json, "{\"error\":\"JSON serialization failed\"}");
            return;
        }
        replyf(c, 200, c->cors_json, "%s", scoped_json);
        cbm_layout_free_json(scoped_json);
        return;
    }

    cbm_layout_result_t *layout =
        cbm_layout_compute(store, scoped_project, CBM_LAYOUT_OVERVIEW, NULL, 0, max_nodes);

    /* Find linked projects from CROSS_* edges. Keep `store` open through the
     * linked-projects loop below so we can resolve target Route QNs against
     * the linked stores when populating cross_edges. */
    char *linked[LAYOUT_MAX_LINKED];
    int linked_count = find_cross_repo_targets(store, project, linked, LAYOUT_MAX_LINKED);

    if (!layout) {
        cbm_store_close(store);
        replyf(c, 500, c->cors_json, "{\"error\":\"layout computation failed\"}");
        return;
    }

    /* Capture primary cluster radius before freeing the layout. */
    double primary_radius = layout_radius(layout);

    /* Build JSON: primary layout + linked_projects */
    char *primary_json = cbm_layout_to_json(layout);
    cbm_layout_free(layout);
    if (!primary_json) {
        cbm_store_close(store);
        replyf(c, 500, c->cors_json, "{\"error\":\"JSON serialization failed\"}");
        return;
    }

    /* Fast path: no satellites to attach. The missed skeleton only decorates
     * the CODE graph — a graph=missed request already IS the miss graph. */
    if (linked_count == 0 && missed_graph) {
        cbm_store_close(store);
        replyf(c, 200, c->cors_json, "%s", primary_json);
        cbm_layout_free_json(primary_json);
        return;
    }

    /* Parse primary JSON and append missed_graph + linked_projects */
    yyjson_doc *pdoc = yyjson_read(primary_json, strlen(primary_json), 0);
    cbm_layout_free_json(primary_json);
    if (!pdoc) {
        cbm_store_close(store);
        replyf(c, 500, c->cors_json, "{\"error\":\"JSON parse failed\"}");
        return;
    }

    yyjson_mut_doc *mdoc = yyjson_doc_mut_copy(pdoc, NULL);
    yyjson_doc_free(pdoc);
    yyjson_mut_val *mroot = yyjson_mut_doc_get_root(mdoc);

    if (!missed_graph) {
        (void)attach_missed_graph(mdoc, mroot, store, project, primary_radius);
    }

    yyjson_mut_val *lp_arr = yyjson_mut_arr(mdoc);

    for (int li = 0; li < linked_count; li++) {
        char lp_path[1024];
        db_path_for_project(linked[li], lp_path, sizeof(lp_path));
        if (!cbm_file_exists(lp_path)) {
            free(linked[li]);
            continue;
        }

        cbm_store_t *lp_store = cbm_store_open_path_query(lp_path);
        if (!lp_store) {
            free(linked[li]);
            continue;
        }

        /* Keep lp_store open through cross_edges resolution below. */
        cbm_layout_result_t *lp_layout =
            cbm_layout_compute(lp_store, linked[li], CBM_LAYOUT_OVERVIEW, NULL, 0, max_nodes);

        if (!lp_layout) {
            cbm_store_close(lp_store);
            free(linked[li]);
            continue;
        }

        double sat_radius = layout_radius(lp_layout);
        char *lp_json = cbm_layout_to_json(lp_layout);
        cbm_layout_free(lp_layout);
        if (!lp_json) {
            cbm_store_close(lp_store);
            free(linked[li]);
            continue;
        }

        /* Parse linked project layout */
        yyjson_doc *lpdoc = yyjson_read(lp_json, strlen(lp_json), 0);
        cbm_layout_free_json(lp_json);
        if (!lpdoc) {
            cbm_store_close(lp_store);
            free(linked[li]);
            continue;
        }

        yyjson_mut_doc *lm = yyjson_doc_mut_copy(lpdoc, NULL);
        yyjson_doc_free(lpdoc);
        yyjson_mut_val *lmroot = yyjson_mut_doc_get_root(lm);

        /* Build linked project entry */
        yyjson_mut_val *entry = yyjson_mut_obj(mdoc);
        yyjson_mut_obj_add_strcpy(mdoc, entry, "project", linked[li]);

        /* Copy nodes and edges from linked layout */
        yyjson_mut_val *ln = yyjson_mut_obj_get(lmroot, "nodes");
        yyjson_mut_val *le = yyjson_mut_obj_get(lmroot, "edges");
        if (ln) {
            yyjson_mut_obj_add_val(mdoc, entry, "nodes", yyjson_mut_val_mut_copy(mdoc, ln));
        }
        if (le) {
            yyjson_mut_obj_add_val(mdoc, entry, "edges", yyjson_mut_val_mut_copy(mdoc, le));
        }

        /* Compute galaxy offset: evenly spaced around primary, far enough out
         * that the primary cluster (radius primary_radius) and the satellite
         * cluster (radius sat_radius) don't overlap. Bounded below by
         * LAYOUT_GALAXY_SPACING for trivially small projects. */
        double angle = (2.0 * 3.14159265358979) * (double)li / (double)linked_count;
        double dist = primary_radius + sat_radius + LAYOUT_GALAXY_PAD;
        if (dist < LAYOUT_GALAXY_SPACING) {
            dist = LAYOUT_GALAXY_SPACING;
        }
        yyjson_mut_val *offset = yyjson_mut_obj(mdoc);
        yyjson_mut_obj_add_real(mdoc, offset, "x", cos(angle) * dist);
        yyjson_mut_obj_add_real(mdoc, offset, "y", sin(angle) * dist);
        yyjson_mut_obj_add_real(mdoc, offset, "z", 0.0);
        yyjson_mut_obj_add_val(mdoc, entry, "offset", offset);

        /* Populate cross_edges connecting primary→this linked galaxy. Each
         * entry: {source: <primary node id>, target: <linked node id>, type}.
         *
         * A CROSS_* edge in the source store points caller_id → local_route_id
         * (a Route node in the source store). The Route's qualified_name is
         * canonical and the same Route exists in the linked store too — that's
         * the cross-repo matching contract. Join edges → nodes in source to
         * pull the QN, then look it up in the linked store. */
        yyjson_mut_val *cross_arr = yyjson_mut_arr(mdoc);
        struct sqlite3 *src_db = cbm_store_get_db(store);
        struct sqlite3 *lp_db = cbm_store_get_db(lp_store);
        if (src_db && lp_db) {
            sqlite3_stmt *eq = NULL;
            if (sqlite3_prepare_v2(src_db,
                                   "SELECT e.source_id, e.type, n.qualified_name "
                                   "FROM edges e JOIN nodes n "
                                   "  ON n.id = e.target_id AND n.project = e.project "
                                   "WHERE e.project = ?1 AND e.type LIKE 'CROSS_%' "
                                   "  AND json_extract(e.properties, '$.target_project') = ?2 "
                                   "  AND n.qualified_name IS NOT NULL",
                                   -1, &eq, NULL) == SQLITE_OK) {
                sqlite3_bind_text(eq, 1, project, -1, SQLITE_STATIC);
                sqlite3_bind_text(eq, 2, linked[li], -1, SQLITE_STATIC);

                sqlite3_stmt *lookup = NULL;
                sqlite3_prepare_v2(lp_db, "SELECT id FROM nodes WHERE qualified_name = ?1 LIMIT 1",
                                   -1, &lookup, NULL);

                while (sqlite3_step(eq) == SQLITE_ROW) {
                    int64_t src_id = sqlite3_column_int64(eq, 0);
                    const char *etype = (const char *)sqlite3_column_text(eq, 1);
                    const char *qn = (const char *)sqlite3_column_text(eq, 2);
                    if (!qn || !etype || !lookup) {
                        continue;
                    }
                    sqlite3_reset(lookup);
                    sqlite3_clear_bindings(lookup);
                    sqlite3_bind_text(lookup, 1, qn, -1, SQLITE_STATIC);
                    if (sqlite3_step(lookup) != SQLITE_ROW) {
                        continue;
                    }
                    int64_t tgt_id = sqlite3_column_int64(lookup, 0);
                    yyjson_mut_val *ce = yyjson_mut_obj(mdoc);
                    yyjson_mut_obj_add_int(mdoc, ce, "source", src_id);
                    yyjson_mut_obj_add_int(mdoc, ce, "target", tgt_id);
                    yyjson_mut_obj_add_strcpy(mdoc, ce, "type", etype);
                    yyjson_mut_arr_append(cross_arr, ce);
                }
                if (lookup)
                    sqlite3_finalize(lookup);
                sqlite3_finalize(eq);
            }
        }
        yyjson_mut_obj_add_val(mdoc, entry, "cross_edges", cross_arr);

        cbm_store_close(lp_store);
        yyjson_mut_arr_append(lp_arr, entry);
        yyjson_mut_doc_free(lm);
        free(linked[li]);
    }

    /* Next to linked_projects: an empty list alone cannot tell "never linked"
     * from "linked, nothing matched". */
    (void)cbm_cross_repo_add_status_json(mdoc, mroot, store, project);
    cbm_store_close(store);
    yyjson_mut_obj_add_val(mdoc, mroot, "linked_projects", lp_arr);

    size_t len = 0;
    char *final_json = yyjson_mut_write(mdoc, 0, &len);
    yyjson_mut_doc_free(mdoc);

    if (final_json) {
        replyf(c, 200, c->cors_json, "%s", final_json);
        free(final_json);
    } else {
        replyf(c, 500, c->cors_json, "{\"error\":\"JSON write failed\"}");
    }
}
