#!/usr/bin/env bash
# Publishes knightwatch release v0.1.0-N from origin/main when a binary input
# changed since the highest published release; otherwise exits 0 and does
# nothing. It builds and tests a pinned commit in a temporary worktree and
# tags exactly that commit.
#
#   cli/release.sh [--dry-run [--from REV] [--to REV]]
#
# --dry-run builds and tests but only prints the tag, the target commit, the
# assets and the gh command it would run. --from replaces the last release's
# commit and --to replaces origin/main, to check change detection on any range.
set -euo pipefail

REPO=plow-pbc/knightwatch-reviewer
INPUTS=(cli/src cli/Cargo.toml cli/Cargo.lock prompts lib/pipeline.py lib/prior-art-grep.sh)
dry=false from="" to=""
while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) dry=true ;;
        --from) from="$2"; shift ;;
        --to) to="$2"; shift ;;
        *) echo "usage: $0 [--dry-run [--from REV] [--to REV]]" >&2; exit 2 ;;
    esac
    shift
done
if ! $dry && [ -n "$from$to" ]; then
    echo "release: --from and --to need --dry-run" >&2
    exit 2
fi

cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
git fetch --quiet origin main
target=$(git rev-parse --verify "${to:-origin/main}^{commit}")

last=$(gh release list --repo "$REPO" --limit 1000 --json tagName,isDraft \
    --jq '.[] | select(.isDraft | not) | .tagName' |
    sed -n 's/^v0\.1\.0-\([0-9][0-9]*\)$/\1/p' | sort -n | tail -n 1)
build=$(( ${last:-0} + 1 ))
tag="v0.1.0-$build"

base="$from"
if [ -z "$base" ] && [ -n "$last" ]; then
    git fetch --quiet origin "refs/tags/v0.1.0-$last:refs/tags/v0.1.0-$last"
    base="v0.1.0-$last"
fi
if [ -n "$base" ]; then
    base=$(git rev-parse --verify "$base^{commit}")
    if git diff --quiet "$base" "$target" -- "${INPUTS[@]}"; then
        echo "release: no binary-input change in ${base:0:7}..${target:0:7}; nothing to publish"
        exit 0
    fi
    echo "release: binary inputs changed in ${base:0:7}..${target:0:7}:"
    git diff --name-only "$base" "$target" -- "${INPUTS[@]}" | sed 's/^/  /'
fi

# A deleted release can leave its tag behind; gh would publish onto that tag's
# commit, not the target. The last line is the peeled commit of an annotated tag.
existing=$(git ls-remote --tags origin "refs/tags/$tag" "refs/tags/$tag^{}" | awk 'END { print $1 }')
if [ -n "$existing" ] && [ "$existing" != "$target" ]; then
    echo "release: tag $tag already exists at ${existing:0:7}, not ${target:0:7}; refusing" >&2
    exit 1
fi
if [ "$(uname -sm)" != "Darwin arm64" ]; then
    echo "release: builds only knightwatch-darwin-arm64, on an arm64 Mac" >&2
    exit 1
fi
work=$(mktemp -d)
trap 'git worktree remove --force "$work/src" 2>/dev/null; rm -rf "$work"' EXIT
git worktree add --quiet --detach "$work/src" "$target"
(
    cd "$work/src/cli"
    cargo test --locked --quiet
    KNIGHTWATCH_BUILD_NUMBER=$build cargo build --release --locked --quiet
)
mkdir "$work/out"
cp "$work/src/cli/target/release/knightwatch" "$work/out/knightwatch-darwin-arm64"
version=$("$work/out/knightwatch-darwin-arm64" --version)
if [ "$version" != "knightwatch 0.1.0 ($build)" ]; then
    echo "release: the built binary says '$version'" >&2
    exit 1
fi
printf '{"tag":"%s","build":%d}\n' "$tag" "$build" > "$work/out/latest.json"
(cd "$work/out" && shasum -a 256 knightwatch-darwin-arm64 latest.json > SHA256SUMS)

cmd=(gh release create "$tag" --repo "$REPO" --target "$target"
    --title "knightwatch 0.1.0 ($build)" --notes "Built from $target."
    "$work/out/knightwatch-darwin-arm64" "$work/out/SHA256SUMS" "$work/out/latest.json")
if $dry; then
    echo "release (dry run): $tag at $target, which prints '$version'"
    echo "assets:"
    (cd "$work/out" && sed 's/^/  /' SHA256SUMS)
    printf 'would run:'
    printf ' %q' "${cmd[@]}"
    echo
    exit 0
fi
"${cmd[@]}"
echo "release: published $tag at $target"
