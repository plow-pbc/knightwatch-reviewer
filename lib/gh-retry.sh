#!/bin/bash
# Retry transient GitHub network blips around `gh api`.
#
# The bakeoff walks hundreds of commit/PR fetches per run across ~17 active
# repos; a single transient TLS-handshake / i-o timeout among them would
# otherwise tip the whole run to PARTIAL (exit 1) via fetch_failures (see
# specialist-bakeoff.sh). Real failures — 4xx, primary rate-limit, or a
# timeout that persists past the budget — fall through unretried so the
# caller's existing fail-loud accounting still fires.
#
# Usage: call `gh` normally — sourcing this file makes every call go through
#        gh_retry below. `command gh` reaches the binary un-intercepted;
#        gh_quota_report's probe uses `timeout <n> gh api rate_limit`, which
#        execs the binary too and additionally bounds it.
# Env:   GH_API_RETRY_MAX   (default 3)  total attempts (initial + retries)
#        GH_API_RETRY_DELAY (default 2)  base backoff seconds, ×attempt number

# Transient = the connection never cleanly completed; safe to retry. Anchored on
# the Go net/http + gh strings seen on the wire (the observed failure was
# "net/http: TLS handshake timeout"; 5xx and connection-level drops join it).
GH_API_TRANSIENT_RE='TLS handshake timeout|i/o timeout|connection reset|connection refused|unexpected EOF|: EOF|HTTP 5[0-9][0-9]'

# Rate-limit signature. NOT added to GH_API_TRANSIENT_RE: retrying in-process is
# exactly the wrong response — the fix is to stop calling fleet-wide, which
# gh_note_rate_limit does by stamping the pause review-loop.sh gates each tick.
# Both the primary and secondary limits surface as 403 with this wording; the
# classification is the throttled response's headers, not text (gh_limit_headers).
GH_API_RATE_LIMIT_RE='rate limit exceeded|secondary rate limit'

# state-io.sh carries gh_note_rate_limit + the pause helpers. Acyclic: state-io
# sources nothing, and it only defines functions, so a re-source by a caller
# that already has it is a no-op.
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/state-io.sh"

# The entrypoint's real stderr, saved once, at THE SEAM every gh caller already
# sources. Rate-limit diagnostics write here instead of fd 2 because the busiest
# callers run `gh … 2>"$errfile"` and re-emit only the first 400 bytes — gh's 403
# text is ~300 of those, so the endpoint line and the primary/secondary
# classifier were truncated off mid-timestamp: 1001 lines/day reached poll.log
# and ZERO reached the journal. A caller's `2>` rebinds fd 2 for its own
# subprocess only; this fd is immune.
#
# NOT exported, and that is what keeps it correct rather than guarded. An
# exported descriptor crosses every process boundary while the descriptor itself
# only crosses the ones that preserve it — lib/pipeline.py's subprocess.Popen
# passes the full environment with close_fds defaulting to True, so its child
# would see GH_DIAG_FD=N with fd N closed, and a FAILED redirection means bash
# never runs the command, silently skipping the fleet-wide pause. Process-local,
# that state cannot exist: every process that sources this file dups its OWN
# stderr, and one that doesn't never reads the variable. Consumers still spell it
# ${GH_DIAG_FD:-2}: a failed redirection means bash never runs the command, so
# an unset variable here would silently skip publishing the fleet-wide pause.
if [ -z "${GH_DIAG_FD:-}" ]; then
    exec {GH_DIAG_FD}>&2
fi

# gh_retry takes a FULL gh argv (`pr view …`, `repo view …`, `api …`), not just
# an api path. The rate-limit pause is only as good as its coverage, and the
# hardcoded `gh api` left the highest-volume reads outside it: `gh pr view` runs
# per worker and `gh pr list` per repo, both on GraphQL — the loaded bucket — so
# a 403 there aborted the caller without ever stamping the pause, and the next
# tick walked straight back into the throttle.
gh_retry() {
    # Short-circuit while the pause is active. The per-loop gates stop a producer
    # at its next queue boundary, but work already inside a boundary (an inner
    # loop, a helper that makes several calls) still reached the wire — so the
    # tick that TRIPPED the limit kept feeding it. Refusing here makes "stop
    # calling" a property of the seam rather than of remembering to gate, and
    # callers get the same non-zero a throttled call would have returned.
    gh_pause_active && return 1
    # Drain the window HERE, for the same reason it is filled here: every gh call
    # in the repo routes through this function, so one call site covers every
    # producer — container and host — by construction. The five entrypoint calls
    # this replaces had to be held in sync by a source-shape test, which was the
    # tell that the ownership sat in the wrong place. Self-throttled by its own
    # stamp file, so the hot path pays a stat and an integer compare, not a probe.
    #
    # BEFORE the attempt, not after a successful one, and that ordering is
    # load-bearing rather than stylistic. The probe is bounded at 15s
    # (GH_RATE_LIMIT_PROBE_SECS), so on the success path it sat between a
    # GitHub-side side effect and the caller's record of it: a worker timeout
    # landing in that window leaves `gh pr comment` posted but GH_POSTED false,
    # so the run reads as never-author-visible and the next tick reviews and
    # posts it AGAIN. Same shape for the poller's seen-state after a successful
    # trigger creation. Cancellation now precedes the side effect instead of
    # splitting it from its bookkeeping, and the attempt is still attributable
    # because gh_tally_call appends below.
    #
    # NOT stdout — that is the API result the caller captures — and not bare fd 2
    # either, for the errfile-truncation reason above. `|| true` because callers
    # run set -e and a headroom line is never worth aborting a call over.
    gh_quota_report >&"${GH_DIAG_FD:-2}" || true
    local attempt=1 max="${GH_API_RETRY_MAX:-3}" base="${GH_API_RETRY_DELAY:-2}"
    local errfile tracefile out rc=1
    errfile=$(mktemp); tracefile=$(mktemp)
    while :; do
        # Re-check INSIDE the loop. The pause is fleet-wide, and two windows open
        # between the check above and the wire: the quota report's probe, bounded
        # at 15s, and each retry's backoff sleep. A sibling publishing in either
        # one has to stop this call too — otherwise the very tick that tripped the
        # limit keeps feeding it, which is what the seam-level refusal exists to
        # prevent.
        gh_pause_active && break
        # Tally every ATTEMPT — a retry is another real request against the same
        # budget, so counting calls instead would under-report the hot paths.
        gh_tally_call "$@"
        # GH_DEBUG=api traces each response's headers to stderr; it is the only
        # way to keep the throttled response's own rate-limit headers, and
        # stdout (the API result callers parse) is untouched by it. The trace is
        # trimmed as it is written, so a worker killed mid-call leaves no
        # response body in the durable $TMPDIR. Opened with exec so $! names the
        # trim (gh is external), then closed and waited so it has finished.
        if out=$(exec 2> >(gh_trim_trace >"$tracefile"); GH_DEBUG=api command gh "$@"; rc=$?; exec 2>&-; wait $!; exit "$rc"); then
            gh_strip_trace <"$tracefile" >&2   # preserve any success-time gh warnings
            printf '%s' "$out"
            rc=0
            break
        else
            rc=$?                       # capture in else: $? after a bare `fi` is 0, not gh's exit
        fi
        gh_strip_trace <"$tracefile" >"$errfile"
        cat "$errfile" >&2              # surface the failure to the caller's log
        # Rate limited → diagnose + pause the fleet, then give up immediately
        # (below) rather than burning this call's remaining attempts against a
        # token GitHub has just told us to stop using.
        if grep -qiE "$GH_API_RATE_LIMIT_RE" "$errfile"; then
            # Name the endpoint. Every gh call in the repo routes through this
            # function, so logging here covers every call site by construction.
            # It earns the line because the raw 403 reached NO log: the busiest
            # callers capture gh's stderr into their own errfile
            # (is_trusted_repo_author, fetch_issue_comments), so identifying which
            # call tripped a limit meant reading journald on the host and
            # orchestrator.log in the containers and correlating by timestamp.
            # First three argv words only — enough to identify the endpoint,
            # narrow enough that a `--body` payload can never spill into a log.
            # `|| true` because log() returns tee's status and this sits in
            # command position on a path that inherits the caller's errexit
            # (lib/replay.sh runs set -euo pipefail); an unwritable LOG_FILE must
            # not abort before gh_note_rate_limit publishes the pause.
            log "gh rate-limited on \`gh $1 ${2:-} ${3:-}\` — $(head -c 160 "$errfile" | tr '\n' ' ')" >&"${GH_DIAG_FD:-2}" || true
            # NOT this function's stdout: that is the API result its callers
            # capture (`perm=$(gh_api_retry …)`), so a diagnostic there would be
            # read back as a permission string. And NOT bare fd 2 either — the
            # busiest callers redirect their own fd 2 into an errfile and re-emit
            # only its first 400 bytes, which truncated both these lines out of
            # the journal (see the GH_DIAG_FD block above). log()'s LOG_FILE
            # tee is unaffected by either choice.
            gh_note_rate_limit $(gh_limit_headers <"$tracefile") >&"${GH_DIAG_FD:-2}"
            break
        fi
        # Never retry a call that CREATES something. Widening this wrapper from
        # `gh api` to any gh argv made every non-idempotent subcommand retryable,
        # with nothing but remembering GH_API_RETRY_MAX=1 standing between a
        # transient blip and a duplicate public comment. A 5xx/reset can follow a
        # request the server already applied, so retrying a create double-posts.
        # This refuses the RETRY, not the call: the rate-limit branch above has
        # already run, so a throttled write still stamps the pause.
        # Two argv shapes, because the repo writes both ways: the subcommand form
        # (`gh pr comment`) and — at two of the three create sites, via the api
        # shim — `gh api <path> --method POST`. Matching only the first two words
        # would leave the form most likely to grow a new caller unprotected while
        # reading as covered. PATCH/DELETE stay retryable: both existing uses
        # address an existing comment id, so a repeat is idempotent.
        if grep -qE '^(pr (comment|create|review)|issue (comment|create)|release create)$' <<<"$1 $2" \
           || grep -qE -- '(--method[ =]|-X[ =]?)(POST|PUT)' <<<"$*"; then
            break
        fi
        # Out of budget, or not a transient network blip → give up with real rc.
        if [ "$attempt" -ge "$max" ] || ! grep -qiE "$GH_API_TRANSIENT_RE" "$errfile"; then
            break
        fi
        sleep "$(( base * attempt ))"
        attempt=$(( attempt + 1 ))
    done
    rm -f "$errfile" "$tracefile"
    return "$rc"
}

# Trim a GH_DEBUG=api trace as gh writes it: keep each "* Request at" marker,
# that response's rate-limit headers, and gh's own messages; drop request and
# response bodies and the "[git …]" echoes GH_DEBUG also turns on. gh closes
# every trace with "* Request took", connection failures included.
gh_trim_trace() {
    awk '/^\* Request at /{t=1; print; fflush(); next}
         /^\* Request took /{t=0; next}
         t{if (tolower($0) ~ /^< (x-ratelimit-|retry-after:)/) {print; fflush()}; next}
         !/^\[git /{print; fflush()}'
}

# gh's own stderr from a trimmed trace.
gh_strip_trace() { awk '!/^\* Request at / && !/^< /'; }

# "remaining reset retry-after resource" from the LAST response in a trimmed
# trace (a paginated call's last page is the one that failed); "-" for a header
# that response did not carry.
gh_limit_headers() {
    awk 'BEGIN{n=split("x-ratelimit-remaining: x-ratelimit-reset: retry-after: x-ratelimit-resource:", k)}
         /^\* Request at /{delete h}
         /^< /{v=$3; sub(/\r$/, "", v); h[tolower($2)]=v}
         END{for (i=1; i<=n; i++) printf "%s%s", (h[k[i]]==""?"-":h[k[i]]), (i<n?" ":"\n")}'
}

# THE seam. Defining `gh` as a function makes every call site in every script
# that sources this file routed by construction — no per-call-site edits, no
# allowlist, no test that greps for stragglers. That whole class of finding
# ("this call bypasses the wrapper") disappears: there is nothing left to bypass.
# `command gh` above is what keeps it from recursing into itself;
# gh_quota_report's probe gets the same effect from `timeout … gh`, which
# execs the binary rather than re-entering this function.
gh() { gh_retry "$@"; }
