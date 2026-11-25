// T11：共享发送／终止主位与队列逐项动作（2026-11-25）
//
// 契约（task-11-brief 逐字）：
// - `derivePrimaryAction({ running, hasDraft, canSend, canStop })` 返回
//   `{ kind: 'send' | 'stop'; enabled: boolean; reason?: string }`，真值表：
//   空闲＋空 → 发送禁用；空闲＋草稿 → 发送（canSend 未定义时按既有草稿可发送语义）；
//   运行＋空 → 终止（canStop 为真才可用，否则禁用并带原因）；
//   运行＋草稿 → 发送（入队），绝不把终止当主位。
// - `ComposerPrimaryAction` 每状态只渲染一个主按钮，图标、标签、可访问名称和回调
//   同步切换；紧凑终止入口只能在它不是主位时出现（本组件的按钮就是唯一主位）。
// - `QueuedMessageActions` 只给尚未派发的条目动作；插队优先宿主验证的原生 steer，
//   不可用时明确说明会打断当前回合并只发所选项且需确认；撤回只移除该条；取回编辑
//   在已有草稿时必须确认替换；浏览器不自动派发下一条。
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import ComposerPrimaryAction, {
  derivePrimaryAction,
  primaryDisabledReasonText,
  type PrimaryActionResult,
} from "@/mobile/ComposerPrimaryAction";
import QueuedMessageActions, { type QueuedMessageItem } from "@/mobile/QueuedMessageActions";
import ComposerSamples from "@/mobile/dev/ComposerSamples";
import i18n from "@/i18n";
import { pinZhNavigator } from "./pinZhNavigator";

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
  vi.useRealTimers();
});

// ---------------------------------------------------------------------------
// 真值表
// ---------------------------------------------------------------------------

describe("derivePrimaryAction：D23 四态真值表", () => {
  it("空闲＋空：发送禁用（无草稿）", () => {
    const action = derivePrimaryAction({
      running: false,
      hasDraft: false,
      canSend: true,
      canStop: false,
    });
    expect(action).toEqual({ kind: "send", enabled: false, reason: "no_draft" });
  });

  it("空闲＋草稿：发送；canSend=true 时可用", () => {
    expect(
      derivePrimaryAction({ running: false, hasDraft: true, canSend: true, canStop: false })
    ).toEqual({ kind: "send", enabled: true });
  });

  it("空闲＋草稿：canSend=false 时禁用并带发送不可用原因", () => {
    expect(
      derivePrimaryAction({ running: false, hasDraft: true, canSend: false, canStop: false })
    ).toEqual({ kind: "send", enabled: false, reason: "send_unavailable" });
  });

  it("空闲＋草稿：canSend 未定义时按既有草稿可发送语义放行", () => {
    expect(derivePrimaryAction({ running: false, hasDraft: true, canStop: false })).toEqual({
      kind: "send",
      enabled: true,
    });
  });

  it("运行＋空：终止；canStop=true 时可用", () => {
    expect(
      derivePrimaryAction({ running: true, hasDraft: false, canSend: true, canStop: true })
    ).toEqual({ kind: "stop", enabled: true });
  });

  it("运行＋空：canStop 缺失/false 时仍是终止主位，但禁用并带原因", () => {
    expect(
      derivePrimaryAction({ running: true, hasDraft: false, canSend: true, canStop: false })
    ).toEqual({ kind: "stop", enabled: false, reason: "stop_unavailable" });
    expect(derivePrimaryAction({ running: true, hasDraft: false, canSend: true })).toEqual({
      kind: "stop",
      enabled: false,
      reason: "stop_unavailable",
    });
  });

  it("运行＋草稿：发送（入队）；canSend=true 时可用，绝不把终止当主位", () => {
    const action = derivePrimaryAction({
      running: true,
      hasDraft: true,
      canSend: true,
      canStop: true,
    });
    expect(action).toEqual({ kind: "send", enabled: true });
    expect(action.kind).not.toBe("stop");
  });

  it("运行＋草稿：canSend=false 时发送禁用（仍不是终止）", () => {
    expect(
      derivePrimaryAction({ running: true, hasDraft: true, canSend: false, canStop: true })
    ).toEqual({ kind: "send", enabled: false, reason: "send_unavailable" });
  });
});

// ---------------------------------------------------------------------------
// 主位组件
// ---------------------------------------------------------------------------

function primaryAction(overrides: Partial<PrimaryActionResult> = {}): PrimaryActionResult {
  return { kind: "send", enabled: true, ...overrides };
}

function renderPrimary(
  action: PrimaryActionResult,
  props: Partial<React.ComponentProps<typeof ComposerPrimaryAction>> = {}
) {
  const onSend = vi.fn();
  const onStop = vi.fn();
  const view = render(
    <ComposerPrimaryAction action={action} onSend={onSend} onStop={onStop} {...props} />
  );
  return { ...view, onSend, onStop };
}

describe("ComposerPrimaryAction：唯一主位 + 图标/标签/可访问名称/回调同步", () => {
  it("每种状态只渲染一个主按钮", () => {
    for (const action of [
      primaryAction({ kind: "send", enabled: false, reason: "no_draft" }),
      primaryAction({ kind: "send", enabled: true }),
      primaryAction({ kind: "stop", enabled: true }),
      primaryAction({ kind: "stop", enabled: false, reason: "stop_unavailable" }),
    ]) {
      const { container, unmount } = renderPrimary(action);
      expect(container.querySelectorAll("[data-primary-action]")).toHaveLength(1);
      expect(container.querySelectorAll("button")).toHaveLength(1);
      unmount();
    }
  });

  it("发送位：图标、标签、可访问名称与回调一起指向发送", () => {
    const { getByTestId, onSend, onStop } = renderPrimary(primaryAction({ kind: "send" }), {
      testId: "primary",
      sendLabel: "发送草稿",
    });
    const button = getByTestId("primary") as HTMLButtonElement;
    expect(button.dataset.primaryAction).toBe("send");
    expect(button.dataset.primaryMode).toBe("send");
    expect(button.dataset.primaryIcon).toBe("send");
    expect(button.getAttribute("aria-label")).toBe("发送草稿");
    expect(button.textContent).toContain("发送草稿");
    expect(button.querySelector("svg")).toBeTruthy();

    fireEvent.click(button);
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onStop).not.toHaveBeenCalled();
  });

  it("终止位：图标、标签、可访问名称与回调一起指向终止", () => {
    const { getByTestId, onSend, onStop } = renderPrimary(primaryAction({ kind: "stop" }), {
      testId: "primary",
      stopLabel: "终止回合",
    });
    const button = getByTestId("primary") as HTMLButtonElement;
    expect(button.dataset.primaryAction).toBe("stop");
    expect(button.dataset.primaryMode).toBe("stop");
    expect(button.dataset.primaryIcon).toBe("stop");
    expect(button.getAttribute("aria-label")).toBe("终止回合");
    expect(button.textContent).toContain("终止回合");

    fireEvent.click(button);
    expect(onStop).toHaveBeenCalledTimes(1);
    expect(onSend).not.toHaveBeenCalled();
  });

  it("在途态标签切换为进行态，图标/动作位不漂移", () => {
    const sendView = renderPrimary(primaryAction({ kind: "send" }), {
      testId: "primary",
      sendLabel: "发送",
      sendingLabel: "发送中…",
      sendBusy: true,
    });
    expect(sendView.getByTestId("primary").textContent).toContain("发送中…");
    sendView.unmount();

    const stopView = renderPrimary(primaryAction({ kind: "stop" }), {
      testId: "primary",
      stopLabel: "停止",
      stoppingLabel: "停止中…",
      stopBusy: true,
    });
    expect(stopView.getByTestId("primary").textContent).toContain("停止中…");
    expect(stopView.getByTestId("primary").dataset.primaryIcon).toBe("stop");
  });

  it("禁用原因：data 属性 + 可读文案，不渲染第二个动作", () => {
    const action = primaryAction({ kind: "stop", enabled: false, reason: "stop_unavailable" });
    const { container, getByTestId } = renderPrimary(action, { testId: "primary" });
    const button = getByTestId("primary") as HTMLButtonElement;
    expect(button.dataset.primaryAction).toBe("disabled");
    expect(button.dataset.primaryMode).toBe("stop");
    expect(button.dataset.primaryReason).toBe("stop_unavailable");
    expect(button).toBeDisabled();
    expect(container.querySelectorAll("button")).toHaveLength(1);

    const reason = primaryDisabledReasonText(action.reason);
    expect(reason).toBeTruthy();
    expect(reason).not.toContain("mobile.composer");
    expect(i18n.t("mobile.composer.primaryReason.stopUnavailable")).toBe(reason);
  });

  it("禁用的主位点击零回调（不能重复提交）", () => {
    const { getByTestId, onSend, onStop } = renderPrimary(
      primaryAction({ kind: "send", enabled: false, reason: "no_draft" }),
      { testId: "primary" }
    );
    fireEvent.click(getByTestId("primary"));
    expect(onSend).not.toHaveBeenCalled();
    expect(onStop).not.toHaveBeenCalled();
  });
});

// ---------------------------------------------------------------------------
// 队列逐项动作
// ---------------------------------------------------------------------------

function queueItems(): QueuedMessageItem[] {
  return [
    { id: "a", state: "pending", position: 1, preview: "第一条", content: "第一条完整内容" },
    { id: "b", state: "pending", position: 2, preview: "第二条", content: "第二条完整内容" },
    { id: "c", state: "sent", preview: "已送达条目" },
    { id: "d", state: "failed", preview: "失败条目" },
    { id: "e", state: "unknown", preview: "未知条目" },
  ];
}

function renderQueue(overrides: Partial<React.ComponentProps<typeof QueuedMessageActions>> = {}) {
  const onSteer = vi.fn();
  const onRetract = vi.fn();
  const onRecall = vi.fn();
  const view = render(
    <QueuedMessageActions
      items={queueItems()}
      steer="native"
      running
      hasDraft={false}
      onSteer={onSteer}
      onRetract={onRetract}
      onRecall={onRecall}
      {...overrides}
    />
  );
  return { ...view, onSteer, onRetract, onRecall };
}

describe("QueuedMessageActions：只对尚未派发条目给动作", () => {
  it("pending 有条目动作；sent/failed/unknown 只有状态、没有任何按钮", () => {
    const { getByTestId } = renderQueue();
    for (const id of ["a", "b"]) {
      const row = getByTestId(`queue-item-${id}`);
      expect(row.dataset.state).toBe("pending");
      expect(row.querySelectorAll("button")).toHaveLength(3);
      expect(getByTestId(`queue-steer-${id}`)).toBeTruthy();
      expect(getByTestId(`queue-retract-${id}`)).toBeTruthy();
      expect(getByTestId(`queue-edit-${id}`)).toBeTruthy();
    }
    for (const [id, state] of [
      ["c", "sent"],
      ["d", "failed"],
      ["e", "unknown"],
    ] as const) {
      const row = getByTestId(`queue-item-${id}`);
      expect(row.dataset.state).toBe(state);
      expect(row.querySelectorAll("button")).toHaveLength(0);
      expect(getByTestId(`queue-state-${id}`).dataset.state).toBe(state);
      expect(getByTestId(`queue-state-${id}`).textContent?.trim()).not.toBe("");
    }
    // 队列总数只统计待发条目。
    expect(getByTestId("queue-count").textContent).toContain("2");
  });

  it("稳定条目身份：重排后行顺序跟随身份，动作回调拿到所点条目而不是索引", () => {
    const { getByTestId, rerender, onSteer } = renderQueue();
    const reversed = [...queueItems()].reverse();
    rerender(
      <QueuedMessageActions
        items={reversed}
        steer="native"
        running
        hasDraft={false}
        onSteer={onSteer}
      />
    );
    const rows = screen.getAllByTestId(/^queue-item-/);
    expect(rows.map((row) => row.dataset.itemId)).toEqual(["e", "d", "c", "b", "a"]);

    fireEvent.click(getByTestId("queue-steer-a"));
    expect(onSteer).toHaveBeenCalledTimes(1);
    expect(onSteer.mock.calls[0][0]).toMatchObject({ id: "a", preview: "第一条" });
  });
});

describe("QueuedMessageActions：插队三条路径", () => {
  it("原生 steer 可用：点击直接调用宿主回调，不弹打断确认", () => {
    const { getByTestId, queryByTestId, onSteer } = renderQueue({ steer: "native" });
    fireEvent.click(getByTestId("queue-steer-a"));
    expect(onSteer).toHaveBeenCalledTimes(1);
    expect(onSteer.mock.calls[0][0]).toMatchObject({ id: "a" });
    expect(queryByTestId("queue-confirm-a")).toBeNull();
    expect(getByTestId("queue-hint-a").textContent).toContain("原生 steer");
  });

  it("原生 steer 不可用（打断后发送）：先确认；文案明确会打断当前回合且只发所选项", () => {
    const { getByTestId, queryByTestId, onSteer } = renderQueue({ steer: "interrupt" });
    expect(getByTestId("queue-hint-a").textContent).toContain("终止当前回合");

    fireEvent.click(getByTestId("queue-steer-a"));
    expect(onSteer).not.toHaveBeenCalled();
    const confirm = getByTestId("queue-confirm-a");
    expect(confirm.textContent).toContain("终止当前回合");
    expect(confirm.textContent).toContain("只发送这条");

    fireEvent.click(getByTestId("queue-confirm-yes-a"));
    expect(onSteer).toHaveBeenCalledTimes(1);
    expect(onSteer.mock.calls[0][0]).toMatchObject({ id: "a" });
    // 只发所选项：其他条目没有被顺带触发。
    expect(onSteer.mock.calls[0][0].id).toBe("a");
    expect(queryByTestId("queue-confirm-a")).toBeNull();
  });

  it("取消打断确认：零回调、条目仍在", () => {
    const { getByTestId, queryByTestId, onSteer } = renderQueue({ steer: "interrupt" });
    fireEvent.click(getByTestId("queue-steer-a"));
    fireEvent.click(getByTestId("queue-cancel-a"));
    expect(onSteer).not.toHaveBeenCalled();
    expect(queryByTestId("queue-confirm-a")).toBeNull();
    expect(getByTestId("queue-item-a")).toBeTruthy();
  });

  it("宿主未验证插队：入口可见但禁用并说明不支持", () => {
    const { getByTestId, onSteer } = renderQueue({ steer: "unsupported" });
    const steer = getByTestId("queue-steer-a") as HTMLButtonElement;
    expect(steer).toBeDisabled();
    expect(getByTestId("queue-hint-a").textContent).toContain("不支持插队");
    fireEvent.click(steer);
    expect(onSteer).not.toHaveBeenCalled();
  });

  it("无运行中回合：插队禁用并说明原因；撤回/编辑仍可用", () => {
    const { getByTestId, onSteer } = renderQueue({ running: false });
    const steer = getByTestId("queue-steer-a") as HTMLButtonElement;
    expect(steer).toBeDisabled();
    expect(getByTestId("queue-hint-a").textContent).toContain("没有运行中的回合");
    expect(getByTestId("queue-retract-a")).toBeEnabled();
    expect(getByTestId("queue-edit-a")).toBeEnabled();
    fireEvent.click(steer);
    expect(onSteer).not.toHaveBeenCalled();
  });
});

describe("QueuedMessageActions：撤回与取回编辑", () => {
  it("撤回只针对所点条目，其他条目顺序不变", () => {
    const { getByTestId, onRetract, unmount } = renderQueue();
    fireEvent.click(getByTestId("queue-retract-a"));
    expect(onRetract).toHaveBeenCalledTimes(1);
    expect(onRetract.mock.calls[0][0]).toMatchObject({ id: "a" });

    unmount();
    const remaining = queueItems().filter((item) => item.id !== "a");
    const { rerender } = render(
      <QueuedMessageActions items={remaining} steer="native" running hasDraft={false} />
    );
    expect(screen.getAllByTestId(/^queue-item-/).map((row) => row.dataset.itemId)).toEqual([
      "b",
      "c",
      "d",
      "e",
    ]);
    rerender(<QueuedMessageActions items={remaining} steer="native" running hasDraft={false} />);
    expect(screen.getByTestId("queue-item-b")).toBeTruthy();
  });

  it("无草稿时取回编辑：直接调用一次，不改写其他条目", () => {
    const { getByTestId, queryByTestId, onRecall } = renderQueue({ hasDraft: false });
    fireEvent.click(getByTestId("queue-edit-a"));
    expect(onRecall).toHaveBeenCalledTimes(1);
    expect(onRecall.mock.calls[0][0]).toMatchObject({ id: "a" });
    expect(queryByTestId("queue-confirm-a")).toBeNull();
  });

  it("已有草稿时取回编辑：先确认替换，绝不静默覆盖", () => {
    const { getByTestId, onRecall } = renderQueue({ hasDraft: true });
    fireEvent.click(getByTestId("queue-edit-b"));
    expect(onRecall).not.toHaveBeenCalled();
    const confirm = getByTestId("queue-confirm-b");
    expect(confirm.textContent).toContain("已有草稿");
    expect(confirm.textContent).toContain("替换");

    fireEvent.click(getByTestId("queue-confirm-yes-b"));
    expect(onRecall).toHaveBeenCalledTimes(1);
    expect(onRecall.mock.calls[0][0]).toMatchObject({ id: "b" });
  });

  it("busy 时逐项动作全部禁用（防重复提交），确认按钮同样禁用", () => {
    const { getByTestId } = renderQueue({ steer: "interrupt", busy: true, hasDraft: true });
    for (const id of ["a", "b"]) {
      expect(getByTestId(`queue-steer-${id}`)).toBeDisabled();
      expect(getByTestId(`queue-retract-${id}`)).toBeDisabled();
      expect(getByTestId(`queue-edit-${id}`)).toBeDisabled();
    }
  });
});

describe("QueuedMessageActions：浏览器不擅自派发下一条", () => {
  it("无定时器/无副作用：等待与条目移除都不会自动调用任何队列动作", () => {
    vi.useFakeTimers();
    const { rerender, onSteer, onRetract, onRecall } = renderQueue();
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(onSteer).not.toHaveBeenCalled();
    expect(onRetract).not.toHaveBeenCalled();
    expect(onRecall).not.toHaveBeenCalled();

    // 队首消失（模拟宿主已送达/他端撤回）→ 不自动把下一条插队/取回/撤回。
    const remaining = queueItems().filter((item) => item.id !== "a");
    rerender(
      <QueuedMessageActions
        items={remaining}
        steer="native"
        running={false}
        hasDraft={false}
        onSteer={onSteer}
        onRetract={onRetract}
        onRecall={onRecall}
      />
    );
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(onSteer).not.toHaveBeenCalled();
    expect(onRetract).not.toHaveBeenCalled();
    expect(onRecall).not.toHaveBeenCalled();
  });

  it("状态从 pending 变为 sent 只更新状态，不触发派发回调", () => {
    const { rerender, onSteer, onRetract, onRecall } = renderQueue();
    const items = queueItems().map((item) =>
      item.id === "a" ? { ...item, state: "sent" as const } : item
    );
    rerender(
      <QueuedMessageActions
        items={items}
        steer="native"
        running
        hasDraft={false}
        onSteer={onSteer}
        onRetract={onRetract}
        onRecall={onRecall}
      />
    );
    expect(screen.getByTestId("queue-item-a").querySelectorAll("button")).toHaveLength(0);
    expect(onSteer).not.toHaveBeenCalled();
    expect(onRetract).not.toHaveBeenCalled();
    expect(onRecall).not.toHaveBeenCalled();
  });
});

// ---------------------------------------------------------------------------
// 开发样板：T17 接入前的生产组件复合样例
// ---------------------------------------------------------------------------

describe("ComposerSamples 开发样板", () => {
  it("四态主位 + 待发/送达/失败/未知队列行均用生产组件渲染", () => {
    render(<ComposerSamples />);

    expect(screen.getByTestId("dev-primary-idle-empty")).toBeDisabled();
    expect(screen.getByTestId("dev-primary-idle-draft")).toBeEnabled();
    const runningEmpty = screen.getByTestId("dev-primary-running-empty");
    expect(runningEmpty.dataset.primaryMode).toBe("stop");
    expect(runningEmpty).toBeEnabled();
    const runningDraft = screen.getByTestId("dev-primary-running-draft");
    expect(runningDraft.dataset.primaryMode).toBe("send");
    expect(runningDraft).toBeEnabled();
    expect(document.querySelectorAll("[data-primary-action]")).toHaveLength(4);

    expect(screen.getByTestId("queue-item-pending-a").querySelectorAll("button")).toHaveLength(3);
    expect(screen.getByTestId("queue-item-sent-c").querySelectorAll("button")).toHaveLength(0);
    expect(screen.getByTestId("queue-item-failed-d").querySelectorAll("button")).toHaveLength(0);
    expect(screen.getByTestId("queue-item-unknown-e").querySelectorAll("button")).toHaveLength(0);
    expect(screen.getByTestId("composer-sample-log").textContent).toContain("无");
  });

  it("样板回调只更新本页日志：主位与队列插队确认均不产生外部动作", () => {
    render(<ComposerSamples />);

    fireEvent.click(screen.getByTestId("dev-primary-idle-draft"));
    expect(screen.getByTestId("composer-sample-log").textContent).toContain("send:idle-draft");

    fireEvent.click(screen.getByTestId("queue-steer-pending-a"));
    // 打断降级路径先确认，点击入口本身不派发。
    expect(screen.getByTestId("composer-sample-log").textContent).not.toContain("steer:");
    fireEvent.click(screen.getByTestId("queue-confirm-yes-pending-a"));
    expect(screen.getByTestId("composer-sample-log").textContent).toContain("steer:pending-a");
  });

  it("样板不进入生产移动入口", () => {
    const mainSource = readFileSync(resolve(__dirname, "../../src/mobile/main.tsx"), "utf8");
    expect(mainSource).not.toContain("ComposerSamples");
  });
});

// ---------------------------------------------------------------------------
// 源级共享视觉契约（320 CSS px / coarse pointer）
// ---------------------------------------------------------------------------

describe("共享队列样式：320 CSS px 可换行、触屏 44px 命中", () => {
  const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");

  function rule(selector: string): string {
    const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const match = css.match(new RegExp(`(?:^|\\n)\\s*${escaped}[^{}]*\\{([\\s\\S]*?)\\}`));
    if (!match) throw new Error(`mobile.css 缺少规则：${selector}`);
    return match[1];
  }

  it("队列行与动作组可换行，不产生横向溢出", () => {
    expect(rule(".queue-row")).toMatch(/flex-wrap:\s*wrap/);
    expect(rule(".queue-actions")).toMatch(/flex-wrap:\s*wrap/);
    expect(rule(".queue-message")).toMatch(/overflow-wrap:\s*anywhere/);
    expect(rule(".queue-confirm")).toMatch(/flex-wrap:\s*wrap/);
  });

  it("coarse pointer 下主位、队列动作与确认按钮至少 44×44", () => {
    const coarse = css.slice(css.indexOf("@media (pointer: coarse)"));
    expect(coarse).toMatch(/\.composer-primary[^{]*\{[^}]*min-height:\s*44px/);
    expect(coarse).toMatch(/\.composer-primary[^{]*\{[^}]*min-width:\s*44px/);
    for (const selector of [".queue-actions button", ".queue-confirm button"]) {
      const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      expect(coarse).toMatch(new RegExp(`${escaped}[^{]*\\{[^}]*min-height:\\s*44px`));
      expect(coarse).toMatch(new RegExp(`${escaped}[^{]*\\{[^}]*min-width:\\s*44px`));
      expect(coarse).toMatch(new RegExp(`${escaped}[^{]*\\{[^}]*padding-inline:\\s*10px`));
    }
  });
});
