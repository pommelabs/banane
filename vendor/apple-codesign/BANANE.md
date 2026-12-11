# apple-codesign 0.29.0, vendored for banane

This is [apple-codesign](https://github.com/indygreg/apple-platform-rs)
0.29.0 (MPL-2.0, see LICENSE), as published on crates.io, with the command
line tool (`src/main.rs`, `src/cli`) and the tests left out. The workspace's
`[patch.crates-io]` points the `apple-codesign` dependency here.

banane's changes:

- `src/macho_signing.rs`, `write_signed_binary`: the signature reserves
  what Apple's `codesign` reserves in `__LINKEDIT`, instead of an estimate:
  the blobs other than the CMS data, plus 18000 bytes for the CMS data when
  signing with an identity (none ad hoc), rounded up to 16 bytes
  (`apple_signature_reservation`). The reservation is in the load commands
  that code slot 0 hashes, so with this banane's CDHashes match Apple's for
  the same binary. Signing with a timestamp keeps the estimate (Apple's
  reservation for that hasn't been measured).
- `src/embedded_signature_builder.rs`, `create_cms_signature`: the CMS
  signature's ContentInfo, `[0]`, SignedData and encapContentInfo are
  written with indefinite lengths (BER), as Apple's `codesign` writes them
  (`apple_cms_encoding`); everything inside stays DER.
- `src/signing_settings.rs`: entitlements set as XML are embedded exactly
  as given (Apple's `codesign` embeds the `--entitlements` file verbatim,
  trailing newline and all), not re-serialized from the parsed plist.
- `src/lib.rs`: no `cli` module, and upstream's warnings are allowed.

Meant for upstream; drop this copy once a release has the change.
