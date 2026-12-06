//! Image decoding for the native shell (runs on worker threads).
//! PNG / JPEG / GIF (all frames) / WebP / BMP / ICO via `image`, SVG via resvg.

use std::cell::RefCell;
use std::time::Instant;
use tiny_skia::Pixmap;

pub enum Decoded {
    Raster(Pixmap),
    Anim(Vec<(Pixmap, f32)>), // frame, end time in ms (cumulative)
    Svg(resvg::usvg::Tree),
}

pub struct ImageEntry {
    pub data: Decoded,
    pub start: Instant,
    /// rasterised SVG cache: (w, h, pixmap)
    pub svg_cache: RefCell<Option<(u32, u32, Pixmap)>>,
}

/// Natural size and whether only the aspect ratio is known (mode 2).
pub struct DecodeResult {
    pub data: Decoded,
    pub w: f32,
    pub h: f32,
    pub ratio_only: bool,
}

fn sniff(b: &[u8]) -> &'static str {
    let at = |i: usize, v: &[u8]| b.get(i..i + v.len()) == Some(v);
    if at(0, b"\x89PNG") { "png" }
    else if at(0, b"GIF8") { "gif" }
    else if at(0, &[0xff, 0xd8, 0xff]) { "jpeg" }
    else if at(0, b"RIFF") && at(8, b"WEBP") { "webp" }
    else if at(0, b"BM") { "bmp" }
    else if at(0, &[0, 0, 1, 0]) { "ico" }
    else {
        let head = String::from_utf8_lossy(&b[..b.len().min(1024)]).to_ascii_lowercase();
        if head.contains("<svg") { "svg" } else { "" }
    }
}

fn to_pixmap(img: image::RgbaImage) -> Option<Pixmap> {
    let (w, h) = img.dimensions();
    let mut p = Pixmap::new(w.max(1), h.max(1))?;
    for (dst, src) in p.pixels_mut().iter_mut().zip(img.pixels()) {
        let [r, g, b, a] = src.0;
        *dst = tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
    }
    Some(p)
}

pub fn decode(bytes: &[u8], content_type: &str, url: &str) -> Result<DecodeResult, String> {
    let mut kind = sniff(bytes);
    if kind.is_empty() && (content_type.contains("svg") || url.to_ascii_lowercase().contains(".svg")) {
        kind = "svg";
    }
    match kind {
        "svg" => {
            let opt = resvg::usvg::Options::default();
            let tree = resvg::usvg::Tree::from_data(bytes, &opt).map_err(|e| e.to_string())?;
            let size = tree.size();
            // an SVG without width/height has only a ratio (from its viewBox)
            let text = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
            let tag = text.find("<svg").map(|i| &text[i..text[i..].find('>').map(|e| i + e).unwrap_or(text.len())]).unwrap_or("");
            let has = |a: &str| tag.contains(&format!(" {}=", a)) || tag.contains(&format!("\n{}=", a));
            let ratio_only = !(has("width") && has("height"));
            Ok(DecodeResult { w: size.width(), h: size.height(), ratio_only, data: Decoded::Svg(tree) })
        }
        "gif" => {
            use image::AnimationDecoder;
            let dec = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
            let frames = dec.into_frames().take(400).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
            if frames.is_empty() {
                return Err("empty gif".into());
            }
            let mut out = Vec::new();
            let mut t = 0.0;
            for f in frames {
                let (n, d) = f.delay().numer_denom_ms();
                let ms = (n as f32 / d.max(1) as f32).max(20.0);
                t += ms;
                if let Some(p) = to_pixmap(f.into_buffer()) {
                    out.push((p, t));
                }
            }
            let (w, h) = (out[0].0.width() as f32, out[0].0.height() as f32);
            if out.len() == 1 {
                let (p, _) = out.pop().unwrap();
                return Ok(DecodeResult { w, h, ratio_only: false, data: Decoded::Raster(p) });
            }
            Ok(DecodeResult { w, h, ratio_only: false, data: Decoded::Anim(out) })
        }
        _ => {
            let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
            let p = to_pixmap(img.to_rgba8()).ok_or("bad image")?;
            Ok(DecodeResult { w: p.width() as f32, h: p.height() as f32, ratio_only: false, data: Decoded::Raster(p) })
        }
    }
}

impl ImageEntry {
    pub fn new(data: Decoded) -> ImageEntry {
        ImageEntry { data, start: Instant::now(), svg_cache: RefCell::new(None) }
    }

    pub fn is_animated(&self) -> bool {
        matches!(self.data, Decoded::Anim(_))
    }

    /// Run `f` with a pixmap to draw at `w`×`h` physical pixels.
    pub fn with_pixmap<R>(&self, w: f32, h: f32, f: impl FnOnce(&Pixmap) -> R) -> Option<R> {
        match &self.data {
            Decoded::Raster(p) => Some(f(p)),
            Decoded::Anim(frames) => {
                let total = frames.last().map(|x| x.1).unwrap_or(1.0);
                let t = (self.start.elapsed().as_secs_f32() * 1000.0) % total;
                let p = frames.iter().find(|(_, end)| t < *end).map(|x| &x.0).unwrap_or(&frames[0].0);
                Some(f(p))
            }
            Decoded::Svg(tree) => {
                // rasterise at the displayed size (crisp at any zoom), cached
                let (pw, ph) = ((w.round() as u32).clamp(1, 8192), (h.round() as u32).clamp(1, 8192));
                let mut cache = self.svg_cache.borrow_mut();
                let ok = matches!(&*cache, Some((cw, ch, _)) if *cw == pw && *ch == ph);
                if !ok {
                    let mut pix = Pixmap::new(pw, ph)?;
                    let s = tree.size();
                    let tf = tiny_skia::Transform::from_scale(pw as f32 / s.width().max(1.0), ph as f32 / s.height().max(1.0));
                    resvg::render(tree, tf, &mut pix.as_mut());
                    *cache = Some((pw, ph, pix));
                }
                cache.as_ref().map(|(_, _, p)| f(p))
            }
        }
    }
}
