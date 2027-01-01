import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

test("restarting the same TUI plugin instance recreates its health boot without changing PID", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "tuvis-tui-route-"));
  const homeKey = process.platform === "win32" ? "USERPROFILE" : "HOME";
  const previousHome = process.env[homeKey];
  process.env[homeKey] = home;
  let cleanup;
  t.after(async () => {
    try {
      cleanup?.();
    } finally {
      if (previousHome === undefined) delete process.env[homeKey];
      else process.env[homeKey] = previousHome;
      await rm(home, { recursive: true, force: true });
    }
  });

  const root = await realpath(home);
  const dir = join(root, "plugins", "tuvis-route-observer");
  await mkdir(dir, { recursive: true });
  const script = join(dir, "tui.mjs");
  const template = await readFile(
    new URL("../src-tauri/src/monitor/opencode_tui_route.mjs", import.meta.url),
    "utf8"
  );
  const install = (id) => writeFile(script, template.replace("__TUVIS_OBSERVER_LOADED_ID__", id));
  await install("a".repeat(64));
  const { default: plugin } = await import(pathToFileURL(script).href);
  const ctx = { ui: { router: { current: () => ({ type: "home" }) } } };
  const registration = join(home, ".tuvis", "opencode-tui", `${process.pid}.json`);

  async function readHealth(previousBoot) {
    const deadline = performance.now() + 2_000;
    let raw;
    for (;;) {
      try {
        raw = await readFile(registration, "utf8");
        if (JSON.parse(raw).boot !== previousBoot) break;
        if (performance.now() >= deadline) throw new Error("replacement registration missing");
        await delay(10);
      } catch (error) {
        if (error.code !== "ENOENT" || performance.now() >= deadline) throw error;
        await delay(10);
      }
    }
    const { port } = JSON.parse(raw);
    const response = await fetch(`http://127.0.0.1:${port}/health`, {
      headers: { connection: "close" },
      signal: AbortSignal.timeout(2_000),
    });
    assert.equal(response.status, 200);
    return response.json();
  }

  cleanup = plugin.setup(ctx);
  const first = await readHealth();
  const live = registration.replace(/\.json$/, `.${first.boot}.live`);
  const pointer = JSON.parse(await readFile(registration, "utf8"));
  assert.equal(pointer.lease, true);
  await install("b".repeat(64));
  const current = await (
    await fetch(`http://127.0.0.1:${pointer.port}/current`, {
      signal: AbortSignal.timeout(2000),
    })
  ).json();
  assert.equal(current.installRoot, root);
  assert.equal(current.loadedId, "a".repeat(64));
  if (process.platform === "darwin") assert.equal(current.tty, undefined);
  assert.deepEqual(JSON.parse(await readFile(live, "utf8")), pointer);
  cleanup();
  cleanup = undefined;
  await assert.rejects(readFile(live), { code: "ENOENT" });
  assert.deepEqual(JSON.parse(await readFile(registration, "utf8")), pointer);
  await assert.rejects(
    fetch(`http://127.0.0.1:${pointer.port}/health`, { signal: AbortSignal.timeout(2000) })
  );

  cleanup = plugin.setup(ctx);
  const second = await readHealth(first.boot);
  assert.equal(first.pid, process.pid);
  assert.equal(second.pid, first.pid);
  for (const { boot } of [first, second]) {
    assert.equal(typeof boot, "string");
    assert.ok(boot.length > 0);
  }
  assert.notEqual(second.boot, first.boot, "health boot must change after cleanup and setup");
});
