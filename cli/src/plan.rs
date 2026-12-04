//! `plan.json`, the review folder's plan (§4.1).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// `plan.json`: what the sous sequences and what `accept` checks against.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub review_folder: PathBuf,
    pub worktree: PathBuf,
    /// This binary, for the sous to run `accept`.
    pub knightwatch: PathBuf,
    /// Specialists that clear their floor, in the fleet's order.
    pub specialists: Vec<String>,
    pub skipped_specialists: Vec<String>,
    pub re_review: bool,
    /// An earlier review's `Inferred intent:` line; no intent cook runs.
    pub frozen_intent: Option<String>,
    pub guidance: Option<String>,
    /// For the complexity budget.
    pub pr_body: String,
    /// Additions minus deletions of the whole PR.
    pub net_lines: i64,
}

impl Plan {
    pub fn read(folder: &Path) -> Result<Plan, String> {
        let path = folder.join("plan.json");
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{} is malformed: {e}", path.display()))
    }

    pub fn scratch(&self) -> PathBuf {
        self.worktree.join(crate::stage::SCRATCH)
    }

    /// Every step a cook may be hired for.
    pub fn steps(&self) -> Vec<String> {
        let mut steps = vec!["dead-code-search".to_string()];
        if self.frozen_intent.is_none() {
            steps.insert(0, "intent".into());
        }
        steps.extend(self.specialists.iter().cloned());
        steps.extend(self.specialists.iter().map(|s| format!("critic-{s}")));
        if self.re_review {
            steps.push("momentum".into());
        }
        steps.push("aggregator".into());
        steps
    }
}

/// Writes `text` to `path`, creating its folder.
pub fn put(path: &Path, text: &str) -> Result<(), String> {
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|_| fs::write(path, text))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))
}
