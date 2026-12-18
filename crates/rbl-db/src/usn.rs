//! Reading a table's highest local update number (`rb_local_usn`).

use rusqlite::types::Value;
use rusqlite::Connection;

/// The highest `rb_local_usn` in `table` among the rows `filter` keeps
/// (an SQL condition; `"1"` for every row), or 0 when there is none.
///
/// The column is declared `BIGINT`, but SQLite stores a value that is not a
/// number as written, and a text (or blob) value sorts above every number,
/// so a plain `MAX` lands on it rather than on the highest number (#1369).
/// The common case stays the one indexed `MAX`; only when that lands on
/// something other than an integer is the column read again with every
/// value converted as `CAST(... AS INTEGER)` converts it, which is also how
/// `sqlite3_column_int64` reads a text value (a leading number, else 0).
/// `[ASSUME]` rekordbox reads the column that way.
///
/// `table` and `filter` are spliced into the SQL: callers pass constants.
pub fn highest_usn(conn: &Connection, table: &str, filter: &str) -> rusqlite::Result<i64> {
    let max: Value =
        conn.query_row(&format!("SELECT MAX(rb_local_usn) FROM {table} WHERE {filter}"), [], |r| r.get(0))?;
    match max {
        Value::Null => Ok(0),
        Value::Integer(n) => Ok(n),
        Value::Real(_) | Value::Text(_) | Value::Blob(_) => conn.query_row(
            &format!("SELECT COALESCE(MAX(CAST(rb_local_usn AS INTEGER)), 0) FROM {table} WHERE {filter}"),
            [],
            |r| r.get(0),
        ),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::highest_usn;
    use rusqlite::Connection;

    fn table(values: &[&str]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (rb_local_usn BIGINT DEFAULT NULL, keep INTEGER)").unwrap();
        for value in values {
            conn.execute(&format!("INSERT INTO t (rb_local_usn, keep) VALUES ({value}, 1)"), []).unwrap();
        }
        conn
    }

    #[test]
    fn an_empty_or_all_null_table_has_zero() {
        assert_eq!(highest_usn(&table(&[]), "t", "1").unwrap(), 0);
        assert_eq!(highest_usn(&table(&["NULL"]), "t", "1").unwrap(), 0);
    }

    #[test]
    fn integers_give_their_maximum() {
        assert_eq!(highest_usn(&table(&["3", "NULL", "41", "7"]), "t", "1").unwrap(), 41);
    }

    #[test]
    fn text_and_blob_values_do_not_hide_the_highest_number() {
        let conn = table(&["12", "''", "'abc'", "x'00'", "NULL"]);
        assert_eq!(conn.query_row("SELECT typeof(MAX(rb_local_usn)) FROM t", [], |r| r.get::<_, String>(0)).unwrap(), "blob");
        assert_eq!(highest_usn(&conn, "t", "1").unwrap(), 12);
        // A numeric text that the column's affinity turned into a number
        // counts as one; a leading number in text counts as that number.
        assert_eq!(highest_usn(&table(&["12", "'40'", "''"]), "t", "1").unwrap(), 40);
        assert_eq!(highest_usn(&table(&["12", "'50 apples'"]), "t", "1").unwrap(), 50);
    }

    #[test]
    fn a_real_value_counts_as_its_whole_part() {
        assert_eq!(highest_usn(&table(&["12", "30.7"]), "t", "1").unwrap(), 30);
    }

    #[test]
    fn the_filter_limits_the_rows() {
        let conn = table(&["5", "''"]);
        conn.execute("INSERT INTO t (rb_local_usn, keep) VALUES (90, 0)", []).unwrap();
        assert_eq!(highest_usn(&conn, "t", "keep = 1").unwrap(), 5);
    }
}
