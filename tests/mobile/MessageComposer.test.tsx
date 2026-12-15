import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import type { DshActionReceipt, QueueItemView, SendInfo } from "@/mobile/api";
import { OPENCODE_RESELECT_POST_TIMEOUT_MS } from "@/mobile/opencodeNativeApi";
// T05：停止控制器（Harness 挂真实 hook——SessionDetail 持有单例的组件级等价）
import { useCodexTurnControl } from "@/mobile/useCodexTurnControl";
import type { ThreadProjection } from "@/mobile/codexIpcApi";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { setRemotePreferencesScope, updateRemotePreferences } from "@/mobile/remote-preferences";
import {
  DEFAULT_TEST_HOST_ID,
  installConfirmedTarget,
  resetConfirmedTarget,
} from "./support/confirmedTarget";

// 文案走 mobile.* 双语键后按 zh 断言（Board.test 同款：显式引入并固定中文）。
// 只 changeLanguage 不够：jsdom 默认 en-US 会在语言重评估时翻回 en——浏览器
// 语言一并钉到 zh（language-toggle 同款）
import i18n from "@/i18n";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

/** en 本地化断言助手（M5 后文件级 beforeAll 钉 zh）：formatInvokeError / reasonCode
 *  的 en 路径按英文断言（这两条用例验证的就是「英文环境不透出中文原文」），
 *  跑完切回 zh 不影响同文件其余用例 */
async function withEn(run: () => Promise<void>) {
  await i18n.changeLanguage("en");
  try {
    await run();
  } finally {
    await i18n.changeLanguage("zh");
  }
}

// M7 Task 7：移动端发送 UI（W4）。fetch 全量 stub（盖过 setup.ts 的 msw），
// 按 URL 分路到 send-info / session-send / queue 三族端点（注意 URL 前缀包含
// 关系：/session-send-info ⊃ /session-send、/session-queue/jump|retract ⊃
// /session-queue，长路径必须先判）。组件挂载即拉 send-info，用例先 findBy
// 输入框就绪再交互。

/** 可注入态夹具（后端 SendInfo camelCase 契约） */
function sendInfo(overrides: Partial<SendInfo> = {}): SendInfo {
  return { injectable: true, channels: ["tmux"], visibility: "realtime", ...overrides };
}

/** 排队条目夹具（GET /session-queue 的 items 元素） */
function queueItem(overrides: Partial<QueueItemView> = {}): QueueItemView {
  // 丁T3 裁2：服务端 compose 形态为 `{正文} [mobile 设备名]`——夹具用**真机形态**
  return { id: 7, content: "你好 [mobile 测试机]", enqueuedAt: 1000, position: 1, ...overrides };
}

interface Routes {
  stopStatus?: "stopped" | "unconfirmed" | "rejected";
  info?: SendInfo;
  infoStatus?: number;
  /** 丁T3 接入②：审批卡在场探针（/session-approve-options）载荷；缺省 available=false
   *  （不在场）——只有显式给 true 的用例才走分流。 */
  approveOptions?: { available: boolean; planPending?: boolean };
  /** 探针端点非 2xx（探针失败路径：api.ts 抛 ApiError → composer 按不在场处理） */
  approveOptionsStatus?: number;
  questionStatus?: number;
  /** 丁T3 接入②：问答卡在场探针（/session-question）载荷；缺省 available=false。
   *  丁T6 复评起载荷可带 **answerable / freeText / questions**——composer 据此判
   *  「能否转向自由作答」（四态分流的数据源；判据与后端同源，见
   *  MessageComposer 的 `probeCardPresence`）。 */
  questionInfo?: {
    available: boolean;
    answerable?: boolean;
    freeText?: boolean;
    questions?: Array<{ question: string; multiSelect: boolean }>;
  };
  /** POST /session-question/answer 回执（丁T6：composer 转向 freeText 的路径；
   *  缺省 key_sent+verified:true）*/
  answer?: Record<string, unknown>;
  /** 问答应答非 2xx（409/400；错误码在**响应体 `error` 字段**——与 /session-send 的
   *  `reason` 字段**不同**，丁T6 复评核出并加锁） */
  answerStatus?: number;
  answerBody?: Record<string, unknown>;
  /** POST /session-send 回执；函数形态按请求体回显（真实后端 actionId 契约）。 */
  send?: Record<string, unknown> | ((body: Record<string, unknown>) => Record<string, unknown>);
  answerAction?: (init?: RequestInit) => Promise<Response>;
  dshSend?: (actionId: string) => DshActionReceipt;
  dshDuplicate?: true;
  dshAction?: (actionId: string, init?: RequestInit) => Promise<Response>;
  sendStatus?: number;
  /** 非 2xx 时响应体 JSON（403 not_injectable{reason,reasonCode} 等，P2-10） */
  sendBody?: Record<string, unknown>;
  /** 发送请求挂起不响应（灰3：投递中 chip 的慢消费者场景） */
  sendHang?: boolean;
  /** 发送网络层异常（fetch 直接 reject；Windows UIA 断网结果未知路径用） */
  sendReject?: boolean;
  /** UIA 夹具覆写响应 actionId（默认按 POST body 回显）；用于「错 ID 回执必须丢弃」守卫用例。 */
  uiaResponseActionIdOverride?: string;
  /** GET /codex/action 只读核对回执（UIA maybeSubmitted 后「只读核对，不重发」用）。
   *  缺省 accepted；给 null 表示 404（其他设备动作/不存在）。 */
  codexActionView?: Record<string, unknown> | null;
  queue?: QueueItemView[];
  jump?: Record<string, unknown>;
  queueAction?: (kind: "jump" | "retract", init?: RequestInit) => Promise<Response>;
  retractOk?: boolean;
  /** 撤回网络层异常（fetch 直接 reject，P2-7 对账测试用） */
  retractReject?: boolean;
  /** 撤回忙时拒收：200 {status:"failed",error}（P2-6 忙时回执，条目仍在队） */
  retractBusy?: boolean;
  /** 队列列表 /session-queue 拉取网络层异常（复核失败场景） */
  queueReject?: boolean;
  /** 队列列表挂起不响应（T4 复评 I1/I2 时序窗：在途 tick 快照由 releaseQueue 手动放行） */
  queueHang?: boolean;
  /** 附件上传（2026-09-20）：成功载荷 / 413·404 等非 2xx 状态 */
  attach?: { path: string; size: number };
  attachStatus?: number;
  attachError?: string;
  attachReasonCode?: string;
  /** 附件上传挂起不响应（上传中禁发测试） */
  attachHang?: boolean;
  /** 上传进度事件（Task 10 §C5）：FakeXHR 在 send 时先发一发 onprogress（loaded,total） */
  attachProgress?: [number, number];
  /** 通道能力装饰载荷（GET /m/api/v1/channel，§C5 带宽提示）：缺省 lan 直连不限速
   *  = 不出横幅，既有用例不受影响 */
  channel?: { via: string; limited: boolean; est_mbps_down: number; est_mbps_up: number };
  /** 原始响应体（畸形载荷用：JSON.stringify(Infinity) 会变 null，测不到 1e999 解析） */
  channelRaw?: string;
  /** T05：POST /codex/turn/interrupt 回执体（缺省 ok+interruptedTurnId=冻结目标） */
  interrupt?: Record<string, unknown>;
  /** T05：interrupt 非 2xx 状态码（停止失败分诊） */
  interruptStatus?: number;
  /** T05：interrupt 非 2xx 错误体（缺省 capability_unavailable） */
  interruptErrorBody?: Record<string, unknown>;
  /** T05：interrupt 挂起不响应（定序/30 秒预算场景；releaseInterrupt 放行） */
  interruptHang?: boolean;
  /** GET /opencode/view 载荷（评审 Blocker 1：候选路由挂面板后的首次投影） */
  nativeView?: Record<string, unknown>;
  /** POST /opencode/route/native 的应答码（评审 R-2：显式重新进入；缺省 200） */
  routeNativeStatus?: number;
  routeNativeBinding?: string;
  routeNativeReject?: boolean;
  routeNativeHang?: boolean;
  routeNativeInProgress?: boolean;
  routePreviewReject?: boolean;
  /** send-info 的**序列**载荷（评审 R-2 多设备：首次给候选，重拉给退回态） */
  infoQueue?: SendInfo[];
}

/** POST /opencode/route/native 的调用次数（评审 R-2：绝不能有隐式重新进入） */
let routeNativeCalls = 0;

let routes: Routes;
let fetchMock: ReturnType<typeof vi.fn>;
/** sendHang 挂起请求的放行器（测试中手动 resolve 模拟响应到达） */
let releaseSend: ((r: Response) => void) | null = null;
/** attachHang 挂起请求的放行器（上传中禁发测试用；XHR 后改为对挂起 FakeXHR respond） */
let releaseAttach: ((r: Response) => void) | null = null;
/** queueHang 挂起请求的放行器（在途 tick 快照时序窗测试用） */
let releaseQueue: ((r: Response) => void) | null = null;
/** T05：interruptHang 挂起请求的放行器（turn 冻结定序 / 30 秒预算用） */
let releaseInterrupt: ((r: Response) => void) | null = null;

beforeEach(() => {
  sessionStorage.clear();
  // UIA 未决动作锚跨用例会污染：上一条 maybeSubmitted/断网用例写下的
  // tuvis:uia-action:<session.id> 会让下一条用例的 handleSend 直接 early-return，
  // 表现为「按钮 disabled / 零 POST」的假失败。每条用例从干净锚开始。
  localStorage.clear();
  routes = {};
  routeNativeCalls = 0;
  releaseSend = null;
  releaseAttach = null;
  releaseQueue = null;
  releaseInterrupt = null;
  // C04 / C-1：附件上传需完整目标身份（主机 + 工具）；未确认时按契约 fail-closed。
  installConfirmedTarget({
    sessions: [
      ["sess-1", "claude"],
      ["sess-2", "claude"],
      ["sess-3", "claude"],
      ["session-A", "claude"],
      ["session-B", "claude"],
      ["terminal-session", "claude"],
      ["same", "claude"],
    ],
  });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  vi.restoreAllMocks();
});

/** 按 URL 分路的 fetch stub（判序：长路径在前，避免前缀误吞） */
function installFetch() {
  const nativeRoute = "/m/api/v1/opencode/route/native";
  let issuedUiaTicket: { actionId: string; actionTicket: string } | undefined;
  let nativeRequestId: string | undefined;
  const committedReceipt = (requestId: string) => ({
    sessionId: "sess-1",
    route: "opencode_native",
    requestId,
    state: "committed",
    current: true,
    bindingToken: routes.routeNativeBinding ?? "bind_1",
    routeVersion: 1,
    window: { pid: 123, startedAtMs: 123, boot: "boot" },
  });
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/m/api/v1/session-stop/preview")
      return Response.json({ stopToken: routes.stopStatus ? "valid" : null });
    if (url === "/m/api/v1/session-stop")
      return Response.json(
        { status: routes.stopStatus },
        { status: routes.stopStatus === "rejected" ? 409 : 200 }
      );
    const dshAction = /^\/m\/api\/v1\/dsh\/action\/([^/]+)$/.exec(
      new URL(url, window.location.href).pathname
    );
    if (dshAction && routes.dshAction) {
      return routes.dshAction(decodeURIComponent(dshAction[1]), init);
    }
    // §C5 带宽提示（装饰）：缺省 = 局域网直连不限速（不出横幅）；403/网络异常
    // 由 fetchChannel 内部静默降级为 null
    if (url.includes("/m/api/v1/channel")) {
      if (routes.channelRaw !== undefined) return new Response(routes.channelRaw, { status: 200 });
      return new Response(
        JSON.stringify(
          routes.channel ?? { via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 }
        ),
        { status: 200 }
      );
    }
    // Windows UIA：只读核对端点（maybeSubmitted 后「只读核对，不重发」走这里）。
    // 判序在 /session-send 之前——它是 /codex/action?... 与发送端点无前缀包含关系，
    // 但必须早于通用兜底。缺省 accepted（已受理），给 null 则 404。
    if (url.includes("/codex/action?")) {
      if (routes.codexActionView === null) return new Response("no", { status: 404 });
      const view = routes.codexActionView ?? {
        actionId: new URL(url, "http://localhost").searchParams.get("action_id"),
        state: "settled",
        position: null,
        stage: "settled",
        receipt: {
          actionId: new URL(url, "http://localhost").searchParams.get("action_id"),
          delivery: "accepted",
          route: "desktop_uia",
          turnId: null,
          envelopeId: null,
          reasonCode: null,
        },
      };
      return new Response(JSON.stringify(view), { status: 200 });
    }
    // T05：定向打断端点（停止控制器；长路径独立，无前缀包含关系）
    if (url.includes("/codex/turn/interrupt")) {
      if (routes.interruptHang) {
        return new Promise<Response>((resolve) => {
          releaseInterrupt = resolve;
        });
      }
      if (routes.interruptStatus) {
        return new Response(
          JSON.stringify(routes.interruptErrorBody ?? { error: "capability_unavailable" }),
          { status: routes.interruptStatus }
        );
      }
      return new Response(
        JSON.stringify(
          routes.interrupt ?? { ok: true, uncertain: false, interruptedTurnId: "turn-A" }
        ),
        { status: 200 }
      );
    }
    if (url.includes("/session-send-info")) {
      // R05：捕获 send-info 请求 URL（Composer 实际请求断言实例在场用）
      (globalThis as unknown as { __sendInfoUrls?: string[] }).__sendInfoUrls =
        (globalThis as unknown as { __sendInfoUrls?: string[] }).__sendInfoUrls ?? [];
      (globalThis as unknown as { __sendInfoUrls?: string[] }).__sendInfoUrls.push(url);
      if (routes.infoStatus) return new Response("no", { status: routes.infoStatus });
      const queued = routes.infoQueue?.shift();
      const info = queued ?? routes.info ?? sendInfo();
      if (info.route === "desktop_uia" && info.injectable) {
        const id = crypto.randomUUID();
        issuedUiaTicket = { actionId: id, actionTicket: `synthetic-ticket-${id}` };
        return Response.json({ ...info, ...issuedUiaTicket });
      }
      return new Response(JSON.stringify(info), { status: 200 });
    }
    if (url.includes("/opencode/route/preview?")) {
      if (routes.routePreviewReject) throw new TypeError("preview network");
      return new Response(
        JSON.stringify({
          sessionId: "sess-1",
          candidate: {
            sessionId: "sess-1",
            directory: "/project",
            serviceId: "service",
            pid: 1,
            startedAtMs: 1,
            bindingToken: "bind_1",
          },
          previewToken: "preview-token",
          expiresAtMs: 9999999999999,
        }),
        { status: 200 }
      );
    }
    if (url.startsWith(`${nativeRoute}/status?`) && (init?.method ?? "GET") === "GET") {
      const query = new URL(url, "http://localhost").searchParams;
      if (
        !nativeRequestId ||
        query.get("requestId") !== nativeRequestId ||
        query.get("sessionId") !== "sess-1"
      ) {
        return new Response(null, { status: 404 });
      }
      const receipt = routes.routeNativeInProgress
        ? { sessionId: "sess-1", requestId: nativeRequestId, state: "in_progress" }
        : committedReceipt(nativeRequestId);
      return new Response(JSON.stringify(receipt));
    }
    // 评审 R-2：显式重新进入原生（只有用户点按钮才会打到这里）
    if (url === nativeRoute && init?.method === "POST") {
      const { candidateToken, requestId } = JSON.parse(String(init.body));
      expect(candidateToken).toBe("preview-token");
      routeNativeCalls += 1;
      if (routes.routeNativeReject) throw new TypeError("route network");
      if (routes.routeNativeStatus && routes.routeNativeStatus !== 200) {
        return new Response(JSON.stringify({ error: "OC_ROUTE_CHANGED", reason: "旧队列未清" }), {
          status: routes.routeNativeStatus,
        });
      }
      nativeRequestId = requestId;
      if (routes.routeNativeHang) {
        return new Promise<Response>((_, reject) => {
          init.signal?.addEventListener("abort", () => reject(init.signal?.reason), { once: true });
        });
      }
      return new Response(JSON.stringify(committedReceipt(requestId)));
    }
    // 评审 Blocker 1：候选路由挂上面板后，面板的首次投影（认领动作）走这里
    if (url.includes("/opencode/view")) {
      return new Response(
        JSON.stringify(
          routes.nativeView ?? {
            sessionId: "sess-1",
            bindingToken: "bind_1",
            revision: 1,
            complete: true,
            capabilities: {},
            messages: [],
            pending: [],
            inbox: [],
            runtimeState: "ready",
            route: "legacy",
            routeReasonCode: null,
          }
        ),
        { status: 200 }
      );
    }
    // 丁T3 接入②：卡片在场探针（两条 GET，判序在 /session-send 之前——长路径优先）
    if (url.includes("/session-approve-options")) {
      if (routes.approveOptionsStatus) {
        return new Response("no", { status: routes.approveOptionsStatus });
      }
      return new Response(
        JSON.stringify(
          routes.approveOptions ?? {
            available: false,
            options: [],
            verifiedWith: "t",
            currentVersion: null,
            drift: false,
          }
        ),
        { status: 200 }
      );
    }
    // 丁T6 复评：问答应答端点（composer 转向 freeText 的出口）。**判序必须在
    // /session-question 之前**——`/session-question/answer` ⊃ `/session-question`
    // （与前缀包含关系同一惯例：长路径先判）
    if (url.includes("/session-question/answer")) {
      if (routes.answerAction) return routes.answerAction(init);
      if (routes.answerStatus) {
        return new Response(JSON.stringify(routes.answerBody ?? { error: "internal" }), {
          status: routes.answerStatus,
        });
      }
      return new Response(
        JSON.stringify(routes.answer ?? { status: "key_sent", done: true, verified: true }),
        { status: 200 }
      );
    }
    if (url.includes("/session-question")) {
      if (routes.questionStatus) return new Response("no", { status: routes.questionStatus });
      return new Response(
        JSON.stringify(routes.questionInfo ?? { available: false, questions: [] }),
        { status: 200 }
      );
    }
    if (url.includes("/session-queue/jump")) {
      if (routes.queueAction) return routes.queueAction("jump", init);
      return new Response(JSON.stringify(routes.jump ?? { status: "delivered" }), { status: 200 });
    }
    if (url.includes("/session-queue/retract")) {
      if (routes.queueAction) return routes.queueAction("retract", init);
      if (routes.retractReject) throw new TypeError("retract 网络断开（模拟网络层异常）");
      if (routes.retractBusy) {
        return new Response(JSON.stringify({ status: "failed", error: "投递进行中，请稍后重试" }), {
          status: 200,
        });
      }
      return new Response(JSON.stringify({ ok: routes.retractOk ?? true }), { status: 200 });
    }
    if (url.includes("/session-send")) {
      const body = JSON.parse(String(init?.body)) as {
        actionId?: string;
        actionTicket?: string;
        codexRoute?: string;
      };
      if (routes.info?.route === "desktop_uia") {
        expect(body).toMatchObject({
          actionId: issuedUiaTicket?.actionId,
          actionTicket: issuedUiaTicket?.actionTicket,
          codexRoute: "desktop_uia",
        });
      }
      if (routes.sendReject) throw new TypeError("session-send 网络断开");
      if (routes.sendHang) {
        return new Promise<Response>((resolve) => {
          releaseSend = resolve;
        });
      }
      if (routes.sendStatus) {
        return new Response(JSON.stringify(routes.sendBody ?? { error: "internal" }), {
          status: routes.sendStatus,
        });
      }
      if (routes.dshSend) {
        const { actionId } = body;
        return Response.json({
          status: "dsh",
          receipt: routes.dshSend(actionId!),
          ...(routes.dshDuplicate && { duplicate: true }),
        });
      }
      const payload =
        typeof routes.send === "function"
          ? routes.send(body)
          : routes.send;
      if (payload && String((payload as Record<string, unknown>).status).startsWith("desktop_uia_")) {
        if ("route" in payload && payload.route !== undefined) {
          expect(payload.route).toBe("desktop_uia");
        }
        return new Response(
          JSON.stringify({
            ...payload,
            actionId: routes.uiaResponseActionIdOverride ?? body.actionId,
            route: "desktop_uia",
          }),
          { status: 200 }
        );
      }
      return new Response(JSON.stringify(payload ?? { status: "delivered" }), { status: 200 });
    }
    if (url.includes("/session-queue")) {
      if (routes.queueHang) {
        return new Promise<Response>((resolve) => {
          releaseQueue = resolve;
        });
      }
      if (routes.queueReject) throw new TypeError("queue 网络断开（模拟复核失败）");
      return new Response(
        JSON.stringify({ hostId: DEFAULT_TEST_HOST_ID, items: routes.queue ?? [] }),
        { status: 200 }
      );
    }
    throw new Error(`unexpected fetch: ${url}`);
  });
  vi.stubGlobal("fetch", fetchMock);
  // attachHang 放行器：对挂起中的 FakeXHR respond（Response → status+text 异步提取）
  releaseAttach = (r: Response) => {
    const xhr = pendingAttachXhr;
    pendingAttachXhr = null;
    if (!xhr) return;
    void r.text().then((body) => xhr.respond(r.status, body));
  };
  // 上行不再走 fetch（Task 10 §C5：uploadAttachment 换 XHR——fetch 规范无上传进度
  // 事件），/session-attachment 的路由改由上面的 FakeXHR 承接（同一 routes 语义）
  vi.stubGlobal("XMLHttpRequest", FakeXHR as unknown as typeof XMLHttpRequest);
}

// ==== FakeXHR：uploadAttachment 的 XHR 假体（路由语义与原 fetch 分支逐字对应）====
/** 已 open 的上传 URL（原 fetch 分支经 fetchMock.mock.calls 断言，XHR 后改经此） */
const attachOpens: string[] = [];
/** attachHang 挂起中的 XHR 实例（releaseAttach 放行时对其 respond） */
let pendingAttachXhr: FakeXHR | null = null;

class FakeXHR {
  upload = { onprogress: null as ((e: ProgressEvent) => void) | null };
  onload: ((e: ProgressEvent) => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  responseText = "";
  open(_method: string, url: string) {
    attachOpens.push(url);
  }
  setRequestHeader() {}
  send() {
    // 上传进度事件（§C5）：可指定 loaded/total（缺省不发——既有用例不受影响）
    if (routes.attachProgress) {
      const [loaded, total] = routes.attachProgress;
      this.upload.onprogress?.(new ProgressEvent("progress", { loaded, total }));
    }
    if (routes.attachHang) {
      // eslint-disable-next-line @typescript-eslint/no-this-alias -- 测试放行器需要持有挂起的 XHR 实例
      pendingAttachXhr = this;
      return;
    }
    this.respond(
      routes.attachStatus ?? 200,
      JSON.stringify(
        routes.attachStatus
          ? {
              error: routes.attachError ?? "too_large",
              ...(routes.attachReasonCode ? { reasonCode: routes.attachReasonCode } : {}),
            }
          : (routes.attach ?? { path: "E:/proj/.tuvis-attachments/s-1/1-a.bin", size: 0 })
      )
    );
  }
  abort() {
    this.onabort?.();
  }
  /** 测试放行器：置 status/responseText 后触发 onload（模拟响应到达） */
  respond(status: number, body: string) {
    this.status = status;
    this.responseText = body;
    this.onload?.(new ProgressEvent("load"));
  }
}

/** POST /session-send（含受保护 /guarded）的调用（排除 -info 前缀）。
 *  同时认旧路径：零发送断言不得因生产回退旧路由而失效。 */
function sendCalls(): Array<Array<unknown>> {
  return fetchMock.mock.calls.filter((c: unknown[]) =>
    /\/session-send(?:\/guarded)?$/.test(String(c[0]))
  );
}

/** GET /session-queue（列表）调用数（列表带 ?session_id= 查询串，排除 jump/retract） */
function queueListCalls(): number {
  return fetchMock.mock.calls.filter((c: unknown[]) => {
    const u = String(c[0]);
    return /\/session-queue(?:\/guarded)?(?:\?|$)/.test(u);
  }).length;
}

/** POST /session-queue/jump|retract 调用数（D24：没有用户点击时必须恒 0） */
function queueActionResultCalls(): number {
  return fetchMock.mock.calls.filter((c: unknown[]) => {
    const u = String(c[0]);
    return u.includes("/session-queue/jump") || u.includes("/session-queue/retract");
  }).length;
}

/** POST /session-queue/jump 的调用（F03：确认/回执路径的次数与参数断言） */
function jumpCalls(): Array<Array<unknown>> {
  return fetchMock.mock.calls.filter((c: unknown[]) =>
    String(c[0]).includes("/session-queue/jump")
  );
}

/** POST /session-question/answer 的调用（丁T6：composer 转向 freeText 的出口） */
function answerCalls(): Array<Array<unknown>> {
  return fetchMock.mock.calls.filter((c: unknown[]) =>
    String(c[0]).includes("/session-question/answer")
  );
}

/** 可自由作答的问答载荷夹具（claude 已定案形态：answerable + freeText + 单题单选） */
function freeTextQuestionInfo(): NonNullable<Routes["questionInfo"]> {
  return {
    available: true,
    answerable: true,
    freeText: true,
    questions: [{ question: "构建产物放哪个目录？", multiSelect: false }],
  };
}

/** 放行 mock fetch 的 promise 链（若干轮微任务冲刷，足以走完 fetch→json→setState） */
async function flushAsync() {
  for (let i = 0; i < 6; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

describe("MessageComposer：发送与回执（W4）", () => {
  it("injectable=true：多行文本原样上行（body={sessionId,text}），回执「已送达终端」且输入清空", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "第一行\n第二行" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-delivered").then((el) => el.textContent)).toBe(
      "已送达终端"
    );
    // fetch body 契约：多行原样上行（归一在服务端，前端不动文本）
    expect(sendCalls()).toHaveLength(1);
    expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      text: "第一行\n第二行",
    });
    // 送达成功 → 输入清空
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
  });

  it("injectable=false：输入区禁用 + 展示 reason（send-disabled-reason）", async () => {
    installFetch();
    routes.info = sendInfo({
      injectable: false,
      reasonCode: "blackbox",
      reason: "WorkBuddy 黑盒会话无法注入",
    });
    render(<MessageComposer session={{ id: "sess-1" }} />);
    expect(
      await screen.findByTestId("send-disabled-reason").then((el) => el.textContent)
    ).toContain("WorkBuddy 黑盒会话无法注入");
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).disabled).toBe(true);
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
  });

  it("排队态：列表行「第1位」+ 立即发送/撤回；撤回成功（{ok:true}）→ 免复核直接收敛", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.queue = [];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "跑个长任务" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    // D8：排队呈现由列表行承担（单回执槽不再渲染 queued chip）
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-position-7").textContent).toContain("第1位");
    expect(screen.getByTestId("queue-jump").textContent).toContain("立即发送");
    expect(screen.getByTestId("queue-retract").textContent).toContain("撤回");
    // 撤回：服务端确认已撤（200 {ok:true}）→ 免复核直接收敛（评审必须1快路径）
    fireEvent.click(screen.getByTestId("queue-retract"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect(
      fetchMock.mock.calls.some((c: unknown[]) => String(c[0]).includes("/session-queue/retract"))
    ).toBe(true);
    // 挂载拉取 1 次 = 唯一的列表调用：{ok:true} 快路径不再拉队列复核（原锁保留）
    expect(queueListCalls()).toBe(1);
  });

  it("立即发送（插队）：按 itemId 点名直发，delivered 后行移除且回执转「已送达终端」", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "插队试试" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-jump"));
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    const jumpCall = fetchMock.mock.calls.find((c: unknown[]) =>
      String(c[0]).includes("/session-queue/jump")
    );
    expect(jumpCall).toBeTruthy();
    expect(JSON.parse(String((jumpCall![1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
      interruptConfirmed: false,
    });
    // 条目已出队：行即时移除（原 queued chip 收敛断言的列表等价）
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
  });

  it("立即发送：delivered 携带 releaseWarning → 显示复位警告 chip，且无可重试提示", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.jump = {
      status: "delivered",
      releaseWarning:
        "INJECT_ATTACH_RELEASE_FAILED: 已送达但终端控制台复位失败（0x00001234），附加态不确定——请人工核对终端",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "插队带警告" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-jump"));
    // 终态仍是「已送达」+ 独立警告 chip；页面不得出现「可重试」字样。
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    const warning = await screen.findByTestId("send-receipt-release-warning");
    expect(warning.textContent).toContain("请勿重复发送");
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(document.body.textContent ?? "").not.toContain("可重试");
  });

  it("插队 delivered：releaseWarning → 警告 chip 文案不称未确认且无重试入口", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.jump = {
      status: "delivered",
      releaseWarning: "INJECT_ATTACH_RELEASE_FAILED: 附加态不确定",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "警告文案分层" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-jump"));
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    const warn = await screen.findByTestId("send-receipt-release-warning");
    // delivered 侧警告：明确「已送达」，且提示勿重复；不得出现「可重试」
    expect(warn.textContent).toContain("已送达终端");
    expect(warn.textContent).toContain("请勿重复发送");
    expect(document.body.textContent ?? "").not.toContain("可重试");
  });

  it("插队 failed 带 writtenStage：显示「已进入终端队列」阶段，不压平成通用失败", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.jump = {
      status: "failed",
      error: "QUEUE_ESC_FAIL: Esc 直插失败",
      writtenStage: "enqueued",
      releaseWarning: "INJECT_ATTACH_RELEASE_FAILED: 附加态不确定",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "阶段失败" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-jump"));
    const failed = await screen.findByTestId("send-receipt-failed");
    expect(failed.textContent).toContain("已进入终端队列");
    expect(await screen.findByTestId("send-receipt-release-warning-failed")).toBeTruthy();
  });

  // ==== F03（2026-11-26 review 修复）：运行中插队先确认打断，未证实停止不发送 ====

  it("运行中立即发送：先出打断确认；取消 → 0 请求且行保留", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1", status: "processing" }} />);
    await screen.findByTestId("queue-row-7");

    fireEvent.click(screen.getByTestId("queue-jump"));
    const confirm = await screen.findByTestId("queue-jump-confirm");
    expect(confirm.textContent).toContain("将打断当前回合");
    expect(confirm.textContent).toContain("只有确认停止后才发送所选项");
    // 确认对话框在场时还没发任何请求
    expect(jumpCalls()).toHaveLength(0);

    fireEvent.click(screen.getByTestId("queue-jump-confirm-cancel"));
    expect(screen.queryByTestId("queue-jump-confirm")).toBeNull();
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect(jumpCalls()).toHaveLength(0);
    expect(queueActionResultCalls()).toBe(0);
  });

  it("运行中立即发送：确认后恰一次 jump 请求，delivered 才移除行", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1", status: "thinking" }} />);
    await screen.findByTestId("queue-row-7");

    fireEvent.click(screen.getByTestId("queue-jump"));
    await screen.findByTestId("queue-jump-confirm");
    fireEvent.click(screen.getByTestId("queue-jump-confirm-yes"));

    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    expect(jumpCalls()).toHaveLength(1);
    expect(JSON.parse(String((jumpCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
      // F03 repair③：只有确认框点确认才传 true
      interruptConfirmed: true,
    });
  });

  it.each(["kimi", "codex"])("%s CLI 忙态只核对空闲，不宣称可打断", async (agentType) => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "turn_snapshot_unavailable",
    };
    render(
      <MessageComposer session={{ id: "sess-1", agentType, form: "cli", status: "processing" }} />
    );
    const btn = await screen.findByTestId("queue-jump");
    expect(btn).toHaveTextContent("立即发送");
    expect(btn).toHaveAttribute("title", "空闲时立即发送");
    fireEvent.click(btn);
    await waitFor(() => expect(jumpCalls()).toHaveLength(1));
    expect(screen.queryByTestId("queue-jump-confirm")).toBeNull();
    expect(JSON.parse(String(jumpCalls()[0][1].body)).interruptConfirmed).toBe(false);
    expect(await screen.findByTestId("queue-held-reason-7")).toHaveTextContent("最新回合状态");
  });

  it("非运行态立即发送：不显示打断确认，直接一次请求", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");

    fireEvent.click(screen.getByTestId("queue-jump"));
    // 非运行态没有回合可打断：确认框不得出现
    expect(screen.queryByTestId("queue-jump-confirm")).toBeNull();
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect(jumpCalls()).toHaveLength(1);
    expect(JSON.parse(String((jumpCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
      interruptConfirmed: false,
    });
  });

  it("unavailable 回执（未证实回合已停）：行保留、显示原因、不自动重试也无第二次请求", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "stop_unconfirmed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");

    fireEvent.click(screen.getByTestId("queue-jump"));
    const receipt = await screen.findByTestId("send-receipt-unavailable");
    expect(receipt.textContent).toContain("无法确认当前回合已停止");
    expect(receipt.textContent).toContain("队列");
    // 行必须保留（未发送），且不得走 reconcile 复核（无第二次请求）
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    const listCallsBefore = queueListCalls();
    expect(jumpCalls()).toHaveLength(1);
    await flushAsync();
    expect(jumpCalls()).toHaveLength(1);
    expect(queueListCalls()).toBe(listCallsBefore);
    // 没有 failed 可重试回执（不诱导重试）
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
  });

  it.each([
    ["terminal_accessibility_required", "辅助功能权限"],
    ["terminal_write_unavailable", "终端焦点"],
  ])("空闲时保留消息不冒充运行回合 %s", async (reason, label) => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1, state: "held", reason })];
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "claude", form: "cli", status: "idle" }}
      />
    );
    expect(await screen.findByTestId("queue-held-reason-7")).toHaveTextContent(label);
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(screen.getByTestId("queue-jump")).toBeEnabled();
  });

  it("held 行：显示保留状态与原因，保留三钮；显式立即发送只发一次并按 false 请求", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1, state: "held", reason: "stop_unverifiable" })];
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");

    // held 状态 + 原因可见（中英 i18n 键已对齐）
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("held");
    expect(screen.getByTestId("queue-state-7").textContent).toBe("已保留，待手动处理");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain(
      "无法验证回合是否已停止"
    );
    // 三个入口都保留（用户可显式处理）
    expect(screen.getByTestId("queue-jump")).toBeTruthy();
    expect(screen.getByTestId("queue-edit")).toBeTruthy();
    expect(screen.getByTestId("queue-retract")).toBeTruthy();

    // 显式立即发送：非运行态无需确认，一次请求 + interruptConfirmed=false
    fireEvent.click(screen.getByTestId("queue-jump"));
    expect(screen.queryByTestId("queue-jump-confirm")).toBeNull();
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect(jumpCalls()).toHaveLength(1);
    expect(JSON.parse(String((jumpCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
      interruptConfirmed: false,
    });
  });

  it("强制 held 行：held_persist_failed 显示保留写入失败原因，且不自动重试", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "held", reason: "held_persist_failed" }),
    ];
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("held");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("保留状态写入失败");
    expect(screen.getByTestId("queue-jump")).toBeTruthy();
    expect(screen.getByTestId("queue-edit")).toBeTruthy();
    expect(screen.getByTestId("queue-retract")).toBeTruthy();
    await flushAsync();
    expect(jumpCalls()).toHaveLength(0);
  });

  it("sent_persist_failed 行：可能已发送，普通三钮禁用，仅提供只读核对", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "held", reason: "sent_persist_failed" }),
    ];
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("held");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("可能已发送");
    const jump = screen.getByTestId("queue-jump") as HTMLButtonElement;
    expect(jump.disabled).toBe(true);
    expect(jump.getAttribute("data-sent-persist-failed")).toBe("true");
    expect((screen.getByTestId("queue-edit") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("queue-recheck-7")).toBeTruthy();
    fireEvent.click(jump);
    await flushAsync();
    expect(jumpCalls()).toHaveLength(0);
  });

  it("unknown 行（R01 recovery）：显示「结果未知，待人工核对」状态与原因，普通三钮禁用，仅提供只读核对", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "unknown", reason: "sent_persist_failed" }),
    ];
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    // 状态必须如实标注「结果未知」（不是「待发送」，也不是普通 held）
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("unknown");
    expect(screen.getByTestId("queue-state-7").textContent).toContain("结果未知");
    // 原因：正文可能已发送 / 请先核对终端
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("可能已发送");
    const jump = screen.getByTestId("queue-jump") as HTMLButtonElement;
    expect(jump.disabled).toBe(true);
    expect(jump.getAttribute("data-sent-persist-failed")).toBe("true");
    expect((screen.getByTestId("queue-edit") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("queue-recheck-7")).toBeTruthy();
    fireEvent.click(jump);
    await flushAsync();
    expect(jumpCalls()).toHaveLength(0);
    const listBefore = queueListCalls();
    fireEvent.click(screen.getByTestId("queue-recheck-7"));
    await waitFor(() => expect(queueListCalls()).toBeGreaterThan(listBefore));
    expect(jumpCalls()).toHaveLength(0);
    expect(
      fetchMock.mock.calls.filter((c: unknown[]) => String(c[0]).includes("/session-queue/retract"))
    ).toHaveLength(0);
  });

  it("reserved 行（R01 占位）：显示「派发中」状态与原因，普通三钮禁用，仅提供只读核对", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "reserved", reason: "dispatch_reserved" }),
    ];
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("reserved");
    expect(screen.getByTestId("queue-state-7").textContent).toContain("派发中");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("正在派发");
    const jump = screen.getByTestId("queue-jump") as HTMLButtonElement;
    expect(jump.disabled).toBe(true);
    expect(jump.getAttribute("data-reserved")).toBe("true");
    // forwarded 否：dispatch_reserved 不是「可能已发送」，不得误标
    expect(jump.getAttribute("data-sent-persist-failed")).toBeNull();
    expect((screen.getByTestId("queue-edit") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("queue-recheck-7")).toBeTruthy();
    fireEvent.click(jump);
    await flushAsync();
    expect(jumpCalls()).toHaveLength(0);
  });

  it("unavailable(dispatch_reserved)：本地行按 reason 映射成 reserved，不写 held", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "dispatch_reserved",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-jump"));
    await screen.findByTestId("send-receipt-unavailable");
    // 状态必须按 reason 映射为 reserved（"一律写 held" 会把它显示成可重试）
    await waitFor(() =>
      expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("reserved")
    );
    expect(screen.getByTestId("queue-state-7").textContent).toContain("派发中");
    expect((screen.getByTestId("queue-jump") as HTMLButtonElement).disabled).toBe(true);
    expect(jumpCalls()).toHaveLength(1);
  });

  it("unavailable(sent_persist_failed)：本地行按 reason 映射成 unknown，不写 held", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "sent_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-jump"));
    await screen.findByTestId("send-receipt-unavailable");
    await waitFor(() =>
      expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("unknown")
    );
    expect((screen.getByTestId("queue-jump") as HTMLButtonElement).disabled).toBe(true);
  });

  it("/session-send 回 unavailable 且首次 GET 失败：仍持续轮询，恢复后行可见并可撤回/编辑", async () => {
    installFetch();
    routes.info = sendInfo();
    // 首次（挂载 + unavailable 后的重拉）都拿不到列表：queueReject 让 GET 抛错
    routes.queueReject = true;
    routes.send = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "reserve_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "你好" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-unavailable");
    // 此刻列表为空且拉取失败：行还看不到，但轮询必须已经启动
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    const callsWhileFailing = queueListCalls();

    // 恢复：后续轮询成功，行以 held（reserve_persist_failed）出现
    routes.queueReject = false;
    routes.queue = [
      queueItem({
        id: 7,
        position: 1,
        state: "held",
        reason: "reserve_persist_failed",
      }),
    ];
    // 3s 轮询一跳（vitest fake timers 未启，这里直接推进真实定时器）
    await vi.waitFor(
      () => {
        expect(queueListCalls()).toBeGreaterThan(callsWhileFailing);
      },
      { timeout: 8000 }
    );
    const row = await screen.findByTestId("queue-row-7", undefined, { timeout: 8000 });
    expect(row.getAttribute("data-state")).toBe("held");
    // 人工处置入口必须在（这是「保留」而非「失败终态」的关键区别）
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("queue-edit") as HTMLButtonElement).disabled).toBe(false);
  });

  it("双写失败（held_persist_failed）：列表原为空 + 主动 GET 失败 + 后续恢复 → 行最终可见可撤回/编辑", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = []; // 原为空
    routes.send = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "held_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "双写失败" } });

    // 主动 GET 失败（reserve+held 双写失败的形态：行仍在库里，但此刻拉不到）
    routes.queueReject = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    const receipt = await screen.findByTestId("send-receipt-unavailable");
    expect(receipt).toBeTruthy();
    // 关键：不得乐观造 pending 行
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    expect(screen.queryByTestId("send-receipt-queued")).toBeNull();

    // 恢复：周期轮询拿到 held 行
    routes.queueReject = false;
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "held", reason: "held_persist_failed" }),
    ];
    const row = await screen.findByTestId("queue-row-7", undefined, { timeout: 10000 });
    expect(row.getAttribute("data-state")).toBe("held");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("保留状态写入失败");
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("queue-edit") as HTMLButtonElement).disabled).toBe(false);
  }, 20000);

  it("unavailable 回执：主动 GET 已显示该行，首个轮询即消失 → 立即收敛 gone", async () => {
    installFetch();
    routes.info = sendInfo();
    // 主动 GET（send 回执后的即刻重拉）能拿到该行 → seen=true
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "held", reason: "held_persist_failed" }),
    ];
    routes.send = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "held_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "双写失败" } });

    // 发送后主动 GET 会显示该行；紧接着让它消失（他端撤回）
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-unavailable");
    await screen.findByTestId("queue-row-7", undefined, { timeout: 8000 });
    routes.queue = [];
    const gone = await screen.findByTestId("send-receipt-gone", undefined, { timeout: 8000 });
    expect(gone.textContent).toBeTruthy();
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
  }, 20000);

  it("unavailable 回执：从未见到条目时，空列表不得判离队（继续等，不落 gone）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [];
    routes.send = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "reserve_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "触发保留" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-unavailable");

    // 权威列表连续返回空（尚未覆盖到该条）：绝不能因此判「已离队」
    const before = queueListCalls();
    await vi.waitFor(
      () => {
        expect(queueListCalls()).toBeGreaterThan(before);
      },
      { timeout: 8000 }
    );
    expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
    expect(screen.getByTestId("send-receipt-unavailable")).toBeTruthy();
    // 轮询仍在跑（空列表不停止追踪）
    const afterFirstTick = queueListCalls();
    await vi.waitFor(
      () => {
        expect(queueListCalls()).toBeGreaterThan(afterFirstTick);
      },
      { timeout: 8000 }
    );
  }, 20000);

  it("unavailable 回执：已见到条目后被他端撤回 → 收敛为中性离队回执（不误判为未见过）", async () => {
    installFetch();
    routes.info = sendInfo();
    // 初始就有该行：保证「回执建立时它已在列表里」（= 已见到）
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.send = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "reserve_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");

    const input = screen.getByTestId("composer-input");
    fireEvent.change(input, { target: { value: "触发保留" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-unavailable");
    // 后端将该行保留 → 权威列表把它标成 held（本地据此更新，仍算「已见到」）
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "held", reason: "reserve_persist_failed" }),
    ];
    await screen.findByTestId("queue-held-reason-7", undefined, { timeout: 8000 });

    // 他端撤回：正常路径同为「列表已空 + 无该行」
    routes.queue = [];
    const gone = await screen.findByTestId("send-receipt-gone", undefined, { timeout: 8000 });
    expect(gone.textContent).toBeTruthy();
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
  }, 15000);

  it("/session-send 回 unavailable(reserve_persist_failed)：不造 pending 行，回执可见，行由权威列表补齐", async () => {
    installFetch();
    routes.info = sendInfo();
    // 发送被保留：后端行是 held，因此权威列表这也返回该行
    routes.queue = [
      queueItem({
        id: 7,
        position: 1,
        state: "held",
        reason: "reserve_persist_failed",
        content: "你好 [mobile 测试机]",
      }),
    ];
    routes.send = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      reason: "reserve_persist_failed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "你好" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-unavailable");
    // 关键：不得出现乐观的 pending 行（不得 upsert 一条 state=pending 的本地行）
    await waitFor(() => expect(screen.getByTestId("queue-row-7")).toBeTruthy());
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("held");
    expect(screen.queryByTestId("send-receipt-queued")).toBeNull();
    // 保留原因可见
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("派发占位写入失败");
  });

  it("reserve_persist_failed（R01 占位写入失败）：held 原因可见，仍可显式重试", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "held", reason: "reserve_persist_failed" }),
    ];
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain("派发占位写入失败");
    // 这是「未发送」，不是「可能已发送」——允许用户显式重试
    const jump = screen.getByTestId("queue-jump") as HTMLButtonElement;
    expect(jump.disabled).toBe(false);
    expect((screen.getByTestId("queue-edit") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(jump);
    await waitFor(() => expect(jumpCalls()).toHaveLength(1));
  });

  it("运行中确认 → unavailable(stop_unconfirmed)：body 含 interruptConfirmed=true、1 请求、行保留为 held 且显示原因", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    routes.jump = {
      status: "unavailable",
      itemId: 7,
      position: 1,
      // F03 repair round 2：确认后的实际可达回执 = 等停超时/未证实停止，
      // 不再是 interrupt_not_confirmed（后端未确认门在确认后不会触发）。
      reason: "stop_unconfirmed",
    };
    render(<MessageComposer session={{ id: "sess-1", status: "processing" }} />);
    await screen.findByTestId("queue-row-7");

    fireEvent.click(screen.getByTestId("queue-jump"));
    await screen.findByTestId("queue-jump-confirm");
    fireEvent.click(screen.getByTestId("queue-jump-confirm-yes"));

    const receipt = await screen.findByTestId("send-receipt-unavailable");
    expect(receipt.textContent).toContain("无法确认当前回合已停止");
    expect(jumpCalls()).toHaveLength(1);
    expect(JSON.parse(String((jumpCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
      interruptConfirmed: true,
    });
    // 行保留并翻成 held，原因可见
    expect(screen.getByTestId("queue-row-7").getAttribute("data-state")).toBe("held");
    expect(screen.getByTestId("queue-held-reason-7").textContent).toContain(
      "无法确认当前回合已停止"
    );
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    // 不自动重试、不额外复核请求
    const listBefore = queueListCalls();
    await flushAsync();
    expect(jumpCalls()).toHaveLength(1);
    expect(queueListCalls()).toBe(listBefore);
  });

  it("回车不触发发送（textarea 天然换行）；text.trim() 为空时发送按钮禁用", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    const sendBtn = screen.getByTestId("composer-send") as HTMLButtonElement;
    expect(sendBtn.disabled).toBe(true); // 初始空文案禁用
    fireEvent.change(input, { target: { value: "   " } });
    expect(sendBtn.disabled).toBe(true); // 纯空白仍禁用
    fireEvent.change(input, { target: { value: "第一行" } });
    expect(sendBtn.disabled).toBe(false);
    fireEvent.keyDown(input, { key: "Enter" });
    await flushAsync();
    expect(sendCalls()).toHaveLength(0); // 回车不发送
    expect(input.value).toBe("第一行"); // 输入保持
  });

  it("发送失败（failed 回执）：红 chip 带错误文案、输入保留，可重试转绿", async () =>
    withEn(async () => {
      installFetch();
      routes.info = sendInfo();
      routes.send = { status: "failed", error: "定位终端失败：tmux 会话不存在" };
      render(<MessageComposer session={{ id: "sess-1" }} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "再来一次" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      const chip = await screen.findByTestId("send-receipt-failed");
      expect(chip.textContent).toContain("Send failed");
      expect(chip.textContent).toContain("定位终端失败：tmux 会话不存在");
      // 失败不清空输入（保留原文供重试）
      expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("再来一次");
      // 重试 = 再按发送：修正路由后转 delivered
      routes.send = { status: "delivered" };
      fireEvent.click(screen.getByTestId("composer-send"));
      expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
      expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
      expect(sendCalls()).toHaveLength(2);
    }));

  it("网络层 ApiError（如 500）：错误文案可见且可重试", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.sendStatus = 500;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "你好" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const chip = await screen.findByTestId("send-receipt-failed");
    expect(chip.textContent).toContain("500");
    routes.sendStatus = undefined;
    routes.send = { status: "delivered" };
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
  });
});

describe("MessageComposer：普通队列未知投递", () => {
  function expectUnknownRow() {
    const row = screen.getByTestId("queue-row-7");
    expect(row).toHaveTextContent(/待核对|待核实|投递结果未知/);
    expect(row).not.toHaveTextContent(/排队中|第\s*\d+\s*位|可重试|已送达/);
    for (const id of ["queue-jump", "queue-edit", "queue-retract"]) {
      const button = within(row).queryByTestId(id);
      if (button) {
        expect(button).toBeDisabled();
        fireEvent.click(button);
      }
    }
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
    expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
  }

  it("发送返回 unknown 后按条目显示待核对，禁止队列动作且不自动重发", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.send = { status: "unknown", itemId: 7, error: "delivery_unknown" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "可能已投递" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expectUnknownRow();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expectUnknownRow();
    expect(sendCalls()).toHaveLength(1);
    expect(
      fetchMock.mock.calls.filter((c: unknown[]) =>
        /\/session-queue\/(jump|retract)/.test(String(c[0]))
      )
    ).toHaveLength(0);
  });

  it("插队返回 unknown 后，旧队列快照和空快照不能恢复操作或假称已离队", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.queue = [queueItem({ deliveryState: "ready" })];
    routes.jump = { status: "unknown", itemId: 7, error: "delivery_unknown" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync();
    fireEvent.click(screen.getByTestId("queue-jump"));
    await flushAsync();
    expectUnknownRow();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expectUnknownRow();
    routes.queue = [];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expectUnknownRow();
    expect(sendCalls()).toHaveLength(0);
    expect(
      fetchMock.mock.calls.filter((c: unknown[]) => String(c[0]).includes("/session-queue/jump"))
    ).toHaveLength(1);
    expect(
      fetchMock.mock.calls.filter((c: unknown[]) => String(c[0]).includes("/session-queue/retract"))
    ).toHaveLength(0);
    expect(queueListCalls()).toBeGreaterThan(1);
  });
});

describe("MessageComposer：普通队列异步隔离与保守恢复", () => {
  const ready = () => queueItem({ deliveryState: "ready" });
  const unknown = () => queueItem({ deliveryState: "unknown" });
  const actionCalls = () =>
    fetchMock.mock.calls.filter((c: unknown[]) =>
      /\/session-queue\/(jump|retract)/.test(String(c[0]))
    );
  const assertReadonly = () => {
    const row = screen.getByTestId("queue-row-7");
    expect(row).toHaveTextContent(/待核对|待核实|投递结果未知/);
    for (const id of ["queue-jump", "queue-edit", "queue-retract"]) {
      const button = within(row).queryByTestId(id);
      if (button) {
        expect(button).toBeDisabled();
        fireEvent.click(button);
      }
    }
  };

  it.each(["claude", "codex"] as const)(
    "所选 %s 卡片发送携带自身工具、会话和实例身份",
    async (agentType) => {
      installFetch();
      render(
        <MessageComposer
          session={{ id: "shared-sid", agentType, dshInstanceId: "instance-selected" }}
        />
      );
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "选中卡片的消息" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(sendCalls()).toHaveLength(1));
      const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
      expect(body).toMatchObject({
        sessionId: "shared-sid",
        instanceId: "instance-selected",
        agentType,
        text: "选中卡片的消息",
      });
    }
  );

  it.each([
    { name: "A 原生专用", policy: "native_only", nativeOwned: false, legacyAllowed: false },
    { name: "B1 原生已占有", policy: "legacy_compatible", nativeOwned: true, legacyAllowed: false },
  ] as const)("OpenCode $name 走原生面板且不调用旧发送", async (routing) => {
    installFetch();
    routes.info = sendInfo({
      interactionRoute: "opencode_native",
      openCodeRouting: {
        platform: "windows",
        policy: routing.policy,
        connection: "ready",
        nativeOwned: routing.nativeOwned,
        legacyAllowed: routing.legacyAllowed,
        reasonCode: null,
      },
    });
    render(
      <MessageComposer
        session={{ id: "shared-sid", agentType: "opencode", dshInstanceId: "instance-selected" }}
      />
    );
    await screen.findByTestId("opencode-native-panel");
    await flushAsync();
    expect(screen.queryByTestId("composer-input")).toBeNull();
    expect(sendCalls()).toHaveLength(0);
  });

  it("OpenCode B2 旧路径发送携带所选工具、会话和实例且不原生代投", async () => {
    installFetch();
    routes.info = sendInfo({
      routeState: "none",
      openCodeRouting: {
        platform: "windows",
        policy: "legacy_compatible",
        connection: "unavailable",
        nativeOwned: false,
        legacyAllowed: true,
        reasonCode: null,
      },
    });
    render(
      <MessageComposer
        session={{ id: "shared-sid", agentType: "opencode", dshInstanceId: "instance-selected" }}
      />
    );
    const input = await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("opencode-native-panel")).toBeNull();
    fireEvent.change(input, { target: { value: "选中卡片的消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
    expect(body).toMatchObject({
      sessionId: "shared-sid",
      instanceId: "instance-selected",
      agentType: "opencode",
      text: "选中卡片的消息",
    });
    expect(
      fetchMock.mock.calls.filter(
        ([url, init]) =>
          String(url).includes("/opencode/") && (init as RequestInit | undefined)?.method === "POST"
      )
    ).toHaveLength(0);
  });

  it.each([undefined, "future-tool"])("卡片类型 %s 不伪造已知工具", async (agentType) => {
    installFetch();
    render(<MessageComposer session={{ id: "shared-sid", agentType }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    if (agentType === undefined) {
      await screen.findByTestId("send-receipt-failed");
      expect(sendCalls()).toHaveLength(0);
      expect(input).toHaveValue("消息");
      return;
    }
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
    expect(["claude", "codex", "opencode"]).not.toContain(body.agentType);
    expect(body.agentType).toBe(agentType);
  });

  it("同 SID 切换工具后旧回执不污染新卡片及其发送目标", async () => {
    installFetch();
    routes.sendHang = true;
    const view = render(
      <MessageComposer
        session={{ id: "shared-sid", agentType: "claude", dshInstanceId: "instance-A" }}
      />
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "Claude 消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const releaseOld = releaseSend!;
    view.rerender(
      <MessageComposer
        session={{ id: "shared-sid", agentType: "codex", dshInstanceId: "instance-B" }}
      />
    );
    await flushAsync();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "Codex 草稿" } });
    await act(async () => {
      releaseOld(Response.json({ status: "unknown", itemId: 7, error: "delivery_unknown" }));
    });
    await flushAsync();
    expect(screen.getByTestId("composer-input")).toHaveValue("Codex 草稿");
    expect(screen.queryByTestId("send-receipt-unknown")).toBeNull();
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    routes.sendHang = false;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(2));
    const bodies = sendCalls().map((call) => JSON.parse(String((call[1] as RequestInit).body)));
    expect(bodies[0]).toMatchObject({
      sessionId: "shared-sid",
      agentType: "claude",
      instanceId: "instance-A",
      text: "Claude 消息",
    });
    expect(bodies[1]).toMatchObject({
      sessionId: "shared-sid",
      agentType: "codex",
      instanceId: "instance-B",
      text: "Codex 草稿",
    });
  });

  it.each([undefined, 0, Number.MAX_SAFE_INTEGER + 1])(
    "unknown 的无效 itemId %s 不能让原提交重投，但独立新消息可发送",
    async (itemId) => {
      installFetch();
      routes.send = { status: "unknown", itemId, error: "delivery_unknown" };
      render(<MessageComposer session={{ id: "sess-1" }} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "原提交" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("send-receipt-unknown");
      fireEvent.change(input, { target: { value: "原提交" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await flushAsync();
      expect(sendCalls()).toHaveLength(1);
      routes.send = { status: "delivered" };
      fireEvent.change(input, { target: { value: "独立新消息" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("send-receipt-delivered");
      expect(sendCalls()).toHaveLength(2);
      expect(JSON.parse(String((sendCalls()[1][1] as RequestInit).body))).toMatchObject({
        sessionId: "sess-1",
        text: "独立新消息",
      });
    }
  );

  it.each([undefined, "invalid", null])("GET 条目状态 %s 不提供操作授权", async (state) => {
    installFetch();
    routes.queue = [{ ...ready(), deliveryState: state } as QueueItemView];
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "future-tool" }}
        expectedHostId={DEFAULT_TEST_HOST_ID}
      />
    );
    await screen.findByTestId("queue-row-7");
    assertReadonly();
    expect(actionCalls()).toHaveLength(0);
  });

  it("重新挂载从服务端 GET 的 unknown 恢复只读", async () => {
    installFetch();
    routes.queue = [unknown()];
    const view = render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-7");
    assertReadonly();
    view.unmount();
    const before = queueListCalls();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-7");
    expect(queueListCalls()).toBeGreaterThan(before);
    assertReadonly();
    expect(actionCalls()).toHaveLength(0);
  });

  it.each(["windowIdentity", "dshInstanceId"] as const)(
    "同会话 %s 切换后旧发送回执不污染新目标",
    async (field) => {
      installFetch();
      routes.sendHang = true;
      const view = render(<MessageComposer session={{ id: "same", [field]: "identity-A" }} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "旧身份正文" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(sendCalls()).toHaveLength(1));
      view.rerender(<MessageComposer session={{ id: "same", [field]: "identity-B" }} />);
      await flushAsync();
      fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "新身份草稿" } });
      await act(async () => {
        releaseSend!(Response.json({ status: "unknown", itemId: 7, error: "delivery_unknown" }));
      });
      await flushAsync();
      expect(screen.getByTestId("composer-input")).toHaveValue("新身份草稿");
      expect(screen.queryByTestId("queue-row-7")).toBeNull();
      expect(screen.queryByTestId("send-receipt-unknown")).toBeNull();
      expect(sendCalls()).toHaveLength(1);
    }
  );

  it.each(["success", "404"] as const)(
    "修改在途时 GET 获知 unknown，迟到撤回 %s 不回填或假称离队",
    async (outcome) => {
      vi.useFakeTimers();
      installFetch();
      routes.queue = [ready()];
      let resolveAction!: (response: Response) => void;
      routes.queueAction = () =>
        new Promise<Response>((resolve) => {
          resolveAction = resolve;
        });
      render(<MessageComposer session={{ id: "sess-1" }} />);
      await flushAsync();
      fireEvent.click(screen.getByTestId("queue-edit"));
      await flushAsync();
      expect(actionCalls()).toHaveLength(1);
      routes.queue = [unknown()];
      await act(async () => {
        await vi.advanceTimersByTimeAsync(3000);
      });
      assertReadonly();
      await act(async () => {
        resolveAction(
          outcome === "success" ? Response.json({ ok: true }) : new Response("{}", { status: 404 })
        );
      });
      await flushAsync();
      assertReadonly();
      expect(screen.getByTestId("composer-input")).toHaveValue("");
      expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
      expect(actionCalls()).toHaveLength(1);
    }
  );

  it.each([
    ["send", false],
    ["jump", false],
    ["edit", false],
    ["retract", false],
    ["send", true],
    ["jump", true],
    ["edit", true],
    ["retract", true],
  ] as const)("%s 迟到响应不能污染新目标（返回同 ID：%s）", async (operation, returnToA) => {
    installFetch();
    routes.queue = [ready()];
    routes.sendHang = true;
    let resolveAction!: (response: Response) => void;
    routes.queueAction = () =>
      new Promise<Response>((resolve) => {
        resolveAction = resolve;
      });
    const view = render(<MessageComposer session={{ id: "session-A" }} />);
    await screen.findByTestId("queue-row-7");
    if (operation === "send") {
      fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "A 的正文" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(sendCalls()).toHaveLength(1));
      expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toMatchObject({
        sessionId: "session-A",
        text: "A 的正文",
      });
    } else {
      fireEvent.click(screen.getByTestId(`queue-${operation}`));
      await waitFor(() => expect(actionCalls()).toHaveLength(1));
      expect(JSON.parse(String((actionCalls()[0][1] as RequestInit).body))).toMatchObject({
        sessionId: "session-A",
        itemId: 7,
      });
    }
    routes.queue = [];
    view.rerender(<MessageComposer session={{ id: "session-B" }} />);
    await flushAsync();
    // A→B→A 验证相同会话 ID 的新代际也不能接纳旧结果。
    if (returnToA) {
      view.rerender(<MessageComposer session={{ id: "session-A" }} />);
      await flushAsync();
    }
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "新代际草稿" } });
    await act(async () => {
      const response =
        operation === "retract"
          ? new Response("{}", { status: 404 })
          : operation === "edit"
            ? Response.json({ ok: true })
            : Response.json({ status: "unknown", itemId: 7, error: "delivery_unknown" });
      if (operation === "send") releaseSend!(response);
      else resolveAction(response);
    });
    await flushAsync();
    expect(screen.getByTestId("composer-input")).toHaveValue("新代际草稿");
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    expect(screen.queryByTestId("send-receipt-unknown")).toBeNull();
    expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
    expect(sendCalls()).toHaveLength(operation === "send" ? 1 : 0);
    expect(actionCalls()).toHaveLength(operation === "send" ? 0 : 1);
  });
});

describe("普通发送与异步目标隔离回归", () => {
  it("A 结果未知后，审批阻止 B 不得解除 A 的防重投", async () => {
    installFetch();
    routes.sendHang = true;
    const view = render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "消息 A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    await act(async () =>
      releaseSend!(Response.json({ status: "unknown", error: "delivery_unknown" }))
    );
    await screen.findByTestId("send-receipt-unknown");
    routes.sendHang = false;
    routes.approveOptions = { available: true };
    // 重新触发探针，保留同一组件的未决动作。
    view.rerender(<MessageComposer session={{ id: "sess-1" }} />);
    fireEvent.change(input, { target: { value: "消息 B" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-blocked");
    expect(sendCalls()).toHaveLength(1);
    routes.approveOptions = { available: false };
    fireEvent.change(input, { target: { value: "消息 A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendCalls()).toHaveLength(1);
    expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toMatchObject({
      sessionId: "sess-1",
      text: "消息 A",
    });
  });

  it.each(["切换", "返回同一目标", "卸载"] as const)(
    "自由作答期间普通输入框不代答，%s后不能写入父级草稿或新回执",
    async (transition) => {
      installFetch();
      routes.questionInfo = freeTextQuestionInfo();
      const setter = vi.fn();
      const view = render(
        <MessageComposer
          session={{ id: "session-A", windowIdentity: "one" }}
          draftText="A 的回答"
          onDraftTextChange={setter}
        />
      );
      await screen.findByTestId("composer-card-presence");
      fireEvent.click(screen.getByTestId("composer-send"));
      expect(screen.getByTestId("composer-send")).toBeDisabled();
      expect(answerCalls()).toHaveLength(0);
      expect(sendCalls()).toHaveLength(0);
      if (transition === "卸载") view.unmount();
      else {
        view.rerender(
          <MessageComposer
            session={{ id: "session-B", windowIdentity: "two" }}
            draftText="新草稿"
            onDraftTextChange={setter}
          />
        );
        if (transition === "返回同一目标")
          view.rerender(
            <MessageComposer
              session={{ id: "session-A", windowIdentity: "one" }}
              draftText="新草稿"
              onDraftTextChange={setter}
            />
          );
      }
      setter.mockClear();
      await flushAsync();
      expect(setter).not.toHaveBeenCalled();
      if (transition !== "卸载") {
        expect(screen.getByTestId("composer-input")).toHaveValue("新草稿");
        expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
      }
      expect(answerCalls()).toHaveLength(0);
      expect(sendCalls()).toHaveLength(0);
    }
  );

  it("旧目标附件上传完成后不继续上传第二个文件或污染新草稿", async () => {
    installFetch();
    routes.attachHang = true;
    const before = attachOpens.length;
    const view = render(<MessageComposer session={{ id: "session-A" }} />);
    await screen.findByTestId("composer-input");
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [new File(["a"], "a.txt"), new File(["b"], "b.txt")] },
    });
    await waitFor(() => expect(attachOpens.length - before).toBe(1));
    const oldXhr = pendingAttachXhr!;
    expect(attachOpens[before]).toContain("session-A");
    view.rerender(<MessageComposer session={{ id: "session-B" }} />);
    await flushAsync();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "B 草稿" } });
    await act(async () => {
      oldXhr.upload.onprogress?.(new ProgressEvent("progress", { loaded: 1, total: 2 }));
      oldXhr.respond(200, JSON.stringify({ path: "/old/a.txt", size: 1 }));
    });
    await flushAsync();
    expect(attachOpens.length - before).toBe(1);
    expect(screen.getByTestId("composer-input")).toHaveValue("B 草稿");
    expect(screen.queryByText("a.txt")).toBeNull();
    expect(screen.queryByTestId(/^attach-progress-/)).toBeNull();
    expect(sendCalls()).toHaveLength(0);
  });

  it("对账 A 的列表发现 B 未知时立即清除 B 的编辑正文并禁用操作", async () => {
    installFetch();
    routes.queue = [
      queueItem({ id: 7, content: "消息 A", deliveryState: "ready" }),
      queueItem({ id: 8, content: "消息 B", deliveryState: "ready" }),
    ];
    let rejectA!: (error: Error) => void;
    routes.queueAction = (_kind, init) => {
      const body = JSON.parse(String(init?.body)) as { itemId: number };
      if (body.itemId === 7)
        return new Promise<Response>((_, reject) => {
          rejectA = reject;
        });
      return Promise.resolve(Response.json({ ok: true }));
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-8");
    fireEvent.click(within(screen.getByTestId("queue-row-8")).getByTestId("queue-edit"));
    await waitFor(() => expect(screen.getByTestId("composer-input")).toHaveValue("消息 B"));
    // B 已撤回并回填，等待共享 busy 释放后才能发起 A 的操作。
    await waitFor(() =>
      expect(within(screen.getByTestId("queue-row-7")).getByTestId("queue-retract")).toBeEnabled()
    );
    fireEvent.click(within(screen.getByTestId("queue-row-7")).getByTestId("queue-retract"));
    await waitFor(() => expect(rejectA).toBeDefined());
    // 模拟并发或迟到快照：A 对账的 GET 在 B 成功撤回后仍返回 B unknown。
    routes.queueHang = true;
    await act(async () => rejectA(new TypeError("对账 A")));
    await waitFor(() => expect(releaseQueue).not.toBeNull());
    await act(async () =>
      releaseQueue!(
        Response.json({
          hostId: DEFAULT_TEST_HOST_ID,
          items: [
            queueItem({ id: 7, content: "消息 A", deliveryState: "ready" }),
            queueItem({ id: 8, content: "消息 B", deliveryState: "unknown" }),
          ],
        })
      )
    );
    await waitFor(() =>
      expect(screen.getByTestId("queue-row-8")).toHaveTextContent(/待核对|待核实|投递结果未知/)
    );
    expect(screen.getByTestId("composer-input")).not.toHaveValue("消息 B");
    for (const button of within(screen.getByTestId("queue-row-8")).queryAllByRole("button"))
      expect(button).toBeDisabled();
    expect(sendCalls()).toHaveLength(0);
    const calls = fetchMock.mock.calls.filter((call: unknown[]) =>
      /\/session-queue\/(jump|retract)/.test(String(call[0]))
    );
    expect(calls).toHaveLength(2);
    expect(
      calls.map((call: unknown[]) => JSON.parse(String((call[1] as RequestInit).body)).itemId)
    ).toEqual([8, 7]);
  });

  // 待接线：需产品提供显式新动作入口及后端持久化作用域/幂等契约。
  it.todo("同正文的新独立动作须显式确认，并使用不同动作身份");
  it.todo("重挂或存储丢失后，未决提交必须由后端持久幂等保护，不能假称安全");
  it.todo("重新进入候选、预览 token 和路由版本在目标代际变化及卸载后不能提交或生效");
});

describe("MessageComposer：T04 DSH 账本回执", () => {
  const targetA = { hostId: "instance-A", epoch: 1, sessionId: "session-dsh" };
  const instanceA = { id: targetA.sessionId, dshInstanceId: targetA.hostId };
  const accepted = /DSH 已受理/;
  const succeeded = /已进入 DSH 会话/;
  const unverified = /待核实/;

  function receipt(actionId: string, state: DshActionReceipt["state"]): DshActionReceipt {
    return {
      actionId,
      state,
      nativeId: state === "queued" ? null : actionId,
      reasonCode: null,
    };
  }

  function installDsh() {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    const queries: Array<{
      actionId: string;
      method: string;
      signal: AbortSignal | null | undefined;
      resolve: (response: Response) => void;
      reject: (error: Error) => void;
    }> = [];
    // 故意不随 AbortSignal 自动拒绝：测试仍可放行已取消的旧响应，验证 UI 的过期保护。
    routes.dshAction = (actionId, init) =>
      new Promise<Response>((resolve, reject) => {
        queries.push({
          actionId,
          method: init?.method ?? "GET",
          signal: init?.signal,
          resolve,
          reject,
        });
      });
    return queries;
  }

  async function advance(ms: number) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  }

  async function submitDsh(text: string) {
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: text } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    const body = JSON.parse(String((sendCalls().at(-1)?.[1] as RequestInit)?.body)) as {
      actionId: string;
      text: string;
    };
    expect(body.text).toBe(text);
    expect(body.actionId).toBeTruthy();
    return body.actionId;
  }

  async function sendDsh(state: "queued" | "accepted", text = "同一句话") {
    routes.dshSend = (actionId) => receipt(actionId, state);
    return submitDsh(text);
  }

  async function reply(
    query: ReturnType<typeof installDsh>[number],
    state: "accepted" | "succeeded",
    target = targetA
  ) {
    await act(async () => {
      query.resolve(
        Response.json({
          receipt: receipt(query.actionId, state),
          target,
          updatedAtMs: Date.now(),
          evidence:
            state === "succeeded"
              ? {
                  operation: "send",
                  nativeId: query.actionId,
                  epoch: target.epoch,
                  effectKind: "message",
                }
              : null,
        })
      );
    });
  }

  function postCount() {
    return fetchMock.mock.calls.filter((call) => (call[1] as RequestInit)?.method === "POST")
      .length;
  }

  beforeEach(() => {
    sessionStorage.clear();
  });

  it("按动作 GET 推进排队、受理和宿主确认；DSH 成功仅保留 3 秒", async () => {
    const queries = installDsh();
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const actionId = await sendDsh("queued");
    expect(screen.getByText(/排队中/)).toBeTruthy();
    expect(screen.queryByText(succeeded)).toBeNull();

    await advance(999);
    expect(queries).toHaveLength(0);
    await advance(1);
    expect(queries).toMatchObject([{ actionId, method: "GET" }]);
    await reply(queries[0], "accepted");
    expect(screen.getByText(accepted)).toBeTruthy();
    expect(screen.queryByText(succeeded)).toBeNull();

    await advance(5_000);
    expect(queries).toMatchObject([
      { actionId, method: "GET" },
      { actionId, method: "GET" },
    ]);
    await reply(queries[1], "succeeded");
    expect(screen.getByText(succeeded)).toBeTruthy();
    expect(screen.queryByText(accepted)).toBeNull();
    expect(screen.queryByText("已送达终端")).toBeNull();
    await advance(2_999);
    expect(screen.getByText(succeeded)).toBeTruthy();
    await advance(1);
    expect(screen.queryByText(succeeded)).toBeNull();
    await advance(5_000);
    expect(queries).toHaveLength(2);
    expect(postCount()).toBe(1);
  });

  it("先发动作的迟到成功独立显示 3 秒，不盖掉同正文后发动作的受理态", async () => {
    const queries = installDsh();
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const first = await sendDsh("queued");
    await advance(1_000); // 第一笔查询已发出，在第二笔发送后才返回。
    expect(queries).toMatchObject([{ actionId: first, method: "GET" }]);
    const second = await sendDsh("accepted");
    expect(first).not.toBe(second);
    await advance(1_000);
    expect(queries).toMatchObject([
      { actionId: first, method: "GET" },
      { actionId: second, method: "GET" },
    ]);
    expect(screen.getByText(accepted)).toBeTruthy();

    await reply(queries[0], "succeeded");
    expect(screen.getByText(succeeded)).toBeVisible();
    expect(screen.getByText(accepted)).toBeVisible();
    await advance(2_999);
    expect(screen.getByText(succeeded)).toBeVisible();
    await advance(1);
    expect(screen.queryByText(succeeded)).toBeNull();
    expect(screen.getByText(accepted)).toBeVisible();

    await reply(queries[1], "succeeded");
    expect(screen.queryByText(accepted)).toBeNull();
    expect(screen.getByText(succeeded)).toBeVisible();
    expect(postCount()).toBe(2);
  });

  it("身份未核实的重复 POST 不采信旧成功，即使查询回执与动作 ID 和目标吻合", async () => {
    const queries = installDsh();
    routes.dshDuplicate = true;
    routes.dshSend = (actionId) => ({
      ...receipt(actionId, "succeeded"),
      reasonCode: "identity_unverified",
    });
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const draft = "这条消息与旧动作的载荷未能核实";
    const actionId = await submitDsh(draft);
    expect(screen.getByText(unverified)).toBeVisible();
    expect(screen.queryByText(succeeded)).toBeNull();

    await advance(5_000);
    // 可以从一开始就禁查；若发了 GET，旧账本会给出看似完整的成功证据。
    for (const query of queries) {
      expect(query).toMatchObject({ actionId, method: "GET" });
      await reply(query, "succeeded");
    }
    expect(screen.queryByText(succeeded)).toBeNull();
    expect(screen.getByText(unverified)).toBeVisible();
    expect(screen.getByTestId("composer-input")).toHaveValue(draft);
    expect(postCount()).toBe(1);
  });

  it.each(["挂起", "丢响应"] as const)(
    "身份未核实后手动同 ID 重试%s，不恢复查询资格或显示旧成功",
    async (failure) => {
      const queries = installDsh();
      routes.dshDuplicate = true;
      routes.dshSend = (actionId) => ({
        ...receipt(actionId, "succeeded"),
        reasonCode: "identity_unverified",
      });
      render(<MessageComposer session={instanceA} />);
      await flushAsync();
      const draft = "同文重试仍不能确认旧动作的身份";
      const actionId = await submitDsh(draft);
      expect(screen.getByText(unverified)).toBeVisible();

      if (failure === "挂起") routes.sendHang = true;
      else {
        routes.dshSend = () => {
          throw new TypeError("connection lost on same-ID retry");
        };
      }
      expect(await submitDsh(draft)).toBe(actionId);
      expect(postCount()).toBe(2);
      if (failure === "挂起") await advance(30_000);
      await advance(1_000);

      // 若错误地恢复了查账，返回与目标、动作 ID 均吻合的旧成功证据。
      for (const query of queries) await reply(query, "succeeded");
      expect(screen.queryByText(succeeded)).toBeNull();
      expect(queries).toHaveLength(0);
      expect(screen.getByText(unverified)).toBeVisible();
      expect(screen.getByTestId("composer-input")).toHaveValue(draft);
      expect(postCount()).toBe(2);
    }
  );

  it("拒绝 actionId 不匹配的 DSH POST 成功回执，保留原草稿和重试锚", async () => {
    const queries = installDsh();
    // 故意模拟串回执：只有这个负例不回显 POST 的 actionId。
    const wrongId = "0f000000-0000-4000-8000-000000000001";
    routes.dshSend = () => receipt(wrongId, "succeeded");
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const draft = "不采信其他动作的成功回执";
    const originalId = await submitDsh(draft);
    expect(originalId).not.toBe(wrongId);
    expect(screen.queryByText(succeeded)).toBeNull();
    expect(screen.getByText(unverified)).toBeVisible();
    expect(screen.getByTestId("composer-input")).toHaveValue(draft);
    await advance(1_000);
    expect(queries).toMatchObject([{ actionId: originalId, method: "GET" }]);
    expect(postCount()).toBe(1);

    routes.dshDuplicate = true;
    routes.dshSend = (actionId) => receipt(actionId, "accepted");
    expect(await submitDsh(draft)).toBe(originalId);
    expect(postCount()).toBe(2);
    expect(screen.getByText(accepted)).toBeVisible();
  });

  it("DSH POST 丢响应保持中性，沿提交生成的 ID 查原动作，不自动再 POST", async () => {
    const queries = installDsh();
    routes.dshSend = () => {
      throw new TypeError("connection lost after sending POST");
    };
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const draft = "响应丢失前可能已送达";
    const actionId = await submitDsh(draft);
    expect(screen.getByTestId("composer-input")).toHaveValue(draft);
    expect(screen.getByText(unverified)).toBeVisible();
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByText(succeeded)).toBeNull();

    await advance(1_000);
    expect(queries).toMatchObject([{ actionId, method: "GET" }]);
    await reply(queries[0], "succeeded");
    expect(screen.getByText(succeeded)).toBeVisible();
    expect(screen.queryByText(unverified)).toBeNull();
    await advance(30_000);
    expect(postCount()).toBe(1);
  });

  it("DSH POST 尚未返回时刷新同一目标，1 秒后只查原动作，不重发", async () => {
    const queries = installDsh();
    routes.sendHang = true;
    const original = render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const actionId = await submitDsh("请求已发出，响应尚未到达");
    expect(screen.getByTestId("send-receipt-delivering")).toBeVisible();
    expect(postCount()).toBe(1);
    original.unmount();

    // 模拟同一标签页刷新：不放行 POST，也不预填会话存储。
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    await advance(999);
    expect(queries).toHaveLength(0);
    await advance(1);
    expect(queries).toMatchObject([{ actionId, method: "GET" }]);
    await reply(queries[0], "succeeded");
    expect(screen.getByText(succeeded)).toBeVisible();
    expect(postCount()).toBe(1);
  });

  it("DSH POST 挂起 30 秒后显示待核实，只查原动作而不自动重发", async () => {
    const queries = installDsh();
    routes.sendHang = true;
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const draft = "未收到响应，先核对是否送达";
    const actionId = await submitDsh(draft);
    await advance(29_999);
    expect(screen.getByTestId("send-receipt-delivering")).toBeVisible();

    await advance(1);
    expect(screen.getByText(unverified)).toBeVisible();
    expect(screen.queryByTestId("send-receipt-delivering")).toBeNull();
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByText(succeeded)).toBeNull();
    expect(screen.getByTestId("composer-input")).toHaveValue(draft);

    await advance(1_000);
    expect(queries).toMatchObject([{ actionId, method: "GET" }]);
    await reply(queries[0], "succeeded");
    expect(screen.getByText(succeeded)).toBeVisible();
    expect(postCount()).toBe(1);
  });

  it.each([
    ["实例", { id: "session-dsh", dshInstanceId: "instance-B" }],
    ["会话", { id: "session-other", dshInstanceId: "instance-A" }],
  ] as const)("切换%s取消旧查询；即使响应随后到达也不显示旧成功", async (_scope, next) => {
    const queries = installDsh();
    const view = render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const oldId = await sendDsh("accepted");
    await advance(1_000);
    expect(queries).toMatchObject([{ actionId: oldId, method: "GET" }]);

    view.rerender(<MessageComposer key={next.id} session={next} />);
    await flushAsync();
    // 换会话后新 composer 必须真的挂载就绪——否则「旧成功不落到新会话」是空 DOM 上的
    // 虚假通过（本夹具此前无 key，currentTargetIdentityRef 停在旧 id，sess-info 被作废）。
    expect(screen.getByTestId("composer-input")).toBeTruthy();
    expect(queries[0].signal?.aborted).toBe(true);
    await reply(queries[0], "succeeded");
    expect(screen.queryByText(succeeded)).toBeNull();
    await advance(5_000);
    expect(queries).toHaveLength(1);
    expect(postCount()).toBe(1);
  });

  it("查账断网或挂起最多消耗 30 秒前台窗口，回到前台只续查而不重发", async () => {
    const queries = installDsh();
    let visibility: DocumentVisibilityState = "visible";
    const visibilityState = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);
    const hidden = vi
      .spyOn(document, "hidden", "get")
      .mockImplementation(() => visibility === "hidden");
    try {
      render(<MessageComposer session={instanceA} />);
      await flushAsync();
      const actionId = await sendDsh("accepted");
      await advance(1_000);
      expect(queries).toMatchObject([{ actionId, method: "GET" }]);
      await act(async () => queries[0].reject(new TypeError("network unavailable")));
      expect(screen.getByText(unverified)).toBeTruthy();
      expect(screen.queryByText(succeeded)).toBeNull();
      expect(screen.queryByTestId("send-receipt-failed")).toBeNull();

      await advance(29_000); // 下一次 GET 挂起；前台窗口仍须结束。
      expect(queries.length).toBeGreaterThan(1);
      const countAtDeadline = queries.length;
      expect(queries.at(-1)?.signal?.aborted).toBe(true);
      await advance(10_000);
      expect(queries).toHaveLength(countAtDeadline);
      expect(screen.getByText(unverified)).toBeTruthy();
      expect(postCount()).toBe(1);

      visibility = "hidden";
      fireEvent(document, new Event("visibilitychange"));
      visibility = "visible";
      fireEvent(document, new Event("visibilitychange"));
      await advance(1_000);
      expect(queries.slice(countAtDeadline)).toMatchObject([{ actionId, method: "GET" }]);
      await reply(queries[countAtDeadline], "succeeded");
      expect(screen.getByText(succeeded)).toBeTruthy();
      expect(postCount()).toBe(1);
    } finally {
      visibilityState.mockRestore();
      hidden.mockRestore();
    }
  });

  it("刷新同一目标补查未决动作，读到宿主结果但不重发", async () => {
    const queries = installDsh();
    const original = render(<MessageComposer session={instanceA} />);
    await flushAsync();
    const actionId = await sendDsh("accepted");
    original.unmount();

    // 重挂组件保留标签页会话存储，不预填实现专用键。
    render(<MessageComposer session={instanceA} />);
    await flushAsync();
    await advance(1_000);
    expect(queries).toMatchObject([{ actionId, method: "GET" }]);
    await reply(queries[0], "succeeded");
    expect(screen.getByText(succeeded)).toBeTruthy();
    expect(postCount()).toBe(1);
  });

  it("普通终端投递继续显示原回执，不查询 DSH 账本", async () => {
    const queries = installDsh();
    routes.info = sendInfo();
    render(<MessageComposer session={{ id: "terminal-session" }} />);
    await flushAsync();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "普通终端" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(screen.getByText("已送达终端")).toBeTruthy();
    await advance(30_000);
    expect(queries).toHaveLength(0);
    expect(postCount()).toBe(1);
  });
});

describe("MessageComposer：排队轮询（3s 定时器，unmount 清理）", () => {
  it("排队态 3s 轮询刷新队位；条目从队列消失则行收敛；卸载后停止轮询", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.queue = [queueItem({ id: 7, position: 2, deliveryState: "ready" })];
    const { unmount } = render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync(); // send-info + 挂载队列拉取落地（D8：此时已有 id7 行，队位 2）
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "长任务" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync(); // send → queued（行乐观 upsert 为发送响应的队位 1）
    expect(screen.getByTestId("queue-position-7").textContent).toContain("第1位");
    // 挂载拉取 1 次；尚未到轮询点（原断言 0 的等价口径——挂载拉取计入）
    expect(queueListCalls()).toBe(1);
    // 3s 轮询一次：队位已前移（队首被 flush）→ 行更新为 第2位
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(queueListCalls()).toBe(2);
    expect(screen.getByTestId("queue-position-7").textContent).toContain("第2位");
    // 条目消失（已被 flush 送达/他端撤回）→ 行随权威列表收敛
    routes.queue = [];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    // 卸载后定时器清理：不再轮询
    unmount();
    const before = queueListCalls();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(queueListCalls()).toBe(before);
  });
});

// ==== D24（T13-T，2026-11-26）：通用队列逐项状态 + 绝不自动派发 ====
describe("MessageComposer：D23 队列逐项状态与无自动派发", () => {
  it("逐条呈现「待发送」状态；3s 轮询 9 秒只读列表，绝不自动发送/插队/撤回", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1 }),
      queueItem({ id: 8, position: 2, content: "第二条 [mobile 测试机]" }),
    ];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync();

    // 挂载拉取后两行都在：逐项状态 = 待发送（行 data-state + 可见状态词）
    for (const id of [7, 8]) {
      expect(screen.getByTestId(`queue-row-${id}`).getAttribute("data-state")).toBe("pending");
      expect(screen.getByTestId(`queue-state-${id}`).getAttribute("data-state")).toBe("pending");
      expect(screen.getByTestId(`queue-state-${id}`).textContent).toBe("待发送");
    }
    // 挂载/首帧没有任何派发动作
    expect(sendCalls()).toHaveLength(0);
    expect(queueActionResultCalls()).toBe(0);

    // 3 个轮询周期（3s × 3）：只发生 GET /session-queue，绝无 POST 派发/撤回
    const listBefore = queueListCalls();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(queueListCalls()).toBe(listBefore + 3);
    expect(queueActionResultCalls()).toBe(0);
    expect(sendCalls()).toHaveLength(0);
    // 队列行与逐项状态保持（浏览器不擅自派发下一条）
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect(screen.getByTestId("queue-row-8")).toBeTruthy();
    expect(screen.getByTestId("queue-state-8").textContent).toBe("待发送");
  });

  it("逐项动作只作用于所点条目：插队送达后另一条保持待发，不串联派发下一条", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1 }),
      queueItem({ id: 8, position: 2, content: "第二条 [mobile 测试机]" }),
    ];
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync();
    await screen.findByTestId("queue-row-7");

    // 两个条目各自一个「立即发送」按钮：点第一条
    const jumps = screen.getAllByTestId("queue-jump");
    expect(jumps).toHaveLength(2);
    fireEvent.click(jumps[0]);
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());

    // 只发一次 jump，目标恰是 itemId=7；没有对第 8 条的自动/连锁动作
    const jumpReqs = fetchMock.mock.calls.filter((c: unknown[]) =>
      String(c[0]).includes("/session-queue/jump")
    );
    expect(jumpReqs).toHaveLength(1);
    expect(JSON.parse(String((jumpReqs[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
      interruptConfirmed: false,
    });
    expect(queueActionResultCalls()).toBe(1);
    expect(sendCalls()).toHaveLength(0);
    expect(screen.getByTestId("queue-row-8")).toBeTruthy();
    expect(screen.getByTestId("queue-state-8").textContent).toBe("待发送");
  });

  it("仅浏览器离线（队列轮询网络失败）：不触发任何派发/撤回/发送，既有行保留为待发送", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync();
    // fake timers 下不用 findBy（waitFor 依赖真实定时器）：挂载拉取落地后直接断言
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();

    // 断网：之后每次队列拉取都 reject（组件应静默保留下一次自愈）
    routes.queueReject = true;
    const listBefore = queueListCalls();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(queueListCalls()).toBe(listBefore + 3); // 轮询仍在尝试（如实重试）
    expect(queueActionResultCalls()).toBe(0); // 但绝不自动派发/撤回
    expect(sendCalls()).toHaveLength(0);
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect(screen.getByTestId("queue-state-7").textContent).toBe("待发送");
  });
});

// ==== M9R 注入加固前端对齐（P2-7 对账恢复 / 灰3 投递中 chip / P2-10 补锁）====
describe("MessageComposer：M9R 注入加固（P2-7 / 灰3 / P2-10）", () => {
  it("jump_busy_restores_queued_view：插队遇忙（200 failed）→ fetchQueue 复核条目仍在 → 恢复排队视图与按钮；复核确认不在队 → 中性 gone 收敛（不落 failed）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.jump = { status: "failed", error: "投递进行中，请稍后重试" };
    routes.queue = [queueItem({ id: 7, position: 2, deliveryState: "ready" })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "插队一下" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    // 插队遇忙 → 复核 /session-queue → 条目仍在 pending → 恢复排队视图，
    // 队位刷新 第1位→第2位（行位次变化即复核发生的真证据，不用调用计数——轮询同端点）
    fireEvent.click(screen.getByTestId("queue-jump"));
    await waitFor(() =>
      expect(screen.getByTestId("queue-position-7").textContent).toContain("第2位")
    );
    await waitFor(() =>
      expect((screen.getByTestId("queue-jump") as HTMLButtonElement).disabled).toBe(false)
    );
    expect(screen.getByTestId("queue-retract")).toBeTruthy();
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    // 复核真不在队（并发消费已把条目投出）→ 中性 gone 收敛：
    // 大概率已送达（守卫方 flush 循环刚投出），不得落 failed「可重试」诱发重复注入
    routes.queue = [];
    fireEvent.click(screen.getByTestId("queue-jump"));
    const gone = await screen.findByTestId("send-receipt-gone");
    expect(gone.textContent).toBe("条目已离开队列（可能已送达，可在会话内容中确认）");
    expect(gone.textContent).not.toContain("可重试");
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByTestId("queue-row-7")).toBeNull(); // 确认不在队 → 行同步移除
  });

  it("retract_failure_same_reconcile：撤回网络错 → 同款队列复核 → 条目仍在 → 恢复排队视图（不落 failed 终态，可重试）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.retractReject = true;
    routes.queue = [queueItem({ id: 7, position: 1, deliveryState: "ready" })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "待撤回" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-retract"));
    // 网络错 → 复核 /session-queue → 条目仍在队 → 排队视图恢复（按钮回到可点，可重试撤回）
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-position-7").textContent).toContain("第1位");
    await waitFor(() =>
      expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false)
    );
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
  });

  it("maxlength_guard：textarea maxLength=10000；超限输入被截断（与后端 MAX_SEND_CHARS 对齐）", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    expect(input.maxLength).toBe(10000);
    fireEvent.change(input, { target: { value: "a".repeat(10003) } });
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toHaveLength(10000);
  });

  it("delivering_chip_during_await：发送 await 全程显示「投递中…」chip，完成后被结果 chip 覆盖（灰3 慢消费者不空白）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.sendHang = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "一万字长文（慢消费者）" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    // await 未返回期间：投递中 chip 在场（长文投递可达分钟级，界面不空白）
    const delivering = await screen.findByTestId("send-receipt-delivering");
    expect(delivering.textContent).toContain("投递中…");
    expect(delivering.textContent).toContain("长文投递可能需要几分钟"); // 副文案（评审 Minor4）
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
    // 放行响应：结果 chip 覆盖投递中
    await act(async () => {
      releaseSend!(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
    });
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    expect(screen.queryByTestId("send-receipt-delivering")).toBeNull();
  });

  it("send_403_reason_chip：session-send 403 not_injectable → 失败 chip 含后端 reason 原文（P2-10）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.sendStatus = 403;
    routes.sendBody = {
      error: "not_injectable",
      reason: "会话形态已漂移为黑盒，无法注入",
      reasonCode: "blackbox",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "你好" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const chip = await screen.findByTestId("send-receipt-failed");
    expect(chip.textContent).toContain("会话形态已漂移为黑盒，无法注入");
  });

  // R05（复审）：Composer 实际请求断言——DSH 会话 send-info 携带 instanceId；
  // 非 DSH 不携带。URL 经 fetch 捕获钩子核验（不是只测后端传参）。
  it("send-info request carries instanceId for dsh sessions", async () => {
    installFetch();
    (globalThis as unknown as { __sendInfoUrls?: string[] }).__sendInfoUrls = [];
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    // 唯一 session id 定位本用例请求（前序用例的迟到捕获不污染断言）
    const uniqueId = "sess-instance-scope-check";
    render(<MessageComposer session={{ id: uniqueId, dshInstanceId: "instance-A" }} />);
    await screen.findByTestId("composer-input");
    const urls = (globalThis as unknown as { __sendInfoUrls?: string[] }).__sendInfoUrls ?? [];
    const mine = urls.filter(
      (u) => u.includes("session-send-info") && u.includes(`session_id=${uniqueId}`)
    );
    expect(mine.length).toBeGreaterThan(0);
    expect(mine.every((u) => u.includes("instanceId=instance-A"))).toBe(true);

    // 非 DSH 对照：同机制渲染不携带 instanceId
    const uniqueNonDsh = "sess-non-dsh-check";
    render(<MessageComposer session={{ id: uniqueNonDsh }} />);
    await screen.findByTestId("composer-input");
    const mine2 = (
      (globalThis as unknown as { __sendInfoUrls?: string[] }).__sendInfoUrls ?? []
    ).filter((u) => u.includes("session-send-info") && u.includes(`session_id=${uniqueNonDsh}`));
    expect(mine2.length).toBeGreaterThan(0);
    expect(mine2.every((u) => !u.includes("instanceId"))).toBe(true);
  });

  it("DSH 会话可以添加通用附件", async () => {
    installFetch();
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    expect((screen.getByTestId("attach-add") as HTMLButtonElement).disabled).toBe(false);
  });

  it("dsh_unknown_keeps_action_id：unknown_delivery 回执保留幂等键——重按同 ID（不双投）（P1-C 复审）", async () => {
    installFetch();
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    // 第一次发送：原生已受理但落库失败 → 服务端按执行相位回 unknown_delivery。
    routes.dshSend = (actionId) => ({
      actionId,
      state: "unknown_delivery",
      nativeId: null,
      reasonCode: "dsh_ledger_write_failed",
    });
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "同一句话" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByText(/待核实|投递结果未知/);
    // 草稿保留（unknown 不清稿），锚保留。
    expect((input as HTMLTextAreaElement).value).toBe("同一句话");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => {
      expect(sendCalls().length).toBe(2);
    });
    const bodyOf = (call: unknown[]) => JSON.parse(String((call[1] as RequestInit)?.body ?? "{}"));
    const firstBody = bodyOf(sendCalls()[0]);
    const secondBody = bodyOf(sendCalls()[1]);
    expect(firstBody.actionId).toBeTruthy();
    // 重按必须复用同幂等键（防双投）
    expect(secondBody.actionId).toBe(firstBody.actionId);
  });

  it("queued position=0 容忍：并发消费窗口返回位次 0 → 行显示「排队中」不带位次数字，按钮保留", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 0 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "刚入队即撞上消费窗口" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-position-7").textContent).toBe("排队中");
    expect(screen.getByTestId("queue-jump")).toBeTruthy();
    expect(screen.getByTestId("queue-retract")).toBeTruthy();
  });

  it("retract busy 分流（评审必须1）：撤回忙时（200 failed 条目仍在队）→ 复核在队恢复（队位 1→2 为复核真证据）；复核也失败 → 保守恢复排队视图不失控", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.retractBusy = true; // 后端忙时拒收：200 {status:"failed"}，条目未被撤
    routes.queue = [queueItem({ id: 7, position: 2, deliveryState: "ready" })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "撤回我" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    // 阶段一：忙时撤回 → 复核 /session-queue → 条目仍在 → 恢复排队视图；
    // 队位 第1位→第2位（行位次变化即复核发生的真证据，不用调用计数——轮询同端点会污染）
    fireEvent.click(screen.getByTestId("queue-retract"));
    await waitFor(() =>
      expect(screen.getByTestId("queue-position-7").textContent).toContain("第2位")
    );
    await waitFor(() =>
      expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false)
    );
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
    // 阶段二：复核也网络失败 → 保守恢复排队视图（沿用最近已知队位），条目实际仍在队、
    // 撤回/插队按钮不失控，3s 轮询随后自愈——不得落回执消失/终态
    routes.queueReject = true;
    fireEvent.click(screen.getByTestId("queue-retract"));
    await waitFor(() =>
      expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false)
    );
    expect(screen.getByTestId("queue-position-7").textContent).toContain("第2位");
    expect(screen.getByTestId("queue-jump")).toBeTruthy();
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
  });

  it("retract gone 中性收敛（评审必须2）：撤回失败后复核确认不在队 → 中性「条目已不在队列」，不标失败不带可重试", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.retractReject = true; // 撤回网络错
    routes.queue = []; // 复核确认条目已不在队（已被消费/他端撤回）
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "试试撤回" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    fireEvent.click(screen.getByTestId("queue-retract"));
    const gone = await screen.findByTestId("send-receipt-gone");
    expect(gone.textContent).toBe("条目已不在队列");
    expect(gone.textContent).not.toContain("可重试");
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
  });

  it("sending 期间排队按钮加闸（评审必须3）：发送 await 未返回时 queue-jump/queue-retract 可见但禁用", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "第一条（入队）" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    // 第二条发送挂起（慢消费者）：sending=true 期间排队操作面可见但不可点
    routes.sendHang = true;
    fireEvent.change(screen.getByTestId("composer-input"), {
      target: { value: "第二条（慢投递）" },
    });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivering");
    expect(screen.getByTestId("queue-jump")).toBeTruthy(); // 可见（不失联）
    expect(screen.getByTestId("queue-retract")).toBeTruthy();
    expect((screen.getByTestId("queue-jump") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(true);
    // 放行第二条 → delivered：单回执槽转 delivered；已排队的第一条仍按条保留在列
    // （列表按条呈现，不随最近一次发送的回执消失），闸随 sending 翻转解除
    await act(async () => {
      releaseSend!(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
    });
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect((screen.getByTestId("queue-jump") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("queue-retract") as HTMLButtonElement).disabled).toBe(false);
  });
});

// ==== 「修改」按钮 + 排队条目他端消失提示（2026-09-20 用户裁决）====
describe("排队回执：修改按钮（撤回保持丢弃语义）", () => {
  /** 发送一条进入排队态的公共前缀：D8 下排队呈现=列表行（queue-row-7），
   *  queued 回执仅内部存在（不再渲染 chip） */
  async function sendIntoQueued(text = "跑个长任务") {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    return input;
  }

  it("排队态三钮并存：立即发送 / 修改 / 撤回", async () => {
    await sendIntoQueued();
    expect(screen.getByTestId("queue-jump").textContent).toContain("立即发送");
    expect(screen.getByTestId("queue-edit").textContent).toContain("修改");
    expect(screen.getByTestId("queue-retract").textContent).toContain("撤回");
  });

  it("UI-B：已有草稿取回先确认；取消零撤回，确认只处理所选项", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, content: "队列原稿 A" }),
      queueItem({ id: 8, position: 2, content: "队列原稿 B" }),
    ];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "尚未发送的新草稿" } });
    const retractCalls = () =>
      fetchMock.mock.calls.filter((c: unknown[]) =>
        String(c[0]).includes("/session-queue/retract")
      );

    fireEvent.click(screen.getByTestId("queue-row-7").querySelector('[data-testid="queue-edit"]')!);
    expect(await screen.findByTestId("queue-recall-confirm")).toBeTruthy();
    expect(retractCalls()).toHaveLength(0);
    expect((input as HTMLTextAreaElement).value).toBe("尚未发送的新草稿");
    fireEvent.click(screen.getByTestId("queue-recall-confirm-cancel"));
    expect(retractCalls()).toHaveLength(0);
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect(screen.getByTestId("queue-row-8")).toBeTruthy();

    fireEvent.click(screen.getByTestId("queue-row-7").querySelector('[data-testid="queue-edit"]')!);
    fireEvent.click(await screen.findByTestId("queue-recall-confirm-yes"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect(screen.getByTestId("queue-row-8")).toBeTruthy();
    expect(retractCalls()).toHaveLength(1);
    expect(JSON.parse(String((retractCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 7,
    });
    expect((input as HTMLTextAreaElement).value).toBe("队列原稿 A");
  });

  it("UI-B：确认期间条目升级为 unknown，确认自动失效且零写请求", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1, content: "队列原稿" })];
    render(<MessageComposer session={{ id: "sess-1", status: "processing" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "保护中的草稿" } });
    fireEvent.click(screen.getByTestId("queue-edit"));
    expect(await screen.findByTestId("queue-recall-confirm")).toBeTruthy();
    routes.queue[0].state = "unknown";
    routes.queue[0].reason = "sent_persist_failed";
    await waitFor(() => expect(screen.queryByTestId("queue-recall-confirm")).toBeNull(), {
      timeout: 8000,
    });
    expect(
      fetchMock.mock.calls.filter((c: unknown[]) => String(c[0]).includes("/session-queue/retract"))
    ).toHaveLength(0);
    expect((input as HTMLTextAreaElement).value).toBe("保护中的草稿");
  });

  it("UI-B：jump 确认期间条目升级为 reserved，执行前复核仍为零出站", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    render(<MessageComposer session={{ id: "sess-1", status: "processing" }} />);
    fireEvent.click(await screen.findByTestId("queue-jump"));
    expect(await screen.findByTestId("queue-jump-confirm")).toBeTruthy();
    routes.queue[0].state = "reserved";
    routes.queue[0].reason = "dispatch_reserved";
    await waitFor(() => expect(screen.queryByTestId("queue-jump-confirm")).toBeNull(), {
      timeout: 8000,
    });
    expect(jumpCalls()).toHaveLength(0);
  });

  it("UI-B：权威消失后核对失败不得把保护态行复活成 pending", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 7, position: 1, state: "unknown", reason: "sent_persist_failed" }),
    ];
    render(<MessageComposer session={{ id: "sess-1", status: "idle" }} />);
    await screen.findByTestId("queue-recheck-7");
    const original = fetchMock.getMockImplementation()!;
    let rejectRecheck!: (reason: unknown) => void;
    let blockNextQueue = true;
    fetchMock.mockImplementation((input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/session-queue") && blockNextQueue) {
        blockNextQueue = false;
        return new Promise<Response>((_resolve, reject) => {
          rejectRecheck = reject;
        });
      }
      return original(input, init);
    });
    fireEvent.click(screen.getByTestId("queue-recheck-7"));
    routes.queue = [];
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull(), {
      timeout: 8000,
    });
    rejectRecheck(new TypeError("recheck failed"));
    await flushAsync();
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    expect(screen.queryByTestId("queue-jump")).toBeNull();
    expect(screen.queryByTestId("queue-edit")).toBeNull();
    expect(screen.queryByTestId("queue-retract")).toBeNull();
    expect(queueActionResultCalls()).toBe(0);
  });

  it("UI-B：取回在途锁定正文和附件入口，迟到成功不会覆盖在途新现场", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1, content: "队列原稿" })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "确认前草稿" } });
    fireEvent.click(screen.getByTestId("queue-edit"));
    await screen.findByTestId("queue-recall-confirm");

    const original = fetchMock.getMockImplementation()!;
    let releaseRetract!: (response: Response) => void;
    fetchMock.mockImplementation((input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/session-queue/retract")) {
        return new Promise<Response>((resolve) => {
          releaseRetract = resolve;
        });
      }
      return original(input, init);
    });
    fireEvent.click(screen.getByTestId("queue-recall-confirm-yes"));
    await waitFor(() => expect((input as HTMLTextAreaElement).disabled).toBe(true));
    expect((screen.getByTestId("attach-add") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("attach-file-input") as HTMLInputElement).disabled).toBe(true);

    releaseRetract(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    await waitFor(() => expect((input as HTMLTextAreaElement).value).toBe("队列原稿"));
    expect((input as HTMLTextAreaElement).disabled).toBe(false);
  });

  it("修改：确认出队（{ok:true}）→ 正文放回输入框（可继续编辑），行收敛", async () => {
    await sendIntoQueued("跑个长任务");
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("跑个长任务");
    expect(
      fetchMock.mock.calls.some((c: unknown[]) => String(c[0]).includes("/session-queue/retract"))
    ).toBe(true);
  });

  it("修改：正文超长时截断到 MAX_SEND_CHARS（与输入框 maxLength 对齐）", async () => {
    const long = "长".repeat(10001);
    await sendIntoQueued(long);
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toHaveLength(10000);
  });

  it("修改：忙时 failed（条目仍在队）→ 排队视图保留、输入框保持为空（防双份）", async () => {
    routes.retractBusy = true;
    routes.queue = [
      queueItem({ id: 7, position: 1, content: "跑个长任务", deliveryState: "ready" }),
    ];
    await sendIntoQueued("跑个长任务");
    // 复核发现条目仍在队 → 恢复排队视图；正文不得放回（否则队里 + 输入框双份）。
    // 挂载拉取已计入列表调用，改用增量断言锁定「复核确已发生」
    const callsBefore = queueListCalls();
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(queueListCalls()).toBeGreaterThan(callsBefore));
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
  });

  it("撤回回归锁：仍为完全取消——确认出队后行收敛且输入框保持为空", async () => {
    await sendIntoQueued("只想取消");
    fireEvent.click(screen.getByTestId("queue-retract"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
  });
});

// ==== 修改重发只入队（D6，验收问题 #4）：修改后的重发强制走队列，防变相插队 ====
describe("修改重发只入队（D6）", () => {
  /** 发送一条进入排队态的公共前缀：D8 下排队呈现=列表行（queue-row-7） */
  async function sendIntoQueued(text: string) {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    return input;
  }

  it("edit_resend_queues_only：修改确认出队后再发送 → 请求体带 queueOnly:true（手动改字不清标志）", async () => {
    const input = await sendIntoQueued("跑个长任务");
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect((input as HTMLTextAreaElement).value).toBe("跑个长任务");
    // 用户手动改字不清除标志（保守语义：修改后的重发一律入队）。入队后的放行
    // 节奏：会话转闲跃迁后事件臂即时放行；已空闲且无跃迁时由 60s 周期兜底放行
    // （可达分钟级）
    fireEvent.change(input, { target: { value: "改好的重发" } });
    routes.send = { status: "queued", itemId: 9, position: 1 };
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-9"); // 修改后的重发以新行回到列表
    // 调用序列：[0]=初次入队发送（不带标志），[1]=修改后的重发（带标志）
    expect(sendCalls()).toHaveLength(2);
    expect("queueOnly" in JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toBe(false);
    expect(JSON.parse(String((sendCalls()[1][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      text: "改好的重发",
      queueOnly: true,
    });
  });

  it("normal_send_omits_flag：未经修改的普通发送 → 请求体不含 queueOnly 键", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "普通发送" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
    expect(sendCalls()).toHaveLength(1);
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
    // api.ts 口径：未修改不带该键（缺省键，保持既有请求体形态零漂移）
    expect("queueOnly" in body).toBe(false);
    // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）。
    expect(body).toEqual({
      sessionId: "sess-1",
      text: "普通发送",
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
    });
  });

  it("flag_consumed_on_send：修改→发送（带标志）→再发送 → 第二次不再带标志（消费即清）", async () => {
    await sendIntoQueued("第一版");
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    routes.send = { status: "delivered" };
    fireEvent.click(screen.getByTestId("composer-send")); // 修改后的重发：带标志
    await screen.findByTestId("send-receipt-delivered");
    // 调用序列：[0]=初次入队发送，[1]=修改后的重发（带标志）
    expect(sendCalls()).toHaveLength(2);
    expect(JSON.parse(String((sendCalls()[1][1] as RequestInit).body)).queueOnly).toBe(true);
    // 第二次发送：标志已消费即清，回归普通发送语义（失败重试/新消息均不带）
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "下一条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
    expect(sendCalls()).toHaveLength(3);
    const third = JSON.parse(String((sendCalls()[2][1] as RequestInit).body));
    expect("queueOnly" in third).toBe(false);
  });

  it("session_switch_drops_flag：换会话（同组件 rerender）即弃修改标志 → 新会话首条普通发送不含 queueOnly", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    const view = render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "旧会话排队" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("queue-row-7");
    // 修改确认出队 → 标志置位（正文放回输入框）
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-7")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("旧会话排队");
    // 换会话：SessionDetail 按 session key 重挂 Composer（composer-${agentType}-${instance}-${id}），
    // 夹具必须同款 keyed remount——否则 currentTargetIdentityRef 停在 sess-1，新会话的
    // send-info 响应被归属守卫作废，DOM 空壳会让断言虚假通过。
    // queueOnlyNext 随重挂复位：旧会话「修改」的遗愿不得泄漏为新会话首条发送的入队意图。
    view.rerender(<MessageComposer key="sess-2" session={{ id: "sess-2" }} />);
    const input2 = await screen.findByTestId("composer-input"); // send-info 重拉后重新就绪
    routes.send = { status: "delivered" };
    fireEvent.change(input2, { target: { value: "新会话首条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
    expect(sendCalls()).toHaveLength(2);
    const body = JSON.parse(String((sendCalls()[1][1] as RequestInit).body));
    expect("queueOnly" in body).toBe(false);
    expect(body).toEqual({
      sessionId: "sess-2",
      text: "新会话首条",
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
    });
  });

  it("edit_busy_failure_does_not_arm_flag：修改忙时失败（复核条目仍在队）→ 不置标志，随后的新文本发送不含 queueOnly", async () => {
    routes.retractBusy = true; // 忙时拒收：条目未被撤、仍在队
    routes.queue = [
      queueItem({ id: 7, position: 1, content: "跑个长任务", deliveryState: "ready" }),
    ];
    const input = await sendIntoQueued("跑个长任务");
    // 复核条目仍在队 → 排队视图恢复、正文不放回（onConfirmed 未触发 → 标志未置位）。
    // 挂载拉取已计入列表调用，改用增量断言锁定「复核确已发生」
    const callsBefore = queueListCalls();
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(queueListCalls()).toBeGreaterThan(callsBefore));
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    // 随后输入全新文本发送：这是未经修改确认的普通发送，不得携带入队标志
    routes.send = { status: "delivered" };
    fireEvent.change(input, { target: { value: "全新消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
    expect(sendCalls()).toHaveLength(2);
    const body = JSON.parse(String((sendCalls()[1][1] as RequestInit).body));
    expect("queueOnly" in body).toBe(false);
  });
});

describe("排队条目他端消失（2026-09-20 调查修复）：轮询收敛留痕", () => {
  it("3s 轮询发现条目不在队 → 中性 gone 提示（含电脑端去向），不再静默消失", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.queue = []; // 轮询时条目已不在队（被 flush 送达 / 桌面端处理）
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await act(async () => {});
    fireEvent.change(screen.getByTestId("composer-input"), {
      target: { value: "长任务" },
    });
    fireEvent.click(screen.getByTestId("composer-send"));
    await act(async () => {});
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    const gone = screen.getByTestId("send-receipt-gone");
    expect(gone.textContent).toContain("电脑端");
    vi.useRealTimers();
  });
});

// ==== 直发确认分诊回执（D7/T3，验收问题 #5）：submitted 中性回执非失败 ====
describe("直发确认分诊回执（D7/T3）", () => {
  it("submitted 中性回执：中性文案、不带可重试、草稿保留待会话流晚到对账（B2.4）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "submitted" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "已被 TUI 收进队列的消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const chip = await screen.findByTestId("send-receipt-submitted");
    expect(chip.textContent).toBe("已尝试投递，尚未确认送达");
    // 中性态：不冒充失败——failed chip 不在场、无「可重试」语义（重试 = 双发，
    // TUI 那份无法撤回）
    expect(chip.textContent).not.toContain("可重试");
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    // B2.4：submitted 不再立即清稿——草稿保留 + 待核对横幅在场，等会话流刷出
    // 匹配的已送达用户消息后再自动清稿并收敛（C08LateSendAck 覆盖清稿路径）
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "已被 TUI 收进队列的消息"
    );
  });

  it("submitted 带 releaseWarning：出现未确认警告 chip，文案称尚未确认，不含「可重试」", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = {
      status: "submitted",
      releaseWarning:
        "INJECT_ATTACH_RELEASE_FAILED: 已写入但尚未确认送达，且终端控制台复位失败（0x00001234）",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "未确认带警告" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeTruthy();
    const warn = await screen.findByTestId("send-receipt-release-warning-unconfirmed");
    // 未确认态文案：明确「尚未确认送达」，绝不能说「已送达」
    expect(warn.textContent).toContain("尚未确认送达");
    expect(warn.textContent).toContain("请勿重复发送");
    expect(warn.textContent).not.toContain("已送达终端");
    expect(document.body.textContent ?? "").not.toContain("可重试");
  });

  it("failed 防重警示回执照旧（T3 回归）：红 chip 携带后端防重文案与（可重试）", async () =>
    withEn(async () => {
      installFetch();
      routes.info = sendInfo();
      routes.send = {
        status: "failed",
        error: "已注入未确认（未见会话记录），请检查终端后重试",
      };
      render(<MessageComposer session={{ id: "sess-1" }} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "滞留真失败" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      const chip = await screen.findByTestId("send-receipt-failed");
      expect(chip.textContent).toContain("Send failed");
      expect(chip.textContent).toContain("已注入未确认（未见会话记录），请检查终端后重试");
      expect(chip.textContent).toContain("(retry available)");
      // 分诊两态不混淆：failed 不得渲染成 submitted 中性 chip
      expect(screen.queryByTestId("send-receipt-submitted")).toBeNull();
    }));
});

// ==== 附件上传（2026-09-20）：+ 钮 / 粘贴图片 / 发送拼内联标记行 ====
describe("移动端附件上传（2026-09-20）", () => {
  // C04 / C-1：上传需完整目标身份（主机 + 工具）；未确认时按契约 fail-closed。
  beforeEach(() => {
    installConfirmedTarget({
      sessions: [
        ["sess-1", "claude"],
        ["sess-2", "claude"],
        ["sess-3", "claude"],
      ],
    });
  });
  afterEach(() => resetConfirmedTarget());
  /** jsdom 的 Blob 可能缺 arrayBuffer（Node 内建 File 才有）——兜底补齐 */
  function ensureFileArrayBuffer(file: File) {
    const proto = Object.getPrototypeOf(file) as { arrayBuffer?: unknown };
    if (typeof proto.arrayBuffer !== "function") {
      (Object.getPrototypeOf(file) as { arrayBuffer: () => Promise<ArrayBuffer> }).arrayBuffer =
        async () => new TextEncoder().encode("x").buffer as ArrayBuffer;
    }
  }

  function pngFile(name = "shot.png"): File {
    const f = new File([new Uint8Array([0x89, 0x50])], name, { type: "image/png" });
    ensureFileArrayBuffer(f);
    return f;
  }

  async function sendIntoQueuedWithAttachment() {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attach = { path: "E:/proj/.tuvis-attachments/s-1/1-shot.png", size: 2 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "看这张图" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile()] },
    });
    // 上传完成 → ready chip 出现（名字显示）
    await screen.findByText("shot.png");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
  }

  it("DSH 上传与标记发送都绑定卡片实例", async () => {
    installFetch();
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    routes.dshSend = (actionId) => ({
      actionId,
      state: "accepted",
      nativeId: "n",
      reasonCode: null,
    });
    routes.attach = { path: "/project/.tuvis-attachments/sess-1/note.png", size: 2 };
    render(
      <MessageComposer session={{ id: "sess-1", agentType: "dsh", dshInstanceId: "instance-A" }} />
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "请看" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("note.png")] },
    });
    await screen.findByText("note.png");
    expect(attachOpens.some((url) => url.includes("instanceId=instance-A"))).toBe(true);
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls().length).toBe(1));
    const body = JSON.parse(String((sendCalls()[0]![1] as RequestInit).body));
    expect(body.instanceId).toBe("instance-A");
    expect(body.text).toContain('<image path="/project/.tuvis-attachments/sess-1/note.png">');
  });

  it("macOS Claude 图片使用空格分隔，正文的换行不改写", async () => {
    const { fetchHost } = await import("@/mobile/api");
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json({ host: { hostId: DEFAULT_TEST_HOST_ID, platform: "macos" } })
      )
    );
    await fetchHost();
    installFetch();
    routes.info = sendInfo();
    routes.attach = { path: "/project/.tuvis-attachments/sess-1/photo.jpg", size: 2 };
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "claude", form: "cli" }}
        expectedHostId={DEFAULT_TEST_HOST_ID}
      />
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "第一行\n看图" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("photo.jpg")] },
    });
    await screen.findByText("photo.jpg");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    expect(JSON.parse(String(sendCalls()[0][1].body)).text).toBe(
      '第一行\n看图 <image path="/project/.tuvis-attachments/sess-1/photo.jpg">'
    );
  });

  it("选文件上传：chip 状态机 uploading→ready；发送文本含 <image path> 标记行", async () => {
    await sendIntoQueuedWithAttachment();
    const sendCall = sendCalls()[0];
    const sent = JSON.parse(String((sendCall![1] as RequestInit).body)).text as string;
    expect(sent).toContain("看这张图");
    expect(sent).toContain('<image path="E:/proj/.tuvis-attachments/s-1/1-shot.png">');
    // 发送成功 → chips 清空
    expect(screen.queryByTestId(/^attach-chip-/)).toBeNull();
    // 上传端点被调用（XHR open URL 含 session_id 与文件名；上行已换 XHR，§C5）
    expect(attachOpens.some((u) => u.includes("name=shot.png"))).toBe(true);
  });

  it("F05 修复轮 2：首个附件上传挂起后换配对 → 不再上传后续附件", async () => {
    resetPairingEpochForTests();
    installFetch();
    routes.attachHang = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    const opensBefore = attachOpens.length;
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("a.png"), pngFile("b.png")] },
    });
    await waitFor(() => expect(attachOpens.length).toBe(opensBefore + 1));

    // A 的第一个上传在途时进入 B 配对代际；释放后不得发起第二个上传
    advancePairingEpoch();
    await act(async () => {
      releaseAttach!(new Response(JSON.stringify({ path: "E:/a.png", size: 1 }), { status: 200 }));
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(attachOpens.length).toBe(opensBefore + 1);
    // 旧配对的上传回执也不得把 chip 写成 ready（B 不继承 A 的上传结果）
    expect(screen.getAllByTestId(/^attach-chip-/)).toHaveLength(1);
    expect(screen.getByTestId(/^attach-chip-/).textContent).toContain("a.png");
  });

  it("迟到的成功回执清理已发送正文和附件，保留之后新增的上传", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.sendHang = true;
    const originalPath = "E:/proj/.tuvis-attachments/s-1/original.png";
    const nextPath = "E:/proj/.tuvis-attachments/s-1/next.png";
    routes.attach = { path: originalPath, size: 2 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "正文 A" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("original.png")] },
    });
    await screen.findByText("original.png");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(releaseSend).toBeTypeOf("function"));

    routes.attachHang = true;
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("next.png")] },
    });
    await waitFor(() => expect(pendingAttachXhr).not.toBeNull());
    await act(async () => {
      releaseSend!(new Response(JSON.stringify({ status: "delivered" })));
    });
    expect(await screen.findByTestId("send-receipt-delivered")).toBeVisible();
    expect(screen.queryByText("original.png")).toBeNull();
    expect(input).toHaveValue("");

    await act(async () => {
      releaseAttach!(new Response(JSON.stringify({ path: nextPath, size: 2 })));
    });
    expect(await screen.findByText("next.png")).toBeVisible();
    routes.sendHang = false;
    fireEvent.change(input, { target: { value: "正文 B" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(2));
    const sent = sendCalls().map(([, init]) => JSON.parse(String((init as RequestInit).body)).text);
    expect(sent).toEqual([
      `正文 A\n<image path="${originalPath}">`,
      `正文 B\n<image path="${nextPath}">`,
    ]);
  });

  it("文档附件（非图片）发送拼 <file path> 标记行", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attach = { path: "E:/proj/.tuvis-attachments/s-1/1-报告.docx", size: 9 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "见附件" } });
    const docx = new File([new Uint8Array([1, 2])], "报告.docx", {
      type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    });
    ensureFileArrayBuffer(docx);
    fireEvent.change(screen.getByTestId("attach-file-input"), { target: { files: [docx] } });
    await screen.findByText("报告.docx");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
    const sendCall = sendCalls()[0];
    const sent = JSON.parse(String((sendCall![1] as RequestInit).body)).text as string;
    expect(sent).toContain('<file path="E:/proj/.tuvis-attachments/s-1/1-报告.docx">');
  });

  it("粘贴图片：textarea onPaste 捕获 clipboard 图片文件并走上传链路", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attach = { path: "E:/proj/.tuvis-attachments/s-1/1-paste.png", size: 2 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "贴图" } });
    const file = pngFile("pasted.png");
    fireEvent.paste(input, { clipboardData: { files: [file] } });
    await screen.findByText("pasted.png");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
    const sendCall = sendCalls()[0];
    const sent = JSON.parse(String((sendCall![1] as RequestInit).body)).text as string;
    expect(sent).toContain('<image path="E:/proj/.tuvis-attachments/s-1/1-paste.png">');
  });

  it("上传中禁发（挂起请求不放行）；放行后 ready 可发送", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attachHang = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "边传边发？" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("hang.png")] },
    });
    // chip 出现（uploading 态，文本前缀「上传中：」）→ 发送钮禁用
    await screen.findByTestId("attachment-chips");
    expect(screen.getByText("上传中：hang.png")).toBeTruthy();
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    // 上传中 × 可点：移除 = 取消（中断在途 fetch，chip 消失，不再落盘）
    fireEvent.click(screen.getByRole("button", { name: "移除附件 hang.png" }));
    // 放行上传 → ready → 可发送
    releaseAttach!(new Response(JSON.stringify({ path: "E:/p", size: 1 }), { status: 200 }));
    await waitFor(() =>
      expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(false)
    );
    // 取消后 chip 消失、发送钮恢复可用（无 ready 附件也不拦发送）
    await waitFor(() => screen.queryByTestId("attach-chips") === null);
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-delivered");
  });

  it("字节传完须等回执，超时解除禁发且迟到成功不恢复附件", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.attachHang = true;
    routes.attachProgress = [888, 888];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "只发正文" } });
    vi.useFakeTimers();
    try {
      fireEvent.change(screen.getByTestId("attach-file-input"), {
        target: { files: [pngFile("hang.png")] },
      });
      expect(screen.getByText("等待电脑确认：hang.png")).toBeTruthy();
      const send = screen.getByTestId("composer-send") as HTMLButtonElement;
      expect(send.disabled).toBe(true);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000);
      });
      expect(screen.getByText(/上传超时/)).toBeTruthy();
      expect(send.disabled).toBe(false);
      await act(async () => {
        pendingAttachXhr!.respond(200, JSON.stringify({ path: "E:/late", size: 888 }));
      });
      expect(screen.getByText(/上传超时/)).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("上传进度落 chip（§C5）：已传字节 + 百分比（有 total 才有）+ 预估剩余", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attachHang = true;
    routes.attachProgress = [3, 10]; // send 时先发一发 onprogress（30%）
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "边传边看" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("prog.png")] },
    });
    // 进度细节 chip：已传 3 B / 10 B · 30%（「上传中：prog.png」仍是独立文本节点）
    await screen.findByTestId("attachment-chips");
    // 负向先行断言排除进度条（Task 10 复评 I-2 起 total 已知时同屏还有
    // `attach-progress-bar-<id>`；本用例只要文字进度那个节点，否则命中多个）
    const progress = await screen.findByTestId(/^attach-progress-(?!bar-)/);
    expect(progress.textContent).toContain("已传 3 B");
    expect(progress.textContent).toContain("10 B");
    expect(progress.textContent).toContain("30%");
  });

  // ==== Task 10 §C5 复评 I-2（2026-10-07 用户裁决以线稿为准）：上传也要进度条 ====
  // 线稿 .upl 画块 = upl-head（文字进度）+ .pbar（进度条）+ .upl-meta（口径说明），
  // 三者缺一即与线稿不一致。类串照抄下行 FilePreview.tsx:389-399 的写法。
  it("§C5/I-2：上传中渲染进度条（total 已知 → 宽度 = 百分比，类串同下行）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attachHang = true;
    routes.attachProgress = [3, 10]; // 30%
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "边传边看条" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("bar.png")] },
    });
    await screen.findByTestId("attachment-chips");
    const bar = (await screen.findByTestId(/^attach-progress-bar-/)) as HTMLElement;
    // 内层填充 = 百分比宽（与下行 preview-progress-bar 同款「填充带 testid」写法）
    expect(bar.style.width).toBe("30%");
    expect(bar.className).toContain("bg-[var(--btnp)]");
    // 轨道 = 线稿 .pbar（h-1.5 圆角 + 底色）
    expect(bar.parentElement?.className).toContain("h-1.5");
    expect(bar.parentElement?.className).toContain("bg-[var(--cb)]");
    // 进度条与文字进度同处 chip 区（不是挤在 chip 里：进度条是 chip 的兄弟节点）
    expect(screen.getByTestId("attachment-chips").contains(bar)).toBe(true);
  });

  it("§C5/I-2：total 未知（事件报 0）→ 不渲染进度条，只显示已传字节（不编假百分比）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attachHang = true;
    routes.attachProgress = [3, 0]; // total=0 = 未知（隧道不透传 content-length）
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "不知道多大" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("nototal.png")] },
    });
    await screen.findByTestId("attachment-chips");
    const progress = await screen.findByTestId(/^attach-progress-/);
    expect(progress.textContent).toContain("已传 3 B");
    // 不编假百分比：既无「%」字样，也无进度条元素
    expect(progress.textContent).not.toContain("%");
    expect(screen.queryByTestId(/^attach-progress-bar-/)).toBeNull();
  });

  it("§C5/I-2：上传中显示线稿 .upl-meta 口径说明行（上传结束即收起）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attachHang = true;
    routes.attachProgress = [3, 10];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "口径说明" } });
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("meta.png")] },
    });
    await screen.findByTestId("attachment-chips");
    const meta = await screen.findByTestId("attach-upl-meta");
    // 线稿 :364 逐字（upl-meta）——锁定口径，防回退成「只在 chip 里加一行字」
    expect(meta.textContent).toBe(
      "受限通道按本通道实测速率预估剩余时间；速率未知时只显示已传字节，不显示假百分比。"
    );
    // 不在 chip 内（简报：别挤在 chip 里）
    expect(screen.getByTestId(/^attach-chip-/).contains(meta)).toBe(false);
    // 上传完成（ready）→ 「上传中」态结束 → 口径行收起
    releaseAttach!(new Response(JSON.stringify({ path: "E:/p", size: 3 }), { status: 200 }));
    await waitFor(() => expect(screen.queryByTestId("attach-upl-meta")).toBeNull());
  });

  // ==== Task 10 §C5 复评 I-2 后半：附件区也要出带宽横幅 ====
  // 设计说明书 §C5 原文「在文件面板与附件区显示提示」——只上传、不浏览文件的用户
  // 也要看得到「这是通道限制，不是故障」。判据与文案与 FilePanel 逐字同源（共用
  // ChannelBwNote 组件），同样带有限正数守卫。落点：附件 chips 容器下方（「附件区」
  // = 用户已进入附件流程时才就地出现，纯问答会话不常驻噪音——与 attach-hint 的
  // 「看过即收、不平铺常驻」同一取向）。

  /** 挂载 + 选一个附件（ready chip）→ 附件区成立 */
  async function renderComposerWithAttachment(name = "big.pdf") {
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile(name)] },
    });
    await screen.findByTestId("attachment-chips");
    return input;
  }

  it("§C5/I-2：受限通道（est 有效）→ 附件区出横幅，文案与 FilePanel 同源（含耗时预估）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.channel = { via: "quick", limited: true, est_mbps_down: 1.8, est_mbps_up: 0.8 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    // 未进入附件流程：附件区尚未成立 → 不常驻（判据之一，防「每个会话都挂一条」）。
    // 先等通道载荷真的到过（否则「没横幅」可能只是还没拉到，断言不算数）
    await waitFor(() =>
      expect(fetchMock.mock.calls.some((c) => String(c[0]).includes("/m/api/v1/channel"))).toBe(
        true
      )
    );
    expect(screen.queryByTestId("composer-bw-note")).toBeNull();
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("体检报告.pdf")] },
    });
    await screen.findByTestId("attachment-chips");
    const note = await screen.findByTestId("composer-bw-note");
    // 与 FilePanel 同口径：是通道限制不是故障 + 满速升级指引 + 实测速率耗时
    expect(note.textContent).toContain("通道限制");
    expect(note.textContent).toContain("不是故障");
    expect(note.textContent).toContain("Tailscale");
    expect(note.textContent).toContain("1.8");
    expect(note.textContent).toContain("0.8");
    // 20 MB 参考：下行 20*8/1.8/60≈1.5 分钟 / 上行 ≈3.3 分钟
    expect(note.textContent).toContain("1.5");
    expect(note.textContent).toContain("3.3");
    // 落点：chips 容器下方（附件区），且不在 chip 里
    expect(screen.getByTestId(/^attach-chip-/).contains(note)).toBe(false);
    expect(input).toBeTruthy();
  });

  it("§C5/I-2：limited=false（局域网直连）→ 附件区不出横幅", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.channel = { via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 };
    await renderComposerWithAttachment();
    expect(screen.queryByTestId("composer-bw-note")).toBeNull();
  });

  it("§C5/I-2：畸形载荷（limited=true 但 est=0）→ 不出横幅（不渲染 Infinity 分钟）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.channel = { via: "quick", limited: true, est_mbps_down: 0, est_mbps_up: 0 };
    await renderComposerWithAttachment();
    expect(screen.queryByTestId("composer-bw-note")).toBeNull();
    expect(screen.queryByText(/Infinity/)).toBeNull();
  });

  it("§C5/I-2：est 非有限正数（JSON 1e999 → Infinity）→ 不出横幅（有限正数守卫）", async () => {
    installFetch();
    routes.info = sendInfo();
    // 原生文本：JSON.stringify(Infinity) 会写成 null，测不到 1e999 被解析为 Infinity
    routes.channelRaw = '{"via":"quick","limited":true,"est_mbps_down":1e999,"est_mbps_up":0.8}';
    await renderComposerWithAttachment();
    expect(screen.queryByTestId("composer-bw-note")).toBeNull();
    expect(screen.queryByText(/Infinity/)).toBeNull();
  });

  it("§C5/I-2：通道端点失败（403/网络异常）→ 静默不出横幅（装饰能力不阻塞输入区）", async () => {
    installFetch();
    routes.info = sendInfo();
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/m/api/v1/channel")) throw new TypeError("channel 网络断开");
      if (url.includes("/session-send-info")) {
        return new Response(JSON.stringify(sendInfo()), { status: 200 });
      }
      if (url.includes("/session-approve-options")) {
        return new Response(JSON.stringify({ available: false, options: [] }), { status: 200 });
      }
      return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
    });
    await renderComposerWithAttachment("offline.pdf");
    expect(screen.queryByTestId("composer-bw-note")).toBeNull();
    // 输入区照常可用（不因装饰失败而禁用）
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).disabled).toBe(false);
  });

  it("Mac Codex 写入不可用时独立暂存和预览，不派发消息", async () => {
    installFetch();
    const info = { injectable: false, attachmentUploadOnly: true };
    routes.info = info;
    const preview = vi.fn();
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "codex" }}
        disableTerminalProbes
        onPreviewAttachment={preview}
      />
    );
    await screen.findByTestId("composer-input");
    expect(screen.getByTestId("attach-add")).toBeEnabled();
    expect(screen.getByTestId("composer-send")).toBeDisabled();

    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("test.png")] },
    });
    expect(await screen.findByText("已上传，未发送")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "test.png" }));
    expect(preview).toHaveBeenCalledWith("E:/proj/.tuvis-attachments/s-1/1-a.bin");
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(
      fetchMock.mock.calls.some(
        ([url, init]) => String(url).includes("session-send") && init?.method === "POST"
      )
    ).toBe(false);
  });

  it("P1-LOCAL-DRAFT：allowLocalDraft 且不可注入/不可上传时仍可编辑本地草稿、明示仅保存在 Tuvis 端且零发送", async () => {
    installFetch();
    routes.info = { injectable: false, attachmentUploadOnly: false };
    render(
      <MessageComposer
        session={{ id: "sess-local-draft", agentType: "codex" }}
        disableTerminalProbes
        allowLocalDraft
      />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    expect(input).toBeEnabled();
    expect(input.readOnly).toBe(false);
    expect(screen.getByTestId("composer-local-draft-note").textContent).toContain(
      "仅保存在 Tuvis 端"
    );
    fireEvent.change(input, { target: { value: "本地草稿内容" } });
    expect(input.value).toBe("本地草稿内容");
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(
      fetchMock.mock.calls.some(
        ([url, init]) => String(url).includes("session-send") && init?.method === "POST"
      )
    ).toBe(false);
  });

  it("Mac Codex 仅暂存时，拖放进度可取消，迟到成功不恢复条目", async () => {
    installFetch();
    const info = { injectable: false, attachmentUploadOnly: true };
    routes.info = info;
    routes.attachHang = true;
    routes.attachProgress = [3, 10];
    render(<MessageComposer session={{ id: "sess-1", agentType: "codex" }} />);
    await screen.findByTestId("composer-input");
    fireEvent.drop(screen.getByTestId("message-composer"), {
      dataTransfer: { files: [pngFile("cancel.png")] },
    });
    expect(await screen.findByTestId(/^attach-progress-bar-/)).toHaveStyle({ width: "30%" });
    fireEvent.click(screen.getByTestId(/^attach-remove-/));
    await act(async () => {
      releaseAttach?.(new Response(JSON.stringify({ path: "/tmp/cancel.png", size: 3 })));
    });
    expect(screen.queryByTestId("attachment-chips")).toBeNull();
    expect(sendCalls()).toHaveLength(0);
  });

  it("Mac Codex 仅暂存时，粘贴失败不显示已上传，也不发消息", async () => {
    installFetch();
    const info = { injectable: false, attachmentUploadOnly: true };
    routes.info = info;
    routes.attachStatus = 413;
    render(<MessageComposer session={{ id: "sess-1", agentType: "codex" }} />);
    // 先等 send-info 落地（uploadOnly 才允许上传）：输入框先于 send-info 渲染，
    // 并行跑三文件时若在信息到达前粘贴，canUpload=false 会静默忽略粘贴（基线 flaky）。
    const pasteInput = await screen.findByTestId("composer-input");
    await screen.findByTestId("send-disabled-reason");
    fireEvent.paste(pasteInput, {
      clipboardData: { files: [pngFile("too-big.png")] },
    });
    expect(
      // 上传失败态经异步收尾落地；并行跑三文件时默认 1s 偶发不够（基线 flaky），
      // 这里只放宽等待时间，不改断言语义。
      await screen.findByText(/失败：too-big.png/, undefined, { timeout: 5000 })
    ).toBeVisible();
    expect(screen.queryByText("已上传，未发送")).toBeNull();
    expect(sendCalls()).toHaveLength(0);
  }, 15_000);

  describe("A05：macOS DSH 附件不可用", () => {
    async function renderDshComposerWithAttachmentRefusal() {
      installFetch();
      const info = {
        ...sendInfo({ channels: ["dsh_desktop"] }),
        attachmentUnavailableReasonCode: "DSH_ATTACHMENT_MACOS_UNSAFE",
      };
      routes.info = info;
      render(
        <MessageComposer
          session={{ id: "sess-1", agentType: "dsh", dshInstanceId: "instance-A" }}
        />
      );
      return (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    }

    it("在选择文件前禁用添加附件，同时保留文字输入", async () => {
      const input = await renderDshComposerWithAttachmentRefusal();
      expect(screen.getByTestId("attach-add")).toBeDisabled();
      expect(input).toBeEnabled();
    });

    it("在选择文件前显示 macOS 无法保证写入目录归属的原因", async () => {
      await renderDshComposerWithAttachmentRefusal();
      expect(screen.getByText(/macOS.*(?:目录|路径).*(?:归属|安全)/i)).toBeVisible();
    });

    it("粘贴图片时不发起上传", async () => {
      const input = await renderDshComposerWithAttachmentRefusal();
      const opensBeforePaste = attachOpens.length;
      fireEvent.paste(input, { clipboardData: { files: [pngFile("a05-paste.png")] } });
      expect(attachOpens.length - opensBeforePaste).toBe(0);
    });
  });

  it.each([
    ["DSH_INSTANCE_SWITCHED", "所选实例已变化"],
    ["DSH_HOST_NOT_RUNNING", "DeepSeek Harness 桌面端未在运行"],
    ["DSH_SESSION_OWNERSHIP_UNPROVEN", "无法证明该会话由所选实例提供"],
    ["DSH_SUBAGENT_READONLY", "子 Agent 会话只读"],
  ])("附件错误 %s 显示正确恢复提示", async (code, expected) => {
    installFetch();
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    routes.attachStatus = 403;
    routes.attachError = "dsh_attachment_unavailable";
    routes.attachReasonCode = code;
    render(
      <MessageComposer session={{ id: "sess-1", agentType: "dsh", dshInstanceId: "instance-A" }} />
    );
    await screen.findByTestId("composer-input");
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("bad.png")] },
    });
    const chip = await screen.findByText("失败：bad.png", { exact: false });
    expect(chip.textContent).toContain(expected);
    expect(chip.textContent).not.toContain("设备失效");
  });

  it("404 no_cwd：chip 标失败 + 「+」钮不再渲染（C11：不是 disabled；与 resume 禁用口径同源）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    routes.attachStatus = 404;
    routes.attachError = "no_cwd";
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [pngFile("nc.png")] },
    });
    const chip = await screen.findByText("失败：nc.png", { exact: false });
    expect(chip.textContent).toContain("该会话没有项目目录信息");
    // C11：无项目目录 → 入口整体不渲染（含隐藏的 file input），而不是置灰
    expect(screen.queryByTestId("attach-add")).toBeNull();
    expect(screen.queryByTestId("attach-file-input")).toBeNull();
  });

  it("C11：「?」徽标与 attach-hint 区块已移除（说明移到远程设置的附件开关行）", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    expect(screen.getByTestId("attach-add")).toBeTruthy();
    expect(screen.queryByTestId("attach-help")).toBeNull();
    expect(screen.queryByTestId("attach-hint")).toBeNull();
    expect(screen.queryByText(/用户项目目录/)).toBeNull();
  });
});

// ==== 多列队 UI（D8，验收问题 #6）：完整 /session-queue 列表 + 逐条操作 ====
describe("多列队 UI（D8）：完整队列列表", () => {
  /** 三条既有队列夹具（挂载拉取即见——桌面端/他端排的队）：分别覆盖
   *  尾签名剥离+截断 / 短文全显 / 附件标记替换（丁T3 裁2：签名在尾部） */
  function threeQueueItems(): QueueItemView[] {
    return [
      queueItem({
        id: 11,
        position: 1,
        content: "这是一条超过十二个字符的长消息需要截断显示 [mobile 测试机]",
        deliveryState: "ready",
      }),
      queueItem({ id: 12, position: 2, content: "短消息", deliveryState: "ready" }),
      queueItem({
        id: 13,
        position: 3,
        content: '<image path="E:/pool/a.png">看这张截图',
        deliveryState: "ready",
      }),
    ];
  }

  it("OpenCode 旧队列隐藏插队但保留修改和撤回", async () => {
    installFetch();
    routes.info = sendInfo({
      routeState: "none",
      openCodeRouting: {
        platform: "windows",
        policy: "legacy_compatible",
        connection: "unavailable",
        nativeOwned: false,
        legacyAllowed: true,
        reasonCode: null,
      },
    });
    routes.queue = threeQueueItems();
    render(<MessageComposer session={{ id: "sess-1", agentType: "opencode" }} />);
    const row = await screen.findByTestId("queue-row-11");
    expect(within(row).queryByTestId("queue-jump")).toBeNull();
    expect(within(row).getByTestId("queue-edit")).toBeTruthy();
    expect(within(row).getByTestId("queue-retract")).toBeTruthy();
  });

  it.each(["claude", "codex", "kimi"])("%s 旧队列保留插队", async (agentType) => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = threeQueueItems();
    render(<MessageComposer session={{ id: "sess-1", agentType }} />);
    const row = await screen.findByTestId("queue-row-11");
    expect(within(row).getByTestId("queue-jump")).toBeTruthy();
  });

  it("挂载即拉既有队列：三行预览（去 [mobile] 前缀/截 12 字符/附件替换）+ 各自三钮 + 底部说明", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = threeQueueItems();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const row11 = await screen.findByTestId("queue-row-11");
    // 尾签名剥离 + 截前 12 字符 + …，且 [mobile 签名不得泄漏到预览（丁T3 裁2）
    expect(row11.textContent).toContain("这是一条超过十二个字符的…");
    expect(row11.textContent).not.toContain("[mobile");
    // 不足 12 字符全显
    expect(screen.getByTestId("queue-row-12").textContent).toContain("短消息");
    // 附件内联标记替换为 [附件]
    expect(screen.getByTestId("queue-row-13").textContent).toContain("[附件]看这张截图");
    // 位次沿用「第 N 位」口径
    expect(screen.getByTestId("queue-position-11").textContent).toBe("第1位");
    expect(screen.getByTestId("queue-position-12").textContent).toBe("第2位");
    expect(screen.getByTestId("queue-position-13").textContent).toBe("第3位");
    // 逐条三钮（行内作用域）
    for (const id of [11, 12, 13]) {
      const row = screen.getByTestId(`queue-row-${id}`);
      expect(within(row).getByTestId("queue-jump").textContent).toContain("立即发送");
      expect(within(row).getByTestId("queue-edit").textContent).toContain("修改");
      expect(within(row).getByTestId("queue-retract").textContent).toContain("撤回");
    }
    // 底部说明必须存在且不承诺无证据的自动接力（具体文案由 C00 回归用例约束）
    const hintText = screen.getByTestId("queue-hint").textContent ?? "";
    expect(hintText.length).toBeGreaterThan(0);
    expect(/空闲时将按序自动发送/.test(hintText)).toBe(false);
  });

  // C00 独立复审：通用队列的「空闲时将按序自动发送」暗示有生产回合证据支撑的自动接力，
  // 但 scan_bus::publish 在生产构建下 relay_observations 恒空——通用来源没有自动出站证据。
  // 回归：非空通用队列的说明不得承诺自动放行，逐条「立即发送」手动入口必须保留。
  it("C00：通用队列非空时底部说明不承诺自动接力，仍保留逐条「立即发送」手动入口", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1 })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-7");

    const hint = screen.getByTestId("queue-hint").textContent ?? "";
    expect(hint.length).toBeGreaterThan(0);
    // 要么完全不提「自动」，要么明确否定（不会/不/未/无自动…）；
    // 「空闲时将按序自动发送」这类肯定式承诺一律不接受。
    expect(!hint.includes("自动") || /不会自动|不自动|未自动|无自动|不保证自动/.test(hint)).toBe(
      true
    );

    // 手动入口仍在：每条队列项各自的「立即发送」按钮可用（无自动接力也要能人工放行）
    const jump = within(screen.getByTestId("queue-row-7")).getByTestId("queue-jump");
    expect(jump.textContent).toContain("立即发送");
    expect((jump as HTMLButtonElement).disabled).toBe(false);
  });

  it("逐条操作带对 id：第二条立即发送 / 第三条撤回 / 第一条修改（放回正文去前缀）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = threeQueueItems();
    routes.jump = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-11");
    // 第二条「立即发送」→ jump 携带 itemId 12；成功后该行移除、他行保留
    fireEvent.click(within(screen.getByTestId("queue-row-12")).getByTestId("queue-jump"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-12")).toBeNull());
    const jumpCall = fetchMock.mock.calls.find((c: unknown[]) =>
      String(c[0]).includes("/session-queue/jump")
    );
    expect(JSON.parse(String((jumpCall![1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 12,
      interruptConfirmed: false,
    });
    expect(screen.getByTestId("queue-row-11")).toBeTruthy();
    expect(screen.getByTestId("queue-row-13")).toBeTruthy();
    // 第三条「撤回」→ retract 携带 itemId 13
    fireEvent.click(within(screen.getByTestId("queue-row-13")).getByTestId("queue-retract"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-13")).toBeNull());
    const retractCalls = fetchMock.mock.calls.filter((c: unknown[]) =>
      String(c[0]).includes("/session-queue/retract")
    );
    expect(JSON.parse(String((retractCalls[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 13,
    });
    // 第一条「修改」→ retract 携带 itemId 11；放回正文剥离 [mobile] **尾**签名
    // （行 content 是服务端 compose 后的带签名文本，不剥则重发二次叠加）
    fireEvent.click(within(screen.getByTestId("queue-row-11")).getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-11")).toBeNull());
    const retractCallsAfterEdit = fetchMock.mock.calls.filter((c: unknown[]) =>
      String(c[0]).includes("/session-queue/retract")
    );
    expect(retractCallsAfterEdit).toHaveLength(2);
    expect(JSON.parse(String((retractCallsAfterEdit[1][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      itemId: 11,
    });
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "这是一条超过十二个字符的长消息需要截断显示"
    );
    // 列表清空 → 列表与说明整体退场
    expect(screen.queryByTestId("queue-list")).toBeNull();
  });

  it("发送入队即时反馈：queued 回执不渲染 chip（单回执槽让位列表），乐观行立即在场", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.queue = [];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "刚入队的消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const row = await screen.findByTestId("queue-row-7");
    expect(screen.getByTestId("queue-position-7").textContent).toBe("第1位");
    expect(row.textContent).toContain("刚入队的消息");
    // 单回执槽：queued 态不再渲染回执 chip（由列表取代）；底部说明在场
    expect(screen.queryByTestId("send-receipt-queued")).toBeNull();
    expect(screen.getByTestId("queue-hint")).toBeTruthy();
  });
});

// ==== D8：列表消费收敛与轮询生命周期（复用 3s 通道）====
describe("多列队 UI（D8）：列表消费收敛与轮询生命周期", () => {
  it("轮询发现我方条目消失（他条仍在）→ gone 留痕 + 我方行移除他条保留；列表全空 → 轮询停止", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 7, position: 1 };
    routes.queue = [];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "我方的长任务" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    // 轮询一：我方条目已被消费（他端 flush / 桌面处理），他条仍在 → gone 中性留痕，
    // 我方行随权威列表移除、他条保留可操作
    routes.queue = [
      queueItem({
        id: 9,
        position: 1,
        content: "他端排的队 [mobile 台式机]",
        deliveryState: "ready",
      }),
    ];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    const gone = screen.getByTestId("send-receipt-gone");
    expect(gone.textContent).toContain("电脑端");
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    expect(screen.getByTestId("queue-row-9")).toBeTruthy();
    // 轮询二：列表全空 → 行清空、轮询停止（interval 清除：再推进时间无新调用）
    routes.queue = [];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(screen.queryByTestId("queue-list")).toBeNull();
    const before = queueListCalls();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(queueListCalls()).toBe(before);
  });
});

// ==== D8：单回执槽独立性（最近发送的终态回执与列表并存）====
describe("多列队 UI（D8）：单回执槽独立性", () => {
  /** 挂载即有两条既有队列的公共前缀 */
  async function renderWithExistingQueue() {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 21, position: 1, content: "既有甲", deliveryState: "ready" }),
      queueItem({ id: 22, position: 2, content: "既有乙", deliveryState: "ready" }),
    ];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-21");
  }

  it("最近发送 failed：红 chip 与既有列表并存（列表不因失败回执消失）", async () => {
    await renderWithExistingQueue();
    routes.send = { status: "failed", error: "定位终端失败" };
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "新消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-failed")).toBeTruthy();
    expect(screen.getByTestId("queue-row-21")).toBeTruthy();
    expect(screen.getByTestId("queue-row-22")).toBeTruthy();
    expect(screen.getByTestId("queue-hint")).toBeTruthy();
  });

  it("最近发送 submitted/delivered：中性/绿色 chip 与既有列表并存", async () => {
    await renderWithExistingQueue();
    routes.send = { status: "submitted" };
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "消息一" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeTruthy();
    expect(screen.getByTestId("queue-row-21")).toBeTruthy();
    routes.send = { status: "delivered" };
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "消息二" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    expect(screen.getByTestId("queue-row-22")).toBeTruthy();
  });
});

// ==== T4 复评（I1/M1/I2）：轮询在途快照的时序防御 ====
// 时序窗模拟：queueHang 让 tick GET 挂起 → 本地做一次认知翻转（入队/撤回/换会话）
// → releaseQueue 放行「早于翻转发起」的旧快照，验证其被整份作废。
describe("多列队 UI（D8）复评：在途 tick 快照时序防御", () => {
  it("I1 发送入队后，早于入队发起的在途 tick 快照到货 → 整份作废：乐观行不抹、不假收敛 gone、轮询不停摆", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    // 挂载即有既有条目（先让轮询转起来，才能制造「早于入队发出的 GET」）
    routes.queue = [queueItem({ id: 9, position: 1, content: "既有条目", deliveryState: "ready" })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync(); // 挂载拉取落地 → 列表 [9]，轮询启动
    routes.queueHang = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000); // tick1 GET 发出并挂起（早于下面的入队）
    });
    // tick1 在途期间发送入队：乐观行 X 上板，本地「X 在队」认知成立（晚于 tick1 发起）
    routes.send = { status: "queued", itemId: 7, position: 2 };
    routes.queueHang = false;
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "新入队条目" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    // 放行 tick1 的旧快照：不含 X（入队前的服务端视图）→ 整份作废——
    // 不抹乐观行、不落假 gone（否则 X 实际仍在队、转闲会被 flush，用户重发=重复注入）
    await act(async () => {
      releaseQueue!(
        new Response(
          JSON.stringify({
            hostId: DEFAULT_TEST_HOST_ID,
            items: [queueItem({ id: 9, position: 1, deliveryState: "ready" })],
          }),
          {
            status: 200,
          }
        )
      );
    });
    expect(screen.getByTestId("queue-row-7")).toBeTruthy();
    expect(screen.queryByTestId("send-receipt-gone")).toBeNull();
    expect(screen.getByTestId("queue-row-9")).toBeTruthy(); // 旧视图未整表覆盖回退
    // 下一轮（晚于入队发起）的快照正常应用：权威列表上板、轮询自愈未停摆
    routes.queue = [
      queueItem({ id: 9, position: 1, content: "既有条目", deliveryState: "ready" }),
      queueItem({ id: 7, position: 2, content: "新入队条目", deliveryState: "ready" }),
    ];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(screen.getByTestId("queue-position-7").textContent).toBe("第2位");
  });

  it("I1/M1 撤回确认出队后，早于撤回发起的在途 tick 快照到货 → 不复活幽灵行", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.queue = [queueItem({ id: 7, position: 1, content: "待撤条目", deliveryState: "ready" })];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync(); // 挂载拉取 → 行 7 在列，轮询启动
    routes.queueHang = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000); // tick1 GET 发出并挂起（早于撤回）
    });
    // 撤回确认（{ok:true} 快路径）：行移除 + 本地「该条不在队」认知成立
    routes.queueHang = false;
    fireEvent.click(within(screen.getByTestId("queue-row-7")).getByTestId("queue-retract"));
    await flushAsync();
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
    // 放行 tick1 旧快照（仍显示该条在队）→ 作废，幽灵行不得复活
    await act(async () => {
      releaseQueue!(
        new Response(
          JSON.stringify({
            hostId: DEFAULT_TEST_HOST_ID,
            items: [queueItem({ id: 7, position: 1, content: "待撤条目", deliveryState: "ready" })],
          }),
          { status: 200 }
        )
      );
    });
    expect(screen.queryByTestId("queue-row-7")).toBeNull();
  });

  it("I2 换会话时在途 tick 响应到货 → 旧会话的行不落入新会话（alive 会话换防）", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 9, position: 1, content: "旧会话的队列条目", deliveryState: "ready" }),
    ];
    const view = render(<MessageComposer session={{ id: "sess-1" }} />);
    await flushAsync(); // sess-1 挂载拉取 → [9]，轮询启动
    routes.queueHang = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000); // sess-1 的 tick GET 发出并挂起
    });
    // 换会话：旧 tick effect 清理（alive=false）+ sess-2 挂载拉取（空列表）。
    // 按 SessionDetail 同款 keyed remount（无 key 时 currentTargetIdentityRef 停在
    // sess-1，sess-2 的 send-info 被归属守卫丢弃 → 空 DOM 虚假通过）。
    routes.queueHang = false;
    routes.queue = [];
    view.rerender(<MessageComposer key="sess-2" session={{ id: "sess-2" }} />);
    await flushAsync(); // sess-2 的 send-info + 挂载队列拉取落地（微任务冲刷，假定时器下不用 findBy）
    expect(screen.getByTestId("composer-input")).toBeTruthy(); // sess-2 渲染就绪（断言才有意义）
    // 放行 sess-1 的在途 tick 快照（含旧会话条目）→ alive 守卫作废，不落入 sess-2
    await act(async () => {
      releaseQueue!(
        new Response(
          JSON.stringify({
            hostId: DEFAULT_TEST_HOST_ID,
            items: [
              queueItem({
                id: 9,
                position: 1,
                content: "旧会话的队列条目",
                deliveryState: "ready",
              }),
            ],
          }),
          { status: 200 }
        )
      );
    });
    expect(screen.queryByTestId("queue-row-9")).toBeNull();
    expect(screen.queryByTestId("queue-list")).toBeNull();
  });
});

// ==== 丁T3 裁2：签名后置（尾部）——预览与「修改」回填剥**尾**签名 ====
describe("丁T3 签名后置：尾部签名剥离", () => {
  it("预览剥尾部签名：真机形态 `{正文} [mobile 设备名]` 不得在预览里残留签名", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({
        id: 31,
        position: 1,
        content: "这是一条超过十二个字符的长消息 [mobile iPhone 15]",
        deliveryState: "ready",
      }),
      queueItem({
        id: 32,
        position: 2,
        content: "短消息 [mobile iPhone 15]",
        deliveryState: "ready",
      }),
    ];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const row31 = await screen.findByTestId("queue-row-31");
    expect(row31.textContent).toContain("这是一条超过十二个字符的…");
    expect(row31.textContent).not.toContain("[mobile");
    expect(screen.getByTestId("queue-row-32").textContent).not.toContain("[mobile");
    expect(screen.getByTestId("queue-row-32").textContent).toContain("短消息");
  });

  it("「修改」回填剥尾部签名（防重发二次叠加）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({
        id: 41,
        position: 1,
        content: "跑个长任务 [mobile 测试机]",
        deliveryState: "ready",
      }),
    ];
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("queue-row-41");
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-41")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("跑个长任务");
  });

  it("正文里中段的 [mobile…] 字样**不误剥**（只剥形态完整的尾签名——与 Rust 同口径）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({
        id: 42,
        position: 1,
        content: "看看 [mobile X] 这个标签怎么写 [mobile 测试机]",
        deliveryState: "ready",
      }),
    ];
    render(<MessageComposer session={{ id: "sess-2" }} />);
    await screen.findByTestId("queue-row-42");
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-42")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "看看 [mobile X] 这个标签怎么写"
    );
  });

  it("无签名的队列条目（斜杠命令裸注入形态）原样回填，不被剥离改造", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.queue = [
      queueItem({ id: 43, position: 1, content: "/permissions", deliveryState: "ready" }),
    ];
    render(<MessageComposer session={{ id: "sess-3" }} />);
    await screen.findByTestId("queue-row-43");
    fireEvent.click(screen.getByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-43")).toBeNull());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "/permissions"
    );
  });
});

// ==== UI-3：卡片在场分流——审批/问答都只经各自卡片处理，普通 composer 不再作答 ====
describe("卡片在场分流：审批拦截 / 问答只指路问答案卡 / 不可作答拦截", () => {
  it("审批卡在场：发送被拦截（零 /session-send 调用）+ 回执提示用卡片按钮 + 输入保留", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.approveOptions = { available: true };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await screen.findByTestId("composer-card-presence");
    expect(screen.getByTestId("composer-card-presence").getAttribute("data-presence")).toBe(
      "approve"
    );
    fireEvent.change(input, { target: { value: "帮我改一下" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const chip = await screen.findByTestId("send-receipt-blocked");
    expect(chip.textContent).toContain("终端等待审批，请用卡片按钮");
    expect(sendCalls()).toHaveLength(0);
    expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("帮我改一下");
  });

  it("问答可自由作答（单题单选）：普通 composer 只指路问答案卡，发送禁用且零问答/正文 POST", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.questionInfo = freeTextQuestionInfo();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    const presence = await screen.findByTestId("composer-card-presence");
    expect(presence.getAttribute("data-presence")).toBe("questionFreeText");
    // 提示去处，不再承诺「作为回答发送」。
    expect(presence.textContent).toContain("请在问答卡中作答");
    expect(input.placeholder).toBe("请在问答卡中作答；此处内容会保留为草稿");
    fireEvent.change(input, { target: { value: "构建产物放 dist" } });
    const send = screen.getByTestId("composer-send") as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.click(send);
    await flushAsync();
    // 唯一可操作表单是问答卡：两个写端点都零调用，草稿保留。
    expect(answerCalls()).toHaveLength(0);
    expect(sendCalls()).toHaveLength(0);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "构建产物放 dist"
    );
  });

  it("answerable 缺省（旧后端兼容）：freeText=true 单题仍只指路问答案卡，零 POST", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.questionInfo = {
      available: true,
      freeText: true,
      questions: [{ question: "接下来做什么？", multiSelect: false }],
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await screen.findByTestId("composer-card-presence");
    fireEvent.change(input, { target: { value: "继续" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(answerCalls()).toHaveLength(0);
    expect(sendCalls()).toHaveLength(0);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("继续");
  });

  it("问答不可自由作答（多题）：发送拦截并提示去问答案卡/终端，零问答/正文 POST", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.questionInfo = {
      available: true,
      answerable: true,
      freeText: true,
      questions: [
        { question: "第一题？", multiSelect: false },
        { question: "第二题？", multiSelect: false },
      ],
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await flushAsync();
    fireEvent.change(input, { target: { value: "随便答" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const chip = await screen.findByTestId("send-receipt-blocked");
    expect(chip.textContent).toContain("请在问答卡中作答");
    expect(answerCalls()).toHaveLength(0);
    expect(sendCalls()).toHaveLength(0);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("随便答");
  });

  it("问答不可自由作答（freeText=false）：同样拦截，零问答/正文 POST", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.questionInfo = {
      available: true,
      answerable: true,
      freeText: false,
      questions: [{ question: "选一个？", multiSelect: false }],
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await flushAsync();
    fireEvent.change(input, { target: { value: "自由文本" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-blocked");
    expect(answerCalls()).toHaveLength(0);
    expect(sendCalls()).toHaveLength(0);
  });
});

describe("MessageComposer：Codex 动作账本与队列刷新", () => {
  /** 真实后端回执回显请求 actionId；夹具按请求体生成，不写死假身份。 */
  const unknownReceipt = (body: Record<string, unknown>) => ({
    status: "desktop_ipc",
    receipt: {
      actionId: body.actionId,
      delivery: "unknown_delivery",
      route: "desktop_ipc",
      turnId: null,
      envelopeId: "env-1",
      reasonCode: "ipc_timeout",
    },
  });

  it("unknown 回执保留核对锚，但下一条新发送必须换新 actionId（不复用旧 ID）", async () => {
    installFetch();
    routes.info = sendInfo({ channels: ["headless_codex_queue"] });
    routes.send = unknownReceipt;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "第一条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    // S5：unknown → 待确认面板接管（检查是否送达 / 报告问题；无普通重试）
    expect(await screen.findByTestId("codex-recovery-panel")).toBeTruthy();

    // 用户明确再发一条新动作：正文没清空（unknown 不假清），actionId 必须换新
    fireEvent.change(input, { target: { value: "第二条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(2));
    const first = JSON.parse(String(sendCalls()[0][1]?.body));
    const second = JSON.parse(String(sendCalls()[1][1]?.body));
    expect(first.actionId).toBeTruthy();
    expect(second.actionId).toBeTruthy();
    expect(second.actionId).not.toBe(first.actionId);
  });

  it("403 headless_disabled 显示服务端 reason（不是裸 session-send 403）", async () =>
    withEn(async () => {
      installFetch();
      routes.info = sendInfo({ channels: ["headless_codex_queue"] });
      routes.sendStatus = 403;
      routes.sendBody = {
        error: "headless_disabled",
        reasonCode: "headless_disabled",
        reason: "无头通道未开启，请在电脑端 Tuvis 设置中开启",
      };
      render(<MessageComposer session={{ id: "sess-1" }} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "兼容发送" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      const chip = await screen.findByTestId("send-receipt-failed");
      // en 环境下 reasonCode 必须本地化（后端 reason 只有中文，不能原样透出）
      expect(chip.textContent).toContain("Headless channel is off");
      expect(chip.textContent).not.toContain("无头通道未开启");
      expect(chip.textContent).not.toContain("session-send 403");
    }));

  it("codex_queued 回执触发 onQueueChanged（本地队列刷新不依赖 Desktop 新帧）", async () => {
    installFetch();
    routes.info = sendInfo({ channels: ["headless_codex_queue"] });
    // 真实后端契约：codex_queued 的 actionId 原样回显请求锚（不是固定夹具 ID）。
    let requestedActionId: string | undefined;
    routes.send = (body) => {
      requestedActionId = typeof body.actionId === "string" ? body.actionId : undefined;
      return { status: "codex_queued", actionId: body.actionId, position: 2 };
    };
    const onQueueChanged = vi.fn();
    render(<MessageComposer session={{ id: "sess-1" }} onQueueChanged={onQueueChanged} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "排队" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-codex-queued")).toBeTruthy();
    expect(requestedActionId).toBeTruthy();
    await waitFor(() => expect(onQueueChanged).toHaveBeenCalled());
  });

  it("desktop_ipc 终态回执同样触发 onQueueChanged（条目出队）", async () => {
    installFetch();
    routes.info = sendInfo({ channels: ["headless_codex_queue"] });
    // 真实后端回执回显请求 actionId（夹具按请求体生成，不写死假身份）
    routes.send = (body) => ({
      status: "desktop_ipc",
      receipt: {
        actionId: body.actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-1",
        envelopeId: "env-2",
        reasonCode: null,
      },
    });
    const onQueueChanged = vi.fn();
    render(<MessageComposer session={{ id: "sess-1" }} onQueueChanged={onQueueChanged} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "直发" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-codex-accepted")).toBeTruthy();
    await waitFor(() => expect(onQueueChanged).toHaveBeenCalled());
  });
});

// ============================================================
// H12：App 形态零终端探针（投影/原生端点是唯一来源）
// ============================================================

describe("MessageComposer：H12 App 形态零终端探针", () => {
  it("h12_app_form_skips_terminal_probes_and_sends_plain_message", async () => {
    installFetch();
    routes.info = sendInfo();
    // 终端探针若被调用会命中下面的"在场"载荷（旧 proposed_plan 会误拦 App 发送）
    routes.approveOptions = {
      available: true,
      options: [{ label: "Approve", description: "" }],
      verifiedWith: "t",
      currentVersion: null,
      drift: false,
    };
    routes.questionInfo = { available: true, questions: [] };
    routes.send = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} disableTerminalProbes />);
    const input = await screen.findByTestId("composer-input");
    await act(async () => {
      await Promise.resolve();
    });
    const probeCalls = fetchMock.mock.calls.filter(([u]) => {
      const url = String(u);
      return url.includes("/session-approve-options") || url.includes("/session-question");
    });
    expect(probeCalls).toHaveLength(0);
    fireEvent.change(input, { target: { value: "App 里正常发消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    // 不因终端探针在场而拦截
    expect(screen.queryByTestId("send-receipt-blocked")).toBeNull();
  });
});

// ============================================================
// T05：composer 主按钮按状态切换（spec §5 发送与停止）
// 停止走页面共享控制器（Harness 挂真实 useCodexTurnControl）；
// 「HTTP 投递中」（sending）与「模型回合运行」（turnRunning）是两个状态。
// ============================================================

/** 运行中投影夹具（T03 三元组齐备：新鲜 + runtime active + interrupt.allowed + 活动回合） */
function activeStopProjection(over: Record<string, unknown> = {}): ThreadProjection {
  return {
    threadId: "th-stop",
    revision: 7,
    stale: false,
    availability: "controllable",
    capabilities: {
      send: true,
      state: true,
      command: true,
      permissions: false,
      blockingInput: true,
      interrupt: true,
    },
    runtimeStatus: "active",
    contentState: "ready",
    messages: [],
    truncated: false,
    pending: [],
    effectiveOperations: {
      policyRevision: 1,
      operations: {
        interrupt: {
          implemented: true,
          allowed: true,
          requiresAutoAdapt: false,
          evidence: "observed_success",
          reasonCode: null,
        },
      },
    },
    activeTurnId: "turn-A",
    ...over,
  } as ThreadProjection;
}

/** 挂真实停止控制器的 Harness（SessionDetail 持有方式的组件级等价） */
function StopHarness({
  projection,
  sessionId = "sess-stop",
}: {
  projection: ThreadProjection | null;
  sessionId?: string;
}) {
  const control = useCodexTurnControl(projection, sessionId);
  return (
    <div>
      {/* C04：生产 SessionDetail 恒传 agentType；写请求必须带工具身份。 */}
      <MessageComposer session={{ id: sessionId, agentType: "claude" }} turnControl={control} />
      <span data-testid="hook-stopping">{control.stopping ? "1" : "0"}</span>
      <span data-testid="hook-result">{control.result?.kind ?? ""}</span>
    </div>
  );
}

/** POST /codex/turn/interrupt 请求体序列 */
function interruptBodies(): string[] {
  return fetchMock.mock.calls
    .filter(([u]) => String(u).includes("/codex/turn/interrupt"))
    .map(([, init]) => String((init as RequestInit | undefined)?.body ?? ""));
}

/** 上传一个就绪附件（走 + 钮同链路；FakeXHR 即时 respond） */
async function attachReadyFile(name = "a.png") {
  routes.attach = { path: `E:/proj/.tuvis-attachments/s/1-${name}`, size: 1 };
  fireEvent.change(screen.getByTestId("attach-file-input"), {
    target: { files: [new File(["x"], name, { type: "image/png" })] },
  });
  await screen.findByTestId("attachment-chips");
}

describe("R07 MessageComposer 附件提交批次", () => {
  // C04 / C-1：附件上传需完整目标身份（主机 + 工具）。
  beforeEach(() => installConfirmedTarget({ sessions: [["sess-1", "claude"]] }));
  afterEach(() => resetConfirmedTarget());
  it("A 提交后 B 仍上传；B 删除后同名重加的新 ID 不被旧成功清理", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.sendHang = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    await attachReadyFile("a.png");
    fireEvent.change(input, { target: { value: "A 正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();

    routes.attachHang = true;
    await attachReadyFile("b.png");
    expect(screen.getByText(/上传中：b.png/)).toBeTruthy();
    releaseSend!(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
    await flushAsync();
    expect(screen.queryByText("a.png")).toBeNull();
    expect(screen.getByText(/上传中：b.png/)).toBeTruthy();

    releaseAttach!(new Response(JSON.stringify({ path: "E:/b.png", size: 1 }), { status: 200 }));
    routes.attachHang = false;
    await flushAsync();
    fireEvent.change(input, { target: { value: "B 正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    fireEvent.click(screen.getByRole("button", { name: "移除附件 b.png" }));
    await attachReadyFile("b.png");
    releaseSend!(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
    await flushAsync();
    expect(screen.getByText("b.png")).toBeTruthy();
    expect(sendCalls()).toHaveLength(2);
  });
});

describe("MessageComposer：T05 主按钮按状态切换（停止/发送）", () => {
  // ---- 表驱动反例（spec §5 状态表）----

  it("table_active_empty_stop：active+空白文本+无附件+明确目标 → 主按钮=停止且 enabled；仅渲染绝不发停止", async () => {
    installFetch();
    routes.info = sendInfo();
    const { rerender } = render(<StopHarness projection={activeStopProjection()} />);
    const stop = await screen.findByTestId("composer-stop");
    // 简报逐字断言：active、空稿、明确目标 → enabled；仅渲染绝不发停止
    expect(screen.getByTestId("composer-stop")).toBeEnabled();
    expect(interruptBodies()).toEqual([]);
    expect(stop.textContent).toBe("停止");
    // 主按钮切换：发送按钮不并存
    expect(screen.queryByTestId("composer-send")).toBeNull();
    // 回合转 idle → 主按钮回到发送（空闲+无内容 = 禁用的发送），停止面消失
    rerender(
      <StopHarness
        projection={activeStopProjection({ runtimeStatus: "idle", activeTurnId: null })}
      />
    );
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(interruptBodies()).toEqual([]);
  });

  it("table_active_text_send：active+有文字 → 主按钮=发送（不渲染停止主按钮）；发送仍走既有提交", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    render(<StopHarness projection={activeStopProjection()} />);
    await screen.findByTestId("composer-input");
    // 无草稿时主按钮是停止；输入文字即切回发送
    expect(screen.queryByTestId("composer-send")).toBeNull();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "排队新意见" } });
    const send = screen.getByTestId("composer-send") as HTMLButtonElement;
    expect(send.disabled).toBe(false);
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    // 发送仍走既有提交规则（不是打断）
    fireEvent.click(send);
    await screen.findByTestId("send-receipt-delivered");
    expect(sendCalls()).toHaveLength(1);
    expect(interruptBodies()).toEqual([]);
  });

  it("table_active_attachment_send：active+仅附件（文字空）→ 不回落停止，主按钮=发送（沿用既有禁用规则）；有附件不误触停止", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<StopHarness projection={activeStopProjection()} />);
    await screen.findByTestId("composer-input");
    await attachReadyFile();
    // 附件 = 草稿：绝不回落到停止主按钮
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    // 主按钮是发送；附件单独发送沿用既有规则（正文必填 → 禁用，不因文字空改发停止）
    const send = screen.getByTestId("composer-send") as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    expect(interruptBodies()).toEqual([]);
    // C11：紧凑停止钮整体移除——有附件也只有唯一发送主位，没有第二个停止入口
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(document.querySelectorAll("[data-primary-action]")).toHaveLength(1);
  });

  it("table_idle_empty_disabled：idle+空内容 → 禁用的发送、无停止面（主表第四行）", async () => {
    installFetch();
    routes.info = sendInfo();
    render(
      <StopHarness
        projection={activeStopProjection({ runtimeStatus: "idle", activeTurnId: null })}
      />
    );
    await screen.findByTestId("composer-input");
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(screen.queryByTestId("composer-stop-unavailable")).toBeNull();
    expect(interruptBodies()).toEqual([]);
  });

  it("shared_primary_slot：每个状态只渲染一个主位，图标/标签/可访问名称/回调同步", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<StopHarness projection={activeStopProjection()} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;

    const primaryCount = () => document.querySelectorAll("[data-primary-action]").length;
    const primary = () => document.querySelector("[data-primary-action]") as HTMLButtonElement;

    // 运行 + 空：主位 = 终止（唯一；发送主位不并存）
    expect(primaryCount()).toBe(1);
    expect(primary().dataset.primaryMode).toBe("stop");
    expect(primary().dataset.primaryIcon).toBe("stop");
    expect(primary().getAttribute("aria-label")).toBe("停止");
    expect(primary().textContent).toBe("停止");
    expect(screen.queryByTestId("composer-send")).toBeNull();

    // 输入草稿 → 主位切回发送；C11：不再有任何非主位的紧凑停止入口
    fireEvent.change(input, { target: { value: "运行中排队一条" } });
    expect(primaryCount()).toBe(1);
    expect(primary().dataset.primaryMode).toBe("send");
    expect(primary().dataset.primaryIcon).toBe("send");
    expect(primary().getAttribute("aria-label")).toBe("发送");
    expect(primary().textContent).toBe("发送");
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(screen.queryByTestId("composer-stop")).toBeNull();

    // 清空草稿 → 再次只剩终止主位
    fireEvent.change(input, { target: { value: "" } });
    expect(primaryCount()).toBe(1);
    expect(primary().dataset.primaryMode).toBe("stop");
    expect(screen.queryByTestId("composer-send")).toBeNull();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(interruptBodies()).toEqual([]);
  });

  // ---- 不可执行停止的三种就近短状态（spec §5 最后行）----

  it("table_unexecutable_no_stop：stale / 无 activeTurnId / interrupt 不允许 → 不提供可执行停止，就近显示短状态", async () => {
    installFetch();
    routes.info = sendInfo();
    // ① stale：目标视为过期
    const r1 = render(<StopHarness projection={activeStopProjection({ stale: true })} />);
    await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.getByTestId("composer-stop-unavailable")).toBeTruthy();
    expect(screen.getByTestId("composer-send")).toBeDisabled(); // 空稿 → 既有禁用规则
    // T11：来源未完成 D24 终止核验 → 保留旧降级（唯一主位是禁用的发送，不是
    // 不可执行的终止）；共享真值表的「禁用终止」在组件用例与 T17 样板中覆盖。
    expect(document.querySelectorAll("[data-primary-action]")).toHaveLength(1);
    expect(screen.getByTestId("composer-send").dataset.primaryMode).toBe("send");
    expect(screen.getByTestId("composer-send").dataset.primaryReason).toBe("stop_unavailable");
    r1.unmount();
    // ② 无目标（activeTurnId 缺失 = 目标不明）
    const r2 = render(<StopHarness projection={activeStopProjection({ activeTurnId: null })} />);
    await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.getByTestId("composer-stop-unavailable")).toBeTruthy();
    r2.unmount();
    // ③ 能力不足（interrupt.allowed=false：旧载荷/资格门关闭）
    const r3 = render(
      <StopHarness
        projection={activeStopProjection({
          effectiveOperations: {
            policyRevision: 1,
            operations: {
              interrupt: {
                implemented: true,
                allowed: false,
                requiresAutoAdapt: false,
                evidence: "observed_success",
                reasonCode: "operation_runtime_unknown",
              },
            },
          },
        })}
      />
    );
    await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.getByTestId("composer-stop-unavailable")).toBeTruthy();
    r3.unmount();
    // 三种形态都零打断请求（不提供可执行的停止 = 连试探都不发）
    expect(interruptBodies()).toEqual([]);
  });

  it("table_no_projection：投影未达（非 Codex App 形态/连接中）→ 无任何停止面，行为与既有版本一致", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<StopHarness projection={null} />);
    const input = await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(screen.queryByTestId("composer-stop-unavailable")).toBeNull();
    // 发送路径零回归
    fireEvent.change(input, { target: { value: "普通会话" } });
    expect(screen.getByTestId("composer-send")).toBeEnabled();
  });

  // ---- 定序反例 ----

  it("seq_frozen_turn：点停止冻结 turn A → 镜像出现 B → 在途请求载荷仍是 A（旧请求不能停止 B）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.interruptHang = true;
    const { rerender } = render(<StopHarness projection={activeStopProjection()} />);
    fireEvent.click(await screen.findByTestId("composer-stop"));
    // 挂起中：请求已带 turn-A
    await waitFor(() =>
      expect(interruptBodies()).toEqual(['{"sessionId":"sess-stop","turnId":"turn-A"}'])
    );
    expect(screen.getByTestId("hook-stopping").textContent).toBe("1");
    // 停止在飞期间镜像出现新回合 B：目标不得被改写（请求早已定格 A）
    rerender(
      <StopHarness projection={activeStopProjection({ revision: 8, activeTurnId: "turn-B" })} />
    );
    await flushAsync();
    expect(interruptBodies()).toEqual(['{"sessionId":"sess-stop","turnId":"turn-A"}']);
    // 放行响应：成功打断 A → 结果如实
    await act(async () => {
      releaseInterrupt!(
        new Response(JSON.stringify({ ok: true, uncertain: false, interruptedTurnId: "turn-A" }), {
          status: 200,
        })
      );
    });
    await flushAsync();
    expect(screen.getByTestId("hook-result").textContent).toBe("interrupted");
    expect(interruptBodies()).toHaveLength(1);
  });

  it("seq_double_click_single_request：stopping 期间双击只发一次打断", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.interruptHang = true;
    render(<StopHarness projection={activeStopProjection()} />);
    const stop = await screen.findByTestId("composer-stop");
    fireEvent.click(stop);
    fireEvent.click(stop); // 双击第二下：stopping 闸 → no-op
    await waitFor(() => expect(interruptBodies()).toHaveLength(1));
    await flushAsync();
    expect(interruptBodies()).toHaveLength(1);
    // 在飞期间按钮禁用（30 秒预算内不诱导重按）
    expect(screen.getByTestId("composer-stop")).toBeDisabled();
    await act(async () => {
      releaseInterrupt!(
        new Response(JSON.stringify({ ok: true, uncertain: false, interruptedTurnId: "turn-A" }), {
          status: 200,
        })
      );
    });
    await flushAsync();
    expect(interruptBodies()).toHaveLength(1);
  });

  it("seq_old_session_receipt_discarded：旧会话停止回执迟到 → 不落新会话（结果状态与会话哨兵一致）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.interruptHang = true;
    const { rerender } = render(
      <StopHarness projection={activeStopProjection()} sessionId="sess-old" />
    );
    fireEvent.click(await screen.findByTestId("composer-stop"));
    await waitFor(() => expect(interruptBodies()).toHaveLength(1));
    // 切换会话：控制器随 sessionId 重置（新会话现场干净）
    rerender(
      <StopHarness
        projection={activeStopProjection({ activeTurnId: "turn-B" })}
        sessionId="sess-new"
      />
    );
    await flushAsync();
    expect(screen.getByTestId("hook-stopping").textContent).toBe("0");
    expect(screen.getByTestId("hook-result").textContent).toBe("");
    // 旧会话的停止响应此刻才到：不得回灌新会话
    await act(async () => {
      releaseInterrupt!(
        new Response(JSON.stringify({ ok: true, uncertain: false, interruptedTurnId: "turn-A" }), {
          status: 200,
        })
      );
    });
    await flushAsync();
    expect(screen.getByTestId("hook-result").textContent).toBe("");
    expect(screen.queryByTestId("composer-stop-uncertain")).toBeNull();
    expect(screen.queryByTestId("composer-stop-no-turn")).toBeNull();
  });

  it("seq_empty_enter_no_stop：空 Enter 不产生停止（Enter 仍只走既有发送路径，本就无 Enter 发送）", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<StopHarness projection={activeStopProjection()} />);
    const input = await screen.findByTestId("composer-input");
    // 主按钮此时是停止；但 Enter 绝不映射成打断
    expect(screen.getByTestId("composer-stop")).toBeTruthy();
    fireEvent.keyDown(input, { key: "Enter" });
    await flushAsync();
    expect(interruptBodies()).toEqual([]);
    expect(sendCalls()).toHaveLength(0);
  });

  // ---- 结果分诊（与真实 API 语义一致；Unknown 不自动重试不自动发稿）----

  it("result_uncertain_honest：uncertain=true → 如实呈现不确定 + 劝阻重按；不自动重试、不自动接着发稿", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.interrupt = {
      ok: true,
      uncertain: true,
      interruptedTurnId: null,
      reasonCode: "timeout",
    };
    render(<StopHarness projection={activeStopProjection()} />);
    fireEvent.click(await screen.findByTestId("composer-stop"));
    const note = await screen.findByTestId("composer-stop-uncertain");
    expect(note.textContent).toContain("不确定");
    expect(note.textContent).toContain("不要连续重按");
    expect(screen.getByTestId("hook-result").textContent).toBe("uncertain");
    // Unknown 纪律：零自动重试、零自动发送
    await flushAsync();
    expect(interruptBodies()).toHaveLength(1);
    expect(sendCalls()).toHaveLength(0);
  });

  it("result_no_turn_not_faked：桌面无可打断回合 → 如实提示，不谎报成功也不报失败", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.interrupt = {
      ok: true,
      uncertain: false,
      interruptedTurnId: null,
      expectedTurnId: null,
    };
    render(<StopHarness projection={activeStopProjection()} />);
    fireEvent.click(await screen.findByTestId("composer-stop"));
    expect(await screen.findByTestId("composer-stop-no-turn")).toBeTruthy();
    expect(screen.queryByTestId("composer-stop-uncertain")).toBeNull();
    expect(screen.queryByTestId("composer-stop-failed")).toBeNull();
  });

  it("result_failed_readable：503 能力不可用 → 停止失败就近呈现，带码文案映射不裸示机器码", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.interruptStatus = 503;
    routes.interruptErrorBody = {
      error: "capability_unavailable",
      reason:
        "CODEX_INTERRUPT_CAPABILITY_UNVERIFIED: 当前桌面 Codex 版本未启用远程停止能力（未完成活体验证），无法远程打断回合",
    };
    render(<StopHarness projection={activeStopProjection()} />);
    fireEvent.click(await screen.findByTestId("composer-stop"));
    const note = await screen.findByTestId("composer-stop-failed");
    expect(note.textContent).toContain("停止失败");
    expect(note.textContent).toContain("未启用远程停止能力");
    expect(note.textContent).not.toContain("CODEX_INTERRUPT_");
    // 失败后不自动重试（重按是用户的决定）
    await flushAsync();
    expect(interruptBodies()).toHaveLength(1);
  });

  it("budget_30s：停止响应挂起 30 秒 → 前台预算到期按「不确定」收尾；迟到响应不覆盖", async () => {
    vi.useFakeTimers();
    installFetch();
    routes.info = sendInfo();
    routes.interruptHang = true;
    render(<StopHarness projection={activeStopProjection()} />);
    await flushAsync(); // fake timers 下不用 findBy（其内部 interval 会被冻结）
    fireEvent.click(screen.getByTestId("composer-stop"));
    await flushAsync();
    expect(screen.getByTestId("hook-stopping").textContent).toBe("1");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    // 预算到期：转圈结束，按不确定呈现（不把「停止 HTTP 等待」冒充停止成功/失败）
    expect(screen.getByTestId("hook-stopping").textContent).toBe("0");
    expect(screen.getByTestId("composer-stop-uncertain")).toBeTruthy();
    // 迟到的原始响应：不得覆盖已呈现的不确定
    await act(async () => {
      releaseInterrupt!(
        new Response(JSON.stringify({ ok: true, uncertain: false, interruptedTurnId: "turn-A" }), {
          status: 200,
        })
      );
    });
    await flushAsync();
    expect(screen.getByTestId("composer-stop-uncertain")).toBeTruthy();
    expect(screen.getByTestId("hook-result").textContent).toBe("uncertain");
  });

  // ---- 「HTTP 投递中」≠「模型回合运行」；草稿紧凑停止入口 ----

  it("two_states_sending_not_busy_stop：HTTP 投递中（sending）不停用停止入口——停止可用性只看回合运行态+canStop", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.sendHang = true;
    render(<StopHarness projection={activeStopProjection()} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "投递中的消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    // HTTP 投递中 chip 在场（sending=true 的呈现面）
    expect(screen.getByTestId("send-receipt-delivering")).toBeTruthy();
    // 草稿在 → 主按钮=发送（禁用=发送在飞）；C11：紧凑停止钮已移除，投递中也不另挂停止入口
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(document.querySelectorAll("[data-primary-action]")).toHaveLength(1);
    // 投递在飞期间没有任何打断请求（sending 与回合运行是两个状态）
    expect(interruptBodies()).toEqual([]);
  });

  it("running_with_draft_send_only：运行中+有稿 → 唯一发送主位、无停止钮；点击走既有发送/入队路径，不打断回合", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 9, position: 1 };
    render(<StopHarness projection={activeStopProjection()} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "有草稿的意见" } });
    expect(await screen.findByTestId("composer-send")).toBeEnabled();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(document.querySelectorAll("[data-primary-action]")).toHaveLength(1);

    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-stop",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      text: "有草稿的意见",
    });
    await flushAsync();
    // 点击发送绝不等于打断
    expect(interruptBodies()).toEqual([]);
  });
});

describe("Codex queue edit draft transfer", () => {
  it("fills an empty draft and refuses stale-session transfer", async () => {
    installFetch();
    routes.info = sendInfo();
    const { rerender } = render(
      <MessageComposer
        session={{ id: "sess-1" }}
        editDraft={{ sessionId: "sess-1", actionId: "a1", text: "original" }}
      />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    expect(input.value).toBe("original");
    rerender(
      <MessageComposer
        session={{ id: "sess-1" }}
        editDraft={{ sessionId: "old", actionId: "a2", text: "stale" }}
      />
    );
    expect(input.value).toBe("original");
  });
  it("preserves a new draft until an explicit append or replace choice", async () => {
    installFetch();
    routes.info = sendInfo();
    const { rerender } = render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "new draft" } });
    rerender(
      <MessageComposer
        session={{ id: "sess-1" }}
        editDraft={{ sessionId: "sess-1", actionId: "a1", text: "original" }}
      />
    );
    expect(input.value).toBe("new draft");
    const choice = screen.getByTestId("composer-edit-choice");
    fireEvent.click(within(choice).getAllByRole("button")[1]);
    expect(input.value).toBe("new draft\n\noriginal");
    rerender(
      <MessageComposer
        session={{ id: "sess-1" }}
        editDraft={{ sessionId: "sess-1", actionId: "a2", text: "replace" }}
      />
    );
    fireEvent.click(within(screen.getByTestId("composer-edit-choice")).getAllByRole("button")[0]);
    expect(input.value).toBe("replace");
  });
});

it("parent-owned edit queue survives composer remount and acknowledges consumed drafts", async () => {
  installFetch();
  routes.info = sendInfo();
  const requests = [
    { sessionId: "sess-1", actionId: "A", text: "alpha" },
    { sessionId: "sess-1", actionId: "B", text: "beta" },
  ];
  let text = "new";
  let pending = [...requests];
  const props = () => ({
    session: { id: "sess-1" },
    draftText: text,
    onDraftTextChange: (update: React.SetStateAction<string>) => {
      text = typeof update === "function" ? update(text) : update;
    },
    editDraft: pending[0],
    onEditDraftConsumed: (actionId: string) => {
      pending = pending.filter((d) => d.actionId !== actionId);
    },
  });
  const view = render(<MessageComposer {...props()} />);
  await screen.findByTestId("composer-input");
  expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("new");
  view.rerender(<MessageComposer key="split" {...props()} />);
  await screen.findByTestId("composer-edit-choice");
  fireEvent.click(within(screen.getByTestId("composer-edit-choice")).getAllByRole("button")[1]);
  expect(text).toBe("new\n\nalpha");
  expect(pending.map((d) => d.actionId)).toEqual(["B"]);
  view.rerender(<MessageComposer key="normal" {...props()} />);
  await screen.findByTestId("composer-edit-choice");
  fireEvent.click(within(screen.getByTestId("composer-edit-choice")).getAllByRole("button")[1]);
  expect(text).toBe("new\n\nalpha\n\nbeta");
  expect(pending).toHaveLength(0);
  text = "";
  view.rerender(<MessageComposer key="sent" {...props()} />);
  expect(((await screen.findByTestId("composer-input")) as HTMLTextAreaElement).value).toBe("");
  expect(screen.queryByTestId("composer-edit-choice")).toBeNull();
});

// ==== C11：附件入口偏好（只拦新增，不清已有批次）====
describe("C11 MessageComposer 附件入口偏好", () => {
  // C04 / C-1：附件上传需完整目标身份（主机 + 工具）。
  beforeEach(() => installConfirmedTarget({ sessions: [["sess-1", "claude"]] }));
  afterEach(() => resetConfirmedTarget());
  beforeEach(() => {
    localStorage.clear();
    setRemotePreferencesScope("https://c11-composer.example");
  });
  afterEach(() => {
    setRemotePreferencesScope(null);
    localStorage.clear();
  });

  const disableEntry = () => act(() => void updateRemotePreferences({ attachmentEntry: false }));
  const enableEntry = () => act(() => void updateRemotePreferences({ attachmentEntry: true }));
  const uploadRequests = () => attachOpens.length;
  const imageFile = (name: string) => new File(["x"], name, { type: "image/png" });

  it("attachmentEntry=false：不渲染 attach-add 与 attach-file-input；开启后恢复", async () => {
    installFetch();
    routes.info = sendInfo();
    disableEntry();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("attach-add")).toBeNull();
    expect(screen.queryByTestId("attach-file-input")).toBeNull();
    enableEntry();
    expect(screen.getByTestId("attach-add")).toBeTruthy();
    expect(screen.getByTestId("attach-file-input")).toBeTruthy();
  });

  it("关闭后向输入框粘贴图片：不新增 chip、不发上传请求", async () => {
    installFetch();
    routes.info = sendInfo();
    disableEntry();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    const before = uploadRequests();
    fireEvent.paste(input, {
      clipboardData: { files: [imageFile("clip.png")], getData: () => "" },
    });
    await flushAsync();
    expect(screen.queryByTestId("attachment-chips")).toBeNull();
    expect(uploadRequests()).toBe(before);
  });

  it("开启时粘贴图片仍走上传链路（对照：证明上面的零上传来自开关而非夹具）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.attach = { path: "E:/proj/.tuvis-attachments/s/1-clip.png", size: 1 };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    const before = uploadRequests();
    fireEvent.paste(input, {
      clipboardData: { files: [imageFile("clip.png")], getData: () => "" },
    });
    await screen.findByTestId("attachment-chips");
    expect(uploadRequests()).toBe(before + 1);
  });

  it("关闭瞬间向（仍在 DOM 的）file input 派发 change：不新增 chip、不发上传请求", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    const fileInput = screen.getByTestId("attach-file-input");
    disableEntry();
    // 关闭后入口已卸载；对旧节点的 change 不得导致新增（addFiles 也要自带闸）
    const before = uploadRequests();
    fireEvent.change(fileInput, { target: { files: [imageFile("late.png")] } });
    await flushAsync();
    expect(screen.queryByTestId("attach-file-input")).toBeNull();
    expect(screen.queryByTestId("attachment-chips")).toBeNull();
    expect(uploadRequests()).toBe(before);
  });

  it("已有附件在关闭后仍显示且可移除；重开开关后 + 恢复，已有批次不被清", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<MessageComposer session={{ id: "sess-1" }} />);
    await screen.findByTestId("composer-input");
    await attachReadyFile("keep.png");
    await attachReadyFile("drop.png");
    expect(screen.getByText("keep.png")).toBeTruthy();
    expect(screen.getByText("drop.png")).toBeTruthy();

    disableEntry();
    expect(screen.queryByTestId("attach-add")).toBeNull();
    // 关闭只拦新增：已有 chip 原样在场
    expect(screen.getByText("keep.png")).toBeTruthy();
    expect(screen.getByText("drop.png")).toBeTruthy();
    // 仍可移除
    fireEvent.click(screen.getByRole("button", { name: "移除附件 drop.png" }));
    expect(screen.queryByText("drop.png")).toBeNull();
    expect(screen.getByText("keep.png")).toBeTruthy();

    enableEntry();
    expect(screen.getByTestId("attach-add")).toBeTruthy();
    expect(screen.getByText("keep.png")).toBeTruthy();
  });

  it("关闭附件开关只阻止新拖放，已开始的上传继续完成", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.attachHang = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    const before = uploadRequests();
    fireEvent.drop(input, { dataTransfer: { files: [imageFile("in-flight.png")] } });
    expect(await screen.findByText("上传中：in-flight.png")).toBeTruthy();
    disableEntry();
    fireEvent.drop(input, { dataTransfer: { files: [imageFile("blocked.png")] } });
    expect(screen.getByText("上传中：in-flight.png")).toBeTruthy();
    expect(uploadRequests()).toBe(before + 1);
    expect(screen.queryByText(/blocked\.png/)).toBeNull();
    act(() => {
      releaseAttach!(new Response(JSON.stringify({ path: "E:/in-flight.png", size: 1 })));
    });
    expect(await screen.findByText("in-flight.png")).toBeTruthy();
  });

  it("有已有附件且开关关闭时：正文+附件仍可正常发送（附件随稿，不因开关丢失）", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = await screen.findByTestId("composer-input");
    await attachReadyFile("keep.png");
    disableEntry();
    fireEvent.change(input, { target: { value: "带附件发送" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
    expect(body.text).toContain("带附件发送");
    expect(body.text).toContain("keep.png");
  });
});

// ==== 2026-12-09：Claude 终端来源（CLI）投影运行 + 空稿的主位 ====
describe("Claude 终端来源 运行+空稿 主动作", () => {
  it.each([
    ["stopped", "已停止当前回合。"],
    ["unconfirmed", "无法确认是否已停止，请在终端核对。"],
    ["rejected", "停止请求被拒绝，请核对当前会话。"],
  ] as const)("Claude CLI 预检后单次停止 %s", async (status, copy) => {
    installFetch();
    routes.info = sendInfo();
    routes.stopStatus = status;
    const session = {
      id: "sess-1",
      agentType: "claude",
      form: "cli",
      status: "processing",
      pid: 123,
    } as const;
    render(<MessageComposer expectedHostId={DEFAULT_TEST_HOST_ID} session={session} />);
    const stop = await screen.findByTestId("composer-stop");
    await waitFor(() => expect(stop).toBeEnabled());
    fireEvent.click(stop);
    fireEvent.click(stop);
    expect(await screen.findByText(copy)).toBeTruthy();
    const writes = fetchMock.mock.calls.filter(([url]) => url === "/m/api/v1/session-stop");
    expect(writes).toHaveLength(1);
    expect(JSON.parse(writes[0][1].body)).toEqual({
      expectedHostId: DEFAULT_TEST_HOST_ID,
      agentType: "claude",
      sessionId: "sess-1",
      pid: 123,
      stopToken: "valid",
    });
    expect(stop).toBeDisabled();
  });
  it("Claude 首拍未就绪时在短回合内补查，不代按停止", async () => {
    installFetch();
    routes.info = sendInfo();
    const session = {
      id: "sess-1",
      agentType: "claude",
      form: "cli",
      status: "thinking",
      pid: 123,
    } as const;
    render(<MessageComposer expectedHostId={DEFAULT_TEST_HOST_ID} session={session} />);
    const stop = await screen.findByTestId("composer-stop");
    await waitFor(() =>
      expect(fetchMock.mock.calls.some(([url]) => url === "/m/api/v1/session-stop/preview")).toBe(
        true
      )
    );
    expect(stop).toBeDisabled();
    routes.stopStatus = "stopped";
    await waitFor(() => expect(stop).toBeEnabled(), { timeout: 2500 });
    expect(fetchMock.mock.calls.filter(([url]) => url === "/m/api/v1/session-stop")).toHaveLength(
      0
    );
  });

  it("Claude CLI 更换 PID 后旧令牌失效，有稿时不再预检", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.stopStatus = "stopped";
    const session = {
      id: "sess-1",
      agentType: "claude",
      form: "cli",
      status: "processing",
      pid: 123,
    } as const;
    const { rerender } = render(
      <MessageComposer expectedHostId={DEFAULT_TEST_HOST_ID} session={session} />
    );
    const stop = await screen.findByTestId("composer-stop");
    await waitFor(() => expect(stop).toBeEnabled());
    routes.stopStatus = undefined;
    rerender(
      <MessageComposer expectedHostId={DEFAULT_TEST_HOST_ID} session={{ ...session, pid: 124 }} />
    );
    expect(screen.getByTestId("composer-stop")).toBeDisabled();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "草稿" } });
    rerender(
      <MessageComposer expectedHostId={DEFAULT_TEST_HOST_ID} session={{ ...session, pid: 125 }} />
    );
    expect(screen.getByTestId("composer-send")).toBeTruthy();
    expect(
      fetchMock.mock.calls
        .filter(([url]) => url === "/m/api/v1/session-stop/preview")
        .map(([, init]) => JSON.parse(init.body).pid)
    ).toEqual([123, 124]);
  });
  it("claude_cli_running_empty_shows_disabled_stop_and_hint：主位=禁用的停止（图标/标签/可访问名），就近显示不可停止原因，零停止与零发送", async () => {
    installFetch();
    routes.info = sendInfo();
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "claude", form: "cli", status: "processing" }}
      />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;

    const stop = screen.getByTestId("composer-stop") as HTMLButtonElement;
    // 主位是停止（不是发送），但禁用——远程停止未验证前不提供可执行终止
    expect(stop).toBeDisabled();
    expect(stop.dataset.primaryMode).toBe("stop");
    expect(stop.dataset.primaryIcon).toBe("stop");
    expect(stop.dataset.primaryReason).toBe("stop_unavailable");
    expect(stop.textContent).toBe("停止");
    expect(stop.getAttribute("aria-label")).toBe("停止");
    expect(screen.queryByTestId("composer-send")).toBeNull();
    // 就近原因：现有「远程停止未支持」文案
    expect(screen.getByTestId("composer-stop-unavailable").textContent).toContain(
      "该版本不支持远程停止"
    );
    // 点击禁用主位：零打断、零发送（无停止端点、无键盘注入）
    fireEvent.click(stop);
    await flushAsync();
    expect(interruptBodies()).toEqual([]);
    expect(sendCalls()).toHaveLength(0);
    expect(input.value).toBe("");
  });

  it("claude_cli_running_with_draft_stays_send：有稿时主位=发送（入队路径不变），无停止提示；入队成功后草稿清空回到禁用的停止，且无第二次发送", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 3, position: 1 };
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "claude", form: "cli", status: "thinking" }}
      />
    );
    const input = await screen.findByTestId("composer-input");
    expect(screen.getByTestId("composer-stop")).toBeDisabled();
    fireEvent.change(input, { target: { value: "运行中追加一条" } });
    const send = screen.getByTestId("composer-send") as HTMLButtonElement;
    expect(send.dataset.primaryMode).toBe("send");
    expect(send).toBeEnabled();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    // 有稿期间不提示「不可停止」——主位是可用的发送/入队
    expect(screen.queryByTestId("composer-stop-unavailable")).toBeNull();
    fireEvent.click(send);
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    expect(interruptBodies()).toEqual([]);
    await flushAsync();
    // queued 成功清稿 → 回到「运行 + 空稿」：禁用的停止主位与就近原因重新出现
    expect(screen.queryByTestId("composer-send")).toBeNull();
    expect(screen.getByTestId("composer-stop")).toBeDisabled();
    expect(screen.getByTestId("composer-stop-unavailable")).toBeTruthy();
    // 入队后绝无第二次 POST
    await flushAsync();
    expect(sendCalls()).toHaveLength(1);
  });

  it("claude_cli_idle_empty_stays_disabled_send：非运行+空稿仍是禁用的发送（非停止主位），无不可停止提示", async () => {
    installFetch();
    routes.info = sendInfo();
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "claude", form: "cli", status: "idle" }}
      />
    );
    await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-stop-unavailable")).toBeNull();
    expect(screen.getByTestId("composer-send")).toBeDisabled();
  });

  it("codex_app_unavailable_keeps_legacy_send：Codex App 形态不进入 Claude 终端分支（既有夹具不变）", async () => {
    installFetch();
    routes.info = sendInfo();
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "codex", form: "app", status: "processing" }}
      />
    );
    await screen.findByTestId("composer-input");
    // 无 turnControl（不可停止）→ 旧降级：禁用发送、无停止主位、无不可停止提示
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-stop-unavailable")).toBeNull();
  });
});

// ==== C11：主动作四态（空闲/运行 × 空稿/有稿），断言真实回调而非按钮换字 ====
describe("C11 主动作四态", () => {
  it("空闲+空稿：发送禁用，点击/Enter 零出站（无发送、无打断）", async () => {
    installFetch();
    routes.info = sendInfo();
    render(
      <StopHarness
        projection={activeStopProjection({ runtimeStatus: "idle", activeTurnId: null })}
      />
    );
    const input = await screen.findByTestId("composer-input");
    const send = screen.getByTestId("composer-send");
    expect(send).toBeDisabled();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    fireEvent.click(send);
    fireEvent.keyDown(input, { key: "Enter" });
    await flushAsync();
    expect(sendCalls()).toHaveLength(0);
    expect(interruptBodies()).toEqual([]);
  });

  it("空闲+有稿：发送可用，点击走 /session-send（正文原样），不触发打断", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "delivered" };
    render(
      <StopHarness
        projection={activeStopProjection({ runtimeStatus: "idle", activeTurnId: null })}
      />
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "空闲发送" } });
    const send = screen.getByTestId("composer-send");
    expect(send).toBeEnabled();
    fireEvent.click(send);
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-stop",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      text: "空闲发送",
    });
    await flushAsync();
    expect(interruptBodies()).toEqual([]);
  });

  it("运行+空稿：停止是主位且可用、无发送钮；点击冻结当前 turn 发打断，不发消息", async () => {
    installFetch();
    routes.info = sendInfo();
    render(<StopHarness projection={activeStopProjection()} />);
    const stop = await screen.findByTestId("composer-stop");
    expect(stop).toBeEnabled();
    expect(stop.dataset.primaryMode).toBe("stop");
    expect(screen.queryByTestId("composer-send")).toBeNull();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    expect(interruptBodies()).toEqual([]);
    fireEvent.click(stop);
    await waitFor(() =>
      expect(interruptBodies()).toEqual(['{"sessionId":"sess-stop","turnId":"turn-A"}'])
    );
    await flushAsync();
    expect(sendCalls()).toHaveLength(0);
  });

  it("运行+有稿：发送是主位、无停止钮；点击进入既有发送/入队路径，打断请求恒 0", async () => {
    installFetch();
    routes.info = sendInfo();
    routes.send = { status: "queued", itemId: 3, position: 1 };
    render(<StopHarness projection={activeStopProjection()} />);
    const input = await screen.findByTestId("composer-input");
    expect(await screen.findByTestId("composer-stop")).toBeTruthy();
    fireEvent.change(input, { target: { value: "运行中追加一条" } });
    const send = screen.getByTestId("composer-send");
    expect(send.dataset.primaryMode).toBe("send");
    expect(send).toBeEnabled();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-stop-compact")).toBeNull();
    fireEvent.click(send);
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-stop",
      // C04：写请求必须携带冻结目标（主机 + 工具，见 api.ts）
      expectedHostId: "test-confirmed-host",
      agentType: "claude",
      text: "运行中追加一条",
    });
    await flushAsync();
    expect(interruptBodies()).toEqual([]);
  });
});
// 评审 Blocker 1：候选路由必须有「挂面板 → 认领被拒 → 回旧输入区」的完整出口
// ============================================================
describe("评审 Blocker 1：候选路由的进入与退回", () => {
  it("候选挂面板；视图返回 legacy 时立刻回旧输入区（原因一次），旧发送立即可用", async () => {
    installFetch();
    routes.info = sendInfo({
      interactionRoute: "opencode_native",
      interactionRouteCandidate: true,
    });
    routes.nativeView = {
      sessionId: "sess-1",
      bindingToken: "bind_1",
      revision: 1,
      complete: true,
      capabilities: {},
      messages: [],
      pending: [],
      inbox: [],
      runtimeState: "ready",
      route: "legacy",
      routeReasonCode: "legacy_pending",
    };
    const onRoute = vi.fn();
    render(<MessageComposer session={{ id: "sess-1" }} onInteractionRoute={onRoute} />);

    // 候选必须真的挂上原生面板（这是唯一能触发认领的入口）
    await screen.findByTestId("opencode-native-panel");
    // 认领被拒：立刻回到旧输入区，并把原因说一次
    const notice = await screen.findByTestId("native-route-fallback");
    expect(notice.textContent).toContain("旧队列");
    expect(screen.queryByTestId("opencode-native-panel")).toBeNull();

    // 旧写入口本来就没被认领 → 旧发送必须立刻可用（不是 409 死区）
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "退回后的旧消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-delivered")).toBeTruthy();
    expect(sendCalls()).toHaveLength(1);

    // 同页必须收到 legacy（否则旧写控件区仍被卸下）
    await waitFor(() => expect(onRoute).toHaveBeenLastCalledWith("legacy"));
  });

  it("H05 小补丁④：认领被拒的门码退回提示用门码专属短语（不落通用句/机器串）", async () => {
    installFetch();
    routes.info = sendInfo({
      interactionRoute: "opencode_native",
      interactionRouteCandidate: true,
    });
    routes.nativeView = {
      sessionId: "sess-1",
      bindingToken: "bind_1",
      revision: 1,
      complete: true,
      capabilities: {},
      messages: [],
      pending: [],
      inbox: [],
      runtimeState: "ready",
      route: "legacy",
      routeReasonCode: "OC_GATE_PROBE_TARGET",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);

    const notice = await screen.findByTestId("native-route-fallback");
    // 门码经 opencodeNativeApi 的 nativeErrorKey 单点映射 → 专属短语
    expect(notice.textContent).toContain(i18n.t("mobile.openCodeNative.errors.gateProbeTarget"));
    // 不落「当前无法进入原生交互」通用兜底句，机器串不上屏
    expect(notice.textContent).not.toContain(
      i18n.t("mobile.openCodeNative.route.declinedUnavailable")
    );
    expect(notice.textContent).not.toContain("OC_GATE_");
  });

  it("已显式退回（draining）不自动复活；只有点「重新进入」才打 route/native", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    installFetch();
    // 服务端三态：draining = 用户上次点过「交回旧路径」
    routes.info = sendInfo({
      interactionRoute: "legacy",
      routeState: "draining",
    });
    render(<MessageComposer session={{ id: "sess-1" }} />);

    // 关键：不得自动挂原生面板（挂上就会认领，等于把退回操作静默撤销）
    const reenter = await screen.findByTestId("native-route-reenter");
    expect(screen.queryByTestId("opencode-native-panel")).toBeNull();
    expect(routeNativeCalls).toBe(0);
    // 旧输入区照常可用
    expect(await screen.findByTestId("composer-input")).toBeTruthy();
    expect(reenter.textContent).toContain("重新进入原生交互");

    // 用户显式点击 → 恰好一次 POST /opencode/route/native
    fireEvent.click(screen.getByTestId("native-route-reenter-button"));
    await waitFor(() => expect(routeNativeCalls).toBe(1));
  });

  it("刷新后重新进入先从 view 恢复绑定和版本，再预览确认并提交", async () => {
    sessionStorage.clear();
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    installFetch();
    routes.info = sendInfo({ interactionRoute: "legacy", routeState: "draining" });
    routes.nativeView = {
      sessionId: "sess-1",
      bindingToken: "recovered-binding",
      routeVersion: 17,
      revision: 1,
      complete: true,
      capabilities: {},
      messages: [],
      pending: [],
      inbox: [],
      runtimeState: "ready",
      route: "legacy",
      routeReasonCode: "returned_to_legacy",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const button = await screen.findByTestId("native-route-reenter-button");
    await act(async () => fireEvent.click(button));
    expect(routeNativeCalls).toBe(1);
    expect(button).toHaveTextContent(i18n.t("mobile.openCodeNative.route.reenter"));
    const calls = fetchMock.mock.calls;
    const viewIndex = calls.findIndex(([url]) => String(url).includes("/opencode/view"));
    const previewIndex = calls.findIndex(([url]) =>
      String(url).includes("/opencode/route/preview?")
    );
    const postIndex = calls.findIndex(
      ([url, init]) => String(url).endsWith("/opencode/route/native") && init?.method === "POST"
    );
    expect(viewIndex).toBeGreaterThanOrEqual(0);
    expect(previewIndex).toBeGreaterThan(viewIndex);
    expect(postIndex).toBeGreaterThan(previewIndex);
    expect(confirm).toHaveBeenCalledOnce();
    expect(JSON.parse(String((calls[postIndex][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      bindingToken: "recovered-binding",
      routeVersion: 17,
      candidateToken: "preview-token",
      requestId: expect.stringMatching(/\S/),
    });
  });

  it("重新进入 POST 超时后只按原请求 ID 核对，直到收到已提交回执", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    installFetch();
    routes.info = sendInfo({ interactionRoute: "legacy", routeState: "draining" });
    routes.routeNativeHang = true;
    routes.routeNativeInProgress = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const button = await screen.findByTestId("native-route-reenter-button");

    vi.useFakeTimers();
    await act(async () => fireEvent.click(button));
    const post = fetchMock.mock.calls.find(
      ([url, init]) => String(url).endsWith("/opencode/route/native") && init?.method === "POST"
    );
    expect(post).toBeDefined();
    const { requestId } = JSON.parse(String(post?.[1]?.body));
    expect(requestId).toEqual(expect.stringMatching(/\S/));
    const statusCalls = () =>
      fetchMock.mock.calls.filter(([url]) =>
        String(url).includes("/opencode/route/native/status?")
      );
    const statusUrl = `/m/api/v1/opencode/route/native/status?${new URLSearchParams({ sessionId: "sess-1", requestId })}`;
    expect(statusCalls()).toHaveLength(0);
    expect(button).toBeDisabled();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(OPENCODE_RESELECT_POST_TIMEOUT_MS);
    });
    expect(screen.getByTestId("native-route-reenter-unconfirmed")).toBeVisible();
    expect(button).toHaveTextContent(i18n.t("mobile.openCodeNative.reselectCheckRequest"));
    expect(statusCalls().map(([url, init]) => [url, init?.method ?? "GET"])).toEqual([
      [statusUrl, "GET"],
    ]);
    expect(screen.getByTestId("composer-input")).toBeInTheDocument();

    routes.routeNativeInProgress = false;
    await act(async () => fireEvent.click(button));
    expect(statusCalls().map(([url, init]) => [url, init?.method ?? "GET"])).toEqual([
      [statusUrl, "GET"],
      [statusUrl, "GET"],
    ]);
    expect(screen.queryByTestId("native-route-reenter-unconfirmed")).toBeNull();
    expect(button).toHaveTextContent(i18n.t("mobile.openCodeNative.route.reenter"));
    expect(routeNativeCalls).toBe(1);
    expect(confirm).toHaveBeenCalledOnce();
    expect(
      fetchMock.mock.calls.filter(([url]) => String(url).includes("/opencode/route/preview?"))
    ).toHaveLength(1);
  });

  it("预览后取消重新进入时展示目标且不提交", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    installFetch();
    routes.info = sendInfo({ interactionRoute: "legacy", routeState: "draining" });
    render(<MessageComposer session={{ id: "sess-1" }} />);
    fireEvent.click(await screen.findByTestId("native-route-reenter-button"));
    await waitFor(() => expect(confirm).toHaveBeenCalledOnce());
    expect(confirm.mock.calls[0][0]).toEqual(expect.stringContaining("/project"));
    expect(confirm.mock.calls[0][0]).toEqual(expect.stringContaining("service"));
    expect(confirm.mock.calls[0][0]).toEqual(expect.stringContaining("1"));
    await waitFor(() => expect(screen.getByTestId("native-route-reenter-button")).toBeEnabled());
    expect(routeNativeCalls).toBe(0);
    expect(screen.getByTestId("composer-input")).toBeInTheDocument();
  });

  it.each(["目标不符", "网络失败"] as const)("重新进入%s时提示未确认且不重发", async (kind) => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    installFetch();
    routes.info = sendInfo({ interactionRoute: "legacy", routeState: "draining" });
    if (kind === "目标不符") routes.routeNativeBinding = "bind_other";
    else routes.routeNativeReject = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    fireEvent.click(await screen.findByTestId("native-route-reenter-button"));
    expect(
      await screen.findByText(i18n.t("mobile.openCodeNative.route.reenterUnconfirmed"))
    ).toBeVisible();
    expect(routeNativeCalls).toBe(1);
    expect(screen.getByTestId("composer-input")).toBeInTheDocument();
    expect(screen.queryByTestId("opencode-native-panel")).toBeNull();
  });

  it("重新进入预览网络失败时提示失败且不提交", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    installFetch();
    routes.info = sendInfo({ interactionRoute: "legacy", routeState: "draining" });
    routes.routePreviewReject = true;
    render(<MessageComposer session={{ id: "sess-1" }} />);
    fireEvent.click(await screen.findByTestId("native-route-reenter-button"));
    expect(await screen.findByTestId("native-route-reenter-failed")).toBeVisible();
    expect(confirm).not.toHaveBeenCalled();
    expect(routeNativeCalls).toBe(0);
  });

  it("另一台设备交回后：本端如实说「已被交回」并给出重入口", async () => {
    installFetch();
    // 首次 send-info：仍是候选（本端不知道已被交回）；点开面板后被拒，重拉变 draining
    routes.infoQueue = [
      sendInfo({ interactionRoute: "opencode_native", interactionRouteCandidate: true }),
      sendInfo({ interactionRoute: "legacy", routeState: "draining" }),
    ];
    routes.nativeView = {
      sessionId: "sess-1",
      bindingToken: "bind_1",
      revision: 1,
      complete: true,
      capabilities: {},
      messages: [],
      pending: [],
      inbox: [],
      runtimeState: "ready",
      route: "legacy",
      routeReasonCode: "returned_to_legacy",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);

    // 被拒原因必须是「已交回旧路径」，不是「当前无法进入原生交互」
    const notice = await screen.findByTestId("native-route-fallback");
    expect(notice.textContent).toContain("交回旧路径");
    expect(notice.textContent).not.toContain("当前无法进入原生交互");
    // 重拉后进入退回态：重入口必须出现（否则该设备上没有回到原生的路）
    expect(await screen.findByTestId("native-route-reenter")).toBeTruthy();
    expect(screen.queryByTestId("opencode-native-panel")).toBeNull();
    expect(routeNativeCalls).toBe(0);
  });

  it("B1 归属未证时保留原生只读面板，禁用写入且不回旧路径", async () => {
    installFetch();
    routes.info = sendInfo({
      interactionRoute: "opencode_native",
      interactionRouteCandidate: true,
    });
    routes.nativeView = {
      sessionId: "sess-1",
      bindingToken: "bind_1",
      revision: 1,
      complete: true,
      capabilities: {
        send: { allowed: false, evidence: "", reasonCode: "OC_INSTANCE_OWNERSHIP_UNVERIFIED" },
      },
      messages: [],
      pending: [],
      inbox: [],
      runtimeState: "ready",
      route: "legacy",
      routeReasonCode: "OC_INSTANCE_OWNERSHIP_UNVERIFIED",
    };
    render(<MessageComposer session={{ id: "sess-1" }} />);

    const gate = await screen.findByTestId("native-binding-gate");
    expect(gate.textContent).toContain("尚无法验证此终端与原生服务属于同一实例");
    expect(gate.textContent).toContain("本会话当前仅供只读查看");
    expect(screen.getByTestId("opencode-native-panel")).toBeTruthy();
    expect(screen.getByTestId("native-messages-toggle")).toBeTruthy();
    fireEvent.change(screen.getByTestId("native-input"), { target: { value: "待发送草稿" } });
    expect(screen.getByTestId("native-send")).toBeDisabled();
    expect(screen.queryByTestId("native-route-fallback")).toBeNull();
    expect(screen.queryByTestId("composer-input")).toBeNull();
    expect(screen.queryByTestId("composer-send")).toBeNull();
    expect(sendCalls()).toHaveLength(0);
  });

  it("重新进入被拒时留在旧输入区并说明原因（服务端零变更）", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    installFetch();
    routes.info = sendInfo({ interactionRoute: "legacy", routeState: "draining" });
    routes.routeNativeStatus = 409;
    render(<MessageComposer session={{ id: "sess-1" }} />);

    fireEvent.click(await screen.findByTestId("native-route-reenter-button"));
    const failed = await screen.findByTestId("native-route-reenter-failed");
    expect(failed.textContent).toContain("重新进入失败");
    // 仍不挂面板、仍可用旧输入区
    expect(screen.queryByTestId("opencode-native-panel")).toBeNull();
    expect(screen.getByTestId("composer-input")).toBeTruthy();
  });
});

describe("OpenCode 原生默认入口", () => {
  it("send-info 失败时展示原生连接状态且不探测旧交互", async () => {
    installFetch();
    routes.infoStatus = 500;
    render(<MessageComposer session={{ id: "sess-1", agentType: "opencode" }} />);
    expect(await screen.findByTestId("opencode-native-panel")).toBeTruthy();
    expect(screen.queryByTestId("composer-input")).toBeNull();
    const probes = fetchMock.mock.calls.filter(([u]) =>
      /session-approve-options|session-question/.test(String(u))
    );
    expect(probes).toHaveLength(0);
  });
});

// ============================================================
// P2（第四轮复审）：锚三行为连续操作——
// ① failed（明确拒绝）→ 重按 = 新 ID 真重试（不清锚会永远重放旧失败）；
// ② duplicate accepted（重放已终结）→ 之后同文再发 = 新 ID 新动作
//    （不清锚会命中旧动作静默不发送）。
// ============================================================

it.each([
  { status: 403, reasonCode: "DSH_SESSION_OWNERSHIP_UNPROVEN" },
  { status: 403, reasonCode: "DSH_INSTANCE_SWITCHED" },
  { status: 503, reasonCode: "DSH_SWITCH_OFF", retrySameAction: true },
])(
  "DSH 发送遇 $status $reasonCode 后保留草稿与原 actionId",
  async ({ status, reasonCode, retrySameAction }) => {
    installFetch();
    routes.info = sendInfo({ channels: ["dsh_desktop"] });
    routes.sendStatus = status;
    routes.sendBody = { error: reasonCode, reasonCode, retrySameAction };
    render(<MessageComposer session={{ id: "sess-1" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    const draft = "保留这条尚未确认的消息";
    fireEvent.change(input, { target: { value: draft } });
    fireEvent.click(screen.getByTestId("composer-send"));
    if (status === 503) {
      expect(
        await screen.findByText("DSH 投递待核实，不会自动重发", { selector: '[role="status"]' })
      ).toBeVisible();
      expect(screen.queryByTestId("send-receipt-failed")).toBeNull();
    } else {
      await screen.findByTestId("send-receipt-failed");
    }
    expect(input.value).toBe(draft);
    const firstBody = String((sendCalls()[0][1] as RequestInit).body);
    expect(JSON.parse(firstBody)).toMatchObject({ actionId: expect.any(String) });

    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(2));
    expect((sendCalls()[1][1] as RequestInit).body).toBe(firstBody);
    expect(input.value).toBe(draft);
  }
);

it("dsh_failed_retry_gets_fresh_id：明确失败清锚——重按 = 新 actionId 真重试（P2）", async () => {
  installFetch();
  routes.info = sendInfo({ channels: ["dsh_desktop"] });
  // 第一次：明确失败（服务端拒绝）。
  routes.dshSend = (actionId) => ({
    actionId,
    state: "failed",
    nativeId: null,
    reasonCode: "gateway/arguments-invalid",
  });
  render(<MessageComposer session={{ id: "sess-1" }} />);
  const input = await screen.findByTestId("composer-input");
  fireEvent.change(input, { target: { value: "同一句话" } });
  fireEvent.click(screen.getByTestId("composer-send"));
  await screen.findByTestId("send-receipt-failed");
  // 草稿保留（failed 不清稿），重按 = 新 actionId 真重试。
  expect(input).toHaveValue("同一句话");
  expect(sendCalls()).toHaveLength(1);
  const firstBody = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
  expect(firstBody).toMatchObject({ text: "同一句话", actionId: expect.any(String) });
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(sendCalls()).toHaveLength(2));
  const secondBody = JSON.parse(String((sendCalls()[1][1] as RequestInit).body));
  expect(secondBody).toMatchObject({ text: firstBody.text, actionId: expect.any(String) });
  expect(secondBody.actionId).not.toBe(firstBody.actionId);
});

it("dsh_duplicate_accepted_then_resend：duplicate 已终结态清锚——同文再发 = 新 ID 新动作（P2）", async () => {
  installFetch();
  routes.info = sendInfo({ channels: ["dsh_desktop"] });
  routes.dshSend = () => {
    throw new TypeError("宿主受理后连接断开");
  };
  render(<MessageComposer session={{ id: "sess-1" }} />);
  const input = await screen.findByTestId("composer-input");
  const draft = "重放后的新发送";
  fireEvent.change(input, { target: { value: draft } });
  fireEvent.click(screen.getByTestId("composer-send"));
  await screen.findByText(/待核实/);
  expect(sendCalls()).toHaveLength(1);
  expect(input).toHaveValue(draft);
  const firstBody = JSON.parse(String((sendCalls()[0][1] as RequestInit).body));
  expect(firstBody.actionId).toEqual(expect.any(String));

  // 重放回执应回显同一 POST 的 ID；受理清稿后，用户再输入同文才是新动作。
  routes.dshDuplicate = true;
  routes.dshSend = (actionId) => ({
    actionId,
    state: "accepted",
    nativeId: "n-old",
    reasonCode: null,
  });
  fireEvent.click(screen.getByTestId("composer-send"));
  await screen.findByText(/DSH 已受理/);
  expect(sendCalls()).toHaveLength(2);
  expect(JSON.parse(String((sendCalls()[1][1] as RequestInit).body))).toEqual(firstBody);
  expect(input).toHaveValue("");

  routes.dshDuplicate = undefined;
  routes.dshSend = (actionId) => ({
    actionId,
    state: "accepted",
    nativeId: "n-new",
    reasonCode: null,
  });
  fireEvent.change(input, { target: { value: draft } });
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(sendCalls()).toHaveLength(3));
  const thirdBody = JSON.parse(String((sendCalls()[2][1] as RequestInit).body));
  expect(thirdBody).toMatchObject({ text: draft, actionId: expect.any(String) });
  expect(thirdBody.actionId).not.toBe(firstBody.actionId);
});

it("dsh_identity_unverified_keeps_anchor：旧终态行身份无法确证——duplicate 保留原锚（P2 第六轮）", async () => {
  installFetch();
  routes.info = sendInfo({ channels: ["dsh_desktop"] });
  // 服务端对 identity_unverified 的旧行回 duplicate（保守语义）。
  routes.dshDuplicate = true;
  routes.dshSend = (actionId) => ({
    actionId,
    state: "accepted",
    nativeId: "n-old",
    reasonCode: "identity_unverified",
  });
  render(<MessageComposer session={{ id: "sess-1" }} />);
  const input = await screen.findByTestId("composer-input");
  fireEvent.change(input, { target: { value: "旧动作的重放" } });
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => {
    expect(sendCalls().length).toBe(1);
  });
  const firstBody = JSON.parse(String((sendCalls()[0][1] as RequestInit)?.body ?? "{}"));
  // 草稿保留（identity_unverified 不清稿不清锚）→ 重按 = 同 ID 幂等重放（零双投）。
  expect((input as HTMLTextAreaElement).value).toBe("旧动作的重放");
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => {
    expect(sendCalls().length).toBe(2);
  });
  const secondBody = JSON.parse(String((sendCalls()[1][1] as RequestInit)?.body ?? "{}"));
  expect(secondBody.actionId).toBe(firstBody.actionId);
});

it("Task6：多文件上传批次在途切会话后立即中止且不续传下一张，新会话零残留 chip", async () => {
  installFetch();
  routes.sendInfo = {
    injectable: false,
    reasonCode: "capability_unverified",
    attachmentUploadOnly: true,
  };
  routes.attachHang = true;

  const { rerender } = render(
    <MessageComposer session={{ id: "sess-a", agentType: "codex", form: "app" }} allowLocalDraft />
  );
  const opensBefore = attachOpens.length;
  const fileInput = await screen.findByTestId("attach-file-input");
  const f1 = new File(["1"], "a1.png", { type: "image/png" });
  const f2 = new File(["2"], "a2.png", { type: "image/png" });
  fireEvent.change(fileInput, { target: { files: [f1, f2] } });
  await waitFor(() => expect(attachOpens).toHaveLength(opensBefore + 1));
  const firstXhr = pendingAttachXhr!;

  // 切到会话 B：在途上传立即收到 abort，B 无任何 chip
  rerender(
    <MessageComposer session={{ id: "sess-b", agentType: "codex", form: "app" }} allowLocalDraft />
  );
  expect(screen.queryByTestId("attach-chip")).toBeNull();

  // 释放旧 A 第 1 张的迟到回包：不开始第 2 张，B 仍无 chip
  await act(async () => {
    firstXhr.respond(
      200,
      JSON.stringify({
        attachmentId: "00000000000000000000000000000001",
        fileName: "a1.png",
        size: 1,
      })
    );
  });
  expect(attachOpens).toHaveLength(opensBefore + 1);
  expect(screen.queryByTestId("attach-chip")).toBeNull();
});

// Task3：迟到的「修改」候选**未被采用**时，不得改动用户正写的新稿的正文、
// 发送方式（queueOnly）或回执状态；采用后重挂仍保留只入队约束。
describe("Task3：取回稿与只入队约束作为一个结果", () => {
  it("迟到候选未采用：新稿正文、普通发送方式、回执均不变", async () => {
    installFetch();
    routes.queue = [queueItem({ id: 7, position: 1, content: "旧队列原文" })];
    let resolveRetract!: (res: Response) => void;
    const baseFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/session-queue/retract")) {
        return new Promise<Response>((resolve) => {
          resolveRetract = resolve;
        });
      }
      return baseFetch(input, init);
    }) as typeof fetch;

    render(<MessageComposer session={{ id: "sess-1", agentType: "codex" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await act(async () => {
      fireEvent.change(input, { target: { value: "用户正写的新稿" } });
    });
    fireEvent.click(await screen.findByTestId("queue-edit"));

    // 回执到达时用户已有新稿 → 只作为候选保留
    await act(async () => {
      resolveRetract(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    });
    await waitFor(() => expect(screen.getByTestId("composer-edit-choice")).toBeTruthy());
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "用户正写的新稿"
    );

    // 未采用就发送：不得带 queueOnly（旧候选不影响当前发送语义）
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls().length).toBe(1));
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"));
    expect("queueOnly" in body).toBe(false);
  });

  it("采用候选后重挂：只入队约束随父层保留（受控 queueOnlyBySession）", async () => {
    installFetch();
    routes.queue = [queueItem({ id: 9, position: 1, content: "待取回原文" })];
    const state = { queueOnly: false, text: "" };
    const Harness = () => {
      const [queueOnly, setQueueOnly] = useState(state.queueOnly);
      const [text, setText] = useState(state.text);
      state.queueOnly = queueOnly;
      state.text = text;
      return (
        <MessageComposer
          key={`k-${queueOnly}`}
          session={{ id: "sess-1", agentType: "codex" }}
          draftText={text}
          onDraftTextChange={(value) =>
            setText((current) => (typeof value === "function" ? value(current) : value))
          }
          queueOnlyBySession={queueOnly}
          onQueueOnlyChange={setQueueOnly}
        />
      );
    };
    const { rerender } = render(<Harness />);
    fireEvent.click(await screen.findByTestId("queue-edit"));
    await waitFor(() => expect(screen.queryByTestId("queue-row-9")).toBeNull());
    await waitFor(() => expect(state.queueOnly).toBe(true));

    // 模拟跨布局重挂：新实例仍带父层只入队约束
    rerender(<Harness key="remount" />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    expect(input.value).toBe("待取回原文");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls().length).toBe(1));
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"));
    expect(body.queueOnly).toBe(true);
  });

  // ============================================================
  // macOS AX 直写回执（阶段一）：五档互不替代 + 草稿纪律
  // ============================================================
  describe("Desktop AX 回执（desktop_ax_*）", () => {
    /** 发一条正文，返回输入框供断言草稿是否保留。 */
    async function sendWith(receipt: Record<string, unknown>) {
      installFetch();
      routes.info = sendInfo();
      routes.send = receipt;
      render(<MessageComposer session={{ id: "sess-1" }} />);
      const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "ax 测试正文" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      return input;
    }

    it("delivered：已送达，草稿清空", async () => {
      const input = await sendWith({
        status: "desktop_ax_delivered",
        route: "desktop_ax",
        actionId: "a1",
      });
      const chip = await screen.findByTestId("send-receipt-desktop-ax");
      expect(chip.getAttribute("data-variant")).toBe("delivered");
      expect(chip.textContent).toContain("已送达");
      await waitFor(() => expect(input.value).toBe(""));
    });

    it("not_touched：明确没碰输入框，草稿必须保留", async () => {
      const input = await sendWith({
        status: "desktop_ax_not_touched",
        route: "desktop_ax",
        actionId: "a2",
        reasonCode: "ax_target_not_current",
        draftMayBeKept: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-ax");
      expect(chip.getAttribute("data-variant")).toBe("notTouched");
      expect(chip.getAttribute("data-reason")).toBe("ax_target_not_current");
      expect(input.value).toBe("ax 测试正文");
    });

    it("touched_not_submitted：桌面可能留有未发内容，草稿保留且文案指路 Mac", async () => {
      const input = await sendWith({
        status: "desktop_ax_touched_not_submitted",
        route: "desktop_ax",
        actionId: "a3",
        draftMayBeKept: true,
        desktopMayHoldUnsent: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-ax");
      expect(chip.getAttribute("data-variant")).toBe("touchedNotSubmitted");
      expect(chip.textContent).toContain("Mac");
      expect(input.value).toBe("ax 测试正文");
    });

    it("maybe_submitted：可能已发送，草稿保留且文案要求先确认（不得写成未发送）", async () => {
      const input = await sendWith({
        status: "desktop_ax_maybe_submitted",
        route: "desktop_ax",
        actionId: "a4",
        draftMayBeKept: true,
        needsMacConfirmation: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-ax");
      expect(chip.getAttribute("data-variant")).toBe("maybeSubmitted");
      expect(chip.textContent).not.toContain("未发送");
      expect(chip.textContent).toContain("确认");
      expect(input.value).toBe("ax 测试正文");
    });

    it("unavailable：通道不可用，草稿保留", async () => {
      const input = await sendWith({
        status: "desktop_ax_unavailable",
        route: "desktop_ax",
        actionId: "a5",
        reasonCode: "ax_not_trusted",
        draftMayBeKept: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-ax");
      expect(chip.getAttribute("data-variant")).toBe("unavailable");
      expect(input.value).toBe("ax 测试正文");
    });
  });

  // ============================================================
  // Windows UIA 直写回执（desktop_uia_*）：与 AX 同一纪律，独立通道
  //
  // 与 AX 的差别只在**通道名与证据面**：Windows 没有侧栏选中态与线程 ID，
  // 身份靠内容指纹对位证明。UI 上必须能分清是哪个通道下的结论。
  // ============================================================
  describe("Desktop UIA 回执（desktop_uia_*）", () => {
    async function sendWithUia(receipt: Record<string, unknown>) {
      installFetch();
      routes.info = sendInfo({
        route: "desktop_uia",
        channels: ["desktop_uia"],
        actionId: "uia-synthetic-action",
        actionTicket: "uia-synthetic-ticket",
        pairingScope: "uia-synthetic-pairing",
        hostId: "uia-synthetic-host",
      });
      routes.send = receipt;
      render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
      const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "uia 测试正文" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      return input;
    }

    it("UIA 路由展示置前提示", async () => {
      installFetch();
      routes.info = sendInfo({
        route: "desktop_uia",
        channels: ["desktop_uia"],
        actionId: "uia-synthetic-action",
        actionTicket: "uia-synthetic-ticket",
        pairingScope: "uia-synthetic-pairing",
        hostId: "uia-synthetic-host",
      });
      render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
      expect(await screen.findByTestId("composer-uia-foreground-hint")).toBeTruthy();
      fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "可发送正文" } });
      expect(screen.getByTestId("composer-send")).toBeEnabled();
    });

    it("UIA 不可注入时不展示置前提示", async () => {
      installFetch();
      routes.info = sendInfo({
        injectable: false,
        route: "desktop_uia",
        channels: ["desktop_uia"],
        reason: "不可注入",
      });
      render(<MessageComposer session={{ id: "sess-1" }} />);
      await screen.findByTestId("send-disabled-reason");
      expect(screen.getByTestId("composer-input")).toBeDisabled();
      expect(screen.getByTestId("composer-send")).toBeDisabled();
      expect(screen.queryByTestId("composer-uia-foreground-hint")).toBeNull();
    });

    it("IPC 路由不展示置前提示", async () => {
      installFetch();
      routes.info = sendInfo({ route: "desktop_ipc", channels: ["desktop_ipc"] });
      render(<MessageComposer session={{ id: "sess-1" }} />);
      await screen.findByTestId("composer-input");
      expect(screen.queryByTestId("composer-uia-foreground-hint")).toBeNull();
    });

    it("置前失败回执展示明确原因", async () => {
      await sendWithUia({
        status: "desktop_uia_not_touched",
        route: "desktop_uia",
        reasonCode: "uia_foreground_not_established",
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.textContent).toContain(
        i18n.t("mobile.codex.composer.desktopUia_reason_foregroundFailed")
      );
    });

    it("未提供置前事实时显示原未触及文案", async () => {
      const input = await sendWithUia({ status: "desktop_uia_not_touched", route: "desktop_uia" });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("notTouched");
      expect(chip.textContent).toContain(i18n.t("mobile.codex.composer.desktopUia_notTouched"));
      expect(input.value).toBe("uia 测试正文");
    });

    it("未触及但可能置前时展示置前事实并保留草稿", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_not_touched",
        route: "desktop_uia",
        desktopMayHaveBeenForegrounded: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("notTouchedForegrounded");
      expect(chip.textContent).toContain(i18n.t("mobile.codex.composer.desktopUia_notTouched"));
      expect(chip.textContent).toContain(
        i18n.t("mobile.codex.composer.desktopUia_foregroundAttempted")
      );
      expect(input.value).toBe("uia 测试正文");
    });

    it("delivered：已送达，草稿清空", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_delivered",
        route: "desktop_uia",
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("delivered");
      expect(chip.textContent).toContain("已送达");
      await waitFor(() => expect(input.value).toBe(""));
    });

    it("not_touched：明确没碰桌面，草稿必须保留", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_not_touched",
        route: "desktop_uia",
        reasonCode: "identity_unverified",
        draftMayBeKept: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("notTouched");
      expect(chip.getAttribute("data-reason")).toBe("identity_unverified");
      // 必须给具体原因（"无法核实目标线程"），不能笼统说"版本不支持"。
      expect(chip.textContent).toContain("无法核实");
      expect(input.value).toBe("uia 测试正文");
    });

    it("touched_not_submitted：桌面可能留有内容，草稿保留且文案指向电脑（不写 Mac）", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_touched_not_submitted",
        route: "desktop_uia",
        draftMayBeKept: true,
        desktopMayHoldUnsent: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("touchedNotSubmitted");
      expect(chip.textContent).toContain("电脑");
      expect(chip.textContent).not.toContain("Mac");
      expect(input.value).toBe("uia 测试正文");
    });

    it("maybe_submitted：可能已发送，草稿保留（不得写成未发送）", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_maybe_submitted",
        route: "desktop_uia",
        draftMayBeKept: true,
        needsDesktopConfirmation: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("maybeSubmitted");
      expect(chip.textContent).not.toContain("未发送");
      expect(chip.textContent).toContain("确认");
      expect(input.value).toBe("uia 测试正文");
    });

    it("candidate_disabled：候选默认关闭，草稿保留且给出通道未启用说明", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_not_touched",
        route: "desktop_uia",
        reasonCode: "uia_candidate_disabled",
        draftMayBeKept: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.getAttribute("data-variant")).toBe("notTouched");
      expect(chip.getAttribute("data-reason")).toBe("uia_candidate_disabled");
      expect(chip.textContent).toContain("未启用");
      expect(input.value).toBe("uia 测试正文");
    });

    it("桌面草稿已存在：文案必须指明已有草稿（不是笼统的版本不支持）", async () => {
      const input = await sendWithUia({
        status: "desktop_uia_not_touched",
        route: "desktop_uia",
        reasonCode: "uia_draft_present",
        draftMayBeKept: true,
      });
      const chip = await screen.findByTestId("send-receipt-desktop-uia");
      expect(chip.textContent).toContain("已有草稿");
      expect(chip.textContent).not.toContain("版本");
      expect(input.value).toBe("uia 测试正文");
    });

    it("两通道回执互不混淆：UIA 回执不得渲染成 AX 芯片", async () => {
      await sendWithUia({
        status: "desktop_uia_not_touched",
        route: "desktop_uia",
        reasonCode: "identity_unverified",
      });
      await screen.findByTestId("send-receipt-desktop-uia");
      expect(screen.queryByTestId("send-receipt-desktop-ax")).toBeNull();
    });
  });

  // ============================================================
  // R1（2026-11-30 返工）：AX 路由必须真的发出去
  //
  // 三处已知接线缺口，全部在客户端：
  //  1. `handleSend` 第一行硬拦 `codexDisconnected`；
  //  2. `staleTarget()` 把 `codexDisconnectedRef` 算进失效判据；
  //  3. `needsActionId` 只认 `headless_codex_*`，`desktop_ax` 不生成 actionId。
  // 前两条让 IPC 断线连带禁掉 AX；第三条让 AX 请求必然被服务端以
  // `action_id_required` 拒绝。三条都不在按钮可用性上体现，所以要断 POST。
  // ============================================================
  describe("R1 AX 路由：IPC 断线不得连带禁掉 AX", () => {
    /** AX 路由的 send-info（服务端在某开关开启时就这么回）。 */
    function axSendInfo(): SendInfo {
      return sendInfo({
        injectable: true,
        channels: ["desktop_ax"],
        // 服务端新字段：明确告知本条会话由 AX 通道服务
        route: "desktop_ax",
      } as Partial<SendInfo>);
    }

    it("IPC 断开 + AX 可注入 → 仍发一次 POST，且带非空 actionId", async () => {
      installFetch();
      routes.info = axSendInfo();
      routes.send = { status: "desktop_ax_delivered", route: "desktop_ax", actionId: "ax-1" };
      render(<MessageComposer session={{ id: "sess-1" }} codexDisconnected />);
      const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "R1 正文" } });
      fireEvent.click(screen.getByTestId("composer-send"));

      // 必须真的发出去了（不是"按钮亮了但点不动"）
      await waitFor(() => expect(sendCalls().length).toBe(1));
      const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"));
      expect(typeof body.actionId).toBe("string");
      expect(body.actionId.length).toBeGreaterThan(0);
      expect(body.sessionId).toBe("sess-1");
      expect(body.text).toBe("R1 正文");
    });

    it("迟到回执不因 IPC 断开被判失效", async () => {
      installFetch();
      routes.info = axSendInfo();
      let release!: (r: Response) => void;
      routes.sendHang = true;
      render(<MessageComposer session={{ id: "sess-1" }} codexDisconnected />);
      const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "迟到回执" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(sendCalls().length).toBe(1));

      // 放行回执：即使 codexDisconnected 为真，也应正常落回执并清草稿
      await act(async () => {
        release = releaseSend!;
        release(
          Response.json({ status: "desktop_ax_delivered", route: "desktop_ax", actionId: "ax-2" })
        );
      });
      const chip = await screen.findByTestId("send-receipt-desktop-ax");
      expect(chip.getAttribute("data-variant")).toBe("delivered");
      await waitFor(() => expect(input.value).toBe(""));
    });

    it("IPC 断开且无 AX 资格 → 仍禁用（不因本轮改动放宽）", async () => {
      installFetch();
      // 无 route 字段、injectable=false：纯 IPC 会话
      routes.info = sendInfo({ injectable: false, reasonCode: "capability_unverified" });
      render(<MessageComposer session={{ id: "sess-1" }} codexDisconnected />);
      const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "不该发" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      // 零调用
      await flushAsync();
      expect(sendCalls().length).toBe(0);
    });
  });
});

// ============================================================
// R1（Windows UIA 候选）与 AX 同纪律的两条硬约束：
//  1. 断线仍可尝试：桌面 IPC 断线（codexDisconnected）是 IPC 通道的结论，
//     不能连带禁掉不依赖 IPC 的 UIA 直写——按钮亮且真的发一次 POST（带 actionId）。
//  2. 未知不重发：UIA `maybeSubmitted` / 网络层异常 → 可能已发，必须保留原动作
//     与草稿，绝不自动换成新 actionId 重投；只允许「只读核对」原动作。
// ============================================================
describe("R1 UIA 路由：IPC 断线仍可尝试；结果未知不重发", () => {
  function scopedAction(sessionId: string): string | null {
    const key = `tuvis:uia:v2:${JSON.stringify(["uia-r1-synthetic-pairing", "uia-r1-synthetic-host", "app", sessionId])}`;
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as { actionId: string }).actionId : null;
  }
  /** UIA 通道的 send-info（与 AX 平行：服务端明确申报 route + channel）。 */
  function uiaSendInfo(): SendInfo {
    return sendInfo({
      injectable: true,
      channels: ["desktop_uia"],
      route: "desktop_uia",
      actionId: "uia-r1-synthetic-action",
      actionTicket: "uia-r1-synthetic-ticket",
      pairingScope: "uia-r1-synthetic-pairing",
      hostId: "uia-r1-synthetic-host",
    } as Partial<SendInfo>);
  }

  it("IPC 断开 + UIA 可注入 → 仍发一次 POST，且带非空 actionId", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.send = { status: "desktop_uia_delivered", route: "desktop_uia", actionId: "uia-r1-1" };
    render(
      <MessageComposer
        session={{ id: "sess-1", agentType: "codex", form: "app" }}
        codexDisconnected
      />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "UIA 断线正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls().length).toBe(1));
    const body = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"));
    expect(typeof body.actionId).toBe("string");
    expect(body.actionId.length).toBeGreaterThan(0);
    expect(body).toMatchObject({ sessionId: "sess-1", text: "UIA 断线正文" });
    // 回执照常落地（不因 IPC 断开被 staleTarget 作废）
    const chip = await screen.findByTestId("send-receipt-desktop-uia");
    expect(chip.getAttribute("data-variant")).toBe("delivered");
  });

  it("maybeSubmitted：草稿与动作锚保留，再次点发送绝不换 ID 重投", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
      needsDesktopConfirmation: true,
    };
    render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "可能已发的正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-desktop-uia");
    expect(input.value).toBe("可能已发的正文"); // 结果未知 → 草稿保留
    const firstBody = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"));

    // 用户慌了再点一次发送：uiaUnresolved 锁住发送入口，不得有新 POST（更不换 actionId）。
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendCalls()).toHaveLength(1);
    expect(JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}")).actionId).toBe(
      firstBody.actionId
    );
  });

  it("maybeSubmitted + 账本不可用原因：回执仍显示「可能已发送」，绝不写成未发送", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
      reasonCode: "uia_ledger_unavailable",
    };
    render(
      <MessageComposer
        session={{ id: "sess-uia-ledger-unknown", agentType: "codex", form: "app" }}
      />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "账本不可用的未知稿" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const chip = await screen.findByTestId("send-receipt-desktop-uia");
    expect(chip.getAttribute("data-variant")).toBe("maybeSubmitted");
    expect(chip.textContent).toContain("可能已发送");
    expect(chip.textContent).not.toContain("未发送");
    expect(input.value).toBe("账本不可用的未知稿");
  });

  it("网络层异常（断网）→ 标未确认、保留草稿，不自动重发（零新 POST）", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.sendReject = true;
    render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "断网正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    // 网络层 reject → 保守按「可能已发」处理：chip 标未确认，草稿保留。
    const chip = await screen.findByTestId("send-receipt-desktop-uia");
    expect(chip.getAttribute("data-variant")).toBe("maybeSubmitted");
    expect(input.value).toBe("断网正文");
    await flushAsync();
    expect(sendCalls()).toHaveLength(1); // 不自动重发
  });

  it.each([
    ["accepted", false, "delivered", true],
    ["not_sent", true, "notTouchedForegrounded", false],
    ["not_sent", false, "notTouched", false],
  ])(
    "墓碑 %s 只读核对保留置前事实并按结果处理草稿",
    async (delivery, foreground, variant, clears) => {
      installFetch();
      routes.info = uiaSendInfo();
      routes.send = { status: "desktop_uia_maybe_submitted", route: "desktop_uia" };
      render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
      const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "墓碑核对正文" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("send-receipt-desktop-uia");
      const actionId = JSON.parse(String((sendCalls()[0][1] as RequestInit).body)).actionId;
      routes.codexActionView = {
        actionId,
        state: "settled",
        stage: "settled",
        position: null,
        receipt: {
          actionId,
          route: "desktop_uia",
          delivery,
          reasonCode: "receipt_missing",
          turnId: null,
          envelopeId: null,
        },
        uiaEditorMayHoldDraft: false,
        uiaForegroundMayHaveOccurred: foreground,
      };
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "只读核对，不重新发送" }));
      });
      await waitFor(() =>
        expect(screen.getByTestId("send-receipt-desktop-uia").getAttribute("data-variant")).toBe(
          variant
        )
      );
      expect(input.value).toBe(clears ? "" : "墓碑核对正文");
      if (foreground)
        expect(screen.getByTestId("send-receipt-desktop-uia").textContent).toContain(
          i18n.t("mobile.codex.composer.desktopUia_foregroundAttempted")
        );
      expect(sendCalls()).toHaveLength(1);
    }
  );

  it("只读核对成功只解未决、发确认，不产生第二条 POST（不重发）", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
    };
    render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "核对正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-desktop-uia");

    // 点「只读核对，不重新发送」：GET /codex/action 只查原动作。
    const checkBtn = screen.getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(checkBtn);
    });
    await flushAsync();
    const actionGets = fetchMock.mock.calls.filter((c: unknown[]) =>
      String(c[0]).includes("/codex/action?")
    );
    expect(actionGets.length).toBeGreaterThan(0);
    expect(
      new URL(String(actionGets[0][0]), "http://localhost").searchParams.get("uia_thread_id")
    ).toBe("sess-1");
    // 核对成功 → 未决解除（核对按钮消失），但**没有**第二条发送（绝不重发）。
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    expect(sendCalls()).toHaveLength(1);
    // 已证送达 + 草稿仍是当次提交代际 → 清同代草稿；发送入口不被未决锚锁住。
    expect(input.value).toBe("");
    fireEvent.change(input, { target: { value: "核对正文" } });
    await flushAsync();
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(false);

    // 终态后同文再按 = 新逻辑发送（新 ID），不得复用旧 ID 回放旧终态。
    const firstId = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"))
      .actionId as string;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(2));
    const secondId = JSON.parse(String((sendCalls()[1][1] as RequestInit).body ?? "{}"))
      .actionId as string;
    expect(secondId).not.toBe(firstId);
  });

  it("只读核对确认送达：用户编辑过的新稿不得被代清", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
    };
    render(
      <MessageComposer session={{ id: "sess-verify-keeps-new", agentType: "codex", form: "app" }} />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "已提交的正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-desktop-uia");

    // 未决期间用户编辑出新稿：草稿代际前移，核对成功也不得清掉它。
    fireEvent.change(input, { target: { value: "用户新编辑的草稿" } });
    await flushAsync();
    const checkBtn = screen.getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(checkBtn);
    });
    await flushAsync();
    // 送达事实成立 → 锚释放；但新草稿保留，且零新 POST。
    expect(scopedAction("sess-verify-keeps-new")).toBeNull();
    expect(input.value).toBe("用户新编辑的草稿");
    expect(sendCalls()).toHaveLength(1);
  });

  it("确定性 4xx 不释放 UIA 未决锚：只按原动作的持久结论解锁，绝不凭状态码重投", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.sendStatus = 409;
    routes.sendBody = { error: "action_conflict", reasonCode: "action_conflict" };
    render(<MessageComposer session={{ id: "sess-uia-4xx", agentType: "codex", form: "app" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "被确定性拒绝的正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    await flushAsync();
    const postedId = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"))
      .actionId as string;

    // 4xx 只证明「这次重试被拒绝」，不证明同一 ID 的先前尝试没被受理：
    // 锚与草稿都保留，只提供只读核对，不换 ID 重投。
    expect(scopedAction("sess-uia-4xx")).toBe(postedId);
    expect(input.value).toBe("被确定性拒绝的正文");
    expect(screen.getByRole("button", { name: "只读核对，不重新发送" })).toBeTruthy();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendCalls()).toHaveLength(1);

    // 只读核对按原 ID：账本没有该动作（404）→ 锚保留（404 不是未发送的证据）。
    routes.codexActionView = null;
    const check = screen.getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(check);
    });
    await flushAsync();
    expect(scopedAction("sess-uia-4xx")).toBe(postedId);
    expect(screen.getByRole("button", { name: "只读核对，不重新发送" })).toBeTruthy();
    expect(sendCalls()).toHaveLength(1);
  });

  it("错 actionId 的 UIA 回执必须丢弃：不匹配 POST 的 delivered 不落送达、草稿保留", async () => {
    installFetch();
    routes.info = uiaSendInfo();
    routes.uiaResponseActionIdOverride = "some-other-action";
    routes.send = { status: "desktop_uia_delivered", route: "desktop_uia" };
    render(<MessageComposer session={{ id: "sess-1", agentType: "codex", form: "app" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "错锚回执正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const posted = JSON.parse(String((sendCalls()[0][1] as RequestInit).body ?? "{}"));
    expect(posted.actionId).toBeTruthy();
    expect(posted.actionId).not.toBe("some-other-action");

    await flushAsync();
    // 错 ID 的 delivered 被守卫丢弃：不能落「已送达」，保守降级为结果未确认
    //（可能已发，绝不重发）；草稿保留，只读核对锚按原 POST actionId 保留。
    const chip = screen.getByTestId("send-receipt-desktop-uia");
    expect(chip.getAttribute("data-variant")).toBe("maybeSubmitted");
    expect(chip.textContent).not.toContain("已送达");
    expect(input.value).toBe("错锚回执正文");
    expect(scopedAction("sess-1")).toBe(posted.actionId);
  });
});

// ============================================================
// UIA 动作锚：A→B→A / 重载 / 新草稿不清
//
// 锚 = `tuvis:uia-action:<session.id>`：派发前写入、终态清理；跨设备/跨会话互不
// 串味。本地未决锚锁住发送入口（结果未知绝不换 ID 重投），重载后从 localStorage
// 恢复；迟到终态只允许清「仍是当次提交版本」的草稿，用户新编辑的草稿必须保留。
// ============================================================
describe("UIA 动作锚：A→B→A / 重载 / 新草稿不清", () => {
  function uiaInfo(): SendInfo {
    return sendInfo({
      route: "desktop_uia",
      channels: ["desktop_uia"],
      pairingScope: "uia-synthetic-pairing",
      hostId: "uia-synthetic-host",
    });
  }
  function anchor(sessionId: string) {
    return `tuvis:uia:v2:${JSON.stringify(["uia-synthetic-pairing", "uia-synthetic-host", "app", sessionId])}`;
  }
  function anchoredAction(sessionId: string): string | null {
    const raw = localStorage.getItem(anchor(sessionId));
    return raw ? (JSON.parse(raw) as { actionId: string }).actionId : null;
  }
  async function sendUia(text: string) {
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: text } });
    await flushAsync();
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls().length).toBeGreaterThan(0));
  }
  function postedActionId(index: number) {
    return JSON.parse(String((sendCalls()[index][1] as RequestInit).body ?? "{}"))
      .actionId as string;
  }

  it("A→B→A 同会话：会话 A 未决锚与 B 互不串味，切回 A 仍锁住 A 的原动作", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
      needsDesktopConfirmation: true,
    };
    const a = render(
      <MessageComposer key="a-1" session={{ id: "sess-A", agentType: "codex", form: "app" }} />
    );
    await screen.findByTestId("composer-input");
    await sendUia("A 的未决正文");
    const aId = postedActionId(0);
    expect(anchoredAction("sess-A")).toBe(aId);
    expect(anchoredAction("sess-B")).toBeNull();

    // 切到 B：A 的锚不随卸载被清（未确认不能假装没发）；B 从干净锚开始。
    a.unmount();
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_delivered",
      route: "desktop_uia",
    };
    const b = render(
      <MessageComposer key="b-1" session={{ id: "sess-B", agentType: "codex", form: "app" }} />
    );
    await screen.findByTestId("composer-input");
    await sendUia("B 的正文");
    const bId = postedActionId(0);
    expect(bId).not.toBe(aId);
    expect(anchoredAction("sess-A")).toBe(aId);
    expect(anchoredAction("sess-B")).toBeNull(); // B delivered → 终态清理
    b.unmount();

    // 切回 A：从锚恢复未决态，send 入口仍锁住 A 的原动作，零新 POST、不换 ID。
    installFetch();
    routes.info = uiaInfo();
    const aAgain = render(
      <MessageComposer key="a-2" session={{ id: "sess-A", agentType: "codex", form: "app" }} />
    );
    await screen.findByTestId("composer-input");
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByRole("button", { name: "只读核对，不重新发送" })).toBeTruthy();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendCalls()).toHaveLength(0);
    expect(anchoredAction("sess-A")).toBe(aId);
    aAgain.unmount();
  });

  it("重载：新实例从 localStorage 恢复未决锚，只读核对沿原 ID，不产生新 POST", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
      needsDesktopConfirmation: true,
    };
    const first = render(
      <MessageComposer key="reload-1" session={{ id: "sess-r", agentType: "codex", form: "app" }} />
    );
    await screen.findByTestId("composer-input");
    await sendUia("重载前正文");
    const originalId = postedActionId(0);
    expect(anchoredAction("sess-r")).toBe(originalId);
    first.unmount();

    // 重载 = 新挂载读取同一 localStorage（草稿由父层/外部状态复原，这里只验证锚）。
    installFetch();
    routes.info = uiaInfo();
    routes.codexActionView = {
      actionId: originalId,
      state: "settled",
      stage: "settled",
      receipt: {
        actionId: originalId,
        route: "desktop_uia",
        delivery: "accepted",
        turnId: "t-r",
        envelopeId: null,
        reasonCode: null,
      },
    };
    render(
      <MessageComposer key="reload-2" session={{ id: "sess-r", agentType: "codex", form: "app" }} />
    );
    await screen.findByTestId("composer-input");
    expect(anchoredAction("sess-r")).toBe(originalId);
    const check = screen.getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(check);
    });
    await flushAsync();
    const gets = fetchMock.mock.calls.filter((c: unknown[]) =>
      String(c[0]).includes("/codex/action?")
    );
    expect(gets.length).toBeGreaterThan(0);
    expect(new URL(String(gets[0][0]), "http://localhost").searchParams.get("action_id")).toBe(
      originalId
    );
    expect(sendCalls()).toHaveLength(0);
    // accepted 终态 → 锚清理（核对成功后只读核对按钮消失）
    expect(anchoredAction("sess-r")).toBeNull();
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
  });

  it("跨卡重挂后 GET 确认送达：按随锚持久化的提交身份清同代稿", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
    };
    const sessionId = "sess-remount-clear";
    const onDraftTextChange = vi.fn();
    function ControlledHost() {
      return (
        <MessageComposer
          session={{ id: sessionId, agentType: "codex", form: "app" }}
          draftText="跨卡重挂的正文"
          draftTextRevision={5}
          draftHostEpoch="host-A"
          onDraftTextChange={onDraftTextChange}
        />
      );
    }

    const originalFetch = fetchMock.getMockImplementation()!;
    let releaseInfo!: () => void;
    let holdInfo = true;
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (holdInfo && String(input).includes("/session-send-info")) {
        holdInfo = false;
        await new Promise<void>((resolve) => {
          releaseInfo = resolve;
        });
      }
      return originalFetch(input, init);
    });
    const first = render(<ControlledHost />);
    await screen.findByTestId("composer-input");
    await waitFor(() => expect(releaseInfo).toBeTypeOf("function"));
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(sendCalls()).toHaveLength(0);
    await act(async () => releaseInfo());
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const actionId = postedActionId(0);
    expect(anchoredAction(sessionId)).toBe(actionId);
    // 草稿身份（宿主代际 + revision）随锚持久化：重挂后仍能判断「同一份提交稿」。
    expect(
      JSON.parse(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`) ?? "{}")
    ).toMatchObject({
      actionId,
      textVersion: 5,
      draftHostEpoch: "host-A",
    });
    first.unmount();

    // A→B→A：父层草稿仍是同代（同宿主 + revision=5），账本后来确认送达。
    routes.codexActionView = {
      actionId,
      state: "settled",
      stage: "settled",
      position: null,
      receipt: {
        actionId,
        route: "desktop_uia",
        delivery: "accepted",
        turnId: null,
        envelopeId: null,
        reasonCode: null,
      },
    };
    render(<ControlledHost />);
    await screen.findByTestId("composer-input");
    const check = screen.getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(check);
    });
    await flushAsync();
    expect(anchoredAction(sessionId)).toBeNull();
    expect(onDraftTextChange).toHaveBeenCalledWith("", 5);
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`)).toBeNull();
    expect(sendCalls()).toHaveLength(1);
  });

  it("另一标签页先核对终态：解共享锚但不误清原宿主草稿，原宿主仍能收敛", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
    };
    const sessionId = "sess-remount-epoch";
    function Host({
      epoch,
      onChange,
    }: {
      epoch: string;
      onChange: (value: string, expected?: number) => void;
    }) {
      return (
        <MessageComposer
          session={{ id: sessionId, agentType: "codex", form: "app" }}
          draftText="提交时的原稿"
          draftTextRevision={5}
          draftHostEpoch={epoch}
          onDraftTextChange={onChange}
        />
      );
    }

    // 标签页 A：创建动作并保持挂载。
    const onDraftTextChangeA = vi.fn();
    const a = render(<Host epoch="host-A" onChange={onDraftTextChangeA} />);
    await within(a.container).findByTestId("composer-input");
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const actionId = postedActionId(0);

    // 账本已确认送达的回执（两个宿主读同一份账本）。
    routes.codexActionView = {
      actionId,
      state: "settled",
      stage: "settled",
      position: null,
      receipt: {
        actionId,
        route: "desktop_uia",
        delivery: "accepted",
        turnId: null,
        envelopeId: null,
        reasonCode: null,
      },
    };

    // 标签页 B（另一个 App 挂载代际）先核对：终态对所有宿主解共享锚，
    // 但非归属页不得清原稿、也不得删 `(:draft)` 关联。
    const b = render(<Host epoch="host-B" onChange={vi.fn()} />);
    await within(b.container).findByTestId("composer-input");
    const bCheck = within(b.container).getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(bCheck);
    });
    await flushAsync();
    expect(anchoredAction(sessionId)).toBeNull();
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`)).not.toBeNull();
    expect(onDraftTextChangeA).not.toHaveBeenCalled();

    // 原宿主 A 仍挂载：锚已被清也能按原动作收敛，并按 (host-A, revision=5) 清同代稿。
    const aCheck = within(a.container).getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(aCheck);
    });
    await flushAsync();
    expect(onDraftTextChangeA).toHaveBeenCalledWith("", 5);
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`)).toBeNull();
  });

  it("另一标签页先解锚后，原宿主重挂仍能从结算票据恢复核对并清同代稿", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
    };
    const sessionId = "sess-settle-ticket";
    function Host({
      epoch,
      onChange,
    }: {
      epoch: string;
      onChange: (value: string, expected?: number) => void;
    }) {
      return (
        <MessageComposer
          session={{ id: sessionId, agentType: "codex", form: "app" }}
          draftText="提交时的原稿"
          draftTextRevision={5}
          draftHostEpoch={epoch}
          onDraftTextChange={onChange}
        />
      );
    }

    // 原宿主 A：创建动作后**切走/卸载**（App 父层仍保留草稿与 revision）。
    const onDraftTextChangeA = vi.fn();
    const a = render(<Host epoch="host-A" onChange={onDraftTextChangeA} />);
    await within(a.container).findByTestId("composer-input");
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const actionId = postedActionId(0);
    a.unmount();

    // 标签页 B 先核对终态：解共享锚，但不动 A 的结算票据与 (:draft) 元数据。
    routes.codexActionView = {
      actionId,
      state: "settled",
      stage: "settled",
      position: null,
      receipt: {
        actionId,
        route: "desktop_uia",
        delivery: "accepted",
        turnId: null,
        envelopeId: null,
        reasonCode: null,
      },
    };
    const b = render(<Host epoch="host-B" onChange={vi.fn()} />);
    await within(b.container).findByTestId("composer-input");
    await act(async () => {
      fireEvent.click(within(b.container).getByRole("button", { name: "只读核对，不重新发送" }));
    });
    await flushAsync();
    expect(anchoredAction(sessionId)).toBeNull();
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`)).not.toBeNull();
    b.unmount();

    // 原宿主 A 重挂时先异步读取 send-info，取得范围后才能读取本宿主票据。
    const infoCallsBefore = fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/session-send-info")
    ).length;
    const a2 = render(<Host epoch="host-A" onChange={onDraftTextChangeA} />);
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length
      ).toBeGreaterThan(infoCallsBefore)
    );
    const check = await within(a2.container).findByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(check);
    });
    await flushAsync();
    expect(onDraftTextChangeA).toHaveBeenCalledWith("", 5);
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`)).toBeNull();
  });

  it("另一页解旧锚并创建新动作后，原宿主结算旧动作不碰新锚与新元数据", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = {
      status: "desktop_uia_maybe_submitted",
      route: "desktop_uia",
    };
    const sessionId = "sess-settle-new-action";
    function Host({
      epoch,
      onChange,
    }: {
      epoch: string;
      onChange: (value: string, expected?: number) => void;
    }) {
      return (
        <MessageComposer
          session={{ id: sessionId, agentType: "codex", form: "app" }}
          draftText="提交时的原稿"
          draftTextRevision={5}
          draftHostEpoch={epoch}
          onDraftTextChange={onChange}
        />
      );
    }

    // 原宿主 A 创建旧动作后卸载。
    const onDraftTextChangeA = vi.fn();
    const a = render(<Host epoch="host-A" onChange={onDraftTextChangeA} />);
    await within(a.container).findByTestId("composer-input");
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const oldActionId = postedActionId(0);
    a.unmount();

    // 标签页 B：先核对旧动作终态（解锚、保留旧票据），随后创建下一笔新动作。
    routes.codexActionView = {
      actionId: oldActionId,
      state: "settled",
      stage: "settled",
      position: null,
      receipt: {
        actionId: oldActionId,
        route: "desktop_uia",
        delivery: "accepted",
        turnId: null,
        envelopeId: null,
        reasonCode: null,
      },
    };
    const b = render(<Host epoch="host-B" onChange={vi.fn()} />);
    await within(b.container).findByTestId("composer-input");
    await act(async () => {
      fireEvent.click(within(b.container).getByRole("button", { name: "只读核对，不重新发送" }));
    });
    await flushAsync();
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(2));
    const newActionId = postedActionId(1);
    expect(newActionId).not.toBe(oldActionId);
    expect(anchoredAction(sessionId)).toBe(newActionId);
    b.unmount();

    // 原宿主 A 切回：优先按本宿主的结算票据恢复**旧**动作的核对入口。
    const a2 = render(<Host epoch="host-A" onChange={onDraftTextChangeA} />);
    await within(a2.container).findByTestId("composer-input");
    const check = within(a2.container).getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(check);
    });
    await flushAsync();

    // 旧动作送达 → 清 A 的同代稿、销 A 的票据；新动作的锚、草稿元数据与票据
    // 必须原样保留。
    expect(onDraftTextChangeA).toHaveBeenCalledWith("", 5);
    expect(anchoredAction(sessionId)).toBe(newActionId);
    expect(
      JSON.parse(localStorage.getItem(`${anchor(sessionId)}:owner:host-B`) ?? "{}").actionId
    ).toBe(newActionId);
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-A`)).toBeNull();
    expect(localStorage.getItem(`${anchor(sessionId)}:owner:host-B`)).not.toBeNull();
  });

  it("IPC 连接翻转不丢已派发的 UIA 动作：在途断→连后迟到 delivered 照常落地，零新 POST", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.send = { status: "desktop_uia_delivered", route: "desktop_uia" };
    routes.sendHang = true;
    const sessionId = "sess-uia-ipc-flip";
    const view = render(
      <MessageComposer session={{ id: sessionId, agentType: "codex", form: "app" }} />
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "翻转期间已派发的正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    const posted = postedActionId(0);
    expect(anchoredAction(sessionId)).toBe(posted);

    // 动作已派发、回执未到：IPC 投影断→连翻转。连接状态是 IPC 通道的结论，
    // 既不推进 UIA 直写的目标代际，也不得让在途回执被 staleTarget 判失效。
    view.rerender(
      <MessageComposer
        session={{ id: sessionId, agentType: "codex", form: "app" }}
        codexDisconnected
      />
    );
    await flushAsync();
    expect(anchoredAction(sessionId)).toBe(posted);
    view.rerender(<MessageComposer session={{ id: sessionId, agentType: "codex", form: "app" }} />);
    await flushAsync();

    await act(async () => {
      releaseSend!(
        Response.json({
          status: "desktop_uia_delivered",
          route: "desktop_uia",
          actionId: posted,
        })
      );
    });
    await flushAsync();

    // 原动作照常收敛：送达、清锚、清稿；全程没有任何换 ID 重发。
    const chip = await screen.findByTestId("send-receipt-desktop-uia");
    expect(chip.getAttribute("data-variant")).toBe("delivered");
    expect(anchoredAction(sessionId)).toBeNull();
    expect(input.value).toBe("");
    expect(sendCalls()).toHaveLength(1);
  });

  it("超时后只读核对返回 not_sent：释放原锚、保留草稿，绝不重发", async () => {
    installFetch();
    routes.info = uiaInfo();
    routes.sendHang = true; // 回执永远不到，只能由前台预算收尾
    const sessionId = "sess-uia-timeout-not-sent";
    const draft = "超时后只读核对的正文";
    render(<MessageComposer session={{ id: sessionId, agentType: "codex", form: "app" }} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    vi.useFakeTimers();
    fireEvent.change(input, { target: { value: draft } });
    await flushAsync();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    const originalId = postedActionId(0);
    expect(anchoredAction(sessionId)).toBe(originalId);
    expect(sendCalls()).toHaveLength(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    // 30 秒预算到期：未确认态，锚与草稿都保留（结果未知，绝不自动重发）。
    expect(screen.getByTestId("send-receipt-desktop-uia").getAttribute("data-variant")).toBe(
      "maybeSubmitted"
    );
    expect(anchoredAction(sessionId)).toBe(originalId);
    expect(input.value).toBe(draft);
    expect(sendCalls()).toHaveLength(1);

    // 人工只读核对：账本明确 not_sent（零投递）→ 锚释放；桌面输入框可能仍有内容，
    // 本地草稿一律保留，且不产生第二条 POST。
    routes.codexActionView = {
      actionId: originalId,
      state: "settled",
      stage: "settled",
      position: null,
      receipt: {
        actionId: originalId,
        route: "desktop_uia",
        delivery: "not_sent",
        turnId: null,
        envelopeId: null,
        reasonCode: null,
      },
      uiaEditorMayHoldDraft: true,
      uiaNavigationMayHaveOccurred: false,
    };
    const check = screen.getByRole("button", { name: "只读核对，不重新发送" });
    await act(async () => {
      fireEvent.click(check);
    });
    await flushAsync();
    const gets = fetchMock.mock.calls.filter((c: unknown[]) =>
      String(c[0]).includes("/codex/action?")
    );
    expect(gets.length).toBeGreaterThan(0);
    const matching = gets.find(
      (call: unknown[]) =>
        new URL(String(call[0]), "http://localhost").searchParams.get("action_id") === originalId
    );
    expect(matching).toBeDefined();
    const url = new URL(String(matching![0]), "http://localhost");
    expect(url.searchParams.get("action_id")).toBe(originalId);
    expect(url.searchParams.get("uia_thread_id")).toBe(sessionId);

    expect(anchoredAction(sessionId)).toBeNull();
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    const chip = screen.getByTestId("send-receipt-desktop-uia");
    expect(chip.getAttribute("data-variant")).toBe("touchedNotSubmitted");
    expect(chip.textContent).toContain("未发送");
    expect(input.value).toBe(draft);
    expect(sendCalls()).toHaveLength(1);
  });

  it("新草稿不清：未决锚存在时用户编辑的新草稿，迟到 delivered 也不得被代清", async () => {
    installFetch();
    routes.info = uiaInfo();
    // 挂起首次投递，制造「在途期间用户编辑新草稿」窗口。
    routes.sendHang = true;
    render(<MessageComposer session={{ id: "sess-new", agentType: "codex", form: "app" }} />);
    await screen.findByTestId("composer-input");
    await sendUia("已提交的旧正文");
    const submittedId = postedActionId(0);

    // 在途期间编辑出新草稿（提交时点冻结的版本已前移）。
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "用户新草稿" } });
    await flushAsync();
    expect(input.value).toBe("用户新草稿");

    await act(async () => {
      releaseSend!(
        Response.json({
          status: "desktop_uia_delivered",
          route: "desktop_uia",
          actionId: submittedId,
        })
      );
    });
    await flushAsync();
    // 迟到 delivered 只清锚、出新回执；新草稿是用户当场编辑的，绝非旧提交版本，必须保留。
    expect(anchoredAction("sess-new")).toBeNull();
    expect(screen.getByTestId("send-receipt-desktop-uia").getAttribute("data-variant")).toBe(
      "delivered"
    );
    expect(input.value).toBe("用户新草稿");
  });
});
