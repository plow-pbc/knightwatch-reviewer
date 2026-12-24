//! The binary, with a fake `gh` first on PATH.

mod common;

use common::{AT, finished_review, finished_review_with_guidance};
use knightwatch::prompts::{Facts, assemble};
use knightwatch::review::finalize;
use knightwatch::storage::History;
use knightwatch::target::Target;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHANGE_REQUESTED: &str = "Change requested.\nVERDICT: COMMENT\n";
const URL: &str = "https://github.com/acme/widgets/pull/7";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn pr() -> Target {
    common::pr(HEAD, "https://github.com/acme/widgets.git")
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
  "pr view")
    if [ "$5" = state ]; then
      [ -f "{merge_args}" ] || {{ echo 'looked up merge state before attempting merge' >&2; exit 1; }}
      case "{mode}" in
        queued) echo '{{"state":"OPEN"}}' ;;
        *) echo '{{"state":"MERGED"}}' ;;
      esac
    else
      printf '{{"title":"Add widget totals","body":"Totals.","author":{{"login":"octo"}},"headRefOid":"%s","baseRefName":"main"}}\n' "${{FAKE_GH_HEAD:-{HEAD}}}"
    fi ;;
  "repo view") echo '{{"visibility":"PUBLIC"}}' ;;
  "pr merge")
    printf '<%s>\n' "$@" > "{merge_args}"
    if git rev-parse --git-dir >/dev/null 2>&1; then
      echo 'merge ran inside a git repository' >&2; exit 1
    fi
    case "{mode}" in
      refused) echo 'the head commit did not match' >&2; exit 1 ;;
      queued) echo 'Added pull request to merge queue' >&2 ;;
      stalled) printf '%s\n' "$$" > "{merge_pid}"; exec sleep 30 ;;
    esac ;;
  "api graphql") cat "{graphql}"; [ "{mode}" != graphql-fail ] ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#,
        log = dir.join("calls").display(),
        graphql = dir.join("graphql").display(),
        merge_args = dir.join("merge-args").display(),
        merge_pid = dir.join("merge-pid").display(),
    );
    common::script(&dir.join("gh"), &script);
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
    let out = command(bin, dir, head, args).output().unwrap();
    Run {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn command(bin: &Path, dir: &Path, head: &str, args: &[&str]) -> Command {
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env("PATH", path)
        .env("HOME", dir)
        .env("FAKE_GH_HEAD", head)
        .current_dir(dir);
    cmd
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
    fails(&run("ok", &["review", "pr", URL, "--guidance"]));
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

fn merge_fixture(mode: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), mode);
    let pr = pr();
    let folder = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    assert_eq!(finalize(&pr, &folder, AT).unwrap().0["verdict"], "APPROVED");
    dir
}

#[test]
fn merge_skips_gh_merge_when_the_latest_head_has_no_approval() {
    let dir = merge_fixture("ok");
    let pr = pr();
    let rejected = finished_review(dir.path(), &pr, "20261204T093500Z-bbbb", None);
    fs::write(rejected.join("accepted/aggregator.md"), CHANGE_REQUESTED).unwrap();
    finalize(&pr, &rejected, AT).unwrap();
    for (head, reason) in [(NEXT, "no_review"), (HEAD, "needs_changes")] {
        let run = invoke(&bin(), dir.path(), head, &["merge", URL, "--", "--squash"]);
        assert_eq!(run.code, 1, "{}", run.stderr);
        assert!(run.stderr.is_empty());
        let value: Value = serde_json::from_str(&run.stdout).unwrap();
        assert_eq!(value["verdict"], "NOT APPROVED");
        assert_eq!(value["merged"], false);
        assert_eq!(value["reasons"][0]["code"], reason);
        println!("merge exit {} {}", run.code, run.stdout.trim_end());
    }
    assert!(!dir.path().join("merge-args").exists());
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(
        calls,
        format!("pr view {URL} --json headRefOid,baseRefName\n").repeat(2)
    );
}

#[test]
fn merge_pins_the_current_approved_head_and_forwards_options_outside_git() {
    let dir = merge_fixture("ok");
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let run = invoke(
        &bin(),
        dir.path(),
        HEAD,
        &[
            "merge",
            URL,
            "--",
            "--squash",
            "--subject",
            "Fix  this PR",
            "--body=Body with spaces",
            "--delete-branch",
        ],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.is_empty());
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["merged"], true);
    assert_eq!(value["head_sha"], HEAD);
    assert_eq!(value["verdict"], "APPROVED");
    assert_eq!(value["reviews"][0]["sha"], HEAD);
    let merge_args = fs::read_to_string(dir.path().join("merge-args")).unwrap();
    assert_eq!(
        merge_args,
        format!(
            "<pr>\n<merge>\n<{URL}>\n<--match-head-commit>\n<{HEAD}>\n<--squash>\n<--subject>\n<Fix  this PR>\n<--body=Body with spaces>\n<--delete-branch>\n"
        )
    );
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.ends_with(&format!("pr view {URL} --json state\n")));
    println!(
        "merge exit {} {}\nfake gh argv:\n{merge_args}",
        run.code,
        run.stdout.trim_end()
    );
}

#[test]
fn merge_reports_gh_refusal_or_unmerged_state_as_an_error() {
    for (mode, message) in [
        ("refused", "the head commit did not match"),
        ("queued", "Added pull request to merge queue"),
    ] {
        let dir = merge_fixture(mode);
        let run = invoke(&bin(), dir.path(), HEAD, &["merge", URL, "--", "--squash"]);
        assert!(fails(&run).contains(message), "{}", run.stderr);
        assert!(dir.path().join("merge-args").exists());
        let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
        assert_eq!(
            calls.ends_with(&format!("pr view {URL} --json state\n")),
            mode == "queued"
        );
        println!("merge exit {} {}", run.code, run.stderr.trim_end());
    }
}

#[test]
fn merge_cannot_override_the_approved_head_pin() {
    let dir = merge_fixture("ok");
    let joined = format!("--match-head-commit={NEXT}");
    for options in [vec!["--match-head-commit", NEXT], vec![&joined]] {
        let mut args = vec!["merge", URL, "--", "--squash"];
        args.extend(options);
        let run = invoke(&bin(), dir.path(), HEAD, &args);
        assert!(fails(&run).contains("--match-head-commit"));
    }
    assert!(!dir.path().join("merge-args").exists());
}

#[test]
fn merge_rejects_auto_merge_without_calling_gh_merge() {
    let dir = merge_fixture("ok");
    for option in ["--auto", "--auto=true", "--auto=false"] {
        let run = invoke(&bin(), dir.path(), HEAD, &["merge", URL, "--", option]);
        assert!(
            !dir.path().join("merge-args").exists(),
            "gh pr merge was called with {option}"
        );
        assert!(fails(&run).contains("--auto"));
    }
}

#[test]
fn ctrl_c_or_a_closed_terminal_stops_a_stalled_gh_merge() {
    for sig in ["-INT", "-HUP"] {
        let dir = merge_fixture("stalled");
        let mut cli = command(&bin(), dir.path(), HEAD, &["merge", URL, "--", "--squash"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let gh_pid = loop {
            if let Ok(text) = fs::read_to_string(dir.path().join("merge-pid"))
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break pid;
            }
            if Instant::now() >= until || cli.try_wait().unwrap().is_some() {
                let _ = cli.kill();
                let out = cli.wait_with_output().unwrap();
                panic!(
                    "fake gh never reached merge: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let signal = |name: &str, pid: u32| {
            Command::new("kill")
                .args([name, &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let interrupted = signal(sig, cli.id());
        let until = Instant::now() + Duration::from_secs(5);
        while cli.try_wait().unwrap().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let gh_stopped = !signal("-0", gh_pid);
        if !gh_stopped {
            signal("-KILL", gh_pid);
        }
        let _ = cli.kill();
        let out = cli.wait_with_output().unwrap();
        assert!(interrupted && gh_stopped, "{sig} left fake gh running");
        assert_eq!(out.status.code(), Some(2), "{sig}");
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "knightwatch: interrupted\n"
        );
        assert!(
            !fs::read_to_string(dir.path().join("calls"))
                .unwrap()
                .contains("--json state")
        );
    }
}

#[test]
fn check_reports_saved_verdicts_for_the_exact_head_and_lists_history() {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), "ok");
    let pr = pr();
    let first = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    let review = finalize(&pr, &first, AT).unwrap().0;
    let review_code = knightwatch::print_result(&review);
    assert_eq!(review_code, 0);
    assert_eq!(review["pending"], json!(["tidy imports", "rename field"]));
    assert!(Path::new(review["report"].as_str().unwrap()).is_absolute());
    let html = fs::read_to_string(first.join("report.html")).unwrap();
    assert!(html.contains(">APPROVED</h1>"));
    assert!(html.contains("<li>tidy imports</li>"));
    assert!(!html.contains("Guidance"));
    let plan = knightwatch::plan::Plan::read(&first).unwrap();
    assert!(plan.guidance.is_none());
    assert!(plan.steps().iter().all(|step| step != "guidance"));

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
            "findings": review["findings"],
            "reviews": [{"sha": HEAD, "verdict": "APPROVED", "at": AT, "report": review["report"]}],
        })
    );
    let (code, next_head) = check(NEXT);
    assert_eq!(code, 1);
    assert_eq!(next_head["verdict"], "NOT APPROVED");
    assert_eq!(next_head["reasons"][0]["code"], "no_review");
    assert_eq!(next_head["reviews"], same_head["reviews"]);

    let later = finished_review(dir.path(), &pr, "20261204T094000Z-cccc", None);
    fs::write(later.join("accepted/aggregator.md"), CHANGE_REQUESTED).unwrap();
    let later_review = finalize(&pr, &later, "2026-12-04T09:40:00Z").unwrap().0;
    let review_code = knightwatch::print_result(&later_review);
    assert_eq!(review_code, 1);
    let (code, checked) = check(HEAD);
    assert_eq!(code, review_code);
    assert_eq!(checked["reasons"], later_review["reasons"]);
    assert_eq!(checked["findings"], later_review["findings"]);
    assert!(Path::new(checked["findings"].as_str().unwrap()).ends_with("accepted/aggregator.md"));
    assert_eq!(next_head["findings"], Value::Null);
    assert_eq!(checked["reviews"][0]["report"], later_review["report"]);
    assert_eq!(checked["reviews"][1]["report"], review["report"]);
}

#[test]
fn incomplete_review_is_listed_but_cannot_be_an_incremental_baseline() {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), "ok");
    let mut pr = pr();
    let first = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    finalize(&pr, &first, AT).unwrap();
    pr.head_sha = NEXT.into();
    let next = finished_review(dir.path(), &pr, "20261204T093500Z-bbbb", None);
    fs::remove_file(next.join("accepted/critic-shape.md")).unwrap();
    let incomplete = finalize(&pr, &next, "2026-12-04T09:35:00Z").unwrap().0;
    assert_eq!(incomplete["reasons"][0]["code"], "review_incomplete");
    assert!(next.join("accepted/aggregator.md").exists());

    let shown = invoke(&bin(), dir.path(), NEXT, &["check", URL]);
    assert_eq!(shown.code, 1);
    let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
    assert_eq!(shown["reviews"].as_array().unwrap().len(), 2);
    assert_eq!(shown["reviews"][0]["sha"], NEXT);
    assert_eq!(shown["reviews"][0]["verdict"], "NOT APPROVED");

    let history = History::load(dir.path(), pr.pr_url().unwrap()).unwrap();
    let earlier = history.earlier().unwrap();
    assert_eq!(earlier.len(), 1, "{earlier:?}");
    assert_eq!(earlier[0].sha, HEAD);
    println!("check lists the incomplete review; the baseline remains {HEAD}");
}

#[test]
fn a_comment_that_cant_be_written_leaves_the_verdict_saved() {
    let dir = tempfile::tempdir().unwrap();
    let pr = pr();
    let folder = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    fs::create_dir(folder.join("comment.md")).unwrap();
    let result = finalize(&pr, &folder, AT).unwrap().0;
    assert_eq!(result["verdict"], "APPROVED");
    assert!(folder.join("verdict.json").is_file());
    let left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn report_renders_markdown_and_escapes_raw_html_and_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let pr = pr();
    let guidance = "\nrun cargo test in cli/\n<echo> & \"keep  spacing\"";
    let folder = finished_review_with_guidance(
        dir.path(),
        &pr,
        "20261204T093000Z-aaaa",
        None,
        Some(guidance),
    );
    fs::write(
        folder.join("accepted/aggregator.md"),
        "## Widget checks\n\n- Tested the **constructor**.\n\n<script>alert('block')</script>\n\nInline <script>alert('inline')</script>.\n\nVERDICT: APPROVE — pending: tidy <imports>\n",
    ).unwrap();
    let (result, comment) = finalize(&pr, &folder, AT).unwrap();
    assert_eq!(result["verdict"], "APPROVED");
    // The comment keeps the pending items, without the editor's raw line.
    let comment = comment.unwrap();
    assert!(
        comment.contains("\n**Pending items:** tidy &lt;imports>\n"),
        "{comment}"
    );
    assert!(!comment.contains("VERDICT:"));
    let html = fs::read_to_string(folder.join("report.html")).unwrap();
    for snippet in [
        ">APPROVED</h1>",
        "<li>tidy &lt;imports&gt;</li>",
        r#"<a href="https://github.com/acme/widgets/pull/7">"#,
        HEAD,
        "Guidance: PASSED",
        "<code>\nrun cargo test in cli/\n&lt;echo&gt; &amp; &quot;keep  spacing&quot;</code>",
        "<h2>Widget checks</h2>",
        "<li>Tested the <strong>constructor</strong>.</li>",
        "&lt;script&gt;alert('block')&lt;/script&gt;",
        "&lt;script&gt;alert('inline')&lt;/script&gt;",
    ] {
        assert!(html.contains(snippet), "missing {snippet:?} in {html}");
    }
    assert!(!html.contains("<script"));
    println!(
        "{} · Guidance: PASSED · script tags rendered as text",
        result["verdict"]
    );
}

#[test]
fn verdict_requires_each_approval_condition_even_when_the_sous_says_done() {
    let dir = tempfile::tempdir().unwrap();
    let pr = pr();
    let guidance = Some("run cargo test");
    for (index, (step, output, expected, detail)) in [
        (
            "aggregator",
            Some(CHANGE_REQUESTED),
            "needs_changes",
            "final editor",
        ),
        ("aggregator", None, "review_incomplete", "aggregator"),
        ("intent", None, "review_incomplete", "intent"),
        ("shape", None, "review_incomplete", "shape"),
        ("critic-shape", None, "review_incomplete", "critic-shape"),
        ("guidance", None, "review_incomplete", "guidance"),
        (
            "guidance",
            Some("Tests failed.\nRESULT: FAILED\n"),
            "guidance_failed",
            "guided tests",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let folder = finished_review_with_guidance(
            dir.path(),
            &pr,
            &format!("20261204T09300{index}Z-aaaa"),
            None,
            guidance,
        );
        fs::write(folder.join("result.json"), r#"{"done":true}"#).unwrap();
        let accepted = folder.join(format!("accepted/{step}.md"));
        match output {
            Some(text) => fs::write(accepted, text).unwrap(),
            None => fs::remove_file(accepted).unwrap(),
        }
        let result = finalize(&pr, &folder, AT).unwrap().0;
        assert_eq!(result["verdict"], "NOT APPROVED", "{result}");
        let reasons = result["reasons"].as_array().unwrap();
        assert_eq!(reasons.len(), 1, "{result}");
        assert_eq!(reasons[0]["code"], expected, "{result}");
        assert!(
            reasons[0]["message"].as_str().unwrap().contains(detail),
            "{result}"
        );
        let html = fs::read_to_string(folder.join("report.html")).unwrap();
        for snippet in [">NOT APPROVED</h1>", "<h2>Reasons</h2>", detail] {
            assert!(html.contains(snippet), "missing {snippet:?} in {html}");
        }
        if expected == "guidance_failed" {
            assert!(html.contains("<h2>Guidance: FAILED</h2>"));
        }
        let mut saved: Value =
            serde_json::from_str(&fs::read_to_string(folder.join("verdict.json")).unwrap())
                .unwrap();
        assert_eq!(saved.as_object_mut().unwrap().remove("at"), Some(json!(AT)));
        assert_eq!(
            saved.as_object_mut().unwrap().remove("guidance"),
            Some(json!(guidance))
        );
        assert_eq!(
            saved.as_object_mut().unwrap().remove("base"),
            Some(json!("main"))
        );
        assert_eq!(
            saved.as_object_mut().unwrap().remove("whole_pr"),
            Some(json!(true))
        );
        assert_eq!(saved, result);
        println!("{expected} {detail}: {}", reasons[0]);
    }
}

#[test]
fn help_and_version_are_plain_text() {
    let help = run("ok", &["--help"]).stdout;
    for args in [vec![], vec!["-h"], vec!["help"]] {
        let r = run("ok", &args);
        assert_eq!((r.code, &r.stdout), (0, &help));
    }
    assert!(help.contains("knightwatch review pr URL"));
    assert!(help.contains("knightwatch review branch [--head COMMIT]"));
    assert!(!help.contains("knightwatch accept") && !help.contains("knightwatch prompt"));
    for code in [
        "needs_changes",
        "guidance_failed",
        "review_incomplete",
        "no_review",
    ] {
        assert!(help.contains(&format!("\n  {code} ")), "{code}");
    }
    for line in help.lines() {
        assert!(line.chars().count() <= 80, "{line:?}");
    }
    assert!(fails(&run("ok", &["frobnicate"])).contains("knightwatch --help"));
    let r = run("ok", &["--version"]);
    let build = option_env!("KNIGHTWATCH_BUILD_NUMBER").unwrap_or("local");
    let version = format!("knightwatch {} ({build})\n", env!("CARGO_PKG_VERSION"));
    assert_eq!((r.code, r.stdout), (0, version));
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
        has_pr: true,
    };
    assert_eq!(r.stdout, assemble("aggregator", &facts).unwrap());
}

/// `knightwatch status`, answered by `fake_gh`'s `api graphql` arm.
mod status {
    use super::*;

    const B: &str = "https://github.com/acme/widgets/pull/8";

    /// An open, mergeable PR as the status query asks GraphQL for it, with
    /// `checks` on its head and `fields` set over that.
    fn pr(checks: Value, fields: Value) -> Value {
        let page =
            |nodes: Value| json!({"totalCount": nodes.as_array().unwrap().len(), "nodes": nodes});
        let mut pr = json!({
            "title": "Add widgets", "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE",
            "headRefOid": HEAD, "baseRefName": "main", "mergedAt": null, "labels": page(json!([])),
            "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": page(checks)}}}]},
        });
        for (k, v) in fields.as_object().unwrap() {
            pr[k] = if k == "labels" {
                page(v.clone())
            } else {
                v.clone()
            };
        }
        json!({"pullRequest": pr})
    }

    fn check(name: &str, status: &str, conclusion: Value) -> Value {
        json!({"name": name, "status": status, "conclusion": conclusion})
    }

    /// A commit status, from hosted knightwatch's account unless `creator`.
    fn commit_status(context: &str, state: &str, creator: &str) -> Value {
        json!({"name": context, "state": state, "creator": {"name": creator}})
    }

    fn hosted(state: &str) -> Value {
        json!([commit_status("knightwatch", state, "srosro")])
    }

    /// status of `urls` with `HOME` at `dir`; gh prints `response`, and
    /// fails if `fails`.
    fn status(dir: &Path, response: &Value, fails: bool, urls: &[&str]) -> (Run, Value) {
        fake_gh(dir, if fails { "graphql-fail" } else { "ok" });
        fs::write(dir.join("graphql"), response.to_string()).unwrap();
        let run = invoke(&bin(), dir, HEAD, &[&["status"], urls].concat());
        let out = serde_json::from_str(&run.stdout).unwrap_or(Value::Null);
        (run, out)
    }

    fn rows(dir: &Path, data: Value, urls: &[&str]) -> (Vec<Value>, String) {
        let (run, out) = status(dir, &json!({"data": data}), false, urls);
        assert_eq!(run.code, 0, "{}", run.stderr);
        (out["prs"].as_array().unwrap().clone(), run.stderr)
    }

    #[test]
    fn a_hosted_approval_with_passing_ci_is_ready_and_hosted_is_not_ci() {
        let checks = json!([
            check("test", "COMPLETED", json!("SUCCESS")),
            check("lint", "COMPLETED", json!("SKIPPED")),
            commit_status("knightwatch", "SUCCESS", "srosro")
        ]);
        // An unreadable saved review leaves cli null and the row as GitHub has it.
        let dir = tempfile::tempdir().unwrap();
        let saved = super::pr().dir(dir.path()).join(HEAD).join("r1");
        fs::create_dir_all(&saved).unwrap();
        fs::write(saved.join("verdict.json"), "{").unwrap();
        let data = json!({"p0": pr(checks, json!({})), "p1": pr(hosted("SUCCESS"), json!({}))});
        let (rows, stderr) = rows(dir.path(), data, &[URL, URL]);
        let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
        assert!(
            calls.starts_with("api graphql --hostname github.com -f query="),
            "{calls}"
        );
        assert!(
            stderr.starts_with(&format!("knightwatch: {URL}: couldn't parse")),
            "{stderr}"
        );
        assert_eq!(
            rows[0],
            json!({"url": URL, "title": "Add widgets", "state": "open", "head": HEAD, "base": "main",
                "labels": [], "ci": {"state": "passing", "failing": [], "pending": []},
                "hosted": "APPROVED", "cli": null, "ready_to_merge": true, "not_ready": [], "merged_at": null,
                "error": null})
        );
        // The hosted status alone is no CI.
        assert_eq!(rows[1]["ci"]["state"], "none");
        assert_eq!(rows[1]["ready_to_merge"], true);
    }

    #[test]
    fn every_reason_is_listed_in_order_and_a_cli_approval_never_counts() {
        let home = tempfile::tempdir().unwrap();
        let folder = finished_review(home.path(), &super::pr(), "20261204T093000Z-aaaa", None);
        finalize(&super::pr(), &folder, AT).unwrap();
        let mixed = json!([
            check("build", "COMPLETED", json!("FAILURE")),
            check("test", "IN_PROGRESS", Value::Null),
            commit_status("deploy", "EXPECTED", "ci-bot"),
            commit_status("knightwatch", "PENDING", "srosro")
        ]);
        let other = json!([commit_status("knightwatch", "SUCCESS", "mallory")]);
        let data = json!({
            "p0": pr(mixed, json!({"mergeable": "CONFLICTING", "labels": [{"name": "needs-owner-ok"}]})),
            "p1": pr(hosted("SUCCESS"), json!({"isDraft": true})),
            "p2": pr(hosted("SUCCESS"), json!({"state": "CLOSED"})),
            "p3": pr(hosted("ERROR"), json!({"state": "MERGED", "mergeable": "UNKNOWN", "mergedAt": "2026-12-04T09:30:00Z"})),
            "p4": pr(other, json!({"mergeable": "UNKNOWN"})),
        });
        let (rows, _) = rows(home.path(), data, &[URL, B, B, B, B]);
        assert_eq!(
            rows[0]["ci"],
            json!({"state": "failing", "failing": ["build"], "pending": ["test", "deploy"]})
        );
        assert_eq!(
            (&rows[0]["hosted"], &rows[0]["cli"]),
            (&json!("PENDING"), &json!("APPROVED"))
        );
        let reasons: Vec<String> = rows.iter().map(|r| r["not_ready"].to_string()).collect();
        assert_eq!(
            reasons,
            [
                r#"["ci_failing","ci_pending","hosted_not_approved","needs_owner_ok","conflict"]"#,
                r#"["draft"]"#,
                r#"["closed"]"#,
                r#"["merged","hosted_not_approved"]"#,
                r#"["hosted_not_approved","mergeable_unknown"]"#,
            ]
        );
        let states: Vec<_> = rows.iter().map(|r| r["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["open", "draft", "closed", "merged", "open"]);
        assert_eq!(rows[3]["hosted"], "NOT APPROVED");
        let merged_at: Vec<_> = rows.iter().map(|r| &r["merged_at"]).collect();
        let none = Value::Null;
        let at = json!("2026-12-04T09:30:00Z");
        assert_eq!(merged_at, [&none, &none, &none, &at, &none]);
        // A knightwatch status from anyone else is neither hosted's nor CI.
        assert_eq!(
            (&rows[4]["hosted"], &rows[4]["ci"]["state"]),
            (&Value::Null, &json!("none"))
        );
        assert!(rows.iter().all(|r| r["ready_to_merge"] == false));
    }

    #[test]
    fn a_truncated_or_missing_pr_is_an_error_row_beside_a_healthy_one() {
        let ok = pr(hosted("SUCCESS"), json!({}));
        let mut truncated = ok.clone();
        truncated["pullRequest"]["labels"]["totalCount"] = json!(101);
        let dir = tempfile::tempdir().unwrap();
        let (rows, _) = rows(
            dir.path(),
            json!({"p0": truncated, "p1": ok.clone()}),
            &[URL, B],
        );
        assert_eq!(rows[0]["error"]["code"], "github_unreadable");
        assert_eq!(rows[0]["merged_at"], Value::Null);
        assert_eq!(
            (&rows[0]["ready_to_merge"], &rows[0]["hosted"]),
            (&json!(false), &Value::Null)
        );
        assert_eq!(rows[1]["ready_to_merge"], true);

        // gh fails for the missing PR but still prints the others.
        let missing = json!({"data": {"p0": ok, "p1": {"pullRequest": null}},
            "errors": [{"type": "NOT_FOUND", "path": ["p1", "pullRequest"], "message": "Could not resolve"}]});
        let (run, out) = status(dir.path(), &missing, true, &[URL, B]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        assert_eq!(out["prs"][0]["ready_to_merge"], true);
        assert_eq!(out["prs"][1]["url"], B);
        assert_eq!(out["prs"][1]["error"]["code"], "not_found");
    }

    #[test]
    fn gh_failing_with_no_data_or_a_bad_url_exits_2() {
        let dir = tempfile::tempdir().unwrap();
        let (run, out) = status(dir.path(), &json!(null), true, &[URL]);
        assert_eq!((run.code, out), (2, Value::Null));
        // A bad URL among good ones stops the run before gh.
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = status(
            dir.path(),
            &json!({}),
            false,
            &[URL, "https://github.com/acme/../pull/1"],
        );
        assert_eq!(run.code, 2);
        assert!(!dir.path().join("calls").exists());
    }
}

#[test]
fn a_changes_only_review_is_never_reused_by_a_whole_pr_run() {
    let dir = tempfile::tempdir().unwrap();
    let pr = pr();
    let reuse = |whole_pr| {
        History::load(dir.path(), pr.pr_url().unwrap())
            .unwrap()
            .reusable(&pr, None, whole_pr)
            .map(|(_, folder)| folder.to_path_buf())
    };
    let whole = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    finalize(&pr, &whole, AT).unwrap();
    assert_eq!(
        (reuse(false), reuse(true)),
        (Some(whole.clone()), Some(whole))
    );

    let delta = finished_review(dir.path(), &pr, "20261204T093500Z-bbbb", None);
    let plan = delta.join("plan.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    saved["whole_pr"] = json!(false);
    fs::write(&plan, saved.to_string()).unwrap();
    finalize(&pr, &delta, "2026-12-04T09:35:00Z").unwrap();
    assert_eq!((reuse(true), reuse(false)), (None, Some(delta.clone())));

    // Saved before the field existed, when changes-only was the default;
    // a default cache hit finalizes it again.
    for file in ["plan.json", "verdict.json"] {
        let path = delta.join(file);
        let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        saved.as_object_mut().unwrap().remove("whole_pr");
        fs::write(&path, saved.to_string()).unwrap();
    }
    assert_eq!((reuse(true), reuse(false)), (None, Some(delta.clone())));
    finalize(&pr, &delta, "2026-12-04T09:35:00Z").unwrap();
    assert_eq!((reuse(true), reuse(false)), (None, Some(delta)));
}
