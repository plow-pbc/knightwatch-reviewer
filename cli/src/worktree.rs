//! The reviewed head as a detached worktree: a PR's, of the user's clone
//! (§3.1 step 2), or a branch's, of the caller's own checkout.

use crate::branch::Branch;
use crate::git;
use crate::pr::Pr;
use std::fs;
use std::path::{Path, PathBuf};

/// Lets an https fetch use the gh login.
const GH_CREDENTIALS: [&str; 2] = ["-c", "credential.helper=!gh auth git-credential"];

/// A detached worktree at the reviewed head. Dropping it removes the
/// worktree, and for a PR the fetched refs.
#[derive(Debug)]
pub struct Worktree {
    /// The clone the worktree belongs to.
    pub clone: PathBuf,
    /// `~/.knightwatch/work/<owner>/<repo>/pr-<N>/<review-id>/`.
    pub dir: PathBuf,
    pub head_sha: String,
    /// The base branch's tip when fetched.
    pub base_sha: String,
    /// `refs/knightwatch/pr-<N>`, holding `head` and `base`; none for a
    /// branch, whose commits are the caller's own.
    refs: Option<String>,
}

impl Worktree {
    /// Fetches the PR head and base tip from `remote` into the user's clone
    /// at `~/plow-pbc/<repo>`, or a clone kept under `~/.knightwatch/work/`,
    /// and adds the worktree. A head other than the one looked up is an
    /// error.
    pub fn create(pr: &Pr, home: &Path, remote: &str, review_id: &str) -> Result<Worktree, String> {
        let url = &pr.url;
        let work = home
            .join(".knightwatch/work")
            .join(&url.owner)
            .join(&url.repo);
        let user_clone = home.join("plow-pbc").join(&url.repo);
        let clone = if git::ok(&user_clone, &["rev-parse", "--git-dir"]) {
            user_clone
        } else {
            let clone = work.join("clone");
            if !clone.exists() {
                fs::create_dir_all(&work)
                    .map_err(|e| format!("couldn't create {}: {e}", work.display()))?;
                // Cloned aside, then moved into place: a review running at
                // the same time never sees half a clone, and if it moved its
                // clone in first, that one is used.
                let tmp = format!("clone.tmp-{review_id}");
                let mut args = GH_CREDENTIALS.to_vec();
                args.extend(["clone", "--quiet", "--no-checkout", remote, &tmp]);
                let made = git::run(&work, &args).and_then(|_| {
                    fs::rename(work.join(&tmp), &clone).or_else(|e| {
                        if clone.exists() {
                            Ok(())
                        } else {
                            Err(e.to_string())
                        }
                    })
                });
                // Only what this call made: its own clone, and empty parents.
                let _ = fs::remove_dir_all(work.join(&tmp));
                if let Err(e) = made {
                    let _ = fs::remove_dir(&work);
                    let _ = work.parent().map(fs::remove_dir);
                    return Err(e);
                }
            }
            clone
        };
        // Made here, and only if new, so a review ID already in use fails
        // before anything owns that review's folder.
        let dir = work.join(format!("pr-{}", url.number)).join(review_id);
        fs::create_dir_all(dir.parent().unwrap())
            .and_then(|_| fs::create_dir(&dir))
            .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
        let mut wt = Worktree {
            clone,
            dir,
            head_sha: String::new(),
            base_sha: String::new(),
            refs: Some(format!("refs/knightwatch/pr-{}", url.number)),
        };
        // From here on, an early return drops `wt`, which cleans up.
        let refs = wt.refs.as_deref().unwrap();
        let head_spec = format!("+refs/pull/{}/head:{refs}/head", url.number);
        let base_spec = format!("+refs/heads/{}:{refs}/base", pr.base_branch);
        let mut args = GH_CREDENTIALS.to_vec();
        args.extend([
            "fetch",
            "--quiet",
            "--no-tags",
            remote,
            &head_spec,
            &base_spec,
        ]);
        git::run(&wt.clone, &args)?;
        let commit = |name: &str| {
            git::run(
                &wt.clone,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("{refs}/{name}^{{commit}}"),
                ],
            )
            .map(|s| s.trim().to_string())
        };
        (wt.head_sha, wt.base_sha) = (commit("head")?, commit("base")?);
        if wt.head_sha != pr.head_sha {
            return Err(format!(
                "the PR's head moved from {} to {} since knightwatch looked it up; review it again",
                pr.head_sha, wt.head_sha
            ));
        }
        wt.add()?;
        Ok(wt)
    }

    /// Adds the worktree at the branch review's pinned head from the
    /// caller's checkout, where a local commit may be the only copy.
    pub fn for_branch(
        pr: &Pr,
        branch: &Branch,
        home: &Path,
        review_id: &str,
    ) -> Result<Worktree, String> {
        let dir = home
            .join(".knightwatch/work")
            .join(&pr.url.owner)
            .join(&pr.url.repo)
            .join(crate::storage::branch_folder(&branch.name))
            .join(review_id);
        fs::create_dir_all(dir.parent().unwrap())
            .and_then(|_| fs::create_dir(&dir))
            .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
        let wt = Worktree {
            clone: branch.checkout.clone(),
            dir,
            head_sha: pr.head_sha.clone(),
            base_sha: branch.base_sha.clone(),
            refs: None,
        };
        wt.add()?;
        Ok(wt)
    }

    fn add(&self) -> Result<String, String> {
        let dir = self.dir.to_string_lossy().into_owned();
        git::run(
            &self.clone,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &dir,
                &self.head_sha,
            ],
        )
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        crate::child::disarm();
        let dir = self.dir.to_string_lossy().into_owned();
        let _ = git::run(&self.clone, &["worktree", "remove", "--force", &dir]);
        let _ = fs::remove_dir_all(&self.dir);
        // The PR's or branch's folder goes too once no other review of it is running.
        let _ = self.dir.parent().map(fs::remove_dir);
        // A branch review leaves the caller's repository as it found it.
        let Some(refs) = &self.refs else { return };
        let _ = git::run(&self.clone, &["worktree", "prune"]);
        for name in ["head", "base"] {
            let _ = git::run(
                &self.clone,
                &["update-ref", "-d", &format!("{refs}/{name}")],
            );
        }
    }
}
