//! Character encoding detection and decoding (subset of the WHATWG Encoding
//! standard): BOM sniffing, transport-layer charset, `<meta charset>` prescan,
//! then UTF-8 / windows-1252 / UTF-16 decoders.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Enc {
    Utf8,
    Windows1252,
    Utf16Le,
    Utf16Be,
}

pub fn label_to_encoding(label: &str) -> Option<Enc> {
    let l = label.trim().trim_matches('"').to_ascii_lowercase();
    match l.as_str() {
        "utf-8" | "utf8" | "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8" | "x-unicode20utf8" => Some(Enc::Utf8),
        "utf-16le" | "utf-16" | "ucs-2" | "unicode" | "csunicode" | "iso-10646-ucs-2" | "unicodefeff" => Some(Enc::Utf16Le),
        "utf-16be" | "unicodefffe" => Some(Enc::Utf16Be),
        // Per WHATWG, latin1 / ascii labels all map to windows-1252. Other
        // single-byte legacy encodings are approximated by windows-1252.
        _ if l.starts_with("iso-8859") || l.starts_with("iso8859") || l.starts_with("windows-125") || l.starts_with("cp125")
            || matches!(l.as_str(), "latin1" | "l1" | "ascii" | "us-ascii" | "x-cp1252" | "iso_8859-1" | "ansi_x3.4-1968" | "cp819" | "ibm819") => Some(Enc::Windows1252),
        _ => None,
    }
}

const W1252: [u16; 32] = [
    0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D, 0x8F,
    0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
];

pub fn win1252_char(b: u8) -> char {
    if (0x80..0xA0).contains(&b) {
        char::from_u32(W1252[(b - 0x80) as usize] as u32).unwrap_or('\u{FFFD}')
    } else {
        b as char
    }
}

/// Prescan for `<meta charset=...>` / `<meta http-equiv content="...charset=...">`.
fn prescan_meta(bytes: &[u8]) -> Option<Enc> {
    let n = bytes.len().min(1024);
    let s: String = bytes[..n].iter().map(|&b| b as char).collect::<String>().to_ascii_lowercase();
    let mut pos = 0;
    while let Some(i) = s[pos..].find("<meta") {
        let start = pos + i;
        let end = s[start..].find('>').map(|e| start + e).unwrap_or(s.len());
        let tag = &s[start..end];
        if let Some(c) = tag.find("charset") {
            let after = tag[c + 7..].trim_start();
            if let Some(v) = after.strip_prefix('=') {
                let v = v.trim_start().trim_start_matches(|c| c == '"' || c == '\'');
                let lab: String = v.chars().take_while(|&c| !(c == '"' || c == '\'' || c == ';' || c == ' ' || c == '/' || c == '>')).collect();
                if let Some(e) = label_to_encoding(&lab) {
                    // A meta declaring UTF-16 means UTF-8 (the bytes are ASCII-compatible).
                    return Some(if matches!(e, Enc::Utf16Le | Enc::Utf16Be) { Enc::Utf8 } else { e });
                }
            }
        }
        pos = end;
    }
    None
}

pub fn sniff(bytes: &[u8], transport: Option<&str>) -> (Enc, usize) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) { return (Enc::Utf8, 3); }
    if bytes.starts_with(&[0xFF, 0xFE]) { return (Enc::Utf16Le, 2); }
    if bytes.starts_with(&[0xFE, 0xFF]) { return (Enc::Utf16Be, 2); }
    if let Some(e) = transport.and_then(label_to_encoding) { return (e, 0); }
    if let Some(e) = prescan_meta(bytes) { return (e, 0); }
    if core::str::from_utf8(bytes).is_ok() { (Enc::Utf8, 0) } else { (Enc::Windows1252, 0) }
}

pub fn decode(bytes: &[u8], enc: Enc) -> String {
    match enc {
        Enc::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        Enc::Windows1252 => bytes.iter().map(|&b| win1252_char(b)).collect(),
        Enc::Utf16Le | Enc::Utf16Be => {
            let units: Vec<u16> = bytes
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| if enc == Enc::Utf16Le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
                .collect();
            char::decode_utf16(units.into_iter()).map(|r| r.unwrap_or('\u{FFFD}')).collect()
        }
    }
}

pub fn decode_sniffed(bytes: &[u8], transport: Option<&str>) -> String {
    let (enc, skip) = sniff(bytes, transport);
    decode(&bytes[skip..], enc)
}
