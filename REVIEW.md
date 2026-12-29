# Reviewing KnightWatch

## First priority: keep complexity down

We're iterating fast toward product-market fit with few users, so simple code
comes first. Flag:
- feature creep and over-engineering: anything the change doesn't need;
- repeated logic or facts that could have one owner (keep it DRY);
- new conditionals and special cases where one general path would do;
- regex or keyword rules that judge meaning: prefer a reusable model decision,
  even at extra cost or latency.

## Current thrust

We're pre-PMF. The hosted reviewer has one internal operator and no external users.
Favor faster feedback, learning and developer time over server cost. Backwards compatibility is optional.

Our goal is product-market fit. Build simple, generalized solutions; never
one-off solutions for a specific user's needs. A fix for one person's case
should become the general rule that serves everyone in that case, or not ship.
A branch, flag or special case keyed to one user, account, agent, customer,
site or vendor is blocking unless it is the general mechanism; a fix for one
failing case names the general class it belongs to and fixes that.

## Review priority

- Does this fix more than one problem? Look for the smallest change at the cause.
  When fixes pile up, ask which shared decision could replace them. Delete duplicate
  owners and decline YAGNI guards, flags and abstractions without a concrete failure.
- [A form confirmation](https://github.com/plow-pbc/latch-cli/pull/676) sampled the
  main region instead of the action's enclosing aside. Scoping to that region can
  help many sites. If form filling keeps failing on one browser, compare the cost
  of another workaround with supporting multiple browsers behind the same interface.
  First show which failures switching engines would address.
- Keep the reviewer shell-first. Prefer a maintained parser for structured data and
  a model for semantic judgments. Check quoting, exit status and races over shared state.
- A prompt change can affect every review. Put shared rules in `prompts/policy.md`.
  Add a specialist only for a gap existing specialists cannot cover. Test contracts
  and replay behavior without freezing prose.

## Boundaries to protect

- Read review policy from the base commit. Recheck admission in the worker. A vouch
  or allowlist permits reading only. Running tests or mirroring environment files
  requires the author's live push access. Cached enumeration decisions grant nothing.
- Keep review agents isolated from repository credentials and the Docker daemon. Flag wider
  host mounts or systemd write access. Check shared locks and per-account quota isolation.
- Require a dry run for changes that post reviews or comments or push learned edits.

## Repository charter
Help maintainers find defects before changes ship.
Keep review execution, shared prompts and the reviewer CLI here.
Organization rules belong in the maintainer’s review configuration.
Put project-specific guidance in that project’s REVIEW.md.
