// Tuvis OpenCode service bridge plugin (generated/installed by Tuvis).
//
// Runs inside the OpenCode service process. It only answers "does this session
// belong to this service, and what is its canonical directory?" over a local
// Unix socket / named pipe. Tuvis separately verifies the kernel peer identity
// (PID/UID/start time/executable) against the OpenCode service registration;
// this plugin's replies are not treated as proof of process identity on their own.
//
// WP-3 (B4/B5):
// - Both macOS and Windows speak protocol v2 (`hello -> prepare -> ready(nonce)
//   -> registered(nonce)`) with a 10s handshake timeout and reject
//   `confirm_session` until registration completes.
// - Process-level singleton + reference count + active `ctx` pool keyed via
//   `globalThis[Symbol.for("tuvis.opencode.bridge.singleton.v1")]`, so multiple
//   project directories share one connection and one incarnation, unloading the
//   first directory smoothly hands off the active `ctx`, and same-PID hot
//   reloads rotate to a new incarnation.
//
// The plugin reads the socket path and one-time token from bridge.json, which
// Tuvis writes with mode 0600. It never logs message text, credentials or
// session contents.
import fs from "node:fs";
import net from "node:net";
import os from "node:os";

const SINGLETON_KEY = Symbol.for("tuvis.opencode.bridge.singleton.v1");
const MODULE_TOKEN = Symbol("tuvis.opencode.bridge.module");
const HANDSHAKE_TIMEOUT_MS = 10000;
const MAX_FRAME_BYTES = 65536;
const PROTOCOL_VERSION = 2;

function resolveConfigPath() {
  return (
    process.env.TUVIS_OPENCODE_BRIDGE_CONFIG ||
    `${os.homedir()}/.tuvis/opencode-bridge/bridge.json`
  );
}

function getRegistry() {
  const existing = globalThis[SINGLETON_KEY];
  if (existing instanceof Map) return existing;
  const created = new Map();
  globalThis[SINGLETON_KEY] = created;
  return created;
}

function generateIncarnation() {
  return (
    globalThis.crypto?.randomUUID?.() ??
    `tuvis_${Date.now().toString(36)}_${Math.random().toString(36).slice(2)}`
  );
}

function readConfig(configPath) {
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

function createSingleton(registry, configPath) {
  const singleton = {
    configPath,
    config: undefined,
    socket: undefined,
    retryTimer: undefined,
    handshake: undefined,
    registeredOwner: undefined,
    retryDelay: 500,
    closed: false,
    retired: false,
    incarnation: generateIncarnation(),
    entries: new Map(),
    nextEntryId: 1,
    activeEntryId: undefined,
  };

  try {
    singleton.config = readConfig(configPath);
  } catch {
    singleton.config = undefined;
  }

  const clearHandshake = (owner) => {
    if (singleton.handshake?.owner !== owner) return;
    clearTimeout(singleton.handshake.timer);
    singleton.handshake = undefined;
  };

  const clearTimers = () => {
    if (singleton.handshake !== undefined) {
      clearTimeout(singleton.handshake.timer);
      singleton.handshake = undefined;
    }
    if (singleton.retryTimer !== undefined) {
      clearTimeout(singleton.retryTimer);
      singleton.retryTimer = undefined;
    }
  };

  const dropFromRegistry = () => {
    if (registry.get(configPath) === singleton) {
      registry.delete(configPath);
    }
  };

  const activeEntry = () => {
    if (singleton.activeEntryId !== undefined && singleton.entries.has(singleton.activeEntryId)) {
      return singleton.entries.get(singleton.activeEntryId);
    }
    const first = singleton.entries.entries().next();
    if (first.done) {
      singleton.activeEntryId = undefined;
      return undefined;
    }
    singleton.activeEntryId = first.value[0];
    return first.value[1];
  };

  const orderedEntries = (expectedCanonical) => {
    const preferred = [];
    const fallback = [];
    const currentId = singleton.activeEntryId;
    const expectedComp = expectedCanonical ? comparisonPath(expectedCanonical) : null;
    for (const [id, entry] of singleton.entries.entries()) {
      const entryComp = entry.location ? comparisonPath(entry.location) : null;
      if (expectedComp && entryComp && entryComp === expectedComp) {
        if (id === currentId) preferred.unshift(entry);
        else preferred.push(entry);
      } else if (id === currentId) {
        fallback.unshift(entry);
      } else {
        fallback.push(entry);
      }
    }
    return [...preferred, ...fallback];
  };

  const send = (owner, value) => {
    if (
      singleton.closed ||
      singleton.retired ||
      owner !== singleton.socket ||
      owner.destroyed
    ) {
      return;
    }
    try {
      owner.write(JSON.stringify(value) + "\n");
    } catch {
      /* connection closed; state is invalidated by Tuvis */
    }
  };

  const shutdownConnection = () => {
    singleton.registeredOwner = undefined;
    clearTimers();
    const current = singleton.socket;
    singleton.socket = undefined;
    try {
      current?.destroy();
    } catch {
      /* already closed */
    }
  };

  const schedule = () => {
    if (singleton.closed || singleton.retired || singleton.retryTimer !== undefined) return;
    singleton.retryTimer = setTimeout(() => {
      singleton.retryTimer = undefined;
      if (!singleton.closed && !singleton.retired) connect();
    }, singleton.retryDelay);
    singleton.retryDelay = Math.min(singleton.retryDelay * 2, 30000);
  };

  const handle = async (owner, message) => {
    if (
      singleton.closed ||
      singleton.retired ||
      owner !== singleton.socket ||
      owner.destroyed
    ) {
      return;
    }
    if (message?.type === "retire") {
      // 纵深防御：收到后端退役控制帧后立即停用并停止重连；权威门禁仍在 SQLite 持久退役表。
      singleton.retired = true;
      singleton.closed = true;
      dropFromRegistry();
      shutdownConnection();
      return;
    }
    if (message?.type === "prepare") {
      if (
        singleton.handshake?.owner !== owner ||
        singleton.handshake.nonce ||
        performance.now() >= singleton.handshake.deadline ||
        typeof message.nonce !== "string" ||
        message.nonce.length === 0
      ) {
        clearHandshake(owner);
        owner.destroy();
        return;
      }
      singleton.handshake.nonce = message.nonce;
      send(owner, { type: "ready", nonce: message.nonce });
      return;
    }
    if (message?.type === "registered") {
      if (
        singleton.handshake?.owner !== owner ||
        !singleton.handshake.nonce ||
        message.nonce !== singleton.handshake.nonce ||
        performance.now() >= singleton.handshake.deadline
      ) {
        clearHandshake(owner);
        owner.destroy();
        return;
      }
      clearHandshake(owner);
      singleton.registeredOwner = owner;
      singleton.retryDelay = 500;
      return;
    }
    if (!message || message.type !== "confirm_session") return;
    // v2 握手尚未完成前一律拒处理 confirm_session。
    if (owner !== singleton.registeredOwner || singleton.handshake?.owner === owner) return;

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
      const candidates = orderedEntries(expected);
      let sawMismatch = false;
      for (const entry of candidates) {
        const session = await lookupSession(entry.ctx, sessionID);
        if (!session || session.id !== sessionID) continue;
        // v2.4.3 Session 目录在顶层 `directory`；`location.directory` 仅旧版本兜底。
        const actual = canonical(
          session?.directory ?? session?.location?.directory ?? session?.path ?? null
        );
        if (expected && actual && comparisonPath(expected) === comparisonPath(actual)) {
          send(owner, {
            type: "confirm_session_result",
            requestId,
            ok: true,
            session: { id: session.id, directory: actual },
          });
          return;
        }
        sawMismatch = true;
      }
      send(owner, {
        type: "confirm_session_result",
        requestId,
        ok: false,
        reason: sawMismatch ? "directory-mismatch" : "unknown-session",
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

  const connect = () => {
    if (singleton.closed || singleton.retired) return;
    // Tuvis 重启/重装可能重写 bridge.json；每次重连都现读，避免拿着旧 token 永久被拒。
    let current = singleton.config;
    try {
      current = readConfig(configPath);
    } catch {
      schedule();
      return;
    }
    singleton.config = current;
    let next;
    try {
      if (!current.socket) throw new Error("empty bridge socket");
      next = net.createConnection({ path: current.socket });
    } catch {
      schedule();
      return;
    }
    singleton.socket = next;
    singleton.registeredOwner = undefined;
    const deadline = performance.now() + HANDSHAKE_TIMEOUT_MS;
    const timer = setTimeout(() => {
      if (
        singleton.handshake?.owner !== next ||
        singleton.closed ||
        singleton.retired ||
        singleton.socket !== next ||
        next.destroyed
      ) {
        return;
      }
      singleton.handshake = undefined;
      next.destroy();
    }, HANDSHAKE_TIMEOUT_MS);
    singleton.handshake = { owner: next, timer, deadline, nonce: undefined };

    let buffer = "";
    next.setEncoding("utf8");
    next.on("connect", () => {
      if (singleton.closed || singleton.retired || singleton.socket !== next) return;
      const entry = activeEntry();
      send(next, {
        type: "hello",
        protocol: PROTOCOL_VERSION,
        token: current.token,
        incarnation: singleton.incarnation,
        location: entry?.location ?? canonical(process.cwd()),
        pid: process.pid,
      });
    });
    next.on("data", (chunk) => {
      buffer += chunk;
      if (buffer.length > MAX_FRAME_BYTES) {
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
      if (singleton.registeredOwner === next) {
        singleton.registeredOwner = undefined;
      }
      if (singleton.socket !== next) return;
      singleton.socket = undefined;
      schedule();
    });
  };

  singleton.attach = (ctx, location, moduleToken) => {
    const compLoc = location ? comparisonPath(location) : null;
    // 同 PID 插件热重载：不同模块求值在旧目录尚未卸载时重新挂载同一目录，
    // 轮换新 incarnation 并断开旧连接，同时保留其它在册目录的 ctx。
    let hotReloaded = false;
    if (compLoc) {
      for (const [id, existing] of singleton.entries.entries()) {
        if (
          existing.moduleToken !== moduleToken &&
          existing.location &&
          comparisonPath(existing.location) === compLoc
        ) {
          singleton.entries.delete(id);
          if (singleton.activeEntryId === id) {
            singleton.activeEntryId = undefined;
          }
          hotReloaded = true;
        }
      }
    }

    const entryId = singleton.nextEntryId++;
    singleton.entries.set(entryId, { ctx, location, moduleToken });
    if (singleton.activeEntryId === undefined || hotReloaded) {
      singleton.activeEntryId = entryId;
    }

    if (hotReloaded) {
      singleton.incarnation = generateIncarnation();
      singleton.retryDelay = 500;
      shutdownConnection();
      connect();
    } else if (singleton.socket === undefined && singleton.retryTimer === undefined) {
      connect();
    }

    let cleaned = false;
    return () => {
      if (cleaned) return;
      cleaned = true;
      singleton.entries.delete(entryId);
      if (singleton.activeEntryId === entryId) {
        // 首目录卸载时若仍有其它目录在册，平滑移交活动 ctx，不中断桥连接。
        activeEntry();
      }
      if (singleton.entries.size === 0) {
        singleton.closed = true;
        dropFromRegistry();
        shutdownConnection();
      }
    };
  };

  registry.set(configPath, singleton);
  return singleton;
}

export default {
  id: "tuvis.opencode.bridge",
  async setup(ctx) {
    const configPath = resolveConfigPath();
    const registry = getRegistry();
    // v2.4.3 `PluginInput.directory` 是插件工作目录；旧版本才在 `ctx.location`。
    const location = canonical(ctx?.directory ?? ctx?.location?.directory ?? process.cwd());
    let singleton = registry.get(configPath);
    if (!singleton || singleton.closed || singleton.retired) {
      singleton = createSingleton(registry, configPath);
    }
    return singleton.attach(ctx, location, MODULE_TOKEN);
  },
};
