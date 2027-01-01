#!/usr/bin/env python3
"""Pipeline orchestration for knightwatch-reviewer."""
from __future__ import annotations

import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from functools import partial
from pathlib import Path

if __package__:
    from . import complexity
else:
    import complexity

# Reasoning effort scales with PR size. The flagship model at high reasoning
# is the dominant per-call quota cost; small PRs don't warrant it, so a diff
# under SMALL_PR_LOC changed lines runs the whole review at medium.
# review-one-pr.sh passes the changed-line count via PR_DIFF_LOC; absent →
# high (safe default). The aggregator is the one exception — it runs at xhigh
# regardless of size (the single synthesis step is where a premium budget
# pays off); see its call site in run_pipeline.
SMALL_PR_LOC = 500
MAX_CODEX_OUTPUT_BYTES = 1024 * 1024


def _reasoning_effort(diff_loc: int) -> str:
    return "medium" if diff_loc < SMALL_PR_LOC else "high"


# The specialist roster, in fan-out order, keyed to each angle's changed-line
# floor. A specialist whose floor exceeds the whole PR's LOC (FULL_PR_LOC, never
# a re-review's increment) does not run (nor its critic); its prompt goes to
# the aggregator as a missed-opportunity screen (skipped-angles.md). Floors come
# from the bakeoff's applied-finding yield by diff size (2026-09-04 join of
# 50,608 specialist runs): contract-drift pays at any size; security /
# data-integrity / tests clear 10% from 20 LOC; architecture-refined from 50;
# consumers never below 200. shape stays on at every size — its "parallel
# pattern at instance one" question is a small-diff phenomenon. Re-derive
# from the bakeoff once sibling search + KID have been live for two weeks.
# copy stays on at every size too: a one-word label is a whole copy change.
# The roster and floors live in prompts/specialists.json, as [name, floor]
# pairs in run order, so the local CLI reads the same table.
SPECIALIST_MIN_LOC = dict(json.loads(
    (Path(__file__).resolve().parent.parent / "prompts" / "specialists.json").read_text()
))
SPECIALISTS = tuple(SPECIALIST_MIN_LOC)
STANDALONE_AGENTS = ("intent", "dead-code-search", "momentum")


def missing_prompt_assets(prompts_dir: str) -> list[Path]:
    """Return every prompt asset the worker or pipeline cannot read."""
    root = Path(prompts_dir)
    required = [
        root / "probe-schema.md",
        root / "policy.md",
        root / "common-header.md",
        root / "critic.md",
        root / "aggregator.md",
        root / "voice.md",
        *(root / "standalone" / f"{agent}.md" for agent in STANDALONE_AGENTS),
        *(root / "specialists" / f"{agent}.md" for agent in SPECIALISTS),
    ]
    return [path for path in required if not path.is_file() or not os.access(path, os.R_OK)]


def _active_specialists(diff_loc: int | None) -> tuple[list[str], list[str]]:
    """(active, skipped) in SPECIALISTS order. None = unknown size = run all."""
    if diff_loc is None:
        return list(SPECIALISTS), []
    active = [s for s in SPECIALISTS if diff_loc >= SPECIALIST_MIN_LOC[s]]
    return active, [s for s in SPECIALISTS if s not in active]


# prompts/model.txt is the one pin for the fleet, the local CLI and the learn
# timer: its first line is every agent's model, and each later `<agent> <model>`
# line moves that agent alone (security has its own: the default model often
# refuses it).
def _model_pins(text: str) -> tuple[str, dict[str, str]]:
    model, *pins = text.splitlines()
    pinned = dict(line.split() for line in pins)
    agents = {*SPECIALISTS, *STANDALONE_AGENTS, "aggregator", *(f"critic-{s}" for s in SPECIALISTS)}
    if unknown := sorted(pinned.keys() - agents):
        raise ValueError(f"prompts/model.txt pins {unknown}, which name no agent")
    return model, pinned


MODEL, MODEL_PINS = _model_pins((Path(__file__).resolve().parent.parent / "prompts" / "model.txt").read_text())


def model_for(name: str) -> str:
    return MODEL_PINS.get(name, MODEL)


# Per-codex hard cap. Successful specialists complete in 1–5 min; 45 min
# means the codex subprocess is wedged, not slow. Originating incident:
# cncorp/plow#594, 2026-05-12T20:04Z.
SPECIALIST_TIMEOUT_SEC = 45 * 60

# Liveness watchdog for the codex 0.128–0.130+ parallel-tool-call deadlock
# (openai/codex#21937, #14220): kill at 5 min staleness, retry once on
# stale kills only. Hard-cap and budget-exhausted stale kills don't retry.
# See _wait_with_watchdog for the budget-gating rationale.
STALENESS_THRESHOLD_SEC = 5 * 60
WATCHDOG_POLL_SEC = 60
WORKER_RETRY_CLEANUP_MARGIN_SEC = 5 * 60

# Operator-facing kill-reason prefixes. Tests assert against these so a
# rename doesn't silently drift the log; retry eligibility flows through
# the explicit `retryable` field, not string matching.
WATCHDOG_KILL_STALE_PREFIX = "stale for"
WATCHDOG_KILL_HARDCAP_PREFIX = "hit hard cap"
_PROBE_BLOCK_RE = re.compile(r"^### Probe |^No probes\.$", re.MULTILINE)
_PROBE_HEADER_RE = re.compile(r"^### Probe (\d+)\b", re.MULTILINE)
_CRITIC_H2_RE = re.compile(r"^## Critic counter-arguments\s*$", re.MULTILINE)

# A Sketch: fence is the probe contract's only multi-line field. Control
# markup inside it (`### Probe N`, re-eval markers) is data, not structure —
# protect fences before any probe-header scan or block rewrite so fenced
# content can't mint phantom probes or split real blocks.
_FENCE_RE = re.compile(r"^```[^\n]*\n.*?^```[ \t]*$", re.MULTILINE | re.DOTALL)


def _protect_fences(text: str) -> tuple[str, list[str]]:
    """Replace fenced code blocks with \x00FENCE<i>\x00 placeholders.
    Returns (protected_text, fences). An unclosed fence is left as-is
    (fail-open to the pre-Sketch behavior: loud validator abort)."""
    fences: list[str] = []

    def repl(m: re.Match) -> str:
        fences.append(m.group(0))
        return f"\x00FENCE{len(fences) - 1}\x00"

    return _FENCE_RE.sub(repl, text), fences


def _restore_fences(text: str, fences: list[str]) -> str:
    for i, fence in enumerate(fences):
        text = text.replace(f"\x00FENCE{i}\x00", fence)
    return text


def _probe_ids(text: str) -> list[str]:
    """Probe IDs in `text`, fence-protected: headers inside Sketch fences are
    data, not structure."""
    return _PROBE_HEADER_RE.findall(_protect_fences(text)[0])


def _has_probe_contract(text: str) -> bool:
    """True when `text` carries a probe block or the 'No probes.' sentinel
    outside any fence."""
    return bool(_PROBE_BLOCK_RE.search(_protect_fences(text)[0]))
# Codex prints this when the user's ChatGPT/Codex usage limit is hit. The
# capture group is pinned to Codex's two observed reset formats — short
# rolling-window ("6:26 PM") or weekly cap ("May 26th, 2026 11:33 AM") —
# rather than `[^.\n]+`, so PR-controlled text that leaks into an agent's
# log.txt via prompt injection can't reflect into the public placeholder.
# If Codex changes the format, the regex misses and we fall back to the
# generic abort body — safe degradation.
_CODEX_QUOTA_RE = re.compile(
    r"hit your usage limit\..*?try again at "
    r"((?:\w+ \d{1,2}(?:st|nd|rd|th), \d{4} )?\d{1,2}:\d{2} (?:AM|PM))\.",
    re.IGNORECASE | re.DOTALL,
)
# Codex emits one of these first-party error CODES to stderr when the account's
# token is FATALLY invalid (reused/rotated refresh token, or a revoked session)
# and it cannot self-refresh — distinct from a usage cap, which has a reset time.
# Pinned to the codes ONLY, never the natural-language "sign in again" tail: codex
# streams tool/reasoning activity to err.txt too, so a PR's tool output could
# carry that phrase and spoof the sentinel to DoS a reviewer offline. The codes
# are structured first-party tokens a PR can't plausibly reflect.
_CODEX_AUTH_FATAL_RE = re.compile(
    r"refresh_token_reused|token_invalidated",
    re.IGNORECASE,
)
# Codex's terminal line when its ChatGPT plan can't run the pinned model or its
# refresh token was revoked. Like fatal auth, only the operator can fix it (plan
# or re-login). Matched as the whole terminal line, since a bare code such as
# token_revoked can appear in PR content codex echoes to stderr.
_CODEX_ACCOUNT_FATAL_LINE_RE = re.compile(
    r"ERROR: The '[^']+' model is not supported when using Codex with a ChatGPT account\."
    r"|ERROR: Your access token could not be refreshed because your refresh token "
    r"was revoked\. Please log out and sign in again\."
)
# Codex prints this when it exhausts its OWN retries against a transient
# server-side rate limit (HTTP 429) — distinct from a usage cap (which names a
# reset time, _CODEX_QUOTA_RE) and from fatal auth. Pinned to codex's first-
# party retry-exhaustion structure ("exceeded retry limit … 429") so PR-
# reflected stderr can't spoof it — and even a spoof only triggers a short
# backoff, never an offline. Drives a one-rate-window pause in review-one-pr.sh
# so a 429 doesn't hard-abort + instantly retry + re-saturate the account (the
# 2026-06-03 post-restart 429 storm).
_CODEX_RATE_LIMIT_RE = re.compile(
    r"exceeded retry limit.{0,40}\b429\b",
    re.IGNORECASE | re.DOTALL,
)
# A 429 is often per-call, not account-wide: during OpenAI's 2026-10-14
# elevated-error window ~65% of specialist calls 429'd in ~60ms while intent and
# sibling angles on the same account succeeded, so aborting the run on any one
# 429 failed aiworthusing#143 63 times in 3h. run_codex retries such a call once
# after this pause, then a still-429'd ANGLE degrades via rc=124 like a capacity
# bounce; intent / aggregator 429s keep the abort + account-pause above.
RATE_LIMIT_RETRY_SEC = 30
# Codex prints this when the chosen model is momentarily oversubscribed server-
# side — a PER-CALL transient (one specialist bounces while its siblings on the
# same account succeed), NOT an account-wide cap/auth/429. So it must degrade
# just that angle (the rc=124 soft-degrade path), never write a run-level pause
# sentinel. Pinned to codex's first-party capacity phrase and scanned in err.txt
# only (same spoof-resistance as the sentinels above).
_CODEX_CAPACITY_RE = re.compile(
    # Pinned to codex's first-party capacity diagnostic, and matched ONLY against
    # the terminal (last non-empty) stderr line — see run_codex. codex emits this
    # as its final line right before exiting, whereas the PR-influenced
    # tool/reasoning activity codex streams into err.txt appears mid-stream. So
    # reflected stderr — even an exact crafted line — can't occupy the terminal
    # position of a *genuine* non-zero failure and downgrade it to the rc=124
    # skip path: codex's own error is what lands last. Tighter than the pause
    # sentinels above (which .search the whole err.txt) because capacity is the
    # only one on the *suppress-a-failure* path; a spoofed quota/429 just pauses
    # (visible, run still aborts), a spoofed capacity would silently drop an angle.
    r"^ERROR: Selected model is at capacity\b",
    re.IGNORECASE,
)
_CODEX_TOKEN_COUNT_RE = re.compile(r"^(?:[0-9]+|[1-9][0-9]{0,2}(?:,[0-9]{3})+)$")
# OpenAI's cyber-safety filter refuses a prompt it reads as offensive-security
# tasking (usually the security specialist's) and codex exits non-zero. The
# refusal is per-call, since a sibling angle on the same account succeeds, so it
# degrades THIS angle via rc=124 like a capacity bounce and never aborts the
# review. Two first-party shapes land on the terminal line: the older two-line
# form ends in the program URL `chatgpt.com/cyber`; the current one is a single
# "ERROR: This content was flagged for possible cybersecurity risk. …" line ahead
# of the accounting footer. Spoof resistance rests on the terminal-line contract
# of _terminal_err_line, as for _CODEX_CAPACITY_RE: reflected PR content cannot
# occupy that position.
_CODEX_CYBER_REFUSAL_RE = re.compile(
    r"chatgpt\.com/cyber\b|^ERROR: This content was flagged for possible cybersecurity risk\b",
    re.IGNORECASE,
)

# The same refusal made in the answer instead of on stderr: codex exits 0 with
# prose such as "I can't perform vulnerability discovery…" and no probes (from a
# critic, no resolutions). Only consulted once the output has already failed its
# contract, and degrading
# on it is safe against a PR steering the model into it: a dropped angle makes
# the review partial, and a partial review never approves.
_IN_BAND_REFUSAL_RE = re.compile(r"\bI can[’']t\b")
# Cap on simultaneous codex calls per review — every agent kind, not only the
# specialists. Firing ~8 at once on one account tripped 429s (the 2026-06-03
# storm), and 13 genuine throttle/capacity bounces landed in the last 200 runs
# at 4, so 4 is the ceiling. run_pipeline rebuilds the semaphore from this
# constant (a patched value takes effect); the import-time instance covers
# direct run_codex callers.
CODEX_MAX_CONCURRENCY = 4
_codex_slots = threading.BoundedSemaphore(CODEX_MAX_CONCURRENCY)

# A head that moves during the specialists aborts the run before its critics and aggregator
# (review-one-pr.sh), unless the PR's previous run ended that way: the second in a row finishes.
HEAD_MOVED_RC, LATE_ABORT_MARK = 75, "late-head-abort"
_head_lock, _head = threading.Lock(), dict(at=0.0, sha="", want="")


def _current_head() -> str:
    # Through gh-retry.sh's gh(), so the read honors the fleet-wide rate-limit pause and tally.
    cmd = '. "$1/gh-retry.sh"; gh pr view "$2" --json headRefOid --jq .headRefOid'
    try:
        return subprocess.run(["bash", "-c", cmd, "_", str(Path(__file__).resolve().parent), os.environ["PR_URL"]],
                              stdout=subprocess.PIPE, text=True, timeout=60).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ""  # fail open, like the pre-spend gate


def _head_moved() -> bool:
    with _head_lock:  # at most one gh read a minute across the parallel critics
        if _head["want"] and _head["sha"] in ("", _head["want"]) and time.time() - _head["at"] >= 60:
            _head.update(at=time.time(), sha=_current_head())
        return _head["sha"] not in ("", _head["want"])

# How often the test-gate node re-checks for the worker's test-outcome.tsv.
TEST_GATE_POLL_SEC = 5.0
# Headroom the gate leaves in front of review.sh's WORKER_DEADLINE_EPOCH, which
# is the same instant its `timeout -k` SIGTERMs this process group. Giving up AT
# the deadline rescues nothing: the `tests` specialist, its critic, and the xhigh
# aggregator all still have to run afterwards, so a review that unblocks there is
# a fully-spent one that never posts. 10 min is that tail. This is the ONLY bound
# whenever the deadline is set — it already tracks the test job's real ceiling,
# which is that same deadline less cap_test_timeout's 35s reserve, however long
# the job queued on the shared just-test semaphore first.
TEST_GATE_DEADLINE_MARGIN_SEC = 10 * 60
# Fallback bound for when WORKER_DEADLINE_EPOCH is unset or empty — replay and
# direct invocation — where the deadline branch alone would wait forever if the
# test subshell were killed by signal without running its EXIT trap (an OOM-kill;
# `( ) &` resets the parent's traps and the job sets no TERM handler of its own).
# Deliberately NOT combined with the deadline bound. Under review.sh's 90m
# WORKER_TIMEOUT the deadline bound is worker_start+80m, while this cap would be
# gate_start+40m — and the gate is submitted at pipeline start, minutes into the
# worker, so a `min()` of the two always picks this one. That abandons a test job
# that is still legitimately running: the gate would hand the `tests` specialist
# and the aggregator "not run" while the worker publishes the real outcome in the
# header, putting `✅ Tests passed` above a body that reasoned from "tests not
# run" — and silently costing the auto-approval when the aggregator downgrades.
TEST_GATE_MAX_WAIT_SEC = 40 * 60


def _ts() -> str:
    return time.strftime("%H:%M:%S")


def _log_file() -> Path | None:
    p = os.environ.get("LOG_FILE")
    return Path(p) if p else None


def _log_prefix() -> str:
    """Timestamp + (in container mode) a [w<WORKER_ID>] account tag. Mirrors the
    shell log() format in lib/state-io.sh so a single `docker compose logs`
    grep covers both the shell and Python halves of a reviewer's output."""
    ts = time.strftime('%Y-%m-%d %H:%M:%S')
    wid = os.environ.get("WORKER_ID")
    return f"[{ts}] [w{wid}]" if wid else f"[{ts}]"


def log(msg: str) -> None:
    """Tee a timestamped, worker-tagged line to stdout and $LOG_FILE."""
    line = f"{_log_prefix()} {msg}\n"
    sys.stdout.write(line)
    sys.stdout.flush()
    logf = _log_file()
    if logf:
        with logf.open("a") as f:
            f.write(line)


def _stage_scratch(dest: Path, data: bytes) -> None:
    """Stage `data` at `dest` as a real file — the one scratch writer.

    Real, because an agent enumerating with `find -type f` can't see a
    symlink. Unlink-then-O_EXCL, because every call site runs after agents
    have executed PR-controlled code in the workdir and specialists run
    concurrently, so the entry may be a symlink or hard link pointing
    outside it: unlink drops the entry without touching its inode, O_EXCL
    refuses a peer's re-plant in the window after. That reproduces the
    `_relink` this replaced, whose `symlink_to` was race-safe for free
    (`symlink(2)` is EEXIST) — a plain write would be a regression, not
    merely weaker. Fences the entry, not the directory (#190).
    """
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.unlink(missing_ok=True)
    with os.fdopen(os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644), "wb") as f:
        f.write(data)


def _wait_with_watchdog(
    proc: subprocess.Popen, log_file: Path, err_file: Path
) -> tuple[int, str | None, bool]:
    """Wait on `proc`, polling the newest mtime across codex's two output
    streams (stdout `log.txt` + stderr `err.txt`) for liveness. Returns
    `(exit_code, kill_reason, retryable)`. `kill_reason` is None on natural
    exit and a human-readable string on watchdog kill (exit_code is then
    124). `retryable` is True only for stale kills that fit under both the
    per-Codex and outer-worker budgets; hard-cap kills are never retryable.

    Both streams matter: codex (reasoning-summaries off) writes stdout only
    at the final answer, while all live tool/reasoning activity streams to
    stderr. Watching stdout alone false-kills any investigation agent whose
    work runs past the staleness threshold (cncorp/plow#700/#638/#692/#695
    abort run); a genuine deadlock goes silent on BOTH streams and is still
    caught. run_codex opens both files before this call, so a missing-file
    stat here is a real invariant violation — let it raise, don't mask it.

    Kills the whole process group via `os.killpg` when codex hangs —
    bare wait+kill leaves codex's tool-subprocess descendants orphaned
    to PID 1 with reviewer credentials (sandbox disabled by
    pr-reviewer.service)."""
    start = time.monotonic()
    last_progress = start
    last_mtime = max(log_file.stat().st_mtime, err_file.stat().st_mtime)
    while True:
        try:
            return proc.wait(timeout=WATCHDOG_POLL_SEC), None, False
        except subprocess.TimeoutExpired:
            pass
        now = time.monotonic()
        mtime = max(log_file.stat().st_mtime, err_file.stat().st_mtime)
        if mtime > last_mtime:
            last_mtime = mtime
            last_progress = now
        stale_for = now - last_progress
        elapsed = now - start
        # Hard-cap precedence: if both staleness AND hard-cap cross on the
        # same poll tick (a process active until ~minute 40 that goes quiet
        # would hit both at minute 45), hard-cap wins. Retrying a process
        # that consumed its full per-Codex budget could push past the
        # outer worker `timeout` with no recovery.
        if elapsed >= SPECIALIST_TIMEOUT_SEC:
            reason = f"{WATCHDOG_KILL_HARDCAP_PREFIX} {SPECIALIST_TIMEOUT_SEC}s — killpg'd whole group"
            retryable = False
        elif stale_for >= STALENESS_THRESHOLD_SEC:
            reason = f"{WATCHDOG_KILL_STALE_PREFIX} {stale_for:.0f}s (no output activity) — killpg'd whole group"
            # Two gates: per-Codex (elapsed under this attempt's own cap,
            # one staleness threshold of headroom) AND outer worker
            # (review.sh's `timeout $WORKER_TIMEOUT` wrap covers just test
            # + every earlier stage, so wall-clock remaining can be tighter
            # than per-Codex elapsed would suggest). Both must pass; otherwise
            # the worker would be killed mid-retry before the run's abort can
            # write _wave_b_timeouts.txt.
            # WORKER_DEADLINE_EPOCH unset (tests outside the harness)
            # skips the worker gate.
            deadline_raw = os.environ.get("WORKER_DEADLINE_EPOCH")
            worker_ok = (
                not deadline_raw
                or float(deadline_raw) - time.time()
                   >= SPECIALIST_TIMEOUT_SEC + WORKER_RETRY_CLEANUP_MARGIN_SEC
            )
            retryable = (
                elapsed <= SPECIALIST_TIMEOUT_SEC - STALENESS_THRESHOLD_SEC
                and worker_ok
            )
        else:
            continue
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()
        return 124, reason, retryable


def _terminal_err_line(err_file: Path) -> str:
    """Codex's terminal diagnostic: the last non-empty stderr line. Current
    builds may append an exact two-line accounting footer ("tokens used" + an
    integer) after it, so peel only that known suffix. Never scan the whole
    stream: reflected PR content must not spoof a real failure into a
    soft-degrade or a retry."""
    lines = [ln for ln in err_file.read_text(errors="replace").splitlines() if ln.strip()]
    if (
        len(lines) >= 3
        and lines[-2] == "tokens used"
        and _CODEX_TOKEN_COUNT_RE.fullmatch(lines[-1])
    ):
        return lines[-3]
    return lines[-1] if lines else ""


# codex streams its whole tool transcript to stderr (~250KB per agent), and
# runs/ keeps it for RUNS_KEEP_DAYS. After the scans in _run_codex nothing
# reads more than the terminal lines, so only the tail is kept.
ERR_TAIL_BYTES = 65536


def _keep_tail(path: Path) -> None:
    if path.exists() and path.stat().st_size > ERR_TAIL_BYTES:
        with path.open("rb") as f:
            f.seek(-ERR_TAIL_BYTES, os.SEEK_END)
            path.write_bytes(f.read())


def run_codex(name: str, repo_dir: str, prompt: str, agent_dir: str,
              effort: str = "high") -> int:
    try:
        return _run_codex(name, repo_dir, prompt, agent_dir, effort)
    finally:
        for err in ("err.txt", "err.attempt1.txt"):
            _keep_tail(Path(agent_dir) / err)


def _run_codex(name: str, repo_dir: str, prompt: str, agent_dir: str,
               effort: str = "high") -> int:
    """Wrap one `codex exec` invocation. Writes prompt.txt/output.md/log.txt
    under agent_dir. Returns codex exit code, 3 for empty output, or 4 for
    probe-contract violation (specialist roles only).

    On a retryable watchdog kill (rc=124, `retryable=True` from
    _wait_with_watchdog), retries codex exactly once: log.txt is archived
    to log.attempt1.txt and any half-written output.md is unlinked first.
    Non-retryable kills (hard-cap, late-stale, worker-budget-exhausted)
    and two-in-a-row hangs return 124 so the run's degrade/abort path fires.
    A codex 429 or model-at-capacity bounce (terminal stderr line) also gets
    that one retry, after
    RATE_LIMIT_RETRY_SEC."""
    repo = Path(repo_dir)
    agent = Path(agent_dir)
    agent.mkdir(parents=True, exist_ok=True)
    # A previous version handed this directory to the child. Reclaim it before
    # touching any parent-managed path so an upgrade cannot inherit a symlink
    # planted for a privileged write.
    os.chown(agent, os.geteuid(), os.getegid())
    # The child needs search permission to reach its private output directory,
    # but no write permission on this parent or its trusted artifacts.
    agent.chmod(0o711)
    prompt_file = agent / "prompt.txt"
    out_file = agent / "output.md"
    child_output_dir = agent / ".codex-output"
    child_out_file = child_output_dir / "output.md"
    # log.txt = codex stdout (mostly model reasoning summary, ie PR-influenced
    # content). err.txt = codex stderr (the CLI's own error messages,
    # including the usage-limit notice we parse for the quota sentinel).
    # Splitting the streams keeps PR-controlled model output out of the
    # quota scan — otherwise a non-quota rc=1 with attacker-shaped stdout
    # could spoof a public quota placeholder.
    log_file = agent / "log.txt"
    err_file = agent / "err.txt"

    for artifact in (
        prompt_file, out_file, log_file, err_file,
        agent / "log.attempt1.txt", agent / "err.attempt1.txt",
    ):
        if artifact.is_dir() and not artifact.is_symlink():
            shutil.rmtree(artifact)
        else:
            artifact.unlink(missing_ok=True)
    if child_output_dir.exists() or child_output_dir.is_symlink():
        if child_output_dir.is_dir() and not child_output_dir.is_symlink():
            shutil.rmtree(child_output_dir)
        else:
            child_output_dir.unlink()

    prompt_file.write_text(prompt)
    with log_file.open("a") as lf:
        lf.write(f"[{_ts()}] agent={name} starting\n")

    codex_home = os.environ.get("CODEX_HOME", str(Path.home() / ".codex"))
    child_env = {
        "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
        "HOME": str(Path(codex_home).parent),
        "CODEX_HOME": codex_home,
        # The trusted parent owns the pre-fetched checkout. Codex may inspect
        # its Git metadata, but its UID still lacks filesystem write access.
        "GIT_CONFIG_COUNT": "1",
        "GIT_CONFIG_KEY_0": "safe.directory",
        "GIT_CONFIG_VALUE_0": "*",
    }
    for key in ("LANG", "LC_ALL", "TZ"):
        if key in os.environ:
            child_env[key] = os.environ[key]
    child_user = os.environ.get("CODEX_REVIEWER_USER")
    privilege_kwargs = {}
    if child_user:
        # Keep the agent directory and every parent-managed artifact owned by
        # the trusted process. Codex gets one output-only directory; after it
        # exits, the parent copies the result through a no-symlink fd.
        child_output_dir.mkdir(mode=0o700, exist_ok=True)
        child_output_dir.chmod(0o700)
        shutil.chown(child_output_dir, user=child_user, group=child_user)
        child_output_uid = child_output_dir.stat().st_uid
        privilege_kwargs = {
            "user": child_user,
            "group": child_user,
            "extra_groups": [],
            "umask": 0o077,
        }

    argv = [
        "codex", "exec",
        "-C", str(repo),
        "--dangerously-bypass-approvals-and-sandbox",
        "-c", f"model={model_for(name)}",
        "-c", f"model_reasoning_effort={effort}",
        # Codex otherwise puts the checkout's AGENTS.md (the PR's version, which
        # policy.md says is data, not instructions) and every installed or
        # PR-shipped skill into each session's first turn: uncached tokens on
        # every call, and an injection path. Reviewers that need AGENTS.md read
        # it at the base commit (contract-drift.md).
        "-c", "project_doc_max_bytes=0",
        "-c", "skills.include_instructions=false",
        "-o", str(child_out_file if child_user else out_file),
        prompt,
    ]
    # Popen + start_new_session puts codex (a node process that spawns tool
    # subprocesses) in its own process group, so on timeout `os.killpg`
    # reaps the descendants too — bare `subprocess.run(timeout=)` kills
    # only the direct child and leaves tool processes orphaned to PID 1
    # with reviewer credentials (sandbox disabled by `pr-reviewer.service`).
    with _codex_slots:
        if name.startswith("critic-") and _head_moved():  # checked after the slot wait, not before it
            return HEAD_MOVED_RC
        for attempt in (1, 2):
            if attempt == 2:
                # Archive attempt-1 artifacts + drop any half-written output.md so the
                # post-loop validation only sees attempt 2's artifact (codex's -o
                # write should be atomic, but the contract is "this attempt's
                # output.md belongs to this attempt" — don't lean on codex behaviour).
                log_file.rename(agent / "log.attempt1.txt")
                if err_file.exists():
                    err_file.rename(agent / "err.attempt1.txt")
                out_file.unlink(missing_ok=True)
                child_out_file.unlink(missing_ok=True)
                with log_file.open("a") as lf:
                    lf.write(f"[{_ts()}] agent={name} attempt 2 (see log.attempt1.txt)\n")
            with log_file.open("a") as lf, err_file.open("a") as ef:
                proc = subprocess.Popen(
                    argv,
                    stdin=subprocess.DEVNULL,
                    stdout=lf,
                    stderr=ef,
                    env=child_env,
                    start_new_session=True,
                    **privilege_kwargs,
                )
            exit_code, kill_reason, retryable = _wait_with_watchdog(proc, log_file, err_file)
            # We retry at most once (attempt 1 → attempt 2); a retryable kill on
            # the final attempt still ends the loop, so gate both the surfaced
            # "(retrying)" suffix and the break on will_retry, not raw retryable —
            # otherwise the final review-costing kill is mislabeled "(retrying)"
            # and the `grep -c` rate this surfacing exists for double-counts it.
            terminal_err = _terminal_err_line(err_file)
            rate_limited = exit_code != 0 and bool(
                _CODEX_RATE_LIMIT_RE.search(terminal_err)
                or _CODEX_CAPACITY_RE.search(terminal_err)
            )
            will_retry = (retryable or rate_limited) and attempt == 1
            if kill_reason is not None:
                with log_file.open("a") as lf:
                    lf.write(f"[{_ts()}] agent={name} killed: {kill_reason}\n")
                # Also surface on stdout/$LOG_FILE. The per-agent log.txt lives
                # inside the run dir — invisible to `docker compose logs`, the
                # stream /babysit-pr tails, and the only place the codex
                # parallel-tool-call deadlock rate (openai/codex#21937) is
                # countable in aggregate. Without this the rate is silent: a
                # `grep -c "codex watchdog kill"` over the reviewer logs is the
                # whole point. "(retrying)" separates rescued hangs from the ones
                # that actually cost a review angle.
                log(f"{name}: codex watchdog kill — {kill_reason}"
                    + (" (retrying)" if will_retry else ""))
            if not will_retry:
                break
            if rate_limited:
                log(f"{name}: codex 429/capacity — retrying once in {RATE_LIMIT_RETRY_SEC}s")
                time.sleep(RATE_LIMIT_RETRY_SEC)

    if exit_code == 0 and child_user:
        try:
            fd = os.open(
                child_out_file,
                os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
            )
            with os.fdopen(fd, "rb") as child_output:
                metadata = os.fstat(child_output.fileno())
                if (not stat.S_ISREG(metadata.st_mode)
                        or metadata.st_uid != child_output_uid
                        or metadata.st_nlink != 1
                        or metadata.st_size > MAX_CODEX_OUTPUT_BYTES):
                    raise OSError("Codex output failed type, ownership, link-count, or size validation")
                output_bytes = child_output.read(MAX_CODEX_OUTPUT_BYTES + 1)
                if len(output_bytes) > MAX_CODEX_OUTPUT_BYTES:
                    raise OSError("Codex output exceeded the size limit while being read")
                output_text = output_bytes.decode("utf-8")
                output_fd = os.open(
                    out_file,
                    os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                    0o600,
                )
                with os.fdopen(output_fd, "w") as trusted_output:
                    trusted_output.write(output_text)
        except (OSError, UnicodeError) as exc:
            out_file.unlink(missing_ok=True)
            with log_file.open("a") as lf:
                lf.write(f"[{_ts()}] agent={name} rejected unsafe output: {exc}\n")
            exit_code = 3
        finally:
            shutil.rmtree(child_output_dir)
    elif child_user:
        shutil.rmtree(child_output_dir)

    with log_file.open("a") as lf:
        lf.write(f"[{_ts()}] agent={name} exit={exit_code}\n")

    if exit_code != 0:
        # Codex itself exited non-zero — most commonly the ChatGPT/Codex
        # usage limit. Scan err.txt (codex CLI stderr only) for the reset
        # time and stash it for review-one-pr.sh to PATCH into the
        # placeholder. Stdout (model reasoning) is excluded so PR-
        # controlled output can't spoof a public quota placeholder.
        err_text = err_file.read_text(errors="replace")
        m = _CODEX_QUOTA_RE.search(err_text)
        if m:
            sentinel = agent.parent.parent / "_codex_quota.txt"
            sentinel.write_text(m.group(1).strip() + "\n")
        elif _CODEX_AUTH_FATAL_RE.search(err_text) or (
                kill_reason is None and _CODEX_ACCOUNT_FATAL_LINE_RE.fullmatch(terminal_err)):
            # Fatal auth (not a usage cap): the worker can't recover on its own,
            # so review-one-pr.sh takes it OFFLINE until an operator re-login
            # rather than spin-aborting + commenting on every PR.
            (agent.parent.parent / "_codex_auth_fatal.txt").write_text("codex auth invalid\n")
        elif (_CODEX_RATE_LIMIT_RE.search(terminal_err)
              and (name in SPECIALISTS or name.startswith("critic-"))):
            # Still 429 after run_codex's in-place retry, on one angle: per-call
            # (see RATE_LIMIT_RETRY_SEC) — drop this angle, finish the review.
            log(f"{name}: codex 429 after retry — degrading this angle (per-call transient)")
            return 124
        elif _CODEX_RATE_LIMIT_RE.search(err_text):
            # Transient 429: codex exhausted its own retries against a rate
            # limit. Not a usage cap (no reset time), not fatal auth — back the
            # worker off for one rate window so it doesn't immediately retry and
            # re-saturate the account. review-one-pr.sh turns this into a short
            # quota-pause.
            (agent.parent.parent / "_codex_rate_limit.txt").write_text("codex 429 rate limit\n")
        elif _CODEX_CAPACITY_RE.search(terminal_err):
            # Per-call capacity bounce: degrade THIS angle only and let the
            # review complete without it — never abort the run or pause the
            # account (capacity is per-call, not account-wide, so no sentinel).
            # Return 124, the soft-degrade rc shared with specialist timeouts, so
            # the existing drop-angle path + run_specialist's crit_rc==124
            # scratch-drop handle it with no new seam.
            log(f"{name}: model at capacity — degrading this angle (per-call transient)")
            return 124
        elif _CODEX_CYBER_REFUSAL_RE.search(terminal_err):
            # OpenAI cyber-safety refusal (typically the security specialist on a
            # non-Trusted-Access account): per-call, not account-wide, so reuse the
            # same rc=124 soft-degrade path as capacity — drop this angle, finish
            # the review with the rest. One refusal must never nuke the whole
            # review (the pre-fix behavior left PRs with only the placeholder).
            log(f"{name}: cyber-safety refusal — degrading this angle (per-call transient)")
            return 124
        return exit_code

    if not out_file.exists() or out_file.stat().st_size == 0:
        with log_file.open("a") as lf:
            lf.write(f"[{_ts()}] agent={name} produced empty output\n")
        return 3

    if name in SPECIALISTS:
        output = out_file.read_text()
        if not _has_probe_contract(output):
            if _IN_BAND_REFUSAL_RE.search(output):
                log(f"{name}: model declined the role in its answer — degrading this angle (per-call transient)")
                return 124
            with log_file.open("a") as lf:
                lf.write(
                    f"[{_ts()}] agent={name} produced output that doesn't follow "
                    "probe contract (no '### Probe' block, no 'No probes.' sentinel)\n"
                )
            return 4

    return 0


def _substitute_placeholders(template: str, **subs: str) -> str:
    for key, val in subs.items():
        template = template.replace("{{" + key.upper() + "}}", val)
    return template


def _strip_leading_html_comment(text: str) -> str:
    if not text.lstrip().startswith("<!--"):
        return text
    start = text.index("<!--")
    end = text.find("-->", start)
    if end < 0:
        return text
    return text[end + 3:].lstrip("\n")


def build_prompt(
    kind: str,
    agent: str,
    prompts_dir: str,
    pr_id: str,
    pr_title: str,
    pr_url: str,
    pr_author: str,
) -> str:
    """Build a prompt string. `kind` is 'specialist', 'standalone', 'critic',
    or 'aggregator'.

    Every kind is prefixed with prompts/policy.md — the universal review policy
    (security fence, operating point, voice posture, decline rules, review-loop
    rules). Only specialists ever received common-header.md, so before the
    prelude each of the other three kinds carried its own hand-maintained copy
    of those rules, and the copies had already drifted.
    """
    pdir = Path(prompts_dir)
    operator_name = os.environ.get("OPERATOR_NAME", "Sam")
    # No default — both entrypoints (review-one-pr.sh, replay.sh) fail loud and
    # always export this, so a missing var is a contract break, not a posture to
    # silently assume. KeyError fails fast rather than under-calibrating a review.
    repo_visibility = os.environ["REPO_VISIBILITY"]
    base_subs = dict(
        pr_id=pr_id, pr_title=pr_title, pr_url=pr_url,
        pr_author=pr_author, operator_name=operator_name,
        repo_visibility=repo_visibility,
    )

    if kind == "specialist":
        template = (
            (pdir / "common-header.md").read_text()
            + "\n"
            + (pdir / "specialists" / f"{agent}.md").read_text()
        )
        subs = dict(base_subs, specialist_name=agent)
    elif kind == "standalone":
        template = (pdir / "standalone" / f"{agent}.md").read_text()
        subs = dict(base_subs, specialist_name="")
    elif kind == "critic":
        template = (pdir / "critic.md").read_text()
        angle = agent[len("critic-"):]
        subs = dict(base_subs, angle=angle, specialist_name=angle)
    elif kind == "aggregator":
        agg = (pdir / "aggregator.md").read_text()
        voice_path = pdir / "voice.md"
        if not voice_path.exists():
            raise FileNotFoundError(f"build_prompt: voice.md missing at {voice_path}")
        marker = "<!-- INSERT_VOICE_HERE -->"
        if marker not in agg:
            raise ValueError(f"build_prompt: aggregator.md missing {marker} marker")
        voice_body = _strip_leading_html_comment(voice_path.read_text()).rstrip("\n")
        template = agg.replace(marker, voice_body, 1)
        subs = base_subs
    else:
        raise ValueError(f"build_prompt: unknown kind '{kind}'")

    # Missing policy.md would silently strip the security fence and every
    # decline rule from an otherwise-working review, so it's a hard failure
    # rather than an empty prelude — same contract as voice.md above.
    policy_path = pdir / "policy.md"
    if not policy_path.exists():
        raise FileNotFoundError(f"build_prompt: policy.md missing at {policy_path}")
    prelude = _strip_leading_html_comment(policy_path.read_text()).rstrip("\n")

    return _substitute_placeholders(prelude + "\n\n" + template, **subs)


SKIPPED_ANGLES_PREAMBLE = (
    "# Skipped angles\n\n"
    "This diff is {loc} changed lines. Screen the skipped specialist prompts below.\n\n"
)


def _skipped_angles_doc(pdir: Path, diff_loc: int, skipped: list[str]) -> str:
    """The aggregator's screen for angles that did not run: instruction + each
    specialist's own prompt body (no common-header / policy — the aggregator
    already carries the policy, and the header is specialist scaffolding)."""
    parts = [SKIPPED_ANGLES_PREAMBLE.format(loc=diff_loc)]
    for angle in skipped:
        body = _strip_leading_html_comment((pdir / "specialists" / f"{angle}.md").read_text()).strip()
        parts.append(f"## {angle}\n\n{body}\n\n")
    return "".join(parts)


def _duplicate_ids(ids: list[str]) -> list[str]:
    seen: set[str] = set()
    dupes: list[str] = []
    for pid in ids:
        if pid in seen and pid not in dupes:
            dupes.append(pid)
        seen.add(pid)
    return dupes


def _validate_critic_output(spec_text: str, crit_text: str) -> str | None:
    """Validate critic output against the specialist's probes: the critic
    must address every specialist probe by ID with Answer + Evidence, OR emit
    the bare 'No probes.' sentinel when the specialist had zero probes.
    Surplus probe ids the specialist didn't raise are NOT a violation — they're
    stale ids the model carries in from prior-review / pr-comments context
    (the `### Probe N` token namespace is shared across the staged files) and
    are stripped before layering by run_specialist, not aborted on. Returns
    None on success, an error message on failure."""
    # A Sketch: fence in either text can carry a `### Probe N` line or other
    # control-shaped text as PR-steered data; protect both before any scan so
    # a phantom header can't be counted as real. Validation only reads, so the
    # returned fences lists are discarded.
    spec_text, _ = _protect_fences(spec_text)
    crit_text, _ = _protect_fences(crit_text)

    # Both texts are protected above (load-bearing for every regex below), so
    # scan them directly rather than through _probe_ids, which re-protects.
    spec_probe_id_list = _PROBE_HEADER_RE.findall(spec_text)
    spec_dupes = _duplicate_ids(spec_probe_id_list)
    if spec_dupes:
        return (
            f"specialist emitted duplicate probe ID(s): {spec_dupes} — each "
            "probe must have a unique '### Probe N' header"
        )
    spec_probe_ids = set(spec_probe_id_list)

    if not spec_probe_ids:
        if crit_text.strip() != "No probes.":
            return (
                "specialist emitted 0 probes; critic must respond with bare "
                f"'No probes.' sentinel (got first 80 chars: {crit_text[:80]!r})"
            )
        return None

    crit_probe_id_list = _PROBE_HEADER_RE.findall(crit_text)
    # A duplicate of a *real* specialist probe is genuinely ambiguous — two
    # conflicting resolutions for one probe — so it stays fatal. A duplicate of
    # a surplus/orphan id is just more carried-in noise that run_specialist's
    # de-orphan re.sub removes wholesale, so don't abort on it; scoping the dupe
    # gate to spec_probe_ids keeps a repeated stale `### Probe 2` from nuking it.
    crit_dupes = _duplicate_ids([i for i in crit_probe_id_list if i in spec_probe_ids])
    if crit_dupes:
        return (
            f"critic emitted duplicate probe ID(s): {crit_dupes} — each "
            "resolution must have a unique '### Probe N' header"
        )
    crit_probe_ids = set(crit_probe_id_list)

    missing = spec_probe_ids - crit_probe_ids
    if missing:
        return f"critic missing resolution for probe(s): {sorted(missing, key=int)}"

    for probe_id in sorted(spec_probe_ids, key=int):
        section_match = re.search(
            rf"^### Probe {probe_id}\b(.*?)(?=^### Probe |\Z)",
            crit_text, re.MULTILINE | re.DOTALL,
        )
        if not section_match:
            return f"critic missing block for probe {probe_id}"
        section = section_match.group(1)
        if "**Answer:**" not in section:
            return f"critic probe {probe_id} missing **Answer:** field"
        if "**Evidence:**" not in section:
            return f"critic probe {probe_id} missing **Evidence:** field"

    return None


def run_specialist(
    specialist: str,
    repo_dir: str,
    run_dir: str,
    prompts_dir: str,
    pr_id: str,
    pr_title: str,
    pr_url: str,
    pr_author: str,
    effort: str = "high",
) -> int:
    """Run one specialist → critic chain. Writes the layered file (specialist
    + critic) on full success. Returns 0 or the failing stage's exit code."""
    run = Path(run_dir)
    repo = Path(repo_dir)

    spec_prompt = build_prompt(
        kind="specialist", agent=specialist, prompts_dir=prompts_dir,
        pr_id=pr_id, pr_title=pr_title, pr_url=pr_url, pr_author=pr_author,
    )
    spec_agent_dir = run / "agents" / specialist
    spec_rc = run_codex(specialist, str(repo), spec_prompt, str(spec_agent_dir), effort=effort)
    if spec_rc != 0:
        log(f"{pr_id}: specialist {specialist} exited non-zero (see {spec_agent_dir}/{{log,err}}.txt)")
        return spec_rc
    spec_out = (spec_agent_dir / "output.md").read_text()

    # Stage specialist output to .codex-scratch so the critic can read it
    # via the path documented in prompts/critic.md. Overwritten with layered
    # content after a successful critic.
    scratch_path = repo / ".codex-scratch" / "specialists" / f"{specialist}.md"
    _stage_scratch(scratch_path, spec_out.encode())

    # A specialist that emitted zero probes (the 'No probes.' sentinel, the
    # only other run_codex-valid output) has nothing for the critic to
    # contest: _validate_critic_output already requires the critic answer with
    # a bare 'No probes.' in that case, so the critic codex call is
    # deterministic waste. Synthesize the identical layered output and skip it
    # — the single biggest specialist-phase quota saving on clean PRs.
    if not _probe_ids(spec_out):
        layered = spec_out + "\n\n---\n\nNo probes."
        (spec_agent_dir / "layered.md").write_text(layered)
        _stage_scratch(scratch_path, layered.encode())
        return 0

    crit_prompt = build_prompt(
        kind="critic", agent=f"critic-{specialist}", prompts_dir=prompts_dir,
        pr_id=pr_id, pr_title=pr_title, pr_url=pr_url, pr_author=pr_author,
    )
    crit_agent_dir = run / "agents" / f"critic-{specialist}"
    crit_rc = run_codex(f"critic-{specialist}", str(repo), crit_prompt, str(crit_agent_dir), effort=effort)
    if crit_rc != 0:
        # A timed-out critic (rc=124) no longer aborts the review — the review
        # completes. The raw, un-critiqued specialist output staged in scratch
        # would then be consumed by the aggregator as if it were a full angle,
        # even though the header reports the angle as skipped. Drop it so the
        # angle is genuinely absent; the raw output stays under
        # agents/<name>/output.md for forensics. (Hard failures — rc 4/5 —
        # abort the whole review, so their scratch is never consumed; it's
        # left in place as forensic evidence, the pre-existing contract.)
        if crit_rc == 124:
            scratch_path.unlink(missing_ok=True)
        log(f"{pr_id}: critic-{specialist} exited non-zero (see {crit_agent_dir}/{{log,err}}.txt)")
        return crit_rc
    crit_out = (crit_agent_dir / "output.md").read_text()

    err = _validate_critic_output(spec_out, crit_out)
    if err and not _probe_ids(crit_out) and _IN_BAND_REFUSAL_RE.search(crit_out):
        log(f"{pr_id}: critic-{specialist} declined the role in its answer — degrading this angle (per-call transient)")
        scratch_path.unlink(missing_ok=True)
        return 124
    if err:
        log(
            f"{pr_id}: critic-{specialist} contract violation: {err} "
            f"(see {crit_agent_dir}/output.md)"
        )
        return 4

    # A critic may emit a stale `### Probe N` carried in from prior-review /
    # pr-comments context (the `Probe N` token namespace is shared across the
    # staged files). The specialist's own probes are all resolved, so surplus
    # is noise, not breakage — drop those blocks (re.sub no-ops when there are
    # none) so the layered file stays a clean bijection the aggregator can
    # trust, rather than aborting all 7 angles. Mirrors the rc=124 soft-degrade
    # below; logged so the drop isn't silent.
    spec_probe_ids = set(_probe_ids(spec_out))
    # Fence-protect crit_out too: a phantom `### Probe N` inside a Sketch: fence
    # would otherwise become a block *boundary* for this re.sub, splitting the
    # fence out of its real block and deleting the legitimate content after it
    # as an "orphan".
    protected_crit_out, crit_fences = _protect_fences(crit_out)
    deorphaned = re.sub(
        r"^### Probe (\d+)\b.*?(?=^### Probe |\Z)",
        lambda m: m.group(0) if m.group(1) in spec_probe_ids else "",
        protected_crit_out, flags=re.MULTILINE | re.DOTALL,
    )
    if deorphaned != protected_crit_out:
        dropped = sorted(set(_PROBE_HEADER_RE.findall(protected_crit_out)) - spec_probe_ids, key=int)
        log(f"{pr_id}: critic-{specialist} stripped surplus probe(s) {dropped} not in specialist")

    # The pipeline owns the H2 the aggregator reads; a critic that resolved
    # every probe but dropped or repeated the header is still a valid critic.
    crit_body = _restore_fences(_CRITIC_H2_RE.sub("", deorphaned), crit_fences).strip("\n")
    layered = spec_out + "\n\n---\n\n## Critic counter-arguments\n\n" + crit_body + "\n"
    (spec_agent_dir / "layered.md").write_text(layered)
    _stage_scratch(scratch_path, layered.encode())
    return 0


def _abort(msg: str) -> int:
    log(msg)
    return 1


def _validate_intent(intent_out: Path) -> str:
    """Return the parsed intent line. Raise ValueError on contract violation."""
    if not intent_out.exists() or intent_out.stat().st_size == 0:
        raise ValueError("intent inference produced empty output")
    text = intent_out.read_text()
    # Select the intent line rather than requiring it to be the ONLY non-blank
    # line. The strict count made any stray line fatal — and since policy.md is
    # prepended to every agent, a prelude edit that never touches intent.md
    # could add one and abort every review on every repo before the specialists (it did,
    # in cd955a9). Selecting retires that whole class: no prompt wording can
    # kill the pipeline. Still fails loud when no intent line is produced at
    # all, which is the contract violation actually worth aborting on.
    matches = [ln for ln in text.splitlines() if ln.startswith("Inferred intent: ")]
    if not matches:
        raise ValueError("intent output missing 'Inferred intent: ' line")
    return matches[0]


def _frozen_intent(path: Path, current: str) -> str:
    """Reuse the first author-visible round's intent when one was staged."""
    if not path.exists() or path.stat().st_size == 0:
        return current
    frozen = path.read_text().rstrip("\n")
    if len(frozen) > 2000 or "\n" in frozen or not frozen.startswith("Inferred intent: "):
        raise ValueError("frozen intent must be one 'Inferred intent: ' line")
    return frozen


def _validate_scope_estimate(intent_out: Path) -> tuple[int, str]:
    """Return the model's minimal net-LOC estimate and one-line sketch."""
    lines = intent_out.read_text().splitlines()
    estimates = [ln for ln in lines if ln.startswith("Minimal fix estimate: ")]
    sketches = [ln for ln in lines if ln.startswith("Smaller fix sketch: ")]
    if len(estimates) != 1 or len(sketches) != 1:
        raise ValueError("intent output must contain one minimal-fix estimate and one smaller-fix sketch")
    match = re.fullmatch(r"Minimal fix estimate: ((?:\+-|[+-]?)\d+) net LOC", estimates[0].replace(",", ""))
    sketch = sketches[0].removeprefix("Smaller fix sketch: ").strip()
    if not match or not sketch:
        raise ValueError("intent output has a malformed minimal-fix estimate or empty sketch")
    rendered = match.group(1)
    if rendered.startswith("+-"):
        rendered = rendered[1:]
    return int(rendered), sketch[:complexity.MAX_SCOPE_TEXT]


def _run_standalone(
    name: str, repo_dir: str, run_dir: str, prompts_dir: str,
    pr_id: str, pr_title: str, pr_url: str, pr_author: str,
    effort: str = "high",
) -> int:
    """Build + run one standalone codex stage at agents/<name>/. Returns rc."""
    prompt = build_prompt(
        kind="standalone", agent=name, prompts_dir=prompts_dir,
        pr_id=pr_id, pr_title=pr_title, pr_url=pr_url, pr_author=pr_author,
    )
    agent_dir = Path(run_dir) / "agents" / name
    return run_codex(name, repo_dir, prompt, str(agent_dir), effort=effort)


def _test_gate(run: Path, scratch: Path, pr_id: str) -> int:
    """Wait for review-one-pr.sh's background `just test` job — every reporting
    path there writes <run>/test-results.md and THEN <run>/test-outcome.tsv, so
    that row's existence means the body is complete — and stage the results for
    the `tests` specialist + aggregator (the only readers; see
    prompts/common-header.md). Always 0: once the wait is up it stages a
    'not run' body, the shape a skipped test already has, so both readers
    always find the file. The wait ends at the worker deadline less
    TEST_GATE_DEADLINE_MARGIN_SEC (leaving the downstream readers enough budget
    to actually finish and post), or — only when that env is absent, i.e. replay
    and direct invocation — at TEST_GATE_MAX_WAIT_SEC. Never both: see the
    constants for why capping ahead of a live deadline abandons the test job."""
    outcome = run / "test-outcome.tsv"
    deadline_raw = os.environ.get("WORKER_DEADLINE_EPOCH")
    if deadline_raw:
        give_up = float(deadline_raw) - TEST_GATE_DEADLINE_MARGIN_SEC
    else:
        give_up = time.time() + TEST_GATE_MAX_WAIT_SEC
    while not outcome.exists():
        if time.time() >= give_up:
            log(f"{pr_id}: test-gate: no test-outcome.tsv within the gate's wait bound — staging 'not run'")
            _stage_scratch(scratch / "test-results.md",
                           b"**Result:** not run (worker timeout budget exhausted)\n")
            return 0
        time.sleep(TEST_GATE_POLL_SEC)
    _stage_scratch(scratch / "test-results.md", (run / "test-results.md").read_bytes())
    return 0


def _timed(name: str, pr_id: str, run: Path, timings: dict, lock: threading.Lock, fn):
    """Wrap one node: log start/done and record wall-clock + rc. Rewrites
    <run>/timings.json after every node so it is current on any abort path."""
    def go() -> int:
        t0 = time.time()
        log(f"{pr_id}: {name} start")
        rc = fn()
        t1 = time.time()
        with lock:
            timings[name] = {"start": round(t0, 3), "end": round(t1, 3), "rc": rc}
            (run / "timings.json").write_text(json.dumps(timings, indent=1) + "\n")
        log(f"{pr_id}: {name} done ({t1 - t0:.0f}s, rc={rc})")
        return rc
    return go


def _after(deps: list, fn) -> int:
    """DAG edge: run `fn` once every dependency future returned 0; otherwise
    propagate the first non-zero code without running (the caller reports the
    dependency's own failure, never this node's)."""
    for dep in deps:
        rc = dep.result()
        if rc != 0:
            return rc
    return fn()


def run_pipeline(
    repo_dir: str,
    run_dir: str,
    prompts_dir: str,
    pr_id: str,
    pr_title: str,
    pr_url: str,
    pr_author: str,
) -> int:
    """Run the full LLM review pipeline. Returns 0 on success, non-zero on
    any-stage failure. Aggregator output lands at
    <run_dir>/agents/aggregator/output.md."""
    global _codex_slots
    _codex_slots = threading.BoundedSemaphore(CODEX_MAX_CONCURRENCY)

    repo = Path(repo_dir)
    run = Path(run_dir)
    prev = Path(os.environ.get("LAST_RUN_DIR") or run)
    _head.update(at=0.0, sha="", want="" if (prev / LATE_ABORT_MARK).exists() else os.environ.get("HEAD_CHECK_SHA", ""))
    scratch = repo / ".codex-scratch"
    scratch.mkdir(parents=True, exist_ok=True)

    # One effort for the whole review, scaled to the reviewed diff (see
    # _reasoning_effort); floors read the whole PR. Absent → high / every angle.
    raw_loc = os.environ.get("PR_DIFF_LOC")
    effort = _reasoning_effort(int(raw_loc)) if raw_loc else "high"
    raw_full = os.environ.get("FULL_PR_LOC")
    diff_loc = int(raw_full) if raw_full else None
    active, skipped = _active_specialists(diff_loc)
    if skipped:
        _stage_scratch(scratch / "skipped-angles.md",
                       _skipped_angles_doc(Path(prompts_dir), diff_loc, skipped).encode())
        (run / "_skipped_angles.txt").write_text("\n".join(skipped) + "\n")

    common_kwargs = dict(
        repo_dir=repo_dir, run_dir=run_dir, prompts_dir=prompts_dir,
        pr_id=pr_id, pr_title=pr_title, pr_url=pr_url, pr_author=pr_author,
        effort=effort,
    )

    def intent_node() -> int:
        rc = _run_standalone("intent", **common_kwargs)
        if rc != 0:
            return rc
        try:
            current_intent = _validate_intent(run / "agents" / "intent" / "output.md")
            intent_text = _frozen_intent(run / "inputs" / "intent-anchor.md", current_intent)
        except ValueError as e:
            log(f"{pr_id}: {e} — aborting")
            return 4
        # Stage the VALIDATED line, not the raw output: the aggregator copies
        # this file verbatim into a public PR comment, and the raw output is
        # derived from PR-author-controlled inputs.
        _stage_scratch(scratch / "inferred-intent.md", (intent_text + "\n").encode())
        (run / "intent-anchor.md").write_text(intent_text + "\n")
        log(f"{pr_id}: {intent_text}")
        complexity_meta = run / "inputs" / "complexity-meta.json"
        if complexity_meta.exists():
            try:
                model_expected, sketch = _validate_scope_estimate(run / "agents" / "intent" / "output.md")
                meta = json.loads(complexity_meta.read_text())
                result = complexity.assess(
                    (run / "inputs" / "complexity-body.md").read_text(), meta["actual"],
                    json.loads((run / "inputs" / "complexity-comments.json").read_text()),
                    meta["authors"], meta["sha"], meta["author"], model_expected, sketch,
                )
            except (OSError, ValueError, KeyError, json.JSONDecodeError) as e:
                log(f"{pr_id}: complexity assessment failed: {e} — aborting")
                return 4
            (run / "complexity.json").write_text(json.dumps(result) + "\n")
            if result["over"] is not None:
                _stage_scratch(scratch / "complexity.md", (result["note"] + "\n").encode())
            log(f"{pr_id}: {result['note']}")
        return 0

    def dead_code_node() -> int:
        # Search-shaped (grep breadth, not reasoning depth) and re-verified by
        # consumers + critic, so medium effort regardless of PR size.
        rc = _run_standalone("dead-code-search", **dict(common_kwargs, effort="medium"))
        if rc != 0:
            # `consumers` never depended on this evidence: it always walks the
            # diff itself (prompts/specialists/consumers.md), and common-header
            # already documents an empty dead-code.md as the both-passes-failed
            # shape. So the failure costs no angle — stage it AS the evidence,
            # marked so a human debugging the run can tell it from "found
            # nothing", and complete the review.
            log(f"{pr_id}: dead-code search failed (exit={rc}) — staging a failure marker as its evidence")
            body = f"(dead-code pre-pass failed: exit {rc} — no evidence available)\n".encode()
        else:
            body = (run / "agents" / "dead-code-search" / "output.md").read_bytes()
        _stage_scratch(scratch / "dead-code.md", body)
        return 0

    timings: dict = {}
    tlock = threading.Lock()
    def timed(name, fn):
        return _timed(name, pr_id, run, timings, tlock, fn)

    prev_review = run / "inputs" / "previous-review.md"
    has_prev = prev_review.exists() and prev_review.stat().st_size > 0
    # The dead-code pre-pass feeds consumers alone, so it runs only when consumers does.
    run_dc = "consumers" in active
    log(f"{pr_id}: pipeline — intent ‖ " + ("dead-code-search ‖ " if run_dc else "") + f"{len(active)} specialists"
        + (f" (skipped under floor: {', '.join(skipped)}; {diff_loc} changed lines)" if skipped else "")
        + (" + momentum" if has_prev else "") + f" (codex cap {CODEX_MAX_CONCURRENCY})")
    # Every node is submitted up front; _after edges order them. Threads are not
    # the concurrency cap — the codex semaphore is — so the pool holds every node
    # at once and a ready node never queues behind a waiting one. Collect ALL
    # results, never break early: a hung future left to __exit__'s shutdown(wait=True)
    # blocked the pipeline indefinitely once (see SPECIALIST_TIMEOUT_SEC).
    with ThreadPoolExecutor(max_workers=len(SPECIALISTS) + 4) as ex:
        intent_f = ex.submit(timed("intent", intent_node))
        dc_f = ex.submit(timed("dead-code-search", dead_code_node)) if run_dc else None
        test_f = ex.submit(timed("test-gate", partial(_test_gate, run, scratch, pr_id)))
        deps = {"consumers": [intent_f, dc_f], "tests": [intent_f, test_f]}
        angles = {
            ex.submit(_after, deps.get(s, [intent_f]),
                      timed(s, partial(run_specialist, specialist=s, **common_kwargs))): s
            for s in active
        }
        if has_prev:
            angles[ex.submit(_after, [intent_f],
                             timed("momentum", partial(_run_standalone, "momentum", **common_kwargs)))] = "momentum"
        intent_rc = intent_f.result()
        if dc_f:
            dc_f.result()  # exception raised inside the node must still surface
        test_f.result()
        outcomes = []
        for fut in as_completed(angles):
            try:
                outcomes.append((angles[fut], fut.result(), None))
            except Exception as exc:
                outcomes.append((angles[fut], None, exc))
    # Abort precedence: only intent aborts here — every specialist depends on
    # it, so nothing has been spent. A dead-code-search failure is absorbed
    # inside dead_code_node (it stages a marked-failed dead-code.md, returns 0).
    if intent_rc != 0:
        return _abort(f"{pr_id}: intent inference failed (exit={intent_rc}) — aborting")
    if _head_moved():
        (run / LATE_ABORT_MARK).touch()
        log(f"{pr_id}: LATE_HEAD_ABORT head moved to {_head['sha'][:7]} before the final review — aborting")
        return HEAD_MOVED_RC

    timed_out: list[str] = []
    hard_failures: list[str] = []
    for name, rc, exc in outcomes:
        if exc is not None:
            hard_failures.append(f"{name}: raised {type(exc).__name__}: {exc}")
        elif rc == 124:
            # 124 = soft-degrade: a specialist timeout OR a per-call codex
            # capacity bounce (run_codex maps both here). Drop the angle and
            # complete the review; the reason is in the agent's own log.txt.
            timed_out.append(name)
            log(f"{pr_id}: specialist {name} did not complete (timeout / model-at-capacity) — degrading")
        elif rc != 0:
            hard_failures.append(f"{name}: exited non-zero (rc={rc})")

    # Hard failures (contract violations, crashes) are genuine breakage: abort
    # loudly so a real bug never ships a half-built review.
    if hard_failures:
        return _abort(f"{pr_id}: specialist hard failures: {'; '.join(hard_failures)} — aborting")

    # Timeouts (rc=124) do NOT abort: re-paying the whole fan-out for the angles
    # that already succeeded was pure quota waste and never converged. Name the
    # timed-out specialists in _wave_b_timeouts.txt (rendered as a ⏱️ header
    # warning); momentum is a re-review-only meta-angle, so its timeout only
    # drops the banner and stays out of the coverage sentinel.
    if timed_out:
        spec_timed_out = [n for n in timed_out if n in SPECIALISTS]
        if spec_timed_out:
            (run / "_wave_b_timeouts.txt").write_text("\n".join(spec_timed_out) + "\n")
        log(
            f"{pr_id}: {len(timed_out)} stage(s) did not complete "
            f"(timeout / model-at-capacity: {', '.join(timed_out)}) — completing review without them"
        )

    # Momentum may itself have timed out; only stage a real output.
    if has_prev and (run / "agents" / "momentum" / "output.md").exists():
        _stage_scratch(scratch / "momentum.md",
                       (run / "agents" / "momentum" / "output.md").read_bytes())
    log(f"{pr_id}: specialists complete")

    # Aggregator — runs after every node has resolved.
    log(f"{pr_id}: aggregator...")
    agg_prompt = build_prompt(
        kind="aggregator", agent="aggregator", prompts_dir=prompts_dir,
        pr_id=pr_id, pr_title=pr_title, pr_url=pr_url, pr_author=pr_author,
    )
    agg_dir = run / "agents" / "aggregator"
    # The aggregator is the single synthesis step that merges/dedupes/ranks
    # every angle into the posted review — the one place a premium reasoning
    # budget pays off, so it runs at xhigh regardless of the size-scaled effort.
    rc = timed("aggregator", partial(run_codex, "aggregator", str(repo), agg_prompt, str(agg_dir), effort="xhigh"))()
    if rc != 0:
        return _abort(f"{pr_id}: aggregator failed (exit={rc}) — aborting")
    log(f"{pr_id}: aggregator complete")
    return 0


def _trace_sigterm_source(signum: int, _frame: object) -> None:
    """SIGTERM forensics. On 2026-05-22 a SIGTERM aborted pipeline.py
    mid-specialists and no log evidence pointed at the sender (OOM/oomd
    silent, no internal timeout matched). Capture parent pid+cmdline
    and TracerPid before exiting so the next mystery kill is
    debuggable. Re-exits 128+signum to preserve the previous bash-side
    exit code (143 for SIGTERM)."""
    try:
        ppid = os.getppid()
        try:
            with open(f"/proc/{ppid}/cmdline", "rb") as f:
                parent_cmd = f.read().replace(b"\0", b" ").decode("utf-8", "replace").strip()
        except OSError:
            parent_cmd = "<unavailable>"
        tracer_pid = "0"
        try:
            with open("/proc/self/status") as f:
                for line in f:
                    if line.startswith("TracerPid:"):
                        tracer_pid = line.split(":", 1)[1].strip()
                        break
        except OSError:
            pass
        log(
            f"pipeline.py received signal={signum} ppid={ppid} "
            f"tracer_pid={tracer_pid} parent_cmd={parent_cmd[:200]!r}"
        )
    finally:
        signal.signal(signum, signal.SIG_DFL)
        os.kill(os.getpid(), signum)


def main() -> int:
    signal.signal(signal.SIGTERM, _trace_sigterm_source)
    if len(sys.argv) == 3 and sys.argv[1] == "--preflight-prompts":
        missing = missing_prompt_assets(sys.argv[2])
        for path in missing:
            sys.stderr.write(f"{path.name} missing or unreadable at {path}\n")
        return int(bool(missing))
    if len(sys.argv) != 3:
        sys.stderr.write(f"usage: {sys.argv[0]} REPO_DIR RUN_DIR\n")
        return 2
    repo_dir, run_dir = sys.argv[1], sys.argv[2]
    prompts_dir = os.environ.get(
        "PROMPTS_DIR", str(Path(__file__).resolve().parent.parent / "prompts")
    )
    return run_pipeline(
        repo_dir=repo_dir, run_dir=run_dir, prompts_dir=prompts_dir,
        pr_id=os.environ["PR_ID"],
        pr_title=os.environ["PR_TITLE"],
        pr_url=os.environ["PR_URL"],
        pr_author=os.environ["PR_AUTHOR"],
    )


if __name__ == "__main__":
    sys.exit(main())
