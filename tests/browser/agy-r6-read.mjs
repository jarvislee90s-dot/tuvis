// TC14 仅使用独立影子父进程的匿名管道。普通只读入口不导入发送步骤。
import { createRequire } from "node:module";
import { createInterface } from "node:readline";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import assert from "node:assert/strict";

const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const receive = async () => (await lines.next()).value;
const evidence = (label) => console.log("evidence." + label);
async function change(command) {
  console.log(command);
  assert.equal(await receive(), "ok");
}
let phase = "init";
let browser;
try {
  const { origin, pin, a, b, mode, host } = JSON.parse(await receive());
  assert(["b14-read", "g1-offline", "g1-magpie", "b14-whole"].includes(mode));
  assert.match(origin, /^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/);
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
  page.setDefaultTimeout(9000);
  let pairs = 0,
    writes = 0,
    foreign = 0,
    board = 0,
    sse = 0;
  const views = [];
  const scopes = new Map();
  const assets = new Map();
  ctx.on("request", (req) => {
    const url = new URL(req.url());
    if (url.origin !== origin) foreign++;
    if (req.method() === "POST" && url.pathname === "/m/api/v1/pair/pin") pairs++;
    else if (!["GET", "HEAD"].includes(req.method())) writes++;
  });
  page.on("response", async (response) => {
    const url = new URL(response.url());
    const path = url.pathname;
    if (path.startsWith("/m/assets/")) assets.set(path, response);
    if (path === "/m/api/v1/sessions" && response.ok()) board++;
    if (path === "/m/api/v1/events" && response.ok()) sse++;
    if (path === "/m/api/v1/antigravity/view") {
      if (!response.ok()) return evidence("view.http" + response.status());
      const value = await response.json().catch(() => null);
      if (!value) return;
      const reason = value.operationStatus?.send?.reasonCode;
      const target = value.sessionId === a ? "A" : value.sessionId === b ? "B" : "other";
      if (/^[a-z_]+$/.test(reason)) evidence("view." + target + "." + reason);
      views.push({
        target,
        reason,
        scope: value.draftScope,
        matching:
          value.sessionId === url.searchParams.get("session_id") &&
          value.hostId === url.searchParams.get("expected_host_id"),
        ready:
          value.sendState === "ready" &&
          value.allowed?.includes("send") &&
          value.binding?.startsWith("s-"),
        ticket: !!value.binding,
        binding: value.binding,
      });
    }
  });
  phase = "assets";
  const entry = await page.goto(origin + "/m/", { waitUntil: "load" });
  const html = await readFile(new URL("../../dist-mobile/mobile.html", import.meta.url));
  assert(entry.ok() && (await entry.body()).equals(html));
  for (const ext of ["js", "css"]) {
    const path = [...html.toString().matchAll(/(?:src|href)="(\/m\/assets\/[^"]+)"/g)]
      .map((m) => m[1])
      .find((p) => p.endsWith("." + ext));
    const res = assets.get(path);
    assert(
      res?.ok() &&
        (await res.body()).equals(
          await readFile(new URL("../../dist-mobile/" + path.slice(3), import.meta.url))
        )
    );
  }
  evidence("assets.match");
  phase = "pair";
  await page.getByTestId("pin-input").fill(pin);
  await page.locator('form button[type="submit"]').click();
  await page.getByTestId("board-root").waitFor();
  assert.equal(pairs, 1);
  assert((await ctx.cookies()).some((c) => c.name === "mam_device" && c.httpOnly));
  await change("paired");
  const card = (sid) => page.getByTestId("session-open-antigravity-" + sid);
  const editor = page.locator("footer textarea");
  const button = page.locator("footer").getByRole("button", { name: "发送", exact: true });
  const reason = page.getByTestId("agy-send-unavailable");
  const recheck = page.getByTestId("agy-recheck");
  const shot = async (label) => {
    assert.equal(await page.getByTestId("pin-input").count(), 0);
    await page.screenshot({ path: join(process.env.B14_OUTPUT, label + ".png") });
  };
  async function verify(label, target, draft, code, start) {
    phase = label;
    const end = Date.now() + 24000;
    while (Date.now() < end) {
      const last = views
        .slice(start)
        .filter((v) => v.target === target)
        .at(-1);
      const ready = code === "ready";
      if (
        last?.reason === code &&
        !!last.ready === ready &&
        last.ticket === ready &&
        (await button.isVisible()) &&
        (await button.isEnabled()) === ready &&
        (ready
          ? (await reason.count()) === 0
          : (await reason.count()) === 1 &&
            (await reason.isVisible()) &&
            (await reason.getAttribute("data-reason")) === code)
      ) {
        assert(last.matching && /^[a-f0-9]{64}$/.test(last.scope));
        if (scopes.has(target)) assert.equal(scopes.get(target), last.scope);
        else scopes.set(target, last.scope);
        if (scopes.size === 2) assert.notEqual(scopes.get("A"), scopes.get("B"));
        assert.equal(await editor.inputValue(), draft);
        const body = await page.getByTestId("message-area").innerText();
        for (const part of ["question", "answer"]) {
          const other = target === "A" ? "B" : "A";
          if (
            !body.includes("r6-" + target + "-" + part) ||
            body.includes("r6-" + other + "-" + part)
          ) {
            evidence("body.mismatch." + target + "." + part);
            throw new Error();
          }
        }
        if (ready) await button.hover({ trial: true });
        else {
          const message = await reason.innerText();
          const detail = {
            service_unverified: "尚未核实 CLI 服务身份",
            service_not_started: "CLI 服务尚未启动",
            dev_test_required: "当前设备未获授权",
            window_not_connected: "原窗口未连接共享服务",
            magpie_standalone: "此窗口使用 Magpie 参数，未连接共享服务",
          };
          assert(message.includes("仅本地草稿") && message.includes(detail[code]));
        }
        await shot(label);
        evidence(label + "." + code);
        return last.binding;
      }
      await page.waitForTimeout(120);
    }
    if ((await reason.count()) === 1) {
      const code = await reason.getAttribute("data-reason");
      if (/^[a-zA-Z_]+$/.test(code)) evidence("ui." + code);
    }
    await shot(label + "-failed");
    throw new Error();
  }
  phase = "board";
  await card(a).waitFor();
  await card(b).waitFor();
  assert.equal(await page.locator('[data-testid^="session-open-"]').count(), 2);
  await change("grantA");
  if (mode === "b14-read") await change("missing");
  phase = "openA";
  await card(a).click();
  const whole = mode === "b14-whole";
  if (whole) {
    phase = "whole";
    assert.equal(foreign + writes, 0);
    const { runIsolatedWhole } = await import("./agy-r6-whole.mjs");
    const exchange = async (stage, n, id) => {
      phase = "action" + n + "-" + stage;
      assert(/^[A-Za-z0-9_-]+$/.test(id));
      console.log(stage + ":" + n + ":" + id);
      return JSON.parse(await receive());
    };
    await runIsolatedWhole({
      page,
      origin,
      session: a,
      host,
      release: (n, id) => exchange("release", n, id),
      settled: (n, id) => exchange("settled", n, id),
      capture: async (n, step) => {
        phase = "action" + n + "-" + step;
        assert.equal(foreign, 0);
        if (step === "ready") {
          const view = views.filter((v) => v.target === "A").at(-1);
          assert(view?.matching && view.ready && view.ticket);
        }
        await shot(phase);
        evidence(phase);
      },
    });
    assert.equal(writes, 4);
    await page.locator("header button").first().click();
    await card(a).waitFor();
    await card(b).waitFor();
    assert.equal(await page.locator('[data-testid^="session-open-"]').count(), 2);
    await card(b).click();
    await page.getByTestId("message-area").filter({ hasText: "r6-B-answer" }).waitFor();
    const bText = await page.getByTestId("message-area").innerText();
    assert(
      bText.includes("r6-B-question") &&
        bText.includes("r6-B-answer") &&
        !bText.includes("r6-a-") &&
        !bText.includes("r6-answer-")
    );
    await shot("B-unchanged");
    evidence("B-unchanged");
  } else {
    await editor.fill("r6-a-1");
    if (mode === "g1-magpie") {
      await verify(mode, "A", "r6-a-1", "magpie_standalone", 0);
    } else {
      const peer = mode === "g1-offline";
      const prefix = peer ? "peer-" : "";
      const checkA = (label, code, from) => verify(prefix + label, "A", "r6-a-1", code, from);
      await checkA("01-missing", peer ? "window_not_connected" : "service_unverified", 0);
      await change("healthy");
      let start = views.length;
      await recheck.click();
      const first = await checkA("02-ready", "ready", start);
      await change("offline");
      await checkA(
        "03-offline",
        peer ? "window_not_connected" : "service_not_started",
        views.length
      );
      await change("healthy");
      start = views.length;
      await recheck.click();
      const second = await checkA("04-recovered", "ready", start);
      assert(first && second && first !== second);
      evidence(prefix + "fresh-ticket");
      async function back(sid) {
        await page.locator("header button").first().click();
        await card(sid).waitFor();
      }
      phase = "openB";
      await back(b);
      await change("grantB");
      start = views.length;
      await card(b).click();
      await editor.waitFor();
      assert.equal(await editor.inputValue(), "");
      await editor.fill("r6-b-draft");
      await verify(prefix + "05-B", "B", "r6-b-draft", "ready", start);
      phase = "returnA";
      await back(a);
      await change("grantA");
      start = views.length;
      await card(a).click();
      await verify(prefix + "06-A", "A", "r6-a-1", "ready", start);
      await change("revoke");
      await verify(prefix + "07-revoked", "A", "r6-a-1", "dev_test_required", views.length);
    }
  }
  // 正常看板先靠 SSE 首帧展示，30 秒才通过 GET 对账。短场景也等到真实对账。
  if (!board) {
    await page.waitForResponse(
      (response) => new URL(response.url()).pathname === "/m/api/v1/sessions" && response.ok(),
      { timeout: 40000 }
    );
  }
  await ctx.close();
  assert.equal(foreign, 0);
  assert.equal(writes, whole ? 4 : 0);
  assert.equal(pairs, 1);
  evidence("board" + board + ".events" + sse + ".writes" + writes + ".foreign0");
  assert(board > 0 && sse > 0);
  await browser.close();
  console.log("done");
} catch {
  evidence("failed." + phase);
  process.exitCode = 1;
} finally {
  await browser?.close();
  process.stdin.destroy();
}
