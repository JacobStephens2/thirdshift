//! What keeps a private Security finding or advisory out of an issue or a
//! comment the steward writes. A tick's session reads Command logs and
//! Session traces, which can quote a private finding, so thirdshift checks
//! the text it would publish against what this machine knows is private.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Shorter text is too common to tell apart from ordinary prose.
const MIN_FRAGMENT_CHARS: usize = 8;

/// Why `text` must stay private, if it must: it quotes a private Security
/// review report, names a private advisory, or repeats a Security finding a
/// Command on this machine recorded. Every repository's logs under
/// `logs_dir` count, not just those of the repository `text` is bound for:
/// a tick's session reads them all. A session talked into publishing one can
/// change its case, spacing or punctuation, or hide it in markup GitHub
/// renders away, so each is also matched as [`folded`].
pub(crate) fn exposes(logs_dir: &Path, text: &str) -> Option<&'static str> {
    let rendered = rendered(text).to_lowercase();
    if rendered.contains("ghsa-") || rendered.contains("/security/advisories") {
        return Some("it names a private Security advisory");
    }
    let text_folded = folded(text);
    let quotes = |fragment: &str| {
        let fragment_folded = folded(fragment);
        text.contains(fragment)
            || (fragment_folded.chars().count() >= MIN_FRAGMENT_CHARS
                && text_folded.contains(&fragment_folded))
    };
    let homes = homes(logs_dir);
    if homes.iter().any(|home| {
        crate::security::review::private_report_material_under(home)
            .fragments()
            .iter()
            .any(|fragment| quotes(fragment))
    }) {
        return Some("it quotes a private Security review report");
    }
    if homes
        .iter()
        .flat_map(|home| recorded_findings(&home.join("commands")))
        .any(|fragment| quotes(&fragment))
    {
        return Some("it repeats a recorded Security finding");
    }
    None
}

/// `text` as GitHub shows it, near enough to compare: HTML tags dropped,
/// character references decoded, and invisible characters removed.
fn rendered(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        if character == '<'
            && let Some(end) = rest.find('>')
            && rest[1..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, '/' | '!' | '?'))
        {
            rest = &rest[end + 1..];
            continue;
        }
        if character == '&'
            && let Some((end, _)) = rest
                .char_indices()
                .take(12)
                .find(|(_, character)| *character == ';')
        {
            let name = &rest[1..end];
            let decoded = if let Some(hex) =
                name.strip_prefix("#x").or_else(|| name.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(decimal) = name.strip_prefix('#') {
                decimal.parse().ok().and_then(char::from_u32)
            } else if !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                Some(match name {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    // Any other named reference stands for punctuation or
                    // space as far as matching goes.
                    _ => ' ',
                })
            } else {
                None
            };
            if let Some(decoded) = decoded {
                shown.push(decoded);
                rest = &rest[end + 1..];
                continue;
            }
        }
        if !is_invisible(character) {
            shown.push(character);
        }
        rest = &rest[character.len_utf8()..];
    }
    shown
}

/// Zero-width and other format characters, which show as nothing.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// `text` [`rendered`], lowercased, with only its letters and digits: what
/// stays of it whatever its case, spacing, punctuation or Markdown.
fn folded(text: &str) -> String {
    rendered(text)
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Every logs home under `logs_dir`: each repository's,
/// `<owner>/<repo>/`, and the machine's.
fn homes(logs_dir: &Path) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    let Ok(owners) = std::fs::read_dir(logs_dir) else {
        return homes;
    };
    for owner in owners.flatten() {
        let owner = owner.path();
        if !owner.is_dir() {
            continue;
        }
        homes.push(owner.clone());
        for repository in std::fs::read_dir(&owner).into_iter().flatten().flatten() {
            if repository.path().is_dir() {
                homes.push(repository.path());
            }
        }
    }
    homes
}

/// The title and link of every Security finding a Command record under
/// `commands` names, at any depth: those a Security run recorded, and those
/// a Security fix it dispatched addresses.
fn recorded_findings(commands: &Path) -> Vec<String> {
    let mut fragments = Vec::new();
    let Ok(kinds) = std::fs::read_dir(commands) else {
        return fragments;
    };
    for kind in kinds.flatten() {
        let Ok(records) = std::fs::read_dir(kind.path()) else {
            continue;
        };
        for record in records.flatten() {
            let path = record.path();
            if !path.to_string_lossy().ends_with(".command.json") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            findings_in(&record, &mut fragments);
        }
    }
    fragments
}

/// Add the findings anywhere in `value`, a Command record or part of one:
/// a dispatched Command's record nests inside its parent's.
fn findings_in(value: &Value, fragments: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                if key == "security_findings" || key == "security_fix_findings" {
                    for finding in field.as_array().into_iter().flatten() {
                        for text in [&finding["title"], &finding["url"]] {
                            if let Some(text) = text.as_str().map(str::trim)
                                && text.chars().count() >= MIN_FRAGMENT_CHARS
                            {
                                fragments.push(text.to_owned());
                            }
                        }
                    }
                } else {
                    findings_in(field, fragments);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                findings_in(item, fragments);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_finding_is_found_in_any_command_record() {
        let commands = tempfile::tempdir().unwrap();
        let secure = commands.path().join("secure");
        std::fs::create_dir_all(&secure).unwrap();
        std::fs::write(
            secure.join("20261215T100000-0500.command.json"),
            serde_json::json!({"security_findings": [
                {"title": "Login bypass through the reset token", "url": "https://github.com/acme/widgets/security/advisories/x", "severity": null}
            ]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(secure.join("other.log"), "not a record").unwrap();
        let fragments = recorded_findings(commands.path());
        assert!(fragments.contains(&"Login bypass through the reset token".to_owned()));
        assert_eq!(fragments.len(), 2, "{fragments:?}");
    }

    #[test]
    fn a_finding_is_matched_whatever_its_case_spacing_or_markup() {
        let folded_title = folded("Login bypass through the reset token");
        for shown in [
            "login BYPASS through the reset-token",
            "Login&#32;bypass&#x20;through&nbsp;the <b></b>reset token",
            "Log\u{200b}in bypass **through** the reset token",
        ] {
            assert!(folded(shown).contains(&folded_title), "{shown}");
        }
        assert_eq!(rendered("a &amp; b &#9999999; <c"), "a & b &#9999999; <c");
        assert_eq!(rendered("é&#59;"), "é;");
        assert!(
            rendered("see GHSA&#45;abcd")
                .to_lowercase()
                .contains("ghsa-")
        );
    }

    #[test]
    fn a_finding_a_dispatched_security_fix_addresses_is_found() {
        let commands = tempfile::tempdir().unwrap();
        let secure = commands.path().join("secure");
        std::fs::create_dir_all(&secure).unwrap();
        std::fs::write(
            secure.join("20261215T100000-0500.command.json"),
            serde_json::json!({"kind": "Security run", "dispatched": [{"kind": "Run",
                "security_fix_findings": [{"title": "Login bypass through the reset token",
                    "url": "https://github.com/acme/widgets/security/advisories/x", "severity": null}]}]})
            .to_string(),
        )
        .unwrap();
        let fragments = recorded_findings(commands.path());
        assert!(
            fragments.contains(&"Login bypass through the reset token".to_owned()),
            "{fragments:?}"
        );
    }
}
