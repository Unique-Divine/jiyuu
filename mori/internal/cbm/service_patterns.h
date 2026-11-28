/*
 * service_patterns.h — Allowlists for HTTP clients, async dispatch, and config accessors.
 *
 * Used during call resolution to classify CALLS edges as:
 *   HTTP_CALLS  — synchronous HTTP client calls
 *   ASYNC_CALLS — async message/task dispatch
 *   CONFIGURES  — config/env access
 *
 * Lookup is O(1) via hash table initialized once at startup.
 */
#ifndef CBM_SERVICE_PATTERNS_H
#define CBM_SERVICE_PATTERNS_H

#include <stdbool.h>
#include <stddef.h>

/* Edge type returned by pattern match. */
typedef enum {
    CBM_SVC_NONE = 0,      /* Not a service pattern — use normal CALLS */
    CBM_SVC_HTTP = 1,      /* Synchronous HTTP client call */
    CBM_SVC_ASYNC = 2,     /* Async dispatch (message broker, task queue) */
    CBM_SVC_CONFIG = 3,    /* Config/env accessor */
    CBM_SVC_ROUTE_REG = 4, /* Route registration (router.GET, app.get, Route::post) */
    CBM_SVC_GRPC = 5,      /* gRPC client call (protobuf stub invocation) */
    CBM_SVC_GRAPHQL = 6,   /* GraphQL client query/mutation */
    CBM_SVC_TRPC = 7,      /* tRPC client procedure call */
} cbm_svc_kind_t;

/* Initialize the pattern lookup tables. Call once at startup. Thread-safe after init. */
void cbm_service_patterns_init(void);

/* Check if a resolved QN contains a known service library identifier.
 * Returns the pattern kind, or CBM_SVC_NONE if no match.
 * Matches on library name substrings in the QN (e.g., "requests" in
 * "project.venv.requests.api.get"). Import-alias transparent. */
cbm_svc_kind_t cbm_service_pattern_match(const char *resolved_qn);
cbm_svc_kind_t cbm_service_pattern_match_named(const char *resolved_qn, const char *name);
/* For graph-qualified symbols: project identity is not library evidence. */
cbm_svc_kind_t cbm_service_pattern_match_in_project(const char *resolved_qn, const char *name,
                                                    const char *project_name);

/* True for a bare, unqualified call to the native `fetch()` API. Deliberately
 * NOT part of the substring tables above: those are matched unconditionally
 * against the raw callee name before/regardless of registry resolution
 * (the #523 external-library bypass), and "fetch" — unlike "axios" or
 * "requests" — collides with a plausible local identifier. Callers must
 * only consult this after registry resolution has come back empty, so a
 * locally resolvable `function fetch(){}` / `const fetch = () => {}` is
 * classified via its real resolved QN instead and never reaches this check. */
bool cbm_service_pattern_is_global_fetch(const char *callee_name);

/* True when a string literal is a plausible HTTP route for the given callee.
 * Rejects filesystem paths and non-HTTP string consumers. */
bool cbm_service_pattern_is_http_route_literal(const char *literal, const char *callee_name);

/* True when a JS/TS-family call is client-side navigation rather than a
 * network request (#1250): Angular Router.navigate/navigateByUrl, Ionic navigation, Nuxt
 * navigateTo, react-router navigate, router/history push|replace|prefetch,
 * History pushState/replaceState, Location go|assign|replace, bare goto /
 * redirect / permanentRedirect. Its slash-prefixed argument is a client route,
 * so it must not mint an arg_url HTTP_CALLS edge. js_family is the caller's
 * FILE-language gate: false always returns false, so no other language's
 * recall is traded (suppressors stay per-language). */
bool cbm_service_pattern_is_client_navigation(bool js_family, const char *callee_name);

/* True when text that reached a path slot is a source comment rather than a
 * path: a block comment (slash-star … star-slash), a line comment (slash-slash
 * followed by a space), or any text with a line break. The wildcard route
 * (slash-star alone) is a path. */
bool cbm_service_pattern_is_comment_text(const char *text);

/* Per-worker TLS cache for cbm_service_pattern_match results. The
 * pattern matcher runs once per resolved CALL edge in emit_service_
 * edge — that's 6 pattern lists × ~30 patterns × strstr per call ≈
 * ~180 strstrs per call. The same resolved QN repeats across most of
 * the call edges in a project (e.g. "fmt.Errorf"), so caching turns
 * a linear pattern-list scan into one hash lookup. Call _begin once
 * per worker thread before the resolve loop and _end at the end. */
void cbm_service_pattern_cache_begin(void);
void cbm_service_pattern_cache_end(void);

/* Get the HTTP method from the callee name suffix (e.g., ".get" → "GET").
 * Returns NULL if method cannot be inferred. */
const char *cbm_service_pattern_http_method(const char *callee_name);

/* Get the HTTP method from a route registration callee name suffix
 * (e.g., "router.GET" → "GET", "app.post" → "POST").
 * Returns NULL if not a known route registration method. */
const char *cbm_service_pattern_route_method(const char *callee_name);

/* Go 1.22+ net/http ServeMux pattern "[METHOD ][HOST]/[PATH]" (#2537):
 * "POST /v1/x", "GET api.example.com/v1/x", "api.example.com/v1/x". Returns a
 * pointer to PATH's leading slash inside `pattern`, or NULL when the pattern
 * names neither a method nor a host before a slash (a plain "/v1/x" is NULL
 * too: there is nothing to split). METHOD is a run of uppercase letters ended
 * by spaces or tabs; it is copied to `method` (NUL-terminated, "" when the
 * pattern names none) when `method` is non-NULL; a method that does not fit
 * `method_sz` then makes the pattern NULL. The grammar is Go's: callers gate
 * on the file language. */
const char *cbm_service_pattern_mux_split(const char *pattern, char *method, size_t method_sz);

/* The path of a ServeMux registration's pattern (#2537): only a callee ending
 * ".Handle" or ".HandleFunc" registers one, and never with a URL ("://").
 * Another route-verb call names no pattern: `store.Get("users/123")` is no
 * host "users" + path "/123", `client.Get("https://...")` no host "https:".
 * The split of cbm_service_pattern_mux_split for such a registration, else
 * NULL. The grammar is Go's: callers gate on the file language. */
const char *cbm_service_pattern_mux_route_path(const char *callee_name, const char *pattern);

/* Get the broker name for an async QN (e.g., "pubsub" from a Pub/Sub QN).
 * Returns NULL if not an async pattern. */
const char *cbm_service_pattern_broker(const char *resolved_qn);

/* GraphQL operation identity of a client call argument (#598).
 * Scans `doc` as a GraphQL document (skipping comments, strings, `${...}`
 * template interpolations and leading fragment definitions) and reports the
 * first operation: *op_type is "query", "mutation" or "subscription" ("query"
 * for the `{ ... }` shorthand). Returns true and writes the operation name to
 * name_buf when the operation is named. Returns false for an anonymous
 * operation, or with *op_type = "operation" when `doc` is not a GraphQL
 * document (NULL, a URL, a bare word such as a dict key ...). The operation
 * text itself is never copied, so callers can key Routes on a bounded
 * identity. */
bool cbm_service_pattern_graphql_operation(const char *doc, const char **op_type, char *name_buf,
                                           size_t name_sz);

/* GraphQL selection signature of a client document (field-path Routes).
 * Writes one "<type>|<name>|<path>,<path>,..." record per operation, separated
 * by newlines. <type> is "query",
 * "mutation" or "subscription" ("query" for the `{ ... }` shorthand), <name>
 * is empty for an anonymous operation, and each path is a root field
 * (`perp`) or a root field and one field below it (`perp.trades`). Aliases
 * resolve to the field name; arguments, directives, fragment spreads, inline
 * fragments, `__` meta fields, comments, strings and `${...}` interpolations
 * are skipped; duplicate paths appear once. A path that does not fit out_sz
 * is dropped whole. Returns false when `doc` holds no operation with a
 * selection set, or when require_keyword is set and the operation is the
 * keyword-less shorthand. */
bool cbm_service_pattern_graphql_signature(const char *doc, bool require_keyword, char *out,
                                           size_t out_sz);

/* p at a JS template `${`: returns past its matching `}`, skipping braces
 * inside JS strings, nested templates and comments. */
const char *cbm_service_pattern_js_interpolation_end(const char *p);

/* The same signature in a heap buffer that grows to hold every path (free()
 * it); NULL when `doc` holds no operation or on allocation failure. Sets
 * *shorthand (when non-NULL) for the keyword-less `{ ... }` form. */
char *cbm_service_pattern_graphql_signature_alloc(const char *doc, bool require_keyword,
                                                  bool *shorthand);

/* A signature holds one record per operation of the document, separated by
 * newlines: "<type>|<name>|<paths>\n<type>|<name>|<paths>". The record after
 * `record`, or NULL after the last one. */
const char *cbm_service_pattern_graphql_sig_next(const char *record);

/* Does any record of the signature carry a field path? */
bool cbm_service_pattern_graphql_sig_has_paths(const char *sig);

/* The record of the operation named `operation` as its own signature (free()
 * it), or NULL when the signature has no such operation. */
char *cbm_service_pattern_graphql_sig_select(const char *sig, const char *operation);

/* Split a signature from cbm_service_pattern_graphql_signature: sets *op_type
 * to a static "query"/"mutation"/"subscription", copies the operation name
 * (bounded, "" when anonymous) and returns the comma-separated paths. NULL
 * when `sig` is not a signature. */
const char *cbm_service_pattern_graphql_sig_parts(const char *sig, const char **op_type,
                                                  char *name_buf, size_t name_sz);

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
const char *cbm_service_pattern_broker_c_ref(const char *resolved_qn);
void cbm_service_pattern_cache_begin_c_ref(void);
void cbm_service_pattern_cache_end_c_ref(void);
bool cbm_service_pattern_graphql_operation_c_ref(const char *doc, const char **op_type, char *name_buf,
                                           size_t name_sz);
bool cbm_service_pattern_graphql_sig_has_paths_c_ref(const char *sig);
const char *cbm_service_pattern_graphql_sig_next_c_ref(const char *record);
const char *cbm_service_pattern_graphql_sig_parts_c_ref(const char *sig, const char **op_type,
                                                  char *name_buf, size_t name_sz);
char *cbm_service_pattern_graphql_sig_select_c_ref(const char *sig, const char *operation);
bool cbm_service_pattern_graphql_signature_c_ref(const char *doc, bool require_keyword, char *out,
                                           size_t out_sz);
char *cbm_service_pattern_graphql_signature_alloc_c_ref(const char *doc, bool require_keyword,
                                                  bool *shorthand);
const char *cbm_service_pattern_http_method_c_ref(const char *callee_name);
bool cbm_service_pattern_is_client_navigation_c_ref(bool js_family, const char *callee_name);
bool cbm_service_pattern_is_comment_text_c_ref(const char *text);
bool cbm_service_pattern_is_global_fetch_c_ref(const char *callee_name);
bool cbm_service_pattern_is_http_route_literal_c_ref(const char *literal, const char *callee_name);
const char *cbm_service_pattern_js_interpolation_end_c_ref(const char *p);
cbm_svc_kind_t cbm_service_pattern_match_c_ref(const char *resolved_qn);
cbm_svc_kind_t cbm_service_pattern_match_in_project_c_ref(const char *resolved_qn, const char *name,
                                                    const char *project_name);
cbm_svc_kind_t cbm_service_pattern_match_named_c_ref(const char *resolved_qn, const char *name);
const char *cbm_service_pattern_mux_route_path_c_ref(const char *callee_name, const char *pattern);
const char *cbm_service_pattern_mux_split_c_ref(const char *pattern, char *method, size_t method_sz);
const char *cbm_service_pattern_route_method_c_ref(const char *callee_name);
void cbm_service_patterns_init_c_ref(void);
#endif

#endif /* CBM_SERVICE_PATTERNS_H */
