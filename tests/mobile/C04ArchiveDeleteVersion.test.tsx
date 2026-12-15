// T01 / C-6 / I6：历史归档「单条移除」必须按用户确认的原记录版本删除。
//
// 背景：归档行可被桌面注册路径原地 UPDATE（同工具同目录换版本）。只按
// session_id + agent_type + project_path 删除会在「确认后、删除前」误删新版本行。
//
// 契约（前后端共用）：
// 1. 单删额外携带 `expected_last_seen`，值 = 用户看到并确认的归档行 `lastSeenAt`
//    原文（不做格式转换、不 trim 内部），与 agent_type / expectedHostId 同一条请求；
// 2. 单删缺版本（缺失 / 空串 / 空白）→ 本地即抛 ApiError(400 version_required)，
//    零 fetch（fail closed）；
// 3. 批量清空（all=1）不发送 expected_last_seen；
// 4. 服务端返回 deleted: 0（确认的版本已不在）时 UI 不得假装删除成功返回列表，
//    留详情页并如实提示。
//
// 独立文件：不改既有 C04 用例，不依赖真实后端。
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, afterAll, describe, expect, it, vi } from "vitest";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import { deleteArchivedSession, type ArchivedSession } from "@/mobile/api";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const HOST = "c04-version-host";
const SESSION_ID = "dead-version-target";
/** 故意用 +00:00 偏移形态：证明前端原样透传，不把版本格式化成 Z/ISO 形态。 */
const SEEN = "2026-12-03T08:30:00+00:00";

const card: ArchivedSession = {
  sessionId: SESSION_ID,
  agentType: "codex",
  projectPath: "/tmp/c04-version",
  projectName: "c04-version",
  title: "同工具同目录换版本目标",
  lastStatus: "idle",
  lastSeenAt: SEEN,
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function archiveDeleteUrls(init?: RequestInit): boolean {
  return init?.method === "DELETE";
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("C04 历史单删：必须带用户确认的原记录版本", () => {
  it("单删请求同时携带 expected_last_seen 原文 + agent_type + expectedHostId", async () => {
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        calls.push(String(input));
        return jsonResponse({ ok: true, deleted: 1 });
      })
    );

    await expect(
      deleteArchivedSession(SESSION_ID, {
        expectedHostId: HOST,
        agentType: "codex",
        projectPath: "/tmp/c04-version",
        lastSeenAt: SEEN,
      })
    ).resolves.toBe(1);

    expect(calls).toHaveLength(1);
    expect(calls[0]).toContain("/m/api/v1/sessions-archived/guarded");
    const url = new URL(calls[0], "http://localhost");
    expect(url.searchParams.get("session_id")).toBe(SESSION_ID);
    expect(url.searchParams.get("expectedHostId")).toBe(HOST);
    expect(url.searchParams.get("agent_type")).toBe("codex");
    // 原文透传（不做时间格式转换）
    expect(url.searchParams.get("expected_last_seen")).toBe(SEEN);
  });

  it("缺版本（缺失 / 空串 / 空白）在本地即拒绝 400 version_required，零 fetch", async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true, deleted: 1 }));
    vi.stubGlobal("fetch", fetchMock);

    for (const identity of [
      { agentType: "codex" },
      { agentType: "codex", lastSeenAt: "" },
      { agentType: "codex", lastSeenAt: "   " },
    ]) {
      await expect(
        deleteArchivedSession(SESSION_ID, { expectedHostId: HOST, ...identity })
      ).rejects.toMatchObject({
        status: 400,
        message: "version_required",
      });
    }
    expect(fetchMock, "缺版本必须在发请求前拒绝").not.toHaveBeenCalled();
  });

  it("批量清空不发送 expected_last_seen（一次确认不绑定具体行版本）", async () => {
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        calls.push(String(input));
        return jsonResponse({ ok: true, deleted: 3 });
      })
    );

    await expect(
      deleteArchivedSession(undefined, { expectedHostId: HOST, agentType: "all", lastSeenAt: SEEN })
    ).resolves.toBe(3);

    expect(calls).toHaveLength(1);
    const url = new URL(calls[0], "http://localhost");
    expect(url.pathname).toBe("/m/api/v1/sessions-archived/guarded");
    expect(url.searchParams.get("all")).toBe("1");
    expect(url.searchParams.get("agent_type")).toBe("all");
    expect(url.searchParams.get("expectedHostId")).toBe(HOST);
    expect(url.searchParams.has("expected_last_seen")).toBe(false);
  });

  it("服务端 deleted: 0（确认的版本已不在）：不假装删除成功，留详情页并如实提示", async () => {
    let deleteUrl: string | null = null;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-messages")) {
          return jsonResponse({
            hostId: HOST,
            messages: [{ seq: 1, role: "user", content: "历史消息", kind: "text", ts: 1 }],
            truncated: false,
          });
        }
        if (url.includes("/sessions-archived") && archiveDeleteUrls(init)) {
          deleteUrl = url;
          return jsonResponse({ ok: true, deleted: 0 });
        }
        return jsonResponse({}, 404);
      })
    );

    const back = vi.fn();
    render(<ArchiveDetail session={card} hostId={HOST} onBack={back} />);
    await screen.findByText("历史消息");

    fireEvent.click(screen.getByTestId("archive-remove"));
    fireEvent.click(screen.getByTestId("archive-remove-confirm"));

    expect(await screen.findByTestId("archive-remove-error")).toBeTruthy();
    expect(screen.getByTestId("archive-remove-error").textContent).toContain("归档记录已不存在");
    // 不得假装成功退回列表；详情仍在
    expect(back).not.toHaveBeenCalled();
    expect(screen.getByText("历史消息")).toBeTruthy();

    // 请求确实带的是用户确认的那行版本
    await waitFor(() => expect(deleteUrl).not.toBeNull());
    expect(
      new URL(String(deleteUrl), "http://localhost").searchParams.get("expected_last_seen")
    ).toBe(SEEN);
  });
});
