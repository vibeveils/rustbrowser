//! rwb-relay: serves the browser's static files and provides a raw TCP pipe.
//!
//! Browsers cannot open TCP sockets from a web page, so the WebAssembly
//! engine writes complete HTTP/1.1 request messages itself and hands them to
//! `POST /__relay?host=H&port=P`. The relay connects, writes the bytes
//! verbatim, reads until the server closes the connection (the engine always
//! sends `Connection: close`), and returns the raw response bytes. It never
//! parses or rewrites the proxied HTTP traffic.
//!
//! Safety measures for a local tool:
//! * binds to 127.0.0.1 only;
//! * requires a `Host` header naming localhost (blocks DNS rebinding);
//! * requires an `X-Relay: 1` header (a custom header forces a CORS preflight,
//!   which this server never approves, so other websites cannot use it);
//! * refuses the "bad ports" from the WHATWG Fetch standard.
//!
//! With the default `tls` feature, `&tls=1` wraps the connection in TLS
//! (rustls, ALPN "http/1.1"): TLS is transport only; the engine still writes
//! and parses the HTTP messages. The relay honours the conventional
//! `HTTPS_PROXY` / `NO_PROXY` variables (HTTP CONNECT tunnelling, RFC 9110
//! §9.3.6) and trusts extra roots from `SSL_CERT_FILE` (PEM).
//!
//! Usage: relay [--port 8080] [--root path/to/web]

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_RESPONSE: usize = 64 * 1024 * 1024;
const BAD_PORTS: &[u16] = &[
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110, 111, 113, 115,
    117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587,
    601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669,
    6679, 6697, 10080,
];

struct Req {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Req {
    fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }
}

fn read_request(s: &mut TcpStream) -> std::io::Result<Option<Req>> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end;
    loop {
        let n = s.read(&mut tmp)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            head_end = i;
            break;
        }
        if buf.len() > 64 * 1024 {
            return Ok(None);
        }
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let rl = lines.next().unwrap_or("");
    let mut parts = rl.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    let mut body = buf[head_end + 4..].to_vec();
    let cl: usize = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    if cl > 16 * 1024 * 1024 {
        return Ok(None);
    }
    while body.len() < cl {
        let n = s.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(cl);
    Ok(Some(Req { method, target, headers, body }))
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        status,
        ctype,
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
    let _ = s.flush();
}

fn query_param(target: &str, name: &str) -> Option<String> {
    let q = target.split_once('?')?.1;
    for kv in q.split('&') {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        if k == name {
            return Some(pct_decode(v));
        }
    }
    None
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn no_proxy(host: &str) -> bool {
    let np = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).unwrap_or_default();
    let h = host.to_ascii_lowercase();
    np.split(',').map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_ascii_lowercase()).any(|e| {
        !e.is_empty() && (e == "*" || h == e || h.ends_with(&format!(".{}", e)) || (e.contains('/') && h.starts_with(e.split('.').next().unwrap_or("-")) && h.chars().all(|c| c.is_ascii_digit() || c == '.')))
    })
}

/// Open a TCP connection to host:port, tunnelling through HTTPS_PROXY with
/// CONNECT when one is configured.
fn connect(host: &str, port: u16, tls: bool) -> Result<TcpStream, String> {
    let proxy = if tls && !no_proxy(host) { std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")).ok() } else { None };
    if let Some(p) = proxy.filter(|p| !p.is_empty()) {
        let hp = p.trim_start_matches("http://").trim_end_matches('/');
        let hp = hp.rsplit('@').next().unwrap_or(hp);
        let mut s = dial(hp).map_err(|e| format!("proxy {}: {}", hp, e))?;
        let req = format!("CONNECT {0}:{1} HTTP/1.1\r\nHost: {0}:{1}\r\n\r\n", host, port);
        s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16384 {
            if s.read(&mut b).map_err(|e| e.to_string())? == 0 {
                break;
            }
            head.push(b[0]);
        }
        let line = String::from_utf8_lossy(&head).lines().next().unwrap_or("").to_string();
        if line.split(' ').nth(1) != Some("200") {
            return Err(format!("proxy refused CONNECT to {}:{}: {}", host, port, line));
        }
        return Ok(s);
    }
    dial(&format!("{}:{}", host, port))
}

fn dial(addr: &str) -> Result<TcpStream, String> {
    let addrs: Vec<_> = addr.to_socket_addrs().map_err(|e| format!("DNS lookup for {} failed: {}", addr, e))?.collect();
    let mut last = String::from("no addresses");
    for a in addrs {
        match TcpStream::connect_timeout(&a, Duration::from_secs(10)) {
            Ok(s) => {
                s.set_read_timeout(Some(Duration::from_secs(20))).ok();
                s.set_write_timeout(Some(Duration::from_secs(20))).ok();
                return Ok(s);
            }
            Err(e) => last = format!("connect to {} failed: {}", a, e),
        }
    }
    Err(last)
}

fn read_all<R: Read>(r: &mut R) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut tmp = [0u8; 16384];
    let start = Instant::now();
    loop {
        match r.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&tmp[..n]);
                if out.len() > MAX_RESPONSE || start.elapsed() > Duration::from_secs(60) {
                    break;
                }
            }
            // Servers often close without TLS close_notify; keep what arrived.
            Err(e) => {
                if out.is_empty() {
                    return Err(e.to_string());
                }
                break;
            }
        }
    }
    Ok(out)
}

#[cfg(feature = "tls")]
fn tls_config() -> std::sync::Arc<rustls::ClientConfig> {
    use std::sync::OnceLock;
    static CFG: OnceLock<std::sync::Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if let Ok(path) = std::env::var("SSL_CERT_FILE") {
            if let Ok(pem) = std::fs::read_to_string(&path) {
                for der in pem_certs(&pem) {
                    let _ = roots.add(rustls::pki_types::CertificateDer::from(der));
                }
            }
        }
        #[allow(deprecated)]
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        std::sync::Arc::new(cfg)
    })
    .clone()
}

#[cfg(feature = "tls")]
fn pem_certs(pem: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut b64 = String::new();
    let mut inside = false;
    for line in pem.lines() {
        if line.starts_with("-----BEGIN CERTIFICATE") {
            inside = true;
            b64.clear();
        } else if line.starts_with("-----END CERTIFICATE") {
            inside = false;
            let mut v = Vec::new();
            let (mut acc, mut bits) = (0u32, 0);
            for c in b64.bytes() {
                let d = match c {
                    b'A'..=b'Z' => c - b'A',
                    b'a'..=b'z' => c - b'a' + 26,
                    b'0'..=b'9' => c - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => continue,
                } as u32;
                acc = (acc << 6) | d;
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    v.push((acc >> bits) as u8);
                }
            }
            out.push(v);
        } else if inside {
            b64.push_str(line.trim());
        }
    }
    out
}

fn relay(host: &str, port: u16, tls: bool, request: &[u8]) -> Result<Vec<u8>, String> {
    if BAD_PORTS.contains(&port) {
        return Err(format!("port {} is blocked (WHATWG Fetch 'bad port')", port));
    }
    let mut sock = connect(host, port, tls)?;
    if tls {
        #[cfg(feature = "tls")]
        {
            let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| format!("bad server name: {}", e))?;
            let conn = rustls::ClientConnection::new(tls_config(), name).map_err(|e| e.to_string())?;
            let mut stream = rustls::StreamOwned::new(conn, sock);
            stream.write_all(request).map_err(|e| format!("TLS: {}", e))?;
            stream.flush().ok();
            return read_all(&mut stream);
        }
        #[cfg(not(feature = "tls"))]
        return Err("this relay was built without TLS support".into());
    }
    sock.write_all(request).map_err(|e| e.to_string())?;
    let out = read_all(&mut sock);
    let _ = sock.shutdown(Shutdown::Both);
    out
}

fn handle(mut s: TcpStream, root: Option<PathBuf>, port: u16) {
    s.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let req = match read_request(&mut s) {
        Ok(Some(r)) => r,
        _ => return,
    };
    // DNS-rebinding protection: only answer requests addressed to localhost.
    let host_ok = req
        .header("host")
        .map(|h| {
            let h = h.to_ascii_lowercase();
            h == format!("127.0.0.1:{}", port) || h == format!("localhost:{}", port) || h == format!("[::1]:{}", port)
        })
        .unwrap_or(false);
    if !host_ok {
        return respond(&mut s, "421 Misdirected Request", "text/plain", b"bad Host header");
    }
    let path = req.target.split('?').next().unwrap_or("/").to_string();
    if path.starts_with("/__relay") {
        if req.header("x-relay") != Some("1") {
            return respond(&mut s, "403 Forbidden", "text/plain", b"missing X-Relay header");
        }
        if path == "/__relay/info" {
            let info = format!("{{\"relay\":true,\"tls\":{}}}", cfg!(feature = "tls"));
            return respond(&mut s, "200 OK", "application/json", info.as_bytes());
        }
        if req.method != "POST" {
            return respond(&mut s, "405 Method Not Allowed", "text/plain", b"POST only");
        }
        let host = query_param(&req.target, "host").unwrap_or_default();
        let port: u16 = query_param(&req.target, "port").and_then(|p| p.parse().ok()).unwrap_or(80);
        let tls = query_param(&req.target, "tls").as_deref() == Some("1");
        if host.is_empty() {
            return respond(&mut s, "400 Bad Request", "text/plain", b"missing host");
        }
        eprintln!("relay  {}{}:{}  {}", if tls { "tls " } else { "" }, host, port, String::from_utf8_lossy(req.body.split(|&b| b == b'\r').next().unwrap_or(b"")));
        return match relay(&host, port, tls, &req.body) {
            Ok(bytes) => respond(&mut s, "200 OK", "application/octet-stream", &bytes),
            Err(e) => respond(&mut s, "502 Bad Gateway", "text/plain; charset=utf-8", e.as_bytes()),
        };
    }
    if req.method != "GET" && req.method != "HEAD" {
        return respond(&mut s, "405 Method Not Allowed", "text/plain", b"");
    }
    let rel = if path == "/" { "index.html".to_string() } else { pct_decode(path.trim_start_matches('/')) };
    if rel.split(['/', '\\']).any(|seg| seg == ".." || seg.starts_with('.')) {
        return respond(&mut s, "404 Not Found", "text/plain", b"not found");
    }
    if let Some(root) = root {
        let file = root.join(&rel);
        return match std::fs::read(&file) {
            Ok(bytes) => respond(&mut s, "200 OK", content_type(&file), &bytes),
            Err(_) => respond(&mut s, "404 Not Found", "text/plain", b"not found"),
        };
    }
    match embedded(&rel) {
        Some(bytes) => respond(&mut s, "200 OK", content_type(Path::new(&rel)), bytes),
        None => respond(&mut s, "404 Not Found", "text/plain", b"not found"),
    }
}

static INDEX_HTML: &[u8] = include_bytes!("../../web/index.html");
static BROWSER_JS: &[u8] = include_bytes!("../../web/browser.js");
#[cfg(embedded_wasm)]
static ENGINE_WASM: Option<&[u8]> = Some(include_bytes!("../../web/engine.wasm"));
#[cfg(not(embedded_wasm))]
static ENGINE_WASM: Option<&[u8]> = None;

fn embedded(rel: &str) -> Option<&'static [u8]> {
    match rel {
        "index.html" => Some(INDEX_HTML),
        "browser.js" => Some(BROWSER_JS),
        "engine.wasm" => ENGINE_WASM,
        _ => None,
    }
}

/// Print an error and, on Windows, keep the console window open so the
/// message can be read when the program was started by double-clicking.
fn fatal(msg: &str) -> ! {
    eprintln!("error: {}", msg);
    if cfg!(windows) {
        eprintln!("\nPress Enter to close this window.");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
    std::process::exit(1);
}

fn open_browser(url: &str) {
    let r = if cfg!(windows) {
        std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    if r.is_err() {
        println!("(could not open a browser automatically)");
    }
}

fn main() {
    let mut port: u16 = 8080;
    let mut root: Option<PathBuf> = None;
    let mut open = true;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                port = args.get(i + 1).and_then(|p| p.parse().ok()).unwrap_or_else(|| fatal("--port needs a number"));
                i += 1;
            }
            "--root" => {
                root = Some(PathBuf::from(args.get(i + 1).cloned().unwrap_or_else(|| fatal("--root needs a directory"))));
                i += 1;
            }
            "--no-open" => open = false,
            "-h" | "--help" => {
                println!("usage: relay [--port 8080] [--root DIR] [--no-open]\n\nServes the browser (built in, or from DIR) on http://localhost:PORT/ and relays its HTTP traffic.");
                return;
            }
            other => fatal(&format!("unknown argument '{}' (try --help)", other)),
        }
        i += 1;
    }
    if let Some(r) = &root {
        if !r.join("index.html").exists() {
            fatal(&format!("cannot find {}", r.join("index.html").display()));
        }
    } else if ENGINE_WASM.is_none() {
        // Built without an embedded engine: fall back to a web/ folder on disk.
        let candidates = [PathBuf::from("web"), std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("web"))).unwrap_or_default()];
        root = candidates.into_iter().find(|c| c.join("engine.wasm").exists());
        if root.is_none() {
            fatal("this relay was built without the engine and no web/ folder with engine.wasm was found; run build.sh or pass --root");
        }
    }
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => fatal(&format!("cannot listen on 127.0.0.1:{} ({}). Is another copy already running? Try --port {}", port, e, port + 1)),
    };
    let url = format!("http://localhost:{}/", port);
    println!("RustWasm browser running at {}", url);
    println!("Serving {}. Close this window or press Ctrl+C to stop.", root.as_ref().map(|r| r.display().to_string()).unwrap_or_else(|| "built-in files".into()));
    if open {
        open_browser(&url);
    }
    for stream in listener.incoming().flatten() {
        let root = root.clone();
        std::thread::spawn(move || handle(stream, root, port));
    }
}
