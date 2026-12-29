//! Bind native text as SQLite TEXT even when it contains non-UTF-8 bytes.
use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};

#[derive(Clone, Copy)]
pub(super) enum Param<'a> {
    Text(&'a [u8]),
    Blob(&'a [u8]),
    Integer(i64),
    Null,
}

impl ToSql for Param<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match *self {
            Self::Text(bytes) => ValueRef::Text(bytes),
            Self::Blob(bytes) => ValueRef::Blob(bytes),
            Self::Integer(n) => ValueRef::Integer(n),
            Self::Null => ValueRef::Null,
        }))
    }
}
