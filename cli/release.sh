#!/usr/bin/env bash
# Publishes knightwatch v0.1.0-N, built and tested in a temporary worktree at
# the commit main has on github.com/$REPO, if a release input changed since the
# highest published release; N goes above every release and v0.1.0-N tag.
# It builds knightwatch-darwin-arm64 natively and knightwatch-linux-x86_64 (for
# the hosted server) as a static musl binary linked by rust-lld; once per Mac:
#   rustup target add x86_64-unknown-linux-musl
#   cli/release.sh [--dry-run [--from REV] [--to REV]]
# --dry-run prints what it would publish; --from and --to replace the last
# release and main, to check any range.
set -euo pipefail

REPO=plow-pbc/knightwatch-reviewer
URL=https://github.com/$REPO.git
INPUTS=(cli/src cli/Cargo.toml cli/Cargo.lock cli/install.sh prompts lib/prior-art-grep.sh)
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
. lib/gh-retry.sh
if [ -z "$to" ]; then
    to=$(git ls-remote "$URL" refs/heads/main | cut -f1)
    git fetch --quiet "$URL" "$to"
fi
target=$(git rev-parse --verify "$to^{commit}")

highest_build() {
    sed -n 's|^\(refs/tags/\)\{0,1\}v0[.]1[.]0-\([0-9][0-9]*\)$|\2|p' | sort -n | tail -n 1
}
last=$(gh release list --repo "$REPO" --limit 1000 --json tagName,isDraft \
    --jq '.[] | select(.isDraft | not) | .tagName' | highest_build)
tagged=$(git ls-remote --tags --refs "$URL" 'refs/tags/v0.1.0-*' | cut -f2 | highest_build)
build=$(( (${last:-0} > ${tagged:-0} ? ${last:-0} : ${tagged:-0}) + 1 ))
tag="v0.1.0-$build"

base="$from"
if [ -z "$base" ] && [ -n "$last" ]; then
    base=$(git ls-remote "$URL" "refs/tags/v0.1.0-$last" "refs/tags/v0.1.0-$last^{}" | awk 'END { print $1 }')
    git fetch --quiet "$URL" "$base"
fi
if [ -n "$base" ]; then
    base=$(git rev-parse --verify "$base^{commit}")
    if git diff --quiet "$base" "$target" -- "${INPUTS[@]}"; then
        echo "release: no release-input change in ${base:0:7}..${target:0:7}; nothing to publish"
        exit 0
    fi
    echo "release: release inputs changed in ${base:0:7}..${target:0:7}:"
    git diff --name-only "$base" "$target" -- "${INPUTS[@]}" | sed 's/^/  /'
fi

if [ "$(uname -sm)" != "Darwin arm64" ]; then
    echo "release: builds knightwatch-darwin-arm64 natively, so only on an arm64 Mac" >&2
    exit 1
fi
work=$(mktemp -d)
trap 'git worktree remove --force "$work/src" 2>/dev/null; rm -rf "$work"' EXIT
git worktree add --quiet --detach "$work/src" "$target"
(
    cd "$work/src/cli"
    cargo test --locked --quiet
    KNIGHTWATCH_BUILD_NUMBER=$build cargo build --release --locked --quiet
    KNIGHTWATCH_BUILD_NUMBER=$build CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
        cargo build --release --locked --quiet --target x86_64-unknown-linux-musl
)
mkdir "$work/out"
cp "$work/src/cli/target/release/knightwatch" "$work/out/knightwatch-darwin-arm64"
cp "$work/src/cli/target/x86_64-unknown-linux-musl/release/knightwatch" "$work/out/knightwatch-linux-x86_64"
version=$("$work/out/knightwatch-darwin-arm64" --version)
if [ "$version" != "knightwatch 0.1.0 ($build)" ]; then
    echo "release: the built binary says '$version'" >&2
    exit 1
fi
(cd "$work/out" && shasum -a 256 knightwatch-darwin-arm64 knightwatch-linux-x86_64 > SHA256SUMS)

# Without --force, the push fails if the tag already names another commit. gh's
# credential helper authenticates it even where git normally uses SSH.
push=(git -c credential.helper= -c 'credential.helper=!gh auth git-credential'
    push --quiet "$URL" "$target:refs/tags/$tag")
create=(gh release create "$tag" --repo "$REPO" --verify-tag --title "$version"
    --notes "Built from $target." "$work/out/knightwatch-darwin-arm64"
    "$work/out/knightwatch-linux-x86_64" "$work/out/SHA256SUMS"
    "$work/src/cli/install.sh")
if $dry; then
    echo "release (dry run): $tag at $target, which prints '$version'"
    sed 's/^/  /' "$work/out/SHA256SUMS"
    printf 'would run:'; printf ' %q' "${push[@]}"; printf ' &&'; printf ' %q' "${create[@]}"; echo
    exit 0
fi
"${push[@]}"
"${create[@]}"
echo "release: published $tag at $target"
