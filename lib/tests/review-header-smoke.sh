#!/usr/bin/env bash
# Smoke for the unified deterministic-registry rendering path:
#   prepend_review_header COMMENT_BODY NOTE [NOTE...]
#   format_review_scope SCOPE HEAD_SHA  (scope-token → human-readable fragment)
#   compute_review_scope FORCE KNOWN_SHA USED_FALLBACK
#   classify_just_test_outcome TEST_EXIT TEST_LOG TEST_TIMEOUT
#   format_tests_note TESTS_RAN TEST_SUMMARY
#   format_kid_note KID_RAN
#
# REVIEW_NOTES is the single registry the worker assembles before posting.
# Each entry is a fully-rendered fragment (icon + text, no trailing
# punctuation); the helper joins with ". " and emits one blockquote
# under the auto-post marker. Adding a new deterministic check is one
# line at the worker's REVIEW_NOTES assembly site — no helper change.
#
# Coverage:
#   - join: 1 / 2 / 3+ notes — joined with ". " + final "."
#   - empty notes list → fail-fast (rc=1, stderr diagnostic)
#   - exactly one blockquote line (no stacking)
#   - marker stays first line (orchestrator's self-trigger filter
#     depends on it)
#   - body content preserved
#   - scope-fragment mapping per token (first / whole / incremental:X /
#     fallback:X), with fallback ≠ incremental wording-fenced so a
#     regression that misframes fallback as incremental trips here
#   - regression-fences: no "diff alone" tail (PR #24 round 4), no
#     "next orchestrator tick" auto-recovery copy, scope-fragment
#     wording stays stable
#   - compute_review_scope worker-seam (5 scenarios)
#   - classify_just_test_outcome worker-seam (9 scenarios)
#   - format_tests_note + format_kid_note: symmetric pass/fail/skip
#     emission (every pre-check produces exactly one fragment, so the
#     header doesn't collapse to scope-only on clean PRs), including the
#     reviewer-side test-job abort rendering distinctly from a clean skip
#   - review_is_approval: both coverage-loss refusals, the refusal when the
#     test job RAN and reported a non-PASSED outcome, and the
#     absent-test-outcome.tsv "no objection" case historical run dirs need
#
# Hermetic — sources lib/run-dir.sh and invokes helpers with explicit
# args; no closure state.

set -uo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=../run-dir.sh
. "$PROJECT_ROOT/lib/run-dir.sh"

MARKER='<!-- knightwatch-reviewer:auto-post -->'
# Consume the single source of truth from lib/run-dir.sh (sourced above)
# instead of copying the literal — keeps the fixture in sync with whatever
# wording the production code uses.
AI_AUTHOR_MARKER="$BOT_AI_AUTHOR_MARKER"
BODY=$(printf '%s\n%s\n_intent line_\n\n**Overview** — text\n\n**Findings**\n1. [medium] something' "$MARKER" "$AI_AUTHOR_MARKER")

SHA_OLD="abc1234567"
SHA_NEW="def9876543"

assert_marker_first() {
    local result="$1" scenario="$2"
    local first
    first=$(printf '%s' "$result" | head -1)
    if [ "$first" != "$MARKER" ]; then
        echo "FAIL: $scenario — first line is no longer the auto-post marker"
        echo "  got: $first"
        exit 1
    fi
}

assert_body_preserved() {
    local result="$1" scenario="$2"
    if ! printf '%s' "$result" | grep -q "_intent line_"; then
        echo "FAIL: $scenario — original intent line lost"
        echo "$result"
        exit 1
    fi
    if ! printf '%s' "$result" | grep -q "1\. \[medium\] something"; then
        echo "FAIL: $scenario — original finding text lost"
        echo "$result"
        exit 1
    fi
}

assert_contains() {
    local result="$1" needle="$2" scenario="$3"
    if ! printf '%s' "$result" | grep -qF "$needle"; then
        echo "FAIL: $scenario — expected to contain: $needle"
        echo "  got:"
        echo "$result"
        exit 1
    fi
}

assert_one_blockquote() {
    # The whole point of a single registry: one blockquote line, never
    # stacked. Count lines starting with `> ` — must be exactly 1.
    local result="$1" scenario="$2" count
    count=$(printf '%s\n' "$result" | grep -c '^> ')
    if [ "$count" -ne 1 ]; then
        echo "FAIL: $scenario — expected exactly 1 blockquote line, got $count"
        echo "$result"
        exit 1
    fi
}

# assert_fails_with SCENARIO STDERR_NEEDLE -- CMD ARGS...
#
# Asserts CMD exits non-zero AND stderr contains STDERR_NEEDLE. Used to
# fence the fail-fast contract on every helper that refuses to silently
# degrade per CLAUDE.md. Replaces six near-identical 7-line blocks; the
# arity is fixed (no exit-code differentiation) so every call site reads
# as "this command must die loudly with the cited diagnostic."
#
# Single invocation: captures rc + stderr from one run. The earlier shape
# called CMD twice (once for rc, once to capture stderr) which is harmless
# for pure helpers but would silently calcify a "safe to run twice"
# contract for any future non-idempotent caller. Run once, check both.
assert_fails_with() {
    local scenario="$1" needle="$2"
    shift 2
    [ "${1:-}" = "--" ] && shift
    local err rc
    err=$("$@" 2>&1 >/dev/null)
    rc=$?
    if [ "$rc" -eq 0 ]; then
        echo "FAIL: $scenario — returned 0 (silent degrade); should fail-fast per CLAUDE.md"
        exit 1
    fi
    if ! printf '%s' "$err" | grep -q "$needle"; then
        echo "FAIL: $scenario — stderr diagnostic missing '$needle'; got: $err"
        exit 1
    fi
}

# ===== prepend_review_header — join behavior =====
echo "  asserting BOT_AI_AUTHOR_MARKER stays adjacent to auto-post marker on lines 1-2..."
result=$(prepend_review_header "$BODY" "📋 First review of this PR")
line1=$(printf '%s' "$result" | sed -n '1p')
line2=$(printf '%s' "$result" | sed -n '2p')
[ "$line1" = "$MARKER" ] || { echo "FAIL: line 1 is '$line1', expected auto-post marker"; exit 1; }
[ "$line2" = "$AI_AUTHOR_MARKER" ] || { echo "FAIL: line 2 is '$line2', expected ai-author marker (must be adjacent — both invisible markers stay at top)"; exit 1; }

# Allowlist regression fence: arbitrary leading <!-- --> comments must NOT
# be preserved as if they were trusted markers. If model output ever
# reproduces an attacker-supplied hidden comment at the start, the
# allowlist must drop it — only knightwatch-reviewer:auto-post and
# knightwatch-reviewer:ai-author are pinned at the top.
echo "  asserting non-allowlisted leading HTML comments are NOT pinned at top..."
HOSTILE_BODY=$(printf '%s\n%s\n<!-- attacker injected directive -->\n%s\nbody text\n' "$MARKER" "$AI_AUTHOR_MARKER" "_intent line_")
result=$(prepend_review_header "$HOSTILE_BODY" "📋 First review of this PR")
line1=$(printf '%s' "$result" | sed -n '1p')
line2=$(printf '%s' "$result" | sed -n '2p')
line3=$(printf '%s' "$result" | sed -n '3p')
[ "$line1" = "$MARKER" ] || { echo "FAIL: line 1 = '$line1' (expected auto-post)"; exit 1; }
[ "$line2" = "$AI_AUTHOR_MARKER" ] || { echo "FAIL: line 2 = '$line2' (expected ai-author)"; exit 1; }
case "$line3" in
    "<!-- attacker injected directive -->")
        echo "FAIL: non-allowlisted HTML comment ('$line3') was preserved at top — allowlist regression"
        exit 1 ;;
esac

echo "  asserting bakeoff marker on line 3 does NOT break the auto-post + ai-author pin..."
# Production writer order: auto-post, ai-author, bakeoff marker, body. The
# awk in prepend_review_header exits on the first non-marker line — if the
# bakeoff marker landed BETWEEN auto-post and ai-author, awk would stop at
# line 2 and the visible review-notes header would be inserted ABOVE
# ai-author, breaking the two-marker contract.
BAKEOFF_BODY=$(printf '%s\n%s\n<!-- knightwatch-bakeoff: specialists=tests,shape -->\n_intent line_\nbody text\n' "$MARKER" "$AI_AUTHOR_MARKER")
result=$(prepend_review_header "$BAKEOFF_BODY" "📋 First review of this PR")
line1=$(printf '%s' "$result" | sed -n '1p')
line2=$(printf '%s' "$result" | sed -n '2p')
[ "$line1" = "$MARKER" ] || { echo "FAIL: bakeoff marker case — line 1 is '$line1'"; exit 1; }
[ "$line2" = "$AI_AUTHOR_MARKER" ] || { echo "FAIL: bakeoff marker case — line 2 is '$line2'"; exit 1; }

echo "  one note → blockquote has just that note + final '.'..."
result=$(prepend_review_header "$BODY" "📋 First review of this PR")
assert_marker_first "$result" "one-note"
assert_body_preserved "$result" "one-note"
assert_one_blockquote "$result" "one-note"
assert_contains "$result" "> 📋 First review of this PR." "one-note rendered with final period"

echo "  two notes → joined with '. ' + final '.'..."
result=$(prepend_review_header "$BODY" "📋 First review of this PR" "🧪 Tests not run")
assert_one_blockquote "$result" "two-notes"
assert_contains "$result" "> 📋 First review of this PR. 🧪 Tests not run." "two-notes joined with '. '"

echo "  three notes → joined with '. '..."
result=$(prepend_review_header "$BODY" "A" "B" "C")
assert_one_blockquote "$result" "three-notes"
assert_contains "$result" "> A. B. C." "three-notes joined"

echo "  empty notes list → fail-fast (rc=1 + stderr diagnostic)..."
assert_fails_with "empty-notes" "empty notes list" -- prepend_review_header "$BODY"

# Realistic worker-output combinations: scope + skipped checks + gap
# fragments. Verifies the helper handles every typical REVIEW_NOTES
# composition without splitting into multiple blockquote lines.
echo "  scope + tests-skip + KID-skip + strict-typing-gap → one blockquote, all four..."
SCOPE=$(format_review_scope "first" "$SHA_NEW")
result=$(prepend_review_header "$BODY" \
    "$SCOPE" \
    "🧪 Tests not run" \
    "🔍 Prior-art (KID) unavailable" \
    "❌ Strict typing not enforced")
assert_one_blockquote "$result" "all-four-signals"
assert_contains "$result" "First review of this PR" "all-four-signals scope"
assert_contains "$result" "🧪 Tests not run" "all-four-signals tests"
assert_contains "$result" "🔍 Prior-art (KID) unavailable" "all-four-signals kid"
assert_contains "$result" "❌ Strict typing not enforced" "all-four-signals strict-typing"

# Regression-fence: the bot flagged the trailing "review based on the
# diff alone" clause as misleading on KID-only skips (tests + specialists
# still ran). Make sure a worker passing only the KID skip note doesn't
# get a "diff alone" tail re-introduced anywhere in the output.
echo "  KID-only skip → no 'diff alone' tail re-introduced (PR #24 round 4 fence)..."
result=$(prepend_review_header "$BODY" \
    "$(format_review_scope "first" "$SHA_NEW")" \
    "🔍 Prior-art (KID) unavailable")
if printf '%s' "$result" | grep -q "diff alone"; then
    echo "FAIL: kid-only — re-introduced misleading 'diff alone' tail"
    exit 1
fi

# Order regression-fence: notes render in the order the worker pushed
# them. Worker convention: scope → stale → tests → KID → gaps. Helper
# must preserve that order, not sort.
echo "  push order = render order (worst-case header)..."
result=$(prepend_review_header "$BODY" \
    "$(format_review_scope "incremental:$SHA_OLD" "$SHA_NEW")" \
    "⚠️ Stale: head moved from \`${SHA_OLD:0:7}\` to \`${SHA_NEW:0:7}\` mid-run — see commands below to re-run" \
    "🧪 Tests not run" \
    "🔍 Prior-art (KID) unavailable" \
    "❌ Strict typing not enforced")
assert_one_blockquote "$result" "worst-case"
result_line=$(printf '%s\n' "$result" | grep '^> ')
scope_pos=$(printf '%s' "$result_line" | grep -bo "Re-review of changes from" | head -1 | cut -d: -f1)
stale_pos=$(printf '%s' "$result_line" | grep -bo "Stale: head moved" | head -1 | cut -d: -f1)
tests_pos=$(printf '%s' "$result_line" | grep -bo "Tests not run" | head -1 | cut -d: -f1)
kid_pos=$(printf '%s' "$result_line" | grep -bo "Prior-art" | head -1 | cut -d: -f1)
strict_pos=$(printf '%s' "$result_line" | grep -bo "Strict typing" | head -1 | cut -d: -f1)
if ! { [ "$scope_pos" -lt "$stale_pos" ] && \
       [ "$stale_pos" -lt "$tests_pos" ] && \
       [ "$tests_pos" -lt "$kid_pos"   ] && \
       [ "$kid_pos"   -lt "$strict_pos" ]; }; then
    echo "FAIL: worst-case — order regressed (scope=$scope_pos, stale=$stale_pos, tests=$tests_pos, kid=$kid_pos, strict=$strict_pos)"
    echo "$result_line"
    exit 1
fi

# Regression-fence: the previous wording promised auto-recovery on the
# next orchestrator tick. Real cadence is STABLE_SECS=3600 — non-forced
# re-reviews wait an hour. Stale-fragment must defer to the footer
# commands, not name a specific slash-command in the fragment itself.
echo "  stale fragment must NOT promise auto-recovery on next tick..."
stale_note="⚠️ Stale: head moved from \`${SHA_OLD:0:7}\` to \`${SHA_NEW:0:7}\` mid-run — see commands below to re-run"
if printf '%s' "$stale_note" | grep -q "next orchestrator tick"; then
    echo "FAIL: stale-fragment — re-introduced misleading 'next orchestrator tick' auto-recovery promise"
    exit 1
fi
if printf '%s' "$stale_note" | grep -q "/srosro-update-review"; then
    echo "FAIL: stale-fragment — duplicates a slash-command name (should defer to footer)"
    exit 1
fi

# ===== format_review_scope — token → fragment mapping =====
assert_scope_text() {
    local got="$1" want="$2" desc="$3"
    if [ "$got" != "$want" ]; then
        echo "FAIL: format_review_scope — $desc: expected '$want', got '$got'"
        exit 1
    fi
}

echo "  format_review_scope: first → fragment..."
assert_scope_text \
    "$(format_review_scope first "$SHA_NEW")" \
    "📋 First review of this PR — reviewed \`def9876\`" \
    "first"

echo "  format_review_scope: whole → fragment with /srosro-review citation..."
result=$(format_review_scope whole "$SHA_NEW")
assert_contains "$result" "Whole-PR re-review" "whole keyword"
assert_contains "$result" '`/srosro-review`' "whole cites trigger"
assert_contains "$result" "full PR diff" "whole discloses full-diff scope"
assert_contains "$result" '`def9876`' "whole cites the reviewed head"

echo "  format_review_scope: incremental:<from> <to> → cites both SHAs and the git diff command..."
result=$(format_review_scope "incremental:$SHA_OLD" "$SHA_NEW")
assert_scope_text "$result" "📋 Re-review of changes from \`abc1234\` to \`def9876\` (\`git diff abc1234..def9876\`)" "incremental"

echo "  format_review_scope: incremental without head_sha → fail-fast (rc=1 + stderr diagnostic)..."
assert_fails_with "incremental w/o head_sha" "requires head_sha" -- \
    format_review_scope "incremental:$SHA_OLD"

# Every fragment names the reviewed commit, so head_sha is required on
# every scope — not just incremental. A scope-only header that omits the
# SHA is the ambiguity the disclosure exists to remove.
echo "  format_review_scope: first/whole/fallback without head_sha → fail-fast..."
assert_fails_with "first w/o head_sha" "requires head_sha" -- format_review_scope first
assert_fails_with "whole w/o head_sha" "requires head_sha" -- format_review_scope whole
assert_fails_with "fallback w/o head_sha" "requires head_sha" -- format_review_scope "fallback:$SHA_OLD"

# Wording-fence — fallback MUST NOT be misframed as incremental. A bug
# class flagged in PR #22 bot review (USED_FALLBACK=true previously got
# rendered as incremental; pin it here so a regression trips the smoke).
echo "  format_review_scope: fallback:<sha> → 'clean incremental unavailable' (must NOT match 'Re-review of changes from')..."
result=$(format_review_scope "fallback:$SHA_OLD" "$SHA_NEW")
assert_contains "$result" "clean incremental unavailable" "fallback names cause"
assert_contains "$result" "evaluated full PR" "fallback discloses full-PR scope"
assert_contains "$result" '`abc1234`' "fallback cites short SHA"
assert_contains "$result" '`def9876`' "fallback cites the reviewed head"
if printf '%s' "$result" | grep -q "Re-review of changes from"; then
    echo "FAIL: fallback wording — fragment matches incremental wording 'Re-review of changes from' (regression)"
    echo "  got: $result"
    exit 1
fi

echo "  format_review_scope: bogus → fail-fast (rc=1 + stderr diagnostic)..."
assert_fails_with "bogus scope" "unknown scope" -- format_review_scope "bogus" "$SHA_NEW"

# ===== compute_review_scope (worker seam) — unchanged =====
assert_scope() {
    local got="$1" want="$2" desc="$3"
    if [ "$got" != "$want" ]; then
        echo "FAIL: compute_review_scope — $desc: expected '$want', got '$got'"
        exit 1
    fi
}

echo "  compute_review_scope: force=true + no sha → 'whole'..."
assert_scope "$(compute_review_scope true "" false)" "whole" "force-only"

echo "  compute_review_scope: force=true + sha + fallback=true → 'whole' (force precedence)..."
assert_scope "$(compute_review_scope true "abc1234567" true)" "whole" "force takes precedence over sha+fallback"

echo "  compute_review_scope: no force + no sha → 'first'..."
assert_scope "$(compute_review_scope false "" false)" "first" "no-sha → first"

echo "  compute_review_scope: no force + sha + fallback=false → 'incremental:<sha>'..."
assert_scope "$(compute_review_scope false "abc1234567" false)" "incremental:abc1234567" "incremental path"

echo "  compute_review_scope: no force + sha + fallback=true → 'fallback:<sha>'..."
# The original silent-fallback bug: USED_FALLBACK=true previously got
# framed as incremental in the banner. Pin against regression.
assert_scope "$(compute_review_scope false "abc1234567" true)" "fallback:abc1234567" "fallback path — must not be misframed as incremental"

# ===== classify_just_test_outcome (worker seam) — unchanged =====
TMPLOG=$(mktemp)
trap 'rm -f "$TMPLOG"' EXIT

assert_classify() {
    local test_exit="$1" log_content="$2" expected_ran="$3" expected_summary="$4" desc="$5"
    printf '%s' "$log_content" > "$TMPLOG"
    local got_ran got_summary
    IFS=$'\t' read -r got_ran got_summary < <(classify_just_test_outcome "$test_exit" "$TMPLOG" "30m")
    if [ "$got_ran" != "$expected_ran" ] || [ "$got_summary" != "$expected_summary" ]; then
        echo "FAIL: classify($test_exit, ...) — $desc"
        echo "  expected: ($expected_ran, $expected_summary)"
        echo "  got:      ($got_ran, $got_summary)"
        exit 1
    fi
}

echo "  classify: exit 0 → PASSED..."
assert_classify 0 "" "true" "PASSED" "tests ran and passed"

echo "  classify: exit 124 → TIMED OUT..."
assert_classify 124 "" "true" "TIMED OUT (>30m)" "timeout expired"

echo "  classify: exit 137 → TIMED OUT (timeout -k SIGKILL after deadline)..."
assert_classify 137 "" "true" "TIMED OUT (>30m)" "timeout -k escalated to SIGKILL on a TERM-ignoring test"

echo "  classify: exit 127 + 'Recipe failed' → not run (cmd-not-found inside)..."
assert_classify 127 "sh: 1: pytest: not found
error: Recipe \`test\` failed on line 2 with exit code 127" \
    "false" "not run (recipe ran but command-not-found inside, exit 127)" \
    "recipe invoked, command inside missing (e.g. pytest)"

echo "  classify: exit 1 + 'Recipe failed' → FAILED (exit 1, real test failure)..."
assert_classify 1 "FAILED tests/test_foo.py::test_bar - assert 1 == 2
error: Recipe \`test\` failed on line 2 with exit code 1" \
    "true" "FAILED (exit 1)" \
    "recipe ran, test framework returned failure"

echo "  classify: exit 1 + no 'Recipe failed' line ('No justfile found') → not run (pre-recipe)..."
assert_classify 1 "error: No justfile found" \
    "false" "not run (just pre-recipe failure: see test-results below)" \
    "just couldn't discover any justfile — pre-recipe failure"

echo "  classify: exit 1 + no 'Recipe failed' line ('does not contain recipe') → not run (pre-recipe)..."
assert_classify 1 "error: Justfile does not contain recipe \`test\`" \
    "false" "not run (just pre-recipe failure: see test-results below)" \
    "missing test recipe — pre-recipe failure, no Recipe-failed line"

echo "  classify: exit 1 + no 'Recipe failed' line ('Failed to write recipe to /tmp/just-…') → not run (pre-recipe)..."
assert_classify 1 "error: Failed to write recipe to /tmp/just-AbC123/test" \
    "false" "not run (just pre-recipe failure: see test-results below)" \
    "just-internal infra error (e.g. /tmp not writable) — must not be misclassified as FAILED"

echo "  classify: exit 2 + 'Recipe failed' → FAILED (exit 2, e.g. pytest collection error)..."
assert_classify 2 "ERROR collecting tests/test_foo.py
error: Recipe \`test\` failed on line 2 with exit code 2" \
    "true" "FAILED (exit 2)" \
    "non-special non-zero exit, recipe ran"

echo "  classify: exit 1 + empty log → not run (defaults to safe pre-recipe class)..."
assert_classify 1 "" "false" "not run (just pre-recipe failure: see test-results below)" \
    "no 'Recipe failed' line in empty log → safe default to pre-recipe class"

echo "  classify: exit 1 + missing log file → not run (defaults to safe pre-recipe class)..."
GHOST_LOG="$TMPLOG.ghost"
rm -f "$GHOST_LOG"
IFS=$'\t' read -r got_ran got_summary < <(classify_just_test_outcome 1 "$GHOST_LOG" "30m")
if [ "$got_ran" != "false" ] || [ "$got_summary" != "not run (just pre-recipe failure: see test-results below)" ]; then
    echo "FAIL: classify with missing log file — expected (false, 'not run (just pre-recipe...)'), got ($got_ran, $got_summary)"
    exit 1
fi

# ===== cap_test_timeout (inner just-test window vs outer worker budget) =====
# Reserve arg is the caller's 35s = 30s inner kill-after + 5s scheduling buffer.
echo "  cap_test_timeout: full window fits → returns configured verbatim..."
[ "$(cap_test_timeout 100000 1000 35 30m)" = "30m" ] || { echo "FAIL: cap_test_timeout full budget should return 30m"; exit 1; }

echo "  cap_test_timeout: budget below configured → capped to remaining seconds..."
# deadline 1635, now 1000, reserve 35 → budget 600 < 1800(=30m) → '600s'
[ "$(cap_test_timeout 1635 1000 35 30m)" = "600s" ] || { echo "FAIL: cap_test_timeout should cap to 600s"; exit 1; }

echo "  cap_test_timeout: budget below reserve → empty (caller skips the test)..."
# deadline 1020, now 1000, reserve 35 → budget -15 → empty (no buffer window left)
[ -z "$(cap_test_timeout 1020 1000 35 30m)" ] || { echo "FAIL: cap_test_timeout exhausted budget should return empty"; exit 1; }

# ===== format_tests_note (symmetric pre-check disclosure) =====
# Every pre-check emits exactly one fragment describing its outcome
# (pass / fail / skip). The worker's old asymmetric pattern — "only
# push a note when something went wrong" — collapsed clean PRs to a
# scope-only header and left readers guessing whether tests/KID/typing
# even ran. Every (TESTS_RAN, TEST_SUMMARY) shape that
# classify_just_test_outcome emits is fenced here.

assert_tests_note() {
    local tests_ran="$1" summary="$2" want="$3" desc="$4" convention_header="${5:-}" got
    got=$(format_tests_note "$tests_ran" "$summary" "$convention_header")
    if [ "$got" != "$want" ]; then
        echo "FAIL: format_tests_note($tests_ran, '$summary', '$convention_header') — $desc"
        echo "  expected: $want"
        echo "  got:      $got"
        exit 1
    fi
}

echo "  format_tests_note: ran + PASSED → ✅ Tests passed..."
assert_tests_note "true" "PASSED" "✅ Tests passed" "clean pass"

echo "  format_tests_note: ran + FAILED (exit 1) → 🧪 Tests failed (exit 1)..."
assert_tests_note "true" "FAILED (exit 1)" "🧪 Tests failed (exit 1)" "real test failure"

echo "  format_tests_note: ran + FAILED (exit 2) → 🧪 Tests failed (exit 2)..."
assert_tests_note "true" "FAILED (exit 2)" "🧪 Tests failed (exit 2)" "non-special failure exit"

echo "  format_tests_note: ran + TIMED OUT → 🧪 Tests timed out..."
assert_tests_note "true" "TIMED OUT (>30m)" "🧪 Tests timed out (>30m)" "timeout"

echo "  format_tests_note: not run (no justfile) → names the missing gate..."
assert_tests_note "false" "not run (no justfile in repo root)" "🧪 No test gate (no root justfile)" "no justfile"

# A reviewer-side abort (the test job's EXIT-trap fallback row) is a FAULT, not
# a skip. Rendering it as the generic "Tests not run" made a dind hiccup
# indistinguishable from a no-justfile repo in the public header — and the run
# still posted. Distinct wording is the operator's only tell.
echo "  format_tests_note: aborted test job → distinct reviewer-side-fault note..."
assert_tests_note "false" "$TEST_ABORTED_SUMMARY" \
    "⚠️ Tests not run — the reviewer's test job aborted (reviewer-side fault, not a skip)" \
    "reviewer-side abort"

echo "  format_tests_note: aborted test job must NOT collapse to the generic skip wording..."
result=$(format_tests_note "false" "$TEST_ABORTED_SUMMARY")
if [ "$result" = "🧪 Tests not run" ]; then
    echo "FAIL: reviewer-side abort rendered as a clean skip — the fault is invisible to the author"
    exit 1
fi

# A convention repo's own gate fragment must not mask the abort either: the
# convention branch answers "which gate", the abort answers "our host broke".
echo "  format_tests_note: convention header does not mask an aborted test job..."
result=$(format_tests_note "false" "$TEST_ABORTED_SUMMARY" "gate is \`ref/verify.sh\`")
assert_contains "$result" "aborted" "abort survives a convention header"

# A convention repo (operator-defined via kwr-config) may have no root justfile
# by design. When the worker passes the convention's `test-header` (3rd arg, only
# when there's no justfile), the public header must state that real gate — NOT
# collapse to the generic "Tests not run" (which reads as a coverage gap). The
# header text is convention-supplied (here a SEED's), not an engine literal.
echo "  format_tests_note: convention header (no justfile) → that gate fragment, not generic 'Tests not run'..."
assert_tests_note "false" \
    "\`just test\` is N/A; the gate is the \`## Verification\` prompts / \`ref/verify.sh\`." \
    "🧪 gate is \`## Verification\` / \`ref/verify.sh\` (no \`just test\`)" \
    "convention no-justfile gate" \
    "gate is \`## Verification\` / \`ref/verify.sh\` (no \`just test\`)"

echo "  format_tests_note: convention header must NOT collapse to generic 'Tests not run'..."
result=$(format_tests_note "false" "any summary the convention set" "gate is \`ref/verify.sh\`")
if [ "$result" = "🧪 Tests not run" ]; then
    echo "FAIL: convention header collapsed to generic 'Tests not run' — public header mis-frames the gate"
    echo "  got: $result"
    exit 1
fi
assert_contains "$result" "ref/verify.sh" "convention fragment names the real gate"


echo "  format_tests_note: not run (pre-recipe failure) → 🧪 Tests not run..."
assert_tests_note "false" "not run (just pre-recipe failure: see test-results below)" "🧪 Tests not run" "pre-recipe failure"

echo "  format_tests_note: not run (cmd-not-found inside) → 🧪 Tests not run..."
assert_tests_note "false" "not run (recipe ran but command-not-found inside, exit 127)" "🧪 Tests not run" "exit 127"

# Wording-fence: clean PR header reads as "Tests passed", not silent omission.
# Regression here would re-collapse the header on clean PRs (the bug that
# motivated this whole symmetric-disclosure change — feedback_fail_hard +
# ≪ /srosro-update-review re-review of changes ≫ landing as scope-only).
echo "  format_tests_note: clean-PR fence — passed must NOT match the 'not run' wording..."
result=$(format_tests_note "true" "PASSED")
if printf '%s' "$result" | grep -q "not run"; then
    echo "FAIL: clean-PR fence — passed fragment matches 'not run' wording (regression)"
    echo "  got: $result"
    exit 1
fi

echo "  format_tests_note: bogus tests_ran → fail-fast (rc=1 + stderr diagnostic)..."
assert_fails_with "bogus tests_ran" "tests_ran must be" -- format_tests_note "yes" "PASSED"

echo "  format_tests_note: ran=true + unrecognized summary → fail-fast..."
assert_fails_with "unrecognized summary" "unrecognized TEST_SUMMARY" -- \
    format_tests_note "true" "weird state nobody handles"

# ===== format_kid_note =====
assert_kid_note() {
    local kid_ran="$1" want="$2" desc="$3" detail="${4:-}" got
    got=$(format_kid_note "$kid_ran" "$detail")
    if [ "$got" != "$want" ]; then
        echo "FAIL: format_kid_note($kid_ran) — $desc"
        echo "  expected: $want"
        echo "  got:      $got"
        exit 1
    fi
}

echo "  format_kid_note: true → ✅ Prior-art (KID) checked..."
assert_kid_note "true" "✅ Prior-art (KID) checked" "kid ran successfully"

# False covers two operational states — never invoked (no KID config /
# .keepitdry / KID_INPUT_DIFF) AND invoked-but-errored (KID_EXIT != 0,
# KID_FLAG written). "unavailable" is honest for both; "not run" mis-
# stated the error path as a skip. Operator-facing diagnostics still go
# to the worker log + KID_FLAG; this is the public reader-facing label.
echo "  format_kid_note: false → 🔍 Prior-art (KID) unavailable..."
assert_kid_note "false" "🔍 Prior-art (KID) unavailable" "kid skipped or errored — both render as 'unavailable'"

# The cause reaches the posted header, not just the worker log: an operator
# reading the review learns WHY prior art is missing without a journal dive.
echo "  format_kid_note: false + detail → names the cause..."
assert_kid_note "false" "🔍 Prior-art (KID) unavailable — no /kwr mount (KID_ROOT unset)" \
    "skip cause appended" "no /kwr mount (KID_ROOT unset)"

# Third state: the lookup ran, but against an index kid-refresh marked .stale.
echo "  format_kid_note: stale → ⚠️ Prior-art (KID) STALE — <detail>..."
assert_kid_note "stale" "⚠️ Prior-art (KID) STALE — index at 64d1bb0, 140 commits behind for 58 days (index-timeout)" \
    "stale index named with sha/behind/age/reason" "index at 64d1bb0, 140 commits behind for 58 days (index-timeout)"

# kid_stale_detail reads the marker plow-kid-refresh.sh writes and renders the
# STALE detail; a `since` that won't parse renders "?" days, never a false 0.
echo "  kid_stale_detail: real .stale marker → sha7/behind/days/reason..."
_stale=$(mktemp)
printf 'reason=index-timeout\nindexed=64d1bb0abcdef\nbehind=140\nsince=%s\n' \
    "$(python3 -c "import datetime; print((datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=58)).strftime('%Y-%m-%dT%H:%M:%SZ'))")" > "$_stale"
got=$(kid_stale_detail "$_stale")
[ "$got" = "index at 64d1bb0, 140 commits behind for 58 days (index-timeout)" ] \
    || { echo "FAIL: kid_stale_detail — got: $got"; exit 1; }
printf 'reason=diverged\nindexed=never\nbehind=?\nsince=garbage\n' > "$_stale"
[ "$(kid_stale_detail "$_stale")" = "index at never, ? commits behind for ? days (diverged)" ] \
    || { echo "FAIL: kid_stale_detail unparseable since — got: $(kid_stale_detail "$_stale")"; exit 1; }
rm -f "$_stale"

# kid_index_behind needs no marker: .indexed-sha against the mirror's HEAD,
# under a different-owner git (the read-only /kwr mount in production).
echo "  kid_index_behind: current → empty; one commit later → 1 behind; never indexed → never; unreadable HEAD → loud..."
_mirror=$(mktemp -d)
git -C "$_mirror" init -q && git -C "$_mirror" -c user.email=t@t -c user.name=t commit -q --allow-empty -m one
_snap="$_mirror/.keepitdry"; mkdir -p "$_snap"; git -C "$_mirror" rev-parse HEAD > "$_snap/.indexed-sha"
[ -z "$(GIT_TEST_ASSUME_DIFFERENT_OWNER=1 kid_index_behind "$_snap" "$_mirror")" ] || { echo "FAIL: kid_index_behind — current index reported behind"; exit 1; }
git -C "$_mirror" -c user.email=t@t -c user.name=t commit -q --allow-empty -m two
_sha7=$(cut -c1-7 "$_snap/.indexed-sha")
got=$(GIT_TEST_ASSUME_DIFFERENT_OWNER=1 kid_index_behind "$_snap" "$_mirror")
[ "$got" = "index at $_sha7, 1 commits behind HEAD (index-behind)" ] || { echo "FAIL: kid_index_behind — got: $got"; exit 1; }
rm -f "$_snap/.indexed-sha"
[ "$(kid_index_behind "$_snap" "$_mirror")" = "index at never, 2 commits behind HEAD (index-behind)" ] || { echo "FAIL: kid_index_behind never-indexed — got: $(kid_index_behind "$_snap" "$_mirror")"; exit 1; }
# An unreadable mirror must not read as fresh — the silent-✅ shape this exists to kill.
[ "$(kid_index_behind "$_snap" "$_mirror/nope")" = "mirror HEAD unreadable (index-unverifiable)" ] || { echo "FAIL: kid_index_behind unreadable HEAD read as fresh"; exit 1; }
rm -rf "$_mirror"

echo "  format_kid_note: bogus → fail-fast..."
assert_fails_with "bogus kid_ran" "kid_ran must be" -- format_kid_note "maybe"

# ===== format_specialist_timeouts =====
# Specialist timeouts complete the review (no abort) and disclose the
# skipped angle(s) in the header. One fragment, names verbatim.
echo "  format_specialist_timeouts: single angle → ⏱️ partial-review warning naming it..."
got=$(format_specialist_timeouts "shape")
assert_contains "$got" "⏱️" "timeout emoji"
assert_contains "$got" "shape" "names the timed-out angle"

echo "  format_specialist_timeouts: multiple angles → names all (verbatim CSV)..."
got=$(format_specialist_timeouts "security,shape")
assert_contains "$got" "security,shape" "names every skipped angle"

echo "  format_specialist_timeouts: empty → fail-fast (caller only invokes on non-empty sentinel)..."
assert_fails_with "empty names" "empty names" -- format_specialist_timeouts ""

# ===== timeout_note_for_run (sentinel→note adapter shared by worker + replay) =====
_tnfr_dir=$(mktemp -d)
echo "  timeout_note_for_run: no sentinel → empty (full-coverage run)..."
[ -z "$(timeout_note_for_run "$_tnfr_dir")" ] || { echo "FAIL: expected empty note when no _wave_b_timeouts.txt"; exit 1; }
echo "  timeout_note_for_run: sentinel present → ⏱️ note naming the angles..."
printf 'security\nshape\n' > "$_tnfr_dir/_wave_b_timeouts.txt"
got=$(timeout_note_for_run "$_tnfr_dir")
assert_contains "$got" "⏱️" "adapter emits timeout note"
assert_contains "$got" "security,shape" "adapter joins sentinel lines"
rm -rf "$_tnfr_dir"

# ===== format_skipped_angles / skipped_angles_note_for_run (small-diff lane) =====
# Angles under their changed-line floor never ran; the header says so (and
# that the aggregator screened them), via the same sentinel→note adapter
# shape as the ⏱️ timeout warning.
echo "  format_skipped_angles: names + LOC → ⚡ small-diff lane note (exact text)..."
[ "$(format_skipped_angles "security,data-integrity,tests" 12)" = \
  "⚡ Small-diff lane (12 lines): skipped security, data-integrity, tests — screened by aggregator" ] \
    || { echo "FAIL: skipped-angles note text"; exit 1; }
echo "  format_skipped_angles: empty → fail-fast..."
assert_fails_with "empty names" "empty names" -- format_skipped_angles "" 12

_sanr_dir=$(mktemp -d)
echo "  skipped_angles_note_for_run: no sentinel → empty (every angle ran)..."
[ -z "$(skipped_angles_note_for_run "$_sanr_dir" 12)" ] || { echo "FAIL: expected empty note when no _skipped_angles.txt"; exit 1; }
echo "  skipped_angles_note_for_run: sentinel present → ⚡ note lands in the posted header..."
printf 'security\nconsumers\n' > "$_sanr_dir/_skipped_angles.txt"
result=$(prepend_review_header "$BODY" \
    "$(format_review_scope "full" "$SHA_NEW")" \
    "$(skipped_angles_note_for_run "$_sanr_dir" 12)")
assert_contains "$result" "⚡ Small-diff lane (12 lines): skipped security, consumers — screened by aggregator" "header carries the skipped-angles note"
# The bakeoff roster follows the same sentinel: a screened angle is its own
# lane, never a zero-yield run of the specialist that never happened.
echo "  bakeoff_roster_for_run: skipped angles become screened-<angle> lanes; aggregator last..."
roster=$(bakeoff_roster_for_run "$_sanr_dir")
[ "$roster" = "data-integrity,architecture-refined,contract-drift,tests,shape,copy,screened-security,screened-consumers,aggregator" ] \
    || { echo "FAIL: roster with skipped angles — got: $roster"; exit 1; }
rm -f "$_sanr_dir/_skipped_angles.txt"
[ "$(bakeoff_roster_for_run "$_sanr_dir")" = "security,data-integrity,architecture-refined,contract-drift,tests,shape,consumers,copy,aggregator" ] \
    || { echo "FAIL: roster with every angle run — got: $(bakeoff_roster_for_run "$_sanr_dir")"; exit 1; }
echo "  skipped_angles_stay_skipped: incremental only while every prior skip stays under its floor..."
printf 'consumers\n' > "$_sanr_dir/_skipped_angles.txt"   # consumers' floor: 200 changed lines
skipped_angles_stay_skipped "$_sanr_dir" 150 || { echo "FAIL: consumers still under its floor must allow the increment"; exit 1; }
! skipped_angles_stay_skipped "$_sanr_dir" 250 || { echo "FAIL: consumers crossing its floor must force the full review"; exit 1; }
rm -rf "$_sanr_dir"

# ===== review_is_approval (coverage-loss + failing-test refusals) =====
# Single owner of "did this review approve?" — the worker's GitHub submit gate
# and the carried-forward projection both route through it. Three classes
# refuse: a timed-out specialist (fenced via
# review_approved_for_run in prior-reviews-smoke.sh), a test job
# that aborted on a reviewer-host fault, and a test job that RAN and reported a
# non-PASSED outcome. ABSENT test-outcome.tsv is not a refusal — the function is
# also called against historical run dirs that predate the file, and those must
# keep their approval status.
_ria_dir=$(mktemp -d)
echo "  review_is_approval: APPROVE + no test-outcome.tsv → approves (historical run dirs)..."
review_is_approval "VERDICT: APPROVE" "$_ria_dir" \
    || { echo "FAIL: absent test-outcome.tsv withheld approval — pre-deploy runs would flip to un-approved"; exit 1; }

echo "  review_is_approval: APPROVE + routine 'not run' skip row → still approves..."
printf 'false\tnot run (no justfile in repo root)\t0\t3\n' > "$_ria_dir/test-outcome.tsv"
review_is_approval "VERDICT: APPROVE" "$_ria_dir" \
    || { echo "FAIL: a routine no-justfile skip withheld approval"; exit 1; }

echo "  review_is_approval: APPROVE + aborted test job → refuses..."
printf 'false\t%s\t0\t3\n' "$TEST_ABORTED_SUMMARY" > "$_ria_dir/test-outcome.tsv"
if review_is_approval "VERDICT: APPROVE" "$_ria_dir"; then
    echo "FAIL: a reviewer-side test abort auto-approved — tests never ran, nothing blocked it"
    exit 1
fi

# The tests RAN and reported a failure. The aggregator can't catch this: when
# the job outlives the test-gate's wait bound the readers get "not run" and the
# real outcome lands afterwards, so an APPROVE over a known-red suite reaches
# GitHub unless this row refuses it. Both non-PASSED shapes are fenced.
for _ria_case in "FAILED (exit 1)" "TIMED OUT (>30m)"; do
    echo "  review_is_approval: APPROVE + tests ran + '$_ria_case' → refuses..."
    printf 'true\t%s\t0\t42\n' "$_ria_case" > "$_ria_dir/test-outcome.tsv"
    if review_is_approval "VERDICT: APPROVE" "$_ria_dir"; then
        echo "FAIL: approved over a test job that ran and reported '$_ria_case'"
        exit 1
    fi
done

echo "  review_is_approval: APPROVE + tests ran + PASSED → approves..."
printf 'true\tPASSED\t0\t42\n' > "$_ria_dir/test-outcome.tsv"
review_is_approval "VERDICT: APPROVE" "$_ria_dir" \
    || { echo "FAIL: a green test run withheld approval — the refusal is over-broad"; exit 1; }
rm -rf "$_ria_dir"

# Realistic clean-PR composition: every pre-check passed. Fence the
# end-to-end header — readers should see a four-fragment line, not a
# scope-only line that hides whether anything ran.
echo "  realistic clean-PR composition: scope + tests-passed + KID-checked + strict-enforced → all four..."
result=$(prepend_review_header "$BODY" \
    "$(format_review_scope "incremental:$SHA_OLD" "$SHA_NEW")" \
    "$(format_tests_note "true" "PASSED")" \
    "$(format_kid_note "true")" \
    "✅ Strict typing enforced")
assert_one_blockquote "$result" "clean-PR-symmetric"
assert_contains "$result" "Re-review of changes" "clean-PR scope"
assert_contains "$result" "✅ Tests passed" "clean-PR tests"
assert_contains "$result" "✅ Prior-art (KID) checked" "clean-PR kid"
assert_contains "$result" "✅ Strict typing enforced" "clean-PR strict-typing"

# ===== format_coverage_note =====
# Reads stage_search_roots' own output, so the header and the prompts share one
# classification. Silent when every sibling in scope was searched; on a public
# repo it counts by reason and never names a slug (a sibling may be private, #258).
ROOTS='# coverage: partial — included=1 missing=2
acme/foo included .siblings/acme/foo
acme/qux missing no-checkout
acme/never missing no-source-path
acme/bar excluded allowlist'
echo "  format_coverage_note: everything searched → no note..."
[ -z "$(format_coverage_note "$(printf '# coverage: full\nacme/foo included .siblings/acme/foo')" private)" ] \
    || { echo "FAIL: format_coverage_note — full coverage must add no note"; exit 1; }
echo "  format_coverage_note: private repo → names each unsearched sibling and why..."
got=$(format_coverage_note "$ROOTS" private)
for want in '`acme/qux` (checkout missing)' '`acme/never` (no source path)' '`acme/bar` (allowlist)'; do
    assert_contains "$got" "$want" "coverage-note private"
done
case "$got" in *acme/foo*) echo "FAIL: format_coverage_note — named a searched sibling"; exit 1 ;; esac
echo "  format_coverage_note: public repo → counts only, no slug..."
got=$(format_coverage_note "$ROOTS" public)
assert_contains "$got" "3 sibling repos not searched (1 no source path, 1 checkout missing, 1 allowlist" "coverage-note public"
case "$got" in *acme/*) echo "FAIL: format_coverage_note — named a slug on a public repo"; exit 1 ;; esac

echo "  PASS (join 1/2/3 + empty fail-fast + worst-case order + KID-only/diff-alone fence + 4 scope-fragment mappings + bogus-scope fail-fast + 5 compute_review_scope + 9 classify scenarios + 10 tests-note + 5 kid-note + 6 review_is_approval + 3 coverage-note + clean-PR composition + bakeoff-marker pin)"
