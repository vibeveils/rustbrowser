// Embed the web front-end (and the wasm engine, if it has been built) into the
// relay binary so it runs stand-alone, e.g. when double-clicked on Windows.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(embedded_wasm)");
    for f in ["../web/index.html", "../web/browser.js", "../web/scripting.js", "../web/devtools.js", "../web/menu.js", "../web/settings.js", "../web/runtime.js", "../web/engine.wasm"] {
        println!("cargo:rerun-if-changed={}", f);
    }
    if std::path::Path::new("../web/engine.wasm").exists() {
        println!("cargo:rustc-cfg=embedded_wasm");
    } else {
        println!("cargo:warning=web/engine.wasm not found: relay will need --root to serve the engine (run build.sh first)");
    }
}
