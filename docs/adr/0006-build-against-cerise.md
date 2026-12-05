# 0006. Build against cerise, ABI-compatible from day one

- **Status:** Accepted
- **Date:** 2026-12-05 (decided with the first design, December 2026)

## Context

Apple's iOS SDK can't be used or redistributed off a Mac, and Pomme Labs'
clean-room rules forbid giving its files to contributors or agents. Apps
banane builds must still run on real iPhones, and later in pomme.

## Decision

banane builds against [cerise](https://github.com/pommelabs/cerise), Pomme
Labs' clean-room iOS SDK, laid out like Apple's (headers, `.tbd` stubs,
`.swiftinterface` files). `xcrun --sdk` and `SDKROOT` resolve to an
installed cerise version. cerise's surface matches Apple's binary interface
(install names, symbols, Objective-C class names, Swift mangling) from the
start, not just its source interface.

## Consequences

- A banane build runs on a device against Apple's real frameworks, and in
  pomme against cerise's runtime, without rebuilding.
- cerise grows as conformance apps hit missing headers and symbols, which
  banane reports as gaps.
- banane's own work (formats such as `Assets.car` and nibs, signing) is
  clean-room too: public documentation and observed inputs and outputs, never
  Apple's code or SDK files.
