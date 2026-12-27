// 只在独立影子根运行，PW 指向本机已有的 Playwright 包。
import { createRequire } from "node:module";
import { createServer } from "vite";
import { strict as assert } from "node:assert";
import path from "node:path";
const { HOME, TUVIS_HOME, TUVIS_P4_ROOT: root, PW, R6 } = process.env;
assert(root.startsWith(R6 + "/shadow/autoread-") && HOME === root + "/home" && HOME === TUVIS_HOME);
const { chromium } = createRequire(import.meta.url)(PW);
const server = await createServer({
  cacheDir: path.join(root, "vite"),
  optimizeDeps: { entries: ["tests/browser/agy-auto-read.html"] },
  server: {
    host: "127.0.0.1",
    port: 43167,
    strictPort: false,
    hmr: false,
    watch: null,
    open: false,
  },
  logLevel: "error",
});
let browser;
try {
  await server.listen();
  const origin = "http://127.0.0.1:" + server.httpServer.address().port;
  browser = await chromium.launch({
    channel: "chrome",
    headless: true,
    args: [
      "--disable-background-networking",
      "--no-proxy-server",
      "--disable-sync",
      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    ],
  });
  for (const up of [true, false]) {
    const context = await browser.newContext({
      viewport: { width: 390, height: 844 },
      locale: "zh-CN",
      isMobile: true,
      hasTouch: true,
      serviceWorkers: "block",
    });
    const errors = [];
    await context.route("**/*", (route) => {
      const req = route.request();
      if (
        req.method() === "GET" &&
        req.url().startsWith(origin + "/") &&
        !req.url().includes("/m/api/")
      )
        return route.continue();
      errors.push(req.method() + " " + req.url());
      return route.abort();
    });
    const page = await context.newPage();
    page.on("pageerror", (e) => errors.push(e.message));
    await page.goto(origin + "/tests/browser/agy-auto-read.html");
    await page.waitForFunction(() => window.observe !== undefined);
    const area = page.getByTestId("message-area");
    const measure = () =>
      area.evaluate((el) => {
        const rect = el.getBoundingClientRect();
        const answer = el.querySelector("[data-testid=msg-62]")?.getBoundingClientRect();
        return {
          top: el.scrollTop,
          height: el.clientHeight,
          gap: el.scrollHeight - el.clientHeight - el.scrollTop,
          visible: answer
            ? Math.max(0, Math.min(rect.bottom, answer.bottom) - Math.max(rect.top, answer.top))
            : 0,
        };
      });
    const initial = await measure();
    assert(initial.top > 1000 && initial.gap < 2);
    if (up) await area.evaluate((el) => (el.scrollTop -= 850));
    const before = await measure();
    await page.evaluate(() => window.observe());
    await page.getByTestId("agy-confirm-observed").waitFor();
    const observed = await measure();
    await page.getByTestId("msg-62").waitFor({ timeout: 16000 });
    const after = await measure();
    const { calls, blocked } = await page.evaluate(() => ({
      calls: window.network.calls,
      blocked: window.network.blocked,
    }));
    console.log(JSON.stringify({ up, before, observed, after, calls, blocked, errors }));
    assert.deepEqual(blocked, []);
    assert.deepEqual(errors, []);
    assert.deepEqual(
      calls.map((call) => call.kind),
      ["A", "receipt", "receipt", "A"]
    );
    assert.equal(
      await area.getByTestId("msg-61").getByText("A-user-61", { exact: true }).count(),
      1
    );
    assert.equal(
      await area.getByTestId("msg-62").getByText("A-assistant-62", { exact: true }).count(),
      1
    );
    assert(up ? Math.abs(after.top - before.top) < 2 : after.visible > 0 && after.gap < 2);
    await context.close();
  }
} finally {
  await browser?.close();
  await server.close();
}
