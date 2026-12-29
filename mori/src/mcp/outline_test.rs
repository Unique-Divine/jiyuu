use super::*;
use crate::store_doc_candidates_ffi::Row;
unsafe extern "C" {
    pub(super) fn cbm_store_doc_candidates_replace(
        s: Handle,
        project: Text,
        rows: *const Row,
        count: i32,
    ) -> i32;
}
const TOOL: &str = "get_file_outline";
#[test]
fn filtered_page() {
    isolated(|root| {
        let project = "outline-project";
        let s = Server::embedded(project, root);
        for (label, name, qn, file, start, end) in [
            (
                "Module",
                "main",
                "outline-project.main",
                "src/main.c",
                1,
                80,
            ),
            (
                "Function",
                "alpha",
                "outline-project.src.main.alpha",
                "src/main.c",
                10,
                14,
            ),
            (
                "Class",
                "IgnoredClass",
                "outline-project.src.main.IgnoredClass",
                "src/main.c",
                15,
                40,
            ),
            (
                "Method",
                "omega",
                "outline-project.src.main.omega",
                "src/main.c",
                30,
                33,
            ),
            (
                "Function",
                "other",
                "outline-project.src.other.other",
                "src/other.c",
                1,
                2,
            ),
        ] {
            s.node(project, label, name, qn, file, start..=end);
        }
        let response=s.call(TOOL,json!({"project":project,"file_path":"src/main.c","labels":["Function","Method"],"limit":1}));
        check(
            &response,
            &[
                "(cols: name label lines qn)",
                "alpha",
                "total: 2",
                "has_more: true",
            ],
            &["omega", "IgnoredClass", "unknown tool"],
        );
    });
}

#[test]
fn document_candidates() {
    isolated(|root| {
        let project = "doc-outline";
        let s = Server::embedded(project, root);
        let file = "pkg/mail/parse.py";
        for (label, qn, path, start) in [
            ("File", "doc-outline.pkg.mail.parse.__file__", file, 0),
            ("Function", "doc-outline.pkg.mail.parse.parse_mail", file, 3),
            ("Folder", "doc-outline.pkg.mail", "pkg/mail", 0),
            (
                "Section",
                "doc-outline.pkg.mail.README.Mail",
                "pkg/mail/README.md",
                1,
            ),
            (
                "Section",
                "doc-outline.docs.parsing.Parsing",
                "docs/parsing.md",
                5,
            ),
        ] {
            s.node(project, label, qn, qn, path, start..=start + 2);
        }
        let parsing = c"doc-outline.docs.parsing.Parsing".as_ptr();
        let rows=[
 Row{section:parsing,target:c"doc-outline.pkg.mail.parse.__file__".as_ptr(),rank:1,score:0.41,p:0.5,evidence:cr#"{"shared_terms":4,"name_tokens":0,"kind":"file","position":"global"}"#.as_ptr()},
 Row{section:c"doc-outline.pkg.mail.README.Mail".as_ptr(),target:c"doc-outline.pkg.mail".as_ptr(),rank:1,score:0.0,p:0.8,evidence:cr#"{"shared_terms":0,"name_tokens":0,"kind":"folder","position":"local"}"#.as_ptr()},
 Row{section:parsing,target:c"doc-outline.pkg.mail.parse.parse_mail".as_ptr(),rank:1,score:0.5,p:0.9,evidence:cr#"{"shared_terms":5,"name_tokens":1,"kind":"function","position":"global"}"#.as_ptr()}];
        // SAFETY: the rows reference static strings and are copied during the call.
        assert_eq!(
            unsafe {
                cbm_store_doc_candidates_replace(
                    s.store(),
                    c"doc-outline".as_ptr(),
                    rows.as_ptr(),
                    3,
                )
            },
            0
        );
        let data = inner(&s.call(
            TOOL,
            json!({"project":project,"file_path":file,"format":"json"}),
        ));
        let candidates = data["possibly_described_in"].as_array().unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0]["section"], "doc-outline.pkg.mail.README.Mail");
        assert_eq!(candidates[0]["kind"], "folder");
        assert_eq!(candidates[1]["kind"], "file");
        assert_eq!(candidates[1]["file_path"], "docs/parsing.md");
        assert!(data.get("candidates_note").is_some());
        let tree = s.call(TOOL, json!({"project":project,"file_path":file}));
        check(
            &tree,
            &[
                "possibly_described_in",
                "doc-outline.pkg.mail.README.Mail",
                "folder",
            ],
            &[],
        );
        let page =
            s.call(TOOL, json!({"project":project,"file_path":file,"offset":1}));
        assert!(!page.contains("possibly_described_in"));
    });
}
#[test]
fn controls() {
    isolated(|root| {
        let project = "outline-controls";
        let s = Server::embedded(project, root);
        s.node(
            project,
            "Function",
            "bounded",
            "outline-controls.src.main.bounded",
            "src/main.c",
            7..=9,
        );
        error(
            &s.call(TOOL, json!({"project":project,"file_path":"../outside.c"})),
            "repository-relative",
        );
        error(
            &s.call(
                TOOL,
                json!({"project":project,"file_path":"src/main.c","limit":201}),
            ),
            "between 1 and 200",
        );
        let data = inner(&s.call(
            TOOL,
            json!({"project":project,"file_path":"src/main.c","format":"json"}),
        ));
        assert!(data["cols"].is_array() && data["rows"].is_array());
        assert_eq!(data["total"], 1);
        let args = json!({"project":project,"file_path":"src/main.c"});
        // SAFETY: the fixture owns the server during this entire request scope.
        unsafe {
            assert!(cbm_mcp_server_request_scope_begin(s.0));
            assert!(cbm_mcp_server_cancel_active(s.0));
            let response = s.call(TOOL, args.clone());
            cbm_mcp_server_request_scope_end(s.0);
            error(&response, "cancelled for this request");
        }
        check(&s.call(TOOL, args), &["bounded"], &["cancelled"]);
    });
}
