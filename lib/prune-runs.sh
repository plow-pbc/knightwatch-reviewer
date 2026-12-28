#!/usr/bin/env bash
# Run-history retention for the shared STATE_DIR.
#
# Every review writes runs/<repo_slug>__<pr>__<UTC ts>__<sha7>/ and nothing
# reaped it, so the shared volume grew without bound. prune_runs keeps the
# last RUNS_KEEP_DAYS days plus every older run something still reads:
#   - all runs of a PR that is open now, or that has a run inside the
#     window: prior reviews, carried-forward probes, KNOWN_SHA and the
#     LOC-trend baseline walk a PR's whole history (run-dir.sh
#     author_visible_runs_iter, loc-trend.sh). The recent-run half also
#     covers a PR the GitHub search happened to omit;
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
# review.sh calls run_daily_retention with MODE=${RUNS_RETENTION:-dry-run}.

RUNS_KEEP_DAYS=60
RUNS_RETENTION_EVERY_MIN=1440
OPEN_PRS_MAX_AGE_MIN=60
RUN_NAME_RE='^(.+__[0-9]+)__([0-9]{8}T[0-9]{6})[0-9]{3}Z__[0-9a-f]+$'

# run_daily_retention STATE_DIR MODE — prune_runs at most once per
# RUNS_RETENTION_EVERY_MIN. The stamp is claimed before the run so the next
# tick's container doesn't start a second one; a refused or failed run
# backdates it to retry in an hour. Prints prune_runs' report.
run_daily_retention() {
    local stamp="$1/runs-retention.stamp"
    [ -z "$(find "$stamp" -mmin -"$RUNS_RETENTION_EVERY_MIN" 2>/dev/null)" ] || return 0
    touch "$stamp"
    prune_runs "$1" "$2" 2>&1 || touch -d "-$((RUNS_RETENTION_EVERY_MIN - 60)) minutes" "$stamp"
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

    # Every listing is read whole and checked: a partial one would drop
    # protections and let enforce delete a run something still reads.
    local open_list replays="" listing name
    open_list=$(cat "$open") || return 1
    [ ! -d "$state_dir/replays" ] \
        || replays=$(find "$state_dir/replays" -mindepth 2 -maxdepth 2 -type d -printf '%f\n') || return 1
    listing=$(find "$runs" -mindepth 1 -maxdepth 1 -type d -printf '%f\n') || return 1
    local -A open_pr=() replay_run=()
    while IFS= read -r name; do [ -n "$name" ] && open_pr[$name]=1; done <<< "$open_list"
    while IFS= read -r name; do [ -n "$name" ] && replay_run[$name]=1; done <<< "$replays"

    local cutoff
    cutoff=$(date -u -d "@$(( $(date +%s) - RUNS_KEEP_DAYS * 86400 ))" +%Y%m%dT%H%M%S)
    local -a old=() doomed=() kept=()
    local -A recent_pr=()
    while IFS= read -r name; do
        [[ "$name" =~ $RUN_NAME_RE ]] || continue
        if [[ "${BASH_REMATCH[2]}" < "$cutoff" ]]; then old+=("$name"); else recent_pr[${BASH_REMATCH[1]}]=1; fi
    done <<< "$listing"
    for name in "${old[@]}"; do
        [[ "$name" =~ $RUN_NAME_RE ]]
        if [ -n "${open_pr[${BASH_REMATCH[1]}]:-}" ]; then
            kept+=("open PR ${BASH_REMATCH[1]}")
        elif [ -n "${recent_pr[${BASH_REMATCH[1]}]:-}" ]; then
            kept+=("recent run ${BASH_REMATCH[1]}")
        elif [ -n "${replay_run[$name]:-}" ]; then
            kept+=("replay source ${BASH_REMATCH[1]}")
        else
            doomed+=("$name")
        fi
    done

    local kb=0 trash_kb=0
    [ "${#doomed[@]}" -eq 0 ] \
        || kb=$(cd "$runs" && printf '%s\0' "${doomed[@]}" | du -sc --files0-from=- | tail -1 | cut -f1)
    [ ! -d "$trash" ] || trash_kb=$(du -s "$trash" | cut -f1)

    local verb="would remove"; [ "$mode" = enforce ] && verb="removing"
    echo "runs retention ($mode): $verb ${#doomed[@]} run dirs older than ${RUNS_KEEP_DAYS}d ($(_gib "$kb") GiB) and runs-trash ($(_gib "$trash_kb") GiB); keeping ${#kept[@]} older runs still read:"
    [ "${#kept[@]}" -eq 0 ] || printf '%s\n' "${kept[@]}" | sort | uniq -c | sed 's/^ */  /'

    [ "$mode" = enforce ] || return 0
    for name in "${doomed[@]}"; do rm -rf -- "${runs:?}/$name" || return 1; done
    [ ! -d "$trash" ] || rm -rf -- "$trash" || return 1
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
