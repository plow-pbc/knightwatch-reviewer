#!/bin/bash
# Discover GitHub repos in $ORGS, materialize missing convention-path
# checkouts, and rewrite $STATE_DIR/repos.conf.auto with the resulting
# auto-discovered REPOS set. Hourly via pr-reviewer-org-sync.timer.
#
# $KWR_CLONE_ROOT is the single source of truth for the auto-clone
# path convention, defined in lib/tracked-repos.sh and inherited
# here via the loader source below. Default is $HOME/services/kwr-repos.
#
# Auto-managed clones deliberately live under $HOME/services/ rather
# than $HOME/Hacking/ — the latter is the operator's dev workspace
# (parallel sibling checkouts per CLAUDE.md), and co-mingling
# auto-clones there caused silent collisions when a tracked repo
# transferred orgs and the operator's dev clone's origin URL no
# longer matched the canonical form for the new owner.
#
# Split-file manifest:
#   repos.conf       — operator-owned. We only READ. (manual REPOS + ORGS)
#   repos.conf.auto  — tool-owned. We only WRITE. (auto REPOS / KID_PATHS)
#
# Sourced by lib/tracked-repos.sh AFTER repos.conf so manual entries
# win on collision. SOURCE_PATHS is intentionally NOT auto-generated —
# the cross-repo grep surface stays an explicit operator opt-in.

set -euo pipefail

STATE_DIR="${STATE_DIR:-$HOME/.pr-reviewer}"
LOG_FILE="${LOG_FILE:-$STATE_DIR/org-sync.log}"
# Lock under $STATE_DIR, not /tmp: systemd's PrivateTmp=yes would
# otherwise split the timer run's lock from an operator shell run's.
LOCK="${LOCK:-$STATE_DIR/org-sync.lock}"
REVIEWER_LIB_DIR="${REVIEWER_LIB_DIR:-$STATE_DIR/lib}"
AUTO_CONF="${AUTO_CONF:-$STATE_DIR/repos.conf.auto}"
CONFIG_ENV_FILE="${CONFIG_ENV_FILE:-$STATE_DIR/config.env}"

# gh_retry + the fleet pause: org-sync is a timer entrypoint spending the same
# shared PAT, so its listings/clones must stamp the pause and honor it. It also
# brings in state-io's log(), which this script now uses directly — the override
# that used to sit here was a strictly-lossy shadow (same "[timestamp] $*" to the
# same file, minus the tee), so every line org-sync emitted was invisible in
# `journalctl -u pr-reviewer-org-sync` despite the unit being
# StandardOutput=journal. Naming the sink LOG_FILE is what lets state-io's own
# log() write it.
. "$REVIEWER_LIB_DIR/gh-retry.sh"
mkdir -p "$STATE_DIR"

# Acquire the sync lock BEFORE pulling kwr-config: the cache clone/pull and the
# repo discovery below must share ONE critical section, or two overlapping ticks
# would mutate the same kwr-config checkout and race the auto-file rewrite.
command -v flock >/dev/null 2>&1 || { log "FATAL: flock not on PATH (util-linux)"; exit 1; }
exec 9>"$LOCK"
if ! flock -n 9; then
    log "sync already running (lock $LOCK held) — skipping"
    exit 0
fi

# Pull the operator's kwr-config repo (when wired) so tracked-repos.sh's overlay
# below reads a fresh config.json. config.env carries KWR_CONFIG_REPO; source it
# explicitly here (tracked-repos.sh sources it again, harmlessly). Errexit-safe
# if/then/fi — a bare `[ -f X ] && . X` would exit under `set -e` when X is absent.
if [ -f "$CONFIG_ENV_FILE" ]; then . "$CONFIG_ENV_FILE"; fi
. "$REVIEWER_LIB_DIR/conventions.sh"
if [ -n "${KWR_CONFIG_REPO:-}" ]; then
    # ff-only sync keeps the last-good cache on a transient pull failure.
    if sync_kwr_config >>"$LOG_FILE" 2>&1; then
        log "synced kwr-config"
    else
        log "WARN: kwr-config sync failed — using last-good cache (if any)"
    fi
    # Active-but-broken config must FAIL LOUD before the ORGS-empty prune below
    # can erase a valid repos.conf.auto. kwr_config_valid (lib/conventions.sh) is
    # the shared "is the config usable" predicate — same definition the worker
    # resolver uses, so "broken" can't drift between the two.
    if ! kwr_config_valid; then
        log "FATAL: KWR_CONFIG_REPO set but ${KWR_CONFIG_DIR}/config.json missing/malformed (or jq absent) — refusing to proceed (would erase auto coverage)"
        exit 1
    fi
fi

. "$REVIEWER_LIB_DIR/tracked-repos.sh"

# ORGS empty: truncate any prior auto file so disabling discovery actually
# drops auto coverage on the next tick. Manual convention-path repos still
# continue below to checkout materialization.
if [ "${#ORGS[@]}" -eq 0 ]; then
    if [ -f "$AUTO_CONF" ]; then
        log "ORGS empty — removing stale $AUTO_CONF"
        rm -f "$AUTO_CONF"
    else
        log "ORGS empty + no auto file — nothing to do"
    fi
fi

if [ "${#ORGS[@]}" -gt 0 ]; then
    command -v gh >/dev/null 2>&1 || { log "FATAL: gh not on PATH"; exit 1; }
fi

# Manual set: source repos.conf alone (without the auto file). Auto
# entries from a prior tick must not count as manual or they'd never
# prune. `set -e` in the sub-shell propagates a syntax error in
# repos.conf as a non-zero exit; parent's `if !` aborts before any write.
if ! MANUAL_LIST=$(
    set -e
    declare -a REPOS=()
    declare -A KID_PATHS=()
    declare -A SOURCE_PATHS=()
    declare -a ORGS=()
    # shellcheck disable=SC1090
    # REPOS_CONF_FILE, not a second CONF seam: lib/tracked-repos.sh (sourced
    # above, AFTER config.env) is the single owner of this path. Resolving it
    # here would read a stale value whenever config.env sets it — the manual set
    # would come back empty and every manually listed repo would fall into AUTO.
    [ -f "$REPOS_CONF_FILE" ] && . "$REPOS_CONF_FILE"
    printf '%s\n' "${REPOS[@]}"
); then
    log "FATAL: failed to source $REPOS_CONF_FILE — repos.conf may be malformed; aborting before rewrite"
    exit 1
fi
declare -A MANUAL=()
while IFS= read -r r; do [ -n "$r" ] && MANUAL[$r]=1; done <<< "$MANUAL_LIST"

# Per-org listing failures are FATAL — silently treating a failed
# list as "no repos" would erase that org's auto coverage on rewrite.
declare -A DISCOVERED=()
# Honor the pause like the sibling timers — BEFORE the loop, and skip the whole
# tick. A mid-loop break would fall through to the manifest rewrite below with a
# partial DISCOVERED, and this file's own guard two comments up says why that is
# unacceptable: a short list is written out as the org's full coverage, erasing
# the repos that were never listed. Nothing is written on this path.
if gh_pause_active; then
    log "github rate-limited — skipping org sync"
    exit 0
fi

for org in "${ORGS[@]}"; do
    log "discovering org=$org"
    if ! out=$(gh repo list "$org" --source --no-archived --limit 1000 --json name --jq '.[].name' 2>>"$LOG_FILE"); then
        log "FATAL: gh repo list $org failed"
        exit 1
    fi
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        # A security advisory's temporary private fork has no issues API and
        # is deleted when the advisory publishes: nothing to review or learn.
        [[ "$name" =~ -ghsa(-[0-9a-z]{4}){3}$ ]] && continue
        DISCOVERED["$org/$name"]=1
    done <<< "$out"
done

# Sorted for stable rewrites (cmp-based idempotency).
declare -a AUTO=()
for full in "${!DISCOVERED[@]}"; do
    [ -z "${MANUAL[$full]:-}" ] && AUTO+=("$full")
done
if [ "${#AUTO[@]}" -gt 0 ]; then
    mapfile -t AUTO < <(printf '%s\n' "${AUTO[@]}" | sort)
fi

# Manual repos with an operator-owned KID path stay operator-owned. Explicit
# short or owner-qualified paths under the clone root are the two convention
# destinations; reserve those first so auto repos with the same basename route
# around them.
declare -A MANUAL_DEST=()
MANUAL_SYNC=()
while IFS= read -r full; do
    [ -n "$full" ] || continue
    path="${KID_PATHS[$full]:-}"
    case "$path" in
        "$KWR_CLONE_ROOT/${full#*/}"|"$KWR_CLONE_ROOT/$full")
            MANUAL_DEST[$full]="$path"
            MANUAL_SYNC+=("$full")
            ;;
    esac
done <<< "$MANUAL_LIST"
if [ "${#MANUAL_SYNC[@]}" -gt 0 ]; then
    mapfile -t MANUAL_SYNC < <(printf '%s\n' "${MANUAL_SYNC[@]}" | sort)
fi
SYNC=("${MANUAL_SYNC[@]}" "${AUTO[@]}")

mkdir -p "$KWR_CLONE_ROOT"

# Every condition below is a property of ONE mirror, so it skips that repo
# and keeps sweeping — a single bad mirror must not strand the other 90.
# The refusals themselves are unchanged; only their blast radius is.
#
# A skipped auto repo is not published. A skipped manual repo remains in the
# operator-owned manifest, which this job never rewrites, but the sweep still
# exits non-zero until its checkout is fixed. This manifest feeds host-side kid
# prior-art clones, NOT review coverage (that comes from ORGS — see README.md
# § Review coverage), so dropping an auto repo does not lose review coverage.
NEW_CLONES=0
SKIPPED=0
KEPT=()

skip_repo() {   # $1 = reason
    if [ -n "${MANUAL[$full]:-}" ]; then
        log "WARN: $1 — skipping checkout sync; manual manifest remains configured"
    else
        log "WARN: $1 — skipping this repo (not published)"
    fi
    SKIPPED=$((SKIPPED + 1))
}
for full in "${SYNC[@]}"; do
    dest="${MANUAL_DEST[$full]:-}"
    if [ -z "$dest" ]; then
        dest=$(repo_clone_path "$full" "${REPOS[@]}" "${AUTO[@]}")
        for reserved in "${MANUAL_DEST[@]}"; do
            [ "$dest" = "$reserved" ] && dest="$KWR_CLONE_ROOT/$full"
        done
    fi
    if [ -d "$dest/.git" ]; then
        if ! url=$(git -C "$dest" remote get-url origin 2>/dev/null); then
            skip_repo "$dest has no origin remote configured"
            continue
        fi
        # Exact canonical forms only. A leading `*` would let
        # `git@evilgithub.com:$full.git` pass (substring spoof); and
        # token-bearing https URLs would leak credentials via any log
        # line that echoes $url.
        case "$url" in
            "git@github.com:${full}.git"|"git@github.com:${full}"|"https://github.com/${full}.git"|"https://github.com/${full}") ;;
            *)
                # Usually a transferred/renamed repo whose mirror still holds
                # the pre-transfer URL: `git -C "$dest" remote set-url origin
                # https://github.com/$full.git` after confirming the move.
                skip_repo "$dest origin does not match github.com/$full — refusing to overwrite"
                continue
                ;;
        esac
    elif [ -e "$dest" ]; then
        skip_repo "$dest exists but is not a git checkout — refusing to clobber"
        continue
    else
        if ! command -v gh >/dev/null 2>&1; then
            skip_repo "gh not on PATH; cannot clone $full"
            continue
        fi
        log "cloning $full → $dest"
        if ! gh repo clone "$full" "$dest" >>"$LOG_FILE" 2>&1; then
            # gh can leave $dest with partial .git + origin on failure;
            # next tick's matching-origin branch would treat it as a
            # complete clone and publish an empty checkout. Clean up.
            rm -rf "$dest"
            skip_repo "gh repo clone $full failed (cleaned up partial $dest)"
            continue
        fi
        NEW_CLONES=$((NEW_CLONES + 1))
    fi
    [ -n "${MANUAL[$full]:-}" ] || KEPT+=("$full")
done

if [ "${#ORGS[@]}" -gt 0 ]; then
    TMP_NEW=$(mktemp)
    trap 'rm -f "$TMP_NEW"' EXIT
    {
        echo "# Managed by org-sync.sh — regenerated each sync tick. Do NOT"
        echo "# edit; manual entries belong in repos.conf."
        echo "#"
        echo "# Only REPOS+=(\"...\") is emitted here. KID_PATHS values are"
        echo "# convention-defaulted by lib/tracked-repos.sh from"
        echo "# \$KWR_CLONE_ROOT after sourcing this file, so the manifest"
        echo "# never stores stale path strings. SOURCE_PATHS is intentionally"
        echo "# not emitted either — cross-repo grep stays opt-in."
        for full in "${KEPT[@]}"; do
            echo "REPOS+=(\"$full\")"
        done
    } > "$TMP_NEW"

    if [ -f "$AUTO_CONF" ] && cmp -s "$TMP_NEW" "$AUTO_CONF"; then
        log "no changes (${#KEPT[@]} auto-tracked, ${#MANUAL[@]} manual)"
    else
        mv "$TMP_NEW" "$AUTO_CONF"
        log "rewrote $AUTO_CONF: ${#KEPT[@]} auto-tracked, $NEW_CLONES newly cloned"
    fi
fi

# Exit non-zero AFTER the rewrite: the repos we could sync are already
# published, and systemd still surfaces the skips as a failed unit rather
# than burying them in a log nobody reads.
if [ "$SKIPPED" -gt 0 ]; then
    log "FAILED: $SKIPPED repo(s) skipped this sweep — see the WARN lines above"
    exit 1
fi
