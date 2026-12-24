use knightwatch::accept::Report;
use knightwatch::child::Watch;
use knightwatch::kitchen::Kitchen;
use knightwatch::pr::{self, PrUrl};
use knightwatch::prompts;
use knightwatch::target::Target;
use knightwatch::{
    branch, github, merge, print_error, print_result, review, status, storage, update,
};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const HELP: &str = "\
knightwatch reviews code on this machine with the hosted knightwatch
reviewer's prompts, and answers APPROVED or NOT APPROVED: a GitHub pull
request's latest pushed commit, posting the result as a new PR comment with
your gh login, or a commit of your branch before any PR, as advice only.

Commands (URL is https://github.com/OWNER/REPO/pull/N):
  knightwatch review pr URL [--guidance \"TEXT\"] [--force] [--no-post]
                            [--whole-pr]
      Review the latest pushed commit (unpushed work is not seen), then
      post the verdict, the final editor's review and each review step's
      output to the PR; a guided run's report stays local. A commit whose
      latest review is complete, against the same base and with the same
      guidance, is answered from it in seconds, unless you pass --whole-pr
      and that review covered only changes; it is posted only if that
      verdict isn't on the PR yet. --force reviews it again. --no-post
      writes nothing to GitHub: comment is null, comment.md is still
      saved. GitHub checks are not read: --guidance is the only way to run
      tests during review. As hosted's re-reviews and
      /srosro-update-review, a re-review covers only what changed since
      the CLI's latest complete review of the PR, with the full diff as
      context; it reviews the full diff when there is no clean delta (a
      rebase, a merge, a new base, the same head again, or the latest
      review skipped a specialist). --whole-pr covers the full diff, as
      /srosro-review, and may still answer from a saved whole-PR review;
      add --force to rerun. Guidance text appears in the PR comment:
        knightwatch review pr https://github.com/acme/app/pull/7 \\
          --guidance \"run just test\"
  knightwatch review branch [--head COMMIT] [--base REF]
                            [--description FILE] [--guidance \"TEXT\"]
      Advice only: review a commit of the branch checked out here (--head,
      default HEAD) against --base (default origin/<default branch>), in a
      worktree of its own, as a whole first review; uncommitted changes
      are not seen. --description is the future PR description: the whole
      branch's intent and size. Nothing is posted; check and merge never
      count it. Needs origin on GitHub.
  knightwatch check URL
      Answer from saved reviews in about a second; starts nothing.
      Neither check nor merge posts anything.
  knightwatch merge URL [-- gh pr merge options]
      Merge with your gh login, pinned to the latest commit, only if it is
      APPROVED: knightwatch merge URL -- --squash (--auto is refused).
  knightwatch status URL [URL...]
      Read-only: whether each PR is ready to merge, and if not, why. Only
      hosted knightwatch's approval of the head counts; a CLI review shows
      as cli but never makes a PR ready. GitHub still decides the merge: a
      required human review or an out-of-date branch can still block it.
      Sign in with gh to run status.
  knightwatch update [--force]
      Replace this executable with the latest release from GitHub if it
      is newer (--force: whatever this build is, even a local one), after
      checking its sha256. While any review runs it changes nothing and
      says so. Exit 0 unless it failed.

Running it as an agent:
  A review runs in a private kitchen of its own (yours gets no tickets or
  reports): about 4 minutes under 500 changed lines, about 7
  above; it stops at 60 minutes. Run it in the background, or with a
  10-minute tool timeout. While it runs, stderr gets a line as each step
  is done. Each review spends model tokens: don't --force a commit that
  has a complete review. A review pr of a PR already under review waits
  for it (stderr says so), then looks the PR up and answers like any
  repeat. Branch reviews run side by side. Never run merge without the
  human's explicit OK for that PR; APPROVED is not permission to merge.

Output: all commands except update print one JSON object on stdout.
  review  pr, head_sha, verdict, reasons, pending (leftovers on an
          approval), report (the HTML report's path), findings (the final
          editor's review, accepted/aggregator.md, or null), comment (the
          posted comment's URL, or null if no comment was posted; stderr
          says if posting failed). A branch
          review has pr and comment null, plus branch, base_sha and
          uncommitted_changes (true if uncommitted changes went unseen).
  check   pr, head_sha, verdict, reasons, findings, reviews (newest
          first: sha, verdict, at, report)
  merge   check's fields, plus merged
  status  prs: one row per URL, in order: url, title, state, head, base,
          labels, ci (state, failing, pending), hosted (APPROVED, NOT
          APPROVED, PENDING, or null), cli,
          ready_to_merge, not_ready (the reasons), merged_at (GitHub's
          ISO-8601 merge time, or null), error (null, or code
          and message).
  For review, check, and merge, exit 0 means approved or merged. Exit 1
  means not approved. Status exits 0 whenever it prints JSON, including
  rows with errors. Exit 2: anything else, with a last
  \"knightwatch: ...\" stderr line saying why.

Reasons, each {\"code\", \"message\"}, and what to do:
  needs_changes      The final editor requested changes. Read its review,
                     fix, push, and review the new commit (for review
                     branch: commit a fix, and review again).
  guidance_failed    The --guidance tests failed. Fix, push (branch:
                     commit), review.
  review_incomplete  A reviewer's output never passed its format checks.
                     Run review again.
  review_infra_failed  A review step did not finish. Nothing is
                     posted. Fix the cause described in the message and
                     run review again.
  no_review          (check, merge) The latest commit needs a review against
                     the current base branch. Run review pr.
  Exit 2 asking to trust the review folder: ask the human to trust
  ~/.knightwatch once (see Review requirements).

Results: ~/.knightwatch/repos/OWNER/REPO/pr-N (or branch)/SHA/REVIEW-ID/
  report.html             the report; give its path to the human
  accepted/aggregator.md  the final editor's review: what to act on
  accepted/STEP.md        each other reviewer's accepted output
  accept.log              each output check: ok, retry or ended (and why),
                          gave up
  models.json             each step's model and effort, as its cook ran
  verdict.json            the saved verdict
  posted.json             the verdict last posted to the PR, and its comment
  Don't edit anything there: later reviews build on it.

Review requirements:
gh signed in; kitchen release 29 or newer; Codex signed in (it runs
every review step); Claude Code signed in (it runs the review kitchen) and
trusting ~/.knightwatch, once: run
  mkdir -p ~/.knightwatch && cd ~/.knightwatch && claude
and answer yes; a clone at ~/plow-pbc/REPO (else one is made under
~/.knightwatch/work/, also trusted once).
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(match run(&args) {
        Ok(code) => code,
        Err(message) => print_error(&message),
    });
}

fn run(args: &[String]) -> Result<i32, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        []
        | ["-h" | "--help" | "help"]
        | ["status" | "review", "-h" | "--help"]
        | ["review", "pr" | "branch", "-h" | "--help"] => {
            print!("{HELP}");
            Ok(0)
        }
        ["-V" | "--version"] => {
            let build = option_env!("KNIGHTWATCH_BUILD_NUMBER").unwrap_or("local");
            println!("knightwatch {} ({build})", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        ["update", ref flags @ ..] => {
            let flags = parse_flags(flags, &[], &["--force"]).ok_or_else(|| unrecognized(&args))?;
            let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
            let exe = std::env::current_exe().and_then(|e| e.canonicalize());
            let exe = exe.map_err(|e| format!("couldn't find this executable: {e}"))?;
            let build = option_env!("KNIGHTWATCH_BUILD_NUMBER").and_then(|b| b.parse().ok());
            let force = flags.contains_key("--force");
            let said = update::run(Path::new(&home), &exe, build, force, &update::curl)?;
            println!("knightwatch: {said}");
            Ok(0)
        }
        ["review", "pr", url, ref flags @ ..] => {
            // --changes-only, once needed for what is now the default, is ignored.
            let switches = ["--force", "--no-post", "--whole-pr", "--changes-only"];
            let flags = parse_flags(flags, &["--guidance"], &switches)
                .ok_or_else(|| unrecognized(&args))?;
            let url = PrUrl::parse(url)?;
            review(
                || pr::look_up(&url),
                Some(&url),
                flags.get("--guidance").copied(),
                flags.contains_key("--force"),
                !flags.contains_key("--no-post"),
                flags.contains_key("--whole-pr"),
            )
        }
        ["review", "branch", ref flags @ ..] => {
            let valued = ["--head", "--base", "--description", "--guidance"];
            let flags = parse_flags(flags, &valued, &[]).ok_or_else(|| unrecognized(&args))?;
            let value = |name| flags.get(name).copied();
            let target = || {
                let (head, base) = (value("--head"), value("--base"));
                branch::look_up(Path::new("."), head, base, value("--description"), &pr::gh)
            };
            review(target, None, value("--guidance"), false, false, false)
        }
        ["review", ..] => Err(format!(
            "say which review: knightwatch review pr <PR URL> [--guidance TEXT] [--force] [--no-post] \
             [--whole-pr], or knightwatch review branch [--head COMMIT] [--base REF] [--description FILE] [--guidance TEXT]; got {args:?}"
        )),
        ["status", ref urls @ ..] if !urls.is_empty() => {
            let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
            println!("{}", status::run(urls, Path::new(&home))?);
            Ok(0)
        }
        ["check", url] => Ok(print_result(&storage::check(&PrUrl::parse(url)?)?)),
        ["merge", url] => merge(url, &[]),
        ["merge", url, "--", ref options @ ..] => merge(url, options),
        ["accept", folder, step, "--gave-up"] => accept(folder, step, Report::GaveUp),
        ["accept", folder, step, n] => accept(folder, step, Report::Done(attempt(n)?)),
        ["accept", folder, step, n, "--ended"] => accept(folder, step, Report::Ended(attempt(n)?)),
        // Prints a step's assembled prompt for a PR; for development.
        ["prompt", step, url] => {
            let target = pr::look_up(&PrUrl::parse(url)?)?;
            print!("{}", prompts::assemble(step, &target.facts())?);
            Ok(0)
        }
        _ => Err(unrecognized(&args)),
    }
}

fn unrecognized(args: &[&str]) -> String {
    format!("unrecognized arguments {args:?}; see knightwatch --help")
}

/// `args` by name: each of `valued` takes the next argument, and each of
/// `switches` none. None for anything else, or a flag given twice.
fn parse_flags<'a>(
    args: &[&'a str],
    valued: &[&str],
    switches: &[&str],
) -> Option<HashMap<&'a str, &'a str>> {
    let mut flags = HashMap::new();
    let mut args = args.iter();
    while let Some(&flag) = args.next() {
        let value = match flag {
            _ if switches.contains(&flag) => "",
            _ if valued.contains(&flag) => args.next()?,
            _ => return None,
        };
        flags.insert(flag, value).is_none().then_some(())?;
    }
    Some(flags)
}

/// Only a PR review is reused or posted, and only one of a PR runs at a time.
fn review(
    look_up: impl FnOnce() -> Result<Target, String>,
    pr: Option<&PrUrl>,
    guidance: Option<&str>,
    force: bool,
    post: bool,
    whole_pr: bool,
) -> Result<i32, String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let stop = stop_on_signal()?;
    // Held through the result; the head is looked up once it is held, so a
    // push while waiting is reviewed rather than refused.
    let watch = Watch::new(&stop, None);
    let _lock = pr.map(|url| storage::lock_pr(&home, url)).transpose()?;
    let _running = update::hold_for_review(&home)?;
    let target = &look_up()?;
    drop(watch);
    let pr_url = target.pr_url();
    // A complete review of this head, base and guidance is answered again.
    let saved = match pr_url.filter(|_| !force) {
        None => None,
        Some(url) => storage::History::load(&home, url)?
            .reusable(target, guidance, whole_pr)
            .map(|(at, folder)| (at, folder.to_path_buf())),
    };
    let (folder, at) = match saved {
        Some((at, folder)) => {
            let _watch = Watch::new(&stop, None);
            github::confirm_head(&pr::gh, target)?;
            (folder, at)
        }
        None => {
            let f = review::run(
                target,
                &home,
                &pr::gh,
                &Kitchen::from_env(&home),
                review::Options {
                    guidance,
                    whole_pr,
                    deadline: review::DEADLINE,
                },
                &stop,
            )?;
            (f.folder, f.at)
        }
    };
    let (mut result, body) = review::finalize(target, &folder, &at)?;
    let _watch = Watch::new(&stop, None);
    // Posted unless this verdict of the review is already on the PR.
    let post = post && storage::posted_verdict(&folder).as_deref() != result["verdict"].as_str();
    let to = pr_url.zip(body).filter(|_| post);
    result["comment"] = match to.map(|(url, body)| github::post_review(&pr::gh, url, &body)) {
        Some(Ok(url)) => {
            if let Err(e) = storage::record_post(&folder, &result["verdict"], &url) {
                print_error(&e);
            }
            url.into()
        }
        Some(Err(e)) => {
            print_error(&format!("could not post to the PR: {e}"));
            serde_json::Value::Null
        }
        None => serde_json::Value::Null,
    };
    Ok(print_result(&result))
}

fn merge(url: &str, options: &[&str]) -> Result<i32, String> {
    let url = PrUrl::parse(url)?;
    let stop = stop_on_signal()?;
    let _watch = Watch::new(&stop, None);
    Ok(print_result(&merge::run(&url, options)?))
}

fn stop_on_signal() -> Result<Arc<AtomicBool>, String> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, stop.clone()).map_err(|e| e.to_string())?;
    }
    Ok(stop)
}

/// For the review kitchen's sous: checks and stages a step's output.
fn attempt(n: &str) -> Result<u32, String> {
    n.parse()
        .map_err(|_| format!("the attempt must be a number; got {n:?}"))
}

fn accept(folder: &str, step: &str, report: Report) -> Result<i32, String> {
    let outcome = knightwatch::accept::accept(Path::new(folder), step, report)?;
    println!("{}", outcome.line());
    Ok(outcome.exit_code())
}
