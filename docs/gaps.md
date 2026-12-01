# Gaps: banane's structured failure output

When a build fails because banane or cerise is missing something, banane
records a **gap**: a JSON object describing what was missing, with a stable
fingerprint. Gaps are what agents and App Centre work from.

## Where gaps go

- Set `BANANE_GAPS_FILE=/path/to/gaps.jsonl` and every gap is appended to that
  file, one JSON object per line.
- banane also prints a one-line summary of each gap to stderr after the normal
  Xcode-style log: `banane: gap <fingerprint> <kind> <component> <subject>`.

## Record format (`banane.gap/1`)

```json
{
  "schema": "banane.gap/1",
  "fingerprint": "3f2a9c1e0b7d4a55",
  "kind": "missing-symbol",
  "tool": "xcodebuild",
  "phase": "link",
  "component": "cerise:UIKit",
  "subject": "_OBJC_CLASS_$_UIStackView",
  "message": "ld64.lld: error: undefined symbol: _OBJC_CLASS_$_UIStackView",
  "location": "/path/to/ViewController.m:12:5"
}
```

| Field | Meaning |
| --- | --- |
| `fingerprint` | First 16 hex digits of SHA-256 over schema, kind, tool, component and subject. Stable across machines and runs. |
| `kind` | `missing-header`, `missing-declaration`, `missing-symbol`, `unsupported-feature`, `unreadable-input` or `tool-failure`. |
| `tool` | The banane tool that hit it (`xcodebuild`, `actool`, ...). |
| `phase` | The build step: `compile`, `link`, `compile-assets`, `process-info-plist`, `run-script`, ... |
| `component` | Where the fix most likely belongs: `cerise:<Framework>`, `cerise:libc`, `banane:<tool>`, `project` or `unknown`. |
| `subject` | The normalised thing that is missing, e.g. a header path, symbol, `UILabel setAdjustsFontSizeToFitWidth:` or `asset catalog`. |
| `message` | The original diagnostic, for humans. Not part of the fingerprint. |
| `location` | Where in the app it was hit, if known. Not part of the fingerprint. |

Two apps that hit the same missing UIKit class produce the same fingerprint,
so gaps can be deduplicated and tracked to a fix.

## What is and isn't a gap

Only failures that point at the SDK or at banane are classified precisely.
An ordinary mistake in the app's own code (a typo, a type error) is recorded
as `tool-failure` with component `unknown`, so it still shows up but is not
mistaken for an SDK gap.
