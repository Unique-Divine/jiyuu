use super::*;

const SCHEMA: &str = r#"{
  "properties": {
    "query": {"type": "string", "description": "Cypher query"},
    "project": {"type": "string"},
    "repo_path": {"type": "string"},
    "name_pattern": {"type": "string"},
    "a_b_c": {"type": "string"},
    "mode": {
      "type": "string",
      "enum": ["full", "fast", "cross-repo-intelligence"],
      "default": "full"
    },
    "scope": {"type": "string", "enum": ["files", "impact", "tests"]},
    "format": {"type": "string", "enum": ["tree", "json"], "default": "tree"},
    "max_rows": {"type": "integer"},
    "offset": {"type": "integer"},
    "limit": {"type": "integer", "default": 50},
    "ratio": {"type": "number"},
    "include_details": {"type": "boolean", "default": false},
    "paths": {"type": "array", "items": {"type": "string"}},
    "filter": {"type": "object"},
    "untyped": {"description": "no type"}
  },
  "required": ["project"]
}"#;
const NO_PROPERTIES: &str = r#"{"type":"object"}"#;

type Case = (
    Option<&'static str>,
    &'static [&'static str],
    Option<&'static str>,
);

/// Invocation -> exact argument JSON. `None` means the flags are refused.
const CASES: &[Case] = &[
    // Spellings of one field, and both value forms.
    (Some(SCHEMA), &[], Some("{}")),
    (
        Some(SCHEMA),
        &["--repo-path", "/x"],
        Some(r#"{"repo_path":"/x"}"#),
    ),
    (
        Some(SCHEMA),
        &["--repo_path", "/x"],
        Some(r#"{"repo_path":"/x"}"#),
    ),
    (
        Some(SCHEMA),
        &["--repo-path=/a b"],
        Some(r#"{"repo_path":"/a b"}"#),
    ),
    (
        Some(SCHEMA),
        &["--repo_path=/x"],
        Some(r#"{"repo_path":"/x"}"#),
    ),
    (Some(SCHEMA), &["--a-b_c=1"], Some(r#"{"a_b_c":"1"}"#)),
    (Some(SCHEMA), &["--a_b-c", "1"], Some(r#"{"a_b_c":"1"}"#)),
    (
        Some(SCHEMA),
        &["--name-pattern", "Foo.*"],
        Some(r#"{"name_pattern":"Foo.*"}"#),
    ),
    (
        Some(SCHEMA),
        &["--project", "my-project", "--name-pattern", "^(Add|run)$"],
        Some(r#"{"project":"my-project","name_pattern":"^(Add|run)$"}"#),
    ),
    (
        Some(SCHEMA),
        &[
            "--project=desk",
            "--query",
            "MATCH (n) WHERE n.name = \"Mori\" RETURN n",
        ],
        Some(
            r#"{"project":"desk","query":"MATCH (n) WHERE n.name = \"Mori\" RETURN n"}"#,
        ),
    ),
    (Some(SCHEMA), &["--query=a=b"], Some(r#"{"query":"a=b"}"#)),
    (
        Some(SCHEMA),
        &["--query", "a=b"],
        Some(r#"{"query":"a=b"}"#),
    ),
    (
        Some(SCHEMA),
        &["--query", "né 木"],
        Some(r#"{"query":"né 木"}"#),
    ),
    // Enumerated strings.
    (
        Some(SCHEMA),
        &["--repo-path", "/r", "--mode", "cross-repo-intelligence"],
        Some(r#"{"repo_path":"/r","mode":"cross-repo-intelligence"}"#),
    ),
    (Some(SCHEMA), &["--mode=fast"], Some(r#"{"mode":"fast"}"#)),
    // The tools take aliases and fall back on values the schema omits.
    (Some(SCHEMA), &["--mode"], Some(r#"{"mode":""}"#)),
    (
        Some(SCHEMA),
        &["--mode", "store"],
        Some(r#"{"mode":"store"}"#),
    ),
    (
        Some(SCHEMA),
        &["--scope", "symbols"],
        Some(r#"{"scope":"symbols"}"#),
    ),
    (Some(SCHEMA), &["--format="], Some(r#"{"format":""}"#)),
    (
        Some(SCHEMA),
        &["--format", "text"],
        Some(r#"{"format":"text"}"#),
    ),
    // Values that start with dashes.
    (
        Some(SCHEMA),
        &["--query=--value"],
        Some(r#"{"query":"--value"}"#),
    ),
    (
        Some(SCHEMA),
        &["--query", "-foo"],
        Some(r#"{"query":"-foo"}"#),
    ),
    (Some(SCHEMA), &["--query", "-"], Some(r#"{"query":"-"}"#)),
    (Some(SCHEMA), &["--query=-h"], Some(r#"{"query":"-h"}"#)),
    (
        Some(SCHEMA),
        &["--max_rows", "-4"],
        Some(r#"{"max_rows":-4}"#),
    ),
    // A flag with no value.
    (Some(SCHEMA), &["--project"], Some(r#"{"project":""}"#)),
    (Some(SCHEMA), &["--project="], Some(r#"{"project":""}"#)),
    (Some(SCHEMA), &["--project", ""], Some(r#"{"project":""}"#)),
    (
        Some(SCHEMA),
        &["--query=--value", "--project"],
        Some(r#"{"query":"--value","project":""}"#),
    ),
    (
        Some(SCHEMA),
        &["--project", "--query", "q"],
        Some(r#"{"project":"","query":"q"}"#),
    ),
    (Some(SCHEMA), &["--offset"], Some(r#"{"offset":""}"#)),
    // `--` ends the flags.
    (
        Some(SCHEMA),
        &["--offset", "--", "--ignored"],
        Some(r#"{"offset":""}"#),
    ),
    (
        Some(SCHEMA),
        &["--project=p", "--", "stray", "--nope=1"],
        Some(r#"{"project":"p"}"#),
    ),
    (Some(SCHEMA), &["--", "--project=p"], Some("{}")),
    // Repeated scalar flags keep every occurrence, in input order.
    (
        Some(SCHEMA),
        &[
            "--max-rows=+7",
            "--project=a",
            "--max_rows",
            "-4",
            "--project=b",
        ],
        Some(r#"{"max_rows":7,"project":"a","max_rows":-4,"project":"b"}"#),
    ),
    // Integers follow C strtol; anything else stays a string.
    (Some(SCHEMA), &["--limit", "100"], Some(r#"{"limit":100}"#)),
    (Some(SCHEMA), &["--limit=007"], Some(r#"{"limit":7}"#)),
    (
        Some(SCHEMA),
        &["--limit", " \t+42"],
        Some(r#"{"limit":42}"#),
    ),
    (Some(SCHEMA), &["--offset=1 "], Some(r#"{"offset":"1 "}"#)),
    (Some(SCHEMA), &["--offset=0x2"], Some(r#"{"offset":"0x2"}"#)),
    (Some(SCHEMA), &["--offset=1.5"], Some(r#"{"offset":"1.5"}"#)),
    (
        Some(SCHEMA),
        &["--offset", "ten"],
        Some(r#"{"offset":"ten"}"#),
    ),
    // Numbers follow C strtod.
    (Some(SCHEMA), &["--ratio", "1.5"], Some(r#"{"ratio":1.5}"#)),
    (Some(SCHEMA), &["--ratio=2"], Some(r#"{"ratio":2.0}"#)),
    (
        Some(SCHEMA),
        &["--ratio=-1e3"],
        Some(r#"{"ratio":-1000.0}"#),
    ),
    (Some(SCHEMA), &["--ratio=0x10"], Some(r#"{"ratio":16.0}"#)),
    (
        Some(SCHEMA),
        &["--ratio", "half"],
        Some(r#"{"ratio":"half"}"#),
    ),
    (Some(SCHEMA), &["--ratio"], Some(r#"{"ratio":""}"#)),
    (Some(SCHEMA), &["--ratio=nan"], None),
    (Some(SCHEMA), &["--ratio=inf"], None),
    // Booleans: bare is true; only true, 1 and yes are true.
    (
        Some(SCHEMA),
        &["--include-details"],
        Some(r#"{"include_details":true}"#),
    ),
    (
        Some(SCHEMA),
        &["--include-details", "--project", "p"],
        Some(r#"{"include_details":true,"project":"p"}"#),
    ),
    (
        Some(SCHEMA),
        &["--include-details", "false", "--project", "p"],
        Some(r#"{"include_details":false,"project":"p"}"#),
    ),
    (
        Some(SCHEMA),
        &["--include-details", "yes"],
        Some(r#"{"include_details":true}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details=true"],
        Some(r#"{"include_details":true}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details=1"],
        Some(r#"{"include_details":true}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details="],
        Some(r#"{"include_details":false}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details=false"],
        Some(r#"{"include_details":false}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details=0"],
        Some(r#"{"include_details":false}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details=TRUE"],
        Some(r#"{"include_details":false}"#),
    ),
    (
        Some(SCHEMA),
        &["--include_details=arbitrary"],
        Some(r#"{"include_details":false}"#),
    ),
    // Arrays: repeats and JSON literals merge at the first occurrence.
    (
        Some(SCHEMA),
        &["--project", "p", "--paths", r#"["lib","t"]"#],
        Some(r#"{"project":"p","paths":["lib","t"]}"#),
    ),
    (
        Some(SCHEMA),
        &["--paths", "lib", "--project", "p", "--paths", "t"],
        Some(r#"{"paths":["lib","t"],"project":"p"}"#),
    ),
    (
        Some(SCHEMA),
        &[
            "--paths=[]",
            "--project=desk",
            "--paths",
            "first",
            r#"--paths=["second","third"]"#,
            "--paths=",
            "--project=other",
        ],
        Some(
            r#"{"paths":["first","second","third",""],"project":"desk","project":"other"}"#,
        ),
    ),
    (
        Some(SCHEMA),
        &[
            "--paths",
            "send",
            "--paths",
            r#"["publish","emit"]"#,
            "--paths",
            "x",
        ],
        Some(r#"{"paths":["send","publish","emit","x"]}"#),
    ),
    (
        Some(SCHEMA),
        &["--paths", r#"["*"]"#],
        Some(r#"{"paths":["*"]}"#),
    ),
    (Some(SCHEMA), &["--paths", "[]"], Some(r#"{"paths":[]}"#)),
    (Some(SCHEMA), &["--paths=[1,2]"], Some(r#"{"paths":[1,2]}"#)),
    (
        Some(SCHEMA),
        &[r#"--paths=[{"a":[1]},null,true]"#],
        Some(r#"{"paths":[{"a":[1]},null,true]}"#),
    ),
    (Some(SCHEMA), &["--paths=["], Some(r#"{"paths":["["]}"#)),
    (
        Some(SCHEMA),
        &["--paths", "[weird"],
        Some(r#"{"paths":["[weird"]}"#),
    ),
    (
        Some(SCHEMA),
        &["--paths", r#"["create","#],
        Some(r#"{"paths":["[\"create\","]}"#),
    ),
    (
        Some(SCHEMA),
        &["--paths", " [1]"],
        Some(r#"{"paths":[" [1]"]}"#),
    ),
    (
        Some(SCHEMA),
        &["--paths", r#"{"a":1}"#],
        Some(r#"{"paths":["{\"a\":1}"]}"#),
    ),
    (
        Some(SCHEMA),
        &[r#"--paths=["a\u0000b"]"#],
        Some(r#"{"paths":["a"]}"#),
    ),
    (
        Some(SCHEMA),
        &["--paths", "-x"],
        Some(r#"{"paths":["-x"]}"#),
    ),
    (Some(SCHEMA), &["--paths"], None),
    (Some(SCHEMA), &["--paths", "--project", "p"], None),
    // Other schema types pass the text through.
    (
        Some(SCHEMA),
        &[r#"--filter={"a":1}"#],
        Some(r#"{"filter":"{\"a\":1}"}"#),
    ),
    // Refused: flags the schema does not type, and stray words.
    (Some(SCHEMA), &["--max-row=1"], None),
    (Some(SCHEMA), &["--future-field", "x"], None),
    (Some(SCHEMA), &["--untyped=1"], None),
    (Some(SCHEMA), &["--project=desk", "unexpected"], None),
    (Some(SCHEMA), &["--project", "desk", ""], None),
    (Some(r#"{"properties":{}}"#), &["--project=p"], None),
    // No usable schema: every flag passes through as a string.
    (
        None,
        &["--a-b", "1", "--flag", "--x=[1]", "--a_b=2"],
        Some(r#"{"a_b":"1","flag":"","x":"[1]","a_b":"2"}"#),
    ),
    (
        Some("not json"),
        &["--future-field", "true"],
        Some(r#"{"future_field":"true"}"#),
    ),
    (
        Some(NO_PROPERTIES),
        &["--limit=3", "--", "--x"],
        Some(r#"{"limit":"3"}"#),
    ),
    (
        Some(r#"{"properties":[]}"#),
        &["--limit", "-3"],
        Some(r#"{"limit":"-3"}"#),
    ),
    (None, &["--x=1", "stray"], None),
];

#[test]
fn flags_become_exact_argument_json() {
    for (schema, flags, expected) in CASES {
        let json = build_args("tool", *schema, flags.iter().copied())
            .ok()
            .map(|json| String::from_utf8(json).unwrap());
        assert_eq!(json.as_deref(), *expected, "{schema:?} {flags:?}");
    }
}

#[cfg(unix)]
#[test]
fn malformed_utf8_fails_except_as_a_boolean_value() {
    assert!(
        build_args_bytes(
            b"tool",
            Some(SCHEMA),
            [b"--repo-path".as_slice(), b"/\xff"].into_iter()
        )
        .is_err()
    );
    assert_eq!(
        build_args_bytes(
            b"tool",
            Some(SCHEMA),
            [b"--include-details".as_slice(), b"\xff"].into_iter()
        )
        .unwrap(),
        br#"{"include_details":false}"#
    );
    assert!(
        build_args_bytes(
            b"tool",
            Some(SCHEMA),
            [b"invalid\xff".as_slice()].into_iter(),
        )
        .is_err()
    );
    for flags in [[b"--k\xff".as_slice(), b"v"], [b"--k", b"\xff"]] {
        assert!(build_args_bytes(b"tool", None, flags.into_iter()).is_err());
    }
}
