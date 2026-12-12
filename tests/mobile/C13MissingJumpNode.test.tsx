import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { MockIntersectionObserver } from "./intersectionObserverMock";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";

it("引用消息存在但文件节点缺失时不显示定位命中", async () => {
  MockEventSource.reset();
  MockIntersectionObserver.install();
  vi.stubGlobal("EventSource", MockEventSource);
  // C04 / C-1：Codex 线程读面需完整目标身份（主机 + 工具）。
  installConfirmedTarget({ sessions: [["sess-codex", "codex"]] });
  const path = "/tmp/proj/notes.md";
  const json = (body: object) =>
    new Response(JSON.stringify({ hostId: "test-confirmed-host", ...body }), { status: 200 });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/codex/thread/events")) return new Response("");
      if (url.includes("/codex/queue")) return json({ actions: [], blockedReasonCode: null });
      if (url.includes("/codex/thread")) return json({});
      if (url.includes("/session-files"))
        return json({
          files: [
            {
              path,
              fileKey: `k-${path}`,
              lastSeq: 1,
              lastTs: 1000,
              hits: 1,
              modified: false,
              origin: "user",
            },
          ],
          truncated: false,
        });
      if (url.includes("/session-messages")) return json({ messages: [], truncated: false });
      if (url.includes("/session-subagents")) return json({ subagents: [] });
      if (url.includes("/session-queue")) return json({ items: [] });
      if (url.includes("/session-question")) return json({ available: false, questions: [] });
      if (url.includes("/session-send-info"))
        return json({ injectable: false, channels: [], visibility: "none" });
      return json({});
    })
  );
  const session: Session = {
    id: "sess-codex",
    agentType: "codex",
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: "codex",
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-10-20T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
  };
  render(<SessionDetail session={session} onBack={() => {}} />);
  const es = await waitFor(() => MockEventSource.latest());
  act(() =>
    es.emit("snapshot", {
      threadId: "thread-1",
      revision: 5,
      stale: false,
      availability: "controllable",
      capabilities: {
        send: true,
        state: true,
        command: true,
        permissions: false,
        blockingInput: true,
      },
      runtimeStatus: "idle",
      contentState: "ready",
      messages: [
        {
          id: "m1",
          role: "user",
          kind: "userMessage",
          text: `看 ${path}`,
          ts: null,
          turnId: "turn-1",
          artifacts: [],
          turnImageCount: 0,
          omittedArtifactCount: 0,
        },
      ],
      truncated: false,
      pending: [],
      historyToken: "hist-1",
    })
  );
  const messageNode = await screen.findByTestId("codex-msg-m1");
  const fileNode = await screen.findByTestId("file-link");
  fileNode.remove();
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByTestId("file-row-0-locate"));
  const banner = await screen.findByTestId("artifact-jump-banner");
  await waitFor(() => expect(["failed", "miss"]).toContain(banner.getAttribute("data-phase")), {
    timeout: 3000,
  });
  expect(messageNode.getAttribute("data-jump-hit")).toBeNull();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});
