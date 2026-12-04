#!/usr/bin/env node
// T05 两页真机回归：**自驱动**真实浏览器 + 本地 stub 服务器。
//
// 验证目标（跨页持久发送槽，C-5 / T05）：
//   1. 两个同源标签同时提交同一内容：服务器实际只收到 **1 笔** POST，且不同
//      actionId 恒为 1（同一 ID 的第二次 POST 也算失败）。
//   2. 首笔 ACK 丢失（502）后：两页刷新 → 恢复同一原动作（发送禁用）→ 再点发送
//      + 手动再核对 → POST 总数不变，只读核对全部按原 actionId。
//   3. 存储故障（indexedDB 不可用）→ 零 POST 并显示明确原因。
//
// 权威计数 = stub 服务器的 `/__t05/log`（每笔写 POST 一条，不合并、不去重）；
// 绝不从 UI 猜 POST 数。
//
// 驱动：Node 内置 WebSocket + Chrome DevTools Protocol（不依赖项目依赖）。
// 默认用 `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`；
// 可用 `T05_CHROME=/path/to/chrome` 覆盖。PWA 安装态无法自动驱动（如实标注）。
//
// 用法：
//   pnpm build:mobile
//   node scripts/t05-two-page-send.mjs                 # 20 轮并发 + 20 轮 ACK 丢失
//   node scripts/t05-two-page-send.mjs --rounds=5 --ack-rounds=5 --verbose
//
// 退出码：0 = 全部 PASS；1 = 有失败；2 = 环境缺失（无 Chrome / 无产物）。
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve, sep } from "node:path";
import { spawn } from "node:child_process";

const args = new Map();
for (const raw of process.argv.slice(2)) {
  const [flag, value] = raw.replace(/^--/, "").split("=");
  args.set(flag, value ?? "true");
}

const PORT = Number(args.get("port") ?? 4187);
const ROOT = resolve(args.get("dir") ?? "dist-mobile");
const ROUNDS = Number(args.get("rounds") ?? 20);
const ACK_ROUNDS = Number(args.get("ack-rounds") ?? 20);
const VERBOSE = args.has("verbose");
const CHROME =
  process.env.T05_CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const ORIGIN = `http://127.0.0.1:${PORT}`;
const PAGE = `${ORIGIN}/m/`;

/** 动作结果模式：accepted | hang | unknown（502）| drop（仅参考：Chrome 传输层会重试） */
let mode = "accepted";
/** 会话是否「有唯一 primaryTurn」：true → 面板走入队（enqueue），false → 直发。 */
let running = false;

if (!existsSync(join(ROOT, "mobile.html"))) {
  console.error(`[t05] dist-mobile/mobile.html 不存在（${ROOT}）。先运行：pnpm build:mobile`);
  process.exit(2);
}
if (!existsSync(CHROME)) {
  console.error(`[t05] 找不到 Chrome：${CHROME}（可用 T05_CHROME 指定）`);
  process.exit(2);
}

// ============================================================
// stub 服务器（与手工夹具同形；/__t05/log 是 POST 计数的唯一权威）
// ============================================================
const HOST_ID = "host-t05-two-page";
const SID = "session_0000000000000000000000000000000a";
const GENERATION = 3;
const SESSION_CARD = `session-open-zcode-${SID}`;

const CAPABILITIES = Object.fromEntries(
  [
    "send",
    "singleSelect",
    "multiSelect",
    "freeText",
    "interrupt",
    "approvalReply",
    "model",
    "thoughtLevel",
    "queueEdit",
    "queueNow",
    "queueResume",
    "mode",
  ].map((name) => [name, { enabled: true, reasonCode: null }])
);

const SESSION = {
  id: SID,
  agentType: "zcode",
  projectName: "t05-project",
  projectPath: "/tmp/t05-project",
  title: "T05 two-page send",
  gitBranch: null,
  githubUrl: null,
  status: "idle",
  lastMessage: null,
  lastMessageRole: null,
  lastMessageSubagentReport: false,
  flapFromSubagentActivity: false,
  lastActivityAt: "2026-12-04T00:00:00Z",
  pid: 1,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "app",
  jumpSupported: false,
  unread: false,
};

const hostPayload = () => ({
  host: {
    hostId: HOST_ID,
    name: "t05-stub",
    platform: "macos",
    version: "0.0.0-t05",
    bootId: "boot-t05",
  },
  enabledTools: ["zcode"],
  installedTools: ["zcode"],
  desktopLanguage: "zh",
  manualLanguage: null,
});

const sessionsPayload = () => ({
  sessions: [SESSION],
  totalCount: 1,
  waitingCount: 0,
  hostId: HOST_ID,
});

const zcodeSessionPayload = () => ({
  sessionId: SID,
  generation: GENERATION,
  revision: 1,
  ready: true,
  pending: [],
  control: {
    activeWorks: running ? [{ kind: "primaryTurn", foregroundExecutionId: "exec-t05" }] : [],
  },
  selection: null,
  capabilities: CAPABILITIES,
});

const localQueuePayload = () => ({
  sessionId: SID,
  version: 1,
  autoDrain: true,
  pauseReason: null,
  items: [],
  recoverableEdits: [],
});

/** 实际写请求账本（每笔 POST 一条） + 只读核对账本。 */
const posts = [];
const reads = [];

function json(res, status, body) {
  res.writeHead(status, { "content-type": "application/json", "cache-control": "no-store" });
  res.end(JSON.stringify(body));
}

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".webmanifest": "application/manifest+json",
  ".woff2": "font/woff2",
};

async function serveStatic(pathname, res) {
  let rel = pathname;
  if (rel === "/" || rel === "/m" || rel === "/m/") rel = "/mobile.html";
  else if (rel.startsWith("/m/")) rel = rel.slice(2);
  const file = normalize(join(ROOT, rel));
  if (!file.startsWith(ROOT + sep) && file !== join(ROOT, "mobile.html")) {
    res.writeHead(403).end("forbidden");
    return;
  }
  try {
    const data = await readFile(file);
    res.writeHead(200, {
      "content-type": MIME[extname(file)] ?? "application/octet-stream",
      "cache-control": "no-store",
    });
    res.end(data);
  } catch {
    res.writeHead(404, { "content-type": "text/plain" }).end("not found");
  }
}

const server = createServer(async (req, res) => {
  const url = new URL(req.url ?? "/", ORIGIN);
  const pathname = url.pathname;

  if (pathname === "/__blank") {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end("<!doctype html><title>blank</title>");
    return;
  }
  if (pathname === "/__t05/log") return json(res, 200, { mode, posts, reads });
  if (pathname === "/__t05/reset") {
    posts.length = 0;
    reads.length = 0;
    return json(res, 200, { ok: true });
  }
  if (pathname === "/__t05/mode") {
    const next = url.searchParams.get("mode");
    if (next !== null) mode = next;
    return json(res, 200, { ok: true, mode });
  }
  if (pathname === "/__t05/running") {
    running = url.searchParams.get("on") === "1";
    return json(res, 200, { ok: true, running });
  }

  if (!pathname.startsWith("/m/api/v1/")) return serveStatic(pathname, res);
  if (VERBOSE) console.log(`[t05] api ${req.method} ${pathname}`);

  // ---- 只读接口（最小形状） ----
  if (pathname === "/m/api/v1/host") return json(res, 200, hostPayload());
  if (pathname === "/m/api/v1/sessions") return json(res, 200, sessionsPayload());
  if (pathname === "/m/api/v1/channel")
    return json(res, 200, { via: "lan", limited: false, est_mbps_down: 100, est_mbps_up: 100 });
  if (pathname === "/m/api/v1/ui-config")
    return json(res, 200, {
      daySkin: "lpaper",
      nightSkin: "npaper",
      font: "std",
      radius: 12,
      accent: "edge",
      hostId: HOST_ID,
    });
  if (pathname === "/m/api/v1/events") {
    res.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-store",
      connection: "keep-alive",
    });
    res.write(`event: snapshot\ndata: ${JSON.stringify(sessionsPayload())}\n\n`);
    return;
  }
  if (
    pathname === "/m/api/v1/session-messages" ||
    pathname === "/m/api/v1/session-messages/guarded"
  )
    return json(res, 200, { messages: [], truncated: false });
  if (pathname === "/m/api/v1/session-files" || pathname === "/m/api/v1/session-files/guarded")
    return json(res, 200, { files: [], truncated: false, degraded: false });
  if (pathname === "/m/api/v1/session-subagents") return json(res, 200, { subagents: [] });
  if (pathname === "/m/api/v1/session-artifacts") return json(res, 200, { artifacts: [] });
  if (pathname === "/m/api/v1/zcode/connection")
    return json(res, 200, {
      state: "paired",
      generation: GENERATION,
      reasonCode: null,
      deviceLabel: "t05-stub",
    });
  if (pathname === "/m/api/v1/zcode/session") return json(res, 200, zcodeSessionPayload());
  if (pathname === "/m/api/v1/zcode/local-queue") return json(res, 200, localQueuePayload());
  if (pathname === "/m/api/v1/zcode/local-queue/recovery")
    return json(res, 200, {
      priority: [],
      manualStopRequestId: null,
      dispatchActionId: null,
      unconfirmedActionId: null,
    });
  if (pathname === "/m/api/v1/session-mode")
    return json(res, 200, {
      tool: "zcode",
      current: null,
      currentLabel: null,
      readback: false,
      switchKind: "unsupported",
      structure: "none",
      groups: [],
    });
  if (pathname === "/m/api/v1/official-control")
    return json(res, 200, { configState: "missing", url: null });
  if (pathname === "/m/api/v1/zcode/events") {
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
    return;
  }

  // ---- 只读核对（按原 ID）：404 不是终态证据 ----
  if (pathname === "/m/api/v1/zcode/actions/verify/guarded") {
    reads.push({ path: pathname, actionId: url.searchParams.get("actionId"), at: Date.now() });
    return json(res, 404, { error: "no_session" });
  }
  if (pathname === "/m/api/v1/zcode/local-queue/operations/guarded") {
    reads.push({ path: pathname, requestId: url.searchParams.get("requestId"), at: Date.now() });
    return json(res, 404, { error: "no_session" });
  }

  // ---- 写接口（唯一被计数的地方） ----
  if (
    req.method === "POST" &&
    (pathname === "/m/api/v1/zcode/actions" || pathname === "/m/api/v1/zcode/local-queue/enqueue")
  ) {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    let body;
    try {
      body = raw === "" ? null : JSON.parse(raw);
    } catch {
      body = null;
    }
    const id = String(body?.actionId ?? body?.requestId ?? "");
    posts.push({
      seq: posts.length + 1,
      path: pathname,
      actionId: body?.actionId ?? null,
      requestId: body?.requestId ?? null,
      at: Date.now(),
    });
    if (mode === "hang") return; // 永不响应
    if (mode === "drop") {
      // 仅参考：Chrome 传输层会对同一 POST 重试（同 actionId），不必据此判应用重投。
      req.socket.destroy();
      return;
    }
    if (mode === "unknown") return json(res, 502, { error: "gateway_lost" });
    if (pathname.endsWith("/enqueue")) {
      // 生产契约：入队回执是**顶层** EnqueueReceipt（itemId/itemVersion/
      // queueVersion/position），不是嵌套在 `receipt` 下。
      return json(res, 200, {
        requestId: id,
        sessionId: SID,
        kind: "enqueue",
        state: "completed",
        itemId: "item-1",
        itemVersion: 1,
        queueVersion: 2,
        position: 1,
      });
    }
    return json(res, 200, {
      actionId: id,
      sessionId: SID,
      generation: GENERATION,
      kind: "send",
      state: "accepted",
      reasonCode: null,
    });
  }

  console.warn(`[t05] unimplemented API: ${req.method} ${pathname}`);
  json(res, 200, {});
});

// ============================================================
// 最小 CDP 客户端（Node 22 内置 WebSocket）
// ============================================================
class Cdp {
  constructor(url) {
    this.socket = new WebSocket(url);
    this.nextId = 0;
    this.pending = new Map();
  }

  async open() {
    await new Promise((resolveOpen, rejectOpen) => {
      this.socket.onopen = () => resolveOpen();
      this.socket.onerror = (event) => rejectOpen(new Error(`cdp socket error: ${String(event)}`));
    });
    this.socket.onmessage = (event) => {
      const message = JSON.parse(String(event.data));
      if (message.id && this.pending.has(message.id)) {
        const { resolve: resolveCall, reject: rejectCall } = this.pending.get(message.id);
        this.pending.delete(message.id);
        if (message.error) rejectCall(new Error(JSON.stringify(message.error)));
        else resolveCall(message.result);
      }
    };
  }

  send(method, params = {}, sessionId) {
    const id = ++this.nextId;
    const payload = { id, method, params };
    if (sessionId !== undefined) payload.sessionId = sessionId;
    this.socket.send(JSON.stringify(payload));
    return new Promise((resolveCall, rejectCall) => {
      this.pending.set(id, { resolve: resolveCall, reject: rejectCall });
    });
  }
}

const delay = (ms) => new Promise((resolveDelay) => setTimeout(resolveDelay, ms));

async function launchChrome(profileDir) {
  const child = spawn(
    CHROME,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--remote-debugging-port=0",
      `--user-data-dir=${profileDir}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] }
  );
  const endpoint = await new Promise((resolveEndpoint, rejectEndpoint) => {
    let buffer = "";
    const timer = setTimeout(
      () => rejectEndpoint(new Error("Chrome DevTools endpoint timeout")),
      20000
    );
    child.stderr.on("data", (chunk) => {
      buffer += String(chunk);
      const match = buffer.match(/DevTools listening on (ws:\/\/\S+)/);
      if (match) {
        clearTimeout(timer);
        resolveEndpoint(match[1]);
      }
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      rejectEndpoint(new Error(`Chrome exited early (${code})`));
    });
  });
  return { child, endpoint };
}

async function openTarget(cdp, url) {
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  return { targetId, sessionId, url };
}

async function evaluate(cdp, sessionId, expression, awaitPromise = true) {
  const result = await cdp.send(
    "Runtime.evaluate",
    { expression, awaitPromise, returnByValue: true },
    sessionId
  );
  if (result.exceptionDetails) {
    throw new Error(
      `eval failed: ${result.exceptionDetails.exception?.description ?? result.exceptionDetails.text}`
    );
  }
  return result.result?.value;
}

async function waitFor(cdp, sessionId, expression, timeoutMs = 20000, label = expression) {
  const started = Date.now();
  let lastError = null;
  while (Date.now() - started < timeoutMs) {
    try {
      if (await evaluate(cdp, sessionId, expression)) return;
      lastError = null;
    } catch (error) {
      lastError = error;
    }
    await delay(80);
  }
  throw new Error(`timeout waiting for ${label}${lastError ? ` (${lastError.message})` : ""}`);
}

const elExists = (testId) => `(() => !!document.querySelector('[data-testid="${testId}"]'))()`;
const elEnabled = (testId) =>
  `(() => { const el = document.querySelector('[data-testid="${testId}"]'); return !!el && !el.disabled; })()`;
const clickExpr = (testId) =>
  `(() => { const el = document.querySelector('[data-testid="${testId}"]'); if (!el) return false; el.click(); return true; })()`;
const setDraftExpr = (text) => `(() => {
  const el = document.querySelector('[data-testid="zcode-draft"]');
  if (!el) return false;
  const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set;
  setter.call(el, ${JSON.stringify(text)});
  el.dispatchEvent(new Event('input', { bubbles: true }));
  return true;
})()`;

// 只清**本夹具的发送槽**：不碰应用自己的偏好/配置库（并行任务可能用 IDB 存偏好，
// 全库清空会让新页面打开时卡在已删除的库上）。
const SLOT_DB_NAME = "tuvis-mobile-send-slot";
const RESET_STORAGE_EXPR = `(async () => {
  try {
    const stale = [];
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (key !== null && key.startsWith('tuvis.mobile.slot.hint.v1:')) stale.push(key);
    }
    for (const key of stale) localStorage.removeItem(key);
  } catch {}
  try {
    await new Promise((res) => {
      const request = indexedDB.deleteDatabase('${SLOT_DB_NAME}');
      request.onsuccess = request.onerror = request.onblocked = () => res(null);
    });
  } catch {}
  return true;
})()`;

/** 诊断：读该页可见的槽库（库名 + 记录的 key/actionId/phase/target）。 */
const SLOT_SNAPSHOT_EXPR = `(async () => {
  const names = ((await indexedDB.databases?.()) ?? []).map((d) => d.name);
  const name = 'tuvis-mobile-send-slot';
  if (!names.includes(name)) return { names, records: [] };
  const db = await new Promise((res, rej) => {
    const request = indexedDB.open(name);
    request.onsuccess = () => res(request.result);
    request.onerror = () => rej(request.error);
  });
  const records = await new Promise((res, rej) => {
    if (!db.objectStoreNames.contains('slots')) return res([]);
    const tx = db.transaction('slots', 'readonly');
    const read = tx.objectStore('slots').getAll();
    read.onsuccess = () => res(read.result ?? []);
    read.onerror = () => rej(read.error);
  });
  db.close();
  return {
    names,
    records: records.map((r) => ({ key: r.key, actionId: r.actionId, phase: r.phase, target: r.target })),
  };
})()`;

async function fetchLedger() {
  const response = await fetch(`${ORIGIN}/__t05/log`);
  return response.json();
}

async function setMode(next) {
  await fetch(`${ORIGIN}/__t05/mode?mode=${encodeURIComponent(next)}`, { method: "POST" });
  mode = next;
}

async function resetLedger() {
  await fetch(`${ORIGIN}/__t05/reset`);
  posts.length = 0;
  reads.length = 0;
}

async function navigate(cdp, sessionId, url) {
  await cdp.send("Page.navigate", { url }, sessionId);
  await waitFor(cdp, sessionId, `document.readyState === 'complete'`, 20000, `load ${url}`);
}

async function openSession(cdp, sessionId) {
  await navigate(cdp, sessionId, PAGE);
  try {
    await waitFor(cdp, sessionId, elExists(SESSION_CARD), 45000, "session card");
  } catch (error) {
    const state = await evaluate(
      cdp,
      sessionId,
      `JSON.stringify({ ready: document.readyState, href: location.href, text: document.body.innerText.slice(0, 300), storage: Object.keys(localStorage) })`
    );
    throw new Error(`${error.message} | page state: ${state}`, { cause: error });
  }
  await evaluate(cdp, sessionId, clickExpr(SESSION_CARD));
  await waitFor(cdp, sessionId, elExists("zcode-draft"), 20000, "zcode-draft");
}

async function clearSite(cdp, page) {
  await navigate(cdp, page.sessionId, `${ORIGIN}/__blank`);
  await evaluate(cdp, page.sessionId, RESET_STORAGE_EXPR);
}

const failures = [];
function record(scope, message, evidence) {
  failures.push({ scope, message, evidence });
  console.error(`[t05] FAIL ${scope}: ${message}`);
  if (evidence !== undefined) console.error(`       evidence: ${JSON.stringify(evidence)}`);
}

function uniqueActionIds(ledger) {
  return [...new Set(ledger.posts.map((post) => post.actionId ?? post.requestId))];
}

async function runAcceptedRounds(cdp, pages) {
  let passed = 0;
  for (let round = 1; round <= ROUNDS; round += 1) {
    await setMode("accepted");
    await resetLedger();
    for (const page of pages) await clearSite(cdp, page);
    for (const page of pages) await openSession(cdp, page.sessionId);
    const text = `same content round ${round} ${Date.now()}`;
    for (const page of pages) {
      await evaluate(cdp, page.sessionId, setDraftExpr(text));
    }
    for (const page of pages) {
      await waitFor(cdp, page.sessionId, elEnabled("zcode-send"), 10000, "send enabled");
    }
    // 两页几乎同时点击（并发发出两个 Runtime.evaluate，不做先后等待）。
    await Promise.all(pages.map((page) => evaluate(cdp, page.sessionId, clickExpr("zcode-send"))));
    // 等第一笔落账，再给第二笔一个完整窗口（settled 墓碑/慢页窗口都在这里暴露）。
    const started = Date.now();
    while (posts.length === 0 && Date.now() - started < 5000) await delay(50);
    await delay(400);
    const ledger = await fetchLedger();
    const ids = uniqueActionIds(ledger);
    const ok = ledger.posts.length === 1 && ids.length === 1;
    if (!ok || VERBOSE) {
      // 诊断：两页各自看到的槽库/记录（判断是否同库同键、谁先写）。
      for (let index = 0; index < pages.length; index += 1) {
        const snapshot = await evaluate(cdp, pages[index].sessionId, SLOT_SNAPSHOT_EXPR);
        console.log(`[t05] slot view page${index}: ${JSON.stringify(snapshot)}`);
      }
    }
    if (VERBOSE || !ok) {
      console.log(
        `[t05] accepted round ${round}: posts=${ledger.posts.length} ids=${ids.length} ids=${JSON.stringify(ids)}`
      );
    }
    if (!ok) {
      record("accepted", `round ${round} 期望 1 笔 POST/1 个 actionId`, {
        posts: ledger.posts,
        ids,
      });
      return passed;
    }
    passed += 1;
  }
  return passed;
}

/**
 * 直发 vs 入队竞争：先让页 1 在「空闲」视图下加载（点发送 = 直发），再把会话
 * 置为运行中、加载页 2（点发送 = 入队）。两者竞争同一个持久槽，只能有一笔写。
 */
async function runMixedRounds(cdp, pages, rounds) {
  let passed = 0;
  const winnerPaths = new Set();
  try {
    for (let round = 1; round <= rounds; round += 1) {
      await setMode("accepted");
      await fetch(`${ORIGIN}/__t05/running?on=0`);
      await resetLedger();
      for (const page of pages) await clearSite(cdp, page);
      await openSession(cdp, pages[0].sessionId);
      await fetch(`${ORIGIN}/__t05/running?on=1`);
      await openSession(cdp, pages[1].sessionId);
      const text = `mixed direct vs enqueue ${round} ${Date.now()}`;
      for (const page of pages) await evaluate(cdp, page.sessionId, setDraftExpr(text));
      for (const page of pages) {
        await waitFor(cdp, page.sessionId, elEnabled("zcode-send"), 10000, "send enabled");
      }
      // **真实分支覆盖**：面板根节点暴露 data-send-path；两页必须分别进入
      // 直发 / 入队，否则「竞争」只是同一条路径的两个副本。
      const pathsByPage = [];
      for (const page of pages) {
        pathsByPage.push(
          await evaluate(
            cdp,
            page.sessionId,
            `document.querySelector('[data-testid="zcode-control-panel"]')?.getAttribute('data-send-path') ?? null`
          )
        );
      }
      if (pathsByPage[0] !== "direct" || pathsByPage[1] !== "enqueue") {
        record("mixed", `round ${round} 两页未进入不同发送分支`, { pathsByPage });
        return passed;
      }
      // 交替给两页 20ms 头程：让直发与入队都真实拿到过写权（否则总是同一页赢，
      // 「竞争」没有被双侧覆盖）。
      const first = round % 2 === 0 ? 1 : 0;
      const second = 1 - first;
      await evaluate(cdp, pages[first].sessionId, clickExpr("zcode-send"));
      await delay(20);
      await evaluate(cdp, pages[second].sessionId, clickExpr("zcode-send"));
      const started = Date.now();
      while (posts.length === 0 && Date.now() - started < 5000) await delay(50);
      await delay(400);
      const ledger = await fetchLedger();
      const ids = uniqueActionIds(ledger);
      const paths = [...new Set(ledger.posts.map((post) => post.path))];
      for (const path of paths) winnerPaths.add(path);
      const ok = ledger.posts.length === 1 && ids.length === 1;
      console.log(
        `[t05] mixed round ${round}: posts=${ledger.posts.length} ids=${ids.length} winner=${JSON.stringify(paths)} headStart=${first} ${
          ok ? "PASS" : "FAIL"
        }`
      );
      if (!ok) {
        for (let index = 0; index < pages.length; index += 1) {
          const snapshot = await evaluate(cdp, pages[index].sessionId, SLOT_SNAPSHOT_EXPR);
          console.log(`[t05] mixed slot view page${index}: ${JSON.stringify(snapshot)}`);
        }
        record("mixed", `round ${round} 直发/入队竞争出现第二笔写`, { posts: ledger.posts, ids });
        return passed;
      }
      passed += 1;
    }
  } finally {
    // 无论本轮成败都恢复空闲，避免后续 ACK 轮被「运行中」路由污染。
    await fetch(`${ORIGIN}/__t05/running?on=0`);
  }
  console.log(`[t05] mixed winners observed: ${JSON.stringify([...winnerPaths])}`);
  // 两条路由都必须真实赢过（只赢同一条 = 覆盖不成立）。
  if (rounds >= 2 && winnerPaths.size < 2) {
    record("mixed", "直发/入队两条路由没有都拿到过写权", [...winnerPaths]);
    return passed;
  }
  return passed;
}

async function runAckLossRounds(cdp, pages) {
  let passed = 0;
  for (let round = 1; round <= ACK_ROUNDS; round += 1) {
    await setMode("unknown");
    await resetLedger();
    for (const page of pages) await clearSite(cdp, page);
    for (const page of pages) await openSession(cdp, page.sessionId);
    const text = `ack loss round ${round} ${Date.now()}`;
    await evaluate(cdp, pages[0].sessionId, setDraftExpr(text));
    await waitFor(cdp, pages[0].sessionId, elEnabled("zcode-send"), 10000, "send enabled");
    await evaluate(cdp, pages[0].sessionId, clickExpr("zcode-send"));
    await waitFor(cdp, pages[0].sessionId, elExists("zcode-send-pending"), 10000, "pending chip");
    const first = await fetchLedger();
    const firstId = first.posts[0]?.actionId ?? first.posts[0]?.requestId ?? null;
    if (first.posts.length !== 1 || firstId === null) {
      record("ack-loss", `round ${round} 首笔 POST 计数异常`, first.posts);
      return passed;
    }
    // 两页刷新：都必须恢复同一原动作（只读待核、发送禁用）。
    for (const page of pages) {
      await cdp.send("Page.reload", { ignoreCache: true }, page.sessionId);
      await waitFor(
        cdp,
        page.sessionId,
        elExists(SESSION_CARD),
        20000,
        "session card after reload"
      );
      await evaluate(cdp, page.sessionId, clickExpr(SESSION_CARD));
      await waitFor(cdp, page.sessionId, elExists("zcode-send-pending"), 15000, "pending restored");
    }
    for (const page of pages) {
      await waitFor(
        cdp,
        page.sessionId,
        `(() => { const el = document.querySelector('[data-testid="zcode-send"]'); return !!el && el.disabled; })()`,
        10000,
        "send disabled after refresh"
      );
    }
    // 再点发送（强制）：零新增 POST。
    for (const page of pages) {
      await evaluate(cdp, page.sessionId, clickExpr("zcode-send"));
    }
    await delay(200);
    // 手动「再核对」必须产生**同 ID 的只读 GET 增量**（不是只看 GET 总数 > 0）。
    const beforeRecheck = await fetchLedger();
    const readsBefore = beforeRecheck.reads.length;
    await evaluate(cdp, pages[0].sessionId, clickExpr("zcode-send-recheck"));
    await delay(500);
    const ledger = await fetchLedger();
    const ids = uniqueActionIds(ledger);
    const newReads = ledger.reads.slice(readsBefore);
    const readsForOriginal =
      ledger.reads.length > 0 &&
      ledger.reads.every((read) => (read.actionId ?? read.requestId) === firstId);
    const recheckIncremented =
      newReads.length >= 1 &&
      newReads.every((read) => (read.actionId ?? read.requestId) === firstId);
    if (!recheckIncremented) {
      console.log(
        `[t05] ack round ${round}: recheck delta=${newReads.length} before=${readsBefore} after=${ledger.reads.length}`
      );
    }
    const ok =
      ledger.posts.length === 1 &&
      ids.length === 1 &&
      ids[0] === firstId &&
      readsForOriginal &&
      recheckIncremented;
    if (VERBOSE || !ok) {
      console.log(
        `[t05] ack round ${round}: posts=${ledger.posts.length} reads=${ledger.reads.length} first=${firstId}`
      );
    }
    if (!ok) {
      record("ack-loss", `round ${round} 刷新/核对阶段出现新增写或核对身份漂移`, {
        posts: ledger.posts,
        reads: ledger.reads,
        firstId,
      });
      return passed;
    }
    passed += 1;
  }
  return passed;
}

async function runStorageFailureCheck(cdp, pages) {
  await setMode("accepted");
  await resetLedger();
  for (const page of pages) await clearSite(cdp, page);
  const page = pages[0];
  // 让本页的 indexedDB 不可用：槽无持久能力 → 认领必须失败、零 POST。
  await cdp.send(
    "Page.addScriptToEvaluateOnNewDocument",
    {
      source: `try { Object.defineProperty(window, 'indexedDB', { value: undefined, configurable: true }); } catch {}`,
    },
    page.sessionId
  );
  await openSession(cdp, page.sessionId);
  await evaluate(cdp, page.sessionId, setDraftExpr("no persistent storage"));
  await delay(200);
  await evaluate(cdp, page.sessionId, clickExpr("zcode-send"));
  await delay(800);
  const ledger = await fetchLedger();
  const hasError = await evaluate(cdp, page.sessionId, elExists("zcode-send-slot-error"));
  const ok = ledger.posts.length === 0 && hasError === true;
  console.log(
    `[t05] storage-failure: posts=${ledger.posts.length} slotErrorVisible=${hasError} ${
      ok ? "PASS" : "FAIL"
    }`
  );
  if (!ok) record("storage-failure", "无持久能力时必须零 POST 且显示原因", ledger.posts);
  return ok;
}

// ============================================================
// main
// ============================================================
let chrome = null;
let cdp = null;
let profileDir = null;
let exitCode = 0;

try {
  await new Promise((resolveListen, rejectListen) => {
    server.listen(PORT, "127.0.0.1", (error) => {
      if (error) rejectListen(error);
      else resolveListen();
    });
  });
  console.log(`[t05] stub on ${ORIGIN}/m/ (fixed slot DB, POST 账本 ${ORIGIN}/__t05/log)`);
  profileDir = await mkdtemp(join(tmpdir(), "t05-chrome-"));
  chrome = await launchChrome(profileDir);
  cdp = new Cdp(chrome.endpoint);
  await cdp.open();
  const pages = [await openTarget(cdp, PAGE), await openTarget(cdp, PAGE)];
  for (const page of pages) {
    await cdp.send("Runtime.enable", {}, page.sessionId);
    await cdp.send("Page.enable", {}, page.sessionId);
  }

  const acceptedPassed = await runAcceptedRounds(cdp, pages);
  console.log(`[t05] accepted 轮次：${acceptedPassed}/${ROUNDS} PASS`);
  const mixedRounds = Number(args.get("mixed-rounds") ?? 10);
  const mixedPassed = await runMixedRounds(cdp, pages, mixedRounds);
  console.log(`[t05] 直发 vs 入队轮次：${mixedPassed}/${mixedRounds} PASS`);
  const ackPassed = await runAckLossRounds(cdp, pages);
  console.log(`[t05] ACK 丢失+双页刷新轮次：${ackPassed}/${ACK_ROUNDS} PASS`);
  const storageOk = await runStorageFailureCheck(cdp, [pages[0]]);
  console.log(
    `[t05] PWA 安装态：未覆盖（安装态与标签页的存储形态需真机人工确认；本夹具只证明同源标签共享固定槽库）`
  );

  if (failures.length > 0 || !storageOk) {
    exitCode = 1;
    console.error(`[t05] RESULT: FAIL（${failures.length} 项）`);
  } else {
    console.log(`[t05] RESULT: PASS`);
  }
} catch (error) {
  console.error(`[t05] RESULT: FAIL（runner error: ${error?.message ?? error}）`);
  exitCode = 1;
} finally {
  try {
    cdp?.socket.close();
  } catch {
    /* 关闭失败不影响结论 */
  }
  if (chrome?.child) {
    try {
      chrome.child.kill("SIGKILL");
    } catch {
      /* Chrome 已退出 */
    }
  }
  if (profileDir !== null) {
    try {
      await rm(profileDir, { recursive: true, force: true });
    } catch {
      /* 临时 profile 清理失败无妨 */
    }
  }
  server.close();
  process.exit(exitCode);
}
