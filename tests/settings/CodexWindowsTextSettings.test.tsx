// M2 · Windows Codex App 纯文本路由的两个偏好（桌面设置页）。
//
// 覆盖计划 Task 4「设置与 DOM」的缺测面：
// - `remote_status.codexWindowsText.preferences` 在场 → 两个开关渲染，checked 分别等于
//   服务端 effective（不按浏览器平台推断）；
// - 字段缺席（旧发行 / 非 Windows / 旧候选）→ 两个开关都不渲染；
// - `settingsUnavailable:true`（preferences 缺席）→ 呈现「无法读取发送设置」而不是写失败
//   「未能保存设置」，且开关禁用、不伪造缺省；
// - 点击 → `remote_set_windows_codex_text_preference`，`kind` 封闭于
//   `native_thread` / `ipc_text_compat`；写失败 → 回显错误并重拉 remote_status 回读真值。
//
// mock/渲染范式沿用 `tests/settings/remoteSection.test.tsx`（vi.hoisted + vi.mock +
// 折叠卡展开）。文案断言钉中文（组件用 useAppTranslation，jsdom 默认 en 下先切 zh）。
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { RemoteSection } from "@/components/settings/RemoteSection";

const { invokeMock, toastSuccessMock, toastErrorMock, toDataUrlMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  toastSuccessMock: vi.fn(),
  toastErrorMock: vi.fn(),
  toDataUrlMock: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
  emit: vi.fn(async () => {}),
}));
vi.mock("sonner", () => ({
  toast: Object.assign(vi.fn(), {
    info: vi.fn(),
    success: toastSuccessMock,
    error: toastErrorMock,
  }),
}));
vi.mock("qrcode", () => ({
  default: { toDataURL: (...args: unknown[]) => toDataUrlMock(...args) },
}));

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});
afterAll(async () => {
  await i18n.changeLanguage("en");
});
beforeEach(() => {
  invokeMock.mockReset();
  toastErrorMock.mockReset();
  toDataUrlMock.mockResolvedValue("data:image/png;base64,mockQR");
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

// ---- fixture：remote_status 形状（只填 RemoteSection 消费的字段）----
const channelsOf = () => ({
  local: { running: true, address: "http://127.0.0.1:9420/m" },
  lan: { enabled: true, running: true, addresses: ["http://192.168.66.202:9420/m"] },
  quick: { enabled: false, running: false, address: null, error: null },
  named: {
    enabled: false,
    running: false,
    connected: false,
    configKey: "named-a",
    address: null,
    error: null,
    reach: { state: "unverified" },
    waiting: null,
  },
  tailscale: {
    enabled: false,
    running: false,
    address: null,
    error: null,
    reach: { state: "unverified" },
    configKey: "tailscale-a",
    waiting: null,
  },
});

const statusOf = (over: Record<string, unknown> = {}) => ({
  enabled: true,
  maxDevices: 10,
  channels: channelsOf(),
  pin: "4827",
  host: { name: "matebook16s", platform: "windows", version: "0.6.8", bootId: "boot-x" },
  enabledTools: [],
  ...over,
});

// `remote_status.codexWindowsText.preferences` 的两项真值（Rust 端装配形状）。
const preferencesOf = (nativeThread: boolean, ipcTextCompat: boolean) => ({
  preferences: {
    nativeThread: { effective: nativeThread, explicit: nativeThread },
    ipcTextCompat: { effective: ipcTextCompat, explicit: ipcTextCompat },
  },
});

// `codex_adapt_status` 最小合法 DTO（S5 卡片挂载即读；本文件断言面不消费它的细节）。
const adaptStatusOf = () => ({
  autoAdaptEnabled: true,
  autoAdaptExplicit: null,
  platform: "windows",
  desktopBuild: "26.1201.5006.0",
  probeKey: "windows|26.1201.5006.0|cli|e1",
  connectionEpoch: 2,
  attemptable: { send: true, state: true },
  evidenced: { state: true, send: false, schema: false },
  schemaEvidence: null,
  lastFailure: null,
  probeStatus: { state: "idle", stage: null, reasonCode: null },
});

type PreferenceCall = { kind?: string; enabled?: boolean };

interface InstallOptions {
  /** 覆盖 remote_status.codexWindowsText；`"absent"` = 旧构建缺失该字段。 */
  windowsText?: Record<string, unknown> | "absent";
  /** 写命令返回的拒绝值；设置后每个写命令都 reject。 */
  preferenceError?: string;
}

/** 安装 invoke mock；两偏好真值由 `state` 驱动，写命令会翻转它（模拟后端落库）。 */
function installInvoke(options: InstallOptions = {}) {
  const state = { nativeThread: true, ipcTextCompat: false };
  const preferenceCalls: PreferenceCall[] = [];
  let statusCalls = 0;
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "remote_status") {
      statusCalls += 1;
      if (options.windowsText === "absent") return statusOf();
      const windowsText =
        options.windowsText ?? preferencesOf(state.nativeThread, state.ipcTextCompat);
      return statusOf({ codexWindowsText: windowsText });
    }
    if (cmd === "codex_adapt_status") return adaptStatusOf();
    if (cmd === "get_setting") return null;
    if (cmd === "remote_devices") return [];
    if (cmd === "remote_set_windows_codex_text_preference") {
      preferenceCalls.push(args as PreferenceCall);
      if (options.preferenceError !== undefined) throw options.preferenceError;
      if (args?.kind === "native_thread") state.nativeThread = args.enabled === true;
      else if (args?.kind === "ipc_text_compat") state.ipcTextCompat = args.enabled === true;
      return undefined;
    }
    return null;
  });
  return {
    preferenceCalls,
    statusCalls: () => statusCalls,
    state,
  };
}

async function openCodexCard() {
  fireEvent.click(screen.getByTestId("tool-config-header-codex"));
  // CodexAdaptSection 挂载后先读 hint 键 + adapt 状态；开关就绪即可断言。
  await waitFor(() => expect(screen.getByTestId("codex-adapt-switch")).toBeTruthy());
}

const nativeSwitch = () => screen.getByTestId("codex-windows-native-thread-switch");
const ipcSwitch = () => screen.getByTestId("codex-windows-ipc-text-compat-switch");

describe("RemoteSection · Windows Codex 文本偏好（M2 设置面）", () => {
  it("preferences 在场：两个开关渲染，checked 分别等于服务端 effective", async () => {
    installInvoke({ windowsText: preferencesOf(true, false) });
    render(<RemoteSection />);
    await openCodexCard();

    expect(await screen.findByTestId("codex-windows-native-thread-switch")).toBeChecked();
    expect(screen.getByTestId("codex-windows-text-settings")).toBeTruthy();
    expect(ipcSwitch()).not.toBeChecked();

    cleanup();

    // 反向真值也必须逐项来自 effective（不写死缺省）
    installInvoke({ windowsText: preferencesOf(false, true) });
    render(<RemoteSection />);
    await openCodexCard();
    expect(await screen.findByTestId("codex-windows-native-thread-switch")).not.toBeChecked();
    expect(ipcSwitch()).toBeChecked();
  });

  it("codexWindowsText 字段缺席：两个开关都不渲染（不推断其它平台继承默认值）", async () => {
    installInvoke({ windowsText: "absent" });
    render(<RemoteSection />);
    await openCodexCard();

    expect(screen.queryByTestId("codex-windows-text-settings")).toBeNull();
    expect(screen.queryByTestId("codex-windows-native-thread-switch")).toBeNull();
    expect(screen.queryByTestId("codex-windows-ipc-text-compat-switch")).toBeNull();
  });

  it("settingsUnavailable：呈现「无法读取发送设置」，开关禁用，不冒充写失败", async () => {
    installInvoke({ windowsText: { settingsUnavailable: true } });
    render(<RemoteSection />);
    await openCodexCard();

    expect(await screen.findByTestId("codex-windows-native-thread-switch")).toBeDisabled();
    expect(screen.getByTestId("codex-windows-text-settings")).toBeTruthy();
    expect(screen.getByTestId("codex-windows-text-settings-unavailable").textContent).toBe(
      i18n.t("mobile.codex.windowsText.settingsUnavailable")
    );
    // 「读取不可证」不是「写失败」——不得借用写失败文案。
    expect(screen.getByTestId("codex-windows-text-settings-unavailable").textContent).not.toContain(
      i18n.t("settings.remote.codexWindowsTextSettingFailed")
    );
    expect(ipcSwitch()).toBeDisabled();
  });

  it("点击两个开关分别写 native_thread / ipc_text_compat，并以回读真值渲染", async () => {
    const api = installInvoke();
    render(<RemoteSection />);
    await openCodexCard();
    expect(await screen.findByTestId("codex-windows-native-thread-switch")).toBeChecked();

    fireEvent.click(nativeSwitch());
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("remote_set_windows_codex_text_preference", {
        kind: "native_thread",
        enabled: false,
      })
    );
    await waitFor(() => expect(nativeSwitch()).not.toBeChecked());

    fireEvent.click(ipcSwitch());
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("remote_set_windows_codex_text_preference", {
        kind: "ipc_text_compat",
        enabled: true,
      })
    );
    await waitFor(() => expect(ipcSwitch()).toBeChecked());

    expect(api.preferenceCalls).toHaveLength(2);
    // kind 封闭于两个 wire 名：不接受任意 KV 键
    for (const call of api.preferenceCalls) {
      expect(["native_thread", "ipc_text_compat"]).toContain(call.kind);
    }
  });

  it("写失败：回显错误、重拉 remote_status 回读真值（开关不假翻转）", async () => {
    const api = installInvoke({ preferenceError: "database is locked" });
    render(<RemoteSection />);
    await openCodexCard();
    expect(await screen.findByTestId("codex-windows-native-thread-switch")).toBeChecked();
    const before = api.statusCalls();

    fireEvent.click(nativeSwitch());

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("remote_set_windows_codex_text_preference", {
        kind: "native_thread",
        enabled: false,
      })
    );
    // 写失败如实提示（未知错误串走「未能保存设置（原文）」兜底）
    await waitFor(() => {
      expect(toastErrorMock).toHaveBeenCalled();
      const message = String(toastErrorMock.mock.calls.at(-1)?.[0] ?? "");
      expect(message).toContain(i18n.t("settings.remote.codexWindowsTextSettingFailed"));
      expect(message).toContain("database is locked");
    });
    // 失败后必须重读 status，让开关回到后端真值（仍为 true）
    await waitFor(() => expect(api.statusCalls()).toBeGreaterThan(before));
    expect(nativeSwitch()).toBeChecked();
  });
});
