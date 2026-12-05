//! URI parsing and reference resolution per RFC 3986.
//!
//! * Generic syntax parsing (§3) into scheme / authority / path / query / fragment.
//! * Reference resolution (§5.2.2) including `merge` (§5.2.3) and
//!   `remove_dot_segments` (§5.2.4).
//! * Syntax-based normalisation (§6.2.2): lower-case scheme and host, default
//!   port elision, percent-encoding of characters that may not appear raw.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::format;

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub scheme: String,
    /// `Some` when the URI has an authority component (`//...`).
    pub authority: Option<Authority>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Authority {
    pub userinfo: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

/// A parsed URI-reference: the scheme may be absent (relative reference).
#[derive(Clone, Debug, PartialEq)]
struct Reference {
    scheme: Option<String>,
    authority: Option<Authority>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

pub fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn is_scheme_char(c: char, first: bool) -> bool {
    c.is_ascii_alphabetic() || (!first && (c.is_ascii_digit() || c == '+' || c == '-' || c == '.'))
}

/// Characters that are allowed to appear unencoded in path/query/fragment
/// (unreserved / sub-delims / ":" / "@" / "/" / "?" plus an existing "%").
fn allowed_raw(b: u8) -> bool {
    matches!(b,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' |
        b'-' | b'.' | b'_' | b'~' |
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' |
        b':' | b'@' | b'/' | b'?' | b'%' | b'[' | b']' | b'|')
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Percent-encode any byte that may not appear raw (spaces, non-ASCII, quotes…).
fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            // Keep valid pct-encoded triplets; encode a stray '%'.
            if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit()
            {
                out.push('%');
            } else {
                out.push_str("%25");
            }
        } else if allowed_raw(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
        i += 1;
    }
    out
}

pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hexval(b[i + 1]), hexval(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn hexval(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// application/x-www-form-urlencoded byte serializer (HTML / WHATWG URL §5.2).
pub fn form_urlencode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        match b {
            b' ' => out.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => out.push(b as char),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 15) as usize] as char);
            }
        }
    }
    out
}

fn parse_authority(a: &str) -> Result<Authority, String> {
    let (userinfo, hostport) = match a.rfind('@') {
        Some(i) => (Some(a[..i].to_string()), &a[i + 1..]),
        None => (None, a),
    };
    let (host, port_str) = if hostport.starts_with('[') {
        // IP-literal (RFC 3986 §3.2.2)
        let end = hostport.find(']').ok_or("unterminated IP-literal")?;
        let rest = &hostport[end + 1..];
        let port = if let Some(p) = rest.strip_prefix(':') { Some(p) } else if rest.is_empty() { None } else { return Err("junk after IP-literal".into()) };
        (hostport[..=end].to_string(), port)
    } else {
        match hostport.rfind(':') {
            Some(i) => (hostport[..i].to_string(), Some(&hostport[i + 1..])),
            None => (hostport.to_string(), None),
        }
    };
    let port = match port_str {
        None | Some("") => None,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) { return Err(format!("invalid port '{}'", p)); }
            Some(p.parse::<u16>().map_err(|_| String::from("port out of range"))?)
        }
    };
    for c in host.chars() {
        if c.is_whitespace() || c == '/' || c == '\\' || c == '?' || c == '#' {
            return Err(format!("invalid host '{}'", host));
        }
    }
    Ok(Authority { userinfo, host: host.to_ascii_lowercase(), port })
}

fn parse_reference(input: &str) -> Result<Reference, String> {
    // Be lenient like real browsers: strip surrounding whitespace / C0 controls
    // and remove embedded tab and newline characters.
    let cleaned: String = input
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|&c| c != '\t' && c != '\n' && c != '\r')
        .collect();
    let mut rest: &str = &cleaned;

    // scheme
    let mut scheme = None;
    if let Some(colon) = rest.find(':') {
        let cand = &rest[..colon];
        if !cand.is_empty() && cand.chars().enumerate().all(|(i, c)| is_scheme_char(c, i == 0)) {
            scheme = Some(cand.to_ascii_lowercase());
            rest = &rest[colon + 1..];
        }
    }
    let special = matches!(scheme.as_deref(), Some("http") | Some("https") | None);
    // fragment
    let mut fragment = None;
    let owned;
    if let Some(i) = rest.find('#') {
        fragment = Some(encode_component(&rest[i + 1..]));
        owned = rest[..i].to_string();
    } else {
        owned = rest.to_string();
    }
    let mut rest: String = owned;
    if special {
        // WHATWG leniency: treat '\' as '/' in hierarchical http(s) URLs.
        let q = rest.find('?').unwrap_or(rest.len());
        let (a, b) = rest.split_at(q);
        rest = format!("{}{}", a.replace('\\', "/"), b);
    }
    let mut query = None;
    if let Some(i) = rest.find('?') {
        query = Some(encode_component(&rest[i + 1..]));
        rest.truncate(i);
    }
    let mut authority = None;
    let path;
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find('/').unwrap_or(after.len());
        authority = Some(parse_authority(&after[..end])?);
        path = after[end..].to_string();
    } else {
        path = rest;
    }
    Ok(Reference { scheme, authority, path: encode_component(&path), query, fragment })
}

/// RFC 3986 §5.2.4
pub fn remove_dot_segments(input: &str) -> String {
    let mut inp: String = input.to_string();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;
    let b = |s: &str, p: &str| s.starts_with(p);
    // Work on a slice cursor for efficiency.
    while i < inp.len() {
        let s = &inp[i..];
        if b(s, "../") { i += 3; }
        else if b(s, "./") { i += 2; }
        else if b(s, "/./") { i += 2; }
        else if s == "/." { inp.replace_range(i.., "/"); }
        else if b(s, "/../") { i += 3; out.pop(); }
        else if s == "/.." { inp.replace_range(i.., "/"); out.pop(); }
        else if s == "." || s == ".." { i = inp.len(); }
        else {
            // move first path segment (with its leading '/', if any) to output
            let start = if s.starts_with('/') { 1 } else { 0 };
            let end = s[start..].find('/').map(|e| e + start).unwrap_or(s.len());
            out.push(s[..end].to_string());
            i += end;
        }
    }
    out.concat()
}

impl Url {
    pub fn parse(s: &str) -> Result<Url, String> {
        let r = parse_reference(s)?;
        let scheme = r.scheme.ok_or_else(|| format!("relative URL without a base: '{}'", s))?;
        Ok(Url::finish(scheme, r.authority, r.path, r.query, r.fragment))
    }

    fn finish(scheme: String, mut authority: Option<Authority>, mut path: String, query: Option<String>, fragment: Option<String>) -> Url {
        if let Some(a) = authority.as_mut() {
            if a.port.is_some() && a.port == default_port(&scheme) {
                a.port = None;
            }
            if path.is_empty() && (scheme == "http" || scheme == "https") {
                path.push('/');
            }
        }
        Url { scheme, authority, path, query, fragment }
    }

    /// RFC 3986 §5.2.2 – transform a reference against this base URI.
    pub fn join(&self, reference: &str) -> Result<Url, String> {
        let r = parse_reference(reference)?;
        let (scheme, authority, path, query);
        if let Some(s) = r.scheme {
            scheme = s;
            authority = r.authority;
            path = remove_dot_segments(&r.path);
            query = r.query;
        } else {
            scheme = self.scheme.clone();
            if r.authority.is_some() {
                authority = r.authority;
                path = remove_dot_segments(&r.path);
                query = r.query;
            } else {
                authority = self.authority.clone();
                if r.path.is_empty() {
                    path = self.path.clone();
                    query = if r.query.is_some() { r.query } else { self.query.clone() };
                } else {
                    if r.path.starts_with('/') {
                        path = remove_dot_segments(&r.path);
                    } else {
                        path = remove_dot_segments(&self.merge(&r.path));
                    }
                    query = r.query;
                }
            }
        }
        Ok(Url::finish(scheme, authority, path, query, r.fragment))
    }

    /// RFC 3986 §5.2.3
    fn merge(&self, rel: &str) -> String {
        if self.authority.is_some() && self.path.is_empty() {
            format!("/{}", rel)
        } else {
            match self.path.rfind('/') {
                Some(i) => format!("{}{}", &self.path[..=i], rel),
                None => rel.to_string(),
            }
        }
    }

    pub fn host(&self) -> &str {
        self.authority.as_ref().map(|a| a.host.as_str()).unwrap_or("")
    }

    pub fn port_or_default(&self) -> u16 {
        self.authority.as_ref().and_then(|a| a.port).or_else(|| default_port(&self.scheme)).unwrap_or(0)
    }

    /// `Host` header value (RFC 9110 §7.2).
    pub fn host_header(&self) -> String {
        match &self.authority {
            Some(a) => match a.port {
                Some(p) => format!("{}:{}", a.host, p),
                None => a.host.clone(),
            },
            None => String::new(),
        }
    }

    /// origin-form request-target (RFC 9112 §3.2.1).
    pub fn request_target(&self) -> String {
        let mut s = if self.path.is_empty() { String::from("/") } else { self.path.clone() };
        if let Some(q) = &self.query {
            s.push('?');
            s.push_str(q);
        }
        s
    }

    pub fn without_fragment(&self) -> Url {
        let mut u = self.clone();
        u.fragment = None;
        u
    }

    pub fn serialize(&self) -> String {
        let mut s = String::new();
        s.push_str(&self.scheme);
        s.push(':');
        if let Some(a) = &self.authority {
            s.push_str("//");
            if let Some(u) = &a.userinfo {
                s.push_str(u);
                s.push('@');
            }
            s.push_str(&a.host);
            if let Some(p) = a.port {
                s.push(':');
                s.push_str(&p.to_string());
            }
        }
        s.push_str(&self.path);
        if let Some(q) = &self.query {
            s.push('?');
            s.push_str(q);
        }
        if let Some(f) = &self.fragment {
            s.push('#');
            s.push_str(f);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // RFC 3986 §5.4 reference resolution examples.
    #[test]
    fn rfc3986_examples() {
        let base = Url::parse("http://a/b/c/d;p?q").unwrap();
        let cases = [
            ("g:h", "g:h"), ("g", "http://a/b/c/g"), ("./g", "http://a/b/c/g"), ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"), ("//g", "http://g/"), ("?y", "http://a/b/c/d;p?y"), ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"), ("g#s", "http://a/b/c/g#s"), ("g?y#s", "http://a/b/c/g?y#s"),
            (";x", "http://a/b/c/;x"), ("g;x", "http://a/b/c/g;x"), ("g;x?y#s", "http://a/b/c/g;x?y#s"),
            ("", "http://a/b/c/d;p?q"), (".", "http://a/b/c/"), ("./", "http://a/b/c/"), ("..", "http://a/b/"),
            ("../", "http://a/b/"), ("../g", "http://a/b/g"), ("../..", "http://a/"), ("../../", "http://a/"),
            ("../../g", "http://a/g"), ("../../../g", "http://a/g"), ("../../../../g", "http://a/g"),
            ("/./g", "http://a/g"), ("/../g", "http://a/g"), ("g.", "http://a/b/c/g."), (".g", "http://a/b/c/.g"),
            ("g..", "http://a/b/c/g.."), ("..g", "http://a/b/c/..g"), ("./../g", "http://a/b/g"),
            ("./g/.", "http://a/b/c/g/"), ("g/./h", "http://a/b/c/g/h"), ("g/../h", "http://a/b/c/h"),
            ("g;x=1/./y", "http://a/b/c/g;x=1/y"), ("g;x=1/../y", "http://a/b/c/y"),
            ("g?y/./x", "http://a/b/c/g?y/./x"), ("g?y/../x", "http://a/b/c/g?y/../x"),
            ("g#s/./x", "http://a/b/c/g#s/./x"), ("g#s/../x", "http://a/b/c/g#s/../x"),
        ];
        for (r, want) in cases {
            assert_eq!(base.join(r).unwrap().serialize(), want, "ref {}", r);
        }
    }
    #[test]
    fn normalise() {
        let u = Url::parse("HTTP://Example.COM:80/a b?x=ü").unwrap();
        assert_eq!(u.serialize(), "http://example.com/a%20b?x=%C3%BC");
        assert_eq!(Url::parse("http://x.org").unwrap().request_target(), "/");
    }
}
