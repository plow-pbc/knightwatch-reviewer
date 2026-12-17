//! `knightwatch update`: replaces the running executable with the latest
//! GitHub release, never while a review is running.

use std::fs::{self, TryLockError};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use crate::storage::open_lock;

const REPO: &str = "plow-pbc/knightwatch-reviewer";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TAG_PREFIX: &str = concat!("v", env!("CARGO_PKG_VERSION"), "-");
/// Held shared by every review and exclusively by `update`.
const LOCK: &str = "update.lock";

/// The release asset for a platform, named like `uname -sm` lowercased:
/// knightwatch-darwin-arm64, knightwatch-linux-x86_64.
pub fn asset_for(os: &str, arch: &str) -> String {
    match (os, arch) {
        ("macos", "aarch64") => "knightwatch-darwin-arm64".into(),
        _ => format!("knightwatch-{os}-{arch}"),
    }
}

/// Fetches `url`, into `to` if given, else returning the body.
pub type Get<'a> = &'a dyn Fn(&str, Option<&Path>) -> Result<String, String>;

pub fn curl(url: &str, to: Option<&Path>) -> Result<String, String> {
    let mut command = Command::new("curl");
    command.args(["-q", "-fsSL", url]);
    if let Some(to) = to {
        command.arg("-o").arg(to);
    }
    let out = (command.output()).map_err(|e| format!("couldn't run curl: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("couldn't download {url}: {}", stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Keeps `update` from replacing the binary until the returned file closes;
/// refuses while an update is replacing it.
pub fn hold_for_review(home: &Path) -> Result<fs::File, String> {
    let file = open_lock(home, Path::new(LOCK))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            Err("knightwatch is being updated; run the review again in a minute".into())
        }
        Err(TryLockError::Error(e)) => Err(format!("couldn't lock for the review: {e}")),
    }
}

/// Replaces `exe`, running build `build` (None for a local build), with
/// the latest release if it is newer, or anyway with `force`; returns the
/// line to print.
pub fn run(
    home: &Path,
    exe: &Path,
    build: Option<u32>,
    force: bool,
    get: Get,
) -> Result<String, String> {
    if build.is_none() && !force {
        return Ok("this is a local build; --force replaces it with the latest release".into());
    }
    let lock = open_lock(home, Path::new(LOCK))?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => return Ok("a review is running; update skipped".into()),
        Err(TryLockError::Error(e)) => return Err(format!("couldn't lock for the update: {e}")),
        Ok(()) => {}
    }
    let api = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let latest: serde_json::Value = serde_json::from_str(&get(&api, None)?)
        .map_err(|e| format!("{api} answered something other than JSON: {e}"))?;
    let tag = latest["tag_name"].as_str().unwrap_or_default();
    let n: u32 = (tag.strip_prefix(TAG_PREFIX).and_then(|n| n.parse().ok()))
        .ok_or_else(|| format!("the latest release's tag is {tag:?}, not {TAG_PREFIX}N"))?;
    if !force && build >= Some(n) {
        return Ok(format!("already current at {VERSION} ({n})"));
    }
    let asset = asset_for(std::env::consts::OS, std::env::consts::ARCH);
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let sums = get(&format!("{base}/SHA256SUMS"), None)?;
    let want = (sums.lines())
        .find_map(|l| l.strip_suffix(&format!("  {asset}")))
        .ok_or_else(|| format!("{tag}'s SHA256SUMS has no {asset}"))?;
    let dir = exe.parent().ok_or("the executable has no folder")?;
    let fail = |e: std::io::Error| format!("couldn't replace {}: {e}", exe.display());
    let tmp = tempfile::Builder::new()
        .prefix(".knightwatch-update")
        .tempfile_in(dir)
        .map_err(fail)?;
    get(&format!("{base}/{asset}"), Some(tmp.path()))?;
    // Linux has sha256sum in coreutils; macOS has shasum.
    let sum: &[&str] = if cfg!(target_os = "linux") {
        &["sha256sum"]
    } else {
        &["shasum", "-a", "256"]
    };
    let out = Command::new(sum[0])
        .args(&sum[1..])
        .arg(tmp.path())
        .output();
    let out = out.map_err(|e| format!("couldn't run {}: {e}", sum[0]))?;
    let got = String::from_utf8_lossy(&out.stdout);
    let got = got.split_whitespace().next().unwrap_or_default();
    if !out.status.success() || want.is_empty() || got != want {
        return Err(format!(
            "SHA-256 verification failed for {tag}'s {asset}; kept {}",
            exe.display()
        ));
    }
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).map_err(fail)?;
    tmp.persist(exe).map_err(|e| fail(e.error))?;
    Ok(format!("updated {} to {VERSION} ({n})", exe.display()))
}
