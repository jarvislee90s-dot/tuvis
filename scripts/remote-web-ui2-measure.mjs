// T10 + T11 产品页真实浏览器测量脚本（Playwright + 系统 Chrome）。
//
// 前置：
//   pnpm build:mobile        # 生成 dist-mobile（本脚本只读生产构建产物，不碰 Gallery）
// 运行：
//   PLAYWRIGHT_PATH=/path/to/node_modules/playwright \
//     node scripts/remote-web-ui2-measure.mjs
//   或先 npm i -D playwright 后直接 node scripts/remote-web-ui2-measure.mjs
//
// 脚本自带只读宿主 API 桩（scripts/remote-web-ui2-measure-server.mjs）伺服真实产品
// 页面；不使用 Gallery。测量项：
//   - T11：320/360/390、桌面断点两侧、1440/1600 的甲乙丙实际宽度；界面 100/125%；
//     浏览器缩放 100/125/200%（按 CSS 视口宽等效）；正文字号与界面大小独立性；
//     发送键/分隔条尺寸。
//   - T10：同源两页各改不同皮肤项（正常/写存储失败各一轮）、未编辑页不变、刷新
//     各自恢复、浅深主题与回设置/会话保留草稿。
// 说明：没有真实配对宿主，API 数据来自只读桩；皮肤/偏好/布局全部由真实产品组件与
// 真实浏览器计算样式产生。输出 JSON 到 stdout，截图/结果同时落 OUT_DIR。
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { startMeasurementServer } from "./remote-web-ui2-measure-server.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "..");
const OUT_DIR = process.env.OUT_DIR ?? "/tmp/tuvis-t10-t11-measure";
// 证据必须来自本次空目录：拒绝清空非本脚本命名的目录，避免误删。
if (fs.existsSync(OUT_DIR)) {
  if (!path.basename(OUT_DIR).startsWith("tuvis-t10-t11-measure")) {
    throw new Error(`OUT_DIR 已存在且不是本脚本命名（${OUT_DIR}）；请换空目录或删除后重跑。`);
  }
  fs.rmSync(OUT_DIR, { recursive: true, force: true });
}
const SHOT_DIR = path.join(OUT_DIR, "shots");
fs.mkdirSync(SHOT_DIR, { recursive: true });
const RUN_STARTED_AT = Date.now();
const screenshots = [];

function sha256File(filePath) {
  return crypto.createHash("sha256").update(fs.readFileSync(filePath)).digest("hex");
}

function sha256Text(text) {
  return crypto.createHash("sha256").update(text).digest("hex");
}

function runGit(args, nulSeparated = false) {
  try {
    const output = execFileSync("git", args, {
      cwd: REPO_ROOT,
      encoding: "utf8",
      maxBuffer: 200 * 1024 * 1024,
    });
    return nulSeparated ? output.split("\u0000").filter(Boolean) : output.trim();
  } catch {
    return null;
  }
}

/** 未跟踪输入（脚本/组件/测试等）逐个内容哈希：statusDigest 只看路径不够。 */
function captureUntrackedFiles() {
  const listed = runGit(["ls-files", "--others", "--exclude-standard", "-z"], true);
  const paths = Array.isArray(listed) ? listed : [];
  const files = paths
    .map((relative) => {
      try {
        return { path: relative, sha256: sha256File(path.join(REPO_ROOT, relative)) };
      } catch {
        return { path: relative, sha256: null };
      }
    })
    .sort((a, b) => a.path.localeCompare(b.path));
  return {
    files,
    digest: sha256Text(files.map((entry) => `${entry.path}:${entry.sha256 ?? ""}`).join("\n")),
  };
}

/** 本次证据绑定的源码/构建指纹：git HEAD、脏树清单、dist-mobile 产物哈希。 */
function captureFingerprint(buildLog, buildType) {
  const dist = path.join(REPO_ROOT, "dist-mobile");
  const htmlPath = path.join(dist, "mobile.html");
  const html = fs.readFileSync(htmlPath, "utf8");
  const assets = [...html.matchAll(/\/m\/assets\/([A-Za-z0-9._-]+)/g)]
    .map((match) => match[1])
    .filter((value) => value.endsWith(".js") || value.endsWith(".css"));
  const unique = [...new Set(assets)];
  const status = runGit(["status", "--porcelain=v1", "-uall"]) ?? "";
  const diff = runGit(["diff"]) ?? "";
  const untracked = captureUntrackedFiles();
  const head = runGit(["rev-parse", "HEAD"]);
  const trackedDiffDigest = sha256Text(diff);
  return {
    head,
    statusDigest: sha256Text(status),
    statusText: status,
    trackedDiffDigest,
    untrackedDigest: untracked.digest,
    untrackedFiles: untracked.files,
    candidateDigest: sha256Text(`${head ?? ""}\n${trackedDiffDigest}\n${untracked.digest}`),
    builtAt: new Date().toISOString(),
    buildType,
    buildLogDigest: sha256Text(buildLog),
    html: { file: "mobile.html", sha256: sha256File(htmlPath) },
    assets: unique.map((name) => {
      const file = path.join(dist, "assets", name);
      return { file: `assets/${name}`, sha256: fs.existsSync(file) ? sha256File(file) : null };
    }),
    packageJsonSha256: sha256File(path.join(REPO_ROOT, "package.json")),
    pnpmLockSha256: sha256File(path.join(REPO_ROOT, "pnpm-lock.yaml")),
  };
}

const require = createRequire(import.meta.url);
function loadPlaywright() {
  const candidates = [
    process.env.PLAYWRIGHT_PATH,
    "playwright",
    "/Users/jarvis/.npm/_npx/e41f203b7505f1fb/node_modules/playwright",
    "/Users/jarvis/Documents/Bond_Toolbox/node_modules/playwright",
  ].filter(Boolean);
  for (const candidate of candidates) {
    try {
      return require(candidate);
    } catch {
      // 继续找下一个
    }
  }
  throw new Error(
    "找不到 playwright。安装（npm i -D playwright）或设置 PLAYWRIGHT_PATH 指向已安装的 playwright 包目录。"
  );
}

const { chromium } = loadPlaywright();

const SESSION_CARD = '[data-testid="session-claude-measure-sess-claude"]';
const SETTINGS = '[data-testid="remote-settings-page"]';

async function openProductPage(context, origin) {
  const page = await context.newPage();
  await page.goto(`${origin}/m/`, { waitUntil: "domcontentloaded" });
  await page.waitForSelector(SESSION_CARD, { timeout: 20_000 });
  await page.click(SESSION_CARD);
  await page.waitForSelector('[data-testid="session-detail"]', { timeout: 20_000 });
  await page.waitForSelector('[data-testid="message-area"]');
  // 等首屏消息渲染完成（字体/布局稳定）
  await page.waitForFunction(() => {
    const area = document.querySelector('[data-testid="message-area"]');
    return area !== null && area.textContent !== null && area.textContent.includes("三栏布局");
  });
  return page;
}

async function openSettings(page) {
  await page.click('[data-testid="settings-open"]');
  await page.waitForSelector(SETTINGS);
}

async function closeSettings(page) {
  await page.click('[data-testid="remote-settings-back"]');
  await page.waitForSelector(SETTINGS, { state: "detached" });
}

async function selectOption(page, testId) {
  await page.click(`[data-testid="${testId}"]`);
}

async function setUiScale(page, scale) {
  await openSettings(page);
  await selectOption(page, `ui-scale-option-${scale}`);
  await closeSettings(page);
}

async function setTextSize(page, size) {
  await openSettings(page);
  await selectOption(page, `text-size-option-${size}`);
  await closeSettings(page);
}

/** 读取布局/控件实测（CSS px；getBoundingClientRect 是布局实际值，不受浏览器缩放
 *  的视觉倍率影响——浏览器缩放已改变 CSS 视口宽，不再手动除倍率）。 */
async function measure(page) {
  return page.evaluate(() => {
    const q = (selector) => document.querySelector(selector);
    const rect = (element) => {
      if (!element) return null;
      const box = element.getBoundingClientRect();
      return {
        width: Math.round(box.width * 100) / 100,
        height: Math.round(box.height * 100) / 100,
      };
    };
    const style = (element, property) =>
      element ? getComputedStyle(element).getPropertyValue(property).trim() : null;
    const grid = q('[data-testid="workspace-grid"]');
    const messageArea = q('[data-testid="message-area"]');
    const send = q('[data-testid="composer-send"]');
    const messageParagraph = messageArea?.querySelector("p") ?? messageArea;
    const paneA = q('[data-testid="workspace-pane-a"]');
    const paneB = q('[data-testid="pane-conversation"]');
    const paneC = q('[data-testid="pane-detail"]');
    const boardHandle = q('[data-testid="board-split-handle"]');
    const detailHandle = q('[data-testid="split-handle"]');
    const bar = q('[data-testid="workspace-bar"]');
    const testIdAt = (x, y) =>
      document.elementFromPoint(x, y)?.closest("[data-testid]")?.getAttribute("data-testid") ??
      null;
    const barEntries = bar
      ? [...bar.querySelectorAll("button")].map((node) => {
          const box = node.getBoundingClientRect();
          return {
            testId: node.getAttribute("data-testid"),
            left: Math.round(box.left * 100) / 100,
            right: Math.round(box.right * 100) / 100,
            width: Math.round(box.width * 100) / 100,
            insideViewport: box.left >= -0.5 && box.right <= window.innerWidth + 0.5,
          };
        })
      : [];
    const sendBox = send?.getBoundingClientRect() ?? null;
    const handleBox = boardHandle?.getBoundingClientRect() ?? null;
    return {
      viewport: { width: window.innerWidth, height: window.innerHeight },
      dpr: window.devicePixelRatio,
      visualViewportScale: window.visualViewport?.scale ?? null,
      coarsePointer: window.matchMedia("(pointer: coarse)").matches,
      layout: grid?.getAttribute("data-layout") ?? null,
      layoutRequested: grid?.getAttribute("data-layout-requested") ?? null,
      tier: grid?.getAttribute("data-tier") ?? null,
      compactBar: bar?.getAttribute("data-compact-bar") ?? null,
      bar: rect(bar),
      barOverflow:
        bar === null
          ? null
          : {
              scrollWidth: bar.scrollWidth,
              clientWidth: bar.clientWidth,
              overflow: bar.scrollWidth > bar.clientWidth + 1,
            },
      barEntries,
      grid: rect(grid),
      paneA: rect(paneA),
      paneAInlineWidth: paneA?.style.width || null,
      paneB: rect(paneB),
      paneC: rect(paneC),
      boardHandle: rect(boardHandle),
      boardHandleState:
        boardHandle === null
          ? null
          : {
              range: boardHandle.getAttribute("data-range"),
              atMin: boardHandle.getAttribute("data-at-min"),
              atMax: boardHandle.getAttribute("data-at-max"),
              ariaDisabled: boardHandle.getAttribute("aria-disabled"),
            },
      detailHandle: rect(detailHandle),
      send: rect(send),
      sendFontSize: style(send, "font-size"),
      sendMinHeight: style(send, "min-height"),
      sendHitBelow:
        sendBox === null ? null : testIdAt(sendBox.left + sendBox.width / 2, sendBox.bottom + 6),
      sendHitAbove:
        sendBox === null ? null : testIdAt(sendBox.left + sendBox.width / 2, sendBox.top - 4),
      boardHitLeft:
        handleBox === null
          ? null
          : testIdAt(handleBox.left - 15, handleBox.top + handleBox.height / 2),
      boardHitRight:
        handleBox === null
          ? null
          : testIdAt(handleBox.right + 15, handleBox.top + handleBox.height / 2),
      rootFontSize: getComputedStyle(document.documentElement).fontSize,
      uiScale: document.documentElement.dataset.uiScale ?? null,
      textScale: messageArea?.getAttribute("data-font-scale") ?? null,
      textSmVar: messageArea
        ? getComputedStyle(messageArea).getPropertyValue("--text-sm").trim()
        : null,
      bodyFontSize: style(messageParagraph, "font-size"),
      skin: document.documentElement.dataset.skin ?? null,
      theme: document.documentElement.classList.contains("dark") ? "dark" : "light",
    };
  });
}

async function screenshot(page, name, scenario = name, clip = null) {
  const file = path.join(SHOT_DIR, `${name}.png`);
  await page.screenshot({ path: file, fullPage: false, ...(clip === null ? {} : { clip }) });
  const stat = fs.statSync(file);
  screenshots.push({
    scenario,
    file: path.relative(OUT_DIR, file),
    sha256: sha256File(file),
    bytes: stat.size,
    capturedAt: new Date(stat.mtimeMs).toISOString(),
  });
}

const results = [];
function record(scenario, data) {
  results.push({ scenario, ...data });
}

/** 每个场景独立 context（干净偏好/皮肤），但仍走真实产品页与真实布局。 */
async function withScenario(browser, origin, options, fn) {
  const context = await browser.newContext({
    viewport: { width: options.width, height: options.height ?? 900 },
    colorScheme: options.colorScheme ?? "light",
    deviceScaleFactor: 1,
  });
  try {
    return await fn(context);
  } finally {
    await context.close();
  }
}

async function runLayoutMatrix(browser, origin) {
  const widths = [320, 360, 390, 879, 880, 1199, 1200, 1440, 1600];
  for (const width of widths) {
    await withScenario(browser, origin, { width }, async (context) => {
      const page = await openProductPage(context, origin);
      const data = await measure(page);
      record(`layout-ui100-${width}`, data);
      if ([320, 390, 880, 1200, 1440, 1600].includes(width)) {
        await screenshot(page, `layout-ui100-${width}-${data.layout}`);
      }
      await page.close();
    });
  }
}

async function runUiScales(browser, origin) {
  // 工程起测档 90/100/110/125：每档都记录甲乙丙实际宽度与控件尺寸。
  for (const width of [1200, 1440, 1600]) {
    for (const scale of [90, 100, 110, 125]) {
      await withScenario(browser, origin, { width }, async (context) => {
        const page = await openProductPage(context, origin);
        await setUiScale(page, scale);
        await page.waitForTimeout(150);
        const data = await measure(page);
        record(`layout-ui${scale}-${width}`, data);
        if ([1200, 1440].includes(width)) {
          await screenshot(page, `ui${scale}-${width}-${data.layout}`);
        }
        await page.close();
      });
    }
  }
}

async function runBrowserZoom(browser, origin) {
  // 浏览器页面缩放 100/125/200%：CSS 视口宽 = 物理宽 / 缩放（浏览器缩放直接改变
  // 布局宽度），代码不应再手动除倍率。这里以等效 CSS 视口宽测量。
  for (const zoom of [100, 125, 200]) {
    const width = Math.round(1440 / (zoom / 100));
    await withScenario(
      browser,
      origin,
      { width, height: Math.round(900 / (zoom / 100)) },
      async (context) => {
        const page = await openProductPage(context, origin);
        const data = await measure(page);
        record(`viewport-equivalent-zoom-${zoom}-css-width-${width}`, data);
        await page.close();
      }
    );
  }
}

async function runFontAndUiIndependence(browser, origin) {
  await withScenario(browser, origin, { width: 1440 }, async (context) => {
    const page = await openProductPage(context, origin);
    // 四档语义字号（旧 50/75/100/125% 效果）：标准 → 小 → 较小 → 大
    for (const size of ["standard", "small", "compact", "large"]) {
      await setTextSize(page, size);
      await page.waitForTimeout(100);
      record(`font-${size}-ui100`, await measure(page));
    }

    // 界面 125%：正文保持「大」的 17.5px，控件外壳（发送键）按界面档增长
    await setUiScale(page, 125);
    await page.waitForTimeout(150);
    const largeUi125 = await measure(page);
    record("font-large-ui125", largeUi125);
    await screenshot(page, `font-large-ui125-1440-${largeUi125.layout}`);

    // 退回标准界面：正文仍是 17.5px；恢复标准字号后回到 14px
    await setUiScale(page, 100);
    await page.waitForTimeout(100);
    record("font-large-ui100-restored-ui", await measure(page));
    await setTextSize(page, "standard");
    await page.waitForTimeout(100);
    record("font-standard-ui100-restored", await measure(page));
    await page.close();
  });
}

/** 本标签 sessionStorage 里的皮肤覆盖层（v2，无 pageId）。 */
function parseSessionSkin(storageDump) {
  for (const [key, value] of Object.entries(storageDump)) {
    if (!key.startsWith("tuvis.mobile.skin-user.v2:")) continue;
    try {
      return JSON.parse(value);
    } catch {
      return { raw: value };
    }
  }
  return null;
}

function fieldEntry(record, field) {
  const entry = record?.fields?.[field];
  return entry === undefined ? null : { value: entry.value };
}

async function dumpSessionStorage(page) {
  return page.evaluate(() => {
    const out = {};
    for (let i = 0; i < sessionStorage.length; i += 1) {
      const key = sessionStorage.key(i);
      if (key === null) continue;
      out[key] = sessionStorage.getItem(key) ?? "";
    }
    return out;
  });
}

async function runTwoPageSkinIsolation(browser, origin) {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    colorScheme: "light",
  });
  try {
    const page1 = await openProductPage(context, origin);
    const page2 = await openProductPage(context, origin);
    const p2SkinBefore = (await measure(page2)).skin;

    // 页 1 改白天皮肤
    await openSettings(page1);
    await selectOption(page1, "day-skin-option-lmist");
    await closeSettings(page1);
    const p1SkinAfter = (await measure(page1)).skin;

    // 页 2 未被编辑：运行时画面不变（无广播/存储事件监听）
    const p2SkinAfterP1 = (await measure(page2)).skin;

    // 页 2 改夜间皮肤（不同字段）：写盘须与页 1 字段合并
    await openSettings(page2);
    await selectOption(page2, "night-skin-option-ndeep");
    await closeSettings(page2);
    const p1RecordAfterBoth = parseSessionSkin(await dumpSessionStorage(page1));
    const p2RecordAfterBoth = parseSessionSkin(await dumpSessionStorage(page2));
    const page1DayField = fieldEntry(p1RecordAfterBoth, "daySkin");
    const page2NightField = fieldEntry(p2RecordAfterBoth, "nightSkin");
    const page2DayField = fieldEntry(p2RecordAfterBoth, "daySkin");

    // 两标签各自刷新：sessionStorage 按标签保持，各自覆盖层恢复
    await page1.reload({ waitUntil: "domcontentloaded" });
    await page1.waitForSelector(SESSION_CARD, { timeout: 20_000 });
    await page2.reload({ waitUntil: "domcontentloaded" });
    await page2.waitForSelector(SESSION_CARD, { timeout: 20_000 });
    const p1RecordAfterReload = parseSessionSkin(await dumpSessionStorage(page1));
    const p2RecordAfterReload = parseSessionSkin(await dumpSessionStorage(page2));
    const p1AfterReload = await measure(page1);
    const p2AfterReload = await measure(page2);
    await page1.click(SESSION_CARD);
    await page1.waitForSelector('[data-testid="session-detail"]');
    const p1WorkspaceSkin = (await measure(page1)).skin;
    await screenshot(page1, "two-page-after-reload");

    await page2.click(SESSION_CARD);
    await page2.waitForSelector('[data-testid="session-detail"]');
    await openSettings(page2);
    await selectOption(page2, "theme-option-dark");
    await closeSettings(page2);
    await page2.waitForTimeout(150);
    const p2Dark = await measure(page2);
    await screenshot(page2, "two-page-p2-refreshed-dark");
    const assertions = {
      p1DayRestored: p1AfterReload.skin === "lmist",
      p2DayFallsBackToHost: p2AfterReload.skin === "lpaper",
      p2HasNoDayOverride: fieldEntry(p2RecordAfterReload, "daySkin") === null,
      p2NightRestoredAfterDark: p2Dark.skin === "ndeep",
      p2DarkTheme: p2Dark.theme === "dark",
    };
    if (Object.values(assertions).some((value) => value !== true)) {
      throw new Error(`two-page skin assertions failed: ${JSON.stringify(assertions)}`);
    }

    record("two-page-skin-isolation", {
      p2SkinBefore,
      p1SkinAfter,
      p2SkinAfterP1,
      page1DayFieldAfterBoth: page1DayField,
      page2NightFieldAfterBoth: page2NightField,
      page2DayFieldAfterBoth: page2DayField,
      page1RecordAfterReload: p1RecordAfterReload,
      page2RecordAfterReload: p2RecordAfterReload,
      p1AfterReloadSkin: p1AfterReload.skin,
      p2AfterReloadSkin: p2AfterReload.skin,
      p1AfterReloadTheme: p1AfterReload.theme,
      p2AfterReloadTheme: p2AfterReload.theme,
      p2DarkRenderedSkin: p2Dark.skin,
      p2DarkRenderedTheme: p2Dark.theme,
      p2DarkRenderedLayout: p2Dark.layout,
      p1WorkspaceSkinAfterReload: p1WorkspaceSkin,
      renderedAssertions: assertions,
    });
  } finally {
    await context.close();
  }
}

async function runSkinStorageFailure(browser, origin) {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    colorScheme: "light",
  });
  await context.addInitScript(() => {
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function patchedSetItem(key, value) {
      if (String(key).startsWith("tuvis.mobile.skin-user.v2:")) {
        throw new DOMException("quota exceeded", "QuotaExceededError");
      }
      return original.call(this, key, value);
    };
  });
  try {
    const page = await openProductPage(context, origin);
    const before = await measure(page);
    await openSettings(page);
    await selectOption(page, "day-skin-option-lmist");
    const failure = await page.textContent('[data-testid="skin-save-failed"]');
    const after = await measure(page);
    const promptBox = await page.evaluate(() => {
      const prompt = document.querySelector('[data-testid="skin-save-failed"]');
      const card = prompt?.closest("section") ?? null;
      if (prompt === null) return null;
      const box = prompt.getBoundingClientRect();
      const cardBox = card?.getBoundingClientRect() ?? null;
      return {
        top: Math.round(box.top * 100) / 100,
        bottom: Math.round(box.bottom * 100) / 100,
        viewportHeight: window.innerHeight,
        visibleWithoutScroll: box.top >= 0 && box.bottom <= window.innerHeight,
        offsetFromCardTop:
          cardBox === null ? null : Math.round((box.top - cardBox.top) * 100) / 100,
      };
    });
    const recordAfterFailure = parseSessionSkin(await dumpSessionStorage(page));
    const userKeys = Object.keys(recordAfterFailure?.fields ?? {});
    await screenshot(page, "skin-storage-failure");
    record("skin-storage-failure", {
      skinBefore: before.skin,
      skinAfterFailure: after.skin,
      failureText: failure,
      promptBox,
      userKeysWritten: userKeys,
    });
  } finally {
    await context.close();
  }
}

async function runThemeAndDraftRoundtrip(browser, origin) {
  await withScenario(browser, origin, { width: 390 }, async (context) => {
    const page = await openProductPage(context, origin);
    const draft = "测量草稿：设置往返后应保留";
    await page.fill('[data-testid="composer-input"]', draft);
    await openSettings(page);
    await selectOption(page, "theme-option-dark");
    await closeSettings(page);
    const data = await measure(page);
    const draftAfter = await page.inputValue('[data-testid="composer-input"]');
    const messageArea = '[data-testid="message-area"]';
    const variablesAfter = await page.evaluate((selector) => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const style = getComputedStyle(element);
      return {
        textSm: style.getPropertyValue("--text-sm").trim(),
        fontScale: element.getAttribute("data-font-scale"),
      };
    }, messageArea);
    record("theme-draft-roundtrip-390", {
      theme: data.theme,
      skin: data.skin,
      draftAfter,
      draftPreserved: draftAfter === draft,
      layout: data.layout,
      ...variablesAfter,
    });
    await screenshot(page, "theme-dark-draft-390");
  });
}

/** 复制标签页/带 opener 打开：sessionStorage 会被复制，必须靠活页握手拆 identity。 */
async function runCopiedTabCheck(browser, origin, noBroadcastChannel) {
  const label = noBroadcastChannel ? "copied-tab-no-bc" : "copied-tab-identity";
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    colorScheme: "light",
  });
  await context.addInitScript((dropChannel) => {
    window.__initialSkin = {};
    for (let i = 0; i < sessionStorage.length; i += 1) {
      const key = sessionStorage.key(i);
      if (key !== null && key.startsWith("tuvis.mobile.skin-user.v2:")) {
        window.__initialSkin[key] = sessionStorage.getItem(key);
      }
    }
    if (dropChannel) {
      try {
        Object.defineProperty(window, "BroadcastChannel", {
          value: undefined,
          configurable: true,
        });
      } catch {
        delete window.BroadcastChannel;
      }
    }
  }, noBroadcastChannel);
  try {
    const page1 = await openProductPage(context, origin);
    // 原页先写同一字段，再复制标签（复制页继承 sessionStorage 初值）
    await openSettings(page1);
    await selectOption(page1, "day-skin-option-lmist");
    await closeSettings(page1);
    const p1Key = await page1.evaluate(
      () =>
        Object.keys(sessionStorage).find((key) => key.startsWith("tuvis.mobile.skin-user.v2:")) ??
        null
    );
    const p1Value =
      p1Key === null ? null : await page1.evaluate((key) => sessionStorage.getItem(key), p1Key);
    const p1Before = await measure(page1);

    const popupPromise = page1.waitForEvent("popup");
    await page1.evaluate(() => {
      window.open(window.location.href, "_blank");
    });
    const page2 = await popupPromise;
    await page2.waitForSelector(SESSION_CARD, { timeout: 20_000 });
    const p2InitialSkinStorage = await page2.evaluate(() => window.__initialSkin);
    const p2InitialSession = await page2.evaluate(() => {
      const out = {};
      for (let i = 0; i < sessionStorage.length; i += 1) {
        const key = sessionStorage.key(i);
        if (key !== null && key.startsWith("tuvis.mobile.skin-user.v2:")) {
          out[key] = sessionStorage.getItem(key);
        }
      }
      return out;
    });
    const p2ChannelType = await page2.evaluate(() => typeof window.BroadcastChannel);

    // 复制页立即改/清同一字段（不等待任何握手）
    await page2.click(SESSION_CARD);
    await page2.waitForSelector('[data-testid="session-detail"]');
    const p2InitialSkin = (await measure(page2)).skin;
    await openSettings(page2);
    await selectOption(page2, "day-skin-option-lpure");
    await closeSettings(page2);
    await openSettings(page2);
    await page2.click('[data-testid="skin-restore-host"]');
    await closeSettings(page2);

    // 原页 sessionStorage 与渲染都不受复制页改/清影响
    const p1ValueAfterBClear =
      p1Key === null ? null : await page1.evaluate((key) => sessionStorage.getItem(key), p1Key);
    const p1RenderAfterBClear = (await measure(page1)).skin;

    await page1.reload({ waitUntil: "domcontentloaded" });
    await page1.waitForSelector(SESSION_CARD, { timeout: 20_000 });
    const p1AfterReload = await measure(page1);
    await page1.click(SESSION_CARD);
    await page1.waitForSelector('[data-testid="session-detail"]');
    const p1WorkspaceSkin = (await measure(page1)).skin;
    await screenshot(page1, `${label}-p1-after-b-clear`);

    await page2.reload({ waitUntil: "domcontentloaded" });
    await page2.waitForSelector(SESSION_CARD, { timeout: 20_000 });
    const p2AfterReload = await measure(page2);
    const p2RecordAfterReload = parseSessionSkin(await dumpSessionStorage(page2));
    await screenshot(page2, `${label}-p2-cleared`);

    const assertions = {
      sessionStorageCopied:
        p1Key !== null &&
        p2InitialSkinStorage[p1Key] !== undefined &&
        p2InitialSkinStorage[p1Key] === p1Value,
      p2InitiallyShowsCopiedSkin: p2InitialSkin === "lmist",
      p1SessionUnchangedAfterP2EditClear: p1ValueAfterBClear === p1Value,
      p1RenderUnchangedAfterP2EditClear: p1RenderAfterBClear === "lmist",
      p1AfterReload: p1AfterReload.skin === "lmist",
      p1WorkspaceSkin: p1WorkspaceSkin === "lmist",
      p2FallsBackToHost: p2AfterReload.skin === "lpaper",
      p2KeyCleared: fieldEntry(p2RecordAfterReload, "daySkin") === null,
      ...(noBroadcastChannel ? { broadcastChannelAbsent: p2ChannelType === "undefined" } : {}),
    };
    if (Object.values(assertions).some((value) => value !== true)) {
      throw new Error(`${label} assertions failed: ${JSON.stringify(assertions)}`);
    }
    record(label, {
      noBroadcastChannel,
      broadcastChannelTypeOnCopy: p2ChannelType,
      p1Key,
      p1ValueBefore: p1Value,
      p1ValueAfterBClear,
      p1BeforeSkin: p1Before.skin,
      p1RenderAfterBClear,
      p2InitialSession,
      p2InitialSkin,
      p2RecordAfterReload,
      p1AfterReloadSkin: p1AfterReload.skin,
      p1WorkspaceSkin,
      p2AfterReloadSkin: p2AfterReload.skin,
      assertions,
    });
  } finally {
    await context.close();
  }
}

async function runCopiedTabIdentity(browser, origin) {
  await runCopiedTabCheck(browser, origin, false);
  await runCopiedTabCheck(browser, origin, true);
}

function osascript(script) {
  execFileSync("osascript", ["-e", script], { timeout: 8000 });
}

/** 真实 Chrome 页面缩放（Cmd+加号，非视口模拟）：headed Chrome + macOS System Events。
 *  返回缩放后的 devicePixelRatio/innerWidth；失败时记录原因而不是静默改回视口模拟。 */
async function runNativeBrowserZoom(origin) {
  let headed;
  try {
    headed = await chromium.launch({
      headless: false,
      channel: "chrome",
      args: ["--window-size=1460,980"],
    });
  } catch (error) {
    record("native-browser-zoom", { unavailable: String(error) });
    return;
  }
  const context = await headed.newContext({
    viewport: { width: 1440, height: 900 },
    colorScheme: "light",
  });
  try {
    const page = await openProductPage(context, origin);
    const pressPlus = () =>
      osascript('tell application "System Events" to keystroke "+" using command down');
    const resetZoom = () =>
      osascript('tell application "System Events" to keystroke "0" using command down');
    osascript('tell application "Google Chrome" to activate');
    await page.waitForTimeout(600);
    resetZoom();
    await page.waitForTimeout(600);
    const baseline = await measure(page);
    record("native-browser-zoom-100", baseline);

    for (const target of [125, 200]) {
      resetZoom();
      await page.waitForTimeout(500);
      let current = await measure(page);
      let presses = 0;
      while (current.dpr < target / 100 - 0.02 && presses < 10) {
        pressPlus();
        presses += 1;
        await page.waitForTimeout(650);
        current = await measure(page);
      }
      record(`native-browser-zoom-${target}`, { ...current, zoomPresses: presses });
      await screenshot(
        page,
        `native-zoom-${target}-${current.layout}`,
        `native-browser-zoom-${target}`
      );
    }
    resetZoom();
    await page.waitForTimeout(400);
  } catch (error) {
    record("native-browser-zoom", { unavailable: String(error) });
  } finally {
    await context.close();
    await headed.close();
  }
}

/** 真实鼠标 / 键盘 / 触屏拖动与粗指针命中区。 */
async function runRealDragInteractions(browser, origin) {
  // 1) 鼠标拖动 + 键盘
  const desktop = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    colorScheme: "light",
  });
  try {
    const page = await openProductPage(desktop, origin);
    const handle = page.locator('[data-testid="board-split-handle"]');
    const before = await measure(page);
    const beforeValue = Number(await handle.getAttribute("aria-valuenow"));
    await screenshot(page, "separator-default-1440", "separator-default-1440");
    const box = await handle.boundingBox();
    if (box !== null) {
      await screenshot(page, "separator-default-closeup", "separator-default-closeup", {
        x: Math.max(0, box.x - 40),
        y: Math.max(0, box.y + box.height / 2 - 100),
        width: 120,
        height: 200,
      });
      const cx = box.x + box.width / 2;
      const cy = box.y + box.height / 2;
      await page.mouse.move(cx, cy);
      await page.mouse.down();
      await page.mouse.move(cx - 60, cy, { steps: 6 });
      await page.mouse.up();
      await page.waitForTimeout(120);
      const afterMouse = await measure(page);
      const afterValue = Number(await handle.getAttribute("aria-valuenow"));
      record("drag-mouse-1440", {
        beforeWidth: before.paneA?.width ?? null,
        afterWidth: afterMouse.paneA?.width ?? null,
        changed: (afterMouse.paneA?.width ?? 0) < (before.paneA?.width ?? 0),
        beforeValue,
        afterValue,
        layout: afterMouse.layout,
      });
    }

    await handle.focus();
    await page.keyboard.press("Home");
    const atHome = Number(await handle.getAttribute("aria-valuenow"));
    await page.keyboard.press("ArrowRight");
    const afterKey = Number(await handle.getAttribute("aria-valuenow"));
    await page.keyboard.press("End");
    const atEnd = Number(await handle.getAttribute("aria-valuenow"));
    const endMax = Number(await handle.getAttribute("aria-valuemax"));
    await page.keyboard.press("ArrowRight");
    const afterEnd = Number(await handle.getAttribute("aria-valuenow"));
    const atMaxState = await measure(page);
    record("drag-keyboard-1440", {
      atHome,
      afterArrowRight: afterKey,
      atEnd,
      endMax,
      afterArrowBeyondEnd: afterEnd,
      keyStep: afterKey - atHome,
      handleStateAtEnd: atMaxState.boardHandleState,
    });
    await screenshot(page, "separator-at-max-1440", "separator-at-max-1440");
    const maxBox = await handle.boundingBox();
    if (maxBox !== null) {
      await screenshot(page, "separator-at-max-closeup", "separator-at-max-closeup", {
        x: Math.max(0, maxBox.x - 40),
        y: Math.max(0, maxBox.y + maxBox.height / 2 - 100),
        width: 120,
        height: 200,
      });
    }
    await screenshot(page, "drag-keyboard-1440", "drag-keyboard-1440");

    // 细指针 320/125%：发送键视觉高度仍 40px，向下命中区可达 44px 起测，顶栏不溢出
    await page.setViewportSize({ width: 320, height: 800 });
    await setUiScale(page, 125);
    await page.waitForTimeout(250);
    const compactFine = await measure(page);
    record("compact-fine-320-ui125", compactFine);
    await screenshot(page, "compact-fine-320-ui125", "compact-fine-320-ui125");

    // 紧凑分栏菜单打开态：六项与禁用原因都在视口内（不是右对齐到触发器左侧溢出）
    await page.click('[data-testid="layout-control"]');
    await page.waitForSelector('[data-testid="layout-menu"]');
    const menuGeometry = await page.evaluate(() => {
      const menu = document.querySelector('[data-testid="layout-menu"]');
      const round = (value) => Math.round(value * 100) / 100;
      const box = (element) => {
        const rect = element.getBoundingClientRect();
        return {
          left: round(rect.left),
          right: round(rect.right),
          top: round(rect.top),
          bottom: round(rect.bottom),
          insideViewport:
            rect.left >= -0.5 &&
            rect.right <= window.innerWidth + 0.5 &&
            rect.top >= -0.5 &&
            rect.bottom <= window.innerHeight + 0.5,
        };
      };
      const options = [...menu.querySelectorAll('[data-testid^="layout-option-"]')].map((node) => ({
        testId: node.getAttribute("data-testid"),
        disabled: node.disabled === true,
        ...box(node),
      }));
      const reasons = [...menu.querySelectorAll('[data-testid^="layout-reason-"]')].map((node) => ({
        testId: node.getAttribute("data-testid"),
        text: node.textContent,
        ...box(node),
      }));
      return {
        menu: box(menu),
        options,
        reasons,
        allOptionsInside: options.every((item) => item.insideViewport),
        allReasonsInside: reasons.every((item) => item.insideViewport),
        scrollHeight: menu.scrollHeight,
        clientHeight: menu.clientHeight,
      };
    });
    record("compact-layout-menu-320-ui125", menuGeometry);
    await screenshot(page, "compact-layout-menu-320-ui125", "compact-layout-menu-320-ui125");
    if (
      !menuGeometry.menu.insideViewport ||
      !menuGeometry.allOptionsInside ||
      !menuGeometry.allReasonsInside ||
      menuGeometry.options.length !== 6
    ) {
      throw new Error(`compact layout menu geometry failed: ${JSON.stringify(menuGeometry)}`);
    }
  } finally {
    await desktop.close();
  }

  // 2) 触屏拖动 + 粗指针命中区（1440 与 320/125%）
  const touch = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    hasTouch: true,
    colorScheme: "light",
  });
  try {
    const page = await openProductPage(touch, origin);
    const cdp = await touch.newCDPSession(page);
    const handle = page.locator('[data-testid="board-split-handle"]');
    const before = await measure(page);
    const beforeValue = Number(await handle.getAttribute("aria-valuenow"));
    const box = await handle.boundingBox();
    let afterTouch = before;
    if (box !== null) {
      const x = box.x + box.width / 2;
      const y = box.y + box.height / 2;
      await cdp.send("Input.dispatchTouchEvent", {
        type: "touchStart",
        touchPoints: [{ x, y, id: 1, radiusX: 8, radiusY: 8, force: 1 }],
      });
      for (let step = 1; step <= 6; step += 1) {
        await cdp.send("Input.dispatchTouchEvent", {
          type: "touchMove",
          touchPoints: [{ x: x - (60 * step) / 6, y, id: 1, radiusX: 8, radiusY: 8, force: 1 }],
        });
        await page.waitForTimeout(40);
      }
      await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      await page.waitForTimeout(150);
      afterTouch = await measure(page);
    }
    record("drag-touch-1440", {
      coarsePointer: before.coarsePointer,
      boardHandleWidth: before.boardHandle?.width ?? null,
      boardHitLeft: before.boardHitLeft,
      boardHitRight: before.boardHitRight,
      sendVisual: before.send,
      sendHitBelow: before.sendHitBelow,
      sendHitAbove: before.sendHitAbove,
      beforeWidth: before.paneA?.width ?? null,
      afterWidth: afterTouch.paneA?.width ?? null,
      changed: (afterTouch.paneA?.width ?? 0) < (before.paneA?.width ?? 0),
      beforeValue,
      afterValue: Number(await handle.getAttribute("aria-valuenow")),
    });
    await screenshot(page, "drag-touch-1440", "drag-touch-1440");

    // 320 CSS px + 界面 125%：顶栏不溢出、发送键热区向下扩且不侵占输入区
    await page.setViewportSize({ width: 320, height: 800 });
    await setUiScale(page, 125);
    await page.waitForTimeout(250);
    const compact = await measure(page);
    record("compact-320-ui125", compact);
    await screenshot(page, "compact-320-ui125", "compact-320-ui125");
  } finally {
    await touch.close();
  }
}

/** 候选源码快速摘要（不含 dist）：用于等待并行工作树安静下来再开测。 */
function quickCandidateDigest() {
  const status = runGit(["status", "--porcelain=v1", "-uall"]) ?? "";
  const diff = runGit(["diff"]) ?? "";
  const untracked = captureUntrackedFiles();
  return sha256Text(`${status}\n${sha256Text(diff)}\n${untracked.digest}`);
}

async function waitForStableCandidate() {
  const stableMs = Number(process.env.STABILITY_MS ?? 8000);
  const maxWaitMs = Number(process.env.STABILITY_MAX_MS ?? 180000);
  const started = Date.now();
  let previous = null;
  let since = Date.now();
  while (Date.now() - started < maxWaitMs) {
    const current = quickCandidateDigest();
    if (current !== previous) {
      previous = current;
      since = Date.now();
    } else if (Date.now() - since >= stableMs) {
      return current;
    }
    await new Promise((resolve) => setTimeout(resolve, 2000));
  }
  throw new Error("候选源码在等待窗口内仍在变化；请等并行改动结束后重跑。");
}

async function main() {
  await waitForStableCandidate();
  // 先构建再测量：build.log 与 dist-mobile 产物一起进指纹，杜绝旧产物配新日志。
  let buildType = "pnpm build:mobile";
  let buildLog;
  try {
    buildLog = execFileSync("pnpm", ["build:mobile"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
      timeout: 300_000,
    });
  } catch (error) {
    const failure = [
      "pnpm build:mobile FAILED (tsc gate not green on this tree)",
      String(error?.stdout ?? ""),
      String(error?.stderr ?? ""),
    ].join("\n");
    fs.writeFileSync(path.join(OUT_DIR, "build-failure.log"), failure);
    if (process.env.ALLOW_BUILD_WITHOUT_TSC !== "1") throw error;
    // 仅限并行工作树里 tsc 被他人文件阻塞时的视觉测量兜底；指纹会明确标注。
    buildType = "vite-only fallback (pnpm build:mobile blocked by tsc)";
    buildLog =
      failure +
      "\n\n--- fallback: vite build --config vite.config.mobile.ts ---\n" +
      execFileSync("npx", ["vite", "build", "--config", "vite.config.mobile.ts"], {
        cwd: REPO_ROOT,
        encoding: "utf8",
        timeout: 300_000,
      });
  }
  fs.writeFileSync(path.join(OUT_DIR, "build.log"), buildLog);
  const fingerprint = captureFingerprint(buildLog, buildType);

  const server = await startMeasurementServer({ root: path.resolve(REPO_ROOT, "dist-mobile") });
  const browser = await chromium.launch({
    headless: true,
    channel: "chrome",
    args: ["--disable-popup-blocking"],
  });
  try {
    await runLayoutMatrix(browser, server.origin);
    await runUiScales(browser, server.origin);
    await runBrowserZoom(browser, server.origin);
    await runFontAndUiIndependence(browser, server.origin);
    await runTwoPageSkinIsolation(browser, server.origin);
    await runSkinStorageFailure(browser, server.origin);
    await runThemeAndDraftRoundtrip(browser, server.origin);
    await runRealDragInteractions(browser, server.origin);
    await runCopiedTabIdentity(browser, server.origin);
    // 原生缩放会另开 headed Chrome 接收系统快捷键；必须在伺服关闭前跑。
    await runNativeBrowserZoom(server.origin);
  } finally {
    await browser.close();
    await server.close();
  }

  // 每张截图必须由本次运行写出（空目录 + mtime 校验），避免残留旧图。
  for (const shot of screenshots) {
    const stat = fs.statSync(path.join(OUT_DIR, shot.file));
    if (stat.mtimeMs < RUN_STARTED_AT) {
      throw new Error(`截图不是本次生成的残留文件：${shot.file}`);
    }
  }

  // 测量结束复核候选未变：源码（含未跟踪内容）与构建产物任一变化即作废本轮证据。
  const fingerprintAfter = captureFingerprint(buildLog, buildType);
  const candidateStable =
    fingerprintAfter.candidateDigest === fingerprint.candidateDigest &&
    fingerprintAfter.html.sha256 === fingerprint.html.sha256 &&
    fingerprintAfter.assets.every(
      (asset, index) => asset.sha256 === fingerprint.assets[index]?.sha256
    );
  if (!candidateStable) {
    throw new Error(
      `candidate changed during measurement: before=${fingerprint.candidateDigest} after=${fingerprintAfter.candidateDigest}`
    );
  }

  const output = {
    generatedAt: new Date().toISOString(),
    outDir: OUT_DIR,
    fingerprint: { ...fingerprint, after: fingerprintAfter, candidateStable },
    results,
    screenshots,
  };
  fs.writeFileSync(path.join(OUT_DIR, "result.json"), JSON.stringify(output, null, 2));

  // 精简表格（便于贴入验收记录）
  const rows = results
    .filter((item) =>
      /^layout-|^viewport-equivalent-zoom|^native-browser-zoom|^font-|^two-page|^skin-storage|^theme-draft|^drag-|^compact-/.test(
        item.scenario
      )
    )
    .map((item) =>
      [
        item.scenario,
        item.layout ?? "-",
        item.tier ?? "-",
        item.grid?.width ?? "-",
        item.paneA?.width ?? "-",
        item.paneB?.width ?? "-",
        item.paneC?.width ?? "-",
        item.send ? `${item.send.width}x${item.send.height}` : "-",
        item.bodyFontSize ?? "-",
        item.rootFontSize ?? "-",
        item.skin ?? "-",
      ].join("\t")
    );
  console.log(
    ["scenario\tlayout\ttier\tgrid\tpaneA\tpaneB\tpaneC\tsend\tbodyFont\trootFont\tskin"]
      .concat(rows)
      .join("\n")
  );
  console.log(`\nJSON: ${path.join(OUT_DIR, "result.json")}`);
  console.log(`SHOTS: ${SHOT_DIR}`);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
