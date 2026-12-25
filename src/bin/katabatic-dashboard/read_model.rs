//! The read model: the one place the Dashboard opens the Events database. It reads only
//! `events_v1` and `children_v1`, and writes nothing under the State root.

use std::fmt::Write as _;
use std::path::Path;

use katabatic::events_database::FILE_NAME;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::events::{Child, Filter, Recent};
use crate::pages::escape;

/// Why there is no read model to show.
pub(crate) enum Unavailable {
    /// No Events database in the State root.
    Missing,
    /// There is a file that could not be opened.
    Unopenable(String),
    /// Opened, but a read failed.
    Unreadable(String),
    /// Opened, but without the published `_v1` views: not set up yet, or from a build without them.
    NoViews,
}

impl Unavailable {
    /// The page body that says why, in place of what the read model would have shown.
    pub(crate) fn explanation(&self) -> String {
        match self {
            Self::Missing => {
                "<p>No Events database in this State root; Katabatic may not have run yet.</p>"
                    .into()
            }
            Self::Unopenable(why) => format!(
                "<p>The Events database cannot be opened: {}</p>",
                escape(why)
            ),
            Self::Unreadable(why) => format!(
                "<p>The Events database cannot be read: {}</p>",
                escape(why)
            ),
            Self::NoViews => {
                "<p>The Events database lacks the <code>events_v1</code> and <code>children_v1</code> views this Dashboard reads.</p>"
                    .into()
            }
        }
    }
}

pub(crate) struct ReadModel {
    db: Connection,
}

/// Opens the Events database of `state_root` for reading.
///
/// Opening a WAL database read-only creates `-wal` and `-shm` when no writer holds them, which
/// would write under the State root. So with no `-wal` there is no live writer, and the file is
/// opened `immutable`, which touches nothing. With one, the open is `readonly_shm`: it reads the
/// writer's committed rows, WAL included, through the writer's `-shm` without writing it (a plain
/// read-only open updates the read marks in it). A `-wal` with no `-shm` (a crash) fails to open
/// and is reported unavailable rather than creating one.
///
/// A writer starting between the `-wal` check and the read can still change an `immutable` file
/// under it; that window is not closed.
pub(crate) fn open(state_root: &Path) -> Result<ReadModel, Unavailable> {
    let path = state_root.join(FILE_NAME);
    if !path.exists() {
        return Err(Unavailable::Missing);
    }
    let text = path
        .to_str()
        .ok_or_else(|| Unavailable::Unopenable("the path is not text".into()))?;
    let mut wal = path.clone().into_os_string();
    wal.push("-wal");
    let flags = if Path::new(&wal).exists() {
        "&readonly_shm=1"
    } else {
        "&immutable=1"
    };
    let uri = format!("file:{}?mode=ro{flags}", percent_encode(text));
    let db = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| Unavailable::Unopenable(e.to_string()))?;
    let views: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master
             WHERE type = 'view' AND name IN ('events_v1', 'children_v1')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| Unavailable::Unopenable(e.to_string()))?;
    if views == 2 {
        Ok(ReadModel { db })
    } else {
        Err(Unavailable::NoViews)
    }
}

/// `text` as a URI path: everything but unreserved characters and `/` as `%XX`.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

impl ReadModel {
    /// The feed `filter` keeps, newest first, read lazily so the scan stops once the page is full.
    pub(crate) fn recent(&self, filter: Filter<'_>) -> Result<Recent, Unavailable> {
        let unreadable = |e: rusqlite::Error| Unavailable::Unreadable(e.to_string());
        let mut statement = self
            .db
            .prepare("SELECT substr(at, 1, 10), event FROM events_v1 ORDER BY id DESC")
            .map_err(unreadable)?;
        let mut rows = statement.query([]).map_err(unreadable)?;
        let mut recent = Recent::new();
        while let Some(row) = rows.next().map_err(unreadable)? {
            let day = row.get(0).map_err(unreadable)?;
            let line = row.get(1).map_err(unreadable)?;
            if recent.take(filter, day, line) {
                break;
            }
        }
        Ok(recent)
    }

    /// The Child whose identity is `id`; none when `id` names no row, or a row that never started.
    pub(crate) fn child(&self, id: &str) -> Result<Option<Child>, Unavailable> {
        let unreadable = |e: rusqlite::Error| Unavailable::Unreadable(e.to_string());
        let row = self
            .db
            .query_row(
                "SELECT id, number, project, kind, slot, state, started_at, ended_at, outcome,
                        reason, note, why, recover, issue, pr_url, child_log, pass_logs, ended_by
                 FROM children_v1 WHERE id = ?1 AND started_at IS NOT NULL
                       AND state <> 'not-started'",
                [id],
                |row| {
                    let text = |column: usize| row.get::<_, Option<String>>(column);
                    let pass_logs: Vec<String> = text(16)?
                        .and_then(|json| serde_json::from_str(&json).ok())
                        .unwrap_or_default();
                    Ok((
                        Child {
                            id: text(0)?,
                            child: row.get::<_, i64>(1)?.to_string(),
                            project: row.get(2)?,
                            kind: text(3)?,
                            slot: row.get::<_, Option<i64>>(4)?.map(|slot| slot.to_string()),
                            ended: row.get::<_, String>(5)? == "ended",
                            started: text(6)?,
                            ended_at: text(7)?,
                            outcome: text(8)?,
                            reason: text(9)?,
                            note: text(10)?,
                            why: text(11)?,
                            recover: text(12)?,
                            issue: text(13)?,
                            pr_url: text(14)?,
                            child_log: text(15)?,
                            pass_logs,
                            ..Child::default()
                        },
                        text(17)?,
                    ))
                },
            )
            .optional()
            .map_err(unreadable)?;
        let Some((mut child, ended_by)) = row else {
            return Ok(None);
        };
        if ended_by.as_deref() == Some("leftover") {
            // The writer closes the row on any leftover event, an ask to stop included; but the
            // Child may still be running after that ask, so only the other two end it. Old
            // events are removed apart from the row, so with neither event left the row stands.
            let (ended_at, asked, issue): (Option<String>, bool, Option<String>) = self
                .db
                .query_row(
                    "SELECT min(CASE WHEN kind IN ('leftover-child-gone', 'leftover-child-ended')
                                     THEN at END),
                            coalesce(max(kind = 'leftover-child-asked-to-stop'), 0),
                            (SELECT CAST(json_extract(event, '$.issue') AS TEXT) FROM events_v1
                             WHERE child_id = ?1
                               AND kind IN ('leftover-child-gone', 'leftover-child-ended')
                               AND json_extract(event, '$.issue') IS NOT NULL
                             ORDER BY at LIMIT 1)
                     FROM events_v1 WHERE child_id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(unreadable)?;
            if ended_at.is_some() {
                child.ended_at = ended_at;
                // The record can be written before `child-claimed` is, or without it ever being.
                if child.issue.is_none() {
                    child.issue = issue;
                }
            } else if asked {
                child.ended = false;
                child.ended_at = None;
            }
        }
        // The newest event naming the Child log; the row's own times stand in when the events
        // are gone.
        child.child_log_at = match &child.child_log {
            Some(log) => self
                .db
                .query_row(
                    "SELECT max(at) FROM events_v1
                     WHERE child_id = ?1 AND json_extract(event, '$.childLog') = ?2",
                    [id, log],
                    |row| row.get(0),
                )
                .map_err(unreadable)?,
            None => None,
        }
        .or_else(|| child.ended_at.clone())
        .or_else(|| child.started.clone());
        Ok(Some(child))
    }

    /// The identity of the running Child of `project` that is `number`, in `slot`: the newest
    /// such row. The start is not matched, since the status file's can differ from the row's.
    pub(crate) fn running(
        &self,
        project: &str,
        number: u64,
        slot: u64,
    ) -> Result<Option<String>, Unavailable> {
        let (Ok(number), Ok(slot)) = (i64::try_from(number), i64::try_from(slot)) else {
            return Ok(None);
        };
        self.db
            .query_row(
                "SELECT id FROM children_v1
                 WHERE project = ?1 AND number = ?2 AND slot = ?3 AND state = 'running'
                 ORDER BY id DESC LIMIT 1",
                rusqlite::params![project, number, slot],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| Unavailable::Unreadable(e.to_string()))
    }

    /// Every log path the database names: each Child's Child log and Pass logs, and the log
    /// fields of each event (a Child log, Pass logs, or an `output` such as a Box build's).
    /// Only text is taken; the paths are as stored, never normalised.
    pub(crate) fn named_logs(&self) -> Result<Vec<String>, Unavailable> {
        let unreadable = |e: rusqlite::Error| Unavailable::Unreadable(e.to_string());
        let mut statement = self
            .db
            .prepare(
                "SELECT child_log FROM children_v1 WHERE typeof(child_log) = 'text'
                 UNION SELECT value FROM children_v1, json_each(children_v1.pass_logs)
                       WHERE json_valid(children_v1.pass_logs) AND type = 'text'
                 UNION SELECT json_extract(event, '$.childLog') FROM events_v1 WHERE json_valid(event)
                 UNION SELECT json_extract(event, '$.passLog') FROM events_v1 WHERE json_valid(event)
                 UNION SELECT json_extract(event, '$.output') FROM events_v1 WHERE json_valid(event)
                 UNION SELECT value FROM events_v1, json_each(events_v1.event, '$.passLogs')
                       WHERE json_valid(events_v1.event) AND type = 'text'",
            )
            .map_err(unreadable)?;
        statement
            .query_map([], |row| row.get::<_, rusqlite::types::Value>(0))
            .map_err(unreadable)?
            .filter_map(|value| match value {
                Ok(rusqlite::types::Value::Text(text)) => Some(Ok(text)),
                Ok(_) => None,
                Err(e) => Some(Err(unreadable(e))),
            })
            .collect()
    }
}
