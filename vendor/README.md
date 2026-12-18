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

## Upstream versions

| Crate | Upstream version (crates.io) | Upstream commit (`.cargo_vcs_info.json`) |
| --- | --- | --- |
| hayro | 0.10.0 | `3edadef18b22fa36c9e836306beac99282fa1ff7` (LaurenzV/hayro) |
| hayro-font | 0.6.0 | `3edadef18b22fa36c9e836306beac99282fa1ff7` (LaurenzV/hayro) |
| hayro-interpret | 0.10.0 | `3edadef18b22fa36c9e836306beac99282fa1ff7` (LaurenzV/hayro) |
| hayro-syntax | 0.10.0 | `3edadef18b22fa36c9e836306beac99282fa1ff7` (LaurenzV/hayro) |
| vello_common | 0.4.0 | `b7e8f523b45c07a5edb806bb7241ef5afe34a882` (linebender/vello) |
| vello_cpu | 0.4.0 | `b7e8f523b45c07a5edb806bb7241ef5afe34a882` (linebender/vello) |
| zune-jpeg | 0.5.15 | `31d81fed7551c8ccea456d9d8e2b1fd8bebb6995` (etemesi254/zune-image, `crates/zune-jpeg`) |

These versions are pinned exactly (`=x.y.z`) in the root `Cargo.toml`: on the `hayro` dependency
and on every `[patch.crates-io]` entry (and the same entries in `fuzz/Cargo.toml`). If a vendored
copy is replaced by a different version, cargo refuses to build until the pins and this table are
updated together. Updating means: take the new published crate, re-apply the patches below, and
update the pins, this table and `Cargo.lock` in one change.

## Why: soft masks (performance-spec RC6)

hayro renders every soft mask into a pixmap the size of the whole page and converts all of it to
mask values, however small the mask group is. The conversion used three float divisions per pixel
and was 57% of the profile of the worst remaining file. Output must stay byte-identical, which
`tests/soft_mask.rs` and `tests/mask_luminance.rs` check.

## vello_common 0.4.0 (`vendor/vello_common`)

`src/mask.rs` changed as follows (and `src/paint.rs` and `Mask::data` for coverage maps, below).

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

`src/x_object/soft_mask.rs` changed for soft masks; for Type3 fonts see "Why: embedded Type1, CFF
and Type3 fonts" below.

1. **`SoftMask::bounding_box()`** (new, additive). The device space bounding box of the mask
   group (`root transform * group matrix * /BBox`), i.e. the box the group's content is clipped
   to. It is computed from exactly the transform and box that `FormXObject::draw` clips with.

## hayro 0.10.0 (`vendor/hayro`)

`src/mask.rs` changed (and, for the crop below, the callers of `apply_soft_mask`).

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

### Soft masks cropped to the masked draw (`mask.rs`, `lib.rs`, `path.rs`, `image.rs`, `glyph.rs`)

Why: a mask group usually has the page as its `/BBox`, while the object it masks is small. A page
with 40 objects of 100 x 80 pt, each with its own soft mask, took 186 ms at 150 dpi (MuPDF: 12 ms),
nearly all of it computing 40 page-sized masks.

1. `apply_soft_mask` takes the device-space box of the draw it is set for, and the mask is
   rendered and converted only for the window around the group's box intersected with the window
   around the draw's box (rounded outward, one pixel more margin than the group window). The boxes:
   fills, the path's control box; strokes, the control box inflated by
   `width / 2 * max(miter_limit, sqrt 2)` (the bound that was already used to skip off-page
   strokes); images, the image rectangle inflated by 3 image pixels and then 5 device pixels (the
   interpolation padding of 2 pixels, possibly of a downsampled copy). Glyph runs and
   transparency groups pass no box and get the mask as before.
2. Inside the window every mask value is computed exactly as before (same scene, only the copied
   window shrinks). Outside of it, inside the group's window, the values are wrong, but the draw has
   no coverage there and a zero-coverage pixel is left unchanged whatever the mask value. Outside of
   the group's window the mask still has the backdrop value (which is not zero for a luminosity mask
   with `/BC`): if the draw reaches past a side of the group window, the cropped window ends at that
   side too, so the backdrop is sampled from its margin pixels as before.
3. Cache: `soft_mask_cache` keeps per mask key at most one cropped mask, with its window, and one
   full mask. A draw whose window lies inside the cached cropped window reuses it; any other draw
   computes the full mask, which is then used for every later draw. So a mask shared by many draws
   costs at most one cropped and one full computation.
4. The debug check (`assert_window_matches`, was `assert_uniform_outside`) still renders the whole
   page for every mask and asserts that the window matches it and, where the backdrop is used, that
   every pixel outside the group's window equals it.

`tests/soft_mask_crop.rs` pins the output of 18 kinds of masked objects through 7 masks (and of
all of them through one shared mask) to hashes recorded before this change.

Upstream PR text: "Render a soft mask only for the pixels the masked draw can touch. The mask group
often spans the page while the masked object is small."

## Why: text pages (render at 150 dpi, performance-spec)

A page of black text spends its time in per-glyph work, not in rasterizing glyphs (those come from
the glyph cache): about 1 microsecond per glyph for the rectangle fill, the encoded image paint and
the compositing of a tiny bitmap, plus, for pages with the standard 14 fonts, a perfect-hash and
SipHash lookup of the glyph name for every glyph. Output must stay byte-identical, which
`tests/text_render.rs` checks (hashes recorded from the unmodified engine).

## hayro-font 0.6.0 (`vendor/hayro-font`)

`src/standard_font.rs` and `src/lib.rs` changed.

1. **Cached widths for the standard fonts.** `StandardKind::glyph_stretch` and `glyph_width`
   looked up `code_to_ps_name(code)` and then `StandardFont::get_width(name)` (a `phf` map, which
   hashes the name with SipHash) for every glyph that is shown. The result only depends on the
   code, so it is now computed on first use and kept in a 256-entry table of `AtomicU32` (the
   bits of the `f32`, or a marker for "no width"). Same values, so the same output. This took
   about 14% off a Helvetica text page at 150 dpi in WASM and 24% at 72 dpi.
2. **Cheaper `GlyphIdentifier::glyph_key`.** It SipHashed the glyph and the font program on every
   call, once per glyph shown. The font program already has a 128-bit `content_hash()`, so the
   key is now that hash xor the glyph id times an odd constant: for one font this is injective
   (distinct glyphs never share a key); across fonts two keys only collide when the 128-bit
   content hashes differ by exactly the difference of the glyph terms. The keys are only used as
   cache keys.

Upstream PR text: "Cache the width of the standard-font glyph of each code instead of looking it
up by name for every glyph that is drawn, and derive `glyph_key` from the font's content hash
instead of hashing again."

## hayro 0.10.0, text (`vendor/hayro`, `glyph.rs`, `glyph_cache.rs`, `lib.rs`, `mask.rs`)

Besides the soft mask change above:

1. **Combined glyph bitmaps.** A cached glyph used to be drawn with one `fill_rect` of its bitmap
   each. Neighboring glyphs of a run are now copied into one bitmap (at most 128 glyphs, 4096 x 96
   pixels, glyphs at most 24 pixels apart) that is drawn with one fill. Pixels no glyph covers are
   fully transparent, which composites to the pixel below, and a glyph that would share a
   non-transparent pixel with one already in the bitmap starts a new bitmap, so each pixel is
   composited once with the value it had before. This removes most of the per-glyph strip
   generation, paint encoding and command bucketing (about 40% of the time of a text page at
   150 dpi in WASM).
2. **Only where that is exact.** vello_cpu composites tiles that a rectangle covers completely
   slightly differently (rounding of `(bg * (255 - a) + 255) >> 8 + src` against
   `(bg * (255 - a) + src * mask + 255) >> 8`) from tiles it covers partly, so a different
   rectangle can change a pixel by one. For black text on an opaque target both give the same
   value. So bitmaps are only combined for opaque black text (`color == BLACK`, so no tint and no
   opacity), with the normal blend mode, no soft mask, outside of transparency groups, and on a
   target that is cleared to an opaque color. The last one is new API: `RenderSettings::opaque_target`
   (default `false`, so other users of `hayro::render*` are unaffected).
3. **Blend modes on the page redraw it.** If a root-level draw or group has a blend mode other
   than normal, vello_cpu draws the whole page into a transparent buffer first (`root_is_blend_target`),
   so the target is not opaque after all, including for text that came before the blend mode.
   `render_into` notices this (`Renderer::blend_seen`) and, only if bitmaps were combined,
   `reset()`s the context and draws the page again without combining. With `opaque_target` set
   the context must therefore be empty when `render_into` is called.

Upstream PR text: "Combine the bitmaps of neighboring cached glyphs into one fill" (with the
exactness conditions above, or as an opt-in).

6. **One byte per pixel.** Cached glyphs and combined bitmaps are coverage maps (`vello_cpu::Mask`,
   one byte per pixel) instead of RGBA pixmaps of `(0, 0, 0, coverage)` pixels, drawn through the
   new `ImageSource::Coverage` (see vello_common and vello_cpu below). Zeroing, or-ing and the
   overlap check of combined bitmaps touch a quarter of the bytes.

## Why: text pages with a shared font (render 40 pages, performance-spec)

A profile of 40 text pages sharing one embedded TrueType font (native and WASM) showed that glyphs
are *not* rasterized again per page or per position (the glyph cache is keyed by a 1/4-pixel
bucket and shared across pages, and rasterization was below 1% of the time), and that the font is
not decoded per page either. The time went to per-glyph bookkeeping in hayro (two cache lookups per
glyph), to copying glyph bitmaps into the combined bitmaps (one `memcpy` call per glyph row) and to
vello_cpu painting those bitmaps through the generic image sampler. Output stays byte-identical:
`tests/text_render.rs` and `tests/glyph_memo.rs` hold hashes recorded before these changes.

4. **Per-page glyph memo** (`glyph_cache.rs` `memo_glyph`, `GlyphMemo`). A direct-mapped table of
   512 entries, owned by the `Renderer` of a page, keyed by the glyph key, the hinting flag and the
   bits of the linear part of the transform. It holds the outline from the outline cache, whether
   it was hinted, and per sub-pixel offset what the glyph cache returned (or that the glyph is too
   large to cache). Both caches always return the value they returned first for a key, so a hit
   gives the same result as the two lookups it replaces.
5. **Combining bitmaps by or-ing rows.** Columns at or right of the right edge of the glyphs already
   in a combined bitmap are still zero, so or-ing a glyph row in is the same as copying it, and the
   loop no longer turns into a `memcpy` call for every row of a few dozen bytes.

## Coverage maps (vello_common `src/paint.rs`, `src/mask.rs`; vello_cpu `src/fine/`)

Text at 150 dpi was slow per pixel, not per glyph: every pixel of a glyph bitmap went through the
image painter (16 bytes copied per column), then a tint pass over the whole buffer, then the
compositing pass. Glyph renderers composite one-byte coverage straight into the destination.

- vello_common: `ImageSource::Coverage(Mask)` (new, `#[doc(hidden)]`): a coverage map that stands
  for a pixmap of premultiplied `(0, 0, 0, coverage)` pixels. `Mask::data()` (new, additive).
- vello_cpu: in `Fine::indexed_fill`, a coverage image with the normal blend mode and no mask, whose
  columns are sampled exactly as the integer-step shortcut of the plain nearest-neighbor painter
  (conditions repeated: no skew, nearest neighbor, x advance 1, pad extend in x, start halfway
  between two integers; rows computed with the painter's own `f32` operations) goes to the new
  `FineKernel::composite_coverage`. The u8 kernel paints, tints and composites in one pass with the
  same operations as before (the tint of `apply_tint`, then the `alpha_composite_inner` of the
  `fill` or `alpha_fill` path, depending on per-pixel alphas), transposing 16 columns of the map
  at a time, and skips 8-pixel blocks without coverage (a zero source leaves the destination as
  it is on both paths). The f32 kernel has no such path; it, and every other case, turns the map
  into the RGBA pixmap it stands for and takes the general path.

Byte-identical: `tests/coverage_blit.rs` draws the same coverage both ways through the whole
pipeline (every coverage value against every opaque grey, a colour ramp and random translucent
destinations; untinted, 19 tint colours including translucent ones and a multiply tint; whole-pixel,
fractional, padded and partly off-target rectangles; u8 and f32 pipelines) and compares every byte.

Tried and dropped: combining tinted glyphs as well. That is only exact if every pixel is composited
the way its own glyph's rectangle would have (edge tiles round differently, see above), which needs
a second per-pixel map; it was byte-identical but 6-35% slower in WASM than drawing tinted glyphs one
by one. Also tried: a reused scratch bitmap for combining (no measurable change) and a shortcut for
fully covered opaque blocks (no measurable change).

Upstream PR text: "Add a one-byte coverage image source and composite it with a fused tint and
source-over kernel in the u8 pipeline (bit-identical to the RGBA image path)."

## vello_cpu 0.4.0 (`vendor/vello_cpu`)

Changed: `src/fine/common/image.rs`, `src/fine/mod.rs`, `src/fine/lowp/mod.rs` (the blank-row
skip below, and coverage maps, above).

1. **Integer-step fast path for `PlainNNImagePainter::paint_u8`.** When the image is sampled with an
   x advance of exactly 1, no skew, pad extend, a start position exactly halfway between two
   integers and positions far below 2^22, every `f32` sample position `x0 + i` is exact, so the
   clamped and truncated position equals `clamp(floor(x0) + i, 0, width - 1)` computed with
   integers; the pixels are then copied without the per-column float math. Every other case uses
   the unchanged generic loop. This is the case of any image drawn at its own size at a whole-pixel
   offset, such as glyph bitmaps.

Upstream PR text: "Copy pixels directly in the plain nearest-neighbor image painter when the image
is drawn unscaled at a whole-pixel offset (bit-identical)."

2. **Skip the fine stage where a strip row has nothing to draw** (`fine/mod.rs`
   `rasterize_region`). With `TargetInit::Clear` and the u8 kernel (new `FineKernel::solid_rgba8`,
   `None` for the f32 kernel), a row of tiles with no commands is written straight into the target
   as the clear color, instead of filling the scratch buffer and transposing it out through `pack`.
   In a row whose commands are only paint fills (no layers, no isolated background), the columns
   left and right of the commands' combined span are filled the same way and the clear, commands
   and pack run only over that span. `pack` copies u8 values unchanged, so the bytes are the same.
   A blank 150 dpi Letter page went from 0.48 to 0.19 ms in WASM.

Upstream PR text: "Write uncovered strip rows and row margins directly as the clear color instead of
running them through the fine buffer and pack (bit-identical)."

## Why: glyphs composited straight into the target (render at 150 dpi, shared fonts)

After the coverage maps, a text page still spent about two thirds of its time moving glyph pixels:
copying them into combined bitmaps, compositing those through vello_cpu's tile buffers, and packing
the tiles into the target. MuPDF and PDFium both composite a cached glyph's coverage straight into
the destination pixels, and MuPDF keeps glyphs as runs so that empty pixels cost nothing. Output
stays byte-identical: `tests/direct_glyphs.rs` compares every page with hayro's plain render path,
and `tests/text_render.rs` and `tests/glyph_memo.rs` hold hashes from before.

### vello_cpu 0.4.0 (`render.rs`, `dispatch/`, `fine/mod.rs`)

1. **`RenderContext::clear_commands`**, `has_commands`, `can_clear_commands`, `has_layers` (new,
   `#[doc(hidden)]`). `clear_commands` drops everything recorded (commands, strips, encoded
   paints) but keeps the state, transforms and clip stack, which lives in the viewport, so drawing
   can go on as if the dropped part had been rendered already. Single-threaded dispatcher only;
   the multi-threaded one reports that it cannot.
2. **`TargetInit::SrcOver` skips what has nothing to draw** (`rasterize_region`). A strip row
   without commands leaves the target as it is, and in a row of paint fills only the columns of
   the commands are unpacked, drawn and packed. Not with a root blend target.

### hayro 0.10.0 (`direct.rs` (new), `lib.rs`, `glyph.rs`, `glyph_cache.rs`, `clip.rs`)

1. **`render_into_target`** (new). Renders a page into a caller's RGBA8 buffer. With
   `RenderSettings::opaque_target` and an opaque background, a cached glyph that can be combined
   (opaque black, normal blend mode, no soft mask, outside of transparency groups and of
   vello_cpu layers, not in a pattern or Type 3 glyph) and that lies inside every clip, all of
   which are axis-aligned rectangles (tracked per push and pop; the page's crop box clip
   included), is composited into the buffer directly. Before the first such glyph, and before any
   such glyph that follows other drawing, the context is rendered into the buffer (cleared to the
   background the first time, `SrcOver` after that) and its commands are cleared. vello_cpu's u8
   pipeline unpacks and packs the target losslessly, so a page rendered in parts is the same as
   one rendered at once. After 64 partial renders the remaining glyphs of the page go through
   vello_cpu as before. If a blend mode other than normal shows up, the page is rendered again
   without shortcuts, as for combined bitmaps.
2. **The compositing is vello_cpu's** `(bg * (255 - a) + 255) >> 8 + src` for `src = (0, 0, 0,
   a)`, checked for every coverage and channel value in `direct::tests`. A coverage of 0 leaves the
   pixel as it is and a coverage of 255 gives `(0, 0, 0, 255)`.
3. **Glyph runs.** Each cached glyph keeps its non-zero pixels as runs per row
   (`CachedGlyph::runs`, built once when the glyph is cached): spans of non-zero coverage that may
   bridge gaps of up to 4 transparent pixels (compositing those changes nothing), with stretches of
   at least 8 fully covered pixels split off and written as solid black.
4. All `pop_clip` calls go through `Renderer::pop_clip`, which keeps the clip tracking in step.

Measured natively (M2, best of 40, 40 dense pages with one embedded TrueType font, against the
previous commit in the same run): 38.4 to 25.5 ms at 150 dpi, 20.3 to 13.3 ms at 72 dpi.

Upstream PR text: "Composite opaque glyph coverage directly into an opaque target, rendering the
scene in parts around it (bit-identical)."

## Why: embedded Type1, CFF and Type3 fonts (render, performance-spec)

Profiles of pages set in embedded fonts showed per-glyph work that only depends on the font:
Type3 glyph procedures were inflated again for every glyph drawn, and Type1/CFF fonts looked up
the glyph of a code by name (`glyph_by_name`, a name lookup and on a miss a second one with the
normalized name) for every glyph drawn. Both are now cached; the cached values are exactly the
values computed before, so output is byte-identical. `tests/font_caches.rs` holds hashes recorded
before these changes, for fonts that share a program or CharProcs across font dictionaries with
different encodings and Differences, codes mapped to the same or to missing glyphs, and a CharProc
that does not decode. Type3 glyphs are still interpreted every time they are drawn; caching them
as bitmaps would change pixels.

1. **hayro-font, `src/type1.rs`: code-to-glyph memo.** `EmbeddedKind::map_code` keeps its result
   per code in a 256-entry table of `AtomicU32` (`u32::MAX` means not mapped yet). The table
   belongs to one font dictionary (not to the shared font program), whose encoding, Differences
   and program are fixed when it is created, so a code always maps to the same glyph. Racing
   threads can only store the same value, so `Relaxed` is enough and the font stays `Sync`; WASM
   without threads compiles the atomics to plain loads and stores. 1 KiB per embedded Type1/CFF
   font. On embedded Type1/CFF text pages in WASM this took 8% to 12% off at 150 dpi and 14% to 19%
   at 72 dpi (interleaved A/B, same pages before and after).
2. **hayro-interpret, `src/cache.rs`, `src/context.rs`, `src/font/type3.rs`: decoded CharProcs.**
   `InterpreterCache` (one per document, shared by all pages and threads through an
   `Arc<Mutex<..>>`) has a `DecodedStreamCache`, keyed by the stream's `cache_key` (its object
   number, so shared CharProcs and fonts shared by pages are decoded once). `render_glyph` takes
   the glyph program from it. Only data that decoding allocated is kept (an unfiltered stream is
   still borrowed from the file); decode failures are remembered as failures. Memory is bounded:
   a stream decoding to more than 1 MiB, or one that would take the document's total past
   32 MiB, is decoded each time as before. The lock is not held while decoding. On Type3 text pages in WASM this
   took 30% to 39% off at 150 dpi and 33% to 46% at 72 dpi.

Upstream PR text: "Cache the glyph of each code of embedded Type1/CFF fonts, and the decoded
CharProcs of Type3 fonts, instead of looking up / inflating them for every glyph drawn."

## Not done, upstream opportunity

With the above, the remaining cost of a page that paints through a page-sized soft mask is in
vello_cpu 0.4's masked fill (`fine/lowp/mod.rs` `blend`): it samples the mask one pixel at a time
with bounds checks (about 28% of the time of a 150 dpi test page in WASM) and takes the generic
blend path instead of the plain alpha composite path used without a mask. Making that exact
(byte-identical) needs care, so it was left alone.

## hayro-syntax patch

`Pages` walks the page tree lazily: leaves are found, and their `Page` built, only as far as a caller
asks (`get`, `iter`); `len` walks the rest. Results are identical to the eager walk (same order,
inheritance, cycle and leniency rules, `/Count` is still ignored). `Pages` no longer derefs to a
slice; it offers `get`, `len`, `is_empty`, `first`, `last`, `iter` and `Index<usize>`.

## Masked draws, faster (vello_common `src/mask.rs`; vello_cpu `src/fine/`)

Byte-identical speedups for soft-masked draws: `Mask::from_pixmap_window` applies a transfer
function by looking a value up only when it changes along a row (masks are mostly runs);
`Fine::blend` (lowp) reads the mask 16 columns at a time with SIMD zips instead of 8 bounds-checked
byte loads per two columns (`Mask::rows16`, `column4`), skips 8-pixel groups whose mask is all zero
(`(255 * bg + 255) >> 8 == bg`, so the result is the background), and inlines the `SrcOver`
composite with a mask (`compose::src_over_masked`, the same operations as `ComposeExt::compose`).
`Fine::mask` (layers) returns early when the mask over the span is all 255 or all 0
(`Mask::uniform4`). `tests/soft_mask_timing.rs` is an ignored timing probe.

## Why: JPEG images in WASM (zune-jpeg, performance-spec)

A profile of book covers (full page JPEGs) in WASM showed about 70% of the time in zune-jpeg, which
has SIMD kernels for x86 (AVX2) and aarch64 (NEON) only and runs its scalar code on `wasm32`:
integer IDCT 6-33%, YCbCr to RGB 14-17%, and a few percent for the 4x4 IDCT and the up-samplers.
Output must stay byte-identical to the scalar path.

## zune-jpeg 0.5.15 (`vendor/zune-jpeg`)

The wasm kernels (1 to 5) are additive: new files and the dispatch that selects them. Items 6 to 9
change existing code, with the same output (checked by `src/bitstream_tests.rs`, see below). The
wasm kernels are gated by `#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]` (wasm has
no runtime feature detection; the build passes `-C target-feature=+simd128`), so other targets
compile exactly the code they did before.

1. **`src/idct/wasm_simd.rs`**: integer IDCT (`idct_int`) and 4x4 IDCT (`idct4x4`) with the
   `core::arch::wasm32` intrinsics, a translation of the scalar and NEON code. The same constants
   and shifts, and 32 bit lanes that wrap exactly like the scalar `wrapping_*` operations; the
   i32 to i16 narrowing saturates before the clamp to 0..=255, which equals clamping the i32. The
   DC-only shortcut of the scalar code is taken too (its formula differs from the general one).
   The input block is left untouched (the callers re-zero it).
2. **`src/color_convert/wasm_simd.rs`**: 16 pixel YCbCr to RGB, BGR, RGBA and BGRA (i16 level
   shift, exact 16x16 to 32 bit products, same constants and rounding, saturating narrows).
3. **`src/upsampler/wasm_simd.rs`**: horizontal, vertical and h+v up-samplers (a port of the NEON
   ones).
4. **`src/unsafe_utils_wasm.rs`**: the only `unsafe` in the wasm kernels, four 16 byte
   `v128_load`/`v128_store` wrappers that take fixed-size array references (the intrinsics for
   arithmetic and shuffles are safe).
5. Dispatch in `idct.rs`, `color_convert.rs`, `upsampler.rs`, and `mod unsafe_utils_wasm` in
   `lib.rs`.
6. **YCbCr to RGB** (`color_convert/wasm_simd.rs`): fewer operations than the scalar formula, same
   result for the 0..=255 samples the IDCT and up-samplers produce. `y * 16384` is a multiple of
   `1 << 14`, so `(y * 16384 + t) >> 14 == y + (t >> 14)`; r and b use
   `i16x8.q15mulr_sat_s(2 * x, coefficient)` (`(2xC + 16384) >> 15` is `(xC + 8192) >> 14`, which
   differs from the scalar `(xC + 8191) >> 14` only when `xC` is 8192 mod 16384, which cannot
   happen for `x` in -128..=127); g is `i32x4.dot_i16x8` on interleaved (cr, cb). All 2^24 (Y, Cb,
   Cr) are compared with the scalar code.
7. **Row based conversion** (`ycbcr_row_wasm`, used from `worker.rs`): converts a whole row instead
   of calling through the function pointer for every 16 pixels, so the constants stay in registers.
8. **Huffman decoding** (`bitstream.rs`, baseline `decode_mcu_block` only): the bit buffer and bit
   count live in locals for the whole block instead of being loaded and stored through `&mut self`
   for every symbol (the compiler could not keep them in registers); the DC symbol and the AC
   symbols with a code of at most `HUFF_LOOKAHEAD` bits are decoded without leaving the locals,
   and only longer codes and refills synchronise with `self`. Same bit operations (including
   `get_bits`' rotate and the `bits_left` wrapping), so truncated and corrupt streams behave as
   before.
9. **End of block in the fast table** (`huffman.rs`): `ac_lookup_eob` is `ac_lookup` plus entries
   for the end of block code (value 0, low bits the code length). A separate table because the
   progressive decoder reads `ac_lookup` and must keep seeing 0 for that code.

`src/bitstream_tests.rs` builds baseline JPEGs from random coefficients with a small entropy
encoder (own Huffman tables with codes of 1 to 16 bits, restart markers, 0xFF stuffing, gray, 4:4:4,
4:2:0, 4:2:2, 4:4:0 and 4:1:1, partial edge blocks, extreme coefficients, ZRL runs) and truncates
each at four places; with five small `cjpeg` files (progressive, optimised tables, restart markers,
gray; synthetic images) embedded in `src/bitstream_fixtures.in`. The pixel hashes (or the failure)
are compared with the hashes the decoder gave before items 6 to 9 (from the same crate without the
patches), on the host and under WASI. `cargo test --lib print_hashes -- --ignored --nocapture`
prints them.

Each kernel file has unit tests that compare it with the scalar code: all 2^24 (Y, Cb, Cr) values
and random 0..=255 values for color conversion (the range the decoder produces); random, quantizer-scaled, full
i32 range and extreme coefficient blocks for the IDCTs; all lengths 3..260 for the up-samplers.
The kernels only exist on wasm32, so the tests run under WASI with Node:

```sh
RUSTFLAGS="-C target-feature=+simd128" \
CARGO_TARGET_WASM32_WASIP1_RUNNER="node $PWD/vendor/zune-jpeg/wasi-test-runner.mjs" \
  cargo test --release --target wasm32-wasip1 --manifest-path vendor/zune-jpeg/Cargo.toml
```

(needs `rustup target add wasm32-wasip1`). `wasi-test-runner.mjs` is not part of upstream.

Upstream PR text: "Add wasm32 simd128 kernels for the IDCT, YCbCr conversion and up-sampling,
bit-identical to the scalar code."
