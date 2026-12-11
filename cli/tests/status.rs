//! `knightwatch status` against a fake `gh` whose answer is written before
//! the run.

mod common;

use knightwatch::review::finalize;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const A: &str = "https://github.com/acme/widgets/pull/7";
const B: &str = "https://github.com/acme/widgets/pull/8";

/// An open, mergeable PR as the status query asks GraphQL for it, with
/// `checks` on its head and `fields` set over that.
fn pr(checks: Value, fields: Value) -> Value {
    let page =
        |nodes: Value| json!({"totalCount": nodes.as_array().unwrap().len(), "nodes": nodes});
    let mut pr = json!({
        "title": "Add widgets", "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE",
        "headRefOid": HEAD, "baseRefName": "main", "labels": page(json!([])),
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

/// Runs status with `HOME` at `dir`, where the fake `gh` prints `response`
/// and exits with `code`; status's stderr is left in `dir/stderr`.
fn run(dir: &Path, response: &Value, code: i32, urls: &[&str]) -> (i32, Value) {
    fs::write(dir.join("out"), response.to_string()).unwrap();
    let gh = dir.join("gh");
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> {d}/calls\ncat {d}/out\necho 'gh: some error' >&2\nexit {code}\n",
        d = dir.display()
    );
    fs::write(&gh, script).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let out = Command::new(env!("CARGO_BIN_EXE_knightwatch"))
        .arg("status")
        .args(urls)
        .env("PATH", path)
        .env("HOME", dir)
        .output()
        .unwrap();
    fs::write(dir.join("stderr"), &out.stderr).unwrap();
    let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (out.status.code().unwrap(), json)
}

/// The rows of a run that GitHub fully answered.
fn rows(dir: &Path, data: Value, urls: &[&str]) -> Vec<Value> {
    let (code, out) = run(dir, &json!({"data": data}), 0, urls);
    assert_eq!(code, 0, "{out}");
    out["prs"].as_array().unwrap().clone()
}

fn check(name: &str, status: &str, conclusion: Value) -> Value {
    json!({"name": name, "status": status, "conclusion": conclusion})
}

fn status(context: &str, state: &str) -> Value {
    json!({"name": context, "state": state})
}

/// Hosted knightwatch's commit status alone.
fn hosted(state: &str) -> Value {
    json!([status("knightwatch", state)])
}

#[test]
fn a_hosted_approval_with_passing_ci_is_ready_and_hosted_is_not_ci() {
    let checks = json!([
        check("test", "COMPLETED", json!("SUCCESS")),
        check("lint", "COMPLETED", json!("SKIPPED")),
        status("knightwatch", "SUCCESS")
    ]);
    // An unreadable saved review leaves cli null and the row as GitHub has it.
    let dir = tempfile::tempdir().unwrap();
    let saved = dir
        .path()
        .join(".knightwatch/repos/acme/widgets/pr-7")
        .join(HEAD)
        .join("r1");
    fs::create_dir_all(&saved).unwrap();
    fs::write(saved.join("verdict.json"), "{").unwrap();
    let rows = rows(
        dir.path(),
        json!({"p0": pr(checks, json!({})), "p1": pr(hosted("SUCCESS"), json!({}))}),
        &[A, A],
    );
    let stderr = fs::read_to_string(dir.path().join("stderr")).unwrap();
    assert!(
        stderr.starts_with("knightwatch: https://github.com/acme/widgets/pull/7: couldn't parse"),
        "{stderr}"
    );
    assert_eq!(
        rows[0],
        json!({"url": A, "title": "Add widgets", "state": "open", "head": HEAD, "base": "main",
            "labels": [], "ci": {"state": "passing", "failing": [], "pending": []},
            "hosted": "APPROVED", "cli": null, "ready_to_merge": true, "not_ready": [], "error": null})
    );
    // The hosted status alone is no CI.
    assert_eq!(rows[1]["ci"]["state"], "none");
    assert_eq!(rows[1]["ready_to_merge"], true);
}

#[test]
fn every_reason_is_listed_in_order_and_a_cli_approval_never_counts() {
    let home = tempfile::tempdir().unwrap();
    let target = common::pr(HEAD, "unused");
    let folder = common::finished_review(home.path(), &target, "20261204T093000Z-aaaa", None);
    finalize(&target, &folder, common::AT).unwrap();
    let mixed = json!([
        check("build", "COMPLETED", json!("FAILURE")),
        check("test", "IN_PROGRESS", Value::Null),
        status("deploy", "EXPECTED"),
        status("knightwatch", "PENDING")
    ]);
    let data = json!({
        "p0": pr(mixed, json!({"mergeable": "CONFLICTING", "labels": [{"name": "needs-owner-ok"}]})),
        "p1": pr(hosted("SUCCESS"), json!({"isDraft": true})),
        "p2": pr(hosted("SUCCESS"), json!({"state": "CLOSED"})),
        "p3": pr(hosted("ERROR"), json!({"state": "MERGED", "mergeable": "UNKNOWN"})),
    });
    let rows = rows(home.path(), data, &[A, B, B, B]);
    assert_eq!(
        rows[0]["ci"],
        json!({"state": "failing", "failing": ["build"], "pending": ["test", "deploy"]})
    );
    assert_eq!(
        (&rows[0]["hosted"], &rows[0]["cli"]),
        (&json!("REVIEWING"), &json!("APPROVED"))
    );
    let reasons: Vec<String> = rows.iter().map(|r| r["not_ready"].to_string()).collect();
    assert_eq!(
        reasons,
        [
            r#"["ci_failing","ci_pending","hosted_not_approved","needs_owner_ok","conflict"]"#,
            r#"["draft"]"#,
            r#"["closed"]"#,
            r#"["merged","hosted_not_approved","mergeable_unknown"]"#,
        ]
    );
    let states: Vec<_> = rows.iter().map(|r| r["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["open", "draft", "closed", "merged"]);
    assert_eq!(rows[3]["hosted"], "NOT_APPROVED");
    assert!(rows.iter().all(|r| r["ready_to_merge"] == false));
}

#[test]
fn a_truncated_or_missing_pr_is_an_error_row_beside_a_healthy_one() {
    let ok = pr(hosted("SUCCESS"), json!({}));
    let mut truncated = ok.clone();
    truncated["pullRequest"]["labels"]["totalCount"] = json!(101);
    let dir = tempfile::tempdir().unwrap();
    let rows = rows(
        dir.path(),
        json!({"p0": truncated, "p1": ok.clone()}),
        &[A, B],
    );
    assert_eq!(rows[0]["error"]["code"], "github_unreadable");
    assert_eq!(
        (&rows[0]["ready_to_merge"], &rows[0]["hosted"]),
        (&json!(false), &Value::Null)
    );
    assert_eq!(rows[1]["ready_to_merge"], true);

    // gh fails for the missing PR but still prints the others.
    let missing = json!({"data": {"p0": ok, "p1": {"pullRequest": null}},
        "errors": [{"type": "NOT_FOUND", "path": ["p1", "pullRequest"], "message": "Could not resolve"}]});
    let (code, out) = run(dir.path(), &missing, 1, &[A, B]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["prs"][0]["ready_to_merge"], true);
    assert_eq!(out["prs"][1]["url"], B);
    assert_eq!(out["prs"][1]["error"]["code"], "not_found");
}

#[test]
fn gh_failing_with_no_data_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(run(dir.path(), &json!(null), 1, &[A]), (2, Value::Null));
    // A bad URL among good ones stops the run before gh.
    fs::remove_file(dir.path().join("calls")).unwrap();
    let bad = [A, "https://github.com/acme/../pull/1"];
    assert_eq!(run(dir.path(), &json!({}), 0, &bad).0, 2);
    assert!(!dir.path().join("calls").exists());
}
