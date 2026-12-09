# knightwatch

`knightwatch` is a command-line tool that runs a knightwatch code review on your own machine—using the same `prompts/` as the hosted knightwatch reviewer bot—and tells you `APPROVED` or `NOT APPROVED`. It reviews a GitHub pull request, or, as advice before any PR exists, a commit of your branch.

## Who it's for

Developers (or AI agents working for them, such as a kitchen sous) reviewing their own pull requests during local development, before or instead of waiting for the hosted bot.

## Quick start

Install the single binary (knightwatch's prompts are built into it):

```bash
cargo install --path cli
```

Review your branch before opening a PR; then review the pull request, check whether its latest commit is approved, and merge it:

```bash
knightwatch review branch --description pr-body.md
knightwatch review pr https://github.com/owner/repo/pull/42
knightwatch check  https://github.com/owner/repo/pull/42
knightwatch merge  https://github.com/owner/repo/pull/42 -- --squash
```

## How a review works

```text
GitHub PR ──▶ git worktree ──▶ private review kitchen ──▶ verdict + HTML report + PR comment
```

1. Looks up the PR with `gh` and creates a git worktree of your local clone at the PR's head commit.
2. Gathers the review material: diff, author's intent, earlier reviews, PR comments (yours and those from people who can push to the repo), and file history. Like the hosted reviewer, it doesn't read the PR's GitHub checks: the only test results the reviewers see are those of a `--guidance` run.
3. Opens a private `kitchen` just for that review. Its lead agent (Claude Code) follows a short written playbook to run these steps, each on Codex as in the hosted reviewer, with the models its `lib/pipeline.py` pins (`CRITIC_MODEL` for critics, `DEFAULT_MODEL` for every other step), read from that file when the CLI is built:
   - an intent reader and a dead-code search,
   - eight specialist reviewers,
   - a critic for each specialist's questions,
   - a progress check on re-reviews, and
   - a final editor who writes the review.
4. Validates each reviewer's output against knightwatch's own format rules.
5. Closes the kitchen, removes the worktree, posts the result as a new PR comment, and prints the verdict.

A branch review runs the same steps on a worktree of your own checkout, reads nothing from GitHub but the repository's facts and your login, and posts nothing.

A full review runs 6–14 steps and takes about 4 minutes under 500 changed lines, about 7 minutes above.

## Commands

`knightwatch --help` is the complete guide for people and AI agents: commands, how long a review takes and how to run one, the JSON output, every reason a commit isn't approved and what to do about it, and where results are kept.

- **`knightwatch review pr <PR URL> [--guidance "TEXT"] [--force] [--no-post]`**
  Runs a full review of the PR's latest commit, posts the result to the PR, and prints the verdict. While it runs, it prints a progress line on stderr as each step is done (`knightwatch: 6/18 steps done (2m10s)`). If that commit's latest review is complete and ran with the same guidance, it answers from that review in seconds, without starting a kitchen, and posts it only if that verdict isn't on the PR yet (it never posted); `--force` runs a new review anyway. `--no-post` makes no GitHub write at all: `comment` is `null`, and `report.html` and `comment.md` are still saved. `--guidance` is free text—for example:
  ```bash
  knightwatch review pr https://github.com/owner/repo/pull/42 \
    --guidance "run just test"

  knightwatch review pr https://github.com/owner/repo/pull/42 \
    --guidance "start the app with just dev and check the login page"
  ```
  `--guidance` is the only way the tool runs code.

- **`knightwatch review branch [--head COMMIT] [--base REF] [--description FILE] [--rulings FILE] [--guidance "TEXT"] [--force]`**
  An advisory review of one commit of the branch checked out where you run it, with no PR. `--head` (default `HEAD`) must be on that branch; it is pinned at start, and the review runs in a worktree of its own, so you can keep committing while it runs. Uncommitted changes are not reviewed (the JSON's `uncommitted_changes` says so). `--base` defaults to `origin/<default branch>` and may be any local ref; knightwatch never fetches it. `--description` fills the PR-description slot: describe the whole branch, as its future PR will, with its expected size. `--rulings` is your rulings on earlier findings, such as "probe 2 is deferred until the merge", staged as your reply on a PR thread; without it, declined findings are raised again. Later rounds on the branch are incremental, as a PR's re-reviews are; a different `--base` ref or description starts afresh, while a fetch that only moves the base's tip does not. It needs `origin` to be the repository on GitHub, posts nothing, and `check` and `merge` never count it. `pr` and `comment` are `null`; `branch`, `base_sha` and `uncommitted_changes` are added.

- **`knightwatch check <PR URL>`**
  Returns `APPROVED` or `NOT APPROVED` for the PR's latest commit from saved reviews, along with the PR's review history. Does not start a review.

- **`knightwatch merge <PR URL> [-- extra gh merge options]`**
  Merges the PR using your own `gh` login, only if the latest commit is `APPROVED`. Pins the merge to that exact commit (`gh pr merge --match-head-commit`), so a push after approval can't sneak in. `--auto` is refused, since it could merge a later, unreviewed commit.

## Output and exit codes

Every command prints one JSON object on stdout.

| Exit code | Meaning |
| --- | --- |
| `0` | Approved (or merged) |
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

- `~/.knightwatch/repos/<owner>/<repo>/` — each review's verdict, HTML report, and raw outputs: `pr-<N>/` for a PR, `branch-<name>/` for a branch (a `/` in the name written `%2F`).
- `~/.knightwatch/standards/*.md` — standards the reviewers apply.

## Requirements

- `gh` signed in
- `kitchen` (release 23 or newer)
- Claude Code signed in (it runs each review's coordinator) and Codex signed in (it runs every review step, as in the hosted reviewer)
- Claude Code trusting `~/.knightwatch`, once: `mkdir -p ~/.knightwatch && cd ~/.knightwatch && claude`, then answer yes (each review's kitchen starts there)
- For a PR, a local clone at `~/plow-pbc/<repo>` (otherwise `knightwatch` makes its own clone under `~/.knightwatch/work/`, which Claude asks you to trust once)

## What it doesn't do

- **One PR comment per review, no approvals or labels.** Each `review pr` posts its verdict, the reviewed commit, the PR's size (files, and lines added and removed in code, tests, docs and other files) with its complexity budget, the reasons, any guidance result and the final editor's review as a new comment on the PR, followed by each other review step's output in a collapsed section (the last ones are left out if the comment would pass GitHub's size limit), with your `gh` login, so the PR shows each review in turn. A reused review posts nothing if its verdict is already on the PR. The guided run's own report stays local: the comment shows only its PASSED or FAILED. The comment includes the `--guidance` text, so don't put secrets in it. `check` and `merge` post nothing. If posting fails, the verdict stands: `comment` is `null` and stderr says why.
- **Not the hosted bot.** It runs locally on demand, not as a polling service.
- **No built-in sandbox.** It is meant for your own code on your own machine. Reviewers are instructed to stay read-only (like the hosted bot's), but if you need isolation, run it inside a container. The final review is posted to the PR, so review only PRs whose text you trust.

## Status

`knightwatch` is being built in small PRs; this README describes the finished tool, and commands land one PR at a time.
