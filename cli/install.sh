#!/bin/sh
# Installs the latest knightwatch release for this OS and architecture (an
# Apple Silicon Mac or x86_64 Linux) as ~/.local/bin/knightwatch, once;
# after that, ~/.local/bin/knightwatch update keeps it current:
#   f=$(mktemp) && curl -q -fsSL https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download/install.sh -o "$f" && sh "$f"
set -eu
url=https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download
# Assets are named like `uname -sm`, lowercased: knightwatch-darwin-arm64.
asset=knightwatch-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)
dest="$HOME/.local/bin"
if [ -e "$dest/knightwatch" ]; then
    echo "install.sh: $dest/knightwatch exists; run \"\$HOME/.local/bin/knightwatch\" update instead, or, if it has no update (release 1 or a cargo build), remove it and run this again" >&2
    exit 1
fi
mkdir -p "$dest"
tmp=$(mktemp "$dest/.knightwatch-install.XXXXXX")
trap 'rm -f "$tmp"' EXIT
if ! sums=$(curl -q -fsSL "$url/SHA256SUMS"); then
    echo "install.sh: couldn't download SHA256SUMS from the latest release; nothing installed" >&2
    exit 1
fi
want=$(printf '%s\n' "$sums" | awk -v a="$asset" '$2 == a { print $1 }')
if [ -z "$want" ]; then
    echo "install.sh: the latest release has no $asset for this $(uname -sm); nothing installed" >&2
    exit 1
fi
curl -q -fsSL "$url/$asset" -o "$tmp"
if command -v sha256sum >/dev/null 2>&1; then
    got=$(sha256sum "$tmp" | awk '{ print $1 }')
else
    got=$(shasum -a 256 "$tmp" | awk '{ print $1 }')
fi
if [ "$got" != "$want" ]; then
    echo "install.sh: SHA-256 verification failed for $asset; nothing installed" >&2
    exit 1
fi
chmod 755 "$tmp"
# A link, unlike mv, refuses to replace a knightwatch installed meanwhile.
ln "$tmp" "$dest/knightwatch"
"$dest/knightwatch" --version
