// @vitest-environment node
// Windows 只读观察契约：插件仍提供 /health 与 /current，但不得进入原生
// echo-challenge ack 写（Windows 未开原生交互，已验证旧终端不依赖标题写）。
// 独立文件：插件在模块加载时按 os.homedir() 固化登记目录，需要独立临时 HOME，
// 避免与既有 node:test 资产的模块缓存互相污染。
import { createHash, randomUUID } from "node:crypto";
import http from "node:http";
import tty from "node:tty";
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { it, expect, vi } from "vitest";

type Plugin = { setup(ctx: unknown): () => void };
type Registration = { pid: number; boot: string; port: number; at: number; lease: boolean };
function livePath(pointer: string, boot: string) {
  return pointer.replace(/\.json$/, `.${boot}.live`);
}
type ObserverFixture = {
  home: string;
  registration: string;
  loadPlugin: () => Promise<Plugin>;
};

const PLUGIN_PATH = resolve(process.cwd(), "src-tauri/src/monitor/opencode_tui_route.mjs");
const ISOLATED_ENV_KEYS = [
  "HOME",
  "USERPROFILE",
  "XDG_CONFIG_HOME",
  "XDG_DATA_HOME",
  "XDG_STATE_HOME",
  "XDG_CACHE_HOME",
] as const;

it("Windows setup serves route reads without writing echo-challenge titles", async () => {
  const platformDescriptor = Object.getOwnPropertyDescriptor(process, "platform");
  Object.defineProperty(process, "platform", { value: "win32", configurable: true });

  const home = await mkdtemp(join(tmpdir(), "tuvis-tui-route-win-"));
  const previousHome = process.env.HOME;
  const previousUserProfile = process.env.USERPROFILE;
  process.env.HOME = home;
  process.env.USERPROFILE = home;

  let cleanup: (() => void) | undefined;
  let platformRestored = false;
  const restorePlatform = () => {
    if (!platformRestored && platformDescriptor) {
      Object.defineProperty(process, "platform", platformDescriptor);
      platformRestored = true;
    }
  };

  try {
    const tuiRoot = join(home, "tui config override");
    const installed = join(tuiRoot, "plugins", "tuvis-route-observer", "tui.mjs");
    await mkdir(dirname(installed), { recursive: true });
    await copyFile(PLUGIN_PATH, installed);
    const pluginUrl = pathToFileURL(installed).href;
    const { default: plugin } = (await import(/* @vite-ignore */ pluginUrl)) as {
      default: Plugin;
    };
    const registration = join(home, ".tuvis", "opencode-tui", `${process.pid}.json`);
    const probe = join(home, ".tuvis", "opencode-tui", `${process.pid}.probe`);
    const nonce = "a".repeat(32);
    const writes: Array<{ sessionID: string; title: string }> = [];

    cleanup = plugin.setup({
      ui: { router: { current: () => ({ type: "session", sessionID: "ses_probe" }) } },
      data: {
        session: {
          get: async () => ({ title: `chal:${nonce}:1700000000000` }),
        },
      },
      client: {
        session: {
          update: async (input: { sessionID: string; title: string }) => {
            writes.push(input);
          },
        },
      },
    });
    // setup 时已读取平台能力；随后恢复，避免影响同一 worker 的其它模块。
    restorePlatform();

    async function readRegistration() {
      const deadline = performance.now() + 2_000;
      for (;;) {
        try {
          return JSON.parse(await readFile(registration, "utf8"));
        } catch (error) {
          const code = (error as NodeJS.ErrnoException).code;
          if (code !== "ENOENT" || performance.now() >= deadline) throw error;
          await delay(10);
        }
      }
    }

    const { port, boot } = await readRegistration();
    // 提供一份**有效**的探针授权与 challenge 标题：若 Windows 仍启动 ack 循环，
    // 下一 tick 必然调用 client.session.update 覆盖标题。
    await writeFile(
      probe,
      JSON.stringify({
        sessionID: "ses_probe",
        expectPid: process.pid,
        expectBoot: boot,
        nonce,
        deadlineMs: Date.now() + 60_000,
      }),
      "utf8"
    );

    const response = await fetch(`http://127.0.0.1:${port}/current`, {
      headers: { connection: "close" },
      signal: AbortSignal.timeout(2_000),
    });
    expect(response.status).toBe(200);
    const payload = await response.json();
    expect(payload).toMatchObject({
      route: { type: "session", sessionID: "ses_probe" },
      boot,
      pid: process.pid,
      installRoot: tuiRoot,
    });

    await delay(1_500);
    expect(writes).toEqual([]);
  } finally {
    cleanup?.();
    restorePlatform();
    if (previousHome === undefined) delete process.env.HOME;
    else process.env.HOME = previousHome;
    if (previousUserProfile === undefined) delete process.env.USERPROFILE;
    else process.env.USERPROFILE = previousUserProfile;
    await rm(home, { recursive: true, force: true });
  }
}, 10_000);

// 每个用例独立加载插件模块：资产在模块加载时按 os.homedir() 固化登记目录，
// 查询串让 Node 以新 URL 建立独立模块实例，避免沿用上一个用例的临时 HOME。
async function loadFreshPlugin(): Promise<Plugin> {
  const pluginUrl = `${pathToFileURL(PLUGIN_PATH).href}?case=${randomUUID()}`;
  const { default: plugin } = (await import(/* @vite-ignore */ pluginUrl)) as {
    default: Plugin;
  };
  return plugin;
}

// Windows 判定在 setup 时读取，临时 HOME 必须在模块加载前生效；测试结束后逐项还原，
// 避免同一 worker 的后续文件继承被改写的主机环境。
async function withIsolatedObserverHome<T>(
  caseId: string,
  body: (fixture: ObserverFixture) => Promise<T>
): Promise<T> {
  const platformDescriptor = Object.getOwnPropertyDescriptor(process, "platform");
  const previousEnv = new Map<string, string | undefined>(
    ISOLATED_ENV_KEYS.map((key) => [key, process.env[key]])
  );
  const home = await mkdtemp(join(tmpdir(), `tuvis-tui-route-win-${caseId}-`));
  process.env.HOME = home;
  process.env.USERPROFILE = home;
  process.env.XDG_CONFIG_HOME = join(home, ".config");
  process.env.XDG_DATA_HOME = join(home, ".local", "share");
  process.env.XDG_STATE_HOME = join(home, ".local", "state");
  process.env.XDG_CACHE_HOME = join(home, ".cache");

  try {
    Object.defineProperty(process, "platform", { value: "win32", configurable: true });
    return await body({
      home,
      registration: join(home, ".tuvis", "opencode-tui", `${process.pid}.json`),
      loadPlugin: loadFreshPlugin,
    });
  } finally {
    if (platformDescriptor) {
      Object.defineProperty(process, "platform", platformDescriptor);
    }
    for (const [key, previous] of previousEnv) {
      if (previous === undefined) delete process.env[key];
      else process.env[key] = previous;
    }
    await rm(home, { recursive: true, force: true });
  }
}

function observerContext() {
  return { ui: { router: { current: () => ({ type: "home" }) } } };
}

async function readRegistrationEventually(
  path: string,
  accept: (registration: Registration) => boolean = () => true
): Promise<Registration> {
  const deadline = performance.now() + 2_000;
  for (;;) {
    try {
      // 同 PID 重载会先截断旧注册文件再写入新一代。仅空文件沿用原有等待预算，
      // 非空但格式损坏仍立即失败，代际与端口断言保持不变。
      const raw = await readFile(path, "utf8");
      if (raw.length > 0) {
        const registration = JSON.parse(raw) as Registration;
        if (accept(registration)) return registration;
      }
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
    if (performance.now() >= deadline) {
      throw new Error(`registration was not observed at ${path}`);
    }
    await delay(10);
  }
}

// 直连 node:http 而不是全局 fetch：tests/setup.ts 的 MSW 会接管 fetch，同文件
// 多点位读取时偶发 "fetch failed"；连接成功/拒绝语义也以本机 TCP 为准。
function getJson(
  port: number,
  path: string
): Promise<{ status: number; body: Record<string, unknown> }> {
  return new Promise((resolveResponse, rejectResponse) => {
    const request = http.get(
      { host: "127.0.0.1", port, path, agent: false, timeout: 2_000 },
      (response) => {
        let raw = "";
        response.setEncoding("utf8");
        response.on("data", (chunk: string) => {
          raw += chunk;
        });
        response.on("end", () => {
          try {
            resolveResponse({
              status: response.statusCode ?? 0,
              body: JSON.parse(raw) as Record<string, unknown>,
            });
          } catch (error) {
            rejectResponse(error);
          }
        });
      }
    );
    request.on("timeout", () => request.destroy(new Error(`GET ${path} timed out`)));
    request.on("error", rejectResponse);
  });
}

async function expectEndpointClosed(port: number): Promise<void> {
  const deadline = performance.now() + 2_000;
  for (;;) {
    try {
      await getJson(port, "/health");
    } catch {
      return;
    }
    if (performance.now() >= deadline) {
      throw new Error(`observer endpoint on port ${port} still accepts connections after cleanup`);
    }
    await delay(20);
  }
}

it("Windows observer lifecycle retires only its boot lease and closes its endpoint", async () => {
  await withIsolatedObserverHome("health-lifecycle", async ({ registration, loadPlugin }) => {
    const plugin = await loadPlugin();
    let cleanup: (() => void) | undefined = plugin.setup(observerContext());
    try {
      const registered = await readRegistrationEventually(registration);
      expect(registered.pid).toBe(process.pid);
      expect(typeof registered.boot).toBe("string");
      expect(registered.boot.length).toBeGreaterThan(0);
      expect(registered.port).toBeGreaterThan(0);

      const health = await getJson(registered.port, "/health");
      expect(health.status).toBe(200);
      expect(health.body).toEqual({ boot: registered.boot, pid: process.pid });

      const live = livePath(registration, registered.boot);
      expect(registered.lease).toBe(true);
      expect(JSON.parse(await readFile(live, "utf8"))).toEqual(registered);
      cleanup();
      cleanup = undefined;

      await expect(readFile(live, "utf8")).rejects.toMatchObject({ code: "ENOENT" });
      expect(JSON.parse(await readFile(registration, "utf8"))).toEqual(registered);
      await expectEndpointClosed(registered.port);
    } finally {
      cleanup?.();
    }
  });
}, 10_000);

it("Windows observer reload on the same pid issues a new boot and endpoint", async () => {
  await withIsolatedObserverHome("reload-boot", async ({ registration, loadPlugin }) => {
    const plugin = await loadPlugin();
    const cleanups: Array<() => void> = [];
    try {
      cleanups.push(plugin.setup(observerContext()));
      const first = await readRegistrationEventually(registration);
      const firstHealth = await getJson(first.port, "/health");

      // 重载形态：同一模块再次 setup（旧实例尚未 cleanup），PID 不变、boot 必须换代。
      cleanups.push(plugin.setup(observerContext()));
      const second = await readRegistrationEventually(
        registration,
        (candidate) => candidate.boot !== first.boot
      );
      const secondHealth = await getJson(second.port, "/health");

      expect(second.pid).toBe(process.pid);
      expect(second.boot).not.toBe(first.boot);
      expect(second.port).not.toBe(first.port);
      expect(secondHealth.body).toEqual({ boot: second.boot, pid: process.pid });
      expect(firstHealth.body).toEqual({ boot: first.boot, pid: process.pid });
    } finally {
      for (const cleanup of cleanups.reverse()) cleanup();
    }
  });
}, 10_000);

// 打包/安装期把插件资产里的身份占位符替换成常量；测试夹具用同一手法注入两个
// 不同 ID。loadedId 必须来自**执行模块中冻结的常量**，不能在读 /current 时回头
// 读同一 URL 的磁盘文件——否则原地升级后旧实例会跟着报新 ID。
// 与生产插件 src-tauri/src/monitor/opencode_tui_route.mjs 的打包占位符精确对齐：
// 只接受 64 位小写 hex（sha256），非此形态的 ID 一律不上报。
const LOADED_ID_PLACEHOLDER = "__TUVIS_OBSERVER_LOADED_ID__";

function hex64(seed: string): string {
  // 用确定性 sha256 生成两个不同的 64-hex ID，避免把「看起来像 hex」的随意字符串
  // 当成有效身份；同一 seed 恒定，便于失败时人工对照。
  return createHash("sha256").update(seed).digest("hex");
}

async function assetWithLoadedId(loadedId: string): Promise<string> {
  if (!/^[a-f0-9]{64}$/.test(loadedId)) {
    throw new Error(`loadedId must be lowercase 64-hex: ${loadedId}`);
  }
  const source = await readFile(PLUGIN_PATH, "utf8");
  const occurrences = source.split(LOADED_ID_PLACEHOLDER).length - 1;
  if (occurrences !== 1) {
    throw new Error(
      `expected exactly one ${LOADED_ID_PLACEHOLDER} in observer asset, found ${occurrences}`
    );
  }
  return source.replace(LOADED_ID_PLACEHOLDER, loadedId);
}

async function loadPluginAsset(file: string, tag: string): Promise<Plugin> {
  // URL 带唯一查询串：Node 以新 URL 建立独立模块实例，两个资产不会共用缓存。
  const pluginUrl = `${pathToFileURL(file).href}?case=${encodeURIComponent(tag)}-${randomUUID()}`;
  const { default: plugin } = (await import(/* @vite-ignore */ pluginUrl)) as {
    default: Plugin;
  };
  return plugin;
}

it("Windows observer freezes loadedId across an in-place disk upgrade while a fresh load reports the new ID", async () => {
  await withIsolatedObserverHome("loaded-id-immutable", async ({ home, registration }) => {
    const oldId = hex64("tuvis observer asset before in-place upgrade");
    const newId = hex64("tuvis observer asset after in-place upgrade");
    const tuiRoot = join(home, "tui config override");
    const installed = join(tuiRoot, "plugins", "tuvis-route-observer", "tui.mjs");
    await mkdir(dirname(installed), { recursive: true });
    // 磁盘上的同一路径先写旧资产，再原地升级为新资产；模块身份只能来自各自
    // 执行时冻结的常量，不能来自「读 /current 时再看这个路径的内容」。
    await writeFile(installed, await assetWithLoadedId(oldId), "utf8");

    const oldPlugin = await loadPluginAsset(installed, "before");
    const cleanups: Array<() => void> = [];
    try {
      cleanups.push(oldPlugin.setup(observerContext()));
      const oldRegistration = await readRegistrationEventually(registration);

      const before = await getJson(oldRegistration.port, "/current");
      expect(before.status).toBe(200);
      expect(before.body).toMatchObject({ installRoot: tuiRoot, boot: oldRegistration.boot });
      expect(before.body.loadedId).toBe(oldId);

      // 原地磁盘升级：路径与安装根完全不变，只有资产里的 ID 改变。
      await writeFile(installed, await assetWithLoadedId(newId), "utf8");

      // 已经加载旧资产的实例必须继续报告旧 ID；boot/端点也不因磁盘升级而漂移。
      const afterUpgrade = await getJson(oldRegistration.port, "/current");
      expect(afterUpgrade.status).toBe(200);
      expect(afterUpgrade.body).toMatchObject({ installRoot: tuiRoot, boot: oldRegistration.boot });
      expect(afterUpgrade.body.loadedId).toBe(oldId);

      // 同一路径新加载的插件（模拟升级后重开的 TUI）才报告新 ID。
      const newPlugin = await loadPluginAsset(installed, "after");
      cleanups.push(newPlugin.setup(observerContext()));
      const newRegistration = await readRegistrationEventually(
        registration,
        (candidate) => candidate.boot !== oldRegistration.boot
      );
      const fresh = await getJson(newRegistration.port, "/current");
      expect(fresh.status).toBe(200);
      expect(fresh.body).toMatchObject({ installRoot: tuiRoot, boot: newRegistration.boot });
      expect(fresh.body.loadedId).toBe(newId);
    } finally {
      for (const cleanup of cleanups.reverse()) cleanup();
    }
  });
}, 10_000);

it.each(["win32", "darwin"])(
  "%s observer cleanup of a retired instance preserves its replacement's registration",
  async (platform) => {
    await withIsolatedObserverHome("retired-cleanup", async ({ registration, loadPlugin }) => {
      Object.defineProperty(process, "platform", { value: platform, configurable: true });
      const plugin = await loadPlugin();
      let retiredCleanup: (() => void) | undefined;
      let replacementCleanup: (() => void) | undefined;
      try {
        retiredCleanup = plugin.setup(observerContext());
        const retired = await readRegistrationEventually(registration);

        replacementCleanup = plugin.setup(observerContext());
        const replacement = await readRegistrationEventually(
          registration,
          (candidate) => candidate.boot !== retired.boot
        );
        const replacementHealth = await getJson(replacement.port, "/health");

        const probe = registration.replace(/\.json$/, ".probe");
        const control = JSON.stringify({
          sessionID: "ses_probe",
          expectPid: process.pid,
          expectBoot: replacement.boot,
        });
        await writeFile(probe, control);
        retiredCleanup();
        retiredCleanup = undefined;
        await expectEndpointClosed(retired.port);

        // 本用例在修复前观察到 RED：cleanup 按路径盲删同 PID 登记。回归要求是
        // 退役实例只撤销自己——后继仍在服务时不得被消费侧判为「未知」。
        await expect(readFile(livePath(registration, retired.boot))).rejects.toMatchObject({
          code: "ENOENT",
        });
        expect(
          JSON.parse(await readFile(livePath(registration, replacement.boot), "utf8"))
        ).toEqual(replacement);
        const registrationSurvived = await readFile(registration, "utf8").then(
          () => true,
          () => false
        );
        expect(
          registrationSurvived,
          "retired cleanup must not remove the live replacement registration"
        ).toBe(true);
        const surviving = JSON.parse(await readFile(registration, "utf8")) as Registration;
        expect(surviving).toMatchObject({
          pid: process.pid,
          boot: replacement.boot,
          port: replacement.port,
        });
        expect((await getJson(replacement.port, "/health")).body).toEqual(replacementHealth.body);
        expect(await readFile(probe, "utf8")).toBe(control);
        expect((await getJson(replacement.port, "/current")).body).toMatchObject({
          pid: process.pid,
          boot: replacement.boot,
        });
      } finally {
        replacementCleanup?.();
        retiredCleanup?.();
      }
    });
  },
  10_000
);

it("Windows observer reports both tty facts on every current read for the same boot", async () => {
  await withIsolatedObserverHome("host", async ({ registration, loadPlugin }) => {
    const plugin = await loadPlugin();
    const cleanup = plugin.setup(observerContext());
    const mock = vi.spyOn(tty, "isatty");
    try {
      const { boot, port } = await readRegistrationEventually(registration);
      for (const [stdin, stdout] of [
        [true, true],
        [false, true],
        [true, false],
        [false, false],
      ]) {
        mock.mockImplementation((fd) => (fd === 0 ? stdin : fd === 1 && stdout));
        const current = await getJson(port, "/current");
        expect(current.body).toMatchObject({ boot, lease: true, tty: { stdin, stdout } });
      }
      mock.mockImplementation(() => {
        throw new Error("terminal is unavailable");
      });
      expect((await getJson(port, "/current")).body).toMatchObject({
        boot,
        lease: true,
        tty: null,
      });
    } finally {
      mock.mockRestore();
      cleanup();
    }
  });
});
