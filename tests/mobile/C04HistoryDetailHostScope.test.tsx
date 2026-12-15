// C04 / R05：历史详情（归档消息）读取的主机身份门。
//
// 契约（本文件锁定的目标行为；当前生产实现尚未满足 → 先红灯）：
// 1. 详情读取必须使用「打开详情/归档列表确认时冻结」的 hostId，随请求下发
//    `expected_host_id`；不得在真正发请求时改用当前已确认的另一台主机。
// 2. hostId 缺失（undefined / null / 空串 / 纯空白）→ 客户端不发起历史读取，
//    不显示任何正文（fail closed）。
// 3. 响应必须携带与请求一致的 `hostId`；缺失 / null / 空串 / 外来主机 → 正文
//    不得上屏（fail closed），同 sessionId 也不能当成当前主机的历史。
// 4. A 详情打开后切到 B：A 的正文立即清空；A 的迟到响应（初始读取或
//    「加载更早」）不得重新上屏或覆盖 B。
// 5. 正例：正确主机读取显示正文；「加载更早消息」仍以翻倍 limit 重拉且两页
//    都绑定同一主机身份。
// 6. 旧宿主拒绝 `/session-messages/guarded`（403/404/405）时必须失败关闭，
//    不得回退旧版 `/session-messages` 读取 B 主机同 ID 正文。
//
// 独立文件：只新增测试，不改生产实现；网络层由脚本化 fetch 假体提供。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import {
  rememberConfirmedHostId,
  resetConfirmedHostIdForTests,
  type ArchivedSession,
  type SessionMessage,
} from "@/mobile/api";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const HOST_A = "c04-history-host-a";
const HOST_B = "c04-history-host-b";
const SESSION_ID = "c04-shared-history-session";

/** 新宿主的主机门读取路由；旧宿主未注册（应 403/404/405）。 */
const GUARDED_MESSAGES = "/m/api/v1/session-messages/guarded";
/** 旧版无主机门读取路由：新客户端不得回退到它。 */
const LEGACY_MESSAGES = "/m/api/v1/session-messages";

/** 同一 sessionId 在 A/B 两台主机都存在（换机后同 ID 撞名正是本组用例的核心）。 */
const card: ArchivedSession = {
  sessionId: SESSION_ID,
  agentType: "codex",
  projectPath: "/tmp/c04-history",
  projectName: "c04-history",
  title: "跨主机同 ID 历史",
  lastStatus: "idle",
  lastSeenAt: "2026-12-01T00:00:00Z",
};

function message(seq: number, content: string): SessionMessage {
  return { seq, role: "user", content, kind: "user", ts: seq, collapsed: false };
}

/** `hostId === undefined` = 响应体缺字段；null / 空串 = 显式无身份。 */
function page(
  hostId: string | null | undefined,
  messages: SessionMessage[],
  truncated = false
): Record<string, unknown> {
  return {
    ...(hostId === undefined ? {} : { hostId }),
    messages,
    truncated,
  };
}

interface PendingRead {
  url: URL;
  resolve: (body: Record<string, unknown>, status?: number) => void;
}

interface FetchHarness {
  calls: URL[];
  reads: PendingRead[];
}

/** 只替身网络层：每次 /session-messages 读取保持挂起，由用例显式放行。 */
function installDeferredFetch(): FetchHarness {
  const calls: URL[] = [];
  const reads: PendingRead[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      calls.push(url);
      return new Promise<Response>((resolve) => {
        reads.push({
          url,
          resolve: (body, status = 200) => {
            resolve(
              new Response(JSON.stringify(body), {
                status,
                headers: { "content-type": "application/json" },
              })
            );
          },
        });
      });
    })
  );
  return { calls, reads };
}

/** 读取请求里携带的冻结主机身份（目标契约：GET 读取沿用 expected_host_id 命名）。 */
function requestedHost(url: URL): string | null {
  return url.searchParams.get("expected_host_id");
}

async function resolveRead(read: PendingRead, body: Record<string, unknown>, status = 200) {
  await act(async () => {
    read.resolve(body, status);
    await Promise.resolve();
  });
}

/** 给已 resolve 的 Response.json() 与被动 effect 一次宏任务机会。 */
async function flushTimer() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

function renderDetail(hostId?: string | null) {
  return render(<ArchiveDetail session={card} hostId={hostId} onBack={() => {}} />);
}

beforeEach(() => {
  resetConfirmedHostIdForTests();
  Element.prototype.scrollIntoView = vi.fn();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("C04 历史详情读取：请求身份", () => {
  it("正确主机：读取绑定打开详情时冻结的 hostId，不换成当前已确认的另一主机", async () => {
    // 底层已确认主机已变成 B：这条详情仍属于 A 的归档列表，读取必须冻结 A。
    rememberConfirmedHostId(HOST_B);
    const harness = installDeferredFetch();
    renderDetail(HOST_A);

    await waitFor(() => expect(harness.reads).toHaveLength(1));
    const read = harness.reads[0];
    expect(read.url.pathname).toBe(GUARDED_MESSAGES);
    expect(read.url.searchParams.get("agent_type")).toBe("codex");
    expect(read.url.searchParams.get("session_id")).toBe(SESSION_ID);
    expect(read.url.searchParams.get("limit")).toBe("200");
    expect(requestedHost(read.url), "读取必须使用详情打开时冻结的 A，不得改用当前确认的 B").toBe(
      HOST_A
    );

    await resolveRead(read, page(HOST_A, [message(1, "A 的正文")]));
    expect(await screen.findByText("A 的正文")).toBeTruthy();
  });

  it.each([
    ["undefined", undefined],
    ["null", null],
    ["空字符串", ""],
    ["纯空白", "   "],
  ] as const)("hostId 为 %s：客户端不发起读取，也不显示正文", async (_label, hostId) => {
    const fetchMock = vi.fn(
      async () =>
        new Response(JSON.stringify(page(HOST_A, [message(1, "不该上屏的正文")])), {
          status: 200,
          headers: { "content-type": "application/json" },
        })
    );
    vi.stubGlobal("fetch", fetchMock);

    renderDetail(hostId);
    await flushTimer();

    expect(fetchMock, "身份缺失时必须在发请求前 fail closed").not.toHaveBeenCalled();
    expect(screen.queryByText("不该上屏的正文")).toBeNull();
  });

  it("后端 409 host_changed：正文不上屏，也不停在假加载态", async () => {
    const harness = installDeferredFetch();
    renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));

    expect(harness.reads[0].url.pathname).toBe(GUARDED_MESSAGES);
    await resolveRead(
      harness.reads[0],
      { error: "host_changed", reasonCode: "host_changed", expectedHostId: HOST_A },
      409
    );
    await flushTimer();

    expect(screen.queryByText("加载中…")).toBeNull();
  });

  it.each([403, 404, 405] as const)(
    "旧宿主以 %s 拒绝 guarded：不得回退旧版路由读取 B 的同 ID 正文",
    async (status) => {
      const guardedCalls: URL[] = [];
      const legacyCalls: URL[] = [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL) => {
          const url = new URL(String(input), "http://localhost");
          if (url.pathname === GUARDED_MESSAGES) {
            guardedCalls.push(url);
            return new Response(JSON.stringify({ error: "not_found" }), {
              status,
              headers: { "content-type": "application/json" },
            });
          }
          if (url.pathname === LEGACY_MESSAGES) {
            // 回退即真的读到旧宿主 B 的同 ID 正文——安全反例的危险后果。
            legacyCalls.push(url);
            return new Response(
              JSON.stringify(page(HOST_B, [message(1, "旧宿主 B 的同 ID 正文")])),
              { status: 200, headers: { "content-type": "application/json" } }
            );
          }
          return new Response("{}", { status: 404 });
        })
      );

      renderDetail(HOST_A);
      await waitFor(() => expect(guardedCalls).toHaveLength(1));
      await flushTimer();

      expect(guardedCalls[0].searchParams.get("expected_host_id")).toBe(HOST_A);
      expect(legacyCalls, "旧宿主拒绝 guarded 时必须失败关闭，不得回退旧版读取").toEqual([]);
      expect(screen.queryByText("旧宿主 B 的同 ID 正文")).toBeNull();
      expect(screen.queryByText("加载中…"), "失败关闭后不得停在假加载态").toBeNull();
    }
  );
});

describe("C04 历史详情读取：响应身份 fail closed", () => {
  it("响应 hostId 属于另一台主机（同 sessionId）：其正文不得作为 A 的历史显示", async () => {
    const harness = installDeferredFetch();
    renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));

    await resolveRead(harness.reads[0], page(HOST_B, [message(1, "B 主机的同 ID 正文")]));
    await flushTimer();

    expect(
      screen.queryByText("B 主机的同 ID 正文"),
      "A 的历史详情读取来自 B 的同 ID 正文不得显示"
    ).toBeNull();
    expect(screen.queryByText("加载中…"), "失败关闭后不得停在假加载态").toBeNull();
  });

  it.each([
    ["缺字段", undefined],
    ["null", null],
    ["空字符串", ""],
  ] as const)("响应 hostId 为 %s：无身份正文不得上屏", async (_label, hostId) => {
    const harness = installDeferredFetch();
    renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));

    await resolveRead(harness.reads[0], page(hostId, [message(1, "无主机身份的正文")]));
    await flushTimer();

    expect(screen.queryByText("无主机身份的正文")).toBeNull();
    expect(screen.queryByText("加载中…"), "失败关闭后不得停在假加载态").toBeNull();
  });
});

describe("C04 历史详情换主机：旧响应不得混入", () => {
  it("A 正文已显示后切到 B：A 正文立即清空，不被当成 B 的历史", async () => {
    const harness = installDeferredFetch();
    const view = renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));
    await resolveRead(harness.reads[0], page(HOST_A, [message(1, "A 的正文")]));
    expect(await screen.findByText("A 的正文")).toBeTruthy();

    // 同地址换主机：同一 sessionId 的详情仍在页面上，但 hostId 已变为 B。
    rememberConfirmedHostId(HOST_B);
    view.rerender(<ArchiveDetail session={card} hostId={HOST_B} onBack={() => {}} />);

    await waitFor(() => expect(screen.queryByText("A 的正文")).toBeNull());
  });

  it("A 的初始读取在途时切到 B：A 的迟到响应不得落进 B", async () => {
    const harness = installDeferredFetch();
    const view = renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));

    view.rerender(<ArchiveDetail session={card} hostId={HOST_B} onBack={() => {}} />);
    await flushTimer();

    // 旧 A 请求此刻才返回（带 A 的 hostId 和正文）：必须忽略。
    await resolveRead(harness.reads[0], page(HOST_A, [message(1, "A 的迟到正文")]));
    await flushTimer();

    expect(screen.queryByText("A 的迟到正文")).toBeNull();
  });

  it("A 的「加载更早」在途时切到 B：迟到的旧页不得追加或复活", async () => {
    const harness = installDeferredFetch();
    const view = renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));
    await resolveRead(harness.reads[0], page(HOST_A, [message(1, "A 当前正文")], true));
    expect(await screen.findByText("A 当前正文")).toBeTruthy();

    fireEvent.click(screen.getByTestId("load-more"));
    await waitFor(() => expect(harness.reads).toHaveLength(2));
    expect(harness.reads[1].url.pathname).toBe(GUARDED_MESSAGES);
    expect(harness.reads[1].url.searchParams.get("limit")).toBe("400");
    expect(requestedHost(harness.reads[1].url)).toBe(HOST_A);

    view.rerender(<ArchiveDetail session={card} hostId={HOST_B} onBack={() => {}} />);
    await waitFor(() => expect(screen.queryByText("A 当前正文")).toBeNull());

    // A 的旧页迟到：不得追加到 B，也不得复活已清空的 A 正文。
    await resolveRead(
      harness.reads[1],
      page(HOST_A, [message(1, "A 的更早旧页"), message(2, "A 当前正文")], true)
    );
    await flushTimer();
    expect(screen.queryByText("A 的更早旧页")).toBeNull();
    expect(screen.queryByText("A 当前正文")).toBeNull();
  });
});

describe("C04 历史详情读取：正确主机与加载更早正例", () => {
  it("两页读取都绑定同一 hostId：limit 200→400 后更早正文可显示", async () => {
    const harness = installDeferredFetch();
    renderDetail(HOST_A);
    await waitFor(() => expect(harness.reads).toHaveLength(1));

    expect(harness.reads[0].url.pathname).toBe(GUARDED_MESSAGES);
    expect(harness.reads[0].url.searchParams.get("limit")).toBe("200");
    expect(requestedHost(harness.reads[0].url)).toBe(HOST_A);
    await resolveRead(harness.reads[0], page(HOST_A, [message(1, "A 当前正文")], true));
    expect(await screen.findByText("A 当前正文")).toBeTruthy();

    fireEvent.click(screen.getByTestId("load-more"));
    await waitFor(() => expect(harness.reads).toHaveLength(2));
    expect(harness.reads[1].url.pathname).toBe(GUARDED_MESSAGES);
    expect(harness.reads[1].url.searchParams.get("limit")).toBe("400");
    expect(requestedHost(harness.reads[1].url), "加载更早也必须绑定冻结的 A").toBe(HOST_A);

    await resolveRead(
      harness.reads[1],
      page(
        HOST_A,
        [message(1, "A 更早正文"), message(2, "A 当前正文"), message(3, "A 最新正文")],
        true
      )
    );
    expect(await screen.findByText("A 更早正文")).toBeTruthy();
    expect(screen.getByText("A 当前正文")).toBeTruthy();
    expect(screen.getByText("A 最新正文")).toBeTruthy();
  });
});
