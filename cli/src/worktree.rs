//! The reviewed head as a detached worktree: a PR's, of the user's clone
//! (§3.1 step 2), or a branch's, of the caller's own checkout.

use crate::git;
use crate::target::{Kind, Target};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Lets an https fetch use the gh login.
const GH_CREDENTIALS: [&str; 2] = ["-c", "credential.helper=!gh auth git-credential"];

/// A detached worktree at the reviewed head. Dropping it removes the
/// worktree, and a PR's fetched refs.
#[derive(Debug)]
pub struct Worktree {
    /// The clone the worktree belongs to.
    pub clone: PathBuf,
    /// `~/.knightwatch/work/<owner>/<repo>/pr-<N>/<review-id>/`.
    pub dir: PathBuf,
    pub head_sha: String,
    /// The base branch's tip when fetched.
    pub base_sha: String,
    /// `refs/knightwatch/pr-<N>`, holding `head` and `base`; none for a branch.
    refs: Option<String>,
}

impl Worktree {
    /// Fetches a PR's head and base tip into the user's clone at
    /// `~/plow-pbc/<repo>`, or a clone kept under `~/.knightwatch/work/`, and
    /// adds the worktree; a head other than the one looked up is an error.
    /// A branch's is added from the caller's own checkout.
    pub fn create(target: &Target, home: &Path, review_id: &str) -> Result<Worktree, String> {
        let work = home
            .join(".knightwatch/work")
            .join(&target.owner)
            .join(&target.repo);
        let user_clone = home.join("plow-pbc").join(&target.repo);
        let clone = match &target.kind {
            Kind::Branch(b) => b.checkout.clone(),
            Kind::Pr { .. } if git::ok(&user_clone, &["rev-parse", "--git-dir"]) => user_clone,
            Kind::Pr { remote, .. } => {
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
            }
        };
        // Made here, and only if new, so a review ID already in use fails
        // before anything owns that review's folder.
        let dir = work.join(target.folder()).join(review_id);
        fs::create_dir_all(dir.parent().unwrap())
            .and_then(|_| fs::create_dir(&dir))
            .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
        let mut wt = Worktree {
            clone,
            dir,
            head_sha: target.head_sha.clone(),
            base_sha: String::new(),
            refs: None,
        };
        // From here on, an early return drops `wt`, which cleans up.
        match &target.kind {
            Kind::Branch(b) => wt.base_sha = b.base_sha.clone(),
            Kind::Pr {
                url,
                remote,
                base_branch,
                ..
            } => {
                let refs = wt
                    .refs
                    .insert(format!("refs/knightwatch/pr-{}", url.number));
                let head_spec = format!("+refs/pull/{}/head:{refs}/head", url.number);
                let base_spec = format!("+refs/heads/{base_branch}:{refs}/base");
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
                let commit = |name: &str| git::commit(&wt.clone, &format!("{refs}/{name}"));
                let head = commit("head")?;
                wt.base_sha = commit("base")?;
                if head != target.head_sha {
                    return Err(format!(
                        "the PR's head moved from {} to {head} since knightwatch looked it up; review it again",
                        target.head_sha
                    ));
                }
            }
        }
        let dir = wt.dir.to_string_lossy().into_owned();
        git::run(
            &wt.clone,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &dir,
                &wt.head_sha,
            ],
        )?;
        Ok(wt)
    }
}

/// Removes the docker compose containers started in `dir` or below it, such
/// as a test's database, freeing their ports, then each one's networks that
/// its compose project made, which docker keeps while any container uses
/// them: those it was on, or was configured for if it never started.
/// Volumes stay. Without docker, nothing.
fn compose_down(dir: &str) {
    let docker = |args: &[&str]| match Command::new("docker").args(args).output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(_) => String::new(),
    };
    let label = "label=com.docker.compose.project.working_dir";
    let format = "{{.ID}}\t{{.Label \"com.docker.compose.project.working_dir\"}}";
    let listed = docker(&["ps", "-a", "--filter", label, "--format", format]);
    let under = |wd: &str| wd == dir || wd.starts_with(&format!("{dir}/"));
    let ids: Vec<&str> = (listed.lines())
        .filter_map(|l| l.split_once('\t').filter(|(_, wd)| under(wd)))
        .map(|(id, _)| id)
        .collect();
    if ids.is_empty() {
        return;
    }
    // Each container's configured network name, kept only if it never
    // started, and its attached network IDs, each with its project.
    let on = "{{$p := index .Config.Labels \"com.docker.compose.project\"}}\
        {{.State.Status}}\t{{.HostConfig.NetworkMode}}\t{{$p}}{{println}}\
        {{range .NetworkSettings.Networks}}attached\t{{.NetworkID}}\t{{$p}}{{println}}{{end}}";
    let on = docker(&[&["inspect", "--format", on][..], &ids].concat());
    let on: BTreeSet<(&str, &str)> = (on.lines())
        .filter_map(|l| match l.split('\t').collect::<Vec<_>>()[..] {
            ["created" | "attached", network, p] => Some((network, p)),
            _ => None,
        })
        .collect();
    docker(&[&["rm", "-f"][..], &ids].concat());
    let format = "{{.ID}}\t{{.Name}}\t{{.Label \"com.docker.compose.project\"}}";
    let listed = docker(&["network", "ls", "--no-trunc", "--format", format]);
    let networks: Vec<&str> = (listed.lines())
        .filter_map(|l| match l.split('\t').collect::<Vec<_>>()[..] {
            [id, name, p] if on.contains(&(id, p)) || on.contains(&(name, p)) => Some(id),
            _ => None,
        })
        .collect();
    if !networks.is_empty() {
        docker(&[&["network", "rm"][..], &networks].concat());
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        crate::child::disarm();
        let dir = self.dir.to_string_lossy().into_owned();
        compose_down(&dir);
        let _ = git::run(&self.clone, &["worktree", "remove", "--force", &dir]);
        let _ = fs::remove_dir_all(&self.dir);
        // Its PR's or branch's folder goes too once no other review of it is running.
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
