//! The activity journal, `activity.db`: daemon log lines, frontend log
//! entries and agent events. It is separate from the graph indexes, so a
//! reindex never erases it. Callers serialize one connection; other processes
//! wait on SQLite's own locks.

use std::path::Path;
use std::time::Duration;

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction,
    TransactionBehavior, params,
};

use crate::decorator_tags::json::{Value, parse, write_str, write_value};

const AGENT_CAP: i64 = 10_000;
const LOG_NORMAL_CAP: i64 = 3000;
const LOG_ERROR_CAP: i64 = 2000;
const EVENT_MAX: usize = 16_384;
const SCHEMA_VERSION: i32 = 4;
/// Longest daemon line and frontend record the journal stores.
const DAEMON_LINE_MAX: usize = 8192;
const FRONTEND_LINE_MAX: usize = 131_072;
/// C read names, projects and sources into `char[256]`.
const NAME_MAX: usize = 255;
const EVENT_KEY_MAX: usize = 511;
const TAIL_BYTES_MAX: usize = 256 * 1024;
const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
pub(super) const WARN: i32 = 2;

/// The journal could not answer: a SQLite failure, or stored text that is
/// not UTF-8 and so cannot go into a JSON reply.
#[derive(Debug)]
pub(super) struct Unavailable;

impl From<rusqlite::Error> for Unavailable {
    fn from(_: rusqlite::Error) -> Self {
        Self
    }
}

type Result<T> = std::result::Result<T, Unavailable>;

// An additive, versioned migration. The transaction stays open for the
// column checks that follow.
const SCHEMA: &str = "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS activity_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
INSERT OR IGNORE INTO activity_meta VALUES('generation',lower(hex(randomblob(16))));
CREATE TABLE IF NOT EXISTS agent_events(
id INTEGER PRIMARY KEY AUTOINCREMENT,project TEXT NOT NULL,run TEXT NOT NULL,
seq INTEGER NOT NULL,payload TEXT NOT NULL,UNIQUE(project,run,seq));
CREATE INDEX IF NOT EXISTS agent_events_project ON agent_events(project,id);
CREATE TABLE IF NOT EXISTS agent_retention(project TEXT PRIMARY KEY,pruned_through INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS agent_retired(project TEXT NOT NULL,run TEXT NOT NULL,max_seq INTEGER NOT NULL,PRIMARY KEY(project,run));
CREATE TABLE IF NOT EXISTS ui_log_retired(session TEXT PRIMARY KEY,max_seq INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS daemon_logs(id INTEGER PRIMARY KEY AUTOINCREMENT,
ts TEXT NOT NULL,level INTEGER NOT NULL,source TEXT NOT NULL,message TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS daemon_logs_level ON daemon_logs(level,id);";

const ADD_ORIGIN: &str =
    "ALTER TABLE daemon_logs ADD COLUMN origin TEXT NOT NULL DEFAULT 'daemon';
UPDATE daemon_logs SET origin='frontend' WHERE CASE WHEN json_valid(message) THEN
json_type(message,'$.received')='text' AND json_type(message,'$.page')='text' AND
json_type(message,'$.session')='text' ELSE 0 END";

const FINISH_SCHEMA: &str = "CREATE INDEX IF NOT EXISTS daemon_logs_origin ON daemon_logs(origin,id);
CREATE UNIQUE INDEX IF NOT EXISTS daemon_logs_event_key ON daemon_logs(event_key);
CREATE INDEX IF NOT EXISTS daemon_logs_project ON daemon_logs(project,level,id);
PRAGMA user_version=4; COMMIT";

pub(super) fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, open_flags())?;
    prepare(&db, path)?;
    Ok(db)
}

pub(super) fn open_flags() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_FULL_MUTEX
}

/// Set up a connection to the journal at `path` and migrate its schema. The
/// caller closes the connection on failure, which ends the transaction.
pub(super) fn prepare(db: &Connection, path: &Path) -> Result<()> {
    #[cfg(unix)]
    if path != Path::new(":memory:") {
        use std::os::unix::fs::PermissionsExt;
        let owner_only = std::fs::Permissions::from_mode(0o600);
        let _ = std::fs::set_permissions(path, owner_only);
    }
    #[cfg(not(unix))]
    let _ = path;
    db.busy_timeout(Duration::from_secs(1))?;
    let version = db.query_row("PRAGMA user_version", [], |row| row.get(0));
    if version.unwrap_or(0) > SCHEMA_VERSION {
        return Err(Unavailable);
    }
    db.execute_batch(SCHEMA)?;
    let columns = db
        .prepare("PRAGMA table_info(daemon_logs)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for (column, sql) in [
        (
            "event_key",
            "ALTER TABLE daemon_logs ADD COLUMN event_key TEXT",
        ),
        ("project", "ALTER TABLE daemon_logs ADD COLUMN project TEXT"),
        ("origin", ADD_ORIGIN),
    ] {
        if !columns.iter().any(|name| name == column) {
            db.execute_batch(sql)?;
        }
    }
    db.execute_batch(FINISH_SCHEMA)?;
    Ok(())
}

/// Text bound byte for byte: log lines need not be UTF-8.
fn text(bytes: &[u8]) -> ToSqlOutput<'_> {
    ToSqlOutput::Borrowed(ValueRef::Text(bytes))
}

/// A text column up to its first NUL, as `sqlite3_column_text` reads in C.
fn column<'a>(row: &'a Row<'_>, index: usize) -> Result<&'a [u8]> {
    let bytes = row.get_ref(index)?.as_bytes().map_err(|_| Unavailable)?;
    Ok(c_prefix(bytes))
}

pub(super) fn c_prefix(bytes: &[u8]) -> &[u8] {
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

pub(super) fn cut(bytes: &[u8], max: usize) -> &[u8] {
    &bytes[..bytes.len().min(max)]
}

/// The text of a string member as C reads it, or empty.
pub(super) fn field<'a>(object: Option<&'a Value>, key: &str) -> &'a [u8] {
    object
        .and_then(|object| object.get(key))
        .and_then(Value::as_str)
        .map_or(b"", |text| c_prefix(text.as_bytes()))
}

fn json_text(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes).map_err(|_| Unavailable)?;
    Ok(Value::Str(text.to_owned()))
}

fn json(members: Vec<(&str, Value)>) -> Vec<u8> {
    let members = members
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    let mut out = Vec::new();
    write_value(&mut out, &Value::Object(members));
    out
}

/// Run `body` in a savepoint, which a failure rolls back.
fn savepoint<T>(
    db: &Connection,
    name: &str,
    body: impl FnOnce() -> Result<T>,
) -> Result<T> {
    db.execute_batch(&format!("SAVEPOINT {name}"))?;
    let result = body().and_then(|value| {
        db.execute_batch(&format!("RELEASE {name}"))?;
        Ok(value)
    });
    if result.is_err() {
        let _ = db.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
    }
    result
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\r' | b'\n' | b'\t')
}

/// The project a producer named: a top-level JSON member, or a `project=`
/// atom of a `level=...` line. Never inferred from a URL, path or message.
fn log_project<'a>(root: Option<&'a Value>, line: &'a [u8]) -> Option<&'a [u8]> {
    let project = if root.is_some() {
        field(root, "project")
    } else if line.starts_with(b"level=") {
        line.split(|&byte| is_space(byte))
            .filter_map(|atom| atom.strip_prefix(b"project="))
            .find(|project| !project.is_empty())?
    } else {
        return None;
    };
    (1..=NAME_MAX).contains(&project.len()).then_some(project)
}

fn log_level(root: Option<&Value>, line: &[u8]) -> i32 {
    let any = |prefixes: &[&[u8]]| {
        prefixes.iter().any(|prefix| line.starts_with(prefix))
    };
    match field(root, "level") {
        b"error" => 3,
        b"warn" => WARN,
        b"debug" => 0,
        b"" if any(&[b"level=error ", b"ui.error "]) => 3,
        b"" if any(&[b"level=warn ", b"ui.warn "]) => WARN,
        b"" if any(&[b"level=debug "]) => 0,
        _ => 1,
    }
}

fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
}

fn log_source<'a>(root: Option<&'a Value>, line: &'a [u8]) -> &'a [u8] {
    let named = [field(root, "msg"), field(root, "source")];
    let source: &[u8] =
        if let Some(tag) = named.into_iter().find(|tag| !tag.is_empty()) {
            tag
        } else if let Some(at) = find(line, b"msg=") {
            line[at + b"msg=".len()..]
                .split(|byte| matches!(byte, b' ' | b'\r' | b'\n'))
                .next()
                .unwrap_or_default()
        } else if find(line, b"[ui/").is_some() {
            b"frontend"
        } else {
            b"daemon"
        };
    cut(source, NAME_MAX)
}

/// Who wrote a journal record.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Origin {
    Daemon,
    /// A bounded JSON record from `POST /api/ui-log`.
    Frontend,
    /// A frontend record from an old `ui.log`. Its project is unknown.
    Import,
}

/// Store one record. Returns false for a duplicate of a stored or expired
/// frontend entry.
pub(super) fn insert(
    db: &Connection,
    line: &[u8],
    origin: Origin,
) -> Result<bool> {
    let frontend = origin != Origin::Daemon;
    let doc = parse(line);
    let root = doc.as_ref();
    let is_object = matches!(root, Some(Value::Object(_)));
    if frontend && (!is_object || line.len() > FRONTEND_LINE_MAX) {
        return Err(Unavailable);
    }
    let level = log_level(root, line);
    let message = if frontend {
        line
    } else {
        cut(line, DAEMON_LINE_MAX)
    };
    let session = field(root, "session");
    let seq = root
        .and_then(|root| root.get("seq"))
        .and_then(Value::integer)
        .filter(|_| !session.is_empty());
    let key = seq.map(|seq| {
        let key = [
            format!("{}:", session.len()).as_bytes(),
            session,
            format!(":{seq}").as_bytes(),
        ]
        .concat();
        cut(&key, EVENT_KEY_MAX).to_vec()
    });
    let project = match origin {
        Origin::Import => None,
        _ => log_project(root, line),
    };
    let received = Some(field(root, "received"))
        .filter(|received| frontend && !received.is_empty());
    let retry = seq.filter(|_| frontend);
    let changed = db.execute(
        "INSERT INTO daemon_logs(ts,level,source,message,event_key,project,origin) \
         SELECT coalesce(?6,strftime('%Y-%m-%dT%H:%M:%fZ','now')),?1,?2,?3,?4,?5,?7 \
         WHERE ?8 IS NULL OR NOT EXISTS(SELECT 1 FROM ui_log_retired WHERE session=?8 \
         AND max_seq>=?9) \
         ON CONFLICT(event_key) DO UPDATE SET message=excluded.message,origin='frontend' \
         WHERE daemon_logs.origin='daemon' AND excluded.origin='frontend'",
        params![
            level,
            text(log_source(root, line)),
            text(message),
            key.as_deref().map(text),
            project.map(text),
            received.map(text),
            if frontend { "frontend" } else { "daemon" },
            retry.map(|_| text(session)),
            retry,
        ],
    )?;
    // Errors and warnings keep their own capacity, whatever routine traffic
    // the journal takes.
    if changed > 0 {
        prune_logs(db, level >= WARN)?;
    }
    Ok(changed > 0)
}

/// Drop the oldest records over the cap. Their frontend sequence numbers are
/// retired with them, so a delayed retry cannot bring an old entry back.
fn prune_logs(db: &Connection, priority: bool) -> Result<()> {
    let (side, cap) = if priority {
        (">=2", LOG_ERROR_CAP)
    } else {
        ("<2", LOG_NORMAL_CAP)
    };
    let cutoff: Option<i64> = db
        .query_row(
            &format!(
                "SELECT id FROM daemon_logs WHERE level{side} \
                 ORDER BY id DESC LIMIT 1 OFFSET {cap}"
            ),
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(cutoff) = cutoff else {
        return Ok(());
    };
    savepoint(db, "prune_logs", || {
        db.execute(
            "INSERT INTO ui_log_retired(session,max_seq) \
             SELECT json_extract(message,'$.session'),max(json_extract(message,'$.seq')) \
             FROM daemon_logs WHERE id<=?1 AND (level>=2)=?2 AND origin='frontend' AND \
             CASE WHEN json_valid(message) THEN json_type(message,'$.session')='text' AND \
             length(json_extract(message,'$.session'))>0 AND json_type(message,'$.seq')='integer' \
             ELSE 0 END GROUP BY json_extract(message,'$.session') \
             ON CONFLICT(session) DO UPDATE SET max_seq=max(max_seq,excluded.max_seq)",
            params![cutoff, priority],
        )?;
        db.execute(
            "DELETE FROM daemon_logs WHERE id<=?1 AND (level>=2)=?2",
            params![cutoff, priority],
        )?;
        Ok(())
    })
}

/// The export files named by `GET /api/ui-log`.
pub(super) struct TailPaths<'a> {
    pub(super) journal: &'a [u8],
    pub(super) export: &'a [u8],
    pub(super) previous: Option<&'a [u8]>,
}

/// The newest frontend records, oldest first, as their original JSON lines.
/// Both the row count and the bytes are bounded.
pub(super) fn ui_tail(
    db: &Connection,
    limit: i32,
    paths: &TailPaths<'_>,
) -> Result<Vec<u8>> {
    let limit = if (1..=1000).contains(&limit) {
        limit
    } else {
        200
    };
    let (total, bytes, import_partial, mut lines) = savepoint(
        db,
        "ui_tail",
        || {
            let (total, bytes): (i64, i64) = db.query_row(
                "SELECT COUNT(*),coalesce(SUM(length(CAST(message AS BLOB))),0) FROM daemon_logs \
                 WHERE origin='frontend'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let import: Option<String> = db
                .query_row(
                    "SELECT value FROM activity_meta WHERE key='ui_legacy_import'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            let mut statement = db.prepare(
                "SELECT message FROM daemon_logs WHERE origin='frontend' ORDER BY id DESC LIMIT ?1",
            )?;
            let mut rows = statement.query([limit])?;
            let mut lines = Vec::new();
            let mut emitted = 0;
            while let Some(row) = rows.next()? {
                let message = column(row, 0)?;
                if emitted + message.len() > TAIL_BYTES_MAX {
                    break;
                }
                let end = message
                    .iter()
                    .rposition(|byte| !matches!(byte, b'\n' | b'\r'))
                    .map_or(0, |last| last + 1);
                lines.push(message[..end].to_vec());
                emitted += end;
            }
            Ok((total, bytes, import.as_deref() == Some("bounded"), lines))
        },
    )?;
    lines.reverse();
    let partial = import_partial || total > lines.len() as i64;
    let mut members = vec![
        ("path", json_text(paths.journal)?),
        ("export_path", json_text(paths.export)?),
    ];
    if let Some(previous) = paths.previous {
        members.push(("previous_path", json_text(previous)?));
    }
    let lines = lines
        .iter()
        .map(|line| json_text(line))
        .collect::<Result<_>>()?;
    members.extend([
        ("source", Value::Str("sqlite".into())),
        ("persistent", Value::Bool(true)),
        ("size_bytes", Value::Signed(bytes)),
        ("total", Value::Signed(total)),
        ("partial", Value::Bool(partial)),
        ("legacy_import_partial", Value::Bool(import_partial)),
        ("routine_retention", Value::Signed(LOG_NORMAL_CAP)),
        ("priority_retention", Value::Signed(LOG_ERROR_CAP)),
        ("lines", Value::Array(lines)),
    ]);
    Ok(json(members))
}

/// Why `ingest` stored nothing.
#[derive(Debug)]
pub(super) enum IngestError {
    Invalid,
    Unavailable,
}

impl From<rusqlite::Error> for IngestError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

/// The members of an event that are stored. Tool responses never are.
const EVENT_FIELDS: [&str; 13] = [
    "ts",
    "agent",
    "run",
    "seq",
    "phase",
    "tool",
    "path",
    "lines",
    "detail",
    "intent",
    "source",
    "replay",
    "ts_recorded",
];

fn valid_event(event: &Value) -> bool {
    let named = |key| (1..=NAME_MAX).contains(&field(Some(event), key).len());
    let seq = event.get("seq").and_then(Value::integer);
    let ts = match event.get("ts") {
        Some(&Value::Unsigned(ts)) => ts as f64,
        Some(&Value::Signed(ts)) => ts as f64,
        Some(&Value::Real(ts)) => ts,
        _ => return false,
    };
    named("run")
        && named("agent")
        && named("tool")
        && seq.is_some_and(|seq| (0..=9_007_199_254_740_991).contains(&seq))
        && (0.0..=8.64e15).contains(&ts)
        && matches!(field(Some(event), "phase"), b"start" | b"end")
}

fn event_payload(event: &Value) -> Vec<u8> {
    let mut out = vec![b'{'];
    for key in EVENT_FIELDS {
        if let Some(value) = event.get(key) {
            if out.len() > 1 {
                out.push(b',');
            }
            write_str(&mut out, key.as_bytes());
            out.push(b':');
            write_value(&mut out, value);
        }
    }
    out.push(b'}');
    out
}

/// Store a batch of agent events. The batch is stored whole or not at all.
pub(super) fn ingest(
    db: &Connection,
    body: &[u8],
) -> std::result::Result<Vec<u8>, IngestError> {
    let root = parse(body);
    let root = root.as_ref();
    let Some(Value::Array(events)) = root.and_then(|root| root.get("events"))
    else {
        return Err(IngestError::Invalid);
    };
    let project = field(root, "project");
    if events.len() > 100
        || project.len() > NAME_MAX
        || !events.iter().all(valid_event)
    {
        return Err(IngestError::Invalid);
    }
    let transaction =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let mut accepted = 0;
    for event in events {
        let payload = event_payload(event);
        if payload.len() > EVENT_MAX {
            return Err(IngestError::Unavailable);
        }
        accepted += transaction.execute(
            "INSERT OR IGNORE INTO agent_events(project,run,seq,payload) SELECT ?1,?2,?3,?4 \
             WHERE NOT EXISTS(SELECT 1 FROM agent_retired WHERE project=?1 AND run=?2 AND \
             max_seq>=?3)",
            params![
                text(project),
                text(field(Some(event), "run")),
                event.get("seq").and_then(Value::integer),
                text(&payload),
            ],
        )?;
    }
    transaction.execute_batch(
        "INSERT INTO agent_retired SELECT project,run,max(seq) FROM agent_events \
         WHERE id <= (SELECT id FROM agent_events ORDER BY id DESC LIMIT 1 OFFSET 10000) \
         GROUP BY project,run \
         ON CONFLICT(project,run) DO UPDATE SET max_seq=max(max_seq,excluded.max_seq);\
         INSERT INTO agent_retention SELECT project,max(id) FROM agent_events \
         WHERE id <= (SELECT id FROM agent_events ORDER BY id DESC LIMIT 1 \
         OFFSET 10000) GROUP BY project \
         ON CONFLICT(project) DO UPDATE SET \
         pruned_through=max(pruned_through,excluded.pruned_through);\
         DELETE FROM agent_events WHERE id <= (SELECT id FROM agent_events ORDER \
         BY id DESC LIMIT 1 OFFSET 10000);",
    )?;
    transaction.commit()?;
    Ok(json(vec![
        ("accepted", Value::Unsigned(accepted as u64)),
        (
            "duplicates",
            Value::Unsigned((events.len() - accepted) as u64),
        ),
    ]))
}

fn generation(db: &Connection) -> Result<Value> {
    db.query_row(
        "SELECT value FROM activity_meta WHERE key='generation'",
        [],
        |row| Ok(column(row, 0).and_then(json_text)),
    )?
}

/// One page of a project's agent events after a cursor.
pub(super) fn agents(
    db: &Connection,
    project: &[u8],
    mut after: i64,
    limit: i32,
) -> Result<Vec<u8>> {
    let limit = if (1..=500).contains(&limit) {
        limit
    } else {
        200
    };
    let generation = generation(db)?;
    let (oldest, newest, count): (i64, i64, i64) = db.query_row(
        "SELECT coalesce(min(id),0),coalesce(max(id),0),count(*) FROM \
         agent_events WHERE project=?1",
        [text(project)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let pruned: i64 = db
        .query_row(
            "SELECT pruned_through FROM agent_retention WHERE project=?1",
            [text(project)],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let reset = after > newest && newest > 0;
    if reset {
        after = 0;
    }
    let mut statement = db.prepare(
        "SELECT id,payload FROM agent_events WHERE project=?1 AND id>?2 ORDER BY id LIMIT ?3",
    )?;
    let mut rows = statement.query(params![text(project), after, limit])?;
    let mut events = Vec::new();
    let mut cursor = after;
    while let Some(row) = rows.next()? {
        cursor = row.get(0)?;
        events.extend(parse(column(row, 1)?));
    }
    Ok(json(vec![
        ("events", Value::Array(events)),
        ("generation", generation),
        ("cursor", Value::Signed(cursor)),
        ("oldest_cursor", Value::Signed(oldest)),
        ("retained", Value::Signed(count)),
        ("retention_limit", Value::Signed(AGENT_CAP)),
        ("has_more", Value::Bool(cursor < newest)),
        ("reset", Value::Bool(reset)),
        ("truncated", Value::Bool(pruned > after)),
    ]))
}

/// Which log records a page covers. The filters apply before the limit, the
/// cursor and the counts.
pub(super) struct LogFilter<'a> {
    /// Records after this id, oldest first. Negative asks for the newest.
    pub(super) after: i64,
    pub(super) limit: i32,
    pub(super) min_level: i32,
    pub(super) project: Option<&'a [u8]>,
    /// Only records with no known project.
    pub(super) unattributed: bool,
    pub(super) query: &'a [u8],
}

/// `ui.<level> <source>: <message>`, the text form of a frontend entry.
pub(super) fn frontend_line(
    level: &str,
    source: &[u8],
    message: &[u8],
) -> Vec<u8> {
    [
        b"ui.",
        level.as_bytes(),
        b" ",
        cut(source, 48),
        b": ",
        cut(message, 400),
    ]
    .concat()
}

pub(super) fn logs(db: &Connection, filter: &LogFilter<'_>) -> Result<Vec<u8>> {
    let &LogFilter {
        after,
        min_level,
        project,
        unattributed,
        query,
        ..
    } = filter;
    let limit = if (1..=500).contains(&filter.limit) {
        filter.limit
    } else {
        100
    };
    let generation = generation(db)?;
    let sql = if after >= 0 {
        "SELECT id,ts,level,source,message,project FROM daemon_logs WHERE id>?1 AND \
         level>=?2 AND (?4 IS NULL OR project=?4) AND (?5=0 OR project IS NULL) \
         AND instr(lower(ts||' '||source||' '||message||' '||coalesce(project,'')),lower(?6))>0 \
         ORDER BY id LIMIT ?3"
    } else {
        "SELECT * FROM (SELECT id,ts,level,source,message,project FROM daemon_logs \
         WHERE level>=?2 AND (?4 IS NULL OR project=?4) AND (?5=0 OR project IS NULL) \
         AND instr(lower(ts||' '||source||' '||message||' '||coalesce(project,'')),lower(?6))>0 \
         ORDER BY id DESC LIMIT ?3) ORDER BY id"
    };
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query(params![
        after,
        min_level,
        limit,
        project.map(text),
        unattributed,
        text(query),
    ])?;
    let mut cursor = after.max(0);
    let mut records = Vec::new();
    let mut lines = Vec::new();
    while let Some(row) = rows.next()? {
        cursor = row.get(0)?;
        let level = usize::try_from(row.get::<_, i64>(2)?)
            .ok()
            .and_then(|level| LEVELS.get(level))
            .ok_or(Unavailable)?;
        let message = column(row, 4)?;
        let owner = match row.get_ref(5)? {
            ValueRef::Null => Value::Null,
            _ => json_text(column(row, 5)?)?,
        };
        let entry = parse(message);
        let entry = entry.as_ref();
        lines.push(if field(entry, "session").is_empty() {
            json_text(message)?
        } else {
            json_text(&frontend_line(
                level,
                field(entry, "source"),
                field(entry, "message"),
            ))?
        });
        records.push(Value::Object(vec![
            ("id".into(), Value::Signed(cursor)),
            ("ts".into(), json_text(column(row, 1)?)?),
            ("level".into(), Value::Str((*level).into())),
            ("source".into(), json_text(column(row, 3)?)?),
            ("message".into(), json_text(message)?),
            ("project".into(), owner),
        ]));
    }
    let (total, oldest, newest): (i64, i64, i64) = db.query_row(
        "SELECT count(*),coalesce(min(id),0),coalesce(max(id),0) FROM \
         daemon_logs WHERE level>=?1 AND (?2 IS NULL OR project=?2) AND \
         (?3=0 OR project IS NULL) AND \
         instr(lower(ts||' '||source||' '||message||' '||coalesce(project,'')),lower(?4))>0",
        params![min_level, project.map(text), unattributed, text(query)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let scope = match (project, unattributed) {
        (Some(_), _) => "project",
        (None, true) => "unattributed",
        (None, false) => "daemon",
    };
    Ok(json(vec![
        ("generation", generation),
        ("records", Value::Array(records)),
        ("lines", Value::Array(lines)),
        ("scope", Value::Str(scope.into())),
        ("project", project.map_or(Ok(Value::Null), json_text)?),
        ("query", json_text(query)?),
        ("cursor", Value::Signed(cursor)),
        (
            "retention_limit",
            Value::Signed(LOG_NORMAL_CAP + LOG_ERROR_CAP),
        ),
        ("persistent", Value::Bool(true)),
        ("total", Value::Signed(total)),
        ("oldest_cursor", Value::Signed(oldest)),
        ("has_more", Value::Bool(cursor < newest)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atoms_name_the_project_of_a_text_line() {
        let long = format!("level=info project={} project=b", "p".repeat(256));
        for (line, expected) in [
            ("level=info project=a", Some("a")),
            ("level=info project= project=b", Some("b")),
            ("level=info\tproject=a\r\n", Some("a")),
            ("level=info path=project=a", None),
            ("ui.error project=a", None),
            // The first name decides, even when it is too long to keep.
            (long.as_str(), None),
        ] {
            assert_eq!(
                log_project(None, line.as_bytes()),
                expected.map(str::as_bytes),
                "{line}"
            );
        }
    }

    #[test]
    fn a_failed_batch_stores_nothing() {
        let db = open(Path::new(":memory:")).unwrap();
        let event = |seq: u32, detail: &str| {
            format!(
                r#"{{"ts":1,"agent":"a","run":"r","seq":{seq},"phase":"end","tool":"t","detail":"{detail}"}}"#
            )
        };
        let batch =
            |events: &str| format!(r#"{{"project":"p","events":[{events}]}}"#);
        let over = event(2, &"d".repeat(EVENT_MAX));
        let body = batch(&format!("{},{over}", event(1, "")));
        assert!(matches!(
            ingest(&db, body.as_bytes()),
            Err(IngestError::Unavailable)
        ));
        let reply = ingest(&db, batch(&event(1, "")).as_bytes()).unwrap();
        assert_eq!(reply, br#"{"accepted":1,"duplicates":0}"#);
    }
}
