/* http_handlers_logs.c: Log, agent activity and settings routes for the graph UI. */
#include "ui/http_server_internal.h"
#include "ui/activity.h"
#include "ui/http_query.h"
#include "cli/cli.h"
#include "cli/runtime_settings.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/mem_core.h"
#include "foundation/platform.h"
#include "foundation/str_util.h"

#include <sqlite3/sqlite3.h>
#include <yyjson/yyjson.h>

#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifndef CBM_VERSION
#define CBM_VERSION "dev"
#endif

static const char *detect_ui_lang(const char *accept_language) {
    if (accept_language && (strstr(accept_language, "zh-CN") || strstr(accept_language, "zh"))) {
        return "zh";
    }
    return "en";
}

void handle_ui_config(ui_response_t *c, const cbm_http_req_t *req) {
    const char *lang = NULL;
    char cache_dir[1024];
    snprintf(cache_dir, sizeof(cache_dir), "%s", cbm_resolve_cache_dir());
    cbm_config_t *cfg = cbm_config_open(cache_dir);
    if (cfg) {
        const char *pinned = cbm_config_get(cfg, CBM_CONFIG_UI_LANG, "auto");
        if (strcmp(pinned, "zh") == 0 || strcmp(pinned, "en") == 0) {
            lang = pinned;
        }
    }

    char lang_buf[8];
    snprintf(lang_buf, sizeof(lang_buf), "%s", lang ? lang : detect_ui_lang(req->accept_language));
    if (cfg) {
        cbm_config_close(cfg);
    }
    /* upstream_issues_url: where the missed-coverage callout (#963) sends
     * edge-case reports. Served from the backend on purpose — the UI security
     * audit forbids hardcoded external URLs in graph-ui source (external
     * targets must come from an auditable backend response, same pattern as
     * the /api/repo-info deep-links). */
    replyf(c, 200, c->cors_json,
           "{\"lang\":\"%s\",\"version\":\"%s\",\"upstream_issues_url\":\"%s\"}", lang_buf,
           CBM_VERSION, "https://github.com/Unique-Divine/jiyuu/issues/new");
}

/* ── Log ring buffer ──────────────────────────────────────────── */

#define LOG_RING_SIZE 500
#define LOG_LINE_MAX 512

static char g_log_ring[LOG_RING_SIZE][LOG_LINE_MAX];
static int g_log_head = 0;
static int g_log_count = 0;
static cbm_mutex_t g_log_mutex;
static sqlite3 *g_activity_db;
static char g_activity_path[CBM_SZ_2K];
static cbm_mutex_t g_ui_log_mutex; /* the frontend log file, further down */

enum { CBM_LOG_MUTEX_UNINIT = 0, CBM_LOG_MUTEX_INITING = 1, CBM_LOG_MUTEX_INITED = 2 };
static atomic_int g_log_mutex_init = CBM_LOG_MUTEX_UNINIT;

/* Safe for concurrent callers: only publishes INITED after cbm_mutex_init()
 * has completed. Callers that lose the CAS race spin until init finishes. */
void cbm_ui_log_init(void) {
    int state = atomic_load(&g_log_mutex_init);
    if (state == CBM_LOG_MUTEX_INITED)
        return;

    state = CBM_LOG_MUTEX_UNINIT;
    if (atomic_compare_exchange_strong(&g_log_mutex_init, &state, CBM_LOG_MUTEX_INITING)) {
        cbm_mutex_init(&g_log_mutex);
        cbm_mutex_init(&g_ui_log_mutex);
        atomic_store(&g_log_mutex_init, CBM_LOG_MUTEX_INITED);
        return;
    }

    /* Another thread is initializing — spin until done */
    while (atomic_load(&g_log_mutex_init) != CBM_LOG_MUTEX_INITED) {
        cbm_usleep(1000); /* 1ms */
    }
}

/* Called only under g_log_mutex. Cache-directory changes are used by isolated
 * tests; production has one daemon-owned path for its lifetime. */
static bool ui_log_import_legacy(sqlite3 *db, const char *cache);

static sqlite3 *activity_db_locked(void) {
    char path[CBM_SZ_2K];
    const char *cache = cbm_resolve_cache_dir();
    int n = snprintf(path, sizeof(path), "%s/activity.db", cache ? cache : "");
    if (!cache || !*cache || n < 0 || (size_t)n >= sizeof(path))
        return NULL;
    if (strcmp(path, g_activity_path)) {
        sqlite3_close(g_activity_db);
        g_activity_db = NULL;
        snprintf(g_activity_path, sizeof(g_activity_path), "%s", path);
    }
    if (!g_activity_db) {
        cbm_mkdir_p(cache, 0700);
        g_activity_db = cbm_activity_open(path);
        if (g_activity_db && !ui_log_import_legacy(g_activity_db, cache)) {
            sqlite3_close(g_activity_db);
            g_activity_db = NULL;
        }
    }
    return g_activity_db;
}

/* Called from a log hook — appends a line to the ring buffer (thread-safe) */
static void ui_log_append_record(const char *line, const char *record) {
    if (!line)
        return;
    /* Ensure mutex is initialized (safe for early single-threaded logging
     * and concurrent calls via atomic_exchange once-init pattern). */
    cbm_ui_log_init();
    cbm_mutex_lock(&g_log_mutex);
    (void)cbm_activity_log(activity_db_locked(), record);
    snprintf(g_log_ring[g_log_head], LOG_LINE_MAX, "%s", line);
    g_log_head = (g_log_head + 1) % LOG_RING_SIZE;
    if (g_log_count < LOG_RING_SIZE)
        g_log_count++;
    cbm_mutex_unlock(&g_log_mutex);
}

void cbm_ui_log_append(const char *line) {
    ui_log_append_record(line, line);
}

void cbm_ui_log_close(void) {
    cbm_ui_log_init();
    cbm_mutex_lock(&g_log_mutex);
    if (sqlite3_close(g_activity_db) == SQLITE_OK) {
        g_activity_db = NULL;
        g_activity_path[0] = '\0';
    }
    cbm_mutex_unlock(&g_log_mutex);
}

/* GET /api/logs?lines=N — returns last N log lines */
static bool log_query_has_key(const char *query, const char *key) {
    for (const char *part = query; part && *part;) {
        size_t size = strcspn(part, "&");
        size_t key_size = strcspn(part, "=&");
        if (key_size == strlen(key) && !strncmp(part, key, key_size))
            return true;
        part += size;
        if (*part == '&')
            part++;
    }
    return false;
}

void handle_logs(ui_response_t *c, const cbm_http_req_t *req) {
    char lines_str[16] = {0};
    int max_lines = 100;
    if (cbm_ui_http_query_param(req->query, "lines", lines_str, (int)sizeof(lines_str))) {
        int v = atoi(lines_str);
        if (v > 0 && v <= LOG_RING_SIZE)
            max_lines = v;
    }

    char after_str[32] = {0}, severity[16] = {0};
    int64_t after = -1;
    if (cbm_ui_http_query_param(req->query, "after", after_str, sizeof(after_str)))
        after = strtoll(after_str, NULL, 10);
    int min_level = 0;
    if (cbm_ui_http_query_param(req->query, "min_level", severity, sizeof(severity)) ||
        cbm_ui_http_query_param(req->query, "level", severity, sizeof(severity))) {
        if (!strcmp(severity, "error"))
            min_level = 3;
        else if (!strcmp(severity, "warn"))
            min_level = 2;
        else if (!strcmp(severity, "info"))
            min_level = 1;
    }
    char project[256] = {0}, scope[32] = {0}, query[257] = {0};
    bool has_query = cbm_ui_http_query_param(req->query, "q", query, sizeof(query));
    bool has_project = cbm_ui_http_query_param(req->query, "project", project, sizeof(project));
    bool has_scope = cbm_ui_http_query_param(req->query, "scope", scope, sizeof(scope));
    bool unattributed = has_scope && !strcmp(scope, "unattributed");
    if ((log_query_has_key(req->query, "q") && !has_query) ||
        (log_query_has_key(req->query, "project") && !has_project) ||
        (log_query_has_key(req->query, "scope") && !has_scope) ||
        (has_scope && strcmp(scope, "daemon") && !unattributed) || (has_project && has_scope)) {
        replyf(c, 400, c->cors_json,
               "{\"error\":\"choose an exact project or unattributed scope\"}");
        return;
    }
    cbm_ui_log_init();
    cbm_mutex_lock(&g_log_mutex);
    char *persistent =
        cbm_activity_logs_filtered(activity_db_locked(), after, max_lines, min_level,
                                   has_project ? project : NULL, unattributed, query);
    cbm_mutex_unlock(&g_log_mutex);
    if (persistent) {
        replyf(c, 200, c->cors_json, "%s", persistent);
        cbm_free(CBM_MEM_CLASS_OTHER, persistent);
        return;
    }
    /* The legacy memory ring has no trustworthy project provenance. Never
     * substitute daemon-wide rows for a failed project-scoped SQLite read. */
    if (has_project || unattributed || has_query || min_level > 0) {
        replyf(c, 503, c->cors_json,
               "{\"error\":\"scoped log storage unavailable\",\"persistent\":false}");
        return;
    }
    /* Keep the established endpoint usable if local storage is unavailable.
     * The frontend sees persistent=false and must report the limitation. */
    cbm_mutex_lock(&g_log_mutex);
    int count = g_log_count < max_lines ? g_log_count : max_lines;
    int start = (g_log_head - count + LOG_RING_SIZE) % LOG_RING_SIZE;
    int total = g_log_count;

    /* Copy lines under lock.
     *
     * JSON escaping expands '"', '\\' and '\n' to two bytes each, so an
     * line made mostly of those serialises to roughly twice its stored length.
     * The previous budget of LOG_LINE_MAX + 10 per line under-counted that by
     * half. Ring contents come from indexer stderr, which is not escaped on
     * ingest and can legitimately contain both doubling characters — a POSIX
     * filename may.
     *
     * Budget the escaped worst case, and clamp the framing writes below anyway
     * so the size calculation is not the only thing keeping pos in range. */
    size_t buf_size = (size_t)count * (2 * LOG_LINE_MAX + 8) + 64;
    char *buf = malloc(buf_size);
    if (!buf) {
        cbm_mutex_unlock(&g_log_mutex);
        replyf(c, 500, c->cors, "oom");
        return;
    }

    int pos = 0;
    http_appendf(buf, buf_size, &pos, "{\"lines\":[");
    for (int i = 0; i < count; i++) {
        int idx = (start + i) % LOG_RING_SIZE;
        if (i > 0)
            http_appendf(buf, buf_size, &pos, ",");
        /* Escape quotes in log lines */
        http_appendf(buf, buf_size, &pos, "\"");
        for (int j = 0; g_log_ring[idx][j] && (size_t)pos < buf_size - 10; j++) {
            char ch = g_log_ring[idx][j];
            if (ch == '"') {
                buf[pos++] = '\\';
                buf[pos++] = '"';
            } else if (ch == '\\') {
                buf[pos++] = '\\';
                buf[pos++] = '\\';
            } else if (ch == '\n') {
                buf[pos++] = '\\';
                buf[pos++] = 'n';
            } else {
                buf[pos++] = ch;
            }
        }
        http_appendf(buf, buf_size, &pos, "\"");
    }
    cbm_mutex_unlock(&g_log_mutex);
    http_appendf(buf, buf_size, &pos, "],\"persistent\":false,\"total\":%d}", total);

    /* http_appendf pins pos to buf_size on truncation and then writes nothing,
     * so a saturated buffer would reach the "%s" reply with no terminator in
     * range. Terminate explicitly. */
    if ((size_t)pos >= buf_size) {
        pos = (int)buf_size - 1;
    }
    buf[pos] = '\0';

    replyf(c, 200, c->cors_json, "%s", buf);
    free(buf);
}

/* Short polling requests keep the sequential HTTP transport available for
 * graph/MCP requests. SQLite is persistence, never a streaming connection. */
void handle_agent_events(ui_response_t *c, const cbm_http_req_t *req, bool post) {
    cbm_ui_log_init();
    char *json = NULL;
    int status = 200;
    cbm_mutex_lock(&g_log_mutex);
    sqlite3 *db = activity_db_locked();
    if (post) {
        status = cbm_activity_ingest(db, req->body, &json);
    } else {
        char project[256] = {0}, cursor[32] = {0}, limit[16] = {0};
        cbm_ui_http_query_param(req->query, "project", project, sizeof(project));
        cbm_ui_http_query_param(req->query, "after", cursor, sizeof(cursor));
        cbm_ui_http_query_param(req->query, "limit", limit, sizeof(limit));
        json = cbm_activity_agents(db, project, strtoll(cursor, NULL, 10), atoi(limit));
        if (!json)
            status = 503;
    }
    cbm_mutex_unlock(&g_log_mutex);
    replyf(c, status, c->cors_json, "%s",
           json            ? json
           : status == 400 ? "{\"error\":\"invalid event batch\"}"
                           : "{\"error\":\"activity storage unavailable\"}");
    cbm_free(CBM_MEM_CLASS_OTHER, json);
}

/* ── Frontend log file ────────────────────────────────────────── */

/* POST /api/ui-log persists every accepted frontend level in activity.db.
 * JSONL is a bounded compatibility export for existing local tail workflows;
 * both HTTP log readers use SQLite. A failed journal write is retryable (503),
 * and session/seq deduplication also prevents duplicate export lines on retry.
 * The browser's existing per-field and per-batch bounds remain unchanged. */
#define UI_LOG_BODY_MAX (64 * 1024)
#define UI_LOG_ENTRIES_MAX 100
#define UI_LOG_FIELD_MAX 4096
#define UI_LOG_ROTATE_DEFAULT (5 * 1024 * 1024)
#define UI_LOG_TAIL_DEFAULT_LINES 200
#define UI_LOG_TAIL_MAX_LINES 1000
#define UI_LOG_TAIL_READ_BYTES (256 * 1024)
/* One JSON line: three long fields escaped at up to 6x, plus the short ones. */
#define UI_LOG_LINE_CAP (3 * 6 * UI_LOG_FIELD_MAX + 4096)

bool cbm_ui_log_file_path(char *out, size_t outsz) {
    const char *dir = cbm_resolve_cache_dir();
    if (!dir || dir[0] == '\0')
        dir = cbm_tmpdir();
    int n = snprintf(out, outsz, "%s/logs/ui.log", dir);
    return n > 0 && (size_t)n < outsz;
}

static int64_t ui_log_rotate_bytes(void) {
    const char *env = cbm_runtime_getenv("CBM_UI_LOG_ROTATE_BYTES");
    if (env && env[0] != '\0') {
        long long v = atoll(env);
        if (v > 0)
            return (int64_t)v;
    }
    return UI_LOG_ROTATE_DEFAULT;
}

/* One-time, bounded migration of old file-only info records. Preserve original
 * timestamps and leave project provenance unknown; no current project is inferred.
 * Read oldest archive before current file. The checkpoint and inserts commit
 * together, so restart/retry cannot import an unkeyed legacy row twice. */
static bool ui_log_import_legacy(sqlite3 *db, const char *cache) {
    sqlite3_stmt *st = NULL;
    if (sqlite3_prepare_v2(db, "SELECT 1 FROM activity_meta WHERE key='ui_legacy_import'", -1, &st,
                           NULL) != SQLITE_OK)
        return false;
    int rc = sqlite3_step(st);
    sqlite3_finalize(st);
    if (rc == SQLITE_ROW)
        return true;
    if (rc != SQLITE_DONE || sqlite3_exec(db, "BEGIN IMMEDIATE", NULL, NULL, NULL) != SQLITE_OK)
        return false;
    bool ok = true, partial = false;
    for (int archive = 1; archive >= 0 && ok; archive--) {
        char path[CBM_SZ_2K];
        int n = snprintf(path, sizeof(path), "%s/logs/ui.log%s", cache, archive ? ".1" : "");
        if (n < 0 || (size_t)n >= sizeof(path)) {
            ok = false;
            break;
        }
        int64_t size = cbm_file_size(path);
        if (size <= 0)
            continue;
        FILE *file = cbm_fopen(path, "rb");
        if (!file) {
            ok = false;
            break;
        }
        size_t length = size > UI_LOG_TAIL_READ_BYTES ? UI_LOG_TAIL_READ_BYTES : (size_t)size;
        char *data = cbm_alloc(CBM_MEM_CLASS_OTHER, length + 1);
        if (!data || (size > (int64_t)length &&
                      fseek(file, (long)(size - (int64_t)length), SEEK_SET) != 0)) {
            cbm_free(CBM_MEM_CLASS_OTHER, data);
            fclose(file);
            ok = false;
            break;
        }
        size_t got = fread(data, 1, length, file);
        ok = !ferror(file);
        fclose(file);
        data[got] = '\0';
        char *line = data;
        if (size > (int64_t)length) {
            partial = true;
            char *end = strchr(line, '\n');
            line = end ? end + 1 : data + got;
        }
        while (ok && *line) {
            char *end = strchr(line, '\n');
            if (!end) {
                partial = true; /* Incomplete final write, never import torn JSON. */
                break;
            }
            *end = '\0';
            yyjson_doc *record = yyjson_read(line, strlen(line), 0);
            yyjson_val *root = record ? yyjson_doc_get_root(record) : NULL;
            if (yyjson_is_obj(root) && yyjson_is_str(yyjson_obj_get(root, "received")) &&
                yyjson_is_str(yyjson_obj_get(root, "page")) &&
                yyjson_is_str(yyjson_obj_get(root, "session")))
                ok = cbm_activity_ui_log(db, line, true) >= 0;
            else
                partial = true;
            yyjson_doc_free(record);
            line = end + 1;
        }
        cbm_free(CBM_MEM_CLASS_OTHER, data);
    }
    if (ok)
        ok = sqlite3_exec(db,
                          partial
                              ? "INSERT INTO activity_meta VALUES('ui_legacy_import','bounded')"
                              : "INSERT INTO activity_meta VALUES('ui_legacy_import','complete')",
                          NULL, NULL, NULL) == SQLITE_OK;
    if (ok)
        ok = sqlite3_exec(db, "COMMIT", NULL, NULL, NULL) == SQLITE_OK;
    if (!ok)
        sqlite3_exec(db, "ROLLBACK", NULL, NULL, NULL);
    return ok;
}

typedef struct {
    char field[UI_LOG_FIELD_MAX + 32];
    char esc[6 * UI_LOG_FIELD_MAX + 64];
    char page[6 * 256 + 64];
    char session[6 * 128 + 64];
    char line[UI_LOG_LINE_CAP];
} ui_log_scratch_t;

/* Copy a text field under a cap, cutting on a UTF-8 boundary and saying so. */
static void ui_log_copy_field(char *out, size_t outsz, const char *in, size_t cap) {
    size_t n = strlen(in);
    bool cut = false;
    if (n > cap) {
        n = cap;
        cut = true;
        while (n > 0 && ((unsigned char)in[n] & 0xC0) == 0x80)
            n--;
    }
    if (n >= outsz)
        n = outsz - 1;
    memcpy(out, in, n);
    out[n] = '\0';
    if (cut)
        snprintf(out + n, outsz - n, " [cut at %d]", (int)cap);
}

static const char *ui_log_level_name(yyjson_val *v) {
    static const char *const known[] = {"debug", "log", "info", "warn", "error"};
    const char *s = (v && yyjson_is_str(v)) ? yyjson_get_str(v) : "";
    for (size_t i = 0; i < sizeof(known) / sizeof(known[0]); i++) {
        if (strcmp(s, known[i]) == 0)
            return known[i];
    }
    return "log";
}

/* Append `,"key":"<escaped value>"` for a string member, or nothing when the
 * member is absent or not a string (required ones are written empty). */
static void ui_log_add_str(ui_log_scratch_t *s, int *pos, const char *key, yyjson_val *v,
                           bool required) {
    if (!v || !yyjson_is_str(v)) {
        if (required)
            http_appendf(s->line, sizeof(s->line), pos, ",\"%s\":\"\"", key);
        return;
    }
    ui_log_copy_field(s->field, sizeof(s->field), yyjson_get_str(v), UI_LOG_FIELD_MAX);
    cbm_json_escape(s->esc, (int)sizeof(s->esc), s->field);
    http_appendf(s->line, sizeof(s->line), pos, ",\"%s\":\"%s\"", key, s->esc);
}

static void ui_log_add_int(ui_log_scratch_t *s, int *pos, const char *key, yyjson_val *v) {
    if (!v || !yyjson_is_num(v))
        return;
    http_appendf(s->line, sizeof(s->line), pos, ",\"%s\":%lld", key, (long long)yyjson_get_sint(v));
}

static void ui_log_utc_now(char *out, size_t outsz) {
    time_t now = time(NULL);
    struct tm tm_utc;
    if (cbm_gmtime_r(&now, &tm_utc) && strftime(out, outsz, "%Y-%m-%dT%H:%M:%SZ", &tm_utc) > 0)
        return;
    snprintf(out, outsz, "%lld", (long long)now);
}

void handle_ui_log_post(ui_response_t *c, const cbm_http_req_t *req) {
    if (req->body_len > UI_LOG_BODY_MAX) {
        replyf(c, 413, c->cors_json, "{\"error\":\"body exceeds %d bytes\"}", UI_LOG_BODY_MAX);
        return;
    }
    if (req->body_len == 0) {
        replyf(c, 400, c->cors_json, "{\"error\":\"invalid body\"}");
        return;
    }
    yyjson_doc *doc = yyjson_read(req->body, req->body_len, 0);
    if (!doc) {
        replyf(c, 400, c->cors_json, "{\"error\":\"invalid json\"}");
        return;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *entries = root ? yyjson_obj_get(root, "entries") : NULL;
    if (!root || !yyjson_is_obj(root) || !entries || !yyjson_is_arr(entries)) {
        yyjson_doc_free(doc);
        replyf(c, 400, c->cors_json, "{\"error\":\"entries[] required\"}");
        return;
    }

    ui_log_scratch_t *s = cbm_calloc(CBM_MEM_CLASS_OTHER, sizeof(*s));
    char path[CBM_SZ_1K];
    if (!s || !cbm_ui_log_file_path(path, sizeof(path))) {
        cbm_free(CBM_MEM_CLASS_OTHER, s);
        yyjson_doc_free(doc);
        replyf(c, 500, c->cors_json, "{\"error\":\"no log path\"}");
        return;
    }

    /* Page and session are the same for every entry of a post. */
    yyjson_val *v_page = yyjson_obj_get(root, "page");
    yyjson_val *v_session = yyjson_obj_get(root, "session");
    ui_log_copy_field(s->field, sizeof(s->field),
                      (v_page && yyjson_is_str(v_page)) ? yyjson_get_str(v_page) : "", 256);
    cbm_json_escape(s->page, (int)sizeof(s->page), s->field);
    ui_log_copy_field(s->field, sizeof(s->field),
                      (v_session && yyjson_is_str(v_session)) ? yyjson_get_str(v_session) : "",
                      128);
    cbm_json_escape(s->session, (int)sizeof(s->session), s->field);

    char received[40];
    ui_log_utc_now(received, sizeof(received));

    int accepted = 0;
    int duplicates = 0;
    int dropped = 0;
    bool file_error = false, storage_error = false;

    cbm_ui_log_init();
    cbm_mutex_lock(&g_log_mutex);
    sqlite3 *db = activity_db_locked();
    if (!db) {
        cbm_mutex_unlock(&g_log_mutex);
        cbm_free(CBM_MEM_CLASS_OTHER, s);
        yyjson_doc_free(doc);
        replyf(c, 503, c->cors_json, "{\"error\":\"activity storage unavailable\"}");
        return;
    }
    cbm_mutex_lock(&g_ui_log_mutex);
    int64_t size = cbm_file_size(path);
    if (size >= ui_log_rotate_bytes()) {
        char previous[CBM_SZ_1K + 8];
        snprintf(previous, sizeof(previous), "%s.1", path);
        (void)cbm_rename_replace(path, previous);
    }
    FILE *f = cbm_fopen(path, "ab");
    if (!f) {
        char logdir[CBM_SZ_1K];
        snprintf(logdir, sizeof(logdir), "%s", path);
        char *slash = strrchr(logdir, '/');
        if (slash) {
            *slash = '\0';
            cbm_mkdir_p(logdir, 0755);
        }
        f = cbm_fopen(path, "ab");
    }
    file_error = f == NULL;

    size_t idx, max;
    yyjson_val *entry;
    yyjson_arr_foreach(entries, idx, max, entry) {
        if (!yyjson_is_obj(entry) || accepted + duplicates >= UI_LOG_ENTRIES_MAX) {
            dropped++;
            continue;
        }
        const char *level = ui_log_level_name(yyjson_obj_get(entry, "level"));
        yyjson_val *v_source = yyjson_obj_get(entry, "source");
        yyjson_val *v_message = yyjson_obj_get(entry, "message");

        int pos = 0;
        http_appendf(s->line, sizeof(s->line), &pos,
                     "{\"received\":\"%s\",\"page\":\"%s\",\"session\":\"%s\"", received, s->page,
                     s->session);
        ui_log_add_int(s, &pos, "seq", yyjson_obj_get(entry, "seq"));
        ui_log_add_str(s, &pos, "ts", yyjson_obj_get(entry, "ts"), false);
        http_appendf(s->line, sizeof(s->line), &pos, ",\"level\":\"%s\"", level);
        ui_log_add_str(s, &pos, "source", v_source, true);
        ui_log_add_str(s, &pos, "message", v_message, true);
        ui_log_add_str(s, &pos, "detail", yyjson_obj_get(entry, "detail"), false);
        ui_log_add_str(s, &pos, "stack", yyjson_obj_get(entry, "stack"), false);
        ui_log_add_str(s, &pos, "url", yyjson_obj_get(entry, "url"), false);
        ui_log_add_int(s, &pos, "line", yyjson_obj_get(entry, "line"));
        ui_log_add_int(s, &pos, "col", yyjson_obj_get(entry, "col"));
        /* Entry ownership is captured when the event occurs, before a later
         * batch flush can cross a project switch. Explicit null means unknown. */
        yyjson_val *v_project = yyjson_obj_get(entry, "project");
        if (!v_project)
            v_project = yyjson_obj_get(root, "project");
        if (yyjson_is_str(v_project) && yyjson_get_len(v_project) > 0 &&
            yyjson_get_len(v_project) < 256)
            ui_log_add_str(s, &pos, "project", v_project, false);
        http_appendf(s->line, sizeof(s->line), &pos, "}\n");
        if ((size_t)pos >= sizeof(s->line)) {
            /* Cannot happen with the field caps above; never write a torn line. */
            dropped++;
            continue;
        }
        int inserted = cbm_activity_ui_log(db, s->line, false);
        if (inserted < 0) {
            storage_error = true;
            break;
        }
        if (!inserted) {
            duplicates++;
            continue;
        }
        if (f && fputs(s->line, f) == EOF)
            file_error = true;
        accepted++;
        /* The old ring remains a best-effort emergency fallback only. */
        snprintf(g_log_ring[g_log_head], LOG_LINE_MAX, "ui.%s %.48s: %.400s", level,
                 (v_source && yyjson_is_str(v_source)) ? yyjson_get_str(v_source) : "",
                 (v_message && yyjson_is_str(v_message)) ? yyjson_get_str(v_message) : "");
        g_log_head = (g_log_head + 1) % LOG_RING_SIZE;
        if (g_log_count < LOG_RING_SIZE)
            g_log_count++;
    }
    if (f) {
        if (fflush(f) != 0)
            file_error = true;
        fclose(f);
    }
    cbm_mutex_unlock(&g_ui_log_mutex);
    cbm_mutex_unlock(&g_log_mutex);

    cbm_json_escape(s->esc, (int)sizeof(s->esc), path);
    replyf(c, storage_error ? 503 : 200, c->cors_json,
           "{\"accepted\":%d,\"dropped\":%d,\"duplicates\":%d,\"path\":\"%s\","
           "\"persistent\":true,\"storage_error\":%s,\"file_error\":%s}",
           accepted, dropped, duplicates, s->esc, storage_error ? "true" : "false",
           file_error ? "true" : "false");
    cbm_free(CBM_MEM_CLASS_OTHER, s);
    yyjson_doc_free(doc);
}

/* GET /api/ui-log preserves the original lines[] contract, read from SQLite.
 * The JSONL paths are compatibility exports, never an independent status source. */
void handle_ui_log_get(ui_response_t *c, const cbm_http_req_t *req) {
    char lines_str[16] = {0};
    int max_lines = UI_LOG_TAIL_DEFAULT_LINES;
    if (cbm_ui_http_query_param(req->query, "lines", lines_str, (int)sizeof(lines_str))) {
        int v = atoi(lines_str);
        if (v > 0 && v <= UI_LOG_TAIL_MAX_LINES)
            max_lines = v;
    }
    char path[CBM_SZ_1K], previous[CBM_SZ_1K + 8];
    if (!cbm_ui_log_file_path(path, sizeof(path))) {
        replyf(c, 500, c->cors_json, "{\"error\":\"no log path\"}");
        return;
    }
    snprintf(previous, sizeof(previous), "%s.1", path);
    cbm_ui_log_init();
    cbm_mutex_lock(&g_log_mutex);
    sqlite3 *db = activity_db_locked();
    char *json = cbm_activity_ui_logs(db, max_lines, g_activity_path, path,
                                      cbm_file_exists(previous) ? previous : NULL);
    cbm_mutex_unlock(&g_log_mutex);
    replyf(c, json ? 200 : 503, c->cors_json, "%s",
           json ? json : "{\"error\":\"activity storage unavailable\"}");
    cbm_free(CBM_MEM_CLASS_OTHER, json);
}

void handle_runtime_config(cbm_http_server_t *srv, ui_response_t *c, const cbm_http_req_t *req,
                           bool is_post) {
    cbm_runtime_settings_note_http_port(srv->port);
    const char *cache = cbm_resolve_cache_dir();
    int status = 200;
    char *json = is_post ? cbm_runtime_settings_apply_json(cache, req->body, req->body_len, &status)
                         : cbm_runtime_settings_get_json(cache);
    if (!json) {
        status = 500;
    }
    replyf(c, status, "Content-Type: application/json\r\nCache-Control: no-store\r\n", "%s",
           json ? json : "{\"error\":\"Configuration storage unavailable.\"}");
    cbm_free(CBM_MEM_CLASS_OTHER, json);
}
