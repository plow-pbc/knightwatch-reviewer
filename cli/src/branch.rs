//! A branch review's target: one commit of the caller's branch, against a
//! base, with no PR.

use crate::git;
use crate::github::Gh;
use crate::target::{Kind, Target};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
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

/// `review branch`'s options; file paths are relative to the caller's folder.
pub struct Args<'a> {
    pub head: Option<&'a str>,
    pub base: Option<&'a str>,
    pub description: Option<&'a str>,
    pub rulings: Option<&'a str>,
}

/// Pins the head and base of the branch checked out in `dir`, and asks
/// GitHub only for origin's repository and the gh login.
pub fn look_up(dir: &Path, args: &Args, gh: Gh) -> Result<Target, String> {
    let read = |path: Option<&str>| {
        path.map(|p| fs::read_to_string(dir.join(p)).map_err(|e| format!("couldn't read {p}: {e}")))
            .transpose()
    };
    let body = read(args.description)?.unwrap_or_default();
    let rulings = read(args.rulings)?;
    let checkout = PathBuf::from(git::run(dir, &["rev-parse", "--show-toplevel"])?.trim());
    let detached = || {
        "HEAD is detached, and branch reviews are kept by branch: create one first, e.g. git switch -c <name>"
            .to_string()
    };
    let name = git::run(&checkout, &["symbolic-ref", "--quiet", "HEAD"]).map_err(|_| detached())?;
    let name = name
        .trim()
        .strip_prefix("refs/heads/")
        .ok_or_else(detached)?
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
    let uncommitted = !git::run(
        &checkout,
        &["status", "--porcelain", "--untracked-files=no"],
    )?
    .trim()
    .is_empty();
    // As configured: a rewritten URL could name another host.
    let origin = git::run(&checkout, &["config", "--get", "remote.origin.url"])
        .map_err(|_| "there is no origin remote; a branch review needs origin to be the repository on GitHub")?;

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
    // Fixed, since the URL or gh's error could carry credentials.
    let not_github = || "origin isn't a GitHub repository gh can see".to_string();
    let repo = gh(&[
        "repo",
        "view",
        origin.trim(),
        "--json",
        "nameWithOwner,visibility,defaultBranchRef",
    ])
    .map_err(|_| not_github())?;
    let repo: Repo = serde_json::from_str(&repo).map_err(|_| not_github())?;
    let (owner, repo_name) = repo
        .name_with_owner
        .split_once('/')
        .ok_or_else(not_github)?;
    let base = match (args.base, repo.default_branch_ref) {
        (Some(base), _) => base.to_string(),
        (None, Some(default)) if !default.name.is_empty() => format!("origin/{}", default.name),
        _ => return Err("origin's default branch is unknown; pass --base".into()),
    };
    let base_sha = commit(&checkout, &base).map_err(|_| {
        format!("the base {base} doesn't exist in this repository; run git fetch, or pass another --base")
    })?;
    let author = gh(&["api", "user", "--jq", ".login"])?.trim().to_string();
    Ok(Target {
        owner: owner.into(),
        repo: repo_name.into(),
        title: name.clone(),
        body,
        author,
        head_sha,
        visibility: repo.visibility.to_lowercase(),
        kind: Kind::Branch(Branch {
            checkout,
            name,
            base,
            base_sha,
            rulings,
            uncommitted,
        }),
    })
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
