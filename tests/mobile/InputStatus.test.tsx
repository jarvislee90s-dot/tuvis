// UI-3：输入区共享状态区（详情与两套 composer 共用）。
// 契约：未知/阻断优先；同文本跨来源只出现一次；其余有界收进「另有 N 项」；
// 无内容不占行；诊断按需展开；长文换行。
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import i18n from "@/i18n";
import InputStatusArea, {
  mergeInputStatusEntries,
  type InputStatusEntry,
} from "@/mobile/input-status";

function entry(
  over: Partial<InputStatusEntry> & Pick<InputStatusEntry, "dedupeKey">
): InputStatusEntry {
  return {
    tone: "info",
    content: over.dedupeKey,
    ...over,
  };
}

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => cleanup());

describe("input-status：排序与去重", () => {
  it("无内容不占行：空数组直接不渲染", () => {
    const { container } = render(<InputStatusArea entries={[]} testId="s" />);
    expect(container.innerHTML).toBe("");
  });

  it("未知/阻断优先，其余保持归并顺序；同内容跨来源只保留一次", () => {
    const merged = mergeInputStatusEntries([
      entry({ dedupeKey: "info", tone: "info", dedupeText: "一般提示" }),
      entry({ dedupeKey: "receipt", tone: "receipt", dedupeText: "已受理" }),
      entry({ dedupeKey: "unknown", tone: "unknown", dedupeText: "结果未知" }),
      entry({ dedupeKey: "receipt-dup", tone: "receipt", dedupeText: "已受理" }),
      entry({ dedupeKey: "blocked", tone: "blocked", dedupeText: "控制已断开" }),
    ]);
    expect(merged.map((item) => item.dedupeKey)).toEqual(["unknown", "blocked", "receipt", "info"]);
  });
});

describe("input-status：有界显示与按需展开", () => {
  it("一项：常驻显示且不出现「另有 N 项」", () => {
    render(
      <InputStatusArea
        testId="s"
        entries={[entry({ dedupeKey: "one", tone: "receipt", content: "已受理" })]}
      />
    );
    expect(screen.getByTestId("s").textContent).toContain("已受理");
    expect(screen.queryByTestId("s-more")).toBeNull();
  });

  it("多项：未知/阻断优先常驻，其余收进「另有 N 项」，展开后全部可见并可收起", () => {
    render(
      <InputStatusArea
        testId="s"
        entries={[
          entry({ dedupeKey: "info", tone: "info", content: "一般提示一" }),
          entry({ dedupeKey: "receipt", tone: "receipt", content: "回执二" }),
          entry({ dedupeKey: "unknown", tone: "unknown", content: "可能已写未知" }),
          entry({
            dedupeKey: "diag",
            tone: "diagnostic",
            content: "诊断摘要",
            detail: "reason_code=capability_unverified",
          }),
        ]}
      />
    );
    // 首屏：未知优先 + 第二个非诊断条目；诊断与其余不常驻。
    expect(screen.getByTestId("s").textContent).toContain("可能已写未知");
    expect(screen.getByTestId("s").textContent).toContain("回执二");
    expect(screen.queryByTestId("s-diagnostic")).toBeNull();
    fireEvent.click(screen.getByTestId("s-more"));
    const detail = screen.getByTestId("s-detail");
    expect(within(detail).getByText("一般提示一")).toBeTruthy();
    expect(within(detail).getByTestId("s-diagnostic").textContent).toContain(
      "capability_unverified"
    );
    fireEvent.click(screen.getByTestId("s-collapse"));
    expect(screen.queryByTestId("s-detail")).toBeNull();
  });

  it("长中文/英文原因换行显示（不靠截断隐藏行动指引）", () => {
    const longText =
      "Control channel disconnected while a write may already be in flight; recheck the original action before retrying. 控制通道已断开，原动作可能已经写出，请先核对原动作再重试。";
    render(
      <InputStatusArea
        testId="s"
        entries={[entry({ dedupeKey: "long", tone: "blocked", content: longText })]}
      />
    );
    const node = screen.getByTestId("s").querySelector('[data-status-key="long"]');
    expect(node?.textContent).toBe(longText);
    expect(node?.className).toContain("whitespace-pre-wrap");
    expect(node?.className).toContain("[overflow-wrap:anywhere]");
  });
});
