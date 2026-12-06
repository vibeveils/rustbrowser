//! Byte pipes to origin servers: plain TCP or TLS (rustls, ALPN http/1.1),
//! optionally tunnelled through HTTPS_PROXY with CONNECT (RFC 9110 §9.3.6).
//! Shared by the relay and the native application; neither parses HTTP here —
//! the engine writes requests and parses responses itself.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const MAX_RESPONSE: usize = 64 * 1024 * 1024;
pub const BAD_PORTS: &[u16] = &[
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110, 111, 113, 115,
    117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587,
    601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669,
    6679, 6697, 10080,
];

pub fn no_proxy(host: &str) -> bool {
    let np = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).unwrap_or_default();
    let h = host.to_ascii_lowercase();
    np.split(',').map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_ascii_lowercase()).any(|e| {
        !e.is_empty() && (e == "*" || h == e || h.ends_with(&format!(".{}", e)) || (e.contains('/') && h.starts_with(e.split('.').next().unwrap_or("-")) && h.chars().all(|c| c.is_ascii_digit() || c == '.')))
    })
}

/// Open a TCP connection to host:port, tunnelling through HTTPS_PROXY with
/// CONNECT when one is configured.
pub fn connect(host: &str, port: u16, tls: bool) -> Result<TcpStream, String> {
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

pub fn dial(addr: &str) -> Result<TcpStream, String> {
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

pub fn read_all<R: Read>(r: &mut R) -> Result<Vec<u8>, String> {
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
pub fn tls_config() -> std::sync::Arc<rustls::ClientConfig> {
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
pub fn pem_certs(pem: &str) -> Vec<Vec<u8>> {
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

pub fn relay(host: &str, port: u16, tls: bool, request: &[u8]) -> Result<Vec<u8>, String> {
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

