import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import QuestionCard from "@/mobile/QuestionCard";
import type { QuestionInfoView } from "@/mobile/api";
import i18n from "@/i18n";

// C09：codex 屏读快照带 questionIdx 时，换题不擦输入框——按题留存未发送草稿
// （切走保存、切回恢复）；noteText 仅在输入为空时回填；成功回执才删对应题草稿；
// 无快照 / 异题快照不得擦输入。GET 重拉由 `session.status` 变化触发（组件既有契约）。

type Screen = NonNullable<QuestionInfoView["screen"]>;

/** 两题 codex 形态夹具（同题集，仅 screen 随终端位置变化） */
function codexInfo(
  questionIdx: number,
  noteText: string | null,
  screenOverride: Screen | null | undefined = undefined
): QuestionInfoView {
  const info: QuestionInfoView = {
    available: true,
    source: "mark",
    multiQuestion: true,
    advance: true,
    navBoth: true,
    freeText: true,
    freeTextOverwrite: true,
    questions: [
      {
        header: "A",
        question: "First?",
        multiSelect: false,
        options: [
          { label: "a1", description: "" },
          { label: "a2", description: "" },
        ],
      },
      {
        header: "B",
        question: "Second?",
        multiSelect: false,
        options: [
          { label: "b1", description: "" },
          { label: "b2", description: "" },
        ],
      },
    ],
    screen: {
      questionIdx,
      questionTotal: 2,
      unanswered: 2,
      isLast: questionIdx === 1,
      options: ["x", "y"],
      focused: 0,
      heading: questionIdx === 0 ? "First?" : "Second?",
      noteText,
    },
  };
  if (screenOverride !== undefined) info.screen = screenOverride;
  return info;
}

/** 单题 + 自由作答（非 codex 形态，走 heading 对位分支） */
function singleFreeTextInfo(screenValue: Screen | null | undefined): QuestionInfoView {
  return {
    available: true,
    source: "mark",
    freeText: true,
    questions: [
      {
        header: "Next step",
        question: "What would you like to do next?",
        multiSelect: false,
        options: [
          { label: "Tool demo", description: "" },
          { label: "Start a task", description: "" },
        ],
      },
    ],
    ...(screenValue === undefined ? {} : { screen: screenValue }),
  };
}

let question: QuestionInfoView;
let answerBodies: Array<Record<string, unknown>>;
/** 应答回执附加字段（用例可注入 direction echo / screen 等）：缺省空。 */
let answerExtra: Record<string, unknown> = {};

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

beforeEach(() => {
  answerBodies = [];
  answerExtra = {};
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-question/answer")) {
        answerBodies.push(JSON.parse(String(init?.body ?? "{}")));
        return new Response(
          JSON.stringify({ status: "key_sent", done: true, stage: "free-text", ...answerExtra }),
          {
            status: 200,
          }
        );
      }
      if (url.includes("/session-question")) {
        return new Response(JSON.stringify(question), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

async function flushAsync() {
  for (let i = 0; i < 6; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

let statusSeq = 0;
/** 换 status 触发 GET 重拉（等价一次状态跃迁），并等重拉落地 */
async function refetch(rerender: (ui: React.ReactElement) => void, id: string) {
  statusSeq += 1;
  rerender(<QuestionCard session={{ id, status: `s${statusSeq}` }} />);
  await flushAsync();
}

const multiInput = () => screen.getByTestId("question-multi-freetext-input") as HTMLInputElement;
const singleInput = () => screen.getByTestId("question-freetext-input") as HTMLInputElement;
const type = (el: HTMLInputElement, value: string) => fireEvent.change(el, { target: { value } });

describe("QuestionCard：C09 codex 按题留存未发送草稿", () => {
  it("切到另一题时输入框不被旧题草稿污染；切回原题恢复原草稿", async () => {
    question = codexInfo(0, null);
    const { rerender } = render(<QuestionCard session={{ id: "c09-a", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "第一题的草稿");
    expect(multiInput().value).toBe("第一题的草稿");

    question = codexInfo(1, null);
    await refetch(rerender, "c09-a");
    await waitFor(() =>
      expect(screen.getByTestId("question-multi-current").textContent).toContain("Second?")
    );
    expect(multiInput().value).toBe("");

    question = codexInfo(0, null);
    await refetch(rerender, "c09-a");
    await waitFor(() =>
      expect(screen.getByTestId("question-multi-current").textContent).toContain("First?")
    );
    expect(multiInput().value).toBe("第一题的草稿");
  });

  it("noteText 只在输入为空时回填：新题空输入被回填，切回有草稿的题不被 noteText 覆盖", async () => {
    question = codexInfo(0, null);
    const { rerender } = render(<QuestionCard session={{ id: "c09-b", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "未发送草稿");

    // 第 2 题终端 note 有字、本地无草稿 → 回填
    question = codexInfo(1, "终端第二题备注");
    await refetch(rerender, "c09-b");
    await waitFor(() => expect(multiInput().value).toBe("终端第二题备注"));

    // 回第 1 题：终端 note 也有字，但本地草稿非空 → 草稿优先，不被覆盖
    question = codexInfo(0, "终端第一题备注");
    await refetch(rerender, "c09-b");
    await waitFor(() => expect(multiInput().value).toBe("未发送草稿"));
  });

  it("同一题内重拉：已有本地输入不被 noteText 顶掉", async () => {
    question = codexInfo(0, null);
    const { rerender } = render(<QuestionCard session={{ id: "c09-b2", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "正在输入");

    question = codexInfo(0, "终端值");
    await refetch(rerender, "c09-b2");
    expect(multiInput().value).toBe("正在输入");
  });

  it("无快照（screen 缺失 / null）不擦输入框", async () => {
    question = codexInfo(0, null);
    const { rerender } = render(<QuestionCard session={{ id: "c09-c", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "不能丢的草稿");

    question = codexInfo(0, null, null);
    await refetch(rerender, "c09-c");
    expect(multiInput().value).toBe("不能丢的草稿");

    const noScreen = codexInfo(0, null);
    delete noScreen.screen;
    question = noScreen;
    await refetch(rerender, "c09-c");
    expect(multiInput().value).toBe("不能丢的草稿");
  });

  it("异题快照（heading 对不上当前题）不擦单题卡输入框", async () => {
    question = singleFreeTextInfo(undefined);
    const { rerender } = render(<QuestionCard session={{ id: "c09-d", status: "s0" }} />);
    await screen.findByTestId("question-card");
    type(singleInput(), "单题草稿");

    question = singleFreeTextInfo({
      heading: "完全不相干的另一道题",
      checked: [null, null],
      freeText: null,
    });
    await refetch(rerender, "c09-d");
    expect(singleInput().value).toBe("单题草稿");
  });

  it("freeText 清空成功回执后，切走再切回该题不再恢复已提交的草稿", async () => {
    // 终端该题 note 有旧值 → 回填；用户改成自己的版本（本地草稿）
    question = codexInfo(0, "终端旧值");
    const { rerender } = render(<QuestionCard session={{ id: "c09-e", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    await waitFor(() => expect(multiInput().value).toBe("终端旧值"));
    type(multiInput(), "我的修改");

    // 切走 → 切回：草稿恢复（前置：草稿确实存在过）
    question = codexInfo(1, null);
    await refetch(rerender, "c09-e");
    await waitFor(() => expect(multiInput().value).toBe(""));
    question = codexInfo(0, "终端旧值");
    await refetch(rerender, "c09-e");
    await waitFor(() => expect(multiInput().value).toBe("我的修改"));

    // 清空成功：终端 note 已清；回执后重拉到无 note 的新屏
    question = codexInfo(0, null);
    // 渲染里有两处同 testid 的清空钮（codex 屏驱按钮面 + 既有能力位链），取首个
    fireEvent.click((await screen.findAllByTestId("question-multi-freetext-clear"))[0]);
    await flushAsync();
    expect(answerBodies).toEqual([
      {
        sessionId: "c09-e",
        action: "freeText",
        text: "",
        questionIndex: 0,
        overwrite: true,
      },
    ]);
    await waitFor(() => expect(multiInput().value).toBe(""));

    // 切走再切回：不再恢复已清掉的草稿（终端无 note → 输入框为空）
    question = codexInfo(1, null);
    await refetch(rerender, "c09-e");
    question = codexInfo(0, null);
    await refetch(rerender, "c09-e");
    await waitFor(() =>
      expect(screen.getByTestId("question-multi-current").textContent).toContain("First?")
    );
    expect(multiInput().value).toBe("");
  });

  it("题集指纹变化（换了一组题）清空草稿表：旧题号草稿不会带到新题集", async () => {
    question = codexInfo(0, null);
    const { rerender } = render(<QuestionCard session={{ id: "c09-f", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "旧题集草稿");

    // 先切到第 2 题让第 1 题草稿入表
    question = codexInfo(1, null);
    await refetch(rerender, "c09-f");
    await waitFor(() => expect(multiInput().value).toBe(""));

    // 换题集：题干不同 → 指纹变化
    const replaced = codexInfo(0, null);
    replaced.questions = replaced.questions.map((q, i) => ({ ...q, question: `New ${i}?` }));
    question = replaced;
    await refetch(rerender, "c09-f");
    await waitFor(() =>
      expect(screen.getByTestId("question-multi-current").textContent).toContain("New 0?")
    );
    expect(multiInput().value).toBe("");
  });
});

describe("QuestionCard：B4 整卷草稿与屏读降级", () => {
  function batchInfo(toolId: string, screenProbeAvailable = true) {
    return {
      ...codexInfo(0, null, null),
      tool_id: toolId,
      toolId,
      questionId: "q-anchor",
      questionnaireAnchor: "q-anchor",
      screenProbeAvailable,
      questions: [
        {
          header: "A",
          question: "First?",
          multiSelect: false,
          options: [
            { label: "a1", description: "" },
            { label: "a2", description: "" },
          ],
        },
        {
          header: "B",
          question: "Second?",
          multiSelect: true,
          options: [
            { label: "b1", description: "" },
            { label: "b2", description: "" },
          ],
        },
      ],
    };
  }

  function installBatchFetch(
    info: ReturnType<typeof batchInfo>,
    response: object = {
      status: "submitted",
      completedCount: 2,
      totalCount: 2,
      stoppedAtIndex: null,
      reasonCode: null,
      screen: null,
    }
  ) {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/submit-batch")) return new Response(JSON.stringify(response));
      if (init?.method === "POST")
        return new Response(JSON.stringify({ status: "key_sent", advanced: true }));
      return new Response(JSON.stringify(info));
    });
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  it.each(["opencode", "claude", "kimi"])(
    "B4.1 %s 本地填写期间零请求，提交一次整卷",
    async (toolId) => {
      const fetchMock = installBatchFetch(batchInfo(toolId));
      const session = { id: "batch-session", status: "waiting", tool_id: toolId };
      render(<QuestionCard session={session} />);
      await screen.findByTestId("question-multi-current");
      fetchMock.mockClear();
      fireEvent.click(screen.getByTestId("question-multi-option-1"));
      await flushAsync();
      if (screen.getByTestId("question-multi-current").textContent?.includes("First?")) {
        fireEvent.click(screen.getByTestId("question-multi-advance"));
        await flushAsync();
      }
      fireEvent.click(screen.getByTestId("question-multi-option-0"));
      type(multiInput(), "补充内容");
      fireEvent.click(screen.getByTestId("question-multi-advance"));
      await flushAsync();
      expect(fetchMock).not.toHaveBeenCalled();
      fireEvent.click(screen.getByTestId("question-confirm-submit"));
      await flushAsync();
      expect(fetchMock).toHaveBeenCalledTimes(1);
      const [url, init] = fetchMock.mock.calls[0];
      expect(url).toBe("/m/api/v1/session-question/submit-batch");
      expect(init?.method).toBe("POST");
      expect(JSON.parse(String(init?.body))).toEqual({
        sessionId: "batch-session",
        questionId: "q-anchor",
        questionnaireAnchor: "q-anchor",
        answers: [
          { questionIndex: 0, selectedIndex: 1, selectedIndices: [], freeText: null },
          { questionIndex: 1, selectedIndex: null, selectedIndices: [0], freeText: "补充内容" },
        ],
      });
    }
  );

  it("B4.7 屏读不可用时只读并禁用整卷提交", async () => {
    const fetchMock = installBatchFetch(batchInfo("opencode", false));
    render(<QuestionCard session={{ id: "no-screen" }} />);
    expect(await screen.findByText("当前终端不支持屏读核验，请在终端中作答")).toBeTruthy();
    const submit = screen.queryByTestId("question-confirm-submit") as HTMLButtonElement | null;
    expect(submit === null || submit.disabled).toBe(true);
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);
  });

  it("中途停住时显示进度、原因和终端快照且不自动重放", async () => {
    const info = batchInfo("claude");
    const fetchMock = installBatchFetch(info, {
      status: "stopped",
      completedCount: 1,
      totalCount: 2,
      stoppedAtIndex: 1,
      reasonCode: "toggle_unverified",
      screen: { heading: "Second?", checked: [false, false], freeText: null },
    });
    render(<QuestionCard session={{ id: "stopped" }} />);
    fireEvent.click(await screen.findByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-multi-option-0"));
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    fireEvent.click(screen.getByTestId("question-confirm-submit"));
    await waitFor(() =>
      expect(screen.getByTestId("question-card").textContent).toMatch(/第\s*2\s*题/)
    );
    expect(screen.getByTestId("question-card").textContent).toMatch(/未核验|未翻转/);
    expect(screen.getByTestId("question-card").textContent).toContain("Second?");
    await flushAsync();
    expect(
      fetchMock.mock.calls.filter(([url]) => String(url).includes("/submit-batch"))
    ).toHaveLength(1);
  });

  it("Codex CLI 不提供批量提交并引导终端作答", async () => {
    const fetchMock = installBatchFetch(batchInfo("codex"));
    const session = { id: "codex-batch", tool_id: "codex" };
    render(<QuestionCard session={session} />);
    const card = await screen.findByTestId("question-card");
    expect(card.textContent).toMatch(/终端.*作答/);
    expect(screen.queryByTestId("question-confirm-submit")).toBeNull();
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);
  });
});

// C09 · 非 codex 形态（无 questionIdx，走 heading 对位分支）的切题草稿纪律：
// 无快照 / 异题快照不擦用户输入；只有同题可信明确空值才清。
describe("QuestionCard：C09 heading 分支切题不擦未提交输入", () => {
  function headingInfo(screenOverride?: Screen | null): QuestionInfoView {
    const info: QuestionInfoView = {
      available: true,
      source: "mark",
      multiQuestion: true,
      advance: true,
      navBoth: true,
      freeText: true,
      freeTextOverwrite: true,
      questions: [
        {
          header: "A",
          question: "First?",
          multiSelect: true,
          options: [
            { label: "a1", description: "" },
            { label: "a2", description: "" },
          ],
        },
        {
          header: "B",
          question: "Second?",
          multiSelect: true,
          options: [
            { label: "b1", description: "" },
            { label: "b2", description: "" },
          ],
        },
      ],
    };
    if (screenOverride !== undefined) info.screen = screenOverride;
    return info;
  }

  it("advance 回执无快照：切到新题后旧题输入不残留、也不被伪当清空（草稿按题留住）", async () => {
    question = headingInfo(undefined);
    const { rerender } = render(<QuestionCard session={{ id: "c09-h1", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "第一题未提交");

    // advance 成功、回执无 screen（读屏失败）→ 前端推进到第 2 题
    answerExtra = { advanced: true, direction: "next" };
    await refetch(rerender, "c09-h1");
    fireEvent.click(screen.getByTestId("question-multi-advance"));
    await flushAsync();
    await waitFor(() =>
      expect(screen.getByTestId("question-multi-current").textContent).toContain("Second?")
    );
    // 新题输入格不显示旧题草稿（不污染）
    expect(multiInput().value).toBe("");

    // 再切回第 1 题（同样无快照）→ 未提交草稿仍在（没被无快照回执吞掉）
    answerExtra = { advanced: true, direction: "prev" };
    fireEvent.click(screen.getByTestId("question-nav-prev"));
    await flushAsync();
    await waitFor(() =>
      expect(screen.getByTestId("question-multi-current").textContent).toContain("First?")
    );
    expect(multiInput().value).toBe("第一题未提交");
  });

  it("同题可信快照明确空值（freeText=null）才清输入；异题快照带空值不清", async () => {
    question = headingInfo(undefined);
    const { rerender } = render(<QuestionCard session={{ id: "c09-h2", status: "s0" }} />);
    await screen.findByTestId("question-multi-current");
    type(multiInput(), "待清内容");

    // 异题可信：快照 heading 对不上当前题 → 即便带 freeText:null 也不清
    question = headingInfo({
      heading: "完全不相干的另一道题",
      checked: [null, null],
      freeText: null,
      freeTextPresent: true,
    });
    await refetch(rerender, "c09-h2");
    expect(multiInput().value).toBe("待清内容");

    // 同题可信明确空值 → 清（终端确证该题无内容）
    question = headingInfo({
      heading: "First?",
      checked: [null, null],
      freeText: null,
      freeTextPresent: true,
    });
    await refetch(rerender, "c09-h2");
    await waitFor(() => expect(multiInput().value).toBe(""));
  });
});
