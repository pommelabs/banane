#!/bin/sh
# Checks an executable built for 32-bit iOS (armv6, armv7): it has exactly
# the expected architectures, each slice's minimum iOS version is the
# deployment target, and slices for iOS 5 and earlier start through
# LC_UNIXTHREAD at banane's `start` (iOS 6 and later use LC_MAIN). (Every
# symbol resolved against cerise's stubs, or ld64 would not have linked it.)
# Usage: scripts/check-armv7.sh EXECUTABLE "armv7 arm64" 10.0
set -eu
exe=$1 want_archs=$2 want_min=$3
tool() {
  for n in "$1" $(ls /usr/bin/"$1"-* /usr/lib/llvm-*/bin/"$1" 2>/dev/null | sort -V -r); do
    command -v "$n" >/dev/null 2>&1 && { echo "$n"; return; }
  done
  echo "$1 not found; install LLVM" >&2; exit 1
}
lipo=$(tool llvm-lipo)
objdump=$(tool llvm-objdump)
nm=$(tool llvm-nm)
have=$("$lipo" -archs "$exe" | xargs)
[ "$have" = "$want_archs" ] || { echo "$exe: architectures are '$have', want '$want_archs'" >&2; exit 1; }
major=${want_min%%.*}
for a in $want_archs; do
  headers=$("$objdump" --macho --private-headers --arch="$a" "$exe")
  min=$(echo "$headers" |
    awk '/LC_VERSION_MIN_IPHONEOS|LC_BUILD_VERSION/ { f = 1 } f && /^ *(version|minos) / { print $2; exit }')
  [ "$min" = "$want_min" ] || { echo "$exe ($a): minimum iOS is '$min', want $want_min" >&2; exit 1; }
  if [ "$major" -lt 6 ]; then
    echo "$headers" | grep -q "cmd LC_UNIXTHREAD" || { echo "$exe ($a): no LC_UNIXTHREAD" >&2; exit 1; }
    "$nm" --arch="$a" "$exe" | grep -q " T start$" || { echo "$exe ($a): no start" >&2; exit 1; }
    entry=LC_UNIXTHREAD
  else
    echo "$headers" | grep -q "cmd LC_MAIN" || { echo "$exe ($a): no LC_MAIN" >&2; exit 1; }
    entry=LC_MAIN
  fi
  echo "ok: $a, iOS $min, $entry"
done
