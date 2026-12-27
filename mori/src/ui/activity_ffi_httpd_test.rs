use super::*;
use crate::settings::test_dir::TestDir;
unsafe extern "C" {
    fn cbm_free(class: i32, p: *mut c_void);
    fn cbm_mem_class_live_blocks(class: i32) -> usize;
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
}
unsafe extern "C" fn interrupt(
    _: u32,
    db: *mut c_void,
    stmt: *mut c_void,
    _: *mut c_void,
) -> i32 {
    // SAFETY: A statement trace supplies the executing statement and our borrowed SQLite handle.
    unsafe {
        let p = ffi::sqlite3_sql(stmt.cast());
        if !p.is_null() {
            let sql = CStr::from_ptr(p).to_string_lossy();
            if sql.contains("SELECT id,ts,level,source,message")
                || sql.contains("SELECT id,payload FROM agent_events")
            {
                ffi::sqlite3_interrupt(db.cast());
            }
        }
    }
    0
}
unsafe fn text<'a>(p: *const c_char) -> &'a str {
    assert!(!p.is_null());
    // SAFETY: The caller retains the activity response through the assertion.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap()
}
#[test]
fn activity_reply_memory_core_ownership() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        crate::store_fixture::isolated_store_test(|| {
            let db = cbm_activity_open(c":memory:".as_ptr());
            assert!(!db.is_null());
            let before_blocks = cbm_mem_class_live_blocks(0);
            let before_bytes = cbm_mem_class_live_bytes(0);
            let mut reply = cbm_activity_logs(db, -1, 10, 0);
            assert!(!reply.is_null());
            assert_eq!(cbm_mem_class_live_blocks(0), before_blocks + 1);
            cbm_free(0, reply.cast());
            reply = ptr::null_mut();
            assert_eq!(cbm_activity_ingest(db, c"{".as_ptr(), &mut reply), 400);
            assert!(reply.is_null());
            assert_eq!(cbm_mem_class_live_blocks(0), before_blocks);
            reply = ptr::null_mut();
            assert_eq!(
                cbm_activity_ingest(
                    db,
                    c"{\"project\":\"memory-test\",\"events\":[]}".as_ptr(),
                    &mut reply
                ),
                200
            );
            assert!(!reply.is_null());
            assert_eq!(cbm_mem_class_live_blocks(0), before_blocks + 1);
            cbm_free(0, reply.cast());
            reply = cbm_activity_agents(db, c"memory-test".as_ptr(), 0, 10);
            assert!(!reply.is_null());
            assert_eq!(cbm_mem_class_live_blocks(0), before_blocks + 1);
            cbm_free(0, reply.cast());
            assert_eq!(cbm_mem_class_live_blocks(0), before_blocks);
            assert_eq!(cbm_mem_class_live_bytes(0), before_bytes);
            ffi::sqlite3_close(db);
        });
    }
}
#[test]
fn activity_preserves_severity_and_reports_interrupted_reads() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let db = cbm_activity_open(c":memory:".as_ptr());
        assert!(!db.is_null());
        assert!(cbm_activity_log( db, c"{\"level\":\"info\",\"msg\":\"read.file\",\"path\":\"notes/level=error.md\"}".as_ptr()));
        assert!(cbm_activity_log(
            db,
            c"level=info msg=read.file path=notes/level=error.md".as_ptr()
        ));
        let json = cbm_activity_logs(db, -1, 10, 2);
        assert!(!json.is_null());
        assert!(text(json).contains("\"total\":0"));
        cbm_free(0, json.cast());
        assert_eq!(ffi::sqlite3_trace_v2(db, 1, Some(interrupt), db.cast()), 0);
        assert!(cbm_activity_logs(db, -1, 10, 0).is_null());
        assert!(cbm_activity_agents(db, c"test".as_ptr(), 0, 10).is_null());
        ffi::sqlite3_trace_v2(db, 0, None, ptr::null_mut());
        ffi::sqlite3_close(db);
    }
}
#[test]
fn activity_pruned_start_events_do_not_resurrect_on_retry() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let db = cbm_activity_open(c":memory:".as_ptr());
        assert!(!db.is_null());
        let batch = c"{\"project\":\"fixture-a\",\"events\":[{\"run\":\"r1\",\"agent\":\"fixture\",\"tool\":\"Read\",\"seq\":1,\"ts\":1000,\"phase\":\"start\"}]}".as_ptr();
        let mut reply = ptr::null_mut();
        assert_eq!(cbm_activity_ingest(db, batch, &mut reply), 200);
        cbm_free(0, reply.cast());
        assert_eq!(ffi::sqlite3_exec(db,c"WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<10001) INSERT INTO agent_events(project,run,seq,payload) SELECT 'fixture-b','filler',v,'{}' FROM n".as_ptr(),None,ptr::null_mut(),ptr::null_mut()),0);
        assert_eq!(
            cbm_activity_ingest(
                db,
                c"{\"project\":\"fixture-b\",\"events\":[]}".as_ptr(),
                &mut reply
            ),
            200
        );
        cbm_free(0, reply.cast());
        assert_eq!(cbm_activity_ingest(db, batch, &mut reply), 200);
        assert!(text(reply).contains("\"accepted\":0"));
        assert!(text(reply).contains("\"duplicates\":1"));
        cbm_free(0, reply.cast());
        reply = cbm_activity_agents(db, c"fixture-a".as_ptr(), 0, 10);
        assert!(text(reply).contains("\"events\":[]"));
        assert!(text(reply).contains("\"truncated\":true"));
        cbm_free(0, reply.cast());
        ffi::sqlite3_close(db);
    }
}
#[test]
fn activity_migration_preserves_v1_logs_and_rejects_future_schema() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let dir = TestDir::new("activity");
        let path =
            CString::new(dir.path().join("activity.db").to_str().unwrap())
                .unwrap();
        let path = path.as_ptr();
        let mut db = ptr::null_mut();
        assert_eq!(ffi::sqlite3_open(path, &mut db), 0);
        assert_eq!(ffi::sqlite3_exec(db,c"CREATE TABLE daemon_logs(id INTEGER PRIMARY KEY AUTOINCREMENT,ts TEXT NOT NULL,level INTEGER NOT NULL,source TEXT NOT NULL,message TEXT NOT NULL);INSERT INTO daemon_logs(ts,level,source,message) VALUES('2026-09-09T00:00:00Z',3,'migration fixture','preserved failure');PRAGMA user_version=1".as_ptr(),None,ptr::null_mut(),ptr::null_mut()),0);
        ffi::sqlite3_close(db);
        db = cbm_activity_open(path);
        assert!(!db.is_null());
        let mut json = cbm_activity_logs(db, -1, 10, 2);
        assert!(!json.is_null());
        assert!(text(json).contains("preserved failure"));
        assert!(text(json).contains("\"total\":1"));
        cbm_free(0, json.cast());
        let ui = c"{\"session\":\"migration-fixture\",\"seq\":1,\"level\":\"error\",\"source\":\"frontend\",\"message\":\"retry-safe\"}".as_ptr();
        assert!(cbm_activity_log(db, ui));
        assert!(cbm_activity_log(db, ui));
        json = cbm_activity_logs(db, -1, 10, 2);
        assert!(text(json).contains("\"total\":2"));
        cbm_free(0, json.cast());
        assert_eq!(
            ffi::sqlite3_exec(
                db,
                c"PRAGMA user_version=99".as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut()
            ),
            0
        );
        ffi::sqlite3_close(db);
        assert!(cbm_activity_open(path).is_null());
    }
}
#[test]
fn activity_log_project_scope_preserves_unknown_v2_history_and_filters_before_limit()
 {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let dir = TestDir::new("activity");
        let path =
            CString::new(dir.path().join("activity.db").to_str().unwrap())
                .unwrap();
        let path = path.as_ptr();
        let mut db = ptr::null_mut();
        assert_eq!(ffi::sqlite3_open(path, &mut db), 0);
        assert_eq!(ffi::sqlite3_exec(db,c"CREATE TABLE daemon_logs(id INTEGER PRIMARY KEY AUTOINCREMENT,ts TEXT NOT NULL,level INTEGER NOT NULL,source TEXT NOT NULL,message TEXT NOT NULL,event_key TEXT);INSERT INTO daemon_logs VALUES(1,'2026-09-09',3,'old-worker','legacy project=fixture-a path=repo-a/broken.c',NULL);PRAGMA user_version=2".as_ptr(),None,ptr::null_mut(),ptr::null_mut()),0);
        ffi::sqlite3_close(db);
        db = cbm_activity_open(path);
        assert!(!db.is_null());
        assert!(cbm_activity_log(db, c"{\"level\":\"error\",\"source\":\"fixture\",\"project\":\"fixture-a\",\"message\":\"first-a\"}".as_ptr()));
        assert!(cbm_activity_log(
            db,
            c"level=error msg=index.worker project=fixture-a record=last-a"
                .as_ptr()
        ));
        assert!(cbm_activity_log( db, c"{\"level\":\"error\",\"source\":\"unknown\",\"message\":\" project=fixture-a \",\"page\":\"/?project=fixture-a\"}".as_ptr()));
        assert!(cbm_activity_log(
            db,
            c"level=error msg=unknown record=project=fixture-a".as_ptr()
        ));
        assert_eq!(ffi::sqlite3_exec(db,c"WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<600) INSERT INTO daemon_logs(ts,level,source,message,project) SELECT '2026-09-09',3,'fixture-b','unrelated flood','fixture-b' FROM n".as_ptr(),None,ptr::null_mut(),ptr::null_mut()),0);
        let mut page =
            cbm_activity_logs_scoped(db, -1, 1, 2, c"fixture-a".as_ptr(), false);
        assert!(!page.is_null());
        assert!(text(page).contains("last-a"));
        assert!(text(page).contains("\"total\":2"));
        assert!(text(page).contains("\"scope\":\"project\""));
        assert!(!text(page).contains("unrelated flood"));
        assert!(!text(page).contains("legacy"));
        cbm_free(0, page.cast());
        page =
            cbm_activity_logs_scoped(db, 0, 1, 2, c"fixture-a".as_ptr(), false);
        assert!(text(page).contains("first-a"));
        assert!(text(page).contains("\"cursor\":2"));
        assert!(text(page).contains("\"has_more\":true"));
        cbm_free(0, page.cast());
        ffi::sqlite3_close(db);
        db = cbm_activity_open(path);
        assert!(!db.is_null());
        page =
            cbm_activity_logs_scoped(db, 2, 1, 2, c"fixture-a".as_ptr(), false);
        assert!(text(page).contains("last-a"));
        assert!(text(page).contains("\"cursor\":3"));
        assert!(text(page).contains("\"has_more\":false"));
        cbm_free(0, page.cast());
        page = cbm_activity_logs_scoped(db, -1, 10, 2, ptr::null_mut(), true);
        assert!(text(page).contains("legacy project=fixture-a"));
        assert!(text(page).contains("\"total\":3"));
        assert!(text(page).contains("\"project\":null"));
        assert!(text(page).contains("\"scope\":\"unattributed\""));
        cbm_free(0, page.cast());
        page = cbm_activity_logs(db, -1, 1, 2);
        assert!(text(page).contains("\"total\":605"));
        assert!(text(page).contains("\"scope\":\"daemon\""));
        cbm_free(0, page.cast());
        ffi::sqlite3_close(db);
    }
}
#[test]
fn activity_log_search_and_severity_apply_before_limit_and_survive_reopen() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let dir = TestDir::new("activity");
        let path =
            CString::new(dir.path().join("activity.db").to_str().unwrap())
                .unwrap();
        let path = path.as_ptr();
        let mut db = cbm_activity_open(path);
        assert!(!db.is_null());
        assert_eq!(ffi::sqlite3_exec(db,c"WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<49) INSERT INTO daemon_logs(ts,level,source,message,project) SELECT '2026-09-09',3,'parser','src/10%_broken.c','fixture-a' FROM n;WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<600) INSERT INTO daemon_logs(ts,level,source,message,project) SELECT '2026-09-09',1,'http','routine','fixture-a' FROM n".as_ptr(),None,ptr::null_mut(),ptr::null_mut()),0);
        let mut json = cbm_activity_logs(db, -1, 200, 0);
        assert!(!json.is_null());
        assert!(!text(json).contains("10%_broken"));
        cbm_free(0, json.cast());
        json = cbm_activity_logs_filtered(
            db,
            -1,
            200,
            3,
            c"fixture-a".as_ptr(),
            false,
            c"10%_".as_ptr(),
        );
        assert!(!json.is_null());
        assert!(text(json).contains("\"total\":49"));
        assert!(text(json).contains("\"query\":\"10%_\""));
        assert!(text(json).contains("10%_broken.c"));
        assert!(!text(json).contains("routine"));
        cbm_free(0, json.cast());
        ffi::sqlite3_close(db);
        db = cbm_activity_open(path);
        assert!(!db.is_null());
        json = cbm_activity_logs_filtered(
            db,
            0,
            1,
            3,
            c"fixture-a".as_ptr(),
            false,
            c"BROKEN".as_ptr(),
        );
        assert!(!json.is_null());
        assert!(text(json).contains("\"cursor\":1"));
        assert!(text(json).contains("\"has_more\":true"));
        assert!(text(json).contains("\"total\":49"));
        cbm_free(0, json.cast());
        json = cbm_activity_logs_filtered(
            db,
            1,
            1,
            3,
            c"fixture-a".as_ptr(),
            false,
            c"BROKEN".as_ptr(),
        );
        assert!(text(json).contains("\"cursor\":2"));
        cbm_free(0, json.cast());
        json = cbm_activity_logs_filtered(
            db,
            -1,
            200,
            3,
            c"fixture-b".as_ptr(),
            false,
            c"10%_".as_ptr(),
        );
        assert!(text(json).contains("\"total\":0"));
        cbm_free(0, json.cast());
        ffi::sqlite3_close(db);
    }
}
#[test]
fn activity_journal_reopen_cursor_dedup_and_project_isolation() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let dir = TestDir::new("activity");
        let path =
            CString::new(dir.path().join("activity.db").to_str().unwrap())
                .unwrap();
        let path = path.as_ptr();
        let mut db = cbm_activity_open(path);
        assert!(!db.is_null());
        let batch = c"{\"project\":\"demo\",\"events\":[{\"ts\":1000,\"agent\":\"test\",\"run\":\"run\",\"seq\":2,\"phase\":\"end\",\"tool\":\"Read\",\"response\":\"never-store-this\"},{\"ts\":999,\"agent\":\"test\",\"run\":\"run\",\"seq\":1,\"phase\":\"end\",\"tool\":\"Read\"}]}".as_ptr();
        let mut reply = ptr::null_mut();
        assert_eq!(cbm_activity_ingest(db, batch, &mut reply), 200);
        assert!(text(reply).contains("\"accepted\":2"));
        cbm_free(0, reply.cast());
        assert_eq!(cbm_activity_ingest(db, batch, &mut reply), 200);
        assert!(text(reply).contains("\"duplicates\":2"));
        cbm_free(0, reply.cast());
        let mut page = cbm_activity_agents(db, c"demo".as_ptr(), 0, 1);
        assert!(!page.is_null());
        assert!(!text(page).contains("never-store-this"));
        assert!(text(page).contains("\"has_more\":true"));
        let cursor = serde_json::from_str::<serde_json::Value>(text(page))
            .unwrap()["cursor"]
            .as_i64()
            .unwrap();
        cbm_free(0, page.cast());
        ffi::sqlite3_close(db);
        db = cbm_activity_open(path);
        assert!(!db.is_null());
        page = cbm_activity_agents(db, c"demo".as_ptr(), cursor, 10);
        assert!(text(page).contains("\"seq\":1"));
        assert!(!text(page).contains("\"seq\":2"));
        cbm_free(0, page.cast());
        page = cbm_activity_agents(db, c"other".as_ptr(), 0, 10);
        assert!(text(page).contains("\"events\":[]"));
        cbm_free(0, page.cast());
        assert_eq!(
            cbm_activity_ingest(
                db,
                c"{\"events\":[{\"run\":\"bad\"}]}".as_ptr(),
                &mut reply
            ),
            400
        );
        ffi::sqlite3_close(db);
    }
}
#[test]
fn activity_errors_survive_routine_log_retention_and_reopen() {
    // SAFETY: Each SQLite handle and C string lives through its calls. Responses are freed after their last read.
    unsafe {
        let dir = TestDir::new("activity");
        let path =
            CString::new(dir.path().join("activity.db").to_str().unwrap())
                .unwrap();
        let path = path.as_ptr();
        let mut db = cbm_activity_open(path);
        assert!(!db.is_null());
        assert!(cbm_activity_log(
            db,
            c"level=error msg=index.parse.failed path=src/broken.c".as_ptr()
        ));
        for _ in 0..3010 {
            assert!(cbm_activity_log(
                db,
                c"level=info msg=http.request".as_ptr()
            ));
        }
        let reader = cbm_activity_open(path);
        assert!(!reader.is_null());
        let mut page = cbm_activity_logs(reader, -1, 10, 2);
        assert!(text(page).contains("index.parse.failed"));
        assert!(text(page).contains("\"level\":\"error\""));
        assert!(text(page).contains("\"total\":1"));
        assert!(!text(page).contains("http.request"));
        cbm_free(0, page.cast());
        ffi::sqlite3_close(reader);
        ffi::sqlite3_close(db);
        db = cbm_activity_open(path);
        assert!(!db.is_null());
        page = cbm_activity_logs(db, -1, 10, 0);
        assert!(text(page).contains("\"total\":3001"));
        cbm_free(0, page.cast());
        ffi::sqlite3_close(db);
    }
}
#[test]
fn ui_log_retention_prevents_expired_retry_and_preserves_full_json() {
    let dir = TestDir::new("ui-retention");
    let path =
        CString::new(dir.path().join("activity.db").to_str().unwrap()).unwrap();
    let path = path.as_ptr();
    let mut message=r#"{"received":"2026-01-01T00:00:00Z","page":"/","session":"retention-fixture","seq":1,"level":"info","message":""#.to_owned();
    message.push_str(&"x".repeat(11997 - message.len()));
    message.push_str("\"}");
    let message = CString::new(message).unwrap();
    // SAFETY: Both SQLite handles are private, used serially, and closed after returning each response.
    unsafe {
        let db = cbm_activity_open(path);
        assert!(!db.is_null());
        assert_eq!(cbm_activity_ui_log(db, message.as_ptr(), false), 1);
        let reply =
            cbm_activity_ui_logs(db, 200, path, c"".as_ptr(), ptr::null());
        let doc: serde_json::Value = serde_json::from_str(text(reply)).unwrap();
        let line = doc["lines"][0].as_str().unwrap();
        assert_eq!(line.len(), message.as_bytes().len());
        serde_json::from_str::<serde_json::Value>(line).unwrap();
        cbm_free(0, reply.cast());
        assert_eq!(ffi::sqlite3_exec(db,c"WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<3000) INSERT INTO daemon_logs(ts,level,source,message) SELECT '2026-09-09',1,'fixture','flood' FROM n".as_ptr(),None,ptr::null_mut(),ptr::null_mut()),0);
        assert!(cbm_activity_log(
            db,
            c"level=info msg=retention.trigger".as_ptr()
        ));
        assert_eq!(cbm_activity_ui_log(db, message.as_ptr(), false), 0);
        ffi::sqlite3_close(db);
        let db = cbm_activity_open(path);
        assert!(!db.is_null());
        assert_eq!(cbm_activity_ui_log(db, message.as_ptr(), false), 0);
        let reply =
            cbm_activity_ui_logs(db, 200, path, c"".as_ptr(), ptr::null());
        assert!(text(reply).contains("\"total\":0"));
        cbm_free(0, reply.cast());
        ffi::sqlite3_close(db);
    }
}
