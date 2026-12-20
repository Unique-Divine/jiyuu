use std::path::Path;

use super::super::test_support::{Scratch, read};
use super::*;

// cli_upsert_instructions_fresh
#[test]
fn upsert_instructions_fresh() {
    let scratch = Scratch::new();
    let path = scratch.path("AGENTS.md");
    assert_eq!(
        upsert_instructions(&path, "# Test content\nHello world\n"),
        AgentEdit::Ok
    );
    let data = read(&path);
    assert!(data.contains("<!-- codebase-memory-mcp:start -->"));
    assert!(data.contains("<!-- codebase-memory-mcp:end -->"));
    assert!(data.contains("Hello world"));
}

// cli_upsert_instructions_existing
#[test]
fn upsert_instructions_existing() {
    let scratch = Scratch::new();
    let path =
        scratch.write("AGENTS.md", "# My Project Rules\n\nDo the thing.\n");
    assert_eq!(
        upsert_instructions(&path, "# CMM\nUse search_graph\n"),
        AgentEdit::Ok
    );
    let data = read(&path);
    assert!(data.contains("My Project Rules"));
    assert!(data.contains("Do the thing"));
    assert!(data.contains("codebase-memory-mcp:start"));
    assert!(data.contains("search_graph"));
}

// cli_upsert_instructions_replace
#[test]
fn upsert_instructions_replace() {
    let scratch = Scratch::new();
    let path = scratch.write(
        "AGENTS.md",
        "# Rules\n\
         <!-- codebase-memory-mcp:start -->\n\
         OLD CONTENT\n\
         <!-- codebase-memory-mcp:end -->\n\
         # Other stuff\n",
    );
    assert_eq!(upsert_instructions(&path, "NEW CONTENT\n"), AgentEdit::Ok);
    let data = read(&path);
    assert!(!data.contains("OLD CONTENT"));
    assert!(data.contains("NEW CONTENT"));
    assert!(data.contains("# Rules"));
    assert!(data.contains("# Other stuff"));
}

// cli_upsert_instructions_no_duplicate
#[test]
fn upsert_instructions_no_duplicate() {
    let scratch = Scratch::new();
    let path = scratch.path("AGENTS.md");
    upsert_instructions(&path, "Content v1\n");
    upsert_instructions(&path, "Content v2\n");
    let data = read(&path);
    assert_eq!(data.matches("codebase-memory-mcp:start").count(), 1);
    assert!(data.contains("Content v2"));
    assert!(!data.contains("Content v1"));
}

// cli_remove_instructions
#[test]
fn remove_instructions_keeps_the_rest_of_the_file() {
    let scratch = Scratch::new();
    let path = scratch.write(
        "AGENTS.md",
        "# Rules\n\
         <!-- codebase-memory-mcp:start -->\n\
         CMM Content\n\
         <!-- codebase-memory-mcp:end -->\n\
         # Other\n",
    );
    assert_eq!(remove_instructions(&path), AgentEdit::Ok);
    let data = read(&path);
    assert!(!data.contains("CMM Content"));
    assert!(!data.contains("codebase-memory-mcp"));
    assert!(data.contains("# Rules"));
    assert!(data.contains("# Other"));
}

// no C unit test
#[test]
fn upsert_instructions_creates_the_parent_directory() {
    let scratch = Scratch::new();
    let path = scratch.path("nested/rules/AGENTS.md");
    assert_eq!(upsert_instructions(&path, "Content\n"), AgentEdit::Ok);
    assert!(read(&path).contains("Content"));
}

// no C unit test
#[test]
fn windsurf_rules_refuse_a_file_over_the_global_limit() {
    let scratch = Scratch::new();
    let path = scratch.path("global_rules.md");
    assert_eq!(upsert_windsurf_rules(&path, "Short rules\n"), AgentEdit::Ok);
    assert!(read(&path).contains("Short rules"));

    let large = scratch.path("large_rules.md");
    let content = "x".repeat(WINDSURF_GLOBAL_RULES_MAX_BYTES);
    assert_eq!(upsert_windsurf_rules(&large, &content), AgentEdit::Error);
    assert!(!Path::new(&large).exists());
    assert_eq!(upsert_instructions(&large, &content), AgentEdit::Ok);
}

// no C unit test
#[test]
fn ensure_parent_dir_accepts_bare_names_and_rejects_long_paths() {
    let scratch = Scratch::new();
    assert_eq!(ensure_parent_dir(""), AgentEdit::Error);
    assert_eq!(ensure_parent_dir("AGENTS.md"), AgentEdit::Ok);
    assert_eq!(ensure_parent_dir("/AGENTS.md"), AgentEdit::Ok);
    assert_eq!(ensure_parent_dir(&"a/".repeat(512)), AgentEdit::Error);
    assert_eq!(
        ensure_parent_dir(&scratch.path("a/b/file.md")),
        AgentEdit::Ok
    );
    assert!(Path::new(&scratch.path("a/b")).is_dir());
}

// no C unit test
#[test]
fn read_file_str_returns_bytes_or_none() {
    let scratch = Scratch::new();
    let path = scratch.write("config.json", "{\"a\": 1}\n");
    assert_eq!(read_file_str(&path).as_deref(), Some(&b"{\"a\": 1}\n"[..]));
    assert_eq!(read_file_str(&scratch.path("missing.json")), None);
}
