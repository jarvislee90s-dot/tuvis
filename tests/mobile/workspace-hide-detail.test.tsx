import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import type { Session, SessionsResponse } from "@/types/session";
import type { WorkspaceLayout } from "@/mobile/workspace-layout";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

function sessionFixture(
  id: string,
  projectName: string,
  overrides: Partial<Session> = {}
): Session {
  return {
    id,
    agentType: "claude",
    projectName,
    projectPath: `/tmp/${projectName}`,
    title: `${projectName} 任务`,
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
    ...overrides,
  };
}

const SESSION_A = sessionFixture("sess-a", "proj-a");
const SESSION_WAITING = sessionFixture("sess-wait", "proj-wait", { status: "waiting" });

function sessionsPayload(sessions: Session[]): SessionsResponse {
  return { hostId: "board-test-host", sessions, totalCount: sessions.length, waitingCount: 0 };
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

function installFetch(options: { injectable?: boolean } = {}) {
  const injectable = options.injectable ?? true;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      const sessionId = url.searchParams.get("session_id") ?? "";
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
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-messages/guarded")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: `消息-${sessionId}`,
                ts: 1,
                collapsed: false,
              },
              {
                seq: 1,
                role: "assistant",
                kind: "assistant",
                content: `已修改 /tmp/proj/file.txt`,
                ts: 2,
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
              {
                path: "/tmp/proj/file.txt",
                lastSeq: 1,
                lastTs: 1000,
                hits: 1,
                modified: true,
                origin: "tool_write",
              },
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
      if (url.pathname.endsWith("/session-subagent-messages")) {
        return new Response(JSON.stringify({ messages: [], truncated: false, supported: true }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return new Response(
          JSON.stringify({
            injectable,
            channels: ["tmux"],
            visibility: "realtime",
            reason: injectable ? null : "终端当前不可注入",
            reasonCode: injectable ? null : "capability_unavailable",
          }),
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
      if (url.pathname.endsWith("/channel")) {
        return new Response(JSON.stringify({ via: "direct", limited: false }), { status: 200 });
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(sessionsPayload([SESSION_A, SESSION_WAITING])), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/sessions-archived")) {
        return new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

function setViewportWidth(width: number) {
  Object.defineProperty(window, "innerWidth", {
    configurable: true,
    writable: true,
    value: width,
  });
  act(() => {
    window.dispatchEvent(new Event("resize"));
  });
}
function openSession(projectName: string) {
  const text = screen.getByText(projectName);
  const card = text.closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

function chooseLayout(layout: WorkspaceLayout) {
  if (screen.queryByTestId("layout-control") === null) {
    fireEvent.click(screen.getByTestId("board-layout-open"));
    fireEvent.click(screen.getByTestId(`board-layout-option-${layout}`));
    return;
  }
  fireEvent.click(screen.getByTestId("layout-control"));
  fireEvent.click(screen.getByTestId(`layout-option-${layout}`));
}

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
beforeEach(() => {
  MockEventSource.reset();
  setViewportWidth(1024);
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

async function openFile() {
  installSse(sessionsPayload([SESSION_A]));
  installFetch();
  render(<App />);
  await screen.findByText("proj-a");
  openSession("proj-a");
  await screen.findByTestId("session-detail");
  expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
  fireEvent.click(await screen.findByTestId("file-link"));
  await screen.findByTestId("file-preview");
  expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
}

describe("文件预览关闭时的工作区布局", () => {
  it("双栏入场后打开文件，关闭时恢复甲乙", async () => {
    await openFile();
    fireEvent.click(screen.getByTestId("preview-close"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
  });

  it("打开文件后手选布局，关闭时遵循手选后的关闭规则", async () => {
    await openFile();
    chooseLayout("bc");
    fireEvent.click(screen.getByTestId("preview-close"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
  });

  it("预览期间跨三栏档再回双栏，关闭时不恢复失效的甲乙布局", async () => {
    await openFile();
    setViewportWidth(1400);
    setViewportWidth(1000);
    expect(screen.getByTestId("file-preview")).toBeVisible();
    fireEvent.click(screen.getByTestId("preview-close"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
  });

  it("打开文件后缩窄至单栏档，关闭时不恢复旧双栏组合", async () => {
    await openFile();
    setViewportWidth(500);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    fireEvent.click(screen.getByTestId("preview-close"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    expect(screen.getByTestId("pane-conversation").hidden).toBe(false);
  });
});
