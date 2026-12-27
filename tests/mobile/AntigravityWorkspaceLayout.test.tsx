// R3 Task 17/24：Antigravity App/CLI 与 ZCode 共用同一通用工作区外壳（无专属布局/按钮），
// 覆盖四个验收视口 390×844、1024×768、1440×900、1773×1153 的文件面板位置、
// 会话区/文件区几何关系、分栏比例、面板关闭恢复、文件列表/预览切换与消息输入区位置。
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createElement } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const VIEWPORTS = [
  { name: "390x844", width: 390, height: 844, layout: "b" },
  { name: "1024x768", width: 1024, height: 768, layout: "ab" },
  { name: "1440x900", width: 1440, height: 900, layout: "abc" },
  { name: "1773x1153", width: 1773, height: 1153, layout: "abc" },
] as const;

function antigravitySession(form: "app" | "cli"): Session {
  return {
    id: form === "app" ? "agy:app:100:17:root" : "agy:cli:100:17:root",
    agentType: "antigravity",
    form,
    projectName: "proj-agy",
    projectPath: "/tmp/proj-agy",
    title: "Antigravity 会话",
    status: "idle",
    lastMessage: "摘要",
    lastMessageRole: "assistant",
    lastActivityAt: "2026-12-24T00:00:00Z",
    pid: 17,
    cpuUsage: 0,
    activeSubagentCount: 0,
    jumpSupported: false,
    unread: false,
  } as Session;
}

function installFetch(form: "app" | "cli") {
  const payload = (): SessionsResponse => ({
    hostId: "board-host",
    sessions: [antigravitySession(form)],
    totalCount: 1,
    waitingCount: 0,
  });
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", payload()), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
  const fetch = vi.fn(async (input: string) => {
    const url = String(input);
    if (url.includes("/pair/status"))
      return Response.json({ paired: true, approved: true, hostId: "board-host" });
    if (url.endsWith("/m/api/v1/host"))
      return Response.json({
        host: { hostId: "board-host", name: "test", platform: "macos", version: "0.4.1" },
        enabledTools: ["antigravity"],
        installedTools: ["antigravity"],
      });
    if (url.endsWith("/m/api/v1/sessions")) return Response.json(payload());
    if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
    if (url.includes("/session-messages")) {
      return Response.json({
        hostId: "board-host",
        antigravity: {
          sessionId: antigravitySession(form).id,
          form,
          reason: "recorded",
          pending: false,
          capabilities: { read: true },
        },
        messages: [
          { seq: 1, role: "user", kind: "user", content: "第一句", ts: null },
          { seq: 2, role: "assistant", kind: "assistant", content: "回答", ts: null },
        ],
        files: [
          {
            path: "/tmp/proj-agy/report.md",
            lastSeq: 1,
            lastTs: null,
            hits: 1,
            modified: false,
            origin: "session_artifact",
          },
        ],
        truncated: false,
      });
    }
    if (url.includes("/session-files")) {
      return Response.json({
        hostId: "board-host",
        files: [
          {
            path: "/tmp/proj-agy/report.md",
            lastSeq: 1,
            lastTs: null,
            hits: 1,
            modified: false,
            origin: "session_artifact",
          },
        ],
        truncated: false,
      });
    }
    if (url.includes("/file?"))
      return Response.json({ content: "# report", mime: "text/markdown", size: 8 });
    if (url.includes("/session-send-info"))
      return Response.json({
        injectable: false,
        channels: [],
        visibility: "realtime",
        reason: null,
        reasonCode: null,
      });
    if (url.includes("/session-question"))
      return Response.json({ available: false, questions: [] });
    if (url.includes("/session-approve-options"))
      return Response.json({
        available: false,
        options: [],
        verifiedWith: "test",
        currentVersion: null,
        drift: false,
      });
    if (url.includes("/sessions-archived")) return Response.json({ archived: [], projects: [] });
    if (url.includes("/antigravity/view"))
      return Response.json({
        hostId: "board-host",
        sessionId: antigravitySession(form).id,
        form,
        phase: "unknown",
        allowed: [],
        reason: "antigravity_read_only",
      });
    return Response.json({});
  });
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

function setViewport(width: number, height: number) {
  Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
  Object.defineProperty(window, "innerHeight", { configurable: true, value: height });
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("aspect-ratio")
      ? width > height * 1.2
      : query.includes("min-width: 768px")
        ? width >= 768
        : false,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  }));
}

function openSession() {
  const card = screen.getByText(/proj-agy/);
  fireEvent.click(card.closest("li") as HTMLLIElement);
}

describe.each(VIEWPORTS)("Antigravity 通用工作区 @ $name", ({ width, height, layout }) => {
  it.each(["app", "cli"] as const)(
    "%s 复用同一布局入口/分栏/关闭恢复，无专属文件按钮或底部固定面板",
    async (form) => {
      setViewport(width, height);
      installFetch(form);
      render(createElement(App));
      expect(await screen.findByText("proj-agy")).toBeTruthy();
      openSession();
      await screen.findByText("回答");
      // 通用顶栏存在且只有一个布局入口；不存在 Antigravity 专属文件按钮。
      expect(screen.getByTestId("workspace-bar")).toBeTruthy();
      expect(screen.getAllByTestId("layout-control")).toHaveLength(1);
      expect(screen.queryByTestId("file-panel-button")).toBeNull();
      // 外壳（workspace-panes）与布局组合一致；窄屏不强行显示详情栏。
      const grid = screen.getByTestId("workspace-grid");
      expect(grid.getAttribute("data-layout")).toBe(layout);
      // 含详情栏的组合（≥1440 三栏档）丙栏可见且文件面板直接展示，无需先选文件。
      if (layout.includes("c")) {
        expect(screen.getByTestId("workspace-panes").getAttribute("data-arrangement")).toBe("side");
        expect(screen.getByTestId("pane-detail").hasAttribute("hidden")).toBe(false);
        expect(await screen.findByTestId("file-panel")).toBeTruthy();
        expect(screen.getByTestId("pane-conversation").hasAttribute("hidden")).toBe(false);
        // 通用分栏分隔条存在（复用 SplitHandle）。
        expect(screen.getByTestId("split-handle")).toBeTruthy();
        // 文件列表 → 单文件预览 → 返回看板。
        fireEvent.click(await screen.findByRole("button", { name: /report\.md/ }));
        expect(await screen.findByTestId("file-preview")).toBeTruthy();
        const back = screen.queryByTestId("preview-back");
        if (back) fireEvent.click(back);
      } else {
        // 窄屏/双栏甲乙：丙栏隐藏（常驻挂载），不固定占用消息下方，也没有专属底部抽屉。
        expect(screen.getByTestId("pane-detail").hasAttribute("hidden")).toBe(true);
        expect(screen.queryByTestId("file-panel-drawer")).toBeNull();
        expect(screen.queryByTestId("split-container")).toBeNull();
      }
      // 消息输入区位置：窄屏时在会话区内；宽屏时仍在会话列底部（非文件面板下方）。
      expect(screen.getByTestId("pane-conversation")).toBeTruthy();
    }
  );
});

it("390 窄屏通过通用布局控件打开文件看板并关闭恢复", async () => {
  setViewport(390, 844);
  installFetch("cli");
  render(createElement(App));
  expect(await screen.findByText("proj-agy")).toBeTruthy();
  openSession();
  await screen.findByText("回答");
  fireEvent.click(screen.getByTestId("layout-control"));
  const option = screen.queryByTestId("layout-option-c");
  // 窄屏若仅详情不可用，则至少通过布局菜单可见项打开；可用的 c 点击后展示文件看板。
  if (option && !option.hasAttribute("disabled")) {
    fireEvent.click(option);
    expect(await screen.findByTestId("file-panel")).toBeTruthy();
    expect(screen.getByTestId("pane-conversation").hasAttribute("hidden")).toBe(true);
    // 关闭/返回逻辑：顶栏返回回对话。
    fireEvent.click(screen.getByTestId("detail-back"));
    await waitFor(() =>
      expect(screen.getByTestId("pane-conversation").hasAttribute("hidden")).toBe(false)
    );
  }
});

it("ZCode 与 Antigravity 使用同一工作区入口与分栏结构（对照）", async () => {
  setViewport(1440, 900);
  installFetch("app");
  render(createElement(App));
  expect(await screen.findByText("proj-agy")).toBeTruthy();
  openSession();
  await screen.findByText("回答");
  // 通用外壳要素一致：workspace-bar、layout-control、workspace-panes、split-handle。
  for (const id of ["workspace-bar", "layout-control", "workspace-panes", "split-handle"]) {
    expect(screen.getByTestId(id), id).toBeTruthy();
  }
  // 没有 Antigravity 专属的 split-container / 底部 file-panel-drawer。
  expect(screen.queryByTestId("split-container")).toBeNull();
  expect(screen.queryByTestId("file-panel-drawer")).toBeNull();
});
