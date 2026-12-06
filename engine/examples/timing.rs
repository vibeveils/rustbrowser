// Time style vs layout for an HTML file + one stylesheet (native build).
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let html = std::fs::read(&a[1]).unwrap();
    let css = std::fs::read(&a[2]).unwrap();
    let mut e = engine::Engine::new();
    e.set_body(html, "text/html; charset=utf-8");
    let r = e.load_document("https://pypi.org/project/requests/");
    // fill every css slot with the same sheet (good enough for timing)
    for id in 0..8 { e.add_stylesheet(id, &css, "text/css"); }
    let _ = r;
    for i in 0..3 {
        let t = std::time::Instant::now();
        let h = e.layout(1100.0, 800.0);
        println!("layout #{} {:?} height {}", i, t.elapsed(), h);
    }
}
