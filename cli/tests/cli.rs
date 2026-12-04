//! The binary, with a fake `gh` first on PATH.

mod common;

use common::{AT, finished_review};
use knightwatch::github::{Check, CheckState, Ci};
use knightwatch::pr::{Pr, PrUrl};
use knightwatch::prompts::{Facts, assemble};
use knightwatch::review::finalize;
use knightwatch::storage::History;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const URL: &str = "https://github.com/acme/widgets/pull/7";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn pr() -> Pr {
    Pr {
        url: PrUrl::parse(URL).unwrap(),
        title: "Add widget totals".into(),
        body: "Totals.".into(),
        author: "octo".into(),
        head_sha: HEAD.into(),
        base_branch: "main".into(),
        visibility: "public".into(),
        linked_issues: vec![],
    }
}

fn failed_ci() -> Ci {
    Ci::Read(vec![Check {
        name: "test".into(),
        state: CheckState::Failed,
        detail: "failure".into(),
    }])
}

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
  "pr view") printf '{{"title":"Add widget totals","body":"Totals.","author":{{"login":"octo"}},"headRefOid":"%s","baseRefName":"main"}}\n' "${{FAKE_GH_HEAD:-{HEAD}}}" ;;
  "repo view") echo '{{"visibility":"PUBLIC"}}' ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#,
        log = dir.join("calls").display(),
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
    (invoke(bin, dir.path(), HEAD, args), dir)
}

fn invoke(bin: &Path, dir: &Path, head: &str, args: &[&str]) -> Run {
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let out = Command::new(bin)
        .args(args)
        .env("PATH", path)
        .env("HOME", dir)
        .env("FAKE_GH_HEAD", head)
        .current_dir(dir)
        .output()
        .unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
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
            "pr view {URL} --json title,body,author,headRefOid,baseRefName,closingIssuesReferences\nrepo view acme/widgets --json visibility\n"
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
    for (mode, message) in [
        ("auth", "gh isn't signed in to GitHub; run gh auth login"),
        (
            "nopr",
            "GitHub has no such PR, or your gh login can't see it",
        ),
        ("down", "gh failed: error connecting to api.github.com"),
    ] {
        assert_eq!(
            fails(&run(mode, &["check", URL])),
            format!("knightwatch: {message}")
        );
    }
}

#[test]
fn guidance_and_merge_are_not_built_yet() {
    for (args, name) in [
        (
            vec!["review", URL, "--guidance", "run just test"],
            "review --guidance",
        ),
        (vec!["merge", URL, "--", "--squash"], "merge"),
    ] {
        assert_eq!(
            fails(&run("ok", &args)),
            format!("knightwatch: {name} isn't built yet")
        );
    }
}

#[test]
fn check_reports_saved_verdicts_for_the_exact_head_and_lists_history() {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), "ok");
    let pr = pr();
    let first = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    let ci = Ci::Read(vec![]);
    let review = finalize(&pr, &first, AT, &ci).unwrap();
    let review_code = knightwatch::print_result(&review);
    assert_eq!(review_code, 0);
    assert_eq!(review["pending"], json!(["tidy imports", "rename field"]));
    assert!(Path::new(review["report"].as_str().unwrap()).is_absolute());
    assert_eq!(
        fs::read_to_string(first.join("report.html")).unwrap(),
        "<h1>APPROVED</h1>\n"
    );

    let mut next = pr.clone();
    next.head_sha = NEXT.into();
    finished_review(dir.path(), &next, "20261204T093500Z-bbbb", None);
    let check = |head| {
        let run = invoke(&bin(), dir.path(), head, &["check", URL]);
        assert!(run.stderr.is_empty(), "{}", run.stderr);
        println!("check exit {} {}", run.code, run.stdout.trim_end());
        (
            run.code,
            serde_json::from_str::<Value>(&run.stdout).unwrap(),
        )
    };
    let (code, same_head) = check(HEAD);
    assert_eq!(code, review_code);
    assert_eq!(
        same_head,
        json!({
            "pr": URL, "head_sha": HEAD, "verdict": review["verdict"], "reasons": [],
            "reviews": [{"sha": HEAD, "verdict": "APPROVED", "at": AT, "report": review["report"]}],
        })
    );
    let (code, next_head) = check(NEXT);
    assert_eq!(code, 1);
    assert_eq!(next_head["verdict"], "NOT APPROVED");
    assert_eq!(next_head["reasons"][0]["code"], "no_review");
    assert_eq!(next_head["reviews"], same_head["reviews"]);

    let later = finished_review(dir.path(), &pr, "20261204T094000Z-cccc", None);
    fs::write(
        later.join("accepted/aggregator.md"),
        "Change requested.\nVERDICT: COMMENT\n",
    )
    .unwrap();
    let later_review = finalize(&pr, &later, "2026-12-04T09:40:00Z", &ci).unwrap();
    let review_code = knightwatch::print_result(&later_review);
    assert_eq!(review_code, 1);
    let (code, checked) = check(HEAD);
    assert_eq!(code, review_code);
    assert_eq!(checked["reasons"], later_review["reasons"]);
    assert_eq!(checked["reviews"][0]["report"], later_review["report"]);
    assert_eq!(checked["reviews"][1]["report"], review["report"]);
}

#[test]
fn incomplete_review_is_listed_but_cannot_be_an_incremental_baseline() {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), "ok");
    let mut pr = pr();
    let first = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    finalize(&pr, &first, AT, &Ci::Read(vec![])).unwrap();
    pr.head_sha = NEXT.into();
    let next = finished_review(dir.path(), &pr, "20261204T093500Z-bbbb", None);
    fs::remove_file(next.join("accepted/critic-shape.md")).unwrap();
    let incomplete = finalize(&pr, &next, "2026-12-04T09:35:00Z", &Ci::Read(vec![])).unwrap();
    assert_eq!(incomplete["reasons"][0]["code"], "review_incomplete");
    assert!(next.join("accepted/aggregator.md").exists());

    let shown = invoke(&bin(), dir.path(), NEXT, &["check", URL]);
    assert_eq!(shown.code, 1);
    let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
    assert_eq!(shown["reviews"].as_array().unwrap().len(), 2);
    assert_eq!(shown["reviews"][0]["sha"], NEXT);
    assert_eq!(shown["reviews"][0]["verdict"], "NOT APPROVED");

    let history = History::load(dir.path(), &pr.url).unwrap();
    let earlier = history.earlier().unwrap();
    assert_eq!(earlier.len(), 1, "{earlier:?}");
    assert_eq!(earlier[0].sha, HEAD);
    println!("check lists the incomplete review; the baseline remains {HEAD}");
}

#[test]
fn verdict_requires_each_approval_condition_even_when_the_sous_says_done() {
    let dir = tempfile::tempdir().unwrap();
    let pr = pr();
    let clear = Ci::Read(vec![]);
    for (index, (step, output, ci, expected, detail)) in [
        (
            "aggregator",
            Some("Change requested.\nVERDICT: COMMENT\n"),
            &clear,
            "needs_changes",
            "final editor",
        ),
        (
            "aggregator",
            None,
            &clear,
            "review_incomplete",
            "aggregator",
        ),
        ("intent", None, &clear, "review_incomplete", "intent"),
        ("shape", None, &clear, "review_incomplete", "shape"),
        (
            "critic-shape",
            None,
            &clear,
            "review_incomplete",
            "critic-shape",
        ),
        ("", None, &failed_ci(), "ci_failed", "CI failed"),
        (
            "",
            None,
            &Ci::Unreadable("gh pr checks failed".into()),
            "review_incomplete",
            "CI could not be read",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let folder = finished_review(
            dir.path(),
            &pr,
            &format!("20261204T09300{index}Z-aaaa"),
            None,
        );
        fs::write(folder.join("result.json"), r#"{"done":true,"gave_up":[]}"#).unwrap();
        if !step.is_empty() {
            let accepted = folder.join(format!("accepted/{step}.md"));
            match output {
                Some(text) => fs::write(accepted, text).unwrap(),
                None => fs::remove_file(accepted).unwrap(),
            }
        }
        let result = finalize(&pr, &folder, AT, ci).unwrap();
        assert_eq!(result["verdict"], "NOT APPROVED", "{result}");
        let reasons = result["reasons"].as_array().unwrap();
        assert_eq!(reasons.len(), 1, "{result}");
        assert_eq!(reasons[0]["code"], expected, "{result}");
        assert!(
            reasons[0]["message"].as_str().unwrap().contains(detail),
            "{result}"
        );
        let mut saved: Value =
            serde_json::from_str(&fs::read_to_string(folder.join("verdict.json")).unwrap())
                .unwrap();
        assert_eq!(saved.as_object_mut().unwrap().remove("at"), Some(json!(AT)));
        assert_eq!(saved, result);
        println!("{expected} {detail}: {}", reasons[0]);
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
