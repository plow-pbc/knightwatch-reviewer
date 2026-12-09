//! `review` against a fixture repository and a fake `kitchen`: the review
//! folder it plans, the kitchen it opens, and what it leaves behind when it
//! finishes, passes its deadline or is interrupted.

use knightwatch::kitchen::Kitchen;
use knightwatch::plan::Plan;
use knightwatch::pr::PrUrl;
use knightwatch::review;
use knightwatch::target::{Kind, Target};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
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
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A `gh` that knows only the PR's head: CI reads as unreadable.
fn head_only_gh(head: &str) -> impl Fn(&[&str]) -> Result<String, String> + '_ {
    move |args| match args[..2] {
        ["pr", "view"] => Ok(format!(r#"{{"headRefOid":"{head}"}}"#)),
        _ => Err("no gh in this test".into()),
    }
}

fn script(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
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
        let k = kh.display();
        script(
            &root.join("kitchen-bin"),
            &format!(
                r#"#!/bin/sh
echo "$(pwd -P)|$KITCHEN_INSTANCE|$*" >> "{k}/calls"
case "$1" in
  --version) echo "kitchen 0.1.0 (23)" ;;
  open) pwd -P > "{k}/cwd"; mkdir -p "{k}/wiki/rev" "{k}/locks"; : > "{k}/locks/rev.lock"
        if [ "$(cat "{k}/stall" 2>/dev/null)" = open ]; then exec sleep 30; fi
        if [ -f "{k}/open-fails" ]; then echo "ERR_KITCHEN sous can't take tickets" >&2; exit 1; fi
        echo '{{"agent":"sous","wiki_created":"{k}/wiki/rev"}}' ;;
  ls) printf '{{"kitchens":[{{"id":"other","cwd":"/elsewhere"}},{{"id":"rev","cwd":"%s"}}]}}\n' "$(cat "{k}/cwd")" ;;
  ticket) if [ "$(cat "{k}/stall" 2>/dev/null)" = ticket ]; then exec sleep 30; fi
          folder=$(cat "{k}/cwd")
          if [ -x "{k}/sous" ]; then "{k}/sous" "$folder" || exit 1; fi
          if [ -f "{k}/finish" ]; then echo '{{"done":true,"gave_up":[]}}' > "$folder/result.json"; fi
          echo '{{}}' ;;
  close) echo '{{"closed":true}}' ;;
  status) cat "{k}/status" 2>/dev/null || echo '{{"agents":[]}}' ;;
  *) echo "unexpected kitchen $*" >&2; exit 1 ;;
esac
"#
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
        Target {
            owner: "acme".into(),
            repo: "widgets".into(),
            title: "Add b".into(),
            body: "Adds b.".into(),
            author: "octo".into(),
            head_sha: self.head.clone(),
            visibility: "private".into(),
            kind: Kind::Pr {
                url: PrUrl::parse("https://github.com/acme/widgets/pull/7").unwrap(),
                remote: format!("file://{}", self.origin.display()),
                base_branch: "main".into(),
                linked_issues: vec![],
            },
        }
    }

    fn kitchen(&self) -> Kitchen {
        Kitchen {
            program: self.root.join("kitchen-bin"),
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
                deadline,
            },
            stop,
        )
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
        fs::create_dir_all(&bin).unwrap();
        fs::copy(self.root.join("kitchen-bin"), bin.join("kitchen")).unwrap();
        script(
            &bin.join("gh"),
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{k}/gh-calls"
case "$1 $2" in
  "pr view") if [ "$5" != headRefOid ]; then
               printf '{{"title":"Add b","body":"%s","author":{{"login":"octo"}},"headRefOid":"{head}","baseRefName":"main"}}\n' "${{KW_FIXTURE_PR_BODY:-Adds b.}}"
             elif [ -f "{k}/push-after-kitchen" ] && [ -s "{k}/cwd" ] &&
                  [ -f "$(cat "{k}/cwd")/result.json" ]; then
               printf '{{"headRefOid":"%s"}}\n' "$(cat "{k}/push-after-kitchen")"
             else
               printf '{{"headRefOid":"{head}"}}\n'
             fi ;;
  "repo view") case "$3" in
                 acme/widgets|https://github.com/acme/widgets.git) ;;
                 *) echo "no such repository $3" >&2; exit 1 ;;
               esac
               echo '{{"nameWithOwner":"acme/widgets","visibility":"PRIVATE","defaultBranchRef":{{"name":"main"}}}}' ;;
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
                head = self.head,
                k = self.kh.display(),
            ),
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_knightwatch"));
        command
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("HOME", &self.home)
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
  if retry=$("$kw" accept "$folder" guidance); then exit 1; else [ "$?" -eq 1 ]; fi
  case "$retry" in 'retry: '*RESULT*) ;; *) exit 1 ;; esac
  printf 'Tests passed.\nRESULT: PASSED\n' > "$folder/out/guidance-a2.md"
  "$kw" accept "$folder" guidance
fi
# Codex sessions as the cooks left them: by the worktree they ran in and
# the output file their ticket named.
worktree=$(sed -n 's/^  "worktree": "\([^"]*\)".*/\1/p' "$folder/plan.json")
# What the cooks would read of the PR thread, kept past the worktree.
cp -R "$worktree/.codex-scratch" "$folder/staged"
# A test's hook, run mid-review with the worktree.
if [ -x "{k}/during" ]; then "{k}/during" "$worktree"; fi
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
if [ -f "{k}/intent" ]; then
  cp "{k}/intent" "$folder/out/intent-a1.md"
  "$kw" accept "$folder" intent
elif [ -f "$folder/prompts/intent.md" ]; then
  printf 'Inferred intent: Add b.\nMinimal fix estimate: 3 net LOC\nSmaller fix sketch: Add the file.\n' > "$folder/out/intent-a1.md"
  "$kw" accept "$folder" intent
fi
for step in contract-drift copy data-integrity security shape tests; do
  if [ -f "$folder/prompts/$step.md" ]; then
    echo 'No probes.' > "$folder/out/$step-a1.md"
    "$kw" accept "$folder" "$step"
  fi
done
printf 'The change is ready.\n\nVERDICT: APPROVE\n' > "$folder/out/aggregator-a1.md"
"$kw" accept "$folder" aggregator
echo '{{"done":true,"gave_up":[]}}' > "$folder/result.json"
"#,
                env!("CARGO_BIN_EXE_knightwatch"),
                k = self.kh.display(),
            ),
        );
    }

    /// The caller's checkout for a branch review: branch `feature` at the
    /// PR's head, one commit past `origin/main`, with origin on GitHub.
    fn checkout(&self) -> PathBuf {
        let checkout = self.root.join("checkout");
        if !checkout.exists() {
            git(&self.root, &["clone", "--quiet", "origin", "checkout"]);
            git(
                &checkout,
                &["fetch", "--quiet", "origin", "pull/7/head:feature"],
            );
            git(&checkout, &["switch", "--quiet", "feature"]);
            let origin = "https://github.com/acme/widgets.git";
            git(&checkout, &["remote", "set-url", "origin", origin]);
        }
        checkout
    }

    fn branch(&self, args: &[&str]) -> std::process::Output {
        let checkout = self.checkout();
        let mut command = self.command();
        command
            .current_dir(checkout)
            .args(["review", "branch"])
            .args(args);
        command.output().unwrap()
    }

    fn gh_calls(&self) -> String {
        fs::read_to_string(self.kh.join("gh-calls")).unwrap_or_default()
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
        "The change is ready.\n\nVERDICT: APPROVE\n\n<details><summary>intent</summary>\n\nInferred intent: Add b."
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
    let opens = |fx: &Fx| fx.calls().iter().filter(|c| *c == "open --detach").count();
    let posts = |fx: &Fx| fs::read_to_string(fx.kh.join("posts")).unwrap_or_default();
    fs::remove_file(fx.kh.join("posted")).unwrap();
    let reused = fx.answer(&["review", "pr", &url], "Adds b.");
    assert_eq!(reused["comment"], Value::Null);
    assert_eq!(reused["report"], first["report"]);
    assert_eq!(opens(&fx), 1);
    assert!(!fx.kh.join("posted").exists());
    // --no-post writes nothing to GitHub, and still saves the comment.
    let forced = fx.answer(&["review", "pr", &url, "--no-post", "--force"], "Adds b.");
    assert_eq!((opens(&fx), &forced["verdict"]), (2, &first["verdict"]));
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
    assert_eq!((&checked["verdict"], opens(&fx)), (&plain["verdict"], 5));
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
fn a_finished_review_keeps_its_planned_folder() {
    let fx = Fx::new();
    fs::write(fx.kh.join("finish"), "").unwrap();
    let finished = fx.run(review::DEADLINE, &Arc::default()).unwrap();
    let folder = finished.folder;
    fx.assert_closed_and_clean();

    assert_eq!(folder.parent().unwrap(), fx.pr_folder().join(&fx.head));
    let calls = fx.calls();
    assert_eq!(&calls[..2], ["--version", "open --detach"]);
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
        knightwatch::plan::playbook()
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
fn an_old_kitchen_stops_the_review_before_anything_is_made() {
    let fx = Fx::new();
    script(
        &fx.root.join("kitchen-bin"),
        "#!/bin/sh\necho 'kitchen 0.1.0 (22)'\n",
    );
    let err = fx.run(review::DEADLINE, &Arc::default()).unwrap_err();
    assert!(err.contains("release 23 or newer"), "{err}");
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

fn json_out(out: &std::process::Output) -> Value {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn a_branch_review_is_advisory_pinned_and_reads_only_the_repo_and_login() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let checkout = fx.checkout();
    let base = git(&checkout, &["rev-parse", "origin/main"]);
    fs::write(checkout.join("a.txt"), "edited, not committed\n").unwrap();
    fs::write(checkout.join("desc.md"), "Adds b, for the whole branch.\n").unwrap();
    // A tag named like the branch doesn't change its name.
    git(&checkout, &["tag", "feature", &base]);
    // Mid-review: whether the worktree is detached and where, then a commit
    // in the caller's checkout.
    script(
        &fx.kh.join("during"),
        &format!(
            "#!/bin/sh\nset -e\n{{ git -C \"$1\" rev-parse --abbrev-ref HEAD; git -C \"$1\" rev-parse HEAD; }} > \"{k}/worktree-head\"\n\
             cd \"{c}\" && echo late > c.txt && git add c.txt && git -c user.name=F -c user.email=f@example.com commit --quiet -m late\nrm \"$0\"\n",
            k = fx.kh.display(),
            c = checkout.display()
        ),
    );
    let first = json_out(&fx.branch(&["--description", "desc.md"]));
    assert_eq!(first["verdict"], "APPROVED");
    assert_eq!(first["pr"], Value::Null);
    assert_eq!(first["comment"], Value::Null);
    assert_eq!(first["branch"], "feature");
    assert_eq!(first["head_sha"], fx.head.as_str());
    assert_eq!(first["base_sha"], base.as_str());
    assert_eq!(first["uncommitted_changes"], true);
    // Only the repository and the login were asked for: nothing posted.
    assert_eq!(
        fx.gh_calls(),
        "repo view https://github.com/acme/widgets.git --json nameWithOwner,visibility,defaultBranchRef\napi user --jq .login\n"
    );
    let worktree_head = fs::read_to_string(fx.kh.join("worktree-head")).unwrap();
    assert_eq!(worktree_head, format!("HEAD\n{}\n", fx.head));
    assert_ne!(git(&checkout, &["rev-parse", "HEAD"]), fx.head);
    let report = PathBuf::from(first["report"].as_str().unwrap());
    let folder = report.parent().unwrap();
    assert_eq!(
        folder.parent().unwrap(),
        fx.home
            .join(".knightwatch/repos/acme/widgets/branch-feature")
            .join(&fx.head)
    );
    let staged = |name: &str| fs::read_to_string(folder.join("staged").join(name)).unwrap();
    let diff = staged("diff.patch");
    assert!(diff.contains("+++ b/b.txt"), "{diff}");
    assert!(!diff.contains("c.txt") && !diff.contains("a.txt"), "{diff}");
    assert_eq!(
        staged("pr-comments.md"),
        knightwatch::github::NO_CONVERSATION
    );
    assert_eq!(
        staged("author-intent.md"),
        "## PR Title\nfeature\n\n## PR Description (author's own explanation)\n\nAdds b, for the whole branch."
    );
    // Named as no PR could be, with no step told to fetch from a PR.
    for prompt in fs::read_dir(folder.join("prompts")).unwrap() {
        let text = fs::read_to_string(prompt.unwrap().path()).unwrap();
        assert!(!text.contains("acme/widgets#") && !text.contains("gh pr diff N"));
    }
    let security = fs::read_to_string(folder.join("prompts/security.md")).unwrap();
    assert!(
        security.contains("**PR:** acme/widgets@feature\n"),
        "{security}"
    );
    assert!(security.contains("**Repository visibility:** private\n"));
    let html = fs::read_to_string(&report).unwrap();
    assert!(html.contains(&format!(
        "Advisory branch review of feature: head {} against origin/main at {base}",
        fx.head
    )));
    assert!(html.contains("Uncommitted changes to tracked files were not included."));
    assert!(!folder.join("comment.md").exists());
    assert_eq!(git(&checkout, &["worktree", "list"]).lines().count(), 1);
    assert!(
        !fx.home
            .join(".knightwatch/work/acme/widgets/branch-feature")
            .exists()
    );

    // The same head, base and description is answered from the saved
    // review; a base tip that moved is reviewed again, incrementally.
    let opens = || fx.calls().iter().filter(|c| *c == "open --detach").count();
    let plan = |result: &Value| {
        Plan::read(
            Path::new(result["report"].as_str().unwrap())
                .parent()
                .unwrap(),
        )
        .unwrap()
    };
    let pinned = ["--head", fx.head.as_str(), "--description", "desc.md"];
    assert_eq!(json_out(&fx.branch(&pinned))["report"], first["report"]);
    assert_eq!(opens(), 1);
    let moved = git(
        &checkout,
        &[
            "commit-tree",
            "-p",
            &base,
            "-m",
            "moved",
            &format!("{base}^{{tree}}"),
        ],
    );
    git(
        &checkout,
        &["update-ref", "refs/remotes/origin/main", &moved],
    );
    let rerun = json_out(&fx.branch(&pinned));
    assert_eq!((opens(), &rerun["base_sha"]), (2, &json!(moved)));
    assert!(plan(&rerun).re_review);
    assert_eq!(json_out(&fx.branch(&pinned))["report"], rerun["report"]);
    assert_eq!(opens(), 2);
    // A new description at the same head is a first review, without
    // --force; the next commit's review is incremental from it, carrying
    // only its intent and budget.
    fs::write(checkout.join("desc.md"), "**Size:** Expected net LOC: 1\n").unwrap();
    let intent = "Inferred intent: Add b anew.\nMinimal fix estimate: 3 net LOC\nSmaller fix sketch: Add the file.\n";
    fs::write(fx.kh.join("intent"), intent).unwrap();
    let fresh = json_out(&fx.branch(&pinned));
    assert_eq!((opens(), plan(&fresh).re_review), (3, false));
    fs::remove_file(fx.kh.join("intent")).unwrap();
    let next = json_out(&fx.branch(&["--description", "desc.md"]));
    let next_plan = plan(&next);
    assert!(next_plan.re_review);
    assert_eq!(
        next_plan.frozen_intent.as_deref(),
        Some("Inferred intent: Add b anew.")
    );
    assert_eq!(next["size"]["budget"]["expected"], 1);
    let diff = fs::read_to_string(next_plan.review_folder.join("staged/diff.patch")).unwrap();
    assert!(
        diff.contains("+++ b/c.txt") && !diff.contains("b.txt"),
        "{diff}"
    );
    // The default base given by name is the same base; another ref is a
    // first review, though its tip is the same.
    git(&checkout, &["update-ref", "refs/heads/main", &moved]);
    let same = json_out(&fx.branch(&["--description", "desc.md", "--base", "origin/main"]));
    assert_eq!((opens(), &same["report"]), (4, &next["report"]));
    let local = json_out(&fx.branch(&["--description", "desc.md", "--base", "main"]));
    assert_eq!((opens(), plan(&local).re_review), (5, false));
    assert_eq!(local["base_sha"], json!(moved));
    // Every run, cached or not, asked GitHub only the same two things.
    let lookups = "repo view https://github.com/acme/widgets.git --json nameWithOwner,visibility,defaultBranchRef\napi user --jq .login\n";
    assert_eq!(fx.gh_calls(), lookups.repeat(8));

    // check and merge answer for the PR alone, even at the approved head.
    for args in [vec!["check", URL], vec!["merge", URL, "--", "--squash"]] {
        let out = fx.command().args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer["reasons"][0]["code"], "no_review", "{answer}");
    }
    assert!(!fx.gh_calls().contains("pr merge"));
    println!(
        "branch review exit 0: {} at {}, pr null",
        first["verdict"], fx.head
    );
}

#[test]
fn head_pins_an_earlier_commit_and_rulings_are_the_operators_thread() {
    let fx = Fx::new();
    fx.install_approving_sous();
    let checkout = fx.checkout();
    fs::write(checkout.join("d.txt"), "later\n").unwrap();
    git(&checkout, &["add", "d.txt"]);
    git(&checkout, &["commit", "--quiet", "-m", "Add d"]);
    fs::write(checkout.join("rulings.txt"), "Probe 2 is deferred.\n").unwrap();
    // A `/` in the name is encoded: its reviews stay one folder.
    git(&checkout, &["branch", "--quiet", "-m", "kw/feature"]);
    let result = json_out(&fx.branch(&["--head", "HEAD~1", "--rulings", "rulings.txt"]));
    assert_eq!(result["head_sha"], fx.head.as_str());
    assert_eq!(result["branch"], "kw/feature");
    assert_eq!(result["uncommitted_changes"], false);
    let branches = fx.home.join(".knightwatch/repos/acme/widgets");
    let saved: Vec<_> = fs::read_dir(&branches)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(saved, ["branch-kw%2Ffeature"]);
    let folder = Path::new(result["report"].as_str().unwrap())
        .parent()
        .unwrap();
    assert!(
        !fs::read_to_string(folder.join("staged/diff.patch"))
            .unwrap()
            .contains("d.txt")
    );
    let thread = fs::read_to_string(folder.join("staged/pr-comments.md")).unwrap();
    assert!(
        thread.starts_with(
            "# PR comments\n\nThe human comment thread on this PR (operators: me and repo admins)"
        ),
        "{thread}"
    );
    assert!(
        thread.contains("\n\n## PR thread\n\n### @me (operator) — ")
            && thread.ends_with("Z\n\n> Probe 2 is deferred."),
        "{thread}"
    );
}

#[test]
fn branch_refusals_and_wrong_review_forms_exit_2_and_make_nothing() {
    let fx = Fx::new();
    let checkout = fx.checkout();
    let refused = |args: &[&str]| {
        let out = fx
            .command()
            .current_dir(&checkout)
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(
            (out.status.code(), out.stdout.len()),
            (Some(2), 0),
            "{args:?}: {stderr}"
        );
        assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr}");
        assert!(!fx.home.join(".knightwatch").exists(), "{args:?}");
        stderr
    };
    assert!(refused(&["review"]).contains("knightwatch review branch"));
    refused(&["review", URL]);
    refused(&["review", "branch", "--no-post"]);
    refused(&["review", "pr", URL, "--head", "HEAD"]);
    let branch = |args: &[&str]| refused(&[&["review", "branch"], args].concat());
    assert!(branch(&["--description", "missing.md"]).contains("couldn't read missing.md"));
    assert!(branch(&["--base", "origin/nope"]).contains("run git fetch"));
    git(
        &checkout,
        &["switch", "--quiet", "-c", "other", "origin/main"],
    );
    fs::write(checkout.join("o.txt"), "other\n").unwrap();
    git(&checkout, &["add", "o.txt"]);
    git(&checkout, &["commit", "--quiet", "-m", "other"]);
    git(&checkout, &["switch", "--quiet", "feature"]);
    assert!(branch(&["--head", "other"]).contains("is not on the current branch feature"));
    // origin isn't GitHub, though upstream is; then there is no origin.
    let secret = "https://user:token@example.com/widgets.git";
    git(
        &checkout,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/widgets.git",
        ],
    );
    git(&checkout, &["remote", "set-url", "origin", secret]);
    assert_eq!(
        branch(&[]),
        "knightwatch: origin isn't a GitHub repository gh can see\n"
    );
    git(&checkout, &["remote", "remove", "origin"]);
    assert!(branch(&[]).contains("no origin remote"));
    git(&checkout, &["switch", "--quiet", "--detach"]);
    assert!(branch(&[]).contains("git switch -c <name>"));
    for call in fx.gh_calls().lines() {
        assert!(
            call.starts_with("repo view ") || call == "api user --jq .login",
            "{call}"
        );
    }
}
