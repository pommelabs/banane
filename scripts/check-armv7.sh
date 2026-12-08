#!/bin/sh
# Checks an executable built for 32-bit iOS: it has exactly the expected
# architectures and each slice's minimum iOS version is the deployment
# target. (Every symbol resolved against cerise's stubs, or ld64 would not
# have linked it.)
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
have=$("$lipo" -archs "$exe" | xargs)
[ "$have" = "$want_archs" ] || { echo "$exe: architectures are '$have', want '$want_archs'" >&2; exit 1; }
for a in $want_archs; do
  min=$("$objdump" --macho --private-headers --arch="$a" "$exe" |
    awk '/LC_VERSION_MIN_IPHONEOS|LC_BUILD_VERSION/ { f = 1 } f && /^ *(version|minos) / { print $2; exit }')
  [ "$min" = "$want_min" ] || { echo "$exe ($a): minimum iOS is '$min', want $want_min" >&2; exit 1; }
  echo "ok: $a, iOS $min"
done
