#!/usr/bin/env bash
# Smoke for prune_runs (lib/prune-runs.sh): which run dirs the daily retention
# removes, which it keeps, that dry-run removes nothing, and that it refuses
# without a fresh open-PR list.
set -uo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=../prune-runs.sh
. "$PROJECT_ROOT/lib/prune-runs.sh"

T=$(mktemp -d -t prune-runs-smoke-XXXXXX)
trap 'rm -rf "$T"' EXIT
fails=0
check() { if eval "$2"; then echo "  ok: $1"; else echo "  FAIL: $1"; fails=$((fails + 1)); fi; }

OLD=20200101T000000000Z
NEW="$(date -u +%Y%m%dT%H%M%S)000Z"
mkrun() { mkdir -p "$T/runs/$1" && echo x > "$T/runs/$1/run.log"; }
mkrun "o_closed__1__${OLD}__aaaaaaa"          # old, PR closed → removed
mkrun "o_open__2__${OLD}__bbbbbbb"            # old, PR open → kept
mkrun "o_new__5__${NEW}__ccccccc"             # inside the window → kept
mkrun "o_active__6__${OLD}__1111111"          # old, but its PR ran recently → kept
mkrun "o_active__6__${NEW}__2222222"
mkrun "o_ab__3__${OLD}__ddddddd"              # old, a replay's source → kept
mkrun "not-a-run-${OLD}"                      # unparseable → never touched
mkdir -p "$T/replays/ab/o_ab__3__${OLD}__ddddddd" "$T/runs-trash/x__9__${OLD}__eeeeeee"
printf 'o_open__2\n' > "$T/open-prs"

echo "=== dry-run reports and removes nothing ==="
out=$(prune_runs "$T" dry-run)
echo "$out" | sed 's/^/    /'
check "reports one run to remove" '[[ "$out" == *"would remove 1 run dirs"* ]]'
check "names the open PR it keeps" '[[ "$out" == *"open PR o_open__2"* ]]'
check "names the recently active PR it keeps" '[[ "$out" == *"recent run o_active__6"* ]]'
check "names the replay source it keeps" '[[ "$out" == *"replay source o_ab__3"* ]]'
check "dry-run leaves the old closed run" '[ -d "$T/runs/o_closed__1__${OLD}__aaaaaaa" ]'
check "dry-run leaves runs-trash" '[ -d "$T/runs-trash" ]'

echo "=== enforce removes exactly the closed old run and runs-trash ==="
prune_runs "$T" enforce >/dev/null
check "old closed run removed" '[ ! -e "$T/runs/o_closed__1__${OLD}__aaaaaaa" ]'
check "runs-trash removed" '[ ! -e "$T/runs-trash" ]'
check "open PR run kept" '[ -d "$T/runs/o_open__2__${OLD}__bbbbbbb" ]'
check "recent run kept" '[ -d "$T/runs/o_new__5__${NEW}__ccccccc" ]'
check "old run of a recently active PR kept" '[ -d "$T/runs/o_active__6__${OLD}__1111111" ]'
check "replay source kept" '[ -d "$T/runs/o_ab__3__${OLD}__ddddddd" ]'
check "unparseable dir kept" '[ -d "$T/runs/not-a-run-${OLD}" ]'

echo "=== no fresh open-PR list: refuse ==="
mkrun "o_closed__4__${OLD}__fffffff"
touch -d '2 hours ago' "$T/open-prs"
prune_runs "$T" enforce >/dev/null 2>&1; rc=$?
check "stale list returns 1" '[ "$rc" -eq 1 ]'
check "stale list removes nothing" '[ -d "$T/runs/o_closed__4__${OLD}__fffffff" ]'
rm -f "$T/open-prs"
prune_runs "$T" enforce >/dev/null 2>&1; rc=$?
check "missing list returns 1" '[ "$rc" -eq 1 ]'

echo "=== the daily gate: a refusal retries within the hour, a success waits a day ==="
D=$(mktemp -d -t prune-runs-daily-XXXXXX); mkdir -p "$D/runs"
refused=$(run_daily_retention "$D" enforce)
check "refusal is reported" '[[ "$refused" == *"refusing to prune"* ]]'
check "refusal leaves the stamp due again within the hour" \
    '[ -n "$(find "$D/runs-retention.stamp" -mmin +1370)" ]'
touch "$D/open-prs"; touch -d '2 days ago' "$D/runs-retention.stamp"
first=$(run_daily_retention "$D" dry-run); second=$(run_daily_retention "$D" dry-run)
check "a due run reports, the same day's next call is silent" '[[ "$first" == *"runs retention (dry-run)"* ]] && [ -z "$second" ]'
rm -rf "$D"

[ "$fails" -eq 0 ] || { echo "prune-runs smoke: $fails failure(s)"; exit 1; }
echo "prune-runs smoke: all passed"
