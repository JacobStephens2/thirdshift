//! What every child Run a Run starts is asked, whichever kind it is: built
//! once in the Run, after its Harness check, and handed on unchanged.

use crate::asks::Asks;
use crate::harness::{Asked, Choice};

/// The Command's checked Harness, Model and Effort, those of its Security
/// review, its Security fix, close and review asks, as every child
/// Run is given them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChildAsks {
    pub delivery_limits: crate::delivery::Limits,
    pub sign_off_hold: Option<crate::config::SignOffHold>,
    pub self_merge_check: Option<crate::self_merge_check::Check>,
    /// The Harness, Model and Effort a child Run's sessions run on, as the
    /// Command's checks settled them.
    pub harness: Choice,
    /// Explicit command settings used by the Spec's Ticket scheduler.
    pub harness_flags: Asked,
    /// Checked Spec route available to a Ticket with its own Issue route.
    pub ticket_fallback: Option<Choice>,
    /// What a child Run's Security review runs on instead of
    /// [`ChildAsks::harness`], if anything, as the Command's checks settled
    /// it.
    pub security_review_harness: Option<Choice>,
    /// The Command's configured default, preserved for review fallback.
    pub security_review_default: Option<Choice>,
    /// Whether a Security run may fix reproduced findings.
    pub security_fix: bool,
    /// Whether a merged Security fix may close its finding.
    pub security_close: bool,
    /// Whether the Command asked for a Security review, for every child Run too.
    pub security_review: bool,
}

impl ChildAsks {
    /// What a Run asked `asks` hands on to every child Run it starts. Built
    /// only once `asks.harness`, and `asks.security_review_harness`, have
    /// been checked: by this Run, or by the
    /// command that started it.
    pub fn of(asks: &Asks) -> ChildAsks {
        ChildAsks {
            delivery_limits: asks.delivery_limits.clone(),
            sign_off_hold: asks.sign_off_hold.clone(),
            self_merge_check: asks.self_merge_check.clone(),
            harness: asks.harness.clone(),
            harness_flags: asks.harness_flags.clone(),
            ticket_fallback: asks.ticket_fallback.clone(),
            security_review_harness: asks.security_review_harness.clone(),
            security_review_default: asks.security_review_default.clone(),
            security_fix: asks.security_fix,
            security_close: asks.security_close,
            security_review: asks.security_review,
        }
    }
}
