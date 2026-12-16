# Vendored dependencies

These crates are exact copies of the published crates (same version, `.cargo-ok` removed), with
the small patches listed below. They replace the registry crates through `[patch.crates-io]` in
the root `Cargo.toml`, so version numbers and the dependency graph are unchanged.

The patches are written to be sent upstream as they are. When a release contains them, delete the
vendored copy and the matching `[patch.crates-io]` line.

The vendored copies are not part of the published `quire-engine` package (see `include` in
`Cargo.toml`); consumers of the crate on crates.io get the upstream crates and the slower soft
mask path. The WASM package is built from this repository, so it has the patches.

To see exactly what differs from upstream:

```sh
diff -ru ~/.cargo/registry/src/index.crates.io-*/hayro-0.10.0 vendor/hayro
```

## Why: soft masks (performance-spec RC6)

hayro renders every soft mask into a pixmap the size of the whole page and converts all of it to
mask values, however small the mask group is. The conversion used three float divisions per pixel
and was 57% of the profile of the worst remaining file. Output must stay byte-identical, which
`tests/soft_mask.rs` and `tests/mask_luminance.rs` check.

## vello_common 0.4.0 (`vendor/vello_common`)

Only `src/mask.rs` changed.

1. **Vectorized luminance.** `Mask::new_luminance` computed
   `(r/255 * 0.2126 + g/255 * 0.7152 + b/255 * 0.0722) * 255 + 0.5` per pixel in scalar `f32`.
   It now runs 16 pixels at a time with `fearless_simd` (the crate's existing SIMD layer),
   performing exactly the same IEEE-754 single precision operations in the same order, so the
   result is bit-identical by construction rather than approximately equal (an integer
   approximation is *not*: 253 of the 2^24 colors round differently). Pixels that do not fill a
   16-pixel block use the old scalar formula. If the next 16 pixels equal the previous 16, the
   previous result is reused (masks are mostly flat).
   Equivalence is checked for all 2^24 (r, g, b) combinations, which covers every premultiplied
   pixel because alpha does not take part: natively (`tests/mask_luminance.rs`, runs the SIMD path
   of the machine) and in WASM with `simd128`.
2. **`Mask::from_pixmap_window`** (new, additive). Builds a mask of a given size from a pixmap that
   holds only a window of it, treating every pixel outside of the window as a given `outside`
   pixel, and optionally maps the values through a 256-entry lookup table (a PDF transfer
   function). This lets callers skip creating, rendering and converting the parts that were never
   drawn to. With a window covering the whole mask it is identical to `new_luminance` /
   `new_alpha` plus the table.

Upstream PR text: "Vectorize the luminance conversion of `Mask` (bit-identical to the scalar
version) and add `Mask::from_pixmap_window` for masks of which only a part was rendered."

## hayro-interpret 0.10.0 (`vendor/hayro-interpret`)

Only `src/x_object/soft_mask.rs` changed.

1. **`SoftMask::bounding_box()`** (new, additive). The device space bounding box of the mask
   group (`root transform * group matrix * /BBox`), i.e. the box the group's content is clipped
   to. It is computed from exactly the transform and box that `FormXObject::draw` clips with.

## hayro 0.10.0 (`vendor/hayro`)

Only `src/mask.rs` changed.

1. **Soft masks are rendered and converted for their bounding box only.** `draw_soft_mask` keeps
   the scene at page size and in page coordinates (so all geometry, and therefore every
   anti-aliased pixel, is computed exactly as before) but asks vello_cpu to copy only a window
   around `SoftMask::bounding_box()` (one pixel of margin) into a window-sized pixmap, using
   `RasterizerSettings::offset`. The window is converted with `Mask::from_pixmap_window`; the rest
   of the mask has the value of the backdrop (a transparent pixel, or the `/BC` color), which is
   read from a margin pixel of the window. The transfer function is applied through a 256-entry
   table built once instead of through a per-pixel `Vec` round trip. If the box is not finite the
   whole page is used; if it is entirely off the page a single pixel is rendered.
2. In debug builds (`cargo test`) every soft mask is also rendered over the whole page and
   compared with the window, to assert that nothing is drawn outside the box and that cropping the
   render does not change a pixel.

Upstream PR text: "Only render and convert the bounding box of a soft mask. A page-sized pixmap
was allocated, rendered and converted to luminance for every soft mask, even for tiny masks."

## Not done, upstream opportunity

With the above, the remaining cost of a page that paints through a page-sized soft mask is in
vello_cpu 0.4's masked fill (`fine/lowp/mod.rs` `blend`): it samples the mask one pixel at a time
with bounds checks (about 28% of the time of a 150 dpi test page in WASM) and takes the generic
blend path instead of the plain alpha composite path used without a mask. Making that exact
(byte-identical) needs care, so it was left alone.
