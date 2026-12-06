//! Engine side of the JavaScript bridge.
//!
//! Page scripts never touch engine memory. They run in a separate JS runtime
//! (a V8 isolate in the native app, a sandboxed Worker in the web build) that
//! keeps its own mirror of the DOM. The engine hands that runtime a snapshot
//! of the document, and the runtime sends back batches of mutation records,
//! which are validated here before they are applied.
//!
//! Mutation records (JSON arrays):
//!   ["e", id, tag, [[name, value], ...]]   create element
//!   ["t", id, text] / ["c", id, text]      create text / comment node
//!   ["i", parent, child, before]           insert (before = -1 appends); moves
//!   ["r", child]                           detach from parent
//!   ["a", id, name, value | null]          set / remove attribute
//!   ["d", id, text]                        set text / comment data
//!   ["v", id, value] / ["k", id, bool]     form control value / checkedness

use crate::dom::{Dom, ElementData, NodeData, NodeId};
use crate::json_str;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Hard cap on the number of DOM nodes a page may create.
pub const MAX_NODES: usize = 1_000_000;

// ------------------------------------------------------------------ tiny JSON reader

#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn as_str(&self) -> Option<&str> {
        if let J::Str(s) = self { Some(s) } else { None }
    }
    pub fn as_f64(&self) -> Option<f64> {
        if let J::Num(n) = self { Some(*n) } else { None }
    }
    pub fn as_arr(&self) -> Option<&[J]> {
        if let J::Arr(a) = self { Some(a) } else { None }
    }
    /// A non-negative integer id.
    pub fn as_id(&self) -> Option<usize> {
        match self {
            J::Num(n) if *n >= 0.0 && *n < 4.0e9 && (*n as u64) as f64 == *n => Some(*n as usize),
            _ => None,
        }
    }
}

pub fn parse_json(s: &str) -> Option<J> {
    let b = s.as_bytes();
    let mut i = 0;
    let v = value(b, &mut i, 0)?;
    ws(b, &mut i);
    if i == b.len() { Some(v) } else { None }
}

fn ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
}

fn value(b: &[u8], i: &mut usize, depth: u32) -> Option<J> {
    if depth > 512 {
        return None;
    }
    ws(b, i);
    match *b.get(*i)? {
        b'n' if b[*i..].starts_with(b"null") => {
            *i += 4;
            Some(J::Null)
        }
        b't' if b[*i..].starts_with(b"true") => {
            *i += 4;
            Some(J::Bool(true))
        }
        b'f' if b[*i..].starts_with(b"false") => {
            *i += 5;
            Some(J::Bool(false))
        }
        b'"' => string(b, i).map(J::Str),
        b'[' => {
            *i += 1;
            let mut v = Vec::new();
            ws(b, i);
            if b.get(*i) == Some(&b']') {
                *i += 1;
                return Some(J::Arr(v));
            }
            loop {
                v.push(value(b, i, depth + 1)?);
                ws(b, i);
                match *b.get(*i)? {
                    b',' => *i += 1,
                    b']' => {
                        *i += 1;
                        return Some(J::Arr(v));
                    }
                    _ => return None,
                }
            }
        }
        b'{' => {
            *i += 1;
            let mut v = Vec::new();
            ws(b, i);
            if b.get(*i) == Some(&b'}') {
                *i += 1;
                return Some(J::Obj(v));
            }
            loop {
                ws(b, i);
                let k = string(b, i)?;
                ws(b, i);
                if b.get(*i) != Some(&b':') {
                    return None;
                }
                *i += 1;
                v.push((k, value(b, i, depth + 1)?));
                ws(b, i);
                match *b.get(*i)? {
                    b',' => *i += 1,
                    b'}' => {
                        *i += 1;
                        return Some(J::Obj(v));
                    }
                    _ => return None,
                }
            }
        }
        _ => {
            let start = *i;
            while *i < b.len() && matches!(b[*i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                *i += 1;
            }
            core::str::from_utf8(&b[start..*i]).ok()?.parse::<f64>().ok().map(J::Num)
        }
    }
}

fn hex4(b: &[u8], i: usize) -> Option<u32> {
    let s = core::str::from_utf8(b.get(i..i + 4)?).ok()?;
    u32::from_str_radix(s, 16).ok()
}

fn string(b: &[u8], i: &mut usize) -> Option<String> {
    if b.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let mut out: Vec<u8> = Vec::new();
    loop {
        let c = *b.get(*i)?;
        *i += 1;
        match c {
            b'"' => return String::from_utf8(out).ok(),
            b'\\' => {
                let e = *b.get(*i)?;
                *i += 1;
                let ch = match e {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'u' => {
                        let mut cp = hex4(b, *i)?;
                        *i += 4;
                        if (0xD800..0xDC00).contains(&cp) && b.get(*i) == Some(&b'\\') && b.get(*i + 1) == Some(&b'u') {
                            if let Some(lo) = hex4(b, *i + 2) {
                                if (0xDC00..0xE000).contains(&lo) {
                                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                    *i += 6;
                                }
                            }
                        }
                        char::from_u32(cp).unwrap_or('\u{FFFD}')
                    }
                    _ => return None,
                };
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            _ => out.push(c),
        }
    }
}

// ------------------------------------------------------------------ snapshot

fn write_node(dom: &Dom, n: NodeId, out: &mut String, depth: u32) {
    let node = &dom.nodes[n];
    match &node.data {
        NodeData::Document => out.push_str(&format!("[{},9,\"#document\",0,[", n)),
        NodeData::Doctype(name) => {
            out.push_str(&format!("[{},10,{}]", n, json_str(name)));
            return;
        }
        NodeData::Text(t) => {
            out.push_str(&format!("[{},3,{}]", n, json_str(t)));
            return;
        }
        NodeData::Comment(t) => {
            out.push_str(&format!("[{},8,{}]", n, json_str(t)));
            return;
        }
        NodeData::Element(e) => {
            out.push_str(&format!("[{},1,{},[", n, json_str(&e.name)));
            for (k, (a, v)) in e.attrs.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                out.push_str(&format!("[{},{}]", json_str(a), json_str(v)));
            }
            out.push_str("],[");
        }
    }
    if depth < 2000 {
        for (k, &c) in node.children.iter().enumerate() {
            if k > 0 {
                out.push(',');
            }
            write_node(dom, c, out, depth + 1);
        }
    }
    out.push_str("]]");
}

impl crate::Page {
    /// The document as nested arrays [id, type, name|data, attrs, children]
    /// plus form state, for the JS runtime to build its DOM mirror from.
    pub fn js_snapshot(&self) -> String {
        let mut tree = String::with_capacity(self.dom.nodes.len() * 32);
        write_node(&self.dom, Dom::ROOT, &mut tree, 0);
        let values: Vec<String> = self.values.iter().map(|(k, v)| format!("[{},{}]", k, json_str(v))).collect();
        let checked: Vec<String> = self.checked.iter().map(|(k, v)| format!("[{},{}]", k, v)).collect();
        format!(
            "{{\"next\":{},\"tree\":{},\"values\":[{}],\"checked\":[{}]}}",
            self.dom.nodes.len(),
            tree,
            values.join(","),
            checked.join(",")
        )
    }

    fn valid_node(&self, id: usize) -> bool {
        id < self.dom.nodes.len()
    }

    fn create_at(&mut self, id: usize, data: NodeData) -> bool {
        let len = self.dom.nodes.len();
        if id < len || id >= MAX_NODES || id > len + 100_000 {
            return false;
        }
        while self.dom.nodes.len() < id {
            self.dom.create(NodeData::Comment(String::new()));
        }
        self.dom.create(data);
        true
    }

    fn is_inclusive_ancestor(&self, anc: NodeId, mut n: NodeId) -> bool {
        loop {
            if n == anc {
                return true;
            }
            match self.dom.nodes[n].parent {
                Some(p) => n = p,
                None => return false,
            }
        }
    }

    /// Apply one batch of mutation records. Invalid records are skipped.
    /// Returns how many records were applied.
    pub fn apply_mutations(&mut self, records: &J) -> usize {
        let list = match records.as_arr() {
            Some(l) => l,
            None => return 0,
        };
        let mut applied = 0;
        for r in list {
            let r = match r.as_arr() {
                Some(r) if !r.is_empty() => r,
                _ => continue,
            };
            let op = r[0].as_str().unwrap_or("");
            let id = r.get(1).and_then(|v| v.as_id());
            let ok = match (op, id) {
                ("e", Some(id)) => {
                    let tag = r.get(2).and_then(|t| t.as_str()).unwrap_or("");
                    if !valid_name(tag) {
                        false
                    } else {
                        let mut attrs = Vec::new();
                        for a in r.get(3).and_then(|a| a.as_arr()).unwrap_or(&[]) {
                            if let (Some(k), Some(v)) = (a.as_arr().and_then(|a| a.first()).and_then(|k| k.as_str()), a.as_arr().and_then(|a| a.get(1)).and_then(|v| v.as_str())) {
                                if valid_name(k) && !attrs.iter().any(|(x, _): &(String, String)| x == k) {
                                    attrs.push((k.to_string(), v.to_string()));
                                }
                            }
                        }
                        self.create_at(id, NodeData::Element(ElementData { name: tag.to_ascii_lowercase(), attrs }))
                    }
                }
                ("t", Some(id)) => {
                    let t = r.get(2).and_then(|t| t.as_str()).unwrap_or("").to_string();
                    self.create_at(id, NodeData::Text(t))
                }
                ("c", Some(id)) => {
                    let t = r.get(2).and_then(|t| t.as_str()).unwrap_or("").to_string();
                    self.create_at(id, NodeData::Comment(t))
                }
                ("i", Some(parent)) => {
                    let child = r.get(2).and_then(|v| v.as_id());
                    let before = r.get(3).and_then(|v| v.as_id());
                    match child {
                        Some(child) if self.valid_node(parent) && self.valid_node(child) && child != Dom::ROOT => {
                            let parent_ok = matches!(self.dom.nodes[parent].data, NodeData::Element(_) | NodeData::Document);
                            let child_ok = !matches!(self.dom.nodes[child].data, NodeData::Document);
                            // no cycles: the child may not be an inclusive ancestor of the parent
                            if !parent_ok || !child_ok || self.is_inclusive_ancestor(child, parent) {
                                false
                            } else {
                                match before {
                                    Some(b) if self.valid_node(b) && self.dom.nodes[b].parent == Some(parent) && b != child => self.dom.insert_before(parent, child, b),
                                    _ => self.dom.append(parent, child),
                                }
                                true
                            }
                        }
                        _ => false,
                    }
                }
                ("r", Some(child)) if self.valid_node(child) && child != Dom::ROOT => {
                    if let Some(p) = self.dom.nodes[child].parent.take() {
                        self.dom.nodes[p].children.retain(|&c| c != child);
                    }
                    true
                }
                ("a", Some(id)) if self.valid_node(id) => {
                    let name = r.get(2).and_then(|t| t.as_str()).unwrap_or("");
                    let val = r.get(3).and_then(|t| t.as_str()).map(|s| s.to_string());
                    match self.dom.elem_mut(id) {
                        Some(e) if valid_name(name) => {
                            let name = name.to_string();
                            match val {
                                Some(v) => match e.attrs.iter_mut().find(|(k, _)| *k == name) {
                                    Some(a) => a.1 = v,
                                    None => e.attrs.push((name, v)),
                                },
                                None => e.attrs.retain(|(k, _)| *k != name),
                            }
                            true
                        }
                        _ => false,
                    }
                }
                ("d", Some(id)) if self.valid_node(id) => {
                    let t = r.get(2).and_then(|t| t.as_str()).unwrap_or("").to_string();
                    match &mut self.dom.nodes[id].data {
                        NodeData::Text(s) | NodeData::Comment(s) => {
                            *s = t;
                            true
                        }
                        _ => false,
                    }
                }
                ("v", Some(id)) if self.valid_node(id) => {
                    let t = r.get(2).and_then(|t| t.as_str()).unwrap_or("").to_string();
                    self.values.insert(id, t);
                    true
                }
                ("k", Some(id)) if self.valid_node(id) => {
                    self.checked.insert(id, r.get(2) == Some(&J::Bool(true)));
                    true
                }
                _ => false,
            };
            if ok {
                applied += 1;
            }
        }
        if applied > 0 {
            // structure, attributes or form state changed: recompute styles
            self.style_cache = None;
            self.style_gen += 1;
            if let Some(t) = self.dom.find_first("title") {
                self.title = crate::boxtree::collapse_ws(&self.dom.text_content(t));
            }
        }
        applied
    }

    /// Border-box rectangles of rendered elements: flat [id, x, y, w, h, ...].
    pub fn geometry_json(&self) -> String {
        let out = match self.out.as_ref() {
            Some(o) => o,
            None => return "[]".into(),
        };
        let mut rects: alloc::collections::BTreeMap<NodeId, (f32, f32, f32, f32)> = alloc::collections::BTreeMap::new();
        for c in &out.dl {
            if let crate::layout::Cmd::Area { x, y, w, h, node } | crate::layout::Cmd::Control { x, y, w, h, node } | crate::layout::Cmd::Link { x, y, w, h, node, .. } = c {
                let e = rects.entry(*node).or_insert((*x, *y, *x + *w, *y + *h));
                e.0 = e.0.min(*x);
                e.1 = e.1.min(*y);
                e.2 = e.2.max(*x + *w);
                e.3 = e.3.max(*y + *h);
            }
            if let crate::layout::Cmd::Image { x, y, w, h, .. } = c {
                let _ = (x, y, w, h);
            }
        }
        let mut s = String::with_capacity(rects.len() * 24);
        s.push('[');
        for (k, (n, r)) in rects.iter().enumerate() {
            if k > 0 {
                s.push(',');
            }
            s.push_str(&format!("{},{},{},{},{}", n, crate::num(r.0), crate::num(r.1), crate::num(r.2 - r.0), crate::num(r.3 - r.1)));
        }
        s.push(']');
        s
    }

    /// Deepest element painted at (x, y) in document coordinates.
    pub fn node_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let out = self.out.as_ref()?;
        for c in out.dl.iter().rev() {
            match c {
                crate::layout::Cmd::Area { x: cx, y: cy, w, h, node } | crate::layout::Cmd::Link { x: cx, y: cy, w, h, node, .. } | crate::layout::Cmd::Control { x: cx, y: cy, w, h, node } => {
                    if x >= *cx && x < cx + w && y >= *cy && y < cy + h {
                        return Some(*node);
                    }
                }
                _ => {}
            }
        }
        self.dom.find_first("body")
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() < 256 && !n.bytes().any(|b| b <= b' ' || matches!(b, b'"' | b'\'' | b'>' | b'/' | b'=' | b'<' | 0x7f))
}

// ------------------------------------------------------------------ fragment parsing

fn write_plain(dom: &Dom, n: NodeId, out: &mut String, depth: u32) {
    let node = &dom.nodes[n];
    match &node.data {
        NodeData::Text(t) => out.push_str(&format!("[3,{}]", json_str(t))),
        NodeData::Comment(t) => out.push_str(&format!("[8,{}]", json_str(t))),
        NodeData::Element(e) => {
            out.push_str(&format!("[1,{},[", json_str(&e.name)));
            for (k, (a, v)) in e.attrs.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                out.push_str(&format!("[{},{}]", json_str(a), json_str(v)));
            }
            out.push_str("],[");
            if depth < 2000 {
                for (k, &c) in node.children.iter().enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    write_plain(dom, c, out, depth + 1);
                }
            }
            out.push_str("]]");
        }
        _ => out.push_str("[8,\"\"]"),
    }
}

/// HTML fragment parsing (for innerHTML, outerHTML, insertAdjacentHTML,
/// DOMParser): parses `html` as if inside a `context` element and returns the
/// resulting nodes as nested arrays [type, name|data, attrs, children].
pub fn parse_fragment(html: &str, context: &str) -> String {
    let ctx = context.to_ascii_lowercase();
    let (prefix, path): (&str, &[&str]) = match ctx.as_str() {
        "table" => ("<table>", &["table"]),
        "tbody" | "thead" | "tfoot" => ("<table><tbody>", &["table", "tbody"]),
        "tr" => ("<table><tbody><tr>", &["table", "tbody", "tr"]),
        "td" | "th" => ("<table><tbody><tr><td>", &["table", "tbody", "tr", "td"]),
        "select" => ("<select>", &["select"]),
        "#document" | "html" => ("", &[]),
        _ => ("<body>", &[]),
    };
    let full = if ctx == "#document" || ctx == "html" { html.to_string() } else { format!("<!DOCTYPE html><html><head></head>{}{}", prefix, html) };
    let dom = crate::treebuilder::parse(&full);
    let mut out = String::from("[");
    if ctx == "#document" || ctx == "html" {
        // a whole document (DOMParser / document.write before load)
        let kids = &dom.nodes[Dom::ROOT].children;
        for (k, &c) in kids.iter().enumerate() {
            if k > 0 {
                out.push(',');
            }
            write_plain(&dom, c, &mut out, 0);
        }
        out.push(']');
        return out;
    }
    // locate the container: body, then down the wrapper path
    let mut cur = match dom.find_first("body") {
        Some(b) => b,
        None => return "[]".into(),
    };
    for tag in path {
        match dom.nodes[cur].children.iter().copied().find(|&c| dom.is(c, tag)) {
            Some(c) => cur = c,
            None => break,
        }
    }
    for (k, &c) in dom.nodes[cur].children.iter().enumerate() {
        if k > 0 {
            out.push(',');
        }
        write_plain(&dom, c, &mut out, 0);
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_roundtrip() {
        let j = parse_json(r#"{"a":[1,-2.5,"x\né😀",true,null],"b":{}}"#).unwrap();
        if let J::Obj(o) = &j {
            assert_eq!(o[0].0, "a");
            let a = o[0].1.as_arr().unwrap();
            assert_eq!(a[2].as_str(), Some("x\né😀"));
            assert_eq!(a[1].as_f64(), Some(-2.5));
        } else {
            panic!()
        }
        assert!(parse_json("[1,").is_none());
        assert!(parse_json("[1] x").is_none());
    }
    #[test]
    fn fragments() {
        assert_eq!(parse_fragment("<b>hi</b> there", "div"), r#"[[1,"b",[],[[3,"hi"]]],[3," there"]]"#);
        assert_eq!(parse_fragment("<td>1</td>", "tr"), r#"[[1,"td",[],[[3,"1"]]]]"#);
        assert_eq!(parse_fragment("<script>x<y</script>", "div"), r#"[[1,"script",[],[[3,"x<y"]]]]"#);
    }
}
