# NIBArchive (compiled nibs)

Notes on the compiled nib format used inside `.storyboardc` bundles and in
`.nib` files compiled from xibs, for
`crates/nib-archive` and banane's `ibtool`. They come from public
descriptions of the format and from observing Xcode's output for our own
storyboards and xibs (conformance `corpus/ibtool/` and
`apps/hello-assets/reference/`).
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

A view controller's navigation item goes in its controller nib as
`UINavigationItem`: title, a matching `UIAttributedTitle`, the bar button
items (`UILeftBarButtonItem` plus a one-item `UILeftBarButtonItems`), an
empty `UICenterItemGroups` and `UILargeTitleDisplayMode` 0. A system bar
button item writes `UIEnabled`, `UIIsSystemItem`, `UISystemItem` (the
`UIBarButtonSystemItem` value) and `UIStyle` 1. Its actions become
`UIRuntimeEventConnection`s with no event mask, after the outlets.

A navigation controller scene (`Navigation.storyboard`) gets one nib with:

- A second `UIStoryboardPlaceholder`, listed first, for the root view
  controller.
- The navigation controller's `UIClassSwapper`, holding
  `UIChildViewControllers` and `UIViewControllers` (the root view
  controller), `UIDefinesPresentationContext`, `UIModalPresentationStyle`
  and `UINavigationBar`.
- A copy of the root view controller's swapper, with
  `UIParentViewController`, whose navigation item points at the bar.
- The bar, a `UINavigationBar`. It is locked, uses directional zero
  margins, and its `UIItems` are the navigation item. Its delegate is the
  controller, with bar position 2 and translucence 1. Xcode gives it its
  own geometry (0 × 54 for a form sheet) rather than the document's
  frame.

The root view controller still gets its own nibs.

A stopped activity indicator that hides when stopped is written hidden.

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

## Xibs

A xib compiles to one nib. Its top-level objects are the placeholders
(`UIProxyObject`s; the files owner's class is not recorded) and the
top-level views, in document order. `UINibObjectsKey` lists the top-level
objects, then the rest of the document tree breadth first: under each view,
its layout guide placeholders, its constraints, its subviews, and objects
such as a collection view's layout. A table view cell lists its content
view and then the content view's subviews; a collection view cell lists only
the content view's subviews.

- A top-level `<view>` without `freeformSimulatedSizeMetrics` takes the
  document device's size.
- A custom class becomes a `UIClassSwapper` with `UIClassName` (the Swift
  runtime name, `_TtC<len><module><len><class>`, for module classes) and
  `UIOriginalClassName`.
- Connections: outlet collections, then outlets, then actions
  (`UIRuntimeEventConnection` with `UIEventMask`), each sorted by label. An
  outlet collection is one connection whose destination is an array.
- `UIViewDoesNotTranslateAutoresizingMaskIntoConstraints` is written only
  for views a constraint refers to, and for a stack view's arranged subviews.
- Content hugging is written when it differs from the class's own default
  (250/250 for most views, 250/750 for progress views, 750/750 for activity
  indicators and switches).
- A switch's frame is also restored through a `UINibKeyValuePair` (key path
  `frame`, an `NSValue` rect) in `UINibKeyValuePairsKey`.
- Xcode 27.2 writes its own values for `systemBlueColor` and
  `secondarySystemFillColor`, whatever the document's resources say, and
  names a custom grey of exactly 1.0 `whiteColor`.
- Fonts with a text style carry `UIIBTextStyle`, point size 0 and no
  descriptor (the large title style comes out as an empty font). System
  fonts with a weight carry a `CT...Usage` name in their descriptor; named
  fonts carry `NSFontNameAttribute` and are not system fonts.
- Colours in other spaces are converted to extended sRGB and written as
  floats only: Display P3 (banane uses the published primaries and comes
  within 2e-4 of Xcode), calibrated white (gamma 1.8), calibrated RGB
  (approximated as gamma 1.8). `NSRGB`/`NSWhite` strings use three
  significant digits. `systemOrangeColor` is another colour Xcode writes
  with its own value.
- A collection view cell's content view is written as a plain view. What
  happens to the cell's own constraints depends on the content view
  (`Lists.xib`, `Extras.xib`). If the content view has an id, the
  constraints that refer to the cell are dropped. If it has none, every
  constraint and the safe area guide move to the content view, with the
  cell read as the content view. The content view stops translating its
  autoresizing mask, and the cell gets four constraints pinning its
  leading, trailing, top and bottom edges to the content view. Those
  constraints carry the identifier `UIIBSystemGenerated` and are not in
  the objects list. This happens with or without a safe area guide
  (`Web.xib`). The cell lists the content view's subviews, then the moved
  constraints.
- `UIWebView` still compiles, with a deprecation warning. It writes
  `UIDelegate` nil and `UIDataDetectorTypes` 1 after the common view keys.
- Open question: `Web.xib`'s 393 × 600 top-level view, with flexible
  right and bottom margins, comes out at the device's 393 × 852, and its
  subviews are resized to match. Top-level views with flexible width and
  height keep their size. banane keeps the document's frame for now.
- A button state's `titleShadowColor` is `UIShadowColor` in its
  `UIButtonContent`. A flow layout writes non-zero header and footer
  reference sizes, header first.
- Sliders (`Bars.xib`) write `UIDisabled`, then `UIValue`, `UIMinValue`
  and `UIMaxValue` when they differ from 0, 0 and 1, `UIContinuous` only
  when off, the track and thumb colours (`UIMinimumTintColor`,
  `UIMaximumTintColor`, `UIThumbTintColor`) and `UIBehavioralStyle` 0.
  Sliders and toolbars always write their content hugging (250/250).
- Toolbars write `UIBarStyle` (when not default), `UIItems`, `UIBarPosition`
  1 and `UIBarTranslucence` 1. Their bar button items follow the toolbar's
  subviews in the objects list. An item writes `UIEnabled` only when
  enabled, `UIStyle` unless plain (no `style` attribute means bordered, 1),
  `UIHidesSharedBG` for flexible and fixed spaces (not other plain
  items), then `UIWidth`, `UITag`, `UITitle` and `UIImage` (a
  `UIImageNibPlaceholder`, as for image views). Its action is a `UIRuntimeEventConnection` without
  `UIEventMask`. Actions are ordered by event mask (none first), then by
  label.
- `Bars.xib`'s 500-point-high view grows to the device's 852, and Xcode
  moves its toolbars down with their flexible top margins; banane keeps
  their document frames (see the open question above).
- Table views write no vertical scroll indicator key, and "no separator"
  only as `UISeparatorStyleIOS9AndLater`.

Element support is limited to what the corpus has observed; anything else is
reported as a gap rather than guessed.
