//! JavaScript integration for the native app (child module of `app`).
//!
//! Every message from a page's JS runtime is treated as untrusted input:
//! page scripts share the runtime's realm and can forge anything it sends.
//! All decisions that matter (which URLs may be fetched or navigated to,
//! whose cookies and storage a page may touch, whether a popup may open)
//! are made here, from the browser's own view of the page.

use super::*;
use crate::cors;
use crate::js;
use std::collections::BTreeMap;

pub const STORAGE_QUOTA: usize = 5 << 20;
const MAX_INFLIGHT: usize = 32;

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn scriptable(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://") || l.starts_with("file:") || l.starts_with("data:")
}

impl App {
    fn doc_url(&self, ti: usize) -> Option<engine::url::Url> {
        engine::url::Url::parse(&self.tabs[ti].url).ok()
    }

    /// Start the page's JS runtime after its DOM was built (engine selected to the tab).
    pub(super) fn start_js(&mut self, ti: usize) {
        self.start_js_inner(ti, false)
    }

    /// Start a runtime even if the page has no scripts (for the console).
    pub(super) fn start_js_forced(&mut self, ti: usize) {
        self.start_js_inner(ti, true)
    }

    fn start_js_inner(&mut self, ti: usize, force: bool) {
        let vh = self.view_h();
        let (width, dark, scale) = (self.width, self.dark, self.scale);
        let t = &mut self.tabs[ti];
        t.js = None;
        t.js_ready = false;
        t.js_inflight = 0;
        t.hover_node = -1;
        let allowed = self.js_enabled && !self.js_blocked.contains(&super::devtools_ui::site_key(&t.url));
        if !allowed || !scriptable(&t.url) || !(force || self.engine.has_scripts()) {
            return;
        }
        let url = match engine::url::Url::parse(&t.url) {
            Ok(u) => u,
            Err(_) => return,
        };
        let origin = cors::origin_of(&url);
        let cookie = if url.scheme == "http" || url.scheme == "https" { self.jar.lock().unwrap().script_cookies(&url, now_s()) } else { String::new() };
        let pairs = |m: Option<&BTreeMap<String, String>>| -> Value { Value::Array(m.map(|m| m.iter().map(|(k, v)| json!([k, v])).collect()).unwrap_or_default()) };
        let state = t.hist.get(t.idx).and_then(|e| e.state.clone());
        let start = json!({
            "type": "start",
            "url": t.url,
            "referrer": t.referrer,
            "histLen": t.hist.len(),
            "state": state,
            "userAgent": USER_AGENT_JS,
            "platform": std::env::consts::OS,
            "viewport": { "w": width, "h": vh, "docW": width, "docH": t.doc_h.max(vh), "sx": 0, "sy": t.scroll, "dark": dark, "dpr": scale },
            "cookie": cookie,
            "storage": origin != "null",
            "local": pairs(self.local_storage.get(&origin)),
            "session": pairs(t.session_storage.get(&origin)),
        });
        let mut s = start.to_string();
        s.pop();
        s.push_str(",\"snapshot\":");
        s.push_str(&self.engine.js_snapshot());
        s.push('}');
        let (id, load) = (t.id, t.doc_id);
        t.js = Some(js::spawn(id, load, s, self.sink.clone()));
    }

    pub(super) fn js_alive(&self, ti: usize) -> bool {
        self.tabs.get(ti).map(|t| t.js.is_some()).unwrap_or(false)
    }

    pub(super) fn js_send(&self, ti: usize, msg: String) {
        if let Some(j) = self.tabs.get(ti).and_then(|t| t.js.as_ref()) {
            j.send(msg);
        }
    }

    /// After a layout of a page with scripts: element geometry for the runtime.
    pub(super) fn js_layout(&mut self, ti: usize) {
        if !self.js_alive(ti) {
            return;
        }
        let rects = self.engine.geometry_json();
        let t = &self.tabs[ti];
        let msg = format!(
            "{{\"type\":\"layout\",\"vw\":{},\"vh\":{},\"docW\":{},\"docH\":{},\"dark\":{},\"rects\":{}}}",
            self.width,
            self.view_h(),
            self.width,
            t.doc_h.max(self.view_h()),
            self.dark,
            rects
        );
        self.js_send(ti, msg);
    }

    pub(super) fn js_event(&mut self, ti: usize, ev: Value) {
        if !self.js_alive(ti) {
            return;
        }
        self.js_seq += 1;
        let mut ev = ev;
        ev["type"] = json!("event");
        ev["seq"] = json!(self.js_seq);
        self.js_send(ti, ev.to_string());
    }

    /// A key pressed while the page (or one of its fields) has focus.
    /// Returns true when the page's scripts received it.
    pub fn js_key(&mut self, key: &str, target: i64) -> bool {
        let ti = self.active;
        if !self.js_alive(ti) {
            return false;
        }
        self.last_input = Instant::now();
        self.popup_used = false;
        let (c, s, a, m) = self.mods;
        self.js_event(ti, json!({"kind": "key", "key": key, "target": target, "ctrl": c, "shift": s, "alt": a, "meta": m}));
        true
    }

    pub(super) fn reply(&self, id: u32, load: u64, msg: String) {
        (self.sink)(AppEvent::ToJs { tab: id, load, msg });
    }

    pub(super) fn on_js_dead(&mut self, id: u32, load: u64, reason: String) {
        if let Some(ti) = self.tab_idx(id) {
            let t = &mut self.tabs[ti];
            if t.doc_id == load {
                t.js = None;
                t.js_stopped = Some(reason.clone());
                t.dev_dirty = true;
                t.js_ready = true;
                t.console.push(format!("[error] {}", reason));
                t.alert = Some(reason);
                self.maybe_release(ti);
            }
        }
    }

    pub(super) fn on_js(&mut self, id: u32, load: u64, msg: String) {
        let ti = match self.tab_idx(id) {
            Some(i) if self.tabs[i].doc_id == load && self.tabs[i].js.is_some() => i,
            _ => return,
        };
        // fast path: mutation batches go straight to the engine (it validates them)
        const MUT: &str = "{\"op\":\"mutations\",\"records\":";
        if msg.starts_with(MUT) && msg.ends_with('}') {
            self.select(id);
            let r: Value = serde_json::from_str(&self.engine.apply_mutations(&msg[MUT.len()..msg.len() - 1])).unwrap_or(Value::Null);
            if let Some(title) = r["title"].as_str() {
                if !title.is_empty() && self.tabs[ti].title != title {
                    self.tabs[ti].title = title.to_string();
                }
            }
            if r["applied"].as_u64().unwrap_or(0) > 0 {
                self.tabs[ti].needs_layout = true;
                self.tabs[ti].dev_dirty = self.tabs[ti].dev_open;
                self.sel.runs = None;
            }
            let load = self.tabs[ti].load;
            for res in r["resources"].as_array().cloned().unwrap_or_default() {
                let url = res["url"].as_str().unwrap_or("").to_string();
                match res["kind"].as_str() {
                    Some("css") => {
                        self.tabs[ti].css_pending += 1;
                        self.fetch_css(id, load, res["id"].as_u64().unwrap_or(0) as usize, url);
                    }
                    Some("img") => self.fetch_image(ti, url),
                    _ => {}
                }
            }
            let aid = self.tabs[self.active].id;
            self.select(aid);
            return;
        }
        let m: Value = match serde_json::from_str(&msg) {
            Ok(v) => v,
            Err(_) => return,
        };
        let doc = match self.doc_url(ti) {
            Some(u) => u,
            None => return,
        };
        let s = |k: &str| m[k].as_str().unwrap_or("").to_string();
        match m["op"].as_str().unwrap_or("") {
            "console" | "error" => {
                let level = if m["op"] == "error" { "error".to_string() } else { s("level") };
                let text = s("text");
                if std::env::var("RWB_DEBUG").is_ok() {
                    eprintln!("[js {}] {}", level, text);
                }
                let t = &mut self.tabs[ti];
                t.console.push(format!("[{}] {}", level, text));
                if t.console.len() > 500 {
                    t.console.remove(0);
                }
                t.dev_dirty = t.dev_open;
                t.dev_follow_end = true;
                if level == "error" && !t.loading {
                    t.status = format!("JavaScript error: {}", text.lines().next().unwrap_or(""));
                }
            }
            "evalResult" => {
                let t = &mut self.tabs[ti];
                let level = if m["ok"] == true { "result" } else { "error" };
                t.console.push(format!("[{}] {}", level, s("text")));
                t.dev_dirty = true;
                t.dev_follow_end = true;
            }
            "inspect" => {
                if let Some(n) = m["node"].as_i64() {
                    if ti == self.active {
                        self.open_devtools("");
                        self.select(id);
                        self.engine.devtools_command(&format!("reveal/{}", n));
                        self.tabs[ti].dev_reveal = true;
                    }
                }
            }
            "clearConsole" => {
                self.tabs[ti].console.clear();
                self.tabs[ti].dev_dirty = true;
            }
            "ready" => {
                self.tabs[ti].js_ready = true;
                self.maybe_release(ti);
            }
            "loaded" => {}
            "status" => self.tabs[ti].status = s("text").chars().take(300).collect(),
            "script" => {
                // classic scripts may come from any http(s) origin (no CORS), but not
                // from insecure origins on secure pages, nor from local files
                let id_ = m["id"].as_u64().unwrap_or(0);
                let target = doc.join(&s("url")).ok();
                let allowed = match &target {
                    Some(u) => match u.scheme.as_str() {
                        "https" | "data" => true,
                        "http" => doc.scheme != "https",
                        "file" => doc.scheme == "file",
                        _ => false,
                    },
                    None => false,
                };
                if !allowed {
                    self.tabs[ti].console.push(format!("[error] Blocked loading script {}", s("url")));
                    self.reply(id, load, json!({"type": "script", "id": id_, "ok": false}).to_string());
                    return;
                }
                let url = target.unwrap().serialize();
                let (sink, jar) = (self.sink.clone(), self.jar.clone());
                std::thread::spawn(move || {
                    let t0 = Instant::now();
                    let r = fetch::fetch(&url, "GET", &[], "", &jar);
                    sink(AppEvent::Net { tab: id, doc: load, entry: super::net_entry(&url, "GET", "script", &r, t0) });
                    let msg = match r {
                        Ok(r) if (200..300).contains(&r.status) => {
                            let text = String::from_utf8_lossy(&r.body).into_owned();
                            sink(AppEvent::ScriptSrc { tab: id, doc: load, url: r.final_url.clone(), text: text.clone() });
                            json!({"type": "script", "id": id_, "ok": true, "text": text})
                        }
                        _ => json!({"type": "script", "id": id_, "ok": false}),
                    };
                    sink(AppEvent::ToJs { tab: id, load, msg: msg.to_string() });
                });
            }
            "fetch" => {
                let id_ = m["id"].as_u64().unwrap_or(0);
                if self.tabs[ti].js_inflight >= MAX_INFLIGHT {
                    self.reply(id, load, json!({"type": "fetch", "id": id_, "ok": false, "error": "too many concurrent requests"}).to_string());
                    return;
                }
                self.tabs[ti].js_inflight += 1;
                let headers: Vec<(String, String)> = m["headers"].as_array().map(|h| h.iter().filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_str()?.to_string()))).collect()).unwrap_or_default();
                let req = cors::Request {
                    url: s("url"),
                    method: s("method"),
                    headers,
                    body: m["body"].as_str().map(cors::unbase64).unwrap_or_default(),
                    mode: s("mode"),
                    credentials: s("credentials"),
                    redirect: s("redirect"),
                };
                let (sink, jar) = (self.sink.clone(), self.jar.clone());
                let (furl, fmethod) = (req.url.clone(), req.method.clone());
                std::thread::spawn(move || {
                    let t0 = Instant::now();
                    let r = cors::fetch(&doc, req, &jar);
                    let entry = if r.ok {
                        json!({"url": if r.url.is_empty() { furl.clone() } else { r.url.clone() }, "method": fmethod, "status": r.status, "type": format!("fetch ({})", r.rtype), "size": r.body.len(), "ms": t0.elapsed().as_millis() as u64, "initiator": "script"})
                    } else {
                        json!({"url": furl, "method": fmethod, "status": 0, "type": "fetch", "size": 0, "ms": t0.elapsed().as_millis() as u64, "initiator": "script", "error": r.error})
                    };
                    sink(AppEvent::Net { tab: id, doc: load, entry });
                    let msg = if r.ok {
                        json!({"type": "fetch", "id": id_, "ok": true, "status": r.status, "statusText": r.status_text, "url": r.url, "headers": r.headers, "body": cors::base64(&r.body), "type_": r.rtype, "redirected": r.redirected})
                    } else {
                        json!({"type": "fetch", "id": id_, "ok": false, "error": r.error})
                    };
                    let mut msg = msg.to_string();
                    // "type" is the message type; the response type travels as "type_"
                    msg = msg.replacen("\"type_\":", "\"rtype\":", 1);
                    sink(AppEvent::ToJs { tab: id, load, msg });
                    sink(AppEvent::FetchDone { tab: id });
                });
            }
            "abort" => {}
            "cookie" => {
                if doc.scheme == "http" || doc.scheme == "https" {
                    let v = s("value");
                    if v.len() <= 4096 {
                        self.jar.lock().unwrap().set_from_script(&v, &doc, now_s());
                    }
                }
            }
            "storage" => {
                let origin = cors::origin_of(&doc);
                if origin == "null" {
                    return;
                }
                let (area, action, key, value) = (s("area"), s("action"), s("key"), s("value"));
                let map = if area == "session" { self.tabs[ti].session_storage.entry(origin.clone()).or_default() } else { self.local_storage.entry(origin.clone()).or_default() };
                match action.as_str() {
                    "set" => {
                        let size: usize = map.iter().filter(|(k, _)| **k != key).map(|(k, v)| k.len() + v.len()).sum();
                        if size + key.len() + value.len() > STORAGE_QUOTA {
                            return;
                        }
                        map.insert(key.clone(), value.clone());
                    }
                    "remove" => {
                        map.remove(&key);
                    }
                    "clear" => map.clear(),
                    _ => return,
                }
                if area != "session" {
                    self.storage_dirty = true;
                    self.session_dirty = true;
                    // storage events for other pages of the same origin
                    let note = json!({"type": "storage", "action": action, "key": key, "value": value, "url": doc.serialize()}).to_string();
                    for (j, t) in self.tabs.iter().enumerate() {
                        if j != ti && t.js.is_some() && engine::url::Url::parse(&t.url).map(|u| cors::origin_of(&u) == origin).unwrap_or(false) {
                            self.js_send(j, note.clone());
                        }
                    }
                }
            }
            "navigate" | "done" | "open" => {
                let op = m["op"].as_str().unwrap_or("");
                if op == "done" && m["action"] != "navigate" {
                    return;
                }
                let target = match doc.join(&s("url")) {
                    Ok(u) => u,
                    Err(_) => return,
                };
                if let Err(e) = cors::may_navigate(&doc, &target) {
                    self.tabs[ti].console.push(format!("[error] {}", e));
                    self.tabs[ti].status = e;
                    return;
                }
                let url = target.serialize();
                let user = self.last_input.elapsed() < Duration::from_millis(2000);
                let new_tab = op == "open" || (op == "done" && m["newTab"] == true);
                if new_tab {
                    // popups need a user gesture, one per gesture
                    if user && !self.popup_used {
                        self.popup_used = true;
                        self.open_tab(&url, op == "open");
                    } else {
                        self.tabs[ti].status = format!("Pop-up blocked: {}", url);
                    }
                } else {
                    let replace = m["replace"] == true;
                    self.navigate(ti, &url, "GET", Vec::new(), String::new(), !replace, 0.0);
                }
            }
            "submit" => {
                let node = m["node"].as_i64().unwrap_or(-1);
                if node < 0 {
                    return;
                }
                self.select(id);
                let r: Value = serde_json::from_str(&self.engine.submit(node as usize)).unwrap_or(Value::Null);
                let aid = self.tabs[self.active].id;
                self.select(aid);
                if let Some(u) = r["url"].as_str() {
                    let target = match engine::url::Url::parse(u) {
                        Ok(t) => t,
                        Err(_) => return,
                    };
                    if let Err(e) = cors::may_navigate(&doc, &target) {
                        self.tabs[ti].status = e;
                        return;
                    }
                    if r["method"] == "POST" {
                        self.navigate(ti, u, "POST", r["body"].as_str().unwrap_or("").as_bytes().to_vec(), r["enctype"].as_str().unwrap_or("").to_string(), true, 0.0);
                    } else {
                        self.navigate(ti, u, "GET", Vec::new(), String::new(), true, 0.0);
                    }
                }
            }
            "reload" => {
                let (u, sc) = (self.tabs[ti].url.clone(), self.tabs[ti].scroll);
                self.navigate(ti, &u, "GET", Vec::new(), String::new(), false, sc);
            }
            "go" => {
                let d = m["delta"].as_i64().unwrap_or(0).clamp(-100, 100) as i32;
                self.go_tab(ti, d);
            }
            "pushState" => {
                let target = match engine::url::Url::parse(&s("url")) {
                    Ok(u) => u,
                    Err(_) => return,
                };
                // same origin only (and the same file for file: documents)
                let ok = cors::same_origin(&doc, &target) || (doc.scheme == "file" && target.scheme == "file" && doc.path == target.path);
                if !ok {
                    return;
                }
                let state = Some(s("state")).filter(|x| x.len() < 2 << 20);
                let url = target.serialize();
                let title = self.tabs[ti].title.clone();
                if m["replace"] == true {
                    let t = &mut self.tabs[ti];
                    let i = t.idx.min(t.hist.len().saturating_sub(1));
                    if let Some(e) = t.hist.get_mut(i) {
                        e.url = url.clone();
                        e.state = state;
                    }
                } else {
                    self.push_hist(ti, &url, &title);
                    let t = &mut self.tabs[ti];
                    let i = t.idx;
                    t.hist[i].state = state;
                }
                self.tabs[ti].url = url.clone();
                self.record_visit(&url, &title);
                if ti == self.active && !self.addr_focus {
                    self.addr.set(&url);
                }
                self.session_dirty = true;
            }
            "scroll" => {
                if ti == self.active {
                    let y = m["y"].as_f64().unwrap_or(0.0) as f32;
                    let max = (self.tabs[ti].doc_h - self.view_h()).max(0.0);
                    self.tabs[ti].scroll = y.clamp(0.0, max);
                }
            }
            "focus" => {
                let node = m["node"].as_i64().unwrap_or(-1);
                if node < 0 || ti != self.active || self.addr_focus {
                    return;
                }
                self.ensure_layout();
                let c: Value = serde_json::from_str(&self.engine.control_for_node(node as usize)).unwrap_or(Value::Null);
                let kind = c["kind"].as_str().unwrap_or("");
                if matches!(kind, "text" | "password" | "textarea") {
                    self.commit_editor();
                    let mut field = TextField::default();
                    field.set(c["value"].as_str().unwrap_or(""));
                    let rect = (c["x"].as_f64().unwrap_or(0.0) as f32, c["y"].as_f64().unwrap_or(0.0) as f32, c["w"].as_f64().unwrap_or(0.0) as f32, c["h"].as_f64().unwrap_or(0.0) as f32);
                    self.editor = Some(Editor { node: node as usize, kind: kind.to_string(), rect, field });
                }
            }
            "clipboard" => {
                if self.last_input.elapsed() < Duration::from_millis(2000) {
                    let t = s("text");
                    self.copy(&t);
                }
            }
            "alert" => {
                let host = if doc.scheme == "file" { "This file".to_string() } else { doc.host().to_string() };
                let mut text: String = s("text").chars().take(500).collect();
                match m["kind"].as_str() {
                    Some("confirm") => text.push_str("   (confirm dialogs are answered “Cancel”)"),
                    Some("prompt") => text.push_str("   (prompt dialogs are answered “Cancel”)"),
                    _ => {}
                }
                self.tabs[ti].alert = Some(format!("{} says: {}", host, text.replace('\n', " ")));
            }
            _ => {}
        }
    }

    /// Back/forward within one tab. Entries of the same document (fragment
    /// navigations and pushState) are traversed without reloading.
    pub fn go_tab(&mut self, ti: usize, delta: i32) {
        let t = &mut self.tabs[ti];
        let i = t.idx as i32 + delta;
        if i < 0 || i as usize >= t.hist.len() {
            return;
        }
        let cur = t.idx;
        t.hist[cur].scroll = t.scroll;
        t.idx = i as usize;
        let e = t.hist[t.idx].clone();
        let old = t.hist[cur].clone();
        if e.doc != 0 && e.doc == t.doc_id && t.loaded && !t.holding {
            t.url = e.url.clone();
            t.scroll = e.scroll;
            if ti == self.active {
                self.addr.set(&e.url);
            }
            let frag_old = engine::url::Url::parse(&old.url).ok().and_then(|u| u.fragment);
            let frag_new = engine::url::Url::parse(&e.url).ok().and_then(|u| u.fragment);
            let fragment_only = frag_old != frag_new && e.state.is_none() && old.state.is_none();
            if fragment_only {
                if let Some(f) = frag_new.as_deref() {
                    if ti == self.active {
                        self.scroll_to_fragment(f);
                    }
                }
                self.js_send(ti, json!({"type": "hashchange", "url": e.url, "pop": true, "state": Value::Null}).to_string());
            } else {
                self.js_send(ti, json!({"type": "popstate", "url": e.url, "state": e.state}).to_string());
            }
            self.session_dirty = true;
            return;
        }
        self.navigate(ti, &e.url, "GET", Vec::new(), String::new(), false, e.scroll);
    }

    /// about:console?tab=N — the page's console messages.
    pub(super) fn console_page(&self, query: &str) -> String {
        let id: u32 = query.split('&').find_map(|kv| kv.strip_prefix("tab=")).and_then(|v| v.parse().ok()).unwrap_or(0);
        let t = self.tabs.iter().find(|t| t.id == id);
        let rows: String = t
            .map(|t| {
                t.console
                    .iter()
                    .map(|l| {
                        let cls = if l.starts_with("[error]") { "e" } else if l.starts_with("[warn]") { "w" } else { "" };
                        format!("<li class=\"{}\">{}</li>", cls, esc(l))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let title = t.map(|t| t.url.clone()).unwrap_or_default();
        format!(
            "<!DOCTYPE html><html><head><meta name=\"color-scheme\" content=\"light dark\"><title>Console</title><style>body{{font:13px/1.45 monospace;margin:0;padding:16px 20px}}h1{{font:600 15px system-ui,sans-serif;margin:0 0 10px}}ul{{list-style:none;padding:0;margin:0}}li{{padding:3px 6px;border-bottom:1px solid #8883;white-space:pre-wrap}}.e{{color:#c00;background:#f001}}.w{{color:#a60}}p{{color:#888;font-family:system-ui,sans-serif}}</style></head><body><h1>JavaScript console — {}</h1><ul>{}</ul>{}</body></html>",
            esc(&title),
            rows,
            if rows.is_empty() { "<p>No messages.</p>" } else { "" }
        )
    }
}

pub const USER_AGENT_JS: &str = engine::http::USER_AGENT;
