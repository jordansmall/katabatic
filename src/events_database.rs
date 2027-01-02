//! The Events database: `katabatic.db` at the State root, one for the whole host.
//!
//! Readers use the published `events_v1` view only; the `events` table beneath it is the
//! writer's own and may change shape between versions.

use std::path::Path;
use std::time::Duration;

use crate::events::Event;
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
    // Apart from `pr_url` because the late `pr-merged` lookup keys on `pr_url IS NOT NULL`: a
    // Child that only waited on CI must not become its target. The backfill reads the earliest
    // `waiting-on-ci` still recorded, so a pruned one is not recovered.
    "ALTER TABLE children ADD COLUMN ci_pr_url TEXT;
     UPDATE children SET ci_pr_url = (
         SELECT json_extract(event, '$.prUrl') FROM events
         WHERE child_id = children.id AND kind = 'waiting-on-ci'
           AND json_extract(event, '$.prUrl') IS NOT NULL
         ORDER BY at, id LIMIT 1
     );",
    // A security Child's Security source; NULL for every other kind, so no backfill.
    "ALTER TABLE children ADD COLUMN source TEXT;",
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
               stopped_on_request, outcome, note, why, recover,
               COALESCE(pr_url, ci_pr_url) AS pr_url, pr_merged_at,
               child_log, pass_logs, limit_waits, adopted, ended_by
        FROM children;
    DROP VIEW IF EXISTS children_v2;
    CREATE VIEW children_v2 AS
        SELECT id, number, project, kind, slot, model_account, pin, spindrift_version,
               configuration_revision, state, not_started_why, not_started_error,
               started_at, claimed_at, ended_at,
               CAST(strftime('%s', ended_at) AS INTEGER)
                   - CAST(strftime('%s', started_at) AS INTEGER) AS seconds,
               issue, record_id, exit, code, signal, reason, time_limit_seconds,
               stopped_on_request, outcome, note, why, recover,
               COALESCE(pr_url, ci_pr_url) AS pr_url, pr_merged_at,
               child_log, pass_logs, limit_waits, adopted, ended_by, source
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
///
/// For a caller that has only the line: the line is read back into its [`Event`] and handed to
/// [`insert_event`]. A line that does not read still gets its `events` row but touches no Child's.
pub fn insert(tx: &Transaction, id: &str, line: &str) -> rusqlite::Result<()> {
    let value = parse(line)?;
    let inserted = insert_row(tx, id, line, &value)?;
    if inserted
        && let Ok(recorded) = crate::events::read(line)
        && let Some(at) = value.get("at").and_then(serde_json::Value::as_str)
    {
        update_children(tx, at, &recorded.event)?;
    }
    Ok(())
}

/// Records `line` under `id` as [`insert`] does, and brings the `children` table up to date from
/// `event`, the event `line` was made from, stamped `at` (the line's own `at`). The `events` row is
/// the line; a Child's row is kept from the typed `event` alone.
pub fn insert_event(
    tx: &Transaction,
    id: &str,
    at: &str,
    event: &Event,
    line: &str,
) -> rusqlite::Result<()> {
    let value = parse(line)?;
    if insert_row(tx, id, line, &value)? {
        update_children(tx, at, event)?;
    }
    Ok(())
}

fn parse(line: &str) -> rusqlite::Result<serde_json::Value> {
    serde_json::from_str(line).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))
}

/// Inserts the `events` row; whether it was new.
fn insert_row(
    tx: &Transaction,
    id: &str,
    line: &str,
    value: &serde_json::Value,
) -> rusqlite::Result<bool> {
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
    Ok(inserted == 1)
}

/// A count or number as the database holds it; none if it does not fit.
fn int(n: impl TryInto<i64>) -> Option<i64> {
    n.try_into().ok()
}

/// Applies one event to its Child's row, creating the row if this is the first event seen of it
/// (a leftover event only closes a row that exists). `at` is the event's own time.
/// An event with no `child_id` (an older line) touches no row; `recover-outcome` and a late
/// `pr-merged`, which never have one, are the exceptions.
///
/// Every kind is named, and a Child's arm names every field, so a renamed field or a new kind
/// fails to compile here rather than leaving a column empty.
fn update_children(tx: &Transaction, at: &str, event: &Event) -> rusqlite::Result<()> {
    match event {
        Event::ChildStarted {
            project,
            slot,
            child,
            child_id,
            kind,
            child_log,
            pin,
            spindrift_version,
            configuration_revision,
            model_account,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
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
                    int(*child),
                    project,
                    kind,
                    int(*slot),
                    pin,
                    spindrift_version,
                    configuration_revision,
                    at,
                    child_log,
                    model_account,
                ],
            )?;
        }
        Event::ChildAdopted {
            project,
            slot,
            child,
            child_id,
            kind,
            child_log,
            pin,
            spindrift_version,
            configuration_revision,
            model_account,
            issue,
            started_at,
        } => {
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
                    int(*child),
                    project,
                    kind,
                    int(*slot),
                    pin,
                    spindrift_version,
                    configuration_revision,
                    started_at,
                    child_log,
                    model_account,
                    issue,
                ],
            )?;
        }
        Event::ChildClaimed {
            project,
            slot,
            child,
            child_id,
            issue,
            source,
            record_id,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, claimed_at, issue, record_id,
                                       source)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                    claimed_at = excluded.claimed_at, issue = excluded.issue,
                    record_id = excluded.record_id, source = excluded.source",
                params![
                    child_id,
                    int(*child),
                    project,
                    int(*slot),
                    at,
                    issue,
                    record_id,
                    source,
                ],
            )?;
        }
        Event::ChildEnded {
            project,
            slot,
            child,
            child_id,
            issue,
            source,
            exit,
            code,
            signal,
            reason,
            time_limit_seconds,
            outcome,
            recover,
            note,
            why,
            settle_reason: _,
            pr_url,
            child_log,
            pass_logs: _,
            stopped_on_request,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, ended_at, ended_by, issue,
                                       exit, code, signal, reason, time_limit_seconds,
                                       stopped_on_request, outcome, note, why, recover, pr_url,
                                       child_log, source)
                 VALUES (?1, ?2, ?3, ?4, 'ended', ?5, 'katabatic', ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(id) DO UPDATE SET
                    state = 'ended', ended_at = excluded.ended_at, ended_by = excluded.ended_by,
                    not_started_why = NULL, not_started_error = NULL,
                    issue = COALESCE(excluded.issue, issue),
                    source = COALESCE(excluded.source, source),
                    exit = excluded.exit, code = excluded.code, signal = excluded.signal,
                    reason = excluded.reason, time_limit_seconds = excluded.time_limit_seconds,
                    stopped_on_request = excluded.stopped_on_request,
                    outcome = excluded.outcome, note = excluded.note, why = excluded.why,
                    recover = excluded.recover, pr_url = COALESCE(excluded.pr_url, pr_url),
                    child_log = COALESCE(child_log, excluded.child_log)",
                params![
                    child_id,
                    int(*child),
                    project,
                    int(*slot),
                    at,
                    issue,
                    exit,
                    code,
                    signal,
                    reason,
                    time_limit_seconds.and_then(int),
                    stopped_on_request,
                    outcome,
                    note,
                    why,
                    recover,
                    pr_url,
                    child_log,
                    source,
                ],
            )?;
        }
        Event::ChildNotStarted {
            project,
            slot,
            child,
            child_id,
            kind,
            why,
            error,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
            tx.execute(
                "INSERT INTO children (id, number, project, kind, slot, state, not_started_why,
                                       not_started_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'not-started', ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    number = excluded.number, project = excluded.project,
                    kind = excluded.kind, slot = excluded.slot, state = 'not-started',
                    not_started_why = excluded.not_started_why,
                    not_started_error = excluded.not_started_error",
                params![child_id, int(*child), project, kind, int(*slot), why, error],
            )?;
        }
        Event::BoxStarted {
            project,
            slot,
            child,
            child_id,
            issue,
            source: _,
            phase: _,
            pass_log,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
            // The ended event repeats every pass log, so only this event appends them.
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, issue, pass_logs)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5,
                         CASE WHEN ?6 IS NULL THEN '[]' ELSE json_array(?6) END)
                 ON CONFLICT(id) DO UPDATE SET
                    pass_logs = CASE WHEN ?6 IS NULL THEN pass_logs
                                     ELSE json_insert(pass_logs, '$[#]', ?6) END",
                params![child_id, int(*child), project, int(*slot), issue, pass_log],
            )?;
        }
        Event::WaitingOutALimit {
            project,
            slot,
            child,
            child_id,
            issue,
            source: _,
            reset: _,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, issue, limit_waits)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, 1)
                 ON CONFLICT(id) DO UPDATE SET limit_waits = limit_waits + 1",
                params![child_id, int(*child), project, int(*slot), issue],
            )?;
        }
        Event::WaitingOnCi {
            project,
            slot,
            child,
            child_id,
            issue,
            pr_url,
            run_url: _,
        } => {
            let Some(child_id) = child_id else {
                return Ok(());
            };
            tx.execute(
                "INSERT INTO children (id, number, project, slot, state, issue, ci_pr_url)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    ci_pr_url = COALESCE(ci_pr_url, excluded.ci_pr_url)",
                params![child_id, int(*child), project, int(*slot), issue, pr_url],
            )?;
        }
        Event::PrMerged {
            project,
            slot,
            child,
            child_id,
            issue,
            pr_url,
            late,
        } => match child_id {
            Some(child_id) => {
                // A row made here is `running` with no `kind` or `started_at`: that holds only
                // because a named `pr-merged` is emitted while its Child is live
                // (`Program::pr_merged`).
                tx.execute(
                    "INSERT INTO children (id, number, project, slot, state, issue, pr_url,
                                           pr_merged_at)
                     VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                        pr_merged_at = COALESCE(pr_merged_at, excluded.pr_merged_at)",
                    params![
                        child_id,
                        child.and_then(int),
                        project,
                        slot.and_then(int),
                        issue,
                        pr_url,
                        at,
                    ],
                )?;
            }
            None if *late => {
                // A late one names no Child. A `childId` is a UUIDv7, so `id` is start order.
                // It keys on the raw `pr_url`, not `ci_pr_url`: a Child that only waited on CI
                // is never its target.
                tx.execute(
                    "UPDATE children SET pr_merged_at = COALESCE(pr_merged_at, ?3)
                     WHERE id = (SELECT id FROM children
                                 WHERE project = ?1 AND issue = ?2 AND pr_url IS NOT NULL
                                 ORDER BY id DESC LIMIT 1)",
                    params![project, issue, at],
                )?;
            }
            None => {}
        },
        Event::RecoverOutcome {
            project,
            issue,
            outcome,
        } => {
            // Names no Child; it follows the recover Child's own `child-ended`, so the latest
            // ended row for that issue is that Child.
            tx.execute(
                "UPDATE children SET recover = ?1
                 WHERE id = (SELECT id FROM children
                             WHERE project = ?2 AND issue = ?3 AND state = 'ended'
                             ORDER BY ended_at DESC, id DESC LIMIT 1)",
                params![outcome, project, issue],
            )?;
        }
        Event::LeftoverChildGone {
            project: _,
            slot: _,
            child: _,
            child_id,
            child_log: _,
            issue: _,
            source: _,
        }
        | Event::LeftoverChildAskedToStop {
            project: _,
            slot: _,
            child: _,
            child_id,
            child_log: _,
            issue: _,
            source: _,
        }
        | Event::LeftoverChildEnded {
            project: _,
            slot: _,
            child: _,
            child_id,
            child_log: _,
            issue: _,
            source: _,
        } => {
            if let Some(child_id) = child_id {
                close_leftover(tx, child_id, at)?;
            }
        }
        // Kinds that never change a Child's row. Listed, not wildcarded, so a new kind has to
        // be placed on one side or the other.
        Event::WaitingOutALimitEnded { .. }
        | Event::ReportLineUndecodable { .. }
        | Event::ImageBuildStarted { .. }
        | Event::ImageBuildFinished { .. }
        | Event::TurnExpired { .. }
        | Event::Held { .. }
        | Event::HoldEnded { .. }
        | Event::BoxBuilt { .. }
        | Event::ForeignClaimsChanged { .. }
        | Event::ExternalBlockersChanged { .. }
        | Event::PoolResized { .. }
        | Event::ModelAccountLimited { .. }
        | Event::ModelAccountReleased { .. }
        | Event::ProjectAsleep { .. }
        | Event::ProjectAwake { .. }
        | Event::BackingOff { .. }
        | Event::BackingOffEnded { .. }
        | Event::DemandChanged { .. }
        | Event::ProbeFailed { .. }
        | Event::ProbeRateLimited { .. }
        | Event::ProbeRecovered { .. }
        | Event::SweepFailed { .. }
        | Event::SweepRecovered { .. }
        | Event::LateMergeRecorded { .. }
        | Event::RequestAccepted { .. }
        | Event::RequestRefused { .. }
        | Event::TrialBroughtForward { .. }
        | Event::Paused { .. }
        | Event::Resumed { .. }
        | Event::PauseExpired { .. }
        | Event::Stopping
        | Event::BeganWaitingToReplaceItself { .. }
        | Event::ReplacementCancelled { .. }
        | Event::ReplacementFailed { .. }
        | Event::Replaced { .. }
        | Event::EventsLost { .. } => {}
    }
    Ok(())
}

/// Closes the row of a Child an earlier Katabatic left running. Only a `running` row closes: one
/// already `ended` (by its own Katabatic, or by an earlier leftover event) keeps what it has, and
/// a Child with no row gets none.
fn close_leftover(tx: &Transaction, child_id: &str, at: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE children SET state = 'ended', ended_by = 'leftover', ended_at = ?2
         WHERE id = ?1 AND state = 'running'",
        params![child_id, at],
    )?;
    Ok(())
}
