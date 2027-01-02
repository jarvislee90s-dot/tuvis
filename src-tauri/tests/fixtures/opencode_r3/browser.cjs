// 仅由隔离运行器启动。参数为本轮已登记的私有根，R3_PW 指向本地 Playwright。
const fs = require("node:fs");
const path = require("node:path");
const { execFileSync } = require("node:child_process");
const root = process.argv[2];
let phase = "isolation";
let failureMarker;
const diagnostics = {
  failures: [],
  before: 0,
  after: 0,
  page: 0,
  cdp: 0,
  closing: 0,
  redirect: 0,
  socket: 0,
  download: 0,
  foreign: 0,
  outside: 0,
  write: 0,
  route: 0,
};

const verify = (b) => {
  if (!b) throw Error("fixture check");
};

function matchesBoard(rows, cards) {
  if (
    !Array.isArray(rows) ||
    rows.length !== 3 ||
    cards.length !== 3 ||
    new Set(cards.map((c) => c.windowIdentity)).size !== 3 ||
    new Set(cards.map((c) => c.id)).size !== 2
  )
    return false;
  const pair = cards.filter((c) => cards.filter((other) => other.id === c.id).length === 2);
  return (
    pair.length === 2 &&
    pair[0].label !== pair[1].label &&
    cards.every((c) => {
      const row = rows.find((r) => r.windowIdentity === c.windowIdentity && r.id === c.id);
      return (
        c.id &&
        c.windowIdentity &&
        row &&
        !row.windowDisconnected &&
        Number.isInteger(row.pid) &&
        row.pid > 0 &&
        (!pair.includes(c) || ["窗口 " + row.pid, "Window " + row.pid].includes(c.label))
      );
    })
  );
}
function allows(origin, method, url, posts) {
  const u = new URL(url);
  if (u.origin !== origin || u.username || u.password || !u.pathname.startsWith("/m/"))
    return false;
  return (
    method === "GET" ||
    method === "HEAD" ||
    (method === "POST" && url === origin + "/m/api/v1/pair/pin" && posts === 0)
  );
}
function matchesView(card, url, v) {
  const u = new URL(url);
  return (
    u.pathname === "/m/api/v1/opencode/view" &&
    u.searchParams.get("session_id") === card.id &&
    u.searchParams.get("windowIdentity") === card.windowIdentity &&
    v.sessionId === card.id &&
    v.route === "opencode_native" &&
    v.attributionTrack === "physical_v2" &&
    v.admissionEvidence?.sharedSession === true &&
    typeof v.bindingToken === "string" &&
    v.bindingToken.length > 0
  );
}
function classify(error, assets) {
  const names = [
    "Error",
    "TypeError",
    "ReferenceError",
    "SyntaxError",
    "RangeError",
    "AbortError",
    "SecurityError",
    "NotAllowedError",
    "InvalidStateError",
    "NetworkError",
    "TargetClosedError",
  ];
  const name = names.includes(error.name) ? error.name : "other";
  const patterns = [
    [
      "invalid-interception",
      /Invalid InterceptionId|Invalid requestId|No resource with given identifier/i,
    ],
    [
      "target-closed",
      /Target closed|Target page, context or browser has been closed|Session closed|detached/i,
    ],
    ["aborted", /aborted|AbortError/i],
    ["resize-loop", /ResizeObserver loop/i],
    ["fetch", /Failed to fetch|network error/i],
    ["null-property", /Cannot read properties of (null|undefined)/i],
    ["not-callable", /is not a function/i],
    ["react", /Minified React error/i],
    ["denied", /permission denied|access is denied/i],
    ["blocked", /blocked|Content Security Policy/i],
    ["missing", /is not defined/i],
  ];
  const reason = patterns.find(([, re]) => re.test(error.message))?.[0] ?? "other";
  const frames = [];
  for (const line of (error.stack ?? "").split("\n").slice(1)) {
    const match = line.match(/(https?:\/\/[^\s()]+\.js):(\d{1,7}):(\d{1,7})\)?$/);
    if (match && assets.has(match[1])) frames.push([Number(match[2]), Number(match[3])]);
    if (frames.length === 3) break;
  }
  return { name, reason, frames };
}
function matchesClosedStream(origin, url, record, stream) {
  if (
    !stream?.card ||
    !stream.binding ||
    stream.requestUrl !== url ||
    stream.responseUrl !== url ||
    !(
      record?.received?.order < stream.reload &&
      stream.reload < stream.leaving &&
      stream.leaving < record.failed?.order &&
      stream.leaving < record.paused?.order
    )
  )
    return false;
  if (url === origin + "/m/api/v1/opencode/policy/events") return true;
  const u = new URL(url);
  return (
    u.origin === origin &&
    u.pathname === "/m/api/v1/opencode/events" &&
    !u.username &&
    !u.password &&
    !u.hash &&
    u.searchParams.size === 3 &&
    u.searchParams.get("session_id") === stream.card.id &&
    u.searchParams.get("windowIdentity") === stream.card.windowIdentity &&
    u.searchParams.get("expected_binding_token") === stream.binding
  );
}
function responseAction(origin, event, timeline = new Map(), streamProof = new Map()) {
  const { responseStatusCode: status, responseErrorReason: reason, request, networkId } = event;
  if (status >= 300 && status < 400) return "block";
  // Chromium 对已被页面关闭的事件流发出第二个 Fetch 通知，此时没有可继续的响应。
  const record = timeline.get(networkId);
  if (
    status === undefined &&
    reason === "Failed" &&
    networkId &&
    request.method === "GET" &&
    record?.requested &&
    matchesClosedStream(origin, request.url, record, streamProof.get(networkId)) &&
    record.received.sse &&
    record.received.status === 200 &&
    record.failed?.canceled &&
    record.failed.kind === "net::ERR_ABORTED" &&
    !record.finished &&
    record.requested.order < record.received.order &&
    record.received.order < record.failed.order &&
    !record.duplicate
  )
    return "cancelled";
  return !reason && Number.isInteger(status) && status >= 100 && status < 600
    ? "continue"
    : "invalid";
}
function networkDiagnostic(origin, event) {
  const known = (value, list) =>
    list.includes(value) ? value : value == null ? "absent" : "other";
  const u = new URL(event.request.url);
  const api = origin + "/m/api/v1/";
  const endpoints = [
    "events",
    "sessions",
    "host",
    "pair/status",
    "opencode/events",
    "opencode/view",
    "opencode/agents",
    "opencode/outbox",
    "opencode/actions",
    "opencode/policy",
    "opencode/policy/events",
    "opencode/route/preview",
    "session-messages/guarded",
    "session-files/guarded",
    "session-send-info",
    "session-queue/guarded",
    "session-subagents",
    "channel",
    "ui-config",
  ];
  const endpoint = endpoints.find((e) => api + e === u.origin + u.pathname) ?? "other";
  return {
    endpoint,
    method: known(event.request.method, ["GET", "HEAD", "POST"]),
    reason: known(event.responseErrorReason, [
      "Aborted",
      "Failed",
      "TimedOut",
      "AccessDenied",
      "ConnectionClosed",
      "ConnectionReset",
      "ConnectionRefused",
      "ConnectionAborted",
      "ConnectionFailed",
      "NameNotResolved",
      "InternetDisconnected",
      "AddressUnreachable",
      "BlockedByClient",
      "BlockedByResponse",
    ]),
  };
}
// 首读取得本窗绑定；之后的每次读都必须明确携带该绑定，且逐条收到一致的原生响应。
function validReads(origin, clicks, reads) {
  const counts = clicks.map(() => 0);
  return (
    clicks.length === 2 &&
    reads.every(({ order, url, header, view }) => {
      const i = clicks.findIndex((c) => c.start < order && order < c.end);
      if (i < 0 || !view) return false;
      const { card, binding } = clicks[i];
      const u = new URL(url);
      return (
        u.origin === origin &&
        u.searchParams.size === 2 &&
        matchesView(card, url, view) &&
        view.bindingToken === binding &&
        header === (counts[i]++ === 0 ? undefined : binding)
      );
    }) &&
    counts.every((n) => n >= 2)
  );
}
async function readEvidence(request, order) {
  const response = await request.response();
  if (
    request.method() !== "GET" ||
    response?.status() !== 200 ||
    response.url() !== request.url() ||
    response.headers()["cache-control"] !== "no-store"
  )
    return { order };
  return {
    order,
    url: request.url(),
    header: request.headers()["x-opencode-expected-binding"],
    view: await response.json(),
  };
}
module.exports = {
  validReads,
  matchesBoard,
  allows,
  matchesView,
  classify,
  responseAction,
  networkDiagnostic,
};
function owned(file, directory = false) {
  const s = fs.lstatSync(file);
  verify(
    !s.isSymbolicLink() &&
      s.uid === process.getuid() &&
      (directory ? s.isDirectory() : s.isFile() && s.nlink === 1) &&
      (s.mode & 0o077) === 0
  );
}
async function run() {
  verify(
    typeof root === "string" &&
      /^\/private\/tmp\/r3oc\.[a-zA-Z0-9]{6}$/.test(root) &&
      fs.realpathSync(root) === root
  );
  const home = process.env.HOME,
    lab = path.dirname(home);
  verify(
    path.basename(home) === "home" &&
      lab.startsWith("/tmp/") &&
      fs.realpathSync(lab) === path.resolve("/private", lab.slice(1))
  );
  owned(lab, true);
  for (const [key, name] of Object.entries({
    HOME: "home",
    TMPDIR: "tmp",
    XDG_CONFIG_HOME: "config",
    XDG_DATA_HOME: "data",
    XDG_STATE_HOME: "state",
    XDG_CACHE_HOME: "cache",
  })) {
    const dir = path.join(lab, name);
    verify(process.env[key] === dir && fs.readdirSync(dir).length === 0);
    owned(dir, true);
  }
  verify(
    process.env.HTTP_PROXY === "http://127.0.0.1:1" &&
      process.env.HTTPS_PROXY === process.env.HTTP_PROXY &&
      path.isAbsolute(process.env.R3_PW)
  );
  const { version } = require(path.join(process.env.R3_PW, "package.json"));
  verify(/^1\.\d+\./.test(version) && Number(version.split(".")[1]) >= 48);
  const { chromium } = require(process.env.R3_PW);
  owned(root, true);
  verify(fs.readFileSync(root + "/.r3-owner", "utf8").trim() === "isolated-r3-only");
  const handoff = root + "/.r3-ui-request";
  owned(handoff);
  const file = fs.openSync(handoff, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW);
  const s = fs.fstatSync(file);
  verify(s.isFile() && s.size <= 512 && fs.statSync(handoff).ino === s.ino);
  const { port, pin, count, pid } = JSON.parse(fs.readFileSync(file, "utf8"));
  fs.closeSync(file);
  fs.unlinkSync(handoff);
  verify(
    Number.isInteger(port) &&
      port > 1023 &&
      port <= 65535 &&
      typeof pin === "string" &&
      /^\d{4}$/.test(pin) &&
      Number.isInteger(count) &&
      count === 3 &&
      Number.isInteger(pid) &&
      pid > 1
  );
  const check = () => {
    const files = execFileSync(
      "/usr/sbin/lsof",
      ["-nP", "-a", "-p", String(pid), "-d", "cwd,txt", "-Fn"],
      { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 5000 }
    )
      .trim()
      .split("\n");
    const expected = "n" + path.resolve("src-tauri/target/debug/deps/multi_agents_manager_lib-");
    verify(
      files.includes("n" + root + "/p") &&
        files.some((x) => x.startsWith(expected) && /^[a-f0-9]+$/.test(x.slice(expected.length)))
    );
    const result = execFileSync(
      "/usr/sbin/lsof",
      ["-nP", "-a", "-p", String(pid), "-iTCP@127.0.0.1:" + port, "-sTCP:LISTEN", "-Fp"],
      { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 5000 }
    );
    const lines = result.trim().split("\n");
    verify(
      lines.filter((x) => x.startsWith("p")).join(",") === "p" + pid &&
        lines.some((x) => x.startsWith("f"))
    );
  };
  phase = "fixture listener";
  check();
  failureMarker = root + "/.r3-ui-ready";
  const origin = "http://127.0.0.1:" + port;
  const browser = await chromium.launch({
    headless: true,
    chromiumSandbox: true,
    args: [
      "--disable-background-networking",
      "--no-first-run",
      "--proxy-server=http://127.0.0.1:1",
      "--proxy-bypass-list=127.0.0.1",
      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    ],
  });
  try {
    const context = await browser.newContext({
      viewport: { width: 390, height: 844 },
      deviceScaleFactor: 1,
      hasTouch: true,
      isMobile: true,
      locale: "zh-CN",
      serviceWorkers: "block",
      acceptDownloads: false,
    });
    let denied = 0,
      post = 0,
      errors = 0,
      details = 0;
    await context.routeWebSocket("**/*", (ws) => {
      denied++;
      diagnostics.socket++;
      return ws.close();
    });
    await context.route("**/*", (route) => {
      const req = route.request();
      try {
        if (allows(origin, req.method(), req.url(), post)) {
          if (req.method() === "POST") {
            check();
            post++;
          }
          return route.continue();
        }
        const u = new URL(req.url());
        if (u.origin !== origin) diagnostics.foreign++;
        else if (!u.pathname.startsWith("/m/")) diagnostics.outside++;
        else diagnostics.write++;
      } catch {
        diagnostics.route++;
        errors++;
      }
      denied++;
      return route.abort();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(12000);
    let closing = false;
    page.on("pageerror", (error) => {
      if (diagnostics.failures.length < 8)
        diagnostics.failures.push({ phase, source: "page", closing, ...classify(error, assets) });
      diagnostics.page++;
      errors++;
    });
    page.on("download", (d) => {
      denied++;
      diagnostics.download++;
      void d.cancel();
    });
    // 只观察真实事件流。在收到 3xx 时先中止，避免浏览器自动跟随到其他来源。
    const cdp = await context.newCDPSession(page);
    const streams = new Set(),
      snapshots = [],
      assets = new Map();
    // 切换详情会由页面取消上一个读取。已终止的请求没有可继续的响应；
    // 仍须用同一 networkId 的浏览器取消事件佐证，缺证据则失败。
    const policyUrl = origin + "/m/api/v1/opencode/policy/events";
    const pendingEnds = new Map();
    // 含绑定的 URL 只存于私有映射，不进入可序列化诊断。
    const streamProof = new Map();
    let leavingStreams = [];
    const leaveDetail = () => {
      clicks.at(-1).end = ++order;
      for (const stream of leavingStreams) stream.leaving = ++order;
      leavingStreams = [];
    };
    // 只在内存通过请求标识拼接；诊断只暴露固定分类、阶段及事件先后顺序。
    const timeline = new Map();
    let order = 0;
    function trace(id, kind, extra = {}) {
      if (!id) return {};
      if (!timeline.has(id)) timeline.set(id, {});
      const record = timeline.get(id);
      if (record[kind]) record.duplicate = true;
      record[kind] = { order: ++order, phase, ...extra };
      return record;
    }
    cdp.on("Network.requestWillBeSent", ({ requestId, request }) => {
      const requested = trace(requestId, "requested").requested;
      if (
        request.method === "GET" &&
        (request.url === policyUrl || request.url.startsWith(origin + "/m/api/v1/opencode/events?"))
      )
        streamProof.set(requestId, { requestUrl: request.url, start: requested.order });
    });
    cdp.on("Network.responseReceived", ({ requestId, response }) => {
      trace(requestId, "received", {
        status: response.status,
        sse: response.mimeType === "text/event-stream",
      });
      const stream = streamProof.get(requestId);
      if (stream) stream.responseUrl = response.url;
    });
    cdp.on("Network.loadingFinished", (event) => trace(event.requestId, "finished"));
    cdp.on("Network.loadingFailed", (event) => {
      const errors = [
        "net::ERR_ABORTED",
        "net::ERR_FAILED",
        "net::ERR_CONNECTION_RESET",
        "net::ERR_CONNECTION_CLOSED",
        "net::ERR_BLOCKED_BY_CLIENT",
        "net::ERR_TIMED_OUT",
      ];
      trace(event.requestId, "failed", {
        canceled: event.canceled === true,
        kind: errors.includes(event.errorText) ? event.errorText : "other",
      });
    });
    await cdp.send("Network.enable");
    await cdp.send("Fetch.enable", { patterns: [{ urlPattern: "*", requestStage: "Response" }] });
    cdp.on("Fetch.requestPaused", (event) => {
      const when = phase;
      const status = event.responseStatusCode;
      // Network.loadingFailed 和 Fetch.requestPaused 的投递顺序不固定。只暂存无状态
      // Failed 的必要字段，结束后按同一请求核验两个事件，绝不重新投递。
      if (status === undefined && event.responseErrorReason === "Failed" && event.networkId) {
        const {
          networkId,
          request: { url, method },
        } = event;
        trace(networkId, "paused");
        pendingEnds.set(networkId, {
          networkId,
          request: { url, method },
          responseErrorReason: "Failed",
        });
        return;
      }
      const record = timeline.get(event.networkId);
      const decision = responseAction(origin, event, timeline, streamProof);
      if (decision === "invalid") {
        diagnostics.cdp++;
        errors++;
        if (diagnostics.failures.length < 8)
          diagnostics.failures.push({
            phase,
            source: "invalid-response",
            closing,
            hasStatus: !!status,
            aborted: event.responseErrorReason === "Aborted",
            networkIdPresent: !!event.networkId,
            ...networkDiagnostic(origin, event),
            timeline: record,
          });
        return;
      }
      const block = decision === "block";
      if (block) {
        diagnostics.redirect++;
        denied++;
      }
      const args = { requestId: event.requestId };
      const action = block
        ? cdp.send("Fetch.failRequest", { ...args, errorReason: "BlockedByClient" })
        : cdp.send("Fetch.continueRequest", args);
      action.catch((error) => {
        if (diagnostics.failures.length < 8)
          diagnostics.failures.push({
            phase,
            when,
            source: block ? "failRequest" : "continueRequest",
            closing,
            closed: page.isClosed(),
            hasStatus: !!status,
            ...classify(error, assets),
          });
        if (page.isClosed()) diagnostics.closing++;
        else diagnostics.cdp++;
        errors++;
      });
    });
    const api = origin + "/m/api/v1/";
    cdp.on("Network.responseReceived", ({ requestId, response: r }) => {
      if (r.url === api + "events" && r.status === 200 && r.mimeType === "text/event-stream")
        streams.add(requestId);
    });
    cdp.on("Network.eventSourceMessageReceived", ({ requestId, eventName, data }) => {
      if (streams.has(requestId) && eventName === "snapshot") {
        try {
          snapshots.push(JSON.parse(data).sessions);
        } catch {
          errors++;
        }
      }
    });
    let viewGets = 0,
      boundReloads = 0;
    const reads = [],
      clicks = [];
    context.on("request", (request) => {
      if (new URL(request.url()).pathname === "/m/api/v1/opencode/view") {
        viewGets++;
        const at = ++order;
        reads.push({
          request,
          order: at,
          evidence: readEvidence(request, at).catch(() => ({ order: at })),
        });
      }
    });
    const nativeStreams = [];
    page.on("response", (r) => {
      if (r.url().startsWith(api + "opencode/events?")) nativeStreams.push({ r, order: ++order });
      if (r.url().startsWith(origin + "/m/assets/")) assets.set(r.url(), r);
    });
    phase = "mobile html";
    const home = await page.goto(origin + "/m/", { waitUntil: "domcontentloaded" });
    verify(
      home &&
        home.status() === 200 &&
        home.headers()["x-tuvis-reach"] === "board-1" &&
        home.headers()["content-type"].startsWith("text/html")
    );
    const expected = path.resolve("dist-mobile");
    verify((await home.body()).equals(fs.readFileSync(path.join(expected, "mobile.html"))));
    const links = await page
      .locator("script[src],link[rel=stylesheet]")
      .evaluateAll((nodes) => nodes.map((n) => n.src || n.href));
    const types = new Set();
    for (const url of links) {
      const u = new URL(url);
      verify(u.origin === origin && /^\/m\/assets\/[A-Za-z0-9._-]+\.(?:js|css)$/.test(u.pathname));
      const res = assets.get(url);
      const type = u.pathname.endsWith(".js") ? "text/javascript" : "text/css";
      verify(res?.status() === 200 && res.headers()["content-type"].split(";")[0] === type);
      verify(
        (await res.body()).equals(
          fs.readFileSync(path.join(expected, "assets", path.basename(u.pathname)))
        )
      );
      types.add(type);
    }
    verify(types.size === 2);
    phase = "fresh pairing";
    const input = page.getByTestId("pin-input");
    await input.waitFor();
    const [paired] = await Promise.all([
      page.waitForResponse(api + "pair/pin"),
      (async () => {
        await input.fill(pin);
        await page.locator("button[type=submit]").click();
      })(),
    ]);
    verify(paired.status() === 200 && (await paired.json()).ok === true && post === 1);
    phase = "board";
    await page.getByTestId("board-root").waitFor();
    const cards = page.locator('li[data-testid^="session-opencode-"][data-window-identity]');
    await cards.nth(count - 1).waitFor();
    const facts = await cards.evaluateAll((nodes) =>
      nodes.map((el) => {
        const opened = el.querySelector('button[data-testid^="session-open-opencode-"]');
        const labels = Array.from(opened.querySelectorAll("span")).filter((s) =>
          /^(窗口|Window)\s+\d+$/i.test(s.textContent.trim())
        );
        const visible = labels.filter((x) => {
          const b = x.getBoundingClientRect(),
            card = el.getBoundingClientRect();
          return (
            x.checkVisibility({ opacityProperty: true, visibilityProperty: true }) &&
            b.width > 0 &&
            b.height > 0 &&
            b.left >= card.left - 1 &&
            b.right <= card.right + 1 &&
            b.top >= card.top - 1 &&
            b.bottom <= card.bottom + 1 &&
            x.scrollWidth <= x.clientWidth + 1
          );
        });
        return {
          id: el.dataset.testid.slice("session-opencode-".length),
          windowIdentity: el.dataset.windowIdentity,
          label: visible.length === 1 ? visible[0].textContent.trim() : null,
        };
      })
    );
    const sizes = await page.evaluate(() => ({
      width: innerWidth,
      doc: document.documentElement.scrollWidth,
    }));
    verify(sizes.width === 390 && sizes.doc <= sizes.width + 1);
    phase = "SSE and visible window labels";
    for (let i = 0; i < 80 && !snapshots.length; i++) await page.waitForTimeout(100);
    verify(snapshots.length > 0 && matchesBoard(snapshots[0], facts));
    const pair = facts.filter((c) => facts.filter((other) => other.id === c.id).length === 2);
    const bindings = new Set();
    for (const card of pair) {
      phase = "original detail " + (details + 1);
      const start = ++order;
      const item = cards.and(
        page.locator("[data-window-identity=" + JSON.stringify(card.windowIdentity) + "]")
      );
      const [response] = await Promise.all([
        page.waitForResponse((r) => r.url().startsWith(api + "opencode/view?")),
        item.locator('button[data-testid^="session-open-opencode-"]').click(),
      ]);
      verify(response.status() === 200 && response.headers()["cache-control"] === "no-store");
      const view = await response.json();
      verify(matchesView(card, response.url(), view));
      clicks.push({ card, start, binding: view.bindingToken });
      bindings.add(view.bindingToken);
      await page.getByTestId("opencode-native-panel").waitFor();
      await page.getByTestId("native-input").waitFor();
      phase = "bound reload " + (details + 1);
      const target = (url) => {
        const params = new URL(url).searchParams;
        return (
          params.get("session_id") === card.id &&
          params.get("windowIdentity") === card.windowIdentity
        );
      };
      let reread, stream;
      for (let i = 0; i < 120 && !reread; i++) {
        stream = nativeStreams.find(
          ({ r }) =>
            target(r.url()) &&
            new URL(r.url()).searchParams.get("expected_binding_token") === view.bindingToken
        );
        if (stream) {
          verify(
            stream.r.status() === 200 &&
              stream.r.headers()["content-type"]?.startsWith("text/event-stream")
          );
          reread = reads.find(
            ({ request, order }) =>
              order > stream.order &&
              target(request.url()) &&
              request.headers()["x-opencode-expected-binding"] === view.bindingToken
          );
        }
        if (!reread) await page.waitForTimeout(100);
      }
      verify(reread);
      const refreshed = await reread.request.response();
      verify(refreshed?.status() === 200 && refreshed.headers()["cache-control"] === "no-store");
      const current = await refreshed.json();
      verify(
        matchesView(card, refreshed.url(), current) && current.bindingToken === view.bindingToken
      );
      const streamUrl = stream.r.url();
      const opened = [...streamProof.values()].filter(
        (s) => s.start > start && s.requestUrl === s.responseUrl
      );
      verify(opened.filter((s) => s.requestUrl === streamUrl).length === 1);
      leavingStreams = opened.filter(
        (s) => s.requestUrl === streamUrl || s.requestUrl === policyUrl
      );
      for (const s of leavingStreams)
        Object.assign(s, { card, binding: current.bindingToken, reload: ++order });
      boundReloads++;
      details++;
      if (details === 1) {
        leaveDetail();
        await page.getByTestId("detail-back").click();
        await page.getByTestId("opencode-native-panel").waitFor({ state: "hidden" });
        await cards.nth(count - 1).waitFor();
      }
    }
    verify(bindings.size === 2);
    phase = "before revoke listener";
    check();
    const status = async () =>
      context.request.get(api + "pair/status", { maxRedirects: 0, timeout: 5000 });
    phase = "paired status";
    const before = await status();
    diagnostics.before = before.status();
    verify(before.status() === 200 && (await before.json()).approved === true);
    phase = "close page";
    leaveDetail();
    closing = true;
    await page.close();
    phase = "revoke handshake";
    const ready = root + "/.r3-ui-ready";
    fs.writeFileSync(ready, "", { mode: 0o600, flag: "wx" });
    failureMarker = root + "/.r3-ui-response";
    for (let i = 0; i < 100 && fs.existsSync(ready); i++)
      await new Promise((resolve) => setTimeout(resolve, 100));
    verify(!fs.existsSync(ready));
    phase = "revoked listener";
    check();
    phase = "revoked status";
    const after = await status();
    diagnostics.after = after.status();
    verify(after.status() === 403 && (await after.json()).error === "pairing_invalid");
    phase = "close context";
    await context.close();
    phase = "network and page checks";
    const cancelled = new Set();
    const ended = new Set([
      ...pendingEnds.keys(),
      ...[...streamProof.keys()].filter((id) => timeline.get(id)?.failed),
    ]);
    for (const id of ended) {
      const event = pendingEnds.get(id);
      if (event && responseAction(origin, event, timeline, streamProof) === "cancelled") {
        cancelled.add(id);
      } else {
        errors++;
        diagnostics.cdp++;
        if (diagnostics.failures.length < 8)
          diagnostics.failures.push({
            phase,
            source: "stream-end",
            ...(event ? networkDiagnostic(origin, event) : { reason: "missing-fetch" }),
            timeline: timeline.get(id),
          });
      }
    }
    diagnostics.policyClosed = [...cancelled].filter(
      (id) => streamProof.get(id).requestUrl === policyUrl
    ).length;
    diagnostics.nativeClosed = cancelled.size - diagnostics.policyClosed;
    diagnostics.viewGets = viewGets;
    diagnostics.boundReloads = boundReloads;
    phase = "all detail reads";
    verify(
      validReads(origin, clicks, await Promise.all(reads.map((r) => r.evidence))) &&
        boundReloads === 2
    );
    verify(post === 1 && denied === 0 && errors === 0);
    phase = "browser cleanup";
    return {
      cards: facts.length,
      visiblePair: pair.length,
      pairs: post,
      detailReads: details,
      sse: snapshots.length,
      staticOk: links.length,
      wrongOriginOrWrite: denied,
      errors,
    };
  } finally {
    await browser.close();
  }
}
if (require.main === module)
  run()
    .then((result) => {
      const temp = root + "/.r3-ui-result-tmp";
      fs.writeFileSync(temp, JSON.stringify(result), { mode: 0o600, flag: "wx" });
      fs.renameSync(temp, root + "/.r3-ui-response");
      console.log(
        "R3 mobile browser",
        JSON.stringify(result),
        "policy/native closed",
        diagnostics.policyClosed,
        diagnostics.nativeClosed,
        "view GET requests",
        diagnostics.viewGets,
        "bound reloads",
        diagnostics.boundReloads
      );
    })
    .catch(() => {
      console.error("browser check failed during", phase, JSON.stringify(diagnostics));
      // 交接已开始才允许回报。非空 ready 或缺计数的响应都会让 Rust 立即拒绝。
      if (failureMarker) {
        try {
          const temp = root + "/.r3-ui-result-tmp";
          fs.writeFileSync(temp, '{"failed":true}', { mode: 0o600, flag: "wx" });
          fs.renameSync(temp, failureMarker);
        } catch {
          /* 对端已回收时禁止覆盖 */
        }
      }
      process.exitCode = 1;
    });
