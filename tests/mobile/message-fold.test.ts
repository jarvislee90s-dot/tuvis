// T16：纯投影契约（2026-11-26）
//
// 全部输入均为 **SYNTHETIC（合成）** 消息，仅验证 message-fold 的投影规则：
// 稳定键、显式边界、状态白名单、身份不可靠降级与可靠时长省略。产品接入按 T15
// 取证结论保持逐工具折叠。
import { describe, expect, it } from "vitest";
import {
  projectTurnActivity,
  turnActivityEntryKey,
  turnActivitySegmentKey,
  type TurnActivityMessage,
  type TurnActivityMessageRow,
  type TurnActivityProjection,
  type TurnActivitySegmentRow,
} from "@/mobile/message-fold";

interface TestMessage extends TurnActivityMessage {
  /** 仅用于断言原顺序；投影不消费正文。 */
  content: string;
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
