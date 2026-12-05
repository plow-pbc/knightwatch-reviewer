//! The review folder up to the kitchen (§4.1): `plan.json`, `playbook.md`
//! and every prompt a cook will read.

use crate::prompts::{self, Facts};
use crate::{git, guidance};
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
    /// An earlier review's `Inferred intent:` line. It stays the staged
    /// intent, and its budget stays frozen; the intent cook still runs and
    /// its output must still pass.
    pub frozen_intent: Option<String>,
    pub guidance: Option<String>,
    /// For the complexity budget.
    pub pr_body: String,
    /// Additions minus deletions of the whole PR.
    pub net_lines: i64,
    /// Changed lines of the reviewed diff, which set the reasoning effort.
    pub changed_lines: u64,
}

/// The fleet's `SMALL_PR_LOC`: a diff under this many changed lines is
/// reviewed at medium effort.
const SMALL_PR_LOC: u64 = 500;

/// `step`'s reasoning effort, as `lib/pipeline.py` sets it: the final editor
/// at xhigh, the dead-code search at medium, and every other step at medium
/// under `SMALL_PR_LOC` changed lines, else high.
pub fn effort(step: &str, changed_lines: u64) -> &'static str {
    match step {
        "aggregator" => "xhigh",
        "dead-code-search" => "medium",
        _ if changed_lines < SMALL_PR_LOC => "medium",
        _ => "high",
    }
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
        let mut steps = vec!["intent".to_string(), "dead-code-search".to_string()];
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
        // `efforts` is for the sous, which passes each step's to its hire.
        let mut json = serde_json::to_value(self).map_err(|e| e.to_string())?;
        json["efforts"] = self
            .steps()
            .into_iter()
            .map(|step| {
                let effort = effort(&step, self.changed_lines);
                (step, Value::from(effort))
            })
            .collect::<serde_json::Map<_, _>>()
            .into();
        let json = serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?;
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
    use super::effort;

    #[test]
    fn effort_is_the_fleets() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        let script = "import sys; sys.path.insert(0, sys.argv[1] + '/lib'); import pipeline; \
                      print(' '.join(pipeline._reasoning_effort(int(n)) for n in sys.argv[2:]))";
        let sizes = [0, 120, 499, 500, 5000];
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", script, root])
            .args(sizes.map(|n| n.to_string()))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let ours: Vec<&str> = sizes.iter().map(|&n| effort("security", n)).collect();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            ours.join(" ")
        );
        assert_eq!(effort("critic-security", 120), "medium");
        assert_eq!(effort("dead-code-search", 5000), "medium");
        assert_eq!(effort("aggregator", 120), "xhigh");
    }

    #[test]
    fn review_ids_sort_by_time() {
        let id = super::review_id("2026-12-04T17:40:11Z");
        assert_eq!(id.len(), "20261204T174011Z-6414".len(), "{id}");
        assert_eq!(&id[8..9], "T");
        assert_eq!(&id[15..17], "Z-");
    }
}
