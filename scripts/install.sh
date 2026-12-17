#!/bin/sh
# Installs the querk command. Usage: install.sh [FOLDER]   (default ~/.local/bin)
# The checksums below are part of this file, so a changed download is refused.
set -eu
VERSION=0.1.0
BASE=${QUERK_DL:-https://querk.io/dl}
SUMS='
29e1df6e35adc4d2404b3b1a9d7492bf0f1948b6789e174364663480852dce91  querk-aarch64-apple-darwin.tar.gz
fea543d6e23306a45ead8b8d6e9ba81e8435fc4b4c78415015cfb3f28aed18c2  querk-aarch64-unknown-linux-musl.tar.gz
1fa0fd65fa19ff0e13754e90e8eeade283064c981c0b0c3173ff3736579ea63e  querk-x86_64-apple-darwin.tar.gz
023c0ac5de0f9e4d01ba1032807ab7f1b6e9c9ffc184dcbf13a7aa355166ac46  querk-x86_64-unknown-linux-musl.tar.gz
'
dir=${1:-$HOME/.local/bin}
case "$(uname -s)" in
  Linux) os=unknown-linux-musl ;;
  Darwin) os=apple-darwin ;;
  *) echo "No build for $(uname -s). On Windows, run this inside WSL." >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
  *) echo "No build for $(uname -m)." >&2; exit 1 ;;
esac
file="querk-$arch-$os.tar.gz"
want=$(printf '%s\n' "$SUMS" | awk -v f="$file" '$2 == f { print $1 }')
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "$BASE/v$VERSION/$file" -o "$tmp/$file"
if command -v sha256sum >/dev/null; then got=$(sha256sum "$tmp/$file"); else got=$(shasum -a 256 "$tmp/$file"); fi
if [ -z "$want" ] || [ "${got%% *}" != "$want" ]; then
  echo "The download doesn't match its checksum, so nothing was installed." >&2
  exit 1
fi
tar -xzf "$tmp/$file" -C "$tmp" querk
mkdir -p "$dir"
# Replace by rename: writing over a running program fails, and macOS caches signatures by file.
cp "$tmp/querk" "$dir/.querk.new"
chmod 755 "$dir/.querk.new"
mv -f "$dir/.querk.new" "$dir/querk"
echo "Installed querk $VERSION in $dir"
case ":$PATH:" in *":$dir:"*) ;; *) [ $# -gt 0 ] || echo "Add $dir to your PATH to run it as 'querk'." ;; esac
