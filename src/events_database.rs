//! The Events database: `katabatic.db` at the State root, one for the whole host.
//!
//! Readers use the published `events_v1` view only; the `events` table beneath it is the
//! writer's own and may change shape between versions.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

/// The database's file name in the State root. SQLite keeps `-wal`, `-shm` and `-journal` files
/// beside it under this name.
pub const FILE_NAME: &str = "katabatic.db";

/// Long enough that a reader's checkpoint is not mistaken for an outage.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// `MIGRATIONS[n]` takes a database at `user_version` n to n + 1.
const MIGRATIONS: &[&str] = &["CREATE TABLE events (
        id TEXT NOT NULL PRIMARY KEY,
        at TEXT NOT NULL,
        kind TEXT NOT NULL,
        project TEXT,
        slot INTEGER,
        child_id TEXT,
        child INTEGER,
        event TEXT NOT NULL
    )"];

/// The `user_version` a fully migrated database has.
const VERSION: i64 = MIGRATIONS.len() as i64;

/// Every published view. A migration redefines all of them, so a view never lags the table.
const VIEWS: &str = "
    DROP VIEW IF EXISTS events_v1;
    CREATE VIEW events_v1 AS
        SELECT id, at, kind, project, slot, child_id, child, event FROM events;
";

/// Opens (creating if need be) the database at `path` and brings it up to date.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut db = Connection::open(path)?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    // Auto-vacuum only takes hold on a file with no tables yet, and entering WAL writes the
    // header, so it goes first.
    db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    migrate(&mut db)?;
    Ok(db)
}

fn user_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA user_version", [], |row| row.get(0))
}

fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
    if user_version(db)? >= VERSION {
        return Ok(());
    }
    // Immediate, so two programs starting together do not both migrate; the second finds the
    // work done once it has the lock.
    let tx = Transaction::new(db, TransactionBehavior::Immediate)?;
    let from = user_version(&tx)?;
    for step in MIGRATIONS.iter().skip(usize::try_from(from).unwrap_or(0)) {
        tx.execute_batch(step)?;
    }
    if from < VERSION {
        tx.execute_batch(VIEWS)?;
        tx.pragma_update(None, "user_version", VERSION)?;
    }
    tx.commit()
}

/// The greatest canonical lower-case UUIDv7 in the `events` table, `None` while it holds none. The
/// Writer reads it once, at open, to seed its identities.
///
/// The shape is filtered in SQL: a caller's id (`write_as`) can sort above every identity, and an
/// unfiltered `max` would return it and hide the valid ones beneath.
pub fn greatest_id(db: &Connection) -> rusqlite::Result<Option<String>> {
    const HEX: &str = "[0-9a-f]";
    let shape = format!(
        "{}-{}-7{}-[89ab]{}-{}",
        HEX.repeat(8),
        HEX.repeat(4),
        HEX.repeat(3),
        HEX.repeat(3),
        HEX.repeat(12),
    );
    // Not `max(id) ... WHERE`: that aggregate reads every row; this walks the key down to a match.
    db.query_row(
        "SELECT id FROM events WHERE id GLOB ?1 ORDER BY id DESC LIMIT 1",
        [shape],
        |row| row.get(0),
    )
    .optional()
}

/// Records `line`, an event line without its newline, under `id`. An `id` already present is
/// left as it is.
pub fn insert(db: &Connection, id: &str, line: &str) -> rusqlite::Result<()> {
    let value: serde_json::Value = serde_json::from_str(line)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    let number = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| i64::try_from(n).ok())
    };
    db.execute(
        "INSERT INTO events (id, at, kind, project, slot, child_id, child, event)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO NOTHING",
        params![
            id,
            text("at"),
            // The `event` tag; a Child's own `kind` is a different field.
            text("event"),
            text("project"),
            number("slot"),
            text("childId"),
            number("child"),
            line,
        ],
    )?;
    Ok(())
}
