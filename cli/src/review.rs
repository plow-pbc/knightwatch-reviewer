//! Run a review, then judge its accepted outputs and save the verdict.

use crate::child::{self, Watch};
use crate::formats::{self, AggregatorVerdict};
use crate::github::{self, Gh};
use crate::kitchen::Kitchen;
use crate::plan::{self, Plan};
use crate::prompts;
use crate::stage;
use crate::storage::{History, read_optional};
use crate::target::Target;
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
    /// Review only what changed since the latest earlier review.
    pub changes_only: bool,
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
    // A branch review is always a whole first review.
    let history = match target.pr_url() {
        Some(url) => History::load(home, url)?,
        None => History::default(),
    };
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
    let staged = stage::stage(target, &wt, &earlier, options.changes_only, home, gh)?;
    let specialists = prompts::specialists()
        .iter()
        .map(|(s, _)| s.clone())
        .filter(|s| !staged.skipped.contains(&s.as_str()))
        .collect();
    size::save(&folder.path, &staged.size)?;
    let plan = Plan {
        review_folder: folder.path.clone(),
        worktree: wt.dir.clone(),
        knightwatch: std::env::current_exe().map_err(|e| e.to_string())?,
        specialists,
        re_review: !earlier.is_empty(),
        whole_pr: matches!(staged.scope, stage::Scope::First | stage::Scope::Whole),
        frozen_intent,
        guidance: options.guidance.map(str::to_owned),
        pr_body: target.body.clone(),
        net_lines: staged.size.net(),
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
    let session = kitchen.open(&folder.path, home).map_err(|e| {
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
            let done = crate::accept::steps_done(&log);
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
    // A push or retarget since staging would make this verdict stale.
    github::confirm_head(gh, target)?;
    // A stop can land while that lookup's output is already in.
    child::check()?;
    folder.keep = true;
    Ok(Finished {
        folder: folder.path.clone(),
        at,
    })
}

/// A step ended without output; such a review is never posted or reused.
pub const INFRA_FAILED: &str = "review_infra_failed";
/// A refused specialist was skipped: the review is posted but never approves,
/// and the next changes-only review covers the whole PR.
pub const SPECIALIST_SKIPPED: &str = "specialist_skipped";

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
/// the result and the PR comment's body, if the review may be posted: one
/// whose step ended without output never is.
pub fn finalize(
    target: &Target,
    folder: &Path,
    at: &str,
) -> Result<(Value, Option<String>), String> {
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
    // Without an intent the playbook runs no specialist or final editor.
    let intent = accepted("intent")?.is_some();
    // Readers see the editor's body; the verdict line is this review's to give.
    let (shown, parsed) = aggregator
        .as_deref()
        .and_then(|text| formats::parse_aggregator(text).ok())
        .unzip();
    match parsed {
        Some(AggregatorVerdict::Approve { pending: items }) => pending = items,
        Some(AggregatorVerdict::Comment) => reasons.push(Reason::new(
            "needs_changes",
            "The final editor requested changes.",
        )),
        None => missing.extend(intent.then(|| "aggregator".to_string())),
    }
    missing.extend((!intent).then(|| "intent".to_string()));
    let (ended, skipped) = crate::accept::unfinished(&folder)?;
    let mut partial = Vec::new();
    for step in plan.specialists.iter().filter(|_| intent) {
        let critic = format!("critic-{step}");
        if skipped.contains(step) || skipped.contains(&critic) {
            partial.push(step.as_str());
            continue;
        }
        match accepted(step)? {
            Some(text) if !formats::probe_ids(&text).is_empty() => {
                if accepted(&critic)?.is_none() {
                    missing.push(critic);
                }
            }
            Some(_) => {}
            None => missing.push(step.clone()),
        }
    }
    if !partial.is_empty() {
        reasons.push(Reason::new(
            SPECIALIST_SKIPPED,
            format!(
                "⏱️ Partial review — specialist(s) did not complete and were skipped: `{}`",
                partial.join(",")
            ),
        ));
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
    // Any step, needed or not, whose cook ended without output.
    missing.retain(|s| !ended.contains_key(s));
    if !ended.is_empty() {
        let why: Vec<_> = ended
            .iter()
            .map(|(s, why)| format!("{s} ({why})"))
            .collect();
        reasons.push(Reason::new(
            INFRA_FAILED,
            format!("Review steps did not finish: {}.", why.join("; ")),
        ));
    }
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
    let branch = target.branch();
    let advisory = branch.map(|b| {
        let (name, base) = (&target.title, &b.base_sha);
        format!("**Advisory branch review** of {name} against {base}.")
    });
    let mut about: Vec<String> = advisory
        .into_iter()
        .chain(size.iter().map(|s| format!("**Size:** {}", s.line())))
        .chain(budget.iter().map(|b| b.note.clone()))
        .collect();
    let models = crate::models::gather(&folder, &plan)?;
    let report = folder.join("report.html");
    let link = target.pr_url().map(|url| url.url());
    let html = report::render(
        link.as_deref(),
        &target.head_sha,
        verdict,
        &reasons,
        &pending,
        &about,
        guided,
        shown,
        &models,
    );
    fs::write(&report, html).map_err(|e| format!("couldn't write {}: {e}", report.display()))?;
    // A PR's comment. The final review is already shown, and the guided
    // run's report, which may print anything the commands did, stays local.
    // The comment shows no verdict line, so it names the pending items, with
    // '<' escaped so GitHub doesn't read one as an HTML tag.
    if !pending.is_empty() {
        let items = pending.join(", ").replace('<', "&lt;");
        about.push(format!("**Pending items:** {items}"));
    }
    let md = if link.is_some() {
        let mut steps = Vec::new();
        for step in plan
            .steps()
            .into_iter()
            .filter(|s| s != "aggregator" && s != "guidance")
        {
            if let Some(text) = accepted(&step)? {
                steps.push((step, text));
            }
        }
        Some(report::markdown(
            &target.head_sha,
            verdict,
            &reasons,
            &about,
            guided,
            shown,
            &steps,
        ))
    } else {
        None
    };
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
    if let Some(b) = branch {
        result["branch"] = json!(target.title);
        result["base_sha"] = json!(b.base_sha);
        result["uncommitted_changes"] = json!(b.uncommitted);
    }
    let mut saved = result.clone();
    saved["at"] = json!(at);
    saved["guidance"] = json!(plan.guidance);
    saved["whole_pr"] = json!(plan.whole_pr);
    saved["base"] = json!(target.base());
    save(&folder.join("verdict.json"), &format!("{saved}\n"))?;
    // A copy for the reader; the post uses `md` itself.
    if let Some(md) = &md {
        let _ = save(&folder.join("comment.md"), md);
    }
    Ok((result, md.filter(|_| ended.is_empty())))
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
