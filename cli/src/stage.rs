//! The review material that comes from the diff and the PR (§4.2), staged
//! into the worktree's `.codex-scratch/` under the names the prompts use.

use crate::github::{self, Gh};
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
    pub approved: bool,
    /// When it ran, `YYYY-MM-DDTHH:MM:SSZ`.
    pub at: String,
    /// The final editor's review.
    pub aggregator: String,
}

/// What this review covers, from the latest earlier review's commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    First,
    /// The head is the earlier review's commit: the full diff afresh.
    Whole {
        known: String,
    },
    /// The head descends from it with no merges since: only `known..head`.
    Incremental {
        known: String,
    },
    /// Anything else, such as a rebase: the full diff, with a note.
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
}

/// Writes the review material into `.codex-scratch/`, replacing any the PR
/// carries, and sibling copies into `.siblings/`. `earlier` is the PR's earlier reviews, oldest first; `home` is
/// the user's home. An empty diff is an error.
/// A branch review reads nothing from GitHub, and stages the owner's
/// rulings as the PR thread.
pub fn stage(
    target: &Target,
    wt: &Worktree,
    earlier: &[EarlierReview],
    home: &Path,
    gh: Gh,
) -> Result<Staged, String> {
    let dir = &wt.dir;
    let (base, head) = (&wt.base_sha, &wt.head_sha);
    let full_range = format!("{base}...{head}");
    let latest = earlier.last();
    let scope = scope(dir, latest.map(|e| e.sha.as_str()), head);
    let range = match &scope {
        Scope::Incremental { known } => format!("{known}..{head}"),
        _ => full_range.clone(),
    };
    let patch = diff(dir, &[], &range)?;
    if patch.is_empty() {
        return Err(format!(
            "there is nothing to review: the diff {range} is empty"
        ));
    }
    let changed_lines = sum_numstat(&diff(dir, &["--numstat"], &range)?);
    let commits = git::run(
        dir,
        &["log", "--pretty=format:%h %s", &format!("{base}..{head}")],
    )?;
    let touched = diff(dir, &["--no-renames", "--name-only", "-z"], &range)?;
    if let Kind::Pr { url, .. } = &target.kind {
        github::confirm_head(gh, url, head)?;
    }
    let loc_trend = rounds::loc_trend(dir, base, head, earlier);
    let listed = git::run(
        dir,
        &["cat-file", "blob", &format!("{base}:.knightwatch/siblings")],
    )
    .unwrap_or_default();
    let own = format!("{}/{}", target.owner, target.repo);
    let search_roots = siblings::copy(dir, home, &listed, &own)?;
    let skipped = under_floor(changed_lines);

    // A banner needs earlier rounds, so a first review reads no comments.
    let hosted = match (latest, &target.kind) {
        (Some(_), Kind::Pr { url, .. }) => github::hosted_posts(gh, url),
        _ => Vec::new(),
    };
    let mut files = vec![
        ("review.md", review_md(dir, base)),
        (
            "review-task.md",
            review_task(
                &scope,
                latest.is_some_and(|e| e.approved),
                &target.base_label(),
            ),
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
            match (latest, &target.kind) {
                (_, Kind::Branch(b)) => match &b.rulings {
                    Some(text) => github::rulings(&target.author, &rounds::utc_now(), text),
                    None => github::NO_CONVERSATION.to_string(),
                },
                (None, Kind::Pr { .. }) => github::FIRST_REVIEW_COMMENTS.to_string(),
                (Some(_), Kind::Pr { url, .. }) => github::pr_comments(gh, url),
            },
        ),
    ];
    if !skipped.is_empty() {
        files.push(("skipped-angles.md", skipped_angles(changed_lines, &skipped)));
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
    })
}

/// Specialists whose floor is above `changed_lines`, in run order.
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

fn scope(dir: &Path, known: Option<&str>, head: &str) -> Scope {
    let Some(known) = known else {
        return Scope::First;
    };
    let range = format!("{known}..{head}");
    let known = known.to_string();
    if known == head {
        Scope::Whole { known }
    } else if git::ok(dir, &["merge-base", "--is-ancestor", &known, head])
        && git::run(dir, &["log", "--merges", "--pretty=format:%H", &range])
            .is_ok_and(|s| s.trim().is_empty())
    {
        Scope::Incremental { known }
    } else {
        Scope::Fallback { known }
    }
}

/// The fleet's `REVIEW_TASK` wording (`lib/review-one-pr.sh`), per scope;
/// `base` as the review names it, e.g. `origin/main`.
fn review_task(scope: &Scope, approved: bool, base: &str) -> String {
    let short = |s: &str| s.get(..7).unwrap_or(s).to_string();
    match scope {
        Scope::First => "Review the diff at .codex-scratch/diff.patch against the standards in .codex-scratch/standards.md.".into(),
        Scope::Whole { .. } => "Whole-PR re-review (the head is unchanged since your previous review). Review the FULL PR diff at .codex-scratch/diff.patch against the standards in .codex-scratch/standards.md — evaluate the entire diff afresh, not just whether prior findings were addressed. Your prior review is in .codex-scratch/previous-review.md, older rounds in .codex-scratch/prior-reviews.md, and the operator thread in .codex-scratch/pr-comments.md — use them for carry-forward, argue-once, and operator-decline arbitration.".into(),
        Scope::Incremental { known } => format!(
            "Re-review: the author has pushed new commits since your previous review (at {}, approved={approved}). Your prior review is in .codex-scratch/previous-review.md. The incremental diff since that review is in .codex-scratch/diff.patch; the full PR diff is in .codex-scratch/full-diff.patch (consult it when verifying whether prior findings are addressed). Assess whether the new commits address your prior concerns, then produce an updated review.",
            short(known)
        ),
        Scope::Fallback { known } => format!(
            "Re-review (clean incremental unavailable for {} — either rebase/force-push evicted it from the branch's history, or the branch merged {base} between then and now). Your prior review is in .codex-scratch/previous-review.md. Because the incremental view is unavailable, .codex-scratch/diff.patch contains the FULL PR diff (identical to .codex-scratch/full-diff.patch) — evaluate accordingly. Assess whether the current state addresses your prior concerns, then produce an updated review.",
            short(known)
        ),
    }
}

/// Additions and deletions over `git diff --numstat` output; binary files
/// (`-`) count zero.
fn sum_numstat(numstat: &str) -> u64 {
    numstat
        .lines()
        .flat_map(|line| line.split('\t').take(2))
        .filter_map(|n| n.parse::<u64>().ok())
        .sum()
}

/// `REVIEW.md` at the base tip; the fleet's default when it is missing,
/// empty or not a file.
fn review_md(dir: &Path, base: &str) -> String {
    let text =
        git::run(dir, &["cat-file", "blob", &format!("{base}:REVIEW.md")]).unwrap_or_default();
    match trim(&text) {
        "" => trim(DEFAULT_REVIEW_MD).to_string(),
        text => text.to_string(),
    }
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
    fn a_fallback_names_the_base_as_given() {
        let known = Scope::Fallback {
            known: "abcdef1234".into(),
        };
        let task = review_task(&known, false, "origin/main");
        assert!(task.contains("merged origin/main between"), "{task}");
        assert!(!task.contains("origin/origin"), "{task}");
    }

    #[test]
    fn numstat_counts_binary_files_as_zero() {
        assert_eq!(sum_numstat("3\t1\ta.rs\n-\t-\tlogo.png\n10\t0\tb.rs\n"), 14);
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
