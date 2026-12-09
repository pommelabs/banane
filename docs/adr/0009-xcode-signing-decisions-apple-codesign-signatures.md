# 0009. Make Xcode's signing decisions; sign with apple-codesign

- **Status:** Accepted
- **Date:** 2026-12-09

## Context

Signing an iOS app takes two kinds of work. One is deciding: which
certificate `CODE_SIGN_IDENTITY` names, which provisioning profile goes with
each bundle, and which entitlements the signature carries (the project's,
checked against and merged with the profile's). The other is producing the
signature: code directories, CMS, nested bundles signed inside-out.

On a Mac the deciding is Xcode's own closed code (Swift Build asks its
client for "provisioning inputs" and plans the steps from them), and the
signature is made by `codesign`, also closed. Open-source signers exist:
[apple-codesign](https://github.com/indygreg/apple-platform-rs) (rcodesign),
zsign and ldid. None of them makes Xcode's decisions; they sign with what
they are given. fastlane makes some of the same decisions, but in Ruby, on
top of the macOS keychain and `xcodebuild`.

## Decision

banane makes Xcode's decisions itself (`provisioning.rs`), from Xcode's
build settings and export options, with Xcode's error messages, and leaves
the signature to apple-codesign, which banane already used. It is a Rust
library with no platform dependencies, signs nested bundles inside-out
with per-bundle settings, and is the most complete of the three (zsign is
C++ with OpenSSL; ldid is aimed at jailbreak use). Identities live in a
folder (Linux and Windows have no keychain) that also reads fastlane
match's layout; profiles live where Xcode keeps them.

With Swift Build, banane answers Swift Build's provisioning-inputs
request (`banane-provisioning-inputs`, through a small swbuild patch), so
Swift Build plans Xcode's own signing steps (ProcessProductEntitlements,
the profile copy, DER entitlements, a CodeSign per embedded product,
inside-out) and runs banane's `codesign` with the certificate's SHA-1, as
Xcode runs `/usr/bin/codesign`. banane's own build steps sign the finished
app with the same decisions.

fastlane stays outside: it drives `xcodebuild`, so conformance runs it
against banane to check that the results match Xcode's.

## Consequences

- Projects sign with the settings they already have; nothing
  banane-specific is needed beyond installing the identity and profiles.
- banane owns the matching rules, and must track Xcode's when they change
  (new export method names, new entitlements Xcode injects). Conformance
  compares against Xcode's output on a Mac to catch drift.
- banane can't create or download profiles or certificates
  (`-allowProvisioningUpdates` needs Apple's servers); fastlane match or
  `sigh` fetch them, and banane reads them.
