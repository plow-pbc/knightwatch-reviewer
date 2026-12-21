//! Completed review folders are the PR's review history.

use crate::complexity::Budget;
use crate::pr::{self, PrUrl};
use crate::stage::EarlierReview;
use crate::target::Target;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub fn pr_dir(home: &Path, url: &PrUrl) -> PathBuf {
    home.join(".knightwatch/repos")
        .join(url.dir())
        .join(format!("pr-{}", url.number))
}

/// Opens `name` under ~/.knightwatch/locks, unlocked.
pub(crate) fn open_lock(home: &Path, name: &Path) -> Result<fs::File, String> {
    let path = home.join(".knightwatch/locks").join(name);
    let fail = |e: std::io::Error| format!("couldn't lock {}: {e}", path.display());
    fs::create_dir_all(path.parent().unwrap()).map_err(fail)?;
    let mut open = fs::OpenOptions::new();
    open.create(true).write(true).truncate(false);
    open.open(&path).map_err(fail)
}

/// Waits while another process holds the PR's review lock, then holds it
/// until the returned file is closed; the kernel releases it on any exit.
pub fn lock_pr(home: &Path, url: &PrUrl) -> Result<fs::File, String> {
    let file = open_lock(home, &url.dir().join(format!("pr-{}.lock", url.number)))?;
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::Error(e)) => return Err(format!("couldn't lock the PR: {e}")),
            Err(fs::TryLockError::WouldBlock) if !std::mem::replace(&mut told, true) => {
                eprintln!("knightwatch: waiting for the review of this PR already running");
            }
            Err(fs::TryLockError::WouldBlock) => {}
        }
        crate::child::check()?;
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

pub struct FrozenIntent {
    pub intent: String,
    pub complexity: Budget,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Verdict {
    #[serde(rename = "APPROVED")]
    Approved,
    #[serde(rename = "NOT APPROVED")]
    NotApproved,
}

#[derive(Deserialize)]
struct SavedVerdict {
    head_sha: String,
    verdict: Verdict,
    reasons: Vec<Value>,
    at: String,
    report: PathBuf,
    #[serde(default)]
    guidance: Option<String>,
    #[serde(default)]
    base: Option<String>,
    /// False for a review saved when changes-only was the default.
    #[serde(default)]
    whole_pr: bool,
}

struct SavedReview {
    id: String,
    folder: PathBuf,
    saved: SavedVerdict,
}

impl SavedReview {
    fn has(&self, code: &str) -> bool {
        self.saved.reasons.iter().any(|r| r["code"] == code)
    }

    fn complete(&self) -> bool {
        !self.has("review_incomplete") && !self.has(crate::review::INFRA_FAILED)
    }

    /// Beside the saved report, so the path matches the one review printed.
    fn findings(&self) -> Value {
        findings(self.saved.report.parent().unwrap_or(&self.folder))
    }
}

/// Some specialist of the review in `folder` was under its floor, so its
/// angle never saw that review's commits.
fn under_floor(folder: &Path) -> Result<bool, String> {
    let ran = crate::plan::Plan::read(folder)?.specialists;
    let roster = crate::prompts::specialists();
    Ok(roster.iter().any(|(s, _)| !ran.contains(s)))
}

/// The path to the final editor's review in `folder`, or null.
pub fn findings(folder: &Path) -> Value {
    let path = folder.join("accepted/aggregator.md");
    if path.exists() {
        json!(path)
    } else {
        Value::Null
    }
}

#[derive(Default)]
pub struct History(Vec<SavedReview>);

impl History {
    pub fn load(home: &Path, url: &PrUrl) -> Result<Self, String> {
        let mut reviews = Vec::new();
        for sha in subdirs(&pr_dir(home, url))? {
            for folder in subdirs(&sha)? {
                let path = folder.join("verdict.json");
                let Some(text) = read_optional(&path)? else {
                    continue;
                };
                let saved: SavedVerdict = serde_json::from_str(&text)
                    .map_err(|e| format!("couldn't parse {}: {e}", path.display()))?;
                if sha.file_name().and_then(|s| s.to_str()) != Some(&saved.head_sha) {
                    return Err(format!("head commit does not match {}", path.display()));
                }
                reviews.push(SavedReview {
                    id: folder.file_name().unwrap().to_string_lossy().into_owned(),
                    folder,
                    saved,
                });
            }
        }
        reviews.sort_by(|a, b| (&a.id, &a.saved.head_sha).cmp(&(&b.id, &b.saved.head_sha)));
        Ok(Self(reviews))
    }

    /// Complete earlier reviews that supply staging's history, oldest first.
    pub fn earlier(&self) -> Result<Vec<EarlierReview>, String> {
        let mut earlier = Vec::new();
        for review in &self.0 {
            if !review.complete() {
                continue;
            }
            if let Some(aggregator) = read_optional(&review.folder.join("accepted/aggregator.md"))?
            {
                earlier.push(EarlierReview {
                    sha: review.saved.head_sha.clone(),
                    base: review.saved.base.clone(),
                    approved: review.saved.verdict == Verdict::Approved,
                    partial: review.has(crate::review::SPECIALIST_SKIPPED)
                        || under_floor(&review.folder)?,
                    at: review.saved.at.clone(),
                    aggregator,
                });
            }
        }
        Ok(earlier)
    }

    pub fn frozen_intent(&self) -> Result<Option<FrozenIntent>, String> {
        for review in self
            .0
            .iter()
            .filter(|r| !r.has(crate::review::INFRA_FAILED))
        {
            let path = review.folder.join("complexity.json");
            if let (Some(intent), Some(complexity)) = (
                read_optional(&review.folder.join("accepted/intent.md"))?,
                read_optional(&path)?,
            ) {
                let complexity = serde_json::from_str(&complexity)
                    .map_err(|e| format!("couldn't parse {}: {e}", path.display()))?;
                return Ok(Some(FrozenIntent { intent, complexity }));
            }
        }
        Ok(None)
    }

    /// The newest review of `head`, if it was of the PR against `base`: the
    /// record `check` and `merge` answer from, and the only one reused.
    fn current(&self, head: &str, base: &str) -> Option<&SavedReview> {
        let newest = self.0.iter().rev().find(|r| r.saved.head_sha == head);
        newest.filter(|r| r.saved.base.as_deref() == Some(base))
    }

    /// The current review of `target`, if complete, run with `guidance`, and
    /// whole-PR if `whole_pr` is asked for: when it ran, and its folder.
    pub fn reusable(
        &self,
        target: &Target,
        guidance: Option<&str>,
        whole_pr: bool,
    ) -> Option<(String, &Path)> {
        let review = self.current(&target.head_sha, target.base()?)?;
        let scope_ok = !whole_pr || review.saved.whole_pr;
        // A partial review's skipped angle gets another chance.
        let partial = review.has(crate::review::SPECIALIST_SKIPPED);
        (review.complete() && !partial && review.saved.guidance.as_deref() == guidance && scope_ok)
            .then(|| (review.saved.at.clone(), review.folder.as_path()))
    }

    /// The current review's verdict, spelled as `check` prints it.
    pub fn current_verdict(&self, head: &str, base: &str) -> Option<Value> {
        self.current(head, base).map(|r| json!(r.saved.verdict))
    }

    fn answer(&self, url: &PrUrl, head: &str, base: &str) -> Value {
        let current = self.current(head, base);
        let reviews = self.0.iter().rev().map(|r| &r.saved);
        let (verdict, reasons) = match current {
            Some(r) => (r.saved.verdict, r.saved.reasons.clone()),
            None => (
                Verdict::NotApproved,
                vec![
                    json!({"code": "no_review", "message": "The latest commit needs a review against the current base branch."}),
                ],
            ),
        };
        let reviews: Vec<_> = reviews
            .map(|r| {
                json!({
                    "sha": r.head_sha, "verdict": r.verdict, "at": r.at, "report": r.report
                })
            })
            .collect();
        let findings = current.map_or(Value::Null, SavedReview::findings);
        json!({"pr": url.url(), "head_sha": head, "verdict": verdict, "reasons": reasons, "findings": findings, "reviews": reviews})
    }
}

pub fn check(url: &PrUrl) -> Result<Value, String> {
    let (head, base) = pr::head(&pr::gh, url)?;
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(History::load(Path::new(&home), url)?.answer(url, &head, &base))
}

/// The verdict this review last posted to the PR, from `posted.json`.
pub fn posted_verdict(folder: &Path) -> Option<String> {
    let text = fs::read_to_string(folder.join("posted.json")).ok()?;
    let posted: Value = serde_json::from_str(&text).ok()?;
    posted["verdict"].as_str().map(String::from)
}

/// Records a successful post of `verdict` as `comment`.
pub fn record_post(folder: &Path, verdict: &Value, comment: &str) -> Result<(), String> {
    let path = folder.join("posted.json");
    let text = json!({"verdict": verdict, "comment": comment});
    fs::write(&path, format!("{text}\n"))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("couldn't read {}: {e}", path.display())),
    }
}

fn subdirs(path: &Path) -> Result<Vec<PathBuf>, String> {
    let fail = |e| format!("couldn't list {}: {e}", path.display());
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(fail(e)),
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(fail)?;
        if entry.file_type().map_err(fail)?.is_dir() {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}
