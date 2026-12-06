//! CSS parsing: tokenizer (CSS Syntax Level 3 §4), component values and rule
//! parsing (§5), selectors (Selectors Level 3/4 subset) with specificity,
//! and media queries (Media Queries Level 3/4 subset).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Function(String),
    AtKeyword(String),
    Hash(String, bool),
    Str(String),
    BadStr,
    Url(String),
    BadUrl,
    Delim(char),
    Number(f32),
    Percentage(f32),
    Dimension(f32, String),
    Ws,
    Cdo,
    Cdc,
    Colon,
    Semicolon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    LBrace,
    RBrace,
}

// ---------------------------------------------------------------- tokenizer

struct Lexer {
    c: Vec<char>,
    p: usize,
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c as u32 >= 0x80
}
fn is_name(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

impl Lexer {
    fn at(&self, o: usize) -> char {
        *self.c.get(self.p + o).unwrap_or(&'\0')
    }
    fn eof(&self) -> bool {
        self.p >= self.c.len()
    }
    fn valid_escape(&self, o: usize) -> bool {
        self.at(o) == '\\' && self.at(o + 1) != '\n' && !(self.p + o + 1 >= self.c.len())
    }
    fn starts_ident(&self, o: usize) -> bool {
        let c = self.at(o);
        if c == '-' {
            let n = self.at(o + 1);
            is_name_start(n) || n == '-' || self.valid_escape(o + 1)
        } else if is_name_start(c) {
            true
        } else {
            self.valid_escape(o)
        }
    }
    fn starts_number(&self) -> bool {
        let (a, b, c) = (self.at(0), self.at(1), self.at(2));
        if a == '+' || a == '-' {
            b.is_ascii_digit() || (b == '.' && c.is_ascii_digit())
        } else if a == '.' {
            b.is_ascii_digit()
        } else {
            a.is_ascii_digit()
        }
    }
    fn escape(&mut self) -> char {
        // just past '\'
        let mut hex = String::new();
        while hex.len() < 6 && self.at(0).is_ascii_hexdigit() {
            hex.push(self.at(0));
            self.p += 1;
        }
        if !hex.is_empty() {
            if matches!(self.at(0), ' ' | '\t' | '\n') {
                self.p += 1;
            }
            let v = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
            if v == 0 || v > 0x10FFFF || (0xD800..=0xDFFF).contains(&v) {
                return '\u{FFFD}';
            }
            return char::from_u32(v).unwrap_or('\u{FFFD}');
        }
        if self.eof() {
            return '\u{FFFD}';
        }
        let c = self.at(0);
        self.p += 1;
        c
    }
    fn name(&mut self) -> String {
        let mut s = String::new();
        loop {
            let c = self.at(0);
            if self.p < self.c.len() && is_name(c) {
                s.push(c);
                self.p += 1;
            } else if self.valid_escape(0) {
                self.p += 1;
                s.push(self.escape());
            } else {
                return s;
            }
        }
    }
    fn number(&mut self) -> f32 {
        let start = self.p;
        if self.at(0) == '+' || self.at(0) == '-' {
            self.p += 1;
        }
        while self.at(0).is_ascii_digit() {
            self.p += 1;
        }
        if self.at(0) == '.' && self.at(1).is_ascii_digit() {
            self.p += 1;
            while self.at(0).is_ascii_digit() {
                self.p += 1;
            }
        }
        if (self.at(0) == 'e' || self.at(0) == 'E')
            && (self.at(1).is_ascii_digit() || ((self.at(1) == '+' || self.at(1) == '-') && self.at(2).is_ascii_digit()))
        {
            self.p += 2;
            while self.at(0).is_ascii_digit() {
                self.p += 1;
            }
        }
        let s: String = self.c[start..self.p].iter().collect();
        s.parse::<f32>().unwrap_or(0.0)
    }
    fn numeric(&mut self) -> Tok {
        let n = self.number();
        if self.starts_ident(0) {
            let u = self.name();
            Tok::Dimension(n, u.to_ascii_lowercase())
        } else if self.at(0) == '%' {
            self.p += 1;
            Tok::Percentage(n)
        } else {
            Tok::Number(n)
        }
    }
    fn string(&mut self, q: char) -> Tok {
        let mut s = String::new();
        loop {
            if self.eof() {
                return Tok::Str(s);
            }
            let c = self.at(0);
            self.p += 1;
            if c == q {
                return Tok::Str(s);
            }
            if c == '\n' {
                self.p -= 1;
                return Tok::BadStr;
            }
            if c == '\\' {
                if self.eof() {
                    continue;
                }
                if self.at(0) == '\n' {
                    self.p += 1;
                    continue;
                }
                s.push(self.escape());
                continue;
            }
            s.push(c);
        }
    }
    fn url(&mut self) -> Tok {
        while matches!(self.at(0), ' ' | '\t' | '\n') {
            self.p += 1;
        }
        let mut s = String::new();
        loop {
            if self.eof() {
                return Tok::Url(s);
            }
            let c = self.at(0);
            self.p += 1;
            match c {
                ')' => return Tok::Url(s),
                ' ' | '\t' | '\n' => {
                    while matches!(self.at(0), ' ' | '\t' | '\n') {
                        self.p += 1;
                    }
                    if self.at(0) == ')' || self.eof() {
                        self.p += 1;
                        return Tok::Url(s);
                    }
                    self.bad_url_remnants();
                    return Tok::BadUrl;
                }
                '"' | '\'' | '(' => {
                    self.bad_url_remnants();
                    return Tok::BadUrl;
                }
                '\\' => {
                    if self.valid_escape(0) || !self.eof() {
                        s.push(self.escape());
                    }
                }
                c => s.push(c),
            }
        }
    }
    fn bad_url_remnants(&mut self) {
        while !self.eof() {
            let c = self.at(0);
            self.p += 1;
            if c == ')' {
                return;
            }
            if c == '\\' && !self.eof() {
                self.p += 1;
            }
        }
    }
    fn ident_like(&mut self) -> Tok {
        let name = self.name();
        if self.at(0) == '(' {
            self.p += 1;
            if name.eq_ignore_ascii_case("url") {
                let mut o = 0;
                while matches!(self.at(o), ' ' | '\t' | '\n') {
                    o += 1;
                }
                if self.at(o) == '"' || self.at(o) == '\'' {
                    return Tok::Function(name.to_ascii_lowercase());
                }
                return self.url();
            }
            return Tok::Function(name.to_ascii_lowercase());
        }
        Tok::Ident(name)
    }

    fn next(&mut self) -> Option<Tok> {
        // comments
        while self.at(0) == '/' && self.at(1) == '*' {
            self.p += 2;
            while !self.eof() && !(self.at(0) == '*' && self.at(1) == '/') {
                self.p += 1;
            }
            self.p += 2;
        }
        if self.eof() {
            return None;
        }
        let c = self.at(0);
        Some(match c {
            ' ' | '\t' | '\n' | '\r' | '\x0c' => {
                while matches!(self.at(0), ' ' | '\t' | '\n' | '\r' | '\x0c') {
                    self.p += 1;
                }
                Tok::Ws
            }
            '"' | '\'' => {
                self.p += 1;
                self.string(c)
            }
            '#' => {
                if is_name(self.at(1)) || self.valid_escape(1) {
                    self.p += 1;
                    let is_id = self.starts_ident(0);
                    Tok::Hash(self.name(), is_id)
                } else {
                    self.p += 1;
                    Tok::Delim('#')
                }
            }
            '(' => { self.p += 1; Tok::LParen }
            ')' => { self.p += 1; Tok::RParen }
            '[' => { self.p += 1; Tok::LBracket }
            ']' => { self.p += 1; Tok::RBracket }
            '{' => { self.p += 1; Tok::LBrace }
            '}' => { self.p += 1; Tok::RBrace }
            ',' => { self.p += 1; Tok::Comma }
            ':' => { self.p += 1; Tok::Colon }
            ';' => { self.p += 1; Tok::Semicolon }
            '+' | '.' => {
                if self.starts_number() {
                    self.numeric()
                } else {
                    self.p += 1;
                    Tok::Delim(c)
                }
            }
            '-' => {
                if self.starts_number() {
                    self.numeric()
                } else if self.at(1) == '-' && self.at(2) == '>' {
                    self.p += 3;
                    Tok::Cdc
                } else if self.starts_ident(0) {
                    self.ident_like()
                } else {
                    self.p += 1;
                    Tok::Delim('-')
                }
            }
            '<' => {
                if self.at(1) == '!' && self.at(2) == '-' && self.at(3) == '-' {
                    self.p += 4;
                    Tok::Cdo
                } else {
                    self.p += 1;
                    Tok::Delim('<')
                }
            }
            '@' => {
                if self.starts_ident(1) {
                    self.p += 1;
                    Tok::AtKeyword(self.name().to_ascii_lowercase())
                } else {
                    self.p += 1;
                    Tok::Delim('@')
                }
            }
            '\\' => {
                if self.valid_escape(0) {
                    self.ident_like()
                } else {
                    self.p += 1;
                    Tok::Delim('\\')
                }
            }
            c if c.is_ascii_digit() => self.numeric(),
            c if is_name_start(c) => self.ident_like(),
            c => {
                self.p += 1;
                Tok::Delim(c)
            }
        })
    }
}

pub fn tokenize(src: &str) -> Vec<Tok> {
    let mut l = Lexer { c: src.chars().map(|c| if c == '\0' { '\u{FFFD}' } else { c }).collect(), p: 0 };
    let mut v = Vec::new();
    while let Some(t) = l.next() {
        v.push(t);
    }
    v
}

// ------------------------------------------------------- component values

#[derive(Debug, Clone, PartialEq)]
pub enum CV {
    T(Tok),
    Func(String, Vec<CV>),
    Block(char, Vec<CV>),
}

struct P<'a> {
    t: &'a [Tok],
    i: usize,
}

impl<'a> P<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn component(&mut self) -> Option<CV> {
        let t = self.t.get(self.i)?.clone();
        self.i += 1;
        Some(match t {
            Tok::Function(name) => CV::Func(name, self.until(Tok::RParen)),
            Tok::LParen => CV::Block('(', self.until(Tok::RParen)),
            Tok::LBracket => CV::Block('[', self.until(Tok::RBracket)),
            Tok::LBrace => CV::Block('{', self.until(Tok::RBrace)),
            t => CV::T(t),
        })
    }
    fn until(&mut self, end: Tok) -> Vec<CV> {
        let mut v = Vec::new();
        while let Some(t) = self.peek() {
            if *t == end {
                self.i += 1;
                break;
            }
            if let Some(c) = self.component() {
                v.push(c);
            }
        }
        v
    }
}

pub fn parse_component_values(src: &str) -> Vec<CV> {
    let toks = tokenize(src);
    let mut p = P { t: &toks, i: 0 };
    let mut v = Vec::new();
    while let Some(c) = p.component() {
        v.push(c);
    }
    v
}

// ---------------------------------------------------------------- rules

#[derive(Debug, Clone)]
pub struct Declaration {
    pub name: String,
    pub value: Vec<CV>,
    pub important: bool,
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub decls: Vec<Declaration>,
    /// Media query list that must match (from enclosing @media blocks).
    pub media: Vec<MediaQueryList>,
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    pub rules: Vec<StyleRule>,
    /// (@import url, media condition)
    pub imports: Vec<(String, Vec<MediaQueryList>)>,
    /// Declarations of each @font-face rule
    pub font_faces: Vec<Vec<Declaration>>,
}

pub fn parse_stylesheet(src: &str) -> Stylesheet {
    let toks = tokenize(src);
    let mut p = P { t: &toks, i: 0 };
    let mut comps = Vec::new();
    while let Some(c) = p.component() {
        comps.push(c);
    }
    let mut sheet = Stylesheet::default();
    parse_rule_list(&comps, &Vec::new(), &mut sheet, true);
    sheet
}

fn parse_rule_list(comps: &[CV], media: &Vec<MediaQueryList>, sheet: &mut Stylesheet, top: bool) {
    let mut i = 0;
    while i < comps.len() {
        match &comps[i] {
            CV::T(Tok::Ws) | CV::T(Tok::Cdo) | CV::T(Tok::Cdc) => {
                i += 1;
            }
            CV::T(Tok::AtKeyword(kw)) => {
                // at-rule: prelude up to ';' or a {} block
                let kw = kw.clone();
                let start = i + 1;
                let mut j = start;
                let mut block = None;
                while j < comps.len() {
                    match &comps[j] {
                        CV::T(Tok::Semicolon) => break,
                        CV::Block('{', b) => {
                            block = Some(b);
                            break;
                        }
                        _ => j += 1,
                    }
                }
                let prelude = &comps[start..j.min(comps.len())];
                match (kw.as_str(), block) {
                    ("media", Some(b)) => {
                        let mut m = media.clone();
                        m.push(parse_media_query_list(prelude));
                        parse_rule_list(b, &m, sheet, false);
                    }
                    ("supports", Some(b)) => {
                        if eval_supports(prelude) {
                            parse_rule_list(b, media, sheet, false);
                        }
                    }
                    ("container", Some(b)) => {
                        // Container queries are evaluated against the viewport: an
                        // approximation that matches the common page-level case.
                        let cond: Vec<CV> = {
                            let mut v: Vec<CV> = prelude.to_vec();
                            while let Some(CV::T(Tok::Ws)) = v.first() {
                                v.remove(0);
                            }
                            if let Some(CV::T(Tok::Ident(i))) = v.first() {
                                if !matches!(i.to_ascii_lowercase().as_str(), "not" | "and" | "or" | "style") {
                                    v.remove(0); // container name
                                }
                            }
                            v
                        };
                        let mut m = media.clone();
                        m.push(parse_media_query_list(&cond));
                        parse_rule_list(b, &m, sheet, false);
                    }
                    ("layer", Some(b)) | ("document", Some(b)) | ("scope", Some(b)) | ("starting-style", Some(b)) => {
                        parse_rule_list(b, media, sheet, false)
                    }
                    ("import", None) if top => {
                        let mut url = None;
                        let mut rest_at = prelude.len();
                        for (k, c) in prelude.iter().enumerate() {
                            match c {
                                CV::T(Tok::Str(s)) | CV::T(Tok::Url(s)) => {
                                    url = Some(s.clone());
                                    rest_at = k + 1;
                                    break;
                                }
                                CV::Func(f, args) if f == "url" => {
                                    if let Some(CV::T(Tok::Str(s))) = args.iter().find(|a| !matches!(a, CV::T(Tok::Ws))) {
                                        url = Some(s.clone());
                                    }
                                    rest_at = k + 1;
                                    break;
                                }
                                _ => {}
                            }
                        }
                        if let Some(u) = url {
                            let mut m = media.clone();
                            let mq = &prelude[rest_at..];
                            if mq.iter().any(|c| !matches!(c, CV::T(Tok::Ws))) {
                                m.push(parse_media_query_list(mq));
                            }
                            sheet.imports.push((u, m));
                        }
                    }
                    ("font-face", Some(b)) => sheet.font_faces.push(parse_declarations(b)),
                    _ => {} // @keyframes, @page, @charset, ...: ignored
                }
                i = j + 1;
            }
            _ => {
                // qualified rule: prelude until {} block
                let start = i;
                let mut j = i;
                while j < comps.len() && !matches!(comps[j], CV::Block('{', _)) {
                    j += 1;
                }
                if j >= comps.len() {
                    break;
                }
                if let CV::Block(_, body) = &comps[j] {
                    parse_style_block(&comps[start..j], body, media, sheet, 0);
                }
                i = j + 1;
            }
        }
    }
}

/// A style rule's block: declarations plus nested rules (CSS Nesting 1).
/// Nested selectors are resolved by replacing `&` with `:is(<parent>)`, or by
/// prefixing `:is(<parent>) ` when no `&` is present.
fn parse_style_block(prelude: &[CV], body: &[CV], media: &Vec<MediaQueryList>, sheet: &mut Stylesheet, depth: u32) {
    let selectors = match parse_selector_list(prelude) {
        Some(s) => s,
        None => return,
    };
    // split the body into declaration text and nested rules
    let mut decl_parts: Vec<CV> = Vec::new();
    let mut nested: Vec<(Vec<CV>, Vec<CV>)> = Vec::new(); // (prelude, block)
    let mut stmt: Vec<CV> = Vec::new();
    for c in body {
        match c {
            CV::T(Tok::Semicolon) => {
                decl_parts.extend(stmt.drain(..));
                decl_parts.push(c.clone());
            }
            CV::Block('{', inner) => {
                // a {} block always starts a nested rule here (no custom-property blocks)
                let is_decl = false;
                if is_decl {
                    stmt.push(c.clone());
                } else {
                    nested.push((core::mem::take(&mut stmt), inner.clone()));
                }
            }
            _ => stmt.push(c.clone()),
        }
    }
    decl_parts.extend(stmt);
    let decls = parse_declarations(&decl_parts);
    if !decls.is_empty() {
        sheet.rules.push(StyleRule { selectors, decls, media: media.clone() });
    }
    if depth > 8 {
        return;
    }
    for (pre, block) in nested {
        let first = pre.iter().find(|x| !matches!(x, CV::T(Tok::Ws)));
        if let Some(CV::T(Tok::AtKeyword(kw))) = first {
            let rest: Vec<CV> = pre.iter().skip_while(|x| !matches!(x, CV::T(Tok::AtKeyword(_)))).skip(1).cloned().collect();
            match kw.as_str() {
                "media" => {
                    let mut m = media.clone();
                    m.push(parse_media_query_list(&rest));
                    parse_style_block(prelude, &block, &m, sheet, depth + 1);
                }
                "supports" => {
                    if eval_supports(&rest) {
                        parse_style_block(prelude, &block, media, sheet, depth + 1);
                    }
                }
                "container" | "layer" | "scope" => parse_style_block(prelude, &block, media, sheet, depth + 1),
                _ => {}
            }
            continue;
        }
        // resolve the nested selector list against the parent
        let parent: Vec<CV> = prelude.to_vec();
        let mut resolved: Vec<CV> = Vec::new();
        for (k, part) in pre.split(|x| matches!(x, CV::T(Tok::Comma))).enumerate() {
            if k > 0 {
                resolved.push(CV::T(Tok::Comma));
            }
            let has_amp = part.iter().any(|x| matches!(x, CV::T(Tok::Delim('&'))));
            if !has_amp {
                resolved.push(CV::T(Tok::Colon));
                resolved.push(CV::Func("is".into(), parent.clone()));
                resolved.push(CV::T(Tok::Ws));
            }
            for x in part {
                if matches!(x, CV::T(Tok::Delim('&'))) {
                    resolved.push(CV::T(Tok::Colon));
                    resolved.push(CV::Func("is".into(), parent.clone()));
                } else {
                    resolved.push(x.clone());
                }
            }
        }
        parse_style_block(&resolved, &block, media, sheet, depth + 1);
    }
}

fn eval_supports(prelude: &[CV]) -> bool {
    // Conservatively accept "(prop: value)" for properties we implement, and
    // reject "not (...)" / selector() forms.
    let mut ok = true;
    for c in prelude {
        match c {
            CV::T(Tok::Ident(i)) if i.eq_ignore_ascii_case("not") => return false,
            CV::Func(f, _) if f == "selector" => return false,
            CV::Block('(', inner) => {
                let decls = parse_declarations(inner);
                if let Some(d) = decls.first() {
                    ok &= crate::style::is_supported_property(&d.name);
                }
            }
            _ => {}
        }
    }
    ok
}

pub fn parse_declarations(body: &[CV]) -> Vec<Declaration> {
    let mut out = Vec::new();
    for part in body.split(|c| matches!(c, CV::T(Tok::Semicolon))) {
        let part: Vec<&CV> = part.iter().collect();
        let mut k = 0;
        while k < part.len() && matches!(part[k], CV::T(Tok::Ws)) {
            k += 1;
        }
        let name = match part.get(k) {
            Some(CV::T(Tok::Ident(n))) => n.to_ascii_lowercase(),
            _ => continue,
        };
        k += 1;
        while k < part.len() && matches!(part[k], CV::T(Tok::Ws)) {
            k += 1;
        }
        if !matches!(part.get(k), Some(CV::T(Tok::Colon))) {
            continue;
        }
        k += 1;
        let mut value: Vec<CV> = part[k..].iter().map(|c| (*c).clone()).collect();
        // trim whitespace
        while matches!(value.last(), Some(CV::T(Tok::Ws))) {
            value.pop();
        }
        while matches!(value.first(), Some(CV::T(Tok::Ws))) {
            value.remove(0);
        }
        let mut important = false;
        let n = value.len();
        if n >= 2 {
            if let (CV::T(Tok::Delim('!')), CV::T(Tok::Ident(imp))) = (&value[n - 2], &value[n - 1]) {
                if imp.eq_ignore_ascii_case("important") {
                    important = true;
                    value.truncate(n - 2);
                }
            } else if n >= 3 {
                if let (CV::T(Tok::Delim('!')), CV::T(Tok::Ws), CV::T(Tok::Ident(imp))) = (&value[n - 3], &value[n - 2], &value[n - 1]) {
                    if imp.eq_ignore_ascii_case("important") {
                        important = true;
                        value.truncate(n - 3);
                    }
                }
            }
            while matches!(value.last(), Some(CV::T(Tok::Ws))) {
                value.pop();
            }
        }
        if value.is_empty() && !name.starts_with("--") {
            continue;
        }
        out.push(Declaration { name, value, important });
    }
    out
}

pub fn parse_inline_style(src: &str) -> Vec<Declaration> {
    parse_declarations(&parse_component_values(src))
}

// ---------------------------------------------------------------- selectors

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttrOp {
    Exists,
    Eq(String),
    Includes(String),
    DashMatch(String),
    Prefix(String),
    Suffix(String),
    Substring(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttrSel {
    pub name: String,
    pub op: AttrOp,
    pub ci: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(i32, i32, bool),  // a, b, from_end
    NthOfType(i32, i32, bool),
    Link,
    Root,
    Empty,
    Checked,
    Disabled,
    Enabled,
    Not(Box<Vec<Selector>>),
    Is(Box<Vec<Selector>>),
    Has, // never matches (unsupported relational)
    Hover,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PseudoElement {
    Before,
    After,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSel>,
    pub pseudos: Vec<Pseudo>,
}

/// A complex selector, stored right-to-left: `parts[0]` is the subject.
/// `parts[i].1` is the combinator linking `parts[i]` to `parts[i+1]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    pub parts: Vec<(Compound, Combinator)>,
    pub specificity: u32,
    pub pseudo_element: Option<PseudoElement>,
    /// source text (for developer tools)
    pub text: String,
}

pub fn parse_selector_list(prelude: &[CV]) -> Option<Vec<Selector>> {
    let mut out = Vec::new();
    for part in prelude.split(|c| matches!(c, CV::T(Tok::Comma))) {
        out.push(parse_complex(part)?);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Forgiving selector list (for :is/:where): invalid entries are dropped.
fn parse_forgiving(prelude: &[CV]) -> Vec<Selector> {
    prelude.split(|c| matches!(c, CV::T(Tok::Comma))).filter_map(parse_complex).collect()
}

fn parse_complex(toks: &[CV]) -> Option<Selector> {
    let mut s = parse_complex_inner(toks)?;
    s.text = String::from(cv_to_string(toks).trim());
    Some(s)
}

fn fmt_num(n: f32) -> String {
    if n == (n as i64) as f32 && n.abs() < 1e15 {
        alloc::format!("{}", n as i64)
    } else {
        alloc::format!("{}", n)
    }
}

/// Serialise component values back to CSS text (CSS Syntax 3 §9, simplified).
pub fn cv_to_string(v: &[CV]) -> String {
    let mut s = String::new();
    for c in v {
        match c {
            CV::T(t) => match t {
                Tok::Ident(x) => s.push_str(x),
                Tok::Function(x) => {
                    s.push_str(x);
                    s.push('(');
                }
                Tok::AtKeyword(x) => {
                    s.push('@');
                    s.push_str(x);
                }
                Tok::Hash(x, _) => {
                    s.push('#');
                    s.push_str(x);
                }
                Tok::Str(x) => {
                    s.push('"');
                    s.push_str(&x.replace('"', "\\\""));
                    s.push('"');
                }
                Tok::Url(x) => {
                    s.push_str("url(");
                    s.push_str(x);
                    s.push(')');
                }
                Tok::Delim(d) => s.push(*d),
                Tok::Number(n) => s.push_str(&fmt_num(*n)),
                Tok::Percentage(n) => {
                    s.push_str(&fmt_num(*n));
                    s.push('%');
                }
                Tok::Dimension(n, u) => {
                    s.push_str(&fmt_num(*n));
                    s.push_str(u);
                }
                Tok::Ws => {
                    if !s.ends_with(' ') {
                        s.push(' ');
                    }
                }
                Tok::Colon => s.push(':'),
                Tok::Semicolon => s.push(';'),
                Tok::Comma => s.push_str(", "),
                Tok::LBracket => s.push('['),
                Tok::RBracket => s.push(']'),
                Tok::LParen => s.push('('),
                Tok::RParen => s.push(')'),
                Tok::LBrace => s.push('{'),
                Tok::RBrace => s.push('}'),
                Tok::BadStr | Tok::BadUrl | Tok::Cdo | Tok::Cdc => {}
            },
            CV::Func(name, args) => {
                s.push_str(name);
                s.push('(');
                s.push_str(cv_to_string(args).trim());
                s.push(')');
            }
            CV::Block(open, inner) => {
                let close = match open {
                    '[' => ']',
                    '(' => ')',
                    _ => '}',
                };
                s.push(*open);
                s.push_str(cv_to_string(inner).trim());
                s.push(close);
            }
        }
    }
    s.replace(" ,", ",").replace(",  ", ", ")
}

fn parse_complex_inner(toks: &[CV]) -> Option<Selector> {
    let mut compounds: Vec<Compound> = Vec::new();
    let mut combs: Vec<Combinator> = Vec::new();
    let mut cur = Compound::default();
    let mut cur_empty = true;
    let mut pending: Option<Combinator> = None;
    let mut pe = None;
    let mut spec = (0u32, 0u32, 0u32);
    let mut i = 0;
    let push_compound = |compounds: &mut Vec<Compound>, combs: &mut Vec<Combinator>, cur: &mut Compound, cur_empty: &mut bool, pending: &mut Option<Combinator>| -> bool {
        if *cur_empty {
            return false;
        }
        if !compounds.is_empty() {
            combs.push(pending.take().unwrap_or(Combinator::Descendant));
        }
        compounds.push(core::mem::take(cur));
        *cur_empty = true;
        true
    };
    while i < toks.len() {
        let t = &toks[i];
        if pe.is_some() && !matches!(t, CV::T(Tok::Ws)) {
            return None; // nothing may follow a pseudo-element
        }
        match t {
            CV::T(Tok::Ws) => {
                if !cur_empty {
                    push_compound(&mut compounds, &mut combs, &mut cur, &mut cur_empty, &mut pending);
                    if pending.is_none() {
                        pending = Some(Combinator::Descendant);
                    }
                }
            }
            CV::T(Tok::Delim(c)) if matches!(c, '>' | '+' | '~') => {
                if !cur_empty {
                    push_compound(&mut compounds, &mut combs, &mut cur, &mut cur_empty, &mut pending);
                }
                if compounds.is_empty() {
                    return None;
                }
                pending = Some(match c {
                    '>' => Combinator::Child,
                    '+' => Combinator::NextSibling,
                    _ => Combinator::SubsequentSibling,
                });
            }
            CV::T(Tok::Ident(name)) => {
                if !cur_empty {
                    return None;
                }
                cur.tag = Some(name.to_ascii_lowercase());
                spec.2 += 1;
                cur_empty = false;
            }
            CV::T(Tok::Delim('*')) => {
                if !cur_empty {
                    return None;
                }
                cur_empty = false;
            }
            CV::T(Tok::Hash(h, true)) => {
                cur.id = Some(h.clone());
                spec.0 += 1;
                cur_empty = false;
            }
            CV::T(Tok::Delim('.')) => {
                match toks.get(i + 1) {
                    Some(CV::T(Tok::Ident(c))) => cur.classes.push(c.clone()),
                    _ => return None,
                }
                i += 1;
                spec.1 += 1;
                cur_empty = false;
            }
            CV::Block('[', inner) => {
                cur.attrs.push(parse_attr_sel(inner)?);
                spec.1 += 1;
                cur_empty = false;
            }
            CV::T(Tok::Colon) => {
                // pseudo-class or (with second colon) pseudo-element
                let mut j = i + 1;
                let double = matches!(toks.get(j), Some(CV::T(Tok::Colon)));
                if double {
                    j += 1;
                }
                match toks.get(j) {
                    Some(CV::T(Tok::Ident(name))) => {
                        let n = name.to_ascii_lowercase();
                        match n.as_str() {
                            "before" => { pe = Some(PseudoElement::Before); spec.2 += 1; }
                            "after" => { pe = Some(PseudoElement::After); spec.2 += 1; }
                            _ if double => return None, // unsupported pseudo-element: drop rule
                            "first-line" | "first-letter" => return None,
                            _ => {
                                let p = match n.as_str() {
                                    "first-child" => Pseudo::FirstChild,
                                    "last-child" => Pseudo::LastChild,
                                    "only-child" => Pseudo::OnlyChild,
                                    "first-of-type" => Pseudo::FirstOfType,
                                    "last-of-type" => Pseudo::LastOfType,
                                    "only-of-type" => Pseudo::OnlyOfType,
                                    "link" | "any-link" => Pseudo::Link,
                                    "root" => Pseudo::Root,
                                    "empty" => Pseudo::Empty,
                                    "checked" => Pseudo::Checked,
                                    "disabled" => Pseudo::Disabled,
                                    "enabled" => Pseudo::Enabled,
                                    "hover" => Pseudo::Hover,
                                    "visited" | "active" | "focus" | "focus-within" | "focus-visible" | "target" | "indeterminate"
                                    | "placeholder-shown" | "default" | "required" | "optional" | "valid" | "invalid" | "read-only"
                                    | "read-write" | "defined" | "scope" | "autofill" | "fullscreen" | "modal" | "popover-open" | "open" | "closed" => Pseudo::Never,
                                    _ => return None,
                                };
                                spec.1 += 1;
                                cur.pseudos.push(p);
                            }
                        }
                        cur_empty = false;
                        i = j;
                    }
                    Some(CV::Func(name, args)) => {
                        if double {
                            return None;
                        }
                        let p = match name.as_str() {
                            "not" => {
                                let inner = parse_selector_list(args)?;
                                let s = inner.iter().map(|s| s.specificity).max().unwrap_or(0);
                                add_spec(&mut spec, s);
                                Pseudo::Not(Box::new(inner))
                            }
                            "is" | "matches" | "-webkit-any" | "where" => {
                                let inner = parse_forgiving(args);
                                if name != "where" {
                                    let s = inner.iter().map(|s| s.specificity).max().unwrap_or(0);
                                    add_spec(&mut spec, s);
                                }
                                Pseudo::Is(Box::new(inner))
                            }
                            "has" => Pseudo::Has,
                            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                                let (a, b) = parse_anb(args)?;
                                spec.1 += 1;
                                let from_end = name.contains("last");
                                if name.ends_with("of-type") { Pseudo::NthOfType(a, b, from_end) } else { Pseudo::NthChild(a, b, from_end) }
                            }
                            "lang" | "dir" => {
                                spec.1 += 1;
                                Pseudo::Never
                            }
                            _ => return None,
                        };
                        cur.pseudos.push(p);
                        cur_empty = false;
                        i = j;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
        i += 1;
    }
    if !cur_empty {
        push_compound(&mut compounds, &mut combs, &mut cur, &mut cur_empty, &mut pending);
    } else if pending.is_some() && pending != Some(Combinator::Descendant) {
        return None; // trailing combinator
    }
    if compounds.is_empty() {
        if pe.is_some() {
            compounds.push(Compound::default());
        } else {
            return None;
        }
    }
    // reverse into right-to-left order
    let mut parts = Vec::new();
    let n = compounds.len();
    for k in (0..n).rev() {
        let comb = if k > 0 { combs[k - 1] } else { Combinator::Descendant };
        parts.push((compounds[k].clone(), comb));
    }
    let specificity = (spec.0.min(255) << 16) | (spec.1.min(255) << 8) | spec.2.min(255);
    Some(Selector { parts, specificity, pseudo_element: pe, text: String::new() })
}

fn add_spec(spec: &mut (u32, u32, u32), s: u32) {
    spec.0 += s >> 16;
    spec.1 += (s >> 8) & 255;
    spec.2 += s & 255;
}

fn parse_attr_sel(inner: &[CV]) -> Option<AttrSel> {
    let t: Vec<&CV> = inner.iter().filter(|c| !matches!(c, CV::T(Tok::Ws))).collect();
    let name = match t.first()? {
        CV::T(Tok::Ident(n)) => n.to_ascii_lowercase(),
        _ => return None,
    };
    if t.len() == 1 {
        return Some(AttrSel { name, op: AttrOp::Exists, ci: false });
    }
    let (opc, vi) = match (t.get(1)?, t.get(2)) {
        (CV::T(Tok::Delim('=')), _) => ('=', 2),
        (CV::T(Tok::Delim(c)), Some(CV::T(Tok::Delim('=')))) => (*c, 3),
        _ => return None,
    };
    let val = match t.get(vi)? {
        CV::T(Tok::Ident(v)) | CV::T(Tok::Str(v)) => v.clone(),
        CV::T(Tok::Number(n)) => alloc::format!("{}", n),
        _ => return None,
    };
    let ci = matches!(t.get(vi + 1), Some(CV::T(Tok::Ident(f))) if f.eq_ignore_ascii_case("i"));
    let op = match opc {
        '=' => AttrOp::Eq(val),
        '~' => AttrOp::Includes(val),
        '|' => AttrOp::DashMatch(val),
        '^' => AttrOp::Prefix(val),
        '$' => AttrOp::Suffix(val),
        '*' => AttrOp::Substring(val),
        _ => return None,
    };
    Some(AttrSel { name, op, ci })
}

/// An+B microsyntax (CSS Syntax §6).
fn parse_anb(args: &[CV]) -> Option<(i32, i32)> {
    let mut s = String::new();
    for a in args {
        match a {
            CV::T(Tok::Ws) => {}
            CV::T(Tok::Ident(i)) => s.push_str(&i.to_ascii_lowercase()),
            CV::T(Tok::Number(n)) => {
                if *n >= 0.0 && !s.is_empty() && !s.ends_with('-') && !s.ends_with('+') {
                    s.push('+');
                }
                s.push_str(&alloc::format!("{}", *n as i32));
            }
            CV::T(Tok::Dimension(n, u)) => {
                s.push_str(&alloc::format!("{}", *n as i32));
                s.push_str(u);
            }
            CV::T(Tok::Delim(c)) => s.push(*c),
            _ => return None, // e.g. "of S" syntax – unsupported
        }
    }
    match s.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Some(np) = s.find('n') {
        let a_s = &s[..np];
        let a = match a_s {
            "" | "+" => 1,
            "-" => -1,
            x => x.parse().ok()?,
        };
        let b_s = &s[np + 1..];
        let b = if b_s.is_empty() { 0 } else { b_s.trim_start_matches('+').parse().ok()? };
        Some((a, b))
    } else {
        Some((0, s.trim_start_matches('+').parse().ok()?))
    }
}

// ---------------------------------------------------------------- media queries

#[derive(Debug, Clone, PartialEq)]
pub struct MediaQuery {
    pub negated: bool,
    pub media_type_ok: bool,
    pub features: Vec<(String, Option<Vec<CV>>, Option<char>)>, // (name, value, range-op)
    pub invalid: bool,
}

pub type MediaQueryList = Vec<MediaQuery>;

pub fn parse_media_query_list(prelude: &[CV]) -> MediaQueryList {
    let mut out = Vec::new();
    for part in prelude.split(|c| matches!(c, CV::T(Tok::Comma))) {
        let mut q = MediaQuery { negated: false, media_type_ok: true, features: Vec::new(), invalid: false };
        let mut any = false;
        for c in part {
            match c {
                CV::T(Tok::Ws) => {}
                CV::T(Tok::Ident(i)) => {
                    let i = i.to_ascii_lowercase();
                    any = true;
                    match i.as_str() {
                        "not" => q.negated = true,
                        "only" | "and" => {}
                        "all" | "screen" => q.media_type_ok = true,
                        "or" => q.invalid = true,
                        _ => q.media_type_ok = false, // print, speech, tv, ...
                    }
                }
                CV::Block('(', inner) => {
                    any = true;
                    let t: Vec<&CV> = inner.iter().filter(|c| !matches!(c, CV::T(Tok::Ws))).collect();
                    match (t.first(), t.get(1)) {
                        (Some(CV::T(Tok::Ident(n))), None) => q.features.push((n.to_ascii_lowercase(), None, None)),
                        (Some(CV::T(Tok::Ident(n))), Some(CV::T(Tok::Colon))) => {
                            q.features.push((n.to_ascii_lowercase(), Some(t[2..].iter().map(|c| (*c).clone()).collect()), None))
                        }
                        (Some(CV::T(Tok::Ident(n))), Some(CV::T(Tok::Delim(op)))) if matches!(op, '<' | '>' | '=') => {
                            // "width >= 600px" (range syntax)
                            let mut k = 2;
                            let mut op2 = *op;
                            if matches!(t.get(2), Some(CV::T(Tok::Delim('=')))) {
                                k = 3;
                                op2 = if *op == '<' { 'l' } else if *op == '>' { 'g' } else { '=' };
                            }
                            q.features.push((n.to_ascii_lowercase(), Some(t[k..].iter().map(|c| (*c).clone()).collect()), Some(op2)));
                        }
                        _ => q.invalid = true,
                    }
                }
                _ => q.invalid = true,
            }
        }
        if any {
            out.push(q);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sheet() {
        let s = parse_stylesheet("@import url(a.css) screen; /* c */ h1, .x > a:not(.y)::before { color: red !important; margin:0 auto } @media (max-width: 600px) { p { color: blue } } @font-face{src:url(x)} div[data-x^=\"a\" i]{x:y}");
        assert_eq!(s.imports.len(), 1);
        assert_eq!(s.rules.len(), 3);
        assert_eq!(s.rules[0].selectors.len(), 2);
        assert!(s.rules[0].decls[0].important);
        assert_eq!(s.rules[0].selectors[1].pseudo_element, Some(PseudoElement::Before));
        assert_eq!(s.rules[0].selectors[1].specificity, (0 << 16) | (2 << 8) | 2);
        assert_eq!(s.rules[1].media.len(), 1);
        assert_eq!(parse_anb(&parse_component_values("2n+1")), Some((2, 1)));
        assert_eq!(parse_anb(&parse_component_values("-n + 3")), Some((-1, 3)));
    }
}
