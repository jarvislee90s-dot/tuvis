// T16：纯投影契约（2026-11-26）
//
// 全部输入均为 **SYNTHETIC（合成）** 消息，仅验证 message-fold 的投影规则：
// 稳定键、显式边界、状态白名单、身份不可靠降级与可靠时长省略。产品接入按 T15
// 取证结论保持逐工具折叠。
import { describe, expect, it } from "vitest";
import {
  isProcessFoldable,
  projectTurnActivity as projectTurnActivityWithEligibility,
  stableMessageKeys,
  turnActivityEntryKey,
  turnActivitySegmentKey,
  type TurnActivityMessage,
  type TurnActivityMessageRow,
  type TurnActivityPending,
  type TurnActivityProjection,
  type TurnActivityProjectionOptions,
  type TurnActivitySegmentRow,
} from "@/mobile/message-fold";

const SYNTHETIC_SOURCE = { kind: "synthetic", contentState: "ready", stale: false } as const;

function projectTurnActivity<
  M extends TurnActivityMessage,
  P extends TurnActivityPending = TurnActivityPending,
>(
  sessionId: string,
  messages: readonly M[],
  options: TurnActivityProjectionOptions<P> = {}
): TurnActivityProjection<M, P> {
  return projectTurnActivityWithEligibility(sessionId, messages, {
    source: SYNTHETIC_SOURCE,
    ...options,
  });
}

interface TestMessage extends TurnActivityMessage {
  /** 仅用于断言原顺序；投影不消费正文。 */
  content: string;
  id?: string;
  commandExecution?: unknown;
}

function m(seq: number, kind: string, extra: Partial<TestMessage> = {}): TestMessage {
  return {
    seq,
    kind,
    role: kind === "user" ? "user" : "assistant",
    ts: 1000,
    content: `${kind}-${seq}`,
    ...extra,
  };
}

function statusOf(
  projection: TurnActivityProjection<TestMessage>,
  index: number
): TurnActivitySegmentRow<TestMessage> {
  const row = projection.rows[index];
  if (row?.type !== "segment") throw new Error(`row ${index} is not a segment`);
  return row;
}

function statusRows(projection: TurnActivityProjection<TestMessage>) {
  return projection.rows.filter((row) => row.type === "status");
}

function segmentsOf(projection: TurnActivityProjection<TestMessage>) {
  return projection.rows.filter(
    (row): row is TurnActivitySegmentRow<TestMessage> => row.type === "segment"
  );
}

function messageRowsOf(projection: TurnActivityProjection<TestMessage>) {
  return projection.rows.filter(
    (row): row is TurnActivityMessageRow<TestMessage> => row.type === "message"
  );
}

function perToolRowsOf(projection: TurnActivityProjection<TestMessage>) {
  return messageRowsOf(projection).filter((row) => row.perToolFold);
}

describe("projectTurnActivity：UI-A Codex 生产资格（DERIVED）", () => {
  const codexSource = {
    kind: "codexDesktop",
    contentState: "ready",
    stale: false,
    freshMessageIds: new Set(["u1", "exec1", "exec2", "steer1", "a1", "mystery"]),
    freshTurnIds: new Set(["turn-codex"]),
  } as const;

  function codexMessage(
    id: string,
    kind: string,
    extra: Partial<TestMessage> & { commandExecution?: unknown } = {}
  ): TestMessage {
    return {
      ...m(0, kind, {
        id,
        turnId: "turn-codex",
        turnStatus: "inProgress",
        ...extra,
      }),
      id,
    } as TestMessage;
  }

  it("结构化 commandExecution 才可入外层；steering 与最终正文保持可见", () => {
    const messages = [
      codexMessage("u1", "userMessage"),
      codexMessage("exec1", "commandExecution", {
        commandExecution: {
          command: "pnpm test",
          cwd: "/workspace",
          output: "ok",
          status: "completed",
          exitCode: 0,
          redacted: false,
          truncated: false,
        },
      }),
      codexMessage("steer1", "steeringUserMessage", { role: "user" }),
      codexMessage("exec2", "commandExecution", {
        commandExecution: {
          command: "pnpm build",
          cwd: "/workspace",
          output: null,
          status: "inProgress",
          exitCode: null,
          redacted: false,
          truncated: false,
        },
      }),
      codexMessage("a1", "agentMessage"),
    ];
    const projection = projectTurnActivity("sess-codex", messages, { source: codexSource });

    expect(projection.rows.map((row) => row.type)).toEqual([
      "message",
      "segment",
      "message",
      "segment",
      "message",
    ]);
    const segments = segmentsOf(projection);
    expect(segments[0].messages.map((message) => message.id)).toEqual(["exec1"]);
    expect(segments[1].messages.map((message) => message.id)).toEqual(["exec2"]);
    expect(messageRowsOf(projection).map((row) => row.message.kind)).toEqual([
      "userMessage",
      "steeringUserMessage",
      "agentMessage",
    ]);
  });

  it("缺 item id / 未知 item / 非 ready 或 stale 来源时逐工具降级，不把失败或取消当成功", () => {
    const valid = codexMessage("exec1", "commandExecution", {
      commandExecution: { command: "pwd", status: "failed" },
      turnStatus: "failed",
    });
    const base = [
      codexMessage("u1", "userMessage", { turnStatus: "failed" }),
      valid,
      codexMessage("a1", "agentMessage", { turnStatus: "failed" }),
    ];
    for (const source of [
      { ...codexSource, contentState: "partial" as const },
      { ...codexSource, stale: true },
    ]) {
      const projection = projectTurnActivity("sess-codex", base, { source });
      expect(projection.hasSegments).toBe(false);
      expect(perToolRowsOf(projection).map((row) => row.message.id)).toEqual(["exec1"]);
      expect(statusRows(projection)[0]).toMatchObject({ status: "failed" });
    }
    for (const messages of [
      [base[0], { ...valid, id: undefined }, base[2]],
      [base[0], valid, codexMessage("mystery", "collabToolCall"), base[2]],
    ]) {
      const projection = projectTurnActivity("sess-codex", messages as TestMessage[], {
        source: codexSource,
      });
      expect(projection.hasSegments).toBe(false);
    }
  });

  it("pending 以 turnId+itemId 落在操作项之后且不被折叠；缺归属时卡片仍可见但整回合降级", () => {
    const messages = [
      codexMessage("u1", "userMessage"),
      codexMessage("exec1", "commandExecution", {
        commandExecution: { command: "rm --dry-run", status: "inProgress" },
      }),
      codexMessage("a1", "agentMessage"),
    ];
    const pending = [
      { requestKey: "n:7", turnId: "turn-codex", itemId: "exec1" },
      { requestKey: "n:8", turnId: null, itemId: null },
    ];
    const projection = projectTurnActivity("sess-codex", messages, {
      source: codexSource,
      pending,
    });

    expect(projection.rows.map((row) => row.type)).toEqual([
      "message",
      "message",
      "pending",
      "message",
      "pending",
    ]);
    expect(projection.hasSegments).toBe(false);
    const pendingRows = projection.rows.filter((row) => row.type === "pending");
    expect(pendingRows.map((row) => row.pending.requestKey)).toEqual(["n:7", "n:8"]);
    expect(perToolRowsOf(projection).map((row) => row.message.id)).toEqual(["exec1"]);
  });

  it("尾窗同 id 新状态覆盖缓存；completed 只在当前尾窗事实下生成摘要", async () => {
    const { mergeCodexHistoryWithRetained } = await import("@/mobile/codex-history");
    const cached = [
      codexMessage("u1", "userMessage", { turnStatus: "inProgress" }),
      codexMessage("exec1", "commandExecution", {
        turnStatus: "inProgress",
        commandExecution: { command: "pnpm test", status: "inProgress" },
      }),
      codexMessage("a1", "agentMessage", { turnStatus: "inProgress" }),
    ];
    const completed = cached.map((message) => ({ ...message, turnStatus: "completed" }));
    const merged = mergeCodexHistoryWithRetained(
      completed,
      [
        {
          anchorToken: "token",
          beforeId: null,
          messages: cached,
          nextBefore: null,
          nextToken: "",
          bytes: 1,
        },
      ],
      [],
      "token"
    );
    const projection = projectTurnActivity("sess-codex", merged, { source: codexSource });
    expect(merged.map((message) => `${message.id}:${message.turnStatus}`)).toEqual([
      "u1:completed",
      "exec1:completed",
      "a1:completed",
    ]);
    expect(segmentsOf(projection)[0].status).toBe("completed");
  });

  it("缓存独有 Turn 的状态不是当前事实：不折叠，也不显示过期 running/failed", () => {
    for (const turnStatus of ["inProgress", "failed"] as const) {
      const messages = [
        codexMessage("u1", "userMessage", { turnStatus }),
        codexMessage("exec1", "commandExecution", {
          turnStatus,
          commandExecution: { command: "pwd", status: "completed" },
        }),
        codexMessage("a1", "agentMessage", { turnStatus }),
      ];
      const projection = projectTurnActivity("sess-codex", messages, {
        source: { ...codexSource, freshMessageIds: new Set(), freshTurnIds: new Set() },
      });
      expect(projection.hasSegments).toBe(false);
      expect(statusRows(projection)).toHaveLength(0);
      expect(perToolRowsOf(projection).map((row) => row.message.id)).toEqual(["exec1"]);
    }
  });

  it("缓存 Turn 无新鲜状态时，当前 pending 的失败事实仍直接可见", () => {
    const messages = [
      codexMessage("u1", "userMessage", { turnStatus: "inProgress" }),
      codexMessage("exec1", "commandExecution", {
        turnStatus: "inProgress",
        commandExecution: { command: "pwd", status: "inProgress" },
      }),
      codexMessage("a1", "agentMessage", { turnStatus: "inProgress" }),
    ];
    const projection = projectTurnActivity("sess-codex", messages, {
      source: { ...codexSource, freshMessageIds: new Set(), freshTurnIds: new Set() },
      pending: [{ requestKey: "n:9", turnId: "turn-codex", itemId: "exec1", turnStatus: "failed" }],
    });
    expect(projection.hasSegments).toBe(false);
    expect(statusRows(projection)).toHaveLength(1);
    expect(statusRows(projection)[0]).toMatchObject({ turnId: "turn-codex", status: "failed" });
  });

  it("pending 缺 turnId 或 turnId/itemId 跨 Turn 冲突时只能末尾显示，不挂进错误 Turn", () => {
    for (const pending of [
      [{ requestKey: "missing-turn", turnId: null, itemId: "exec1" }],
      [{ requestKey: "wrong-turn", turnId: "turn-other", itemId: "exec1" }],
    ]) {
      const messages = [
        codexMessage("u1", "userMessage"),
        codexMessage("exec1", "commandExecution", {
          commandExecution: { command: "pwd", status: "inProgress" },
        }),
        codexMessage("a1", "agentMessage"),
      ];
      const projection = projectTurnActivity("sess-codex", messages, {
        source: codexSource,
        pending,
      });
      expect(projection.hasSegments).toBe(false);
      expect(projection.rows.map((row) => row.type)).toEqual([
        "message",
        "message",
        "message",
        "pending",
      ]);
      expect(perToolRowsOf(projection).map((row) => row.message.id)).toEqual(["exec1"]);
    }
  });

  it("无 turnId 的未知/子代理项撤销相邻 Turn 外层资格，前后工具都逐项降级", () => {
    const unknown = { ...codexMessage("unknown", "collabToolCall"), turnId: undefined };
    const messages = [
      codexMessage("u1", "userMessage"),
      codexMessage("exec1", "commandExecution", {
        commandExecution: { command: "one", status: "inProgress" },
      }),
      unknown,
      codexMessage("exec2", "commandExecution", {
        commandExecution: { command: "two", status: "inProgress" },
      }),
      codexMessage("a1", "agentMessage"),
    ];
    const projection = projectTurnActivity("sess-codex", messages, { source: codexSource });
    expect(projection.hasSegments).toBe(false);
    expect(perToolRowsOf(projection).map((row) => row.message.id)).toEqual(["exec1", "exec2"]);
    expect(messageRowsOf(projection).some((row) => row.message.kind === "collabToolCall")).toBe(
      true
    );
  });

  it("重复或缺失 requestKey 不产生重复 pending row key", () => {
    const messages = [codexMessage("u1", "userMessage")];
    const pending = [
      { requestKey: "same", turnId: null, itemId: null },
      { requestKey: "same", turnId: "turn-other", itemId: "other" },
      { requestKey: "", turnId: null, itemId: null },
      { requestKey: "", turnId: "turn-other", itemId: "other" },
    ];
    const projection = projectTurnActivity("sess-codex", messages, {
      source: codexSource,
      pending,
    });
    const keys = projection.rows.filter((row) => row.type === "pending").map((row) => row.key);
    expect(new Set(keys).size).toBe(4);
  });
});

describe("projectTurnActivity：主序列与段身份（SYNTHETIC）", () => {
  const turn = (status: string): TestMessage[] => [
    m(0, "user", { turnId: "turn-1", turnStatus: status }),
    m(1, "plan", { turnId: "turn-1", turnStatus: status }),
    m(2, "thinking", { turnId: "turn-1", turnStatus: status }),
    m(3, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: status }),
    m(4, "approval", { turnId: "turn-1", turnStatus: status }),
    m(5, "assistant", { turnId: "turn-1", turnStatus: status }),
  ];

  it("已知执行类连续段进外层；计划/审批/正文保持可见并切断执行段", () => {
    const projection = projectTurnActivity("sess-1", turn("inProgress"));
    expect(projection.hasSegments).toBe(true);
    expect(projection.rows.map((row) => row.type)).toEqual([
      "message",
      "message",
      "segment",
      "message",
      "message",
    ]);

    const segment = statusOf(projection, 2);
    expect(segment.key).toBe(turnActivitySegmentKey("sess-1", "turn-1", 1));
    expect(segment.sessionId).toBe("sess-1");
    expect(segment.turnId).toBe("turn-1");
    expect(segment.segmentIndex).toBe(1);
    expect(segment.messages.map((message) => message.seq)).toEqual([2, 3]);
    expect(segment.status).toBe("inProgress");
    // 计数逐项命名对象，不含裸总数。
    expect(segment.counts).toEqual({ toolCalls: 1, toolResults: 0, thinking: 1 });
    expect(segment.durationMs).toBeNull();
  });

  it("段键只由 sessionId + turnId + 段序号决定，seq 重排不改变键", () => {
    const first = projectTurnActivity("sess-1", turn("completed"));
    const renumbered = turn("completed").map((message, index) => ({
      ...message,
      seq: message.seq + 100 + index,
    }));
    const second = projectTurnActivity("sess-1", renumbered);

    expect(statusOf(first, 2).key).toBe(statusOf(second, 2).key);
    expect(turnActivityEntryKey(statusOf(first, 2).key, 0)).toBe(
      turnActivityEntryKey(statusOf(second, 2).key, 0)
    );

    // 会话 / 回合 / 段任一变化都必须换键。
    expect(turnActivitySegmentKey("sess-1", "turn-1", 1)).not.toBe(
      turnActivitySegmentKey("sess-2", "turn-1", 1)
    );
    expect(turnActivitySegmentKey("sess-1", "turn-1", 1)).not.toBe(
      turnActivitySegmentKey("sess-1", "turn-2", 1)
    );
    expect(turnActivitySegmentKey("sess-1", "turn-1", 1)).not.toBe(
      turnActivitySegmentKey("sess-1", "turn-1", 2)
    );
  });

  it("同一回合的 user 插话切出两个段；两个段各自编号", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(1, "thinking", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(2, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "inProgress" }),
      m(3, "user", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(4, "tool-call", { toolName: "Read", turnId: "turn-1", turnStatus: "inProgress" }),
      m(5, "assistant", { turnId: "turn-1", turnStatus: "inProgress" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);

    expect(projection.rows.map((row) => row.type)).toEqual([
      "message",
      "segment",
      "message",
      "segment",
      "message",
    ]);
    expect(statusOf(projection, 1).segmentIndex).toBe(1);
    expect(statusOf(projection, 1).messages.map((message) => message.seq)).toEqual([1, 2]);
    expect(statusOf(projection, 3).segmentIndex).toBe(2);
    expect(statusOf(projection, 3).messages.map((message) => message.seq)).toEqual([4]);
  });
});

describe("projectTurnActivity：状态白名单（SYNTHETIC）", () => {
  const turn = (statuses: (string | null | undefined)[]): TestMessage[] => [
    m(0, "user", { turnId: "turn-1", turnStatus: statuses[0] }),
    m(1, "thinking", { turnId: "turn-1", turnStatus: statuses[1] }),
    m(2, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: statuses[2] }),
    m(3, "assistant", { turnId: "turn-1", turnStatus: statuses[3] }),
  ];

  it("completed / inProgress 原样识别；completed 不额外产生阻断行", () => {
    const projection = projectTurnActivity("sess-1", turn(Array(4).fill("completed") as string[]));
    expect(statusOf(projection, 1).status).toBe("completed");
    expect(statusRows(projection)).toHaveLength(0);
  });

  it("failed / interrupted / cancelled 在首行前产生可见阻断行", () => {
    for (const status of ["failed", "interrupted", "cancelled"] as const) {
      const projection = projectTurnActivity("sess-1", turn(Array(4).fill(status) as string[]));
      expect(projection.rows[0].type).toBe("status");
      const row = projection.rows[0];
      if (row.type !== "status") throw new Error("expected status row");
      expect(row.turnId).toBe("turn-1");
      expect(row.status).toBe(status);
      expect(statusOf(projection, 2).status).toBe(status);
    }
  });

  it("最新消息状态权威：旧 inProgress 不压过新 failed（反之亦然）", () => {
    const newestFailed = projectTurnActivity(
      "sess-1",
      turn(["inProgress", "inProgress", "inProgress", "failed"])
    );
    expect(statusOf(newestFailed, 2).status).toBe("failed");
    expect(statusRows(newestFailed)).toHaveLength(1);
    expect(newestFailed.rows[0].type).toBe("status");

    const newestInProgress = projectTurnActivity(
      "sess-1",
      turn(["failed", "failed", "failed", "inProgress"])
    );
    expect(statusOf(newestInProgress, 1).status).toBe("inProgress");
    expect(statusRows(newestInProgress)).toHaveLength(0);
  });

  it("最新状态缺值 / 未知 → null：不回溯旧 failed，也不声称完成", () => {
    for (const newest of [undefined, "", "done"] as const) {
      const projection = projectTurnActivity(
        "sess-1",
        turn(["failed", "failed", "failed", newest])
      );
      expect(statusOf(projection, 1).status).toBeNull();
      expect(statusRows(projection)).toHaveLength(0);
    }
  });
});

describe("projectTurnActivity：身份不可靠时的降级（SYNTHETIC）", () => {
  it("全部缺 turnId：不产生外层段，执行条目逐条标记 perToolFold", () => {
    const messages = [
      m(0, "user"),
      m(1, "thinking"),
      m(2, "tool-call", { toolName: "Bash" }),
      m(3, "assistant"),
    ];
    const projection = projectTurnActivity("sess-1", messages);

    expect(projection.hasSegments).toBe(false);
    expect(projection.rows.map((row) => row.type)).toEqual([
      "message",
      "message",
      "message",
      "message",
    ]);
    const messageRows = messageRowsOf(projection);
    expect(messageRows.map((row) => row.message.seq)).toEqual([0, 1, 2, 3]);
    expect(messageRows.map((row) => row.perToolFold)).toEqual([false, true, true, false]);
  });

  it("连续执行段混入空/异身份：整段降级，不跨身份猜归属", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(1, "thinking", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(2, "tool-call", { toolName: "Bash" }),
      m(3, "assistant", { turnId: "turn-1", turnStatus: "inProgress" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);

    expect(projection.hasSegments).toBe(false);
    expect(perToolRowsOf(projection).map((row) => row.message.seq)).toEqual([1, 2]);
  });

  it("可见窗口从回合中间开始（首条非 user）：不折叠，按逐条工具降级", () => {
    const messages = [
      m(0, "thinking", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(1, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "inProgress" }),
      m(2, "assistant", { turnId: "turn-1", turnStatus: "inProgress" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);

    expect(projection.hasSegments).toBe(false);
    expect(perToolRowsOf(projection).map((row) => row.message.seq)).toEqual([0, 1]);
  });

  it("窗口从回合中间开始且最新状态 failed：阻断行仍可见，执行条目逐条降级", () => {
    const messages = [
      m(0, "thinking", { turnId: "turn-1", turnStatus: "inProgress" }),
      m(1, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "failed" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);

    expect(projection.hasSegments).toBe(false);
    expect(projection.rows[0].type).toBe("status");
    const first = projection.rows[0];
    if (first.type !== "status") throw new Error("expected status row");
    expect(first.status).toBe("failed");
    expect(perToolRowsOf(projection).map((row) => row.message.seq)).toEqual([0, 1]);
  });

  it("回合首条 user 可见时，其他来源穿插不破坏归属；各段仍按回合编号", () => {
    const messages = [
      m(0, "user", { turnId: "turn-main", turnStatus: "inProgress" }),
      m(1, "tool-call", { toolName: "Task", turnId: "turn-main", turnStatus: "inProgress" }),
      m(2, "subagent", { turnId: "turn-sub", turnStatus: "completed" }),
      m(3, "tool-call", { toolName: "Read", turnId: "turn-main", turnStatus: "inProgress" }),
      m(4, "assistant", { turnId: "turn-main", turnStatus: "inProgress" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);

    const segments = segmentsOf(projection);
    expect(segments.map((row) => row.segmentIndex)).toEqual([1, 2]);
    expect(segments.map((row) => row.turnId)).toEqual(["turn-main", "turn-main"]);
    expect(segments.map((row) => row.status)).toEqual(["inProgress", "inProgress"]);
    // 子代理条目本身不是执行段，按原序可见。
    const subagentRow = projection.rows.find(
      (row) => row.type === "message" && row.message.seq === 2
    );
    expect(subagentRow?.type).toBe("message");
  });
});

describe("projectTurnActivity：计数与时长（SYNTHETIC）", () => {
  it("计数分别统计 thinking / tool-call / tool-result", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "completed" }),
      m(1, "thinking", { turnId: "turn-1", turnStatus: "completed" }),
      m(2, "thinking", { turnId: "turn-1", turnStatus: "completed" }),
      m(3, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "completed" }),
      m(4, "tool-result", { turnId: "turn-1", turnStatus: "completed" }),
      m(5, "tool-result", { turnId: "turn-1", turnStatus: "completed" }),
      m(6, "tool-result", { turnId: "turn-1", turnStatus: "completed" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);
    expect(statusOf(projection, 1).counts).toEqual({
      toolCalls: 1,
      toolResults: 3,
      thinking: 2,
    });
  });

  it("时长只接受显式可靠值；对象/Map 均可，缺失或非法即 null", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "completed" }),
      m(1, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "completed" }),
      m(2, "assistant", { turnId: "turn-1", turnStatus: "completed" }),
    ];

    expect(
      statusOf(projectTurnActivity("sess-1", messages, { durationByTurn: { "turn-1": 65000 } }), 1)
        .durationMs
    ).toBe(65000);
    expect(
      statusOf(
        projectTurnActivity("sess-1", messages, {
          durationByTurn: new Map([["turn-1", 1234]]),
        }),
        1
      ).durationMs
    ).toBe(1234);
    expect(
      statusOf(projectTurnActivity("sess-1", messages, { durationByTurn: { "turn-1": 0 } }), 1)
        .durationMs
    ).toBe(0);
    for (const bad of [-1, Number.NaN, Number.POSITIVE_INFINITY, null, undefined]) {
      expect(
        statusOf(projectTurnActivity("sess-1", messages, { durationByTurn: { "turn-1": bad } }), 1)
          .durationMs
      ).toBeNull();
    }
    expect(statusOf(projectTurnActivity("sess-1", messages), 1).durationMs).toBeNull();
  });

  it("时长来源支持任何带 get 的只读映射（非仅原生 Map）", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "completed" }),
      m(1, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "completed" }),
      m(2, "assistant", { turnId: "turn-1", turnStatus: "completed" }),
    ];
    const lookup = { get: (turnId: string) => (turnId === "turn-1" ? 4321 : undefined) };
    const projection = projectTurnActivity("sess-1", messages, { durationByTurn: lookup });
    expect(statusOf(projection, 1).durationMs).toBe(4321);
  });

  it("回合级时长只标记最后一个执行段（多段回合不重复展示）", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "completed" }),
      m(1, "tool-call", { toolName: "Bash", turnId: "turn-1", turnStatus: "completed" }),
      m(2, "user", { turnId: "turn-1", turnStatus: "completed" }),
      m(3, "tool-call", { toolName: "Read", turnId: "turn-1", turnStatus: "completed" }),
      m(4, "assistant", { turnId: "turn-1", turnStatus: "completed" }),
    ];
    const projection = projectTurnActivity("sess-1", messages, {
      durationByTurn: { "turn-1": 65000 },
    });
    const segments = segmentsOf(projection);
    expect(segments).toHaveLength(2);
    expect(segments[0].durationMs).toBe(65000);
    expect(segments[0].isLastSegmentOfTurn).toBe(false);
    expect(segments[1].durationMs).toBe(65000);
    expect(segments[1].isLastSegmentOfTurn).toBe(true);
  });
});

describe("C09/UI-4：逐工具折叠资格（唯一来源）", () => {
  it("只有明确过程类别可折叠；正文、计划与未知类别不折叠", () => {
    for (const kind of ["thinking", "tool-call", "tool-result", "commandExecution"]) {
      expect(isProcessFoldable({ kind })).toBe(true);
    }
    for (const kind of ["user", "assistant", "agentMessage", "plan", "plan-file", "text", ""]) {
      expect(isProcessFoldable({ kind })).toBe(false);
    }
  });

  it("活动段判定与逐工具折叠资格同源（commandExecution 入段，正文不入段）", () => {
    const messages = [
      m(0, "user", { turnId: "turn-1", turnStatus: "completed" }),
      m(1, "commandExecution", {
        turnId: "turn-1",
        turnStatus: "completed",
        commandExecution: {
          command: "ls",
          cwd: "/tmp",
          output: null,
          status: "completed",
          exitCode: 0,
          redacted: false,
          truncated: false,
        },
      } as Partial<TestMessage>),
      m(2, "assistant", { turnId: "turn-1", turnStatus: "completed" }),
    ];
    const projection = projectTurnActivity("sess-1", messages);
    const segments = segmentsOf(projection);
    expect(segments).toHaveLength(1);
    expect(segments[0].messages.map((message) => message.kind)).toEqual(["commandExecution"]);
  });
});

describe("C09/UI-4：通用消息稳定身份（分页不按 seq）", () => {
  const history = Array.from({ length: 6 }, (_, index) => ({
    role: index % 2 === 0 ? "user" : "assistant",
    kind: index % 2 === 0 ? "user" : "assistant",
    ts: index + 1,
    content: `消息 ${index + 1}`,
  }));

  it("真实尾窗截取 + 重排 seq 后，同一内容的稳定键不变", () => {
    const firstPage = history.slice(2).map((message, index) => ({ ...message, seq: index }));
    const secondPage = history.map((message, index) => ({ ...message, seq: index }));
    const firstKeys = stableMessageKeys(firstPage);
    const secondKeys = stableMessageKeys(secondPage);
    // 第一页第 i 条 = 第二页第 i+2 条：键一致。
    firstKeys.forEach((key, index) => {
      expect(secondKeys[index + 2]).toBe(key);
    });
    // 页首「消息 3」翻页后仍是同一个键（不随 seq 变成别的消息）。
    expect(secondKeys[0]).not.toBe(firstKeys[0]);
  });

  it("同内容重复出现时按从尾部数的序号区分，且分页后各自稳定", () => {
    const repeated = [
      { role: "user", kind: "tool-result", ts: 1, content: "ok" },
      { role: "user", kind: "tool-result", ts: 1, content: "ok" },
      { role: "user", kind: "tool-result", ts: 1, content: "ok" },
    ];
    const keys = stableMessageKeys(repeated);
    expect(new Set(keys).size).toBe(3);
    const prefixed = [
      { role: "user", kind: "tool-result", ts: 0, content: "earlier" },
      ...repeated,
    ];
    expect(stableMessageKeys(prefixed).slice(1)).toEqual(keys);
  });

  it("内容/时间戳/工具参数变化会得到新身份（不互借）", () => {
    const base = { role: "assistant", kind: "tool-call", ts: 1, content: "调用", toolName: "Bash" };
    const first = stableMessageKeys([{ ...base, toolArgs: '{"a":1}' }])[0];
    const second = stableMessageKeys([{ ...base, toolArgs: '{"a":2}' }])[0];
    const third = stableMessageKeys([{ ...base, toolArgs: '{"a":1}', ts: 2 }])[0];
    expect(first).not.toBe(second);
    expect(first).not.toBe(third);
  });
});
