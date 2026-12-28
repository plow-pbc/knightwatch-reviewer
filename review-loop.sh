#!/bin/bash
# Container entrypoint: replace the systemd 2-min timer with an in-process
# poll loop. Waits for the dind sidecar's daemon, then runs review.sh
# (one foreground review per tick) every POLL_SECS. N containers = N
# concurrent reviews across N accounts; the shared per-PR flock keeps two
# containers off the same PR.
set -uo pipefail

cd "$(dirname "$0")"
# In the image the repo is the working dir; review.sh's libs and the
# tracked-repos manifest resolve relative to it. Default REVIEWER_LIB_DIR
# to the in-image lib so review.sh doesn't fall back to $HOME/.pr-reviewer/lib
# (which doesn't exist in the container). STATE_DIR / REPOS_DIR / WORKDIRS_DIR
# / LOCAL_STATE_DIR come from the compose environment.
# The entrypoint OWNS these paths — assign directly (not `${VAR:-default}`) so
# the container has one contract regardless of any inherited env. The worker
# otherwise defaults both to $HOME/.pr-reviewer/{lib,prompts}, which doesn't
# exist in the image (reviews abort at `probe-schema.md missing`).
#
# GH_TOKEN first, because gh_quota_report runs `gh api rate_limit` in THIS
# shell: config.env is mounted root-only and used to be read only by child
# processes (review.sh -> tracked-repos.sh), so the probe ran unauthenticated,
# failed, and the whole quota report was silent in production while every test
# passed. Read the file directly rather than through the manifest loader — that
# loader also brings repo enumeration, manifest overlays and kwr-config
# validation, none of which this loop touches.
#
# The re-pin below the source is load-bearing, and self-enforcing rather than
# fenced: config.env is operator-editable, so a stray REVIEWER_LIB_DIR /
# PROMPTS_DIR / STATE_DIR there would redirect lib and prompt resolution and
# every gh_*_file() in this shell. Because state-io.sh is then sourced THROUGH
# the re-pinned REVIEWER_LIB_DIR, deleting the re-pin breaks the container
# loudly at startup instead of quietly at runtime — the shape holds itself, so
# no source-order test has to hold it. STATE_DIR fails loud when absent for the
# same reason a conditional restore would not: compose also sets
# CONFIG_ENV_FILE, so nothing else would dereference it and `set -u` would not
# catch a config.env value winning.
_KWR_STATE_DIR="${STATE_DIR:?review-loop.sh requires STATE_DIR from the compose environment}"
_KWR_CODEX_HOME="${CODEX_HOME:?review-loop.sh requires CODEX_HOME from compose}"
_KWR_CODEX_REVIEWER_USER="${CODEX_REVIEWER_USER:-codex-reviewer}"
# The POSTCONDITION is the guard, not a file-shape test: whatever went wrong —
# absent, a directory, empty, a syntax error above the export, a renamed or
# unexported variable — the question is whether this shell ended up with the one
# thing the loop needs, and `source`'s own stderr names which shape failed.
# EXPORTS as well as asserts, because every consumer is a separate process: the
# probe's `gh api`, the `gh auth git-credential` helper the image wires for
# private clones, and the dispatched review.sh. Scoped to THIS entrypoint on
# purpose — config.env is sourced at three sites, and repairing one is how you get
# a contract that holds on the container surface and not the host (#245).
source "${CONFIG_ENV_FILE:?review-loop.sh requires CONFIG_ENV_FILE from the compose environment}"
export GH_TOKEN="${GH_TOKEN:?review-loop.sh: no GH_TOKEN after sourcing $CONFIG_ENV_FILE — the quota probe would run unauthenticated and report nothing}"
export REVIEWER_LIB_DIR="$(pwd)/lib" PROMPTS_DIR="$(pwd)/prompts" STATE_DIR="$_KWR_STATE_DIR"
export CODEX_HOME="$_KWR_CODEX_HOME" CODEX_REVIEWER_USER="$_KWR_CODEX_REVIEWER_USER"
# Same reason as GH_TOKEN above: quota_throttle.py runs as a separate process, so
# a bare `KWR_THROTTLE_PCT=0` in config.env would never reach it and an operator's
# explicit disable would silently keep throttling at the default. Exported by NAME
# only -- an unset var stays unset rather than being handed a value here, which
# keeps quota_throttle.py the single source of the defaults.
export KWR_THROTTLE_PCT KWR_THROTTLE_MIN_ELAPSED_H
export KWR_THROTTLE_WEEKEND_FACTOR KWR_THROTTLE_RESUME_PCT KWR_THROTTLE_TIMEZONE
unset _KWR_STATE_DIR _KWR_CODEX_HOME _KWR_CODEX_REVIEWER_USER

# Shared logger (timestamp + [w<WORKER_ID>] tag). LOG_FILE is unset here —
# review.sh sets it later — so log() falls back to stdout-only, which is what
# the container stream wants anyway.
source "$REVIEWER_LIB_DIR/state-io.sh"
POLL_SECS="${POLL_SECS:-30}"
# Time floor for refreshing the eligible-PR queue GLOBALLY: one container per
# window runs the GraphQL enumerate (election-serialized) and writes queue.json;
# all containers consume it every POLL_SECS and claim PRs via the per-PR flock.
# review.sh refreshes on this floor alone (no work-state gate), so enumeration
# runs ~once/ENUMERATE_SECS instead of once/POLL_SECS/container — that's what
# cuts the GraphQL burn. New PRs are discovered within one window.
export ENUMERATE_SECS="${ENUMERATE_SECS:-60}"
# Run PR-controlled `just test` as this unprivileged user (created in the image)
# so a hostile test recipe can't read Codex OAuth or the reviewer's tokens —
# see run_just_test in lib/run-dir.sh.
export REVIEWER_TEST_USER="${REVIEWER_TEST_USER:-reviewer-test}"

# The account bind arrives with host/container ownership from the previous
# image. Normalize it before any child starts so only the dedicated PR-reading
# identity can use Codex OAuth; its private home remains the sole traversable
# credential path for that UID.
chown -R "$CODEX_REVIEWER_USER:$CODEX_REVIEWER_USER" "$CODEX_HOME" \
    && chmod 700 "/home/$CODEX_REVIEWER_USER" "$CODEX_HOME" \
    || { echo "[review-loop] FATAL: cannot isolate $CODEX_HOME for $CODEX_REVIEWER_USER" >&2; exit 1; }

# Block until the dind daemon answers, so the first `just test` doesn't
# race the sidecar's startup. Fail loud if it never comes up.
for i in $(seq 1 60); do
    docker info >/dev/null 2>&1 && break
    [ "$i" -eq 60 ] && { log "[review-loop] FATAL: dind daemon (${DOCKER_HOST:-default}) never became ready"; exit 1; }
    sleep 2
done
log "[review-loop] dind ready at ${DOCKER_HOST:-default}; polling every ${POLL_SECS}s"

# Prove the actual OS boundary after the trusted token is loaded: the child gets
# a fresh allowlisted environment and its own UID/home, so root-only GitHub,
# repo and test-registry credentials stay unavailable even under prompt injection.
# After the dind wait, so the daemon check proves the fence rather than a
# daemon that is not up yet.
runuser -u "$CODEX_REVIEWER_USER" -- \
    env -i PATH="$PATH" HOME="/home/$CODEX_REVIEWER_USER" CODEX_HOME="$CODEX_HOME" \
    "$REVIEWER_LIB_DIR/codex-isolation-probe.sh" \
    || exit 1

# An UNPROVISIONED account (compose bind-mounts a codex-account-N dir that was
# never logged in — docker silently auto-creates it empty) has no auth.json.
# That state can't reach the offline path: _CODEX_AUTH_FATAL_RE (lib/pipeline.py)
# is pinned to refresh_token_reused|token_invalidated and excludes the "sign in"
# phrasing a logged-out codex emits, so no marker is written, the loop keeps
# claiming, and the account spin-aborts every PR it steals from a healthy
# sibling. Fail loud at startup instead — the container restart-loops visibly.
[ -s "$(codex_auth_json)" ] || {
    log "[review-loop] FATAL: no codex auth.json at $(codex_auth_json) — account not provisioned (CODEX_HOME=… codex login --device-auth)"
    exit 1
}

# Quota backoff: when codex caps this account, review-one-pr.sh writes the reset
# epoch to the quota-pause file (see lib/state-io.sh); this loop stops claiming
# reviews until it passes, so a capped account backs off and the other accounts
# carry the queue.
while true; do
    # Register + liveness tick: bump the pool dir's mtime so pool_status can
    # tell a running account from a stopped/decommissioned one whose dir
    # lingers on the shared volume (registration alone reads "active" forever).
    # This is the ONE registration point — it runs before any worker dispatch
    # and re-fires at least every POLL_SECS (a tick blocks on an in-flight
    # worker, hence pool_status's 2h threshold); stop-state writers rely on it,
    # their redirects silently fail to stick without it (unreachable here).
    mkdir -p "$(pool_state_dir)" && touch "$(pool_state_dir)"
    # GitHub quota headroom + top callers, self-throttled to one emission per
    # GH_QUOTA_REPORT_SECS across the fleet. Deliberately ABOVE the auth/quota/
    # rate-limit gates below: a paused fleet is exactly when an operator needs to
    # see the budget and who spent it, and gating the report behind the pause
    # would blind the logs during the only interesting window. /rate_limit costs
    # no quota, so this is free even while throttled.
    gh_quota_report
    # Fatal auth (invalidated token) → offline until operator re-login, NOT a
    # timed pause. Checked before quota: a 401-on-refresh never yields a usage
    # cap, so without this it would fall through and spin-abort every PR.
    if auth_offline_active; then
        # Container recipe, not the host-side CODEX_HOME one line 64 prints:
        log "[review-loop] codex login unusable (auth or plan) — worker OFFLINE until re-login (docker compose exec reviewer-${WORKER_ID} runuser -u $CODEX_REVIEWER_USER -- env HOME=/home/$CODEX_REVIEWER_USER CODEX_HOME=$CODEX_HOME codex login --device-auth); skipping tick"
        sleep "$POLL_SECS"; continue
    fi
    rm -f "$(auth_offline_file)"  # absent or re-logged (newer auth.json); resume claiming
    if quota_active; then
        log "[review-loop] codex quota-paused — skipping tick"
        sleep "$POLL_SECS"; continue
    fi
    rm -f "$(quota_pause_file)"   # absent or window passed; resume claiming
    # Preemptive weekly-quota throttle. The hard cap above is reactive -- by the
    # time it fires the account is at 100% and dark for days. This one reads the
    # usage snapshot codex already writes into its rollouts and backs the account
    # off BEFORE it exhausts the window. Evaluated after the cap so a capped
    # account never reaches it, and re-evaluated on every tick: while throttled
    # `used` is frozen while `elapsed` grows, so the projection strictly falls
    # and the account resumes on its own once it is back under the line.
    if throttle_active; then
        log "[review-loop] weekly-quota throttled — skipping tick (until $(date -d "@$(head -n1 "$(throttle_pause_file)")" '+%a %H:%M' 2>/dev/null || echo 'window'))"
        sleep "$POLL_SECS"; continue
    fi
    rm -f "$(throttle_pause_file)"   # absent or window passed; resume claiming
    # Fail OPEN but never SILENT. A broken decide -- a traceback, an unreadable
    # snapshot, python3 gone missing -- must not stop the fleet reviewing, but
    # it must not read as "under quota" either: that is the throttle quietly
    # ceasing to exist while the logs still look healthy, which is the exact
    # dark-period this feature exists to prevent. Merge stderr in and require a
    # bare epoch back, so anything else is reported rather than assumed benign.
    THROTTLE_OUT=$(python3 "$REVIEWER_LIB_DIR/quota_throttle.py" \
        decide --usage "$(usage_snapshot_file)" 2>&1); THROTTLE_RC=$?
    THROTTLE_UNTIL=""
    if [ "$THROTTLE_RC" -ne 0 ]; then
        log "[review-loop] weekly-quota decide FAILED rc=$THROTTLE_RC — throttle inactive this tick: $(printf '%s' "$THROTTLE_OUT" | tr '\n' ' ' | cut -c1-200)"
    elif [ -n "$THROTTLE_OUT" ]; then
        case "$THROTTLE_OUT" in
            *[!0-9]*) log "[review-loop] weekly-quota decide returned a non-epoch — throttle inactive this tick: $(printf '%s' "$THROTTLE_OUT" | tr '\n' ' ' | cut -c1-200)" ;;
            *) THROTTLE_UNTIL="$THROTTLE_OUT" ;;
        esac
    fi
    if [ -n "$THROTTLE_UNTIL" ]; then
        printf '%s\n' "$THROTTLE_UNTIL" > "$(throttle_pause_file)"
        # Read the percentage with sed rather than a second python spawn: the
        # snapshot is one flat JSON object, and nesting a python -c inside a
        # log "$( )" is a quoting hazard for no benefit.
        _used=$(sed -n 's/.*"used_percent": *\([0-9.]*\).*/\1/p' "$(usage_snapshot_file)" 2>/dev/null)
        log "[review-loop] weekly-quota throttle engaged (${_used:-?}% of weekly cap used) — pausing until $(date -d "@$THROTTLE_UNTIL" '+%a %H:%M' 2>/dev/null || echo "$THROTTLE_UNTIL")"
        sleep "$POLL_SECS"; continue
    fi
    # GitHub rate limit → skip the tick. Unlike the two gates above (per-account
    # codex state) this one is FLEET-TOTAL: every container and the host systemd
    # timers spend one PAT and read one bind-mounted inode (lib/state-io.sh), so
    # whichever actor trips the limit pauses all of them. Without it each unit
    # re-attempts against the throttled token every POLL_SECS, which is how a
    # transient limit turned into a two-day retry storm.
    if gh_pause_active; then
        log "[review-loop] github rate-limited — skipping tick (until $(date -d "@$(head -n1 "$(gh_pause_file)")" '+%H:%M:%S' 2>/dev/null || echo 'window'))"
        sleep "$POLL_SECS"; continue
    fi
    # Deliberately NO `rm` counterpart to the two above. Those files have a
    # single owner each, so clearing one is safe; this one has six writers, and
    # the gap between the check above and a delete here is wide enough (subshell,
    # date, head, log) for a sibling to stamp a fresh pause that we would then
    # erase — resuming all six against the throttled PAT. Nothing needs the
    # delete: gh_pause_active treats an expired window and a missing file alike,
    # and the next limit overwrites it atomically.
    # review.sh returns 0 on normal/no-PR/transient-enumerate-failure ticks
    # and non-zero ONLY on fatal misconfig (missing worker script, no tracked
    # repos). Surface that loudly via container exit + restart instead of
    # spinning forever on a broken config.
    ./review.sh || { log "[review-loop] FATAL: review.sh exited non-zero — config/auth error; exiting for container restart"; exit 1; }
    sleep "$POLL_SECS"
done
