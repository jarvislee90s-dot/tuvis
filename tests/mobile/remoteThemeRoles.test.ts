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
  applyUiConfig,
  toggleTheme,
  type UiConfig,
} from "@/mobile/theme";

const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");

/** 转义选择器/变量名里的正则元字符 */
function escapeRe(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** 取选择器对应的声明块（[^{}]* 允许选择器跨行，如 a,\nb {） */
function cssRule(selector: string): string {
  const re = new RegExp(`[^{}]*${escapeRe(selector)}[^{}]*\\{([\\s\\S]*?)\\}`);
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

beforeEach(() => {
  localStorage.clear();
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

    // 不可回退的磨砂不合格：降透明与 WebView 不支持 blur 时都要退回不透明浮层面
    const reduceIndex = css.indexOf("@media (prefers-reduced-transparency: reduce)");
    expect(reduceIndex, "缺少 prefers-reduced-transparency 回退").toBeGreaterThan(-1);
    const reduceTail = css.slice(reduceIndex);
    expect(reduceTail).toContain("--glass: var(--surface-overlay)");
    expect(reduceTail).toContain("--glass-strong: var(--surface-overlay)");
    expect(reduceTail).toContain("backdrop-filter: none");
    expect(css).toContain("@supports not");
    expect(css).toContain("--glass: var(--surface-overlay)");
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

    document.documentElement.classList.add("dark");
    applyUiConfig(cfg);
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
  it("桌面下发配置器仍只有六套皮肤，品牌点缀不含 DIY 强调色", () => {
    const appearance = readFileSync(
      resolve(__dirname, "../../src/components/settings/RemoteAppearanceSection.tsx"),
      "utf8"
    );
    const skinBlock = appearance.slice(
      appearance.indexOf("const SKINS"),
      appearance.indexOf("const FONTS")
    );
    // 顶层皮肤键缩进两格；皮肤字段缩进四格，不会混入
    const previewSkins = [...skinBlock.matchAll(/^ {2}([a-z]+): \{/gm)].map((m) => m[1]);
    expect(previewSkins.sort()).toEqual([...PRODUCTION_SKINS].sort());
    expect(appearance).toContain('"remote_ui_config"');
    expect(appearance).toContain('const ACCENTS = ["edge", "top", "tint", "none"];');
    // 生产样式不挂 data-accent（蓝/橙/石墨切换只留在 demo/开发样板）
    expect(css).not.toContain("data-accent");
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
