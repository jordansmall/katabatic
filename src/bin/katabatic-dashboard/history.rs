//! The Ledger's History: the Children that have finished, latest finished first, under the day
//! each finished.

use std::time::SystemTime;

use katabatic::child::Outcome;
use katabatic::events::{Open, parse_rfc3339};

use crate::events;
use crate::ledger;
use crate::pages::{escape, external_link};
use crate::query::{MAX_HISTORY_DEPTH, Offset, Query, local};
// Here rather than in `tests`, so that module's imports read as they did before the move.
#[cfg(test)]
use crate::read_model::Explanation;
use crate::status::{Project, Tracker};

pub(crate) const DAY: u64 = 86_400;
pub(crate) const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
pub(crate) const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// History's section when the read model is unavailable: the explanation in place of the rows.
pub fn unavailable(explanation: &str) -> String {
    format!(
        "<section aria-labelledby=\"history-heading\" data-part=\"history\"><h2 id=\"history-heading\">History</h2>\n{explanation}\n</section>"
    )
}

pub fn render(
    history: &events::History,
    filter: &Filter,
    query: &Query,
    now: SystemTime,
    offset: Option<Offset>,
    removal_days: Option<u64>,
    projects: &[Project],
) -> String {
    let today = day_number(now, offset);
    let longest = history.children.iter().filter_map(duration).max();
    let mut body = filters(history, filter, query);
    let eventless = history.events.is_empty();
    if history.children.is_empty() && eventless && history.paged {
        let newest = format!("/{}", query.with("before", None));
        body.push_str(&format!(
            "<p>No older Child. <a href=\"{}\">Newest</a></p>\n",
            escape(&newest)
        ));
    } else if history.children.is_empty() && eventless {
        body.push_str(if *filter == Filter::default() {
            "<p>No Child has finished yet.</p>\n"
        } else {
            "<p>No finished Child matches.</p>\n"
        });
    }
    let mut current: Option<Option<u64>> = None;
    // Only the first match opens: a Child recorded twice would otherwise open two logs.
    let open_at = history
        .children
        .iter()
        .position(|child| ledger::is_open(child, query));
    // A Project's own events go among its Children by finish time, newest first.
    let mut events = history.events.iter().peekable();
    let mut children = history.children.iter().enumerate().peekable();
    loop {
        let event_first = match (children.peek(), events.peek()) {
            (None, None) => break,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (Some((_, child)), Some(event)) => child.ended_at.as_deref() < Some(event.at.as_str()),
        };
        let event = if event_first { events.next() } else { None };
        // An unreadable event has no row, so it must not open a day heading either.
        let event_row = match event {
            Some(event) => match events::project_event_row(event, offset) {
                Some(row) => Some(row),
                None => continue,
            },
            None => None,
        };
        // Rows are in finish order, so the finish day keeps each day's rows contiguous.
        let at = match event {
            Some(event) => Some(event.at.as_str()),
            None => children
                .peek()
                .and_then(|(_, child)| child.ended_at.as_deref()),
        };
        let day = at
            .and_then(parse_rfc3339)
            .map(|time| day_number(time, offset));
        if current != Some(day) {
            if current.is_some() {
                body.push_str("</ul>\n");
            }
            body.push_str(&format!(
                "<h3>{}</h3>\n<ul>\n",
                heading(day, today, at.map(|at| local(at, offset)).as_deref())
            ));
            current = Some(day);
        }
        if let Some(row) = event_row {
            body.push_str(&row);
            continue;
        }
        let Some((index, child)) = children.next() else {
            continue;
        };
        body.push_str(&row(
            child,
            Some(index) == open_at,
            longest,
            offset,
            query,
            removal_days,
            ledger::tracker_of(projects, &child.project),
        ));
    }
    if current.is_some() {
        body.push_str("</ul>\n");
    }
    if history.capped {
        body.push_str(&format!(
            "<p data-capped>History shows at most {MAX_HISTORY_DEPTH} Children at once.</p>\n"
        ));
    }
    if let Some(id) = &history.older {
        body.push_str(&format!(
            "<p><a data-older href=\"/{}\">Older</a></p>\n",
            escape(&query.without("through").with("before", Some(id)))
        ));
    } else if query.through().is_some() && !history.children.is_empty() {
        body.push_str("<p>No older Child.</p>\n");
    }
    format!(
        "<section aria-labelledby=\"history-heading\" data-part=\"history\"><h2 id=\"history-heading\">History</h2>\n{body}</section>"
    )
}

/// The heading row: the Events link, then links that set or drop one filter and keep every
/// other parameter of the page.
fn filters(history: &events::History, filter: &Filter, query: &Query) -> String {
    let link = |label: &str, name: &str, value: Option<&str>, active: bool| {
        // A changed filter starts History over from its newest row.
        let href = format!("/{}", query.without("before").with(name, value));
        let current = if active { " aria-current=\"true\"" } else { "" };
        format!(
            "<a href=\"{}\"{current}>{}</a>",
            escape(&href),
            escape(label)
        )
    };
    let mut links = vec![
        "<a href=\"/events\">All events</a>".to_string(),
        link("All", "project", None, filter.project.is_none()),
    ];
    // A name that is not plain would have to be percent-encoded, which the query never undoes.
    links.extend(
        history
            .projects
            .iter()
            .filter(|project| events::is_plain(project))
            .map(|project| {
                let active = filter.project == Some(project.as_str());
                link(project, "project", Some(project), active)
            }),
    );
    let failed = (!filter.failed).then_some("1");
    links.push(link("failures only", "failed", failed, filter.failed));
    format!("<p>{}</p>\n", links.join(" "))
}

fn row(
    child: &events::Child,
    is_open: bool,
    longest: Option<u64>,
    offset: Option<Offset>,
    query: &Query,
    removal_days: Option<u64>,
    tracker: Option<&Tracker>,
) -> String {
    let project = escape(&child.project);
    let slot = ledger::palette_slot(&child.project);
    let href = if is_open {
        Some(ledger::close_href(query))
    } else {
        ledger::open_href(child, query)
    };
    let issue_href = child
        .issue
        .as_deref()
        .and_then(|issue| ledger::issue_href(tracker, issue));
    let issue = child.issue.as_deref().map_or_else(
        || "no claim".into(),
        |issue| ledger::issue_html(tracker, issue),
    );
    let kind = child.kind.as_ref().map(|kind| escape(&kind.text()));
    // The anchor's `::after` is stretched over the row, so the PR link cannot nest inside it,
    // nor can the issue link: that one sits beside the anchor, which then holds only the kind.
    let work = match (href, issue_href) {
        (Some(href), Some(_)) => format!(
            "<span data-work>{issue} <a data-open href=\"{href}\" aria-label=\"{}\">{}</a></span>",
            if is_open {
                "Close Child log"
            } else {
                "Open Child log"
            },
            kind.unwrap_or_default()
        ),
        (href, _) => {
            let work = match kind {
                Some(kind) => format!("{issue} {kind}"),
                None => issue,
            };
            match href {
                Some(href) => format!("<a data-open href=\"{href}\">{work}</a>"),
                None => format!("<span>{work}</span>"),
            }
        }
    };
    let web_pr = child
        .pr_url
        .as_deref()
        .filter(|url| events::is_web_url(url));
    let outcome = outcome_cell(child, web_pr.is_some());
    let pull_request = web_pr.map_or_else(
        || "<span></span>".into(),
        |url| external_link("data-pr", url, "PR"),
    );
    // The logs sit inside the row's `<li>` so the open marking wraps both.
    let (open, logs) = if is_open {
        (
            " class=\"open\"",
            format!(
                "\n{}",
                ledger::open_logs(child, query, removal_days, "/", true)
            ),
        )
    } else {
        ("", String::new())
    };
    format!(
        "<li{open} data-tone=\"{}\" data-colour=\"{slot}\"{}><div>{} \
         <span><span data-colour=\"{slot}\"></span>{project}</span> {work} \
         {outcome} {} {pull_request}</div>{logs}</li>\n",
        tone(child).name(),
        ledger::key_attr(child.id.as_deref()),
        time(child, offset),
        run_length(duration(child), longest)
    )
}

fn is_complete(child: &events::Child) -> bool {
    child.outcome == Some(Open::Known(Outcome::Complete))
}

/// What became of a completed Child's pull request, from the reason its settle gave. An unknown
/// reason has no label, so the outcome keeps its own word.
fn settle_label(child: &events::Child) -> Option<(&'static str, &'static str)> {
    if !is_complete(child) {
        return None;
    }
    let (label, colour) = match child.settle_reason.as_deref()? {
        "merged" => ("merged", "success"),
        "auto-merge-enqueued" => ("auto-merge queued", "warning"),
        "manual"
        | "merge-guard-hit"
        | "merge-guard-check-error"
        | "tuning-provenance"
        | "merge-blocked" => ("left open", "warning"),
        _ => return None,
    };
    if child.merged_later && colour == "warning" {
        return Some(("merged later", "success"));
    }
    Some((label, colour))
}

/// The outcome span: a research Child's verdict word, titled `verdict`, else for a row with a pull
/// request the settle reason, as written, in its title. `data-settle` colours the label on its
/// own: the row's tone is still success for a pull request left open, and it must stay that way
/// for `failures only`.
fn outcome_cell(child: &events::Child, has_pull_request: bool) -> String {
    if let Some(word) = verdict(child) {
        let colour = match word {
            "recommend" => "success",
            "unclear" => "warning",
            "reject" => "muted",
            _ => "neutral",
        };
        let word = escape(word);
        return format!(
            "<span data-outcome data-settle=\"{colour}\" title=\"verdict\">{word}</span>"
        );
    }
    if !has_pull_request {
        return format!("<span data-outcome>{}</span>", escape(&outcome_text(child)));
    }
    let title = child
        .settle_reason
        .as_deref()
        .filter(|_| is_complete(child))
        .map_or_else(String::new, |reason| {
            format!(" title=\"{}\"", escape(reason))
        });
    match settle_label(child) {
        Some((text, colour)) => {
            format!("<span data-outcome data-settle=\"{colour}\"{title}>{text}</span>")
        }
        None => format!(
            "<span data-outcome{title}>{}</span>",
            escape(&outcome_text(child))
        ),
    }
}

/// The word a research Child gave as its verdict: a completed Child settled on `verdict`, whose
/// `why` reads `verdict <word>`.
fn verdict(child: &events::Child) -> Option<&str> {
    if !is_complete(child) || child.settle_reason.as_deref() != Some("verdict") {
        return None;
    }
    let word = child.why.as_deref()?.strip_prefix("verdict ")?.trim();
    (!word.is_empty()).then_some(word)
}

/// The event's own word: the verdict, else the outcome, else the reason it gave.
pub(crate) fn outcome_text(child: &events::Child) -> String {
    verdict(child).map_or_else(
        || {
            child
                .outcome
                .as_ref()
                .map(Open::text)
                .or_else(|| child.reason.as_ref().map(Open::text))
                .unwrap_or_else(|| "none recorded".into())
        },
        str::to_string,
    )
}

/// The end time, with the start in its title. The end is always on the day the row is filed
/// under, so it needs no date; the title carries the start's day and month when the Child began
/// on an earlier day than it ended, by the clock at the offset. Both are echoed from the Events
/// database, so a value that is not a timestamp is escaped rather than trusted. With an `ended_at`
/// that is not one there is no day to compare, so the title carries the start's date regardless.
fn time(child: &events::Child, offset: Option<Offset>) -> String {
    let ended_at = child.ended_at.as_deref();
    let title = child
        .started
        .as_deref()
        .map_or_else(String::new, |started| {
            let shown = if parse_rfc3339(started).is_some() {
                let started = local(started, offset);
                let same_day = ended_at.is_some_and(|at| {
                    parse_rfc3339(at).is_some() && local(at, offset)[..10] == started[..10]
                });
                if same_day {
                    started[11..16].to_string()
                } else {
                    let month = started[5..7].parse::<usize>().unwrap_or(1);
                    format!(
                        "{} {} {}",
                        started[8..10].trim_start_matches('0'),
                        &MONTHS[month.saturating_sub(1) % 12][..3],
                        &started[11..16]
                    )
                }
            } else {
                escape(started)
            };
            format!(" title=\"started {shown}\"")
        });
    match ended_at {
        Some(at) if parse_rfc3339(at).is_some() => {
            format!(
                "<time datetime=\"{at}\"{title}>{}</time>",
                &local(at, offset)[11..16]
            )
        }
        Some(at) => format!("<time{title}>{}</time>", escape(at)),
        None => format!("<time{title}>unknown</time>"),
    }
}

/// Seconds from start to end; none when either is missing or the end is before the start.
pub(crate) fn duration(child: &events::Child) -> Option<u64> {
    let started = parse_rfc3339(child.started.as_deref()?)?;
    let ended = parse_rfc3339(child.ended_at.as_deref()?)?;
    ended.duration_since(started).ok().map(|run| run.as_secs())
}

fn run_length(seconds: Option<u64>, longest: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return "<span></span>".into();
    };
    let percent = (seconds * 100)
        .checked_div(longest.unwrap_or(0))
        .unwrap_or(0);
    format!(
        "<span data-run><span data-track><span data-bar style=\"width: {percent}%\"></span></span>\
         <span>{}</span></span>",
        duration_text(seconds)
    )
}

/// Whole days since 1970-01-01, which was a Thursday, at the offset.
pub(crate) fn day_number(time: SystemTime, offset: Option<Offset>) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
        .saturating_add_signed(offset.map_or(0, Offset::seconds))
        / DAY
}

pub(crate) fn heading(day: Option<u64>, today: u64, at: Option<&str>) -> String {
    let (Some(day), Some(at)) = (day, at) else {
        return "Unknown day".into();
    };
    if day == today {
        return "Today".into();
    }
    if day + 1 == today {
        return "Yesterday".into();
    }
    // `at` parsed, so it is the fixed-width form and these slices are in range.
    let month = at[5..7].parse::<usize>().unwrap_or(1);
    format!(
        "{} {} {}",
        WEEKDAYS[((day + 4) % 7) as usize],
        at[8..10].trim_start_matches('0'),
        MONTHS[month.saturating_sub(1) % 12]
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tone {
    Success,
    Neutral,
    Failure,
}

impl Tone {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Tone::Success => "success",
            Tone::Neutral => "neutral",
            Tone::Failure => "failure",
        }
    }
}

/// What the query narrows History to: one Project, failures only, or both. Values are compared
/// as received, so a name that needs percent-encoding never matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filter<'a> {
    pub project: Option<&'a str>,
    pub failed: bool,
}

impl<'a> Filter<'a> {
    /// An empty `project` is absent, and `failed` is on only for exactly `1`.
    pub fn from_query(query: &Query<'a>) -> Self {
        Filter {
            project: query.get("project").filter(|project| !project.is_empty()),
            failed: query.get("failed") == Some("1"),
        }
    }

    pub fn keeps(&self, child: &events::Child) -> bool {
        self.project.is_none_or(|project| child.project == project)
            && (!self.failed || tone(child) == Tone::Failure)
    }
}

/// Success is a completed Child or a landed recovery. The reasons the program gives when it
/// found nothing to run are neutral; anything else, including no word at all, is a failure.
pub(crate) fn tone(child: &events::Child) -> Tone {
    let outcome = child.outcome.as_ref().map(Open::text);
    let recover = child.recover.as_ref().map(Open::text);
    let reason = child.reason.as_ref().map(Open::text);
    tone_of(outcome.as_deref(), recover.as_deref(), reason.as_deref())
}

/// The same rule over the three words of one `child-ended`, for a row that is not a whole Child.
pub(crate) fn tone_of(outcome: Option<&str>, recover: Option<&str>, reason: Option<&str>) -> Tone {
    if outcome == Some("complete") || recover == Some("landed") {
        Tone::Success
    } else if matches!(
        reason,
        Some("nothing-to-do" | "none-dispatchable" | "nothing-claimed")
    ) {
        Tone::Neutral
    } else {
        Tone::Failure
    }
}

fn duration_text(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, _) => format!("{minutes}m"),
        (hours, minutes, _) => format!("{hours}h {minutes:02}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_model::Unavailable;

    fn at(text: &str) -> SystemTime {
        parse_rfc3339(text).unwrap()
    }

    /// A word as the Read model reads it: a case when this build has one, else as written.
    fn open<T: serde::de::DeserializeOwned>(word: &str) -> Open<T> {
        serde_json::from_value(serde_json::Value::String(word.into())).unwrap()
    }

    fn show(history: &events::History, now: SystemTime, offset: Option<Offset>) -> String {
        render(
            history,
            &Filter::default(),
            &Query::parse(""),
            now,
            offset,
            None,
            &[],
        )
    }

    fn ended(at: &str) -> events::Child {
        events::Child {
            project: "alpha".into(),
            number: 1,
            ended: true,
            ended_at: Some(at.into()),
            ..events::Child::default()
        }
    }

    fn verdict_child(why: Option<&str>) -> events::Child {
        events::Child {
            outcome: Some(open("complete")),
            settle_reason: Some("verdict".into()),
            why: why.map(Into::into),
            ..ended("2026-01-02T03:04:05Z")
        }
    }

    #[test]
    fn a_verdict_span_needs_a_word_after_the_verdict_prefix() {
        for why in [None, Some("verdict"), Some("verdict   "), Some("recommend")] {
            assert_eq!(
                outcome_cell(&verdict_child(why), false),
                "<span data-outcome>complete</span>",
                "why {why:?}"
            );
        }
        assert_eq!(
            outcome_cell(&verdict_child(Some("verdict  recommend ")), false),
            "<span data-outcome data-settle=\"success\" title=\"verdict\">recommend</span>"
        );
    }

    #[test]
    fn a_verdict_outranks_the_settle_label_of_a_pull_request() {
        assert_eq!(
            outcome_cell(&verdict_child(Some("verdict reject")), true),
            "<span data-outcome data-settle=\"muted\" title=\"verdict\">reject</span>"
        );
    }

    fn history(children: Vec<events::Child>) -> events::History {
        events::History {
            children,
            events: Vec::new(),
            cursor_ended: None,
            projects: Vec::new(),
            older: None,
            paged: false,
            capped: false,
        }
    }

    #[test]
    fn rows_sit_under_utc_day_headings_relative_to_now() {
        let page = show(
            &history(vec![
                run("2026-12-23T00:00:00Z", "2026-12-23T00:00:00Z"),
                run("2026-12-22T23:59:59Z", "2026-12-22T23:59:59Z"),
                run("2026-12-21T09:30:00Z", "2026-12-21T09:30:00Z"),
            ]),
            at("2026-12-23T00:00:30Z"),
            None,
        );
        let headings: Vec<&str> = page
            .split("<h3>")
            .skip(1)
            .map(|part| part.split("</h3>").next().unwrap())
            .collect();
        assert_eq!(headings, ["Today", "Yesterday", "Monday 21 December"]);
    }

    #[test]
    fn a_row_near_midnight_moves_between_today_and_yesterday_with_the_offset() {
        let headings = |offset| {
            let page = show(
                &history(vec![run("2026-12-22T23:45:00Z", "2026-12-22T23:45:00Z")]),
                at("2026-12-23T00:30:00Z"),
                offset,
            );
            page.split("<h3>")
                .nth(1)
                .unwrap()
                .split("</h3>")
                .next()
                .unwrap()
                .to_string()
        };
        assert_eq!(headings(None), "Yesterday");
        assert_eq!(headings(Some(Offset::minutes(60))), "Today");
    }

    fn with(outcome: Option<&str>, recover: Option<&str>, reason: Option<&str>) -> events::Child {
        events::Child {
            outcome: outcome.map(open),
            recover: recover.map(open),
            reason: reason.map(open),
            ..ended("2026-12-23T10:00:00Z")
        }
    }

    #[test]
    fn the_tone_follows_what_the_event_says() {
        let tone = |child: events::Child| tone(&child);
        assert_eq!(tone(with(Some("complete"), None, None)), Tone::Success);
        assert_eq!(tone(with(None, Some("landed"), None)), Tone::Success);
        assert_eq!(tone(with(None, None, Some("nothing-to-do"))), Tone::Neutral);
        assert_eq!(
            tone(with(None, None, Some("none-dispatchable"))),
            Tone::Neutral
        );
        assert_eq!(
            tone(with(None, None, Some("nothing-claimed"))),
            Tone::Neutral
        );
        assert_eq!(tone(with(Some("failed"), None, None)), Tone::Failure);
        assert_eq!(tone(with(None, None, Some("box-absent"))), Tone::Failure);
        assert_eq!(tone(with(None, Some("released"), None)), Tone::Failure);
        assert_eq!(tone(with(None, None, None)), Tone::Failure);
    }

    #[test]
    fn the_start_names_its_date_only_when_it_is_on_an_earlier_day_than_the_end() {
        let page = |started, ended_at| {
            show(
                &history(vec![run(started, ended_at)]),
                at("2026-12-23T12:00:00Z"),
                None,
            )
        };
        assert!(
            page("2026-12-21T23:50:00Z", "2026-12-22T00:10:00Z")
                .contains("title=\"started 21 Dec 23:50\">00:10</time>")
        );
        assert!(
            page("2026-12-22T00:05:00Z", "2026-12-22T00:10:00Z")
                .contains("title=\"started 00:05\">00:10</time>")
        );
        assert!(
            page("not a time", "2026-12-22T00:10:00Z")
                .contains("title=\"started not a time\">00:10</time>")
        );
    }

    #[test]
    fn the_clock_times_and_the_same_day_test_are_at_the_offset() {
        let page = |offset| {
            show(
                &history(vec![run("2026-12-22T23:30:00Z", "2026-12-23T00:10:00Z")]),
                at("2026-12-23T12:00:00Z"),
                offset,
            )
        };
        assert!(page(None).contains("title=\"started 22 Dec 23:30\">00:10</time>"));
        assert!(page(Some(Offset::minutes(60))).contains("title=\"started 00:30\">01:10</time>"));
        assert!(page(Some(Offset::minutes(-90))).contains("title=\"started 22:00\">22:40</time>"));
    }

    #[test]
    fn every_tone_reaches_the_rendered_row() {
        let page = show(
            &history(vec![
                with(Some("complete"), None, None),
                with(None, None, Some("nothing-to-do")),
                with(Some("failed"), None, None),
            ]),
            at("2026-12-23T12:00:00Z"),
            None,
        );
        for tone in ["success", "neutral", "failure"] {
            assert_eq!(
                page.matches(&format!("data-tone=\"{tone}\"")).count(),
                1,
                "{tone} in {page}"
            );
        }
    }

    #[test]
    fn a_duration_reads_in_compact_form() {
        assert_eq!(duration_text(5), "5s");
        assert_eq!(duration_text(45), "45s");
        assert_eq!(duration_text(725), "12m");
        assert_eq!(duration_text(1380), "23m");
        assert_eq!(duration_text(6720), "1h 52m");
        assert_eq!(duration_text(3780), "1h 03m");
    }

    fn run(started: &str, ended_at: &str) -> events::Child {
        events::Child {
            started: Some(started.into()),
            ..ended(ended_at)
        }
    }

    #[test]
    fn each_bar_is_its_share_of_the_longest_run_shown() {
        let page = show(
            &history(vec![
                run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z"),
                run("2026-12-23T09:00:00Z", "2026-12-23T09:05:00Z"),
                run("2026-12-23T08:00:00Z", "2026-12-23T08:00:00Z"),
                ended("2026-12-23T07:00:00Z"),
            ]),
            at("2026-12-23T12:00:00Z"),
            None,
        );
        assert!(page.contains("<span>10m</span>"), "{page}");
        assert!(page.contains("<span>5m</span>"), "{page}");
        assert_eq!(page.matches("style=\"width: 100%\"").count(), 1);
        assert_eq!(page.matches("style=\"width: 50%\"").count(), 1);
        assert_eq!(page.matches("style=\"width: 0%\"").count(), 1);
        assert_eq!(page.matches("data-bar").count(), 3);
    }

    #[test]
    fn a_row_names_when_who_what_and_how_it_ended() {
        let child = events::Child {
            id: Some("01945f2c-0000-7000-8000-0000000000c1".into()),
            issue: Some("12".into()),
            kind: Some(open("work")),
            outcome: Some(open("complete")),
            pr_url: Some("https://example.com/pr/9".into()),
            ..run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z")
        };
        let page = show(&history(vec![child]), at("2026-12-23T12:00:00Z"), None);
        let slot = crate::ledger::palette_slot("alpha");
        for part in [
            "<time datetime=\"2026-12-23T10:10:00Z\" title=\"started 10:00\">10:10</time>",
            &format!(
                "<span><span data-colour=\"{slot}\"></span>alpha</span> <a data-open href=\"/?open=01945f2c-0000-7000-8000-0000000000c1\">#12 work</a>"
            ),
            "<span data-outcome>complete</span>",
            "<a data-pr href=\"https://example.com/pr/9\" target=\"_blank\" rel=\"noopener noreferrer\">PR<span class=\"visually-hidden\"> (opens in a new tab)</span></a>",
            "data-tone=\"success\"",
        ] {
            assert!(page.contains(part), "{part} missing from {page}");
        }
    }

    #[test]
    fn a_github_issue_links_beside_the_open_link_and_another_trackers_does_not() {
        let child = || events::Child {
            id: Some("01945f2c-0000-7000-8000-0000000000c1".into()),
            issue: Some("12".into()),
            kind: Some(open("work")),
            ..run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z")
        };
        let projects = |tracker: &str| -> Vec<Project> {
            vec![
                serde_json::from_str(&format!(r#"{{"name":"alpha","tracker":{tracker}}}"#))
                    .unwrap(),
            ]
        };
        let page = |projects: &[Project]| {
            render(
                &history(vec![child()]),
                &Filter::default(),
                &Query::parse(""),
                at("2026-12-23T12:00:00Z"),
                None,
                None,
                projects,
            )
        };
        let github = page(&projects(r#"{"name":"github","scope":"owner/repo"}"#));
        assert!(
            github.contains(
                "<span data-work><a href=\"https://github.com/owner/repo/issues/12\" target=\"_blank\" rel=\"noopener noreferrer\">#12<span class=\"visually-hidden\"> (opens in a new tab)</span></a> <a data-open href=\"/?open=01945f2c-0000-7000-8000-0000000000c1\" aria-label=\"Open Child log\">work</a></span>"
            ),
            "{github}"
        );
        let gitlab = page(&projects(r#"{"name":"gitlab","scope":"owner/repo"}"#));
        assert!(gitlab.contains(">#12 work</a>"), "{gitlab}");
        assert!(!gitlab.contains("/issues/"), "{gitlab}");
    }

    #[test]
    fn only_an_http_or_https_pull_request_is_linked() {
        for url in ["javascript:alert(1)", "file:///etc/passwd", "ftp://x/y"] {
            let child = events::Child {
                pr_url: Some(url.into()),
                ..run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z")
            };
            let page = show(&history(vec![child]), at("2026-12-23T12:00:00Z"), None);
            assert!(!page.contains(">PR</a>"), "{url}: {page}");
            assert!(!page.contains("href=\"javascript"), "{url}: {page}");
        }
        let child = events::Child {
            pr_url: Some("http://example.com/p?a=1&b=\"2\"".into()),
            ..run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z")
        };
        let page = show(&history(vec![child]), at("2026-12-23T12:00:00Z"), None);
        assert!(
            page.contains(
                "<a data-pr href=\"http://example.com/p?a=1&amp;b=&quot;2&quot;\" target=\"_blank\" rel=\"noopener noreferrer\">PR<span class=\"visually-hidden\"> (opens in a new tab)</span></a>"
            ),
            "{page}"
        );
    }

    #[test]
    fn a_child_with_no_issue_reads_no_claim() {
        let child = events::Child {
            kind: Some(open("work")),
            ..run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z")
        };
        let page = show(&history(vec![child]), at("2026-12-23T12:00:00Z"), None);
        assert!(page.contains(">no claim work</"), "{page}");
        let claimed = events::Child {
            issue: Some("7".into()),
            kind: Some(open("work")),
            ..run("2026-12-23T10:00:00Z", "2026-12-23T10:10:00Z")
        };
        let page = show(&history(vec![claimed]), at("2026-12-23T12:00:00Z"), None);
        assert!(!page.contains("no claim"), "{page}");
    }
    #[test]
    fn an_unavailable_read_model_is_explained_in_place_of_the_rows() {
        let page = unavailable(&Unavailable::Unopenable("<b>bad</b>".into()).explanation());
        assert!(
            page.starts_with("<section aria-labelledby=\"history-heading\" data-part=\"history\"><h2 id=\"history-heading\">History</h2>"),
            "{page}"
        );
        assert!(
            page.contains("cannot be opened: &lt;b&gt;bad&lt;/b&gt;"),
            "{page}"
        );
        assert!(!page.contains("<ul>") && !page.contains("No Child has finished yet."));
    }

    #[test]
    fn an_empty_history_says_so_and_links_to_all_events() {
        let page = show(&history(Vec::new()), at("2026-12-23T12:00:00Z"), None);
        assert!(page.contains("No Child has finished yet."));
        assert!(page.contains("<a href=\"/events\">All events</a>"));
        assert!(!page.contains("<h3>"));
    }

    #[test]
    fn values_from_events_are_escaped() {
        let child = events::Child {
            project: "<script>p</script>".into(),
            issue: Some("<i>".into()),
            kind: Some(open("<k>")),
            outcome: Some(open("<script>o</script>")),
            pr_url: Some("javascript:alert(1)".into()),
            started: Some("<s>".into()),
            ..ended("2026-12-23T10:10:00Z")
        };
        let page = show(&history(vec![child]), at("2026-12-23T12:00:00Z"), None);
        assert!(!page.contains("<script>"), "{page}");
        assert!(!page.contains("<i>") && !page.contains("<k>") && !page.contains("<s>"));
        assert!(page.contains("&lt;script&gt;o&lt;/script&gt;"));
        assert!(!page.contains("<a href=\"javascript"));
    }

    #[test]
    fn the_outcome_falls_back_to_the_reason_then_to_none_recorded() {
        let page = |child| show(&history(vec![child]), at("2026-12-23T12:00:00Z"), None);
        assert!(page(with(None, None, Some("box-absent"))).contains(">box-absent<"));
        assert!(page(with(None, None, None)).contains(">none recorded<"));
    }

    #[test]
    fn an_empty_project_in_the_query_filters_nothing() {
        assert_eq!(
            Filter::from_query(&Query::parse("project=&failed=1")),
            Filter {
                project: None,
                failed: true
            }
        );
    }

    #[test]
    fn a_filter_keeps_the_children_of_its_project_that_failed() {
        let child = |project: &str, outcome: &str| events::Child {
            project: project.into(),
            outcome: Some(open(outcome)),
            ..events::Child::default()
        };
        let filter = Filter {
            project: Some("alpha"),
            failed: true,
        };
        assert!(filter.keeps(&child("alpha", "failed")));
        assert!(!filter.keeps(&child("alpha", "complete")));
        assert!(!filter.keeps(&child("beta", "failed")));
        assert!(Filter::default().keeps(&child("beta", "complete")));
    }

    #[test]
    fn failures_only_drops_a_child_that_claimed_nothing() {
        let child = events::Child {
            reason: Some(open("nothing-claimed")),
            ..events::Child::default()
        };
        let failed = Filter {
            project: None,
            failed: true,
        };
        assert!(!failed.keeps(&child));
        assert!(Filter::default().keeps(&child));
    }
}
