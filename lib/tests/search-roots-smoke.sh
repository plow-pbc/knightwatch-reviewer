#!/usr/bin/env bash
# Smoke for lib/search-roots.sh — whitelist-only contract with
# per-repo .knightwatch/siblings as the primary source of truth.
#
# Two paths:
#   1. .knightwatch/siblings exists on base → its content is the allowlist
#   2. .knightwatch/siblings absent → empty allowlist (no siblings)
#
# In both cases each sibling is then classified as `included` (slug in
# SOURCE_PATHS AND its checkout exists on disk AND it's a git repo, so
# the materializer can pin a HEAD SHA and enumerate tracked content)
# or `missing` (any of those preconditions absent).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# The manifest loader, pointed at an empty sandbox: stage_search_roots reads its
# is_operator_repo, and it sets TMPDIR to $STATE_DIR/tmp. The fixture's
# REPOS/SOURCE_PATHS are set after it.
STATE_DIR=$(mktemp -d -t search-roots-smoke-XXXXXX)
trap 'rm -rf "$STATE_DIR"' EXIT
CONFIG_ENV_FILE="$STATE_DIR/config.env" REPOS_CONF_FILE="$STATE_DIR/repos.conf"
unset KWR_CONFIG_REPO
. "$PROJECT_ROOT/lib/tracked-repos.sh"

# Provide checkouts for two of three siblings; the third is intentionally absent.
# Sibling sources must be git repos so the included-classification holds —
# stage_search_roots checks `git rev-parse --git-dir` to keep the coverage
# marker in sync with what materialize_sibling_symlinks can actually expose.
init_sibling_dir() {
    local d="$1"
    mkdir -p "$d"
    git init -q "$d"
    git -C "$d" config user.email t@t
    git -C "$d" config user.name t
    git -C "$d" config commit.gpgsign false
    echo "src" > "$d/file.py"
    git -C "$d" add file.py
    git -C "$d" commit -qm "seed"
}
init_sibling_dir "$TMPDIR/repos/foo"
init_sibling_dir "$TMPDIR/repos/bar"
# (sibling "qux" has no directory — drives the `missing` path.)

REPOS=("acme/self" "acme/foo" "acme/bar" "acme/qux")
declare -A SOURCE_PATHS=(
    ["acme/self"]="$TMPDIR/repos/self"
    ["acme/foo"]="$TMPDIR/repos/foo"
    ["acme/bar"]="$TMPDIR/repos/bar"
    ["acme/qux"]="$TMPDIR/repos/qux"
)

# Build a fake "self" repo workdir with a real main branch so
# read_knightwatch_file can git-show against origin/main.
make_self_repo() {
    local with_siblings="$1"  # "yes" or "no"
    local sibling_content="${2:-}"

    local source="$TMPDIR/source"
    rm -rf "$source"
    git init -q -b main "$source"
    git -C "$source" config user.email t@t
    git -C "$source" config user.name t
    git -C "$source" config commit.gpgsign false
    echo seed > "$source/seed.txt"
    git -C "$source" add seed.txt
    git -C "$source" commit -qm "seed"

    if [ "$with_siblings" = "yes" ]; then
        mkdir -p "$source/.knightwatch"
        printf '%s\n' "$sibling_content" > "$source/.knightwatch/siblings"
        git -C "$source" add .knightwatch
        git -C "$source" commit -qm "main: .knightwatch/siblings"
    fi

    local work="$TMPDIR/repos/self"
    rm -rf "$work"
    git clone -q "$source" "$work"
    git -C "$work" fetch -q origin main
    printf '%s' "$work"
}

. "$PROJECT_ROOT/lib/knightwatch-config.sh"
. "$PROJECT_ROOT/lib/search-roots.sh"

assert_contains() {
    local label="$1" needle="$2" haystack="$3"
    if ! printf '%s' "$haystack" | grep -qF -- "$needle"; then
        echo "FAIL: $label"
        echo "  did not find: $needle"
        echo "  in: $(printf '%s' "$haystack" | head -c 400)"
        exit 1
    fi
}

assert_not_contains() {
    local label="$1" needle="$2" haystack="$3"
    if printf '%s' "$haystack" | grep -qF -- "$needle"; then
        echo "FAIL: $label"
        echo "  unexpectedly found: $needle"
        exit 1
    fi
}

# --- scenario 1: .knightwatch/siblings present → uses that allowlist ---
echo "  scenario 1: .knightwatch/siblings as the allowlist..."
SELF_REPO=$(make_self_repo yes "acme/foo")
saved_repos=("${REPOS[@]}")
REPOS=("acme/self" "acme/foo" "acme/bar")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
REPOS=("${saved_repos[@]}")
assert_contains "scenario 1: header full" "# coverage: full" "$OUT"
assert_contains "scenario 1: foo included" "acme/foo included .siblings/acme/foo" "$OUT"
# bar is in REPOS + SOURCE_PATHS but NOT in .knightwatch/siblings → named as an allowlist
# exclusion (the review header and status page report it), never searched, not a gap.
assert_contains "scenario 1: bar named as excluded by allowlist" "acme/bar excluded allowlist" "$OUT"
assert_not_contains "scenario 1: bar never searched" "acme/bar included" "$OUT"

# --- scenario 1b: a cross-owner sibling only for the operator's own owners ---
# A repo's owner writes its .knightwatch/siblings, so an outside owner naming
# the operator's repo would copy that source into its review, and on a public
# repo into a posted comment.
echo "  scenario 1b: outside owner cannot name another owner's repo..."
saved_repos=("${REPOS[@]}")
REPOS=("outsider/self" "acme/foo")
COMPLEXITY_OWNERS=(acme)
OUT=$(stage_search_roots "outsider/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 1b: outsider's cross-owner sibling excluded" "acme/foo excluded operator" "$OUT"
assert_not_contains "scenario 1b: outsider never searches it" "acme/foo included" "$OUT"
COMPLEXITY_OWNERS=(outsider)
OUT=$(stage_search_roots "outsider/self" "$SELF_REPO" "origin/main")
REPOS=("${saved_repos[@]}")
assert_contains "scenario 1b: an operator owner may name it" "acme/foo included .siblings/acme/foo" "$OUT"
# GitHub owners are case-insensitive: a differently-cased same owner is not foreign.
OUT=$(stage_search_roots "Acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 1b: same owner in another case" "acme/foo included .siblings/acme/foo" "$OUT"

# --- scenario 2: .knightwatch/siblings absent → no siblings ---
# An un-onboarded repo must not search other tracked repos: that would quote
# one repo's code in another's review.
echo "  scenario 2: absent .knightwatch/siblings searches no sibling..."
SELF_REPO=$(make_self_repo no)
saved_repos=("${REPOS[@]}")
REPOS=("acme/self" "acme/foo" "acme/bar")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 2: header same-repo-only" "same-repo-only" "$OUT"
assert_not_contains "scenario 2: nothing included" " included " "$OUT"
assert_contains "scenario 2: foo named as excluded" "acme/foo excluded allowlist" "$OUT"
assert_contains "scenario 2: bar named as excluded" "acme/bar excluded allowlist" "$OUT"

# acme/optout is listed but set to "" in SOURCE_PATHS: the operator excluding
# it, not a gap.
SOURCE_PATHS["acme/optout"]=""
REPOS=("acme/self" "acme/foo" "acme/optout")
SELF_REPO=$(make_self_repo yes "acme/foo
acme/optout")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
REPOS=("${saved_repos[@]}")
assert_contains "scenario 2: optout excluded by operator" "acme/optout excluded operator" "$OUT"
assert_contains "scenario 2: foo included" "acme/foo included .siblings/acme/foo" "$OUT"

# --- scenario 3: missing on-disk checkout ---
echo "  scenario 3: missing on-disk checkout..."
SELF_REPO=$(make_self_repo yes "acme/foo
acme/qux")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 3: header partial" "# coverage: partial" "$OUT"
assert_contains "scenario 3: foo included" "acme/foo included .siblings/acme/foo" "$OUT"
assert_contains "scenario 3: qux missing, with why" "acme/qux missing no-checkout" "$OUT"

# --- scenario 4: empty .knightwatch/siblings → no siblings ---
echo "  scenario 4: empty .knightwatch/siblings → no siblings..."
SELF_REPO=$(make_self_repo yes "")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 4: header same-repo-only" "same-repo-only" "$OUT"

# --- scenario 5: comments + blank lines in .knightwatch/siblings ---
echo "  scenario 5: comments and blank lines ignored..."
SELF_REPO=$(make_self_repo yes "# this is the sibling we use
acme/foo

# acme/bar — disabled while migrating
")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 5: foo included" "acme/foo included .siblings/acme/foo" "$OUT"
assert_not_contains "scenario 5: bar not included" "acme/bar included" "$OUT"
assert_contains "scenario 5: bar named as excluded" "acme/bar excluded allowlist" "$OUT"

# --- scenario 6: declared sibling without SOURCE_PATHS entry ----------
# Bot Finding 1 PR #29: a declared sibling that the operator hasn't
# wired into SOURCE_PATHS used to be silently dropped (continue), so
# the user couldn't tell the worker had ignored their declaration.
# Now classifies as `missing` so it surfaces in coverage.
echo "  scenario 6: declared sibling without SOURCE_PATHS entry → missing..."
SELF_REPO=$(make_self_repo yes "acme/foo
acme/never-configured")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 6: header partial" "# coverage: partial" "$OUT"
assert_contains "scenario 6: foo included" "acme/foo included .siblings/acme/foo" "$OUT"
assert_contains "scenario 6: never-configured missing, with why" "acme/never-configured missing no-source-path" "$OUT"

# --- scenario 7: knightwatch-config ERROR propagates as non-zero rc ---
# When read_knightwatch_file returns ERROR (rc 2 — bad base ref), the
# caller must NOT read it as absent — that would silently review with
# the wrong sibling set and no operator signal. Instead
# stage_search_roots returns non-zero so its caller can abort loud.
echo "  scenario 7: ERROR from knightwatch-config propagates → non-zero rc..."
SELF_REPO=$(make_self_repo no)  # workdir exists, but we'll pass a bad branch name
saved_repos=("${REPOS[@]}")
REPOS=("acme/self" "acme/foo")
if stage_search_roots "acme/self" "$SELF_REPO" "nonexistent-branch" >/dev/null 2>&1; then
    echo "FAIL: stage_search_roots should return non-zero on knightwatch-config ERROR"
    exit 1
fi
REPOS=("${saved_repos[@]}")

# --- scenario 8: source dir exists but isn't a git repo → missing -----
# Single-owner search-roots contract: stage_search_roots can't classify
# a source as `included` if materialize_sibling_symlinks couldn't pin a
# HEAD SHA on it. `git rev-parse HEAD` fails on a non-git source, so the
# materializer would abort — but the prior contract said "full" coverage
# anyway, so specialists searched empty content
# while the bot reported the sibling as covered. cncorp/plow#37 review 1
# finding 1 (Bug-Class-Recurrence). Stage it as `missing` instead.
echo "  scenario 8: non-git source dir → missing (search-roots/materialize agreement)..."
mkdir -p "$TMPDIR/repos/notgit"
echo "would-leak" > "$TMPDIR/repos/notgit/file.py"
SOURCE_PATHS["acme/notgit"]="$TMPDIR/repos/notgit"
SELF_REPO=$(make_self_repo yes "acme/foo
acme/notgit")
saved_repos=("${REPOS[@]}")
REPOS=("acme/self" "acme/foo" "acme/notgit")
OUT=$(stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
REPOS=("${saved_repos[@]}")
assert_contains "scenario 8: header partial" "# coverage: partial" "$OUT"
assert_contains "scenario 8: foo included"    "acme/foo included .siblings/acme/foo" "$OUT"
assert_contains "scenario 8: notgit missing"  "acme/notgit missing no-checkout" "$OUT"
# Critically — must NOT mark notgit as included. That's the bug.
if printf '%s' "$OUT" | grep -q "acme/notgit included"; then
    echo "FAIL: scenario 8 — non-git source classified as included; coverage will misreport"
    exit 1
fi

# --- scenario 9: sibling owned by another uid is still included ------
# GIT_TEST_ASSUME_DIFFERENT_OWNER makes git treat every repo as owned by
# someone else — the exact condition a root reviewer hits on the uid-1000
# /kwr bind mount (git 2.35+ "dubious ownership"). Every sibling on wakeup
# classified as `missing` because of it.
# The PR clone itself is the reviewer's own (root-owned) — exempt it via
# env config so only the sibling trips the check, as in production.
echo "  scenario 9: sibling owned by another uid → still included..."
SELF_REPO=$(make_self_repo yes "acme/foo")
OUT=$(GIT_TEST_ASSUME_DIFFERENT_OWNER=1 GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="$SELF_REPO" \
    stage_search_roots "acme/self" "$SELF_REPO" "origin/main")
assert_contains "scenario 9: foo included under different-owner git" "acme/foo included .siblings/acme/foo" "$OUT"

echo "  PASS (9 scenarios: knightwatch-allowlist, absent-means-none, missing-on-disk, empty-allowlist, comments, declared-but-unconfigured, error-propagation, non-git-source-missing, different-owner-included)"
