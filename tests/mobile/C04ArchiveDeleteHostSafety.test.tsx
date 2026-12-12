// C04 / R05：历史归档「单条移除 / 清空全部」的跨主机安全独立测试。
//
// 契约：
// 1. 破坏性确认请求必须携带建立动作/确认时冻结的稳定 `expectedHostId`；
//    缺失 / 空串 / null 在客户端发请求前即拒绝（409 host_changed）。
// 2. A 页面建立移除确认后，同地址换成 B（hostId 变化）：
//    - 旧确认不得用 B 的 hostId 发出，也不得发出无主机身份的 DELETE；
//    - B 的历史不得被删除。
// 3. 清空全部同理：确认弹窗打开期间换到 B，旧确认仍只能代表 A。
// 4. 正确 host 的正例仍按原语义删除一次。
//
// 独立文件：不改 ArchiveDetail/ArchiveBoard 既有用例，也不依赖真实后端。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { RenderResult } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ArchiveWorkspace } from "@/mobile/ArchiveBoard";
import {
  deleteArchivedSession,
  resetConfirmedHostIdForTests,
  type ArchivedPayload,
} from "@/mobile/api";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const HOST_A = "c04-archive-host-a";
const HOST_B = "c04-archive-host-b";

function archivedPayload(hostId: string): ArchivedPayload {
  return {
    hostId,
    archived: [
      {
        sessionId: "dead-host-history",
        agentType: "codex",
        projectPath: "/tmp/c04-archive",
        projectName: "c04-archive",
        title: "A 主机旧确认目标",
        lastStatus: "idle",
        lastSeenAt: "2026-11-30T00:00:00Z",
      },
    ],
    projects: ["c04-archive"],
  };
}

const defaultMessages = {
  messages: [{ seq: 1, role: "user" as const, content: "历史消息", kind: "text", ts: 1 }],
  truncated: false,
};

interface FetchCall {
  url: string;
  init?: RequestInit;
}

interface Harness {
  calls: FetchCall[];
  /** 受保护路由上被后端成功删除的目标（single=sessionId，clear=null）。 */
  deleted: Array<string | null>;
  /** 旧版原 DELETE 被触达的实参——新客户端必须恒为空（不得回退旧路径）。 */
  legacyDeletes: Array<string | null>;
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

/**
 * 模拟当前已接线的主机门：`/sessions-archived/guarded` 上只有 `currentHostId`
 * 的删除会成功，A 被 409 拒绝；旧版原 `/sessions-archived` DELETE 会忽略主机
 * 身份照常执行（因此新客户端一旦回退就会真的删掉 B，测试用 legacyDeletes 抓）。
 * `listHostId` 是首屏（换机前）列表响应的 hostId——旧页面先拿到 A 的列表，
 * 同地址换到 B 后列表重拉会因身份不符进入加载失败，但旧确认仍留在详情页。
 */
function installHarness(
  currentHostId: string = HOST_B,
  listHostId: string = currentHostId
): Harness {
  const harness: Harness = { calls: [], deleted: [], legacyDeletes: [] };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      harness.calls.push({ url, init });
      const parsed = new URL(url, "http://localhost");
      const method = init?.method ?? "GET";
      if (url.includes("/m/api/v1/host")) {
        return jsonResponse({
          host: {
            hostId: currentHostId,
            name: "当前主机",
            platform: "macos",
            version: "test",
          },
          enabledTools: ["codex"],
          installedTools: ["codex"],
        });
      }
      if (parsed.pathname === "/m/api/v1/sessions-archived/guarded" && method === "DELETE") {
        const expected = parsed.searchParams.get("expectedHostId");
        // I6：生产端点对缺工具身份一律 400 identity_required——假后端同口径，
        // 否则「客户端漏传身份」会在本测试里被静默放行成成功删除。
        const scope = parsed.searchParams.get("agent_type");
        if (expected !== null && expected === currentHostId) {
          if (scope === null || scope.trim() === "") {
            return jsonResponse(
              { error: "identity_required", reasonCode: "identity_required" },
              400
            );
          }
          harness.deleted.push(parsed.searchParams.get("session_id"));
          return jsonResponse({ ok: true, deleted: 1 });
        }
        return jsonResponse(
          {
            error: "host_changed",
            reasonCode: "host_changed",
            expectedHostId: expected ?? "",
          },
          409
        );
      }
      if (parsed.pathname === "/m/api/v1/sessions-archived" && method === "DELETE") {
        // 旧宿主不认 expectedHostId，照单全删——回退即真实删除 B 的历史。
        harness.legacyDeletes.push(
          parsed.searchParams.get("all") === "1" ? null : parsed.searchParams.get("session_id")
        );
        return jsonResponse({ ok: true, deleted: 1 });
      }
      if (parsed.pathname === "/m/api/v1/sessions-archived") {
        return jsonResponse(archivedPayload(listHostId));
      }
      if (url.includes("/session-messages"))
        return jsonResponse({ ...defaultMessages, hostId: listHostId });
      return jsonResponse({}, 404);
    })
  );
  return harness;
}

function deleteCalls(harness: Harness): FetchCall[] {
  return harness.calls.filter(
    (call) => call.url.includes("/sessions-archived") && call.init?.method === "DELETE"
  );
}

function deleteHostId(call: FetchCall): string | null {
  return new URL(call.url, "http://localhost").searchParams.get("expectedHostId");
}

/** I6：删除必须带作用域声明（单删 = 具体工具，批量 = `all` 令牌）。 */
function deleteScope(call: FetchCall): string | null {
  return new URL(call.url, "http://localhost").searchParams.get("agent_type");
}

async function flushAsync() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

function renderWorkspace(hostId: string): RenderResult {
  return render(
    <ArchiveWorkspace tier={1} hostId={hostId} onExit={vi.fn()} onUnpaired={vi.fn()} />
  );
}

beforeEach(() => {
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("C04 历史删除客户端身份门", () => {
  it("缺失 / 空串 / null hostId 在发出 DELETE 前拒绝", async () => {
    const harness = installHarness();
    for (const bad of [undefined, null, "", "   "]) {
      await expect(
        deleteArchivedSession("dead-host-history", {
          expectedHostId: bad as unknown as string,
          agentType: "codex",
        })
      ).rejects.toMatchObject({ status: 409 });
      expect(deleteCalls(harness), `hostId=${String(bad)} 不得发 DELETE`).toHaveLength(0);
    }
    expect(harness.legacyDeletes, "身份缺失时不得回退旧版原 DELETE").toEqual([]);
  });

  it("单删请求携带冻结的 expectedHostId 与用户确认的行版本", async () => {
    const harness = installHarness(HOST_A);
    await expect(
      deleteArchivedSession("dead-host-history", {
        expectedHostId: HOST_A,
        agentType: "codex",
        lastSeenAt: "2026-11-30T00:00:00Z",
      })
    ).resolves.toBe(1);
    const calls = deleteCalls(harness);
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toContain("/m/api/v1/sessions-archived/guarded");
    expect(calls[0].url).toContain("session_id=dead-host-history");
    expect(deleteHostId(calls[0])).toBe(HOST_A);
    expect(harness.legacyDeletes, "不得回退旧版原 DELETE").toEqual([]);
  });

  it("清空请求携带冻结的 expectedHostId", async () => {
    const harness = installHarness(HOST_A);
    await expect(
      deleteArchivedSession(undefined, { expectedHostId: HOST_A, agentType: "all" })
    ).resolves.toBe(1);
    const calls = deleteCalls(harness);
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toContain("/m/api/v1/sessions-archived/guarded");
    expect(calls[0].url).toContain("all=1");
    expect(deleteHostId(calls[0])).toBe(HOST_A);
    expect(harness.legacyDeletes, "不得回退旧版原 DELETE").toEqual([]);
  });
});

describe("C04 历史单删：A 的旧确认不得落到 B", () => {
  it("A 下建立移除确认后切到 B，旧确认只代表 A，B 历史不得被删除", async () => {
    const harness = installHarness(HOST_B, HOST_A);
    const view = renderWorkspace(HOST_A);
    fireEvent.click(await screen.findByTestId("archive-card-dead-host-history"));
    await screen.findByText("历史消息");

    // 动作在 A 下建立（移除 → 确认态）。
    fireEvent.click(screen.getByTestId("archive-remove"));
    const staleConfirm = screen.getByTestId("archive-remove-confirm");

    // 同地址换主机：已配对身份从 A 变为 B，旧确认按钮仍在页面上。
    view.rerender(
      <ArchiveWorkspace tier={1} hostId={HOST_B} onExit={vi.fn()} onUnpaired={vi.fn()} />
    );
    fireEvent.click(staleConfirm);
    await flushAsync();

    const calls = deleteCalls(harness);
    // 旧确认可以发 A（由后端 409 拒绝），绝不能发 B、无身份请求或回退旧路径。
    for (const call of calls) {
      expect(call.url).toContain("/m/api/v1/sessions-archived/guarded");
      expect(deleteHostId(call), `旧确认不得使用 B/缺失身份：${call.url}`).toBe(HOST_A);
      expect(deleteScope(call), `删除必须带身份作用域：${call.url}`).not.toBeNull();
    }
    expect(harness.legacyDeletes, "旧确认不得回退旧版原 DELETE").toEqual([]);
    expect(harness.deleted, "B 的历史不得被删除").toEqual([]);
    // 不得把「已删除」当成功而退回列表：详情仍在。
    expect(screen.getByTestId("archive-detail-content").hidden).toBe(false);
  });

  it("正确 host 的单删正例：删除一次并返回列表", async () => {
    const harness = installHarness(HOST_A);
    renderWorkspace(HOST_A);
    fireEvent.click(await screen.findByTestId("archive-card-dead-host-history"));
    await screen.findByText("历史消息");
    fireEvent.click(screen.getByTestId("archive-remove"));
    fireEvent.click(screen.getByTestId("archive-remove-confirm"));
    await waitFor(() => expect(harness.deleted).toEqual(["dead-host-history"]));
    const calls = deleteCalls(harness);
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toContain("/m/api/v1/sessions-archived/guarded");
    expect(deleteHostId(calls[0])).toBe(HOST_A);
    expect(harness.legacyDeletes, "正例也不得回退旧版原 DELETE").toEqual([]);
    expect(screen.getByTestId("archive-detail-content").hidden).toBe(true);
  });
});

describe("C04 历史清空：A 的旧确认不得清空 B", () => {
  it("清空确认弹窗期间切到 B，旧确认只代表 A，B 历史不得被清空", async () => {
    const harness = installHarness(HOST_B, HOST_A);
    const view = renderWorkspace(HOST_A);
    await screen.findByTestId("archive-card-dead-host-history");

    // 用户点「清空归档」时确认弹窗打开；弹窗期间同地址换到 B。
    vi.spyOn(window, "confirm").mockImplementation(() => {
      view.rerender(
        <ArchiveWorkspace tier={1} hostId={HOST_B} onExit={vi.fn()} onUnpaired={vi.fn()} />
      );
      return true;
    });
    fireEvent.click(screen.getByTestId("archive-clear"));
    await flushAsync();

    const calls = deleteCalls(harness);
    for (const call of calls) {
      expect(call.url).toContain("/m/api/v1/sessions-archived/guarded");
      expect(deleteHostId(call), `旧确认不得使用 B/缺失身份：${call.url}`).toBe(HOST_A);
      expect(deleteScope(call), `删除必须带身份作用域：${call.url}`).not.toBeNull();
    }
    expect(harness.legacyDeletes, "旧确认不得回退旧版原 DELETE").toEqual([]);
    expect(harness.deleted, "B 的历史不得被清空").toEqual([]);
  });

  it("正确 host 的清空正例：清空一次", async () => {
    const harness = installHarness(HOST_A);
    renderWorkspace(HOST_A);
    await screen.findByTestId("archive-card-dead-host-history");
    vi.spyOn(window, "confirm").mockReturnValue(true);
    fireEvent.click(screen.getByTestId("archive-clear"));
    await waitFor(() => expect(harness.deleted).toEqual([null]));
    const calls = deleteCalls(harness);
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toContain("/m/api/v1/sessions-archived/guarded");
    expect(calls[0].url).toContain("all=1");
    expect(deleteHostId(calls[0])).toBe(HOST_A);
    expect(harness.legacyDeletes, "正例也不得回退旧版原 DELETE").toEqual([]);
  });
});
