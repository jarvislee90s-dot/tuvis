// tests/session/dismissCard.test.tsx — T2：App 形态卡全部可 X。
// 活跃 App 卡（黄/红）点 X → invoke dismiss_session_card（传当前 status）；
// 未读卡点 X 维持已读语义（mark_session_read）；CLI 卡不显示 X。
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("sonner", () => ({ toast: { info: vi.fn(), error: vi.fn(), success: vi.fn() } }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
// tests/setup.ts 未初始化 i18n，显式引入（fallbackLng=en，与断言文案一致）
import i18n from "@/i18n";
import { SessionCard } from "@/components/sessions/SessionCard";
import {
  __resetSessionMutationWaitersForTest,
  clearPendingSessions,
} from "@/lib/query/optimisticSessions";
import type { Session } from "@/types/session";

void i18n;

const mk = (over: Partial<Session>): Session => ({
  id: "s1",
  agentType: "workbuddy",
  projectName: "项目A",
  projectPath: "/a",
  title: null,
  gitBranch: null,
  githubUrl: null,
  status: "waiting",
  lastMessage: "运行中",
  lastMessageRole: null,
  lastActivityAt: "",
  pid: 42,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "app",
  jumpSupported: true,
  unread: false,
  ...over,
});

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockResolvedValue({ applied: true, version: 1, epoch: 1 });
  clearPendingSessions([{ id: "s1", agentType: "workbuddy" }]);
});

afterEach(() => {
  __resetSessionMutationWaitersForTest();
});

/** SessionCard 通过 useQueryClient 在关闭成功后失效 ["sessions"]，测试需真 Provider */
function renderCard(session: Session, client = new QueryClient()) {
  const invalidate = vi.spyOn(client, "invalidateQueries");
  render(
    <QueryClientProvider client={client}>
      <SessionCard session={session} />
    </QueryClientProvider>
  );
  return invalidate;
}

describe("App 卡 X 关闭（T2）", () => {
  it("活跃 App 卡点 X → invoke dismiss_session_card 且传当前 status", async () => {
    renderCard(mk({ status: "waiting", form: "app", unread: false }));
    fireEvent.click(screen.getByRole("button", { name: /Hide for now/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("dismiss_session_card", {
        agentType: "workbuddy",
        sessionId: "s1",
        status: "waiting",
      })
    );
  });

  it("未读卡点 X 维持已读语义（mark_session_read）", async () => {
    renderCard(mk({ status: "idle", form: "app", unread: true }));
    fireEvent.click(screen.getByRole("button", { name: /Mark read/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("mark_session_read", {
        agentType: "workbuddy",
        sessionId: "s1",
      })
    );
    expect(invokeMock).not.toHaveBeenCalledWith("dismiss_session_card", expect.anything());
  });

  it("CLI 活跃卡显示 X 且点击走 dismiss（2026-09-14：全形态接入 T2）", async () => {
    renderCard(mk({ status: "waiting", form: "cli", unread: false }));
    fireEvent.click(screen.getByRole("button", { name: /Hide for now/i }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("dismiss_session_card", {
        agentType: "workbuddy",
        sessionId: "s1",
        status: "waiting",
      })
    );
  });

  it("关闭成功后失效会话查询，卡片立即按新快照重取（F5）", async () => {
    const invalidate = renderCard(mk({ status: "waiting", form: "app", unread: false }));
    fireEvent.click(screen.getByRole("button", { name: /Hide for now/i }));
    await waitFor(() => expect(invalidate).toHaveBeenCalledWith({ queryKey: ["sessions"] }));
  });

  it("关闭失败也失效查询（回滚乐观隐藏）", async () => {
    invokeMock.mockRejectedValueOnce(new Error("ipc failed"));
    const invalidate = renderCard(mk({ status: "waiting", form: "app", unread: false }));
    fireEvent.click(screen.getByRole("button", { name: /Hide for now/i }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalled());
    // F5-opt：失败在 finally 中 invalidate，权威快照回滚乐观隐藏
    await waitFor(() => expect(invalidate).toHaveBeenCalledWith({ queryKey: ["sessions"] }));
  });

  it("补扫降级（applied=false）保留 pending 等待 epoch 更大的快照，不立即 invalidate", async () => {
    invokeMock.mockResolvedValue({ applied: false, version: 3, epoch: 7 });
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const invalidate = renderCard(mk({ status: "waiting", form: "app", unread: false }));
    fireEvent.click(screen.getByRole("button", { name: /Hide for now/i }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalled());
    await waitFor(() => expect(warn).toHaveBeenCalled());
    // F5 定案：applied=false 不得立刻 invalidate + 清 pending（旧快照会让卡片复活），
    // 等待器必须保留到 `epoch > outcome.epoch` 的快照事件（或 10s 超时）。
    expect(invalidate).not.toHaveBeenCalled();
    expect(warn.mock.calls[0]?.[0]).toContain("applied=false");
    warn.mockRestore();
  });
});

it("同 SID 的原窗只隐藏自己，退窗不移除另一窗或其它工具", async () => {
  const { SessionGrid } = await import("@/components/sessions/SessionGrid");
  const { applyPendingSessions, applyOptimisticSessionMutation, SESSIONS_QUERY_KEY } =
    await import("@/lib/query/optimisticSessions");
  const client = new QueryClient();
  const a = mk({ agentType: "opencode", form: "cli", windowIdentity: "A", title: "window A" });
  const b = { ...a, pid: 43, windowIdentity: "B", title: "window B" };
  const c = mk({ title: "other tool" });
  const grid = (sessions: Session[]) => (
    <QueryClientProvider client={client}>
      <SessionGrid sessions={sessions} />
    </QueryClientProvider>
  );
  const { rerender } = render(grid([a, b, c]));
  const bNode = screen.getByText("window B");
  client.setQueryData(SESSIONS_QUERY_KEY, { sessions: [a, b, c], totalCount: 3, waitingCount: 3 });
  applyOptimisticSessionMutation(client, [a]);
  expect(applyPendingSessions([a, b, c])).toEqual([b, c]);
  expect(client.getQueryData(SESSIONS_QUERY_KEY)).toMatchObject({
    sessions: [b, c],
    totalCount: 2,
  });
  clearPendingSessions([a]);
  rerender(grid([b, c]));
  expect(screen.getByText("window B")).toBe(bNode);
  expect(screen.getByText("other tool")).toBeTruthy();
  rerender(grid([{ ...b, windowIdentity: "new-B" }, c]));
  expect(screen.getByText("window B")).not.toBe(bNode);
  fireEvent.click(screen.getAllByRole("button", { name: /Hide for now/i })[0]);
  await waitFor(() =>
    expect(invokeMock).toHaveBeenCalledWith(
      "dismiss_session_card",
      expect.objectContaining({ windowIdentity: "new-B", sessionId: "s1" })
    )
  );
});

it("原窗失联后保留可信标题，禁用暂离和重新打开，不显示绿色完成态", () => {
  renderCard(
    mk({
      agentType: "opencode",
      form: "cli",
      windowIdentity: "A",
      title: "verified title",
      status: "idle",
      runtimeStateKnown: false,
      windowDisconnected: true,
      jumpSupported: false,
    })
  );
  expect(screen.getByText("Disconnected")).toBeTruthy();
  expect(screen.getByText("verified title")).toBeTruthy();
  expect(screen.getByRole("button", { name: /Hide for now/i })).toBeDisabled();
  expect(screen.getByTestId("session-open")).toBeDisabled();
  expect(document.querySelector(".bg-green-500")).toBeNull();
});

it("原窗未知态暂离上送 unknown，恢复空闲后不再沿用该状态", async () => {
  renderCard(
    mk({
      agentType: "opencode",
      form: "cli",
      status: "idle",
      windowIdentity: "A",
      runtimeStateKnown: false,
    })
  );
  expect(screen.getByText("Status unknown")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: /Hide for now/i }));
  expect(invokeMock).toHaveBeenCalledWith(
    "dismiss_session_card",
    expect.objectContaining({
      sessionId: "s1",
      windowIdentity: "A",
      status: "unknown",
    })
  );
});
