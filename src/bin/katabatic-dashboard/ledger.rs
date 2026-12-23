//! The Ledger: the Dashboard's front page, read at a glance.

use crate::pages::escape;
use crate::status::{Slot, Status};

pub fn render(status: &Status) -> String {
    format!(
        "<section aria-label=\"Headline\"><p>{}</p></section>\n\
         <section aria-label=\"Slots\"><ul>\n{}</ul></section>",
        headline(status),
        status
            .pool
            .slots
            .iter()
            .map(|slot| format!("<li>{}</li>\n", pill(status, slot)))
            .collect::<String>()
    )
}

fn pill(status: &Status, slot: &Slot) -> String {
    if slot.state != "busy" {
        return "free".into();
    }
    let project = escape(slot.project.as_deref().unwrap_or(""));
    let live = status
        .children
        .iter()
        .find(|child| child.slot == Some(slot.slot));
    if let Some(child) = live {
        return work(&project, child.issue.as_deref(), Some(&child.kind));
    }
    let leftover = status
        .leftovers
        .iter()
        .find(|leftover| leftover.slot == slot.slot);
    work(&project, leftover.and_then(|l| l.issue.as_deref()), None)
}

/// A Child with no issue has not claimed one yet. A leftover's record has no kind.
fn work(project: &str, issue: Option<&str>, kind: Option<&str>) -> String {
    let Some(issue) = issue else {
        return format!("{project} claiming");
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
