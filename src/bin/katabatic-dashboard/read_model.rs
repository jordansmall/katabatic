//! The read model: the one place the Dashboard opens the Events database. It reads only
//! `events_v1` and `children_v1`, and writes nothing under the State root.

use std::fmt::Write as _;
use std::path::Path;

use katabatic::events::parse_rfc3339;
use katabatic::events_database::FILE_NAME;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::events::{Child, Filter, History, Recent};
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

/// How many Children History shows. Distinct from the Events page's `LIMIT`, which counts lines.
const HISTORY_LIMIT: usize = 200;

/// Every Child that started, as `reconciled`, with what `children_v1` alone cannot say:
///
/// - The writer closes a row on any leftover event, an ask to stop included; but the Child may
///   still be running after that ask, so only `leftover-child-gone` and `leftover-child-ended`
///   end it, at the first of them. With neither the row reads as running again. Old events are
///   removed apart from the row, so with no leftover event left the row stands.
/// - `settle_reason` is the `settleReason` of the newest `child-ended`; no column holds it.
///
/// A query appends its own `SELECT ... FROM reconciled`. `leftover` and `settled` each read the
/// events once, so a bulk read does not search them per row.
const RECONCILED: &str = "
    WITH leftover AS (
        SELECT child_id,
               min(CASE WHEN kind IN ('leftover-child-gone', 'leftover-child-ended')
                        THEN at END) AS gone_at,
               coalesce(max(kind = 'leftover-child-asked-to-stop'), 0) AS asked
        FROM events_v1 WHERE kind LIKE 'leftover-%' GROUP BY child_id
    ), settled AS (
        SELECT child_id, max(at) AS latest,
               json_extract(event, '$.settleReason') AS settle_reason
        FROM events_v1 WHERE kind = 'child-ended' GROUP BY child_id
    ), reconciled AS (
        SELECT c.id, c.number, c.project, c.kind, c.slot, c.started_at, c.outcome, c.reason,
               c.note, c.why, c.recover, c.pr_url, c.child_log, c.pass_logs, c.pr_merged_at,
               CASE WHEN c.ended_by = 'leftover' AND l.gone_at IS NULL AND l.asked
                    THEN 'running' ELSE c.state END AS state,
               CASE WHEN coalesce(c.ended_by, '') <> 'leftover' THEN c.ended_at
                    ELSE coalesce(l.gone_at, CASE WHEN l.asked THEN NULL ELSE c.ended_at END)
               END AS ended_at,
               -- The record can be written before `child-claimed` is, or without it ever being.
               CASE WHEN c.ended_by = 'leftover' AND l.gone_at IS NOT NULL AND c.issue IS NULL
                    THEN (SELECT CAST(json_extract(e.event, '$.issue') AS TEXT) FROM events_v1 e
                          WHERE e.child_id = c.id
                            AND e.kind IN ('leftover-child-gone', 'leftover-child-ended')
                            AND json_extract(e.event, '$.issue') IS NOT NULL
                          ORDER BY e.at LIMIT 1)
                    ELSE c.issue END AS issue,
               s.settle_reason
        FROM children_v1 c
             LEFT JOIN leftover l ON l.child_id = c.id
             LEFT JOIN settled s ON s.child_id = c.id
        WHERE c.started_at IS NOT NULL AND c.state <> 'not-started'
    )";

/// The columns of `reconciled` that `child_of` reads, in its order.
const COLUMNS: &str = "id, number, project, kind, slot, state, started_at, ended_at, outcome,
                       reason, note, why, recover, issue, pr_url, child_log, pass_logs,
                       pr_merged_at, settle_reason";

/// A `reconciled` row, in the order of `COLUMNS`, as a Child.
fn child_of(row: &rusqlite::Row) -> rusqlite::Result<Child> {
    let text = |column: usize| row.get::<_, Option<String>>(column);
    let pass_logs: Vec<String> = text(16)?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let ended = row.get::<_, String>(5)? == "ended";
    let ended_at = text(7)?;
    // A late `pr-merged` names no Child, so the writer files it on a row; it is late for this
    // Child when it came at or after the end. Whole-second times: a merge in the second its
    // Child ended still counts. A Child whose time is not a timestamp cannot be placed before it.
    let merged_later = ended
        && text(17)?
            .as_deref()
            .and_then(parse_rfc3339)
            .zip(ended_at.as_deref().and_then(parse_rfc3339))
            .is_some_and(|(merged, ended)| ended <= merged);
    Ok(Child {
        id: text(0)?,
        child: row.get::<_, i64>(1)?.to_string(),
        project: text(2)?.unwrap_or_default(),
        kind: text(3)?,
        slot: row.get::<_, Option<i64>>(4)?.map(|slot| slot.to_string()),
        ended,
        started: text(6)?,
        ended_at,
        outcome: text(8)?,
        reason: text(9)?,
        note: text(10)?,
        why: text(11)?,
        recover: text(12)?,
        issue: text(13)?,
        pr_url: text(14)?,
        child_log: text(15)?,
        pass_logs,
        settle_reason: text(18)?,
        merged_later,
        ..Child::default()
    })
}

fn unreadable(error: rusqlite::Error) -> Unavailable {
    Unavailable::Unreadable(error.to_string())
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
        let sql = format!("{RECONCILED} SELECT {COLUMNS} FROM reconciled WHERE id = ?1");
        let child = self
            .db
            .query_row(&sql, [id], child_of)
            .optional()
            .map_err(unreadable)?;
        let Some(mut child) = child else {
            return Ok(None);
        };
        child.child_log_at = self.child_log_at(&child)?;
        Ok(Some(child))
    }

    /// The newest event naming the Child log; the row's own times stand in when the events are
    /// gone.
    fn child_log_at(&self, child: &Child) -> Result<Option<String>, Unavailable> {
        let named = match (&child.id, &child.child_log) {
            (Some(id), Some(log)) => self
                .db
                .query_row(
                    "SELECT max(at) FROM events_v1
                     WHERE child_id = ?1 AND json_extract(event, '$.childLog') = ?2",
                    [id, log],
                    |row| row.get(0),
                )
                .map_err(unreadable)?,
            _ => None,
        };
        Ok(named
            .or_else(|| child.ended_at.clone())
            .or_else(|| child.started.clone()))
    }

    /// The Children that have ended and `keep` keeps, newest ended first, at most
    /// `HISTORY_LIMIT`; and the Projects of every ended Child, sorted, before `keep` narrowed
    /// them. Children that ended at the same moment keep start order (the identity is a UUIDv7,
    /// so it sorts by start), and one whose `ended_at` is not a timestamp comes after every one
    /// that is, so it cannot split a day's group.
    ///
    /// `keep` runs here rather than in the query because the failed tone is a rule of the page,
    /// and the limit counts the Children kept. Rows are read only as far as that takes. Only the
    /// Child `open` names has its Child log's time looked up; it is the one whose log shows.
    pub(crate) fn history(
        &self,
        keep: impl Fn(&Child) -> bool,
        open: Option<&str>,
    ) -> Result<History, Unavailable> {
        let sql = format!(
            "{RECONCILED} SELECT {COLUMNS} FROM reconciled
             WHERE state = 'ended' AND ended_at IS NOT NULL
             ORDER BY CASE WHEN strftime('%s', ended_at) IS NOT NULL THEN ended_at END DESC,
                      id ASC"
        );
        let mut statement = self.db.prepare(&sql).map_err(unreadable)?;
        let mut rows = statement.query([]).map_err(unreadable)?;
        let mut children = Vec::new();
        while children.len() < HISTORY_LIMIT
            && let Some(row) = rows.next().map_err(unreadable)?
        {
            let mut child = child_of(row).map_err(unreadable)?;
            if !keep(&child) {
                continue;
            }
            child.child_log_at = if open.is_some() && child.id.as_deref() == open {
                self.child_log_at(&child)?
            } else {
                child.ended_at.clone().or_else(|| child.started.clone())
            };
            children.push(child);
        }
        let sql = format!(
            "{RECONCILED} SELECT DISTINCT project FROM reconciled
             WHERE state = 'ended' AND ended_at IS NOT NULL ORDER BY project"
        );
        let mut statement = self.db.prepare(&sql).map_err(unreadable)?;
        let projects = statement
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .map_err(unreadable)?
            .map(|project| project.map(Option::unwrap_or_default))
            .collect::<Result<_, _>>()
            .map_err(unreadable)?;
        Ok(History { children, projects })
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
            .map_err(unreadable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model over a database that took `lines`, event lines as the writer files them, in order.
    fn model_of(label: &str, lines: &[String]) -> ReadModel {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "katabatic-dashboard-read-model-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut db = katabatic::events_database::open(&root.join(FILE_NAME)).unwrap();
        let tx = db.transaction().unwrap();
        for (n, line) in lines.iter().enumerate() {
            katabatic::events_database::insert(&tx, &format!("{n:08}"), line).unwrap();
        }
        tx.commit().unwrap();
        drop(db);
        let model = open(&root).ok().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        model
    }

    fn started(at: &str, project: &str, n: u64) -> String {
        format!(
            r#"{{"at":"{at}","event":"child-started","project":"{project}","child":{n},"childId":"id-{project}-{n}","slot":1,"kind":"work","childLog":"/l/{n}"}}"#
        )
    }

    fn ended(at: &str, project: &str, n: u64, extra: &str) -> String {
        format!(
            r#"{{"at":"{at}","event":"child-ended","project":"{project}","child":{n},"childId":"id-{project}-{n}","issue":"5","outcome":"complete"{extra}}}"#
        )
    }

    fn leftover(at: &str, event: &str, project: &str, n: u64) -> String {
        format!(
            r#"{{"at":"{at}","event":"{event}","project":"{project}","child":{n},"childId":"id-{project}-{n}"}}"#
        )
    }

    fn ids(history: &History) -> Vec<&str> {
        history
            .children
            .iter()
            .filter_map(|child| child.id.as_deref())
            .collect()
    }

    #[test]
    fn history_is_the_ended_children_newest_first_with_ties_in_start_order() {
        let model = model_of(
            "order",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                started("2026-06-01T10:00:02Z", "c", 1),
                started("2026-06-01T10:00:03Z", "d", 1),
                ended("2026-06-01T10:05:00Z", "b", 1, ""),
                ended("2026-06-01T10:05:00Z", "a", 1, ""),
                ended("2026-06-01T10:06:00Z", "c", 1, ""),
            ],
        );
        let history = model.history(|_| true, None).ok().unwrap();
        assert_eq!(ids(&history), ["id-c-1", "id-a-1", "id-b-1"]);
        assert_eq!(history.projects, ["a", "b", "c"]);
    }

    #[test]
    fn history_keeps_to_what_is_kept_and_caps_the_kept() {
        let mut lines = Vec::new();
        for n in 0..=HISTORY_LIMIT as u64 {
            let at = format!("2026-06-01T10:{:02}:{:02}Z", n / 60, n % 60);
            lines.push(started(&at, "a", n));
            lines.push(ended(&at, "a", n, ""));
        }
        let model = model_of("cap", &lines);
        let history = model.history(|_| true, None).ok().unwrap();
        assert_eq!(history.children.len(), HISTORY_LIMIT);
        assert_eq!(history.children[0].child, HISTORY_LIMIT.to_string());
        assert_eq!(history.children[HISTORY_LIMIT - 1].child, "1");
        let odd = model
            .history(|child| child.child.parse::<u64>().unwrap() % 2 == 1, None)
            .ok()
            .unwrap();
        assert_eq!(odd.children.len(), 100);
        assert_eq!(history.projects, odd.projects);
    }

    #[test]
    fn history_puts_an_ended_at_that_is_not_a_timestamp_after_every_one_that_is() {
        let model = model_of(
            "unparseable",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended("2026-06-01T10:01:00Z", "a", 1, ""),
                started("2026-06-01T10:02:00Z", "b", 1),
                ended("yesterday-ish", "b", 1, ""),
                started("2026-06-01T10:04:00Z", "c", 1),
                ended("2026-06-01T10:05:00Z", "c", 1, ""),
            ],
        );
        let history = model.history(|_| true, None).ok().unwrap();
        assert_eq!(ids(&history), ["id-c-1", "id-a-1", "id-b-1"]);
    }

    #[test]
    fn history_reads_the_settle_reason_off_the_childs_child_ended() {
        let model = model_of(
            "settle",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended(
                    "2026-06-01T10:05:00Z",
                    "a",
                    1,
                    r#","settleReason":"manual""#,
                ),
                started("2026-06-01T10:06:00Z", "a", 2),
                ended("2026-06-01T10:07:00Z", "a", 2, ""),
            ],
        );
        let history = model.history(|_| true, None).ok().unwrap();
        let reasons: Vec<_> = history
            .children
            .iter()
            .map(|c| c.settle_reason.as_deref())
            .collect();
        assert_eq!(reasons, [None, Some("manual")]);
    }

    fn merged_later_of(merge: &str) -> bool {
        let model = model_of(
            "merged",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended(
                    "2026-06-01T10:01:00Z",
                    "a",
                    1,
                    r#","prUrl":"https://x/pull/5""#,
                ),
                merge.to_string(),
            ],
        );
        model.history(|_| true, None).ok().unwrap().children[0].merged_later
    }

    fn late_merge(at: &str) -> String {
        format!(r#"{{"at":"{at}","event":"pr-merged","project":"a","issue":"5","late":true}}"#)
    }

    #[test]
    fn a_late_merge_marks_the_child_even_in_the_second_it_ended() {
        assert!(merged_later_of(&late_merge("2026-06-01T11:00:00Z")));
        assert!(merged_later_of(&late_merge("2026-06-01T10:01:00Z")));
    }

    #[test]
    fn a_merge_of_another_issue_or_one_before_the_end_marks_nothing() {
        assert!(!merged_later_of(
            &late_merge("2026-06-01T11:00:00Z").replace("\"5\"", "\"6\"")
        ));
        assert!(!merged_later_of(
            r#"{"at":"2026-06-01T10:00:30Z","event":"pr-merged","project":"a","issue":"5","child":1,"childId":"id-a-1","prUrl":"https://x/pull/5"}"#
        ));
    }

    #[test]
    fn a_leftover_ask_to_stop_does_not_end_the_child_but_the_ones_that_follow_do() {
        let model = model_of(
            "leftover",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                leftover(
                    "2026-06-02T09:00:00Z",
                    "leftover-child-asked-to-stop",
                    "a",
                    1,
                ),
                leftover(
                    "2026-06-02T09:00:00Z",
                    "leftover-child-asked-to-stop",
                    "b",
                    1,
                ),
                leftover("2026-06-02T09:30:00Z", "leftover-child-gone", "b", 1),
            ],
        );
        let history = model.history(|_| true, None).ok().unwrap();
        assert_eq!(ids(&history), ["id-b-1"]);
        assert_eq!(
            history.children[0].ended_at.as_deref(),
            Some("2026-06-02T09:30:00Z")
        );
        let asked = model.child("id-a-1").ok().unwrap().unwrap();
        assert!(!asked.ended && asked.ended_at.is_none());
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
