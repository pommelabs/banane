#!/bin/sh
# Writes the signing test fixtures in crates/banane/tests/signing: a
# self-signed development identity and a distribution one for the made-up
# team AB12CD34EF, and provisioning profiles for them, CMS-signed like
# Apple's. Nothing here is trusted by any device; the files only exercise
# banane's identity, profile and entitlement handling.
#
# Needs openssl. Usage: scripts/make-signing-fixtures.sh
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
out=$here/crates/banane/tests/signing
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$out"
team=AB12CD34EF

identity() { # NAME CN
  openssl req -x509 -newkey rsa:2048 -nodes -days 36500 \
    -subj "/UID=$team/CN=$2/OU=$team/O=Banane Test/C=US" \
    -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=critical,codeSigning" \
    -keyout "$tmp/$1.key" -out "$tmp/$1.pem" 2>/dev/null
  openssl pkcs12 -export -inkey "$tmp/$1.key" -in "$tmp/$1.pem" -name "$2" \
    -passout pass:banane -certpbe PBE-SHA1-3DES -keypbe PBE-SHA1-3DES -macalg sha1 \
    -out "$out/$1.p12"
  # fastlane match's layout: a DER certificate beside a PEM key named .p12.
  openssl x509 -in "$tmp/$1.pem" -outform DER -out "$tmp/$1.cer"
}
identity dev "Apple Development: Banane Test ($team)"
identity dist "Apple Distribution: Banane Test ($team)"
mkdir -p "$out/match"
cp "$tmp/dev.cer" "$out/match/DEVCERT1.cer"
openssl rsa -in "$tmp/dev.key" -traditional -out "$out/match/DEVCERT1.p12" 2>/dev/null

cert_data() { openssl x509 -in "$tmp/$1.pem" -outform DER | base64 | tr -d '\n'; }

profile() { # FILE NAME UUID APPID CERT GET_TASK_ALLOW DEVICES(yes|no|all) APS
  devices=
  case $7 in
    yes) devices='<key>ProvisionedDevices</key><array><string>00008110-000A1B2C3D4E5F60</string></array>' ;;
    all) devices='<key>ProvisionsAllDevices</key><true/>' ;;
  esac
  beta=
  [ "$6" = false ] && [ "$7" = no ] && beta='<key>beta-reports-active</key><true/>'
  cat > "$tmp/$1.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AppIDName</key><string>Banane Test</string>
	<key>ApplicationIdentifierPrefix</key><array><string>$team</string></array>
	<key>CreationDate</key><date>2026-01-01T00:00:00Z</date>
	<key>Platform</key><array><string>iOS</string><string>xrOS</string><string>visionOS</string></array>
	<key>IsXcodeManaged</key><false/>
	<key>DeveloperCertificates</key><array><data>$(cert_data "$5")</data></array>
	<key>Entitlements</key>
	<dict>
		<key>application-identifier</key><string>$team.$4</string>
		<key>keychain-access-groups</key><array><string>$team.*</string><string>com.apple.token</string></array>
		<key>get-task-allow</key><$6/>
		<key>com.apple.developer.team-identifier</key><string>$team</string>
		<key>aps-environment</key><string>$8</string>
		<key>com.apple.developer.associated-domains</key><string>*</string>
		$beta
	</dict>
	<key>ExpirationDate</key><date>2126-01-01T00:00:00Z</date>
	<key>Name</key><string>$2</string>
	$devices
	<key>TeamIdentifier</key><array><string>$team</string></array>
	<key>TeamName</key><string>Banane Test</string>
	<key>TimeToLive</key><integer>36500</integer>
	<key>UUID</key><string>$3</string>
	<key>Version</key><integer>1</integer>
</dict>
</plist>
PLIST
  openssl cms -sign -nodetach -binary -outform DER -in "$tmp/$1.plist" \
    -signer "$tmp/$5.pem" -inkey "$tmp/$5.key" -out "$out/$1.mobileprovision"
}
profile dev "Banane Test Development" 0B7E6C1A-0000-4000-8000-000000000001 dev.banane.hello dev true yes development
profile wildcard "Banane Test Wildcard" 0B7E6C1A-0000-4000-8000-000000000002 '*' dev true yes development
profile appstore "Banane Test App Store" 0B7E6C1A-0000-4000-8000-000000000003 dev.banane.hello dist false no production
profile adhoc "Banane Test Ad Hoc" 0B7E6C1A-0000-4000-8000-000000000004 dev.banane.hello dist false yes production
echo "wrote $out"
