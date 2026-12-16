#!/usr/bin/env bash
# Coverage-state seam for cross-repo grep — whitelist-only.
#
# stage_search_roots is the single worker-owned helper that classifies
# every sibling repo from the SOURCE_PATHS whitelist into one of two
# explicit statuses, builds the .codex-scratch/search-roots.md content,
# and returns it on stdout. The dead-code-search and consumers prompts
# read this content as the sole source of truth for "which siblings
# did we cover, and why?". No silent coverage loss, no per-prompt
# rediscovery.
#
# Trust model: SOURCE_PATHS in repos.conf is the operator's checkout
# layout (which slugs map to which on-disk paths). The PER-REPO sibling
# allowlist now lives in each repo's .knightwatch/siblings file, read
# from the base branch only via lib/knightwatch-config.sh. PR-head
# edits to .knightwatch/siblings don't take effect until merged. An
# absent file is an empty allowlist: a repo searches no sibling until it
# names one, so onboarding a repo can never expose another repo's code.
#
# Per-sibling status:
#   included      — slug in SOURCE_PATHS AND its checkout exists on
#                   disk AND the checkout is a git repo (the
#                   materializer needs an enumerable HEAD). The
#                   .siblings/<slug> path is the workdir-relative
#                   directory the materializer (sibling-symlinks.sh)
#                   populates after this helper runs.
#
#                   A SOURCE_PATHS value may point at a SUBDIRECTORY
#                   of a git repo (an upstream framework's peer set, not
#                   its whole tree). The `included` gate is unchanged —
#                   the subdirectory must exist and `git rev-parse
#                   --git-dir` must succeed from it, which it does
#                   inside any checkout.
#
#   missing       — not searchable on this host, with the reason:
#                   no-source-path (no SOURCE_PATHS entry) or no-checkout
#                   (the directory is absent, or isn't a git repo the
#                   materializer can enumerate). All operator-config gaps
#                   (not a security boundary).
#
#   excluded      — a tracked repo this repo's .knightwatch/siblings
#                   leaves out (reason: allowlist), or one the operator
#                   set to "" in SOURCE_PATHS or that sits under another
#                   owner outside COMPLEXITY_OWNERS (reason: operator). Intended, not a gap,
#                   so it doesn't count toward the coverage header; it is
#                   listed so the review header and status page can name
#                   every repo that wasn't searched, and why.
#
# Output format:
#   # coverage: full | partial | same-repo-only
#   <repo-slug> included .siblings/<repo-slug>
#   <repo-slug> missing no-source-path|no-checkout
#   <repo-slug> excluded allowlist|operator
#   ...
#
# coverage: full           — every sibling with a SOURCE_PATHS entry has its checkout on disk
# coverage: same-repo-only — zero whitelisted siblings, OR none have their checkouts on disk
# coverage: partial        — at least one included AND at least one missing

# shellcheck source=git-safe-root.sh
. "$(dirname "${BASH_SOURCE[0]}")/git-safe-root.sh"

source_path_searchable() {
    local path="$1"
    [ -d "$path" ] &&
        git -c safe.directory="$(git_safe_root "$path")" -C "$path" rev-parse --git-dir >/dev/null 2>&1
}

stage_search_roots() {
    local repo="$1" repo_dir="$2" base_ref="$3"
    local sibling_repo sibling_path sibling_owner repo_owner
    local body=""
    local included=0 missing=0
    local sibling_list

    # The sibling allowlist is .knightwatch/siblings at <base_ref>, a SHA
    # pinned upstream BEFORE `just test` ran (so PR-controlled mid-test
    # ref-rewrites can't redirect this read). Absent reads as empty.
    local siblings=() excluded=""
    sibling_list=$(read_knightwatch_file "$repo_dir" "$base_ref" "siblings")
    case $? in
        0) ;;
        1) sibling_list="" ;;
        *)
            # ERROR: knightwatch-config helper had a real failure (missing
            # base ref, corrupt object store, etc.). Fail loud rather than
            # misread as ABSENT.
            echo "search-roots: knightwatch-config error reading siblings for $repo" >&2
            return 2
            ;;
    esac
    # Parse line-by-line, ignore blanks + # comments.
    while IFS= read -r line; do
        line="${line%%#*}"           # strip inline comments
        line="${line//[[:space:]]/}" # strip whitespace
        [ -z "$line" ] && continue
        siblings+=("$line")
    done <<< "$sibling_list"
    for sibling_repo in "${REPOS[@]}"; do
        [ "$sibling_repo" = "$repo" ] && continue
        [[ " ${siblings[*]} " == *" $sibling_repo "* ]] || excluded+="$sibling_repo excluded allowlist"$'\n'
    done

    for sibling_repo in "${siblings[@]}"; do
        [ "$sibling_repo" = "$repo" ] && continue
        # A key set to "" is the operator excluding that repo from search on
        # purpose (no clone to grep, or not ours to expose) — not a gap.
        if [ -n "${SOURCE_PATHS[$sibling_repo]+set}" ] && [ -z "${SOURCE_PATHS[$sibling_repo]}" ]; then
            excluded+="$sibling_repo excluded operator"$'\n'
            continue
        fi
        # The repo's owner writes .knightwatch/siblings, so only the operator's
        # own owners may name another owner's repo; anyone else naming one
        # would get its source copied into their review.
        sibling_owner=${sibling_repo%%/*} repo_owner=${repo%%/*}
        if [ "${sibling_owner,,}" != "${repo_owner,,}" ] \
                && ! is_operator_repo "$repo"; then
            excluded+="$sibling_repo excluded operator"$'\n'
            continue
        fi
        sibling_path="${SOURCE_PATHS[$sibling_repo]:-}"
        # Three ways a declared sibling can be unavailable, all classified
        # as `missing` so the user sees them in coverage instead of as
        # silent drops:
        #   (a) operator has no SOURCE_PATHS entry — they haven't told us
        #       where to find it on this host
        #   (b) entry exists but the checkout directory is absent on disk
        #   (c) entry + dir exist but it isn't a git repo (corrupt clone,
        #       raw download, operator misconfig) — the materializer
        #       requires a git repo to pin a HEAD snapshot, so without
        #       this gate the coverage marker would say "full" while
        #       specialists searched a tree the materializer couldn't
        #       even enumerate. (Mechanism details belong in
        #       lib/sibling-symlinks.sh; this comment just notes what
        #       this gate is preventing.)
        # Cases (a)+(b) are operator-config gaps (NOT a security boundary).
        # Case (c) is what cncorp/plow#37 review 1 caught — the second
        # half of the BCR finding. Single-owner contract: if it can't
        # be searched, it isn't included.
        if [ -z "$sibling_path" ]; then
            body+="$sibling_repo missing no-source-path"$'\n'
            missing=$((missing + 1))
            continue
        fi
        # The sibling mount is read-only and operator-owned; the reviewer runs
        # as root, so git's dubious-ownership check (2.35+) rejects it. Scope the
        # exemption to this one repo — never global, never '*', which would
        # also cover PR clones. It names the REPOSITORY ROOT rather than
        # $sibling_path: for a SUBTREE sibling those differ and git checks the
        # root, so scoping to the subtree left every upstream subtree `missing`.
        if ! source_path_searchable "$sibling_path"; then
            body+="$sibling_repo missing no-checkout"$'\n'
            missing=$((missing + 1))
            continue
        fi
        body+="$sibling_repo included .siblings/$sibling_repo"$'\n'
        included=$((included + 1))
    done

    local total=$((included + missing))
    local header
    if [ "$total" -eq 0 ]; then
        header="# coverage: same-repo-only — no siblings in scope"
    elif [ "$included" -eq "$total" ]; then
        header="# coverage: full"
    elif [ "$included" -eq 0 ]; then
        header="# coverage: same-repo-only — included=0 missing=$missing"
    else
        header="# coverage: partial — included=$included missing=$missing"
    fi
    printf '%s\n%s%s' "$header" "$body" "$excluded"
}
