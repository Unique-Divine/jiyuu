use super::same_args;
#[test]
fn repo_path_separators() {
    assert!(same_args(
        cr#"{"repo_path":"C:\\repos\\cbm"}"#,
        cr#"{"repo_path":"C:/repos/cbm"}"#
    ));
    assert!(same_args(
        cr#"{"repo_path":"C:\\repos\\cbm","mode":"full"}"#,
        cr#"{"mode":"full","repo_path":"C:/repos/cbm"}"#
    ));
    assert!(!same_args(
        cr#"{"repo_path":"C:\\repos\\cbm"}"#,
        cr#"{"repo_path":"C:/repos/cbm2"}"#
    ));
    assert!(!same_args(
        cr#"{"repo_path":"C:\\repos\\cbm"}"#,
        cr#"{"repo_path":"C:/repos/cbm/sub"}"#
    ));
    assert!(!same_args(
        cr#"{"repo_path":"C:\\repos\\cbm","mode":"incremental"}"#,
        cr#"{"repo_path":"C:/repos/cbm"}"#
    ));
}
#[test]
fn index_arguments() {
    let cases = [
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","mode":"full"}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","mode":7}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","mode":"fast"}"#,
            false,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","persistence":false}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","persistence":"yes"}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","persistence":true}"#,
            false,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","name":""}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","name":null}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","name":"n"}"#,
            false,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"_cbm_background":true,"repo_path":"/r"}"#,
            true,
        ),
        (
            cr#"{"repo_path":"/r"}"#,
            cr#"{"repo_path":"/r","doc_candidates":false}"#,
            false,
        ),
        (
            cr#"{"a":{"x":1,"y":[1,2]},"b":null}"#,
            cr#"{"b":null,"a":{"y":[1,2],"x":1}}"#,
            true,
        ),
        (cr#"{"a":[1,2]}"#, cr#"{"a":[2,1]}"#, false),
        (cr#"{"a":"\u0041"}"#, cr#"{"a":"A"}"#, true),
        (cr#"{"\u0061":1}"#, cr#"{"a":1}"#, true),
        (cr#"{"a":1}"#, cr#"{"a":1.0}"#, false),
        (cr#"{"a":1.50}"#, cr#"{"a":1.5}"#, true),
        (cr#"{"a":-0}"#, cr#"{"a":0}"#, true),
        (cr#"{"a":1}"#, cr#"{"a":true}"#, false),
        (cr#"{"a":true}"#, cr#"{"a":false}"#, false),
        (cr#"{"repo_path":5}"#, cr#"{"repo_path":5}"#, true),
        (cr#" {"a":1} "#, c"{\"a\":1}\n", true),
        (cr#"{}"#, cr#"{}"#, true),
        (cr#"[]"#, cr#"[]"#, false),
        (cr#"{"a":1"#, cr#"{"a":1"#, false),
        (cr#""#, cr#""#, false),
    ];
    for (left, right, expected) in cases {
        assert_eq!(same_args(left, right), expected, "{left:?} vs {right:?}");
        assert_eq!(same_args(right, left), expected, "{right:?} vs {left:?}");
    }
}
