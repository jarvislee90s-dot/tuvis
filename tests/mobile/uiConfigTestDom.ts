// 纯 UiConfig scope/属性测试的最小 DOM；真实布局与事件仍由 Chromium 生产 E2E 覆盖。
export function installUiConfigTestDom(origin = "http://127.0.0.1:4177") {
  const values = new Map<string, string>();
  const storage = {
    get length() {
      return values.size;
    },
    clear: () => values.clear(),
    getItem: (key: string) => values.get(key) ?? null,
    key: (index: number) => [...values.keys()][index] ?? null,
    removeItem: (key: string) => {
      values.delete(key);
    },
    setItem: (key: string, value: string) => {
      values.set(key, String(value));
    },
  };
  const classes = new Set<string>();
  const listeners = new Map<string, Set<() => void>>();
  const documentElement = {
    dataset: {} as Record<string, string | undefined>,
    classList: {
      add: (...names: string[]) => names.forEach((name) => classes.add(name)),
      remove: (...names: string[]) => names.forEach((name) => classes.delete(name)),
      contains: (name: string) => classes.has(name),
      toggle: (name: string, force?: boolean) => {
        const enabled = force ?? !classes.has(name);
        if (enabled) classes.add(name);
        else classes.delete(name);
        return enabled;
      },
    },
  };
  const documentValue = {
    documentElement,
    visibilityState: "visible",
    addEventListener: (type: string, listener: () => void) => {
      const entries = listeners.get(type) ?? new Set();
      entries.add(listener);
      listeners.set(type, entries);
    },
    removeEventListener: (type: string, listener: () => void) => {
      listeners.get(type)?.delete(listener);
    },
    dispatchEvent: (type: string) => {
      for (const listener of [...(listeners.get(type) ?? [])]) listener();
    },
  };
  const windowValue = {
    document: documentValue,
    location: { origin },
    matchMedia: () => ({ matches: false }),
    setInterval: (callback: () => void, intervalMs: number) =>
      globalThis.setInterval(callback, intervalMs),
    setTimeout: (callback: () => void, timeoutMs: number) =>
      globalThis.setTimeout(callback, timeoutMs),
    clearTimeout: (timer: ReturnType<typeof globalThis.setTimeout>) =>
      globalThis.clearTimeout(timer),
    clearInterval: (timer: ReturnType<typeof globalThis.setInterval>) =>
      globalThis.clearInterval(timer),
  };
  Object.defineProperties(globalThis, {
    window: { configurable: true, writable: true, value: windowValue },
    matchMedia: { configurable: true, writable: true, value: windowValue.matchMedia },
    document: { configurable: true, writable: true, value: documentValue },
    localStorage: { configurable: true, writable: true, value: storage },
  });
  return { storage, document: documentValue, window: windowValue };
}
