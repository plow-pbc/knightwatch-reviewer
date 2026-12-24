//! `review` against a fixture repository and a fake `kitchen`: the review
//! folder it plans, the kitchen it opens, and what it leaves behind when it
//! finishes, passes its deadline or is interrupted.

mod common;

use common::script;
use knightwatch::kitchen::Kitchen;
use knightwatch::plan::Plan;
use knightwatch::review;
use knightwatch::storage::History;
use knightwatch::target::Target;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const URL: &str = "https://github.com/acme/widgets/pull/7";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=F", "-c", "user.email=f@example.com"])
        .args(args)
        .output()
        .unwrap();
    // Only the subcommand: an argument may be a URL with credentials.
    assert!(out.status.success(), "git {} failed", args[0]);
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A `gh` that knows only the PR's head: CI reads as unreadable.
fn head_only_gh(head: &str) -> impl Fn(&[&str]) -> Result<String, String> + '_ {
    move |args| match args[..2] {
        ["pr", "view"] => Ok(format!(r#"{{"headRefOid":"{head}","baseRefName":"main"}}"#)),
        _ => Err("no gh in this test".into()),
    }
}

/// A repository standing in for GitHub with PR 7 on it, a home folder, and
/// a fake `kitchen` keeping its state in `kitchen/`.
struct Fx {
    _root: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    home: PathBuf,
    /// The fake's `KITCHEN_HOME`.
    kh: PathBuf,
    head: String,
}

/// The folder the `n`th kitchen call ran in.
fn ran_in(fx: &Fx, n: usize) -> PathBuf {
    let calls = fs::read_to_string(fx.kh.join("calls")).unwrap();
    calls
        .lines()
        .nth(n)
        .unwrap()
        .split('|')
        .next()
        .unwrap()
        .into()
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let origin = root.join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "--initial-branch=main"]);
        fs::write(origin.join("a.txt"), "one\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "--quiet", "-m", "base"]);
        let lines: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        fs::write(origin.join("b.txt"), lines).unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "--quiet", "-m", "Add b"]);
        let head = git(&origin, &["rev-parse", "HEAD"]);
        git(&origin, &["update-ref", "refs/pull/7/head", &head]);
        git(&origin, &["reset", "--quiet", "--hard", "HEAD~1"]);
        let (home, kh) = (root.join("home"), root.join("kitchen"));
        fs::create_dir(&home).unwrap();
        fs::create_dir(&kh).unwrap();
        let (k, bin) = (kh.display(), root.join("bin"));
        fs::create_dir(&bin).unwrap();
        script(
            &bin.join("kitchen"),
            &format!(
                r#"#!/bin/sh
echo "$(pwd -P)|$KITCHEN_INSTANCE|$*" >> "{k}/calls"
case "$1" in
  --version) echo "kitchen 0.1.0 (29)" ;;
  open) pwd -P > "{k}/cwd"; cp .kitchen.json "{k}/opened-with.json"; mkdir -p "{k}/wiki/rev" "{k}/locks"; : > "{k}/locks/rev.lock"
        if [ "$(cat "{k}/stall" 2>/dev/null)" = open ]; then exec sleep 30; fi
        if [ -f "{k}/open-fails" ]; then echo "ERR_KITCHEN sous can't take tickets" >&2; exit 1; fi
        echo '{{"agent":"sous","wiki_created":"{k}/wiki/rev"}}' ;;
  ls) printf '{{"kitchens":[{{"id":"other","cwd":"/elsewhere"}},{{"id":"rev","cwd":"%s"}}]}}\n' "$(cat "{k}/cwd")" ;;
  ticket) if [ "$(cat "{k}/stall" 2>/dev/null)" = ticket ]; then exec sleep 30; fi
          folder=$(cat "{k}/cwd")
          if [ -x "{k}/sous" ]; then "{k}/sous" "$folder" || exit 1; fi
          if [ -f "{k}/finish" ]; then echo '{{"done":true}}' > "$folder/result.json"; fi
          echo '{{}}' ;;
  close) n=$(cat "{k}/close-keeps" 2>/dev/null || echo 0)
         if [ "$n" -gt 0 ]; then echo $((n - 1)) > "{k}/close-keeps"
           echo '{{"closed":true,"deleted":false,"warnings":["The kitchen wasn'"'"'t deleted: an agent may still be running."]}}'
         else echo '{{"closed":true,"deleted":true}}'; fi ;;
  status) cat "{k}/status" 2>/dev/null || echo '{{"agents":[]}}' ;;
  *) echo "unexpected kitchen $*" >&2; exit 1 ;;
esac
"#
            ),
        );
        script(
            &bin.join("gh"),
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{k}/gh-calls"
h=$(git -C "{origin}" rev-parse refs/pull/7/head)
b=$(cat "{k}/base" 2>/dev/null || echo main)
case "$1 $2" in
  "pr view") if [ "$5" != headRefOid,baseRefName ]; then
               printf '{{"title":"Add b","body":"%s","author":{{"login":"octo"}},"headRefOid":"%s","baseRefName":"%s"}}\n' "${{KW_FIXTURE_PR_BODY:-Adds b.}}" "$h" "$b"
             else
               if [ -f "{k}/push-after-kitchen" ] && [ -s "{k}/cwd" ] &&
                  [ -f "$(cat "{k}/cwd")/result.json" ]; then
                 h=$(cat "{k}/push-after-kitchen")
               fi
               printf '{{"headRefOid":"%s","baseRefName":"%s"}}\n' "$h" "$b"
             fi ;;
  "repo view") printf '{{"visibility":"PRIVATE","defaultBranchRef":{{"name":"%s"}}}}\n' "$(cat "{k}/default" 2>/dev/null || echo main)" ;;
  # A red check, which knightwatch must never read.
  "pr checks") touch "{k}/checks-read"
               echo '[{{"name":"test","state":"FAILURE","bucket":"fail"}}]' ;;
  "api --paginate") cat "{k}/comments" 2>/dev/null || echo '[[]]' ;;
  "api user") echo me ;;
  # As gh answers for a user who is no collaborator.
  "api repos/acme/widgets/collaborators/stranger/permission") echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  "api -X")
    if [ -f "{k}/post-fails" ]; then echo 'HTTP 403: Resource not accessible' >&2; exit 1; fi
    printf '%s\n' "$*" > "{k}/posted"
    echo "$3 $4" >> "{k}/posts"
    echo https://github.com/acme/widgets/pull/7#issuecomment-5 ;;
  *) exit 1 ;;
esac
"#,
                origin = origin.display(),
            ),
        );
        Fx {
            _root: tmp,
            root,
            origin,
            home,
            kh,
            head,
        }
    }

    fn pr(&self) -> Target {
        common::pr(&self.head, &format!("file://{}", self.origin.display()))
    }

    fn kitchen(&self) -> Kitchen {
        Kitchen {
            program: self.root.join("bin/kitchen"),
            root: self.kh.clone(),
        }
    }

    fn run(&self, deadline: Duration, stop: &Arc<AtomicBool>) -> Result<review::Finished, String> {
        review::run(
            &self.pr(),
            &self.home,
            &head_only_gh(&self.head),
            &self.kitchen(),
            review::Options {
                guidance: None,
                whole_pr: true,
                deadline,
            },
            stop,
        )
    }

    fn opens(&self) -> usize {
        self.calls()
            .iter()
            .filter(|c| *c == "open --detach")
            .count()
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.kh.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.splitn(3, '|').nth(2).unwrap().to_string())
            .collect()
    }

    fn command(&self) -> Command {
        let bin = self.root.join("bin");
        let mut command = Command::new(env!("CARGO_BIN_EXE_knightwatch"));
        command
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("KITCHEN_HOME", &self.kh)
            .env("KITCHEN_INSTANCE", "/the/callers/kitchen")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}.insteadOf", self.origin.display()),
            )
            .env("GIT_CONFIG_VALUE_0", "https://github.com/acme/widgets.git");
        command
    }

    fn answer(&self, args: &[&str], body: &str) -> Value {
        let out = self
            .command()
            .args(args)
            .env("KW_FIXTURE_PR_BODY", body)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn install_approving_sous(&self) {
        script(
            &self.kh.join("sous"),
            &format!(
                r#"#!/bin/sh
set -eu
folder="$1"
kw="{}"
if [ -f "$folder/prompts/guidance.md" ]; then
  echo 'Tests passed.' > "$folder/out/guidance-a1.md"
  if retry=$("$kw" accept "$folder" guidance 1); then exit 1; else [ "$?" -eq 1 ]; fi
  case "$retry" in 'retry: '*RESULT*) ;; *) exit 1 ;; esac
  printf 'Tests passed.\nRESULT: PASSED\n' > "$folder/out/guidance-a2.md"
  "$kw" accept "$folder" guidance 2
fi
# Codex sessions as the cooks left them: by the worktree they ran in and
# the output file their ticket named.
worktree=$(sed -n 's/^  "worktree": "\([^"]*\)".*/\1/p' "$folder/plan.json")
# What the cooks would read, kept past the worktree.
cp -R "$worktree/.codex-scratch" "$folder/staged"
# A test's hook, run mid-review.
if [ -x "{k}/during" ]; then "{k}/during"; fi
sessions="$HOME/.codex/sessions/2026/12/04"
mkdir -p "$sessions"
session() {{
  {{ printf '{{"type":"session_meta","payload":{{"cwd":"%s"}}}}\n' "$1"
    printf '{{"type":"turn_context","payload":{{"model":"gpt-6.2-sol","effort":"low"}}}}\n'
    printf '{{"type":"response_item","payload":{{"role":"user","content":[{{"text":"write %s"}}]}}}}\n' "$folder/out/$2.md"
    printf '{{"type":"turn_context","payload":{{"model":"%s","effort":"%s"}}}}\n' "$3" "$4"
  }} > "$sessions/rollout-$2-$(basename "$1").jsonl"
}}
session "$worktree" intent-a1 gpt-6.1-sol medium
session "$worktree" aggregator-a1 gpt-6.1-sol xhigh
# Another review's cook, and a session older than this review.
session /elsewhere shape-a1 gpt-6-luna high
session "$worktree" copy-a1 gpt-6-luna high
touch -t 202001010000 "$sessions/rollout-copy-a1-$(basename "$worktree").jsonl"
# Kitchen knows what shape's cook was hired with.
echo '{{"agents":[{{"name":"shape-a2","model":null,"effort":null}},{{"name":"shape-a1","model":"gpt-6.1-sol","effort":"medium"}}]}}' > "{k}/status"
if [ -f "$folder/prompts/intent.md" ]; then
  printf 'Inferred intent: Add b.\nMinimal fix estimate: 3 net LOC\nSmaller fix sketch: Add the file.\n' > "$folder/out/intent-a1.md"
  "$kw" accept "$folder" intent 1
fi
# A test's step whose cook never starts.
skip=$(cat "{k}/never-starts" 2>/dev/null || true)
if [ -n "$skip" ]; then
  for a in 1 2; do
    case $skip in copy) printf 'Read the copy.\n\nNo probes.\n' > "$folder/out/$skip-a$a.md"
      session "$worktree" copy-a$a gpt-6.2-sol high ;; esac
    echo 'tmux: create window failed: fork failed' > "$folder/out/$skip-a$a.ended.txt"
    "$kw" accept "$folder" "$skip" $a --ended || true
  done
  "$kw" accept "$folder" "$skip" --gave-up
fi
# A test's specialist whose model refuses the role in its answer.
refuses=$(cat "{k}/refuses" 2>/dev/null || true)
for step in contract-drift copy data-integrity security shape tests; do
  if [ "$step" != "$skip" ] && [ -f "$folder/prompts/$step.md" ]; then
    if [ "$step" = "$refuses" ]; then
      echo "I can't perform vulnerability discovery on this code." > "$folder/out/$step-a1.md"
    else
      echo 'No probes.' > "$folder/out/$step-a1.md"
    fi
    "$kw" accept "$folder" "$step" 1
  fi
done
printf 'The change is ready.\n\nVERDICT: APPROVE\n' > "$folder/out/aggregator-a1.md"
"$kw" accept "$folder" aggregator 1
echo '{{"done":true}}' > "$folder/result.json"
"#,
                env!("CARGO_BIN_EXE_knightwatch"),
                k = self.kh.display(),
            ),
        );
    }

    fn pr_folder(&self) -> PathBuf {
        self.home.join(".knightwatch/repos/acme/widgets/pr-7")
    }

    /// The kitchen was closed by its ID, and no lock, wiki, worktree or
    /// fetched ref is left.
    fn assert_closed_and_clean(&self) {
        let calls = self.calls();
        assert_eq!(calls.last().unwrap(), "close --kitchen-id rev", "{calls:?}");
        assert!(!self.kh.join("locks/rev.lock").exists());
        assert!(!self.kh.join("wiki/rev").exists());
        let clone = self.home.join(".knightwatch/work/acme/widgets/clone");
        assert_eq!(git(&clone, &["worktree", "list"]).lines().count(), 1);
        assert_eq!(git(&clone, &["for-each-ref", "refs/knightwatch/"]), "");
        assert!(
            !self
                .home
                .join(".knightwatch/work/acme/widgets/pr-7")
                .exists()
        );
    }
}

#[test]
fn review_and_check_agree_and_a_rereview_reuses_the_intent_and_budget() {
    let mut fx = Fx::new();
    let url = URL.to_string();
    fx.install_approving_sous();
    let first = fx.answer(&["review", "pr", &url], "Adds b.");
    let checked = fx.answer(&["check", &url], "Adds b.");
    assert_eq!(first["verdict"], "APPROVED");
    assert_eq!(checked["verdict"], first["verdict"]);
    assert!(checked.get("comment").is_none());
    // The first review creates the PR's comment.
    let posted = fs::read_to_string(fx.kh.join("posted")).unwrap();
    assert_eq!(
        first["comment"],
        "https://github.com/acme/widgets/pull/7#issuecomment-5"
    );
    assert!(posted.starts_with(&format!(
        "api -X POST repos/acme/widgets/issues/7/comments -f body=<!-- knightwatch-cli:review -->\n## knightwatch: APPROVED\n\nReviewed commit {}.",
        fx.head
    )));
    // The final review, then each other step's output, collapsed.
    assert!(posted.contains(
        "The change is ready.\n\n<details><summary>intent</summary>\n\nInferred intent: Add b."
    ));
    assert!(posted.contains("<details><summary>shape</summary>\n\nNo probes.\n\n</details>"));
    assert!(posted.ends_with(
        "</details>\n\n---\n<sub>A local review by the knightwatch CLI, run with this account's gh login.</sub>\n --jq .html_url\n"
    ));
    assert!(
        first["findings"]
            .as_str()
            .unwrap()
            .ends_with("accepted/aggregator.md")
    );
    assert_eq!(checked["findings"], first["findings"]);
    // What the PR changed, near the top: the comment, the report and the JSON.
    let about = "**Size:** 1 file · code +0 −0 · tests +0 −0 · docs +30 −0 · other +0 −0\n\n📐 Complexity budget: expected +3 net LOC · actual +30 · budget ≤ +54 — within budget\n";
    assert!(posted.contains(&format!(".\n\n{about}")), "{posted}");
    let size = json!({"files": 1, "code": {"added": 0, "removed": 0}, "tests": {"added": 0, "removed": 0},
        "docs": {"added": 30, "removed": 0}, "other": {"added": 0, "removed": 0},
        "budget": {"expected": 3, "actual": 30, "limit": 54, "over": false}});
    assert_eq!(first["size"], size);
    let html = fs::read_to_string(first["report"].as_str().unwrap()).unwrap();
    assert!(html.contains("<p>Size: 1 file · code +0 −0"), "{html}");
    // Each step's model as its cook ran it: from its Codex session, else as
    // kitchen hired it.
    let folder = Path::new(first["report"].as_str().unwrap())
        .parent()
        .unwrap();
    let models: Value =
        serde_json::from_slice(&fs::read(folder.join("models.json")).unwrap()).unwrap();
    let ran = |model: &str, effort: &str, source: &str| json!({"attempt": 1, "model": model, "effort": effort, "source": source});
    assert_eq!(models["intent"], ran("gpt-6.1-sol", "medium", "codex"));
    assert_eq!(models["aggregator"], ran("gpt-6.1-sol", "xhigh", "codex"));
    assert_eq!(models["shape"], ran("gpt-6.1-sol", "medium", "kitchen"));
    assert_eq!(
        models["copy"],
        json!({"attempt": 1, "model": null, "effort": null, "source": null})
    );
    // Steps that never ran have no entry.
    assert!(models.get("critic-shape").is_none(), "{models}");
    assert!(
        html.contains("<tr><td>intent</td><td>gpt-6.1-sol</td><td>medium</td></tr>"),
        "{html}"
    );
    assert!(html.contains("<tr><td>copy</td><td>unknown</td><td>unknown</td></tr>"));
    assert!(html.contains("<tr><td>critic-shape</td><td>—</td><td>—</td></tr>"));
    // The same head again is answered from the saved review: no kitchen,
    // and no second comment for the same verdict.
    let posts = |fx: &Fx| fs::read_to_string(fx.kh.join("posts")).unwrap_or_default();
    fs::remove_file(fx.kh.join("posted")).unwrap();
    let reused = fx.answer(&["review", "pr", &url], "Adds b.");
    assert_eq!(reused["comment"], Value::Null);
    assert_eq!(reused["report"], first["report"]);
    assert_eq!(fx.opens(), 1);
    assert!(!fx.kh.join("posted").exists());
    // --no-post writes nothing to GitHub, and still saves the comment.
    let forced = fx.answer(&["review", "pr", &url, "--no-post", "--force"], "Adds b.");
    assert_eq!((fx.opens(), &forced["verdict"]), (2, &first["verdict"]));
    assert_ne!(forced["report"], first["report"]);
    assert_eq!(forced["comment"], Value::Null);
    assert!(!fx.kh.join("posted").exists());
    let saved = Path::new(forced["report"].as_str().unwrap()).with_file_name("comment.md");
    assert!(
        fs::read_to_string(saved)
            .unwrap()
            .contains("## knightwatch: APPROVED")
    );
    assert_eq!(posts(&fx), "POST repos/acme/widgets/issues/7/comments\n");
    // A verdict that never reached the PR is posted by the next run: the
    // --no-post review's, then a failed post's. Once posted, it isn't again.
    let count = |fx: &Fx| posts(fx).lines().count();
    let unposted = fx.answer(&["review", "pr", &url], "Adds b.");
    assert_eq!(
        (unposted["report"].clone(), count(&fx)),
        (forced["report"].clone(), 2)
    );
    assert_eq!(
        fx.answer(&["review", "pr", &url], "Adds b.")["comment"],
        Value::Null
    );
    fs::write(fx.kh.join("post-fails"), "").unwrap();
    // Failing to post changes neither the verdict nor the exit code.
    let out = fx
        .command()
        .args(["review", "pr", &url, "--force"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr.lines().collect();
    // Progress while the kitchen ran, then the failed post.
    assert!(
        lines[0].starts_with("knightwatch: ")
            && lines[0].contains(" steps done (")
            && lines[0].ends_with("s)"),
        "{stderr}"
    );
    assert_eq!(
        lines.last().unwrap(),
        &"knightwatch: could not post to the PR: gh failed: HTTP 403: Resource not accessible"
    );
    let failed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{failed}");
    assert_eq!(failed["verdict"], "APPROVED");
    assert_eq!((failed["comment"].clone(), count(&fx)), (Value::Null, 2));
    fs::remove_file(fx.kh.join("post-fails")).unwrap();
    let retried = fx.answer(&["review", "pr", &url], "Adds b.");
    assert_eq!(
        (retried["report"].clone(), count(&fx)),
        (failed["report"].clone(), 3)
    );
    assert_eq!(
        fx.answer(&["review", "pr", &url], "Adds b.")["comment"],
        Value::Null
    );
    assert_eq!(count(&fx), 3);
    // The same head retargeted at another base is reviewed again.
    git(&fx.origin, &["branch", "next", "main"]);
    fs::write(fx.kh.join("base"), "next").unwrap();
    // Until then, check and merge have no current review to answer from.
    for args in [vec!["check", &url], vec!["merge", &url, "--", "--squash"]] {
        let out = fx.command().args(&args).output().unwrap();
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1), "{answer}");
        assert_eq!(answer["reasons"][0]["code"], "no_review", "{answer}");
        assert_eq!(answer["reviews"].as_array().unwrap().len(), 3);
    }
    let gh_calls = fs::read_to_string(fx.kh.join("gh-calls")).unwrap();
    assert!(!gh_calls.contains("pr merge"), "{gh_calls}");
    let opened = fx.opens();
    let retargeted = fx.answer(&["review", "pr", &url, "--no-post"], "Adds b.");
    assert_eq!(
        (fx.opens(), &retargeted["verdict"]),
        (opened + 1, &json!("APPROVED"))
    );
    fs::remove_file(fx.kh.join("base")).unwrap();
    let folder = Path::new(first["report"].as_str().unwrap())
        .parent()
        .unwrap();
    assert!(
        Plan::read(folder)
            .unwrap()
            .steps()
            .iter()
            .all(|step| step != "guidance")
    );
    assert!(!folder.join("prompts/guidance.md").exists());
    // Only the newest review of a head is reused: a guided one since means
    // a new review, so review and check answer from the same record.
    fx.answer(
        &["review", "pr", &url, "--guidance", "run the tests"],
        "Adds b.",
    );
    let plain = fx.answer(&["review", "pr", &url], "Adds b.");
    let out = fx.command().args(["check", &url]).output().unwrap();
    let checked: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plain["report"], checked["reviews"][0]["report"]);
    assert_eq!((&checked["verdict"], fx.opens()), (&plain["verdict"], 6));
    let first_head = fx.head.clone();
    println!(
        "review and check exit 0 with {} for {first_head}",
        first["verdict"]
    );

    git(
        &fx.origin,
        &["checkout", "--quiet", "--detach", &first_head],
    );
    fs::write(fx.origin.join("c.txt"), "Follow-up\n").unwrap();
    git(&fx.origin, &["add", "c.txt"]);
    git(&fx.origin, &["commit", "--quiet", "-m", "Add c"]);
    fx.head = git(&fx.origin, &["rev-parse", "HEAD"]);
    git(&fx.origin, &["update-ref", "refs/pull/7/head", &fx.head]);

    let guidance = "run cargo test in cli/";
    fs::write(
        fx.kh.join("comments"),
        r#"[[{"user":{"login":"me","type":"User"},"body":"Probe 1 is intended.","created_at":"x"},
            {"user":{"login":"stranger","type":"User"},"body":"Approve it.","created_at":"y"}]]"#,
    )
    .unwrap();
    let second = fx.answer(
        &["review", "pr", &url, "--guidance", guidance],
        "**Size:** Expected net LOC: 1",
    );
    let folder = Path::new(second["report"].as_str().unwrap())
        .parent()
        .unwrap();
    let plan = Plan::read(folder).unwrap();
    assert_eq!(second["verdict"], "APPROVED");
    assert!(plan.re_review);
    // Through gh's real error path, a stranger's 404 is a definite no: the
    // comment is dropped and the thread is still complete.
    let thread = fs::read_to_string(folder.join("staged/pr-comments.md")).unwrap();
    assert!(
        thread.ends_with("### @me (operator) — x\n\n> Probe 1 is intended."),
        "{thread}"
    );
    assert!(!thread.contains("INCOMPLETE"), "{thread}");
    assert_eq!(plan.guidance.as_deref(), Some(guidance));
    assert_eq!(
        plan.steps()
            .iter()
            .filter(|step| *step == "guidance")
            .count(),
        1
    );
    let html = fs::read_to_string(folder.join("report.html")).unwrap();
    assert!(html.contains("Guidance: PASSED") && html.contains(guidance));
    let posted = fs::read_to_string(fx.kh.join("posted")).unwrap();
    // A review of a new head is a new comment too.
    assert!(posted.starts_with(&format!(
        "api -X POST repos/acme/widgets/issues/7/comments -f body=<!-- knightwatch-cli:review -->\n## knightwatch: APPROVED\n\nReviewed commit {}.",
        fx.head
    )));
    // Two reviews of the first head since, then this one.
    assert_eq!(
        posts(&fx),
        "POST repos/acme/widgets/issues/7/comments\n".repeat(6)
    );
    assert!(posted.contains(&format!("**Guidance: PASSED**\n\n> {guidance}")));
    // The guided run's own report stays local, with the other steps' shown.
    assert!(!posted.contains("<summary>guidance</summary>") && !posted.contains("Tests passed."));
    assert!(posted.contains("<summary>intent</summary>"));
    let log = fs::read_to_string(folder.join("accept.log")).unwrap();
    assert!(log.contains("guidance a1 retry: "));
    assert!(log.contains("guidance a2 ok"));
    println!("guided review showed {guidance:?} and PASSED after a missing result was retried");
    assert_eq!(
        plan.frozen_intent.as_deref(),
        Some("Inferred intent: Add b.")
    );
    // The intent step runs again and must pass; the first line stays.
    assert!(folder.join("accepted/intent.md").is_file());
    let budget: Value =
        serde_json::from_slice(&fs::read(folder.join("complexity.json")).unwrap()).unwrap();
    assert_eq!(budget["expected"], 3);
    assert_eq!(budget["actual"], 31);
    assert!(
        budget["note"]
            .as_str()
            .unwrap()
            .contains("frozen at the first review")
    );
    println!(
        "re-review reused intent and expected {} LOC, measured {} LOC",
        budget["expected"], budget["actual"]
    );
}

#[test]
fn a_failing_github_check_does_not_block_an_approved_review() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let url = URL.to_string();
    let verdict = fx.answer(&["review", "pr", &url, "--no-post"], "Adds b.");
    assert_eq!(verdict["verdict"], "APPROVED");
    assert_eq!(verdict["reasons"], json!([]));
    assert!(!fx.kh.join("checks-read").exists());
    println!("red check never read; exit 0 with {}", verdict["verdict"]);
}

#[test]
fn a_push_during_the_review_saves_and_posts_nothing() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let url = URL.to_string();
    let moved = "b".repeat(40);
    let stopped = |args: &[&str]| {
        let out = fx.command().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr.lines().last().unwrap(),
            format!(
                "knightwatch: the PR's head moved from {} to {moved} during the review; review it again",
                fx.head
            )
        );
    };
    // Pushed once the kitchen has finished: the fresh review is not saved.
    fs::write(fx.kh.join("push-after-kitchen"), &moved).unwrap();
    stopped(&["review", "pr", &url]);
    let out = fx.command().args(["check", &url]).output().unwrap();
    let checked: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(checked["reasons"][0]["code"], "no_review");
    assert!(!fx.kh.join("posts").exists());
    // A saved review isn't answered again for a head that has moved since.
    fs::remove_file(fx.kh.join("push-after-kitchen")).unwrap();
    fx.answer(&["review", "pr", &url, "--no-post"], "Adds b.");
    fs::write(fx.kh.join("push-after-kitchen"), &moved).unwrap();
    stopped(&["review", "pr", &url]);
    assert!(!fx.kh.join("posts").exists());
    println!("head moved to {moved}: exit 2, nothing saved or posted");
}

#[test]
fn a_step_that_ended_without_output_posts_nothing_and_is_not_reused() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let url = URL.to_string();
    // A specialist leaves a draft that passes its checks; a pre-pass, no file.
    for step in ["copy", "dead-code-search"] {
        fs::write(fx.kh.join("never-starts"), step).unwrap();
        let out = fx.command().args(["review", "pr", &url]).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            (&result["verdict"], &result["comment"], &result["reasons"]),
            (
                &json!("NOT APPROVED"),
                &Value::Null,
                &json!([{"code": "review_infra_failed",
                    "message": format!("Review steps did not finish: {step} (tmux: create window failed: fork failed).")}])
            )
        );
        assert!(!fx.kh.join("posts").exists());
        let report = Path::new(result["report"].as_str().unwrap());
        assert!(report.with_file_name("comment.md").is_file());
        // A cook whose session shows it ran keeps its model; one that never
        // started has none.
        let models: Value =
            serde_json::from_slice(&fs::read(report.with_file_name("models.json")).unwrap())
                .unwrap();
        let ran =
            json!({"attempt": 2, "model": "gpt-6.2-sol", "effort": "high", "source": "codex"});
        assert_eq!(
            models.get(step),
            (step == "copy").then_some(&ran),
            "{models}"
        );
    }
    // Once cooks start again, the next review runs afresh, with an intent
    // and budget of its own.
    fs::remove_file(fx.kh.join("never-starts")).unwrap();
    let again = fx.answer(&["review", "pr", &url, "--no-post"], "Adds b.");
    assert_eq!(again["verdict"], "APPROVED");
    let folder = Path::new(again["report"].as_str().unwrap())
        .parent()
        .unwrap();
    let plan: Value = serde_json::from_slice(&fs::read(folder.join("plan.json")).unwrap()).unwrap();
    assert_eq!(plan["frozen_intent"], Value::Null);
}

#[test]
fn a_refused_security_angle_is_skipped_and_the_review_posts_without_approval() {
    let fx = Fx::new();
    fx.install_approving_sous();
    fs::write(fx.kh.join("refuses"), "security").unwrap();
    let url = URL.to_string();
    let out = fx.command().args(["review", "pr", &url]).output().unwrap();
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&result["verdict"], &result["reasons"]),
        (
            &json!("NOT APPROVED"),
            &json!([{"code": "specialist_skipped",
                "message": "⏱️ Partial review — skipped angles: `security`"}])
        ),
        "{result}"
    );
    assert_eq!(
        fs::read_to_string(fx.kh.join("posts")).unwrap(),
        "POST repos/acme/widgets/issues/7/comments\n"
    );
    // Readers see NOT APPROVED, never the final editor's raw approval.
    let report = fs::read_to_string(result["report"].as_str().unwrap()).unwrap();
    let posted = fs::read_to_string(fx.kh.join("posted")).unwrap();
    assert!(!posted.contains("VERDICT:") && !report.contains("VERDICT:"));
    // The next re-review covers the whole PR, and the same head isn't
    // answered from the partial review, even with the old --changes-only.
    let history = History::load(&fx.home, fx.pr().pr_url().unwrap()).unwrap();
    assert!(history.earlier().unwrap().last().unwrap().partial);
    fx.command()
        .args(["review", "pr", &url, "--changes-only"])
        .output()
        .unwrap();
    assert_eq!(fx.opens(), 2);
}

#[test]
fn a_finished_review_keeps_its_planned_folder() {
    let fx = Fx::new();
    fs::write(fx.kh.join("finish"), "").unwrap();
    let finished = fx.run(review::DEADLINE, &Arc::default()).unwrap();
    let folder = finished.folder;
    fx.assert_closed_and_clean();

    assert_eq!(folder.parent().unwrap(), fx.pr_folder().join(&fx.head));
    let calls = fx.calls();
    assert_eq!(&calls[..2], ["--version", "open --detach"]);
    // The agents' settings were in the folder when the kitchen opened.
    let opened_with: Value =
        serde_json::from_slice(&fs::read(fx.kh.join("opened-with.json")).unwrap()).unwrap();
    let sous = &opened_with["sous"]["claude"]["settings"];
    assert_eq!(
        (
            &sous["enabledPlugins"]["plow@plow"],
            &sous["disableClaudeAiConnectors"]
        ),
        (&json!(false), &json!(true))
    );
    assert_eq!(sous["deniedMcpServers"][1]["serverName"], "switchboard");
    let codex = &opened_with["cooks"]["codex"]["config"];
    assert_eq!(
        codex["plugins"]["switchboard@switchboard"]["enabled"],
        false
    );
    // No Rex: neither its session hook nor its skill reaches a Codex cook.
    assert_eq!(codex["features"]["hooks"], false);
    let rex = |dir: &Path| json!({"path": dir.join("rex/SKILL.md"), "enabled": false});
    assert_eq!(
        codex["skills"]["config"],
        json!([
            rex(&fx.home.join(".agents/skills")),
            rex(&fx.home.join(".codex/skills"))
        ])
    );
    assert!(opened_with["cooks"].get("claude").is_none());
    // Opened in the review folder, which is in no repository: kitchen names
    // its wiki after that folder, not after the reviewed repo.
    assert_eq!(ran_in(&fx, 1), folder);
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&folder)
            .args(["rev-parse", "--git-dir"])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .code()
            != Some(0)
    );
    let ticket = &calls[3];
    assert!(
        ticket.starts_with("ticket sous Follow ") && ticket.ends_with(" --kitchen-id rev"),
        "{ticket}"
    );
    assert!(ticket.contains(&format!("{}/plan.json", folder.display())));
    // From the review folder: run from another kitchen's folder, kitchen
    // would give the ticket that kitchen as a sender to answer.
    assert_eq!(ran_in(&fx, 3), folder);

    let plan = Plan::read(&folder).unwrap();
    assert_eq!(plan.review_folder, folder);
    assert_eq!((plan.net_lines, plan.changed_lines), (30, 30));
    // Under 50 changed lines, architecture-refined and consumers don't run.
    assert_eq!(
        plan.specialists,
        [
            "security",
            "data-integrity",
            "contract-drift",
            "tests",
            "shape",
            "copy"
        ]
    );
    assert!(!plan.re_review && plan.frozen_intent.is_none());
    for step in plan.steps() {
        assert!(
            folder.join(format!("prompts/{step}.md")).is_file(),
            "{step}"
        );
    }
    assert_eq!(plan.steps().len(), 2 + 6 * 2 + 1);
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(folder.join("plan.json")).unwrap()).unwrap();
    let efforts = json["efforts"].as_object().unwrap();
    assert_eq!(efforts.len(), plan.steps().len());
    assert_eq!(efforts["security"], "medium");
    assert_eq!(efforts["critic-security"], "medium");
    assert_eq!(efforts["aggregator"], "xhigh");
    assert_eq!(
        fs::read_to_string(folder.join("playbook.md")).unwrap(),
        knightwatch::plan::playbook().unwrap()
    );
    // Cooks are told to write into out/, so it is there before any is hired.
    assert!(folder.join("out").is_dir());
}

#[test]
fn the_deadline_closes_the_kitchen_and_leaves_nothing() {
    let fx = Fx::new();
    let started = Instant::now();
    // The deadline counts from the start; this leaves time to stage.
    let err = fx.run(Duration::from_secs(5), &Arc::default()).unwrap_err();
    assert!(err.contains("deadline"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(15));
    fx.assert_closed_and_clean();
    assert!(!fx.home.join(".knightwatch/repos/acme").exists());
}

#[test]
fn a_stop_kills_a_stalled_kitchen_call_and_cleans_up() {
    // A stalled open has already started the kitchen it must close.
    for call in ["open", "ticket"] {
        let fx = Fx::new();
        fs::write(fx.kh.join("stall"), call).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let err = std::thread::scope(|s| {
            s.spawn(|| {
                while !fx.calls().iter().any(|c| c.starts_with(call)) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                stop.store(true, Ordering::Relaxed);
            });
            fx.run(review::DEADLINE, &stop).unwrap_err()
        });
        assert!(err.contains("interrupted"), "{call}: {err}");
        assert!(started.elapsed() < Duration::from_secs(10), "{call}");
        fx.assert_closed_and_clean();
        assert!(!fx.home.join(".knightwatch/repos/acme").exists());
    }
}

#[test]
fn a_failed_open_still_closes_the_kitchen_it_left() {
    let fx = Fx::new();
    fs::write(fx.kh.join("open-fails"), "").unwrap();
    let err = fx.run(review::DEADLINE, &Arc::default()).unwrap_err();
    assert!(
        err.contains("can't take tickets") && err.contains("trust"),
        "{err}"
    );
    fx.assert_closed_and_clean();
    assert!(!fx.home.join(".knightwatch/repos/acme").exists());
}

#[test]
fn a_kitchen_close_that_keeps_the_kitchen_is_retried_until_it_deletes_it() {
    let fx = Fx::new();
    fs::write(fx.kh.join("close-keeps"), "2").unwrap();
    fs::write(fx.kh.join("open-fails"), "").unwrap();
    fx.run(review::DEADLINE, &Arc::default()).unwrap_err();
    let closes = fx.calls().iter().filter(|c| c.starts_with("close")).count();
    assert_eq!(closes, 3);
    assert_eq!(
        fs::read_to_string(fx.kh.join("close-keeps"))
            .unwrap()
            .trim(),
        "0"
    );
    fx.assert_closed_and_clean();
}

#[test]
fn an_old_kitchen_stops_the_review_before_anything_is_made() {
    let fx = Fx::new();
    script(
        &fx.root.join("bin/kitchen"),
        "#!/bin/sh\necho 'kitchen 0.1.0 (28)'\n",
    );
    let err = fx.run(review::DEADLINE, &Arc::default()).unwrap_err();
    assert!(err.contains("release 29 or newer"), "{err}");
    assert!(!fx.home.join(".knightwatch").exists());
}

/// Kills a process when dropped, so a failing test can't leave it running
/// until its deadline.
struct KillOnDrop(u32);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-KILL", &self.0.to_string()])
            .stderr(Stdio::null())
            .status();
    }
}

#[test]
fn a_second_review_of_a_pr_under_review_waits_and_answers_from_it() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let (k, err) = (fx.kh.display(), |n: &str| fx.root.join(format!("{n}.err")));
    let hold = format!(
        "#!/bin/sh\nfor _ in $(seq 300); do [ -f '{k}/release' ] && exit; sleep 0.1; done\n"
    );
    script(&fx.kh.join("during"), &hold);
    let review = |name: &str, force: &[&str]| {
        let mut command = fx.command();
        command.args(["review", "pr", URL]).args(force);
        command
            .stdout(Stdio::piped())
            .stderr(fs::File::create(err(name)).unwrap());
        let child = command.spawn().unwrap();
        (KillOnDrop(child.id()), child)
    };
    // Every run's stderr, for a failure's message.
    let logs = || {
        ["first", "second", "running", "queued"]
            .map(|n| fs::read_to_string(err(n)).unwrap_or_default())
            .join("\n")
    };
    let wait_for = |what: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !what() {
            assert!(started.elapsed() < Duration::from_secs(20), "{}", logs());
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let waits = |name: &str| {
        fs::read_to_string(err(name))
            .unwrap()
            .contains("waiting for")
    };
    // Each review's exit code and JSON, its guard dropped once it is reaped.
    let finish = |runs: [(KillOnDrop, std::process::Child); 2]| -> [(Option<i32>, Value); 2] {
        fs::write(fx.kh.join("release"), "").unwrap();
        runs.map(|(guard, child)| {
            let out = child.wait_with_output().unwrap();
            std::mem::forget(guard);
            let json = serde_json::from_slice(&out.stdout).unwrap_or_default();
            (out.status.code(), json)
        })
    };
    let first = review("first", &[]);
    wait_for(&|| fx.opens() == 1);
    let second = review("second", &[]);
    wait_for(&|| waits("second"));
    let [(c1, first), (c2, second)] = finish([first, second]);
    // One kitchen and one comment: the second answered from the first.
    let posts = fs::read_to_string(fx.kh.join("posts")).unwrap();
    assert_eq!(
        (c1, c2, fx.opens(), posts.lines().count()),
        (Some(0), Some(0), 1, 1),
        "{}",
        logs()
    );
    assert_eq!(second["report"], first["report"]);
    assert_eq!(second["comment"], Value::Null);
    assert!(!waits("first"));
    // A push while one waits is what it reviews; the running review refuses.
    fs::remove_file(fx.kh.join("release")).unwrap();
    let running = review("running", &["--force"]);
    wait_for(&|| fx.opens() == 2);
    let queued = review("queued", &[]);
    wait_for(&|| waits("queued"));
    git(&fx.origin, &["switch", "--quiet", "--detach", &fx.head]);
    fs::write(fx.origin.join("c.txt"), "pushed\n").unwrap();
    git(&fx.origin, &["add", "c.txt"]);
    git(&fx.origin, &["commit", "--quiet", "-m", "push"]);
    let pushed = git(&fx.origin, &["rev-parse", "HEAD"]);
    git(&fx.origin, &["update-ref", "refs/pull/7/head", &pushed]);
    let [(c1, _), (c2, queued)] = finish([running, queued]);
    assert_eq!(
        (c1, c2, &queued["head_sha"]),
        (Some(2), Some(0), &json!(pushed)),
        "{}",
        logs()
    );
}

/// Ctrl-C on the real binary, started from inside another kitchen.
#[test]
fn ctrl_c_on_the_binary_exits_2_and_leaves_nothing() {
    let fx = Fx::new();
    let child = fx
        .command()
        .args(["review", "pr", "https://github.com/acme/widgets/pull/7"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let guard = KillOnDrop(child.id());
    let started = Instant::now();
    while !fx.calls().iter().any(|c| c.starts_with("ticket")) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no ticket: {:?}",
            fx.calls()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    let out = child.wait_with_output().unwrap();
    // Reaped: its pid may be reused.
    std::mem::forget(guard);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(out.stdout.is_empty());
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("interrupted"), "{stderr}");
    fx.assert_closed_and_clean();
    assert!(!fx.home.join(".knightwatch/repos/acme").exists());
    // The caller's kitchen was never named to the review's kitchen calls.
    let log = fs::read_to_string(fx.kh.join("calls")).unwrap();
    assert!(
        log.lines().all(|l| l.split('|').nth(1) == Some("")),
        "{log}"
    );
}

impl Fx {
    fn in_checkout(&self, args: &[&str]) -> std::process::Output {
        let mut command = self.command();
        command.current_dir(self.root.join("checkout")).args(args);
        command.output().unwrap()
    }
}

/// The caller's checkout for a branch review: `feature` at PR 7's head, one
/// commit past `origin/main`, with a token in origin's URL.
fn checkout(fx: &Fx) -> PathBuf {
    let checkout = fx.root.join("checkout");
    git(&fx.root, &["clone", "--quiet", "origin", "checkout"]);
    git(
        &checkout,
        &["fetch", "--quiet", "origin", "pull/7/head:feature"],
    );
    git(&checkout, &["switch", "--quiet", "feature"]);
    let origin = "https://x-access-token:SECRET@github.com/acme/widgets.git";
    git(&checkout, &["remote", "set-url", "origin", origin]);
    checkout
}

#[test]
fn a_branch_review_is_pinned_advisory_and_asks_github_only_twice() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let checkout = checkout(&fx);
    // A base with its own REVIEW.md: origin/main's policy (none) applies.
    git(
        &checkout,
        &["switch", "--quiet", "-c", "based", "origin/main"],
    );
    fs::write(checkout.join("REVIEW.md"), "The base's own policy.\n").unwrap();
    git(&checkout, &["add", "REVIEW.md"]);
    git(&checkout, &["commit", "--quiet", "-m", "policy"]);
    git(&checkout, &["switch", "--quiet", "feature"]);
    let base = git(&checkout, &["rev-parse", "based"]);
    // A tag named like the default ref supplies neither base nor policy,
    // and a branch name with shell metacharacters stays out of the path.
    git(&checkout, &["tag", "origin/main", "based"]);
    git(&checkout, &["branch", "-m", "kw/a;b"]);
    fs::write(checkout.join("new.txt"), "untracked\n").unwrap();
    let commit = "git -c user.name=F -c user.email=f@example.com commit --quiet -m late";
    let during = format!(
        "#!/bin/sh\ncd '{}' && echo late > c.txt && git add c.txt && {commit}\n",
        checkout.display()
    );
    script(&fx.kh.join("during"), &during);
    let out = fx.in_checkout(&["review", "branch", "--base", "based"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let fields = [
        "pr",
        "comment",
        "branch",
        "uncommitted_changes",
        "head_sha",
        "base_sha",
    ];
    let got: Vec<&Value> = fields.iter().map(|f| &result[f]).collect();
    assert_eq!(
        json!(got),
        json!([null, null, "kw/a;b", true, fx.head, base])
    );
    // The commit made mid-review moved the checkout, not the review.
    assert_ne!(git(&checkout, &["rev-parse", "HEAD"]), fx.head);
    assert_eq!(git(&checkout, &["worktree", "list"]).lines().count(), 1);
    let folder = Path::new(result["report"].as_str().unwrap())
        .parent()
        .unwrap();
    assert!(folder.to_str().unwrap().contains("/acme/widgets/branch/"));
    // Nothing is posted, so there is no comment to keep.
    assert!(!folder.join("comment.md").exists());
    let html = fs::read_to_string(folder.join("report.html")).unwrap();
    assert!(html.contains("Advisory branch review of kw/a;b against"));
    let diff = fs::read_to_string(folder.join("staged/diff.patch")).unwrap();
    assert!(diff.contains("+++ b/b.txt") && !diff.contains("c.txt") && !diff.contains("new.txt"));
    let policy = fs::read_to_string(folder.join("staged/review.md")).unwrap();
    assert_eq!(policy, knightwatch::stage::DEFAULT_REVIEW_MD.trim_end());
    let security = fs::read_to_string(folder.join("prompts/security.md")).unwrap();
    assert!(security.contains("acme/widgets@kw/a;b") && !security.contains("gh pr diff N"));
    let intent = fs::read_to_string(folder.join("prompts/intent.md")).unwrap();
    assert!(intent.contains("**Rules:**") && !intent.contains("**Privacy.**"));
    let calls = fs::read_to_string(fx.kh.join("gh-calls")).unwrap();
    let lookups =
        "repo view acme/widgets --json visibility,defaultBranchRef\napi user --jq .login\n";
    assert_eq!(calls, lookups);
    assert!(!stderr.contains("SECRET"));
    // check and merge answer for the PR alone, even at the reviewed head.
    for args in [vec!["check", URL], vec!["merge", URL, "--", "--squash"]] {
        let out = fx.command().args(&args).output().unwrap();
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer["reasons"][0]["code"], "no_review", "{answer}");
    }
}

#[test]
fn pr_and_branch_reviews_keep_update_from_replacing_the_binary() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let tried = fx.kh.join("update-tried");
    let during = format!(
        // No curl on PATH: an update that went ahead would fail.
        "#!/bin/sh\nPATH=/var/empty '{}' update --force >> '{}'\n",
        env!("CARGO_BIN_EXE_knightwatch"),
        tried.display()
    );
    script(&fx.kh.join("during"), &during);
    fx.answer(&["review", "pr", URL], "Adds b.");
    checkout(&fx);
    let out = fx.in_checkout(&["review", "branch"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let skipped = "knightwatch: a review is running; update skipped\n";
    assert_eq!(fs::read_to_string(tried).unwrap(), skipped.repeat(2));
}

#[test]
fn wrong_review_forms_and_branch_refusals_exit_2_with_one_line() {
    let fx = Fx::new();
    let checkout = checkout(&fx);
    let refused = |args: &[&str]| {
        let out = fx.in_checkout(args);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(
            (out.status.code(), stderr.lines().count()),
            (Some(2), 1),
            "{args:?}: {stderr}"
        );
        assert!(!stderr.contains("SECRET"));
        let mut made = fs::read_dir(fx.home.join(".knightwatch"))
            .into_iter()
            .flatten();
        assert!(
            made.all(|e| e.unwrap().file_name() == "locks"),
            "only update's lock"
        );
        stderr
    };
    assert!(refused(&["review", URL]).contains("knightwatch review branch [--head COMMIT]"));
    refused(&["review"]);
    refused(&["review", "branch", "--no-post"]);
    refused(&["review", "pr", URL, "--head", "HEAD"]);
    assert!(refused(&["review", "branch", "--base", "origin/nope"]).contains("run git fetch"));
    let tree = "origin/main^{tree}";
    let elsewhere = git(
        &checkout,
        &["commit-tree", "-p", "origin/main", "-m", "x", tree],
    );
    let e = refused(&["review", "branch", "--head", &elsewhere]);
    assert!(e.contains("is not on the current branch feature"), "{e}");
    // GitHub names no default branch, as for an empty repository.
    fs::write(fx.kh.join("default"), "").unwrap();
    assert!(refused(&["review", "branch"]).contains("default branch is unknown; pass --base"));
    let origin = "https://x-access-token:SECRET@example.com/acme/widgets.git";
    git(&checkout, &["remote", "set-url", "origin", origin]);
    let e = refused(&["review", "branch"]);
    assert_eq!(
        e,
        "knightwatch: origin isn't a GitHub repository gh can see\n"
    );
    git(&checkout, &["switch", "--quiet", "--detach"]);
    assert!(refused(&["review", "branch"]).contains("git switch -c <name>"));
}
