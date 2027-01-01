//! The properties a stored node keeps when a repair loads it as a proxy: the
//! few that resolution reads from nodes of unchanged files.

use crate::delta_rows::Text;
use rusqlite::{Connection, Error, Row};

const GENERATED: &str = "generated";

/// A stored node as the preseed query returns it.
#[derive(Clone, Copy)]
pub(crate) struct Stored<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) qualified_name: &'a [u8],
    /// The properties that the query already picked, as a JSON object.
    pub(crate) picked: Option<&'a [u8]>,
    pub(crate) parent_class: Option<&'a [u8]>,
    /// The mark of a member that no source line declares.
    pub(crate) generated: Option<&'a [u8]>,
    pub(crate) is_test: bool,
    /// Every place of a function that its files define several times, as JSON.
    pub(crate) variants: Option<&'a [u8]>,
}

/// `name` without the project in front.
fn relative<'a>(project: &[u8], name: &'a [u8]) -> &'a [u8] {
    if project.is_empty() {
        return name;
    }
    name.strip_prefix(project)
        .and_then(|rest| rest.strip_prefix(b"."))
        .unwrap_or(name)
}

/// `value` as a JSON string. It comes out of JSON text already, so only the
/// two characters that end or escape a string need care.
fn quoted(value: &[u8]) -> Vec<u8> {
    let mut out = vec![b'"'];
    for &byte in value {
        if matches!(byte, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(byte);
    }
    out.push(b'"');
    out
}

/// `object` with one more member at its end.
fn with_member(object: &[u8], key: &str, value: &[u8]) -> Vec<u8> {
    let members = object
        .strip_prefix(b"{")
        .and_then(|rest| rest.strip_suffix(b"}"))
        .unwrap_or_default();
    let comma: &[u8] = if members.is_empty() { b"" } else { b"," };
    let key = format!("\"{key}\":");
    [b"{", members, comma, key.as_bytes(), value, b"}"].concat()
}

/// The proxy's properties, as a JSON object.
pub(crate) fn properties(project: &[u8], node: &Stored<'_>) -> Vec<u8> {
    let picked = node.picked.unwrap_or(b"{}");
    // The owner matters only where the qualified name does not show it, such
    // as a Go method's receiver.
    let owner = node.parent_class.filter(|parent| {
        relative(project, node.qualified_name)
            != [relative(project, parent), node.name].join(&b'.')
    });
    let mut props = match owner {
        None => picked.to_vec(),
        Some(parent) => {
            let owner = with_member(b"{}", "parent_class", &quoted(parent));
            match picked.strip_prefix(b"{") {
                Some(rest) if !rest.is_empty() && rest[0] != b'}' => {
                    [&owner[..owner.len() - 1], b",", rest].concat()
                }
                _ => owner,
            }
        }
    };
    if let Some(mark) = node.generated.filter(|mark| !mark.is_empty()) {
        props = with_member(&props, GENERATED, &quoted(mark));
    }
    if node.is_test {
        props = with_member(&props, "is_test", b"true");
    }
    if let Some(variants) = node.variants {
        props = with_member(&props, "variants", variants);
    }
    props
}

/// Every node that an edge can end at, with the properties that resolution
/// reads. Macros and the like are never looked up, and a large project has
/// millions of them. A resolver may still name one that is missing here. The
/// patch then finds the stored row by its qualified name.
///
/// The first case keeps what a call through an HTTP client needs, the second
/// and third what Swift overloads and extensions need, the fourth the mark that
/// keeps a call to a Rust method with several implementations weak, the fifth
/// what tells whether a Go method fits an interface, the last what a method
/// lookup in a base class needs. A generated member keeps its
/// mark, so that it stays out of the index of short names, and a test keeps its
/// verdict, so that it ranks below other code. A function keeps all its
/// places, because another function can lie inside any of them.
const PROXIES: &str = r#"SELECT id, label, name, qualified_name, file_path,
    CASE WHEN label IN ('Module','Variable')
        AND instr(properties, '"http_client"') > 0
    THEN json_object(
        'http_client', json_extract(properties, '$.http_client'),
        'http_base_url', json_extract(properties, '$.http_base_url'))
    WHEN instr(properties, '"param_default_mask"') > 0
    THEN json_object(
        'param_default_mask', json_extract(properties, '$.param_default_mask'),
        'selector_param_count',
        json_extract(properties, '$.selector_param_count'),
        'call_selector', json_extract(properties, '$.call_selector'),
        'return_type', json_extract(properties, '$.return_type'))
    WHEN instr(properties, '"swift_type_path"') > 0
        OR instr(properties, '"swift_extension"') > 0
    THEN json_object(
        'base_classes', json_extract(properties, '$.base_classes'),
        'swift_type_path', json_extract(properties, '$.swift_type_path'),
        'swift_extension', json_extract(properties, '$.swift_extension'),
        'swift_imports', json_extract(properties, '$.swift_imports'))
    WHEN label = 'Method' AND instr(properties, '"several_impls"') > 0
    THEN json_object(
        'several_impls', json_extract(properties, '$.several_impls'))
    WHEN label = 'Method' AND file_path LIKE '%.go'
        AND instr(properties, '"signature"') > 0
    THEN json_object(
        'signature', json_extract(properties, '$.signature'),
        'return_type', json_extract(properties, '$.return_type'))
    WHEN instr(properties, '"base_classes"') > 0
    THEN json_object('base_classes', json_extract(properties, '$.base_classes'))
    END,
    start_line, end_line,
    CASE WHEN label IN ('Method','Variable')
        AND instr(properties, '"parent_class"') > 0
    THEN CAST(json_extract(properties, '$.parent_class') AS TEXT) END,
    CASE WHEN label = 'Method' AND instr(properties, '"generated"') > 0
    THEN CAST(json_extract(properties, '$.generated') AS TEXT) END,
    instr(properties, '"is_test":true') > 0,
    CASE WHEN label IN ('Function','Method')
        AND instr(properties, '"variants":[') > 0
    THEN CAST(json_extract(properties, '$.variants') AS TEXT) END
    FROM nodes WHERE project = ?1 AND label NOT IN
        ('Macro','Comment','Section','Branch','Commit','Tag')
    ORDER BY id"#;

/// A stored node as the repair's graph buffer takes it.
#[derive(Debug, PartialEq)]
pub(crate) struct Proxy<'a> {
    pub(crate) id: i64,
    pub(crate) label: &'a [u8],
    pub(crate) name: &'a [u8],
    pub(crate) qualified_name: &'a [u8],
    pub(crate) file: &'a [u8],
    /// A document that names a line range binds the definition around it.
    pub(crate) lines: (i32, i32),
    pub(crate) properties: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    Sql(Error),
    /// The buffer gave this name another id than its row has. Memory and disk
    /// would then disagree on what the node is.
    Id(Vec<u8>),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Sql(error)
    }
}

pub(crate) fn bytes<'a>(
    row: &'a Row<'_>,
    column: usize,
) -> rusqlite::Result<Option<&'a [u8]>> {
    Ok(row.get_ref(column)?.as_bytes_or_null()?)
}

/// A line number. C read a missing one as 0.
pub(crate) fn line(row: &Row<'_>, column: usize) -> rusqlite::Result<i32> {
    let line: Option<i64> = row.get(column)?;
    Ok(line.unwrap_or_default() as i32)
}

/// Give every proxy to `put`, which returns the id that the node got. Returns
/// how many there were.
pub(crate) fn preseed(
    db: &Connection,
    project: &[u8],
    mut put: impl FnMut(&Proxy<'_>) -> i64,
) -> Result<usize, Failure> {
    let mut query = db.prepare(PROXIES)?;
    let mut rows = query.query([Text(project)])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let stored = Stored {
            name: bytes(row, 2)?.unwrap_or_default(),
            qualified_name: bytes(row, 3)?.unwrap_or_default(),
            picked: bytes(row, 5)?,
            parent_class: bytes(row, 8)?,
            generated: bytes(row, 9)?,
            is_test: row.get::<_, Option<bool>>(10)?.unwrap_or_default(),
            variants: bytes(row, 11)?,
        };
        let proxy = Proxy {
            id: row.get(0)?,
            label: bytes(row, 1)?.unwrap_or_default(),
            name: stored.name,
            qualified_name: stored.qualified_name,
            file: bytes(row, 4)?.unwrap_or_default(),
            lines: (line(row, 6)?, line(row, 7)?),
            properties: properties(project, &stored),
        };
        if put(&proxy) != proxy.id {
            return Err(Failure::Id(proxy.qualified_name.to_vec()));
        }
        count += 1;
    }
    Ok(count)
}

/// The definitions whose node names another file than the one that defines
/// them: the name and that file. Built-in names have no file of the project.
const SHARED: &str = "SELECT node.qualified_name, file.file_path FROM edges edge
    JOIN nodes file ON file.id = edge.source_id
    JOIN nodes node ON node.id = edge.target_id
    WHERE edge.project = ?1 AND edge.type = 'DEFINES'
        AND file.file_path <> node.file_path AND node.file_path NOT LIKE '<%'";

/// Give every one of these definitions to `visit`.
pub(crate) fn shared_definitions(
    db: &Connection,
    project: &[u8],
    mut visit: impl FnMut(&[u8], &[u8]),
) -> rusqlite::Result<()> {
    let mut query = db.prepare(SHARED)?;
    let mut rows = query.query([Text(project)])?;
    while let Some(row) = rows.next()? {
        visit(
            bytes(row, 0)?.unwrap_or_default(),
            bytes(row, 1)?.unwrap_or_default(),
        );
    }
    Ok(())
}

/// The highest node id in the whole database. All projects share one range.
pub(crate) fn max_id(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT COALESCE(MAX(id), 0) FROM nodes", [], |row| {
        row.get(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Stored<'static> = Stored {
        name: b"Reset",
        qualified_name: b"shop.order.Reset",
        picked: None,
        parent_class: None,
        generated: None,
        is_test: false,
        variants: None,
    };

    fn props(node: Stored<'_>) -> String {
        String::from_utf8(properties(b"shop", &node)).unwrap()
    }

    #[test]
    fn an_owner_is_kept_only_where_the_name_does_not_show_it() {
        let owned = |parent: &'static str| {
            props(Stored {
                parent_class: Some(parent.as_bytes()),
                ..PLAIN
            })
        };
        assert_eq!(props(PLAIN), "{}");
        assert_eq!(owned("shop.order"), "{}");
        assert_eq!(owned("order"), "{}");
        assert_eq!(
            owned("shop.order.Order"),
            r#"{"parent_class":"shop.order.Order"}"#
        );
        // Only a whole first part is the project.
        assert_eq!(owned("shopping"), r#"{"parent_class":"shopping"}"#);
        assert_eq!(owned(r#"a"\b"#), r#"{"parent_class":"a\"\\b"}"#);
    }

    #[test]
    fn every_reason_adds_its_member_in_a_fixed_order() {
        let all = Stored {
            picked: Some(br#"{"http_client":"axios"}"#),
            parent_class: Some(b"Order"),
            generated: Some(b"accessor"),
            is_test: true,
            ..PLAIN
        };
        let mark = format!(r#""{GENERATED}":"accessor""#);
        assert_eq!(
            props(all),
            format!(
                r#"{{"parent_class":"Order","http_client":"axios",{mark},"is_test":true}}"#
            )
        );
        assert_eq!(
            props(Stored {
                picked: Some(b"{}"),
                generated: None,
                ..all
            }),
            r#"{"parent_class":"Order","is_test":true}"#
        );
        assert_eq!(
            props(Stored {
                generated: Some(b""),
                ..PLAIN
            }),
            "{}"
        );
        assert_eq!(
            props(Stored {
                is_test: true,
                ..PLAIN
            }),
            r#"{"is_test":true}"#
        );
        assert_eq!(
            props(Stored {
                variants: Some(br#"[{"start_line":1}]"#),
                ..PLAIN
            }),
            r#"{"variants":[{"start_line":1}]}"#
        );
    }

    fn stored() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes (id INTEGER PRIMARY KEY, project TEXT,
                label TEXT, name TEXT, qualified_name TEXT, file_path TEXT,
                start_line INTEGER, end_line INTEGER, properties TEXT);
            INSERT INTO nodes VALUES
                (3, 'shop', 'Method', 'Reset', 'shop.order.Reset', 'order.go',
                    4, 9, '{"parent_class":"shop.order.Order","is_test":true}'),
                (4, 'shop', 'Macro', 'MAX', 'shop.MAX', 'a.h', 1, 1, '{}'),
                (5, 'shop', 'Function', 'run', 'shop.run', NULL, NULL, NULL,
                    '{"parent_class":"ignored","generated":"ignored"}'),
                (9, 'other', 'Function', 'far', 'other.far', 'f', 1, 1, '{}');"#,
        )
        .unwrap();
        db
    }

    #[test]
    fn proxies_come_in_id_order_and_leave_out_what_nobody_looks_up() {
        let db = stored();
        let mut seen = Vec::new();
        let count = preseed(&db, b"shop", |proxy| {
            seen.push((
                proxy.id,
                proxy.file.to_vec(),
                proxy.lines,
                String::from_utf8(proxy.properties.clone()).unwrap(),
            ));
            proxy.id
        });
        assert_eq!(count, Ok(2));
        let owner = r#"{"parent_class":"shop.order.Order","is_test":true}"#;
        assert_eq!(
            seen,
            [
                (3, b"order.go".to_vec(), (4, 9), owner.to_owned()),
                (5, Vec::new(), (0, 0), "{}".to_owned()),
            ]
        );
        assert_eq!(max_id(&db), Ok(9));
    }

    #[test]
    fn a_shared_name_comes_with_each_file_that_its_node_does_not_name() {
        let db = stored();
        db.execute_batch(
            r#"INSERT INTO nodes VALUES
                (20, 'shop', 'File', 'shop.ts', 'shop.ts', 'shop.ts', 1, 9, '{}'),
                (21, 'shop', 'File', 'shop.py', 'shop.py', 'shop.py', 1, 9, '{}'),
                (22, 'shop', 'Function', 'price', 'shop.price', 'shop.ts', 1, 2, '{}'),
                (23, 'shop', 'Class', 'str', 'builtins.str', '<python>', 1, 1, '{}');
            CREATE TABLE edges (project TEXT, source_id INTEGER,
                target_id INTEGER, type TEXT);
            INSERT INTO edges VALUES
                ('shop', 20, 22, 'DEFINES'), ('shop', 21, 22, 'DEFINES'),
                ('shop', 21, 3, 'USAGE'), ('shop', 21, 23, 'DEFINES'),
                ('other', 21, 3, 'DEFINES');"#,
        )
        .unwrap();
        let mut seen = Vec::new();
        shared_definitions(&db, b"shop", |name, file| {
            seen.push((name.to_vec(), file.to_vec()));
        })
        .unwrap();
        assert_eq!(seen, [(b"shop.price".to_vec(), b"shop.py".to_vec())]);
    }

    #[test]
    fn a_method_with_several_implementations_keeps_its_mark() {
        let db = stored();
        db.execute_batch(
            r#"UPDATE nodes SET properties =
                '{"base_classes":["B"],"several_impls":"From<A>"}'
                WHERE id IN (3, 5)"#,
        )
        .unwrap();
        let mut seen = Vec::new();
        let count = preseed(&db, b"shop", |proxy| {
            seen.push(String::from_utf8(proxy.properties.clone()).unwrap());
            proxy.id
        });
        assert_eq!(count, Ok(2));
        // Only a method can have the mark.
        let expected = [
            r#"{"several_impls":"From<A>"}"#,
            r#"{"base_classes":["B"]}"#,
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn another_id_or_unreadable_properties_stop_the_load() {
        let db = stored();
        assert_eq!(
            preseed(&db, b"shop", |_| 3),
            Err(Failure::Id(b"shop.run".to_vec()))
        );
        db.execute_batch(
            r#"UPDATE nodes SET properties = '{"base_classes"' WHERE id = 5"#,
        )
        .unwrap();
        let failed = preseed(&db, b"shop", |proxy| proxy.id);
        assert!(matches!(failed, Err(Failure::Sql(_))));
    }
}
