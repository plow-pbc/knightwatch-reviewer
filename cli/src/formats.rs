//! The output formats a review checks, as `lib/pipeline.py` checks them:
//! intent's three lines, specialists' probe blocks, critics' answers and the
//! aggregator's verdict line. Headers inside fenced code are data, not
//! structure.

use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

static FENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?ms)^```[^\n]*\n.*?^```[ \t]*$").unwrap());
static PROBE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^### Probe (\d+)\b").unwrap());
static PROBE_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^### Probe ").unwrap());
static NO_PROBES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^No probes\.$").unwrap());
static CRITIC_H2: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^## Critic counter-arguments\s*$").unwrap());
static ESTIMATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Minimal fix estimate: ((?:\+-|[+-]?)\d+) net LOC$").unwrap());

const MAX_SKETCH: usize = 500;

/// Fenced blocks replaced by `\0FENCE<i>\0`, and the blocks.
fn protect(text: &str) -> (String, Vec<String>) {
    let mut fences = Vec::new();
    let out = FENCE.replace_all(text, |c: &regex::Captures| {
        fences.push(c[0].to_string());
        format!("\0FENCE{}\0", fences.len() - 1)
    });
    (out.into_owned(), fences)
}

fn restore(mut text: String, fences: &[String]) -> String {
    for (i, f) in fences.iter().enumerate() {
        text = text.replace(&format!("\0FENCE{i}\0"), f);
    }
    text
}

fn duplicates(ids: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut dupes: Vec<String> = ids.iter().filter(|i| !seen.insert(*i)).cloned().collect();
    dupes.dedup();
    dupes
}

/// The probe IDs a specialist raised.
pub fn probe_ids(text: &str) -> Vec<String> {
    blocks(&protect(text).0)
        .1
        .into_iter()
        .filter_map(|(id, _)| id)
        .collect()
}

/// `(id, block)` for each `### Probe ` block of protected text, after the
/// text before the first.
fn blocks(protected: &str) -> (&str, Vec<(Option<String>, &str)>) {
    let starts: Vec<usize> = PROBE_START
        .find_iter(protected)
        .map(|m| m.start())
        .collect();
    let head = &protected[..starts.first().copied().unwrap_or(protected.len())];
    let blocks = starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let block = &protected[s..starts.get(i + 1).copied().unwrap_or(protected.len())];
            (PROBE.captures(block).map(|c| c[1].to_string()), block)
        })
        .collect();
    (head, blocks)
}

pub fn check_specialist(text: &str) -> Result<(), String> {
    let p = protect(text).0;
    let (_, blocks) = blocks(&p);
    if blocks.is_empty() && !NO_PROBES.is_match(&p) {
        return Err("the output has neither '### Probe N' blocks nor the 'No probes.' line".into());
    }
    let ids: Vec<_> = blocks.iter().filter_map(|(id, _)| id.clone()).collect();
    check_specialist_ids(&ids)?;
    let unfinished = |(id, block): &(Option<String>, &str)| {
        id.is_none() || block.lines().skip(1).all(|line| line.trim().is_empty())
    };
    // A bare '### Probe' line starts no block, but is a probe cut short.
    if blocks.iter().any(unfinished) || p.lines().any(|l| l.trim_end() == "### Probe") {
        return Err("a probe is unfinished: each needs '### Probe N' and a body".into());
    }
    Ok(())
}

fn check_specialist_ids(ids: &[String]) -> Result<(), String> {
    let dupes = duplicates(ids);
    if !dupes.is_empty() {
        return Err(format!(
            "duplicate probe IDs {dupes:?}: each probe needs a unique '### Probe N' header"
        ));
    }
    Ok(())
}

/// The critic answers each of the specialist's probes once, with Answer and
/// Evidence. Answers to probes never raised are allowed, and dropped by
/// `layer`.
pub fn check_critic(specialist: &str, critic: &str) -> Result<(), String> {
    let spec_ids = probe_ids(specialist);
    check_specialist_ids(&spec_ids)?;
    let spec_ids: BTreeSet<String> = spec_ids.into_iter().collect();
    let crit = protect(critic).0;
    if spec_ids.is_empty() {
        return match crit.trim() {
            "No probes." => Ok(()),
            _ => Err(
                "the specialist raised no probes, so the answer must be the bare 'No probes.' line"
                    .into(),
            ),
        };
    }
    let (_, blocks) = blocks(&crit);
    let answered: Vec<String> = blocks
        .iter()
        .filter_map(|(id, _)| id.clone())
        .filter(|id| spec_ids.contains(id))
        .collect();
    let dupes = duplicates(&answered);
    if !dupes.is_empty() {
        return Err(format!("probes {dupes:?} are answered more than once"));
    }
    for id in &spec_ids {
        let Some((_, block)) = blocks.iter().find(|(b, _)| b.as_ref() == Some(id)) else {
            return Err(format!("probe {id} has no answer"));
        };
        for field in ["**Answer:**", "**Evidence:**"] {
            if !block.contains(field) {
                return Err(format!("the answer to probe {id} has no {field} field"));
            }
        }
    }
    Ok(())
}

/// `specialists/<angle>.md`: the specialist's output, `---`, then the
/// critic heading and the critic's answers without those to probes never
/// raised, or `No probes.` when there was nothing to answer.
pub fn layer(specialist: &str, critic: Option<&str>) -> String {
    let spec_ids: BTreeSet<String> = probe_ids(specialist).into_iter().collect();
    let critic = match critic {
        Some(c) if !spec_ids.is_empty() => {
            let (p, fences) = protect(c);
            let p = CRITIC_H2.replace_all(&p, "");
            let (head, blocks) = blocks(&p);
            let kept: String = blocks
                .iter()
                .filter(|(id, _)| id.as_ref().is_none_or(|i| spec_ids.contains(i)))
                .map(|(_, b)| *b)
                .collect();
            let body = restore(format!("{head}{kept}"), &fences);
            format!(
                "## Critic counter-arguments\n\n{}",
                body.trim_start_matches('\n')
            )
        }
        _ => "No probes.".to_string(),
    };
    format!("{specialist}\n\n---\n\n{critic}")
}

/// Intent's validated block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentBlock {
    /// `Inferred intent: …`, staged as `inferred-intent.md`.
    pub line: String,
    /// The smallest change's net LOC, for the complexity budget.
    pub estimate: i64,
    pub sketch: String,
}

pub fn parse_intent(text: &str) -> Result<IntentBlock, String> {
    let lines: Vec<&str> = text.lines().collect();
    let with = |p: &str| {
        lines
            .iter()
            .filter(|l| l.starts_with(p))
            .copied()
            .collect::<Vec<_>>()
    };
    let line = with("Inferred intent: ")
        .first()
        .ok_or("the 'Inferred intent: ' line is missing")?
        .to_string();
    let (estimates, sketches) = (with("Minimal fix estimate: "), with("Smaller fix sketch: "));
    let ([estimate], [sketch]) = (&estimates[..], &sketches[..]) else {
        return Err("there must be exactly one 'Minimal fix estimate: ' line and one 'Smaller fix sketch: ' line".into());
    };
    let estimate = ESTIMATE
        .captures(estimate)
        .and_then(|c| c[1].trim_start_matches('+').parse::<i64>().ok());
    let sketch = sketch["Smaller fix sketch: ".len()..].trim();
    match estimate {
        Some(estimate) if !sketch.is_empty() => Ok(IntentBlock {
            line,
            estimate,
            sketch: sketch.chars().take(MAX_SKETCH).collect(),
        }),
        _ => Err("the minimal-fix estimate is malformed or the sketch is empty".into()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AggregatorVerdict {
    Approve { pending: Vec<String> },
    Comment,
}

/// A body, then a last non-empty line of exactly `VERDICT: APPROVE`,
/// `VERDICT: APPROVE — pending: <items>` or `VERDICT: COMMENT`.
pub fn parse_aggregator(text: &str) -> Result<AggregatorVerdict, String> {
    let mut lines = text.lines().map(str::trim_end).filter(|l| !l.is_empty());
    let last = lines.next_back().unwrap_or_default();
    if lines.next().is_none() {
        return Err("the review needs a body before its VERDICT line".into());
    }
    match last {
        "VERDICT: APPROVE" => return Ok(AggregatorVerdict::Approve { pending: vec![] }),
        "VERDICT: COMMENT" => return Ok(AggregatorVerdict::Comment),
        _ => {}
    }
    let pending: Vec<String> = last
        .strip_prefix("VERDICT: APPROVE — pending: ")
        .map(|items| {
            items
                .split(',')
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if pending.is_empty() {
        return Err("the last line must be 'VERDICT: APPROVE', 'VERDICT: APPROVE — pending: <items>' or 'VERDICT: COMMENT'".into());
    }
    Ok(AggregatorVerdict::Approve { pending })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROBE: &str = "### Probe 1\nsomething\n";
    const ANSWER: &str =
        "## Critic counter-arguments\n\n### Probe 1\n**Answer:** a\n**Evidence:** e\n";

    #[test]
    fn intent_needs_its_three_lines() {
        let ok = "Inferred intent: It appears x.\nMinimal fix estimate: +-12 net LOC\nSmaller fix sketch: do less.\n";
        assert_eq!(
            parse_intent(ok).unwrap(),
            IntentBlock {
                line: "Inferred intent: It appears x.".into(),
                estimate: -12,
                sketch: "do less.".into()
            }
        );
        let plus = ok.replace("+-12", "+40");
        assert_eq!(parse_intent(&plus).unwrap().estimate, 40);
        for bad in [
            ok.replace("Inferred intent: ", "Intent: "),
            ok.replace("Minimal fix estimate: +-12 net LOC\n", ""),
            ok.replace("+-12 net LOC", "about 12 net LOC"),
            ok.replace("do less.", " "),
            format!("{ok}Smaller fix sketch: again\n"),
        ] {
            assert!(parse_intent(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn specialist_output_is_unique_probes_or_no_probes() {
        assert!(check_specialist("## Surveyed\n- x\n\nNo probes.\n").is_ok());
        assert!(check_specialist(&format!("{PROBE}### Probe 2\ny\n")).is_ok());
        assert!(
            check_specialist(&format!("{PROBE}{PROBE}"))
                .unwrap_err()
                .contains("duplicate")
        );
        assert!(check_specialist("nothing here").is_err());
        // An unfinished probe is no probe, and no 'No probes.' either.
        let more = format!("{PROBE}### Probe 2\n \n");
        let bare = format!("{PROBE}### Probe\r\n### Probe");
        for draft in ["### Probe ", "### Probe x\nbody\n", &more, &bare] {
            assert!(check_specialist(draft).is_err(), "{draft}");
        }
        // A header inside a fence is data.
        assert!(check_specialist("```\n### Probe 1\n```\n").is_err());
        assert!(check_specialist(&format!("{PROBE}```md\n### Probe 1\n```\n")).is_ok());
    }

    #[test]
    fn critic_answers_each_probe_once_with_answer_and_evidence() {
        assert!(check_critic(PROBE, ANSWER).is_ok());
        assert!(check_critic("No probes.", "No probes.\n").is_ok());
        assert!(check_critic("No probes.", ANSWER).is_err());
        // The heading is layer's to write, so a critic may leave it out.
        let headless = ANSWER.replace("## Critic counter-arguments\n\n", "");
        assert!(check_critic(PROBE, &headless).is_ok());
        assert_eq!(
            layer(PROBE, Some(&headless)),
            format!("{PROBE}\n\n---\n\n{ANSWER}")
        );
        assert!(
            check_critic(PROBE, &ANSWER.replace("**Evidence:** e", ""))
                .unwrap_err()
                .contains("Evidence")
        );
        assert!(
            check_critic(PROBE, &ANSWER.replace("**Answer:** a", ""))
                .unwrap_err()
                .contains("Answer")
        );
        assert!(
            check_critic(&format!("{PROBE}### Probe 2\n"), ANSWER)
                .unwrap_err()
                .contains("probe 2")
        );
        let twice = format!("{ANSWER}### Probe 1\n**Answer:** b\n**Evidence:** f\n");
        assert!(
            check_critic(PROBE, &twice)
                .unwrap_err()
                .contains("more than once")
        );
        // Answers to probes never raised are fine, and dropped when layered.
        let extra = format!("{ANSWER}### Probe 9\n**Answer:** stale\n**Evidence:** old\n");
        assert!(check_critic(PROBE, &extra).is_ok());
        assert_eq!(
            layer(PROBE, Some(&extra)),
            format!("{PROBE}\n\n---\n\n{ANSWER}")
        );
        // A bare '### Probe' line inside an answer is the answer's text.
        let bare = ANSWER.replace("**Evidence:**", "### Probe\n**Evidence:**");
        assert!(check_critic(PROBE, &bare).is_ok());
        let tail = format!("{extra}### Probe\nstale\n");
        assert_eq!(layer(PROBE, Some(&tail)), layer(PROBE, Some(&extra)));
        // A probe header in a fenced sketch neither ends a block nor counts.
        let fenced = format!("{ANSWER}```\n### Probe 9\n```\n");
        assert_eq!(
            layer(PROBE, Some(&fenced)),
            format!("{PROBE}\n\n---\n\n{fenced}")
        );
    }

    #[test]
    fn a_specialist_with_no_probes_layers_as_no_probes() {
        let spec = "## Surveyed\n- a\n\nNo probes.";
        assert_eq!(layer(spec, None), format!("{spec}\n\n---\n\nNo probes."));
    }

    #[test]
    fn the_three_verdict_lines() {
        assert_eq!(
            parse_aggregator("body\n\nVERDICT: APPROVE\n").unwrap(),
            AggregatorVerdict::Approve { pending: vec![] }
        );
        assert_eq!(
            parse_aggregator("body\nVERDICT: COMMENT\n\n").unwrap(),
            AggregatorVerdict::Comment
        );
        assert_eq!(
            parse_aggregator("body\nVERDICT: APPROVE — pending: docs, a test ,\n").unwrap(),
            AggregatorVerdict::Approve {
                pending: vec!["docs".into(), "a test".into()]
            }
        );
        for bad in [
            "VERDICT: APPROVE\n",
            "body\nVERDICT: APPROVE — pending: \n",
            "body\nVERDICT: approve\n",
            "body\nVERDICT: APPROVE\ntrailing\n",
            "",
        ] {
            assert!(parse_aggregator(bad).is_err(), "{bad:?}");
        }
    }
}
