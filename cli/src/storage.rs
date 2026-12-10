//! Completed review folders are the PR's review history.

use crate::complexity::Budget;
use crate::pr::{self, PrUrl};
use crate::stage::EarlierReview;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub fn pr_dir(home: &Path, url: &PrUrl) -> PathBuf {
    home.join(".knightwatch/repos")
        .join(&url.owner)
        .join(&url.repo)
        .join(format!("pr-{}", url.number))
}

/// A PR's `review.lock` while a review of it runs: the holder's pid and
/// start time. Dropping it removes the lock and the PR's folders left empty.
pub struct ReviewLock(PathBuf);

impl ReviewLock {
    /// Waits while a live process holds the PR's lock, then takes it.
    pub fn take(home: &Path, url: &PrUrl) -> Result<ReviewLock, String> {
        let dir = pr_dir(home, url);
        let fail = |e: std::io::Error| format!("couldn't lock {}: {e}", dir.display());
        fs::create_dir_all(&dir).map_err(fail)?;
        let path = dir.join("review.lock");
        // Linked into place whole, so a reader never sees it empty.
        let mine = tempfile::NamedTempFile::new_in(&dir).map_err(fail)?;
        let holder = format!("{} {}", std::process::id(), crate::rounds::utc_now());
        fs::write(mine.path(), holder).map_err(fail)?;
        let mut told = false;
        while let Err(e) = fs::hard_link(mine.path(), &path) {
            if e.kind() != ErrorKind::AlreadyExists {
                return Err(fail(e));
            }
            let held = fs::read_to_string(&path).unwrap_or_default();
            let (pid, since) = held.split_once(' ').unwrap_or_default();
            let kill = std::process::Command::new("kill")
                .args(["-0", pid])
                .output();
            if !kill.is_ok_and(|out| out.status.success()) {
                // Its holder is gone.
                let _ = fs::remove_file(&path);
            } else if !std::mem::replace(&mut told, true) {
                eprintln!(
                    "knightwatch: waiting for the review of this PR that pid {pid} started at {since}"
                );
            }
            crate::child::check()?;
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        Ok(ReviewLock(path))
    }
}

impl Drop for ReviewLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        for dir in self.0.ancestors().skip(1).take(3) {
            let _ = fs::remove_dir(dir);
        }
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
}

struct SavedReview {
    id: String,
    folder: PathBuf,
    saved: SavedVerdict,
}

impl SavedReview {
    fn complete(&self) -> bool {
        !self
            .saved
            .reasons
            .iter()
            .any(|r| r["code"] == "review_incomplete")
    }

    /// Beside the saved report, so the path matches the one review printed.
    fn findings(&self) -> Value {
        findings(self.saved.report.parent().unwrap_or(&self.folder))
    }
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
                    approved: review.saved.verdict == Verdict::Approved,
                    at: review.saved.at.clone(),
                    aggregator,
                });
            }
        }
        Ok(earlier)
    }

    pub fn frozen_intent(&self) -> Result<Option<FrozenIntent>, String> {
        for review in &self.0 {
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

    /// The record `check` and `merge` answer from, and the only one reused.
    fn newest_for_head(&self, head: &str) -> Option<&SavedReview> {
        self.0.iter().rev().find(|r| r.saved.head_sha == head)
    }

    /// The newest review of `head`, if complete and run with `guidance`:
    /// when it ran, and its folder. Its steps need not run again.
    pub fn reusable(&self, head: &str, guidance: Option<&str>) -> Option<(String, &Path)> {
        let review = self.newest_for_head(head)?;
        (review.complete() && review.saved.guidance.as_deref() == guidance)
            .then(|| (review.saved.at.clone(), review.folder.as_path()))
    }

    fn answer(&self, url: &PrUrl, head: &str) -> Value {
        let current = self.newest_for_head(head);
        let reviews = self.0.iter().rev().map(|r| &r.saved);
        let (verdict, reasons) = match current {
            Some(r) => (r.saved.verdict, r.saved.reasons.clone()),
            None => (
                Verdict::NotApproved,
                vec![
                    json!({"code": "no_review", "message": "The latest commit has no saved review."}),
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
    let head = pr::head(&pr::gh, url)?;
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(History::load(Path::new(&home), url)?.answer(url, &head))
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
