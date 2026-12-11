//! `knightwatch accept <review-folder> <step> <attempt> [--ended]` or
//! `... <step> --gave-up` (§3.4): checks an attempt's output as
//! `lib/pipeline.py` does, then stages it. Only the
//! review kitchen's sous runs it.

use crate::complexity;
use crate::plan::{Plan, put};
use crate::{formats, guidance, prompts};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// What `accept` prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    NoCriticNeeded,
    Retry(String),
    /// The cook stopped before writing any output; why, as kitchen said.
    Ended(String),
    GaveUp,
}

impl Outcome {
    pub fn line(&self) -> String {
        match self {
            Outcome::Ok => "ok".into(),
            Outcome::NoCriticNeeded => "ok: no critic needed".into(),
            Outcome::Retry(why) => format!("retry: {}", why.replace('\n', " ")),
            Outcome::Ended(why) => format!("ended: {}", why.replace('\n', " ")),
            Outcome::GaveUp => "gave up".into(),
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Outcome::Retry(_) | Outcome::Ended(_) => 1,
            _ => 0,
        }
    }
}

/// The fleet's dead-code evidence when the search produced none.
const DEAD_CODE_FAILED: &str =
    "(dead-code pre-pass failed: gave up after two attempts — no evidence available)\n";

/// What the sous saw of a step's attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    /// Attempt N reported.
    Done(u32),
    /// Attempt N's cook stopped without reporting; kitchen's reason is in
    /// `out/<step>-a<N>.ended.txt`.
    Ended(u32),
    GaveUp,
}

pub fn accept(folder: &Path, step: &str, report: Report) -> Result<Outcome, String> {
    let plan = Plan::read(folder)?;
    if !plan.steps().iter().any(|s| s == step) {
        return Err(format!("{step:?} is not a step of this review's plan"));
    }
    let scratch = plan.scratch();
    let (n, ended) = match report {
        Report::Done(n) => (n, false),
        Report::Ended(n) => (n, true),
        Report::GaveUp => {
            match step {
                "dead-code-search" => put(&scratch.join("dead-code.md"), DEAD_CODE_FAILED)?,
                "guidance" => {
                    guidance::stage(&scratch, "incomplete", "The guidance cook gave up.")?
                }
                // An uncritiqued specialist must not reach the aggregator as a
                // finished angle.
                s if s.starts_with("critic-") => {
                    let _ = fs::remove_file(specialist_file(&scratch, &s["critic-".len()..]));
                }
                _ => {}
            }
            log(folder, step, None, &Outcome::GaveUp)?;
            return Ok(Outcome::GaveUp);
        }
    };
    let out = folder.join("out");
    let path = out.join(format!("{step}-a{n}.md"));
    let outcome = if path.is_file() {
        crate::models::record(folder, &plan, step, n)?;
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        let outcome = check_and_stage(&plan, folder, step, &text)?;
        if !matches!(outcome, Outcome::Retry(_)) {
            put(&folder.join("accepted").join(format!("{step}.md")), &text)?;
        }
        outcome
    } else if ended {
        let why =
            fs::read_to_string(out.join(format!("{step}-a{n}.ended.txt"))).unwrap_or_default();
        let why = Some(why.trim()).filter(|w| !w.is_empty());
        Outcome::Ended(why.unwrap_or("kitchen gave no reason").into())
    } else {
        Outcome::Retry(format!("no output file for {step} in out/"))
    };
    log(folder, step, Some(n), &outcome)?;
    Ok(outcome)
}

/// Rejected output is `Retry`; `Err` is a file that couldn't be read or
/// written.
fn check_and_stage(plan: &Plan, folder: &Path, step: &str, text: &str) -> Result<Outcome, String> {
    let scratch = plan.scratch();
    match step {
        "intent" => {
            let intent = match formats::parse_intent(text) {
                Ok(i) => i,
                Err(why) => return Ok(Outcome::Retry(why)),
            };
            if plan.frozen_intent.is_some() {
                return Ok(Outcome::Ok);
            }
            put(
                &scratch.join("inferred-intent.md"),
                &format!("{}\n", intent.line),
            )?;
            let budget = complexity::assess(
                &plan.pr_body,
                plan.net_lines,
                intent.estimate,
                &intent.sketch,
            );
            complexity::stage(folder, &scratch, &budget)?;
        }
        "dead-code-search" | "momentum" => {
            if text.trim().is_empty() {
                return Ok(Outcome::Retry("the output is empty".into()));
            }
            let name = if step == "momentum" {
                "momentum.md"
            } else {
                "dead-code.md"
            };
            put(&scratch.join(name), text)?;
        }
        "guidance" => return guidance::accept(&scratch, text),
        "aggregator" => {
            if let Err(why) = formats::parse_aggregator(text) {
                return Ok(Outcome::Retry(why));
            }
        }
        s if prompts::is_specialist(s) => {
            if let Err(why) = formats::check_specialist(text) {
                return Ok(Outcome::Retry(why));
            }
            if formats::probe_ids(text).is_empty() {
                put(&specialist_file(&scratch, s), &formats::layer(text, None))?;
                return Ok(Outcome::NoCriticNeeded);
            }
            // The critic reads the specialist's output here.
            put(&specialist_file(&scratch, s), text)?;
        }
        s => {
            let angle = &s["critic-".len()..];
            let path = folder.join("accepted").join(format!("{angle}.md"));
            let spec = fs::read_to_string(&path).map_err(|_| {
                format!("the {angle} specialist has no accepted output to criticize")
            })?;
            if let Err(why) = formats::check_critic(&spec, text) {
                return Ok(Outcome::Retry(why));
            }
            put(
                &specialist_file(&scratch, angle),
                &formats::layer(&spec, Some(text)),
            )?;
        }
    }
    Ok(Outcome::Ok)
}

fn specialist_file(scratch: &Path, angle: &str) -> PathBuf {
    scratch.join("specialists").join(format!("{angle}.md"))
}

/// Each step whose last attempt before any giving up ended without running,
/// with kitchen's reason.
pub fn ended(folder: &Path) -> BTreeMap<String, String> {
    let log = fs::read_to_string(folder.join("accept.log")).unwrap_or_default();
    let mut ended = BTreeMap::new();
    for line in log.lines() {
        // `<time> <step> <attempt> <outcome>`
        let mut parts = line.splitn(4, ' ').skip(1);
        let (Some(step), Some(outcome)) = (parts.next(), parts.nth(1)) else {
            continue;
        };
        match outcome.strip_prefix("ended: ") {
            Some(why) => ended.insert(step.to_string(), why.to_string()),
            None if outcome == "gave up" => None,
            None => ended.remove(step),
        };
    }
    ended
}

fn log(folder: &Path, step: &str, attempt: Option<u32>, outcome: &Outcome) -> Result<(), String> {
    let path = folder.join("accept.log");
    let attempt = attempt.map_or("-".into(), |n| format!("a{n}"));
    let line = format!(
        "{} {step} {attempt} {}\n",
        crate::rounds::utc_now(),
        outcome.line()
    );
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(line.as_bytes()))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))
}
