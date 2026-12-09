//! `review branch` on the binary, against a caller's checkout, a fake `gh`
//! and a fake `kitchen` whose sous approves.

use knightwatch::github::NO_CONVERSATION;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ORIGIN: &str = "https://github.com/acme/widgets.git";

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

fn script(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A caller's checkout on branch `feature`, one commit past `origin/main`,
/// with a home folder, and fake `gh` and `kitchen` keeping state in `state/`.
struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    state: PathBuf,
    base: String,
    head: String,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (repo, home, state, bin) = (
            root.join("repo"),
            root.join("home"),
            root.join("state"),
            root.join("bin"),
        );
        for dir in [&repo, &home, &state, &bin] {
            fs::create_dir(dir).unwrap();
        }
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["remote", "add", "origin", ORIGIN]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &base]);
        git(&repo, &["switch", "--quiet", "-c", "feature"]);
        let lines: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        fs::write(repo.join("b.txt"), lines).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "Add b"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let s = state.display();
        script(
            &bin.join("gh"),
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{s}/gh-calls"
case "$1 $2" in
  "repo view") [ "$3" = "{ORIGIN}" ] || {{ echo "expected the \"[HOST/]OWNER/REPO\" format, got \"$3\"" >&2; exit 1; }}
               echo '{{"nameWithOwner":"acme/widgets","visibility":"INTERNAL","defaultBranchRef":{{"name":"main"}}}}' ;;
  "api user") echo me ;;
  "pr view") printf '{{"headRefOid":"%s"}}\n' "$(cat "{s}/pr-head")" ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#
            ),
        );
        script(
            &bin.join("kitchen"),
            &format!(
                r#"#!/bin/sh
case "$1" in
  --version) echo "kitchen 0.1.0 (23)" ;;
  open) pwd -P > "{s}/cwd"; echo '{{"agent":"sous"}}' ;;
  ls) printf '{{"kitchens":[{{"id":"rev","cwd":"%s"}}]}}\n' "$(cat "{s}/cwd")" ;;
  ticket) "{s}/sous" "$(cat "{s}/cwd")" || exit 1; echo '{{}}' ;;
  close) echo '{{"closed":true}}' ;;
  status) echo '{{"agents":[]}}' ;;
  *) echo "unexpected kitchen $*" >&2; exit 1 ;;
esac
"#
            ),
        );
        // Keeps what the cooks would see, commits in the caller's checkout
        // mid-review, then approves.
        script(
            &state.join("sous"),
            &format!(
                r#"#!/bin/sh
set -eu
folder="$1"
kw="{kw}"
worktree=$(sed -n 's/^  "worktree": "\([^"]*\)".*/\1/p' "$folder/plan.json")
git -C "$worktree" rev-parse HEAD > "{s}/worktree-head"
cp -R "$worktree/.codex-scratch" "{s}/scratch"
cp -R "$folder/prompts" "{s}/prompts"
echo late > "{repo}/c.txt"
git -C "{repo}" add c.txt
git -C "{repo}" -c user.name=F -c user.email=f@example.com commit --quiet -m late
printf 'Inferred intent: Add b.\nMinimal fix estimate: 3 net LOC\nSmaller fix sketch: Add the file.\n' > "$folder/out/intent-a1.md"
"$kw" accept "$folder" intent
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
                kw = env!("CARGO_BIN_EXE_knightwatch"),
                repo = repo.display(),
            ),
        );
        Fx {
            _tmp: tmp,
            root,
            repo,
            home,
            state,
            base,
            head,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let bin = self.root.join("bin");
        Command::new(env!("CARGO_BIN_EXE_knightwatch"))
            .args(args)
            .current_dir(&self.repo)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("HOME", &self.home)
            .env("KITCHEN_HOME", self.state.join("kitchen"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }

    fn approved(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn staged(&self, name: &str) -> String {
        fs::read_to_string(self.state.join("scratch").join(name)).unwrap()
    }

    fn gh_calls(&self) -> String {
        fs::read_to_string(self.state.join("gh-calls")).unwrap_or_default()
    }

    /// The command exits 2 with one stderr line, having made nothing.
    fn refused(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr}");
        assert!(!self.home.join(".knightwatch").exists(), "{args:?}");
        stderr
    }
}

#[test]
fn a_branch_review_is_advisory_pinned_and_reads_only_the_repo_and_login() {
    let fx = Fx::new();
    fs::write(fx.repo.join("a.txt"), "edited, not committed\n").unwrap();
    fs::write(fx.repo.join("desc.md"), "Adds b, for the whole branch.\n").unwrap();
    let result = fx.approved(&["review", "branch", "--description", "desc.md"]);

    assert_eq!(result["verdict"], "APPROVED");
    assert_eq!(result["pr"], Value::Null);
    assert_eq!(result["comment"], Value::Null);
    assert_eq!(result["branch"], "feature");
    assert_eq!(result["head_sha"], fx.head.as_str());
    assert_eq!(result["base_sha"], fx.base.as_str());
    assert_eq!(result["uncommitted_changes"], true);
    // Only the repository and the login were asked for: nothing posted.
    assert_eq!(
        fx.gh_calls(),
        format!(
            "repo view {ORIGIN} --json nameWithOwner,visibility,defaultBranchRef\napi user --jq .login\n"
        )
    );
    // The worktree was at the pinned head; the commit made mid-review and
    // the uncommitted edit are not in the diff.
    let worktree_head = fs::read_to_string(fx.state.join("worktree-head")).unwrap();
    assert_eq!(worktree_head.trim(), fx.head);
    assert_ne!(git(&fx.repo, &["rev-parse", "HEAD"]), fx.head);
    let diff = fx.staged("diff.patch");
    assert!(diff.contains("+++ b/b.txt"), "{diff}");
    assert!(!diff.contains("c.txt") && !diff.contains("a.txt"), "{diff}");
    assert_eq!(fx.staged("pr-comments.md"), NO_CONVERSATION);
    assert_eq!(
        fx.staged("author-intent.md"),
        "## PR Title\nfeature\n\n## PR Description (author's own explanation)\n\nAdds b, for the whole branch."
    );
    // Named as no PR could be, with no step told to fetch from a PR.
    let prompts = fs::read_dir(fx.state.join("prompts")).unwrap();
    for prompt in prompts {
        let path = prompt.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("acme/widgets#"), "{}", path.display());
        assert!(!text.contains("gh pr diff N"), "{}", path.display());
    }
    let security = fs::read_to_string(fx.state.join("prompts/security.md")).unwrap();
    assert!(
        security.contains("**PR:** acme/widgets@feature\n"),
        "{security}"
    );
    assert!(security.contains("**Repository visibility:** internal\n"));
    // Advice, saved by branch; the caller's repository is left as it was.
    let report = PathBuf::from(result["report"].as_str().unwrap());
    let folder = fx
        .home
        .join(".knightwatch/repos/acme/widgets/branch-feature")
        .join(&fx.head);
    assert!(report.starts_with(&folder), "{}", report.display());
    let html = fs::read_to_string(&report).unwrap();
    assert!(html.contains(&format!(
        "Advisory branch review of feature: head {} against origin/main at {}",
        fx.head, fx.base
    )));
    assert!(html.contains("Uncommitted changes to tracked files were not included."));
    assert_eq!(git(&fx.repo, &["worktree", "list"]).lines().count(), 1);
    assert!(
        !fx.home
            .join(".knightwatch/work/acme/widgets/branch-feature")
            .exists()
    );

    // check and merge answer for the PR alone, even at the approved head.
    let url = "https://github.com/acme/widgets/pull/7";
    fs::write(fx.state.join("pr-head"), &fx.head).unwrap();
    for args in [vec!["check", url], vec!["merge", url, "--", "--squash"]] {
        let out = fx.run(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer["reasons"][0]["code"], "no_review", "{answer}");
    }
    assert!(!fx.gh_calls().contains("pr merge"));
    println!(
        "branch review exit 0: {} at {}, pr null",
        result["verdict"], result["head_sha"]
    );
}

#[test]
fn head_pins_an_earlier_commit_and_rulings_are_the_operators_thread() {
    let fx = Fx::new();
    fs::write(fx.repo.join("d.txt"), "later\n").unwrap();
    git(&fx.repo, &["add", "d.txt"]);
    git(&fx.repo, &["commit", "--quiet", "-m", "Add d"]);
    fs::write(fx.repo.join("rulings.txt"), "Probe 2 is deferred.\n").unwrap();
    let result = fx.approved(&[
        "review",
        "branch",
        "--head",
        "HEAD~1",
        "--rulings",
        "rulings.txt",
    ]);
    assert_eq!(result["head_sha"], fx.head.as_str());
    assert_eq!(result["uncommitted_changes"], false);
    assert!(!fx.staged("diff.patch").contains("d.txt"));
    let thread = fx.staged("pr-comments.md");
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
fn refusals_and_wrong_forms_exit_2_and_make_nothing() {
    let fx = Fx::new();
    for args in [
        vec!["review"],
        vec!["review", "https://github.com/acme/widgets/pull/7"],
        vec!["review", "branch", "--no-post"],
        vec![
            "review",
            "pr",
            "https://github.com/acme/widgets/pull/7",
            "--head",
            "HEAD",
        ],
    ] {
        fx.refused(&args);
    }
    assert!(
        fx.refused(&["review"])
            .contains("knightwatch review branch")
    );
    assert!(
        fx.refused(&["review", "branch", "--description", "missing.md"])
            .contains("couldn't read missing.md")
    );
    assert!(
        fx.refused(&["review", "branch", "--base", "origin/nope"])
            .contains("run git fetch")
    );
    git(&fx.repo, &["branch", "other", "main"]);
    git(&fx.repo, &["switch", "--quiet", "other"]);
    fs::write(fx.repo.join("o.txt"), "other\n").unwrap();
    git(&fx.repo, &["add", "o.txt"]);
    git(&fx.repo, &["commit", "--quiet", "-m", "other"]);
    git(&fx.repo, &["switch", "--quiet", "feature"]);
    assert!(
        fx.refused(&["review", "branch", "--head", "other"])
            .contains("is not on the current branch feature")
    );
    // origin isn't GitHub, though upstream is; then there is no origin.
    git(&fx.repo, &["remote", "add", "upstream", ORIGIN]);
    git(
        &fx.repo,
        &["remote", "set-url", "origin", "/srv/git/widgets.git"],
    );
    assert!(
        fx.refused(&["review", "branch"])
            .contains("isn't a GitHub repository")
    );
    git(&fx.repo, &["remote", "remove", "origin"]);
    assert!(
        fx.refused(&["review", "branch"])
            .contains("no origin remote")
    );
    git(&fx.repo, &["switch", "--quiet", "--detach"]);
    assert!(
        fx.refused(&["review", "branch"])
            .contains("git switch -c <name>")
    );
    for call in fx.gh_calls().lines() {
        assert!(
            call.starts_with("repo view ") || call == "api user --jq .login",
            "{call}"
        );
    }
}
