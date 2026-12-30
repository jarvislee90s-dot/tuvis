// C13 / T09 预览恢复所有权与缓存隔离（评审 Major 1 + Major 3）。
//
// 事实口径（与生产实现 `FilePreview.tsx` / `api.rs::read_file` 对齐）：
// 1. 身份失败三分：客户端缺 host（400 missing_expected_host_id）可重新确认补上；
//    服务器自身不可验证（503 host_unverified）不得永久失效；已证 A→B（409）才失效；
// 2. 复核回执只归「发起时的那次打开动作 + 配对代际」：换文件/换代后迟到的回执不得
//    推进或失效新预览；
// 3. 地址/滚动缓存按「代际 + 主机 + 工具 + 会话 + 文件」隔离：换主机后同一 SID、
//    同一路径不得复用上一台主机的阅读位置与消息地址；同代际重挂仍能恢复；
// 4. 从文件树新开同一文件不得继承旧消息地址；只有「恢复原预览」才继承。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import FilePreview, { resetPreviewScrollAnchorsForTests } from "@/mobile/FilePreview";
import {
  rememberConfirmedHostId,
  currentHostPlatform,
  resetConfirmedHostIdForTests,
  type HostPayload,
} from "@/mobile/api";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import type { Session } from "@/types/session";

const HOST_A = "c13-owner-host-a";
const HOST_B = "c13-owner-host-b";

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  resetConfirmedHostIdForTests();
  resetPreviewScrollAnchorsForTests();
  resetPairingEpochForTests();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedHostIdForTests();
  resetPreviewScrollAnchorsForTests();
  resetPairingEpochForTests();
});

function makeSession(over: Partial<Session> = {}): Session {
  return {
    id: "sess-1",
    agentType: "codex",
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: null,
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-12-04T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...over,
  };
}

function hostPayload(hostId: string): HostPayload {
  return {
    host: { hostId, name: "host", platform: "macos", version: "1.0.0", bootId: "boot-1" },
    enabledTools: [],
    installedTools: [],
  };
}

function textFile(content = "hello") {
  return new Response(JSON.stringify({ content, mime: "text/plain" }), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

function jsonError(status: number, error: string, reasonCode?: string) {
  return new Response(
    JSON.stringify(reasonCode === undefined ? { error } : { error, reasonCode }),
    {
      status,
      headers: { "content-type": "application/json" },
    }
  );
}

interface RouteTable {
  host?: () => Response | Promise<Response>;
  file?: (url: URL) => Response | Promise<Response>;
}

function installFetch(routes: RouteTable) {
  const fileUrls: URL[] = [];
  const hostCalls: number[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/host")) {
        hostCalls.push(1);
        if (!routes.host) throw new Error(`unexpected /host fetch: ${url}`);
        return routes.host();
      }
      if (url.pathname.endsWith("/file")) {
        fileUrls.push(url);
        if (!routes.file) throw new Error(`unexpected /file fetch: ${url}`);
        return routes.file(url);
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  return { fileUrls, hostCalls };
}

describe("C13 缺证分诊与恢复所有权", () => {
  it("本地缺 host → 重新确认取得身份后只重读一次原目标，不误判换机", async () => {
    const onLocate = vi.fn();
    // 本地尚未确认任何主机：首个 /file 必须如实带空身份并被 400 拒绝
    const { fileUrls, hostCalls } = installFetch({
      host: () => new Response(JSON.stringify(hostPayload(HOST_A)), { status: 200 }),
      file: (url) =>
        url.searchParams.get("expected_host_id") === HOST_A
          ? textFile()
          : jsonError(400, "bad_request", "missing_expected_host_id"),
    });
    render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/a.txt"
        mode="fullscreen"
        onLocate={onLocate}
      />
    );
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("missing_host");
    expect(fileUrls).toHaveLength(1);
    expect(fileUrls[0].searchParams.get("expected_host_id")).toBe("");

    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    expect((await screen.findByTestId("preview-code")).textContent).toContain("hello");

    // 一次 /host + 恰好一次原目标重读；session/tool/path 原样不变
    expect(hostCalls).toHaveLength(1);
    expect(fileUrls).toHaveLength(2);
    expect(fileUrls[1].searchParams.get("expected_host_id")).toBe(HOST_A);
    expect(fileUrls[1].searchParams.get("session_id")).toBe("sess-1");
    expect(fileUrls[1].searchParams.get("agent_type")).toBe("codex");
    expect(fileUrls[1].searchParams.get("path")).toBe("/tmp/proj/a.txt");
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(onLocate.mock.calls[0][0].hostId).toBe(HOST_A);
    // 缺证不是换机：不得进入永久失效
    expect(screen.queryByText(i18n.t("mobile.preview.hostInvalidated"))).toBeNull();
  });

  it("服务器自证不可用（503 host_unverified）→ 不永久失效，普通重试可恢复", async () => {
    rememberConfirmedHostId(HOST_A);
    let fileCalls = 0;
    installFetch({
      host: () => new Response(JSON.stringify(hostPayload("")), { status: 200 }),
      file: () => {
        fileCalls += 1;
        return fileCalls === 1 ? jsonError(503, "host_unverified", "host_unverified") : textFile();
      },
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("host_unverified");
    expect(screen.getByTestId("preview-retry")).toBeTruthy();
    expect(screen.getByTestId("preview-reconfirm-host")).toBeTruthy();

    // /host 仍给不出身份：保持原失败态，绝不显示「主机已变更、预览已失效」
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    await waitFor(() => expect(screen.getByTestId("preview-reconfirm-host")).not.toBeDisabled());
    expect(fileCalls).toBe(1);
    expect(screen.queryByText(i18n.t("mobile.preview.hostInvalidated"))).toBeNull();

    // 服务器身份恢复后，同一目标普通重试即成功（无需刷新整页）
    fireEvent.click(screen.getByTestId("preview-retry"));
    expect((await screen.findByTestId("preview-code")).textContent).toContain("hello");
  });

  it("复核在途换文件：迟到回执不推进新文件、也不失效新文件", async () => {
    rememberConfirmedHostId(HOST_A);
    let resolveHost!: (response: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    const { fileUrls } = installFetch({
      host: () => pendingHost,
      file: (url) =>
        url.searchParams.get("path") === "/tmp/proj/a.txt"
          ? jsonError(409, "host_changed", "host_changed")
          : textFile("B"),
    });
    const { rerender } = render(
      <FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />
    );
    await screen.findByTestId("preview-error");
    expect(currentHostPlatform(HOST_A)).toBeNull();
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    // 复核还在路上时用户换了文件（新的打开动作）
    rerender(<FilePreview session={makeSession()} filePath="/tmp/proj/b.txt" mode="fullscreen" />);
    expect((await screen.findByTestId("preview-code")).textContent).toContain("B");
    const callsBeforeLateReceipt = fileUrls.length;

    await act(async () => {
      resolveHost(new Response(JSON.stringify(hostPayload(HOST_A)), { status: 200 }));
      await pendingHost;
    });
    // 迟到回执没有触发对 B 的额外读取，也没有把 B 标成失效
    expect(fileUrls).toHaveLength(callsBeforeLateReceipt);
    expect(currentHostPlatform(HOST_A)).toBeNull();
    expect(screen.getByTestId("preview-code").textContent).toContain("B");
    expect(screen.queryByText(i18n.t("mobile.preview.hostInvalidated"))).toBeNull();
  });

  it("切换打开动作时释放旧复核忙态，并隐藏换机态定位按钮", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({
      host: () => new Promise<Response>(() => {}),
      file: () => jsonError(409, "host_changed", "host_changed"),
    });
    const { rerender } = render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/a.txt"
        mode="fullscreen"
        onLocate={vi.fn()}
      />
    );
    await screen.findByTestId("preview-error");
    expect(screen.queryByTestId("preview-locate")).toBeNull();
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    expect(screen.getByTestId("preview-reconfirm-host")).toBeDisabled();
    rerender(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/b.txt"
        mode="fullscreen"
        onLocate={vi.fn()}
      />
    );
    await waitFor(() => expect(screen.getByTestId("preview-reconfirm-host")).not.toBeDisabled());
  });

  it("复核在途换代：旧回执作废，新代际按自己的主机读取", async () => {
    rememberConfirmedHostId(HOST_A);
    let resolveHost!: (response: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let fileCalls = 0;
    const { fileUrls } = installFetch({
      host: () => pendingHost,
      file: () => {
        fileCalls += 1;
        return fileCalls === 1
          ? jsonError(409, "host_changed", "host_changed")
          : textFile("after-epoch");
      },
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    await screen.findByTestId("preview-error");
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));

    // 复核在途时主机身份换代（A→B 的真实路径：代际递增 + 新确认值）
    act(() => {
      rememberConfirmedHostId(HOST_B);
      advancePairingEpoch();
    });
    await waitFor(() => expect(fileUrls).toHaveLength(2));
    expect(fileUrls[1].searchParams.get("expected_host_id")).toBe(HOST_B);
    expect((await screen.findByTestId("preview-code")).textContent).toContain("after-epoch");

    await act(async () => {
      resolveHost(new Response(JSON.stringify(hostPayload(HOST_A)), { status: 200 }));
      await pendingHost;
    });
    // 旧代际回执不得推进第三次读取，也不得把新代际标记为失效
    expect(fileUrls).toHaveLength(2);
    expect(screen.queryByText(i18n.t("mobile.preview.hostInvalidated"))).toBeNull();
  });
});

describe("C13 地址/滚动缓存隔离与打开来源", () => {
  it("同帧重挂恢复滚动与消息地址；换主机代际后同 SID/路径不复用", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({ file: () => textFile() });
    const messageAddress = {
      sessionId: "sess-1",
      agentType: "codex",
      hostId: HOST_A,
      path: "/tmp/proj/read.txt",
      fragment: "sec-2",
      messageId: "m-42",
    };
    const first = render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/read.txt"
        mode="fullscreen"
        address={messageAddress}
      />
    );
    await screen.findByTestId("preview-code");
    const content = screen.getByTestId("preview-content");
    content.scrollTop = 480;
    fireEvent.scroll(content);
    first.unmount();

    // 同代际重挂（restore）：滚动位置与点击时的消息地址都恢复
    const onLocate = vi.fn();
    const second = render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/read.txt"
        mode="fullscreen"
        onLocate={onLocate}
      />
    );
    await screen.findByTestId("preview-code");
    await waitFor(() => expect(screen.getByTestId("preview-content").scrollTop).toBe(480));
    expect(screen.getByTestId("file-preview").getAttribute("data-artifact-message-id")).toBe(
      "m-42"
    );
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(onLocate.mock.calls[0][0]).toMatchObject({
      path: "/tmp/proj/read.txt",
      fragment: "sec-2",
      messageId: "m-42",
      hostId: HOST_A,
    });
    second.unmount();

    // 已证换主机（代际递增）：同 SID、同工具、同路径也不得复用 A 的滚动与地址
    act(() => {
      rememberConfirmedHostId(HOST_B);
      advancePairingEpoch();
    });
    const onLocateB = vi.fn();
    render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/read.txt"
        mode="fullscreen"
        onLocate={onLocateB}
      />
    );
    await screen.findByTestId("preview-code");
    expect(screen.getByTestId("preview-content").scrollTop).toBe(0);
    expect(screen.getByTestId("file-preview").getAttribute("data-artifact-message-id")).toBeNull();
    fireEvent.click(screen.getByTestId("preview-locate"));
    const located = onLocateB.mock.calls[0][0];
    expect(located.messageId).toBeUndefined();
    expect(located.fragment).toBeUndefined();
    expect(located.hostId).toBe(HOST_B);
  });

  it("从文件树新开同一文件不继承旧消息地址；恢复原预览才继承", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({ file: () => textFile() });
    const address = {
      sessionId: "sess-1",
      agentType: "codex",
      hostId: HOST_A,
      path: "/tmp/proj/shared.txt",
      messageId: "m-7",
    };
    const first = render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/shared.txt"
        mode="fullscreen"
        address={address}
      />
    );
    await screen.findByTestId("preview-code");
    first.unmount();

    // 树中新开：onBack 在场（backToList），这是一次新的打开动作
    const treeLocate = vi.fn();
    const tree = render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/shared.txt"
        mode="fullscreen"
        onBack={() => undefined}
        onLocate={treeLocate}
      />
    );
    await screen.findByTestId("preview-code");
    expect(screen.getByTestId("file-preview").getAttribute("data-artifact-message-id")).toBeNull();
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(treeLocate.mock.calls[0][0].messageId).toBeUndefined();
    tree.unmount();

    // 恢复原预览（无新地址、非树开）：仍按记住的地址反查到原消息
    const restoreLocate = vi.fn();
    render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/shared.txt"
        mode="fullscreen"
        onLocate={restoreLocate}
      />
    );
    await screen.findByTestId("preview-code");
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(restoreLocate.mock.calls[0][0]).toMatchObject({
      path: "/tmp/proj/shared.txt",
      messageId: "m-7",
    });
  });

  it("地址片段只用于定位，不进入 /file 的路径参数", async () => {
    rememberConfirmedHostId(HOST_A);
    const { fileUrls } = installFetch({ file: () => textFile() });
    render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/doc.txt"
        fragment="sec-2"
        mode="fullscreen"
        address={{
          sessionId: "sess-1",
          agentType: "codex",
          hostId: HOST_A,
          path: "/tmp/proj/doc.txt",
          fragment: "sec-2",
          messageId: "m-9",
        }}
      />
    );
    await screen.findByTestId("preview-code");
    expect(fileUrls).toHaveLength(1);
    expect(fileUrls[0].searchParams.get("path")).toBe("/tmp/proj/doc.txt");
    expect(fileUrls[0].searchParams.has("fragment")).toBe(false);
    expect(fileUrls[0].searchParams.has("message_id")).toBe(false);
  });
});

it("逐窗同 SID 同路径 A→B→A 的定位和阅读位置互不串，换绑后重新开始", async () => {
  rememberConfirmedHostId(HOST_A);
  installFetch({ file: () => textFile() });
  const path = "/tmp/proj/read.txt";
  async function check(
    windowIdentity: string,
    expectedBinding: string,
    top: number,
    messageId?: string,
    save?: number
  ) {
    const session = makeSession({ agentType: "opencode", windowIdentity });
    const onLocate = vi.fn();
    const preview = render(
      <FilePreview
        session={session}
        expectedBinding={expectedBinding}
        filePath={path}
        mode="fullscreen"
        address={
          save
            ? {
                sessionId: session.id,
                agentType: session.agentType,
                hostId: HOST_A,
                path,
                messageId,
              }
            : undefined
        }
        onLocate={onLocate}
      />
    );
    await screen.findByTestId("preview-code");
    const content = screen.getByTestId("preview-content");
    expect(content.scrollTop).toBe(top);
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(onLocate.mock.calls[0][0].messageId).toBe(messageId);
    if (save) {
      content.scrollTop = save;
      fireEvent.scroll(content);
    }
    preview.unmount();
  }
  await check("A", "one", 0, "first", 410);
  await check("B", "one", 0);
  await check("B", "one", 0, "second", 180);
  await check("A", "one", 410, "first");
  await check("A", "two", 0);
  await check("B", "one", 180, "second");
});

it("显式窗口和会话窗口冲突时不发预览请求，不采信冲突的地址主机", async () => {
  rememberConfirmedHostId(HOST_A);
  const { fileUrls } = installFetch({ file: () => textFile() });
  const session = makeSession({ agentType: "opencode", windowIdentity: "A" });
  const ui = render(
    <FilePreview
      session={session}
      windowIdentity="B"
      expectedBinding="one"
      filePath="x"
      mode="fullscreen"
    />
  );
  await screen.findByTestId("preview-error");
  expect(fileUrls).toHaveLength(0);
  ui.rerender(
    <FilePreview
      session={session}
      expectedHostId={HOST_A}
      address={{ sessionId: session.id, agentType: "opencode", hostId: HOST_B, path: "x" }}
      expectedBinding="one"
      filePath="x"
      mode="fullscreen"
    />
  );
  await act(async () => {});
  expect(fileUrls).toHaveLength(0);
});
