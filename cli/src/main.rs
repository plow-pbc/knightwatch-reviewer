use knightwatch::kitchen::Kitchen;
use knightwatch::pr::{self, PrUrl};
use knightwatch::print_error;
use knightwatch::prompts::{self, Facts};
use signal_hook::consts::{SIGINT, SIGTERM};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const HELP: &str = "\
knightwatch runs a knightwatch review of a GitHub pull request on your own
machine and answers APPROVED or NOT APPROVED for its latest commit.

Usage:
  knightwatch review <PR URL> [--guidance \"TEXT\"]
      Review the PR's latest commit and print the verdict. --guidance is
      free text, and the only way the review runs code.
  knightwatch check <PR URL>
      Answer from saved reviews, with the PR's review history.
  knightwatch merge <PR URL> [-- gh merge options]
      Merge with your gh login, pinned to the latest commit, only if it
      is APPROVED.

The PR URL is https://github.com/OWNER/REPO/pull/N.
Each command prints one JSON object. Exit 0: approved or merged.
Exit 1: not approved. Exit 2: anything else, with one line on stderr.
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
        ["review", url] => review(url),
        ["review", url, "--guidance", _] => not_built("review --guidance", url),
        ["check", url] => not_built("check", url),
        ["merge", url] => not_built("merge", url),
        ["merge", url, "--", ..] => not_built("merge", url),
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
        _ => Err(format!(
            "unrecognized arguments {args:?}; see knightwatch --help"
        )),
    }
}

/// Runs the review to a finished review folder, then stops: the verdict
/// comes in a later release.
fn review(url: &str) -> Result<i32, String> {
    let pr = pr::look_up(&PrUrl::parse(url)?)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, stop.clone()).map_err(|e| e.to_string())?;
    }
    let kitchen = Kitchen::from_env(&home);
    let finished = knightwatch::review::run(
        &pr,
        &home,
        &pr.url.git_url(),
        &pr::gh,
        &kitchen,
        knightwatch::review::DEADLINE,
        &stop,
    )?;
    Err(format!(
        "the review finished in {}, but its verdict isn't built yet",
        finished.folder.display()
    ))
}

/// For the review kitchen's sous: checks and stages a step's output.
fn accept(folder: &str, step: &str, gave_up: bool) -> Result<i32, String> {
    let outcome = knightwatch::accept::accept(Path::new(folder), step, gave_up)?;
    println!("{}", outcome.line());
    Ok(outcome.exit_code())
}

/// Looks the PR up, then stops: the command itself comes in a later release.
fn not_built(command: &str, url: &str) -> Result<i32, String> {
    pr::look_up(&PrUrl::parse(url)?)?;
    Err(format!("{command} isn't built yet"))
}
