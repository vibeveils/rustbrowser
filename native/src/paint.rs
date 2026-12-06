//! Renders the engine's display list (and the browser UI) into a tiny-skia
//! pixmap. Coordinates are CSS px; `Canvas` maps them to physical pixels.

use crate::fonts::Fonts;
use crate::media::ImageEntry;
use engine::layout::Cmd;
use engine::style::{BorderStyle, Color};
use std::collections::HashMap;
use tiny_skia::{FillRule, Mask, Paint, PathBuilder, Pixmap, Rect, Transform};

#[derive(Clone, Copy)]
pub struct ClipRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

pub struct Canvas<'a> {
    pub pix: &'a mut Pixmap,
    /// physical px per CSS px
    pub scale: f32,
    /// CSS-px origin of the current drawing space in physical px
    pub ox: f32,
    pub oy: f32,
    clips: Vec<(ClipRect, Option<Mask>)>,
}

pub fn skia_color(c: Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a)
}

pub fn rgb(hex: u32) -> Color {
    Color::rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl<'a> Canvas<'a> {
    pub fn new(pix: &'a mut Pixmap, scale: f32) -> Canvas<'a> {
        Canvas { pix, scale, ox: 0.0, oy: 0.0, clips: Vec::new() }
    }

    fn tf(&self) -> Transform {
        Transform::from_row(self.scale, 0.0, 0.0, self.scale, self.ox, self.oy)
    }

    fn mask(&self) -> Option<&Mask> {
        self.clips.last().and_then(|c| c.1.as_ref())
    }

    pub fn clip_rect(&self) -> ClipRect {
        self.clips.last().map(|c| c.0).unwrap_or(ClipRect { x0: 0.0, y0: 0.0, x1: self.pix.width() as f32, y1: self.pix.height() as f32 })
    }

    /// Push a clip given in CSS px (intersected with the current clip).
    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let cur = self.clip_rect();
        let r = ClipRect {
            x0: (x * self.scale + self.ox).max(cur.x0),
            y0: (y * self.scale + self.oy).max(cur.y0),
            x1: ((x + w) * self.scale + self.ox).min(cur.x1),
            y1: ((y + h) * self.scale + self.oy).min(cur.y1),
        };
        let mask = Mask::new(self.pix.width(), self.pix.height()).map(|mut m| {
            if let Some(rect) = Rect::from_ltrb(r.x0, r.y0, r.x1.max(r.x0 + 0.01), r.y1.max(r.y0 + 0.01)) {
                m.fill_path(&PathBuilder::from_rect(rect), FillRule::Winding, false, Transform::identity());
            }
            m
        });
        self.clips.push((r, mask));
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, radius: f32) {
        if color.a == 0 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let mut paint = Paint::default();
        paint.set_color(skia_color(color));
        paint.anti_alias = radius > 0.0;
        let path = if radius > 0.0 {
            rounded(x, y, w, h, radius.min(w / 2.0).min(h / 2.0))
        } else {
            Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect)
        };
        if let Some(p) = path {
            let tf = self.tf();
            let mask = self.clips.last().and_then(|c| c.1.as_ref());
            self.pix.fill_path(&p, &paint, FillRule::Winding, tf, mask);
        }
    }

    fn poly(&mut self, pts: &[(f32, f32)], color: Color) {
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].0, pts[0].1);
        for p in &pts[1..] {
            pb.line_to(p.0, p.1);
        }
        pb.close();
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(skia_color(color));
            paint.anti_alias = true;
            let tf = self.tf();
            let mask = self.clips.last().and_then(|c| c.1.as_ref());
            self.pix.fill_path(&path, &paint, FillRule::Winding, tf, mask);
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Color, dash: Option<Vec<f32>>) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(skia_color(color));
            paint.anti_alias = true;
            let mut stroke = tiny_skia::Stroke { width, ..Default::default() };
            if let Some(d) = dash {
                stroke.dash = tiny_skia::StrokeDash::new(d, 0.0);
            }
            let tf = self.tf();
            let mask = self.clips.last().and_then(|c| c.1.as_ref());
            self.pix.stroke_path(&path, &paint, &stroke, tf, mask);
        }
    }

    /// CSS borders: each side is a trapezoid so corners mitre (CSS Backgrounds §4).
    pub fn border(&mut self, x: f32, y: f32, w: f32, h: f32, wd: [f32; 4], cols: [Color; 4], styles: [BorderStyle; 4], radius: f32) {
        let [t, r, b, l] = wd;
        if radius > 0.0 && wd.iter().all(|&v| v == t) && cols.iter().all(|&c| c == cols[0]) && styles.iter().all(|&s| s == styles[0]) && t > 0.0 {
            if let Some(p) = rounded(x + t / 2.0, y + t / 2.0, w - t, h - t, (radius - t / 2.0).max(0.0)) {
                let mut paint = Paint::default();
                paint.set_color(skia_color(cols[0]));
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke { width: t, ..Default::default() };
                let tf = self.tf();
                let mask = self.clips.last().and_then(|c| c.1.as_ref());
                self.pix.stroke_path(&p, &paint, &stroke, tf, mask);
            }
            return;
        }
        let sides = [
            [(x, y), (x + w, y), (x + w - r, y + t), (x + l, y + t)],
            [(x + w, y), (x + w, y + h), (x + w - r, y + h - b), (x + w - r, y + t)],
            [(x + w, y + h), (x, y + h), (x + l, y + h - b), (x + w - r, y + h - b)],
            [(x, y + h), (x, y), (x + l, y + t), (x + l, y + h - b)],
        ];
        for i in 0..4 {
            let width = wd[i];
            if width <= 0.0 {
                continue;
            }
            let mut col = cols[i];
            let st = styles[i];
            let dark = i == 0 || i == 3;
            match st {
                BorderStyle::None | BorderStyle::Hidden => continue,
                BorderStyle::Inset | BorderStyle::Groove => col = col.shade(if dark { 0.6 } else { 1.25 }),
                BorderStyle::Outset | BorderStyle::Ridge => col = col.shade(if dark { 1.25 } else { 0.6 }),
                _ => {}
            }
            if matches!(st, BorderStyle::Dashed | BorderStyle::Dotted) {
                let dash = if st == BorderStyle::Dashed { vec![width * 3.0, width * 2.0] } else { vec![width, width] };
                match i {
                    0 => self.line(x, y + t / 2.0, x + w, y + t / 2.0, width, col, Some(dash)),
                    1 => self.line(x + w - r / 2.0, y, x + w - r / 2.0, y + h, width, col, Some(dash)),
                    2 => self.line(x, y + h - b / 2.0, x + w, y + h - b / 2.0, width, col, Some(dash)),
                    _ => self.line(x + l / 2.0, y, x + l / 2.0, y + h, width, col, Some(dash)),
                }
                continue;
            }
            if st == BorderStyle::Double && width >= 3.0 {
                // two lines of a third of the width each
                let k = width / 3.0;
                let (a, z) = match i {
                    0 => ((x, y, w, k), (x + l * 2.0 / 3.0, y + 2.0 * k, w - (l + r) * 2.0 / 3.0, k)),
                    2 => ((x, y + h - k, w, k), (x + l * 2.0 / 3.0, y + h - 3.0 * k, w - (l + r) * 2.0 / 3.0, k)),
                    1 => ((x + w - k, y, k, h), (x + w - 3.0 * k, y + t * 2.0 / 3.0, k, h - (t + b) * 2.0 / 3.0)),
                    _ => ((x, y, k, h), (x + 2.0 * k, y + t * 2.0 / 3.0, k, h - (t + b) * 2.0 / 3.0)),
                };
                self.fill_rect(a.0, a.1, a.2, a.3, col, 0.0);
                self.fill_rect(z.0, z.1, z.2, z.3, col, 0.0);
                continue;
            }
            self.poly(&sides[i], col);
        }
    }

    /// Draw text with its baseline at (x, y) in CSS px.
    pub fn text(&mut self, fonts: &mut Fonts, font: &str, x: f32, y: f32, text: &str, color: Color, ls: f32) {
        if color.a == 0 || text.is_empty() {
            return;
        }
        let s = self.scale;
        // glyph advances scale linearly (no hinting): shape at CSS size, place at physical size
        let spec = crate::fonts::parse_spec(font);
        let (glyphs, _) = fonts.shape(font, text, ls);
        let px = x * s + self.ox;
        let py = (y * s + self.oy).round();
        let clip = self.clip_rect();
        let (cr, cg, cb, ca) = (color.r as u32, color.g as u32, color.b as u32, color.a as u32);
        let pw = self.pix.width() as i32;
        let ph = self.pix.height() as i32;
        for g in glyphs {
            let gx = px + g.x * s;
            let ix = gx.floor();
            let sub = ((gx - ix) * 4.0) as u8 & 3;
            let bm = match fonts.glyph(g.face, g.glyph, spec.size * s, sub) {
                Some(b) => b,
                None => continue,
            };
            let left = ix as i32 + bm.left;
            let top = py as i32 + bm.top;
            if left > clip.x1 as i32 || top > clip.y1 as i32 || left + (bm.w as i32) < clip.x0 as i32 || top + (bm.h as i32) < clip.y0 as i32 {
                continue;
            }
            let data = self.pix.data_mut();
            for row in 0..bm.h as i32 {
                let yy = top + row;
                if yy < 0 || yy >= ph || (yy as f32) < clip.y0 || (yy as f32) >= clip.y1 {
                    continue;
                }
                for col in 0..bm.w as i32 {
                    let xx = left + col;
                    if xx < 0 || xx >= pw || (xx as f32) < clip.x0 || (xx as f32) >= clip.x1 {
                        continue;
                    }
                    let cov = bm.data[(row as u32 * bm.w + col as u32) as usize] as u32;
                    if cov == 0 {
                        continue;
                    }
                    let a = cov * ca / 255;
                    let i = ((yy * pw + xx) * 4) as usize;
                    // source-over with premultiplied destination
                    let inv = 255 - a;
                    data[i] = ((cr * a + data[i] as u32 * inv) / 255) as u8;
                    data[i + 1] = ((cg * a + data[i + 1] as u32 * inv) / 255) as u8;
                    data[i + 2] = ((cb * a + data[i + 2] as u32 * inv) / 255) as u8;
                    data[i + 3] = (a + data[i + 3] as u32 * inv / 255) as u8;
                }
            }
        }
    }

    pub fn image(&mut self, img: &ImageEntry, x: f32, y: f32, w: f32, h: f32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let s = self.scale;
        let tf0 = self.tf();
        let mask_ptr: Option<*const Mask> = self.mask().map(|m| m as *const Mask);
        let pix = &mut *self.pix;
        img.with_pixmap(w * s, h * s, |p| {
            let tf = tf0.pre_translate(x, y).pre_scale(w / p.width() as f32, h / p.height() as f32);
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            // SAFETY: the mask lives in self.clips, which is not modified while drawing
            let mask = mask_ptr.map(|m| unsafe { &*m });
            pix.draw_pixmap(0, 0, p.as_ref(), &paint, tf, mask);
        });
    }

    /// Tiled background: one pattern fill over the visible part of the area.
    #[allow(clippy::too_many_arguments)]
    pub fn bg_image(&mut self, img: &ImageEntry, x: f32, y: f32, w: f32, h: f32, ox: f32, oy: f32, tw: f32, th: f32, rx: bool, ry: bool, view: (f32, f32, f32, f32)) {
        if tw <= 0.0 || th <= 0.0 {
            return;
        }
        let (vx0, vy0, vx1, vy1) = view;
        let mut x0 = x.max(vx0);
        let mut y0 = y.max(vy0);
        let mut x1 = (x + w).min(vx1);
        let mut y1 = (y + h).min(vy1);
        if !rx {
            x0 = x0.max(ox);
            x1 = x1.min(ox + tw);
        }
        if !ry {
            y0 = y0.max(oy);
            y1 = y1.min(oy + th);
        }
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let s = self.scale;
        let tf0 = self.tf();
        let mask_ptr: Option<*const Mask> = self.mask().map(|m| m as *const Mask);
        let pix = &mut *self.pix;
        img.with_pixmap(tw * s, th * s, |p| {
            let pt = Transform::from_translate(ox, oy).pre_scale(tw / p.width() as f32, th / p.height() as f32);
            let shader = tiny_skia::Pattern::new(p.as_ref(), tiny_skia::SpreadMode::Repeat, tiny_skia::FilterQuality::Bilinear, 1.0, pt);
            let paint = Paint { shader, anti_alias: false, ..Default::default() };
            if let Some(r) = Rect::from_ltrb(x0, y0, x1, y1) {
                let mask = mask_ptr.map(|m| unsafe { &*m });
                pix.fill_rect(r, &paint, tf0, mask);
            }
        });
    }
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if r <= 0.0 {
        return Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect);
    }
    let k = 0.5523 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Paint a page's display list. `view` is the visible document rectangle in CSS px.
pub fn paint_page(cv: &mut Canvas, fonts: &mut Fonts, dl: &[Cmd], images: &HashMap<String, ImageEntry>, view: (f32, f32, f32, f32)) -> bool {
    let (vx0, vy0, vx1, vy1) = view;
    let mut animated = false;
    let mut depth = 0;
    for c in dl {
        if let Some((x, y, w, h)) = c.bounds() {
            if y + h < vy0 || y > vy1 || x > vx1 || x + w < vx0 {
                continue;
            }
        }
        match c {
            Cmd::Rect { x, y, w, h, color, radius } => cv.fill_rect(*x, *y, *w, *h, *color, *radius),
            Cmd::Border { x, y, w, h, widths, colors, styles, radius } => cv.border(*x, *y, *w, *h, *widths, *colors, *styles, *radius),
            Cmd::Text { x, y, w, font, color, text, deco, deco_color, ls } => {
                cv.text(fonts, font, *x, *y, text, *color, *ls);
                if *deco != 0 {
                    let fs = crate::fonts::parse_spec(font).size;
                    let th = (fs / 14.0).max(1.0);
                    if deco & 1 != 0 {
                        cv.fill_rect(*x, y + (fs * 0.1).max(1.0), *w, th, *deco_color, 0.0);
                    }
                    if deco & 2 != 0 {
                        cv.fill_rect(*x, y - fs * 0.85, *w, th, *deco_color, 0.0);
                    }
                    if deco & 4 != 0 {
                        cv.fill_rect(*x, y - fs * 0.3, *w, th, *deco_color, 0.0);
                    }
                }
            }
            Cmd::Image { x, y, w, h, url } => {
                if let Some(img) = images.get(url) {
                    animated |= img.is_animated();
                    cv.image(img, *x, *y, *w, *h);
                }
            }
            Cmd::BgImage { x, y, w, h, url, ox, oy, tw, th, rx, ry } => {
                if let Some(img) = images.get(url) {
                    animated |= img.is_animated();
                    cv.bg_image(img, *x, *y, *w, *h, *ox, *oy, *tw, *th, *rx, *ry, view);
                }
            }
            Cmd::ClipPush { x, y, w, h } => {
                cv.push_clip(*x, *y, *w, *h);
                depth += 1;
            }
            Cmd::ClipPop => {
                if depth > 0 {
                    cv.pop_clip();
                    depth -= 1;
                }
            }
            _ => {}
        }
    }
    for _ in 0..depth {
        cv.pop_clip();
    }
    animated
}
