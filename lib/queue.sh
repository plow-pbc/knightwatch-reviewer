#!/usr/bin/env bash
# Shared work-list queue for the enumerate-once-distribute model.
#
# One container per ENUMERATE_SECS window runs the GraphQL-heavy enumerate
# + per-PR eligibility scan (review.sh's refresh_queue) under the election
# flock and writes the eligible-PR specs here; EVERY container then consumes
# the queue, claiming PRs via the existing per-PR flock. This collapses the
# redundant N-container enumeration that exhausted the 5000/hr GraphQL quota
# to a single refresh per window while keeping N-way review parallelism.
#
# Queue file: $STATE_DIR/queue.json (on the SHARED `claims` volume) —
#   {"refreshed_at": <epoch>, "specs": [ {dispatch spec}, ... ]}
# Freshness keys off the refreshed_at FIELD (not file mtime) so it stays
# portable across GNU/BSD without stat(1)/date(1) flag divergence.
# Written atomically (tmp in $TMPDIR + mv) so a consumer never reads a
# half-written file. Depends on lib/locking.sh being sourced (flock helpers).

# queue_path STATE_DIR
queue_path() { printf '%s/queue.json' "$1"; }

# queue_needs_refresh STATE_DIR MAX_AGE_SECS NOW_EPOCH — exit 0 (needs
# refresh) if the queue is missing/unreadable or its refreshed_at is at
# least MAX_AGE_SECS old; exit 1 if still fresh.
queue_needs_refresh() {
    local f refreshed; f=$(queue_path "$1")
    [ -f "$f" ] || return 0
    refreshed=$(jq -r '.refreshed_at // 0' "$f" 2>/dev/null) || return 0
    [ "$(( $3 - refreshed ))" -ge "$2" ]
}

# write_queue STATE_DIR NOW_EPOCH SPECS_JSON — atomically write the queue.
# Consumers walk from the head, so this order IS the scheduling policy: PRs
# with a pending /<prefix>-review or /<prefix>-update-review (a non-empty
# trigger_user) first, since a person is waiting on them; then oldest-waiting
# first on `since` (ISO 8601, lexically sortable), never recency or repo name
# (#247, #253).
write_queue() {
    local f tmp; f=$(queue_path "$1")
    tmp=$(mktemp "${TMPDIR:-/tmp}/queue.XXXXXX")
    if jq -n --argjson now "$2" --argjson specs "$3" \
            '{refreshed_at:$now, specs:($specs | sort_by((.trigger_user // "") == "", .since))}' > "$tmp"; then
        mv -f "$tmp" "$f"
    else
        rm -f "$tmp"; return 1
    fi
}

# read_queue_specs STATE_DIR — print the specs array ([] if missing/unreadable).
read_queue_specs() {
    local f; f=$(queue_path "$1")
    [ -f "$f" ] || { echo "[]"; return 0; }
    jq -c '.specs // []' "$f" 2>/dev/null || echo "[]"
}

# acquire_enumerator_lock STATE_DIR — non-blocking flock electing the single
# refresher this window. Exit 0 if won (ENUM_LOCK_FD held until
# release_enumerator_lock or process exit), 1 if another container holds it.
acquire_enumerator_lock() {
    local d="$1/locks"; mkdir -p "$d"
    exec {ENUM_LOCK_FD}> "$d/__enumerator"
    # Close the FD on contention (mirror of acquire_pr_lock) so the helper has
    # one symmetric contract. review.sh acquires this at most once per process,
    # so a leaked FD would be reclaimed at exit either way — but the symmetry
    # keeps a future loop caller from reintroducing the per-iteration FD leak.
    flock -n "$ENUM_LOCK_FD" || { exec {ENUM_LOCK_FD}>&-; unset ENUM_LOCK_FD; return 1; }
}

release_enumerator_lock() {
    [ -n "${ENUM_LOCK_FD:-}" ] || return 0
    exec {ENUM_LOCK_FD}>&-
    unset ENUM_LOCK_FD
}
