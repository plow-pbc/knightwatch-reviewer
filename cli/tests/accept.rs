//! `knightwatch accept`: a good and a bad output for every step, and what
//! each stages.

use knightwatch::plan::Plan;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BODY: &str = "## Summary\nship it\n\n**Size:**\n- Expected net LOC: +100\n";
const INTENT: &str = "Some preamble.\nInferred intent: It appears to add b.\nMinimal fix estimate: +20 net LOC\nSmaller fix sketch: add only b.\n";
const PROBE: &str = "## Surveyed\n- b.txt\n\n### Probe 1\n**Q:** is b used?\n";
const NO_PROBES: &str = "## Surveyed\n- b.txt\n\nNo probes.\n";
const CRITIC: &str =
    "## Critic counter-arguments\n\n### Probe 1\n**Answer:** no\n**Evidence:** grep\n";

struct Review {
    _tmp: tempfile::TempDir,
    folder: PathBuf,
    scratch: PathBuf,
}

impl Review {
    fn new() -> Review {
        Review::with_frozen_intent(None)
    }

    fn with_frozen_intent(frozen_intent: Option<&str>) -> Review {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("review");
        let worktree = tmp.path().join("worktree");
        let scratch = worktree.join(".codex-scratch");
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(folder.join("out")).unwrap();
        let plan = Plan {
            review_folder: folder.clone(),
            worktree,
            knightwatch: env!("CARGO_BIN_EXE_knightwatch").into(),
            specialists: vec!["shape".into(), "copy".into()],
            re_review: true,
            whole_pr: true,
            frozen_intent: frozen_intent.map(String::from),
            guidance: None,
            pr_body: BODY.into(),
            net_lines: 200,
            changed_lines: 200,
        };
        fs::write(
            folder.join("plan.json"),
            serde_json::to_string(&plan).unwrap(),
        )
        .unwrap();
        Review {
            _tmp: tmp,
            folder,
            scratch,
        }
    }

    fn out(&self, name: &str, text: &str) {
        fs::write(self.folder.join("out").join(name), text).unwrap();
    }

    /// `(exit code, stdout)`.
    fn accept(&self, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_knightwatch"))
            .arg("accept")
            .arg(&self.folder)
            .env("CODEX_HOME", self.folder.join("codex"))
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
        )
    }

    /// Accepts attempt `n` of `step` as a cook that ended, with kitchen's
    /// report `text`.
    fn ended(&self, step: &str, n: u32, text: &str) -> (i32, String) {
        self.out(&format!("{step}-a{n}.ended.txt"), text);
        self.accept(&[step, &n.to_string(), "--ended"])
    }

    fn read(&self, path: impl AsRef<Path>) -> String {
        fs::read_to_string(self.scratch.join(path)).unwrap()
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.folder.join("accept.log"))
            .unwrap()
            .lines()
            .map(|l| l.split_once(' ').unwrap().1.to_string())
            .collect()
    }
}

fn retry(r: (i32, String)) -> String {
    assert_eq!(r.0, 1, "{}", r.1);
    r.1.strip_prefix("retry: ")
        .expect(&r.1)
        .trim_end()
        .to_string()
}

#[test]
fn intent_stages_its_line_and_the_budget() {
    let r = Review::new();
    r.out(
        "intent-a1.md",
        &INTENT.replace("Minimal fix estimate: +20 net LOC\n", ""),
    );
    assert!(retry(r.accept(&["intent", "1"])).contains("Minimal fix estimate"));
    r.out("intent-a2.md", INTENT);
    assert_eq!(r.accept(&["intent", "2"]), (0, "ok\n".into()));
    assert_eq!(
        r.read("inferred-intent.md"),
        "Inferred intent: It appears to add b.\n"
    );
    assert_eq!(
        r.read("complexity.md"),
        "📐 Complexity budget: expected +20 net LOC · actual +200 · budget ≤ +78 — **over budget** · Quoted ask: ship it · Smaller fix (+20 net LOC): add only b\n"
    );
    let budget: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(r.folder.join("complexity.json")).unwrap())
            .unwrap();
    assert_eq!(
        (budget["expected"].as_i64(), budget["over"].as_bool()),
        (Some(20), Some(true))
    );
    assert_eq!(
        fs::read_to_string(r.folder.join("accepted/intent.md")).unwrap(),
        INTENT
    );
    assert_eq!(
        r.log(),
        [
            "intent a1 retry: there must be exactly one 'Minimal fix estimate: ' line and one 'Smaller fix sketch: ' line",
            "intent a2 ok",
        ]
    );
}

#[test]
fn a_re_review_checks_its_intent_but_keeps_the_frozen_line_and_budget() {
    let frozen = "Inferred intent: It appears to add a.";
    let r = Review::with_frozen_intent(Some(frozen));
    fs::write(r.scratch.join("inferred-intent.md"), format!("{frozen}\n")).unwrap();
    r.out("intent-a1.md", "Inferred intent: none here\n");
    assert!(retry(r.accept(&["intent", "1"])).contains("Minimal fix estimate"));
    r.out("intent-a2.md", INTENT);
    assert_eq!(r.accept(&["intent", "2"]), (0, "ok\n".into()));
    assert_eq!(r.read("inferred-intent.md"), format!("{frozen}\n"));
    assert!(!r.folder.join("complexity.json").exists());
    assert!(!r.scratch.join("complexity.md").exists());
}

#[test]
fn a_specialist_with_probes_waits_for_its_critic() {
    let r = Review::new();
    r.out(
        "shape-a1.md",
        "### Probe 1\n```\n### Probe 1\n```\n### Probe 1\n",
    );
    assert!(retry(r.accept(&["shape", "1"])).contains("duplicate probe IDs"));
    r.out("shape-a2.md", PROBE);
    assert_eq!(r.accept(&["shape", "2"]), (0, "ok\n".into()));
    assert_eq!(r.read("specialists/shape.md"), PROBE);

    r.out(
        "critic-shape-a1.md",
        &CRITIC.replace("**Evidence:** grep\n", ""),
    );
    assert!(retry(r.accept(&["critic-shape", "1"])).contains("Evidence"));
    let stale = format!("{CRITIC}### Probe 9\n**Answer:** yes\n**Evidence:** old\n");
    r.out("critic-shape-a2.md", &stale);
    assert_eq!(r.accept(&["critic-shape", "2"]), (0, "ok\n".into()));
    assert_eq!(
        r.read("specialists/shape.md"),
        format!("{PROBE}\n\n---\n\n{CRITIC}")
    );
}

#[test]
fn a_specialist_without_probes_needs_no_critic() {
    let r = Review::new();
    r.out("copy-a1.md", "I looked around.\n");
    assert!(retry(r.accept(&["copy", "1"])).contains("No probes."));
    r.out("copy-a2.md", NO_PROBES);
    assert_eq!(
        r.accept(&["copy", "2"]),
        (0, "ok: no critic needed\n".into())
    );
    assert_eq!(
        r.read("specialists/copy.md"),
        format!("{NO_PROBES}\n\n---\n\nNo probes.")
    );
}

#[test]
fn a_given_up_critic_unstages_its_specialist() {
    let r = Review::new();
    r.out("shape-a1.md", PROBE);
    r.accept(&["shape", "1"]);
    assert_eq!(
        r.accept(&["critic-shape", "--gave-up"]),
        (0, "gave up\n".into())
    );
    assert!(!r.scratch.join("specialists/shape.md").exists());
    assert_eq!(r.log().last().unwrap(), "critic-shape - gave up");
}

#[test]
fn a_cook_that_ended_without_output_carries_kitchens_reason() {
    let r = Review::new();
    let why = "tmux: create window failed: fork failed: Device not configured";
    // Only the named attempt is checked: attempt 1's rejected output doesn't
    // stand in for an attempt 2 that wrote none, or a draft and ended.
    r.out("copy-a1.md", "no format\n");
    retry(r.accept(&["copy", "1"]));
    assert_eq!(
        retry(r.accept(&["copy", "2"])),
        "no output file out/copy-a2.md"
    );
    r.out("copy-a2.md", "Half a review.\n");
    assert_eq!(
        r.ended("copy", 2, &format!("{why}\nClock out and rehire.\n")),
        (1, format!("ended: {why} Clock out and rehire.\n"))
    );
    assert_eq!(r.accept(&["copy", "--gave-up"]), (0, "gave up\n".into()));
    // An attempt that then ran and failed its checks is no launch failure.
    r.ended("shape", 1, "interrupted");
    r.out("shape-a2.md", "no format\n");
    retry(r.accept(&["shape", "2"]));
    r.accept(&["shape", "--gave-up"]);
    // Output that passes its checks is still only a draft once the cook ended.
    r.out("intent-a1.md", INTENT);
    assert_eq!(
        r.ended("intent", 1, ""),
        (1, "ended: kitchen gave no reason\n".into())
    );
    assert!(!r.folder.join("accepted/intent.md").exists());
    let (ended, _) = knightwatch::accept::unfinished(&r.folder).unwrap();
    assert_eq!(ended.keys().collect::<Vec<_>>(), ["copy", "intent"]);
    // A cook that ran but whose model can't be recorded still ends with
    // kitchen's reason.
    let r = Review::new();
    let sessions = r.folder.join("codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let meta = serde_json::json!({"payload": {"cwd": r.scratch.parent().unwrap()}});
    let turn = r#"{"type":"turn_context","payload":{}}"#;
    let ran = format!(
        "{meta}\n{turn}\nwrite {}\n",
        r.folder.join("out/copy-a1.md").display()
    );
    fs::write(sessions.join("copy.jsonl"), ran).unwrap();
    fs::write(r.folder.join("models"), "").unwrap();
    r.out("copy-a1.ended.txt", why);
    assert_eq!(
        r.accept(&["copy", "1", "--ended"]),
        (1, format!("ended: {why}\n"))
    );
    assert_eq!(r.log(), [format!("copy a1 ended: {why}")]);
    let unreadable = Review::new();
    fs::create_dir(unreadable.folder.join("accept.log")).unwrap();
    assert!(knightwatch::accept::unfinished(&unreadable.folder).is_err());
}

#[test]
fn dead_code_and_momentum_need_any_output() {
    let r = Review::new();
    for (step, staged) in [
        ("dead-code-search", "dead-code.md"),
        ("momentum", "momentum.md"),
    ] {
        r.out(&format!("{step}-a1.md"), " \n\n");
        assert_eq!(retry(r.accept(&[step, "1"])), "the output is empty");
        r.out(&format!("{step}-a2.md"), "found things\n");
        assert_eq!(r.accept(&[step, "2"]), (0, "ok\n".into()));
        assert_eq!(r.read(staged), "found things\n");
    }
    assert_eq!(
        r.accept(&["dead-code-search", "--gave-up"]),
        (0, "gave up\n".into())
    );
    assert!(
        r.read("dead-code.md")
            .starts_with("(dead-code pre-pass failed:")
    );
}

#[test]
fn the_aggregator_ends_with_a_verdict_line() {
    let r = Review::new();
    r.out("aggregator-a1.md", "Review.\n\nVERDICT: LGTM\n");
    assert!(retry(r.accept(&["aggregator", "1"])).contains("VERDICT: APPROVE"));
    for good in [
        "VERDICT: APPROVE",
        "VERDICT: APPROVE — pending: docs",
        "VERDICT: COMMENT",
    ] {
        r.out("aggregator-a2.md", &format!("Review.\n\n{good}\n\n"));
        assert_eq!(r.accept(&["aggregator", "2"]), (0, "ok\n".into()), "{good}");
    }
}

#[test]
fn a_step_outside_the_plan_is_an_error() {
    let r = Review::new();
    for step in ["security", "critic-security", "summary"] {
        let out = Command::new(env!("CARGO_BIN_EXE_knightwatch"))
            .arg("accept")
            .arg(&r.folder)
            .args([step, "1"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{step}");
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn a_refused_angle_is_skipped_without_a_retry() {
    let r = Review::new();
    let skipped = |r: (i32, String)| {
        assert_eq!(r.0, 0, "{}", r.1);
        r.1.strip_prefix("skipped: ")
            .expect(&r.1)
            .trim_end()
            .to_string()
    };
    // In its answer: prose without probes, only when it fails the contract.
    r.out(
        "copy-a1.md",
        "I can’t perform vulnerability discovery here.\n",
    );
    assert_eq!(
        skipped(r.accept(&["copy", "1"])),
        "the model declined the role in its answer"
    );
    assert!(!r.folder.join("accepted/copy.md").exists());
    assert!(!r.scratch.join("specialists/copy.md").exists());
    // Probes that fail their check are retried, whatever the prose says.
    r.out("shape-a1.md", &format!("I can't decide.\n{PROBE}{PROBE}"));
    assert!(retry(r.accept(&["shape", "1"])).contains("duplicate probe IDs"));
    // From Codex: kitchen's `Codex error:` line, in either shape.
    r.out("shape-a2.md", PROBE);
    r.accept(&["shape", "2"]);
    let flagged = r#"turn ended without a final report
Codex error: {"message":"This content was flagged for possible cybersecurity risk. If this seems wrong, try rephrasing your request."}"#;
    assert_eq!(
        skipped(r.ended("critic-shape", 1, flagged)),
        "Codex refused it as a cybersecurity risk"
    );
    assert!(!r.scratch.join("specialists/shape.md").exists());
    let program = "Codex error: {\"message\":\"Join the Trusted Access for Cyber program: https://chatgpt.com/cyber\"}";
    skipped(r.ended("momentum", 1, program));
    // Not a refusal: another error, the cook's own text, or a step the
    // fleet can't review without.
    let own_text = "This content was flagged for possible cybersecurity risk.\nCodex error: {\"message\":\"stream closed\"}";
    for (step, text) in [
        ("copy", "Codex error: {\"message\":\"stream closed\"}"),
        ("copy", own_text),
        ("intent", flagged),
    ] {
        assert_eq!(r.ended(step, 1, text).0, 1, "{step}: {text}");
    }
    let (_, skipped) = knightwatch::accept::unfinished(&r.folder).unwrap();
    // A skipped specialist counts its critic done too.
    let log = "t security a1 skipped: x\nt critic-shape a1 skipped: y\nt momentum a1 skipped: z\n";
    assert_eq!(knightwatch::accept::steps_done(log), 4);
    assert_eq!(
        skipped.iter().collect::<Vec<_>>(),
        ["critic-shape", "momentum"]
    );
}

#[test]
fn a_critic_that_declines_in_prose_withdraws_its_angle() {
    let r = Review::new();
    let spec = format!("{PROBE}\n### Probe 2\n**Q:** is c used?\n");
    let refusal = "I can’t validate suspected vulnerabilities involving private guest messages.\n";
    // Answers that break the contract are retried, even with "I can't" in
    // them; prose with no answers withdraws the angle.
    for (n, critic) in [
        (1, CRITIC.to_string()),
        (
            2,
            format!("{CRITIC}\n### Probe 2\n**Answer:** yes\nI can't confirm this from history\n"),
        ),
    ] {
        r.out("shape-a1.md", &spec);
        assert_eq!(r.accept(&["shape", "1"]), (0, "ok\n".into()));
        r.out(&format!("critic-shape-a{n}.md"), &critic);
        retry(r.accept(&["critic-shape", &n.to_string()]));
        assert!(r.scratch.join("specialists/shape.md").exists());
    }
    r.out("critic-shape-a3.md", refusal);
    assert_eq!(
        r.accept(&["critic-shape", "3"]),
        (
            0,
            "skipped: the model declined the role in its answer\n".into()
        )
    );
    assert!(!r.scratch.join("specialists/shape.md").exists());
    assert!(!r.folder.join("accepted/critic-shape.md").exists());
    let (_, skipped) = knightwatch::accept::unfinished(&r.folder).unwrap();
    assert_eq!(skipped.iter().collect::<Vec<_>>(), ["critic-shape"]);
}
