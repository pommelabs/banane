# apple-codesign 0.29.0, vendored for banane

This is [apple-codesign](https://github.com/indygreg/apple-platform-rs)
0.29.0 (MPL-2.0, see LICENSE), as published on crates.io, with the command
line tool (`src/main.rs`, `src/cli`) and the tests left out. The workspace's
`[patch.crates-io]` points the `apple-codesign` dependency here.

banane's changes:

- `src/macho_signing.rs`, `write_signed_binary`: an ad hoc signature
  reserves exactly its own size, rounded up to 16 bytes, in `__LINKEDIT`, as
  Apple's `codesign` does, instead of an estimate with room for CMS data.
  The reservation is in the load commands that code slot 0 hashes, so with
  this, banane's ad hoc CDHashes match Apple's for the same binary.
- `src/signing_settings.rs`: entitlements set as XML are embedded exactly
  as given (Apple's `codesign` embeds the `--entitlements` file verbatim,
  trailing newline and all), not re-serialized from the parsed plist.
- `src/lib.rs`: no `cli` module, and upstream's warnings are allowed.

Meant for upstream; drop this copy once a release has the change.
