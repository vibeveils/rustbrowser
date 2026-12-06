//! A lightweight browser engine with no dependencies, built for
//! `wasm32-unknown-unknown` (`no_std` + `alloc`).
//!
//! Pipeline: bytes → (HTTP/1.1 parsing) → charset decoding → HTML tokenizer →
//! tree builder → DOM → CSS parsing + cascade → box tree → layout → display
//! list. The host page (JavaScript) only moves bytes over the network, measures
//! text and paints the display list onto a `<canvas>`.

#![cfg_attr(target_arch = "wasm32", no_std)]
extern crate alloc;

pub mod boxtree;
pub mod colors;
pub mod cookies;
pub mod css;
pub mod devtools;
pub mod dom;
pub mod encoding;
pub mod entities;
pub mod http;
pub mod js;
pub mod layout;
pub mod style;
pub mod tokenizer;
pub mod treebuilder;
pub mod url;

#[cfg(target_arch = "wasm32")]
mod walloc;
#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOC: walloc::WAlloc = walloc::WAlloc::new();
#[cfg(all(target_arch = "wasm32", not(test)))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use dom::{Dom, NodeId};
use layout::{Cmd, ImgState, LayoutOutput, Measurer};
use style::{Color, Origin, Resolver};
use url::Url;

// ------------------------------------------------------------------ JSON

pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub(crate) fn num(v: f32) -> String {
    if v.is_nan() || v.is_infinite() {
        return "0".into();
    }
    let r = style::roundf(v * 10.0) / 10.0;
    if r == (r as i64) as f32 { format!("{}", r as i64) } else { format!("{:.1}", r) }
}

// ------------------------------------------------------------------ page state

struct SheetSlot {
    sheet: Option<css::Stylesheet>,
    imports: Vec<usize>,
    media: Vec<css::MediaQueryList>,
    url: String,
}

pub struct Page {
    pub url: Url,
    pub base: Url,
    pub dom: Dom,
    pub title: String,
    slots: Vec<SheetSlot>,
    top_slots: Vec<usize>,
    pub images: BTreeMap<String, ImgState>,
    pub values: BTreeMap<NodeId, String>,
    pub checked: BTreeMap<NodeId, bool>,
    pub out: Option<LayoutOutput>,
    styles_dirty: bool,
    /// Raw bytes of the document as received (for "Save page" / view-source).
    pub source: Vec<u8>,
    /// <meta name=color-scheme> mentions `dark`.
    meta_dark: bool,
    pub hover: Option<NodeId>,
    last_layout: (f32, f32),
    /// Image URLs discovered during layout (inline <svg>) that the host must load.
    new_images: Vec<String>,
    /// Cascade data per colour scheme ([light UA, dark UA]); rebuilt when sheets change.
    resolvers: [Option<Resolver>; 2],
    style_cache: Option<(StyleKey, Vec<Option<style::ComputedSet>>)>,
    /// Bumped when form state that selectors can see (:checked) changes.
    style_gen: u64,
    /// @font-face rules already handed to the host
    fonts_reported: alloc::collections::BTreeSet<String>,
    /// <style> element → (sheet slot, text it was parsed from)
    style_nodes: BTreeMap<NodeId, (usize, String)>,
    /// <link rel=stylesheet> element → (sheet slot, URL)
    link_nodes: BTreeMap<NodeId, (usize, String)>,
}

#[derive(PartialEq)]
struct StyleKey {
    vw: u32,
    vh: u32,
    dark: bool,
    hover: Vec<NodeId>,
    gen: u64,
}

impl Page {
    fn resolver(&mut self, dark_ua: bool, ua: &(css::Stylesheet, css::Stylesheet)) -> &mut Resolver {
        let i = dark_ua as usize;
        if self.resolvers[i].is_none() {
            let mut r = Resolver::new();
            r.sheets.add(Origin::UserAgent, ua.0.clone());
            if dark_ua {
                r.sheets.add(Origin::UserAgent, ua.1.clone());
            }
            let mut order = Vec::new();
            for &s in &self.top_slots {
                flatten_slots(&self.slots, s, &mut order);
            }
            for s in order {
                if let Some(sheet) = &self.slots[s].sheet {
                    r.sheets.add(Origin::Author, rebase_sheet(sheet, &self.slots[s]));
                }
            }
            self.styles_dirty = false;
            self.resolvers[i] = Some(r);
        }
        self.resolvers[i].as_mut().unwrap()
    }
}

pub struct Engine {
    pub page: Option<Page>,
    /// Pages of tabs that are not currently selected.
    parked: BTreeMap<u32, Page>,
    current_tab: u32,
    /// The parsed UA stylesheets (light, dark additions), parsed once.
    ua_sheets: (css::Stylesheet, css::Stylesheet),
    pub jar: cookies::Jar,
    pub dark: bool,
    /// JavaScript is enabled (affects <noscript>).
    pub scripting: bool,
    /// developer tools state per tab
    devtools: BTreeMap<u32, devtools::DevState>,
    has_hover: bool,
    pub measurer: Measurer,
    body: Vec<u8>,
    content_type: String,
    #[allow(dead_code)]
    out: Vec<u8>,
}

impl Engine {
    pub fn new() -> Engine {
        Engine { page: None, parked: BTreeMap::new(), current_tab: 0, ua_sheets: (css::parse_stylesheet(style::UA_CSS), css::parse_stylesheet(style::UA_DARK_CSS)), jar: cookies::Jar::default(), dark: false, scripting: false, devtools: BTreeMap::new(), has_hover: false, measurer: Measurer::new(), body: Vec::new(), content_type: String::new(), out: Vec::new() }
    }

    /// Make tab `id` current: subsequent calls operate on its page.
    pub fn select_tab(&mut self, id: u32) {
        if id == self.current_tab {
            return;
        }
        if let Some(p) = self.page.take() {
            self.parked.insert(self.current_tab, p);
        }
        self.page = self.parked.remove(&id);
        self.current_tab = id;
    }

    pub fn close_tab(&mut self, id: u32) {
        self.devtools.remove(&id);
        if id == self.current_tab {
            self.page = None;
        } else {
            self.parked.remove(&id);
        }
    }

    pub fn set_body(&mut self, body: Vec<u8>, ct: &str) {
        self.body = body;
        self.content_type = ct.to_string();
    }

    /// Parse the stored response body as a document at `url`.
    /// Returns JSON: {title, resources:[{id, kind, url}]}
    pub fn load_document(&mut self, url_s: &str) -> String {
        let url = Url::parse(url_s).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
        let mt = http::parse_media_type(&self.content_type);
        let essence = mt.as_ref().map(|m| m.essence.clone()).unwrap_or_else(|| sniff_type(&self.body));
        let charset = mt.as_ref().and_then(|m| m.param("charset").map(|s| s.to_string()));
        let html = match essence.as_str() {
            "text/html" | "application/xhtml+xml" | "application/xml" | "text/xml" | "image/svg+xml" if !essence.starts_with("image") => {
                encoding::decode_sniffed(&self.body, charset.as_deref())
            }
            e if e.starts_with("text/") || e == "application/json" || e == "application/javascript" => {
                let text = encoding::decode_sniffed(&self.body, charset.as_deref());
                format!("<!DOCTYPE html><title>{}</title><pre style=\"white-space:pre-wrap;word-wrap:break-word\">{}</pre>", escape_html(url_s), escape_html(&text))
            }
            e if e.starts_with("image/") => format!(
                "<!DOCTYPE html><title>{0}</title><body style=\"margin:0;background:#0e0e0e;text-align:center\"><img src=\"{1}\" style=\"max-width:100%;margin-top:8px\">",
                escape_html(url_s),
                escape_html(url_s)
            ),
            other => format!(
                "<!DOCTYPE html><title>Cannot display</title><h1>Cannot display this resource</h1><p>The response has type <code>{}</code> ({} bytes), which this browser does not render.</p><p><a href=\"{}\">{}</a></p>",
                escape_html(other),
                self.body.len(),
                escape_html(url_s),
                escape_html(url_s)
            ),
        };
        let dom = treebuilder::parse(&html);
        let mut page = Page {
            url: url.clone(),
            base: url.clone(),
            dom,
            title: String::new(),
            slots: Vec::new(),
            top_slots: Vec::new(),
            images: BTreeMap::new(),
            values: BTreeMap::new(),
            checked: BTreeMap::new(),
            out: None,
            styles_dirty: true,
            source: self.body.clone(),
            meta_dark: false,
            hover: None,
            last_layout: (0.0, 0.0),
            new_images: Vec::new(),
            resolvers: [None, None],
            style_cache: None,
            style_gen: 0,
            fonts_reported: alloc::collections::BTreeSet::new(),
            style_nodes: BTreeMap::new(),
            link_nodes: BTreeMap::new(),
        };
        for n in page.dom.descendants(Dom::ROOT) {
            if let Some(e) = page.dom.elem(n) {
                if e.name == "meta" && e.attr("name").map(|v| v.eq_ignore_ascii_case("color-scheme")).unwrap_or(false) {
                    page.meta_dark = e.attr("content").map(|c| c.to_ascii_lowercase().contains("dark")).unwrap_or(false);
                }
            }
        }
        // <base href>
        if let Some(b) = page.dom.find_first("base") {
            if let Some(h) = page.dom.elem(b).and_then(|e| e.attr("href")) {
                if let Ok(u) = url.join(h) {
                    page.base = u;
                }
            }
        }
        if let Some(t) = page.dom.find_first("title") {
            page.title = boxtree::collapse_ws(&page.dom.text_content(t));
        }
        let resources = page.scan_resources();
        let title = if page.title.is_empty() { url_s.to_string() } else { page.title.clone() };
        self.page = Some(page);
        format!("{{\"title\":{},\"resources\":[{}]}}", json_str(&title), resources.join(","))
    }

    /// After stylesheets have been applied, report background images that need loading.
    pub fn pending_bg_images(&mut self) -> String {
        let page = match self.page.as_mut() {
            Some(p) => p,
            None => return "[]".into(),
        };
        let mut urls = Vec::new();
        for slot in &page.slots {
            if let Some(sheet) = &slot.sheet {
                let base = Url::parse(&slot.url).unwrap_or_else(|_| page.base.clone());
                for rule in &sheet.rules {
                    for d in &rule.decls {
                        if d.name == "background" || d.name == "background-image" || d.name == "list-style-image" {
                            collect_urls(&d.value, &base, &mut urls);
                        }
                    }
                }
            }
        }
        let mut out: Vec<String> = page.new_images.drain(..).map(|u| json_str(&u)).collect();
        for u in urls {
            if !page.images.contains_key(&u) {
                page.images.insert(u.clone(), ImgState::Loading);
                out.push(json_str(&u));
            }
        }
        format!("[{}]", out.join(","))
    }

    /// New @font-face rules as JSON: [{family, weight, style, src: [[url, format], ...]}]
    pub fn font_faces_json(&mut self) -> String {
        let page = match self.page.as_mut() {
            Some(p) => p,
            None => return "[]".into(),
        };
        let mut out = Vec::new();
        for slot in &page.slots {
            let sheet = match &slot.sheet {
                Some(s) => s,
                None => continue,
            };
            let base = Url::parse(&slot.url).unwrap_or_else(|_| page.base.clone());
            for decls in &sheet.font_faces {
                let get = |n: &str| decls.iter().rev().find(|d| d.name == n).map(|d| &d.value);
                let family = match get("font-family") {
                    Some(v) => v
                        .iter()
                        .filter_map(|c| match c {
                            css::CV::T(css::Tok::Str(s)) | css::CV::T(css::Tok::Ident(s)) => Some(s.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" "),
                    None => continue,
                };
                let plain = |v: Option<&Vec<css::CV>>| -> String {
                    v.map(|v| {
                        v.iter()
                            .filter_map(|c| match c {
                                css::CV::T(css::Tok::Ident(s)) => Some(s.clone()),
                                css::CV::T(css::Tok::Number(n)) => Some(format!("{}", *n as i32)),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default()
                };
                let mut srcs = Vec::new();
                if let Some(v) = get("src") {
                    for part in v.split(|c| matches!(c, css::CV::T(css::Tok::Comma))) {
                        let mut url = None;
                        let mut fmt = String::new();
                        for c in part {
                            match c {
                                css::CV::T(css::Tok::Url(u)) => url = Some(u.clone()),
                                css::CV::Func(f, args) if f == "url" => {
                                    url = args.iter().find_map(|a| if let css::CV::T(css::Tok::Str(s)) = a { Some(s.clone()) } else { None })
                                }
                                css::CV::Func(f, args) if f == "format" => {
                                    fmt = args.iter().find_map(|a| match a {
                                        css::CV::T(css::Tok::Str(s)) | css::CV::T(css::Tok::Ident(s)) => Some(s.to_ascii_lowercase()),
                                        _ => None,
                                    }).unwrap_or_default()
                                }
                                _ => {}
                            }
                        }
                        if let Some(u) = url.and_then(|u| base.join(&u).ok()) {
                            srcs.push(format!("[{},{}]", json_str(&u.serialize()), json_str(&fmt)));
                        }
                    }
                }
                if srcs.is_empty() {
                    continue;
                }
                let weight = plain(get("font-weight"));
                let style = plain(get("font-style"));
                let key = format!("{}|{}|{}|{}", family, weight, style, srcs.join(","));
                if !page.fonts_reported.insert(key) {
                    continue;
                }
                out.push(format!(
                    "{{\"family\":{},\"weight\":{},\"style\":{},\"src\":[{}]}}",
                    json_str(&family),
                    json_str(&weight),
                    json_str(&style),
                    srcs.join(",")
                ));
            }
        }
        format!("[{}]", out.join(","))
    }

    /// Web fonts changed: text widths and metrics must be measured again.
    pub fn fonts_changed(&mut self) {
        self.measurer = Measurer::new();
        if let Some(p) = self.page.as_mut() {
            p.style_cache = None; // ascent/descent are stored in computed styles
        }
    }

    pub fn add_stylesheet(&mut self, id: usize, bytes: &[u8], ct: &str) -> String {
        let page = match self.page.as_mut() {
            Some(p) => p,
            None => return "[]".into(),
        };
        if id >= page.slots.len() {
            return "[]".into();
        }
        let charset = http::parse_media_type(ct).and_then(|m| m.param("charset").map(|s| s.to_string()));
        let mut text = encoding::decode_sniffed(bytes, charset.as_deref().or(Some("utf-8")));
        if text.starts_with("@charset") {
            if let Some(e) = text.find(';') {
                text = text[e + 1..].to_string();
            }
        }
        let base = Url::parse(&page.slots[id].url).unwrap_or_else(|_| page.base.clone());
        let res = page.fill_slot(id, &text, &base);
        format!("[{}]", res.join(","))
    }

    pub fn layout(&mut self, vw: f32, vh: f32) -> f32 {
        let page = match self.page.as_mut() {
            Some(p) => p,
            None => return 0.0,
        };
        page.last_layout = (vw, vh);
        // :hover applies to the hovered element and all its ancestors
        let mut chain = Vec::new();
        let mut cur = page.hover;
        while let Some(n) = cur {
            chain.push(n);
            cur = page.dom.nodes.get(n).and_then(|x| x.parent);
        }
        // Computed styles only depend on the sheets, viewport, colour scheme,
        // hover chain and form state; re-use them when only images changed.
        let key = StyleKey { vw: vw.to_bits(), vh: vh.to_bits(), dark: self.dark, hover: chain.clone(), gen: page.style_gen };
        let cached = !page.styles_dirty && page.style_cache.as_ref().map(|(k, _)| *k == key).unwrap_or(false);
        if !cached {
            if page.styles_dirty {
                page.resolvers = [None, None];
            }
            let ua = &self.ua_sheets;
            page.resolver(false, ua);
            let r = page.resolvers[0].as_mut().unwrap();
            let mut styles = r.compute_all(&page.dom, vw, vh, self.dark, &chain);
            let mut has_hover = r.sheets.has_hover();
            if self.dark {
                // The page opts in to dark UA colours via color-scheme (CSS Color Adjust 1).
                let root_dark = page.dom.document_element().and_then(|r| styles[r].as_ref()).map(|s| s.normal.color_scheme_dark).unwrap_or(false);
                if root_dark || page.meta_dark {
                    page.resolver(true, ua);
                    let r = page.resolvers[1].as_mut().unwrap();
                    styles = r.compute_all(&page.dom, vw, vh, self.dark, &chain);
                    has_hover = r.sheets.has_hover();
                }
            }
            self.has_hover = has_hover;
            // real ascent/descent for each font (drives line-height: normal and baselines)
            for set in styles.iter_mut().flatten() {
                for st in [Some(&mut set.normal), set.before.as_mut(), set.after.as_mut()].into_iter().flatten() {
                    let (a, d) = self.measurer.metrics(&st.font_css(), st.font_size);
                    st.ascent = a;
                    st.descent = d;
                }
            }
            page.style_cache = Some((key, styles));
        }
        let styles = &page.style_cache.as_ref().unwrap().1;
        page.styles_dirty = false;
        let mut tree = boxtree::build(&page.dom, styles, &page.base, boxtree::FormState { values: &page.values, checked: &page.checked, scripting: self.scripting });
        for u in core::mem::take(&mut tree.svg_urls) {
            if !page.images.contains_key(&u) {
                page.images.insert(u.clone(), ImgState::Loading);
                page.new_images.push(u);
            }
        }
        let l = layout::Layout::new(&page.dom, tree, &mut self.measurer, &page.images, &page.base, vw, vh);
        let out = l.run();
        let h = out.height;
        page.out = Some(out);
        h
    }

    /// Update the hovered element; returns true if the page needs re-layout
    /// because some rule depends on :hover.
    pub fn hover_at(&mut self, x: f32, y: f32) -> bool {
        let page = match self.page.as_mut() {
            Some(p) => p,
            None => return false,
        };
        let mut node = None;
        if let Some(out) = page.out.as_ref() {
            for c in out.dl.iter().rev() {
                match c {
                    Cmd::Area { x: cx, y: cy, w, h, node: n } | Cmd::Link { x: cx, y: cy, w, h, node: n, .. } | Cmd::Control { x: cx, y: cy, w, h, node: n } => {
                        if x >= *cx && x < cx + w && y >= *cy && y < cy + h {
                            node = Some(*n);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let changed = node != page.hover;
        page.hover = node;
        changed && self.has_hover
    }

    /// All text runs in paint order: [x, baseline y, width, font, text, letter-spacing]
    pub fn text_runs_json(&self) -> String {
        let out = match self.page.as_ref().and_then(|p| p.out.as_ref()) {
            Some(o) => o,
            None => return "[]".into(),
        };
        let mut v = Vec::new();
        for c in &out.dl {
            if let Cmd::Text { x, y, w, font, text, ls, .. } = c {
                v.push(format!("[{},{},{},{},{},{}]", num(*x), num(*y), num(*w), json_str(font), json_str(text), num(*ls)));
            }
        }
        format!("[{}]", v.join(","))
    }

    pub fn display_list_json(&self, y0: f32, y1: f32) -> String {
        let out = match self.page.as_ref().and_then(|p| p.out.as_ref()) {
            Some(o) => o,
            None => return "[]".into(),
        };
        let mut s = String::with_capacity(4096);
        s.push('[');
        let mut first = true;
        let col = |c: &Color| json_str(&c.css());
        for c in &out.dl {
            let vis = match c.bounds() {
                Some((_, y, _, h)) => y + h >= y0 && y <= y1,
                None => matches!(c, Cmd::ClipPush { .. } | Cmd::ClipPop),
            };
            if !vis {
                continue;
            }
            let item = match c {
                Cmd::Rect { x, y, w, h, color, radius } => format!("[\"r\",{},{},{},{},{},{}]", num(*x), num(*y), num(*w), num(*h), col(color), num(*radius)),
                Cmd::Border { x, y, w, h, widths, colors, styles, radius } => format!(
                    "[\"b\",{},{},{},{},[{},{},{},{}],[{},{},{},{}],[{}],{}]",
                    num(*x), num(*y), num(*w), num(*h),
                    num(widths[0]), num(widths[1]), num(widths[2]), num(widths[3]),
                    col(&colors[0]), col(&colors[1]), col(&colors[2]), col(&colors[3]),
                    styles.iter().map(|s| json_str(&format!("{:?}", s).to_ascii_lowercase())).collect::<Vec<_>>().join(","),
                    num(*radius)
                ),
                Cmd::Text { x, y, w, font, color, text, deco, deco_color, ls } => format!(
                    "[\"t\",{},{},{},{},{},{},{},{},{}]",
                    num(*x), num(*y), num(*w), json_str(font), col(color), json_str(text), deco, col(deco_color), num(*ls)
                ),
                Cmd::Image { x, y, w, h, url } => format!("[\"i\",{},{},{},{},{}]", num(*x), num(*y), num(*w), num(*h), json_str(url)),
                Cmd::BgImage { x, y, w, h, url, ox, oy, tw, th, rx, ry } => format!(
                    "[\"g\",{},{},{},{},{},{},{},{},{},{},{}]",
                    num(*x), num(*y), num(*w), num(*h), json_str(url), num(*ox), num(*oy), num(*tw), num(*th), rx, ry
                ),
                Cmd::ClipPush { x, y, w, h } => format!("[\"c\",{},{},{},{}]", num(*x), num(*y), num(*w), num(*h)),
                Cmd::ClipPop => "[\"p\"]".into(),
                _ => continue,
            };
            if !first {
                s.push(',');
            }
            first = false;
            s.push_str(&item);
        }
        s.push(']');
        s
    }

    pub fn doc_info(&self) -> String {
        match self.page.as_ref() {
            Some(p) => {
                let (h, w, bg) = p.out.as_ref().map(|o| (o.height, o.width, o.canvas_bg)).unwrap_or((0.0, 0.0, Color::rgb(255, 255, 255)));
                format!("{{\"title\":{},\"url\":{},\"height\":{},\"width\":{},\"bg\":{}}}", json_str(&p.title), json_str(&p.url.serialize()), num(h), num(w), json_str(&bg.css()))
            }
            None => "{}".into(),
        }
    }

    pub fn hit_test(&self, x: f32, y: f32) -> String {
        let p = match self.page.as_ref() {
            Some(p) => p,
            None => return "{}".into(),
        };
        let out = match p.out.as_ref() {
            Some(o) => o,
            None => return "{}".into(),
        };
        let inside = |cx: f32, cy: f32, w: f32, h: f32| x >= cx && x < cx + w && y >= cy && y < cy + h;
        for c in out.dl.iter().rev() {
            match c {
                Cmd::Control { x: cx, y: cy, w, h, node } if inside(*cx, *cy, *w, *h) => {
                    return self.control_info(*node, *cx, *cy, *w, *h);
                }
                Cmd::Link { x: cx, y: cy, w, h, href, .. } if inside(*cx, *cy, *w, *h) => {
                    return format!("{{\"link\":{}}}", json_str(&out.links[*href as usize]));
                }
                _ => {}
            }
        }
        "{}".into()
    }

    /// Control info (as in hit_test) for a form control element, by node.
    pub fn control_for_node(&self, node: NodeId) -> String {
        let out = match self.page.as_ref().and_then(|p| p.out.as_ref()) {
            Some(o) => o,
            None => return "{}".into(),
        };
        for c in &out.dl {
            if let Cmd::Control { x, y, w, h, node: n } = c {
                if *n == node {
                    return self.control_info(node, *x, *y, *w, *h);
                }
            }
        }
        "{}".into()
    }

    fn control_info(&self, node: NodeId, x: f32, y: f32, w: f32, h: f32) -> String {
        let p = self.page.as_ref().unwrap();
        let e = p.dom.elem(node).unwrap();
        let kind = match e.name.as_str() {
            "input" => {
                let t = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                match t.as_str() {
                    "submit" | "image" => "submit".to_string(),
                    "checkbox" | "radio" | "reset" | "button" | "password" | "file" => t,
                    _ => "text".to_string(),
                }
            }
            "button" => {
                let t = e.attr("type").unwrap_or("submit").to_ascii_lowercase();
                if t == "submit" || t.is_empty() { "submit".into() } else { "button".into() }
            }
            "textarea" => "textarea".into(),
            "select" => "select".into(),
            _ => "other".into(),
        };
        let value = match kind.as_str() {
            "textarea" => p.values.get(&node).cloned().unwrap_or_else(|| p.dom.text_content(node)),
            "select" => p.values.get(&node).cloned().unwrap_or_default(),
            _ => p.values.get(&node).cloned().unwrap_or_else(|| e.attr("value").unwrap_or("").to_string()),
        };
        let mut opts = Vec::new();
        if kind == "select" {
            for o in p.dom.descendants(node) {
                if p.dom.is(o, "option") {
                    opts.push(format!(
                        "[{},{},{}]",
                        json_str(&boxtree::option_value(&p.dom, o)),
                        json_str(&boxtree::collapse_ws(&p.dom.text_content(o))),
                        p.dom.elem(o).and_then(|e| e.attr("selected")).is_some()
                    ));
                }
            }
        }
        format!(
            "{{\"control\":{},\"kind\":{},\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"value\":{},\"options\":[{}]}}",
            node, json_str(&kind), num(x), num(y), num(w), num(h), json_str(&value), opts.join(",")
        )
    }

    pub fn anchor_y(&self, name: &str) -> f32 {
        let p = match self.page.as_ref() {
            Some(p) => p,
            None => return -1.0,
        };
        let decoded = String::from_utf8_lossy(&url::percent_decode(name)).into_owned();
        let target = p.dom.descendants(Dom::ROOT).into_iter().find(|&n| {
            p.dom.elem(n).map(|e| e.id() == Some(decoded.as_str()) || (e.name == "a" && e.attr("name") == Some(decoded.as_str()))).unwrap_or(false)
        });
        let target = match target {
            Some(t) => t,
            None => return if decoded.is_empty() || decoded.eq_ignore_ascii_case("top") { 0.0 } else { -1.0 },
        };
        if let Some(out) = p.out.as_ref() {
            for c in &out.dl {
                if let Cmd::Anchor { y, node, .. } = c {
                    if *node == target {
                        return *y;
                    }
                }
            }
        }
        -1.0
    }

    pub fn set_value(&mut self, node: NodeId, v: &str) {
        if let Some(p) = self.page.as_mut() {
            p.values.insert(node, v.to_string());
        }
    }

    pub fn toggle(&mut self, node: NodeId) {
        let p = match self.page.as_mut() {
            Some(p) => p,
            None => return,
        };
        p.style_gen += 1;
        let e = match p.dom.elem(node) {
            Some(e) => e.clone(),
            None => return,
        };
        let is_radio = e.attr("type").map(|t| t.eq_ignore_ascii_case("radio")).unwrap_or(false);
        let cur = p.checked.get(&node).copied().unwrap_or(e.attr("checked").is_some());
        if is_radio {
            let name = e.attr("name").unwrap_or("").to_string();
            let form = p.dom.ancestor(node, "form");
            let others: Vec<NodeId> = p
                .dom
                .descendants(Dom::ROOT)
                .into_iter()
                .filter(|&n| {
                    n != node
                        && p.dom.elem(n).map(|o| o.name == "input" && o.attr("type").map(|t| t.eq_ignore_ascii_case("radio")).unwrap_or(false) && o.attr("name").unwrap_or("") == name).unwrap_or(false)
                        && p.dom.ancestor(n, "form") == form
                })
                .collect();
            for o in others {
                p.checked.insert(o, false);
            }
            p.checked.insert(node, true);
        } else {
            p.checked.insert(node, !cur);
        }
    }

    /// Does the document contain scripts or inline event handlers?
    pub fn has_scripts(&self) -> bool {
        let p = match self.page.as_ref() {
            Some(p) => p,
            None => return false,
        };
        p.dom.nodes.iter().any(|n| match &n.data {
            dom::NodeData::Element(e) => e.name == "script" || e.attrs.iter().any(|(k, _)| k.starts_with("on") && k.len() > 2) || e.attr("href").map(|h| h.trim_start().to_ascii_lowercase().starts_with("javascript:")).unwrap_or(false),
            _ => false,
        })
    }

    /// DOM snapshot for the page's JS runtime (see js.rs).
    pub fn js_snapshot(&self) -> String {
        self.page.as_ref().map(|p| p.js_snapshot()).unwrap_or_else(|| "{}".into())
    }

    /// Apply a JSON batch of mutation records from the JS runtime.
    /// Returns JSON {applied, title, resources:[...]} (new stylesheets/images to fetch).
    pub fn apply_mutations(&mut self, json: &str) -> String {
        let page = match self.page.as_mut() {
            Some(p) => p,
            None => return "{\"applied\":0,\"resources\":[]}".into(),
        };
        let recs = match js::parse_json(json) {
            Some(r) => r,
            None => return "{\"applied\":0,\"resources\":[]}".into(),
        };
        let n = page.apply_mutations(&recs);
        let res = if n > 0 { page.scan_resources() } else { Vec::new() };
        format!("{{\"applied\":{},\"title\":{},\"resources\":[{}]}}", n, json_str(&page.title), res.join(","))
    }

    /// Element rectangles in document coordinates (flat array).
    pub fn geometry_json(&self) -> String {
        self.page.as_ref().map(|p| p.geometry_json()).unwrap_or_else(|| "[]".into())
    }

    /// The element under (x, y), for event targeting; -1 when none.
    pub fn node_at(&self, x: f32, y: f32) -> i64 {
        self.page.as_ref().and_then(|p| p.node_at(x, y)).map(|n| n as i64).unwrap_or(-1)
    }

    /// Form submission (HTML §4.10.21.3) with application/x-www-form-urlencoded.
    /// `submitter` may be a submit button or the form element itself.
    pub fn submit(&self, submitter: NodeId) -> String {
        let p = match self.page.as_ref() {
            Some(p) => p,
            None => return "{}".into(),
        };
        if submitter >= p.dom.nodes.len() {
            return "{}".into();
        }
        let form = match if p.dom.is(submitter, "form") { Some(submitter) } else { p.dom.ancestor(submitter, "form") } {
            Some(f) => f,
            None => return "{}".into(),
        };
        let fe = p.dom.elem(form).unwrap();
        let mut pairs: Vec<(String, String)> = Vec::new();
        for n in p.dom.descendants(form) {
            let e = match p.dom.elem(n) {
                Some(e) => e,
                None => continue,
            };
            if e.attr("disabled").is_some() || p.dom.ancestor(n, "template").is_some() {
                continue;
            }
            let name = match e.attr("name") {
                Some(nm) if !nm.is_empty() => nm.to_string(),
                _ => {
                    if e.name == "input" && e.attr("type").map(|t| t.eq_ignore_ascii_case("image")).unwrap_or(false) && n == submitter {
                        pairs.push(("x".into(), "0".into()));
                        pairs.push(("y".into(), "0".into()));
                    }
                    continue;
                }
            };
            match e.name.as_str() {
                "input" => {
                    let t = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                    match t.as_str() {
                        "checkbox" | "radio" => {
                            if p.checked.get(&n).copied().unwrap_or(e.attr("checked").is_some()) {
                                pairs.push((name, e.attr("value").unwrap_or("on").to_string()));
                            }
                        }
                        "submit" | "button" | "reset" => {
                            if n == submitter && t == "submit" {
                                pairs.push((name, e.attr("value").unwrap_or("Submit").to_string()));
                            }
                        }
                        "image" => {
                            if n == submitter {
                                pairs.push((format!("{}.x", name), "0".into()));
                                pairs.push((format!("{}.y", name), "0".into()));
                            }
                        }
                        "file" => pairs.push((name, String::new())),
                        _ => pairs.push((name, p.values.get(&n).cloned().unwrap_or_else(|| e.attr("value").unwrap_or("").to_string()))),
                    }
                }
                "button" => {
                    if n == submitter {
                        pairs.push((name, e.attr("value").unwrap_or("").to_string()));
                    }
                }
                "textarea" => pairs.push((name, p.values.get(&n).cloned().unwrap_or_else(|| p.dom.text_content(n)))),
                "select" => {
                    let opts: Vec<NodeId> = p.dom.descendants(n).into_iter().filter(|&o| p.dom.is(o, "option")).collect();
                    let v = p.values.get(&n).cloned().or_else(|| {
                        opts.iter().copied().find(|&o| p.dom.elem(o).and_then(|e| e.attr("selected")).is_some()).or(opts.first().copied()).map(|o| boxtree::option_value(&p.dom, o))
                    });
                    if let Some(v) = v {
                        pairs.push((name, v));
                    }
                }
                _ => {}
            }
        }
        let body: Vec<String> = pairs.iter().map(|(k, v)| format!("{}={}", url::form_urlencode(&k.replace("\r\n", "\n").replace('\n', "\r\n")), url::form_urlencode(&v.replace("\r\n", "\n").replace('\n', "\r\n")))).collect();
        let body = body.join("&");
        let se = p.dom.elem(submitter);
        let action = se.and_then(|e| e.attr("formaction")).or(fe.attr("action")).unwrap_or("").trim().to_string();
        let method = se.and_then(|e| e.attr("formmethod")).or(fe.attr("method")).unwrap_or("get").to_ascii_lowercase();
        let mut target = if action.is_empty() { p.url.clone() } else { p.base.join(&action).unwrap_or(p.url.clone()) };
        target.fragment = None;
        if method == "post" {
            format!("{{\"url\":{},\"method\":\"POST\",\"body\":{},\"enctype\":\"application/x-www-form-urlencoded\"}}", json_str(&target.serialize()), json_str(&body))
        } else {
            target.query = Some(body);
            format!("{{\"url\":{},\"method\":\"GET\"}}", json_str(&target.serialize()))
        }
    }
}

fn collect_urls(v: &[css::CV], base: &Url, out: &mut Vec<String>) {
    for c in v {
        match c {
            css::CV::T(css::Tok::Url(u)) => {
                if let Ok(x) = base.join(u) {
                    out.push(x.serialize());
                }
            }
            css::CV::Func(f, args) if f == "url" => {
                for a in args {
                    if let css::CV::T(css::Tok::Str(u)) = a {
                        if let Ok(x) = base.join(u) {
                            out.push(x.serialize());
                        }
                    }
                }
            }
            css::CV::Func(_, args) => collect_urls(args, base, out),
            _ => {}
        }
    }
}

/// Rewrite url() values relative to the stylesheet's own URL into absolute
/// URLs (CSS Values §4.5.1: relative URLs resolve against the sheet).
fn rebase_sheet(sheet: &css::Stylesheet, slot: &SheetSlot) -> css::Stylesheet {
    let base = Url::parse(&slot.url).ok();
    let mut s = sheet.clone();
    if !slot.media.is_empty() {
        for r in &mut s.rules {
            let mut m = slot.media.clone();
            m.extend(r.media.drain(..));
            r.media = m;
        }
    }
    if let Some(base) = base {
        for r in &mut s.rules {
            for d in &mut r.decls {
                rebase_values(&mut d.value, &base);
            }
        }
    }
    s
}

fn rebase_values(v: &mut Vec<css::CV>, base: &Url) {
    for c in v.iter_mut() {
        match c {
            css::CV::T(css::Tok::Url(u)) => {
                if let Ok(x) = base.join(u) {
                    *u = x.serialize();
                }
            }
            css::CV::Func(f, args) => {
                if f == "url" {
                    for a in args.iter_mut() {
                        if let css::CV::T(css::Tok::Str(u)) = a {
                            if let Ok(x) = base.join(u) {
                                *u = x.serialize();
                            }
                        }
                    }
                } else {
                    rebase_values(args, base);
                }
            }
            _ => {}
        }
    }
}

fn flatten_slots(slots: &[SheetSlot], s: usize, out: &mut Vec<usize>) {
    for &i in &slots[s].imports {
        flatten_slots(slots, i, out);
    }
    out.push(s);
}

impl Page {
    /// Find stylesheets and images in the document that have not been seen
    /// yet (on load, and again after scripts change the DOM). Returns JSON
    /// resource entries for the host to fetch.
    fn scan_resources(&mut self) -> Vec<String> {
        let mut resources: Vec<String> = Vec::new();
        let mut tops = Vec::new();
        for n in self.dom.descendants(Dom::ROOT) {
            let e = match self.dom.elem(n) {
                Some(e) => e,
                None => continue,
            };
            if e.name != "style" && e.name != "link" && e.name != "img" && e.name != "input" && e.attr("background").is_none() {
                continue;
            }
            if self.dom.ancestor(n, "svg").is_some() || self.dom.ancestor(n, "template").is_some() {
                continue;
            }
            let media_v: Vec<css::MediaQueryList> = e.attr("media").map(|m| css::parse_media_query_list(&css::parse_component_values(m))).filter(|m| !m.is_empty()).into_iter().collect();
            if e.name == "style" {
                let ty = e.attr("type").unwrap_or("text/css").trim().to_ascii_lowercase();
                if !ty.is_empty() && ty != "text/css" {
                    continue;
                }
                let text = self.dom.text_content(n);
                match self.style_nodes.get(&n) {
                    Some((slot, old)) if *old == text => tops.push(*slot),
                    existing => {
                        let id = match existing {
                            Some((slot, _)) => *slot,
                            None => {
                                self.slots.push(SheetSlot { sheet: None, imports: Vec::new(), media: Vec::new(), url: self.base.serialize() });
                                self.slots.len() - 1
                            }
                        };
                        self.slots[id].media = media_v;
                        self.slots[id].imports.clear();
                        let base = self.base.clone();
                        resources.extend(self.fill_slot(id, &text, &base));
                        self.style_nodes.insert(n, (id, text));
                        tops.push(id);
                    }
                }
            } else if e.name == "link" {
                let rel = e.attr("rel").unwrap_or("").to_ascii_lowercase();
                let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
                if !rels.contains(&"stylesheet") || rels.contains(&"alternate") {
                    continue;
                }
                let us = match e.attr("href").and_then(|h| self.base.join(h).ok()) {
                    Some(u) => u.without_fragment().serialize(),
                    None => continue,
                };
                match self.link_nodes.get(&n) {
                    Some((slot, u)) if *u == us => tops.push(*slot),
                    _ => {
                        let id = self.slots.len();
                        self.slots.push(SheetSlot { sheet: None, imports: Vec::new(), media: media_v, url: us.clone() });
                        self.link_nodes.insert(n, (id, us.clone()));
                        tops.push(id);
                        resources.push(format!("{{\"id\":{},\"kind\":\"css\",\"url\":{}}}", id, json_str(&us)));
                    }
                }
            } else {
                let src = match e.name.as_str() {
                    "img" => e.attr("src"),
                    "input" if e.attr("type").map(|t| t.eq_ignore_ascii_case("image")).unwrap_or(false) => e.attr("src"),
                    _ => None,
                };
                let bg = e.attr("background").filter(|_| matches!(e.name.as_str(), "body" | "table" | "td" | "th" | "tr"));
                let mut found = Vec::new();
                for s in [src, bg].into_iter().flatten() {
                    let s = s.trim();
                    if s.is_empty() {
                        continue;
                    }
                    if let Ok(u) = self.base.join(s) {
                        found.push(u.serialize());
                    }
                }
                for us in found {
                    if !self.images.contains_key(&us) {
                        self.images.insert(us.clone(), ImgState::Loading);
                        resources.push(format!("{{\"id\":-1,\"kind\":\"img\",\"url\":{}}}", json_str(&us)));
                    }
                }
            }
        }
        if tops != self.top_slots {
            self.top_slots = tops;
            self.styles_dirty = true;
        }
        resources
    }

    /// Parse CSS text into slot `id`; returns JSON resource entries for @imports.
    fn fill_slot(&mut self, id: usize, text: &str, base: &Url) -> Vec<String> {
        let sheet = css::parse_stylesheet(text);
        let mut res = Vec::new();
        let depth = {
            let mut d = 0;
            let mut cur = id;
            while let Some(parent) = self.slots.iter().position(|s| s.imports.contains(&cur)) {
                d += 1;
                cur = parent;
            }
            d
        };
        for (u, media) in &sheet.imports {
            if depth > 4 {
                break;
            }
            if let Ok(abs) = base.join(u) {
                let nid = self.slots.len();
                let mut m = self.slots[id].media.clone();
                m.extend(media.iter().cloned());
                let us = abs.without_fragment().serialize();
                self.slots.push(SheetSlot { sheet: None, imports: Vec::new(), media: m, url: us.clone() });
                self.slots[id].imports.push(nid);
                res.push(format!("{{\"id\":{},\"kind\":\"css\",\"url\":{}}}", nid, json_str(&us)));
            }
        }
        self.slots[id].sheet = Some(sheet);
        self.styles_dirty = true;
        res
    }
}

pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn sniff_type(b: &[u8]) -> String {
    let head: Vec<u8> = b.iter().take(512).copied().skip_while(|c| c.is_ascii_whitespace()).collect();
    let lower: Vec<u8> = head.iter().map(|c| c.to_ascii_lowercase()).collect();
    if lower.starts_with(b"<!doctype html") || lower.starts_with(b"<html") || lower.starts_with(b"<head") || lower.starts_with(b"<body") || lower.starts_with(b"<p") || lower.starts_with(b"<div") || lower.starts_with(b"<!--") || lower.starts_with(b"<h1") || lower.starts_with(b"<title") {
        return "text/html".into();
    }
    if b.starts_with(b"\x89PNG") {
        return "image/png".into();
    }
    if b.starts_with(b"GIF8") {
        return "image/gif".into();
    }
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".into();
    }
    if b.iter().take(512).any(|&c| c == 0) {
        return "application/octet-stream".into();
    }
    "text/plain".into()
}

// ------------------------------------------------------------------ wasm ABI

#[cfg(target_arch = "wasm32")]
mod abi {
    use super::*;
    use core::cell::UnsafeCell;

    struct Global(UnsafeCell<Option<Engine>>);
    unsafe impl Sync for Global {}
    static ENGINE: Global = Global(UnsafeCell::new(None));

    fn eng() -> &'static mut Engine {
        unsafe {
            let g = &mut *ENGINE.0.get();
            if g.is_none() {
                *g = Some(Engine::new());
            }
            g.as_mut().unwrap()
        }
    }

    unsafe fn s<'a>(p: *const u8, n: usize) -> &'a str {
        if n == 0 {
            return "";
        }
        core::str::from_utf8_unchecked(core::slice::from_raw_parts(p, n))
    }
    unsafe fn b<'a>(p: *const u8, n: usize) -> &'a [u8] {
        if n == 0 {
            return &[];
        }
        core::slice::from_raw_parts(p, n)
    }
    fn out(v: Vec<u8>) {
        eng().out = v;
    }
    fn out_s(v: String) {
        eng().out = v.into_bytes();
    }

    #[no_mangle]
    pub extern "C" fn alloc(n: usize) -> *mut u8 {
        let mut v: Vec<u8> = Vec::with_capacity(n.max(1));
        let p = v.as_mut_ptr();
        core::mem::forget(v);
        p
    }
    #[no_mangle]
    pub unsafe extern "C" fn dealloc(p: *mut u8, n: usize) {
        drop(Vec::from_raw_parts(p, 0, n.max(1)));
    }
    #[no_mangle]
    pub extern "C" fn out_ptr() -> *const u8 {
        eng().out.as_ptr()
    }
    #[no_mangle]
    pub extern "C" fn out_len() -> usize {
        eng().out.len()
    }

    /// Parse an absolute URL → JSON {href, scheme, host, port} or {error}.
    #[no_mangle]
    pub unsafe extern "C" fn url_parse(p: *const u8, n: usize) -> i32 {
        match Url::parse(s(p, n)) {
            Ok(u) => {
                out_s(format!(
                    "{{\"href\":{},\"scheme\":{},\"host\":{},\"port\":{},\"fragment\":{},\"nofrag\":{}}}",
                    json_str(&u.serialize()),
                    json_str(&u.scheme),
                    json_str(u.host()),
                    u.port_or_default(),
                    json_str(u.fragment.as_deref().unwrap_or("")),
                    json_str(&u.without_fragment().serialize())
                ));
                0
            }
            Err(e) => {
                out_s(format!("{{\"error\":{}}}", json_str(&e)));
                -1
            }
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn url_join(bp: *const u8, bn: usize, rp: *const u8, rn: usize) -> i32 {
        let base = match Url::parse(s(bp, bn)) {
            Ok(u) => u,
            Err(_) => {
                return url_parse(rp, rn);
            }
        };
        match base.join(s(rp, rn)) {
            Ok(u) => {
                out_s(u.serialize());
                0
            }
            Err(e) => {
                out_s(e);
                -1
            }
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn http_build(mp: *const u8, mn: usize, up: *const u8, un: usize, bp: *const u8, bn: usize, cp: *const u8, cn: usize, now: f64) -> i32 {
        match Url::parse(s(up, un)) {
            Ok(u) => {
                let cookie = eng().jar.header_for(&u, now);
                out(http::build_request(s(mp, mn), &u, b(bp, bn), s(cp, cn), cookie.as_deref()));
                0
            }
            Err(e) => {
                out_s(e);
                -1
            }
        }
    }

    /// Parse a raw HTTP/1.1 response. Body is kept for load_document().
    #[no_mangle]
    pub unsafe extern "C" fn http_parse(p: *const u8, n: usize, mp: *const u8, mn: usize, up: *const u8, un: usize, now: f64) -> i32 {
        match http::parse_response(b(p, n), s(mp, mn)) {
            Ok(r) => {
                if let Ok(u) = Url::parse(s(up, un)) {
                    for (k, v) in &r.headers {
                        if k.eq_ignore_ascii_case("set-cookie") {
                            eng().jar.set(v, &u, now);
                        }
                    }
                }
                let hdrs: Vec<String> = r.headers.iter().map(|(k, v)| format!("[{},{}]", json_str(k), json_str(v))).collect();
                let ct = r.header("content-type").unwrap_or("").to_string();
                let loc = r.header("location").unwrap_or("").to_string();
                let json = format!(
                    "{{\"status\":{},\"reason\":{},\"headers\":[{}],\"location\":{},\"contentType\":{},\"length\":{}}}",
                    r.status,
                    json_str(&r.reason),
                    hdrs.join(","),
                    json_str(&loc),
                    json_str(&ct),
                    r.body.len()
                );
                let e = eng();
                e.body = r.body;
                e.content_type = ct;
                out_s(json);
                0
            }
            Err(e) => {
                out_s(e);
                -1
            }
        }
    }

    /// Copy of the last parsed body (for sub-resources fetched via the relay).
    #[no_mangle]
    pub extern "C" fn take_body() {
        let e = eng();
        let b = core::mem::take(&mut e.body);
        e.body = b.clone();
        e.out = b;
    }

    #[no_mangle]
    pub unsafe extern "C" fn set_body(p: *const u8, n: usize, cp: *const u8, cn: usize) {
        let v = b(p, n).to_vec();
        eng().set_body(v, s(cp, cn));
    }

    #[no_mangle]
    pub unsafe extern "C" fn data_url(p: *const u8, n: usize) -> i32 {
        match http::parse_data_url(s(p, n)) {
            Ok((ct, data)) => {
                eng().set_body(data, &ct);
                out_s(ct);
                0
            }
            Err(e) => {
                out_s(e);
                -1
            }
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn load_document(p: *const u8, n: usize) {
        let r = eng().load_document(s(p, n));
        out_s(r);
    }

    #[no_mangle]
    pub unsafe extern "C" fn add_stylesheet(id: usize, p: *const u8, n: usize, cp: *const u8, cn: usize) {
        let r = eng().add_stylesheet(id, b(p, n), s(cp, cn));
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn pending_images() {
        let r = eng().pending_bg_images();
        out_s(r);
    }

    #[no_mangle]
    pub unsafe extern "C" fn image_state(p: *const u8, n: usize, w: f32, h: f32, ok: i32) {
        if let Some(pg) = eng().page.as_mut() {
            pg.images.insert(s(p, n).to_string(), match ok {
                0 => ImgState::Failed,
                2 => ImgState::RatioOnly(w, h),
                _ => ImgState::Loaded(w, h),
            });
        }
    }

    #[no_mangle]
    pub extern "C" fn select_tab(id: u32) {
        eng().select_tab(id);
    }

    #[no_mangle]
    pub extern "C" fn close_tab(id: u32) {
        eng().close_tab(id);
    }

    #[no_mangle]
    pub extern "C" fn font_faces() {
        let r = eng().font_faces_json();
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn fonts_changed() {
        eng().fonts_changed();
    }

    #[no_mangle]
    pub extern "C" fn clear_cookies() {
        eng().jar = crate::cookies::Jar::default();
    }

    #[no_mangle]
    pub extern "C" fn cookie_count() -> i32 {
        eng().jar.len() as i32
    }

    #[no_mangle]
    pub extern "C" fn set_dark(d: i32) {
        eng().dark = d != 0;
    }

    #[no_mangle]
    pub extern "C" fn hover(x: f32, y: f32) -> i32 {
        eng().hover_at(x, y) as i32
    }

    #[no_mangle]
    pub extern "C" fn text_runs() {
        let r = eng().text_runs_json();
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn page_source() {
        let e = eng();
        let v = e.page.as_ref().map(|p| p.source.clone()).unwrap_or_default();
        e.out = v;
    }

    #[no_mangle]
    pub extern "C" fn layout(w: f32, h: f32) -> f32 {
        eng().layout(w, h)
    }

    #[no_mangle]
    pub extern "C" fn display_list(y0: f32, y1: f32) {
        let r = eng().display_list_json(y0, y1);
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn doc_info() {
        let r = eng().doc_info();
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn hit_test(x: f32, y: f32) {
        let r = eng().hit_test(x, y);
        out_s(r);
    }

    #[no_mangle]
    pub unsafe extern "C" fn anchor_y(p: *const u8, n: usize) -> f32 {
        eng().anchor_y(s(p, n))
    }

    #[no_mangle]
    pub unsafe extern "C" fn set_value(node: usize, p: *const u8, n: usize) {
        eng().set_value(node, s(p, n));
    }

    #[no_mangle]
    pub extern "C" fn toggle(node: usize) {
        eng().toggle(node);
    }

    #[no_mangle]
    pub unsafe extern "C" fn devtools_html(p: *const u8, n: usize) {
        let r = eng().devtools_html(s(p, n));
        out_s(r);
    }

    #[no_mangle]
    pub unsafe extern "C" fn devtools_command(p: *const u8, n: usize) {
        let r = eng().devtools_command(s(p, n));
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn devtools_box(node: usize) {
        let r = eng().devtools_box(node);
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn devtools_node(node: usize) {
        let r = eng().devtools_node(node);
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn devtools_selected() -> f64 {
        eng().devtools_selected() as f64
    }

    #[no_mangle]
    pub extern "C" fn devtools_panel() {
        let r = eng().devtools_panel();
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn devtools_reset() {
        eng().devtools_reset();
    }

    #[no_mangle]
    pub unsafe extern "C" fn cookie_list(up: *const u8, un: usize, now: f64) {
        let r = match Url::parse(s(up, un)) {
            Ok(u) => eng().jar.list_json(&u, now),
            Err(_) => "[]".into(),
        };
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn has_scripts() -> i32 {
        eng().has_scripts() as i32
    }

    #[no_mangle]
    pub extern "C" fn control_for_node(node: usize) {
        let r = eng().control_for_node(node);
        out_s(r);
    }

    /// Request with extra header fields (JSON [[k,v],...]); cookies only when `cookies` != 0.
    #[no_mangle]
    pub unsafe extern "C" fn http_build_ex(mp: *const u8, mn: usize, up: *const u8, un: usize, bp: *const u8, bn: usize, hp: *const u8, hn: usize, cookies: i32, now: f64) -> i32 {
        let u = match Url::parse(s(up, un)) {
            Ok(u) => u,
            Err(e) => {
                out_s(e);
                return -1;
            }
        };
        let mut headers = Vec::new();
        if let Some(js::J::Arr(list)) = js::parse_json(s(hp, hn)) {
            for h in list {
                if let Some(p) = h.as_arr() {
                    if let (Some(k), Some(v)) = (p.first().and_then(|x| x.as_str()), p.get(1).and_then(|x| x.as_str())) {
                        headers.push((k.to_string(), v.to_string()));
                    }
                }
            }
        }
        let cookie = if cookies != 0 { eng().jar.header_for(&u, now) } else { None };
        out(http::build_request_ex(s(mp, mn), &u, b(bp, bn), &headers, cookie.as_deref()));
        0
    }

    /// Parse a response for a script request: headers JSON + body in out; Set-Cookie
    /// is stored only when `cookies` != 0. Returns the status or -1.
    #[no_mangle]
    pub unsafe extern "C" fn http_parse_ex(p: *const u8, n: usize, mp: *const u8, mn: usize, up: *const u8, un: usize, now: f64, cookies: i32) -> i32 {
        match http::parse_response(b(p, n), s(mp, mn)) {
            Ok(r) => {
                if cookies != 0 {
                    if let Ok(u) = Url::parse(s(up, un)) {
                        for (k, v) in &r.headers {
                            if k.eq_ignore_ascii_case("set-cookie") {
                                eng().jar.set(v, &u, now);
                            }
                        }
                    }
                }
                let hdrs: Vec<String> = r.headers.iter().map(|(k, v)| format!("[{},{}]", json_str(k), json_str(v))).collect();
                let e = eng();
                e.body = r.body;
                out_s(format!("{{\"status\":{},\"reason\":{},\"headers\":[{}]}}", r.status, json_str(&r.reason), hdrs.join(",")));
                r.status as i32
            }
            Err(e) => {
                out_s(e);
                -1
            }
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn script_cookies(up: *const u8, un: usize, now: f64) {
        let r = match Url::parse(s(up, un)) {
            Ok(u) => eng().jar.script_cookies(&u, now),
            Err(_) => String::new(),
        };
        out_s(r);
    }

    #[no_mangle]
    pub unsafe extern "C" fn set_script_cookie(p: *const u8, n: usize, up: *const u8, un: usize, now: f64) {
        if let Ok(u) = Url::parse(s(up, un)) {
            eng().jar.set_from_script(s(p, n), &u, now);
        }
    }

    #[no_mangle]
    pub extern "C" fn js_snapshot() {
        let r = eng().js_snapshot();
        out_s(r);
    }

    #[no_mangle]
    pub unsafe extern "C" fn apply_mutations(p: *const u8, n: usize) {
        let r = eng().apply_mutations(s(p, n));
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn geometry() {
        let r = eng().geometry_json();
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn node_at(x: f32, y: f32) -> f64 {
        eng().node_at(x, y) as f64
    }

    #[no_mangle]
    pub extern "C" fn set_scripting(on: i32) {
        eng().scripting = on != 0;
    }

    /// Fragment parsing for the JS runtime's innerHTML (used inside the worker).
    #[no_mangle]
    pub unsafe extern "C" fn parse_fragment(p: *const u8, n: usize, cp: *const u8, cn: usize) {
        let r = js::parse_fragment(s(p, n), s(cp, cn));
        out_s(r);
    }

    #[no_mangle]
    pub extern "C" fn submit(node: usize) {
        let r = eng().submit(node);
        out_s(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn end_to_end() {
        let mut e = Engine::new();
        e.set_body(
            b"<!doctype html><title>T</title><style>p{color:red} .x{margin:10px auto;width:50%} li{list-style:square}</style><h1>Hello</h1><p class=x>Some <a href='/a'>link</a> text that is long enough to wrap around in a narrow viewport okay.</p><ul><li>one<li>two</ul><table border=1><tr><td>a<td>bbbbbb</table><form action=/s><input name=q value=hi><input type=submit></form><div style='display:flex'><div style='flex:1'>A</div><div style='width:50px'>B</div></div>".to_vec(),
            "text/html; charset=utf-8",
        );
        let info = e.load_document("http://example.com/dir/page.html");
        assert!(info.contains("\"title\":\"T\""));
        let h = e.layout(400.0, 300.0);
        assert!(h > 100.0, "height {}", h);
        let dl = e.display_list_json(0.0, 10000.0);
        assert!(dl.contains("Hello"));
        assert!(dl.contains("\\u25aa") || dl.contains("\u{25AA}"));
        let out = e.page.as_ref().unwrap().out.as_ref().unwrap();
        assert!(out.links.iter().any(|l| l == "http://example.com/a"));
        // form submission
        let input = e.page.as_ref().unwrap().dom.descendants(0).into_iter().find(|&n| e.page.as_ref().unwrap().dom.elem(n).map(|el| el.attr("type") == Some("submit")).unwrap_or(false)).unwrap();
        let s = e.submit(input);
        assert!(s.contains("http://example.com/s?q=hi"), "{}", s);
    }

    #[test]
    fn hover_and_dark() {
        let mut e = Engine::new();
        e.set_body(b"<meta name=color-scheme content='light dark'><style>a{color:blue} a:hover{color:red} @media (prefers-color-scheme: dark){p{color:#abcdef}}</style><p>t</p><a href=x>link</a>".to_vec(), "text/html");
        e.load_document("http://h/");
        e.layout(400.0, 300.0);
        assert!(e.display_list_json(0.0, 1e9).contains("#0000ff"));
        let out = e.page.as_ref().unwrap().out.as_ref().unwrap();
        let (lx, ly) = out.dl.iter().find_map(|c| if let Cmd::Link { x, y, .. } = c { Some((*x + 1.0, *y + 1.0)) } else { None }).unwrap();
        assert!(e.hover_at(lx, ly));
        e.layout(400.0, 300.0);
        assert!(e.display_list_json(0.0, 1e9).contains("#ff0000"));
        e.dark = true;
        e.layout(400.0, 300.0);
        let dl = e.display_list_json(0.0, 1e9);
        assert!(dl.contains("#abcdef"));
        assert_eq!(e.page.as_ref().unwrap().out.as_ref().unwrap().canvas_bg, Color::rgb(0x12, 0x12, 0x12));
    }
}
