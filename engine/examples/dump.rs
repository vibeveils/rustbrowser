// Native debugging aid: lay out an HTML file and print the display list.
// usage: cargo run --example dump -- file.html [width]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let src = std::fs::read(&args[1]).expect("read");
    let w: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(800.0);
    let mut e = engine::Engine::new();
    e.set_body(src, "text/html; charset=utf-8");
    e.load_document("http://localhost/test.html");
    let h = e.layout(w, 600.0);
    println!("height {}", h);
    let dl = e.display_list_json(0.0, 1e9);
    for item in dl.trim_start_matches('[').trim_end_matches(']').split("],[") {
        println!("{}", item);
    }
}
