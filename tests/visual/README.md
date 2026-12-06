# Visual comparison tests

Renders each page natively in Chrome and inside rwb, saving both screenshots side by side.

    python3 tests/visual/server.py tests/visual/site &      # test site on :9000 (chunked responses, redirects, POST echo)
    ./target/release/relay --no-open --root web &             # rwb on :8080
    pip install playwright && playwright install chromium
    python3 tests/visual/compare.py flex  http://127.0.0.1:9000/flex.html   1050
    python3 tests/visual/compare.py flex2 http://127.0.0.1:9000/flex2.html   880
    python3 tests/visual/compare.py img   http://127.0.0.1:9000/images.html  330
    python3 tests/visual/compare.py grid  http://127.0.0.1:9000/grid.html   760
    python3 tests/visual/perf.py https://pypi.org/ https://pypi.org/project/requests/   (timing + memory over repeated visits)

Screenshots go to /tmp/shots/NAME_chrome.png and NAME_rwb.png.
(compare.py expects Chrome at /usr/bin/google-chrome; remove `executable_path` to use Playwright's Chromium.)
