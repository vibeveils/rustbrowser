import http.server, os, sys
ROOT = sys.argv[1]
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def chunked(self, status, ctype, body, extra=()):
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Transfer-Encoding", "chunked")
        for k, v in extra: self.send_header(k, v)
        self.send_header("Connection", "close")
        self.end_headers()
        for i in range(0, len(body), 37):
            part = body[i:i+37]
            self.wfile.write(b"%x;ext=1\r\n" % len(part) + part + b"\r\n")
        self.wfile.write(b"0\r\nX-Trailer: yes\r\n\r\n")
    def do_GET(self):
        p = self.path.split("?")[0]
        if p == "/redirect":
            self.send_response(302); self.send_header("Location", "/index.html"); self.send_header("Content-Length", "0"); self.end_headers(); return
        f = os.path.join(ROOT, (p.lstrip("/") or "index.html"))
        if not os.path.isfile(f):
            self.chunked(404, "text/html", b"<h1>404</h1>"); return
        ct = {"html": "text/html", "css": "text/css", "png": "image/png", "svg":"image/svg+xml", "gif":"image/gif", "jpg":"image/jpeg"}.get(f.rsplit(".",1)[-1], "application/octet-stream")
        if f.endswith("index.html"): ct = "text/html"  # charset from <meta>
        self.chunked(200, ct, open(f, "rb").read())
    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0)); body = self.rfile.read(n)
        self.chunked(200, "text/html; charset=utf-8", b"<title>Echo</title><h1>POST received</h1><pre>" + body + b"</pre><p>Content-Type: " + self.headers.get("Content-Type","").encode() + b"</p>")
http.server.ThreadingHTTPServer(("127.0.0.1", 9000), H).serve_forever()
