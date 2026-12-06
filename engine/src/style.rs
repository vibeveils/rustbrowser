//! Style resolution: selector matching, the cascade (CSS Cascade 4 origins &
//! importance, specificity, order), inheritance, custom properties / `var()`,
//! shorthand expansion, presentational hints, and computed values.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::vec;
use alloc::format;
use crate::colors::NAMED_COLORS;
use crate::css::*;
use crate::dom::{Dom, NodeData, NodeId};

// ------------------------------------------------------------------ values

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }
    pub fn css(&self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("rgba({},{},{},{:.3})", self.r, self.g, self.b, self.a as f32 / 255.0)
        }
    }
    pub fn shade(&self, f: f32) -> Color {
        let m = |c: u8| -> u8 { clampf(c as f32 * f, 0.0, 255.0) as u8 };
        Color { r: m(self.r), g: m(self.g), b: m(self.b), a: self.a }
    }
    pub fn with_opacity(&self, o: f32) -> Color {
        Color { a: clampf(self.a as f32 * o, 0.0, 255.0) as u8, ..*self }
    }
}

pub fn clampf(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo { lo } else if v > hi { hi } else { v }
}
pub fn roundf(v: f32) -> f32 {
    let t = v as i64 as f32;
    if v - t >= 0.5 { t + 1.0 } else if v - t <= -0.5 { t - 1.0 } else { t }
}

/// Length-percentage (possibly the result of `calc()`), or `auto`/`none`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LP {
    Auto,
    L { px: f32, pct: f32 },
}

impl LP {
    pub const ZERO: LP = LP::L { px: 0.0, pct: 0.0 };
    pub fn px(v: f32) -> LP {
        LP::L { px: v, pct: 0.0 }
    }
    pub fn is_auto(&self) -> bool {
        matches!(self, LP::Auto)
    }
    pub fn resolve(&self, base: f32) -> f32 {
        match self {
            LP::Auto => 0.0,
            LP::L { px, pct } => px + pct * base / 100.0,
        }
    }
    pub fn resolve_opt(&self, base: Option<f32>) -> Option<f32> {
        match self {
            LP::Auto => None,
            LP::L { px, pct } => {
                if *pct == 0.0 {
                    Some(*px)
                } else {
                    base.map(|b| px + pct * b / 100.0)
                }
            }
        }
    }
    pub fn has_pct(&self) -> bool {
        matches!(self, LP::L { pct, .. } if *pct != 0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Display {
    None,
    Inline,
    Block,
    InlineBlock,
    ListItem,
    Table,
    InlineTable,
    TableRow,
    TableCell,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableCaption,
    TableColumn,
    TableColumnGroup,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Contents,
}

impl Display {
    pub fn is_inline_level(&self) -> bool {
        matches!(self, Display::Inline | Display::InlineBlock | Display::InlineTable | Display::InlineFlex | Display::InlineGrid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextAlign {
    Left,
    Right,
    Center,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WhiteSpace {
    Normal,
    Pre,
    NoWrap,
    PreWrap,
    PreLine,
}

impl WhiteSpace {
    pub fn collapses_spaces(&self) -> bool {
        matches!(self, WhiteSpace::Normal | WhiteSpace::NoWrap | WhiteSpace::PreLine)
    }
    pub fn preserves_newlines(&self) -> bool {
        matches!(self, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine)
    }
    pub fn wraps(&self) -> bool {
        matches!(self, WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
    Sub,
    Super,
    TextTop,
    TextBottom,
    Len(f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BorderStyle {
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
    Inset,
    Outset,
    Groove,
    Ridge,
    Hidden,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    LowerGreek,
    Str(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextTransform {
    None,
    Upper,
    Lower,
    Capitalize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ContentItem {
    Str(String),
    Attr(String),
    OpenQuote,
    CloseQuote,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Justify {
    Start,
    End,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AlignItems {
    Stretch,
    Start,
    End,
    Center,
    Baseline,
}

pub type CustomProps = Rc<BTreeMap<String, Vec<CV>>>;

#[derive(Debug, Clone)]
pub struct Style {
    // inherited
    pub color: Color,
    pub font_size: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub small_caps: bool,
    pub font_family: String,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,
    pub text_indent: LP,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub list_style_type: ListStyle,
    pub list_style_inside: bool,
    pub list_style_image: Option<String>,
    pub visible: bool,
    pub border_collapse: bool,
    pub border_spacing: f32,
    pub custom: CustomProps,
    pub cursor_pointer: bool,
    /// Font ascent/descent as fractions of font-size (measured from the real font).
    pub ascent: f32,
    pub descent: f32,
    /// `color-scheme` includes `dark`
    pub color_scheme_dark: bool,
    /// Decorations propagated from ancestors (underline=1, overline=2, line-through=4) and their colour.
    pub deco_inherited: u8,
    pub deco_color: Color,
    // not inherited
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Float, // Left/Right/None (Both encoded via clear_both)
    pub clear_both: bool,
    pub inset: [LP; 4], // top right bottom left
    pub z_index: i32,
    pub background_color: Color,
    pub background_image: Option<String>,
    pub background_repeat: (bool, bool),
    pub background_pos: (LP, LP),
    pub background_size: Option<(LP, LP)>,
    pub background_cover: u8, // 0 none, 1 cover, 2 contain
    pub text_decoration: u8,
    pub text_decoration_color: Option<Color>,
    pub vertical_align: VAlign,
    pub margin: [LP; 4],
    pub padding: [LP; 4],
    pub border_width: [f32; 4],
    pub border_style: [BorderStyle; 4],
    pub border_color: [Option<Color>; 4],
    pub border_radius: f32,
    pub width: LP,
    pub height: LP,
    pub min_width: LP,
    pub min_height: LP,
    pub max_width: LP, // Auto = none
    pub max_height: LP,
    pub border_box: bool,
    pub overflow_hidden: bool,
    pub opacity: f32,
    pub content: Option<Vec<ContentItem>>,
    pub flex_row: bool,
    pub flex_reverse: bool,
    pub flex_wrap: bool,
    pub justify_content: Justify,
    pub justify_content_explicit: bool,
    pub align_items: AlignItems,
    pub align_self: Option<AlignItems>,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LP,
    pub order: i32,
    pub row_gap: f32,
    pub column_gap: f32,
    pub box_shadow: bool,
    // CSS Grid (container)
    pub grid_cols: Vec<TrackDef>,
    pub grid_rows: Vec<TrackDef>,
    pub grid_auto_rows: Option<TrackSize>,
    pub grid_auto_cols: Option<TrackSize>,
    pub grid_areas: Vec<Vec<String>>,
    pub grid_flow_column: bool,
    pub justify_items: AlignItems,
    // CSS Grid (item)
    pub grid_col: (GridLine, GridLine),
    pub grid_row: (GridLine, GridLine),
    pub grid_area: Option<String>,
    pub justify_self: Option<AlignItems>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackSize {
    Len(LP),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    MinMax(alloc::boxed::Box<TrackSize>, alloc::boxed::Box<TrackSize>),
    FitContent(LP),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackDef {
    Track(TrackSize),
    /// repeat(auto-fill | auto-fit, ...)
    AutoRepeat { fit: bool, tracks: Vec<TrackSize> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum GridLine {
    Auto,
    Line(i32),
    Span(u32),
    Name(String),
}

impl Style {
    pub fn initial() -> Style {
        Style {
            color: Color::BLACK,
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            small_caps: false,
            font_family: "serif".into(),
            line_height: LineHeight::Normal,
            text_align: TextAlign::Left,
            text_transform: TextTransform::None,
            white_space: WhiteSpace::Normal,
            text_indent: LP::ZERO,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            list_style_type: ListStyle::Disc,
            list_style_inside: false,
            list_style_image: None,
            visible: true,
            border_collapse: false,
            border_spacing: 0.0,
            custom: Rc::new(BTreeMap::new()),
            cursor_pointer: false,
            ascent: 0.9,
            descent: 0.25,
            color_scheme_dark: false,
            deco_inherited: 0,
            deco_color: Color::BLACK,
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Float::None,
            clear_both: false,
            inset: [LP::Auto; 4],
            z_index: 0,
            background_color: Color::TRANSPARENT,
            background_image: None,
            background_repeat: (true, true),
            background_pos: (LP::ZERO, LP::ZERO),
            background_size: None,
            background_cover: 0,
            text_decoration: 0,
            text_decoration_color: None,
            vertical_align: VAlign::Baseline,
            margin: [LP::ZERO; 4],
            padding: [LP::ZERO; 4],
            border_width: [3.0; 4],
            border_style: [BorderStyle::None; 4],
            border_color: [None; 4],
            border_radius: 0.0,
            width: LP::Auto,
            height: LP::Auto,
            min_width: LP::ZERO,
            min_height: LP::ZERO,
            max_width: LP::Auto,
            max_height: LP::Auto,
            border_box: false,
            overflow_hidden: false,
            opacity: 1.0,
            content: None,
            flex_row: true,
            flex_reverse: false,
            flex_wrap: false,
            justify_content: Justify::Start,
            justify_content_explicit: false,
            align_items: AlignItems::Stretch,
            align_self: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LP::Auto,
            order: 0,
            row_gap: 0.0,
            column_gap: 0.0,
            box_shadow: false,
            grid_cols: Vec::new(),
            grid_rows: Vec::new(),
            grid_auto_rows: None,
            grid_auto_cols: None,
            grid_areas: Vec::new(),
            grid_flow_column: false,
            justify_items: AlignItems::Stretch,
            grid_col: (GridLine::Auto, GridLine::Auto),
            grid_row: (GridLine::Auto, GridLine::Auto),
            grid_area: None,
            justify_self: None,
        }
    }

    /// Start a child's style: inherited properties come from the parent,
    /// everything else takes its initial value.
    pub fn inherit(parent: &Style) -> Style {
        let mut s = Style::initial();
        s.color = parent.color;
        s.font_size = parent.font_size;
        s.font_weight = parent.font_weight;
        s.italic = parent.italic;
        s.small_caps = parent.small_caps;
        s.font_family = parent.font_family.clone();
        s.line_height = parent.line_height;
        s.text_align = parent.text_align;
        s.text_transform = parent.text_transform;
        s.white_space = parent.white_space;
        s.text_indent = parent.text_indent;
        s.letter_spacing = parent.letter_spacing;
        s.word_spacing = parent.word_spacing;
        s.list_style_type = parent.list_style_type.clone();
        s.list_style_inside = parent.list_style_inside;
        s.list_style_image = parent.list_style_image.clone();
        s.visible = parent.visible;
        s.border_collapse = parent.border_collapse;
        s.border_spacing = parent.border_spacing;
        s.custom = parent.custom.clone();
        s.cursor_pointer = parent.cursor_pointer;
        s.ascent = parent.ascent;
        s.descent = parent.descent;
        s.color_scheme_dark = parent.color_scheme_dark;
        // text-decoration is not inherited but propagates to in-flow descendants.
        s.deco_inherited = parent.deco_inherited | parent.text_decoration;
        s.deco_color = if parent.text_decoration != 0 { parent.text_decoration_color.unwrap_or(parent.color) } else { parent.deco_color };
        s
    }

    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            LineHeight::Normal => self.font_size * (self.ascent + self.descent),
            LineHeight::Number(n) => n * self.font_size,
            LineHeight::Px(p) => p,
        }
    }

    pub fn decorations(&self) -> u8 {
        self.deco_inherited | self.text_decoration
    }

    pub fn font_css(&self) -> String {
        let mut s = String::new();
        if self.italic {
            s.push_str("italic ");
        }
        if self.small_caps {
            s.push_str("small-caps ");
        }
        if self.font_weight != 400 {
            s.push_str(&format!("{} ", self.font_weight));
        }
        s.push_str(&format!("{}px {}", roundf(self.font_size * 100.0) / 100.0, self.font_family));
        s
    }

    pub fn border_color_at(&self, i: usize) -> Color {
        self.border_color[i].unwrap_or(self.color)
    }

    pub fn border_w(&self, i: usize) -> f32 {
        if matches!(self.border_style[i], BorderStyle::None | BorderStyle::Hidden) { 0.0 } else { self.border_width[i] }
    }

    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }
}

/// Context for resolving relative lengths.
#[derive(Clone, Copy)]
pub struct Ctx {
    pub font_size: f32,
    pub root_font_size: f32,
    pub vw: f32,
    pub vh: f32,
}

fn skip_ws(v: &[CV]) -> Vec<&CV> {
    v.iter().filter(|c| !matches!(c, CV::T(Tok::Ws))).collect()
}

/// Split a value at top-level whitespace into "words" (component values).
fn words(v: &[CV]) -> Vec<&CV> {
    skip_ws(v)
}

fn ident(c: &CV) -> Option<String> {
    match c {
        CV::T(Tok::Ident(s)) => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

fn single_ident(v: &[CV]) -> Option<String> {
    let w = words(v);
    if w.len() == 1 { ident(w[0]) } else { None }
}

pub fn length_unit(n: f32, unit: &str, ctx: &Ctx) -> Option<f32> {
    Some(match unit {
        "px" => n,
        "em" => n * ctx.font_size,
        "rem" => n * ctx.root_font_size,
        "ex" | "ch" => n * ctx.font_size * 0.5,
        "cap" | "ic" => n * ctx.font_size,
        "lh" => n * ctx.font_size * 1.2,
        "rlh" => n * ctx.root_font_size * 1.2,
        "pt" => n * 96.0 / 72.0,
        "pc" => n * 16.0,
        "in" => n * 96.0,
        "cm" => n * 96.0 / 2.54,
        "mm" => n * 96.0 / 25.4,
        "q" => n * 96.0 / 101.6,
        "vw" | "svw" | "lvw" | "dvw" => n * ctx.vw / 100.0,
        "vh" | "svh" | "lvh" | "dvh" => n * ctx.vh / 100.0,
        "vmin" => n * if ctx.vw < ctx.vh { ctx.vw } else { ctx.vh } / 100.0,
        "vmax" => n * if ctx.vw > ctx.vh { ctx.vw } else { ctx.vh } / 100.0,
        _ => return None,
    })
}

/// Parse a single <length-percentage> component (incl. calc/min/max/clamp).
pub fn parse_lp(c: &CV, ctx: &Ctx) -> Option<LP> {
    match c {
        CV::T(Tok::Dimension(n, u)) => length_unit(*n, u, ctx).map(LP::px),
        CV::T(Tok::Percentage(p)) => Some(LP::L { px: 0.0, pct: *p }),
        CV::T(Tok::Number(n)) if *n == 0.0 => Some(LP::ZERO),
        CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("auto") => Some(LP::Auto),
        CV::Func(f, args) => match f.as_str() {
            "calc" | "-webkit-calc" | "-moz-calc" => {
                let (px, pct) = calc_sum(&skip_ws(args), ctx)?;
                Some(LP::L { px, pct })
            }
            "min" | "max" | "clamp" => {
                // Evaluate with percentages unresolved: only exact when no %.
                let parts: Vec<LP> = args
                    .split(|a| matches!(a, CV::T(Tok::Comma)))
                    .filter_map(|p| {
                        let w = skip_ws(p);
                        if w.len() == 1 { parse_lp(w[0], ctx) } else { calc_sum(&w, ctx).map(|(px, pct)| LP::L { px, pct }) }
                    })
                    .collect();
                if parts.is_empty() {
                    return None;
                }
                let key = |l: &LP| l.resolve(1000.0);
                let pick = match f.as_str() {
                    "min" => parts.iter().copied().fold(parts[0], |a, b| if key(&b) < key(&a) { b } else { a }),
                    "max" => parts.iter().copied().fold(parts[0], |a, b| if key(&b) > key(&a) { b } else { a }),
                    _ => {
                        if parts.len() != 3 {
                            return None;
                        }
                        let v = key(&parts[1]);
                        if v < key(&parts[0]) { parts[0] } else if v > key(&parts[2]) { parts[2] } else { parts[1] }
                    }
                };
                Some(pick)
            }
            _ => None,
        },
        CV::Block('(', inner) => {
            let (px, pct) = calc_sum(&skip_ws(inner), ctx)?;
            Some(LP::L { px, pct })
        }
        _ => None,
    }
}

/// calc() sum: products separated by + / -  →  (px, pct); plain numbers are
/// returned as px with pct = NaN marker handled by callers via calc_number.
fn calc_sum(t: &[&CV], ctx: &Ctx) -> Option<(f32, f32)> {
    let mut px = 0.0;
    let mut pct = 0.0;
    let mut sign = 1.0;
    let mut i = 0;
    let mut expect_term = true;
    while i < t.len() {
        if !expect_term {
            match t[i] {
                CV::T(Tok::Delim('+')) => sign = 1.0,
                CV::T(Tok::Delim('-')) => sign = -1.0,
                // A signed number directly following (e.g. "10px -5px" tokenises as Dimension(-5))
                CV::T(Tok::Dimension(..)) | CV::T(Tok::Percentage(..)) | CV::T(Tok::Number(..)) => {
                    sign = 1.0;
                    expect_term = true;
                    continue;
                }
                _ => return None,
            }
            i += 1;
            expect_term = true;
            continue;
        }
        // product: term (('*'|'/') term)*
        let (mut tpx, mut tpct, mut is_num) = calc_term(t[i], ctx)?;
        i += 1;
        while i + 1 < t.len() && matches!(t[i], CV::T(Tok::Delim('*')) | CV::T(Tok::Delim('/'))) {
            let div = matches!(t[i], CV::T(Tok::Delim('/')));
            let (opx, opct, onum) = calc_term(t[i + 1], ctx)?;
            if div {
                if !onum || opx == 0.0 {
                    return None;
                }
                tpx /= opx;
                tpct /= opx;
            } else if onum {
                tpx *= opx;
                tpct *= opx;
            } else if is_num {
                let k = tpx;
                tpx = opx * k;
                tpct = opct * k;
                is_num = false;
            } else {
                return None;
            }
            i += 2;
        }
        let _ = is_num;
        px += sign * tpx;
        pct += sign * tpct;
        expect_term = false;
    }
    Some((px, pct))
}

fn calc_term(c: &CV, ctx: &Ctx) -> Option<(f32, f32, bool)> {
    match c {
        CV::T(Tok::Number(n)) => Some((*n, 0.0, true)),
        CV::Block('(', inner) => calc_sum(&skip_ws(inner), ctx).map(|(a, b)| (a, b, false)),
        _ => match parse_lp(c, ctx)? {
            LP::L { px, pct } => Some((px, pct, false)),
            LP::Auto => None,
        },
    }
}

fn parse_number(c: &CV) -> Option<f32> {
    match c {
        CV::T(Tok::Number(n)) => Some(*n),
        CV::Func(f, args) if f == "calc" => {
            let w = skip_ws(args);
            if w.len() == 1 { parse_number(w[0]) } else { None }
        }
        _ => None,
    }
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 { t += 1.0; }
    if t > 1.0 { t -= 1.0; }
    if t < 1.0 / 6.0 { return p + (q - p) * 6.0 * t; }
    if t < 0.5 { return q; }
    if t < 2.0 / 3.0 { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    p
}

/// `None` result = invalid. `Some(None)` = currentcolor.
pub fn parse_color(c: &CV) -> Option<Option<Color>> {
    match c {
        CV::T(Tok::Hash(h, _)) => {
            let hv: Vec<u8> = h.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<Vec<u8>>>()?;
            let col = match hv.len() {
                3 => Color { r: hv[0] * 17, g: hv[1] * 17, b: hv[2] * 17, a: 255 },
                4 => Color { r: hv[0] * 17, g: hv[1] * 17, b: hv[2] * 17, a: hv[3] * 17 },
                6 => Color { r: hv[0] * 16 + hv[1], g: hv[2] * 16 + hv[3], b: hv[4] * 16 + hv[5], a: 255 },
                8 => Color { r: hv[0] * 16 + hv[1], g: hv[2] * 16 + hv[3], b: hv[4] * 16 + hv[5], a: hv[6] * 16 + hv[7] },
                _ => return None,
            };
            Some(Some(col))
        }
        CV::T(Tok::Ident(name)) => {
            let n = name.to_ascii_lowercase();
            if n == "currentcolor" {
                return Some(None);
            }
            if n == "transparent" {
                return Some(Some(Color::TRANSPARENT));
            }
            // A few common system colours.
            let sys = match n.as_str() {
                "canvas" | "window" | "buttonface" => Some(0xffffffu32),
                "canvastext" | "windowtext" | "buttontext" => Some(0x000000),
                "linktext" => Some(0x0000ee),
                "visitedtext" => Some(0x551a8b),
                "graytext" => Some(0x808080),
                "highlight" => Some(0x3399ff),
                _ => None,
            };
            let v = sys.or_else(|| NAMED_COLORS.binary_search_by(|(k, _)| (*k).cmp(n.as_str())).ok().map(|i| NAMED_COLORS[i].1))?;
            Some(Some(Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)))
        }
        CV::Func(f, args) => {
            let parts: Vec<&CV> = args.iter().filter(|a| !matches!(a, CV::T(Tok::Ws) | CV::T(Tok::Comma) | CV::T(Tok::Delim('/')))).collect();
            let num = |c: &CV, scale: f32| -> Option<f32> {
                match c {
                    CV::T(Tok::Number(n)) => Some(*n),
                    CV::T(Tok::Percentage(p)) => Some(p * scale / 100.0),
                    CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("none") => Some(0.0),
                    CV::T(Tok::Dimension(n, u)) => Some(match u.as_str() {
                        "deg" => *n,
                        "rad" => n * 57.29578,
                        "turn" => n * 360.0,
                        "grad" => n * 0.9,
                        _ => return None,
                    }),
                    _ => None,
                }
            };
            let alpha = |i: usize| -> Option<u8> {
                match parts.get(i) {
                    None => Some(255),
                    Some(c) => num(c, 1.0).map(|a| (clampf(a, 0.0, 1.0) * 255.0 + 0.5) as u8),
                }
            };
            match f.as_str() {
                "rgb" | "rgba" => {
                    if parts.len() < 3 {
                        return None;
                    }
                    let ch = |i: usize| num(parts[i], 255.0).map(|v| clampf(v, 0.0, 255.0) as u8);
                    Some(Some(Color { r: ch(0)?, g: ch(1)?, b: ch(2)?, a: alpha(3)? }))
                }
                "hsl" | "hsla" => {
                    if parts.len() < 3 {
                        return None;
                    }
                    let h = (num(parts[0], 1.0)? % 360.0 + 360.0) % 360.0 / 360.0;
                    let s = clampf(num(parts[1], 1.0)? / 100.0 * if matches!(parts[1], CV::T(Tok::Percentage(_))) { 100.0 } else { 1.0 }, 0.0, 1.0);
                    let l = clampf(num(parts[2], 1.0)? / 100.0 * if matches!(parts[2], CV::T(Tok::Percentage(_))) { 100.0 } else { 1.0 }, 0.0, 1.0);
                    let (r, g, b) = if s == 0.0 {
                        (l, l, l)
                    } else {
                        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
                        let p = 2.0 * l - q;
                        (hue_to_rgb(p, q, h + 1.0 / 3.0), hue_to_rgb(p, q, h), hue_to_rgb(p, q, h - 1.0 / 3.0))
                    };
                    Some(Some(Color { r: (r * 255.0 + 0.5) as u8, g: (g * 255.0 + 0.5) as u8, b: (b * 255.0 + 0.5) as u8, a: alpha(3)? }))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ cascade

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Origin {
    UserAgent,
    Author,
}

struct IndexedRule {
    sheet: usize,
    rule: usize,
    sel: usize,
    order: usize,
}

pub struct StyleSheets {
    pub sheets: Vec<(Origin, Stylesheet)>,
    entries: Vec<IndexedRule>,
    by_id: BTreeMap<String, Vec<usize>>,
    by_class: BTreeMap<String, Vec<usize>>,
    by_tag: BTreeMap<String, Vec<usize>>,
    universal: Vec<usize>,
    dirty: bool,
    has_hover: bool,
}

struct Matched<'a> {
    rank: u8,
    spec: u32,
    order: usize,
    decls: &'a [Declaration],
}

impl StyleSheets {
    pub fn new() -> Self {
        StyleSheets {
            sheets: Vec::new(),
            entries: Vec::new(),
            by_id: BTreeMap::new(),
            by_class: BTreeMap::new(),
            by_tag: BTreeMap::new(),
            universal: Vec::new(),
            dirty: true,
            has_hover: false,
        }
    }

    pub fn add(&mut self, origin: Origin, s: Stylesheet) {
        self.sheets.push((origin, s));
        self.dirty = true;
    }

    /// Does any rule depend on :hover? (lets the host skip restyling on mouse moves)
    pub fn has_hover(&mut self) -> bool {
        if self.dirty {
            self.build_index();
        }
        self.has_hover
    }

    fn build_index(&mut self) {
        fn sel_hover(s: &Selector) -> bool {
            s.parts.iter().any(|(c, _)| c.pseudos.iter().any(|p| match p {
                Pseudo::Hover => true,
                Pseudo::Not(l) | Pseudo::Is(l) => l.iter().any(sel_hover),
                _ => false,
            }))
        }
        self.has_hover = self.sheets.iter().any(|(_, sh)| sh.rules.iter().any(|r| r.selectors.iter().any(sel_hover)));
        self.entries.clear();
        self.by_id.clear();
        self.by_class.clear();
        self.by_tag.clear();
        self.universal.clear();
        let mut order = 0;
        for (si, (_, sheet)) in self.sheets.iter().enumerate() {
            for (ri, rule) in sheet.rules.iter().enumerate() {
                for (sel_i, sel) in rule.selectors.iter().enumerate() {
                    let idx = self.entries.len();
                    self.entries.push(IndexedRule { sheet: si, rule: ri, sel: sel_i, order });
                    let subj = &sel.parts[0].0;
                    if let Some(id) = &subj.id {
                        self.by_id.entry(id.clone()).or_default().push(idx);
                    } else if let Some(c) = subj.classes.first() {
                        self.by_class.entry(c.clone()).or_default().push(idx);
                    } else if let Some(t) = &subj.tag {
                        self.by_tag.entry(t.clone()).or_default().push(idx);
                    } else {
                        self.universal.push(idx);
                    }
                }
                order += 1;
            }
        }
        self.dirty = false;
    }
}

pub struct MatchEnv<'a> {
    pub dom: &'a Dom,
    pub vw: f32,
    pub vh: f32,
    /// User prefers a dark colour scheme (prefers-color-scheme).
    pub dark: bool,
    /// The hovered element and its ancestors (:hover).
    pub hover: &'a [NodeId],
}

fn media_matches(list: &[MediaQueryList], env: &MatchEnv) -> bool {
    list.iter().all(|mql| mql.is_empty() || mql.iter().any(|q| eval_mq(q, env)))
}

fn eval_mq(q: &MediaQuery, env: &MatchEnv) -> bool {
    if q.invalid {
        return false;
    }
    let ctx = Ctx { font_size: 16.0, root_font_size: 16.0, vw: env.vw, vh: env.vh };
    let mut r = q.media_type_ok;
    for (name, val, op) in &q.features {
        let len = || val.as_ref().and_then(|v| skip_ws(v).first().and_then(|c| parse_lp(c, &ctx))).map(|l| l.resolve(0.0));
        let ok = match name.as_str() {
            "min-width" => len().map(|l| env.vw >= l),
            "max-width" => len().map(|l| env.vw <= l),
            "width" => len().map(|l| match op {
                Some('<') => env.vw < l,
                Some('l') => env.vw <= l,
                Some('>') => env.vw > l,
                Some('g') => env.vw >= l,
                _ => (env.vw - l).abs() < 0.5,
            }),
            "min-height" => len().map(|l| env.vh >= l),
            "max-height" => len().map(|l| env.vh <= l),
            "height" => len().map(|l| match op {
                Some('<') => env.vh < l,
                Some('l') => env.vh <= l,
                Some('>') => env.vh > l,
                Some('g') => env.vh >= l,
                _ => (env.vh - l).abs() < 0.5,
            }),
            "orientation" => val.as_ref().and_then(|v| single_ident(v)).map(|o| (o == "landscape") == (env.vw > env.vh)),
            "prefers-color-scheme" => val.as_ref().and_then(|v| single_ident(v)).map(|o| o == if env.dark { "dark" } else { "light" }),
            "prefers-reduced-motion" => val.as_ref().and_then(|v| single_ident(v)).map(|o| o == "no-preference"),
            "hover" | "any-hover" => val.as_ref().and_then(|v| single_ident(v)).map(|o| o == "hover").or(Some(true)),
            "pointer" | "any-pointer" => val.as_ref().and_then(|v| single_ident(v)).map(|o| o == "fine").or(Some(true)),
            "color" => Some(true),
            "min-resolution" | "-webkit-min-device-pixel-ratio" | "min--moz-device-pixel-ratio" => Some(false),
            "max-resolution" | "-webkit-max-device-pixel-ratio" => Some(true),
            _ => Some(false),
        };
        r = r && ok.unwrap_or(false);
    }
    if q.negated { !r } else { r }
}

// -------------------------------------------------------- selector matching

fn attr_matches(dom: &Dom, el: NodeId, a: &AttrSel) -> bool {
    let e = match dom.elem(el) {
        Some(e) => e,
        None => return false,
    };
    let raw = match e.attr(&a.name) {
        Some(v) => v,
        None => return false,
    };
    let lowered;
    let v: &str = if a.ci {
        lowered = raw.to_ascii_lowercase();
        &lowered
    } else {
        raw
    };
    let norm = |s: &String| if a.ci { s.to_ascii_lowercase() } else { s.clone() };
    match &a.op {
        AttrOp::Exists => true,
        AttrOp::Eq(x) => v == norm(x),
        AttrOp::Includes(x) => v.split_ascii_whitespace().any(|w| w == norm(x)),
        AttrOp::DashMatch(x) => {
            let x = norm(x);
            v == x || v.starts_with(&format!("{}-", x))
        }
        AttrOp::Prefix(x) => !x.is_empty() && v.starts_with(&norm(x)),
        AttrOp::Suffix(x) => !x.is_empty() && v.ends_with(&norm(x)),
        AttrOp::Substring(x) => !x.is_empty() && v.contains(&norm(x)),
    }
}

fn element_siblings(dom: &Dom, el: NodeId) -> (Vec<NodeId>, usize) {
    match dom.nodes[el].parent {
        Some(p) => {
            let sibs: Vec<NodeId> = dom.element_children(p).collect();
            let i = sibs.iter().position(|&s| s == el).unwrap_or(0);
            (sibs, i)
        }
        None => (vec![el], 0),
    }
}

fn nth(a: i32, b: i32, pos: i32) -> bool {
    // pos is 1-based; does there exist n >= 0 with a*n + b == pos?
    if a == 0 {
        return pos == b;
    }
    let d = pos - b;
    d % a == 0 && d / a >= 0
}

fn compound_matches(env: &MatchEnv, el: NodeId, c: &Compound) -> bool {
    let dom = env.dom;
    let e = match dom.elem(el) {
        Some(e) => e,
        None => return false,
    };
    if let Some(t) = &c.tag {
        if *t != e.name {
            return false;
        }
    }
    if let Some(id) = &c.id {
        if e.id() != Some(id.as_str()) {
            return false;
        }
    }
    for cl in &c.classes {
        if !e.has_class(cl) {
            return false;
        }
    }
    for a in &c.attrs {
        if !attr_matches(dom, el, a) {
            return false;
        }
    }
    for p in &c.pseudos {
        let ok = match p {
            Pseudo::Never | Pseudo::Has => false,
            Pseudo::Hover => env.hover.contains(&el),
            Pseudo::Link => matches!(e.name.as_str(), "a" | "area") && e.attr("href").is_some(),
            Pseudo::Root => dom.nodes[el].parent == Some(Dom::ROOT),
            Pseudo::Empty => dom.nodes[el].children.iter().all(|&c| match &dom.nodes[c].data {
                NodeData::Text(t) => t.is_empty(),
                NodeData::Comment(_) => true,
                _ => false,
            }),
            Pseudo::Checked => e.attr("checked").is_some() || (e.name == "option" && e.attr("selected").is_some()),
            Pseudo::Disabled => e.attr("disabled").is_some(),
            Pseudo::Enabled => matches!(e.name.as_str(), "input" | "button" | "select" | "textarea" | "option") && e.attr("disabled").is_none(),
            Pseudo::FirstChild | Pseudo::LastChild | Pseudo::OnlyChild | Pseudo::NthChild(..) => {
                let (sibs, i) = element_siblings(dom, el);
                match p {
                    Pseudo::FirstChild => i == 0,
                    Pseudo::LastChild => i + 1 == sibs.len(),
                    Pseudo::OnlyChild => sibs.len() == 1,
                    Pseudo::NthChild(a, b, from_end) => {
                        let pos = if *from_end { sibs.len() - i } else { i + 1 } as i32;
                        nth(*a, *b, pos)
                    }
                    _ => false,
                }
            }
            Pseudo::FirstOfType | Pseudo::LastOfType | Pseudo::OnlyOfType | Pseudo::NthOfType(..) => {
                let (sibs, _) = element_siblings(dom, el);
                let same: Vec<NodeId> = sibs.into_iter().filter(|&s| dom.tag(s) == e.name).collect();
                let i = same.iter().position(|&s| s == el).unwrap_or(0);
                match p {
                    Pseudo::FirstOfType => i == 0,
                    Pseudo::LastOfType => i + 1 == same.len(),
                    Pseudo::OnlyOfType => same.len() == 1,
                    Pseudo::NthOfType(a, b, from_end) => {
                        let pos = if *from_end { same.len() - i } else { i + 1 } as i32;
                        nth(*a, *b, pos)
                    }
                    _ => false,
                }
            }
            Pseudo::Not(list) => !list.iter().any(|s| selector_matches(env, el, s)),
            Pseudo::Is(list) => list.iter().any(|s| selector_matches(env, el, s)),
        };
        if !ok {
            return false;
        }
    }
    true
}

pub fn selector_matches(env: &MatchEnv, el: NodeId, sel: &Selector) -> bool {
    matches_from(env, el, &sel.parts, 0)
}

fn matches_from(env: &MatchEnv, el: NodeId, parts: &[(Compound, Combinator)], i: usize) -> bool {
    let dom = env.dom;
    if !compound_matches(env, el, &parts[i].0) {
        return false;
    }
    if i + 1 == parts.len() {
        return true;
    }
    let comb = parts[i].1;
    match comb {
        Combinator::Child => match dom.nodes[el].parent {
            Some(p) if dom.elem(p).is_some() => matches_from(env, p, parts, i + 1),
            _ => false,
        },
        Combinator::Descendant => {
            let mut cur = dom.nodes[el].parent;
            while let Some(p) = cur {
                if dom.elem(p).is_none() {
                    return false;
                }
                if matches_from(env, p, parts, i + 1) {
                    return true;
                }
                cur = dom.nodes[p].parent;
            }
            false
        }
        Combinator::NextSibling | Combinator::SubsequentSibling => {
            let (sibs, idx) = element_siblings(dom, el);
            if comb == Combinator::NextSibling {
                idx > 0 && matches_from(env, sibs[idx - 1], parts, i + 1)
            } else {
                (0..idx).rev().any(|k| matches_from(env, sibs[k], parts, i + 1))
            }
        }
    }
}

// --------------------------------------------------------- computing styles

pub struct RuleInfo {
    pub origin: &'static str,
    pub selector: String,
    pub specificity: u32,
    pub decls: Vec<(String, String, bool)>,
}

pub struct ComputedSet {
    pub normal: Style,
    pub before: Option<Style>,
    pub after: Option<Style>,
}

pub fn is_supported_property(name: &str) -> bool {
    let n = name.trim_start_matches("-webkit-");
    matches!(n,
        "display" | "color" | "background" | "background-color" | "background-image" | "font" | "font-size" | "font-weight" | "font-style"
        | "font-family" | "line-height" | "text-align" | "text-decoration" | "margin" | "padding" | "border" | "width" | "height"
        | "max-width" | "min-width" | "max-height" | "min-height" | "position" | "float" | "flex" | "flex-direction" | "flex-wrap"
        | "justify-content" | "align-items" | "gap" | "white-space" | "list-style" | "list-style-type" | "visibility" | "box-sizing"
        | "opacity" | "content" | "border-radius" | "text-transform" | "vertical-align" | "letter-spacing" | "clear"
        | "grid-template-columns" | "grid-template-rows" | "grid-template-areas" | "grid-area" | "grid-column" | "grid-row" | "grid-auto-flow"
        | "align-self" | "justify-self" | "justify-items" | "row-gap" | "column-gap" | "order" | "flex-grow" | "flex-shrink" | "flex-basis")
}

fn has_var(v: &[CV]) -> bool {
    v.iter().any(|c| match c {
        CV::Func(f, args) => f == "var" || has_var(args),
        CV::Block(_, inner) => has_var(inner),
        _ => false,
    })
}

/// Substitute var() references. Returns None if a reference is invalid
/// (making the declaration "invalid at computed-value time").
fn substitute_vars(v: &[CV], custom: &BTreeMap<String, Vec<CV>>, depth: u32) -> Option<Vec<CV>> {
    if depth > 16 {
        return None;
    }
    let mut out = Vec::with_capacity(v.len());
    for c in v {
        match c {
            CV::Func(f, args) if f == "var" => {
                let mut parts = args.splitn(2, |a| matches!(a, CV::T(Tok::Comma)));
                let name_part = parts.next().unwrap_or(&[]);
                let fallback = parts.next();
                let name = skip_ws(name_part).first().and_then(|c| match c {
                    CV::T(Tok::Ident(n)) => Some(n.clone()),
                    _ => None,
                })?;
                match custom.get(&name) {
                    Some(val) => out.extend(substitute_vars(val, custom, depth + 1)?),
                    None => match fallback {
                        Some(fb) => out.extend(substitute_vars(fb, custom, depth + 1)?),
                        None => return None,
                    },
                }
            }
            CV::Func(f, args) => out.push(CV::Func(f.clone(), substitute_vars(args, custom, depth)?)),
            CV::Block(k, inner) => out.push(CV::Block(*k, substitute_vars(inner, custom, depth)?)),
            c => out.push(c.clone()),
        }
    }
    Some(out)
}

pub struct Resolver {
    pub sheets: StyleSheets,
}

impl Resolver {
    pub fn new() -> Resolver {
        Resolver { sheets: StyleSheets::new() }
    }

    /// Compute styles for every element in the document.
    pub fn compute_all(&mut self, dom: &Dom, vw: f32, vh: f32, dark: bool, hover: &[NodeId]) -> Vec<Option<ComputedSet>> {
        if self.sheets.dirty {
            self.sheets.build_index();
        }
        let env = MatchEnv { dom, vw, vh, dark, hover };
        let mut media_cache: Vec<Option<bool>> = vec![None; self.sheets.entries.len()];
        let mut out: Vec<Option<ComputedSet>> = (0..dom.nodes.len()).map(|_| None).collect();
        let root_style = Style::initial();
        let mut root_fs = 16.0;
        // iterative pre-order traversal keeping parent styles
        let mut stack: Vec<(NodeId, Style)> = Vec::new();
        for &c in dom.nodes[Dom::ROOT].children.iter().rev() {
            stack.push((c, root_style.clone()));
        }
        while let Some((n, parent)) = stack.pop() {
            if dom.elem(n).is_none() {
                continue;
            }
            let set = self.compute_element(dom, n, &parent, &env, &mut media_cache, &mut root_fs);
            let st = set.normal.clone();
            for &c in dom.nodes[n].children.iter().rev() {
                if dom.elem(c).is_some() {
                    stack.push((c, st.clone()));
                }
            }
            out[n] = Some(set);
        }
        out
    }

    /// The rules that apply to `el` (normal elements only), most important
    /// first, for developer tools. Each entry: (origin, selector, specificity,
    /// declarations [(name, value, important)]).
    pub fn matched_rules(&mut self, dom: &Dom, el: NodeId, vw: f32, vh: f32, dark: bool) -> Vec<RuleInfo> {
        if self.sheets.dirty {
            self.sheets.build_index();
        }
        let env = MatchEnv { dom, vw, vh, dark, hover: &[] };
        let e = match dom.elem(el) {
            Some(e) => e,
            None => return Vec::new(),
        };
        let s = &self.sheets;
        let mut out: Vec<(u8, u32, usize, RuleInfo)> = Vec::new();
        let decl_list = |d: &[crate::css::Declaration]| d.iter().map(|d| (d.name.clone(), crate::css::cv_to_string(&d.value).trim().to_string(), d.important)).collect::<Vec<_>>();
        for (idx, ent) in s.entries.iter().enumerate() {
            let _ = idx;
            let (origin, sheet) = &s.sheets[ent.sheet];
            let rule = &sheet.rules[ent.rule];
            let sel = &rule.selectors[ent.sel];
            if sel.pseudo_element.is_some() || (!rule.media.is_empty() && !media_matches(&rule.media, &env)) || !selector_matches(&env, el, sel) {
                continue;
            }
            let ua = *origin == Origin::UserAgent;
            out.push((if ua { 0 } else { 2 }, sel.specificity, ent.order, RuleInfo { origin: if ua { "user agent" } else { "stylesheet" }, selector: sel.text.clone(), specificity: sel.specificity, decls: decl_list(&rule.decls) }));
        }
        let hints = presentational_hints(dom, el);
        if !hints.is_empty() {
            out.push((1, 0, 0, RuleInfo { origin: "presentational attributes", selector: String::new(), specificity: 0, decls: decl_list(&hints) }));
        }
        if let Some(st) = e.attr("style") {
            out.push((3, u32::MAX, usize::MAX, RuleInfo { origin: "style attribute", selector: String::new(), specificity: u32::MAX, decls: decl_list(&parse_inline_style(st)) }));
        }
        out.sort_by(|a, b| (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2)));
        out.into_iter().map(|x| x.3).collect()
    }

    fn compute_element(&self, dom: &Dom, el: NodeId, parent: &Style, env: &MatchEnv, media_cache: &mut Vec<Option<bool>>, root_fs: &mut f32) -> ComputedSet {
        let e = dom.elem(el).unwrap();
        let s = &self.sheets;
        // candidate rules
        let mut cands: Vec<usize> = Vec::new();
        if let Some(id) = e.id() {
            if let Some(v) = s.by_id.get(id) {
                cands.extend(v);
            }
        }
        if let Some(cls) = e.attr("class") {
            for c in cls.split_ascii_whitespace() {
                if let Some(v) = s.by_class.get(c) {
                    cands.extend(v);
                }
            }
        }
        if let Some(v) = s.by_tag.get(&e.name) {
            cands.extend(v);
        }
        cands.extend(&s.universal);
        cands.sort_unstable();
        cands.dedup();

        let mut normal: Vec<Matched> = Vec::new();
        let mut before: Vec<Matched> = Vec::new();
        let mut after: Vec<Matched> = Vec::new();
        for idx in cands {
            let ent = &s.entries[idx];
            let (origin, sheet) = &s.sheets[ent.sheet];
            let rule = &sheet.rules[ent.rule];
            let sel = &rule.selectors[ent.sel];
            if !rule.media.is_empty() {
                let ok = match media_cache[idx] {
                    Some(b) => b,
                    None => {
                        let b = media_matches(&rule.media, env);
                        media_cache[idx] = Some(b);
                        b
                    }
                };
                if !ok {
                    continue;
                }
            }
            if !selector_matches(env, el, sel) {
                continue;
            }
            let rank = if *origin == Origin::UserAgent { 0 } else { 2 };
            let m = Matched { rank, spec: sel.specificity, order: ent.order, decls: &rule.decls };
            match sel.pseudo_element {
                None => normal.push(m),
                Some(PseudoElement::Before) => before.push(m),
                Some(PseudoElement::After) => after.push(m),
            }
        }
        // presentational hints: author origin, specificity 0, before all author rules
        let hints = presentational_hints(dom, el);
        if !hints.is_empty() {
            normal.push(Matched { rank: 1, spec: 0, order: 0, decls: &hints });
        }
        let inline;
        if let Some(st) = e.attr("style") {
            inline = parse_inline_style(st);
            normal.push(Matched { rank: 3, spec: u32::MAX, order: usize::MAX, decls: &inline });
        }

        let is_root = dom.nodes[el].parent == Some(Dom::ROOT);
        let mut st = cascade(&normal, parent, env, *root_fs, is_root);
        if is_root {
            *root_fs = st.font_size;
        }
        adjust_style(dom, el, &mut st, parent);
        let mk_pseudo = |list: &Vec<Matched>| -> Option<Style> {
            if list.is_empty() {
                return None;
            }
            let mut ps = cascade(list, &st, env, *root_fs, false);
            match &ps.content {
                None => return None,
                Some(items) if items.is_empty() => return None,
                _ => {}
            }
            if ps.display == Display::None {
                return None;
            }
            if st.display == Display::None {
                return None;
            }
            ps.cursor_pointer = st.cursor_pointer;
            Some(ps)
        };
        let b = mk_pseudo(&before);
        let a = mk_pseudo(&after);
        ComputedSet { normal: st, before: b, after: a }
    }
}

/// Some fix-ups that depend on the element (CSS 2 §9.7 display/float
/// interactions, HTML rendering rules).
fn adjust_style(dom: &Dom, el: NodeId, st: &mut Style, _parent: &Style) {
    // Floats and absolutely positioned boxes are blockified.
    if st.float != Float::None || st.is_out_of_flow() || dom.nodes[el].parent == Some(Dom::ROOT) {
        st.display = match st.display {
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineTable => Display::Table,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::TableRow | Display::TableCell | Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup
            | Display::TableCaption | Display::TableColumn | Display::TableColumnGroup => Display::Block,
            d => d,
        };
    }
    if st.is_out_of_flow() {
        st.float = Float::None;
    }
    if dom.is(el, "a") && dom.elem(el).and_then(|e| e.attr("href")).is_some() {
        st.cursor_pointer = true;
    }
}

fn cascade(list: &[Matched], parent: &Style, env: &MatchEnv, root_fs: f32, is_root: bool) -> Style {
    // Build (priority, decl) list: important flips the order of origins.
    let mut decls: Vec<(u8, u32, usize, &Declaration)> = Vec::new();
    for m in list {
        for d in m.decls {
            let pri = if d.important {
                match m.rank {
                    0 => 7,
                    3 => 6,
                    _ => 5,
                }
            } else {
                m.rank
            };
            decls.push((pri, m.spec, m.order, d));
        }
    }
    // stable sort keeps declaration order within a rule
    decls.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));

    let mut st = Style::inherit(parent);
    // 1. custom properties
    let mut custom: Option<BTreeMap<String, Vec<CV>>> = None;
    for (_, _, _, d) in &decls {
        if d.name.starts_with("--") {
            let map = custom.get_or_insert_with(|| (*parent.custom).clone());
            map.insert(d.name.clone(), d.value.clone());
        }
    }
    if let Some(mut map) = custom {
        // resolve var() inside custom properties
        let keys: Vec<String> = map.keys().cloned().collect();
        for k in keys {
            let v = map.get(&k).cloned().unwrap();
            if has_var(&v) {
                match substitute_vars(&v, &map, 0) {
                    Some(nv) => {
                        map.insert(k, nv);
                    }
                    None => {
                        map.remove(&k);
                    }
                }
            }
        }
        st.custom = Rc::new(map);
    }
    let resolve_value = |d: &Declaration, st: &Style| -> Option<Vec<CV>> {
        if has_var(&d.value) { substitute_vars(&d.value, &st.custom, 0) } else { Some(d.value.clone()) }
    };
    // 2. font-size (others depend on it), plus font shorthand
    for (_, _, _, d) in &decls {
        if d.name == "font-size" || d.name == "font" {
            if let Some(v) = resolve_value(d, &st) {
                let ctx = Ctx { font_size: parent.font_size, root_font_size: if is_root { 16.0 } else { root_fs }, vw: env.vw, vh: env.vh };
                if d.name == "font" {
                    for (n, val) in expand_font(&v) {
                        if n == "font-size" {
                            apply_font_size(&mut st, parent, &val, &ctx);
                        }
                    }
                } else {
                    apply_font_size(&mut st, parent, &v, &ctx);
                }
            }
        }
    }
    let ctx = Ctx { font_size: st.font_size, root_font_size: if is_root { st.font_size } else { root_fs }, vw: env.vw, vh: env.vh };
    // 3. everything else, in cascade order
    let mut color_set_by_decl = false;
    for (_, _, _, d) in &decls {
        if d.name.starts_with("--") || d.name == "font-size" {
            continue;
        }
        let v = match resolve_value(d, &st) {
            Some(v) => v,
            None => {
                // invalid at computed-value time → behaves as 'unset'
                let w = vec![CV::T(Tok::Ident("unset".into()))];
                for (n, _) in expand(&d.name, &w) {
                    set_property(&mut st, parent, &n, &w, &ctx);
                }
                continue;
            }
        };
        for (n, val) in expand(&d.name, &v) {
            if n == "font-size" {
                continue;
            }
            if n == "color" {
                color_set_by_decl = true;
            }
            set_property(&mut st, parent, &n, &val, &ctx);
        }
    }
    let _ = color_set_by_decl;
    st
}

fn apply_font_size(st: &mut Style, parent: &Style, v: &[CV], ctx: &Ctx) {
    let w = words(v);
    if w.len() != 1 {
        return;
    }
    let fs = match w[0] {
        CV::T(Tok::Ident(i)) => match i.to_ascii_lowercase().as_str() {
            "xx-small" => 9.0,
            "x-small" => 10.0,
            "small" => 13.0,
            "medium" => 16.0,
            "large" => 18.0,
            "x-large" => 24.0,
            "xx-large" => 32.0,
            "xxx-large" => 48.0,
            "smaller" => parent.font_size / 1.2,
            "larger" => parent.font_size * 1.2,
            "inherit" | "unset" => parent.font_size,
            "initial" => 16.0,
            "math" => parent.font_size,
            _ => return,
        },
        CV::T(Tok::Percentage(p)) => parent.font_size * p / 100.0,
        c => match parse_lp(c, ctx) {
            Some(LP::L { px, pct }) => px + pct * parent.font_size / 100.0,
            _ => return,
        },
    };
    if fs >= 0.0 {
        st.font_size = fs;
    }
}

// --------------------------------------------------------- shorthand expansion

fn box_sides<'a>(w: &[&'a CV]) -> Option<[&'a CV; 4]> {
    match w.len() {
        1 => Some([w[0], w[0], w[0], w[0]]),
        2 => Some([w[0], w[1], w[0], w[1]]),
        3 => Some([w[0], w[1], w[2], w[1]]),
        4 => Some([w[0], w[1], w[2], w[3]]),
        _ => None,
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

fn is_global_kw(v: &[CV]) -> bool {
    matches!(single_ident(v).as_deref(), Some("inherit") | Some("initial") | Some("unset") | Some("revert") | Some("revert-layer"))
}

/// Expand shorthands to longhands. Unknown/longhand names pass through.
pub fn expand(name: &str, v: &[CV]) -> Vec<(String, Vec<CV>)> {
    let name = if let Some(n) = name.strip_prefix("-webkit-") { n } else { name };
    let one = |n: &str| vec![(n.to_string(), v.to_vec())];
    let global = is_global_kw(v);
    let w = words(v);
    match name {
        "margin" | "padding" | "border-width" | "border-style" | "border-color" | "inset" => {
            let fmt = |s: &str| match name {
                "margin" | "padding" => format!("{}-{}", name, s),
                "inset" => s.to_string(),
                _ => format!("border-{}-{}", s, &name[7..]),
            };
            if global {
                return SIDES.iter().map(|s| (fmt(s), v.to_vec())).collect();
            }
            match box_sides(&w) {
                Some(sides) => SIDES.iter().zip(sides.iter()).map(|(s, c)| (fmt(s), vec![(*c).clone()])).collect(),
                None => vec![],
            }
        }
        "margin-block" | "padding-block" | "margin-inline" | "padding-inline" => {
            let base = &name[..name.find('-').unwrap()];
            let (a, b) = if name.ends_with("block") { ("top", "bottom") } else { ("left", "right") };
            let (x, y) = match w.len() {
                1 => (w[0], w[0]),
                2 => (w[0], w[1]),
                _ => return vec![],
            };
            vec![(format!("{}-{}", base, a), vec![x.clone()]), (format!("{}-{}", base, b), vec![y.clone()])]
        }
        "margin-block-start" => vec![("margin-top".into(), v.to_vec())],
        "margin-block-end" => vec![("margin-bottom".into(), v.to_vec())],
        "margin-inline-start" => vec![("margin-left".into(), v.to_vec())],
        "margin-inline-end" => vec![("margin-right".into(), v.to_vec())],
        "padding-block-start" => vec![("padding-top".into(), v.to_vec())],
        "padding-block-end" => vec![("padding-bottom".into(), v.to_vec())],
        "padding-inline-start" => vec![("padding-left".into(), v.to_vec())],
        "padding-inline-end" => vec![("padding-right".into(), v.to_vec())],
        "inline-size" => vec![("width".into(), v.to_vec())],
        "block-size" => vec![("height".into(), v.to_vec())],
        "max-inline-size" => vec![("max-width".into(), v.to_vec())],
        "min-inline-size" => vec![("min-width".into(), v.to_vec())],
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" | "outline-none-placeholder" => {
            let sides: Vec<&str> = if name == "border" { SIDES.to_vec() } else { vec![&name[7..]] };
            let mut out = Vec::new();
            let (mut wv, mut sv, mut cv) = (vec![CV::T(Tok::Ident("medium".into()))], vec![CV::T(Tok::Ident("none".into()))], vec![CV::T(Tok::Ident("currentcolor".into()))]);
            if global {
                wv = v.to_vec();
                sv = v.to_vec();
                cv = v.to_vec();
            } else {
                for c in &w {
                    if parse_color(c).is_some() {
                        cv = vec![(*c).clone()];
                    } else if ident(c).map(|i| border_style_kw(&i).is_some()).unwrap_or(false) {
                        sv = vec![(*c).clone()];
                    } else {
                        wv = vec![(*c).clone()];
                    }
                }
            }
            for s in sides {
                out.push((format!("border-{}-width", s), wv.clone()));
                out.push((format!("border-{}-style", s), sv.clone()));
                out.push((format!("border-{}-color", s), cv.clone()));
            }
            out
        }
        "background" => {
            let mut out = vec![
                ("background-color".to_string(), vec![CV::T(Tok::Ident("transparent".into()))]),
                ("background-image".to_string(), vec![CV::T(Tok::Ident("none".into()))]),
                ("background-repeat".to_string(), vec![CV::T(Tok::Ident("repeat".into()))]),
                ("background-position".to_string(), vec![CV::T(Tok::Percentage(0.0)), CV::T(Tok::Ws), CV::T(Tok::Percentage(0.0))]),
                ("background-size".to_string(), vec![CV::T(Tok::Ident("auto".into()))]),
            ];
            if global {
                for o in out.iter_mut() {
                    o.1 = v.to_vec();
                }
                return out;
            }
            // only the final layer may carry a colour
            let layers: Vec<&[CV]> = v.split(|c| matches!(c, CV::T(Tok::Comma))).collect();
            let last = words(layers.last().copied().unwrap_or(&[]));
            let first = if layers.len() > 1 { words(layers[0]) } else { last.clone() };
            let mut pos: Vec<CV> = Vec::new();
            let mut after_slash = false;
            let mut size: Vec<CV> = Vec::new();
            for c in &first {
                match c {
                    CV::T(Tok::Url(_)) => out[1].1 = vec![(*c).clone()],
                    CV::Func(f, _) if f == "url" || f.ends_with("gradient") || f == "image-set" || f == "-webkit-image-set" => out[1].1 = vec![(*c).clone()],
                    CV::T(Tok::Ident(i)) if matches!(i.to_ascii_lowercase().as_str(), "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round") => {
                        out[2].1 = vec![(*c).clone()]
                    }
                    CV::T(Tok::Delim('/')) => after_slash = true,
                    CV::T(Tok::Ident(i)) if matches!(i.to_ascii_lowercase().as_str(), "left" | "right" | "top" | "bottom" | "center") => pos.push((*c).clone()),
                    CV::T(Tok::Ident(i)) if after_slash && matches!(i.to_ascii_lowercase().as_str(), "cover" | "contain" | "auto") => size.push((*c).clone()),
                    CV::T(Tok::Dimension(..)) | CV::T(Tok::Percentage(..)) | CV::T(Tok::Number(..)) => {
                        if after_slash { size.push((*c).clone()) } else { pos.push((*c).clone()) }
                    }
                    _ => {}
                }
            }
            for c in &last {
                if parse_color(c).is_some() && !matches!(c, CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("none")) {
                    out[0].1 = vec![(*c).clone()];
                }
            }
            if !pos.is_empty() {
                out[3].1 = join_ws(pos);
            }
            if !size.is_empty() {
                out[4].1 = join_ws(size);
            }
            out
        }
        "font" => {
            if global {
                return ["font-style", "font-weight", "font-size", "line-height", "font-family", "font-variant"].iter().map(|n| (n.to_string(), v.to_vec())).collect();
            }
            expand_font(v)
        }
        "list-style" => {
            let mut out = Vec::new();
            if global {
                return vec![("list-style-type".into(), v.to_vec()), ("list-style-position".into(), v.to_vec()), ("list-style-image".into(), v.to_vec())];
            }
            let mut ty = None;
            let mut nones = 0;
            for c in &w {
                match ident(c).as_deref() {
                    Some("inside") | Some("outside") => out.push(("list-style-position".to_string(), vec![(*c).clone()])),
                    Some("none") => nones += 1,
                    Some(_) => ty = Some((*c).clone()),
                    None => match c {
                        CV::T(Tok::Url(_)) | CV::Func(..) => out.push(("list-style-image".to_string(), vec![(*c).clone()])),
                        CV::T(Tok::Str(_)) => ty = Some((*c).clone()),
                        _ => {}
                    },
                }
            }
            if let Some(t) = ty {
                out.push(("list-style-type".into(), vec![t]));
            } else if nones > 0 || w.is_empty() {
                out.push(("list-style-type".into(), vec![CV::T(Tok::Ident("none".into()))]));
            }
            out
        }
        "text-decoration" => {
            let mut out = vec![("text-decoration-line".to_string(), v.to_vec())];
            if !global {
                let lines: Vec<CV> = w.iter().filter(|c| ident(c).map(|i| matches!(i.as_str(), "underline" | "overline" | "line-through" | "none" | "blink")).unwrap_or(false)).map(|c| (*c).clone()).collect();
                out[0].1 = if lines.is_empty() { vec![CV::T(Tok::Ident("none".into()))] } else { join_ws(lines) };
                if let Some(c) = w.iter().find(|c| parse_color(c).is_some() && ident(c).map(|i| i != "none").unwrap_or(true)) {
                    out.push(("text-decoration-color".into(), vec![(*c).clone()]));
                } else {
                    out.push(("text-decoration-color".into(), vec![CV::T(Tok::Ident("currentcolor".into()))]));
                }
            }
            out
        }
        "border-radius" => {
            // We approximate per-corner radii by a single radius.
            let first = v.split(|c| matches!(c, CV::T(Tok::Delim('/')))).next().unwrap_or(&[]);
            vec![("border-radius".into(), skip_ws(first).first().map(|c| vec![(*c).clone()]).unwrap_or_default())]
        }
        "flex" => {
            if global {
                return vec![("flex-grow".into(), v.to_vec()), ("flex-shrink".into(), v.to_vec()), ("flex-basis".into(), v.to_vec())];
            }
            let num = |n: f32| vec![CV::T(Tok::Number(n))];
            match single_ident(v).as_deref() {
                Some("none") => return vec![("flex-grow".into(), num(0.0)), ("flex-shrink".into(), num(0.0)), ("flex-basis".into(), vec![CV::T(Tok::Ident("auto".into()))])],
                Some("auto") => return vec![("flex-grow".into(), num(1.0)), ("flex-shrink".into(), num(1.0)), ("flex-basis".into(), vec![CV::T(Tok::Ident("auto".into()))])],
                Some("initial") => return vec![("flex-grow".into(), num(0.0)), ("flex-shrink".into(), num(1.0)), ("flex-basis".into(), vec![CV::T(Tok::Ident("auto".into()))])],
                _ => {}
            }
            let mut nums = Vec::new();
            let mut basis = vec![CV::T(Tok::Percentage(0.0))];
            for c in &w {
                match c {
                    CV::T(Tok::Number(n)) => nums.push(*n),
                    _ => basis = vec![(*c).clone()],
                }
            }
            vec![
                ("flex-grow".into(), num(*nums.first().unwrap_or(&1.0))),
                ("flex-shrink".into(), num(*nums.get(1).unwrap_or(&1.0))),
                ("flex-basis".into(), basis),
            ]
        }
        "flex-flow" => {
            let mut out = Vec::new();
            for c in &w {
                match ident(c).as_deref() {
                    Some("row") | Some("column") | Some("row-reverse") | Some("column-reverse") => out.push(("flex-direction".to_string(), vec![(*c).clone()])),
                    Some(_) => out.push(("flex-wrap".to_string(), vec![(*c).clone()])),
                    None => {}
                }
            }
            out
        }
        "gap" | "grid-gap" => match w.len() {
            1 => vec![("row-gap".into(), v.to_vec()), ("column-gap".into(), v.to_vec())],
            2 => vec![("row-gap".into(), vec![w[0].clone()]), ("column-gap".into(), vec![w[1].clone()])],
            _ => vec![],
        },
        "overflow" => vec![("overflow".into(), w.first().map(|c| vec![(*c).clone()]).unwrap_or_default())],
        "place-items" => vec![("align-items".into(), w.first().map(|c| vec![(*c).clone()]).unwrap_or_default())],
        "place-content" => vec![("justify-content".into(), w.last().map(|c| vec![(*c).clone()]).unwrap_or_default())],
        _ => one(name),
    }
}

fn join_ws(v: Vec<CV>) -> Vec<CV> {
    let mut out = Vec::new();
    for (i, c) in v.into_iter().enumerate() {
        if i > 0 {
            out.push(CV::T(Tok::Ws));
        }
        out.push(c);
    }
    out
}

/// font: [style || variant || weight || stretch]? size [/ line-height]? family
fn expand_font(v: &[CV]) -> Vec<(String, Vec<CV>)> {
    let w = words(v);
    if let Some(i) = single_ident(v) {
        // system fonts
        if matches!(i.as_str(), "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar") {
            return vec![("font-family".into(), vec![CV::T(Tok::Ident("sans-serif".into()))]), ("font-size".into(), vec![CV::T(Tok::Dimension(13.0, "px".into()))])];
        }
    }
    let mut out: Vec<(String, Vec<CV>)> = vec![
        ("font-style".into(), vec![CV::T(Tok::Ident("normal".into()))]),
        ("font-weight".into(), vec![CV::T(Tok::Ident("normal".into()))]),
        ("font-variant".into(), vec![CV::T(Tok::Ident("normal".into()))]),
        ("line-height".into(), vec![CV::T(Tok::Ident("normal".into()))]),
    ];
    let mut i = 0;
    while i < w.len() {
        match w[i] {
            CV::T(Tok::Ident(id)) => match id.to_ascii_lowercase().as_str() {
                "normal" => {}
                "italic" | "oblique" => out[0].1 = vec![w[i].clone()],
                "bold" | "bolder" | "lighter" => out[1].1 = vec![w[i].clone()],
                "small-caps" => out[2].1 = vec![w[i].clone()],
                "condensed" | "expanded" | "semi-condensed" | "semi-expanded" | "ultra-condensed" | "extra-condensed" | "extra-expanded" | "ultra-expanded" => {}
                _ => break,
            },
            CV::T(Tok::Number(_)) => out[1].1 = vec![w[i].clone()],
            _ => break,
        }
        i += 1;
    }
    if i >= w.len() {
        return vec![];
    }
    out.push(("font-size".into(), vec![w[i].clone()]));
    i += 1;
    if i < w.len() && matches!(w[i], CV::T(Tok::Delim('/'))) {
        if i + 1 < w.len() {
            out[3].1 = vec![w[i + 1].clone()];
        }
        i += 2;
    }
    // family: everything after (keep original tokens incl. commas)
    let fam_start = {
        // locate the i-th non-ws token in v
        let mut count = 0;
        let mut pos = v.len();
        for (k, c) in v.iter().enumerate() {
            if !matches!(c, CV::T(Tok::Ws)) {
                if count == i {
                    pos = k;
                    break;
                }
                count += 1;
            }
        }
        pos
    };
    if fam_start < v.len() {
        out.push(("font-family".into(), v[fam_start..].to_vec()));
    }
    out
}

fn border_style_kw(s: &str) -> Option<BorderStyle> {
    Some(match s {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        _ => return None,
    })
}

fn side_index(s: &str) -> usize {
    match s {
        "top" => 0,
        "right" => 1,
        "bottom" => 2,
        _ => 3,
    }
}

fn font_family_css(v: &[CV]) -> Option<String> {
    let mut fams: Vec<String> = Vec::new();
    for part in v.split(|c| matches!(c, CV::T(Tok::Comma))) {
        let w = words(part);
        if w.is_empty() {
            continue;
        }
        if w.len() == 1 {
            if let CV::T(Tok::Str(s)) = w[0] {
                fams.push(format!("\"{}\"", s.replace('"', "")));
                continue;
            }
        }
        let mut name = String::new();
        for c in &w {
            if let CV::T(Tok::Ident(i)) = c {
                if !name.is_empty() {
                    name.push(' ');
                }
                name.push_str(i);
            } else {
                return None;
            }
        }
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "ui-sans-serif" | "ui-serif" | "ui-monospace") {
            fams.push(match lower.as_str() {
                "ui-sans-serif" => "sans-serif".into(),
                "ui-serif" => "serif".into(),
                "ui-monospace" => "monospace".into(),
                l => l.to_string(),
            });
        } else if matches!(lower.as_str(), "-apple-system" | "blinkmacsystemfont") {
            fams.push("system-ui".into());
        } else {
            fams.push(format!("\"{}\"", name));
        }
    }
    if fams.is_empty() { None } else { Some(fams.join(", ")) }
}

fn parse_content(v: &[CV]) -> Option<Vec<ContentItem>> {
    let mut items = Vec::new();
    for c in words(v) {
        match c {
            CV::T(Tok::Str(s)) => items.push(ContentItem::Str(s.clone())),
            CV::Func(f, args) if f == "attr" => {
                if let Some(n) = skip_ws(args).first().and_then(|c| ident(c)) {
                    items.push(ContentItem::Attr(n));
                }
            }
            CV::Func(..) => {} // counter(), url(), ... ignored
            CV::T(Tok::Ident(i)) => match i.to_ascii_lowercase().as_str() {
                "none" | "normal" => return None,
                "open-quote" => items.push(ContentItem::OpenQuote),
                "close-quote" => items.push(ContentItem::CloseQuote),
                _ => {}
            },
            CV::T(Tok::Url(_)) => {}
            _ => {}
        }
    }
    Some(items)
}

fn url_of(c: &CV) -> Option<String> {
    match c {
        CV::T(Tok::Url(u)) => Some(u.clone()),
        CV::Func(f, args) if f == "url" => skip_ws(args).first().and_then(|a| match a {
            CV::T(Tok::Str(s)) => Some(s.clone()),
            _ => None,
        }),
        CV::Func(f, args) if f == "image-set" || f == "-webkit-image-set" => skip_ws(args).first().and_then(|a| match a {
            CV::T(Tok::Str(s)) => Some(s.clone()),
            other => url_of(other),
        }),
        _ => None,
    }
}

fn copy_prop(dst: &mut Style, src: &Style, name: &str) {
    match name {
        "color" => dst.color = src.color,
        "font-weight" => dst.font_weight = src.font_weight,
        "font-style" => dst.italic = src.italic,
        "font-variant" | "font-variant-caps" => dst.small_caps = src.small_caps,
        "font-family" => dst.font_family = src.font_family.clone(),
        "line-height" => dst.line_height = src.line_height,
        "text-align" => dst.text_align = src.text_align,
        "text-transform" => dst.text_transform = src.text_transform,
        "white-space" => dst.white_space = src.white_space,
        "text-indent" => dst.text_indent = src.text_indent,
        "letter-spacing" => dst.letter_spacing = src.letter_spacing,
        "word-spacing" => dst.word_spacing = src.word_spacing,
        "list-style-type" => dst.list_style_type = src.list_style_type.clone(),
        "list-style-position" => dst.list_style_inside = src.list_style_inside,
        "list-style-image" => dst.list_style_image = src.list_style_image.clone(),
        "visibility" => dst.visible = src.visible,
        "border-collapse" => dst.border_collapse = src.border_collapse,
        "border-spacing" => dst.border_spacing = src.border_spacing,
        "display" => dst.display = src.display,
        "position" => dst.position = src.position,
        "float" => dst.float = src.float,
        "clear" => {
            dst.clear = src.clear;
            dst.clear_both = src.clear_both
        }
        "top" => dst.inset[0] = src.inset[0],
        "right" => dst.inset[1] = src.inset[1],
        "bottom" => dst.inset[2] = src.inset[2],
        "left" => dst.inset[3] = src.inset[3],
        "background-color" => dst.background_color = src.background_color,
        "background-image" => dst.background_image = src.background_image.clone(),
        "background-repeat" => dst.background_repeat = src.background_repeat,
        "background-position" => dst.background_pos = src.background_pos,
        "background-size" => {
            dst.background_size = src.background_size;
            dst.background_cover = src.background_cover
        }
        "text-decoration-line" => dst.text_decoration = src.text_decoration,
        "text-decoration-color" => dst.text_decoration_color = src.text_decoration_color,
        "vertical-align" => dst.vertical_align = src.vertical_align,
        "width" => dst.width = src.width,
        "height" => dst.height = src.height,
        "min-width" => dst.min_width = src.min_width,
        "min-height" => dst.min_height = src.min_height,
        "max-width" => dst.max_width = src.max_width,
        "max-height" => dst.max_height = src.max_height,
        "box-sizing" => dst.border_box = src.border_box,
        "overflow" => dst.overflow_hidden = src.overflow_hidden,
        "opacity" => dst.opacity = src.opacity,
        "content" => dst.content = src.content.clone(),
        "border-radius" => dst.border_radius = src.border_radius,
        "flex-direction" => {
            dst.flex_row = src.flex_row;
            dst.flex_reverse = src.flex_reverse
        }
        "flex-wrap" => dst.flex_wrap = src.flex_wrap,
        "justify-content" => {
            dst.justify_content = src.justify_content;
            dst.justify_content_explicit = src.justify_content_explicit
        }
        "align-items" => dst.align_items = src.align_items,
        "align-self" => dst.align_self = src.align_self,
        "flex-grow" => dst.flex_grow = src.flex_grow,
        "flex-shrink" => dst.flex_shrink = src.flex_shrink,
        "flex-basis" => dst.flex_basis = src.flex_basis,
        "row-gap" => dst.row_gap = src.row_gap,
        "column-gap" => dst.column_gap = src.column_gap,
        "grid-template-columns" => dst.grid_cols = src.grid_cols.clone(),
        "grid-template-rows" => dst.grid_rows = src.grid_rows.clone(),
        "grid-template-areas" => dst.grid_areas = src.grid_areas.clone(),
        "grid-auto-rows" => dst.grid_auto_rows = src.grid_auto_rows.clone(),
        "grid-auto-columns" => dst.grid_auto_cols = src.grid_auto_cols.clone(),
        "grid-column" | "grid-column-start" | "grid-column-end" => dst.grid_col = src.grid_col.clone(),
        "grid-row" | "grid-row-start" | "grid-row-end" => dst.grid_row = src.grid_row.clone(),
        "grid-area" => {
            dst.grid_area = src.grid_area.clone();
            dst.grid_col = src.grid_col.clone();
            dst.grid_row = src.grid_row.clone()
        }
        "justify-items" => dst.justify_items = src.justify_items,
        "justify-self" => dst.justify_self = src.justify_self,
        "cursor" => dst.cursor_pointer = src.cursor_pointer,
        "color-scheme" => dst.color_scheme_dark = src.color_scheme_dark,
        _ => {
            for side in SIDES {
                let i = side_index(side);
                if name == format!("margin-{}", side) {
                    dst.margin[i] = src.margin[i];
                } else if name == format!("padding-{}", side) {
                    dst.padding[i] = src.padding[i];
                } else if name == format!("border-{}-width", side) {
                    dst.border_width[i] = src.border_width[i];
                } else if name == format!("border-{}-style", side) {
                    dst.border_style[i] = src.border_style[i];
                } else if name == format!("border-{}-color", side) {
                    dst.border_color[i] = src.border_color[i];
                }
            }
        }
    }
}

const INHERITED: &[&str] = &[
    "color", "font-weight", "font-style", "font-variant", "font-family", "line-height", "text-align", "text-transform", "white-space",
    "text-indent", "letter-spacing", "word-spacing", "list-style-type", "list-style-position", "list-style-image", "visibility",
    "border-collapse", "border-spacing", "cursor", "color-scheme",
];

fn set_property(st: &mut Style, parent: &Style, name: &str, v: &[CV], ctx: &Ctx) {
    if let Some(kw) = single_ident(v) {
        match kw.as_str() {
            "inherit" => return copy_prop(st, parent, name),
            "initial" => return copy_prop(st, &Style::initial(), name),
            "unset" | "revert" | "revert-layer" => {
                return if INHERITED.contains(&name) { copy_prop(st, parent, name) } else { copy_prop(st, &Style::initial(), name) };
            }
            _ => {}
        }
    }
    let w = words(v);
    let first = match w.first() {
        Some(f) => *f,
        None => return,
    };
    let id = ident(first);
    let lp = |c: &CV| parse_lp(c, ctx);
    match name {
        "color" => {
            if let Some(c) = parse_color(first) {
                st.color = c.unwrap_or(parent.color);
            }
        }
        "background-color" => {
            if let Some(c) = parse_color(first) {
                st.background_color = c.unwrap_or(st.color);
            }
        }
        "background-image" => {
            st.background_image = url_of(first);
        }
        "background-repeat" => {
            if let Some(i) = id {
                st.background_repeat = match i.as_str() {
                    "no-repeat" => (false, false),
                    "repeat-x" => (true, false),
                    "repeat-y" => (false, true),
                    _ => (true, true),
                };
            }
        }
        "background-position" => {
            let comp = |c: &CV, horiz: bool| -> Option<LP> {
                match ident(c).as_deref() {
                    Some("left") | Some("top") => Some(LP::ZERO),
                    Some("center") => Some(LP::L { px: 0.0, pct: 50.0 }),
                    Some("right") | Some("bottom") => Some(LP::L { px: 0.0, pct: 100.0 }),
                    _ => {
                        let _ = horiz;
                        lp(c)
                    }
                }
            };
            let mut x = LP::L { px: 0.0, pct: 50.0 };
            let mut y = LP::L { px: 0.0, pct: 50.0 };
            if w.len() == 1 {
                match ident(first).as_deref() {
                    Some("top") | Some("bottom") => y = comp(first, false).unwrap_or(y),
                    _ => x = comp(first, true).unwrap_or(x),
                }
            } else if w.len() >= 2 {
                let (a, b) = (w[0], w[1]);
                let swap = matches!(ident(a).as_deref(), Some("top") | Some("bottom")) || matches!(ident(b).as_deref(), Some("left") | Some("right"));
                let (hx, vy) = if swap { (b, a) } else { (a, b) };
                x = comp(hx, true).unwrap_or(x);
                y = comp(vy, false).unwrap_or(y);
            }
            st.background_pos = (x, y);
        }
        "background-size" => {
            st.background_cover = 0;
            st.background_size = None;
            match id.as_deref() {
                Some("cover") => st.background_cover = 1,
                Some("contain") => st.background_cover = 2,
                _ => {
                    let a = lp(first).unwrap_or(LP::Auto);
                    let b = w.get(1).and_then(|c| lp(c)).unwrap_or(LP::Auto);
                    if !(a.is_auto() && b.is_auto()) {
                        st.background_size = Some((a, b));
                    }
                }
            }
        }
        "font-weight" => {
            let wgt = match first {
                CV::T(Tok::Number(n)) => Some(clampf(*n, 1.0, 1000.0) as u16),
                _ => match id.as_deref() {
                    Some("normal") => Some(400),
                    Some("bold") => Some(700),
                    Some("bolder") => Some(if parent.font_weight < 350 { 400 } else if parent.font_weight < 550 { 700 } else { 900 }),
                    Some("lighter") => Some(if parent.font_weight < 550 { 100 } else if parent.font_weight < 750 { 400 } else { 700 }),
                    _ => None,
                },
            };
            if let Some(x) = wgt {
                st.font_weight = x;
            }
        }
        "font-style" => {
            if let Some(i) = id {
                st.italic = i == "italic" || i == "oblique";
            }
        }
        "font-variant" | "font-variant-caps" => {
            if let Some(i) = id {
                st.small_caps = i == "small-caps" || i == "all-small-caps";
            }
        }
        "font-family" => {
            if let Some(f) = font_family_css(v) {
                st.font_family = f;
            }
        }
        "line-height" => match first {
            CV::T(Tok::Number(n)) => st.line_height = LineHeight::Number(*n),
            CV::T(Tok::Percentage(p)) => st.line_height = LineHeight::Px(st.font_size * p / 100.0),
            CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("normal") => st.line_height = LineHeight::Normal,
            c => {
                if let Some(l) = lp(c) {
                    st.line_height = LineHeight::Px(l.resolve(st.font_size));
                }
            }
        },
        "text-align" => {
            if let Some(i) = id {
                st.text_align = match i.as_str() {
                    "right" | "end" | "-webkit-right" | "-moz-right" => TextAlign::Right,
                    "center" | "-webkit-center" | "-moz-center" => TextAlign::Center,
                    "justify" => TextAlign::Justify,
                    _ => TextAlign::Left,
                };
            }
        }
        "text-transform" => {
            if let Some(i) = id {
                st.text_transform = match i.as_str() {
                    "uppercase" => TextTransform::Upper,
                    "lowercase" => TextTransform::Lower,
                    "capitalize" => TextTransform::Capitalize,
                    _ => TextTransform::None,
                };
            }
        }
        "white-space" | "white-space-collapse" | "text-wrap-mode" => {
            if let Some(i) = id {
                let ws = match i.as_str() {
                    "pre" => Some(WhiteSpace::Pre),
                    "nowrap" => Some(WhiteSpace::NoWrap),
                    "pre-wrap" | "break-spaces" => Some(WhiteSpace::PreWrap),
                    "pre-line" => Some(WhiteSpace::PreLine),
                    "normal" | "collapse" | "wrap" => Some(WhiteSpace::Normal),
                    "preserve" => Some(WhiteSpace::PreWrap),
                    _ => None,
                };
                if let Some(ws) = ws {
                    st.white_space = ws;
                }
            }
        }
        "text-indent" => {
            if let Some(l) = lp(first) {
                st.text_indent = l;
            }
        }
        "letter-spacing" => {
            if id.as_deref() == Some("normal") {
                st.letter_spacing = 0.0;
            } else if let Some(l) = lp(first) {
                st.letter_spacing = l.resolve(0.0);
            }
        }
        "word-spacing" => {
            if id.as_deref() == Some("normal") {
                st.word_spacing = 0.0;
            } else if let Some(l) = lp(first) {
                st.word_spacing = l.resolve(0.0);
            }
        }
        "list-style-type" => {
            st.list_style_type = match first {
                CV::T(Tok::Str(s)) => ListStyle::Str(s.clone()),
                _ => match id.as_deref() {
                    Some("none") => ListStyle::None,
                    Some("disc") => ListStyle::Disc,
                    Some("circle") => ListStyle::Circle,
                    Some("square") => ListStyle::Square,
                    Some("decimal") => ListStyle::Decimal,
                    Some("decimal-leading-zero") => ListStyle::DecimalLeadingZero,
                    Some("lower-alpha") | Some("lower-latin") => ListStyle::LowerAlpha,
                    Some("upper-alpha") | Some("upper-latin") => ListStyle::UpperAlpha,
                    Some("lower-roman") => ListStyle::LowerRoman,
                    Some("upper-roman") => ListStyle::UpperRoman,
                    Some("lower-greek") => ListStyle::LowerGreek,
                    Some(_) => ListStyle::Decimal,
                    None => return,
                },
            };
        }
        "list-style-position" => st.list_style_inside = id.as_deref() == Some("inside"),
        "list-style-image" => st.list_style_image = url_of(first),
        "visibility" => {
            if let Some(i) = id {
                st.visible = i == "visible";
            }
        }
        "border-collapse" => st.border_collapse = id.as_deref() == Some("collapse"),
        "border-spacing" => {
            if let Some(l) = lp(first) {
                st.border_spacing = l.resolve(0.0);
            }
        }
        "cursor" => st.cursor_pointer = id.as_deref() == Some("pointer"),
        "color-scheme" => st.color_scheme_dark = w.iter().any(|c| ident(c).as_deref() == Some("dark")),
        "display" => {
            let ids: Vec<String> = w.iter().filter_map(|c| ident(c)).collect();
            let has = |s: &str| ids.iter().any(|x| x == s);
            let inline_outer = has("inline");
            let d = if has("none") {
                Display::None
            } else if has("contents") {
                Display::Contents
            } else if has("list-item") {
                Display::ListItem
            } else if has("flex") || has("-webkit-box") || has("-webkit-flex") || has("-ms-flexbox") {
                if inline_outer { Display::InlineFlex } else { Display::Flex }
            } else if has("inline-flex") || has("-webkit-inline-box") || has("-webkit-inline-flex") {
                Display::InlineFlex
            } else if has("grid") {
                if inline_outer { Display::InlineGrid } else { Display::Grid }
            } else if has("inline-grid") {
                Display::InlineGrid
            } else if has("table") {
                if inline_outer { Display::InlineTable } else { Display::Table }
            } else if has("inline-table") {
                Display::InlineTable
            } else if has("inline-block") || (inline_outer && has("flow-root")) {
                Display::InlineBlock
            } else if has("inline") || has("ruby") || has("ruby-text") || has("ruby-base") {
                Display::Inline
            } else if has("block") || has("flow-root") || has("run-in") || has("flow") {
                Display::Block
            } else if has("table-row") {
                Display::TableRow
            } else if has("table-cell") {
                Display::TableCell
            } else if has("table-row-group") {
                Display::TableRowGroup
            } else if has("table-header-group") {
                Display::TableHeaderGroup
            } else if has("table-footer-group") {
                Display::TableFooterGroup
            } else if has("table-caption") {
                Display::TableCaption
            } else if has("table-column") {
                Display::TableColumn
            } else if has("table-column-group") {
                Display::TableColumnGroup
            } else {
                return;
            };
            st.display = d;
        }
        "position" => {
            if let Some(i) = id {
                st.position = match i.as_str() {
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    "fixed" => Position::Fixed,
                    "sticky" | "-webkit-sticky" => Position::Sticky,
                    _ => Position::Static,
                };
            }
        }
        "float" => {
            if let Some(i) = id {
                st.float = match i.as_str() {
                    "left" | "inline-start" => Float::Left,
                    "right" | "inline-end" => Float::Right,
                    _ => Float::None,
                };
            }
        }
        "clear" => {
            if let Some(i) = id {
                st.clear_both = i == "both";
                st.clear = match i.as_str() {
                    "left" | "inline-start" => Float::Left,
                    "right" | "inline-end" => Float::Right,
                    _ => Float::None,
                };
            }
        }
        "top" | "right" | "bottom" | "left" => {
            if let Some(l) = lp(first) {
                st.inset[side_index(name)] = l;
            }
        }
        "z-index" => {
            if let CV::T(Tok::Number(n)) = first {
                st.z_index = *n as i32;
            }
        }
        "text-decoration-line" => {
            let mut f = 0;
            for c in &w {
                match ident(c).as_deref() {
                    Some("underline") => f |= 1,
                    Some("overline") => f |= 2,
                    Some("line-through") => f |= 4,
                    _ => {}
                }
            }
            st.text_decoration = f;
        }
        "text-decoration-color" => {
            if let Some(c) = parse_color(first) {
                st.text_decoration_color = c;
            }
        }
        "vertical-align" => {
            st.vertical_align = match id.as_deref() {
                Some("baseline") => VAlign::Baseline,
                Some("top") => VAlign::Top,
                Some("middle") => VAlign::Middle,
                Some("bottom") => VAlign::Bottom,
                Some("sub") => VAlign::Sub,
                Some("super") => VAlign::Super,
                Some("text-top") => VAlign::TextTop,
                Some("text-bottom") => VAlign::TextBottom,
                _ => match lp(first) {
                    Some(l) => VAlign::Len(l.resolve(st.line_height_px())),
                    None => return,
                },
            };
        }
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "flex-basis" => {
            let val = match id.as_deref() {
                Some("none") if name.starts_with("max") => Some(LP::Auto),
                Some("auto") => Some(if name.starts_with("min") { LP::ZERO } else { LP::Auto }),
                Some("content") if name == "flex-basis" => Some(LP::Auto),
                Some("fit-content") | Some("max-content") | Some("min-content") | Some("-webkit-fit-content") | Some("-moz-fit-content")
                | Some("-webkit-max-content") | Some("-moz-max-content") => Some(if name.starts_with("min") { LP::ZERO } else { LP::Auto }),
                _ => lp(first).filter(|l| match l {
                    LP::L { px, pct } => *px >= 0.0 || *pct > 0.0,
                    _ => true,
                }),
            };
            if let Some(val) = val {
                match name {
                    "width" => st.width = val,
                    "height" => st.height = val,
                    "min-width" => st.min_width = val,
                    "min-height" => st.min_height = val,
                    "max-width" => st.max_width = val,
                    "max-height" => st.max_height = val,
                    _ => st.flex_basis = val,
                }
            }
        }
        "box-sizing" => st.border_box = id.as_deref() == Some("border-box"),
        "overflow" | "overflow-x" | "overflow-y" => {
            if let Some(i) = id {
                if name != "overflow-y" {
                    st.overflow_hidden = matches!(i.as_str(), "hidden" | "clip" | "auto" | "scroll");
                }
            }
        }
        "opacity" => {
            let o = match first {
                CV::T(Tok::Number(n)) => *n,
                CV::T(Tok::Percentage(p)) => p / 100.0,
                _ => return,
            };
            st.opacity = clampf(o, 0.0, 1.0);
        }
        "content" => st.content = parse_content(v),
        "border-radius" => {
            if let Some(l) = lp(first) {
                st.border_radius = l.resolve(0.0);
            }
        }
        "flex-direction" => {
            if let Some(i) = id {
                st.flex_row = i.starts_with("row");
                st.flex_reverse = i.ends_with("reverse");
            }
        }
        "flex-wrap" => st.flex_wrap = matches!(id.as_deref(), Some("wrap") | Some("wrap-reverse")),
        "justify-content" => {
            let ids: Vec<String> = w.iter().filter_map(|c| ident(c)).collect();
            let last = ids.last().cloned().unwrap_or_default();
            st.justify_content_explicit = !matches!(last.as_str(), "normal" | "stretch" | "");
            st.justify_content = match last.as_str() {
                "flex-end" | "end" | "right" => Justify::End,
                "center" => Justify::Center,
                "space-between" => Justify::SpaceBetween,
                "space-around" => Justify::SpaceAround,
                "space-evenly" => Justify::SpaceEvenly,
                _ => Justify::Start,
            };
        }
        "align-items" | "align-self" => {
            let ids: Vec<String> = w.iter().filter_map(|c| ident(c)).collect();
            let last = ids.last().cloned().unwrap_or_default();
            let a = match last.as_str() {
                "flex-start" | "start" | "self-start" => Some(AlignItems::Start),
                "flex-end" | "end" | "self-end" => Some(AlignItems::End),
                "center" => Some(AlignItems::Center),
                "baseline" => Some(AlignItems::Baseline),
                "stretch" | "normal" => Some(AlignItems::Stretch),
                _ => None,
            };
            if name == "align-items" {
                if let Some(a) = a {
                    st.align_items = a;
                }
            } else {
                st.align_self = if last == "auto" { None } else { a };
            }
        }
        "flex-grow" => {
            if let Some(n) = parse_number(first) {
                st.flex_grow = n.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Some(n) = parse_number(first) {
                st.flex_shrink = n.max(0.0);
            }
        }
        "order" => {
            if let CV::T(Tok::Number(n)) = first {
                st.order = *n as i32;
            }
        }
        "row-gap" | "column-gap" | "grid-row-gap" | "grid-column-gap" => {
            if id.as_deref() == Some("normal") {
                return;
            }
            if let Some(l) = lp(first) {
                let v = l.resolve(0.0);
                if name.contains("row") {
                    st.row_gap = v;
                } else {
                    st.column_gap = v;
                }
            }
        }
        "box-shadow" => st.box_shadow = id.as_deref() != Some("none"),
        "grid-template-columns" => {
            if let Some(t) = parse_track_list(v, ctx) {
                st.grid_cols = t;
            }
        }
        "grid-template-rows" => {
            if let Some(t) = parse_track_list(v, ctx) {
                st.grid_rows = t;
            }
        }
        "grid-auto-rows" | "grid-auto-columns" => {
            let t = parse_track_list(v, ctx).and_then(|l| l.into_iter().find_map(|d| if let TrackDef::Track(t) = d { Some(t) } else { None }));
            if name == "grid-auto-rows" { st.grid_auto_rows = t } else { st.grid_auto_cols = t }
        }
        "grid-auto-flow" => st.grid_flow_column = w.iter().any(|c| ident(c).as_deref() == Some("column")),
        "grid-template-areas" => {
            st.grid_areas = w
                .iter()
                .filter_map(|c| if let CV::T(Tok::Str(s)) = c { Some(s.split_ascii_whitespace().map(|x| if x.chars().all(|c| c == '.') { String::new() } else { x.to_string() }).collect()) } else { None })
                .collect();
        }
        "grid-template" => {
            // only the common "areas + rows / columns" forms: take the strings and the part after '/'
            let parts: Vec<&[CV]> = v.splitn(2, |c| matches!(c, CV::T(Tok::Delim('/')))).collect();
            let strings: Vec<Vec<String>> = words(parts[0]).iter().filter_map(|c| if let CV::T(Tok::Str(s)) = c { Some(s.split_ascii_whitespace().map(|x| if x.chars().all(|c| c == '.') { String::new() } else { x.to_string() }).collect()) } else { None }).collect();
            if !strings.is_empty() {
                st.grid_areas = strings;
            } else if let Some(t) = parse_track_list(parts[0], ctx) {
                st.grid_rows = t;
            }
            if let Some(cols) = parts.get(1).and_then(|p| parse_track_list(p, ctx)) {
                st.grid_cols = cols;
            }
        }
        "grid-column" | "grid-row" => {
            let mut it = v.splitn(2, |c| matches!(c, CV::T(Tok::Delim('/'))));
            let a = parse_grid_line(it.next().unwrap_or(&[]));
            let b = it.next().map(parse_grid_line).unwrap_or(match &a {
                GridLine::Name(n) => GridLine::Name(n.clone()),
                _ => GridLine::Auto,
            });
            if name == "grid-column" { st.grid_col = (a, b) } else { st.grid_row = (a, b) }
        }
        "grid-column-start" => st.grid_col.0 = parse_grid_line(v),
        "grid-column-end" => st.grid_col.1 = parse_grid_line(v),
        "grid-row-start" => st.grid_row.0 = parse_grid_line(v),
        "grid-row-end" => st.grid_row.1 = parse_grid_line(v),
        "grid-area" => {
            let parts: Vec<&[CV]> = v.split(|c| matches!(c, CV::T(Tok::Delim('/')))).collect();
            if parts.len() == 1 {
                if let GridLine::Name(n) = parse_grid_line(parts[0]) {
                    st.grid_area = Some(n);
                    return;
                }
            }
            let g = |i: usize| parts.get(i).map(|p| parse_grid_line(p)).unwrap_or(GridLine::Auto);
            st.grid_area = None;
            st.grid_row = (g(0), g(2));
            st.grid_col = (g(1), g(3));
        }
        "justify-items" | "justify-self" => {
            let ids: Vec<String> = w.iter().filter_map(|c| ident(c)).collect();
            let last = ids.last().cloned().unwrap_or_default();
            let a = match last.as_str() {
                "start" | "flex-start" | "self-start" | "left" => Some(AlignItems::Start),
                "end" | "flex-end" | "self-end" | "right" => Some(AlignItems::End),
                "center" => Some(AlignItems::Center),
                "stretch" | "normal" => Some(AlignItems::Stretch),
                _ => None,
            };
            if name == "justify-items" {
                if let Some(a) = a {
                    st.justify_items = a;
                }
            } else {
                st.justify_self = a;
            }
        }
        _ => {
            // side longhands
            if let Some(rest) = name.strip_prefix("margin-") {
                if SIDES.contains(&rest) {
                    if let Some(l) = lp(first) {
                        st.margin[side_index(rest)] = l;
                    }
                }
            } else if let Some(rest) = name.strip_prefix("padding-") {
                if SIDES.contains(&rest) {
                    if let Some(l) = lp(first) {
                        if !l.is_auto() {
                            st.padding[side_index(rest)] = l;
                        }
                    }
                }
            } else if let Some(rest) = name.strip_prefix("border-") {
                let mut it = rest.splitn(2, '-');
                let side = it.next().unwrap_or("");
                let prop = it.next().unwrap_or("");
                if !SIDES.contains(&side) {
                    return;
                }
                let i = side_index(side);
                match prop {
                    "width" => {
                        let wv = match id.as_deref() {
                            Some("thin") => Some(1.0),
                            Some("medium") => Some(3.0),
                            Some("thick") => Some(5.0),
                            _ => lp(first).map(|l| l.resolve(0.0)),
                        };
                        if let Some(x) = wv {
                            if x >= 0.0 {
                                // Browsers snap thin borders to at least one device pixel.
                                st.border_width[i] = if x > 0.0 && x < 1.0 { 1.0 } else { x };
                            }
                        }
                    }
                    "style" => {
                        if let Some(s) = id.as_deref().and_then(border_style_kw) {
                            st.border_style[i] = s;
                        }
                    }
                    "color" => {
                        if let Some(c) = parse_color(first) {
                            st.border_color[i] = c;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

// --------------------------------------------------------- grid value parsing

fn parse_track_size(c: &CV, ctx: &Ctx) -> Option<TrackSize> {
    Some(match c {
        CV::T(Tok::Dimension(n, u)) if u == "fr" => TrackSize::Fr(n.max(0.0)),
        CV::T(Tok::Ident(i)) => match i.to_ascii_lowercase().as_str() {
            "auto" => TrackSize::Auto,
            "min-content" => TrackSize::MinContent,
            "max-content" => TrackSize::MaxContent,
            _ => return None,
        },
        CV::Func(f, args) if f == "minmax" => {
            let parts: Vec<Vec<&CV>> = args.split(|a| matches!(a, CV::T(Tok::Comma))).map(skip_ws).collect();
            if parts.len() != 2 || parts[0].len() != 1 || parts[1].len() != 1 {
                return None;
            }
            TrackSize::MinMax(alloc::boxed::Box::new(parse_track_size(parts[0][0], ctx)?), alloc::boxed::Box::new(parse_track_size(parts[1][0], ctx)?))
        }
        CV::Func(f, args) if f == "fit-content" => TrackSize::FitContent(skip_ws(args).first().and_then(|a| parse_lp(a, ctx))?),
        c => TrackSize::Len(parse_lp(c, ctx).filter(|l| !l.is_auto())?),
    })
}

/// <track-list> | <auto-track-list> (CSS Grid 1 §7.2), line names ignored.
fn parse_track_list(v: &[CV], ctx: &Ctx) -> Option<Vec<TrackDef>> {
    let mut out = Vec::new();
    for c in words(v) {
        match c {
            CV::Block('[', _) => {}
            CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("none") => return Some(Vec::new()),
            CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("subgrid") || i.eq_ignore_ascii_case("masonry") => return None,
            CV::Func(f, args) if f == "repeat" => {
                let mut parts = args.splitn(2, |a| matches!(a, CV::T(Tok::Comma)));
                let count = skip_ws(parts.next().unwrap_or(&[]));
                let tracks: Vec<TrackSize> = words(parts.next().unwrap_or(&[])).into_iter().filter(|t| !matches!(t, CV::Block('[', _))).map(|t| parse_track_size(t, ctx)).collect::<Option<Vec<_>>>()?;
                if tracks.is_empty() {
                    return None;
                }
                match count.first() {
                    Some(CV::T(Tok::Number(n))) => {
                        for _ in 0..(*n as usize).clamp(1, 1000) {
                            out.extend(tracks.iter().cloned().map(TrackDef::Track));
                        }
                    }
                    Some(CV::T(Tok::Ident(i))) if i.eq_ignore_ascii_case("auto-fill") || i.eq_ignore_ascii_case("auto-fit") => {
                        out.push(TrackDef::AutoRepeat { fit: i.eq_ignore_ascii_case("auto-fit"), tracks });
                    }
                    _ => return None,
                }
            }
            c => out.push(TrackDef::Track(parse_track_size(c, ctx)?)),
        }
    }
    Some(out)
}

fn parse_grid_line(v: &[CV]) -> GridLine {
    let w = words(v);
    let mut span = false;
    let mut num: Option<i32> = None;
    let mut name: Option<String> = None;
    for c in &w {
        match c {
            CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("span") => span = true,
            CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("auto") => return GridLine::Auto,
            CV::T(Tok::Ident(i)) => name = Some(i.clone()),
            CV::T(Tok::Number(n)) => num = Some(*n as i32),
            _ => {}
        }
    }
    match (span, num, name) {
        (true, Some(n), _) => GridLine::Span(n.max(1) as u32),
        (true, None, _) => GridLine::Span(1),
        (false, Some(n), _) if n != 0 => GridLine::Line(n),
        (false, None, Some(n)) => GridLine::Name(n),
        _ => GridLine::Auto,
    }
}

// --------------------------------------------------------- presentational hints

/// HTML legacy colour value parsing (simplified "rules for parsing a legacy colour value").
fn legacy_color(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if NAMED_COLORS.binary_search_by(|(k, _)| (*k).cmp(t.to_ascii_lowercase().as_str())).is_ok() {
        return Some(t.to_string());
    }
    let h = t.trim_start_matches('#');
    let mut digits: String = h.chars().map(|c| if c.is_ascii_hexdigit() { c } else { '0' }).collect();
    if digits.is_empty() {
        return None;
    }
    if t.starts_with('#') && digits.len() == 3 {
        return Some(format!("#{}", digits));
    }
    while digits.len() % 3 != 0 {
        digits.push('0');
    }
    let l = digits.len() / 3;
    let comp = |i: usize| -> String {
        let s = &digits[i * l..(i + 1) * l];
        let s = if s.len() > 8 { &s[s.len() - 8..] } else { s };
        let s = if s.len() > 2 { &s[..2] } else { s };
        if s.len() == 1 { format!("0{}", s) } else { s.to_string() }
    };
    Some(format!("#{}{}{}", comp(0), comp(1), comp(2)))
}

fn dim_attr(v: &str) -> Option<String> {
    let t = v.trim();
    let num: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    if num.is_empty() {
        return None;
    }
    if t[num.len()..].starts_with('%') {
        Some(format!("{}%", num))
    } else {
        Some(format!("{}px", num))
    }
}

fn presentational_hints(dom: &Dom, el: NodeId) -> Vec<Declaration> {
    let e = dom.elem(el).unwrap();
    let mut css = String::new();
    let mut add = |s: String| {
        css.push_str(&s);
        css.push(';');
    };
    let name = e.name.as_str();
    if let Some(c) = e.attr("bgcolor").and_then(legacy_color) {
        add(format!("background-color:{}", c));
    }
    if let Some(bg) = e.attr("background") {
        add(format!("background-image:url(\"{}\")", bg.replace('"', "%22")));
    }
    match name {
        "body" => {
            if let Some(c) = e.attr("text").and_then(legacy_color) {
                add(format!("color:{}", c));
            }
            for (a, p) in [("marginwidth", "margin-left"), ("marginwidth", "margin-right"), ("leftmargin", "margin-left"), ("topmargin", "margin-top"), ("marginheight", "margin-top"), ("marginheight", "margin-bottom")] {
                if let Some(d) = e.attr(a).and_then(dim_attr) {
                    add(format!("{}:{}", p, d));
                }
            }
        }
        "font" => {
            if let Some(c) = e.attr("color").and_then(legacy_color) {
                add(format!("color:{}", c));
            }
            if let Some(f) = e.attr("face") {
                add(format!("font-family:{}", f));
            }
            if let Some(s) = e.attr("size") {
                let s = s.trim();
                let n: i32 = s.trim_start_matches(|c| c == '+' || c == '-').parse().unwrap_or(3);
                let v = if s.starts_with('+') { 3 + n } else if s.starts_with('-') { 3 - n } else { n };
                let px = match v.clamp(1, 7) {
                    1 => "x-small",
                    2 => "small",
                    3 => "medium",
                    4 => "large",
                    5 => "x-large",
                    6 => "xx-large",
                    _ => "xxx-large",
                };
                add(format!("font-size:{}", px));
            }
        }
        "table" => {
            if let Some(w) = e.attr("width").and_then(dim_attr) {
                add(format!("width:{}", w));
            }
            if let Some(h) = e.attr("height").and_then(dim_attr) {
                add(format!("height:{}", h));
            }
            if let Some(cs) = e.attr("cellspacing").and_then(dim_attr) {
                add(format!("border-spacing:{}", cs));
            }
            if let Some(b) = e.attr("border") {
                let n: f32 = b.trim().parse().unwrap_or(1.0);
                if n > 0.0 {
                    add(format!("border:{}px outset gray", n));
                }
            }
            match e.attr("align").map(|a| a.to_ascii_lowercase()).as_deref() {
                Some("center") => add("margin-left:auto;margin-right:auto".into()),
                Some("left") => add("float:left".into()),
                Some("right") => add("float:right".into()),
                _ => {}
            }
        }
        "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" => {
            if name == "td" || name == "th" {
                if let Some(w) = e.attr("width").and_then(dim_attr) {
                    add(format!("width:{}", w));
                }
                if e.attr("nowrap").is_some() {
                    add("white-space:nowrap".into());
                }
                if let Some(t) = dom.ancestor(el, "table") {
                    let te = dom.elem(t).unwrap();
                    if let Some(p) = te.attr("cellpadding").and_then(dim_attr) {
                        add(format!("padding:{}", p));
                    }
                    if let Some(b) = te.attr("border") {
                        if b.trim().parse::<f32>().unwrap_or(1.0) > 0.0 {
                            add("border:1px inset gray".into());
                        }
                    }
                }
            }
            if let Some(h) = e.attr("height").and_then(dim_attr) {
                add(format!("height:{}", h));
            }
            if let Some(a) = e.attr("align") {
                let a = a.to_ascii_lowercase();
                if matches!(a.as_str(), "left" | "right" | "center" | "justify") {
                    add(format!("text-align:{}", a));
                }
            }
            if let Some(v) = e.attr("valign") {
                let v = v.to_ascii_lowercase();
                if matches!(v.as_str(), "top" | "middle" | "bottom" | "baseline") {
                    add(format!("vertical-align:{}", v));
                }
            }
        }
        "img" | "iframe" | "video" | "canvas" | "embed" | "object" | "svg" | "input" => {
            if name != "input" || e.attr("type").map(|t| t.eq_ignore_ascii_case("image")).unwrap_or(false) {
                if let Some(w) = e.attr("width").and_then(dim_attr) {
                    add(format!("width:{}", w));
                }
                if let Some(h) = e.attr("height").and_then(dim_attr) {
                    add(format!("height:{}", h));
                }
            }
            if name == "img" {
                if let Some(b) = e.attr("border") {
                    if let Some(d) = dim_attr(b) {
                        add(format!("border:{} solid", d));
                    }
                }
                match e.attr("align").map(|a| a.to_ascii_lowercase()).as_deref() {
                    Some("left") => add("float:left".into()),
                    Some("right") => add("float:right".into()),
                    Some("middle") | Some("center") | Some("absmiddle") => add("vertical-align:middle".into()),
                    Some("top") => add("vertical-align:top".into()),
                    _ => {}
                }
                if let Some(h) = e.attr("hspace").and_then(dim_attr) {
                    add(format!("margin-left:{0};margin-right:{0}", h));
                }
                if let Some(v) = e.attr("vspace").and_then(dim_attr) {
                    add(format!("margin-top:{0};margin-bottom:{0}", v));
                }
            }
        }
        "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "caption" | "legend" => {
            if let Some(a) = e.attr("align") {
                let a = a.to_ascii_lowercase();
                if matches!(a.as_str(), "left" | "right" | "center" | "justify") {
                    add(format!("text-align:{}", a));
                }
            }
        }
        "hr" => {
            if let Some(w) = e.attr("width").and_then(dim_attr) {
                add(format!("width:{}", w));
            }
            if let Some(s) = e.attr("size").and_then(dim_attr) {
                add(format!("height:{};border-width:0", s));
                add("background-color:gray".into());
            }
            if let Some(c) = e.attr("color").and_then(legacy_color) {
                add(format!("background-color:{0};border-color:{0}", c));
            }
            if e.attr("noshade").is_some() {
                add("border-style:solid;background-color:gray".into());
            }
            match e.attr("align").map(|a| a.to_ascii_lowercase()).as_deref() {
                Some("left") => add("margin-left:0".into()),
                Some("right") => add("margin-right:0".into()),
                _ => {}
            }
        }
        "ol" | "ul" | "li" => {
            if let Some(t) = e.attr("type") {
                let s = match t.trim() {
                    "1" => "decimal",
                    "a" => "lower-alpha",
                    "A" => "upper-alpha",
                    "i" => "lower-roman",
                    "I" => "upper-roman",
                    x => match x.to_ascii_lowercase().as_str() {
                        "disc" => "disc",
                        "circle" => "circle",
                        "square" => "square",
                        _ => "",
                    },
                };
                if !s.is_empty() {
                    add(format!("list-style-type:{}", s));
                }
            }
        }
        "textarea" => {
            let cols: f32 = e.attr("cols").and_then(|c| c.trim().parse().ok()).unwrap_or(20.0);
            let rows: f32 = e.attr("rows").and_then(|c| c.trim().parse().ok()).unwrap_or(2.0);
            add(format!("width:{}ch;height:{}em", cols, rows * 1.2));
        }
        _ => {}
    }
    if name == "input" {
        if let Some(s) = e.attr("size").and_then(|s| s.trim().parse::<f32>().ok()) {
            add(format!("width:{}ch", s.max(1.0)));
        }
    }
    if e.attr("hidden").is_some() {
        add("display:none".into());
    }
    if css.is_empty() {
        return Vec::new();
    }
    parse_inline_style(&css)
}

/// Applied on top of UA_CSS when the user prefers dark and the page opts in
/// via `color-scheme` (CSS Color Adjust 1).
pub const UA_DARK_CSS: &str = r#"
html { color: #e8e6e3; background-color: #121212; }
a:link { color: #8ab4f8; }
a:visited { color: #c58af9; }
input, textarea, select, button { color: #e8e6e3; }
input, textarea { background-color: #1e1e1e; border-color: #555; }
button, input[type=submit i], input[type=button i], input[type=reset i], select { background-color: #2d2d2d; border-color: #555; }
hr { color: #555; }
mark { background-color: #8a7a00; color: #fff; }
"#;

pub const UA_CSS: &str = r#"
html, address, blockquote, body, center, dialog, div, figure, figcaption, footer, form, header, hr, legend, listing, main, p, plaintext, pre, search, xmp, details, summary, article, aside, h1, h2, h3, h4, h5, h6, hgroup, nav, section, dir, dd, dl, dt, menu, ol, ul, fieldset, optgroup, frameset, frame { display: block; }
head, script, style, link, meta, title, base, template, datalist, noembed, noframes, param, rp, area, [hidden], input[type=hidden i], dialog:not([open]), source, track, map { display: none; }
iframe, canvas, video, audio, object, embed { display: inline-block; }
body { margin: 8px; }
p, dl, multicol { margin-top: 1em; margin-bottom: 1em; }
dd { margin-left: 40px; }
blockquote, figure { margin: 1em 40px; }
address { font-style: italic; }
listing, plaintext, pre, xmp { font-family: monospace; white-space: pre; margin-top: 1em; margin-bottom: 1em; }
dialog { position: absolute; left: 0; right: 0; margin: auto; border: solid; padding: 1em; background: white; color: black; }
h1 { margin: 0.67em 0; font-size: 2em; }
h2 { margin: 0.83em 0; font-size: 1.5em; }
h3 { margin: 1em 0; font-size: 1.17em; }
h4 { margin: 1.33em 0; font-size: 1em; }
h5 { margin: 1.67em 0; font-size: 0.83em; }
h6 { margin: 2.33em 0; font-size: 0.67em; }
h1, h2, h3, h4, h5, h6, b, strong, th, dt { font-weight: bold; }
article h1, aside h1, nav h1, section h1 { margin: 0.83em 0; font-size: 1.5em; }
dir, menu, ol, ul { margin-top: 1em; margin-bottom: 1em; padding-left: 40px; }
ol ol, ol ul, ul ol, ul ul, ol menu, ul menu, menu ol, menu ul, dir ul, ul dir { margin-top: 0; margin-bottom: 0; }
ul ul, ol ul { list-style-type: circle; }
ol ol ul, ol ul ul, ul ol ul, ul ul ul { list-style-type: square; }
li { display: list-item; }
ol { list-style-type: decimal; }
table { display: table; border-spacing: 2px; border-collapse: separate; box-sizing: border-box; text-indent: initial; }
caption { display: table-caption; text-align: center; }
colgroup { display: table-column-group; }
col { display: table-column; }
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
tr { display: table-row; vertical-align: inherit; }
td, th { display: table-cell; vertical-align: inherit; padding: 1px; }
th { text-align: center; }
table > tr { vertical-align: middle; }
hr { color: gray; border-style: inset; border-width: 1px; margin: 0.5em auto; overflow: hidden; }
fieldset { margin-left: 2px; margin-right: 2px; border: groove 2px ThreeDFace; padding: 0.35em 0.75em 0.625em; }
legend { padding-left: 2px; padding-right: 2px; }
a:link { color: #0000EE; text-decoration: underline; cursor: pointer; }
a:visited { color: #551A8B; }
abbr[title], acronym[title] { text-decoration: dotted underline; }
cite, dfn, em, i, var { font-style: italic; }
code, kbd, samp, tt { font-family: monospace; }
small { font-size: smaller; }
big { font-size: larger; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
s, strike, del { text-decoration: line-through; }
u, ins { text-decoration: underline; }
mark { background-color: yellow; color: black; }
center { text-align: center; }
nobr { white-space: nowrap; }
q::before { content: open-quote; }
q::after { content: close-quote; }
br { display: inline; }
img { display: inline; }
input, select, button, textarea { display: inline-block; font: 13.333px sans-serif; color: black; }
input, textarea { border: 2px inset #e8e8e8; background-color: white; padding: 1px 2px; }
input[type=checkbox i], input[type=radio i] { border: 1px solid #767676; padding: 0; margin: 3px 3px 3px 4px; }
input[type=radio i] { border-radius: 7px; }
button, input[type=submit i], input[type=button i], input[type=reset i], select { border: 2px outset #e0e0e0; background-color: #efefef; padding: 1px 6px; }
textarea { white-space: pre-wrap; font-family: monospace; }
summary { display: block; }
details:not([open]) > :not(summary) { display: none; }
ruby { display: ruby; }
rt { font-size: 50%; }
"#;
