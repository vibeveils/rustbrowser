# rwb — a lightweight browser engine in Rust (WebAssembly page + native app)

No existing browser engine is used. The engine (`engine/`, `no_std` + `alloc`, zero dependencies) does:
URL parsing (RFC 3986), HTTP/1.1 request/response handling incl. chunked coding and redirects (RFC 9112/9110),
data: URLs (RFC 2397), cookies (RFC 6265), charset sniffing/decoding,
a WHATWG HTML tokenizer + tree builder (full entity table, adoption agency, tables, foster parenting),
CSS Syntax 3 parsing, native CSS nesting, selectors, cascade, var()/calc(), @media/@import/@supports/@container, @font-face web fonts,
and layout (block/inline, floats, positioning, lists, tables, flexbox, CSS grid incl. named areas and auto-fill/auto-fit) → display list painted on a canvas by `web/browser.js`.

The same engine ships two ways:
* **Web**: compiled to WebAssembly and run inside a web page (`web/`, `dist/browser.html`, or the `relay`).
* **Native app** (`native/`, binary `rwb`): a desktop window for Linux, macOS and Windows. It's still not a web view:
  winit gives it a window, our own painter rasterises the display list with tiny-skia, text is shaped from system font
  files (fontdb + ab_glyph), images are decoded with `image`/resvg, and HTTP goes straight over TCP/TLS (rustls).

## Build
    ./build.sh                       # wasm engine + relay + dist/browser.html (single file)
    cargo build -p rwb --release     # native app → target/release/rwb
(If the wasm32 target can't be installed, build.sh builds core/alloc from source with -Zbuild-std.)

## Run
Double-click the relay (or run `relay`), and it opens http://localhost:8080/ in your default browser.
The web page and the wasm engine are built into the relay binary, so it works from any folder.

    relay [--port 8080] [--root web] [--no-open]

* `--root DIR` serves files from DIR instead of the built-in copies (handy while developing).
* With the relay, the engine writes every HTTP/1.1 request itself (with its own RFC 6265 cookie jar) and parses the raw
  response; the relay only pipes bytes over TCP, or over TLS for https:// (rustls). It honours `HTTPS_PROXY`/`NO_PROXY`
  and extra root certificates from `SSL_CERT_FILE`.
* Without the relay (e.g. opening `dist/browser.html` directly), pages load via fetch() and are limited by CORS.

### Native app
    rwb [URL]
    rwb --screenshot out.png [--size 1200x860] [--scale 2] [--dark] [--wait ms] [--settle ms] [--devtools PANEL[,cmd…]] URL   # headless render

Tabs and history are saved to `history.json` / `session.json` in `%APPDATA%\rwb`, `~/Library/Application Support/rwb`
or `~/.config/rwb` (override with `RWB_CONFIG`). You can drop a file on the window to open it, and `file://` directories get a listing.
Web fonts: TrueType/OpenType/WOFF (not WOFF2 yet).

## Tabs and history
* Tabs with their own back/forward stacks: Ctrl+T / Ctrl+W (web page: Alt+T / Alt+W, since the host browser keeps
  Ctrl+T), Ctrl+Tab / Ctrl+PgUp / Ctrl+PgDn, Ctrl+1…9 (web: Alt+1…9), middle-click a tab to close it, and middle-click
  or Ctrl-click a link to open it in a background tab.
* Back/forward: toolbar buttons, Alt+←/→, Backspace (native).
* Global browsing history at `about:history` (Ctrl+H / Alt+H) with search and "Clear browsing history".
* Open tabs and their history are restored on the next start.
* In the web build all of this lives inside the page: it never adds entries to the host browser's history and
  doesn't change the host page URL. Opening `index.html#https://example.com/` still works as a deep link.

## JavaScript
Pages can run scripts. The DOM, events and window APIs are this project's own implementation (`web/runtime.js`,
shared by both builds); the ECMAScript engine underneath is:
* **Desktop app:** V8 (the `v8` crate) — one isolate per page, on its own thread.
* **Web version:** the host browser's own JS engine (V8 in Chrome), because V8 can't run inside WebAssembly. Scripts
  run in a Worker inside a hidden `<iframe sandbox="allow-scripts">`.

The runtime keeps a mirror of the document; DOM changes go back to the Rust engine as validated mutation records, and
the engine sends element geometry after each layout. Supported: the DOM (Node/Element/Document, innerHTML via the
engine's own HTML parser, selectors, classList/dataset/style, templates, forms), events with capture/bubble and
default actions, `on…` attributes, timers and `requestAnimationFrame`, `fetch`/`XMLHttpRequest`, cookies,
`localStorage`/`sessionStorage`, `history.pushState` and `popstate`, `location`, MutationObserver,
Resize/IntersectionObserver (approximate), custom elements (no shadow DOM), `document.write` while loading, DOMParser,
URL/TextEncoder/atob/crypto.getRandomValues and friends. Tested with jQuery, Vue 3, React 18, Alpine.js, htmx and lodash.

### Security model
Everything a script asks for arrives at the browser as a message, and is treated as untrusted (page code can tamper with
anything in its own realm, including the runtime):
* **Isolation.** Desktop: a fresh V8 isolate and context per document; the realm has plain ECMAScript plus five host
  functions (send, parse, exec, resolve, random), with no file, process or network access. Web: an opaque-origin
  sandboxed iframe (no access to the browser page, its storage or cookies) with a CSP that forbids every network request
  (`connect-src 'none'`, no remote scripts, images, frames or forms); in the worker, `fetch`, XHR, WebSocket,
  `importScripts`, IndexedDB, caches, BroadcastChannel and `postMessage` are removed before any page code runs.
* **Network.** Script requests are made by the browser: http(s) and data: only, no file:; mixed content blocked;
  same-origin policy with CORS (preflights, `Access-Control-Allow-*` checks, only safelisted/exposed response headers,
  credentials modes); forbidden request headers dropped; `Set-Cookie` never reaches scripts.
* **Cookies & storage.** `document.cookie` never shows or overwrites HttpOnly cookies. Storage is partitioned by origin
  with a 5 MB quota; opaque origins (data:) get none.
* **Navigation.** Scripts may navigate only to http(s) (and file: from file: pages). Built-in pages
  (`about:history` …) can't be opened or driven by scripts. `pushState` must stay same-origin. Popups need a click or key
  press, one per gesture. `alert`/`confirm`/`prompt` show a bar in the browser's own UI (dialogs answer Cancel).
* **Limits.** Desktop: 256 MB JS heap and 512 MB of ArrayBuffers per page; any task running longer than 5 s is
  terminated (`while(true){}`); message sizes and rates are capped. Web: a heartbeat removes a worker that stops
  responding for 5 s (memory is bounded only by the host browser).
### Controlling scripts
The **JS** badge next to the address bar shows the page's script state (▶ running, ⏸ paused, ✕ stopped, ⊘ blocked or
disabled) and opens a menu:
* **Pause / Resume** (also **F8**). In the desktop app, pausing interrupts a running script immediately — even one stuck
  in an endless loop — via a V8 interrupt; nothing runs (events, timers, network callbacks) until you resume, and paused
  time doesn't count towards the 5 s limit. In the web version, pausing takes effect between tasks (a Worker cannot be
  interrupted mid-task), so a script that never yields is still stopped after 5 s.
* **Stop scripts**: ends the page's runtime for good (reload to run them again).
* **Block JavaScript on this site** / **Allow** (per origin, remembered), and **Disable JavaScript everywhere**.

## Menu and find in page
The **⋮** button at the right of the toolbar opens the main menu: new/close tab, history, find in page, save page,
view source, select all, reload, developer tools, console, inspect element, pause/resume and enable/disable JavaScript,
*Settings* and *Keyboard shortcuts* (`about:shortcuts`, listing every shortcut of the build you're using). Each item shows its
shortcut.

**Find in page** (Ctrl+F): highlights every match (the current one in orange) with a match count; Enter / Shift+Enter or
F3 / Shift+F3 (also Ctrl+G) move between matches, Esc closes. Matching is case-insensitive and works across line wraps.
It starts from the selected text, if any.

## Settings
*Settings* in the ⋮ menu (Ctrl+, in the desktop app, **Alt+,** in the web version; also *JavaScript settings…* in the JS
menu) opens `about:settings`, an engine-rendered page with:
* **Appearance**: theme — System (follows the OS light/dark setting), Light or Dark.
* **On startup**: reopen the tabs from last time or open the home page; the home page address (used by ⌂ too).
* **JavaScript**: allow sites to run scripts, and the list of sites where JavaScript is blocked (add / unblock).
* **Privacy and data**: clear history, cookies, site storage (local storage), or everything; *Reset settings*.

The desktop app saves these in `settings.json` in its config folder; the web version keeps them in the host page's
`localStorage`. Changes are only accepted from the settings page itself: its form carries a secret token generated
per session, so a link or form on another page that points at `about:settings?…` cannot change anything.

## Developer tools
**F12** or Ctrl+Shift+I (web version: **Alt+I**) opens a docked pane; Ctrl+Shift+J / Alt+J opens the console and
Ctrl+Shift+C / Alt+C the element picker; right-click → *Inspect element* works too. The tools are themselves a web page
generated by the engine (`engine/src/devtools.rs`) and rendered by it, so both builds share them:
* **Elements**: the live DOM tree (including changes made by scripts), with the selected element highlighted in the page
  (margin, border, padding and content boxes, size label); hover a node to highlight it. Sidebar: **Styles** (the rules
  that apply, in cascade order, with their origin and overridden declarations struck out), **Computed**, **Box model**,
  **Attributes**. *Edit attribute*, *Edit text* and *Delete element* work through the console.
* **Console**: messages, warnings and errors from the page, filters, and a JavaScript prompt that evaluates in the page
  (`$0` = selected element, `$()`, `$$()`, `$_`, `inspect()`, `copy()`, history with ↑/↓). On a page without scripts the
  prompt starts a runtime on demand.
* **Network**: every request of the document (document, stylesheets, images, fonts, scripts, `fetch`/XHR with their CORS
  type), status, size and time.
* **Sources**: the page's inline and external scripts with line numbers.
* **Storage**: cookies for the page (HttpOnly included — they're shown to you, never to scripts), local and session
  storage with *Clear*.

## Loading behaviour
Like other browsers, rwb keeps the previous page on screen while the next one loads ("paint holding") and only shows
the new page once its stylesheets have arrived (capped at 3 s), waiting up to 1 s more for web fonts; images stream in
afterwards. The reload button becomes a stop button while loading (Esc also stops).
Computed styles are cached, so image loads, hovering and scrolling don't redo the cascade; tiled backgrounds are
painted with canvas patterns; image and font memory is released on every navigation.

## Using it
* Follows the system light/dark setting: chrome, `prefers-color-scheme` media queries, and pages that opt in with
  `color-scheme` / `<meta name="color-scheme">` get dark default colours.
* Text selection: drag, double-click (word), triple-click (line), Ctrl/⌘+A, Ctrl/⌘+C.
* `:hover` styles, link URLs in the status bar, middle-click / Ctrl-click opens links in a new tab.
* Right-click menu: open / open in new tab / copy link address, copy, back, forward, reload, select all,
  view source, save page.

## Images
PNG, JPEG, GIF (animated, decoded frame by frame with WebCodecs), WebP, AVIF, BMP, ICO and SVG — as `<img>`,
CSS backgrounds, and inline `<svg>` (serialised by the engine, with `currentColor` and `<use>` sprite references).
Image types are sniffed from the bytes when servers mislabel them.

## Limitations
JavaScript: no ES modules (`type="module"` scripts are skipped; `nomodule` fallbacks run), no shadow DOM, no canvas 2D,
no WebSocket, synchronous XHR not supported, layout queries (`getBoundingClientRect` …) reflect the last layout.
No HTTP compression (sends Accept-Encoding: identity), container queries evaluated against the viewport,
no table-layout: fixed, no subgrid/masonry,
no text selection inside form fields except while editing them.

## Tests
    cargo test -p engine                 # engine unit tests
    tests/js/fetch-libs.sh               # once: jQuery, Vue, React, Alpine, htmx, lodash from npm
    node tests/js/harness.js             # runtime.js against the wasm engine in a bare realm (DOM, events, libraries)
    python3 tests/js/web_test.py         # web build in headless Chrome (needs the relay and the test servers)
    python3 tests/js/web_devtools.py     # developer tools and pause/resume/stop/block in the web build
    tests/js/native_devtools.py          # the same in the desktop app under Xvfb (real mouse and keyboard input)
    python3 tests/web_menu_find.py       # ⋮ menu and find in page (web); tests/native_menu_find.py for the desktop app
    python3 tests/web_settings.py        # settings page (web); tests/native_settings.py for the desktop app
    tests/js/sec/*.html                  # security checks (served by tests/js/secserver.py on two origins)

## CI
`.github/workflows/build.yml` runs the tests, builds the wasm engine and `dist/browser.html`, builds the relay and the
native `rwb` app for Linux, macOS and Windows (with a headless screenshot smoke test), and uploads everything as workflow artifacts. Pushing a tag like `v0.1.0` also publishes a GitHub Release.
