//! about:settings for the native app (child module of `app`).
//!
//! The page is an ordinary form rendered by the engine. Changes are applied
//! only when the request carries this session's secret token, so a web page
//! cannot change settings or clear data by linking to about:settings?….

use super::*;

#[derive(Clone)]
pub struct Settings {
    /// "system", "light" or "dark"
    pub theme: String,
    /// "restore" (previous tabs) or "home"
    pub startup: String,
    /// the ⌂ button's page
    pub home: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { theme: "system".into(), startup: "restore".into(), home: "about:home".into() }
    }
}

impl Settings {
    pub fn load(v: &Value) -> Settings {
        let d = Settings::default();
        let pick = |k: &str, ok: &[&str], def: &str| v[k].as_str().filter(|s| ok.contains(s)).unwrap_or(def).to_string();
        Settings {
            theme: pick("theme", &["system", "light", "dark"], &d.theme),
            startup: pick("startup", &["restore", "home"], &d.startup),
            home: v["home"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(&d.home).to_string(),
        }
    }
}

fn qdecode(s: &str) -> String {
    String::from_utf8_lossy(&engine::url::percent_decode(&s.replace('+', " "))).into_owned()
}

fn qencode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect()
}

impl App {
    /// Effective dark mode from the theme setting and the system preference.
    pub fn apply_theme(&mut self) {
        let dark = match self.settings.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => self.system_dark,
        };
        if dark != self.dark {
            self.dark = dark;
            for t in self.tabs.iter_mut() {
                t.needs_layout = true;
                t.dev_dirty = true;
            }
        }
    }

    pub fn home_url(&self) -> String {
        self.settings.home.clone()
    }

    /// Apply a settings form submission. Returns a note to show on the page.
    fn settings_apply(&mut self, query: &str) -> Option<String> {
        let kv: Vec<(String, String)> = query.split('&').filter(|s| !s.is_empty()).map(|p| { let (k, v) = p.split_once('=').unwrap_or((p, "")); (qdecode(k), qdecode(v)) }).collect();
        if kv.is_empty() {
            return None;
        }
        let get = |k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        if get("t").as_deref() != Some(self.settings_token.as_str()) {
            return Some("That link tried to change your settings and was ignored.".into());
        }
        let mut note = String::from("Settings saved.");
        if get("save").is_some() {
            if let Some(t) = get("theme").filter(|t| ["system", "light", "dark"].contains(&t.as_str())) {
                self.settings.theme = t;
            }
            if let Some(s) = get("startup").filter(|s| s == "restore" || s == "home") {
                self.settings.startup = s;
            }
            if let Some(h) = get("home") {
                let h = h.trim();
                self.settings.home = if h.is_empty() { "about:home".into() } else { normalize_input(h) };
            }
            self.js_enabled = get("js").is_some();
            self.apply_theme();
        }
        if let Some(site) = get("block") {
            let key = devtools_ui::site_key(&normalize_input(site.trim()));
            if key.is_empty() {
                note = "Enter a site such as https://example.com to block.".into();
            } else {
                note = format!("JavaScript blocked on {}.", key);
                self.js_blocked.insert(key);
            }
        }
        if let Some(site) = get("unblock") {
            self.js_blocked.remove(&site);
            note = format!("JavaScript allowed on {}.", site);
        }
        match get("action").as_deref() {
            Some("clear-history") => {
                self.history.clear();
                note = "Browsing history cleared.".into();
            }
            Some("clear-cookies") => {
                *self.jar.lock().unwrap() = engine::cookies::Jar::default();
                note = "Cookies cleared.".into();
            }
            Some("clear-storage") => {
                self.local_storage.clear();
                self.storage_dirty = true;
                for t in self.tabs.iter_mut() {
                    t.session_storage.clear();
                }
                note = "Site storage cleared (local and session storage).".into();
            }
            Some("clear-all") => {
                self.history.clear();
                *self.jar.lock().unwrap() = engine::cookies::Jar::default();
                self.local_storage.clear();
                self.storage_dirty = true;
                for t in self.tabs.iter_mut() {
                    t.session_storage.clear();
                }
                note = "History, cookies and site storage cleared.".into();
            }
            Some("reset") => {
                self.settings = Settings::default();
                self.js_enabled = true;
                self.js_blocked.clear();
                self.apply_theme();
                note = "Settings reset to their defaults.".into();
            }
            _ => {}
        }
        self.session_dirty = true;
        Some(note)
    }

    pub(super) fn settings_page(&mut self, query: &str) -> String {
        let note = self.settings_apply(query);
        let t = self.settings_token.clone();
        let s = self.settings.clone();
        let chk = |b: bool| if b { " checked" } else { "" };
        let radio = |name: &str, val: &str, cur: &str, label: &str| format!("<label class=\"opt\"><input type=\"radio\" name=\"{}\" value=\"{}\"{}> {}</label>", name, val, chk(val == cur), label);
        let blocked: String = if self.js_blocked.is_empty() {
            "<p class=\"muted\">No sites are blocked.</p>".into()
        } else {
            format!("<ul class=\"sites\">{}</ul>", self.js_blocked.iter().map(|b| format!("<li><span>{}</span> <a href=\"about:settings?t={}&amp;unblock={}\">Allow</a></li>", esc(b), t, qencode(b))).collect::<String>())
        };
        let action = |a: &str, label: &str, extra: &str| format!("<form action=\"about:settings\" method=\"get\" class=\"inline\"><input type=\"hidden\" name=\"t\" value=\"{}\"><input type=\"hidden\" name=\"action\" value=\"{}\"><input type=\"submit\" value=\"{}\" class=\"btn{}\"></form>", t, a, label, extra);
        let cookies = self.jar.lock().unwrap().len();
        let storage_sites = self.local_storage.values().filter(|m| !m.is_empty()).count();
        format!(
            r#"<!DOCTYPE html><html><head><meta name="color-scheme" content="light dark"><title>Settings</title><style>
body{{font:15px/1.5 system-ui,sans-serif;margin:0;color:#222;background:#fbfaf7}}
.wrap{{max-width:720px;margin:0 auto;padding:28px 24px 60px}}
h1{{font-weight:600;margin:0 0 6px}} h2{{font-size:13px;text-transform:uppercase;letter-spacing:1px;color:#888;margin:30px 0 8px;border-bottom:1px solid #e4e1da;padding-bottom:6px}}
.note{{background:#ecfdf5;border:1px solid #a7f3d0;color:#065f46;padding:8px 12px;border-radius:6px;margin:14px 0}}
.note.warn{{background:#fef2f2;border-color:#fecaca;color:#991b1b}}
.row{{margin:8px 0}} .opt{{margin-right:18px}} .muted{{color:#888;font-size:13px;margin:4px 0}}
input[type=text]{{vertical-align:middle;padding:6px 9px;border:1px solid #ccc;border-radius:6px;font-size:14px;width:320px}}
.btn{{padding:7px 14px;border:1px solid #ccc;border-radius:6px;background:#fff;color:#222;font-size:14px}}
.btn.primary{{background:#c2410c;border-color:#c2410c;color:#fff}} .btn.danger{{color:#b91c1c;border-color:#fca5a5}}
.inline{{display:inline-block;margin:0 8px 8px 0}}
.sites{{list-style:none;padding:0;margin:6px 0}} .sites li{{padding:5px 0;border-bottom:1px solid #eee}} .sites a{{color:#1d4ed8;margin-left:12px;font-size:13px}}
code{{font-size:13px}}
@media (prefers-color-scheme: dark){{body{{background:#161514;color:#e7e5e1}} h2{{border-color:#34312c}} .btn{{background:#1f1e1c;color:#eee;border-color:#444}} input[type=text]{{background:#1f1e1c;color:#eee;border-color:#444}} .note{{background:#0f2a20;border-color:#14532d;color:#a7f3d0}} .note.warn{{background:#3b1414;border-color:#7f1d1d;color:#fecaca}} .sites li{{border-color:#2a2825}} .sites a{{color:#8ab4f8}}}}
</style></head><body><div class="wrap">
<h1>Settings</h1>
{note}
<form action="about:settings" method="get">
<input type="hidden" name="t" value="{t}"><input type="hidden" name="save" value="1">
<h2>Appearance</h2>
<div class="row">Theme: {th_sys}{th_light}{th_dark}</div>
<p class="muted">“System” follows your operating system's light or dark setting. Pages that support dark mode follow this too.</p>
<h2>On startup</h2>
<div class="row">{st_restore}{st_home}</div>
<div class="row">Home page: <input type="text" name="home" value="{home}"></div>
<p class="muted">The ⌂ button opens this page.</p>
<h2>JavaScript</h2>
<div class="row"><label><input type="checkbox" name="js" value="1"{js}> Allow sites to run JavaScript</label></div>
<p class="muted">Scripts run in an isolated sandbox. You can also pause, stop or block them from the JS button in the address bar.</p>
<div class="row"><input type="submit" value="Save settings" class="btn primary"></div>
</form>
<h3 style="font-size:14px;margin:18px 0 4px">Sites where JavaScript is blocked</h3>
{blocked}
<form action="about:settings" method="get"><input type="hidden" name="t" value="{t}"><input type="text" name="block" placeholder="https://example.com"> <input type="submit" value="Block" class="btn"></form>
<h2>Privacy and data</h2>
<p class="muted">{hist} pages in history · {cookies} cookies · local storage for {storage} sites</p>
<div>{a_hist}{a_cookies}{a_storage}{a_all}</div>
<p class="muted">Clearing cookies signs you out of sites. Open tabs are kept.</p>
<h2>About</h2>
<p class="muted">rwb {ver} — HTML, CSS, HTTP and layout by its own Rust engine; JavaScript by V8 in a sandbox.<br>Settings, history and tabs are stored in <code>{dir}</code>.</p>
{a_reset}
</div></body></html>"#,
            note = match note {
                Some(n) if n.starts_with("That link") => format!("<div class=\"note warn\">{}</div>", esc(&n)),
                Some(n) => format!("<div class=\"note\">{}</div>", esc(&n)),
                None => String::new(),
            },
            t = t,
            th_sys = radio("theme", "system", &s.theme, "System"),
            th_light = radio("theme", "light", &s.theme, "Light"),
            th_dark = radio("theme", "dark", &s.theme, "Dark"),
            st_restore = radio("startup", "restore", &s.startup, "Reopen the tabs from last time"),
            st_home = radio("startup", "home", &s.startup, "Open the home page"),
            home = esc(&s.home),
            js = chk(self.js_enabled),
            blocked = blocked,
            hist = self.history.len(),
            cookies = cookies,
            storage = storage_sites,
            a_hist = action("clear-history", "Clear browsing history", " danger"),
            a_cookies = action("clear-cookies", "Clear cookies", " danger"),
            a_storage = action("clear-storage", "Clear site storage", " danger"),
            a_all = action("clear-all", "Clear everything", " danger"),
            a_reset = action("reset", "Reset settings to defaults", ""),
            ver = env!("CARGO_PKG_VERSION"),
            dir = esc(&config_dir().display().to_string()),
        )
    }
}
