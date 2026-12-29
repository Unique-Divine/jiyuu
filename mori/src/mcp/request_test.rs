use super::*;

fn parse(json: &CStr) -> Arguments<'_> {
    Arguments::parse(json).unwrap_or_else(|_| panic!("{json:?}"))
}

#[test]
fn the_first_of_two_equal_keys_wins_with_any_type() {
    let arguments = parse(cr#" {"path":5,"p\u0061th":"src","format":"json"}"#);
    assert!(arguments.string("path").is_none());
    assert_eq!(arguments.string("format").as_deref(), Some(c"json"));
    assert!(arguments.get("limit").is_none());
    assert_eq!(arguments.keys().count(), 3);
}

#[test]
fn malformed_json_differs_from_a_non_object() {
    for json in [
        c"",
        c"{",
        c"{} x",
        c"{'a':1}",
        cr#"{"a":[{"b":"\ud800"}]}"#,
        c"{\"a\":[-1e999]}",
    ] {
        assert!(
            matches!(Arguments::parse(json), Err(Malformed::Json)),
            "{json:?}"
        );
    }
    for json in [c"[]", c" null", c"5", c"\"{\""] {
        assert!(
            matches!(Arguments::parse(json), Err(Malformed::NotAnObject)),
            "{json:?}"
        );
    }
}

#[test]
fn values_read_as_the_c_getters_read_them() {
    let arguments = parse(
        cr#"{"nul":"a\u0000b","big":18446744073709551615,"zero":-0,
            "real":1.0,"exp":1e3,"huge":18446744073709551616,"yes":true,"no":0}"#,
    );
    let integer = |key| arguments.get(key).and_then(super::integer);
    assert_eq!(arguments.string("nul").as_deref(), Some(c"a"));
    assert_eq!(integer("big"), Some(-1));
    assert_eq!(integer("zero"), Some(0));
    for key in ["real", "exp", "huge", "nul"] {
        assert_eq!(integer(key), None, "{key}");
    }
    assert_eq!(arguments.get("yes").and_then(boolean), Some(true));
    assert_eq!(arguments.get("no").and_then(boolean), None);
}

#[test]
fn nested_arguments_fit_the_stack_of_a_request_thread() {
    let depth = 100_000;
    let json = format!(
        r#"{{"a":{}1.5e3,"\ud83d\ude00"{},"b":"c"}}"#,
        "[".repeat(depth),
        "]".repeat(depth)
    );
    let json = CString::new(json).unwrap();
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            assert_eq!(parse(&json).string("b").as_deref(), Some(c"c"));
        })
        .unwrap()
        .join()
        .unwrap();
}
