#!/usr/bin/env bash
_AUTH_LIB_DIR="${REVIEWER_LIB_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)}"
. "$_AUTH_LIB_DIR/github-app.sh"
# Author-trust gating. Trust is "has push access" — `admin`, `write`, or
# `maintain` from the collaborators API. Two entry points, split by what the
# caller does with the answer:
#
#   is_trusted_repo_author_live — ACTING gates. The caller is about to take an
#     irreversible action on the strength of the verdict: mirror canonical
#     `.env*` into a workdir that then runs PR-supplied `just test`; stage a
#     comment's verbatim prose for the codex pipeline (started with
#     --dangerously-bypass-approvals-and-sandbox); submit a GitHub approval;
#     apply a rule to the shared corpus. These fire long after the dispatcher
#     ran, so a cached verdict answers "did they have access THEN", not "may
#     this happen NOW".
#
#   is_allowlisted_author — ADMISSION only, and no API call at all: the
#     operator's standing vouch, read from the manifest. It admits a PR for
#     reading and grants no capability, so it is deliberately absent from
#     every acting gate below.
#
#   is_trusted_repo_author — ENUMERATION only. The caller is deciding whether a
#     PR is worth looking at, and the acting gate behind it re-checks live. One
#     uncached call per PR per tick per container is what tripped GitHub's
#     secondary limit (#233) — the whole reason the cache exists.
#
# Deliberately NOT a list of call sites. Three consecutive review rounds found
# this header's hand-maintained enumerations stale — the enumeration was the
# defect, not any one instance of it. RT8 in
# lib/tests/orchestrator-skip-smoke.sh is the enumerable source of truth: it is
# executable and fails when a gate moves.
#
# TRI-STATE by exit code (the 2>/dev/null swallow used to make a 403
# rate-limit indistinguishable from "untrusted", silently skipping a
# genuinely-trusted author while throttled):
#   0 — trusted        : clean 200 + a push role (admin/write/maintain)
#   1 — untrusted      : DEFINITIVELY not — clean 200 + non-push role, or a
#                        404 non-collaborator (also: empty user)
#   2 — unverifiable, RETRYABLE — a transient 403 (rate limit), 5xx, network,
#                        an active fleet pause, or any other non-zero gh exit
#   3 — unverifiable, PERMANENT  — the structural 403: this token cannot query
#                        this repo's collaborators AT ALL, for any subject, so
#                        no amount of waiting will produce an answer (#275)
#
# 2 and 3 are both NON-ANSWERS. Callers group them by the question they are
# actually asking, and the two groupings differ:
#
#   "Should I wait?"  groups 3 with 1 — there is nothing to wait for. Deferring
#                     on 3 is the permanent deadlock #275 filed: the trigger is
#                     never consumed and never expires.
#   "Did we verify?"  groups 3 with 2 — neither established push access. A
#                     caller that reports COMPLETENESS (lib/pr-comments.sh)
#                     must count both, or it renders a thread as complete when
#                     it silently dropped the one reply that was in it.
#
# Collapsing 3 into 1 loses the second distinction; collapsing it into 2
# restores the deadlock. That is why it is its own code rather than either.
# Callers that only branch trusted/untrusted treat 2 as falsy → fail closed.
# rc=2 is never a verdict, so a caller that branches on it explicitly picks one
# of three dispositions — DEFER (an unverifiable lookup must not drop a trusted
# author's PR), fail CLOSED (an execution gate only grants capability), or leave
# the item unseen to retry — and says which at its own call site. Not listed
# here, for the reason given above.
#
# Reuses gh_api_retry: it bounded-retries 5xx/network but intentionally NOT
# 403 — exactly the "transient couldn't-verify vs definitive" split here.
_AUTH_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$_AUTH_LIB_DIR/gh-retry.sh"  # defines gh() — the rate-limit seam

# is_bot_account LOGIN → 0 when the login is a bot/automation account.
#
# One owner for a policy three authorization-adjacent paths consult: the
# no-push-access notice (review.sh) must not address a bot that cannot act on
# it, and the approve/memorize pollers must not honour a command from one. The
# three had drifted into separate copies of the same case pattern.
is_bot_account() {
    case "$1" in
        app/*|*"[bot]"|"Copilot"|"copilot") return 0 ;;
        *) return 1 ;;
    esac
}

# is_allowlisted_author REPO LOGIN → 0 when the manifest carries a STANDING
# VOUCH for this author on this repo.
#
# Not a third trust level. It is the operator making, once and in config, the
# statement a maintainer otherwise types per PR as /<prefix>-review — so it
# admits a PR for READING and never for running. Every capability gate stays on
# live push access: the .env mirror + `just test`, approval submission, corpus
# memorize, and vouching for someone ELSE. auth-smoke.sh fences that split.
#
# Binary, not tri-state, on purpose: this reads config already in memory, so
# there is no "couldn't verify" outcome to defer on. It is also free, which is
# why callers consult it BEFORE the permission API — an allowlisted author is
# still reviewed while the collaborators endpoint is throttling, where the
# tri-state check would defer.
#
# TRUSTED_AUTHORS is keyed by "owner/repo" (that repo only) or bare "owner"
# (every repo under it); values are whitespace-separated logins, compared
# case-insensitively because GitHub logins are. Operator-owned by construction:
# the manifest lives outside every reviewed repo, so no PR can allowlist its
# own author the way an in-repo file could.
is_allowlisted_author() {
    # An App author arrives as `app/<slug>` (pr-enumerate.sh, gh pr view); the
    # manifest may name it that way or by bare slug, the form GitHub shows on
    # its PRs. Only the author side is stripped: an `app/<slug>` entry never
    # admits a same-named human.
    local repo="$1" login="${2,,}" key entry
    [ -n "$login" ] || return 1
    # Ask before reading. `${arr[$k]:-}` on an UNDECLARED name is arithmetic-
    # evaluated (bash reads the subscript as an index expression), so a repo
    # slug there dies under `set -u` before the :- default can apply. The
    # manifest loader pre-declares the array; this keeps auth.sh usable
    # standalone, where "no manifest" simply means "nobody is allowlisted".
    declare -p TRUSTED_AUTHORS >/dev/null 2>&1 || return 1
    for key in "$repo" "${repo%%/*}"; do
        entry="${TRUSTED_AUTHORS[$key]:-}"
        # Padded containment rather than word-splitting: the split form would
        # glob-expand a manifest value against the cwd. Newlines/tabs are
        # folded first so a multi-line quoted entry still matches, and the
        # padding is what keeps `jean` from matching `jeanjacintho`.
        entry="${entry//[$'\t\n\r']/ }"
        case " ${entry,,} " in *" $login "*|*" ${login#app/} "*) return 0 ;; esac
    done
    return 1
}

# The LIVE admission check — one API call, never cached. Every caller about to
# ACT on trust uses this: mirroring canonical .env* into a workdir, executing
# PR-supplied `just test`, submitting an approval. The worker runs up to ~40 min
# behind the dispatcher that warmed the cache (reviews serialize on a per-repo
# test lock), so a collaborator revoked inside that window would otherwise still
# clear the gate that runs their code. One owner for the tri-state contract.
# Also sets TRUST_PERMISSION to the role on a clean 200 (empty on any other
# outcome), so a caller can tell admin from write without a second lookup.
is_trusted_repo_author_live() {
    local repo="$1" user="$2"
    local perm err rc errfile
    TRUST_PERMISSION=""
    # Capture stdout (role), stderr (gh's error text), and the real exit code
    # separately — no 2>/dev/null, so a 403/5xx is a non-zero rc we can read,
    # not an empty body masquerading as untrusted. gh_api_retry routes gh's
    # error text to stderr, so the 404 marker lives in $err on the fail path.
    errfile=$(mktemp)
    perm=$(gh api "repos/$repo/collaborators/$user/permission" --jq '.permission' 2>"$errfile"); rc=$?
    err=$(cat "$errfile"); rm -f "$errfile"
    if [ "$rc" -ne 0 ]; then
        # Non-zero gh exit. A genuine non-collaborator returns 404 with a
        # "Not Found"/HTTP 404 message → DEFINITIVELY untrusted. Any other
        # failure (403 rate-limit, 5xx, network) → indeterminate, defer.
        case "$err" in
            *"HTTP 404"*|*"Not Found"*) return 1 ;;
            # The PERMANENT non-answer (rc=3 above). GitHub refuses this
            # endpoint to any caller without push on the repo, whatever the
            # subject — the repo OWNER included — so it can never clear by
            # waiting. Read as retryable it deadlocked every re-review trigger
            # on a repo onboarded via TRUSTED_AUTHORS (#275). Disjoint by
            # wording from the rate-limit 403 (#233), which is genuinely
            # retryable — GH_API_RATE_LIMIT_RE in lib/gh-retry.sh owns that one.
            *"Must have push access to view collaborator permission"*) return 3 ;;
        esac
        return 2
    fi
    # Clean 200. A push role is trusted; any other role is definitively not.
    TRUST_PERMISSION="$perm"
    case "$perm" in
        admin|write|maintain) return 0 ;;
        *) return 1 ;;
    esac
}

# Cached wrapper for the ENUMERATION path only. One uncached call per PR per
# tick per container is what tripped GitHub's secondary limit (#233); this
# decides "enqueue this PR", never "run this code" — every acting caller goes
# through is_trusted_repo_author_live above, so a stale verdict here costs at
# most one wasted dispatch that the worker's live check then rejects.
#
# Caches rc=0 ONLY. A cached rc=1 is worse than no cache: poll-pr-actions.sh
# marks a rejected /approve PERMANENTLY seen, so a collaborator promoted after
# one negative lookup would have their approvals silently dropped forever. And
# rc=2 is not a verdict at all — freezing "the API did not answer" would make a
# throttled lookup read as settled, the exact failure this cache exists to end.
# Storing just the timestamp follows: a present, fresh entry means trusted.
is_trusted_repo_author() {
    local repo="$1" user="$2"
    [ -z "$user" ] && return 1
    # One hour, fixed — not an operator knob. It bounds how long a REVOKED
    # collaborator keeps a cached trusted verdict on the enumeration path, where
    # the worst case is one dispatch the worker's live check rejects. The cache
    # is per container, so each hour costs one lookup per author per container;
    # a configurable version would carry a mode (0) that restores the very hot
    # lookup this cache exists to remove.
    local ttl=3600 file key now entry rc
    file=$(trust_cache_file); key="$repo|$user"; now=$(date +%s)
    entry=$(seen_get "$file" "$key" 2>/dev/null || true)
    # A malformed entry (torn write, format change) falls through to a live
    # probe rather than aborting on arithmetic against a non-number.
    case "$entry" in
        ''|*[!0-9]*) ;;
        *) [ "$(( now - entry ))" -lt "$ttl" ] && return 0 ;;
    esac
    is_trusted_repo_author_live "$repo" "$user"; rc=$?
    [ "$rc" -eq 0 ] && seen_set_value "$file" "$key" "$now"
    return "$rc"
}

# just_test_skip_reason JUST_FILE IS_TRUSTED → echoes why `just test` must NOT
# run (empty string = run it). Pure: takes precomputed inputs, no gh calls.
#
# `just test` executes PR-controlled recipes + test code. An untrusted author
# (no push access) must never have their code run — it would execute with the
# reviewer's home-dir read access (~/.ssh, the gh PAT) and network. This holds
# on EVERY path, not just the container/dind one; the host/systemd path used to
# run untrusted tests (without canonical secrets), which still exposed those
# credentials to exfiltration. Trusted authors with a justfile run as before.
just_test_skip_reason() {
    local just_file="$1" is_trusted="$2"
    if [ -z "$just_file" ]; then
        echo "no justfile in repo root"
    elif [ "$is_trusted" != true ]; then
        # Required HERE, not at the top: the no-justfile arm has no author to
        # describe. A default would be an escape hatch beside the seam — omit
        # the arg and you silently get rc=1's wording, in author-visible prose.
        echo "${3?just_test_skip_reason: a denial reason is required for an untrusted author — pass trust_denial_reason \"\$rc\" \"\$repo\"} — PR code is not executed"
    fi
}

# trust_denial_reason RC [REPO] → the human-readable cause behind a non-zero
# verdict, for a log line or an author-visible summary.
#
# One owner for the PHRASE, next to the owner of the CODE, because every
# consumer was hand-writing "no push access" — which only rc=1 establishes.
# Each new consumer re-flattened rc=3 and re-published a claim the lookup never
# made, most visibly telling a repository's OWNER he lacked push access to it
# (#275 for the endpoint, #278 for the sweep). Patching them one at a time is
# what made it recur: a consumer cannot flatten a distinction it never spells,
# so the phrase moved here rather than a fifth site learning to say it right.
#
# Cause only — no remedy. Those genuinely differ per consumer (a maintainer
# vouch unblocks a review but is meaningless to /memorize), so each appends its
# own and none has to re-derive the cause.
trust_denial_reason() {
    case "$1" in
        3) printf 'push access could not be verified — this reviewer has read-only access to %s' "${2:-this repository}" ;;
        2) printf 'push access could not be verified — the permission lookup failed' ;;
        *) printf 'no push access' ;;
    esac
}

# submit_approval REPO PR_NUM BOT_USER PR_AUTHOR APPROVE_BODY SHA — wraps the
# full auto-approve flow that lib/review-one-pr.sh used to inline:
#   - If PR_AUTHOR == BOT_USER, skip the API call (GitHub rejects
#     self-approval with "Can not approve your own pull request"; the
#     resulting GraphQL noise pollutes the journal). Returns 1.
#   - Else POST an APPROVE review bound to SHA (`commit_id`), so a push landing
#     mid-call cannot inherit it. Returns 0 on success, 1 on
#     failure. Failures are logged loud instead of being swallowed by
#     the prior `||`-suppressed call (which used to leave the caller
#     setting APPROVED=true unconditionally).
#
# PR_AUTHOR is passed in (not refetched) so this re-uses the value the
# worker already fetched once at the top of review-one-pr.sh.
# Set the `knightwatch` commit status on <sha>, the verdict a branch rule can
# require. A status write only replaces the latest state, so unlike the create
# calls gh_retry refuses to repeat, it is retried here: a lost final write would
# otherwise strand the head at its earlier state, since the reviewed SHA is not
# reviewed again.
post_knightwatch_status() {
    local repo="$1" sha="$2" state="$3" description="$4" attempt
    for attempt in 1 2 3; do
        github_post "$repo" api "repos/$repo/statuses/$sha" --method POST -f context=knightwatch \
            -f state="$state" -f description="$description" >/dev/null 2>&1 && return 0
        [ "$attempt" -lt 3 ] && sleep "$(( attempt * ${GH_API_RETRY_DELAY:-2} ))"
    done
    log "$repo: knightwatch status '$state' on ${sha:0:7} failed after 3 attempts"
    return 1
}

submit_approval() {
    local repo="$1" pr_num="$2" bot_user="$3" pr_author="$4" body="$5" sha="$6"
    if [ "$pr_author" = "$bot_user" ]; then
        log "Skipping approve on $repo#$pr_num — PR authored by $bot_user (GitHub forbids self-approval)"
        return 1
    fi
    # Via the wrapper: an approve is a content-creating write, so a throttled one
    # must stamp the pause like every other. The create-verb guard covers
    # `--method POST` too, so it is never retried into a duplicate approval.
    if gh api "repos/$repo/pulls/$pr_num/reviews" --method POST -f event=APPROVE \
            -f body="$body" -f commit_id="$sha" 2>&1 >/dev/null; then
        log "Approved $repo#$pr_num ($body)"
        return 0
    fi
    log "$repo#$pr_num: approve of ${sha:0:7} FAILED — see journal; not marking approved"
    return 1
}

# approve_reviewed_head REPO PR_NUM BOT_USER PR_AUTHOR APPROVE_BODY REVIEWED_SHA —
# the worker's auto-approve. A head that moved (or is unreadable) by approval
# time skips the approval: the commit status still lands on REVIEWED_SHA, and
# the new head gets its own review.
approve_reviewed_head() {
    local head
    head=$(gh pr view "$2" --repo "$1" --json headRefOid --jq '.headRefOid' 2>/dev/null)
    if [ "$head" != "$6" ]; then
        log "Skipping approve on $1#$2 — head is ${head:0:7}, reviewed ${6:0:7}"
        return 1
    fi
    submit_approval "$1" "$2" "$3" "$4" "$5" "$6"
}
