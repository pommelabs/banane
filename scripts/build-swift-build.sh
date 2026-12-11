#!/bin/sh
# Builds swbuild, Swift Build's command-line tool, with the patches in
# patches/swift-build applied, and points banane at it.
#
# banane runs Xcode's open-source build engine, Swift Build
# (github.com/swiftlang/swift-build). A few parts of it only work on macOS
# as released; the patches make them work on Linux and Windows too:
#
#   0001  read Mach-O files (binary XCFrameworks, embedded frameworks)
#         without Darwin's headers
#   0002  on Windows, survive sharing violations when writing and reading
#         clang scan results (.scan, .o.scan)
#   0003  ask an external tool (SWBUILD_PROVISIONING_INPUTS_TOOL) for a
#         target's signing identity, profile and entitlements, as Xcode's IDE
#         answers them, so swbuild can sign with real certificates
#   0004  find derq (DER entitlements) on the executable search paths,
#         not only in /usr/bin
#   0005  let METAL_EXEC name the Metal compiler, so builds use banane's
#         instead of Xcode's
#
# The patches are meant for upstream; once a Swift Build release has them,
# this script needs no patches for it.
#
# Needs git and a Swift toolchain (swift on PATH). Takes 10 to 15 minutes the
# first time; later runs rebuild only what changed.
#
# Usage: scripts/build-swift-build.sh [WORK_DIR]
#   WORK_DIR  where to check out and build Swift Build
#             (default: ~/.banane/swift-build)
# Set SWIFT_BUILD_TAG to build another release (default: the one below).
set -eu

tag=${SWIFT_BUILD_TAG:-swift-6.4.3-RELEASE}
here=$(cd "$(dirname "$0")/.." && pwd)
work=${1:-${BANANE_HOME:-$HOME/.banane}/swift-build}

if [ ! -d "$work/.git" ]; then
  git clone --quiet --depth 1 --config core.autocrlf=false --branch "$tag" https://github.com/swiftlang/swift-build.git "$work"
fi
cd "$work"
applied=yes
for p in "$here"/patches/swift-build/*.patch; do
  [ -e "$p" ] || continue
  git apply --reverse --check "$p" 2>/dev/null || applied=no
done
if [ "$(git rev-parse HEAD)" != "$(git rev-parse --verify --quiet "$tag^{commit}" || true)" ] ||
   { [ $applied = no ] && [ -n "$(git status --porcelain --untracked-files=no)" ]; }; then
  # Another tag, or other changes: start again from the tag.
  git fetch --quiet --depth 1 origin tag "$tag"
  git checkout --quiet --force "$tag"
  applied=no
fi
if [ $applied = no ]; then
  for p in "$here"/patches/swift-build/*.patch; do
    [ -e "$p" ] || continue
    echo "applying $(basename "$p")"
    git apply "$p"
  done
fi

# lld-link on Windows sometimes fails with "not supported" while linking in
# parallel; a second run picks up where the first stopped.
swift build -c release --product swbuild || swift build -c release --product swbuild

bin=$(swift build -c release --show-bin-path)
if command -v banane >/dev/null 2>&1; then
  banane toolchain use-swift-build "$bin"
else
  echo "built $bin/swbuild; run: banane toolchain use-swift-build $bin"
fi
