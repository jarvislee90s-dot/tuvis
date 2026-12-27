// 仅由隔离测试宿主经匿名管道传入本次回环地址、配对和合成目标，不接管其它浏览器。
import { createRequire } from "node:module";
import { createInterface } from "node:readline";
import { readFile } from "node:fs/promises";
import assert from "node:assert/strict";
import { join } from "node:path";
const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const receive = async () => JSON.parse((await lines.next()).value);
let phase = "init";
let browser;
try {
  const { origin, pin, kind } = await receive();
  assert.match(origin, /^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/);
  assert(["approve", "reject"].includes(kind));
  const { chromium } = createRequire(import.meta.url)(process.env.PW);
  phase = "launch";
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
  const ctx = await browser.newContext({
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
    locale: "zh-CN",
    serviceWorkers: "block",
  });
  assert.equal((await ctx.cookies()).length, 0);
  const page = await ctx.newPage();
  page.setDefaultTimeout(12000);
  const assets = new Map();
  const writes = [];
  let foreign = 0,
    pairs = 0;
  ctx.on("request", (req) => {
    const url = new URL(req.url());
    if (url.origin !== origin) foreign++;
    if (req.method() === "POST" && url.pathname === "/m/api/v1/pair/pin") pairs++;
    else if (!["GET", "HEAD"].includes(req.method())) writes.push(req);
  });
  page.on("response", (r) => {
    const path = new URL(r.url()).pathname;
    if (path.startsWith("/m/assets/")) assets.set(path, r);
    if (path.endsWith("/antigravity/view") || path.endsWith("/session-messages"))
      console.log("http." + r.status());
  });
  phase = "assets";
  const entry = await page.goto(origin + "/m/", { waitUntil: "load" });
  const html = await readFile(new URL("../../dist-mobile/mobile.html", import.meta.url));
  assert(entry.ok() && (await entry.body()).equals(html));
  for (const ext of ["js", "css"]) {
    const path = [...html.toString().matchAll(/(?:src|href)="(\/m\/assets\/[^"]+)"/g)]
      .map((m) => m[1])
      .find((p) => p.endsWith("." + ext));
    const r = assets.get(path);
    assert(
      r?.ok() &&
        (await r.body()).equals(
          await readFile(new URL("../../dist-mobile/" + path.slice(3), import.meta.url))
        )
    );
  }
  phase = "pair";
  await page.getByTestId("pin-input").fill(pin);
  await page.locator('form button[type="submit"]').click();
  await page.getByTestId("board-root").waitFor();
  assert.equal(pairs, 1);
  assert((await ctx.cookies()).some((c) => c.name === "mam_device" && c.httpOnly));
  assert(!foreign && !writes.length);
  console.log("paired");
  const { sid } = await receive();
  phase = "board";
  await page.reload({ waitUntil: "load" });
  await page.getByTestId("session-open-antigravity-" + sid).click();
  phase = "view";
  await page.getByText("执行前审核 · 读取文件", { exact: true }).waitFor();
  phase = "file";
  const card = page.getByRole("region", { name: "审批请求" });
  await card.getByText("demo.txt", { exact: true }).waitFor();
  phase = "lines";
  await card.getByText("第 1–2 行", { exact: true }).waitFor();
  phase = "buttons";
  const allow = page.getByRole("button", { name: "允许一次", exact: true });
  const reject = page.getByRole("button", { name: "拒绝", exact: true });
  assert((await allow.isEnabled()) && (await reject.isEnabled()));
  assert.equal(await page.getByRole("button", { name: /始终|永久/ }).count(), 0);
  assert(!writes.length && !foreign);
  // 只取配对完成后的已授权卡片，PIN、会话列表和工具正文均不入图。
  const capture = async (stage) => {
    if (process.env.PC_CAPTURE !== "1") return;
    assert.equal(await page.getByTestId("pin-input").count(), 0);
    await card.screenshot({
      path: join(process.env.R6, "log", "pc-" + kind + "-" + stage + ".png"),
    });
  };
  await capture("review");
  phase = "click";
  await (kind === "approve" ? allow : reject).click();
  await page.getByText(/已转交，原工具尚未确认结果/).waitFor();
  assert((await allow.isDisabled()) && (await reject.isDisabled()));
  assert.equal(writes.length, 1);
  const req = writes[0];
  assert.equal(new URL(req.url()).pathname, "/m/api/v1/antigravity/actions");
  assert.equal(req.headers()["x-tuvis-pretool"], "read-file-v1");
  const body = req.postDataJSON();
  assert(body.kind === kind && body.sessionId === sid && !req.postData().includes("demo.txt"));
  phase = "receipt";
  const receipt = page.waitForResponse(
    (r) => new URL(r.url()).pathname === "/m/api/v1/antigravity/receipt"
  );
  await page.getByRole("button", { name: "核对结果" }).click();
  const response = await receipt;
  const result = await response.json();
  assert(
    response.ok() &&
      result.state === "accepted" &&
      result.actionId === body.actionId &&
      result.sessionId === sid
  );
  assert(!foreign && pairs === 1 && writes.length === 1);
  await page.getByText(/已转交，原工具尚未确认结果/).waitFor();
  assert(
    (await card.getByRole("status").innerText()).includes(
      kind === "approve" ? "你的选择 · 允许一次" : "你的选择 · 拒绝"
    )
  );
  await capture("forwarded");
  await browser.close();
  browser = undefined;
  console.log("done");
} catch {
  console.log("failed." + phase);
  process.exitCode = 1;
} finally {
  await browser?.close();
  process.stdin.destroy();
}
