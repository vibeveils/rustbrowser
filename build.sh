#!/bin/sh
# Build the wasm engine, the relay, and a single-file standalone page.
set -e
cd "$(dirname "$0")"

# The engine is no_std; core/alloc are built from source if the prebuilt
# wasm32 standard library isn't installed (needs the rust-src component).
if rustup target list --installed 2>/dev/null | grep -q wasm32-unknown-unknown; then
  cargo build -p engine --release --target wasm32-unknown-unknown
else
  RUSTC_BOOTSTRAP=1 cargo build -p engine --release --target wasm32-unknown-unknown -Zbuild-std=core,alloc
fi
cp target/wasm32-unknown-unknown/release/engine.wasm web/engine.wasm
cargo build -p relay --release

# dist/browser.html: everything inlined (works from file:// too, in fetch mode)
mkdir -p dist
{
  sed '/<script src="scripting.js"><\/script>/,$d' web/index.html
  printf '<script type="application/octet-stream" id="engine-wasm">'
  base64 -w0 web/engine.wasm
  printf '</script>\n<script type="text/plain" id="rwb-runtime">'
  sed 's#</script#<\\/script#g' web/runtime.js
  printf '</script>\n<script>\n'
  cat web/scripting.js
  printf '\n'
  cat web/devtools.js
  printf '\n'
  cat web/menu.js
  printf '\n'
  cat web/settings.js
  printf '\n'
  cat web/browser.js
  printf '</script>\n</body>\n</html>\n'
} > dist/browser.html
ls -l web/engine.wasm target/release/relay dist/browser.html
echo "Run: ./target/release/relay --root web   then open http://localhost:8080/"
