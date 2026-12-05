// N11 / T09 / T13：真实 SessionDetail → FilePreview → 反查 → 返回集成链。
// 不以 message-render / artifact-links 的纯函数结果替代产品页接线；文件树载荷、
// 点击地址、预览读取、命中 DOM 与返回后的阅读位置均在这条链上断言。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import SessionDetail from "@/mobile/SessionDetail";
import { resetPreviewScrollAnchorsForTests } from "@/mobile/FilePreview";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { clearBookmarks } from "@/mobile/bookmarks";
import type { SessionFileEntry, SessionMessage } from "@/mobile/api";
import type { ProjectedArtifact, ProjectedMessage, ThreadProjection } from "@/mobile/codexIpcApi";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { MockIntersectionObserver } from "./intersectionObserverMock";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";

const HOST = "n11-integration-host";
const GENERIC_SESSION = "sess-n11-generic";
const CODEX_SESSION = "sess-n11-codex";
const SHARED_PATH = "/tmp/proj/docs/shared.md";
const UNLISTED_PATH = "/tmp/proj/docs/unlisted.md";

function makeSession(over: Partial<Session> = {}): Session {
  return {
    id: GENERIC_SESSION,
    agentType: "claude",
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: "N11 integration",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-12-05T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...over,
  };
}

function fileEntry(path: string): SessionFileEntry {
  return {
    path,
    fileKey: `key:${path}`,
    lastSeq: 1,
    lastTs: 1000,
    hits: 1,
    modified: false,
    origin: "tool_read",
  };
}

function genericMessage(
  over: Partial<SessionMessage> & Pick<SessionMessage, "seq" | "kind" | "content">
): SessionMessage {
  return {
    role: over.kind === "user" ? "user" : "assistant",
    ts: 1000 + over.seq,
    collapsed: over.kind === "thinking" || over.kind === "tool-call",
    ...over,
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
    turnId: "turn-n11",
    turnStatus: "completed",
    artifacts: [],
    turnImageCount: 0,
    omittedArtifactCount: 0,
    ...over,
  };
}

function projectedArtifact(
  over: Partial<ProjectedArtifact> & Pick<ProjectedArtifact, "artifactId">
): ProjectedArtifact {
  return {
    kind: "document",
    source: "file_change",
    path: null,
    url: null,
    fileKey: null,
    ordinal: 1,
    imageIndexInTurn: null,
    summary: null,
    sourceStatus: "completed",
    changeKind: "modify",
    unavailableReason: null,
    ...over,
  };
}

function projection(messages: ProjectedMessage[]): ThreadProjection {
  return {
    threadId: "thread-n11",
    revision: 7,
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
    historyToken: "history-n11",
  };
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

let genericMessages: SessionMessage[];
let fileEntries: SessionFileEntry[];
let fileBodies: Record<string, string>;
let fileRequests: URL[];
let sessionFileResponses: number;
let scrollSpy: ReturnType<typeof vi.fn>;

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  genericMessages = [];
  fileEntries = [];
  fileBodies = {};
  fileRequests = [];
  sessionFileResponses = 0;
  MockEventSource.reset();
  MockIntersectionObserver.install();
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: undefined,
  });
  scrollSpy = vi.fn();
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    configurable: true,
    writable: true,
    value: scrollSpy,
  });
  clearBookmarks(GENERIC_SESSION);
  clearBookmarks(CODEX_SESSION);
  window.localStorage.removeItem("mam-bookmarks");
  resetPreviewScrollAnchorsForTests();
  resetPairingEpochForTests();
  installConfirmedTarget({
    hostId: HOST,
    sessions: [
      [GENERIC_SESSION, "claude"],
      [CODEX_SESSION, "codex"],
    ],
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      const path = url.pathname;
      if (path.includes("/codex/thread/events")) return new Response("");
      if (path.includes("/codex/queue")) return json({ actions: [], blockedReasonCode: null });
      if (path.includes("/codex/thread/messages")) {
        return json({ status: "end", messages: [], historyToken: "", nextBefore: null });
      }
      if (path.includes("/codex/thread")) return json(projection([]));
      if (path.includes("/session-messages")) {
        return json({ messages: genericMessages, truncated: false, hostId: HOST });
      }
      if (path.includes("/session-files")) {
        sessionFileResponses += 1;
        return json({ files: fileEntries, truncated: false, hostId: HOST });
      }
      if (path.includes("/session-subagents")) return json({ subagents: [] });
      if (path.includes("/session-queue")) return json({ items: [] });
      if (path.includes("/session-approve-options")) {
        return json({
          available: false,
          options: [],
          verifiedWith: "t",
          currentVersion: null,
          drift: false,
        });
      }
      if (path.includes("/session-question")) {
        return json({ available: false, questions: [] });
      }
      if (path.includes("/session-send-info")) {
        return json({ injectable: false, channels: [], visibility: "none" });
      }
      if (path.endsWith("/file")) {
        fileRequests.push(url);
        const filePath = url.searchParams.get("path") ?? "";
        return json({
          content: fileBodies[filePath] ?? `# Preview\n\n${filePath}`,
          mime: filePath.endsWith(".md") ? "text/markdown" : "text/plain",
        });
      }
      if (path.endsWith("/host")) {
        return json({
          host: {
            hostId: HOST,
            name: "N11 host",
            platform: "macos",
            version: "1",
            bootId: "boot-n11",
          },
          enabledTools: [],
          installedTools: ["claude", "codex"],
        });
      }
      return json({});
    })
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  resetPreviewScrollAnchorsForTests();
  resetPairingEpochForTests();
});

async function mountGeneric(): Promise<void> {
  render(<SessionDetail session={makeSession()} expectedHostId={HOST} onBack={() => undefined} />);
  for (const message of genericMessages) {
    await screen.findByTestId(`msg-${message.seq}`);
  }
  await waitFor(() => expect(sessionFileResponses).toBeGreaterThan(0));
}

async function mountCodex(messages: ProjectedMessage[]): Promise<void> {
  render(
    <SessionDetail
      session={makeSession({
        id: CODEX_SESSION,
        agentType: "codex",
        form: "app",
        status: "idle",
      })}
      expectedHostId={HOST}
      onBack={() => undefined}
    />
  );
  const events = await waitFor(() => MockEventSource.latest());
  act(() => events.emit("snapshot", projection(messages)));
  await screen.findByTestId("codex-projection");
  await waitFor(() => expect(sessionFileResponses).toBeGreaterThan(0));
}

interface RoundTripOptions {
  message: HTMLElement;
  node: HTMLElement;
  path: string;
  fragment?: string;
  otherMessages?: HTMLElement[];
  otherNodes?: HTMLElement[];
  restoreScrollTop?: number;
}

/** 点击真实消息节点，走过预览读取、反查命中和「返回文件预览」整链。 */
async function exerciseRoundTrip({
  message,
  node,
  path,
  fragment,
  otherMessages = [],
  otherNodes = [],
  restoreScrollTop,
}: RoundTripOptions): Promise<void> {
  const messageId = message.getAttribute("data-message-id");
  expect(messageId).toBeTruthy();
  fireEvent.click(node);
  const preview = await screen.findByTestId("file-preview");
  expect(preview).toHaveAttribute("data-artifact-path", path);
  expect(preview).toHaveAttribute("data-artifact-message-id", messageId);
  await screen.findByTestId("preview-markdown");
  if (fragment !== undefined) {
    expect(screen.getByTestId("preview-fragment-notice")).toHaveTextContent(fragment);
  }
  if (restoreScrollTop !== undefined) {
    const content = screen.getByTestId("preview-content");
    content.scrollTop = restoreScrollTop;
    fireEvent.scroll(content);
  }

  fireEvent.click(screen.getByTestId("preview-locate"));
  await waitFor(() => expect(message).toHaveAttribute("data-jump-hit", "true"));
  await waitFor(() => expect(node).toHaveAttribute("data-jump-node", "true"));
  expect(screen.getByTestId("artifact-jump-banner")).toHaveAttribute("data-phase", "hit");
  for (const other of otherMessages) expect(other).not.toHaveAttribute("data-jump-hit");
  for (const other of otherNodes) expect(other).not.toHaveAttribute("data-jump-node");
  expect(scrollSpy).toHaveBeenCalled();

  fireEvent.click(screen.getByTestId("artifact-jump-return-preview"));
  const returned = await screen.findByTestId("file-preview");
  expect(returned).toHaveAttribute("data-artifact-path", path);
  expect(returned).toHaveAttribute("data-artifact-message-id", messageId);
  await screen.findByTestId("preview-markdown");
  if (restoreScrollTop !== undefined) {
    await waitFor(() =>
      expect(screen.getByTestId("preview-content").scrollTop).toBe(restoreScrollTop)
    );
  }
}

function closePreview(): void {
  fireEvent.click(screen.getByTestId("preview-close"));
  expect(screen.queryByTestId("file-preview")).toBeNull();
}

describe("N11 普通与通用过程消息的真实反查链", () => {
  it("ordinary assistant：跨消息同路径不同片段回到原消息和原节点，并可返回预览", async () => {
    genericMessages = [
      genericMessage({
        seq: 0,
        kind: "assistant",
        content: "[第一处](docs/shared.md#alpha) 与 [第二处](docs/shared.md#beta)",
      }),
      genericMessage({
        seq: 1,
        kind: "assistant",
        content: "后来再次提到 [第三处](docs/shared.md#gamma)",
      }),
    ];
    fileEntries = [fileEntry(SHARED_PATH)];
    fileBodies[SHARED_PATH] = "# Shared document";
    await mountGeneric();

    const original = screen.getByTestId("msg-0");
    const newer = screen.getByTestId("msg-1");
    const first = within(original).getByRole("button", { name: "第一处" });
    const second = within(original).getByRole("button", { name: "第二处" });
    const third = within(newer).getByRole("button", { name: "第三处" });

    await exerciseRoundTrip({
      message: original,
      node: first,
      path: SHARED_PATH,
      fragment: "alpha",
      otherMessages: [newer],
      otherNodes: [second, third],
    });
    closePreview();

    await exerciseRoundTrip({
      message: original,
      node: second,
      path: SHARED_PATH,
      fragment: "beta",
      otherMessages: [newer],
      otherNodes: [first, third],
    });
    closePreview();

    await exerciseRoundTrip({
      message: newer,
      node: third,
      path: SHARED_PATH,
      fragment: "gamma",
      otherMessages: [original],
      otherNodes: [first, second],
    });
  });

  it("tool-result：展开的工具输出正文链接完成预览、反查和返回", async () => {
    genericMessages = [
      genericMessage({
        seq: 0,
        kind: "tool-result",
        content: `工具输出 ${SHARED_PATH}`,
        collapsed: false,
      }),
    ];
    fileEntries = [fileEntry(SHARED_PATH)];
    await mountGeneric();
    const message = screen.getByTestId("msg-0");
    const link = await within(message).findByTestId("file-link");
    await exerciseRoundTrip({ message, node: link, path: SHARED_PATH });
  });

  it("thinking：点击后再次折叠，反查应先揭示原过程消息再命中链接并允许返回", async () => {
    genericMessages = [
      genericMessage({
        seq: 0,
        kind: "thinking",
        content: `检查 ${SHARED_PATH}`,
        collapsed: true,
      }),
    ];
    fileEntries = [fileEntry(SHARED_PATH)];
    await mountGeneric();
    const message = screen.getByTestId("msg-0");
    const toggle = screen.getByTestId("msg-0-toggle");
    expect(toggle).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(toggle);
    const link = await within(message).findByTestId("file-link");
    fireEvent.click(link);
    await screen.findByTestId("preview-markdown");

    // 预览期间用户可以重新收起过程；Locate 不能把仍在折叠的消息壳冒充命中。
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(within(message).queryByTestId("file-link")).toBeNull();
    fireEvent.click(screen.getByTestId("preview-locate"));

    await waitFor(() => expect(toggle).toHaveAttribute("aria-expanded", "true"), {
      timeout: 2500,
    });
    const revealed = await within(message).findByTestId("file-link");
    await waitFor(() => expect(message).toHaveAttribute("data-jump-hit", "true"));
    await waitFor(() => expect(revealed).toHaveAttribute("data-jump-node", "true"));
    fireEvent.click(screen.getByTestId("artifact-jump-return-preview"));
    await screen.findByTestId("preview-markdown");
    expect(screen.getByTestId("file-preview")).toHaveAttribute(
      "data-artifact-message-id",
      message.getAttribute("data-message-id")
    );
  });
});

describe("N11 原生附件与未列入文件树的 Markdown 链接", () => {
  it("native document artifact：附件卡预览后反查同一 artifact 节点并返回", async () => {
    fileEntries = [fileEntry(SHARED_PATH)];
    const message = projectedMessage({
      id: "native-document",
      kind: "fileChange",
      artifacts: [
        projectedArtifact({
          artifactId: "native-document-artifact",
          path: SHARED_PATH,
          fileKey: `key:${SHARED_PATH}`,
        }),
      ],
    });
    await mountCodex([message]);
    const rendered = await screen.findByTestId("codex-msg-native-document");
    const chip = within(rendered).getByTestId("artifact-chip-native-document-artifact");
    await exerciseRoundTrip({ message: rendered, node: chip, path: SHARED_PATH });
  });

  it("generic：有效 Markdown 文件链接不在 session-files 树中，仍能读取、精确反查并恢复阅读位置", async () => {
    genericMessages = [
      genericMessage({
        seq: 0,
        kind: "assistant",
        content: "[未列出指南](docs/unlisted.md#install)",
      }),
    ];
    fileEntries = [];
    fileBodies[UNLISTED_PATH] = "# Unlisted guide\n\nInstall from the authorized workspace.";
    await mountGeneric();

    // 先打开真实文件面板，证明该路径不是被误塞进 fixtures 的已知文件。
    fireEvent.click(screen.getByTestId("file-panel-button"));
    await screen.findByTestId("file-panel");
    await screen.findByTestId("panel-empty");
    expect(screen.queryAllByTestId(/^file-row-\d+$/)).toHaveLength(0);
    closePreview();

    const message = screen.getByTestId("msg-0");
    const link = within(message).getByRole("button", { name: "未列出指南" });
    expect(link).toHaveAttribute("data-file-path", UNLISTED_PATH);
    await exerciseRoundTrip({
      message,
      node: link,
      path: UNLISTED_PATH,
      fragment: "install",
      restoreScrollTop: 180,
    });
    expect(screen.getByTestId("preview-markdown")).toHaveTextContent("Unlisted guide");
    for (const request of fileRequests) {
      expect(request.searchParams.get("session_id")).toBe(GENERIC_SESSION);
      expect(request.searchParams.get("agent_type")).toBe("claude");
      expect(request.searchParams.get("expected_host_id")).toBe(HOST);
      expect(request.searchParams.get("path")).toBe(UNLISTED_PATH);
      expect(request.searchParams.has("fragment")).toBe(false);
    }
  });

  it("native：未列出链接的同路径不同片段仍按 messageId/nodeIdentity 精确反查", async () => {
    fileEntries = [];
    fileBodies[UNLISTED_PATH] = "# Native unlisted guide";
    const message = projectedMessage({
      id: "native-unlisted",
      text: "[原生第一处](docs/unlisted.md#one) 与 [原生第二处](docs/unlisted.md#two)",
    });
    await mountCodex([message]);
    const rendered = await screen.findByTestId("codex-msg-native-unlisted");
    const first = within(rendered).getByRole("button", { name: "原生第一处" });
    const second = within(rendered).getByRole("button", { name: "原生第二处" });
    await exerciseRoundTrip({
      message: rendered,
      node: second,
      path: UNLISTED_PATH,
      fragment: "two",
      otherNodes: [first],
    });
  });
});
