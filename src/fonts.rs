//! Embedded TrueType fonts for full-Unicode text (stamps, FreeText annotations, form fields).
//!
//! A caller-supplied TrueType (`glyf`-based) font is embedded as a composite font:
//! a `Type0` font with `/Identity-H` encoding wrapping a `CIDFontType2` descendant. Text is shown
//! as hex strings of 2-byte glyph IDs. The font is subsetted to the glyphs actually used (via the
//! `subsetter` crate), glyph IDs are remapped densely from 1, and a `/ToUnicode` CMap is written so
//! text extraction and search round-trip.
//!
//! Limitations: no text shaping (no ligatures, RTL reordering, or kerning), and OpenType fonts with
//! PostScript (`CFF`) outlines are rejected.

use std::collections::BTreeMap;
use std::fmt::Write;

use skrifa::instance::{LocationRef, Size};
use skrifa::raw::TableProvider;
use skrifa::string::StringId;
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use subsetter::GlyphRemapper;

use crate::EngineError;
use crate::writer::{PdfBuilder, PdfObj};

/// Collects the glyphs used by one embedded font and writes it into a [`PdfBuilder`].
///
/// Usage: [`FontEmbedder::new`] allocates the font object id up front (so content streams can
/// reference it), [`encode`](Self::encode) turns text into hex-string glyph IDs while recording
/// which glyphs are needed, and [`finish`](Self::finish) writes the subsetted font objects.
pub struct FontEmbedder {
    data: Vec<u8>,
    font_id: u32,
    remapper: GlyphRemapper,
    /// Set once [`encode`](Self::encode) has been called, i.e. content references the font.
    used: bool,
    /// Remapped glyph ID -> first character that produced it (for `/ToUnicode`).
    unicode: BTreeMap<u16, char>,
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::InvalidFont(msg.into())
}

fn parse(data: &[u8]) -> Result<FontRef<'_>, EngineError> {
    match skrifa::raw::FileRef::new(data).map_err(|e| invalid(format!("unreadable font: {e}")))? {
        skrifa::raw::FileRef::Font(font) => Ok(font),
        skrifa::raw::FileRef::Collection(collection) => collection
            .get(0)
            .map_err(|e| invalid(format!("unreadable font collection: {e}"))),
    }
}

impl FontEmbedder {
    /// Validate `bytes` as a TrueType font and reserve an object id for the `Type0` font.
    pub fn new(builder: &mut PdfBuilder, bytes: &[u8]) -> Result<Self, EngineError> {
        let font = parse(bytes)?;
        if font.table_data(Tag::new(b"glyf")).is_none()
            || font.table_data(Tag::new(b"loca")).is_none()
        {
            return Err(invalid(
                "only TrueType fonts with glyf outlines are supported (CFF/OpenType is not)",
            ));
        }
        let head = font
            .head()
            .map_err(|e| invalid(format!("missing or bad head table: {e}")))?;
        if head.units_per_em() == 0 {
            return Err(invalid("font has unitsPerEm of 0"));
        }
        font.hhea()
            .map_err(|e| invalid(format!("missing or bad hhea table: {e}")))?;
        font.hmtx()
            .map_err(|e| invalid(format!("missing or bad hmtx table: {e}")))?;
        font.maxp()
            .map_err(|e| invalid(format!("missing or bad maxp table: {e}")))?;
        Ok(Self {
            data: bytes.to_vec(),
            font_id: builder.alloc(),
            remapper: GlyphRemapper::new(),
            used: false,
            unicode: BTreeMap::new(),
        })
    }

    /// Object id of the `Type0` font (valid to reference before [`finish`](Self::finish)).
    pub fn font_id(&self) -> u32 {
        self.font_id
    }

    /// True once any text has been encoded, meaning content streams reference the font and it
    /// must be written with [`finish`](Self::finish).
    pub fn is_used(&self) -> bool {
        self.used
    }

    fn font(&self) -> Option<FontRef<'_>> {
        parse(&self.data).ok()
    }

    /// Glyph ID in the original font for `ch` (`0`/.notdef when unmapped). Control characters
    /// are treated as spaces.
    fn lookup(font: &FontRef<'_>, ch: char) -> u16 {
        let ch = if ch.is_control() { ' ' } else { ch };
        font.charmap()
            .map(ch)
            .and_then(|g| u16::try_from(g.to_u32()).ok())
            .unwrap_or(0)
    }

    /// Encode `text` as a PDF hex string (`<0041...>`) of 2-byte remapped glyph IDs.
    pub fn encode(&mut self, text: &str) -> String {
        self.used = true;
        let mut out = String::with_capacity(2 + text.len() * 4);
        out.push('<');
        let font = parse(&self.data).ok();
        for ch in text.chars() {
            let old = font.as_ref().map_or(0, |f| Self::lookup(f, ch));
            let new = if old == 0 {
                0
            } else if let Some(existing) = self.remapper.get(old) {
                existing
            } else if self.remapper.num_gids() < u16::MAX {
                self.remapper.remap(old)
            } else {
                0
            };
            if new != 0 {
                self.unicode
                    .entry(new)
                    .or_insert(if ch.is_control() { ' ' } else { ch });
            }
            let _ = write!(out, "{new:04X}");
        }
        out.push('>');
        out
    }

    /// Width of `text` in points at `size`, from the font's real advance widths (no kerning).
    pub fn measure(&self, text: &str, size: f32) -> f32 {
        let Some(font) = self.font() else {
            return 0.0;
        };
        let upem = f32::from(
            font.metrics(Size::unscaled(), LocationRef::default())
                .units_per_em,
        );
        if upem <= 0.0 {
            return 0.0;
        }
        let gm = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let total: f32 = text
            .chars()
            .map(|ch| {
                let gid = Self::lookup(&font, ch);
                gm.advance_width(GlyphId::new(u32::from(gid)))
                    .unwrap_or(0.0)
            })
            .sum();
        total * size / upem
    }

    /// Write the subsetted font objects, with the `Type0` font at the id from [`font_id`](Self::font_id).
    pub fn finish(self, builder: &mut PdfBuilder) -> Result<(), EngineError> {
        let subset = subsetter::subset(&self.data, 0, &self.remapper)
            .map_err(|e| invalid(format!("failed to subset font: {e}")))?;
        let font = parse(&self.data)?;
        let metrics = font.metrics(Size::unscaled(), LocationRef::default());
        let upem = f64::from(metrics.units_per_em.max(1));
        let scale = 1000.0 / upem;
        let gm = font.glyph_metrics(Size::unscaled(), LocationRef::default());

        // Remapped glyph IDs are dense 0..n, so one `/W` run starting at CID 0 covers them all.
        let widths: Vec<PdfObj> = self
            .remapper
            .remapped_gids()
            .map(|old| {
                let adv = gm
                    .advance_width(GlyphId::new(u32::from(old)))
                    .map_or(0.0, f64::from);
                PdfObj::Int((adv * scale).round() as i64)
            })
            .collect();

        let ps_name = font
            .localized_strings(StringId::POSTSCRIPT_NAME)
            .english_or_first()
            .map(|s| s.chars().collect::<String>())
            .unwrap_or_default();
        let mut base: String = ps_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(48)
            .collect();
        if base.is_empty() {
            base.push_str("EmbeddedFont");
        }
        let base_font = format!("{}+{base}", subset_tag(&self.remapper));

        let scaled = |v: f32| PdfObj::Int((f64::from(v) * scale).round() as i64);
        let ascent = metrics.ascent;
        let descent = metrics.descent;
        let bbox = metrics.bounds.map_or_else(
            || {
                vec![
                    PdfObj::Int(0),
                    scaled(descent),
                    PdfObj::Int(1000),
                    scaled(ascent),
                ]
            },
            |b| {
                vec![
                    scaled(b.x_min),
                    scaled(b.y_min),
                    scaled(b.x_max),
                    scaled(b.y_max),
                ]
            },
        );
        let mut flags = 32; // Nonsymbolic: text is addressed by glyph, not the standard Latin set
        if metrics.is_monospace {
            flags |= 1;
        }
        if metrics.italic_angle != 0.0 {
            flags |= 64;
        }
        let weight = font
            .os2()
            .map_or(400.0, |os2| f64::from(os2.us_weight_class()));
        let stem_v = (10.0 + 220.0 * (weight - 50.0) / 900.0).round() as i64;

        let file_id = builder.add_flate_stream(
            vec![(b"Length1".to_vec(), PdfObj::Int(subset.len() as i64))],
            &subset,
        );
        let desc_id = builder.add(PdfObj::Dict(vec![
            (b"Type".to_vec(), PdfObj::name(b"FontDescriptor")),
            (b"FontName".to_vec(), PdfObj::name(base_font.as_bytes())),
            (b"Flags".to_vec(), PdfObj::Int(flags)),
            (b"FontBBox".to_vec(), PdfObj::Array(bbox)),
            (
                b"ItalicAngle".to_vec(),
                PdfObj::Real(f64::from(metrics.italic_angle)),
            ),
            (b"Ascent".to_vec(), scaled(ascent)),
            (b"Descent".to_vec(), scaled(descent)),
            (
                b"CapHeight".to_vec(),
                scaled(metrics.cap_height.unwrap_or(ascent * 0.7)),
            ),
            (b"StemV".to_vec(), PdfObj::Int(stem_v)),
            (b"FontFile2".to_vec(), PdfObj::Ref(file_id)),
        ]));
        let cid_id = builder.add(PdfObj::Dict(vec![
            (b"Type".to_vec(), PdfObj::name(b"Font")),
            (b"Subtype".to_vec(), PdfObj::name(b"CIDFontType2")),
            (b"BaseFont".to_vec(), PdfObj::name(base_font.as_bytes())),
            (
                b"CIDSystemInfo".to_vec(),
                PdfObj::Dict(vec![
                    (b"Registry".to_vec(), PdfObj::string(b"Adobe")),
                    (b"Ordering".to_vec(), PdfObj::string(b"Identity")),
                    (b"Supplement".to_vec(), PdfObj::Int(0)),
                ]),
            ),
            (b"FontDescriptor".to_vec(), PdfObj::Ref(desc_id)),
            (b"CIDToGIDMap".to_vec(), PdfObj::name(b"Identity")),
            (
                b"W".to_vec(),
                PdfObj::Array(vec![PdfObj::Int(0), PdfObj::Array(widths)]),
            ),
        ]));
        let to_unicode_id =
            builder.add_flate_stream(Vec::new(), to_unicode_cmap(&self.unicode).as_bytes());
        builder.set(
            self.font_id,
            PdfObj::Dict(vec![
                (b"Type".to_vec(), PdfObj::name(b"Font")),
                (b"Subtype".to_vec(), PdfObj::name(b"Type0")),
                (b"BaseFont".to_vec(), PdfObj::name(base_font.as_bytes())),
                (b"Encoding".to_vec(), PdfObj::name(b"Identity-H")),
                (
                    b"DescendantFonts".to_vec(),
                    PdfObj::Array(vec![PdfObj::Ref(cid_id)]),
                ),
                (b"ToUnicode".to_vec(), PdfObj::Ref(to_unicode_id)),
            ]),
        );
        Ok(())
    }
}

/// Deterministic six-letter subset tag derived from the glyph set (FNV-1a).
fn subset_tag(remapper: &GlyphRemapper) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for gid in remapper.remapped_gids() {
        for b in gid.to_be_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    (0..6)
        .map(|_| {
            let c = char::from(b'A' + (h % 26) as u8);
            h /= 26;
            c
        })
        .collect()
}

fn to_unicode_cmap(unicode: &BTreeMap<u16, char>) -> String {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<_> = unicode.iter().collect();
    for chunk in entries.chunks(100) {
        let _ = writeln!(out, "{} beginbfchar", chunk.len());
        for (gid, ch) in chunk {
            let mut buf = [0u16; 2];
            let _ = write!(out, "<{gid:04X}> <");
            for unit in ch.encode_utf16(&mut buf) {
                let _ = write!(out, "{unit:04X}");
            }
            out.push_str(">\n");
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out
}
