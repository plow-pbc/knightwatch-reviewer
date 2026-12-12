//! `knightwatch update`: replaces the running executable with the latest
//! GitHub release, never while a review is running.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const REPO: &str = "plow-pbc/knightwatch-reviewer";
const ASSET: &str = "knightwatch-darwin-arm64";

/// Fetches `url` over HTTPS, into `to` if given, else returning the body.
pub type Get<'a> = &'a dyn Fn(&str, Option<&Path>) -> Result<String, String>;

pub fn curl(url: &str, to: Option<&Path>) -> Result<String, String> {
    let mut command = Command::new("curl");
    command.args(["-fsSL", url]);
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

/// The lock every review holds shared and `update` takes exclusively.
fn lock_file(home: &Path) -> Result<fs::File, String> {
    let dir = home.join(".knightwatch/locks");
    let path = dir.join("update.lock");
    let fail = |e: std::io::Error| format!("couldn't lock {}: {e}", path.display());
    fs::create_dir_all(&dir).map_err(fail)?;
    let mut open = fs::OpenOptions::new();
    open.create(true).write(true).truncate(false);
    open.open(&path).map_err(fail)
}

/// Keeps `update` from replacing the binary until the returned file closes.
pub fn hold_for_review(home: &Path) -> Result<fs::File, String> {
    let file = lock_file(home)?;
    file.lock_shared()
        .map_err(|e| format!("couldn't lock for the review: {e}"))?;
    Ok(file)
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
        return Ok(
            "this is a local build; knightwatch update --force replaces it with the latest release"
                .into(),
        );
    }
    let lock = lock_file(home)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Ok("a review is running; update skipped".into());
        }
        Err(fs::TryLockError::Error(e)) => {
            return Err(format!("couldn't lock for the update: {e}"));
        }
    }
    let api = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let latest: serde_json::Value = serde_json::from_str(&get(&api, None)?)
        .map_err(|e| format!("{api} answered something other than JSON: {e}"))?;
    let tag = latest["tag_name"].as_str().unwrap_or_default();
    let n: u32 = (tag.strip_prefix("v0.1.0-").and_then(|n| n.parse().ok()))
        .ok_or_else(|| format!("the latest release's tag is {tag:?}, not v0.1.0-N"))?;
    if !force && build >= Some(n) {
        return Ok(format!("already current at 0.1.0 ({n})"));
    }
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let sums = get(&format!("{base}/SHA256SUMS"), None)?;
    let want = (sums.lines())
        .find_map(|l| l.strip_suffix(&format!("  {ASSET}")))
        .ok_or_else(|| format!("{tag}'s SHA256SUMS has no {ASSET}"))?;
    let dir = exe.parent().ok_or("the executable has no folder")?;
    let fail = |e: std::io::Error| format!("couldn't replace {}: {e}", exe.display());
    let tmp = tempfile::Builder::new()
        .prefix(".knightwatch-update")
        .tempfile_in(dir)
        .map_err(fail)?;
    get(&format!("{base}/{ASSET}"), Some(tmp.path()))?;
    let out = Command::new("shasum")
        .args(["-a", "256"])
        .arg(tmp.path())
        .output();
    let out = out.map_err(|e| format!("couldn't run shasum: {e}"))?;
    let got = String::from_utf8_lossy(&out.stdout);
    let got = got.split_whitespace().next().unwrap_or_default();
    if got != want {
        return Err(format!(
            "{tag}'s {ASSET} has sha256 {got}, not {want} as its SHA256SUMS says; kept {}",
            exe.display()
        ));
    }
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).map_err(fail)?;
    tmp.persist(exe).map_err(|e| fail(e.error))?;
    Ok(format!("updated {} to 0.1.0 ({n})", exe.display()))
}
