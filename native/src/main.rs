//! rwb — native desktop build of the Rust Web Browser.
//!
//! Uses the same engine as the WebAssembly build; everything from HTTP to
//! pixels is our own code. The platform layer is only a window (winit), a
//! framebuffer (softbuffer), a rasteriser (tiny-skia), system font files
//! (fontdb + ab_glyph), image codecs and the clipboard.

// no console window on Windows release builds
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod cors;
mod fetch;
mod js;
mod fonts;
mod media;
mod paint;

use app::{Action, App, AppEvent, Sink, ALERT_H, BAR_H, CONTENT_Y, STATUS_H, TAB_H};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Theme, Window, WindowId};

struct Gui {
    app: Option<App>,
    proxy: EventLoopProxy<AppEvent>,
    start_url: Option<String>,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    pix: Option<Pixmap>,
    mods: ModifiersState,
    mouse: (f32, f32),
    dragging: bool,
    drag_scrollbar: Option<(f32, f32)>,
    drag_split: Option<(f32, f32)>,
    clicks: (Instant, u32, (f32, f32)),
    next_anim: Option<Instant>,
}

impl Gui {
    fn scale(&self) -> f32 {
        self.window.as_ref().map(|w| w.scale_factor() as f32).unwrap_or(1.0)
    }
    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn paint(&mut self) {
        let (Some(win), Some(app)) = (self.window.clone(), self.app.as_mut()) else { return };
        let size = win.inner_size();
        let (pw, ph) = (size.width.max(1), size.height.max(1));
        let scale = win.scale_factor() as f32;
        app.width = pw as f32 / scale;
        app.height = ph as f32 / scale;
        app.scale = scale;
        if self.pix.as_ref().map(|p| (p.width(), p.height())) != Some((pw, ph)) {
            self.pix = Pixmap::new(pw, ph);
        }
        let Some(pix) = self.pix.as_mut() else { return };
        let animated = app.render(pix, scale);
        self.next_anim = if animated { Some(Instant::now() + Duration::from_millis(40)) } else { None };
        let Some(surface) = self.surface.as_mut() else { return };
        if surface.resize(NonZeroU32::new(pw).unwrap(), NonZeroU32::new(ph).unwrap()).is_err() {
            return;
        }
        if let Ok(mut buf) = surface.buffer_mut() {
            for (d, s) in buf.iter_mut().zip(pix.pixels()) {
                // opaque UI: premultiplied == straight
                *d = ((s.red() as u32) << 16) | ((s.green() as u32) << 8) | s.blue() as u32;
            }
            win.pre_present_notify();
            let _ = buf.present();
        }
        win.set_title(&format!("{} — rwb", app.tab().title));
    }

    fn on_mouse_down(&mut self, button: MouseButton) {
        let Some(app) = self.app.as_mut() else { return };
        let (x, y) = self.mouse;
        let ctrl = self.mods.control_key() || self.mods.super_key();
        // popup menu first
        if app.menu.is_some() {
            match app.menu_item_at(x, y) {
                Some(Some(i)) => {
                    if button == MouseButton::Left {
                        let a = app.menu.as_ref().and_then(|m| m.items[i].1.clone());
                        app.menu = None;
                        if let Some(a) = a {
                            app.run_action(a);
                        }
                    }
                    return;
                }
                Some(None) => return,
                None => app.menu = None,
            }
            if button == MouseButton::Left {
                return;
            }
        }
        // tab strip
        if y < TAB_H {
            for (i, (tx, tw)) in app.tab_rects().into_iter().enumerate() {
                if x >= tx && x < tx + tw {
                    match button {
                        MouseButton::Middle => app.close_tab(i),
                        MouseButton::Right => app.tab_menu(x, y, i),
                        MouseButton::Left if x > tx + tw - 28.0 => app.close_tab(i),
                        MouseButton::Left => app.switch_tab(i),
                        _ => {}
                    }
                    return;
                }
            }
            if button == MouseButton::Left && x >= app.newtab_x() && x < app.newtab_x() + 30.0 {
                app.run_action(Action::NewTab);
            }
            return;
        }
        // toolbar
        if y < CONTENT_Y {
            if button != MouseButton::Left {
                return;
            }
            if x >= app.menu_button_x() {
                app.main_menu();
                return;
            }
            let (bx, by, bw, bh) = app.badge_rect();
            if x >= bx && x < bx + bw && y >= by && y < by + bh {
                app.js_menu(bx, by + bh + 4.0);
                return;
            }
            let (ax, ..) = app.addr_rect();
            if x >= ax {
                app.dev_input_focus = false;
                app.find.focus = false;
                app.commit_editor();
                let now = Instant::now();
                if !app.addr_focus {
                    app.addr_focus = true;
                    app.addr.select_all();
                } else {
                    let i = app.addr.hit("13px monospace", x - ax - 12.0);
                    app.addr.cursor = i;
                    if !self.mods.shift_key() {
                        app.addr.anchor = i;
                    }
                    if now.duration_since(self.clicks.0) < Duration::from_millis(400) {
                        app.addr.select_all();
                    }
                }
                self.clicks.0 = now;
                return;
            }
            app.addr_focus = false;
            for (k, (bx, _)) in App::BTN.iter().enumerate() {
                if x >= *bx && x < bx + 32.0 {
                    match k {
                        0 => app.go(-1),
                        1 => app.go(1),
                        2 => app.reload(),
                        _ => {
                            let ti = app.active;
                            let h = app.home_url();
                            app.navigate(ti, &h, "GET", Vec::new(), String::new(), true, 0.0);
                        }
                    }
                }
            }
            return;
        }
        if y > app.height - STATUS_H {
            return;
        }
        app.addr_focus = false;
        if button == MouseButton::Left && app.find_click(x, y) {
            return;
        }
        app.find.focus = false;
        // developer tools pane
        let ph = app.pane_h();
        if ph > 0.0 {
            let py = app.pane_y();
            if y >= py - 2.0 && y < py + app::devtools_ui::SPLIT_H + 1.0 {
                self.drag_split = Some((y, ph));
                return;
            }
            if y >= py {
                if button == MouseButton::Left {
                    let (ix, iy, _, _) = app.input_rect();
                    if y >= iy {
                        app.commit_editor();
                        app.dev_input_focus = true;
                        let i = app.dev_input.hit("12.5px monospace", x - ix - 28.0);
                        app.dev_input.cursor = i;
                        app.dev_input.anchor = i;
                    } else {
                        app.dev_input_focus = false;
                        app.dev_click(x, y);
                    }
                }
                return;
            }
        }
        app.dev_input_focus = false;
        if app.picking && button == MouseButton::Left {
            app.inspect_at(x, y);
            return;
        }
        // page area
        if app.tabs.is_empty() || app.tab().holding {
            return;
        }
        if app.tab().alert.is_some() && y < CONTENT_Y + ALERT_H {
            let i = app.active;
            app.tabs[i].alert = None;
            return;
        }
        // scrollbar
        if x > app.width - 12.0 && app.tab().doc_h > app.view_h() {
            self.drag_scrollbar = Some((y, app.tab().scroll));
            return;
        }
        match button {
            MouseButton::Right => {
                app.commit_editor();
                app.context_menu(x, y);
            }
            MouseButton::Middle => app.click_page(x, y, true),
            MouseButton::Left => {
                // in-page editor?
                if let Some(ed) = &app.editor {
                    let (dx, dy) = app.doc_point(x, y);
                    let (ex, ey, ew, eh) = ed.rect;
                    if dx >= ex && dx < ex + ew && dy >= ey && dy < ey + eh {
                        let i = ed.field.hit("13.33px sans-serif", dx - ex - 5.0);
                        if let Some(ed) = app.editor.as_mut() {
                            if ed.kind != "textarea" {
                                ed.field.cursor = i;
                                ed.field.anchor = i;
                            }
                        }
                        return;
                    }
                    app.commit_editor();
                }
                let hit = app.hit(x, y);
                if hit["link"].is_string() || hit["control"].is_u64() {
                    app.sel = Default::default();
                    app.click_page(x, y, ctrl);
                    return;
                }
                // text selection
                let now = Instant::now();
                let near = (self.clicks.2 .0 - x).abs() < 4.0 && (self.clicks.2 .1 - y).abs() < 4.0;
                let n = if near && now.duration_since(self.clicks.0) < Duration::from_millis(450) { self.clicks.1 + 1 } else { 1 };
                self.clicks = (now, n, (x, y));
                let (dx, dy) = app.doc_point(x, y);
                let p = app.char_at(dx, dy, false);
                match (n, p) {
                    (2, Some(p)) => app.select_word(p),
                    (k, Some(p)) if k >= 3 => app.select_line(p),
                    (_, p) => {
                        if self.mods.shift_key() && app.sel.anchor.is_some() {
                            app.sel.focus = p;
                        } else {
                            app.sel.anchor = p;
                            app.sel.focus = p;
                        }
                        self.dragging = true;
                    }
                }
            }
            _ => {}
        }
    }

    fn on_mouse_move(&mut self) -> CursorIcon {
        let Some(app) = self.app.as_mut() else { return CursorIcon::Default };
        let (x, y) = self.mouse;
        if let Some((y0, h0)) = self.drag_split {
            app.dev_h = h0 - (y - y0);
            let i = app.active;
            app.tabs[i].needs_layout = true;
            return CursorIcon::RowResize;
        }
        app.dev_hover = -1;
        let ph = app.pane_h();
        if ph > 0.0 && y >= app.pane_y() - 2.0 && y < app.height - STATUS_H {
            let py = app.pane_y();
            if y < py + app::devtools_ui::SPLIT_H + 1.0 {
                return CursorIcon::RowResize;
            }
            if y >= app.input_rect().1 {
                return CursorIcon::Text;
            }
            return match app.dev_link_at(x, y) {
                Some(l) => {
                    if let Some(n) = l.strip_prefix("devtools:select/").and_then(|n| n.parse::<i64>().ok()) {
                        app.dev_hover = n;
                    }
                    CursorIcon::Pointer
                }
                None => CursorIcon::Default,
            };
        }
        if app.picking && y >= CONTENT_Y && y < app.height - STATUS_H - ph {
            let (dx, dy) = app.doc_point(x, y);
            app.dev_hover = app.engine.node_at(dx, dy);
            return CursorIcon::Crosshair;
        }
        if let Some((y0, s0)) = self.drag_scrollbar {
            let vh = app.view_h();
            let ratio = app.tab().doc_h / vh;
            app.set_scroll(s0 + (y - y0) * ratio);
            return CursorIcon::Default;
        }
        if self.dragging {
            let (dx, dy) = app.doc_point(x, y);
            if let Some(p) = app.char_at(dx, dy, false) {
                app.sel.focus = Some(p);
            }
            // autoscroll
            if y < CONTENT_Y + 10.0 {
                let s = app.tab().scroll;
                app.set_scroll(s - 20.0);
            } else if y > app.height - STATUS_H - 10.0 {
                let s = app.tab().scroll;
                app.set_scroll(s + 20.0);
            }
            return CursorIcon::Text;
        }
        if app.menu.is_some() {
            return CursorIcon::Default;
        }
        if y >= TAB_H && y < CONTENT_Y {
            if x >= app.addr_rect().0 {
                return CursorIcon::Text;
            }
            return if App::BTN.iter().any(|(bx, _)| x >= *bx && x < bx + 32.0) { CursorIcon::Pointer } else { CursorIcon::Default };
        }
        match app.hover(x, y) {
            "pointer" => CursorIcon::Pointer,
            "text" => CursorIcon::Text,
            _ => CursorIcon::Default,
        }
    }

    fn on_key(&mut self, key: Key, text: Option<String>, el: &ActiveEventLoop) {
        let Some(app) = self.app.as_mut() else { return };
        let ctrl = self.mods.control_key() || self.mods.super_key();
        let alt = self.mods.alt_key();
        let shift = self.mods.shift_key();
        // ---- global shortcuts
        let ch = match &key {
            Key::Character(c) => c.to_lowercase(),
            _ => String::new(),
        };
        if matches!(key, Key::Named(NamedKey::Escape)) && app.menu.is_some() {
            app.menu = None;
            return;
        }
        // find in page
        match (&key, ch.as_str()) {
            (_, "f") if ctrl && !shift => {
                app.open_find();
                return;
            }
            (Key::Named(NamedKey::F3), _) => {
                if !app.find.open {
                    app.open_find();
                } else {
                    app.find_step(if shift { -1 } else { 1 });
                }
                return;
            }
            (_, "g") if ctrl && app.find.open => {
                app.find_step(if shift { -1 } else { 1 });
                return;
            }
            (_, ",") if ctrl => {
                app.run_action(Action::Settings);
                return;
            }
            (_, "s") if ctrl && !shift => {
                app.run_action(Action::SavePage);
                return;
            }
            _ => {}
        }
        if app.find.open && app.find.focus {
            match &key {
                Key::Named(NamedKey::Enter) => app.find_step(if shift { -1 } else { 1 }),
                Key::Named(NamedKey::Escape) => app.close_find(),
                _ => {
                    let before = app.find.field.text.clone();
                    if edit_field(&mut app.find.field, &key, text.as_deref(), ctrl, shift, false) == EditResult::Copy {
                        let s = app.find.field.selected().to_string();
                        app.copy(&s);
                    } else if ctrl && ch == "v" {
                        let p = app.paste();
                        app.find.field.insert(p.lines().next().unwrap_or(""));
                    }
                    if app.find.field.text != before {
                        app.find_changed();
                    }
                }
            }
            return;
        }
        if app.find.open && matches!(key, Key::Named(NamedKey::Escape)) && app.menu.is_none() && !app.picking {
            app.close_find();
            return;
        }
        // developer tools and script controls
        match (&key, ch.as_str()) {
            (Key::Named(NamedKey::F12), _) => {
                app.toggle_devtools("");
                return;
            }
            (Key::Named(NamedKey::F8), _) => {
                app.toggle_pause();
                return;
            }
            (_, "i") if ctrl && shift => {
                app.toggle_devtools("");
                return;
            }
            (_, "j") if ctrl && shift => {
                app.open_devtools("console");
                return;
            }
            (_, "c") if ctrl && shift => {
                app.open_devtools("");
                app.picking = !app.picking;
                return;
            }
            (Key::Named(NamedKey::Escape), _) if app.picking => {
                app.picking = false;
                return;
            }
            _ => {}
        }
        if app.dev_input_focus {
            match &key {
                Key::Named(NamedKey::Enter) if !shift => app.dev_submit(),
                Key::Named(NamedKey::ArrowUp) => app.dev_history_step(-1),
                Key::Named(NamedKey::ArrowDown) => app.dev_history_step(1),
                Key::Named(NamedKey::Escape) => app.dev_input_focus = false,
                _ => {
                    if edit_field(&mut app.dev_input, &key, text.as_deref(), ctrl, shift, false) == EditResult::Copy {
                        let s = app.dev_input.selected().to_string();
                        app.copy(&s);
                    } else if ctrl && ch == "v" {
                        let p = app.paste();
                        app.dev_input.insert(p.lines().collect::<Vec<_>>().join(" ").as_str());
                    }
                }
            }
            return;
        }
        if ctrl || alt {
            let handled = match (ch.as_str(), &key) {
                ("t", _) => {
                    app.run_action(Action::NewTab);
                    true
                }
                ("w", _) => {
                    let i = app.active;
                    app.close_tab(i);
                    true
                }
                ("q", _) if ctrl => {
                    app.save_session();
                    el.exit();
                    true
                }
                ("l", _) | ("d", _) => {
                    app.commit_editor();
                    app.addr_focus = true;
                    app.addr.select_all();
                    true
                }
                ("r", _) => {
                    app.reload();
                    true
                }
                ("h", _) | ("y", _) => {
                    app.open_tab("about:history", true);
                    true
                }
                ("u", _) if ctrl => {
                    app.run_action(Action::ViewSource);
                    true
                }
                (d, _) if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0" => {
                    let n = (d.as_bytes()[0] - b'1') as usize;
                    let i = if n == 8 { app.tabs.len() - 1 } else { n.min(app.tabs.len() - 1) };
                    app.switch_tab(i);
                    true
                }
                (_, Key::Named(NamedKey::Tab)) if ctrl => {
                    let n = app.tabs.len();
                    let i = if shift { (app.active + n - 1) % n } else { (app.active + 1) % n };
                    app.switch_tab(i);
                    true
                }
                (_, Key::Named(NamedKey::PageUp)) if ctrl => {
                    let n = app.tabs.len();
                    app.switch_tab((app.active + n - 1) % n);
                    true
                }
                (_, Key::Named(NamedKey::PageDown)) if ctrl => {
                    let n = app.tabs.len();
                    app.switch_tab((app.active + 1) % n);
                    true
                }
                (_, Key::Named(NamedKey::ArrowLeft)) if alt => {
                    app.go(-1);
                    true
                }
                (_, Key::Named(NamedKey::ArrowRight)) if alt => {
                    app.go(1);
                    true
                }
                _ => false,
            };
            if handled {
                return;
            }
        }
        if let Key::Named(NamedKey::F5) = key {
            app.reload();
            return;
        }
        // ---- address bar
        if app.addr_focus {
            let f = &mut app.addr;
            match &key {
                Key::Named(NamedKey::Enter) => {
                    let u = f.text.clone();
                    app.addr_focus = false;
                    let ti = app.active;
                    app.navigate(ti, &u, "GET", Vec::new(), String::new(), true, 0.0);
                }
                Key::Named(NamedKey::Escape) => {
                    let u = app.tab().url.clone();
                    app.addr.set(&u);
                    app.addr_focus = false;
                }
                _ => {
                    if edit_field(f, &key, text.as_deref(), ctrl, shift, false) == EditResult::Copy {
                        let s = app.addr.selected().to_string();
                        app.copy(&s);
                    } else if ctrl && ch == "v" {
                        let p = app.paste().replace(['\n', '\r'], " ");
                        app.addr.insert(p.trim());
                    } else if ctrl && ch == "x" {
                        let s = app.addr.selected().to_string();
                        app.copy(&s);
                        app.addr.insert("");
                    }
                }
            }
            return;
        }
        // ---- in-page form field
        if let Some(ed) = app.editor.as_ref() {
            let multi = ed.kind == "textarea";
            let node = ed.node;
            let before = ed.field.text.clone();
            // the page's scripts see the key first (keydown listeners)
            let sent = dom_key(&key).map(|k| app.js_key(&k, node as i64)).unwrap_or(false);
            match &key {
                Key::Named(NamedKey::Enter) if !multi => {
                    // with scripts, the runtime performs implicit submission
                    if !sent {
                        app.submit(node);
                    }
                }
                Key::Named(NamedKey::Escape) => app.commit_editor(),
                Key::Named(NamedKey::Tab) => app.commit_editor(),
                _ => {
                    let ed = app.editor.as_mut().unwrap();
                    let r = edit_field(&mut ed.field, &key, text.as_deref(), ctrl, shift, multi);
                    if r == EditResult::Copy && ed.kind != "password" {
                        let s = ed.field.selected().to_string();
                        app.copy(&s);
                    } else if ctrl && ch == "v" {
                        let p = app.paste();
                        if let Some(ed) = app.editor.as_mut() {
                            ed.field.insert(if multi { &p } else { p.lines().next().unwrap_or("") });
                        }
                    }
                    if app.editor.as_ref().map(|e| e.field.text != before).unwrap_or(false) {
                        app.editor_changed();
                    }
                }
            }
            return;
        }
        // page keys go to the page's scripts too (browser shortcuts were handled above)
        if let Some(k) = dom_key(&key) {
            app.js_key(&k, -1);
        }
        // ---- page
        let vh = app.view_h();
        let s = if app.tabs.is_empty() { 0.0 } else { app.tab().scroll };
        match &key {
            Key::Named(NamedKey::Escape) => {
                if app.menu.is_some() {
                    app.menu = None;
                } else {
                    app.stop();
                }
            }
            Key::Named(NamedKey::ArrowDown) => app.set_scroll(s + 40.0),
            Key::Named(NamedKey::ArrowUp) => app.set_scroll(s - 40.0),
            Key::Named(NamedKey::PageDown) | Key::Named(NamedKey::Space) if !shift => app.set_scroll(s + vh - 40.0),
            Key::Named(NamedKey::PageUp) | Key::Named(NamedKey::Space) => app.set_scroll(s - vh + 40.0),
            Key::Named(NamedKey::Home) => app.set_scroll(0.0),
            Key::Named(NamedKey::End) => app.set_scroll(f32::MAX),
            Key::Named(NamedKey::Backspace) => app.go(if shift { 1 } else { -1 }),
            _ if ctrl && ch == "a" => app.select_all(),
            _ if ctrl && ch == "c" => {
                let t = app.selected_text();
                app.copy(&t);
            }
            _ => {}
        }
    }
}

/// DOM `KeyboardEvent.key` for a winit key.
fn dom_key(key: &Key) -> Option<String> {
    Some(match key {
        Key::Character(c) => c.to_string(),
        Key::Named(n) => match n {
            NamedKey::Enter => "Enter",
            NamedKey::Tab => "Tab",
            NamedKey::Space => " ",
            NamedKey::Escape => "Escape",
            NamedKey::Backspace => "Backspace",
            NamedKey::Delete => "Delete",
            NamedKey::ArrowLeft => "ArrowLeft",
            NamedKey::ArrowRight => "ArrowRight",
            NamedKey::ArrowUp => "ArrowUp",
            NamedKey::ArrowDown => "ArrowDown",
            NamedKey::Home => "Home",
            NamedKey::End => "End",
            NamedKey::PageUp => "PageUp",
            NamedKey::PageDown => "PageDown",
            NamedKey::Insert => "Insert",
            NamedKey::F1 => "F1",
            NamedKey::F2 => "F2",
            NamedKey::F3 => "F3",
            NamedKey::F4 => "F4",
            NamedKey::F6 => "F6",
            NamedKey::F7 => "F7",
            NamedKey::F8 => "F8",
            NamedKey::F9 => "F9",
            NamedKey::F10 => "F10",
            NamedKey::F11 => "F11",
            NamedKey::F12 => "F12",
            _ => return None,
        }
        .to_string(),
        _ => return None,
    })
}

#[derive(PartialEq)]
enum EditResult {
    None,
    Copy,
}

fn edit_field(f: &mut app::TextField, key: &Key, text: Option<&str>, ctrl: bool, shift: bool, multi: bool) -> EditResult {
    match key {
        Key::Named(NamedKey::Backspace) => f.backspace(),
        Key::Named(NamedKey::Delete) => f.delete(),
        Key::Named(NamedKey::ArrowLeft) => f.left(shift),
        Key::Named(NamedKey::ArrowRight) => f.right(shift),
        Key::Named(NamedKey::Home) => f.home(shift),
        Key::Named(NamedKey::End) => f.end(shift),
        Key::Named(NamedKey::Enter) if multi => f.insert("\n"),
        Key::Character(c) if ctrl => match c.to_lowercase().as_str() {
            "a" => f.select_all(),
            "c" => return EditResult::Copy,
            _ => {}
        },
        _ => {
            if let Some(t) = text {
                if !ctrl && !t.chars().any(|c| c.is_control()) {
                    f.insert(t);
                }
            }
        }
    }
    EditResult::None
}

impl ApplicationHandler<AppEvent> for Gui {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes().with_title("rwb").with_inner_size(LogicalSize::new(1200.0, 860.0)).with_min_inner_size(LogicalSize::new(420.0, 300.0));
        let win = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("rwb: could not create a window: {}", e);
                el.exit();
                return;
            }
        };
        let ctx = softbuffer::Context::new(win.clone()).expect("softbuffer context");
        self.surface = Some(softbuffer::Surface::new(&ctx, win.clone()).expect("softbuffer surface"));
        let size = win.inner_size();
        let scale = win.scale_factor() as f32;
        let proxy = self.proxy.clone();
        let sink: Sink = Arc::new(move |e| {
            let _ = proxy.send_event(e);
        });
        let mut app = App::new(sink, size.width as f32 / scale, size.height as f32 / scale);
        app.system_dark = win.theme() == Some(Theme::Dark);
        app.restore_session(self.start_url.take());
        self.app = Some(app);
        self.window = Some(win);
        self.redraw();
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, e: AppEvent) {
        if let Some(app) = self.app.as_mut() {
            app.handle(e);
        }
        self.redraw();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let win = self.window.clone();
        let redraw = || if let Some(w) = &win { w.request_redraw() };
        let Some(app) = self.app.as_mut() else { return };
        let before = app.busy();
        let next = app.poll_timers();
        if before != app.busy() {
            redraw();
        }
        let mut wake = next;
        if let Some(a) = self.next_anim {
            if a <= Instant::now() {
                redraw();
                self.next_anim = None;
            } else {
                wake = Some(wake.map_or(a, |w| w.min(a)));
            }
        }
        if app.timers_fired {
            redraw();
        }
        el.set_control_flow(match wake {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                if let Some(app) = self.app.as_mut() {
                    app.save_session();
                }
                el.exit();
            }
            WindowEvent::RedrawRequested => self.paint(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let (Some(app), Some(win)) = (self.app.as_mut(), self.window.as_ref()) {
                    let s = win.inner_size();
                    let sc = win.scale_factor() as f32;
                    app.width = s.width as f32 / sc;
                    app.height = s.height as f32 / sc;
                    for t in app.tabs.iter_mut() {
                        t.images.len();
                    }
                    app.relayout();
                }
                self.redraw();
            }
            WindowEvent::ThemeChanged(t) => {
                if let Some(app) = self.app.as_mut() {
                    app.system_dark = t == Theme::Dark;
                    app.apply_theme();
                    app.relayout();
                }
                self.redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                if let Some(app) = self.app.as_mut() {
                    app.mods = (self.mods.control_key(), self.mods.shift_key(), self.mods.alt_key(), self.mods.super_key());
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let s = self.scale();
                self.mouse = (position.x as f32 / s, position.y as f32 / s);
                let before = self.app.as_ref().map(|a| (a.hover_link.clone(), a.sel.focus));
                let icon = self.on_mouse_move();
                if let Some(w) = &self.window {
                    w.set_cursor(icon);
                }
                let after = self.app.as_ref().map(|a| (a.hover_link.clone(), a.sel.focus));
                let relayout = self.app.as_ref().map(|a| !a.tabs.is_empty() && a.tab().scroll >= 0.0).unwrap_or(false);
                let dev = self.app.as_ref().map(|a| a.pane_h() > 0.0 || a.picking).unwrap_or(false);
                if before != after || self.dragging || self.drag_scrollbar.is_some() || self.drag_split.is_some() || relayout || dev {
                    self.redraw();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if let Some(app) = self.app.as_mut() {
                    app.hover_link.clear();
                }
                self.redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                match state {
                    ElementState::Pressed => self.on_mouse_down(button),
                    ElementState::Released => {
                        self.dragging = false;
                        self.drag_scrollbar = None;
                        self.drag_split = None;
                    }
                }
                self.redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(app) = self.app.as_mut() {
                    if app.tabs.is_empty() {
                        return;
                    }
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => -y * 48.0,
                        MouseScrollDelta::PixelDelta(p) => -(p.y as f32) / self.window.as_ref().map(|w| w.scale_factor() as f32).unwrap_or(1.0),
                    };
                    if app.pane_h() > 0.0 && self.mouse.1 >= app.pane_y() {
                        app.dev_scroll_by(dy);
                    } else if self.mouse.1 < TAB_H {
                        let n = app.tabs.len();
                        let i = if dy > 0.0 { (app.active + 1).min(n - 1) } else { app.active.saturating_sub(1) };
                        app.switch_tab(i);
                    } else {
                        let s = app.tab().scroll;
                        app.set_scroll(s + dy);
                    }
                }
                self.redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    let text = event.text.as_ref().map(|t| t.to_string());
                    self.on_key(event.logical_key.clone(), text, el);
                    self.redraw();
                }
            }
            WindowEvent::DroppedFile(p) => {
                if let Some(app) = self.app.as_mut() {
                    let u = format!("file://{}", p.display().to_string().replace('\\', "/"));
                    let ti = app.active;
                    app.navigate(ti, &u, "GET", Vec::new(), String::new(), true, 0.0);
                }
                self.redraw();
            }
            _ => {}
        }
        let _ = BAR_H;
        if self.app.as_ref().map(|a| a.quit).unwrap_or(false) {
            el.exit();
        }
    }
}

/// Headless mode: load a page and write a screenshot of the whole window.
fn screenshot(out: &str, url: &str, w: f32, h: f32, scale: f32, dark: bool, wait_ms: u64, settle_ms: u64, devtools: Option<String>) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel::<AppEvent>();
    let tx = std::sync::Mutex::new(tx);
    let sink: Sink = Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    std::env::set_var("RWB_CONFIG", std::env::temp_dir().join(format!("rwb-shot-{}", std::process::id())));
    let mut app = App::new(sink, w, h);
    app.dark = dark;
    app.open_tab(url, true);
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    // load, then let scripts settle (no events for 400 ms)
    let mut quiet_since = Instant::now();
    let started = Instant::now();
    loop {
        let next = app.poll_timers();
        app.ensure_layout();
        let now = Instant::now();
        if now > deadline || (!app.busy() && now.duration_since(quiet_since) > Duration::from_millis(400) && now.duration_since(started) > Duration::from_millis(settle_ms)) {
            break;
        }
        let wait = next.map(|n| n.saturating_duration_since(Instant::now())).unwrap_or(Duration::from_millis(50)).min(Duration::from_millis(50));
        if let Ok(e) = rx.recv_timeout(wait) {
            app.handle(e);
            quiet_since = Instant::now();
        }
    }
    app.tabs[0].holding = false;
    if let Some(p) = devtools {
        let (panel, cmds) = p.split_once(',').unwrap_or((p.as_str(), ""));
        app.open_devtools(panel);
        app.relayout();
        for c in cmds.split(',').filter(|c| !c.is_empty()) {
            if let Some(code) = c.strip_prefix("eval:") {
                app.dev_eval_code(code, true);
            } else {
                app.dev_command(c);
            }
        }
        // let console evaluations come back
        let until = Instant::now() + Duration::from_millis(600);
        while Instant::now() < until {
            app.poll_timers();
            if let Ok(e) = rx.recv_timeout(Duration::from_millis(30)) {
                app.handle(e);
            }
        }
        app.dev_refresh();
    }
    let mut pix = Pixmap::new((w * scale) as u32, (h * scale) as u32).ok_or("bad size")?;
    app.relayout();
    app.render(&mut pix, scale);
    pix.save_png(out).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(app::config_dir());
    Ok(())
}

fn usage() -> ! {
    eprintln!(
        "rwb — a lightweight web browser written from scratch in Rust\n\n\
         usage: rwb [URL]\n       rwb --screenshot out.png [--size 1200x860] [--scale 1] [--dark] [--wait ms] [--settle ms] [--devtools PANEL[,command…]] URL\n\n\
         Tabs and history are saved in {}",
        app::config_dir().display()
    );
    std::process::exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut shot = None;
    let (mut w, mut h, mut scale, mut dark, mut wait, mut settle) = (1200.0, 860.0, 1.0, false, 15000u64, 0u64);
    let mut devtools = None;
    let mut url = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut next = || {
            i += 1;
            args.get(i).cloned().unwrap_or_else(|| usage())
        };
        match a {
            "--screenshot" => shot = Some(next()),
            "--size" => {
                let s = next();
                let (a, b) = s.split_once('x').unwrap_or_else(|| usage());
                w = a.parse().unwrap_or_else(|_| usage());
                h = b.parse().unwrap_or_else(|_| usage());
            }
            "--scale" => scale = next().parse().unwrap_or_else(|_| usage()),
            "--wait" => wait = next().parse().unwrap_or_else(|_| usage()),
            "--settle" => settle = next().parse().unwrap_or_else(|_| usage()),
            "--devtools" => devtools = Some(next()),
            "--dark" => dark = true,
            "-h" | "--help" => usage(),
            "--version" => {
                println!("rwb {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => url = Some(a.to_string()),
        }
        i += 1;
    }
    if let Some(out) = shot {
        let u = url.unwrap_or_else(|| "about:home".into());
        if let Err(e) = screenshot(&out, &u, w, h, scale, dark, wait.max(settle + 1000), settle, devtools) {
            eprintln!("rwb: {}", e);
            std::process::exit(1);
        }
        return;
    }
    let el = match EventLoop::<AppEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("rwb: cannot open a display: {}", e);
            std::process::exit(1);
        }
    };
    let mut gui = Gui {
        app: None,
        proxy: el.create_proxy(),
        start_url: url.map(|u| app::normalize_input(&u)),
        window: None,
        surface: None,
        pix: None,
        mods: ModifiersState::empty(),
        mouse: (0.0, 0.0),
        dragging: false,
        drag_scrollbar: None,
        drag_split: None,
        clicks: (Instant::now(), 0, (0.0, 0.0)),
        next_anim: None,
    };
    if let Err(e) = el.run_app(&mut gui) {
        eprintln!("rwb: {}", e);
    }
}
