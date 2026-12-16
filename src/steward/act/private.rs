//! What keeps a private Security finding or advisory out of an issue or a
//! comment the steward writes. A tick's session reads Command logs and
//! Session traces, which can quote a private finding, so thirdshift checks
//! the text it would publish against what this machine knows is private.

use std::path::Path;

use crate::issue::Repo;

/// Shorter text is too common to tell apart from ordinary prose.
const MIN_FRAGMENT_CHARS: usize = 8;

/// Why `text`, bound for `repo`, must stay private, if it must: it quotes a
/// private Security review report, names a private advisory, or repeats a
/// Security finding a Command on this machine recorded.
pub(crate) fn exposes(repo: &Repo, text: &str) -> Option<&'static str> {
    if crate::security::review::private_report_material(repo).exposes(text) {
        return Some("it quotes a private Security review report");
    }
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("ghsa-") || lowered.contains("/security/advisories") {
        return Some("it names a private Security advisory");
    }
    if recorded_findings(&crate::logs::root(repo).join("commands"))
        .iter()
        .any(|fragment| text.contains(fragment.as_str()))
    {
        return Some("it repeats a recorded Security finding");
    }
    None
}

/// The title and link of every Security finding a Command record under
/// `commands` names: those a Security run recorded, and those a Security fix
/// addressed.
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
            let Ok(record) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            for field in ["security_findings", "security_fix_findings"] {
                for finding in record[field].as_array().into_iter().flatten() {
                    for text in [&finding["title"], &finding["url"]] {
                        if let Some(text) = text.as_str().map(str::trim)
                            && text.chars().count() >= MIN_FRAGMENT_CHARS
                        {
                            fragments.push(text.to_owned());
                        }
                    }
                }
            }
        }
    }
    fragments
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
}
