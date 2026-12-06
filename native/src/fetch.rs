//! Fetching for the native shell. The engine writes every HTTP/1.1 request
//! and parses every response (RFC 9112), keeps the RFC 6265 cookie jar, and
//! decodes data: URLs (RFC 2397); `net` only moves bytes over TCP or TLS.

use engine::cookies::Jar;
use engine::url::Url;
use std::sync::Mutex;

#[path = "../../relay/src/net.rs"]
pub(crate) mod net;

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub final_url: String,
    pub body: Vec<u8>,
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn file_type(path: &str) -> &'static str {
    let p = path.to_ascii_lowercase();
    let ext = p.rsplit('.').next().unwrap_or("");
    match ext {
        "html" | "htm" | "xhtml" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "txt" | "md" | "rs" | "toml" | "py" | "c" | "h" | "json" | "xml" | "csv" | "log" => "text/plain",
        "png" => "image/png",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "",
    }
}

/// Fetch a URL (following up to 20 redirects, RFC 9110 §15.4).
pub fn fetch(url: &str, method: &str, body: &[u8], ctype: &str, jar: &Mutex<Jar>) -> Result<Response, String> {
    let mut url = url.to_string();
    let mut method = method.to_string();
    let mut body = body.to_vec();
    let mut ctype = ctype.to_string();
    for _ in 0..20 {
        let u = Url::parse(&url)?;
        match u.scheme.as_str() {
            "data" => {
                let (ct, data) = engine::http::parse_data_url(&url)?;
                return Ok(Response { status: 200, content_type: ct, final_url: url, body: data });
            }
            "file" => {
                let path = String::from_utf8_lossy(&engine::url::percent_decode(&u.path)).into_owned();
                #[cfg(windows)]
                let path = path.trim_start_matches('/').replace('/', "\\");
                let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {}", path, e))?;
                if meta.is_dir() {
                    let mut items: Vec<String> = std::fs::read_dir(&path).map_err(|e| e.to_string())?.flatten().map(|e| {
                        let n = e.file_name().to_string_lossy().into_owned();
                        if e.path().is_dir() { format!("{}/", n) } else { n }
                    }).collect();
                    items.sort();
                    let base = if url.ends_with('/') { url.clone() } else { format!("{}/", url) };
                    let list: String = items.iter().map(|n| format!("<li><a href=\"{}{}\">{}</a></li>", base, engine::escape_html(n), engine::escape_html(n))).collect();
                    let html = format!("<!DOCTYPE html><title>{0}</title><h1>Index of {0}</h1><ul><li><a href=\"../\">../</a></li>{1}</ul>", engine::escape_html(&path), list);
                    return Ok(Response { status: 200, content_type: "text/html; charset=utf-8".into(), final_url: base, body: html.into_bytes() });
                }
                let data = std::fs::read(&path).map_err(|e| format!("{}: {}", path, e))?;
                return Ok(Response { status: 200, content_type: file_type(&path).into(), final_url: url, body: data });
            }
            "http" | "https" => {}
            s => return Err(format!("unsupported scheme \"{}:\"", s)),
        }
        let cookie = jar.lock().unwrap().header_for(&u, now());
        let req = engine::http::build_request(&method, &u, &body, &ctype, cookie.as_deref());
        let raw = net::relay(u.host().trim_matches(|c| c == '[' || c == ']'), u.port_or_default(), u.scheme == "https", &req)?;
        let resp = engine::http::parse_response(&raw, &method)?;
        {
            let mut j = jar.lock().unwrap();
            for (k, v) in &resp.headers {
                if k.eq_ignore_ascii_case("set-cookie") {
                    j.set(v, &u, now());
                }
            }
        }
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.header("location") {
                url = u.join(loc)?.serialize();
                if resp.status == 303 || ((resp.status == 301 || resp.status == 302) && method == "POST") {
                    method = "GET".into();
                    body.clear();
                    ctype.clear();
                }
                continue;
            }
        }
        let ct = resp.header("content-type").unwrap_or("").to_string();
        return Ok(Response { status: resp.status, content_type: ct, final_url: u.serialize(), body: resp.body });
    }
    Err("too many redirects".into())
}
