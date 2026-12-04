//! What staging derives from the PR's earlier reviews: `previous-review.md`,
//! `prior-reviews.md`, `loc-trend.md` and `reeval-status.md`, in the
//! fleet's formats (`lib/run-dir.sh`, `lib/loc-trend.sh`,
//! `lib/review-one-pr.sh`).

use crate::git;
use crate::stage::EarlierReview;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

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

/// The current time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now() -> String {
    rfc3339(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64,
    )
}

fn rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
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

/// Whether an earlier final review carries `marker` as one of its first
/// eight lines (`reeval_marker_fired`).
fn fired(earlier: &[EarlierReview], marker: &str) -> &'static str {
    let any = earlier
        .iter()
        .any(|e| e.aggregator.lines().take(8).any(|l| l == marker));
    if any { "yes" } else { "no" }
}

/// `reeval-status.md`, from `loc-trend.md`'s trigger lines and the markers
/// of earlier reviews.
pub fn reeval_status(loc_trend: &str, earlier: &[EarlierReview]) -> String {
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
        fired(earlier, "<!-- knightwatch-reviewer:reeval-loc -->"),
        fired(earlier, "<!-- knightwatch-reviewer:reeval-stall -->"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(at: &str, aggregator: &str) -> EarlierReview {
        EarlierReview {
            sha: "a".into(),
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
        let s = reeval_status("REEVAL-LOC-TRIGGER: fired (x)\n", &e);
        assert!(s.contains("## This round\nREEVAL-LOC-TRIGGER: fired (x)\nREEVAL-SIZE-TRIGGER: unknown (no flag emitted)\n"));
        assert!(s.ends_with("REEVAL-LOC-FIRED: yes\nREEVAL-STALL-FIRED: no"));
    }

    #[test]
    fn times_are_rfc3339_utc() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1772323147), "2026-02-28T23:59:07Z");
        assert_eq!(rfc3339(1709208000), "2024-02-29T12:00:00Z");
    }
}
