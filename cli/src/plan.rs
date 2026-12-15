//! The review folder up to the kitchen (§4.1): `plan.json`, `playbook.md`
//! and every prompt a cook will read.

use crate::guidance;
use crate::prompts::{self, Facts};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// The playbook, naming the models `prompts/model.txt` pins.
pub fn playbook() -> Result<String, String> {
    let (model, pins) = model_pins(include_str!("../../prompts/model.txt"))?;
    let mut models = format!("`{model}` for every step");
    for (step, model) in pins {
        models += &format!(" except `{step}`, which runs on `{model}`");
    }
    Ok(include_str!("playbook.md").replace("$MODEL", &models))
}

/// A `<step> <model>` line of `prompts/model.txt`.
pub type Pin<'a> = (&'a str, &'a str);

/// `model.txt`'s first line, every step's model, and its later `<step>
/// <model>` lines, each moving one step. As in the fleet, a pin must be two
/// words naming a step, critics included.
pub fn model_pins(text: &str) -> Result<(&str, Vec<Pin<'_>>), String> {
    let mut lines = text.lines();
    let model = lines.next().ok_or("prompts/model.txt is empty")?;
    let is_step = |step: &str| match step.strip_prefix("critic-") {
        Some(angle) => prompts::is_specialist(angle),
        None => {
            prompts::is_specialist(step)
                || ["intent", "dead-code-search", "momentum", "aggregator"].contains(&step)
        }
    };
    let pins = lines.map(
        |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
            [step, model] if is_step(step) => Ok((step, model)),
            [step, _] => Err(format!(
                "prompts/model.txt pins {step:?}, which names no step"
            )),
            _ => Err(format!(
                "prompts/model.txt line {line:?} is not '<step> <model>'"
            )),
        },
    );
    Ok((model, pins.collect::<Result<_, _>>()?))
}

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
    /// Reviewed the whole PR, so a later whole-PR run of the head may reuse
    /// it. False for a plan saved when changes-only was the default.
    #[serde(default)]
    pub whole_pr: bool,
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
        put(&dir.join("playbook.md"), &playbook()?)?;
        // Each cook writes its output here, and none creates it.
        let out = dir.join("out");
        fs::create_dir_all(&out).map_err(|e| format!("couldn't create {}: {e}", out.display()))?;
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

/// A UTC start time plus the clock in nanoseconds, fixed-width hex, so IDs
/// sort by start time even within one second:
/// `20261204T174011Z-18a3f0c2d4e5b6a7`.
pub fn review_id(at: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_nanos();
    format!("{}-{nanos:016x}", at.replace(['-', ':'], ""))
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
    fn review_ids_started_in_one_second_sort_in_start_order() {
        let ids: Vec<String> = (0..20)
            .map(|_| super::review_id("2026-12-04T17:40:11Z"))
            .collect();
        assert!(ids[0].starts_with("20261204T174011Z-"), "{ids:?}");
        assert!(ids.is_sorted(), "{ids:?}");
    }
}
