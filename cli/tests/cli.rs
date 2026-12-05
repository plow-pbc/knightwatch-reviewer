//! The binary, with a fake `gh` first on PATH.

mod common;

use common::{AT, finished_review, finished_review_with_guidance};
use knightwatch::github::{Check, CheckState, Ci};
use knightwatch::pr::{Pr, PrUrl};
use knightwatch::prompts::{Facts, assemble};
use knightwatch::review::finalize;
use knightwatch::storage::History;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#,
        log = dir.join("calls").display(),
        merge_args = dir.join("merge-args").display(),
        merge_pid = dir.join("merge-pid").display(),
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

fn merge_fixture(mode: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), mode);
    let pr = pr();
    let folder = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    assert_eq!(
        finalize(&pr, &folder, AT, &Ci::Read(vec![])).unwrap().0["verdict"],
        "APPROVED"
    );
    dir
}

#[test]
fn merge_skips_gh_merge_when_the_latest_head_has_no_approval() {
    let dir = merge_fixture("ok");
    let pr = pr();
    let rejected = finished_review(dir.path(), &pr, "20261204T093500Z-bbbb", None);
    finalize(&pr, &rejected, AT, &failed_ci()).unwrap();
    for (head, reason) in [(NEXT, "no_review"), (HEAD, "ci_failed")] {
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
        format!("pr view {URL} --json headRefOid\n").repeat(2)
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
fn ctrl_c_stops_a_stalled_gh_merge() {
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
    let interrupted = signal("-INT", cli.id());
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
    assert!(interrupted && gh_stopped, "Ctrl-C left fake gh running");
    assert_eq!(out.status.code(), Some(2));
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

#[test]
fn check_reports_saved_verdicts_for_the_exact_head_and_lists_history() {
    let dir = tempfile::tempdir().unwrap();
    fake_gh(dir.path(), "ok");
    let pr = pr();
    let first = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    let ci = Ci::Read(vec![]);
    let review = finalize(&pr, &first, AT, &ci).unwrap().0;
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
    fs::write(
        later.join("accepted/aggregator.md"),
        "Change requested.\nVERDICT: COMMENT\n",
    )
    .unwrap();
    let later_review = finalize(&pr, &later, "2026-12-04T09:40:00Z", &ci)
        .unwrap()
        .0;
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
    finalize(&pr, &first, AT, &Ci::Read(vec![])).unwrap();
    pr.head_sha = NEXT.into();
    let next = finished_review(dir.path(), &pr, "20261204T093500Z-bbbb", None);
    fs::remove_file(next.join("accepted/critic-shape.md")).unwrap();
    let incomplete = finalize(&pr, &next, "2026-12-04T09:35:00Z", &Ci::Read(vec![]))
        .unwrap()
        .0;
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
fn a_comment_that_cant_be_written_leaves_the_verdict_saved() {
    let dir = tempfile::tempdir().unwrap();
    let pr = pr();
    let folder = finished_review(dir.path(), &pr, "20261204T093000Z-aaaa", None);
    fs::create_dir(folder.join("comment.md")).unwrap();
    let result = finalize(&pr, &folder, AT, &Ci::Read(vec![])).unwrap().0;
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
    let result = finalize(&pr, &folder, AT, &Ci::Read(vec![])).unwrap().0;
    assert_eq!(result["verdict"], "APPROVED");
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
            &Ci::Unreadable("gh pr checks <failed>".into()),
            "ci_unreadable",
            "CI could not be read: gh pr checks <failed>",
        ),
        ("guidance", None, &clear, "review_incomplete", "guidance"),
        (
            "guidance",
            Some("Tests failed.\nRESULT: FAILED\n"),
            &clear,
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
        fs::write(folder.join("result.json"), r#"{"done":true,"gave_up":[]}"#).unwrap();
        if !step.is_empty() {
            let accepted = folder.join(format!("accepted/{step}.md"));
            match output {
                Some(text) => fs::write(accepted, text).unwrap(),
                None => fs::remove_file(accepted).unwrap(),
            }
        }
        let result = finalize(&pr, &folder, AT, ci).unwrap().0;
        assert_eq!(result["verdict"], "NOT APPROVED", "{result}");
        let reasons = result["reasons"].as_array().unwrap();
        assert_eq!(reasons.len(), 1, "{result}");
        assert_eq!(reasons[0]["code"], expected, "{result}");
        assert!(
            reasons[0]["message"].as_str().unwrap().contains(detail),
            "{result}"
        );
        let html = fs::read_to_string(folder.join("report.html")).unwrap();
        let html_detail = match ci {
            Ci::Unreadable(_) => "CI could not be read: gh pr checks &lt;failed&gt;",
            _ => detail,
        };
        for snippet in [">NOT APPROVED</h1>", "<h2>Reasons</h2>", html_detail] {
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
    assert!(help.contains("knightwatch review URL"));
    assert!(!help.contains("knightwatch accept") && !help.contains("knightwatch prompt"));
    for code in [
        "needs_changes",
        "ci_failed",
        "guidance_failed",
        "ci_unreadable",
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
