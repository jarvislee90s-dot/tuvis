/**
 * T14 问答卡共享骨架 — 题目导航 / 进度 / 状态位红灯。
 *
 * 覆盖任务书要求的六类行为：
 * - 导航：宿主只允许逐题时由 prev/next 驱动；长题组 steps 直接跳题；
 * - 切题不丢选择与自由文本（协议整组真实草稿链路）；
 * - 进度（题号/总数 + progressbar 语义）；
 * - 禁用（等待回执）与只读历史（不提供提交动作）；
 * - 整组默认纵排可查看全部题（短题组）；
 * - 单选圆形 / 多选方形 / 自由输入 / 等待 / 失败 / 已答历史共享状态位。
 *
 * RED：`src/mobile/QuestionNavigation.tsx` 尚未实现时本文件整体失败。
 */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import AsyncQuestionGroupCard from "@/mobile/AsyncQuestionGroupCard";
import QuestionChoiceRow from "@/mobile/QuestionChoiceRow";
import QuestionNavigation, { QuestionProgress, QuestionStatus } from "@/mobile/QuestionNavigation";
import type { CodexAsyncQuestionView } from "@/mobile/codexIpcApi";

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  window.sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("QuestionNavigation：宿主逐题导航", () => {
  it("prev/next 由宿主契约驱动；不渲染可直接跳题的步骤按钮", () => {
    const onPrev = vi.fn();
    const onNext = vi.fn();
    render(
      <QuestionNavigation
        current={1}
        total={3}
        onPrev={onPrev}
        onNext={onNext}
        prevTestId="nav-prev"
        nextTestId="nav-next"
      />
    );
    fireEvent.click(screen.getByTestId("nav-prev"));
    expect(onPrev).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByTestId("nav-next"));
    expect(onNext).toHaveBeenCalledTimes(1);
    // 宿主不支持任意跳题 → 不出现 step 按钮（不假装能跳）
    expect(screen.queryByTestId("question-nav-step-0")).toBeNull();
    expect(screen.getByTestId("question-navigation").getAttribute("data-mode")).toBe("host");
    // 320px 窄屏：导航容器可换行，按钮保留可见焦点环（触屏/键盘可达）
    expect(screen.getByTestId("question-navigation").className).toContain("flex-wrap");
    expect(screen.getByTestId("nav-next").className).toContain("focus-visible:outline-2");
    expect(screen.getByTestId("nav-prev").className).toContain("focus-visible:outline-2");
  });

  it("等待回执（disabled）时两个方向都不可发，且保持同一位置", () => {
    const { rerender } = render(
      <QuestionNavigation
        current={1}
        total={3}
        onPrev={() => undefined}
        onNext={() => undefined}
        prevTestId="nav-prev"
        nextTestId="nav-next"
      />
    );
    expect((screen.getByTestId("nav-prev") as HTMLButtonElement).disabled).toBe(false);
    rerender(
      <QuestionNavigation
        current={1}
        total={3}
        onPrev={() => undefined}
        onNext={() => undefined}
        disabled
        prevTestId="nav-prev"
        nextTestId="nav-next"
      />
    );
    expect((screen.getByTestId("nav-prev") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("nav-next") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("question-navigation").getAttribute("data-disabled")).toBe("true");
  });

  it("首题隐藏上一题；末题 next 文案可带进入确认页后缀", () => {
    render(
      <QuestionNavigation
        current={0}
        total={2}
        onNext={() => undefined}
        nextTestId="nav-next"
        nextLabel="下一题"
        nextSuffix="（进入确认页）"
      />
    );
    expect(screen.queryByTestId("nav-prev")).toBeNull();
    expect(screen.getByTestId("nav-next").textContent).toBe("下一题（进入确认页）");
  });
});

describe("QuestionNavigation：长题组步骤导航", () => {
  it("steps 模式渲染全部题号，当前题带 aria-current，点击直接跳题", () => {
    const onSelect = vi.fn();
    render(
      <QuestionNavigation
        current={1}
        total={5}
        mode="steps"
        onSelect={onSelect}
        stepTestIdPrefix="question-nav-step"
      />
    );
    expect(screen.getAllByTestId(/^question-nav-step-/)).toHaveLength(5);
    expect(screen.getByTestId("question-nav-step-1").getAttribute("aria-current")).toBe("step");
    expect(screen.getByTestId("question-nav-step-1").getAttribute("data-current")).toBe("true");
    fireEvent.click(screen.getByTestId("question-nav-step-3"));
    expect(onSelect).toHaveBeenCalledWith(3);
  });

  it("只读历史：步骤只作为静态指示，不渲染任何按钮，也没有提交入口", () => {
    render(
      <QuestionNavigation
        current={1}
        total={3}
        mode="steps"
        readOnly
        onSelect={() => undefined}
        stepTestIdPrefix="question-nav-step"
      />
    );
    expect(screen.getByTestId("question-nav-readonly").textContent).toContain("2");
    expect(screen.queryByTestId("question-nav-step-0")).toBeNull();
    expect(screen.queryAllByRole("button")).toHaveLength(0);
    expect(screen.getByTestId("question-navigation").getAttribute("data-readonly")).toBe("true");
  });
});

describe("QuestionProgress：题号与进度语义", () => {
  it("步进格式显示当前/总数，并以 progressbar 暴露给辅助技术", () => {
    render(<QuestionProgress current={2} total={4} testId="qp" />);
    const el = screen.getByTestId("qp");
    expect(el.getAttribute("role")).toBe("progressbar");
    expect(el.getAttribute("aria-valuemin")).toBe("1");
    expect(el.getAttribute("aria-valuemax")).toBe("4");
    expect(el.getAttribute("aria-valuenow")).toBe("2");
    expect(el.textContent).toContain("2 / 4");
  });

  it("compact 格式使用本地化文案（zh 保留既有 1／2 形态）", () => {
    render(<QuestionProgress current={1} total={2} format="compact" testId="qp" />);
    expect(screen.getByTestId("qp")).toHaveTextContent("第 1／2 题");
    expect(screen.getByTestId("qp")).toHaveTextContent("1／2");
  });

  it("compact 格式英文侧同为本地化文案（不回落硬编码）", async () => {
    await i18n.changeLanguage("en");
    try {
      render(<QuestionProgress current={1} total={2} format="compact" testId="qp" />);
      expect(screen.getByTestId("qp")).toHaveTextContent("Question 1 of 2");
      expect(screen.getByTestId("qp")).not.toHaveTextContent("／");
    } finally {
      await i18n.changeLanguage("zh");
    }
  });

  it("单题（1/1）不渲染进度条", () => {
    const { container } = render(<QuestionProgress current={1} total={1} testId="qp" />);
    expect(screen.queryByTestId("qp")).toBeNull();
    expect(container.querySelector('[role="progressbar"]')).toBeNull();
  });
});

describe("QuestionStatus：等待/失败/历史共用反馈位", () => {
  it("只有实际反馈进 live region；静态说明是普通段落", () => {
    const { rerender } = render(
      <QuestionStatus tone="waiting" testId="qs">
        正在等待确认
      </QuestionStatus>
    );
    expect(screen.getByTestId("qs").getAttribute("role")).toBe("status");
    rerender(
      <QuestionStatus tone="success" testId="qs">
        已发送
      </QuestionStatus>
    );
    expect(screen.getByTestId("qs").getAttribute("role")).toBe("status");
    rerender(
      <QuestionStatus tone="error" testId="qs">
        提交失败
      </QuestionStatus>
    );
    expect(screen.getByTestId("qs").getAttribute("role")).toBe("alert");
    // 静态说明（历史/弱提示）不进 live region，避免读屏把常驻文案当状态播报
    rerender(
      <QuestionStatus tone="history" testId="qs">
        历史答案（只读）
      </QuestionStatus>
    );
    expect(screen.getByTestId("qs").getAttribute("data-tone")).toBe("history");
    expect(screen.getByTestId("qs").getAttribute("role")).toBeNull();
    rerender(
      <QuestionStatus tone="muted" testId="qs">
        该工具的远程作答尚未实测，请在终端完成作答
      </QuestionStatus>
    );
    expect(screen.getByTestId("qs").getAttribute("role")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("QuestionChoiceRow：单选圆形 / 多选方形 / 自由输入标记", () => {
  it("单选渲染圆形选择标记，多选渲染方形标记，标题与说明分两行", () => {
    const { rerender } = render(
      <QuestionChoiceRow
        index={0}
        label="选项标题"
        description="选项说明"
        marker="radio"
        checked
        onClick={() => undefined}
      />
    );
    const radioRow = screen.getByRole("button", { name: /选项标题/ });
    expect(radioRow.getAttribute("data-marker")).toBe("radio");
    expect(screen.getByTestId("choice-marker-radio")).toBeTruthy();
    expect(radioRow.getAttribute("aria-description")).toContain("单选");
    expect(radioRow.querySelector(".block.font-medium")?.textContent).toBe("选项标题");
    expect(radioRow.querySelector(".block.text-xs")?.textContent).toBe("选项说明");

    rerender(
      <QuestionChoiceRow
        index={1}
        label="多选标题"
        description="多选说明"
        marker="checkbox"
        multiSelect
        checked
        onClick={() => undefined}
      />
    );
    const multiRow = screen.getByRole("button", { name: /多选标题/ });
    expect(multiRow.getAttribute("data-marker")).toBe("checkbox");
    expect(screen.getByTestId("choice-marker-checkbox")).toBeTruthy();
    expect(multiRow.getAttribute("aria-description")).toContain("多选");
    expect(multiRow.textContent).toContain("[✓]");
  });
});

// ==== 真实协议整组：整组纵排 / 长题组导航 / 切题不丢答 ====

function asyncQuestion(
  index: number,
  over: Partial<CodexAsyncQuestionView> = {}
): CodexAsyncQuestionView {
  return {
    questionKey: `["request_user_input_async","call-nav",${index}]`,
    contextToken: `ctx:${index}`,
    sourceTurnId: "turn-nav",
    sourceItemId: "call-nav",
    questionIndex: index,
    title: `问题${index + 1}`,
    options: ["甲", "乙"],
    state: "pending",
    actionable: true,
    disabledReasonCode: null,
    ...over,
  };
}

const longGroup = () => [0, 1, 2, 3, 4].map((i) => asyncQuestion(i));

let fetchMock: ReturnType<typeof vi.fn>;
let sessionSequence = 0;
let sessionId = "";

beforeEach(() => {
  sessionId = `t14-nav-${++sessionSequence}`;
  fetchMock = vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.includes("/codex/action/verify")) {
      return new Response(
        JSON.stringify({
          actionId: "act-nav",
          stage: "settled",
          outcome: "unresolved",
          turnId: null,
          runLimitReleased: false,
          reasonCode: null,
          verifiedAt: 1,
          answeredQuestionKeys: [],
        }),
        { status: 200 }
      );
    }
    return new Response(
      JSON.stringify({
        actionId: "act-nav",
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-nav",
        envelopeId: "env-nav",
        reasonCode: null,
      }),
      { status: 200 }
    );
  });
  vi.stubGlobal("fetch", fetchMock);
});

function asyncPosts(): { body: Record<string, unknown> }[] {
  return fetchMock.mock.calls
    .filter(([input]) => String(input).includes("/async-answer-group"))
    .map(([, init]) => ({
      body: JSON.parse(String((init as RequestInit).body)) as Record<string, unknown>,
    }));
}

describe("协议整组：短题组默认纵排", () => {
  it("两题同屏可见，逐题选择后一次提交全部答案", async () => {
    render(
      <AsyncQuestionGroupCard
        sessionId={sessionId}
        questions={[asyncQuestion(0), asyncQuestion(1)]}
      />
    );
    // 整组纵排：两道题都在同一张卡里可见（不藏到第二页）
    const stack = screen.getByTestId("codex-async-stack");
    expect(within(stack).getByText("问题1")).toBeTruthy();
    expect(within(stack).getByText("问题2")).toBeTruthy();
    // 纵排仍显示题号与进度（spec §8.2/§8.5）：每题「第 N 题」+ 组级已答进度
    expect(screen.getByTestId("codex-async-item-index-0").textContent).toContain("第 1 题");
    expect(screen.getByTestId("codex-async-item-index-1").textContent).toContain("第 2 题");
    expect(screen.getByTestId("codex-async-progress").textContent).toContain("已答 0／2 题");
    // 纵排没有翻页，不显示「翻题只保存本页草稿」提示
    expect(screen.queryByText(/翻题只保存/)).toBeNull();
    const item0 = screen.getByTestId("codex-async-item-0");
    const item1 = screen.getByTestId("codex-async-item-1");

    fireEvent.click(within(item0).getByRole("button", { name: "甲" }));
    expect(within(item0).getByRole("button", { name: "甲" }).getAttribute("aria-pressed")).toBe(
      "true"
    );
    expect(screen.getByTestId("codex-async-progress").textContent).toContain("已答 1／2 题");
    fireEvent.click(within(item1).getByRole("button", { name: "乙" }));
    expect(screen.getByTestId("codex-async-progress").textContent).toContain("已答 2／2 题");

    const submit = screen.getByTestId("codex-async-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(false);
    fireEvent.click(submit);
    await waitFor(() => expect(asyncPosts()).toHaveLength(1));
    const answers = asyncPosts()[0].body.answers as { questionKey: string; answer: string }[];
    expect(answers.map((entry) => entry.answer)).toEqual(["甲", "乙"]);
  });
});

describe("协议整组：长题组步骤导航", () => {
  it("steps 可跳题且进度同步；切题保留选择与自由文本", () => {
    render(<AsyncQuestionGroupCard sessionId={sessionId} questions={longGroup()} />);
    expect(screen.getAllByTestId(/^codex-async-step-/)).toHaveLength(5);
    expect(screen.getByTestId("codex-async-question").getAttribute("data-progress")).toBe("1/5");

    // 第 1 题：选择一个选项
    fireEvent.click(screen.getByRole("button", { name: "甲" }));
    // 跳到第 2 题：只显示第 2 题，进度 2/5
    fireEvent.click(screen.getByTestId("codex-async-step-1"));
    expect(screen.getByTestId("codex-async-question").getAttribute("data-progress")).toBe("2/5");
    expect(screen.getByText("问题2")).toBeTruthy();
    expect(screen.queryByText("问题1")).toBeNull();
    // 第 2 题：先选乙，再用自由文本覆盖（选项与文本互斥是既有语义）
    fireEvent.click(screen.getByRole("button", { name: "乙" }));
    fireEvent.click(screen.getByTestId("codex-async-free-toggle"));
    fireEvent.change(screen.getByTestId("codex-async-free"), {
      target: { value: "第二题的补充" },
    });
    // 跳到第 4 题再回来：选项稿与自由文本各自保留
    fireEvent.click(screen.getByTestId("codex-async-step-3"));
    fireEvent.click(screen.getByTestId("codex-async-step-1"));
    expect((screen.getByTestId("codex-async-free") as HTMLInputElement).value).toBe("第二题的补充");
    // 回第 1 题：先前的选择仍在
    fireEvent.click(screen.getByTestId("codex-async-step-0"));
    expect(screen.getByRole("button", { name: "甲" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("等待提交回执时步骤导航与提交一起禁用，状态仍在同一底部位", async () => {
    render(<AsyncQuestionGroupCard sessionId={sessionId} questions={longGroup()} />);
    // 未答当前题：下一题禁用（宿主逐题门控），步骤仍可查看其他题
    const next = screen.getByTestId("codex-async-next") as HTMLButtonElement;
    expect(next.disabled).toBe(true);
    fireEvent.click(screen.getByTestId("codex-async-step-4"));
    expect((screen.getByTestId("codex-async-step-0") as HTMLButtonElement).disabled).toBe(false);
    // 走完全组后提交；等待回执期间导航与提交一起禁用
    for (let i = 0; i < 5; i += 1) {
      fireEvent.click(screen.getByTestId(`codex-async-step-${i}`));
      fireEvent.click(screen.getByRole("button", { name: "甲" }));
    }
    fireEvent.click(screen.getByTestId("codex-async-submit"));
    await waitFor(() => expect(screen.getByTestId("codex-async-waiting")).toBeTruthy());
    expect((screen.getByTestId("codex-async-step-0") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("codex-async-note").textContent).toContain("等待桌面确认");
  });
});

describe("协议整组：已答历史只读", () => {
  it("answered 成员列出历史答案，不提供提交按钮", () => {
    const answered = [
      asyncQuestion(0, { state: "answered", actionable: false }),
      asyncQuestion(1, { state: "answered", actionable: false }),
    ];
    render(<AsyncQuestionGroupCard sessionId={sessionId} questions={answered} />);
    expect(screen.getByTestId("codex-async-answered-list").textContent).toContain("问题1");
    expect(screen.queryByTestId("codex-async-submit")).toBeNull();
    expect(screen.queryByTestId("codex-async-next")).toBeNull();
  });
});

describe("协议整组：失败回执反馈位置", () => {
  it("提交被拒时错误留在统一底部状态位，题组导航不消失", async () => {
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/codex/action/verify")) {
        return new Response("{}", { status: 200 });
      }
      return new Response(JSON.stringify({ error: "internal" }), { status: 409 });
    });
    render(<AsyncQuestionGroupCard sessionId={sessionId} questions={[asyncQuestion(0)]} />);
    fireEvent.click(screen.getByRole("button", { name: "甲" }));
    fireEvent.click(screen.getByTestId("codex-async-submit"));
    await waitFor(() => expect(screen.getByTestId("codex-async-note").textContent).toBeTruthy());
    expect(screen.getByTestId("codex-async-note").getAttribute("data-tone")).toBe("error");
    // 失败后可继续查看/修改题目（不锁死）
    expect(screen.getByRole("button", { name: "甲" }).getAttribute("aria-pressed")).toBe("true");
  });
});

// act 兼容：AsyncQuestionGroupCard 的草稿 layout effect 需要一次冲刷
afterEach(async () => {
  await act(async () => {
    await Promise.resolve();
  });
});
