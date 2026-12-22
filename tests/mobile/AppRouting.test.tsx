import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { MockEventSource } from "./eventSourceMock";
import type { Session, SessionsResponse } from "@/types/session";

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

// M3 Task 8：App 三态路由（board ↔ detail；预览是 SessionDetail 内部状态不进路由）。
// Board 常驻挂载 hidden 切换：进入详情后 Board 的 DOM 仍在（数据保持），
// 返回后卡片原样可见。链路与既有 App.test.tsx 同构（SSE 快照驱动探测）。

function sessionFixture(overrides: Partial<Session> = {}): Session {
  return {
    id: "sess-route-1",
    agentType: "claude",
    projectName: "demo-proj",
    projectPath: "/tmp/demo",
    title: "任务标题",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-09-15T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

function okSessions(sessions: Session[]): SessionsResponse {
  return { hostId: "board-test-host", sessions, totalCount: sessions.length, waitingCount: 0 };
}

/** 脚本化 EventSource：连接建立后自动送达快照 */
function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** fetch 分路：host（Board 页头）+ session-messages + session-files + file */
function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url === "/m/api/v1/pair/status") {
        return Response.json({ paired: true, approved: true, hostId: "local" });
      }
      if (url.includes("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Mac",
              platform: "macos",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/session-messages")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: "详情页首条",
                ts: 1,
                collapsed: false,
              },
            ],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/session-files")) {
        return new Response(JSON.stringify({ files: [], truncated: false }), { status: 200 });
      }
      if (url.includes("/file?")) {
        return new Response(JSON.stringify({ content: "x", mime: "text/plain" }), { status: 200 });
      }
      // 归档列表（历史会话区）：必须在 /sessions 分路之前——/sessions-archived
      // 字符串包含 /m/api/v1/sessions，顺序颠倒会被活板分路截胡
      if (url.includes("/sessions-archived")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            archived: [
              {
                sessionId: "dead-1",
                agentType: "claude",
                projectPath: "/tmp/d",
                projectName: "hist-proj",
                title: null,
                lastStatus: "idle",
                lastSeenAt: new Date().toISOString(),
              },
            ],
            projects: ["hist-proj"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(okSessions([])), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

beforeEach(() => {
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("App 路由：看板卡片 ↔ 会话详情", () => {
  it("DSH 同 ID 换实例时详情保留原实例", async () => {
    const a = sessionFixture({
      id: "same",
      agentType: "dsh",
      dshInstanceId: "A",
      projectName: "project-A",
      title: "title-A",
    });
    const b = sessionFixture({
      ...a,
      dshInstanceId: "B",
      projectName: "project-B",
      title: "title-B",
    });
    installSse(okSessions([a]));
    installFetch();
    render(<App />);
    fireEvent.click((await screen.findByText("project-A")).closest("li") as HTMLLIElement);
    const back = await screen.findByTestId("detail-back");
    expect(back.parentElement?.textContent).toContain("title-A");
    await waitFor(() =>
      expect(
        vi
          .mocked(fetch)
          .mock.calls.some(
            ([url]) =>
              String(url).includes("session-messages/guarded?") &&
              String(url).includes("expected_host_id=board-test-host") &&
              String(url).includes("instanceId=A")
          )
      ).toBe(true)
    );
    act(() => MockEventSource.latest().emit("snapshot", okSessions([b])));
    await act(async () => {
      await Promise.resolve();
    });
    expect(back.parentElement?.textContent).toContain("title-A");
    expect(back.parentElement?.textContent).not.toContain("title-B");
  });
  it("卡片点击进入详情（消息可见），返回回到看板且卡片数据保持", async () => {
    installSse(okSessions([sessionFixture()]));
    installFetch();
    render(<App />);

    // 探测成功：配对页卸载，看板卡片出现
    expect(await screen.findByText("demo-proj")).toBeTruthy();
    expect(screen.queryByText("兔维斯 远程接入")).toBeNull();

    // 卡片点击 → 详情视图（Board 转 hidden 但仍挂载）
    fireEvent.click(screen.getByText("demo-proj").closest("li") as HTMLLIElement);
    expect(await screen.findByTestId("detail-back")).toBeTruthy();
    expect(await screen.findByText("详情页首条")).toBeTruthy();
    // Board DOM 仍在（hidden 切换，数据与滚动位置由常驻挂载保持）
    // C11：看板单一顶栏已无「会话看板」标题；以 board-root 与卡片文本作为常驻证据
    expect(screen.getByTestId("board-root")).toBeTruthy();
    expect(screen.getByText("demo-proj")).toBeTruthy();

    // 返回 → 看板恢复，详情卸载
    fireEvent.click(screen.getByTestId("detail-back"));
    expect(screen.queryByTestId("detail-back")).toBeNull();
    expect(screen.getByText("demo-proj")).toBeTruthy();
  });

  it("未配对态不渲染详情入口：卡片点击前（无 SSE 快照）只有配对页", async () => {
    vi.stubGlobal("EventSource", undefined); // 环境不支持 SSE → 降级轮询
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    render(<App />);
    // 探测中（paired=null）：配对页在场，无详情
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(screen.getByText("兔维斯 远程接入")).toBeTruthy();
    expect(screen.queryByTestId("detail-back")).toBeNull();
  });

  // ==== 历史会话路由（spec §7.1）：看板 ↔ 历史页（Board 常驻 hidden，数据保持） ====
  it("历史入口进入历史页（归档卡可见，活板卡仍在 DOM）；返回后历史页卸载、看板回前台", async () => {
    installSse(okSessions([sessionFixture()]));
    installFetch(); // afterEach unstubAllGlobals：本文件惯例每用例自装 fetch mock
    render(<App />);
    await screen.findByText("demo-proj"); // 看板就绪
    fireEvent.click(screen.getByRole("button", { name: "历史会话" }));
    // selector 收窄到卡片 span：项目下拉 <option> 同文本，findByText 多匹配会抛错
    expect(await screen.findByText("hist-proj", { selector: "span" })).toBeTruthy(); // 归档卡渲染
    expect(screen.getByText("任务标题")).toBeTruthy(); // Board 常驻 hidden——活板卡仍在 DOM（数据保持）
    fireEvent.click(screen.getByRole("button", { name: "返回看板" }));
    expect(screen.queryByText("hist-proj")).toBeNull(); // 历史页卸载
    expect(screen.getByText("demo-proj")).toBeTruthy(); // 看板数据原样（无需重拉）
  });
});

describe("同 Cookie 恢复批准不清手机草稿", () => {
  /** 看板首拍正常 → 第二拍 403（唯一判废通道）→ 状态查询按 mode 分路。
   *  记录所有非 GET 请求，验证恢复全程零自动 POST（不借恢复重发旧动作）。 */
  function install403Then(mode: "pending" | "unpaired" | "timeout" | "stale") {
    let statusCalls = 0;
    let sessionCalls = 0;
    let staleResolve: ((r: Response) => void) | null = null;
    const writes: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (init?.method && init.method !== "GET" && !url.endsWith("/session-stop/preview"))
          writes.push(`${init.method} ${url}`);
        if (url === "/m/api/v1/pair/status") {
          statusCalls += 1;
          // mode=pending：第 2 拍 403 触发的状态查询与等待页首拍都返回待批准，
          // 第 4 拍（2500ms 定时器）才批准；mode=timeout：第 2 拍永不返回，
          // 由 onUnpaired 的 5s 看门狗进等待页；mode=unpaired：第 2 拍明确吊销。
          if (statusCalls === 2 && mode === "timeout") {
            return new Promise<Response>(() => {});
          }
          if (statusCalls === 2 && mode === "stale") {
            // 旧查询挂起，恢复批准后再以 unpaired 迟到 —— 必须被序号门丢弃
            return new Promise<Response>((resolve) => {
              staleResolve = resolve;
            });
          }
          if (
            statusCalls === 2 ||
            ((mode === "pending" || mode === "timeout" || mode === "stale") && statusCalls === 3) ||
            (mode === "stale" && statusCalls === 4)
          ) {
            return new Response(
              JSON.stringify(
                mode === "unpaired"
                  ? { error: "pairing_invalid" }
                  : { paired: true, approved: false, hostId: "local" }
              ),
              { status: mode === "unpaired" ? 401 : 200 }
            );
          }
          return new Response(JSON.stringify({ paired: true, approved: true, hostId: "local" }), {
            status: 200,
          });
        }
        if (url === "/m/api/v1/pair/pin") {
          return Response.json({ ok: true, approved: true, hostId: "local" });
        }
        if (url.includes("/session-messages")) {
          return Response.json({ messages: [] });
        }
        if (url.includes("/session-files")) {
          return Response.json({ files: [], truncated: false });
        }
        if (url.includes("/session-subagents")) {
          return Response.json({ subagents: [] });
        }
        if (url.includes("/m/api/v1/host")) {
          return Response.json({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Mac",
              platform: "macos",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude"],
          });
        }
        if (url === "/m/api/v1/sessions") {
          sessionCalls += 1;
          return sessionCalls === 2 || (mode === "stale" && sessionCalls === 3)
            ? new Response(null, { status: 403 })
            : Response.json(okSessions([sessionFixture()]));
        }
        return Response.json({});
      })
    );
    return {
      writes,
      resolveStale: (r: Response) => staleResolve?.(r),
    };
  }

  // 假时钟下不用 findBy*（waitFor 不推进 vitest 时钟）：显式冲几帧微任务即可
  const flush = async () => {
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
  };

  const enterDetailWithDraft = async (text: string) => {
    await flush();
    await flush();
    await flush();
    expect(screen.getByText("demo-proj")).toBeTruthy();
    fireEvent.click(screen.getByText("demo-proj").closest("li") as HTMLLIElement);
    await flush();
    const input = screen.getByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    expect(input).toHaveValue(text);
  };

  it("403 → 待批准 → 同 Cookie 恢复批准：原草稿仍在、零 POST、不重发旧动作", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", undefined); // 无 SSE → 3s 轮询，403 是唯一判废通道
    const { writes } = install403Then("pending");
    render(<App />);
    await enterDetailWithDraft("原 A 草稿");

    // 第二拍 403 → 状态查询返回待批准 → 等待页（Cookie/草稿保留）
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flush();
    expect(screen.getByTestId("pair-pending")).toBeTruthy();

    // PairPage 最小状态轮询读到批准 → 同 Cookie 恢复
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    await flush();
    await flush();
    expect(screen.getByText("demo-proj")).toBeTruthy();
    expect(screen.queryByTestId("pair-pending")).toBeNull();

    // 重新进入 A：草稿原样保留，全程未自动 POST
    fireEvent.click(screen.getByText("demo-proj").closest("li") as HTMLLIElement);
    await flush();
    expect(screen.getByTestId("composer-input")).toHaveValue("原 A 草稿");
    expect(writes).toEqual([]);
  }, 20000);

  it("403 → 状态查询超时 → 同 Cookie 恢复批准同样保留原草稿、零 POST", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", undefined);
    const { writes } = install403Then("timeout");
    render(<App />);
    await enterDetailWithDraft("超时前草稿");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    // 状态查询挂死：5s 看门狗进等待页（不判吊销、不清草稿）
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    await flush();
    expect(screen.getByTestId("pair-pending")).toBeTruthy();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    await flush();
    await flush();
    expect(screen.getByText("demo-proj")).toBeTruthy();
    fireEvent.click(screen.getByText("demo-proj").closest("li") as HTMLLIElement);
    await flush();
    expect(screen.getByTestId("composer-input")).toHaveValue("超时前草稿");
    expect(writes).toEqual([]);
  }, 20000);

  it("恢复批准后迟到的旧状态响应不得撤销新配对或清原草稿", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", undefined);
    const { writes, resolveStale } = install403Then("stale");
    render(<App />);
    await enterDetailWithDraft("不可被迟到响应清掉的草稿");

    // 两拍 403：首拍状态查询挂起，次拍返回待批准 → 等待页
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6000);
    });
    await flush();
    expect(screen.getByTestId("pair-pending")).toBeTruthy();

    // 同 Cookie 恢复批准
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    await flush();
    await flush();
    expect(screen.getByText("demo-proj")).toBeTruthy();

    // 旧查询的 unpaired 迟到：seq 门丢弃，不回 PIN、不清草稿
    await act(async () => {
      resolveStale(new Response(JSON.stringify({ error: "pairing_invalid" }), { status: 401 }));
      await Promise.resolve();
    });
    expect(screen.queryByTestId("pin-input")).toBeNull();
    expect(screen.getByText("demo-proj")).toBeTruthy();
    fireEvent.click(screen.getByText("demo-proj").closest("li") as HTMLLIElement);
    await flush();
    expect(screen.getByTestId("composer-input")).toHaveValue("不可被迟到响应清掉的草稿");
    expect(writes).toEqual([]);
  }, 20000);

  it("真正的新 PIN 配对不继承旧配对草稿或动作", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", undefined);
    const { writes } = install403Then("unpaired");
    render(<App />);
    await enterDetailWithDraft("旧配对草稿");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flush();
    const pinInput = screen.getByTestId("pin-input");
    fireEvent.change(pinInput, { target: { value: "4827" } });
    fireEvent.click(screen.getByRole("button", { name: "进入看板" }));
    await flush();
    await flush();
    expect(screen.getByText("demo-proj")).toBeTruthy();

    fireEvent.click(screen.getByText("demo-proj").closest("li") as HTMLLIElement);
    await flush();
    expect(screen.getByTestId("composer-input")).toHaveValue("");
    // 只有 /pair/pin 这一笔新凭据写入；旧草稿没有被借机重发
    expect(writes).toEqual(["POST /m/api/v1/pair/pin"]);
  }, 20000);
});
