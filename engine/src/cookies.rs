//! HTTP state management per RFC 6265: Set-Cookie parsing (§5.2), the
//! cookie date algorithm (§5.1.1), domain and path matching (§5.1.3–5.1.4),
//! the storage model (§5.3) and the Cookie header (§5.4).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::url::Url;

#[derive(Debug, Clone)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub expires: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
    pub creation: u64,
}

#[derive(Default)]
pub struct Jar {
    cookies: Vec<Cookie>,
    counter: u64,
}

fn is_delim(c: char) -> bool {
    matches!(c as u32, 0x09 | 0x20..=0x2F | 0x3B..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E)
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// RFC 6265 §5.1.1 cookie-date parsing → seconds since the epoch.
pub fn parse_cookie_date(s: &str) -> Option<f64> {
    let (mut time, mut dom, mut month, mut year) = (None, None, None, None);
    for tok in s.split(is_delim).filter(|t| !t.is_empty()) {
        if time.is_none() {
            let parts: Vec<&str> = tok.split(':').collect();
            if parts.len() == 3 {
                let lead = |p: &str| -> Option<u32> {
                    let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if digits.is_empty() || digits.len() > 2 { None } else { digits.parse().ok() }
                };
                if let (Some(h), Some(m), Some(sec)) = (lead(parts[0]), lead(parts[1]), lead(parts[2])) {
                    time = Some((h, m, sec));
                    continue;
                }
            }
        }
        let digits: String = tok.chars().take_while(|c| c.is_ascii_digit()).collect();
        if dom.is_none() && (1..=2).contains(&digits.len()) {
            dom = digits.parse::<u32>().ok();
            continue;
        }
        if month.is_none() && tok.len() >= 3 {
            let m = match tok[..3].to_ascii_lowercase().as_str() {
                "jan" => 1, "feb" => 2, "mar" => 3, "apr" => 4, "may" => 5, "jun" => 6,
                "jul" => 7, "aug" => 8, "sep" => 9, "oct" => 10, "nov" => 11, "dec" => 12,
                _ => 0,
            };
            if m > 0 {
                month = Some(m);
                continue;
            }
        }
        if year.is_none() && (2..=4).contains(&digits.len()) {
            year = digits.parse::<i64>().ok();
            continue;
        }
    }
    let (h, mi, sec) = time?;
    let (d, mo, mut y) = (dom?, month?, year?);
    if (70..=99).contains(&y) {
        y += 1900;
    } else if (0..=69).contains(&y) {
        y += 2000;
    }
    if !(1..=31).contains(&d) || y < 1601 || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    Some((days_from_civil(y, mo, d) * 86400 + (h * 3600 + mi * 60 + sec) as i64) as f64)
}

/// §5.1.3 domain-match
pub fn domain_match(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    let is_ip = host.parse::<core::net::Ipv4Addr>().is_ok() || host.starts_with('[');
    !is_ip && host.ends_with(domain) && host.as_bytes().get(host.len() - domain.len() - 1) == Some(&b'.')
}

/// §5.1.4 default-path
fn default_path(path: &str) -> String {
    if !path.starts_with('/') {
        return "/".into();
    }
    match path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => path[..i].to_string(),
    }
}

/// §5.1.4 path-match
fn path_match(req: &str, cookie: &str) -> bool {
    req == cookie || (req.starts_with(cookie) && (cookie.ends_with('/') || req.as_bytes().get(cookie.len()) == Some(&b'/')))
}

impl Jar {
    /// Process one Set-Cookie field value received for `url` (§5.2 + §5.3).
    pub fn set(&mut self, header: &str, url: &Url, now: f64) {
        let mut parts = header.split(';');
        let nv = parts.next().unwrap_or("");
        let eq = match nv.find('=') {
            Some(i) => i,
            None => return,
        };
        let name = nv[..eq].trim().to_string();
        let value = nv[eq + 1..].trim().trim_matches('"').to_string();
        if name.is_empty() {
            return;
        }
        let host = url.host().to_ascii_lowercase();
        let mut expires: Option<f64> = None;
        let mut max_age: Option<f64> = None;
        let mut domain = String::new();
        let mut path = String::new();
        let mut secure = false;
        let mut http_only = false;
        for a in parts {
            let (k, v) = match a.find('=') {
                Some(i) => (a[..i].trim(), a[i + 1..].trim()),
                None => (a.trim(), ""),
            };
            match k.to_ascii_lowercase().as_str() {
                "expires" => {
                    if let Some(t) = parse_cookie_date(v) {
                        expires = Some(t);
                    }
                }
                "max-age" => {
                    let ok = !v.is_empty() && (v.as_bytes()[0] == b'-' || v.as_bytes()[0].is_ascii_digit()) && v[1..].bytes().all(|b| b.is_ascii_digit());
                    if ok {
                        let n: f64 = v.parse::<i64>().map(|x| x as f64).unwrap_or(f64::MAX);
                        max_age = Some(if n <= 0.0 { f64::MIN } else { now + n });
                    }
                }
                "domain" => {
                    if !v.is_empty() {
                        domain = v.trim_start_matches('.').to_ascii_lowercase();
                    }
                }
                "path" => {
                    path = if v.starts_with('/') { v.to_string() } else { String::new() };
                }
                "secure" => secure = true,
                "httponly" => http_only = true,
                _ => {}
            }
        }
        let exp = max_age.or(expires);
        let host_only;
        if !domain.is_empty() {
            // A bare TLD (or anything without a dot) is treated as a public suffix.
            if !domain.contains('.') && domain != host {
                return;
            }
            if !domain_match(&host, &domain) {
                return;
            }
            host_only = false;
        } else {
            host_only = true;
            domain = host.clone();
        }
        if path.is_empty() {
            path = default_path(&url.path);
        }
        // RFC 6265bis: only secure origins may set Secure cookies.
        if secure && url.scheme != "https" {
            return;
        }
        let existing = self.cookies.iter().position(|c| c.name == name && c.domain == domain && c.path == path);
        let creation = match existing {
            Some(i) => self.cookies.remove(i).creation,
            None => {
                self.counter += 1;
                self.counter
            }
        };
        if exp.map(|e| e <= now).unwrap_or(false) {
            return; // expired: deleted above
        }
        if self.cookies.len() > 3000 {
            self.cookies.remove(0);
        }
        self.cookies.push(Cookie { name, value, domain, host_only, path, expires: exp, secure, http_only, creation });
    }

    /// §5.4: the Cookie header for a request to `url`.
    pub fn header_for(&mut self, url: &Url, now: f64) -> Option<String> {
        self.cookies.retain(|c| c.expires.map(|e| e > now).unwrap_or(true));
        let host = url.host().to_ascii_lowercase();
        let path = if url.path.is_empty() { "/" } else { url.path.as_str() };
        let mut v: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| if c.host_only { host == c.domain } else { domain_match(&host, &c.domain) })
            .filter(|c| path_match(path, &c.path))
            .filter(|c| !c.secure || url.scheme == "https")
            .collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.creation.cmp(&b.creation)));
        Some(v.iter().map(|c| alloc::format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; "))
    }
}

impl Jar {
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Every cookie that would be sent to `url`, HttpOnly included (developer tools):
    /// JSON [[name, value, domain, path, expires|null, secure, httpOnly], ...]
    pub fn list_json(&mut self, url: &Url, now: f64) -> String {
        self.cookies.retain(|c| c.expires.map(|e| e > now).unwrap_or(true));
        let host = url.host().to_ascii_lowercase();
        let path = if url.path.is_empty() { "/" } else { url.path.as_str() };
        let v: Vec<String> = self
            .cookies
            .iter()
            .filter(|c| if c.host_only { host == c.domain } else { domain_match(&host, &c.domain) })
            .filter(|c| path_match(path, &c.path))
            .map(|c| {
                alloc::format!(
                    "[{},{},{},{},{},{},{}]",
                    crate::json_str(&c.name),
                    crate::json_str(&c.value),
                    crate::json_str(&c.domain),
                    crate::json_str(&c.path),
                    c.expires.map(|e| alloc::format!("{}", e as i64)).unwrap_or_else(|| "null".into()),
                    c.secure,
                    c.http_only
                )
            })
            .collect();
        alloc::format!("[{}]", v.join(","))
    }

    /// `document.cookie`: like `header_for`, without HttpOnly cookies (§5.4, §8.5).
    pub fn script_cookies(&mut self, url: &Url, now: f64) -> String {
        let saved: Vec<Cookie> = self.cookies.iter().filter(|c| c.http_only).cloned().collect();
        self.cookies.retain(|c| !c.http_only);
        let s = self.header_for(url, now).unwrap_or_default();
        self.cookies.extend(saved);
        s
    }
    /// A cookie string written by a script: HttpOnly cookies may not be
    /// created or overwritten from scripts (RFC 6265 §5.3 step 10).
    pub fn set_from_script(&mut self, header: &str, url: &Url, now: f64) {
        let lower = header.to_ascii_lowercase();
        if lower.split(';').skip(1).any(|a| a.trim() == "httponly") {
            return;
        }
        let name = header.split(';').next().unwrap_or("").split('=').next().unwrap_or("").trim().to_string();
        let host = url.host().to_ascii_lowercase();
        if self.cookies.iter().any(|c| c.http_only && c.name == name && domain_match(&host, &c.domain)) {
            return;
        }
        self.set(header, url, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates() {
        assert_eq!(parse_cookie_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784111777.0));
        assert_eq!(parse_cookie_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(784111777.0));
        assert_eq!(parse_cookie_date("Sun Nov  6 08:49:37 1994"), Some(784111777.0));
        assert_eq!(parse_cookie_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1445412480.0));
        assert_eq!(parse_cookie_date("garbage"), None);
    }
    #[test]
    fn jar() {
        let mut j = Jar::default();
        let u = Url::parse("http://www.example.com/docs/a.html").unwrap();
        j.set("SID=31d4d96e407aad42", &u, 1000.0);
        j.set("lang=en-US; Path=/; Domain=example.com", &u, 1000.0);
        j.set("tmp=1; Max-Age=10", &u, 1000.0);
        j.set("bad=1; Domain=other.com", &u, 1000.0);
        j.set("sec=1; Secure", &u, 1000.0);
        assert_eq!(j.header_for(&u, 1001.0).as_deref(), Some("SID=31d4d96e407aad42; tmp=1; lang=en-US"));
        let sub = Url::parse("http://api.example.com/").unwrap();
        assert_eq!(j.header_for(&sub, 1001.0).as_deref(), Some("lang=en-US"));
        assert_eq!(j.header_for(&u, 2000.0).as_deref(), Some("SID=31d4d96e407aad42; lang=en-US"));
        j.set("lang=; Expires=Sun, 06 Nov 1994 08:49:37 GMT; Path=/; Domain=example.com", &u, 1e9);
        assert_eq!(j.header_for(&u, 1e9).as_deref(), Some("SID=31d4d96e407aad42"));
    }
}
