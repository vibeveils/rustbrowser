//! HTML tokenizer following the WHATWG HTML "Tokenization" state machine
//! (§13.2.5): data / RCDATA / RAWTEXT / script data / PLAINTEXT states, tag
//! and attribute states, comments, DOCTYPE, and character references
//! (named — full table — and numeric with the windows-1252 remap).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::entities::ENTITIES;
use crate::encoding::win1252_char;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Doctype { name: String },
    StartTag { name: String, attrs: Vec<(String, String)>, self_closing: bool },
    EndTag { name: String },
    Text(String),
    Comment(String),
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Data,
    RcData,
    RawText,
    ScriptData,
    PlainText,
}

pub struct Tokenizer {
    input: Vec<char>,
    pos: usize,
    pub state: State,
    /// Tag name that ends the current RCDATA/RAWTEXT section.
    last_start_tag: String,
    pending: Vec<Token>,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')
}

pub fn lookup_entity(name: &str) -> Option<&'static str> {
    ENTITIES.binary_search_by(|(k, _)| (*k).cmp(name)).ok().map(|i| ENTITIES[i].1)
}

impl Tokenizer {
    pub fn new(src: &str) -> Tokenizer {
        // Input stream preprocessing: normalise newlines, replace NUL.
        let mut input = Vec::with_capacity(src.len());
        let mut it = src.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '\r' => {
                    if it.peek() == Some(&'\n') {
                        it.next();
                    }
                    input.push('\n');
                }
                '\0' => input.push('\u{FFFD}'),
                c => input.push(c),
            }
        }
        Tokenizer { input, pos: 0, state: State::Data, last_start_tag: String::new(), pending: Vec::new() }
    }

    fn peek(&self) -> Option<char> {
        self.input.get(self.pos).copied()
    }
    fn peek_at(&self, o: usize) -> Option<char> {
        self.input.get(self.pos + o).copied()
    }
    fn starts_with_ci(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(i, c)| self.peek_at(i).map(|x| x.to_ascii_lowercase() == c).unwrap_or(false))
    }

    pub fn set_state(&mut self, s: State, tag: &str) {
        self.state = s;
        self.last_start_tag = tag.to_string();
    }

    pub fn next_token(&mut self) -> Token {
        if let Some(t) = self.pending.pop() {
            return t;
        }
        match self.state {
            State::Data => self.data(),
            State::RcData => self.raw(true),
            State::RawText | State::ScriptData => self.raw(false),
            State::PlainText => {
                if self.pos >= self.input.len() {
                    return Token::Eof;
                }
                let s: String = self.input[self.pos..].iter().collect();
                self.pos = self.input.len();
                Token::Text(s)
            }
        }
    }

    /// RCDATA / RAWTEXT / script data: text until an "appropriate end tag".
    fn raw(&mut self, refs: bool) -> Token {
        if self.pos >= self.input.len() {
            return Token::Eof;
        }
        let mut text = String::new();
        while let Some(c) = self.peek() {
            if c == '<' && self.peek_at(1) == Some('/') {
                let save = self.pos;
                self.pos += 2;
                let name_len = self.last_start_tag.chars().count();
                if self.starts_with_ci(&self.last_start_tag.clone()) {
                    let after = self.peek_at(name_len);
                    if after.map(|a| is_ws(a) || a == '/' || a == '>').unwrap_or(true) {
                        if !text.is_empty() {
                            self.pos = save;
                            return Token::Text(text);
                        }
                        self.state = State::Data;
                        self.pos = save + 1; // at '/'
                        return self.end_tag_open();
                    }
                }
                self.pos = save;
            }
            if refs && c == '&' {
                self.pos += 1;
                text.push_str(&self.char_ref(None));
                continue;
            }
            text.push(c);
            self.pos += 1;
        }
        Token::Text(text)
    }

    fn data(&mut self) -> Token {
        if self.pos >= self.input.len() {
            return Token::Eof;
        }
        let mut text = String::new();
        while let Some(c) = self.peek() {
            match c {
                '&' => {
                    self.pos += 1;
                    let r = self.char_ref(None);
                    text.push_str(&r);
                }
                '<' => {
                    let next = self.peek_at(1);
                    let is_markup = match next {
                        Some(n) => n.is_ascii_alphabetic() || n == '/' || n == '!' || n == '?',
                        None => false,
                    };
                    if !is_markup {
                        text.push('<');
                        self.pos += 1;
                        continue;
                    }
                    if !text.is_empty() {
                        return Token::Text(text);
                    }
                    self.pos += 1;
                    return self.tag_open();
                }
                _ => {
                    text.push(c);
                    self.pos += 1;
                }
            }
        }
        Token::Text(text)
    }

    // §13.2.5.6 tag open state (we are just past '<')
    fn tag_open(&mut self) -> Token {
        match self.peek() {
            Some('!') => {
                self.pos += 1;
                self.markup_declaration()
            }
            Some('/') => self.end_tag_open(),
            Some('?') => self.bogus_comment(),
            _ => self.tag(false),
        }
    }

    fn end_tag_open(&mut self) -> Token {
        self.pos += 1; // '/'
        match self.peek() {
            Some(c) if c.is_ascii_alphabetic() => self.tag(true),
            Some('>') => {
                self.pos += 1;
                self.next_token()
            }
            None => Token::Text("</".into()),
            _ => self.bogus_comment(),
        }
    }

    fn bogus_comment(&mut self) -> Token {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == '>' {
                break;
            }
            s.push(c);
        }
        Token::Comment(s)
    }

    fn markup_declaration(&mut self) -> Token {
        if self.peek() == Some('-') && self.peek_at(1) == Some('-') {
            self.pos += 2;
            return self.comment();
        }
        if self.starts_with_ci("doctype") {
            self.pos += 7;
            return self.doctype();
        }
        if self.starts_with_ci("[cdata[") {
            // Only valid in foreign content; we treat it as text, like SVG/MathML would.
            self.pos += 7;
            let mut s = String::new();
            while self.pos < self.input.len() {
                if self.peek() == Some(']') && self.peek_at(1) == Some(']') && self.peek_at(2) == Some('>') {
                    self.pos += 3;
                    break;
                }
                s.push(self.input[self.pos]);
                self.pos += 1;
            }
            return Token::Text(s);
        }
        self.bogus_comment()
    }

    // §13.2.5.43 comment start ... comment end states, condensed.
    fn comment(&mut self) -> Token {
        // "<!-->" and "<!--->" are (erroneous) empty comments.
        if self.peek() == Some('>') {
            self.pos += 1;
            return Token::Comment(String::new());
        }
        if self.peek() == Some('-') && self.peek_at(1) == Some('>') {
            self.pos += 2;
            return Token::Comment(String::new());
        }
        let mut s = String::new();
        while self.pos < self.input.len() {
            if self.peek() == Some('-') && self.peek_at(1) == Some('-') {
                if self.peek_at(2) == Some('>') {
                    self.pos += 3;
                    return Token::Comment(s);
                }
                if self.peek_at(2) == Some('!') && self.peek_at(3) == Some('>') {
                    self.pos += 4;
                    return Token::Comment(s);
                }
            }
            s.push(self.input[self.pos]);
            self.pos += 1;
        }
        Token::Comment(s)
    }

    fn doctype(&mut self) -> Token {
        while self.peek().map(is_ws).unwrap_or(false) {
            self.pos += 1;
        }
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if is_ws(c) || c == '>' {
                break;
            }
            name.push(c.to_ascii_lowercase());
            self.pos += 1;
        }
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == '>' {
                break;
            }
        }
        Token::Doctype { name }
    }

    /// Tag name, attribute name/value states (§13.2.5.8 – §13.2.5.40).
    fn tag(&mut self, end: bool) -> Token {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if is_ws(c) || c == '/' || c == '>' {
                break;
            }
            name.push(c.to_ascii_lowercase());
            self.pos += 1;
        }
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            // before attribute name
            while self.peek().map(is_ws).unwrap_or(false) {
                self.pos += 1;
            }
            match self.peek() {
                None => return Token::Eof, // EOF in tag: tag is dropped
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('/') => {
                    self.pos += 1;
                    if self.peek() == Some('>') {
                        self.pos += 1;
                        self_closing = true;
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            // attribute name ('=' as first char is allowed as part of name)
            let mut an = String::new();
            if self.peek() == Some('=') {
                an.push('=');
                self.pos += 1;
            }
            while let Some(c) = self.peek() {
                if is_ws(c) || c == '/' || c == '>' || c == '=' {
                    break;
                }
                an.push(c.to_ascii_lowercase());
                self.pos += 1;
            }
            // after attribute name
            while self.peek().map(is_ws).unwrap_or(false) {
                self.pos += 1;
            }
            let mut val = String::new();
            if self.peek() == Some('=') {
                self.pos += 1;
                while self.peek().map(is_ws).unwrap_or(false) {
                    self.pos += 1;
                }
                match self.peek() {
                    Some(q @ '"') | Some(q @ '\'') => {
                        self.pos += 1;
                        while let Some(c) = self.peek() {
                            self.pos += 1;
                            if c == q {
                                break;
                            }
                            if c == '&' {
                                val.push_str(&self.char_ref(Some(q)));
                            } else {
                                val.push(c);
                            }
                        }
                    }
                    _ => {
                        while let Some(c) = self.peek() {
                            if is_ws(c) || c == '>' {
                                break;
                            }
                            self.pos += 1;
                            if c == '&' {
                                val.push_str(&self.char_ref(Some('>')));
                            } else {
                                val.push(c);
                            }
                        }
                    }
                }
            }
            // Duplicate attributes: first one wins.
            if !attrs.iter().any(|(k, _)| *k == an) {
                attrs.push((an, val));
            }
        }
        if end {
            Token::EndTag { name }
        } else {
            Token::StartTag { name, attrs, self_closing }
        }
    }

    /// Character reference state (§13.2.5.72). `self.pos` is just past '&'.
    /// `in_attr` is Some(..) when consuming inside an attribute value.
    fn char_ref(&mut self, in_attr: Option<char>) -> String {
        match self.peek() {
            Some('#') => {
                let save = self.pos;
                self.pos += 1;
                let hex = matches!(self.peek(), Some('x') | Some('X'));
                if hex {
                    self.pos += 1;
                }
                let mut v: u32 = 0;
                let mut digits = 0;
                while let Some(c) = self.peek() {
                    let d = if hex { c.to_digit(16) } else { c.to_digit(10) };
                    match d {
                        Some(d) => {
                            v = v.saturating_mul(if hex { 16 } else { 10 }).saturating_add(d);
                            digits += 1;
                            self.pos += 1;
                        }
                        None => break,
                    }
                }
                if digits == 0 {
                    self.pos = save;
                    return "&".to_string();
                }
                if self.peek() == Some(';') {
                    self.pos += 1;
                }
                // numeric character reference end state (§13.2.5.80)
                let ch = if v == 0 || v > 0x10FFFF || (0xD800..=0xDFFF).contains(&v) {
                    '\u{FFFD}'
                } else if (0x80..=0x9F).contains(&v) {
                    win1252_char(v as u8)
                } else {
                    char::from_u32(v).unwrap_or('\u{FFFD}')
                };
                ch.to_string()
            }
            Some(c) if c.is_ascii_alphanumeric() => {
                // Longest match against the named reference table.
                let mut cand = String::new();
                let mut i = 0;
                while let Some(c) = self.peek_at(i) {
                    if c.is_ascii_alphanumeric() && cand.len() < 40 {
                        cand.push(c);
                        i += 1;
                    } else {
                        break;
                    }
                }
                if self.peek_at(i) == Some(';') {
                    cand.push(';');
                }
                let mut len = cand.len();
                while len > 0 {
                    if let Some(v) = lookup_entity(&cand[..len]) {
                        let ends_semi = cand[..len].ends_with(';');
                        let next = self.peek_at(len);
                        if in_attr.is_some() && !ends_semi && next.map(|n| n == '=' || n.is_ascii_alphanumeric()).unwrap_or(false) {
                            // historical reasons: not a reference inside attributes
                            return "&".to_string();
                        }
                        self.pos += len;
                        return v.to_string();
                    }
                    len -= 1;
                }
                "&".to_string()
            }
            _ => "&".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn basics() {
        let mut t = Tokenizer::new("<a HREF='x?a=1&amp;b=2&copy=3'>Fish &amp chips &#x41;&#150;&notit;</a><!-- c -->");
        assert_eq!(t.next_token(), Token::StartTag { name: "a".into(), attrs: alloc::vec![("href".into(), "x?a=1&b=2&copy=3".into())], self_closing: false });
        assert_eq!(t.next_token(), Token::Text("Fish & chips A\u{2013}\u{AC}it;".into()));
        assert_eq!(t.next_token(), Token::EndTag { name: "a".into() });
        assert_eq!(t.next_token(), Token::Comment(" c ".into()));
        assert_eq!(t.next_token(), Token::Eof);
    }
}
