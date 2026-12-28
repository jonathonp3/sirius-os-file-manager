#!/usr/bin/env bash
# build-srpm.sh — build an offline-buildable source RPM for COPR.
#
# The source tarball comes from the working tree; the vendor tarball contains
# every crate needed by Cargo.lock, so COPR can build without network access.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${OUT:-$REPO_ROOT/dist}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO_ROOT/Cargo.toml" | head -1)"

if [ -z "$VERSION" ]; then
  echo "error: could not read version from Cargo.toml" >&2
  exit 1
fi
echo "==> version: $VERSION"

rpmdev-setuptree 2>/dev/null || mkdir -p ~/rpmbuild/{SOURCES,SPECS,RPMS,SRPMS,BUILD,BUILDROOT}

echo "==> source tarball"
SOURCE_TAR="$HOME/rpmbuild/SOURCES/sirius-os-file-manager-${VERSION}.tar.gz"
SOURCE_DIR="$(mktemp -d)"
VENDOR_DIR="$(mktemp -d)"
trap 'rm -rf "$SOURCE_DIR" "$VENDOR_DIR"' EXIT
mkdir -p "$SOURCE_DIR/sirius-os-file-manager-${VERSION}"
tar -C "$REPO_ROOT" \
  --exclude='./.git' --exclude='./target' --exclude='./dist' \
  --exclude='./squashfs-root' --exclude='*.AppImage' --exclude='*.zsync' \
  -cf - . | tar -C "$SOURCE_DIR/sirius-os-file-manager-${VERSION}" -xf -
tar -C "$SOURCE_DIR" -czf "$SOURCE_TAR" "sirius-os-file-manager-${VERSION}"
ls -lh "$SOURCE_TAR"

echo "==> vendor tarball"
(
  cd "$REPO_ROOT"
  cargo vendor --locked "$VENDOR_DIR/vendor" >/dev/null
)
VENDOR_TAR="$HOME/rpmbuild/SOURCES/sirius-os-file-manager-${VERSION}-vendor.tar.xz"
tar -C "$VENDOR_DIR" -cJf "$VENDOR_TAR" vendor
ls -lh "$VENDOR_TAR"

echo "==> template spec"
SPEC_SRC="$REPO_ROOT/rpm/sirius-os-file-manager.spec"
SPEC_DST="$HOME/rpmbuild/SPECS/sirius-os-file-manager.spec"
sed "s|@VELA_VERSION@|${VERSION}|g" "$SPEC_SRC" > "$SPEC_DST"
if grep -q '@VELA_VERSION@' "$SPEC_DST"; then
  echo "error: @VELA_VERSION@ placeholder still present in generated spec" >&2
  exit 1
fi

echo "==> rpmbuild -bs"
MARKER="$HOME/rpmbuild/SRPMS/.last-build-$$"
touch "$MARKER"
cd "$HOME/rpmbuild/SPECS"
rpmbuild -bs "$SPEC_DST"

echo "==> copy SRPM to $OUT"
mkdir -p "$OUT"
found=0
while IFS= read -r srpm; do
  cp -v "$srpm" "$OUT/"
  found=$((found + 1))
done < <(find "$HOME/rpmbuild/SRPMS" -maxdepth 1 -name 'sirius-os-file-manager-*.src.rpm' -newer "$MARKER")
rm -f "$MARKER"

if [ "$found" -eq 0 ]; then
  echo "error: rpmbuild -bs did not produce a new .src.rpm" >&2
  exit 1
fi

ls -lh "$OUT"/*.src.rpm
