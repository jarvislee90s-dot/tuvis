// 生产移动前端 + 系统 Chrome + 回环受控服务的隔离第一签证据。
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { startIsolatedSmokeServer } from "./remote-web-isolated-smoke-server.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "..");
const DIST_MOBILE_DIR = path.join(REPO, "dist-mobile");
const OUT_DIR = process.env.OUT_DIR
  ? path.resolve(process.env.OUT_DIR)
  : fs.mkdtempSync(path.join(os.tmpdir(), "tuvis-remote-web-isolated-smoke-"));
fs.mkdirSync(OUT_DIR, { recursive: true });

function computeBuildArtifactDigest(rootDir) {
  const entryHtml = path.join(rootDir, "mobile.html");
  if (!fs.existsSync(entryHtml)) {
    throw new Error(`缺少生产构建产物：${entryHtml}，请先执行 pnpm build:mobile`);
  }
  const files = [];
  const walk = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile()) files.push(full);
    }
  };
  walk(rootDir);
  files.sort();
  const hash = crypto.createHash("sha256");
  for (const file of files) {
    hash.update(path.relative(rootDir, file));
    hash.update("\0");
    hash.update(fs.readFileSync(file));
    hash.update("\0");
  }
  return {
    root: rootDir,
    fileCount: files.length,
    mobileHtmlMtimeIso: fs.statSync(entryHtml).mtime.toISOString(),
    sha256: hash.digest("hex"),
  };
}
const buildSnapshotDir = path.join(OUT_DIR, "dist-mobile-snapshot");
fs.cpSync(DIST_MOBILE_DIR, buildSnapshotDir, { recursive: true });
const buildArtifact = computeBuildArtifactDigest(buildSnapshotDir);
const require = createRequire(import.meta.url);
const candidates = [process.env.PLAYWRIGHT_PATH, "playwright"].filter(Boolean);
let playwright;
for (const candidate of candidates) {
  try {
    playwright = require(candidate);
    break;
  } catch {
    // 尝试下一个已存在的本地包；不下载浏览器、不访问外部服务。
  }
}
if (!playwright) throw new Error("找不到本地 Playwright；请设置 PLAYWRIGHT_PATH");
const head = execFileSync("git", ["rev-parse", "HEAD"], { cwd: REPO, encoding: "utf8" }).trim();
const server = await startIsolatedSmokeServer({ root: buildSnapshotDir });
const assertions = [];
const screenshots = [];
const startedAt = new Date().toISOString();

function check(name, condition, details = undefined) {
  assertions.push({
    name,
    passed: Boolean(condition),
    ...(details === undefined ? {} : { details }),
  });
  if (!condition)
    throw new Error(
      `断言失败：${name}${details === undefined ? "" : ` ${JSON.stringify(details)}`}`
    );
}

async function until(action, message, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (action()) return;
    if (Date.now() >= deadline) throw new Error(`等待超时：${message}`);
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
}

async function shot(page, name) {
  const file = path.join(OUT_DIR, `${name}.png`);
  await page.screenshot({ path: file, fullPage: false });
  screenshots.push({
    file: path.relative(REPO, file),
    bytes: fs.statSync(file).size,
    sha256: crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex"),
  });
}

async function openBoard(context) {
  const page = await context.newPage();
  await page.goto(`${server.origin}/m/`, { waitUntil: "domcontentloaded" });
  await page.waitForSelector('[data-testid="session-claude-isolated-smoke-session"]', {
    timeout: 20_000,
  });
  return page;
}

async function openSession(page) {
  await page.click('[data-testid="session-claude-isolated-smoke-session"]');
  await page.waitForSelector('[data-testid="session-detail"]');
  await page.waitForSelector('[data-testid="assistant-message-copy-2"]');
}

async function openCodexSession(page) {
  await page.click('[data-testid="session-codex-isolated-codex-session"]');
  await page.waitForSelector('[data-testid="session-detail"]');
  await page.waitForFunction(() =>
    document.querySelector('[data-testid="message-area"]')?.textContent?.includes("只读题文")
  );
}

async function openZcodeSession(page) {
  await page.click('[data-testid="session-zcode-isolated-zcode-session"]');
  await page.waitForSelector('[data-testid="session-detail"]');
  await page.waitForSelector('[data-testid="zcode-control-panel"][data-connection-state="paired"]');
}

function zcodePostCount(kind = null) {
  return server.state.zcodeActions.filter((entry) => kind === null || entry.action.kind === kind)
    .length;
}

async function openWorkspaceSettings(page) {
  await page.click('[data-testid="settings-open"]');
  await page.waitForSelector('[data-testid="remote-settings-page"]');
}

async function closeSettings(page) {
  await page.click('[data-testid="remote-settings-back"]');
  await page.waitForSelector('[data-testid="remote-settings-page"]', { state: "detached" });
}

async function chooseWorkspaceLayout(page, layout) {
  await page.click('[data-testid="layout-control"]');
  await page.click(`[data-testid="layout-option-${layout}"]`);
  await page.waitForFunction(
    (expected) =>
      document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") ===
      expected,
    layout
  );
}

async function openFileList(page) {
  const back = page.locator('[data-testid="preview-back-list"]');
  if (await back.isVisible().catch(() => false)) {
    await back.click();
    return;
  }
  const panel = page.locator('[data-testid="file-panel"]');
  const sheetTab = page.locator('[data-testid="sheet-tab-files"]');
  if (await sheetTab.isVisible().catch(() => false)) {
    await sheetTab.click();
  } else if (!(await panel.isVisible().catch(() => false))) {
    const opener = page.locator('[data-testid="file-panel-button"]');
    if ((await opener.count()) === 0) {
      const state = await page.evaluate(() => ({
        layout: document
          .querySelector('[data-testid="workspace-grid"]')
          ?.getAttribute("data-layout"),
        testIds: [...document.querySelectorAll("[data-testid]")]
          .map((node) => node.getAttribute("data-testid"))
          .filter((id) => id.includes("preview") || id.includes("file")),
      }));
      throw new Error(`无法打开文件列表：${JSON.stringify(state)}`);
    }
    await opener.click();
  }
  await page.waitForSelector('[data-testid="file-panel"]', { state: "visible" });
}

async function removeAttachments(page) {
  const buttons = page.getByRole("button", { name: /移除附件/ });
  while ((await buttons.count()) > 0) await buttons.first().click();
}

async function upload(page, name, size, mimeType = "text/plain") {
  await removeAttachments(page);
  const before = server.state.uploads.length;
  await page.setInputFiles('[data-testid="attach-file-input"]', {
    name,
    mimeType,
    buffer: Buffer.alloc(size, 0x61),
  });
  await page.waitForFunction(
    (fileName) =>
      document.querySelector('[data-testid="attachment-chips"]')?.textContent?.includes(fileName),
    name
  );
  return before;
}

const browser = await playwright.chromium.launch({
  headless: true,
  executablePath:
    process.env.CHROME_PATH ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
});

try {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 1000 },
    colorScheme: "light",
    deviceScaleFactor: 1,
  });
  context.grantPermissions(["clipboard-read", "clipboard-write"], { origin: server.origin });
  const page = await openBoard(context);

  const iconMetrics = await page.evaluate(() =>
    ["create-open", "history-open", "board-layout-open"].map((id) => {
      const element = document.querySelector(`[data-testid="${id}"]`);
      const rect = element.getBoundingClientRect();
      return { id, text: element.textContent, height: rect.height, width: rect.width };
    })
  );
  check(
    "W1 首页新建/历史/布局均为纯图标",
    iconMetrics.every((item) => item.text === ""),
    iconMetrics
  );
  check(
    "W1 三按钮同高同宽",
    new Set(iconMetrics.map((item) => `${item.height}x${item.width}`)).size === 1,
    iconMetrics
  );
  await page.click('[data-testid="board-layout-open"]');
  const thumbnails = await page
    .locator('[data-testid^="board-layout-thumbnail-"]')
    .evaluateAll((nodes) => nodes.map((node) => node.getAttribute("data-panes")));
  check("W2 布局菜单只有六种组合", thumbnails.length === 6, thumbnails);
  check(
    "W2 缩略图按甲乙丙生产栏序",
    JSON.stringify(thumbnails) === JSON.stringify(["a", "b", "c", "a,b", "b,c", "a,b,c"]),
    thumbnails
  );
  await shot(page, "N13-01-board-wide-layout-menu");
  await page.keyboard.press("Escape");

  await openSession(page);
  check(
    "W3 三栏档首次入场为甲乙丙",
    (await page.getAttribute('[data-testid="workspace-grid"]', "data-layout")) === "abc"
  );
  await page.setViewportSize({ width: 1000, height: 900 });
  await page.waitForFunction(
    () =>
      document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") === "bc"
  );
  check(
    "V1 三栏缩至双栏采用阅读优先乙丙",
    (await page.getAttribute('[data-testid="workspace-grid"]', "data-layout")) === "bc"
  );
  await shot(page, "V1-03-three-to-two-reading-priority");
  await page.click('[data-testid="detail-back"]');
  await openSession(page);
  check(
    "W3 双栏档首次入场为甲乙",
    (await page.getAttribute('[data-testid="workspace-grid"]', "data-layout")) === "ab"
  );
  await shot(page, "V1-02-two-pane-entry");

  const equalWidths = await page.evaluate(() => ({
    board: document.querySelector('[data-testid="workspace-pane-a"]').getBoundingClientRect().width,
    conversation: document
      .querySelector('[data-testid="pane-conversation"]')
      .getBoundingClientRect().width,
  }));
  check(
    "W5 双栏默认扣除分隔条后均分",
    Math.abs(equalWidths.board - equalWidths.conversation) <= 1.5,
    equalWidths
  );
  const handle = page.locator('[data-testid="board-split-handle"]');
  await shot(page, "V2-01-board-split-default");
  const beforeDrag = Number(await handle.getAttribute("aria-valuenow"));
  await handle.focus();
  await page.keyboard.press("ArrowRight");
  check(
    "W5 分隔条键盘调整真实栏宽",
    Number(await handle.getAttribute("aria-valuenow")) === beforeDrag + 24
  );
  const handleBox = await handle.boundingBox();
  await page.mouse.move(handleBox.x + handleBox.width / 2, handleBox.y + 30);
  await page.mouse.down();
  await page.mouse.move(handleBox.x + handleBox.width / 2 + 35, handleBox.y + 30, { steps: 5 });
  await page.mouse.up();
  check(
    "W5 分隔条指针拖动真实栏宽",
    Number(await handle.getAttribute("aria-valuenow")) >= beforeDrag + 24
  );
  await shot(page, "N13-02-two-pane-split-drag");

  async function entryLayoutAtScale(width, scale) {
    const scaledContext = await browser.newContext({
      viewport: { width, height: 900 },
      colorScheme: "light",
    });
    const scaledPage = await openBoard(scaledContext);
    await scaledPage.click('[data-testid="board-settings-menu"]');
    await scaledPage.click(`[data-testid="ui-scale-option-${scale}"]`);
    await closeSettings(scaledPage);
    await openSession(scaledPage);
    const layout = await scaledPage.getAttribute('[data-testid="workspace-grid"]', "data-layout");
    await scaledContext.close();
    return layout;
  }
  check("W3 1100px + 90% 按实际栏宽进入甲乙丙", (await entryLayoutAtScale(1100, 90)) === "abc");
  check("W3 800px + 90% 按实际栏宽进入甲乙", (await entryLayoutAtScale(800, 90)) === "ab");

  await page.click('[data-testid="doc-link"]');
  await page.waitForSelector('[data-testid="file-preview"]');
  const detailHandle = page.locator('[data-testid="split-handle"]');
  const detailRatioBefore = Number(await detailHandle.getAttribute("aria-valuenow"));
  await detailHandle.focus();
  await page.keyboard.press("ArrowLeft");
  check(
    "V2 乙丙分隔条键盘调整真实比例",
    Number(await detailHandle.getAttribute("aria-valuenow")) !== detailRatioBefore
  );
  await shot(page, "V2-02-detail-split-keyboard");
  await page.fill('[data-testid="composer-input"]', "设置往返草稿（仅内存，不发送）");
  await openWorkspaceSettings(page);
  check(
    "S4 设置页只有一份实时预览",
    (await page.locator('[data-testid="remote-settings-preview"]').count()) === 1
  );
  const widePanes = await page
    .locator(".remote-settings-preview-panes > article")
    .evaluateAll((nodes) =>
      nodes.map((node) => ({
        top: node.getBoundingClientRect().top,
        left: node.getBoundingClientRect().left,
      }))
    );
  check(
    "S4 宽容器看板/对话/文件横排",
    widePanes.every((item) => item.top === widePanes[0].top) &&
      widePanes[0].left < widePanes[1].left &&
      widePanes[1].left < widePanes[2].left,
    widePanes
  );
  check(
    "S4 没有评审专用模拟窄屏",
    (await page.getByText("模拟窄屏", { exact: true }).count()) === 0
  );
  await shot(page, "V4-01-standard-ui100");

  await page.click('[data-testid="theme-option-light"]');
  await page.click('[data-testid="text-size-option-large"]');
  function previewMetrics() {
    const fontSize = (id) =>
      parseFloat(getComputedStyle(document.querySelector(`[data-testid="${id}"]`)).fontSize);
    return {
      assistant: fontSize("preview-assistant-text"),
      summary: fontSize("preview-tool-summary"),
      args: fontSize("preview-tool-args"),
      sendHeight: document.querySelector('[data-testid="preview-composer"]').getBoundingClientRect()
        .height,
    };
  }
  const largeFonts = await page.evaluate(previewMetrics);
  check(
    "S3 正文/工具摘要/参数同基线 1.25 倍",
    largeFonts.assistant === 17.5 && largeFonts.summary === 17.5 && largeFonts.args === 17.5,
    largeFonts
  );
  await shot(page, "V4-02-large-ui100");
  await page.click('[data-testid="ui-scale-option-125"]');
  const scaled = await page.evaluate(previewMetrics);
  check(
    "S3/S1 界面倍率不再放大阅读文字",
    scaled.assistant === largeFonts.assistant &&
      scaled.summary === largeFonts.summary &&
      scaled.args === largeFonts.args,
    scaled
  );
  check("S1 界面倍率增大操作控件", scaled.sendHeight > largeFonts.sendHeight, {
    before: largeFonts.sendHeight,
    after: scaled.sendHeight,
  });
  await page.click('[data-testid="day-skin-option-lpure"]');
  await page.click('[data-testid="skin-font-option-serif"]');
  await page.click('[data-testid="skin-radius-option-22"]');
  await page.click('[data-testid="skin-accent-option-top"]');
  const skinPreview = await page.evaluate(() => {
    const card = document.querySelector(".remote-preview-card");
    const style = getComputedStyle(card);
    return {
      radius: style.borderRadius,
      accent: document.querySelector(".remote-preview-card").style.borderTop,
      font: getComputedStyle(document.querySelector(".remote-preview-conversation-body"))
        .fontFamily,
    };
  });
  check(
    "V3 字体/圆角/点缀在实时预览实际生效",
    skinPreview.radius === "22px" && skinPreview.accent.includes("3px"),
    skinPreview
  );
  check("S5 未保存时零宿主写", server.state.appearanceWrites.length === 0);
  await page.locator('[data-testid="remote-settings-preview"]').scrollIntoViewIfNeeded();
  await shot(page, "V4-03-large-ui125-expanded");
  await page.click('[data-testid="appearance-save"]');
  await page.waitForFunction(() =>
    document
      .querySelector('[data-testid="appearance-save-status"]')
      ?.textContent?.includes("已保存")
  );
  check(
    "S5 显式保存只提交一次完整组合",
    server.state.appearanceWrites.length === 1,
    server.state.appearanceWrites[0]
  );
  check(
    "S5 保存载荷绑定原主机",
    server.state.appearanceWrites[0].expectedHostId === server.state.hostId
  );
  check(
    "S5 保存包含独立阅读/界面倍率",
    server.state.appearanceWrites[0].textSize === "large" &&
      server.state.appearanceWrites[0].uiScale === 125
  );
  await page.locator('[data-testid="remote-settings-preview"]').scrollIntoViewIfNeeded();
  await shot(page, "N13-04-settings-saved-wide");
  await closeSettings(page);
  check(
    "S5 返回保留会话草稿",
    (await page.inputValue('[data-testid="composer-input"]')) === "设置往返草稿（仅内存，不发送）"
  );
  check("S5 返回保留文件预览", (await page.locator('[data-testid="file-preview"]').count()) === 1);

  await page.click('[data-testid="process-toggle"]');
  await page.waitForFunction(
    () =>
      document.querySelector('[data-testid="process-toggle"]')?.getAttribute("aria-label") ===
      "收起全部"
  );
  check(
    "W4 单一过程控件切换到下一次收起",
    (await page.getAttribute('[data-testid="process-toggle"]', "aria-label")) === "收起全部"
  );
  const codeCopyButton = page
    .locator('[data-testid="msg-2"] [data-testid="copy-block"] button')
    .first();
  await codeCopyButton.click();
  const codeClipboard = await page.evaluate(() => navigator.clipboard.readText());
  check(
    "V5 代码块复制只含本块 JSON",
    codeClipboard.includes('"path":"/work/isolated-smoke/README.md"') &&
      !codeClipboard.includes("第一段 **原始 Markdown**"),
    { bytes: codeClipboard.length }
  );
  await page.click('[data-testid="assistant-message-copy-2"] button');
  const clipboard = await page.evaluate(() => navigator.clipboard.readText());
  check(
    "W6 整条复制保留原始 Markdown",
    clipboard.includes("第一段 **原始 Markdown**") &&
      clipboard.includes("```json") &&
      clipboard.includes("第二段 [打开 README]") &&
      clipboard.includes("末尾仍属于同一条助手消息"),
    { bytes: clipboard.length }
  );
  check(
    "W6 复制有短对勾反馈",
    (await page.locator('[data-testid="assistant-message-copy-2"] svg.lucide-check').count()) === 1
  );
  await shot(page, "N13-05-reading-expanded-copy");

  let before = await upload(page, "limit-minus-one.txt", server.state.limit - 1);
  await until(() => server.state.uploads.length === before + 1, "limit−1 上传");
  check("F1 limit−1 接受", server.state.uploads.at(-1).size === server.state.limit - 1);
  before = await upload(page, "limit-exact.txt", server.state.limit);
  await until(() => server.state.uploads.length === before + 1, "limit 上传", 30_000);
  check("F1 恰好 20 MiB 接受", server.state.uploads.at(-1).size === server.state.limit);
  before = await upload(page, "limit-plus-one.txt", server.state.limit + 1);
  await page.waitForFunction(() =>
    document
      .querySelector('[data-testid="attachment-chips"]')
      ?.textContent?.includes("limit-plus-one.txt")
  );
  check(
    "F1 limit+1 前端拒绝且零 HTTP 写",
    server.state.uploads.length === before,
    server.state.uploads.at(-1)
  );
  check(
    "F1 超限错误可见",
    (await page.textContent('[data-testid="attachment-chips"]')).includes("limit-plus-one.txt")
  );
  await removeAttachments(page);

  before = await upload(page, "pixel.tif", 4, "");
  await until(() => server.state.uploads.length === before + 1, "TIFF 上传");
  await page.fill('[data-testid="composer-input"]', "受控 TIFF 身份核验");
  await page.click('[data-testid="composer-send"]');
  await until(() => server.state.sends.length === 1, "受控发送");
  check(
    "F2 空 MIME 的 .tif 仍以 image 附件引用",
    server.state.sends[0].text.includes('<image path="/synthetic-uploads/pixel.tif">'),
    server.state.sends[0]
  );
  await removeAttachments(page);
  await context.close();

  // V4 真实阅读流：与设置样例分开，直接量 SessionDetail 的正文、工具摘要和展开参数。
  const readingContext = await browser.newContext({
    viewport: { width: 1100, height: 900 },
    colorScheme: "light",
  });
  const readingPage = await openBoard(readingContext);
  await openSession(readingPage);
  await readingPage.click('[data-testid="settings-open"]');
  await readingPage.click('[data-testid="text-size-option-standard"]');
  await readingPage.click('[data-testid="ui-scale-option-100"]');
  await closeSettings(readingPage);
  await readingPage.click('[data-testid="process-toggle"]');
  await readingPage.waitForSelector('[data-testid="tool-args-4"]', { state: "visible" });
  async function realReadingMetrics() {
    const size = (selector) =>
      parseFloat(getComputedStyle(document.querySelector(selector)).fontSize);
    return {
      assistant: size('[data-testid="msg-2"] .md-body'),
      summary: size('[data-testid="msg-4"] .fold-toggle'),
      args: size('[data-testid="tool-args-4"] pre'),
      sendHeight: document.querySelector('[data-testid="composer-send"]').getBoundingClientRect()
        .height,
    };
  }
  const realStandard = await readingPage.evaluate(realReadingMetrics);
  check(
    "V4 真实阅读流标准+100% 三处均为 14px",
    realStandard.assistant === 14 && realStandard.summary === 14 && realStandard.args === 14,
    realStandard
  );
  await shot(readingPage, "V4-04-real-standard-ui100");
  await readingPage.click('[data-testid="settings-open"]');
  await readingPage.click('[data-testid="text-size-option-large"]');
  await closeSettings(readingPage);
  const realLarge = await readingPage.evaluate(realReadingMetrics);
  check(
    "V4 真实阅读流大+100% 三处均为 17.5px",
    realLarge.assistant === 17.5 && realLarge.summary === 17.5 && realLarge.args === 17.5,
    realLarge
  );
  await shot(readingPage, "V4-05-real-large-ui100");
  await readingPage.click('[data-testid="settings-open"]');
  await readingPage.click('[data-testid="ui-scale-option-125"]');
  await closeSettings(readingPage);
  const realLargeUi125 = await readingPage.evaluate(realReadingMetrics);
  check(
    "V4 真实阅读流大+125% 字号不变且发送控件增大",
    realLargeUi125.assistant === 17.5 &&
      realLargeUi125.summary === 17.5 &&
      realLargeUi125.args === 17.5 &&
      realLargeUi125.sendHeight > realLarge.sendHeight,
    { before: realLarge, after: realLargeUi125 }
  );
  await shot(readingPage, "V4-06-real-large-ui125");
  await readingContext.close();

  // V5：Codex CLI 只读题文、ZCode 原生卡/纯日志、归档只读复制。
  const questionContext = await browser.newContext({
    viewport: { width: 1200, height: 950 },
    colorScheme: "light",
  });
  questionContext.grantPermissions(["clipboard-read", "clipboard-write"], {
    origin: server.origin,
  });
  const codexPage = await openBoard(questionContext);
  await openCodexSession(codexPage);
  check(
    "V5 Codex CLI 题文默认直显且不是可答卡",
    (await codexPage.locator('[data-testid="message-area"]').textContent()).includes("只读题文") &&
      (await codexPage.locator('[data-testid="msg-1-toggle"]').count()) === 0 &&
      (await codexPage.locator('[data-testid="question-card"]').count()) === 0
  );
  check(
    "V5 Codex CLI 到原终端提示来自生产组件",
    (await codexPage.locator('[data-testid="codex-cli-readonly-hint"]').textContent()).includes(
      "请到原终端处理"
    )
  );
  await shot(codexPage, "V5-02-codex-cli-readonly");
  await codexPage.click('[data-testid="detail-back"]');

  server.state.zcodeProfile = "pending";
  await openZcodeSession(codexPage);
  await codexPage.waitForSelector('[data-testid="zcode-pending-card"]');
  check(
    "V5 ZCode 有效原生 pending 只挂一张可操作卡",
    (await codexPage.locator('[data-testid="zcode-pending-card"]').count()) === 1
  );
  await codexPage.click('[data-testid="zcode-pending-option-0"]');
  await codexPage.click('[data-testid="zcode-pending-next"]');
  await shot(codexPage, "V5-03-zcode-native-pending");
  await codexPage.click('[data-testid="zcode-pending-submit"]');
  await until(() => zcodePostCount("answer") === 1, "ZCode 原生答案受理");
  check("V5 原生作答只提交一次 answer", zcodePostCount("answer") === 1);

  server.state.zcodeProfile = "log";
  await codexPage.reload({ waitUntil: "domcontentloaded" });
  await openZcodeSession(codexPage);
  await codexPage.waitForSelector('[data-testid="msg-0-toggle"]');
  check(
    "V5 纯工具日志不生成可答卡",
    (await codexPage.locator('[data-testid="zcode-pending-card"]').count()) === 0
  );
  await codexPage.click('[data-testid="msg-0-toggle"]');
  await shot(codexPage, "V5-04-zcode-tool-log-readonly");
  await codexPage.click('[data-testid="detail-back"]');

  const archiveReadsBefore = server.state.fileReads.length;
  await codexPage.click('[data-testid="history-open"]');
  await codexPage.waitForSelector('[data-testid="archive-card-archive-isolated-1"]');
  await codexPage.click('[data-testid="archive-card-archive-isolated-1"]');
  await codexPage.waitForSelector('[data-testid="archive-detail-content"]');
  await codexPage.locator('[data-testid="assistant-message-copy-1"] button').click();
  const archiveClipboard = await codexPage.evaluate(() => navigator.clipboard.readText());
  check(
    "V5 归档只读 Markdown 可复制且不借活会话预览",
    archiveClipboard.includes("归档正文 **只读 Markdown**") &&
      server.state.fileReads.length === archiveReadsBefore &&
      (await codexPage.locator('[data-testid="file-preview"]').count()) === 0
  );
  await shot(codexPage, "V5-05-archive-readonly");
  await questionContext.close();

  // V6：健康、控制只读、未知档、原动作待核对、活动待答、窄屏长内容。
  const controlContext = await browser.newContext({
    viewport: { width: 1100, height: 900 },
    colorScheme: "light",
  });
  server.state.zcodeProfile = "healthy";
  const healthyPage = await openBoard(controlContext);
  await openZcodeSession(healthyPage);
  await healthyPage.waitForFunction(
    () => !document.querySelector('[data-testid="zcode-send"]')?.disabled
  );
  await shot(healthyPage, "V6-01-healthy");
  server.state.zcodeProfile = "unknown-mode";
  await healthyPage.reload({ waitUntil: "domcontentloaded" });
  await openZcodeSession(healthyPage);
  await healthyPage.click('[data-testid="session-options-summary"]');
  await healthyPage.waitForSelector('[data-testid="session-options-sheet"]');
  check(
    "V6 配置待核对只在 Sheet，输入区无重复配置回执",
    (await healthyPage.locator('[data-testid="session-options-sheet"]').count()) === 1 &&
      (await healthyPage.locator('[data-testid="zcode-action-status"]').count()) === 0
  );
  await shot(healthyPage, "V6-02-options-readonly-unknown");
  await healthyPage.click('[data-testid="session-options-cancel"]');

  const sendContext = await browser.newContext({
    viewport: { width: 1100, height: 900 },
    colorScheme: "light",
  });
  server.state.zcodeProfile = "healthy";
  server.state.zcodeReceiptMode = "unknown";
  const sendA = await openBoard(sendContext);
  const sendB = await openBoard(sendContext);
  await openZcodeSession(sendA);
  await sendA.fill('[data-testid="zcode-draft"]', "双页原动作（受控未知回执）");
  await sendA.click('[data-testid="zcode-send"]');
  try {
    await until(() => zcodePostCount("send") === 1, "首次 ZCode send POST");
  } catch (error) {
    console.error("ZCode send diagnostics", {
      panel: await sendA.locator('[data-testid="zcode-control-panel"]').innerText(),
      button: await sendA.locator('[data-testid="zcode-send"]').evaluate((node) => node.outerHTML),
      requests: server.state.requests,
      actions: JSON.stringify(server.state.zcodeActions),
    });
    throw error;
  }
  await sendA.waitForSelector('[data-testid="zcode-send-pending"]');
  await openZcodeSession(sendB);
  await sendB.fill('[data-testid="zcode-draft"]', "另一页不得重复发送");
  await sendB.waitForSelector('[data-testid="zcode-send-pending"]');
  check(
    "N02 另一页在原动作未知时禁用重发且零新增写",
    (await sendB.locator('[data-testid="zcode-send"]').isDisabled()) && zcodePostCount("send") === 1
  );
  check("N02 双页首次 send POST 仅一次", zcodePostCount("send") === 1, server.state.zcodeActions);
  await shot(sendB, "V6-03-original-pending-two-page");

  await sendA.reload({ waitUntil: "domcontentloaded" });
  await openZcodeSession(sendA);
  await sendA.waitForSelector('[data-testid="zcode-send-recheck"]');
  check("N02 刷新与原动作核对不新增写", zcodePostCount("send") === 1);
  await sendA.click('[data-testid="zcode-send-recheck"]');
  check("N02 可能已写仍只读保守持有", zcodePostCount("send") === 1);
  await sendA.fill('[data-testid="zcode-draft"]', "刷新后新草稿（旧回执不得清除）");
  server.state.zcodeReceiptMode = "zero-write";
  await sendA.click('[data-testid="zcode-send-recheck"]');
  try {
    await sendA.waitForFunction(
      () => !document.querySelector('[data-testid="zcode-send-pending"]')
    );
  } catch (error) {
    console.error("ZCode zero-write diagnostics", {
      panel: await sendA.locator('[data-testid="zcode-control-panel"]').innerText(),
      actions: JSON.stringify(server.state.zcodeActions),
      receipts: JSON.stringify([...server.state.zcodeReceipts]),
      mode: server.state.zcodeReceiptMode,
    });
    throw error;
  }
  check(
    "N02 确证零写按原 ID 结算且不清刷新后新草稿",
    zcodePostCount("send") === 1 &&
      (await sendA.inputValue('[data-testid="zcode-draft"]')) === "刷新后新草稿（旧回执不得清除）"
  );
  server.state.zcodeReceiptMode = "accepted";
  await sendA.click('[data-testid="zcode-send"]');
  await until(() => zcodePostCount("send") === 2, "确证零写后的显式重发");
  const sendPosts = server.state.zcodeActions.filter((entry) => entry.action.kind === "send");
  check(
    "N02 解锁后的用户显式重发才产生第二次 POST",
    sendPosts.length === 2 && sendPosts[0].actionId !== sendPosts[1].actionId
  );
  await shot(sendA, "V6-04-zero-write-settled");

  server.state.zcodeProfile = "pending";
  const pendingPage = await openBoard(sendContext);
  await openZcodeSession(pendingPage);
  await pendingPage.waitForSelector('[data-testid="zcode-pending-card"]');
  await shot(pendingPage, "V6-05-active-pending");
  await pendingPage.setViewportSize({ width: 390, height: 844 });
  await pendingPage.waitForFunction(
    () =>
      document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") ===
        "b" && document.querySelector('[data-testid="workspace-pane-a"]')?.hidden === true
  );
  const narrowOverflow = await pendingPage.evaluate(() => ({
    viewport: window.innerWidth,
    scrollWidth: document.documentElement.scrollWidth,
    offenders: [...document.querySelectorAll("body *")]
      .map((node) => ({
        testId: node.getAttribute("data-testid"),
        tag: node.tagName,
        className: typeof node.className === "string" ? node.className : "",
        right: Math.round(node.getBoundingClientRect().right),
      }))
      .filter((entry) => entry.right > window.innerWidth + 1)
      .slice(0, 12),
  }));
  console.log("V6 narrow overflow metrics", narrowOverflow);
  check(
    "V6 窄屏长内容无横向溢出",
    await pendingPage.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1)
  );
  await shot(pendingPage, "V6-06-narrow-long-content");
  await controlContext.close();
  await sendContext.close();

  // 文件边界使用独立宽屏新会话：三栏入场的丙默认展示当前会话文件列表。
  const fileContext = await browser.newContext({
    // 前一组已保存 125% 界面；三栏最小宽为 1497.5px，1600px 才能默认展示文件列表。
    viewport: { width: 1600, height: 1000 },
    colorScheme: "light",
  });
  const filePage = await openBoard(fileContext);
  await openSession(filePage);
  await filePage.waitForSelector('[data-testid="file-panel"]', { state: "visible" });
  await filePage.click('[data-testid="file-row-2-open"]');
  await filePage.waitForSelector('[data-testid="preview-large-text"]', { timeout: 45_000 });
  check(
    "F3 恰好 20 MiB 文本可打开",
    (await filePage.textContent('[data-testid="preview-large-text-page"]')).includes("320")
  );
  check(
    "F3 大文本首段有界",
    (await filePage.textContent('[data-testid="preview-large-text-chunk"]')).length <= 65_536
  );
  await filePage.click('[data-testid="preview-large-text-next"]');
  check(
    "F3 大文本可继续阅读",
    (await filePage.textContent('[data-testid="preview-large-text-page"]')).includes("2 / 320")
  );
  await shot(filePage, "N13-06-large-text-exact-limit");
  await openFileList(filePage);
  await filePage.click('[data-testid="file-row-3-open"]');
  await filePage.waitForSelector('[data-testid="preview-error"]');
  check(
    "F3 超过 20 MiB 明确拒绝",
    (await filePage.textContent('[data-testid="preview-error"]')).includes("20 MiB")
  );
  await openFileList(filePage);
  await filePage.click('[data-testid="file-row-4-open"]');
  await filePage.waitForSelector('[data-testid="preview-unsupported"]');
  check(
    "F2 TIFF 不伪装内嵌解码",
    (await filePage.textContent('[data-testid="preview-unsupported"]')).includes("不支持内嵌预览")
  );
  await shot(filePage, "N13-07-tiff-unsupported");

  // V7/N11：同路径不同片段精确反查、折叠内链揭示、换主机不复用旧阅读缓存。
  await filePage.setViewportSize({ width: 390, height: 844 });
  await filePage.waitForFunction(
    () =>
      document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") === "b"
  );
  const secondMessage = filePage.locator('[data-testid="msg-3"]');
  const secondLink = secondMessage.locator('[data-testid="doc-link"]');
  await secondLink.click();
  await filePage.waitForSelector('[data-testid="file-preview"]');
  const secondMessageId = await secondMessage.getAttribute("data-message-id");
  check(
    "N11 第二片段预览绑定原消息",
    (await filePage.getAttribute('[data-testid="file-preview"]', "data-artifact-message-id")) ===
      secondMessageId
  );
  await filePage.click('[data-testid="preview-locate"]');
  await filePage.waitForFunction(
    () => document.querySelector('[data-testid="msg-3"] [data-jump-node="true"]') !== null
  );
  check(
    "N11 同路径不同片段只命中点击节点",
    (await filePage.locator('[data-testid="msg-2"] [data-jump-node="true"]').count()) === 0
  );
  await shot(filePage, "V7-04-artifact-reverse-fragment");
  await chooseWorkspaceLayout(filePage, "c");
  await filePage.waitForSelector('[data-testid="file-preview"]', { state: "visible" });
  await chooseWorkspaceLayout(filePage, "b");

  await filePage.evaluate(() => {
    const content = document.querySelector('[data-testid="preview-content"]');
    content.scrollTop = 180;
    content.dispatchEvent(new Event("scroll"));
  });
  const readsBeforeHostChange = server.state.fileReads.length;
  await filePage.evaluate(() => {
    window.__isolatedHostRealm = "same-realm-before-host-change";
    window.dispatchEvent(new Event("focus"));
  });
  server.state.hostId = "isolated-smoke-host-b";
  await filePage.evaluate(() => window.dispatchEvent(new Event("focus")));
  await filePage.waitForSelector('[data-testid="session-claude-isolated-smoke-session"]', {
    state: "visible",
  });
  await openSession(filePage);
  await filePage.locator('[data-testid="msg-3"] [data-testid="doc-link"]').click();
  await filePage.waitForSelector('[data-testid="file-preview"]');
  await filePage.waitForSelector('[data-testid="preview-markdown"]');
  const hostChangeReads = server.state.fileReads.slice(readsBeforeHostChange);
  check(
    "N11 换主机重新读取且不沿用旧滚动缓存",
    hostChangeReads.length > 0 &&
      (await filePage.evaluate(
        () => document.querySelector('[data-testid="preview-content"]').scrollTop
      )) === 0 &&
      hostChangeReads.every((entry) => entry.host === "isolated-smoke-host-b")
  );
  check(
    "N11 原位换主机不重建 JS realm",
    (await filePage.evaluate(() => window.__isolatedHostRealm)) === "same-realm-before-host-change"
  );
  await shot(filePage, "V7-06-host-change-preview");
  server.state.hostId = "isolated-smoke-host";
  await fileContext.close();

  const foldContext = await browser.newContext({
    viewport: { width: 1100, height: 900 },
    colorScheme: "light",
  });
  const foldPage = await openBoard(foldContext);
  await openSession(foldPage);
  const foldedMessage = foldPage.locator('[data-testid="msg-1"]');
  const foldedToggle = foldedMessage.locator('[data-testid="msg-1-toggle"]');
  await foldedToggle.click();
  await foldedMessage.locator('[data-testid="file-link"]').click();
  await foldPage.waitForSelector('[data-testid="file-preview"]', { state: "visible" });
  await foldedToggle.click();
  await foldPage.click('[data-testid="preview-locate"]');
  await foldPage.waitForFunction(
    () =>
      document.querySelector('[data-testid="msg-1-toggle"]')?.getAttribute("aria-expanded") ===
      "true"
  );
  await foldPage.waitForFunction(
    () => document.querySelector('[data-testid="msg-1"] [data-jump-node="true"]') !== null
  );
  check(
    "N11 分栏中折叠内链反查先揭示再命中",
    (await foldPage.locator('[data-testid="msg-1"] [data-jump-node="true"]').count()) === 1
  );
  await shot(foldPage, "V7-05-folded-artifact-reveal");
  await foldContext.close();

  const twoPageContext = await browser.newContext({
    viewport: { width: 1100, height: 900 },
    colorScheme: "dark",
  });
  const pageA = await openBoard(twoPageContext);
  const pageB = await openBoard(twoPageContext);
  await pageA.click('[data-testid="board-settings-menu"]');
  await pageA.click('[data-testid="theme-option-light"]');
  await pageA.click('[data-testid="day-skin-option-lmist"]');
  const beforeSaveSkin = await pageB.evaluate(() => document.documentElement.dataset.skin);
  let releaseAppearance;
  server.state.appearanceGate = new Promise((resolve) => {
    releaseAppearance = resolve;
  });
  await pageA.click('[data-testid="appearance-save"]');
  await until(() => server.state.appearanceWrites.length === 2, "双页保存到达受控服务");
  await pageA.click('[data-testid="skin-font-option-round"]');
  check(
    "S5 在途保存期间继续编辑仍保持 saving 且禁止第二笔",
    (await pageA.getAttribute('[data-testid="appearance-save-bar"]', "data-state")) === "saving" &&
      (await pageA.locator('[data-testid="appearance-save"]').isDisabled()) &&
      server.state.appearanceWrites.length === 2
  );
  releaseAppearance();
  delete server.state.appearanceGate;
  await pageA.waitForFunction(
    () =>
      document.querySelector('[data-testid="appearance-save-bar"]')?.getAttribute("data-state") ===
      "dirty"
  );
  check("S5 前笔成功只结算点击快照，后改仍未保存", server.state.appearance.font === "serif");
  check(
    "S5 A 保存后未刷新的 B 不实时换肤",
    (await pageB.evaluate(() => document.documentElement.dataset.skin)) === beforeSaveSkin
  );
  await shot(pageB, "N13-08-page-b-before-reload");
  await pageB.reload({ waitUntil: "domcontentloaded" });
  await pageB.waitForSelector('[data-testid="session-claude-isolated-smoke-session"]');
  check(
    "S5 B 刷新读取主机最后保存组合",
    (await pageB.evaluate(() => document.documentElement.dataset.skin)) === "lmist"
  );
  await pageA.click('[data-testid="day-skin-option-lpure"]');
  await pageA.reload({ waitUntil: "domcontentloaded" });
  await pageA.waitForSelector('[data-testid="session-claude-isolated-smoke-session"]');
  check(
    "S5 A 后续未保存编辑刷新丢弃",
    (await pageA.evaluate(() => document.documentElement.dataset.skin)) === "lmist"
  );
  check("S5 双页仅显式保存一次", server.state.appearanceWrites.length === 2);
  await shot(pageB, "N13-09-page-b-after-reload");
  await twoPageContext.close();

  const narrowContext = await browser.newContext({
    viewport: { width: 390, height: 844 },
    colorScheme: "light",
  });
  const narrow = await openBoard(narrowContext);
  await narrow.click('[data-testid="board-settings-menu"]');
  await narrow.waitForSelector('[data-testid="remote-settings-preview"]');
  const narrowPanes = await narrow
    .locator(".remote-settings-preview-panes > article")
    .evaluateAll((nodes) =>
      nodes.map((node) => ({
        top: node.getBoundingClientRect().top,
        left: node.getBoundingClientRect().left,
      }))
    );
  check(
    "S4 390 CSS px 按看板/对话/文件竖排",
    narrowPanes[0].top < narrowPanes[1].top && narrowPanes[1].top < narrowPanes[2].top,
    narrowPanes
  );
  check(
    "S4 窄屏无横向溢出",
    await narrow.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1)
  );
  await narrow.click('[data-testid="text-size-option-compact"]');
  await narrow.locator('[data-testid="appearance-save"]').scrollIntoViewIfNeeded();
  await narrow.click('[data-testid="appearance-save"]');
  await narrow.waitForFunction(() =>
    document
      .querySelector('[data-testid="appearance-save-status"]')
      ?.textContent?.includes("已保存")
  );
  check("S5 390 CSS px 保存可达", server.state.appearanceWrites.length === 3);
  await narrow.locator('[data-testid="remote-settings-preview"]').scrollIntoViewIfNeeded();
  await shot(narrow, "N13-10-settings-narrow-390-saved");
  await narrowContext.close();

  const narrowBoardContext = await browser.newContext({
    viewport: { width: 390, height: 844 },
    colorScheme: "light",
  });
  const narrowBoard = await openBoard(narrowBoardContext);
  const narrowIconMetrics = await narrowBoard.evaluate(() =>
    ["create-open", "history-open", "board-layout-open"].map((id) => {
      const element = document.querySelector(`[data-testid="${id}"]`);
      const rect = element.getBoundingClientRect();
      return { id, text: element.textContent, height: rect.height };
    })
  );
  check(
    "V1 窄看板三图标无常驻文字且同高",
    narrowIconMetrics.every(
      (item) => item.text === "" && item.height === narrowIconMetrics[0].height
    ),
    narrowIconMetrics
  );
  await narrowBoard.click('[data-testid="board-layout-open"]');
  await shot(narrowBoard, "V1-01-board-narrow-layout-menu");
  await narrowBoardContext.close();
} finally {
  await browser.close();
  await server.close();
}

const result = {
  startedAt,
  finishedAt: new Date().toISOString(),
  head,
  outDir: OUT_DIR,
  buildArtifact,
  browser: "系统 Google Chrome（Playwright chromium，headless）",
  entry: "生产 dist-mobile /m/，127.0.0.1 回环受控服务",
  viewports: ["1440x1000", "1600x1000", "1000x900", "1100x900", "800x900", "390x844"],
  groups: {
    V1: ["narrow board", "two-pane entry", "three-to-two reading priority"],
    V2: ["board split default/drag", "conversation-detail split keyboard"],
    V3: ["settings wide/narrow", "skin/font/radius/accent", "host save and two-page reload"],
    V4: ["standard+100%", "large+100%", "large+125% with expanded tool args"],
    V5: ["process/copy", "Codex CLI read-only", "ZCode pending/log", "archive read-only"],
    V6: [
      "healthy",
      "readonly/unknown options",
      "two-page original action",
      "zero-write retry",
      "active pending",
      "narrow long content",
    ],
    V7: ["upload/preview limits", "large text", "TIFF", "artifact fragments/reveal/host change"],
  },
  assertions,
  screenshots,
  controlledEvidence: {
    appearanceWrites: server.state.appearanceWrites.length,
    uploads: server.state.uploads,
    sends: server.state.sends.length,
    fileReads: server.state.fileReads.length,
    zcodePosts: server.state.zcodeActions.map((entry) => ({
      kind: entry.action.kind,
      actionId: entry.actionId,
      sessionId: entry.action.sessionId,
    })),
  },
  boundaries:
    "全部数据合成；未启动真实 Release/CLI；未触真实 ~/.tuvis；真实宿主、Windows junction、手机 PWA/系统 Back/软键盘未运行",
};
fs.writeFileSync(path.join(OUT_DIR, "result.json"), `${JSON.stringify(result, null, 2)}\n`);
console.log(
  JSON.stringify(
    {
      head,
      passed: assertions.length,
      screenshots: screenshots.length,
      controlledEvidence: result.controlledEvidence,
    },
    null,
    2
  )
);
