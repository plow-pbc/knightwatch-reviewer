//! Run a review, then judge its accepted outputs and save the verdict.

use crate::child::{self, Watch};
use crate::formats::{self, AggregatorVerdict};
use crate::github::{self, Ci, Gh};
use crate::kitchen::Kitchen;
use crate::plan::{self, Plan};
use crate::pr::Pr;
use crate::prompts::{self, Facts};
use crate::stage::{self, Staged};
use crate::storage::{History, pr_dir, read_optional};
use crate::worktree::Worktree;
use crate::{complexity, guidance, report, rounds};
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

/// A review the kitchen finished: its folder, and what was staged for it.
#[derive(Debug)]
pub struct Finished {
    pub folder: PathBuf,
    pub at: String,
    pub staged: Staged,
    /// A fresh read on the reviewed head for the final verdict.
    pub final_ci: Ci,
}

pub struct Options<'a> {
    pub guidance: Option<&'a str>,
    pub deadline: Duration,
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
    options: Options<'_>,
    stop: &Arc<AtomicBool>,
) -> Result<Finished, String> {
    let _watch = Watch::new(stop, Some(options.deadline));
    let at = rounds::utc_now();
    kitchen.check_version()?;
    let url = &pr.url;
    let review_id = plan::review_id(&at);
    let history = History::load(home, url)?;
    let earlier = history.earlier()?;
    let frozen = history.frozen_intent()?;
    let frozen_intent = frozen
        .as_ref()
        .map(|saved| formats::parse_intent(&saved.intent).map(|intent| intent.line))
        .transpose()?;
    // Dropped last: the kitchen closes, then the worktree goes, then this.
    let mut folder = Folder {
        path: pr_dir(home, url).join(&pr.head_sha).join(&review_id),
        keep: false,
    };
    fs::create_dir_all(&folder.path)
        .map_err(|e| format!("couldn't create {}: {e}", folder.path.display()))?;
    let wt = Worktree::create(pr, home, remote, &review_id)?;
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
        frozen_intent,
        guidance: options.guidance.map(str::to_owned),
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
    while !result.exists() {
        child::check()?;
        std::thread::sleep(POLL);
    }
    // Restore the review deadline after the cleanup drops disarm their watches.
    child::unwatched(|| {
        drop(session);
        drop(wt);
    });
    child::check()?;
    let final_ci = github::read_ci(gh, url, &pr.head_sha)?;
    child::check()?;
    folder.keep = true;
    Ok(Finished {
        folder: folder.path.clone(),
        at,
        staged,
        final_ci,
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

/// Publish the verdict last so readers only see complete records.
pub fn finalize(pr: &Pr, folder: &Path, at: &str, ci: &Ci) -> Result<Value, String> {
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
    if plan.frozen_intent.is_none() && accepted("intent")?.is_none() {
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
    match ci {
        Ci::Read(_) if !ci.failed().is_empty() => reasons.push(Reason::new(
            "ci_failed",
            "CI failed on the reviewed commit.",
        )),
        Ci::Unreadable(error) => reasons.push(Reason::new(
            "review_incomplete",
            format!("CI could not be read: {error}"),
        )),
        Ci::Read(_) => {}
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
    let report = folder.join("report.html");
    let html = report::render(
        pr,
        verdict,
        &reasons,
        &pending,
        guided,
        aggregator.as_deref(),
    );
    fs::write(&report, html).map_err(|e| format!("couldn't write {}: {e}", report.display()))?;
    let result = json!({
        "pr": pr.url.url(), "head_sha": pr.head_sha, "verdict": verdict,
        "reasons": reasons, "pending": pending, "report": report
    });
    let mut saved = result.clone();
    saved["at"] = json!(at);
    saved["guidance"] = json!(plan.guidance);
    let path = folder.join("verdict.json");
    let write = |e| format!("couldn't write {}: {e}", path.display());
    let mut file = tempfile::NamedTempFile::new_in(&folder).map_err(write)?;
    writeln!(file, "{saved}").map_err(write)?;
    file.persist(&path).map_err(|e| write(e.error))?;
    Ok(result)
}

/// Posts `result`, `finalize`'s answer for the review in `folder`, as the
/// PR's one comment from this CLI, edited in place by later reviews; returns
/// the comment's URL.
pub fn post(gh: Gh, pr: &Pr, folder: &Path, result: &Value) -> Result<String, String> {
    let accepted = |step: &str| read_optional(&folder.join(format!("accepted/{step}.md")));
    let mut body = format!(
        "{}\n## knightwatch: {}\n\nReviewed commit {}.\n",
        github::CLI_MARKER,
        result["verdict"].as_str().unwrap_or_default(),
        pr.head_sha
    );
    for reason in result["reasons"].as_array().into_iter().flatten() {
        body += &format!("\n- {}", reason["message"].as_str().unwrap_or_default());
    }
    if let Some(text) = Plan::read(folder)?.guidance {
        let outcome = accepted("guidance")?.and_then(|out| guidance::result(&out).ok());
        let label = outcome.map_or("no result", guidance::Outcome::label);
        body += &format!("\n\n**Guidance: {label}**\n");
        for line in text.lines() {
            body += &format!("\n> {line}");
        }
    }
    if let Some(review) = accepted("aggregator")? {
        body += &format!("\n\n---\n\n{}", review.trim());
    }
    body += "\n\n---\n<sub>A local review by the knightwatch CLI, run with this account's gh login.</sub>\n";
    github::post_review(gh, &pr.url, &body)
}
