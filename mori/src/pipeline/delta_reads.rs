//! Read what a repair needs from the staged rows of unchanged files.

use crate::delta_rows::Text;
use rusqlite::{Connection, Result, Row};

/// One row of an env join input: ids first, then texts, both in the order of
/// the query's columns.
#[derive(Debug, PartialEq)]
pub(crate) struct Input<const IDS: usize, const TEXTS: usize> {
    pub(crate) ids: [i64; IDS],
    pub(crate) texts: [Vec<u8>; TEXTS],
}

/// What unchanged files hold for the env join.
#[derive(Debug, PartialEq)]
pub(crate) struct EnvJoinBase {
    /// A Dockerfile's module, its file and its properties.
    pub(crate) sets: Vec<Input<1, 2>>,
    /// The user of an image, the image and the edge's properties.
    pub(crate) images: Vec<Input<2, 1>>,
    /// The reader of a variable, its file and the variable's name.
    pub(crate) readers: Vec<Input<1, 2>>,
}

/// A text column. C read a missing value as an empty string.
fn text(row: &Row<'_>, column: usize) -> Result<Vec<u8>> {
    Ok(row
        .get_ref(column)?
        .as_bytes_or_null()?
        .unwrap_or_default()
        .to_vec())
}

fn inputs<const IDS: usize, const TEXTS: usize>(
    db: &Connection,
    project: &[u8],
    sql: &str,
) -> Result<Vec<Input<IDS, TEXTS>>> {
    db.prepare(sql)?
        .query_map([Text(project)], |row| {
            let mut input = Input {
                ids: [0; IDS],
                texts: std::array::from_fn(|_| Vec::new()),
            };
            for (i, id) in input.ids.iter_mut().enumerate() {
                *id = row.get(i)?;
            }
            for (i, value) in input.texts.iter_mut().enumerate() {
                *value = text(row, IDS + i)?;
            }
            Ok(input)
        })?
        .collect()
}

pub(crate) fn envjoin_base(
    db: &Connection,
    project: &[u8],
) -> Result<EnvJoinBase> {
    Ok(EnvJoinBase {
        sets: inputs(
            db,
            project,
            r#"SELECT id, file_path, properties FROM nodes
            WHERE project = ?1 AND label = 'Module'
            AND instr(properties, '"image_files"') > 0 ORDER BY id"#,
        )?,
        images: inputs(
            db,
            project,
            r#"SELECT source_id, target_id, properties FROM edges
            WHERE project = ?1 AND type = 'USAGE'
            AND instr(properties, '"ref":"image"') > 0 ORDER BY id"#,
        )?,
        readers: inputs(
            db,
            project,
            r#"SELECT e.source_id, s.file_path, t.name FROM edges e
            JOIN nodes s ON s.id = e.source_id
            JOIN nodes t ON t.id = e.target_id
            WHERE e.project = ?1 AND e.type = 'CONFIGURES'
            AND instr(e.properties, '"strategy":"env_access"') > 0
            ORDER BY e.id"#,
        )?,
    })
}

/// The non-null values of the first column. Like C, a row that cannot be read
/// ends the list without an error. A repair takes a failed list of declared
/// builds as empty, so an error here would lose the names already found.
fn strings(db: &Connection, project: &[u8], sql: &str) -> Result<Vec<Vec<u8>>> {
    let mut query = db.prepare(sql)?;
    let mut rows = query.query([Text(project)])?;
    let mut found = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        if let Some(value) = row.get_ref(0)?.as_bytes_or_null()? {
            found.push(value.to_vec());
        }
    }
    Ok(found)
}

/// The files that declare a build.
pub(crate) fn build_decl_files(
    db: &Connection,
    project: &[u8],
) -> Result<Vec<Vec<u8>>> {
    strings(
        db,
        project,
        "SELECT file_path FROM nodes WHERE project = ?1 AND label = 'File' \
         AND json_extract(properties, '$.declares_build') = 1",
    )
}

/// The images that belong to a component.
pub(crate) fn image_components(
    db: &Connection,
    project: &[u8],
) -> Result<Vec<Vec<u8>>> {
    strings(
        db,
        project,
        "SELECT qualified_name FROM nodes WHERE project = ?1 \
         AND label = 'Image' \
         AND json_extract(properties, '$.component') IS NOT NULL \
         ORDER BY qualified_name",
    )
}

/// Whether `holds` accepts the properties of any module that lists the files
/// of an image.
pub(crate) fn any_image_files(
    db: &Connection,
    project: &[u8],
    mut holds: impl FnMut(&[u8]) -> bool,
) -> Result<bool> {
    let modules: Vec<Input<0, 1>> = inputs(
        db,
        project,
        r#"SELECT properties FROM nodes WHERE project = ?1
        AND label = 'Module' AND instr(properties, '"image_files"') > 0"#,
    )?;
    Ok(modules.iter().any(|module| holds(&module.texts[0])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE nodes (id INTEGER PRIMARY KEY, project TEXT,
                label TEXT, name TEXT, qualified_name TEXT, file_path TEXT,
                properties TEXT);
            CREATE TABLE edges (id INTEGER PRIMARY KEY, project TEXT,
                source_id INTEGER, target_id INTEGER, type TEXT,
                properties TEXT);
            INSERT INTO nodes VALUES
                (1, 'p', 'Module', 'm', 'm', 'Dockerfile', '{"image_files":["a"]}'),
                (2, 'p', 'Module', 'n', 'n', 'n.py', '{}'),
                (3, 'p', 'Image', 'web', 'z.web', NULL, '{"component":"web"}'),
                (4, 'p', 'Image', 'api', 'a.api', NULL, '{"component":"api"}'),
                (5, 'p', 'Image', 'base', 'base', NULL, '{}'),
                (6, 'p', 'EnvVar', 'PORT', 'env.PORT', '', '{}'),
                (7, 'p', 'File', 'b', 'b', 'go.mod', '{"declares_build":true}'),
                (8, 'p', 'File', 'c', 'c', NULL, '{"declares_build":true}'),
                (9, 'q', 'Module', 'o', 'o', 'o', '{"image_files":["o"]}');
            INSERT INTO edges VALUES
                (1, 'p', 1, 3, 'USAGE', '{"ref":"image"}'),
                (2, 'p', 1, 3, 'USAGE', '{}'),
                (3, 'p', 3, 6, 'CONFIGURES', '{"strategy":"env_access"}'),
                (4, 'p', 2, 6, 'CONFIGURES', '{"strategy":"env_access"}'),
                (5, 'p', 2, 6, 'CONFIGURES', '{"strategy":"env_read"}');"#,
        )
        .unwrap();
        db
    }

    fn input<const I: usize, const T: usize>(
        ids: [i64; I],
        texts: [&str; T],
    ) -> Input<I, T> {
        Input {
            ids,
            texts: texts.map(|text| text.into()),
        }
    }

    #[test]
    fn the_env_join_gets_its_three_inputs_in_row_order() {
        assert_eq!(
            envjoin_base(&graph(), b"p").unwrap(),
            EnvJoinBase {
                sets: vec![input(
                    [1],
                    ["Dockerfile", r#"{"image_files":["a"]}"#]
                )],
                images: vec![input([1, 3], [r#"{"ref":"image"}"#])],
                // The first reader has no file, which C reads as "".
                readers: vec![
                    input([3], ["", "PORT"]),
                    input([2], ["n.py", "PORT"])
                ],
            }
        );
    }

    #[test]
    fn declared_builds_and_components_skip_missing_names() {
        let db = graph();
        assert_eq!(build_decl_files(&db, b"p").unwrap(), [b"go.mod"]);
        assert_eq!(image_components(&db, b"p").unwrap(), [b"a.api", b"z.web"]);
        assert!(build_decl_files(&db, b"q").unwrap().is_empty());
        // Row 10 is not JSON. The names before it still count.
        db.execute_batch(
            "INSERT INTO nodes VALUES (10, 'p', 'File', 'd', 'd', 'd', '{')",
        )
        .unwrap();
        assert_eq!(build_decl_files(&db, b"p").unwrap(), [b"go.mod"]);
        db.execute_batch("DROP TABLE nodes").unwrap();
        assert!(build_decl_files(&db, b"p").is_err());
    }

    #[test]
    fn only_modules_with_image_files_are_asked() {
        let db = graph();
        let mut asked = 0;
        let hit = any_image_files(&db, b"p", |props| {
            asked += 1;
            props.ends_with(br#"["a"]}"#)
        });
        assert!(hit.unwrap());
        assert_eq!(asked, 1);
        assert!(!any_image_files(&db, b"p", |_| false).unwrap());
    }
}
