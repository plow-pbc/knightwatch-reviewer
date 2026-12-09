//! Run a review, then judge its accepted outputs and save the verdict.

use crate::child::{self, Watch};
use crate::formats::{self, AggregatorVerdict};
use crate::github::{self, Gh};
use crate::kitchen::Kitchen;
use crate::plan::{self, Plan};
use crate::prompts;
use crate::stage;
use crate::storage::{History, read_optional};
use crate::target::{Kind, Target};
use crate::worktree::Worktree;
use crate::{complexity, guidance, report, rounds, size};
use serde::Serialize;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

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

/// A review the kitchen finished: its folder.
#[derive(Debug)]
pub struct Finished {
    pub folder: PathBuf,
    pub at: String,
}

pub struct Options<'a> {
    pub guidance: Option<&'a str>,
    pub deadline: Duration,
}

/// Runs the review of `target` to a finished folder. On any failure,
/// the deadline, or `stop` (Ctrl-C, SIGTERM), the kitchen is closed and the
/// worktree, refs and review folder are removed before returning `Err`.
pub fn run(
    target: &Target,
    home: &Path,
    gh: Gh,
    kitchen: &Kitchen,
    options: Options<'_>,
    stop: &Arc<AtomicBool>,
) -> Result<Finished, String> {
    let _watch = Watch::new(stop, Some(options.deadline));
    let started = std::time::Instant::now();
    let at = rounds::utc_now();
    kitchen.check_version()?;
    let review_id = plan::review_id(&at);
    let history = History::of(home, target)?;
    let earlier = history.earlier()?;
    let frozen = history.frozen_intent()?;
    let frozen_intent = frozen
        .as_ref()
        .map(|saved| formats::parse_intent(&saved.intent).map(|intent| intent.line))
        .transpose()?;
    // Dropped last: the kitchen closes, then the worktree goes, then this.
    let mut folder = Folder {
        path: target.dir(home).join(&target.head_sha).join(&review_id),
        keep: false,
    };
    fs::create_dir_all(&folder.path)
        .map_err(|e| format!("couldn't create {}: {e}", folder.path.display()))?;
    let wt = Worktree::create(target, home, &review_id)?;
    let staged = stage::stage(target, &wt, &earlier, home, gh)?;
    let specialists = prompts::specialists()
        .iter()
        .map(|(s, _)| s.clone())
        .filter(|s| !staged.skipped.contains(&s.as_str()))
        .collect();
    let size = size::measure(&wt.dir, &format!("{}...{}", wt.base_sha, wt.head_sha))?;
    size::save(&folder.path, &size)?;
    let plan = Plan {
        review_folder: folder.path.clone(),
        worktree: wt.dir.clone(),
        knightwatch: std::env::current_exe().map_err(|e| e.to_string())?,
        specialists,
        re_review: !earlier.is_empty(),
        frozen_intent,
        guidance: options.guidance.map(str::to_owned),
        pr_body: target.body.clone(),
        net_lines: size.net(),
        changed_lines: staged.changed_lines,
    };
    plan.write(&target.facts())?;
    if let Some(frozen) = frozen {
        let budget = complexity::reassess(&plan.pr_body, plan.net_lines, &frozen.complexity);
        complexity::stage(&folder.path, &plan.scratch(), &budget)?;
    }
    child::check()?;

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
    let (total, mut logged) = (plan.steps().len(), 0);
    loop {
        child::check()?;
        let log = fs::read_to_string(folder.path.join("accept.log")).unwrap_or_default();
        if log.lines().count() > logged {
            logged = log.lines().count();
            // A specialist with no probes needs no critic: that one is done too.
            let done: usize = log
                .lines()
                .map(|l| match l.split(' ').nth(3) {
                    Some("ok") => 1,
                    Some("ok:") => 2,
                    _ => 0,
                })
                .sum();
            let secs = started.elapsed().as_secs();
            eprintln!(
                "knightwatch: {done}/{total} steps done ({}m{:02}s)",
                secs / 60,
                secs % 60
            );
        }
        if result.exists() {
            break;
        }
        std::thread::sleep(POLL);
    }
    // Restore the review deadline after the cleanup drops disarm their watches.
    child::unwatched(|| {
        drop(session);
        drop(wt);
    });
    child::check()?;
    if let Kind::Pr { url, .. } = &target.kind {
        // A push since staging would make this verdict about a superseded head.
        github::confirm_head(gh, url, &target.head_sha)?;
        // A stop can land while that lookup's output is already in.
        child::check()?;
    }
    folder.keep = true;
    Ok(Finished {
        folder: folder.path.clone(),
        at,
    })
}

#[derive(Serialize)]
pub(crate) struct Reason {
    code: &'static str,
    pub(crate) message: String,
}

impl Reason {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Publish the verdict last so readers only see complete records. Returns
/// the result and the PR comment's body.
pub fn finalize(target: &Target, folder: &Path, at: &str) -> Result<(Value, String), String> {
    let folder = folder
        .canonicalize()
        .map_err(|e| format!("couldn't open {}: {e}", folder.display()))?;
    let plan = Plan::read(&folder)?;
    let accepted = |step: &str| {
        read_optional(&folder.join("accepted").join(format!("{step}.md")))
            .map(|text| text.filter(|s| !s.trim().is_empty()))
    };
    let mut reasons = Vec::new();
    let mut missing = Vec::new();
    let mut pending = Vec::new();
    let aggregator = accepted("aggregator")?;
    match aggregator
        .as_deref()
        .and_then(|text| formats::parse_aggregator(text).ok())
    {
        Some(AggregatorVerdict::Approve { pending: items }) => pending = items,
        Some(AggregatorVerdict::Comment) => reasons.push(Reason::new(
            "needs_changes",
            "The final editor requested changes.",
        )),
        None => missing.push("aggregator".to_string()),
    }
    if accepted("intent")?.is_none() {
        missing.push("intent".into());
    }
    for step in &plan.specialists {
        match accepted(step)? {
            Some(text) if !formats::probe_ids(&text).is_empty() => {
                let critic = format!("critic-{step}");
                if accepted(&critic)?.is_none() {
                    missing.push(critic);
                }
            }
            Some(_) => {}
            None => missing.push(step.clone()),
        }
    }
    let guided = if let Some(text) = plan.guidance.as_deref() {
        let outcome = accepted("guidance")?.and_then(|output| guidance::result(&output).ok());
        match outcome {
            Some(guidance::Outcome::Passed) => {}
            Some(guidance::Outcome::Failed) => {
                reasons.push(Reason::new("guidance_failed", "The guided tests failed."))
            }
            _ => missing.push("guidance".into()),
        }
        Some((text, outcome))
    } else {
        None
    };
    if !missing.is_empty() {
        reasons.push(Reason::new(
            "review_incomplete",
            format!("Missing accepted output for {}.", missing.join(", ")),
        ));
    }

    let verdict = if reasons.is_empty() {
        "APPROVED"
    } else {
        "NOT APPROVED"
    };
    let size = size::read(&folder);
    let budget = read_optional(&folder.join("complexity.json"))?
        .and_then(|text| serde_json::from_str::<complexity::Budget>(&text).ok());
    let mut about: Vec<String> = size
        .iter()
        .map(|s| format!("**Size:** {}", s.line()))
        .chain(budget.iter().map(|b| b.note.clone()))
        .collect();
    if let Some(b) = target.branch() {
        let mut advisory = vec![format!(
            "**Advisory branch review** of {}: head {} against {} at {}. It approves no PR.",
            target.title, target.head_sha, b.base, b.base_sha
        )];
        if b.uncommitted {
            advisory.push("Uncommitted changes to tracked files were not included.".into());
        }
        about.splice(0..0, advisory);
    }
    let models = crate::models::gather(&folder, &plan)?;
    let report = folder.join("report.html");
    let link = match &target.kind {
        Kind::Pr { url, .. } => Some(url.url()),
        Kind::Branch(_) => None,
    };
    let html = report::render(
        link.as_deref(),
        &target.head_sha,
        verdict,
        &reasons,
        &pending,
        &about,
        guided,
        aggregator.as_deref(),
        &models,
    );
    fs::write(&report, html).map_err(|e| format!("couldn't write {}: {e}", report.display()))?;
    let mut steps = Vec::new();
    // The final review is already shown, and the guided run's report, which
    // may print anything the commands did, stays local.
    for step in plan
        .steps()
        .into_iter()
        .filter(|s| s != "aggregator" && s != "guidance")
    {
        if let Some(text) = accepted(&step)? {
            steps.push((step, text));
        }
    }
    let md = report::markdown(
        &target.head_sha,
        verdict,
        &reasons,
        &about,
        guided,
        aggregator.as_deref(),
        &steps,
    );
    let mut size = json!(size);
    if let (Some(fields), Some(b)) = (size.as_object_mut(), &budget) {
        let limit = complexity::limit(b.expected);
        fields.insert(
            "budget".into(),
            json!({"expected": b.expected, "actual": b.actual, "limit": limit, "over": b.over}),
        );
    }
    let mut result = json!({
        "pr": link, "head_sha": target.head_sha, "verdict": verdict,
        "reasons": reasons, "pending": pending, "report": report,
        "findings": crate::storage::findings(&folder), "size": size
    });
    if let Some(b) = target.branch() {
        result["branch"] = json!(target.title);
        result["base_sha"] = json!(b.base_sha);
        result["uncommitted_changes"] = json!(b.uncommitted);
    }
    let mut saved = result.clone();
    saved["at"] = json!(at);
    saved["guidance"] = json!(plan.guidance);
    if let Some(b) = target.branch() {
        saved["base"] = json!(b.base);
    }
    save(&folder.join("verdict.json"), &format!("{saved}\n"))?;
    // A copy of a PR's comment for the reader; the post uses `md` itself.
    if target.branch().is_none() {
        let _ = save(&folder.join("comment.md"), &md);
    }
    Ok((result, md))
}

/// Writes `text` to `path` whole or not at all: a temp file beside it,
/// renamed into place.
fn save(path: &Path, text: &str) -> Result<(), String> {
    let write = |e| format!("couldn't write {}: {e}", path.display());
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(write)?;
    file.write_all(text.as_bytes()).map_err(write)?;
    file.persist(path).map_err(|e| write(e.error))?;
    Ok(())
}
