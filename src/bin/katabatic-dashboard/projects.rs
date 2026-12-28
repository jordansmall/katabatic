//! The Dashboard's Projects page: one card per Project, with the facts that hold of it and the
//! actions on offer.

use std::time::SystemTime;

use katabatic::status_reader::{HoldCause, Project, Status};

use crate::ledger;
use crate::markup::{escape, is_plain, palette_slot};
use crate::parts;
use crate::query::{Offset, Query};
use crate::read_model::{ReadModel, Unavailable};
use crate::settings;
use crate::wording::time_text;

pub(crate) fn render(
    status: &Status,
    query: &Query,
    offset: Option<Offset>,
    now: SystemTime,
    model: Result<&ReadModel, &Unavailable>,
    offered: Option<&ledger::Offered>,
) -> String {
    let asked = ledger::asked_project(query, model, offset);
    let mut out = settings::pool_block(status.pool.size.unwrap_or_default());
    out.push_str("<div class=\"projects\">\n");
    for project in &status.projects {
        out.push_str(&project_card(
            project,
            query,
            offset,
            now,
            offered,
            asked.as_ref(),
        ));
    }
    out.push_str("</div>");
    out
}

fn project_card(
    project: &Project,
    query: &Query,
    offset: Option<Offset>,
    now: SystemTime,
    offered: Option<&ledger::Offered>,
    asked: Option<&ledger::ProjectAsked>,
) -> String {
    let (word, tone) = ledger::state_word(project);
    let plain = is_plain(&project.name);
    let id = if plain {
        format!(" id=\"{}\"", escape(&project.name))
    } else {
        String::new()
    };
    let mut card = format!(
        "<article class=\"project\"{id} data-part=\"{}\" data-colour=\"{}\"><h2>{} <span data-tone=\"{}\">{}</span></h2>",
        parts::PROJECT.name(),
        palette_slot(&project.name),
        escape(&project.name),
        tone.name(),
        word
    );
    let facts = if project.enabled == Some(false) {
        Vec::new()
    } else {
        facts(project, offset, now)
    };
    if !facts.is_empty() {
        card.push_str("\n<ul class=\"facts\">");
        for fact in facts {
            card.push_str(&format!("<li>{fact}</li>"));
        }
        card.push_str("</ul>\n");
    }
    if let Some(offered) = offered {
        card.push_str(&ledger::project_actions(
            offered,
            project,
            ledger::Page::Projects,
        ));
        card.push('\n');
    }
    card.push_str(ledger::ProjectAsked::line_for(asked, &project.name));
    card.push_str(&settings::project_block(project));
    if plain {
        let filter = query.settings_with("project", &project.name);
        card.push_str(&format!(
            "<p class=\"links\"><a href=\"{}\">History</a> <a href=\"{}\">Events</a></p>\n",
            escape(&format!("/{filter}")),
            escape(&format!("/events{filter}"))
        ));
    }
    card.push_str("</article>\n");
    card
}

/// The facts a card lists, one sentence each, already escaped. A fact is left out unless it holds.
fn facts(project: &Project, offset: Option<Offset>, now: SystemTime) -> Vec<String> {
    let mut facts: Vec<String> = project
        .held
        .iter()
        .map(|cause| held_cause(cause, offset, now))
        .collect();
    if let Some(pause) = &project.pause {
        facts.push(format!(
            "Paused until {}",
            time_text(&pause.ends, offset, now)
        ));
    }
    if let Some(backing) = &project.backing_off {
        let next = backing.next_trial.as_deref().map_or_else(
            || "a Trial Child is running".to_string(),
            |at| format!("next Trial Child {}", time_text(at, offset, now)),
        );
        let failures = backing.failures;
        let plural = if failures == 1 { "" } else { "s" };
        facts.push(format!(
            "Backing off after {failures} failure{plural}; {next}"
        ));
    }
    if project.probe_failed || project.probe_interval_seconds.is_some() {
        let state = if project.probe_failed {
            "failing"
        } else {
            "ok"
        };
        let interval = project
            .probe_interval_seconds
            .map_or(String::new(), |seconds| format!(", every {seconds}s"));
        facts.push(format!("probe {state}{interval}"));
    }
    let sweep_state = if project.sweep_failing {
        "failing"
    } else {
        "ok"
    };
    match &project.last_sweep {
        Some(last) => facts.push(format!(
            "sweep {sweep_state}; last ended {}, {}",
            time_text(&last.ended, offset, now),
            if last.succeeded {
                "succeeded"
            } else {
                "failed"
            }
        )),
        None if project.sweep_failing => facts.push("sweep failing; none ended yet".to_string()),
        None => {}
    }
    for (kind, demand) in &project.demand {
        let count = match (demand.failed, demand.count) {
            (true, _) => "failed".to_string(),
            (false, Some(count)) => count.to_string(),
            (false, None) => "unknown".to_string(),
        };
        facts.push(format!(
            "Demand {}: {count}, asked {}",
            escape(kind),
            time_text(&demand.asked, offset, now)
        ));
    }
    let running = project.running.unwrap_or_default();
    match (project.weight, project.cap) {
        (Some(weight), Some(cap)) => facts.push(format!(
            "running {running} of Cap {cap} \u{b7} Weight {weight}"
        )),
        (Some(weight), None) => {
            facts.push(format!("running {running}, no Cap \u{b7} Weight {weight}"))
        }
        (None, _) if running > 0 => facts.push(format!("running {running}")),
        (None, _) => {}
    }
    for blocker in &project.external_blockers {
        let mut text = format!(
            "{} blocked by {}",
            escape(&blocker.issue),
            escape(&blocker.blocker)
        );
        if let Some(owner) = &blocker.project {
            text.push_str(&format!(" ({})", escape(owner)));
        }
        text.push_str(&format!(", {}", escape(&blocker.state)));
        if let Some(error) = &blocker.error {
            text.push_str(&format!(": {}", escape(error)));
        }
        facts.push(text);
    }
    if project.held_on_route > 0 {
        facts.push(format!("{} held on route", project.held_on_route));
    }
    for child in &project.older_build_children {
        facts.push(format!(
            "Child {} runs an older build: {}",
            child.child.unwrap_or_default(),
            escape(&child.build)
        ));
    }
    let build: Vec<String> = project
        .pin
        .iter()
        .map(|pin| {
            // Characters, not bytes: a byte slice could split a multi-byte one.
            let head: String = pin.chars().take(12).collect();
            format!(
                "Pin <code title=\"{}\">{}</code>",
                escape(pin),
                escape(&head)
            )
        })
        .chain(
            project
                .spindrift_version
                .iter()
                .map(|version| format!("spindrift {}", escape(version))),
        )
        .collect();
    if !build.is_empty() {
        facts.push(build.join(" \u{b7} "));
    }
    facts
}

/// One Held cause as a sentence. Only the causes this Dashboard knows are spelled out; any other
/// cause, including one added later, shows by its `cause` name alone.
fn held_cause(cause: &HoldCause, offset: Option<Offset>, now: SystemTime) -> String {
    match cause {
        HoldCause::Credentials { need, files } => {
            let need: Vec<String> = need
                .iter()
                .map(|alternative| {
                    let names: Vec<String> = alternative.iter().map(|name| escape(name)).collect();
                    names.join(" + ")
                })
                .collect();
            let mut text = format!("Held for credentials: needs {}", need.join(" or "));
            for file in files {
                text.push_str(&format!(
                    "; {} {}",
                    escape(&file.path),
                    escape(&file.problem)
                ));
                if let Some(line) = file.line {
                    text.push_str(&format!(" at line {line}"));
                }
            }
            text.push('.');
            text
        }
        HoldCause::ForeignClaim {
            issues,
            history,
            stamped_at,
        } => {
            let issues: Vec<String> = issues
                .iter()
                .map(|claimed| format!("{} {}", escape(&claimed.kind), escape(&claimed.issue)))
                .collect();
            let mut text = format!("Held for a Foreign claim on {}", issues.join(", "));
            if let Some(history) = history {
                text.push_str(&format!(" ({})", escape(history)));
            }
            if let Some(at) = stamped_at {
                text.push_str(&format!(", stamped {}", time_text(at, offset, now)));
            }
            text.push('.');
            text
        }
        HoldCause::Box => "Held until its Box is built.".to_string(),
        HoldCause::Runtime { reason } => match reason {
            Some(reason) => format!(
                "Held for its Runtime: {}.",
                escape(reason.strip_suffix('.').unwrap_or(reason))
            ),
            None => "Held for its Runtime.".to_string(),
        },
        HoldCause::ModelAccount => "Held while its Model account waits out a limit.".to_string(),
        HoldCause::Unknown { name, .. } => escape(name.as_deref().unwrap_or("unknown cause")),
    }
}
