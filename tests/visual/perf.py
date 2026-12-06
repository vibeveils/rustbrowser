import asyncio, sys, time
from playwright.async_api import async_playwright
async def done(pg, t=60000):
    await pg.wait_for_timeout(200)
    await pg.wait_for_function("(s=>s==='Done'||s.startsWith('HTTP'))(document.getElementById('status').textContent)", timeout=t)
async def main():
    async with async_playwright() as p:
        b = await p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox", "--enable-precise-memory-info"])
        pg = await b.new_page(viewport={"width": 1100, "height": 800})
        await pg.goto("http://localhost:8080/"); await done(pg)
        pages = sys.argv[1:]
        for rnd in range(int(3)):
            for u in pages:
                t0 = time.time()
                await pg.fill("#addr", u); await pg.press("#addr", "Enter"); await done(pg)
                await pg.wait_for_timeout(800)
                info = await pg.evaluate("({mem: W.memory.buffer.byteLength>>20, heap: (performance.memory.usedJSHeapSize>>20), layout: document.getElementById('perf').textContent, imgs: state.images.size})")
                # time a hover-triggered relayout and a scroll paint
                t1 = await pg.evaluate("(()=>{const t=performance.now(); relayout(); return Math.round(performance.now()-t)})()")
                t2 = await pg.evaluate("(()=>{const t=performance.now(); for(let i=0;i<10;i++){view.scrollTop+=200; paint();} return Math.round((performance.now()-t)/10)})()")
                print(f"round {rnd} {u[:40]:40} load {time.time()-t0:5.1f}s relayout {t1}ms paint {t2}ms {info}")
        await pg.screenshot(path="/tmp/shots/perf_last.png")
        await b.close()
asyncio.run(main())
