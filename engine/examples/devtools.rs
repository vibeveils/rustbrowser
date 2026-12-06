// Write the devtools page for a document: devtools FILE.html PANEL [selector-id] > out.html
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let html = std::fs::read(&a[1]).unwrap();
    let mut e = engine::Engine::new();
    e.set_body(html, "text/html");
    e.load_document("http://example.test/page.html");
    e.layout(1000.0, 700.0);
    let panel = a.get(2).map(|s| s.as_str()).unwrap_or("elements");
    e.devtools_command(&format!("panel/{}", panel));
    if let Some(id) = a.get(3) {
        // find the element with this id attribute
        let snap = e.js_snapshot();
        let pat = format!("[\"id\",\"{}\"]", id);
        let pos = snap.find(&pat).unwrap();
        let start = snap[..pos].rfind("[").unwrap();
        let start = snap[..start].rfind("[").unwrap();
        let n: usize = snap[start + 1..].split(',').next().unwrap().parse().unwrap();
        e.devtools_command(&format!("reveal/{}", n));
        if let Some(side) = a.get(4) {
            e.devtools_command(&format!("side/{}", side));
        }
    }
    let extra = r#"{"js":"running","console":[["log","hello from the page"],["input","1 + 1"],["result","2"],["warn","careful"],["error","TypeError: x is undefined"]],
      "network":[{"url":"http://example.test/page.html","method":"GET","status":200,"type":"document","size":5120,"ms":42},{"url":"http://example.test/app.js","method":"GET","status":404,"type":"script","size":120,"ms":12}],
      "cookies":[["sid","abc","example.test","/",null,false,true]],"local":[["theme","dark"]],"session":[]}"#;
    print!("{}", e.devtools_html(extra));
}
