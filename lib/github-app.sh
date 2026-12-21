#!/usr/bin/env bash
# Identity and posting-auth seam. Reads, clones, enumeration, triggers, and
# formal approvals continue to use the ambient GH_TOKEN.

_GITHUB_APP_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
. "$_GITHUB_APP_LIB_DIR/gh-retry.sh"

resolve_github_identity() {
    GITHUB_APP_BOT_USER="${KWR_GITHUB_APP_SLUG:-plow-knightwatch}[bot]"
    OPERATOR_USER="${OPERATOR_USER:-srosro}"
    if [ "${KWR_GITHUB_APP:-0}" = 1 ]; then
        BOT_USER="$GITHUB_APP_BOT_USER"
    else
        BOT_USER="${BOT_USER:-$OPERATOR_USER}"
    fi
    mapfile -t REVIEW_AUTHORS < <(printf '%s\n' "$BOT_USER" "$OPERATOR_USER" "$GITHUB_APP_BOT_USER" | sort -fu)
    REVIEW_AUTHORS_JSON=$(printf '%s\n' "${REVIEW_AUTHORS[@]}" | jq -R . | jq -s .)
}

github_post() {
    local repo="$1" token owner="${1%%/*}" app_owner="${KWR_GITHUB_APP_OWNER:-plow-pbc}"
    shift
    if [ "${KWR_GITHUB_APP:-0}" != 1 ] || [ "${owner,,}" != "${app_owner,,}" ]; then
        gh "$@"
        return
    fi
    token=$(python3 "$_GITHUB_APP_LIB_DIR/github-app-token.py" "$repo") || {
        printf 'github_post: could not mint installation token for %s\n' "$repo" >&2
        return 1
    }
    GH_TOKEN="$token" gh "$@"
}
