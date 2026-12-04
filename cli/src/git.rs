//! git, run as the user runs it.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn output(dir: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new("git")
        .current_dir(dir)
        .args(args)
        // A fetch that needs a password fails instead of waiting for one.
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run git in {}: {e}", dir.display()))
}

/// stdout of a git command that must succeed.
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = output(dir, args)?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether a git command exits 0.
pub fn ok(dir: &Path, args: &[&str]) -> bool {
    output(dir, args).is_ok_and(|o| o.status.success())
}
