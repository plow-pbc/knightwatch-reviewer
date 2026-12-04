//! The review folder up to the kitchen (§4.1): `plan.json`, `playbook.md`
//! and every prompt a cook will read.

use crate::prompts::{self, Facts};
use crate::{git, guidance};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const PLAYBOOK: &str = include_str!("playbook.md");

/// `plan.json`: what the sous sequences and what `accept` checks against.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub review_folder: PathBuf,
    pub worktree: PathBuf,
    /// This binary, for the sous to run `accept`.
    pub knightwatch: PathBuf,
    /// Specialists that clear their floor, in the fleet's order.
    pub specialists: Vec<String>,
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
        if self.guidance.is_some() {
            steps.push("guidance".into());
        }
        steps.push("aggregator".into());
        steps
    }

    /// Writes the plan, the playbook and each step's prompt into the review
    /// folder, and the plan's own review material into `.codex-scratch/`.
    pub fn write(&self, facts: &Facts) -> Result<(), String> {
        let dir = &self.review_folder;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        put(&dir.join("plan.json"), &json)?;
        put(&dir.join("playbook.md"), PLAYBOOK)?;
        for step in self.steps() {
            let prompt = if step == "guidance" {
                guidance::prompt(self.guidance.as_deref().unwrap())
            } else {
                prompts::assemble(&step, facts)?
            };
            put(&dir.join("prompts").join(format!("{step}.md")), &prompt)?;
        }
        if self.guidance.is_some() {
            guidance::stage(&self.scratch(), "pending", "")?;
        }
        if let Some(line) = &self.frozen_intent {
            put(
                &self.scratch().join("inferred-intent.md"),
                &format!("{line}\n"),
            )?;
        }
        Ok(())
    }
}

/// Additions minus deletions over `range`; binary files count zero.
pub fn net_lines(dir: &Path, range: &str) -> Result<i64, String> {
    let numstat = git::run(dir, &["diff", "--no-ext-diff", "--numstat", range])?;
    Ok(numstat
        .lines()
        .map(|line| {
            let mut n = line.split('\t').map(|n| n.parse::<i64>().unwrap_or(0));
            n.next().unwrap_or(0) - n.next().unwrap_or(0)
        })
        .sum())
}

/// A UTC start time plus a short random suffix, so IDs sort by time:
/// `20261204T174011Z-6414`.
pub fn review_id(at: &str) -> String {
    use std::hash::BuildHasher;
    let suffix = std::collections::hash_map::RandomState::new().hash_one(std::process::id());
    let now = at.replace(['-', ':'], "");
    format!("{now}-{:04x}", suffix & 0xffff)
}

/// Writes `text` to `path`, creating its folder.
pub fn put(path: &Path, text: &str) -> Result<(), String> {
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|_| fs::write(path, text))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn review_ids_sort_by_time() {
        let id = super::review_id("2026-12-04T17:40:11Z");
        assert_eq!(id.len(), "20261204T174011Z-6414".len(), "{id}");
        assert_eq!(&id[8..9], "T");
        assert_eq!(&id[15..17], "Z-");
    }
}
