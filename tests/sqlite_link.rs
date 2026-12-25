//! Proves rusqlite links a working SQLite. That it is nixpkgs' library, not a
//! bundled copy, rests on Cargo.toml leaving `bundled` off.

use rusqlite::Connection;

#[test]
fn reads_back_a_row_through_the_linked_sqlite() {
    let db = Connection::open_in_memory().expect("open in-memory database");
    db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL);")
        .expect("create table");
    db.execute("INSERT INTO t (name) VALUES (?1)", ["katabatic"])
        .expect("insert row");

    let name: String = db
        .query_row("SELECT name FROM t WHERE id = 1", [], |row| row.get(0))
        .expect("read row back");

    assert_eq!(name, "katabatic");
}
