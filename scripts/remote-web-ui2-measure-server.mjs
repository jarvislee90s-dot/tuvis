// 远程 Web UI-2/T10-T11 实测用的**产品页**静态伺服 + 宿主 API 桩（仅测量脚本使用）。
//
// 为什么需要它：真实远程页由 Rust axum 在 /m 下伺服，并要求已配对宿主。T10/T11 的
// 布局/皮肤实测只需要**生产构建产物**（dist-mobile）与确定性的会话数据，不需要真机
// 副作用。本桩只读：/m/api/v1/* 返回固定样本；不实现任何写路由（POST 一律 200 {}，
// 测量不触发发送）。页面的成对隔离/T10 存储失败由浏览器侧脚本注入，不在这里模拟。
//
// 用法：node scripts/remote-web-ui2-measure-server.mjs [--port 4319] [--root dist-mobile]
// 然后浏览器打开 http://127.0.0.1:4319/m/。measure 脚本会 import 并在随机端口启动。
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_ROOT = path.resolve(HERE, "../dist-mobile");
const HOST_ID = "measure-host";

const SESSION_CLAUDE = {
  id: "measure-sess-claude",
  agentType: "claude",
  projectName: "tuvis-measure-alpha",
  projectPath: "/work/tuvis-measure-alpha",
  title: "布局与字号测量会话",
  gitBranch: "feat/remote-web-ui-rework",
  githubUrl: null,
  status: "processing",
  lastMessage: "正在按设计稿核对三栏布局与字号档位。",
  lastMessageRole: "assistant",
  lastActivityAt: "2026-12-04T02:00:00Z",
  pid: 4101,
  cpuUsage: 4.2,
  activeSubagentCount: 0,
  form: "cli",
  jumpSupported: false,
  unread: false,
};

const SESSION_CODEX = {
  ...SESSION_CLAUDE,
  id: "measure-sess-codex",
  agentType: "codex",
  projectName: "tuvis-measure-beta",
  projectPath: "/work/tuvis-measure-beta",
  title: "第二个项目会话",
  status: "idle",
  lastMessage: null,
  lastActivityAt: "2026-12-04T01:10:00Z",
  pid: 4102,
};

const SESSION_WAITING = {
  ...SESSION_CLAUDE,
  id: "measure-sess-waiting",
  agentType: "kimi",
  projectName: "tuvis-measure-gamma",
  projectPath: "/work/tuvis-measure-gamma",
  title: "等待审批的会话",
  status: "waiting",
  lastMessage: "需要你确认权限范围后继续。",
  lastMessageRole: "assistant",
  lastActivityAt: "2026-12-04T00:30:00Z",
  pid: 4103,
};

const SESSIONS = [SESSION_CLAUDE, SESSION_CODEX, SESSION_WAITING];

function sessionsPayload() {
  return {
    hostId: HOST_ID,
    sessions: SESSIONS,
    totalCount: SESSIONS.length,
    waitingCount: 1,
  };
}

const MESSAGES = [
  {
    seq: 0,
    role: "user",
    kind: "user",
    content: "请按设计稿检查三栏布局、字号档位与分隔条限幅。",
    ts: 1,
    collapsed: false,
  },
  {
    seq: 1,
    role: "assistant",
    kind: "assistant",
    content: [
      "已按设计稿核对以下项目：",
      "",
      "1. 甲（看板）、乙（对话）、丙（详情）在可用宽度足够时水平并排；",
      "2. 正文字号与界面大小是两套独立设置，不会二次相乘；",
      "3. 甲右缘分隔条支持指针、触屏和键盘，并保留两侧最低可用宽度。",
      "",
      "这是一段用于测量正文行高与阅读宽度的长文本，重复若干次以形成多行内容。",
      "这是一段用于测量正文行高与阅读宽度的长文本，重复若干次以形成多行内容。",
    ].join("\n"),
    ts: 2,
    collapsed: false,
  },
];

function json(res, body, status = 200) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
  });
  res.end(text);
}

function contentType(filePath) {
  const ext = path.extname(filePath).toLowerCase();
  switch (ext) {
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
      return "application/json; charset=utf-8";
    case ".webmanifest":
      return "application/manifest+json; charset=utf-8";
    default:
      return "application/octet-stream";
  }
}

function serveStatic(res, root, pathname) {
  // /m/ 下的资源映射到 dist-mobile/；其余路径（/manifest.json 等）也在同一根。
  const relative = pathname.startsWith("/m/") ? pathname.slice(3) : pathname.replace(/^\/+/, "");
  const target = path.resolve(root, relative === "" ? "mobile.html" : relative);
  if (!target.startsWith(root + path.sep) && target !== root) {
    res.writeHead(403);
    res.end("forbidden");
    return;
  }
  let filePath = target;
  if (fs.existsSync(filePath) && fs.statSync(filePath).isDirectory()) {
    filePath = path.join(filePath, "index.html");
  }
  if (!fs.existsSync(filePath)) {
    // SPA 兜底：未知页面回 mobile.html（产品页只有 /m/ 入口）
    filePath = path.join(root, "mobile.html");
  }
  try {
    const body = fs.readFileSync(filePath);
    res.writeHead(200, {
      "content-type": contentType(filePath),
      "cache-control": "no-store",
    });
    res.end(body);
  } catch {
    res.writeHead(404);
    res.end("not found");
  }
}

function handleApi(req, res, pathname) {
  if (pathname === "/m/api/v1/events") {
    res.writeHead(200, {
      "content-type": "text/event-stream; charset=utf-8",
      "cache-control": "no-store",
      connection: "keep-alive",
    });
    res.write(`event: snapshot\ndata: ${JSON.stringify(sessionsPayload())}\n\n`);
    const heartbeat = setInterval(() => res.write(": keep-alive\n\n"), 15_000);
    req.on("close", () => clearInterval(heartbeat));
    return;
  }
  if (pathname === "/m/api/v1/host") {
    json(res, {
      host: {
        hostId: HOST_ID,
        name: "Measure-Mac",
        platform: "macos",
        version: "0.4.1",
        bootId: "measure-boot",
      },
      enabledTools: ["claude", "codex", "kimi"],
      installedTools: ["claude", "codex", "kimi"],
      desktopLanguage: "zh",
      manualLanguage: null,
    });
    return;
  }
  if (pathname === "/m/api/v1/sessions") {
    json(res, sessionsPayload());
    return;
  }
  if (pathname === "/m/api/v1/ui-config") {
    json(res, {
      daySkin: "lpaper",
      nightSkin: "npaper",
      font: "std",
      radius: 12,
      accent: "edge",
      hostId: HOST_ID,
    });
    return;
  }
  if (pathname === "/m/api/v1/channel") {
    json(res, { via: "direct", limited: false });
    return;
  }
  if (pathname === "/m/api/v1/session-messages/guarded") {
    json(res, { hostId: HOST_ID, messages: MESSAGES, truncated: false });
    return;
  }
  if (pathname === "/m/api/v1/session-files/guarded") {
    json(res, {
      hostId: HOST_ID,
      files: [
        {
          path: "/work/tuvis-measure-alpha/README.md",
          lastSeq: 1,
          lastTs: 1000,
          hits: 1,
          modified: true,
          origin: "tool_write",
        },
      ],
      truncated: false,
    });
    return;
  }
  if (pathname === "/m/api/v1/session-subagents") {
    json(res, { subagents: [] });
    return;
  }
  if (pathname === "/m/api/v1/session-send-info") {
    json(res, { injectable: true, channels: ["tmux"], visibility: "realtime" });
    return;
  }
  if (pathname === "/m/api/v1/session-question") {
    json(res, { available: false, questions: [] });
    return;
  }
  if (pathname === "/m/api/v1/session-approve-options") {
    json(res, {
      available: false,
      options: [],
      verifiedWith: "measure",
      currentVersion: null,
      drift: false,
    });
    return;
  }
  if (pathname === "/m/api/v1/session-queue/guarded") {
    json(res, { hostId: HOST_ID, items: [], truncated: false });
    return;
  }
  if (pathname === "/m/api/v1/zcode/connection") {
    json(res, { connected: false });
    return;
  }
  if (pathname === "/m/api/v1/official-control") {
    json(res, { available: false, config: null });
    return;
  }
  if (pathname === "/m/api/v1/sessions-archived") {
    json(res, { archived: [], projects: [] });
    return;
  }
  if (pathname === "/m/api/v1/device-language") {
    json(res, { manual: false, language: "zh" });
    return;
  }
  // 其余读/写端点：测量不触发动作，返回空对象足以让只读视图稳定。
  json(res, {});
}

/**
 * 启动测量伺服。
 * @param {{ port?: number, root?: string }} [options]
 * @returns {Promise<{ port: number, origin: string, close: () => Promise<void> }>}
 */
export async function startMeasurementServer(options = {}) {
  const root = path.resolve(options.root ?? DEFAULT_ROOT);
  if (!fs.existsSync(path.join(root, "mobile.html"))) {
    throw new Error(
      `dist-mobile 不存在：${root}。先运行 pnpm build:mobile（测量脚本只读生产构建产物）。`
    );
  }
  const server = http.createServer((req, res) => {
    try {
      const url = new URL(req.url ?? "/", "http://127.0.0.1");
      if (url.pathname.startsWith("/m/api/v1/")) {
        handleApi(req, res, url.pathname);
        return;
      }
      if (url.pathname === "/") {
        res.writeHead(302, { location: "/m/" });
        res.end();
        return;
      }
      serveStatic(res, root, url.pathname);
    } catch (error) {
      res.writeHead(500);
      res.end(String(error));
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
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}

// 直接运行时打印入口地址，便于人工打开同一产品页。
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const portArg = process.argv.indexOf("--port");
  const rootArg = process.argv.indexOf("--root");
  const port = portArg >= 0 ? Number(process.argv[portArg + 1]) : 4319;
  const root = rootArg >= 0 ? process.argv[rootArg + 1] : DEFAULT_ROOT;
  startMeasurementServer({ port, root }).then(({ origin }) => {
    console.log(`远程页测量伺服：${origin}/m/`);
  });
}
