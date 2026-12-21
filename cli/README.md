# knightwatch

`knightwatch` is a command-line tool that runs a knightwatch code review of a GitHub pull request, or of a branch with no PR yet, on your own machine—using the same `prompts/` as the hosted knightwatch reviewer bot—and tells you `APPROVED` or `NOT APPROVED`.

## Who it's for

Developers (or AI agents working for them, such as a kitchen sous) reviewing their own pull requests during local development, before or instead of waiting for the hosted bot.

## Quick start

On an Apple Silicon Mac or x86_64 Linux, install the latest release as `~/.local/bin/knightwatch` (a single binary with knightwatch's prompts built in), then keep it current with `~/.local/bin/knightwatch update`. Put `~/.local/bin` on your PATH ahead of `~/.cargo/bin`, so `knightwatch` is the release:

```bash
f=$(mktemp) && curl -q -fsSL https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download/install.sh -o "$f" && sh "$f"
```

For development, `cargo install --path cli` installs a local build in `~/.cargo/bin`, which `~/.cargo/bin/knightwatch update` leaves alone unless given `--force`. A `~/.local/bin/knightwatch` without `update` (release 1, or a cargo build copied there) is replaced once by removing it and running the installer again.

Review a pull request, check whether its latest commit is approved, and merge it:

```bash
knightwatch review pr https://github.com/owner/repo/pull/42
knightwatch check  https://github.com/owner/repo/pull/42
knightwatch merge  https://github.com/owner/repo/pull/42 -- --squash
knightwatch status https://github.com/owner/repo/pull/42 https://github.com/owner/repo/pull/43
```

## How a review works

```text
GitHub PR ──▶ git worktree ──▶ private review kitchen ──▶ verdict + HTML report + PR comment
```

1. Looks up the PR with `gh` and creates a git worktree of your local clone at the PR's head commit.
2. Gathers the review material: diff, author's intent, earlier reviews, PR comments (yours and those from people who can push to the repo; only when the CLI has an earlier completed review of the PR), and file history. Like the hosted reviewer, it doesn't read the PR's GitHub checks: the only test results the reviewers see are those of a `--guidance` run.
3. Opens a private `kitchen` just for that review. Its lead agent (Claude Code) follows a short written playbook to run these steps, each on Codex as in the hosted reviewer, with the models `prompts/model.txt` pins, read from that file when the CLI is built:
   - an intent reader and a dead-code search,
   - eight specialist reviewers,
   - a critic for each specialist's questions,
   - a progress check on re-reviews, and
   - a final editor who writes the review.
4. Validates each reviewer's output against knightwatch's own format rules.
5. Closes the kitchen, removes the worktree, posts the result as a new PR comment, and prints the verdict.

A full review takes about 4 minutes under 500 changed lines, about 7 above.

## Commands

`knightwatch --help` is the complete guide for people and AI agents: commands, how long a review takes and how to run one, the JSON output, every reason a commit isn't approved and what to do about it, and where results are kept.

- **`knightwatch review pr <PR URL> [--guidance "TEXT"] [--force] [--no-post] [--whole-pr]`**
  Runs a full review of the PR's latest commit, posts the result to the PR, and prints the verdict. While it runs, it prints a progress line on stderr as each step is done (`knightwatch: 6/18 steps done (2m10s)`). If that commit's latest review is complete, ran against the PR's current base branch and with the same guidance, it answers from that review in seconds (with `--whole-pr`, only if that review covered the whole PR), without starting a kitchen, and posts it only if that verdict isn't on the PR yet (it never posted); `--force` runs a new review anyway. `--no-post` makes no GitHub write at all: `comment` is `null`, and `report.html` and `comment.md` are still saved. `--guidance` is free text—for example:
  ```bash
  knightwatch review pr https://github.com/owner/repo/pull/42 \
    --guidance "run just test"

  knightwatch review pr https://github.com/owner/repo/pull/42 \
    --guidance "start the app with just dev and check the login page"
  ```
  `--guidance` is the only way the tool runs code. A re-review matches the hosted reviewer's re-reviews and `/srosro-update-review`: it reviews just what changed since the CLI's latest completed review of the PR, with the full PR diff as context, and earlier rounds' findings are carried forward; which specialists run still follows the whole PR's size. It reviews the full diff instead when there is no clean delta: after a rebase, a merge or a new base, on an unchanged head, or when the latest review skipped a specialist (under its size floor or refused), since that specialist never saw the earlier commits. `--whole-pr` covers the full diff, like `/srosro-review`, and may still answer from a saved whole-PR review (add `--force` to rerun); a changes-only review of a commit is never reused by a `--whole-pr` run, while a whole-PR review answers either. `--changes-only`, the old way to ask for the default, is still accepted and does nothing. `knightwatch review <PR URL>`, without `pr`, exits 2. A second `review pr` of a PR that is already under review waits for that review (stderr says so), then looks the PR up and answers as above.

- **`knightwatch review branch [--head COMMIT] [--base REF] [--description FILE] [--guidance "TEXT"]`**
  An advisory review of one commit of the branch checked out here (`--head`, default `HEAD`), against `--base` (default `origin/<default branch>`), with no PR. It runs in a worktree of its own, so you can keep committing; each run reviews the full diff afresh. `--description` is the future PR description (intent and declared size). It posts nothing, `check` and `merge` never count it, and its JSON has `pr: null` plus `branch`, `base_sha` and `uncommitted_changes`.

- **`knightwatch check <PR URL>`**
  Returns `APPROVED` or `NOT APPROVED` for the PR's latest commit from its latest saved review, if that ran against the PR's current base branch, along with the PR's review history. Does not start a review.

- **`knightwatch merge <PR URL> [-- extra gh merge options]`**
  Merges the PR using your own `gh` login, only if the latest commit is `APPROVED`. Pins the merge to that exact commit (`gh pr merge --match-head-commit`), so a push after approval can't sneak in. `--auto` is refused, since it could merge a later, unreviewed commit.

- **`knightwatch status <PR URL> [<PR URL>...]`**
  Read-only: for each PR, in one GitHub call, whether it is ready to merge and, if not, every reason why (`draft`, `closed`, `merged`, `ci_failing`, `ci_pending`, `hosted_not_approved`, `needs_owner_ok`, `conflict`, `mergeable_unknown`). Only the `knightwatch` commit status that hosted knightwatch's account (`srosro`) set on the head counts as approval (`hosted`: `APPROVED`, `NOT APPROVED`, `PENDING` or `null`); a CLI review is shown as `cli` but never makes a PR ready. `merged_at` is GitHub's ISO-8601 merge time for a merged PR, `null` otherwise. GitHub still decides the merge itself. Prints `{"prs": [...]}`, one row per URL, and exits 0 whenever it prints, ready or not; a PR GitHub can't answer for fully gets an `error` row instead.

- **`knightwatch update [--force]`**
  Replaces the running executable with the latest GitHub release if it is newer, after checking its sha256 against the release's `SHA256SUMS` (a mismatch keeps the old binary). A local build changes only with `--force`, which installs the latest release whatever this build is. While any review runs, it changes nothing, says so and exits 0. Prints one line, not JSON.

## Output and exit codes

Every command except `update` prints one JSON object on stdout.

| Exit code | Meaning |
| --- | --- |
| `0` | Approved (or merged); for `status`, any printed answer |
| `1` | Not approved |
| `2` | Anything else (with a one-line reason on stderr) |

`review` also prints `size`: the files changed, lines `added` and `removed` in `code`, `tests`, `docs` (`.md`, `.txt`) and `other` (lockfiles, config, data, generated), and the complexity `budget` (`expected`, `actual` and `limit` net lines, and whether it is `over`).

Illustrative `knightwatch check` output:

```json
{
  "pr": "https://github.com/owner/repo/pull/42",
  "head_sha": "a1b2c3d4",
  "verdict": "APPROVED",
  "reasons": [],
  "findings": "/Users/you/.knightwatch/repos/owner/repo/pr-42/a1b2c3d4/20261203T180500Z-1a2b/accepted/aggregator.md",
  "reviews": [
    {
      "sha": "a1b2c3d4",
      "verdict": "APPROVED",
      "at": "2026-12-03T18:10:00Z",
      "report": "/Users/you/.knightwatch/repos/owner/repo/pr-42/a1b2c3d4/20261203T180500Z-1a2b/report.html"
    }
  ]
}
```

## When a PR counts as approved

All of these must hold on the PR's **latest commit**:

- The review ran to completion (every reviewer's output passed knightwatch's format checks).
- The final editor approved (`APPROVE — pending` with small leftover items counts).
- Any tests requested via `--guidance` passed.

## Where it keeps things

- `~/.knightwatch/repos/<owner>/<repo>/` — each review's verdict, HTML report, and raw outputs.
- `~/.knightwatch/standards/*.md` — standards the reviewers apply.

## Requirements

- `gh` signed in
- `kitchen` (release 29 or newer)
- Claude Code signed in (it runs each review's coordinator) and Codex signed in (it runs every review step, as in the hosted reviewer)
- Claude Code trusting `~/.knightwatch`, once: `mkdir -p ~/.knightwatch && cd ~/.knightwatch && claude`, then answer yes (each review's kitchen starts there)
- A local clone at `~/plow-pbc/<repo>` (otherwise `knightwatch` makes its own clone under `~/.knightwatch/work/`, which Claude asks you to trust once)

## What it doesn't do

- **One PR comment per review, no approvals or labels.** Each `review` posts its verdict, the reviewed commit, the PR's size (files, and lines added and removed in code, tests, docs and other files) with its complexity budget, the reasons, any guidance result and the final editor's review as a new comment on the PR, followed by each other review step's output in a collapsed section (the last ones are left out if the comment would pass GitHub's size limit), with your `gh` login, so the PR shows each review in turn. A reused review posts nothing if its verdict is already on the PR. A `review_infra_failed` result also posts nothing. See the JSON result or `accept.log` for the reason. The guided run's own report stays local: the comment shows only its PASSED or FAILED. The comment includes the `--guidance` text, so don't put secrets in it. `check` and `merge` post nothing. If posting fails, the verdict stands: `comment` is `null` and stderr says why.
- **Not the hosted bot.** It runs locally on demand, not as a polling service.
- **No built-in sandbox.** It is meant for your own code on your own machine. Reviewers are instructed to stay read-only (like the hosted bot's), but if you need isolation, run it inside a container. The final review is posted to the PR, so review only PRs whose text you trust.

## Status

`knightwatch` is being built in small PRs; this README describes the finished tool, and commands land one PR at a time.
