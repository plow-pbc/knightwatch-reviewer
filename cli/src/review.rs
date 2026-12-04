//! `review` up to a finished review folder (§3.1 steps 2–7): worktree,
//! material, plan, then the review's own kitchen until `result.json`.

use crate::github::Gh;
use crate::kitchen::Kitchen;
use crate::plan::{self, Plan};
use crate::pr::Pr;
use crate::prompts::{self, Facts};
use crate::stage::{self, EarlierReview, Staged};
use crate::worktree::Worktree;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The whole review's deadline.
pub const DEADLINE: Duration = Duration::from_secs(60 * 60);

const POLL: Duration = Duration::from_millis(500);

/// The review folder, removed on drop unless kept.
struct Folder {
    path: PathBuf,
    keep: bool,
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
            // Its parents go too while empty, up to `repos/`.
            for dir in self.path.ancestors().skip(1).take(4) {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

/// A review the kitchen finished: its folder, and what was staged for it.
#[derive(Debug)]
pub struct Finished {
    pub folder: PathBuf,
    /// Read once while staging; the verdict needs its CI.
    pub staged: Staged,
}

/// Runs the review of `pr` to a finished folder. On any failure,
/// the deadline, or `stop` (Ctrl-C, SIGTERM), the kitchen is closed and the
/// worktree, refs and review folder are removed before returning `Err`.
pub fn run(
    pr: &Pr,
    home: &Path,
    remote: &str,
    gh: Gh,
    kitchen: &Kitchen,
    deadline: Duration,
    stop: &AtomicBool,
) -> Result<Finished, String> {
    let started = Instant::now();
    kitchen.check_version()?;
    let url = &pr.url;
    let review_id = plan::review_id();
    // Dropped last: the kitchen closes, then the worktree goes, then this.
    let mut folder = Folder {
        path: home
            .join(".knightwatch/repos")
            .join(&url.owner)
            .join(&url.repo)
            .join(format!("pr-{}", url.number))
            .join(&pr.head_sha)
            .join(&review_id),
        keep: false,
    };
    fs::create_dir_all(&folder.path)
        .map_err(|e| format!("couldn't create {}: {e}", folder.path.display()))?;
    let wt = Worktree::create(pr, home, remote, &review_id)?;
    let earlier: Vec<EarlierReview> = Vec::new();
    let staged = stage::stage(pr, &wt, &earlier, home, gh)?;
    let specialists = prompts::specialists()
        .iter()
        .map(|(s, _)| s.clone())
        .filter(|s| !staged.skipped.contains(&s.as_str()))
        .collect();
    let plan = Plan {
        review_folder: folder.path.clone(),
        worktree: wt.dir.clone(),
        knightwatch: std::env::current_exe().map_err(|e| e.to_string())?,
        specialists,
        re_review: !earlier.is_empty(),
        frozen_intent: None,
        pr_body: pr.body.clone(),
        net_lines: plan::net_lines(&wt.dir, &format!("{}...{}", wt.base_sha, wt.head_sha))?,
    };
    plan.write(&Facts {
        pr_id: url.id(),
        pr_title: pr.title.clone(),
        pr_url: url.url(),
        pr_author: pr.author.clone(),
        repo_visibility: pr.visibility.clone(),
    })?;
    interrupted(stop)?;

    // The sous starts in the review folder, so Claude Code must trust it,
    // which it does when the user has trusted a folder above it.
    let session = kitchen.open(&folder.path).map_err(|e| {
        format!(
            "{}. If Claude Code is asking whether to trust the review folder, trust {} once: run claude there and answer yes",
            e.trim_end_matches('.'),
            home.join(".knightwatch").display()
        )
    })?;
    let dir = folder.path.display();
    session.ticket_sous(&format!(
        "Follow {dir}/playbook.md for the review planned in {dir}/plan.json. \
         Reply exactly SILENT once {dir}/result.json is written."
    ))?;
    let result = folder.path.join("result.json");
    while !result.exists() {
        interrupted(stop)?;
        if started.elapsed() >= deadline {
            return Err(format!(
                "the review passed its {}-minute deadline; nothing was saved",
                deadline.as_secs() / 60
            ));
        }
        std::thread::sleep(POLL);
    }
    drop(session);
    drop(wt);
    folder.keep = true;
    Ok(Finished {
        folder: folder.path.clone(),
        staged,
    })
}

fn interrupted(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) {
        return Err("interrupted; the review was stopped and nothing was saved".into());
    }
    Ok(())
}
