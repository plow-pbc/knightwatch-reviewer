//! The model and reasoning effort each step's cook ran on. `accept` records
//! the attempt it checks in `models/<step>.json` while the cook's Codex
//! session is still there (closing the kitchen archives it); the verdict
//! gathers them into `models.json`.

use crate::kitchen::Kitchen;
use crate::plan::{Plan, put};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepModel {
    pub attempt: u32,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `codex`: the cook's Codex session, as it ran. `kitchen`: as kitchen
    /// hired it, where null is kitchen's default. null: neither was found.
    pub source: Option<String>,
}

/// Records what `<step>-a<attempt>` ran on. An `ended` cook may never have
/// started, so it is recorded only when its own Codex session shows it ran.
pub fn record(
    folder: &Path,
    plan: &Plan,
    step: &str,
    attempt: u32,
    ended: bool,
) -> Result<(), String> {
    let cook = format!("{step}-a{attempt}");
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let codex = std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    let ran = codex_session(&codex, folder, &plan.worktree, &cook);
    if ended && ran.is_none() {
        return Ok(());
    }
    let found = ran.map(|ran| (ran, "codex")).or_else(|| {
        Kitchen::from_env(&home)
            .hired_with(folder, &cook)
            .map(|hired| (hired, "kitchen"))
    });
    let ((model, effort), source) = match found {
        Some((ran, source)) => (ran, Some(source.to_string())),
        None => ((None, None), None),
    };
    let record = StepModel {
        attempt,
        model,
        effort,
        source,
    };
    let json = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
    put(&folder.join("models").join(format!("{step}.json")), &json)
}

/// The model and effort of the newest turn of the Codex session that ran in
/// `worktree` and was ticketed to write `out/<cook>.md`. Only sessions
/// written since the review was planned are read.
fn codex_session(
    codex: &Path,
    folder: &Path,
    worktree: &Path,
    cook: &str,
) -> Option<(Option<String>, Option<String>)> {
    let since = fs::metadata(folder.join("plan.json"))
        .and_then(|m| m.modified())
        .ok()?;
    let mut sessions = Vec::new();
    collect_sessions(&codex.join("sessions"), since, 4, &mut sessions);
    sessions.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    let worktree_real = worktree.canonicalize().ok();
    let marker = format!("/out/{cook}.md");
    sessions.into_iter().find_map(|(_, path)| {
        let mut lines = BufReader::new(fs::File::open(path).ok()?).lines();
        let meta: Value = serde_json::from_str(&lines.next()?.ok()?).ok()?;
        let cwd = Path::new(meta["payload"]["cwd"].as_str()?);
        if cwd != worktree && cwd.canonicalize().ok() != worktree_real {
            return None;
        }
        let (mut named, mut turn) = (false, None);
        for line in lines.map_while(Result::ok) {
            named |= line.contains(&marker);
            if line.contains(r#""type":"turn_context""#) {
                let v: Value = serde_json::from_str(&line).ok()?;
                let field = |k: &str| v["payload"][k].as_str().map(String::from);
                turn = Some((field("model"), field("effort")));
            }
        }
        if named { turn } else { None }
    })
}

/// `*.jsonl` files under `dir`, `depth` folders deep at most, modified at
/// or after `since`.
fn collect_sessions(
    dir: &Path,
    since: SystemTime,
    depth: u32,
    out: &mut Vec<(SystemTime, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let (path, Ok(meta)) = (entry.path(), entry.metadata()) else {
            continue;
        };
        if meta.is_dir() {
            if depth > 0 {
                collect_sessions(&path, since, depth - 1, out);
            }
        } else if path.extension().is_some_and(|e| e == "jsonl")
            && let Ok(modified) = meta.modified()
            && modified >= since
        {
            out.push((modified, path));
        }
    }
}

/// Each planned step's record, in the plan's order, saved as `models.json`
/// for the steps that have one.
pub fn gather(folder: &Path, plan: &Plan) -> Result<Vec<(String, Option<StepModel>)>, String> {
    let steps: Vec<(String, Option<StepModel>)> = plan
        .steps()
        .into_iter()
        .map(|step| {
            let path = folder.join("models").join(format!("{step}.json"));
            let record = fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok());
            (step, record)
        })
        .collect();
    let json: serde_json::Map<String, Value> = steps
        .iter()
        .filter_map(|(step, record)| {
            Some((step.clone(), serde_json::to_value(record.as_ref()?).ok()?))
        })
        .collect();
    let text = serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?;
    put(&folder.join("models.json"), &format!("{text}\n"))?;
    Ok(steps)
}
