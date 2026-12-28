#!/usr/bin/env bash
# Smoke for the enumerate-once-distribute behavior of review.sh:
#   A. Freshness skip — a 2nd review.sh run inside ENUMERATE_SECS makes ZERO
#      gh enumerate calls (the whole point: one refresh per window).
#   B. Election — two concurrent review.sh runs on a stale queue → exactly
#      one performs the gh enumerate (the other loses the election flock).
#   C. Claim spreading — when specs[0]'s per-PR flock is already held, the
#      consumer skips it and dispatches specs[1] instead.
#   D. Anti-starvation — a STALE queue refetches even when its specs' locks are
#      free (reviewed-but-still-queued PR); refresh fires on the plain time
#      floor regardless of queue/lock state (the removed AND-gate starved here).
#   E. Floor cadence — empty queue: fresh→no refetch, stale→refetch (the floor
#      is the only refresh trigger; idle discovers new PRs on it, not before).
#   H. One claim per tick — two eligible, lock-free specs → exactly one
#      dispatch, the triggered spec ahead of an older untriggered one; the
#      rest of a snapshot is never trusted after a review (#288).
#   H2. No claim from a stale queue — losing the refresh election claims nothing.
#   G. Aging order — the refreshed queue is served oldest-waiting first: the
#      PR whose updatedAt is older heads the queue regardless of the order the
#      enumeration returned it in (#247, #253).
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TMPDIR_BASE=$(mktemp -d -t queue-dist-XXXXXX); trap 'rm -rf "$TMPDIR_BASE"' EXIT
export STATE_DIR="$TMPDIR_BASE/state"; export LOG_FILE="$STATE_DIR/orchestrator.log"
export REPOS_DIR="$STATE_DIR/repos"; export WORKDIRS_DIR="$STATE_DIR/workdirs"
mkdir -p "$STATE_DIR/locks" "$REPOS_DIR" "$WORKDIRS_DIR"
export BOT_USER="${BOT_USER:-srosro}"
export WORKER_ID="solo"
cat > "$STATE_DIR/repos.conf" <<'CONF'
REPOS=("cncorp/plow" "cncorp/plow-content")
declare -A KID_PATHS=()
CONF
export HOME="$TMPDIR_BASE/home"; mkdir -p "$HOME/.local/bin"; export PATH="$HOME/.local/bin:$PATH"

# gh stub: log every call; two open PRs (one per repo, trusted author), no comments.
GH_LOG="$TMPDIR_BASE/gh-calls.log"; export GH_LOG
cat > "$HOME/.local/bin/gh" <<'STUB'
#!/bin/bash
echo "$*" >> "$GH_LOG"
if [ "$1" = "api" ] && [ "$2" = "graphql" ]; then
    case "$4" in
        "q=repo:cncorp/plow "*)         echo '{"data":{"search":{"nodes":[{"number":1,"title":"P1","headRefName":"f1","headRefOid":"aaa111","updatedAt":"2026-05-29T02:00:00Z","author":{"login":"dev"},"repository":{"nameWithOwner":"cncorp/plow"}}]}}}';;
        "q=repo:cncorp/plow-content "*) echo '{"data":{"search":{"nodes":[{"number":2,"title":"P2","headRefName":"f2","headRefOid":"bbb222","updatedAt":"2026-05-29T01:00:00Z","author":{"login":"dev"},"repository":{"nameWithOwner":"cncorp/plow-content"}}]}}}';;
        *) echo '{"data":{"search":{"nodes":[]}}}';;
    esac
elif [ "$1" = "api" ]; then
    for arg in "$@"; do case "$arg" in */issues/*/comments*) echo '[]'; exit 0;; */pulls/*/commits*) echo '2020-01-01T00:00:00Z'; exit 0;; */collaborators/*/permission) echo write; exit 0;; esac; done
    echo "{}"
else echo "{}"; fi
STUB
chmod +x "$HOME/.local/bin/gh"
. "$SCRIPT_DIR/tests/worker-smoke-helpers.sh"
write_worker_flock_stub_if_missing "$HOME/.local/bin"
write_worker_timeout_stub_if_missing "$HOME/.local/bin"

export REVIEWER_LIB_DIR="$TMPDIR_BASE/lib"; mkdir -p "$REVIEWER_LIB_DIR"
for f in bootstrap.sh state-io.sh auth.sh github-app.sh gh-retry.sh locking.sh tracked-repos.sh gh-comments.sh run-dir.sh pr-enumerate.sh queue.sh prune-runs.sh; do
    cp "$PROJECT_ROOT/lib/$f" "$REVIEWER_LIB_DIR/$f"
done
cat > "$REVIEWER_LIB_DIR/review-one-pr.sh" <<'WORKER'
#!/bin/bash
echo "WORKER_DISPATCHED repo=$1 pr=$2 sha=$3" >> "$LOG_FILE"
WORKER
chmod +x "$REVIEWER_LIB_DIR/review-one-pr.sh"

# Source the real queue + lock helpers so scenarios D/E can write a queue with
# a controlled refreshed_at and hold flocks directly. TMPDIR for write_queue's
# atomic mktemp (review.sh itself re-pins TMPDIR via tracked-repos.sh).
export TMPDIR="$TMPDIR_BASE/tmp"; mkdir -p "$TMPDIR"
. "$REVIEWER_LIB_DIR/locking.sh"
. "$REVIEWER_LIB_DIR/queue.sh"
TWO_SPECS='[
  {"repo":"cncorp/plow","pr_num":1,"sha":"aaa111","branch":"f1","title":"P1","force_whole_pr":false,"trigger_user":"","trigger_body":"","tick_at":"2026-05-29T00:00:00Z"},
  {"repo":"cncorp/plow-content","pr_num":2,"sha":"bbb222","branch":"f2","title":"P2","force_whole_pr":false,"trigger_user":"","trigger_body":"","tick_at":"2026-05-29T00:00:00Z"}]'

run_review(){ : > "$LOG_FILE"; "$@" bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 || true; }
gh_enumerate_calls(){ local n; n=$(grep -cE '^api graphql' "$GH_LOG" 2>/dev/null || true); echo "${n:-0}"; }
STALE_TS="$(( $(date +%s) - 120 ))"   # 120s ago → stale at ENUMERATE_SECS=60

# --- A. freshness skip (default ENUMERATE_SECS=60) ---
echo "  A: freshness — 2nd run inside window makes 0 gh enumerate calls..."
rm -f "$STATE_DIR/queue.json"; : > "$GH_LOG"
run_review                       # 1st run: stale/missing → refreshes
first=$(gh_enumerate_calls); [ "$first" -ge 1 ] || { echo "FAIL A: 1st run made no enumerate calls"; exit 1; }
: > "$GH_LOG"
run_review                       # 2nd run: queue fresh → must NOT enumerate
second=$(gh_enumerate_calls)
[ "$second" -eq 0 ] || { echo "FAIL A: 2nd run inside window made $second enumerate calls, expected 0"; cat "$GH_LOG"; exit 1; }
echo "  OK A"

# --- B. election — two concurrent stale-queue runs → exactly 1 enumerates ---
echo "  B: election — concurrent refresh, exactly one enumerates..."
rm -f "$STATE_DIR/queue.json"; : > "$GH_LOG"
ENUMERATE_SECS=120 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 &
ENUMERATE_SECS=120 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 &
wait
plow_calls=$(grep -c 'q=repo:cncorp/plow ' "$GH_LOG" 2>/dev/null || true); plow_calls="${plow_calls:-0}"
[ "$plow_calls" -ge 1 ] || { echo "FAIL B: neither runner enumerated — both review.sh runs may have errored (false-pass guard)"; cat "$GH_LOG"; exit 1; }
[ "$plow_calls" -le 1 ] || { echo "FAIL B: both containers enumerated (cncorp/plow listed $plow_calls times)"; cat "$GH_LOG"; exit 1; }
echo "  OK B"

# --- C. claim spreading — specs[0] flock held → consumer dispatches specs[1].
#        Hold PR1's lock in THIS shell via a dedicated FD (deterministic, no
#        background race); review.sh's own flock -n correctly sees it held. ---
echo "  C: claim spreading — held lock on PR1 → PR2 dispatched..."
write_queue "$STATE_DIR" "$(date +%s)" "$TWO_SPECS"   # seed queue directly (independent of enumerate)
exec {pr1_fd}>"$STATE_DIR/locks/cncorp_plow__1"
flock -n "$pr1_fd" || { echo "FAIL C: could not hold PR1 lock"; exit 1; }
: > "$LOG_FILE"
ENUMERATE_SECS=999 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 || true   # fresh queue, consume only
exec {pr1_fd}>&-   # release PR1
grep -q 'WORKER_DISPATCHED repo=cncorp/plow-content pr=2' "$LOG_FILE" || { echo "FAIL C: PR2 not dispatched"; cat "$LOG_FILE"; exit 1; }
grep -q 'WORKER_DISPATCHED repo=cncorp/plow pr=1' "$LOG_FILE" && { echo "FAIL C: PR1 dispatched despite held lock"; cat "$LOG_FILE"; exit 1; }
echo "  OK C"

# --- D. anti-starvation: a STALE queue refetches even when its specs' per-PR
#        locks are FREE (e.g. a reviewed-but-still-queued PR). The removed
#        AND-gate read a free lock as "claimable work" and suppressed the
#        refresh forever, starving new-PR discovery — the round-2 [blocking]
#        bug. Refresh must fire on the time floor regardless of queue state. ---
echo "  D: stale queue (specs present, locks free) → refetch (anti-starvation)..."
write_queue "$STATE_DIR" "$STALE_TS" "$TWO_SPECS"   # stale; PR1/PR2 locks free
: > "$GH_LOG"
ENUMERATE_SECS=60 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 || true
d_calls=$(gh_enumerate_calls)
[ "$d_calls" -ge 1 ] || { echo "FAIL D (starvation regression): stale queue with free-lock specs did NOT refetch ($d_calls); refresh must fire on the floor regardless of queue/lock state"; cat "$GH_LOG"; exit 1; }
echo "  OK D"

# --- E. floor cadence on an idle (EMPTY) queue: fresh → NO refetch, stale →
#        refetch once. The time floor is the only refresh trigger, so an idle
#        system discovers new PRs on the floor but not before it. ---
echo "  E: empty queue — fresh→no refetch, stale→refetch (floor-only idle)..."
write_queue "$STATE_DIR" "$(date +%s)" '[]'
: > "$GH_LOG"; ENUMERATE_SECS=120 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 || true
e_fresh=$(gh_enumerate_calls)
[ "$e_fresh" -eq 0 ] || { echo "FAIL E: fresh empty queue re-enumerated $e_fresh time(s)"; cat "$GH_LOG"; exit 1; }
write_queue "$STATE_DIR" "$STALE_TS" '[]'
: > "$GH_LOG"; ENUMERATE_SECS=60 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 || true
e_stale=$(gh_enumerate_calls)
[ "$e_stale" -ge 1 ] || { echo "FAIL E: stale empty (idle) queue did NOT refetch ($e_stale) — the floor must refresh an idle queue so new PRs are discovered"; cat "$GH_LOG"; exit 1; }
echo "  OK E"

# --- G. aging order — enumeration lists cncorp/plow first (newer updatedAt),
#        cncorp/plow-content second (older). The written queue must lead with
#        the older one: position in the queue is age, not enumeration order. ---
echo "  G: aging order — older updatedAt heads the refreshed queue..."
rm -rf "$STATE_DIR/queue.json" "$STATE_DIR/seen-updated"   # a prior scenario's watermark would idle-skip the PRs
run_review
head_repo=$(jq -r '.specs[0].repo' "$STATE_DIR/queue.json")
[ "$head_repo" = "cncorp/plow-content" ] || { echo "FAIL G: expected the older PR (cncorp/plow-content) at the head of the queue, got $head_repo"; jq . "$STATE_DIR/queue.json"; exit 1; }
echo "  OK G"

# --- H. one claim per tick, and the triggered spec wins it: both specs are
#        eligible and lock-free, yet a tick reviews exactly one (a second claim
#        would come from a snapshot that went stale during the first review —
#        the duplicate-review bug, #288). PR1 is newer but carries a pending
#        trigger, so it is the one dispatched ahead of the older PR2. ---
echo "  H: one claim per tick — exactly 1 dispatch, the triggered PR..."
write_queue "$STATE_DIR" "$(date +%s)" "$(jq -c '.[0].since = "2026-05-29T02:00:00Z" | .[0].trigger_user = "dev"
    | .[1].since = "2026-05-29T01:00:00Z"' <<<"$TWO_SPECS")"
mkdir -p "$WORKDIRS_DIR/cncorp_plow__9/.git" "$WORKDIRS_DIR/cncorp_plow__9-test/.git"   # a killed run's leftovers
run_review env ENUMERATE_SECS=999
[ -z "$(ls -A "$WORKDIRS_DIR")" ] || { echo "FAIL H: a killed review's workdirs survived the next tick — they pile up on /local until the same PR is reviewed again"; ls -A "$WORKDIRS_DIR"; exit 1; }
n=$(grep -c '^WORKER_DISPATCHED ' "$LOG_FILE" 2>/dev/null || true)
[ "${n:-0}" -eq 1 ] || { echo "FAIL H: expected exactly 1 dispatch per tick, got ${n:-0}"; cat "$LOG_FILE"; exit 1; }
grep -q 'WORKER_DISPATCHED repo=cncorp/plow pr=1' "$LOG_FILE" || { echo "FAIL H: triggered PR1 not dispatched ahead of the older PR2"; cat "$LOG_FILE"; exit 1; }
echo "  OK H"

# --- H2. never claim from a stale queue: another container holds the refresh
#        election (its enumerate is still running), so this tick must claim
#        nothing rather than serve specs the in-flight refresh may drop. ---
echo "  H2: stale queue + lost election → no dispatch..."
write_queue "$STATE_DIR" "$STALE_TS" "$TWO_SPECS"
exec {enum_fd}>"$STATE_DIR/locks/__enumerator"
flock -n "$enum_fd" || { echo "FAIL H2: could not hold the enumerator lock"; exit 1; }
: > "$LOG_FILE"
ENUMERATE_SECS=60 bash "$PROJECT_ROOT/review.sh" >/dev/null 2>&1 || true
exec {enum_fd}>&-
n=$(grep -c '^WORKER_DISPATCHED ' "$LOG_FILE" 2>/dev/null || true)
[ "${n:-0}" -eq 0 ] || { echo "FAIL H2: claimed from a stale queue while another container was refreshing (got ${n:-0} dispatches)"; cat "$LOG_FILE"; exit 1; }
echo "  OK H2"

echo "ALL PASS: queue-distribute-smoke.sh"
