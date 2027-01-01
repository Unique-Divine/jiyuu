use super::*;

fn search(s: &Server, id: u32, args: Value) -> String {
    content(&s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search_code","arguments":args}}).to_string()))
}

fn cell(text: &str, column: &str) -> String {
    let r: Value = serde_json::from_str(text).unwrap();
    let i = r["cols"]
        .as_array()
        .unwrap()
        .iter()
        .position(|name| name == column)
        .unwrap();
    r["rows"][0][i][column].as_str().unwrap().into()
}

#[test]
fn full_source() {
    isolated(|cache| {
        let root = cache.join("project");
        fs::create_dir_all(root.join("design")).unwrap();
        let source = "# accounting-design\nРусский текст: бухгалтерский учет.\n";
        fs::write(root.join("design/design.md"), source).unwrap();
        let p = "utf8-search";
        let s = Server::embedded(p, &root);
        s.node(
            p,
            "Section",
            "accounting-design",
            "utf8-search.design.accounting-design",
            "design/design.md",
            1..=2,
        );
        let text = search(
            &s,
            97,
            json!({"project":p,"pattern":"accounting-design","file_pattern":"*.md","path_filter":"^design/","mode":"full","format":"json","limit":5}),
        );
        assert_eq!(cell(&text, "source"), source);
    });
}

#[test]
fn raw_text() {
    snippet(|s, root| {
        fs::write(root.join("raw.md"), "header\nraw-Русский content\n").unwrap();
        s.node(
            "test-project",
            "Section",
            "raw",
            "test-project.raw",
            "raw.md",
            1..=1,
        );
        let text = search(
            s,
            98,
            json!({"project":"test-project","pattern":"raw-","file_pattern":"*.md","format":"json","limit":5}),
        );
        let r: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(r["raw_matches"]["rows"][0][2], "raw-Русский content");
    });
}

#[test]
fn context_text() {
    snippet(|s, root| {
        let source = "before-до\ncontext-needle\nпосле-после\n";
        fs::write(root.join("context.md"), source).unwrap();
        s.node(
            "test-project",
            "Section",
            "context",
            "test-project.context",
            "context.md",
            1..=3,
        );
        let text = search(
            s,
            99,
            json!({"project":"test-project","pattern":"context-needle","format":"json","context":1,"limit":5}),
        );
        assert_eq!(cell(&text, "context"), source);
    });
}

#[test]
fn malformed_source() {
    snippet(|s, root| {
        fs::write(root.join("invalid.md"), b"invalid-needle\ncontext \xff\n")
            .unwrap();
        s.node(
            "test-project",
            "Section",
            "invalid",
            "test-project.invalid",
            "invalid.md",
            1..=2,
        );
        let text = search(
            s,
            100,
            json!({"project":"test-project","pattern":"invalid-needle","mode":"full","format":"json","limit":5}),
        );
        assert_eq!(cell(&text, "source"), "invalid-needle\ncontext ÿ\n");
    });
}

fn scoped(dir: &str, p: &str, id: u32) {
    isolated(|cache| {
        let root = cache.join(dir);
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("main.go"),
            "package main\n\nfunc HandleRequest() error {\n\treturn nil\n}\n",
        )
        .unwrap();
        let s = Server::embedded(p, &root);
        s.node(
            p,
            "Function",
            "HandleRequest",
            &format!("{p}.main.HandleRequest"),
            "main.go",
            3..=5,
        );
        let text =
            search(&s, id, json!({"pattern":"HandleRequest","project":p}));
        let matches = if let Ok(r) = serde_json::from_str::<Value>(&text) {
            r["total_grep_matches"].as_u64().unwrap()
        } else {
            text.split_once("total_grep_matches: ")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };
        assert!(matches > 0);
    });
}

#[test]
fn spaces() {
    scoped("my project", "space-search", 94);
}

#[test]
fn cjk_root() {
    scoped("中文项目", "cjk-search", 903);
}
