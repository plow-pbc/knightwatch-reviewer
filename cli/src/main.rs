use knightwatch::child::Watch;
use knightwatch::kitchen::Kitchen;
use knightwatch::pr::{self, PrUrl};
use knightwatch::prompts::{self, Facts};
use knightwatch::{branch, github, merge, print_error, print_result, review, storage};
use signal_hook::consts::{SIGINT, SIGTERM};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const HELP: &str = "\
knightwatch reviews a GitHub pull request on this machine with the hosted
knightwatch reviewer's prompts, and answers APPROVED or NOT APPROVED for the
PR's latest pushed commit. Each review posts its result as a new PR
comment with your gh login: one comment per review.

Commands (URL is https://github.com/OWNER/REPO/pull/N):
  knightwatch review URL [--guidance \"TEXT\"] [--force] [--no-post]
      Review the latest pushed commit (unpushed work is not seen), then
      post the verdict, the final editor's review and each review step's
      output to the PR; a guided run's report stays local. A commit whose
      latest review is complete and ran with the same guidance is answered
      from it in seconds, and posted only if that verdict isn't on the PR
      yet; --force reviews it again. --no-post writes nothing to GitHub:
      comment is null, comment.md is still saved. GitHub checks are not
      read: --guidance is the only way to run tests during review. Its
      text appears in the PR comment:
        knightwatch review https://github.com/acme/app/pull/7 \\
          --guidance \"run just test\"
  knightwatch check URL
      Answer from saved reviews in about a second; starts nothing.
      Neither check nor merge posts anything.
  knightwatch merge URL [-- gh pr merge options]
      Merge with your gh login, pinned to the latest commit, only if it is
      APPROVED: knightwatch merge URL -- --squash (--auto is refused).

Running it as an agent:
  A review runs 15-20 agents in a private kitchen of its own (yours gets no
  tickets or reports) and takes several minutes, about 5 for a 100-line PR;
  it stops at 60 minutes. Run it in the background, or with a 10-minute tool
  timeout. While it runs, stderr gets a line as each step is done. Each
  review spends model tokens: don't --force a commit that has a complete
  review. One review at a time per PR. Never run merge without the human's
  explicit OK for that PR; APPROVED is not permission to merge.

Output: one JSON object on stdout.
  review  pr, head_sha, verdict, reasons, pending (leftovers on an
          approval), report (the HTML report's path), findings (the final
          editor's review, accepted/aggregator.md, or null), comment (the
          URL of the comment posted; null if the verdict was already
          posted, or, with a stderr line, if posting failed)
  check   pr, head_sha, verdict, reasons, findings, reviews (newest
          first: sha, verdict, at, report)
  merge   check's fields, plus merged
  Exit 0: approved (merge: merged). Exit 1: not approved (merge: nothing
  merged). Exit 2: anything else, with a last \"knightwatch: ...\" stderr
  line saying why.

Reasons, each {\"code\", \"message\"}, and what to do:
  needs_changes      The final editor requested changes. Read its review,
                     fix, push, and review the new commit.
  guidance_failed    The --guidance tests failed. Fix, push, review.
  review_incomplete  A reviewer's output never passed its format checks.
                     Run review again.
  no_review          (check, merge) The latest commit has no saved review.
                     Run review.
  Exit 2 asking to trust the review folder: ask the human to trust
  ~/.knightwatch once (see Needs).

Results: ~/.knightwatch/repos/OWNER/REPO/pr-N/SHA/REVIEW-ID/
  report.html             the report; give its path to the human
  accepted/aggregator.md  the final editor's review: what to act on
  accepted/STEP.md        each other reviewer's accepted output
  accept.log              each output check: ok, retry (and why), gave up
  models.json             each step's model and effort, as its cook ran
  verdict.json            the saved verdict
  posted.json             the verdict last posted to the PR, and its comment
  Don't edit anything there: later reviews build on it.

Needs: gh signed in; kitchen release 23 or newer; Codex signed in (it runs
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
        [] | ["-h" | "--help" | "help"] => {
            print!("{HELP}");
            Ok(0)
        }
        ["-V" | "--version"] => {
            println!("knightwatch {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        ["review", "pr", url, ref flags @ ..] => {
            let flags = parse_flags(flags, &["--guidance"], &["--force", "--no-post"])
                .ok_or_else(|| unrecognized(&args))?;
            review(
                url,
                flags.get("--guidance").copied().flatten(),
                flags.contains_key("--force"),
                !flags.contains_key("--no-post"),
            )
        }
        ["review", "branch", ref flags @ ..] => {
            let valued = [
                "--head",
                "--base",
                "--description",
                "--rulings",
                "--guidance",
            ];
            let flags =
                parse_flags(flags, &valued, &["--force"]).ok_or_else(|| unrecognized(&args))?;
            let value = |name| flags.get(name).copied().flatten();
            let target = branch::Args {
                head: value("--head"),
                base: value("--base"),
                description: value("--description"),
                rulings: value("--rulings"),
            };
            review_branch(&target, value("--guidance"), flags.contains_key("--force"))
        }
        ["review", ..] => Err(format!(
            "say which kind of review: knightwatch review pr <PR URL> [--guidance TEXT] [--force] [--no-post], \
             or knightwatch review branch [--head COMMIT] [--base REF] [--description FILE] [--rulings FILE] [--guidance TEXT] [--force]; got {args:?}"
        )),
        ["check", url] => Ok(print_result(&storage::check(&PrUrl::parse(url)?)?)),
        ["merge", url] => merge(url, &[]),
        ["merge", url, "--", ref options @ ..] => merge(url, options),
        ["accept", folder, step] => accept(folder, step, false),
        ["accept", folder, step, "--gave-up"] => accept(folder, step, true),
        // Prints a step's assembled prompt for a PR; for development.
        ["prompt", step, url] => {
            let pr = pr::look_up(&PrUrl::parse(url)?)?;
            let facts = Facts {
                pr_id: pr.url.id(),
                pr_title: pr.title,
                pr_url: pr.url.url(),
                pr_author: pr.author,
                repo_visibility: pr.visibility,
            };
            print!("{}", prompts::assemble(step, &facts)?);
            Ok(0)
        }
        _ => Err(unrecognized(&args)),
    }
}

fn unrecognized(args: &[&str]) -> String {
    format!("unrecognized arguments {args:?}; see knightwatch --help")
}

/// `args` by name: each of `valued` takes the next argument, once; each of
/// `switches` takes none. None if any argument is something else.
fn parse_flags<'a>(
    args: &[&'a str],
    valued: &[&str],
    switches: &[&str],
) -> Option<HashMap<&'a str, Option<&'a str>>> {
    let mut flags = HashMap::new();
    let mut args = args.iter();
    while let Some(&flag) = args.next() {
        if switches.contains(&flag) {
            flags.insert(flag, None);
        } else if valued.contains(&flag) && !flags.contains_key(flag) {
            flags.insert(flag, Some(*args.next()?));
        } else {
            return None;
        }
    }
    Some(flags)
}

fn review(url: &str, guidance: Option<&str>, force: bool, post: bool) -> Result<i32, String> {
    let pr = pr::look_up(&PrUrl::parse(url)?)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let stop = stop_on_signal()?;
    // A complete review of this head with this guidance is answered again.
    let saved = match force {
        true => None,
        false => storage::History::load(&home, &pr.url)?
            .reusable(&pr.head_sha, guidance)
            .map(|(at, folder)| (at, folder.to_path_buf())),
    };
    let (folder, at) = match saved {
        Some((at, folder)) => {
            let _watch = Watch::new(&stop, None);
            github::confirm_head(&pr::gh, &pr.url, &pr.head_sha)?;
            (folder, at)
        }
        None => {
            let f = review::run(
                &pr,
                &home,
                &pr.url.git_url(),
                &pr::gh,
                &Kitchen::from_env(&home),
                review::Options {
                    guidance,
                    deadline: review::DEADLINE,
                },
                &stop,
            )?;
            (f.folder, f.at)
        }
    };
    let (mut result, body) = review::finalize(&pr, &folder, &at)?;
    let _watch = Watch::new(&stop, None);
    // Posted unless this verdict of the review is already on the PR.
    let post = post && storage::posted_verdict(&folder).as_deref() != result["verdict"].as_str();
    result["comment"] = match post.then(|| github::post_review(&pr::gh, &pr.url, &body)) {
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

fn review_branch(
    target: &branch::Args,
    guidance: Option<&str>,
    force: bool,
) -> Result<i32, String> {
    let here =
        std::env::current_dir().map_err(|e| format!("couldn't read the current folder: {e}"))?;
    let (pr, branch) = branch::look_up(&here, target, &pr::gh)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let stop = stop_on_signal()?;
    let saved = match force {
        true => None,
        false => storage::History::load_dir(&storage::branch_dir(&home, &pr.url, &branch.name))?
            .reusable(&pr.head_sha, guidance)
            .map(|(at, folder)| (at, folder.to_path_buf())),
    };
    let (folder, at) = match saved {
        Some((at, folder)) => (folder, at),
        None => {
            let f = review::run_branch(
                &pr,
                &branch,
                &home,
                &pr::gh,
                &Kitchen::from_env(&home),
                review::Options {
                    guidance,
                    deadline: review::DEADLINE,
                },
                &stop,
            )?;
            (f.folder, f.at)
        }
    };
    let (result, _) = review::finalize_branch(&pr, &branch, &folder, &at)?;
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
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, stop.clone()).map_err(|e| e.to_string())?;
    }
    Ok(stop)
}

/// For the review kitchen's sous: checks and stages a step's output.
fn accept(folder: &str, step: &str, gave_up: bool) -> Result<i32, String> {
    let outcome = knightwatch::accept::accept(Path::new(folder), step, gave_up)?;
    println!("{}", outcome.line());
    Ok(outcome.exit_code())
}
