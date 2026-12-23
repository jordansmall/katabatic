//! The Ledger: the Dashboard's front page, read at a glance.

use crate::pages::escape;
use crate::status::{Child, Project, Slot, Status};
use katabatic::events::parse_rfc3339;

pub fn render(status: &Status) -> String {
    format!(
        "<section aria-label=\"Headline\"><p>{}</p></section>\n\
         <section aria-label=\"Slots\"><ul>\n{}</ul></section>\n\
         <section aria-label=\"Projects\"><ul>\n{}</ul></section>\n\
         {}",
        headline(status),
        status
            .pool
            .slots
            .iter()
            .map(|slot| slot_item(status, slot))
            .collect::<String>(),
        status
            .projects
            .iter()
            .map(|project| format!("<li>{}</li>\n", project_line(project)))
            .collect::<String>(),
        running(status)
    )
}

fn running(status: &Status) -> String {
    let cards: String = status
        .pool
        .slots
        .iter()
        .filter(|slot| slot.state == "busy")
        .map(|slot| card(status, slot))
        .collect();
    if cards.is_empty() {
        return "<section aria-label=\"Running\"><p>Nothing is running.</p></section>".into();
    }
    format!("<section aria-label=\"Running\"><ul>\n{cards}</ul></section>")
}

fn card(status: &Status, slot: &Slot) -> String {
    let project = slot.project.as_deref().unwrap_or("");
    let waiting = live_child(status, slot)
        .and_then(|child| child.waiting.as_ref())
        .map_or_else(String::new, |waiting| {
            format!(" {}", waiting_note(waiting.reset.as_deref()))
        });
    format!(
        "<li data-colour=\"{}\">{} {}{}</li>\n",
        palette_slot(project),
        pill(status, slot, &escape(project), Pill::Card),
        escape(&slot.state),
        waiting
    )
}

fn waiting_note(reset: Option<&str>) -> String {
    match reset {
        None => "waiting out a limit".into(),
        // Only the exact `…Z` form parses, so its HH:MM sits at a fixed place.
        Some(text) if parse_rfc3339(text).is_some() => {
            format!("waiting out a limit, resets {}", &text[11..16])
        }
        Some(text) => format!("waiting out a limit, resets {}", escape(text)),
    }
}

fn live_child<'a>(status: &'a Status, slot: &Slot) -> Option<&'a Child> {
    status
        .children
        .iter()
        .find(|child| child.slot == Some(slot.slot))
}

#[derive(Clone, Copy)]
enum Tone {
    Warning,
    Failure,
    Muted,
}

impl Tone {
    fn name(self) -> &'static str {
        match self {
            Tone::Warning => "warning",
            Tone::Failure => "failure",
            Tone::Muted => "muted",
        }
    }
}

fn project_line(project: &Project) -> String {
    let (word, tone) = state_word(project);
    format!(
        "<span data-colour=\"{}\"></span> {} <span data-tone=\"{}\">{}</span>",
        palette_slot(&project.name),
        escape(&project.name),
        tone.name(),
        word
    )
}

/// The first condition that holds names the Project's state.
fn state_word(project: &Project) -> (String, Tone) {
    let has_demand = project
        .demand
        .values()
        .any(|demand| demand.count.is_some_and(|count| count > 0));
    if project.enabled == Some(false) {
        ("disabled".into(), Tone::Muted)
    } else if project.asleep {
        ("asleep".into(), Tone::Muted)
    } else if !project.held.is_empty() {
        ("Held".into(), Tone::Warning)
    } else if project.backing_off.is_some() {
        ("Backing off".into(), Tone::Failure)
    } else if project.probe_failed {
        ("probe failing".into(), Tone::Failure)
    } else if project.running > 0 {
        (format!("running {}", project.running), Tone::Muted)
    } else if has_demand {
        ("has Demand".into(), Tone::Muted)
    } else {
        ("idle".into(), Tone::Muted)
    }
}

const PALETTE: u64 = 8;

/// FNV-1a rather than `DefaultHasher`, whose output differs between runs.
/// Depends on the name alone, so adding a Project never recolours another.
fn palette_slot(name: &str) -> u64 {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    hash % PALETTE
}

fn slot_item(status: &Status, slot: &Slot) -> String {
    if slot.state != "busy" {
        return "<li>free</li>\n".into();
    }
    let project = slot.project.as_deref().unwrap_or("");
    format!(
        "<li data-colour=\"{}\">{}</li>\n",
        palette_slot(project),
        pill(status, slot, &escape(project), Pill::Slots)
    )
}

/// Where a pill is shown.
#[derive(Clone, Copy, PartialEq)]
enum Pill {
    Slots,
    Card,
}

fn pill(status: &Status, slot: &Slot, project: &str, home: Pill) -> String {
    if let Some(child) = live_child(status, slot) {
        return work(project, child.issue.as_deref(), Some(&child.kind), home);
    }
    let leftover = status
        .leftovers
        .iter()
        .find(|leftover| leftover.slot == slot.slot);
    work(
        project,
        leftover.and_then(|l| l.issue.as_deref()),
        None,
        home,
    )
}

/// A Child with no issue has not claimed one yet; only a `Pill::Card`
/// names its kind then. A leftover's record has no kind.
fn work(project: &str, issue: Option<&str>, kind: Option<&str>, home: Pill) -> String {
    let Some(issue) = issue else {
        return match kind {
            Some(kind) if home == Pill::Card => format!("{project} claiming {}", escape(kind)),
            _ => format!("{project} claiming"),
        };
    };
    match kind {
        Some(kind) => format!("{project} #{} {}", escape(issue), escape(kind)),
        None => format!("{project} #{}", escape(issue)),
    }
}

fn headline(status: &Status) -> String {
    let busy = status
        .pool
        .slots
        .iter()
        .filter(|slot| slot.state == "busy")
        .count() as u64;
    let size = status.pool.size;
    let sentence = if busy == 0 {
        format!("all {} Slots are free.", number(size))
    } else {
        format!("{} of {} Slots in use.", number(busy), number(size))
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
