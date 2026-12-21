#!/usr/bin/env bash
# Smoke test for poll-pr-actions.sh (approve path; the re-request check no-ops here).
#
# Stubs `gh` via PATH so neither the network nor real PR infrastructure
# is touched. Captures APPROVE review calls in a stub log so
# scenarios can assert on the EXACT side effects of the approve path.
#
# Covered scenarios:
#   1. No comments → no approve.
#   2. Trusted user posts /srosro-approve as the whole comment → exactly
#      one approve call with the bot marker in the body, seen state set.
#   3. Same comment on a second tick → no second approve (already-seen).
#   4. Bot's own auto-post that mentions /srosro-approve → no approve.
#      Every producer puts the marker on line 1, so first-line anchoring
#      rejects it; there is no body-wide marker filter to rely on.
#   5. Untrusted user posts /srosro-approve → no approve, seen marked
#      so the next tick doesn't re-log it.
#   6. *[bot] commenter (e.g. copilot-swe-agent[bot]) → no approve,
#      seen marked.
#   7-9. APPROVE_BODY_MATRIX — invocation vs. mention, from a trusted
#      user in every row. /srosro-approve must be the comment's first
#      non-blank line: bare/arg/indented/CRLF and framing-after all
#      approve; mid-sentence, framing-BEFORE, a fenced example, and a
#      quote-reply do not. Two regressions are fenced here — the original
#      `grep -qiF '/srosro-approve'` substring match, and the later
#      any-line anchoring that let a collaborator *documenting* the
#      command approve whatever PR the comment sat on.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

TMPDIR=$(mktemp -d -t approve-smoke-XXXXXX)
trap 'rm -rf "$TMPDIR"' EXIT

# Sandbox state dir.
export STATE_DIR="$TMPDIR/state"
export APPROVES_SEEN_FILE="$STATE_DIR/approves-seen.json"
export HEADS_SEEN_FILE="$STATE_DIR/pr-heads-seen.json"
export LOG_FILE="$STATE_DIR/approve.log"
mkdir -p "$STATE_DIR"
export BOT_USER="${BOT_USER:-srosro}"
export BOT_AUTO_POST_MARKER="<!-- knightwatch-reviewer:auto-post -->"

# Sandbox HOME and prepend its bin dir to PATH so the script's command
# resolution (gh, etc.) hits our stubs. Production no longer prepends
# $HOME/.local/bin (writable-PATH attack vector); the smoke handles it
# itself.
export HOME="$TMPDIR/home"
mkdir -p "$HOME/.local/bin"
export PATH="$HOME/.local/bin:$PATH"

# Stubbed gh. Inputs:
#   MOCK_COMMENTS_FILE — JSON array of issue comments
#   MOCK_TRUSTED_USERS — space-separated logins with `write` permission
# Stub log: $TMPDIR/state/gh-actions.log records APPROVE review calls.
STUB_ACTIONS_LOG="$STATE_DIR/gh-actions.log"
export STUB_ACTIONS_LOG

cat > "$HOME/.local/bin/gh" <<'STUB'
#!/bin/bash
# Each enumeration search records the repo: scope it was called with so the
# REPOS-override scenario can assert which repos were actually polled.
# Without that assertion, an override-clobbered run still passes when
# the gh stub returns the same PR for the override repo and a default
# repo (the bug both REPOS-default-then-override paths produced).
if [ "$1" = "api" ] && [ "$2" = "graphql" ]; then
    repo=""
    for a in "$@"; do case "$a" in q=repo:*) repo="${a#q=repo:}"; repo="${repo%% *}" ;; esac; done
    echo "PR_LIST repo=$repo" >> "${STUB_PR_LIST_LOG:-/dev/null}"
    # Gh stub returns a PR only for the smoke's "probe" repo. Tests pin
    # config.env REPOS=("test-org/probe-repo") so an override-honored
    # run polls that repo and gets a PR; an override-clobbered run polls
    # the script's hardcoded default list (cncorp/plow, ...) and gets none.
    # The PR's thread is past the 100-comment window, so the enumeration drops
    # its comments and approve_check reads MOCK_COMMENTS_FILE through the
    # paginated REST helper.
    if [ "$repo" = "test-org/probe-repo" ]; then
        echo "{\"data\":{\"search\":{\"nodes\":[{\"number\":1,\"headRefOid\":\"${MOCK_HEAD:-headsha1}\",\"repository\":{\"nameWithOwner\":\"$repo\"},\"comments\":{\"pageInfo\":{\"hasPreviousPage\":true}}}]}}}"
    else
        echo '{"data":{"search":{"nodes":[]}}}'
    fi
elif [ "$1" = "api" ] && [[ "$2" == */pulls/*/reviews ]]; then
    # MOCK_FAIL_PR_REVIEW=1 simulates gh's exit-1 on transient errors,
    # PR author self-approve rejections, merged-PR rejections, etc.
    # When set, no APPROVE log line is written so count_approves() sees
    # the failure as zero successful approves.
    if [ -n "${MOCK_FAIL_PR_REVIEW:-}" ]; then
        # MOCK_PR_REVIEW_RATE_LIMITED makes the failure a rate limit rather than
        # an ordinary one — the two now have different seen-marking contracts.
        [ -n "${MOCK_PR_REVIEW_RATE_LIMITED:-}" ] \
            && echo "gh: HTTP 403: API rate limit exceeded" >&2
        exit 1
    fi
    # Capture the approve invocation. The script passes:
    #   gh api repos/<repo>/pulls/<pr_num>/reviews --method POST -f event=APPROVE -f body=<body> -f commit_id=<sha>
    path="${2#repos/}"; repo="${path%/pulls/*}"; pr_num="${path#*/pulls/}"; pr_num="${pr_num%/reviews}"
    body=""; sha=""
    for a in "$@"; do
        case "$a" in body=*) body="${a#body=}" ;; commit_id=*) sha="${a#commit_id=}" ;; esac
    done
    # Use a sentinel to keep the body single-line in the log.
    body_oneline=$(printf '%s' "$body" | tr '\n' '|')
    echo "APPROVE repo=$repo pr=$pr_num sha=$sha body=$body_oneline" >> "$STUB_ACTIONS_LOG"
    # MOCK_SIBLING_STAMPS_PAUSE simulates another host timer stamping the SHARED
    # pause file in the window right after this approve succeeded. The pause file
    # is fleet-shared, so global pause state says nothing about THIS call.
    if [ -n "${MOCK_SIBLING_STAMPS_PAUSE:-}" ]; then
        printf '%s\n' "$(( $(date +%s) + 300 ))" > "$STATE_DIR/gh-rate-limited-until"
    fi
    exit 0   # explicit: a trailing `[ … ] && …` would exit 1 whenever the var is
             # unset, turning every ordinary successful approve into a failure
elif [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
    echo "NOTE $*" >> "$STUB_ACTIONS_LOG"
elif [ "$1" = "api" ] && [[ "$2" == */statuses/* ]]; then
    state=""; for a in "$@"; do case "$a" in state=*) state="${a#state=}" ;; esac; done
    echo "STATUS sha=${2##*/} state=$state" >> "$STUB_ACTIONS_LOG"
elif [ "$1" = "api" ]; then
    # MOCK_GH_API_FAIL=1 simulates an API outage on the comments fetch.
    # The script's pipefail-aware `gh api ... | jq` should surface this
    # as a pipeline failure, log it, and skip the PR.
    if [ -n "${MOCK_GH_API_FAIL:-}" ]; then
        echo "API down" >&2
        exit 1
    fi
    paginate=""
    endpoint=""
    for arg in "$@"; do
        case "$arg" in
            --paginate) paginate=1 ;;
            repos/*)    endpoint="$arg" ;;
        esac
    done
    if [[ "$endpoint" == */issues/*/comments* ]]; then
        # When --paginate is set AND a page-2 fixture exists, emit both
        # pages back-to-back (same shape `gh api --paginate` produces).
        # The script's `| jq -s 'add // []'` slurps and merges. A
        # regression to single-page-fetch would only see page 1 and the
        # page-2 scenario in this file would fail.
        if [ -n "$paginate" ] && [ -s "${MOCK_COMMENTS_FILE_PAGE2:-/dev/null}" ]; then
            cat "$MOCK_COMMENTS_FILE"
            cat "$MOCK_COMMENTS_FILE_PAGE2"
        else
            cat "$MOCK_COMMENTS_FILE"
        fi
    elif [[ "$endpoint" == */collaborators/*/permission ]]; then
        # Opt-in: simulate a 403 rate-limit on the permission check → an
        # INDETERMINATE trust result (rc=2). The "HTTP 403" text matters:
        # lib/auth.sh's tri-state keys 404→untrusted vs anything-else→defer off
        # the error string, and gh_api_retry skips retrying a 403 (fast rc-2).
        # Default unset → normal path below.
        if [ -n "${MOCK_PERMISSION_RC:-}" ]; then
            echo "gh: HTTP 403: API rate limit exceeded (simulated)" >&2
            exit "$MOCK_PERMISSION_RC"
        fi
        user="${endpoint##*/collaborators/}"
        user="${user%/permission}"
        for trusted in ${MOCK_TRUSTED_USERS:-}; do
            if [ "$user" = "$trusted" ]; then echo "write"; exit 0; fi
        done
        echo "none"
    else
        echo "{}"
    fi
else
    echo "{}"
fi
STUB
chmod +x "$HOME/.local/bin/gh"

# Sandbox lib dir: real auth.sh + state-io.sh.
export REVIEWER_LIB_DIR="$TMPDIR/lib"
mkdir -p "$REVIEWER_LIB_DIR"
cp "$PROJECT_ROOT/lib/bootstrap.sh"     "$REVIEWER_LIB_DIR/bootstrap.sh"  # sources the core below
cp "$PROJECT_ROOT/lib/auth.sh"          "$REVIEWER_LIB_DIR/auth.sh"
cp "$PROJECT_ROOT/lib/github-app.sh"     "$REVIEWER_LIB_DIR/github-app.sh"
cp "$PROJECT_ROOT/lib/github-app-token.py" "$REVIEWER_LIB_DIR/github-app-token.py"
cp "$PROJECT_ROOT/lib/gh-retry.sh"      "$REVIEWER_LIB_DIR/gh-retry.sh"   # auth.sh sources it
cp "$PROJECT_ROOT/lib/state-io.sh"      "$REVIEWER_LIB_DIR/state-io.sh"   # gh-retry.sh sources it too
cp "$PROJECT_ROOT/lib/tracked-repos.sh" "$REVIEWER_LIB_DIR/tracked-repos.sh"
cp "$PROJECT_ROOT/lib/gh-comments.sh"   "$REVIEWER_LIB_DIR/gh-comments.sh"
cp "$PROJECT_ROOT/lib/pr-enumerate.sh"  "$REVIEWER_LIB_DIR/pr-enumerate.sh"

export MOCK_COMMENTS_FILE="$TMPDIR/comments.json"
export STUB_PR_LIST_LOG="$STATE_DIR/gh-pr-list.log"

# REPOS override: the gh stub returns a PR only for "test-org/probe-repo",
# which is NOT in the script's hardcoded default list. So if the
# override is honored we poll the probe repo and the test sees a PR;
# if the override is clobbered (the bug) we poll the hardcoded list,
# get [] from every repo, and the smoke fails. This is the regression
# coverage that the previous "pin to cncorp/plow" version was missing
# — both override-honored and override-clobbered passed there.
mkdir -p "$STATE_DIR"
cat > "$STATE_DIR/config.env" <<'CONF'
REPOS=("test-org/probe-repo")
CONF

run_approve() {
    : > "$STUB_ACTIONS_LOG"   # reset action log
    # headsha1 has been the head since long before any scenario's comment, so the
    # pushed-after-the-comment gate passes unless a scenario moves MOCK_HEAD.
    [ -s "$HEADS_SEEN_FILE" ] || echo '{"test-org/probe-repo#1":"headsha1 2000-01-01T00:00:00Z"}' > "$HEADS_SEEN_FILE"
    : > "$STUB_PR_LIST_LOG"   # reset pr-list log so override scenario can assert per-run
    : > "$LOG_FILE"           # reset script log
    # The author-trust verdict cache (#233) is stop-state: a warm entry answers
    # WITHOUT probing, so a scenario asserting a probe branch (untrusted, 404,
    # indeterminate) would exercise the cache instead and pass vacuously. Each
    # scenario models an independent tick, so it starts cold — the same reason
    # these smokes already clear the fleet pause file.
    rm -f "$STATE_DIR/trust-cache.json" "$STATE_DIR/trust-cache.json.lock"
    bash "$PROJECT_ROOT/poll-pr-actions.sh" >/dev/null 2>&1 || true
}

count_approves() {
    local n
    n=$(grep -c '^APPROVE ' "$STUB_ACTIONS_LOG" 2>/dev/null) || true
    echo "${n:-0}"
}

NOW_ISO=$(date -u +"%Y-%m-%dT%H:%M:%SZ")
export MOCK_TRUSTED_USERS="$BOT_USER someuser"

# Scenario 1: no comments
echo "  scenario 1: empty comments — no approve..."
echo "[]" > "$MOCK_COMMENTS_FILE"
run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 1: expected 0 approves, got $n"; cat "$LOG_FILE"; exit 1; }

# Scenario 2: trusted user posts /srosro-approve as the whole comment
echo "  scenario 2: trusted /srosro-approve — exactly 1 approve, marker body, seen marked..."
echo '{}' > "$APPROVES_SEEN_FILE"
printf '[{"id":1001,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
run_approve
n=$(count_approves)
[ "$n" -eq 1 ] || { echo "FAIL scenario 2: expected 1 approve, got $n"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
# The approval and the success both bind to the head the tick enumerated.
grep -qx 'STATUS sha=headsha1 state=success' "$STUB_ACTIONS_LOG" && grep -q '^APPROVE .* sha=headsha1 ' "$STUB_ACTIONS_LOG" \
    || { echo "FAIL scenario 2: knightwatch=success not pinned to the head read before the approval"; cat "$STUB_ACTIONS_LOG"; exit 1; }
# Marker must LEAD the body, not merely appear in it. With no body-wide
# containment filter left, first-line anchoring is the whole self-trigger
# defense, so "marker is line 1" is a producer-side contract this asserts
# directly (lib/bootstrap.sh documents it). `tr` maps newlines to `|`, so
# line 1 is everything up to the first `|`.
grep -qF "body=${BOT_AUTO_POST_MARKER}" "$STUB_ACTIONS_LOG" || { echo "FAIL scenario 2: approve body does not LEAD with BOT_AUTO_POST_MARKER — a bot post whose first line is not the marker can self-trigger"; cat "$STUB_ACTIONS_LOG"; exit 1; }
[ -n "$(jq -r '."test-org/probe-repo#1#1001" // empty' "$APPROVES_SEEN_FILE")" ] || { echo "FAIL scenario 2: seen state not marked"; cat "$APPROVES_SEEN_FILE"; exit 1; }

# Scenario 3: same comment on a second tick — already-seen, no approve
echo "  scenario 3: re-running with same comment — no second approve..."
run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 3: expected 0 approves on rerun, got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }

# Scenario 4: bot's own auto-post mentioning /srosro-approve — marker filter
echo "  scenario 4: bot auto-post with marker — no approve (self-trigger filter)..."
echo '{}' > "$APPROVES_SEEN_FILE"
printf '[{"id":1002,"created_at":"%s","user":{"login":"srosro"},"body":"%s\\nApproved on @someuser'"'"'s /srosro-approve request."}]\n' "$NOW_ISO" "$BOT_AUTO_POST_MARKER" > "$MOCK_COMMENTS_FILE"
run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 4: expected 0 approves on bot post, got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }

# Scenario 4b: a REAL approval on a body past the 64KiB pipe buffer.
# is_approve_request feeds the whole body to `jq -Rse`, which slurps it — no
# consumer closes the stream early. This is the one row whose body exceeds the
# pipe buffer (it asserts its own byte count below), so it goes red if
# the extractor is ever rebuilt on a streaming or early-exit shape (`| head -1`,
# a `read`+break across a pipe, a non-slurping jq) under `set -o pipefail`,
# where the producer takes SIGPIPE and 141 reads as "not an approval".
#
# That failure mode is not hypothetical here: it is exactly the traffic this bot
# generates — its own reviews run past 64KiB once multi-byte characters are in
# the body, and a quote-reply carries one back.
#
# Positive, not negative: an approval that must FIRE cannot be made vacuous by a
# filter rejecting the body for some unrelated reason. Size is the test, so the
# byte count is asserted rather than assumed.
echo "  scenario 4b: >64KiB body with the command on line 1 — approve still fires..."
echo '{}' > "$APPROVES_SEEN_FILE"
: > "$STUB_ACTIONS_LOG"
BIG_TAIL=$(printf '> quoted em—dash diff line %.0s' $(seq 1 4000))
printf '[{"id":1008,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve\\n\\n%s"}]\n' \
    "$NOW_ISO" "$BIG_TAIL" > "$MOCK_COMMENTS_FILE"
jq -e . "$MOCK_COMMENTS_FILE" >/dev/null || { echo "FATAL: scenario 4b built invalid JSON"; exit 1; }
body_bytes=$(jq -r '.[0].body' "$MOCK_COMMENTS_FILE" | wc -c)
[ "$body_bytes" -gt 65536 ] || { echo "FATAL: scenario 4b body is only $body_bytes bytes — under the pipe buffer, so it cannot reproduce the bug"; exit 1; }
run_approve
n=$(count_approves)
[ "$n" -eq 1 ] || { echo "FAIL scenario 4b: expected 1 approve on a >64KiB body, got $n — the extractor dropped a real approval on a long body — an early-closing consumer took SIGPIPE and pipefail read 141 as \"no approval\""; cat "$LOG_FILE"; exit 1; }

# Scenario 5: untrusted user — no approve, seen marked
echo "  scenario 5: untrusted /srosro-approve — no approve, seen marked..."
echo '{}' > "$APPROVES_SEEN_FILE"
printf '[{"id":1003,"created_at":"%s","user":{"login":"stranger"},"body":"/srosro-approve please"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
MOCK_TRUSTED_USERS="srosro" run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 5: expected 0 approves from untrusted user, got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }
[ -n "$(jq -r '."test-org/probe-repo#1#1003" // empty' "$APPROVES_SEEN_FILE")" ] || { echo "FAIL scenario 5: untrusted seen state not marked"; cat "$APPROVES_SEEN_FILE"; exit 1; }

# Scenario 6: *[bot] commenter — no approve, seen marked
echo "  scenario 6: *[bot] commenter — no approve, seen marked..."
echo '{}' > "$APPROVES_SEEN_FILE"
printf '[{"id":1004,"created_at":"%s","user":{"login":"copilot-swe-agent[bot]"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 6: expected 0 approves from [bot], got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }
[ -n "$(jq -r '."test-org/probe-repo#1#1004" // empty' "$APPROVES_SEEN_FILE")" ] || { echo "FAIL scenario 6: [bot] seen state not marked"; cat "$APPROVES_SEEN_FILE"; exit 1; }

# Scenarios 7-9: does this comment body INVOKE /srosro-approve, or merely
# mention it? One arrange/act (write body → run_approve → count), so the cases
# are matrix rows rather than cloned scenarios.
#
# The rule is first-non-blank-line. The negative rows are the ones that matter:
# an approval is durable and outward-facing (it can satisfy a required-approval
# branch rule), and every negative row here is a body a *trusted* user plausibly
# writes — trust is not the discriminator, invocation-vs-mention is.
#
# Rows: label|expected approves|JSON-escaped body
APPROVE_BODY_MATRIX=(
    'bare command|1|/srosro-approve'
    'trailing arg|1|/srosro-approve LGTM'
    'leading whitespace|1|   /srosro-approve'
    'leading blank lines|1|\n\n/srosro-approve'
    'CRLF line ending|1|/srosro-approve\r\nlooks good to me'
    # A lone CR as the FINAL byte — the exact body round 7 flagged. \r\n is
    # normalized, a lone \r is not, so the terminator class ([ \\t]|$) rejects it.
    # Measured reach — it approves, i.e. this row goes red, under any of:
    #   terminator class widened to \\s
    #   \r normalization widened to gsub("\r"; "")
    #   a re-derived bash extractor stripping \r as a line SUFFIX (what the
    #     deleted twin actually did) or blanket (what it did before alignment)
    # Paired with the CRLF row above so normalize-\r\n vs preserve-lone-\r
    # reads in one place.
    'lone CR as the final byte is not a terminator|0|/srosro-approve\r'
    'framing AFTER the command|1|/srosro-approve\n\nship it, tests are green'
    'mid-sentence mention|0|do not use /srosro-approve yet, the smoke is still red'
    'framing BEFORE the command|0|LGTM all green\n/srosro-approve'
    'fenced example in a doc comment|0|To approve, post:\n\n```\n/srosro-approve\n```'
    'quoted runbook (GitHub quote-reply)|0|> /srosro-approve\n\nthat is the command you want'
)
mid=1005
for row in "${APPROVE_BODY_MATRIX[@]}"; do
    label="${row%%|*}"; rest="${row#*|}"; want="${rest%%|*}"; body="${rest#*|}"
    echo "  scenario 7-9 [$label]: expect $want approve(s)..."
    echo '{}' > "$APPROVES_SEEN_FILE"
    : > "$STUB_ACTIONS_LOG"
    printf '[{"id":%d,"created_at":"%s","user":{"login":"someuser"},"body":"%s"}]\n' \
        "$mid" "$NOW_ISO" "$body" > "$MOCK_COMMENTS_FILE"
    jq -e . "$MOCK_COMMENTS_FILE" >/dev/null || { echo "FATAL: row [$label] built invalid JSON"; cat "$MOCK_COMMENTS_FILE"; exit 1; }
    run_approve
    n=$(count_approves)
    [ "$n" -eq "$want" ] || { echo "FAIL approve-body row [$label]: expected $want approve(s), got $n"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
    mid=$((mid + 1))
done

# Scenario 10: the approve review fails (PR author self-approve rejected,
# transient API error, etc.) → no successful approve, but the comment IS
# marked seen so the next tick doesn't retry the same request forever.
# Without this, a stuck failure would spam every tick.
echo "  scenario 10: approve review fails — log + mark seen + don't retry on rerun..."
echo '{}' > "$APPROVES_SEEN_FILE"
printf '[{"id":1010,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
MOCK_FAIL_PR_REVIEW=1 run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 10: expected 0 successful approves on failure, got $n"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
[ -n "$(jq -r '."test-org/probe-repo#1#1010" // empty' "$APPROVES_SEEN_FILE")" ] || { echo "FAIL scenario 10: seen state not marked after failure (would retry on every tick)"; cat "$APPROVES_SEEN_FILE"; cat "$LOG_FILE"; exit 1; }
# The trusted approve is still the verdict when GitHub refuses the review itself
# (the bot's own PRs): the head gets knightwatch=success, or a required check
# would stay at the review's failure after the findings were declined.
grep -qx 'STATUS sha=headsha1 state=success' "$STUB_ACTIONS_LOG" || { echo "FAIL scenario 10: no knightwatch=success on the head after a trusted approve"; cat "$STUB_ACTIONS_LOG"; exit 1; }
# Rerun without the fail flag — must NOT retry the previously-failed
# request. (If marking-seen-on-failure regresses, this rerun would now
# succeed and we'd see 1 approve.)
run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 10: rerun retried after failure; expected 0 approves, got $n (mark-seen-on-failure regression)"; cat "$STUB_ACTIONS_LOG"; exit 1; }

# Scenario 10d: a commit pushed after the /approve comment must get neither the
# approval nor knightwatch=success — whether the tick runs right after the push
# or after a rate-limited attempt deferred the request. The skipped request is
# marked seen with a re-post note, so the human re-approves the new head.
# The same-second row: a head first seen in the comment's own second may have
# been pushed just after it, so it is not approved either.
for row in plain rate-limited same-second; do
    echo "  scenario 10d: push after /approve ($row) — not approved, re-post note..."
    echo '{}' > "$APPROVES_SEEN_FILE"; rm -f "$HEADS_SEEN_FILE" "$STATE_DIR/gh-rate-limited-until"
    printf '[{"id":1012,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
    if [ "$row" = rate-limited ]; then
        MOCK_FAIL_PR_REVIEW=1 MOCK_PR_REVIEW_RATE_LIMITED=1 run_approve
        rm -f "$STATE_DIR/gh-rate-limited-until"
    fi
    pushed=headPUSHED
    if [ "$row" = same-second ]; then
        echo "{\"test-org/probe-repo#1\":\"$pushed $NOW_ISO\"}" > "$HEADS_SEEN_FILE"
    else
        sleep 1   # the push lands strictly after the comment
    fi
    MOCK_HEAD=$pushed run_approve
    n=$(count_approves)
    [ "$n" -eq 0 ] || { echo "FAIL scenario 10d ($row): the pushed head inherited the approval"; cat "$STUB_ACTIONS_LOG"; exit 1; }
    ! grep -q 'STATUS sha=headPUSHED' "$STUB_ACTIONS_LOG" || { echo "FAIL scenario 10d ($row): the pushed head got knightwatch status"; cat "$STUB_ACTIONS_LOG"; exit 1; }
    grep -q 'Re-post /srosro-approve' "$STUB_ACTIONS_LOG" || { echo "FAIL scenario 10d ($row): no re-post note"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
    [ -n "$(jq -r '."test-org/probe-repo#1#1012" // empty' "$APPROVES_SEEN_FILE")" ] || { echo "FAIL scenario 10d ($row): skipped request not marked seen (note repeats every tick)"; exit 1; }
done
rm -f "$HEADS_SEEN_FILE"

# Scenario 11: REPOS override observability.
# Asserts that the run actually polled config.env's REPOS=(test-org/probe-repo)
# and NOT the script's hardcoded default list. This is the explicit
# regression test for the order-of-operations bug where REPOS=(cncorp/plow ...)
# was set after sourcing config.env and silently clobbered the override.
# Every other scenario depends on this implicitly (the gh stub returns a
# PR only for test-org/probe-repo), so a regression turns those red too —
# but this dedicated scenario produces a clear "REPOS override clobbered"
# diagnostic before the broader cascade.
# --- Scenario 10b: a RATE-LIMITED approve must NOT be marked seen -------------
# Scenario 10's contract — mark seen even on failure, so we don't retry forever —
# is right for real outcomes. A rate limit is not an outcome: the request never
# reached GitHub, so marking it seen silently drops a trusted human's /approve
# and makes them re-post because WE were throttled. Assert it stays eligible and
# actually goes through once the window clears.
echo "  scenario 10b: rate-limited approve — left unseen, submitted after the pause..."
echo '{}' > "$APPROVES_SEEN_FILE"
rm -f "$STATE_DIR/gh-rate-limited-until"
printf '[{"id":1011,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
MOCK_FAIL_PR_REVIEW=1 MOCK_PR_REVIEW_RATE_LIMITED=1 run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 10b: expected 0 approves while rate-limited, got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }
[ -z "$(jq -r '."test-org/probe-repo#1#1011" // empty' "$APPROVES_SEEN_FILE")" ] \
    || { echo "FAIL scenario 10b: rate-limited approve marked seen — a trusted human's /approve is silently dropped"; cat "$APPROVES_SEEN_FILE"; cat "$LOG_FILE"; exit 1; }
# Clear the window; the next healthy tick must submit it (proving it wasn't lost).
rm -f "$STATE_DIR/gh-rate-limited-until"
run_approve
n=$(count_approves)
[ "$n" -eq 1 ] || { echo "FAIL scenario 10b: expected the deferred approve to submit after the pause, got $n"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
rm -f "$STATE_DIR/gh-rate-limited-until"

# Scenario 10c: a SUCCESSFUL approve stays marked seen even when a sibling timer
# stamps the shared pause immediately afterwards. This is the half 10b cannot
# see — there the failure and the pause coincide, so a pause-ONLY gate passes it.
# Here the approve succeeded, so keying on global pause state would leave the key
# unseen and the next tick would post a SECOND approve plus a duplicate public
# comment: irreversible and user-visible.
echo "  scenario 10c: successful approve + sibling stamps the pause → still marked seen..."
echo '{}' > "$APPROVES_SEEN_FILE"
rm -f "$STATE_DIR/gh-rate-limited-until"
printf '[{"id":1012,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
MOCK_TRUSTED_USERS="someuser" MOCK_SIBLING_STAMPS_PAUSE=1 run_approve
n=$(count_approves)
[ "$n" -eq 1 ] || { echo "FAIL scenario 10c: expected 1 approve, got $n"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
[ -n "$(jq -r '."test-org/probe-repo#1#1012" // empty' "$APPROVES_SEEN_FILE")" ] \
    || { echo "FAIL scenario 10c: a SUCCESSFUL approve was left unseen because a sibling stamped the pause — next tick would post a duplicate approve"; cat "$APPROVES_SEEN_FILE"; cat "$LOG_FILE"; exit 1; }
rm -f "$STATE_DIR/gh-rate-limited-until"
MOCK_TRUSTED_USERS="someuser" run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 10c: rerun produced a DUPLICATE approve ($n this tick) — the successful approve was not retained as seen"; cat "$STUB_ACTIONS_LOG"; exit 1; }
rm -f "$STATE_DIR/gh-rate-limited-until"

echo "  scenario 11: REPOS override is observed (not clobbered by hardcoded default)..."
echo '{}' > "$APPROVES_SEEN_FILE"
echo "[]" > "$MOCK_COMMENTS_FILE"
run_approve
grep -q "PR_LIST repo=test-org/probe-repo" "$STUB_PR_LIST_LOG" || { echo "FAIL scenario 11: REPOS override not honored (expected to poll test-org/probe-repo)"; cat "$STUB_PR_LIST_LOG"; exit 1; }
if grep -q "PR_LIST repo=cncorp/plow" "$STUB_PR_LIST_LOG"; then
    echo "FAIL scenario 11 (REPOS-override regression): script polled hardcoded cncorp/plow — config.env override was clobbered"
    cat "$STUB_PR_LIST_LOG"
    exit 1
fi

# Scenario 12: pagination — a trusted /srosro-approve lives on page 2
# of the issue-comments response. With `gh api --paginate ... |
# jq -s 'add // []'`, the script sees both pages and the approve fires.
# With single-page-fetch, the request is invisible and no approve is
# logged — scenario 12 fails on that regression.
echo "  scenario 12: trusted /srosro-approve on page 2 — pagination merges both pages..."
echo '{}' > "$APPROVES_SEEN_FILE"
echo '[]' > "$MOCK_COMMENTS_FILE"
export MOCK_COMMENTS_FILE_PAGE2="$TMPDIR/comments-page2.json"
printf '[{"id":1012,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE_PAGE2"
run_approve
n=$(count_approves)
[ "$n" -eq 1 ] || { echo "FAIL scenario 12 (single-page-fetch regression): expected 1 approve from page 2, got $n"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }
unset MOCK_COMMENTS_FILE_PAGE2
rm -f "$TMPDIR/comments-page2.json"

# Scenario 13: gh api comments fetch fails — pipefail surfaces it, the
# script logs the boundary error and skips the PR. Without pipefail or
# the fail-loud log, the failed fetch would silently produce [] from jq
# and the run would look successful.
echo "  scenario 13: gh api comments fetch fails — log + skip (pipefail wins)..."
echo '{}' > "$APPROVES_SEEN_FILE"
echo '[]' > "$MOCK_COMMENTS_FILE"
MOCK_GH_API_FAIL=1 run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 13: expected 0 approves on api failure, got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }
grep -q "comments fetch failed — skipping approve check this tick" "$LOG_FILE" || { echo "FAIL scenario 13: expected fail-loud log line on gh api failure"; cat "$LOG_FILE"; exit 1; }

# Scenario 14: indeterminate trust check (403 on the permission lookup) must NOT
# silently drop a trusted approve. A trusted collaborator's approve made while the
# account is rate-limited is deferred: 0 approves this tick, comment left UNSEEN
# (contrast scenario 5's drive-by untrusted, which IS marked seen) so the next
# healthy tick retries it. Regression for the permanent-drop bug.
echo "  scenario 14: indeterminate trust (403) — left unseen + retried next tick (no silent drop)..."
echo '{}' > "$APPROVES_SEEN_FILE"
printf '[{"id":1014,"created_at":"%s","user":{"login":"someuser"},"body":"/srosro-approve"}]\n' "$NOW_ISO" > "$MOCK_COMMENTS_FILE"
MOCK_TRUSTED_USERS="someuser" MOCK_PERMISSION_RC=1 run_approve
n=$(count_approves)
[ "$n" -eq 0 ] || { echo "FAIL scenario 14: expected 0 approves under indeterminate trust, got $n"; cat "$STUB_ACTIONS_LOG"; exit 1; }
grep -q "permission check failed (API error)" "$LOG_FILE" || { echo "FAIL scenario 14: expected permission-fetch-failure log line"; cat "$LOG_FILE"; exit 1; }
[ -z "$(jq -r '."test-org/probe-repo#1#1014" // empty' "$APPROVES_SEEN_FILE")" ] || { echo "FAIL scenario 14: deferred approve marked seen (permanently dropped) — must retry next tick"; cat "$APPROVES_SEEN_FILE"; exit 1; }
# Recovery: a LATER tick with the API healthy approves it — proves it was not
# dropped. The stub's 403 above is worded as a rate limit, so it now also stamps
# the fleet-wide pause; clearing it is what makes the next tick "later" rather
# than "immediately after", which is exactly when a real recovery tick runs. The
# invariant under test is unchanged: deferred, never permanently dropped.
rm -f "$STATE_DIR/gh-rate-limited-until"
MOCK_TRUSTED_USERS="someuser" run_approve
n=$(count_approves)
[ "$n" -eq 1 ] || { echo "FAIL scenario 14: expected 1 approve on recovery tick, got $n (dropped after transient failure)"; cat "$STUB_ACTIONS_LOG"; cat "$LOG_FILE"; exit 1; }

echo "  PASS (16 scenarios + ${#APPROVE_BODY_MATRIX[@]} body rows: empty, trusted-approve, already-seen, bot-self-marker, large-body-approve-fires, untrusted-skip, [bot]-skip, invocation-vs-mention matrix (first-non-blank-line), gh-failure-marked-seen, push-after-approve-not-inherited[3 rows: plain/rate-limited/same-second], rate-limited-approve-deferred, successful-approve-retained-across-sibling-pause, REPOS-override-observed, page-2-paginated, gh-api-failure-fail-loud, indeterminate-trust-deferred-then-retried)"
