//! The Events database: `katabatic.db` at the State root, one for the whole host.
//!
//! Readers use the published `events_v1` view only; the `events` table beneath it is the
//! writer's own and may change shape between versions.

use std::path::Path;
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};

/// The database's file name in the State root. SQLite keeps `-wal`, `-shm` and `-journal` files
/// beside it under this name.
pub const FILE_NAME: &str = "katabatic.db";

/// Long enough that a reader's checkpoint is not mistaken for an outage.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// `MIGRATIONS[n]` takes a database at `user_version` n to n + 1.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE events (
        id TEXT NOT NULL PRIMARY KEY,
        at TEXT NOT NULL,
        kind TEXT NOT NULL,
        project TEXT,
        slot INTEGER,
        child_id TEXT,
        child INTEGER,
        event TEXT NOT NULL
    )",
    "CREATE TABLE children (
        id TEXT NOT NULL PRIMARY KEY,
        number INTEGER,
        project TEXT,
        kind TEXT,
        slot INTEGER,
        model_account TEXT,
        pin TEXT,
        spindrift_version TEXT,
        configuration_revision TEXT,
        state TEXT NOT NULL,
        not_started_why TEXT,
        not_started_error TEXT,
        started_at TEXT,
        claimed_at TEXT,
        ended_at TEXT,
        issue TEXT,
        record_id TEXT,
        exit TEXT,
        code INTEGER,
        signal INTEGER,
        reason TEXT,
        time_limit_seconds INTEGER,
        stopped_on_request INTEGER,
        outcome TEXT,
        note TEXT,
        why TEXT,
        recover TEXT,
        pr_url TEXT,
        pr_merged_at TEXT,
        child_log TEXT,
        pass_logs TEXT NOT NULL DEFAULT '[]',
        limit_waits INTEGER NOT NULL DEFAULT 0,
        adopted INTEGER NOT NULL DEFAULT 0,
        ended_by TEXT
    )",
    // Internal, like the layout: the read model's per-request work follows these, not the length
    // of the history. `children_ended` is in History's order, so it is read newest first and
    // stopped early; the 24-hour window, spans and usage reads stop at the window's edge.
    "CREATE INDEX events_child_id ON events (child_id);
     CREATE INDEX children_ended ON children (state, ended_at DESC, id);
     CREATE INDEX children_project_number ON children (project, number);
     CREATE INDEX children_state_project ON children (state, project);
     -- Only the rows a leftover event closed: a few, however many Children there are, so a reader
     -- can walk them all, or look one Project and number up among them, without the rest.
     CREATE INDEX children_leftover ON children (project, number) WHERE ended_by = 'leftover';
     -- The earliest event is a seek, and the prune's `at < ?` a range.
     CREATE INDEX events_at ON events (at);",
];

/// The `user_version` a fully migrated database has.
const VERSION: i64 = MIGRATIONS.len() as i64;

/// Every published view. A migration redefines all of them, so a view never lags the table.
const VIEWS: &str = "
    DROP VIEW IF EXISTS events_v1;
    CREATE VIEW events_v1 AS
        SELECT id, at, kind, project, slot, child_id, child, event FROM events;
    DROP VIEW IF EXISTS children_v1;
    -- `seconds` is the one derived column; it is an integer, so a reader never meets a REAL.
    CREATE VIEW children_v1 AS
        SELECT id, number, project, kind, slot, model_account, pin, spindrift_version,
               configuration_revision, state, not_started_why, not_started_error,
               started_at, claimed_at, ended_at,
               CAST(strftime('%s', ended_at) AS INTEGER)
                   - CAST(strftime('%s', started_at) AS INTEGER) AS seconds,
               issue, record_id, exit, code, signal, reason, time_limit_seconds,
               stopped_on_request, outcome, note, why, recover, pr_url, pr_merged_at,
               child_log, pass_logs, limit_waits, adopted, ended_by
        FROM children;
";

/// Opens (creating if need be) the database at `path` and brings it up to date.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    // Read-only and before any pragma: closing the last read-write connection checkpoints a
    // leftover WAL into the file, and a newer build's file is not ours to touch.
    if path.exists() {
        let peek = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        peek.busy_timeout(BUSY_TIMEOUT)?;
        let found = user_version(&peek)?;
        if found > VERSION {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISMATCH),
                Some(format!(
                    "database is newer than this build (user_version {found}, this build {VERSION})"
                )),
            ));
        }
    }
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

/// The UTC date (`YYYY-MM-DD`) of the event with the greatest identity, `None` while there is none.
/// The Writer reads it once, at open, so a restart on the same day is not taken for a new day.
pub fn latest_date(db: &Connection) -> rusqlite::Result<Option<String>> {
    let Some(id) = greatest_id(db)? else {
        return Ok(None);
    };
    let at: Option<String> = db
        .query_row("SELECT at FROM events WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(at.and_then(|at| at.get(..10).map(str::to_owned)))
}

/// Rows to delete in one transaction.
const BATCH: i64 = 1000;

/// What `prune` removes: each cutoff is an RFC 3339 UTC time as `events::rfc3339` writes it, and
/// `None` leaves that kind alone.
#[derive(Default)]
pub struct Cutoffs<'a> {
    /// Events whose `at` is before this are deleted.
    pub events_before: Option<&'a str>,
    /// Children that ended before this are deleted. A running Child never is, and a Child that
    /// never started has no time to compare, so it is left alone too.
    pub children_before: Option<&'a str>,
}

/// Deletes what `cutoffs` name, returning the number of rows deleted, and gives the freed pages
/// back to the file.
///
/// Each batch is its own transaction, so a long backlog never holds the write lock for long: a
/// reader's checkpoint and the Writer's next event wait on one batch, not on the whole prune.
pub fn prune(db: &mut Connection, cutoffs: &Cutoffs) -> rusqlite::Result<usize> {
    let mut deleted = 0;
    if let Some(before) = cutoffs.events_before {
        deleted += delete_in_batches(
            db,
            "DELETE FROM events WHERE rowid IN
               (SELECT rowid FROM events WHERE at < ?1 LIMIT ?2)",
            before,
        )?;
    }
    if let Some(before) = cutoffs.children_before {
        deleted += delete_in_batches(
            db,
            "DELETE FROM children WHERE rowid IN
               (SELECT rowid FROM children WHERE state = 'ended' AND ended_at < ?1 LIMIT ?2)",
            before,
        )?;
    }
    if deleted > 0 {
        // Each step frees one page, so the statement is stepped to its end.
        let mut vacuum = db.prepare("PRAGMA incremental_vacuum")?;
        let mut steps = vacuum.query([])?;
        while steps.next()?.is_some() {}
        // In WAL the main file shrinks only once a checkpoint has copied the vacuum into it. A
        // reader holding the checkpoint busy is reported as a row, not an error, and the next
        // checkpoint finishes the job.
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    }
    Ok(deleted)
}

/// Runs `sql`, a `DELETE` taking the cutoff and `BATCH`, until a batch comes up short.
fn delete_in_batches(db: &mut Connection, sql: &str, before: &str) -> rusqlite::Result<usize> {
    let mut deleted = 0;
    loop {
        let tx = db.transaction()?;
        let batch = tx.execute(sql, params![before, BATCH])?;
        tx.commit()?;
        deleted += batch;
        if batch < BATCH as usize {
            return Ok(deleted);
        }
    }
}

/// Records `line`, an event line without its newline, under `id`, and brings the `children` table
/// up to date with it. An `id` already present is left as it is and changes nothing else: the
/// `limit_waits + 1` and the `pass_logs` append are not idempotent.
pub fn insert(tx: &Transaction, id: &str, line: &str) -> rusqlite::Result<()> {
    let value: serde_json::Value = serde_json::from_str(line)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    let number = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| i64::try_from(n).ok())
    };
    let inserted = tx.execute(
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
    if inserted == 1 {
        update_children(tx, &value)?;
    }
    Ok(())
}

/// Applies one event to its Child's row, creating the row if this is the first event seen of it
/// (a leftover event only closes a row that exists).
/// An event with no `childId` (an older line) touches no row; `recover-outcome` and a late
/// `pr-merged`, which never have one, are the exceptions.
fn update_children(tx: &Transaction, value: &serde_json::Value) -> rusqlite::Result<()> {
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    let number = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| i64::try_from(n).ok())
    };
    if text("event") == Some("recover-outcome") {
        // Names no Child; it follows the recover Child's own `child-ended`, so the latest
        // ended row for that issue is that Child.
        tx.execute(
            "UPDATE children SET recover = ?1
             WHERE id = (SELECT id FROM children
                         WHERE project = ?2 AND issue = ?3 AND state = 'ended'
                         ORDER BY ended_at DESC, id DESC LIMIT 1)",
            params![text("outcome"), text("project"), text("issue")],
        )?;
        return Ok(());
    }
    let Some(child_id) = text("childId") else {
        if text("event") == Some("pr-merged")
            && value.get("late").and_then(serde_json::Value::as_bool) == Some(true)
        {
            // A late one names no Child. A `childId` is a UUIDv7, so `id` is start order.
            tx.execute(
                "UPDATE children SET pr_merged_at = COALESCE(pr_merged_at, ?3)
                 WHERE id = (SELECT id FROM children
                             WHERE project = ?1 AND issue = ?2 AND pr_url IS NOT NULL
                             ORDER BY id DESC LIMIT 1)",
                params![text("project"), text("issue"), text("at")],
            )?;
        }
        return Ok(());
    };
    match text("event") {
        Some("child-started") => {
            tx.execute(
                "INSERT INTO children (id, number, project, kind, slot, pin, spindrift_version,
                                       configuration_revision, state, started_at, child_log,
                                       model_account)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running', ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    number = excluded.number, project = excluded.project,
                    kind = excluded.kind, slot = excluded.slot, pin = excluded.pin,
                    spindrift_version = excluded.spindrift_version,
                    configuration_revision = excluded.configuration_revision,
                    started_at = excluded.started_at, child_log = excluded.child_log,
                    model_account = excluded.model_account",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    text("kind"),
                    number("slot"),
                    text("pin"),
                    text("spindriftVersion"),
                    text("configurationRevision"),
                    text("at"),
                    text("childLog"),
                    text("modelAccount"),
                ],
            )?;
        }
        Some("child-adopted") => {
            // The state is left alone on a conflict: an end that arrived first must stay an end, and a
            // value this record lacks never erases one an earlier event filled.
            tx.execute(
                "INSERT INTO children (id, number, project, kind, slot, pin, spindrift_version,
                                       configuration_revision, state, started_at, child_log,
                                       model_account, issue, adopted)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running', ?9, ?10, ?11, ?12, 1)
                 ON CONFLICT(id) DO UPDATE SET
                    number = excluded.number, project = excluded.project,
                    kind = excluded.kind, slot = excluded.slot, pin = excluded.pin,
                    spindrift_version = excluded.spindrift_version,
                    configuration_revision = COALESCE(excluded.configuration_revision,
                                                      configuration_revision),
                    started_at = COALESCE(excluded.started_at, started_at),
                    child_log = COALESCE(child_log, excluded.child_log),
                    model_account = COALESCE(excluded.model_account, model_account),
                    issue = COALESCE(issue, excluded.issue), adopted = 1",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    text("kind"),
                    number("slot"),
                    text("pin"),
                    text("spindriftVersion"),
                    text("configurationRevision"),
                    text("startedAt"),
                    text("childLog"),
                    text("modelAccount"),
                    text("issue"),
                ],
            )?;
        }
        Some("child-claimed") => {
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, claimed_at, issue, record_id)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    claimed_at = excluded.claimed_at, issue = excluded.issue,
                    record_id = excluded.record_id",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    number("slot"),
                    text("at"),
                    text("issue"),
                    text("recordId"),
                ],
            )?;
        }
        Some("child-ended") => {
            let signed = |key: &str| value.get(key).and_then(serde_json::Value::as_i64);
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, ended_at, ended_by, issue,
                                       exit, code, signal, reason, time_limit_seconds,
                                       stopped_on_request, outcome, note, why, recover, pr_url,
                                       child_log)
                 VALUES (?1, ?2, ?3, ?4, 'ended', ?5, 'katabatic', ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(id) DO UPDATE SET
                    state = 'ended', ended_at = excluded.ended_at, ended_by = excluded.ended_by,
                    not_started_why = NULL, not_started_error = NULL,
                    issue = COALESCE(excluded.issue, issue),
                    exit = excluded.exit, code = excluded.code, signal = excluded.signal,
                    reason = excluded.reason, time_limit_seconds = excluded.time_limit_seconds,
                    stopped_on_request = excluded.stopped_on_request,
                    outcome = excluded.outcome, note = excluded.note, why = excluded.why,
                    recover = excluded.recover, pr_url = excluded.pr_url,
                    child_log = COALESCE(child_log, excluded.child_log)",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    number("slot"),
                    text("at"),
                    text("issue"),
                    text("exit"),
                    signed("code"),
                    signed("signal"),
                    text("reason"),
                    number("timeLimitSeconds"),
                    value
                        .get("stoppedOnRequest")
                        .and_then(serde_json::Value::as_bool),
                    text("outcome"),
                    text("note"),
                    text("why"),
                    text("recover"),
                    text("prUrl"),
                    text("childLog"),
                ],
            )?;
        }
        Some("child-not-started") => {
            tx.execute(
                "INSERT INTO children (id, number, project, kind, slot, state, not_started_why,
                                       not_started_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'not-started', ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    number = excluded.number, project = excluded.project,
                    kind = excluded.kind, slot = excluded.slot, state = 'not-started',
                    not_started_why = excluded.not_started_why,
                    not_started_error = excluded.not_started_error",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    text("kind"),
                    number("slot"),
                    text("why"),
                    text("error"),
                ],
            )?;
        }
        Some("box-started") => {
            // The ended event repeats every pass log, so only this event appends them.
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, issue, pass_logs)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5,
                         CASE WHEN ?6 IS NULL THEN '[]' ELSE json_array(?6) END)
                 ON CONFLICT(id) DO UPDATE SET
                    pass_logs = CASE WHEN ?6 IS NULL THEN pass_logs
                                     ELSE json_insert(pass_logs, '$[#]', ?6) END",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    number("slot"),
                    text("issue"),
                    text("passLog"),
                ],
            )?;
        }
        Some("waiting-out-a-limit") => {
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, issue, limit_waits)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, 1)
                 ON CONFLICT(id) DO UPDATE SET limit_waits = limit_waits + 1",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    number("slot"),
                    text("issue"),
                ],
            )?;
        }
        Some("pr-merged") => {
            // A row made here is `running` with no `kind` or `started_at`: that holds only because
            // a named `pr-merged` is emitted while its Child is live (`Program::pr_merged`).
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, issue, pr_url,
                                       pr_merged_at)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    pr_merged_at = COALESCE(pr_merged_at, excluded.pr_merged_at)",
                params![
                    child_id,
                    number("child"),
                    text("project"),
                    number("slot"),
                    text("issue"),
                    text("prUrl"),
                    text("at"),
                ],
            )?;
        }
        Some("leftover-child-gone" | "leftover-child-asked-to-stop" | "leftover-child-ended") => {
            close_leftover(tx, child_id, text("at"))?
        }
        _ => {}
    }
    Ok(())
}

/// Closes the row of a Child an earlier Katabatic left running. Only a `running` row closes: one
/// already `ended` (by its own Katabatic, or by an earlier leftover event) keeps what it has, and
/// a Child with no row gets none.
fn close_leftover(tx: &Transaction, child_id: &str, at: Option<&str>) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE children SET state = 'ended', ended_by = 'leftover', ended_at = ?2
         WHERE id = ?1 AND state = 'running'",
        params![child_id, at],
    )?;
    Ok(())
}
