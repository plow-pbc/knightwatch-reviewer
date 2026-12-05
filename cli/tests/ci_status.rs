//! CI read through the real `gh` command boundary, with a fake `gh` first on
//! PATH. Its own test binary, since it changes PATH for the whole process.

use knightwatch::github::{Ci, read_ci};
use knightwatch::pr::{self, PrUrl};
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn the_hosted_reviewers_own_status_is_not_ci() {
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh");
    // As `gh pr checks --json` answers with a failing check: the JSON, exit 0.
    fs::write(
        &gh,
        r#"#!/bin/sh
case "$1 $2" in
  "pr checks") echo '[{"name":"build","state":"SUCCESS","bucket":"pass"},{"name":"knightwatch","state":"FAILURE","bucket":"fail"}]' ;;
  "pr view") echo h ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    // SAFETY: this binary's only test; no other thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };
    let url = PrUrl::parse("https://github.com/acme/widgets/pull/7").unwrap();
    let ci = read_ci(&pr::gh, &url, "h").unwrap();
    let names: Vec<&str> = match &ci {
        Ci::Read(checks) => checks.iter().map(|c| c.name.as_str()).collect(),
        Ci::Unreadable(e) => panic!("{e}"),
    };
    assert_eq!((names, ci.outcome()), (vec!["build"], "passed"));
}
