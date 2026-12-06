# Render a page natively in Chrome and inside rwb; save both screenshots.
import asyncio, sys
from playwright.async_api import async_playwright
async def main(name, url, h):
    async with async_playwright() as p:
        b = await p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
        pg = await b.new_page(viewport={"width": 800, "height": h})
        await pg.goto(url); await pg.wait_for_timeout(500)
        await pg.screenshot(path=f"/tmp/shots/{name}_chrome.png")
        pg2 = await b.new_page(viewport={"width": 800, "height": h + 80})
        errs=[]; pg2.on("pageerror", lambda e: errs.append(str(e))); pg2.on("console", lambda m: errs.append(m.text) if m.type in ("error","warning") else None)
        await pg2.goto("http://localhost:8080/#" + url)
        await pg2.wait_for_function("(s=>s==='Done'||s.startsWith('HTTP'))(document.getElementById('status').textContent)", timeout=20000)
        await pg2.wait_for_timeout(800)
        await pg2.screenshot(path=f"/tmp/shots/{name}_rwb.png")
        print(errs)
        await b.close()
asyncio.run(main(sys.argv[1], sys.argv[2], int(sys.argv[3])))
