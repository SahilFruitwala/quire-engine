//! Vector-path redaction helpers: graphics-state tracking and path/rect intersection tests.
//!
//! Paths are accumulated in page space while the content stream is rewritten. When a painted
//! path intersects a redaction rectangle its construction and paint operators are dropped
//! entirely (the whole path, not only the covered part), with one refinement: a fill-only
//! single axis-aligned `re` is re-emitted as the remaining rectangular fragments, so large
//! panels are only cut where the box lands. Clipping paths are always preserved by re-emitting
//! the construction followed by `W n`, so `q`/`Q` nesting and clips stay intact.

use hayro::kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};

/// A filled path whose bounding box covers at least this fraction of the page *and* contains the
/// redaction rectangle is treated as a page background and kept (the opaque box already covers
/// it, and deleting backgrounds is destructive).
pub(crate) const BACKGROUND_PAGE_COVERAGE: f64 = 0.8;

/// Tolerance used when flattening curves, in points.
const FLATTEN_TOLERANCE: f64 = 0.25;

/// Minimum stroke half-width (points) assumed for hairlines.
const MIN_STROKE_HALF_WIDTH: f64 = 0.5;

#[derive(Clone, Copy)]
struct GState {
    ctm: Affine,
    line_width: f64,
    clip: Option<Rect>,
}

/// Minimal graphics-state tracker (CTM, line width, clip bbox) for content-stream walking.
pub(crate) struct GsTracker {
    stack: Vec<GState>,
    cur: GState,
}

impl GsTracker {
    /// `ctm` maps current user space to upright page space (including the page's initial transform).
    pub(crate) fn new(ctm: Affine) -> Self {
        Self {
            stack: Vec::new(),
            cur: GState {
                ctm,
                line_width: 1.0,
                clip: None,
            },
        }
    }

    pub(crate) fn ctm(&self) -> Affine {
        self.cur.ctm
    }

    pub(crate) fn clip(&self) -> Option<Rect> {
        self.cur.clip
    }

    pub(crate) fn save(&mut self) {
        if self.stack.len() < 256 {
            self.stack.push(self.cur);
        }
    }

    pub(crate) fn restore(&mut self) {
        if let Some(s) = self.stack.pop() {
            self.cur = s;
        }
    }

    pub(crate) fn concat(&mut self, m: Affine) {
        self.cur.ctm *= m;
    }

    pub(crate) fn set_line_width(&mut self, w: f64) {
        self.cur.line_width = w;
    }

    /// Half the stroke width in page space (never below a hairline).
    pub(crate) fn stroke_half_width(&self) -> f64 {
        let scale = self.cur.ctm.determinant().abs().sqrt();
        (self.cur.line_width.abs() * scale / 2.0).max(MIN_STROKE_HALF_WIDTH)
    }

    pub(crate) fn intersect_clip(&mut self, bbox: Rect) {
        self.cur.clip = Some(match self.cur.clip {
            Some(c) => c.intersect(bbox),
            None => bbox,
        });
    }
}

/// Build an affine from six content-stream numbers (`a b c d e f`).
pub(crate) fn affine_from(nums: &[f64]) -> Option<Affine> {
    let m: [f64; 6] = nums.get(..6)?.try_into().ok()?;
    m.iter().all(|v| v.is_finite()).then(|| Affine::new(m))
}

/// A path under construction: raw operator bytes (for verbatim re-emission) plus its page-space
/// geometry.
#[derive(Default)]
pub(crate) struct PendingPath {
    pub(crate) raw: Vec<u8>,
    path: BezPath,
    current: Option<Point>,
    only_rects: bool,
    /// `Some(even_odd)` once a `W`/`W*` operator was seen for this path.
    pub(crate) clip: Option<bool>,
    started: bool,
    /// Number of `re` operators seen.
    rect_count: usize,
}

/// Upper bound on fragments produced when cutting a rectangle; beyond it the path is dropped.
const MAX_RECT_FRAGMENTS: usize = 64;

/// Slack (points) added around a cut so no sliver of the covered area survives rounding.
const CUT_MARGIN: f64 = 0.01;

fn subtract_rect(r: Rect, cut: Rect) -> Vec<Rect> {
    let ix0 = r.x0.max(cut.x0);
    let ix1 = r.x1.min(cut.x1);
    let iy0 = r.y0.max(cut.y0);
    let iy1 = r.y1.min(cut.y1);
    if ix0 >= ix1 || iy0 >= iy1 {
        return vec![r];
    }
    [
        Rect::new(r.x0, r.y0, r.x1, iy0),
        Rect::new(r.x0, iy1, r.x1, r.y1),
        Rect::new(r.x0, iy0, ix0, iy1),
        Rect::new(ix1, iy0, r.x1, iy1),
    ]
    .into_iter()
    .filter(|f| f.width() > 1e-9 && f.height() > 1e-9)
    .collect()
}

pub(crate) fn is_path_construction(op: &[u8]) -> bool {
    matches!(op, b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re")
}

/// `(fill, stroke, close)` for a painting operator, or `None` for non-painting operators.
pub(crate) fn paint_kind(op: &[u8]) -> Option<(bool, bool, bool)> {
    match op {
        b"S" => Some((false, true, false)),
        b"s" => Some((false, true, true)),
        b"f" | b"F" | b"f*" => Some((true, false, false)),
        b"B" | b"B*" => Some((true, true, false)),
        b"b" | b"b*" => Some((true, true, true)),
        _ => None,
    }
}

impl PendingPath {
    pub(crate) fn is_empty(&self) -> bool {
        !self.started
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Record one path-construction operator (already serialised into `raw` by the caller).
    pub(crate) fn push(&mut self, op: &[u8], nums: &[f64], ctm: Affine) {
        if !self.started {
            self.started = true;
            self.only_rects = true;
        }
        let pt = |i: usize| -> Option<Point> {
            Some(ctm * Point::new(*nums.get(i)?, *nums.get(i + 1)?))
        };
        match op {
            b"m" => {
                self.only_rects = false;
                if let Some(p) = pt(0) {
                    self.path.move_to(p);
                    self.current = Some(p);
                }
            }
            b"l" => {
                self.only_rects = false;
                if let Some(p) = pt(0) {
                    if self.current.is_none() {
                        self.path.move_to(p);
                    } else {
                        self.path.line_to(p);
                    }
                    self.current = Some(p);
                }
            }
            b"c" | b"v" | b"y" => {
                self.only_rects = false;
                let (p1, p2, p3) = match op {
                    b"c" => (pt(0), pt(2), pt(4)),
                    b"v" => (self.current, pt(0), pt(2)),
                    _ => (pt(0), pt(2), pt(2)),
                };
                if let (Some(p1), Some(p2), Some(p3)) = (p1, p2, p3) {
                    if self.current.is_none() {
                        self.path.move_to(p1);
                    }
                    self.path.curve_to(p1, p2, p3);
                    self.current = Some(p3);
                }
            }
            b"h" => {
                if self.current.is_some() {
                    self.path.close_path();
                }
            }
            b"re" => {
                self.rect_count += 1;
                if let (Some(&x), Some(&y), Some(&w), Some(&h)) =
                    (nums.first(), nums.get(1), nums.get(2), nums.get(3))
                {
                    let corners = [
                        ctm * Point::new(x, y),
                        ctm * Point::new(x + w, y),
                        ctm * Point::new(x + w, y + h),
                        ctm * Point::new(x, y + h),
                    ];
                    self.path.move_to(corners[0]);
                    for c in &corners[1..] {
                        self.path.line_to(*c);
                    }
                    self.path.close_path();
                    self.current = Some(corners[0]);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn bbox(&self) -> Rect {
        self.path.bounding_box()
    }

    pub(crate) fn only_rects(&self) -> bool {
        self.only_rects
    }

    /// For a path that is exactly one axis-aligned `re`, the user-space `re` operands of the
    /// parts left after cutting out `cuts` (page space). `None` when the shortcut does not apply
    /// or would produce too many fragments.
    pub(crate) fn rect_fragments_outside(
        &self,
        ctm: Affine,
        cuts: &[Rect],
    ) -> Option<Vec<[f64; 4]>> {
        let [a, b, c, d, ..] = ctm.as_coeffs();
        let axis_aligned = (b.abs() < 1e-9 && c.abs() < 1e-9) || (a.abs() < 1e-9 && d.abs() < 1e-9);
        if !(self.only_rects && self.rect_count == 1 && axis_aligned)
            || ctm.determinant().abs() < 1e-12
        {
            return None;
        }
        let mut frags = vec![self.bbox()];
        for cut in cuts {
            let cut = cut.inflate(CUT_MARGIN, CUT_MARGIN);
            frags = frags
                .into_iter()
                .flat_map(|f| subtract_rect(f, cut))
                .collect();
            if frags.len() > MAX_RECT_FRAGMENTS {
                return None;
            }
        }
        let inv = ctm.inverse();
        Some(
            frags
                .into_iter()
                .map(|f| {
                    let p0 = inv * Point::new(f.x0, f.y0);
                    let p1 = inv * Point::new(f.x1, f.y1);
                    [
                        p0.x.min(p1.x),
                        p0.y.min(p1.y),
                        (p1.x - p0.x).abs(),
                        (p1.y - p0.y).abs(),
                    ]
                })
                .collect(),
        )
    }

    /// Rects (from `rects`) that the painted path touches. `stroke_hw` inflates by the stroke
    /// half-width when the path is stroked; `fill` also tests the enclosed area.
    pub(crate) fn hit_rects(
        &self,
        rects: &[Rect],
        fill: bool,
        stroke_hw: Option<f64>,
        close: bool,
    ) -> Vec<Rect> {
        let subpaths = self.flatten(fill || close);
        rects
            .iter()
            .copied()
            .filter(|r| {
                let inflated = match stroke_hw {
                    Some(hw) => r.inflate(hw, hw),
                    None => *r,
                };
                subpaths.iter().any(|sp| {
                    let edges_hit = sp
                        .pts
                        .windows(2)
                        .any(|w| segment_hits_rect(w[0], w[1], inflated))
                        || (sp.closed
                            && sp.pts.len() > 2
                            && segment_hits_rect(sp.pts[sp.pts.len() - 1], sp.pts[0], inflated))
                        || (sp.pts.len() == 1 && inflated.contains(sp.pts[0]));
                    if edges_hit {
                        return true;
                    }
                    fill && sp.pts.len() > 2 && {
                        let c = r.center();
                        [
                            c,
                            Point::new(r.x0, r.y0),
                            Point::new(r.x1, r.y0),
                            Point::new(r.x1, r.y1),
                            Point::new(r.x0, r.y1),
                        ]
                        .iter()
                        .any(|p| point_in_polygon(*p, &sp.pts))
                    }
                })
            })
            .collect()
    }

    fn flatten(&self, close_open: bool) -> Vec<Subpath> {
        let mut out: Vec<Subpath> = Vec::new();
        hayro::kurbo::flatten(
            self.path.elements().iter().copied(),
            FLATTEN_TOLERANCE,
            |el| match el {
                PathEl::MoveTo(p) => out.push(Subpath {
                    pts: vec![p],
                    closed: false,
                }),
                PathEl::LineTo(p) => {
                    if let Some(sp) = out.last_mut() {
                        sp.pts.push(p);
                    }
                }
                PathEl::ClosePath => {
                    if let Some(sp) = out.last_mut() {
                        sp.closed = true;
                    }
                }
                _ => {}
            },
        );
        if close_open {
            for sp in &mut out {
                sp.closed = true;
            }
        }
        out
    }
}

struct Subpath {
    pts: Vec<Point>,
    closed: bool,
}

/// Liang-Barsky segment vs. axis-aligned rect test (touching counts as a hit).
fn segment_hits_rect(a: Point, b: Point, r: Rect) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-dx, a.x - r.x0),
        (dx, r.x1 - a.x),
        (-dy, a.y - r.y0),
        (dy, r.y1 - a.y),
    ] {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return false;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

fn point_in_polygon(p: Point, pts: &[Point]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Whether a filled region with bounding box `bbox` looks like a page background that already
/// contains every rect in `hit`.
pub(crate) fn is_page_background(bbox: Rect, page: Rect, hit: &[Rect]) -> bool {
    let page_area = page.area();
    page_area > 0.0
        && bbox.area() >= BACKGROUND_PAGE_COVERAGE * page_area
        && hit.iter().all(|r| bbox.contains_rect(*r))
}
