//! Records the commit the binary is built from as `KNIGHTWATCH_COMMIT`: the
//! full SHA, `-dirty` when the build inputs have local changes, or
//! `unknown commit` outside a git checkout.

use std::process::Command;

/// What the binary is built from, including what it embeds from ../prompts and ../lib.
const INPUTS: [&str; 7] = [
    "build.rs",
    "src",
    "Cargo.toml",
    "Cargo.lock",
    "../prompts",
    "../lib/pipeline.py",
    "../lib/prior-art-grep.sh",
];

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    for path in INPUTS {
        println!("cargo:rerun-if-changed={path}");
    }
    let branch = git(&["symbolic-ref", "--quiet", "HEAD"]);
    for name in ["HEAD", "index"].into_iter().chain(branch.as_deref()) {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let status = [&["status", "--porcelain", "--"][..], &INPUTS].concat();
    let commit = match (git(&["rev-parse", "HEAD"]), git(&status)) {
        (Some(sha), Some(status)) if status.is_empty() => sha,
        (Some(sha), Some(_)) => format!("{sha}-dirty"),
        _ => "unknown commit".to_string(),
    };
    println!("cargo:rustc-env=KNIGHTWATCH_COMMIT={commit}");
}
