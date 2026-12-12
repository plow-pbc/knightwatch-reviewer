//! `knightwatch update` against a fake GitHub.

use knightwatch::update;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NEW: &str = "#!/bin/sh\necho 'knightwatch 0.1.0 (5)'\n";
const NEW_SUM: &str = "6f67605597d58a8b9478a4d2222667b48b22609b6aafbefeeb36a1c529995b04";

/// Runs update on a `knightwatch` holding "old", running `build`, against
/// release v0.1.0-5 whose SHA256SUMS lists `sum`; returns what it said and
/// what the executable then holds. Each run has a folder and lock of its own.
fn update(build: Option<u32>, sum: &str) -> (Result<String, String>, String) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("knightwatch");
    fs::write(&exe, "old").unwrap();
    let download = "https://github.com/plow-pbc/knightwatch-reviewer/releases/download/v0.1.0-5";
    let get = |url: &str, to: Option<&Path>| match url.strip_prefix(download) {
        _ if url.ends_with("/releases/latest") => Ok(r#"{"tag_name":"v0.1.0-5"}"#.into()),
        Some("/SHA256SUMS") => Ok(format!("{sum}  knightwatch-darwin-arm64\n")),
        Some("/knightwatch-darwin-arm64") => {
            Ok(fs::write(to.unwrap(), NEW).map(|_| String::new()).unwrap())
        }
        _ => Err(format!("no {url}")),
    };
    let said = update::run(dir.path(), &exe, build, false, &get);
    // No temporary download is left beside it.
    let names = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name());
    assert!(
        names
            .filter(|n| n.to_string_lossy().starts_with(".knightwatch-"))
            .count()
            == 0
    );
    let mode = fs::metadata(&exe).unwrap().permissions().mode() & 0o777;
    assert!(mode == 0o755 || fs::read_to_string(&exe).unwrap() == "old");
    (said, fs::read_to_string(&exe).unwrap())
}

#[test]
fn update_replaces_only_an_older_build_with_a_verified_release() {
    let wrong = NEW_SUM.replace('6', "7");
    let failed = "Err(\"SHA-256 verification failed for v0.1.0-5's knightwatch-darwin-arm64";
    for (build, sum, said, holds) in [
        (None, NEW_SUM, "Ok(\"this is a local build", "old"),
        (Some(4), NEW_SUM, "Ok(\"updated ", NEW),
        (Some(5), NEW_SUM, "Ok(\"already current at 0.1.0 (5)", "old"),
        (Some(4), &wrong, failed, "old"),
        (Some(4), "", failed, "old"),
    ] {
        let (got, held) = update(build, sum);
        let got = format!("{got:?}");
        assert!(
            got.starts_with(said) && held == holds,
            "{build:?} {sum:?}: {got}"
        );
    }
}

#[test]
fn reviews_share_the_update_lock_and_refuse_to_start_during_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let reviews = [(), ()].map(|_| update::hold_for_review(dir.path()).unwrap());
    drop(reviews);
    let lock = fs::File::open(dir.path().join(".knightwatch/locks/update.lock")).unwrap();
    lock.lock().unwrap();
    let e = update::hold_for_review(dir.path()).unwrap_err();
    assert!(e.contains("being updated"), "{e}");
}
