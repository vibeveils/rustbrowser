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
    rwb --screenshot out.png [--size 1200x860] [--scale 2] [--dark] [--wait ms] URL   # headless render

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
No JavaScript, no HTTP compression (sends Accept-Encoding: identity), container queries evaluated against the viewport,
no table-layout: fixed, no subgrid/masonry,
no text selection inside form fields except while editing them.

## CI
`.github/workflows/build.yml` runs the tests, builds the wasm engine and `dist/browser.html`, builds the relay and the
native `rwb` app for Linux, macOS and Windows (with a headless screenshot smoke test), and uploads everything as workflow artifacts. Pushing a tag like `v0.1.0` also publishes a GitHub Release.
