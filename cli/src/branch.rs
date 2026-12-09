//! A branch review's target: one commit of the caller's branch, against a
//! base, with no PR.

use crate::git;
use crate::github::Gh;
use crate::target::{Kind, Target};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// The caller's checkout, which the review's worktree is added from.
    pub checkout: PathBuf,
    pub base_sha: String,
    /// `origin/<default branch>`'s tip, whatever the base: its REVIEW.md
    /// and sibling list apply.
    pub policy_sha: Option<String>,
    /// Tracked files had uncommitted changes, which aren't reviewed.
    pub uncommitted: bool,
}

/// Pins `head` (default HEAD) and `base` of the branch checked out in
/// `dir`, and asks GitHub only for origin's repository and the gh login.
/// `description`'s path is relative to `dir`.
pub fn look_up(
    dir: &Path,
    head: Option<&str>,
    base: Option<&str>,
    description: Option<&str>,
    gh: Gh,
) -> Result<Target, String> {
    let read = |p| fs::read_to_string(dir.join(p)).map_err(|e| format!("couldn't read {p}: {e}"));
    let body = description.map(read).transpose()?.unwrap_or_default();
    let checkout = PathBuf::from(git::run(dir, &["rev-parse", "--show-toplevel"])?.trim());
    let detached = "HEAD is detached; create a branch first, e.g. git switch -c <name>";
    let name = git::run(&checkout, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let name = name.map_err(|_| detached)?.trim().to_string();
    let tip = commit(&checkout, "HEAD")?;
    let head_sha = match head {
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
    let status = git::run(
        &checkout,
        &["status", "--porcelain", "--untracked-files=no"],
    )?;

    // Fixed, since the URL or gh's error could carry credentials.
    let not_github = || "origin isn't a GitHub repository gh can see".to_string();
    // As configured: a rewritten URL could name another host.
    let origin = git::run(&checkout, &["config", "--get", "remote.origin.url"])
        .map_err(|_| "there is no origin remote; a branch review needs origin on GitHub")?;
    let slug = github_slug(origin.trim()).ok_or_else(not_github)?;
    let jq = r#".visibility + " " + (.defaultBranchRef.name // "")"#;
    let fields = "visibility,defaultBranchRef";
    let repo =
        gh(&["repo", "view", &slug, "--json", fields, "--jq", jq]).map_err(|_| not_github())?;
    let (visibility, default) = repo.trim().split_once(' ').ok_or_else(not_github)?;
    // The remote-tracking ref exactly: a same-named tag or branch can't
    // supply the base or the policy.
    let tracking = format!("refs/remotes/origin/{default}");
    let policy_sha = git::run(&checkout, &["show-ref", "--verify", "--hash", &tracking])
        .ok()
        .map(|s| s.trim().to_string());
    let (base, base_sha) = match base {
        Some(base) => (base.to_string(), commit(&checkout, base).ok()),
        None if default.is_empty() => {
            return Err("origin's default branch is unknown; pass --base".into());
        }
        None => (format!("origin/{default}"), policy_sha.clone()),
    };
    let base_sha = base_sha.ok_or_else(|| {
        format!("the base {base} doesn't exist in this repository; run git fetch, or pass another --base")
    })?;
    let author = gh(&["api", "user", "--jq", ".login"])?.trim().to_string();
    let (owner, repo_name) = slug.split_once('/').unwrap();
    Ok(Target {
        owner: owner.into(),
        repo: repo_name.into(),
        title: name,
        body,
        author,
        head_sha,
        visibility: visibility.to_lowercase(),
        kind: Kind::Branch(Branch {
            checkout,
            base_sha,
            policy_sha,
            uncommitted: !status.trim().is_empty(),
        }),
    })
}

/// `OWNER/REPO` of a github.com remote URL (https, ssh or scp form),
/// leaving out any user or token in it.
fn github_slug(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host_end = rest.find('/').unwrap_or(rest.len());
    let rest = rest[..host_end]
        .rfind('@')
        .map_or(rest, |at| &rest[at + 1..]);
    let path = rest.strip_prefix("github.com")?.strip_prefix([':', '/'])?;
    let path = path.trim_end_matches('/');
    let (owner, repo) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    let ok = |s: &str| !s.is_empty() && !s.contains(['/', '@', ':']);
    (ok(owner) && ok(repo)).then(|| format!("{owner}/{repo}"))
}

fn commit(dir: &Path, rev: &str) -> Result<String, String> {
    let spec = format!("{rev}^{{commit}}");
    git::run(dir, &["rev-parse", "--verify", "--quiet", &spec])
        .map(|s| s.trim().to_string())
        .map_err(|_| format!("{rev} is not a commit in this repository"))
}
