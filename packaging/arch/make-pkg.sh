#!/usr/bin/env bash
# Build a .pkg.tar.zst for blackhole-kitchen from the prebuilt Linux binary.
# The binary must exist at src-tauri/target/release/blackhole-kitchen.
# Usage: make-pkg.sh [output-dir]   (default: packaging/arch)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PKGBUILD="$ROOT/packaging/arch/PKGBUILD"
OUT_DIR="${1:-$ROOT/packaging/arch}"

base_pkgname=$(sed -n 's/^pkgname=//p' "$PKGBUILD")
pkgname="${PKGNAME:-$base_pkgname}"
pkgver=$(sed -n 's/^pkgver=//p' "$PKGBUILD")
pkgrel=$(sed -n 's/^pkgrel=//p' "$PKGBUILD")
pkgdesc=$(sed -n 's/^pkgdesc="\(.*\)"$/\1/p' "$PKGBUILD")
if [ -n "${PKGDESC_SUFFIX:-}" ]; then
  pkgdesc="$pkgdesc ($PKGDESC_SUFFIX)"
fi
url=$(sed -n 's/^url="\(.*\)"$/\1/p' "$PKGBUILD")
arch=x86_64
fullver="$pkgver-$pkgrel"
pkgfile="$pkgname-$fullver-$arch.pkg.tar.zst"

mapfile -t deps < <(sed -n 's/^depends=(\(.*\))$/\1/p' "$PKGBUILD" | tr -d "'\"" | tr ' ' '\n' | sed '/^$/d')

binary="$ROOT/src-tauri/target/release/blackhole-kitchen"
if [ ! -x "$binary" ]; then
  echo "Missing $binary. Build the app first: npm run build -- --no-bundle" >&2
  exit 1
fi

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

install -Dm755 "$binary" "$stage/usr/bin/blackhole-kitchen"

res="$stage/usr/lib/Blackhole Kitchen/_up_/binaries/linux-x86_64"
for tool in imgkit magiskboot img2simg; do
  install -Dm755 "$ROOT/binaries/linux-x86_64/$tool" "$res/$tool"
done

install -Dm644 "$ROOT/src-tauri/icons/32x32.png" \
  "$stage/usr/share/icons/hicolor/32x32/apps/blackhole-kitchen.png"
install -Dm644 "$ROOT/src-tauri/icons/128x128.png" \
  "$stage/usr/share/icons/hicolor/128x128/apps/blackhole-kitchen.png"
install -Dm644 "$ROOT/src-tauri/icons/icon.png" \
  "$stage/usr/share/icons/hicolor/512x512/apps/blackhole-kitchen.png"

mkdir -p "$stage/usr/share/applications"
cat > "$stage/usr/share/applications/blackhole-kitchen.desktop" <<EOF
[Desktop Entry]
Name=Blackhole Kitchen
Exec=/usr/bin/blackhole-kitchen
Icon=blackhole-kitchen
Type=Application
Categories=Development;Utility;
EOF

mapfile -t files < <(cd "$stage" && find usr -type f | sort)
isize=0
for f in "${files[@]}"; do
  size=$(stat -c %s "$stage/$f")
  isize=$((isize + size))
done
builddate=$(date +%s)

{
  echo "pkgname = $pkgname"
  echo "pkgbase = $pkgname"
  echo "pkgver = $fullver"
  echo "pkgdesc = $pkgdesc"
  echo "url = $url"
  echo "builddate = $builddate"
  echo "packager = Blackhole Kitchen CI <noreply@github.com>"
  echo "size = $isize"
  echo "arch = $arch"
  echo "license = GPL-3.0-only"
  if [ "$pkgname" != "$base_pkgname" ]; then
    echo "provides = $base_pkgname=$fullver"
    echo "conflict = $base_pkgname"
  fi
  for dep in "${deps[@]}"; do
    echo "depend = $dep"
  done
} > "$stage/.PKGINFO"

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
( cd "$stage" && tar -cf - .PKGINFO usr | zstd -q -T0 -15 -o "$OUT_DIR/$pkgfile" -f )

# Sidecar metadata for make-repo.py: PKGINFO plus the file list.
{
  cat "$stage/.PKGINFO"
  echo "%FILES%"
  printf '%s\n' "${files[@]}"
} > "$OUT_DIR/.$pkgfile.PKGINFO"

echo "Built $OUT_DIR/$pkgfile ($fullver)"
