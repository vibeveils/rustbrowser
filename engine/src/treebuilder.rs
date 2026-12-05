//! HTML tree construction (WHATWG HTML §13.2.6), condensed.
//!
//! Implements the behaviour that matters for real-world rendering: implied
//! `html`/`head`/`body`, head-element routing, auto-closing of `p`, `li`,
//! `dd`/`dt`, headings and options; element scopes; generation of implied end
//! tags; the list of active formatting elements with reconstruction (plus a
//! simplified adoption agency); table insertion modes with implied
//! `tbody`/`tr` and foster parenting; RCDATA/RAWTEXT switching; void elements.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::dom::{Dom, ElementData, NodeData, NodeId};
use crate::tokenizer::{State, Token, Tokenizer};

const VOID: &[&str] = &["area", "base", "basefont", "bgsound", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta", "param", "source", "track", "wbr", "frame"];
const FORMATTING: &[&str] = &["a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u"];
const CLOSES_P: &[&str] = &[
    "address", "article", "aside", "blockquote", "center", "details", "dialog", "dir", "div", "dl", "fieldset", "figcaption", "figure",
    "footer", "header", "hgroup", "main", "menu", "nav", "ol", "p", "search", "section", "summary", "ul",
];
const SPECIAL: &[&str] = &[
    "address", "applet", "area", "article", "aside", "base", "basefont", "bgsound", "blockquote", "body", "br", "button", "caption", "center",
    "col", "colgroup", "dd", "details", "dir", "div", "dl", "dt", "embed", "fieldset", "figcaption", "figure", "footer", "form", "frame",
    "frameset", "h1", "h2", "h3", "h4", "h5", "h6", "head", "header", "hgroup", "hr", "html", "iframe", "img", "input", "keygen", "li", "link",
    "listing", "main", "marquee", "menu", "meta", "nav", "noembed", "noframes", "noscript", "object", "ol", "p", "param", "plaintext", "pre",
    "script", "search", "section", "select", "source", "style", "summary", "table", "tbody", "td", "template", "textarea", "tfoot", "th",
    "thead", "title", "tr", "track", "ul", "wbr", "xmp",
];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
const IMPLIED_END: &[&str] = &["dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc"];
const SCOPE_BASE: &[&str] = &["applet", "caption", "html", "table", "td", "th", "marquee", "object", "template", "svg", "math"];
const HEAD_ONLY: &[&str] = &["base", "basefont", "bgsound", "link", "meta", "title", "style", "script", "noframes", "template"];
const TABLE_SECTIONS: &[&str] = &["tbody", "thead", "tfoot"];

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
}

pub struct TreeBuilder {
    pub dom: Dom,
    tok: Tokenizer,
    open: Vec<NodeId>,
    /// `None` is a marker.
    active_fmt: Vec<Option<NodeId>>,
    html: Option<NodeId>,
    head: Option<NodeId>,
    body: Option<NodeId>,
    form: Option<NodeId>,
    skip_newline: bool,
}

fn contains(list: &[&str], n: &str) -> bool {
    list.iter().any(|x| *x == n)
}

pub fn parse(src: &str) -> Dom {
    let mut tb = TreeBuilder {
        dom: Dom::new(),
        tok: Tokenizer::new(src),
        open: Vec::new(),
        active_fmt: Vec::new(),
        html: None,
        head: None,
        body: None,
        form: None,
        skip_newline: false,
    };
    loop {
        let t = tb.tok.next_token();
        if t == Token::Eof {
            break;
        }
        tb.process(t);
    }
    tb.ensure_body();
    tb.dom
}

impl TreeBuilder {
    fn current(&self) -> NodeId {
        *self.open.last().unwrap_or(&Dom::ROOT)
    }
    fn cur_tag(&self) -> String {
        self.dom.tag(self.current()).to_string()
    }

    fn ensure_html(&mut self) {
        if self.html.is_none() {
            let h = self.dom.create(NodeData::Element(ElementData { name: "html".into(), attrs: Vec::new() }));
            self.dom.append(Dom::ROOT, h);
            self.html = Some(h);
            self.open.push(h);
        }
    }
    fn ensure_head(&mut self) {
        self.ensure_html();
        if self.head.is_none() {
            let h = self.dom.create(NodeData::Element(ElementData { name: "head".into(), attrs: Vec::new() }));
            self.dom.append(self.html.unwrap(), h);
            self.head = Some(h);
        }
    }
    fn ensure_body(&mut self) {
        self.ensure_head();
        if self.body.is_none() {
            let b = self.dom.create(NodeData::Element(ElementData { name: "body".into(), attrs: Vec::new() }));
            self.dom.append(self.html.unwrap(), b);
            self.body = Some(b);
            self.open.truncate(1); // keep <html>
            self.open.push(b);
        }
    }

    /// Appropriate place for inserting a node, applying foster parenting when
    /// the target is a table element (HTML §13.2.6.1).
    fn insert_node(&mut self, node: NodeId) {
        let target = self.current();
        let t = self.dom.tag(target);
        if contains(&["table", "tbody", "thead", "tfoot", "tr"], t) {
            let is_text = matches!(self.dom.nodes[node].data, NodeData::Text(_));
            let ok_inside = match &self.dom.nodes[node].data {
                NodeData::Text(s) => s.chars().all(|c| c.is_ascii_whitespace()),
                NodeData::Element(e) => contains(&["style", "script", "template", "form", "caption", "colgroup", "col", "tbody", "thead", "tfoot", "tr", "td", "th"], &e.name)
                    || (e.name == "input" && e.attr("type").map(|v| v.eq_ignore_ascii_case("hidden")).unwrap_or(false)),
                _ => true,
            };
            if !ok_inside {
                // foster parent: insert before the last table in the stack
                if let Some(ti) = self.open.iter().rposition(|&n| self.dom.is(n, "table")) {
                    let table = self.open[ti];
                    if let Some(p) = self.dom.nodes[table].parent {
                        if is_text {
                            if let Some(prev) = self.prev_sibling(p, table) {
                                if self.merge_text(prev, node) {
                                    return;
                                }
                            }
                        }
                        self.dom.insert_before(p, node, table);
                        return;
                    }
                }
            }
        }
        if matches!(self.dom.nodes[node].data, NodeData::Text(_)) {
            if let Some(&last) = self.dom.nodes[target].children.last() {
                if self.merge_text(last, node) {
                    return;
                }
            }
        }
        self.dom.append(target, node);
    }

    fn prev_sibling(&self, parent: NodeId, of: NodeId) -> Option<NodeId> {
        let ch = &self.dom.nodes[parent].children;
        let i = ch.iter().position(|&c| c == of)?;
        if i == 0 { None } else { Some(ch[i - 1]) }
    }

    fn merge_text(&mut self, existing: NodeId, new: NodeId) -> bool {
        let add = match &self.dom.nodes[new].data {
            NodeData::Text(s) => s.clone(),
            _ => return false,
        };
        if let NodeData::Text(s) = &mut self.dom.nodes[existing].data {
            s.push_str(&add);
            return true;
        }
        false
    }

    fn insert_element(&mut self, name: &str, attrs: Vec<(String, String)>) -> NodeId {
        let e = self.dom.create(NodeData::Element(ElementData { name: name.to_string(), attrs }));
        self.insert_node(e);
        self.open.push(e);
        e
    }

    fn insert_text(&mut self, s: &str) {
        let n = self.dom.create(NodeData::Text(s.to_string()));
        self.insert_node(n);
    }

    fn in_scope(&self, name: &str, scope: Scope) -> bool {
        for &n in self.open.iter().rev() {
            let t = self.dom.tag(n);
            if t == name {
                return true;
            }
            let boundary = match scope {
                Scope::Default => contains(SCOPE_BASE, t),
                Scope::ListItem => contains(SCOPE_BASE, t) || t == "ol" || t == "ul",
                Scope::Button => contains(SCOPE_BASE, t) || t == "button",
                Scope::Table => t == "html" || t == "table" || t == "template",
            };
            if boundary {
                return false;
            }
        }
        false
    }

    fn generate_implied_end_tags(&mut self, except: &str) {
        while self.open.len() > 1 {
            let t = self.cur_tag();
            if t != except && contains(IMPLIED_END, &t) {
                self.open.pop();
            } else {
                break;
            }
        }
    }

    fn pop_until(&mut self, name: &str) {
        while let Some(n) = self.open.pop() {
            if self.dom.is(n, name) || self.open.len() <= 1 {
                break;
            }
        }
    }
    fn pop_until_any(&mut self, names: &[&str]) {
        while let Some(n) = self.open.pop() {
            if contains(names, self.dom.tag(n)) || self.open.len() <= 1 {
                break;
            }
        }
    }

    fn close_p(&mut self) {
        if self.in_scope("p", Scope::Button) {
            self.generate_implied_end_tags("p");
            self.pop_until("p");
        }
    }

    fn reconstruct_fmt(&mut self) {
        if self.active_fmt.is_empty() {
            return;
        }
        // find the first entry after the last marker that is not in the open stack
        let mut i = self.active_fmt.len();
        while i > 0 {
            match self.active_fmt[i - 1] {
                None => break,
                Some(n) if self.open.contains(&n) => break,
                _ => i -= 1,
            }
        }
        while i < self.active_fmt.len() {
            if let Some(n) = self.active_fmt[i] {
                let ed = self.dom.elem(n).cloned().unwrap();
                let clone = self.insert_element(&ed.name, ed.attrs);
                self.active_fmt[i] = Some(clone);
            }
            i += 1;
        }
    }

    fn clear_fmt_to_marker(&mut self) {
        while let Some(e) = self.active_fmt.pop() {
            if e.is_none() {
                break;
            }
        }
    }

    /// Current "table insertion mode", if any.
    fn table_mode(&self) -> Option<&'static str> {
        for &n in self.open.iter().rev() {
            match self.dom.tag(n) {
                "td" | "th" => return Some("cell"),
                "caption" => return Some("caption"),
                "tr" => return Some("row"),
                "tbody" | "thead" | "tfoot" => return Some("body"),
                "table" => return Some("table"),
                "html" | "template" => return None,
                _ => {}
            }
        }
        None
    }

    fn process(&mut self, t: Token) {
        match t {
            Token::Doctype { .. } => {}
            Token::Comment(c) => {
                let n = self.dom.create(NodeData::Comment(c));
                let parent = if self.html.is_none() { Dom::ROOT } else { self.current() };
                self.dom.append(parent, n);
            }
            Token::Text(mut s) => {
                if self.skip_newline {
                    self.skip_newline = false;
                    if s.starts_with('\n') {
                        s.remove(0);
                    }
                }
                if s.is_empty() {
                    return;
                }
                if self.body.is_none() {
                    // before/in head: whitespace goes to head or is dropped
                    let in_head_raw = self.open.last().map(|&n| contains(&["title", "style", "script", "noscript", "noframes", "template"], self.dom.tag(n))).unwrap_or(false);
                    if in_head_raw {
                        self.insert_text(&s);
                        return;
                    }
                    let trimmed = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
                    if trimmed.is_empty() {
                        return;
                    }
                    self.ensure_body();
                    s = trimmed.to_string();
                }
                let rawish = contains(&["script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "plaintext"], &self.cur_tag());
                if !rawish {
                    self.reconstruct_fmt();
                }
                self.insert_text(&s);
            }
            Token::StartTag { name, attrs, self_closing } => self.start_tag(name, attrs, self_closing),
            Token::EndTag { name } => self.end_tag(&name),
            Token::Eof => {}
        }
    }

    fn raw_switch(&mut self, name: &str) {
        let st = match name {
            "title" | "textarea" => State::RcData,
            "style" | "xmp" | "iframe" | "noembed" | "noframes" => State::RawText,
            "script" => State::ScriptData,
            "plaintext" => State::PlainText,
            _ => return,
        };
        self.tok.set_state(st, name);
    }

    fn start_tag(&mut self, mut name: String, attrs: Vec<(String, String)>, _self_closing: bool) {
        let n = name.as_str();
        if n == "html" {
            self.ensure_html();
            let h = self.html.unwrap();
            if let Some(e) = self.dom.elem_mut(h) {
                for (k, v) in attrs {
                    if !e.attrs.iter().any(|(kk, _)| *kk == k) {
                        e.attrs.push((k, v));
                    }
                }
            }
            return;
        }
        if self.body.is_none() {
            if n == "head" {
                self.ensure_head();
                if let Some(e) = self.dom.elem_mut(self.head.unwrap()) {
                    e.attrs = attrs;
                }
                return;
            }
            if contains(HEAD_ONLY, n) {
                self.ensure_head();
                let head = self.head.unwrap();
                let e = self.dom.create(NodeData::Element(ElementData { name: name.clone(), attrs }));
                self.dom.append(head, e);
                if !contains(VOID, &name) {
                    self.open.push(e);
                    self.raw_switch(&name);
                }
                return;
            }
            if n == "body" {
                self.ensure_body();
                if let Some(e) = self.dom.elem_mut(self.body.unwrap()) {
                    e.attrs = attrs;
                }
                return;
            }
            if n == "frameset" {
                // Frames are not supported; render <noframes> content instead.
                self.ensure_body();
                return;
            }
            self.ensure_body();
        } else if n == "body" {
            if let Some(e) = self.dom.elem_mut(self.body.unwrap()) {
                for (k, v) in attrs {
                    if !e.attrs.iter().any(|(kk, _)| *kk == k) {
                        e.attrs.push((k, v));
                    }
                }
            }
            return;
        } else if n == "head" || n == "frameset" || n == "frame" {
            return;
        }

        // ---- table insertion modes ----
        if let Some(mode) = self.table_mode() {
            let cur = self.cur_tag();
            let at_table_elem = contains(&["table", "tbody", "thead", "tfoot", "tr"], &cur);
            match (mode, n) {
                ("cell", "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr") => {
                    self.close_cell();
                    return self.start_tag(name, attrs, false);
                }
                ("caption", "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr") => {
                    self.generate_implied_end_tags("");
                    self.pop_until("caption");
                    self.clear_fmt_to_marker();
                    return self.start_tag(name, attrs, false);
                }
                ("row", "td" | "th") if at_table_elem => {
                    self.clear_to(&["tr"]);
                    self.insert_element(n, attrs);
                    self.active_fmt.push(None);
                    return;
                }
                ("row", "tr" | "tbody" | "thead" | "tfoot" | "caption" | "col" | "colgroup") if at_table_elem => {
                    self.pop_until("tr");
                    return self.start_tag(name, attrs, false);
                }
                ("body", "tr") if at_table_elem => {
                    self.clear_to(TABLE_SECTIONS);
                    self.insert_element("tr", attrs);
                    return;
                }
                ("body", "td" | "th") if at_table_elem => {
                    self.clear_to(TABLE_SECTIONS);
                    self.insert_element("tr", Vec::new());
                    return self.start_tag(name, attrs, false);
                }
                ("body", "tbody" | "thead" | "tfoot" | "caption" | "col" | "colgroup") if at_table_elem => {
                    self.pop_until_any(TABLE_SECTIONS);
                    return self.start_tag(name, attrs, false);
                }
                ("table", "caption") if at_table_elem => {
                    self.clear_to(&["table"]);
                    self.active_fmt.push(None);
                    self.insert_element("caption", attrs);
                    return;
                }
                ("table", "colgroup") if at_table_elem => {
                    self.clear_to(&["table"]);
                    self.insert_element("colgroup", attrs);
                    return;
                }
                ("table", "col") if at_table_elem => {
                    self.clear_to(&["table"]);
                    self.insert_element("colgroup", Vec::new());
                    self.insert_element("col", attrs);
                    self.open.pop();
                    self.open.pop();
                    return;
                }
                ("table", "tbody" | "thead" | "tfoot") if at_table_elem => {
                    self.clear_to(&["table"]);
                    self.insert_element(n, attrs);
                    return;
                }
                ("table", "tr" | "td" | "th") if at_table_elem => {
                    self.clear_to(&["table"]);
                    self.insert_element("tbody", Vec::new());
                    return self.start_tag(name, attrs, false);
                }
                (_, "table") if mode != "cell" && mode != "caption" => {
                    // A table start tag inside a table closes the current one.
                    if self.in_scope("table", Scope::Table) {
                        self.pop_until("table");
                        return self.start_tag(name, attrs, false);
                    }
                }
                _ => {}
            }
        } else if contains(&["caption", "col", "colgroup", "tbody", "td", "tfoot", "th", "thead", "tr"], n) {
            return; // parse error, ignore outside tables
        }

        // ---- "in body" ----
        match n {
            _ if contains(HEAD_ONLY, n) => {
                self.insert_element(n, attrs);
                if contains(VOID, n) {
                    self.open.pop();
                } else {
                    self.raw_switch(n);
                }
            }
            _ if contains(CLOSES_P, n) => {
                self.close_p();
                self.insert_element(n, attrs);
            }
            _ if contains(HEADINGS, n) => {
                self.close_p();
                if contains(HEADINGS, &self.cur_tag()) {
                    self.open.pop();
                }
                self.insert_element(n, attrs);
            }
            "pre" | "listing" => {
                self.close_p();
                self.insert_element(n, attrs);
                self.skip_newline = true;
            }
            "form" => {
                if self.form.is_some() {
                    return;
                }
                self.close_p();
                let f = self.insert_element(n, attrs);
                self.form = Some(f);
            }
            "li" | "dd" | "dt" => {
                let targets: &[&str] = if n == "li" { &["li"] } else { &["dd", "dt"] };
                for i in (0..self.open.len()).rev() {
                    let node = self.open[i];
                    let t = self.dom.tag(node).to_string();
                    if contains(targets, &t) {
                        self.generate_implied_end_tags(&t);
                        self.pop_until(&t);
                        break;
                    }
                    if contains(SPECIAL, &t) && t != "address" && t != "div" && t != "p" {
                        break;
                    }
                }
                self.close_p();
                self.insert_element(n, attrs);
            }
            "plaintext" => {
                self.close_p();
                self.insert_element(n, attrs);
                self.raw_switch(n);
            }
            "button" => {
                if self.in_scope("button", Scope::Default) {
                    self.generate_implied_end_tags("");
                    self.pop_until("button");
                }
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
            }
            "a" => {
                let existing = self.active_fmt.iter().rev().take_while(|e| e.is_some()).flatten().copied().find(|&e| self.dom.is(e, "a"));
                if existing.is_some() {
                    self.end_tag("a");
                    if let Some(e) = existing {
                        self.active_fmt.retain(|x| *x != Some(e));
                        self.open.retain(|x| *x != e);
                    }
                }
                self.reconstruct_fmt();
                let e = self.insert_element(n, attrs);
                self.active_fmt.push(Some(e));
            }
            _ if contains(FORMATTING, n) => {
                if n == "nobr" && self.in_scope("nobr", Scope::Default) {
                    self.end_tag("nobr");
                }
                self.reconstruct_fmt();
                let e = self.insert_element(n, attrs);
                self.active_fmt.push(Some(e));
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
                self.active_fmt.push(None);
            }
            "table" => {
                self.close_p();
                self.insert_element(n, attrs);
            }
            "hr" => {
                self.close_p();
                self.insert_element(n, attrs);
                self.open.pop();
            }
            "image" => {
                name = "img".into();
                self.reconstruct_fmt();
                self.insert_element(&name, attrs);
                self.open.pop();
            }
            "textarea" => {
                self.insert_element(n, attrs);
                self.raw_switch(n);
                self.skip_newline = true;
            }
            "xmp" => {
                self.close_p();
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
                self.raw_switch(n);
            }
            "iframe" | "noembed" => {
                self.insert_element(n, attrs);
                self.raw_switch(n);
            }
            "option" | "optgroup" => {
                if self.cur_tag() == "option" {
                    self.open.pop();
                }
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
            }
            "select" => {
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
            }
            _ if contains(VOID, n) => {
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
                self.open.pop();
            }
            _ => {
                self.reconstruct_fmt();
                self.insert_element(n, attrs);
            }
        }
        // Self-closing flag on non-void elements is ignored per spec (except
        // in foreign content, where it does close the element).
        if _self_closing && !contains(VOID, &name) && self.dom.ancestor(self.current(), "svg").is_some() || (_self_closing && name == "svg") {
            self.open.pop();
        }
    }

    fn clear_to(&mut self, ctx: &[&str]) {
        while self.open.len() > 1 {
            let t = self.cur_tag();
            if contains(ctx, &t) || t == "table" || t == "html" || t == "template" {
                break;
            }
            self.open.pop();
        }
    }

    fn close_cell(&mut self) {
        self.generate_implied_end_tags("");
        self.pop_until_any(&["td", "th"]);
        self.clear_fmt_to_marker();
    }

    fn end_tag(&mut self, name: &str) {
        if self.body.is_none() {
            match name {
                "head" | "html" | "body" | "br" => {}
                _ => {
                    // end tag of a head element (title/style/script)
                    if self.open.last().map(|&n| self.dom.is(n, name)).unwrap_or(false) {
                        self.open.pop();
                    }
                    return;
                }
            }
            if name == "br" {
                self.ensure_body();
            } else {
                return;
            }
        }
        match name {
            "body" | "html" => {}
            _ if contains(HEAD_ONLY, name) || contains(&["textarea", "xmp", "iframe", "noembed", "plaintext"], name) => {
                if self.cur_tag() == name {
                    self.open.pop();
                } else if self.in_scope(name, Scope::Default) {
                    self.pop_until(name);
                }
            }
            "p" => {
                if !self.in_scope("p", Scope::Button) {
                    self.insert_element("p", Vec::new());
                }
                self.close_p();
            }
            "li" => {
                if self.in_scope("li", Scope::ListItem) {
                    self.generate_implied_end_tags("li");
                    self.pop_until("li");
                }
            }
            "dd" | "dt" => {
                if self.in_scope(name, Scope::Default) {
                    self.generate_implied_end_tags(name);
                    self.pop_until(name);
                }
            }
            _ if contains(HEADINGS, name) => {
                if HEADINGS.iter().any(|h| self.in_scope(h, Scope::Default)) {
                    self.generate_implied_end_tags("");
                    self.pop_until_any(HEADINGS);
                }
            }
            "form" => {
                let f = self.form.take();
                if let Some(f) = f {
                    if let Some(i) = self.open.iter().rposition(|&n| n == f) {
                        self.open.remove(i);
                    }
                }
            }
            "br" => {
                self.reconstruct_fmt();
                self.insert_element("br", Vec::new());
                self.open.pop();
            }
            "table" => {
                if self.in_scope("table", Scope::Table) {
                    self.pop_until("table");
                }
            }
            "tbody" | "thead" | "tfoot" | "tr" => {
                if self.in_scope(name, Scope::Table) {
                    self.pop_until(name);
                }
            }
            "td" | "th" | "caption" => {
                if self.in_scope(name, Scope::Table) {
                    self.generate_implied_end_tags("");
                    self.pop_until(name);
                    self.clear_fmt_to_marker();
                }
            }
            "applet" | "marquee" | "object" => {
                if self.in_scope(name, Scope::Default) {
                    self.generate_implied_end_tags("");
                    self.pop_until(name);
                    self.clear_fmt_to_marker();
                }
            }
            _ if contains(FORMATTING, name) => self.adoption_agency(name),
            _ => self.any_other_end_tag(name),
        }
    }

    /// The adoption agency algorithm (HTML §13.2.6.4.7, "in body" end tags
    /// for formatting elements): repairs mis-nested formatting elements by
    /// cloning them around the furthest block.
    fn adoption_agency(&mut self, subject: &str) {
        // step 2
        let cur = self.current();
        if self.dom.is(cur, subject) && !self.active_fmt.contains(&Some(cur)) {
            self.open.pop();
            return;
        }
        for _outer in 0..8 {
            // step 4.3: formatting element
            let mut fe_pos = None;
            for i in (0..self.active_fmt.len()).rev() {
                match self.active_fmt[i] {
                    None => break,
                    Some(e) if self.dom.is(e, subject) => {
                        fe_pos = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let fe_pos = match fe_pos {
                Some(p) => p,
                None => return self.any_other_end_tag(subject),
            };
            let fe = self.active_fmt[fe_pos].unwrap();
            let fe_idx = match self.open.iter().position(|&n| n == fe) {
                Some(i) => i,
                None => {
                    self.active_fmt.remove(fe_pos);
                    return;
                }
            };
            if !self.in_scope(subject, Scope::Default) {
                return;
            }
            // step 4.7: furthest block
            let fb_idx = (fe_idx + 1..self.open.len()).find(|&i| contains(SPECIAL, self.dom.tag(self.open[i])));
            let fb_idx = match fb_idx {
                Some(i) => i,
                None => {
                    self.open.truncate(fe_idx);
                    self.active_fmt.remove(fe_pos);
                    return;
                }
            };
            let furthest = self.open[fb_idx];
            let common = self.open[fe_idx - 1];
            let mut bookmark = fe_pos;
            let mut node_idx = fb_idx;
            let mut last_node = furthest;
            let mut inner = 0;
            loop {
                inner += 1;
                node_idx -= 1;
                let node = self.open[node_idx];
                if node == fe {
                    break;
                }
                let list_pos = self.active_fmt.iter().position(|&e| e == Some(node));
                if inner > 3 {
                    if let Some(lp) = list_pos {
                        self.active_fmt.remove(lp);
                        if lp < bookmark {
                            bookmark -= 1;
                        }
                        self.open.remove(node_idx);
                        continue;
                    }
                }
                let lp = match list_pos {
                    Some(lp) => lp,
                    None => {
                        self.open.remove(node_idx);
                        continue;
                    }
                };
                let ed = self.dom.elem(node).cloned().unwrap();
                let clone = self.dom.create(NodeData::Element(ed));
                self.active_fmt[lp] = Some(clone);
                self.open[node_idx] = clone;
                if last_node == furthest {
                    bookmark = lp + 1;
                }
                self.dom.append(clone, last_node);
                last_node = clone;
            }
            // step 4.14: insert last_node at the appropriate place for `common`
            if contains(&["table", "tbody", "tfoot", "thead", "tr"], self.dom.tag(common)) {
                if let Some(ti) = self.open.iter().rposition(|&n| self.dom.is(n, "table")) {
                    let table = self.open[ti];
                    if let Some(p) = self.dom.nodes[table].parent {
                        self.dom.insert_before(p, last_node, table);
                    } else {
                        self.dom.append(common, last_node);
                    }
                } else {
                    self.dom.append(common, last_node);
                }
            } else {
                self.dom.append(common, last_node);
            }
            // steps 4.15–4.17: new element takes the furthest block's children
            let ed = self.dom.elem(fe).cloned().unwrap();
            let new_el = self.dom.create(NodeData::Element(ed));
            let kids = core::mem::take(&mut self.dom.nodes[furthest].children);
            for k in kids {
                self.dom.nodes[k].parent = Some(new_el);
                self.dom.nodes[new_el].children.push(k);
            }
            self.dom.append(furthest, new_el);
            // step 4.18: list bookkeeping
            let cur_fe_pos = self.active_fmt.iter().position(|&e| e == Some(fe)).unwrap();
            self.active_fmt.remove(cur_fe_pos);
            if cur_fe_pos < bookmark {
                bookmark -= 1;
            }
            let bookmark = bookmark.min(self.active_fmt.len());
            self.active_fmt.insert(bookmark, Some(new_el));
            // step 4.19: stack bookkeeping
            if let Some(i) = self.open.iter().position(|&n| n == fe) {
                self.open.remove(i);
            }
            let fbi = self.open.iter().position(|&n| n == furthest).unwrap();
            self.open.insert(fbi + 1, new_el);
        }
    }

    fn any_other_end_tag(&mut self, name: &str) {
        for i in (0..self.open.len()).rev() {
            let node = self.open[i];
            let t = self.dom.tag(node).to_string();
            if t == name {
                self.generate_implied_end_tags(name);
                self.open.truncate(i);
                return;
            }
            if contains(SPECIAL, &t) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String;

    fn dump(d: &Dom, id: NodeId, depth: usize, out: &mut String) {
        for &c in &d.nodes[id].children {
            match &d.nodes[c].data {
                NodeData::Element(e) => {
                    out.push_str(&"  ".repeat(depth));
                    out.push_str(&e.name);
                    out.push('\n');
                    dump(d, c, depth + 1, out);
                }
                NodeData::Text(t) => {
                    out.push_str(&"  ".repeat(depth));
                    out.push_str(&std::format!("\"{}\"\n", t));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn implied_and_tables() {
        let d = parse("<title>T</title><p>One<p>Two<table><tr><td>A<td>B</table><ul><li>x<li>y</ul>");
        let mut s = String::new();
        dump(&d, 0, 0, &mut s);
        assert_eq!(s, "html\n  head\n    title\n      \"T\"\n  body\n    p\n      \"One\"\n    p\n      \"Two\"\n    table\n      tbody\n        tr\n          td\n            \"A\"\n          td\n            \"B\"\n    ul\n      li\n        \"x\"\n      li\n        \"y\"\n");
    }

    #[test]
    fn formatting_reconstruct() {
        let d = parse("<p><b>bold<p>still</b> plain");
        let mut s = String::new();
        dump(&d, 0, 0, &mut s);
        assert_eq!(s, "html\n  head\n  body\n    p\n      b\n        \"bold\"\n    p\n      b\n        \"still\"\n      \" plain\"\n");
    }

    #[test]
    fn adoption() {
        // HTML spec §13.2.10.1 example: <b>1<p>2</b>3</p>
        let d = parse("<b>1<p>2</b>3</p>");
        let mut s = String::new();
        dump(&d, 0, 0, &mut s);
        assert_eq!(s, "html\n  head\n  body\n    b\n      \"1\"\n    p\n      b\n        \"2\"\n      \"3\"\n");
        let d = parse("<a href=x>one<p>two<a href=y>three</a></p>");
        let mut s = String::new();
        dump(&d, 0, 0, &mut s);
        assert_eq!(s, "html\n  head\n  body\n    a\n      \"one\"\n    p\n      a\n        \"two\"\n      a\n        \"three\"\n");
    }

    #[test]
    fn foster() {
        let d = parse("<table>oops<tr><td>x</td></tr></table>");
        let mut s = String::new();
        dump(&d, 0, 0, &mut s);
        assert!(s.starts_with("html\n  head\n  body\n    \"oops\"\n    table"), "{}", s);
    }
}
