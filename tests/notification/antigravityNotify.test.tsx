// tests/notification/antigravityNotify.test.tsx — Antigravity P2.3 / 任务 6 通知回放测试：
// 覆盖全部 6 组场景：
// 1. 同一 pendingObjectId 重复上报、用户聚焦桌面窗口后未答 → 红灯仅提醒一次，聚焦不清除待办；
// 2. A 审批解决后立即出现不同 pendingObjectId 的 B（灯色仍红未变）→ B 必须重新提醒一次；
// 3. 长编译零 Token 无未决对象 → 黄灯，审批提醒 0 次；
// 4. 主待答、子任务停止 → 保持主卡红灯，不触发主卡完成通知；
// 5. Stop 后自动续跑再正式空闲 → 续跑期零完成通知，稳定 3s 转绿后至多提醒一次；
// 6. statusUncertain = true（如 Mac App 无法排除计划待审）→ 禁止触发完成声音/系统通知。
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock, sendNotificationMock, playCompletionSoundMock, addHistoryMock } = vi.hoisted(
  () => ({
    invokeMock: vi.fn(),
    sendNotificationMock: vi.fn(),
    playCompletionSoundMock: vi.fn(),
    addHistoryMock: vi.fn(),
  })
);

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: sendNotificationMock,
  onAction: vi.fn(async () => () => {}),
  registerActionTypes: vi.fn(async () => {}),
}));
vi.mock("@/lib/audio", () => ({ playCompletionSound: playCompletionSoundMock }));
vi.mock("@/lib/notificationHistory", () => ({ addHistory: addHistoryMock }));
vi.mock("@/components/pet/petConfig", () => ({
  petSuppressPopup: () => false,
  petSoundTakeover: () => false,
}));

import { useSessionStore } from "@/stores/sessionStore";
import { useNotification, GREEN_STABLE_MS } from "@/hooks/useNotification";
import type { Session } from "@/types/session";

const mkAgySession = (overrides: Partial<Session> = {}): Session => ({
  id: "agy:cli:100:conv-1",
  agentType: "antigravity",
  form: "cli",
  projectName: "Demo",
  projectPath: "/tmp/demo",
  title: "AGY Task",
  gitBranch: null,
  githubUrl: null,
  status: "processing",
  lastMessage: null,
  lastMessageRole: null,
  lastMessageSubagentReport: false,
  flapFromSubagentActivity: false,
  lastActivityAt: new Date().toISOString(),
  pid: 4242,
  cpuUsage: 0,
  activeSubagentCount: 0,
  jumpSupported: true,
  unread: false,
  ...overrides,
});

const redNotices = () =>
  sendNotificationMock.mock.calls.filter(
    ([n]) => typeof n?.body === "string" && n.body.startsWith("等待操作")
  ).length;

const greenNotices = () =>
  sendNotificationMock.mock.calls.filter(
    ([n]) => typeof n?.body === "string" && n.body.startsWith("空闲")
  ).length;

const drain = async () => {
  for (let i = 0; i < 10; i++) {
    await act(async () => {
      await Promise.resolve();
    });
  }
};

const setSessions = (sessions: Session[]) => {
  act(() => {
    useSessionStore.setState({ sessions });
  });
};

const advance = async (ms: number) => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
};

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "show_notification_window") throw new Error("no popup in jsdom");
    return null;
  });
  sendNotificationMock.mockReset();
  playCompletionSoundMock.mockReset();
  addHistoryMock.mockReset();
  useSessionStore.setState({ sessions: [] });
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("Antigravity 通知回放（P2.3 / 任务 6）", () => {
  it("中断提示附具体原因和最后正文，不能误响完成音", async () => {
    renderHook(() => useNotification());
    await drain();
    setSessions([mkAgySession({ status: "processing", form: "app" })]);
    await drain();
    setSessions([
      mkAgySession({
        status: "waiting",
        form: "app",
        statusReason: "stop_interrupted",
        lastMessage: "reply",
      }),
    ]);
    await drain();
    expect(invokeMock).toHaveBeenCalledWith(
      "show_notification_window",
      expect.objectContaining({
        payload: expect.objectContaining({
          statusColor: "red",
          statusReason: "stop_interrupted",
          lastMessage: "reply",
        }),
      })
    );
    expect(playCompletionSoundMock).not.toHaveBeenCalled();
  });

  it("场景 1：同一 pendingObjectId 重复上报且聚焦桌面窗口后未答 → 红灯仅提醒一次，聚焦不清除待办", async () => {
    renderHook(() => useNotification());
    await drain();

    setSessions([mkAgySession({ status: "processing" })]);
    await drain();

    setSessions([mkAgySession({ status: "waiting", pendingObjectId: "pending-A" })]);
    await drain();
    expect(redNotices()).toBe(1);

    // 模拟用户聚焦桌面窗口（不应清除待办或触发重复提醒）
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    await advance(1000);

    // 同一 pendingObjectId 重复上报
    setSessions([
      mkAgySession({
        status: "waiting",
        pendingObjectId: "pending-A",
        lastActivityAt: new Date(Date.now() + 1000).toISOString(),
      }),
    ]);
    await drain();
    expect(redNotices()).toBe(1);

    // 即使超过 5s 去重窗，同一未决对象仍未变化 → 不重复提醒
    await advance(6000);
    setSessions([
      mkAgySession({
        status: "waiting",
        pendingObjectId: "pending-A",
        lastActivityAt: new Date(Date.now() + 7000).toISOString(),
      }),
    ]);
    await drain();
    expect(redNotices()).toBe(1);
  });

  it("场景 2：A 审批解决后立即出现不同 pendingObjectId 的 B（灯色仍红未变）→ B 必须重新提醒一次", async () => {
    renderHook(() => useNotification());
    await drain();

    setSessions([mkAgySession({ status: "processing" })]);
    await drain();

    setSessions([mkAgySession({ status: "waiting", pendingObjectId: "pending-A" })]);
    await drain();
    expect(redNotices()).toBe(1);

    // 5s 内同红灯下立即切换到不同未决对象 B
    await advance(500);
    setSessions([mkAgySession({ status: "waiting", pendingObjectId: "pending-B" })]);
    await drain();
    expect(redNotices()).toBe(2);

    // B 自身重复上报不二次提醒
    await advance(500);
    setSessions([mkAgySession({ status: "waiting", pendingObjectId: "pending-B" })]);
    await drain();
    expect(redNotices()).toBe(2);
  });

  it("场景 3：长编译零 Token 无未决对象 → 保持黄灯，审批提醒 0 次", async () => {
    renderHook(() => useNotification());
    await drain();

    setSessions([mkAgySession({ status: "processing", statusReason: "active_running" })]);
    await drain();

    await advance(15_000);
    setSessions([
      mkAgySession({
        status: "processing",
        statusReason: "silent_recheck",
        pendingObjectId: undefined,
      }),
    ]);
    await drain();

    expect(redNotices()).toBe(0);
    expect(greenNotices()).toBe(0);
    expect(playCompletionSoundMock).not.toHaveBeenCalled();
  });

  it("场景 4：主待答、子任务停止 → 保持主卡红灯，不触发主卡完成通知", async () => {
    renderHook(() => useNotification());
    await drain();

    setSessions([mkAgySession({ status: "processing", activeSubagentCount: 1 })]);
    await drain();

    // 主会话进入待答，子任务仍在运行
    setSessions([
      mkAgySession({
        status: "waiting",
        pendingObjectId: "pending-main-q",
        activeSubagentCount: 1,
      }),
    ]);
    await drain();
    expect(redNotices()).toBe(1);

    // 子任务停止（activeSubagentCount 1 → 0），主卡仍为 waiting
    await advance(2000);
    setSessions([
      mkAgySession({
        status: "waiting",
        pendingObjectId: "pending-main-q",
        activeSubagentCount: 0,
      }),
    ]);
    await drain();
    await advance(GREEN_STABLE_MS + 500);

    expect(redNotices()).toBe(1);
    expect(greenNotices()).toBe(0);
    expect(playCompletionSoundMock).not.toHaveBeenCalled();
  });

  it("场景 5：Stop 后自动续跑再正式空闲 → 续跑期零完成通知，稳定 3s 转绿后至多提醒一次", async () => {
    renderHook(() => useNotification());
    await drain();

    setSessions([mkAgySession({ status: "processing" })]);
    await drain();

    // 短暂进入空闲但 3s 内自动续跑回到 processing
    setSessions([mkAgySession({ status: "idle" })]);
    await drain();
    await advance(1500);
    setSessions([mkAgySession({ status: "processing" })]);
    await drain();
    await advance(GREEN_STABLE_MS);
    expect(greenNotices()).toBe(0);
    expect(playCompletionSoundMock).not.toHaveBeenCalled();

    // 正式空闲并稳定满 3s
    setSessions([mkAgySession({ status: "idle", statusUncertain: false })]);
    await drain();
    await advance(GREEN_STABLE_MS - 100);
    expect(greenNotices()).toBe(0);

    await advance(200);
    await drain();
    expect(greenNotices()).toBe(1);
    expect(playCompletionSoundMock).toHaveBeenCalledTimes(1);
    expect(playCompletionSoundMock).toHaveBeenCalledWith("antigravity");
  });

  it("待核对期间不通知，确认空闲后仍按上一次确定灯色过稳定窗", async () => {
    renderHook(() => useNotification());
    await drain();
    setSessions([mkAgySession({ status: "processing" })]);
    await drain();
    setSessions([mkAgySession({ status: "idle", statusUncertain: true })]);
    await drain();
    await advance(GREEN_STABLE_MS + 100);
    expect(greenNotices()).toBe(0);
    setSessions([mkAgySession({ status: "idle", statusUncertain: false })]);
    await drain();
    await advance(GREEN_STABLE_MS + 100);
    await drain();
    expect(greenNotices()).toBe(1);
  });

  it("绿灯稳定窗中途变灰会取消计时，恢复后重新等待完整窗口", async () => {
    renderHook(() => useNotification());
    await drain();
    setSessions([mkAgySession({ status: "processing" })]);
    await drain();
    setSessions([mkAgySession({ status: "idle" })]);
    await drain();
    await advance(1000);
    setSessions([mkAgySession({ status: "idle", statusUncertain: true })]);
    await drain();
    await advance(GREEN_STABLE_MS);
    expect(greenNotices()).toBe(0);
    setSessions([mkAgySession({ status: "idle" })]);
    await drain();
    await advance(GREEN_STABLE_MS - 100);
    expect(greenNotices()).toBe(0);
    await advance(200);
    await drain();
    expect(greenNotices()).toBe(1);
  });

  it("场景 6：statusUncertain = true（如 Mac App 无法排除计划待审）→ 禁止触发完成声音/系统通知", async () => {
    renderHook(() => useNotification());
    await drain();

    setSessions([mkAgySession({ form: "app", status: "processing" })]);
    await drain();
    invokeMock.mockClear();

    setSessions([
      mkAgySession({
        form: "app",
        status: "idle",
        statusUncertain: true,
        statusReason: "app_stop_uncertain_plan_review",
      }),
    ]);
    await drain();
    await advance(GREEN_STABLE_MS + 1000);
    await drain();

    expect(greenNotices()).toBe(0);
    expect(playCompletionSoundMock).not.toHaveBeenCalled();
    expect(addHistoryMock).not.toHaveBeenCalled();
    expect(invokeMock).not.toHaveBeenCalledWith("get_setting", expect.anything());
  });
});
