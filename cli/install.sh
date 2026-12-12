#!/bin/sh
# Installs the latest knightwatch release as ~/.local/bin/knightwatch, once;
# after that, ~/.local/bin/knightwatch update keeps it current:
#   f=$(mktemp) && curl -q -fsSL https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download/install.sh -o "$f" && sh "$f"
set -eu
url=https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download
asset=knightwatch-darwin-arm64
dest="$HOME/.local/bin"
if [ -e "$dest/knightwatch" ]; then
    echo "install.sh: $dest/knightwatch exists; run \"\$HOME/.local/bin/knightwatch\" update instead" >&2
    exit 1
fi
mkdir -p "$dest"
tmp=$(mktemp "$dest/.knightwatch-install.XXXXXX")
trap 'rm -f "$tmp"' EXIT
want=$(curl -q -fsSL "$url/SHA256SUMS" | awk -v a="$asset" '$2 == a { print $1 }')
curl -q -fsSL "$url/$asset" -o "$tmp"
got=$(shasum -a 256 "$tmp" | awk '{ print $1 }')
if [ -z "$want" ] || [ "$got" != "$want" ]; then
    echo "install.sh: $asset has sha256 $got, not '$want' as SHA256SUMS says; nothing installed" >&2
    exit 1
fi
chmod 755 "$tmp"
# A link, unlike mv, refuses to replace a knightwatch installed meanwhile.
ln "$tmp" "$dest/knightwatch"
"$dest/knightwatch" --version
