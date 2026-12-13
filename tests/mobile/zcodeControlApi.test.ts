// T7.2 Slice A1：ZCode 统一控制手机 API 客户端契约锁（fetch 全量 stub，合成夹具）。
// 锁定四件事：只走官方 `/m/api/v1/zcode/*`（绝不落旧 session-send/无头）、路径精确、
// 错误体 `{error}` → 冻结码、DTO 形状（TS 侧手写夹具；**不是** Rust 生成的 golden
// 夹具，Rust 侧改名不会让本文件变红——跨语言对拍见 T7.2 报告「已知边界」）。
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_EVENTS_PATH,
  ZCODE_SESSION_PATH,
  ZcodeControlApiError,
  getZcodeConnection,
  getZcodeSession,
  getZcodeLocalQueue,
  enqueueZcodeMessage,
  getZcodeEditSnapshot,
  finishZcodeEdit,
  prioritizeZcodeMessage,
  editZcodeQueuedMessage,
  retractZcodeQueuedMessage,
  resumeZcodeLocalQueue,
  getZcodeQueueOperation,
  isZcodeErrorCode,
  stopZcodeCurrent,
  getZcodeQueueRecovery,
  acknowledgeZcodeQueueRecovery,
  postZcodeAction,
  zcodeEventsUrl,
  type ActionReceipt,
  type CapabilityView,
  type ConnectionView,
  type ControlAction,
  type SessionView,
} from "@/lib/api/zcodeControl";

const SID = "session_00000000000000000000000000000001";

let fetchMock: ReturnType<typeof vi.fn>;

/** 未登记 URL 直接抛（防「默默少调一个接口」把断言变成假阴性） */
function installFetch(respond: (url: string, init?: RequestInit) => Response) {
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) =>
    respond(String(input), init)
  );
  vi.stubGlobal("fetch", fetchMock);
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const calledUrls = () => fetchMock.mock.calls.map(([input]) => String(input));

afterEach(() => {
  vi.unstubAllGlobals();
});

it("附件失效有可识别的冻结原因", () => {
  expect(isZcodeErrorCode("attachment_missing")).toBe(true);
});

it("本地队列 API 使用冻结的路径与请求字段", async () => {
  installFetch(() => json({ itemId: "item", itemVersion: 1, queueVersion: 1, position: 1 }));
  await getZcodeLocalQueue(SID);
  await enqueueZcodeMessage({
    requestId: "req",
    sessionId: SID,
    draft: { text: "合成", attachments: [] },
  });
  await getZcodeEditSnapshot("edit");
  await finishZcodeEdit("edit");
  expect(calledUrls()).toEqual([
    `/m/api/v1/zcode/local-queue?sessionId=${SID}`,
    "/m/api/v1/zcode/local-queue/enqueue",
    "/m/api/v1/zcode/local-queue/edits?requestId=edit",
    "/m/api/v1/zcode/local-queue/edit/finish",
  ]);
  expect(JSON.parse(String(fetchMock.mock.calls[1][1]?.body))).toEqual({
    requestId: "req",
    sessionId: SID,
    draft: { text: "合成", attachments: [] },
  });
});

it("队列操作只发送标识与版本，并可查询原操作", async () => {
  installFetch(() => json({}));
  const item = { requestId: "req", itemId: "item", expectedVersion: 2 };
  await editZcodeQueuedMessage(item);
  await retractZcodeQueuedMessage(item);
  await prioritizeZcodeMessage({ ...item, confirmStop: false, expectedExecutionId: null });
  await resumeZcodeLocalQueue({ requestId: "resume", sessionId: SID, expectedQueueVersion: 4 });
  await getZcodeQueueOperation("req");
  expect(calledUrls()).toEqual([
    "/m/api/v1/zcode/local-queue/edit",
    "/m/api/v1/zcode/local-queue/retract",
    "/m/api/v1/zcode/local-queue/prioritize",
    "/m/api/v1/zcode/local-queue/resume",
    "/m/api/v1/zcode/local-queue/operations?requestId=req",
  ]);
  expect(JSON.parse(String(fetchMock.mock.calls[2][1]?.body))).toEqual({
    ...item,
    confirmStop: false,
    expectedExecutionId: null,
  });
});

it("停止和未知结果核对使用独立请求", async () => {
  installFetch(() => json({}));
  await stopZcodeCurrent({ requestId: "stop", sessionId: SID, expectedExecutionId: "exec" });
  await getZcodeQueueRecovery(SID);
  await acknowledgeZcodeQueueRecovery({
    requestId: "review",
    sessionId: SID,
    kind: "manual_stop",
    subjectId: "stop",
  });
  expect(calledUrls()).toEqual([
    "/m/api/v1/zcode/local-queue/stop",
    `/m/api/v1/zcode/local-queue/recovery?sessionId=${SID}`,
    "/m/api/v1/zcode/local-queue/recovery/ack",
  ]);
  expect(JSON.parse(String(fetchMock.mock.calls[2][1]?.body))).toEqual({
    requestId: "review",
    sessionId: SID,
    kind: "manual_stop",
    subjectId: "stop",
  });
});

const flag = (enabled: boolean): { enabled: boolean; reasonCode: string | null } => ({
  enabled,
  reasonCode: enabled ? null : "needs_evidence",
});

const goldenConnection: ConnectionView = {
  state: "paired",
  generation: 3,
  reasonCode: null,
  deviceLabel: "Synthetic Mac",
};

const goldenSession: SessionView = {
  sessionId: SID,
  generation: 3,
  revision: 12,
  ready: true,
  pending: [
    {
      interactionId: "int-1",
      kind: "userInput",
      anchorRowId: 7,
      toolCallId: "tool-1",
      createdAt: 1730000000000,
      summary: "合成卡片",
      toolName: "AskUserQuestion",
      schemaInteraction: "AskUserQuestion",
      sensitive: false,
      autoResolution: true,
      autoResolutionState: "snoozed",
      questions: [
        {
          header: "合成题头",
          questionText: "合成题干",
          options: [{ value: "v1", label: "选项一", description: null, preview: "合成预览" }],
          multiSelect: false,
          freeTextAllowed: true,
        },
      ],
      options: [{ optionId: "opt-1", label: "允许一次", kind: "allowOnce" }],
      detail: "合成命令正文",
      answerable: true,
      detailTruncated: false,
    },
  ],
  control: { activeWorks: [{ kind: "execution", foregroundExecutionId: "exec-1" }] },
  selection: {
    provider: "zai",
    model: "model-1",
    thought: "high",
    models: [{ modelId: "model-1", thoughtLevels: ["low", "high"] }],
  },
  capabilities: {
    send: flag(true),
    singleSelect: flag(true),
    multiSelect: flag(false),
    freeText: flag(false),
    interrupt: flag(true),
    approvalReply: flag(false),
    model: flag(true),
    thoughtLevel: flag(true),
    // 队列写三槽位默认关闭：绝不因 send 开闸而放行。
    queueEdit: flag(false),
    queueNow: flag(false),
    queueResume: flag(false),
  } satisfies CapabilityView,
};

const goldenReceipt: ActionReceipt = {
  actionId: "act-1",
  sessionId: SID,
  generation: 3,
  state: "accepted",
  reasonCode: null,
};

describe("send admission compatibility", () => {
  it("preserves optional admission and accepts older receipts", async () => {
    const admitted: ActionReceipt = {
      ...goldenReceipt,
      sendAdmission: { delivery: "queue", inputId: "synthetic-id" },
    };
    installFetch(() => json(admitted));
    expect((await postZcodeAction("synthetic-action", sendAction)).sendAdmission).toEqual(
      admitted.sendAdmission
    );
    installFetch(() => json(goldenReceipt));
    expect((await postZcodeAction("synthetic-action", sendAction)).sendAdmission).toBeUndefined();
  });
});

const sendAction: ControlAction = {
  kind: "send",
  sessionId: SID,
  generation: 3,
  text: "合成正文",
};

describe("zcodeControlApi：官方动作发送面", () => {
  it("send_uses_official_api_not_legacy_or_headless", async () => {
    installFetch(() => json(goldenReceipt));
    const receipt = await postZcodeAction("act-1", sendAction);

    // 唯一一次请求 = POST /m/api/v1/zcode/actions，body 只有 {actionId, action}
    expect(calledUrls()).toEqual([ZCODE_ACTIONS_PATH]);
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ actionId: "act-1", action: sendAction });
    expect(receipt).toEqual(goldenReceipt);

    // 零旧路径 / 零无头分流调用
    const legacy = calledUrls().filter((url) =>
      /session-send|headless|session-approve|session-question/.test(url)
    );
    expect(legacy).toEqual([]);
  });

  it("connection_and_session_paths_are_exact", async () => {
    installFetch((url) => {
      if (url === ZCODE_CONNECTION_PATH) return json(goldenConnection);
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(goldenSession);
      throw new Error(`unexpected fetch: ${url}`);
    });

    await expect(getZcodeConnection()).resolves.toEqual(goldenConnection);
    await expect(getZcodeSession(SID)).resolves.toEqual(goldenSession);

    expect(calledUrls()).toEqual([
      "/m/api/v1/zcode/connection",
      `/m/api/v1/zcode/session?sessionId=${SID}`,
    ]);
    for (const [, init] of fetchMock.mock.calls) {
      // GET：不带 method 或显式 GET（两种都符合 fetch 语义）
      expect((init as RequestInit | undefined)?.method ?? "GET").toBe("GET");
    }
  });

  it("error_body_maps_to_typed_code", async () => {
    installFetch((url) => {
      if (url === ZCODE_CONNECTION_PATH) return json({ error: "needs_auth" }, 503);
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json({ error: "stale_generation" }, 409);
      if (url === ZCODE_ACTIONS_PATH) return json({ error: "forbidden_option" }, 400);
      return new Response("<html>proxy</html>", { status: 502 });
    });

    const connErr = await getZcodeConnection().catch((e: unknown) => e);
    expect(connErr).toBeInstanceOf(ZcodeControlApiError);
    expect(connErr).toMatchObject({ status: 503, code: "needs_auth" });

    const sessionErr = await getZcodeSession(SID).catch((e: unknown) => e);
    expect(sessionErr).toMatchObject({ status: 409, code: "stale_generation" });

    const actionErr = await postZcodeAction("act-1", sendAction).catch((e: unknown) => e);
    expect(actionErr).toMatchObject({ status: 400, code: "forbidden_option" });

    // 词表外错误词不冒充冻结码：归 unknown（仍是类型化码）；非 JSON 错误体 code=null
    installFetch(() => json({ error: "bad_request" }, 400));
    await expect(getZcodeConnection().catch((e: unknown) => e)).resolves.toMatchObject({
      status: 400,
      code: "unknown",
    });
    installFetch(() => new Response("<html>proxy</html>", { status: 502 }));
    await expect(getZcodeConnection().catch((e: unknown) => e)).resolves.toMatchObject({
      status: 502,
      code: null,
    });
  });

  it("dto_camel_case_shape_matches_rust", async () => {
    installFetch((url, init) => {
      if (url === ZCODE_CONNECTION_PATH) return json(goldenConnection);
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(goldenSession);
      if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") return json(goldenReceipt);
      throw new Error(`unexpected fetch: ${url}`);
    });

    // 夹具是**手工转写**自 Rust types.rs（camelCase；枚举原值），不是 types.rs 产出的
    // golden JSON：toEqual 只锁本侧（客户端 + TS 类型）的字段名/嵌套形状，Rust serde
    // 改名或改枚举值不会触发本用例。跨语言防漂移需 Rust 单测导出固定 JSON 到
    // tests/fixtures/（未做，见 T7.2 报告「已知边界」）。
    expect(await getZcodeConnection()).toEqual(goldenConnection);
    expect(await getZcodeSession(SID)).toEqual(goldenSession);
    expect(await postZcodeAction("act-1", sendAction)).toEqual(goldenReceipt);
    expect(Object.keys(goldenSession.pending[0]).sort()).toEqual(
      [
        "anchorRowId",
        "answerable",
        "autoResolution",
        "autoResolutionState",
        "createdAt",
        "detail",
        "detailTruncated",
        "interactionId",
        "kind",
        "options",
        "questions",
        "schemaInteraction",
        "sensitive",
        "summary",
        "toolCallId",
        "toolName",
      ].sort()
    );
    expect(Object.keys(goldenSession.capabilities).sort()).toEqual(
      [
        "approvalReply",
        "freeText",
        "interrupt",
        "model",
        "multiSelect",
        "queueEdit",
        "queueNow",
        "queueResume",
        "send",
        "singleSelect",
        "thoughtLevel",
      ].sort()
    );
  });

  it("events_url_is_paired_session_scoped", () => {
    expect(ZCODE_EVENTS_PATH).toBe("/m/api/v1/zcode/events");
    expect(zcodeEventsUrl(SID)).toBe(`/m/api/v1/zcode/events?sessionId=${SID}`);

    // 会话原 ID 原样编码进唯一参数（不掺 workspace/设备/其他查询键）
    const url = new URL(zcodeEventsUrl("sess_+slash/1"), "http://localhost");
    expect(url.pathname).toBe("/m/api/v1/zcode/events");
    expect([...url.searchParams.keys()]).toEqual(["sessionId"]);
    expect(url.searchParams.get("sessionId")).toBe("sess_+slash/1");
    expect(url.toString()).toBe(
      "http://localhost/m/api/v1/zcode/events?sessionId=sess_%2Bslash%2F1"
    );
  });
});

it.each([
  ["错误请求", { requestId: "other" }],
  ["错误会话", { receipt: { sessionId: "other" } }],
  ["错误代际", { receipt: { generation: 8 } }],
  ["仅受理", { receipt: { state: "accepted" } }],
  ["仍在途", { state: "in_flight" }],
  ["丢回执", { state: "unknown", receipt: null }],
] as const)("停止操作%s不应报已停止或重投", async (_, change) => {
  const receipt = {
    actionId: "host-id",
    sessionId: SID,
    generation: 7,
    state: "confirmed",
    reasonCode: null,
  };
  installFetch(() =>
    json({
      requestId: "req",
      state: "completed",
      receipt,
      ...change,
      ...("receipt" in change && change.receipt
        ? { receipt: { ...receipt, ...change.receipt } }
        : {}),
    })
  );
  const result = await postZcodeAction("req", {
    kind: "stop",
    sessionId: SID,
    generation: 7,
    expectedForegroundExecutionId: "E1",
  });
  expect(result.state).toBe("unknown");
  expect(calledUrls()).toEqual(["/m/api/v1/zcode/local-queue/stop"]);
});
