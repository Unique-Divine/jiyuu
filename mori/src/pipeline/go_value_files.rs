//! The files to read again after a Go method got another number of values.

use crate::delta_rows::Text;
use rusqlite::{Connection, Result, params};

/// A method of a type can now fit an interface, and only an interface that is
/// read again gets its edges. No edge leads from such a type to the interface,
/// so the name of the method finds it. The types of a changed interface have an
/// edge into its file, and those files are read again anyway.
const FILES: &str = "
 SELECT DISTINCT i.file_path FROM nodes m CROSS JOIN edges d ON d.target_id =
 m.id CROSS JOIN nodes i ON i.id = d.source_id WHERE m.project = ?1 AND
 m.name = ?2 AND m.label = 'Method' AND d.type = 'DEFINES_METHOD' AND
 i.label = 'Interface' AND i.file_path LIKE '%.go'";

/// `method` is the qualified name.
pub(crate) fn files(
    db: &Connection,
    project: &[u8],
    method: &[u8],
) -> Result<Vec<Vec<u8>>> {
    let name = method.rsplit(|&byte| byte == b'.').next();
    db.prepare_cached(FILES)?
        .query_map(
            params![Text(project), Text(name.unwrap_or(method))],
            |row| Ok(row.get_ref(0)?.as_bytes()?.to_vec()),
        )?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_leads_to_go_interfaces_with_its_name() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes (id INTEGER PRIMARY KEY, project TEXT,
                label TEXT, name TEXT, qualified_name TEXT, file_path TEXT);
            CREATE TABLE edges (source_id INTEGER, target_id INTEGER, type TEXT);
            INSERT INTO nodes VALUES
                (1,'p','Interface','Reader','p.api.Reader','api.go'),
                (2,'p','Method','Read','p.api.Reader.Read','api.go'),
                (3,'p','Struct','File','p.disk.File','file.go'),
                (4,'p','Method','Read','p.disk.File.Read','read.go'),
                (5,'p','Interface','Reader','p.Reader','Reader.java'),
                (6,'p','Method','Read','p.Reader.Read','Reader.java'),
                (7,'q','Interface','Reader','q.Reader','other.go'),
                (8,'q','Method','Read','q.Reader.Read','other.go');
            INSERT INTO edges VALUES (1,2,'DEFINES_METHOD'),
                (3,4,'DEFINES_METHOD'), (5,6,'DEFINES_METHOD'),
                (7,8,'DEFINES_METHOD');",
        )
        .unwrap();
        let found = |method: &str| {
            let files = files(&db, b"p", method.as_bytes()).unwrap();
            files.join(&b' ')
        };
        assert_eq!(found("p.disk.File.Read"), b"api.go");
        assert_eq!(found("p.api.Reader.Read"), b"api.go");
        assert_eq!(found("p.disk.File.Close"), b"");
    }
}
