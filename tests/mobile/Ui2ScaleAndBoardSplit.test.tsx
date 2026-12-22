// UI-2（2026-12-02）：正文字号四档 + 界面大小百分比 + 甲栏拖动。
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md §11.2
// 与执行单 §2.1 UI-2。断言按「旧反例 → 新正例」成对写：
// - 旧反例 1：改阅读倍率把发送键一起放大（按钮在 data-font-scale 作用域内）；
// - 旧反例 2：界面倍率与阅读倍率叠乘，正文被乘两次；
// - 新正例：两套变量分离（--cb-font-scale 只喂正文，--cb-ui-scale 只喂控件）。
//
// jsdom 不做 CSS 布局：这里断言的是**计算样式里实际生效的 CSS 变量与声明**，
// 不假造像素结果（像素级验收留给真机/浏览器截图，见报告「未验证范围」）。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import fs from "node:fs";
import path from "node:path";
import App from "@/mobile/App";
import {
  DEFAULT_UI_SCALE,
  REMOTE_TEXT_SIZE_SCALE,
  REMOTE_TEXT_SIZES,
  REMOTE_UI_SCALES,
  applyRemoteUiScale,
  currentRemotePreferences,
  fontScaleFromTextSize,
  isRemoteUiScale,
  remotePreferencesKey,
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
  textSizeFromFontScale,
  updateRemotePreferences,
} from "@/mobile/remote-preferences";
import {
  BOARD_PANE_KEY_STEP,
  BOARD_PANE_MIN_WIDTH,
  BOARD_SPLIT_HANDLE_WIDTH,
  CONTENT_PANE_MIN_WIDTH,
  DEFAULT_LAYOUT_THRESHOLDS,
  DETAIL_SPLIT_HANDLE_WIDTH,
  boardPaneWidthRange,
  clampBoardPaneWidth,
  downgradeLayoutForSpace,
  layoutFits,
  layoutMinWidth,
  layoutOptions,
  layoutWithoutBoardWhenCramped,
  workspacePaneMetrics,
} from "@/mobile/workspace-layout";
import { DEFAULT_BOARD_VIEW, projectBoardView } from "@/mobile/board-view";
import SplitHandle from "@/mobile/SplitHandle";
import BoardSplitHandle from "@/mobile/BoardSplitHandle";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(() => {
  localStorage.clear();
  resetFirstSeenHostCacheForTests();
  setRemotePreferencesScope("test-reset");
  delete document.documentElement.dataset.uiScale;
  document.documentElement.style.fontSize = "";
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  delete document.documentElement.dataset.uiScale;
  document.documentElement.style.fontSize = "";
});

const CSS_PATH = path.resolve(import.meta.dirname, "../../src/mobile/mobile.css");
const CSS_TEXT = fs.readFileSync(CSS_PATH, "utf8");
/** 去掉注释，避免注释里的示例干扰选择器断言 */
const CSS_RULES = CSS_TEXT.replace(/\/\*[\s\S]*?\*\//g, "");

/** 取规则块正文：按完整选择器精确匹配（选择器列表逐项相等），可限定在某段 CSS 内。
 *  返回数组以覆盖同一选择器出现在多条规则里的情况（如 @media 内的分方向补丁）。 */
function cssRuleBodies(selector: string, source: string = CSS_RULES): string[] {
  const bodies: string[] = [];
  for (const match of source.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const selectors = (match[1] ?? "")
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean);
    if (selectors.includes(selector)) bodies.push(match[2] ?? "");
  }
  if (bodies.length === 0) throw new Error(`mobile.css 缺少规则：${selector}`);
  return bodies;
}

/** 取指定选择器的首条规则正文（选择器列表逐项精确匹配，不靠全表子串）。 */
function cssRuleBody(selector: string): string {
  return cssRuleBodies(selector)[0] ?? "";
}

// ============================================================
// 1. 存储模型：四档迁移 + 界面大小白名单
// ============================================================

describe("UI-2 存储：正文字号四档与界面大小", () => {
  it("四档与旧倍率一一对应（0.5/0.75/1/1.25 → 小/较小/标准/大）", () => {
    expect(REMOTE_TEXT_SIZES).toEqual(["small", "compact", "standard", "large"]);
    expect(REMOTE_TEXT_SIZE_SCALE).toEqual({
      small: 0.5,
      compact: 0.75,
      standard: 1,
      large: 1.25,
    });
    for (const scale of [0.5, 0.75, 1, 1.25] as const) {
      expect(fontScaleFromTextSize(textSizeFromFontScale(scale))).toBe(scale);
    }
    expect(textSizeFromFontScale(0.75)).toBe("compact");
  });

  it("S5：旧浏览器阅读记录不再充当主机快照；辅助偏好仍可读", () => {
    setRemotePreferencesScope("https://legacy.example");
    localStorage.setItem(
      remotePreferencesKey("https://legacy.example"),
      JSON.stringify({ version: 1, theme: "light", fontScale: 0.75, sound: true })
    );
    const prefs = currentRemotePreferences();
    expect(prefs.textSize).toBe("standard");
    expect(prefs.fontScale).toBe(1);
    expect(prefs.uiScale).toBe(100);
    // 辅助声音偏好不受外观快照重置影响。
    expect(prefs.sound).toBe(true);
  });

  it("S5：textSize/uiScale 本页立即生效，刷新/换 scope 后未保存改动丢弃", () => {
    setRemotePreferencesScope("https://roundtrip.example");
    updateRemotePreferences({ textSize: "large", uiScale: 125 });
    expect(currentRemotePreferences()).toMatchObject({
      textSize: "large",
      uiScale: 125,
      fontScale: 1.25,
    });
    setRemotePreferencesScope("test-reset");
    setRemotePreferencesScope("https://roundtrip.example");
    const prefs = currentRemotePreferences();
    expect(prefs.textSize).toBe("standard");
    expect(prefs.uiScale).toBe(100);
    expect(prefs.fontScale).toBe(1);
  });

  it("只给旧 fontScale 写入时反推档位（旧调用方兼容）", () => {
    setRemotePreferencesScope("https://old-api.example");
    updateRemotePreferences({ fontScale: 0.5 });
    expect(currentRemotePreferences().textSize).toBe("small");
    expect(currentRemotePreferences().fontScale).toBe(0.5);
  });

  it("S5：旧记录中的冲突外观字段均不恢复", () => {
    setRemotePreferencesScope("https://conflict.example");
    localStorage.setItem(
      remotePreferencesKey("https://conflict.example"),
      JSON.stringify({
        version: 1,
        theme: "light",
        textSize: "small",
        fontScale: 1.25,
        sound: true,
      })
    );
    const prefs = currentRemotePreferences();
    expect(prefs.textSize).toBe("standard");
    expect(prefs.fontScale).toBe(1);
  });

  it("uiScale 白名单：90/100/110/125 之外一律回落 100，不整条作废", () => {
    expect(REMOTE_UI_SCALES).toEqual([90, 100, 110, 125]);
    expect(DEFAULT_UI_SCALE).toBe(100);
    expect(isRemoteUiScale(3)).toBe(false);
    expect(isRemoteUiScale(500)).toBe(false);
    expect(isRemoteUiScale(90)).toBe(true);

    setRemotePreferencesScope("https://bad-scale.example");
    localStorage.setItem(
      remotePreferencesKey("https://bad-scale.example"),
      JSON.stringify({
        version: 1,
        theme: "light",
        textSize: "large",
        uiScale: 500,
        sound: false,
      })
    );
    const prefs = currentRemotePreferences();
    // 非法 uiScale 与旧阅读值均不恢复；声音辅助偏好照常生效。
    expect(prefs.uiScale).toBe(100);
    expect(prefs.textSize).toBe("standard");
    expect(prefs.theme).toBe("dark");
    expect(prefs.sound).toBe(false);
  });

  it("applyRemoteUiScale 只写 data-ui-scale；非法值按 100", () => {
    applyRemoteUiScale(125);
    expect(document.documentElement.dataset.uiScale).toBe("125");
    applyRemoteUiScale(3);
    expect(document.documentElement.dataset.uiScale).toBe("100");
  });
});

// ============================================================
// 2. 样式分离：正文只读 --cb-font-scale，界面只读 --cb-ui-scale
// ============================================================

describe("UI-2 样式：两套倍率不叠乘", () => {
  it("[data-font-scale] 的 --text-* 只用 px × --cb-font-scale", () => {
    const block = CSS_RULES.match(/\n\[data-font-scale\] \{([\s\S]*?)\n\}/);
    expect(block).not.toBeNull();
    const body = block?.[1] ?? "";
    expect(body).toContain("--text-sm: calc(14px * var(--cb-font-scale, 1))");
    // 阅读文字不得引用界面倍率（旧反例：界面 125% 时正文又乘一次）
    expect(body).not.toContain("--cb-ui-scale");
    expect(body).not.toContain("rem");
  });

  it("四档只写 --cb-font-scale，不再手抄 --text-* 数值", () => {
    for (const scale of ["0.5", "0.75", "1", "1.25"]) {
      const rule = CSS_RULES.match(
        new RegExp(`\\n\\[data-font-scale="${scale.replace(".", "\\.")}"\\] \\{([\\s\\S]*?)\\n\\}`)
      );
      expect(rule).not.toBeNull();
      expect(rule?.[1]).toContain(`--cb-font-scale: ${scale};`);
      expect(rule?.[1]).not.toContain("--text-sm");
    }
  });

  it("界面大小用 1rem 基准（系统大字与界面倍率相乘），不用 16px 硬基准", () => {
    const htmlRule = CSS_RULES.match(/\nhtml \{([\s\S]*?)\}/);
    expect(htmlRule).not.toBeNull();
    expect(htmlRule?.[1]).toContain("font-size: calc(1rem * var(--cb-ui-scale, 1))");
    expect(htmlRule?.[1]).not.toContain("16px");
    for (const scale of ["90", "100", "110", "125"]) {
      expect(CSS_RULES).toContain(`html[data-ui-scale="${scale}"]`);
    }
  });

  it("触控目标 44 CSS px 是绝对下限；粗指针命中区不改变视觉高度", () => {
    const coarseBlocks = [
      ...CSS_RULES.matchAll(/@media \(pointer: coarse\) \{([\s\S]*?)\n\}/g),
    ].map((match) => match[1] ?? "");
    expect(coarseBlocks.length).toBeGreaterThan(0);
    expect(coarseBlocks.some((block) => block.includes("min-height: max(44px, 2.75rem)"))).toBe(
      true
    );
    // 发送键：仅向下扩命中区（所有指针类型），不改变 32px 视觉高度/布局
    expect(CSS_RULES).toContain(".composer-primary::after");
    expect(CSS_RULES).toContain("bottom: -0.75rem");
    // 甲右缘：命中区向两侧扩 1.25rem，网格占位仍是 w-1.5（0.375rem）
    expect(
      coarseBlocks.some((block) =>
        block.includes('.pane-split-handle[aria-orientation="vertical"]::before')
      )
    ).toBe(true);
    expect(CSS_RULES).toContain("inset-inline: -1.25rem");
    // 横向分隔条（乙丙上下预览/换位）命中区上下各扩 1.25rem
    expect(
      coarseBlocks.some((block) =>
        block.includes('.pane-split-handle[aria-orientation="horizontal"]::before')
      )
    ).toBe(true);
    expect(CSS_RULES).toContain("inset-block: -1.25rem");
  });

  it("控件外壳按 rem 随界面档增长：按钮/页签不用固定 px 卡住，顶栏高度有 48px 下限", () => {
    const button = CSS_RULES.match(/\n\.ui-button \{([\s\S]*?)\n\}/)?.[1] ?? "";
    const tab = CSS_RULES.match(/\n\.ui-tab \{([\s\S]*?)\n\}/)?.[1] ?? "";
    for (const block of [button, tab]) {
      expect(block).toContain("min-height: 2rem");
      expect(block).toContain("font-size: 0.75rem");
      // 固定 px 不能成为控件外壳的唯一尺寸来源（否则 125% 档外壳不增长）
      expect(block).not.toMatch(/min-height: \d+px/);
      expect(block).not.toMatch(/font-size: \d+px/);
    }
    expect(CSS_RULES).toContain("--workspace-bar-h: max(48px, 3rem)");
  });

  it("正文作用域不出现界面倍率变量，界面控件不挂 data-font-scale（互不污染）", () => {
    // send 键在 composer 内、不在 data-font-scale 作用域：改阅读档不动按钮
    const primaryAction = fs.readFileSync(
      path.resolve(import.meta.dirname, "../../src/mobile/ComposerPrimaryAction.tsx"),
      "utf8"
    );
    expect(primaryAction).not.toContain("data-font-scale");
    expect(primaryAction).not.toContain("--cb-font-scale");
    expect(primaryAction).not.toContain("--cb-ui-scale");
  });
});

// ============================================================
// 3. 看板投影：时间/项目/状态 × 完整/紧凑 独立；默认时间+完整；置顶优先；全路径分组
// ============================================================

function boardSession(
  id: string,
  projectPath: string,
  projectName: string,
  lastActivityAt: string,
  overrides: Partial<Session> = {}
): Session {
  return {
    id,
    agentType: "claude",
    projectName,
    projectPath,
    title: `${projectName}-${id}`,
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt,
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

describe("UI-2 看板：排序/密度独立、置顶优先、真实全路径分组", () => {
  const labels = { ungrouped: "未归类" };
  // B 是置顶；其余非置顶：C(11:00) > A(10:00) > E(08:00) > D(07:00 无路径)
  const A = boardSession("a", "/work/alpha", "alpha", "2026-12-02T10:00:00Z", {
    status: "waiting",
  });
  const B = boardSession("b", "/work/alpha", "alpha", "2026-12-02T12:00:00Z");
  const C = boardSession("c", "/work/beta", "beta", "2026-12-02T11:00:00Z");
  const D = boardSession("d", "", "orphan", "2026-12-02T07:00:00Z");
  // 同名不同目录：与 /work/alpha 分组独立
  const E = boardSession("e", "/other/alpha", "alpha", "2026-12-02T08:00:00Z");
  const sessions = [A, B, C, D, E];
  const pinned = { "claude:b": Date.parse("2026-12-02T13:00:00Z") };

  it("默认时间 + 完整；置顶优先，非置顶严格按最近活动倒序", () => {
    expect(DEFAULT_BOARD_VIEW).toEqual({ sort: "time", density: "full" });
    const view = projectBoardView(sessions, DEFAULT_BOARD_VIEW, labels, { pinned });
    expect(view.sort).toBe("time");
    expect(view.density).toBe("full");
    // 置顶区只出现一次，且不再进入主体
    expect(view.pinned?.sessions.map((s) => s.id)).toEqual(["b"]);
    expect(view.sections[0].sessions.map((s) => s.id)).toEqual(["c", "a", "e", "d"]);
    expect(view.sessionCount).toBe(5);
  });

  it("排序与密度两项独立：切密度不改排序结果，切排序不改密度", () => {
    const compactTime = projectBoardView(sessions, { sort: "time", density: "compact" }, labels, {
      pinned,
    });
    expect(compactTime.density).toBe("compact");
    expect(compactTime.sections[0].sessions.map((s) => s.id)).toEqual(["c", "a", "e", "d"]);

    const compactStatus = projectBoardView(
      sessions,
      { sort: "status", density: "compact" },
      labels,
      { pinned }
    );
    expect(compactStatus.density).toBe("compact");
    // 状态排序：等待 A 在运行/空闲之前；同级按最近活动倒序
    expect(compactStatus.sections[0].sessions.map((s) => s.id)).toEqual(["a", "c", "e", "d"]);
  });

  it("项目排序按真实完整路径分组：同名不同目录分开，组间/组内按最近活动降序", () => {
    const view = projectBoardView(sessions, { sort: "project", density: "full" }, labels, {
      pinned,
    });
    expect(view.sections.map((section) => section.projectPath)).toEqual([
      "/work/beta",
      "/work/alpha",
      "/other/alpha",
      null,
    ]);
    // 同名 alpha 两组都标 labelCollision，渲染层补完整路径
    const alphas = view.sections.filter((section) => section.label === "alpha");
    expect(alphas).toHaveLength(2);
    expect(alphas.every((section) => section.labelCollision)).toBe(true);
    // 组内仍按最近活动倒序（与当前排序无关）
    const alphaWork = view.sections.find((section) => section.projectPath === "/work/alpha");
    expect(alphaWork?.sessions.map((s) => s.id)).toEqual(["a"]);
    // 置顶的 B 从 /work/alpha 组抽出，置顶区优先且不重复
    expect(view.pinned?.sessions.map((s) => s.id)).toEqual(["b"]);
    expect(view.sessionCount).toBe(5);
  });
});

// ============================================================
// 4. 甲栏分隔条纯逻辑：容器宽度 → 限幅/降档
// ============================================================

describe("UI-2 甲栏分隔条：甲乙丙各自最低宽、实际分隔条与降档", () => {
  it("标准界面：甲 20rem=320、乙/丙各 27rem=432；两根分隔条均 0.375rem=6", () => {
    const metrics = workspacePaneMetrics(16);
    expect(metrics).toMatchObject({
      rootFontPx: 16,
      boardPaneMin: BOARD_PANE_MIN_WIDTH,
      conversationPaneMin: CONTENT_PANE_MIN_WIDTH,
      detailPaneMin: CONTENT_PANE_MIN_WIDTH,
      boardHandle: BOARD_SPLIT_HANDLE_WIDTH,
      detailHandle: DETAIL_SPLIT_HANDLE_WIDTH,
      boardPaneMax: 560,
      keyStep: BOARD_PANE_KEY_STEP,
    });
    // 两根分隔条统一为 6px（A3）
    expect(BOARD_SPLIT_HANDLE_WIDTH).toBe(DETAIL_SPLIT_HANDLE_WIDTH);
    expect(BOARD_SPLIT_HANDLE_WIDTH).toBe(6);
    // 各栏分别计入，不是只保乙丙合计
    expect(layoutMinWidth("ab", metrics)).toBe(320 + 6 + 432);
    expect(layoutMinWidth("bc", metrics)).toBe(432 + 6 + 432);
    expect(layoutMinWidth("abc", metrics)).toBe(320 + 6 + 432 + 6 + 432);
    // 与原型档位阈值同源：双栏 870 ≤ 880，三栏 1196 ≤ 1200
    expect(layoutMinWidth("bc", metrics)).toBeLessThanOrEqual(DEFAULT_LAYOUT_THRESHOLDS.twoPane);
    expect(layoutMinWidth("abc", metrics)).toBeLessThanOrEqual(DEFAULT_LAYOUT_THRESHOLDS.threePane);
  });

  it("界面 125%（实际根字号 20px）：最低宽/分隔条/上限/步长随百分比增长，不用固定 6px", () => {
    const metrics = workspacePaneMetrics(20);
    expect(metrics).toMatchObject({
      rootFontPx: 20,
      boardPaneMin: 400,
      conversationPaneMin: 540,
      detailPaneMin: 540,
      boardHandle: 7.5,
      detailHandle: 7.5,
      boardPaneMax: 700,
      keyStep: 30,
    });
    // 固定 6px 的反例：若仍按 6 算会少算 1.5px 甲分隔条与 1.5px 内部分隔条
    expect(metrics.boardHandle).not.toBe(BOARD_SPLIT_HANDLE_WIDTH);
    expect(metrics.detailHandle).not.toBe(DETAIL_SPLIT_HANDLE_WIDTH);
    expect(layoutMinWidth("abc", metrics)).toBe(400 + 7.5 + 540 + 7.5 + 540);
  });

  it("空间不足 → draggable=false（上层必须降档，不假装甲=最低宽）", () => {
    // 三栏需 320 + 6 + 432 + 6 + 432 = 1196；1195 就放不下
    expect(boardPaneWidthRange(1195, 3).draggable).toBe(false);
    expect(clampBoardPaneWidth(320, 1195, 3)).toBe(0);
    // 刚好 1196 可拖，且 max = 1196 − (432 + 6 + 432) − 6 = 320（乙丙各恰好保最低宽）
    const exact = boardPaneWidthRange(1196, 3);
    expect(exact.draggable).toBe(true);
    expect(exact).toMatchObject({ min: 320, max: 320 });
    // 双栏（甲乙）只需甲 + 乙：758 起可拖
    expect(boardPaneWidthRange(757, 2).draggable).toBe(false);
    expect(boardPaneWidthRange(758, 2).draggable).toBe(true);
  });

  it("宽容器：甲上限不超过 35rem，乙与丙各自始终保留最低宽", () => {
    const metrics = workspacePaneMetrics(16);
    const wide = boardPaneWidthRange(1400, 3, metrics);
    expect(wide.draggable).toBe(true);
    expect(wide.max).toBe(Math.min(560, 1400 - (432 + 6 + 432) - 6));
    expect(clampBoardPaneWidth(9999, 1400, 3, metrics)).toBe(wide.max);
    expect(clampBoardPaneWidth(-100, 1400, 3, metrics)).toBe(320);
    // 两端可用性：拖到 max 后乙/丙各自最低宽仍满足；拖到 min 甲自身最低宽仍满足
    const atMax = clampBoardPaneWidth(9999, 1400, 3, metrics);
    expect(
      atMax +
        metrics.boardHandle +
        metrics.conversationPaneMin +
        metrics.detailHandle +
        metrics.detailPaneMin
    ).toBeLessThanOrEqual(1400);
    expect(clampBoardPaneWidth(-100, 1400, 3, metrics)).toBeGreaterThanOrEqual(
      metrics.boardPaneMin
    );
  });

  it("界面 125% 下三栏限幅按实际尺寸增长：1440 关节不可拖、1600 可拖", () => {
    const metrics = workspacePaneMetrics(20);
    // 400 + 7.5 + 540 + 7.5 + 540 = 1495；1440 放不下
    expect(boardPaneWidthRange(1440, 3, metrics).draggable).toBe(false);
    expect(clampBoardPaneWidth(400, 1440, 3, metrics)).toBe(0);
    const wide = boardPaneWidthRange(1600, 3, metrics);
    expect(wide.draggable).toBe(true);
    expect(wide.max).toBe(Math.min(700, 1600 - (540 + 7.5 + 540) - 7.5));
  });

  it("0 / 非有限宽度不产生可拖区间（隐藏容器不误判）", () => {
    expect(boardPaneWidthRange(0, 2).draggable).toBe(false);
    expect(boardPaneWidthRange(Number.NaN, 2).draggable).toBe(false);
    expect(boardPaneWidthRange(-10, 2).draggable).toBe(false);
  });

  it("自动降档链：甲乙丙→乙丙→乙（含 125% 下同档降级），单栏组合原样", () => {
    const standard = workspacePaneMetrics(16);
    expect(downgradeLayoutForSpace("abc", 1400, standard)).toBe("abc");
    expect(downgradeLayoutForSpace("abc", 1195, standard)).toBe("bc");
    expect(downgradeLayoutForSpace("abc", 869, standard)).toBe("b");
    expect(downgradeLayoutForSpace("ab", 757, standard)).toBe("b");
    expect(downgradeLayoutForSpace("ab", 758, standard)).toBe("ab");
    expect(downgradeLayoutForSpace("bc", 869, standard)).toBe("b");
    expect(downgradeLayoutForSpace("bc", 870, standard)).toBe("bc");
    for (const single of ["a", "b", "c"] as const) {
      expect(downgradeLayoutForSpace(single, 320, standard)).toBe(single);
    }

    // 界面 125%：三栏档（tier 仍为 3）在 1440 放不下 → 乙丙；1087 连乙丙也放不下 → 乙
    const scaled = workspacePaneMetrics(20);
    expect(layoutFits("abc", 1440, scaled)).toBe(false);
    expect(layoutFits("bc", 1440, scaled)).toBe(true);
    expect(downgradeLayoutForSpace("abc", 1440, scaled)).toBe("bc");
    expect(downgradeLayoutForSpace("abc", 1087, scaled)).toBe("b");
    expect(downgradeLayoutForSpace("abc", 1088, scaled)).toBe("bc");
  });

  it("布局菜单按容器实测宽判定：125% 下三栏项禁用并给三栏空间原因", () => {
    const scaled = workspacePaneMetrics(20);
    const wide = layoutOptions(3, true, { containerWidth: 1440, metrics: scaled });
    expect(wide.find((item) => item.layout === "abc")).toMatchObject({
      available: false,
      reason: "needs-three-pane",
    });
    expect(wide.find((item) => item.layout === "ab")).toMatchObject({ available: true });
    expect(wide.find((item) => item.layout === "bc")).toMatchObject({ available: true });
    expect(wide.find((item) => item.layout === "c")).toMatchObject({ available: true });

    const tighter = layoutOptions(3, true, { containerWidth: 1080, metrics: scaled });
    expect(tighter.find((item) => item.layout === "bc")).toMatchObject({
      available: false,
      reason: "needs-two-pane",
    });
    expect(tighter.find((item) => item.layout === "ab")).toMatchObject({ available: true });
    // 不传 fit 时保持原档位语义（纯逻辑单测与旧调用方兼容）
    expect(layoutOptions(3, true).find((item) => item.layout === "abc")).toMatchObject({
      available: true,
    });
  });

  it("键盘步长按根字号缩放且有限正值（方向键可微调）", () => {
    expect(workspacePaneMetrics(16).keyStep).toBeGreaterThan(0);
    expect(workspacePaneMetrics(16).keyStep).toBeLessThanOrEqual(64);
    expect(workspacePaneMetrics(20).keyStep).toBe(workspacePaneMetrics(16).keyStep * (20 / 16));
  });

  it("降档布尔入口保留兼容：甲乙→乙、甲乙丙→乙丙，其余原样", () => {
    expect(layoutWithoutBoardWhenCramped("ab", false)).toBe("b");
    expect(layoutWithoutBoardWhenCramped("abc", false)).toBe("bc");
    expect(layoutWithoutBoardWhenCramped("a", false)).toBe("a");
    expect(layoutWithoutBoardWhenCramped("bc", false)).toBe("bc");
    expect(layoutWithoutBoardWhenCramped("ab", true)).toBe("ab");
  });
});

// ============================================================
// 3b. 乙丙内部分隔条：工作区外壳按乙/丙各自最低宽修正默认比例
// ============================================================

describe("UI-2 乙丙内部分隔条：各自最低宽修正", () => {
  function workspaceContainer(width: number): HTMLElement {
    const container = document.createElement("div");
    container.setAttribute("data-testid", "workspace-panes");
    container.getBoundingClientRect = () =>
      ({
        width,
        height: 600,
        top: 0,
        left: 0,
        right: width,
        bottom: 600,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    return container;
  }

  it("外壳恰好 870（1200 三栏）：50/50 会被修正为 432 : 6 : 432，乙不再低于最低宽", () => {
    const container = workspaceContainer(870);
    const onRatioChange = vi.fn();
    const ref = { current: container } as React.RefObject<HTMLElement | null>;
    render(
      <SplitHandle
        orientation="horizontal"
        ratio={0.5}
        onRatioChange={onRatioChange}
        containerRef={ref}
      />
    );
    expect(onRatioChange).toHaveBeenCalledTimes(1);
    expect(onRatioChange.mock.calls[0][0]).toBeCloseTo(432 / 870, 5);
    // 修正后两侧：丙 = 870 × ratio = 432；乙 = 870 − 6 − 432 = 432
    expect(870 * onRatioChange.mock.calls[0][0]).toBeCloseTo(432, 5);
  });

  it("界面 125%（根字号 20px）：同一比例按 540 + 7.5 + 540 修正", () => {
    document.documentElement.style.fontSize = "20px";
    const container = workspaceContainer(540 + 7.5 + 540);
    const onRatioChange = vi.fn();
    const ref = { current: container } as React.RefObject<HTMLElement | null>;
    render(
      <SplitHandle
        orientation="horizontal"
        ratio={0.5}
        onRatioChange={onRatioChange}
        containerRef={ref}
      />
    );
    expect(onRatioChange).toHaveBeenCalledTimes(1);
    expect(onRatioChange.mock.calls[0][0]).toBeCloseTo(540 / 1087.5, 5);
  });

  it("空间充足或非工作区容器（预览分屏）：默认 50% 不被改写", () => {
    const wide = workspaceContainer(1440);
    const wideSpy = vi.fn();
    const wideRef = { current: wide } as React.RefObject<HTMLElement | null>;
    const first = render(
      <SplitHandle
        orientation="horizontal"
        ratio={0.5}
        onRatioChange={wideSpy}
        containerRef={wideRef}
      />
    );
    expect(wideSpy).not.toHaveBeenCalled();
    first.unmount();

    // 预览分屏容器不带 workspace-panes 标识：仍按 15%–85% 比例下限
    const preview = document.createElement("div");
    preview.getBoundingClientRect = () =>
      ({
        width: 200,
        height: 600,
        top: 0,
        left: 0,
        right: 200,
        bottom: 600,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    const previewSpy = vi.fn();
    const previewRef = { current: preview } as React.RefObject<HTMLElement | null>;
    render(
      <SplitHandle
        orientation="horizontal"
        ratio={0.5}
        onRatioChange={previewSpy}
        containerRef={previewRef}
      />
    );
    expect(previewSpy).not.toHaveBeenCalled();
  });
});

// ============================================================
// 3c. A3 分隔条统一视觉：中性细线、无常态蓝色抓手/到限横杠
// ============================================================

describe("A3 分隔条统一视觉", () => {
  const noop = () => {};
  const ref = { current: null } as React.RefObject<HTMLElement | null>;

  it("默认：甲｜乙挂共享类 + 居中中性细线，data 状态为可调且未到限", () => {
    render(
      <BoardSplitHandle width={400} min={320} max={520} onWidthChange={noop} containerRef={ref} />
    );
    const handle = screen.getByTestId("board-split-handle");
    expect(handle.getAttribute("data-range")).toBe("adjustable");
    expect(handle.getAttribute("data-at-min")).toBe("false");
    expect(handle.getAttribute("data-at-max")).toBe("false");
    expect(handle.hasAttribute("aria-disabled")).toBe(false);
    // 完整类名（不是子串）：共享类 + 竖向分隔占位 w-1.5，旧 w-2/旧底色类已移除
    const classes = handle.className.split(/\s+/);
    expect(classes).toContain("pane-split-handle");
    expect(classes).toContain("w-1.5");
    expect(classes).not.toContain("w-2");
    expect(classes).not.toContain("bg-[var(--stroke)]");

    // 根规则：透明承载面 + z-index 防命中区被邻栏盖住
    const root = cssRuleBody(".pane-split-handle");
    expect(root).toContain("position: relative");
    expect(root).toContain("z-index: 1");
    expect(root).toContain("background: transparent");
    expect(root).toContain("border: 0");

    // 细线：居中、1px 中性 --stroke（竖线/横线按方向各 1px），不用强调色
    const line = cssRuleBody(".pane-split-handle::after");
    expect(line).toContain("top: 50%");
    expect(line).toContain("left: 50%");
    expect(line).toContain("transform: translate(-50%, -50%)");
    expect(line).toContain("background: var(--stroke)");
    expect(line).not.toContain("var(--accent)");
    expect(cssRuleBody('.pane-split-handle[aria-orientation="vertical"]::after')).toMatch(
      /width:\s*1px/
    );
    expect(cssRuleBody('.pane-split-handle[aria-orientation="horizontal"]::after')).toMatch(
      /height:\s*1px/
    );

    // hover / 键盘聚焦：平滑加深到中性 --mut，不得回退到强调色
    for (const selector of [
      ".pane-split-handle:hover::after",
      ".pane-split-handle:focus-visible::after",
    ]) {
      const bodies = cssRuleBodies(selector);
      expect(bodies.some((body) => body.includes("background: var(--mut)"))).toBe(true);
      expect(bodies.every((body) => !body.includes("var(--accent)"))).toBe(true);
    }
    expect(cssRuleBody(".pane-split-handle:focus-visible")).toContain(
      "outline: 2px solid var(--focus-ring)"
    );

    // 旧蓝抓手/到限蓝横杠规则不存在；data-at-min/max 只作行为钩子（属性断言见下一用例）
    expect(CSS_RULES).not.toContain(".board-split-handle");
    expect(CSS_RULES).not.toContain('[data-at-min="true"]::after');
    expect(CSS_RULES).not.toContain('[data-at-max="true"]::after');
  });

  it("乙｜丙 SplitHandle 两个方向都挂共享类，方向占位类与 aria-orientation 一致", () => {
    const first = render(
      <SplitHandle orientation="horizontal" ratio={0.5} onRatioChange={noop} containerRef={ref} />
    );
    let handle = screen.getByTestId("split-handle");
    let classes = handle.className.split(/\s+/);
    // 横向分屏的乙｜丙是竖向分隔条 → aria-orientation=vertical + w-1.5
    expect(handle.getAttribute("aria-orientation")).toBe("vertical");
    expect(classes).toContain("pane-split-handle");
    expect(classes).toContain("w-1.5");
    expect(classes).not.toContain("h-1.5");
    expect(classes).toContain("cursor-col-resize");
    expect(classes).not.toContain("cursor-row-resize");
    first.unmount();

    render(
      <SplitHandle orientation="vertical" ratio={0.5} onRatioChange={noop} containerRef={ref} />
    );
    handle = screen.getByTestId("split-handle");
    classes = handle.className.split(/\s+/);
    // 纵向分屏的乙｜丙是横向分隔条 → aria-orientation=horizontal + h-1.5
    expect(handle.getAttribute("aria-orientation")).toBe("horizontal");
    expect(classes).toContain("pane-split-handle");
    expect(classes).toContain("h-1.5");
    expect(classes).not.toContain("w-1.5");
    expect(classes).toContain("cursor-row-resize");
    expect(classes).not.toContain("cursor-col-resize");
  });

  it("粗指针命中区按方向扩展：竖向分隔左右 1.25rem、横向分隔上下 1.25rem", () => {
    const coarseBlocks = [
      ...CSS_RULES.matchAll(/@media \(pointer: coarse\) \{([\s\S]*?)\n\}/g),
    ].map((match) => match[1] ?? "");
    const paneCoarse = coarseBlocks.find((block) => block.includes(".pane-split-handle"));
    if (paneCoarse === undefined) throw new Error("mobile.css 缺少 pane-split-handle 粗指针块");

    const verticalRule = '.pane-split-handle[aria-orientation="vertical"]::before';
    const verticalBodies = cssRuleBodies(verticalRule, paneCoarse);
    expect(verticalBodies.some((body) => body.includes("inset-inline: -1.25rem"))).toBe(true);
    expect(verticalBodies.some((body) => body.includes("inset-block: -1.25rem"))).toBe(false);

    const horizontalRule = '.pane-split-handle[aria-orientation="horizontal"]::before';
    const horizontalBodies = cssRuleBodies(horizontalRule, paneCoarse);
    expect(horizontalBodies.some((body) => body.includes("inset-block: -1.25rem"))).toBe(true);
    expect(horizontalBodies.some((body) => body.includes("inset-inline: -1.25rem"))).toBe(false);
  });

  it("单向到限：data-at-min/max 仍作为行为钩子分别标记，聚焦与到限不是同一信号", () => {
    const first = render(
      <BoardSplitHandle width={320} min={320} max={520} onWidthChange={noop} containerRef={ref} />
    );
    let handle = screen.getByTestId("board-split-handle");
    expect(handle.getAttribute("data-at-min")).toBe("true");
    expect(handle.getAttribute("data-at-max")).toBe("false");
    expect(handle.getAttribute("data-range")).toBe("adjustable");
    first.unmount();

    render(
      <BoardSplitHandle width={520} min={320} max={520} onWidthChange={noop} containerRef={ref} />
    );
    handle = screen.getByTestId("board-split-handle");
    expect(handle.getAttribute("data-at-min")).toBe("false");
    expect(handle.getAttribute("data-at-max")).toBe("true");
  });

  it("无可调范围：data-range=none + aria-disabled，样式与可调态不同", () => {
    render(
      <BoardSplitHandle width={400} min={400} max={400} onWidthChange={noop} containerRef={ref} />
    );
    const handle = screen.getByTestId("board-split-handle");
    expect(handle.getAttribute("data-range")).toBe("none");
    expect(handle.getAttribute("aria-disabled")).toBe("true");
    // 无调节用 default 光标 + 淡虚线短条；到限态不再有独立强调色横杠
    expect(cssRuleBody('.pane-split-handle[data-range="none"]')).toContain("cursor: default");
    const noneLine = cssRuleBody('.pane-split-handle[data-range="none"]::after');
    expect(noneLine).toContain("border-inline: 1px dashed var(--mut)");
    expect(noneLine).toContain("background: transparent");
    expect(noneLine).toContain("opacity: 0.55");
    expect(noneLine).not.toContain("var(--accent)");
  });
});

// ============================================================
// 4. App 集成：改阅读档不动发送键；界面 125% 正文不二次乘
// ============================================================

const HOST = "ui2-test-host";

const SESSION = {
  id: "sess-ui2",
  agentType: "claude",
  projectName: "proj-ui2",
  projectPath: "/tmp/proj-ui2",
  title: "UI-2",
  gitBranch: null,
  githubUrl: null,
  status: "processing",
  lastMessage: null,
  lastMessageRole: null,
  lastActivityAt: "2026-12-02T00:00:00Z",
  pid: 1,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "cli",
  jumpSupported: false,
  unread: false,
} as const;

function okJson(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

function sessionsPayload(): unknown {
  return { hostId: HOST, sessions: [SESSION], totalCount: 1, waitingCount: 0 };
}

function installSse(snapshot: unknown): void {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

function installFetch(options: { subagents?: boolean } = {}): void {
  const handled: string[] = [];
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = new URL(
      typeof input === "string" ? input : input.toString(),
      "https://ui2.example"
    );
    handled.push(url.pathname);
    if (url.pathname === "/m/api/v1/pair/status") {
      return okJson({ paired: true, approved: true, hostId: HOST });
    }
    if (url.pathname === "/m/api/v1/host") {
      return okJson({
        host: { hostId: HOST, name: "UI2-Mac", platform: "macos", version: "0.4.1" },
        enabledTools: ["claude"],
        installedTools: ["claude"],
      });
    }
    if (url.pathname === "/m/api/v1/sessions") return okJson(sessionsPayload());
    if (url.pathname.endsWith("/session-messages/guarded")) {
      return okJson({
        hostId: HOST,
        messages: [
          { seq: 0, role: "user", kind: "user", content: "问题", ts: 1, collapsed: false },
          {
            seq: 1,
            role: "assistant",
            kind: "assistant",
            content: "回答",
            ts: 2,
            collapsed: false,
          },
          {
            seq: 2,
            role: "assistant",
            kind: "assistant",
            content: "文件：[报告](/work/tuvis-measure-alpha/README.md)",
            ts: 3,
            collapsed: false,
          },
        ],
        truncated: false,
      });
    }
    if (url.pathname.endsWith("/session-files/guarded")) {
      return okJson({ hostId: HOST, files: [], truncated: false });
    }
    if (url.pathname.endsWith("/file")) {
      return okJson({ content: "文件内容", mime: "text/plain" });
    }
    if (url.pathname.endsWith("/session-subagents")) {
      return okJson({
        subagents: options.subagents
          ? [
              {
                id: "sub-1",
                name: "测量子代理",
                description: "用于详情入口测量",
                spawnTs: "2026-12-02T00:00:00Z",
                tokens: { input: 10, cacheRead: 0, cacheCreation: 0, output: 20 },
                status: "running",
                endTs: null,
              },
            ]
          : [],
      });
    }
    if (url.pathname.endsWith("/session-subagent-messages")) {
      return okJson({ messages: [], truncated: false, supported: true });
    }
    if (url.pathname.endsWith("/session-send-info")) {
      return okJson({ injectable: true, channels: ["tmux"], visibility: "realtime" });
    }
    if (url.pathname.endsWith("/session-question"))
      return okJson({ available: false, questions: [] });
    if (url.pathname.endsWith("/session-approve-options")) {
      return okJson({
        available: false,
        options: [],
        verifiedWith: "test",
        currentVersion: null,
        drift: false,
      });
    }
    if (url.pathname.endsWith("/channel")) return okJson({ via: "direct", limited: false });
    if (url.pathname.endsWith("/sessions-archived")) return okJson({ archived: [], projects: [] });
    throw new Error(`unexpected fetch: ${url.pathname}`);
  }) as typeof fetch;
}

function setViewportWidth(width: number): void {
  Object.defineProperty(window, "innerWidth", { configurable: true, writable: true, value: width });
  act(() => {
    window.dispatchEvent(new Event("resize"));
  });
}

function openSession(): void {
  const card = screen.getByText("proj-ui2").closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

describe("UI-2 App 集成：两套大小与发送键稳定性", () => {
  beforeEach(() => {
    installSse(sessionsPayload());
    installFetch();
    setViewportWidth(1400);
  });

  it("改阅读档 标准→大：正文 data-font-scale 变化，发送键无 data-font-scale 且尺寸类不变", async () => {
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByText("回答")).toBeTruthy();

    const messageArea = screen.getByTestId("message-area");
    expect(messageArea.getAttribute("data-font-scale")).toBe("1");

    // 输入草稿让发送键可用
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "草稿" } });
    const send = screen.getByTestId("composer-send");
    // 旧反例防线：发送键不得位于 data-font-scale 作用域内
    expect(send.closest("[data-font-scale]")).toBeNull();
    const sendClassBefore = send.className;

    // 字号统一归远程设置（顶栏不再有重复的 ⋯ 入口）
    fireEvent.click(screen.getByTestId("settings-open"));
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1.25");

    // 新正例：按钮结构/类与尺寸来源未变（仍无阅读倍率作用域）
    const sendAfter = screen.getByTestId("composer-send");
    expect(sendAfter.closest("[data-font-scale]")).toBeNull();
    expect(sendAfter.className).toBe(sendClassBefore);
  });

  it("界面 125%：根元素 data-ui-scale=125，正文 data-font-scale 仍只含阅读倍率", async () => {
    // jsdom 不加载真实 CSS 文件：把 mobile.css 里的两套大小规则注入 CSSOM，
    // 用 getComputedStyle 验证「变量接线」而非像素结果。
    const style = document.createElement("style");
    style.textContent = [
      ...CSS_RULES.matchAll(/\n(\[data-font-scale(?:="[\d.]+")?\] \{[\s\S]*?\n\})/g),
    ]
      .map((m) => m[1])
      .join("\n");
    document.head.appendChild(style);
    try {
      render(<App />);
      expect(await screen.findByText("proj-ui2")).toBeTruthy();
      openSession();
      expect(await screen.findByText("回答")).toBeTruthy();

      updateRemotePreferences({ textSize: "large", uiScale: 125 });
      await waitFor(() => expect(document.documentElement.dataset.uiScale).toBe("125"));

      // 旧反例防线：正文倍率没有被界面倍率乘一次（1.25 而非 1.25×1.25）
      const messageArea = screen.getByTestId("message-area");
      expect(messageArea.getAttribute("data-font-scale")).toBe("1.25");
      const ownScale = getComputedStyle(messageArea).getPropertyValue("--cb-font-scale").trim();
      expect(ownScale).toBe("1.25");
      // 正文 --text-* 派生只读 --cb-font-scale（px 基准），不读 --cb-ui-scale
      const textSm = getComputedStyle(messageArea).getPropertyValue("--text-sm").trim();
      expect(textSm).toContain("--cb-font-scale");
      expect(textSm).not.toContain("--cb-ui-scale");
      // 界面倍率的来源只有 html[data-ui-scale]，与正文作用域不重叠
      expect(CSS_RULES).toContain('html[data-ui-scale="125"] {\n  --cb-ui-scale: 1.25;');
    } finally {
      style.remove();
    }
  });

  it("界面最大档仍可恢复 100%（不会卡在 125%）", async () => {
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    updateRemotePreferences({ uiScale: 125 });
    await waitFor(() => expect(document.documentElement.dataset.uiScale).toBe("125"));
    updateRemotePreferences({ uiScale: 100 });
    await waitFor(() => expect(document.documentElement.dataset.uiScale).toBe("100"));
    expect(currentRemotePreferences().uiScale).toBe(100);
  });
});

// ============================================================
// 5. App 集成：320 / 360 / 390 CSS px 容器降档 + 甲栏拖动 + 键盘
// ============================================================

/** 可控 ResizeObserver：直接送内容宽度，锁定「按容器实际 CSS 宽降档」 */
class ControlledResizeObserver {
  static instances: ControlledResizeObserver[] = [];
  private readonly callback: ResizeObserverCallback;
  readonly targets: Element[] = [];

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    ControlledResizeObserver.instances.push(this);
  }
  observe(target: Element) {
    this.targets.push(target);
  }
  unobserve() {}
  disconnect() {}
  trigger(width: number) {
    this.callback(
      [{ contentRect: { width } } as ResizeObserverEntry],
      this as unknown as ResizeObserver
    );
  }
}

function triggerGridWidth(width: number): void {
  const grid = screen.getByTestId("workspace-grid");
  const observer = ControlledResizeObserver.instances.find((o) => o.targets.includes(grid));
  expect(observer).toBeDefined();
  act(() => observer?.trigger(width));
}

function mockResizeObserver(): void {
  ControlledResizeObserver.instances = [];
  vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
}

/** 界面 90%：真实根字号 14.4px；渲染前预设时也同步 data 属性。 */
function setUi90ForTest(): void {
  document.documentElement.style.fontSize = "14.4px";
  updateRemotePreferences({ uiScale: 90 });
  applyRemoteUiScale(90);
}

async function applyUi90(): Promise<void> {
  act(setUi90ForTest);
  await waitFor(() => expect(document.documentElement.dataset.uiScale).toBe("90"));
}

/** 界面 125%：真实根字号 20px（jsdom 不加载样式表，直接给内联根字号等效）。 */
async function applyUi125(): Promise<void> {
  act(() => {
    document.documentElement.style.fontSize = "20px";
    updateRemotePreferences({ uiScale: 125 });
  });
  await waitFor(() => expect(document.documentElement.dataset.uiScale).toBe("125"));
}

describe("UI-2 App 集成：手机宽度降档与甲栏分隔条", () => {
  beforeEach(() => {
    mockResizeObserver();
    installSse(sessionsPayload());
    installFetch();
  });

  for (const width of [320, 360, 390] as const) {
    it(`${width} CSS px：只有单栏档，六组合中双/三栏给出空间原因`, async () => {
      setViewportWidth(width);
      render(<App />);
      expect(await screen.findByText("proj-ui2")).toBeTruthy();
      openSession();
      expect(await screen.findByTestId("session-detail")).toBeTruthy();
      // 容器宽 = 端口宽（无侧栏），档位 1、默认组合乙
      triggerGridWidth(width);
      expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("1");
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");

      // 甲不呈现（单栏组合），因此没有甲栏分隔条
      expect(screen.queryByTestId("board-split-handle")).toBeNull();
      expect(screen.getByTestId("workspace-pane-a").hidden).toBe(true);

      fireEvent.click(screen.getByTestId("layout-control"));
      expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(true);
      expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
      // 「仅详情」始终可用（承接独立阅读）
      expect((screen.getByTestId("layout-option-c") as HTMLButtonElement).disabled).toBe(false);
    });
  }

  it("实际最小宽边界：870 进入双栏档 / 869 回落单栏档，1196 进入三栏档", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();

    triggerGridWidth(870);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");

    triggerGridWidth(869);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("1");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");

    triggerGridWidth(1195);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    triggerGridWidth(1196);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
  });

  it("1100 CSS px + 界面 90%：abc 最小宽 1076.4 可入场；125% 仅临时降乙丙，恢复后保留手选与栏宽", async () => {
    setViewportWidth(1100);
    act(setUi90ForTest);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("a");
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1100);

    expect(layoutMinWidth("abc", workspacePaneMetrics(14.4))).toBe(1076.4);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout-requested")).toBe("abc");
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(false);
    fireEvent.keyDown(document, { key: "Escape" });

    // 先留下手调栏宽，验证倍率往返不会被默认均分覆盖。
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "ArrowRight" });
    const dragged = Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"));

    await applyUi125();
    await waitFor(() => {
      expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    });
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout-requested")).toBe("abc");
    expect(screen.getByTestId("workspace-pane-a").hidden).toBe(true);
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("layout-option-bc") as HTMLButtonElement).disabled).toBe(false);
    expect(screen.getByTestId("layout-option-bc")).toHaveAttribute("aria-pressed", "true");
    fireEvent.keyDown(document, { key: "Escape" });

    await applyUi90();
    await waitFor(() => {
      expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    });
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout-requested")).toBe("abc");
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      dragged
    );
  });

  it("800 CSS px + 界面 90%：两种双栏可手选、入场甲乙；外层跨档用乙丙，125% 临时仅乙且恢复甲乙", async () => {
    setViewportWidth(800);
    act(setUi90ForTest);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("a");
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(800);

    expect(layoutMinWidth("ab", workspacePaneMetrics(14.4))).toBe(682.2);
    expect(layoutMinWidth("bc", workspacePaneMetrics(14.4))).toBe(783);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("layout-option-bc") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.keyDown(document, { key: "Escape" });

    // 真正的外层宽度跨档与入场不同：三档 abc，回到两档是阅读优先 bc。
    triggerGridWidth(1100);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    triggerGridWidth(800);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");

    // 同档手选甲乙后，外层宽度变化不重置；随后的倍率缩小也只改有效显示。
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-ab"));
    triggerGridWidth(900);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    triggerGridWidth(800);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");

    await applyUi125();
    await waitFor(() => {
      expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("1");
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    });
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout-requested")).toBe("ab");
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("layout-option-bc") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.keyDown(document, { key: "Escape" });

    await applyUi90();
    await waitFor(() => {
      expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    });
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout-requested")).toBe("ab");
  });

  it("甲乙丙：甲栏分隔条存在且宽度落在 [320, 560]；方向键可调、End/Home 到边界", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1400);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    const handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    const before = Number(handle.getAttribute("aria-valuenow"));
    expect(before).toBeGreaterThanOrEqual(BOARD_PANE_MIN_WIDTH);
    expect(before).toBeLessThanOrEqual(560);
    // 键盘：ArrowRight 变宽、ArrowLeft 变窄
    fireEvent.keyDown(handle, { key: "ArrowRight" });
    const afterRight = Number(
      screen.getByTestId("board-split-handle").getAttribute("aria-valuenow")
    );
    expect(afterRight).toBe(before + BOARD_PANE_KEY_STEP);
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "ArrowLeft" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      before
    );
    // Home/End 直达两侧边界；甲栏自身宽度同步到 pane-a 内联样式
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "Home" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      BOARD_PANE_MIN_WIDTH
    );
    // 单向到限的可观察状态（供读屏/视觉反馈），不是把两侧都标成无余量
    expect(screen.getByTestId("board-split-handle").getAttribute("data-at-min")).toBe("true");
    expect(screen.getByTestId("board-split-handle").getAttribute("data-at-max")).toBe("false");
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "End" });
    const max = Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuemax"));
    expect(screen.getByTestId("board-split-handle").getAttribute("data-at-max")).toBe("true");
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      max
    );
    // 甲乙丙各自最低宽 + 实际分隔条 ≤ 容器（不是只保乙丙合计）
    const metrics = workspacePaneMetrics(16);
    expect(
      max +
        metrics.boardHandle +
        metrics.conversationPaneMin +
        metrics.detailHandle +
        metrics.detailPaneMin
    ).toBeLessThanOrEqual(1400);
    expect(screen.getByTestId("workspace-pane-a").style.width).toBe(`${max}px`);
  });

  it("甲右缘指针与触屏拖动：分隔条跟随指针，两端被限幅且 pointerup 后停止", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1400);

    let handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    expect(handle.style.touchAction).toBe("none");
    const before = Number(handle.getAttribute("aria-valuenow"));

    // 鼠标：右拖 40px = 甲变宽 40；继续右拖超上限 → 夹到 max
    fireEvent.pointerDown(handle, { clientX: 600 });
    fireEvent.pointerMove(window, { clientX: 640 });
    handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    expect(Number(handle.getAttribute("aria-valuenow"))).toBe(before + 40);
    fireEvent.pointerMove(window, { clientX: 5000 });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuemax"))
    );
    fireEvent.pointerUp(window);
    // 抬起后的移动不再改宽度（拖动只在 pointerdown..pointerup 之间生效）
    fireEvent.pointerMove(window, { clientX: 0 });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuemax"))
    );

    // 触屏（PointerEvent 统一路径）：左拖超下限 → 夹到甲最低宽
    handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    fireEvent.pointerDown(handle, { clientX: 800, pointerType: "touch" });
    fireEvent.pointerMove(window, { clientX: 0, pointerType: "touch" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      BOARD_PANE_MIN_WIDTH
    );
    fireEvent.pointerUp(window);
  });

  it("只跟随发起拖动的主指针：第二指移动/抬起不改宽度、不提前结束", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1400);

    const handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    const before = Number(handle.getAttribute("aria-valuenow"));
    fireEvent.pointerDown(handle, { clientX: 600, pointerId: 1 });
    // 第二根手指/另一个指针：忽略
    fireEvent.pointerMove(window, { clientX: 700, pointerId: 2 });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      before
    );
    // 主指针移动生效
    fireEvent.pointerMove(window, { clientX: 640, pointerId: 1 });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      before + 40
    );
    // 第二指针抬起不得结束主指针拖动：回到起点仍按主指针增量回写
    fireEvent.pointerUp(window, { pointerId: 2 });
    fireEvent.pointerMove(window, { clientX: 600, pointerId: 1 });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      before
    );
    fireEvent.pointerUp(window, { pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 900, pointerId: 1 });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      before
    );
  });

  it("甲栏拖动不触发外层档位切换（内部分隔条与档位判定解耦）", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1400);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");

    // 把甲拖到最大：档位仍为 3，布局仍为甲乙丙
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "End" });
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
  });

  it("甲乙（双栏）甲栏分隔条也提供；纯乙/纯丙无分隔条", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1400);

    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-ab"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    expect(screen.getByTestId("board-split-handle")).toBeTruthy();

    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-b"));
    expect(screen.queryByTestId("board-split-handle")).toBeNull();

    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    expect(screen.queryByTestId("board-split-handle")).toBeNull();
  });

  it("旋转/切栏/返回后甲栏宽度与阅读对象保住（同档内不重置拖动值）", async () => {
    setViewportWidth(1400);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1400);

    // 拖到某个中间宽度
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "ArrowLeft" });
    const dragged = Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"));

    // 切到仅详情再回甲乙丙：甲栏宽度不被重置
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-abc"));
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      dragged
    );

    // 旋转（容器宽度变化但仍在同档）：宽度保留并被限幅
    triggerGridWidth(1300);
    const afterRotate = Number(
      screen.getByTestId("board-split-handle").getAttribute("aria-valuenow")
    );
    expect(afterRotate).toBeLessThanOrEqual(560);
    expect(afterRotate).toBeGreaterThanOrEqual(BOARD_PANE_MIN_WIDTH);
  });

  it("界面 125%（实际根字号 20px）在 1440 三栏档自动降乙丙；恢复标准界面回甲乙丙且正文不二次乘", async () => {
    setViewportWidth(1440);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    triggerGridWidth(1440);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1");

    // 界面 125%：各栏最低宽 + 实际分隔条 1495 > 1440 → 同档内自动降为乙丙
    act(() => {
      document.documentElement.style.fontSize = "20px";
      updateRemotePreferences({ uiScale: 125 });
    });
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc")
    );
    expect(screen.getByTestId("workspace-pane-a").hidden).toBe(true);
    expect(screen.queryByTestId("board-split-handle")).toBeNull();
    // 正文阅读倍率不被界面百分比二次乘
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1");

    // 布局菜单如实标出三栏项不可用（原因：需三栏空间），当前呈现乙丙
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-abc").textContent).toBe("需三栏空间");
    expect(screen.getByTestId("layout-option-bc")).toHaveAttribute("aria-pressed", "true");
    fireEvent.keyDown(document, { key: "Escape" });

    // 恢复标准界面：根字号回到 16px + 界面 100% → 手选组合甲乙丙自动回来
    act(() => {
      document.documentElement.style.fontSize = "16px";
      updateRemotePreferences({ uiScale: 100 });
    });
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc")
    );
    expect(screen.getByTestId("board-split-handle")).toBeTruthy();
  });

  it("界面 125% 下键盘步长随实际根字号放大（30px），Home/End 仍到两端", async () => {
    setViewportWidth(1600);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    act(() => {
      document.documentElement.style.fontSize = "20px";
      updateRemotePreferences({ uiScale: 125 });
    });
    triggerGridWidth(1600);
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc")
    );

    const handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    // 先到左端（甲最低宽 = 20rem × 20px = 400），再按 30px 步长右移
    fireEvent.keyDown(handle, { key: "Home" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      workspacePaneMetrics(20).boardPaneMin
    );
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "ArrowRight" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      workspacePaneMetrics(20).boardPaneMin + workspacePaneMetrics(20).keyStep
    );
    fireEvent.keyDown(screen.getByTestId("board-split-handle"), { key: "End" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuemax"))
    );
  });

  it("320 CSS px + 界面 125%：顶栏紧凑、移除重复字号入口，直达键仍在", async () => {
    setViewportWidth(320);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    await applyUi125();
    triggerGridWidth(320);
    await waitFor(() =>
      expect(screen.getByTestId("workspace-bar").getAttribute("data-compact-bar")).toBe("true")
    );

    const bar = screen.getByTestId("workspace-bar");
    // 重复字号入口（⋯ 菜单及其 font-scale-select）已全局移除，字号统一归设置
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(screen.queryByTestId("conversation-more-menu")).toBeNull();
    expect(screen.queryByTestId("font-scale-select")).toBeNull();
    // 直达键仍在且可用
    for (const id of [
      "detail-back",
      "layout-control",
      "process-toggle",
      "detail-refresh",
      "settings-open",
    ] as const) {
      expect(screen.getByTestId(id)).toBeTruthy();
    }
    expect(bar.className).toContain("gap-1");
    expect(bar.className).toContain("px-1.5");

    // 紧凑分栏菜单锚定视口左右（不是右对齐到 172px 的触发器），六项与禁用原因在场
    fireEvent.click(screen.getByTestId("layout-control"));
    const menu = screen.getByTestId("layout-menu");
    expect(menu.className).toContain("fixed");
    expect(menu.className).toContain("left-1.5");
    expect(menu.className).toContain("right-1.5");
    for (const layout of ["a", "b", "c", "ab", "bc", "abc"] as const) {
      expect(screen.getByTestId(`layout-option-${layout}`)).toBeTruthy();
    }
    expect(screen.getByTestId("layout-reason-ab").textContent).toBe("需双栏空间");
    expect(screen.getByTestId("layout-reason-abc").textContent).toBe("需三栏空间");
    fireEvent.keyDown(document, { key: "Escape" });

    // 宽栏同样没有重复字号入口
    triggerGridWidth(1440);
    await waitFor(() =>
      expect(screen.getByTestId("workspace-bar").getAttribute("data-compact-bar")).toBe("false")
    );
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(screen.queryByTestId("font-scale-select")).toBeNull();
  });

  it("双栏入场甲乙，点正文文件临时乙丙，同档关闭恢复甲乙", async () => {
    setViewportWidth(1080);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");

    const link = await within(screen.getByTestId("message-area")).findByTestId("doc-link");
    fireEvent.click(link);
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    fireEvent.click(screen.getByTestId("preview-close"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
  });

  it("1080 CSS px + 界面 125%：点正文文件链接按实际空间进入仅详情，返回恢复原组合与阅读锚点", async () => {
    setViewportWidth(1080);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    await applyUi125();
    triggerGridWidth(1080);
    // 乙丙需要 1087.5px，1080 只放得下乙
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b")
    );

    expect(getComputedStyle(document.documentElement).fontSize).toBe("20px");
    const link = await within(screen.getByTestId("message-area")).findByTestId("doc-link");
    fireEvent.click(link);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout-requested")).toBe("c");
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c")
    );
    expect(screen.getByTestId("pane-conversation").hidden).toBe(true);
    expect(screen.getByTestId("pane-detail").hidden).toBe(false);
    const preview = await screen.findByTestId("file-preview");

    // 返回：同档恢复进入前组合（乙），预览节点与阅读对象仍是同一实例（锚点不重建）
    fireEvent.click(screen.getByTestId("detail-back"));
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b")
    );
    expect(screen.getByTestId("pane-conversation").hidden).toBe(false);
    expect(screen.getByTestId("pane-detail").hidden).toBe(true);
    expect(screen.getByTestId("file-preview")).toBe(preview);
  });

  it("1080 CSS px + 界面 125%：点子代理同样进入仅详情，返回恢复乙", async () => {
    installFetch({ subagents: true });
    setViewportWidth(1080);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    await applyUi125();
    triggerGridWidth(1080);
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b")
    );

    const chip = await screen.findByTestId("subagent-chip-sub-1");
    fireEvent.click(chip);
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c")
    );
    expect(screen.getByTestId("pane-detail").hidden).toBe(false);
    const detail = await screen.findByTestId("subagent-detail");

    fireEvent.click(screen.getByTestId("detail-back"));
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b")
    );
    expect(screen.getByTestId("pane-conversation").hidden).toBe(false);
    expect(screen.getByTestId("subagent-detail")).toBe(detail);
  });

  it("甲乙丙恰好放得下时甲右缘无调节余量：标 aria-disabled 且方向键不改宽度", async () => {
    setViewportWidth(1600);
    render(<App />);
    expect(await screen.findByText("proj-ui2")).toBeTruthy();
    openSession();
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    await applyUi125();
    triggerGridWidth(1087.5 + 7.5 + 400);
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc")
    );
    const handle = screen.getByTestId("board-split-handle") as HTMLButtonElement;
    expect(handle.getAttribute("data-range")).toBe("none");
    expect(handle.getAttribute("aria-disabled")).toBe("true");
    const before = Number(handle.getAttribute("aria-valuenow"));
    fireEvent.keyDown(handle, { key: "ArrowRight" });
    expect(Number(screen.getByTestId("board-split-handle").getAttribute("aria-valuenow"))).toBe(
      before
    );
  });
});
