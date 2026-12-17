#!/bin/sh
# Installs the querk command. Usage: install.sh [FOLDER]   (default ~/.local/bin)
# The checksums below are part of this file, so a changed download is refused.
set -eu
VERSION=0.1.0
BASE=${QUERK_DL:-https://querk.io/dl}
SUMS='
b4eb3f0a388486fd7e565a664a93c6342f8e5ce75946ebb0e691e9889b9a7997  querk-aarch64-apple-darwin.tar.gz
975da80d32aa56a8cde0c51e1db2e337987a195c2b8b6e7726d8d2dc88b2d669  querk-aarch64-unknown-linux-musl.tar.gz
82b2ee38a960b876439a1a4b24f44c5c97e46821aac8c7c5a5ac8fb511779a43  querk-x86_64-apple-darwin.tar.gz
5e33b884a3ea83d0ff042be4a1a89bff9ecc0e5499000d3a46ee25b14e9cea0f  querk-x86_64-unknown-linux-musl.tar.gz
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
