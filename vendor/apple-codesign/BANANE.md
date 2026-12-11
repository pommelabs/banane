# apple-codesign 0.29.0, vendored for banane

This is [apple-codesign](https://github.com/indygreg/apple-platform-rs)
0.29.0 (MPL-2.0, see LICENSE), as published on crates.io, with the command
line tool (`src/main.rs`, `src/cli`) and the tests left out. The workspace's
`[patch.crates-io]` points the `apple-codesign` dependency here.

banane's changes:

- `src/macho_signing.rs`, `write_signed_binary`: the signature space
  reserved in `__LINKEDIT` is what Apple's `codesign` reserves (Security's
  `signer.cpp` and `signerutils.cpp`): the superblob's exact size with the
  CMS blob counted as 18000 bytes (its default `cmssize`) when signing with
  an identity, rounded up to 16 bytes; for an ad hoc signature, exactly its
  own size. The reservation is in the load commands that code slot 0 hashes,
  so with this, banane's CDHashes match Apple's for the same binary
  (`apple_reserved_size`).
- `src/signing_settings.rs`: entitlements set as XML are embedded exactly
  as given (Apple's `codesign` embeds the `--entitlements` file verbatim,
  trailing newline and all), not re-serialized from the parsed plist.
- `src/lib.rs`: no `cli` module, and upstream's warnings are allowed.

Meant for upstream; drop this copy once a release has the change.
