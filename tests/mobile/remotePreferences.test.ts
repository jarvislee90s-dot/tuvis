// F05：远程本地偏好按「origin + 已核实主机指纹」隔离。
//
// 契约（task-5-brief 逐字）：
// - scope = `${origin}|${fingerprint}`；主机未确认前用中性 pending scope，不读 A 槽；
// - 旧 origin-only 记录做一次安全迁移：仅当本 origin 尚未记录过其他主机时，
//   复制到首个 host 槽；host-map 已指向其他 fingerprint → B 不继承 A；
// - 主机存储损坏/不可读回退默认，不抛错。
import { beforeEach, describe, expect, it } from "vitest";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  currentRemotePreferences,
  remotePreferencesHostMapKey,
  remotePreferencesHostScope,
  remotePreferencesKey,
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
  updateRemotePreferences,
} from "@/mobile/remote-preferences";

const ORIGIN = "https://same-origin.example";
const HOST_A = "host-a|macos";
const HOST_B = "host-b|macos";
const readingDefaults = { messageTime: "both", messageTimeRange: "each", showMessageRole: false };

/** 旧版（UI-2 前）记录：只有 fontScale，没有 textSize/uiScale */
const LEGACY_RECORD = {
  version: 1,
  theme: "light",
  fontScale: 1.25,
  sound: false,
  attachmentEntry: true,
} as const;

/** LEGACY_RECORD 迁移后的生效形态：textSize 由 fontScale 派生，uiScale 固定 100 */
const LEGACY_RECORD_MIGRATED = {
  version: 1,
  theme: "light",
  textSize: "large",
  uiScale: 100,
  fontScale: 1.25,
  sound: false,
  attachmentEntry: true,
  ...readingDefaults,
} as const;

/** S5：迁移只保辅助偏好；外观以主机快照/默认为准。 */
const LEGACY_RECORD_EFFECTIVE = {
  ...LEGACY_RECORD_MIGRATED,
  theme: "dark",
  textSize: "standard",
  fontScale: 1,
} as const;

/** 系统偏好 shim：非浅色 → 默认主题 dark（与 theme.ts 默认口径一致） */
function installMatchMedia(prefersLight: boolean) {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: prefersLight && query.includes("prefers-color-scheme: light"),
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    }),
  });
}

beforeEach(() => {
  localStorage.clear();
  resetFirstSeenHostCacheForTests();
  installMatchMedia(false);
  // 清模块快照（scope 切换会丢弃上一用例的内存值）
  setRemotePreferencesScope("test-reset");
});

describe("远程偏好：主机 scope 与 origin-only 记录迁移", () => {
  it("首个主机继承旧 origin 记录，并记录 host-map", () => {
    localStorage.setItem(remotePreferencesKey(ORIGIN), JSON.stringify(LEGACY_RECORD));

    const scope = remotePreferencesHostScope(ORIGIN, HOST_A);
    expect(scope).toBe(`${ORIGIN}|${HOST_A}`);
    setRemotePreferencesScope(scope);

    expect(currentRemotePreferences()).toEqual(LEGACY_RECORD_EFFECTIVE);
    expect(localStorage.getItem(remotePreferencesHostMapKey(ORIGIN))).toBe(HOST_A);
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey(scope)) ?? "null")).toEqual(
      LEGACY_RECORD_MIGRATED
    );
  });

  it("v1 旧记录缺 attachmentEntry：按默认开启解析（additive 字段不改版本号）", () => {
    // 旧版本写下的记录没有该字段；若整体判损坏，用户主题/字号会被无端重置。
    localStorage.setItem(
      remotePreferencesKey(ORIGIN),
      JSON.stringify({ version: 1, theme: "light", fontScale: 0.75, sound: false })
    );
    const scope = remotePreferencesHostScope(ORIGIN, HOST_A);
    setRemotePreferencesScope(scope);
    const prefs = currentRemotePreferences();
    expect(prefs.theme).toBe("dark");
    expect(prefs.fontScale).toBe(1);
    expect(prefs.attachmentEntry).toBe(true);
  });

  it("host-map 已指向 A：同一 origin 换绑 B 时不继承 A 的槽位或旧镜像", () => {
    localStorage.setItem(remotePreferencesKey(ORIGIN), JSON.stringify(LEGACY_RECORD));

    const scopeA = remotePreferencesHostScope(ORIGIN, HOST_A);
    setRemotePreferencesScope(scopeA);
    expect(currentRemotePreferences()).toEqual(LEGACY_RECORD_EFFECTIVE);
    // A 首次写入会镜像旧 key 并认领 legacy-owner
    updateRemotePreferences({ theme: "light", fontScale: 1.25, sound: false });

    // 换绑 B：host-map 已属 A → 不复制 origin 旧记录，也不吃 A 写下的旧镜像
    const scopeB = remotePreferencesHostScope(ORIGIN, HOST_B);
    setRemotePreferencesScope(scopeB);

    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
      ...readingDefaults,
    });
    expect(localStorage.getItem(remotePreferencesKey(scopeB))).toBeNull();
    expect(localStorage.getItem(remotePreferencesHostMapKey(ORIGIN))).toBe(HOST_A);
    // A 的槽位原样保留（其内容也是迁移后的规范形态）
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey(scopeA)) ?? "null")).toEqual(
      LEGACY_RECORD_MIGRATED
    );
  });

  it("首个主机槽已有记录时不覆盖；损坏的 origin 记录按缺失处理", () => {
    const scopeA = `${ORIGIN}|${HOST_A}`;
    const existing = { version: 1, theme: "dark", fontScale: 0.75, sound: true } as const;
    localStorage.setItem(remotePreferencesKey(scopeA), JSON.stringify(existing));
    localStorage.setItem(remotePreferencesKey(ORIGIN), JSON.stringify(LEGACY_RECORD));

    // host-map 缺失但 host 槽已存在（迁移半完成）→ 保留槽内新记录
    expect(remotePreferencesHostScope(ORIGIN, HOST_A)).toBe(scopeA);
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey(scopeA)) ?? "null")).toEqual(
      existing
    );
    expect(localStorage.getItem(remotePreferencesHostMapKey(ORIGIN))).toBe(HOST_A);

    localStorage.clear();
    localStorage.setItem(remotePreferencesKey(ORIGIN), "{not-json");
    setRemotePreferencesScope("test-reset");
    const scopeB = remotePreferencesHostScope(ORIGIN, HOST_B);
    setRemotePreferencesScope(scopeB);
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
      ...readingDefaults,
    });
    expect(localStorage.getItem(remotePreferencesKey(scopeB))).toBeNull();
  });

  it("主机未确认的 pending scope 不读取 A 的槽位与全局镜像", () => {
    const scopeA = remotePreferencesHostScope(ORIGIN, HOST_A);
    setRemotePreferencesScope(scopeA);
    updateRemotePreferences({ theme: "light", fontScale: 1.25, sound: false });
    expect(currentRemotePreferences().theme).toBe("light");

    setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
      ...readingDefaults,
    });
  });

  it("pending 写偏好只进内存：不落任何记录/旧镜像，host 确认后不继承", () => {
    setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
    expect(localStorage.length).toBe(0);
    updateRemotePreferences({ theme: "light", fontScale: 1.25, sound: false });
    expect(currentRemotePreferences()).toMatchObject({
      theme: "light",
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
      ...readingDefaults,
    });
    expect(localStorage.length).toBe(0);

    const scopeA = remotePreferencesHostScope(ORIGIN, HOST_A);
    setRemotePreferencesScope(scopeA);
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
      ...readingDefaults,
    });
    expect(localStorage.getItem(remotePreferencesKey(scopeA))).toBeNull();
  });

  it("旧镜像无 legacy-owner：首次主机迁入专属记录，B 不继承", () => {
    localStorage.setItem("tuvis-theme", "light");
    localStorage.setItem("mam-mobile-sound", "off");

    const scopeA = remotePreferencesHostScope(ORIGIN, HOST_A);
    setRemotePreferencesScope(scopeA);
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: false,
      attachmentEntry: true,
      ...readingDefaults,
    });
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey(scopeA)) ?? "null")).toEqual({
      version: 1,
      theme: "light",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: false,
      attachmentEntry: true,
      ...readingDefaults,
    });

    const scopeB = remotePreferencesHostScope(ORIGIN, HOST_B);
    setRemotePreferencesScope(scopeB);
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
      ...readingDefaults,
    });
    expect(localStorage.getItem(remotePreferencesKey(scopeB))).toBeNull();
  });

  it("存储读取抛错：pending/host 读取不崩、回退默认；pending 写入仍走内存", () => {
    setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("SecurityError");
    });
    try {
      expect(() => currentRemotePreferences()).not.toThrow();
      expect(currentRemotePreferences().theme).toBe("dark");
      // pending 不读任何存储（连 origin/A/legacy 的读取都不发生）
      expect(getSpy).not.toHaveBeenCalled();

      const scopeA = remotePreferencesHostScope(ORIGIN, HOST_A);
      setRemotePreferencesScope(scopeA);
      expect(() => currentRemotePreferences()).not.toThrow();
      expect(currentRemotePreferences()).toEqual({
        version: 1,
        theme: "dark",
        textSize: "standard",
        uiScale: 100,
        fontScale: 1,
        sound: true,
        attachmentEntry: true,
        ...readingDefaults,
      });

      setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
      expect(() => updateRemotePreferences({ fontScale: 1.25 })).not.toThrow();
      expect(currentRemotePreferences().fontScale).toBe(1.25);
    } finally {
      getSpy.mockRestore();
    }
  });

  it("host-map 写入失败：不复制 origin 旧记录；存储恢复后 B 也不重新认领", () => {
    localStorage.setItem(remotePreferencesKey(ORIGIN), JSON.stringify(LEGACY_RECORD));
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("QuotaExceededError");
    });
    const scopeA = remotePreferencesHostScope(ORIGIN, HOST_A);
    try {
      expect(scopeA).toBe(`${ORIGIN}|${HOST_A}`);
      expect(localStorage.getItem(remotePreferencesKey(scopeA))).toBeNull();
      expect(localStorage.getItem(remotePreferencesHostMapKey(ORIGIN))).toBeNull();
    } finally {
      setSpy.mockRestore();
    }

    // 存储恢复后 B 再配对：进程内已记住首个 host = A，不把缺失 host-map 当首次认领
    const scopeB = remotePreferencesHostScope(ORIGIN, HOST_B);
    setRemotePreferencesScope(scopeB);
    expect(localStorage.getItem(remotePreferencesHostMapKey(ORIGIN))).toBeNull();
    expect(localStorage.getItem(remotePreferencesKey(scopeB))).toBeNull();
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
      ...readingDefaults,
    });
  });
});
