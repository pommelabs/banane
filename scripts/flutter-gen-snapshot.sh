#!/bin/sh
# Builds Flutter's AOT compiler, gen_snapshot, for this host (Linux or Windows) targeting
# iOS arm64, and installs it into a Flutter SDK's artifact cache in place of
# the macOS binary Flutter ships, so release builds (`xcodebuild archive` on a
# Flutter app) work with banane.
#
# gen_snapshot is part of the Dart SDK. Dart's build scripts only allow iOS
# targets on macOS, but the compiler itself runs anywhere: this checks out
# the Dart revision the Flutter SDK pins, adds a GN argument that sets the iOS
# target defines on any host, and builds gen_snapshot the way Flutter's
# engine build does for iOS release (product mode, no compressed pointers).
# The result's snapshot version and features string match what the Flutter
# framework checks when it loads an app's snapshot.
#
# Needs git, python3 and about 8 GB of disk. Takes 10 to 20 minutes the first
# time.
#
# Usage: scripts/flutter-gen-snapshot.sh [FLUTTER_ROOT] [WORK_DIR]
#   FLUTTER_ROOT  the Flutter SDK (default: from `flutter` on PATH)
#   WORK_DIR      where to check out and build Dart (default: ~/.banane/flutter-gen-snapshot)
# Set BANANE_GEN_SNAPSHOT to an already built gen_snapshot to only install it.
set -eu

flutter_root=${1:-}
if [ -z "$flutter_root" ]; then
  flutter=$(command -v flutter) || { echo "flutter not found; pass FLUTTER_ROOT" >&2; exit 1; }
  flutter_root=$(cd "$(dirname "$(readlink -f "$flutter")")/.." && pwd)
fi
work=${2:-${BANANE_HOME:-$HOME/.banane}/flutter-gen-snapshot}

exe= gn=buildtools/gn
host_os=linux
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) host_toolchain=clang_x64 ;;
  Linux-aarch64) host_toolchain=clang_arm64 ;;
  MINGW*-x86_64 | MSYS*-x86_64)
    # Needs Visual Studio's C++ tools (x64 and ARM64) and the Windows SDK
    # with its Debugging Tools; Dart builds with its own clang-cl against them.
    host_toolchain=clang_x64 exe=.exe host_os=win gn=buildtools/win/gn.exe
    export DEPOT_TOOLS_WIN_TOOLCHAIN=0
    # Dart's vs_toolchain.py only looks for VS 2022 under Program Files, so
    # point it at the install vswhere finds (Build Tools live under x86).
    vswhere="/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe"
    if [ -z "${vs2022_install:-}" ] && [ -x "$vswhere" ]; then
      vs2022_install=$("$vswhere" -latest -products '*' -version '[17,18)' -property installationPath | tr -d '\r')
      export vs2022_install
    fi
    ;;
  *) echo "only Linux (x86_64 or arm64) and Windows (x64) hosts are supported" >&2; exit 1 ;;
esac

# The Dart revision this Flutter SDK's engine is built from.
rev=$(python3 - "$flutter_root/DEPS" <<'PY'
import re, sys
m = re.search(r"'dart_revision':\s*'([0-9a-f]{40})'", open(sys.argv[1], encoding="utf-8").read())
print(m.group(1) if m else "")
PY
)
[ -n "$rev" ] || { echo "no dart_revision in $flutter_root/DEPS" >&2; exit 1; }
echo "Flutter SDK: $flutter_root (Dart $rev)"

out="$work/out/$rev/gen_snapshot$exe"
if [ -n "${BANANE_GEN_SNAPSHOT:-}" ]; then
  out=$BANANE_GEN_SNAPSHOT
elif [ ! -x "$out" ]; then
  mkdir -p "$work"
  if [ ! -d "$work/depot_tools" ]; then
    git clone --depth 1 https://chromium.googlesource.com/chromium/tools/depot_tools.git "$work/depot_tools"
  fi
  export PATH="$work/depot_tools:$PATH" DEPOT_TOOLS_UPDATE=0 GCLIENT_SUPPRESS_GIT_VERSION_WARNING=1
  mkdir -p "$work/dart"
  cat > "$work/dart/.gclient" <<GCLIENT
solutions = [{
  "name": "sdk",
  "url": "https://dart.googlesource.com/sdk.git@$rev",
  "deps_file": "DEPS",
  "managed": False,
  "custom_deps": {},
  "custom_vars": {
    "download_chrome": False,
    "download_firefox": False,
    "download_reclient": False,
    "checkout_benchmarks_internal": False,
  },
}]
GCLIENT
  if [ "$host_os" = win ]; then
    (cd "$work/dart" && cmd //c gclient.bat sync --no-history --shallow --force -j 8)
  else
    (cd "$work/dart" && gclient sync --no-history --shallow --force -j 8)
  fi
  sdk="$work/dart/sdk"

  # Let a GN argument set the iOS target defines on a non-Mac host.
  python3 - "$sdk/runtime/BUILD.gn" <<'PY'
import sys
p = sys.argv[1]
s = open(p, encoding="utf-8").read()
if "dart_target_os_override" not in s:
    old = 'config("dart_os_config") {\n  defines = []\n\n  if (target_os == "android") {'
    new = ('declare_args() {\n'
           '  # banane: build gen_snapshot for iOS on a non-Mac host.\n'
           '  dart_target_os_override = ""\n'
           '}\n\n'
           'config("dart_os_config") {\n  defines = []\n\n'
           '  if (dart_target_os_override == "ios") {\n'
           '    defines += [ "DART_TARGET_OS_MACOS", "DART_TARGET_OS_MACOS_IOS" ]\n'
           '  } else if (target_os == "android") {')
    if old not in s:
        sys.exit("runtime/BUILD.gn has changed; update scripts/flutter-gen-snapshot.sh")
    open(p, "w", encoding="utf-8", newline="").write(s.replace(old, new, 1))
PY

  if [ "$host_os" = win ]; then
    # setup_toolchain.py can name a newer Windows SDK than vs_toolchain.py
    # (which Dart's own Windows bots don't read); use vs_toolchain.py's.
    python3 - "$sdk/build" <<'PY'
import os, re, sys
d = sys.argv[1]
want = re.search(r"^SDK_VERSION = '([^']+)'", open(os.path.join(d, "vs_toolchain.py"), encoding="utf-8").read(), re.M).group(1)
p = os.path.join(d, "toolchain", "win", "setup_toolchain.py")
s = open(p, encoding="utf-8").read()
open(p, "w", encoding="utf-8", newline="").write(re.sub(r"^SDK_VERSION = '[^']+'", "SDK_VERSION = '%s'" % want, s, count=1, flags=re.M))
PY
  fi

  # As Flutter's engine build sets them for an iOS release gen_snapshot.
  # Flutter sets the SDK hash to the first 10 characters of the Dart
  # revision; gen_snapshot checks it against the kernel Flutter compiles.
  build="$sdk/out/FlutterIOSReleaseARM64"
  mkdir -p "$build"
  cat > "$build/args.gn" <<ARGS
target_os = "$host_os"
target_cpu = "arm64"
dart_target_arch = "arm64"
dart_target_os_override = "ios"
dart_use_compressed_pointers = false
dart_runtime_mode = "release"
is_debug = false
is_release = false
is_product = true
dart_debug = false
is_clang = true
dart_use_crashpad = false
dart_snapshot_kind = "kernel"
exclude_kernel_service = false
dart_vm_code_coverage = false
dart_dynamic_modules = false
$([ "$host_os" = linux ] && echo 'dart_sysroot = "debian"')
use_rbe = false
verify_sdk_hash = true
dart_sdk_verification_hash = "$(echo "$rev" | cut -c1-10)"
dart_version_git_info = true
ARGS
  (cd "$sdk" && "$gn" gen "$build" && "buildtools/ninja/ninja$exe" -C "$build" "$host_toolchain/gen_snapshot$exe")
  mkdir -p "$(dirname "$out")"
  cp "$build/$host_toolchain/gen_snapshot$exe" "$out"
fi

# Flutter's tool downloads the iOS artifacts on any host.
"$flutter_root/bin/flutter" precache --ios >/dev/null
dest="$flutter_root/bin/cache/artifacts/engine/ios-release/gen_snapshot_arm64"
if [ -f "$dest" ] && [ ! -f "$dest.macos" ] && head -c 4 "$dest" | od -An -tx1 | grep -q 'ca fe ba be\|cf fa ed fe'; then
  mv "$dest" "$dest.macos"
fi
cp "$out" "$dest"
chmod +x "$dest"
# Windows runs `gen_snapshot_arm64` as gen_snapshot_arm64.exe.
[ -z "$exe" ] || cp "$out" "$dest$exe"
if [ "$host_os" = win ]; then
  # Flutter's Xcode build script runs bin/flutter, a shell script, as a
  # program; on Windows that needs cmd (which runs flutter.bat).
  python3 - "$flutter_root/packages/flutter_tools/bin/xcode_backend.dart" <<'PY'
import sys
p = sys.argv[1]
s = open(p, encoding="utf-8").read()
old = "return Process.runSync(bin, args, workingDirectory: workingDirectory);"
new = ("return Process.runSync(bin, args, workingDirectory: workingDirectory,"
       " runInShell: Platform.isWindows && bin.endsWith('/bin/flutter'));")
if new not in s:
    if old not in s:
        sys.exit(p + " has changed; update scripts/flutter-gen-snapshot.sh")
    open(p, "w", encoding="utf-8", newline="").write(s.replace(old, new, 1))
PY
fi
echo "installed $dest"
"$dest" --version 2>&1 | head -n 1
