import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";

// 冷启动次序回归：OpenCode 可能在 Tuvis 生成 bridge.json **之前**加载插件。
// 旧实现此时直接 `return () => {}` 永久退场，导致「先开 TUI、后开 Tuvis」的普通
// 启动永远拿不到桥。本用例用真实命名管道（Windows）或 Unix socket 起一个同名
// 协议的服务端，先让插件在没有配置的情况下 setup，再发布 bridge.json，
// 断言插件能自行接入并完成 hello。

test("bridge plugin survives a missing config at setup and attaches after it appears", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "tuvis-bridge-cold-start-"));
  const configPath = join(root, "bridge.json");
  const isWindows = process.platform === "win32";
  const endpoint = isWindows
    ? `\\\\.\\pipe\\tuvis-bridge-cold-${process.pid}-${Date.now()}`
    : join(root, "bridge.sock");
  const token = "a".repeat(64);

  let received = null;
  const server = net.createServer((socket) => {
    let buffer = "";
    socket.setEncoding("utf8");
    socket.on("data", (chunk) => {
      buffer += chunk;
      let index;
      while ((index = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, index);
        buffer = buffer.slice(index + 1);
        if (!line) continue;
        try {
          const message = JSON.parse(line);
          if (message?.type === "hello") received = message;
        } catch {
          /* ignore */
        }
      }
    });
    socket.on("error", () => {});
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(endpoint, () => resolve());
  });

  const previousConfig = process.env.TUVIS_OPENCODE_BRIDGE_CONFIG;
  process.env.TUVIS_OPENCODE_BRIDGE_CONFIG = configPath;
  let registration;
  t.after(async () => {
    try {
      registration?.();
    } finally {
      if (previousConfig === undefined) delete process.env.TUVIS_OPENCODE_BRIDGE_CONFIG;
      else process.env.TUVIS_OPENCODE_BRIDGE_CONFIG = previousConfig;
      await new Promise((resolve) => server.close(() => resolve()));
      await rm(root, { recursive: true, force: true });
    }
  });

  const { default: plugin } = await import(
    "../src-tauri/src/services/opencode_native/plugin.mjs"
  );
  // 关键：setup 时配置**不存在**。
  registration = await plugin.setup({
    directory: root,
    client: { session: { get: async () => null, list: async () => [] } },
  });

  // 配置不存在 → 不得立即连上，也不得已经退场。
  await delay(120);
  assert.equal(received, null, "配置缺失时不得发出 hello");

  // 发布配置（Token 有效长度 ≥32），插件应在有界等待后自行接入。
  await mkdir(root, { recursive: true });
  await writeFile(
    configPath,
    JSON.stringify({ socket: endpoint, token }),
    "utf8",
  );

  const deadline = performance.now() + 5_000;
  while (!received && performance.now() < deadline) await delay(50);

  assert.ok(received, "配置发布后插件必须自行接入并发 hello");
  assert.equal(received.token, token, "hello 必须携带当前配置 token");
  assert.equal(received.pid, process.pid, "hello 必须携带本进程 pid");
});
