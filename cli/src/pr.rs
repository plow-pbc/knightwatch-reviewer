//! The PR argument, and the PR as `gh` describes it.

use crate::github::Gh;
use crate::target::{Kind, Target};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub const URL_FORM: &str = "https://github.com/OWNER/REPO/pull/N";

pub(crate) const PR_NOT_FOUND: &str = "GitHub has no such PR, or your gh login can't see it";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrUrl {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrUrl {
    /// `https://github.com/OWNER/REPO/pull/N`; a trailing slash or path is
    /// ignored. Anything else is an error saying the expected form.
    pub fn parse(raw: &str) -> Result<PrUrl, String> {
        let bad = || format!("expected a PR URL like {URL_FORM}, got {raw:?}");
        let rest = raw.strip_prefix("https://github.com/").ok_or_else(bad)?;
        let parts: Vec<&str> = rest.split('/').collect();
        match parts[..] {
            // Each becomes a path component, so only a GitHub name will do.
            [owner, repo, "pull", number, ..] if is_name(owner) && is_name(repo) => {
                let number = number.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?;
                Ok(PrUrl {
                    owner: owner.into(),
                    repo: repo.into(),
                    number,
                })
            }
            _ => Err(bad()),
        }
    }

    /// `owner/repo` lowercased: GitHub matches names in any case, so one
    /// PR's lock and saved reviews must not split by how its URL was typed.
    pub fn dir(&self) -> PathBuf {
        Path::new(&self.owner.to_lowercase()).join(self.repo.to_lowercase())
    }

    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }

    /// Where git fetches the PR from.
    pub fn git_url(&self) -> String {
        format!("https://github.com/{}/{}.git", self.owner, self.repo)
    }

    /// `owner/repo#N`, as the prompts name a PR.
    pub fn id(&self) -> String {
        format!("{}/{}#{}", self.owner, self.repo, self.number)
    }
}

fn is_name(s: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    !s.is_empty() && s != "." && s != ".." && s.chars().all(allowed)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    title: String,
    body: String,
    author: Login,
    head_ref_oid: String,
    base_ref_name: String,
    #[serde(default)]
    closing_issues_references: Vec<Issue>,
}

#[derive(Deserialize)]
struct Issue {
    number: u64,
    repository: IssueRepo,
}

#[derive(Deserialize)]
struct IssueRepo {
    name: String,
    owner: Login,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Repo {
    pub(crate) visibility: String,
    /// Asked for by a branch review; null in an empty repository.
    #[serde(default)]
    pub(crate) default_branch_ref: Option<Name>,
}

#[derive(Deserialize)]
pub(crate) struct Name {
    pub(crate) name: String,
}

/// The PR as GitHub has it now.
pub fn look_up(url: &PrUrl) -> Result<Target, String> {
    let view: View = json(&gh(&[
        "pr",
        "view",
        &url.url(),
        "--json",
        "title,body,author,headRefOid,baseRefName,closingIssuesReferences",
    ])?)?;
    let slug = format!("{}/{}", url.owner, url.repo);
    let repo: Repo = json(&gh(&["repo", "view", &slug, "--json", "visibility"])?)?;
    Ok(Target {
        owner: url.owner.clone(),
        repo: url.repo.clone(),
        title: view.title,
        body: view.body,
        author: view.author.login,
        head_sha: view.head_ref_oid,
        visibility: repo.visibility.to_lowercase(),
        kind: Kind::Pr {
            url: url.clone(),
            remote: url.git_url(),
            base_branch: view.base_ref_name,
            linked_issues: view
                .closing_issues_references
                .iter()
                .map(|i| {
                    format!(
                        "{}/{}#{}",
                        i.repository.owner.login, i.repository.name, i.number
                    )
                })
                .collect(),
        },
    })
}

/// The PR's head commit and base branch now.
pub fn head(gh: Gh, url: &PrUrl) -> Result<(String, String), String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Head {
        head_ref_oid: String,
        base_ref_name: String,
    }
    let fields = "headRefOid,baseRefName";
    let now: Head = json(&gh(&["pr", "view", &url.url(), "--json", fields])?)?;
    Ok((now.head_ref_oid, now.base_ref_name))
}

pub(crate) fn merge_state(url: &PrUrl) -> Result<String, String> {
    #[derive(Deserialize)]
    struct State {
        state: String,
    }
    let result: State = json(&gh(&["pr", "view", &url.url(), "--json", "state"])?)?;
    Ok(result.state)
}

pub(crate) fn json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text)
        .map_err(|e| format!("gh's answer wasn't what knightwatch expected: {e}"))
}

/// Runs `gh` and returns its stdout. A failure is one of three messages:
/// not signed in, no such PR, or anything else with gh's own text, which a
/// `gh api` 404 keeps, since there it may mean no collaborator.
pub fn gh(args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&gh_output(args, None)?.stdout).into_owned())
}

pub(crate) fn gh_output(args: &[&str], dir: Option<&Path>) -> Result<Output, String> {
    let out = gh_raw(args, dir)?;
    if out.status.success() {
        return Ok(out);
    }
    Err(gh_failure(args, &out))
}

/// Runs `gh`, whatever it exits with: some failures still print data.
pub(crate) fn gh_raw(args: &[&str], dir: Option<&Path>) -> Result<Output, String> {
    crate::child::check()?;
    let mut command = Command::new("gh");
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let out = crate::child::output(
        command
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(Stdio::null()),
    )?
    .map_err(|e| format!("couldn't run gh, the GitHub CLI: {e}"))?;
    Ok(out)
}

pub(crate) fn gh_failure(args: &[&str], out: &Output) -> String {
    let text = gh_message(out);
    if out.status.code() == Some(4) || text.contains("gh auth login") {
        "gh isn't signed in to GitHub; run gh auth login".to_string()
    } else if args.first() != Some(&"api")
        && (text.contains("Could not resolve to a") || text.contains("HTTP 404"))
    {
        PR_NOT_FOUND.to_string()
    } else {
        format!("gh failed: {}", text.replace('\n', " "))
    }
}

pub(crate) fn gh_message(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.trim().is_empty() {
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    } else {
        stderr.trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_pr_url_parses() {
        let want = PrUrl {
            owner: "acme".into(),
            repo: "widgets".into(),
            number: 7,
        };
        for ok in [
            "https://github.com/acme/widgets/pull/7",
            "https://github.com/acme/widgets/pull/7/",
            "https://github.com/acme/widgets/pull/7/files",
        ] {
            assert_eq!(PrUrl::parse(ok).unwrap(), want, "{ok}");
        }
        assert_eq!(want.url(), "https://github.com/acme/widgets/pull/7");
        assert_eq!(want.id(), "acme/widgets#7");
        // Another case of the same names shares the PR's folders.
        let shouted = PrUrl::parse("https://github.com/ACME/Widgets/pull/7").unwrap();
        assert_eq!(
            (shouted.dir(), shouted.url()),
            (want.dir(), "https://github.com/ACME/Widgets/pull/7".into())
        );
        for bad in [
            "7",
            "acme/widgets#7",
            "https://gitlab.com/acme/widgets/pull/7",
            "https://github.com/acme/widgets/issues/7",
            "https://github.com/acme/widgets/pull/x",
            "https://github.com/acme/widgets/pull/0",
            "https://github.com//widgets/pull/7",
            "https://github.com/../widgets/pull/7",
            "https://github.com/acme/../pull/7",
            "https://github.com/acme/./pull/7",
            "https://github.com/a%2Fb/widgets/pull/7",
        ] {
            assert!(PrUrl::parse(bad).unwrap_err().contains(URL_FORM), "{bad}");
        }
    }
}
