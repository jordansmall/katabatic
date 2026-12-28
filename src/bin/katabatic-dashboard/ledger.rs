//! The Ledger: the Dashboard's front page, read at a glance.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::events;
use crate::logs;
use crate::pages::{escape, external_link};
use crate::parts;
use crate::query::{Offset, Query, local};
use crate::read_model::{Explanation, Holder, Outcome, ReadModel, RequestAnswer, Unavailable};
use crate::readable;
use crate::wording::{compact_duration, hour_minute, time_text};
use katabatic::events::parse_rfc3339;
use katabatic::requests::Kind;
use katabatic::status_reader::{Child, Project, Slot, Status, Tracker};

/// What a page needs to offer actions: its token, and why the buttons that need Katabatic
/// running cannot be pressed when they cannot. Pause and Resume work with Katabatic down, as the
/// commands do.
pub struct Offered<'a> {
    pub token: &'a str,
    pub unavailable: Option<String>,
}

/// `usage` is the already rendered Last 24 hours section.
pub fn render(
    status: &Status,
    query: &Query,
    now: SystemTime,
    offset: Option<Offset>,
    usage: &str,
    model: Result<&ReadModel, &Unavailable>,
    offered: Option<&Offered>,
) -> String {
    let (by_slot, unavailable) = children_by_slot(status, model);
    let asked = asked_abort(query, model, offset);
    let asked_project = asked_project(query, model, offset);
    format!(
        "<section aria-labelledby=\"headline-heading\" data-part=\"{headline}\"><h2 id=\"headline-heading\" class=\"visually-hidden\">Headline</h2><p>{}</p></section>\n\
         <section aria-labelledby=\"slots-heading\" data-part=\"{slots}\"><h2 id=\"slots-heading\" class=\"visually-hidden\">Slots</h2><ul style=\"--slot-width: {}ch\">\n{}</ul></section>\n\
         <section aria-labelledby=\"projects-heading\" data-part=\"{projects}\"><h2 id=\"projects-heading\" class=\"visually-hidden\">Projects</h2><ul>\n{}</ul></section>\n\
         {}\n{}",
        headline(status),
        slot_width(status),
        status
            .pool
            .slots
            .iter()
            .map(|slot| slot_item(status, slot, matched(&by_slot, slot), query))
            .collect::<String>(),
        status
            .projects
            .iter()
            .map(|project| format!(
                "<li>{}</li>\n",
                project_line(project, query, now, offset, offered, asked_project.as_ref())
            ))
            .collect::<String>(),
        usage,
        running(
            status,
            &by_slot,
            unavailable,
            query,
            now,
            offset,
            offered,
            asked.as_ref()
        ),
        headline = parts::HEADLINE.name(),
        slots = parts::SLOTS.name(),
        projects = parts::PROJECTS.name()
    )
}

#[expect(clippy::too_many_arguments)]
fn running(
    status: &Status,
    by_slot: &[(u64, events::Child)],
    unavailable: Option<String>,
    query: &Query,
    now: SystemTime,
    offset: Option<Offset>,
    offered: Option<&Offered>,
    asked: Option<&AbortAsked>,
) -> String {
    let mut busy: Vec<(&Slot, Option<SystemTime>, Option<&events::Child>)> = status
        .pool
        .slots
        .iter()
        .filter(|slot| slot.state == "busy")
        .map(|slot| {
            let matched = matched(by_slot, slot);
            (slot, started(status, slot, matched), matched)
        })
        .collect();
    // Stable, so Slots that started together (or not at all) keep Slot order.
    busy.sort_by_key(|(_, started, _)| (started.is_none(), *started));
    let cards: String = busy
        .iter()
        .map(|(slot, _, matched)| card(status, slot, *matched, query, now, offset, offered, asked))
        .collect();
    // The Child usually ended, which is why the Request was refused: the answer is still owed.
    let unplaced = asked
        .filter(|asked| !busy.iter().any(|(_, _, matched)| is_asked(asked, *matched)))
        .map_or("", |asked| asked.line.as_str());
    if cards.is_empty() {
        return format!(
            "<section aria-labelledby=\"running-heading\" data-part=\"{part}\"><h2 id=\"running-heading\">Running</h2>{unplaced}<p>Nothing is running.</p></section>",
            part = parts::RUNNING.name()
        );
    }
    let explanation = unavailable.unwrap_or_default();
    format!(
        "<section aria-labelledby=\"running-heading\" data-part=\"{part}\"><h2 id=\"running-heading\">Running</h2>{unplaced}<ul>\n{cards}</ul>{explanation}</section>",
        part = parts::RUNNING.name()
    )
}

/// The read model's Child of each busy Slot, by Slot: the status file says who holds each (a live
/// Child, or for a busy Slot with none, its leftover) and the read model pairs them with rows.
/// Also why the read model could not be asked, when so: the cards then hold only what the status
/// file gives.
fn children_by_slot(
    status: &Status,
    model: Result<&ReadModel, &Unavailable>,
) -> (Vec<(u64, events::Child)>, Option<String>) {
    let model = match model {
        Ok(model) => model,
        Err(why) => return (Vec::new(), Some(why.explanation())),
    };
    let mut holders = Vec::new();
    for child in &status.children {
        if let (Some(project), Some(number), Some(slot)) =
            (child.project.as_deref(), child.child, child.slot)
        {
            holders.push(Holder {
                slot,
                project,
                child: number,
                leftover: false,
            });
        }
    }
    for slot in status.pool.slots.iter().filter(|s| s.state == "busy") {
        // A live Child holds the Slot even when no row matched it, so its leftover stays out.
        if live_child(status, slot).is_some() {
            continue;
        }
        if let Some(leftover) = status.leftovers.iter().find(|l| Some(l.slot) == slot.slot)
            && let (Some(project), Some(number)) = (leftover.project.as_deref(), leftover.child)
        {
            holders.push(Holder {
                slot: slot.slot.unwrap_or_default(),
                project,
                child: number,
                leftover: true,
            });
        }
    }
    let found = model.children_of_slots(&holders);
    (
        found.children,
        found.unavailable.map(|why| why.explanation()),
    )
}

/// The Child a busy Slot holds, if the read model has it.
fn matched<'a>(by_slot: &'a [(u64, events::Child)], slot: &Slot) -> Option<&'a events::Child> {
    by_slot
        .iter()
        .find(|(slot_of, _)| Some(*slot_of) == slot.slot)
        .map(|(_, child)| child)
}

/// When the Slot's Child started: the read model says, else (for a live Child) the status file.
fn started(status: &Status, slot: &Slot, matched: Option<&events::Child>) -> Option<SystemTime> {
    matched
        .and_then(|matched| matched.started.as_deref())
        .or_else(|| live_child(status, slot)?.started.as_deref())
        .and_then(parse_rfc3339)
}

/// The Child an abort Request asked about, and the line saying what Katabatic has answered.
struct AbortAsked<'a> {
    child: &'a str,
    line: String,
}

fn is_asked(asked: &AbortAsked, matched: Option<&events::Child>) -> bool {
    matched.and_then(|child| child.id.as_deref()) == Some(asked.child)
}

/// The state of the abort Request the query names, read from the Events database like any event:
/// waiting until an event names its id, then accepted or refused. Shown whether or not actions
/// are on, as it only reads. With no read model there is nothing to read, and the page already
/// says so. An answer naming another kind or Child shows nothing: the id is only a query value,
/// so any Request's can be named.
fn asked_abort<'a>(
    query: &Query<'a>,
    model: Result<&ReadModel, &Unavailable>,
    offset: Option<Offset>,
) -> Option<AbortAsked<'a>> {
    let (request, child) = query.asked_abort()?;
    let words = answer_in_words(
        model,
        offset,
        request,
        (Kind::Abort, child),
        ("Abort asked", "Aborting since", "Abort refused"),
    )?;
    Some(AbortAsked {
        child,
        line: note(&words),
    })
}

/// A Project's Request the query names, as its place and card show it.
pub(crate) struct ProjectAsked<'a> {
    project: &'a str,
    line: String,
}

impl ProjectAsked<'_> {
    /// The answer's line when `project` is the one the Request named, else nothing.
    pub(crate) fn line_for<'a>(asked: Option<&'a Self>, project: &str) -> &'a str {
        asked
            .filter(|asked| asked.project == project)
            .map_or("", |asked| asked.line.as_str())
    }
}

/// The state of the check-now or try-again Request the query names, read as `asked_abort` does.
pub(crate) fn asked_project<'a>(
    query: &Query<'a>,
    model: Result<&ReadModel, &Unavailable>,
    offset: Option<Offset>,
) -> Option<ProjectAsked<'a>> {
    let (request, action, project) = query.asked_project()?;
    let (kind, words) = if action == "check-now" {
        (
            Kind::CheckNow,
            ("Check asked", "Check accepted at", "Check refused"),
        )
    } else {
        (
            Kind::TryAgain,
            (
                "Try again asked",
                "Try again accepted at",
                "Try again refused",
            ),
        )
    };
    let words = answer_in_words(model, offset, request, (kind, project), words)?;
    Some(ProjectAsked {
        project,
        line: note(&words),
    })
}

fn note(words: &str) -> String {
    format!("<p class=\"note\">{}</p>\n", escape(words))
}

/// What Katabatic has answered Request `request`, which must be of `kind` and name `target`:
/// `asked` while nothing has, then `accepted` and the time, or `refused` and the reason.
fn answer_in_words(
    model: Result<&ReadModel, &Unavailable>,
    offset: Option<Offset>,
    request: &str,
    (kind_asked, target_asked): (Kind, &str),
    (asked, accepted, refused): (&str, &str, &str),
) -> Option<String> {
    Some(match model.ok()?.request_answer(request).ok()? {
        RequestAnswer::Pending => format!("{asked}: waiting for Katabatic"),
        RequestAnswer::Answered {
            at,
            kind,
            target,
            outcome,
        } => {
            // A refusal of an unreadable Request names neither, so only a named mismatch hides it.
            if kind.is_some_and(|kind| kind != kind_asked)
                || target.is_some_and(|target| target != target_asked)
            {
                return None;
            }
            match outcome {
                Outcome::Accepted => {
                    // Only the exact `…Z` form parses, so its HH:MM sits at a fixed place.
                    let time = if parse_rfc3339(&at).is_some() {
                        hour_minute(&local(&at, offset)).to_string()
                    } else {
                        at
                    };
                    format!("{accepted} {time}")
                }
                Outcome::Refused(reason) => {
                    format!("{refused}: {}", events::refusal_in_words(&reason))
                }
            }
        }
    })
}

#[expect(clippy::too_many_arguments)]
fn card(
    status: &Status,
    slot: &Slot,
    matched: Option<&events::Child>,
    query: &Query,
    now: SystemTime,
    offset: Option<Offset>,
    offered: Option<&Offered>,
    asked: Option<&AbortAsked>,
) -> String {
    let started = started(status, slot, matched);
    let project = slot.project.as_deref().unwrap_or("");
    let (issue, kind) = held(status, slot);
    let tracker = tracker_of(&status.projects, project);
    let linked_issue = issue.is_some_and(|issue| issue_href(tracker, issue).is_some());
    let issue = issue.map_or_else(
        || "claiming".to_string(),
        |issue| issue_html(tracker, issue),
    );
    let kind = kind.map_or_else(String::new, |kind| format!(" <em>{}</em>", escape(kind)));
    let waiting = live_child(status, slot)
        .and_then(|child| child.waiting.as_ref())
        .map_or_else(String::new, |waiting| {
            format!(
                " <span class=\"note\">{}</span>",
                waiting_note(waiting.reset.as_deref(), offset)
            )
        });
    // A start in the future (a clock set back) is as recent as one can be.
    let since = started.map_or_else(String::new, |started| {
        let age = now.duration_since(started).unwrap_or(Duration::ZERO);
        let instant = started.duration_since(UNIX_EPOCH).map_or_else(
            |_| String::new(),
            |epoch| format!(" data-since=\"{}\"", epoch.as_secs()),
        );
        format!(
            " <span class=\"since\"{instant}>{}</span>",
            compact_duration(age.as_secs())
        )
    });
    let open = matched.filter(|child| is_open(child, query));
    // The logs replace the peek: they show far more of the same Child log.
    let peek = matched
        .filter(|_| open.is_none())
        .and_then(|matched| matched.child_log.as_deref())
        .and_then(peek)
        .map_or_else(String::new, |lines| {
            format!("\n<pre class=\"peek\">{}</pre>", escape(&lines))
        });
    let chip = matched
        .and_then(|matched| matched.phase.as_deref())
        .map_or_else(String::new, |phase| {
            format!(" <span class=\"chip\">{}</span>", escape(phase))
        });
    // Only the read model knows a Child's durable id, so a Child it lacks cannot be named and
    // gets no button.
    let abort = offered.zip(matched.and_then(|child| child.id.as_deref()));
    let abort_button = abort.map_or_else(String::new, |(offered, id)| abort_button(offered, id));
    // Timer and Abort wrap as one, so a wrapped line keeps Abort at its end beside the timer.
    let run_end = if abort_button.is_empty() {
        since
    } else {
        format!(
            " <span class=\"run-end\">{}{abort_button}</span>",
            since.trim_start()
        )
    };
    let run_line = format!(
        "<span class=\"run-line\"><i class=\"dot\"></i><b>{}</b> <span class=\"issue\">{issue}</span>{kind}\
         {chip}{waiting}{run_end}</span>",
        escape(project),
    );
    // The tabs are links, so the logs sit after the card's link rather than inside it.
    let logs = open.map_or_else(String::new, |open| {
        let removal_days = status.katabatic.removal_days();
        open_logs(open, query, removal_days, now, "/", true)
    });
    // An open card links because it toggles shut, as History's open row does; that needs no
    // plain id, so it links even when its Child's id is not plain.
    let card_link = if open.is_some() {
        Some(close_href(query))
    } else {
        matched.and_then(|child| open_href(child, query))
    };
    let verb = if open.is_some() { "Close" } else { "Open" };
    let card = match card_link {
        // An anchor cannot nest in the card's own link, so that link is stretched over the card
        // from beside the line, leaving the issue link and the Abort button above it.
        Some(href) if linked_issue || abort.is_some() => format!(
            "<div class=\"card\">{run_line}<a class=\"card-open\" href=\"{href}\" aria-label=\"{verb} Child log\"></a></div>{peek}",
        ),
        Some(href) => {
            format!("<a href=\"{href}\" aria-label=\"{verb} Child log\">{run_line}</a>{peek}")
        }
        None => format!("{run_line}{peek}"),
    };
    // Beside the card, not in it: a form cannot nest in the card's link.
    let abort = abort.map_or_else(String::new, |(offered, id)| abort_dialog(offered, id));
    let asked = asked
        .filter(|asked| is_asked(asked, matched))
        .map_or("", |asked| asked.line.as_str());
    format!(
        "<li data-colour=\"{}\"{}>{card}{asked}{abort}{logs}</li>\n",
        palette_slot(project),
        key_attr(matched.and_then(|child| child.id.as_deref()))
    )
}

/// The id of the abort dialog of the Child `id`. A Child's id may hold any text, so all but
/// ASCII letters, digits and `-` become `_` and two hex digits per byte, which keeps it unique.
fn abort_dialog_id(id: &str) -> String {
    let mut dialog = String::from("abort-");
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' {
            dialog.push(char::from(byte));
        } else {
            dialog.push_str(&format!("_{byte:02x}"));
        }
    }
    dialog
}

/// The trash can glyph of the Child `id`, drawn like the Project actions' glyphs. It names no
/// command: the Ledger's script opens the dialog `data-abort` names, so without script it does
/// nothing. A stopped Katabatic leaves it disabled; the reason shows under the card.
fn abort_button(offered: &Offered, id: &str) -> String {
    let disabled = if offered.unavailable.is_some() {
        " disabled"
    } else {
        ""
    };
    format!(
        " <button type=\"button\" class=\"glyph\" aria-label=\"Abort\" data-abort=\"{}\"{disabled}>\
         <svg {SVG_FRAME}>{TRASH_CAN}</svg></button>",
        abort_dialog_id(id)
    )
}

/// The modal confirming the abort of the Child `id`. Its form posts without script; only opening
/// and closing the dialog (`data-abort`, `data-close`) need the Ledger's script. It is kept while
/// Katabatic is stopped, its submit disabled, so the page still carries the token.
fn abort_dialog(offered: &Offered, id: &str) -> String {
    let (disabled, why) = match &offered.unavailable {
        Some(why) => (
            " disabled",
            format!("<p class=\"note\">{}</p>", escape(why)),
        ),
        None => ("", String::new()),
    };
    let dialog = abort_dialog_id(id);
    format!(
        "{why}<dialog id=\"{dialog}\" aria-label=\"Abort {}\">\n\
         <p>The Child stops mid-work, cleans up its Boxes and hands the issue back for another \
         run. This can't be taken back.</p>\n\
         <form method=\"post\" action=\"/abort\">\
         <input type=\"hidden\" name=\"child\" value=\"{}\">\
         <input type=\"hidden\" name=\"token\" value=\"{}\">\
         <button type=\"submit\"{disabled}>Abort this Child</button>\
         <button type=\"button\" data-close>Cancel</button>\
         </form></dialog>\n",
        escape(id),
        escape(id),
        escape(offered.token)
    )
}

/// The last `window` bytes of the file at `path`, as text, from the first whole line in them.
/// A cut window with no line break holds only part of one line: `keep_unbroken` keeps it, else
/// the text is empty.
fn tail(path: &str, window: u64, keep_unbroken: bool) -> Option<String> {
    let (mut file, length) = logs::open_regular(Path::new(path))?;
    let start = length.saturating_sub(window);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(window).read_to_end(&mut bytes).ok()?;
    if start > 0 {
        // A window cut mid-file starts inside a line.
        match bytes.iter().position(|&b| b == b'\n') {
            Some(i) => {
                bytes.drain(..=i);
            }
            None if !keep_unbroken => bytes.clear(),
            None => {}
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The last three lines of the Child log at `path`, from at most its last 4 KiB.
fn peek(path: &str) -> Option<String> {
    let text = tail(path, 4096, false)?;
    if text.trim().is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(&text).lines().collect();
    Some(lines[lines.len().saturating_sub(3)..].join("\n"))
}

fn waiting_note(reset: Option<&str>, offset: Option<Offset>) -> String {
    match reset {
        None => "waiting out a limit".into(),
        // Only the exact `…Z` form parses, so its HH:MM sits at a fixed place.
        Some(text) if parse_rfc3339(text).is_some() => {
            format!(
                "waiting out a limit, resets {}",
                hour_minute(&local(text, offset))
            )
        }
        Some(text) => format!("waiting out a limit, resets {}", escape(text)),
    }
}

fn live_child<'a>(status: &'a Status, slot: &Slot) -> Option<&'a Child> {
    status.children.iter().find(|child| child.slot == slot.slot)
}

#[derive(Clone, Copy)]
pub(crate) enum Tone {
    Warning,
    Failure,
    Muted,
}

impl Tone {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Tone::Warning => "warning",
            Tone::Failure => "failure",
            Tone::Muted => "muted",
        }
    }
}

fn project_line(
    project: &Project,
    query: &Query,
    now: SystemTime,
    offset: Option<Offset>,
    offered: Option<&Offered>,
    asked: Option<&ProjectAsked>,
) -> String {
    let (word, tone) = state_word(project);
    let name = escape(&project.name);
    let name = if events::is_plain(&project.name) {
        let settings = query.settings();
        let href = escape(&format!("/projects{settings}#{}", project.name));
        format!("<a href=\"{href}\">{name}</a>")
    } else {
        name
    };
    // Disabled and asleep outrank Paused and show no end.
    let until = match &project.pause {
        Some(pause) if word == "Paused" => {
            format!(" until {}", time_text(&pause.ends, offset, now))
        }
        _ => String::new(),
    };
    let actions = offered.map_or_else(String::new, |offered| {
        project_actions(offered, project, Page::Ledger)
    });
    let asked = ProjectAsked::line_for(asked, &project.name);
    format!(
        "<span data-colour=\"{}\"></span> {} <span data-tone=\"{}\">{}</span>{until}{actions}{asked}",
        palette_slot(&project.name),
        name,
        tone.name(),
        word
    )
}

/// The page a Project form is on, so its POST can send the operator back to it.
#[derive(Clone, Copy)]
pub(crate) enum Page {
    Ledger,
    Projects,
}

/// The forms that act on `project`: each posts the page's token and the Project's name. A refresh
/// replaces them with the page, so none may carry state the next render would not.
pub(crate) fn project_actions(offered: &Offered, project: &Project, page: Page) -> String {
    let name = escape(&project.name);
    let token = escape(offered.token);
    // The Ledger is where a POST returns to unless the form names the Projects page.
    let page = match page {
        Page::Ledger => "",
        Page::Projects => "<input type=\"hidden\" name=\"page\" value=\"projects\">",
    };
    // Check and Try again hand work to a running Katabatic; Pause and Resume only write the
    // pause file, which the commands do with Katabatic down.
    let (disabled, why) = match &offered.unavailable {
        Some(why) => (
            " disabled",
            format!(" <span class=\"note\">{}</span>", escape(why)),
        ),
        None => ("", String::new()),
    };
    let form = |action: &str, glyph: &Glyph, disabled: &str, why: &str| {
        let label = glyph.label;
        let drawing = glyph.drawing;
        format!(
            "<form method=\"post\" action=\"/{action}\">\
             <input type=\"hidden\" name=\"project\" value=\"{name}\">\
             <input type=\"hidden\" name=\"token\" value=\"{token}\">\
             {page}\
             <button type=\"submit\" class=\"glyph\" aria-label=\"{label}\"{disabled}>\
             <svg {SVG_FRAME}>{drawing}</svg></button>{why}</form>"
        )
    };
    let mut forms = vec![form("check-now", &CHECK, disabled, &why)];
    if project.backing_off.is_some() {
        forms.push(form("try-again", &TRY_AGAIN, disabled, &why));
    }
    if project.enabled == Some(false) {
        // `pauses::pause` and `resume` refuse a disabled Project, so offering them would only fail.
    } else if project.pause.is_some() {
        forms.push(form("resume", &RESUME, "", ""));
    } else {
        forms.push(form("pause", &PAUSE, "", ""));
    }
    format!("<div class=\"project-actions\">{}</div>", forms.concat())
}

/// A Project action's button: its accessible name, and the drawing inside its SVG.
struct Glyph {
    label: &'static str,
    drawing: &'static str,
}

/// Line drawings in the text colour; no `<title>`, which would put words inside the button.
const SVG_FRAME: &str = "viewBox=\"0 0 16 16\" width=\"16\" height=\"16\" fill=\"none\" \
     stroke=\"currentColor\" stroke-width=\"1.5\" stroke-linecap=\"round\" \
     stroke-linejoin=\"round\" aria-hidden=\"true\"";

/// The Abort glyph on a Running card; it is no Project action, so it is only a drawing.
const TRASH_CAN: &str = "<path d=\"M2.5 4h11M6 4V2.5h4V4\"/>\
     <path d=\"M3.75 4l.75 9.5h7l.75-9.5\"/><path d=\"M6.5 7v3.5M9.5 7v3.5\"/>";

const CHECK: Glyph = Glyph {
    label: "Check for work now",
    drawing: "<path d=\"M13 8a5 5 0 1 1-1.8-3.8\"/><path d=\"M12.5 1.5v3h-3\"/>",
};

const TRY_AGAIN: Glyph = Glyph {
    label: "Try again now",
    drawing: "<path d=\"M3 3.5v9l7-4.5z\" fill=\"currentColor\"/><path d=\"M13 3v10\"/>",
};

const PAUSE: Glyph = Glyph {
    label: "Pause",
    drawing: "<path d=\"M5.5 3v10M10.5 3v10\"/>",
};

const RESUME: Glyph = Glyph {
    label: "Resume",
    drawing: "<path d=\"M4.5 3v10l8-5z\" fill=\"currentColor\"/>",
};

/// The first condition that holds names the Project's state.
pub(crate) fn state_word(project: &Project) -> (String, Tone) {
    let running = project.running.unwrap_or_default();
    let has_demand = project
        .demand
        .values()
        .any(|demand| demand.count.is_some_and(|count| count > 0));
    if project.enabled == Some(false) {
        ("disabled".into(), Tone::Muted)
    } else if project.asleep {
        ("asleep".into(), Tone::Muted)
    } else if project.pause.is_some() {
        ("Paused".into(), Tone::Warning)
    } else if !project.held.is_empty() {
        ("Held".into(), Tone::Warning)
    } else if project.backing_off.is_some() {
        ("Backing off".into(), Tone::Failure)
    } else if project.probe_failed {
        ("probe failing".into(), Tone::Failure)
    } else if running > 0 {
        (format!("running {running}"), Tone::Muted)
    } else if has_demand {
        ("has Demand".into(), Tone::Muted)
    } else {
        ("idle".into(), Tone::Muted)
    }
}

const PALETTE: u64 = 8;

/// FNV-1a rather than `DefaultHasher`, whose output differs between runs.
/// Depends on the name alone, so adding a Project never recolours another.
pub(crate) fn palette_slot(name: &str) -> u64 {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    hash % PALETTE
}

fn slot_item(
    status: &Status,
    slot: &Slot,
    matched: Option<&events::Child>,
    query: &Query,
) -> String {
    let key = key_attr(Some(&slot.slot.unwrap_or_default().to_string()));
    if slot.state != "busy" {
        return format!("<li{key}>free</li>\n");
    }
    let project = slot.project.as_deref().unwrap_or("");
    let second = escape(&work(status, slot, " · "));
    format!(
        "<li data-colour=\"{}\"{key}>{}</li>\n",
        palette_slot(project),
        linked(
            format!("<b>{}</b> <span>{second}</span>", escape(project)),
            matched,
            query
        )
    )
}

/// `text` as a link that opens `matched`, when `open_href` can name it.
fn linked(text: String, matched: Option<&events::Child>, query: &Query) -> String {
    link_to(text, matched.and_then(|child| open_href(child, query)))
}

/// The `data-key` attribute the page script matches a card or row by across refreshes; none
/// without a `key`, since a Child the read model lacks has no durable identity.
pub(crate) fn key_attr(key: Option<&str>) -> String {
    key.map_or_else(String::new, |key| format!(" data-key=\"{}\"", escape(key)))
}

fn link_to(text: String, href: Option<String>) -> String {
    match href {
        Some(href) => format!("<a href=\"{href}\">{text}</a>"),
        None => text,
    }
}

/// The Tracker of the Project named `project`, when the status file gives it one.
pub(crate) fn tracker_of<'a>(projects: &'a [Project], project: &str) -> Option<&'a Tracker> {
    projects
        .iter()
        .find(|candidate| candidate.name == project)?
        .tracker
        .as_ref()
}

/// The page of `issue` on its Tracker, for the Trackers that have one to link to. Both
/// the scope and the issue come from files Katabatic does not control, so the link is built
/// only from a plain `owner/repo` and digits, which need no escaping; `external_link` escapes it.
pub(crate) fn issue_href(tracker: Option<&Tracker>, issue: &str) -> Option<String> {
    let tracker = tracker.filter(|tracker| tracker.name == "github")?;
    let (owner, repo) = tracker.scope.split_once('/')?;
    let plain = |segment: &str| events::is_plain(segment) && !matches!(segment, "." | "..");
    if !plain(owner)
        || !plain(repo)
        || issue.is_empty()
        || !issue.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("https://github.com/{owner}/{repo}/issues/{issue}"))
}

/// `issue` as `#number`, linked to its page when `issue_href` names one.
pub(crate) fn issue_html(tracker: Option<&Tracker>, issue: &str) -> String {
    let text = format!("#{issue}");
    match issue_href(tracker, issue) {
        Some(href) => external_link("", &href, &text),
        None => escape(&text),
    }
}

/// The escaped link that opens `child`, when it has a plain identity to name it by. The id is
/// raw, as `open` is compared as received. A newly opened Child starts on its Child log, so
/// `tab` is dropped.
pub(crate) fn open_href(child: &events::Child, query: &Query) -> Option<String> {
    let id = child.id.as_deref().filter(|id| events::is_plain(id))?;
    let href = format!("/{}", query.without("tab").with("open", Some(id)));
    Some(escape(&href))
}

/// The escaped link back to the page with no Child open: `open` and `tab` dropped, everything
/// else kept.
pub(crate) fn close_href(query: &Query) -> String {
    let href = format!("/{}", query.without("tab").with("open", None));
    escape(&href)
}

/// The width in `ch` of the widest Slot card's text, for the CSS to size every card from: CSS
/// cannot make wrapping cards share the width of the widest one's content. The strip is set in
/// proportional `system-ui`, so each glyph counts a conservative bound relative to "0" (see
/// `glyph_width`) and the estimate errs wide: too narrow would wrap the text. The bold name counts
/// 1.15x: 1.04 for its 0.78rem against the 0.75rem work line, and about 1.1 for weight 600.
/// At least the free card's "free".
fn slot_width(status: &Status) -> usize {
    let widest = status
        .pool
        .slots
        .iter()
        .filter(|slot| slot.state == "busy")
        .map(|slot| {
            let name = (line_width(slot.project.as_deref().unwrap_or("")) * 115).div_ceil(100);
            name.max(line_width(&work(status, slot, " · ")))
        })
        .fold(line_width("free"), usize::max);
    widest.div_ceil(10)
}

/// The width of `text` in tenths of `ch`, the width of a regular "0".
fn line_width(text: &str) -> usize {
    text.chars().map(glyph_width).sum()
}

/// An upper bound on the width of `c` in tenths of `ch` across common `system-ui` fonts, bold
/// included. Anything outside ASCII counts a full CJK em (about 1.8ch) plus margin, 2ch, which
/// overstates accented Latin.
fn glyph_width(c: char) -> usize {
    match c {
        'i' | 'j' | 'l' | 'I' | 'f' | 't' | 'r' | '.' | ',' | ':' | ';' | '\'' | '!' | '|'
        | '(' | ')' | '[' | ']' | '{' | '}' | ' ' => 8,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 18,
        'A'..='Z' | '#' | '+' | '=' | '<' | '>' | '~' | '^' | '&' => 14,
        c if c.is_ascii() => 11,
        _ => 20,
    }
}

/// The work in `slot` as unescaped text, `sep` between issue and kind. A Child with no issue has
/// not claimed one yet.
fn work(status: &Status, slot: &Slot, sep: &str) -> String {
    match held(status, slot) {
        (Some(issue), Some(kind)) => format!("#{issue}{sep}{kind}"),
        (Some(issue), None) => format!("#{issue}"),
        (None, Some(kind)) => format!("claiming{sep}{kind}"),
        (None, None) => "claiming".into(),
    }
}

/// The issue and kind of the work in `slot`: its live Child's, else its leftover's, which has no
/// kind.
fn held<'a>(status: &'a Status, slot: &Slot) -> (Option<&'a str>, Option<&'a str>) {
    if let Some(child) = live_child(status, slot) {
        return (child.issue.as_deref(), Some(&child.kind));
    }
    let leftover = status
        .leftovers
        .iter()
        .find(|leftover| Some(leftover.slot) == slot.slot);
    (leftover.and_then(|l| l.issue.as_deref()), None)
}

fn headline(status: &Status) -> String {
    let busy = status
        .pool
        .slots
        .iter()
        .filter(|slot| slot.state == "busy")
        .count() as u64;
    let size = status.pool.size.unwrap_or_default();
    let sentence = if busy == 0 {
        format!("all {} slots are free.", number(size))
    } else {
        format!("{} of {} slots in use.", number(busy), number(size))
    };
    capitalised(&sentence)
}

/// Zero to twelve as words, anything larger as digits.
fn number(n: u64) -> String {
    const WORDS: [&str; 13] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    usize::try_from(n)
        .ok()
        .and_then(|index| WORDS.get(index))
        .map_or_else(|| n.to_string(), |word| (*word).to_string())
}

fn capitalised(sentence: &str) -> String {
    let mut chars = sentence.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Whether `open` is the identity of `child`, compared as received.
pub(crate) fn is_open(child: &events::Child, query: &Query) -> bool {
    query
        .get("open")
        .is_some_and(|open| child.id.as_deref() == Some(open))
}

/// The open Child's logs: a tab for its Child log and one per Pass log, then the selected log.
/// The tabs and view toggle link to `page` (a path, as received) with the query kept; `close`
/// adds a link that closes the Child, which only the Ledger's and History's open Child have.
pub(crate) fn open_logs(
    found: &events::Child,
    query: &Query,
    removal_days: Option<u64>,
    now: SystemTime,
    page: &str,
    close: bool,
) -> String {
    let child_log = if found.child_log.is_some() {
        "Child log"
    } else {
        "Child log (none)"
    };
    // A tab that is not plain digits, or names no tab of this Child, is the Child log.
    let selected = query
        .get("tab")
        .filter(|tab| tab.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|tab| tab.parse::<usize>().ok())
        .filter(|&tab| tab <= found.pass_logs.len())
        .unwrap_or(0);
    let labels = std::iter::once(child_log.to_string())
        .chain((1..=found.pass_logs.len()).map(|n| format!("Pass log {n}")));
    let tabs: String = labels
        .enumerate()
        .map(|(n, label)| {
            let href = format!("{page}{}", query.with("tab", Some(&n.to_string())));
            let current = if n == selected {
                " aria-current=\"page\""
            } else {
                ""
            };
            format!(
                "<li><a href=\"{}\"{current}>{label}</a></li>\n",
                escape(&href)
            )
        })
        .collect();
    let (path, removable_at) = match selected {
        0 => (found.child_log.as_deref(), found.child_log_at.as_deref()),
        n => (Some(found.pass_logs[n - 1].as_str()), None),
    };
    let raw = query.get("log") == Some("raw");
    // Offered when any shown line is a JSON object, even if every such line is dropped.
    let mut toggle = String::new();
    let body = match path {
        None => "<p>none</p>".to_string(),
        Some(path) => match events::log_state(path, removable_at, removal_days, now) {
            events::LogState::Pruned => "<p><span class=\"pruned\">pruned</span></p>".into(),
            events::LogState::Missing => "<p><span class=\"missing\">missing</span></p>".into(),
            events::LogState::Present => tail(path, 64 * 1024, true)
                .map(|text| {
                    // The Child log is never read as rows: it is not stream-json.
                    let rows = readable::read(&text).filter(|_| selected > 0);
                    if rows.is_some() {
                        let (label, href) = if raw {
                            ("readable", query.with("log", None))
                        } else {
                            ("as written", query.with("log", Some("raw")))
                        };
                        toggle = format!(
                            "<a href=\"{}\" class=\"view\">{label}</a>\n",
                            escape(&format!("{page}{href}"))
                        );
                    }
                    match rows.filter(|_| !raw) {
                        Some(rows) => {
                            let items = readable::items(&rows);
                            format!(
                                "<ol aria-label=\"Readable log\" data-readable=\"{}\" tabindex=\"0\">\n{items}</ol>",
                                escape(&logs::url(path))
                            )
                        }
                        None => format!(
                            "<pre data-log=\"{}\" aria-label=\"Raw log\" tabindex=\"0\">{}</pre>",
                            escape(&logs::url(path)),
                            escape(&text)
                        ),
                    }
                })
                .unwrap_or_else(|| "<p><span class=\"unreadable\">unreadable</span></p>".into()),
        },
    };
    let close = if close {
        format!(
            "<a href=\"{}\" class=\"close\">Close</a>\n",
            close_href(query)
        )
    } else {
        String::new()
    };
    format!(
        "<section aria-label=\"Open Child\" data-part=\"{part}\">\n<div class=\"tabs\">\n<ul aria-label=\"Logs\">\n{tabs}</ul>\n{toggle}{close}</div>\n{body}</section>\n",
        part = parts::OPEN_CHILD.name()
    )
}

#[cfg(test)]
mod tests {
    use super::{Tracker, abort_dialog_id, escape, issue_html, palette_slot};

    fn tracker(name: &str, scope: &str) -> Tracker {
        Tracker {
            name: name.into(),
            scope: scope.into(),
        }
    }
    #[test]
    fn an_abort_dialog_id_is_a_valid_id_whatever_the_childs_and_never_shared() {
        assert_eq!(abort_dialog_id("0194-a"), "abort-0194-a");
        assert_eq!(abort_dialog_id("a b\"c_d"), "abort-a_20b_22c_5fd");
        assert_ne!(abort_dialog_id("a b"), abort_dialog_id("a_20b"));
    }

    #[test]
    fn a_github_issue_links_to_its_page() {
        assert_eq!(
            issue_html(Some(&tracker("github", "owner/repo")), "42"),
            "<a href=\"https://github.com/owner/repo/issues/42\" target=\"_blank\" rel=\"noopener noreferrer\">#42<span class=\"visually-hidden\"> (opens in a new tab)</span></a>"
        );
    }

    #[test]
    fn any_other_or_unknown_tracker_leaves_the_number_plain() {
        for name in ["jira", "gitlab", "GitHub", ""] {
            assert_eq!(issue_html(Some(&tracker(name, "owner/repo")), "42"), "#42");
        }
        assert_eq!(issue_html(None, "42"), "#42");
    }

    #[test]
    fn an_unsafe_scope_or_issue_leaves_the_number_plain_and_escaped() {
        for scope in [
            "",
            "owner",
            "owner/",
            "/repo",
            "owner/repo/extra",
            "../repo",
            "owner/..",
            "own er/repo",
            "owner/re\"po",
            "owner/repo?x=1",
            "own<er>/repo",
        ] {
            assert_eq!(
                issue_html(Some(&tracker("github", scope)), "42"),
                "#42",
                "{scope}"
            );
        }
        let github = tracker("github", "owner/repo");
        for issue in ["", "4x", "-1", "4 2", "../42", "<b>"] {
            let html = issue_html(Some(&github), issue);
            assert_eq!(html, format!("#{}", escape(issue)), "{issue}");
            assert!(!html.contains("<a "), "{issue}");
        }
        assert_eq!(issue_html(Some(&github), "<b>"), "#&lt;b&gt;");
    }

    /// Pinned: the position is the colour a Project has had, so changing it recolours everyone.
    /// The names together cover every slot, so a changed modulus or palette size shows up here.
    #[test]
    fn palette_positions_are_pinned_to_the_name() {
        let pinned = [
            ("demo", 6),
            ("alpha", 3),
            ("other", 5),
            ("katabatic", 5),
            ("beta", 7),
            ("gamma", 2),
            ("delta", 1),
            ("app", 4),
            ("api-gateway", 0),
        ];
        for (name, slot) in pinned {
            assert_eq!(palette_slot(name), slot, "{name}");
        }
        for slot in 0..8 {
            assert!(
                pinned.iter().any(|&(_, s)| s == slot),
                "slot {slot} unpinned"
            );
        }
    }
}
