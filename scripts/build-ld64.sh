#!/bin/sh
# Builds Apple's open-source linker, ld64, for Linux from cctools-port, so
# banane can link 32-bit iOS apps (armv7). LLVM's ld64.lld dropped 32-bit
# ARM after LLVM 16; banane keeps using ld64.lld for everything else.
#
#   cctools-port   github.com/tpoechtrager/cctools-port   (APSL 2.0)
#   apple-libtapi  github.com/tpoechtrager/apple-libtapi  (Apache 2.0 with
#                  LLVM exception; ld64 reads .tbd stubs through it)
#   libdispatch    github.com/swiftlang/swift-corelibs-libdispatch (Apache 2.0)
#
# Needs git, cmake, ninja, clang, make and libblocksruntime-dev. libtapi is
# an LLVM build: 15 to 25 minutes the first time.
#
# Usage: scripts/build-ld64.sh [PREFIX]
#   PREFIX  where to install (default: ~/.banane/ld64); the linker is
#           PREFIX/bin/arm-apple-darwin11-ld. Point banane at it with
#           BANANE_LD64 or "ld64" in banane's config.
set -eu

libtapi_rev=2a5705470a92691520fa2ff589482ea6c4039740
cctools_rev=ef969083aecf77dee1814d6961a06b88af23edef
dispatch_rev=20b4c8b2e168a20a661edf8ce9c2bcc6dc79793b

prefix=${1:-${BANANE_HOME:-$HOME/.banane}/ld64}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() { # url rev dir
  git init -q "$work/$3"
  git -C "$work/$3" fetch -q --depth 1 "$1" "$2"
  git -C "$work/$3" checkout -q FETCH_HEAD
}
fetch https://github.com/tpoechtrager/apple-libtapi.git $libtapi_rev libtapi
fetch https://github.com/tpoechtrager/cctools-port.git $cctools_rev cctools
fetch https://github.com/swiftlang/swift-corelibs-libdispatch.git $dispatch_rev dispatch

(cd "$work/libtapi" && INSTALLPREFIX="$prefix" ./build.sh && ./install.sh)
cmake -S "$work/dispatch" -B "$work/dispatch/build" -G Ninja \
  -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
  -DCMAKE_INSTALL_PREFIX="$prefix" -DBUILD_TESTING=OFF
ninja -C "$work/dispatch/build" install
cd "$work/cctools/cctools"
CC=clang CXX=clang++ \
  CFLAGS="-I$prefix/include" CXXFLAGS="-I$prefix/include" \
  LDFLAGS="-L$prefix/lib -Wl,-rpath,$prefix/lib" \
  ./configure --prefix="$prefix" --with-libtapi="$prefix" \
  --with-libdispatch="$prefix" --with-libblocksruntime="$prefix" \
  --target=arm-apple-darwin11
make -j"$(nproc)"
make install
echo "ld64: $prefix/bin/arm-apple-darwin11-ld"
