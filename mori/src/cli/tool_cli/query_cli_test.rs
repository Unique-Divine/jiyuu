use super::*;

const INDEX: &str = r#"{"properties":{"repo_path":{"type":"string"},"mode":{"type":"string"},"target_projects":{"type":"array"}}}"#;
const SEARCH: &str = r#"{"properties":{"limit":{"type":"integer"},"exclude_entry_points":{"type":"boolean"},"semantic_query":{"type":"array"},"name_pattern":{"type":"string"}}}"#;
const COVERAGE: &str =
    r#"{"properties":{"project":{"type":"string"},"paths":{"type":"array"}}}"#;

fn parse(schema: &str, flags: &[&str]) -> Value {
    serde_json::from_slice(
        &build_args("tool", Some(schema), flags.iter().copied()).unwrap(),
    )
    .unwrap()
}

#[test]
fn cli_build_args_json_string_flag_issue680() {
    assert_eq!(parse(INDEX, &["--repo-path", "/x"])["repo_path"], "/x");
}
#[test]
fn cli_build_args_json_integer_flag_issue680() {
    assert_eq!(parse(SEARCH, &["--limit", "100"])["limit"], 100);
}
#[test]
fn cli_build_args_json_bare_boolean_issue680() {
    assert_eq!(
        parse(SEARCH, &["--exclude-entry-points"])["exclude_entry_points"],
        true
    );
}
#[test]
fn cli_build_args_json_array_flag_accepts_json_literal() {
    for (flags, expected) in [
        (
            &["--project", "p", "--paths", r#"["lib","t"]"#][..],
            serde_json::json!(["lib", "t"]),
        ),
        (
            &["--project", "p", "--paths", "lib", "--paths", "t"][..],
            serde_json::json!(["lib", "t"]),
        ),
        (
            &["--project", "p", "--paths", "[weird"][..],
            serde_json::json!(["[weird"]),
        ),
    ] {
        assert_eq!(parse(COVERAGE, flags)["paths"], expected);
    }
}
#[test]
fn cli_build_args_json_target_projects_literal_issue1133() {
    assert_eq!(
        parse(
            INDEX,
            &[
                "--repo-path",
                "/r",
                "--mode",
                "cross-repo-intelligence",
                "--target-projects",
                r#"["*"]"#
            ]
        )["target_projects"],
        serde_json::json!(["*"])
    );
    assert_eq!(
        parse(
            INDEX,
            &[
                "--repo-path",
                "/r",
                "--target-projects",
                r#"["svc-a","svc-b"]"#
            ]
        )["target_projects"],
        serde_json::json!(["svc-a", "svc-b"])
    );
}
#[test]
fn cli_build_args_json_repeated_array_issue680() {
    assert_eq!(
        parse(
            SEARCH,
            &["--semantic-query", "send", "--semantic-query", "publish"]
        )["semantic_query"],
        serde_json::json!(["send", "publish"])
    );
}
#[test]
fn cli_build_args_json_array_literal() {
    assert_eq!(
        parse(
            SEARCH,
            &["--semantic-query", r#"["create","billing","account"]"#]
        )["semantic_query"],
        serde_json::json!(["create", "billing", "account"])
    );
}
#[test]
fn cli_build_args_json_array_literal_empty() {
    assert_eq!(
        parse(SEARCH, &["--semantic-query", "[]"])["semantic_query"],
        serde_json::json!([])
    );
}
#[test]
fn cli_build_args_json_array_literal_malformed() {
    assert_eq!(
        parse(SEARCH, &["--semantic-query", r#"["create","#])["semantic_query"],
        serde_json::json!([r#"["create","#])
    );
}
#[test]
fn cli_build_args_json_array_literal_non_string_items() {
    assert_eq!(
        parse(SEARCH, &["--semantic-query", "[1,2]"])["semantic_query"],
        serde_json::json!([1, 2])
    );
}
#[test]
fn cli_build_args_json_array_literal_mixed_with_repeated() {
    assert_eq!(
        parse(
            SEARCH,
            &[
                "--semantic-query",
                "send",
                "--semantic-query",
                r#"["publish","emit"]"#,
                "--semantic-query",
                "notify"
            ]
        )["semantic_query"],
        serde_json::json!(["send", "publish", "emit", "notify"])
    );
}
#[test]
fn cli_build_args_json_array_literal_repeated() {
    assert_eq!(
        parse(
            SEARCH,
            &[
                "--semantic-query",
                r#"["send"]"#,
                "--semantic-query",
                r#"["publish"]"#
            ]
        )["semantic_query"],
        serde_json::json!(["send", "publish"])
    );
}
#[test]
fn cli_build_args_json_kebab_to_snake_issue680() {
    assert_eq!(
        parse(SEARCH, &["--name-pattern", "Foo.*"])["name_pattern"],
        "Foo.*"
    );
}
#[test]
fn cli_build_args_json_key_equals_value_issue680() {
    assert_eq!(parse(INDEX, &["--repo-path=/a b"])["repo_path"], "/a b");
}
#[test]
fn cli_build_args_json_bad_positional_errors_issue680() {
    assert_eq!(
        build_args("search_graph", Some(SEARCH), ["foo"].into_iter())
            .unwrap_err(),
        "unexpected argument 'foo' (expected --flag value)"
    );
}

#[test]
fn malformed_utf8_preserves_c_error_and_boolean_coercion() {
    assert_eq!(
        build_args_bytes(
            b"index_repository",
            Some(INDEX),
            [b"--repo-path".as_slice(), b"/\xff"].into_iter()
        ),
        Err(Vec::new())
    );
    assert_eq!(
        build_args_bytes(
            b"search_graph",
            Some(SEARCH),
            [b"--exclude-entry-points".as_slice(), b"\xff"].into_iter()
        )
        .unwrap(),
        br#"{"exclude_entry_points":false}"#
    );
    let error = build_args_bytes(
        b"search_graph",
        Some(SEARCH),
        [b"invalid\xff".as_slice()].into_iter(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        b"unexpected argument 'invalid\xff' (expected --flag value)"
    );
}
