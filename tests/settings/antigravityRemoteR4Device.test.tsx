import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import i18n from "@/i18n";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeAll(async () => {
  await i18n.changeLanguage("en");
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

type DevState = Record<string, unknown>;

const completeStatus = {
  shared: "auto-start",
  sharedEnabled: true,
  takeoverEnabled: true,
  statusline: "managed",
  listener: "present",
  window: "verified",
  peer: "connected",
  body: "readable",
  send: "dev_test",
  owned: true,
  supported: true,
  configIntegrity: "complete",
};

const incompleteStatus = {
  ...completeStatus,
  statusline: "missing",
  window: "unselected",
  peer: "unconnected",
  body: "summary",
  send: "unavailable",
  configIntegrity: "incomplete",
};

const twoDevices = [
  { id: "dev-1", name: "Phone 1", firstPairedAt: 1, lastSeenAt: 2, online: true },
  { id: "dev-2", name: "Phone 2", firstPairedAt: 3, lastSeenAt: 4, online: true },
];

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const flush = async () => {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
};

function baseHandler(overrides: {
  dev?: DevState;
  setup?: Record<string, unknown>;
  devices?: unknown[];
  setDev?: (args?: Record<string, unknown>) => unknown;
  repair?: () => unknown;
  readDevImpl?: (args?: Record<string, unknown>) => Promise<unknown> | unknown;
}) {
  return (cmd: string, args?: Record<string, unknown>): unknown => {
    switch (cmd) {
      case "list_antigravity_instances":
        return [];
      case "read_antigravity_cli_setup":
        return overrides.setup ?? completeStatus;
      case "read_antigravity_dev_test":
        return overrides.readDevImpl
          ? overrides.readDevImpl(args)
          : (overrides.dev ?? {
              buildAllowed: true,
              enabled: false,
              deviceId: null,
              deviceKey: null,
              hostWide: false,
            });
      case "remote_devices":
        return overrides.devices ?? twoDevices;
      case "set_antigravity_dev_test":
        if (overrides.setDev) return overrides.setDev(args);
        if (args?.enabled && !args?.deviceId && !args?.allowHostWide) {
          throw "device_required";
        }
        return {
          buildAllowed: true,
          enabled: Boolean(args?.enabled),
          deviceId: args?.deviceId ?? null,
          deviceKey: "key",
          hostWide: Boolean(args?.allowHostWide),
        };
      case "repair_antigravity_cli_config":
        return overrides.repair
          ? overrides.repair()
          : {
              cliOk: true,
              shared: "auto-start",
              sharedOutcome: "preserved",
              hookState: "managed",
              statuslineState: "managed",
              listener: "present",
              statuslineSnapshot: "saved",
              configIntegrity: "complete",
              repaired: true,
            };
      default:
        return undefined;
    }
  };
}

function mockInvoke(handler: (cmd: string, args?: Record<string, unknown>) => unknown) {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  rpc.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => handler(cmd, args));
  return rpc;
}

async function renderExpandedCard() {
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  return screen.findByRole("switch", { name: "Allow remote send dev-test" });
}

describe("agy_r4_t07_desktop_device_grant", () => {
  it("agy_r4_t07_does_not_default_to_first_device_and_prompts_device_required_before_grant", async () => {
    const calls: Array<[string, Record<string, unknown> | undefined]> = [];
    mockInvoke((cmd, args) => {
      calls.push([cmd, args]);
      return baseHandler({})(cmd, args);
    });

    const devSwitch = await renderExpandedCard();
    const select = (await screen.findByLabelText("Dev-test device")) as HTMLSelectElement;
    await waitFor(() => expect(twoDevices.length).toBe(2));
    await flush();

    expect(select.value, "devDevice 初始必须为空，不能默认第一台 dev-1").toBe("");

    fireEvent.click(devSwitch);

    // 前端本地提示选择设备（deviceRequired 文案）；即便发起写请求也必须不带第一台设备
    await waitFor(() => {
      expect(
        screen.queryByText("Choose a paired device first."),
        "未选设备且未显式选主机范围时应提示 deviceRequired"
      ).toBeInTheDocument();
    });
    expect(devSwitch).not.toBeChecked();
    expect(screen.queryByText("Dev test enabled")).toBeNull();
    for (const [cmd, args] of calls) {
      if (cmd === "set_antigravity_dev_test" && args?.enabled) {
        expect(args.deviceId ?? null).toBeNull();
        expect(args.allowHostWide).toBe(false);
      }
    }
  });

  it("agy_r4_t07_restores_authorized_device_by_device_id_not_first_device", async () => {
    mockInvoke(
      baseHandler({
        dev: {
          buildAllowed: true,
          enabled: true,
          deviceId: "dev-2",
          deviceKey: "hashed-key-of-dev-2",
          hostId: "host-1",
          sessionId: "",
          hostWide: false,
          deviceInvalid: false,
        },
      })
    );

    const devSwitch = await renderExpandedCard();
    await waitFor(() => expect(devSwitch).toBeChecked());
    await waitFor(() => {
      const select = screen.getByLabelText("Dev-test device") as HTMLSelectElement;
      expect(select.value).toBe("dev-2");
    });
  });

  it("agy_r4_t07_removed_device_shows_invalid_notice_and_not_enabled", async () => {
    mockInvoke(
      baseHandler({
        devices: twoDevices, // dev-removed 已被移除，不在花名册中
        dev: {
          buildAllowed: true,
          enabled: false,
          deviceInvalid: true,
          deviceId: "dev-removed",
          deviceKey: "hashed-removed-key",
          hostId: "host-1",
          sessionId: "",
          hostWide: false,
        },
      })
    );

    const devSwitch = await renderExpandedCard();
    await flush();
    await waitFor(() => {
      expect(screen.queryByText("Dev test enabled")).toBeNull();
      const notice = screen.queryByText(
        /not valid|invalid|revoked|expired|失效|未通过有效性|重新配对|刷新设备/i
      );
      expect(notice, "已授权设备失效时应展示 deviceInvalid 失效提示而非静默抹掉").not.toBeNull();
    });
    expect(devSwitch).not.toBeChecked();
  });

  it("agy_r4_t07_refreshes_on_window_focus_when_expanded", async () => {
    const rpc = mockInvoke(baseHandler({}));
    await renderExpandedCard();
    await waitFor(() =>
      expect(
        rpc.mock.calls.filter(([cmd]) => cmd === "read_antigravity_dev_test").length
      ).toBeGreaterThanOrEqual(1)
    );
    const before = rpc.mock.calls.filter(([cmd]) => cmd === "read_antigravity_dev_test").length;

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
      await Promise.resolve();
    });

    await waitFor(() => {
      expect(
        rpc.mock.calls.filter(([cmd]) => cmd === "read_antigravity_dev_test").length
      ).toBeGreaterThan(before);
    });
  });

  it("agy_r4_t07_polls_every_10s_serially_without_stacking_inflight_loads", async () => {
    let readCount = 0;
    const pendingReads: Array<ReturnType<typeof deferred<DevState>>> = [];
    mockInvoke(
      baseHandler({
        readDevImpl: () => {
          readCount += 1;
          if (readCount === 1) {
            return {
              buildAllowed: true,
              enabled: false,
              deviceId: null,
              deviceKey: null,
              hostWide: false,
            };
          }
          const d = deferred<DevState>();
          pendingReads.push(d);
          return d.promise;
        },
      })
    );

    const devSwitch = await renderExpandedCard();
    await waitFor(() => expect(readCount).toBe(1));
    expect(devSwitch).toBeInTheDocument();

    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    try {
      // 开启 fake timers 后触发一次 focus 重读（第 2 次进入 pending 挂起），使后续 tick 在 fake clock 上调度。
      await act(async () => {
        window.dispatchEvent(new Event("focus"));
        await Promise.resolve();
      });
      expect(readCount, "focus 应立即触发第 2 次串行读取").toBe(2);
      await act(async () => {
        vi.advanceTimersByTime(10000);
      });
      expect(readCount, "在途 load 未完成时每 10 秒不叠加新 load").toBe(2);

      // 第 2 次读取仍未完成时再推进 20 秒：不得叠加第 3/4 个并发读（一次只能有一个 load）
      await act(async () => {
        vi.advanceTimersByTime(20000);
      });
      expect(readCount, "前一个 load 未完成时不得叠加并发 load").toBe(2);

      await act(async () => {
        pendingReads.forEach((d) =>
          d.resolve({
            buildAllowed: true,
            enabled: false,
            deviceId: null,
            deviceKey: null,
            hostWide: false,
          })
        );
        await Promise.resolve();
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("agy_r4_t07_poll_does_not_overwrite_unsaved_device_draft", async () => {
    mockInvoke(
      baseHandler({
        dev: {
          buildAllowed: true,
          enabled: false,
          deviceId: "dev-1",
          deviceKey: "k1",
          hostWide: false,
        },
      })
    );
    await renderExpandedCard();
    const select = (await screen.findByLabelText("Dev-test device")) as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe("dev-1"));

    fireEvent.change(select, { target: { value: "dev-2" } });
    expect(select.value).toBe("dev-2");

    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    try {
      await act(async () => {
        vi.advanceTimersByTime(20000);
      });
      expect(select.value).toBe("dev-2");
    } finally {
      vi.useRealTimers();
    }
  });

  it("agy_r4_t07_slow_pre_write_response_does_not_overwrite_newer_write_state", async () => {
    let devState: DevState = {
      buildAllowed: true,
      enabled: false,
      deviceId: "dev-1",
      deviceKey: "k1",
      hostWide: false,
    };
    const slowPreWrite = deferred<DevState>();
    const preWriteSnap = { ...devState };
    let holdNextRead = false;

    mockInvoke(
      baseHandler({
        readDevImpl: () => {
          if (holdNextRead) {
            holdNextRead = false;
            return slowPreWrite.promise;
          }
          return { ...devState };
        },
        setDev: (args) => {
          devState = {
            buildAllowed: true,
            enabled: Boolean(args?.enabled),
            deviceId: (args?.deviceId as string) ?? null,
            deviceKey: "k2",
            hostWide: Boolean(args?.allowHostWide),
          };
          return { ...devState };
        },
      })
    );

    const devSwitch = await renderExpandedCard();
    const select = (await screen.findByLabelText("Dev-test device")) as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe("dev-1"));

    // 改草稿为 dev-2，并发起一次写前慢读（快照仍是 enabled:false / dev-1）
    fireEvent.change(select, { target: { value: "dev-2" } });
    holdNextRead = true;
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
      await Promise.resolve();
    });

    // 在慢读未返回时完成写授权 dev-2
    fireEvent.click(devSwitch);
    await waitFor(() => expect(devSwitch).toBeChecked());

    // 最后才让写前发起的慢读返回旧的 enabled:false / dev-1
    await act(async () => {
      slowPreWrite.resolve(preWriteSnap);
      await Promise.resolve();
      await Promise.resolve();
    });
    await flush();

    expect(devSwitch, "慢响应旧读不得覆盖刚完成的写授权状态").toBeChecked();
    expect((screen.getByLabelText("Dev-test device") as HTMLSelectElement).value).toBe("dev-2");
  });

  it("agy_r4_t07_repair_config_keeps_valid_grant_untouched", async () => {
    let setupState: Record<string, unknown> = incompleteStatus;
    const devState = {
      buildAllowed: true,
      enabled: true,
      deviceId: "dev-1",
      deviceKey: "k1",
      hostWide: false,
    };
    const repairDeferred = deferred<Record<string, unknown>>();
    mockInvoke(
      baseHandler({
        setup: undefined,
        dev: devState,
        repair: () => {
          setupState = completeStatus;
          return repairDeferred.promise;
        },
      })
    );
    // 包装 setup 读取以反映修复后状态
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "read_antigravity_cli_setup") return setupState;
      return baseHandler({
        dev: devState,
        setup: setupState,
        repair: () => repairDeferred.promise,
      })(cmd, args);
    });

    await renderExpandedCard();
    const repairBtn = await screen.findByTestId("agy-repair-config");
    fireEvent.click(repairBtn);

    // 修复在途时原有效 grant 不被本地清空
    expect(screen.getByRole("switch", { name: "Allow remote send dev-test" })).toBeChecked();

    await act(async () => {
      repairDeferred.resolve({
        cliOk: true,
        shared: "auto-start",
        sharedOutcome: "preserved",
        hookState: "managed",
        statuslineState: "managed",
        listener: "present",
        statuslineSnapshot: "saved",
        configIntegrity: "complete",
        repaired: true,
      });
      await Promise.resolve();
    });
    await flush();

    await waitFor(() => {
      expect(screen.getByRole("switch", { name: "Allow remote send dev-test" })).toBeChecked();
      expect((screen.getByLabelText("Dev-test device") as HTMLSelectElement).value).toBe("dev-1");
    });
    expect(vi.mocked(invoke).mock.calls.some(([c]) => c === "restore_antigravity_cli_config")).toBe(
      false
    );
  });
});
