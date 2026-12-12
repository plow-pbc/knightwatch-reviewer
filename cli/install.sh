#!/bin/sh
# Installs the latest knightwatch release as ~/.local/bin/knightwatch:
#   curl -fsSL https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download/install.sh | sh
set -eu
url=https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download
asset=knightwatch-darwin-arm64
dest="$HOME/.local/bin"
mkdir -p "$dest"
tmp=$(mktemp "$dest/.knightwatch-install.XXXXXX")
trap 'rm -f "$tmp"' EXIT
want=$(curl -fsSL "$url/SHA256SUMS" | awk -v a="$asset" '$2 == a { print $1 }')
curl -fsSL "$url/$asset" -o "$tmp"
got=$(shasum -a 256 "$tmp" | awk '{ print $1 }')
if [ -z "$want" ] || [ "$got" != "$want" ]; then
    echo "install.sh: $asset has sha256 $got, not '$want' as SHA256SUMS says; nothing installed" >&2
    exit 1
fi
chmod 755 "$tmp"
mv -f "$tmp" "$dest/knightwatch"
"$dest/knightwatch" --version
