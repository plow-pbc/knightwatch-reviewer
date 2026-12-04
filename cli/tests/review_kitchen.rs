//! `review` against a fixture repository and a fake `kitchen`: the review
//! folder it plans, the kitchen it opens, and what it leaves behind when it
//! finishes, passes its deadline or is interrupted.

use knightwatch::kitchen::Kitchen;
use knightwatch::plan::Plan;
use knightwatch::pr::{Pr, PrUrl};
use knightwatch::review;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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
        ["pr", "view"] => Ok(format!("{head}\n")),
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
  --version) echo "kitchen 0.1.0 (15)" ;;
  open) pwd -P > "{k}/cwd"; mkdir -p "{k}/wiki/rev" "{k}/locks"; : > "{k}/locks/rev.lock"
        if [ "$(cat "{k}/stall" 2>/dev/null)" = open ]; then exec sleep 30; fi
        if [ -f "{k}/open-fails" ]; then echo "ERR_KITCHEN sous can't take tickets" >&2; exit 1; fi
        echo '{{"agent":"sous","wiki_created":"{k}/wiki/rev"}}' ;;
  ls) printf '{{"kitchens":[{{"id":"other","cwd":"/elsewhere"}},{{"id":"rev","cwd":"%s"}}]}}\n' "$(cat "{k}/cwd")" ;;
  ticket) if [ "$(cat "{k}/stall" 2>/dev/null)" = ticket ]; then exec sleep 30; fi
          if [ -f "{k}/finish" ]; then echo '{{"done":true,"gave_up":[]}}' > "$(cat "{k}/cwd")/result.json"; fi; echo '{{}}' ;;
  close) echo '{{"closed":true}}' ;;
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

    fn pr(&self) -> Pr {
        Pr {
            url: PrUrl::parse("https://github.com/acme/widgets/pull/7").unwrap(),
            title: "Add b".into(),
            body: "Adds b.".into(),
            author: "octo".into(),
            head_sha: self.head.clone(),
            base_branch: "main".into(),
            visibility: "private".into(),
            linked_issues: vec![],
        }
    }

    fn kitchen(&self) -> Kitchen {
        Kitchen {
            program: self.root.join("kitchen-bin"),
            root: self.kh.clone(),
        }
    }

    fn run(&self, deadline: Duration, stop: &Arc<AtomicBool>) -> Result<review::Finished, String> {
        let remote = format!("file://{}", self.origin.display());
        review::run(
            &self.pr(),
            &self.home,
            &remote,
            &head_only_gh(&self.head),
            &self.kitchen(),
            deadline,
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
fn a_finished_review_keeps_its_planned_folder() {
    let fx = Fx::new();
    fs::write(fx.kh.join("finish"), "").unwrap();
    let finished = fx.run(review::DEADLINE, &Arc::default()).unwrap();
    let folder = finished.folder;
    assert_eq!(finished.staged.changed_lines, 30);
    fx.assert_closed_and_clean();

    assert_eq!(folder.parent().unwrap(), fx.pr_folder().join(&fx.head));
    let calls = fx.calls();
    assert_eq!(&calls[..2], ["--version", "open --detach"]);
    // Opened in the review folder, which is in no repository: kitchen names
    // its wiki after that folder, not after the reviewed repo.
    let opened_in = fs::read_to_string(fx.kh.join("calls")).unwrap();
    let opened_in = opened_in.lines().nth(1).unwrap().split('|').next().unwrap();
    assert_eq!(Path::new(opened_in), folder);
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

    let plan = Plan::read(&folder).unwrap();
    assert_eq!(plan.review_folder, folder);
    assert_eq!(plan.net_lines, 30);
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
    assert_eq!(
        fs::read_to_string(folder.join("playbook.md")).unwrap(),
        knightwatch::plan::PLAYBOOK
    );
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
        "#!/bin/sh\necho 'kitchen 0.1.0 (14)'\n",
    );
    let err = fx.run(review::DEADLINE, &Arc::default()).unwrap_err();
    assert!(err.contains("release 15 or newer"), "{err}");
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
    let bin = fx.root.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::rename(fx.root.join("kitchen-bin"), bin.join("kitchen")).unwrap();
    script(
        &bin.join("gh"),
        &format!(
            r#"#!/bin/sh
case "$1 $2" in
  "pr view") case "$*" in *--jq*) echo '{0}'; exit ;; esac
             echo '{{"title":"Add b","body":"Adds b.","author":{{"login":"octo"}},"headRefOid":"{0}","baseRefName":"main"}}' ;;
  "repo view") echo '{{"visibility":"PRIVATE"}}' ;;
  *) exit 1 ;;
esac
"#,
            fx.head
        ),
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let child = Command::new(env!("CARGO_BIN_EXE_knightwatch"))
        .args(["review", "https://github.com/acme/widgets/pull/7"])
        .env("PATH", path)
        .env("HOME", &fx.home)
        .env("KITCHEN_HOME", &fx.kh)
        .env("KITCHEN_INSTANCE", "/the/callers/kitchen")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.file://{}.insteadOf", fx.origin.display()),
        )
        .env("GIT_CONFIG_VALUE_0", "https://github.com/acme/widgets.git")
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
