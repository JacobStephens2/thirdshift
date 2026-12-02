//! Whether a reported Plan window applies to a route's resolved Model.

use crate::harness::Harness;

pub(super) fn applies(
    harness: Harness,
    window: &str,
    group: Option<&str>,
    model: Option<&str>,
) -> bool {
    match harness {
        Harness::Agy => group.is_none_or(|group| {
            model
                .and_then(agy_group)
                .is_some_and(|known| known.eq_ignore_ascii_case(group))
        }),
        Harness::Claude => {
            // Claude's session frames already use names such as seven_day_sonnet.
            let family = group.or_else(|| window.strip_prefix("seven_day_"));
            family.is_none_or(|family| {
                model
                    .and_then(claude_family)
                    .is_some_and(|known| known.eq_ignore_ascii_case(family))
            })
        }
        Harness::Codex | Harness::Grok | Harness::Muse | Harness::OpenCode | Harness::Kimi => true,
    }
}

fn agy_group(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    match model.split(['-', ' ']).next()? {
        "gemini" => Some("Gemini Models"),
        "claude" | "gpt" => Some("Claude and GPT models"),
        _ => None,
    }
}

fn claude_family(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    let model = model.strip_suffix("[1m]").unwrap_or(&model);
    let canonical = model.strip_prefix("claude-");
    ["fable", "opus", "sonnet", "haiku"]
        .into_iter()
        .find(|family| match canonical {
            Some(model) => model.split('-').any(|part| part == *family),
            None => model == *family,
        })
}
