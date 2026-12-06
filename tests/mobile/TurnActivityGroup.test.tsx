// T16：外层工作段与内层工具详情（2026-11-26）
//
// 红灯先行（task-16-brief）：本文件在实现前锁定纯投影 + 共享组件契约。
// 全部消息夹具均为 **SYNTHETIC（合成）**：不是任何真实来源的投影，只用于验证
// 「稳定回合身份 + 显式分段 + 外层收起 / 内层逐项」的组件行为。产品接入按 T15
// 取证结论保持逐工具折叠（见 docs/engineering/evidence/remote-web-turn-grouping.md）。
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import TurnActivityGroup, { CommandExecutionCard } from "@/mobile/TurnActivityGroup";
import { turnActivitySegmentKey, type TurnActivityMessage } from "@/mobile/message-fold";
import TurnActivitySamples from "@/mobile/dev/TurnActivitySamples";
import { pinZhNavigator } from "./pinZhNavigator";

it("原生命令卡逐字复制已授权的命令和输出", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  try {
    render(
      <CommandExecutionCard
        messageId="exec"
        execution={{
          command: " cmd  \n",
          output: "out\n  ",
          cwd: null,
          status: "completed",
          exitCode: 0,
          redacted: true,
          truncated: false,
        }}
      />
    );
    expect(screen.getByTestId("codex-command-exec").className).toContain("--read-secondary");
    const buttons = screen.getAllByTestId("copy-button");
    fireEvent.click(buttons[0]);
    fireEvent.click(buttons[1]);
    await waitFor(() => expect(screen.getAllByTestId("copy-status")).toHaveLength(2));
    expect(writeText.mock.calls).toEqual([[" cmd  \n"], ["out\n  "]]);
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
});

/** SYNTHETIC：仅本测试使用的消息形状（content/collapsed 供渲染断言）。 */
interface FixtureMessage extends TurnActivityMessage {
  content: string;
  collapsed: boolean;
  id?: string;
  commandExecution?: unknown;
}

function msg(
  overrides: Partial<FixtureMessage> & Pick<FixtureMessage, "seq" | "kind">
): FixtureMessage {
  const base: FixtureMessage = {
    seq: overrides.seq,
    kind: overrides.kind,
    role: overrides.kind === "user" ? "user" : "assistant",
    ts: 1000,
    content: overrides.kind,
    // 沿用 wire 默认：thinking / tool-call 折叠，tool-result 展开。
    collapsed:
      overrides.kind === "thinking" ||
      overrides.kind === "tool-call" ||
      overrides.kind === "commandExecution",
  };
  return {
    ...base,
    ...overrides,
    content: overrides.content ?? base.content,
    collapsed: overrides.collapsed ?? base.collapsed,
  };
}

function groupElement(
  messages: readonly FixtureMessage[],
  durationByTurn?: Record<string, number>,
  batchToggleSignal?: number
) {
  return (
    <TurnActivityGroup
      sessionId="sess-1"
      source={{ kind: "synthetic", contentState: "ready", stale: false }}
      messages={messages}
      durationByTurn={durationByTurn}
      batchToggleSignal={batchToggleSignal}
      renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
    />
  );
}

function segmentToggles(): HTMLElement[] {
  return screen.queryAllByTestId(/^turn-activity-segment-toggle-/);
}

function segmentToggle(turnId: string, segmentIndex: number): HTMLElement {
  return screen.getByTestId(`turn-activity-segment-toggle-${turnId}-${segmentIndex}`);
}

function segmentContainer(turnId: string, segmentIndex: number): HTMLElement {
  return screen.getByTestId(`turn-activity-segment-${turnId}-${segmentIndex}`);
}

// ---------------------------------------------------------------------------
// 1. 主序列：用户 / 计划正文 / 执行活动 / 需审批 / 最终正文
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：主序列（SYNTHETIC）", () => {
  // SYNTHETIC FIXTURE：合成序列，非任何真实来源。
  const sequence: FixtureMessage[] = [
    msg({
      seq: 0,
      kind: "user",
      role: "user",
      content: "用户需求",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 1,
      kind: "plan",
      content: "计划正文",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 2,
      kind: "thinking",
      content: "隐含思考",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 3,
      kind: "tool-call",
      toolName: "Bash",
      content: "工具执行内容",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    // 合成审批占位：产品真实审批/问答卡在消息流之外渲染；这里用未知 kind 证明
    // 投影只折叠已知执行类，未知类别原样可见且切断执行段。
    msg({
      seq: 4,
      kind: "approval",
      content: "需审批卡片",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 5,
      kind: "assistant",
      content: "最终正文",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
  ];

  it("默认收起执行活动；审批与最终正文始终在外层之外；内层工具详情逐项可开", () => {
    render(groupElement(sequence));

    // 非执行内容一律直接可见（用户 / 计划 / 审批 / 最终正文）。
    expect(screen.getByText("用户需求")).toBeTruthy();
    expect(screen.getByText("计划正文")).toBeTruthy();
    expect(screen.getByText("需审批卡片")).toBeTruthy();
    expect(screen.getByText("最终正文")).toBeTruthy();

    // 执行活动默认收起：内层正文不可见。
    expect(screen.queryByText("隐含思考")).toBeNull();
    expect(screen.queryByText("工具执行内容")).toBeNull();

    const toggle = segmentToggle("turn-1", 1);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    // 计数必须说明统计对象（工具调用 / 思考），不能只给裸数字。
    expect(toggle.textContent).toContain("执行中");
    expect(toggle.textContent).toContain("工具调用 1");
    expect(toggle.textContent).toContain("思考 1");
    expect(screen.queryByText(/已工作/)).toBeNull();

    // 审批与最终正文不在这段外层折叠内部。
    const segment = segmentContainer("turn-1", 1);
    expect(within(segment).queryByText("需审批卡片")).toBeNull();
    expect(within(segment).queryByText("最终正文")).toBeNull();

    // 展开外层：内层条目出现，但每个工具详情仍各自收起。
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0")).toBeTruthy();
    expect(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-1")).toBeTruthy();
    expect(screen.queryByText("隐含思考")).toBeNull();
    expect(screen.queryByText("工具执行内容")).toBeNull();

    // 内层逐项打开：打开思考不影响工具调用。
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0"));
    expect(screen.getByText("隐含思考")).toBeTruthy();
    expect(screen.queryByText("工具执行内容")).toBeNull();

    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-1"));
    expect(screen.getByText("工具执行内容")).toBeTruthy();

    // 审批 / 最终正文不受内层开合影响。
    expect(screen.getByText("需审批卡片")).toBeTruthy();
    expect(screen.getByText("最终正文")).toBeTruthy();
  });

  it("wire collapsed=false 的内层条目在展开外层后默认展开", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "折叠默认用户",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        kind: "tool-result",
        content: "默认展开的工具结果",
        collapsed: false,
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 2,
        kind: "assistant",
        content: "折叠默认正文",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
    ];

    render(groupElement(messages));
    fireEvent.click(segmentToggle("turn-1", 1));

    const entry = screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0");
    expect(entry.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("默认展开的工具结果")).toBeTruthy();
  });

  it("完成后默认仍收起；手动展开不被完成状态重置；最终正文始终可读", () => {
    const view = render(groupElement(sequence));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");

    // 完成：所有同回合消息状态一致为 completed。
    const completed = sequence.map((m) => ({ ...m, turnStatus: "completed" }));
    view.rerender(groupElement(completed, { "turn-1": 65000 }));

    const toggle = segmentToggle("turn-1", 1);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.textContent).toContain("已工作");
    expect(screen.getByText("最终正文")).toBeTruthy();
    expect(screen.queryByText("隐含思考")).toBeNull();

    // 用户手动展开后，再次刷新到同一完成态必须保持展开（不因完成重置）。
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    view.rerender(groupElement(completed, { "turn-1": 65000 }));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0")).toBeTruthy();
  });
});

// ---------------------------------------------------------------------------
// 2. 刷新与翻页：稳定身份维持手开状态
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：刷新 / 翻页（SYNTHETIC）", () => {
  const initial: FixtureMessage[] = [
    msg({
      seq: 0,
      kind: "user",
      role: "user",
      content: "本轮用户",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 1,
      kind: "thinking",
      content: "本轮思考",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 2,
      kind: "tool-call",
      toolName: "Read",
      content: "本轮工具",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 3,
      kind: "assistant",
      content: "本轮最终正文",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
  ];

  it("刷新重连（seq 重排）与加载更早页都不重置手开的外层/内层", () => {
    const view = render(groupElement(initial));
    fireEvent.click(segmentToggle("turn-1", 1));
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0"));
    expect(screen.getByText("本轮思考")).toBeTruthy();

    const segmentKey = segmentContainer("turn-1", 1).getAttribute("data-segment-key");
    expect(segmentKey).toBe(turnActivitySegmentKey("sess-1", "turn-1", 1));

    // 刷新重连：对象重建、seq +100、ts 前移，回合/分段身份不变。
    const refreshed = initial.map((m) => ({ ...m, seq: m.seq + 100, ts: (m.ts ?? 0) + 5000 }));
    view.rerender(groupElement(refreshed));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("本轮思考")).toBeTruthy();

    // 翻页：更早的回合被前置，所有 seq 重新编号；目标回合开头仍是用户消息。
    const older: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "更早用户",
        turnId: "turn-0",
        turnStatus: "completed",
      }),
      msg({
        seq: 1,
        kind: "assistant",
        content: "更早回答",
        turnId: "turn-0",
        turnStatus: "completed",
      }),
    ];
    const paginated = [...older, ...refreshed.map((m, index) => ({ ...m, seq: index + 2 }))];
    view.rerender(groupElement(paginated));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("本轮思考")).toBeTruthy();
    expect(screen.getByText("更早用户")).toBeTruthy();
    expect(screen.getByText("更早回答")).toBeTruthy();
  });
});

// ---------------------------------------------------------------------------
// 3. 插话 / 子代理 / 身份不可靠
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：分段边界与降级（SYNTHETIC）", () => {
  it("同一回合的插话是真实边界：切出两个执行段且插话本身保持可见", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "起始需求",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        kind: "thinking",
        content: "插话前思考",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 2,
        kind: "tool-call",
        toolName: "Bash",
        content: "插话前工具",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 3,
        kind: "user",
        role: "user",
        content: "途中插话",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 4,
        kind: "tool-call",
        toolName: "Read",
        content: "插话后工具",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 5,
        kind: "assistant",
        content: "插话后正文",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
    ];

    render(groupElement(messages));

    expect(segmentToggles()).toHaveLength(2);
    expect(screen.getByText("途中插话")).toBeTruthy();
    expect(screen.getByText("插话后正文")).toBeTruthy();
    expect(segmentToggle("turn-1", 1).textContent).toContain("工具调用 1");
    expect(segmentToggle("turn-1", 1).textContent).toContain("思考 1");
    expect(segmentToggle("turn-1", 2).textContent).toContain("工具调用 1");

    // 插话不属于任何执行段。
    expect(within(segmentContainer("turn-1", 1)).queryByText("途中插话")).toBeNull();
    expect(within(segmentContainer("turn-1", 2)).queryByText("途中插话")).toBeNull();

    // 两段独立开合：第一段打开时第二段仍收起，第二段内层条目不存在。
    fireEvent.click(segmentToggle("turn-1", 1));
    expect(segmentToggle("turn-1", 2).getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("turn-activity-entry-toggle-turn-1-2-0")).toBeNull();
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-1"));
    expect(screen.getByText("插话前工具")).toBeTruthy();

    fireEvent.click(segmentToggle("turn-1", 2));
    expect(screen.getByTestId("turn-activity-entry-toggle-turn-1-2-0")).toBeTruthy();
  });

  it("子代理先结束不等于主回合完成：子代理可见，主回合仍显示执行中", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "主回合需求",
        turnId: "turn-main",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        kind: "tool-call",
        toolName: "Task",
        content: "主回合工具一",
        turnId: "turn-main",
        turnStatus: "inProgress",
      }),
      // SYNTHETIC：子代理先结束的独立状态条目（真实子代理属于独立会话/独立来源）。
      msg({
        seq: 2,
        kind: "subagent",
        content: "子代理先结束",
        turnId: "turn-sub",
        turnStatus: "completed",
      }),
      msg({
        seq: 3,
        kind: "tool-call",
        toolName: "Read",
        content: "主回合工具二",
        turnId: "turn-main",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 4,
        kind: "assistant",
        content: "主回合最终正文",
        turnId: "turn-main",
        turnStatus: "inProgress",
      }),
    ];

    render(groupElement(messages));

    expect(screen.getByText("子代理先结束")).toBeTruthy();
    expect(screen.queryByText(/已工作/)).toBeNull();
    expect(segmentToggles()).toHaveLength(2);
    for (const toggle of segmentToggles()) {
      expect(toggle.textContent).toContain("执行中");
    }
    // 子代理状态不进入任何主回合执行段。
    expect(within(segmentContainer("turn-main", 1)).queryByText("子代理先结束")).toBeNull();
    expect(within(segmentContainer("turn-main", 2)).queryByText("子代理先结束")).toBeNull();
  });

  it("缺少回合身份时保持原顺序和逐条工具折叠（无外层摘要）", () => {
    const messages: FixtureMessage[] = [
      msg({ seq: 0, kind: "user", role: "user", content: "无身份用户" }),
      msg({ seq: 1, kind: "thinking", content: "无身份思考" }),
      msg({ seq: 2, kind: "tool-call", toolName: "Bash", content: "无身份工具" }),
      msg({ seq: 3, kind: "assistant", content: "无身份正文" }),
    ];

    render(groupElement(messages));

    expect(segmentToggles()).toHaveLength(0);
    expect(screen.queryByTestId("turn-activity-batch")).toBeNull();

    // 原顺序保持（data-seq 是投影行序的可观测证据）。
    const rows = screen.getAllByTestId(/^turn-activity-message-\d+$/);
    expect(rows.map((row) => row.getAttribute("data-seq"))).toEqual(["0", "1", "2", "3"]);

    // 逐条工具折叠：默认按 wire collapsed 收起，逐项打开互不影响。
    expect(screen.getByTestId("turn-activity-message-toggle-1").getAttribute("aria-expanded")).toBe(
      "false"
    );
    expect(screen.getByTestId("turn-activity-message-toggle-2").getAttribute("aria-expanded")).toBe(
      "false"
    );
    fireEvent.click(screen.getByTestId("turn-activity-message-toggle-1"));
    expect(screen.getByText("无身份思考")).toBeTruthy();
    expect(screen.queryByText("无身份工具")).toBeNull();
    fireEvent.click(screen.getByTestId("turn-activity-message-toggle-2"));
    expect(screen.getByText("无身份工具")).toBeTruthy();
    expect(screen.getByText("无身份正文")).toBeTruthy();
  });

  it("连续执行条目中混入空回合身份时整段降级，不猜归属", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "混合身份用户",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        kind: "thinking",
        content: "有身份思考",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({ seq: 2, kind: "tool-call", toolName: "Bash", content: "无身份工具" }),
      msg({ seq: 3, kind: "assistant", content: "混合身份正文" }),
    ];

    render(groupElement(messages));

    expect(segmentToggles()).toHaveLength(0);
    expect(screen.getByTestId("turn-activity-message-toggle-1")).toBeTruthy();
    expect(screen.getByTestId("turn-activity-message-toggle-2")).toBeTruthy();
  });

  it("窗口从回合中间开始且最新状态 failed：阻断行可见，执行条目逐条降级", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "thinking",
        content: "中途思考",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        kind: "tool-call",
        toolName: "Bash",
        content: "中途工具",
        turnId: "turn-1",
        turnStatus: "failed",
      }),
    ];

    render(groupElement(messages));

    expect(screen.getByTestId("turn-activity-status-turn-1").textContent).toContain("回合失败");
    expect(segmentToggles()).toHaveLength(0);
    expect(screen.getByTestId("turn-activity-message-toggle-0")).toBeTruthy();
    expect(screen.getByTestId("turn-activity-message-toggle-1")).toBeTruthy();
  });
});

// ---------------------------------------------------------------------------
// 4. 时长 / 批量开关 / 失败可见
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：摘要与批量操作（SYNTHETIC）", () => {
  const completedTurn: FixtureMessage[] = [
    msg({
      seq: 0,
      kind: "user",
      role: "user",
      content: "时长用户",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
    msg({
      seq: 1,
      kind: "thinking",
      content: "时长思考",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
    msg({
      seq: 2,
      kind: "tool-call",
      toolName: "Bash",
      content: "时长工具",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
    msg({
      seq: 3,
      kind: "assistant",
      content: "时长正文",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
  ];

  it("缺失时长省略；可靠时长只在完成后展示且不随时间戳变化", () => {
    const view = render(groupElement(completedTurn));
    expect(screen.queryByTestId("turn-activity-duration-turn-1-1")).toBeNull();
    expect(segmentToggle("turn-1", 1).textContent).not.toMatch(/\d+\s*(秒|分)/);

    view.rerender(groupElement(completedTurn, { "turn-1": 65000 }));
    const duration = screen.getByTestId("turn-activity-duration-turn-1-1");
    expect(duration.textContent).toBe("1 分 5 秒");

    // 刷新后时间戳大幅前移，但已结束时长仍来自可靠字段，保持不变。
    const refreshed = completedTurn.map((m) => ({ ...m, ts: 9_999_999 }));
    view.rerender(groupElement(refreshed, { "turn-1": 65000 }));
    expect(screen.getByTestId("turn-activity-duration-turn-1-1").textContent).toBe("1 分 5 秒");
  });

  it("运行中即使给了时长也不展示固定耗时", () => {
    const running = completedTurn.map((m) => ({ ...m, turnStatus: "inProgress" }));
    render(groupElement(running, { "turn-1": 65000 }));
    expect(screen.queryByTestId("turn-activity-duration-turn-1-1")).toBeNull();
  });

  it("未知状态值不当作完成：摘要保持中性，也不产生阻断结论", () => {
    const unknownResult = completedTurn.map((m) => ({ ...m, turnStatus: "done" }));
    render(groupElement(unknownResult));

    const toggle = segmentToggle("turn-1", 1);
    expect(toggle.textContent).toContain("执行活动");
    expect(toggle.textContent).not.toContain("已工作");
    expect(screen.queryByTestId("turn-activity-status-turn-1")).toBeNull();
    expect(screen.getByText("时长正文")).toBeTruthy();
  });

  it("批量开关只作用于外层执行段，混合态全部收起且内层工具详情状态保持", async () => {
    const twoTurns: FixtureMessage[] = [
      ...completedTurn.map((m) => ({ ...m, seq: m.seq })),
      msg({
        seq: 10,
        kind: "user",
        role: "user",
        content: "第二回合用户",
        turnId: "turn-2",
        turnStatus: "completed",
      }),
      msg({
        seq: 11,
        kind: "tool-call",
        toolName: "Read",
        content: "第二回合工具",
        turnId: "turn-2",
        turnStatus: "completed",
      }),
      msg({
        seq: 12,
        kind: "assistant",
        content: "第二回合正文",
        turnId: "turn-2",
        turnStatus: "completed",
      }),
    ];

    const view = render(groupElement(twoTurns));
    const batch = screen.getByTestId("turn-activity-batch");
    expect(batch.textContent).toBe("展开全部执行段");
    expect(batch.querySelector("svg")?.classList.contains("lucide-unfold-vertical")).toBe(true);

    // 手动打开第一段 + 一个内层条目。
    fireEvent.click(segmentToggle("turn-1", 1));
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0"));
    expect(screen.getByText("时长思考")).toBeTruthy();

    // W4：一段展开、一段收起是混合态，下一动作必须是全部收起。
    expect(batch.textContent).toBe("收起全部执行段");
    expect(batch.querySelector("svg")?.classList.contains("lucide-fold-vertical")).toBe(true);
    fireEvent.click(batch);
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    expect(segmentToggle("turn-2", 1).getAttribute("aria-expanded")).toBe("false");
    expect(batch.textContent).toBe("展开全部执行段");

    // 全收起后批量展开：两段都开，内层手动覆盖不被批量动作重置。
    fireEvent.click(batch);
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    expect(segmentToggle("turn-2", 1).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("时长思考")).toBeTruthy();
    expect(batch.textContent).toBe("收起全部执行段");

    // 再次批量收起后，单独 reopen 第一段仍保留之前的内层展开态。
    fireEvent.click(batch);
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    expect(segmentToggle("turn-2", 1).getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(segmentToggle("turn-1", 1));
    expect(screen.getByText("时长思考")).toBeTruthy();
    expect(segmentToggle("turn-1", 1).className).toContain("fold-row-minimal");

    // 生产顶栏信号与本地按钮同口径：当前又是混合态，信号必须全部收起。
    view.rerender(groupElement(twoTurns, undefined, 1));
    await waitFor(() => {
      expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
      expect(segmentToggle("turn-2", 1).getAttribute("aria-expanded")).toBe("false");
    });
  });

  it("失败状态在折叠之外可见，不被收起的执行段藏住", () => {
    const failed = completedTurn.map((m) => ({ ...m, turnStatus: "failed" }));
    render(groupElement(failed));

    const status = screen.getByTestId("turn-activity-status-turn-1");
    expect(status.textContent).toContain("回合失败");
    expect(status.getAttribute("data-status")).toBe("failed");
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText(/已工作/)).toBeNull();
    expect(screen.getByText("时长正文")).toBeTruthy();
  });

  it("旧缓存 inProgress 不压过最新 failed：阻断行仍可见", () => {
    const mixed = completedTurn.map((m, index) => ({
      ...m,
      turnStatus: index === completedTurn.length - 1 ? "failed" : "inProgress",
    }));
    render(groupElement(mixed));

    expect(screen.getByTestId("turn-activity-status-turn-1").textContent).toContain("回合失败");
    expect(segmentToggle("turn-1", 1).textContent).not.toContain("已工作");
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
  });

  it("最新 inProgress 取代旧 failed：不报阻断，也不声称完成", () => {
    const mixed = completedTurn.map((m, index) => ({
      ...m,
      turnStatus: index === completedTurn.length - 1 ? "inProgress" : "failed",
    }));
    render(groupElement(mixed));

    expect(screen.queryByTestId("turn-activity-status-turn-1")).toBeNull();
    const toggle = segmentToggle("turn-1", 1);
    expect(toggle.textContent).toContain("执行中");
    expect(toggle.textContent).not.toContain("已工作");
  });

  it("多段完成回合的时长只在最后一个执行段展示一次", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "多段用户",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 1,
        kind: "tool-call",
        toolName: "Bash",
        content: "多段工具一",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 2,
        kind: "user",
        role: "user",
        content: "多段插话",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 3,
        kind: "tool-call",
        toolName: "Read",
        content: "多段工具二",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 4,
        kind: "assistant",
        content: "多段正文",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
    ];

    render(groupElement(messages, { "turn-1": 65000 }));

    expect(segmentToggles()).toHaveLength(2);
    expect(screen.queryByTestId("turn-activity-duration-turn-1-1")).toBeNull();
    expect(screen.getByTestId("turn-activity-duration-turn-1-2").textContent).toBe("1 分 5 秒");
  });
});

// ---------------------------------------------------------------------------
// UI-A：Codex 生产资格与操作卡（DERIVED，不冒充真机）
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：UI-A Codex 生产接线面", () => {
  const source = {
    kind: "codexDesktop",
    contentState: "ready",
    stale: false,
    freshMessageIds: new Set(["u1", "exec1", "exec2", "exec3", "steer1", "a1"]),
    freshTurnIds: new Set(["t"]),
  } as const;

  it("显式来源合格才折叠；未传来源时即便字段形似也保持逐工具", () => {
    const messages = [
      msg({ seq: 0, kind: "user", content: "无资格用户", turnId: "t", turnStatus: "completed" }),
      msg({
        seq: 1,
        kind: "tool-call",
        content: "无资格工具",
        turnId: "t",
        turnStatus: "completed",
      }),
      msg({
        seq: 2,
        kind: "assistant",
        content: "无资格正文",
        turnId: "t",
        turnStatus: "completed",
      }),
    ];
    render(
      <TurnActivityGroup
        sessionId="sess-1"
        messages={messages}
        renderBody={(message) => <span>{message.content}</span>}
      />
    );
    expect(segmentToggles()).toHaveLength(0);
    expect(screen.getByTestId("turn-activity-message-toggle-1")).toBeTruthy();
  });

  it("commandExecution 内外两层可开；steering、pending 和最终正文始终在外层之外", () => {
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        id: "u1",
        kind: "userMessage",
        role: "user",
        content: "开始",
        turnId: "t",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        id: "exec1",
        kind: "commandExecution",
        content: "$ pnpm test\n输出",
        turnId: "t",
        turnStatus: "inProgress",
        commandExecution: {
          command: "pnpm test",
          cwd: "/workspace",
          output: "输出",
          status: "inProgress",
          exitCode: null,
          redacted: false,
          truncated: false,
        },
      }),
      msg({
        seq: 2,
        id: "steer1",
        kind: "steeringUserMessage",
        role: "user",
        content: "补充约束",
        turnId: "t",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 3,
        id: "a1",
        kind: "agentMessage",
        content: "最终交付",
        turnId: "t",
        turnStatus: "inProgress",
      }),
    ];
    render(
      <TurnActivityGroup
        sessionId="sess-1"
        source={source}
        messages={messages}
        pending={[{ requestKey: "n:7", turnId: "t", itemId: "exec1" }]}
        renderBody={(message) => <span>{message.content}</span>}
        renderPending={(pending) => <button type="button">审批 {pending.requestKey}</button>}
      />
    );

    expect(screen.getByText("补充约束")).toBeTruthy();
    expect(screen.getByRole("button", { name: "审批 n:7" })).toBeTruthy();
    expect(screen.getByText("最终交付")).toBeTruthy();
    expect(screen.queryByText(/\$ pnpm test/)).toBeNull();
    fireEvent.click(segmentToggle("t", 1));
    // UI-4/C14：原生折叠条目显示服务端结构化 command 的一行摘要（不是裸「工具调用」）。
    expect(screen.getByTestId("turn-activity-entry-toggle-t-1-0").textContent).toContain(
      "执行 pnpm test"
    );
    expect(screen.queryByText(/\$ pnpm test/)).toBeNull();
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-t-1-0"));
    expect(screen.getByText(/\$ pnpm test/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "审批 n:7" })).toBeTruthy();
  });

  it("pending 改变分段边界时，稳定 item 键保留原执行项的外层/内层开合", () => {
    const execution = (seq: number, id: string, content: string): FixtureMessage =>
      msg({
        seq,
        id,
        kind: "commandExecution",
        content,
        turnId: "t",
        turnStatus: "inProgress",
        commandExecution: {
          command: content,
          cwd: "/workspace",
          output: null,
          status: "inProgress",
          exitCode: null,
          redacted: false,
          truncated: false,
        },
      });
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        id: "u1",
        kind: "userMessage",
        role: "user",
        content: "开始",
        turnId: "t",
        turnStatus: "inProgress",
      }),
      execution(1, "exec1", "one"),
      execution(2, "exec2", "two"),
      msg({
        seq: 3,
        id: "steer1",
        kind: "steeringUserMessage",
        role: "user",
        content: "插话",
        turnId: "t",
        turnStatus: "inProgress",
      }),
      execution(4, "exec3", "three"),
      msg({
        seq: 5,
        id: "a1",
        kind: "agentMessage",
        content: "正文",
        turnId: "t",
        turnStatus: "inProgress",
      }),
    ];
    const element = (pending: { requestKey: string; turnId: string; itemId: string }[] = []) => (
      <TurnActivityGroup
        sessionId="sess-1"
        source={source}
        messages={messages}
        pending={pending}
        renderBody={(message) => <span>{message.content}</span>}
        renderPending={(card) => <span>审批 {card.requestKey}</span>}
      />
    );
    const view = render(element());
    fireEvent.click(segmentToggle("t", 1));
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-t-1-1"));
    expect(screen.getByText("two")).toBeTruthy();
    fireEvent.click(segmentToggle("t", 2));
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-t-2-0"));
    expect(screen.getByText("three")).toBeTruthy();
    const exec3Key = segmentContainer("t", 2).getAttribute("data-segment-key");

    view.rerender(element([{ requestKey: "n:7", turnId: "t", itemId: "exec1" }]));
    expect(screen.getByText("审批 n:7")).toBeTruthy();
    expect(segmentContainer("t", 3).getAttribute("data-segment-key")).toBe(exec3Key);
    expect(segmentToggle("t", 3).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("three")).toBeTruthy();
    fireEvent.click(segmentToggle("t", 2));
    expect(screen.getByText("two")).toBeTruthy();

    view.rerender(element());
    expect(segmentToggle("t", 1).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("two")).toBeTruthy();
    expect(segmentToggle("t", 2).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("three")).toBeTruthy();
  });
});

// ---------------------------------------------------------------------------
// 5. 英文复数（M5 补齐）
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：英文计数复数（SYNTHETIC）", () => {
  it("英文摘要使用单复数形式", async () => {
    await i18n.changeLanguage("en");
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        kind: "user",
        role: "user",
        content: "plural user",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 1,
        kind: "tool-call",
        toolName: "Bash",
        content: "plural tool one",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 2,
        kind: "tool-call",
        toolName: "Read",
        content: "plural tool two",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 3,
        kind: "thinking",
        content: "plural thinking",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 4,
        kind: "assistant",
        content: "plural final",
        turnId: "turn-1",
        turnStatus: "inProgress",
      }),
    ];

    render(groupElement(messages));
    const text = segmentToggle("turn-1", 1).textContent ?? "";
    expect(text).toContain("2 tool calls");
    expect(text).toContain("1 thinking block");
  });
});

// ---------------------------------------------------------------------------
// 6. 开发样板：明确标注合成数据
// ---------------------------------------------------------------------------

describe("TurnActivitySamples：开发样板", () => {
  it("明确标注合成样例；未传来源资格时同样默认逐工具降级", () => {
    render(<TurnActivitySamples />);
    expect(screen.getByText("合成样例，非真实来源")).toBeTruthy();
    expect(screen.queryAllByTestId(/^turn-activity-segment-toggle-/)).toHaveLength(0);
  });
});

// ---------------------------------------------------------------------------
// 7. C09 定位揭示：reveal 目标在折叠段内时先打开所属段与条目
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：reveal 定位揭示（C09，SYNTHETIC）", () => {
  // SYNTHETIC FIXTURE：一个回合，执行段含两个条目（thinking / tool-call）。
  const revealMessages: FixtureMessage[] = [
    msg({
      seq: 0,
      kind: "user",
      role: "user",
      content: "需求",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 1,
      kind: "thinking",
      id: "m-think",
      content: "思考内容",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 2,
      kind: "tool-call",
      id: "m-tool",
      toolName: "Bash",
      content: "工具内容",
      turnId: "turn-1",
      turnStatus: "inProgress",
    }),
    msg({ seq: 3, kind: "assistant", content: "最终", turnId: "turn-1", turnStatus: "inProgress" }),
  ];

  function withReveal(reveal: { seq?: number; messageId?: string } | null) {
    return (
      <TurnActivityGroup
        sessionId="sess-1"
        source={{ kind: "synthetic", contentState: "ready", stale: false }}
        messages={revealMessages}
        reveal={reveal}
        renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
      />
    );
  }

  const byMessageId = (id: string) =>
    document.querySelector<HTMLElement>(`[data-message-id="${id}"]`);

  it("初始：执行段收起，目标消息不在 DOM", () => {
    render(withReveal(null));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    expect(byMessageId("m-tool")).toBeNull();
    expect(screen.queryByTestId("body-2")).toBeNull();
  });

  it("reveal={seq} 打开所属段与目标条目，目标容器带正确 data-message-id", () => {
    const view = render(withReveal(null));
    view.rerender(withReveal({ seq: 2 }));

    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    const container = byMessageId("m-tool");
    expect(container).not.toBeNull();
    expect(container!.getAttribute("data-seq")).toBe("2");
    // 目标条目（索引 1）被打开；非目标条目只露出收起的头
    expect(
      screen.getByTestId("turn-activity-entry-toggle-turn-1-1-1").getAttribute("aria-expanded")
    ).toBe("true");
    expect(screen.getByTestId("body-2")).toBeTruthy();
    expect(
      screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0").getAttribute("aria-expanded")
    ).toBe("false");
    expect(screen.queryByTestId("body-1")).toBeNull();
  });

  it("reveal={messageId} 同样揭示所属段与条目", () => {
    const view = render(withReveal(null));
    view.rerender(withReveal({ messageId: "m-think" }));

    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    expect(byMessageId("m-think")).not.toBeNull();
    expect(
      screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0").getAttribute("aria-expanded")
    ).toBe("true");
    expect(screen.getByTestId("body-1")).toBeTruthy();
  });

  it("揭示只增不减：已手动展开的内层条目保持展开", () => {
    const view = render(withReveal(null));
    fireEvent.click(segmentToggle("turn-1", 1));
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0"));
    expect(screen.getByTestId("body-1")).toBeTruthy();

    view.rerender(withReveal({ seq: 2 }));
    expect(screen.getByTestId("body-1")).toBeTruthy();
    expect(screen.getByTestId("body-2")).toBeTruthy();
  });

  it("reveal 目标不存在（未知 seq / id）不展开任何段", () => {
    const view = render(withReveal(null));
    view.rerender(withReveal({ seq: 999 }));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    view.rerender(withReveal({ messageId: "nope" }));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
  });

  it("reveal 清为 null 不重新展开、也不关闭；用户手动收起后保持收起", () => {
    const view = render(withReveal({ seq: 2 }));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");

    // reveal 结束（null）：段保持展开，不被关闭
    view.rerender(withReveal(null));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");

    // 用户手动收起 → reveal=null 的后续刷新不得重新展开
    fireEvent.click(segmentToggle("turn-1", 1));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    view.rerender(withReveal(null));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("false");
    expect(byMessageId("m-tool")).toBeNull();
  });

  // C09：逐工具折叠（未成段、perToolFold 的折叠执行消息）同样要能揭示正文——
  // 外层段揭示只覆盖成段消息；这里用**不传 source** 的降级投影（必走逐工具）
  it("逐工具折叠目标（perToolFold）：reveal 打开该行内层条目，正文出现", () => {
    const perToolMessages: FixtureMessage[] = [
      msg({ seq: 0, kind: "user", role: "user", content: "需求", turnId: "turn-1" }),
      // 显式 collapsed=true 的 thinking：逐工具行默认收起，正文不在 DOM
      msg({
        seq: 1,
        kind: "thinking",
        id: "pt-think",
        content: "逐工具正文",
        collapsed: true,
        turnId: "turn-1",
      }),
    ];
    const view = render(
      <TurnActivityGroup
        sessionId="sess-1"
        messages={perToolMessages}
        renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
      />
    );
    expect(screen.queryByTestId("body-1")).toBeNull();
    expect(screen.queryByTestId("turn-activity-segment-toggle-turn-1-1")).toBeNull();

    view.rerender(
      <TurnActivityGroup
        sessionId="sess-1"
        messages={perToolMessages}
        reveal={{ seq: 1 }}
        renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
      />
    );
    expect(
      screen.getByTestId("turn-activity-message-toggle-pt-think").getAttribute("aria-expanded")
    ).toBe("true");
    expect(screen.getByTestId("body-1")).toBeTruthy();
    expect(document.querySelector('[data-message-id="pt-think"]')).not.toBeNull();
  });

  it("逐工具折叠目标按 messageId 同样揭示", () => {
    const perToolMessages: FixtureMessage[] = [
      msg({ seq: 0, kind: "user", role: "user", content: "需求", turnId: "turn-1" }),
      msg({
        seq: 1,
        kind: "tool-call",
        id: "pt-tool",
        toolName: "Bash",
        content: "工具正文",
        collapsed: true,
        turnId: "turn-1",
      }),
    ];
    const view = render(
      <TurnActivityGroup
        sessionId="sess-1"
        messages={perToolMessages}
        renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
      />
    );
    expect(screen.queryByTestId("body-1")).toBeNull();
    view.rerender(
      <TurnActivityGroup
        sessionId="sess-1"
        messages={perToolMessages}
        reveal={{ messageId: "pt-tool" }}
        renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
      />
    );
    expect(
      screen.getByTestId("turn-activity-message-toggle-pt-tool").getAttribute("aria-expanded")
    ).toBe("true");
    expect(screen.getByTestId("body-1")).toBeTruthy();
  });
});

// ---------------------------------------------------------------------------
// UI-4/C09：实际答复不被误折叠（两个完整回合 + 无法归属的助手正文）
// ---------------------------------------------------------------------------

describe("TurnActivityGroup：回合终稿与无法归属正文保持可读（UI-4）", () => {
  /** 两个完整回合：第二回合的 turnStatus 故意滞后（仍 inProgress），但助手终稿
   *  已到达——正文可见性不得依赖回合状态或「最后一条 assistant」。 */
  const twoTurns = (): FixtureMessage[] => [
    msg({
      seq: 0,
      kind: "user",
      role: "user",
      content: "第一问",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
    msg({
      seq: 1,
      kind: "tool-call",
      toolName: "Bash",
      content: "第一回合工具",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
    msg({
      seq: 2,
      kind: "assistant",
      content: "第一回合最终答复",
      turnId: "turn-1",
      turnStatus: "completed",
    }),
    msg({
      seq: 3,
      kind: "user",
      role: "user",
      content: "第二问",
      turnId: "turn-2",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 4,
      kind: "tool-call",
      toolName: "Read",
      content: "第二回合工具",
      turnId: "turn-2",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 5,
      kind: "assistant",
      content: "第二回合最终答复",
      turnId: "turn-2",
      turnStatus: "inProgress",
    }),
    msg({
      seq: 6,
      kind: "assistant",
      content: "无法归属的助手正文",
      turnId: null,
      turnStatus: null,
    }),
  ];

  it("批量收起执行段后，两个终稿与无法归属正文仍直显；工具仍可单独展开", () => {
    render(groupElement(twoTurns()));
    expect(screen.getByText("第一回合最终答复")).toBeTruthy();
    expect(screen.getByText("第二回合最终答复")).toBeTruthy();
    expect(screen.getByText("无法归属的助手正文")).toBeTruthy();
    // 执行段默认收起：工具正文不可见。
    expect(screen.queryByText("第一回合工具")).toBeNull();
    expect(screen.queryByText("第二回合工具")).toBeNull();
    // 批量展开执行段（正文可见性不受影响），工具仍可单独展开。
    fireEvent.click(screen.getByTestId("turn-activity-batch"));
    expect(segmentToggle("turn-1", 1).getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(screen.getByTestId("turn-activity-entry-toggle-turn-1-1-0"));
    expect(screen.getByText("第一回合工具")).toBeTruthy();
    expect(screen.getByText("第一回合最终答复")).toBeTruthy();
    // 再批量收起：工具正文收回，正文继续直显。
    fireEvent.click(screen.getByTestId("turn-activity-batch"));
    expect(screen.queryByText("第一回合工具")).toBeNull();
    expect(screen.getByText("第一回合最终答复")).toBeTruthy();
  });

  it("Codex 生产资格下出现无法归属正文：外层保守降级，三条正文全部可见", () => {
    const source = {
      kind: "codexDesktop",
      contentState: "ready",
      stale: false,
      freshMessageIds: new Set(["u1", "e1", "a1", "u2", "e2", "a2", "orphan"]),
      freshTurnIds: new Set(["turn-1", "turn-2"]),
    } as const;
    const messages: FixtureMessage[] = [
      msg({
        seq: 0,
        id: "u1",
        kind: "user",
        role: "user",
        content: "第一问",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 1,
        id: "e1",
        kind: "tool-call",
        toolName: "Bash",
        content: "第一回合工具",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 2,
        id: "a1",
        kind: "assistant",
        content: "第一回合最终答复",
        turnId: "turn-1",
        turnStatus: "completed",
      }),
      msg({
        seq: 3,
        id: "u2",
        kind: "user",
        role: "user",
        content: "第二问",
        turnId: "turn-2",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 4,
        id: "e2",
        kind: "tool-call",
        toolName: "Read",
        content: "第二回合工具",
        turnId: "turn-2",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 5,
        id: "a2",
        kind: "assistant",
        content: "第二回合最终答复",
        turnId: "turn-2",
        turnStatus: "inProgress",
      }),
      msg({
        seq: 6,
        id: "orphan",
        kind: "assistant",
        content: "无法归属的助手正文",
        turnId: null,
        turnStatus: null,
      }),
    ];
    render(
      <TurnActivityGroup
        sessionId="sess-1"
        source={source}
        messages={messages}
        renderBody={(m) => <span data-testid={`body-${m.seq}`}>{m.content}</span>}
      />
    );
    // 归属不可信 → 不生成外层段（保守降级）；正文全部直显。
    expect(segmentToggles()).toHaveLength(0);
    expect(screen.getByText("第一回合最终答复")).toBeTruthy();
    expect(screen.getByText("第二回合最终答复")).toBeTruthy();
    expect(screen.getByText("无法归属的助手正文")).toBeTruthy();
    // 执行项逐工具折叠，仍可单独展开。
    expect(screen.queryByText("第一回合工具")).toBeNull();
    fireEvent.click(screen.getByTestId("turn-activity-message-toggle-e1"));
    expect(screen.getByText("第一回合工具")).toBeTruthy();
  });
});
