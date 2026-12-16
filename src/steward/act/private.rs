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
/// a tick's session reads them all.
pub(crate) fn exposes(logs_dir: &Path, text: &str) -> Option<&'static str> {
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("ghsa-") || lowered.contains("/security/advisories") {
        return Some("it names a private Security advisory");
    }
    let homes = homes(logs_dir);
    if homes
        .iter()
        .any(|home| crate::security::review::private_report_material_under(home).exposes(text))
    {
        return Some("it quotes a private Security review report");
    }
    if homes
        .iter()
        .flat_map(|home| recorded_findings(&home.join("commands")))
        .any(|fragment| text.contains(fragment.as_str()))
    {
        return Some("it repeats a recorded Security finding");
    }
    None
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
