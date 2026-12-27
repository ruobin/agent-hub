//! What the user should hear about while they do something else.

use agent_hub::model::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Asks,
    Ended,
}

fn busy(t: &ThreadSummary) -> bool {
    t.status.is_some_and(|s| !s.is_over())
}

/// What is new about a thread. `None` for what the user did themselves, or need not know.
pub fn news(old: Option<&ThreadSummary>, new: &ThreadSummary) -> Option<(Kind, &'static str)> {
    let known = |a: &Approval| old.is_some_and(|o| o.approvals.iter().any(|b| b.id == a.id));
    if new.approvals.iter().any(|a| !known(a)) {
        return Some((Kind::Asks, "needs your approval"));
    }
    // A thread that works for another reports to that one.
    if new.parent.is_some() || !old.is_some_and(busy) {
        return None;
    }
    match new.status? {
        TurnStatus::Completed => Some((Kind::Ended, "is done")),
        TurnStatus::Failed => Some((Kind::Ended, "failed")),
        TurnStatus::NeedsReview => Some((Kind::Ended, "stopped, and it is not sure how that ended")),
        _ => None,
    }
}
