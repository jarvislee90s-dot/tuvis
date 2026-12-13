// C13（收口补丁）：`/file` 失败分诊与手机返回阅读位置。
//
// 反例来源：最终评审 Important 7——`FilePreview.tsx:476` 用 409 判断「主机身份恢复」，
// 但当前后端 `/file` 对主机不符返回 403、对缺参返回 400，409 从未产生；正常 404
// （会话不在快照 / 文件确实不存在）又落在同一兜底并给出无意义重试。结果是换主机后
// 「恢复入口不可达」，正常缺文件又可能被当成可恢复。
//
// 本文件先于产品改动落盘（RED 基线），断言：
// 1. 400 / 403 / 409 / 404 各自映射到不同失败类别与重试能力；
// 2. 409（或身份类 400）走「重新确认主机」并在成功后用**新** hostId 重试一次，
//    `/host` 给不出 hostId 时不得用旧身份再发 `/file`；
// 3. 打开未列入文件表的文档时保留 messageId，定位回调能原样拿到；
// 4. 预览内容滚动位置按「会话 + 文件」保存，关闭再开恢复；换会话不串用。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import FilePreview, {
  classifyPreviewError,
  resetPreviewScrollAnchorsForTests,
} from "@/mobile/FilePreview";
import {
  rememberConfirmedHostId,
  resetConfirmedHostIdForTests,
  type HostPayload,
} from "@/mobile/api";
import type { Session } from "@/types/session";

const HOST_A = "c13-host-a";
const HOST_B = "c13-host-b";

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  resetConfirmedHostIdForTests();
  resetPreviewScrollAnchorsForTests();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedHostIdForTests();
  resetPreviewScrollAnchorsForTests();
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
    lastActivityAt: "2026-12-03T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...over,
  };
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

function hostPayload(hostId: string): HostPayload {
  return {
    host: {
      hostId,
      name: "host",
      platform: "macos",
      version: "1.0.0",
      bootId: "boot-1",
    },
    enabledTools: [],
    installedTools: [],
  };
}

function textFile() {
  return new Response(JSON.stringify({ content: "hello", mime: "text/plain" }), { status: 200 });
}

describe("C13 /file 失败分诊", () => {
  it("400 → 按 reasonCode 区分：缺主机可重新确认，其他缺参不给无意义恢复入口", () => {
    // 客户端还没有已确认主机：重新确认即可补上，属于身份类失败
    expect(
      classifyPreviewError(400, { error: "bad_request", reasonCode: "missing_expected_host_id" })
    ).toMatchObject({ kind: "missing_host", retryable: false, reconfirmHost: true });
    // 其余缺参（path/session/tool）重发同一请求不会好，也不该引导重新确认主机
    expect(
      classifyPreviewError(400, { error: "bad_request", reasonCode: "missing_path" })
    ).toMatchObject({ kind: "bad_request", retryable: false, reconfirmHost: false });
    expect(classifyPreviewError(400, null)).toMatchObject({
      kind: "bad_request",
      retryable: false,
      reconfirmHost: false,
    });
  });

  it("503 host_unverified → 服务器身份暂不可验证：可重试、可重新确认，不是换主机", () => {
    expect(
      classifyPreviewError(503, { error: "host_unverified", reasonCode: "host_unverified" })
    ).toMatchObject({ kind: "host_unverified", retryable: true, reconfirmHost: true });
    // 其他 5xx 仍按普通网络类失败处理
    expect(classifyPreviewError(503, null)).toMatchObject({
      kind: "network",
      retryable: true,
      reconfirmHost: false,
    });
  });

  it("403 → forbidden：保留原因分诊与重试（文件可能已被补写回限内）", () => {
    expect(classifyPreviewError(403, { error: "too_large" })).toMatchObject({
      kind: "forbidden",
      retryable: true,
      reconfirmHost: false,
    });
    // not_found / not_file 是事实性缺文件，不再给重试
    expect(classifyPreviewError(403, { error: "not_found" })).toMatchObject({
      kind: "forbidden",
      retryable: false,
      reconfirmHost: false,
    });
    expect(classifyPreviewError(403, { error: "not_file" })).toMatchObject({
      kind: "forbidden",
      retryable: false,
    });
    // OS 权限不足是独立事实（T09 Minor）：不重试死路，也不能说成「文件不存在」
    expect(classifyPreviewError(403, { error: "permission_denied" })).toMatchObject({
      kind: "forbidden",
      retryable: true,
      reconfirmHost: false,
    });
    // 老契约把「主机不符」归在 403；带 host_changed 原因码时必须走身份恢复，
    // 不能被当成文件类拒绝（否则重试永远失败且没有恢复入口）。
    expect(classifyPreviewError(403, { error: "host_changed" })).toMatchObject({
      kind: "host_changed",
      retryable: false,
      reconfirmHost: true,
    });
  });

  it("409 host_changed → host_changed（重新确认主机）；其他 409 → conflict（可重试）", () => {
    expect(classifyPreviewError(409, { error: "host_changed" })).toMatchObject({
      kind: "host_changed",
      retryable: false,
      reconfirmHost: true,
    });
    expect(classifyPreviewError(409, null)).toMatchObject({
      kind: "conflict",
      retryable: true,
      reconfirmHost: false,
    });
  });

  it("404 → not_found（缺文件）：不重试、不重新确认", () => {
    expect(classifyPreviewError(404, null)).toMatchObject({
      kind: "not_found",
      retryable: false,
      reconfirmHost: false,
    });
  });

  it("网络异常（无状态）→ network：可重试", () => {
    expect(classifyPreviewError(null, null)).toMatchObject({
      kind: "network",
      retryable: true,
      reconfirmHost: false,
    });
  });
});

describe("C13 FilePreview 失败态与重试能力", () => {
  it("400 缺主机（missing_expected_host_id）：无普通重试，有重新确认主机", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({
      file: () =>
        new Response(
          JSON.stringify({ error: "bad_request", reasonCode: "missing_expected_host_id" }),
          { status: 400, headers: { "content-type": "application/json" } }
        ),
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("missing_host");
    expect(screen.queryByTestId("preview-retry")).toBeNull();
    expect(screen.getByTestId("preview-reconfirm-host")).toBeTruthy();
  });

  it("400 其他缺参（如 missing_path）：既不给重试，也不挂身份恢复入口", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({
      file: () =>
        new Response(JSON.stringify({ error: "bad_request", reasonCode: "missing_path" }), {
          status: 400,
          headers: { "content-type": "application/json" },
        }),
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("bad_request");
    expect(screen.queryByTestId("preview-retry")).toBeNull();
    expect(screen.queryByTestId("preview-reconfirm-host")).toBeNull();
  });

  it("403：forbidden 态，保留普通重试，不给重新确认主机", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({
      file: () =>
        new Response(JSON.stringify({ error: "too_large" }), {
          status: 403,
          headers: { "content-type": "application/json" },
        }),
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("forbidden");
    expect(error.textContent).toContain("20 MiB");
    expect(screen.getByTestId("preview-retry")).toBeTruthy();
    expect(screen.queryByTestId("preview-reconfirm-host")).toBeNull();
  });

  it("403 permission_denied：显示权限文案（不冒充「文件不存在」），保留重试", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({
      file: () =>
        new Response(JSON.stringify({ error: "permission_denied" }), {
          status: 403,
          headers: { "content-type": "application/json" },
        }),
    });
    render(
      <FilePreview session={makeSession()} filePath="/tmp/proj/locked.txt" mode="fullscreen" />
    );
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("forbidden");
    expect(error.textContent).toBe(i18n.t("mobile.preview.errPermission"));
    expect(error.textContent).not.toBe(i18n.t("mobile.preview.errNotFound"));
    expect(screen.getByTestId("preview-retry")).toBeTruthy();
    expect(screen.queryByTestId("preview-reconfirm-host")).toBeNull();
  });

  it("404：not_found 态，不提供任何重试入口", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({ file: () => new Response("", { status: 404 }) });
    render(
      <FilePreview session={makeSession()} filePath="/tmp/proj/missing.txt" mode="fullscreen" />
    );
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("not_found");
    expect(screen.queryByTestId("preview-retry")).toBeNull();
    expect(screen.queryByTestId("preview-reconfirm-host")).toBeNull();
  });

  it("409 host_changed：host_changed 态，提供重新确认主机", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({
      file: () =>
        new Response(JSON.stringify({ error: "host_changed" }), {
          status: 409,
          headers: { "content-type": "application/json" },
        }),
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    const error = await screen.findByTestId("preview-error");
    expect(error.getAttribute("data-failure-kind")).toBe("host_changed");
    expect(screen.queryByTestId("preview-retry")).toBeNull();
    expect(screen.getByTestId("preview-reconfirm-host")).toBeTruthy();
  });
});

describe("C13 换主机后重新确认", () => {
  it("重新确认发现不同宿主时阻止旧会话读取并提示返回", async () => {
    rememberConfirmedHostId(HOST_A);
    let fileCalls = 0;
    const { fileUrls, hostCalls } = installFetch({
      host: () => new Response(JSON.stringify(hostPayload(HOST_B)), { status: 200 }),
      file: () => {
        fileCalls += 1;
        if (fileCalls === 1) {
          return new Response(JSON.stringify({ error: "host_changed" }), { status: 409 });
        }
        return textFile();
      },
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    expect((await screen.findByTestId("preview-error")).getAttribute("data-failure-kind")).toBe(
      "host_changed"
    );
    expect(fileUrls).toHaveLength(1);
    expect(fileUrls[0].searchParams.get("expected_host_id")).toBe(HOST_A);

    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    await waitFor(() => expect(screen.queryByTestId("preview-reconfirm-host")).toBeNull());
    expect(hostCalls).toHaveLength(1);
    expect(fileUrls).toHaveLength(1);
    expect(screen.queryByTestId("preview-error")).toBeNull();
    expect(screen.getByText(i18n.t("mobile.preview.hostInvalidated"))).toBeTruthy();
    expect(screen.getByRole("button", { name: i18n.t("mobile.preview.refreshPage") })).toBeTruthy();
    expect(screen.queryByTestId("preview-code")).toBeNull();
  });

  it("卸载后的迟到主机回执不会覆盖新宿主缓存", async () => {
    rememberConfirmedHostId(HOST_A);
    let resolveHost!: (response: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    const { fileUrls } = installFetch({
      host: () => pendingHost,
      file: () => new Response(JSON.stringify({ error: "host_changed" }), { status: 409 }),
    });
    const preview = render(
      <FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />
    );
    await screen.findByTestId("preview-error");
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    preview.unmount();
    rememberConfirmedHostId(HOST_B);
    await act(async () => {
      resolveHost(new Response(JSON.stringify(hostPayload(HOST_A)), { status: 200 }));
      await pendingHost;
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/b.txt" mode="fullscreen" />);
    await screen.findByTestId("preview-error");
    expect(fileUrls[1].searchParams.get("expected_host_id")).toBe(HOST_B);
  });

  it("重新确认仍为同一宿主时用原会话和路径重试并显示内容", async () => {
    rememberConfirmedHostId(HOST_A);
    let calls = 0;
    const { fileUrls } = installFetch({
      host: () => new Response(JSON.stringify(hostPayload(HOST_A)), { status: 200 }),
      file: () =>
        ++calls === 1
          ? new Response(JSON.stringify({ error: "host_changed" }), { status: 409 })
          : textFile(),
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    await screen.findByTestId("preview-error");
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    expect((await screen.findByTestId("preview-code")).textContent).toContain("hello");
    expect(fileUrls).toHaveLength(2);
    expect(fileUrls[1].searchParams.get("expected_host_id")).toBe(HOST_A);
    expect(fileUrls[1].searchParams.get("session_id")).toBe("sess-1");
    expect(fileUrls[1].searchParams.get("agent_type")).toBe("codex");
    expect(fileUrls[1].searchParams.get("path")).toBe("/tmp/proj/a.txt");
  });

  it("/host 无法确认宿主身份（缺 hostId）时不再用旧身份重发 /file", async () => {
    rememberConfirmedHostId(HOST_A);
    const { fileUrls, hostCalls } = installFetch({
      host: () =>
        new Response(
          JSON.stringify({ ...hostPayload(""), host: { ...hostPayload("").host, hostId: "" } }),
          { status: 200 }
        ),
      file: () =>
        new Response(JSON.stringify({ error: "host_changed" }), {
          status: 409,
          headers: { "content-type": "application/json" },
        }),
    });
    render(<FilePreview session={makeSession()} filePath="/tmp/proj/a.txt" mode="fullscreen" />);
    await screen.findByTestId("preview-error");
    fireEvent.click(screen.getByTestId("preview-reconfirm-host"));
    await waitFor(() => expect(hostCalls).toHaveLength(1));
    // 身份未确认：仍然只有最初那一次 /file，没有用旧 A 或空身份重发
    expect(fileUrls).toHaveLength(1);
    expect(screen.getByTestId("preview-error").getAttribute("data-failure-kind")).toBe(
      "host_changed"
    );
  });
});

describe("C13 未列出文档的地址保留与定位", () => {
  it("展示未列入文件表的文档，定位回调拿到点击时的 messageId 与 fragment", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({ file: () => textFile() });
    const onLocate = vi.fn();
    render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/unlisted.md"
        fragment="part-2"
        mode="fullscreen"
        address={{
          sessionId: "sess-1",
          agentType: "codex",
          path: "/tmp/proj/unlisted.md",
          fragment: "part-2",
          messageId: "m-42",
        }}
        onLocate={onLocate}
      />
    );
    expect(await screen.findByTestId("preview-code")).toBeTruthy();
    const section = screen.getByTestId("file-preview");
    expect(section.getAttribute("data-artifact-message-id")).toBe("m-42");
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(onLocate).toHaveBeenCalledTimes(1);
    expect(onLocate.mock.calls[0][0]).toMatchObject({
      sessionId: "sess-1",
      agentType: "codex",
      hostId: HOST_A,
      path: "/tmp/proj/unlisted.md",
      fragment: "part-2",
      messageId: "m-42",
    });
  });

  it("返回看板重挂后（不再传 address）仍按记住的地址反查到原消息", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({ file: () => textFile() });
    const first = render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/unlisted.md"
        fragment="part-2"
        mode="fullscreen"
        address={{
          sessionId: "sess-1",
          agentType: "codex",
          path: "/tmp/proj/unlisted.md",
          fragment: "part-2",
          messageId: "m-42",
        }}
      />
    );
    expect(await screen.findByTestId("preview-code")).toBeTruthy();
    first.unmount();

    // 重挂：SessionDetail 的局部 previewFragment 已随卸载丢失，props 不再带地址
    const onLocate = vi.fn();
    render(
      <FilePreview
        session={makeSession()}
        filePath="/tmp/proj/unlisted.md"
        mode="fullscreen"
        onLocate={onLocate}
      />
    );
    expect(await screen.findByTestId("preview-code")).toBeTruthy();
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(onLocate).toHaveBeenCalledTimes(1);
    expect(onLocate.mock.calls[0][0]).toMatchObject({
      path: "/tmp/proj/unlisted.md",
      messageId: "m-42",
    });
  });
});

describe("C13 预览阅读位置（手机返回）", () => {
  it("关闭再开同一会话同一文件恢复滚动位置；换会话不串用", async () => {
    rememberConfirmedHostId(HOST_A);
    installFetch({ file: () => textFile() });
    const first = render(
      <FilePreview session={makeSession()} filePath="/tmp/proj/read.txt" mode="fullscreen" />
    );
    await screen.findByTestId("preview-code");
    const content = screen.getByTestId("preview-content");
    content.scrollTop = 480;
    fireEvent.scroll(content);
    first.unmount();

    const second = render(
      <FilePreview session={makeSession()} filePath="/tmp/proj/read.txt" mode="fullscreen" />
    );
    await screen.findByTestId("preview-code");
    await waitFor(() => expect(screen.getByTestId("preview-content").scrollTop).toBe(480));
    second.unmount();

    render(
      <FilePreview
        session={makeSession({ id: "sess-2" })}
        filePath="/tmp/proj/read.txt"
        mode="fullscreen"
      />
    );
    await screen.findByTestId("preview-code");
    expect(screen.getByTestId("preview-content").scrollTop).toBe(0);
  });
});
