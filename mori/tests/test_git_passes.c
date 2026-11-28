#include "test_framework.h"
#include "test_gbuf_dump.h"
#include "test_helpers.h"
#include "pipeline/pipeline_internal.h"

#include <time.h>

static int compare_name_status(const char *output, int limit, cbm_changed_file_t *rust) {
    cbm_changed_file_t c[16];
    ASSERT_LTE(limit, 16);
    int n = cbm_parse_name_status(output, rust, limit);
    ASSERT_EQ(n, cbm_parse_name_status_c_ref(output, c, limit));
    for (int i = 0; i < n; i++) {
        ASSERT_STR_EQ(rust[i].status, c[i].status);
        ASSERT_STR_EQ(rust[i].path, c[i].path);
        ASSERT_STR_EQ(rust[i].old_path, c[i].old_path);
    }
    return -n;
}

static int compare_hunks(const char *output, int limit, cbm_changed_hunk_t *rust) {
    cbm_changed_hunk_t c[16];
    ASSERT_LTE(limit, 16);
    int n = cbm_parse_hunks(output, rust, limit);
    ASSERT_EQ(n, cbm_parse_hunks_c_ref(output, c, limit));
    for (int i = 0; i < n; i++) {
        ASSERT_STR_EQ(rust[i].path, c[i].path);
        ASSERT_EQ(rust[i].start_line, c[i].start_line);
        ASSERT_EQ(rust[i].end_line, c[i].end_line);
    }
    return -n;
}

#ifndef _WIN32
static int run_git(const char *repo, const char *args, char *out, size_t capacity) {
    char command[2048];
    snprintf(command, sizeof(command), "git -C \"%s\" %s 2>/dev/null", repo, args);
    FILE *pipe = cbm_popen_git(command);
    if (!pipe) {
        out[0] = '\0';
        return -1;
    }
    size_t n = fread(out, 1, capacity - 1, pipe);
    out[n] = '\0';
    return cbm_pclose(pipe);
}

static int git_quiet(const char *repo, const char *args) {
    char unused[1024];
    return run_git(repo, args, unused, sizeof(unused));
}

static int commit_fixture(const char *repo) {
    if (git_quiet(repo, "add -A") != 0) {
        return -1;
    }
    return git_quiet(repo,
                     "-c user.name=Fixture -c user.email=fixture@example.com "
                     "-c commit.gpgSign=false -c core.hooksPath=/dev/null commit -qm fixture");
}

static void free_history(cbm_githistory_result_t *result) {
    free(result->couplings);
    free(result->file_temporal);
}

static int compare_couplings(const cbm_change_coupling_t *rust, const cbm_change_coupling_t *c,
                             int count) {
    for (int i = 0; i < count; i++) {
        ASSERT_STR_EQ(rust[i].file_a, c[i].file_a);
        ASSERT_STR_EQ(rust[i].file_b, c[i].file_b);
        ASSERT_EQ(rust[i].co_change_count, c[i].co_change_count);
        ASSERT(rust[i].coupling_score == c[i].coupling_score);
        ASSERT_EQ(rust[i].last_co_change, c[i].last_co_change);
    }
    PASS();
}

static int compare_history(const cbm_githistory_result_t *rust, const cbm_githistory_result_t *c) {
    ASSERT_EQ(rust->commit_count, c->commit_count);
    ASSERT_EQ(rust->count, c->count);
    ASSERT_EQ(rust->file_temporal_count, c->file_temporal_count);
    ASSERT_EQ(rust->couplings == NULL, c->couplings == NULL);
    ASSERT_EQ(rust->file_temporal == NULL, c->file_temporal == NULL);
    ASSERT_EQ(compare_couplings(rust->couplings, c->couplings, rust->count), 0);
    for (int i = 0; i < rust->file_temporal_count; i++) {
        ASSERT_STR_EQ(rust->file_temporal[i].file_path, c->file_temporal[i].file_path);
        ASSERT_EQ(rust->file_temporal[i].change_count, c->file_temporal[i].change_count);
        ASSERT_EQ(rust->file_temporal[i].last_modified, c->file_temporal[i].last_modified);
    }
    PASS();
}

static cbm_gbuf_t *history_graph(const char *repo) {
    cbm_gbuf_t *gbuf = cbm_gbuf_new("fixture", repo);
    const char *paths[] = {"a.go", "b.c", "unmodified.rs"};
    for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); i++) {
        const char *path = paths[i];
        char *qn = cbm_pipeline_fqn_compute("fixture", path, "__file__");
        cbm_gbuf_upsert_node(gbuf, "File", path, qn, path, 1, 1, "{\"baseline\":true}");
        free(qn);
    }
    return gbuf;
}
#endif

TEST(git_history_full_and_shallow) {
#ifdef _WIN32
    SKIP_PLATFORM("Git shell fixture uses POSIX redirection");
#else
    const char *repo = th_mktempdir("mori_history");
    ASSERT_NOT_NULL(repo);
    ASSERT_EQ(git_quiet(repo, "init -q -b main"), 0);
    const char *texts[] = {"first\n", "second\n", "third\n"};
    for (size_t i = 0; i < sizeof(texts) / sizeof(texts[0]); i++) {
        ASSERT_EQ(th_write_file(TH_PATH(repo, "a.go"), texts[i]), 0);
        ASSERT_EQ(th_write_file(TH_PATH(repo, "b.c"), texts[i]), 0);
        ASSERT_EQ(th_write_file(TH_PATH(repo, "package-lock.json"), texts[i]), 0);
        ASSERT_EQ(commit_fixture(repo), 0);
    }
    for (int i = 0; i < 21; i++) {
        char path[64];
        snprintf(path, sizeof(path), "wide/file_%02d.c", i);
        ASSERT_EQ(th_write_file(TH_PATH(repo, path), "wide\n"), 0);
    }
    ASSERT_EQ(commit_fixture(repo), 0);

    char shallow[512], clone[1024];
    snprintf(shallow, sizeof(shallow), "%s/shallow", repo);
    snprintf(clone, sizeof(clone), "clone --quiet --depth=2 file://%s \"%s\"", repo, shallow);
    ASSERT_EQ(git_quiet(repo, clone), 0);
    char latest[64];
    ASSERT_EQ(run_git(repo, "log -1 --format=%ct HEAD~1", latest, sizeof(latest)), 0);
    long long last_modified = strtoll(latest, NULL, 10);
    ASSERT_GT(last_modified, 0);

    cbm_githistory_result_t rust = {0}, c = {0};
    ASSERT_EQ(cbm_pipeline_githistory_compute(repo, &rust),
              cbm_pipeline_githistory_compute_c_ref(repo, &c));
    ASSERT_EQ(compare_history(&rust, &c), 0);
    ASSERT_EQ(rust.commit_count, 4);
    ASSERT_EQ(rust.count, 1);
    ASSERT_EQ(rust.file_temporal_count, 2);
    ASSERT_STR_EQ(rust.file_temporal[0].file_path, "a.go");
    ASSERT_STR_EQ(rust.file_temporal[1].file_path, "b.c");
    ASSERT_EQ(rust.file_temporal[0].last_modified, last_modified);
    ASSERT_EQ(rust.couplings[0].last_co_change, last_modified);
    ASSERT_EQ(rust.couplings[0].co_change_count, 3);

    cbm_pipeline_ctx_t rust_ctx = {.gbuf = history_graph(repo), .project_name = "fixture"};
    cbm_pipeline_ctx_t c_ctx = {.gbuf = history_graph(repo), .project_name = "fixture"};
    ASSERT_EQ(cbm_pipeline_githistory_apply(&rust_ctx, &rust), 1);
    ASSERT_EQ(cbm_pipeline_githistory_apply_c_ref(&c_ctx, &c), 1);
    ASSERT_EQ(tg_dumps_differ(rust_ctx.gbuf, c_ctx.gbuf, "Git history"), 0);
    cbm_gbuf_free(rust_ctx.gbuf);
    cbm_gbuf_free(c_ctx.gbuf);
    free_history(&rust);
    free_history(&c);

    ASSERT_EQ(cbm_pipeline_githistory_compute(shallow, &rust),
              cbm_pipeline_githistory_compute_c_ref(shallow, &c));
    ASSERT_EQ(compare_history(&rust, &c), 0);
    ASSERT_EQ(rust.commit_count, 2);
    ASSERT_EQ(rust.count, 0);
    ASSERT_EQ(rust.file_temporal_count, 2);
    ASSERT_EQ(rust.file_temporal[0].change_count, 1);
    char patch[8192];
    ASSERT_EQ(run_git(shallow, "diff --unified=0 HEAD~1 HEAD --", patch, sizeof(patch)), 0);
    cbm_changed_hunk_t hunks[16];
    ASSERT_EQ(compare_hunks(patch, 16, hunks), -16);
    ASSERT_STR_EQ(hunks[0].path, "wide/file_00.c");
    free_history(&rust);
    free_history(&c);
    th_rmtree(repo);
    PASS();
#endif
}

TEST(git_passes_empty_non_repo_and_missing_git) {
#ifdef _WIN32
    SKIP_PLATFORM("Git shell fixture uses POSIX redirection");
#else
    const char *repo = th_mktempdir("mori_git_empty");
    ASSERT_NOT_NULL(repo);
    char empty_path[512];
    snprintf(empty_path, sizeof(empty_path), "%s/no-bin", repo);
    ASSERT_EQ(th_mkdir_p(empty_path), 0);

    for (int scenario = 0; scenario < 3; scenario++) {
        if (scenario == 1) {
            ASSERT_EQ(git_quiet(repo, "init -q -b main"), 0);
        } else if (scenario == 2) {
            ASSERT_EQ(th_write_file(TH_PATH(repo, "a.c"), "int a;\n"), 0);
            ASSERT_EQ(commit_fixture(repo), 0);
        }
        char *saved_path = NULL;
        bool had_path = false;
        if (scenario == 2) {
            const char *path = getenv("PATH");
            had_path = path != NULL;
            saved_path = path ? strdup(path) : NULL;
            ASSERT_EQ(cbm_setenv("PATH", empty_path, 1), 0);
        }
        cbm_githistory_result_t rust = {0}, c = {0};
        int rust_rc = cbm_pipeline_githistory_compute(repo, &rust);
        int c_rc = cbm_pipeline_githistory_compute_c_ref(repo, &c);
        char output[512];
        int git_rc = run_git(repo, "diff --unified=0 HEAD --", output, sizeof(output));
        if (scenario == 2) {
            if (had_path) {
                cbm_setenv("PATH", saved_path, 1);
            } else {
                cbm_unsetenv("PATH");
            }
            free(saved_path);
        }
        ASSERT_EQ(rust_rc, 0);
        ASSERT_EQ(rust_rc, c_rc);
        ASSERT_EQ(compare_history(&rust, &c), 0);
        ASSERT_EQ(rust.commit_count, 0);
        ASSERT_NULL(rust.couplings);
        ASSERT_NULL(rust.file_temporal);
        ASSERT_NEQ(git_rc, 0);
        ASSERT_STR_EQ(output, "");
        cbm_changed_hunk_t hunk;
        ASSERT_EQ(cbm_parse_hunks(output, &hunk, 1), 0);
        ASSERT_EQ(cbm_parse_hunks_c_ref(output, &hunk, 1), 0);
    }
    th_rmtree(repo);
    PASS();
#endif
}

TEST(git_history_commit_and_temporal_caps) {
#ifdef _WIN32
    SKIP_PLATFORM("Git fast-import fixture uses POSIX redirection");
#else
    const char *repo = th_mktempdir("mori_history_caps");
    ASSERT_NOT_NULL(repo);
    ASSERT_EQ(git_quiet(repo, "init -q -b main"), 0);
    FILE *input = cbm_fopen(TH_PATH(repo, "history.fi"), "wb");
    ASSERT_NOT_NULL(input);
    long long now = (long long)time(NULL) - 60;
    for (int i = 0; i <= 10000; i++) {
        fprintf(input,
                "commit refs/heads/main\ncommitter Fixture <fixture@example.com> %lld +0000\n"
                "data 1\nx\nM 100644 inline shard_%03d/a_%05d.c\ndata 1\nx\n"
                "M 100644 inline shard_%03d/b_%05d.c\ndata 1\ny\n\n",
                now, i / 100, i, i / 100, i);
    }
    ASSERT_EQ(fclose(input), 0);
    char import[512];
    snprintf(import, sizeof(import), "fast-import --quiet < \"%s/history.fi\"", repo);
    ASSERT_EQ(git_quiet(repo, import), 0);

    cbm_githistory_result_t rust = {0}, c = {0};
    ASSERT_EQ(cbm_pipeline_githistory_compute(repo, &rust),
              cbm_pipeline_githistory_compute_c_ref(repo, &c));
    ASSERT_EQ(compare_history(&rust, &c), 0);
    ASSERT_EQ(rust.commit_count, 10000);
    ASSERT_EQ(rust.count, 0);
    ASSERT_EQ(rust.file_temporal_count, 16384);
    ASSERT_STR_EQ(rust.file_temporal[0].file_path, "shard_100/a_10000.c");
    ASSERT_STR_EQ(rust.file_temporal[16383].file_path, "shard_018/b_01809.c");
    free_history(&rust);
    free_history(&c);
    th_rmtree(repo);
    PASS();
#endif
}

TEST(git_coupling_updates_pair_across_commits) {
    char *files[] = {"a.c", "b.c"};
    char *reversed[] = {"b.c", "a.c"};
    cbm_commit_files_t commits[] = {
        {.files = files, .count = 2, .timestamp = 100},
        {.files = reversed, .count = 2, .timestamp = 300},
        {.files = files, .count = 2, .timestamp = 200},
    };
    cbm_change_coupling_t rust[1], c[1];
    ASSERT_EQ(cbm_compute_change_coupling(commits, 2, rust, 1), 0);
    ASSERT_EQ(cbm_compute_change_coupling_c_ref(commits, 2, c, 1), 0);
    ASSERT_EQ(cbm_compute_change_coupling(commits, 3, rust, 1), 1);
    ASSERT_EQ(cbm_compute_change_coupling_c_ref(commits, 3, c, 1), 1);
    ASSERT_STR_EQ(rust[0].file_a, c[0].file_a);
    ASSERT_STR_EQ(rust[0].file_b, c[0].file_b);
    ASSERT_EQ(rust[0].co_change_count, 3);
    ASSERT_EQ(rust[0].co_change_count, c[0].co_change_count);
    ASSERT_EQ(rust[0].last_co_change, 300);
    ASSERT_EQ(rust[0].last_co_change, c[0].last_co_change);
    PASS();
}

TEST(git_coupling_duplicates_order_and_bound) {
#ifdef _WIN32
    SKIP_PLATFORM("Git history comparison uses the POSIX fixture helpers");
#else
    char *files[] = {"b.c", "a.go", "b.c", "c.rs", "d.py"};
    cbm_commit_files_t commits[] = {
        {.files = files, .count = 5, .timestamp = 123},
        {.files = files, .count = 5, .timestamp = 456},
        {.files = files, .count = 5, .timestamp = 234},
    };
    cbm_change_coupling_t rust[8], c[8];
    int count = cbm_compute_change_coupling(commits, 3, rust, 8);
    ASSERT_EQ(count, 7);
    ASSERT_EQ(cbm_compute_change_coupling_c_ref(commits, 3, c, 8), count);
    ASSERT_EQ(compare_couplings(rust, c, count), 0);
    ASSERT_EQ(cbm_compute_change_coupling(commits, 3, rust, 2), 2);
    ASSERT_EQ(compare_couplings(rust, c, 2), 0);
    int duplicate_pairs = 0;
    for (int i = 0; i < count; i++) {
        ASSERT_EQ(rust[i].last_co_change, 456);
        if (rust[i].co_change_count == 6) {
            duplicate_pairs++;
            ASSERT(rust[i].coupling_score == 2.0);
        }
    }
    ASSERT_EQ(duplicate_pairs, 3);
    PASS();
#endif
}

TEST(git_diff_real_staged_rename_and_hunks) {
#ifdef _WIN32
    SKIP_PLATFORM("Git shell fixture uses POSIX redirection");
#else
    const char *repo = th_mktempdir("mori_git_diff");
    ASSERT_NOT_NULL(repo);
    ASSERT_EQ(git_quiet(repo, "init -q -b main"), 0);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "a.c"), "old\n2\n3\n4\n5\n6\n7\nlast\n"), 0);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "old.c"), "int unchanged;\n"), 0);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "package-lock.json"), "old\n"), 0);
    ASSERT_EQ(commit_fixture(repo), 0);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "a.c"), "new\n2\n3\n4\n5\n6\n7\nnew last\n"), 0);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "package-lock.json"), "new\n"), 0);
    ASSERT_EQ(git_quiet(repo, "mv old.c renamed.c"), 0);
    ASSERT_EQ(git_quiet(repo, "add a.c package-lock.json"), 0);

    char status[1024], patch[8192];
    ASSERT_EQ(run_git(repo, "diff --cached --name-status -M", status, sizeof(status)), 0);
    ASSERT_EQ(run_git(repo, "diff --cached --no-ext-diff --no-color --unified=0 -M --",
                      patch, sizeof(patch)), 0);
    th_rmtree(repo);
    cbm_changed_file_t files[16];
    cbm_changed_hunk_t hunks[16];
    ASSERT_EQ(compare_name_status(status, 16, files), -2);
    ASSERT_STR_EQ(files[0].path, "a.c");
    ASSERT_STR_EQ(files[0].status, "M");
    ASSERT_STR_EQ(files[1].path, "renamed.c");
    ASSERT_STR_EQ(files[1].old_path, "old.c");
    ASSERT_STR_EQ(files[1].status, "R");
    ASSERT_EQ(compare_name_status(status, 1, files), -1);
    ASSERT_EQ(compare_hunks(patch, 16, hunks), -2);
    ASSERT_STR_EQ(hunks[0].path, "a.c");
    ASSERT_EQ(hunks[0].start_line, 1);
    ASSERT_EQ(hunks[0].end_line, 1);
    ASSERT_EQ(hunks[1].start_line, 8);
    ASSERT_EQ(hunks[1].end_line, 8);
    ASSERT_EQ(compare_hunks(patch, 1, hunks), -1);
    PASS();
#endif
}

TEST(git_diff_raw_rows_and_path_caps) {
    char path[1700];
    memset(path, 'a', sizeof(path) - 1);
    path[sizeof(path) - 1] = '\0';
    char status[4096], patch[4096];
    snprintf(status, sizeof(status), "bad\n\nR100\told.c\t%s\n"
             "M\tvendor/skipped.c\nC100\tfirst.c\tsecond.c\nM\tfirst.c\nR42\tsolo.c",
             path);
    snprintf(patch, sizeof(patch), "+++ b/%s\n@@ -1 +4,2 @@\n"
             "+++ b/package-lock.json\n@@ -2 +3 @@\n"
             "+++ b/a.c\n@@ -1 +2,0 @@\n@@ -1 +0,0 @@\n@@ -1 +8 @@",
             path);
    cbm_changed_file_t files[16];
    cbm_changed_hunk_t hunks[16];
    ASSERT_EQ(compare_name_status(status, 16, files), -4);
    ASSERT_EQ(strlen(files[0].path), 511);
    ASSERT_STR_EQ(files[0].old_path, "old.c");
    ASSERT_STR_EQ(files[1].path, "first.c");
    ASSERT_STR_EQ(files[2].path, "first.c");
    ASSERT_STR_EQ(files[3].old_path, "solo.c");
    ASSERT_EQ(compare_hunks(patch, 16, hunks), -3);
    ASSERT_EQ(strlen(hunks[0].path), 511);
    ASSERT_EQ(hunks[0].start_line, 4);
    ASSERT_EQ(hunks[0].end_line, 5);
    ASSERT_EQ(hunks[1].start_line, 2);
    ASSERT_EQ(hunks[1].end_line, 2);
    ASSERT_EQ(hunks[2].start_line, 8);
    ASSERT_EQ(compare_name_status(NULL, 16, files), 0);
    ASSERT_EQ(compare_hunks(NULL, 16, hunks), 0);
    const char *ranges[] = {"", "  +5", "0,0", "12,  -2", "  21garbage", "9,"};
    const int starts[] = {0, 5, 0, 12, 21, 9};
    const int counts[] = {1, 1, 0, -2, 1, 0};
    for (size_t i = 0; i < sizeof(ranges) / sizeof(ranges[0]); i++) {
        int start, count, c_start, c_count;
        cbm_parse_range(ranges[i], &start, &count);
        cbm_parse_range_c_ref(ranges[i], &c_start, &c_count);
        ASSERT_EQ(start, starts[i]);
        ASSERT_EQ(count, counts[i]);
        ASSERT_EQ(start, c_start);
        ASSERT_EQ(count, c_count);
    }
    PASS();
}

static void free_db(char **paths, cbm_compile_flags_t **flags, int count,
                    void (*free_flags)(cbm_compile_flags_t *)) {
    for (int i = 0; i < count; i++) {
        free(paths[i]);
        free_flags(flags[i]);
    }
    free(paths);
    free(flags);
}

static int compare_flags(const cbm_compile_flags_t *rust, const cbm_compile_flags_t *c) {
    ASSERT_EQ(rust->include_count, c->include_count);
    ASSERT_EQ(rust->define_count, c->define_count);
    ASSERT_STR_EQ(rust->standard, c->standard);
    for (int i = 0; i < rust->include_count; i++) {
        ASSERT_STR_EQ(rust->include_paths[i], c->include_paths[i]);
    }
    for (int i = 0; i < rust->define_count; i++) {
        ASSERT_STR_EQ(rust->defines[i], c->defines[i]);
    }
    PASS();
}

static int compare_db(const char *json, char ***paths, cbm_compile_flags_t ***flags, int expect) {
    char **c_paths;
    cbm_compile_flags_t **c_flags;
    int n = cbm_parse_compile_commands(json, "/repo", paths, flags);
    int c_n = cbm_parse_compile_commands_c_ref(json, "/repo", &c_paths, &c_flags);
    ASSERT_EQ(n, c_n);
    ASSERT_EQ(n, expect);
    ASSERT_EQ(*paths == NULL, c_paths == NULL);
    ASSERT_EQ(*flags == NULL, c_flags == NULL);
    for (int i = 0; i < n; i++) {
        ASSERT_STR_EQ((*paths)[i], c_paths[i]);
        ASSERT_EQ(compare_flags((*flags)[i], c_flags[i]), 0);
    }
    free_db(c_paths, c_flags, n, cbm_compile_flags_free_c_ref);
    PASS();
}

TEST(compile_commands_rows_flags_and_duplicates) {
    const char *json =
        "[{\"directory\":\"/repo/build\",\"file\":\"../src/a.c\","
          "\"arguments\":[\"cc\",\"-Iinclude\",2,\"-I\",\"include\",\"-isystem\",\"\","
          "\"-DFOO=7\",\"-D\",\"BAR\",\"-std=c89\",\"-std=c17\"],\"command\":\"cc -DIGNORED\"},"
         "{\"directory\":\"/repo/build\",\"file\":\"../src/a.c\","
          "\"command\":\"cc -I'/absolute with space' -DNAME=\\\"two words\\\" -D\\tNUM=1\"},"
         "{\"file\":\"/repo/first.c\",\"file\":\"/repo/last.c\",\"directory\":false,\"command\":\"cc\"},"
         "{\"file\":\"/repo/nul.c\\u0000ignore\",\"command\":\"cc -DOK\\u0000 -DNO\"},"
         "{\"file\":\"/repository/outside.c\",\"command\":\"cc -c\"},"
         "{\"file\":\"/repo/missing.c\",\"arguments\":[],\"command\":\"cc\"},"
         "{\"file\":42,\"command\":\"cc\"},null]";
    char **paths;
    cbm_compile_flags_t **flags;
    ASSERT_EQ(compare_db(json, &paths, &flags, 4), 0);
    ASSERT_STR_EQ(paths[0], "build/../src/a.c");
    ASSERT_STR_EQ(paths[1], paths[0]);
    ASSERT_STR_EQ(paths[2], "first.c");
    ASSERT_STR_EQ(paths[3], "nul.c");
    ASSERT_EQ(flags[0]->include_count, 3);
    ASSERT_STR_EQ(flags[0]->include_paths[0], "/repo/build/include");
    ASSERT_STR_EQ(flags[0]->include_paths[1], flags[0]->include_paths[0]);
    ASSERT_STR_EQ(flags[0]->include_paths[2], "/repo/build/");
    ASSERT_EQ(flags[0]->define_count, 2);
    ASSERT_STR_EQ(flags[0]->defines[0], "FOO=7");
    ASSERT_STR_EQ(flags[0]->defines[1], "BAR");
    ASSERT_STR_EQ(flags[0]->standard, "c17");
    ASSERT_STR_EQ(flags[1]->include_paths[0], "/absolute with space");
    ASSERT_STR_EQ(flags[1]->defines[0], "NAME=two words");
    ASSERT_STR_EQ(flags[1]->defines[1], "NUM=1");
    ASSERT_STR_EQ(flags[3]->defines[0], "OK");
    free_db(paths, flags, 4, cbm_compile_flags_free);

    ASSERT_EQ(compare_db("[]", &paths, &flags, 0), 0);
    ASSERT_NULL(paths);
    ASSERT_NULL(flags);
    ASSERT_EQ(compare_db("[null]", &paths, &flags, 0), 0);
    ASSERT_NOT_NULL(paths);
    ASSERT_NOT_NULL(flags);
    free_db(paths, flags, 0, cbm_compile_flags_free);
    ASSERT_EQ(compare_db("{}", &paths, &flags, -1), 0);
    ASSERT_NULL(paths);
    ASSERT_NULL(flags);
    ASSERT_EQ(compare_db("[", &paths, &flags, -1), 0);
    ASSERT_NULL(paths);
    ASSERT_NULL(flags);
    PASS();
}

TEST(compile_commands_null_flag_operands) {
    const char *define_args[] = {"cc", "-D", NULL};
    cbm_compile_flags_t *rust = cbm_extract_flags(define_args, 3, "/repo");
    cbm_compile_flags_t *c = cbm_extract_flags_c_ref(define_args, 3, "/repo");
    ASSERT_NOT_NULL(rust);
    ASSERT_NOT_NULL(c);
    ASSERT_EQ(compare_flags(rust, c), 0);
    ASSERT_EQ(rust->define_count, 0);
    cbm_compile_flags_free(rust);
    cbm_compile_flags_free_c_ref(c);

    const char *include_args[] = {"cc", "-I", NULL, "-DKEEP", "-isystem", NULL, "-std=c17"};
    rust = cbm_extract_flags(include_args, 7, "/repo");
    c = cbm_extract_flags_c_ref(include_args, 7, "/repo");
    ASSERT_NOT_NULL(rust);
    ASSERT_NOT_NULL(c);
    ASSERT_EQ(compare_flags(rust, c), 0);
    ASSERT_EQ(rust->include_count, 1);
    ASSERT_NULL(rust->include_paths[0]);
    ASSERT_EQ(rust->define_count, 1);
    ASSERT_STR_EQ(rust->defines[0], "KEEP");
    ASSERT_STR_EQ(rust->standard, "c17");
    cbm_compile_flags_free(rust);
    cbm_compile_flags_free_c_ref(c);
    PASS();
}

TEST(compile_commands_token_and_argument_caps) {
    char command[5000];
    memset(command, 'x', sizeof(command));
    memcpy(command, "cc \"", 4);
    memcpy(command + sizeof(command) - 11, "\" -DTAIL=1", 11);
    char *rust[3], *c[3];
    ASSERT_EQ(cbm_split_command(command, rust, 3), 3);
    ASSERT_EQ(cbm_split_command_c_ref(command, c, 3), 3);
    ASSERT_STR_EQ(rust[0], "cc");
    ASSERT_EQ(strlen(rust[1]), 4095);
    ASSERT_STR_EQ(rust[2], "-DTAIL=1");
    for (int i = 0; i < 3; i++) {
        ASSERT_STR_EQ(rust[i], c[i]);
        free(rust[i]);
        free(c[i]);
    }
    ASSERT_EQ(cbm_split_command("a b c", rust, 2), 2);
    ASSERT_STR_EQ(rust[1], "b");
    free(rust[0]);
    free(rust[1]);

    char json[4096];
    const char *prefix = "[{\"file\":\"/repo/a.c\",\"arguments\":[\"cc\",";
    const char *suffix = "\"-DIN\",\"-DOUT\"]}]";
    size_t len = strlen(prefix);
    memcpy(json, prefix, len);
    for (int i = 0; i < 254; i++) {
        memcpy(json + len, "0,\"-c\",", 7);
        len += 7;
    }
    strcpy(json + len, suffix);
    char **paths;
    cbm_compile_flags_t **flags;
    ASSERT_EQ(compare_db(json, &paths, &flags, 1), 0);
    ASSERT_EQ(flags[0]->define_count, 1);
    ASSERT_STR_EQ(flags[0]->defines[0], "IN");
    free_db(paths, flags, 1, cbm_compile_flags_free);
    PASS();
}

SUITE(git_passes) {
    RUN_TEST(git_history_full_and_shallow);
    RUN_TEST(git_passes_empty_non_repo_and_missing_git);
    RUN_TEST(git_history_commit_and_temporal_caps);
    RUN_TEST(git_coupling_updates_pair_across_commits);
    RUN_TEST(git_coupling_duplicates_order_and_bound);
    RUN_TEST(git_diff_real_staged_rename_and_hunks);
    RUN_TEST(git_diff_raw_rows_and_path_caps);
    RUN_TEST(compile_commands_rows_flags_and_duplicates);
    RUN_TEST(compile_commands_null_flag_operands);
    RUN_TEST(compile_commands_token_and_argument_caps);
}
