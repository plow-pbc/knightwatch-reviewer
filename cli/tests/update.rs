//! `knightwatch update` against a fake GitHub.

use knightwatch::update;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One test at a time: a child another thread forks holds a copy of the
/// lock file's descriptor, and with it the lock, until the child execs.
static SERIAL: Mutex<()> = Mutex::new(());

const NEW: &str = "#!/bin/sh\necho 'knightwatch 0.1.0 (5)'\n";
const NEW_SUM: &str = "6f67605597d58a8b9478a4d2222667b48b22609b6aafbefeeb36a1c529995b04";

/// Runs update on an installed `knightwatch` holding "old", against
/// release v0.1.0-5 whose SHA256SUMS lists `sum`.
fn update(exe: &Path, build: Option<u32>, force: bool, sum: &str) -> Result<String, String> {
    let download = "https://github.com/plow-pbc/knightwatch-reviewer/releases/download/v0.1.0-5";
    let get = |url: &str, to: Option<&Path>| match url.strip_prefix(download) {
        _ if url.ends_with("/releases/latest") => Ok(r#"{"tag_name":"v0.1.0-5"}"#.into()),
        Some("/SHA256SUMS") => Ok(format!("{sum}  knightwatch-darwin-arm64\n")),
        Some("/knightwatch-darwin-arm64") => {
            Ok(fs::write(to.unwrap(), NEW).map(|_| String::new()).unwrap())
        }
        _ => Err(format!("no {url}")),
    };
    update::run(exe.parent().unwrap(), exe, build, force, &get)
}

/// An installed `knightwatch` holding "old", in a folder of its own.
fn installed() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("knightwatch");
    fs::write(&exe, "old").unwrap();
    (dir, exe)
}

/// The executable holds `text`, beside only the lock folder: no temp file.
fn holds(exe: &Path, text: &str) {
    assert_eq!(fs::read_to_string(exe).unwrap(), text);
    assert_eq!(fs::read_dir(exe.parent().unwrap()).unwrap().count(), 2);
}

#[test]
fn an_older_build_installs_the_latest_release_and_then_is_current() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, exe) = installed();
    let said = update(&exe, None, false, NEW_SUM).unwrap();
    assert!(said.contains("this is a local build"), "{said}");
    let said = update(&exe, Some(4), false, NEW_SUM).unwrap();
    assert_eq!(said, format!("updated {} to 0.1.0 (5)", exe.display()));
    holds(&exe, NEW);
    assert_eq!(
        fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
        0o755
    );
    fs::write(&exe, "old").unwrap();
    assert_eq!(
        update(&exe, Some(5), false, NEW_SUM).unwrap(),
        "already current at 0.1.0 (5)"
    );
    holds(&exe, "old");
}

#[test]
fn a_bad_or_missing_checksum_keeps_the_old_binary() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, exe) = installed();
    let wrong = NEW_SUM.replace('6', "7");
    let e = update(&exe, Some(4), false, &wrong).unwrap_err();
    assert!(
        e.contains(&format!("not {wrong} as its SHA256SUMS says; kept")),
        "{e}"
    );
    holds(&exe, "old");
    update(&exe, Some(4), false, "").unwrap_err();
    holds(&exe, "old");
}

#[test]
fn reviews_share_the_update_lock() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let _first = update::hold_for_review(dir.path()).unwrap();
    let _second = update::hold_for_review(dir.path()).unwrap();
}
