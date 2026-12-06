// 隔离浏览器验收专用：仅 127.0.0.1、合成数据、内存状态，不读真实 Tuvis/CLI。
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const HOST_ID = "isolated-smoke-host";
const LIMIT = 20 * 1024 * 1024;
const SESSION_ID = "isolated-smoke-session";
const CODEX_SESSION_ID = "isolated-codex-session";
const ZCODE_SESSION_ID = "isolated-zcode-session";
const ROOT = "/work/isolated-smoke";
const FILES = {
  readme: `${ROOT}/README.md`,
  large: `${ROOT}/large.txt`,
  exact: `${ROOT}/exact-20mib.txt`,
  over: `${ROOT}/over-20mib.txt`,
  tiff: `${ROOT}/pixel.tif`,
};
const DEFAULT_APPEARANCE = {
  theme: "system",
  textSize: "standard",
  uiScale: 100,
  daySkin: "lpaper",
  nightSkin: "npaper",
  font: "std",
  radius: 12,
  accent: "edge",
};

function makeSession(overrides) {
  return {
    id: SESSION_ID,
    agentType: "claude",
    projectName: "isolated-smoke",
    projectPath: ROOT,
    title: "隔离工作区与阅读验收",
    gitBranch: "synthetic/controlled",
    githubUrl: null,
    status: "processing",
    lastMessage: "仅合成数据",
    lastMessageRole: "assistant",
    lastActivityAt: "2026-12-05T00:00:00Z",
    pid: 4101,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

const sessions = [
  makeSession({}),
  makeSession({
    id: CODEX_SESSION_ID,
    agentType: "codex",
    title: "Codex CLI 只读题文",
    pid: 4102,
  }),
  makeSession({
    id: ZCODE_SESSION_ID,
    agentType: "zcode",
    title: "ZCode 原生 pending 与发送",
    pid: 4103,
  }),
];

const assistantMarkdown = [
  "第一段 **原始 Markdown**，用于整条复制。",
  "",
  "```json",
  '{"path":"/work/isolated-smoke/README.md"}',
  "```",
  "",
  `第二段 [打开 README](${FILES.readme}#proof)，行内命令 \`pnpm check\` 与代码块复制互不影响。`,
  "",
  "末尾仍属于同一条助手消息。",
].join("\n");
const genericMessages = [
  { seq: 0, role: "user", kind: "user", content: "请核对隔离工作区。", ts: 1, collapsed: false },
  {
    seq: 1,
    role: "assistant",
    kind: "thinking",
    content: `分析过程链接 ${FILES.readme}#thinking`,
    ts: 2,
    collapsed: true,
  },
  {
    seq: 2,
    role: "assistant",
    kind: "assistant",
    content: assistantMarkdown,
    ts: 3,
    collapsed: false,
  },
  {
    seq: 3,
    role: "assistant",
    kind: "assistant",
    content: `同一路径的另一处 [第二定位点](${FILES.readme}#second)。`,
    ts: 4,
    collapsed: false,
  },
  {
    seq: 4,
    role: "assistant",
    kind: "tool-call",
    content: "Read workspace.md",
    toolName: "Read",
    toolArgs: '{"path":"/work/isolated-smoke/README.md"}',
    ts: 5,
    collapsed: true,
  },
];
const codexMessages = [
  {
    seq: 0,
    role: "user",
    kind: "user",
    content: "请说明 request_user_input_async 的只读题文。",
    ts: 1,
    collapsed: false,
  },
  {
    seq: 1,
    role: "assistant",
    kind: "assistant",
    content: "请确认是否继续（只读题文）。",
    ts: 2,
    collapsed: false,
  },
  {
    seq: 2,
    role: "assistant",
    kind: "assistant",
    content: "这条最终正文在过程全部折叠后仍应保留。",
    ts: 3,
    collapsed: false,
  },
];
const zcodeMessages = [
  {
    seq: 0,
    role: "assistant",
    kind: "tool-call",
    content: "AskUserQuestion 工具日志（不是原生 pending）",
    toolName: "AskUserQuestion",
    toolArgs: '{"questions":[{"question":"仅日志，不能作答"}]}',
    ts: 1,
    collapsed: true,
  },
];
const archiveMessages = [
  {
    seq: 0,
    role: "user",
    kind: "user",
    content: "历史提问",
    ts: 1,
    collapsed: false,
  },
  {
    seq: 1,
    role: "assistant",
    kind: "assistant",
    content: "归档正文 **只读 Markdown**，可复制；不借活会话打开宿主文件。",
    ts: 2,
    collapsed: false,
  },
];

function zcodePending(answerable) {
  return {
    interactionId: "pending-isolated-question",
    kind: "userInput",
    anchorRowId: 4,
    toolCallId: "call-isolated-question",
    createdAt: 1_700_000_000_000,
    summary: "受控原生问题",
    toolName: "AskUserQuestion",
    schemaInteraction: "AskUserQuestion",
    answerable,
    sensitive: false,
    autoResolution: false,
    autoResolutionState: null,
    questions: [
      {
        header: "下一步",
        questionText: "继续受控验证吗？",
        options: [{ value: "continue", label: "继续", description: null, preview: null }],
        multiSelect: false,
        freeTextAllowed: false,
      },
    ],
    options: [],
    detail: null,
    planApproval: false,
    detailTruncated: false,
  };
}

function zcodeCapabilities(modeEnabled = false) {
  const flag = (enabled, reasonCode = null) => ({ enabled, reasonCode });
  return {
    send: flag(true),
    singleSelect: flag(true),
    multiSelect: flag(true),
    freeText: flag(true),
    interrupt: flag(true),
    approvalReply: flag(true),
    model: flag(modeEnabled, modeEnabled ? null : "needs_evidence"),
    thoughtLevel: flag(modeEnabled, modeEnabled ? null : "needs_evidence"),
    queueEdit: flag(false, "needs_evidence"),
    queueNow: flag(false, "needs_evidence"),
    queueResume: flag(false, "needs_evidence"),
    mode: flag(modeEnabled, modeEnabled ? null : "needs_evidence"),
  };
}

function zcodeSelection(mode = "edit") {
  return {
    provider: "synthetic-provider",
    model: "model-a",
    thought: "low",
    models: [{ modelId: "model-a", thoughtLevels: ["low", "high"] }],
    mode: { rawMode: mode, effectiveMode: mode },
  };
}

function json(res, body, status = 200, headers = {}) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
    ...headers,
  });
  res.end(text);
}

function contentType(filePath) {
  switch (path.extname(filePath).toLowerCase()) {
    case ".html":
      return "text/html; charset=utf-8";
    case ".js":
      return "text/javascript; charset=utf-8";
    case ".css":
      return "text/css; charset=utf-8";
    case ".png":
      return "image/png";
    case ".svg":
      return "image/svg+xml";
    case ".json":
      return "application/manifest+json; charset=utf-8";
    default:
      return "application/octet-stream";
  }
}

function serveStatic(res, root, pathname) {
  const relative = pathname.startsWith("/m/") ? pathname.slice(3) : pathname.replace(/^\/+/, "");
  const target = path.resolve(root, relative === "" ? "mobile.html" : relative);
  if (target !== root && !target.startsWith(`${root}${path.sep}`)) {
    res.writeHead(403).end("forbidden");
    return;
  }
  let filePath = target;
  if (fs.existsSync(filePath) && fs.statSync(filePath).isDirectory()) {
    filePath = path.join(filePath, "index.html");
  }
  if (!fs.existsSync(filePath)) filePath = path.join(root, "mobile.html");
  try {
    const body = fs.readFileSync(filePath);
    res.writeHead(200, { "content-type": contentType(filePath), "cache-control": "no-store" });
    res.end(body);
  } catch {
    res.writeHead(404).end("not found");
  }
}

function startSse(req, res, frames) {
  res.writeHead(200, {
    "content-type": "text/event-stream; charset=utf-8",
    "cache-control": "no-store",
    connection: "keep-alive",
  });
  for (const [event, data] of frames)
    res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
  const heartbeat = setInterval(() => res.write(": keep-alive\n\n"), 15_000);
  req.on("close", () => clearInterval(heartbeat));
}

async function rawBody(req) {
  const chunks = [];
  let size = 0;
  for await (const chunk of req) {
    size += chunk.length;
    if (size <= LIMIT + 1) chunks.push(chunk);
    if (size > LIMIT + 1) break;
  }
  return { size, body: Buffer.concat(chunks) };
}

export async function startIsolatedSmokeServer(options = {}) {
  const root = path.resolve(options.root ?? path.join(HERE, "../dist-mobile"));
  if (!fs.existsSync(path.join(root, "mobile.html"))) {
    throw new Error("缺少 dist-mobile/mobile.html；先运行 pnpm build:mobile");
  }
  const state = {
    hostId: HOST_ID,
    sessionId: SESSION_ID,
    codexSessionId: CODEX_SESSION_ID,
    zcodeSessionId: ZCODE_SESSION_ID,
    files: FILES,
    limit: LIMIT,
    appearance: { ...DEFAULT_APPEARANCE },
    appearanceWrites: [],
    uploads: [],
    fileReads: [],
    sends: [],
    requests: [],
    zcodeProfile: "pending",
    zcodeReceiptMode: "unknown",
    zcodeActions: [],
    zcodeReceipts: new Map(),
    zcodeSendGate: null,
  };
  const sessionsPayload = () => ({
    hostId: state.hostId,
    sessions,
    totalCount: sessions.length,
    waitingCount: 1,
  });
  const zcodeView = () => ({
    sessionId: ZCODE_SESSION_ID,
    generation: 7,
    revision: 12,
    ready: true,
    pending:
      state.zcodeProfile === "pending"
        ? [zcodePending(true)]
        : state.zcodeProfile === "readonly-pending"
          ? [zcodePending(false)]
          : [],
    control: { activeWorks: [] },
    selection:
      state.zcodeProfile === "unknown-mode" ? zcodeSelection(null) : zcodeSelection("edit"),
    capabilities: zcodeCapabilities(state.zcodeProfile === "healthy"),
    queue: { known: true, paused: null, items: [], availability: { known: true } },
  });
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? "/", "http://127.0.0.1");
      const pathname = url.pathname;
      const method = req.method ?? "GET";
      if (method !== "GET") state.requests.push({ method, path: pathname });
      if (pathname === "/m/api/v1/events") {
        return startSse(req, res, [["snapshot", sessionsPayload()]]);
      }
      if (pathname === "/m/api/v1/zcode/events") {
        return startSse(req, res, [
          [
            "connection",
            { state: "paired", generation: 7, reasonCode: null, deviceLabel: "Controlled" },
          ],
          [
            "session",
            {
              seq: 12,
              generation: 7,
              sessionId: ZCODE_SESSION_ID,
              kind: "session",
              data: zcodeView(),
            },
          ],
        ]);
      }
      if (pathname === "/m/api/v1/host") {
        return json(res, {
          host: {
            hostId: state.hostId,
            name: "Isolated-Smoke-Host",
            platform: "macos",
            version: "0.0.0-controlled",
            bootId: "controlled-boot",
          },
          enabledTools: ["claude", "codex", "zcode"],
          installedTools: ["claude", "codex", "zcode"],
          desktopLanguage: "zh",
          manualLanguage: null,
        });
      }
      if (pathname === "/m/api/v1/sessions") return json(res, sessionsPayload());
      if (pathname === "/m/api/v1/ui-config") {
        if (method === "PUT") {
          const { body } = await rawBody(req);
          const payload = JSON.parse(body.toString("utf8"));
          state.appearanceWrites.push(payload);
          if (payload.expectedHostId !== state.hostId)
            return json(res, { error: "host_changed" }, 409);
          const { expectedHostId: _ignored, ...snapshot } = payload;
          if (state.appearanceGate) await state.appearanceGate;
          state.appearance = { ...snapshot };
          return json(res, { ...state.appearance, hostId: state.hostId });
        }
        return json(res, { ...state.appearance, hostId: state.hostId });
      }
      if (pathname === "/m/api/v1/channel") return json(res, { via: "direct", limited: false });
      if (pathname === "/m/api/v1/session-messages/guarded") {
        const sessionId = url.searchParams.get("session_id");
        const messages =
          sessionId === CODEX_SESSION_ID
            ? codexMessages
            : sessionId === ZCODE_SESSION_ID
              ? zcodeMessages
              : sessionId === "archive-isolated-1"
                ? archiveMessages
                : genericMessages;
        return json(res, { hostId: state.hostId, messages, truncated: false });
      }
      if (pathname === "/m/api/v1/session-files/guarded") {
        const entries = Object.values(FILES).map((filePath, index) => ({
          path: filePath,
          lastSeq: 2,
          lastTs: 1000 + index,
          hits: 1,
          modified: true,
          origin: "tool_write",
        }));
        return json(res, { hostId: state.hostId, files: entries, truncated: false });
      }
      if (pathname === "/m/api/v1/file") {
        const filePath = url.searchParams.get("path") ?? "";
        state.fileReads.push({
          path: filePath,
          host: url.searchParams.get("expected_host_id"),
          session: url.searchParams.get("session_id"),
        });
        if (filePath === FILES.over) return json(res, { error: "too_large" }, 413);
        if (filePath === FILES.tiff) {
          res.writeHead(200, { "content-type": "image/tiff", "cache-control": "no-store" });
          return res.end(Buffer.from([0x49, 0x49, 0x2a, 0x00]));
        }
        if (filePath === FILES.exact)
          return json(res, { content: "x".repeat(LIMIT), mime: "text/plain" });
        if (filePath === FILES.large) {
          return json(res, { content: "分段内容\n".repeat(65_536), mime: "text/plain" });
        }
        return json(res, {
          content:
            '# Synthetic proof\n\n<a id="proof">第一锚点</a>\n\n<a id="second">第二锚点</a>\n\n只读合成文件。',
          mime: "text/markdown",
        });
      }
      if (pathname === "/m/api/v1/session-attachment" && method === "POST") {
        const { size } = await rawBody(req);
        const name = url.searchParams.get("name") ?? "unnamed";
        state.uploads.push({ name, size });
        if (size > LIMIT) return json(res, { error: "too_large" }, 413);
        return json(res, { path: `/synthetic-uploads/${name}`, size });
      }
      if (pathname === "/m/api/v1/session-send/guarded" && method === "POST") {
        const { body } = await rawBody(req);
        const payload = JSON.parse(body.toString("utf8"));
        state.sends.push(payload);
        return json(res, { status: "delivered" });
      }
      if (pathname === "/m/api/v1/zcode/connection") {
        return json(res, {
          state: "paired",
          generation: 7,
          reasonCode: null,
          deviceLabel: "Controlled",
        });
      }
      if (pathname === "/m/api/v1/zcode/session") return json(res, zcodeView());
      if (pathname === "/m/api/v1/zcode/local-queue" && method === "GET") {
        return json(res, {
          sessionId: ZCODE_SESSION_ID,
          version: 1,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      }
      if (pathname === "/m/api/v1/zcode/actions/verify/guarded") {
        const actionId = url.searchParams.get("actionId") ?? "";
        const sessionId = url.searchParams.get("sessionId") ?? ZCODE_SESSION_ID;
        const receipt = state.zcodeReceipts.get(actionId);
        if (!receipt) return json(res, { error: "not_found" }, 404);
        const mode = state.zcodeReceiptMode;
        return json(res, {
          ...receipt,
          kind: "send",
          sessionId,
          state:
            mode === "accepted" ? "accepted" : mode === "zero-write" ? "send_failed" : "unknown",
          reasonCode: mode === "zero-write" ? "offline" : "write_unknown",
        });
      }
      if (pathname === "/m/api/v1/zcode/actions" && method === "POST") {
        const { body } = await rawBody(req);
        const payload = JSON.parse(body.toString("utf8"));
        const action = payload.action;
        const receipt = {
          actionId: payload.actionId,
          sessionId: action.sessionId,
          generation: action.generation,
          state:
            action.kind === "send" && state.zcodeReceiptMode === "accepted"
              ? "accepted"
              : "unknown",
          reasonCode: action.kind === "send" ? "write_unknown" : null,
        };
        state.zcodeActions.push(payload);
        state.zcodeReceipts.set(payload.actionId, receipt);
        if (state.zcodeSendGate) await state.zcodeSendGate;
        if (action.kind === "send" && state.zcodeReceiptMode === "unknown") {
          return json(res, receipt);
        }
        if (action.kind === "send" && state.zcodeReceiptMode === "zero-write") {
          return json(res, { ...receipt, state: "send_failed", reasonCode: "offline" });
        }
        return json(res, { ...receipt, state: "accepted", reasonCode: null });
      }
      if (pathname === "/m/api/v1/zcode/local-queue/operations/guarded") {
        return json(res, { error: "not_found" }, 404);
      }
      if (pathname === "/m/api/v1/zcode/local-queue/enqueue" && method === "POST") {
        const { body } = await rawBody(req);
        const payload = JSON.parse(body.toString("utf8"));
        state.zcodeActions.push(payload);
        return json(res, {
          requestId: payload.requestId,
          sessionId: payload.sessionId,
          kind: "enqueue",
          state: "completed",
          receipt: { itemId: "item-controlled", itemVersion: 1, queueVersion: 2, position: 1 },
        });
      }
      if (pathname === "/m/api/v1/session-subagents") return json(res, { subagents: [] });
      if (pathname === "/m/api/v1/session-subagent-messages") {
        return json(res, { messages: [], truncated: false, supported: true });
      }
      if (pathname === "/m/api/v1/session-send-info") {
        return json(res, {
          injectable: true,
          channels: ["tmux"],
          visibility: "realtime",
          reason: null,
          reasonCode: null,
        });
      }
      if (pathname === "/m/api/v1/session-question")
        return json(res, { available: false, questions: [] });
      if (pathname === "/m/api/v1/session-approve-options") {
        return json(res, {
          available: false,
          options: [],
          verifiedWith: "controlled",
          currentVersion: null,
          drift: false,
        });
      }
      if (pathname === "/m/api/v1/session-queue/guarded") {
        return json(res, { hostId: state.hostId, items: [], truncated: false });
      }
      if (pathname === "/m/api/v1/sessions-archived") {
        return json(res, {
          hostId: state.hostId,
          archived: [
            {
              sessionId: "archive-isolated-1",
              agentType: "claude",
              projectPath: ROOT,
              projectName: "isolated-archive",
              title: "归档只读正文",
              lastStatus: "finished",
              lastSeenAt: "2026-12-04T00:00:00Z",
            },
          ],
          projects: ["isolated-archive"],
        });
      }
      if (pathname === "/m/api/v1/session-open/guarded") {
        return json(res, { status: "opening" });
      }
      if (pathname === "/m/api/v1/device-language" && method === "POST") {
        const { body } = await rawBody(req);
        const payload = JSON.parse(body.toString("utf8"));
        return json(res, { manual: true, language: payload.language === "en" ? "en" : "zh" });
      }
      if (pathname === "/m/api/v1/device-language")
        return json(res, { manual: false, language: "zh" });
      if (pathname === "/m/api/v1/official-control")
        return json(res, { configState: "missing", url: null });
      if (pathname === "/m/api/v1/codex/queue")
        return json(res, { actions: [], blockedReasonCode: null });
      if (pathname === "/m/api/v1/codex/thread/messages") {
        return json(res, { status: "end", messages: [], historyToken: "", nextBefore: null });
      }
      if (pathname.startsWith("/m/api/v1/")) return json(res, { error: "not_found" }, 404);
      if (pathname === "/") {
        res.writeHead(302, { location: "/m/" });
        return res.end();
      }
      return serveStatic(res, root, pathname);
    } catch (error) {
      return json(res, { error: String(error) }, 500);
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(options.port ?? 0, "127.0.0.1", resolve);
  });
  const address = server.address();
  const port = typeof address === "object" && address !== null ? address.port : 0;
  return {
    port,
    origin: `http://127.0.0.1:${port}`,
    state,
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}
