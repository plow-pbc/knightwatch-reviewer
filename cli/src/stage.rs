//! The review material that comes from the diff and the PR (§4.2), staged
//! into the worktree's `.codex-scratch/` under the names the prompts use.

use crate::github::{self, Gh};
use crate::size::{self, Size};
use crate::target::{Kind, Target};
use crate::worktree::Worktree;
use crate::{git, prompts, rounds, siblings};
use std::fs;
use std::path::Path;

pub const SCRATCH: &str = ".codex-scratch";

/// The REVIEW.md for a repo without one, shared with the fleet.
pub const DEFAULT_REVIEW_MD: &str = include_str!("../../prompts/default-review.md");

/// `test-results.md` until a guided run, if planned, replaces it.
pub const NO_TEST_RUN: &str = "**Result:** not run (no guidance was given, so no code ran)\n";

/// A plain patch, whatever diff tool the user configured.
const DIFF_FLAGS: [&str; 2] = ["--no-ext-diff", "--no-color"];

/// An earlier review of the PR with a final review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierReview {
    pub sha: String,
    /// The PR's base branch then; none for a review saved before it was kept.
    pub base: Option<String>,
    pub approved: bool,
    /// A specialist was skipped, so its angle never saw this review's commits.
    pub partial: bool,
    /// When it ran, `YYYY-MM-DDTHH:MM:SSZ`.
    pub at: String,
    /// The final editor's review.
    pub aggregator: String,
}

/// What this review covers, from the latest earlier review's commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    First,
    /// The full diff afresh: the default re-review, as the fleet's
    /// `/<prefix>-review`.
    Whole,
    /// Changes only, as `/<prefix>-update-review`: the head descends from it
    /// with no merges since, so only `known..head`.
    Incremental {
        known: String,
    },
    /// Changes only, but anything else, such as a rebase: the full diff,
    /// with a note.
    Fallback {
        known: String,
    },
}

#[derive(Debug)]
pub struct Staged {
    pub scope: Scope,
    /// Additions plus deletions in `diff.patch`.
    pub changed_lines: u64,
    /// Specialists under their floor, which don't run.
    pub skipped: Vec<&'static str>,
    /// The whole PR's size, whatever the scope.
    pub size: Size,
}

/// Writes the review material into `.codex-scratch/`, replacing any the PR
/// carries, and sibling copies into `.siblings/`. `earlier` is the PR's earlier reviews, oldest first; `home` is
/// the user's home. An empty diff is an error. A branch review reads
/// nothing from GitHub. A re-review covers only what changed since the
/// latest earlier review when that range is clean, or the whole PR if
/// `whole_pr`.
pub fn stage(
    target: &Target,
    wt: &Worktree,
    earlier: &[EarlierReview],
    whole_pr: bool,
    home: &Path,
    gh: Gh,
) -> Result<Staged, String> {
    let dir = &wt.dir;
    let (base, head) = (&wt.base_sha, &wt.head_sha);
    let full_range = format!("{base}...{head}");
    let latest = earlier.last();
    let mut scope = scope(dir, latest, target.base(), head, whole_pr);
    let mut range = match &scope {
        Scope::Incremental { known } => format!("{known}..{head}"),
        _ => full_range.clone(),
    };
    let mut patch = diff(dir, &[], &range)?;
    // An empty increment, such as an empty commit or a change and its
    // revert, still leaves the PR's own diff to review.
    if let (true, Scope::Incremental { known }) = (patch.is_empty(), &scope) {
        scope = Scope::Fallback {
            known: known.clone(),
        };
        range = full_range.clone();
        patch = diff(dir, &[], &range)?;
    }
    if patch.is_empty() {
        return Err(format!(
            "there is nothing to review: the diff {range} is empty"
        ));
    }
    // Floors read the whole PR, never a re-review's increment: a PR grown by
    // small pushes still reaches every angle it has outgrown.
    let size = size::measure(dir, &full_range)?;
    let changed_lines = match scope {
        Scope::Incremental { .. } => size::measure(dir, &range)?.changed_lines(),
        _ => size.changed_lines(),
    };
    let commits = git::run(
        dir,
        &["log", "--pretty=format:%h %s", &format!("{base}..{head}")],
    )?;
    let touched = diff(dir, &["--no-renames", "--name-only", "-z"], &range)?;
    // The repo's policy and sibling list are the default branch's, never
    // a branch review's own base's.
    let policy = match &target.kind {
        Kind::Pr { .. } => Some(base.as_str()),
        Kind::Branch(b) => b.policy_sha.as_deref(),
    };
    let pr = target.pr_url();
    github::confirm_head(gh, target)?;
    let loc_trend = rounds::loc_trend(dir, base, head, earlier);
    let listed = at_policy(dir, policy, ".knightwatch/siblings");
    let own = format!("{}/{}", target.owner, target.repo);
    let search_roots = siblings::copy(dir, home, &listed, &own)?;
    let pr_lines = size.changed_lines();
    let skipped = under_floor(pr_lines);

    // A banner needs earlier rounds, so a first review reads no comments.
    let hosted = match (latest, pr) {
        (Some(_), Some(url)) => github::hosted_posts(gh, url),
        _ => Vec::new(),
    };
    let mut files = vec![
        ("review.md", review_md(dir, policy)),
        (
            "review-task.md",
            review_task(&scope, latest.is_some_and(|e| e.approved)),
        ),
        ("commits.md", trim(&commits).to_string()),
        ("file-history.md", file_history(dir, head, &touched)),
        ("author-intent.md", author_intent(target)),
        (
            "standards.md",
            standards(&home.join(".knightwatch/standards")),
        ),
        (
            "probe-schema.md",
            trim(prompts::file("probe-schema.md").unwrap()).to_string(),
        ),
        ("dead-code-static.md", String::new()),
        ("test-results.md", NO_TEST_RUN.to_string()),
        ("search-roots.md", search_roots),
        (
            "prior-art.md",
            siblings::prior_art(&patch, dir, &own, target.visibility == "public"),
        ),
        ("previous-review.md", rounds::previous_review(earlier)),
        (
            "reeval-status.md",
            rounds::reeval_status(&loc_trend, earlier, &hosted),
        ),
        ("loc-trend.md", loc_trend),
        (
            "pr-comments.md",
            match (latest, pr) {
                (_, None) => github::NO_CONVERSATION.to_string(),
                (None, Some(_)) => github::FIRST_REVIEW_COMMENTS.to_string(),
                (Some(_), Some(url)) => github::pr_comments(gh, url),
            },
        ),
    ];
    if !skipped.is_empty() {
        files.push(("skipped-angles.md", skipped_angles(pr_lines, &skipped)));
    }
    if latest.is_some() {
        files.push(("prior-reviews.md", rounds::prior_reviews(earlier)));
        let full = match scope {
            Scope::Incremental { .. } => diff(dir, &[], &full_range)?,
            _ => patch.clone(),
        };
        files.push(("full-diff.patch", full));
    }
    files.push(("diff.patch", patch));

    let scratch = dir.join(SCRATCH);
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir(&scratch).map_err(|e| format!("couldn't create {}: {e}", scratch.display()))?;
    for (name, text) in files {
        let path = scratch.join(name);
        fs::write(&path, text).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    }
    Ok(Staged {
        scope,
        changed_lines,
        skipped,
        size,
    })
}

/// Specialists whose floor is above the PR's `changed_lines`, in run order.
pub fn under_floor(changed_lines: u64) -> Vec<&'static str> {
    prompts::specialists()
        .iter()
        .filter(|(_, floor)| changed_lines < *floor)
        .map(|(s, _)| s.as_str())
        .collect()
}

/// `skipped-angles.md` (`_skipped_angles_doc`): each skipped specialist's
/// own prompt, for the final editor to screen the diff with.
fn skipped_angles(changed_lines: u64, skipped: &[&str]) -> String {
    let mut out = format!(
        "# Skipped angles\n\nThis diff is {changed_lines} changed lines. Screen the skipped specialist prompts below.\n\n"
    );
    for angle in skipped {
        let body = prompts::file(&format!("specialists/{angle}.md")).unwrap();
        let body = prompts::strip_leading_comment(body).trim();
        out.push_str(&format!("## {angle}\n\n{body}\n\n"));
    }
    out
}

/// The fleet stages command output through `$(…)`, which drops trailing
/// newlines.
fn trim(s: &str) -> &str {
    s.trim_end_matches('\n')
}

fn diff(dir: &Path, extra: &[&str], range: &str) -> Result<String, String> {
    let mut args = vec!["diff"];
    args.extend(extra);
    args.extend(DIFF_FLAGS);
    args.push(range);
    git::run(dir, &args).map(|s| trim(&s).to_string())
}

/// From the latest earlier review's commit and base branch. Unless
/// `whole_pr`, a re-review covers `known..head`, but only from the same
/// base: a new base can change what the PR adds outside that range.
fn scope(
    dir: &Path,
    latest: Option<&EarlierReview>,
    base: Option<&str>,
    head: &str,
    whole_pr: bool,
) -> Scope {
    let Some(previous) = latest else {
        return Scope::First;
    };
    let known = previous.sha.as_str();
    if known == head || whole_pr {
        return Scope::Whole;
    }
    let range = format!("{known}..{head}");
    let known = known.to_string();
    if previous.base.as_deref() == base
        && !previous.partial
        && git::ok(dir, &["merge-base", "--is-ancestor", &known, head])
        && git::run(dir, &["log", "--merges", "--pretty=format:%H", &range])
            .is_ok_and(|s| s.trim().is_empty())
    {
        Scope::Incremental { known }
    } else {
        Scope::Fallback { known }
    }
}

/// The fleet's `REVIEW_TASK` wording (`lib/review-one-pr.sh`), per scope.
fn review_task(scope: &Scope, approved: bool) -> String {
    let short = |s: &str| s.get(..7).unwrap_or(s).to_string();
    match scope {
        Scope::First => "Review the diff at .codex-scratch/diff.patch against the standards in .codex-scratch/standards.md.".into(),
        Scope::Whole => "Whole-PR re-review. Review the FULL PR diff at .codex-scratch/diff.patch against the standards in .codex-scratch/standards.md — evaluate the entire diff afresh, not just whether prior findings were addressed. Your prior review is in .codex-scratch/previous-review.md, older rounds in .codex-scratch/prior-reviews.md, and the operator thread in .codex-scratch/pr-comments.md — use them for carry-forward, argue-once, and operator-decline arbitration.".into(),
        Scope::Incremental { known } => format!(
            "Re-review: the author has pushed new commits since your previous review (at {}, approved={approved}). Your prior review is in .codex-scratch/previous-review.md. The incremental diff since that review is in .codex-scratch/diff.patch; the full PR diff is in .codex-scratch/full-diff.patch (consult it when verifying whether prior findings are addressed). Assess whether the new commits address your prior concerns, then produce an updated review.",
            short(known)
        ),
        Scope::Fallback { known } => format!(
            "Re-review (clean incremental unavailable for {}). Your prior review is in .codex-scratch/previous-review.md. Because the incremental view is unavailable, .codex-scratch/diff.patch contains the FULL PR diff (identical to .codex-scratch/full-diff.patch) — evaluate accordingly. Assess whether the current state addresses your prior concerns, then produce an updated review.",
            short(known)
        ),
    }
}

/// `REVIEW.md` at the `policy` commit; the fleet's default when there is
/// none, or it is missing, empty or not a file.
fn review_md(dir: &Path, policy: Option<&str>) -> String {
    match trim(&at_policy(dir, policy, "REVIEW.md")) {
        "" => trim(DEFAULT_REVIEW_MD).to_string(),
        text => text.to_string(),
    }
}

/// The file at `path` in the `policy` commit; empty if there is none.
fn at_policy(dir: &Path, policy: Option<&str>, path: &str) -> String {
    let blob = |p| git::run(dir, &["cat-file", "blob", &format!("{p}:{path}")]).ok();
    policy.and_then(blob).unwrap_or_default()
}

/// `file-history.md`: the last five commits of each touched file (`git diff
/// --name-only -z` output), in name order, at most 30 files.
fn file_history(dir: &Path, head: &str, touched: &str) -> String {
    let mut files: Vec<&str> = touched.split('\0').filter(|p| !p.is_empty()).collect();
    files.sort();
    let mut out = String::new();
    for f in files.iter().take(30) {
        let pathspec = format!(":(literal){f}");
        let log = git::run(dir, &["log", "--oneline", "-n", "5", head, "--", &pathspec])
            .unwrap_or_default();
        let log = match trim(&log) {
            "" => "(no history)",
            log => log,
        };
        out.push_str(&format!("### {f}\n{log}\n\n"));
    }
    if out.is_empty() {
        "(no touched files)".into()
    } else {
        out
    }
}

/// `author-intent.md` (`build_author_intent` in `lib/scratch.sh`): the title
/// with control characters blanked, the description, and up to five linked
/// issues as bare `owner/repo#N`.
fn author_intent(target: &Target) -> String {
    let title: String = target
        .title
        .chars()
        .map(|c| if c.is_ascii_control() { ' ' } else { c })
        .collect();
    let mut out = format!(
        "## PR Title\n{title}\n\n## PR Description (author's own explanation)\n\n{}\n",
        trim(&target.body)
    );
    let linked = match &target.kind {
        Kind::Pr { linked_issues, .. } => linked_issues.as_slice(),
        Kind::Branch(_) => &[],
    };
    if !linked.is_empty() {
        let issues: Vec<String> = linked.iter().take(5).map(|i| format!("- {i}")).collect();
        out.push_str(&format!(
            "\n## Linked issues (this PR closes)\n\n{}\n",
            issues.join("\n")
        ));
    }
    trim(&out).to_string()
}

/// `standards.md`: every `*.md` in `dir`, in name order, joined.
fn standards(dir: &Path) -> String {
    let mut files: Vec<_> = fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.retain(|f| f.extension().is_some_and(|e| e == "md"));
    files.sort();
    let texts: Vec<String> = files
        .iter()
        .filter_map(|f| fs::read_to_string(f).ok())
        .collect();
    trim(&texts.join("\n\n")).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pr::PrUrl;

    #[test]
    fn author_intent_has_title_body_and_issues() {
        let url = PrUrl::parse("https://github.com/o/r/pull/1").unwrap();
        let mut pr = Target {
            owner: "o".into(),
            repo: "r".into(),
            title: "Fix\tthe\nthing".into(),
            body: "Because.\n".into(),
            author: "a".into(),
            head_sha: "h".into(),
            visibility: "public".into(),
            kind: Kind::Pr {
                remote: url.git_url(),
                url,
                base_branch: "main".into(),
                linked_issues: vec!["o/r#3".into()],
            },
        };
        assert_eq!(
            author_intent(&pr),
            "## PR Title\nFix the thing\n\n## PR Description (author's own explanation)\n\nBecause.\n\n## Linked issues (this PR closes)\n\n- o/r#3"
        );
        if let Kind::Pr { linked_issues, .. } = &mut pr.kind {
            linked_issues.clear();
        }
        assert!(author_intent(&pr).ends_with("explanation)\n\nBecause."));
    }

    #[test]
    fn specialists_under_their_floor_are_skipped() {
        assert_eq!(
            under_floor(0),
            [
                "security",
                "data-integrity",
                "architecture-refined",
                "tests",
                "consumers"
            ]
        );
        assert_eq!(under_floor(50), ["consumers"]);
        assert!(under_floor(200).is_empty());
    }

    #[test]
    fn skipped_angles_are_the_fleets() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        let script = "import sys; sys.path.insert(0, sys.argv[1] + '/lib'); import pipeline; from pathlib import Path; \
                      sys.stdout.write(pipeline._skipped_angles_doc(Path(sys.argv[1]) / 'prompts', 12, sys.argv[2:]))";
        let skipped = under_floor(12);
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", script, root])
            .args(&skipped)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            skipped_angles(12, &skipped)
        );
    }

    #[test]
    fn standards_join_md_files_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(standards(&dir.path().join("none")), "");
        fs::write(dir.path().join("b.md"), "B\n").unwrap();
        fs::write(dir.path().join("a.md"), "A\n").unwrap();
        fs::write(dir.path().join("c.txt"), "C\n").unwrap();
        assert_eq!(standards(dir.path()), "A\n\n\nB");
    }
}
