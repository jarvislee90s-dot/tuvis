// Tuvis OpenCode service bridge plugin (generated/installed by Tuvis).
//
// Runs inside the OpenCode service process. It only answers "does this session
// belong to this service, and what is its canonical directory?" over a local
// Unix socket. Tuvis separately verifies the kernel peer identity (PID/UID/
// start time/executable) against the OpenCode service registration; this
// plugin's replies are not treated as proof of process identity on their own.
//
// The plugin reads the socket path and one-time token from bridge.json, which
// Tuvis writes with mode 0600. It never logs message text, credentials or
// session contents.
import fs from "node:fs";
import net from "node:net";
import os from "node:os";

const configPath =
  process.env.TUVIS_OPENCODE_BRIDGE_CONFIG || `${os.homedir()}/.tuvis/opencode-bridge/bridge.json`;

function readConfig() {
  const value = JSON.parse(fs.readFileSync(configPath, "utf8"));
  if (!value || typeof value.socket !== "string" || typeof value.token !== "string") {
    throw new Error("tuvis bridge config is invalid");
  }
  return value;
}

function canonical(value) {
  if (typeof value !== "string" || value.length === 0) return null;
  try {
    return fs.realpathSync(value);
  } catch {
    return null;
  }
}

// 只用于比较；回执仍返回原始 realpath，由 Rust 再次规范化核对。
// Windows 只做表示归一：去 `\\?\UNC\`/`\\?\` 前缀、`/`→`\`、去尾部多余分隔符
// （保留 `C:\`、`\\server\share`、`\` 等根）。**不做大小写折叠**：两侧都是
// realpathSync 的规范结果，目录相等必须按磁盘真实大小写精确匹配。
function windowsRootLength(value) {
  if (value.startsWith("\\\\")) {
    const server = value.indexOf("\\", 2);
    if (server < 0) return value.length;
    const share = value.indexOf("\\", server + 1);
    return share < 0 ? value.length : share;
  }
  if (/^[A-Za-z]:\\/.test(value)) return 3;
  if (/^[A-Za-z]:$/.test(value)) return 2;
  if (value.startsWith("\\")) return 1;
  return 0;
}

function comparisonPath(value) {
  if (typeof value !== "string" || value.length === 0 || process.platform !== "win32") {
    return value;
  }
  let text = value.replace(/\//g, "\\");
  if (/^\\\\\?\\UNC\\/i.test(text)) text = `\\\\${text.slice(8)}`;
  else if (/^\\\\\?\\/.test(text)) text = text.slice(4);
  const root = windowsRootLength(text);
  while (text.length > root && text.endsWith("\\")) text = text.slice(0, -1);
  return text;
}

// v2.4.3 SDK 形状（勿回退成旧入参）：
// - `client.session.get` 只接受 `{ path: { id }, query?: { directory? } }`；
//   传旧的 `{ sessionID }` 会直接抛错。
// - `client.session.list` 只接受 `{ query?: { directory? } }`。
// - `PluginInput` 没有 `ctx.session` / `ctx.location`，Session 目录是顶层
//   `session.directory`（不是 `session.location.directory`）。
// 每条读取路径都单独兜底；无论来自哪条路径，都必须核对 session.id 才返回。
async function sessionFromValue(value, sessionID) {
  const session = value?.data ?? value;
  if (Array.isArray(session)) {
    return session.find((item) => item && item.id === sessionID) ?? null;
  }
  if (session && typeof session === "object" && session.id === sessionID) return session;
  return null;
}

async function lookupSession(ctx, sessionID) {
  const attempts = [
    // v2.4.3：SDK `client.session.get({ path: { id } })`。
    () => ctx?.client?.session?.get?.({ path: { id: sessionID } }),
    // v2.4.3：SDK `client.session.list({ query: { directory } })`。
    () =>
      ctx?.client?.session?.list?.(
        ctx?.directory ? { query: { directory: ctx.directory } } : undefined
      ),
    // 旧版本回退：插件 ctx 直接暴露 session 存储（`{ sessionID }` 形状）。
    () => ctx?.session?.get?.({ sessionID }),
    () => ctx?.session?.list?.(),
  ];
  for (const attempt of attempts) {
    try {
      const session = await sessionFromValue(await attempt(), sessionID);
      if (session) return session;
    } catch {
      /* 该读取路径不可用时继续尝试下一条 */
    }
  }
  return null;
}

export default {
  id: "tuvis.opencode.bridge",
  async setup(ctx) {
    // 冷启动次序：OpenCode 可能在 Tuvis 生成 bridge.json **之前**就加载本插件
    // （用户先开 TUI、后开 Tuvis，或 Tuvis 重启重建桥）。此时配置读不到不是终态：
    // 保持一个有界、可取消的等待，配置出现后自动接入。旧实现直接退场，会让这类
    // 普通启动永远拿不到桥，只能靠「先启 Tuvis 再启 OpenCode」绕过。
    let config;
    try {
      config = readConfig();
    } catch {
      config = undefined;
    }
    let socket;
    let retryTimer;
    let handshake;
    let retryDelay = 500;
    let closed = false;
    const incarnation =
      globalThis.crypto?.randomUUID?.() ??
      `tuvis_${Date.now().toString(36)}_${Math.random().toString(36).slice(2)}`;
    // v2.4.3 `PluginInput.directory` 是插件工作目录；旧版本才在 `ctx.location`。
    const location = canonical(ctx?.directory ?? ctx?.location?.directory ?? process.cwd());
    const send = (owner, value) => {
      if (closed || owner !== socket || owner.destroyed) return;
      try {
        owner.write(JSON.stringify(value) + "\n");
      } catch {
        /* connection closed; state is invalidated by Tuvis */
      }
    };
    const clearHandshake = (owner) => {
      if (handshake?.owner !== owner) return;
      clearTimeout(handshake.timer);
      handshake = undefined;
    };
    const handle = async (owner, message) => {
      if (message?.type === "prepare" && handshake?.owner === owner && !closed && owner === socket && !owner.destroyed) {
        if (handshake.nonce || performance.now() >= handshake.deadline || typeof message.nonce !== "string" || !message.nonce) {
          owner.destroy();
          return;
        }
        handshake.nonce = message.nonce;
        send(owner, { type: "ready", nonce: message.nonce });
        return;
      }
      if (message?.type === "registered" && !closed && owner === socket && !owner.destroyed) {
        if (handshake?.owner === owner &&
            (handshake.nonce ? message.nonce !== handshake.nonce : message.nonce !== undefined)) {
          owner.destroy();
          return;
        }
        if (handshake?.owner === owner && performance.now() >= handshake.deadline) {
          clearHandshake(owner);
          owner.destroy();
          return;
        }
        clearHandshake(owner);
        retryDelay = 500;
        return;
      }
      if (!message || message.type !== "confirm_session" || closed || owner !== socket || owner.destroyed ||
          (process.platform === "win32" && handshake?.owner === owner)) return;
      const requestId = typeof message.requestId === "string" ? message.requestId : "";
      const sessionID = typeof message.sessionID === "string" ? message.sessionID : "";
      const expected = canonical(message.directory);
      if (!requestId || !sessionID) {
        send(owner, {
          type: "confirm_session_result",
          requestId,
          ok: false,
          reason: "bad-request",
        });
        return;
      }
      try {
        const session = await lookupSession(ctx, sessionID);
        // v2.4.3 Session 目录在顶层 `directory`；`location.directory` 仅旧版本兜底。
        const actual = canonical(
          session?.directory ?? session?.location?.directory ?? session?.path ?? null
        );
        if (!session || session.id !== sessionID) {
          send(owner, {
            type: "confirm_session_result",
            requestId,
            ok: false,
            reason: "unknown-session",
          });
          return;
        }
        if (!expected || !actual || comparisonPath(expected) !== comparisonPath(actual)) {
          send(owner, {
            type: "confirm_session_result",
            requestId,
            ok: false,
            reason: "directory-mismatch",
          });
          return;
        }
        send(owner, {
          type: "confirm_session_result",
          requestId,
          ok: true,
          session: { id: session.id, directory: actual },
        });
      } catch {
        send(owner, {
          type: "confirm_session_result",
          requestId,
          ok: false,
          reason: "lookup-failed",
        });
      }
    };
    const schedule = () => {
      if (closed || retryTimer !== undefined) return;
      retryTimer = setTimeout(() => {
        retryTimer = undefined;
        if (!closed) connect();
      }, retryDelay);
      retryDelay = Math.min(retryDelay * 2, 30000);
    };
    const connect = () => {
      if (closed) return;
      // Tuvis 重启/重装可能重写 bridge.json；每次重连都现读，避免拿着首次
      // setup 时的旧 token 永久被拒。
      let current = config;
      try {
        current = readConfig();
      } catch {
        schedule();
        return;
      }
      config = current;
      let next;
      try {
        if (!current.socket) throw new Error("empty bridge socket");
        next = net.createConnection({ path: current.socket });
      } catch {
        schedule();
        return;
      }
      socket = next;
      if (process.platform === "win32") {
        const deadline = performance.now() + 10000;
        const timer = setTimeout(() => {
          if (handshake?.owner !== next || closed || socket !== next || next.destroyed) return;
          handshake = undefined;
          next.destroy();
        }, 10000);
        handshake = { owner: next, timer, deadline };
      }
      let buffer = "";
      next.setEncoding("utf8");
      next.on("connect", () => {
        if (closed || socket !== next) return;
        if (process.platform !== "win32") retryDelay = 500;
        send(next, {
          type: "hello",
          ...(process.platform === "win32" ? { protocol: 2 } : {}),
          token: current.token,
          incarnation,
          location,
          pid: process.pid,
        });
      });
      next.on("data", (chunk) => {
        buffer += chunk;
        if (buffer.length > 65536) {
          buffer = "";
          next.destroy();
          return;
        }
        let index;
        while ((index = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, index);
          buffer = buffer.slice(index + 1);
          if (!line) continue;
          try {
            void handle(next, JSON.parse(line));
          } catch {
            /* ignore malformed frames */
          }
        }
      });
      next.on("error", () => {});
      next.on("close", () => {
        clearHandshake(next);
        if (socket !== next) return;
        socket = undefined;
        schedule();
      });
    };
    connect();
    return () => {
      closed = true;
      if (handshake !== undefined) {
        clearTimeout(handshake.timer);
        handshake = undefined;
      }
      if (retryTimer !== undefined) {
        clearTimeout(retryTimer);
        retryTimer = undefined;
      }
      try {
        socket?.destroy();
      } catch {
        /* already closed */
      }
      void closed;
    };
  },
};
