import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
// T12 · Codex Desktop D23 逐回合接力（前端契约测试）
//
// 边界说明（职责分工，避免把模拟当实现）：
// - **派发权在 Rust hub**（`services::codex_control::router::flush_thread`）。真实
//   的「一次自然终态只领取一条 / 绑定下一条的 Turn / 未知与旧合发批次不拆发」
//   由 `codex_control_remote` 的 Rust 集成测试断言；本文件不重新实现调度器。
// - 本文件在 **HTTP/SSE 边界**上镜像服务端的 D23 契约（`D23HostSim`），并驱动
//   真实的前端组件（MessageComposer / CodexQueuePanel）验证浏览器侧的可观察行为：
//   ① 用户发送只产生自己的正文（A 运行期间无出站中断）；
//   ② 服务端逐回合接力时，浏览器**绝不**自行发送队首（出站次数/正文为判据，
//      不以列表行消失为判据）；
//   ③ 队列面板只对 queued（尚未派发）行提供插队/撤回/编辑；accepted/unknown
//      与旧合发批成员只呈现状态，不提供任何重试/重发入口；
//   ④ 重复终态、空闲刷新、重启（重挂载）与迟到回执都不改变出站序列。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import MessageComposer from "@/mobile/MessageComposer";
import CodexQueuePanel from "@/mobile/CodexQueuePanel";
import * as codexIpcApi from "@/mobile/codexIpcApi";
import type { CodexActionState, CodexQueueView } from "@/mobile/codexIpcApi";
import type { CodexTurnControl } from "@/mobile/useCodexTurnControl";

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
  resetConfirmedTarget();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

beforeEach(() => {
  installConfirmedTarget({ sessions: [["sess-1", "codex"]] });
  let actionSequence = 0;
  vi.spyOn(codexIpcApi, "newActionId").mockImplementation(() => `user-${++actionSequence}`);
  sendPosts.length = 0;
});

// ============================================================
// D23HostSim：服务端账本/接力的 HTTP 边界替身
// ============================================================

interface SimRow {
  actionId: string;
  body: string;
  state: CodexActionState;
  turnId?: string | null;
  /** 旧版本合发批次成员（历史账本样本；新接力不得拆发/重发）。 */
  legacyBatch?: boolean;
}

/** 服务端 D23 接力的可观察输出：`relayOutbound` 只记录**服务端**实际派发的
 *  正文，`userSendBodies` 只记录浏览器发起的 POST /session-send 正文。 */
const sendPosts: string[] = [];

class D23HostSim {
  /** 当前模型回合；null = 空闲（可接力下一条）。 */
  runningTurnId: string | null = "turn-a";
  /** 本轮是否被「投递未知」冻结（未知不是自然终态，不得自动接力下一条）。 */
  blockedUnknown = false;
  pending: SimRow[] = [];
  history: SimRow[] = [];
  /** 服务端实际发出的 wire 正文（每回合至多一条）。 */
  relayOutbound: { body: string; turnId: string | null; actionId: string }[] = [];
  /** 浏览器 POST /session-send 的正文（只应包含用户显式发送）。 */
  userSendBodies: string[] = [];
  /** HTTP handler：用户发送 -> 按当前回合状态入队（运行中）或拒绝直发。 */
  userSend(body: string, actionId: string) {
    this.userSendBodies.push(body);
    this.pending.push({ actionId, body, state: "queued" });
    return { status: "codex_queued" as const, actionId, position: this.pending.length };
  }

  /** 服务端自然终态事件：只领取并派发**一条**；重复/过期 turnId 是 no-op。 */
  settleTurn(turnId: string): void {
    if (this.runningTurnId !== turnId) return; // 重复 A 终态/旧快照：不得再领 C
    this.runningTurnId = null;
    if (this.blockedUnknown) return; // 未知冻结：不构成自然接力
    const head = this.pending.shift();
    if (head === undefined) return;
    const nextTurn = `turn-${head.actionId}`;
    head.state = "accepted";
    head.turnId = nextTurn;
    this.history.push(head);
    this.runningTurnId = nextTurn;
    this.relayOutbound.push({
      actionId: head.actionId,
      body: head.body,
      turnId: nextTurn,
    });
  }

  /** A 自然终态后，服务端对 B 的 start-turn 回执未知（无回合身份）：
   *  B 只写出一次、定格 unknown，C 保持待发且不得被多次快照/重启接力。 */
  settleTurnUnknown(turnId: string): void {
    if (this.runningTurnId !== turnId) return;
    this.runningTurnId = null;
    const head = this.pending.shift();
    if (head === undefined) return;
    head.state = "unknown";
    head.turnId = null;
    this.history.push(head);
    this.blockedUnknown = true;
    this.relayOutbound.push({
      actionId: head.actionId,
      body: head.body,
      turnId: null,
    });
  }

  /** 迟到回执：只收敛账本事实，**不触发**接力（自然终态事件才可触发）。 */
  lateReceipt(actionId: string, turnId: string): void {
    const row = this.history.find((r) => r.actionId === actionId);
    if (row === undefined || row.state !== "unknown") return;
    row.state = "accepted";
    row.turnId = turnId;
    this.blockedUnknown = false;
    this.runningTurnId = turnId;
  }

  /** 旧版本合发批次：两条成员共享同一 canonical turn，均已 accepted。 */
  seedLegacyBatch(): void {
    this.history.push(
      {
        actionId: "legacy-a",
        body: "旧批一",
        state: "accepted",
        turnId: "turn-legacy",
        legacyBatch: true,
      },
      {
        actionId: "legacy-b",
        body: "旧批二",
        state: "accepted",
        turnId: "turn-legacy",
        legacyBatch: true,
      }
    );
  }

  view(): CodexQueueView {
    const actions = [
      ...this.pending.map((row, index) => ({
        actionId: row.actionId,
        state: row.state,
        position: index + 1,
        receipt: null,
        textPreview: row.body,
      })),
      ...this.history.map((row) => ({
        actionId: row.actionId,
        state: row.state,
        position: null,
        receipt: {
          actionId: row.actionId,
          delivery: row.state === "unknown" ? "unknown_delivery" : "accepted",
          route: "desktop_ipc",
          turnId: row.turnId ?? null,
          envelopeId: null,
          reasonCode: row.state === "unknown" ? "disconnected" : null,
        },
        // accepted/unknown 行服务端不提供正文预览（与真实 GET /codex/queue 一致）。
        textPreview: undefined,
      })),
    ];
    return {
      actions,
      blockedReasonCode:
        this.runningTurnId !== null || this.blockedUnknown ? "native_turn_pending" : null,
      blockedActionIds: [],
      canInterrupt: false,
      queuePaused: false,
    };
  }
}

// ============================================================
// 前端宿主：真实 composer + 真实队列面板 + 固定停止控制器
// ============================================================

function turnControlFor(running: boolean, turnId: string): CodexTurnControl {
  return {
    canStop: false,
    turnRunning: running,
    stopping: false,
    activeTurnId: running ? turnId : null,
    result: null,
    stop: async () => ({ kind: "no_active_turn" }),
    clearResult: () => {},
  };
}

function D23Host({ running, externalRefresh }: { running: boolean; externalRefresh: number }) {
  const [refresh, setRefresh] = useState(0);
  const turnControl = turnControlFor(running, "turn-a");
  return (
    <div>
      <MessageComposer
        session={{ id: "sess-1" }}
        turnControl={turnControl}
        onQueueChanged={() => setRefresh((v) => v + 1)}
      />
      <CodexQueuePanel
        sessionId="sess-1"
        turnControl={turnControl}
        refreshSignal={refresh + externalRefresh}
        onEditDraft={() => {}}
      />
    </div>
  );
}

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status });
}

function installFetch(sim: D23HostSim) {
  const fn = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/m/api/v1/channel")) {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    if (url.includes("/codex/queue")) return json(sim.view());
    if (url.includes("/session-send-info")) {
      return json({
        injectable: true,
        channels: ["headless_codex_queue"],
        visibility: "realtime",
      });
    }
    if (url.includes("/session-send")) {
      const payload = JSON.parse(String(init?.body ?? "{}")) as { text?: string; actionId: string };
      const text = payload.text ?? "";
      sendPosts.push(text);
      return json(sim.userSend(text, payload.actionId));
    }
    if (url.includes("/session-approve-options")) {
      return json({
        available: false,
        options: [],
        verifiedWith: "t",
        currentVersion: null,
        drift: false,
      });
    }
    if (url.includes("/session-question")) return json({ available: false, questions: [] });
    if (url.includes("/session-files")) return json({ files: [], truncated: false });
    if (url.includes("/session-queue")) return json({ items: [] });
    if (url.includes("/codex/action")) {
      return json({ actionId: "user-1", state: "queued", position: null, receipt: null });
    }
    return json({});
  });
  vi.stubGlobal("fetch", fn);
}

async function flushAsync() {
  for (let i = 0; i < 8; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function sendText(text: string) {
  const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
  await act(async () => {
    fireEvent.change(input, { target: { value: text } });
  });
  await flushAsync();
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(sendPosts).toContain(text));
  await flushAsync();
}

async function waitForComposer() {
  await screen.findByTestId("composer-input");
}

// ============================================================
// 主序：A 运行 -> 入队 B/C -> A 终态只派 B -> B 终态才派 C
// ============================================================

describe("CodexD23Queue：逐回合接力只产出一条正文", () => {
  it("A 运行期间入队 B/C；A 自然终态只出站 B 一次；重复终态/空闲/重启不出站 C；B 新回合终态后才出站 C 一次", async () => {
    const sim = new D23HostSim();
    installFetch(sim);

    const view = render(<D23Host running externalRefresh={0} />);
    await waitForComposer();

    // A 运行期间用户发送 B、C：只产生两次**用户** POST，无自动出站。
    await sendText("B 正文");
    await sendText("C 正文");
    expect(sendPosts).toEqual(["B 正文", "C 正文"]);
    expect(sim.userSendBodies).toEqual(["B 正文", "C 正文"]);
    expect(sim.relayOutbound).toEqual([]);
    expect(sim.pending.map((row) => row.actionId)).toEqual(["user-1", "user-2"]);
    // 两条都还是 pending：有插队/撤回/编辑入口（面板刷新经 250ms 去抖，须等落地）。
    await waitFor(() => expect(screen.getByTestId("codex-queue-row-user-1")).toBeTruthy());
    await waitFor(() => expect(screen.getByTestId("codex-queue-row-user-2")).toBeTruthy());
    for (const id of ["user-1", "user-2"]) {
      expect(screen.getByTestId(`codex-queue-row-${id}`)).toBeTruthy();
      expect(screen.getByTestId(`codex-queue-prioritize-${id}`)).toBeTruthy();
      expect(screen.getByTestId(`codex-queue-retract-${id}`)).toBeTruthy();
      expect(screen.getByTestId(`codex-queue-edit-${id}`)).toBeTruthy();
    }

    // 服务端观察 A 自然终态：只派 B 的原正文一次。
    act(() => sim.settleTurn("turn-a"));
    view.rerender(<D23Host running={false} externalRefresh={1} />);
    await waitFor(() => expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]));
    expect(sendPosts).toEqual(["B 正文", "C 正文"]); // 前端没有替服务端发 B

    // 重复 A 终态 + 空闲刷新：不得派 C。
    for (let i = 0; i < 3; i += 1) {
      act(() => sim.settleTurn("turn-a"));
      view.rerender(<D23Host running externalRefresh={2 + i} />);
      await flushAsync();
    }
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]);
    expect(sendPosts).toEqual(["B 正文", "C 正文"]);
    expect(sim.pending.map((row) => row.body)).toEqual(["C 正文"]);
    // B 已是 accepted（历史行），不发任何动作；C 仍 pending 且动作只在 C 上。
    await waitFor(() => expect(screen.getByTestId("codex-queue-row-user-1")).toBeTruthy());
    await waitFor(() => expect(screen.queryByTestId("codex-queue-retract-user-1")).toBeNull());
    expect(screen.queryByTestId("codex-queue-prioritize-user-1")).toBeNull();
    expect(screen.getByTestId("codex-queue-retract-user-2")).toBeTruthy();

    // 重启（前端重挂载）同样不改变出站序列；C 仍在账本待发。
    view.unmount();
    render(<D23Host running externalRefresh={10} />);
    await waitForComposer();
    await flushAsync();
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]);
    expect(sendPosts).toEqual(["B 正文", "C 正文"]);
    expect(sim.pending.map((row) => row.body)).toEqual(["C 正文"]);

    // B 开启的新回合自然终态 -> 才恰好派 C 一次。
    act(() => sim.settleTurn("turn-user-1"));
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文", "C 正文"]);
    expect(sendPosts).toEqual(["B 正文", "C 正文"]);
    expect(sim.pending).toEqual([]);
    // C 终态（队列空）不得再出站任何内容。
    act(() => sim.settleTurn("turn-user-2"));
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文", "C 正文"]);
  });

  it("B 投递未知：不是自然终态，重复终态/空闲/重启不接力 C；迟到回执也不触发；B 的真正回合终态后才派 C", async () => {
    const sim = new D23HostSim();
    installFetch(sim);
    const view = render(<D23Host running externalRefresh={0} />);
    await waitForComposer();
    await sendText("B 正文");
    await sendText("C 正文");

    // A 终态 -> B start-turn 结果未知（无回合身份）：B 恰好写出一次，C 留队。
    act(() => sim.settleTurnUnknown("turn-a"));
    view.rerender(<D23Host running={false} externalRefresh={1} />);
    await waitFor(() => expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]));
    expect(sim.pending.map((row) => row.body)).toEqual(["C 正文"]);
    for (let i = 0; i < 3; i += 1) {
      act(() => sim.settleTurn("turn-a"));
      view.rerender(<D23Host running={false} externalRefresh={2 + i} />);
      await flushAsync();
    }
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]);
    // 未知行只呈现状态，不提供任何重试/撤回/插队入口。
    await waitFor(() => expect(screen.getByTestId("codex-queue-row-user-1")).toBeTruthy());
    await waitFor(() => expect(screen.queryByTestId("codex-queue-retract-user-1")).toBeNull());
    expect(screen.queryByTestId("codex-queue-edit-user-1")).toBeNull();
    expect(screen.queryByTestId("codex-queue-prioritize-user-1")).toBeNull();

    // 重启：未知 B 不得被拆发/重发；C 仍需等真实回合终态。
    view.unmount();
    render(<D23Host running={false} externalRefresh={10} />);
    await waitForComposer();
    await flushAsync();
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]);
    expect(sendPosts).toEqual(["B 正文", "C 正文"]);

    // 迟到回执只收敛账本（unknown -> accepted + turn），**不触发**接力。
    act(() => sim.lateReceipt("user-1", "turn-user-1"));
    await flushAsync();
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文"]);
    expect(sim.pending.map((row) => row.body)).toEqual(["C 正文"]);

    // B 的真实回合自然终态 -> C 恰好一次。
    act(() => sim.settleTurn("turn-user-1"));
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["B 正文", "C 正文"]);
    expect(sim.pending).toEqual([]);
  });

  it("旧版本已派合发批次：成员只呈现历史状态，不拆批/不重发/不产生新的接力正文", async () => {
    const sim = new D23HostSim();
    // 旧批次已在此前派出；当前正在跑的就是它的 canonical turn-legacy。
    sim.runningTurnId = "turn-legacy";
    sim.seedLegacyBatch();
    sim.pending.push({ actionId: "next-new", body: "下一条普通消息", state: "queued" });
    installFetch(sim);

    render(<D23Host running={false} externalRefresh={0} />);
    await waitForComposer();
    // 两个旧成员是历史行：只显示状态，不出现任何逐项动作/重试入口。
    for (const id of ["legacy-a", "legacy-b"]) {
      await waitFor(() => expect(screen.getByTestId(`codex-queue-row-${id}`)).toBeTruthy());
      expect(screen.queryByTestId(`codex-queue-retract-${id}`)).toBeNull();
      expect(screen.queryByTestId(`codex-queue-edit-${id}`)).toBeNull();
      expect(screen.queryByTestId(`codex-queue-prioritize-${id}`)).toBeNull();
    }
    // 旧批成员不是队列项：服务端接力只会派新的 queued 行，且只派一条。
    expect(sim.relayOutbound).toEqual([]);
    act(() => sim.settleTurn("turn-legacy"));
    expect(sim.relayOutbound.map((item) => item.body)).toEqual(["下一条普通消息"]);
    expect(sim.relayOutbound.map((item) => item.actionId)).not.toContain("legacy-a");
    expect(sim.relayOutbound.map((item) => item.actionId)).not.toContain("legacy-b");
    expect(sendPosts).toEqual([]);
  });
});
