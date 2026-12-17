//! Which Activity log lines are routine: idle skips, waits and Triage
//! chatter that never need a steward.

/// Whether an Activity log line's text is routine: an idle skip, a wait,
/// or Triage chatter. A steward reads every other line.
pub(super) fn is_routine(text: &str) -> bool {
    const ROUTINE: &[&str] = &[
        "skipped: no Ready",
        "skipped: no eligible",
        "skipped: no waiting",
        "skipped: at the Command limit",
        "Quota wait",
        "User config warning",
        "Triage run filing complete",
        "Base branch CI step skipped",
        "still open for the Day shift",
        "waiting for triage",
        "goes first",
        "is still open: pick",
    ];
    ROUTINE.iter().any(|routine| text.contains(routine)) || is_triage_start(text)
}

/// `Triage run #<n> started`.
fn is_triage_start(text: &str) -> bool {
    text.match_indices("Triage run #").any(|(index, prefix)| {
        let rest = &text[index + prefix.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with(" started")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_skips_and_triage_chatter_are_routine() {
        for text in [
            "Pickup run skipped: no Ready issue",
            "Triage run #12 started: Triage Pass",
            "Fix run skipped: no eligible pull request",
            "Pickup run skipped: at the Command limit (1 live)",
        ] {
            assert!(is_routine(text), "{text}");
        }
        for text in [
            "Ticket run #12 failed: tests failed",
            "Triage run #12 failed: refused",
            "Triage run # started",
        ] {
            assert!(!is_routine(text), "{text}");
        }
    }
}
