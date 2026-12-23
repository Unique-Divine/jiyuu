use super::*;

fn seeds(json: &CStr) -> Result<SeedRequest, CString> {
    SeedRequest::parse(&Arguments::parse(json).ok().unwrap())
}

fn walk(json: &CStr, direction: &CStr) -> Result<Option<Walk>, CString> {
    let known = || Some(vec![c"CALLS".to_owned(), c"USAGE".to_owned()]);
    let arguments = Arguments::parse(json).ok().unwrap();
    Walk::parse(&arguments, direction, known)
}

#[test]
fn seed_numbers_are_unsigned_integers() {
    for (json, limit) in [
        (c"{}", 50),
        (c"{\"seed_limit\":null}", 50),
        (c"{\"seed_limit\":0}", 0),
        (c"{\"seed_limit\":1000}", 1000),
    ] {
        assert_eq!(seeds(json).ok().unwrap().page.limit, limit);
    }
    for value in ["1001", "-0", "1.0", "\"1\"", "18446744073709551616"] {
        let json = format!("{{\"seed_limit\":{value}}}");
        let error = seeds(&CString::new(json).unwrap()).err().unwrap();
        assert_eq!(
            error.as_c_str(),
            c"seed_limit must be an integer from 0 to 1000"
        );
    }
}

#[test]
fn a_request_without_walk_arguments_keeps_the_default_traversal() {
    let json = c"{\"edge_types\":null,\"fixpoint\":false}";
    assert!(walk(json, c"both").unwrap().is_none());
    let walk = walk(c"{\"via\":true}", c"inbound").unwrap().unwrap();
    assert_eq!(walk.types, [c"CALLS".to_owned()]);
}

#[test]
fn an_unknown_edge_type_is_answered_with_the_known_ones() {
    let error = walk(c"{\"edge_types\":[\"CALL\"]}", c"inbound");
    assert_eq!(
        error.err().unwrap().as_c_str(),
        c"unknown edge type \"CALL\" — this index has: CALLS, USAGE"
    );
}
