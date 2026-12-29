use super::*;

#[test]
fn long_line() {
    isolated(|root| {
        fs::write(
            root.join("long.txt"),
            format!("LONG_RAW_NEEDLE_{}\n", "q".repeat(2500)),
        )
        .unwrap();
        let p = "search-long-raw-line";
        let s = Server::embedded(p, root);
        let r=inner(&s.call("search_code",json!({"pattern":"LONG_RAW_NEEDLE","project":p,"raw_limit":5,"max_output_tokens":10000,"format":"json"})));
        for field in [
            "total_grep_matches",
            "raw_match_count",
            "raw_content_truncated",
        ] {
            assert_eq!(r[field], 1);
        }
        let rows = r["raw_matches"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let text = rows[0][2].as_str().unwrap();
        assert!(text.contains("LONG_RAW_NEEDLE_"));
        assert_eq!(text.len(), 1023);
    });
}

#[test]
fn late_match() {
    isolated(|root| {
        let p = "search-late-raw";
        let needle = "LATE_RAW_NEEDLE";
        let prefix = "界".repeat(467);
        let line = format!("{prefix}{needle}{}", "s".repeat(1400));
        fs::write(root.join("late.txt"), format!("{line}\nsentinel\n")).unwrap();
        let s = Server::embedded(p, root);
        s.node(
            p,
            "Variable",
            "sentinel",
            "fixture.sentinel",
            "late.txt",
            2..=2,
        );
        let mut args = json!({"pattern":needle,"project":p,"result_limit":1,"raw_limit":1,"raw_offset":0,"directory_offset":0,"max_output_tokens":10000});
        check(
            &content(&s.call("search_code", args.clone())),
            &[
                needle,
                "content_start_byte",
                "content_returned_bytes",
                "content_total_bytes",
                "match_start_byte",
                "match_end_byte",
            ],
            &[],
        );
        args["format"] = json!("json");
        let r = inner(&s.call("search_code", args.clone()));
        assert!(r["raw_matches"]["cols"].as_array().unwrap().len() >= 11);
        let row = &r["raw_matches"]["rows"][0];
        let text = row[2].as_str().unwrap();
        let start = row[3].as_u64().unwrap() as usize;
        assert!(text.contains(needle));
        assert!(start > 0 && start <= prefix.len());
        assert!(
            text.len() <= 1023
                && start + text.len() >= prefix.len() + needle.len()
        );
        assert_eq!(row[4], text.len());
        assert_eq!(row[5], line.len());
        assert_eq!(row[6], prefix.len());
        assert_eq!(row[7], prefix.len() + needle.len());
        assert_eq!(row[8], true);
        assert!(row[9].as_u64().unwrap() > start as u64);
        assert_eq!(row[10], true);
        args["raw_content_offset"] = json!(1);
        let r = inner(&s.call("search_code", args));
        let row = &r["raw_matches"]["rows"][0];
        let text = row[2].as_str().unwrap();
        assert!(!text.contains(needle));
        assert_eq!(row[3], 3);
        assert_eq!(row[4], text.len());
        assert_eq!(row[5], line.len());
        assert_eq!(row[6], prefix.len());
        assert_eq!(row[9], 3 + text.len());
        assert_eq!(r["raw_returned"], 1);
    });
}

#[test]
fn malformed_bytes() {
    use crate::search_code_request::fixtures::preview;
    let bytes = b"HEAD\x80\xffTAIL";
    for (offset, expected) in [
        (None, "@bytes:4845414480ff5441494c"),
        (Some(4), "@bytes:80ff5441494c"),
    ] {
        let r: Value =
            serde_json::from_str(&preview(bytes, offset, true)).unwrap();
        let row = &r["raw_matches"]["rows"][0];
        let start = offset.unwrap_or_default();
        assert_eq!(row[2], expected);
        assert_eq!(row[3], start);
        assert_eq!(row[4], 10 - start);
        assert_eq!(row[5], 10);
    }
    check(
        &preview(bytes, Some(4), false),
        &["@bytes:80ff5441494c", "content_start_byte", " 4 6 10 "],
        &[],
    );
    let r: Value =
        serde_json::from_str(&preview(b"@bytes:literal", None, true)).unwrap();
    assert_eq!(r["raw_matches"]["rows"][0][2], "@utf8:@bytes:literal");
    assert!(
        preview(b"@bytes:literal", None, false).contains("@utf8:@bytes:literal")
    );
}

#[test]
fn match_locations() {
    isolated(|root| {
        let p = "search-match-locations";
        let mut text = String::new();
        for i in 1..=601 {
            text.push_str(&format!("MATCH_LOCATION_{i:03}\n"));
        }
        fs::write(root.join("many.c"), text).unwrap();
        let s = Server::embedded(p, root);
        s.node(
            p,
            "Function",
            "many_matches",
            "search_match_locations.many_matches",
            "many.c",
            1..=601,
        );
        let mut args = json!({"pattern":"MATCH_LOCATION","project":p,"max_output_tokens":10000});
        check(
            &content(&s.call("search_code", args.clone())),
            &["matches_omitted", "1;2;3;4;5;6;7;8 593"],
            &[],
        );
        args["format"] = json!("json");
        let r = inner(&s.call("search_code", args.clone()));
        assert_eq!(r["rows"].as_array().unwrap().len(), 1);
        assert_eq!(r["rows"][0][4].as_array().unwrap().len(), 8);
        assert_eq!(r["rows"][0][5], 593);
        assert_eq!(r["total_grep_matches"], 601);
        let mut expanded = args.clone();
        expanded["match_limit"] = json!(500);
        let r = inner(&s.call("search_code", expanded));
        assert_eq!(r["rows"][0][4].as_array().unwrap().len(), 500);
        assert_eq!(r["rows"][0][5], 101);
        args["context"] = json!(1);
        let r = inner(&s.call("search_code", args));
        let context = &r["rows"][0][8];
        assert!(
            context["context"]
                .as_str()
                .unwrap()
                .contains("MATCH_LOCATION_601")
        );
        assert_eq!(context["context_start"], 1);
    });
}
