import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import CreateSessionSheet from "@/mobile/CreateSessionSheet";
import type { CreateProjectView } from "@/mobile/api";
import i18n from "@/i18n";
import { pinZhNavigator } from "./pinZhNavigator";

// Windows OpenCode 新建核对结案（2026-12-09 spec）：
// - 旧 unknown 只能由用户「结束核对」显式释放；释放本身零 POST、零重放，
//   同时清旧首句草稿，之后用户主动提交才用新 requestId 另建。
// - confirmed 核对即清匹配的本地待核对记录，不等看板卡；保留「查看会话」入口。
// - 权威起窗前拒绝（400 + 精确 requestId 回显 + retryableBeforeLaunch=true）才清；
//   普通错误（缺回显 / 无标记 / false）保留原记录，只能继续只读核对。
// 只驱动移动端组件与 fetch 假体：零真实网络、零真实窗口。

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const PENDING_KEY = "tuvis.opencode.terminalCreatePending";
const DIRECTORY = "E:\\proj\\alpha";

interface Routes {
  openCodePolicy?: () => Response | Promise<Response>;
  requestStatus?: (url: string) => Response | Promise<Response>;
  /** POST /session-create 响应（可读请求体动态生成回显） */
  createResponder?: (init?: RequestInit) => Response | Promise<Response>;
  createReject?: boolean;
  status?: Record<string, unknown>;
  /** 目录候选（切目录锁的作用面断言用） */
  projects?: CreateProjectView[];
}

let routes: Routes;
let fetchMock: ReturnType<typeof vi.fn>;

function installFetch() {
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/m/api/v1/host")
      return Response.json({
        host: { hostId: "test-host", name: "test", platform: "windows", version: "1" },
        enabledTools: ["opencode"],
        installedTools: ["opencode"],
      });
    if (url === "/m/api/v1/opencode/policy") {
      return (
        routes.openCodePolicy?.() ??
        Response.json({ policy: "native_only", platform: "windows", createRoute: "legacy" })
      );
    }
    if (url.startsWith("/m/api/v1/session-create/request-status")) {
      return routes.requestStatus?.(url) ?? new Response(null, { status: 404 });
    }
    if (url.includes("/session-create/status")) {
      // 真实后端对 OpenCode 轮询必须回显 requestId（归属校验）；假体同步该契约。
      const requestId = new URL(url, "http://localhost").searchParams.get("requestId");
      return new Response(
        JSON.stringify({ ...routes.status, ...(requestId ? { requestId } : {}) }),
        { status: 200 }
      );
    }
    if (url.includes("/session-create")) {
      if (routes.createResponder) return routes.createResponder(init);
      if (routes.createReject) throw new TypeError("network down");
      return new Response(JSON.stringify({ taskId: 1, hasActiveSession: false }), {
        status: 200,
      });
    }
    if (url.includes("/create-projects")) {
      return new Response(JSON.stringify({ projects: routes.projects ?? [] }), { status: 200 });
    }
    return new Response("{}", { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
}

async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

function createPosts() {
  return fetchMock.mock.calls.filter(
    ([url, init]) => init?.method === "POST" && String(url) === "/m/api/v1/session-create/guarded"
  );
}

function createBody(n = -1): Record<string, unknown> {
  const post = createPosts().at(n);
  expect(post).toBeTruthy();
  return JSON.parse(String((post![1] as RequestInit).body)) as Record<string, unknown>;
}

function pendingMap(): Record<string, string> {
  return JSON.parse(localStorage.getItem(PENDING_KEY) ?? "{}") as Record<string, string>;
}

/** 提交一次（网络丢回执 → 本机进入只读核对态）。 */
async function submitLostReceipt(firstMessage?: string) {
  render(
    <CreateSessionSheet
      hostId="test-host"
      enabledTools={new Set(["opencode"])}
      installedTools={new Set(["opencode"])}
      boardSessions={[]}
      onClose={vi.fn()}
    />
  );
  await advance(0);
  fireEvent.click(screen.getByTestId("create-tool-opencode"));
  fireEvent.click(screen.getByTestId("create-manual-toggle"));
  fireEvent.change(screen.getByTestId("create-manual-input"), {
    target: { value: DIRECTORY },
  });
  if (firstMessage !== undefined) {
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: firstMessage },
    });
  }
  fireEvent.click(screen.getByTestId("create-submit"));
  fireEvent.click(screen.getByTestId("create-confirm"));
  await advance(0);
}

function requestStatus(status: "unknown" | "confirmed" | "not_started", requestId: string) {
  routes.requestStatus = () =>
    Response.json({
      requestId,
      status,
      sessionId: status === "confirmed" ? "ses-closed-1" : null,
      windowIdentity: status === "confirmed" ? "window-closed-1" : null,
      reasonCode: status === "unknown" ? "opencode_window_delivery_unknown" : null,
      detail: null,
    });
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-09T10:00:00Z"));
  routes = {};
  localStorage.removeItem(PENDING_KEY);
  localStorage.removeItem("tuvis.opencode.createRequest");
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  localStorage.removeItem(PENDING_KEY);
  localStorage.removeItem("tuvis.opencode.createRequest");
  sessionStorage.clear();
});

describe("Windows OpenCode 新建核对结案", () => {
  it("核对返回 confirmed：立即清该目录匹配记录并保留查看入口，不等看板卡、不自动 POST", async () => {
    routes.createReject = true;
    installFetch();
    await submitLostReceipt();
    const originalId = createBody(0).requestId as string;
    expect(originalId).toMatch(/^[a-f0-9]{32}$/);
    expect(pendingMap()[DIRECTORY]).toBe(originalId);
    expect(createPosts()).toHaveLength(1);

    requestStatus("confirmed", originalId);
    fireEvent.click(screen.getByTestId("create-verify"));
    await advance(0);

    // confirmed 即清匹配记录：不依赖窗口仍在线，也不等看板出现该卡。
    expect(pendingMap()[DIRECTORY]).toBeUndefined();
    expect(createPosts()).toHaveLength(1);
    expect(screen.getByTestId("create-view-session")).toBeInTheDocument();
    expect(
      screen.getByText("已确认创建会话，可查看；若看板尚未出现该窗口，请稍后再试。")
    ).toBeInTheDocument();
  });

  it("核对返回 unknown 后才出现「结束核对」，idle 态只有单一核对按钮", async () => {
    routes.createReject = true;
    installFetch();
    await submitLostReceipt();
    const originalId = createBody(0).requestId as string;

    // 尚未核对：只有核对按钮，结束核对不可用（避免未查到 unknown 就误清记录）。
    expect(screen.getByTestId("create-verify")).toBeInTheDocument();
    expect(screen.queryByTestId("create-stop-checking")).toBeNull();

    requestStatus("unknown", originalId);
    fireEvent.click(screen.getByTestId("create-verify"));
    await advance(0);

    expect(screen.getByTestId("create-stop-checking")).toHaveTextContent("结束核对");
    expect(createPosts()).toHaveLength(1);
  });

  it("结束核对：不发 POST、不清服务端事实、清本机旧记录与旧首句，后续提交用新 ID", async () => {
    routes.createReject = true;
    installFetch();
    await submitLostReceipt("旧草稿");
    const originalId = createBody(0).requestId as string;

    requestStatus("unknown", originalId);
    fireEvent.click(screen.getByTestId("create-verify"));
    await advance(0);
    expect(screen.getByTestId("create-stop-checking")).toBeInTheDocument();

    // 结束核对本身：零 POST、零重放。
    fireEvent.click(screen.getByTestId("create-stop-checking"));
    await advance(0);
    expect(createPosts()).toHaveLength(1);

    // 本机记录释放；旧首句草稿清空，避免下一次提交误带旧草稿。
    expect(pendingMap()[DIRECTORY]).toBeUndefined();
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe("");

    // 之后用户主动提交：才另建，且必须使用新 requestId。
    routes.createReject = false;
    routes.status = {
      phase: "opening_terminal",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    expect(createPosts()).toHaveLength(2);
    const nextId = createBody(1).requestId as string;
    expect(nextId).toMatch(/^[a-f0-9]{32}$/);
    expect(nextId).not.toBe(originalId);
    expect(createBody(1)).not.toHaveProperty("firstMessage");
  });

  it("权威起窗前拒绝（400 + 精确 requestId 回显 + retryableBeforeLaunch=true）立即清本机记录，后续提交用新 ID", async () => {
    routes.createResponder = (init) => {
      const body = JSON.parse(String(init?.body)) as { requestId: string };
      return Response.json(
        {
          error: "bad_request",
          reasonCode: "blacklisted",
          reason: "路径命中危险目录黑名单（命中段「.ssh」，凭据表）",
          requestId: body.requestId,
          retryableBeforeLaunch: true,
        },
        { status: 400 }
      );
    };
    installFetch();
    await submitLostReceipt("旧草稿");
    const originalId = createBody(0).requestId as string;

    // 明确未起窗：本机无需再核对，立即释放该目录的旧 ID。
    expect(pendingMap()[DIRECTORY]).toBeUndefined();
    expect(screen.getByTestId("create-error")).toHaveTextContent("黑名单");

    // 已证明没起窗，保留草稿供用户修正后主动提交新 ID。
    expect(createPosts()).toHaveLength(1);
    routes.createResponder = undefined;
    routes.status = {
      phase: "opening_terminal",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    expect(createPosts()).toHaveLength(2);
    const nextId = createBody(1).requestId as string;
    expect(nextId).not.toBe(originalId);
    expect(createBody(1)).toHaveProperty("firstMessage", "旧草稿");
  });

  it("本机存储读失败不能结束核对或据此另发", async () => {
    routes.createReject = true;
    installFetch();
    await submitLostReceipt();
    const originalId = createBody(0).requestId as string;
    requestStatus("unknown", originalId);
    fireEvent.click(screen.getByTestId("create-verify"));
    await advance(0);

    const storedGet = Storage.prototype.getItem;
    const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (key) {
      if (key === PENDING_KEY) throw new Error("storage unavailable");
      return storedGet.call(this, key);
    });
    try {
      fireEvent.click(screen.getByTestId("create-stop-checking"));
      expect(screen.getByTestId("create-error")).toHaveTextContent("无法更新本机");
      expect(screen.getByTestId("create-submit")).toBeDisabled();
      expect(createPosts()).toHaveLength(1);
    } finally {
      spy.mockRestore();
    }
    expect(pendingMap()[DIRECTORY]).toBe(originalId);
  });

  it.each(["{", JSON.stringify({ directory: DIRECTORY, id: "bad-id" })])(
    "损坏的旧版待核对记录不能换 ID 另发（%s）",
    async (record) => {
      const legacyKey = "opencode-terminal-create-pending";
      sessionStorage.setItem(legacyKey, record);
      installFetch();
      await submitLostReceipt();
      expect(createPosts()).toHaveLength(0);
      expect(sessionStorage.getItem(legacyKey)).toBe(record);
      expect(screen.getByTestId("create-error")).toBeInTheDocument();
    }
  );

  it("相同 Windows 路径换大小写、斜杠或尾分隔符仍需核对原请求", async () => {
    routes.createReject = true;
    installFetch();
    await submitLostReceipt();
    const originalId = createBody(0).requestId as string;
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "e:/PROJ/alpha/" },
    });
    expect(screen.getByTestId("create-request-verify")).toHaveTextContent(originalId);
    expect(screen.getByTestId("create-submit")).toBeDisabled();
    expect(createPosts()).toHaveLength(1);
  });

  it("Windows 路径别名下结束旧核对后回原拼法重提：新 requestId，零自动 POST", async () => {
    routes.createReject = true;
    installFetch();
    await submitLostReceipt();
    const originalId = createBody(0).requestId as string;
    expect(originalId).toMatch(/^[a-f0-9]{32}$/);

    // 换成同一 Windows 路径的别名拼法：仍对位原请求，只能只读核对。
    const alias = "e:/PROJ/alpha/";
    fireEvent.change(screen.getByTestId("create-manual-input"), { target: { value: alias } });
    expect(screen.getByTestId("create-request-verify")).toHaveTextContent(originalId);

    // 核对 GET 挂起（不是真正提交）：此期间目标控件仍可切，只有 POST 在途才冻结。
    const verifyGate = Promise.withResolvers<Response>();
    let verifyCalls = 0;
    routes.requestStatus = () => {
      const n = verifyCalls++;
      return n === 0
        ? verifyGate.promise
        : Response.json({
            requestId: originalId,
            status: "unknown",
            sessionId: null,
            windowIdentity: null,
            reasonCode: "opencode_window_delivery_unknown",
            detail: null,
          });
    };
    fireEvent.click(screen.getByTestId("create-verify"));
    await advance(0);
    expect(verifyCalls).toBe(1);
    expect(screen.getByTestId("create-manual-input")).toBeEnabled();

    // 核对在途实际切到另一目录：切换生效（旧核对卡随目标清场）。
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\gamma" },
    });
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      "E:\\proj\\gamma"
    );
    expect(screen.queryByTestId("create-request-verify")).toBeNull();

    // 切回别名：旧核对请求重新可核对；挂起的迟到回包不得污染新目标。
    fireEvent.change(screen.getByTestId("create-manual-input"), { target: { value: alias } });
    verifyGate.resolve(new Response(null, { status: 500 }));
    await advance(0);
    expect(screen.getByTestId("create-request-verify")).toHaveTextContent(originalId);
    expect(createPosts()).toHaveLength(1);

    await advance(350);
    expect(verifyCalls).toBe(2);
    expect(screen.getByTestId("create-stop-checking")).toBeInTheDocument();

    // 结束旧核对：只清本机该目录（别名同键）记录，零 POST。
    fireEvent.click(screen.getByTestId("create-stop-checking"));
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(pendingMap()).toEqual({});

    // 回原拼法：旧记录已释放，不得自动 POST，也不得复活旧核对态。
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: DIRECTORY },
    });
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(screen.queryByTestId("create-request-verify")).toBeNull();
    expect(screen.getByTestId("create-submit")).toBeEnabled();

    // 用户主动提交：必须另建（新 requestId），两次 ID 不同。
    routes.createReject = false;
    routes.status = {
      phase: "opening_terminal",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    expect(createPosts()).toHaveLength(2);
    const nextId = createBody(1).requestId as string;
    expect(nextId).toMatch(/^[a-f0-9]{32}$/);
    expect(nextId).not.toBe(originalId);
    expect(pendingMap()[DIRECTORY]).toBe(nextId);
  });

  it("普通创建 POST 在途：禁改目标，回执落地后进入进度（taskId 不丢）", async () => {
    const beta = "E:\\proj\\beta";
    routes.projects = [
      {
        path: DIRECTORY,
        lastActiveAt: "2026-12-09T09:00:00Z",
        tools: ["opencode"],
        activeTools: [],
      },
      { path: beta, lastActiveAt: "2026-12-09T09:00:00Z", tools: ["opencode"], activeTools: [] },
    ];
    const pendingPost = Promise.withResolvers<Response>();
    routes.createResponder = () => pendingPost.promise;
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    render(
      <CreateSessionSheet
        hostId="test-host"
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: DIRECTORY },
    });

    // 前提：提交前目标控件可用，排除「本来就被禁用」的假阳性。
    expect(screen.getByTestId("create-manual-input")).toBeEnabled();
    expect(screen.getByTestId("create-project-1")).toBeEnabled();
    expect(screen.getByTestId("create-tool-claude")).toBeEnabled();

    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(createBody(0).projectPath).toBe(DIRECTORY);

    // 核对页冻结目标，提交期间编辑入口禁用，工具和目录控件均不可达。
    expect(screen.getByTestId("create-review-back")).toBeDisabled();
    expect(screen.getByTestId("create-confirm")).toBeDisabled();
    expect(screen.queryByTestId("create-manual-input")).toBeNull();
    expect(screen.queryByTestId("create-project-1")).toBeNull();
    expect(screen.queryByTestId("create-tool-claude")).toBeNull();
    fireEvent.click(screen.getByTestId("create-review-back"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    expect(screen.getByTestId("create-review-path")).toHaveTextContent(DIRECTORY);
    expect(createPosts()).toHaveLength(1);

    // 回执落地：进入进度视图——taskId 未被在途期的目标操作作废。
    pendingPost.resolve(Response.json({ taskId: 7, hasActiveSession: false }));
    await advance(0);
    expect(screen.getByTestId("create-phase")).toHaveTextContent("开终端");
    expect(createPosts()).toHaveLength(1);
  });

  it.each([
    ["缺 requestId 回显与标记", { error: "bad_request", reasonCode: "blacklisted" }],
    ["有回显但无标记", { error: "bad_request", reasonCode: "blacklisted", requestId: "echo" }],
  ])("普通 400（%s）不清本机记录，同目录只能继续只读核对", async (_label, baseBody) => {
    routes.createResponder = (init) => {
      const body = JSON.parse(String(init?.body)) as { requestId: string };
      const payload = { ...baseBody } as Record<string, unknown>;
      if (payload.requestId === "echo") payload.requestId = body.requestId;
      return Response.json(payload, { status: 400 });
    };
    installFetch();
    await submitLostReceipt();
    const originalId = createBody(0).requestId as string;

    // 普通错误不是未启动证明：保留原记录。
    expect(pendingMap()[DIRECTORY]).toBe(originalId);
    expect(screen.getByTestId("create-error")).toBeInTheDocument();

    // 同目录再次提交：不得 POST，只能进入只读核对。
    fireEvent.click(screen.getByTestId("create-submit"));
    expect(screen.queryByTestId("create-confirm")).toBeNull();
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(screen.getByTestId("create-verify")).toBeInTheDocument();
    expect(pendingMap()[DIRECTORY]).toBe(originalId);
  });

  it("结束核对按钮中英文文案固定为「结束核对」/ Stop checking", () => {
    expect(i18n.t("mobile.create.stopChecking", { lng: "zh" })).toBe("结束核对");
    expect(i18n.t("mobile.create.stopChecking", { lng: "en" })).toBe("Stop checking");
  });
});
