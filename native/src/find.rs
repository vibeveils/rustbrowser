//! Find in page and the main (⋮) menu for the native app (child module of `app`).

use super::*;

/// A match: from (run, byte offset) to (run, byte offset), end exclusive.
pub type Span = ((usize, usize), (usize, usize));

#[derive(Default)]
pub struct Find {
    pub open: bool,
    pub focus: bool,
    pub field: TextField,
    pub matches: Vec<Span>,
    pub cur: usize,
    pub stale: bool,
}

pub const FIND_W: f32 = 380.0;
pub const FIND_H: f32 = 34.0;
const MAX_MATCHES: usize = 5000;

impl App {
    pub fn find_rect(&self) -> (f32, f32, f32, f32) {
        (self.width - FIND_W - 14.0, CONTENT_Y + 8.0, FIND_W, FIND_H)
    }

    pub fn open_find(&mut self) {
        self.find.open = true;
        self.find.focus = true;
        self.find.field.select_all();
        self.addr_focus = false;
        self.dev_input_focus = false;
        // start from the selection, like other browsers
        let s = self.selected_text();
        if !s.is_empty() && !s.contains('\n') && s.len() < 200 {
            self.find.field.set(&s);
            self.find.field.select_all();
        }
        self.find.stale = true;
    }

    pub fn close_find(&mut self) {
        self.find.open = false;
        self.find.focus = false;
        self.find.matches.clear();
    }

    /// Search the laid-out text. Runs are joined with single spaces so that
    /// phrases wrapping across lines are found; matching is case-insensitive.
    pub fn find_compute(&mut self) {
        self.find.stale = false;
        self.find.matches.clear();
        let q: Vec<char> = self.find.field.text.trim().to_lowercase().chars().collect();
        if q.is_empty() || self.tabs.is_empty() || self.tab().holding {
            return;
        }
        let runs = self.runs().clone();
        // flattened text: (lowercase char, run, byte offset in run)
        let mut flat: Vec<(char, usize, usize)> = Vec::new();
        for (i, r) in runs.iter().enumerate() {
            for (off, c) in r.text.char_indices() {
                let c = if c.is_whitespace() { ' ' } else { c };
                if c == ' ' && flat.last().map(|l| l.0 == ' ').unwrap_or(true) {
                    continue;
                }
                for lc in c.to_lowercase() {
                    flat.push((lc, i, off));
                }
            }
            if flat.last().map(|l| l.0 != ' ').unwrap_or(false) {
                flat.push((' ', i, r.text.len()));
            }
        }
        let n = q.len();
        let mut i = 0;
        while i + n <= flat.len() && self.find.matches.len() < MAX_MATCHES {
            if (0..n).all(|k| flat[i + k].0 == q[k]) {
                let (sr, so) = (flat[i].1, flat[i].2);
                let last = flat[i + n - 1];
                let end_off = runs[last.1].text[last.2..].chars().next().map(|c| last.2 + c.len_utf8()).unwrap_or(last.2);
                self.find.matches.push(((sr, so), (last.1, end_off)));
                i += n;
            } else {
                i += 1;
            }
        }
        if self.find.cur >= self.find.matches.len() {
            self.find.cur = 0;
        }
    }

    /// Move to the next (+1) or previous (-1) match and scroll it into view.
    pub fn find_step(&mut self, dir: i32) {
        if self.find.stale {
            self.find_compute();
        }
        let n = self.find.matches.len();
        if n == 0 {
            return;
        }
        self.find.cur = ((self.find.cur as i64 + dir as i64).rem_euclid(n as i64)) as usize;
        self.find_reveal();
    }

    pub fn find_reveal(&mut self) {
        let m = match self.find.matches.get(self.find.cur) {
            Some(m) => *m,
            None => return,
        };
        let y = self.runs().get(m.0 .0).map(|r| r.y).unwrap_or(0.0);
        let (scroll, vh) = (self.tab().scroll, self.view_h());
        if y - 30.0 < scroll + FIND_H + 10.0 || y + 10.0 > scroll + vh {
            self.set_scroll(y - vh / 3.0);
        }
    }

    /// The query changed: search again and jump to the first match at or after the viewport.
    pub fn find_changed(&mut self) {
        self.find_compute();
        let top = self.tab().scroll;
        let runs = self.runs().clone();
        self.find.cur = self.find.matches.iter().position(|m| runs.get(m.0 .0).map(|r| r.y >= top).unwrap_or(false)).unwrap_or(0);
        self.find_reveal();
    }

    /// Highlight rectangles (document coordinates) for the visible matches: (x, y, w, h, current).
    pub fn find_rects(&mut self, y0: f32, y1: f32) -> Vec<(f32, f32, f32, f32, bool)> {
        if !self.find.open {
            return Vec::new();
        }
        if self.find.stale || self.sel.runs.is_none() {
            self.find_compute();
        }
        let runs = self.runs().clone();
        let mut out = Vec::new();
        for (k, ((sr, so), (er, eo))) in self.find.matches.iter().enumerate() {
            for i in *sr..=(*er).min(runs.len().saturating_sub(1)) {
                let r = &runs[i];
                if r.y + r.fs < y0 || r.y - r.fs > y1 {
                    continue;
                }
                let offs = Self::run_offsets(r);
                let a = if i == *sr { *so } else { 0 };
                let b = if i == *er { *eo } else { r.text.len() };
                let xa = offs.iter().find(|o| o.0 >= a).map(|o| o.1).unwrap_or(r.w);
                let xb = offs.iter().find(|o| o.0 >= b).map(|o| o.1).unwrap_or(r.w);
                out.push((r.x + xa, r.y - r.fs * 0.95, (xb - xa).max(2.0), r.fs * 1.25, k == self.find.cur));
            }
        }
        out
    }

    /// Clicks on the find bar: Some(true) if handled.
    pub fn find_click(&mut self, x: f32, y: f32) -> bool {
        if !self.find.open {
            return false;
        }
        let (fx, fy, fw, fh) = self.find_rect();
        if x < fx || x > fx + fw || y < fy || y > fy + fh {
            return false;
        }
        let bx = fx + fw - 96.0;
        if x >= fx + fw - 32.0 {
            self.close_find();
        } else if x >= bx + 32.0 {
            self.find_step(1);
        } else if x >= bx {
            self.find_step(-1);
        } else {
            self.find.focus = true;
            self.addr_focus = false;
            self.dev_input_focus = false;
            let i = self.find.field.hit("13px system-ui", x - fx - 12.0);
            self.find.field.cursor = i;
            self.find.field.anchor = i;
        }
        true
    }

    pub fn paint_find_bar(&mut self, cv: &mut Canvas, f: &mut Fonts, th_field: Color, th_line: Color, th_ink: Color, th_muted: Color, th_accent: Color) {
        if !self.find.open {
            return;
        }
        let (fx, fy, fw, fh) = self.find_rect();
        cv.fill_rect(fx + 2.0, fy + 3.0, fw, fh, Color { r: 0, g: 0, b: 0, a: 40 }, 8.0);
        cv.fill_rect(fx, fy, fw, fh, th_field, 8.0);
        cv.border(fx, fy, fw, fh, [1.0; 4], [if self.find.focus { th_accent } else { th_line }; 4], [engine::style::BorderStyle::Solid; 4], 8.0);
        let font = "13px system-ui";
        let tx = fx + 12.0;
        let count = if self.find.field.text.trim().is_empty() {
            String::new()
        } else if self.find.matches.is_empty() {
            "No matches".into()
        } else {
            format!("{}/{}{}", self.find.cur + 1, self.find.matches.len(), if self.find.matches.len() >= MAX_MATCHES { "+" } else { "" })
        };
        let cw = f.measure("12px system-ui", &count);
        let bx = fx + fw - 96.0;
        cv.push_clip(tx, fy, bx - tx - cw - 12.0, fh);
        if self.find.field.text.is_empty() {
            cv.text(f, font, tx, fy + 22.0, "Find in page", th_muted, 0.0);
        } else {
            if self.find.focus && self.find.field.cursor != self.find.field.anchor {
                let (a, b) = (self.find.field.cursor.min(self.find.field.anchor), self.find.field.cursor.max(self.find.field.anchor));
                let xa = f.measure(font, &self.find.field.text[..a]);
                let xb = f.measure(font, &self.find.field.text[..b]);
                cv.fill_rect(tx + xa, fy + 8.0, xb - xa, 18.0, Color { r: 56, g: 132, b: 255, a: 90 }, 0.0);
            }
            cv.text(f, font, tx, fy + 22.0, &self.find.field.text, th_ink, 0.0);
        }
        if self.find.focus {
            let cx = tx + f.measure(font, &self.find.field.text[..self.find.field.cursor.min(self.find.field.text.len())]);
            cv.fill_rect(cx, fy + 8.0, 1.0, 18.0, th_ink, 0.0);
        }
        cv.pop_clip();
        let red = Color { r: 185, g: 28, b: 28, a: 255 };
        cv.text(f, "12px system-ui", bx - cw - 8.0, fy + 21.5, &count, if self.find.matches.is_empty() { red } else { th_muted }, 0.0);
        cv.fill_rect(bx - 1.0, fy + 7.0, 1.0, fh - 14.0, th_line, 0.0);
        cv.text(f, "15px system-ui", bx + 10.0, fy + 23.0, "↑", th_ink, 0.0);
        cv.text(f, "15px system-ui", bx + 42.0, fy + 23.0, "↓", th_ink, 0.0);
        cv.text(f, "16px system-ui", bx + 74.0, fy + 23.0, "×", th_muted, 0.0);
    }

    // ------------------------------------------------------------ the ⋮ menu

    pub fn menu_button_x(&self) -> f32 {
        self.width - 40.0
    }

    pub fn main_menu(&mut self) {
        let ti = self.active;
        let mut items: Vec<(String, Option<Action>)> = vec![
            ("New tab\tCtrl+T".into(), Some(Action::NewTab)),
            ("Close tab\tCtrl+W".into(), Some(Action::CloseTab(ti))),
            ("-".into(), None),
            ("History\tCtrl+H".into(), Some(Action::History)),
            ("Find in page…\tCtrl+F".into(), Some(Action::Find)),
            ("Save page as…\tCtrl+S".into(), Some(Action::SavePage)),
            ("View page source\tCtrl+U".into(), Some(Action::ViewSource)),
            ("Select all\tCtrl+A".into(), Some(Action::SelectAll)),
            ("Reload\tCtrl+R".into(), Some(Action::Reload)),
            ("-".into(), None),
            ("Developer tools\tF12".into(), Some(Action::Devtools(String::new()))),
            ("JavaScript console\tCtrl+Shift+J".into(), Some(Action::Console)),
            ("Inspect element\tCtrl+Shift+C".into(), Some(Action::Pick)),
        ];
        match self.js_state(ti) {
            JsState::Running => items.push(("Pause JavaScript\tF8".into(), Some(Action::PauseJs))),
            JsState::Paused => items.push(("Resume JavaScript\tF8".into(), Some(Action::ResumeJs))),
            _ => {}
        }
        items.push((if self.js_enabled { "Disable JavaScript".into() } else { "Enable JavaScript".into() }, Some(Action::ToggleJs)));
        items.push(("-".into(), None));
        items.push(("Settings\tCtrl+,".into(), Some(Action::Settings)));
        items.push(("Keyboard shortcuts".into(), Some(Action::Shortcuts)));
        items.push(("Quit\tCtrl+Q".into(), Some(Action::Quit)));
        self.menu = Some(Menu { x: self.width, y: TAB_H + BAR_H - 4.0, items });
    }

    pub fn shortcuts_page(&self) -> String {
        let rows = [
            ("Tabs", ""),
            ("New tab", "Ctrl+T"),
            ("Close tab", "Ctrl+W"),
            ("Next / previous tab", "Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+PgDn / PgUp"),
            ("Go to tab 1–8 / last tab", "Ctrl+1 … Ctrl+8 / Ctrl+9"),
            ("Open link in a new tab", "Middle-click or Ctrl+click"),
            ("Navigation", ""),
            ("Focus the address bar", "Ctrl+L"),
            ("Back / forward", "Alt+← / Alt+→, Backspace / Shift+Backspace"),
            ("Reload", "Ctrl+R, F5"),
            ("Stop loading", "Esc"),
            ("History", "Ctrl+H"),
            ("Page", ""),
            ("Find in page", "Ctrl+F"),
            ("Next / previous match", "Enter / Shift+Enter, F3 / Shift+F3"),
            ("Select all / copy", "Ctrl+A / Ctrl+C"),
            ("Save page", "Ctrl+S"),
            ("View source", "Ctrl+U"),
            ("Scroll", "Arrows, Space / Shift+Space, PgUp / PgDn, Home / End"),
            ("Developer tools", ""),
            ("Developer tools", "F12, Ctrl+Shift+I"),
            ("Console", "Ctrl+Shift+J"),
            ("Inspect element", "Ctrl+Shift+C"),
            ("Pause / resume JavaScript", "F8"),
            ("Application", ""),
            ("Main menu", "⋮ at the right of the toolbar"),
            ("Settings", "Ctrl+,"),
            ("Quit", "Ctrl+Q"),
        ];
        let mut h = String::from("<!DOCTYPE html><html><head><meta name=\"color-scheme\" content=\"light dark\"><title>Keyboard shortcuts</title><style>body{font:15px/1.5 system-ui,sans-serif;margin:0;color:#222;background:#fbfaf7}.wrap{max-width:760px;margin:0 auto;padding:28px 24px 60px}h1{font-weight:600}h2{font-size:13px;text-transform:uppercase;letter-spacing:1px;color:#888;margin:26px 0 6px}table{border-collapse:collapse;width:100%}td{padding:6px 4px;border-bottom:1px solid #e9e6df}td:last-child{text-align:right;font:13px ui-monospace,monospace;color:#555}@media (prefers-color-scheme: dark){body{background:#161514;color:#e7e5e1}td{border-color:#2a2825}td:last-child{color:#aaa}}</style></head><body><div class=\"wrap\"><h1>Keyboard shortcuts</h1>");
        let mut open = false;
        for (a, b) in rows {
            if b.is_empty() {
                if open {
                    h.push_str("</table>");
                }
                h.push_str(&format!("<h2>{}</h2><table>", a));
                open = true;
            } else {
                h.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", esc(a), esc(b)));
            }
        }
        h.push_str("</table></div></body></html>");
        h
    }
}
