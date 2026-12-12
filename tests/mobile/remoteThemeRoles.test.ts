// tests/mobile/remoteThemeRoles.test.ts — T01 语义角色与共享交互样式（2026-11-25）
//
// 契约（task-1-brief 逐字）：
// - 语义角色至少覆盖看板、对话、详情、浮层、描边与交互强调；
// - daySkin/nightSkin 选择正确；错误/待操作色不随交互强调混用；
// - 静态断言生产皮肤入口仍只有既有六套，开发样板不进入生产入口。
//
// 判定方式：mobile.css 是生产样式入口（mobile.html → main.tsx → mobile.css），
// 角色变量与共享类只能从真实 CSS 文本断言，不能只信 TS 常量；主题选择则走
// theme.ts 的公开入口（applyUiConfig / toggleTheme）验真实 data-skin 写入。
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it } from "vitest";
import "@/i18n";
import {
  DAY_SKINS,
  NIGHT_SKINS,
  PRODUCTION_SKINS,
  applyTheme,
  applyUiConfig,
  resetUiConfigForTests,
  toggleTheme,
  type UiConfig,
} from "@/mobile/theme";

const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");

/** 转义选择器/变量名里的正则元字符 */
function escapeRe(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * 取选择器对应的声明块。
 * 选择器必须从行首开始（允许前置空白），避免把文件顶部的
 * `@custom-variant dark (&:where(.dark, .dark *))` 误当成 `.dark` 规则；
 * 选择器列表允许跨行（如 `.ui-button:focus-visible,\n.ui-tab:focus-visible {`）。
 */
function cssRule(selector: string): string {
  const re = new RegExp(`(?:^|\\n)\\s*${escapeRe(selector)}[^{}]*\\{([\\s\\S]*?)\\}`);
  const match = css.match(re);
  if (!match) throw new Error(`mobile.css 缺少规则块：${selector}`);
  return match[1];
}

/** 取声明块里的变量值（缺失即失败，避免「定义了空变量」混过） */
function cssValue(block: string, name: string): string {
  const match = block.match(new RegExp(`(?:^|\\n)\\s*${escapeRe(name)}\\s*:\\s*([^;]+);`));
  if (!match) throw new Error(`CSS 块缺少变量：${name}`);
  return match[1].trim();
}

/** 取 at-rule 条件块正文（按大括号配平，嵌套规则不会截断；空/缺块直接失败）。
 *  同名 at-rule 块可能有多个（如多个 `@media (pointer: coarse)`）：传入
 *  `requiredText` 时循环扫描全部同名块，返回第一个包含该文本的块；不传时保持
 *  原有行为（返回第一个同名块），不影响其他调用点。 */
function cssAtRuleBlock(marker: string, requiredText?: string): string {
  let from = 0;
  while (true) {
    const start = css.indexOf(marker, from);
    if (start < 0) {
      throw new Error(
        requiredText === undefined
          ? `mobile.css 缺少条件块：${marker}`
          : `mobile.css 中不存在包含「${requiredText}」的条件块：${marker}`
      );
    }
    const open = css.indexOf("{", start);
    if (open < 0) throw new Error(`条件块缺少左大括号：${marker}`);
    let depth = 0;
    let close = -1;
    for (let i = open; i < css.length; i += 1) {
      if (css[i] === "{") depth += 1;
      else if (css[i] === "}") {
        depth -= 1;
        if (depth === 0) {
          close = i;
          break;
        }
      }
    }
    if (close < 0) throw new Error(`条件块未闭合：${marker}`);
    const block = css.slice(open + 1, close);
    if (requiredText === undefined || block.includes(requiredText)) return block;
    from = close + 1;
  }
}

// ---------------------------------------------------------------------------
// 皮肤基色与颜色混合解析（用于验证表面层次方向，而不是只查 var 名字存在）
// ---------------------------------------------------------------------------

const SKIN_BASE_VARS = ["--pg", "--cbg", "--cb", "--tx", "--mut", "--bub"] as const;

/** 解析某套皮肤生效的基色：默认对取 :root/.dark，备选皮肤再叠加 data-skin 覆写 */
function skinPalette(skin: string): Record<string, string> {
  const dark = skin.startsWith("n");
  const values: Record<string, string> = {};
  const base = cssRule(dark ? ".dark" : ":root");
  for (const name of SKIN_BASE_VARS) values[name] = cssValue(base, name);
  if (skin !== "lpaper" && skin !== "npaper") {
    const selector = dark ? `html.dark[data-skin="${skin}"]` : `html[data-skin="${skin}"]`;
    const override = cssRule(selector);
    for (const name of SKIN_BASE_VARS) {
      const match = override.match(new RegExp(`(?:^|\\n)\\s*${escapeRe(name)}\\s*:\\s*([^;]+);`));
      if (match) values[name] = match[1].trim();
    }
  }
  return values;
}

interface Rgb {
  r: number;
  g: number;
  b: number;
}

function parseHexColor(value: string): Rgb {
  const match = value.trim().match(/^#([0-9a-f]{6})$/i);
  if (!match) throw new Error(`不是六位十六进制颜色：${value}`);
  const n = Number.parseInt(match[1], 16);
  return { r: (n >> 16) & 255, g: (n >> 8) & 255, b: n & 255 };
}

/** 解析 color-mix(in srgb, <base> <weight>%, <target>) */
function parseColorMix(value: string): { base: string; baseWeight: number; target: string } {
  const match = value
    .trim()
    .match(
      /^color-mix\(\s*in srgb\s*,\s*(var\(--[a-z-]+\)|#[0-9a-f]{6})\s+([\d.]+)%\s*,\s*(var\(--[a-z-]+\)|#[0-9a-f]{6})\s*\)$/i
    );
  if (!match) throw new Error(`无法解析 color-mix：${value}`);
  return { base: match[1], baseWeight: Number(match[2]), target: match[3] };
}

/** 把角色声明解析成颜色（支持 var(--name) / color-mix / 字面 hex） */
function resolveColor(value: string, palette: Record<string, string>): Rgb {
  const trimmed = value.trim();
  const varMatch = trimmed.match(/^var\((--[a-z-]+)\)$/);
  if (varMatch) {
    const raw = palette[varMatch[1]];
    if (!raw) throw new Error(`基色表缺少 ${varMatch[1]}`);
    return parseHexColor(raw);
  }
  if (trimmed.startsWith("color-mix")) {
    const mix = parseColorMix(trimmed);
    const base = resolveColor(mix.base, palette);
    const target = resolveColor(mix.target, palette);
    const weight = mix.baseWeight / 100;
    return {
      r: base.r * weight + target.r * (1 - weight),
      g: base.g * weight + target.g * (1 - weight),
      b: base.b * weight + target.b * (1 - weight),
    };
  }
  return parseHexColor(trimmed);
}

function relativeLuminance(color: Rgb): number {
  const channel = (v: number) => {
    const n = v / 255;
    return n <= 0.03928 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b);
}

function contrastRatio(a: Rgb, b: Rgb): number {
  const high = Math.max(relativeLuminance(a), relativeLuminance(b));
  const low = Math.min(relativeLuminance(a), relativeLuminance(b));
  return (high + 0.05) / (low + 0.05);
}

function normalizeHex(value: string | undefined): string {
  if (!value) throw new Error("缺少 hex 颜色");
  return value.trim().toLowerCase();
}

beforeEach(() => {
  localStorage.clear();
  resetUiConfigForTests();
  window.matchMedia = ((query: string) => ({
    matches: query.includes("prefers-color-scheme: light"),
    media: query,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia;
  const el = document.documentElement;
  el.classList.remove("dark", "light");
  delete el.dataset.skin;
  delete el.dataset.fontTheme;
  delete el.dataset.radius;
});

// ---------------------------------------------------------------------------
// 语义角色：看板 / 对话 / 详情 / 浮层 / 描边 / 交互强调
// ---------------------------------------------------------------------------

const SEMANTIC_ROLES = [
  "--surface-canvas",
  "--surface-board",
  "--surface-conversation",
  "--surface-detail",
  "--surface-overlay",
  "--surface-tint",
  "--stroke",
  "--accent",
  "--accent-ink",
  "--accent-label",
  "--control-fill",
  "--control-hover",
  "--control-edge",
  "--selected",
  "--accent-edge",
  "--focus-ring",
  "--status-good",
  "--status-warn",
  "--status-waiting",
  "--status-danger",
  "--danger-fill",
  "--danger-edge",
  "--glass",
  "--glass-strong",
  "--glass-edge",
  "--glass-shade",
] as const;

describe("T01 语义角色", () => {
  it("浅色与深色都定义完整角色（看板/对话/详情/浮层/描边/交互强调/状态/磨砂）", () => {
    for (const selector of [":root", ".dark"]) {
      const block = cssRule(selector);
      for (const role of SEMANTIC_ROLES) {
        expect(cssValue(block, role), `${selector} 缺少 ${role}`).not.toBe("");
      }
      // 高对比只改 --stroke 时，细描边必须跟着走，而不是留在旧 --cb
      expect(cssValue(block, "--stroke-subtle"), `${selector} 细描边应跟随 --stroke`).toContain(
        "var(--stroke)"
      );
    }
  });

  it("六皮肤基色映射到语义角色：角色只引用基色，六套 data-skin 自动继承同一表面关系", () => {
    const root = cssRule(":root");
    expect(cssValue(root, "--surface-canvas")).toBe("var(--pg)");
    expect(cssValue(root, "--surface-conversation")).toBe("var(--cbg)");
    expect(cssValue(root, "--surface-tint")).toBe("var(--bub)");
    expect(cssValue(root, "--stroke")).toBe("var(--cb)");

    // 看板/详情/浮层必须从卡片基色派生：换皮肤时角色跟着换，不写死某张皮肤的值
    for (const role of ["--surface-board", "--surface-detail", "--surface-overlay"]) {
      expect(cssValue(root, role), `${role} 应从 --cbg 派生`).toContain("var(--cbg)");
      expect(cssValue(cssRule(".dark"), role), `夜间 ${role} 应从 --cbg 派生`).toContain(
        "var(--cbg)"
      );
    }

    // 六套皮肤仍在生产 CSS 中：lpaper/npaper 是 :root/.dark 的默认对，
    // 其余四套走 data-skin 覆写选择器（不多不少）。
    const explicitSkinSelectors = PRODUCTION_SKINS.filter(
      (skin) => skin !== "lpaper" && skin !== "npaper"
    );
    for (const skin of explicitSkinSelectors) {
      expect(css).toContain(`data-skin="${skin}"`);
    }
    const cssSkins = [...new Set([...css.matchAll(/\[data-skin="([^"]+)"\]/g)].map((m) => m[1]))];
    expect(cssSkins.sort()).toEqual([...explicitSkinSelectors].sort());
  });

  it("参考皮肤对 lpure/npure 与 demo 皮肤表逐值对齐，默认 lpaper/npaper 不被改动", () => {
    // 判定依据：demo/remote-ui-sheets.js 的 skins 表。lpure = 浅白蓝参考，
    // npure = 深靛石墨参考；两者是既有六皮肤中的备选对，不是新增皮肤。
    const reference: Record<string, Record<string, string>> = {
      lpure: {
        "--pg": "#eef1f8",
        "--cbg": "#ffffff",
        "--cb": "#d9dee9",
        "--tx": "#202735",
        "--mut": "#596477",
        "--bub": "#eef2fb",
      },
      npure: {
        "--pg": "#1f2129",
        "--cbg": "#282b36",
        "--cb": "#454b60",
        "--tx": "#f0f1f5",
        "--mut": "#b8bccb",
        "--bub": "#32374b",
      },
    };
    for (const [skin, expected] of Object.entries(reference)) {
      const palette = skinPalette(skin);
      for (const [name, value] of Object.entries(expected)) {
        expect(normalizeHex(palette[name]), `${skin} ${name}`).toBe(value);
      }
    }

    // 默认暖纸对保持原值（裁决：不重调 lpaper/npaper）
    expect(normalizeHex(skinPalette("lpaper")["--pg"])).toBe("#f8f3e9");
    expect(normalizeHex(skinPalette("lpaper")["--cbg"])).toBe("#fffdf8");
    expect(normalizeHex(skinPalette("npaper")["--pg"])).toBe("#271d0f");
    expect(normalizeHex(skinPalette("npaper")["--cbg"])).toBe("#3a2c1a");
  });

  it("默认暖纸对的弱文字在页面与卡片底上均达到普通文字对比度", () => {
    for (const skin of ["lpaper", "npaper"]) {
      const palette = skinPalette(skin);
      const muted = parseHexColor(palette["--mut"]);
      for (const surface of ["--pg", "--cbg"] as const) {
        expect(
          contrastRatio(muted, parseHexColor(palette[surface])),
          `${skin}: --mut 在 ${surface} 上应可辨`
        ).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it("表面层次方向与顺序：board 最暗、detail 居中、conversation 最亮、overlay 不暗于对话", () => {
    for (const skin of PRODUCTION_SKINS) {
      const dark = skin.startsWith("n");
      const roles = cssRule(dark ? ".dark" : ":root");
      const palette = skinPalette(skin);
      const board = relativeLuminance(resolveColor(cssValue(roles, "--surface-board"), palette));
      const detail = relativeLuminance(resolveColor(cssValue(roles, "--surface-detail"), palette));
      const conversation = relativeLuminance(
        resolveColor(cssValue(roles, "--surface-conversation"), palette)
      );
      const overlay = relativeLuminance(
        resolveColor(cssValue(roles, "--surface-overlay"), palette)
      );

      expect(board, `${skin}: 看板应比对话暗一档`).toBeLessThan(conversation);
      expect(detail, `${skin}: 详情应比看板亮`).toBeGreaterThan(board);
      expect(detail, `${skin}: 详情应比对话暗`).toBeLessThan(conversation);
      expect(overlay, `${skin}: 浮层不应比对话暗`).toBeGreaterThanOrEqual(conversation);
    }
  });

  it("表面 mix 方向明确：浅色向 ink 压暗、夜间向黑压暗、浮层向白提亮", () => {
    const root = cssRule(":root");
    const dark = cssRule(".dark");
    const rootBoard = parseColorMix(cssValue(root, "--surface-board"));
    const rootDetail = parseColorMix(cssValue(root, "--surface-detail"));
    const darkBoard = parseColorMix(cssValue(dark, "--surface-board"));
    const darkDetail = parseColorMix(cssValue(dark, "--surface-detail"));

    expect(rootBoard.base).toBe("var(--cbg)");
    expect(rootBoard.target).toBe("var(--tx)");
    expect(rootDetail.base).toBe("var(--cbg)");
    expect(rootDetail.target).toBe("var(--tx)");
    expect(rootBoard.baseWeight).toBeLessThan(rootDetail.baseWeight); // 看板掺入更多 ink
    expect(rootDetail.baseWeight).toBeLessThan(100);

    expect(darkBoard.base).toBe("var(--cbg)");
    expect(darkBoard.target).toBe("#000000");
    expect(darkDetail.base).toBe("var(--cbg)");
    expect(darkDetail.target).toBe("#000000");
    expect(darkBoard.baseWeight).toBeLessThan(darkDetail.baseWeight); // 看板掺入更多黑
    expect(darkDetail.baseWeight).toBeLessThan(100);

    for (const block of [root, dark]) {
      const overlay = parseColorMix(cssValue(block, "--surface-overlay"));
      expect(overlay.base).toBe("var(--cbg)");
      expect(overlay.target).toBe("#ffffff");
    }
  });

  it("交互强调与错误/待操作语义分离：状态色不引用 --accent", () => {
    for (const selector of [":root", ".dark"]) {
      const block = cssRule(selector);
      expect(cssValue(block, "--accent")).toMatch(/^#[0-9a-f]{6}$/i);
      for (const role of [
        "--status-good",
        "--status-warn",
        "--status-waiting",
        "--status-danger",
        "--danger-fill",
        "--danger-edge",
      ]) {
        expect(cssValue(block, role), `${selector} ${role} 不得跟随交互强调`).not.toMatch(
          /--accent\b/
        );
      }
      expect(cssValue(block, "--status-waiting")).not.toBe(cssValue(block, "--accent"));
      expect(cssValue(block, "--status-danger")).not.toBe(cssValue(block, "--accent"));
    }
  });
});

// ---------------------------------------------------------------------------
// 共享交互样式：普通按钮、选中页签、焦点、消息正文与磨砂操作层
// ---------------------------------------------------------------------------

describe("T01 共享交互样式", () => {
  it("普通按钮 = 轻描边 + 浅底；主操作才使用强调填充", () => {
    const button = cssRule(".ui-button");
    expect(cssValue(button, "background")).toContain("var(--control-fill)");
    expect(cssValue(button, "border")).toContain("var(--control-edge)");
    expect(button).not.toContain("var(--status-danger)");

    const primary = cssRule(".ui-button--primary");
    expect(cssValue(primary, "background")).toBe("var(--accent)");
    expect(cssValue(primary, "color")).toBe("var(--accent-ink)");
  });

  it("选中页签有明确色底、实边、字重与内嵌标记（不只用颜色）", () => {
    const selectedTab = cssRule('.ui-tab[aria-pressed="true"]');
    expect(cssValue(selectedTab, "background")).toContain("var(--selected)");
    expect(cssValue(selectedTab, "border-color")).toContain("var(--accent-edge)");
    expect(cssValue(selectedTab, "box-shadow")).toContain("inset");
    expect(cssValue(selectedTab, "font-weight")).not.toBe("400");
  });

  it("焦点可见：键盘焦点使用独立焦点环", () => {
    const focus = cssRule(".ui-button:focus-visible");
    expect(cssValue(focus, "outline")).toContain("var(--focus-ring)");
    expect(cssValue(focus, "outline-offset")).not.toBe("0");
  });

  it("终止/失败按钮消费状态角色，不随交互强调换义", () => {
    const danger = cssRule(".ui-button--danger");
    expect(cssValue(danger, "color")).toBe("var(--status-danger)");
    expect(cssValue(danger, "background")).toContain("var(--danger-fill)");
    expect(cssValue(danger, "border-color")).toContain("var(--danger-edge)");
    expect(danger).not.toContain("var(--accent");
  });

  it("消息正文不铺玻璃；顶栏/输入区/浮层磨砂且有降透明与不支持 blur 的回退", () => {
    const message = cssRule(".message-body");
    expect(cssValue(message, "background")).toBe("transparent");
    expect(cssValue(message, "-webkit-backdrop-filter")).toBe("none");
    expect(cssValue(message, "backdrop-filter")).toBe("none");
    expect(message).not.toContain("var(--glass");

    for (const selector of [".frosted-bar", ".frosted-composer", ".frosted-overlay"]) {
      const rule = cssRule(selector);
      expect(cssValue(rule, "background"), `${selector} 应使用磨砂底色`).toContain("var(--glass");
      expect(cssValue(rule, "backdrop-filter"), `${selector} 应有磨砂`).toContain("blur(");
    }
  });

  it("磨砂回退块各自完整：不支持 blur 与降低透明度都必须不透明化并停用 blur", () => {
    for (const marker of [
      "@supports not ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px)))",
      "@media (prefers-reduced-transparency: reduce)",
    ]) {
      const block = cssAtRuleBlock(marker);
      expect(block.trim(), `${marker} 不得是空块`).not.toBe("");
      expect(block, `${marker} 缺少普通磨砂不透明化`).toContain("--glass: var(--surface-overlay)");
      expect(block, `${marker} 缺少强磨砂不透明化`).toContain(
        "--glass-strong: var(--surface-overlay)"
      );
      for (const selector of [".frosted-bar", ".frosted-composer", ".frosted-overlay"]) {
        expect(block, `${marker} 未覆盖 ${selector}`).toContain(selector);
      }
      expect(block, `${marker} 未停用 -webkit blur`).toMatch(/-webkit-backdrop-filter:\s*none/);
      expect(block, `${marker} 未停用标准 blur`).toMatch(/(?:^|\n)\s*backdrop-filter:\s*none;/);
    }
  });

  it("高对比偏好加强按钮描边与页签选中标记", () => {
    const block = cssAtRuleBlock("@media (prefers-contrast: more)");
    expect(block.trim(), "高对比块不得是空块").not.toBe("");
    expect(block).toContain("--stroke:");
    expect(block).toContain(".ui-button");
    expect(block).toMatch(/border-width:\s*2px/);
    expect(block).toContain('.ui-tab[aria-pressed="true"]');
    expect(block).toMatch(/box-shadow:\s*inset 0 -3px 0 var\(--accent\)/);
  });

  it("触屏指针下按钮与页签至少 44px 高", () => {
    // mobile.css 有多个 (pointer: coarse) 块（顶栏按钮在前），按内容定位到
    // 覆盖 .ui-button/.ui-tab 的那一块，不能依赖文件顺序。
    const block = cssAtRuleBlock("@media (pointer: coarse)", ".ui-button");
    expect(block).toContain(".ui-button");
    expect(block).toContain(".ui-tab");
    // UI-2（2026-12-02）：界面大小可缩到 90%，此时 2.75rem = 39.6px。
    // 用 max(44px, 2.75rem) 保证任意界面档位都不低于 44px 的触控起测值；
    // 界面放大（125%）时取较大值，控件只增不减。
    expect(block).toMatch(/min-height:\s*max\(\s*44px\s*,\s*2\.75rem\s*\)/);
  });
});

// ---------------------------------------------------------------------------
// daySkin / nightSkin 选择（走 theme.ts 真实公开入口）
// ---------------------------------------------------------------------------

describe("T01 昼夜皮肤选择", () => {
  const cfg: UiConfig = {
    daySkin: "lmist",
    nightSkin: "ndeep",
    font: "std",
    radius: 12,
    accent: "edge",
  };

  it("浅色应用 daySkin、深色应用 nightSkin", () => {
    applyUiConfig(cfg);
    expect(document.documentElement.dataset.skin).toBe("lmist");

    applyTheme("dark");
    expect(document.documentElement.dataset.skin).toBe("ndeep");
  });

  it("toggleTheme 后按新昼夜模式重选皮肤", () => {
    applyUiConfig(cfg);
    expect(document.documentElement.dataset.skin).toBe("lmist");

    expect(toggleTheme()).toBe("dark");
    expect(document.documentElement.dataset.skin).toBe("ndeep");

    expect(toggleTheme()).toBe("light");
    expect(document.documentElement.dataset.skin).toBe("lmist");
  });

  it("生产皮肤集合固定为既有六套（白天 3 + 夜间 3）", () => {
    expect(DAY_SKINS).toEqual(["lpaper", "lpure", "lmist"]);
    expect(NIGHT_SKINS).toEqual(["npaper", "npure", "ndeep"]);
    expect([...PRODUCTION_SKINS].sort()).toEqual(
      ["lpaper", "lpure", "lmist", "npaper", "npure", "ndeep"].sort()
    );

    const cssSkins = [...new Set([...css.matchAll(/\[data-skin="([^"]+)"\]/g)].map((m) => m[1]))];
    expect(cssSkins.sort()).toEqual(
      ["lmist", "lpure", "ndeep", "npure"].sort() // lpaper/npaper = :root/.dark 默认对
    );
  });
});

// ---------------------------------------------------------------------------
// 静态断言：无额外生产皮肤入口、无 DIY 强调色、开发样板不进生产入口
// ---------------------------------------------------------------------------

describe("T01 生产入口边界", () => {
  it("桌面远程端外观卡不写宿主，网页是唯一编辑入口（§11.1）", () => {
    const appearance = readFileSync(
      resolve(__dirname, "../../src/components/settings/RemoteAppearanceSection.tsx"),
      "utf8"
    );
    // 六皮肤键集仍由共享模块唯一承载（T07），且生产样式不挂 data-accent
    // （蓝/橙/石墨切换只留在 demo/开发样板）。
    const skinsSource = readFileSync(
      resolve(__dirname, "../../src/mobile/skin-swatches.ts"),
      "utf8"
    );
    const skinBlock = skinsSource.slice(skinsSource.indexOf("export const SKIN_SWATCHES"));
    // 顶层皮肤键缩进两格；皮肤字段缩进四格，不会混入
    const previewSkins = [...skinBlock.matchAll(/^ {2}([a-z]+): \{/gm)].map((m) => m[1]);
    expect(previewSkins.sort()).toEqual([...PRODUCTION_SKINS].sort());
    // 2026-12-02 UI-1：桌面远程端外观卡改为指引，不再读写 remote_ui_config，
    // 也不再内嵌一份皮肤键/点缀键表；旧 KV 只作网页首次初值（只读下发）。
    expect(appearance).not.toContain('"remote_ui_config"');
    expect(appearance).not.toContain("SKIN_SWATCHES");
    expect(appearance).not.toContain('const ACCENTS = ["edge", "top", "tint", "none"];');
    expect(css).not.toContain("data-accent");
  });

  it("共享皮肤色板六皮肤基色与 mobile.css 同源（含 lpure/npure 参考对）", () => {
    const skinsSource = readFileSync(
      resolve(__dirname, "../../src/mobile/skin-swatches.ts"),
      "utf8"
    );
    const skinBlock = skinsSource.slice(skinsSource.indexOf("export const SKIN_SWATCHES"));
    for (const skin of PRODUCTION_SKINS) {
      const start = skinBlock.indexOf(`  ${skin}: {`);
      expect(start, `桌面预览缺少 ${skin}`).toBeGreaterThan(-1);
      const one = skinBlock.slice(start, skinBlock.indexOf("\n  },", start));
      const preview: Record<string, string | undefined> = {
        "--pg": one.match(/pg:\s*"([^"]+)"/)?.[1],
        "--cbg": one.match(/cbg:\s*"([^"]+)"/)?.[1],
        "--cb": one.match(/cb:\s*"([^"]+)"/)?.[1],
        "--tx": one.match(/tx:\s*"([^"]+)"/)?.[1],
        "--mut": one.match(/mut:\s*"([^"]+)"/)?.[1],
        "--bub": one.match(/bub:\s*"([^"]+)"/)?.[1],
      };
      const palette = skinPalette(skin);
      for (const name of SKIN_BASE_VARS) {
        expect(normalizeHex(preview[name]), `${skin} ${name} 与 mobile.css 不一致`).toBe(
          normalizeHex(palette[name])
        );
      }
    }
  });

  it("生产移动入口不引用 dev 样板", () => {
    const main = readFileSync(resolve(__dirname, "../../src/mobile/main.tsx"), "utf8");
    const app = readFileSync(resolve(__dirname, "../../src/mobile/App.tsx"), "utf8");
    const html = readFileSync(resolve(__dirname, "../../mobile.html"), "utf8");
    for (const source of [main, app]) {
      expect(source).not.toMatch(/\/dev\//);
      expect(source).not.toContain("SurfaceExamples");
    }
    expect(html).toContain('src="/src/mobile/main.tsx"');
  });

  it("SurfaceExamples 只渲染生产导出的表面/控件类，不新增皮肤入口", async () => {
    const { default: SurfaceExamples } = await import("../../src/mobile/dev/SurfaceExamples");
    const markup = renderToStaticMarkup(createElement(SurfaceExamples));
    for (const className of [
      "surface-board",
      "surface-conversation",
      "surface-detail",
      "surface-overlay",
      "surface-tint",
      "frosted-bar",
      "frosted-composer",
      "frosted-overlay",
      "message-body",
      "ui-button",
      "ui-button--primary",
      "ui-button--danger",
      "ui-tab",
    ]) {
      expect(markup, `开发样板缺少生产类 ${className}`).toContain(className);
    }
    expect(markup).not.toContain("data-skin");
    expect(markup).not.toContain("data-font-theme");
  });
});
