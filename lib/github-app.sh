#!/usr/bin/env bash
# Identity and posting-auth seam. Reads, clones, enumeration, triggers, and
# formal approvals continue to use the ambient GH_TOKEN.

_GITHUB_APP_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
. "$_GITHUB_APP_LIB_DIR/gh-retry.sh"
GITHUB_APP_BOT_USER="${KWR_GITHUB_APP_SLUG:-plow-knightwatch}[bot]"

resolve_github_identity() {
    if [ "${KWR_GITHUB_APP:-0}" = 1 ]; then
        OPERATOR_USER="${OPERATOR_USER:-srosro}"
        BOT_USER="$GITHUB_APP_BOT_USER"
    else
        BOT_USER="${BOT_USER:-srosro}"
        OPERATOR_USER="${OPERATOR_USER:-$BOT_USER}"
    fi
}

github_post() {
    local repo="$1" token
    shift
    if [ "${KWR_GITHUB_APP:-0}" != 1 ]; then
        gh "$@"
        return
    fi
    token=$(python3 "$_GITHUB_APP_LIB_DIR/github-app-token.py" "$repo") || {
        printf 'github_post: could not mint installation token for %s\n' "$repo" >&2
        return 1
    }
    GH_TOKEN="$token" gh "$@"
}
