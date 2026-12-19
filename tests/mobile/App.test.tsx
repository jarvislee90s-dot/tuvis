import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { MockEventSource } from "./eventSourceMock";
import type { SessionsResponse } from "@/types/session";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";

// 文案走 mobile.pair.* / mobile.board.* 双语键后按 zh 断言（QuestionCard.test 同款：
// 显式引入并固定中文）。App 渲染 Board 会拉 /host 做连接时语言重评估（无语言字段 →
// 浏览器兜底），jsdom 默认 en-US 会翻回 en——浏览器语言一并钉到 zh（language-toggle 同款）
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

// stub 全局 fetch（盖过 setup.ts 的 msw），探测链路完全确定；结束还原防泄漏到其他用例
afterEach(() => {
  vi.useRealTimers();
  document.cookie = "candidate=; Max-Age=0; path=/";
  vi.unstubAllGlobals();
});

beforeEach(() => {
  MockEventSource.reset();
});

function okSessions(totalCount: number): SessionsResponse {
  return { hostId: "host-a", sessions: [], totalCount, waitingCount: 0 };
}

/** 脚本化 EventSource：首次连接自动送达快照（模拟服务端首帧） */
function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

describe("刷新恢复待本机批准", () => {
  it.each([404, 405, 403])("旧后端状态端点返回 %s 时回落看板探测", async (status) => {
    installSse(okSessions(2));
    const fetchMock = vi.fn(async (url: string) => {
      if (url === "/m/api/v1/pair/status") return new Response(null, { status });
      if (url.includes("/m/api/v1/host")) {
        return Response.json({
          host: { hostId: "host-a", name: "Mac", platform: "macos", version: "0.7.1" },
          enabledTools: [],
          installedTools: [],
        });
      }
      return Response.json(okSessions(2));
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<App />);
    expect(await screen.findByText("2 个会话")).toBeTruthy();
    expect(screen.queryByTestId("pair-pending")).toBeNull();
    expect(fetchMock.mock.calls.filter(([url]) => url === "/m/api/v1/pair/status")).toHaveLength(1);
  });

  it("刷新时已批准直接进入看板", async () => {
    installSse(okSessions(2));
    const fetchMock = vi.fn(async (url: string) => {
      if (url === "/m/api/v1/pair/status") {
        return Response.json({ paired: true, approved: true, hostId: "local" });
      }
      if (url.includes("/m/api/v1/host")) {
        return Response.json({
          host: { hostId: "host-a", name: "Mac", platform: "macos", version: "0.7.1" },
          enabledTools: [],
          installedTools: [],
        });
      }
      return Response.json(okSessions(2));
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<App />);
    expect(await screen.findByText("2 个会话")).toBeTruthy();
    expect(screen.queryByTestId("pair-pending")).toBeNull();
    expect(fetchMock.mock.calls.filter(([url]) => url === "/m/api/v1/pair/pin")).toHaveLength(0);
  });
  it("候选设备刷新时只查询配对状态，不发业务请求", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", undefined);
    const fetchMock = vi.fn(async (url: string) => {
      if (url === "/m/api/v1/pair/status")
        return Response.json({ paired: true, approved: false, hostId: "local" });
      return new Response("", { status: 403 });
    });
    vi.stubGlobal("fetch", fetchMock);
    document.cookie = "candidate=retained; path=/";
    render(<App />);
    await act(async () => {});
    expect(screen.getByTestId("pair-pending")).toBeTruthy();
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      "/m/api/v1/pair/status",
      "/m/api/v1/pair/status",
    ]);
    expect(document.cookie).toContain("candidate=retained");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      "/m/api/v1/pair/status",
      "/m/api/v1/pair/status",
      "/m/api/v1/pair/status",
    ]);
    vi.useRealTimers();
  });
});

describe("App 配对状态机：旧 /pair/status 迟到失效响应", () => {
  it("旧响应报 unpaired 迟到时不得撤销已重新确认的新配对", async () => {
    vi.stubGlobal("EventSource", undefined); // 无 SSE → Board 3s 轮询，403 是唯一判废通道
    let statusCalls = 0;
    let sessionCalls = 0;
    const staleResolvers: Array<(response: Response) => void> = [];
    const approved = () => Response.json({ paired: true, approved: true, hostId: "local" });
    const fetchMock = vi.fn(async (url: string) => {
      if (url === "/m/api/v1/pair/status") {
        statusCalls += 1;
        // 第 2 次查询（旧 403 触发）挂起，稍后以「已失效」迟到；
        // 第 3 次查询（新 403 触发）立即确认已批准。
        if (statusCalls === 2)
          return new Promise<Response>((resolve) => {
            staleResolvers.push(resolve);
          });
        return approved();
      }
      if (url === "/m/api/v1/sessions") {
        sessionCalls += 1;
        return sessionCalls === 1
          ? Response.json(okSessions(2))
          : new Response(null, { status: 403 });
      }
      if (url.includes("/m/api/v1/host")) {
        return Response.json({
          host: { hostId: "host-a", name: "Mac", platform: "macos", version: "0.7.1" },
          enabledTools: [],
          installedTools: [],
        });
      }
      return Response.json(okSessions(2));
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<App />);
    expect(await screen.findByText("2 个会话", {}, { timeout: 4000 })).toBeTruthy();

    // 首个 403（3s 轮询）：onUnpaired 发出旧状态查询并挂起。
    await waitFor(() => expect(staleResolvers).toHaveLength(1), { timeout: 6000 });

    // 第二个 403 发出新查询，明确已批准 → 维持看板。
    await waitFor(() => expect(statusCalls).toBeGreaterThanOrEqual(3), { timeout: 6000 });
    expect(screen.getByText("2 个会话")).toBeTruthy();

    // 旧查询的 unpaired 结果迟到：按 seq 门丢弃，不回 PIN 表单。
    await act(async () => {
      staleResolvers[0](Response.json({ paired: false, approved: false, hostId: "local" }));
      await Promise.resolve();
    });
    expect(screen.queryByTestId("pin-input")).toBeNull();
    expect(screen.getByText("2 个会话")).toBeTruthy();
  }, 20000);
});

describe("App 配对状态机：探测成功 → 配对页卸载（已配对设备刷新免重配）", () => {
  it("已配对设备：Board 首帧快照到达后配对页卸载，直接进看板（SSE 主通道）", async () => {
    installSse(okSessions(2));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url === "/m/api/v1/pair/status") {
          return new Response(null, { status: 404 });
        }
        return new Response(
          JSON.stringify(
            url.endsWith("/host")
              ? {
                  host: { hostId: "host-a", name: "A", platform: "macos", version: "1" },
                  enabledTools: [],
                  installedTools: [],
                }
              : okSessions(2)
          ),
          { status: 200 }
        );
      })
    );
    render(<App />);

    // 首帧：探测中（paired=null），配对页先出（沿用不闪白口径）；
    // P3-b：探测期渲染连接指示器而非密码表单（区分「探测中」与「未配对」）
    expect(screen.getByText("兔维斯 远程接入")).toBeTruthy();
    expect(screen.getByTestId("probe-indicator")).toBeTruthy();
    expect(screen.queryByTestId("pin-input")).toBeNull();

    // 首帧快照到达（"2 个会话" 仅在成功数据到达后渲染；首帧 = 探测）
    expect(await screen.findByText("2 个会话")).toBeTruthy();
    // 配对页已卸载 —— Critical 回归锁：删除首帧成功回调后本断言变红
    expect(screen.queryByText("兔维斯 远程接入")).toBeNull();
  });

  it("网络异常（SSE 起不来 + 轮询失败）：不误判已配对，配对页保持且看板提示重试", async () => {
    vi.stubGlobal("EventSource", undefined); // 环境不支持 SSE → 立即降级轮询
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    render(<App />);
    // 等降级轮询的 catch 路径执行完（loadError 横幅渲染在隐藏的 Board 里，DOM 存在即可查）
    expect(await screen.findByText(/网络连接失败/)).toBeTruthy();
    // 配对页仍在：网络异常不得触发 null→true 翻转
    expect(screen.getByText("兔维斯 远程接入")).toBeTruthy();
  });

  it("R05：同页同名主机 A→B 以稳定 hostId 推进代际并作废旧确认", async () => {
    vi.useFakeTimers();
    let hostCalls = 0;
    let resolveCreate: ((response: Response) => void) | null = null;
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url === "/m/api/v1/pair/status") {
          return Response.json({ paired: true, approved: true, hostId: "host-a" });
        }
        if (url === "/m/api/v1/host") {
          hostCalls += 1;
          const hostId = hostCalls === 1 ? "host-a" : "host-b";
          return new Response(
            JSON.stringify({
              host: {
                name: "same-name",
                // C-7：新建会话只在 Windows 主机可用；本用例的 host 请求计数
                // 不为平台门服务，固定成支持平台以免被前置禁用。
                platform: "windows",
                version: "1.0.0",
                bootId: hostId,
                hostId,
              },
              enabledTools: ["claude"],
              installedTools: ["claude"],
            }),
            { status: 200 }
          );
        }
        if (url.includes("/create-projects")) {
          return new Response('{"projects":[]}', { status: 200 });
        }
        if (url === "/m/api/v1/session-create") {
          return new Promise<Response>((resolve) => {
            resolveCreate = resolve;
          });
        }
        return new Response(JSON.stringify(okSessions(0)), { status: 200 });
      })
    );

    try {
      render(<App />);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
      });
      fireEvent.click(screen.getAllByTestId("create-open")[0]);
      fireEvent.click(screen.getByTestId("create-tool-claude"));
      fireEvent.click(screen.getByTestId("create-manual-toggle"));
      fireEvent.change(screen.getByTestId("create-manual-input"), {
        target: { value: "/tmp/r05" },
      });
      fireEvent.click(screen.getByTestId("create-submit"));
      const epochAtConfirmation = currentPairingEpoch();
      fireEvent.click(screen.getByTestId("create-confirm"));
      await act(async () => {
        await Promise.resolve();
      });

      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
        await Promise.resolve();
      });
      expect(hostCalls).toBeGreaterThanOrEqual(2);
      expect(currentPairingEpoch()).toBeGreaterThan(epochAtConfirmation);
      expect(screen.queryByTestId("create-sheet")).toBeNull();

      await act(async () => {
        resolveCreate?.(new Response('{"taskId":1,"hasActiveSession":false}', { status: 200 }));
        await Promise.resolve();
      });
      expect(screen.queryByTestId("create-sheet")).toBeNull();
    } finally {
      resolveCreate?.(new Response("{}", { status: 500 }));
      vi.useRealTimers();
    }
  });
});
