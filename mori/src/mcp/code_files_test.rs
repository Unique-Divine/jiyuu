use super::*;

#[cfg(unix)]
fn links(indexed: bool) {
    use std::os::unix::fs::symlink;
    isolated(|root| {
        let outside = TempDir::new();
        fs::create_dir(root.join("inner")).unwrap();
        fs::create_dir(outside.0.join("dir")).unwrap();
        for (file, label, n) in [
            (root.join("main.c"), "INSIDE", 1),
            (root.join("inner/same.c"), "INNER", 4),
            (outside.0.join("far.c"), "FAR_FILE", 2),
            (outside.0.join("dir/deep.c"), "FAR_DIR", 3),
            (outside.0.join("dir/sym.c"), "FAR_SYM", 5),
        ] {
            fs::write(file, format!("int ROOTCHECK_NEEDLE_{label} = {n};\n"))
                .unwrap();
        }
        symlink("inner", root.join("alias")).unwrap();
        symlink("inner/same.c", root.join("mirror.c")).unwrap();
        symlink(outside.0.join("far.c"), root.join("link.c")).unwrap();
        symlink(outside.0.join("dir"), root.join("lib")).unwrap();
        let p = "search-root";
        let cmd = c(&format!(
            "grep -Hn -F ROOTCHECK_NEEDLE -- '{0}/main.c' '{0}/mirror.c' '{0}/link.c' '{0}/lib/deep.c' '{0}/lib/sym.c' '{0}/alias/same.c'",
            root.display()
        ));
        let s = Server::embedded(p, root);
        let mut modes = vec![
            json!({}),
            json!({"format":"json"}),
            json!({"mode":"full"}),
            json!({"mode":"files"}),
        ];
        if indexed {
            for file in [
                "main.c",
                "alias/same.c",
                "mirror.c",
                "link.c",
                "lib/deep.c",
                "lib/sym.c",
            ] {
                s.node(
                    p,
                    "File",
                    file.rsplit('/').next().unwrap(),
                    &format!("{p}.{file}"),
                    file,
                    0..=0,
                );
            }
            s.node(
                p,
                "Variable",
                "INSIDE_SYMBOL",
                "search-root.INSIDE_SYMBOL",
                "main.c",
                1..=1,
            );
            s.node(
                p,
                "Variable",
                "FAR_DIR_SYMBOL",
                "search-root.lib.FAR_DIR_SYMBOL",
                "lib/sym.c",
                1..=1,
            );
            modes.extend([
                json!({"mode":"full","format":"json"}),
                json!({"context":2}),
                json!({"regex":true,"pattern":"ROOTCHECK_NEEDLE_[A-Z]+"}),
            ]);
        } else {
            // SAFETY: the command outlives this server.
            unsafe {
                super::code_scope_test::cbm_mcp_server_set_search_scan_command_for_test(s.0,cmd.as_ptr())
            };
        }
        for mut args in modes {
            args["project"] = json!(p);
            if args.get("pattern").is_none() {
                args["pattern"] = json!("ROOTCHECK_NEEDLE");
            }
            if !indexed {
                args["raw_limit"] = json!(10);
            }
            let reply = s.call("search_code", args.clone());
            success(&reply);
            let text = content(&reply);
            check(
                &text,
                &["main.c", "alias/same.c"],
                &[
                    "ROOTCHECK_NEEDLE_FAR",
                    "FAR_DIR_SYMBOL",
                    "deep.c",
                    "sym.c",
                    "link.c",
                ],
            );
            assert_eq!(text.contains("mirror.c"), !indexed);
            if args["format"] == "json" && args.get("mode").is_none() {
                assert_eq!(
                    inner(&s.call("search_code", args))["total_grep_matches"],
                    if indexed { 2 } else { 3 }
                );
            }
        }
    });
}

#[cfg(unix)]
#[test]
fn indexed_links() {
    links(true);
}

#[cfg(unix)]
#[test]
fn walker_links() {
    links(false);
}

struct Files<'a>(&'a Path);
impl Files<'_> {
    fn list(&self, files: &[&str]) {
        let mut list = Vec::new();
        for name in files {
            list.extend_from_slice(
                self.0.join(name).to_str().unwrap().as_bytes(),
            );
            list.push(if cfg!(windows) { b'\n' } else { 0 });
        }
        fs::write(self.0.join("list"), list).unwrap();
    }
    fn scan(
        &self,
        server: Handle,
        pattern: &str,
        regex: bool,
        limit: usize,
        deadline: u64,
    ) -> i32 {
        // SAFETY: the paths and pattern live through the call. Server is null or owned by this test.
        unsafe {
            crate::search_code_request::scan_for_test(
                server,
                path(&self.0.join("list")).as_ptr(),
                c(pattern).as_ptr(),
                regex,
                path(&self.0.join("out")).as_ptr(),
                limit,
                deadline,
            )
        }
    }
    fn expect(&self, pattern: &str, regex: bool, rows: &[(&str, usize, &str)]) {
        assert_eq!(self.scan(null_mut(), pattern, regex, 0, u64::MAX), 0);
        let sep = if cfg!(windows) { '\t' } else { ':' };
        let mut expected = String::new();
        for (file, line, text) in rows {
            expected.push_str(&format!(
                "{}{sep}{line}{sep}{text}\n",
                self.0.join(file).display()
            ));
        }
        assert_eq!(fs::read_to_string(self.0.join("out")).unwrap(), expected);
    }
}

#[test]
fn records() {
    isolated(|root| {
        let f = Files(root);
        let a = "a.txt";
        let b = "b.txt";
        fs::write(root.join(a), "alpha\nbeta gamma\n\nalpha beta\nlast alpha")
            .unwrap();
        fs::write(root.join(b), "nothing\nalpha\n").unwrap();
        f.list(&[a, b]);
        let hits = [
            (a, 1, "alpha"),
            (a, 4, "alpha beta"),
            (a, 5, "last alpha"),
            (b, 2, "alpha"),
        ];
        f.expect("alpha", false, &hits);
        f.expect("gamma\nbeta", false, &[(a, 2, "beta gamma"), hits[1]]);
        f.expect(
            "",
            false,
            &[
                hits[0],
                (a, 2, "beta gamma"),
                (a, 3, ""),
                hits[1],
                hits[2],
                (b, 1, "nothing"),
                hits[3],
            ],
        );
        f.expect("^(alpha|last)", true, &hits);
        f.expect("zzqqxx", false, &[]);
    });
}

#[test]
fn binary_crlf() {
    isolated(|root| {
        let f = Files(root);
        fs::write(root.join("bin.dat"), b"alpha\n\0alpha\n").unwrap();
        let mut late = b"xxxxxxxxx\n".repeat(4000);
        late.extend_from_slice(b"alpha one\nalpha two\0\nalpha three\n");
        fs::write(root.join("late.txt"), late).unwrap();
        fs::write(root.join("crlf.txt"), "alpha\r\nbeta\r\n").unwrap();
        f.list(&["bin.dat", "late.txt", "crlf.txt"]);
        f.expect(
            "alpha",
            false,
            &[("late.txt", 4001, "alpha one"), ("crlf.txt", 1, "alpha\r")],
        );
        f.expect(
            "^beta$",
            true,
            if cfg!(windows) {
                &[("crlf.txt", 2, "beta\r")]
            } else {
                &[]
            },
        );
    });
}

#[test]
fn scan_causes() {
    isolated(|root| {
        let f = Files(root);
        fs::write(root.join("a.txt"), "alpha\nalpha\nalpha\n").unwrap();
        f.list(&["a.txt"]);
        assert_eq!(f.scan(null_mut(), "alpha", false, 8, u64::MAX), 3);
        assert_eq!(f.scan(null_mut(), "(", true, 0, u64::MAX), 1);
        assert_eq!(f.scan(null_mut(), "alpha", false, 0, 0), 4);
        let s = Server::new();
        // SAFETY: the server owns the request scope through the cancelled scan.
        unsafe {
            assert!(cbm_mcp_server_request_scope_begin(s.0));
            assert!(cbm_mcp_server_cancel_active(s.0));
            assert_eq!(f.scan(s.0, "alpha", false, 0, 0), 5);
            cbm_mcp_server_request_scope_end(s.0);
        }
        f.list(&["a.txt", "missing.txt"]);
        assert_eq!(f.scan(null_mut(), "alpha", false, 0, u64::MAX), 1);
    });
}
