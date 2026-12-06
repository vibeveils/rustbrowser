//! HTTP/1.1 message handling.
//!
//! * Request serialisation per RFC 9112 §3 (request-line, origin-form target,
//!   mandatory `Host` field) and RFC 9110 semantics.
//! * Response parsing per RFC 9112: status-line (§4), field lines (§5, with
//!   obs-fold replaced by SP as §5.2 allows), and message body length (§6.3):
//!   no body for HEAD/1xx/204/304, chunked transfer coding (§7.1, including
//!   chunk extensions and trailer section), Content-Length, or read-until-close.
//! * Media type parsing per RFC 9110 §8.3.1 (`type/subtype; param=value`
//!   with quoted-string values).
//! * `data:` URLs per RFC 2397.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::format;
use crate::url::{percent_decode, Url};

pub const USER_AGENT: &str = "Mozilla/5.0 (compatible; rwb/0.3; lightweight)";

pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

pub fn build_request(method: &str, url: &Url, body: &[u8], content_type: &str, cookie: Option<&str>) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(method);
    s.push(' ');
    s.push_str(&url.request_target());
    s.push_str(" HTTP/1.1\r\n");
    s.push_str("Host: ");
    s.push_str(&url.host_header());
    s.push_str("\r\n");
    s.push_str("User-Agent: ");
    s.push_str(USER_AGENT);
    s.push_str("\r\n");
    s.push_str("Accept: text/html,application/xhtml+xml,text/css;q=0.9,text/plain;q=0.8,image/*;q=0.7,*/*;q=0.5\r\n");
    s.push_str("Accept-Language: en\r\n");
    // We do not implement content codings; ask for identity (RFC 9110 §12.5.3).
    s.push_str("Accept-Encoding: identity\r\n");
    if let Some(c) = cookie {
        // RFC 6265 §5.4
        s.push_str("Cookie: ");
        s.push_str(c);
        s.push_str("\r\n");
    }
    // One request per connection keeps the relay trivial (RFC 9112 §9.6).
    s.push_str("Connection: close\r\n");
    if method != "GET" && method != "HEAD" {
        s.push_str(&format!("Content-Type: {}\r\nContent-Length: {}\r\n", content_type, body.len()));
    }
    s.push_str("\r\n");
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

/// A request with caller-supplied header fields (for script-initiated
/// fetches). Fields with invalid names or values are skipped; the caller is
/// responsible for removing forbidden request headers first.
pub fn build_request_ex(method: &str, url: &Url, body: &[u8], headers: &[(String, String)], cookie: Option<&str>) -> Vec<u8> {
    let valid_name = |k: &str| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    let valid_value = |v: &str| !v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0);
    let has = |n: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    let mut s = String::new();
    s.push_str(method);
    s.push(' ');
    s.push_str(&url.request_target());
    s.push_str(" HTTP/1.1\r\nHost: ");
    s.push_str(&url.host_header());
    s.push_str("\r\nUser-Agent: ");
    s.push_str(USER_AGENT);
    s.push_str("\r\n");
    if !has("accept") {
        s.push_str("Accept: */*\r\n");
    }
    if !has("accept-language") {
        s.push_str("Accept-Language: en\r\n");
    }
    s.push_str("Accept-Encoding: identity\r\n");
    for (k, v) in headers {
        if valid_name(k) && valid_value(v) && !k.eq_ignore_ascii_case("content-length") && !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("connection") && !k.eq_ignore_ascii_case("accept-encoding") && !k.eq_ignore_ascii_case("transfer-encoding") {
            s.push_str(k);
            s.push_str(": ");
            s.push_str(v.trim());
            s.push_str("\r\n");
        }
    }
    if let Some(c) = cookie {
        s.push_str("Cookie: ");
        s.push_str(c);
        s.push_str("\r\n");
    }
    s.push_str("Connection: close\r\n");
    if !body.is_empty() || !(method == "GET" || method == "HEAD" || method == "OPTIONS") {
        s.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    s.push_str("\r\n");
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

/// Find the end of the header section, tolerating bare LF line endings
/// (RFC 9112 §2.2 permits recipients to accept them).
fn split_head(raw: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\n' {
            if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                return Some((i, i + 2));
            }
            if i + 2 < raw.len() && raw[i + 1] == b'\r' && raw[i + 2] == b'\n' {
                return Some((i, i + 3));
            }
        }
        i += 1;
    }
    None
}

pub fn parse_response(raw: &[u8], request_method: &str) -> Result<Response, String> {
    let (head_end, body_start) = split_head(raw).ok_or("incomplete HTTP response header")?;
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines: Vec<String> = Vec::new();
    for l in head.split('\n') {
        let l = l.strip_suffix('\r').unwrap_or(l);
        // obs-fold (RFC 9112 §5.2): replace with SP, append to previous line.
        if (l.starts_with(' ') || l.starts_with('\t')) && lines.len() > 1 {
            let last = lines.last_mut().unwrap();
            last.push(' ');
            last.push_str(l.trim());
        } else {
            lines.push(l.to_string());
        }
    }
    let status_line = lines.first().ok_or("empty response")?;
    // status-line = HTTP-version SP status-code SP [ reason-phrase ]
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(format!("not an HTTP response: '{}'", status_line));
    }
    let code_s = parts.next().ok_or("missing status code")?;
    if code_s.len() != 3 || !code_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad status code '{}'", code_s));
    }
    let status: u16 = code_s.parse().unwrap();
    let reason = parts.next().unwrap_or("").to_string();

    let mut headers = Vec::new();
    for l in &lines[1..] {
        if l.is_empty() { continue; }
        let colon = match l.find(':') { Some(c) => c, None => continue };
        let name = &l[..colon];
        // field-name = token; whitespace before ':' is invalid (§5.1) – drop line.
        if name.is_empty() || !name.bytes().all(is_tchar) { continue; }
        let value = l[colon + 1..].trim_matches(|c| c == ' ' || c == '\t');
        headers.push((name.to_string(), value.to_string()));
    }
    let mut resp = Response { status, reason, headers, body: Vec::new() };
    let rest = &raw[body_start..];

    // §6.3 message body length
    if request_method == "HEAD" || (100..200).contains(&status) || status == 204 || status == 304 {
        return Ok(resp);
    }
    let te: Vec<String> = resp
        .headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("transfer-encoding"))
        .flat_map(|(_, v)| v.split(',').map(|s| s.trim().to_ascii_lowercase()).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    if !te.is_empty() {
        if te.last().map(|s| s.as_str()) == Some("chunked") {
            let (body, trailers) = decode_chunked(rest)?;
            resp.body = body;
            resp.headers.extend(trailers);
            if te.len() > 1 {
                return Err(format!("unsupported transfer coding(s): {:?}", &te[..te.len() - 1]));
            }
        } else {
            // final coding not chunked: read until close (§6.3 item 4).
            resp.body = rest.to_vec();
        }
        return Ok(resp);
    }
    let cls: Vec<&str> = resp
        .headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .flat_map(|(_, v)| v.split(','))
        .map(|s| s.trim())
        .collect();
    if !cls.is_empty() {
        if cls.iter().any(|c| *c != cls[0]) || !cls[0].bytes().all(|b| b.is_ascii_digit()) || cls[0].is_empty() {
            return Err("invalid Content-Length".into());
        }
        let n: usize = cls[0].parse().map_err(|_| String::from("Content-Length too large"))?;
        if rest.len() < n {
            return Err(format!("truncated body: got {} of {} bytes", rest.len(), n));
        }
        resp.body = rest[..n].to_vec();
    } else {
        resp.body = rest.to_vec();
    }
    Ok(resp)
}

/// RFC 9112 §7.1.3 decoding algorithm.
fn decode_chunked(mut data: &[u8]) -> Result<(Vec<u8>, Vec<(String, String)>), String> {
    let mut out = Vec::new();
    let read_line = |d: &[u8]| -> Option<(usize, usize)> {
        let p = d.iter().position(|&b| b == b'\n')?;
        let end = if p > 0 && d[p - 1] == b'\r' { p - 1 } else { p };
        Some((end, p + 1))
    };
    loop {
        let (end, next) = read_line(data).ok_or("truncated chunk size line")?;
        let line = core::str::from_utf8(&data[..end]).map_err(|_| String::from("bad chunk line"))?;
        let size_s = line.split(';').next().unwrap_or("").trim(); // ignore chunk-ext
        let size = usize::from_str_radix(size_s, 16).map_err(|_| format!("bad chunk size '{}'", size_s))?;
        data = &data[next..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            // Tolerate a truncated final chunk: keep what arrived.
            out.extend_from_slice(data);
            return Ok((out, Vec::new()));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") { data = &data[2..]; } else if data.starts_with(b"\n") { data = &data[1..]; }
    }
    // trailer section
    let mut trailers = Vec::new();
    while let Some((end, next)) = read_line(data) {
        if end == 0 { break; }
        let line = String::from_utf8_lossy(&data[..end]);
        if let Some(c) = line.find(':') {
            trailers.push((line[..c].trim().to_string(), line[c + 1..].trim().to_string()));
        }
        data = &data[next..];
    }
    Ok((out, trailers))
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaType {
    pub essence: String, // "type/subtype", lower-case
    pub params: Vec<(String, String)>,
}

impl MediaType {
    pub fn param(&self, n: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
    }
}

/// RFC 9110 §8.3.1: media-type = type "/" subtype parameters
pub fn parse_media_type(s: &str) -> Option<MediaType> {
    let mut it = s.splitn(2, ';');
    let essence = it.next()?.trim().to_ascii_lowercase();
    let slash = essence.find('/')?;
    if slash == 0 || slash + 1 == essence.len() || !essence.bytes().all(|b| b == b'/' || is_tchar(b)) {
        return None;
    }
    let mut params = Vec::new();
    let rest = it.next().unwrap_or("");
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] == b';' || b[i] == b' ' || b[i] == b'\t') { i += 1; }
        let ns = i;
        while i < b.len() && b[i] != b'=' && b[i] != b';' { i += 1; }
        let name = rest[ns..i].trim().to_ascii_lowercase();
        if i >= b.len() || b[i] == b';' { continue; }
        i += 1; // '='
        let mut value = String::new();
        if i < b.len() && b[i] == b'"' {
            // quoted-string with quoted-pair
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() { i += 1; }
                value.push(b[i] as char);
                i += 1;
            }
            i += 1;
            while i < b.len() && b[i] != b';' { i += 1; }
        } else {
            let vs = i;
            while i < b.len() && b[i] != b';' { i += 1; }
            value = rest[vs..i].trim().to_string();
        }
        if !name.is_empty() && name.bytes().all(is_tchar) && !params.iter().any(|(k, _): &(String, String)| *k == name) {
            params.push((name, value));
        }
    }
    Some(MediaType { essence, params })
}

/// RFC 2397: data:[<mediatype>][;base64],<data>
pub fn parse_data_url(url: &str) -> Result<(String, Vec<u8>), String> {
    let rest = url.get(5..).ok_or("bad data URL")?; // after "data:"
    let comma = rest.find(',').ok_or("data URL without ','")?;
    let mut meta = rest[..comma].trim().to_string();
    let payload = &rest[comma + 1..];
    let mut is_b64 = false;
    if meta.to_ascii_lowercase().ends_with(";base64") {
        is_b64 = true;
        let l = meta.len() - 7;
        meta.truncate(l);
    }
    if meta.is_empty() || meta.starts_with(';') {
        meta = format!("text/plain{}", if meta.is_empty() { ";charset=US-ASCII" } else { &meta });
    }
    let raw = percent_decode(payload);
    let data = if is_b64 { base64_decode(&raw)? } else { raw };
    Ok((String::from_utf8_lossy(&percent_decode(&meta)).into_owned(), data))
}

pub fn base64_decode(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for &c in input {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' => continue,
            _ => return Err("invalid base64".into()),
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/html; charset=\"utf-8\"\r\n\r\n4;ext=1\r\nWiki\r\n5\r\npedia\r\n0\r\nX-T: 1\r\n\r\n";
        let r = parse_response(raw, "GET").unwrap();
        assert_eq!(r.body, b"Wikipedia");
        assert_eq!(r.header("x-t"), Some("1"));
        let mt = parse_media_type(r.header("content-type").unwrap()).unwrap();
        assert_eq!(mt.essence, "text/html");
        assert_eq!(mt.param("charset"), Some("utf-8"));
    }
    #[test]
    fn content_length_and_fold() {
        let raw = b"HTTP/1.0 301 Moved\nLocation: /x\nX-Long: a\n  b\nContent-Length: 3\n\nabcdef";
        let r = parse_response(raw, "GET").unwrap();
        assert_eq!(r.status, 301);
        assert_eq!(r.body, b"abc");
        assert_eq!(r.header("X-Long"), Some("a b"));
    }
    #[test]
    fn data_url() {
        let (mt, d) = parse_data_url("data:text/html;base64,PGI+aGk8L2I+").unwrap();
        assert_eq!(mt, "text/html");
        assert_eq!(d, b"<b>hi</b>");
        let (mt, d) = parse_data_url("data:,A%20brief%20note").unwrap();
        assert_eq!(mt, "text/plain;charset=US-ASCII");
        assert_eq!(d, b"A brief note");
    }
}
