/*
 * http_server.c — Routing + endpoint handlers for the graph UI.
 *
 * The Rust HTTP transport owns sockets, parsing and limits; this file owns
 * the routes and the handlers that http_handlers_*.c do not hold:
 *   GET /             → embedded index.html
 *   GET /assets/...   → embedded JS/CSS
 *   POST /rpc         → JSON-RPC dispatch via own cbm_mcp_server_t
 *   OPTIONS /rpc      → CORS preflight (for vite dev on :5173)
 *   GET/POST /api/... → UI support endpoints (layout, index, browse, …)
 *   *                 → 404
 *
 * Runs in a background pthread. Binds to 127.0.0.1 only (see the Rust transport).
 * Has its own cbm_mcp_server_t with a separate SQLite connection (WAL reader).
 */
#include "ui/http_server.h"
#include "ui/http_server_internal.h"
#include "ui/http_query.h"
#include "ui/http_routes.h"
#include "pipeline/pipeline.h" /* canonical project identity for job logs */
#include "ui/embedded_assets.h"
#include "ui/atlas.h"
#include "mcp/mcp.h"
#include "store/store.h"
#include "watcher/watcher.h"
#include "git/git_context.h"

#if defined(HAVE_LIBGIT2)
#include <git2.h> /* git_repository_open, git_remote_lookup, git_remote_url */
#endif
/* pipeline.h no longer needed — indexing runs as subprocess */
#include "foundation/log.h"
#include "foundation/mem_core.h"
#include "foundation/json_writer.h"
#include "foundation/platform.h"
#include "foundation/secure_random.h"
#include "foundation/sha256.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/str_util.h"
#include "foundation/compat_thread.h"
#include "foundation/subprocess.h" /* cbm_build_win_cmdline — shared MS-CRT arg quoting */
#include "foundation/win_utf8.h"   /* cbm_utf8_to_wide — CreateProcessW wide cmdline (#423/#20) */
#include "foundation/workspace.h"

#include <sqlite3/sqlite3.h>
#include <yyjson/yyjson.h>

#include <ctype.h>
#include <errno.h>
#include <stdatomic.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef _WIN32
#include <windows.h>
#include <process.h>
#include <psapi.h>    /* GetProcessMemoryInfo */
#include <tlhelp32.h> /* CreateToolhelp32Snapshot, Process32First/Next */
#else
#include <sys/stat.h>
#include <unistd.h>
#include <sys/wait.h>
#endif
#ifdef __APPLE__
#include <mach-o/dyld.h>
#endif
#ifdef __FreeBSD__
#include <sys/types.h>
#include <sys/sysctl.h>
#endif

/* ── Constants ────────────────────────────────────────────────── */

/* Max JSON-RPC request body size (1 MB) — transport enforces the same cap. */
#define MAX_BODY_SIZE CBM_HTTP_MAX_BODY

#ifndef CBM_VERSION
#define CBM_VERSION "dev"
#endif

/* ── CORS: only allow localhost origins (blocks remote website attacks) ────── */

void reply_buf(ui_response_t *response, int status, const char *headers, const void *data,
               size_t len) {
    response->send(response->context, status, headers, data, len, response->send_deadline_ms);
}

void replyf(ui_response_t *response, int status, const char *headers, const char *format, ...) {
    va_list args;
    va_start(args, format);
    char stack[4096];
    va_list measure;
    va_copy(measure, args);
    int size = vsnprintf(stack, sizeof(stack), format, measure);
    va_end(measure);
    if (size >= 0 && (size_t)size < sizeof(stack)) {
        reply_buf(response, status, headers, stack, (size_t)size);
    } else if (size >= 0) {
        char *body = malloc((size_t)size + 1);
        if (body) {
            vsnprintf(body, (size_t)size + 1, format, args);
            reply_buf(response, status, headers, body, (size_t)size);
            free(body);
        }
    }
    va_end(args);
}

static bool origin_is_same_server(const char *origin, int port) {
    char expected[128];
    int length = snprintf(expected, sizeof(expected), "http://127.0.0.1:%d", port);
    if (length > 0 && (size_t)length < sizeof(expected) && strcmp(origin, expected) == 0)
        return true;
    length = snprintf(expected, sizeof(expected), "http://localhost:%d", port);
    return length > 0 && (size_t)length < sizeof(expected) && strcmp(origin, expected) == 0;
}

static bool origin_matches_host(const char *origin, const char *host, int port) {
    /* Two literal loopback forms only — spelled out so the static URL audit
     * sees the complete URL each branch can produce. */
    char expected[128];
    int length = strncmp(host, "localhost", 9) == 0
                     ? snprintf(expected, sizeof(expected), "http://localhost:%d", port)
                     : snprintf(expected, sizeof(expected), "http://127.0.0.1:%d", port);
    return length > 0 && (size_t)length < sizeof(expected) && strcmp(origin, expected) == 0;
}

/* Foreign origins are rejected before this runs. Reflect only the exact
 * same-server origin; a different localhost port is a different principal. */
static void update_cors(ui_response_t *c, const cbm_http_req_t *req, int port, bool read_only) {
    const char *methods = read_only ? "POST, GET, OPTIONS" : "POST, GET, DELETE, OPTIONS";
    if (req->origin[0] != '\0' && origin_is_same_server(req->origin, port)) {
        snprintf(c->cors, sizeof(c->cors),
                 "Access-Control-Allow-Origin: %.32s\r\n"
                 "Access-Control-Allow-Methods: %s\r\n"
                 "Access-Control-Allow-Headers: Content-Type\r\n",
                 req->origin, methods);
    } else {
        /* No Access-Control-Allow-Origin → browser blocks cross-origin access */
        snprintf(c->cors, sizeof(c->cors),
                 "Access-Control-Allow-Methods: %s\r\n"
                 "Access-Control-Allow-Headers: Content-Type\r\n",
                 methods);
    }
    snprintf(c->cors_json, sizeof(c->cors_json), "%sContent-Type: application/json\r\n", c->cors);
    snprintf(c->cors_html, sizeof(c->cors_html), "%sContent-Type: text/html; charset=utf-8\r\n",
             c->cors);
}

/* ── Serve embedded asset ─────────────────────────────────────── */

/* Content-Security-Policy for the served UI. The directives live in
 * http_server.h (CBM_UI_CSP_VALUE) so the loopback-only contract is testable. */
#define CBM_UI_CSP "Content-Security-Policy: " CBM_UI_CSP_VALUE "\r\n"

static bool serve_embedded(ui_response_t *c, const char *path) {
    const cbm_embedded_file_t *f = cbm_embedded_lookup(path);
    if (!f)
        return false;

    /* Build headers with correct Content-Type for this asset */
    char hdrs[1024];
    snprintf(hdrs, sizeof(hdrs),
             "%sContent-Type: %s\r\n"
             "Cache-Control: public, max-age=31536000, immutable\r\n"
             "X-Content-Type-Options: nosniff\r\n" CBM_UI_CSP,
             c->cors, f->content_type);

    reply_buf(c, 200, hdrs, f->data, (size_t)f->size);
    return true;
}

static void serve_ui_home(ui_response_t *c) {
    const cbm_embedded_file_t *f = cbm_embedded_lookup("/index.html");
    if (!f) {
        replyf(c, 404, c->cors, "no frontend embedded");
        return;
    }
    char html_hdrs[1024];
    snprintf(html_hdrs, sizeof(html_hdrs),
             "%sContent-Type: text/html; charset=utf-8\r\nCache-Control: no-cache\r\n"
             "X-Content-Type-Options: nosniff\r\n" CBM_UI_CSP,
             c->cors);
    reply_buf(c, 200, html_hdrs, f->data, (size_t)f->size);
}

/* Build DB path for a project: <cache_dir>/<project>.db */
void db_path_for_project(const char *project, char *buf, size_t bufsz) {
    if (!cbm_validate_project_name(project)) {
        buf[0] = '\0';
        return;
    }
    const char *dir = cbm_resolve_cache_dir();
    if (!dir) {
        dir = cbm_tmpdir();
    }
    snprintf(buf, bufsz, "%s/%s.db", dir, project);
}

/* ── Git remote → GitHub deep-link base (/api/repo-info) ───────── */

/* Return a copy of `url` with any "user[:password]@" userinfo removed from the
 * scheme://authority form, so credentials are never echoed back to the client.
 * scp-style (git@host:path) is returned unchanged: "git" there is a login name,
 * not a secret. malloc'd copy, or NULL when url is NULL. Caller frees. */
char *cbm_ui_git_strip_credentials(const char *url) {
    if (!url)
        return NULL;
    const char *sep = strstr(url, "://");
    if (!sep)
        return strdup(url); /* scp-style / opaque — no scheme userinfo to strip */
    const char *authority = sep + 3;
    const char *slash = strchr(authority, '/');
    const char *at = strchr(authority, '@');
    if (!at || (slash && at > slash))
        return strdup(url); /* '@' is in the path, not the authority → no creds */
    size_t prefix = (size_t)(authority - url); /* "scheme://" */
    const char *rest = at + 1;
    size_t out_len = prefix + strlen(rest) + 1;
    char *out = malloc(out_len);
    if (!out)
        return NULL;
    memcpy(out, url, prefix);
    memcpy(out + prefix, rest, strlen(rest) + 1);
    return out;
}

/* Normalize a git remote URL (scp-style, ssh://, https://) to a canonical
 * "https://host/org/repo" web base with any trailing ".git" and any embedded
 * credentials removed. Returns an OTHER-owned string or NULL if the shape isn't
 * recognized. Release with cbm_free(CBM_MEM_CLASS_OTHER, result). */
char *cbm_ui_git_web_base(const char *url) {
    if (!url || !url[0])
        return NULL;
    char host_path[1024] = {0}; /* "host/org/repo" */
    if (strncmp(url, "git@", 4) == 0) {
        const char *at = url + 4;
        const char *colon = strchr(at, ':');
        if (!colon)
            return NULL;
        snprintf(host_path, sizeof(host_path), "%.*s/%s", (int)(colon - at), at, colon + 1);
    } else {
        const char *p = strstr(url, "://");
        if (!p)
            return NULL;
        p += 3;
        const char *at = strchr(p, '@'); /* strip any embedded credentials */
        if (at)
            p = at + 1;
        snprintf(host_path, sizeof(host_path), "%s", p);
    }
    size_t l = strlen(host_path);
    if (l > 4 && strcmp(host_path + l - 4, ".git") == 0)
        host_path[l - 4] = '\0';
    l = strlen(host_path);
    if (l > 0 && host_path[l - 1] == '/')
        host_path[l - 1] = '\0';
    size_t out_sz = strlen(host_path) + 9; /* "https://" (8) + NUL */
    char *out = cbm_alloc(CBM_MEM_CLASS_OTHER, out_sz);
    if (!out)
        return NULL;
    /* Legitimate GitHub blob-URL construction, not a network call — the scheme
     * is https-forced here so the frontend deep-link can never be downgraded.
     * Allow-listed in scripts/security-allowlist.txt (URL:https://%s). */
    snprintf(out, out_sz, "https://%s", host_path);
    return out;
}

/* Read the "origin" remote URL for the repo at root_path. malloc'd or NULL.
 * libgit2 is initialized once at process start by cbm_alloc_init() (which also
 * binds its allocator to mimalloc) — do NOT git_libgit2_init()/shutdown() here:
 * a per-request shutdown could drop the global refcount and tear down that
 * allocator binding mid-process. */
static char *git_origin_remote_url(const char *root_path) {
#if defined(HAVE_LIBGIT2)
    git_repository *repo = NULL;
    char *out = NULL;
    if (git_repository_open(&repo, root_path) == 0) {
        git_remote *rem = NULL;
        if (git_remote_lookup(&rem, repo, "origin") == 0) {
            const char *u = git_remote_url(rem);
            if (u)
                out = strdup(u);
            git_remote_free(rem);
        }
        git_repository_free(repo);
    }
    return out;
#else
    (void)root_path;
    return NULL;
#endif
}

/* GET /api/repo-info?project=NAME → { root_path, branch, remote_url, web_base,
 * blob_base }. blob_base is "<web_base>/blob/<branch>" ready for the frontend to
 * append "/<file_path>#L<start>-L<end>". remote_url is credential-stripped;
 * fields are empty strings when unknown (e.g. no git remote). */
static void handle_repo_info(ui_response_t *c, const cbm_http_req_t *req) {
    char project[256] = {0};
    if (!cbm_ui_http_query_param(req->query, "project", project, (int)sizeof(project)) ||
        project[0] == '\0') {
        replyf(c, 400, c->cors_json, "{\"error\":\"missing project parameter\"}");
        return;
    }

    char db_path[1024];
    db_path_for_project(project, db_path, sizeof(db_path));
    if (db_path[0] == '\0' || !cbm_file_exists(db_path)) {
        replyf(c, 404, c->cors_json, "{\"error\":\"project not found\"}");
        return;
    }
    cbm_store_t *store = cbm_store_open_path_query(db_path);
    if (!store) {
        replyf(c, 500, c->cors_json, "{\"error\":\"cannot open store\"}");
        return;
    }

    char root_path[1024] = {0};
    cbm_project_t proj;
    memset(&proj, 0, sizeof(proj));
    if (cbm_store_get_project(store, project, &proj) == CBM_STORE_OK && proj.root_path) {
        snprintf(root_path, sizeof(root_path), "%s", proj.root_path);
    }
    cbm_project_free_fields(&proj);
    cbm_store_close(store);

    char branch[256] = {0};
    if (root_path[0]) {
        cbm_git_context_t gctx;
        memset(&gctx, 0, sizeof(gctx));
        if (cbm_git_context_resolve(root_path, &gctx) == 0 && gctx.branch) {
            snprintf(branch, sizeof(branch), "%s", gctx.branch);
        }
        cbm_git_context_free(&gctx);
    }

    char *remote = root_path[0] ? git_origin_remote_url(root_path) : NULL;
    char *remote_safe = cbm_ui_git_strip_credentials(remote); /* never echo secrets */
    char *web_base = cbm_ui_git_web_base(remote);

    char blob_base[1152] = {0};
    if (web_base && web_base[0] && branch[0]) {
        snprintf(blob_base, sizeof(blob_base), "%s/blob/%s", web_base, branch);
    }

    /* JSON-escape the free-form fields. */
    char esc_root[2048], esc_branch[512], esc_remote[2048], esc_web[2048], esc_blob[2304];
    cbm_json_escape(esc_root, (int)sizeof(esc_root), root_path);
    cbm_json_escape(esc_branch, (int)sizeof(esc_branch), branch);
    cbm_json_escape(esc_remote, (int)sizeof(esc_remote), remote_safe ? remote_safe : "");
    cbm_json_escape(esc_web, (int)sizeof(esc_web), web_base ? web_base : "");
    cbm_json_escape(esc_blob, (int)sizeof(esc_blob), blob_base);

    replyf(c, 200, c->cors_json,
           "{\"root_path\":\"%s\",\"branch\":\"%s\",\"remote_url\":\"%s\","
           "\"web_base\":\"%s\",\"blob_base\":\"%s\"}",
           esc_root, esc_branch, esc_remote, esc_web, esc_blob);

    free(remote);
    free(remote_safe);
    cbm_free(CBM_MEM_CLASS_OTHER, web_base);
}

/* Append a printf-formatted fragment at *pos within a bufsz buffer, never
 * advancing *pos past bufsz. snprintf returns the length it WOULD have written,
 * so `pos += snprintf(...)` runs pos past the end on truncation and the next
 * call computes a wrapped (huge) remaining size and writes out of bounds. This
 * clamps: on truncation *pos is pinned at bufsz and further appends are no-ops. */
void http_appendf(char *buf, size_t bufsz, int *pos, const char *fmt, ...) {
    if (*pos < 0) {
        return;
    }
    if ((size_t)*pos >= bufsz) {
        *pos = (int)bufsz;
        return;
    }
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(buf + *pos, bufsz - (size_t)*pos, fmt, ap);
    va_end(ap);
    if (n < 0) {
        return;
    }
    if ((size_t)n >= bufsz - (size_t)*pos) {
        *pos = (int)bufsz;
    } else {
        *pos += n;
    }
}

/* ── Process monitoring ───────────────────────────────────────── */

#ifndef _WIN32
#include <sys/resource.h>
#endif
#include <signal.h>

/* GET /api/processes — list codebase-memory-mcp processes via ps */
static void handle_processes(ui_response_t *c) {
    char buf[8192];
    int pos = 0;

#ifdef _WIN32
    /* Windows: GetProcessMemoryInfo + GetProcessTimes for the current process */
    PROCESS_MEMORY_COUNTERS pmc;
    FILETIME ft_create, ft_exit, ft_kernel, ft_user;
    double user_s = 0, sys_s = 0;
    size_t rss_bytes = 0;
    BOOL self_memory_available = GetProcessMemoryInfo(GetCurrentProcess(), &pmc, sizeof(pmc));
    if (self_memory_available)
        rss_bytes = pmc.WorkingSetSize;
    if (GetProcessTimes(GetCurrentProcess(), &ft_create, &ft_exit, &ft_kernel, &ft_user)) {
        ULARGE_INTEGER u, k;
        u.LowPart = ft_user.dwLowDateTime;
        u.HighPart = ft_user.dwHighDateTime;
        k.LowPart = ft_kernel.dwLowDateTime;
        k.HighPart = ft_kernel.dwHighDateTime;
        user_s = (double)u.QuadPart / 1e7;
        sys_s = (double)k.QuadPart / 1e7;
    }
    http_appendf(
        buf, sizeof(buf), &pos,
        "{\"self_pid\":%d,\"self_rss_mb\":%.1f,"
        "\"self_user_cpu_s\":%.1f,\"self_sys_cpu_s\":%.1f,"
        "\"cpu_unit\":\"seconds\",\"memory_kind\":\"working_set\","
        "\"self_memory_kind\":\"working_set\",\"self_memory_available\":%s,\"processes\":[",
        (int)_getpid(), (double)rss_bytes / (1024.0 * 1024.0), user_s, sys_s,
        self_memory_available ? "true" : "false");

    /* Enumerate all codebase-memory-mcp.exe processes via toolhelp snapshot */
    int proc_count = 0;
    HANDLE hSnap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (hSnap != INVALID_HANDLE_VALUE) {
        PROCESSENTRY32 pe;
        pe.dwSize = sizeof(pe);
        for (BOOL ok = Process32First(hSnap, &pe); ok; ok = Process32Next(hSnap, &pe)) {
            if (_stricmp(pe.szExeFile, "codebase-memory-mcp.exe") == 0) {
                HANDLE hProc = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE,
                                           pe.th32ProcessID);
                if (hProc) {
                    PROCESS_MEMORY_COUNTERS ppmc;
                    FILETIME ftc, fte, ftk, ftu;
                    double cpu_user = 0, cpu_sys = 0;
                    size_t proc_rss = 0;
                    DWORD elapsed_sec = 0;

                    BOOL memory_available = GetProcessMemoryInfo(hProc, &ppmc, sizeof(ppmc));
                    BOOL cpu_available = GetProcessTimes(hProc, &ftc, &fte, &ftk, &ftu);
                    if (memory_available)
                        proc_rss = ppmc.WorkingSetSize;

                    if (cpu_available) {
                        ULARGE_INTEGER pu, pk;
                        pu.LowPart = ftu.dwLowDateTime;
                        pu.HighPart = ftu.dwHighDateTime;
                        pk.LowPart = ftk.dwLowDateTime;
                        pk.HighPart = ftk.dwHighDateTime;
                        cpu_user = (double)pu.QuadPart / 1e7;
                        cpu_sys = (double)pk.QuadPart / 1e7;

                        /* 进程创建以来的运行时间 */
                        FILETIME now_ft;
                        GetSystemTimeAsFileTime(&now_ft);
                        ULARGE_INTEGER now_uli, start_uli;
                        now_uli.LowPart = now_ft.dwLowDateTime;
                        now_uli.HighPart = now_ft.dwHighDateTime;
                        start_uli.LowPart = ftc.dwLowDateTime;
                        start_uli.HighPart = ftc.dwHighDateTime;
                        /* 时钟偏移保护：防止创建时间微偏未来导致 unsigned 下溢 */
                        if (now_uli.QuadPart > start_uli.QuadPart) {
                            ULONGLONG elapsed_100ns = now_uli.QuadPart - start_uli.QuadPart;
                            elapsed_sec = (DWORD)(elapsed_100ns / 10000000ULL);
                        }
                    }

                    if (proc_count > 0)
                        buf[pos++] = ',';
                    http_appendf(
                        buf, sizeof(buf), &pos,
                        "{\"pid\":%lu,\"cpu\":%.1f,\"rss_mb\":%.1f,"
                        "\"elapsed\":\"%lu-%02lu:%02lu:%02lu\","
                        "\"command\":\"codebase-memory-mcp\","
                        "\"is_self\":%s,\"cpu_available\":%s,\"memory_available\":%s}",
                        pe.th32ProcessID, cpu_user + cpu_sys, (double)proc_rss / (1024.0 * 1024.0),
                        elapsed_sec / 86400, (elapsed_sec % 86400) / 3600,
                        (elapsed_sec % 3600) / 60, elapsed_sec % 60,
                        pe.th32ProcessID == (DWORD)_getpid() ? "true" : "false",
                        cpu_available ? "true" : "false", memory_available ? "true" : "false");
                    if (pos >= (int)sizeof(buf)) {
                        pos = (int)sizeof(buf) - 1;
                    }
                    proc_count++;
                    CloseHandle(hProc);
                }
            }
        }
        CloseHandle(hSnap);
    }

    http_appendf(buf, sizeof(buf), &pos, "]}");
#else
    struct rusage ru = {0};
    bool self_memory_available = getrusage(RUSAGE_SELF, &ru) == 0;
    long rss_kb = ru.ru_maxrss;
#ifdef __APPLE__
    rss_kb /= 1024;
#endif
    http_appendf(
        buf, sizeof(buf), &pos,
        "{\"self_pid\":%d,\"self_rss_mb\":%.1f,"
        "\"self_user_cpu_s\":%.1f,\"self_sys_cpu_s\":%.1f,"
        "\"cpu_unit\":\"percent\",\"memory_kind\":\"resident\","
        "\"self_memory_kind\":\"peak_resident\",\"self_memory_available\":%s,\"processes\":[",
        (int)getpid(), (double)rss_kb / 1024.0,
        (double)ru.ru_utime.tv_sec + (double)ru.ru_utime.tv_usec / 1e6,
        (double)ru.ru_stime.tv_sec + (double)ru.ru_stime.tv_usec / 1e6,
        self_memory_available ? "true" : "false");

    FILE *fp = popen("LC_ALL=C ps -eo pid,pcpu,rss,etime,comm 2>/dev/null"
                     " | grep '[c]odebase-memory-mcp'",
                     "r");
    int proc_count = 0;
    if (fp) {
        char line[1024];
        while (fgets(line, sizeof(line), fp)) {
            int pid = 0;
            float cpu = 0;
            long rss = 0;
            char elapsed[64] = {0};
            char comm[256] = {0};

            if (sscanf(line, "%d %f %ld %63s %255s", &pid, &cpu, &rss, elapsed, comm) >= 4) {
                if (proc_count > 0)
                    buf[pos++] = ',';
                http_appendf(buf, sizeof(buf), &pos,
                             "{\"pid\":%d,\"cpu\":%.1f,\"rss_mb\":%.1f,"
                             "\"elapsed\":\"%s\",\"command\":\"%s\",\"is_self\":%s}",
                             pid, (double)cpu, (double)rss / 1024.0, elapsed, comm,
                             pid == (int)getpid() ? "true" : "false");
                if (pos >= (int)sizeof(buf)) {
                    pos = (int)sizeof(buf) - 1;
                }
                proc_count++;
            }
        }
        pclose(fp);
    }
    http_appendf(buf, sizeof(buf), &pos, "]}");
#endif

    replyf(c, 200, c->cors_json, "%s", buf);
}

/* ── Directory browser ────────────────────────────────────────── */

static void append_roots_json(char *buf, size_t bufsz, int *pos) {
    http_appendf(buf, bufsz, pos, ",\"roots\":[");
#ifdef _WIN32
    DWORD drives = GetLogicalDrives();
    int count = 0;
    for (int i = 0; i < 26; i++) {
        if (!(drives & (1u << i))) {
            continue;
        }
        /* Advertise exactly what /api/browse will accept: a mounted letter
         * without a readable medium (empty optical drive, unformatted or
         * offline volume) fails the same cbm_is_dir gate browse applies, and
         * a root the picker cannot open must not be offered. */
        char root[4] = {(char)('A' + i), ':', '/', '\0'};
        if (!cbm_is_dir(root)) {
            continue;
        }
        if (count++ > 0) {
            /* Once a wide listing saturates buf, http_appendf has already
             * pinned *pos to bufsz, so this separator goes through it too. */
            http_appendf(buf, bufsz, pos, ",");
        }
        http_appendf(buf, bufsz, pos, "\"%c:/\"", 'A' + i);
    }
#else
    http_appendf(buf, bufsz, pos, "\"/\"");
#endif
    http_appendf(buf, bufsz, pos, "]");
}

/* GET /api/browse?path=/some/dir — list subdirectories for file picker */
static void handle_browse(ui_response_t *c, const cbm_http_req_t *req) {
    char path[1024] = {0};
    const char *home = cbm_get_home_dir();
    if (!cbm_ui_http_query_param(req->query, "path", path, (int)sizeof(path)) || path[0] == '\0') {
        /* Default to home directory */
        if (home)
            snprintf(path, sizeof(path), "%s", home);
        else
            snprintf(path, sizeof(path), "/");
    }

    /* The browser UI may send Windows backslash separators (e.g.
     * "D:\projects\demo"). Normalize to forward slashes before the cbm_is_dir
     * gate, exactly as the MCP repo_path handler and cbm_project_name_from_path
     * already do — otherwise a real D:/ directory is rejected (#548). */
    cbm_normalize_path_sep(path);

    if (!cbm_is_dir(path)) {
        replyf(c, 400, c->cors_json, "{\"error\":\"not a directory\"}");
        return;
    }

    cbm_dir_t *dir = cbm_opendir(path);
    if (!dir) {
        replyf(c, 403, c->cors_json, "{\"error\":\"cannot open directory\"}");
        return;
    }

    /* Build JSON response */
    char buf[32768];
    int pos = 0;
    http_appendf(buf, sizeof(buf), &pos, "{\"path\":\"%s\",\"dirs\":[", path);

    cbm_dirent_t *ent;
    int count = 0;
    while ((ent = cbm_readdir(dir)) != NULL) {
        /* Skip hidden dirs and . / .. */
        if (ent->name[0] == '.')
            continue;

        /* Check if it's actually a directory */
        char full[2048];
        snprintf(full, sizeof(full), "%s/%s", path, ent->name);
        if (!cbm_is_dir(full))
            continue;

        if (count > 0)
            buf[pos++] = ',';
        /* Escape directory name to prevent XSS (e.g., names with quotes/angle brackets) */
        {
            char esc[512];
            cbm_json_escape(esc, (int)sizeof(esc), ent->name);
            http_appendf(buf, sizeof(buf), &pos, "\"%s\"", esc);
        }
        if (pos >= (int)sizeof(buf)) {
            pos = (int)sizeof(buf) - 1;
        }
        count++;

        if (count >= 200)
            break; /* safety limit */
    }
    cbm_closedir(dir);

    /* Parent path — escape to prevent injection */
    char parent[1024];
    snprintf(parent, sizeof(parent), "%s", path);
    char *last_slash = strrchr(parent, '/');
    /* A Windows drive root "X:/" is its own parent (like POSIX "/"): truncating
     * at the slash would yield the bare drive spec "X:", which the next browse
     * resolves to the wrong directory and strands the user at the root (#548). */
    size_t parent_len = strlen(parent);
    bool is_drive_root = parent_len == 3 && parent[1] == ':' && parent[2] == '/';
    if (is_drive_root) {
        /* leave "X:/" unchanged */
    } else if (last_slash && last_slash != parent) {
        *last_slash = '\0';
    } else {
        snprintf(parent, sizeof(parent), "/");
    }

    {
        char esc_parent[2048];
        cbm_json_escape(esc_parent, (int)sizeof(esc_parent), parent);
        http_appendf(buf, sizeof(buf), &pos, "],\"parent\":\"%s\"", esc_parent);
        append_roots_json(buf, sizeof(buf), &pos);
        http_appendf(buf, sizeof(buf), &pos, "}");
    }
    replyf(c, 200, c->cors_json, "%s", buf);
}

/* ── ADR endpoints ────────────────────────────────────────────── */

/* GET /api/adr?project=X — get ADR content for a project */
static void handle_adr_get(ui_response_t *c, const cbm_http_req_t *req) {
    char name[256] = {0};
    if (!cbm_ui_http_query_param(req->query, "project", name, (int)sizeof(name)) ||
        name[0] == '\0') {
        replyf(c, 400, c->cors_json, "{\"error\":\"missing project\"}");
        return;
    }

    char db_path[1024];
    db_path_for_project(name, db_path, sizeof(db_path));

    cbm_store_t *store = cbm_store_open_path_query(db_path);
    if (!store) {
        replyf(c, 200, c->cors_json, "{\"has_adr\":false}");
        return;
    }

    cbm_adr_t adr;
    memset(&adr, 0, sizeof(adr));
    if (cbm_store_adr_get(store, name, &adr) == CBM_STORE_OK && adr.content) {
        /* Escape content for JSON — simple: replace quotes and newlines */
        size_t clen = strlen(adr.content);
        size_t buf_size = clen * 2 + 256;
        char *buf = malloc(buf_size);
        if (buf) {
            int pos = snprintf(buf, buf_size, "{\"has_adr\":true,\"content\":\"");
            for (size_t i = 0; i < clen && (size_t)pos < buf_size - 10; i++) {
                char ch = adr.content[i];
                if (ch == '"') {
                    buf[pos++] = '\\';
                    buf[pos++] = '"';
                } else if (ch == '\\') {
                    buf[pos++] = '\\';
                    buf[pos++] = '\\';
                } else if (ch == '\n') {
                    buf[pos++] = '\\';
                    buf[pos++] = 'n';
                } else if (ch == '\r') { /* skip */
                } else if (ch == '\t') {
                    buf[pos++] = '\\';
                    buf[pos++] = 't';
                } else {
                    buf[pos++] = ch;
                }
            }
            http_appendf(buf, buf_size, &pos, "\",\"updated_at\":\"%s\"}",
                         adr.updated_at ? adr.updated_at : "");
            replyf(c, 200, c->cors_json, "%s", buf);
            free(buf);
        } else {
            replyf(c, 500, c->cors, "oom");
        }
        cbm_store_adr_free(&adr);
    } else {
        replyf(c, 200, c->cors_json, "{\"has_adr\":false}");
    }
    cbm_store_close(store);
}

/* POST /api/adr — save ADR content. Body: {"project":"...","content":"..."} */
static void handle_adr_save(cbm_http_server_t *srv, ui_response_t *c, const cbm_http_req_t *req) {
    if (req->body_len == 0 || req->body_len > 16384) {
        replyf(c, 400, c->cors_json, "{\"error\":\"invalid body\"}");
        return;
    }

    yyjson_doc *doc = yyjson_read(req->body, req->body_len, 0);
    if (!doc) {
        replyf(c, 400, c->cors_json, "{\"error\":\"invalid json\"}");
        return;
    }

    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *v_proj = yyjson_obj_get(root, "project");
    yyjson_val *v_content = yyjson_obj_get(root, "content");
    if (!v_proj || !yyjson_is_str(v_proj) || !v_content || !yyjson_is_str(v_content)) {
        yyjson_doc_free(doc);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing project or content\"}");
        return;
    }

    const char *proj = yyjson_get_str(v_proj);
    const char *content = yyjson_get_str(v_content);

    if (srv->mutation_begin && !srv->mutation_begin(srv->mutation_context, proj)) {
        yyjson_doc_free(doc);
        replyf(c, 423, c->cors_json, "{\"error\":\"project is busy; retry after indexing\"}");
        return;
    }
    bool mutation_held = srv->mutation_begin != NULL;

    char db_path[1024];
    db_path_for_project(proj, db_path, sizeof(db_path));

    cbm_store_t *store = cbm_store_open_path(db_path);
    if (!store) {
        if (mutation_held) {
            srv->mutation_end(srv->mutation_context, proj);
        }
        yyjson_doc_free(doc);
        replyf(c, 500, c->cors_json, "{\"error\":\"cannot open store\"}");
        return;
    }

    int rc = cbm_store_adr_store(store, proj, content);
    cbm_store_close(store);
    if (mutation_held) {
        srv->mutation_end(srv->mutation_context, proj);
    }
    /* proj/content are owned by doc; keep it alive through both SQLite and
     * the mutation-end callback. */
    yyjson_doc_free(doc);

    if (rc == CBM_STORE_OK) {
        replyf(c, 200, c->cors_json, "{\"saved\":true}");
    } else {
        replyf(c, 500, c->cors_json, "{\"error\":\"save failed\"}");
    }
}

/* ── Background indexing ──────────────────────────────────────── */

static char g_binary_path[1024] = {0};

static bool copy_path(char *out, size_t outsz, const char *path) {
    if (!out || outsz == 0 || !path || !path[0]) {
        return false;
    }
    int n = snprintf(out, outsz, "%s", path);
    return n > 0 && (size_t)n < outsz;
}

#ifndef _WIN32
static bool is_executable_file(const char *path) {
    struct stat st;
    return path && stat(path, &st) == 0 && S_ISREG(st.st_mode) && access(path, X_OK) == 0;
}

static bool resolve_from_path(const char *name, char *out, size_t outsz) {
    const char *path = getenv("PATH");
    if (!name || !name[0] || strchr(name, '/') || !path || !path[0]) {
        return false;
    }

    const char *cur = path;
    while (*cur) {
        const char *colon = strchr(cur, ':');
        size_t dir_len = colon ? (size_t)(colon - cur) : strlen(cur);
        if (dir_len > 0 && dir_len < 900) {
            char candidate[1024];
            int n = snprintf(candidate, sizeof(candidate), "%.*s/%s", (int)dir_len, cur, name);
            if (n > 0 && (size_t)n < sizeof(candidate) && is_executable_file(candidate)) {
                return copy_path(out, outsz, candidate);
            }
        }
        if (!colon) {
            break;
        }
        cur = colon + 1;
    }
    return false;
}

static bool resolve_self_executable(char *out, size_t outsz) {
#if defined(__APPLE__)
    char buf[1024];
    uint32_t sz = sizeof(buf);
    if (_NSGetExecutablePath(buf, &sz) == 0 && buf[0]) {
        return copy_path(out, outsz, buf);
    }
    return false;
#elif defined(__FreeBSD__)
    /* No /proc by default on FreeBSD; ask the kernel for our own path. */
    char buf[1024];
    int mib[4] = {CTL_KERN, KERN_PROC, KERN_PROC_PATHNAME, -1};
    size_t cb = sizeof(buf);
    if (sysctl(mib, 4, buf, &cb, NULL, 0) == 0 && cb > 0) {
        return copy_path(out, outsz, buf);
    }
    return false;
#else
    char buf[1024];
    ssize_t len = readlink("/proc/self/exe", buf, sizeof(buf) - 1);
    if (len > 0) {
        buf[len] = '\0';
        return copy_path(out, outsz, buf);
    }
    return false;
#endif
}
#else
static bool resolve_self_executable(char *out, size_t outsz) {
    char *utf8 = cbm_module_path_utf8();
    if (!utf8) {
        return false;
    }
    bool ok = copy_path(out, outsz, utf8);
    free(utf8);
    return ok;
}
#endif

bool cbm_http_server_resolve_binary_path(const char *argv0, char *out, size_t outsz) {
    if (!out || outsz == 0) {
        return false;
    }
    out[0] = '\0';

#ifndef _WIN32
    if (argv0 && strchr(argv0, '/') && is_executable_file(argv0)) {
        return copy_path(out, outsz, argv0);
    }
    if (resolve_from_path(argv0, out, outsz)) {
        return true;
    }
#else
    if (argv0 && argv0[0]) {
        /* GetFileAttributesA reads argv0 through the ANSI code page and fails on
         * non-ASCII install paths, forcing a fallback that can mangle the path;
         * check wide so a valid non-ASCII argv0 is used verbatim. */
        wchar_t *wargv0 = cbm_utf8_to_wide(argv0);
        DWORD attrs = wargv0 ? GetFileAttributesW(wargv0) : INVALID_FILE_ATTRIBUTES;
        free(wargv0);
        if (attrs != INVALID_FILE_ATTRIBUTES && !(attrs & FILE_ATTRIBUTE_DIRECTORY)) {
            return copy_path(out, outsz, argv0);
        }
    }
#endif

#ifndef _WIN32
    /* #1204: never hand back a self-resolved path we have not confirmed is
     * executable. After an installer's atomic rename-over, the resolved image
     * path no longer exists (Linux readlink reads "<path> (deleted)"), and an
     * unvalidated return turns into a doomed worker spawn (ENOENT). */
    if (resolve_self_executable(out, outsz)) {
        if (is_executable_file(out)) {
            return true;
        }
#if defined(__linux__)
        /* Deleted image: the /proc/self/exe magic link still executes the
         * in-memory OLD build — the only spawn that satisfies the worker's
         * build-fingerprint gate (a rename-over leaves the on-disk path
         * holding a DIFFERENT build). Hand back the link, not the stale
         * path. Deliberately NOT the saved launch path: preferring it swaps
         * an ENOENT for a fingerprint refusal. */
        return copy_path(out, outsz, "/proc/self/exe");
#else
        /* macOS has no magic link. Fail closed: the supervisor logs
         * index.supervisor.no_self_path and indexing resumes after a daemon
         * restart, instead of spawning a missing or mismatched binary. */
        out[0] = '\0';
        return false;
#endif
    }
#else
    if (resolve_self_executable(out, outsz)) {
        return true;
    }
#endif
    return copy_path(out, outsz, argv0);
}

void cbm_http_server_set_binary_path(const char *path) {
    if (path) {
        /* Resolve into a local buffer first: `path` may alias g_binary_path
         * on a repeated call. Resolving in place first hits resolve's leading
         * out[0]='\0', which zeroes the shared buffer and silently discards
         * the very path we were asked to re-resolve — and the in-place write
         * is one reset-reorder away from an overlapping snprintf. */
        char resolved[sizeof(g_binary_path)];
        if (cbm_http_server_resolve_binary_path(path, resolved, sizeof(resolved))) {
            snprintf(g_binary_path, sizeof(g_binary_path), "%s", resolved);
        } else {
            g_binary_path[0] = '\0';
        }
    }
}

/* Execute through the daemon's shared job registry. The thread is retained in
 * its slot and joined before reuse/free; no detached operation can outlive the
 * daemon application that owns its callback context. */
static void *index_thread_fn(void *arg) {
    index_job_t *job = arg;
    char *project = cbm_project_name_with_override(job->root_path, job->project_name);
    cbm_log_info("ui.index.start", "project", project ? project : "", "path", job->root_path);
    cbm_http_server_t *server = job->server;
    int result = server && server->index_executor
                     ? server->index_executor(server->index_executor_context, job->root_path,
                                              job->project_name)
                     : -1;
    if (result != 0) {
        snprintf(job->error_msg, sizeof(job->error_msg), "daemon index operation failed");
        atomic_store(&job->status, 3);
    } else {
        atomic_store(&job->status, 2);
    }
    cbm_log(result == 0 ? CBM_LOG_INFO : CBM_LOG_ERROR, "ui.index.done", "project",
            project ? project : "", "path", job->root_path, "rc", result == 0 ? "ok" : "err", NULL);
    free(project);
    atomic_store_explicit(&job->completed, 1, memory_order_release);
    return NULL;
}

/* POST /api/index — body: {"root_path": "/abs/path", "project_name": "..."} */
static void handle_index_start(cbm_http_server_t *server, ui_response_t *c,
                               const cbm_http_req_t *req) {
    if (!server || !server->index_executor) {
        replyf(c, 503, c->cors_json, "{\"error\":\"daemon index coordinator unavailable\"}");
        return;
    }
    if (req->body_len == 0 || req->body_len > 4096) {
        replyf(c, 400, c->cors_json, "{\"error\":\"invalid body\"}");
        return;
    }

    yyjson_doc *doc = yyjson_read(req->body, req->body_len, 0);
    if (!doc) {
        replyf(c, 400, c->cors_json, "{\"error\":\"invalid json\"}");
        return;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *v_path = yyjson_obj_get(root, "root_path");
    if (!v_path || !yyjson_is_str(v_path)) {
        yyjson_doc_free(doc);
        replyf(c, 400, c->cors_json, "{\"error\":\"missing root_path\"}");
        return;
    }
    const char *rpath = yyjson_get_str(v_path);
    yyjson_val *v_project_name = yyjson_obj_get(root, "project_name");
    const char *project_name = yyjson_is_str(v_project_name) ? yyjson_get_str(v_project_name) : "";

    /* Check path exists */
    if (!cbm_is_dir(rpath)) {
        yyjson_doc_free(doc);
        replyf(c, 400, c->cors_json, "{\"error\":\"directory not found\"}");
        return;
    }

    /* Same workspace boundary the MCP indexing tool applies, through the same
     * function. This route used to check only that the path was a directory, so
     * it accepted roots the MCP path refused — an operator's boundary held on one
     * entry point and not the other. Canonicalize first: the policy is defined
     * over resolved paths, and a symlink would otherwise launder the verdict. */
    char canonical_root[INDEX_JOB_ROOT_CAP];
    char boundary_err[1024];
    if (!cbm_canonical_path(rpath, canonical_root, sizeof(canonical_root))) {
        yyjson_doc_free(doc);
        replyf(c, 400, c->cors_json, "{\"error\":\"cannot resolve root_path\"}");
        return;
    }
    if (!cbm_workspace_root_allowed(canonical_root, cbm_workspace_home_dir(),
                                    cbm_workspace_cache_dir(), getenv("CBM_ALLOWED_ROOT"),
                                    boundary_err, sizeof(boundary_err))) {
        yyjson_doc_free(doc);
        char escaped[1024];
        cbm_json_escape(escaped, (int)sizeof(escaped), boundary_err);
        replyf(c, 403, c->cors_json, "{\"error\":\"%s\"}", escaped);
        return;
    }
    /* The job carries exactly the string the checks above ran on. The field
     * has the resolved buffer's capacity, so a resolved path always fits; the
     * check keeps a resized field from ever handing the worker a cut-off path
     * instead of the one that was checked. */
    if (strlen(canonical_root) >= INDEX_JOB_ROOT_CAP) {
        yyjson_doc_free(doc);
        replyf(c, 400, c->cors_json, "{\"error\":\"root_path too long\"}");
        return;
    }

    /* Find free job slot */
    int slot = -1;
    for (int i = 0; i < MAX_INDEX_JOBS; i++) {
        int st = atomic_load(&server->index_jobs[i].status);
        bool reusable =
            !server->index_jobs[i].thread_started ||
            atomic_load_explicit(&server->index_jobs[i].completed, memory_order_acquire);
        if ((st == 0 || st == 2 || st == 3) && reusable) {
            slot = i;
            break;
        }
    }
    if (slot < 0) {
        yyjson_doc_free(doc);
        replyf(c, 429, c->cors_json, "{\"error\":\"all index slots busy\"}");
        return;
    }

    index_job_t *job = &server->index_jobs[slot];
    if (job->thread_started) {
        if (cbm_thread_join(&job->thread) != 0) {
            replyf(c, 503, c->cors_json, "{\"error\":\"index worker unavailable\"}");
            return;
        }
        job->thread_started = false;
    }
    job->server = server;
    snprintf(job->root_path, sizeof(job->root_path), "%s", canonical_root);
    snprintf(job->project_name, sizeof(job->project_name), "%s", project_name);
    job->error_msg[0] = '\0';
    atomic_store(&job->status, 1);
    atomic_store_explicit(&job->completed, 0, memory_order_release);
    yyjson_doc_free(doc);

    /* Spawn background thread */
    if (cbm_thread_create(&job->thread, 0, index_thread_fn, job) != 0) {
        atomic_store(&job->status, 3);
        atomic_store_explicit(&job->completed, 1, memory_order_release);
        snprintf(job->error_msg, sizeof(job->error_msg), "thread creation failed");
        replyf(c, 500, c->cors_json, "{\"error\":\"thread creation failed\"}");
        return;
    }
    job->thread_started = true;

    /* The reply names the stored root; escape it as the status listing does,
     * or a quote or backslash in the path ends the JSON string early. */
    char esc_path[JSON_ESCAPE_MAX_EXPANSION * INDEX_JOB_ROOT_CAP];
    cbm_json_escape(esc_path, (int)sizeof(esc_path), job->root_path);
    replyf(c, 202, c->cors_json, "{\"status\":\"indexing\",\"slot\":%d,\"path\":\"%s\"}", slot,
           esc_path);
}

/* Append src JSON-escaped, under http_appendf's clamp contract: once *pos has
 * reached bufsz nothing more is written. */
static void http_append_json_escaped(char *buf, size_t bufsz, int *pos, const char *src) {
    if (*pos < 0) {
        return;
    }
    if ((size_t)*pos >= bufsz) {
        *pos = (int)bufsz;
        return;
    }
    *pos += cbm_json_escape(buf + *pos, (int)(bufsz - (size_t)*pos), src);
}

/* GET /api/index-status — returns status of all index jobs */
static void handle_index_status(cbm_http_server_t *server, ui_response_t *c) {
    /* Size the body for a full table: every slot's framing plus its root and
     * error message at the widest escape. A fixed 2 KB stack buffer used to
     * clamp here, so one long resolved root (the field holds 4 KB) came back
     * as a cut JSON body with status 200. The append helpers keep clamping,
     * so this calculation is not the only thing keeping pos in range. */
    size_t buf_size = 2 + (size_t)MAX_INDEX_JOBS * (INDEX_STATUS_ENTRY_FRAMING +
                                                    JSON_ESCAPE_MAX_EXPANSION *
                                                        (INDEX_JOB_ROOT_CAP + INDEX_JOB_ERROR_CAP));
    char *buf = cbm_alloc(CBM_MEM_CLASS_OTHER, buf_size);
    if (!buf) {
        replyf(c, 500, c->cors_json, "{\"error\":\"oom\"}");
        return;
    }
    int pos = 0;
    http_appendf(buf, buf_size, &pos, "[");
    for (int i = 0; i < MAX_INDEX_JOBS; i++) {
        int st = atomic_load(&server->index_jobs[i].status);
        if (st == 0)
            continue;
        if (pos > 1)
            http_appendf(buf, buf_size, &pos, ",");
        const char *ss = st == 1 ? "indexing" : st == 2 ? "done" : "error";
        /* Both fields are free-form, so escape them — a quote in a path would
         * otherwise end its JSON string early. */
        http_appendf(buf, buf_size, &pos, "{\"slot\":%d,\"status\":\"%s\",\"path\":\"", i, ss);
        http_append_json_escaped(buf, buf_size, &pos, server->index_jobs[i].root_path);
        http_appendf(buf, buf_size, &pos, "\",\"error\":\"");
        http_append_json_escaped(buf, buf_size, &pos,
                                 st == 3 ? server->index_jobs[i].error_msg : "");
        http_appendf(buf, buf_size, &pos, "\"}");
    }
    http_appendf(buf, buf_size, &pos, "]");
    if ((size_t)pos >= buf_size) {
        pos = (int)buf_size - 1;
    }
    buf[pos] = '\0';
    reply_buf(c, 200, c->cors_json, buf, (size_t)pos);
    cbm_free(CBM_MEM_CLASS_OTHER, buf);
}

static void unwatch_project(cbm_http_server_t *srv, const char *name) {
    if (srv && srv->watcher) {
        cbm_watcher_unwatch(srv->watcher, name);
    }
}

/* DELETE /api/project?name=X — deletes the .db file */
static void handle_delete_project(cbm_http_server_t *srv, ui_response_t *c,
                                  const cbm_http_req_t *req) {
    char name[256] = {0};
    if (!cbm_ui_http_query_param(req->query, "name", name, (int)sizeof(name)) || name[0] == '\0') {
        replyf(c, 400, c->cors_json, "{\"error\":\"missing name\"}");
        return;
    }

    char db_path[1024];
    db_path_for_project(name, db_path, sizeof(db_path));
    if (db_path[0] == '\0') {
        replyf(c, 404, c->cors_json, "{\"error\":\"project not found\"}");
        return;
    }

    if (srv->mutation_begin && !srv->mutation_begin(srv->mutation_context, name)) {
        replyf(c, 423, c->cors_json, "{\"error\":\"project is busy; retry after indexing\"}");
        return;
    }
    bool mutation_held = srv->mutation_begin != NULL;

    if (unlink(db_path) != 0) {
        if (errno == ENOENT) {
            unwatch_project(srv, name);
            if (mutation_held) {
                srv->mutation_end(srv->mutation_context, name);
            }
            replyf(c, 404, c->cors_json, "{\"error\":\"project not found\"}");
            return;
        }
        if (mutation_held) {
            srv->mutation_end(srv->mutation_context, name);
        }
        replyf(c, 500, c->cors_json, "{\"error\":\"failed to delete\"}");
        return;
    }

    /* Also remove WAL and SHM files if they exist */
    char wal_path[1040], shm_path[1040];
    snprintf(wal_path, sizeof(wal_path), "%s-wal", db_path);
    snprintf(shm_path, sizeof(shm_path), "%s-shm", db_path);
    (void)unlink(wal_path);
    (void)unlink(shm_path);

    unwatch_project(srv, name);
    cbm_log_info("ui.project.deleted", "name", name);
    if (mutation_held) {
        srv->mutation_end(srv->mutation_context, name);
    }
    replyf(c, 200, c->cors_json, "{\"deleted\":true}");
}

/* GET /api/project-health?name=X — database and live watcher state */
static void handle_project_health(ui_response_t *c, const cbm_http_req_t *req,
                                  cbm_http_server_t *srv) {
    char name[256] = {0};
    if (!cbm_ui_http_query_param(req->query, "name", name, (int)sizeof(name)) || name[0] == '\0') {
        replyf(c, 400, c->cors_json, "{\"error\":\"missing name\"}");
        return;
    }

    char db_path[1024];
    db_path_for_project(name, db_path, sizeof(db_path));

    yyjson_mut_doc *doc = yyjson_mut_doc_new(cbm_json_writer_allocator());
    yyjson_mut_val *root = doc ? yyjson_mut_obj(doc) : NULL;
    if (!doc || !root) {
        yyjson_mut_doc_free(doc);
        replyf(c, 500, c->cors_json, "{\"error\":\"out of memory\"}");
        return;
    }
    yyjson_mut_doc_set_root(doc, root);

    cbm_watcher_project_status_t watch = cbm_watcher_project_status(srv->watcher, name);
    yyjson_mut_obj_add_bool(doc, root, "watch_registered", watch.registered);
    yyjson_mut_obj_add_bool(doc, root, "watcher_running", watch.running);

    cbm_project_t project = {0};
    if (!cbm_file_exists(db_path)) {
        yyjson_mut_obj_add_str(doc, root, "status", "missing");
    } else {
        cbm_store_t *store = cbm_store_open_path_query(db_path);
        if (!store) {
            yyjson_mut_obj_add_str(doc, root, "status", "corrupt");
            yyjson_mut_obj_add_str(doc, root, "reason", "cannot open");
        } else {
            yyjson_mut_obj_add_str(doc, root, "status", "healthy");
            yyjson_mut_obj_add_int(doc, root, "nodes", cbm_store_count_nodes(store, name));
            yyjson_mut_obj_add_int(doc, root, "edges", cbm_store_count_edges(store, name));
            yyjson_mut_obj_add_int(doc, root, "size_bytes", cbm_file_size(db_path));
            (void)cbm_store_get_project(store, name, &project);
            cbm_store_close(store);
        }
    }
    if (project.indexed_at && project.indexed_at[0]) {
        yyjson_mut_obj_add_strcpy(doc, root, "indexed_at", project.indexed_at);
    } else {
        yyjson_mut_obj_add_null(doc, root, "indexed_at");
    }
    cbm_project_free_fields(&project);

    char *json = yyjson_mut_write_opts(doc, 0, cbm_json_writer_allocator(), NULL, NULL);
    yyjson_mut_doc_free(doc);
    if (json) {
        replyf(c, 200, c->cors_json, "%s", json);
        cbm_free(CBM_MEM_CLASS_OTHER, json);
    } else {
        replyf(c, 500, c->cors_json, "{\"error\":\"out of memory\"}");
    }
}

/* ── CBM Atlas data services (tree, symbol, flows) ────────────── */

/* Open the query store for ?project=... or reply with the right error.
 * Returns NULL after replying. */
cbm_store_t *atlas_open_project(ui_response_t *c, const cbm_http_req_t *req, char *project,
                                size_t project_cap) {
    if (!cbm_ui_http_query_param(req->query, "project", project, (int)project_cap) ||
        project[0] == '\0') {
        replyf(c, 400, c->cors_json, "{\"error\":\"missing project parameter\"}");
        return NULL;
    }
    char db_path[1024];
    db_path_for_project(project, db_path, sizeof(db_path));
    if (!cbm_file_exists(db_path)) {
        replyf(c, 404, c->cors_json, "{\"error\":\"project not found\"}");
        return NULL;
    }
    cbm_store_t *store = cbm_store_open_path_query(db_path);
    if (!store)
        replyf(c, 500, c->cors_json, "{\"error\":\"cannot open store\"}");
    return store;
}

void atlas_reply_json(ui_response_t *c, char *json, int missing_status, const char *missing_body) {
    if (!json) {
        replyf(c, missing_status, c->cors_json, "%s", missing_body);
        return;
    }
    replyf(c, 200, c->cors_json, "%s", json);
    cbm_free(CBM_MEM_CLASS_OTHER, json);
}

/* ── Handle JSON-RPC request ──────────────────────────────────── */

static yyjson_val *json_unique_member(yyjson_val *object, const char *name) {
    if (!yyjson_is_obj(object))
        return NULL;
    yyjson_val *found = NULL;
    size_t index, maximum;
    yyjson_val *key, *value;
    yyjson_obj_foreach(object, index, maximum, key, value) {
        if (strcmp(yyjson_get_str(key), name) == 0) {
            if (found)
                return NULL;
            found = value;
        }
    }
    return found;
}

/* Tools the browser may call through /rpc: the read-only query surface and
 * nothing that mutates the index. Writes (index_repository, delete_project,
 * ingest_traces, manage_adr updates) stay on the dedicated /api routes or the
 * MCP transport, where the daemon's mutation guard applies. CBM Atlas is the
 * human's window on the graph; this list is what that window may see. */
static const char *const UI_RPC_READ_TOOLS[] = {
    "list_projects", "get_code_snippet", "get_graph_schema",     "search_graph",
    "search_code",   "trace_path",       "trace_call_path",      "get_architecture",
    "query_graph",   "detect_changes",   "check_index_coverage", "index_status",
};

static bool rpc_tool_is_read_only(const char *name) {
    for (size_t i = 0; i < sizeof(UI_RPC_READ_TOOLS) / sizeof(UI_RPC_READ_TOOLS[0]); i++) {
        if (strcmp(name, UI_RPC_READ_TOOLS[i]) == 0)
            return true;
    }
    return false;
}

/* manage_adr is read-only only in its "get" (the default) and "sections"
 * modes; anything else writes the document and is refused here. A duplicated
 * or non-string "mode" is ambiguous and refused the same way. */
static bool rpc_manage_adr_is_read(yyjson_val *params) {
    yyjson_val *arguments = json_unique_member(params, "arguments");
    if (!arguments)
        /* Only an absent arguments member defaults to "get". A duplicate is ambiguous. */
        return yyjson_obj_get(params, "arguments") == NULL;
    if (!yyjson_is_obj(arguments))
        return false;
    bool mode_seen = false;
    size_t index, maximum;
    yyjson_val *key, *value;
    yyjson_obj_foreach(arguments, index, maximum, key, value) {
        if (strcmp(yyjson_get_str(key), "mode") != 0)
            continue;
        if (mode_seen || !yyjson_is_str(value))
            return false;
        mode_seen = true;
        const char *mode_text = yyjson_get_str(value);
        if (strcmp(mode_text, "get") != 0 && strcmp(mode_text, "sections") != 0)
            return false;
    }
    return true;
}

static bool rpc_is_allowed_for_ui(const char *body, size_t body_len, bool read_only) {
    yyjson_doc *document = yyjson_read(body, body_len, 0);
    if (!document)
        return false;
    yyjson_val *root = yyjson_doc_get_root(document);
    yyjson_val *method = json_unique_member(root, "method");
    yyjson_val *params = json_unique_member(root, "params");
    yyjson_val *name = json_unique_member(params, "name");
    const char *method_text = yyjson_is_str(method) ? yyjson_get_str(method) : NULL;
    const char *name_text = yyjson_is_str(name) ? yyjson_get_str(name) : NULL;
    bool allowed = false;
    if (method_text && strcmp(method_text, "tools/call") == 0 && name_text) {
        /* Worktree diff can hydrate partial clones and invoke clean filters.
         * Standalone permits reads of the existing graph only. */
        if (rpc_tool_is_read_only(name_text))
            allowed = !read_only || strcmp(name_text, "detect_changes") != 0;
        else if (strcmp(name_text, "manage_adr") == 0)
            allowed = rpc_manage_adr_is_read(params);
    }
    yyjson_doc_free(document);
    return allowed;
}

static void handle_rpc(cbm_http_server_t *srv, ui_response_t *c, const cbm_http_req_t *req) {
    if (req->body_len == 0 || req->body_len > MAX_BODY_SIZE || !req->body) {
        replyf(c, 400, c->cors_json,
               "{\"jsonrpc\":\"2.0\",\"error\":{\"code\":-32600,"
               "\"message\":\"invalid request size\"},\"id\":null}");
        return;
    }

    if (!rpc_is_allowed_for_ui(req->body, req->body_len, srv->read_only)) {
        replyf(c, 403, c->cors_json,
               "{\"jsonrpc\":\"2.0\",\"error\":{\"code\":-32601,"
               "\"message\":\"UI RPC method is not allowed\"},\"id\":null}");
        return;
    }

    /* Keep a standalone request scope open before checking stop_flag. A
     * concurrent stop either sees this scope or the check prevents dispatch.
     * Nested MCP scopes preserve cancellation set before the handler begins. */
    if (srv->read_only) {
        if (!cbm_mcp_server_request_scope_begin(srv->mcp)) {
            replyf(c, 503, c->cors_json, "%s", "{\"error\":\"RPC scope unavailable\"}");
            return;
        }
        if (atomic_load(&srv->stop_flag)) {
            cbm_mcp_server_request_scope_end(srv->mcp);
            return;
        }
    }

    /* req->body is NUL-terminated by the transport */
    char *response = cbm_mcp_server_handle(srv->mcp, req->body);
    if (srv->read_only)
        cbm_mcp_server_request_scope_end(srv->mcp);

    if (response) {
        replyf(c, 200, c->cors_json, "%s", response);
        free(response);
    } else {
        replyf(c, 204, c->cors, "%s", "");
    }
}

/* ── Request dispatch ─────────────────────────────────────────── */

/* True when the Host header names the loopback interface and exact port the
 * server binds to. Anything else means the request reached us under a
 * name that is not loopback — a rebinding DNS host or a proxy pointed at the
 * local port — which is the DNS-rebinding / cross-site vector against a
 * localhost-only service. */
static bool host_is_this_server(const char *host, int port) {
    char expected[128];
    int length = snprintf(expected, sizeof(expected), "127.0.0.1:%d", port);
    if (length > 0 && (size_t)length < sizeof(expected) && strcmp(host, expected) == 0)
        return true;
    length = snprintf(expected, sizeof(expected), "localhost:%d", port);
    return length > 0 && (size_t)length < sizeof(expected) && strcmp(host, expected) == 0;
}

static bool route_is_protected(const char *path) {
    return strcmp(path, "/api") == 0 || strncmp(path, "/api/", 5) == 0 || strcmp(path, "/rpc") == 0;
}

static bool content_type_is_json(const char *content_type) {
    static const char json_type[] = "application/json";
    size_t type_length = sizeof(json_type) - 1;
    if (strlen(content_type) < type_length)
        return false;
    for (size_t i = 0; i < type_length; i++) {
        if (tolower((unsigned char)content_type[i]) != json_type[i])
            return false;
    }
    const char *suffix = content_type + type_length;
    while (*suffix == ' ' || *suffix == '\t')
        suffix++;
    return *suffix == '\0' || *suffix == ';';
}

static int readiness_hex_nibble(char value) {
    if (value >= '0' && value <= '9') {
        return value - '0';
    }
    if (value >= 'a' && value <= 'f') {
        return value - 'a' + 10;
    }
    return -1;
}

static bool readiness_hex_decode(const char *hex, uint8_t out[CBM_SHA256_DIGEST_LEN]) {
    if (!hex || strlen(hex) != CBM_SHA256_HEX_LEN) {
        return false;
    }
    for (size_t i = 0; i < CBM_SHA256_DIGEST_LEN; i++) {
        int high = readiness_hex_nibble(hex[i * 2U]);
        int low = readiness_hex_nibble(hex[i * 2U + 1U]);
        if (high < 0 || low < 0) {
            return false;
        }
        out[i] = (uint8_t)((high << 4) | low);
    }
    return true;
}

static void readiness_hex_encode(const uint8_t bytes[CBM_SHA256_DIGEST_LEN],
                                 char out[CBM_SHA256_HEX_LEN + 1U]) {
    static const char hex[] = "0123456789abcdef";
    for (size_t i = 0; i < CBM_SHA256_DIGEST_LEN; i++) {
        out[i * 2U] = hex[bytes[i] >> 4];
        out[i * 2U + 1U] = hex[bytes[i] & 0x0fU];
    }
    out[CBM_SHA256_HEX_LEN] = '\0';
}

static void handle_ui_readiness(cbm_http_server_t *srv, ui_response_t *c,
                                const cbm_http_req_t *req) {
    if (!srv->readiness_secret_set) {
        replyf(c, 503, "Cache-Control: no-store\r\n", "%s", "readiness proof unavailable");
        return;
    }
    char challenge_hex[CBM_SHA256_HEX_LEN + 1U];
    uint8_t challenge[CBM_SHA256_DIGEST_LEN];
    static const char prefix[] = "challenge=";
    if (strncmp(req->query, prefix, sizeof(prefix) - 1U) != 0 ||
        strlen(req->query) != sizeof(prefix) - 1U + CBM_SHA256_HEX_LEN) {
        replyf(c, 400, "Cache-Control: no-store\r\n", "%s", "invalid challenge");
        return;
    }
    memcpy(challenge_hex, req->query + sizeof(prefix) - 1U, CBM_SHA256_HEX_LEN);
    challenge_hex[CBM_SHA256_HEX_LEN] = '\0';
    if (!readiness_hex_decode(challenge_hex, challenge)) {
        cbm_secure_zero(challenge, sizeof(challenge));
        replyf(c, 400, "Cache-Control: no-store\r\n", "%s", "invalid challenge");
        return;
    }
    uint8_t proof[CBM_SHA256_DIGEST_LEN];
    char proof_hex[CBM_SHA256_HEX_LEN + 1U];
    cbm_hmac_sha256(srv->readiness_secret, sizeof(srv->readiness_secret), challenge,
                    sizeof(challenge), proof);
    readiness_hex_encode(proof, proof_hex);
    replyf(c, 200,
           "Content-Type: text/plain; charset=utf-8\r\n"
           "Cache-Control: no-store\r\n"
           "X-Content-Type-Options: nosniff\r\n",
           "%s", proof_hex);
    cbm_secure_zero(challenge, sizeof(challenge));
    cbm_secure_zero(proof, sizeof(proof));
    cbm_secure_zero(proof_hex, sizeof(proof_hex));
}

static bool request_passes_http_security(cbm_http_server_t *srv, ui_response_t *c,
                                         const cbm_http_req_t *req) {
    if (req->http_minor == 1 && req->host[0] == '\0') {
        replyf(c, 400, "", "%s", "{\"error\":\"Host header required\"}");
        return false;
    }
    if (req->host[0] != '\0' && !host_is_this_server(req->host, srv->port)) {
        replyf(c, 403, "", "%s", "{\"error\":\"forbidden host\"}");
        return false;
    }
    if (req->origin[0] != '\0' &&
        (req->host[0] == '\0' || !origin_is_same_server(req->origin, srv->port) ||
         !origin_matches_host(req->origin, req->host, srv->port))) {
        replyf(c, 403, "", "%s", "{\"error\":\"forbidden origin\"}");
        return false;
    }
    update_cors(c, req, srv->port, srv->read_only);
    bool is_post = strcmp(req->method, "POST") == 0;
    if (route_is_protected(req->path) && is_post && !content_type_is_json(req->content_type)) {
        replyf(c, 415, c->cors_json, "%s", "{\"error\":\"application/json required\"}");
        return false;
    }
    return true;
}

/* A NULL query selects the summary. An empty query still selects links. */
extern void mori_ui_xrepo_reply(const char *cache, const char *query, cbm_ui_http_reply_fn reply,
                                void *context, const char *headers, int deadline_ms);
extern void mori_ui_layout_reply(const char *cache, const char *query, cbm_ui_http_reply_fn reply,
                                 void *context, const char *headers, int deadline_ms);
extern void mori_ui_source_reply(int route, const char *cache, const char *query,
                                 cbm_ui_http_reply_fn reply, void *context,
                                 const char *json_headers, const char *html_headers,
                                 int deadline_ms);

static void handle_source(ui_response_t *c, const cbm_http_req_t *req,
                          mori_ui_source_route_t route) {
    const char *cache = cbm_resolve_cache_dir();
    mori_ui_source_reply(route, cache ? cache : cbm_tmpdir(), req->query, c->send, c->context,
                         c->cors_json, c->cors_html, c->send_deadline_ms);
}

/* Graph query routes, served by Rust (src/ui/atlas) and named by path. */
extern void mori_ui_atlas_reply(const char *route, const char *cache, const char *query,
                                cbm_ui_http_reply_fn reply, void *context, const char *headers,
                                int deadline_ms);

static void atlas_reply(ui_response_t *c, const cbm_http_req_t *req, const char *route) {
    const char *cache = cbm_resolve_cache_dir();
    mori_ui_atlas_reply(route, cache ? cache : cbm_tmpdir(), req->query, c->send, c->context,
                        c->cors_json, c->send_deadline_ms);
}

void cbm_http_server_dispatch(cbm_http_server_t *srv, const cbm_http_req_t *req,
                              cbm_ui_http_reply_fn reply, void *context) {
    ui_response_t response = {.send = reply, .context = context};
    ui_response_t *c = &response;
    if (atomic_load(&srv->stop_flag) || !request_passes_http_security(srv, c, req))
        return;

    const cbm_ui_route_t route = cbm_ui_route_select(req->method, req->path, srv->read_only);
    switch (route) {
    case UI_ROUTE_PREFLIGHT:
        replyf(c, 204, c->cors, "%s", "");
        return;
    case UI_ROUTE_HOME:
        serve_ui_home(c);
        return;
    case UI_ROUTE_CONFIG:
        mori_ui_runtime_config_reply(srv->port, req, c->send, c->context, c->send_deadline_ms);
        return;
    case UI_ROUTE_READINESS:
        handle_ui_readiness(srv, c, req);
        return;
    case UI_ROUTE_RPC:
        handle_rpc(srv, c, req);
        return;
    case UI_ROUTE_LAYOUT: {
        const char *cache = cbm_resolve_cache_dir();
        mori_ui_layout_reply(cache ? cache : cbm_tmpdir(), req->query, c->send, c->context,
                             c->cors_json, c->send_deadline_ms);
        return;
    }
    case UI_ROUTE_XREPO_SUMMARY:
    case UI_ROUTE_XREPO_LINKS: {
        const char *cache = cbm_resolve_cache_dir();
        const char *query = route == UI_ROUTE_XREPO_LINKS ? req->query : NULL;
        mori_ui_xrepo_reply(cache ? cache : cbm_tmpdir(), query, c->send, c->context,
                            c->cors_json, c->send_deadline_ms);
        return;
    }
    case UI_ROUTE_TREE:
        atlas_reply(c, req, "tree");
        return;
    case UI_ROUTE_SYMBOL_HISTORY:
        handle_source(c, req, MORI_UI_SOURCE_SYMBOL_HISTORY);
        return;
    case UI_ROUTE_WHO:
        handle_source(c, req, MORI_UI_SOURCE_WHO);
        return;
    case UI_ROUTE_SYMBOL:
        atlas_reply(c, req, "symbol");
        return;
    case UI_ROUTE_METRICS:
        handle_source(c, req, MORI_UI_SOURCE_METRICS);
        return;
    case UI_ROUTE_WHY:
        handle_source(c, req, MORI_UI_SOURCE_WHY);
        return;
    case UI_ROUTE_HANDOUT:
        handle_source(c, req, MORI_UI_SOURCE_HANDOUT);
        return;
    case UI_ROUTE_BLAST:
        atlas_reply(c, req, "blast");
        return;
    case UI_ROUTE_BRIDGES:
        atlas_reply(c, req, "bridges");
        return;
    case UI_ROUTE_SCENT:
        atlas_reply(c, req, "scent");
        return;
    case UI_ROUTE_TRACE:
        atlas_reply(c, req, "trace");
        return;
    case UI_ROUTE_REPOSITORY_MAP:
        atlas_reply(c, req, "repository-map");
        return;
    case UI_ROUTE_IMPACT_ANALYSIS:
        handle_source(c, req, MORI_UI_SOURCE_IMPACT_ANALYSIS);
        return;
    case UI_ROUTE_IMPACT:
        atlas_reply(c, req, "impact");
        return;
    case UI_ROUTE_FLOWS:
        atlas_reply(c, req, "flows");
        return;
    case UI_ROUTE_FLOW:
        atlas_reply(c, req, "flow");
        return;
    case UI_ROUTE_REPO_INFO:
        handle_repo_info(c, req);
        return;
    case UI_ROUTE_INDEX:
        handle_index_start(srv, c, req);
        return;
    case UI_ROUTE_INDEX_STATUS:
        handle_index_status(srv, c);
        return;
    case UI_ROUTE_UI_CONFIG:
        mori_ui_config_reply(CBM_VERSION, req, c->send, c->context, c->cors_json,
                             c->send_deadline_ms);
        return;
    case UI_ROUTE_DELETE_PROJECT:
        handle_delete_project(srv, c, req);
        return;
    case UI_ROUTE_BROWSE:
        handle_browse(c, req);
        return;
    case UI_ROUTE_ADR_GET:
        handle_adr_get(c, req);
        return;
    case UI_ROUTE_ADR_SAVE:
        handle_adr_save(srv, c, req);
        return;
    case UI_ROUTE_PROJECT_HEALTH:
        handle_project_health(c, req, srv);
        return;
    case UI_ROUTE_PROCESSES:
        handle_processes(c);
        return;
    case UI_ROUTE_AGENT_EVENTS:
        mori_ui_agent_events_reply(req, c->send, c->context, c->cors_json, c->send_deadline_ms);
        return;
    case UI_ROUTE_LOGS:
        mori_ui_logs_reply(req, c->send, c->context, c->cors_json, c->send_deadline_ms);
        return;
    case UI_ROUTE_UI_LOG_POST:
    case UI_ROUTE_UI_LOG_GET:
        mori_ui_log_reply(req, c->send, c->context, c->cors_json, c->send_deadline_ms);
        return;
    case UI_ROUTE_ASSET:
        if (serve_embedded(c, req->path))
            return;
        break;
    case UI_ROUTE_NOT_FOUND:
        break;
    }
    replyf(c, 404, c->cors, "not found");
}

/* ── Public API ───────────────────────────────────────────────── */

static char *http_read_only_index_rejected(void *context, const char *repo_path,
                                           const char *args_json, bool async) {
    (void)context;
    (void)repo_path;
    (void)args_json;
    (void)async;
    return cbm_mcp_text_result("UI RPC indexing is disabled; use the coordinated /api/index route",
                               true);
}

static cbm_http_server_t *http_server_new(int port, bool read_only) {
    cbm_http_server_t *srv = calloc(1, sizeof(*srv));
    if (!srv)
        return NULL;

    srv->port = port;
    srv->read_only = read_only;
    atomic_init(&srv->stop_flag, 0);
    atomic_init(&srv->run_state, HTTP_RUN_IDLE);

    /* Create a dedicated MCP server for HTTP (own SQLite connection) */
    srv->mcp = cbm_mcp_server_new(NULL);
    if (!srv->mcp) {
        cbm_log_error("ui.http.mcp_fail", "reason", "cannot create MCP instance");
        free(srv);
        return NULL;
    }
    cbm_mcp_server_set_background_tasks(srv->mcp, false);
    cbm_mcp_server_set_index_executor(srv->mcp, http_read_only_index_rejected, srv);

    /* The transport binds to IPv4 loopback. */
    srv->listener = mori_ui_http_bind(port);
    if (!srv->listener) {
        char port_str[16];
        snprintf(port_str, sizeof(port_str), "%d", port);
        cbm_log_warn("ui.unavailable", "port", port_str, "reason", "in_use", "hint",
                     "use --port=N to override");
        cbm_mcp_server_free(srv->mcp);
        free(srv);
        return NULL;
    }

    srv->port = mori_ui_http_port(srv->listener);
    srv->listener_ok = true;

    /* Standalone startup must reach its signal wait even if stderr blocks. */
    if (!read_only) {
        char port_str[16];
        snprintf(port_str, sizeof(port_str), "%d", srv->port);
        char url[64];
        snprintf(url, sizeof(url), "http://127.0.0.1:%d", srv->port);
        cbm_log_info("ui.serving", "url", url, "port", port_str);
    }

    return srv;
}

cbm_http_server_t *cbm_http_server_new(int port) {
    return http_server_new(port, false);
}

cbm_http_server_t *cbm_http_server_new_read_only(int port) {
    return http_server_new(port, true);
}

bool cbm_http_server_free(cbm_http_server_t *srv) {
    if (!srv)
        return true;
    int run_state = atomic_load_explicit(&srv->run_state, memory_order_acquire);
    if (run_state == HTTP_RUN_SCHEDULED || run_state == HTTP_RUN_RUNNING)
        return false;
    for (int i = 0; i < MAX_INDEX_JOBS; i++) {
        if (srv->index_jobs[i].thread_started) {
            if (!atomic_load_explicit(&srv->index_jobs[i].completed, memory_order_acquire))
                return false;
            if (cbm_thread_join(&srv->index_jobs[i].thread) != 0)
                return false;
            srv->index_jobs[i].thread_started = false;
        }
    }
    if (!mori_ui_http_free(srv->listener))
        return false;
    cbm_atlas_impact_analysis_shutdown();
    cbm_mcp_server_free(srv->mcp);
    cbm_ui_log_close();
    cbm_secure_zero(srv->readiness_secret, sizeof(srv->readiness_secret));
    free(srv);
    return true;
}

void cbm_http_server_stop(cbm_http_server_t *srv) {
    if (srv) {
        atomic_store(&srv->stop_flag, 1);
        if (srv->read_only) {
            (void)cbm_mcp_server_cancel_active(srv->mcp);
            cbm_atlas_impact_analysis_cancel();
        }
        mori_ui_http_stop(srv->listener);
    }
}

bool cbm_http_server_schedule_run(cbm_http_server_t *srv) {
    if (!srv || !srv->listener_ok)
        return false;
    int expected = HTTP_RUN_IDLE;
    return atomic_compare_exchange_strong_explicit(&srv->run_state, &expected, HTTP_RUN_SCHEDULED,
                                                   memory_order_acq_rel, memory_order_acquire);
}

bool cbm_http_server_cancel_scheduled_run(cbm_http_server_t *srv) {
    if (!srv)
        return false;
    int expected = HTTP_RUN_SCHEDULED;
    return atomic_compare_exchange_strong_explicit(&srv->run_state, &expected, HTTP_RUN_IDLE,
                                                   memory_order_acq_rel, memory_order_acquire);
}

#ifndef _WIN32
static bool standalone_git_cancelled(void *context) {
    cbm_http_server_t *srv = context;
    return atomic_load(&srv->stop_flag) != 0;
}
#endif

static void rust_dispatch(void *context, const cbm_http_req_t *req, cbm_ui_http_reply_fn reply,
                          void *reply_context) {
    cbm_http_server_dispatch(context, req, reply, reply_context);
}

static void rust_finish_request(void *context, const cbm_http_req_t *req, int status,
                                int64_t elapsed_ms, size_t response_bytes) {
    (void)context;
    if (req || status > 0)
        cbm_log_http_request("graph_ui", req ? req->method : "", req ? req->path : "", status,
                             elapsed_ms, req ? req->body_len : 0, response_bytes);
    cbm_mem_class_flush_thread();
}

void cbm_http_server_run(cbm_http_server_t *srv) {
    if (!srv)
        return;
    int expected = HTTP_RUN_SCHEDULED;
    if (!atomic_compare_exchange_strong_explicit(&srv->run_state, &expected, HTTP_RUN_RUNNING,
                                                 memory_order_acq_rel, memory_order_acquire))
        return;
    if (!srv->listener_ok) {
        cbm_mem_class_flush_thread();
        atomic_store_explicit(&srv->run_state, HTTP_RUN_COMPLETED, memory_order_release);
        return;
    }

#ifndef _WIN32
    if (srv->read_only)
        cbm_git_context_set_capture_cancel(standalone_git_cancelled, srv);
#endif
    mori_ui_http_run(srv->listener, srv, rust_dispatch, rust_finish_request);
#ifndef _WIN32
    if (srv->read_only)
        cbm_git_context_set_capture_cancel(NULL, NULL);
#endif
    cbm_mem_class_flush_thread();
    atomic_store_explicit(&srv->run_state, HTTP_RUN_COMPLETED, memory_order_release);
}

cbm_httpd_activity_t cbm_http_server_activity_for_test(cbm_http_server_t *srv) {
    return srv ? mori_ui_http_activity(srv->listener) : CBM_HTTPD_ACTIVITY_IDLE;
}

bool cbm_http_server_is_running(const cbm_http_server_t *srv) {
    return srv && srv->listener_ok;
}

int cbm_http_server_port(const cbm_http_server_t *srv) {
    return (srv && srv->listener_ok) ? srv->port : -1;
}

void cbm_http_server_set_recv_deadline_ms(cbm_http_server_t *srv, int ms) {
    if (srv && srv->listener_ok) {
        mori_ui_http_set_receive_ms(srv->listener, ms);
    }
}

void cbm_http_server_set_watcher(cbm_http_server_t *srv, struct cbm_watcher *watcher) {
    if (srv) {
        srv->watcher = watcher;
    }
}

void cbm_http_server_set_index_executor(cbm_http_server_t *srv, cbm_http_index_executor_fn executor,
                                        void *context) {
    if (srv) {
        srv->index_executor = executor;
        srv->index_executor_context = context;
    }
}

void cbm_http_server_set_project_mutation_guard(cbm_http_server_t *srv,
                                                cbm_http_project_mutation_begin_fn begin,
                                                cbm_http_project_mutation_end_fn end,
                                                void *context) {
    if (!srv || ((begin == NULL) != (end == NULL))) {
        return;
    }
    srv->mutation_begin = begin;
    srv->mutation_end = end;
    srv->mutation_context = begin ? context : NULL;
    cbm_mcp_server_set_project_mutation_guard(srv->mcp, begin, end, begin ? context : NULL);
    cbm_mcp_server_set_project_mutation_try_guard(srv->mcp, begin);
}

void cbm_http_server_set_readiness_secret(cbm_http_server_t *srv,
                                          const uint8_t secret[CBM_SHA256_DIGEST_LEN]) {
    if (!srv || !secret ||
        atomic_load_explicit(&srv->run_state, memory_order_acquire) != HTTP_RUN_IDLE) {
        return;
    }
    memcpy(srv->readiness_secret, secret, sizeof(srv->readiness_secret));
    srv->readiness_secret_set = true;
}
