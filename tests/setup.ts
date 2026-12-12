import "./stream-globals";
import "@testing-library/jest-dom";
// jsdom 不实现 IndexedDB。C-5/T05 的持久发送槽只以 IndexedDB 为持久后端（固定同源
// 库名，localStorage 只作提示缓存），故这里补齐该浏览器 API。需要验「持久层不可用
// → 零 POST」的用例仍可自行 `vi.stubGlobal("indexedDB", undefined)` 覆盖。
import "fake-indexeddb/auto";
import { beforeEach, vi } from "vitest";
import { resetPersistentSendSlotForTests } from "@/mobile/workspace-state";
import { server } from "./msw/server";
import { convertFileSrcMock, tauriInvokeMock } from "./msw/tauriMocks";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: tauriInvokeMock,
  convertFileSrc: convertFileSrcMock,
}));

// `@tauri-apps/api/event` 的**全局替身**（2026-10-07，B1 暴露）：
// `use-app-translation` 的 effect 会 `listen("language-changed")`，而 `listen` 在 jsdom 里
// **没有 `window.__TAURI_INTERNALS__`** ⇒ 抛 `Cannot read properties of undefined (reading
// 'transformCallback')`。这条 rejection 是**异步**的，不会让任何用例变红，却会让整个
// `pnpm test` **退出码 1**（vitest 的 "Unhandled Errors" 判定）—— 实测它一次能积累 36 条。
//
// 为什么放在 setup 而不是各个用例文件：`useAppTranslation` 是**跨组件**的通用 hook，
// 只要某个组件用了它、而该用例文件没替身 `event`，就会漏出去。逐个文件补是打地鼠，
// 而这里补一次全覆盖（`core` 的替身本来就在这儿，两者同源）。
// `listen` 返回可 await 的解除函数，与真实签名一致；`emit` 一并给上以免再漏一个。
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
  once: vi.fn(async () => () => {}),
  emit: vi.fn(async () => {}),
}));

// jsdom 不实现 Web Locks API（`navigator.locks`）。问答提交的跨标签防重放
// 排他依赖它（生产缺失即 fail-closed 零 POST）；测试环境补一个**真正排他**的
// 最小实现（同 origin 内按 name 串行），需要验「无 Web Locks → 零 POST」的
// 用例可自行 `vi.stubGlobal("navigator", { ...navigator, locks: undefined })`。
if (!(globalThis.navigator as Navigator | undefined)?.locks) {
  const queues = new Map<string, Promise<unknown>>();
  const held = new Set<string>();
  const locks = {
    request(name: string, optionsOrCallback: unknown, maybeCallback?: unknown): Promise<unknown> {
      const callback = (
        typeof optionsOrCallback === "function" ? optionsOrCallback : maybeCallback
      ) as (lock: unknown) => Promise<unknown> | unknown;
      const options =
        (typeof optionsOrCallback === "function"
          ? {}
          : (optionsOrCallback as { ifAvailable?: boolean })) ?? {};
      if (held.has(name)) {
        // 与浏览器 `ifAvailable` 语义一致：持锁者存在 → 回调收到 null。
        return options.ifAvailable
          ? Promise.resolve(callback(null))
          : (queues.get(name) ?? Promise.resolve()).then(() => locks.request(name, callback));
      }
      held.add(name);
      const run = Promise.resolve()
        .then(() => callback({ name }))
        .finally(() => held.delete(name));
      queues.set(
        name,
        run.then(
          () => undefined,
          () => undefined
        )
      );
      return run;
    },
  };
  // 用例隔离：上一个用例若以「POST 永不返回」结束，其锁在真实浏览器语义下
  // 仍被持有；测试环境每个用例重建浏览器，故每例开始前清空。
  (globalThis as unknown as { __resetWebLocksForTests?: () => void }).__resetWebLocksForTests =
    () => {
      held.clear();
      queues.clear();
    };
  Object.defineProperty(globalThis.navigator, "locks", {
    value: locks,
    configurable: true,
  });
}

beforeEach(() => {
  const reset = (globalThis as unknown as { __resetWebLocksForTests?: () => void })
    .__resetWebLocksForTests;
  if (reset) reset();
  // 每个用例一份干净 localStorage（jsdom 同文件共享；未清的 hold 会跨用例泄漏）。
  try {
    window.localStorage.clear();
  } catch {
    /* 个别用例自带只读 storage 替身 */
  }
});

// Radix Tooltip/Popper 在 jsdom 里没有 ResizeObserver；补最小替身（仅测试）。
if (!("ResizeObserver" in globalThis)) {
  class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  (globalThis as unknown as { ResizeObserver: typeof ResizeObserverMock }).ResizeObserver =
    ResizeObserverMock;
}
// 配置条目快捷覆盖在 jsdom 里调用 scrollIntoView；补空实现。
if (typeof Element !== "undefined" && !Element.prototype.scrollIntoView) {
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    configurable: true,
    writable: true,
    value: vi.fn(),
  });
}

beforeAll(() => server.listen());
afterEach(async () => {
  server.resetHandlers();
  vi.clearAllMocks();
  // 每个用例 = 一份干净的浏览器配置。C-5 的持久发送槽按设计**跨标签/跨刷新存活**
  // （同源 localStorage + 固定同源 IndexedDB 槽库），若用例之间不清，上一个用例
  // 的未决动作会被下一个用例合法地当成「该目标已有待核对原动作」而锁住发送——
  // 那是正确的产品行为，但会让不相关的用例互相污染。T05 起槽库固定（不再按安装
  // 身份分库），因此这里必须显式清槽库；真实浏览器两页共享同一库的语义不变。
  // 发送槽的提示键（其余 localStorage 键由各用例自行管理）。
  // 槽库本身由 resetPersistentSendSlotForTests 删除。
  try {
    const stale: string[] = [];
    for (let index = 0; index < window.localStorage.length; index += 1) {
      const key = window.localStorage.key(index);
      if (key !== null && key.startsWith("tuvis.mobile.slot.hint.v1:")) stale.push(key);
    }
    for (const key of stale) window.localStorage.removeItem(key);
  } catch {
    /* 某些用例会 stub 掉 storage；清理失败无妨 */
  }
  // IDB 删除是 macrotask 调度：若用例把 fake timers 留到此刻，先恢复真实计时器
  // 再删库，否则删除永远不完成、下一个用例会读到上一个用例的槽。
  if (vi.isFakeTimers()) vi.useRealTimers();
  await resetPersistentSendSlotForTests();
});
afterAll(() => server.close());
