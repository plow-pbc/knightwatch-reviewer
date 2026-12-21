#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
export KWR_GITHUB_APP_SLUG=renamed-knightwatch
export KWR_GITHUB_APP_OWNER=fixture-org
if [ "${KWR_FAKE_GITHUB_APP_READY:-0}" != 1 ]; then
    exec "$ROOT/lib/tests/with-fake-github-app.sh" "$0"
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cat >"$TMP/gh" <<'SH'
#!/usr/bin/env bash
printf '%s\t%s\n' "${GH_TOKEN:-}" "$*" >>"$GH_LOG"
SH
chmod +x "$TMP/gh"
export PATH="$TMP:$PATH" GH_LOG="$TMP/gh.log" GH_TOKEN=operator-token
: > "$KWR_GITHUB_APP_API_LOG"

. "$ROOT/lib/github-app.sh"

KWR_GITHUB_APP=0
unset BOT_USER OPERATOR_USER
resolve_github_identity
[ "$BOT_USER" = srosro ]
[ "$OPERATOR_USER" = srosro ]
printf '%s\n' "${REVIEW_AUTHORS[@]}" | grep -qx 'renamed-knightwatch\[bot\]'
github_post fixture-org/plow api repos/fixture-org/plow/statuses/abc --method POST
grep -q $'^operator-token\tapi repos/fixture-org/plow/statuses/abc --method POST$' "$GH_LOG"

KWR_GITHUB_APP=1
unset BOT_USER OPERATOR_USER
resolve_github_identity
[ "$BOT_USER" = 'renamed-knightwatch[bot]' ]
[ "$OPERATOR_USER" = srosro ]
github_post fixture-org/plow api repos/fixture-org/plow/issues/7/comments --method POST -f body=verdict
github_post srosro/private-repo api repos/srosro/private-repo/statuses/abc --method POST

grep -q '^GET /repos/fixture-org/plow/installation$' "$KWR_GITHUB_APP_API_LOG"
grep -q '^POST /app/installations/1234/access_tokens ' "$KWR_GITHUB_APP_API_LOG"
grep -q '"repositories": \["plow"\]' "$KWR_GITHUB_APP_API_LOG"
grep -q '"issues": "write"' "$KWR_GITHUB_APP_API_LOG"
grep -q '"statuses": "write"' "$KWR_GITHUB_APP_API_LOG"
! grep -q '"contents"' "$KWR_GITHUB_APP_API_LOG"
! grep -q '"pull_requests"' "$KWR_GITHUB_APP_API_LOG"
grep -q $'^fake-installation-token\tapi repos/fixture-org/plow/issues/7/comments --method POST -f body=verdict$' "$GH_LOG"
grep -q $'^operator-token\tapi repos/srosro/private-repo/statuses/abc --method POST$' "$GH_LOG"
if grep -q '^operator-token.*body=verdict' "$GH_LOG"; then
    echo "FAIL: App-owner verdict used the operator token" >&2
    exit 1
fi
grep -qF 'github_post "$REPO" api "repos/$REPO/issues/$PR_NUM/comments" --method POST -f body="$COMMENT_BODY"' "$ROOT/lib/review-one-pr.sh"
! grep -qF 'github_post "$REPO" pr comment' "$ROOT/lib/review-one-pr.sh"

echo "PASS: GitHub App owner scope + off/on identity + least-privilege posting token"
