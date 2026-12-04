//! The binary, with a fake `gh` first on PATH.

use knightwatch::prompts::{Facts, assemble};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const URL: &str = "https://github.com/acme/widgets/pull/7";

/// A fake `gh` answering `pr view` and `repo view` for acme/widgets#7, or
/// failing the way `mode` says. Every call is logged to `calls`.
fn fake_gh(dir: &Path, mode: &str) {
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "{mode}" in
  auth) echo "To get started with GitHub CLI, please run:  gh auth login" >&2; exit 4 ;;
  nopr) echo "GraphQL: Could not resolve to a PullRequest with the number of 7." >&2; exit 1 ;;
  down) echo "error connecting to api.github.com" >&2; exit 1 ;;
esac
case "$1 $2" in
  "pr view") echo '{{"title":"Add widget totals","body":"Totals.","author":{{"login":"octo"}},"headRefOid":"{sha}","baseRefName":"main"}}' ;;
  "repo view") echo '{{"visibility":"PUBLIC"}}' ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#,
        log = dir.join("calls").display(),
        sha = "a".repeat(40),
    );
    let gh = dir.join("gh");
    fs::write(&gh, script).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_with(bin: &Path, mode: &str, args: &[&str]) -> (Run, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), mode);
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new(bin)
        .args(args)
        .env("PATH", path)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let run = Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    };
    (run, dir)
}

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_knightwatch"))
}

fn run(mode: &str, args: &[&str]) -> Run {
    run_with(&bin(), mode, args).0
}

/// Exit 2, nothing on stdout, and exactly one line on stderr.
fn fails(r: &Run) -> &str {
    assert_eq!((r.code, r.stdout.as_str()), (2, ""), "{}", r.stderr);
    assert_eq!(r.stderr.lines().count(), 1, "{:?}", r.stderr);
    r.stderr.trim_end()
}

#[test]
fn a_pr_url_resolves_against_gh() {
    let (r, dir) = run_with(
        &bin(),
        "ok",
        &[
            "prompt",
            "intent",
            "https://github.com/acme/widgets/pull/7/files",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(
        calls,
        format!(
            "pr view {URL} --json title,body,author,headRefOid,baseRefName\nrepo view acme/widgets --json visibility\n"
        )
    );
    assert!(r.stdout.contains("acme/widgets#7") && r.stdout.contains("Add widget totals"));
}

#[test]
fn anything_but_a_full_pr_url_exits_2_with_one_line() {
    for bad in [
        "7",
        "acme/widgets#7",
        "https://gitlab.com/acme/widgets/pull/7",
    ] {
        let r = run("ok", &["check", bad]);
        assert!(
            fails(&r).contains("https://github.com/OWNER/REPO/pull/N"),
            "{bad}"
        );
    }
    fails(&run("ok", &["frobnicate"]));
    fails(&run("ok", &["review", URL, "--guidance"]));
}

#[test]
fn the_three_gh_failures_say_which_it_was() {
    let auth = run("auth", &["check", URL]);
    let nopr = run("nopr", &["check", URL]);
    let down = run("down", &["check", URL]);
    assert_eq!(
        fails(&auth),
        "knightwatch: gh isn't signed in to GitHub; run gh auth login"
    );
    assert_eq!(
        fails(&nopr),
        "knightwatch: GitHub has no such PR, or your gh login can't see it"
    );
    assert_eq!(
        fails(&down),
        "knightwatch: gh failed: error connecting to api.github.com"
    );
}

#[test]
fn review_check_and_merge_are_not_built_yet() {
    for (args, name) in [
        (vec!["review", URL], "review"),
        (vec!["review", URL, "--guidance", "run just test"], "review"),
        (vec!["check", URL], "check"),
        (vec!["merge", URL, "--", "--squash"], "merge"),
    ] {
        assert_eq!(
            fails(&run("ok", &args)),
            format!("knightwatch: {name} isn't built yet")
        );
    }
}

#[test]
fn help_and_version_are_plain_text() {
    for args in [vec![], vec!["--help"], vec!["help"]] {
        let r = run("ok", &args);
        assert_eq!(r.code, 0);
        assert!(r.stdout.contains("knightwatch review <PR URL>") && !r.stdout.contains("accept"));
    }
    let r = run("ok", &["--version"]);
    assert_eq!((r.code, r.stdout.as_str()), (0, "knightwatch 0.1.0\n"));
}

#[test]
fn a_copied_binary_assembles_prompts_with_no_source_checkout() {
    let elsewhere = tempfile::tempdir().unwrap();
    let copy = elsewhere.path().join("knightwatch");
    fs::copy(bin(), &copy).unwrap();
    let (r, _dir) = run_with(&copy, "ok", &["prompt", "aggregator", URL]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let facts = Facts {
        pr_id: "acme/widgets#7".into(),
        pr_title: "Add widget totals".into(),
        pr_url: URL.into(),
        pr_author: "octo".into(),
        repo_visibility: "public".into(),
    };
    assert_eq!(r.stdout, assemble("aggregator", &facts).unwrap());
}
