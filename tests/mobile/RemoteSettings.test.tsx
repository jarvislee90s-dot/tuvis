// T07：独立远程设置与桌面皮肤归属（先于实现落盘的红灯）。
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §3.3 / §11，以及 task-7-brief.md：
// - 本地偏好为一版式记录 { version:1, theme, fontScale, sound }，按配对 origin 隔离；
//   旧 tuvis-theme / mam-mobile-sound 迁移为初值，新记录写入后成为权威；
// - 设置页是工作区内的独立页面层：打开/关闭不卸载 Board/SessionDetail，
//   返回后会话、草稿、滚动、筛选与预览目标原样保留；
// - 手机上的三项可写控件只写本地偏好，绝不写桌面 remote_ui_config；
// - 「远程端皮肤」（UI-1 起）是网页唯一编辑入口：四组控件写本页用户层，
//   来源如实表达（使用主机下发 / 使用最近收到的设置 / 使用默认皮肤），断连不冒充已同步；
// - 设置字号与详情页快捷字号共用同一偏好。
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import App from "@/mobile/App";
import { resetConfirmedHostIdForTests } from "@/mobile/api";
import { TOOL_BRAND_COLORS, TOOL_BRAND_COLORS_DARK } from "@/mobile/board-logic";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import RemoteSettings from "@/mobile/RemoteSettings";
import {
  applyInitialTheme,
  applyUiConfig,
  applyUserUiConfig,
  currentUiConfig,
  resetUiConfigForTests,
} from "@/mobile/theme";
import {
  currentRemotePreferences,
  remotePreferencesKey,
  setRemotePreferencesScope,
  updateRemotePreferences,
} from "@/mobile/remote-preferences";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

/** 系统偏好 shim：默认非浅色（默认主题 dark），需要浅色初值的用例显式 install(true)。 */
function installMatchMedia(prefersLight: boolean) {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: prefersLight && query.includes("prefers-color-scheme: light"),
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }),
  });
}

beforeEach(() => {
  localStorage.clear();
  // 每次重设 scope 也会清掉模块内偏好快照（生产 scope = window.location.origin）
  setRemotePreferencesScope("https://scope-a.example");
  resetUiConfigForTests();
  document.documentElement.classList.remove("dark");
  installMatchMedia(false);
  // 镜像生产挂载序：main.tsx 在 React 挂载前应用初始主题（DOM 类与偏好初值一致）
  applyInitialTheme();
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

// ============================================================
// S5：本地辅助偏好与主机外观的边界
// ============================================================

describe("S5 提示音/附件仍按主机本地保存，外观草稿不跨刷新", () => {
  it("旧声音值可迁移；旧主题/字号不再冒充主机已存外观", () => {
    localStorage.setItem("tuvis-theme", "light");
    localStorage.setItem("mam-mobile-sound", "off");
    expect(currentRemotePreferences()).toMatchObject({
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      sound: false,
      attachmentEntry: true,
    });
    updateRemotePreferences({ sound: true });
    expect(currentRemotePreferences().sound).toBe(true);
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey()) ?? "null")).toMatchObject({
      sound: true,
      attachmentEntry: true,
    });
  });

  it("外观编辑不写本地记录；辅助偏好按 scope 隔离", () => {
    updateRemotePreferences({ fontScale: 1.25 });
    expect(localStorage.getItem(remotePreferencesKey())).toBeNull();
    updateRemotePreferences({ sound: false, attachmentEntry: false });
    setRemotePreferencesScope("https://host-b.example");
    expect(currentRemotePreferences()).toMatchObject({
      textSize: "standard",
      uiScale: 100,
      sound: true,
      attachmentEntry: true,
    });
    setRemotePreferencesScope("https://scope-a.example");
    expect(currentRemotePreferences()).toMatchObject({
      textSize: "standard",
      sound: false,
      attachmentEntry: false,
    });
  });

  it("本地辅助偏好写失败仍保留本页内存，不崩页面", () => {
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("QuotaExceededError");
    });
    expect(() => updateRemotePreferences({ sound: false })).not.toThrow();
    expect(currentRemotePreferences().sound).toBe(false);
    setSpy.mockRestore();
  });
});

describe("S5 设置分组、预览与显式保存", () => {
  const CONFIG = {
    daySkin: "lmist",
    nightSkin: "ndeep",
    font: "round",
    radius: 18,
    accent: "top",
  };

  it("基本设置与外观分组只有已定控件，底部只有一份实时预览和保存", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByText("基本设置")).toBeTruthy();
    expect(screen.getByText("外观设置")).toBeTruthy();
    expect(screen.getByText("远程端皮肤")).toBeTruthy();
    expect(screen.getAllByTestId("remote-settings-preview")).toHaveLength(1);
    expect(screen.getAllByTestId("appearance-save")).toHaveLength(1);
    expect(screen.queryByText("模拟窄屏")).toBeNull();
  });

  it("日夜/字号/界面倍率即时预览，未按保存时宿主写请求为零", () => {
    const fetchSpy = vi.fn(async () => {
      throw new Error("编辑不应发网络请求");
    });
    vi.stubGlobal("fetch", fetchSpy);
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("ui-scale-option-125"));
    expect(screen.getByTestId("theme-option-light").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("text-size-option-large").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("ui-scale-option-125").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("appearance-save-status").textContent).toContain("未保存");
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("未保存外观在重建设置状态时消失，声音/附件本地偏好保留", () => {
    updateRemotePreferences({ sound: false, attachmentEntry: false });
    const first = render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("text-size-option-compact"));
    first.unmount();
    resetUiConfigForTests();
    setRemotePreferencesScope("https://scope-a.example");
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("text-size-option-standard").getAttribute("aria-pressed")).toBe(
      "true"
    );
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBeNull();
    expect(screen.getByTestId("attachment-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("attachment-pref-toggle").getAttribute("aria-pressed")).toBeNull();
  });

  it("未编辑时可接收宿主初值；编辑后迟到旧读回不覆盖", () => {
    applyUiConfig(CONFIG);
    expect(currentUiConfig()).toMatchObject(CONFIG);
    updateRemotePreferences({ textSize: "large" });
    applyUserUiConfig({ daySkin: "lpure" });
    applyUiConfig({ ...CONFIG, daySkin: "lpaper", radius: 12 });
    expect(currentUiConfig()).toMatchObject({ daySkin: "lpure", radius: 18 });
    expect(currentRemotePreferences().textSize).toBe("large");
  });

  it("逐操作在远程设置标明 OpenCode 原生限额", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const limit = /OpenCode.*5 MiB.*20 MiB.*10/;
    expect(screen.getByText(limit)).toBeTruthy();
    fireEvent.click(screen.getByTestId("attachment-pref-toggle"));
    expect(screen.getByText(limit)).toBeTruthy();
    expect(screen.getByText(/\.tuvis-attachments\//)).toBeTruthy();
  });
});

// ============================================================
// A5/A6：设置页控件形态与实时预览对齐（2026-12-06 设计 §1.3）
// ============================================================

describe("A5 轨道开关与扁平选项", () => {
  it("提示音/附件为 role=switch 轨道开关：只有 aria-checked，无 aria-pressed，点击翻转", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const sound = screen.getByTestId("sound-pref-toggle");
    const attachment = screen.getByTestId("attachment-pref-toggle");
    for (const toggle of [sound, attachment]) {
      expect(toggle.getAttribute("role")).toBe("switch");
      expect(toggle.className).toContain("ui-switch");
      expect(toggle.hasAttribute("aria-pressed")).toBe(false);
      // 命中容器与视觉层分离：内部 track/knob 为 aria-hidden 装饰层。
      const track = toggle.querySelector(".ui-switch-track");
      expect(track).not.toBeNull();
      expect(track?.getAttribute("aria-hidden")).toBe("true");
      expect(track?.querySelector(".ui-switch-knob")).not.toBeNull();
    }
    expect(sound.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(sound);
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBeNull();
    fireEvent.click(screen.getByTestId("attachment-pref-toggle"));
    expect(screen.getByTestId("attachment-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("attachment-pref-toggle").getAttribute("aria-pressed")).toBeNull();
  });

  it("轨道尺寸钉在 track 上且 flex:none；按钮粗指针命中 ≥44px 但不撑大轨道", () => {
    const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");

    const switchRule = /(?:^|\n)\.ui-switch\s*\{([^}]*)\}/.exec(css)?.[1] ?? "";
    expect(switchRule).toMatch(/width:\s*2\.25rem/);
    expect(switchRule).toMatch(/height:\s*1\.5rem/);

    const trackRule = /\.ui-switch-track\s*\{([^}]*)\}/.exec(css)?.[1] ?? "";
    expect(trackRule).toMatch(/width:\s*2\.25rem/);
    expect(trackRule).toMatch(/height:\s*1\.5rem/);
    expect(trackRule).toMatch(/flex:\s*none/);
    expect(trackRule).toMatch(/padding:\s*0?\.1875rem/);
    // 禁止回到 100% 宽高：粗指针按钮撑到 44px 时轨道不应跟着变成 44×44。
    expect(trackRule).not.toMatch(/width:\s*100%/);
    expect(trackRule).not.toMatch(/height:\s*100%/);

    const checkedTrackRule =
      /\.ui-switch\[aria-checked="true"\]\s*\.ui-switch-track\s*\{([^}]*)\}/.exec(css)?.[1] ?? "";
    expect(checkedTrackRule).toMatch(/justify-content:\s*flex-end/);

    const coarseBlocks = [...css.matchAll(/@media \(pointer: coarse\)\s*\{([\s\S]*?)\n\}/g)]
      .map((match) => match[1])
      .filter((block) => block.includes(".ui-switch"));
    expect(coarseBlocks.length).toBeGreaterThan(0);
    const switchCoarseRule = /\.ui-switch\s*\{([^}]*)\}/.exec(coarseBlocks[0])?.[1] ?? "";
    expect(switchCoarseRule).toMatch(/min-width:\s*44px/);
    expect(switchCoarseRule).toMatch(/min-height:\s*44px/);
  });

  it("ChoiceGroup 改挂扁平 .ui-choice-flat，不再使用带立体底线的 .ui-tab", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    for (const id of ["ui-scale-option-100", "theme-option-system", "skin-accent-option-edge"]) {
      const button = screen.getByTestId(id);
      expect(button.className).toContain("ui-choice-flat");
      expect(button.className).not.toContain("ui-tab");
    }
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    expect(screen.getByTestId("text-size-option-large").getAttribute("aria-pressed")).toBe("true");
  });
});

describe("A6 实时预览双品牌卡与 Markdown 文件预览", () => {
  it("看板预览同时渲染 Claude/ZCode 双卡，品牌色随昼夜切换", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("preview-card-claude").style.getPropertyValue("--card-accent")).toBe(
      TOOL_BRAND_COLORS_DARK.claude
    );
    expect(screen.getByTestId("preview-card-zcode").style.getPropertyValue("--card-accent")).toBe(
      TOOL_BRAND_COLORS_DARK.zcode
    );

    fireEvent.click(screen.getByTestId("theme-option-light"));
    expect(screen.getByTestId("preview-card-claude").style.getPropertyValue("--card-accent")).toBe(
      TOOL_BRAND_COLORS.claude
    );
    expect(screen.getByTestId("preview-card-zcode").style.getPropertyValue("--card-accent")).toBe(
      TOOL_BRAND_COLORS.zcode
    );
  });

  it("品牌点缀 edge/top/tint/none 按草稿实时切换", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const card = () => screen.getByTestId("preview-card-claude");
    // 默认 edge：左檐 3px，无顶线。
    expect(card().style.borderInlineStart).toBe("3px solid var(--card-accent)");
    expect(card().style.borderTop).toBe("");

    fireEvent.click(screen.getByTestId("skin-accent-option-top"));
    expect(card().style.borderTop).toBe("3px solid var(--card-accent)");
    expect(card().style.borderInlineStart).toBe("");

    // tint 与正式 Board 未选中卡精确一致：两卡都应用 28% 边框混色 + 7% 底色混色。
    fireEvent.click(screen.getByTestId("skin-accent-option-tint"));
    for (const id of ["preview-card-claude", "preview-card-zcode"]) {
      const tinted = screen.getByTestId(id);
      expect(tinted.style.background).toBe("color-mix(in srgb, var(--card-accent) 7%, var(--cbg))");
      expect(tinted.style.borderColor).toBe(
        "color-mix(in srgb, var(--card-accent) 28%, var(--cb))"
      );
    }

    fireEvent.click(screen.getByTestId("skin-accent-option-none"));
    for (const id of ["preview-card-claude", "preview-card-zcode"]) {
      const plain = screen.getByTestId(id);
      expect(plain.style.borderInlineStart).toBe("");
      expect(plain.style.borderTop).toBe("");
      expect(plain.style.background).toBe("");
      expect(plain.style.borderColor).toBe("");
    }
  });

  it("对话预览用户气泡与工具折叠行复用 A4 钩子，保留既有测试锚点", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("preview-user-message").className).toContain(
      "bg-[var(--user-bubble-bg)]"
    );
    expect(screen.getByTestId("preview-tool-summary").className).toContain("fold-row-minimal");
    expect(screen.getByTestId("preview-tool-args").parentElement?.className).toContain(
      "fold-body-minimal"
    );
    expect(screen.getByTestId("preview-tool")).toBeTruthy();
    expect(
      screen.getByTestId("preview-tool-summary").querySelector(".remote-preview-chevron")
    ).not.toBeNull();
    expect(screen.getByTestId("preview-assistant-text")).toBeTruthy();
  });

  it("文件预览挂 .md-body，渲染 H1/H2/H3、无序/有序列表与行内代码", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const content = screen.getByTestId("preview-file-content");
    expect(content.className).toContain("md-body");
    expect(content.querySelector("h1")?.textContent).toBe("远程文件预览");
    expect(content.querySelector("h2")?.textContent).toBe("阅读层级");
    expect(content.querySelector("h3")?.textContent).toBe("行内样式");
    expect(content.querySelectorAll("ul li")).toHaveLength(2);
    expect(content.querySelectorAll("ol li")).toHaveLength(2);
    expect(content.querySelector("code")?.textContent).toBe("--pg");
    expect(content.querySelectorAll("code")).toHaveLength(2);
  });

  it("文件预览 Markdown 样例跟随界面语言切换", async () => {
    const zh = render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("preview-file-content").querySelector("h1")?.textContent).toBe(
      "远程文件预览"
    );
    zh.unmount();
    await i18n.changeLanguage("en");
    try {
      render(<RemoteSettings onBack={vi.fn()} />);
      expect(screen.getByTestId("preview-file-content").querySelector("h1")?.textContent).toBe(
        "Remote file preview"
      );
      expect(screen.getByText("Check remote access regressions")).toBeTruthy();
    } finally {
      await act(async () => {
        await i18n.changeLanguage("zh");
      });
    }
  });

  it("已挂载设置页切换界面语言时，双卡标题与 Markdown 样例即时更新", async () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const cardTitle = (tool: "claude" | "zcode") =>
      screen.getByTestId(`preview-card-${tool}`).querySelector("strong")?.textContent;
    const markdownTitle = () =>
      screen.getByTestId("preview-file-content").querySelector("h1")?.textContent;

    expect(cardTitle("claude")).toBe("核对远程接入回归");
    expect(cardTitle("zcode")).toBe("整理设置页实时预览");
    expect(markdownTitle()).toBe("远程文件预览");

    try {
      await act(async () => {
        await i18n.changeLanguage("en");
      });
      expect(cardTitle("claude")).toBe("Check remote access regressions");
      expect(cardTitle("zcode")).toBe("Polish live settings preview");
      expect(markdownTitle()).toBe("Remote file preview");
      expect(screen.getByTestId("preview-file-content").textContent).toContain(
        "Body text, lists, and inline code"
      );

      await act(async () => {
        await i18n.changeLanguage("zh");
      });
      expect(cardTitle("claude")).toBe("核对远程接入回归");
      expect(cardTitle("zcode")).toBe("整理设置页实时预览");
      expect(markdownTitle()).toBe("远程文件预览");
    } finally {
      if (i18n.language !== "zh") {
        await act(async () => {
          await i18n.changeLanguage("zh");
        });
      }
    }
  });
});

// ============================================================
// App 集成：设置层往返保留工作区 + 字号共享 + 跨档/全屏
// ============================================================

function sessionFixture(): Session {
  return {
    id: "sess-a",
    agentType: "claude",
    projectName: "proj-a",
    projectPath: "/tmp/proj-a",
    title: "设置往返任务",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-09-15T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
  };
}

function sessionsPayload(): SessionsResponse {
  return {
    hostId: "board-test-host",
    sessions: [sessionFixture()],
    totalCount: 1,
    waitingCount: 0,
  };
}

function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

interface AppFetchCounters {
  messageReads: number;
}

function installAppFetch(counters: AppFetchCounters, snapshot = sessionsPayload()) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/m/api/v1/pair/status")) {
        return new Response(
          JSON.stringify({ paired: true, approved: true, hostId: "board-test-host" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Mac",
              platform: "macos",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(snapshot), { status: 200 });
      }
      if (url.pathname.endsWith("/session-messages/guarded")) {
        counters.messageReads += 1;
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: "A 消息",
                ts: 1,
                collapsed: false,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-files/guarded")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            files: [
              { path: "/tmp/proj-a/readme.md", lastSeq: 1, lastTs: 1000, hits: 1, modified: true },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/file")) {
        return new Response(JSON.stringify({ content: "文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question")) {
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        return new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        );
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

function openSession() {
  const card = screen.getByText("proj-a").closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

/** 设置入口：有对话顶栏时直接点 settings-open；仅看板时走看板齿轮菜单。
 *  顶栏不再有 ⋯ 二级入口（字号统一归设置）。 */
async function openSettings() {
  if (screen.queryByTestId("settings-open") !== null) {
    fireEvent.click(screen.getByTestId("settings-open"));
  } else {
    fireEvent.click(screen.getByTestId("board-settings-menu"));
  }
  expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
}

describe("C11 主机事件连续发生时的焦点", () => {
  beforeEach(() => {
    resetPairingEpochForTests();
    resetConfirmedHostIdForTests();
  });

  it("换机关闭设置回焦齿轮后，当前代际 403 将焦点移到配对标题", async () => {
    let hostId = "host-a";
    let forbidden = false;
    const snapshot = () => ({
      ...sessionsPayload(),
      hostId,
      sessions: [{ ...sessionFixture(), form: "app" as const }],
    });
    class HostEvents extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(() => this.emit("snapshot", snapshot()), 0);
      }
    }
    vi.stubGlobal("EventSource", HostEvents);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const path = new URL(String(input), "http://localhost").pathname;
        if (path.endsWith("/m/api/v1/pair/status")) {
          return forbidden
            ? new Response(JSON.stringify({ error: "pairing_invalid" }), { status: 401 })
            : new Response(JSON.stringify({ paired: true, approved: true, hostId }), {
                status: 200,
              });
        }
        if (path.endsWith("/m/api/v1/host")) {
          return new Response(
            JSON.stringify({
              host: { hostId, name: hostId, platform: "macos", version: "0.4.1" },
              enabledTools: ["claude"],
              installedTools: ["claude"],
            })
          );
        }
        if (path.endsWith("/m/api/v1/sessions")) {
          return forbidden
            ? new Response("{}", { status: 403 })
            : new Response(JSON.stringify(snapshot()));
        }
        if (path.endsWith("/session-hide/guarded"))
          return new Response(JSON.stringify({ ok: true }));
        return new Response("{}", { status: 404 });
      })
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);
    await screen.findByText("proj-a");
    await screen.findByText("host-a");
    await openSettings();
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("remote-settings-back"))
    );

    hostId = "host-b";
    await act(async () => MockEventSource.latest().emit("snapshot", snapshot()));
    await screen.findByText("host-b");
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("board-settings-menu"))
    );

    forbidden = true;
    fireEvent.click(screen.getByTestId("card-close-sess-a"));
    expect(await screen.findByTestId("pin-input")).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1 }));
  });

  it("首次配对探测返回 403 时不抢占已有焦点", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", MockEventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const path = new URL(String(input), "http://localhost").pathname;
        return new Response("{}", { status: path.endsWith("/m/api/v1/sessions") ? 403 : 404 });
      })
    );
    try {
      render(
        <>
          <button type="button">已有焦点</button>
          <App />
        </>
      );
      const existingFocus = screen.getByRole("button", { name: "已有焦点" });
      existingFocus.focus();
      expect(document.activeElement).toBe(existingFocus);
      await act(async () => {
        await Promise.resolve();
        await Promise.resolve();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
        await Promise.resolve();
        await Promise.resolve();
      });
      await act(async () => {
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(screen.getByTestId("pin-input")).toBeTruthy();
      expect(document.activeElement).toBe(existingFocus);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("T07 App 集成：设置页面层", () => {
  it("零窗时通过看板设置找回原设备待发，进入设置不自动读取", async () => {
    const empty = { ...sessionsPayload(), sessions: [], totalCount: 0 };
    installSse(empty);
    installAppFetch({ messageReads: 0 }, empty);
    render(<App />);
    await screen.findByTestId("board-settings-menu");
    await openSettings();
    const button = await screen.findByTestId("oc-owned-open");
    expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).includes("owned-pending"))).toBe(
      false
    );
    fireEvent.click(button);
    await waitFor(() =>
      expect(
        vi
          .mocked(fetch)
          .mock.calls.some(([u]) =>
            String(u).endsWith("owned-pending?expected_host_id=board-test-host")
          )
      ).toBe(true)
    );
  });

  it("关闭设置后恢复同一会话、草稿、滚动、文件筛选与预览目标；Board 常驻未卸载", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    // 双栏档首次入场为甲乙；点文件后临时乙丙，返回设置前后保持该工作区。
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    const detailHeader = screen.getByTestId("detail-back");
    const messageReadsBeforeSettings = counters.messageReads;

    // 横屏 jsdom（1024×768）进入详情即默认打开文件看板：直接改档位并打开预览
    expect(await screen.findByTestId("file-scope-select")).toBeTruthy();
    fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
    await waitFor(() =>
      expect((screen.getByTestId("file-scope-select") as HTMLSelectElement).value).toBe("500")
    );
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");

    // 草稿 + 阅读位置
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "设置往返草稿" } });
    const area = screen.getByTestId("message-area");
    Object.defineProperty(area, "scrollHeight", { value: 5000, configurable: true });
    Object.defineProperty(area, "clientHeight", { value: 1000, configurable: true });
    area.scrollTop = 1500;
    fireEvent.scroll(area);

    // 打开设置：Board / 详情都仍在 DOM（页面层是覆盖，不是替换）
    await openSettings();
    expect(screen.getByTestId("board-root")).toBeTruthy();
    expect(screen.getByTestId("detail-back")).toBe(detailHeader);
    expect(screen.getByTestId("file-preview")).toBeTruthy();

    // 设置里改本地主题/声音：同步反映到看板顶栏（返回后可见）
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到深色模式");
    expect(screen.getByTestId("sound-toggle").getAttribute("aria-pressed")).toBe("false");

    // 返回工作区：同一会话 DOM、草稿、滚动、筛选、预览目标原样
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("detail-back")).toBe(detailHeader);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "设置往返草稿"
    );
    expect(screen.getByTestId("message-area").scrollTop).toBe(1500);
    expect(screen.getByTestId("file-preview")).toBeTruthy();
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("file");
    fireEvent.click(screen.getByTestId("preview-back-list"));
    expect(await screen.findByTestId("file-scope-select")).toHaveValue("500");

    // 设置期间不重拉消息
    expect(counters.messageReads).toBe(messageReadsBeforeSettings);
  });

  it("看板顶栏主题/提示音与设置页双向同值（本地偏好单一来源）", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    // 默认深色 + 提示音开：点看板顶栏翻转为浅色/关
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到浅色模式");
    fireEvent.click(screen.getByTestId("theme-toggle"));
    fireEvent.click(screen.getByTestId("sound-toggle"));
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到深色模式");
    expect(screen.getByTestId("sound-toggle").getAttribute("aria-pressed")).toBe("false");

    // 设置页读到同一值
    await openSettings();
    expect(screen.getByTestId("theme-option-light").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBeNull();

    // 设置页改回深色/开 → 返回看板顶栏同步
    fireEvent.click(screen.getByTestId("theme-option-dark"));
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到浅色模式");
    expect(screen.getByTestId("sound-toggle").getAttribute("aria-pressed")).toBe("true");
  });

  it("设置页打开时焦点进入返回按钮、背景 inert；关闭后焦点回到触发按钮", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    // C11：仅看板无 App 顶栏，设置入口在看板齿轮菜单里
    expect(screen.queryByTestId("workspace-bar")).toBeNull();
    const gear = screen.getByTestId("board-settings-menu") as HTMLButtonElement;
    gear.focus();
    fireEvent.click(gear);

    const page = await screen.findByTestId("remote-settings-page");
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("remote-settings-back"))
    );
    // 背景工作区仍挂载，但整体 inert；设置页是它的兄弟层而非子节点
    expect(screen.getByTestId("workspace-shell").hasAttribute("inert")).toBe(true);
    expect(page.closest('[data-testid="workspace-shell"]')).toBeNull();

    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("workspace-shell").hasAttribute("inert")).toBe(false);
    // UI-3：齿轮是常驻直达键（无二级菜单可卸载）；焦点归位由下方回归用例验证。
    expect(screen.getByTestId("board-settings-menu")).toBeTruthy();
  });

  it("看板齿轮进设置后返回，焦点应回到仍挂载的齿轮按钮", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    await openSettings();
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(document.activeElement).toBe(screen.getByTestId("board-settings-menu"));
  });

  it("看板入口在缩窗后隐藏时，关闭设置将焦点转到可见会话菜单", async () => {
    class ControlledResizeObserver {
      static instances: ControlledResizeObserver[] = [];
      constructor(private readonly callback: ResizeObserverCallback) {
        ControlledResizeObserver.instances.push(this);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
      trigger(width: number) {
        this.callback(
          [{ contentRect: { width } } as ResizeObserverEntry],
          this as unknown as ResizeObserver
        );
      }
    }
    const resize = (width: number) => {
      act(() => {
        for (const observer of ControlledResizeObserver.instances) observer.trigger(width);
      });
    };
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    installSse(sessionsPayload());
    installAppFetch({ messageReads: 0 });
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    resize(1300);
    expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "abc");
    const gear = screen.getByTestId("board-settings-menu") as HTMLButtonElement;
    const nativeFocus = gear.focus.bind(gear);
    // jsdom 不阻止 hidden 祖先内的元素获取焦点，模拟浏览器的实际行为。
    vi.spyOn(gear, "focus").mockImplementation(() => {
      if (!gear.closest("[hidden]")) nativeFocus();
    });
    fireEvent.click(gear);
    fireEvent.click(screen.getByTestId("board-settings-menu"));
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    resize(1000);
    expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "bc");
    expect(screen.getByTestId("workspace-pane-a")).toHaveAttribute("hidden");
    expect(gear.isConnected).toBe(true);
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    // UI-3：设置入口已是顶栏直达键（不再藏在 ⋯ 菜单里），焦点回落到
    // 「刚才触发设置的那个可见按钮」——看板齿轮此时已 hidden，故回落到顶栏设置键。
    expect(document.activeElement).toBe(screen.getByTestId("settings-open"));
  });

  it("会话菜单进入设置后返回，焦点回到会话菜单按钮", async () => {
    installSse(sessionsPayload());
    installAppFetch({ messageReads: 0 });
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    // UI-3：settings-open 是顶栏直达键，点击它直接进设置（无需先开 ⋯ 菜单），
    // 关闭后焦点回落到**同一个入口按钮**（从哪进回哪）。
    const settingsBtn = screen.getByTestId("settings-open");
    fireEvent.click(settingsBtn);
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(document.activeElement).toBe(settingsBtn);
  });

  it("设置选中字号与详情快捷字号共用同一偏好（双向即时）", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1");

    await openSettings();
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());

    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1.25");
    // 顶栏不再有重复字号入口；设置页回显同一值
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(screen.queryByTestId("font-scale-select")).toBeNull();
    await openSettings();
    expect(screen.getByTestId("text-size-option-large").getAttribute("aria-pressed")).toBe("true");
    // 设置页改「小」→ 正文即时 0.5，再次打开仍回显同一值
    fireEvent.click(screen.getByTestId("text-size-option-small"));
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("0.5");
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await openSettings();
    expect(screen.getByTestId("text-size-option-small").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByTestId("remote-settings-back"));
  });

  it("设置打开期间跨档：关闭后按当前档应用布局；仅详情跨档仍保持丙", async () => {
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
    const triggerWidth = (width: number) => {
      act(() => {
        for (const observer of ControlledResizeObserver.instances) observer.trigger(width);
      });
    };
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    triggerWidth(1300);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    // 仅详情（丙）：打开设置，跨档后仍保持丙（独立阅读由丙承接，无全屏层）
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");
    await openSettings();
    triggerWidth(1000);
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");

    // 从仅详情返回：已跨档 → 采用当前双栏档默认（乙丙），不回三栏时代的甲乙丙
    fireEvent.click(screen.getByTestId("detail-back"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
  });
});

// ============================================================
// C11：附件入口偏好（attachment-pref-toggle）
// ============================================================

describe("C11 附件入口偏好开关", () => {
  it("attachment-pref-toggle 默认开启（aria-checked=true，无 aria-pressed），attachmentEntry 默认 true", () => {
    expect(currentRemotePreferences().attachmentEntry).toBe(true);
    render(<RemoteSettings onBack={vi.fn()} />);
    const toggle = screen.getByTestId("attachment-pref-toggle");
    expect(toggle.getAttribute("role")).toBe("switch");
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(toggle.getAttribute("aria-pressed")).toBeNull();
  });

  it("点击关闭 → aria-checked=false 并落到当前 host scope 的记录；再点回 true", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const toggle = () => screen.getByTestId("attachment-pref-toggle");
    const stored = () =>
      JSON.parse(localStorage.getItem(remotePreferencesKey("https://scope-a.example")) ?? "null");

    fireEvent.click(toggle());
    expect(toggle().getAttribute("aria-checked")).toBe("false");
    expect(toggle().getAttribute("aria-pressed")).toBeNull();
    expect(stored()).toMatchObject({ version: 1, attachmentEntry: false });
    expect(currentRemotePreferences().attachmentEntry).toBe(false);

    fireEvent.click(toggle());
    expect(toggle().getAttribute("aria-checked")).toBe("true");
    expect(stored()).toMatchObject({ attachmentEntry: true });
  });

  it("开关按配对主机隔离：A 关闭不影响 B；切回 A 仍为关闭", () => {
    updateRemotePreferences({ attachmentEntry: false });
    setRemotePreferencesScope("https://host-b.example");
    expect(currentRemotePreferences().attachmentEntry).toBe(true);
    setRemotePreferencesScope("https://scope-a.example");
    expect(currentRemotePreferences().attachmentEntry).toBe(false);
  });

  it("v1 旧记录缺 attachmentEntry 字段时按 true 解析", () => {
    localStorage.setItem(
      remotePreferencesKey(),
      JSON.stringify({ version: 1, theme: "light", fontScale: 1.25, sound: false })
    );
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: false,
      attachmentEntry: true,
    });
  });

  it("附件说明文案（mobile.composer.attachHint）在设置页常显，无需展开", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByText(/附件将保存到用户项目目录/)).toBeTruthy();
    // 关闭开关后说明仍在（说明与开关状态无关）
    fireEvent.click(screen.getByTestId("attachment-pref-toggle"));
    expect(screen.getByText(/附件将保存到用户项目目录/)).toBeTruthy();
  });
});
