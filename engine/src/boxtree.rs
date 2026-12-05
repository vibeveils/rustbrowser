//! Box tree construction (CSS 2 §9.2 / CSS Display 3): generates boxes from
//! the DOM + computed styles, including ::before/::after content, list item
//! ordinals, anonymous block boxes for mixed content, anonymous flex items,
//! and the anonymous table objects of CSS 2 §17.2.1.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::dom::{Dom, NodeData, NodeId};
use crate::style::{ComputedSet, ContentItem, Display, Float, Style, TextTransform};

#[derive(Debug, Clone)]
pub enum Repl {
    Image { url: String, alt: String },
    /// Form control rendered as a box with text. `kind`: "text", "password", "button", "checkbox", "radio", "select", "textarea", "file", "other"
    Control { kind: &'static str, text: String, placeholder: bool, checked: bool },
    Placeholder(&'static str),
}

#[derive(Debug, Clone)]
pub enum Kind {
    Block,
    Inline,
    InlineBlock,
    Text(String),
    Break,
    Replaced(Repl),
    Table,
    RowGroup,
    Row,
    Cell,
    Caption,
    Flex,
    InlineFlex,
}

#[derive(Debug, Clone)]
pub struct LBox {
    pub kind: Kind,
    pub style: Rc<Style>,
    pub node: Option<NodeId>,
    pub children: Vec<usize>,
    pub ordinal: Option<i64>,
}

pub struct BoxTree {
    pub boxes: Vec<LBox>,
    pub root: Option<usize>,
}

pub struct FormState<'a> {
    pub values: &'a alloc::collections::BTreeMap<NodeId, String>,
    pub checked: &'a alloc::collections::BTreeMap<NodeId, bool>,
}

pub fn is_inline_level(b: &LBox) -> bool {
    match b.kind {
        Kind::Inline | Kind::InlineBlock | Kind::InlineFlex | Kind::Text(_) | Kind::Break => true,
        Kind::Replaced(_) => b.style.display.is_inline_level(),
        _ => false,
    }
}

pub fn is_out_of_flow(b: &LBox) -> bool {
    if matches!(b.kind, Kind::Text(_) | Kind::Break) {
        return false;
    }
    b.style.float != Float::None || b.style.is_out_of_flow()
}

/// Style for anonymous inline boxes wrapping text: inherited properties only.
fn text_style(parent: &Rc<Style>) -> Rc<Style> {
    let mut s = Style::inherit(parent);
    s.display = Display::Inline;
    Rc::new(s)
}

fn transform(text: &str, t: TextTransform, prev_alnum: &mut bool) -> String {
    match t {
        TextTransform::None => text.to_string(),
        TextTransform::Upper => text.to_uppercase(),
        TextTransform::Lower => text.to_lowercase(),
        TextTransform::Capitalize => {
            let mut s = String::with_capacity(text.len());
            for c in text.chars() {
                if !*prev_alnum && c.is_alphanumeric() {
                    s.extend(c.to_uppercase());
                } else {
                    s.push(c);
                }
                *prev_alnum = c.is_alphanumeric() || c == '\'' || c == '\u{2019}';
            }
            s
        }
    }
}

struct Builder<'a> {
    dom: &'a Dom,
    styles: &'a [Option<ComputedSet>],
    boxes: Vec<LBox>,
    base: &'a crate::url::Url,
    forms: FormState<'a>,
    quote_depth: i32,
}

impl<'a> Builder<'a> {
    fn new_box(&mut self, kind: Kind, style: Rc<Style>, node: Option<NodeId>) -> usize {
        self.boxes.push(LBox { kind, style, node, children: Vec::new(), ordinal: None });
        self.boxes.len() - 1
    }

    fn resolve(&self, u: &str) -> String {
        self.base.join(u).map(|x| x.serialize()).unwrap_or_else(|_| u.to_string())
    }

    fn pseudo(&mut self, parent: usize, el: NodeId, st: &Style) {
        let items = match &st.content {
            Some(i) => i.clone(),
            None => return,
        };
        let mut text = String::new();
        for it in items {
            match it {
                ContentItem::Str(s) => text.push_str(&s),
                ContentItem::Attr(a) => text.push_str(self.dom.elem(el).and_then(|e| e.attr(&a)).unwrap_or("")),
                ContentItem::OpenQuote => {
                    text.push(if self.quote_depth % 2 == 0 { '\u{201C}' } else { '\u{2018}' });
                    self.quote_depth += 1;
                }
                ContentItem::CloseQuote => {
                    self.quote_depth -= 1;
                    text.push(if self.quote_depth % 2 == 0 { '\u{201D}' } else { '\u{2019}' });
                }
            }
        }
        let rs = Rc::new(st.clone());
        let kind = match st.display {
            Display::Block | Display::ListItem => Kind::Block,
            Display::InlineBlock => Kind::InlineBlock,
            Display::Flex => Kind::Flex,
            Display::InlineFlex => Kind::InlineFlex,
            _ => Kind::Inline,
        };
        let b = self.new_box(kind, rs.clone(), None);
        self.boxes[parent].children.push(b);
        if !text.is_empty() {
            let mut pa = false;
            let t = self.new_box(Kind::Text(transform(&text, st.text_transform, &mut pa)), text_style(&rs), None);
            self.boxes[b].children.push(t);
        }
    }

    fn children(&mut self, el: NodeId, parent: usize, st: &Rc<Style>) {
        if let Some(Some(set)) = self.styles.get(el) {
            if let Some(b) = &set.before {
                let b = b.clone();
                self.pseudo(parent, el, &b);
            }
        }
        // list numbering
        let is_ol = self.dom.is(el, "ol");
        let e = self.dom.elem(el);
        let reversed = is_ol && e.and_then(|e| e.attr("reversed")).is_some();
        let n_items = if reversed {
            self.dom.element_children(el).filter(|&c| self.dom.is(c, "li")).count() as i64
        } else {
            0
        };
        let mut counter: i64 = e.and_then(|e| e.attr("start")).and_then(|s| s.trim().parse().ok()).unwrap_or(if reversed { n_items } else { 1 });
        let step = if reversed { -1 } else { 1 };
        let mut prev_alnum = false;
        let kids = self.dom.nodes[el].children.clone();
        let ts = text_style(st);
        for c in kids {
            let pst = if matches!(self.dom.nodes[c].data, NodeData::Text(_)) { &ts } else { st };
            if let Some(b) = self.node(c, parent, pst, &mut prev_alnum) {
                if self.boxes[b].style.display == Display::ListItem && self.boxes[b].node == Some(c) {
                    if let Some(v) = self.dom.elem(c).and_then(|e| e.attr("value")).and_then(|v| v.trim().parse::<i64>().ok()) {
                        counter = v;
                    }
                    self.boxes[b].ordinal = Some(counter);
                    counter += step;
                }
            }
        }
        if let Some(Some(set)) = self.styles.get(el) {
            if let Some(a) = &set.after {
                let a = a.clone();
                self.pseudo(parent, el, &a);
            }
        }
    }

    fn node(&mut self, n: NodeId, parent: usize, parent_style: &Rc<Style>, prev_alnum: &mut bool) -> Option<usize> {
        match &self.dom.nodes[n].data {
            NodeData::Text(t) => {
                if t.is_empty() {
                    return None;
                }
                let txt = transform(t, parent_style.text_transform, prev_alnum);
                let b = self.new_box(Kind::Text(txt), parent_style.clone(), None);
                self.boxes[parent].children.push(b);
                Some(b)
            }
            NodeData::Element(e) => {
                let set = self.styles.get(n)?.as_ref()?;
                let st = Rc::new(set.normal.clone());
                if st.display == Display::None {
                    return None;
                }
                let tag = e.name.as_str();
                // SVG/MathML internals are not rendered (only the outer box).
                if self.dom.ancestor(n, "svg").is_some() {
                    return None;
                }
                if st.display == Display::Contents {
                    self.children(n, parent, &st);
                    return None;
                }
                let repl = self.replaced(n, tag);
                let kind = if let Some(r) = repl {
                    Kind::Replaced(r)
                } else if tag == "br" {
                    Kind::Break
                } else {
                    match st.display {
                        Display::Inline => Kind::Inline,
                        Display::InlineBlock => Kind::InlineBlock,
                        Display::Block | Display::ListItem => Kind::Block,
                        Display::Table | Display::InlineTable => Kind::Table,
                        Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => Kind::RowGroup,
                        Display::TableRow => Kind::Row,
                        Display::TableCell => Kind::Cell,
                        Display::TableCaption => Kind::Caption,
                        Display::TableColumn | Display::TableColumnGroup => return None,
                        Display::Flex => Kind::Flex,
                        Display::InlineFlex => Kind::InlineFlex,
                        Display::None | Display::Contents => return None,
                    }
                };
                let is_repl = matches!(kind, Kind::Replaced(_) | Kind::Break);
                let wrap_inline_table = st.display == Display::InlineTable;
                let b = if wrap_inline_table {
                    // inline-table: an atomic inline wrapper around a table
                    let mut ws = Style::inherit(&st);
                    ws.display = Display::InlineBlock;
                    ws.vertical_align = st.vertical_align;
                    let w = self.new_box(Kind::InlineBlock, Rc::new(ws), None);
                    self.boxes[parent].children.push(w);
                    let mut ts = (*st).clone();
                    ts.display = Display::Table;
                    let t = self.new_box(kind, Rc::new(ts), Some(n));
                    self.boxes[w].children.push(t);
                    if !is_repl {
                        let tst = self.boxes[t].style.clone();
                        self.children(n, t, &tst);
                    }
                    return Some(w);
                } else {
                    self.new_box(kind, st.clone(), Some(n))
                };
                self.boxes[parent].children.push(b);
                if !is_repl {
                    let saved = *prev_alnum;
                    self.children(n, b, &st);
                    *prev_alnum = saved;
                }
                Some(b)
            }
            _ => None,
        }
    }

    fn replaced(&self, n: NodeId, tag: &str) -> Option<Repl> {
        let e = self.dom.elem(n)?;
        let fv = |k: &str| self.forms.values.get(&n).cloned().unwrap_or_else(|| e.attr(k).unwrap_or("").to_string());
        Some(match tag {
            "img" => Repl::Image { url: self.resolve(e.attr("src").unwrap_or("").trim()), alt: e.attr("alt").unwrap_or("").to_string() },
            "input" => {
                let ty = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "hidden" => return None,
                    "image" => Repl::Image { url: self.resolve(e.attr("src").unwrap_or("")), alt: e.attr("alt").unwrap_or("Submit").to_string() },
                    "checkbox" | "radio" => Repl::Control {
                        kind: if ty == "checkbox" { "checkbox" } else { "radio" },
                        text: String::new(),
                        placeholder: false,
                        checked: self.forms.checked.get(&n).copied().unwrap_or(e.attr("checked").is_some()),
                    },
                    "submit" | "button" | "reset" => {
                        let def = match ty.as_str() {
                            "submit" => "Submit",
                            "reset" => "Reset",
                            _ => "",
                        };
                        Repl::Control { kind: "button", text: e.attr("value").unwrap_or(def).to_string(), placeholder: false, checked: false }
                    }
                    "file" => Repl::Control { kind: "file", text: "Choose file".into(), placeholder: false, checked: false },
                    "range" | "color" => Repl::Placeholder("control"),
                    _ => {
                        let v = fv("value");
                        if v.is_empty() {
                            Repl::Control { kind: "text", text: e.attr("placeholder").unwrap_or("").to_string(), placeholder: true, checked: false }
                        } else if ty == "password" {
                            Repl::Control { kind: "password", text: "\u{2022}".repeat(v.chars().count()), placeholder: false, checked: false }
                        } else {
                            Repl::Control { kind: "text", text: v, placeholder: false, checked: false }
                        }
                    }
                }
            }
            "textarea" => {
                let v = self.forms.values.get(&n).cloned().unwrap_or_else(|| self.dom.text_content(n));
                if v.is_empty() {
                    Repl::Control { kind: "textarea", text: e.attr("placeholder").unwrap_or("").to_string(), placeholder: true, checked: false }
                } else {
                    Repl::Control { kind: "textarea", text: v, placeholder: false, checked: false }
                }
            }
            "select" => {
                let opts: Vec<NodeId> = self.dom.descendants(n).into_iter().filter(|&o| self.dom.is(o, "option")).collect();
                let chosen = self
                    .forms
                    .values
                    .get(&n)
                    .and_then(|v| opts.iter().copied().find(|&o| option_value(self.dom, o) == *v))
                    .or_else(|| opts.iter().copied().find(|&o| self.dom.elem(o).and_then(|e| e.attr("selected")).is_some()))
                    .or_else(|| opts.first().copied());
                let text = chosen.map(|o| collapse_ws(&self.dom.text_content(o))).unwrap_or_default();
                Repl::Control { kind: "select", text, placeholder: false, checked: false }
            }
            "iframe" => Repl::Placeholder("iframe"),
            "video" | "audio" => Repl::Placeholder("media"),
            "canvas" | "svg" | "object" | "embed" | "math" => Repl::Placeholder(""),
            _ => return None,
        })
    }
}

pub fn option_value(dom: &Dom, o: NodeId) -> String {
    dom.elem(o).and_then(|e| e.attr("value")).map(|s| s.to_string()).unwrap_or_else(|| collapse_ws(&dom.text_content(o)))
}

pub fn collapse_ws(s: &str) -> String {
    let mut out = String::new();
    for w in s.split_ascii_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

pub fn build(dom: &Dom, styles: &[Option<ComputedSet>], base: &crate::url::Url, forms: FormState) -> BoxTree {
    let mut b = Builder { dom, styles, boxes: Vec::new(), base, forms, quote_depth: 0 };
    let root_el = match dom.document_element() {
        Some(r) => r,
        None => return BoxTree { boxes: Vec::new(), root: None },
    };
    // A synthetic root container so the root element is handled uniformly.
    let mut icb = Style::initial();
    icb.display = Display::Block;
    let icb = Rc::new(icb);
    let container = b.new_box(Kind::Block, icb.clone(), None);
    let mut pa = false;
    b.node(root_el, container, &icb, &mut pa);
    let mut tree = BoxTree { boxes: b.boxes, root: None };
    tree.root = tree.boxes[container].children.first().copied();
    if let Some(r) = tree.root {
        tree.fixup(r);
    }
    tree
}

fn is_collapsible_ws_text(b: &LBox) -> bool {
    match &b.kind {
        Kind::Text(t) => b.style.white_space.collapses_spaces() && t.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')),
        _ => false,
    }
}

impl BoxTree {
    fn anon(&mut self, kind: Kind, parent_style: &Rc<Style>, display: Display) -> usize {
        let mut s = Style::inherit(parent_style);
        s.display = display;
        if matches!(display, Display::Table) {
            s.border_spacing = parent_style.border_spacing;
        }
        self.boxes.push(LBox { kind, style: Rc::new(s), node: None, children: Vec::new(), ordinal: None });
        self.boxes.len() - 1
    }

    fn is_table_part(&self, c: usize) -> bool {
        matches!(self.boxes[c].kind, Kind::Row | Kind::RowGroup | Kind::Cell)
    }

    fn fixup(&mut self, b: usize) {
        let kids = self.boxes[b].children.clone();
        for &c in &kids {
            self.fixup(c);
        }
        match self.boxes[b].kind {
            Kind::Text(_) | Kind::Break | Kind::Replaced(_) => {}
            Kind::Inline => {
                // block-in-inline: approximate by turning the inline into a block container
                let has_block = kids.iter().any(|&c| !is_inline_level(&self.boxes[c]) && !is_out_of_flow(&self.boxes[c]));
                if has_block {
                    self.boxes[b].kind = Kind::Block;
                    self.fix_block_container(b);
                }
            }
            Kind::Table => self.fix_table(b),
            Kind::RowGroup => self.fix_rowgroup(b),
            Kind::Row => self.fix_row(b),
            Kind::Flex | Kind::InlineFlex => self.fix_flex(b),
            Kind::Block | Kind::InlineBlock | Kind::Cell | Kind::Caption => self.fix_block_container(b),
        }
    }

    /// Wrap stray table parts in anonymous tables, then wrap inline runs in
    /// anonymous blocks if the container also has block-level children.
    fn fix_block_container(&mut self, b: usize) {
        let kids = core::mem::take(&mut self.boxes[b].children);
        let pst = self.boxes[b].style.clone();
        // 1. table parts outside tables
        let mut out = Vec::new();
        let mut i = 0;
        while i < kids.len() {
            if self.is_table_part(kids[i]) {
                let t = self.anon(Kind::Table, &pst, Display::Table);
                while i < kids.len() && (self.is_table_part(kids[i]) || is_collapsible_ws_text(&self.boxes[kids[i]])) {
                    if !is_collapsible_ws_text(&self.boxes[kids[i]]) {
                        self.boxes[t].children.push(kids[i]);
                    }
                    i += 1;
                }
                self.fix_table(t);
                out.push(t);
            } else {
                out.push(kids[i]);
                i += 1;
            }
        }
        // 2. anonymous block boxes
        let any_block = out.iter().any(|&c| !is_inline_level(&self.boxes[c]) && !is_out_of_flow(&self.boxes[c]));
        if !any_block {
            self.boxes[b].children = out;
            return;
        }
        let mut res = Vec::new();
        let mut run: Vec<usize> = Vec::new();
        let flush = |tree: &mut BoxTree, run: &mut Vec<usize>, res: &mut Vec<usize>| {
            if run.is_empty() {
                return;
            }
            let only_ws_or_oof = run.iter().all(|&c| is_collapsible_ws_text(&tree.boxes[c]) || is_out_of_flow(&tree.boxes[c]));
            if only_ws_or_oof {
                for &c in run.iter() {
                    if !is_collapsible_ws_text(&tree.boxes[c]) {
                        res.push(c);
                    }
                }
            } else {
                let a = tree.anon(Kind::Block, &pst, Display::Block);
                tree.boxes[a].children = core::mem::take(run);
                res.push(a);
            }
            run.clear();
        };
        for c in out {
            if is_inline_level(&self.boxes[c]) || (is_out_of_flow(&self.boxes[c]) && !run.is_empty()) {
                run.push(c);
            } else {
                flush(self, &mut run, &mut res);
                res.push(c);
            }
        }
        flush(self, &mut run, &mut res);
        self.boxes[b].children = res;
    }

    fn fix_flex(&mut self, b: usize) {
        let kids = core::mem::take(&mut self.boxes[b].children);
        let pst = self.boxes[b].style.clone();
        let mut res = Vec::new();
        let mut run: Vec<usize> = Vec::new();
        for c in kids {
            match self.boxes[c].kind {
                Kind::Text(_) | Kind::Break => run.push(c),
                _ => {
                    self.flush_flex_run(&mut run, &mut res, &pst);
                    // blockify the item
                    match self.boxes[c].kind {
                        Kind::Inline => {
                            self.boxes[c].kind = Kind::Block;
                            self.fix_block_container(c);
                        }
                        Kind::InlineBlock => self.boxes[c].kind = Kind::Block,
                        Kind::InlineFlex => self.boxes[c].kind = Kind::Flex,
                        Kind::Row | Kind::RowGroup | Kind::Cell => {
                            let t = self.anon(Kind::Table, &pst, Display::Table);
                            self.boxes[t].children.push(c);
                            self.fix_table(t);
                            res.push(t);
                            continue;
                        }
                        _ => {}
                    }
                    res.push(c);
                }
            }
        }
        self.flush_flex_run(&mut run, &mut res, &pst);
        self.boxes[b].children = res;
    }

    fn flush_flex_run(&mut self, run: &mut Vec<usize>, res: &mut Vec<usize>, pst: &Rc<Style>) {
        if run.is_empty() {
            return;
        }
        if !run.iter().all(|&c| is_collapsible_ws_text(&self.boxes[c])) {
            let a = self.anon(Kind::Block, pst, Display::Block);
            self.boxes[a].children = core::mem::take(run);
            res.push(a);
        }
        run.clear();
    }

    fn fix_table(&mut self, t: usize) {
        let kids = core::mem::take(&mut self.boxes[t].children);
        let pst = self.boxes[t].style.clone();
        let mut res = Vec::new();
        let mut i = 0;
        while i < kids.len() {
            let c = kids[i];
            match self.boxes[c].kind {
                Kind::RowGroup | Kind::Caption => {
                    res.push(c);
                    i += 1;
                }
                _ if is_collapsible_ws_text(&self.boxes[c]) => i += 1,
                _ => {
                    let g = self.anon(Kind::RowGroup, &pst, Display::TableRowGroup);
                    while i < kids.len() && !matches!(self.boxes[kids[i]].kind, Kind::RowGroup | Kind::Caption) {
                        self.boxes[g].children.push(kids[i]);
                        i += 1;
                    }
                    self.fix_rowgroup(g);
                    res.push(g);
                }
            }
        }
        self.boxes[t].children = res;
    }

    fn fix_rowgroup(&mut self, g: usize) {
        let kids = core::mem::take(&mut self.boxes[g].children);
        let pst = self.boxes[g].style.clone();
        let mut res = Vec::new();
        let mut i = 0;
        while i < kids.len() {
            let c = kids[i];
            match self.boxes[c].kind {
                Kind::Row => {
                    res.push(c);
                    i += 1;
                }
                _ if is_collapsible_ws_text(&self.boxes[c]) => i += 1,
                _ => {
                    let r = self.anon(Kind::Row, &pst, Display::TableRow);
                    while i < kids.len() && !matches!(self.boxes[kids[i]].kind, Kind::Row) {
                        self.boxes[r].children.push(kids[i]);
                        i += 1;
                    }
                    self.fix_row(r);
                    res.push(r);
                }
            }
        }
        self.boxes[g].children = res;
    }

    fn fix_row(&mut self, r: usize) {
        let kids = core::mem::take(&mut self.boxes[r].children);
        let pst = self.boxes[r].style.clone();
        let mut res = Vec::new();
        let mut i = 0;
        while i < kids.len() {
            let c = kids[i];
            match self.boxes[c].kind {
                Kind::Cell => {
                    res.push(c);
                    i += 1;
                }
                _ if is_collapsible_ws_text(&self.boxes[c]) => i += 1,
                _ => {
                    let cell = self.anon(Kind::Cell, &pst, Display::TableCell);
                    while i < kids.len() && !matches!(self.boxes[kids[i]].kind, Kind::Cell) {
                        self.boxes[cell].children.push(kids[i]);
                        i += 1;
                    }
                    self.fix_block_container(cell);
                    res.push(cell);
                }
            }
        }
        self.boxes[r].children = res;
    }
}
