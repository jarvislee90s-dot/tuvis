// 仅供脱敏渲染截图使用：模拟配对/看板/消息/文件端点，渲染移动端通用工作区。
import ReactDOM from "react-dom/client";
import i18n from "@/i18n";
import "@/mobile/mobile.css";
import App from "@/mobile/App";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import {
  setRemotePreferencesScope,
  updateRemotePreferences,
  type MessageReadingPreferences,
} from "@/mobile/remote-preferences";

const params = new URLSearchParams(window.location.search);
const reading = params.get("reading") === "1";
const archive = params.get("archive") === "1";
const language = params.get("lang") === "en" ? "en" : "zh";
const mode = params.get("form");
const tool = mode === "zcode" || mode === "codex" || mode === "opencode" ? mode : "antigravity";
const form = mode === "app" || tool === "codex" ? "app" : "cli";
const savedApp = mode === "app" && !archive && params.get("saved") === "1";
// 仅测无活体时主机入口的布局，模拟环境禁止打开真实外链。
if (savedApp) window.open = () => null;
const draft =
  !reading && !archive && form === "cli" && tool === "antigravity" ? params.get("draft") : null;
const sendState = reading || archive || draft ? "" : (params.get("state") ?? "");
let restored = false;
if (draft === "blocked" || draft === "weak") {
  // 只在用户要求重查后改变下一次只读结果，轮询、切栏和失焦都不会授予资格。
  window.addEventListener(
    "click",
    (event) => {
      if (event.target instanceof Element && event.target.closest('[data-testid="agy-recheck"]'))
        restored = true;
    },
    true
  );
}
const sid = tool === "antigravity" ? `agy:${form}:100:17:root` : `${tool}-sess-1`;
const toolName = {
  zcode: "ZCode",
  antigravity: "Antigravity",
  codex: "Codex",
  opencode: "OpenCode",
}[tool];
const session = {
  id: sid,
  agentType: tool,
  form,
  projectName: tool === "zcode" ? "proj-zcode" : "proj-agy",
  projectPath: tool === "zcode" ? "/tmp/proj-zcode" : "/tmp/proj-agy",
  title: `${toolName} ${language === "en" ? "session" : "会话"}`,
  status: "idle",
  lastMessage: "摘要",
  lastMessageRole: "assistant",
  lastActivityAt: "2026-12-24T00:00:00Z",
  pid: savedApp ? undefined : 17,
  cpuUsage: 0,
  activeSubagentCount: 0,
  jumpSupported: false,
  unread: false,
};
const sessions = { hostId: "board-host", sessions: [session], totalCount: 1, waitingCount: 0 };
const files = [
  {
    path: "/tmp/proj-agy/report.md",
    lastSeq: 3,
    lastTs: null,
    hits: 1,
    modified: false,
    origin: "session_artifact",
  },
  {
    path: "/tmp/proj-agy/src/main.ts",
    lastSeq: 2,
    lastTs: null,
    hits: 2,
    modified: true,
    origin: "tool_write",
  },
  {
    path: "/tmp/proj-agy/notes.txt",
    lastSeq: 1,
    lastTs: null,
    hits: 1,
    modified: false,
    origin: "tool_read",
  },
];
// B10 只用合成样本，包含短气泡、跨年、缺时、跨日、长消息和独立代码复制。
const today = new Date();
const day = (offset: number) =>
  new Date(today.getFullYear(), today.getMonth(), today.getDate() + offset, 9, 8, 7).getTime();
const long =
  language === "en"
    ? "Review the **report** and confirm which files changed. Keep the original formatting."
    : "检查这份**报告**，确认哪些文件有变化，并保留正文的原始格式。";
function message(seq: number, role: "assistant" | "user", content: string, ts: number | null) {
  return { seq, role, kind: role, content, ts, collapsed: false };
}
const messages = draft
  ? [
      message(1, "user", "hi", null),
      message(
        2,
        "assistant",
        language === "en" ? "Hello! How can I help?" : "你好！有什么可以帮你？",
        null
      ),
    ]
  : reading
    ? [
        message(1, "user", "OK", new Date(today.getFullYear() - 1, 11, 30, 11, 12, 13).getTime()),
        message(2, "assistant", language === "en" ? "Ready." : "好的。", day(-1)),
        message(3, "assistant", language === "en" ? "No timestamp." : "无来源时间。", null),
        message(4, "user", long, day(0)),
        message(5, "assistant", long + "\n\n```ts\nconst n = 42;\n```", day(0) + 60000),
      ]
    : [
        message(1, "user", "请总结这个项目", null),
        message(2, "assistant", "已整理报告与文件。", null),
      ];
const codexSnapshot = {
  hostId: "board-host",
  threadId: sid,
  revision: 1,
  stale: false,
  availability: "read_only",
  capabilities: {
    send: false,
    state: true,
    command: false,
    permissions: false,
    blockingInput: false,
  },
  runtimeStatus: "idle",
  contentState: "ready",
  pending: [],
  truncated: false,
  messages: messages.map(({ seq, role, content, ts }) => ({
    id: "m" + seq,
    role,
    text: content,
    ts,
    kind: role === "user" ? "userMessage" : "agentMessage",
  })),
};
window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = new URL(String(input), window.location.origin);
  if (url.pathname.endsWith("/pair/status"))
    return Response.json({ paired: true, approved: true, hostId: "board-host" });
  if (url.pathname.endsWith("/host"))
    return Response.json({
      host: { hostId: "board-host", name: "demo", platform: "macos", version: "0.4.1" },
      enabledTools: [tool],
      installedTools: [tool],
      manualLanguage: language,
    });
  if (url.pathname.endsWith("/sessions")) return Response.json(sessions);
  const draftScope = draft && (draft !== "weak" || restored) ? "a".repeat(64) : undefined;
  if (savedApp && url.pathname.endsWith("/antigravity/official"))
    return Response.json({
      hostId: "board-host",
      officialUrl: "https://antigravity.google.com/r/tuvis-layout-sample",
    });
  if (url.pathname.endsWith("/session-messages/guarded")) {
    if (savedApp) return new Response(null, { status: 409 });
    if (tool !== "antigravity")
      return Response.json({ hostId: "board-host", messages, truncated: false });
    return Response.json({
      hostId: "board-host",
      antigravity: {
        sessionId: sid,
        archiveVersion: archive ? "b10" : undefined,
        draftScope,
        operationStatus:
          draft && !restored && draft !== "503"
            ? {
                send: {
                  availability: "unknown",
                  reasonCode: draft === "unknown" ? "turn_unknown" : "contract_unknown",
                  recovery: "recheck",
                  generationRef: "demo",
                },
              }
            : undefined,
        form,
        reason: "recorded",
        pending: false,
        capabilities: { read: true },
        control:
          archive || (draft && !restored && draft !== "503")
            ? undefined
            : {
                draftScope,
                hostId: "board-host",
                sessionId: sid,
                form,
                phase: "unknown",
                allowed: [],
                reason: "antigravity_read_only",
              },
      },
      messages,
      files,
      truncated: false,
    });
  }
  if (url.pathname.endsWith("/session-files/guarded"))
    return Response.json({ hostId: "board-host", files, truncated: false });
  if (url.pathname.endsWith("/file"))
    return Response.json({ content: "# 报告\n\n脱敏模拟内容", mime: "text/markdown", size: 20 });
  if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
  if (url.pathname.endsWith("/antigravity/view")) {
    if (draft === "503") return new Response(null, { status: 503 });
    if (sendState || restored)
      return Response.json({
        draftScope,
        hostId: "board-host",
        sessionId: sid,
        form,
        binding: "binding-demo",
        viewId: "view-demo",
        phase: "idle",
        allowed: ["send"],
      });
    return Response.json({
      hostId: "board-host",
      sessionId: sid,
      form,
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
    });
  }
  if (url.pathname.endsWith("/antigravity/actions") && (sendState || restored))
    return Response.json({
      hostId: "board-host",
      sessionId: sid,
      actionId: JSON.parse(String(init?.body)).actionId,
      state: sendState || "applied",
    });
  if (url.pathname.endsWith("/antigravity/receipt") && (sendState || restored))
    return Response.json({
      hostId: "board-host",
      sessionId: sid,
      actionId: url.searchParams.get("action_id"),
      state: sendState || "applied",
    });
  if (url.pathname.endsWith("/codex/thread")) return Response.json(codexSnapshot);
  if (url.pathname.endsWith("/opencode/view"))
    return Response.json({
      hostId: "board-host",
      sessionId: sid,
      bindingToken: "b10",
      routeVersion: 1,
      revision: 1,
      complete: true,
      capabilities: {},
      messages,
      files: {},
      pending: [],
      inbox: [],
      runtimeState: "ready",
      route: "opencode_native",
      routeReasonCode: null,
      messageIds: Object.fromEntries(messages.map((m) => [m.seq, "m" + m.seq])),
    });
  if (url.pathname.endsWith("/session-send-info"))
    return Response.json({
      injectable: false,
      ...(tool === "opencode" ? { interactionRoute: "opencode_native" } : {}),
      channels: [],
      visibility: "realtime",
      reason: null,
      reasonCode: null,
    });
  if (url.pathname.endsWith("/session-question"))
    return Response.json({ available: false, questions: [] });
  if (url.pathname.endsWith("/session-approve-options"))
    return Response.json({
      available: false,
      options: [],
      verifiedWith: "test",
      currentVersion: null,
      drift: false,
    });
  if (url.pathname.endsWith("/sessions-archived"))
    return Response.json({ archived: [], projects: [] });
  // 未列出的请求同样不得落到真实服务。
  return Response.json({}, { status: 404 });
};
// 模拟 SSE 快照
class FakeES extends EventTarget {
  onerror: ((this: EventSource, ev: Event) => unknown) | null = null;
  constructor(_url: string) {
    super();
    setTimeout(() => {
      const payload = _url.includes("/codex/thread/events") ? codexSnapshot : sessions;
      const ev = new MessageEvent("snapshot", { data: JSON.stringify(payload) });
      this.dispatchEvent(ev);
    }, 10);
  }
  close() {}
  addEventListener(type: string, listener: EventListenerOrEventListenerObject, options?: unknown) {
    super.addEventListener(type, listener, options);
  }
  removeEventListener(
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: unknown
  ) {
    super.removeEventListener(type, listener, options);
  }
}
(window as unknown as { EventSource: unknown }).EventSource = FakeES;

function applyReadingSample() {
  if (!reading) return;
  const option = params.get("time");
  updateRemotePreferences({
    textSize: params.get("size") === "large" ? "large" : "standard",
    messageTime: option === "off" || option === "user" || option === "assistant" ? option : "both",
    messageTimeRange: params.get("range") === "lastPerRole" ? "lastPerRole" : "each",
    showMessageRole: params.get("role") === "1",
  });
  // 真实浏览器可在同一组已挂载的消息上切换显示，消除重载和滚动位置干扰。
  window.addEventListener("b10-reading", (event) => {
    const { messageTime, messageTimeRange, showMessageRole } = (
      event as CustomEvent<Partial<MessageReadingPreferences>>
    ).detail;
    updateRemotePreferences({ messageTime, messageTimeRange, showMessageRole });
  });
}

void i18n.changeLanguage(language).then(() => {
  const root = ReactDOM.createRoot(document.getElementById("root") as HTMLElement);
  if (archive) {
    setRemotePreferencesScope(window.location.origin + "|board-host");
    applyReadingSample();
    root.render(
      <ArchiveDetail
        session={{
          sessionId: sid,
          agentType: tool,
          form,
          projectName: session.projectName,
          projectPath: session.projectPath,
          title: session.title,
          lastSeenAt: session.lastActivityAt,
          lastStatus: "idle",
          archiveVersion: "b10",
        }}
        hostId="board-host"
        onBack={() => {}}
      />
    );
    return;
  }
  root.render(<App />);
  // 自动打开会话卡片，便于截图工作区布局
  setTimeout(() => {
    applyReadingSample();
    const card = document.querySelector("li");
    card?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  }, 400);
  if (sendState && sendState !== "idle") {
    setTimeout(() => {
      const box = document.querySelector("textarea");
      if (box) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set;
        setter?.call(box, "测试消息（模拟）");
        box.dispatchEvent(new Event("input", { bubbles: true }));
      }
      setTimeout(() => {
        const buttons = Array.from(document.querySelectorAll("button"));
        const send = buttons.find((b) => b.textContent?.trim() === "发送");
        send?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      }, 200);
    }, 1200);
  }
});
