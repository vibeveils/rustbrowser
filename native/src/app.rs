//! The native browser application: tabs, navigation, resource loading,
//! history, persistence, and the browser UI (drawn with our own renderer).

use crate::fetch::{self, Response};
use crate::fonts::Fonts;
use crate::media::{self, ImageEntry};
use crate::paint::{self, rgb, Canvas};
use engine::cookies::Jar;
use engine::layout::{Cmd, ImgState};
use engine::style::Color;
use engine::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tiny_skia::Pixmap;
use std::collections::BTreeMap;

#[path = "scripting.rs"]
mod scripting;
#[path = "devtools_ui.rs"]
pub mod devtools_ui;
#[path = "find.rs"]
pub mod find;
#[path = "settings.rs"]
pub mod settings;
pub use devtools_ui::JsState;

pub static FONTS: OnceLock<Mutex<Fonts>> = OnceLock::new();
pub fn fonts() -> std::sync::MutexGuard<'static, Fonts> {
    FONTS.get_or_init(|| Mutex::new(Fonts::new())).lock().unwrap()
}

// UI geometry in CSS px
pub const TAB_H: f32 = 36.0;
pub const BAR_H: f32 = 44.0;
pub const STATUS_H: f32 = 22.0;
pub const CONTENT_Y: f32 = TAB_H + BAR_H;
pub const ALERT_H: f32 = 30.0;
const SCROLLBAR_W: f32 = 10.0;
const UI_FONT: &str = "13px system-ui";
const ADDR_FONT: &str = "13px monospace";
const HOLD_LIMIT: Duration = Duration::from_millis(3000);
const FONT_BLOCK: Duration = Duration::from_millis(1000);

pub enum AppEvent {
    Doc { tab: u32, load: u64, res: Result<Response, String>, view_source: bool, push: bool, scroll: f32, target: String },
    Css { tab: u32, load: u64, slot: usize, res: Result<Response, String> },
    Img { tab: u32, load: u64, url: String, res: Result<media::DecodeResult, String> },
    Font { tab: u32, load: u64, family: String, weight: String, style: String, res: Result<Vec<u8>, String> },
    Timer { tab: u32, load: u64, font_block: bool },
    /// a message from a page's JS runtime
    Js { tab: u32, load: u64, msg: String },
    /// a page's JS runtime was stopped (time or memory limit)
    JsDead { tab: u32, load: u64, reason: String },
    /// a reply for a page's JS runtime, produced on a worker thread
    ToJs { tab: u32, load: u64, msg: String },
    FetchDone { tab: u32 },
    /// a finished request, for the developer tools' network panel
    Net { tab: u32, doc: u64, entry: Value },
    /// source of an external script (developer tools' sources panel)
    ScriptSrc { tab: u32, doc: u64, url: String, text: String },
}

pub type Sink = Arc<dyn Fn(AppEvent) + Send + Sync>;

#[derive(Clone)]
pub struct HistEntry {
    pub url: String,
    pub title: String,
    pub scroll: f32,
    /// history.state (JSON) for entries made by pushState
    pub state: Option<String>,
    /// which document created the entry (0 = not loaded in this session)
    pub doc: u64,
}

pub struct Tab {
    pub id: u32,
    pub url: String,
    pub title: String,
    pub hist: Vec<HistEntry>,
    pub idx: usize,
    load: u64,
    pub loading: bool,
    pub holding: bool,
    loaded: bool,
    pending_scroll: f32,
    css_pending: usize,
    css_done: bool,
    fonts_pending: usize,
    font_block_over: bool,
    images_pending: usize,
    pub scroll: f32,
    pub doc_h: f32,
    pub bg: Color,
    pub images: HashMap<String, ImageEntry>,
    pub status: String,
    pub needs_layout: bool,
    needs_load: bool,
    pub layout_ms: f32,
    http_status: u16,
    fragment: String,
    /// the page's JavaScript runtime (None: no scripts, disabled, or stopped)
    js: Option<crate::js::JsPage>,
    js_ready: bool,
    hold_over: bool,
    js_inflight: usize,
    /// load id of the current document
    doc_id: u64,
    pub console: Vec<String>,
    pub alert: Option<String>,
    hover_node: i64,
    session_storage: HashMap<String, BTreeMap<String, String>>,
    referrer: String,
    js_stopped: Option<String>,
    pub dev_open: bool,
    dev_scroll: f32,
    dev_doc_h: f32,
    dev_dirty: bool,
    dev_reveal: bool,
    dev_follow_end: bool,
    network: Vec<Value>,
    scripts: Vec<(String, String)>,
    nav_start: Instant,
}

impl Tab {
    fn new(id: u32, url: &str) -> Tab {
        Tab {
            id,
            url: url.into(),
            title: "New Tab".into(),
            hist: Vec::new(),
            idx: 0,
            load: 0,
            loading: false,
            holding: false,
            loaded: false,
            pending_scroll: 0.0,
            css_pending: 0,
            css_done: false,
            fonts_pending: 0,
            font_block_over: false,
            images_pending: 0,
            scroll: 0.0,
            doc_h: 0.0,
            bg: Color::rgb(255, 255, 255),
            images: HashMap::new(),
            status: String::new(),
            needs_layout: false,
            needs_load: false,
            layout_ms: 0.0,
            http_status: 0,
            fragment: String::new(),
            js: None,
            js_ready: true,
            hold_over: false,
            js_inflight: 0,
            doc_id: 0,
            console: Vec::new(),
            alert: None,
            hover_node: -1,
            session_storage: HashMap::new(),
            referrer: String::new(),
            js_stopped: None,
            dev_open: false,
            dev_scroll: 0.0,
            dev_doc_h: 0.0,
            dev_dirty: true,
            dev_reveal: false,
            dev_follow_end: false,
            network: Vec::new(),
            scripts: Vec::new(),
            nav_start: Instant::now(),
        }
    }
}

#[derive(Default, Clone)]
pub struct TextField {
    pub text: String,
    pub cursor: usize,
    pub anchor: usize,
}

impl TextField {
    pub fn set(&mut self, t: &str) {
        self.text = t.to_string();
        self.cursor = self.text.len();
        self.anchor = 0;
    }
    fn sel(&self) -> (usize, usize) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }
    pub fn selected(&self) -> &str {
        let (a, b) = self.sel();
        &self.text[a..b]
    }
    pub fn insert(&mut self, s: &str) {
        let (a, b) = self.sel();
        self.text.replace_range(a..b, s);
        self.cursor = a + s.len();
        self.anchor = self.cursor;
    }
    fn prev(&self, i: usize) -> usize {
        self.text[..i].char_indices().last().map(|(p, _)| p).unwrap_or(0)
    }
    fn next(&self, i: usize) -> usize {
        self.text[i..].chars().next().map(|c| i + c.len_utf8()).unwrap_or(i)
    }
    pub fn backspace(&mut self) {
        if self.cursor == self.anchor && self.cursor > 0 {
            self.anchor = self.prev(self.cursor);
        }
        self.insert("");
    }
    pub fn delete(&mut self) {
        if self.cursor == self.anchor {
            self.anchor = self.next(self.cursor);
        }
        self.insert("");
    }
    pub fn left(&mut self, shift: bool) {
        self.cursor = if !shift && self.cursor != self.anchor { self.sel().0 } else { self.prev(self.cursor) };
        if !shift {
            self.anchor = self.cursor;
        }
    }
    pub fn right(&mut self, shift: bool) {
        self.cursor = if !shift && self.cursor != self.anchor { self.sel().1 } else { self.next(self.cursor) };
        if !shift {
            self.anchor = self.cursor;
        }
    }
    pub fn home(&mut self, shift: bool) {
        self.cursor = 0;
        if !shift {
            self.anchor = 0;
        }
    }
    pub fn end(&mut self, shift: bool) {
        self.cursor = self.text.len();
        if !shift {
            self.anchor = self.cursor;
        }
    }
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }
    /// Byte offset nearest to x (CSS px relative to the text start).
    pub fn hit(&self, font: &str, x: f32) -> usize {
        let mut f = fonts();
        let (glyphs, w) = f.shape(font, &self.text, 0.0);
        let offs: Vec<usize> = self.text.char_indices().map(|(i, _)| i).collect();
        for (k, g) in glyphs.iter().enumerate() {
            let next_x = glyphs.get(k + 1).map(|n| n.x).unwrap_or(w);
            if x < (g.x + next_x) / 2.0 {
                return offs[k];
            }
        }
        self.text.len()
    }
}

/// An in-page form control being edited.
pub struct Editor {
    pub node: usize,
    pub kind: String,
    pub rect: (f32, f32, f32, f32),
    pub field: TextField,
}

#[derive(Clone)]
pub enum Action {
    OpenLink(String),
    OpenLinkNewTab(String),
    Copy(String),
    Back,
    Forward,
    Reload,
    SelectAll,
    ViewSource,
    History,
    SavePage,
    NewTab,
    CloseTab(usize),
    SelectOption(usize, String),
    Console,
    ToggleJs,
    PauseJs,
    ResumeJs,
    StopJs,
    BlockSite,
    UnblockSite,
    Devtools(String),
    Inspect(f32, f32),
    Find,
    Pick,
    Shortcuts,
    Settings,
    Quit,
}

pub struct Menu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<(String, Option<Action>)>, // None = separator / disabled
}

#[derive(Clone)]
pub struct Run {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub font: std::rc::Rc<str>,
    pub text: String,
    pub ls: f32,
    pub fs: f32,
}

#[derive(Default)]
pub struct Selection {
    pub anchor: Option<(usize, usize)>,
    pub focus: Option<(usize, usize)>,
    pub runs: Option<Vec<Run>>,
}

pub struct App {
    pub engine: Engine,
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u32,
    sink: Sink,
    jar: Arc<Mutex<Jar>>,
    pub width: f32,
    pub height: f32,
    pub addr: TextField,
    pub addr_focus: bool,
    pub editor: Option<Editor>,
    pub menu: Option<Menu>,
    pub sel: Selection,
    pub hover_link: String,
    pub dark: bool,
    pub history: Vec<(String, String, u64)>,
    session_dirty: bool,
    timers: Vec<(Instant, u32, u64, bool)>,
    pub timers_fired: bool,
    clipboard: Option<arboard::Clipboard>,
    pub relay_note: String,
    pub js_enabled: bool,
    local_storage: HashMap<String, BTreeMap<String, String>>,
    storage_dirty: bool,
    pub last_input: Instant,
    pub popup_used: bool,
    js_seq: u64,
    /// keyboard modifiers (ctrl, shift, alt, meta)
    pub mods: (bool, bool, bool, bool),
    pub scale: f32,
    /// sites (origins) where JavaScript is blocked
    js_blocked: std::collections::BTreeSet<String>,
    eval_seq: u64,
    // developer tools
    pub dev_h: f32,
    pub dev_input: TextField,
    pub dev_input_focus: bool,
    dev_history: Vec<String>,
    dev_hist_idx: usize,
    pub picking: bool,
    pub dev_hover: i64,
    dev_last: Instant,
    engine_panel_is_console: bool,
    pub find: find::Find,
    /// set by the Quit menu item; the window loop exits
    pub quit: bool,
    pub settings: settings::Settings,
    /// secret for this session's about:settings forms
    settings_token: String,
    /// the operating system's dark-mode preference
    pub system_dark: bool,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn config_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("RWB_CONFIG") {
        return d.into();
    }
    #[cfg(windows)]
    {
        if let Ok(a) = std::env::var("APPDATA") {
            return std::path::Path::new(&a).join("rwb");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(h) = std::env::var("HOME") {
            return std::path::Path::new(&h).join("Library/Application Support/rwb");
        }
    }
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        return std::path::Path::new(&x).join("rwb");
    }
    std::path::Path::new(&std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config/rwb")
}

fn esc(s: &str) -> String {
    engine::escape_html(s)
}

/// Built-in pages shared with the web version (extracted from web/index.html).
fn builtin_page(id: &str) -> Option<String> {
    const INDEX: &str = include_str!("../../web/index.html");
    let start = INDEX.find(&format!("id=\"{}\">", id))? + id.len() + 6;
    let end = INDEX[start..].find("</script>")? + start;
    Some(INDEX[start..end].to_string())
}

pub fn normalize_input(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return "about:blank".into();
    }
    let has_scheme = s.find(':').map(|i| s[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) && s[..1].chars().all(|c| c.is_ascii_alphabetic())).unwrap_or(false);
    let host_port = s.split('/').next().unwrap_or("").contains('.') && s.split('/').next().unwrap_or("").split(':').nth(1).map(|p| p.chars().all(|c| c.is_ascii_digit())).unwrap_or(false);
    if s.starts_with('/') && std::path::Path::new(s).exists() {
        return format!("file://{}", s);
    }
    #[cfg(windows)]
    {
        if s.len() > 2 && s.as_bytes()[1] == b':' && std::path::Path::new(s).exists() {
            return format!("file:///{}", s.replace('\\', "/"));
        }
    }
    if has_scheme && !host_port && !s.starts_with("localhost:") {
        return s.into();
    }
    format!("http://{}", s)
}

impl App {
    pub fn new(sink: Sink, width: f32, height: f32) -> App {
        engine::layout::set_native_hooks(engine::layout::NativeHooks { measure: |f, t| fonts().measure(f, t), metrics: |f| fonts().metrics(f) });
        let history = std::fs::read(config_dir().join("history.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
            .map(|v| v.iter().map(|h| (h["url"].as_str().unwrap_or("").to_string(), h["title"].as_str().unwrap_or("").to_string(), h["t"].as_u64().unwrap_or(0))).collect())
            .unwrap_or_default();
        App {
            engine: Engine::new(),
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            sink,
            jar: Arc::new(Mutex::new(Jar::default())),
            width,
            height,
            addr: TextField::default(),
            addr_focus: false,
            editor: None,
            menu: None,
            sel: Selection::default(),
            hover_link: String::new(),
            dark: false,
            history,
            session_dirty: false,
            timers: Vec::new(),
            timers_fired: false,
            clipboard: None,
            relay_note: "HTTP(S): engine → TCP/TLS (native)".into(),
            js_enabled: std::fs::read(config_dir().join("settings.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| v["javascript"] != false).unwrap_or(true),
            local_storage: std::fs::read(config_dir().join("storage.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
            storage_dirty: false,
            last_input: Instant::now() - Duration::from_secs(60),
            popup_used: false,
            js_seq: 0,
            mods: (false, false, false, false),
            scale: 1.0,
            js_blocked: std::fs::read(config_dir().join("settings.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["blocked"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()))
                .unwrap_or_default(),
            eval_seq: 0,
            dev_h: 320.0,
            dev_input: TextField::default(),
            dev_input_focus: false,
            dev_history: Vec::new(),
            dev_hist_idx: 0,
            picking: false,
            dev_hover: -1,
            dev_last: Instant::now(),
            engine_panel_is_console: false,
            find: find::Find::default(),
            quit: false,
            settings: std::fs::read(config_dir().join("settings.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| settings::Settings::load(&v)).unwrap_or_default(),
            settings_token: {
                let mut b = [0u8; 16];
                let _ = getrandom::getrandom(&mut b);
                b.iter().map(|x| format!("{:02x}", x)).collect()
            },
            system_dark: false,
        }
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    fn tab_idx(&self, id: u32) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
    fn select(&mut self, id: u32) {
        self.engine.select_tab(id);
    }
    pub fn view_h(&self) -> f32 {
        (self.height - CONTENT_Y - STATUS_H - self.pane_h()).max(1.0)
    }

    // ---------------------------------------------------------------- session

    pub fn restore_session(&mut self, extra: Option<String>) {
        self.apply_theme();
        let s = if self.settings.startup == "home" { None } else { std::fs::read(config_dir().join("session.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) };
        if let Some(s) = s {
            if let Some(list) = s["tabs"].as_array() {
                for t in list {
                    let hist: Vec<HistEntry> = t["hist"]
                        .as_array()
                        .map(|h| h.iter().map(|e| HistEntry { url: e["url"].as_str().unwrap_or("about:blank").into(), title: e["title"].as_str().unwrap_or("").into(), scroll: e["scroll"].as_f64().unwrap_or(0.0) as f32, state: e["state"].as_str().map(|s| s.to_string()), doc: 0 }).collect())
                        .unwrap_or_default();
                    if hist.is_empty() {
                        continue;
                    }
                    let idx = (t["idx"].as_u64().unwrap_or(0) as usize).min(hist.len() - 1);
                    let id = self.next_id;
                    self.next_id += 1;
                    let mut tab = Tab::new(id, &hist[idx].url);
                    tab.title = hist[idx].title.clone();
                    tab.scroll = hist[idx].scroll;
                    tab.hist = hist;
                    tab.idx = idx;
                    tab.needs_load = true;
                    self.tabs.push(tab);
                }
                self.active = (s["active"].as_u64().unwrap_or(0) as usize).min(self.tabs.len().saturating_sub(1));
            }
        }
        if let Some(u) = extra {
            self.open_tab(&u, true);
        } else if self.tabs.is_empty() {
            let h = self.home_url();
            self.open_tab(&h, true);
        } else {
            let a = self.active;
            self.active = usize::MAX;
            self.switch_tab(a);
        }
    }

    pub fn save_session(&mut self) {
        let _ = std::fs::create_dir_all(config_dir());
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|t| {
                let hist: Vec<Value> = t.hist.iter().enumerate().map(|(i, e)| json!({"url": e.url, "title": e.title, "scroll": if i == t.idx { t.scroll } else { e.scroll }, "state": e.state})).collect();
                json!({"hist": hist, "idx": t.idx})
            })
            .collect();
        let _ = std::fs::write(config_dir().join("session.json"), json!({"active": self.active, "tabs": tabs}).to_string());
        let hist: Vec<Value> = self.history.iter().map(|(u, t, ts)| json!({"url": u, "title": t, "t": ts})).collect();
        let _ = std::fs::write(config_dir().join("history.json"), Value::Array(hist).to_string());
        if self.storage_dirty {
            self.local_storage.retain(|_, m| !m.is_empty());
            let _ = std::fs::write(config_dir().join("storage.json"), serde_json::to_string(&self.local_storage).unwrap_or_default());
            self.storage_dirty = false;
        }
        let _ = std::fs::write(config_dir().join("settings.json"), json!({"javascript": self.js_enabled, "blocked": self.js_blocked, "theme": self.settings.theme, "startup": self.settings.startup, "home": self.settings.home}).to_string());
        self.session_dirty = false;
    }

    fn record_visit(&mut self, url: &str, title: &str) {
        if url.starts_with("about:blank") || url.starts_with("about:history") || url.starts_with("about:settings") || url.starts_with("view-source:") {
            return;
        }
        if let Some(last) = self.history.last_mut() {
            if last.0 == url {
                last.1 = title.into();
                last.2 = now_ms();
                return;
            }
        }
        self.history.push((url.into(), title.into(), now_ms()));
        if self.history.len() > 2000 {
            self.history.remove(0);
        }
        self.session_dirty = true;
    }

    fn history_page(&mut self, query: &str) -> String {
        let mut q = String::new();
        for kv in query.split('&') {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let v = String::from_utf8_lossy(&engine::url::percent_decode(&v.replace('+', " "))).into_owned();
            if k == "clear" {
                self.history.clear();
                self.session_dirty = true;
            }
            if k == "q" {
                q = v;
            }
        }
        let ql = q.to_lowercase();
        let mut html = String::new();
        let mut day = 0u64;
        let mut n = 0;
        for (url, title, t) in self.history.iter().rev() {
            if !ql.is_empty() && !url.to_lowercase().contains(&ql) && !title.to_lowercase().contains(&ql) {
                continue;
            }
            n += 1;
            if n > 1000 {
                break;
            }
            let d = t / 86_400_000;
            if d != day {
                if day != 0 {
                    html.push_str("</ul>");
                }
                html.push_str(&format!("<h2>{}</h2><ul>", civil_date(d)));
                day = d;
            }
            let secs = (t / 1000) % 86400;
            html.push_str(&format!(
                "<li><span class=\"time\">{:02}:{:02} UTC</span><a href=\"{}\">{}</a><span class=\"url\">{}</span></li>",
                secs / 3600,
                (secs / 60) % 60,
                esc(url),
                esc(if title.is_empty() { url } else { title }),
                esc(url)
            ));
        }
        if day != 0 {
            html.push_str("</ul>");
        }
        if n == 0 {
            html = format!("<p class=\"empty\">{}</p>", if q.is_empty() { "Pages you visit will appear here." } else { "No matching pages." });
        }
        format!(
            r#"<!DOCTYPE html><html><head><meta name="color-scheme" content="light dark"><title>History</title><style>
body{{font:15px/1.5 system-ui,sans-serif;margin:0;color:#222;background:#fbfaf7}}
.wrap{{max-width:820px;margin:0 auto;padding:28px 24px 60px}}
h1{{font-weight:600;margin:0 0 16px}} h2{{font-size:13px;text-transform:uppercase;letter-spacing:1px;color:#888;margin:28px 0 6px;border-bottom:1px solid #e4e1da;padding-bottom:6px}}
form{{display:flex;gap:8px}} input[type=text]{{flex:1;padding:7px 10px;border:1px solid #ccc;border-radius:6px;font-size:15px}}
input[type=submit]{{padding:7px 14px;border:0;border-radius:6px;background:#c2410c;color:#fff}}
ul{{list-style:none;padding:0;margin:0}} li{{display:flex;gap:12px;padding:5px 0;border-bottom:1px solid #f0ede6;white-space:nowrap;overflow:hidden}}
.time{{color:#999;width:84px;flex:none}} a{{color:#1d4ed8;text-decoration:none;overflow:hidden}} .url{{color:#999;overflow:hidden;font-size:13px;padding-top:1px}}
.top{{display:flex;justify-content:space-between;align-items:baseline}} .top a{{font-size:14px;color:#b91c1c}} .empty{{color:#888}}
@media (prefers-color-scheme: dark){{body{{background:#161514;color:#e7e5e1}} h2{{border-color:#34312c}} li{{border-color:#2a2825}} a{{color:#8ab4f8}} input[type=text]{{background:#1f1e1c;color:#eee;border-color:#444}}}}
</style></head><body><div class="wrap"><div class="top"><h1>History</h1><a href="about:history?clear=1">Clear browsing history</a></div>
<form action="about:history" method="get"><input type="text" name="q" value="{}" placeholder="Search history"><input type="submit" value="Search"></form>{}</div></body></html>"#,
            esc(&q),
            html
        )
    }

    fn about_page(&mut self, url: &str, method: &str, body: &[u8]) -> Option<String> {
        let rest = url.trim_start_matches("about:");
        let rest = rest.split('#').next().unwrap_or("");
        let (key, query) = rest.split_once('?').unwrap_or((rest, ""));
        let submitted = if method == "POST" { String::from_utf8_lossy(body).into_owned() } else { query.to_string() };
        match key {
            "blank" => Some(String::new()),
            "home" => builtin_page("home-page").map(|p| {
                p.replace("compiled to WebAssembly. The host page only paints the resulting display list onto a canvas.", "running as a native application. The window shows pixels rasterised from the engine’s display list; there is no web view.")
                    .replace("(needs the relay, see below)", "(fetched directly over TCP)")
                    .replace("TLS via the relay; the engine still writes the HTTP.", "TLS via rustls; the engine still writes the HTTP.")
            }),
            "demo" => builtin_page("demo-page"),
            "tables" => builtin_page("tables-page"),
            "history" => Some(self.history_page(&submitted)),
            "console" => Some(self.console_page(query)),
            "shortcuts" => Some(self.shortcuts_page()),
            "settings" => Some(self.settings_page(&submitted)),
            "tabs" => Some(format!("<!DOCTYPE html><title>Tabs</title><ul>{}</ul>", self.tabs.iter().map(|t| format!("<li><a href=\"{}\">{}</a></li>", esc(&t.url), esc(&t.title))).collect::<String>())),
            "forms" => {
                let mut page = builtin_page("forms-page")?;
                if !submitted.is_empty() {
                    let rows: String = submitted
                        .split('&')
                        .filter(|s| !s.is_empty())
                        .map(|kv| {
                            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                            let d = |x: &str| String::from_utf8_lossy(&engine::url::percent_decode(&x.replace('+', " "))).into_owned();
                            format!("<tr><td><code>{}</code></td><td>{}</td></tr>", esc(&d(k)), esc(&d(v)))
                        })
                        .collect();
                    page = page.replace("<!--RESULT-->", &format!("<div class=\"result\"><b>Received a {} submission</b> (application/x-www-form-urlencoded, serialised by the engine):<table class=\"kv\">{}</table></div>", method, rows));
                }
                Some(page)
            }
            _ => None,
        }
    }

    // ---------------------------------------------------------------- tabs

    pub fn open_tab(&mut self, url: &str, activate: bool) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let at = if self.tabs.is_empty() { 0 } else { self.active + 1 };
        self.tabs.insert(at, Tab::new(id, url));
        if !activate && at <= self.active && !self.tabs.is_empty() && self.tabs.len() > 1 {
            self.active += 1;
        }
        if activate {
            self.active = usize::MAX;
            self.switch_tab(at);
        }
        self.navigate(at, url, "GET", Vec::new(), String::new(), true, 0.0);
        self.session_dirty = true;
        at
    }

    pub fn switch_tab(&mut self, i: usize) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        if self.active < self.tabs.len() {
            self.commit_editor();
        }
        self.editor = None;
        self.menu = None;
        self.sel = Selection::default();
        self.active = i;
        let id = self.tabs[i].id;
        self.select(id);
        self.addr.set(&self.tabs[i].url.clone());
        self.addr_focus = false;
        if self.tabs[i].needs_load {
            self.tabs[i].needs_load = false;
            let (url, scroll) = (self.tabs[i].url.clone(), self.tabs[i].scroll);
            self.navigate(i, &url, "GET", Vec::new(), String::new(), false, scroll);
        } else {
            self.tabs[i].needs_layout = true;
        }
        self.session_dirty = true;
    }

    pub fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let id = self.tabs[i].id;
        self.engine.close_tab(id);
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            self.active = usize::MAX;
            self.open_tab("about:home", true);
            return;
        }
        let next = if i < self.active || self.active >= self.tabs.len() { self.active.saturating_sub(1) } else if i == self.active { i.min(self.tabs.len() - 1) } else { self.active };
        self.active = usize::MAX;
        self.switch_tab(next.min(self.tabs.len() - 1));
        self.session_dirty = true;
    }

    // ---------------------------------------------------------------- navigation

    #[allow(clippy::too_many_arguments)]
    pub fn navigate(&mut self, ti: usize, input: &str, method: &str, body: Vec<u8>, ctype: String, push: bool, scroll: f32) {
        let url = normalize_input(input);
        let view_source = url.starts_with("view-source:");
        let target = if view_source { url[12..].to_string() } else { url.clone() };
        // same-document fragment navigation
        {
            let t = &self.tabs[ti];
            if method == "GET" && !view_source && t.loaded && !t.holding {
                if let (Ok(a), Ok(b)) = (engine::url::Url::parse(&target), engine::url::Url::parse(&t.url)) {
                    if a.fragment.is_some() && a.without_fragment() == b.without_fragment() {
                        let frag = a.fragment.clone().unwrap_or_default();
                        let href = a.serialize();
                        let title = t.title.clone();
                        if push {
                            self.push_hist(ti, &href, &title);
                        }
                        let old = std::mem::replace(&mut self.tabs[ti].url, href.clone());
                        if ti == self.active {
                            self.addr.set(&href);
                            self.scroll_to_fragment(&frag);
                        }
                        if old != href {
                            self.js_send(ti, json!({"type": "hashchange", "url": href}).to_string());
                        }
                        return;
                    }
                }
            }
        }
        let tab = &mut self.tabs[ti];
        tab.load += 1;
        tab.nav_start = Instant::now();
        tab.loading = true;
        tab.status = format!("Loading {} …", target);
        let (id, load) = (tab.id, tab.load);
        if ti == self.active {
            self.addr.set(&url);
            self.editor = None;
            self.menu = None;
        }
        if target.starts_with("about:") {
            let res = match self.about_page(&target, method, &body) {
                Some(html) => Ok(Response { status: 200, content_type: "text/html; charset=utf-8".into(), final_url: if target.starts_with("about:settings?") { "about:settings".into() } else { target.clone() }, body: html.into_bytes() }),
                None => Err("Unknown about: page".to_string()),
            };
            self.on_doc(id, load, res, view_source, push, scroll, url);
            return;
        }
        let (sink, jar, m) = (self.sink.clone(), self.jar.clone(), method.to_string());
        let target2 = target.clone();
        std::thread::spawn(move || {
            let res = fetch::fetch(&target2, &m, &body, &ctype, &jar);
            sink(AppEvent::Doc { tab: id, load, res, view_source, push, scroll, target: url });
        });
    }

    fn push_hist(&mut self, ti: usize, url: &str, title: &str) {
        let t = &mut self.tabs[ti];
        if let Some(e) = t.hist.get_mut(t.idx) {
            e.scroll = t.scroll;
        }
        if !t.hist.is_empty() {
            t.hist.truncate(t.idx + 1);
        }
        let doc = t.doc_id;
        t.hist.push(HistEntry { url: url.into(), title: title.into(), scroll: 0.0, state: None, doc });
        if t.hist.len() > 100 {
            t.hist.remove(0);
        }
        t.idx = t.hist.len() - 1;
    }

    pub fn go(&mut self, delta: i32) {
        let ti = self.active;
        self.go_tab(ti, delta);
    }

    pub fn can_go(&self, delta: i32) -> bool {
        let t = self.tab();
        let i = t.idx as i32 + delta;
        i >= 0 && (i as usize) < t.hist.len()
    }

    pub fn reload(&mut self) {
        let ti = self.active;
        if self.tabs[ti].loading {
            self.stop();
            return;
        }
        let (u, s) = (self.tabs[ti].url.clone(), self.tabs[ti].scroll);
        self.navigate(ti, &u, "GET", Vec::new(), String::new(), false, s);
    }

    pub fn stop(&mut self) {
        let t = &mut self.tabs[self.active];
        t.load += 1;
        t.loading = false;
        if t.holding {
            t.holding = false;
            t.needs_layout = true;
        }
        t.status = "Stopped".into();
    }

    #[allow(clippy::too_many_arguments)]
    fn on_doc(&mut self, id: u32, load: u64, res: Result<Response, String>, view_source: bool, push: bool, scroll: f32, target: String) {
        let ti = match self.tab_idx(id) {
            Some(i) => i,
            None => return,
        };
        if self.tabs[ti].load != load {
            return;
        }
        let fetch_target = if view_source { target[12..].to_string() } else { target.clone() };
        let (body, ct, final_url, status) = match res {
            Ok(r) => (r.body, if view_source { "text/plain; charset=utf-8".into() } else { r.content_type }, r.final_url, r.status),
            Err(e) => {
                let html = format!(
                    "<!doctype html><title>Problem loading page</title><meta name=\"color-scheme\" content=\"light dark\"><style>body{{font-family:sans-serif;margin:40px;color:#333}}@media (prefers-color-scheme:dark){{body{{color:#ddd}}}}</style><h1 style=\"font-weight:normal;color:#b00\">Problem loading page</h1><p><b>{}</b></p><p><code>{}</code></p><p><a href=\"about:home\">Back to the start page</a></p>",
                    esc(&fetch_target),
                    esc(&e)
                );
                (html.into_bytes(), "text/html; charset=utf-8".to_string(), fetch_target.clone(), 0)
            }
        };
        let doc_url = if view_source { format!("view-source:{}", final_url) } else { final_url.clone() };
        let body_len = body.len();
        let nav_error = if status == 0 { "network error" } else { "" };
        self.select(id);
        self.engine.set_body(body, &ct);
        self.engine.scripting = self.js_allowed(&final_url) && !view_source && scripting::scriptable(&final_url);
        let info: Value = serde_json::from_str(&self.engine.load_document(&doc_url)).unwrap_or(Value::Null);
        if let Some(i) = self.tab_idx(self.tabs[self.active].id) {
            let aid = self.tabs[i].id;
            if aid != id {
                // keep the active tab selected for UI work
            }
        }
        let title = info["title"].as_str().unwrap_or(&doc_url).to_string();
        let shown = if view_source { target.clone() } else { final_url.clone() };
        {
            let t = &mut self.tabs[ti];
            t.url = shown.clone();
            t.title = title.clone();
            t.holding = true;
            t.loaded = true;
            t.pending_scroll = scroll;
            t.images.clear();
            t.css_pending = 0;
            t.css_done = false;
            t.fonts_pending = 0;
            t.font_block_over = false;
            t.hold_over = false;
            t.images_pending = 0;
            t.http_status = status;
            t.fragment = engine::url::Url::parse(&shown).ok().and_then(|u| u.fragment).unwrap_or_default();
            t.referrer = if push { t.hist.get(t.idx).map(|e| e.url.clone()).filter(|u| u.starts_with("http")).unwrap_or_default() } else { t.referrer.clone() };
            t.doc_id = load;
            t.js = None;
            t.js_stopped = None;
            t.console.clear();
            t.alert = None;
            t.network.clear();
            t.scripts.clear();
            t.dev_dirty = true;
            t.dev_scroll = 0.0;
            t.network.push(json!({"url": shown, "method": "GET", "status": status, "type": "document", "size": body_len, "ms": t.nav_start.elapsed().as_millis() as u64, "initiator": "navigation", "error": nav_error}));
        }
        self.engine.devtools_reset();
        if push {
            self.push_hist(ti, &shown, &title);
        } else {
            let t = &mut self.tabs[ti];
            if t.hist.is_empty() {
                t.hist.push(HistEntry { url: shown.clone(), title: title.clone(), scroll, state: None, doc: load });
                t.idx = 0;
            } else {
                let i = t.idx.min(t.hist.len() - 1);
                let state = if t.hist[i].url == shown { t.hist[i].state.clone() } else { None };
                t.hist[i] = HistEntry { url: shown.clone(), title: title.clone(), scroll, state, doc: load };
            }
        }
        self.record_visit(&shown, &title);
        if ti == self.active {
            self.addr.set(&shown);
            self.sel = Selection::default();
            self.hover_link.clear();
        }
        if !view_source {
            self.start_js(ti);
        }
        // sub-resources
        let empty = vec![];
        let resources = info["resources"].as_array().unwrap_or(&empty).clone();
        for r in &resources {
            let url = r["url"].as_str().unwrap_or("").to_string();
            match r["kind"].as_str() {
                Some("css") => {
                    self.tabs[ti].css_pending += 1;
                    self.fetch_css(id, load, r["id"].as_u64().unwrap_or(0) as usize, url);
                }
                Some("img") => self.fetch_image(ti, url),
                _ => {}
            }
        }
        self.timers.push((Instant::now() + HOLD_LIMIT, id, load, false));
        if self.tabs[ti].css_pending == 0 {
            self.css_complete(ti);
        }
        self.session_dirty = true;
        let aid = self.tabs[self.active].id;
        self.select(aid);
    }

    fn fetch_css(&self, id: u32, load: u64, slot: usize, url: String) {
        let (sink, jar) = (self.sink.clone(), self.jar.clone());
        let doc = self.tab_idx(id).map(|i| self.tabs[i].doc_id).unwrap_or(0);
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let res = fetch::fetch(&url, "GET", &[], "", &jar);
            sink(AppEvent::Net { tab: id, doc, entry: net_entry(&url, "GET", "stylesheet", &res, t0) });
            sink(AppEvent::Css { tab: id, load, slot, res });
        });
    }

    fn fetch_image(&mut self, ti: usize, url: String) {
        let t = &mut self.tabs[ti];
        t.images_pending += 1;
        let (id, load, doc) = (t.id, t.load, t.doc_id);
        let (sink, jar) = (self.sink.clone(), self.jar.clone());
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let raw = fetch::fetch(&url, "GET", &[], "", &jar);
            sink(AppEvent::Net { tab: id, doc, entry: net_entry(&url, "GET", "image", &raw, t0) });
            let res = raw.and_then(|r| {
                if r.status >= 400 {
                    return Err(format!("HTTP {}", r.status));
                }
                media::decode(&r.body, &r.content_type, &url)
            });
            sink(AppEvent::Img { tab: id, load, url, res });
        });
    }

    fn on_css(&mut self, id: u32, load: u64, slot: usize, res: Result<Response, String>) {
        let ti = match self.tab_idx(id) {
            Some(i) if self.tabs[i].load == load => i,
            _ => return,
        };
        if let Ok(r) = res {
            if r.status < 400 {
                self.select(id);
                let more: Value = serde_json::from_str(&self.engine.add_stylesheet(slot, &r.body, &r.content_type)).unwrap_or(Value::Null);
                if let Some(list) = more.as_array() {
                    for m in list {
                        self.tabs[ti].css_pending += 1;
                        self.fetch_css(id, load, m["id"].as_u64().unwrap_or(0) as usize, m["url"].as_str().unwrap_or("").to_string());
                    }
                }
                self.tabs[ti].needs_layout = true;
            }
        }
        let t = &mut self.tabs[ti];
        t.css_pending = t.css_pending.saturating_sub(1);
        if t.css_pending == 0 {
            self.css_complete(ti);
        }
        let aid = self.tabs[self.active].id;
        self.select(aid);
    }

    fn css_complete(&mut self, ti: usize) {
        let id = self.tabs[ti].id;
        let load = self.tabs[ti].load;
        self.tabs[ti].css_done = true;
        self.select(id);
        // web fonts
        let faces: Value = serde_json::from_str(&self.engine.font_faces_json()).unwrap_or(Value::Null);
        if let Some(list) = faces.as_array() {
            for f in list {
                let srcs = f["src"].as_array().cloned().unwrap_or_default();
                // TrueType/OpenType and WOFF are supported natively; WOFF2 is not
                let ok = |fmt: &str, u: &str| {
                    let l = u.to_ascii_lowercase();
                    if !fmt.is_empty() {
                        (fmt.contains("truetype") || fmt.contains("opentype") || fmt == "woff" || fmt.contains("ttf") || fmt.contains("otf")) && !fmt.contains("woff2")
                    } else {
                        !l.contains(".woff2") && !l.contains(".eot") && !l.contains(".svg")
                    }
                };
                let src = srcs.iter().find(|s| ok(s[1].as_str().unwrap_or(""), s[0].as_str().unwrap_or(""))).and_then(|s| s[0].as_str()).map(|s| s.to_string());
                if let Some(u) = src {
                    self.tabs[ti].fonts_pending += 1;
                    let (sink, jar) = (self.sink.clone(), self.jar.clone());
                    let (family, weight, style) = (f["family"].as_str().unwrap_or("").to_string(), f["weight"].as_str().unwrap_or("").to_string(), f["style"].as_str().unwrap_or("").to_string());
                    let doc = self.tabs[ti].doc_id;
                    std::thread::spawn(move || {
                        let t0 = Instant::now();
                        let raw = fetch::fetch(&u, "GET", &[], "", &jar);
                        sink(AppEvent::Net { tab: id, doc, entry: net_entry(&u, "GET", "font", &raw, t0) });
                        let res = raw.and_then(|r| if r.status < 400 { Ok(r.body) } else { Err(format!("HTTP {}", r.status)) });
                        sink(AppEvent::Font { tab: id, load, family, weight, style, res });
                    });
                }
            }
        }
        self.timers.push((Instant::now() + FONT_BLOCK, id, load, true));
        // background images from stylesheets
        let bgs: Value = serde_json::from_str(&self.engine.pending_bg_images()).unwrap_or(Value::Null);
        if let Some(list) = bgs.as_array() {
            for u in list {
                if let Some(u) = u.as_str() {
                    self.fetch_image(ti, u.to_string());
                }
            }
        }
        self.maybe_release(ti);
    }

    fn maybe_release(&mut self, ti: usize) {
        let t = &mut self.tabs[ti];
        if t.holding && t.css_done && (t.fonts_pending == 0 || t.font_block_over) && (t.js_ready || t.js.is_none() || t.font_block_over && t.css_pending == 0 && t.hold_over) {
            t.holding = false;
            t.needs_layout = true;
            t.scroll = t.pending_scroll;
            if ti == self.active && t.pending_scroll == 0.0 && !t.fragment.is_empty() {
                let f = t.fragment.clone();
                self.relayout();
                self.scroll_to_fragment(&f);
            }
        }
        self.check_done(ti);
    }

    fn check_done(&mut self, ti: usize) {
        let t = &mut self.tabs[ti];
        if t.loading && !t.holding && t.css_pending == 0 && t.fonts_pending == 0 && t.images_pending == 0 {
            t.loading = false;
            if t.js.is_some() {
                self.js_send(ti, "{\"type\":\"images\",\"list\":[],\"all\":true}".into());
            }
            let t = &mut self.tabs[ti];
            t.status = if t.http_status >= 400 { format!("HTTP {}", t.http_status) } else { "Done".into() };
        } else if t.loading && !t.holding {
            t.status = "Loading images…".into();
        }
    }

    fn on_img(&mut self, id: u32, load: u64, url: String, res: Result<media::DecodeResult, String>) {
        let ti = match self.tab_idx(id) {
            Some(i) if self.tabs[i].load == load => i,
            _ => return,
        };
        self.select(id);
        let note = match &res {
            Ok(d) => json!([url, true, d.w, d.h]),
            Err(_) => json!([url, false, 0, 0]),
        };
        let state = match res {
            Ok(d) => {
                let st = if d.ratio_only { ImgState::RatioOnly(d.w, d.h) } else { ImgState::Loaded(d.w.max(1.0), d.h.max(1.0)) };
                self.tabs[ti].images.insert(url.clone(), ImageEntry::new(d.data));
                st
            }
            Err(_) => ImgState::Failed,
        };
        if let Some(p) = self.engine.page.as_mut() {
            p.images.insert(url, state);
        }
        let t = &mut self.tabs[ti];
        t.images_pending = t.images_pending.saturating_sub(1);
        t.needs_layout = true;
        let all = t.images_pending == 0;
        self.js_send(ti, json!({"type": "images", "list": [note], "all": all}).to_string());
        self.check_done(ti);
        let aid = self.tabs[self.active].id;
        self.select(aid);
    }

    fn on_font(&mut self, id: u32, load: u64, family: String, weight: String, style: String, res: Result<Vec<u8>, String>) {
        let ti = match self.tab_idx(id) {
            Some(i) if self.tabs[i].load == load => i,
            _ => return,
        };
        if let Ok(bytes) = res {
            if fonts().add_web_font(&family, &weight, &style, bytes) {
                self.engine.fonts_changed();
                for t in self.tabs.iter_mut() {
                    t.needs_layout = true;
                }
            }
        }
        let t = &mut self.tabs[ti];
        t.fonts_pending = t.fonts_pending.saturating_sub(1);
        self.maybe_release(ti);
    }

    pub fn handle(&mut self, e: AppEvent) {
        match e {
            AppEvent::Doc { tab, load, res, view_source, push, scroll, target } => self.on_doc(tab, load, res, view_source, push, scroll, target),
            AppEvent::Css { tab, load, slot, res } => self.on_css(tab, load, slot, res),
            AppEvent::Img { tab, load, url, res } => self.on_img(tab, load, url, res),
            AppEvent::Font { tab, load, family, weight, style, res } => self.on_font(tab, load, family, weight, style, res),
            AppEvent::Js { tab, load, msg } => self.on_js(tab, load, msg),
            AppEvent::JsDead { tab, load, reason } => self.on_js_dead(tab, load, reason),
            AppEvent::ToJs { tab, load, msg } => {
                if let Some(ti) = self.tab_idx(tab) {
                    if self.tabs[ti].doc_id == load {
                        self.js_send(ti, msg);
                    }
                }
            }
            AppEvent::Net { tab, doc, entry } => {
                if let Some(ti) = self.tab_idx(tab) {
                    if self.tabs[ti].doc_id == doc {
                        let t = &mut self.tabs[ti];
                        if t.network.len() < 2000 {
                            t.network.push(entry);
                        }
                        t.dev_dirty = t.dev_open;
                    }
                }
            }
            AppEvent::ScriptSrc { tab, doc, url, text } => {
                if let Some(ti) = self.tab_idx(tab) {
                    let t = &mut self.tabs[ti];
                    if t.doc_id == doc && t.scripts.iter().map(|s| s.1.len()).sum::<usize>() < 20 << 20 {
                        t.scripts.push((url, text));
                    }
                }
            }
            AppEvent::FetchDone { tab } => {
                if let Some(ti) = self.tab_idx(tab) {
                    self.tabs[ti].js_inflight = self.tabs[ti].js_inflight.saturating_sub(1);
                }
            }
            AppEvent::Timer { tab, load, font_block } => {
                if let Some(ti) = self.tab_idx(tab) {
                    if self.tabs[ti].load == load {
                        if font_block {
                            self.tabs[ti].font_block_over = true;
                        } else {
                            // hold limit: show whatever we have
                            self.tabs[ti].css_done = true;
                            self.tabs[ti].font_block_over = true;
                            self.tabs[ti].hold_over = true;
                        }
                        self.maybe_release(ti);
                    }
                }
            }
        }
    }

    /// Fire due timers; returns the next deadline.
    pub fn poll_timers(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let due: Vec<_> = self.timers.iter().filter(|t| t.0 <= now).cloned().collect();
        self.timers_fired = !due.is_empty();
        self.timers.retain(|t| t.0 > now);
        for (_, tab, load, fb) in due {
            self.handle(AppEvent::Timer { tab, load, font_block: fb });
        }
        if self.session_dirty {
            self.save_session();
        }
        self.timers.iter().map(|t| t.0).min()
    }

    pub fn busy(&self) -> bool {
        self.tabs.iter().any(|t| t.loading)
    }

    // ---------------------------------------------------------------- layout

    pub fn relayout(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        let ti = self.active;
        if self.tabs[ti].holding {
            return;
        }
        let id = self.tabs[ti].id;
        self.select(id);
        self.engine.dark = self.dark;
        let t0 = Instant::now();
        let w = (self.width - 0.0).max(100.0);
        let h = self.engine.layout(w, self.view_h());
        let vh = self.view_h();
        let t = &mut self.tabs[ti];
        t.layout_ms = t0.elapsed().as_secs_f32() * 1000.0;
        t.doc_h = h;
        t.needs_layout = false;
        if let Some(out) = self.engine.page.as_ref().and_then(|p| p.out.as_ref()) {
            t.bg = out.canvas_bg;
        }
        self.sel.runs = None;
        self.find.stale = true;
        let max = (t.doc_h - vh).max(0.0);
        if t.scroll > max {
            t.scroll = max;
        }
        // keep the in-page editor on its control (scripts may have moved it)
        if let Some(node) = self.editor.as_ref().map(|e| e.node) {
            let c: Value = serde_json::from_str(&self.engine.control_for_node(node)).unwrap_or(Value::Null);
            if let (Some(ed), Some(x)) = (self.editor.as_mut(), c["x"].as_f64()) {
                ed.rect = (x as f32, c["y"].as_f64().unwrap_or(0.0) as f32, c["w"].as_f64().unwrap_or(0.0) as f32, c["h"].as_f64().unwrap_or(0.0) as f32);
            } else {
                self.editor = None; // the control is gone
            }
        }
        self.js_layout(ti);
        // inline <svg> discovered during layout
        let more: Value = serde_json::from_str(&self.engine.pending_bg_images()).unwrap_or(Value::Null);
        if let Some(list) = more.as_array() {
            for u in list {
                if let Some(u) = u.as_str() {
                    self.fetch_image(ti, u.to_string());
                }
            }
        }
    }

    pub fn ensure_layout(&mut self) {
        if !self.tabs.is_empty() && self.tabs[self.active].needs_layout {
            self.relayout();
        }
    }

    pub fn set_scroll(&mut self, y: f32) {
        let max = (self.tab().doc_h - self.view_h()).max(0.0);
        let t = &mut self.tabs[self.active];
        let old = t.scroll;
        t.scroll = y.clamp(0.0, max);
        self.menu = None;
        if (old - self.tabs[self.active].scroll).abs() > 0.5 {
            let y = self.tabs[self.active].scroll;
            self.js_send(self.active, json!({"type": "scroll", "y": y}).to_string());
        }
    }

    pub fn scroll_to_fragment(&mut self, frag: &str) {
        let y = self.engine.anchor_y(frag);
        if y >= 0.0 {
            self.set_scroll(y);
        }
    }

    // ---------------------------------------------------------------- page interaction

    pub fn doc_point(&self, x: f32, y: f32) -> (f32, f32) {
        (x, y - CONTENT_Y + self.tab().scroll)
    }

    pub fn hit(&self, x: f32, y: f32) -> Value {
        let (dx, dy) = self.doc_point(x, y);
        serde_json::from_str(&self.engine.hit_test(dx, dy)).unwrap_or(Value::Null)
    }

    pub fn click_page(&mut self, x: f32, y: f32, new_tab: bool) {
        let hit = self.hit(x, y);
        self.last_input = Instant::now();
        self.popup_used = false;
        let ti = self.active;
        if self.js_alive(ti) && !(new_tab && self.mods == (false, false, false, false)) {
            // the page's scripts see the click; the runtime performs the
            // default action (link, submit, checkbox) unless it is cancelled
            let (dx, dy) = self.doc_point(x, y);
            let node = self.engine.node_at(dx, dy);
            let (c, s, a, m) = self.mods;
            self.js_event(ti, json!({"kind": "click", "target": node, "x": dx, "y": dy, "button": 0, "ctrl": c || new_tab, "shift": s, "alt": a, "meta": m}));
            // text fields and selects open immediately (focus is not cancelable)
            if let Some(n) = hit["control"].as_u64() {
                let kind = hit["kind"].as_str().unwrap_or("");
                if matches!(kind, "text" | "password" | "textarea" | "select") {
                    self.open_control(&hit, n as usize);
                }
            }
            return;
        }
        if let Some(link) = hit["link"].as_str() {
            let link = link.to_string();
            if link.to_ascii_lowercase().starts_with("javascript:") {
                self.tabs[self.active].status = "JavaScript is not supported".into();
            } else if new_tab {
                self.open_tab(&link, false);
            } else {
                let ti = self.active;
                self.navigate(ti, &link, "GET", Vec::new(), String::new(), true, 0.0);
            }
            return;
        }
        if let Some(node) = hit["control"].as_u64() {
            let node = node as usize;
            let kind = hit["kind"].as_str().unwrap_or("").to_string();
            let rect = (hit["x"].as_f64().unwrap_or(0.0) as f32, hit["y"].as_f64().unwrap_or(0.0) as f32, hit["w"].as_f64().unwrap_or(0.0) as f32, hit["h"].as_f64().unwrap_or(0.0) as f32);
            match kind.as_str() {
                "checkbox" | "radio" => {
                    self.engine.toggle(node);
                    self.tabs[self.active].needs_layout = true;
                }
                "submit" => self.submit(node),
                "text" | "password" | "textarea" | "select" => {
                    let _ = (kind, rect);
                    self.open_control(&hit, node);
                }
                _ => {}
            }
        }
    }

    /// Open the in-page editor for a text control, or the popup for a select.
    fn open_control(&mut self, hit: &Value, node: usize) {
        let kind = hit["kind"].as_str().unwrap_or("").to_string();
        let rect = (hit["x"].as_f64().unwrap_or(0.0) as f32, hit["y"].as_f64().unwrap_or(0.0) as f32, hit["w"].as_f64().unwrap_or(0.0) as f32, hit["h"].as_f64().unwrap_or(0.0) as f32);
        if kind == "select" {
            let items = hit["options"]
                .as_array()
                .map(|o| o.iter().map(|op| (op[1].as_str().unwrap_or("").to_string(), Some(Action::SelectOption(node, op[0].as_str().unwrap_or("").to_string())))).collect())
                .unwrap_or_default();
            let sy = rect.1 + rect.3 - self.tab().scroll + CONTENT_Y;
            self.menu = Some(Menu { x: rect.0, y: sy, items });
            return;
        }
        if self.editor.as_ref().map(|e| e.node == node).unwrap_or(false) {
            return;
        }
        self.commit_editor();
        let mut field = TextField::default();
        field.set(hit["value"].as_str().unwrap_or(""));
        self.editor = Some(Editor { node, kind, rect, field });
        self.addr_focus = false;
        let ti = self.active;
        self.js_event(ti, json!({"kind": "focus", "target": node}));
    }

    /// The in-page editor's text changed: keep the engine and the page's scripts in sync.
    pub fn editor_changed(&mut self) {
        let ti = self.active;
        if let Some(ed) = &self.editor {
            let (node, text) = (ed.node, ed.field.text.clone());
            self.engine.set_value(node, &text);
            self.tabs[ti].needs_layout = true;
            self.js_event(ti, json!({"kind": "input", "target": node, "value": text}));
        }
    }

    pub fn submit(&mut self, node: usize) {
        self.commit_editor();
        let s: Value = serde_json::from_str(&self.engine.submit(node)).unwrap_or(Value::Null);
        if let Some(url) = s["url"].as_str() {
            let ti = self.active;
            if s["method"] == "POST" {
                self.navigate(ti, url, "POST", s["body"].as_str().unwrap_or("").as_bytes().to_vec(), s["enctype"].as_str().unwrap_or("").to_string(), true, 0.0);
            } else {
                self.navigate(ti, url, "GET", Vec::new(), String::new(), true, 0.0);
            }
        }
    }

    pub fn commit_editor(&mut self) {
        if let Some(ed) = self.editor.take() {
            if ed.kind == "password" || ed.kind == "text" || ed.kind == "textarea" {
                self.engine.set_value(ed.node, &ed.field.text);
                if let Some(t) = self.tabs.get_mut(self.active) {
                    t.needs_layout = true;
                }
                let ti = self.active;
                self.js_event(ti, json!({"kind": "change", "target": ed.node}));
                self.js_event(ti, json!({"kind": "blur", "target": ed.node}));
            }
        }
    }

    pub fn hover(&mut self, x: f32, y: f32) -> &'static str {
        if self.tabs.is_empty() || self.tab().holding || y < CONTENT_Y || y > self.height - STATUS_H {
            self.hover_link.clear();
            return "default";
        }
        let (dx, dy) = self.doc_point(x, y);
        let hit = self.hit(x, y);
        self.hover_link = hit["link"].as_str().unwrap_or("").to_string();
        let ti = self.active;
        if self.js_alive(ti) {
            let node = self.engine.node_at(dx, dy);
            let from = self.tabs[ti].hover_node;
            if node != from {
                self.tabs[ti].hover_node = node;
                self.js_event(ti, json!({"kind": "mouseover", "target": node, "from": from, "x": dx, "y": dy}));
            }
        }
        if self.engine.hover_at(dx, dy) && self.tab().layout_ms < 60.0 {
            self.tabs[self.active].needs_layout = true;
        }
        if let Some(k) = hit["kind"].as_str() {
            return if matches!(k, "text" | "password" | "textarea") { "text" } else { "pointer" };
        }
        if !self.hover_link.is_empty() {
            return "pointer";
        }
        if self.char_at(dx, dy, true).is_some() {
            return "text";
        }
        "default"
    }

    // ---------------------------------------------------------------- selection

    pub fn runs(&mut self) -> &Vec<Run> {
        if self.sel.runs.is_none() {
            let mut v = Vec::new();
            if let Some(out) = self.engine.page.as_ref().and_then(|p| p.out.as_ref()) {
                for c in &out.dl {
                    if let Cmd::Text { x, y, w, font, text, ls, .. } = c {
                        v.push(Run { x: *x, y: *y, w: *w, font: font.clone(), text: text.clone(), ls: *ls, fs: crate::fonts::parse_spec(font).size });
                    }
                }
            }
            self.sel.runs = Some(v);
        }
        self.sel.runs.as_ref().unwrap()
    }

    /// Character boundaries of a run in CSS px from its start.
    fn run_offsets(r: &Run) -> Vec<(usize, f32)> {
        let mut f = fonts();
        let (glyphs, w) = f.shape(&r.font, &r.text, r.ls);
        let mut v: Vec<(usize, f32)> = r.text.char_indices().zip(glyphs.iter()).map(|((i, _), g)| (i, g.x)).collect();
        v.push((r.text.len(), w));
        v
    }

    pub fn char_at(&mut self, x: f32, y: f32, strict: bool) -> Option<(usize, usize)> {
        let runs = self.runs().clone();
        let mut best = None;
        let mut best_d = f32::MAX;
        for (i, r) in runs.iter().enumerate() {
            let (t, b) = (r.y - r.fs * 0.95, r.y + r.fs * 0.3);
            let dy = if y < t { t - y } else if y > b { y - b } else { 0.0 };
            let dx = if x < r.x { r.x - x } else if x > r.x + r.w { x - r.x - r.w } else { 0.0 };
            if strict && (dx > 0.0 || dy > 0.0) {
                continue;
            }
            let d = dy * 1000.0 + dx;
            if d < best_d {
                best_d = d;
                best = Some(i);
            }
        }
        let i = best?;
        let r = &runs[i];
        let offs = Self::run_offsets(r);
        let rel = x - r.x;
        for k in 0..offs.len() - 1 {
            if rel < (offs[k].1 + offs[k + 1].1) / 2.0 {
                return Some((i, offs[k].0));
            }
        }
        Some((i, r.text.len()))
    }

    pub fn sel_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, f) = (self.sel.anchor?, self.sel.focus?);
        if a == f {
            return None;
        }
        Some(if a < f { (a, f) } else { (f, a) })
    }

    pub fn selected_text(&mut self) -> String {
        let ((sr, so), (er, eo)) = match self.sel_range() {
            Some(r) => r,
            None => return String::new(),
        };
        let runs = self.runs().clone();
        let mut out = String::new();
        let mut prev: Option<&Run> = None;
        for i in sr..=er.min(runs.len().saturating_sub(1)) {
            let r = &runs[i];
            let a = if i == sr { so.min(r.text.len()) } else { 0 };
            let b = if i == er { eo.min(r.text.len()) } else { r.text.len() };
            if let Some(p) = prev {
                if (r.y - p.y).abs() > p.fs * 0.5 {
                    out.push('\n');
                } else if r.x > p.x + p.w + 1.0 {
                    out.push(' ');
                }
            }
            if a <= b && r.text.is_char_boundary(a) && r.text.is_char_boundary(b) {
                out.push_str(&r.text[a..b]);
            }
            prev = Some(r);
        }
        out
    }

    pub fn select_word(&mut self, p: (usize, usize)) {
        let t = self.runs()[p.0].text.clone();
        let is_w = |c: char| c.is_alphanumeric() || c == '_' || c == '\'' || c == '-';
        let mut a = p.1.min(t.len());
        let mut b = a;
        while a > 0 {
            let c = t[..a].chars().last().unwrap();
            if !is_w(c) {
                break;
            }
            a -= c.len_utf8();
        }
        while b < t.len() {
            let c = t[b..].chars().next().unwrap();
            if !is_w(c) {
                break;
            }
            b += c.len_utf8();
        }
        self.sel.anchor = Some((p.0, a));
        self.sel.focus = Some((p.0, b));
    }

    pub fn select_line(&mut self, p: (usize, usize)) {
        let runs = self.runs().clone();
        let y = runs[p.0].y;
        let mut a = p.0;
        let mut b = p.0;
        while a > 0 && (runs[a - 1].y - y).abs() < 1.0 {
            a -= 1;
        }
        while b + 1 < runs.len() && (runs[b + 1].y - y).abs() < 1.0 {
            b += 1;
        }
        self.sel.anchor = Some((a, 0));
        self.sel.focus = Some((b, runs[b].text.len()));
    }

    pub fn select_all(&mut self) {
        let n = self.runs().len();
        if n > 0 {
            let last = self.runs()[n - 1].text.len();
            self.sel.anchor = Some((0, 0));
            self.sel.focus = Some((n - 1, last));
        }
    }

    pub fn copy(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(c) = self.clipboard.as_mut() {
            let _ = c.set_text(text.to_string());
        }
        let n = text.chars().count();
        self.tabs[self.active].status = if n > 60 { format!("Copied {} characters", n) } else { format!("Copied “{}”", text) };
    }

    pub fn paste(&mut self) -> String {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default()
    }

    // ---------------------------------------------------------------- menus

    pub fn context_menu(&mut self, x: f32, y: f32) {
        let hit = if y >= CONTENT_Y { self.hit(x, y) } else { Value::Null };
        let mut items: Vec<(String, Option<Action>)> = Vec::new();
        if let Some(l) = hit["link"].as_str() {
            items.push(("Open link".into(), Some(Action::OpenLink(l.into()))));
            items.push(("Open link in new tab".into(), Some(Action::OpenLinkNewTab(l.into()))));
            items.push(("Copy link address".into(), Some(Action::Copy(l.into()))));
            items.push(("-".into(), None));
        }
        let t = self.selected_text();
        if !t.is_empty() {
            items.push(("Copy".into(), Some(Action::Copy(t))));
            items.push(("-".into(), None));
        }
        items.push(("Back".into(), if self.can_go(-1) { Some(Action::Back) } else { None }));
        items.push(("Forward".into(), if self.can_go(1) { Some(Action::Forward) } else { None }));
        items.push(("Reload".into(), Some(Action::Reload)));
        items.push(("-".into(), None));
        items.push(("Select all".into(), Some(Action::SelectAll)));
        items.push(("View page source".into(), Some(Action::ViewSource)));
        items.push(("History".into(), Some(Action::History)));
        items.push(("Save page as…".into(), Some(Action::SavePage)));
        items.push(("-".into(), None));
        if y >= CONTENT_Y {
            items.push(("Inspect element".into(), Some(Action::Inspect(x, y))));
        }
        let n = self.tab().console.iter().filter(|l| l.starts_with("[error]")).count();
        items.push((if n > 0 { format!("JavaScript console ({} errors)", n) } else { "JavaScript console".into() }, Some(Action::Console)));
        match self.js_state(self.active) {
            JsState::Running => items.push(("Pause JavaScript (F8)".into(), Some(Action::PauseJs))),
            JsState::Paused => items.push(("Resume JavaScript (F8)".into(), Some(Action::ResumeJs))),
            _ => {}
        }
        items.push((if self.js_enabled { "Disable JavaScript".into() } else { "Enable JavaScript".into() }, Some(Action::ToggleJs)));
        self.menu = Some(Menu { x, y, items });
    }

    pub fn tab_menu(&mut self, x: f32, y: f32, i: usize) {
        self.menu = Some(Menu { x, y, items: vec![("New tab".into(), Some(Action::NewTab)), ("Close tab".into(), Some(Action::CloseTab(i)))] });
    }

    pub fn run_action(&mut self, a: Action) {
        let ti = self.active;
        match a {
            Action::OpenLink(u) => self.navigate(ti, &u, "GET", Vec::new(), String::new(), true, 0.0),
            Action::OpenLinkNewTab(u) => {
                self.open_tab(&u, false);
            }
            Action::Copy(t) => self.copy(&t),
            Action::Back => self.go(-1),
            Action::Forward => self.go(1),
            Action::Reload => self.reload(),
            Action::SelectAll => self.select_all(),
            Action::ViewSource => {
                let u = format!("view-source:{}", self.tab().url);
                self.open_tab(&u, true);
            }
            Action::History => {
                self.open_tab("about:history", true);
            }
            Action::NewTab => {
                self.open_tab("about:home", true);
                self.addr_focus = true;
                self.addr.select_all();
            }
            Action::CloseTab(i) => self.close_tab(i),
            Action::SelectOption(node, v) => {
                self.engine.set_value(node, &v);
                self.tabs[ti].needs_layout = true;
                self.js_event(ti, json!({"kind": "input", "target": node, "value": v}));
            }
            Action::Console => self.open_devtools("console"),
            Action::Find => self.open_find(),
            Action::Pick => {
                self.open_devtools("");
                self.picking = true;
            }
            Action::Shortcuts => {
                self.open_tab("about:shortcuts", true);
            }
            Action::Settings => {
                // reuse an open settings tab
                match self.tabs.iter().position(|t| t.url.starts_with("about:settings")) {
                    Some(i) => {
                        self.switch_tab(i);
                        self.navigate(i, "about:settings", "GET", Vec::new(), String::new(), false, 0.0);
                    }
                    None => {
                        self.open_tab("about:settings", true);
                    }
                }
            }
            Action::Quit => {
                self.save_session();
                self.quit = true;
            }
            Action::Devtools(p) => self.open_devtools(&p),
            Action::Inspect(x, y) => self.inspect_at(x, y),
            Action::PauseJs => self.pause_js(ti),
            Action::ResumeJs => self.resume_js(ti),
            Action::StopJs => self.stop_js(ti),
            Action::BlockSite => self.set_site_blocked(ti, true),
            Action::UnblockSite => self.set_site_blocked(ti, false),
            Action::ToggleJs => {
                self.js_enabled = !self.js_enabled;
                self.session_dirty = true;
                self.tabs[ti].status = if self.js_enabled { "JavaScript enabled".into() } else { "JavaScript disabled".into() };
                let (u, sc) = (self.tabs[ti].url.clone(), self.tabs[ti].scroll);
                self.navigate(ti, &u, "GET", Vec::new(), String::new(), false, sc);
            }
            Action::SavePage => {
                let src = self.engine.page.as_ref().map(|p| p.source.clone()).unwrap_or_default();
                let name = self.tab().url.split(['?', '#']).next().unwrap_or("").rsplit('/').find(|s| !s.is_empty()).unwrap_or("page").replace(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-' || c == '_'), "_");
                let name = if name.contains('.') && !name.contains(':') { name } else { format!("{}.html", name.trim_start_matches("about_").trim_start_matches("about")) };
                let dir = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).map(|h| std::path::Path::new(&h).join("Downloads")).unwrap_or_else(|_| ".".into());
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join(&name);
                self.tabs[ti].status = match std::fs::write(&path, src) {
                    Ok(_) => format!("Saved to {}", path.display()),
                    Err(e) => format!("Could not save: {}", e),
                };
            }
        }
    }

    // ---------------------------------------------------------------- drawing

    fn theme(&self) -> Theme {
        if self.dark {
            Theme { strip: rgb(0x191817), chrome: rgb(0x232220), line: rgb(0x3b3936), ink: rgb(0xecebe8), muted: rgb(0xa29e97), accent: rgb(0xfb923c), field: rgb(0x171615), menu: rgb(0x2b2a27), disabled: rgb(0x5d5a55) }
        } else {
            Theme { strip: rgb(0xe4e2de), chrome: rgb(0xf1f0ee), line: rgb(0xd6d3ce), ink: rgb(0x22211f), muted: rgb(0x6f6b65), accent: rgb(0xc2410c), field: rgb(0xffffff), menu: rgb(0xffffff), disabled: rgb(0xb5b1aa) }
        }
    }

    pub fn tab_rects(&self) -> Vec<(f32, f32)> {
        let n = self.tabs.len().max(1) as f32;
        let w = ((self.width - 60.0) / n).clamp(60.0, 220.0);
        (0..self.tabs.len()).map(|i| (8.0 + i as f32 * (w + 2.0), w)).collect()
    }

    pub fn newtab_x(&self) -> f32 {
        self.tab_rects().last().map(|(x, w)| x + w + 6.0).unwrap_or(8.0)
    }

    pub const BTN: [(f32, &'static str); 4] = [(60.0, "←"), (94.0, "→"), (128.0, "↻"), (162.0, "⌂")];
    pub const ADDR_X: f32 = 200.0;

    pub fn addr_rect(&self) -> (f32, f32, f32, f32) {
        (Self::ADDR_X, TAB_H + 6.0, self.width - Self::ADDR_X - 50.0, 32.0)
    }

    fn ellipsize(font: &str, text: &str, max: f32) -> String {
        let mut f = fonts();
        if f.measure(font, text) <= max {
            return text.to_string();
        }
        let mut s: String = text.chars().collect();
        while !s.is_empty() && f.measure(font, &format!("{}…", s)) > max {
            s.pop();
        }
        format!("{}…", s)
    }

    /// Draw the whole window into `pix` (physical pixels at `scale`).
    pub fn render(&mut self, pix: &mut Pixmap, scale: f32) -> bool {
        self.ensure_layout();
        let th = self.theme();
        let (w, h) = (self.width, self.height);
        pix.fill(paint::skia_color(th.chrome));
        let mut animated = false;
        // ---- page content
        if !self.tabs.is_empty() {
            let (scroll, holding, bg) = { let t = self.tab(); (t.scroll, t.holding, t.bg) };
            let view_h = self.view_h();
            if !holding {
                let ti = self.active;
                let id = self.tabs[ti].id;
                self.select(id);
                let sel = self.sel_range();
                let runs = if sel.is_some() { Some(self.runs().clone()) } else { None };
                let mut cv = Canvas::new(pix, scale);
                cv.push_clip(0.0, CONTENT_Y, w, view_h);
                cv.fill_rect(0.0, CONTENT_Y, w, view_h, bg, 0.0);
                cv.oy = (CONTENT_Y - scroll) * scale;
                if let Some(out) = self.engine.page.as_ref().and_then(|p| p.out.as_ref()) {
                    let mut f = fonts();
                    animated = paint::paint_page(&mut cv, &mut f, &out.dl, &self.tabs[ti].images, (0.0, scroll, w, scroll + view_h));
                }
                // find-in-page matches
                for (x, y, w2, h2, cur) in self.find_rects(scroll, scroll + view_h) {
                    let c = if cur { Color { r: 255, g: 150, b: 50, a: 170 } } else { Color { r: 255, g: 222, b: 60, a: 140 } };
                    cv.fill_rect(x, y, w2, h2, c, 2.0);
                }
                // selection highlight
                if let (Some(((sr, so), (er, eo))), Some(runs)) = (sel, runs) {
                    for i in sr..=er.min(runs.len().saturating_sub(1)) {
                        let r = &runs[i];
                        if r.y + r.fs < scroll || r.y - r.fs > scroll + view_h {
                            continue;
                        }
                        let offs = Self::run_offsets(r);
                        let a = if i == sr { so } else { 0 };
                        let b = if i == er { eo } else { r.text.len() };
                        let xa = offs.iter().find(|o| o.0 >= a).map(|o| o.1).unwrap_or(r.w);
                        let xb = offs.iter().find(|o| o.0 >= b).map(|o| o.1).unwrap_or(r.w);
                        cv.fill_rect(r.x + xa, r.y - r.fs * 0.95, (xb - xa).max(1.0), r.fs * 1.25, Color { r: 56, g: 132, b: 255, a: 90 }, 0.0);
                    }
                }
                // form field editor
                if let Some(ed) = &self.editor {
                    let (x, y, ew, eh) = ed.rect;
                    cv.fill_rect(x, y, ew, eh, th.field, 2.0);
                    cv.border(x, y, ew, eh, [2.0; 4], [th.accent; 4], [engine::style::BorderStyle::Solid; 4], 2.0);
                    let shown = if ed.kind == "password" { "•".repeat(ed.field.text.chars().count()) } else { ed.field.text.clone() };
                    let mut f = fonts();
                    let font = "13.33px sans-serif";
                    let lines: Vec<&str> = shown.split('\n').collect();
                    let mut yy = y + 4.0 + 12.0;
                    for l in &lines {
                        cv.text(&mut f, font, x + 5.0, yy, l, th.ink, 0.0);
                        yy += 16.0;
                    }
                    let before = &shown[..ed.field.cursor.min(shown.len())];
                    let line_i = before.matches('\n').count();
                    let last = before.rsplit('\n').next().unwrap_or("");
                    let cx = x + 5.0 + f.measure(font, last);
                    drop(f);
                    let cy = if ed.kind == "textarea" { y + 4.0 + line_i as f32 * 16.0 } else { y + (eh - 16.0) / 2.0 };
                    cv.fill_rect(cx, cy, 1.0, 16.0, th.ink, 0.0);
                }
                cv.oy = 0.0;
                // scrollbar
                let t = self.tab();
                if t.doc_h > view_h + 1.0 {
                    let track = view_h - 4.0;
                    let thumb = (track * view_h / t.doc_h).max(30.0);
                    let pos = (track - thumb) * (scroll / (t.doc_h - view_h).max(1.0));
                    cv.fill_rect(w - SCROLLBAR_W, CONTENT_Y + 2.0 + pos, SCROLLBAR_W - 3.0, thumb, Color { r: 128, g: 128, b: 128, a: 150 }, 4.0);
                }
                cv.pop_clip();
                // page dialogs (alert/confirm/prompt) and script errors: a bar in the
                // browser's own colours, outside the page's control
                if let Some(text) = self.tabs[ti].alert.clone() {
                    let mut f = fonts();
                    let bar = Color { r: 255, g: 243, b: 205, a: 255 };
                    cv.fill_rect(0.0, CONTENT_Y, w, ALERT_H, if self.dark { rgb(0x3a3220) } else { bar }, 0.0);
                    cv.fill_rect(0.0, CONTENT_Y + ALERT_H - 1.0, w, 1.0, th.line, 0.0);
                    drop(f);
                    let shown = Self::ellipsize(UI_FONT, &text, w - 70.0);
                    f = fonts();
                    cv.text(&mut f, UI_FONT, 14.0, CONTENT_Y + 20.0, &shown, th.ink, 0.0);
                    cv.text(&mut f, "15px system-ui", w - 28.0, CONTENT_Y + 21.0, "×", th.muted, 0.0);
                }
            }
        }
        if !self.tabs.is_empty() && !self.tab().holding {
            let mut cv = Canvas::new(pix, scale);
            self.paint_highlight(&mut cv);
        }
        {
            let mut cv = Canvas::new(pix, scale);
            self.paint_pane(&mut cv, th.line, th.ink, th.muted, th.field, th.accent);
        }
        let mut cv = Canvas::new(pix, scale);
        let mut f = fonts();
        // ---- tab strip
        cv.fill_rect(0.0, 0.0, w, TAB_H, th.strip, 0.0);
        for (i, (x, tw)) in self.tab_rects().into_iter().enumerate() {
            let t = &self.tabs[i];
            let active = i == self.active;
            if active {
                cv.fill_rect(x, 6.0, tw, TAB_H - 6.0 + 4.0, th.chrome, 8.0);
                cv.fill_rect(x, TAB_H - 6.0, tw, 6.0, th.chrome, 0.0);
            }
            let prefix = if t.loading { "◌ " } else { "" };
            drop(f);
            let title = Self::ellipsize("12.5px system-ui", &format!("{}{}", prefix, if t.title.is_empty() { &t.url } else { &t.title }), tw - 40.0);
            f = fonts();
            cv.text(&mut f, "12.5px system-ui", x + 12.0, 25.0, &title, if active { th.ink } else { th.muted }, 0.0);
            cv.text(&mut f, "15px system-ui", x + tw - 22.0, 26.0, "×", th.muted, 0.0);
        }
        cv.text(&mut f, "18px system-ui", self.newtab_x() + 8.0, 27.0, "+", th.muted, 0.0);
        // ---- toolbar
        cv.fill_rect(0.0, TAB_H, w, BAR_H, th.chrome, 0.0);
        cv.fill_rect(0.0, CONTENT_Y - 1.0, w, 1.0, th.line, 0.0);
        cv.text(&mut f, "600 13px system-ui", 12.0, TAB_H + 27.0, "◆ rwb", th.accent, 0.0);
        let loading = !self.tabs.is_empty() && self.tab().loading;
        for (k, (bx, label)) in Self::BTN.iter().enumerate() {
            let enabled = match k {
                0 => self.can_go(-1),
                1 => self.can_go(1),
                _ => true,
            };
            let label = if k == 2 && loading { "✕" } else { label };
            cv.text(&mut f, "17px system-ui", bx + 7.0, TAB_H + 28.0, label, if enabled { th.ink } else { th.disabled }, 0.0);
        }
        let (ax, ay, aw, ah) = self.addr_rect();
        cv.fill_rect(ax, ay, aw, ah, th.field, 8.0);
        cv.border(ax, ay, aw, ah, [1.0; 4], [if self.addr_focus { th.accent } else { th.line }; 4], [engine::style::BorderStyle::Solid; 4], 8.0);
        // JavaScript state badge (click: JS menu)
        if !self.tabs.is_empty() {
            let st = self.js_state(self.active);
            let (bx, by, bw, bh) = self.badge_rect();
            let col = match st {
                JsState::Running => th.accent,
                JsState::Paused => rgb(0xb7791f),
                JsState::Stopped | JsState::BlockedSite | JsState::Disabled => rgb(0xb91c1c),
                JsState::None => th.muted,
            };
            cv.fill_rect(bx, by, bw, bh, th.chrome, 6.0);
            let label = st.badge();
            let lw = f.measure("600 11.5px system-ui", label);
            cv.text(&mut f, "600 11.5px system-ui", bx + (bw - lw) / 2.0, by + bh / 2.0 + 4.5, label, col, 0.0);
        }
        cv.push_clip(ax + 6.0, ay, aw - 12.0 - 70.0, ah);
        let text_x = ax + 12.0;
        if self.addr_focus && self.addr.cursor != self.addr.anchor {
            let (a, b) = (self.addr.cursor.min(self.addr.anchor), self.addr.cursor.max(self.addr.anchor));
            let xa = f.measure(ADDR_FONT, &self.addr.text[..a]);
            let xb = f.measure(ADDR_FONT, &self.addr.text[..b]);
            cv.fill_rect(text_x + xa, ay + 7.0, xb - xa, 18.0, Color { r: 56, g: 132, b: 255, a: 90 }, 0.0);
        }
        cv.text(&mut f, ADDR_FONT, text_x, ay + 21.0, &self.addr.text, th.ink, 0.0);
        if self.addr_focus {
            let cx = text_x + f.measure(ADDR_FONT, &self.addr.text[..self.addr.cursor.min(self.addr.text.len())]);
            cv.fill_rect(cx, ay + 7.0, 1.0, 18.0, th.ink, 0.0);
        }
        cv.pop_clip();
        if loading {
            cv.fill_rect(0.0, CONTENT_Y - 2.0, w * 0.35, 2.0, th.accent, 0.0);
        }
        // ---- status bar
        cv.fill_rect(0.0, h - STATUS_H, w, STATUS_H, th.chrome, 0.0);
        cv.fill_rect(0.0, h - STATUS_H, w, 1.0, th.line, 0.0);
        if !self.tabs.is_empty() {
            let msg = if self.picking {
                "Inspect: click an element in the page (Esc to cancel)".to_string()
            } else if !self.hover_link.is_empty() {
                self.hover_link.clone()
            } else {
                self.tab().status.clone()
            };
            let right = format!("layout {} ms    {}", self.tab().layout_ms.round(), self.relay_note);
            let rw = f.measure("12px system-ui", &right);
            drop(f);
            let msg = Self::ellipsize("12px system-ui", &msg, w - rw - 40.0);
            f = fonts();
            cv.text(&mut f, "12px system-ui", 10.0, h - 6.0, &msg, th.muted, 0.0);
            cv.text(&mut f, "12px system-ui", w - rw - 10.0, h - 6.0, &right, th.muted, 0.0);
        }
        // ---- ⋮ menu button and the find bar
        let kx = self.menu_button_x();
        cv.text(&mut f, "bold 18px system-ui", kx + 11.0, TAB_H + 28.0, "⋮", th.ink, 0.0);
        self.paint_find_bar(&mut cv, &mut f, th.field, th.line, th.ink, th.muted, th.accent);
        // ---- popup menu
        if let Some(m) = &self.menu {
            let mw = menu_width(&m.items, &mut f);
            let mh: f32 = m.items.iter().map(|(l, _)| if l == "-" { 9.0 } else { 28.0 }).sum::<f32>() + 8.0;
            let (mx, my) = (m.x.min(w - mw - 4.0).max(2.0), m.y.min(h - mh - 4.0).max(2.0));
            cv.fill_rect(mx + 2.0, my + 3.0, mw, mh, Color { r: 0, g: 0, b: 0, a: 40 }, 8.0);
            cv.fill_rect(mx, my, mw, mh, th.menu, 8.0);
            cv.border(mx, my, mw, mh, [1.0; 4], [th.line; 4], [engine::style::BorderStyle::Solid; 4], 8.0);
            let mut yy = my + 4.0;
            for (l, a) in &m.items {
                if l == "-" {
                    cv.fill_rect(mx + 8.0, yy + 4.0, mw - 16.0, 1.0, th.line, 0.0);
                    yy += 9.0;
                    continue;
                }
                let (label, key) = l.split_once('\t').unwrap_or((l.as_str(), ""));
                cv.text(&mut f, UI_FONT, mx + 14.0, yy + 18.0, label, if a.is_some() { th.ink } else { th.disabled }, 0.0);
                if !key.is_empty() {
                    let kw = f.measure("12px system-ui", key);
                    cv.text(&mut f, "12px system-ui", mx + mw - 14.0 - kw, yy + 18.0, key, th.muted, 0.0);
                }
                yy += 28.0;
            }
        }
        animated
    }

    /// Which menu item (index) is at (x, y)?
    pub fn menu_item_at(&self, x: f32, y: f32) -> Option<Option<usize>> {
        let m = self.menu.as_ref()?;
        let mut f = fonts();
        let mw = menu_width(&m.items, &mut f);
        let mh: f32 = m.items.iter().map(|(l, _)| if l == "-" { 9.0 } else { 28.0 }).sum::<f32>() + 8.0;
        let (mx, my) = (m.x.min(self.width - mw - 4.0).max(2.0), m.y.min(self.height - mh - 4.0).max(2.0));
        if x < mx || x > mx + mw || y < my || y > my + mh {
            return None;
        }
        let mut yy = my + 4.0;
        for (i, (l, _)) in m.items.iter().enumerate() {
            let ih = if l == "-" { 9.0 } else { 28.0 };
            if y >= yy && y < yy + ih {
                return Some(if l == "-" { None } else { Some(i) });
            }
            yy += ih;
        }
        Some(None)
    }
}

pub(crate) fn net_entry(url: &str, method: &str, kind: &str, res: &Result<Response, String>, t0: Instant) -> Value {
    match res {
        Ok(r) => json!({"url": r.final_url, "method": method, "status": r.status, "type": kind, "size": r.body.len(), "ms": t0.elapsed().as_millis() as u64, "mime": r.content_type}),
        Err(e) => json!({"url": url, "method": method, "status": 0, "type": kind, "size": 0, "ms": t0.elapsed().as_millis() as u64, "error": e}),
    }
}

/// Width of a popup menu: labels plus a right-aligned shortcut column ("label\tshortcut").
fn menu_width(items: &[(String, Option<Action>)], f: &mut Fonts) -> f32 {
    let mut w: f32 = 160.0;
    for (l, _) in items {
        let (label, key) = l.split_once('\t').unwrap_or((l.as_str(), ""));
        let kw = if key.is_empty() { 0.0 } else { f.measure("12px system-ui", key) + 36.0 };
        w = w.max(f.measure(UI_FONT, label) + kw);
    }
    w + 32.0
}

struct Theme {
    strip: Color,
    chrome: Color,
    line: Color,
    ink: Color,
    muted: Color,
    accent: Color,
    field: Color,
    menu: Color,
    disabled: Color,
}

fn civil_date(days: u64) -> String {
    // days since 1970-01-01 → "6 December 2026"
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    const M: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    format!("{} {} {}", d, M[(m - 1) as usize], y)
}
