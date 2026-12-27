import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import type { ArchivedSession } from "@/mobile/api";
import { setRemotePreferencesScope, updateRemotePreferences } from "@/mobile/remote-preferences";

// 文案走 mobile.* 双语键后按 zh 断言（Board.test 同款：显式引入并固定中文）。
// 只 changeLanguage 不够：jsdom 默认 en-US 会在语言重评估时翻回 en——浏览器
// 语言一并钉到 zh（language-toggle 同款）
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const card: ArchivedSession = {
  form: "cli",
  sessionId: "dead-1",
  agentType: "codex",
  projectPath: "/tmp/p1",
  projectName: "proj-1",
  title: "标题",
  lastStatus: "idle",
  lastSeenAt: new Date().toISOString(),
};

const DEFAULT_PAGE = {
  messages: [{ seq: 1, role: "user", content: "旧消息", kind: "text", ts: 1 }],
  truncated: false,
};

/** 已确认的主机身份（历史正文读取必须绑定它；来源 = App 已核对的 hostId）。 */
const HOST_ID = "host-a-stable-id";

function installFetch(routes: Record<string, unknown>) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-open/guarded")) {
        const body = routes["sessionOpen"] as Record<string, string> | undefined;
        const status = routes["sessionOpenStatus"] as number | undefined;
        return new Response(JSON.stringify(body ?? { status: "opening" }), {
          status: status ?? 200,
          headers: { "content-type": "application/json" },
        });
      }
      if (url.includes("/session-messages")) {
        const page =
          (routes["messagesPage"] as Record<string, unknown> | undefined) ?? DEFAULT_PAGE;
        // guarded 读取要求响应回带主机身份且与请求一致：缺省回显请求里的
        // expected_host_id（模拟主机按自身身份作答）；messagesHostId 可覆写为
        // 不匹配值，覆盖 409 host_changed 的丢弃路径。
        const expectedHostId = new URL(url, "http://localhost").searchParams.get(
          "expected_host_id"
        );
        const hostId = (routes["messagesHostId"] as string | undefined) ?? expectedHostId;
        return new Response(JSON.stringify({ ...page, ...(hostId ? { hostId } : {}) }), {
          headers: { "content-type": "application/json" },
        });
      }
      if (url.includes("/sessions-archived")) {
        return new Response(JSON.stringify({ deleted: 1 }), {
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("{}", { status: 404 });
    })
  );
}

describe("ArchiveDetail：归档详情与恢复", () => {
  beforeEach(() => installFetch({}));
  afterEach(() => {
    vi.unstubAllGlobals();
    cleanup();
  });

  it("渲染历史消息内容 + 「在主机恢复原会话」按钮与目标说明存在", async () => {
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    expect(await screen.findByText("旧消息")).toBeTruthy();
    // 正文读取走 guarded 端点，并携带 App 已确认的 hostId
    const messageCall = vi
      .mocked(fetch)
      .mock.calls.find(([url]) => String(url).includes("/session-messages"));
    expect(String(messageCall?.[0])).toContain("/m/api/v1/session-messages/guarded?");
    expect(String(messageCall?.[0])).toContain(`expected_host_id=${HOST_ID}`);
    expect(screen.getByTestId("session-open").textContent).toBe("在主机恢复原会话");
    const target = screen.getByTestId("resume-target");
    expect(target.textContent).toContain("当前配对主机");
    expect(target.textContent).toContain("Codex");
    expect(target.textContent).toContain("/tmp/p1");
    expect(screen.getByTestId("resume-no-first-message").textContent).toContain("不会发送首句");
  });

  it("opening 回执 → 仍显示只读历史与主机正在打开状态（不乐观跳看板）", async () => {
    installFetch({ sessionOpen: { status: "opening" } });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    expect(
      await screen.findByText("主机正在打开原会话。归档历史保持只读；确认会话上板后可从看板打开。")
    ).toBeTruthy();
    expect(screen.getByText("旧消息")).toBeTruthy();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
  });

  it("R05：恢复原会话携带确认时的 expectedHostId", async () => {
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    expect(await screen.findByTestId("resume-status")).toBeTruthy();
    const call = vi
      .mocked(fetch)
      .mock.calls.find(([url]) => String(url).includes("/session-open/guarded"));
    expect(call).toBeTruthy();
    expect(JSON.parse(String((call?.[1] as RequestInit).body))).toMatchObject({
      sessionId: "dead-1",
      agentType: "codex",
      expectedHostId: HOST_ID,
      agentType: "codex",
    });
  });

  it("T3 未信任预检：opening + trustPromptExpected → 状态条提醒去主机终端应答", async () => {
    installFetch({ sessionOpen: { status: "opening", trustPromptExpected: true } });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    const prompt = await screen.findByTestId("resume-trust-prompt");
    expect(prompt.textContent).toContain("请在主机终端应答信任提示");
    expect(screen.getByText("旧消息")).toBeTruthy();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
  });

  it("failed 回执 → 恢复失败文案上屏，入口可重试", async () => {
    installFetch({ sessionOpen: { status: "failed", error: "终端启动失败（模拟）" } });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    expect(await screen.findByText("恢复失败：终端启动失败（模拟）")).toBeTruthy();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(false);
  });

  // ==== F4 项 4A：pending 待确认态（回执=真实窗口观察，不冒充成功）====

  it("同一会话已有其他恢复时，明确拒绝的请求号不得用于后续核对", async () => {
    const submitted: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).includes("/session-open/guarded")) {
          submitted.push(JSON.parse(String(init?.body)).restoreAttemptId);
          return submitted.length === 1
            ? Response.json({ error: "OC_RESTORE_PENDING" }, { status: 409 })
            : Response.json({ status: "opening" });
        }
        return Response.json({ ...DEFAULT_PAGE, hostId: HOST_ID });
      })
    );
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "opencode" }}
        hostId={HOST_ID}
        onBack={() => {}}
      />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() => expect(screen.getByTestId("session-open")).not.toBeDisabled());
    expect(submitted).toHaveLength(1);
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() =>
      expect(screen.getByTestId("resume-status")).toHaveTextContent("主机正在打开")
    );
    expect(new Set(submitted).size).toBe(2);
    expect(
      vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("/session-open/status"))
    ).toBe(false);
  });

  it("OpenCode 旧通道已起窗且无尝试号时留在历史区，不轮询 Windows 状态", async () => {
    installFetch({ sessionOpen: { status: "opening" } });
    const back = vi.fn();
    render(
      <ArchiveDetail session={{ ...card, agentType: "opencode" }} hostId={HOST_ID} onBack={back} />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() =>
      expect(screen.getByTestId("resume-status")).toHaveTextContent("主机正在打开")
    );
    expect(back).not.toHaveBeenCalled();
    expect(
      vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("/session-open/status"))
    ).toBe(false);
    expect(screen.queryByTestId("session-abandon")).toBeNull();
  });
  it("pending 回执 → 按钮态转待确认 + 提示行，不回调 onActivated（不假成功）", async () => {
    const activated = vi.fn();
    installFetch({
      sessionOpen: { status: "pending", code: "OC_RESTORE_PENDING" },
    });
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "opencode" }}
        hostId={HOST_ID}
        onBack={activated}
      />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    // 按钮态随 pending：文案切换为待确认（不再显示「正在打开终端…」这类成功态）
    expect(await screen.findByTestId("session-open")).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId("session-open").textContent).toBe("恢复待确认…"));
    // 提示行（人工核对指引）在场
    expect(screen.getByTestId("session-open-pending-hint").textContent).toContain("不会重复开窗");
    // pending 不是成功：乐观回看板不触发
    expect(activated).not.toHaveBeenCalled();
  });

  it("OpenCode 待确认后仅查询状态，确认精确窗口后留在历史区", async () => {
    const activated = vi.fn();
    const requests: Array<{ url: string; method: string }> = [];
    let attempt = "";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? "GET";
        requests.push({ url, method });
        if (url.includes("/session-open") && method === "POST") {
          attempt = JSON.parse(String(init?.body)).restoreAttemptId;
        }
        const body = url.includes("/session-open/status")
          ? { status: "confirmed", windowIdentity: "window-exact", restoreAttemptId: attempt }
          : url.includes("/session-open")
            ? { status: "pending", code: "OC_RESTORE_PENDING", restoreAttemptId: attempt }
            : DEFAULT_PAGE;
        return new Response(JSON.stringify(body), {
          headers: { "content-type": "application/json" },
        });
      })
    );
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "opencode" }}
        hostId={HOST_ID}
        onBack={activated}
      />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() => expect(screen.getByTestId("resume-status")).toHaveTextContent("主机"));
    const status = requests.find((request) => request.url.includes("/session-open/status"));
    expect(status?.method).toBe("GET");
    const query = new URL(status!.url, "http://localhost").searchParams;
    expect(query.get("sessionId")).toBe(card.sessionId);
    expect(attempt).toMatch(/^[0-9a-f]{32}$/);
    expect(query.get("restoreAttemptId")).toBe(attempt);
    expect(activated).not.toHaveBeenCalled();
    expect(requests.filter((request) => request.method !== "GET")).toHaveLength(1);
  });

  it("状态仍待确认时不交接且不重复打开", async () => {
    const activated = vi.fn();
    let attempt = "";
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-open") && init?.method === "POST") {
        attempt = JSON.parse(String(init.body)).restoreAttemptId;
      }
      const body = url.includes("/session-open/status")
        ? { status: "pending", restoreAttemptId: attempt }
        : url.includes("/session-open")
          ? { status: "pending", code: "OC_RESTORE_PENDING", restoreAttemptId: attempt }
          : DEFAULT_PAGE;
      return new Response(JSON.stringify(body), {
        headers: { "content-type": "application/json" },
      });
    });
    vi.stubGlobal("fetch", fetchMock);
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "opencode" }}
        hostId={HOST_ID}
        onBack={activated}
      />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.some(([url]) => String(url).includes("/session-open/status"))
      ).toBe(true)
    );
    expect(activated).not.toHaveBeenCalled();
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(screen.getByTestId("session-open-pending-hint")).toBeInTheDocument();
  });

  it("确认结果缺少窗口身份时不交接", async () => {
    const activated = vi.fn();
    let attempt = "";
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-open") && init?.method === "POST") {
        attempt = JSON.parse(String(init.body)).restoreAttemptId;
      }
      const body = url.includes("/session-open/status")
        ? { status: "confirmed", restoreAttemptId: attempt }
        : url.includes("/session-open")
          ? { status: "pending", code: "OC_RESTORE_PENDING", restoreAttemptId: attempt }
          : DEFAULT_PAGE;
      return new Response(JSON.stringify(body), {
        headers: { "content-type": "application/json" },
      });
    });
    vi.stubGlobal("fetch", fetchMock);
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "opencode" }}
        hostId={HOST_ID}
        onBack={activated}
      />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.some(([url]) => String(url).includes("/session-open/status"))
      ).toBe(true)
    );
    expect(activated).not.toHaveBeenCalled();
  });

  it("pending 态下放弃入口 → POST 携 abandon:true → abandoned 回执解除 pending", async () => {
    const calls: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-open/status")) return Response.json({ status: "pending" });
        if (url.includes("/session-open")) {
          const body = JSON.parse((init?.body as string) ?? "{}");
          calls.push(body);
          // 第一次请求 → pending；带 abandon 的请求 → abandoned
          return new Response(
            JSON.stringify(
              body.abandon
                ? { status: "abandoned" }
                : { status: "pending", code: "OC_RESTORE_PENDING" }
            ),
            { status: 200, headers: { "content-type": "application/json" } }
          );
        }
        if (url.includes("/session-messages")) {
          return new Response(JSON.stringify(DEFAULT_PAGE), {
            headers: { "content-type": "application/json" },
          });
        }
        return new Response("{}", { status: 404 });
      })
    );
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "opencode" }}
        hostId={HOST_ID}
        onBack={() => {}}
      />
    );
    fireEvent.click(screen.getByTestId("session-open"));
    await screen.findByTestId("session-open-pending-hint");
    // 放弃入口在 pending 态在场
    fireEvent.click(screen.getByTestId("session-abandon"));
    // pending 解除：按钮回到「在桌面端打开」，提示行消失
    await waitFor(() =>
      expect(screen.getByTestId("session-open").textContent).toBe("在主机恢复原会话")
    );
    expect(screen.queryByTestId("session-open-pending-hint")).toBeNull();
    expect(calls[1]?.abandon).toBe(true);
    expect(calls[1]).not.toHaveProperty("restoreAttemptId");
  });

  it.each(["app", "cli"] as const)("Antigravity %s 缺少真实归档版本时不调用会话接口", (form) => {
    for (const hiddenAlive of [true, false]) {
      const view = render(
        <ArchiveDetail
          session={{ ...card, agentType: "antigravity", form, hiddenAlive }}
          hostId={HOST_ID}
          onBack={() => {}}
        />
      );
      expect(screen.queryByText("旧消息")).toBeNull();
      expect(screen.queryByRole("textbox")).toBeNull();
      expect(document.querySelector('input[type="file"]')).toBeNull();
      expect(screen.queryByText(/打开官方实例|打开此对话/)).toBeNull();
      for (const id of ["session-open", "unhide-session", "archive-remove"])
        expect(screen.queryByTestId(id)).toBeNull();
      view.unmount();
    }
    expect(fetch).not.toHaveBeenCalled();
  });

  it.each(["app", "cli"] as const)(
    "Antigravity %s 只读历史按版本拉取，翻页后失效清正文",
    async (form) => {
      const session = {
        ...card,
        agentType: "antigravity",
        form,
        sessionId: "agy:" + form + ":100:a",
        archiveVersion: "v1",
      };
      const meta = {
        sessionId: session.sessionId,
        form,
        archiveVersion: "v1",
        reason: "recorded",
        capabilities: { read: true, send: true, upload: true, queue: true },
        control: { binding: "stale", send: true },
        officialUrl: "https://antigravity.google.com/r/A_b-12",
      };
      const read = vi
        .fn()
        .mockResolvedValueOnce(
          Response.json({
            hostId: HOST_ID,
            antigravity: meta,
            files: [
              {
                path: "/outside/report.txt",
                origin: "tool_read",
                lastSeq: 1,
                hits: 2,
                modified: false,
                lastTs: 1000,
              },
            ],
            truncated: true,
            messages: [
              {
                seq: 1,
                role: "assistant",
                kind: "assistant",
                content: "[记录](https://example.org)",
                ts: 1000,
              },
            ],
          })
        )
        .mockResolvedValueOnce(
          Response.json({
            hostId: HOST_ID,
            antigravity: { ...meta, archiveVersion: "v2" },
            messages: DEFAULT_PAGE.messages,
          })
        );
      vi.stubGlobal("fetch", read);
      render(<ArchiveDetail session={session} hostId={HOST_ID} onBack={() => {}} />);
      await screen.findByText("[记录](https://example.org)");
      const query = new URL(read.mock.calls[0][0], "https://localhost").searchParams;
      expect(Object.fromEntries(query)).toMatchObject({
        agent_type: "antigravity",
        session_id: session.sessionId,
        form,
        history: "1",
        expected_host_id: HOST_ID,
        archive_version: "v1",
        project_path: card.projectPath,
        last_seen_at: card.lastSeenAt,
      });
      expect(screen.queryByRole("link")).toBeNull();
      expect(screen.queryByRole("textbox")).toBeNull();
      expect(document.querySelector('input[type="file"]')).toBeNull();
      expect(screen.queryByText(/打开官方实例|打开此对话/)).toBeNull();
      expect(screen.queryByTestId("file-panel-button")).toBeNull();
      expect(screen.queryByTestId("file-link")).toBeNull();
      expect(read).toHaveBeenCalledTimes(1);
      for (const id of ["session-open", "unhide-session", "archive-remove"])
        expect(screen.queryByTestId(id)).toBeNull();
      fireEvent.click(screen.getByTestId("load-more"));
      await screen.findByText(/身份已失效/);
      expect(read.mock.calls[1][0]).toContain("limit=400");
      expect(read).toHaveBeenCalledTimes(2);
      for (const [input, init] of read.mock.calls) {
        const url = new URL(input, "https://localhost");
        expect(url.pathname).toMatch(/\/session-messages\/guarded$/);
        expect(url.searchParams.get("history")).toBe("1");
        expect(init?.method ?? "GET").toBe("GET");
      }
      expect(screen.queryByText("[记录](https://example.org)")).toBeNull();
      expect(screen.queryByText("旧消息")).toBeNull();
    }
  );

  it.each(["app", null] as const)("归档形态 %s 仅查看，不提供恢复入口", async (form) => {
    installFetch({});
    render(<ArchiveDetail session={{ ...card, form }} hostId={HOST_ID} onBack={() => {}} />);
    expect(await screen.findByText("旧消息")).toBeTruthy();
    expect(screen.queryByTestId("session-open")).toBeNull();
  });

  it("恢复失败哨兵分诊：no_session（404 载荷）→ 归档不存在文案", async () => {
    installFetch({ sessionOpen: { error: "no_session" }, sessionOpenStatus: 404 });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    expect(await screen.findByText("归档记录已不存在，请刷新列表")).toBeTruthy();
  });

  it("恢复失败哨兵分诊：no_resume_command（404 载荷）→ 复用工具不支持文案并禁用入口", async () => {
    installFetch({ sessionOpen: { error: "no_resume_command" }, sessionOpenStatus: 404 });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    expect(
      await screen.findByText("恢复失败：该工具 resume 命令待查证，暂不支持一键打开")
    ).toBeTruthy();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
  });

  it("恢复失败哨兵分诊：no_cwd（404 载荷）→ 原目录不可用原因并禁用入口", async () => {
    installFetch({ sessionOpen: { error: "no_cwd" }, sessionOpenStatus: 404 });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    fireEvent.click(screen.getByTestId("session-open"));
    expect(
      await screen.findByText("恢复失败：该会话没有项目目录信息，无法在电脑上打开")
    ).toBeTruthy();
    expect(screen.getByTestId("resume-blocked-reason").textContent).toContain("没有项目目录");
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
  });

  it("信息行 agentType 用 TOOL_LABEL_KEYS 解析的显示名（不再裸显工具 id）", async () => {
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    await screen.findByText("旧消息");
    expect(screen.getByText(/Codex · \/tmp\/p1 · /)).toBeTruthy();
  });

  it("不支持 resume 的工具 → 按钮禁用 + 原因（门迁移回归锁）", async () => {
    render(
      <ArchiveDetail
        session={{ ...card, agentType: "workbuddy" }}
        hostId={HOST_ID}
        onBack={() => {}}
      />
    );
    // 等消息加载落定，避免测试结束后的 state 更新触发 act 警告。
    await screen.findByText("旧消息");
    const btn = screen.getByTestId("session-open") as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
    expect(screen.getByText("该工具 resume 命令待查证，暂不支持一键打开")).toBeTruthy();
  });

  it("从归档移除 → DELETE 携带已确认 hostId 后返回", async () => {
    const back = vi.fn();
    const hostId = HOST_ID;
    render(<ArchiveDetail session={card} hostId={hostId} onBack={back} />);
    fireEvent.click(screen.getByTestId("archive-remove"));
    fireEvent.click(screen.getByTestId("archive-remove-confirm"));
    await waitFor(() => expect(back).toHaveBeenCalled());
    const call = vi
      .mocked(fetch)
      .mock.calls.find(
        ([url, init]) =>
          String(url).includes("/sessions-archived") &&
          (init as RequestInit | undefined)?.method === "DELETE"
      );
    expect(call).toBeTruthy();
    expect(String(call?.[0])).toContain("/m/api/v1/sessions-archived/guarded");
    expect(String(call?.[0])).toContain(`session_id=${card.sessionId}`);
    expect(String(call?.[0])).toContain(`expectedHostId=${hostId}`);
  });

  it("从归档移除是描边真按钮（样式契约：border + button 元素）", async () => {
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    await screen.findByText("旧消息");
    const btn = screen.getByTestId("archive-remove");
    expect(btn.tagName).toBe("BUTTON");
    expect(btn.className).toContain("border");
  });

  it("进入落底：消息加载后滚动容器落到最底（对齐活会话首拉语义）", async () => {
    let resolveFetch!: (r: Response) => void;
    vi.stubGlobal(
      "fetch",
      vi.fn(
        () =>
          new Promise<Response>((res) => {
            resolveFetch = res;
          })
      )
    );
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    const area = screen.getByTestId("message-area");
    // 几何量先注入再放行响应（活会话测试同款：jsdom 无布局引擎，scrollHeight 恒 0）
    Object.defineProperty(area, "scrollHeight", { value: 5000, configurable: true });
    Object.defineProperty(area, "clientHeight", { value: 1000, configurable: true });
    await act(async () => {
      resolveFetch(
        new Response(
          JSON.stringify({
            messages: [
              { seq: 1, role: "user", content: "开头消息", kind: "text", ts: 1 },
              { seq: 2, role: "assistant", content: "结尾回复", kind: "assistant", ts: 2 },
            ],
            truncated: false,
            hostId: HOST_ID,
          }),
          { headers: { "content-type": "application/json" } }
        )
      );
    });
    await waitFor(() => expect(area.scrollTop).toBe(5000));
  });

  it("双浮动钮：距顶/距底超阈值各自浮现，点击落顶/落底", async () => {
    installFetch({
      messagesPage: {
        messages: Array.from({ length: 10 }, (_, i) => ({
          seq: i + 1,
          role: "user",
          content: `第 ${i + 1} 条`,
          kind: "text",
          ts: i + 1,
        })),
        truncated: false,
      },
    });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    await screen.findByText("第 1 条");
    const area = screen.getByTestId("message-area");
    Object.defineProperty(area, "scrollHeight", { value: 8000, configurable: true });
    Object.defineProperty(area, "clientHeight", { value: 2000, configurable: true });
    area.scrollTop = 3000; // 距顶 3000、距底 3000，双钮都该显
    fireEvent.scroll(area);
    expect(screen.getByTestId("jump-to-top")).toBeTruthy();
    expect(screen.getByTestId("jump-to-bottom")).toBeTruthy();
    fireEvent.click(screen.getByTestId("jump-to-top"));
    expect(area.scrollTop).toBe(0);
    fireEvent.scroll(area);
    expect(screen.queryByTestId("jump-to-top")).toBeNull();
    area.scrollTop = 3000;
    fireEvent.scroll(area);
    fireEvent.click(screen.getByTestId("jump-to-bottom"));
    expect(area.scrollTop).toBe(8000);
    fireEvent.scroll(area);
    expect(screen.queryByTestId("jump-to-bottom")).toBeNull();
  });

  it("归档按逐工具折叠：两个完整回合与无法归属的助手正文都直显，过程消息只折自己", async () => {
    installFetch({
      messagesPage: {
        messages: [
          { seq: 1, role: "user", content: "第一问", kind: "user", ts: 1 },
          {
            seq: 2,
            role: "assistant",
            content: "thinking 过程内容",
            kind: "thinking",
            ts: 2,
            collapsed: true,
          },
          {
            seq: 3,
            role: "assistant",
            content: "第一回合最终答复",
            kind: "assistant",
            ts: 3,
            collapsed: false,
          },
          { seq: 4, role: "user", content: "第二问", kind: "user", ts: 4 },
          {
            seq: 5,
            role: "assistant",
            content: "tool-result 过程内容",
            kind: "tool-result",
            ts: 5,
            collapsed: true,
          },
          {
            seq: 6,
            role: "assistant",
            content: "第二回合最终答复",
            kind: "assistant",
            ts: 6,
            collapsed: false,
          },
          // 无法归类的助手正文（无回合/身份证据）：归档仍须可读，不得被当成
          // 「更早的回复」折叠。
          {
            seq: 7,
            role: "assistant",
            content: "无法归属的助手正文",
            kind: "assistant",
            ts: 7,
            collapsed: false,
          },
        ],
        truncated: false,
      },
    });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    expect(await screen.findByText("第一问")).toBeTruthy();
    // 所有助手正文直显（含早一回合的最终答复与无法归属的正文）。
    expect(screen.getByText("第一回合最终答复")).toBeTruthy();
    expect(screen.getByText("第二回合最终答复")).toBeTruthy();
    expect(screen.getByText("无法归属的助手正文")).toBeTruthy();
    // 只有明确过程消息折叠；单条可单独展开，展开/收起全部也只作用于过程消息。
    expect(screen.queryByText("thinking 过程内容")).toBeNull();
    expect(screen.queryByText("tool-result 过程内容")).toBeNull();
    expect(screen.getByTestId("msg-2-toggle").textContent).toContain("思考过程");
    expect(screen.getByTestId("msg-5-toggle").textContent).toContain("工具结果");
    fireEvent.click(screen.getByTestId("msg-2-toggle"));
    expect(screen.getByText("thinking 过程内容")).toBeTruthy();
    expect(screen.getByTestId("msg-2-toggle").className).toContain("fold-row-minimal");
    const toggle = () => screen.getByTestId("archive-process-toggle");
    expect(screen.queryByTestId("expand-all")).toBeNull();
    expect(screen.queryByTestId("collapse-all")).toBeNull();
    // W4：混合态的下一动作是全部收起，不是全部展开。
    expect(toggle().getAttribute("aria-label")).toBe("收起");
    expect(toggle().querySelector("svg")?.classList.contains("lucide-fold-vertical")).toBe(true);
    fireEvent.click(toggle());
    expect(screen.queryByText("thinking 过程内容")).toBeNull();
    expect(screen.queryByText("tool-result 过程内容")).toBeNull();
    expect(toggle().getAttribute("aria-label")).toBe("展开全部");
    expect(toggle().querySelector("svg")?.classList.contains("lucide-unfold-vertical")).toBe(true);
    fireEvent.click(toggle());
    expect(screen.getByText("thinking 过程内容")).toBeTruthy();
    expect(screen.getByText("tool-result 过程内容")).toBeTruthy();
    fireEvent.click(toggle());
    expect(screen.queryByText("thinking 过程内容")).toBeNull();
    expect(screen.queryByText("tool-result 过程内容")).toBeNull();
    // 助手正文从不在折叠集合里（没有「更早的回复」头）。
    expect(screen.queryByTestId("msg-3-toggle")).toBeNull();
    expect(screen.queryByTestId("msg-6-toggle")).toBeNull();
    expect(screen.queryByTestId("msg-7-toggle")).toBeNull();
    expect(screen.getByText("第一回合最终答复")).toBeTruthy();
  });

  it("归档工具参数复制保留原始空白和换行，而非复制格式化展示或消息正文", async () => {
    const toolArgs = ' \n{ "command" : "ls",\n\t"path": "/tmp" }  \n';
    const writeText = vi.fn().mockResolvedValue(undefined);
    const originalClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    try {
      installFetch({
        messagesPage: {
          messages: [
            {
              seq: 3,
              role: "assistant",
              content: "独立的工具调用正文",
              kind: "tool-call",
              toolName: "Bash",
              toolArgs,
              collapsed: true,
              ts: 3,
            },
          ],
          truncated: false,
        },
      });
      render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
      fireEvent.click(await screen.findByTestId("msg-3-toggle"));
      // 与活会话同源的工具卡：工具名（折叠头与卡头各一处）+ 两空格缩进参数。
      expect(screen.getAllByText("调用 Bash").length).toBeGreaterThanOrEqual(1);
      const args = screen.getByTestId("tool-args-3");
      expect(args.getAttribute("data-format")).toBe("json");
      expect(args.querySelector("pre")?.textContent).toBe(
        JSON.stringify(JSON.parse(toolArgs), null, 2)
      );
      fireEvent.click(args.querySelector("button")!);
      await waitFor(() => expect(writeText).toHaveBeenCalledExactlyOnceWith(toolArgs));
    } finally {
      if (originalClipboard) Object.defineProperty(navigator, "clipboard", originalClipboard);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("truncated → 窗口顶显示截断提示行", async () => {
    installFetch({ messagesPage: { ...DEFAULT_PAGE, truncated: true } });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    expect((await screen.findByTestId("archive-truncated")).textContent).toContain("200");
  });

  it("只读归档正文按共享 Markdown 呈现，但不渲染可点文档/文件入口", async () => {
    installFetch({
      messagesPage: {
        messages: [
          {
            seq: 1,
            role: "assistant",
            content: "## 结论\n\n- 第一条\n- 参见 [设计文档](rel/design.md#L12)",
            kind: "assistant",
            ts: 1,
          },
          {
            seq: 2,
            role: "assistant",
            content: "/tmp/p1/plans/plan.md",
            kind: "plan-file",
            ts: 2,
          },
        ],
        truncated: false,
      },
    });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);

    // 共享阅读：标题/列表被 Markdown 解析（不再输出原始语法）。
    expect(await screen.findByRole("heading", { name: "结论" })).toBeTruthy();
    expect(screen.getByText("第一条")).toBeTruthy();
    // 归档页没有会话上下文/授权预览端点：链接文本与完整地址可见，但不冒充可点按钮；
    // 路径/片段原样保留，供 T09 授权宿主预览接线时复用同一地址表示。
    expect(screen.getByText("设计文档")).toBeTruthy();
    const readonlyLink = screen.getByTestId("doc-link-readonly");
    expect(readonlyLink.getAttribute("data-file-path")).toBe("/tmp/p1/rel/design.md");
    expect(readonlyLink.getAttribute("data-file-fragment")).toBe("L12");
    expect(screen.queryByTestId("doc-link")).toBeNull();
    expect(screen.queryByTestId("file-link")).toBeNull();
    // 计划文件卡仍显示文件名，但不渲染「查看计划」死按钮。
    expect(screen.getByTestId("plan-file-name-2")).toBeTruthy();
    expect(screen.queryByTestId("plan-file-open-2")).toBeNull();
    const urls = vi.mocked(fetch).mock.calls.map(([input]) => String(input));
    expect(urls.some((url) => url.includes("/file?"))).toBe(false);
    expect(urls.some((url) => url.includes("/session-open/guarded"))).toBe(false);
  });

  it("归档助手整条复制保留原始 Markdown，代码块仍逐字独立复制", async () => {
    const code = "const a = 1;\nconsole.log(a);";
    const raw = `\`\`\`js\n${code}\n\`\`\``;
    const writeText = vi.fn().mockResolvedValue(undefined);
    const originalClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    try {
      installFetch({
        messagesPage: {
          messages: [
            {
              seq: 1,
              role: "assistant",
              content: raw,
              kind: "assistant",
              ts: 1,
            },
          ],
          truncated: false,
        },
      });
      render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
      const wholeCopy = await screen.findByTestId("assistant-message-copy-1");
      expect(within(wholeCopy).getAllByTestId("copy-button")).toHaveLength(1);
      fireEvent.click(within(wholeCopy).getByTestId("copy-button"));
      await waitFor(() => expect(writeText).toHaveBeenCalledExactlyOnceWith(raw));
      const block = await screen.findByTestId("copy-block");
      expect(block.getAttribute("data-kind")).toBe("code");
      fireEvent.click(within(block).getByTestId("copy-button"));
      // 共享复制块按代码块原文复制（Markdown fenced code 的尾换行随块保留）。
      await waitFor(() => expect(writeText).toHaveBeenLastCalledWith(`${code}\n`));
      expect(writeText).toHaveBeenCalledTimes(2);
    } finally {
      if (originalClipboard) Object.defineProperty(navigator, "clipboard", originalClipboard);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("归档正文随远程阅读字号缩放，长表进入局部滚动容器", async () => {
    installFetch({
      messagesPage: {
        messages: [
          {
            seq: 1,
            role: "assistant",
            content: "| 列一 | 列二 |\n| --- | --- |\n| 内容甲 | 内容乙 |\n\n正文段落",
            kind: "assistant",
            ts: 1,
          },
        ],
        truncated: false,
      },
    });
    setRemotePreferencesScope("https://archive-font.example");
    try {
      updateRemotePreferences({ textSize: "large" });
      render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
      expect(await screen.findByText("正文段落")).toBeTruthy();
      // 与活会话同一阅读作用域：字号档位经 data-font-scale 生效（large = 1.25）。
      expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1.25");
      // 长表在自己的容器里横向滚动，不把页面撑宽。
      const tableRegion = screen.getByTestId("markdown-table-scroll");
      expect(tableRegion.className).toContain("overflow-x-auto");
      expect(tableRegion.getAttribute("role")).toBe("region");
    } finally {
      setRemotePreferencesScope(null);
      localStorage.clear();
    }
  });

  it("缺已确认 hostId：不发起消息读取，也不展示旧消息", async () => {
    const fetchMock = vi.fn(async () => new Response("{}", { status: 404 }));
    vi.stubGlobal("fetch", fetchMock);
    render(<ArchiveDetail session={card} hostId={null} onBack={() => {}} />);
    await new Promise((r) => setTimeout(r, 0));

    // 未确认身份时正文读取整体跳过（不落 plain 也不落 guarded）
    expect(fetchMock).not.toHaveBeenCalled();
    expect(screen.queryByText("旧消息")).toBeNull();
    expect(screen.getByTestId("message-area").textContent).toContain("加载中");
  });

  it("消息响应 hostId 与已确认身份不符：guarded 读取结果按 host_changed 丢弃，不展示正文", async () => {
    installFetch({ messagesHostId: "host-b-other" });
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);

    expect(await screen.findByText("内容暂不可读（会话文件可能已被工具清理）")).toBeTruthy();
    expect(screen.queryByText("旧消息")).toBeNull();
    const messageCall = vi
      .mocked(fetch)
      .mock.calls.find(([url]) => String(url).includes("/session-messages"));
    expect(String(messageCall?.[0])).toContain("/m/api/v1/session-messages/guarded?");
    expect(String(messageCall?.[0])).toContain(`expected_host_id=${HOST_ID}`);
  });
});

describe("ArchiveDetail 软归档与加载更早（体验批二）", () => {
  beforeEach(() => installFetch({}));
  afterEach(() => {
    vi.unstubAllGlobals();
    cleanup();
  });

  it("hiddenAlive 会话：带已确认 hostId 移回看板，请求体绑定同一身份，成功后刷新并回历史页", async () => {
    const back = vi.fn();
    const archiveChanged = vi.fn();
    const unhideCalls: Array<{ url: string; init?: RequestInit }> = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-unhide")) {
          unhideCalls.push({ url, init });
          return new Response(JSON.stringify({ ok: true, removed: 1 }), {
            status: 200,
            headers: { "content-type": "application/json" },
          });
        }
        if (url.includes("/session-messages")) {
          const expectedHostId = new URL(url, "http://localhost").searchParams.get(
            "expected_host_id"
          );
          return new Response(JSON.stringify({ ...DEFAULT_PAGE, hostId: expectedHostId }), {
            headers: { "content-type": "application/json" },
          });
        }
        return new Response("{}", { status: 404 });
      })
    );
    render(
      <ArchiveDetail
        session={{ ...card, hiddenAlive: true }}
        hostId={HOST_ID}
        onArchiveChanged={archiveChanged}
        onBack={back}
      />
    );
    expect(await screen.findByTestId("hidden-alive-badge")).toBeTruthy();
    expect(screen.queryByTestId("session-open")).toBeNull();
    expect(screen.queryByTestId("archive-remove")).toBeNull();
    fireEvent.click(screen.getByTestId("unhide-session"));
    await waitFor(() => expect(unhideCalls).toHaveLength(1));
    expect(unhideCalls[0].url).toContain("/m/api/v1/session-unhide");
    expect(unhideCalls[0].init?.method).toBe("POST");
    // 请求体与已确认 hostId 完全一致（与 session-open 的 expectedHostId 同契约）
    expect(JSON.parse(String(unhideCalls[0].init?.body))).toEqual({
      sessionId: "dead-1",
      agentType: "codex",
      expectedHostId: HOST_ID,
    });
    // 成功后：先通知外层刷新列表，再返回历史页
    await waitFor(() => expect(archiveChanged).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(back).toHaveBeenCalledTimes(1));
  });

  it("hiddenAlive 会话缺 hostId：零 POST、不返回，保留详情并显示失败提示", async () => {
    const back = vi.fn();
    const archiveChanged = vi.fn();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-messages")) {
        return new Response(JSON.stringify(DEFAULT_PAGE), {
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);
    render(
      <ArchiveDetail
        session={{ ...card, hiddenAlive: true }}
        hostId={null}
        onArchiveChanged={archiveChanged}
        onBack={back}
      />
    );
    expect(await screen.findByTestId("hidden-alive-badge")).toBeTruthy();
    fireEvent.click(screen.getByTestId("unhide-session"));
    expect(await screen.findByText("操作失败，请重试")).toBeTruthy();
    // 未确认 hostId 时客户端在发请求前即拒绝：任何开往 unhide 的请求（含 POST）都为 0
    expect(fetchMock.mock.calls.some(([input]) => String(input).includes("/session-unhide"))).toBe(
      false
    );
    expect(
      fetchMock.mock.calls.some(
        ([input, init]) =>
          String(input).includes("/session-unhide") &&
          (init as RequestInit | undefined)?.method === "POST"
      )
    ).toBe(false);
    expect(archiveChanged).not.toHaveBeenCalled();
    expect(back).not.toHaveBeenCalled();
  });

  it("加载更早消息：真实尾窗截取与重新编号后，锚仍回到同一条内容", async () => {
    // 真实主机形态：/session-messages 取**文件尾窗**并在本页重排 seq（content.rs
    // finalize）。固定 1000 条历史，limit=200 时返回 m801..m1000（seq 1..200），
    // limit=400 时返回 m601..m1000（seq 1..400）——旧实现按「原 seq=1」找锚点，
    // 翻页后会落到 m601（另一条消息）；这里断言锚点仍是 m801 本体。
    const history: Array<{ role: string; content: string; kind: string; ts: number }> = Array.from(
      { length: 1000 },
      (_, i) => ({
        role: "user",
        content: `m${i + 1}`,
        kind: "text",
        ts: i + 1,
      })
    );
    // 一条过程消息用于验证「展开覆盖表」也按稳定身份跨分页保持。
    history[899] = { role: "assistant", content: "过程900", kind: "thinking", ts: 900 };
    const scrollIntoView = vi.fn();
    Element.prototype.scrollIntoView = scrollIntoView;
    const requested: number[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-messages")) {
          const params = new URL(url, "http://localhost").searchParams;
          const limit = Number(params.get("limit") ?? "0");
          requested.push(limit);
          const tail = history.slice(Math.max(0, history.length - limit));
          return new Response(
            JSON.stringify({
              messages: tail.map((m, index) => ({ ...m, seq: index + 1 })),
              truncated: false,
              hostId: params.get("expected_host_id"),
            }),
            { headers: { "content-type": "application/json" } }
          );
        }
        return new Response("{}", { status: 404 });
      })
    );
    render(<ArchiveDetail session={card} hostId={HOST_ID} onBack={() => {}} />);
    expect(await screen.findByText("m1000")).toBeTruthy();
    expect(screen.getByText("m801")).toBeTruthy();
    // 首屏第一条（m801）的稳定身份；分页后它应仍是同一条。
    const anchorKey = screen.getByText("m801").closest("li")?.getAttribute("data-msg-key");
    expect(anchorKey).toBeTruthy();
    // m900 在本页 seq=100：先手动展开它的过程折叠。
    expect(screen.getByTestId("msg-100-toggle").getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(screen.getByTestId("msg-100-toggle"));
    expect(screen.getByText("过程900")).toBeTruthy();
    expect(screen.getByTestId("load-more")).toBeTruthy();
    fireEvent.click(screen.getByTestId("load-more"));
    expect(await screen.findByText("m601")).toBeTruthy();
    expect(requested).toEqual([200, 400]);
    // 同一内容换页后 seq 变了（m801 现在是本页第 201 条），身份键不变。
    expect(screen.getByText("m801").closest("li")?.getAttribute("data-msg-key")).toBe(anchorKey);
    expect(screen.getByText("m801").closest("li")?.getAttribute("data-testid")).toBe("msg-201");
    // m900 换页后 seq=300：展开覆盖表按稳定键保持，不因重新编号缩回或串到别人。
    expect(screen.getByTestId("msg-300-toggle").getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("过程900")).toBeTruthy();
    // 锚定在被动 effect 里调度（useEffect [messages]），findByText 的微任务可先于
    // effect flush 解析——条件等待（CI 慢机曾红：run 36207251281）。
    await waitFor(() => expect(scrollIntoView).toHaveBeenCalled());
    const target = scrollIntoView.mock.instances[0] as unknown as HTMLElement;
    expect(target.getAttribute("data-msg-key")).toBe(anchorKey);
    expect(target.textContent).toContain("m801");
  });
});
