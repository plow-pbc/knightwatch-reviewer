//! What staging derives from the PR's earlier reviews: `previous-review.md`,
//! `prior-reviews.md`, `loc-trend.md` and `reeval-status.md`, in the
//! fleet's formats (`lib/run-dir.sh`, `lib/loc-trend.sh`,
//! `lib/review-one-pr.sh`).

use crate::git;
use crate::stage::EarlierReview;
use std::path::Path;
use std::process::Command;

fn trim(s: &str) -> &str {
    s.trim_end_matches('\n')
}

/// `previous-review.md`: the latest earlier review's final review.
pub fn previous_review(earlier: &[EarlierReview]) -> String {
    earlier
        .last()
        .map(|e| trim(&e.aggregator).to_string())
        .unwrap_or_default()
}

/// `prior-reviews.md`: every earlier final review, oldest first.
pub fn prior_reviews(earlier: &[EarlierReview]) -> String {
    let mut out = String::new();
    for e in earlier {
        out.push_str(&format!(
            "\n--- review at {} ---\n{}\n",
            fleet_ts(&e.at),
            trim(&e.aggregator)
        ));
    }
    trim(&out).to_string()
}

/// The fleet labels a round by the `T<digits>Z` part of its run folder.
fn fleet_ts(rfc3339: &str) -> String {
    let digits: String = rfc3339
        .split_once('T')
        .map(|(_, t)| t.chars().filter(char::is_ascii_digit).collect())
        .unwrap_or_default();
    match digits.is_empty() {
        true => "unknown".into(),
        false => format!("T{digits}Z"),
    }
}

/// The current time as `YYYY-MM-DDTHH:MM:SSZ`, from `date` (BSD and GNU
/// both take this format).
pub fn utc_now() -> String {
    let out = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .expect("run date");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn diff_text(dir: &Path, stat: &str, range: &str) -> Option<String> {
    git::run(dir, &["diff", stat, "--no-ext-diff", "--no-color", range]).ok()
}

/// Additions and deletions of `base...sha`, or `None` when `sha` isn't in
/// the clone or the diff fails.
fn adds_dels(dir: &Path, base: &str, sha: &str) -> Option<(u64, u64)> {
    if !git::ok(dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")]) {
        return None;
    }
    let numstat = diff_text(dir, "--numstat", &format!("{base}...{sha}"))?;
    Some(numstat.lines().fold((0, 0), |(a, d), line| {
        let mut f = line.split('\t').map(|n| n.parse::<u64>().unwrap_or(0));
        (a + f.next().unwrap_or(0), d + f.next().unwrap_or(0))
    }))
}

/// `loc-trend.md` (`compute_loc_trend`): a row per earlier reviewed commit
/// plus this one, then the LOC-growth and size trigger lines.
pub fn loc_trend(dir: &Path, base: &str, head: &str, earlier: &[EarlierReview]) -> String {
    let mut rounds: Vec<(String, &str)> = earlier
        .iter()
        .map(|e| (e.at.clone(), e.sha.as_str()))
        .collect();
    rounds.push((utc_now(), head));
    let stats: Vec<Option<(u64, u64)>> = rounds
        .iter()
        .map(|(_, sha)| adds_dels(dir, base, sha))
        .collect();

    let mut out = String::from("# LOC trend\n\n");
    out.push_str(&match rounds.len() {
        1 => "(no prior rounds — first review)\n".to_string(),
        n => format!("This PR has been reviewed {n} times.\n"),
    });
    out.push_str(
        "\n| Round | Timestamp | SHA | merge-base..head | Adds |\n|---|---|---|---|---|\n",
    );
    for (i, ((ts, sha), stat)) in rounds.iter().zip(&stats).enumerate() {
        let (display, adds) = match stat {
            None => ("(sha not in local history)".to_string(), "n/a".to_string()),
            Some((0, 0)) => ("(zero diff)".to_string(), "0".to_string()),
            Some((0, d)) => (format!("(0 adds, {d} dels)"), "0".to_string()),
            Some((a, _)) => {
                let s =
                    diff_text(dir, "--shortstat", &format!("{base}...{sha}")).unwrap_or_default();
                // The fleet trims leading spaces and turns the newline into a space.
                (
                    format!("{} ", s.trim_start_matches(' ').trim_end_matches('\n')),
                    a.to_string(),
                )
            }
        };
        let short = sha.get(..7).unwrap_or(sha);
        out.push_str(&format!(
            "| {} | {ts} | {short} | {display} | {adds} |\n",
            i + 1
        ));
    }

    let first_commit = git::run(dir, &["rev-list", "--reverse", &format!("{base}..{head}")])
        .ok()
        .and_then(|s| s.lines().next().map(str::to_string));
    let open = first_commit
        .and_then(|c| adds_dels(dir, base, &c))
        .map(|(a, _)| a);
    let current = stats.last().copied().flatten().map(|(a, _)| a);
    out.push('\n');
    out.push_str(&match (rounds.len(), open, current) {
        (1, _, _) => "REEVAL-LOC-TRIGGER: not-fired (single round — no trajectory yet)\n".to_string(),
        (_, Some(open), Some(cur)) => {
            let threshold = open * 133 / 100 + 100;
            let fired = if cur > threshold { "fired" } else { "not-fired" };
            format!("REEVAL-LOC-TRIGGER: {fired} (open={open} current={cur} threshold={threshold})\n")
        }
        _ => "REEVAL-LOC-TRIGGER: insufficient-data (opening or current Adds is n/a — delta unknown)\n".to_string(),
    });
    const FILES_BAR: usize = 20;
    const ADDS_BAR: u64 = 600;
    out.push_str(&match (rounds.len(), current) {
        (1, Some(cur)) => {
            let files = diff_text(dir, "--name-only", &format!("{base}...{head}"))
                .map(|s| s.lines().filter(|l| !l.is_empty()).count())
                .unwrap_or(0);
            let fired = if files >= FILES_BAR || cur >= ADDS_BAR { "fired" } else { "not-fired" };
            format!("REEVAL-SIZE-TRIGGER: {fired} (files={files} adds={cur} bars={FILES_BAR}f/{ADDS_BAR}a)")
        }
        (1, None) => "REEVAL-SIZE-TRIGGER: insufficient-data (current Adds is n/a — size unknown)".to_string(),
        _ => "REEVAL-SIZE-TRIGGER: not-applicable (re-review — size redirect is first-review only)".to_string(),
    });
    out
}

/// Whether an earlier final review, the CLI's or one the hosted reviewer
/// posted, carries `marker` as one of its first eight lines
/// (`reeval_marker_fired`).
fn fired(earlier: &[EarlierReview], hosted: &[String], marker: &str) -> &'static str {
    let opens_with = |review: &str| {
        review
            .lines()
            .take(8)
            .any(|l| l.trim_end_matches('\r') == marker)
    };
    let any = earlier.iter().any(|e| opens_with(&e.aggregator))
        || hosted.iter().any(|post| opens_with(hosted_review(post)));
    if any { "yes" } else { "no" }
}

/// The final review in a hosted post: what follows the roster line that
/// ends the header the hosted reviewer puts above it.
fn hosted_review(post: &str) -> &str {
    post.split_once("<!-- knightwatch-bakeoff:")
        .and_then(|(_, rest)| rest.split_once('\n'))
        .map_or(post, |(_, review)| review)
}

/// `reeval-status.md`, from `loc-trend.md`'s trigger lines and the markers
/// of earlier reviews and of the hosted reviewer's `hosted` posts.
pub fn reeval_status(loc_trend: &str, earlier: &[EarlierReview], hosted: &[String]) -> String {
    let line = |prefix: &str| {
        loc_trend
            .lines()
            .find(|l| l.starts_with(prefix))
            .map(str::to_string)
            .unwrap_or_else(|| format!("{prefix} unknown (no flag emitted)"))
    };
    format!(
        "# Re-eval trigger status

This PR can be flagged for a one-time **architecture-shape re-evaluation** when its
trajectory shows scope creep / wrong shape against the inferred intent. Two
deterministic triggers; each fires its banner at most once per PR.

## This round
{}
{}

## Already fired in a prior round (durable — do NOT re-fire these)
REEVAL-LOC-FIRED: {}
REEVAL-STALL-FIRED: {}",
        line("REEVAL-LOC-TRIGGER:"),
        line("REEVAL-SIZE-TRIGGER:"),
        fired(earlier, hosted, "<!-- knightwatch-reviewer:reeval-loc -->"),
        fired(
            earlier,
            hosted,
            "<!-- knightwatch-reviewer:reeval-stall -->"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(at: &str, aggregator: &str) -> EarlierReview {
        EarlierReview {
            sha: "a".into(),
            base: None,
            approved: false,
            at: at.into(),
            aggregator: aggregator.into(),
        }
    }

    #[test]
    fn prior_reviews_are_labelled_as_the_fleet_labels_them() {
        let e = [
            review("2026-12-01T10:00:00Z", "first\n"),
            review("2026-12-02T11:30:05Z", "second"),
        ];
        assert_eq!(
            prior_reviews(&e),
            "\n--- review at T100000Z ---\nfirst\n\n--- review at T113005Z ---\nsecond"
        );
        assert_eq!(previous_review(&e), "second");
        assert_eq!(previous_review(&[]), "");
    }

    #[test]
    fn reeval_markers_count_only_in_the_first_eight_lines() {
        let deep = format!(
            "{}<!-- knightwatch-reviewer:reeval-stall -->\n",
            "x\n".repeat(8)
        );
        let e = [
            review(
                "t",
                "_intent_\n<!-- knightwatch-reviewer:reeval-loc -->\nbody",
            ),
            review("t", &deep),
        ];
        let s = reeval_status("REEVAL-LOC-TRIGGER: fired (x)\n", &e, &[]);
        assert!(s.contains("## This round\nREEVAL-LOC-TRIGGER: fired (x)\nREEVAL-SIZE-TRIGGER: unknown (no flag emitted)\n"));
        assert!(s.ends_with("REEVAL-LOC-FIRED: yes\nREEVAL-STALL-FIRED: no"));
    }

    #[test]
    fn now_is_rfc3339_utc() {
        let now = utc_now();
        let shape: String = now
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "0000-00-00T00:00:00Z", "{now}");
    }
}
