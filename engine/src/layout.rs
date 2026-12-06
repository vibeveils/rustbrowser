//! Layout: CSS 2.1 visual formatting model (normal flow with margin
//! collapsing, inline formatting contexts with line breaking, floats,
//! relative/absolute/fixed positioning, lists), CSS 2.1 §17 tables (automatic
//! table layout), and a single-pass CSS Flexbox subset. Output is a display
//! list in absolute document coordinates.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::vec;
use crate::boxtree::{is_inline_level, is_out_of_flow, BoxTree, Kind, LBox, Repl};
use crate::dom::{Dom, NodeId};
use crate::style::*;
use crate::style::{GridLine, TrackDef, TrackSize};

// ------------------------------------------------------------ display list

#[derive(Debug, Clone)]
pub enum Cmd {
    Rect { x: f32, y: f32, w: f32, h: f32, color: Color, radius: f32 },
    Border { x: f32, y: f32, w: f32, h: f32, widths: [f32; 4], colors: [Color; 4], styles: [BorderStyle; 4], radius: f32 },
    Text { x: f32, y: f32, w: f32, font: Rc<str>, color: Color, text: String, deco: u8, deco_color: Color, ls: f32 },
    Image { x: f32, y: f32, w: f32, h: f32, url: String },
    BgImage { x: f32, y: f32, w: f32, h: f32, url: String, ox: f32, oy: f32, tw: f32, th: f32, rx: bool, ry: bool },
    ClipPush { x: f32, y: f32, w: f32, h: f32 },
    ClipPop,
    /// Hit-test regions (not painted)
    Link { x: f32, y: f32, w: f32, h: f32, href: u32, node: NodeId },
    /// Element box area used for :hover hit-testing
    Area { x: f32, y: f32, w: f32, h: f32, node: NodeId },
    Control { x: f32, y: f32, w: f32, h: f32, node: NodeId },
    Anchor { x: f32, y: f32, node: NodeId },
    Nop,
}

impl Cmd {
    pub fn translate(&mut self, dx: f32, dy: f32) {
        match self {
            Cmd::Rect { x, y, .. }
            | Cmd::Border { x, y, .. }
            | Cmd::Text { x, y, .. }
            | Cmd::Image { x, y, .. }
            | Cmd::ClipPush { x, y, .. }
            | Cmd::Link { x, y, .. }
            | Cmd::Area { x, y, .. }
            | Cmd::Control { x, y, .. }
            | Cmd::Anchor { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Cmd::BgImage { x, y, ox, oy, .. } => {
                *x += dx;
                *y += dy;
                *ox += dx;
                *oy += dy;
            }
            Cmd::ClipPop | Cmd::Nop => {}
        }
    }
    pub fn bounds(&self) -> Option<(f32, f32, f32, f32)> {
        match self {
            Cmd::Rect { x, y, w, h, .. } | Cmd::Border { x, y, w, h, .. } | Cmd::Image { x, y, w, h, .. } | Cmd::BgImage { x, y, w, h, .. } => Some((*x, *y, *w, *h)),
            Cmd::Text { x, y, w, font: _, .. } => Some((*x, *y - 40.0, *w, 60.0)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub enum ImgState {
    Loading,
    Loaded(f32, f32),
    /// Only an aspect ratio is known (e.g. an SVG with a viewBox but no width/height).
    RatioOnly(f32, f32),
    Failed,
}

// ------------------------------------------------------------ measuring

pub struct Measurer {
    cache: BTreeMap<String, f32>,
    metrics: BTreeMap<String, (f32, f32)>,
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    /// Writes (ascent, descent) in px for the font into `out` (2 × f32).
    fn js_font_metrics(font: *const u8, font_len: usize, out: *mut f32);
    fn js_measure(font: *const u8, font_len: usize, text: *const u8, text_len: usize) -> f32;
}

/// Native hosts install real text measurement here: (font, text) -> width
/// and (font) -> (ascent, descent) in px. Without them a crude estimate is used.
#[cfg(not(target_arch = "wasm32"))]
pub struct NativeHooks {
    pub measure: fn(&str, &str) -> f32,
    pub metrics: fn(&str) -> (f32, f32),
}
#[cfg(not(target_arch = "wasm32"))]
static HOOKS: std::sync::OnceLock<NativeHooks> = std::sync::OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
pub fn set_native_hooks(h: NativeHooks) {
    let _ = HOOKS.set(h);
}

impl Measurer {
    pub fn new() -> Measurer {
        Measurer { cache: BTreeMap::new(), metrics: BTreeMap::new() }
    }
    /// (ascent, descent) as fractions of the font size.
    pub fn metrics(&mut self, font: &str, size: f32) -> (f32, f32) {
        if let Some(m) = self.metrics.get(font) {
            return *m;
        }
        #[cfg(target_arch = "wasm32")]
        let m = {
            let mut out = [0f32; 2];
            unsafe { js_font_metrics(font.as_ptr(), font.len(), out.as_mut_ptr()) };
            if size > 0.0 && out[0] > 0.0 && out[1] >= 0.0 && out[0] < size * 3.0 {
                (out[0] / size, out[1] / size)
            } else {
                (0.9, 0.25)
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        let m = match HOOKS.get() {
            Some(h) => {
                let (a, d) = (h.metrics)(font);
                if size > 0.0 && a > 0.0 { (a / size, d / size) } else { (0.9, 0.25) }
            }
            None => (0.9, 0.25),
        };
        self.metrics.insert(font.to_string(), m);
        m
    }
    pub fn width(&mut self, font: &str, size: f32, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let mut key = String::with_capacity(font.len() + text.len() + 1);
        key.push_str(font);
        key.push('\u{1}');
        key.push_str(text);
        if let Some(w) = self.cache.get(&key) {
            return *w;
        }
        #[cfg(target_arch = "wasm32")]
        let w = unsafe { js_measure(font.as_ptr(), font.len(), text.as_ptr(), text.len()) };
        #[cfg(not(target_arch = "wasm32"))]
        let w = match HOOKS.get() {
            Some(h) => (h.measure)(font, text),
            None => text.chars().count() as f32 * size * 0.5,
        };
        let _ = size;
        if self.cache.len() > 200_000 {
            self.cache.clear();
        }
        self.cache.insert(key, w);
        w
    }
}

// ------------------------------------------------------------ floats

#[derive(Clone, Copy)]
struct FloatBox {
    left: bool,
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

#[derive(Default)]
struct FloatCtx {
    floats: Vec<FloatBox>,
}

impl FloatCtx {
    /// Free horizontal band [l, r) for the vertical range [y, y+h) within [cl, cr).
    fn band(&self, y: f32, h: f32, cl: f32, cr: f32) -> (f32, f32) {
        let mut l = cl;
        let mut r = cr;
        let h = if h <= 0.0 { 0.01 } else { h };
        for f in &self.floats {
            if f.y1 > y && f.y0 < y + h {
                if f.left {
                    if f.x1 > l {
                        l = f.x1;
                    }
                } else if f.x0 < r {
                    r = f.x0;
                }
            }
        }
        (l, r)
    }
    /// Next y where some float ends below `y` (for moving past floats).
    fn next_edge(&self, y: f32) -> Option<f32> {
        self.floats.iter().filter(|f| f.y1 > y).map(|f| f.y1).fold(None, |a: Option<f32>, b| Some(match a { Some(a) if a < b => a, _ => b }))
    }
    fn clear_y(&self, left: bool, right: bool) -> f32 {
        self.floats.iter().filter(|f| (f.left && left) || (!f.left && right)).map(|f| f.y1).fold(f32::MIN, f32::max)
    }
    fn bottom(&self) -> f32 {
        self.floats.iter().map(|f| f.y1).fold(f32::MIN, f32::max)
    }
}

// ------------------------------------------------------------ helpers

fn fmax(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}
fn fmin(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

/// Margin collapsing: combine adjoining margins (CSS 2 §8.3.1).
#[derive(Clone, Copy, Default)]
struct MarginPair {
    pos: f32,
    neg: f32,
}
impl MarginPair {
    fn of(m: f32) -> Self {
        if m >= 0.0 { MarginPair { pos: m, neg: 0.0 } } else { MarginPair { pos: 0.0, neg: m } }
    }
    fn add(self, o: MarginPair) -> Self {
        MarginPair { pos: fmax(self.pos, o.pos), neg: fmin(self.neg, o.neg) }
    }
    fn value(self) -> f32 {
        self.pos + self.neg
    }
}

fn to_roman(mut n: i64, upper: bool) -> String {
    if n <= 0 || n >= 4000 {
        return n.to_string();
    }
    let table = [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
    let mut s = String::new();
    for (v, r) in table {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    if upper { s.to_uppercase() } else { s }
}

fn to_alpha(n: i64, base: char, count: u32) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut n = n;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(char::from_u32(base as u32 + (n % count as i64) as u32).unwrap_or('?'));
        n /= count as i64;
    }
    out.iter().rev().collect()
}

fn marker_text(st: &Style, ordinal: i64) -> Option<String> {
    Some(match &st.list_style_type {
        ListStyle::None => return None,
        ListStyle::Disc => "\u{2022}".into(),
        ListStyle::Circle => "\u{25E6}".into(),
        ListStyle::Square => "\u{25AA}".into(),
        ListStyle::Decimal => alloc::format!("{}.", ordinal),
        ListStyle::DecimalLeadingZero => alloc::format!("{:02}.", ordinal),
        ListStyle::LowerAlpha => alloc::format!("{}.", to_alpha(ordinal, 'a', 26)),
        ListStyle::UpperAlpha => alloc::format!("{}.", to_alpha(ordinal, 'A', 26)),
        ListStyle::LowerRoman => alloc::format!("{}.", to_roman(ordinal, false)),
        ListStyle::UpperRoman => alloc::format!("{}.", to_roman(ordinal, true)),
        ListStyle::LowerGreek => alloc::format!("{}.", to_alpha(ordinal, '\u{3b1}', 24)),
        ListStyle::Str(s) => s.clone(),
    })
}

fn is_cjk(c: char) -> bool {
    let u = c as u32;
    (0x2E80..=0x9FFF).contains(&u) || (0xAC00..=0xD7AF).contains(&u) || (0xF900..=0xFAFF).contains(&u) || (0xFF00..=0xFFEF).contains(&u) || (0x20000..=0x2FFFF).contains(&u)
}

// ------------------------------------------------------------ inline items

#[derive(Clone)]
enum Seg {
    Word { text: String, style: Rc<Style>, font: Rc<str>, w: f32, space: bool, space_w: f32, brk: bool },
    Open(usize),
    Close(usize),
    Atomic(usize),
    Break,
    Float(usize),
    Abs(usize),
}

#[derive(Clone)]
enum PieceKind {
    Text { text: String, style: Rc<Style>, font: Rc<str>, space: bool, space_w: f32 },
    Atomic { b: usize, h: f32, baseline: f32, range: (usize, usize), ml: f32, mt: f32 },
    Open(usize),
    Close(usize),
}

#[derive(Clone)]
struct Piece {
    kind: PieceKind,
    x: f32,
    w: f32,
    shift: f32,
    /// offset from relatively positioned inline ancestors
    rel: (f32, f32),
}

pub struct LayoutOutput {
    pub dl: Vec<Cmd>,
    pub height: f32,
    pub width: f32,
    pub canvas_bg: Color,
    pub links: Vec<String>,
}

struct BlockRes {
    h: f32,
    first_bl: Option<f32>,
    last_bl: Option<f32>,
    escaped_mb: MarginPair,
}

struct AbsPending {
    b: usize,
    sx: f32,
    sy: f32,
}

pub struct Layout<'a> {
    pub dom: &'a Dom,
    pub tree: BoxTree,
    pub dl: Vec<Cmd>,
    pub measurer: &'a mut Measurer,
    pub images: &'a BTreeMap<String, ImgState>,
    pub base: &'a crate::url::Url,
    vw: f32,
    vh: f32,
    floats: Vec<FloatCtx>,
    abs: Vec<Vec<AbsPending>>,
    links: Vec<String>,
    link_ids: BTreeMap<String, u32>,
    intrinsic_cache: BTreeMap<usize, (f32, f32)>,
    canvas_bg_node: Option<NodeId>,
    font_cache: BTreeMap<usize, Rc<str>>,
}

impl<'a> Layout<'a> {
    pub fn new(dom: &'a Dom, tree: BoxTree, measurer: &'a mut Measurer, images: &'a BTreeMap<String, ImgState>, base: &'a crate::url::Url, vw: f32, vh: f32) -> Self {
        Layout {
            dom,
            tree,
            dl: Vec::new(),
            measurer,
            images,
            base,
            vw,
            vh,
            floats: Vec::new(),
            abs: Vec::new(),
            links: Vec::new(),
            link_ids: BTreeMap::new(),
            intrinsic_cache: BTreeMap::new(),
            canvas_bg_node: None,
            font_cache: BTreeMap::new(),
        }
    }

    fn bx(&self, b: usize) -> &LBox {
        &self.tree.boxes[b]
    }
    fn st(&self, b: usize) -> Rc<Style> {
        self.tree.boxes[b].style.clone()
    }
    fn font(&mut self, st: &Rc<Style>) -> Rc<str> {
        let key = Rc::as_ptr(st) as usize;
        if let Some(f) = self.font_cache.get(&key) {
            return f.clone();
        }
        let f: Rc<str> = Rc::from(st.font_css().as_str());
        self.font_cache.insert(key, f.clone());
        f
    }
    fn measure(&mut self, st: &Rc<Style>, text: &str) -> f32 {
        let f = self.font(st);
        let w = self.measurer.width(&f, st.font_size, text);
        if st.letter_spacing != 0.0 {
            w + st.letter_spacing * text.chars().count() as f32
        } else {
            w
        }
    }

    fn link_id(&mut self, href: &str) -> u32 {
        let abs = self.base.join(href).map(|u| u.serialize()).unwrap_or_else(|_| href.to_string());
        if let Some(i) = self.link_ids.get(&abs) {
            return *i;
        }
        let i = self.links.len() as u32;
        self.links.push(abs.clone());
        self.link_ids.insert(abs, i);
        i
    }

    fn href_of(&self, b: usize) -> Option<String> {
        let n = self.bx(b).node?;
        let e = self.dom.elem(n)?;
        if e.name == "a" || e.name == "area" {
            e.attr("href").map(|s| s.to_string())
        } else {
            None
        }
    }

    fn translate_range(&mut self, from: usize, to: usize, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for c in &mut self.dl[from..to] {
            c.translate(dx, dy);
        }
        // floats registered inside a translated subtree belong to its own BFC; nothing to do
    }

    // ---------------------------------------------------------------- entry

    pub fn run(mut self) -> LayoutOutput {
        let root = match self.tree.root {
            Some(r) => r,
            None => return LayoutOutput { dl: Vec::new(), height: 0.0, width: self.vw, canvas_bg: Color::rgb(255, 255, 255), links: Vec::new() },
        };
        // Canvas background propagation (CSS Backgrounds §2.11.2)
        let mut canvas_bg = self.st(root).background_color;
        self.canvas_bg_node = self.bx(root).node;
        if canvas_bg.a == 0 {
            if let Some(body) = self.tree.boxes[root].children.iter().copied().find(|&c| self.bx(c).node.map(|n| self.dom.is(n, "body")).unwrap_or(false)) {
                canvas_bg = self.st(body).background_color;
                self.canvas_bg_node = self.bx(body).node;
            }
        }
        if canvas_bg.a == 0 {
            canvas_bg = Color::rgb(255, 255, 255);
        }
        self.floats.push(FloatCtx::default());
        self.abs.push(Vec::new());
        let st = self.st(root);
        let (ml, w, _mr) = self.block_width(root, self.vw, self.vw);
        let mt = st.margin[0].resolve(self.vw);
        let res = self.layout_box(root, ml, mt, w, None, true, false);
        let mut height = mt + res.h + st.margin[2].resolve(self.vw);
        let fb = self.floats.last().unwrap().bottom();
        if fb > height {
            height = fb;
        }
        let pending = self.abs.pop().unwrap_or_default();
        let (vw, vh) = (self.vw, self.vh);
        for p in pending {
            self.layout_abs(p, 0.0, 0.0, vw, if height > vh { height } else { vh });
        }
        let mut maxw = self.vw;
        for c in &self.dl {
            if let Some((x, y, w, h)) = c.bounds() {
                if !matches!(c, Cmd::Text { .. }) && y + h > height && h < 100_000.0 {
                    height = y + h;
                }
                if x + w > maxw && x + w < 100_000.0 {
                    maxw = x + w;
                }
            }
            if let Cmd::Text { y, .. } = c {
                if *y + 8.0 > height {
                    height = *y + 8.0;
                }
            }
        }
        LayoutOutput { dl: self.dl, height, width: maxw, canvas_bg, links: self.links }
    }

    // ---------------------------------------------------------------- widths

    fn pb(&self, st: &Style, cb_w: f32) -> (f32, f32, f32, f32) {
        // (left, right, top, bottom) padding+border
        let l = st.padding[3].resolve(cb_w) + st.border_w(3);
        let r = st.padding[1].resolve(cb_w) + st.border_w(1);
        let t = st.padding[0].resolve(cb_w) + st.border_w(0);
        let b = st.padding[2].resolve(cb_w) + st.border_w(2);
        (l, r, t, b)
    }

    /// Resolve a specified width/height to a border-box size.
    fn border_box_size(&self, st: &Style, v: &LP, base: Option<f32>, pb: f32) -> Option<f32> {
        let s = v.resolve_opt(base)?;
        Some(if st.border_box { fmax(s, pb) } else { s + pb })
    }

    fn clamp_w(&self, st: &Style, w: f32, cb_w: f32, pbh: f32) -> f32 {
        let mut w = w;
        if let Some(mx) = self.border_box_size(st, &st.max_width, Some(cb_w), pbh) {
            if w > mx {
                w = mx;
            }
        }
        if let Some(mn) = self.border_box_size(st, &st.min_width, Some(cb_w), pbh) {
            if w < mn {
                w = mn;
            }
        }
        fmax(w, pbh)
    }

    /// CSS 2 §10.3.3: (margin-left, border-box width, margin-right) for a
    /// block-level non-replaced box in normal flow. `avail` is the width
    /// available (may be reduced by floats for BFC roots).
    fn block_width(&mut self, b: usize, cb_w: f32, avail: f32) -> (f32, f32, f32) {
        let st = self.st(b);
        let (pl, pr, _, _) = self.pb(&st, cb_w);
        let pbh = pl + pr;
        let ml_auto = st.margin[3].is_auto();
        let mr_auto = st.margin[1].is_auto();
        let ml = st.margin[3].resolve(cb_w);
        let mr = st.margin[1].resolve(cb_w);
        let is_table = matches!(self.bx(b).kind, Kind::Table);
        let replaced = matches!(self.bx(b).kind, Kind::Replaced(_));
        let mut w = match self.border_box_size(&st, &st.width, Some(cb_w), pbh) {
            Some(w) => w,
            None => {
                if is_table {
                    self.table_auto_width(b, avail - ml - mr)
                } else if replaced {
                    self.replaced_size(b, cb_w).0
                } else {
                    avail - ml - mr
                }
            }
        };
        w = self.clamp_w(&st, w, cb_w, pbh);
        let free = avail - w - ml - mr;
        let auto_width = st.width.is_auto() && !is_table && !replaced;
        if auto_width && (w - (avail - ml - mr)).abs() < 0.01 {
            return (ml, w, mr);
        }
        let (ml, mr) = match (ml_auto, mr_auto) {
            (true, true) => {
                let h = fmax(0.0, (avail - w) / 2.0);
                (h, h)
            }
            (true, false) => (fmax(0.0, free + 0.0) + 0.0, mr),
            (false, true) => (ml, fmax(0.0, avail - w - ml)),
            _ => (ml, mr),
        };
        let ml = if ml_auto && !mr_auto { fmax(0.0, avail - w - mr) } else { ml };
        (ml, w, mr)
    }

    fn shrink_to_fit(&mut self, b: usize, cb_w: f32, avail: f32) -> f32 {
        let st = self.st(b);
        let (pl, pr, _, _) = self.pb(&st, cb_w);
        let pbh = pl + pr;
        if let Some(w) = self.border_box_size(&st, &st.width, Some(cb_w), pbh) {
            return self.clamp_w(&st, w, cb_w, pbh);
        }
        if matches!(self.bx(b).kind, Kind::Replaced(_)) {
            return self.replaced_size(b, cb_w).0;
        }
        if matches!(self.bx(b).kind, Kind::Table) {
            return self.table_auto_width(b, avail);
        }
        let (mn, mx) = self.intrinsic(b);
        let w = fmin(fmax(mn, avail), mx);
        self.clamp_w(&st, w, cb_w, pbh)
    }

    // ---------------------------------------------------------------- intrinsic sizes

    /// (min-content, max-content) border-box widths (CSS Sizing 3).
    fn intrinsic(&mut self, b: usize) -> (f32, f32) {
        if let Some(v) = self.intrinsic_cache.get(&b) {
            return *v;
        }
        let st = self.st(b);
        let (pl, pr, _, _) = self.pb(&st, 0.0);
        let pbh = pl + pr;
        let res = if let Some(w) = st.width.resolve_opt(None) {
            let w = if st.border_box { fmax(w, pbh) } else { w + pbh };
            (w, w)
        } else {
            let (mn, mx) = match self.bx(b).kind.clone() {
                Kind::Replaced(_) => {
                    let w = self.replaced_size(b, 0.0).0;
                    (w - pbh, w - pbh)
                }
                Kind::Table => {
                    let w = self.table_intrinsic(b);
                    (w.0 - pbh, w.1 - pbh)
                }
                Kind::Grid | Kind::InlineGrid => self.grid_intrinsic(b),
                Kind::Flex | Kind::InlineFlex => {
                    let kids: Vec<usize> = self.bx(b).children.iter().copied().filter(|&c| !self.st(c).is_out_of_flow()).collect();
                    let gap = st.column_gap;
                    let mut mn: f32 = 0.0;
                    let mut mx: f32 = 0.0;
                    for (i, c) in kids.iter().enumerate() {
                        let (a, z) = self.intrinsic_margin(*c);
                        if st.flex_row {
                            mn = if st.flex_wrap { fmax(mn, a) } else { mn + a };
                            mx += z + if i > 0 { gap } else { 0.0 };
                        } else {
                            mn = fmax(mn, a);
                            mx = fmax(mx, z);
                        }
                    }
                    (mn, mx)
                }
                _ => self.intrinsic_children(b),
            };
            let mut r = (mn + pbh, mx + pbh);
            if let Some(mxw) = st.max_width.resolve_opt(None) {
                let mxw = if st.border_box { mxw } else { mxw + pbh };
                if r.1 > mxw {
                    r.1 = fmax(mxw, r.0);
                }
            }
            if let Some(mnw) = st.min_width.resolve_opt(None) {
                let mnw = if st.border_box { mnw } else { mnw + pbh };
                r.0 = fmax(r.0, mnw);
                r.1 = fmax(r.1, mnw);
            }
            r
        };
        self.intrinsic_cache.insert(b, res);
        res
    }

    fn intrinsic_margin(&mut self, b: usize) -> (f32, f32) {
        let st = self.st(b);
        let m = st.margin[1].resolve_opt(None).unwrap_or(0.0) + st.margin[3].resolve_opt(None).unwrap_or(0.0);
        let (a, z) = self.intrinsic(b);
        (a + m, z + m)
    }

    fn intrinsic_children(&mut self, b: usize) -> (f32, f32) {
        let kids = self.bx(b).children.clone();
        let inline_ctx = kids.iter().all(|&c| is_inline_level(self.bx(c)) || is_out_of_flow(self.bx(c)));
        let mut mn: f32 = 0.0;
        let mut mx: f32 = 0.0;
        if inline_ctx && !kids.is_empty() {
            let mut line: f32 = 0.0;
            let mut fl: f32 = 0.0;
            self.intrinsic_inline(&kids, &mut mn, &mut line, &mut mx, &mut fl);
            mx = fmax(mx, line) + fl;
            // text-indent
            let st = self.st(b);
            mx += st.text_indent.resolve(0.0).max(0.0);
        } else {
            for c in kids {
                let (a, z) = self.intrinsic_margin(c);
                mn = fmax(mn, a);
                if is_out_of_flow(self.bx(c)) && self.st(c).float != Float::None {
                    mx += z;
                } else {
                    mx = fmax(mx, z);
                }
            }
        }
        (mn, mx)
    }

    /// Min/max-content of inline content. `line` accumulates the current line
    /// (max-content); `run` the current unbreakable run (min-content), which
    /// resets at every soft wrap opportunity.
    fn intrinsic_inline(&mut self, kids: &[usize], mn: &mut f32, line: &mut f32, mx: &mut f32, floats_w: &mut f32) {
        let mut run = 0.0f32;
        self.intrinsic_inline_run(kids, mn, line, &mut run, mx, floats_w);
    }

    fn intrinsic_inline_run(&mut self, kids: &[usize], mn: &mut f32, line: &mut f32, run: &mut f32, mx: &mut f32, floats_w: &mut f32) {
        for &c in kids {
            match self.bx(c).kind.clone() {
                Kind::Text(t) => {
                    let st = self.st(c);
                    let ws = st.white_space;
                    if !ws.wraps() || matches!(ws, WhiteSpace::Pre) {
                        for (i, l) in t.split('\n').enumerate() {
                            let text = if ws.collapses_spaces() { crate::boxtree::collapse_ws(l) } else { l.to_string() };
                            let w = self.measure(&st, &text);
                            if i > 0 && ws.preserves_newlines() {
                                *mx = fmax(*mx, *line);
                                *line = 0.0;
                                *run = 0.0;
                            }
                            *line += w;
                            *run += w;
                            *mn = fmax(*mn, *run);
                        }
                    } else {
                        let space = self.measure(&st, " ");
                        if t.starts_with(|c: char| c.is_ascii_whitespace()) {
                            if *line > 0.0 {
                                *line += space;
                            }
                            *run = 0.0;
                        }
                        let mut first = true;
                        for word in t.split_ascii_whitespace() {
                            if !first {
                                *line += space;
                                *run = 0.0;
                            }
                            first = false;
                            let w = self.measure(&st, word);
                            *run += w;
                            *mn = fmax(*mn, *run);
                            *line += w;
                        }
                        if t.ends_with(|c: char| c.is_ascii_whitespace()) && !first {
                            *line += space;
                            *run = 0.0;
                        }
                    }
                }
                Kind::Break => {
                    *mx = fmax(*mx, *line);
                    *line = 0.0;
                    *run = 0.0;
                }
                Kind::Inline => {
                    let st = self.st(c);
                    let (pl, pr, _, _) = self.pb(&st, 0.0);
                    let ml = st.margin[3].resolve_opt(None).unwrap_or(0.0) + pl;
                    let mr = st.margin[1].resolve_opt(None).unwrap_or(0.0) + pr;
                    *line += ml;
                    *run += ml;
                    let kids = self.bx(c).children.clone();
                    self.intrinsic_inline_run(&kids, mn, line, run, mx, floats_w);
                    *line += mr;
                    *run += mr;
                    *mn = fmax(*mn, *run);
                }
                _ => {
                    let (a, z) = self.intrinsic_margin(c);
                    if self.st(c).float != Float::None {
                        *floats_w += z;
                        *mn = fmax(*mn, a);
                    } else if self.st(c).is_out_of_flow() {
                    } else {
                        // atomic inlines are break opportunities on both sides
                        *mn = fmax(*mn, a);
                        *line += z;
                        *run = 0.0;
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- replaced

    /// Border-box (width, height) of a replaced element.
    fn replaced_size(&mut self, b: usize, cb_w: f32) -> (f32, f32) {
        let st = self.st(b);
        let (pl, pr, pt, pbm) = self.pb(&st, cb_w);
        let (ph, pv) = (pl + pr, pt + pbm);
        let kind = self.bx(b).kind.clone();
        let (iw, ih): (Option<f32>, Option<f32>) = match &kind {
            Kind::Replaced(Repl::Image { url, alt }) => match self.images.get(url) {
                Some(ImgState::Loaded(w, h)) => (Some(*w), Some(*h)),
                Some(ImgState::RatioOnly(w, h)) => {
                    // no natural size: fill the available width, keep the ratio
                    let fw = if cb_w > 0.0 { fmax(0.0, cb_w - ph) } else { 300.0 };
                    (Some(fw), Some(if *w > 0.0 { fw * h / w } else { 150.0 }))
                }
                _ => {
                    // Not (yet) loaded: alt text size or nothing.
                    if alt.is_empty() || matches!(self.images.get(url), Some(ImgState::Loading) | None) {
                        (Some(0.0), Some(0.0))
                    } else {
                        let w = self.measure(&st, alt) + 4.0;
                        (Some(w), Some(st.line_height_px()))
                    }
                }
            },
            Kind::Replaced(Repl::Control { kind, text, .. }) => {
                let lh = st.font_size * 1.2;
                match *kind {
                    "checkbox" | "radio" => (Some(13.0), Some(13.0)),
                    "button" | "file" => {
                        let w = self.measure(&st, text);
                        (Some(w), Some(lh))
                    }
                    "select" => {
                        let w = self.measure(&st, text) + 18.0;
                        (Some(fmax(w, 40.0)), Some(lh))
                    }
                    "textarea" => (Some(st.font_size * 10.0), Some(lh * 2.0)),
                    _ => (Some(st.font_size * 0.55 * 20.0), Some(lh)),
                }
            }
            Kind::Replaced(Repl::Placeholder(_)) => (Some(300.0), Some(150.0)),
            _ => (None, None),
        };
        // Only images (and media) have a natural aspect ratio; form controls do not.
        let has_ratio = matches!(kind, Kind::Replaced(Repl::Image { .. }));
        let ratio = match (iw, ih) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 && has_ratio => Some(w / h),
            _ => None,
        };
        let sw = st.width.resolve_opt(if cb_w > 0.0 { Some(cb_w) } else { None }).map(|w| if st.border_box { fmax(0.0, w - ph) } else { w });
        let sh = st.height.resolve_opt(None).map(|h| if st.border_box { fmax(0.0, h - pv) } else { h });
        let (mut w, mut h) = match (sw, sh) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, ratio.map(|r| w / r).or(ih).unwrap_or(0.0)),
            (None, Some(h)) => (ratio.map(|r| h * r).or(iw).unwrap_or(0.0), h),
            (None, None) => (iw.unwrap_or(0.0), ih.unwrap_or(0.0)),
        };
        // max-width / max-height with aspect ratio preservation
        if let Some(mx) = st.max_width.resolve_opt(if cb_w > 0.0 { Some(cb_w) } else { None }) {
            let mx = if st.border_box { fmax(0.0, mx - ph) } else { mx };
            if w > mx {
                if sh.is_none() {
                    if let Some(r) = ratio {
                        h = mx / r;
                    }
                }
                w = mx;
            }
        }
        if let Some(mx) = st.max_height.resolve_opt(None) {
            let mx = if st.border_box { fmax(0.0, mx - pv) } else { mx };
            if h > mx {
                if sw.is_none() {
                    if let Some(r) = ratio {
                        w = mx * r;
                    }
                }
                h = mx;
            }
        }
        if let Some(mn) = st.min_width.resolve_opt(if cb_w > 0.0 { Some(cb_w) } else { None }) {
            w = fmax(w, mn);
        }
        (w + ph, h + pv)
    }

    fn paint_replaced(&mut self, b: usize, x: f32, y: f32, w: f32, h: f32) {
        let st = self.st(b);
        self.paint_bg_border(b, x, y, w, h);
        let (pl, pr, pt, pbm) = self.pb(&st, w);
        let (cx, cy, cw, ch) = (x + pl, y + pt, fmax(0.0, w - pl - pr), fmax(0.0, h - pt - pbm));
        let node = self.bx(b).node;
        if !st.visible {
            return;
        }
        match self.bx(b).kind.clone() {
            Kind::Replaced(Repl::Image { url, alt }) => match self.images.get(&url) {
                Some(ImgState::Loaded(..)) | Some(ImgState::RatioOnly(..)) => self.dl.push(Cmd::Image { x: cx, y: cy, w: cw, h: ch, url }),
                Some(ImgState::Failed) if !alt.is_empty() => {
                    let font = self.font(&st);
                    self.dl.push(Cmd::Text { x: cx + 2.0, y: cy + st.font_size * 0.95, w: cw, font, color: st.color, text: alt, deco: 0, deco_color: st.color, ls: 0.0 });
                }
                _ => {}
            },
            Kind::Replaced(Repl::Control { kind, text, placeholder, checked }) => {
                if let Some(n) = node {
                    self.dl.push(Cmd::Control { x, y, w, h, node: n });
                }
                let font = self.font(&st);
                let color = if placeholder { Color::rgb(117, 117, 117) } else { st.color };
                match kind {
                    "checkbox" | "radio" => {
                        if checked {
                            let c = Color::rgb(0, 117, 255);
                            self.dl.push(Cmd::Rect { x: x, y: y, w, h, color: c, radius: if kind == "radio" { w / 2.0 } else { 2.0 } });
                            let mark = if kind == "radio" { "\u{25CF}" } else { "\u{2713}" };
                            let f: Rc<str> = Rc::from("bold 11px sans-serif");
                            self.dl.push(Cmd::Text { x: x + 2.0, y: y + h - 2.5, w, font: f, color: Color::rgb(255, 255, 255), text: mark.into(), deco: 0, deco_color: color, ls: 0.0 });
                        }
                    }
                    "button" | "file" => {
                        let tw = self.measure(&st, &text);
                        let tx = cx + fmax(0.0, (cw - tw) / 2.0);
                        self.dl.push(Cmd::ClipPush { x: cx, y, w: cw, h });
                        self.dl.push(Cmd::Text { x: tx, y: cy + (ch + st.font_size * 0.7) / 2.0, w: tw, font, color, text, deco: 0, deco_color: color, ls: 0.0 });
                        self.dl.push(Cmd::ClipPop);
                    }
                    "textarea" => {
                        self.dl.push(Cmd::ClipPush { x: cx, y: cy, w: cw, h: ch });
                        let lh = st.font_size * 1.2;
                        let mut yy = cy + st.font_size;
                        for line in text.split('\n') {
                            let lw = self.measure(&st, line);
                            self.dl.push(Cmd::Text { x: cx, y: yy, w: lw, font: font.clone(), color, text: line.to_string(), deco: 0, deco_color: color, ls: 0.0 });
                            yy += lh;
                            if yy > cy + ch + lh {
                                break;
                            }
                        }
                        self.dl.push(Cmd::ClipPop);
                    }
                    _ => {
                        self.dl.push(Cmd::ClipPush { x: cx, y, w: cw, h });
                        let tw = self.measure(&st, &text);
                        self.dl.push(Cmd::Text { x: cx, y: cy + (ch + st.font_size * 0.7) / 2.0, w: tw, font, color, text, deco: 0, deco_color: color, ls: 0.0 });
                        self.dl.push(Cmd::ClipPop);
                        if kind == "select" {
                            let f: Rc<str> = Rc::from("10px sans-serif");
                            self.dl.push(Cmd::Text { x: x + w - 14.0, y: cy + (ch + 7.0) / 2.0, w: 8.0, font: f, color: Color::BLACK, text: "\u{25BC}".into(), deco: 0, deco_color: color, ls: 0.0 });
                        }
                    }
                }
            }
            Kind::Replaced(Repl::Placeholder(label)) => {
                if !label.is_empty() {
                    self.dl.push(Cmd::Rect { x: cx, y: cy, w: cw, h: ch, color: Color { r: 0, g: 0, b: 0, a: 12 }, radius: 0.0 });
                    let f: Rc<str> = Rc::from("12px sans-serif");
                    let t = alloc::format!("[{}]", label);
                    self.dl.push(Cmd::Text { x: cx + 6.0, y: cy + 16.0, w: 60.0, font: f, color: Color::rgb(120, 120, 120), text: t, deco: 0, deco_color: st.color, ls: 0.0 });
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- painting helpers

    fn paint_bg_border(&mut self, b: usize, x: f32, y: f32, w: f32, h: f32) {
        let st = self.st(b);
        if !st.visible {
            return;
        }
        let is_canvas = self.bx(b).node.is_some() && self.bx(b).node == self.canvas_bg_node;
        if !is_canvas && st.background_color.a > 0 {
            self.dl.push(Cmd::Rect { x, y, w, h, color: st.background_color, radius: st.border_radius });
        }
        if let Some(u) = st.background_image.clone() {
            self.push_bg_image(&st, &u, x, y, w, h, is_canvas);
        }
        let widths = [st.border_w(0), st.border_w(1), st.border_w(2), st.border_w(3)];
        if widths.iter().any(|&x| x > 0.0) {
            let colors = [st.border_color_at(0), st.border_color_at(1), st.border_color_at(2), st.border_color_at(3)];
            self.dl.push(Cmd::Border { x, y, w, h, widths, colors, styles: st.border_style, radius: st.border_radius });
        }
    }

    fn push_bg_image(&mut self, st: &Style, u: &str, x: f32, y: f32, w: f32, h: f32, is_canvas: bool) {
        let url = match self.base.join(u) {
            Ok(u) => u.serialize(),
            Err(_) => return,
        };
        let (iw, ih) = match self.images.get(&url) {
            Some(ImgState::Loaded(a, b)) => (*a, *b),
            Some(ImgState::RatioOnly(a, b)) => (*a, *b),
            _ => return,
        };
        if iw <= 0.0 || ih <= 0.0 {
            return;
        }
        let (x, y, w, h) = if is_canvas { (0.0, 0.0, fmax(w + x, self.vw), fmax(h + y, self.vh)) } else { (x, y, w, h) };
        let (mut tw, mut th) = (iw, ih);
        match st.background_cover {
            1 => {
                let s = fmax(w / iw, h / ih);
                tw = iw * s;
                th = ih * s;
            }
            2 => {
                let s = fmin(w / iw, h / ih);
                tw = iw * s;
                th = ih * s;
            }
            _ => {
                if let Some((sw, sh)) = st.background_size {
                    match (sw.resolve_opt(Some(w)), sh.resolve_opt(Some(h))) {
                        (Some(a), Some(b)) => {
                            tw = a;
                            th = b;
                        }
                        (Some(a), None) => {
                            tw = a;
                            th = a * ih / iw;
                        }
                        (None, Some(b)) => {
                            th = b;
                            tw = b * iw / ih;
                        }
                        _ => {}
                    }
                }
            }
        }
        let ox = x + st.background_pos.0.resolve(w - tw);
        let oy = y + st.background_pos.1.resolve(h - th);
        self.dl.push(Cmd::BgImage { x, y, w, h, url, ox, oy, tw, th, rx: st.background_repeat.0, ry: st.background_repeat.1 });
    }

    fn anchor(&mut self, b: usize, x: f32, y: f32) {
        if let Some(n) = self.bx(b).node {
            if let Some(e) = self.dom.elem(n) {
                if e.id().is_some() || (e.name == "a" && e.attr("name").is_some()) {
                    self.dl.push(Cmd::Anchor { x, y, node: n });
                }
            }
        }
    }

    fn is_bfc_root(&self, b: usize) -> bool {
        let st = &self.bx(b).style;
        st.float != Float::None
            || self.bx(b).fc_root
            || st.is_out_of_flow()
            || st.overflow_hidden
            || matches!(self.bx(b).kind, Kind::InlineBlock | Kind::Cell | Kind::Caption | Kind::Flex | Kind::InlineFlex | Kind::Grid | Kind::InlineGrid | Kind::Table | Kind::Replaced(_))
            || self.tree.root == Some(b)
    }

    // ---------------------------------------------------------------- block layout

    /// Lay out a box (any kind) whose border box starts at (x, y) and is `w` wide.
    /// `absorbed`: the top margin of its first in-flow child was already
    /// accounted for by the caller (parent/first-child margin collapsing).
    fn layout_box(&mut self, b: usize, x: f32, y: f32, w: f32, forced_h: Option<f32>, cb_h_known: bool, absorbed: bool) -> BlockRes {
        let st = self.st(b);
        let positioned = st.position != Position::Static && st.position != Position::Sticky;
        if positioned {
            self.abs.push(Vec::new());
        }
        let start = self.dl.len();
        let bfc = self.is_bfc_root(b);
        if bfc {
            self.floats.push(FloatCtx::default());
        }
        let res = match self.bx(b).kind.clone() {
            Kind::Replaced(_) => {
                let (_, h) = self.replaced_size(b, w);
                let h = forced_h.unwrap_or(h);
                self.paint_replaced(b, x, y, w, h);
                self.anchor(b, x, y);
                BlockRes { h, first_bl: None, last_bl: Some(h), escaped_mb: MarginPair::default() }
            }
            Kind::Table => self.layout_table(b, x, y, w),
            _ => self.layout_block_container(b, x, y, w, forced_h, cb_h_known, absorbed, bfc),
        };
        let mut res = res;
        if bfc {
            let fc = self.floats.pop().unwrap();
            // BFC roots contain their floats (CSS 2 §10.6.7)
            let fb = fc.bottom();
            if fb > y + res.h && forced_h.is_none() && st.height.is_auto() && !matches!(self.bx(b).kind, Kind::Replaced(_)) {
                let (_, _, _, pbb) = self.pb(&st, w);
                let extra = fb + pbb - (y + res.h);
                if extra > 0.0 {
                    res.h += extra;
                    self.grow_bg(start, b, extra);
                }
            }
        }
        if positioned {
            let pending = self.abs.pop().unwrap_or_default();
            let (bl, br, bt, bb) = (st.border_w(3), st.border_w(1), st.border_w(0), st.border_w(2));
            for p in pending {
                self.layout_abs(p, x + bl, y + bt, w - bl - br, res.h - bt - bb);
            }
        }
        if st.position == Position::Relative {
            let cbw = w;
            let dx = if !st.inset[3].is_auto() { st.inset[3].resolve(cbw) } else if !st.inset[1].is_auto() { -st.inset[1].resolve(cbw) } else { 0.0 };
            let dy = if !st.inset[0].is_auto() { st.inset[0].resolve_opt(None).unwrap_or(0.0) } else if !st.inset[2].is_auto() { -st.inset[2].resolve_opt(None).unwrap_or(0.0) } else { 0.0 };
            let end = self.dl.len();
            self.translate_range(start, end, dx, dy);
        }
        if st.opacity < 0.02 {
            for c in &mut self.dl[start..] {
                if !matches!(c, Cmd::Anchor { .. } | Cmd::ClipPush { .. } | Cmd::ClipPop) {
                    *c = Cmd::Nop;
                }
            }
        } else if st.opacity < 1.0 {
            for c in &mut self.dl[start..] {
                match c {
                    Cmd::Rect { color, .. } | Cmd::Text { color, .. } => *color = color.with_opacity(st.opacity),
                    _ => {}
                }
            }
        }
        res
    }

    /// Increase the height of the background/border commands emitted first for box `b`.
    fn grow_bg(&mut self, start: usize, _b: usize, extra: f32) {
        for c in &mut self.dl[start..] {
            match c {
                Cmd::Rect { h, .. } | Cmd::Border { h, .. } | Cmd::BgImage { h, .. } => {
                    *h += extra;
                }
                Cmd::ClipPush { h, .. } => *h += extra,
                _ => break,
            }
        }
    }

    fn layout_block_container(&mut self, b: usize, x: f32, y: f32, w: f32, forced_h: Option<f32>, _cb_h_known: bool, absorbed: bool, bfc: bool) -> BlockRes {
        let st = self.st(b);
        let (pl, pr, pt, pbb) = self.pb(&st, w);
        let cx = x + pl;
        let cy = y + pt;
        let cw = fmax(0.0, w - pl - pr);
        self.anchor(b, x, y);
        let area_idx = self.bx(b).node.map(|n| {
            self.dl.push(Cmd::Area { x, y, w, h: 0.0, node: n });
            self.dl.len() - 1
        });
        // placeholder for background and border
        let bg_slot = self.dl.len();
        self.dl.push(Cmd::Nop);
        self.dl.push(Cmd::Nop);
        self.dl.push(Cmd::Nop);
        let clip = st.overflow_hidden && !matches!(self.bx(b).kind, Kind::Cell);
        let clip_slot = self.dl.len();
        if clip {
            self.dl.push(Cmd::Nop);
        }
        let spec_h = forced_h.map(|h| fmax(0.0, h - pt - pbb)).or_else(|| st.height.resolve_opt(None).map(|h| if st.border_box { fmax(0.0, h - pt - pbb) } else { h }));
        let kids = self.bx(b).children.clone();
        let inline_ctx = !kids.is_empty() && kids.iter().all(|&c| is_inline_level(self.bx(c)) || is_out_of_flow(self.bx(c)));
        let mut escaped = MarginPair::default();
        let (content_h, first_bl, last_bl) = if matches!(self.bx(b).kind, Kind::Grid | Kind::InlineGrid) {
            self.layout_grid(b, cx, cy, cw, spec_h)
        } else if matches!(self.bx(b).kind, Kind::Flex | Kind::InlineFlex) {
            self.layout_flex(b, cx, cy, cw, spec_h)
        } else if inline_ctx {
            self.layout_inline(b, cx, cy, cw)
        } else {
            // Parent/first-child top margin: if this box has no top border/padding
            // and is not a BFC root, its first child's margin was absorbed above.
            let can_absorb_top = absorbed && pt == 0.0 && !bfc;
            let can_escape_bottom = pbb == 0.0 && !bfc && spec_h.is_none();
            let (h, f, l, esc) = self.layout_block_children(b, cx, cy, cw, can_absorb_top, can_escape_bottom);
            escaped = esc;
            (h, f, l)
        };
        let mut ch = spec_h.unwrap_or(content_h);
        // min/max height
        if let Some(mx) = st.max_height.resolve_opt(None) {
            let mx = if st.border_box { fmax(0.0, mx - pt - pbb) } else { mx };
            if ch > mx && forced_h.is_none() {
                ch = mx;
            }
        }
        if let Some(mn) = st.min_height.resolve_opt(Some(self.vh)) {
            let mn = if st.border_box { fmax(0.0, mn - pt - pbb) } else { mn };
            if ch < mn {
                ch = mn;
            }
        }
        let h = ch + pt + pbb;
        // fill background
        let saved: Vec<Cmd> = self.dl.drain(bg_slot..).collect();
        self.paint_bg_border(b, x, y, w, h);
        let n_bg = self.dl.len() - bg_slot;
        for _ in n_bg..3 {
            self.dl.push(Cmd::Nop);
        }
        let mut rest = saved.into_iter().skip(3);
        let mut tail: Vec<Cmd> = Vec::new();
        if clip {
            rest.next();
            tail.push(Cmd::ClipPush { x, y, w, h });
        }
        tail.extend(rest);
        let _ = clip_slot;
        self.dl.extend(tail);
        if clip {
            self.dl.push(Cmd::ClipPop);
        }
        // list marker
        if st.display == Display::ListItem {
            if let Some(ord) = self.bx(b).ordinal.or(Some(1)) {
                if let Some(text) = marker_text(&st, ord) {
                    let font = self.font(&st);
                    let mw = self.measure(&st, &text);
                    let bl = first_bl.unwrap_or(cy + st.font_size * st.ascent + (st.line_height_px() - st.font_size * (st.ascent + st.descent)) / 2.0);
                    let mx = if st.list_style_inside { cx } else { cx - mw - st.font_size * 0.45 };
                    if st.visible {
                        self.dl.push(Cmd::Text { x: mx, y: bl, w: mw, font, color: st.color, text, deco: 0, deco_color: st.color, ls: 0.0 });
                    }
                }
            }
        }
        if let Some(href) = self.href_of(b) {
            let id = self.link_id(&href);
            let node = self.bx(b).node.unwrap_or(0);
            self.dl.push(Cmd::Link { x, y, w, h, href: id, node });
        }
        if let Some(ai) = area_idx {
            if let Cmd::Area { h: ah, w: aw, .. } = &mut self.dl[ai] {
                *ah = h;
                *aw = w;
            }
        }
        if let Some(n) = self.bx(b).node {
            if self.dom.is(n, "button") {
                self.dl.push(Cmd::Control { x, y, w, h, node: n });
            }
        }
        BlockRes { h, first_bl, last_bl, escaped_mb: escaped }
    }

    /// Collapsed top margin of `b` including its first-children chain.
    fn top_margin_chain(&self, b: usize, cb_w: f32) -> MarginPair {
        let st = &self.bx(b).style;
        let mut m = MarginPair::of(st.margin[0].resolve(cb_w));
        let (_, _, pt, _) = self.pb(st, cb_w);
        if pt > 0.0 || self.is_bfc_root(b) || !matches!(self.bx(b).kind, Kind::Block) {
            return m;
        }
        let kids = &self.bx(b).children;
        let inline_ctx = kids.iter().all(|&c| is_inline_level(self.bx(c)) || is_out_of_flow(self.bx(c)));
        if inline_ctx {
            return m;
        }
        if let Some(&first) = kids.iter().find(|&&c| !is_out_of_flow(self.bx(c))) {
            m = m.add(self.top_margin_chain(first, cb_w));
        }
        m
    }

    fn is_empty_block(&self, b: usize) -> bool {
        let st = &self.bx(b).style;
        matches!(self.bx(b).kind, Kind::Block)
            && self.bx(b).children.is_empty()
            && st.height.resolve_opt(None).map(|h| h == 0.0).unwrap_or(true)
            && st.min_height.resolve_opt(None).map(|h| h == 0.0).unwrap_or(true)
            && st.border_w(0) == 0.0
            && st.border_w(2) == 0.0
            && st.padding[0].resolve(0.0) == 0.0
            && st.padding[2].resolve(0.0) == 0.0
            && st.display != Display::ListItem
    }

    fn layout_block_children(&mut self, b: usize, cx: f32, cy: f32, cw: f32, absorbed_top: bool, can_escape: bool) -> (f32, Option<f32>, Option<f32>, MarginPair) {
        let kids = self.bx(b).children.clone();
        let mut cursor = cy;
        let mut pending = MarginPair::default();
        let mut first_bl = None;
        let mut last_bl = None;
        let mut first_in_flow = true;
        for c in kids {
            let cst = self.st(c);
            if cst.is_out_of_flow() {
                let sy = cursor + pending.value();
                let target = if cst.position == Position::Fixed { 0 } else { self.abs.len() - 1 };
                self.abs[target].push(AbsPending { b: c, sx: cx, sy });
                continue;
            }
            if cst.float != Float::None {
                let fy = cursor + pending.value();
                self.place_float(c, cx, cw, fy);
                continue;
            }
            // clearance
            let mut clear_to = None;
            if cst.clear_both || cst.clear != Float::None {
                let fc = self.floats.last().unwrap();
                let cy2 = fc.clear_y(cst.clear_both || cst.clear == Float::Left, cst.clear_both || cst.clear == Float::Right);
                if cy2 > cursor + pending.value() {
                    clear_to = Some(cy2);
                }
            }
            if self.is_empty_block(c) {
                let mt = MarginPair::of(cst.margin[0].resolve(cw));
                let mb = MarginPair::of(cst.margin[2].resolve(cw));
                pending = pending.add(mt).add(mb);
                self.anchor(c, cx, cursor + pending.value());
                continue;
            }
            let chain = self.top_margin_chain(c, cw);
            let top_m = if first_in_flow && absorbed_top { MarginPair::default() } else { pending.add(chain) };
            let mut top = cursor + top_m.value();
            if let Some(cy2) = clear_to {
                top = fmax(top, cy2);
            }
            // BFC roots next to floats are narrowed (CSS 2 §9.5).
            let (mut x0, mut avail) = (cx, cw);
            if self.is_bfc_root(c) && !matches!(self.bx(c).kind, Kind::Replaced(_)) {
                let fc = self.floats.last().unwrap();
                let (l, r) = fc.band(top, 1.0, cx, cx + cw);
                x0 = l;
                avail = r - l;
            }
            let (ml, w, _mr) = self.block_width(c, cw, avail);
            let res = self.layout_box(c, x0 + ml, top, w, None, false, true);
            if first_bl.is_none() {
                first_bl = res.first_bl;
            }
            if res.last_bl.is_some() {
                last_bl = res.last_bl;
            }
            cursor = top + res.h;
            let mb = MarginPair::of(cst.margin[2].resolve(cw));
            pending = mb.add(res.escaped_mb);
            first_in_flow = false;
        }
        let escaped = if can_escape {
            pending
        } else {
            cursor += pending.value();
            MarginPair::default()
        };
        (fmax(0.0, cursor - cy), first_bl, last_bl, escaped)
    }

    fn place_float(&mut self, c: usize, cx: f32, cw: f32, y: f32) -> (f32, f32) {
        let st = self.st(c);
        let ml = st.margin[3].resolve(cw);
        let mr = st.margin[1].resolve(cw);
        let mt = st.margin[0].resolve(cw);
        let mb = st.margin[2].resolve(cw);
        let w = self.shrink_to_fit(c, cw, cw - ml - mr);
        let outer_w = w + ml + mr;
        let left = st.float == Float::Left;
        let mut y = y;
        if st.clear_both || st.clear != Float::None {
            let fc = self.floats.last().unwrap();
            y = fmax(y, fc.clear_y(st.clear_both || st.clear == Float::Left, st.clear_both || st.clear == Float::Right));
        }
        // find a y where it fits
        let mut guard = 0;
        loop {
            let fc = self.floats.last().unwrap();
            let (l, r) = fc.band(y, 1.0, cx, cx + cw);
            if r - l >= outer_w || guard > 100 {
                break;
            }
            match fc.next_edge(y) {
                Some(ny) if ny > y => y = ny,
                _ => break,
            }
            guard += 1;
        }
        let fc = self.floats.last().unwrap();
        let (l, r) = fc.band(y, 1.0, cx, cx + cw);
        let x = if left { l + ml } else { r - mr - w };
        let res = self.layout_box(c, x, y + mt, w, None, false, false);
        let fb = FloatBox { left, x0: x - ml, x1: x + w + mr, y0: y, y1: y + mt + res.h + mb };
        self.floats.last_mut().unwrap().floats.push(fb);
        (outer_w, mt + res.h + mb)
    }

    fn layout_abs(&mut self, p: AbsPending, cbx: f32, cby: f32, cbw: f32, cbh: f32) {
        let b = p.b;
        let st = self.st(b);
        let l = st.inset[3].resolve_opt(Some(cbw));
        let r = st.inset[1].resolve_opt(Some(cbw));
        let t = st.inset[0].resolve_opt(Some(cbh));
        let bo = st.inset[2].resolve_opt(Some(cbh));
        let ml = st.margin[3].resolve(cbw);
        let mr = st.margin[1].resolve(cbw);
        let mt = st.margin[0].resolve(cbw);
        let mb = st.margin[2].resolve(cbw);
        let (pl, pr, pt, pbb) = self.pb(&st, cbw);
        let w = match (l, r, st.width.is_auto()) {
            (Some(l), Some(r), true) if !matches!(self.bx(b).kind, Kind::Replaced(_) | Kind::Table) => fmax(0.0, cbw - l - r - ml - mr),
            _ => {
                let avail = cbw - l.unwrap_or(0.0) - r.unwrap_or(0.0) - ml - mr;
                self.shrink_to_fit(b, cbw, fmax(avail, 0.0))
            }
        };
        let w = self.clamp_w(&st, w, cbw, pl + pr);
        let x = match (l, r) {
            (Some(l), Some(r)) if st.margin[3].is_auto() && st.margin[1].is_auto() => cbx + l + fmax(0.0, (cbw - l - r - w) / 2.0),
            (Some(l), _) => cbx + l + ml,
            (None, Some(r)) => cbx + cbw - r - mr - w,
            _ => p.sx + ml,
        };
        let forced_h = match (t, bo, st.height.is_auto()) {
            (Some(t), Some(bo), true) => Some(fmax(pt + pbb, cbh - t - bo - mt - mb)),
            _ => st.height.resolve_opt(Some(cbh)).map(|h| if st.border_box { h } else { h + pt + pbb }),
        };
        let y0 = match t {
            Some(t) => cby + t + mt,
            None => p.sy + mt,
        };
        let start = self.dl.len();
        let res = self.layout_box(b, x, y0, w, forced_h, true, false);
        if t.is_none() {
            if let Some(bo) = bo {
                let ny = cby + cbh - bo - mb - res.h;
                let end = self.dl.len();
                self.translate_range(start, end, 0.0, ny - y0);
            }
        }
    }

    // ---------------------------------------------------------------- inline layout

    fn collect_segments(&mut self, b: usize, segs: &mut Vec<Seg>, prev_space: &mut bool, col: &mut usize) {
        let kids = self.bx(b).children.clone();
        for c in kids {
            let kind = self.bx(c).kind.clone();
            if is_out_of_flow(self.bx(c)) {
                if self.st(c).float != Float::None {
                    segs.push(Seg::Float(c));
                } else {
                    segs.push(Seg::Abs(c));
                }
                continue;
            }
            match kind {
                Kind::Text(t) => self.text_segments(c, &t, segs, prev_space, col),
                Kind::Break => {
                    segs.push(Seg::Break);
                    *prev_space = true;
                    *col = 0;
                }
                Kind::Inline => {
                    segs.push(Seg::Open(c));
                    self.collect_segments(c, segs, prev_space, col);
                    segs.push(Seg::Close(c));
                }
                _ => {
                    segs.push(Seg::Atomic(c));
                    *prev_space = false;
                }
            }
        }
    }

    fn text_segments(&mut self, b: usize, t: &str, segs: &mut Vec<Seg>, prev_space: &mut bool, col: &mut usize) {
        let st = self.st(b);
        let font = self.font(&st);
        let ws = st.white_space;
        let wraps = ws.wraps();
        let mut word = String::new();
        let space_w = self.measure(&st, " ") + st.word_spacing;
        let push_word = |this: &mut Self, word: &mut String, space: bool, brk: bool, segs: &mut Vec<Seg>| {
            let w = this.measure(&st, word);
            segs.push(Seg::Word { text: core::mem::take(word), style: st.clone(), font: font.clone(), w, space, space_w, brk });
        };
        if ws.collapses_spaces() {
            for ch in t.chars() {
                let is_nl = ch == '\n';
                if is_nl && ws.preserves_newlines() {
                    if !word.is_empty() {
                        push_word(self, &mut word, false, wraps, segs);
                    } else if let Some(Seg::Word { space, .. }) = segs.last_mut() {
                        *space = false;
                    }
                    segs.push(Seg::Break);
                    *prev_space = true;
                    continue;
                }
                if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c') {
                    if !*prev_space {
                        push_word(self, &mut word, true, wraps, segs);
                        *prev_space = true;
                    }
                    continue;
                }
                if is_cjk(ch) && wraps {
                    if !word.is_empty() {
                        push_word(self, &mut word, false, true, segs);
                    }
                    word.push(ch);
                    push_word(self, &mut word, false, true, segs);
                    *prev_space = false;
                    continue;
                }
                word.push(ch);
                *prev_space = false;
                // soft-hyphen / hyphen / slash break opportunities
                if wraps && (ch == '-' || ch == '\u{AD}' || ch == '/') && word.chars().count() > 2 {
                    push_word(self, &mut word, false, true, segs);
                }
            }
            if !word.is_empty() {
                push_word(self, &mut word, false, false, segs);
            }
        } else {
            // pre, pre-wrap: preserve spaces; newlines force breaks; tabs to 8 columns
            for ch in t.chars() {
                match ch {
                    '\n' => {
                        if !word.is_empty() {
                            push_word(self, &mut word, false, wraps, segs);
                        }
                        segs.push(Seg::Break);
                        *col = 0;
                    }
                    '\t' => {
                        let n = 8 - (*col % 8);
                        for _ in 0..n {
                            word.push(' ');
                        }
                        *col += n;
                    }
                    ' ' if wraps => {
                        word.push(' ');
                        *col += 1;
                        push_word(self, &mut word, false, true, segs);
                    }
                    c => {
                        word.push(c);
                        *col += 1;
                    }
                }
            }
            if !word.is_empty() {
                push_word(self, &mut word, false, false, segs);
            }
            *prev_space = false;
        }
    }

    fn inline_mbp(&self, b: usize, cw: f32, left: bool) -> f32 {
        let st = &self.bx(b).style;
        let i = if left { 3 } else { 1 };
        st.margin[i].resolve(cw) + st.padding[i].resolve(cw) + st.border_w(i)
    }

    /// Lay out an atomic inline at (0,0); returns (outer width, outer height, baseline from outer top, dl range, ml, mt).
    fn layout_atomic(&mut self, c: usize, cw: f32) -> (f32, f32, f32, (usize, usize), f32, f32) {
        let st = self.st(c);
        let ml = st.margin[3].resolve(cw);
        let mr = st.margin[1].resolve(cw);
        let mt = st.margin[0].resolve(cw);
        let mb = st.margin[2].resolve(cw);
        let w = self.shrink_to_fit(c, cw, fmax(0.0, cw - ml - mr));
        let start = self.dl.len();
        let res = self.layout_box(c, 0.0, 0.0, w, None, false, false);
        let end = self.dl.len();
        let is_repl = matches!(self.bx(c).kind, Kind::Replaced(_));
        // baseline of inline-block: last line box, unless overflow is not visible
        let bl = if is_repl || st.overflow_hidden { res.h } else { res.last_bl.unwrap_or(res.h) };
        (w + ml + mr, res.h + mt + mb, bl + mt, (start, end), ml, mt)
    }

    fn layout_inline(&mut self, container: usize, cx: f32, cy: f32, cw: f32) -> (f32, Option<f32>, Option<f32>) {
        let cst = self.st(container);
        let mut segs = Vec::new();
        let mut prev_space = true;
        let mut col = 0;
        self.collect_segments(container, &mut segs, &mut prev_space, &mut col);
        let strut_h = cst.line_height_px();
        let mut y = cy;
        let mut line: Vec<Piece> = Vec::new();
        let mut x: f32 = 0.0;
        let indent = cst.text_indent.resolve(cw);
        let mut first_line = true;
        let mut open_stack: Vec<usize> = Vec::new(); // inline boxes open at start of current line
        let mut first_bl = None;
        let mut last_bl = None;
        let mut line_start_dl = self.dl.len();
        let mut pending_floats: Vec<usize> = Vec::new();
        let mut shift_stack: Vec<f32> = vec![0.0];
        let mut rel_stack: Vec<(f32, f32)> = vec![(0.0, 0.0)];
        let band = |this: &Self, y: f32| -> (f32, f32) { this.floats.last().unwrap().band(y, strut_h, cx, cx + cw) };
        let (mut ll, mut lr) = band(self, y);
        let mut avail = lr - ll - if first_line { indent } else { 0.0 };
        let mut any_content = false;
        let mut i = 0;
        while i <= segs.len() {
            let seg = segs.get(i).cloned();
            let mut flush = false;
            let mut forced = false;
            match &seg {
                None => flush = true,
                Some(Seg::Word { text, style, font, w, space, space_w, brk: _ }) => {
                    let can_break = Some(segs_brk(&segs, i));
                    let wraps = style.white_space.wraps();
                    if any_content && x + w > avail + 0.01 && can_break.unwrap_or(false) && wraps {
                        flush = true;
                    } else {
                        if !any_content && x + w > avail + 0.01 && wraps {
                            // empty line too narrow because of floats: move down
                            let fc = self.floats.last().unwrap();
                            if (lr - ll) < cw {
                                if let Some(ny) = fc.next_edge(y) {
                                    y = ny;
                                    let (a, b2) = band(self, y);
                                    ll = a;
                                    lr = b2;
                                    avail = lr - ll - if first_line { indent } else { 0.0 };
                                    continue;
                                }
                            }
                        }
                        let shift = *shift_stack.last().unwrap();
                        line.push(Piece { kind: PieceKind::Text { text: text.clone(), style: style.clone(), font: font.clone(), space: *space, space_w: *space_w }, x, w: *w, shift, rel: *rel_stack.last().unwrap() });
                        x += w + if *space { *space_w } else { 0.0 };
                        any_content = true;
                        i += 1;
                    }
                }
                Some(Seg::Open(b)) => {
                    let bst = self.st(*b);
                    let shift = *shift_stack.last().unwrap()
                        + match bst.vertical_align {
                            VAlign::Sub => bst.font_size * 0.25,
                            VAlign::Super => -bst.font_size * 0.4,
                            VAlign::Len(l) => -l,
                            _ => 0.0,
                        };
                    shift_stack.push(shift);
                    let w = self.inline_mbp(*b, cw, true);
                    line.push(Piece { kind: PieceKind::Open(*b), x, w, shift, rel: *rel_stack.last().unwrap() });
                    let r0 = *rel_stack.last().unwrap();
                    let rel = if bst.position == Position::Relative {
                        let dx = if !bst.inset[3].is_auto() { bst.inset[3].resolve(cw) } else if !bst.inset[1].is_auto() { -bst.inset[1].resolve(cw) } else { 0.0 };
                        let dy = if !bst.inset[0].is_auto() { bst.inset[0].resolve(0.0) } else if !bst.inset[2].is_auto() { -bst.inset[2].resolve(0.0) } else { 0.0 };
                        (r0.0 + dx, r0.1 + dy)
                    } else { r0 };
                    rel_stack.push(rel);
                    x += w;
                    i += 1;
                }
                Some(Seg::Close(b)) => {
                    let w = self.inline_mbp(*b, cw, false);
                    let shift = *shift_stack.last().unwrap();
                    if shift_stack.len() > 1 {
                        shift_stack.pop();
                    }
                    if rel_stack.len() > 1 {
                        rel_stack.pop();
                    }
                    line.push(Piece { kind: PieceKind::Close(*b), x, w, shift, rel: *rel_stack.last().unwrap() });
                    x += w;
                    i += 1;
                }
                Some(Seg::Atomic(b)) => {
                    let (w, h, bl, range, ml, mt) = self.layout_atomic(*b, cw);
                    if any_content && x + w > avail + 0.01 && cst.white_space.wraps() {
                        // discard and redo on next line
                        self.dl.truncate(range.0);
                        flush = true;
                    } else {
                        let shift = *shift_stack.last().unwrap();
                        line.push(Piece { kind: PieceKind::Atomic { b: *b, h, baseline: bl, range, ml, mt }, x, w, shift, rel: *rel_stack.last().unwrap() });
                        x += w;
                        any_content = true;
                        i += 1;
                    }
                }
                Some(Seg::Break) => {
                    flush = true;
                    forced = true;
                    i += 1;
                }
                Some(Seg::Float(b)) => {
                    let fy = y;
                    if line.is_empty() || !any_content {
                        self.place_float(*b, cx, cw, fy);
                        let (a, b2) = band(self, y);
                        ll = a;
                        lr = b2;
                        avail = lr - ll - if first_line { indent } else { 0.0 };
                    } else {
                        pending_floats.push(*b);
                    }
                    i += 1;
                }
                Some(Seg::Abs(b)) => {
                    let st = self.st(*b);
                    let target = if st.position == Position::Fixed { 0 } else { self.abs.len() - 1 };
                    self.abs[target].push(AbsPending { b: *b, sx: cx + ll - cx + x, sy: y });
                    i += 1;
                }
            }
            if flush {
                let is_last = seg.is_none();
                if is_last && line.is_empty() && !any_content && !first_line {
                    break;
                }
                if is_last && line.iter().all(|p| matches!(p.kind, PieceKind::Open(_) | PieceKind::Close(_))) && !any_content && open_stack.is_empty() && line.is_empty() {
                    break;
                }
                let only_markers = !any_content && !forced;
                if only_markers && line.iter().all(|p| matches!(p.kind, PieceKind::Open(_) | PieceKind::Close(_))) && is_last {
                    // A trailing set of empty inline boxes: emit nothing but anchors.
                    if first_line && line.iter().any(|p| matches!(p.kind, PieceKind::Open(_))) {
                        // empty inline content entirely: zero height
                    }
                    for p in &line {
                        if let PieceKind::Open(b) = p.kind {
                            self.anchor(b, cx + ll + p.x, y);
                        }
                    }
                    break;
                }
                let lx = ll + if first_line { indent } else { 0.0 };
                let (lh, bl) = self.finish_line(&mut line, &mut open_stack, lx, y, avail, &cst, strut_h, is_last || forced, line_start_dl);
                if first_bl.is_none() {
                    first_bl = Some(bl);
                }
                last_bl = Some(bl);
                y += lh;
                first_line = false;
                x = 0.0;
                any_content = false;
                line_start_dl = self.dl.len();
                for f in pending_floats.drain(..) {
                    self.place_float(f, cx, cw, y);
                }
                let (a, b2) = band(self, y);
                ll = a;
                lr = b2;
                avail = lr - ll;
                // re-open inline boxes that continue onto the next line
                if is_last {
                    break;
                }
            }
        }
        (y - cy, first_bl, last_bl)
    }

    /// Position the pieces of one line box and emit paint commands.
    /// Returns (line height, absolute baseline y).
    fn finish_line(&mut self, line: &mut Vec<Piece>, open_stack: &mut Vec<usize>, lx: f32, ly: f32, avail: f32, cst: &Rc<Style>, strut_h: f32, last: bool, start_dl: usize) -> (f32, f32) {
        // strip trailing collapsible space
        let mut used = 0.0;
        for p in line.iter().rev() {
            match &p.kind {
                PieceKind::Text { .. } | PieceKind::Atomic { .. } => {
                    used = p.x + p.w;
                    break;
                }
                PieceKind::Close(_) => {}
                PieceKind::Open(_) => {}
            }
        }
        if let Some(p) = line.last() {
            if matches!(p.kind, PieceKind::Close(_)) {
                used = fmax(used, p.x + p.w);
            }
        }
        let mut last_text = None;
        for (k, p) in line.iter().enumerate() {
            if matches!(p.kind, PieceKind::Text { .. }) {
                last_text = Some(k);
            }
        }
        if let Some(k) = last_text {
            if let PieceKind::Text { space, style, .. } = &mut line[k].kind {
                if style.white_space.collapses_spaces() {
                    *space = false;
                }
            }
        }
        // vertical metrics relative to baseline 0
        let half = |st: &Style| -> (f32, f32) {
            let lh = st.line_height_px();
            let a = st.font_size * st.ascent;
            let d = st.font_size * st.descent;
            let hl = (lh - (a + d)) / 2.0;
            (-(a + hl), d + hl)
        };
        let (mut top, mut bot) = half(cst);
        let _ = strut_h;
        let mut aligned_tb: Vec<(usize, f32, bool)> = Vec::new(); // (piece idx, height, is_top)
        for (k, p) in line.iter().enumerate() {
            match &p.kind {
                PieceKind::Text { style, .. } => {
                    let (t, b) = half(style);
                    top = fmin(top, t + p.shift);
                    bot = fmax(bot, b + p.shift);
                }
                PieceKind::Open(b) => {
                    let st = self.st(*b);
                    let (t, bb) = half(&st);
                    top = fmin(top, t + p.shift);
                    bot = fmax(bot, bb + p.shift);
                }
                PieceKind::Atomic { b, h, baseline, .. } => {
                    let st = self.st(*b);
                    match st.vertical_align {
                        VAlign::Top | VAlign::Bottom => aligned_tb.push((k, *h, st.vertical_align == VAlign::Top)),
                        VAlign::Middle => {
                            let c = -cst.font_size * 0.25;
                            top = fmin(top, c - h / 2.0);
                            bot = fmax(bot, c + h / 2.0);
                        }
                        VAlign::TextTop => {
                            top = fmin(top, -cst.font_size * cst.ascent);
                            bot = fmax(bot, -cst.font_size * cst.ascent + h);
                        }
                        _ => {
                            top = fmin(top, p.shift - baseline);
                            bot = fmax(bot, p.shift + h - baseline);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut lh = bot - top;
        for (_, h, _) in &aligned_tb {
            if *h > lh {
                lh = *h;
            }
        }
        let baseline = ly - top;
        // horizontal alignment
        let free = fmax(0.0, avail - used);
        let mut offset = match cst.text_align {
            TextAlign::Right => free,
            TextAlign::Center => free / 2.0,
            _ => 0.0,
        };
        if avail < used {
            offset = 0.0;
        }
        let mut extra_per_gap = 0.0;
        if cst.text_align == TextAlign::Justify && !last {
            let gaps = line.iter().enumerate().filter(|(k, p)| matches!(&p.kind, PieceKind::Text { space: true, .. }) && Some(*k) != last_text).count();
            if gaps > 0 {
                extra_per_gap = free / gaps as f32;
            }
        }
        // compute final x for each piece
        let mut acc = 0.0;
        let mut xs = Vec::with_capacity(line.len());
        for p in line.iter() {
            xs.push(lx + offset + p.x + acc);
            if let PieceKind::Text { space: true, .. } = p.kind {
                acc += extra_per_gap;
            }
        }
        // atomics: translate to final position
        for (k, p) in line.iter().enumerate() {
            if let PieceKind::Atomic { b, h, baseline: bl, range, ml, mt } = &p.kind {
                let st = self.st(*b);
                let top_y = match st.vertical_align {
                    VAlign::Top => ly,
                    VAlign::Bottom => ly + lh - h,
                    VAlign::Middle => baseline - cst.font_size * 0.25 - h / 2.0,
                    VAlign::TextTop => baseline - cst.font_size * cst.ascent,
                    _ => baseline + p.shift - bl,
                };
                let (s, e) = *range;
                self.translate_range(s, e, xs[k] + ml + p.rel.0, top_y + mt + p.rel.1);
            }
        }
        // inline box fragments (backgrounds/borders/links) inserted before line content
        let mut frag_cmds: Vec<Cmd> = Vec::new();
        let mut frag_rel: BTreeMap<usize, (f32, f32)> = BTreeMap::new();
        let mut stack: Vec<(usize, f32, bool)> = open_stack.iter().map(|&b| (b, lx + offset, false)).collect();
        let mut end_x = lx + offset + used + acc;
        let mut fragments: Vec<(usize, f32, f32, bool, bool)> = Vec::new(); // (box, x0, x1, starts_here, ends_here)
        for (k, p) in line.iter().enumerate() {
            match p.kind {
                PieceKind::Open(b) => {
                    let ml = self.st(b).margin[3].resolve(0.0);
                    stack.push((b, xs[k] + ml, true));
                    if let Some(k2) = line.iter().skip(k + 1).position(|q| !matches!(q.kind, PieceKind::Open(_))) {
                        frag_rel.insert(b, line[k + 1 + k2].rel);
                    }
                }
                PieceKind::Close(b) => {
                    if let Some(pos) = stack.iter().rposition(|s| s.0 == b) {
                        let (bb, x0, starts) = stack.remove(pos);
                        let mr = self.st(b).margin[1].resolve(0.0);
                        fragments.push((bb, x0, xs[k] + p.w - mr, starts, true));
                    }
                }
                _ => {}
            }
        }
        if let Some(p) = line.last() {
            end_x = fmax(end_x, xs[line.len() - 1] + p.w);
        }
        for (b, x0, starts) in &stack {
            fragments.push((*b, *x0, end_x, *starts, false));
        }
        *open_stack = stack.iter().map(|s| s.0).collect();
        // paint fragments outermost first (sorted by box index, which follows tree order)
        fragments.sort_by(|a, b| a.0.cmp(&b.0));
        for (b, x0, x1, starts, ends) in fragments {
            let st = self.st(b);
            let (rx, ry) = frag_rel.get(&b).copied().unwrap_or_else(|| line.first().map(|p| p.rel).unwrap_or((0.0, 0.0)));
            let (x0, x1, baseline) = (x0 + rx, x1 + rx, baseline + ry);
            let a = st.font_size * st.ascent;
            let d = st.font_size * st.descent;
            let pt = st.padding[0].resolve(0.0) + st.border_w(0);
            let pb = st.padding[2].resolve(0.0) + st.border_w(2);
            let fy = baseline - a - pt;
            let fh = a + d + pt + pb;
            if st.visible && st.background_color.a > 0 {
                frag_cmds.push(Cmd::Rect { x: x0, y: fy, w: x1 - x0, h: fh, color: st.background_color, radius: st.border_radius });
            }
            let mut widths = [st.border_w(0), st.border_w(1), st.border_w(2), st.border_w(3)];
            if !starts {
                widths[3] = 0.0;
            }
            if !ends {
                widths[1] = 0.0;
            }
            if st.visible && widths.iter().any(|&w| w > 0.0) {
                frag_cmds.push(Cmd::Border {
                    x: x0,
                    y: fy,
                    w: x1 - x0,
                    h: fh,
                    widths,
                    colors: [st.border_color_at(0), st.border_color_at(1), st.border_color_at(2), st.border_color_at(3)],
                    styles: st.border_style,
                    radius: st.border_radius,
                });
            }
            if starts {
                if let Some(n) = self.bx(b).node {
                    if self.dom.elem(n).map(|e| e.id().is_some() || e.attr("name").is_some()).unwrap_or(false) {
                        frag_cmds.push(Cmd::Anchor { x: x0, y: ly, node: n });
                    }
                }
            }
            if let Some(href) = self.href_of(b) {
                let id = self.link_id(&href);
                frag_cmds.push(Cmd::Link { x: x0, y: ly, w: x1 - x0, h: lh, href: id, node: self.bx(b).node.unwrap_or(0) });
            } else if let Some(n) = self.bx(b).node {
                frag_cmds.push(Cmd::Area { x: x0, y: ly, w: x1 - x0, h: lh, node: n });
            }
        }
        // text: merge adjacent runs sharing a style
        let mut texts: Vec<Cmd> = Vec::new();
        let mut k = 0;
        while k < line.len() {
            if let PieceKind::Text { text, style, font, space, space_w } = &line[k].kind {
                let mut s = text.clone();
                let mut w = line[k].w;
                let x0 = xs[k] + line[k].rel.0;
                let rel_y = line[k].rel.1;
                let shift = line[k].shift;
                let mut sp = *space;
                let mut j = k + 1;
                if extra_per_gap == 0.0 {
                    while j < line.len() {
                        if let PieceKind::Text { text: t2, style: s2, space: sp2, .. } = &line[j].kind {
                            if Rc::ptr_eq(style, s2) && line[j].shift == shift && line[j].rel == line[k].rel {
                                if sp {
                                    s.push(' ');
                                    w += space_w;
                                }
                                s.push_str(t2);
                                w += line[j].w;
                                sp = *sp2;
                                j += 1;
                                continue;
                            }
                        }
                        break;
                    }
                }
                if style.visible && !s.is_empty() {
                    texts.push(Cmd::Text {
                        x: x0,
                        y: baseline + shift + rel_y,
                        w,
                        font: font.clone(),
                        color: style.color,
                        text: s.replace('\u{AD}', ""),
                        deco: style.decorations(),
                        deco_color: if style.text_decoration != 0 { style.text_decoration_color.unwrap_or(style.color) } else { style.deco_color },
                        ls: style.letter_spacing,
                    });
                }
                k = j;
            } else {
                k += 1;
            }
        }
        // insert fragments before this line's atomic content, then append text
        let tail: Vec<Cmd> = self.dl.drain(start_dl..).collect();
        self.dl.extend(frag_cmds);
        self.dl.extend(tail);
        self.dl.extend(texts);
        line.clear();
        (lh, baseline)
    }

    // ---------------------------------------------------------------- tables

    fn table_grid(&self, t: usize) -> (Vec<usize>, Vec<usize>, Vec<Vec<(usize, usize, usize, usize)>>, usize) {
        // returns (captions, rows, cells per row: (cell box, col, colspan, rowspan), ncols)
        let mut caps = Vec::new();
        let mut head = Vec::new();
        let mut body = Vec::new();
        let mut foot = Vec::new();
        for &g in &self.bx(t).children {
            match self.bx(g).kind {
                Kind::Caption => caps.push(g),
                Kind::RowGroup => {
                    let rows: Vec<usize> = self.bx(g).children.clone();
                    match self.bx(g).style.display {
                        Display::TableHeaderGroup if head.is_empty() => head.extend(rows),
                        Display::TableFooterGroup if foot.is_empty() => foot.extend(rows),
                        _ => body.extend(rows),
                    }
                }
                _ => {}
            }
        }
        let mut rows = head;
        rows.extend(body);
        rows.extend(foot);
        let mut occupied: Vec<Vec<bool>> = Vec::new();
        let mut grid = Vec::new();
        let mut ncols = 0;
        for (ri, &r) in rows.iter().enumerate() {
            if occupied.len() <= ri {
                occupied.push(Vec::new());
            }
            let mut col = 0;
            let mut cells = Vec::new();
            for &c in &self.bx(r).children {
                while occupied[ri].get(col).copied().unwrap_or(false) {
                    col += 1;
                }
                let e = self.bx(c).node.and_then(|n| self.dom.elem(n));
                let cs = e.and_then(|e| e.attr("colspan")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, 1000);
                let mut rs = e.and_then(|e| e.attr("rowspan")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1).min(65534);
                if rs == 0 {
                    rs = rows.len() - ri;
                }
                let rs = rs.max(1);
                for rr in ri..ri + rs {
                    while occupied.len() <= rr {
                        occupied.push(Vec::new());
                    }
                    let row = &mut occupied[rr];
                    while row.len() < col + cs {
                        row.push(false);
                    }
                    for cc in col..col + cs {
                        row[cc] = true;
                    }
                }
                cells.push((c, col, cs, rs.min(rows.len() - ri)));
                col += cs;
                if col > ncols {
                    ncols = col;
                }
            }
            grid.push(cells);
        }
        (caps, rows, grid, ncols)
    }

    fn table_spacing(&self, t: usize) -> f32 {
        let st = &self.bx(t).style;
        if st.border_collapse { 0.0 } else { st.border_spacing }
    }

    /// Column (min, max, percent) widths.
    fn table_columns(&mut self, t: usize) -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<Vec<(usize, usize, usize, usize)>>, Vec<usize>, Vec<usize>) {
        let (caps, rows, grid, ncols) = self.table_grid(t);
        let mut mins = vec![0.0f32; ncols];
        let mut maxs = vec![0.0f32; ncols];
        let mut pcts = vec![0.0f32; ncols];
        let sp = self.table_spacing(t);
        let mut spanning = Vec::new();
        for row in &grid {
            for &(c, col, cs, _) in row {
                let (mn, mut mx) = self.intrinsic(c);
                let cst = self.st(c);
                if let LP::L { px: _, pct } = cst.width {
                    if pct > 0.0 && cs == 1 {
                        pcts[col] = fmax(pcts[col], pct);
                    }
                }
                if let Some(w) = cst.width.resolve_opt(None) {
                    let (pl, pr, _, _) = self.pb(&cst, 0.0);
                    let w = if cst.border_box { w } else { w + pl + pr };
                    mx = fmax(mn, w);
                }
                if cs == 1 {
                    mins[col] = fmax(mins[col], mn);
                    maxs[col] = fmax(maxs[col], mx);
                } else {
                    spanning.push((col, cs, mn, mx));
                }
            }
        }
        for (col, cs, mn, mx) in spanning {
            let end = (col + cs).min(ncols);
            let cur_min: f32 = mins[col..end].iter().sum::<f32>() + sp * (cs - 1) as f32;
            if mn > cur_min {
                let add = (mn - cur_min) / cs as f32;
                for m in &mut mins[col..end] {
                    *m += add;
                }
            }
            let cur_max: f32 = maxs[col..end].iter().sum::<f32>() + sp * (cs - 1) as f32;
            if mx > cur_max {
                let add = (mx - cur_max) / cs as f32;
                for m in &mut maxs[col..end] {
                    *m += add;
                }
            }
        }
        for i in 0..ncols {
            if maxs[i] < mins[i] {
                maxs[i] = mins[i];
            }
        }
        (mins, maxs, pcts, grid, rows, caps)
    }

    fn table_intrinsic(&mut self, t: usize) -> (f32, f32) {
        let (mins, maxs, _, _, _, _) = self.table_columns(t);
        let st = self.st(t);
        let sp = self.table_spacing(t);
        let n = mins.len() as f32;
        let (pl, pr, _, _) = self.pb(&st, 0.0);
        let extra = sp * (n + 1.0) + if st.border_collapse { st.border_w(1) + st.border_w(3) } else { pl + pr };
        (mins.iter().sum::<f32>() + extra, maxs.iter().sum::<f32>() + extra)
    }

    fn table_auto_width(&mut self, t: usize, avail: f32) -> f32 {
        let (mn, mx) = self.table_intrinsic(t);
        fmax(mn, fmin(mx, avail))
    }

    fn layout_table(&mut self, t: usize, x: f32, y: f32, w: f32) -> BlockRes {
        let st = self.st(t);
        let (mins, maxs, pcts, grid, rows, caps) = self.table_columns(t);
        let sp = self.table_spacing(t);
        let ncols = mins.len();
        let collapse = st.border_collapse;
        let (pl, pr, pt, pbb) = if collapse {
            (st.border_w(3) / 2.0, st.border_w(1) / 2.0, st.border_w(0) / 2.0, st.border_w(2) / 2.0)
        } else {
            self.pb(&st, w)
        };
        self.anchor(t, x, y);
        let mut cy = y;
        // captions (top)
        for &c in &caps {
            let res = self.layout_box(c, x, cy, w, None, false, false);
            cy += res.h;
        }
        let table_y = cy;
        let bg_slot = self.dl.len();
        self.dl.push(Cmd::Nop);
        self.dl.push(Cmd::Nop);
        self.dl.push(Cmd::Nop);
        let content_w = fmax(0.0, w - pl - pr - sp * (ncols as f32 + 1.0));
        // distribute column widths
        let sum_min: f32 = mins.iter().sum();
        let sum_max: f32 = maxs.iter().sum();
        let mut cols = vec![0.0f32; ncols];
        let auto_w = st.width.is_auto();
        // percentage columns first
        let mut pct_total = 0.0;
        for i in 0..ncols {
            if pcts[i] > 0.0 {
                cols[i] = fmax(mins[i], content_w * pcts[i] / 100.0);
                pct_total += cols[i];
            }
        }
        let rest_idx: Vec<usize> = (0..ncols).filter(|&i| pcts[i] == 0.0).collect();
        let rest_w = fmax(0.0, content_w - pct_total);
        let r_min: f32 = rest_idx.iter().map(|&i| mins[i]).sum();
        let r_max: f32 = rest_idx.iter().map(|&i| maxs[i]).sum();
        if !rest_idx.is_empty() {
            if rest_w >= r_max {
                let extra = rest_w - r_max;
                let grow_all = !auto_w || pct_total > 0.0 || true;
                for &i in &rest_idx {
                    cols[i] = maxs[i]
                        + if grow_all {
                            if r_max > 0.0 { extra * maxs[i] / r_max } else { extra / rest_idx.len() as f32 }
                        } else {
                            0.0
                        };
                }
            } else if rest_w >= r_min {
                let span = r_max - r_min;
                for &i in &rest_idx {
                    cols[i] = mins[i] + if span > 0.0 { (rest_w - r_min) * (maxs[i] - mins[i]) / span } else { 0.0 };
                }
            } else {
                for &i in &rest_idx {
                    cols[i] = mins[i];
                }
            }
        }
        let _ = (sum_min, sum_max);
        let mut col_x = vec![0.0f32; ncols + 1];
        let mut acc = x + pl + sp;
        for i in 0..ncols {
            col_x[i] = acc;
            acc += cols[i] + sp;
        }
        col_x[ncols] = acc;
        let nrows = rows.len();
        let mut row_h = vec![0.0f32; nrows];
        let mut row_y = vec![0.0f32; nrows];
        // lay out cells row by row
        struct CellOut {
            c: usize,
            row: usize,
            rs: usize,
            x: f32,
            w: f32,
            start: usize,
            end: usize,
            content_h: f32,
            bl: Option<f32>,
            bg_slot: usize,
            /// absolutely positioned descendants waiting for this (positioned) cell
            abs: Vec<AbsPending>,
        }
        let mut outs: Vec<CellOut> = Vec::new();
        let mut ry = table_y + pt + sp;
        let mut row_slots = Vec::new();
        for (ri, r) in rows.iter().enumerate() {
            row_y[ri] = ry;
            let rst = self.st(*r);
            let row_slot = self.dl.len();
            self.dl.push(Cmd::Nop);
            row_slots.push(row_slot);
            let mut h = rst.height.resolve_opt(None).unwrap_or(0.0);
            for &(c, col, cs, rs) in &grid[ri] {
                let cx0 = col_x[col.min(ncols)];
                let end_col = (col + cs).min(ncols);
                let cw = fmax(0.0, col_x[end_col] - sp - cx0);
                let cst = self.st(c);
                let (cpl, cpr, cpt, cpb) = self.pb(&cst, cw);
                let cell_slot = self.dl.len();
                self.dl.push(Cmd::Nop);
                self.dl.push(Cmd::Nop);
                self.dl.push(Cmd::Nop);
                self.anchor(c, cx0, ry);
                let start = self.dl.len();
                let positioned = cst.position != Position::Static && cst.position != Position::Sticky;
                if positioned {
                    self.abs.push(Vec::new());
                }
                self.floats.push(FloatCtx::default());
                let (ch, bl, _) = {
                    let kids = self.bx(c).children.clone();
                    let inline_ctx = !kids.is_empty() && kids.iter().all(|&k| is_inline_level(self.bx(k)) || is_out_of_flow(self.bx(k)));
                    if inline_ctx {
                        self.layout_inline(c, cx0 + cpl, ry + cpt, fmax(0.0, cw - cpl - cpr))
                    } else {
                        let (h, f, l, _) = self.layout_block_children(c, cx0 + cpl, ry + cpt, fmax(0.0, cw - cpl - cpr), false, false);
                        (h, f, l)
                    }
                };
                let fc = self.floats.pop().unwrap();
                let ch = fmax(ch, fc.bottom() - (ry + cpt));
                let end = self.dl.len();
                let spec = cst.height.resolve_opt(None).map(|h| if cst.border_box { h } else { h + cpt + cpb }).unwrap_or(0.0);
                let total = fmax(ch + cpt + cpb, spec);
                if rs == 1 && total > h {
                    h = total;
                }
                let abs = if positioned { self.abs.pop().unwrap_or_default() } else { Vec::new() };
                outs.push(CellOut { c, row: ri, rs, x: cx0, w: cw, start, end, content_h: total, bl, bg_slot: cell_slot, abs });
            }
            row_h[ri] = h;
            ry += h + sp;
        }
        // rowspan: grow last spanned row if needed
        for o in &outs {
            if o.rs > 1 {
                let last = (o.row + o.rs - 1).min(nrows - 1);
                let span_h: f32 = row_h[o.row..=last].iter().sum::<f32>() + sp * (last - o.row) as f32;
                if o.content_h > span_h {
                    row_h[last] += o.content_h - span_h;
                }
            }
        }
        // recompute row y positions
        let mut ry = table_y + pt + sp;
        let mut dy_rows = vec![0.0f32; nrows];
        for ri in 0..nrows {
            dy_rows[ri] = ry - row_y[ri];
            row_y[ri] = ry;
            ry += row_h[ri] + sp;
        }
        let mut table_h = ry - table_y + pbb - if nrows == 0 { 0.0 } else { 0.0 };
        if nrows == 0 {
            table_h = pt + pbb + sp;
        }
        if let Some(sh) = st.height.resolve_opt(None) {
            let sh = if st.border_box { sh } else { sh + pt + pbb };
            if sh > table_h {
                // distribute extra height to rows
                let extra = sh - table_h;
                if nrows > 0 {
                    let per = extra / nrows as f32;
                    let mut acc = 0.0;
                    for ri in 0..nrows {
                        dy_rows[ri] += acc;
                        row_y[ri] += acc;
                        row_h[ri] += per;
                        acc += per;
                    }
                }
                table_h = sh;
            }
        }
        let mut cell_areas: Vec<Cmd> = Vec::new();
        for (ri, &r) in rows.iter().enumerate() {
            if let Some(n) = self.bx(r).node {
                cell_areas.push(Cmd::Area { x: x + pl, y: row_y[ri], w: fmax(0.0, w - pl - pr), h: row_h[ri], node: n });
            }
        }
        // place cells: vertical alignment + backgrounds
        // baseline alignment per row
        let mut row_baseline = vec![0.0f32; nrows];
        for o in &outs {
            let cst = self.st(o.c);
            if cst.vertical_align == VAlign::Baseline {
                if let Some(bl) = o.bl {
                    let orig_top = row_y[o.row] - dy_rows[o.row];
                    row_baseline[o.row] = fmax(row_baseline[o.row], bl - orig_top);
                }
            }
        }
        let mut pending_abs: Vec<(usize, f32, f32, f32, f32, f32, Vec<AbsPending>)> = Vec::new();
        for o in outs.iter_mut() {
            let cst = self.st(o.c);
            let last = (o.row + o.rs - 1).min(nrows.saturating_sub(1));
            let cell_h = row_y[last] + row_h[last] - row_y[o.row];
            let orig_top = row_y[o.row] - dy_rows[o.row];
            let free = fmax(0.0, cell_h - o.content_h);
            let valign_dy = match cst.vertical_align {
                VAlign::Top => 0.0,
                VAlign::Bottom => free,
                VAlign::Baseline => match o.bl {
                    Some(bl) => fmax(0.0, fmin(free, row_baseline[o.row] - (bl - orig_top))),
                    None => 0.0,
                },
                _ => free / 2.0,
            };
            self.translate_range(o.start, o.end, 0.0, dy_rows[o.row] + valign_dy);
            // cell background + border into its slot
            let cy0 = row_y[o.row];
            if let Some(n) = self.bx(o.c).node {
                cell_areas.push(Cmd::Area { x: o.x, y: cy0, w: o.w, h: cell_h, node: n });
            }
            let before = self.dl.len();
            self.paint_bg_border(o.c, o.x, cy0, o.w, cell_h);
            let mut cmds: Vec<Cmd> = self.dl.drain(before..).collect();
            if collapse {
                // collapsing borders: shift half a border outwards so adjacent cells overlap
                for c in cmds.iter_mut() {
                    if let Cmd::Border { x, y, w, h, widths, .. } = c {
                        *x -= widths[3] / 2.0;
                        *y -= widths[0] / 2.0;
                        *w += (widths[1] + widths[3]) / 2.0;
                        *h += (widths[0] + widths[2]) / 2.0;
                    }
                }
            }
            for (k, c) in cmds.into_iter().enumerate().take(3) {
                self.dl[o.bg_slot + k] = c;
            }
            // positioned cell: it is the containing block for its abspos descendants
            if !o.abs.is_empty() {
                pending_abs.push((o.c, o.x, cy0, o.w, cell_h, dy_rows[o.row] + valign_dy, core::mem::take(&mut o.abs)));
            }
        }
        // row backgrounds
        for (ri, &r) in rows.iter().enumerate() {
            let rst = self.st(r);
            if rst.background_color.a > 0 && rst.visible {
                self.dl[row_slots[ri]] = Cmd::Rect { x: x + pl + sp, y: row_y[ri], w: fmax(0.0, col_x[ncols] - sp - (x + pl + sp)), h: row_h[ri], color: rst.background_color, radius: 0.0 };
            }
        }
        // table background/border
        let before = self.dl.len();
        self.paint_bg_border(t, x, table_y, w, table_h);
        let cmds: Vec<Cmd> = self.dl.drain(before..).collect();
        for (k, c) in cmds.into_iter().enumerate().take(3) {
            self.dl[bg_slot + k] = c;
        }
        let first_bl = outs.iter().filter(|o| o.row == 0).filter_map(|o| o.bl.map(|b| b + dy_rows[0])).next();
        for (c, cx, cy, cw, ch, dy, list) in pending_abs {
            let cst = self.st(c);
            let (bl, br, bt, bb) = (cst.border_w(3), cst.border_w(1), cst.border_w(0), cst.border_w(2));
            for mut p in list {
                p.sy += dy;
                self.layout_abs(p, cx + bl, cy + bt, cw - bl - br, ch - bt - bb);
            }
        }
        // hover areas go before the table's content so inner elements win hit tests
        self.dl.splice(bg_slot..bg_slot, cell_areas);
        BlockRes { h: table_y - y + table_h, first_bl, last_bl: first_bl, escaped_mb: MarginPair::default() }
    }

    // ---------------------------------------------------------------- flexbox

    fn layout_flex(&mut self, b: usize, cx: f32, cy: f32, cw: f32, spec_h: Option<f32>) -> (f32, Option<f32>, Option<f32>) {
        let st = self.st(b);
        let mut items: Vec<usize> = Vec::new();
        for &c in &self.bx(b).children.clone() {
            let cst = self.st(c);
            if cst.is_out_of_flow() {
                let target = if cst.position == Position::Fixed { 0 } else { self.abs.len() - 1 };
                self.abs[target].push(AbsPending { b: c, sx: cx, sy: cy });
            } else {
                items.push(c);
            }
        }
        items.sort_by_key(|&c| self.st(c).order);
        if st.flex_reverse {
            items.reverse();
        }
        if !st.flex_row {
            return self.layout_flex_column(b, &items, cx, cy, cw, spec_h);
        }
        let gap = st.column_gap;
        // hypothetical main sizes
        struct It {
            b: usize,
            base: f32,
            min: f32,
            max: f32,
            ml: f32,
            mr: f32,
            ml_auto: bool,
            mr_auto: bool,
            grow: f32,
            shrink: f32,
            size: f32,
        }
        let mut its: Vec<It> = Vec::new();
        for &c in &items {
            let cst = self.st(c);
            let (pl, pr, _, _) = self.pb(&cst, cw);
            let pbh = pl + pr;
            let base = match cst.flex_basis.resolve_opt(Some(cw)) {
                Some(v) => if cst.border_box { fmax(v, pbh) } else { v + pbh },
                None => match self.border_box_size(&cst, &cst.width, Some(cw), pbh) {
                    Some(w) => w,
                    None => {
                        if matches!(self.bx(c).kind, Kind::Replaced(_)) {
                            self.replaced_size(c, cw).0
                        } else if matches!(self.bx(c).kind, Kind::Table) {
                            self.table_auto_width(c, cw)
                        } else {
                            self.intrinsic(c).1
                        }
                    }
                },
            };
            let auto_min = if cst.overflow_hidden { pbh } else { fmin(self.intrinsic(c).0, base.max(self.intrinsic(c).0)) };
            let min = self.border_box_size(&cst, &cst.min_width, Some(cw), pbh).map(|m| if m > pbh { m } else { auto_min.max(m) }).unwrap_or(auto_min);
            let min = if cst.min_width.resolve_opt(None) == Some(0.0) && !cst.width.is_auto() { pbh } else { min };
            let max = self.border_box_size(&cst, &cst.max_width, Some(cw), pbh).unwrap_or(f32::MAX);
            its.push(It {
                b: c,
                base,
                min: fmin(min, max),
                max,
                ml: cst.margin[3].resolve(cw),
                mr: cst.margin[1].resolve(cw),
                ml_auto: cst.margin[3].is_auto(),
                mr_auto: cst.margin[1].is_auto(),
                grow: cst.flex_grow,
                shrink: cst.flex_shrink,
                size: 0.0,
            });
        }
        // line breaking
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut s = 0;
        let mut used = 0.0;
        for i in 0..its.len() {
            let hyp = its[i].base.clamp(its[i].min, its[i].max) + its[i].ml + its[i].mr;
            let add = if i > s { gap } else { 0.0 };
            if st.flex_wrap && i > s && used + add + hyp > cw + 0.01 {
                lines.push((s, i));
                s = i;
                used = hyp;
            } else {
                used += add + hyp;
            }
        }
        if s < its.len() || its.is_empty() {
            lines.push((s, its.len()));
        }
        let mut y = cy;
        let mut first_bl = None;
        let mut last_bl = None;
        let row_gap = st.row_gap;
        let single_line = lines.len() == 1;
        for (li, &(a, z)) in lines.iter().enumerate() {
            if li > 0 {
                y += row_gap;
            }
            // resolve flexible lengths (CSS Flexbox §9.7, simplified single pass + clamping)
            let n = z - a;
            let gaps = if n > 0 { gap * (n - 1) as f32 } else { 0.0 };
            for it in &mut its[a..z] {
                it.size = it.base.clamp(it.min, it.max);
            }
            for _round in 0..3 {
                let sum: f32 = its[a..z].iter().map(|i| i.size + i.ml + i.mr).sum();
                let free = cw - sum - gaps;
                if free > 0.01 {
                    let tg: f32 = its[a..z].iter().filter(|i| i.size < i.max).map(|i| i.grow).sum();
                    if tg <= 0.0 {
                        break;
                    }
                    let share = if tg < 1.0 { free * tg } else { free };
                    for it in &mut its[a..z] {
                        if it.size < it.max && it.grow > 0.0 {
                            it.size = fmin(it.max, it.size + share * it.grow / tg);
                        }
                    }
                } else if free < -0.01 {
                    let ts: f32 = its[a..z].iter().filter(|i| i.size > i.min).map(|i| i.shrink * i.base).sum();
                    if ts <= 0.0 {
                        break;
                    }
                    for it in &mut its[a..z] {
                        if it.size > it.min && it.shrink > 0.0 {
                            it.size = fmax(it.min, it.size + free * it.shrink * it.base / ts);
                        }
                    }
                } else {
                    break;
                }
            }
            let sum: f32 = its[a..z].iter().map(|i| i.size + i.ml + i.mr).sum();
            let free = fmax(0.0, cw - sum - gaps);
            // auto margins absorb free space first
            let n_auto: usize = its[a..z].iter().map(|i| i.ml_auto as usize + i.mr_auto as usize).sum();
            let (mut start, mut between) = (0.0, 0.0);
            let mut auto_share = 0.0;
            if n_auto > 0 {
                auto_share = free / n_auto as f32;
            } else {
                let justify = if st.flex_reverse { flip_justify(st.justify_content) } else { st.justify_content };
                match justify {
                    Justify::End => start = free,
                    Justify::Center => start = free / 2.0,
                    Justify::SpaceBetween => between = if n > 1 { free / (n - 1) as f32 } else { 0.0 },
                    Justify::SpaceAround => {
                        between = free / n.max(1) as f32;
                        start = between / 2.0;
                    }
                    Justify::SpaceEvenly => {
                        between = free / (n + 1) as f32;
                        start = between;
                    }
                    Justify::Start => {}
                }
            }
            // lay out items
            let mut x = cx + start;
            let mut placed: Vec<(usize, f32, f32, f32, usize, usize, Option<f32>)> = Vec::new(); // (item idx, x, w, h, dl start, end, baseline)
            let mut line_h: f32 = 0.0;
            for k in a..z {
                let it = &its[k];
                let ml = if it.ml_auto { auto_share } else { it.ml };
                let mr = if it.mr_auto { auto_share } else { it.mr };
                let ix = x + ml;
                let (cb, size) = (it.b, it.size);
                let cst = self.st(cb);
                let mt = cst.margin[0].resolve(cw);
                let mb = cst.margin[2].resolve(cw);
                let start_dl = self.dl.len();
                let res = self.layout_box(cb, ix, y + mt, size, None, false, false);
                let end_dl = self.dl.len();
                line_h = fmax(line_h, res.h + mt + mb);
                placed.push((k, ix, size, res.h, start_dl, end_dl, res.first_bl));
                x = ix + size + mr + gap + between;
            }
            // align-items: baseline — line up first baselines (CSS Flexbox §8.3)
            let mut bl_shift: Vec<f32> = vec![0.0; placed.len()];
            {
                let rel: Vec<Option<f32>> = placed
                    .iter()
                    .map(|&(k, _, _, h, _, _, bl)| {
                        let cst = self.st(its[k].b);
                        if cst.align_self.unwrap_or(st.align_items) != AlignItems::Baseline {
                            return None;
                        }
                        let mt = cst.margin[0].resolve(cw);
                        Some(mt + bl.map(|b| b - (y + mt)).unwrap_or(h))
                    })
                    .collect();
                let max_rel = rel.iter().flatten().fold(f32::MIN, |a, &b| fmax(a, b));
                for (i, r) in rel.iter().enumerate() {
                    if let Some(r) = r {
                        let d = max_rel - r;
                        bl_shift[i] = d;
                        let (k, _, _, h, s0, e0, _) = placed[i];
                        let cst = self.st(its[k].b);
                        line_h = fmax(line_h, d + h + cst.margin[0].resolve(cw) + cst.margin[2].resolve(cw));
                        self.translate_range(s0, e0, 0.0, d);
                    }
                }
            }
            if single_line {
                if let Some(h) = spec_h {
                    line_h = fmax(line_h, h);
                }
            }
            // cross-axis alignment
            let mut redo: Vec<(usize, f32, f32, f32, usize)> = Vec::new();
            for &(k, ix, w, h, s0, e0, bl) in &placed {
                let cb = its[k].b;
                let cst = self.st(cb);
                let mt = cst.margin[0].resolve(cw);
                let mb = cst.margin[2].resolve(cw);
                let align = cst.align_self.unwrap_or(st.align_items);
                let free_c = line_h - h - mt - mb;
                match align {
                    AlignItems::Stretch if cst.height.is_auto() && free_c > 0.5 && !cst.margin[0].is_auto() => {
                        redo.push((k, ix, w, line_h - mt - mb, s0));
                    }
                    AlignItems::Center => self.translate_range(s0, e0, 0.0, free_c / 2.0),
                    AlignItems::End => self.translate_range(s0, e0, 0.0, free_c),
                    _ => {
                        if cst.margin[0].is_auto() {
                            self.translate_range(s0, e0, 0.0, if cst.margin[2].is_auto() { free_c / 2.0 } else { free_c });
                        }
                    }
                }
                if first_bl.is_none() {
                    first_bl = bl;
                }
                if bl.is_some() {
                    last_bl = bl;
                }
            }
            // stretch: re-layout with a definite height (process in reverse to keep ranges valid)
            for &(k, ix, w, h, s0) in redo.iter().rev() {
                let cb = its[k].b;
                let cst = self.st(cb);
                let mt = cst.margin[0].resolve(cw);
                // find the item's range end
                let pos = placed.iter().position(|p| p.0 == k).unwrap();
                let e0 = placed[pos].5;
                let tail: Vec<Cmd> = self.dl.drain(e0..).collect();
                self.dl.truncate(s0);
                let _ = self.layout_box(cb, ix, y + mt, w, Some(h), true, false);
                let new_end = self.dl.len();
                let delta = new_end as isize - e0 as isize;
                self.dl.extend(tail);
                for p in placed.iter_mut().skip(pos + 1) {
                    p.4 = (p.4 as isize + delta) as usize;
                    p.5 = (p.5 as isize + delta) as usize;
                }
            }
            y += line_h;
        }
        (y - cy, first_bl, last_bl)
    }

    /// Column flex containers (CSS Flexbox §9): items are measured at their
    /// content height, flexible lengths are resolved against a definite
    /// container height, then items are laid out again at their final size.
    fn layout_flex_column(&mut self, b: usize, items: &[usize], cx: f32, cy: f32, cw: f32, spec_h: Option<f32>) -> (f32, Option<f32>, Option<f32>) {
        let st = self.st(b);
        let gap = st.row_gap;
        struct It {
            c: usize,
            x: f32,
            w: f32,
            mt: f32,
            mb: f32,
            natural: f32,
            base: f32,
            size: f32,
            grow: f32,
            shrink: f32,
            min: f32,
        }
        // pass 1: cross size, position and natural (content) height
        let mut its: Vec<It> = Vec::new();
        for &c in items {
            let cst = self.st(c);
            let mt = cst.margin[0].resolve(cw);
            let mb = cst.margin[2].resolve(cw);
            let align = cst.align_self.unwrap_or(st.align_items);
            let (ml, w, _) = if align == AlignItems::Stretch || !cst.width.is_auto() {
                self.block_width(c, cw, cw)
            } else {
                let ml = cst.margin[3].resolve(cw);
                let mr = cst.margin[1].resolve(cw);
                (ml, self.shrink_to_fit(c, cw, fmax(0.0, cw - ml - mr)), mr)
            };
            let x = match align {
                AlignItems::Center => cx + fmax(0.0, (cw - w) / 2.0),
                AlignItems::End => cx + cw - w - cst.margin[1].resolve(cw),
                _ => cx + ml,
            };
            // measure without keeping any output
            let mark = self.dl.len();
            let abs_marks: Vec<usize> = self.abs.iter().map(|f| f.len()).collect();
            let natural = self.layout_box(c, x, cy, w, None, false, false).h;
            self.dl.truncate(mark);
            for (f, m) in self.abs.iter_mut().zip(abs_marks) {
                f.truncate(m);
            }
            let (_, _, pt, pbb) = self.pb(&cst, cw);
            let base = match cst.flex_basis.resolve_opt(spec_h) {
                Some(v) => if cst.border_box { fmax(v, pt + pbb) } else { v + pt + pbb },
                None => natural,
            };
            let min = if cst.overflow_hidden { pt + pbb } else { natural.min(base.max(pt + pbb)) };
            its.push(It { c, x, w, mt, mb, natural, base, size: base, grow: cst.flex_grow, shrink: cst.flex_shrink, min });
        }
        let n = its.len();
        let gaps = if n > 0 { gap * (n - 1) as f32 } else { 0.0 };
        let mut free = 0.0;
        if let Some(h) = spec_h {
            let sum: f32 = its.iter().map(|i| i.base + i.mt + i.mb).sum();
            free = h - sum - gaps;
            if free > 0.01 {
                let tg: f32 = its.iter().map(|i| i.grow).sum();
                if tg > 0.0 {
                    let share = if tg < 1.0 { free * tg } else { free };
                    for it in &mut its {
                        it.size = it.base + share * it.grow / tg;
                    }
                    free -= share;
                }
            } else if free < -0.01 {
                let ts: f32 = its.iter().map(|i| i.shrink * i.base).sum();
                if ts > 0.0 {
                    for it in &mut its {
                        it.size = fmax(it.min, it.base + free * it.shrink * it.base / ts);
                    }
                }
                free = 0.0;
            }
        }
        // auto margins in the main axis take free space first (§8.1)
        let mut free = fmax(0.0, free);
        let mut auto_m: Vec<(f32, f32)> = vec![(0.0, 0.0); its.len()];
        let n_auto: usize = items.iter().map(|&c| { let cs = self.st(c); cs.margin[0].is_auto() as usize + cs.margin[2].is_auto() as usize }).sum();
        if n_auto > 0 && free > 0.0 {
            let share = free / n_auto as f32;
            for (i, &c) in items.iter().enumerate() {
                let cs = self.st(c);
                auto_m[i] = (if cs.margin[0].is_auto() { share } else { 0.0 }, if cs.margin[2].is_auto() { share } else { 0.0 });
            }
            free = 0.0;
        }
        let justify = if st.flex_reverse { flip_justify(st.justify_content) } else { st.justify_content };
        let (start, between) = match justify {
            Justify::End => (free, 0.0),
            Justify::Center => (free / 2.0, 0.0),
            Justify::SpaceBetween if n > 1 => (0.0, free / (n - 1) as f32),
            Justify::SpaceAround if n > 0 => (free / n as f32 / 2.0, free / n as f32),
            Justify::SpaceEvenly => (free / (n + 1) as f32, free / (n + 1) as f32),
            _ => (0.0, 0.0),
        };
        // pass 2: final layout
        let mut y = cy + start;
        let mut first_bl = None;
        let mut last_bl = None;
        for (i, it) in its.iter().enumerate() {
            if i > 0 {
                y += gap + between;
            }
            let forced = if (it.size - it.natural).abs() > 0.5 { Some(it.size) } else { None };
            y += auto_m[i].0;
            let res = self.layout_box(it.c, it.x, y + it.mt, it.w, forced, forced.is_some(), false);
            y += auto_m[i].1;
            if first_bl.is_none() {
                first_bl = res.first_bl;
            }
            if res.last_bl.is_some() {
                last_bl = res.last_bl;
            }
            y += it.mt + res.h + it.mb;
        }
        (y - cy, first_bl, last_bl)
    }
}

fn flip_justify(j: Justify) -> Justify {
    match j {
        Justify::Start => Justify::End,
        Justify::End => Justify::Start,
        other => other,
    }
}

fn segs_brk(segs: &[Seg], i: usize) -> bool {
    // was there a break opportunity right before segs[i]?
    let mut j = i;
    while j > 0 {
        j -= 1;
        match &segs[j] {
            Seg::Word { brk, space, style, .. } => return (*brk || *space) && style.white_space.wraps(),
            Seg::Atomic(_) | Seg::Break => return true,
            _ => {}
        }
    }
    false
}

// ------------------------------------------------------------------ CSS Grid

#[derive(Clone, Copy, Debug)]
struct Placement {
    c0: usize,
    c1: usize,
    r0: usize,
    r1: usize,
}

impl<'a> Layout<'a> {
    /// Expand the column (or row) template into concrete tracks for `avail` px.
    fn expand_tracks(&self, defs: &[TrackDef], avail: Option<f32>, gap: f32) -> (Vec<TrackSize>, Option<(usize, usize, bool)>) {
        let mut out = Vec::new();
        let mut auto_rep = None;
        for d in defs {
            match d {
                TrackDef::Track(t) => out.push(t.clone()),
                TrackDef::AutoRepeat { fit, tracks } => {
                    // fixed size of one repetition (CSS Grid §7.2.3.2)
                    let fixed = |t: &TrackSize| -> Option<f32> {
                        match t {
                            TrackSize::Len(l) => l.resolve_opt(avail),
                            TrackSize::MinMax(a, b) => match (&**a, &**b) {
                                (_, TrackSize::Len(l)) => l.resolve_opt(avail),
                                (TrackSize::Len(l), _) => l.resolve_opt(avail),
                                _ => None,
                            },
                            TrackSize::FitContent(l) => l.resolve_opt(avail),
                            _ => None,
                        }
                    };
                    let rep: f32 = tracks.iter().map(|t| fixed(t).unwrap_or(0.0)).sum::<f32>() + gap * (tracks.len() as f32 - 1.0);
                    let others: f32 = out.iter().map(|t| fixed(t).unwrap_or(0.0) + gap).sum();
                    let n = match avail {
                        Some(a) if rep > 0.0 => {
                            let q = (a - others + gap) / (rep + gap);
                            (if q < 1.0 { 1 } else { q as i64 }) as usize // q >= 1 here, so truncation is floor
                        }
                        _ => 1,
                    };
                    let n = n.min(500);
                    auto_rep = Some((out.len(), n * tracks.len(), *fit));
                    for _ in 0..n {
                        out.extend(tracks.iter().cloned());
                    }
                }
            }
        }
        (out, auto_rep)
    }

    /// Place grid items (CSS Grid §8.5, row-major "sparse" auto-placement).
    fn grid_place(&self, b: usize, items: &[usize], ncols_explicit: usize) -> (Vec<Placement>, usize, usize) {
        let st = self.st(b);
        let areas = &st.grid_areas;
        let area_cols = areas.iter().map(|r| r.len()).max().unwrap_or(0);
        let mut ncols = ncols_explicit.max(area_cols).max(1);
        let find_area = |name: &str| -> Option<Placement> {
            let mut p: Option<Placement> = None;
            for (r, row) in areas.iter().enumerate() {
                for (c, cell) in row.iter().enumerate() {
                    if cell == name {
                        p = Some(match p {
                            None => Placement { c0: c, c1: c + 1, r0: r, r1: r + 1 },
                            Some(q) => Placement { c0: q.c0.min(c), c1: q.c1.max(c + 1), r0: q.r0.min(r), r1: q.r1.max(r + 1) },
                        });
                    }
                }
            }
            p
        };
        let line_name = |n: &str, start: bool, col: bool| -> Option<usize> {
            let (base, is_start) = if let Some(x) = n.strip_suffix("-start") { (x, true) } else if let Some(x) = n.strip_suffix("-end") { (x, false) } else { (n, start) };
            let a = find_area(base)?;
            Some(match (col, is_start) {
                (true, true) => a.c0,
                (true, false) => a.c1,
                (false, true) => a.r0,
                (false, false) => a.r1,
            })
        };
        // resolve one axis: returns (start, end) if definite, or a span
        let resolve = |l: &(GridLine, GridLine), col: bool, n_lines: usize| -> (Option<usize>, usize) {
            let pos = |g: &GridLine, start: bool| -> Option<usize> {
                match g {
                    GridLine::Line(k) if *k > 0 => Some((*k - 1) as usize),
                    GridLine::Line(k) => Some(((n_lines as i32) + 1 + *k).max(0) as usize),
                    GridLine::Name(n) => line_name(n, start, col),
                    _ => None,
                }
            };
            let span_of = |g: &GridLine| if let GridLine::Span(k) = g { Some(*k as usize) } else { None };
            match (pos(&l.0, true), pos(&l.1, false)) {
                (Some(a), Some(z)) => {
                    let (a, z) = if z > a { (a, z) } else if z < a { (z, a) } else { (a, a + 1) };
                    (Some(a), z - a)
                }
                (Some(a), None) => (Some(a), span_of(&l.1).unwrap_or(1)),
                (None, Some(z)) => {
                    let sp = span_of(&l.0).unwrap_or(1);
                    (Some(z.saturating_sub(sp)), sp.min(z.max(1)))
                }
                (None, None) => (None, span_of(&l.0).or(span_of(&l.1)).unwrap_or(1)),
            }
        };
        let mut occ: Vec<Vec<bool>> = Vec::new();
        let mut places = Vec::with_capacity(items.len());
        let (mut cur_r, mut cur_c) = (0usize, 0usize);
        let ensure = |occ: &mut Vec<Vec<bool>>, r: usize, ncols: usize| {
            while occ.len() <= r {
                occ.push(Vec::new());
            }
            for row in occ.iter_mut() {
                if row.len() < ncols {
                    row.resize(ncols, false);
                }
            }
        };
        let free = |occ: &Vec<Vec<bool>>, r0: usize, r1: usize, c0: usize, c1: usize| -> bool {
            (r0..r1).all(|r| (c0..c1).all(|c| !occ.get(r).and_then(|row| row.get(c)).copied().unwrap_or(false)))
        };
        for &it in items {
            let ist = self.st(it);
            let (mut col, mut row) = (ist.grid_col.clone(), ist.grid_row.clone());
            if let Some(a) = ist.grid_area.as_ref() {
                if find_area(a).is_some() {
                    col = (GridLine::Name(alloc::format!("{}-start", a)), GridLine::Name(alloc::format!("{}-end", a)));
                    row = col.clone();
                }
            }
            let (cs, cspan) = resolve(&col, true, ncols);
            let (rs, rspan) = resolve(&row, false, areas.len().max(st.grid_rows.len()));
            let cspan = cspan.max(1).min(1000);
            let rspan = rspan.max(1).min(1000);
            if let Some(c) = cs {
                if c + cspan > ncols {
                    ncols = c + cspan;
                }
            } else if cspan > ncols {
                ncols = cspan;
            }
            let p = match (rs, cs) {
                (Some(r), Some(c)) => Placement { c0: c, c1: c + cspan, r0: r, r1: r + rspan },
                (Some(r), None) => {
                    let mut c = 0;
                    loop {
                        ensure(&mut occ, r + rspan, ncols.max(c + cspan));
                        if c + cspan > ncols {
                            break Placement { c0: 0, c1: cspan, r0: r, r1: r + rspan };
                        }
                        if free(&occ, r, r + rspan, c, c + cspan) {
                            break Placement { c0: c, c1: c + cspan, r0: r, r1: r + rspan };
                        }
                        c += 1;
                    }
                }
                (None, Some(c)) => {
                    let mut r = if c < cur_c { cur_r + 1 } else { cur_r };
                    loop {
                        ensure(&mut occ, r + rspan, ncols);
                        if free(&occ, r, r + rspan, c, c + cspan) {
                            break;
                        }
                        r += 1;
                    }
                    cur_r = r;
                    cur_c = c + cspan;
                    Placement { c0: c, c1: c + cspan, r0: r, r1: r + rspan }
                }
                (None, None) => {
                    let (mut r, mut c) = (cur_r, cur_c);
                    loop {
                        if c + cspan > ncols {
                            r += 1;
                            c = 0;
                            continue;
                        }
                        ensure(&mut occ, r + rspan, ncols);
                        if free(&occ, r, r + rspan, c, c + cspan) {
                            break;
                        }
                        c += 1;
                    }
                    cur_r = r;
                    cur_c = c + cspan;
                    Placement { c0: c, c1: c + cspan, r0: r, r1: r + rspan }
                }
            };
            ensure(&mut occ, p.r1, ncols.max(p.c1));
            for r in p.r0..p.r1 {
                for c in p.c0..p.c1 {
                    occ[r][c] = true;
                }
            }
            places.push(p);
        }
        let nrows = places.iter().map(|p| p.r1).max().unwrap_or(0).max(areas.len());
        let ncols = places.iter().map(|p| p.c1).max().unwrap_or(0).max(ncols);
        (places, ncols, nrows)
    }

    /// Track sizing (CSS Grid §11, simplified): base sizes from fixed sizes
    /// and min-content contributions, growth up to max-content limits, then
    /// flexible (fr) tracks share the remaining space; auto tracks stretch.
    fn size_tracks(&mut self, tracks: &[TrackSize], contrib: &[(usize, usize, f32, f32)], avail: Option<f32>, gap: f32, stretch: bool) -> Vec<f32> {
        let n = tracks.len();
        let inf = f32::INFINITY;
        let mut base = vec![0.0f32; n];
        let mut limit = vec![0.0f32; n];
        let mut flex = vec![0.0f32; n];
        // per-track min/max contributions from single-span items
        let mut cmin = vec![0.0f32; n];
        let mut cmax = vec![0.0f32; n];
        for &(a, z, mn, mx) in contrib {
            if z == a + 1 && a < n {
                cmin[a] = fmax(cmin[a], mn);
                cmax[a] = fmax(cmax[a], mx);
            }
        }
        let resolve = |l: &LP| l.resolve_opt(avail);
        for i in 0..n {
            let (lo, hi): (&TrackSize, &TrackSize) = match &tracks[i] {
                TrackSize::MinMax(a, b) => (&**a, &**b),
                t => (t, t),
            };
            base[i] = match lo {
                TrackSize::Len(l) => resolve(l).unwrap_or(0.0),
                TrackSize::MaxContent => cmax[i],
                TrackSize::Fr(_) | TrackSize::Auto | TrackSize::MinContent | TrackSize::FitContent(_) | TrackSize::MinMax(..) => cmin[i],
            };
            limit[i] = match hi {
                TrackSize::Len(l) => resolve(l).unwrap_or(cmax[i]),
                TrackSize::Fr(f) => {
                    flex[i] = *f;
                    inf
                }
                TrackSize::MinContent => cmin[i],
                TrackSize::FitContent(l) => fmin(cmax[i], resolve(l).unwrap_or(inf)),
                _ => cmax[i],
            };
            if matches!(lo, TrackSize::Fr(_)) {
                // a bare <flex> track has an automatic minimum
                base[i] = cmin[i];
            }
            if limit[i] < base[i] {
                limit[i] = base[i];
            }
        }
        // items spanning several tracks: spread what doesn't fit over the
        // spanned intrinsic (non-fixed) tracks
        for &(a, z, mn, mx) in contrib {
            if z <= a + 1 || z > n {
                continue;
            }
            let span_gap = gap * (z - a - 1) as f32;
            let grow: Vec<usize> = (a..z).filter(|&i| !matches!(tracks[i], TrackSize::Len(_))).collect();
            if grow.is_empty() {
                continue;
            }
            let have: f32 = base[a..z].iter().sum::<f32>() + span_gap;
            if mn > have {
                let add = (mn - have) / grow.len() as f32;
                for &i in &grow {
                    base[i] += add;
                    if limit[i] < base[i] {
                        limit[i] = base[i];
                    }
                }
            }
            let have_l: f32 = (a..z).map(|i| if limit[i].is_finite() { limit[i] } else { base[i] }).sum::<f32>() + span_gap;
            if mx > have_l {
                let add = (mx - have_l) / grow.len() as f32;
                for &i in &grow {
                    if limit[i].is_finite() {
                        limit[i] += add;
                    }
                }
            }
        }
        let gaps = gap * (n.saturating_sub(1)) as f32;
        let avail = match avail {
            Some(a) => a,
            None => {
                // indefinite: every track at its limit (fr at max-content)
                return (0..n).map(|i| if limit[i].is_finite() { limit[i] } else { fmax(base[i], cmax[i]) }).collect();
            }
        };
        let mut size = base.clone();
        // maximise non-flexible tracks towards their limits
        let mut free = avail - gaps - size.iter().sum::<f32>();
        for _ in 0..8 {
            if free <= 0.01 {
                break;
            }
            let growable: Vec<usize> = (0..n).filter(|&i| flex[i] == 0.0 && size[i] < limit[i]).collect();
            if growable.is_empty() {
                break;
            }
            let share = free / growable.len() as f32;
            for i in growable {
                let add = fmin(share, limit[i] - size[i]);
                size[i] += add;
                free -= add;
            }
        }
        // flexible tracks: find the size of one fr (§11.7.1)
        let total_flex: f32 = flex.iter().sum();
        if total_flex > 0.0 {
            let mut frozen = vec![false; n];
            for _ in 0..n + 1 {
                let fixed: f32 = (0..n).filter(|&i| flex[i] == 0.0 || frozen[i]).map(|i| size[i]).sum();
                let fsum: f32 = (0..n).filter(|&i| flex[i] > 0.0 && !frozen[i]).map(|i| flex[i]).sum();
                if fsum <= 0.0 {
                    break;
                }
                let leftover = fmax(0.0, avail - gaps - fixed);
                let unit = leftover / fmax(fsum, 1.0).max(fsum);
                let mut changed = false;
                for i in 0..n {
                    if flex[i] > 0.0 && !frozen[i] && base[i] > unit * flex[i] {
                        frozen[i] = true;
                        size[i] = base[i];
                        changed = true;
                    }
                }
                if !changed {
                    for i in 0..n {
                        if flex[i] > 0.0 && !frozen[i] {
                            size[i] = unit * flex[i];
                        }
                    }
                    break;
                }
            }
        } else if stretch {
            // justify-content: normal stretches auto tracks (§11.8)
            let free = avail - gaps - size.iter().sum::<f32>();
            let autos: Vec<usize> = (0..n)
                .filter(|&i| match &tracks[i] {
                    TrackSize::Auto => true,
                    TrackSize::MinMax(_, b) => matches!(**b, TrackSize::Auto),
                    _ => false,
                })
                .collect();
            if free > 0.0 && !autos.is_empty() {
                let add = free / autos.len() as f32;
                for i in autos {
                    size[i] += add;
                }
            }
        }
        size
    }

    fn grid_items(&mut self, b: usize, cx: f32, cy: f32) -> Vec<usize> {
        let mut items = Vec::new();
        for c in self.bx(b).children.clone() {
            let cst = self.st(c);
            if cst.is_out_of_flow() {
                let target = if cst.position == Position::Fixed { 0 } else { self.abs.len() - 1 };
                self.abs[target].push(AbsPending { b: c, sx: cx, sy: cy });
            } else {
                items.push(c);
            }
        }
        items.sort_by_key(|&c| self.st(c).order);
        items
    }

    fn grid_intrinsic(&mut self, b: usize) -> (f32, f32) {
        let st = self.st(b);
        let items: Vec<usize> = self.bx(b).children.iter().copied().filter(|&c| !self.st(c).is_out_of_flow()).collect();
        let (cols, _) = self.expand_tracks(&st.grid_cols, None, st.column_gap);
        let (places, ncols, _) = self.grid_place(b, &items, cols.len());
        let mut tracks = cols;
        while tracks.len() < ncols {
            tracks.push(st.grid_auto_cols.clone().unwrap_or(TrackSize::Auto));
        }
        let contrib: Vec<(usize, usize, f32, f32)> = items.iter().zip(&places).map(|(&c, p)| {
            let (mn, mx) = self.intrinsic_margin(c);
            (p.c0, p.c1, mn, mx)
        }).collect();
        let gaps = st.column_gap * (ncols.saturating_sub(1)) as f32;
        // min-content: every track at its base; max-content: at its limit
        let mins = self.size_tracks(&tracks, &contrib.iter().map(|&(a, z, mn, _)| (a, z, mn, mn)).collect::<Vec<_>>(), None, st.column_gap, false);
        let maxs = self.size_tracks(&tracks, &contrib, None, st.column_gap, false);
        (mins.iter().sum::<f32>() + gaps, maxs.iter().sum::<f32>() + gaps)
    }

    fn layout_grid(&mut self, b: usize, cx: f32, cy: f32, cw: f32, spec_h: Option<f32>) -> (f32, Option<f32>, Option<f32>) {
        let st = self.st(b);
        let (cgap, rgap) = (st.column_gap, st.row_gap);
        let items = self.grid_items(b, cx, cy);
        let (mut cols, auto_rep) = self.expand_tracks(&st.grid_cols, Some(cw), cgap);
        let explicit_rows = self.expand_tracks(&st.grid_rows, spec_h, rgap).0;
        let (places, ncols, nrows) = self.grid_place(b, &items, cols.len());
        while cols.len() < ncols {
            cols.push(st.grid_auto_cols.clone().unwrap_or(TrackSize::Auto));
        }
        // auto-fit: collapse empty repeated tracks
        let mut collapsed = vec![false; cols.len()];
        if let Some((start, count, true)) = auto_rep {
            for i in start..(start + count).min(cols.len()) {
                if !places.iter().any(|p| p.c0 <= i && i < p.c1) {
                    collapsed[i] = true;
                }
            }
        }
        let contrib: Vec<(usize, usize, f32, f32)> = items.iter().zip(&places).map(|(&c, p)| {
            let (mn, mx) = self.intrinsic_margin(c);
            (p.c0, p.c1, mn, mx)
        }).collect();
        let live: Vec<usize> = (0..cols.len()).filter(|&i| !collapsed[i]).collect();
        let live_tracks: Vec<TrackSize> = live.iter().map(|&i| cols[i].clone()).collect();
        let remap = |i: usize| live.iter().position(|&x| x >= i).unwrap_or(live.len());
        let live_contrib: Vec<(usize, usize, f32, f32)> = contrib.iter().map(|&(a, z, mn, mx)| (remap(a), remap(z).max(remap(a) + 1), mn, mx)).collect();
        let jc = st.justify_content;
        let stretch = matches!(jc, Justify::Start) && !st.justify_content_explicit;
        let live_sizes = self.size_tracks(&live_tracks, &live_contrib, Some(cw), cgap, stretch);
        let mut col_w = vec![0.0f32; cols.len()];
        for (k, &i) in live.iter().enumerate() {
            col_w[i] = live_sizes[k];
        }
        // justify-content for leftover space
        let used: f32 = live_sizes.iter().sum::<f32>() + cgap * (live.len().saturating_sub(1)) as f32;
        let free = fmax(0.0, cw - used);
        let nl = live.len().max(1) as f32;
        let (mut x, between) = match jc {
            Justify::End => (free, 0.0),
            Justify::Center => (free / 2.0, 0.0),
            Justify::SpaceBetween if nl > 1.0 => (0.0, free / (nl - 1.0)),
            Justify::SpaceAround => (free / nl / 2.0, free / nl),
            Justify::SpaceEvenly => (free / (nl + 1.0), free / (nl + 1.0)),
            _ => (0.0, 0.0),
        };
        let mut col_x = vec![0.0f32; cols.len() + 1];
        let mut first = true;
        for i in 0..cols.len() {
            if !collapsed[i] && !first {
                x += cgap + between;
            }
            col_x[i] = cx + x;
            if !collapsed[i] {
                x += col_w[i];
                first = false;
            }
        }
        col_x[cols.len()] = cx + x;
        let area_x = |p: &Placement| col_x[p.c0];
        let area_w = |p: &Placement| fmax(0.0, col_x[p.c1.min(cols.len())] - col_x[p.c0] - if p.c1 >= cols.len() { 0.0 } else { cgap });
        // pass 1: item widths and natural heights
        struct GI {
            c: usize,
            x: f32,
            w: f32,
            mt: f32,
            mb: f32,
            h: f32,
            stretch_h: bool,
            align: AlignItems,
        }
        let mut gis: Vec<GI> = Vec::new();
        for (k, &c) in items.iter().enumerate() {
            let p = places[k];
            let aw = area_w(&p);
            let cst = self.st(c);
            let justify = cst.justify_self.unwrap_or(st.justify_items);
            let (ml, w, mr) = if justify == AlignItems::Stretch || !cst.width.is_auto() || matches!(self.bx(c).kind, Kind::Table) {
                self.block_width(c, aw, aw)
            } else {
                let ml = cst.margin[3].resolve(aw);
                let mr = cst.margin[1].resolve(aw);
                (ml, self.shrink_to_fit(c, aw, fmax(0.0, aw - ml - mr)), mr)
            };
            let x = area_x(&p)
                + match justify {
                    AlignItems::Center => fmax(0.0, (aw - w - ml - mr) / 2.0) + ml,
                    AlignItems::End => fmax(0.0, aw - w - mr),
                    _ => ml,
                };
            let mt = cst.margin[0].resolve(aw);
            let mb = cst.margin[2].resolve(aw);
            let mark = self.dl.len();
            let abs_marks: Vec<usize> = self.abs.iter().map(|f| f.len()).collect();
            let h = self.layout_box(c, x, cy, w, None, false, false).h;
            self.dl.truncate(mark);
            for (f, m) in self.abs.iter_mut().zip(abs_marks) {
                f.truncate(m);
            }
            let align = cst.align_self.unwrap_or(st.align_items);
            let stretch_h = align == AlignItems::Stretch && cst.height.is_auto() && !cst.margin[0].is_auto() && !cst.margin[2].is_auto();
            gis.push(GI { c, x, w, mt, mb, h, stretch_h, align });
        }
        // row sizing
        let mut rows: Vec<TrackSize> = explicit_rows;
        while rows.len() < nrows {
            rows.push(st.grid_auto_rows.clone().unwrap_or(TrackSize::Auto));
        }
        let rcontrib: Vec<(usize, usize, f32, f32)> = gis.iter().zip(&places).map(|(g, p)| {
            let h = g.h + g.mt + g.mb;
            (p.r0, p.r1, h, h)
        }).collect();
        let row_avail = spec_h.filter(|_| rows.iter().any(|t| matches!(t, TrackSize::Fr(_)) || matches!(t, TrackSize::MinMax(_, b) if matches!(**b, TrackSize::Fr(_)))));
        let row_h = if rows.is_empty() { Vec::new() } else { self.size_tracks(&rows, &rcontrib, row_avail, rgap, false) };
        let mut row_y = vec![cy; rows.len() + 1];
        let mut y = cy;
        for i in 0..rows.len() {
            row_y[i] = y;
            y += row_h[i] + if i + 1 < rows.len() { rgap } else { 0.0 };
        }
        row_y[rows.len()] = y;
        let total_h = y - cy;
        // pass 2: final layout in the grid areas
        let mut first_bl = None;
        let mut last_bl = None;
        for (k, g) in gis.iter().enumerate() {
            let p = places[k];
            let ay = row_y[p.r0.min(rows.len())];
            let ah = fmax(0.0, row_y[p.r1.min(rows.len())] - ay - if p.r1 < rows.len() { rgap } else { 0.0 });
            let free_c = fmax(0.0, ah - g.h - g.mt - g.mb);
            let (dy, forced) = match g.align {
                AlignItems::Center => (free_c / 2.0, None),
                AlignItems::End => (free_c, None),
                _ if g.stretch_h && free_c > 0.5 => (0.0, Some(ah - g.mt - g.mb)),
                _ => (0.0, None),
            };
            let res = self.layout_box(g.c, g.x, ay + g.mt + dy, g.w, forced, forced.is_some(), false);
            if first_bl.is_none() {
                first_bl = res.first_bl;
            }
            if res.last_bl.is_some() {
                last_bl = res.last_bl;
            }
        }
        (total_h, first_bl, last_bl)
    }
}
