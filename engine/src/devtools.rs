//! Developer tools: the model and the UI.
//!
//! The tools are a web page generated here and rendered by this engine in a
//! pane of the browser (both builds), so one implementation serves the native
//! and the web version. Links with the `devtools:` scheme are commands
//! (select a node, expand it, switch panels…) that the host passes to
//! `Engine::devtools_command`. Data that lives in the host — console
//! messages, the network log, scripts, cookies and storage — comes in as JSON.

use crate::dom::{Dom, NodeData, NodeId};
use crate::js::{parse_json, J};
use crate::layout::Cmd;
use crate::style::{Display, Float, LP, Style};
use crate::{escape_html as esc, json_str, num, Engine};
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Default, Clone)]
pub struct DevState {
    pub panel: String,
    pub selected: Option<NodeId>,
    pub expanded: BTreeSet<NodeId>,
    /// identity of the document the selection belongs to (node count at load)
    doc_key: usize,
    pub source: usize,
    pub net: Option<usize>,
    pub filter: String,
    pub sidebar: String,
}

const PANELS: [(&str, &str); 5] = [("elements", "Elements"), ("console", "Console"), ("network", "Network"), ("sources", "Sources"), ("storage", "Storage")];

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push('…');
        t
    }
}

fn lp(v: &LP) -> String {
    match v {
        LP::Auto => "auto".into(),
        LP::L { px, pct } => {
            if *pct == 0.0 {
                format!("{}px", num(*px))
            } else if *px == 0.0 {
                format!("{}%", num(*pct))
            } else {
                format!("calc({}% + {}px)", num(*pct), num(*px))
            }
        }
    }
}

fn lc(s: &str) -> String {
    // Debug names of style enums → CSS keywords (TableRowGroup → table-row-group)
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The computed values the tools show (a readable subset of `Style`).
fn computed_list(st: &Style) -> Vec<(&'static str, String)> {
    let sides = |v: &[LP; 4]| format!("{} {} {} {}", lp(&v[0]), lp(&v[1]), lp(&v[2]), lp(&v[3]));
    let mut v: Vec<(&'static str, String)> = alloc::vec![
        ("display", lc(&format!("{:?}", st.display))),
        ("position", lc(&format!("{:?}", st.position))),
        ("float", lc(&format!("{:?}", st.float))),
        ("width", lp(&st.width)),
        ("height", lp(&st.height)),
        ("min-width", lp(&st.min_width)),
        ("max-width", if st.max_width.is_auto() { "none".into() } else { lp(&st.max_width) }),
        ("min-height", lp(&st.min_height)),
        ("max-height", if st.max_height.is_auto() { "none".into() } else { lp(&st.max_height) }),
        ("box-sizing", if st.border_box { "border-box".into() } else { "content-box".into() }),
        ("margin", sides(&st.margin)),
        ("padding", sides(&st.padding)),
        ("border-width", format!("{}px {}px {}px {}px", num(st.border_width[0]), num(st.border_width[1]), num(st.border_width[2]), num(st.border_width[3]))),
        ("border-style", format!("{} {} {} {}", lc(&format!("{:?}", st.border_style[0])), lc(&format!("{:?}", st.border_style[1])), lc(&format!("{:?}", st.border_style[2])), lc(&format!("{:?}", st.border_style[3])))),
        ("border-color", st.border_color.iter().map(|c| c.unwrap_or(st.color).css()).collect::<Vec<_>>().join(" ")),
        ("border-radius", format!("{}px", num(st.border_radius))),
        ("top", lp(&st.inset[0])),
        ("right", lp(&st.inset[1])),
        ("bottom", lp(&st.inset[2])),
        ("left", lp(&st.inset[3])),
        ("z-index", if st.z_index == 0 { "auto".into() } else { st.z_index.to_string() }),
        ("color", st.color.css()),
        ("background-color", st.background_color.css()),
        ("background-image", st.background_image.as_ref().map(|u| format!("url(\"{}\")", u)).unwrap_or_else(|| "none".into())),
        ("font-family", st.font_family.clone()),
        ("font-size", format!("{}px", num(st.font_size))),
        ("font-weight", st.font_weight.to_string()),
        ("font-style", if st.italic { "italic".into() } else { "normal".into() }),
        ("line-height", lc(&format!("{:?}", st.line_height))),
        ("text-align", lc(&format!("{:?}", st.text_align))),
        ("text-transform", lc(&format!("{:?}", st.text_transform))),
        ("white-space", lc(&format!("{:?}", st.white_space))),
        ("letter-spacing", format!("{}px", num(st.letter_spacing))),
        ("vertical-align", lc(&format!("{:?}", st.vertical_align))),
        ("visibility", if st.visible { "visible".into() } else { "hidden".into() }),
        ("opacity", num(st.opacity)),
        ("overflow", if st.overflow_hidden { "hidden".into() } else { "visible".into() }),
        ("list-style-type", lc(&format!("{:?}", st.list_style_type))),
    ];
    if matches!(st.display, Display::Flex | Display::InlineFlex) {
        v.push(("flex-direction", format!("{}{}", if st.flex_row { "row" } else { "column" }, if st.flex_reverse { "-reverse" } else { "" })));
        v.push(("flex-wrap", if st.flex_wrap { "wrap".into() } else { "nowrap".into() }));
        v.push(("justify-content", lc(&format!("{:?}", st.justify_content))));
        v.push(("align-items", lc(&format!("{:?}", st.align_items))));
        v.push(("gap", format!("{}px {}px", num(st.row_gap), num(st.column_gap))));
    }
    if matches!(st.display, Display::Grid | Display::InlineGrid) {
        v.push(("grid-template-columns", format!("{} tracks", st.grid_cols.len())));
        v.push(("grid-template-rows", format!("{} tracks", st.grid_rows.len())));
        v.push(("gap", format!("{}px {}px", num(st.row_gap), num(st.column_gap))));
    }
    v.push(("flex", format!("{} {} {}", num(st.flex_grow), num(st.flex_shrink), lp(&st.flex_basis))));
    if st.float == Float::None {
        v.retain(|(k, _)| *k != "float");
    }
    v
}

fn get<'a>(o: &'a J, k: &str) -> Option<&'a J> {
    if let J::Obj(v) = o {
        v.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    } else {
        None
    }
}
fn s_of(j: Option<&J>) -> String {
    match j {
        Some(J::Str(s)) => s.clone(),
        Some(J::Num(n)) => num(*n as f32),
        Some(J::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

const CSS: &str = r#"
*{box-sizing:border-box}
html,body{margin:0;background:#fff;color:#1f2328;font:12px/1.5 system-ui,sans-serif}
a{color:inherit;text-decoration:none}
nav{display:flex;align-items:center;gap:2px;padding:0 6px;height:30px;overflow:hidden;background:#f3f3f3;border-bottom:1px solid #d0d0d0;white-space:nowrap}
nav a{padding:5px 10px;color:#555;border-bottom:2px solid transparent}
nav a.on{color:#111;border-bottom-color:#1a73e8}
nav .sp{flex:1}
nav .tool{color:#1a73e8}
nav .js{font-size:11px;padding:1px 6px;border-radius:8px;background:#e8e8e8;color:#444}
.split{display:flex;align-items:flex-start}
.tree{flex:1;padding:4px 0;font:12px/1.55 monospace;white-space:nowrap;min-width:0;overflow:hidden}
.side{width:42%;flex:none;border-left:1px solid #ddd;min-height:400px;overflow:hidden}
.n{padding-right:8px}
.n.sel{background:#cfe8fc}
.tg{display:inline-block;width:14px;color:#777}
.tag{color:#881280}.an{color:#994500}.av{color:#1a1aa6}.tx{color:#222}.cm{color:#236e25}
h3{margin:0;padding:4px 8px;font-size:11px;font-weight:600;background:#f3f3f3;border-top:1px solid #ddd;border-bottom:1px solid #ddd;color:#333}
.rule{padding:4px 8px;border-bottom:1px solid #eee;font:12px/1.5 monospace}
.rule .src{float:right;color:#888;font:11px system-ui,sans-serif}
.rule .sel{color:#1f2328}
.d{padding-left:16px}.d .k{color:#c80000}.d .v{color:#1f2328}.d.over{text-decoration:line-through;color:#999}
table{border-collapse:collapse;width:100%}
td,th{padding:3px 8px;border-bottom:1px solid #eee;text-align:left;vertical-align:top;font:12px/1.45 monospace;word-break:break-all}
th{font:600 11px system-ui,sans-serif;color:#555;background:#f8f8f8}
.kv td:first-child{color:#c80000;white-space:nowrap;width:40%}
.box{margin:10px auto;text-align:center;font:11px monospace;width:92%}
.bm{border:1px dashed #333;padding:4px 8px;background:#f9cc9d}
.bb{border:1px solid #000;padding:4px 8px;background:#fddd9b}
.bp{border:1px dashed #333;padding:4px 8px;background:#c3d08b}
.bc{border:1px solid #333;padding:6px;background:#8cb6c0}
.lbl{display:block;text-align:left;font-size:10px;color:#333}
.c{padding:3px 8px;border-bottom:1px solid #f0f0f0;font:12px/1.45 monospace;white-space:pre-wrap;word-wrap:break-word}
.c.error{color:#c00;background:#fff0f0;border-color:#fdd}
.c.warn{color:#7a5300;background:#fffbe5;border-color:#fff0b3}
.c.input{color:#1a73e8}
.c.result{color:#444}
.c.info{color:#1f2328}
.empty{padding:16px;color:#888}
.filters{padding:3px 8px;border-bottom:1px solid #ddd;background:#fafafa}
.filters a{margin-right:10px;color:#666}.filters a.on{color:#1a73e8;font-weight:600}
.row.on td{background:#cfe8fc}
.st4{color:#c00}
pre{margin:0;padding:6px 8px;font:12px/1.5 monospace;white-space:pre}
.ln{color:#999;display:inline-block;width:42px;text-align:right;margin-right:10px}
.list a{display:block;padding:3px 8px;border-bottom:1px solid #eee;white-space:nowrap;overflow:hidden}
.list a.on{background:#cfe8fc}
.hint{padding:6px 8px;color:#777}
@media (prefers-color-scheme: dark){
 html,body{background:#202124;color:#e3e3e3}
 nav{background:#2b2c2f;border-color:#3c3c3c} nav a{color:#aaa} nav a.on{color:#fff;border-color:#8ab4f8} nav .tool{color:#8ab4f8} nav .js{background:#3c3c3c;color:#ccc}
 .side{border-color:#3c3c3c} .n.sel{background:#28456b}
 .tag{color:#5db0d7}.an{color:#9bbbdc}.av{color:#f29766}.tx{color:#e3e3e3}.cm{color:#898989}
 h3{background:#2b2c2f;border-color:#3c3c3c;color:#ccc} .rule{border-color:#333} .rule .sel{color:#e3e3e3}
 .d .k{color:#5db0d7}.d .v{color:#e3e3e3}
 td,th{border-color:#333} th{background:#2b2c2f;color:#bbb} .kv td:first-child{color:#5db0d7}
 .c{border-color:#2b2b2b} .c.error{color:#f28b82;background:#3b2020;border-color:#5c2b2b} .c.warn{color:#fdd663;background:#3a321c;border-color:#5c4b1c} .c.input{color:#8ab4f8} .c.result{color:#bbb} .c.info{color:#e3e3e3}
 .filters{background:#26272a;border-color:#3c3c3c} .row.on td,.list a.on{background:#28456b} .list a{border-color:#333}
 .bm{background:#7a5a3a}.bb{background:#7d6a3a}.bp{background:#5e6b3a}.bc{background:#3e6470}
}
"#;

impl Engine {
    fn dev(&mut self) -> &mut DevState {
        let tab = self.current_tab;
        let key = self.page.as_ref().map(|p| p.dom.nodes.len().min(1)).unwrap_or(0);
        let st = self.devtools.entry(tab).or_default();
        if st.panel.is_empty() {
            st.panel = "elements".into();
            st.sidebar = "styles".into();
        }
        let _ = key;
        st
    }

    /// Make sure the selection belongs to the current document.
    fn dev_sync(&mut self) {
        let (len, url) = match self.page.as_ref() {
            Some(p) => (p.dom.nodes.len(), p.url.serialize()),
            None => (0, String::new()),
        };
        let key = len ^ url.len().wrapping_mul(7919) ^ url.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
        let page_ok = self.page.is_some();
        let st = self.dev();
        if st.doc_key != key {
            // a new document: keep the panel, reset the selection
            let doc_changed = st.doc_key != 0 && st.selected.map(|n| n >= len).unwrap_or(false);
            if st.doc_key == 0 || doc_changed || !page_ok {
                st.selected = None;
                st.expanded.clear();
            }
            st.doc_key = key;
        }
        if let Some(n) = st.selected {
            if n >= len {
                st.selected = None;
            }
        }
    }

    /// Reset the devtools selection (call when a new document is loaded).
    pub fn devtools_reset(&mut self) {
        let st = self.dev();
        st.selected = None;
        st.expanded.clear();
        st.doc_key = 0;
        st.source = 0;
        st.net = None;
    }

    pub fn devtools_selected(&mut self) -> i64 {
        self.dev_sync();
        self.dev().selected.map(|n| n as i64).unwrap_or(-1)
    }

    pub fn devtools_panel(&mut self) -> String {
        self.dev().panel.clone()
    }

    /// Run a devtools command ("select/12", "toggle/12", "panel/console", "reveal/12" …).
    /// Returns JSON: {"rerender":bool, "highlight":node|-1, "action":…}
    pub fn devtools_command(&mut self, cmd: &str) -> String {
        self.dev_sync();
        let cmd = cmd.trim_start_matches("devtools:");
        let (verb, arg) = cmd.split_once('/').unwrap_or((cmd, ""));
        let n: Option<NodeId> = arg.parse().ok();
        let len = self.page.as_ref().map(|p| p.dom.nodes.len()).unwrap_or(0);
        let parents: Vec<NodeId> = match (n, self.page.as_ref()) {
            (Some(n), Some(p)) if n < len => {
                let mut v = Vec::new();
                let mut c = p.dom.nodes[n].parent;
                while let Some(x) = c {
                    v.push(x);
                    c = p.dom.nodes[x].parent;
                }
                v
            }
            _ => Vec::new(),
        };
        let st = self.dev();
        let mut action = String::new();
        match verb {
            "panel" => {
                if PANELS.iter().any(|p| p.0 == arg) {
                    st.panel = arg.to_string();
                }
            }
            "side" => st.sidebar = arg.to_string(),
            "select" | "reveal" => {
                if let Some(n) = n.filter(|&n| n < len) {
                    st.selected = Some(n);
                    for p in parents {
                        st.expanded.insert(p);
                    }
                    if verb == "reveal" {
                        st.panel = "elements".into();
                        action = "scroll-to-selection".into();
                    }
                }
            }
            "toggle" => {
                if let Some(n) = n {
                    if !st.expanded.remove(&n) {
                        st.expanded.insert(n);
                    }
                }
            }
            "source" => st.source = arg.parse().unwrap_or(0),
            "net" => st.net = arg.parse().ok(),
            "filter" => st.filter = arg.to_string(),
            "edit-attr" | "edit-text" | "delete" | "pick" | "clear-console" | "js" | "close" | "storage-clear" | "dock" => {
                // handled by the host (needs the page's scripts or browser state)
                action = format!("{}/{}", verb, arg);
            }
            _ => {}
        }
        let hl = st.selected.map(|n| n as i64).unwrap_or(-1);
        format!("{{\"highlight\":{},\"action\":{}}}", hl, json_str(&action))
    }

    /// {"type":1|3|8, "tag", "attrs":[[k,v]], "text"} for one node (editing helpers).
    pub fn devtools_node(&self, node: NodeId) -> String {
        let p = match self.page.as_ref() {
            Some(p) if node < p.dom.nodes.len() => p,
            _ => return "{}".into(),
        };
        match &p.dom.nodes[node].data {
            NodeData::Element(e) => {
                let attrs: Vec<String> = e.attrs.iter().map(|(k, v)| format!("[{},{}]", json_str(k), json_str(v))).collect();
                format!("{{\"type\":1,\"tag\":{},\"attrs\":[{}]}}", json_str(&e.name), attrs.join(","))
            }
            NodeData::Text(t) => format!("{{\"type\":3,\"text\":{}}}", json_str(t)),
            NodeData::Comment(t) => format!("{{\"type\":8,\"text\":{}}}", json_str(t)),
            _ => "{}".into(),
        }
    }

    /// Geometry for highlighting `node` in the page: border box plus margin,
    /// border and padding widths (px), and a label.
    pub fn devtools_box(&self, node: NodeId) -> String {
        let p = match self.page.as_ref() {
            Some(p) => p,
            None => return "{}".into(),
        };
        let out = match p.out.as_ref() {
            Some(o) => o,
            None => return "{}".into(),
        };
        let mut r: Option<(f32, f32, f32, f32)> = None;
        for c in &out.dl {
            if let Cmd::Area { x, y, w, h, node: n } | Cmd::Control { x, y, w, h, node: n } | Cmd::Link { x, y, w, h, node: n, .. } = c {
                if *n == node {
                    r = Some(match r {
                        None => (*x, *y, *x + *w, *y + *h),
                        Some(a) => (a.0.min(*x), a.1.min(*y), a.2.max(*x + *w), a.3.max(*y + *h)),
                    });
                }
            }
        }
        let (x0, y0, x1, y1) = match r {
            Some(r) => r,
            None => return "{}".into(),
        };
        let w = x1 - x0;
        let st = p.style_cache.as_ref().and_then(|(_, v)| v.get(node)).and_then(|s| s.as_ref()).map(|s| &s.normal);
        let cbw = p.last_layout.0;
        let four = |f: &dyn Fn(usize) -> f32| format!("[{},{},{},{}]", num(f(0)), num(f(1)), num(f(2)), num(f(3)));
        let (m, b, pd) = match st {
            Some(st) => (four(&|i| st.margin[i].resolve(cbw).max(0.0)), four(&|i| st.border_width[i]), four(&|i| st.padding[i].resolve(cbw))),
            None => ("[0,0,0,0]".into(), "[0,0,0,0]".into(), "[0,0,0,0]".into()),
        };
        let label = match p.dom.elem(node) {
            Some(e) => {
                let mut l = e.name.clone();
                if let Some(id) = e.id() {
                    l.push('#');
                    l.push_str(id);
                }
                if let Some(c) = e.attr("class") {
                    for c in c.split_ascii_whitespace().take(3) {
                        l.push('.');
                        l.push_str(c);
                    }
                }
                format!("{}  {} × {}", l, num(rnd(w)), num(rnd(y1 - y0)))
            }
            None => String::new(),
        };
        format!("{{\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"m\":{},\"b\":{},\"p\":{},\"label\":{}}}", num(x0), num(y0), num(w), num(y1 - y0), m, b, pd, json_str(&label))
    }

    /// The devtools page for the current tab's document. `extra` is host
    /// data (JSON): console, network, scripts, cookies, local, session, js, pick.
    pub fn devtools_html(&mut self, extra: &str) -> String {
        self.dev_sync();
        let x = parse_json(extra).unwrap_or(J::Null);
        let st = self.dev().clone();
        let js_state = s_of(get(&x, "js"));
        let picking = matches!(get(&x, "pick"), Some(J::Bool(true)));
        let mut h = String::with_capacity(32 * 1024);
        h.push_str("<!DOCTYPE html><html><head><meta name=\"color-scheme\" content=\"light dark\"><title>Developer tools</title><style>");
        h.push_str(CSS);
        h.push_str("</style></head><body><nav>");
        for (id, label) in PANELS {
            let mut lab = label.to_string();
            if id == "console" {
                if let Some(J::Arr(c)) = get(&x, "console") {
                    let errs = c.iter().filter(|e| e.as_arr().and_then(|a| a.first()).and_then(|l| l.as_str()) == Some("error")).count();
                    if errs > 0 {
                        lab = format!("{} ({} ✖)", label, errs);
                    }
                }
            }
            h.push_str(&format!("<a href=\"devtools:panel/{}\"{}>{}</a>", id, if st.panel == id { " class=\"on\"" } else { "" }, esc(&lab)));
        }
        h.push_str("<span class=\"sp\"></span>");
        h.push_str(&format!("<a class=\"tool\" href=\"devtools:pick/\">{}</a>", if picking { "⌖ Picking… (click the page)" } else { "⌖ Inspect" }));
        if !js_state.is_empty() {
            h.push_str(&format!("<span class=\"js\">JS: {}</span>", esc(&js_state)));
        }
        h.push_str("<a class=\"tool\" href=\"devtools:close/\">✕</a></nav>");
        match st.panel.as_str() {
            "console" => self.dt_console(&mut h, &x, &st),
            "network" => self.dt_network(&mut h, &x, &st),
            "sources" => self.dt_sources(&mut h, &x, &st),
            "storage" => self.dt_storage(&mut h, &x),
            _ => self.dt_elements(&mut h, &st),
        }
        h.push_str("</body></html>");
        h
    }

    fn dt_elements(&mut self, h: &mut String, st: &DevState) {
        let p = match self.page.as_ref() {
            Some(p) => p,
            None => {
                h.push_str("<p class=\"empty\">No document.</p>");
                return;
            }
        };
        h.push_str("<div class=\"split\"><div class=\"tree\">");
        let dom = &p.dom;
        let mut lines = 0usize;
        // iterative tree walk: (node, depth, closing?)
        let mut stack: Vec<(NodeId, usize, bool)> = dom.nodes[Dom::ROOT].children.iter().rev().map(|&c| (c, 0, false)).collect();
        while let Some((n, depth, closing)) = stack.pop() {
            lines += 1;
            if lines > 6000 {
                h.push_str("<div class=\"n\">… (more nodes not shown)</div>");
                break;
            }
            let pad = 6 + depth * 14;
            let sel = st.selected == Some(n);
            let cls = if sel { "n sel" } else { "n" };
            if closing {
                if let NodeData::Element(e) = &dom.nodes[n].data {
                    h.push_str(&format!("<div class=\"{}\" style=\"padding-left:{}px\"><span class=\"tg\"></span><a href=\"devtools:select/{}\"><span class=\"tag\">&lt;/{}&gt;</span></a></div>", cls, pad, n, esc(&e.name)));
                }
                continue;
            }
            match &dom.nodes[n].data {
                NodeData::Element(e) => {
                    let kids: Vec<NodeId> = dom.nodes[n].children.iter().copied().filter(|&c| !matches!(&dom.nodes[c].data, NodeData::Text(t) if t.trim().is_empty())).collect();
                    let open = st.expanded.contains(&n) || (st.expanded.is_empty() && (e.name == "html" || e.name == "body"));
                    let only_text = kids.len() == 1 && matches!(dom.nodes[kids[0]].data, NodeData::Text(_));
                    let mut line = format!("<div class=\"{}\" style=\"padding-left:{}px\"{}>", cls, pad, if sel { " id=\"sel\"" } else { "" });
                    if kids.is_empty() || only_text {
                        line.push_str("<span class=\"tg\"></span>");
                    } else {
                        line.push_str(&format!("<a class=\"tg\" href=\"devtools:toggle/{}\">{}</a>", n, if open { "▾" } else { "▸" }));
                    }
                    line.push_str(&format!("<a href=\"devtools:select/{}\"><span class=\"tag\">&lt;{}</span>", n, esc(&e.name)));
                    for (k, v) in &e.attrs {
                        line.push_str(&format!(" <span class=\"an\">{}</span>=<span class=\"av\">\"{}\"</span>", esc(k), esc(&trunc(v, 80))));
                    }
                    line.push_str("<span class=\"tag\">&gt;</span></a>");
                    if only_text {
                        if let NodeData::Text(t) = &dom.nodes[kids[0]].data {
                            line.push_str(&format!("<a class=\"tx\" href=\"devtools:select/{}\">{}</a><span class=\"tag\">&lt;/{}&gt;</span>", kids[0], esc(&trunc(t.trim(), 120)), esc(&e.name)));
                        }
                    } else if !kids.is_empty() && !open {
                        line.push_str(&format!("…<span class=\"tag\">&lt;/{}&gt;</span>", esc(&e.name)));
                    } else if kids.is_empty() && !is_void(&e.name) {
                        line.push_str(&format!("<span class=\"tag\">&lt;/{}&gt;</span>", esc(&e.name)));
                    }
                    line.push_str("</div>");
                    h.push_str(&line);
                    if open && !only_text && !kids.is_empty() {
                        stack.push((n, depth, true));
                        for &c in kids.iter().take(1000).rev() {
                            stack.push((c, depth + 1, false));
                        }
                    }
                }
                NodeData::Text(t) => {
                    if !t.trim().is_empty() {
                        h.push_str(&format!("<div class=\"{}\" style=\"padding-left:{}px\"><span class=\"tg\"></span><a class=\"tx\" href=\"devtools:select/{}\">\"{}\"</a></div>", cls, pad, n, esc(&trunc(t.trim(), 160))));
                    }
                }
                NodeData::Comment(t) => h.push_str(&format!("<div class=\"{}\" style=\"padding-left:{}px\"><span class=\"tg\"></span><span class=\"cm\">&lt;!--{}--&gt;</span></div>", cls, pad, esc(&trunc(t, 120)))),
                NodeData::Doctype(name) => h.push_str(&format!("<div class=\"n\" style=\"padding-left:{}px\"><span class=\"tg\"></span><span class=\"cm\">&lt;!DOCTYPE {}&gt;</span></div>", pad, esc(name))),
                NodeData::Document => {}
            }
        }
        h.push_str("</div><div class=\"side\">");
        match st.selected.filter(|&n| n < dom.nodes.len()) {
            None => h.push_str("<p class=\"empty\">Select an element in the tree, or use ⌖ Inspect and click the page.</p>"),
            Some(n) => self.dt_sidebar(h, n, st),
        }
        h.push_str("</div></div>");
    }

    fn dt_sidebar(&mut self, h: &mut String, n: NodeId, st: &DevState) {
        let (vw, vh) = self.page.as_ref().map(|p| p.last_layout).unwrap_or((0.0, 0.0));
        let dark = self.dark;
        let p = self.page.as_mut().unwrap();
        h.push_str("<div class=\"filters\">");
        for (id, label) in [("styles", "Styles"), ("computed", "Computed"), ("box", "Box model"), ("attrs", "Attributes")] {
            h.push_str(&format!("<a href=\"devtools:side/{}\"{}>{}</a>", id, if st.sidebar == id || (st.sidebar.is_empty() && id == "styles") { " class=\"on\"" } else { "" }, label));
        }
        h.push_str("</div>");
        let e = match p.dom.elem(n) {
            Some(e) => e.clone(),
            None => {
                if let NodeData::Text(t) = &p.dom.nodes[n].data {
                    h.push_str(&format!("<h3>Text node</h3><pre>{}</pre><p class=\"hint\"><a href=\"devtools:edit-text/{}\">✎ Edit text</a></p>", esc(&trunc(t, 4000)), n));
                }
                return;
            }
        };
        h.push_str(&format!("<p class=\"hint\"><a href=\"devtools:edit-attr/{}\">✎ Edit attribute</a> · <a href=\"devtools:delete/{}\">✕ Delete element</a> · in the console, this element is <code>$0</code></p>", n, n));
        let computed = p.style_cache.as_ref().and_then(|(_, v)| v.get(n)).and_then(|s| s.as_ref()).map(|s| s.normal.clone());
        match st.sidebar.as_str() {
            "computed" => {
                h.push_str("<table class=\"kv\">");
                match &computed {
                    Some(c) => {
                        for (k, v) in computed_list(c) {
                            h.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", k, esc(&v)));
                        }
                    }
                    None => h.push_str("<tr><td colspan=\"2\">Not rendered (display: none or not laid out yet)</td></tr>"),
                }
                h.push_str("</table>");
            }
            "box" => {
                let b = self.devtools_box(n);
                let j = parse_json(&b).unwrap_or(J::Null);
                let arr = |k: &str| -> Vec<String> { get(&j, k).and_then(|a| a.as_arr()).map(|a| a.iter().map(|v| num(v.as_f64().unwrap_or(0.0) as f32)).collect()).unwrap_or_else(|| alloc::vec!["-".into(); 4]) };
                let (m, bd, pd) = (arr("m"), arr("b"), arr("p"));
                let w = get(&j, "w").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let hh = get(&j, "h").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let bw = |v: &Vec<String>, i: usize| v[i].parse::<f32>().unwrap_or(0.0);
                let cw = w - bw(&bd, 1) - bw(&bd, 3) - bw(&pd, 1) - bw(&pd, 3);
                let ch = hh - bw(&bd, 0) - bw(&bd, 2) - bw(&pd, 0) - bw(&pd, 2);
                let side = |v: &Vec<String>, inner: String, cls: &str, label: &str| {
                    format!("<div class=\"{}\"><span class=\"lbl\">{}</span><div>{}</div><div style=\"display:flex;align-items:center;justify-content:space-between;gap:6px\"><span>{}</span><div style=\"flex:1\">{}</div><span>{}</span></div><div>{}</div></div>", cls, label, v[0], v[3], inner, v[1], v[2])
                };
                let content = format!("<div class=\"bc\">{} × {}</div>", num(rnd(cw.max(0.0))), num(rnd(ch.max(0.0))));
                let inner = side(&pd, content, "bp", "padding");
                let inner = side(&bd, inner, "bb", "border");
                let outer = side(&m, inner, "bm", "margin");
                h.push_str(&format!("<div class=\"box\">{}</div>", outer));
                if get(&j, "x").is_none() {
                    h.push_str("<p class=\"empty\">This element is not rendered.</p>");
                }
            }
            "attrs" => {
                h.push_str("<table class=\"kv\">");
                for (k, v) in &e.attrs {
                    h.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", esc(k), esc(&trunc(v, 2000))));
                }
                if e.attrs.is_empty() {
                    h.push_str("<tr><td colspan=\"2\">No attributes</td></tr>");
                }
                if let Some(v) = p.values.get(&n) {
                    h.push_str(&format!("<tr><td>(current value)</td><td>{}</td></tr>", esc(v)));
                }
                if let Some(c) = p.checked.get(&n) {
                    h.push_str(&format!("<tr><td>(checked)</td><td>{}</td></tr>", c));
                }
                h.push_str("</table>");
            }
            _ => {
                // matched rules, most important first; overridden declarations struck out
                let ri = if dark && p.resolvers[1].is_some() { 1 } else { 0 };
                let rules = match p.resolvers[ri].as_mut() {
                    Some(r) => r.matched_rules(&p.dom, n, vw, vh, dark),
                    None => Vec::new(),
                };
                let mut seen: BTreeSet<String> = BTreeSet::new();
                let mut important_seen: BTreeSet<String> = BTreeSet::new();
                for r in &rules {
                    for (k, _, imp) in &r.decls {
                        if *imp {
                            important_seen.insert(k.clone());
                        }
                    }
                }
                if rules.is_empty() {
                    h.push_str("<p class=\"empty\">No rules (styles not computed yet).</p>");
                }
                for r in &rules {
                    let sel = if r.selector.is_empty() { if r.origin == "style attribute" { "element.style".to_string() } else { "attributes".to_string() } } else { r.selector.clone() };
                    h.push_str(&format!("<div class=\"rule\"><span class=\"src\">{}</span><span class=\"sel\">{}</span> {{", esc(r.origin), esc(&sel)));
                    let mut lines = Vec::new();
                    for (k, v, imp) in r.decls.iter().rev() {
                        let over = seen.contains(k) || (!*imp && important_seen.contains(k));
                        if !over {
                            seen.insert(k.clone());
                        }
                        lines.push(format!("<div class=\"d{}\"><span class=\"k\">{}</span>: <span class=\"v\">{}{}</span>;</div>", if over { " over" } else { "" }, esc(k), esc(&trunc(v, 200)), if *imp { " !important" } else { "" }));
                    }
                    lines.reverse();
                    for l in lines {
                        h.push_str(&l);
                    }
                    h.push_str("}</div>");
                }
            }
        }
    }

    fn dt_console(&self, h: &mut String, x: &J, st: &DevState) {
        h.push_str("<div class=\"filters\">");
        for (id, label) in [("", "All"), ("error", "Errors"), ("warn", "Warnings"), ("log", "Logs")] {
            h.push_str(&format!("<a href=\"devtools:filter/{}\"{}>{}</a>", id, if st.filter == id { " class=\"on\"" } else { "" }, label));
        }
        h.push_str("<a href=\"devtools:clear-console/\">⊘ Clear</a></div>");
        let list = get(x, "console").and_then(|c| c.as_arr()).unwrap_or(&[]);
        let mut shown = 0;
        for e in list {
            let a = match e.as_arr() {
                Some(a) => a,
                None => continue,
            };
            let level = a.first().and_then(|v| v.as_str()).unwrap_or("log");
            let text = a.get(1).and_then(|v| v.as_str()).unwrap_or("");
            let lvl = match level {
                "error" => "error",
                "warn" => "warn",
                "input" => "input",
                "result" => "result",
                _ => "info",
            };
            if !st.filter.is_empty() && !(st.filter == lvl || (st.filter == "log" && matches!(lvl, "info" | "input" | "result"))) {
                continue;
            }
            let prefix = match lvl {
                "input" => "› ",
                "result" => "‹ ",
                "error" => "✖ ",
                "warn" => "⚠ ",
                _ => "",
            };
            h.push_str(&format!("<div class=\"c {}\">{}{}</div>", lvl, prefix, esc(&trunc(text, 20000))));
            shown += 1;
        }
        if shown == 0 {
            h.push_str("<p class=\"empty\">No messages. Type JavaScript in the field below and press Enter; <code>$0</code> is the element selected in Elements.</p>");
        }
        h.push_str("<div id=\"end\"></div>");
    }

    fn dt_network(&self, h: &mut String, x: &J, st: &DevState) {
        let list = get(x, "network").and_then(|c| c.as_arr()).unwrap_or(&[]);
        if list.is_empty() {
            h.push_str("<p class=\"empty\">No requests yet. Reload the page to see all of them.</p>");
            return;
        }
        let total: f64 = list.iter().filter_map(|e| get(e, "size").and_then(|v| v.as_f64())).sum();
        h.push_str(&format!("<div class=\"filters\">{} requests · {} transferred</div>", list.len(), size_str(total)));
        h.push_str("<table><tr><th>Name</th><th>Method</th><th>Status</th><th>Type</th><th>Size</th><th>Time</th></tr>");
        for (i, e) in list.iter().enumerate() {
            let url = s_of(get(e, "url"));
            let name = url.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&url).to_string();
            let status = get(e, "status").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            let err = s_of(get(e, "error"));
            let st_txt = if !err.is_empty() { "(failed)".to_string() } else if status == 0 { "—".to_string() } else { status.to_string() };
            h.push_str(&format!(
                "<tr class=\"row{}\"><td><a href=\"devtools:net/{}\" class=\"{}\">{}</a></td><td>{}</td><td class=\"{}\">{}</td><td>{}</td><td>{}</td><td>{} ms</td></tr>",
                if st.net == Some(i) { " on" } else { "" },
                i,
                if status >= 400 || !err.is_empty() { "st4" } else { "" },
                esc(&trunc(&name, 60)),
                esc(&s_of(get(e, "method"))),
                if status >= 400 || !err.is_empty() { "st4" } else { "" },
                st_txt,
                esc(&s_of(get(e, "type"))),
                size_str(get(e, "size").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                num(rnd(get(e, "ms").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32))
            ));
        }
        h.push_str("</table>");
        if let Some(e) = st.net.and_then(|i| list.get(i)) {
            h.push_str("<h3>Request</h3><table class=\"kv\">");
            for k in ["url", "method", "status", "type", "initiator", "size", "ms", "error"] {
                let v = s_of(get(e, k));
                if !v.is_empty() {
                    h.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", k, esc(&v)));
                }
            }
            h.push_str("</table>");
        }
    }

    fn dt_sources(&self, h: &mut String, x: &J, st: &DevState) {
        // scripts: inline ones from the DOM, external ones from the host
        let mut list: Vec<(String, String)> = Vec::new();
        if let Some(p) = self.page.as_ref() {
            let mut k = 0;
            for n in p.dom.descendants(Dom::ROOT) {
                if let Some(e) = p.dom.elem(n) {
                    if e.name == "script" && e.attr("src").is_none() {
                        k += 1;
                        list.push((format!("(inline script {})", k), p.dom.text_content(n)));
                    }
                }
            }
        }
        for e in get(x, "scripts").and_then(|v| v.as_arr()).unwrap_or(&[]) {
            list.push((s_of(get(e, "url")), s_of(get(e, "text"))));
        }
        if list.is_empty() {
            h.push_str("<p class=\"empty\">This page has no scripts.</p>");
            return;
        }
        h.push_str("<div class=\"split\"><div class=\"list\" style=\"width:30%\">");
        for (i, (name, _)) in list.iter().enumerate() {
            let short = name.trim_end_matches('/').rsplit('/').next().unwrap_or(name);
            h.push_str(&format!("<a href=\"devtools:source/{}\"{} title=\"{}\">{}</a>", i, if st.source == i { " class=\"on\"" } else { "" }, esc(name), esc(&trunc(short, 50))));
        }
        h.push_str("</div><div style=\"flex:1;min-width:0;border-left:1px solid #8884\">");
        let (name, text) = &list[st.source.min(list.len() - 1)];
        h.push_str(&format!("<h3>{}</h3><pre>", esc(name)));
        let text = if text.len() > 300_000 { &text[..text.char_indices().nth(300_000).map(|c| c.0).unwrap_or(text.len())] } else { text.as_str() };
        for (i, line) in text.lines().enumerate().take(8000) {
            h.push_str(&format!("<span class=\"ln\">{}</span>{}\n", i + 1, esc(&trunc(line, 400))));
        }
        h.push_str("</pre></div></div>");
    }

    fn dt_storage(&self, h: &mut String, x: &J) {
        h.push_str("<h3>Cookies</h3><table><tr><th>Name</th><th>Value</th><th>Domain</th><th>Path</th><th>Expires</th><th>Secure</th><th>HttpOnly</th></tr>");
        let cookies = get(x, "cookies").and_then(|v| v.as_arr()).unwrap_or(&[]);
        for c in cookies {
            if let Some(a) = c.as_arr() {
                h.push_str("<tr>");
                for (i, v) in a.iter().enumerate().take(7) {
                    let t = match v {
                        J::Bool(b) => if *b { "✓".into() } else { String::new() },
                        J::Null => if i == 4 { "Session".into() } else { String::new() },
                        J::Num(n) if i == 4 => date_str(*n),
                        other => s_of(Some(other)),
                    };
                    h.push_str(&format!("<td>{}</td>", esc(&trunc(&t, 200))));
                }
                h.push_str("</tr>");
            }
        }
        if cookies.is_empty() {
            h.push_str("<tr><td colspan=\"7\">No cookies for this page</td></tr>");
        }
        h.push_str("</table>");
        for (key, title) in [("local", "Local storage"), ("session", "Session storage")] {
            h.push_str(&format!("<h3>{} <a href=\"devtools:storage-clear/{}\" style=\"float:right;font-weight:normal\">⊘ Clear</a></h3><table class=\"kv\">", title, key));
            let list = get(x, key).and_then(|v| v.as_arr()).unwrap_or(&[]);
            for kv in list {
                if let Some(a) = kv.as_arr() {
                    h.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", esc(&s_of(a.first())), esc(&trunc(&s_of(a.get(1)), 2000))));
                }
            }
            if list.is_empty() {
                h.push_str("<tr><td colspan=\"2\">Empty</td></tr>");
            }
            h.push_str("</table>");
        }
    }
}

fn size_str(b: f64) -> String {
    if b >= 1048576.0 {
        format!("{} MB", num(rnd((b / 1048576.0 * 10.0) as f32) / 10.0))
    } else if b >= 1024.0 {
        format!("{} kB", num(rnd((b / 1024.0 * 10.0) as f32) / 10.0))
    } else {
        format!("{} B", b as i64)
    }
}

fn is_void(t: &str) -> bool {
    matches!(t, "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "param" | "source" | "track" | "wbr")
}

/// Seconds since the epoch → "2026-12-06 03:30 UTC".
fn date_str(secs: f64) -> String {
    let t = secs as i64;
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{}-{:02}-{:02} {:02}:{:02} UTC", y, m, d, rem / 3600, (rem / 60) % 60)
}

/// Round to the nearest integer (no_std has no f32::round).
fn rnd(x: f32) -> f32 {
    if x >= 0.0 { (x + 0.5) as i64 as f32 } else { (x - 0.5) as i64 as f32 }
}
