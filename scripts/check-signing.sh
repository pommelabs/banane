#!/bin/sh
# Checks Xcode-style signing end to end with the test identities and
# profiles in crates/banane/tests/signing: archives an app signed for
# development, exports it for each distribution method, and checks the
# profile and entitlements of each result, as Xcode would make them.
#
# Usage: scripts/check-signing.sh APP_DIR WORK_DIR
#   APP_DIR   a conformance app with banane's built-in steps (hello-objc)
#   WORK_DIR  scratch folder; its keychain and profiles stay inside it
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
fixtures=$here/crates/banane/tests/signing
app=$(cd "$1" && pwd)
work=$2
rm -rf "$work"
mkdir -p "$work/home"
work=$(cd "$work" && pwd)
# A keychain and profile folder of our own, not the runner's.
export BANANE_KEYCHAIN="$work/keychain" HOME="$work/home"
security import "$fixtures/dev.p12" -P banane >/dev/null
security import "$fixtures/dist.p12" -P banane >/dev/null
for p in dev wildcard appstore adhoc; do
  security import "$fixtures/$p.mobileprovision" >/dev/null
done
security find-identity -v -p codesigning

project=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['project'])" "$app/app.json")
scheme=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['scheme'])" "$app/app.json")
cp -R "$app" "$work/src"
cd "$work/src"
xcodebuild -project "$project" -scheme "$scheme" -sdk iphoneos -configuration Release \
  archive -archivePath "$work/App.xcarchive" \
  DEVELOPMENT_TEAM=AB12CD34EF PRODUCT_BUNDLE_IDENTIFIER=dev.banane.hello \
  CODE_SIGN_IDENTITY="Apple Development"

fail=0
check() { # WHAT ACTUAL EXPECTED
  if [ "$2" = "$3" ]; then echo "ok    $1: $2"; else echo "FAIL  $1: $2 (expected $3)"; fail=1; fi
}
entitlement() { # BUNDLE KEY
  codesign -d --entitlements :- "$1" | python3 -c "import plistlib,sys; v=plistlib.loads(sys.stdin.buffer.read()).get(sys.argv[1]); print({True:'true',False:'false'}.get(v, v) if not isinstance(v, list) else ','.join(v))" "$2"
}
profile_name() {
  security cms -D -i "$1/embedded.mobileprovision" | python3 -c "import plistlib,sys; print(plistlib.loads(sys.stdin.buffer.read())['Name'])"
}
authority() { codesign -dvv "$1" 2>&1 | sed -n 's/^Authority=//p' | head -n 1; }

a=$(ls -d "$work"/App.xcarchive/Products/Applications/*.app)
echo "== archive"
check "identity" "$(authority "$a")" "Apple Development: Banane Test (AB12CD34EF)"
check "profile" "$(profile_name "$a")" "Banane Test Development"
check "application-identifier" "$(entitlement "$a" application-identifier)" "AB12CD34EF.dev.banane.hello"
check "get-task-allow" "$(entitlement "$a" get-task-allow)" "true"
# As Xcode: no keychain group unless the project asks for one.
check "keychain-access-groups" "$(entitlement "$a" keychain-access-groups)" "None"

for m in app-store-connect release-testing debugging; do
  echo "== export $m"
  cat > "$work/$m.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>method</key><string>$m</string><key>teamID</key><string>AB12CD34EF</string></dict></plist>
PLIST
  xcodebuild -exportArchive -archivePath "$work/App.xcarchive" -exportPath "$work/$m" \
    -exportOptionsPlist "$work/$m.plist" >/dev/null
  mkdir "$work/$m/unzipped"
  (cd "$work/$m/unzipped" && python3 -c "import zipfile,sys; zipfile.ZipFile(sys.argv[1]).extractall()" "$(ls "$work/$m"/*.ipa)")
  e=$(ls -d "$work/$m"/unzipped/Payload/*.app)
  case $m in
    app-store-connect) cert="Apple Distribution"; prof="Banane Test App Store"; gta=false ;;
    release-testing) cert="Apple Distribution"; prof="Banane Test Ad Hoc"; gta=false ;;
    debugging) cert="Apple Development"; prof="Banane Test Development"; gta=true ;;
  esac
  check "identity" "$(authority "$e")" "$cert: Banane Test (AB12CD34EF)"
  check "profile" "$(profile_name "$e")" "$prof"
  check "get-task-allow" "$(entitlement "$e" get-task-allow)" "$gta"
  if [ $m = app-store-connect ]; then
    check "beta-reports-active" "$(entitlement "$e" beta-reports-active)" "true"
  fi
done
exit $fail
