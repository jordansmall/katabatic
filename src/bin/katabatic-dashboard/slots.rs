//! What the Live view and the Child resource read of the status file's Slots: who holds each, the
//! Child the read model has for it, and a peek at its log.

use crate::events;
use crate::logs;
use crate::read_model::Holder;
use katabatic::status_reader::{Child, Slot, Status};

/// Who the status file says holds each busy Slot, as the read model is asked about them.
pub(crate) fn holders(status: &Status) -> Vec<Holder<'_>> {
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
    holders
}

/// The Child a busy Slot holds, if the read model has it.
pub(crate) fn matched<'a>(
    by_slot: &'a [(u64, events::Child)],
    slot: &Slot,
) -> Option<&'a events::Child> {
    by_slot
        .iter()
        .find(|(slot_of, _)| Some(*slot_of) == slot.slot)
        .map(|(_, child)| child)
}

/// The last three lines of the Child log at `path`, from at most its last 4 KiB.
pub(crate) fn peek(path: &str) -> Option<String> {
    let text = logs::tail(path, 4096, false)?;
    if text.trim().is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(&text).lines().collect();
    Some(lines[lines.len().saturating_sub(3)..].join("\n"))
}

pub(crate) fn live_child<'a>(status: &'a Status, slot: &Slot) -> Option<&'a Child> {
    status.children.iter().find(|child| child.slot == slot.slot)
}
