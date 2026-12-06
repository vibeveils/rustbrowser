//! Fonts for the native shell: resolves the engine's CSS font strings
//! (`italic 600 16px "Source Sans 3", sans-serif`) to system or web fonts,
//! measures text (advances + kerning) and rasterises glyphs into a cache.

use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub italic: bool,
    pub weight: u16,
    pub size: f32,
    pub families: Vec<String>,
}

/// Parse the font shorthand the engine produces.
pub fn parse_spec(css: &str) -> FontSpec {
    let mut italic = false;
    let mut weight = 400;
    let mut size = 16.0;
    let mut rest = css.trim();
    loop {
        let (tok, tail) = match rest.find(' ') {
            Some(i) => (&rest[..i], rest[i + 1..].trim_start()),
            None => (rest, ""),
        };
        if tok == "italic" || tok == "oblique" {
            italic = true;
        } else if tok == "small-caps" {
        } else if let Ok(w) = tok.parse::<u16>() {
            weight = w;
        } else if let Some(px) = tok.strip_suffix("px") {
            size = px.parse().unwrap_or(16.0);
            rest = tail;
            break;
        } else {
            break;
        }
        rest = tail;
        if rest.is_empty() {
            break;
        }
    }
    let families = rest.split(',').map(|f| f.trim().trim_matches('"').trim_matches('\'').to_string()).filter(|f| !f.is_empty()).collect();
    FontSpec { italic, weight, size, families }
}

struct WebFace {
    weight: (u16, u16),
    italic: bool,
    key: u32,
}

/// A resolved face: index into `Fonts::faces`.
type FaceIdx = usize;

pub struct GlyphBitmap {
    pub w: u32,
    pub h: u32,
    pub left: i32,
    pub top: i32,
    pub data: Vec<u8>,
}

pub struct PlacedGlyph {
    pub face: FaceIdx,
    pub glyph: GlyphId,
    pub x: f32,
}

pub struct Fonts {
    db: fontdb::Database,
    faces: Vec<FontArc>,
    by_db_id: HashMap<fontdb::ID, FaceIdx>,
    web: HashMap<String, Vec<WebFace>>,
    resolve_cache: HashMap<String, FaceIdx>,
    fallback: Vec<FaceIdx>,
    fallback_loaded: bool,
    char_fallback: HashMap<(FaceIdx, char), FaceIdx>,
    glyphs: HashMap<(FaceIdx, u16, u32, u8), Arc<GlyphBitmap>>,
    generic: HashMap<&'static str, String>,
}

const SANS: &[&str] = &["Arial", "Helvetica", "Liberation Sans", "DejaVu Sans", "Noto Sans", "FreeSans", "Segoe UI", "Roboto"];
const SERIF: &[&str] = &["Times New Roman", "Times", "Liberation Serif", "DejaVu Serif", "Noto Serif", "FreeSerif", "Georgia"];
const MONO: &[&str] = &["Courier New", "Liberation Mono", "DejaVu Sans Mono", "Noto Sans Mono", "Menlo", "Consolas", "FreeMono"];
const UI: &[&str] = &["Segoe UI", "SF Pro Text", ".AppleSystemUIFont", "Helvetica Neue", "Ubuntu", "Cantarell", "Noto Sans", "DejaVu Sans", "Liberation Sans", "Arial"];
const FALLBACKS: &[&str] = &[
    "DejaVu Sans", "Noto Sans", "Segoe UI Symbol", "Noto Sans Symbols", "Noto Sans Symbols2", "Noto Sans CJK SC", "Noto Sans CJK JP",
    "Microsoft YaHei", "PingFang SC", "Apple Symbols", "Arial Unicode MS", "FreeSans", "FreeSerif", "Noto Sans Math", "Segoe UI Emoji",
];

impl Fonts {
    pub fn new() -> Fonts {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let mut generic = HashMap::new();
        let has = |db: &fontdb::Database, n: &str| db.faces().any(|f| f.families.iter().any(|(name, _)| name.eq_ignore_ascii_case(n)));
        for (key, list) in [("sans-serif", SANS), ("serif", SERIF), ("monospace", MONO), ("system-ui", UI)] {
            if let Some(n) = list.iter().find(|n| has(&db, n)) {
                generic.insert(key, n.to_string());
            }
        }
        if let Some(s) = generic.get("sans-serif").cloned() {
            generic.entry("system-ui").or_insert(s.clone());
            generic.entry("serif").or_insert(s.clone());
            generic.entry("monospace").or_insert(s.clone());
            generic.insert("cursive", s.clone());
            generic.insert("fantasy", s);
        }
        Fonts {
            db,
            faces: Vec::new(),
            by_db_id: HashMap::new(),
            web: HashMap::new(),
            resolve_cache: HashMap::new(),
            fallback: Vec::new(),
            fallback_loaded: false,
            char_fallback: HashMap::new(),
            glyphs: HashMap::new(),
            generic,
        }
    }

    fn load_db(&mut self, id: fontdb::ID) -> Option<FaceIdx> {
        if let Some(i) = self.by_db_id.get(&id) {
            return Some(*i);
        }
        let font = self.db.with_face_data(id, |data, index| ab_glyph::FontVec::try_from_vec_and_index(data.to_vec(), index).ok())??;
        self.faces.push(FontArc::new(font));
        let i = self.faces.len() - 1;
        self.by_db_id.insert(id, i);
        Some(i)
    }

    /// Register a web font (@font-face) under its CSS family name.
    pub fn add_web_font(&mut self, family: &str, weight: &str, style: &str, data: Vec<u8>) -> bool {
        let data = if data.starts_with(b"wOFF") { match woff_to_sfnt(&data) { Some(d) => d, None => return false } } else { data };
        let font = match ab_glyph::FontVec::try_from_vec(data) {
            Ok(f) => f,
            Err(_) => return false,
        };
        self.faces.push(FontArc::new(font));
        let key = (self.faces.len() - 1) as u32;
        let nums: Vec<u16> = weight.split_whitespace().filter_map(|w| match w {
            "normal" => Some(400),
            "bold" => Some(700),
            w => w.parse().ok(),
        }).collect();
        let range = match nums.as_slice() {
            [a, b] => (*a, *b),
            [a] => (*a, *a),
            _ => (400, 400),
        };
        self.web.entry(family.to_ascii_lowercase()).or_default().push(WebFace { weight: range, italic: style.contains("italic") || style.contains("oblique"), key });
        self.resolve_cache.clear();
        self.char_fallback.clear();
        true
    }

    /// The primary face for a CSS font string.
    pub fn resolve(&mut self, css: &str) -> (FaceIdx, f32) {
        let spec = parse_spec(css);
        let key = format!("{}|{}|{}", spec.italic, spec.weight, spec.families.join(","));
        if let Some(i) = self.resolve_cache.get(&key) {
            return (*i, spec.size);
        }
        let mut found = None;
        for fam in &spec.families {
            let lower = fam.to_ascii_lowercase();
            if let Some(list) = self.web.get(&lower) {
                // CSS Fonts §5.2 style matching, simplified: italic first, then nearest weight
                let best = list
                    .iter()
                    .min_by_key(|f| {
                        let wd = if spec.weight < f.weight.0 { f.weight.0 - spec.weight } else if spec.weight > f.weight.1 { spec.weight - f.weight.1 } else { 0 };
                        (f.italic != spec.italic) as u32 * 10000 + wd as u32
                    })
                    .map(|f| f.key as usize);
                if best.is_some() {
                    found = best;
                    break;
                }
            }
            let name = self.generic.get(lower.as_str()).cloned().unwrap_or_else(|| fam.clone());
            let families = [fontdb::Family::Name(&name)];
            let q = fontdb::Query {
                families: &families,
                weight: fontdb::Weight(spec.weight),
                stretch: fontdb::Stretch::Normal,
                style: if spec.italic { fontdb::Style::Italic } else { fontdb::Style::Normal },
            };
            if let Some(id) = self.db.query(&q) {
                found = self.load_db(id);
                if found.is_some() {
                    break;
                }
            }
        }
        let idx = match found {
            Some(i) => i,
            None => {
                let name = self.generic.get("sans-serif").cloned().unwrap_or_else(|| "DejaVu Sans".into());
                let families = [fontdb::Family::Name(&name), fontdb::Family::SansSerif];
                let q = fontdb::Query { families: &families, weight: fontdb::Weight(spec.weight), stretch: fontdb::Stretch::Normal, style: if spec.italic { fontdb::Style::Italic } else { fontdb::Style::Normal } };
                let id = self.db.query(&q).or_else(|| self.db.faces().next().map(|f| f.id));
                id.and_then(|id| self.load_db(id)).unwrap_or(0)
            }
        };
        self.resolve_cache.insert(key, idx);
        (idx, spec.size)
    }

    fn ensure_fallbacks(&mut self) {
        if self.fallback_loaded {
            return;
        }
        self.fallback_loaded = true;
        for name in FALLBACKS {
            let families = [fontdb::Family::Name(name)];
            let q = fontdb::Query { families: &families, ..Default::default() };
            if let Some(id) = self.db.query(&q) {
                if let Some(i) = self.load_db(id) {
                    self.fallback.push(i);
                }
            }
        }
    }

    /// Face that has a glyph for `c`, starting with `primary`.
    fn face_for(&mut self, primary: FaceIdx, c: char) -> FaceIdx {
        if self.faces.is_empty() {
            return 0;
        }
        if self.faces[primary].glyph_id(c).0 != 0 || c.is_control() {
            return primary;
        }
        if let Some(f) = self.char_fallback.get(&(primary, c)) {
            return *f;
        }
        self.ensure_fallbacks();
        let f = self.fallback.iter().copied().find(|&f| self.faces[f].glyph_id(c).0 != 0).unwrap_or(primary);
        self.char_fallback.insert((primary, c), f);
        f
    }

    /// px scale for a CSS font-size (em) on a face.
    fn px_scale(&self, face: FaceIdx, size: f32) -> PxScale {
        let f = &self.faces[face];
        let upem = f.units_per_em().unwrap_or(1000.0);
        PxScale::from(size * f.height_unscaled() / upem)
    }

    /// Lay out a run of text: glyphs with x offsets, and the total advance.
    pub fn shape(&mut self, css: &str, text: &str, letter_spacing: f32) -> (Vec<PlacedGlyph>, f32) {
        if self.faces.is_empty() && self.db.len() == 0 {
            return (Vec::new(), text.chars().count() as f32 * 8.0);
        }
        let (primary, size) = self.resolve(css);
        let mut out = Vec::with_capacity(text.len());
        let mut x = 0.0f32;
        let mut prev: Option<(FaceIdx, GlyphId)> = None;
        for c in text.chars() {
            let c2 = if c == '\u{a0}' { ' ' } else { c };
            let face = self.face_for(primary, c2);
            let scale = self.px_scale(face, size);
            let sf = self.faces[face].as_scaled(scale);
            let g = sf.glyph_id(c2);
            if let Some((pf, pg)) = prev {
                if pf == face {
                    x += sf.kern(pg, g);
                }
            }
            out.push(PlacedGlyph { face, glyph: g, x });
            x += sf.h_advance(g) + letter_spacing;
            prev = Some((face, g));
        }
        (out, x)
    }

    pub fn measure(&mut self, css: &str, text: &str) -> f32 {
        self.shape(css, text, 0.0).1
    }

    /// (ascent, descent) in px for the primary face.
    pub fn metrics(&mut self, css: &str) -> (f32, f32) {
        if self.db.len() == 0 && self.faces.is_empty() {
            let s = parse_spec(css).size;
            return (s * 0.9, s * 0.25);
        }
        let (face, size) = self.resolve(css);
        let sf = self.faces[face].as_scaled(self.px_scale(face, size));
        (sf.ascent(), -sf.descent())
    }

    /// Rasterised coverage for one glyph at a physical pixel size and
    /// quarter-pixel horizontal offset.
    pub fn glyph(&mut self, face: FaceIdx, glyph: GlyphId, size_px: f32, subpx: u8) -> Option<Arc<GlyphBitmap>> {
        let key = (face, glyph.0, (size_px * 4.0) as u32, subpx);
        if let Some(g) = self.glyphs.get(&key) {
            return Some(g.clone());
        }
        let scale = self.px_scale(face, size_px);
        let g = glyph.with_scale_and_position(scale, ab_glyph::point(subpx as f32 / 4.0, 0.0));
        let outlined = self.faces[face].outline_glyph(g)?;
        let b = outlined.px_bounds();
        let (w, h) = (b.width() as u32, b.height() as u32);
        let mut data = vec![0u8; (w * h) as usize];
        outlined.draw(|x, y, c| {
            let i = (y * w + x) as usize;
            if i < data.len() {
                data[i] = (c.clamp(0.0, 1.0) * 255.0) as u8;
            }
        });
        if self.glyphs.len() > 20000 {
            self.glyphs.clear();
        }
        let bm = Arc::new(GlyphBitmap { w, h, left: b.min.x as i32, top: b.min.y as i32, data });
        self.glyphs.insert(key, bm.clone());
        Some(bm)
    }
}

/// WOFF 1.0 → SFNT (zlib-compressed tables; W3C WOFF §5).
pub fn woff_to_sfnt(d: &[u8]) -> Option<Vec<u8>> {
    let be32 = |o: usize| -> Option<u32> { Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?)) };
    let be16 = |o: usize| -> Option<u16> { Some(u16::from_be_bytes(d.get(o..o + 2)?.try_into().ok()?)) };
    let flavor = be32(4)?;
    let n = be16(12)? as usize;
    let mut tables = Vec::new();
    for i in 0..n {
        let o = 44 + i * 20;
        tables.push((be32(o)?, be32(o + 4)? as usize, be32(o + 8)? as usize, be32(o + 12)? as usize, be32(o + 16)?));
    }
    let mut out = Vec::new();
    let mut es = 0u16;
    while (1u32 << (es + 1)) <= n as u32 {
        es += 1;
    }
    let sr = (1u16 << es) * 16;
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&sr.to_be_bytes());
    out.extend_from_slice(&es.to_be_bytes());
    out.extend_from_slice(&((n as u16) * 16 - sr).to_be_bytes());
    let mut offset = 12 + n * 16;
    let mut datas = Vec::new();
    for (tag, off, comp, orig, sum) in &tables {
        let raw = d.get(*off..*off + *comp)?;
        let data = if comp < orig { miniz_oxide::inflate::decompress_to_vec_zlib(raw).ok()? } else { raw.to_vec() };
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&sum.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(*orig as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
        datas.push(data);
    }
    for mut data in datas {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        out.extend_from_slice(&data);
    }
    Some(out)
}
