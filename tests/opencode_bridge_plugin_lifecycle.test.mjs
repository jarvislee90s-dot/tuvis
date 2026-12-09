import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

async function fixture(t, configured = true, platform = "win32") {
  const root = await mkdtemp(join(tmpdir(), "tuvis-plugin-lifecycle-"));
  const config = join(root, "bridge.json");
  if (configured) await writeFile(config, JSON.stringify({ socket: "isolated", token: "token" }));
  const originalEnv = process.env.TUVIS_OPENCODE_BRIDGE_CONFIG;
  const originalConnect = net.createConnection;
  const originalTimeout = globalThis.setTimeout;
  const originalClear = globalThis.clearTimeout;
  const platformDescriptor = Object.getOwnPropertyDescriptor(process, "platform");
  const originalNow = performance.now;
  const originalHrtimeBigint = process.hrtime.bigint;
  let monotonicMs = 0;
  Object.defineProperty(process, "platform", { ...platformDescriptor, value: platform });
  Object.defineProperty(performance, "now", { configurable: true, value: () => monotonicMs });
  process.hrtime.bigint = () => BigInt(monotonicMs) * 1_000_000n;
  const timers = new Map();
  const sockets = [];
  let nextTimer = 0;
  process.env.TUVIS_OPENCODE_BRIDGE_CONFIG = config;
  globalThis.setTimeout = (fn, ms) => { const id = ++nextTimer; timers.set(id, { fn, ms }); return id; };
  globalThis.clearTimeout = (id) => timers.delete(id);
  net.createConnection = (endpoint) => {
    if (endpoint?.path === "invalid-isolated-path") throw new Error("simulated synchronous connection failure");
    const socket = new EventEmitter();
    socket.destroyed = false;
    socket.writes = [];
    socket.setEncoding = () => {};
    socket.write = (data) => socket.writes.push(JSON.parse(data));
    socket.destroy = () => { socket.destroyed = true; socket.emit("close"); };
    sockets.push(socket);
    return socket;
  };
  let dispose;
  t.after(async () => {
    dispose?.();
    net.createConnection = originalConnect;
    globalThis.setTimeout = originalTimeout;
    globalThis.clearTimeout = originalClear;
    Object.defineProperty(process, "platform", platformDescriptor);
    Object.defineProperty(performance, "now", { configurable: true, value: originalNow });
    process.hrtime.bigint = originalHrtimeBigint;
    if (originalEnv === undefined) delete process.env.TUVIS_OPENCODE_BRIDGE_CONFIG;
    else process.env.TUVIS_OPENCODE_BRIDGE_CONFIG = originalEnv;
    await rm(root, { recursive: true, force: true });
  });
  const { default: plugin } = await import(`../src-tauri/src/services/opencode_native/plugin.mjs?fixture=${Date.now()}-${Math.random()}`);
  return {
    root, config, timers, sockets,
    advanceClock(ms) { monotonicMs += ms; },
    async setup(session = {}, legacySession) { dispose = await plugin.setup({ directory: root, client: { session }, ...(legacySession ? { session: legacySession } : {}) }); return dispose; },
    // 仅用于以 confirm_session 为焦点的用例：Windows 注册前会丢弃查询，这里用
    // 旧桥兼容的「无 nonce registered」完成注册，且不额外写入任何帧，
    // 因此不会污染这些用例对 writes 的断言。
    completeRegistration(socket) {
      socket.emit("data", JSON.stringify({ type: "registered" }) + "\n");
    },
    tick() { const [id, timer] = timers.entries().next().value; timers.delete(id); timer.fn(); return timer.ms; },
  };
}

for (const scenario of [
  { name: "drive path", actual: String.raw`\\?\C:\projects\app`, requested: String.raw`C:\projects\app`, ok: true },
  { name: "UNC path", actual: String.raw`\\?\UNC\server\share\app`, requested: String.raw`\\server\share\app`, ok: true },
  { name: "drive directory", actual: String.raw`C:\projects\app`, requested: String.raw`\\?\C:\projects\other`, ok: false },
  { name: "UNC directory", actual: String.raw`\\server\share\app`, requested: String.raw`\\?\UNC\server\share\other`, ok: false },
]) {
  test(`confirm_session ${scenario.ok ? "accepts equivalent" : "rejects different"} ${scenario.name}`, async (t) => {
    const f = await fixture(t);
    const originalRealpath = fs.realpathSync;
    // 仅接受本用例列出的虚拟路径，不读取真实项目目录。
    fs.realpathSync = (value) => {
      if (value === f.root || value === scenario.actual || value === scenario.requested) return value;
      throw new Error(`unexpected realpath: ${value}`);
    };
    t.after(() => { fs.realpathSync = originalRealpath; });
    const lookups = [];
    await f.setup({ get: async (request) => { lookups.push(request); return { data: { id: "session-1", directory: scenario.actual } }; } });
    const socket = f.sockets[0];
    f.completeRegistration(socket);
    socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "request-1", sessionID: "session-1", directory: scenario.requested }) + "\n");
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(lookups, [{ path: { id: "session-1" } }]);
    assert.equal(socket.writes.length, 1);
    const result = socket.writes[0];
    assert.equal(result.type, "confirm_session_result");
    assert.equal(result.requestId, "request-1");
    assert.equal(result.ok, scenario.ok);
    if (scenario.ok) {
      assert.equal(result.session.id, "session-1");
      assert.equal(result.session.directory, scenario.actual);
    } else assert.equal(result.reason, "directory-mismatch");
  });
}

test("confirm_session accepts the v2.4.3 get RequestResult", async (t) => {
  const f = await fixture(t);
  const lookups = [];
  await f.setup({ get: async (request) => { lookups.push(request); return { data: { id: "session-1", directory: f.root } }; } });
  const socket = f.sockets[0];
  f.completeRegistration(socket);
  socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "get", sessionID: "session-1", directory: f.root }) + "\n");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(lookups, [{ path: { id: "session-1" } }]);
  assert.equal(socket.writes[0]?.ok, true);
});

test("confirm_session falls back to v2.4.3 list when get throws", async (t) => {
  const f = await fixture(t);
  const lookups = [];
  await f.setup({
    get: async (request) => { lookups.push(["get", request]); throw new Error("get unavailable"); },
    list: async (request) => { lookups.push(["list", request]); return [{ id: "other", directory: f.root }, { id: "session-1", directory: f.root }]; },
  });
  const socket = f.sockets[0];
  f.completeRegistration(socket);
  socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "list", sessionID: "session-1", directory: f.root }) + "\n");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(lookups, [["get", { path: { id: "session-1" } }], ["list", { query: { directory: f.root } }]]);
  assert.equal(socket.writes[0]?.ok, true);
  assert.equal(socket.writes[0]?.session.id, "session-1");
});

test("confirm_session falls back to legacy session.get", async (t) => {
  const f = await fixture(t);
  const lookups = [];
  await f.setup({}, { get: async (request) => { lookups.push(request); return { id: "session-1", directory: f.root }; } });
  const socket = f.sockets[0];
  f.completeRegistration(socket);
  socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "legacy", sessionID: "session-1", directory: f.root }) + "\n");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(lookups, [{ sessionID: "session-1" }]);
  assert.equal(socket.writes[0]?.ok, true);
});

test("missing configuration recovers when a later retry reads it", async (t) => {
  const f = await fixture(t, false);
  await f.setup();
  assert.equal(f.sockets.length, 0);
  await writeFile(f.config, JSON.stringify({ socket: "isolated", token: "new-token" }));
  f.tick();
  f.sockets[0].emit("connect");
  assert.equal(f.sockets[0].writes[0].token, "new-token");
});

test("unloading cancels the pending configuration retry timer", async (t) => {
  const f = await fixture(t, false);
  const dispose = await f.setup();
  assert.equal(f.timers.size, 1);
  dispose();
  assert.equal(f.timers.size, 0, "unload must cancel the outstanding timer");
});

test("repeated connection failures back off", async (t) => {
  const f = await fixture(t);
  await f.setup();
  f.sockets[0].destroy();
  const first = f.tick();
  f.sockets[1].destroy();
  const second = f.tick();
  assert.ok(second > first, `retry delay should increase after repeated failures: ${first}, ${second}`);
});

test("retry delay doubles until it reaches the 30 second cap", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const delays = [];
  for (let i = 0; i < 9; i++) {
    f.sockets[i].destroy();
    delays.push(f.tick());
  }
  assert.deepEqual(delays, [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
});

test("invalid socket throwing synchronously schedules a retry and recovers after configuration is corrected", async (t) => {
  const f = await fixture(t);
  await writeFile(f.config, JSON.stringify({ socket: "invalid-isolated-path", token: "token" }));
  await f.setup();
  assert.equal(f.timers.size, 1);
  await writeFile(f.config, JSON.stringify({ socket: "isolated", token: "corrected" }));
  assert.equal(f.tick(), 500);
  f.sockets[0].emit("connect");
  assert.equal(f.sockets[0].writes[0].token, "corrected");
});

test("a rejected hello does not reset the retry delay", async (t) => {
  const f = await fixture(t);
  await f.setup();
  f.sockets[0].destroy();
  assert.equal(f.tick(), 500);
  f.sockets[1].emit("connect");
  assert.equal(f.sockets[1].writes[0].type, "hello");
  // 服务端拒绝 hello 时关闭连接，不发送 registered。
  f.sockets[1].destroy();
  assert.equal(f.tick(), 1000);
});

test("a registered acknowledgement resets the retry delay", async (t) => {
  const f = await fixture(t);
  await f.setup();
  f.sockets[0].destroy();
  assert.equal(f.tick(), 500);
  f.sockets[1].destroy();
  assert.equal(f.tick(), 1000);
  f.sockets[2].emit("connect");
  f.sockets[2].emit("data", JSON.stringify({ type: "registered", runtime: {}, location: f.root }) + "\n");
  f.sockets[2].destroy();
  assert.equal(f.tick(), 500);
});

test("a socket that never connects times out and retries with backoff", async (t) => {
  const f = await fixture(t);
  await f.setup();
  for (const [index, retryDelay] of [500, 1000].entries()) {
    const socket = f.sockets[index];
    assert.equal(f.timers.size, 1, "creating a socket must start a bounded attempt timer");
    const timeout = [...f.timers.values()][0];
    assert.ok(timeout.ms > 0 && timeout.ms <= 30000, "attempt timeout must be bounded");
    f.tick();
    assert.equal(socket.destroyed, true, "the stalled socket must be destroyed");
    assert.equal(f.timers.size, 1, "timeout must schedule one retry");
    assert.equal(f.tick(), retryDelay);
    assert.equal(f.sockets.length, index + 2, "retry must create a replacement socket");
  }
});

test("a connected socket without registered times out and retries", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  assert.equal(socket.writes[0].type, "hello");
  assert.equal(f.timers.size, 1, "hello must start a bounded handshake timer");
  const timeout = [...f.timers.values()][0];
  assert.ok(timeout.ms > 0 && timeout.ms <= 30000, "handshake timeout must be bounded");
  f.tick();
  assert.equal(socket.destroyed, true);
  assert.equal(f.timers.size, 1, "timeout must schedule a retry");
  assert.equal(f.tick(), 500);
  assert.equal(f.sockets.length, 2);
});

test("Unix stays connected without a registered acknowledgement", async (t) => {
  const f = await fixture(t, true, "linux");
  await f.setup();
  const socket = f.sockets[0];
  const attemptTimeout = [...f.timers.values()][0];
  socket.emit("connect");
  assert.equal(socket.writes[0].type, "hello");
  f.advanceClock((attemptTimeout?.ms ?? 30000) + 1);
  attemptTimeout?.fn();
  assert.equal(socket.destroyed, false, "an established Unix connection must survive without registered");
  assert.equal(f.timers.size, 0, "Unix must not retain a registration deadline");
});

test("Windows hello advertises protocol 2 and answers prepare with a matching ready", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  assert.equal(socket.writes[0].type, "hello");
  assert.equal(socket.writes[0].protocol, 2, "Windows must advertise the v2 handshake");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  assert.equal(socket.writes.at(-1).type, "ready");
  assert.equal(socket.writes.at(-1).nonce, "nonce-1");
  assert.equal(socket.destroyed, false, "prepare must not terminate the connection");
  assert.equal(f.timers.size, 1, "ready alone must not complete registration");
});

test("Windows completes the v2 handshake only after registered echoes the prepared nonce", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  assert.equal(f.timers.size, 1, "the registration deadline stays armed after ready");
  socket.emit("data", JSON.stringify({ type: "registered", nonce: "nonce-1" }) + "\n");
  assert.equal(socket.destroyed, false);
  assert.equal(f.timers.size, 0, "matching registered must cancel the deadline");
});

test("Windows rejects registered whose nonce does not match the prepared nonce", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  socket.emit("data", JSON.stringify({ type: "registered", nonce: "nonce-2" }) + "\n");
  assert.equal(socket.destroyed, true, "a mismatched nonce must invalidate the connection");
  assert.equal(f.timers.size, 1, "rejection must schedule a retry");
  assert.equal(f.tick(), 500);
  assert.equal(f.sockets.length, 2);
});

test("Windows rejects registered that omits the prepared nonce", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  socket.emit("data", JSON.stringify({ type: "registered" }) + "\n");
  assert.equal(socket.destroyed, true, "registered must echo the prepared nonce");
});

test("Windows rejects prepare without a usable nonce", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "" }) + "\n");
  assert.equal(socket.destroyed, true);
  assert.equal(socket.writes.some((message) => message.type === "ready"), false, "no ready may be sent for an invalid nonce");
  assert.equal(f.tick(), 500);
});

test("Windows rejects prepare received after the registration deadline", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  const deadline = [...f.timers.values()][0];
  f.advanceClock(deadline.ms + 1);
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  assert.equal(socket.destroyed, true, "an expired registration must not accept prepare");
  assert.equal(socket.writes.some((message) => message.type === "ready"), false);
  assert.equal(f.tick(), 500);
});

test("Windows ready alone cannot outlive the registration deadline", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  f.tick();
  assert.equal(socket.destroyed, true, "the deadline must still expire without registered");
  assert.equal(f.tick(), 500);
  assert.equal(f.sockets.length, 2);
});

test("legacy Windows bridges that send registered directly still complete", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "registered" }) + "\n");
  assert.equal(socket.destroyed, false, "a direct registered must remain accepted for old bridges");
  assert.equal(f.timers.size, 0, "direct registered must cancel the deadline");
  socket.destroy();
  assert.equal(f.tick(), 500, "a legacy handshake must reset the retry delay");
});

test("Unix hello does not advertise the Windows v2 protocol", async (t) => {
  const f = await fixture(t, true, "linux");
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  assert.equal(socket.writes[0].type, "hello");
  assert.equal("protocol" in socket.writes[0], false, "Unix must not opt into the Windows v2 handshake");
});

test("Unix ignores prepare and never sends ready", async (t) => {
  const f = await fixture(t, true, "linux");
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  assert.equal(socket.writes.some((message) => message.type === "ready"), false, "Unix must not run the v2 prepare/ready exchange");
  assert.equal(socket.destroyed, false);
  assert.equal(f.timers.size, 0, "Unix must not arm a registration deadline");
});

test("Unix stays connected on a registered frame without any nonce", async (t) => {
  const f = await fixture(t, true, "linux");
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "registered" }) + "\n");
  assert.equal(socket.destroyed, false);
  assert.equal(f.timers.size, 0);
});

test("Windows rejects a duplicate prepare on the same handshake", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-2" }) + "\n");
  const readyFrames = socket.writes.filter((message) => message.type === "ready");
  assert.equal(readyFrames.length, 1, "only the first prepare may be answered");
  assert.equal(readyFrames[0].nonce, "nonce-1");
  assert.equal(socket.destroyed, true, "a repeated prepare must invalidate the handshake");
  assert.equal(f.tick(), 500);
  assert.equal(f.sockets.length, 2);
});

test("Windows rejects a first-frame registered that carries a nonce without prepare", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "registered", nonce: "nonce-1" }) + "\n");
  assert.equal(socket.destroyed, true, "a registered nonce is only meaningful after prepare");
  assert.equal(socket.writes.filter((message) => message.type === "ready").length, 0);
  assert.equal(f.tick(), 500);
  assert.equal(f.sockets.length, 2);
});

test("Windows ignores confirm_session before registration without querying the session store", async (t) => {
  const f = await fixture(t);
  const lookups = [];
  await f.setup({ get: async (request) => { lookups.push(request); return { data: { id: "session-1", directory: f.root } }; } });
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "request-1", sessionID: "session-1", directory: f.root }) + "\n");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(lookups, [], "an unregistered connection must not reach the session store");
  assert.equal(socket.writes.some((message) => message.type === "confirm_session_result"), false, "an unregistered connection must not receive a reply");
  assert.equal(socket.destroyed, false, "an early request must not tear down the handshake");
});

test("Windows serves confirm_session after registration completes", async (t) => {
  const f = await fixture(t);
  const lookups = [];
  await f.setup({ get: async (request) => { lookups.push(request); return { data: { id: "session-1", directory: f.root } }; } });
  const socket = f.sockets[0];
  socket.emit("connect");
  socket.emit("data", JSON.stringify({ type: "prepare", nonce: "nonce-1" }) + "\n");
  socket.emit("data", JSON.stringify({ type: "registered", nonce: "nonce-1" }) + "\n");
  socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "request-1", sessionID: "session-1", directory: f.root }) + "\n");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(lookups, [{ path: { id: "session-1" } }]);
  const result = socket.writes.find((message) => message.type === "confirm_session_result");
  assert.equal(result?.requestId, "request-1");
  assert.equal(result?.ok, true);
  assert.equal(result?.session.id, "session-1");
});

test("Windows rejects registered received after the monotonic deadline even before the timer runs", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  const deadline = [...f.timers.values()][0];
  assert.ok(deadline.ms > 0 && deadline.ms <= 30000);
  f.advanceClock(deadline.ms + 1);
  socket.emit("data", JSON.stringify({ type: "registered" }) + "\n");
  deadline.fn();
  assert.equal(socket.destroyed, true, "late registered must not cancel an expired deadline");
  assert.equal(f.timers.size, 1, "expired registration must schedule a retry");
  assert.equal(f.tick(), 500);
});

test("registered cancels its socket handshake timeout", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const socket = f.sockets[0];
  socket.emit("connect");
  assert.equal(f.timers.size, 1, "hello must start a handshake timer");
  socket.emit("data", JSON.stringify({ type: "registered" }) + "\n");
  assert.equal(f.timers.size, 0);
  assert.equal(socket.destroyed, false);
});

test("a stale handshake timeout cannot destroy a replacement socket", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const old = f.sockets[0];
  old.emit("connect");
  assert.equal(f.timers.size, 1, "hello must start a handshake timer");
  const timeout = [...f.timers.values()][0];
  old.destroy();
  assert.equal(f.timers.size, 1, "closing the old socket must replace its timeout with a retry");
  f.tick();
  const current = f.sockets[1];
  current.emit("connect");
  timeout.fn();
  assert.equal(current.destroyed, false);
});

test("a stale registered acknowledgement does not reset current backoff", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const old = f.sockets[0];
  old.destroy();
  assert.equal(f.tick(), 500);
  const current = f.sockets[1];
  old.emit("data", JSON.stringify({ type: "registered" }) + "\n");
  current.destroy();
  assert.equal(f.tick(), 1000);
});

test("late events from a replaced connection do not reset backoff or schedule retries", async (t) => {
  const f = await fixture(t);
  await f.setup();
  const old = f.sockets[0];
  old.destroy();
  assert.equal(f.tick(), 500);
  const current = f.sockets[1];
  const currentTimers = [...f.timers.entries()];
  old.emit("connect");
  old.emit("close");
  assert.deepEqual([...f.timers.entries()], currentTimers, "stale events must not alter the current attempt timer or schedule retries");
  assert.equal(current.destroyed, false, "stale events must not destroy the current socket");
  current.destroy();
  assert.equal(f.tick(), 1000);
  assert.equal(old.writes.length, 0);
});

test("a cancelled retry callback cannot reconnect after unload", async (t) => {
  const f = await fixture(t);
  const dispose = await f.setup();
  const old = f.sockets[0];
  old.destroy();
  const pending = [...f.timers.values()][0];
  dispose();
  assert.equal(f.timers.size, 0);
  pending.fn();
  old.emit("connect");
  old.emit("close");
  assert.equal(f.sockets.length, 1);
  assert.equal(f.timers.size, 0);
  assert.equal(old.writes.length, 0);
});

test("an in-flight lookup cannot reply after unload", async (t) => {
  const f = await fixture(t);
  let resolveLookup;
  let started;
  const lookupStarted = new Promise((resolve) => { started = resolve; });
  const dispose = await f.setup({ get: () => { started(); return new Promise((resolve) => { resolveLookup = resolve; }); } });
  const socket = f.sockets[0];
  f.completeRegistration(socket);
  socket.emit("data", JSON.stringify({ type: "confirm_session", requestId: "pending", sessionID: "s", directory: f.root }) + "\n");
  await lookupStarted;
  dispose();
  resolveLookup({ data: { id: "s", directory: f.root } });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(socket.writes.length, 0);
  assert.equal(f.timers.size, 0);
});

test("unloading destroys an active connection and prevents reconnect", async (t) => {
  const f = await fixture(t);
  const dispose = await f.setup();
  dispose();
  assert.equal(f.sockets[0].destroyed, true);
  assert.equal(f.timers.size, 0);
});

test("a delayed reply from an old connection never reaches its replacement", async (t) => {
  const f = await fixture(t);
  let resolveLookup;
  let started;
  const lookupStarted = new Promise((resolve) => { started = resolve; });
  await f.setup({ get: () => { started(); return new Promise((resolve) => { resolveLookup = resolve; }); } });
  const old = f.sockets[0];
  f.completeRegistration(old);
  old.emit("data", JSON.stringify({ type: "confirm_session", requestId: "old", sessionID: "s", directory: f.root }) + "\n");
  await lookupStarted;
  old.destroy();
  f.tick();
  const current = f.sockets[1];
  current.emit("connect");
  resolveLookup({ data: { id: "s", directory: f.root } });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(current.writes.some((message) => message.requestId === "old"), false);
  assert.equal(old.writes.some((message) => message.requestId === "old"), false);
});
