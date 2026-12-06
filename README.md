# rwb — a lightweight browser engine in Rust → WebAssembly

No existing browser engine is used. The engine (`engine/`, `no_std` + `alloc`, zero dependencies) does:
URL parsing (RFC 3986), HTTP/1.1 request/response handling incl. chunked coding and redirects (RFC 9112/9110),
data: URLs (RFC 2397), cookies (RFC 6265), charset sniffing/decoding,
a WHATWG HTML tokenizer + tree builder (full entity table, adoption agency, tables, foster parenting),
CSS Syntax 3 parsing, selectors, cascade, var()/calc(), @media/@import/@supports,
and layout (block/inline, floats, positioning, lists, tables, flexbox) → display list painted on a canvas by `web/browser.js`.

## Build
    ./build.sh          # wasm engine + relay + dist/browser.html (single file)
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

## Using it
* Follows the system light/dark setting: chrome, `prefers-color-scheme` media queries, and pages that opt in with
  `color-scheme` / `<meta name="color-scheme">` get dark default colours.
* Text selection: drag, double-click (word), triple-click (line), Ctrl/⌘+A, Ctrl/⌘+C.
* `:hover` styles, link URLs in the status bar, middle-click / Ctrl-click opens links in a new tab.
* Right-click menu: open / open in new tab / copy link address, copy, back, forward, reload, select all,
  view source, save page.
* History uses the host page's history (`#url`), so the host browser's back/forward buttons, shortcuts and gestures work,
  and reloading the tab keeps your place.

## Limitations
No JavaScript, no HTTP compression (sends Accept-Encoding: identity), CSS grid approximated as wrapping flex,
no text selection inside form fields except while editing them.

## CI
`.github/workflows/build.yml` runs the tests, builds the wasm engine and `dist/browser.html`, builds the relay for
Linux, macOS and Windows, and uploads everything as workflow artifacts. Pushing a tag like `v0.1.0` also publishes a GitHub Release.
