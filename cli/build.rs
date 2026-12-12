//! Records the commit the binary is built from as `KNIGHTWATCH_COMMIT`: the
//! full SHA, `-dirty` when the checkout has changes, or `unknown commit`
//! outside a git checkout.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // The binary embeds ../prompts and ../lib, so a change there can make it dirty.
    for path in ["src", "Cargo.toml", "Cargo.lock", "../prompts", "../lib"] {
        println!("cargo:rerun-if-changed={path}");
    }
    for name in ["HEAD", "index"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(path) = git(&["rev-parse", "--symbolic-full-name", "HEAD"])
        .and_then(|r| git(&["rev-parse", "--git-path", &r]))
    {
        println!("cargo:rerun-if-changed={path}");
    }
    let commit = match (git(&["rev-parse", "HEAD"]), git(&["status", "--porcelain"])) {
        (Some(sha), Some(status)) if status.is_empty() => sha,
        (Some(sha), Some(_)) => format!("{sha}-dirty"),
        _ => "unknown commit".to_string(),
    };
    println!("cargo:rustc-env=KNIGHTWATCH_COMMIT={commit}");
}
