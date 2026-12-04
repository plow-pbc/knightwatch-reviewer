//! The guided cook's prompt and the output shared by `accept` and judging.

use crate::accept::Outcome as AcceptOutcome;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "PASSED",
            Self::Failed => "FAILED",
        }
    }
}

pub fn prompt(text: &str) -> String {
    format!(
        "Follow the guidance below in the review worktree. Report what you ran and the outcome. \
         End with `RESULT: PASSED` only if every requested command ran successfully here and every requested check passed. \
         If a requested command cannot run here, is skipped, or fails, or a requested check does not pass, \
         explain why and end with `RESULT: FAILED`.\n\n{text}"
    )
}

pub fn result(text: &str) -> Result<Outcome, &'static str> {
    match text.trim_end().lines().last() {
        Some("RESULT: PASSED") => Ok(Outcome::Passed),
        Some("RESULT: FAILED") => Ok(Outcome::Failed),
        _ => Err("the last non-empty line must be RESULT: PASSED or RESULT: FAILED"),
    }
}

/// Check the cook's output, then replace the guided section of test-results.md.
pub fn accept(scratch: &Path, text: &str) -> Result<AcceptOutcome, String> {
    let outcome = match result(text) {
        Ok(outcome) => outcome,
        Err(why) => return Ok(AcceptOutcome::Retry(why.into())),
    };
    let body = text
        .trim_end()
        .rsplit_once('\n')
        .map_or("", |(body, _)| body.trim_end());
    stage(scratch, outcome.label(), body)?;
    Ok(AcceptOutcome::Ok)
}

pub(crate) fn stage(scratch: &Path, status: &str, body: &str) -> Result<(), String> {
    let path = scratch.join("test-results.md");
    let staged =
        fs::read_to_string(&path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
    let heading = "\n## Guided tests\n";
    let (ci, _) = staged
        .split_once(heading)
        .ok_or_else(|| format!("{} is missing its Guided tests section", path.display()))?;
    let mut text = format!("{ci}{heading}\n**Outcome:** {status}\n");
    if !body.is_empty() {
        text.push_str(&format!("\n{body}\n"));
    }
    fs::write(&path, text).map_err(|e| format!("couldn't write {}: {e}", path.display()))
}
