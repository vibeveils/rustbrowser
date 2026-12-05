# rwb — a lightweight browser engine in Rust → WebAssembly

No existing browser engine is used. The engine (`engine/`, `no_std` + `alloc`, zero dependencies) does:
URL parsing (RFC 3986), HTTP/1.1 request/response handling incl. chunked coding and redirects (RFC 9112/9110),
data: URLs (RFC 2397), cookies (RFC 6265, module included, not yet wired to requests), charset sniffing/decoding,
a WHATWG HTML tokenizer + tree builder (full entity table, adoption agency, tables, foster parenting),
CSS Syntax 3 parsing, selectors, cascade, var()/calc(), @media/@import/@supports,
and layout (block/inline, floats, positioning, lists, tables, flexbox) → display list painted on a canvas by `web/browser.js`.

## Build
    ./build.sh          # wasm engine + relay + dist/browser.html (single file)
(If the wasm32 target can't be installed, build.sh builds core/alloc from source with -Zbuild-std.)

## Run
    ./target/release/relay --root web --port 8080   # then open http://localhost:8080/
With the relay, the engine writes raw HTTP/1.1 itself and the relay just pipes bytes over TCP (TLS optional via rustls).
Without it (e.g. opening dist/browser.html directly), pages load via fetch() and are limited by CORS.

## Limitations
No JavaScript, no HTTP compression (sends Accept-Encoding: identity), no grid layout (approximated as wrapping flex),
HTTPS in the page UI currently uses fetch(); relay TLS support exists server-side but isn't wired into browser.js yet.

## CI
`.github/workflows/build.yml` runs the tests, builds the wasm engine and `dist/browser.html`, builds the relay for
Linux, macOS and Windows, and uploads everything as workflow artifacts. Pushing a tag like `v0.1.0` also publishes a GitHub Release.
