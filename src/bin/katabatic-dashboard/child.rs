//! The Dashboard's Child page: one Child's facts and its logs, reached from a row of History or
//! the Events feed.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use katabatic::events::parse_rfc3339;

use crate::events::{Child, ProjectEvent, child_event_row, pull_request_link};
use crate::history;
use crate::logs;
use crate::markup::{escape, external_link, is_web_url, palette_slot};
use crate::parts;
use crate::query::{Offset, Query};
use crate::wording::{compact_duration, date_time_text};

/// The drill-in for one Child, from its row.
pub(crate) fn render(
    facts: &Child,
    image_builds: &[ProjectEvent],
    removal_days: Option<u64>,
    query: &Query,
    now: SystemTime,
) -> String {
    let (project, child) = (&facts.project, facts.number.to_string());
    // The read model returns only Children that started, so this is always the start.
    let started = facts.started.as_deref().unwrap_or_default();
    let offset = Offset::from_query(query);
    let outcome = if facts.ended {
        format!(
            "<dd data-outcome data-tone=\"{}\">{}</dd>",
            history::Tone::of(facts.result()).name(),
            escape(&history::outcome_text(facts))
        )
    } else {
        "<dd data-outcome>none yet: this Child is still running</dd>".into()
    };
    let instant = |at: &Option<String>| match at.as_deref() {
        Some(at) => date_time_text(at, offset),
        None => "unknown".into(),
    };
    let duration = if facts.ended {
        history::duration(facts).map_or("unknown".into(), compact_duration)
    } else {
        // A start in the future (a clock set back) is as recent as one can be.
        let since = facts
            .started
            .as_deref()
            .and_then(parse_rfc3339)
            .and_then(|start| {
                let epoch = start.duration_since(UNIX_EPOCH).ok()?.as_secs();
                let age = now.duration_since(start).unwrap_or(Duration::ZERO);
                Some(format!(
                    ", <span class=\"since\" data-since=\"{epoch}\">{}</span>",
                    compact_duration(age.as_secs())
                ))
            });
        format!("still running{}", since.unwrap_or_default())
    };
    let slot = palette_slot(project);
    let pull_request = facts
        .pr_url
        .as_deref()
        .map_or("none".into(), pull_request_link);
    // A line this Dashboard cannot read draws no row, and an empty list under its heading is noise.
    let lines: String = image_builds
        .iter()
        .filter_map(|event| child_event_row(event, offset))
        .collect();
    let image_builds = if lines.is_empty() {
        String::new()
    } else {
        format!("<h2>Box image</h2>\n<ul data-image-build>\n{lines}</ul>\n")
    };
    // A line only while the Child waits; the read model sets `ci_wait` for no ended Child. The
    // URLs come from an Events file, so only http and https ones are linked.
    let ci = facts.ci_wait.as_ref().map_or_else(String::new, |wait| {
        let run = wait.run_url.as_deref().filter(|url| is_web_url(url));
        let line = match (run, is_web_url(&wait.pr_url)) {
            (Some(run), _) => format!("waiting on CI run {}", pull_request_link(run)),
            (None, true) => format!(
                "waiting on CI for {}",
                external_link("", &wait.pr_url, "its PR")
            ),
            (None, false) => "waiting on CI".to_string(),
        };
        format!("<dt>CI</dt><dd>{line}</dd>\n")
    });
    let shown = |value: &Option<String>| value.as_deref().map_or("none".into(), escape);
    let logs = logs::open_logs(
        facts,
        query,
        removal_days,
        now,
        &format!("/child/{}", facts.id.as_deref().unwrap_or_default()),
        false,
    );
    format!(
        "<h1>Child {} of {}, started {}</h1>\n<section aria-label=\"Child\" data-part=\"{part}\" data-colour=\"{slot}\">\n\
         <dl>\n<dt>Project</dt><dd><span data-colour=\"{slot}\"></span>{}</dd>\n\
         <dt>Kind</dt><dd>{}</dd>\n<dt>Issue</dt><dd>{}</dd>\n<dt>Slot</dt><dd>{}</dd>\n\
         <dt>Outcome</dt>{outcome}\n<dt>Note</dt><dd>{}</dd>\n<dt>Why</dt><dd>{}</dd>\n\
         <dt>Started</dt><dd>{}</dd>\n<dt>Ended</dt><dd>{}</dd>\n\
         <dt>Duration</dt><dd>{duration}</dd>\n{ci}\
         <dt>Pull request</dt><dd>{pull_request}</dd>\n</dl>\n{image_builds}{logs}\n</section>",
        escape(&child),
        escape(project),
        escape(started),
        escape(project),
        facts
            .kind
            .as_ref()
            .map_or("none".into(), |kind| escape(&kind.text())),
        shown(&facts.issue),
        shown(&facts.slot),
        shown(&facts.note),
        shown(&facts.why),
        instant(&facts.started),
        instant(&facts.ended_at),
        part = parts::CHILD.name(),
    )
}
