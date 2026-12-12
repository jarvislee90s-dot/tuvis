import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

const HOST = "codex-cli-readonly-host";
const SESSION: Session = {
  id: "codex-cli-readonly-session",
  agentType: "codex",
  projectName: "synthetic-cli",
  projectPath: "/tmp/synthetic-cli",
  title: "只读题文",
  gitBranch: null,
  githubUrl: null,
  status: "idle",
  lastMessage: null,
  lastMessageRole: null,
  lastActivityAt: "2026-12-05T00:00:00Z",
  pid: 4101,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "cli",
  jumpSupported: false,
  unread: false,
};

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

beforeEach(() => {
  installConfirmedTarget({ hostId: HOST, sessions: [[SESSION.id, "codex"]] });
  MockEventSource.reset();
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      if (
        url.pathname.endsWith("/session-messages") ||
        url.pathname.endsWith("/session-messages/guarded")
      ) {
        return Response.json({
          hostId: HOST,
          messages: [
            {
              seq: 0,
              role: "assistant",
              kind: "assistant",
              content: "是否继续？",
              ts: 1,
              collapsed: false,
              toolName: null,
              toolArgs: null,
            },
          ],
          truncated: false,
        });
      }
      if (
        url.pathname.endsWith("/session-files") ||
        url.pathname.endsWith("/session-files/guarded")
      ) {
        return Response.json({ hostId: HOST, files: [], truncated: false });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return Response.json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
      }
      if (url.pathname.endsWith("/session-question")) {
        return Response.json({ available: false, questions: [] });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        return Response.json({ available: false, options: [], verifiedWith: "test", drift: false });
      }
      if (url.pathname.endsWith("/session-subagents")) return Response.json({ subagents: [] });
      if (url.pathname.endsWith("/session-subagent-messages")) {
        return Response.json({ messages: [], truncated: false, supported: true });
      }
      if (url.pathname.endsWith("/session-queue/guarded")) {
        return Response.json({ hostId: HOST, items: [], truncated: false });
      }
      if (url.pathname.endsWith("/channel"))
        return Response.json({ via: "direct", limited: false });
      if (url.pathname.endsWith("/codex/thread")) return Response.json({}, { status: 404 });
      return Response.json({});
    })
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

describe("Codex CLI 只读题文的生产 SessionDetail 提示", () => {
  it("真实挂载显示到原终端处理提示，题文直显且不生成可答卡", async () => {
    render(<SessionDetail session={SESSION} onBack={vi.fn()} />);
    const hint = await screen.findByTestId("codex-cli-readonly-hint");
    expect(hint.textContent).toContain("请到原终端处理");
    await waitFor(() => expect(screen.getByText("是否继续？")).toBeTruthy(), { timeout: 5000 });
    expect(screen.queryByTestId("zcode-pending-submit")).toBeNull();
    expect(screen.queryByTestId("question-freetext-input")).toBeNull();
    expect(screen.queryByTestId("msg-0-toggle")).toBeNull();
  });
});
