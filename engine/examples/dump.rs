// Native debugging aid: lay out an HTML file and print the display list.
// usage: cargo run --example dump -- file.html [width] [stylesheet.css] [document-url]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let src = std::fs::read(&args[1]).expect("read");
    let w: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(800.0);
    let mut e = engine::Engine::new();
    e.set_body(src, "text/html; charset=utf-8");
    let info = e.load_document(args.get(4).map(|s| s.as_str()).unwrap_or("http://localhost/test.html"));
    if let Some(css) = args.get(3) {
        let css = std::fs::read(css).expect("css");
        // fill every stylesheet slot the document declared
        let n = info.matches("\"kind\":\"css\"").count().max(1);
        for id in 0..n { e.add_stylesheet(id, &css, "text/css"); }
    }
    if std::env::var("IMAGES").is_ok() {
        // pretend every image loaded at 65.8 x 58
        if let Some(p) = e.page.as_mut() {
            for v in p.images.values_mut() {
                *v = engine::layout::ImgState::Loaded(65.8, 58.0);
            }
        }
    }
    let h = e.layout(w, 600.0);
    println!("height {}", h);
    let dl = e.display_list_json(0.0, 1e9);
    for item in dl.trim_start_matches('[').trim_end_matches(']').split("],[") {
        println!("{}", item);
    }
}
