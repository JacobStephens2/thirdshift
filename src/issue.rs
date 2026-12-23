//! The Issue URL, the repository `origin` names, and the Origin match.

use std::num::NonZeroU64;

use anyhow::{Context, Result, bail};

/// A Run's issue argument, before a number is resolved against `origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueInput {
    Url(IssueUrl),
    Number(NonZeroU64),
}

impl IssueInput {
    /// Parse without consulting Git. Only positive ASCII decimal numbers
    /// are shorthand; full URLs keep their existing parsing and spelling.
    pub fn parse(input: &str) -> Result<Self> {
        if !input.is_empty() && input.bytes().all(|byte| byte.is_ascii_digit()) {
            let number = input.parse().with_context(|| {
                format!(
                    "issue number must be a positive decimal integer from 1 to {}: {input}",
                    u64::MAX
                )
            })?;
            Ok(Self::Number(number))
        } else {
            IssueUrl::parse(input).map(Self::Url)
        }
    }
}

/// A parsed `https://github.com/<owner>/<repo>/issues/<n>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueUrl {
    pub url: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl IssueUrl {
    pub fn parse(url: &str) -> Result<Self> {
        let parsed = url
            .strip_prefix("https://github.com/")
            .map(|path| path.trim_end_matches('/').split('/').collect::<Vec<_>>())
            .and_then(|parts| match parts.as_slice() {
                [owner, repo, "issues", number] if !owner.is_empty() && !repo.is_empty() => {
                    number.parse().ok().map(|number| IssueUrl {
                        url: url.to_string(),
                        owner: owner.to_string(),
                        repo: repo.to_string(),
                        number,
                    })
                }
                _ => None,
            });
        match parsed {
            Some(issue) => Ok(issue),
            None => bail!("not a GitHub issue URL: {url}"),
        }
    }

    /// Repository and number identity, independent of URL spelling.
    pub(crate) fn identity(&self) -> IssueIdentity {
        IssueIdentity {
            owner: self.owner.to_ascii_lowercase(),
            repo: self.repo.to_ascii_lowercase(),
            number: self.number,
        }
    }

    /// Whether `other` is in the same repository, whatever the case their
    /// URLs spell it in.
    pub fn in_same_repo(&self, other: &IssueUrl) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner) && self.repo.eq_ignore_ascii_case(&other.repo)
    }

    /// How a message about `from` names it: `#N` in `from`'s repository,
    /// whatever the case their URLs spell it in, `owner/repo#N` otherwise.
    pub fn reference_from(&self, from: &IssueUrl) -> String {
        if from.in_same_repo(self) {
            format!("#{}", self.number)
        } else {
            format!("{}#{}", self.repo_slug(), self.number)
        }
    }

    /// Its repository, spelled as its URL spells it.
    pub fn repo(&self) -> Repo {
        Repo {
            owner: self.owner.clone(),
            name: self.repo.clone(),
        }
    }

    /// `owner/repo`, as `gh --repo` takes it.
    pub fn repo_slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// The Origin match: does `origin_url` (the raw configured origin, HTTPS or
    /// SSH, with or without `.git`) name this issue's repository? Case-insensitive.
    pub fn matches_origin(&self, origin_url: &str) -> bool {
        Repo::of_origin(origin_url).is_some_and(|origin| {
            origin.owner.eq_ignore_ascii_case(&self.owner)
                && origin.name.eq_ignore_ascii_case(&self.repo)
        })
    }
}

/// An issue's identity for graph comparisons and keyed state. GitHub
/// repository names are case-insensitive; URL spelling is kept separately.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct IssueIdentity {
    owner: String,
    repo: String,
    number: u64,
}

impl std::fmt::Display for IssueIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}/{}#{}", self.owner, self.repo, self.number)
    }
}

/// The GitHub repository an `origin` remote names, spelled as its URL spells
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub owner: String,
    pub name: String,
}

impl Repo {
    /// The repository `origin_url` names (the raw configured origin, HTTPS or
    /// SSH, with or without `.git`), or `None` for a non-GitHub origin.
    pub fn of_origin(origin_url: &str) -> Option<Self> {
        const GIT: &str = ".git";
        let url = origin_url.trim();
        let path = [
            "https://github.com/",
            "git@github.com:",
            "ssh://git@github.com/",
        ]
        .into_iter()
        .find_map(|prefix| {
            let start = url.get(..prefix.len())?;
            start
                .eq_ignore_ascii_case(prefix)
                .then(|| &url[prefix.len()..])
        })?;
        let path = path.trim_end_matches('/');
        let path = match path
            .len()
            .checked_sub(GIT.len())
            .and_then(|at| path.get(at..))
        {
            Some(end) if end.eq_ignore_ascii_case(GIT) => &path[..path.len() - GIT.len()],
            _ => path,
        };
        match path.split('/').collect::<Vec<_>>().as_slice() {
            [owner, name] if !owner.is_empty() && !name.is_empty() => Some(Repo {
                owner: owner.to_string(),
                name: name.to_string(),
            }),
            _ => None,
        }
    }

    /// `owner/name`, as its URL spells it.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

/// Write `numbers` as "#7", "#7 and #9" or "#7, #8 and #9".
pub(crate) fn write_numbers(f: &mut std::fmt::Formatter, numbers: &[u64]) -> std::fmt::Result {
    for (index, number) in numbers.iter().enumerate() {
        let separator = if index == 0 {
            ""
        } else if index == numbers.len() - 1 {
            " and "
        } else {
            ", "
        };
        write!(f, "{separator}#{number}")?;
    }
    Ok(())
}

/// Format `numbers` as "#7", "#7 and #9" or "#7, #8 and #9".
pub(crate) fn format_numbers(numbers: &[u64]) -> String {
    struct Joined<'a>(&'a [u64]);
    impl std::fmt::Display for Joined<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write_numbers(f, self.0)
        }
    }
    Joined(numbers).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repository_of_an_origin_keeps_its_spelling_whatever_the_form_of_the_url() {
        let repo = |owner: &str, name: &str| {
            Some(Repo {
                owner: owner.to_string(),
                name: name.to_string(),
            })
        };
        for (origin, expected) in [
            (
                "https://github.com/acme/widgets.git",
                repo("acme", "widgets"),
            ),
            ("https://github.com/Acme/Widgets", repo("Acme", "Widgets")),
            (
                "HTTPS://GitHub.com/acme/widgets.GIT/",
                repo("acme", "widgets"),
            ),
            ("git@github.com:acme/widgets.git\n", repo("acme", "widgets")),
            ("ssh://git@github.com/acme/widgets", repo("acme", "widgets")),
            ("https://gitlab.com/acme/widgets.git", None),
            ("https://github.com/acme", None),
            ("https://github.com/acme/widgets/extra", None),
            ("../origin.git", None),
        ] {
            assert_eq!(Repo::of_origin(origin), expected, "{origin}");
        }
    }

    #[test]
    fn an_issue_is_named_by_number_alone_only_in_the_repository_it_is_named_from() {
        let from = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        for (url, name) in [
            ("https://github.com/acme/widgets/issues/14", "#14"),
            ("https://github.com/ACME/Widgets/issues/14", "#14"),
            (
                "https://github.com/acme/gadgets/issues/14",
                "acme/gadgets#14",
            ),
            (
                "https://github.com/Other/Widgets/issues/14",
                "Other/Widgets#14",
            ),
        ] {
            let issue = IssueUrl::parse(url).unwrap();
            assert_eq!(issue.reference_from(&from), name, "{url}");
        }
    }
}
