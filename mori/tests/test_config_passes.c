/* C and Rust comparisons at the graph buffer boundary used by indexing. */
#include "test_framework.h"
#include "graph_buffer/graph_buffer.h"
#include "pipeline/pipeline_internal.h"

#include <stdio.h>
#include <string.h>

typedef struct {
    const char *source;
    const char *target;
    const char *props;
} config_edge_t;

static int expect_edges(cbm_gbuf_t *gb, int offset, const config_edge_t *expected, int count) {
    const cbm_gbuf_edge_t **edges = NULL;
    int size = 0;
    ASSERT_EQ(cbm_gbuf_find_edges_by_type(gb, "CONFIGURES", &edges, &size), 0);
    ASSERT_EQ(size, count + offset);
    for (int i = 0; i < count; i++) {
        const cbm_gbuf_edge_t *edge = edges[offset + i];
        const cbm_gbuf_node_t *source = cbm_gbuf_find_by_id(gb, edge->source_id);
        const cbm_gbuf_node_t *target = cbm_gbuf_find_by_id(gb, edge->target_id);
        ASSERT_NOT_NULL(source);
        ASSERT_NOT_NULL(target);
        ASSERT_STR_EQ(source->qualified_name, expected[i].source);
        ASSERT_STR_EQ(target->qualified_name, expected[i].target);
        ASSERT_STR_EQ(edge->properties_json, expected[i].props);
    }
    PASS();
}

static int compare_edges(cbm_gbuf_t *reference, cbm_gbuf_t *candidate) {
    const cbm_gbuf_edge_t **c = NULL;
    const cbm_gbuf_edge_t **rust = NULL;
    int c_count = 0;
    int rust_count = 0;
    ASSERT_EQ(cbm_gbuf_find_edges_by_type(reference, "CONFIGURES", &c, &c_count), 0);
    ASSERT_EQ(cbm_gbuf_find_edges_by_type(candidate, "CONFIGURES", &rust, &rust_count), 0);
    ASSERT_EQ(rust_count, c_count);
    for (int i = 0; i < c_count; i++) {
        ASSERT_EQ(rust[i]->id, c[i]->id);
        ASSERT_EQ(rust[i]->source_id, c[i]->source_id);
        ASSERT_EQ(rust[i]->target_id, c[i]->target_id);
        ASSERT_STR_EQ(rust[i]->type, c[i]->type);
        ASSERT_STR_EQ(rust[i]->properties_json, c[i]->properties_json);
    }
    ASSERT_EQ(cbm_gbuf_next_id(candidate), cbm_gbuf_next_id(reference));
    PASS();
}

static int64_t define(cbm_gbuf_t *gb, const char *label, const char *name, const char *qn,
                      const char *file, const char *props) {
    return cbm_gbuf_upsert_node(gb, label, name, qn, file, 1, 1, props);
}

static int run_c_configlink(cbm_gbuf_t *gb) {
    cbm_pipeline_ctx_t ctx = {.gbuf = gb};
    return cbm_pipeline_pass_configlink_c(&ctx);
}

TEST(configures_names_c_rust) {
    static const struct {
        const char *key;
        const char *normalized;
        int words;
        bool env;
    } cases[] = {
        {NULL, NULL, 0, false},
        {"", "", 0, false},
        {" ---.._ ", "", 0, false},
        {"DATABASE_HOST", "database_host", 2, true},
        {"maxConnections", "max_connections", 2, false},
        {"  api..HTTPServer-v2__", "api_httpserver_v2", 3, false},
        {"db\tHost.\xc3\x89" "clair", "db\thost_\xc3\x89" "clair", 2, false},
        {"A", "a", 1, false},
        {"_1", "1", 1, false},
        {"0_KEY", "0_key", 2, true},
    };
    static const size_t capacities[] = {0, 1, 4, 12, 256, 512, 1024};
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); i++) {
        ASSERT_EQ(cbm_is_env_var_name(cases[i].key), cases[i].env);
        ASSERT_EQ(cbm_is_env_var_name(cases[i].key), cbm_is_env_var_name_c(cases[i].key));
        for (size_t j = 0; j < sizeof(capacities) / sizeof(*capacities); j++) {
            char c[1024];
            char rust[1024];
            memset(c, '!', sizeof(c));
            memset(rust, '!', sizeof(rust));
            size_t limit = capacities[j];
            int count = cbm_normalize_config_key(cases[i].key, rust, limit);
            ASSERT_EQ(count, cbm_normalize_config_key_c(cases[i].key, c, limit));
            ASSERT_EQ(count, limit ? cases[i].words : 0);
            ASSERT_EQ(memcmp(rust, c, sizeof(rust)), 0);
            if (cases[i].normalized && limit > strlen(cases[i].normalized)) {
                ASSERT_STR_EQ(rust, cases[i].normalized);
            }
        }
    }
    ASSERT_EQ(cbm_normalize_config_key("DATABASE_HOST", NULL, 8), 0);

    char key[520];
    memset(key, 'a', sizeof(key));
    memcpy(key + 509, "bC-D", 5);
    char c[1024];
    char rust[1024];
    ASSERT_EQ(cbm_normalize_config_key_c(key, c, sizeof(c)), 2);
    ASSERT_EQ(cbm_normalize_config_key(key, rust, sizeof(rust)), 2);
    ASSERT_EQ(strlen(rust), 512);
    ASSERT_STR_EQ(rust + 509, "b_c");
    ASSERT_STR_EQ(rust, c);
    PASS();
}

TEST(configures_extensions_c_rust) {
    static const struct {
        const char *path;
        bool config;
    } cases[] = {
        {NULL, false},         {"", false},              {".env", true},
        {"app/.env", true},    {"app/dev.env", true},    {".env.example", false},
        {"config.yaml", true}, {"config.yml", true},    {"config.toml", true},
        {"settings.ini", true}, {"app.cfg", true},       {"app.properties", true},
        {"package.json", true}, {"pom.xml", true},       {"app.conf", true},
        {"settings.YAML", false}, {"dir.toml/README", false}, {"main.tf", false},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); i++) {
        ASSERT_EQ(cbm_has_config_extension(cases[i].path), cases[i].config);
        ASSERT_EQ(cbm_has_config_extension(cases[i].path), cbm_has_config_extension_c(cases[i].path));
    }
    PASS();
}

TEST(configlink_empty_c_rust) {
    cbm_gbuf_t *c = cbm_gbuf_new("test", "/tmp/test");
    cbm_gbuf_t *rust = cbm_gbuf_new("test", "/tmp/test");
    ASSERT_EQ(run_c_configlink(c), 0);
    ASSERT_EQ(mori_pipeline_pass_configlink(rust), 0);
    ASSERT_EQ(compare_edges(c, rust), 0);
    cbm_gbuf_free(c);
    cbm_gbuf_free(rust);
    PASS();
}

static cbm_gbuf_t *mixed_config(void) {
    cbm_gbuf_t *gb = cbm_gbuf_new("test", "/tmp/test");
    /* These rows stand in for extracted .env, YAML, TOML, INI, properties,
     * Terraform and manifest records. Put the symbols in reverse QN order. */
    define(gb, "Variable", "MAX_REQUESTS", "cfg.05", "api/defaults.properties", NULL);
    define(gb, "Variable", "cache-size", "cfg.04", "worker/config/runtime.ini", NULL);
    define(gb, "Variable", "cache.size", "cfg.03", "api/config/cache.toml", NULL);
    define(gb, "Variable", "apiTimeout", "cfg.02", "api/config/settings.yaml", NULL);
    define(gb, "Variable", "DATABASE_HOST", "cfg.01", ".env", NULL);
    define(gb, "Variable", "x_port", "cfg.06", "api/defaults.properties", NULL);
    define(gb, "Variable", "aaa_aaa", "cfg.07", "api/defaults.properties", NULL);
    define(gb, "Variable", "STORAGE_BUCKET", "cfg.08", "api/config/settings.yaml", NULL);
    define(gb, "Function", "getMaxRequests", "code.f09", "api/src/api.go", NULL);
    define(gb, "Function", "aaaa_aaa_aaa", "code.f08", "api/src/api.go", NULL);
    define(gb, "Function", "xPort", "code.f07", "api/src/api.go", NULL);
    define(gb, "Function", "loadApiTimeout", "code.f06", "api/src/api.go", NULL);
    define(gb, "Function", "apiTimeout", "code.f05", "api-old/src/api.go", NULL);
    define(gb, "Function", "apiTimeout", "code.f04", "api/src/api.go", NULL);
    define(gb, "Function", "readDatabaseHost", "code.f02", "worker/main.go", NULL);
    define(gb, "Function", "databaseHost", "code.f01", "api/src/api.go", NULL);
    define(gb, "Variable", "database_host", "code.v01", "api/app.py", NULL);
    define(gb, "Struct", "CacheSize", "code.struct", "api/src/api.go", NULL);
    define(gb, "Class", "CacheSize", "code.class", "worker/app.py", NULL);
    define(gb, "Class", "output.storage_bucket", "tf.output", "api/main.tf", NULL);
    define(gb, "Class", "variable.storage_bucket", "tf.variable", "api/main.tf", NULL);

    /* Match the same dependency twice through two import targets. Keep one
     * CONFIGURES edge and the stronger exact-match properties. */
    define(gb, "Variable", "Serde", "manifest.Dependencies.serde", "Cargo.toml", NULL);
    define(gb, "Variable", "@sai/sdk", "manifest.devDependencies.sdk", "package.json", NULL);
    int64_t cargo = define(gb, "Module", "lib", "rust.lib", "src/lib.rs", NULL);
    int64_t js = define(gb, "Module", "app", "js.app", "src/app.ts", NULL);
    int64_t serde_json = define(gb, "Module", "serde_json", "rust.serde_json", "serde_json.rs", NULL);
    int64_t serde = define(gb, "Module", "serde", "rust.serde", "serde.rs", NULL);
    int64_t sdk = define(gb, "Module", "sdk", "js.@sai/sdk.browser", "sdk.ts", NULL);
    cbm_gbuf_insert_edge(gb, cargo, serde_json, "IMPORTS", "{}");
    cbm_gbuf_insert_edge(gb, cargo, serde, "IMPORTS", "{}");
    cbm_gbuf_insert_edge(gb, js, sdk, "IMPORTS", "{}");
    cbm_gbuf_insert_edge(gb, js, 99999, "IMPORTS", "{}");
    return gb;
}

#define KEY_PROPS(confidence, key) \
    "{\"strategy\":\"key_symbol\",\"confidence\":" confidence ",\"config_key\":\"" key "\"}"
#define DEP_PROPS(confidence, name) \
    "{\"strategy\":\"dependency_import\",\"confidence\":" confidence ",\"dep_name\":\"" name "\"}"

TEST(configlink_formats_order_and_duplicates_c_rust) {
    static const config_edge_t expected[] = {
        {"code.f01", "cfg.01", KEY_PROPS("0.85", "DATABASE_HOST")},
        {"code.f02", "cfg.01", KEY_PROPS("0.75", "DATABASE_HOST")},
        {"code.v01", "cfg.01", KEY_PROPS("0.85", "DATABASE_HOST")},
        {"code.f04", "cfg.02", KEY_PROPS("0.85", "apiTimeout")},
        {"code.struct", "cfg.03", KEY_PROPS("0.85", "cache.size")},
        {"code.class", "cfg.04", KEY_PROPS("0.85", "cache-size")},
        {"code.f09", "cfg.05", KEY_PROPS("0.75", "MAX_REQUESTS")},
        {"code.f08", "cfg.07", KEY_PROPS("0.75", "aaa_aaa")},
        {"tf.variable", "cfg.08", KEY_PROPS("0.85", "STORAGE_BUCKET")},
        {"rust.lib", "manifest.Dependencies.serde", DEP_PROPS("0.95", "Serde")},
        {"js.app", "manifest.devDependencies.sdk", DEP_PROPS("0.80", "@sai/sdk")},
    };
    cbm_gbuf_t *c = mixed_config();
    cbm_gbuf_t *rust = mixed_config();
    int count = (int)(sizeof(expected) / sizeof(*expected));
    for (int iteration = 0; iteration < 2; iteration++) {
        ASSERT_EQ(run_c_configlink(c), count + 1);
        ASSERT_EQ(mori_pipeline_pass_configlink(rust), count + 1);
        ASSERT_EQ(compare_edges(c, rust), 0);
        ASSERT_EQ(expect_edges(rust, 0, expected, count), 0);
    }
    cbm_gbuf_free(c);
    cbm_gbuf_free(rust);
    PASS();
}

enum { DEP_CAP = 2048 };

static cbm_gbuf_t *bounded_config(void) {
    cbm_gbuf_t *gb = cbm_gbuf_new("test", "/tmp/test");
    char name[601];
    memset(name, ' ', sizeof(name) - 1);
    memcpy(name, "DATABASE_HOST", strlen("DATABASE_HOST"));
    name[sizeof(name) - 1] = '\0';
    define(gb, "Variable", name, "cfg.long", ".env", NULL);
    define(gb, "Function", "databaseHost", "code.reader", "app.js", NULL);

    int64_t source = define(gb, "Module", "lib", "rust.lib", "src/lib.rs", NULL);
    char import_name[260];
    memset(import_name, 'a', sizeof(import_name) - 1);
    import_name[sizeof(import_name) - 1] = '\0';
    int64_t target = define(gb, "Module", import_name, "rust.import", "dep.rs", NULL);
    cbm_gbuf_insert_edge(gb, source, target, "IMPORTS", "{}");
    char dep_name[260];
    memset(dep_name, 'A', sizeof(dep_name) - 1);
    dep_name[255] = 'B';
    dep_name[sizeof(dep_name) - 1] = '\0';
    for (int i = DEP_CAP; i >= 0; --i) {
        char qn[64];
        snprintf(qn, sizeof(qn), "manifest.dependencies.dep%04d", i);
        define(gb, "Variable", dep_name, qn, "Cargo.toml", NULL);
    }
    return gb;
}

TEST(configlink_bounds_c_rust) {
    cbm_gbuf_t *c = bounded_config();
    cbm_gbuf_t *rust = bounded_config();
    ASSERT_EQ(run_c_configlink(c), DEP_CAP + 1);
    ASSERT_EQ(mori_pipeline_pass_configlink(rust), DEP_CAP + 1);
    ASSERT_EQ(compare_edges(c, rust), 0);
    const cbm_gbuf_edge_t **edges = NULL;
    int count = 0;
    ASSERT_EQ(cbm_gbuf_find_edges_by_type(rust, "CONFIGURES", &edges, &count), 0);
    ASSERT_EQ(count, DEP_CAP + 1);
    ASSERT_EQ(strlen(edges[0]->properties_json), 511);
    ASSERT_STR_EQ(cbm_gbuf_find_by_id(rust, edges[1]->target_id)->qualified_name,
                  "manifest.dependencies.dep2048");
    ASSERT_STR_EQ(cbm_gbuf_find_by_id(rust, edges[DEP_CAP]->target_id)->qualified_name,
                  "manifest.dependencies.dep0001");
    ASSERT_NOT_NULL(strstr(edges[DEP_CAP]->properties_json, "\"confidence\":0.95"));
    cbm_gbuf_free(c);
    cbm_gbuf_free(rust);
    PASS();
}

TEST(envjoin_image_paths_c_rust) {
    static const struct {
        const char *props;
        const char *path;
        bool copies;
    } cases[] = {
        {NULL, "src/app.js", false},
        {"{bad \"image_files\"", "src/app.js", false},
        {"{\"image_files\":[],\"image_files\":[\"\"]}", "src/app.js", false},
        {"{\"image_files\":[false,10,{}]}", "src/app.js", false},
        {"{\"image_files\":[\"\"]}", "src/app.js", true},
        {"{\"image_files\":[\"src\"],\"image_ignore\":[\"src\"]}", "src/app.js", true},
        {"{\"image_files\":[\"src\"]}", "srcx/app.js", false},
        {"{\"image_files\":[\"src\\u0000ignored\"]}", "src/app.js", true},
        {"{\"image_files\":[\"src/*/env?.[jt]s\"]}", "src/nested/env1.js", true},
        {"{\"image_files\":[\"src/*/env?.[jt]s\"]}", "src/a/b/env1.js", false},
        {"{\"image_files\":[\"src/**/env?.[jt]s\"]}", "src/a/b/env1.ts", true},
        {"{\"image_files\":[\"src/**/env?.[jt]s\"]}", "src/env1.ts/child", true},
        {"{\"image_files\":[\"src/**/env?.[!j]s\"]}", "src/env1.js", false},
        {"{\"image_files\":[\"src/**/env?.[j-t\"]}", "src/env1.js", false},
        {"{\"image_files\":[\"src/env\\\\?.js\"]}", "src/env1.js", true},
        {"{\"image_files\":[\"src/env?.js\"]}", "src/env/.js", false},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); i++) {
        bool copies = cbm_envjoin_props_hold(cases[i].props, cases[i].path);
        ASSERT_EQ(copies, cbm_envjoin_props_hold_c(cases[i].props, cases[i].path));
        ASSERT_EQ(copies, cases[i].copies);
    }
    char path[4105];
    memset(path, 'a', sizeof(path));
    memcpy(path + 4095, "/deep.js", 9);
    static const char props[] = "{\"image_files\":[\"a*\"]}";
    ASSERT_TRUE(cbm_envjoin_props_hold(props, path));
    ASSERT_TRUE(cbm_envjoin_props_hold_c(props, path));
    memcpy(path + 4095, "a/deep.js", 10);
    ASSERT_FALSE(cbm_envjoin_props_hold(props, path));
    ASSERT_FALSE(cbm_envjoin_props_hold_c(props, path));
    PASS();
}

typedef struct {
    cbm_gbuf_t *gb;
    cbm_envjoin_set_row_t set;
    cbm_envjoin_img_row_t image;
    cbm_envjoin_reader_row_t readers[2];
} env_fixture_t;

static env_fixture_t image_graph(void) {
    cbm_gbuf_t *gb = cbm_gbuf_new("test", "/tmp/test");
    static const char web_props[] =
        "{\"image_files\":[\"web/src\",\"shared/**/env?.[jt]s\",17],"
        "\"image_ignore\":[\"web/src/private\",\"!web/src/private/keep.js\"]}";
    static const char worker_props[] = "{\"image_files\":[\"web/src/main.js\",\"worker/src\"]}";
    int64_t web = define(gb, "Module", "Dockerfile", "df.web", "web/\"dev\"/Dockerfile", web_props);
    int64_t worker = define(gb, "Module", "Dockerfile", "df.worker", "worker/Dockerfile", worker_props);
    int64_t base = define(gb, "Module", "Dockerfile", "df.base", "base/Dockerfile", NULL);
    int64_t web_image = define(gb, "Image", "web:1", "image.web", "web/Dockerfile", NULL);
    int64_t worker_image = define(gb, "Image", "worker:1", "image.worker", "worker/Dockerfile", NULL);
    int64_t other = define(gb, "Image", "other:1", "image.other", "other/Dockerfile", NULL);
    int64_t base_image = define(gb, "Image", "base:1", "image.base", "base/Dockerfile", NULL);
    int64_t deployment = define(gb, "Resource", "Web", "k8s.web", "deploy.yaml", NULL);
    int64_t compose = define(gb, "Resource", "worker", "compose.worker", "compose.yaml", NULL);
    int64_t blocked = define(gb, "Resource", "blocked", "compose.blocked", "compose.yaml", NULL);
    int64_t ambiguous = define(gb, "Resource", "ambiguous", "k8s.ambiguous", "deploy.yaml", NULL);
    int64_t repair = define(gb, "Resource", "repair", "k8s.repair", "deploy.yaml", NULL);
    static const char build[] = "{\"via\":\"build\"}";
    cbm_gbuf_insert_edge(gb, web_image, web, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, worker_image, worker, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, other, web, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, other, worker, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, base_image, base, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, compose, worker, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, blocked, worker, "DEPENDS_ON", build);
    cbm_gbuf_insert_edge(gb, blocked, web, "DEPENDS_ON", build);

    static const char image[] = "{\"ref\":\"image\",\"container\":\"app\"}";
    cbm_gbuf_insert_edge(gb, deployment, web_image, "USAGE", image);
    cbm_gbuf_insert_edge(gb, deployment, worker_image, "USAGE", image);
    cbm_gbuf_insert_edge(gb, compose, web_image, "USAGE", "{\"ref\":\"image\"}");
    cbm_gbuf_insert_edge(gb, blocked, web_image, "USAGE", "{\"ref\":\"image\"}");
    cbm_gbuf_insert_edge(gb, ambiguous, other, "USAGE", image);

    int64_t port = define(gb, "EnvVar", "PORT", "env.PORT", "", NULL);
    int64_t lowercase = define(gb, "EnvVar", "port", "env.port", "", NULL);
    define(gb, "EnvVar", "PORT", "k8s.web#env/app/PORT", "deploy.yaml", NULL);
    define(gb, "EnvVar", "PORT", "k8s.web#env/sidecar/PORT", "deploy.yaml", NULL);
    define(gb, "EnvVar", "PORT", "compose.worker#env/-/PORT", "compose.yaml", NULL);
    define(gb, "EnvVar", "PORT", "df.web#env/-/PORT", "web/\"dev\"/Dockerfile", NULL);
    define(gb, "EnvVar", "PORT", "compose.blocked#env/-/PORT", "compose.yaml", NULL);
    define(gb, "EnvVar", "PORT", "k8s.ambiguous#env/app/PORT", "deploy.yaml", NULL);
    define(gb, "EnvVar", "PORT", "k8s.repair#env/app/PORT", "deploy.yaml", NULL);
    define(gb, "EnvVar", "PORT", "k8s.web#env/app/", "deploy.yaml", NULL);

    static const char access[] = "{\"strategy\":\"env_access\"}";
    static const struct {
        const char *qn;
        const char *path;
    } readers[] = {
        {"read.main", "web/src/main.js"},
        {"read.keep", "web/src/private/keep.js"},
        {"read.drop", "web/src/private/drop.js"},
        {"read.shared", "shared/env1.ts"},
        {"read.test", "web/src/main.test.js"},
        {"read.worker", "worker/src/main.js"},
        {"read.other", "other/src/main.js"},
    };
    int64_t main_reader = 0;
    for (size_t i = 0; i < sizeof(readers) / sizeof(*readers); i++) {
        int64_t reader = define(gb, "Function", "readPort", readers[i].qn, readers[i].path, NULL);
        cbm_gbuf_insert_edge(gb, reader, port, "CONFIGURES", access);
        if (i == 0) {
            main_reader = reader;
        }
    }
    int64_t wrong_key = define(gb, "Function", "readPort", "read.lowercase", "web/src/lower.js", NULL);
    cbm_gbuf_insert_edge(gb, wrong_key, lowercase, "CONFIGURES", access);
    int64_t base_reader = define(gb, "Function", "readPort", "read.base", "base/src/main.js", NULL);
    return (env_fixture_t){
        .gb = gb,
        .set = {base, "base/Dockerfile", "{\"image_files\":[\"base/src\"]}"},
        .image = {repair, base_image, image},
        .readers = {{main_reader, "web/src/main.js", "PORT"},
                    {base_reader, "base/src/main.js", "PORT"}},
    };
}

static int run_env_join(env_fixture_t *f, bool rust, bool incremental) {
    cbm_envjoin_base_t base = {
        .sets = &f->set, .set_count = 1,
        .imgs = &f->image, .img_count = 1,
        .readers = f->readers, .reader_count = (int)(sizeof(f->readers) / sizeof(*f->readers)),
    };
    cbm_pipeline_ctx_t ctx = {.gbuf = f->gb, .envjoin_base = incremental ? &base : NULL};
    return rust ? cbm_pipeline_env_join(&ctx) : cbm_pipeline_env_join_c(&ctx);
}

#define JOIN_PROPS(file) "{\"strategy\":\"env_read\",\"dockerfile\":\"" file "\"}"

static const config_edge_t expected_join[] = {
    {"k8s.web#env/app/PORT", "read.main", JOIN_PROPS("web/\\\"dev\\\"/Dockerfile")},
    {"k8s.web#env/app/PORT", "read.keep", JOIN_PROPS("web/\\\"dev\\\"/Dockerfile")},
    {"k8s.web#env/app/PORT", "read.shared", JOIN_PROPS("web/\\\"dev\\\"/Dockerfile")},
    {"k8s.web#env/app/PORT", "read.worker", JOIN_PROPS("worker/Dockerfile")},
    {"compose.worker#env/-/PORT", "read.main", JOIN_PROPS("worker/Dockerfile")},
    {"compose.worker#env/-/PORT", "read.worker", JOIN_PROPS("worker/Dockerfile")},
    {"df.web#env/-/PORT", "read.main", JOIN_PROPS("web/\\\"dev\\\"/Dockerfile")},
    {"df.web#env/-/PORT", "read.keep", JOIN_PROPS("web/\\\"dev\\\"/Dockerfile")},
    {"df.web#env/-/PORT", "read.shared", JOIN_PROPS("web/\\\"dev\\\"/Dockerfile")},
    {"k8s.repair#env/app/PORT", "read.base", JOIN_PROPS("base/Dockerfile")},
};

static int check_env_join(bool incremental) {
    env_fixture_t c = image_graph();
    env_fixture_t rust = image_graph();
    int count = (int)(sizeof(expected_join) / sizeof(*expected_join)) - !incremental;
    for (int iteration = 0; iteration < 2; iteration++) {
        ASSERT_EQ(run_env_join(&c, false, incremental), count);
        ASSERT_EQ(run_env_join(&rust, true, incremental), count);
        ASSERT_EQ(compare_edges(c.gb, rust.gb), 0);
        ASSERT_EQ(expect_edges(rust.gb, 8, expected_join, count), 0);
    }
    cbm_gbuf_free(c.gb);
    cbm_gbuf_free(rust.gb);
    PASS();
}

TEST(envjoin_full_c_rust) {
    return check_env_join(false);
}

TEST(envjoin_incremental_c_rust) {
    return check_env_join(true);
}

TEST(envjoin_empty_c_rust) {
    env_fixture_t c = {.gb = cbm_gbuf_new("test", "/tmp/test")};
    env_fixture_t rust = {.gb = cbm_gbuf_new("test", "/tmp/test")};
    ASSERT_EQ(run_env_join(&c, false, false), 0);
    ASSERT_EQ(run_env_join(&rust, true, false), 0);
    ASSERT_EQ(compare_edges(c.gb, rust.gb), 0);
    cbm_gbuf_free(c.gb);
    cbm_gbuf_free(rust.gb);
    PASS();
}

SUITE(config_passes) {
    RUN_TEST(configures_names_c_rust);
    RUN_TEST(configures_extensions_c_rust);
    RUN_TEST(configlink_empty_c_rust);
    RUN_TEST(configlink_formats_order_and_duplicates_c_rust);
    RUN_TEST(configlink_bounds_c_rust);
    RUN_TEST(envjoin_image_paths_c_rust);
    RUN_TEST(envjoin_full_c_rust);
    RUN_TEST(envjoin_incremental_c_rust);
    RUN_TEST(envjoin_empty_c_rust);
}
