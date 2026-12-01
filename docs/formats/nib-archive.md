# NIBArchive (compiled nibs)

Notes on the compiled nib format used inside `.storyboardc` bundles, for
`crates/nib-archive` and banane's `ibtool`. They come from public
descriptions of the format and from observing Xcode's output for our own
storyboards (conformance `corpus/ibtool/` and `apps/hello-assets/reference/`).
No Apple code or SDK files were used.

## File

Little-endian. Header: `"NIBArchive"`, `1`, `10`, then (count, offset) for
objects, keys, values and classes. Sections follow in that order.

- Varints: 7 bits per byte, least significant first; the **last** byte has
  its high bit set.
- Object: varint class index, varint first value index, varint value count.
- Key: varint length, bytes.
- Value: varint key index, type byte, data. Types: 0–3 int8/16/32/64,
  4 false, 5 true, 6 float, 7 double, 8 data (varint length + bytes), 9 nil,
  10 object reference (`u32`).
- Class: varint name length (including NUL), varint fallback count, fallback
  class indexes (`u32`), name, NUL. `UIColor` lists `NSColor`.

## Storyboards

A `.storyboardc` holds an `Info.plist` (`UIViewControllerIdentifiersToNibNames`,
`UIStoryboardDesignatedEntryPointIdentifier`, `UIStoryboardVersion` 1) and two
nibs per view controller:

- `<storyboard id>` or `UIViewController-<id>`: top-level objects are the
  `IBFilesOwner`, `IBFirstResponder` and `UIStoryboardPlaceholder` proxies and
  a `UIClassSwapper` (class name, original class `UIViewController`, the view
  nib's name, the storyboard identifier). Outlets `storyboard` and
  `sceneViewController` connect them.
- `<vc id>-view-<view id>`: the view hierarchy, with a `view` outlet from the
  files owner. Outlets from the view controller into the view go through an
  `UpstreamPlaceholder-1` proxy, which the controller nib maps to the
  controller in `UIExternalObjectsTableForViewLoading`.

Every nib's root is an `NSObject` with `UINibTopLevelObjectsKey`,
`UINibObjectsKey`, `UINibConnectionsKey`, four empty arrays and
`IBUINibLNEVersionKey` 1. Arrays are `NSArray`/`NSMutableArray` with
`NSInlinedValue` true and one `UINibEncoderEmptyKey` per element;
dictionaries alternate keys and values the same way.

Views store `UIBounds` and `UICenter` as data: a `0x07` byte and doubles.
Constraints use `NSFirstItem`, `NSFirstAttribute(V2)`, `NSRelation`,
`NSMultiplier`, `NSSecondItem`, `NSSecondAttribute(V2)`, `NSConstant(V2)` and
`NSPriority`, omitting defaults. A constraint on the safe area attaches a
`UILayoutGuide` (`UIViewSafeAreaLayoutGuide`) to its view, with four system
constraints. See `crates/banane/src/ibtool.rs` for the full key list per
class.
