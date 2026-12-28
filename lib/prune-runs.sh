#!/usr/bin/env bash
# Run-history retention for the shared STATE_DIR.
#
# Every review writes runs/<repo_slug>__<pr>__<UTC ts>__<sha7>/ and nothing
# reaped it, so the shared volume grew without bound. prune_runs keeps the
# last RUNS_KEEP_DAYS days plus every older run something still reads:
#   - all runs of a PR that is open now: prior reviews, carried-forward
#     probes, KNOWN_SHA and the LOC-trend baseline walk a PR's whole history
#     (run-dir.sh author_visible_runs_iter, loc-trend.sh);
#   - every run named by a dir under replays/<set>/, since a replay reads its
#     source run in place.
# The status page reads 56 days back, inside the window. The retired
# runs-trash/ dir has no reader and goes too.
#
# Age is the timestamp in the run dir's own name, never mtime. A name that
# doesn't parse as a run is left alone.
#
# Open PRs come from STATE_DIR/open-prs, which review.sh's refresh_queue
# rewrites on every enumerate. A missing list, or one older than
# OPEN_PRS_MAX_AGE_MIN, refuses the whole prune: a stale view of what is open
# must never delete a live PR's history.
#
#   prune_runs STATE_DIR MODE         MODE: dry-run (report only) | enforce
#   lib/prune-runs.sh [--enforce]     by hand, against ${STATE_DIR:-/shared}
#
# review.sh runs it once a day with MODE=${RUNS_RETENTION:-dry-run}.

RUNS_KEEP_DAYS="${RUNS_KEEP_DAYS:-60}"
RUNS_RETENTION_EVERY_MIN=1440
OPEN_PRS_MAX_AGE_MIN=60
RUN_NAME_RE='^(.+__[0-9]+)__([0-9]{8}T[0-9]{6})[0-9]{3}Z__[0-9a-f]+$'

# runs_retention_due STATE_DIR — true at most once per RUNS_RETENTION_EVERY_MIN,
# claiming the slot as it answers so the next tick's container doesn't repeat it.
runs_retention_due() {
    local stamp="$1/runs-retention.stamp"
    [ -z "$(find "$stamp" -mmin -"$RUNS_RETENTION_EVERY_MIN" 2>/dev/null)" ] && touch "$stamp"
}

_gib() { awk -v kb="$1" 'BEGIN { printf "%.1f", kb / 1048576 }'; }

prune_runs() {
    local state_dir="$1" mode="$2"
    local runs="$state_dir/runs" trash="$state_dir/runs-trash" open="$state_dir/open-prs"
    case "$mode" in dry-run|enforce) ;; *) echo "prune_runs: unknown mode '$mode'" >&2; return 2 ;; esac
    if [ -z "$(find "$open" -mmin -"$OPEN_PRS_MAX_AGE_MIN" 2>/dev/null)" ]; then
        echo "runs retention: $open missing or older than ${OPEN_PRS_MAX_AGE_MIN}m — refusing to prune" >&2
        return 1
    fi

    local -A open_pr=() replay_run=()
    local name
    while IFS= read -r name; do [ -n "$name" ] && open_pr[$name]=1; done < "$open"
    while IFS= read -r name; do replay_run[$name]=1; done \
        < <(find "$state_dir/replays" -mindepth 2 -maxdepth 2 -type d -printf '%f\n' 2>/dev/null)

    local cutoff
    cutoff=$(date -u -d "@$(( $(date +%s) - RUNS_KEEP_DAYS * 86400 ))" +%Y%m%dT%H%M%S)
    local -a doomed=() kept=()
    while IFS= read -r name; do
        [[ "$name" =~ $RUN_NAME_RE ]] || continue
        [[ "${BASH_REMATCH[2]}" < "$cutoff" ]] || continue
        if [ -n "${open_pr[${BASH_REMATCH[1]}]:-}" ]; then
            kept+=("open PR ${BASH_REMATCH[1]}")
        elif [ -n "${replay_run[$name]:-}" ]; then
            kept+=("replay source ${BASH_REMATCH[1]}")
        else
            doomed+=("$name")
        fi
    done < <(find "$runs" -mindepth 1 -maxdepth 1 -type d -printf '%f\n')

    local kb=0 trash_kb=0
    [ "${#doomed[@]}" -eq 0 ] \
        || kb=$(cd "$runs" && printf '%s\0' "${doomed[@]}" | du -sc --files0-from=- | tail -1 | cut -f1)
    [ ! -d "$trash" ] || trash_kb=$(du -s "$trash" | cut -f1)

    local verb="would remove"; [ "$mode" = enforce ] && verb="removing"
    echo "runs retention ($mode): $verb ${#doomed[@]} run dirs older than ${RUNS_KEEP_DAYS}d ($(_gib "$kb") GiB) and runs-trash ($(_gib "$trash_kb") GiB); keeping ${#kept[@]} older runs still read:"
    [ "${#kept[@]}" -eq 0 ] || printf '%s\n' "${kept[@]}" | sort | uniq -c | sed 's/^ */  /'

    [ "$mode" = enforce ] || return 0
    for name in "${doomed[@]}"; do rm -rf -- "${runs:?}/$name"; done
    [ ! -d "$trash" ] || rm -rf -- "$trash"
    echo "runs retention (enforce): done"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    set -euo pipefail
    case "${1:-}" in
        "") prune_runs "${STATE_DIR:-/shared}" dry-run ;;
        --enforce) prune_runs "${STATE_DIR:-/shared}" enforce ;;
        *) echo "usage: $0 [--enforce]" >&2; exit 2 ;;
    esac
fi
