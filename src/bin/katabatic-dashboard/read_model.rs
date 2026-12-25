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

/// The first `leftover-child-gone` or `leftover-child-ended` of the Child `c`, if any.
const GONE_AT: &str = "(SELECT min(e.at) FROM events_v1 e WHERE e.child_id = c.id
                         AND e.kind IN ('leftover-child-gone', 'leftover-child-ended'))";

/// Whether the Child `c` was asked to stop by a leftover event.
const ASKED: &str = "EXISTS (SELECT 1 FROM events_v1 e WHERE e.child_id = c.id
                              AND e.kind = 'leftover-child-asked-to-stop')";

/// Every column `child_of` reads, in its order, of a Child `c` of `children_v1` as `reconciled`,
/// with what `children_v1` alone cannot say:
///
/// - The writer closes a row on any leftover event, an ask to stop included; but the Child may
///   still be running after that ask, so only `leftover-child-gone` and `leftover-child-ended`
///   end it, at the first of them. With neither the row reads as running again. Old events are
///   removed apart from the row, so with no leftover event left the row stands.
/// - `settle_reason` is the `settleReason` of the newest `child-ended`; no column holds it.
///
/// Each of these is read per row by `events_child_id`, and only for a row that needs it, so the
/// work follows the rows a query returns and not the events there are.
fn reconciled_columns() -> String {
    format!(
        "c.id, c.number, c.project, c.kind, c.slot,
         CASE WHEN c.ended_by = 'leftover' AND {GONE_AT} IS NULL AND {ASKED}
              THEN 'running' ELSE c.state END,
         c.started_at,
         CASE WHEN coalesce(c.ended_by, '') <> 'leftover' THEN c.ended_at
              ELSE coalesce({GONE_AT}, CASE WHEN {ASKED} THEN NULL ELSE c.ended_at END)
         END,
         c.outcome, c.reason, c.note, c.why, c.recover,
         -- The record can be written before `child-claimed` is, or without it ever being.
         CASE WHEN c.ended_by = 'leftover' AND c.issue IS NULL AND {GONE_AT} IS NOT NULL
              THEN (SELECT CAST(json_extract(e.event, '$.issue') AS TEXT) FROM events_v1 e
                    WHERE e.child_id = c.id
                      AND e.kind IN ('leftover-child-gone', 'leftover-child-ended')
                      AND json_extract(e.event, '$.issue') IS NOT NULL
                    ORDER BY e.at LIMIT 1)
              ELSE c.issue END,
         c.pr_url, c.child_log, c.pass_logs, c.pr_merged_at,
         (SELECT json_extract(e.event, '$.settleReason') FROM events_v1 e
          WHERE e.child_id = c.id AND e.kind = 'child-ended' ORDER BY e.at DESC LIMIT 1)"
    )
}

/// What makes a Child `c` an ended one for History, as `reconciled_columns` reads it: it started,
/// it ended at some time, it has a number and a Project, and a leftover ask to stop alone has not
/// closed it.
fn ended_child() -> String {
    format!(
        "c.state = 'ended' AND c.started_at IS NOT NULL AND c.ended_at IS NOT NULL
         AND c.number IS NOT NULL AND c.project IS NOT NULL
         AND (coalesce(c.ended_by, '') <> 'leftover' OR {GONE_AT} IS NOT NULL OR NOT {ASKED})"
    )
}

/// A row of `reconciled_columns` as a Child.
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

fn child_sql() -> String {
    let columns = reconciled_columns();
    format!(
        "SELECT {columns} FROM children_v1 c
         WHERE c.id = ?1 AND c.started_at IS NOT NULL AND c.state <> 'not-started'
           AND c.number IS NOT NULL AND c.project IS NOT NULL"
    )
}

/// The ended Children no leftover event closed, newest ended first, ties by identity: the writer
/// files UTC RFC 3339 times, which sort as text. Their end is the row's own `ended_at`, so
/// `children_ended` is in this order, no sort is needed and a reader that stops early reads no
/// further.
fn history_sql() -> String {
    let (columns, ended) = (reconciled_columns(), ended_child());
    format!(
        "SELECT {columns} FROM children_v1 c
         WHERE {ended} AND coalesce(c.ended_by, '') <> 'leftover'
         ORDER BY c.ended_at DESC, c.id ASC"
    )
}

/// The ended Children a leftover event closed, in the order of `history_sql` by their reconciled
/// end, which can come well after the row's `ended_at` (a first ask to stop closes the row).
/// Read whole, by `children_leftover`, as there are few (`state || ''` keeps the planner off
/// `children_ended`, whose rows are every ended Child); `history` merges the two.
fn history_leftovers_sql() -> String {
    let (columns, end) = (reconciled_columns(), reconciled_end());
    format!(
        "SELECT {columns} FROM children_v1 c
         WHERE c.ended_by = 'leftover' AND c.state || '' = 'ended'
           AND c.started_at IS NOT NULL AND c.ended_at IS NOT NULL
           AND c.number IS NOT NULL AND c.project IS NOT NULL
           AND ({GONE_AT} IS NOT NULL OR NOT {ASKED})
         ORDER BY {end} DESC, c.id ASC"
    )
}

/// Whether `a` comes before `b` in History: ended later, or at the same time with the lesser id.
/// Both rows have an `ended_at` (both queries require it), so `None` never sorts a row away.
fn precedes(a: &Child, b: &Child) -> bool {
    (&b.ended_at, &a.id) < (&a.ended_at, &b.id)
}

/// The Project of every ended Child, found by stepping from one Project to the next in
/// `children_project_number`, not by reading every Child.
fn projects_sql() -> String {
    let ended = ended_child();
    format!(
        "WITH RECURSIVE p(project) AS (
             SELECT (SELECT c.project FROM children_v1 c
                     WHERE c.project IS NOT NULL AND {ended} ORDER BY c.project LIMIT 1)
             UNION ALL
             SELECT (SELECT c.project FROM children_v1 c
                     WHERE c.project > p.project AND {ended} ORDER BY c.project LIMIT 1)
             FROM p WHERE p.project IS NOT NULL
         )
         SELECT project FROM p WHERE project IS NOT NULL"
    )
}

const CHILD_LOG_SQL: &str = "SELECT max(at) FROM events_v1
                             WHERE child_id = ?1 AND json_extract(event, '$.childLog') = ?2";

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
        let child = self
            .db
            .query_row(&child_sql(), [id], child_of)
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
                .query_row(CHILD_LOG_SQL, [id, log], |row| row.get(0))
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
    /// so it sorts by start).
    ///
    /// `keep` runs here rather than in the query because the failed tone is a rule of the page,
    /// and the limit counts the Children kept. Rows are read only as far as that takes. Only the
    /// Child `open` names has its Child log's time looked up; it is the one whose log shows.
    pub(crate) fn history(
        &self,
        keep: impl Fn(&Child) -> bool,
        open: Option<&str>,
    ) -> Result<History, Unavailable> {
        let mut leftovers = {
            let mut statement = self
                .db
                .prepare(&history_leftovers_sql())
                .map_err(unreadable)?;
            statement
                .query_map([], child_of)
                .map_err(unreadable)?
                .collect::<Result<std::collections::VecDeque<_>, _>>()
                .map_err(unreadable)?
        };
        let mut statement = self.db.prepare(&history_sql()).map_err(unreadable)?;
        let mut rows = statement.query([]).map_err(unreadable)?;
        let mut ahead = None;
        let mut children = Vec::new();
        while children.len() < HISTORY_LIMIT {
            if ahead.is_none() {
                ahead = match rows.next().map_err(unreadable)? {
                    Some(row) => Some(child_of(row).map_err(unreadable)?),
                    None => None,
                };
            }
            let from_leftovers = match (&ahead, leftovers.front()) {
                (None, None) => break,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (Some(plain), Some(left)) => precedes(left, plain),
            };
            let picked = if from_leftovers {
                leftovers.pop_front()
            } else {
                ahead.take()
            };
            let Some(mut child) = picked else { break };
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
        let mut statement = self.db.prepare(&projects_sql()).map_err(unreadable)?;
        let projects = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(unreadable)?
            .collect::<Result<std::collections::BTreeSet<String>, _>>()
            .map_err(unreadable)?;
        Ok(History {
            children,
            projects: projects.into_iter().collect(),
        })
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

    /// The plan lines of `sql`, run with `parameters` bound.
    fn plan(model: &ReadModel, sql: &str, parameters: usize) -> Vec<String> {
        let mut statement = model
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let bound = vec![String::new(); parameters];
        statement
            .query_map(rusqlite::params_from_iter(bound), |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn a_request_reads_by_index_whatever_the_length_of_the_history() {
        let model = model_of("plan", &[]);
        for (sql, parameters) in [
            (child_sql(), 1),
            (history_sql(), 0),
            (history_leftovers_sql(), 0),
            (projects_sql(), 0),
            (CHILD_LOG_SQL.to_string(), 2),
        ] {
            let lines = plan(&model, &sql, parameters);
            // The one scan is the walk of the few rows a leftover event closed, by
            // `children_leftover`; `p` is the Projects query's own stepping.
            for line in &lines {
                let scan = line.starts_with("SCAN ")
                    && !(sql == history_leftovers_sql() && line.contains("children_leftover"))
                    && !line.starts_with("SCAN p")
                    && !line.starts_with("SCAN CONSTANT ROW");
                assert!(
                    !scan && !line.starts_with("MATERIALIZE"),
                    "{line}\n{lines:#?}"
                );
            }
        }
        // The rows come off `children_ended` already in order, to be read only as far as the page
        // needs; a sort beneath a subquery is of one Child's events.
        let history = plan(&model, &history_sql(), 0);
        let rows = history
            .iter()
            .take_while(|line| !line.starts_with("CORRELATED"));
        let rows: Vec<_> = rows.collect();
        assert_eq!(rows.len(), 1, "{history:#?}");
        assert!(rows[0].contains("children_ended"), "{history:#?}");
        // The leftover rows are read by their own index and sorted, however the end reconciles.
        let leftovers = plan(&model, &history_leftovers_sql(), 0);
        assert!(leftovers[0].contains("children_leftover"), "{leftovers:#?}");
        assert!(
            leftovers
                .iter()
                .all(|line| !line.contains("children_ended")),
            "{leftovers:#?}"
        );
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
    fn history_orders_a_leftover_child_by_its_reconciled_end() {
        let model = model_of(
            "order-leftover",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                started("2026-06-01T10:00:01Z", "b", 1),
                leftover(
                    "2026-06-01T11:00:00Z",
                    "leftover-child-asked-to-stop",
                    "a",
                    1,
                ),
                ended("2026-06-01T11:30:00Z", "b", 1, ""),
                leftover("2026-06-01T12:00:00Z", "leftover-child-gone", "a", 1),
            ],
        );
        let history = model.history(|_| true, None).ok().unwrap();
        assert_eq!(ids(&history), ["id-a-1", "id-b-1"]);
    }

    #[test]
    fn history_skips_an_ended_child_with_no_number_or_no_project() {
        let model = model_of(
            "skip-unnamed",
            &[
                started("2026-06-01T10:00:00Z", "a", 1),
                ended("2026-06-01T10:01:00Z", "a", 1, ""),
                r#"{"at":"2026-06-01T10:02:00Z","event":"child-started","project":"a","childId":"no-number","kind":"work"}"#.to_string(),
                r#"{"at":"2026-06-01T10:03:00Z","event":"child-ended","project":"a","childId":"no-number","outcome":"complete"}"#.to_string(),
                r#"{"at":"2026-06-01T10:04:00Z","event":"child-started","child":2,"childId":"no-project","kind":"work"}"#.to_string(),
                r#"{"at":"2026-06-01T10:05:00Z","event":"child-ended","child":2,"childId":"no-project","outcome":"complete"}"#.to_string(),
            ],
        );
        let history = model.history(|_| true, None).ok().unwrap();
        assert_eq!(ids(&history), ["id-a-1"]);
        assert_eq!(history.projects, ["a"]);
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
