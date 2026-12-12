// C09：SessionDetail × 折叠过程段定位揭示。
// 覆盖 artifact jump 路径：目标消息在折叠执行段内 → 先揭示所属段/条目，等
// `[data-message-id]` 出现后 scrollIntoView + 高亮标记（data-jump-hit）。
// 书签 seq 路径（scrollAnchorIntoView 的 setRevealTarget({seq})）的集成未覆盖，
// 原因见 TurnActivityGroup.test.tsx 的 reveal={seq} 组件级用例与本次报告。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import SessionDetail from "@/mobile/SessionDetail";
import type { ProjectedMessage, ThreadProjection } from "@/mobile/codexIpcApi";
import type { SessionFileEntry, SessionMessage } from "@/mobile/api";
import { BOOKMARK_COLORS, clearBookmarks, messageAnchor } from "@/mobile/bookmarks";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { MockIntersectionObserver } from "./intersectionObserverMock";

function makeSession(over: Partial<Session> = {}): Session {
  return {
    id: "sess-codex",
    agentType: "codex",
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: "codex 会话",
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
    ...over,
  };
}

const FILE_PATH = "/tmp/proj/notes.md";

function fileEntry(): SessionFileEntry {
  return {
    path: FILE_PATH,
    fileKey: `k-${FILE_PATH}`,
    lastSeq: 1,
    lastTs: 1000,
    hits: 1,
    modified: false,
    origin: "tool_write",
  };
}

function projectedMessage(
  over: Partial<ProjectedMessage> & Pick<ProjectedMessage, "id">
): ProjectedMessage {
  return {
    role: "assistant",
    kind: "agentMessage",
    text: "",
    ts: null,
    turnId: "turn-1",
    turnStatus: "completed",
    artifacts: [],
    turnImageCount: 0,
    omittedArtifactCount: 0,
    ...over,
  };
}

/** 合成回合：用户 → 一条 commandExecution（折叠进执行段，带文件附件）→ 最终正文 */
function foldedTurn(): ProjectedMessage[] {
  return [
    projectedMessage({ id: "u1", role: "user", kind: "userMessage", text: "请写 notes" }),
    projectedMessage({
      id: "exec1",
      kind: "commandExecution",
      text: "",
      commandExecution: {
        command: "echo hi > notes.md",
        cwd: "/tmp/proj",
        output: "ok",
        status: "completed",
        exitCode: 0,
        redacted: false,
        truncated: false,
      },
      artifacts: [
        {
          artifactId: "art-1",
          kind: "document",
          source: "file_change",
          path: FILE_PATH,
          url: null,
          fileKey: `k-${FILE_PATH}`,
          ordinal: 1,
          imageIndexInTurn: null,
          summary: null,
          sourceStatus: "completed",
          changeKind: "modify",
          unavailableReason: null,
        },
      ],
    }),
    projectedMessage({ id: "a1", text: "已完成" }),
  ];
}

function projection(messages: ProjectedMessage[]): ThreadProjection {
  return {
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
    messages,
    truncated: false,
    pending: [],
    historyToken: "hist-1",
  };
}

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status });
}

let scrollSpy: ReturnType<typeof vi.fn>;
/** 通用消息源（普通会话书签路径用；缺省空 = 不影响 codex 用例） */
let genericMessages: SessionMessage[];

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  MockEventSource.reset();
  MockIntersectionObserver.install();
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  // C04 / C-1：Codex 线程读面需完整目标身份（主机 + 工具）。
  installConfirmedTarget({ hostId: "boot-host", sessions: [["sess-codex", "codex"]] });
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    configurable: true,
    value: undefined,
  });
  clearBookmarks("sess-cli");
  window.localStorage.removeItem("mam-bookmarks");
  genericMessages = [];
  scrollSpy = vi.fn();
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    value: scrollSpy,
    configurable: true,
    writable: true,
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/host")) {
        return json({
          host: {
            hostId: "boot-host",
            name: "n",
            platform: "windows",
            version: "0",
            bootId: "boot-reveal",
          },
          enabledTools: [],
          installedTools: ["claude"],
        });
      }
      if (url.includes("/codex/thread/events")) return new Response("", { status: 200 });
      if (url.includes("/codex/queue")) return json({ actions: [], blockedReasonCode: null });
      if (url.includes("/codex/thread/messages")) {
        return json({ status: "end", messages: [], historyToken: "", nextBefore: null });
      }
      if (url.includes("/codex/thread")) return json(projection([]));
      if (url.includes("/session-messages")) {
        return json({ hostId: "boot-host", messages: genericMessages, truncated: false });
      }
      if (url.includes("/session-files"))
        return json({ hostId: "boot-host", files: [fileEntry()], truncated: false });
      if (url.includes("/session-subagents")) return json({ subagents: [] });
      if (url.includes("/session-queue")) return json({ hostId: "boot-host", items: [] });
      if (url.includes("/session-approve-options")) {
        return json({
          available: false,
          options: [],
          verifiedWith: "t",
          currentVersion: null,
          drift: false,
        });
      }
      if (url.includes("/session-question")) return json({ available: false, questions: [] });
      if (url.includes("/session-send-info")) {
        return json({ injectable: false, channels: [], visibility: "none" });
      }
      if (url.includes("/file?")) return json({ content: "x", mime: "text/plain" });
      return json({});
    })
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

describe("SessionDetail × 折叠段定位揭示（C09）", () => {
  it("文件面板定位目标在折叠执行段内：先展开段与条目，目标出现后 scrollIntoView 并高亮", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", projection(foldedTurn())));

    // 前置：用户与最终正文可见，执行段默认收起、目标消息不在 DOM
    await screen.findByTestId("codex-msg-a1");
    const segmentToggle = await screen.findByTestId("turn-activity-segment-toggle-turn-1-1");
    expect(segmentToggle.getAttribute("aria-expanded")).toBe("false");
    expect(document.querySelector('[data-message-id="exec1"]')).toBeNull();
    expect(scrollSpy).not.toHaveBeenCalled();

    // 触发定位：文件面板 → 该文件的来源（定位）按钮
    fireEvent.click(screen.getByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("file-row-0-locate"));

    // 段与内层条目被揭示，目标容器出现
    await waitFor(() => expect(document.querySelector('[data-message-id="exec1"]')).not.toBeNull());
    expect(
      screen.getByTestId("turn-activity-segment-toggle-turn-1-1").getAttribute("aria-expanded")
    ).toBe("true");
    expect(
      screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0").getAttribute("aria-expanded")
    ).toBe("true");

    // 滚动 + 高亮标记落在目标容器
    await waitFor(() => expect(scrollSpy).toHaveBeenCalled());
    const target = document.querySelector<HTMLElement>('[data-message-id="exec1"]')!;
    await waitFor(() => expect(target.getAttribute("data-jump-hit")).toBe("true"));
  });
});

// ============================================================
// C09 · 普通会话书签定位：`[data-seq]` 壳存在 ≠ 正文挂载
// ============================================================
describe("SessionDetail × 普通会话书签定位（C09）", () => {
  function cliSession(): Session {
    return makeSession({
      id: "sess-cli",
      agentType: "claude",
      form: "cli",
      status: "processing",
    });
  }

  function cliMsg(
    over: Partial<SessionMessage> & Pick<SessionMessage, "seq" | "kind" | "content">
  ): SessionMessage {
    return {
      role: over.kind === "user" ? "user" : "assistant",
      ts: 1000,
      collapsed: over.kind === "tool-call" || over.kind === "thinking",
      ...over,
    };
  }

  function seedBookmark(anchor: string) {
    window.localStorage.setItem(
      "mam-bookmarks",
      JSON.stringify({
        bootId: "boot-reveal",
        sessions: {
          "sess-cli": [{ color: BOOKMARK_COLORS[1], seq: 1, anchor, preview: "折叠目标" }],
        },
      })
    );
  }

  it("折叠消息的壳已在 DOM（[data-seq] 存在）→ 点书签先展开正文，再滚到真实正文节点（不拿壳冒充命中）", async () => {
    const folded = cliMsg({
      seq: 1,
      kind: "thinking",
      content: "折叠目标正文",
      collapsed: true,
    });
    genericMessages = [cliMsg({ seq: 0, kind: "user", content: "问一句" }), folded];
    seedBookmark(messageAnchor(folded));

    const { container } = render(<SessionDetail session={cliSession()} onBack={() => {}} />);
    // 前置：壳 `[data-seq="1"]` 已在 DOM，但正文宿主 data-msg-body 未挂载（折叠态）
    const shell = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('[data-seq="1"]');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(shell.querySelector("[data-msg-body]")).toBeNull();
    expect(scrollSpy).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTestId(`bookmark-dot-${BOOKMARK_COLORS[1]}`));

    // 真实正文节点出现（折叠被揭示），滚动落在它身上——不是落在 [data-seq] 壳上
    const body = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('[data-seq="1"] [data-msg-body="1"]');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(body.textContent).toContain("折叠目标正文");
    await waitFor(() => expect(scrollSpy).toHaveBeenCalled());
    expect(scrollSpy.mock.instances[0]).toBe(body);
    expect(scrollSpy).not.toHaveBeenCalledWith(expect.objectContaining({}), expect.anything());
    expect(scrollSpy.mock.instances).not.toContain(shell);
    // 占位展开态同步反映在切换头上
    expect(screen.getByTestId("msg-1-toggle").getAttribute("aria-expanded")).toBe("true");
  });

  it("帧缓冲耗尽、正文仍未挂载：如实报 miss（不把壳当命中、不谎报已定位）", async () => {
    const folded = cliMsg({
      seq: 1,
      kind: "tool-call",
      content: "目标正文",
      toolName: "Bash",
      collapsed: true,
    });
    genericMessages = [cliMsg({ seq: 0, kind: "user", content: "问一句" }), folded];
    seedBookmark(messageAnchor(folded));

    // 同步帧泵：揭示触发的 React 提交发生在 click 的 act 收尾之后，而每帧尝试
    // 都在提交前同步执行 → 帧预算在正文落地前耗尽 = 真实的「等待窗口内没等到
    // 正文」；此时必须报失败，绝不能因为壳在场就报成功。
    const rafSpy = vi
      .spyOn(window, "requestAnimationFrame")
      .mockImplementation((cb: FrameRequestCallback) => {
        cb(0);
        return 1;
      });
    try {
      const { container } = render(<SessionDetail session={cliSession()} onBack={() => {}} />);
      await waitFor(() => expect(container.querySelector('[data-seq="1"]')).not.toBeNull());
      fireEvent.click(screen.getByTestId(`bookmark-dot-${BOOKMARK_COLORS[1]}`));

      // 独立失败提示出现（不是「已到最早」）；未发生任何 scrollIntoView
      await waitFor(() => expect(screen.getByTestId("bookmark-jump-failed")).toBeTruthy());
      expect(screen.queryByTestId("bookmark-jump-miss")).toBeNull();
      expect(scrollSpy).not.toHaveBeenCalled();
    } finally {
      rafSpy.mockRestore();
    }
  });

  it("切会话后旧目标的迟到揭示帧不抢新会话滚动位置", async () => {
    const folded = cliMsg({
      seq: 1,
      kind: "thinking",
      content: "旧会话折叠目标",
      collapsed: true,
    });
    genericMessages = [cliMsg({ seq: 0, kind: "user", content: "问一句" }), folded];
    seedBookmark(messageAnchor(folded));

    // 帧回调排队不执行：模拟「揭示仍在等正文」的窗口
    let queued: FrameRequestCallback | null = null;
    const rafSpy = vi
      .spyOn(window, "requestAnimationFrame")
      .mockImplementation((cb: FrameRequestCallback) => {
        queued = cb;
        return 1;
      });
    try {
      const { rerender } = render(<SessionDetail session={cliSession()} onBack={() => {}} />);
      await waitFor(() => expect(document.querySelector('[data-seq="1"]')).not.toBeNull());
      fireEvent.click(screen.getByTestId(`bookmark-dot-${BOOKMARK_COLORS[1]}`));
      // 揭示已发起、正文尚未出现（在等帧）
      expect(scrollSpy).not.toHaveBeenCalled();
      const pendingFrame = queued as FrameRequestCallback | null;
      expect(pendingFrame).not.toBeNull();

      // 切到另一会话（生产里由 workspaceKey 重挂，这里直接换 session 身份）
      rerender(
        <SessionDetail
          session={makeSession({ id: "sess-cli-other", agentType: "claude", form: "cli" })}
          onBack={() => {}}
        />
      );

      // 旧会话的迟到帧此刻才执行：必须自行放弃，不得滚动新会话
      act(() => {
        (pendingFrame as FrameRequestCallback)(0);
      });
      expect(scrollSpy).not.toHaveBeenCalled();
    } finally {
      rafSpy.mockRestore();
    }
  });
});
