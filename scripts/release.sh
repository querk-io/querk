#!/usr/bin/env bash
# Builds every target into dist/ and stamps the checksums into scripts/install.sh.
# Needs: cargo, cargo-zigbuild, zig, and the four rustup targets.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
out="dist/v$version"
rm -rf "$out"; mkdir -p "$out"
for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin; do
  cargo zigbuild --release --locked -p querk --target "$t"
  tar --sort=name --owner=0 --group=0 --numeric-owner --mtime='2026-01-01' -czf "$out/querk-$t.tar.gz" -C "target/$t/release" querk
done
sums=$(cd "$out" && sha256sum -- *.tar.gz)
printf '%s\n' "$sums" > "$out/SHA256SUMS"
VERSION="$version" SUMS="$sums" python3 - <<'PY'
import os, re
s = open("scripts/install.sh.in").read()
s = re.sub(r"^VERSION=.*$", "VERSION=" + os.environ["VERSION"], s, flags=re.M)
open("scripts/install.sh", "w").write(s.replace("@SUMS@", os.environ["SUMS"]))
PY
echo "Built $out"
