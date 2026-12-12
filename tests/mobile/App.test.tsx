import { act, fireEvent, render, screen } from "@testing-library/react";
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

describe("App 配对状态机：探测成功 → 配对页卸载（已配对设备刷新免重配）", () => {
  it("已配对设备：Board 首帧快照到达后配对页卸载，直接进看板（SSE 主通道）", async () => {
    installSse(okSessions(2));
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async (input: RequestInfo | URL) =>
          new Response(
            JSON.stringify(
              String(input).endsWith("/host")
                ? {
                    host: { hostId: "host-a", name: "A", platform: "macos", version: "1" },
                    enabledTools: [],
                    installedTools: [],
                  }
                : okSessions(2)
            ),
            { status: 200 }
          )
      )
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
