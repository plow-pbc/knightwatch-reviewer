//! git, run as the user runs it.

use crate::child;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn output(dir: &Path, args: &[&str]) -> Result<Output, String> {
    child::output(
        Command::new("git")
            .current_dir(dir)
            .args(args)
            // A fetch that needs a password fails instead of waiting for one.
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null()),
    )?
    .map_err(|e| format!("couldn't run git in {}: {e}", dir.display()))
}

/// stdout of a git command that must succeed.
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    bytes(dir, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// stdout of a git command that must succeed, as bytes.
pub fn bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = output(dir, args)?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// The commit `rev` names, as a full SHA.
pub fn commit(dir: &Path, rev: &str) -> Result<String, String> {
    let spec = format!("{rev}^{{commit}}");
    run(dir, &["rev-parse", "--verify", "--quiet", &spec])
        .map(|s| s.trim().to_string())
        .map_err(|_| format!("{rev} is not a commit in this repository"))
}

/// Whether a git command exits 0.
pub fn ok(dir: &Path, args: &[&str]) -> bool {
    output(dir, args).is_ok_and(|o| o.status.success())
}
