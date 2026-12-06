//! Network requests made by page scripts (fetch / XMLHttpRequest).
//!
//! Enforced here, in the browser, never in the page's JS realm:
//!  * only http(s) and data: URLs; no file:, about: or other schemes
//!  * mixed content: an https page may not request http URLs
//!  * same-origin policy with CORS (Fetch Standard §3.2): preflight for
//!    non-simple requests, Access-Control-Allow-* checks on the response,
//!    only safelisted / exposed response headers reach the page
//!  * credentials modes: cookies only for same-origin requests unless the
//!    page asks for `include` and the server allows credentials
//!  * forbidden request headers are dropped; Set-Cookie never reaches scripts

use engine::cookies::Jar;
use engine::http;
use engine::url::Url;
use std::sync::Mutex;

use crate::fetch::net;

pub struct Request {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub mode: String,
    pub credentials: String,
    pub redirect: String,
}

#[derive(Default)]
pub struct Reply {
    pub ok: bool,
    pub error: String,
    pub status: u16,
    pub status_text: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub rtype: &'static str,
    pub redirected: bool,
}

fn fail(e: impl Into<String>) -> Reply {
    Reply { ok: false, error: e.into(), ..Default::default() }
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Serialised origin ("https://host:port" with default ports omitted) or "null".
pub fn origin_of(u: &Url) -> String {
    match u.scheme.as_str() {
        "http" | "https" => {
            let d = if u.scheme == "https" { 443 } else { 80 };
            let p = u.port_or_default();
            if p == d { format!("{}://{}", u.scheme, u.host()) } else { format!("{}://{}:{}", u.scheme, u.host(), p) }
        }
        _ => "null".into(),
    }
}

pub fn same_origin(a: &Url, b: &Url) -> bool {
    let o = origin_of(a);
    o != "null" && o == origin_of(b)
}

const FORBIDDEN: &[&str] = &[
    "accept-charset", "accept-encoding", "access-control-request-headers", "access-control-request-method", "connection", "content-length",
    "cookie", "cookie2", "date", "dnt", "expect", "host", "keep-alive", "origin", "referer", "set-cookie", "te", "trailer", "transfer-encoding", "upgrade", "via",
];

pub fn forbidden_header(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    FORBIDDEN.contains(&k.as_str()) || k.starts_with("proxy-") || k.starts_with("sec-")
}

/// CORS-safelisted request header (Fetch §2.2.2, simplified).
fn safelisted_request(k: &str, v: &str) -> bool {
    match k.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => v.len() <= 128 && !v.bytes().any(|b| b"\"():<>?@[\\]{}".contains(&b) || b < 0x20 && b != b'\t'),
        "content-type" => {
            let e = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            v.len() <= 128 && matches!(e.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
        }
        _ => false,
    }
}

const SAFELISTED_RESPONSE: &[&str] = &["cache-control", "content-language", "content-length", "content-type", "expires", "last-modified", "pragma"];

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn list_contains(list: Option<&str>, item: &str, allow_star: bool) -> bool {
    match list {
        Some(l) => l.split(',').map(|x| x.trim()).any(|x| x.eq_ignore_ascii_case(item) || (allow_star && x == "*")),
        None => false,
    }
}

/// The CORS check (Fetch §4.9) of a response to a request from `origin`.
fn cors_ok(h: &[(String, String)], origin: &str, credentials: bool) -> Result<(), String> {
    let acao = header(h, "access-control-allow-origin").map(|s| s.trim()).unwrap_or("");
    if acao.is_empty() {
        return Err("No 'Access-Control-Allow-Origin' header is present on the requested resource".into());
    }
    if acao == "*" {
        if credentials {
            return Err("The value of 'Access-Control-Allow-Origin' must not be '*' when credentials are included".into());
        }
        return Ok(());
    }
    if acao != origin {
        return Err(format!("'Access-Control-Allow-Origin' has value '{}' that is not equal to the supplied origin", acao));
    }
    if credentials && header(h, "access-control-allow-credentials").map(|v| v.trim()) != Some("true") {
        return Err("'Access-Control-Allow-Credentials' must be 'true' when credentials are included".into());
    }
    Ok(())
}

struct Raw {
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn send(u: &Url, method: &str, headers: &[(String, String)], body: &[u8], cookies: bool, jar: &Mutex<Jar>) -> Result<Raw, String> {
    let cookie = if cookies { jar.lock().unwrap().header_for(u, now()) } else { None };
    let req = http::build_request_ex(method, u, body, headers, cookie.as_deref());
    let raw = net::relay(u.host().trim_matches(|c| c == '[' || c == ']'), u.port_or_default(), u.scheme == "https", &req)?;
    let r = http::parse_response(&raw, method)?;
    if cookies {
        let mut j = jar.lock().unwrap();
        for (k, v) in &r.headers {
            if k.eq_ignore_ascii_case("set-cookie") {
                j.set(v, u, now());
            }
        }
    }
    Ok(Raw { status: r.status, reason: r.reason, headers: r.headers, body: r.body })
}

/// Perform a script-initiated request on behalf of the document at `doc`.
pub fn fetch(doc: &Url, req: Request, jar: &Mutex<Jar>) -> Reply {
    let mut url = match doc.join(&req.url) {
        Ok(u) => u,
        Err(e) => return fail(e),
    };
    url.fragment = None;
    let method = req.method.to_ascii_uppercase();
    if matches!(method.as_str(), "CONNECT" | "TRACE" | "TRACK") || method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return fail(format!("'{}' HTTP method is unsupported", method));
    }
    if url.scheme == "data" {
        return match http::parse_data_url(&url.serialize()) {
            Ok((ct, data)) => Reply { ok: true, status: 200, status_text: "OK".into(), url: url.serialize(), headers: vec![("content-type".into(), ct)], body: data, rtype: "basic", ..Default::default() },
            Err(e) => fail(e),
        };
    }
    if url.scheme != "http" && url.scheme != "https" {
        return fail(format!("URL scheme \"{}\" is not supported for script requests", url.scheme));
    }
    let origin = origin_of(doc);
    let mut headers: Vec<(String, String)> = req.headers.into_iter().filter(|(k, v)| !forbidden_header(k) && !v.contains(['\r', '\n', '\0'])).collect();
    let mut body = req.body;
    let mut method = method;
    let credentials_include = req.credentials == "include";
    let mut tainted = false; // went cross-origin at some point
    let mut redirected = false;
    for _hop in 0..20 {
        if doc.scheme == "https" && url.scheme == "http" {
            return fail(format!("Mixed Content: the page at '{}' was loaded over HTTPS, but requested an insecure resource '{}'. This request has been blocked.", doc.serialize(), url.serialize()));
        }
        let same = same_origin(doc, &url) && !tainted;
        if !same {
            tainted = true;
        }
        if !same && req.mode == "same-origin" {
            return fail("Request mode is \"same-origin\" but the URL's origin is not the same as the request origin");
        }
        let mut send_headers = headers.clone();
        // Referer: strict-origin-when-cross-origin
        if doc.scheme == "http" || doc.scheme == "https" {
            let mut r = doc.clone();
            r.fragment = None;
            send_headers.push(("Referer".into(), if same { r.serialize() } else { format!("{}/", origin) }));
        }
        let cookies = if same { req.credentials != "omit" } else { credentials_include };
        if !same && req.mode == "no-cors" {
            if !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
                return fail("'no-cors' mode only allows GET, HEAD and POST");
            }
            send_headers.retain(|(k, v)| safelisted_request(k, v) || k == "Referer");
            // performed, but the page only gets an opaque response
            let _ = send(&url, &method, &send_headers, &body, cookies, jar);
            return Reply { ok: true, status: 0, url: String::new(), rtype: "opaque", ..Default::default() };
        }
        if !same {
            send_headers.push(("Origin".into(), origin.clone()));
            let simple = matches!(method.as_str(), "GET" | "HEAD" | "POST") && headers.iter().all(|(k, v)| safelisted_request(k, v));
            if !simple {
                // CORS preflight (Fetch §4.8)
                let mut names: Vec<String> = headers.iter().filter(|(k, v)| !safelisted_request(k, v)).map(|(k, _)| k.to_ascii_lowercase()).collect();
                names.sort();
                names.dedup();
                let mut pre = vec![("Origin".to_string(), origin.clone()), ("Access-Control-Request-Method".to_string(), method.clone())];
                if !names.is_empty() {
                    pre.push(("Access-Control-Request-Headers".into(), names.join(",")));
                }
                let r = match send(&url, "OPTIONS", &pre, &[], false, jar) {
                    Ok(r) => r,
                    Err(e) => return fail(e),
                };
                if !(200..300).contains(&r.status) {
                    return fail(format!("CORS preflight did not succeed (HTTP {})", r.status));
                }
                if let Err(e) = cors_ok(&r.headers, &origin, credentials_include) {
                    return fail(format!("CORS preflight: {}", e));
                }
                let allow_m = header(&r.headers, "access-control-allow-methods");
                if !matches!(method.as_str(), "GET" | "HEAD" | "POST") && !list_contains(allow_m, &method, !credentials_include) {
                    return fail(format!("Method {} is not allowed by Access-Control-Allow-Methods in preflight response", method));
                }
                let allow_h = header(&r.headers, "access-control-allow-headers");
                for n in &names {
                    if !list_contains(allow_h, n, !credentials_include) {
                        return fail(format!("Request header field {} is not allowed by Access-Control-Allow-Headers in preflight response", n));
                    }
                }
            }
        }
        let r = match send(&url, &method, &send_headers, &body, cookies, jar) {
            Ok(r) => r,
            Err(e) => return fail(e),
        };
        if matches!(r.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = header(&r.headers, "location") {
                match req.redirect.as_str() {
                    "error" => return fail("redirect mode is set to error"),
                    "manual" => return Reply { ok: true, status: 0, rtype: "opaqueredirect", url: url.serialize(), ..Default::default() },
                    _ => {}
                }
                if !same {
                    if let Err(e) = cors_ok(&r.headers, &origin, credentials_include) {
                        return fail(format!("CORS: {}", e));
                    }
                }
                let next = match url.join(loc) {
                    Ok(u) => u,
                    Err(e) => return fail(e),
                };
                if next.scheme != "http" && next.scheme != "https" {
                    return fail("redirect to a non-HTTP(S) URL");
                }
                if r.status == 303 && method != "HEAD" || ((r.status == 301 || r.status == 302) && method == "POST") {
                    method = "GET".into();
                    body.clear();
                    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                }
                url = next;
                redirected = true;
                continue;
            }
        }
        let mut out_headers: Vec<(String, String)> = r.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2")).map(|(k, v)| (k.to_ascii_lowercase(), v.clone())).collect();
        let mut rtype = "basic";
        if !same {
            if let Err(e) = cors_ok(&r.headers, &origin, credentials_include) {
                return fail(format!("CORS: {}", e));
            }
            let expose = header(&r.headers, "access-control-expose-headers").unwrap_or("").to_ascii_lowercase();
            let star = !credentials_include && expose.split(',').any(|x| x.trim() == "*");
            out_headers.retain(|(k, _)| SAFELISTED_RESPONSE.contains(&k.as_str()) || star || expose.split(',').any(|x| x.trim() == k));
            rtype = "cors";
        }
        return Reply { ok: true, error: String::new(), status: r.status, status_text: r.reason, url: url.serialize(), headers: out_headers, body: r.body, rtype, redirected };
    }
    fail("too many redirects")
}

/// Whether a page at `doc` may navigate the tab to `target` (script or link initiated).
pub fn may_navigate(doc: &Url, target: &Url) -> Result<(), String> {
    match target.scheme.as_str() {
        "http" | "https" => Ok(()),
        "file" if doc.scheme == "file" => Ok(()),
        "about" if target.path == "blank" => Ok(()),
        s => Err(format!("Not allowed to navigate the top frame to a \"{}:\" URL from a web page", s)),
    }
}

pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

pub fn unbase64(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        buf = buf << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}
