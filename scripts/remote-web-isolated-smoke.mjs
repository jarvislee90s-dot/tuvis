// 生产移动前端 + 系统 Chrome + 回环受控服务的隔离第一签证据。
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";
import { startIsolatedSmokeServer } from "./remote-web-isolated-smoke-server.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "..");
const DIST_MOBILE_DIR = path.join(REPO, "dist-mobile");
const UI_AUDIT = process.env.UI_AUDIT === "1";
// OUT_DIR 隔离纪律：任何写入（含 mkdir）之前先解析符号链接后的规范目标，拒绝仓库内路径；
// 复用目录必须为空，确保 reference/、截图、快照都只属于本次运行。
function canonicalTarget(target) {
  let existing = target;
  const suffix = [];
  while (!fs.existsSync(existing)) {
    const parent = path.dirname(existing);
    if (parent === existing) break;
    suffix.unshift(path.basename(existing));
    existing = parent;
  }
  const real = fs.realpathSync(existing);
  return suffix.length === 0 ? real : path.join(real, ...suffix);
}
function prepareOutDir() {
  // macOS 大小写不敏感：字符串前缀可被大小写别名绕过，改用 dev/ino 对象身份判定。
  const repoStat = fs.statSync(REPO);
  const sameIdentity = (stat) => stat.dev === repoStat.dev && stat.ino === repoStat.ino;
  const assertOutsideRepo = (label, target) => {
    let current = target;
    for (;;) {
      if (fs.existsSync(current) && sameIdentity(fs.statSync(current))) {
        throw new Error(`${label} 不得位于仓库目录内：${target}（命中 ${current}）`);
      }
      const parent = path.dirname(current);
      if (parent === current) break;
      current = parent;
    }
  };
  const requested = process.env.OUT_DIR ? path.resolve(process.env.OUT_DIR) : null;
  if (requested === null) {
    // 未显式给 OUT_DIR：先校验 TMPDIR 的规范目标也在仓库外，再创建临时目录。
    const tmpRoot = canonicalTarget(os.tmpdir());
    assertOutsideRepo("os.tmpdir()", tmpRoot);
    const created = fs.mkdtempSync(path.join(tmpRoot, "tuvis-remote-web-isolated-smoke-"));
    assertOutsideRepo("OUT_DIR", fs.realpathSync(created));
    return created;
  }
  assertOutsideRepo("OUT_DIR 目标", canonicalTarget(requested));
  if (fs.existsSync(requested)) {
    if (!fs.statSync(requested).isDirectory()) {
      throw new Error(`OUT_DIR 必须是目录：${requested}`);
    }
    const entries = fs.readdirSync(requested);
    if (entries.length > 0) {
      throw new Error(`OUT_DIR 必须不存在或为空目录（当前 ${entries.length} 项）：${requested}`);
    }
  } else {
    fs.mkdirSync(requested, { recursive: true });
  }
  assertOutsideRepo("OUT_DIR realpath", fs.realpathSync(requested));
  return requested;
}
const OUT_DIR = prepareOutDir();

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
// 每次运行都重建快照，避免上次残留文件进入内容 SHA。
fs.rmSync(buildSnapshotDir, { recursive: true, force: true });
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
let server = null;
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

// ===== UI_AUDIT=1：批次 A 生产截图矩阵 + 度量断言 =====
// 默认模式不进入本函数；本模式只读生产 dist-mobile 与受控合成数据，不触碰真实宿主。
async function runUiAudit(browser) {
  /** 1440×900 三栏入场基准（A3 昼夜截图必须停在这组值上，不允许漂移）。 */
  const EXPECTED_BASELINE_BOARD_WIDTH = 476;
  const EXPECTED_BASELINE_DETAIL_RATIO = 50;
  const audit = {
    startedAt: new Date().toISOString(),
    assertions: [],
    metrics: {
      header: { scales: [], languageHeight: null },
      layoutThumbnails: {},
      splitHandles: {},
      reading: { folded: null, matrix: [], dark: null },
      settings: { wide: {}, narrow: {}, english: null },
      touch: {},
      references: {},
    },
    screenshots: [],
    failed: false,
    error: null,
  };
  const auditCheck = (name, condition, details) => {
    audit.assertions.push({
      name,
      passed: Boolean(condition),
      ...(details === undefined ? {} : { details }),
    });
    if (!condition) audit.failed = true;
  };
  const auditShot = async (name, options = {}) => {
    const file = path.join(OUT_DIR, `${name}.png`);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    if (options.locator !== undefined) {
      await options.locator.screenshot({ path: file, animations: "disabled" });
    } else {
      await options.page.screenshot({
        path: file,
        fullPage: options.fullPage === true,
        animations: "disabled",
      });
    }
    audit.screenshots.push({
      name,
      path: path.relative(OUT_DIR, file),
      bytes: fs.statSync(file).size,
      sha256: crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex"),
    });
  };
  const waitUiScale = (page, scale) =>
    page.waitForFunction(
      (expected) => document.documentElement.dataset.uiScale === String(expected),
      scale
    );
  const waitFontScale = (page, fontScale) =>
    page.waitForFunction(
      (expected) =>
        document.querySelector('[data-testid="message-area"]')?.getAttribute("data-font-scale") ===
        expected,
      fontScale
    );
  const waitTheme = (page, dark) =>
    page.waitForFunction(
      (expected) => document.documentElement.classList.contains("dark") === expected,
      dark
    );
  const readHeader = (page) =>
    page.evaluate(() => {
      const root = document.querySelector('[data-testid="board-root"]');
      if (root === null) return { count: 0, compact: null, logo: null, buttons: [] };
      const rect = (element) => {
        const box = element.getBoundingClientRect();
        return {
          top: Math.round(box.top * 100) / 100,
          width: Math.round(box.width * 100) / 100,
          height: Math.round(box.height * 100) / 100,
        };
      };
      const buttons = [...root.querySelectorAll(".board-header-btn")];
      const logo = [...root.querySelectorAll("header img")].find(
        (image) => getComputedStyle(image).display !== "none"
      );
      return {
        count: buttons.length,
        compact: root.getAttribute("data-compact-header"),
        logo: logo ? rect(logo) : null,
        buttons: buttons.map((button) => ({
          testId: button.getAttribute("data-testid"),
          ...rect(button),
        })),
      };
    });
  const readLayoutThumbnails = (page) =>
    page.evaluate(() =>
      [...document.querySelectorAll('[data-testid^="board-layout-thumbnail-"]')].map((thumb) => ({
        panes: thumb.getAttribute("data-panes"),
        detail: [...thumb.querySelectorAll("[data-pane]")].map((pane) => ({
          pane: pane.getAttribute("data-pane"),
          cards: pane.querySelectorAll(".layout-thumb-card").length,
          headings: pane.querySelectorAll(".layout-thumb-heading").length,
          lines: pane.querySelectorAll(".layout-thumb-line").length,
          bubbles: [...pane.querySelectorAll(".layout-thumb-bubble")].map((bubble) => {
            const box = bubble.getBoundingClientRect();
            return {
              left: Math.round(box.left * 100) / 100,
              right: Math.round(box.right * 100) / 100,
              width: Math.round(box.width * 100) / 100,
            };
          }),
        })),
      }))
    );
  const thumbnailsMatchSchemeB = (thumbs) => {
    const expected = ["a", "b", "c", "a,b", "b,c", "a,b,c"];
    const paneMatches = (pane) => {
      if (pane.pane === "a") {
        return (
          pane.cards === 3 && pane.bubbles.length === 0 && pane.headings === 0 && pane.lines === 0
        );
      }
      if (pane.pane === "b") {
        if (
          pane.bubbles.length !== 2 ||
          pane.cards !== 0 ||
          pane.headings !== 0 ||
          pane.lines !== 0
        ) {
          return false;
        }
        const [first, second] = pane.bubbles;
        return (
          second.left > first.left + 0.5 &&
          second.width < first.width - 0.5 &&
          second.right > first.right
        );
      }
      return (
        pane.pane === "c" &&
        pane.headings === 1 &&
        pane.lines === 2 &&
        pane.cards === 0 &&
        pane.bubbles.length === 0
      );
    };
    if (thumbs.length !== expected.length) return false;
    return thumbs.every((thumb, index) => {
      if (thumb.panes !== expected[index]) return false;
      const panes = thumb.panes.split(",");
      if (thumb.detail.length !== panes.length) return false;
      return thumb.detail.every(
        (pane, paneIndex) => pane.pane === panes[paneIndex] && paneMatches(pane)
      );
    });
  };
  const readSplits = (page) =>
    page.evaluate(() => {
      const read = (selector) => {
        const element = document.querySelector(selector);
        if (element === null) return null;
        const box = element.getBoundingClientRect();
        const elementStyle = getComputedStyle(element);
        const before = getComputedStyle(element, "::before");
        const line = getComputedStyle(element, "::after");
        const layer = (style) => ({
          background: style.backgroundColor,
          backgroundImage: style.backgroundImage,
          boxShadow: style.boxShadow,
          borderTopColor: style.borderTopColor,
          borderRightColor: style.borderRightColor,
          borderBottomColor: style.borderBottomColor,
          borderLeftColor: style.borderLeftColor,
          borderTopWidth: style.borderTopWidth,
          borderRightWidth: style.borderRightWidth,
          borderBottomWidth: style.borderBottomWidth,
          borderLeftWidth: style.borderLeftWidth,
        });
        return {
          orientation: element.getAttribute("aria-orientation"),
          ariaNow: element.getAttribute("aria-valuenow"),
          ariaMin: element.getAttribute("aria-valuemin"),
          ariaMax: element.getAttribute("aria-valuemax"),
          atMin: element.getAttribute("data-at-min"),
          atMax: element.getAttribute("data-at-max"),
          width: Math.round(box.width * 100) / 100,
          height: Math.round(box.height * 100) / 100,
          lineWidth: line.width,
          lineHeight: line.height,
          lineColor: line.backgroundColor,
          layers: {
            element: layer(elementStyle),
            before: { content: before.content, ...layer(before) },
            after: layer(line),
          },
        };
      };
      const paneA = document.querySelector('[data-testid="workspace-pane-a"]');
      return {
        board: read('[data-testid="board-split-handle"]'),
        detail: read('[data-testid="split-handle"]'),
        paneABorderRight: paneA === null ? null : getComputedStyle(paneA).borderRightWidth,
        paneABorderRightColor: paneA === null ? null : getComputedStyle(paneA).borderRightColor,
      };
    });
  const readTokenColors = (page) =>
    page.evaluate(() => {
      const probe = document.createElement("span");
      probe.style.cssText = "position:fixed;left:-9999px;top:0;width:1px;height:1px";
      document.body.appendChild(probe);
      const read = (name) => {
        probe.style.background = "";
        probe.style.background = `var(${name})`;
        return getComputedStyle(probe).backgroundColor;
      };
      const colors = {
        stroke: read("--stroke"),
        mut: read("--mut"),
        accent: read("--accent"),
      };
      probe.remove();
      return colors;
    });
  // 到限判定：handle 自身/::before/::after 的 background、border、box-shadow 均不得出现
  // --accent（focus ring 属可访问性 affordance，不在绘制层断言内）。
  const TRANSPARENT_COLORS = ["rgba(0, 0, 0, 0)", "transparent"];
  const isTransparentColor = (color) => TRANSPARENT_COLORS.includes(color);
  const parseAriaNumber = (raw) => {
    if (raw === null || raw.trim() === "") return null;
    const value = Number(raw);
    return Number.isFinite(value) ? value : null;
  };
  const ariaRangeValid = (handle) => {
    if (handle === null) return false;
    const now = parseAriaNumber(handle.ariaNow);
    const min = parseAriaNumber(handle.ariaMin);
    const max = parseAriaNumber(handle.ariaMax);
    return now !== null && min !== null && max !== null && min < max;
  };
  const handleAtEndpoint = (handle, endpoint) => {
    if (!ariaRangeValid(handle)) return false;
    const now = parseAriaNumber(handle.ariaNow);
    const min = parseAriaNumber(handle.ariaMin);
    const max = parseAriaNumber(handle.ariaMax);
    return endpoint === "max" ? now === max : now === min;
  };
  // 绘制层允许列表（防「非精确 accent 的蓝色/渐变横杠」误报）：
  // 自身底色必须透明；伪元素底色与线色只允许 --stroke / --mut / transparent；
  // 三层 background-image 必须 none、box-shadow 必须 none；有宽度的边框色只允许中性色。
  const handleLayersAllowed = (handle, tokens) => {
    if (handle === null) return false;
    const neutral = (color) =>
      isTransparentColor(color) || color === tokens.stroke || color === tokens.mut;
    const noPaint = (layer) => layer.backgroundImage === "none" && layer.boxShadow === "none";
    const bordersNeutral = (layer) =>
      ["Top", "Right", "Bottom", "Left"].every(
        (side) =>
          Number.parseFloat(layer[`border${side}Width`]) === 0 ||
          neutral(layer[`border${side}Color`])
      );
    const { element, before, after } = handle.layers;
    return (
      isTransparentColor(element.background) &&
      neutral(before.background) &&
      neutral(after.background) &&
      [element, before, after].every(noPaint) &&
      [element, before, after].every(bordersNeutral) &&
      neutral(handle.lineColor)
    );
  };
  const readReading = (page) =>
    page.evaluate(() => {
      const fontSize = (selector) => {
        const element = document.querySelector(selector);
        return element === null ? null : Number.parseFloat(getComputedStyle(element).fontSize);
      };
      const background = (selector) => {
        const element = document.querySelector(selector);
        return element === null ? null : getComputedStyle(element).backgroundColor;
      };
      const send = document.querySelector('[data-testid="composer-send"]');
      const area = document.querySelector('[data-testid="message-area"]');
      return {
        readBody: fontSize('[data-testid="msg-2"] .md-body'),
        userBubble: fontSize('[data-testid="msg-0"] > div'),
        thinking: fontSize('[data-testid="msg-1"] .fold-body-minimal'),
        toolArgs: fontSize('[data-testid="tool-args-4"] pre'),
        meta: fontSize('[data-testid="tool-args-4"] p'),
        inlineCode: fontSize('[data-testid="msg-2"] .md-body code:not(pre code)'),
        inlineCodeBg: background('[data-testid="msg-2"] .md-body code:not(pre code)'),
        userBubbleBg: background('[data-testid="msg-0"] > div'),
        rootFontPx: Number.parseFloat(getComputedStyle(document.documentElement).fontSize),
        uiScale: document.documentElement.dataset.uiScale,
        fontScale: area?.getAttribute("data-font-scale"),
        sendHeight:
          send === null ? null : Math.round(send.getBoundingClientRect().height * 100) / 100,
        sendWidth:
          send === null ? null : Math.round(send.getBoundingClientRect().width * 100) / 100,
      };
    });
  const readSwitches = () => {
    const read = (id) => {
      const element = document.querySelector(`[data-testid="${id}"]`);
      if (element === null) return null;
      const box = element.getBoundingClientRect();
      const track = element.querySelector(".ui-switch-track");
      const knob = element.querySelector(".ui-switch-knob");
      const trackStyle = track === null ? null : getComputedStyle(track);
      const knobStyle = knob === null ? null : getComputedStyle(knob);
      const inset = 2;
      const cornerPoints = {
        topLeft: [box.left + inset, box.top + inset],
        topRight: [box.right - inset, box.top + inset],
        bottomLeft: [box.left + inset, box.bottom - inset],
        bottomRight: [box.right - inset, box.bottom - inset],
      };
      const cornerHits = Object.fromEntries(
        Object.entries(cornerPoints).map(([key, [x, y]]) => {
          const node = document.elementFromPoint(x, y);
          return [key, node !== null && (node === element || element.contains(node))];
        })
      );
      return {
        role: element.getAttribute("role"),
        ariaChecked: element.getAttribute("aria-checked"),
        ariaPressed: element.hasAttribute("aria-pressed"),
        width: Math.round(box.width * 100) / 100,
        height: Math.round(box.height * 100) / 100,
        cornerHits,
        trackBackground: trackStyle?.backgroundColor,
        trackBorder: trackStyle?.borderColor,
        knobLeft: knob === null ? null : Math.round(knob.getBoundingClientRect().left * 100) / 100,
        knobBackground: knobStyle?.backgroundColor,
      };
    };
    return { sound: read("sound-pref-toggle"), attachment: read("attachment-pref-toggle") };
  };
  const readCards = (page) =>
    page.evaluate(() => {
      const read = (tool) => {
        const element = document.querySelector(`[data-testid="preview-card-${tool}"]`);
        if (element === null) return null;
        const style = getComputedStyle(element);
        return {
          tool: element.getAttribute("data-tool"),
          borderInlineStartWidth: style.borderInlineStartWidth,
          borderInlineStartColor: style.borderInlineStartColor,
          borderTopWidth: style.borderTopWidth,
          backgroundColor: style.backgroundColor,
        };
      };
      return { claude: read("claude"), zcode: read("zcode") };
    });
  const readFileArea = (page) =>
    page.evaluate(() => {
      const file = document.querySelector(".remote-preview-file");
      const pageRoot = document.querySelector('[data-testid="remote-settings-page"]');
      const content = document.querySelector('[data-testid="preview-file-content"]');
      const probe = document.createElement("span");
      probe.style.cssText = "position:fixed;left:-9999px;top:0;width:1px;height:1px";
      document.body.appendChild(probe);
      probe.style.background = "var(--pg)";
      const pageToken = getComputedStyle(probe).backgroundColor;
      probe.remove();
      return {
        fileBackground: file === null ? null : getComputedStyle(file).backgroundColor,
        pageBackground: pageRoot === null ? null : getComputedStyle(pageRoot).backgroundColor,
        pageToken,
        contentHasMdBody: content === null ? false : content.classList.contains("md-body"),
        contentClasses: content === null ? null : content.className,
      };
    });
  const readMarkdown = (page) =>
    page.evaluate(() => {
      const root = document.querySelector('[data-testid="preview-file-content"]');
      if (root === null) return null;
      const count = (selector) => root.querySelectorAll(selector).length;
      const style = (selector) => {
        const element = root.querySelector(selector);
        return element === null ? null : getComputedStyle(element);
      };
      const h1 = style("h1");
      const h2 = style("h2");
      const h3 = style("h3");
      const ul = style("ul");
      const ol = style("ol");
      const code = style("code:not(pre code)");
      return {
        counts: {
          h1: count("h1"),
          h2: count("h2"),
          h3: count("h3"),
          ul: count("ul"),
          ol: count("ol"),
          inlineCode: count("code:not(pre code)"),
        },
        listStyles: { ul: ul?.listStyleType ?? null, ol: ol?.listStyleType ?? null },
        inlineCodeBackground: code?.backgroundColor ?? null,
        headingPx: {
          h1: h1 === null ? null : Number.parseFloat(h1.fontSize),
          h2: h2 === null ? null : Number.parseFloat(h2.fontSize),
          h3: h3 === null ? null : Number.parseFloat(h3.fontSize),
        },
        text: root.textContent?.slice(0, 240) ?? "",
      };
    });
  const readPreviewPanes = (page) =>
    page.evaluate(() =>
      [...document.querySelectorAll(".remote-settings-preview-panes > article")].map((node) => {
        const box = node.getBoundingClientRect();
        return {
          top: Math.round(box.top * 100) / 100,
          left: Math.round(box.left * 100) / 100,
        };
      })
    );
  const readNarrowOverflow = (page) =>
    page.evaluate(() => {
      const settings = document.querySelector('[data-testid="remote-settings-page"]');
      const preview = document.querySelector('[data-testid="remote-settings-preview"]');
      const content = document.querySelector('[data-testid="preview-file-content"]');
      const settingsBox = settings.getBoundingClientRect();
      const previewBox = preview.getBoundingClientRect();
      const contentBox = content.getBoundingClientRect();
      return {
        scrollWidth: settings.scrollWidth,
        clientWidth: settings.clientWidth,
        settingsRight: Math.round(settingsBox.right * 100) / 100,
        previewRight: Math.round(previewBox.right * 100) / 100,
        contentRight: Math.round(contentBox.right * 100) / 100,
      };
    });
  const readSaveBarViewport = (page) =>
    page.evaluate(() => {
      const bar = document.querySelector('[data-testid="appearance-save-bar"]');
      const settings = document.querySelector('[data-testid="remote-settings-page"]');
      const box = bar.getBoundingClientRect();
      return {
        position: getComputedStyle(bar).position,
        top: Math.round(box.top * 100) / 100,
        bottom: Math.round(box.bottom * 100) / 100,
        viewportHeight: window.innerHeight,
        visible: box.top >= 0 && box.bottom <= window.innerHeight + 1,
        scrollTop: Math.round(settings.scrollTop * 100) / 100,
        scrollHeight: settings.scrollHeight,
        clientHeight: settings.clientHeight,
      };
    });
  const settingsFullPageShot = async (page, name) => {
    await page.evaluate(() => {
      const settings = document.querySelector('[data-testid="remote-settings-page"]');
      const shell = document.querySelector('[data-testid="workspace-shell"]');
      if (settings === null) return;
      settings.dataset.auditStyle = settings.getAttribute("style") ?? "";
      if (shell !== null) {
        shell.dataset.auditDisplay = shell.style.display;
        shell.style.display = "none";
      }
      settings.style.position = "static";
      settings.style.height = "auto";
      settings.style.overflow = "visible";
      // 保存条是 sticky；整页截图时改回文档流，避免它在拼接图中悬在正文中间。
      const saveBar = settings.querySelector('[data-testid="appearance-save-bar"]');
      if (saveBar !== null) {
        saveBar.dataset.auditStyle = saveBar.getAttribute("style") ?? "";
        saveBar.style.position = "static";
      }
      window.scrollTo(0, 0);
    });
    try {
      await auditShot(name, { page, fullPage: true });
    } finally {
      await page.evaluate(() => {
        const settings = document.querySelector('[data-testid="remote-settings-page"]');
        const shell = document.querySelector('[data-testid="workspace-shell"]');
        if (settings !== null) {
          const original = settings.dataset.auditStyle ?? "";
          if (original === "") settings.removeAttribute("style");
          else settings.setAttribute("style", original);
          delete settings.dataset.auditStyle;
          const saveBar = settings.querySelector('[data-testid="appearance-save-bar"]');
          if (saveBar !== null) {
            const saveBarOriginal = saveBar.dataset.auditStyle ?? "";
            if (saveBarOriginal === "") saveBar.removeAttribute("style");
            else saveBar.setAttribute("style", saveBarOriginal);
            delete saveBar.dataset.auditStyle;
          }
        }
        if (shell !== null) {
          shell.style.display = shell.dataset.auditDisplay ?? "";
          delete shell.dataset.auditDisplay;
        }
        window.scrollTo(0, 0);
      });
    }
  };
  const openBoardSettings = async (page) => {
    await page.click('[data-testid="board-settings-menu"]');
    await page.waitForSelector('[data-testid="remote-settings-page"]');
  };
  const scrollSettings = (page, position) =>
    page.evaluate((target) => {
      const settings = document.querySelector('[data-testid="remote-settings-page"]');
      if (settings === null) return;
      settings.scrollTop = target === "bottom" ? settings.scrollHeight : 0;
    }, position);

  try {
    // ---------- 1. 宽屏看板：A2 顶栏 7 按钮 × 四档界面倍率 + A1 布局菜单 ----------
    const wideContext = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      colorScheme: "light",
      deviceScaleFactor: 1,
      reducedMotion: "reduce",
    });
    const widePage = await openBoard(wideContext);
    let currentUiScale = 100;
    for (const scale of [90, 110, 125, 100]) {
      if (scale !== currentUiScale) {
        await openBoardSettings(widePage);
        await widePage.click(`[data-testid="ui-scale-option-${scale}"]`);
        await closeSettings(widePage);
        await waitUiScale(widePage, scale);
        currentUiScale = scale;
      }
      const header = await readHeader(widePage);
      audit.metrics.header.scales.push({ scale, ...header });
      auditCheck(
        `A2 界面 ${scale}%：顶栏 7 按钮与徽标同高`,
        header.count === 7 &&
          header.logo !== null &&
          header.buttons.every((button) => Math.abs(button.height - header.logo.height) <= 1),
        header
      );
      auditCheck(
        `A2 界面 ${scale}%：7 按钮单行水平中线对齐`,
        new Set(header.buttons.map((button) => Math.round(button.top))).size === 1,
        header.buttons
      );
    }
    const headerBeforeLanguage = await readHeader(widePage);
    const iconButton = headerBeforeLanguage.buttons.find(
      (button) => button.testId === "create-open"
    );
    const languageBefore = headerBeforeLanguage.buttons.find(
      (button) => button.testId === "language-toggle"
    );
    await widePage.click('[data-testid="language-toggle"]');
    await widePage.waitForFunction(() => document.documentElement.lang === "en");
    const languageAfter = (await readHeader(widePage)).buttons.find(
      (button) => button.testId === "language-toggle"
    );
    audit.metrics.header.languageHeight = { zh: languageBefore, en: languageAfter };
    auditCheck(
      "A2 语言按钮按文字横向加宽且中英切换不加高",
      languageBefore !== undefined &&
        languageAfter !== undefined &&
        iconButton !== undefined &&
        languageBefore.width > iconButton.width + 4 &&
        languageBefore.height === languageAfter.height &&
        languageBefore.top === languageAfter.top,
      { zh: languageBefore, en: languageAfter, iconButton }
    );
    await widePage.click('[data-testid="language-toggle"]');
    await widePage.waitForFunction(() => document.documentElement.lang === "zh");
    await widePage.evaluate(() => window.scrollTo(0, 0));
    await auditShot("board-wide-light", { page: widePage });
    await widePage.click('[data-testid="board-layout-open"]');
    await widePage.waitForSelector('[data-testid="board-layout-menu"]');
    const lightThumbnails = await readLayoutThumbnails(widePage);
    audit.metrics.layoutThumbnails.light = lightThumbnails;
    auditCheck(
      "A1 白天布局菜单：6 组合顺序 + 甲3条/乙2气泡/丙1标题2正文",
      thumbnailsMatchSchemeB(lightThumbnails),
      lightThumbnails
    );
    await auditShot("layout-menu-light", { page: widePage });
    await widePage.keyboard.press("Escape");
    await widePage.waitForSelector('[data-testid="board-layout-menu"]', { state: "detached" });

    await widePage.click('[data-testid="theme-toggle"]');
    await waitTheme(widePage, true);
    await auditShot("board-wide-dark", { page: widePage });
    await widePage.click('[data-testid="board-layout-open"]');
    await widePage.waitForSelector('[data-testid="board-layout-menu"]');
    const darkThumbnails = await readLayoutThumbnails(widePage);
    audit.metrics.layoutThumbnails.dark = darkThumbnails;
    auditCheck(
      "A1 夜间布局菜单缩略图结构一致",
      thumbnailsMatchSchemeB(darkThumbnails),
      darkThumbnails
    );
    await auditShot("layout-menu-dark", { page: widePage });
    await widePage.keyboard.press("Escape");
    await widePage.waitForSelector('[data-testid="board-layout-menu"]', { state: "detached" });
    await widePage.click('[data-testid="theme-toggle"]');
    await waitTheme(widePage, false);

    // ---------- 2. 三栏宽屏 + A3 分隔线 ----------
    await openSession(widePage);
    await widePage.waitForFunction(
      () =>
        document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") ===
        "abc"
    );
    // 三栏入场即基准：板宽 476 / ratio 50。昼夜两张图都在这组基准上拍摄。
    const screenshotBaselineBefore = await readSplits(widePage);
    audit.metrics.splitHandles.screenshotBaselineBefore = screenshotBaselineBefore;
    audit.metrics.splitHandles.expectedBaseline = {
      board: EXPECTED_BASELINE_BOARD_WIDTH,
      detail: EXPECTED_BASELINE_DETAIL_RATIO,
    };
    await auditShot("three-pane-light", { page: widePage });
    await widePage.click('[data-testid="settings-open"]');
    await widePage.waitForSelector('[data-testid="remote-settings-page"]');
    await widePage.click('[data-testid="theme-option-dark"]');
    await waitTheme(widePage, true);
    await closeSettings(widePage);
    const screenshotBaselineBeforeNight = await readSplits(widePage);
    audit.metrics.splitHandles.screenshotBaselineBeforeNight = screenshotBaselineBeforeNight;
    await auditShot("three-pane-dark", { page: widePage });
    await widePage.click('[data-testid="settings-open"]');
    await widePage.waitForSelector('[data-testid="remote-settings-page"]');
    await widePage.click('[data-testid="theme-option-light"]');
    await waitTheme(widePage, false);
    await closeSettings(widePage);
    const screenshotBaselineAfter = await readSplits(widePage);
    audit.metrics.splitHandles.screenshotBaselineAfter = screenshotBaselineAfter;
    auditCheck(
      "A3 昼/夜截图前两条 handle 均在既定基准 476/50（非极限）",
      screenshotBaselineBefore.board !== null &&
        screenshotBaselineBefore.detail !== null &&
        screenshotBaselineBeforeNight.board !== null &&
        screenshotBaselineBeforeNight.detail !== null &&
        screenshotBaselineAfter.board !== null &&
        screenshotBaselineAfter.detail !== null &&
        ariaRangeValid(screenshotBaselineBefore.board) &&
        ariaRangeValid(screenshotBaselineBeforeNight.board) &&
        Number(screenshotBaselineBefore.board.ariaNow) === EXPECTED_BASELINE_BOARD_WIDTH &&
        Number(screenshotBaselineBefore.detail.ariaNow) === EXPECTED_BASELINE_DETAIL_RATIO &&
        Number(screenshotBaselineBeforeNight.board.ariaNow) === EXPECTED_BASELINE_BOARD_WIDTH &&
        Number(screenshotBaselineBeforeNight.detail.ariaNow) === EXPECTED_BASELINE_DETAIL_RATIO &&
        screenshotBaselineBefore.board.ariaNow !== screenshotBaselineBefore.board.ariaMin &&
        screenshotBaselineBefore.board.ariaNow !== screenshotBaselineBefore.board.ariaMax &&
        screenshotBaselineBeforeNight.board.ariaNow !==
          screenshotBaselineBeforeNight.board.ariaMin &&
        screenshotBaselineBeforeNight.board.ariaNow !==
          screenshotBaselineBeforeNight.board.ariaMax &&
        screenshotBaselineBefore.board.ariaNow === screenshotBaselineBeforeNight.board.ariaNow &&
        screenshotBaselineBefore.detail.ariaNow === screenshotBaselineBeforeNight.detail.ariaNow &&
        screenshotBaselineBefore.board.ariaNow === screenshotBaselineAfter.board.ariaNow &&
        screenshotBaselineBefore.detail.ariaNow === screenshotBaselineAfter.detail.ariaNow &&
        screenshotBaselineBefore.board.atMin === "false" &&
        screenshotBaselineBefore.board.atMax === "false",
      {
        beforeLight: {
          board: screenshotBaselineBefore.board?.ariaNow,
          detail: screenshotBaselineBefore.detail?.ariaNow,
        },
        beforeNight: {
          board: screenshotBaselineBeforeNight.board?.ariaNow,
          detail: screenshotBaselineBeforeNight.detail?.ariaNow,
        },
        after: {
          board: screenshotBaselineAfter.board?.ariaNow,
          detail: screenshotBaselineAfter.detail?.ariaNow,
        },
      }
    );

    const tokenColors = await readTokenColors(widePage);
    audit.metrics.splitHandles.tokens = tokenColors;
    // 主题切换会触发 ::after 的背景过渡（0.15s）；等两条线都落到常态 --stroke。
    await widePage.waitForFunction((stroke) => {
      const board = document.querySelector('[data-testid="board-split-handle"]');
      const detail = document.querySelector('[data-testid="split-handle"]');
      if (board === null || detail === null) return false;
      return (
        getComputedStyle(board, "::after").backgroundColor === stroke &&
        getComputedStyle(detail, "::after").backgroundColor === stroke
      );
    }, tokenColors.stroke);
    const splitBase = await readSplits(widePage);
    audit.metrics.splitHandles.base = splitBase;
    auditCheck(
      "A3 常态两条分隔线同为 --stroke 细线且非 accent",
      tokenColors.stroke !== tokenColors.accent &&
        splitBase.board !== null &&
        splitBase.detail !== null &&
        splitBase.board.width === splitBase.detail.width &&
        splitBase.board.lineWidth === "1px" &&
        splitBase.detail.lineWidth === "1px" &&
        splitBase.board.lineColor === tokenColors.stroke &&
        splitBase.detail.lineColor === tokenColors.stroke &&
        splitBase.board.lineColor !== tokenColors.accent,
      { tokens: tokenColors, splits: splitBase }
    );
    auditCheck(
      "A3 甲栏无冗余右边框",
      splitBase.paneABorderRight === "0px",
      splitBase.paneABorderRightColor
    );
    auditCheck(
      "A3 常态绘制层允许列表（透明底/无背景图/无阴影/中性边）",
      handleLayersAllowed(splitBase.board, tokenColors) &&
        handleLayersAllowed(splitBase.detail, tokenColors),
      { tokens: tokenColors, splits: splitBase }
    );
    auditCheck(
      "A3 两条 handle aria 三元组有效（非 null 且 min<max）",
      ariaRangeValid(splitBase.board) && ariaRangeValid(splitBase.detail),
      {
        board: {
          now: splitBase.board?.ariaNow,
          min: splitBase.board?.ariaMin,
          max: splitBase.board?.ariaMax,
        },
        detail: {
          now: splitBase.detail?.ariaNow,
          min: splitBase.detail?.ariaMin,
          max: splitBase.detail?.ariaMax,
        },
      }
    );
    const boardHandle = widePage.locator('[data-testid="board-split-handle"]');
    const detailHandle = widePage.locator('[data-testid="split-handle"]');
    await boardHandle.hover();
    await widePage.waitForFunction((mut) => {
      const element = document.querySelector('[data-testid="board-split-handle"]');
      if (element === null) return false;
      const line = getComputedStyle(element, "::after");
      return line.width === "2px" && line.backgroundColor === mut;
    }, tokenColors.mut);
    const hoverBoard = await readSplits(widePage);
    await detailHandle.hover();
    await widePage.waitForFunction((mut) => {
      const element = document.querySelector('[data-testid="split-handle"]');
      if (element === null) return false;
      const line = getComputedStyle(element, "::after");
      return line.width === "2px" && line.backgroundColor === mut;
    }, tokenColors.mut);
    const hoverDetail = await readSplits(widePage);
    audit.metrics.splitHandles.hover = { board: hoverBoard.board, detail: hoverDetail.detail };
    auditCheck(
      "A3 悬停两条分隔线同为 --mut 强调且非 accent",
      hoverBoard.board !== null &&
        hoverDetail.detail !== null &&
        hoverBoard.board.lineWidth === "2px" &&
        hoverDetail.detail.lineWidth === "2px" &&
        hoverBoard.board.lineColor === tokenColors.mut &&
        hoverDetail.detail.lineColor === tokenColors.mut &&
        hoverBoard.board.lineColor !== tokenColors.accent,
      { tokens: tokenColors, hover: audit.metrics.splitHandles.hover }
    );
    auditCheck(
      "A3 hover 绘制层允许列表（透明底/无背景图/无阴影/中性边）",
      handleLayersAllowed(hoverBoard.board, tokenColors) &&
        handleLayersAllowed(hoverDetail.detail, tokenColors),
      { tokens: tokenColors, hover: audit.metrics.splitHandles.hover }
    );
    await boardHandle.focus();
    await widePage.keyboard.press("ArrowRight");
    await widePage.waitForFunction((mut) => {
      const element = document.querySelector('[data-testid="board-split-handle"]');
      if (element === null) return false;
      const line = getComputedStyle(element, "::after");
      return line.width === "2px" && line.backgroundColor === mut;
    }, tokenColors.mut);
    const focusState = await readSplits(widePage);
    audit.metrics.splitHandles.focus = focusState.board;
    auditCheck(
      "A3 键盘聚焦同样为 --mut 强调且非 accent",
      focusState.board !== null &&
        focusState.board.lineWidth === "2px" &&
        focusState.board.lineColor === tokenColors.mut &&
        focusState.board.lineColor !== tokenColors.accent,
      { tokens: tokenColors, focus: focusState.board }
    );
    auditCheck(
      "A3 focus 绘制层允许列表（透明底/无背景图/无阴影/中性边）",
      handleLayersAllowed(focusState.board, tokenColors),
      { tokens: tokenColors, focus: focusState.board }
    );

    // 板栏 handle：End / Home 必须把 aria-valuenow 推到各自的 aria-valuemax/min。
    await widePage.keyboard.press("End");
    await widePage.waitForFunction(() => {
      const element = document.querySelector('[data-testid="board-split-handle"]');
      if (element === null) return false;
      const now = element.getAttribute("aria-valuenow");
      const min = element.getAttribute("aria-valuemin");
      const max = element.getAttribute("aria-valuemax");
      if ([now, min, max].some((raw) => raw === null || raw.trim() === "")) return false;
      const values = [Number(now), Number(min), Number(max)];
      return values.every(Number.isFinite) && values[1] < values[2] && values[0] === values[2];
    });
    const boardMaxState = await readSplits(widePage);
    audit.metrics.splitHandles.boardAtMax = boardMaxState;
    auditCheck(
      "A3 板栏 handle 实际到 aria-valuemax，两 handle 绘制层无 accent",
      boardMaxState.board !== null &&
        boardMaxState.detail !== null &&
        handleAtEndpoint(boardMaxState.board, "max") &&
        boardMaxState.board.atMax === "true" &&
        handleLayersAllowed(boardMaxState.board, tokenColors) &&
        handleLayersAllowed(boardMaxState.detail, tokenColors),
      { tokens: tokenColors, atMax: boardMaxState }
    );
    await widePage.keyboard.press("Home");
    await widePage.waitForFunction(() => {
      const element = document.querySelector('[data-testid="board-split-handle"]');
      if (element === null) return false;
      const now = element.getAttribute("aria-valuenow");
      const min = element.getAttribute("aria-valuemin");
      const max = element.getAttribute("aria-valuemax");
      if ([now, min, max].some((raw) => raw === null || raw.trim() === "")) return false;
      const values = [Number(now), Number(min), Number(max)];
      return values.every(Number.isFinite) && values[1] < values[2] && values[0] === values[1];
    });
    const boardMinState = await readSplits(widePage);
    audit.metrics.splitHandles.boardAtMin = boardMinState;
    auditCheck(
      "A3 板栏 handle 实际到 aria-valuemin，两 handle 绘制层无 accent",
      boardMinState.board !== null &&
        boardMinState.detail !== null &&
        handleAtEndpoint(boardMinState.board, "min") &&
        boardMinState.board.atMin === "true" &&
        handleLayersAllowed(boardMinState.board, tokenColors) &&
        handleLayersAllowed(boardMinState.detail, tokenColors),
      { tokens: tokenColors, atMin: boardMinState }
    );

    // 乙丙 ratio handle：工作区按两侧最低可用宽限幅，1440 宽时无法到 15/85；
    // 临时放宽视口让容器足够大，再用方向键各走足 60 步（2%/步）抵达真实上下限。
    await widePage.setViewportSize({ width: 3600, height: 1200 });
    await widePage.waitForFunction(
      () =>
        document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") ===
        "abc"
    );
    await widePage.mouse.move(1800, 40);
    await detailHandle.focus();
    for (let step = 0; step < 60; step += 1) await widePage.keyboard.press("ArrowRight");
    await widePage.waitForFunction(() => {
      const element = document.querySelector('[data-testid="split-handle"]');
      if (element === null) return false;
      const now = element.getAttribute("aria-valuenow");
      const min = element.getAttribute("aria-valuemin");
      const max = element.getAttribute("aria-valuemax");
      if ([now, min, max].some((raw) => raw === null || raw.trim() === "")) return false;
      const values = [Number(now), Number(min), Number(max)];
      return values.every(Number.isFinite) && values[1] < values[2] && values[0] === values[2];
    });
    await widePage.waitForFunction(
      ({ boardStroke, detailMut }) => {
        const board = document.querySelector('[data-testid="board-split-handle"]');
        const detail = document.querySelector('[data-testid="split-handle"]');
        if (board === null || detail === null) return false;
        const boardLine = getComputedStyle(board, "::after");
        const detailLine = getComputedStyle(detail, "::after");
        return (
          boardLine.width === "1px" &&
          boardLine.backgroundColor === boardStroke &&
          detailLine.width === "2px" &&
          detailLine.backgroundColor === detailMut
        );
      },
      { boardStroke: tokenColors.stroke, detailMut: tokenColors.mut }
    );
    const detailMaxState = await readSplits(widePage);
    audit.metrics.splitHandles.detailAtMax = detailMaxState;
    auditCheck(
      "A3 乙丙 handle 实际到 aria-valuemax，两 handle 绘制层无 accent",
      detailMaxState.board !== null &&
        detailMaxState.detail !== null &&
        handleAtEndpoint(detailMaxState.detail, "max") &&
        handleLayersAllowed(detailMaxState.board, tokenColors) &&
        handleLayersAllowed(detailMaxState.detail, tokenColors),
      { tokens: tokenColors, atMax: detailMaxState }
    );
    for (let step = 0; step < 60; step += 1) await widePage.keyboard.press("ArrowLeft");
    await widePage.waitForFunction(() => {
      const element = document.querySelector('[data-testid="split-handle"]');
      if (element === null) return false;
      const now = element.getAttribute("aria-valuenow");
      const min = element.getAttribute("aria-valuemin");
      const max = element.getAttribute("aria-valuemax");
      if ([now, min, max].some((raw) => raw === null || raw.trim() === "")) return false;
      const values = [Number(now), Number(min), Number(max)];
      return values.every(Number.isFinite) && values[1] < values[2] && values[0] === values[1];
    });
    await widePage.waitForFunction(
      ({ boardStroke, detailMut }) => {
        const board = document.querySelector('[data-testid="board-split-handle"]');
        const detail = document.querySelector('[data-testid="split-handle"]');
        if (board === null || detail === null) return false;
        const boardLine = getComputedStyle(board, "::after");
        const detailLine = getComputedStyle(detail, "::after");
        return (
          boardLine.width === "1px" &&
          boardLine.backgroundColor === boardStroke &&
          detailLine.width === "2px" &&
          detailLine.backgroundColor === detailMut
        );
      },
      { boardStroke: tokenColors.stroke, detailMut: tokenColors.mut }
    );
    const detailMinState = await readSplits(widePage);
    audit.metrics.splitHandles.detailAtMin = detailMinState;
    auditCheck(
      "A3 乙丙 handle 实际到 aria-valuemin，两 handle 绘制层无 accent",
      detailMinState.board !== null &&
        detailMinState.detail !== null &&
        handleAtEndpoint(detailMinState.detail, "min") &&
        handleLayersAllowed(detailMinState.board, tokenColors) &&
        handleLayersAllowed(detailMinState.detail, tokenColors),
      { tokens: tokenColors, atMin: detailMinState }
    );
    await wideContext.close();

    // ---------- 3. 对话区 A4：折叠/展开 + 内容字号 × 界面大小矩阵 ----------
    const readContext = await browser.newContext({
      viewport: { width: 1440, height: 1100 },
      colorScheme: "light",
      reducedMotion: "reduce",
    });
    const readPage = await openBoard(readContext);
    await openSession(readPage);
    await readPage.waitForFunction(
      () =>
        document.querySelector('[data-testid="workspace-grid"]')?.getAttribute("data-layout") ===
        "abc"
    );
    const foldedState = await readPage.evaluate(() => ({
      thinking: document
        .querySelector('[data-testid="msg-1-toggle"]')
        ?.getAttribute("aria-expanded"),
      tool: document.querySelector('[data-testid="msg-4-toggle"]')?.getAttribute("aria-expanded"),
    }));
    audit.metrics.reading.folded = foldedState;
    auditCheck(
      "A4 折叠态 thinking 与 tool-call 默认收起",
      foldedState.thinking === "false" && foldedState.tool === "false",
      foldedState
    );

    const textSizes = [
      { key: "small", r: 0.5, fontScale: "0.5" },
      { key: "standard", r: 1, fontScale: "1" },
      { key: "large", r: 1.25, fontScale: "1.25" },
    ];
    for (const textSize of textSizes) {
      for (const uiScale of [100, 125]) {
        await readPage.click('[data-testid="settings-open"]');
        await readPage.waitForSelector('[data-testid="remote-settings-page"]');
        await readPage.click(`[data-testid="text-size-option-${textSize.key}"]`);
        await readPage.click(`[data-testid="ui-scale-option-${uiScale}"]`);
        await closeSettings(readPage);
        await waitUiScale(readPage, uiScale);
        await waitFontScale(readPage, textSize.fontScale);
        // 每个组合都先回到双折叠行收起态，再拍折叠态、再展开测量。
        for (const seq of [1, 4]) {
          const toggle = readPage.locator(`[data-testid="msg-${seq}-toggle"]`);
          if ((await toggle.getAttribute("aria-expanded")) !== "false") await toggle.click();
        }
        await readPage.waitForFunction(
          () =>
            document
              .querySelector('[data-testid="msg-1-toggle"]')
              ?.getAttribute("aria-expanded") === "false" &&
            document
              .querySelector('[data-testid="msg-4-toggle"]')
              ?.getAttribute("aria-expanded") === "false"
        );
        await readPage.evaluate(() => {
          const area = document.querySelector('[data-testid="message-area"]');
          if (area !== null) area.scrollTop = 0;
        });
        await auditShot(`reading-folded-r${Math.round(textSize.r * 100)}-ui${uiScale}`, {
          locator: readPage.locator('[data-testid="pane-conversation"]'),
        });
        for (const seq of [1, 4]) {
          const toggle = readPage.locator(`[data-testid="msg-${seq}-toggle"]`);
          if ((await toggle.getAttribute("aria-expanded")) !== "true") await toggle.click();
        }
        await readPage.waitForSelector('[data-testid="tool-args-4"]', { state: "visible" });
        await readPage.waitForFunction(
          () => document.querySelector('[data-testid="msg-1"] .fold-body-minimal') !== null
        );
        await readPage.evaluate(() => {
          const area = document.querySelector('[data-testid="message-area"]');
          if (area !== null) area.scrollTop = 0;
        });
        const reading = await readReading(readPage);
        const measurement = {
          ...reading,
          textSize: textSize.key,
          r: textSize.r,
          uiScale,
        };
        audit.metrics.reading.matrix.push(measurement);
        auditCheck(
          `A4 正文/用户气泡 ${textSize.key}@UI${uiScale} = 14px×R`,
          reading.readBody !== null &&
            reading.userBubble !== null &&
            Math.abs(reading.readBody - 14 * textSize.r) <= 0.01 &&
            Math.abs(reading.userBubble - 14 * textSize.r) <= 0.01,
          reading
        );
        auditCheck(
          `A4 thinking/工具参数 ${textSize.key}@UI${uiScale} = 13px×R`,
          reading.thinking !== null &&
            reading.toolArgs !== null &&
            Math.abs(reading.thinking - 13 * textSize.r) <= 0.01 &&
            Math.abs(reading.toolArgs - 13 * textSize.r) <= 0.01,
          reading
        );
        auditCheck(
          `A4 元信息标签 ${textSize.key}@UI${uiScale} = 12px×R`,
          reading.meta !== null && Math.abs(reading.meta - 12 * textSize.r) <= 0.01,
          reading
        );
        auditCheck(
          `A4 行内 code ${textSize.key}@UI${uiScale} 随 R 缩放且非透明底`,
          reading.inlineCode !== null &&
            Math.abs(reading.inlineCode - 12.25 * textSize.r) <= 0.01 &&
            reading.inlineCodeBg !== null &&
            reading.inlineCodeBg !== "rgba(0, 0, 0, 0)",
          { fontSize: reading.inlineCode, background: reading.inlineCodeBg }
        );
        await auditShot(`reading-expanded-r${Math.round(textSize.r * 100)}-ui${uiScale}`, {
          locator: readPage.locator('[data-testid="pane-conversation"]'),
        });
      }
    }
    for (const r of [0.5, 1, 1.25]) {
      const at100 = audit.metrics.reading.matrix.find(
        (entry) => entry.r === r && entry.uiScale === 100
      );
      const at125 = audit.metrics.reading.matrix.find(
        (entry) => entry.r === r && entry.uiScale === 125
      );
      auditCheck(
        `A4 R${r} 界面 100/125% 阅读字号不叠乘`,
        at100 !== undefined &&
          at125 !== undefined &&
          at100.readBody === at125.readBody &&
          at100.userBubble === at125.userBubble &&
          at100.thinking === at125.thinking &&
          at100.toolArgs === at125.toolArgs &&
          at100.meta === at125.meta,
        { at100, at125 }
      );
      auditCheck(
        `A4 R${r} 界面 125% 只放大控件`,
        at100 !== undefined &&
          at125 !== undefined &&
          at100.sendHeight !== null &&
          at125.sendHeight !== null &&
          at125.sendHeight > at100.sendHeight,
        { at100: at100?.sendHeight, at125: at125?.sendHeight }
      );
    }

    await readPage.click('[data-testid="settings-open"]');
    await readPage.waitForSelector('[data-testid="remote-settings-page"]');
    await readPage.click('[data-testid="text-size-option-standard"]');
    await readPage.click('[data-testid="ui-scale-option-100"]');
    await readPage.click('[data-testid="theme-option-dark"]');
    await closeSettings(readPage);
    await waitUiScale(readPage, 100);
    await waitFontScale(readPage, "1");
    await waitTheme(readPage, true);
    await readPage.evaluate(() => {
      const area = document.querySelector('[data-testid="message-area"]');
      if (area !== null) area.scrollTop = 0;
    });
    const darkReading = await readReading(readPage);
    audit.metrics.reading.dark = darkReading;
    const lightBaseline = audit.metrics.reading.matrix.find(
      (entry) => entry.r === 1 && entry.uiScale === 100
    );
    auditCheck(
      "A4.2 夜间用户气泡/行内 code 独立底色生效",
      lightBaseline !== undefined &&
        darkReading.userBubbleBg !== lightBaseline.userBubbleBg &&
        darkReading.inlineCodeBg !== lightBaseline.inlineCodeBg &&
        darkReading.userBubbleBg !== null &&
        darkReading.inlineCodeBg !== null &&
        darkReading.userBubbleBg !== "rgba(0, 0, 0, 0)" &&
        darkReading.inlineCodeBg !== "rgba(0, 0, 0, 0)",
      {
        light: {
          userBubbleBg: lightBaseline?.userBubbleBg,
          inlineCodeBg: lightBaseline?.inlineCodeBg,
        },
        dark: { userBubbleBg: darkReading.userBubbleBg, inlineCodeBg: darkReading.inlineCodeBg },
      }
    );
    await auditShot("reading-night-r100-ui100", {
      locator: readPage.locator('[data-testid="pane-conversation"]'),
    });
    await readContext.close();

    // ---------- 4. 设置页：A5 开关/扁平选项 + A6 双卡/Markdown/--pg ----------
    const settingsContext = await browser.newContext({
      viewport: { width: 1280, height: 900 },
      colorScheme: "light",
      reducedMotion: "reduce",
    });
    const settingsPage = await openBoard(settingsContext);
    await openBoardSettings(settingsPage);
    const settingsReducedMotion = await settingsPage.evaluate(
      () => matchMedia("(prefers-reduced-motion: reduce)").matches
    );
    audit.metrics.settings.wide.reducedMotion = settingsReducedMotion;
    auditCheck("A5 设置页采样上下文启用 prefers-reduced-motion", settingsReducedMotion);
    const switchesBefore = await settingsPage.evaluate(readSwitches);
    auditCheck(
      "A5 两开关 role=switch + aria-checked 且无 aria-pressed",
      switchesBefore.sound !== null &&
        switchesBefore.attachment !== null &&
        [switchesBefore.sound, switchesBefore.attachment].every(
          (item) =>
            item.role === "switch" &&
            (item.ariaChecked === "true" || item.ariaChecked === "false") &&
            !item.ariaPressed
        ),
      switchesBefore
    );
    await settingsPage.click('[data-testid="sound-pref-toggle"]');
    await settingsPage.waitForFunction(
      () =>
        document
          .querySelector('[data-testid="sound-pref-toggle"]')
          ?.getAttribute("aria-checked") === "false"
    );
    const switchesAfter = await settingsPage.evaluate(readSwitches);
    auditCheck(
      "A5 开关切换有圆球位移与轨道色差",
      switchesAfter.sound !== null &&
        switchesBefore.sound !== null &&
        switchesAfter.sound.knobLeft !== null &&
        switchesBefore.sound.knobLeft !== null &&
        switchesAfter.sound.knobLeft < switchesBefore.sound.knobLeft - 4 &&
        switchesAfter.sound.trackBackground !== switchesBefore.sound.trackBackground,
      { before: switchesBefore.sound, after: switchesAfter.sound }
    );
    const attachmentSwitch = settingsPage.locator('[data-testid="attachment-pref-toggle"]');
    await attachmentSwitch.focus();
    await settingsPage.keyboard.press("Space");
    let keyboardToggleOk = true;
    try {
      await settingsPage.waitForFunction(
        () =>
          document
            .querySelector('[data-testid="attachment-pref-toggle"]')
            ?.getAttribute("aria-checked") === "false"
      );
      await settingsPage.keyboard.press("Enter");
      await settingsPage.waitForFunction(
        () =>
          document
            .querySelector('[data-testid="attachment-pref-toggle"]')
            ?.getAttribute("aria-checked") === "true"
      );
    } catch {
      keyboardToggleOk = false;
    }
    auditCheck("A5 键盘 Space/Enter 可翻转开关", keyboardToggleOk);

    const flatChoices = await settingsPage.evaluate(() =>
      [...document.querySelectorAll('.ui-choice-flat[aria-pressed="true"]')].map((element) => ({
        text: element.textContent,
        boxShadow: getComputedStyle(element).boxShadow,
      }))
    );
    audit.metrics.settings.wide.flatChoices = flatChoices;
    auditCheck(
      "A5 扁平选项选中态无立体底线",
      flatChoices.length > 0 && flatChoices.every((choice) => !choice.boxShadow.includes("inset")),
      flatChoices
    );

    const cardsLight = await readCards(settingsPage);
    audit.metrics.settings.wide.cardsLight = cardsLight;
    auditCheck(
      "A6 实时预览同时出现 Claude + ZCode 双卡",
      cardsLight.claude !== null &&
        cardsLight.zcode !== null &&
        cardsLight.claude.tool === "claude" &&
        cardsLight.zcode.tool === "zcode"
    );
    auditCheck(
      "A6 双卡各自品牌点缀色可区分",
      cardsLight.claude !== null &&
        cardsLight.zcode !== null &&
        cardsLight.claude.borderInlineStartWidth === "3px" &&
        cardsLight.zcode.borderInlineStartWidth === "3px" &&
        cardsLight.claude.borderInlineStartColor !== cardsLight.zcode.borderInlineStartColor,
      cardsLight
    );
    const fileAreaLight = await readFileArea(settingsPage);
    audit.metrics.settings.wide.fileAreaLight = fileAreaLight;
    auditCheck(
      "A6 文件预览底色 = :root --pg（白天）且内容挂 .md-body",
      fileAreaLight.fileBackground !== null &&
        fileAreaLight.fileBackground === fileAreaLight.pageToken &&
        fileAreaLight.contentHasMdBody,
      fileAreaLight
    );
    const markdownLight = await readMarkdown(settingsPage);
    audit.metrics.settings.wide.markdownLight = markdownLight;
    auditCheck(
      "A6 文件预览复用 .md-body H1/H2/H3/ul/ol/行内 code",
      markdownLight !== null &&
        markdownLight.counts.h1 >= 1 &&
        markdownLight.counts.h2 >= 1 &&
        markdownLight.counts.h3 >= 1 &&
        markdownLight.counts.ul >= 1 &&
        markdownLight.counts.ol >= 1 &&
        markdownLight.counts.inlineCode >= 1,
      markdownLight?.counts
    );
    auditCheck(
      "A6 Markdown 层级与列表样式实际生效",
      markdownLight !== null &&
        markdownLight.listStyles.ul === "disc" &&
        markdownLight.listStyles.ol === "decimal" &&
        markdownLight.headingPx.h1 > markdownLight.headingPx.h2 &&
        markdownLight.headingPx.h2 > markdownLight.headingPx.h3 &&
        markdownLight.inlineCodeBackground !== "rgba(0, 0, 0, 0)",
      markdownLight
    );
    const widePanes = await readPreviewPanes(settingsPage);
    audit.metrics.settings.wide.panes = widePanes;
    auditCheck(
      "A6 1280 宽容器预览三块横排",
      widePanes.length === 3 &&
        widePanes.every((pane) => pane.top === widePanes[0].top) &&
        widePanes[0].left < widePanes[1].left &&
        widePanes[1].left < widePanes[2].left,
      widePanes
    );
    await settingsFullPageShot(settingsPage, "settings-wide-light-full");
    const widePreview = settingsPage.locator('[data-testid="remote-settings-preview"]');
    await auditShot("settings-wide-light-preview", { locator: widePreview });
    // 真实视口证据：整页图只用于内容核对，sticky 保存条行为必须另测。
    await scrollSettings(settingsPage, "top");
    await auditShot("settings-wide-light-viewport-top", { page: settingsPage });
    await settingsPage.evaluate(() => {
      const settings = document.querySelector('[data-testid="remote-settings-page"]');
      settings.scrollTop = Math.round((settings.scrollHeight - settings.clientHeight) * 0.5);
    });
    await settingsPage.waitForFunction(() => {
      const bar = document.querySelector('[data-testid="appearance-save-bar"]');
      const settings = document.querySelector('[data-testid="remote-settings-page"]');
      if (bar === null || settings === null) return false;
      const box = bar.getBoundingClientRect();
      return (
        settings.scrollTop > 0 &&
        settings.scrollTop < settings.scrollHeight - settings.clientHeight - 1 &&
        Math.abs(box.bottom - window.innerHeight) <= 1
      );
    });
    const saveBarStickyMid = await readSaveBarViewport(settingsPage);
    audit.metrics.settings.wide.saveBarStickyMid = saveBarStickyMid;
    auditCheck(
      "A6 中间滚动位置（非末尾）保存条仍贴住视口底部",
      saveBarStickyMid.position === "sticky" &&
        saveBarStickyMid.visible &&
        saveBarStickyMid.scrollTop > 0 &&
        saveBarStickyMid.scrollTop <
          saveBarStickyMid.scrollHeight - saveBarStickyMid.clientHeight - 1 &&
        Math.abs(saveBarStickyMid.bottom - saveBarStickyMid.viewportHeight) <= 1,
      saveBarStickyMid
    );
    await scrollSettings(settingsPage, "bottom");
    await settingsPage.waitForFunction(() => {
      const bar = document.querySelector('[data-testid="appearance-save-bar"]');
      if (bar === null) return false;
      const box = bar.getBoundingClientRect();
      return box.top >= 0 && box.bottom <= window.innerHeight + 1;
    });
    const saveBarSticky = await readSaveBarViewport(settingsPage);
    audit.metrics.settings.wide.saveBarSticky = saveBarSticky;
    auditCheck(
      "A6 保存条真实 sticky 在滚到底时可见（真实视口证据）",
      saveBarSticky.position === "sticky" && saveBarSticky.visible,
      saveBarSticky
    );
    await auditShot("settings-wide-light-viewport-bottom", { page: settingsPage });
    await scrollSettings(settingsPage, "top");

    const edgeClaudeBackground = cardsLight.claude?.backgroundColor ?? "";
    await settingsPage.click('[data-testid="skin-accent-option-tint"]');
    await settingsPage.waitForFunction(
      (previous) =>
        getComputedStyle(document.querySelector('[data-testid="preview-card-claude"]'))
          .backgroundColor !== previous,
      edgeClaudeBackground
    );
    const cardsTint = await readCards(settingsPage);
    audit.metrics.settings.wide.cardsTint = cardsTint;
    auditCheck(
      "A6 品牌点缀 edge→tint 实时联动双卡",
      cardsTint.claude !== null &&
        cardsTint.zcode !== null &&
        cardsTint.claude.borderInlineStartWidth === "1px" &&
        cardsTint.zcode.borderInlineStartWidth === "1px" &&
        cardsTint.claude.backgroundColor !== cardsLight.claude?.backgroundColor &&
        cardsTint.zcode.backgroundColor !== cardsLight.zcode?.backgroundColor &&
        cardsTint.claude.borderInlineStartColor !== cardsLight.claude?.borderInlineStartColor &&
        cardsTint.zcode.borderInlineStartColor !== cardsLight.zcode?.borderInlineStartColor,
      { edge: cardsLight, tint: cardsTint }
    );
    await auditShot("settings-wide-light-accent-tint-preview", { locator: widePreview });
    await settingsPage.click('[data-testid="skin-accent-option-edge"]');
    await settingsPage.waitForFunction(
      (previous) =>
        getComputedStyle(document.querySelector('[data-testid="preview-card-claude"]'))
          .backgroundColor === previous,
      edgeClaudeBackground
    );

    await settingsPage.click('[data-testid="theme-option-dark"]');
    await waitTheme(settingsPage, true);
    const cardsDark = await readCards(settingsPage);
    audit.metrics.settings.wide.cardsDark = cardsDark;
    auditCheck(
      "A6 双卡夜间各自品牌色随主题联动",
      cardsDark.claude !== null &&
        cardsDark.zcode !== null &&
        cardsDark.claude.borderInlineStartColor !== cardsLight.claude?.borderInlineStartColor &&
        cardsDark.zcode.borderInlineStartColor !== cardsLight.zcode?.borderInlineStartColor &&
        cardsDark.claude.borderInlineStartColor !== cardsDark.zcode.borderInlineStartColor,
      { light: cardsLight, dark: cardsDark }
    );
    const fileAreaDark = await readFileArea(settingsPage);
    audit.metrics.settings.wide.fileAreaDark = fileAreaDark;
    auditCheck(
      "A6 文件预览底色 = :root --pg（夜间）且内容挂 .md-body",
      fileAreaDark.fileBackground !== null &&
        fileAreaDark.fileBackground === fileAreaDark.pageToken &&
        fileAreaDark.contentHasMdBody,
      fileAreaDark
    );
    const markdownDark = await readMarkdown(settingsPage);
    audit.metrics.settings.wide.markdownDark = markdownDark;
    auditCheck(
      "A6 夜间 Markdown 行内 code 仍有可辨底色",
      markdownDark !== null &&
        markdownDark.counts.inlineCode >= 1 &&
        markdownDark.inlineCodeBackground !== "rgba(0, 0, 0, 0)",
      markdownDark?.inlineCodeBackground
    );
    await settingsFullPageShot(settingsPage, "settings-wide-dark-full");
    await auditShot("settings-wide-dark-preview", { locator: widePreview });

    await settingsPage.click('[data-testid="theme-option-light"]');
    await waitTheme(settingsPage, false);
    await closeSettings(settingsPage);
    await settingsPage.click('[data-testid="language-toggle"]');
    await settingsPage.waitForFunction(() => document.documentElement.lang === "en");
    await openBoardSettings(settingsPage);
    await settingsPage.waitForFunction(() =>
      document
        .querySelector('[data-testid="preview-file-content"]')
        ?.textContent?.includes("Remote file preview")
    );
    const englishSample = await settingsPage.evaluate(() => ({
      text: document.querySelector('[data-testid="preview-file-content"]')?.textContent ?? "",
      cards: [...document.querySelectorAll('[data-testid^="preview-card-"]')].map((element) =>
        element.getAttribute("data-testid")
      ),
    }));
    audit.metrics.settings.english = englishSample;
    auditCheck(
      "A6 切换英文后预览 Markdown 样例同步切换",
      englishSample.text.includes("Remote file preview") &&
        englishSample.cards.includes("preview-card-claude") &&
        englishSample.cards.includes("preview-card-zcode"),
      englishSample.text.slice(0, 160)
    );
    await settingsFullPageShot(settingsPage, "settings-wide-en-light-full");
    await settingsContext.close();

    // ---------- 5. 设置页窄屏：看板→对话→文件纵向堆叠 ----------
    const narrowContext = await browser.newContext({
      viewport: { width: 390, height: 844 },
      colorScheme: "light",
      reducedMotion: "reduce",
    });
    const narrowPage = await openBoard(narrowContext);
    await openBoardSettings(narrowPage);
    const narrowPanes = await readPreviewPanes(narrowPage);
    audit.metrics.settings.narrow.panes = narrowPanes;
    auditCheck(
      "A6 390 CSS px 预览按看板→对话→文件纵向堆叠",
      narrowPanes.length === 3 &&
        narrowPanes[0].top < narrowPanes[1].top &&
        narrowPanes[1].top < narrowPanes[2].top,
      narrowPanes
    );
    const narrowOverflow = await readNarrowOverflow(narrowPage);
    audit.metrics.settings.narrow.overflow = narrowOverflow;
    auditCheck(
      "A6 390 CSS px 设置滚动容器与预览内容均无横向溢出",
      narrowOverflow.scrollWidth <= narrowOverflow.clientWidth + 1 &&
        narrowOverflow.previewRight <= narrowOverflow.settingsRight + 1 &&
        narrowOverflow.contentRight <= narrowOverflow.previewRight + 1,
      narrowOverflow
    );
    await settingsFullPageShot(narrowPage, "settings-narrow-light-full");
    const narrowPreview = narrowPage.locator('[data-testid="remote-settings-preview"]');
    await auditShot("settings-narrow-light-preview", { locator: narrowPreview });
    await narrowPage.click('[data-testid="theme-option-dark"]');
    await waitTheme(narrowPage, true);
    await settingsFullPageShot(narrowPage, "settings-narrow-dark-full");
    await auditShot("settings-narrow-dark-preview", { locator: narrowPreview });
    audit.metrics.settings.narrow.switches = await narrowPage.evaluate(readSwitches);
    await narrowContext.close();

    // ---------- 6. 粗指针：44×44 命中区 + 触屏看板截图 ----------
    const touchContext = await browser.newContext({
      viewport: { width: 800, height: 900 },
      colorScheme: "light",
      hasTouch: true,
      reducedMotion: "reduce",
    });
    const touchPage = await openBoard(touchContext);
    const pointerCoarse = await touchPage.evaluate(() => matchMedia("(pointer: coarse)").matches);
    const measureTouchButtons = () => {
      const measure = (button) => {
        const box = button.getBoundingClientRect();
        const after = getComputedStyle(button, "::after");
        const effectiveWidth = Math.max(box.width, Number.parseFloat(after.width) || 0);
        const effectiveHeight = Math.max(box.height, Number.parseFloat(after.height) || 0);
        const left = box.left + box.width / 2 - effectiveWidth / 2;
        const top = box.top + box.height / 2 - effectiveHeight / 2;
        const right = left + effectiveWidth;
        const bottom = top + effectiveHeight;
        const inset = 2;
        const points = {
          left: [left + inset, (top + bottom) / 2],
          right: [right - inset, (top + bottom) / 2],
          top: [(left + right) / 2, top + inset],
          bottom: [(left + right) / 2, bottom - inset],
          topLeft: [left + inset, top + inset],
          topRight: [right - inset, top + inset],
          bottomLeft: [left + inset, bottom - inset],
          bottomRight: [right - inset, bottom - inset],
        };
        const hits = Object.fromEntries(
          Object.entries(points).map(([key, [x, y]]) => {
            const node = document.elementFromPoint(x, y);
            return [key, node !== null && (node === button || button.contains(node))];
          })
        );
        return {
          testId: button.getAttribute("data-testid"),
          width: Math.round(box.width * 100) / 100,
          height: Math.round(box.height * 100) / 100,
          effectiveWidth,
          effectiveHeight,
          hits,
          allHit: Object.values(hits).every(Boolean),
        };
      };
      return [...document.querySelectorAll('[data-testid="board-root"] .board-header-btn')].map(
        measure
      );
    };
    const touchHeader = await touchPage.evaluate(measureTouchButtons);
    audit.metrics.touch.header = { pointerCoarse, buttons: touchHeader };
    auditCheck(
      "A2 粗指针 7 按钮有效命中区 ≥44×44 且四边/四角全命中",
      pointerCoarse &&
        touchHeader.length === 7 &&
        touchHeader.every(
          (button) => button.effectiveWidth >= 44 && button.effectiveHeight >= 44 && button.allHit
        ),
      touchHeader
    );
    await touchPage.setViewportSize({ width: 390, height: 844 });
    await touchPage.waitForFunction(
      () =>
        document
          .querySelector('[data-testid="board-root"]')
          ?.getAttribute("data-compact-header") === "true"
    );
    await auditShot("touch-board", { page: touchPage });
    const compactHeader = await touchPage.evaluate(measureTouchButtons);
    audit.metrics.touch.compactHeader = compactHeader;
    auditCheck(
      "A2 390 CSS px compact 顶栏 5 按钮命中区 ≥44×44 且四边/四角全命中",
      compactHeader.length === 5 &&
        compactHeader.every(
          (button) => button.effectiveWidth >= 44 && button.effectiveHeight >= 44 && button.allHit
        ),
      compactHeader
    );
    await openBoardSettings(touchPage);
    const touchSwitches = await touchPage.evaluate(readSwitches);
    audit.metrics.touch.switches = touchSwitches;
    auditCheck(
      "A5 粗指针两开关按钮盒 ≥44×44 且四角全命中",
      touchSwitches.sound !== null &&
        touchSwitches.attachment !== null &&
        [touchSwitches.sound, touchSwitches.attachment].every(
          (item) =>
            item.width >= 44 && item.height >= 44 && Object.values(item.cornerHits).every(Boolean)
        ),
      touchSwitches
    );
    await auditShot("touch-settings-switches", {
      locator: touchPage.locator(".remote-settings-basic-grid"),
    });
    await touchContext.close();

    // ---------- 7. 参照线稿截图（同一 Playwright 实例） ----------
    const referenceSettings = path.join(
      REPO,
      "docs/engineering/specs/2026-12-04-remote-settings-preview.html"
    );
    const referenceWireframe = path.join(
      REPO,
      "docs/engineering/specs/2026-12-06-remote-web-ui-polish-wireframe.html"
    );
    auditCheck(
      "参照线稿两份 HTML 均存在",
      fs.existsSync(referenceSettings) && fs.existsSync(referenceWireframe),
      { referenceSettings, referenceWireframe }
    );
    const referenceContext = await browser.newContext({
      viewport: { width: 1400, height: 1000 },
      colorScheme: "light",
    });
    const referencePage = await referenceContext.newPage();
    await referencePage.goto(pathToFileURL(referenceSettings).href, {
      waitUntil: "domcontentloaded",
    });
    await auditShot("reference/settings-preview-light", {
      page: referencePage,
      fullPage: true,
    });
    await auditShot("reference/settings-preview-controls", {
      locator: referencePage.locator("section.section").first(),
    });
    await referencePage.click('[data-group="theme"] button[data-value="dark"]');
    await referencePage.waitForFunction(() => document.documentElement.dataset.theme === "dark");
    await auditShot("reference/settings-preview-dark", {
      page: referencePage,
      fullPage: true,
    });
    await referencePage.goto(pathToFileURL(referenceWireframe).href, {
      waitUntil: "domcontentloaded",
    });
    await auditShot("reference/wireframe-light", {
      page: referencePage,
      fullPage: true,
    });
    await auditShot("reference/wireframe-scheme-b", {
      locator: referencePage.locator(".scheme-b"),
    });
    const foldACard = referencePage.locator(".option-card").filter({
      has: referencePage.locator(".fold-a-row"),
    });
    audit.metrics.references.foldACardCount = await foldACard.count();
    await auditShot("reference/wireframe-fold-a-card", { locator: foldACard.first() });
    await referencePage.click('#themeSeg button[data-theme="dark"]');
    await referencePage.waitForFunction(() => document.documentElement.dataset.theme === "dark");
    await auditShot("reference/wireframe-dark", {
      page: referencePage,
      fullPage: true,
    });
    audit.metrics.references.pages = {
      settingsPreview: pathToFileURL(referenceSettings).href,
      wireframe: pathToFileURL(referenceWireframe).href,
    };
    await referenceContext.close();
  } catch (error) {
    audit.error = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    audit.failed = true;
  }

  audit.finishedAt = new Date().toISOString();
  const result = {
    mode: "ui-audit",
    head,
    buildArtifact,
    outDir: OUT_DIR,
    browser: "系统 Google Chrome（Playwright chromium，headless）",
    entry: "生产 dist-mobile /m/，127.0.0.1 回环受控服务",
    startedAt: audit.startedAt,
    finishedAt: audit.finishedAt,
    passed: !audit.failed,
    failedAssertions: audit.assertions.filter((entry) => !entry.passed).map((entry) => entry.name),
    error: audit.error,
    assertions: audit.assertions,
    metrics: audit.metrics,
    screenshots: audit.screenshots,
  };
  fs.writeFileSync(path.join(OUT_DIR, "ui-audit.json"), `${JSON.stringify(result, null, 2)}\n`);
  return result;
}

let browser = null;
const AUDIT_DONE = Symbol("ui-audit-done");
try {
  server = await startIsolatedSmokeServer({ root: buildSnapshotDir });
  browser = await playwright.chromium.launch({
    headless: true,
    executablePath:
      process.env.CHROME_PATH ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  });

  if (UI_AUDIT) {
    const auditResult = await runUiAudit(browser);
    process.exitCode = auditResult.passed ? 0 : 1;
    const summary = {
      mode: "ui-audit",
      head,
      passed: auditResult.passed,
      assertions: auditResult.assertions.length,
      failedAssertions: auditResult.failedAssertions,
      error: auditResult.error,
      screenshots: auditResult.screenshots.length,
      outDir: OUT_DIR,
    };
    if (auditResult.passed) console.log(JSON.stringify(summary, null, 2));
    else console.error(JSON.stringify(summary, null, 2));
    throw AUDIT_DONE;
  }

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
    "S3 正文 14px×R、工具摘要/参数 13px×R（大档 17.5/16.25）",
    largeFonts.assistant === 17.5 && largeFonts.summary === 16.25 && largeFonts.args === 16.25,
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
      summary: size('[data-testid="msg-4"] .fold-row-minimal'),
      args: size('[data-testid="tool-args-4"] pre'),
      sendHeight: document.querySelector('[data-testid="composer-send"]').getBoundingClientRect()
        .height,
    };
  }
  const realStandard = await readingPage.evaluate(realReadingMetrics);
  check(
    "V4 真实阅读流标准+100% 正文 14px / 摘要与参数 13px",
    realStandard.assistant === 14 && realStandard.summary === 13 && realStandard.args === 13,
    realStandard
  );
  await shot(readingPage, "V4-04-real-standard-ui100");
  await readingPage.click('[data-testid="settings-open"]');
  await readingPage.click('[data-testid="text-size-option-large"]');
  await closeSettings(readingPage);
  const realLarge = await readingPage.evaluate(realReadingMetrics);
  check(
    "V4 真实阅读流大+100% 正文 17.5px / 摘要与参数 16.25px",
    realLarge.assistant === 17.5 && realLarge.summary === 16.25 && realLarge.args === 16.25,
    realLarge
  );
  await shot(readingPage, "V4-05-real-large-ui100");
  await readingPage.click('[data-testid="settings-open"]');
  await readingPage.click('[data-testid="ui-scale-option-125"]');
  await closeSettings(readingPage);
  const realLargeUi125 = await readingPage.evaluate(realReadingMetrics);
  check(
    "V4 真实阅读流大+125% 字号不变且发送控件增大",
    realLargeUi125.assistant === realLarge.assistant &&
      realLargeUi125.summary === realLarge.summary &&
      realLargeUi125.args === realLarge.args &&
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
} catch (error) {
  if (error !== AUDIT_DONE) throw error;
} finally {
  if (browser !== null) await browser.close().catch(() => {});
  if (server !== null) await server.close().catch(() => {});
}
