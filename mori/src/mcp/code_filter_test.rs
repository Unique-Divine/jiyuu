use super::*;

pub(super) const PROJECT: &str = "prefilter-search";
const LARGE: &str = "((((a){14}){14}){14}){14}";

pub(super) fn fixture(root: &Path) -> Server {
    let s = Server::embedded(PROJECT, root);
    for (dir, file, package) in [
        ("src", "handler.go", "main"),
        ("vendor", "other.go", "vendored"),
    ] {
        fs::create_dir(root.join(dir)).unwrap();
        let path = format!("{dir}/{file}");
        fs::write(root.join(&path),format!("package {package}\n\nfunc HandleRequest() error {{\n\treturn nil\n}}\n")).unwrap();
        s.node(
            PROJECT,
            "Function",
            "HandleRequest",
            &format!("{PROJECT}.{package}.HandleRequest"),
            &path,
            3..=5,
        );
    }
    s
}

fn rpc(s: &Server, id: u32, args: Value) -> String {
    s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search_code","arguments":args}}).to_string())
}

fn filtered(s: &Server, id: u32, filter: &str) -> String {
    rpc(
        s,
        id,
        json!({"pattern":"HandleRequest","project":PROJECT,"path_filter":filter}),
    )
}

fn count(text: &str, key: &str) -> u64 {
    if let Ok(r) = serde_json::from_str::<Value>(text) {
        return r[key].as_u64().unwrap();
    }
    text.split_once(&format!("{key}: "))
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn keeps_matches() {
    isolated(|root| {
        let r = filtered(&fixture(root), 95, "^src/");
        success(&r);
        let text = content(&r);
        check(&text, &["src/handler.go"], &["vendor/other.go"]);
        assert_eq!(count(&text, "total_grep_matches"), 1);
    });
}

#[test]
fn long_record() {
    isolated(|root| {
        let mut big = String::from("var CFG=({");
        for i in 0..260 {
            big.push_str(&format!("k{i}:\"v{i}\","));
        }
        big.push_str("NEEDLEmarker:1});\n");
        fs::write(root.join("big.js"), big).unwrap();
        fs::write(root.join("normal.js"), "const NEEDLEmarker = 42;\n").unwrap();
        let p = "longline-search";
        let s = Server::embedded(p, root);
        let text =
            content(&rpc(&s, 96, json!({"pattern":"NEEDLEmarker","project":p})));
        assert_eq!(count(&text, "total_grep_matches"), 2);
        assert!(!text.contains("\"line\":0"));
    });
}

#[test]
fn empty_filter() {
    isolated(|root| {
        let r = filtered(&fixture(root), 96, "^no_such_dir/");
        success(&r);
        let text = content(&r);
        assert_eq!(count(&text, "total_grep_matches"), 0);
        assert_eq!(count(&text, "total_results"), 0);
        check(&text, &[], &["handler.go", "other.go"]);
    });
}

#[test]
fn oversized_filter() {
    isolated(|root| {
        let s = fixture(root);
        for (r, field) in [
            (filtered(&s, 97, LARGE), "path_filter"),
            (
                rpc(
                    &s,
                    98,
                    json!({"pattern":LARGE,"regex":true,"project":PROJECT}),
                ),
                "regex=true",
            ),
        ] {
            error(&r, "too large to compile");
            assert!(r.contains(field));
        }
        let r = filtered(&s, 99, "^src/");
        success(&r);
        assert!(content(&r).contains("src/handler.go"));
    });
}

#[test]
fn oversized_name() {
    isolated(|root| {
        let s = fixture(root);
        let search = |name: &str| {
            s.call(
                "search_graph",
                json!({"project":PROJECT,"name_pattern":name}),
            )
        };
        error(&search(LARGE), "too large to compile");
        let r = search("^HandleRequest$");
        success(&r);
        assert!(r.contains("HandleRequest"));
    });
}
