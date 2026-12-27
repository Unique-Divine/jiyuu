use super::*;
use crate::{
    settings::test_dir::TestDir,
    store_api as api,
    store_coverage_ffi::{Meta, Row},
    store_fixture::*,
    store_rows::Text,
};
use rusqlite::Connection;
use std::{
    cell::Cell,
    ffi::{CStr, c_int, c_void},
    ptr::{self, null, null_mut},
    sync::mpsc,
    time::Duration,
};

// Preserve the independent oracle's SQL spelling, raw bytes and expected digests.
const SCHEMA: &[&str] = &[
    "CREATE TABLE projects(name TEXT PRIMARY KEY,indexed_at TEXT,root_path TEXT)",
    "CREATE TABLE file_hashes(project TEXT,rel_path TEXT,sha256 TEXT,mtime_ns INTEGER,size INTEGER,PRIMARY KEY(project,rel_path))",
    "CREATE TABLE nodes(id INTEGER PRIMARY KEY,project TEXT,label TEXT,name TEXT,qualified_name TEXT,file_path TEXT,start_line INTEGER,end_line INTEGER,properties TEXT)",
    "CREATE TABLE edges(id INTEGER PRIMARY KEY,project TEXT,source_id INTEGER,target_id INTEGER,type TEXT,properties TEXT,url_path_gen TEXT GENERATED ALWAYS AS (properties || ':u'),local_name_gen TEXT GENERATED ALWAYS AS (properties || ':l'))",
    "CREATE TABLE project_summaries(project TEXT PRIMARY KEY,summary TEXT,source_hash TEXT,created_at TEXT,updated_at TEXT)",
    "CREATE TABLE lsp_surface(project TEXT,rel_path TEXT,surface_sha TEXT,defs_json TEXT,ref_bloom BLOB,config_ctx TEXT,PRIMARY KEY(project,rel_path))",
    "CREATE TABLE index_coverage(project TEXT,rel_path TEXT,kind TEXT,detail TEXT,PRIMARY KEY(project,rel_path,kind))",
    "CREATE TABLE index_coverage_meta(project TEXT PRIMARY KEY,generation TEXT,index_mode TEXT,recorded_at TEXT,recording_status TEXT,ignored_files_stored INTEGER,ignored_files_total INTEGER,coverage_version INTEGER,hash_records_complete INTEGER)",
    "CREATE TABLE store_meta(k TEXT PRIMARY KEY,v TEXT)",
];
const INSERTS: &[&str] = &[
    "INSERT INTO projects(name,indexed_at,root_path) VALUES(CAST(X'70' AS TEXT),CAST(X'7430' AS TEXT),CAST(X'2f726f6f74' AS TEXT));",
    "INSERT INTO projects(name,indexed_at,root_path) VALUES(CAST(X'71' AS TEXT),CAST(X'7431' AS TEXT),CAST(X'2f6f74686572' AS TEXT));",
    "INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES(CAST(X'70' AS TEXT),CAST(X'' AS TEXT),CAST(X'656d707479' AS TEXT),0,0);",
    "INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES(CAST(X'70' AS TEXT),CAST(X'61' AS TEXT),CAST(X'736861' AS TEXT),-1,1);",
    "INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES(CAST(X'70' AS TEXT),CAST(X'610062' AS TEXT),CAST(X'73686132' AS TEXT),2,3);",
    "INSERT INTO file_hashes(project,rel_path,sha256,mtime_ns,size) VALUES(CAST(X'70' AS TEXT),CAST(X'ff' AS TEXT),CAST(X'73686133' AS TEXT),4,5);",
    "INSERT INTO nodes(id,project,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES(-7,CAST(X'70' AS TEXT),CAST(X'46756e6374696f6e' AS TEXT),CAST(X'' AS TEXT),CAST(X'702e61' AS TEXT),NULL,-9223372036854775808,9223372036854775807,CAST(X'7b7d0078' AS TEXT));",
    "INSERT INTO nodes(id,project,label,name,qualified_name,file_path,start_line,end_line,properties) VALUES(11,CAST(X'71' AS TEXT),CAST(X'46756e6374696f6e' AS TEXT),CAST(X'62' AS TEXT),CAST(X'712e62' AS TEXT),CAST(X'' AS TEXT),NULL,-1,NULL);",
    "INSERT INTO edges(id,project,source_id,target_id,type,properties) VALUES(3,CAST(X'71' AS TEXT),11,-7,CAST(X'43414c4c53' AS TEXT),CAST(X'' AS TEXT));",
    "INSERT INTO edges(id,project,source_id,target_id,type,properties) VALUES(8,CAST(X'70' AS TEXT),-7,11,CAST(X'5553414745' AS TEXT),NULL);",
    "INSERT INTO project_summaries(project,summary,source_hash,created_at,updated_at) VALUES(CAST(X'70' AS TEXT),CAST(X'6c696e65310a6c696e6532' AS TEXT),CAST(X'68' AS TEXT),CAST(X'63' AS TEXT),CAST(X'75' AS TEXT));",
    "INSERT INTO lsp_surface(project,rel_path,surface_sha,defs_json,ref_bloom,config_ctx) VALUES(CAST(X'70' AS TEXT),CAST(X'61' AS TEXT),CAST(X'7330' AS TEXT),CAST(X'7b7d' AS TEXT),NULL,CAST(X'637478' AS TEXT));",
    "INSERT INTO lsp_surface(project,rel_path,surface_sha,defs_json,ref_bloom,config_ctx) VALUES(CAST(X'70' AS TEXT),CAST(X'6161' AS TEXT),CAST(X'7331' AS TEXT),CAST(X'5b5d' AS TEXT),X'',CAST(X'' AS TEXT));",
    "INSERT INTO lsp_surface(project,rel_path,surface_sha,defs_json,ref_bloom,config_ctx) VALUES(CAST(X'70' AS TEXT),CAST(X'62' AS TEXT),CAST(X'7332' AS TEXT),CAST(X'7b7d' AS TEXT),X'00ff800d0a',CAST(X'63747832' AS TEXT));",
    "INSERT INTO index_coverage(project,rel_path,kind,detail) VALUES(CAST(X'70' AS TEXT),CAST(X'61' AS TEXT),CAST(X'7061727469616c' AS TEXT),NULL);",
    "INSERT INTO index_coverage(project,rel_path,kind,detail) VALUES(CAST(X'70' AS TEXT),CAST(X'62' AS TEXT),CAST(X'736b6970' AS TEXT),CAST(X'' AS TEXT));",
    "INSERT INTO index_coverage_meta(project,generation,index_mode,recorded_at,recording_status,ignored_files_stored,ignored_files_total,coverage_version,hash_records_complete) VALUES(CAST(X'70' AS TEXT),CAST(X'67656e' AS TEXT),CAST(X'66756c6c' AS TEXT),CAST(X'74' AS TEXT),CAST(X'636f6d706c657465' AS TEXT),-1,0,1,1);",
];
const CHANGES: &[&str] = &[
    "UPDATE projects SET name='r' WHERE name='q'",
    "UPDATE projects SET indexed_at='later' WHERE name='p'",
    "UPDATE projects SET root_path='/elsewhere' WHERE name='p'",
    "UPDATE file_hashes SET project='q' WHERE rel_path='a'",
    "UPDATE file_hashes SET rel_path='z' WHERE rel_path='a'",
    "UPDATE file_hashes SET sha256='different' WHERE rel_path='a'",
    "UPDATE file_hashes SET mtime_ns=-2 WHERE rel_path='a'",
    "UPDATE file_hashes SET size=2 WHERE rel_path='a'",
    "UPDATE nodes SET id=-8 WHERE id=-7",
    "UPDATE nodes SET project='q' WHERE id=-7",
    "UPDATE nodes SET label='Method' WHERE id=-7",
    "UPDATE nodes SET name='named' WHERE id=-7",
    "UPDATE nodes SET qualified_name='p.changed' WHERE id=-7",
    "UPDATE nodes SET file_path='' WHERE id=-7",
    "UPDATE nodes SET start_line=-1 WHERE id=-7",
    "UPDATE nodes SET end_line=0 WHERE id=-7",
    "UPDATE nodes SET properties=CAST(X'7b7d0079' AS TEXT) WHERE id=-7",
    "UPDATE edges SET id=4 WHERE id=3",
    "UPDATE edges SET project='p' WHERE id=3",
    "UPDATE edges SET source_id=-7 WHERE id=3",
    "UPDATE edges SET target_id=11 WHERE id=3",
    "UPDATE edges SET type='ASYNC_CALLS' WHERE id=3",
    "UPDATE edges SET properties=' ' WHERE id=3",
    "UPDATE project_summaries SET project='q'",
    "UPDATE project_summaries SET summary='new'",
    "UPDATE project_summaries SET source_hash='new'",
    "UPDATE project_summaries SET created_at='new'",
    "UPDATE project_summaries SET updated_at='new'",
    "UPDATE lsp_surface SET project='q' WHERE rel_path='a'",
    "UPDATE lsp_surface SET rel_path='z' WHERE rel_path='a'",
    "UPDATE lsp_surface SET surface_sha='new' WHERE rel_path='a'",
    "UPDATE lsp_surface SET defs_json=' { } ' WHERE rel_path='a'",
    "UPDATE lsp_surface SET ref_bloom=X'' WHERE rel_path='a'",
    "UPDATE lsp_surface SET config_ctx='new' WHERE rel_path='a'",
    "UPDATE index_coverage SET project='q' WHERE rel_path='a'",
    "UPDATE index_coverage SET rel_path='z' WHERE rel_path='a'",
    "UPDATE index_coverage SET kind='new' WHERE rel_path='a'",
    "UPDATE index_coverage SET detail='' WHERE rel_path='a'",
    "UPDATE index_coverage_meta SET project='q'",
    "UPDATE index_coverage_meta SET generation='new'",
    "UPDATE index_coverage_meta SET index_mode='new'",
    "UPDATE index_coverage_meta SET recorded_at='new'",
    "UPDATE index_coverage_meta SET recording_status='new'",
    "UPDATE index_coverage_meta SET ignored_files_stored=2",
    "UPDATE index_coverage_meta SET ignored_files_total=2",
    "UPDATE index_coverage_meta SET coverage_version=2",
    "UPDATE index_coverage_meta SET hash_records_complete=0",
    "UPDATE store_meta SET k='future2' WHERE k='future'",
    "UPDATE store_meta SET v='changed' WHERE k='future'",
    "UPDATE store_meta SET v='fedcba9876543210' WHERE k='db_uid'",
    "UPDATE store_meta SET v='8' WHERE k='mutation_gen'",
];
const RAW: &[&str] = &[
    "UPDATE nodes SET properties=CAST(X'7b7d007900' AS TEXT) WHERE id=-7",
    "UPDATE lsp_surface SET ref_bloom=X'00' WHERE rel_path='aa'",
    "UPDATE lsp_surface SET ref_bloom=NULL WHERE rel_path='aa'",
    "UPDATE nodes SET file_path=NULL WHERE id=11",
    "UPDATE nodes SET start_line=0 WHERE id=11",
    "ALTER TABLE projects RENAME TO old_projects;CREATE TABLE projects(name TEXT COLLATE NOCASE PRIMARY KEY,indexed_at TEXT,root_path TEXT);INSERT INTO projects SELECT * FROM old_projects;DROP TABLE old_projects;",
    "ALTER TABLE projects RENAME TO old_projects;CREATE TABLE projects( name TEXT PRIMARY KEY, indexed_at TEXT, root_path TEXT );INSERT INTO projects SELECT * FROM old_projects;DROP TABLE old_projects;",
    "ALTER TABLE projects RENAME TO old_projects;CREATE TABLE projects(root_path TEXT,indexed_at TEXT,name TEXT PRIMARY KEY);INSERT INTO projects(root_path,indexed_at,name) SELECT root_path,indexed_at,name FROM old_projects;DROP TABLE old_projects;",
    "ALTER TABLE edges RENAME TO old_edges;CREATE TABLE edges(id INTEGER PRIMARY KEY,project TEXT,source_id INTEGER,target_id INTEGER,type TEXT,properties TEXT,url_path_gen TEXT GENERATED ALWAYS AS (properties || ':v'),local_name_gen TEXT GENERATED ALWAYS AS (properties || ':l'));INSERT INTO edges(id,project,source_id,target_id,type,properties) SELECT id,project,source_id,target_id,type,properties FROM old_edges;DROP TABLE old_edges;",
    "ALTER TABLE edges RENAME TO old_edges;CREATE TABLE edges(id INTEGER PRIMARY KEY,project TEXT,source_id INTEGER,target_id INTEGER,type TEXT,properties TEXT,url_path_gen TEXT GENERATED ALWAYS AS (properties || ':u'),local_name_gen TEXT GENERATED ALWAYS AS (properties || ':m'));INSERT INTO edges(id,project,source_id,target_id,type,properties) SELECT id,project,source_id,target_id,type,properties FROM old_edges;DROP TABLE old_edges;",
];
const BAD_META: &[&str] = &[
    "DELETE FROM store_meta",
    "DELETE FROM store_meta WHERE k='db_uid'",
    "DELETE FROM store_meta WHERE k='mutation_gen'",
    "UPDATE store_meta SET v='0123456789abcdeF' WHERE k='db_uid'",
    "UPDATE store_meta SET v='0123456789abcdeg' WHERE k='db_uid'",
    "UPDATE store_meta SET v=CAST(X'3031323334353637383961626364656600' AS TEXT) WHERE k='db_uid'",
    "UPDATE store_meta SET v='00' WHERE k='mutation_gen'",
    "UPDATE store_meta SET v='+1' WHERE k='mutation_gen'",
    "UPDATE store_meta SET v='-1' WHERE k='mutation_gen'",
    "UPDATE store_meta SET v='18446744073709551616' WHERE k='mutation_gen'",
    "UPDATE store_meta SET v=CAST(X'370078' AS TEXT) WHERE k='mutation_gen'",
    "ALTER TABLE store_meta RENAME TO old_meta;CREATE TABLE store_meta(k TEXT,v TEXT);INSERT INTO store_meta SELECT * FROM old_meta;INSERT INTO store_meta VALUES('db_uid','0123456789abcdef');DROP TABLE old_meta;",
];
const BAD_SCHEMA: &[&str] = &[
    "DROP TABLE file_hashes",
    "DROP TABLE project_summaries",
    "DROP TABLE lsp_surface",
    "DROP TABLE index_coverage",
    "DROP TABLE index_coverage_meta",
    "DROP TABLE edges",
    "DROP TABLE projects",
    "ALTER TABLE file_hashes ADD COLUMN ignored TEXT",
    "ALTER TABLE file_hashes DROP COLUMN size",
    "ALTER TABLE file_hashes RENAME TO old_hashes;CREATE VIEW file_hashes AS SELECT * FROM old_hashes;",
    "DROP TABLE file_hashes;CREATE VIRTUAL TABLE file_hashes USING fts5(project,rel_path,sha256,mtime_ns,size);",
    "ALTER TABLE edges DROP COLUMN local_name_gen;ALTER TABLE edges ADD COLUMN local_name_gen TEXT",
    "ALTER TABLE file_hashes RENAME TO old_hashes;CREATE TABLE file_hashes(project TEXT,rel_path TEXT,sha256 TEXT,mtime_ns INTEGER,size INTEGER,PRIMARY KEY(rel_path,project));INSERT INTO file_hashes SELECT * FROM old_hashes;DROP TABLE old_hashes;",
    "CREATE TEMP TABLE file_hashes(project TEXT)",
    "CREATE TEMP VIEW projects AS SELECT 'p' AS name",
    "UPDATE file_hashes SET size=1.5 WHERE rel_path='a'",
    "UPDATE nodes SET name=X'6162' WHERE id=-7",
    "UPDATE lsp_surface SET ref_bloom='bytes' WHERE rel_path='a'",
    "UPDATE nodes SET label=NULL WHERE id=-7",
    "UPDATE projects SET name=NULL WHERE name='q'",
    "UPDATE file_hashes SET rel_path=NULL WHERE rel_path='a'",
    "ALTER TABLE projects RENAME TO old_projects;CREATE TABLE projects(name TEXT,indexed_at TEXT,root_path TEXT);INSERT INTO projects SELECT * FROM old_projects;INSERT INTO projects VALUES('p','t','r');DROP TABLE old_projects;",
];
const GD_GOLDEN_SHA: [u8; 32] = [
    0xd0, 0x51, 0xc4, 0x56, 0x11, 0x5c, 0xf7, 0x3c, 0x75, 0xe2, 0x89, 0xb5,
    0xc3, 0x92, 0xa2, 0x56, 0xa5, 0x66, 0xe6, 0x62, 0xfd, 0x56, 0x66, 0x35,
    0x05, 0xc6, 0x1e, 0xa5, 0x49, 0x7d, 0xa1, 0x30,
];
const CONTENT: [u8; 32] = [
    0x49, 0x32, 0xc8, 0x77, 0x5f, 0x81, 0x5d, 0x19, 0x99, 0x25, 0x0e, 0x1c,
    0x39, 0x46, 0x9d, 0xa6, 0xce, 0xd8, 0xf9, 0xa4, 0xf0, 0xec, 0xe3, 0xb0,
    0xd7, 0x3a, 0x2a, 0x8b, 0xcd, 0x00, 0xe7, 0x89,
];
const TOPOLOGY: [u8; 32] = [
    0xb7, 0x5a, 0x18, 0xb0, 0x02, 0x82, 0xea, 0x60, 0xd1, 0x24, 0xb8, 0x1c,
    0x02, 0xd8, 0xab, 0xe8, 0x6b, 0x78, 0x2d, 0xac, 0xb5, 0x70, 0xd5, 0x83,
    0x76, 0x69, 0x42, 0x28, 0xac, 0x14, 0xed, 0x89,
];

const ROOM: Limits = Limits {
    max_rows: 100000,
    max_framed_bytes: 8388608,
};
const LARGE: &str =
    "UPDATE lsp_surface SET ref_bloom=zeroblob(262145) WHERE rel_path='b'";
const P: Text = c"p".as_ptr();
unsafe extern "C" {
    fn cbm_store_read_scope_open(
        store: *mut c_void,
        cancel: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
        ctx: *mut c_void,
        out: *mut *mut ReadScope,
    ) -> i32;
    fn cbm_store_read_scope_close(scope: *mut ReadScope) -> i32;
    fn cbm_store_graph_content_digest(
        store: *mut c_void,
        p: Text,
        out: *mut u8,
    ) -> i32;
    fn cbm_store_graph_topology_digest(
        store: *mut c_void,
        p: Text,
        out: *mut u8,
    ) -> i32;
    fn cbm_store_upsert_file_hash(
        s: *mut c_void,
        p: Text,
        path: Text,
        hash: Text,
        mtime: i64,
        size: i64,
    ) -> i32;
    fn cbm_store_coverage_replace_ex(
        s: *mut c_void,
        p: Text,
        rows: *const Row,
        n: i32,
        meta: *const Meta,
    ) -> i32;
    fn cbm_store_coverage_replace(
        s: *mut c_void,
        p: Text,
        rows: *const Row,
        n: i32,
    ) -> i32;
}

fn seed(db: &Connection, reverse: bool, meta: bool) {
    db.execute_batch("PRAGMA foreign_keys=OFF;
        DROP TABLE IF EXISTS edges;DROP TABLE IF EXISTS nodes;DROP TABLE IF EXISTS file_hashes;
        DROP TABLE IF EXISTS project_summaries;DROP TABLE IF EXISTS lsp_surface;
        DROP TABLE IF EXISTS index_unresolved_candidates;
        DROP TABLE IF EXISTS index_coverage;DROP TABLE IF EXISTS index_coverage_meta;
        DROP TABLE IF EXISTS projects;DROP TABLE IF EXISTS store_meta;").unwrap();
    for sql in &SCHEMA[..8 + usize::from(meta)] {
        db.execute_batch(sql).unwrap();
    }
    for i in 0..INSERTS.len() {
        db.execute_batch(
            INSERTS[if reverse { INSERTS.len() - 1 - i } else { i }],
        )
        .unwrap();
    }
    if meta {
        db.execute_batch("INSERT INTO store_meta VALUES('db_uid','0123456789abcdef'),('mutation_gen','7'),('future','opaque')").unwrap();
    }
}

fn fixture(reverse: bool, meta: bool) -> TestStore {
    let s = TestStore::memory();
    s.sql(|db| seed(db, reverse, meta));
    s
}
fn exec(s: &TestStore, sql: &str) {
    s.sql(|db| db.execute_batch(sql).unwrap());
}
fn integer(s: &TestStore, sql: &str) -> i64 {
    s.sql(|db| db.query_row(sql, [], |r| r.get(0)).unwrap())
}

fn poison() -> DigestOutput {
    DigestOutput {
        version: 0xa5a5a5a5,
        rows: 0xa5a5a5a5a5a5a5a5,
        framed_bytes: 0xa5a5a5a5a5a5a5a5,
        sha256: [0xa5; 32],
    }
}
fn zero(out: &DigestOutput) {
    assert_eq!(
        (out.version, out.rows, out.framed_bytes, out.sha256),
        (0, 0, 0, [0; 32])
    );
}
fn same(a: &DigestOutput, b: &DigestOutput) {
    assert_eq!(
        (a.version, a.rows, a.framed_bytes, a.sha256),
        (b.version, b.rows, b.framed_bytes, b.sha256)
    );
}

fn scoped<T>(
    s: &TestStore,
    probe: Option<&Probe>,
    expected: i32,
    f: impl FnOnce(*mut ReadScope) -> T,
) -> T {
    let mut scope = null_mut();
    let ctx = probe.map_or(null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    // SAFETY: The callback borrows probe through close. The scope owns the snapshot.
    unsafe {
        assert_eq!(
            cbm_store_read_scope_open(
                s.0,
                probe.map(|_| poll as unsafe extern "C" fn(_) -> _),
                ctx,
                &mut scope
            ),
            0
        );
        assert!(!scope.is_null());
        let result = f(scope);
        let rc = cbm_store_read_scope_close(scope);
        assert_eq!(rc, expected);
        result
    }
}

unsafe fn run(
    scope: *mut ReadScope,
    p: &[u8],
    limits: Limits,
    want: i32,
) -> DigestOutput {
    let mut out = poison();
    // SAFETY: The caller supplies a live scope and the project spans exactly p.len() bytes.
    assert_eq!(
        unsafe {
            cbm_store_graph_digest(scope, p.as_ptr(), p.len(), &limits, &mut out)
        },
        want
    );
    if want != 0 {
        zero(&out);
    }
    out
}
fn read(s: &TestStore, p: &[u8]) -> DigestOutput {
    // SAFETY: scoped owns the snapshot through run.
    scoped(s, None, 0, |scope| unsafe { run(scope, p, ROOM, 0) })
}
fn digest(s: &TestStore) -> DigestOutput {
    read(s, b"p")
}
fn reject(s: &TestStore) {
    // SAFETY: scoped owns the snapshot through both calls.
    scoped(s, None, -1, |scope| unsafe {
        run(scope, b"p", ROOM, 2);
        assert_eq!(cbm_store_read_scope_check(scope), -1);
    });
}
fn content(s: &TestStore, rc: i32) -> [u8; 32] {
    let mut out = [0; 32];
    // SAFETY: The output is exactly one digest and the project is static.
    assert_eq!(
        unsafe { cbm_store_graph_content_digest(s.0, P, out.as_mut_ptr()) },
        rc
    );
    out
}
fn live(root: &CStr) -> TestStore {
    let s = TestStore::memory();
    // SAFETY: The root remains borrowed through upsert.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, P, root.as_ptr()) },
        0
    );
    s
}

#[test]
fn store_graph_digest_binds_unresolved_candidate_index() {
    let s = live(c"/tmp/digest-candidates");
    let row = Row {
        fields: [
            c"calls.js".as_ptr(),
            c"unresolved_calls".as_ptr(),
            cr#"[{"candidate":"p.target"}]"#.as_ptr(),
        ],
    };
    let mut found = false;
    // SAFETY: All strings are static and the outputs are writable.
    unsafe {
        assert_eq!(
            cbm_store_upsert_file_hash(
                s.0,
                P,
                row.fields[0],
                c"fixture".as_ptr(),
                0,
                0
            ),
            0
        );
        assert_eq!(cbm_store_coverage_replace(s.0, P, &row, 1), 0);
        assert_eq!(
            api::coverage_has_unresolved_candidate(
                s.0,
                P,
                c"p.target".as_ptr(),
                &mut found
            ),
            0
        );
        assert!(found);
        let before = digest(&s);
        let bytes = content(&s, 0);
        exec(
            &s,
            "DELETE FROM index_unresolved_candidates WHERE project='p'",
        );
        assert_eq!(
            api::coverage_has_unresolved_candidate(
                s.0,
                P,
                c"p.target".as_ptr(),
                &mut found
            ),
            0
        );
        assert!(!found);
        assert_ne!(before.sha256, digest(&s).sha256);
        assert_ne!(bytes, content(&s, 0));
    }
}

#[test]
fn store_graph_digest_candidate_index_errors_are_not_legacy_absence() {
    let s = fixture(false, false);
    let old = content(&s, 0);
    exec(
        &s,
        "CREATE TABLE index_unresolved_candidates(project TEXT,unexpected TEXT)",
    );
    content(&s, -1);
    reject(&s);
    exec(&s, "DROP TABLE index_unresolved_candidates");
    assert_eq!(content(&s, 0), old);
}
#[test]
fn store_graph_content_and_topology_digest_v1_golden() {
    let s = fixture(true, false);
    exec(
        &s,
        "UPDATE nodes SET start_line=0.00001234567891011121 WHERE id=-7",
    );
    assert_eq!(content(&s, 0), CONTENT);
    assert!(s.sql(Connection::is_autocommit));
    exec(&s, "BEGIN");
    let mut out = [0; 32];
    // SAFETY: The output is one digest and the transaction is live.
    assert_eq!(
        unsafe { cbm_store_graph_topology_digest(s.0, P, out.as_mut_ptr()) },
        0
    );
    assert!(!s.sql(Connection::is_autocommit));
    exec(&s, "ROLLBACK");
    assert_eq!(out, TOPOLOGY);
}
#[test]
fn store_graph_digest_independent_canonical_golden() {
    let s = fixture(false, false);
    assert_eq!(integer(&s, "SELECT count(*) FROM nodes"), 2);
    assert_eq!(
        integer(
            &s,
            "SELECT length(CAST(properties AS BLOB)) FROM nodes WHERE id=-7"
        ),
        4
    );
    assert_eq!(
        integer(
            &s,
            "SELECT count(*) FROM lsp_surface WHERE typeof(ref_bloom)='blob'"
        ),
        2
    );
    let out = digest(&s);
    assert_eq!((out.version, out.rows, out.framed_bytes), (2, 17, 4038));
    assert_eq!(out.sha256, GD_GOLDEN_SHA);
}
#[test]
fn store_graph_digest_logical_order_and_excluded_storage_are_stable() {
    let a = fixture(false, false);
    let b = fixture(true, false);
    let expected = digest(&a);
    same(&expected, &digest(&b));
    exec(&b,"CREATE TABLE noise(id INTEGER PRIMARY KEY AUTOINCREMENT,value BLOB);
        INSERT INTO noise VALUES(999,zeroblob(70000));DELETE FROM noise;
        CREATE INDEX irrelevant_node_name ON nodes(name);PRAGMA reverse_unordered_selects=ON;");
    same(&expected, &digest(&b));
    assert_ne!(expected.sha256, read(&b, b"q").sha256);
    let dir = TestDir::new("layout");
    let path = dir.path().join("other-name.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA page_size=8192").unwrap();
    seed(&db, true, false);
    db.execute_batch("VACUUM").unwrap();
    drop(db);
    let disk = TestStore::query(&path);
    assert_eq!(integer(&disk, "PRAGMA page_size"), 8192);
    same(&expected, &digest(&disk));
}
#[test]
fn store_graph_digest_every_known_value_and_cross_project_edge_is_bound() {
    for sql in CHANGES {
        let s = fixture(false, true);
        let before = digest(&s);
        exec(&s, sql);
        assert_eq!(s.sql(Connection::changes), 1);
        assert_ne!(before.sha256, digest(&s).sha256, "{sql}");
    }
}
#[test]
fn store_graph_digest_raw_types_project_bytes_and_schema_sql_are_distinct() {
    for sql in RAW {
        let s = fixture(false, false);
        let before = digest(&s);
        exec(&s, sql);
        assert_ne!(before.sha256, digest(&s).sha256, "{sql}");
    }
    let s = fixture(false, false);
    exec(
        &s,
        "INSERT INTO projects VALUES(CAST(X'ff3a70' AS TEXT),'t','r')",
    );
    assert_ne!(read(&s, b"\xff:p").sha256, digest(&s).sha256);
}
#[test]
fn store_graph_digest_legacy_generation_and_live_schema_compatibility() {
    let s = fixture(false, false);
    let old = digest(&s);
    exec(&s, SCHEMA[8]);
    exec(
        &s,
        "INSERT INTO store_meta VALUES('db_uid','0123456789abcdef'),('mutation_gen','0')",
    );
    let present = digest(&s);
    assert_ne!(old.sha256, present.sha256);
    exec(
        &s,
        "UPDATE store_meta SET v='18446744073709551615' WHERE k='mutation_gen'",
    );
    assert_ne!(present.sha256, digest(&s).sha256);
    for sql in BAD_META {
        let s = fixture(false, true);
        exec(&s, sql);
        reject(&s);
    }
    digest(&live(c"/live"));
}
#[test]
fn store_graph_digest_binds_unresolved_capture_completeness() {
    let s = fixture(false, false);
    exec(
        &s,
        "ALTER TABLE index_coverage_meta ADD COLUMN unresolved_calls_complete INTEGER NOT NULL DEFAULT 0;",
    );
    let before = digest(&s);
    exec(
        &s,
        "UPDATE index_coverage_meta SET unresolved_calls_complete=1;",
    );
    assert_ne!(before.sha256, digest(&s).sha256);
}
#[test]
fn store_graph_digest_schema_and_runtime_types_fail_closed() {
    for sql in BAD_SCHEMA {
        let s = fixture(false, false);
        exec(&s, sql);
        reject(&s);
    }
    let dir = TestDir::new("utf16");
    let path = dir.path().join("graph.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA encoding='UTF-16le'").unwrap();
    for sql in &SCHEMA[..8] {
        db.execute_batch(sql).unwrap();
    }
    db.execute_batch("INSERT INTO projects VALUES('p','t','r')")
        .unwrap();
    let encoding: String =
        db.query_row("PRAGMA encoding", [], |r| r.get(0)).unwrap();
    assert_eq!(encoding, "UTF-16le");
    drop(db);
    reject(&TestStore::query(&path));
}

#[test]
fn store_graph_digest_wal_pins_old_content_then_observes_next_scope() {
    let dir = TestDir::new("wal-digest");
    let path = dir.path().join("graph.db");
    let writer = TestStore::open(&path);
    writer.sql(|db| seed(db, false, true));
    assert_eq!(
        integer(
            &writer,
            "SELECT count(*) FROM pragma_journal_mode WHERE journal_mode='wal'"
        ),
        1
    );
    let reader = TestStore::query(&path);
    let before = digest(&reader);
    scoped(&reader, None, 0, |scope| {
        exec(
            &writer,
            "BEGIN;UPDATE nodes SET name='new' WHERE id=-7;UPDATE edges SET type='READS' WHERE id=3;UPDATE store_meta SET v='8' WHERE k='mutation_gen';COMMIT;",
        );
        // SAFETY: The reader retains this snapshot despite the writer's commit.
        same(&before, &unsafe { run(scope, b"p", ROOM, 0) });
    });
    assert_ne!(before.sha256, digest(&reader).sha256);
}

#[test]
fn store_graph_digest_exact_budgets_zero_output_and_terminal_scope() {
    let whole = digest(&fixture(false, false));
    let (rows, bytes) = (whole.rows, whole.framed_bytes);
    for (max_rows, max_framed_bytes) in [
        (rows, bytes),
        (rows - 1, bytes),
        (rows, bytes - 1),
        (rows, bytes / 2),
    ] {
        let s = fixture(false, false);
        let fits = max_rows == rows && max_framed_bytes == bytes;
        let close = if fits { 0 } else { -1 };
        // SAFETY: Both attempts borrow a single live scope.
        scoped(&s, None, close, |scope| unsafe {
            let out = run(
                scope,
                b"p",
                Limits {
                    max_rows,
                    max_framed_bytes,
                },
                if fits { 0 } else { 4 },
            );
            if fits {
                same(&whole, &out);
            }
            assert_eq!(cbm_store_read_scope_check(scope), close);
            run(scope, b"p", ROOM, if fits { 0 } else { 6 });
        });
    }
    let s = fixture(false, false);
    exec(&s, LARGE);
    let limits = Limits {
        max_framed_bytes: digest(&s).framed_bytes - 131072,
        ..ROOM
    };
    // SAFETY: scoped keeps the snapshot open for this call.
    scoped(&s, None, -1, |scope| unsafe { run(scope, b"p", limits, 4) });
}

#[test]
fn store_graph_digest_invalid_arguments_missing_project_and_initial_latches() {
    for case in 0..11 {
        let s = fixture(false, false);
        if case == 10 {
            exec(&s, RAW[5]);
        }
        let close = if case == 0 { 0 } else { -1 };
        // SAFETY: Null and oversized arguments are rejected before dereferencing.
        scoped(&s, None, close, |scope| unsafe {
            let mut limits = ROOM;
            let mut out = poison();
            let mut p = b"p".as_ptr();
            let mut len = 1;
            match case {
                2 => p = null(),
                3 => len = 0,
                4 => len = c_int::MAX as usize + 1,
                5 => {
                    p = b"p\0q".as_ptr();
                    len = 3;
                }
                7 => limits.max_rows = 0,
                8 => limits.max_framed_bytes = 0,
                9 => limits.max_framed_bytes = u64::MAX / 8 + 1,
                10 => p = b"P".as_ptr(),
                _ => {}
            }
            let rc = cbm_store_graph_digest(
                if case == 0 { null_mut() } else { scope },
                p,
                len,
                if case == 6 { null() } else { &limits },
                if case == 1 { null_mut() } else { &mut out },
            );
            assert_eq!(rc, if case == 10 { 3 } else { 1 }, "case {case}");
            if case != 1 {
                zero(&out);
            }
            assert_eq!(cbm_store_read_scope_check(scope), close);
        });
    }
    for (status, rc) in [(-1, 6), (-3, 5)] {
        let s = fixture(false, false);
        // SAFETY: The failed scope remains live through the retry.
        scoped(&s, None, status, |scope| unsafe {
            assert_eq!(cbm_store_read_scope_fail(scope, status), status);
            run(scope, b"p", ROOM, rc);
        });
    }
}

#[derive(Default)]
struct Probe {
    armed: Cell<bool>,
    calls: Cell<u64>,
    trip: u64,
    gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    cancel: bool,
}

unsafe extern "C" fn poll(ctx: *mut c_void) -> bool {
    // SAFETY: scoped retains this thread's probe through close.
    let p = unsafe { &*ctx.cast::<Probe>() };
    if !p.armed.get() {
        return false;
    }
    let count = p.calls.get().saturating_add(1);
    p.calls.set(count);
    if p.trip == 0 || count < p.trip {
        return false;
    }
    if let Some((arrived, resume)) = &p.gate {
        if count != p.trip {
            return false;
        }
        if arrived.send(()).is_err()
            || resume.recv_timeout(Duration::from_secs(20)).is_err()
        {
            return true;
        }
    }
    p.cancel
}

fn measured(s: &TestStore, p: &Probe, retry: bool) -> DigestOutput {
    let status = if p.cancel { -3 } else { 0 };
    let rc = if p.cancel { 5 } else { 0 };
    // SAFETY: Each invocation retains its own callback state and read scope.
    scoped(s, Some(p), status, |scope| unsafe {
        p.armed.set(true);
        let out = run(scope, b"p", ROOM, rc);
        p.armed.set(false);
        assert_eq!(cbm_store_read_scope_check(scope), status);
        if retry {
            run(scope, b"p", ROOM, rc);
        }
        out
    })
}

#[test]
fn store_graph_digest_cancellation_large_blob_never_publishes_prefix() {
    let s = fixture(false, false);
    exec(&s, LARGE);
    let control = Probe::default();
    measured(&s, &control, false);
    let polls = control.calls.get();
    assert!(polls > 1);
    for i in 0..9 {
        let s = fixture(false, false);
        exec(&s, LARGE);
        let p = Probe {
            trip: 1 + (polls - 1) * i / 8,
            cancel: true,
            ..Default::default()
        };
        measured(&s, &p, true);
    }
}

#[test]
fn store_graph_digest_concurrent_isolation_with_held_callback_gates() {
    // Keep each handle on its worker through the control and both overlaps.
    // A leaked callback or scope from round one must affect round two.
    std::thread::scope(|threads| {
        let worker = |reverse: bool| {
            let (start, ready) = mpsc::channel();
            let (arrive, arrived) = mpsc::channel();
            let (resume, wait) = mpsc::channel();
            let (send, results) = mpsc::channel();
            threads.spawn(move || {
                let store = fixture(reverse, reverse);
                let control = Probe::default();
                send.send(measured(&store, &control, false)).unwrap();
                assert!(control.calls.get() > 1);
                let mut probe = Probe {
                    trip: control.calls.get() / 2,
                    gate: Some((arrive, wait)),
                    ..Default::default()
                };
                for cancel in [false, !reverse] {
                    ready.recv_timeout(Duration::from_secs(15)).unwrap();
                    probe.calls.set(0);
                    probe.cancel = cancel;
                    send.send(measured(&store, &probe, false)).unwrap();
                }
            });
            let timeout = Duration::from_secs(15);
            let baseline = results.recv_timeout(timeout).unwrap();
            (baseline, start, arrived, move || {
                resume.send(()).unwrap();
                results.recv_timeout(timeout).unwrap()
            })
        };
        let (a, start_a, started_a, finish_a) = worker(false);
        let (b, start_b, started_b, finish_b) = worker(true);
        assert_ne!(a.sha256, b.sha256);
        for cancel in [false, true] {
            // Both controls (or both previous results) have arrived.
            start_a.send(()).unwrap();
            start_b.send(()).unwrap();
            started_a.recv_timeout(Duration::from_secs(15)).unwrap();
            started_b.recv_timeout(Duration::from_secs(15)).unwrap();
            if cancel {
                zero(&finish_a());
                same(&finish_b(), &b);
            } else {
                same(&finish_b(), &b);
                same(&finish_a(), &a);
            }
        }
    });
}

#[test]
fn store_graph_digest_indexed_checkout_identity_is_not_bound() {
    let s = live(c"/live");
    let last = c"89abcdef0123456789abcdef0123456789abcdef";
    let mut meta = Meta {
        fields: [
            null(),
            c"g".as_ptr(),
            c"full".as_ptr(),
            c"t".as_ptr(),
            c"complete".as_ptr(),
        ],
        version: 1,
        hashes: true,
        ..Default::default()
    };
    // SAFETY: All inputs are static. Free the returned record after checking its checkout.
    unsafe {
        let mut replace = |checkout| {
            meta.checkout = checkout;
            assert_eq!(
                cbm_store_coverage_replace_ex(s.0, P, null(), 0, &meta),
                0
            );
            digest(&s)
        };
        let none = replace(null());
        let first =
            replace(c"0123456789abcdef0123456789abcdef01234567".as_ptr());
        let second = replace(last.as_ptr());
        same(&none, &first);
        same(&first, &second);
        let mut got = Meta::default();
        assert_eq!(api::coverage_meta_get(s.0, P, &mut got), 0);
        assert!(!got.checkout.is_null());
        assert_eq!(CStr::from_ptr(got.checkout), last);
        api::coverage_meta_clear(&mut got);
    }
}

#[derive(Default)]
struct Authorizer {
    table: Cell<Option<&'static CStr>>,
    restore: Cell<bool>,
    denied: Cell<bool>,
}

unsafe extern "C" fn authorize(
    ctx: *mut c_void,
    op: i32,
    a: Text,
    b: Text,
    _db: Text,
    _trigger: Text,
) -> i32 {
    if a.is_null() {
        return sql::SQLITE_OK;
    }
    // SAFETY: SQLite supplies a terminated name and the test retains the context.
    let (auth, name) =
        unsafe { (&*ctx.cast::<Authorizer>(), CStr::from_ptr(a)) };
    if op == sql::SQLITE_READ
        && auth.table.get().is_some_and(|t| {
            t == name
                || t == c"@schema"
                    && (name == c"sqlite_master" || name == c"sqlite_schema")
        })
    {
        auth.denied.set(true);
        return sql::SQLITE_DENY;
    }
    if op == sql::SQLITE_PRAGMA
        && !b.is_null()
        && name == c"query_only"
        && auth.restore.get()
    {
        return sql::SQLITE_DENY;
    }
    sql::SQLITE_OK
}
unsafe fn install(s: &TestStore, auth: &Authorizer) {
    // SAFETY: The caller retains auth until after store disposal.
    unsafe {
        assert_eq!(
            sql::sqlite3_set_authorizer(
                cbm_store_get_db(s.0),
                Some(authorize),
                ptr::from_ref(auth).cast_mut().cast()
            ),
            0
        );
    }
}
fn statements(s: &TestStore) -> usize {
    // SAFETY: Only this thread uses the handle while iterating prepared statements.
    unsafe {
        let db = cbm_store_get_db(s.0);
        let mut stmt = sql::sqlite3_next_stmt(db, null_mut());
        let mut n = 0;
        while !stmt.is_null() {
            n += 1;
            stmt = sql::sqlite3_next_stmt(db, stmt);
        }
        n
    }
}
#[test]
fn store_graph_digest_sql_errors_cleanup_no_mutation_and_close_discard() {
    for table in [c"@schema", c"file_hashes"] {
        let auth = Authorizer::default();
        let s = fixture(false, false);
        // SAFETY: auth outlives the store and its read scope.
        unsafe {
            install(&s, &auth);
            scoped(&s, None, -1, |scope| {
                auth.table.set(Some(table));
                let before = statements(&s);
                run(scope, b"p", ROOM, 6);
                assert_eq!(before, statements(&s));
                assert!(auth.denied.get());
            });
        }
    }
    let s = fixture(false, false);
    let changes = s.sql(Connection::total_changes);
    same(&digest(&s), &digest(&s));
    assert_eq!(s.sql(Connection::total_changes), changes);
    assert_eq!(
        integer(
            &s,
            "SELECT count(*) FROM sqlite_schema WHERE name='store_meta'"
        ),
        0
    );
    assert_eq!(
        integer(
            &s,
            "SELECT count(*) FROM projects WHERE name='p' AND indexed_at='t0'"
        ),
        1
    );
    let auth = Authorizer::default();
    let s = fixture(false, false);
    // SAFETY: auth outlives the store, which is discarded immediately after close.
    unsafe {
        install(&s, &auth);
        scoped(&s, None, -6, |scope| {
            run(scope, b"p", ROOM, 0);
            auth.restore.set(true);
        });
    }
    drop(s);
    let s = fixture(false, false);
    let mut scope = null_mut();
    // SAFETY: The scope remains allocated even after its transaction is lost.
    unsafe {
        assert_eq!(
            cbm_store_read_scope_open(s.0, None, null_mut(), &mut scope),
            0
        );
        exec(&s, "ROLLBACK");
        run(scope, b"p", ROOM, 6);
        assert!(matches!(cbm_store_read_scope_close(scope), -1 | -6));
    }
}
