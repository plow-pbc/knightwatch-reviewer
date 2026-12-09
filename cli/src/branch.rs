//! A branch review's target: one commit of the caller's branch, against a
//! base, with no PR. Its verdict is advice only.

use crate::git;
use crate::github::Gh;
use crate::pr::{Pr, PrUrl};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

/// What a branch review has besides the PR-shaped facts the pipeline runs on.
#[derive(Debug, Clone)]
pub struct Branch {
    /// The caller's checkout: the review's worktree is added from it.
    pub checkout: PathBuf,
    pub name: String,
    /// The base ref as given, e.g. `origin/main`.
    pub base: String,
    /// The base's tip at start.
    pub base_sha: String,
    /// The owner's rulings, staged as the PR thread.
    pub rulings: Option<String>,
    /// Tracked files had uncommitted changes at start; they aren't reviewed.
    pub uncommitted: bool,
}

impl Branch {
    /// `owner/repo@branch`: never parseable as a PR reference.
    pub fn id(&self, pr: &Pr) -> String {
        format!("{}/{}@{}", pr.url.owner, pr.url.repo, self.name)
    }
}

/// `review branch`'s options; file paths are relative to the caller's folder.
#[derive(Default)]
pub struct Args<'a> {
    pub head: Option<&'a str>,
    pub base: Option<&'a str>,
    pub description: Option<&'a str>,
    pub rulings: Option<&'a str>,
}

/// Pins the head and base of the branch checked out in `dir`, and asks
/// GitHub only for origin's repository and the gh login. The returned PR
/// has number 0: there is no PR, and the branch names the review.
pub fn look_up(dir: &Path, args: &Args, gh: Gh) -> Result<(Pr, Branch), String> {
    let read = |path: Option<&str>| {
        path.map(|p| fs::read_to_string(dir.join(p)).map_err(|e| format!("couldn't read {p}: {e}")))
            .transpose()
    };
    let body = read(args.description)?.unwrap_or_default();
    let rulings = read(args.rulings)?;
    let checkout = PathBuf::from(git::run(dir, &["rev-parse", "--show-toplevel"])?.trim());
    let name = git::run(&checkout, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|_| {
            "HEAD is detached, and branch reviews are kept by branch: create one first, e.g. git switch -c <name>"
                .to_string()
        })?
        .trim()
        .to_string();
    let tip = commit(&checkout, "HEAD")?;
    let head_sha = match args.head {
        None => tip,
        Some(head) => {
            let sha = commit(&checkout, head)?;
            if !git::ok(&checkout, &["merge-base", "--is-ancestor", &sha, &tip]) {
                return Err(format!(
                    "--head {head} is not on the current branch {name}; review a commit of it"
                ));
            }
            sha
        }
    };
    let origin = git::run(&checkout, &["remote", "get-url", "origin"])
        .map_err(|_| "there is no origin remote; a branch review needs origin to be the repository on GitHub")?
        .trim()
        .to_string();

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Repo {
        name_with_owner: String,
        visibility: String,
        default_branch_ref: Option<Name>,
    }
    #[derive(Deserialize)]
    struct Name {
        name: String,
    }
    let not_github =
        |e: String| format!("origin ({origin}) isn't a GitHub repository gh can see: {e}");
    let repo = gh(&[
        "repo",
        "view",
        &origin,
        "--json",
        "nameWithOwner,visibility,defaultBranchRef",
    ])
    .map_err(not_github)?;
    let repo: Repo = serde_json::from_str(&repo).map_err(|e| not_github(e.to_string()))?;
    let Some((owner, name_of_repo)) = repo.name_with_owner.split_once('/') else {
        return Err(not_github(repo.name_with_owner));
    };
    let base = match (args.base, repo.default_branch_ref) {
        (Some(base), _) => base.to_string(),
        (None, Some(default)) if !default.name.is_empty() => format!("origin/{}", default.name),
        _ => return Err("origin's default branch is unknown; pass --base".into()),
    };
    let base_sha = commit(&checkout, &base).map_err(|_| {
        format!("the base {base} doesn't exist in this repository; run git fetch, or pass another --base")
    })?;
    let author = gh(&["api", "user", "--jq", ".login"])?.trim().to_string();
    let uncommitted = !git::run(
        &checkout,
        &["status", "--porcelain", "--untracked-files=no"],
    )?
    .trim()
    .is_empty();
    let pr = Pr {
        url: PrUrl {
            owner: owner.into(),
            repo: name_of_repo.into(),
            number: 0,
        },
        title: name.clone(),
        body,
        author,
        head_sha,
        base_branch: base.clone(),
        visibility: repo.visibility.to_lowercase(),
        linked_issues: vec![],
    };
    let branch = Branch {
        checkout,
        name,
        base,
        base_sha,
        rulings,
        uncommitted,
    };
    Ok((pr, branch))
}

fn commit(dir: &Path, rev: &str) -> Result<String, String> {
    git::run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .map(|s| s.trim().to_string())
    .map_err(|_| format!("{rev} is not a commit in this repository"))
}
